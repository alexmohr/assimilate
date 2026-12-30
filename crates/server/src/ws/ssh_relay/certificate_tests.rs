// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which certificates the relay offers an agent, and which logins it signs
//! with them.

use russh::keys::ssh_key::Certificate;
use sqlx::PgPool;

use super::{
    session_bind::Extension,
    test_messages::{HostKey, LoginRequest, session_bind_body},
    tests::{add_repo_host, hand_backup, violations},
    *,
};
use crate::{db, repo_jobs::NoJob, ssh::TEST_KEY_DIR};

/// An agent with repositories on one machine, and the server's keys.
struct Bed {
    state: AppState,
    agent_id: i64,
    host: HostKey,
    keys: tempfile::TempDir,
    /// The key the agents borrow, as SSH sends it.
    key: Vec<u8>,
}

impl Bed {
    async fn new(pool: PgPool) -> Self {
        let keys = tempfile::tempdir().unwrap();
        let key = crate::test_support::generate_ed25519_key();
        let public = key.public_key().to_openssh().unwrap();
        tokio::fs::write(keys.path().join("id_ed25519.pub"), public)
            .await
            .unwrap();
        let agent = db::insert_agent(&pool, "machine", None, "hash", None, None).await;
        Self {
            state: crate::test_support::build_test_state(pool, b"job-certificates-test-secret"),
            agent_id: agent.unwrap().id,
            host: HostKey::generate(),
            keys,
            key: key.public_key().to_bytes().unwrap(),
        }
    }

    /// Adds a repository in `path` that logs in as `user`, whose login takes
    /// certificates if `certified`.
    async fn add_repo(&self, path: &str, user: &str, certified: bool) -> i64 {
        let pool = &self.state.pool;
        let name = path.trim_start_matches('/').to_owned();
        let id = add_repo_host(pool, self.agent_id, &name, &self.host, user).await;
        sqlx::query!("UPDATE repos SET repo_path = $1 WHERE id = $2", path, id)
            .execute(pool)
            .await
            .unwrap();
        if certified {
            let host = db::get_repo_by_id(pool, id).await.unwrap().repo_host_id;
            db::append_only::upsert_login(pool, host, user)
                .await
                .unwrap();
            db::append_only::set_certificates(pool, host, user, true)
                .await
                .unwrap();
        }
        id
    }

    async fn hand_backup(&self, repo_id: i64) {
        hand_backup(
            &self.state.pool,
            self.agent_id,
            repo_id,
            &repo_id.to_string(),
        )
        .await;
    }

    /// A connection of the agent's bound to the machine as `session`.
    async fn session(&self) -> Session {
        let destinations =
            db::list_relay_destinations_for_agent(&self.state.pool, self.agent_id).await;
        let mut session = Session::new(RelayScope::new(destinations.unwrap(), "machine"));
        let body = session_bind_body(&self.host, b"session", false);
        session
            .bind(Extension::parse(&body).unwrap().fields)
            .unwrap();
        session
    }

    fn agent(&self) -> RelayAgent<'_> {
        RelayAgent {
            state: &self.state,
            id: self.agent_id,
            hostname: "machine",
        }
    }

    async fn offer(
        &self,
        certificates: &mut Certificates,
        session: &Session,
    ) -> Result<Listing, OfferError> {
        let agent = self.agent();
        let offer = certificates.offer(session, &agent);
        TEST_KEY_DIR.scope(self.keys.path().to_owned(), offer).await
    }

    /// Asks to sign a login as `user` with `key`.
    async fn sign(
        &self,
        certificates: &Certificates,
        session: &Session,
        user: &str,
        key: &[u8],
    ) -> Result<Option<Vec<u8>>, OfferError> {
        let request = login(user, key);
        let (_, body) = request.split_at(5);
        let agent = self.agent();
        let signed = certificates.authorize_sign(session, &agent, body);
        TEST_KEY_DIR
            .scope(self.keys.path().to_owned(), signed)
            .await
    }
}

fn login(user: &str, key: &[u8]) -> Vec<u8> {
    LoginRequest {
        key_blob: key.to_vec(),
        ..LoginRequest::new(b"session", user.as_bytes())
    }
    .encode()
}

/// The certificates in `entries`, each followed by its comment.
fn listed(mut entries: &[u8]) -> Vec<Certificate> {
    let mut certificates = Vec::new();
    while !entries.is_empty() {
        let mut reader = wire::Reader::new(entries);
        certificates.push(Certificate::from_bytes(reader.string().unwrap()).unwrap());
        reader.string().unwrap();
        entries = reader.rest();
    }
    certificates
}

fn offered(listing: Listing) -> (Vec<Certificate>, bool) {
    let Listing::Certificates {
        entries,
        count,
        and_keys,
    } = listing
    else {
        panic!("no certificates: {listing:?}");
    };
    let certificates = listed(&entries);
    assert_eq!(certificates.len(), usize::try_from(count).unwrap());
    (certificates, and_keys)
}

fn command(certificate: &Certificate) -> &str {
    let options = certificate.critical_options();
    options.get("force-command").unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn jobs_at_once_share_a_certificate_for_their_repositories(pool: PgPool) {
    let bed = Bed::new(pool).await;
    let one = bed.add_repo("/one", "borg", true).await;
    let two = bed.add_repo("/two", "borg", true).await;
    bed.add_repo("/idle", "borg", true).await;
    let other_user = bed.add_repo("/other", "other", true).await;
    bed.hand_backup(one).await;
    let session = bed.session().await;
    let mut given = Certificates::default();

    let (alone, and_keys) = offered(bed.offer(&mut given, &session).await.unwrap());
    let [alone] = alone.as_slice() else {
        panic!("{alone:?}")
    };
    assert_eq!(alone.valid_principals(), ["borg"]);
    assert_eq!(
        command(alone),
        "borg serve --append-only --restrict-to-repository '/one'"
    );
    assert!(!and_keys, "no login here takes the key");

    for repo_id in [two, other_user] {
        bed.hand_backup(repo_id).await;
    }
    let (both, _) = offered(bed.offer(&mut given, &session).await.unwrap());
    let [borg, other] = both.as_slice() else {
        panic!("{both:?}")
    };
    assert_eq!(borg.valid_principals(), ["borg"]);
    for path in ["'/one'", "'/two'"] {
        assert!(command(borg).contains(path), "{}", command(borg));
    }
    assert!(!command(borg).contains("/idle") && !command(borg).contains("/other"));
    assert_eq!(other.valid_principals(), ["other"]);
    assert!(command(other).ends_with("--append-only --restrict-to-repository '/other'"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_login_takes_only_a_certificate_this_connection_was_given(pool: PgPool) {
    let bed = Bed::new(pool).await;
    let one = bed.add_repo("/one", "borg", true).await;
    let other = bed.add_repo("/other", "other", true).await;
    bed.hand_backup(one).await;
    bed.hand_backup(other).await;
    let session = bed.session().await;
    let (mut given, mut elsewhere) = (Certificates::default(), Certificates::default());
    let (certificates, _) = offered(bed.offer(&mut given, &session).await.unwrap());
    let [borg, _] = certificates.as_slice() else {
        panic!("{certificates:?}")
    };
    let borg = borg.to_bytes().unwrap();

    // The server's SSH agent only knows the key, so that is what it is asked
    // to sign with; what is signed names the certificate.
    let signed = bed.sign(&given, &session, "borg", &borg).await.unwrap();
    let with_key = login("borg", &borg);
    let (_, after_key) = with_key.split_at(borg.len().saturating_add(9));
    let expected = [wire::string(&bed.key).as_slice(), after_key].concat();
    assert_eq!(signed.unwrap(), agent_protocol::encode(13, &expected));

    let refusal = async |given: &Certificates, user: &str, key: &[u8]| match bed
        .sign(given, &session, user, key)
        .await
    {
        Err(OfferError::Refused(refusal)) => refusal,
        other => panic!("not refused: {other:?}"),
    };
    assert_eq!(refusal(&given, "borg", &bed.key).await, Refusal::PlainKey);
    assert_eq!(
        refusal(&given, "other", &borg).await,
        Refusal::UnknownCertificate
    );
    offered(bed.offer(&mut elsewhere, &session).await.unwrap());
    assert_eq!(
        refusal(&elsewhere, "borg", &borg).await,
        Refusal::UnknownCertificate
    );
    given.expire();
    assert_eq!(
        refusal(&given, "borg", &borg).await,
        Refusal::ExpiredCertificate
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn nothing_is_offered_without_a_job_there(pool: PgPool) {
    let bed = Bed::new(pool).await;
    bed.add_repo("/one", "borg", true).await;
    let session = bed.session().await;
    let mut given = Certificates::default();

    let refused = bed.offer(&mut given, &session).await;
    assert!(
        matches!(
            refused,
            Err(OfferError::Refused(Refusal::NoJob(NoJob::Idle)))
        ),
        "{refused:?}"
    );

    // A job on another machine opens nothing here.
    let elsewhere = HostKey::generate();
    let pool = &bed.state.pool;
    let other = add_repo_host(pool, bed.agent_id, "elsewhere", &elsewhere, "borg").await;
    bed.hand_backup(other).await;
    let refused = bed.offer(&mut given, &session).await;
    assert!(
        matches!(
            refused,
            Err(OfferError::Refused(Refusal::NoJob(NoJob::OtherRepository)))
        ),
        "{refused:?}"
    );
    let agent = bed.agent();
    assert_eq!(
        agent
            .refuse("a certificate", &agent.refusal(refused.unwrap_err()))
            .await,
        FAILURE_REPLY
    );
    assert_eq!(violations(pool).await.len(), 1);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_login_that_takes_the_key_keeps_getting_it(pool: PgPool) {
    let bed = Bed::new(pool).await;
    let plain = bed.add_repo("/plain", "plain", false).await;
    let session = bed.session().await;
    let mut given = Certificates::default();
    assert_eq!(
        bed.offer(&mut given, &session).await.unwrap(),
        Listing::Keys,
        "no login on the host takes certificates"
    );
    let unbound = Session::new(RelayScope::new(Vec::new(), "machine"));
    assert_eq!(
        bed.offer(&mut given, &unbound).await.unwrap(),
        Listing::Keys,
        "the host is not known"
    );

    let certified = bed.add_repo("/certified", "certified", true).await;
    let session = bed.session().await;
    assert_eq!(
        bed.offer(&mut given, &session).await.unwrap(),
        Listing::Keys,
        "without a job there is no certificate, but another login takes the key"
    );
    bed.hand_backup(plain).await;
    let (none, and_keys) = offered(bed.offer(&mut given, &session).await.unwrap());
    assert!(none.is_empty() && and_keys);
    bed.hand_backup(certified).await;
    let (one, and_keys) = offered(bed.offer(&mut given, &session).await.unwrap());
    assert!(one.len() == 1 && and_keys, "{one:?}");

    let as_it_came = bed.sign(&given, &session, "plain", &bed.key).await;
    assert_eq!(as_it_came.unwrap(), None);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_connection_keeps_only_its_latest_certificates(pool: PgPool) {
    let bed = Bed::new(pool).await;
    let one = bed.add_repo("/one", "borg", true).await;
    bed.hand_backup(one).await;
    let session = bed.session().await;
    let mut given = Certificates::default();
    let mut blobs = Vec::new();
    for _ in 0..17 {
        let (certificates, _) = offered(bed.offer(&mut given, &session).await.unwrap());
        blobs.extend(certificates.iter().map(|c| c.to_bytes().unwrap()));
    }

    let (first, last) = (blobs.first().unwrap(), blobs.last().unwrap());
    assert!(bed.sign(&given, &session, "borg", first).await.is_err());
    assert!(bed.sign(&given, &session, "borg", last).await.is_ok());
}

/// A listing for a host with both kinds of logins holds the certificates and
/// what the server's SSH agent has.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_listing_holds_the_certificates_and_the_keys(pool: PgPool) {
    let bed = Bed::new(pool).await;
    bed.add_repo("/plain", "plain", false).await;
    let certified = bed.add_repo("/certified", "certified", true).await;
    bed.hand_backup(certified).await;
    let session = bed.session().await;
    let key = [wire::string(&bed.key), wire::string(b"key")].concat();
    let held = agent_protocol::encode(12, &[1u32.to_be_bytes().as_slice(), &key].concat());
    let listing = agent_protocol::encode(11, b"");
    let (relayed, mut ssh_agent) = tokio::io::duplex(4096);
    let answering = async {
        let mut request = vec![0; listing.len()];
        ssh_agent.read_exact(&mut request).await.unwrap();
        ssh_agent.write_all(&held).await.unwrap();
        request
    };
    let requests = [Ok::<_, std::convert::Infallible>(Message::Binary(
        listing.clone().into(),
    ))];
    let mut replies = Vec::new();
    let of = bed.agent();
    let ends = RelayEnds {
        shutdown: &CancellationToken::new(),
        revoked: &CancellationToken::new(),
    };
    let requests = futures_util::stream::iter(requests);
    let relaying = TEST_KEY_DIR.scope(
        bed.keys.path().to_owned(),
        relay(&mut replies, requests, relayed, session, &of, ends),
    );

    let ((), asked) = tokio::join!(relaying, answering);

    assert_eq!(asked, listing);
    let [Message::Binary(reply)] = replies.as_slice() else {
        panic!("{replies:?}")
    };
    // The length, the type and the count, then what is listed.
    let (head, entries) = reply.split_at(9);
    assert_eq!(head.get(4..), Some(&[12, 0, 0, 0, 2][..]));
    let certificate = entries.strip_suffix(key.as_slice()).unwrap();
    let [certificate] = &listed(certificate)[..] else {
        panic!("{certificate:?}")
    };
    assert_eq!(certificate.valid_principals(), ["certified"]);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_certificate_that_cannot_be_made_out_is_not_offered(pool: PgPool) {
    let bed = Bed::new(pool).await;
    let bad = bed.add_repo("/o\"ne", "borg", true).await;
    bed.hand_backup(bad).await;
    let session = bed.session().await;
    let mut given = Certificates::default();

    let refused = bed.offer(&mut given, &session).await;
    assert!(matches!(refused, Err(OfferError::Failed(_))), "{refused:?}");

    // Nor is one if the logins that take them cannot be read.
    sqlx::query!("DROP TABLE append_only_logins CASCADE")
        .execute(&bed.state.pool)
        .await
        .unwrap();
    let refused = bed.offer(&mut given, &session).await;
    assert!(matches!(refused, Err(OfferError::Failed(_))), "{refused:?}");
}

/// Nothing is signed if the server cannot tell, and that is no reason to
/// suspect the agent.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_server_that_cannot_sign_a_certificate_refuses(pool: PgPool) {
    let bed = Bed::new(pool).await;
    let one = bed.add_repo("/one", "borg", true).await;
    bed.hand_backup(one).await;
    let session = bed.session().await;
    let pool = &bed.state.pool;
    db::ssh_ca::keep_first(pool, b"not a key").await.unwrap();

    let error = bed
        .offer(&mut Certificates::default(), &session)
        .await
        .unwrap_err();
    let agent = bed.agent();
    let (refusal, logs) =
        crate::test_support::formatted_logs_while(async { agent.refusal(error) }).await;

    assert_eq!(refusal, Refusal::CertificateFailed);
    assert!(
        logs.contains("failed to sign or check a certificate"),
        "{logs}"
    );
    agent.refuse("a certificate", &refusal).await;
    assert_eq!(violations(pool).await, [] as [String; 0]);
}
