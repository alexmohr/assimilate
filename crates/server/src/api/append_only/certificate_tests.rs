// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Switching an append-only login to certificates and back through the API,
//! on a stand-in SSH host. What a certificate opens is tested against a real
//! `sshd`, with the relay.

use axum::extract::{Path, State};
use shared::append_only::{AppendOnlyStatusResponse, ReapplyAppendOnlyRequest};

use super::{
    certificates::{regenerate_ssh_certificate_authority, set_certificates, watch},
    tests::{
        REFUSE_FORGETTING, add_repo_as, admin, admin_reason, refuse_login_writes, set, state,
        try_add_on, try_set,
    },
    *,
};
use crate::ssh::append_only_tests::{CertificateSupport, Clock, Fixture, HostOptions};

const NONE: [String; 0] = [];

async fn try_switch(
    host: &Fixture,
    state: &AppState,
    repo_id: i64,
    enabled: bool,
) -> Result<AppendOnlyStatusResponse, ApiError> {
    let request = ApiJson(shared::append_only::SetCertificatesRequest { enabled });
    let switched = set_certificates(State(state.clone()), admin(), Path(repo_id), request);
    host.scoped(Box::pin(switched))
        .await
        .map(|Json(status)| status)
}

async fn switch(
    host: &Fixture,
    state: &AppState,
    repo_id: i64,
    enabled: bool,
) -> AppendOnlyStatusResponse {
    try_switch(host, state, repo_id, enabled).await.unwrap()
}

/// Whether every way into the host was as it should be.
fn is_sound(status: &AppendOnlyStatusResponse) -> bool {
    status.setup_failure.is_none()
        && status.check.as_ref().is_some_and(|check| {
            check.backup_key_ok
                && check.maintenance_key_ok
                && check.restriction_in_place
                && check.error.is_none()
        })
}

fn failure(status: AppendOnlyStatusResponse) -> String {
    status.setup_failure.unwrap().message
}

/// A repository on an append-only login `user` of its own.
async fn append_only_repo(pool: sqlx::PgPool, user: &str) -> (Fixture, AppState, db::RepoRow) {
    let host = Fixture::start(HostOptions::default()).await;
    let port = i32::from(host.port);
    let repo = add_repo_as(&pool, user, "only", "/srv/borg/only", port).await;
    let state = state(pool);
    host.scoped(set(&state, repo.id, true)).await;
    (host, state, repo)
}

/// The same, with certificates turned on.
async fn certified_repo(pool: sqlx::PgPool, user: &str) -> (Fixture, AppState, db::RepoRow) {
    let (host, state, repo) = append_only_repo(pool, user).await;
    let status = switch(&host, &state, repo.id, true).await;
    assert!(is_sound(&status), "{status:?}");
    (host, state, repo)
}

async fn takes_certificates(state: &AppState, repo_id: i64) -> bool {
    db::append_only::repo_uses_certificates(&state.pool, repo_id)
        .await
        .unwrap()
}

async fn violations(state: &AppState) -> Vec<String> {
    sqlx::query_scalar!(
        "SELECT message FROM system_events WHERE event_type = 'security_violation' ORDER BY id"
    )
    .fetch_all(&state.pool)
    .await
    .unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_login_switches_to_certificates_and_back(pool: sqlx::PgPool) {
    let (host, state, repo) = append_only_repo(pool, "certs-switched").await;
    let restricted = host.authorized_keys();

    let on = switch(&host, &state, repo.id, true).await;
    assert!(is_sound(&on), "{on:?}");
    let line = on.certificate_authority.unwrap().authorized_keys_line;
    let text = host.authorized_keys();
    assert!(text.contains(&line) && !text.contains("command="), "{text}");
    assert!(takes_certificates(&state, repo.id).await);

    // Reapply and Check now keep to certificates.
    let reapply = reapply_append_only(
        State(state.clone()),
        admin(),
        Path(repo.id),
        ApiJson(ReapplyAppendOnlyRequest { password: None }),
    );
    let Json(status) = host.scoped(Box::pin(reapply)).await.unwrap();
    assert!(is_sound(&status), "{status:?}");
    assert_eq!(host.authorized_keys(), text);

    // One that fails leaves them on.
    host.fault(|f| f.certificates = CertificateSupport::KeyAcceptedToo);
    let reapply = reapply_append_only(
        State(state.clone()),
        admin(),
        Path(repo.id),
        ApiJson(ReapplyAppendOnlyRequest { password: None }),
    );
    let Json(status) = host.scoped(Box::pin(reapply)).await.unwrap();
    let message = failure(status);
    assert_eq!(message, SetupError::BackupKeyStillAccepted.to_string());
    assert!(takes_certificates(&state, repo.id).await);
    assert_eq!(host.authorized_keys(), text);
    host.fault(|f| f.certificates = CertificateSupport::Full);

    let off = switch(&host, &state, repo.id, false).await;
    assert!(
        is_sound(&off) && off.certificate_authority.is_none(),
        "{off:?}"
    );
    assert!(!takes_certificates(&state, repo.id).await);
    let text = host.authorized_keys();
    assert_eq!(text.lines().count(), restricted.lines().count(), "{text}");
    assert!(text.contains("command=") && !text.contains(&line), "{text}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_login_that_is_not_append_only_takes_no_certificates(pool: sqlx::PgPool) {
    let host = Fixture::start(HostOptions::default()).await;
    let port = i32::from(host.port);
    let repo = add_repo_as(&pool, "certs-off", "only", "/srv/borg/only", port).await;
    let state = state(pool);
    let before = host.authorized_keys();

    let refused = try_switch(&host, &state, repo.id, true).await;

    assert!(matches!(refused, Err(ApiError::Conflict(_))), "{refused:?}");
    assert_eq!(host.authorized_keys(), before);
    watch(&state, repo.id).await;
    assert_eq!(violations(&state).await, NONE);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_host_without_certificates_stays_with_the_restricted_key(pool: sqlx::PgPool) {
    let (host, state, repo) = append_only_repo(pool, "certs-unknown").await;
    let before = host.authorized_keys();

    host.fault(|f| f.certificates = CertificateSupport::Missing);
    let message = failure(switch(&host, &state, repo.id, true).await);
    assert_eq!(message, SetupError::CertificateRejected.to_string());
    assert_eq!(host.authorized_keys(), before);
    assert!(!takes_certificates(&state, repo.id).await);

    // One that takes them but keeps letting the key in alone is no better.
    host.fault(|f| {
        f.certificates = CertificateSupport::KeyAcceptedToo;
    });
    let message = failure(switch(&host, &state, repo.id, true).await);
    assert_eq!(message, SetupError::BackupKeyStillAccepted.to_string());
    assert_eq!(host.authorized_keys(), before);
    assert!(!takes_certificates(&state, repo.id).await);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_authority_that_cannot_be_taken_out_is_reported(pool: sqlx::PgPool) {
    // Adding the authority's line is the first write, then come its proof,
    // taking the key out, and taking the authority out again.
    let (host, state, repo) = append_only_repo(pool.clone(), "certs-stuck-on").await;
    host.fault(|f| {
        f.certificates = CertificateSupport::KeyAcceptedToo;
        f.drop_keys_write = Some(3);
    });
    let message = failure(switch(&host, &state, repo.id, true).await);
    assert_eq!(message, SetupError::BackupKeyStillAccepted.to_string());
    assert!(host.authorized_keys().contains("cert-authority"));
    assert!(!takes_certificates(&state, repo.id).await);

    host.fault(|f| f.certificates = CertificateSupport::Full);
    let status = switch(&host, &state, repo.id, true).await;
    assert!(is_sound(&status), "{status:?}");
    let last = host.keys_writes().saturating_add(1);
    host.fault(|f| f.drop_keys_write = Some(last));
    let message = failure(switch(&host, &state, repo.id, false).await);
    assert!(
        message.contains("remove the line that ends in assimilate-ca"),
        "{message}"
    );
    assert!(!takes_certificates(&state, repo.id).await);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_way_back_the_host_refuses_keeps_the_certificates(pool: sqlx::PgPool) {
    let (host, state, repo) = certified_repo(pool, "certs-no-way-back").await;
    let before = host.authorized_keys();
    host.fault(|f| f.drop_keys_write = Some(0));

    let status = switch(&host, &state, repo.id, false).await;

    assert!(status.setup_failure.is_some());
    assert!(takes_certificates(&state, repo.id).await);
    assert_eq!(host.authorized_keys(), before);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_authority_replaced_during_the_switch_is_noticed(pool: sqlx::PgPool) {
    let (host, state, repo) = append_only_repo(pool, "certs-replaced").await;
    // Another request replaces the authority as this one records the switch.
    ssh::certificates::Authority::generate()
        .unwrap()
        .store(&state.pool, &state.encryption_key)
        .await
        .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE replacement AS SELECT private_key_encrypted FROM ssh_certificate_authority; \
         DELETE FROM ssh_certificate_authority; CREATE FUNCTION replace_ca() RETURNS trigger \
         LANGUAGE plpgsql AS $$ BEGIN UPDATE ssh_certificate_authority SET private_key_encrypted \
         = (SELECT private_key_encrypted FROM replacement); RETURN NEW; END $$; CREATE TRIGGER \
         replaced AFTER UPDATE ON append_only_logins FOR EACH ROW EXECUTE FUNCTION replace_ca()",
    )
    .execute(&state.pool)
    .await
    .unwrap();

    let message = failure(switch(&host, &state, repo.id, true).await);

    assert!(message.contains("was replaced meanwhile"), "{message}");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_new_repository_needs_no_change_on_the_host(pool: sqlx::PgPool) {
    let (host, state, _) = certified_repo(pool, super::tests::LOGIN_USER).await;
    let _borg = crate::api::repos::test_helpers::install_fake_script(
        "#!/bin/sh\nprintf '{\"encryption\":{\"mode\":\"repokey\"}}'\n",
    )
    .await;
    let before = host.authorized_keys();

    drop(try_add_on(&host, &state, "second").await.unwrap());
    assert_eq!(host.authorized_keys(), before);

    let refused = try_add_on(&host, &state, "se\"cond").await;
    assert!(
        matches!(refused, Err(ApiError::BadRequest(_))),
        "{refused:?}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn turning_append_only_off_that_cannot_be_recorded_keeps_the_certificates(
    pool: sqlx::PgPool,
) {
    let (host, state, repo) = certified_repo(pool, "certs-unforgotten").await;
    let before = host.authorized_keys();
    refuse_login_writes(&state.pool, REFUSE_FORGETTING).await;

    let reason = admin_reason(host.scoped(try_set(&state, repo.id, false)).await);

    assert!(reason.contains("append-only is still on"), "{reason}");
    assert_eq!(host.authorized_keys(), before);
    assert!(takes_certificates(&state, repo.id).await);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_key_that_gets_in_again_is_reported_once(pool: sqlx::PgPool) {
    let (host, state, repo) = certified_repo(pool, "certs-watched").await;
    host.scoped(watch(&state, repo.id)).await;
    assert_eq!(violations(&state).await, NONE);

    // The host's clock is not somebody getting around the certificates.
    host.fault(|f| f.clock = Clock::Ahead(1200));
    host.scoped(watch(&state, repo.id)).await;
    assert_eq!(violations(&state).await, NONE);
    host.fault(|f| {
        f.clock = Clock::Ahead(0);
        f.certificates = CertificateSupport::KeyAcceptedToo;
    });
    for _ in 0..2 {
        host.scoped(watch(&state, repo.id)).await;
    }

    let reported = violations(&state).await;
    assert!(
        matches!(reported.as_slice(), [one] if one.contains("without a certificate again")),
        "{reported:?}"
    );
    sqlx::query!("DROP TABLE append_only_logins CASCADE")
        .execute(&state.pool)
        .await
        .unwrap();
    let ((), logs) = crate::test_support::formatted_logs_while(watch(&state, repo.id)).await;
    assert!(
        logs.contains("could not check a login that takes certificates"),
        "{logs}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn every_host_that_keeps_the_old_authority_is_named(pool: sqlx::PgPool) {
    let (host, state, repo) = certified_repo(pool, "certs-regenerated").await;
    let old = host.authorized_keys();
    host.fault(|f| f.certificates = CertificateSupport::Missing);

    let regenerate = regenerate_ssh_certificate_authority(State(state.clone()), admin());
    let Json(replaced) = host.scoped(Box::pin(regenerate)).await.unwrap();

    let [failed] = replaced.failed_repos.as_slice() else {
        panic!("{replaced:?}")
    };
    assert_eq!((failed.id, failed.name.as_str()), (repo.id, "only"));
    assert_eq!(host.authorized_keys(), old);
    assert!(!old.contains(&replaced.authorized_keys_line.unwrap()));

    // A login whose last repository is gone has none to name.
    sqlx::query!("DELETE FROM repos WHERE id = $1", repo.id)
        .execute(&state.pool)
        .await
        .unwrap();
    let logins = db::append_only::list_certificate_logins(&state.pool).await;
    assert_eq!(logins.unwrap().len(), 1);
    let regenerate = regenerate_ssh_certificate_authority(State(state.clone()), admin());
    let Json(replaced) = host.scoped(Box::pin(regenerate)).await.unwrap();
    assert!(replaced.failed_repos.is_empty(), "{replaced:?}");
}
