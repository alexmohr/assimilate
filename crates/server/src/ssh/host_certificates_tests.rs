// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Switching a stand-in repository host to certificates. As with the
//! restriction itself, the order of the steps is what keeps anyone from being
//! locked out, so each way a host can misbehave has to leave its file as it
//! was.

use super::{
    append_only::{Access, CheckResult, SetupError, enable},
    append_only_tests::{CertificateSupport, Clock, Faults, Fixture, HostOptions},
    authorized_keys::{self, Restriction},
    certificates::Authority,
    host_certificates::{check, offer, retire_backup_key, retire_ca},
    keys,
};

const AUTHORIZED_KEYS: &str = ".ssh/authorized_keys";

fn paths() -> Vec<String> {
    vec!["/srv/borg/a".to_owned()]
}

/// An append-only host, and an authority for it to trust.
async fn append_only_host() -> (Fixture, Authority) {
    let host = Fixture::start(HostOptions::default()).await;
    host.scoped(enable(host.login(), &paths(), Access::ServerKey))
        .await
        .unwrap();
    (host, Authority::generate().unwrap())
}

async fn offer_on(host: &Fixture, ca: &Authority) -> Result<(), SetupError> {
    host.scoped(offer(host.login(), &paths(), ca, Access::ServerKey))
        .await
}

async fn check_on(host: &Fixture, ca: &Authority) -> CheckResult {
    host.scoped(check(host.login(), &paths(), ca)).await
}

/// A host that takes certificates and nothing else.
async fn certified_host() -> (Fixture, Authority) {
    let (host, ca) = append_only_host().await;
    offer_on(&host, &ca).await.unwrap();
    host.scoped(retire_backup_key(host.login(), &ca))
        .await
        .unwrap();
    (host, ca)
}

fn sound(error: Option<&str>) -> CheckResult {
    CheckResult {
        backup_key_ok: true,
        maintenance_key_ok: true,
        restriction_in_place: true,
        error: error.map(str::to_owned),
    }
}

#[tokio::test]
async fn the_key_stays_until_a_certificate_was_proven() {
    let (host, ca) = append_only_host().await;
    let before = host.authorized_keys();
    let line = authorized_keys::ca_line(ca.public_key());

    offer_on(&host, &ca).await.unwrap();
    let both = host.authorized_keys();
    assert_eq!(both, format!("{before}{line}\n"));
    offer_on(&host, &ca).await.unwrap();
    assert_eq!(host.authorized_keys(), both, "offering again adds nothing");

    host.scoped(retire_backup_key(host.login(), &ca))
        .await
        .unwrap();
    let backup = host.scoped(keys::read_backup_public_key()).await.unwrap();
    let only = host.authorized_keys();
    assert!(!authorized_keys::holds_backup_key(&only, &backup));
    assert_eq!(only.lines().count(), 2, "{only}");
    assert_eq!(check_on(&host, &ca).await, sound(None));

    // And back.
    host.scoped(enable(host.login(), &paths(), Access::ServerKey))
        .await
        .unwrap();
    host.scoped(retire_ca(host.login())).await.unwrap();
    let mut lines: Vec<String> = host.authorized_keys().lines().map(str::to_owned).collect();
    let mut original: Vec<String> = before.lines().map(str::to_owned).collect();
    lines.sort();
    original.sort();
    assert_eq!(lines, original);
}

/// What setting certificates up says on a host with `fault`, which must leave
/// it as it was.
async fn refused_with(fault: fn(&mut Faults)) -> String {
    let (host, ca) = append_only_host().await;
    let before = host.authorized_keys();
    host.fault(fault);
    let error = offer_on(&host, &ca).await.unwrap_err().to_string();
    assert_eq!(host.authorized_keys(), before, "{error}");
    error
}

#[tokio::test]
async fn a_host_that_takes_no_certificate_keeps_the_restricted_key() {
    let rejected = SetupError::CertificateRejected.to_string();
    assert_eq!(
        refused_with(|f| f.certificates = CertificateSupport::Missing).await,
        rejected
    );
    let without_times = refused_with(|f| {
        f.certificates = CertificateSupport::Missing;
        f.clock = Clock::Hidden;
    });
    assert_eq!(without_times.await, rejected);
    let without_clock = refused_with(|f| {
        f.certificates = CertificateSupport::Missing;
        f.deny_stat = Some(".ssh/assimilate-clock".to_owned());
    });
    assert_eq!(without_clock.await, rejected);
    let clock_stays = refused_with(|f| {
        f.certificates = CertificateSupport::Missing;
        f.deny_removal = Some(".ssh/assimilate-clock".to_owned());
    });
    assert_eq!(clock_stays.await, rejected);
}

#[tokio::test]
async fn a_clock_that_is_off_is_named_as_the_reason() {
    let ahead = refused_with(|f| f.clock = Clock::Ahead(1200)).await;
    assert!(
        ahead.contains("20 minutes ahead of the server's"),
        "{ahead}"
    );
    let behind = refused_with(|f| f.clock = Clock::Ahead(-1200)).await;
    assert!(
        behind.contains("20 minutes behind the server's"),
        "{behind}"
    );
}

#[tokio::test]
async fn a_host_that_does_not_force_the_command_keeps_the_restricted_key() {
    let error = refused_with(|f| f.certificates = CertificateSupport::CommandIgnored).await;
    assert_eq!(error, SetupError::CommandNotForced.to_string());
}

#[tokio::test]
async fn a_path_no_certificate_can_name_is_refused_before_the_host_is_touched() {
    let (host, ca) = append_only_host().await;
    let before = host.authorized_keys();
    let bad = ["/srv/bo\"rg".to_owned()];
    let refused = host
        .scoped(offer(host.login(), &bad, &ca, Access::ServerKey))
        .await;
    assert!(matches!(refused, Err(SetupError::Keys(_))), "{refused:?}");
    assert_eq!(host.authorized_keys(), before);
}

#[tokio::test]
async fn a_file_that_cannot_be_written_is_put_back() {
    let (host, ca) = append_only_host().await;
    let before = host.authorized_keys();
    host.fault(|f| f.drop_keys_write = Some(0));
    offer_on(&host, &ca).await.unwrap_err();
    assert_eq!(host.authorized_keys(), before);

    let (host, _) = certified_host().await;
    let before = host.authorized_keys();
    // Trusting a new authority has the old one's line taken out.
    let new = Authority::generate().unwrap();
    host.fault(|f| f.drop_keys_write = Some(0));
    host.scoped(retire_backup_key(host.login(), &new))
        .await
        .unwrap_err();
    assert_eq!(host.authorized_keys(), before);
    let next = host.keys_writes();
    host.fault(|f| f.drop_keys_write = Some(next));
    host.scoped(retire_ca(host.login())).await.unwrap_err();
    assert_eq!(host.authorized_keys(), before);
}

#[tokio::test]
async fn a_host_that_still_takes_the_key_alone_keeps_its_restricted_line() {
    let (host, ca) = append_only_host().await;
    offer_on(&host, &ca).await.unwrap();
    let before = host.authorized_keys();
    host.fault(|f| f.certificates = CertificateSupport::KeyAcceptedToo);

    let refused = host.scoped(retire_backup_key(host.login(), &ca)).await;

    assert!(
        matches!(refused, Err(SetupError::BackupKeyStillAccepted)),
        "{refused:?}"
    );
    assert_eq!(host.authorized_keys(), before);
}

#[tokio::test]
async fn the_check_names_what_is_wrong() {
    let (host, ca) = certified_host().await;
    let certified = host.authorized_keys();
    let backup = host.scoped(keys::read_backup_public_key()).await.unwrap();
    let with_key = format!("{certified}{}\n", backup.to_openssh().unwrap());

    host.set_authorized_keys(&with_key);
    let found = check_on(&host, &ca).await;
    assert!(found.backup_key_ok && !found.restriction_in_place);
    let error = found.error.unwrap();
    assert!(error.contains("without a certificate again"), "{error}");

    // The line is there, although this login refuses it for now.
    host.fault(|f| f.refuse_backup_when = Some(Restriction::Unrestricted));
    let error = check_on(&host, &ca).await.error.unwrap();
    assert!(
        error.contains("holds the key the agents use again"),
        "{error}"
    );

    host.set_authorized_keys(&authorized_keys::without_ca(&certified));
    let found = check_on(&host, &ca).await;
    assert!(!found.backup_key_ok && !found.restriction_in_place);
    let error = found.error.unwrap();
    assert!(error.contains("does not trust the server's"), "{error}");

    host.set_authorized_keys(&certified);
    host.fault(|f| f.clock = Clock::Ahead(-1200));
    let found = check_on(&host, &ca).await;
    assert!(!found.backup_key_ok && found.restriction_in_place);
    let error = found.error.unwrap();
    assert!(error.contains("20 minutes behind"), "{error}");

    host.fault(|f| {
        f.clock = Clock::Ahead(0);
        f.fail_reads_of = Some(AUTHORIZED_KEYS.to_owned());
    });
    let found = check_on(&host, &ca).await;
    assert!(found.maintenance_key_ok && !found.restriction_in_place);
    assert!(found.error.is_some());

    host.fault(|f| f.fail_reads_of = None);
    host.set_authorized_keys("");
    let found = check_on(&host, &ca).await;
    assert!(!found.maintenance_key_ok && found.error.is_some());
}

#[tokio::test]
async fn a_check_that_cannot_log_in_as_an_agent_does_says_why() {
    let (host, ca) = certified_host().await;
    let bad = ["/srv/bo\"rg".to_owned()];
    let found = host.scoped(check(host.login(), &bad, &ca)).await;
    assert!(!found.backup_key_ok && found.restriction_in_place);
    assert!(found.error.is_some());

    // Without its key the server cannot tell whether the host refuses it.
    tokio::fs::remove_file(host.key_dir().join("id_ed25519"))
        .await
        .unwrap();
    let found = check_on(&host, &ca).await;
    assert!(!found.backup_key_ok && !found.restriction_in_place);
    let error = found.error.unwrap();
    assert!(error.contains("id_ed25519"), "{error}");
}

#[tokio::test]
async fn a_newer_authority_takes_the_older_ones_place() {
    let (host, old) = certified_host().await;
    let new = Authority::generate().unwrap();

    offer_on(&host, &new).await.unwrap();
    assert_eq!(check_on(&host, &old).await, sound(None), "both get in");
    host.scoped(retire_backup_key(host.login(), &new))
        .await
        .unwrap();

    assert_eq!(check_on(&host, &new).await, sound(None));
    assert!(!check_on(&host, &old).await.backup_key_ok);
}
