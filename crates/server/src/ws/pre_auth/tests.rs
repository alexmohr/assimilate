// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::net::Ipv4Addr;

use shared::{
    borg::BorgStatus,
    protocol::{
        AgentToServer, MAX_HELLO_DETAIL_CHARS, MAX_HELLO_RUNNING_BACKUPS_BYTES,
        running_backups_for_hello,
    },
    snapshot::FsSnapshotKind,
};
use sqlx::PgPool;

use super::*;

#[test]
fn an_ordinary_hostname_is_accepted_as_it_is() {
    let longest = "h".repeat(MaxLen::Hostname.chars());
    for raw in [
        "web-01.example.com",
        "Mixed_Case",
        "with space",
        "\u{fc}n\u{ef}code",
        longest.as_str(),
    ] {
        let hostname = AgentHostname::parse(raw).expect("accepted");
        assert_eq!(hostname.as_str(), raw);
        assert_eq!(hostname.to_string(), raw);
    }
}

#[test]
fn a_hostname_that_could_not_be_registered_is_refused() {
    assert_eq!(AgentHostname::parse(""), Err(InvalidHostname::Empty));
    assert_eq!(
        AgentHostname::parse(&"h".repeat(MaxLen::Hostname.chars().saturating_add(1))),
        Err(InvalidHostname::TooLong)
    );
}

#[test]
fn a_hostname_that_could_forge_log_lines_is_refused() {
    for raw in [
        "host\nfake log line",
        "host\r",
        "tab\there",
        "\u{1b}[31mred",
        "nul\0",
        "line\u{2028}separator",
        "no\u{a0}break",
        "host\u{202e}moc.elpmaxe",
        "zero\u{200b}width",
        "isolate\u{2066}d",
        "\u{feff}bom",
    ] {
        assert_eq!(
            AgentHostname::parse(raw),
            Err(InvalidHostname::ForbiddenCharacter),
            "{raw:?}"
        );
    }
}

#[test]
fn a_refusal_says_what_is_wrong_without_the_hostname() {
    assert_eq!(
        InvalidHostname::TooLong.to_string(),
        "the hostname is longer than 253 characters"
    );
    assert_eq!(InvalidHostname::Empty.to_string(), "the hostname is empty");
    assert_eq!(
        InvalidHostname::ForbiddenCharacter.to_string(),
        "the hostname holds a control character or line break"
    );
}

/// What real agents report about their build is accepted, an empty detail
/// included; a detail that could forge a log line, or is longer than any
/// build reports, is not, and the refusal does not repeat it.
#[test]
fn build_details_are_held_to_what_a_log_line_can_take() {
    let longest = "1".repeat(MaxLen::Name.chars());
    let accepted = [
        "1.4.0+abc1234",
        "abc1234",
        "2026-01-01T00:00:00Z",
        "",
        &longest,
    ]
    .map(|raw| AgentBuildText::parse(raw).map(|text| text.to_string()));
    assert_eq!(
        accepted,
        [
            "1.4.0+abc1234",
            "abc1234",
            "2026-01-01T00:00:00Z",
            "",
            &longest
        ]
        .map(|raw| Ok(raw.to_owned()))
    );

    let too_long = "1".repeat(MaxLen::Name.chars().saturating_add(1));
    let refused = ["1.0\nforged", "1.0\u{1b}[2J", "1.0\u{202e}", &too_long]
        .map(|raw| AgentBuildText::parse(raw).map_err(|e| e.to_string()));
    assert_eq!(
        refused,
        [
            Err(InvalidBuildText::ForbiddenCharacter.to_string()),
            Err(InvalidBuildText::ForbiddenCharacter.to_string()),
            Err(InvalidBuildText::ForbiddenCharacter.to_string()),
            Err("the agent's build details are longer than 255 characters".to_owned()),
        ]
    );
}

const TOKEN: &str = "pre-auth-test-token";

async fn agent(pool: &PgPool, hostname: &str) -> AuthenticatedAgent {
    let hash = bcrypt::hash(TOKEN, 4).expect("hash token");
    let row = crate::db::insert_agent(pool, hostname, None, &hash, None, None)
        .await
        .expect("insert agent");
    AuthenticatedAgent {
        id: row.id,
        hostname: row.hostname,
    }
}

fn client(last_octet: u8) -> ClientIp {
    ClientIp(Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last_octet))))
}

/// An address that failed too often is refused even the right token, which
/// is then not checked; another address is not held to its failures, and
/// successes never count.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn repeated_failures_from_one_address_are_throttled(pool: PgPool) {
    let known = agent(&pool, "throttled-host").await;
    let state = crate::test_support::build_test_state(pool, b"pre-auth-test-key");
    let hostname = AgentHostname::parse("throttled-host").expect("valid");

    for _ in 0..AUTH_FAILURES_PER_WINDOW {
        assert_eq!(
            authenticate(&state, client(1), hostname, TOKEN).await,
            AgentAuth::Authenticated(known.clone()),
            "a success is never counted"
        );
    }
    for _ in 0..AUTH_FAILURES_PER_WINDOW {
        assert_eq!(
            authenticate(&state, client(1), hostname, "wrong-token").await,
            AgentAuth::Refused
        );
    }

    assert_eq!(
        authenticate(&state, client(1), hostname, TOKEN).await,
        AgentAuth::Throttled
    );
    assert_eq!(
        authenticate(&state, client(2), hostname, TOKEN).await,
        AgentAuth::Authenticated(known)
    );
}

/// Attempts made at once from one address are bounded like attempts made one
/// after the other: only as many as may fail reach the token check, however
/// many overlap while it runs, and the rest are throttled unchecked.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn simultaneous_failures_from_one_address_are_bounded(pool: PgPool) {
    agent(&pool, "flooded-host").await;
    let state = crate::test_support::build_test_state(pool, b"pre-auth-test-key");
    let hostname = AgentHostname::parse("flooded-host").expect("valid");
    let flood = AUTH_FAILURES_PER_WINDOW.saturating_mul(3);

    // `join_all` starts every attempt before any finishes: each one waits on
    // the database for its token hash after passing the limiter.
    let outcomes = futures_util::future::join_all(
        (0..flood).map(|_| authenticate(&state, client(3), hostname, "wrong-token")),
    )
    .await;

    let refused = outcomes
        .iter()
        .filter(|o| **o == AgentAuth::Refused)
        .count();
    let throttled = outcomes
        .iter()
        .filter(|o| **o == AgentAuth::Throttled)
        .count();
    assert_eq!(
        refused,
        usize::try_from(AUTH_FAILURES_PER_WINDOW).expect("fits")
    );
    assert_eq!(
        refused.saturating_add(throttled),
        outcomes.len(),
        "{outcomes:?}"
    );
}

/// Successes in progress at once hold their room only while they are
/// checked: once they are through, the address may still fail as often as
/// ever.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn simultaneous_successes_cost_nothing_once_through(pool: PgPool) {
    let known = agent(&pool, "busy-host").await;
    let state = crate::test_support::build_test_state(pool, b"pre-auth-test-key");
    let hostname = AgentHostname::parse("busy-host").expect("valid");

    let logins = futures_util::future::join_all(
        (0..AUTH_FAILURES_PER_WINDOW).map(|_| authenticate(&state, client(4), hostname, TOKEN)),
    )
    .await;
    assert!(
        logins
            .iter()
            .all(|o| *o == AgentAuth::Authenticated(known.clone())),
        "{logins:?}"
    );

    for _ in 0..AUTH_FAILURES_PER_WINDOW {
        assert_eq!(
            authenticate(&state, client(4), hostname, "wrong-token").await,
            AgentAuth::Refused
        );
    }
    assert_eq!(
        authenticate(&state, client(4), hostname, TOKEN).await,
        AgentAuth::Throttled
    );
}

/// A connection without an address, which only a test makes, still counts
/// its failures.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn failures_without_an_address_are_counted_together(pool: PgPool) {
    agent(&pool, "addressless-host").await;
    let state = crate::test_support::build_test_state(pool, b"pre-auth-test-key");
    let hostname = AgentHostname::parse("addressless-host").expect("valid");

    for _ in 0..AUTH_FAILURES_PER_WINDOW {
        assert_eq!(
            authenticate(&state, ClientIp::default(), hostname, "wrong-token").await,
            AgentAuth::Refused
        );
    }

    assert_eq!(
        authenticate(&state, ClientIp::default(), hostname, TOKEN).await,
        AgentAuth::Throttled
    );
}

/// The largest `Hello` an agent can send without being refused for its
/// hostname fits the pre-auth limit with room to spare: every free-text field
/// at [`MAX_HELLO_DETAIL_CHARS`] of the character that grows most in JSON,
/// the longest hostname in four-byte characters, generous build details (the
/// agent's own are compiled in, and a few dozen characters each), and as many
/// held run ids as the agent names.
#[test]
fn the_largest_hello_an_agent_builds_fits_the_pre_auth_limit() {
    let detail = || "\u{1}".repeat(MAX_HELLO_DETAIL_CHARS);
    let build = || "b".repeat(256);
    let hello = AgentToServer::Hello {
        hostname: "\u{1f600}".repeat(MaxLen::Hostname.chars()),
        token: "f".repeat(MAX_HELLO_DETAIL_CHARS),
        agent_version: build(),
        agent_git_sha: Some(build()),
        agent_build_time: Some(build()),
        agent_commit_count: Some(u32::MAX),
        supports_restart: false,
        restart_unavailable_reason: Some(detail()),
        instance_id: Some(build()),
        snapshot_tools: vec![
            FsSnapshotKind::Zfs,
            FsSnapshotKind::Btrfs,
            FsSnapshotKind::Lvm,
        ],
        vss_snapshots: true,
        borg: Some(BorgStatus::broken(detail(), detail())),
        running_backups: running_backups_for_hello(vec![
            "\u{1}".repeat(MAX_HELLO_RUNNING_BACKUPS_BYTES.saturating_sub(4) / 6),
        ]),
    };
    assert!(
        matches!(&hello, AgentToServer::Hello { running_backups: Some(ids), .. } if ids.len() == 1),
        "the run ids fit in what a Hello names"
    );

    let size = serde_json::to_string(&hello).expect("serialize").len();

    assert!(
        size.saturating_mul(2) <= PRE_AUTH_MESSAGE_LIMIT.get(),
        "a {size} byte Hello leaves too little room under the limit"
    );
}
