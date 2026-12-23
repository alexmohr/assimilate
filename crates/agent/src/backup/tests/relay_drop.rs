// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A backup whose agent loses its connection to the server while borg logs
//! in: the server's SSH relay, which lends ssh the login key, goes away with
//! it, as when the server or its reverse proxy restarts.
//!
//! borg runs as the mock, which logs in by asking the forwarded agent socket
//! for its keys (`MOCK_BORG_LOGIN_VIA_AGENT`); the socket is a real
//! [`SshForwardSocket`] relaying to a fake relay that can go away and come
//! back.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{SinkExt as _, StreamExt as _};
use tokio_tungstenite::tungstenite::Message;

use super::*;
use crate::{
    link::{LinkReporter, LinkState, ServerLink},
    ssh_forward::{SshForwardSocket, run_ssh_forward},
};

/// What the fake relay does with the next connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relay {
    /// Answers ssh's request for keys.
    Up,
    /// Takes ssh's request, then goes away without answering: the relay
    /// as its server or reverse proxy goes down.
    DropsMidRequest,
    /// Refuses the connection: the server is gone.
    Refuses,
}

/// The fake relay, and how it treats each login, in turn.
struct FakeRelay {
    url: String,
    /// What the relay does with the next connection.
    state: Arc<Mutex<Relay>>,
    /// What it does once it has answered so many more logins, if anything
    /// changes.
    after_answer: Arc<Mutex<Option<(u32, Relay)>>>,
}

impl FakeRelay {
    async fn start(state: Relay) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let relay = Self {
            url,
            state: Arc::new(Mutex::new(state)),
            after_answer: Arc::new(Mutex::new(None)),
        };
        let state = Arc::clone(&relay.state);
        let after_answer = Arc::clone(&relay.after_answer);
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let now = *state.lock().unwrap();
                match now {
                    Relay::Refuses => drop(tcp),
                    Relay::Up | Relay::DropsMidRequest => {
                        let state = Arc::clone(&state);
                        let after_answer = Arc::clone(&after_answer);
                        tokio::spawn(serve(tcp, now, state, after_answer));
                    }
                }
            }
        });
        relay
    }

    /// Switches the relay to `state` once it has answered one more login.
    fn after_next_answer(&self, state: Relay) {
        self.after_answers(1, state);
    }

    /// Switches the relay to `state` once it has answered `answers` more
    /// logins.
    fn after_answers(&self, answers: u32, state: Relay) {
        *self.after_answer.lock().unwrap() = Some((answers, state));
    }
}

/// An SSH agent's answer listing no keys: enough for the mock's login.
const NO_KEYS: [u8; 9] = [0, 0, 0, 5, 12, 0, 0, 0, 0];

async fn serve(
    tcp: tokio::net::TcpStream,
    behaviour: Relay,
    state: Arc<Mutex<Relay>>,
    after_answer: Arc<Mutex<Option<(u32, Relay)>>>,
) {
    let (mut sink, mut stream) = crate::ws::tests::accept_encrypted_on(tcp).await;
    let _token = stream.next().await;
    let Some(Ok(Message::Binary(_request))) = stream.next().await else {
        return;
    };
    if behaviour == Relay::DropsMidRequest {
        return;
    }
    {
        let mut after_answer = after_answer.lock().unwrap();
        match *after_answer {
            Some((1, next)) => {
                *state.lock().unwrap() = next;
                *after_answer = None;
            }
            Some((answers, next)) => *after_answer = Some((answers.saturating_sub(1), next)),
            None => {}
        }
    }
    let _ = sink.send(Message::Binary(NO_KEYS.to_vec().into())).await;
    // Until ssh hangs up.
    while let Some(Ok(message)) = stream.next().await {
        if message.is_close() {
            break;
        }
    }
    let _ = sink.close().await;
}

/// Everything one test's backup runs with: the forward borg logs in
/// through, the agent's connection state, and the mock's call log.
struct Harness {
    relay: FakeRelay,
    link: Arc<LinkReporter>,
    engine: BackupEngine,
    target: BackupTarget,
    log: tempfile::NamedTempFile,
    _forward: SshForwardSocket,
}

/// Retries quickly, and gives up waiting for a reconnect well within a
/// test's time.
const RETRY: RelayRetry = RelayRetry {
    retries: 2,
    settle: Duration::from_millis(50),
    reconnect_timeout: Duration::from_secs(2),
};

async fn harness(relay: Relay, extra_env: &[(&str, &str)]) -> Harness {
    let relay = FakeRelay::start(relay).await;
    let forward = SshForwardSocket::create().unwrap();
    run_ssh_forward(
        &forward,
        &crate::endpoint::test_support::endpoint(&relay.url),
        "test-host",
    )
    .await
    .unwrap();
    let (link, server_link): (LinkReporter, ServerLink) = crate::link::channel();
    link.report(LinkState::Up);
    let log = tempfile::NamedTempFile::new().unwrap();
    let mut env = vec![
        (
            "MOCK_BORG_LOG".to_owned(),
            log.path().to_string_lossy().into_owned(),
        ),
        ("MOCK_BORG_LOGIN_VIA_AGENT".to_owned(), "1".to_owned()),
    ];
    env.extend(
        extra_env
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned())),
    );
    let engine = BackupEngine::with_config(mock_borg_path(), env)
        .with_server_link(server_link)
        .with_relay_retry(RETRY);
    let target = BackupTarget {
        ssh_auth_sock: Some(forward.socket_path.clone()),
        relay_losses: Some(forward.losses()),
        ..test_target()
    };
    Harness {
        relay,
        link: Arc::new(link),
        engine,
        target,
        log,
        _forward: forward,
    }
}

impl Harness {
    /// The borg subcommands the mock ran, with their arguments, in order.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.log.path())
            .unwrap()
            .lines()
            .map(|line| line.split_once(' ').map_or("", |(_, call)| call).to_owned())
            .collect()
    }

    fn calls_of(&self, subcommand: &str) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|call| call.starts_with(&format!("{subcommand} ")))
            .collect()
    }

    /// Takes the agent's connection down, as the drop that took the relay
    /// with it does, and brings both back after `after`.
    fn reconnect_after(&self, after: Duration) {
        self.link.report(LinkState::Down);
        let state = Arc::clone(&self.relay.state);
        let link = Arc::clone(&self.link);
        tokio::spawn(async move {
            tokio::time::sleep(after).await;
            *state.lock().unwrap() = Relay::Up;
            link.report(LinkState::Up);
        });
    }
}

/// The archive a `create` call writes.
fn archive_of(create: &str) -> String {
    create
        .split_whitespace()
        .find_map(|arg| arg.strip_prefix("::"))
        .unwrap()
        .to_owned()
}

/// The k3s case: the relay goes down as `borg create` logs in. The agent
/// waits for its connection to come back and runs `create` again under a new
/// archive name, after deleting what the failed try may have checkpointed.
#[tokio::test]
async fn a_create_whose_login_lost_the_relay_is_run_again_once_the_agent_reconnects() {
    let h = harness(Relay::DropsMidRequest, &[]).await;
    h.reconnect_after(Duration::from_millis(300));

    let result = h.engine.run_backup(&h.target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Success);
    let creates = h.calls_of("create");
    assert_eq!(creates.len(), 2, "{:?}", h.calls());
    let (first, second) = (archive_of(&creates[0]), archive_of(&creates[1]));
    assert_ne!(first, second);
    assert_eq!(result.archive_name.as_deref(), Some(second.as_str()));
    assert!(
        second.starts_with("test-host-"),
        "the retry's archive keeps the run's naming: {second}"
    );
    let deletes = h.calls_of("delete");
    assert_eq!(deletes.len(), 1, "{:?}", h.calls());
    assert!(
        deletes[0].ends_with(&format!("::{first}.checkpoint")),
        "{deletes:?}"
    );
    assert_eq!(h.calls_of("prune").len(), 1);
    assert_eq!(h.calls_of("compact").len(), 1);
}

/// A relay that never comes back fails the run, saying the relay went away
/// rather than repeating ssh's `Permission denied (publickey)`.
#[tokio::test]
async fn a_create_that_keeps_losing_the_relay_fails_naming_the_relay() {
    let h = harness(Relay::Refuses, &[]).await;
    h.link.report(LinkState::Down);

    let error = h
        .engine
        .run_backup(&h.target, None, None)
        .await
        .unwrap_err();

    assert!(
        matches!(
            error,
            BackupError::RelayLost {
                step: BorgStep::Create,
                ..
            }
        ),
        "{error:?}"
    );
    let message = error.to_string();
    assert!(message.contains("SSH relay"), "{message}");
    assert!(!message.contains("Permission denied"), "{message}");
    // Waiting for a reconnect that never came, it gave up on the first.
    assert_eq!(h.calls_of("create").len(), 1, "{:?}", h.calls());
    assert_eq!(h.calls_of("prune"), Vec::<String>::new());
}

/// Each try the relay fails is run again, up to the retry limit, while the
/// agent stays connected: its connection may not have noticed the drop yet.
#[tokio::test]
async fn a_step_is_retried_up_to_its_limit_then_names_the_relay() {
    let h = harness(Relay::DropsMidRequest, &[]).await;

    let error = h
        .engine
        .run_backup(&h.target, None, None)
        .await
        .unwrap_err();

    assert!(
        matches!(
            error,
            BackupError::RelayLost {
                step: BorgStep::Create,
                tries: 3
            }
        ),
        "{error:?}"
    );
    assert_eq!(h.calls_of("create").len(), 3, "{:?}", h.calls());
}

/// The bell case: `borg create` wrote its archive, then the relay went
/// down as `borg prune` logged in. Once the agent reconnects prune runs
/// again, and the run succeeds.
#[tokio::test]
async fn a_prune_whose_login_lost_the_relay_is_run_again_after_the_archive_was_written() {
    let h = harness(Relay::Up, &[]).await;
    h.relay.after_next_answer(Relay::DropsMidRequest);
    let link = Arc::clone(&h.link);
    let state = Arc::clone(&h.relay.state);
    // Once create has logged in, the connection drops, then comes back.
    tokio::spawn(async move {
        loop {
            if *state.lock().unwrap() == Relay::DropsMidRequest {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        link.report(LinkState::Down);
        tokio::time::sleep(Duration::from_millis(300)).await;
        *state.lock().unwrap() = Relay::Up;
        link.report(LinkState::Up);
    });

    let result = h.engine.run_backup(&h.target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Success, "{result:?}");
    assert_eq!(h.calls_of("create").len(), 1, "{:?}", h.calls());
    assert!(h.calls_of("prune").len() >= 2, "{:?}", h.calls());
    assert_eq!(h.calls_of("compact").len(), 1, "{:?}", h.calls());
}

/// A relay that stays gone after the archive was written does not fail the
/// run: it ends with a warning that says the archive is safe and what was
/// not done.
#[tokio::test]
async fn maintenance_the_relay_keeps_failing_leaves_a_written_archive_a_warning() {
    let h = harness(Relay::Up, &[]).await;
    h.relay.after_next_answer(Relay::Refuses);
    h.link.report(LinkState::Down);

    let result = h.engine.run_backup(&h.target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning, "{result:?}");
    assert!(result.archive_name.is_some());
    let message = result.error_message.clone().unwrap();
    assert!(message.contains("borg prune"), "{message}");
    assert!(message.contains("The archive was written"), "{message}");
    assert!(!message.contains("Permission denied"), "{message}");
    assert_eq!(result.warnings, vec![message]);
    // Compacting would only lose the relay again.
    assert_eq!(h.calls_of("compact"), Vec::<String>::new());
}

/// Without compaction to skip, the warning names only the prune that was
/// not done.
#[tokio::test]
async fn a_prune_the_relay_keeps_failing_without_compaction_names_only_the_prune() {
    let mut h = harness(Relay::Up, &[]).await;
    h.target.pruning = Pruning::Agent { compact: false };
    h.relay.after_next_answer(Relay::Refuses);
    h.link.report(LinkState::Down);

    let result = h.engine.run_backup(&h.target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning, "{result:?}");
    let message = result.error_message.clone().unwrap();
    assert!(
        message.contains("old archives were not pruned; the next run"),
        "{message}"
    );
    assert!(!message.contains("compacted"), "{message}");
}

/// The relay going away once prune is done leaves only compaction undone:
/// the run warns that the repository was not compacted.
#[tokio::test]
async fn a_compact_the_relay_keeps_failing_leaves_a_written_archive_a_warning() {
    let h = harness(Relay::Up, &[]).await;
    // create, then prune, log in; compact finds the server gone.
    h.relay.after_answers(2, Relay::Refuses);
    let link = Arc::clone(&h.link);
    let state = Arc::clone(&h.relay.state);
    tokio::spawn(async move {
        while *state.lock().unwrap() != Relay::Refuses {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        link.report(LinkState::Down);
    });

    let result = h.engine.run_backup(&h.target, None, None).await.unwrap();

    assert_eq!(result.status, BackupStatus::Warning, "{result:?}");
    let message = result.error_message.clone().unwrap();
    assert!(message.contains("borg compact"), "{message}");
    assert!(
        message.contains("the repository was not compacted;"),
        "{message}"
    );
    assert!(!message.contains("not pruned"), "{message}");
    assert_eq!(h.calls_of("prune").len(), 1, "{:?}", h.calls());
    assert_eq!(h.calls_of("compact").len(), 1, "{:?}", h.calls());
}

/// A compact that fails while the relay is fine fails the run with borg's
/// own message, as it did before relay losses were told apart.
#[tokio::test]
async fn a_compact_failure_without_a_relay_loss_fails_the_run() {
    let h = harness(
        Relay::Up,
        &[
            ("MOCK_BORG_EXIT_SUBCOMMAND", "compact"),
            ("MOCK_BORG_EXIT_CODE", "2"),
        ],
    )
    .await;

    let error = h
        .engine
        .run_backup(&h.target, None, None)
        .await
        .unwrap_err();

    assert!(
        matches!(&error, BackupError::BorgFailed(message) if message.contains("borg compact")),
        "{error:?}"
    );
    assert_eq!(h.calls_of("compact").len(), 1, "{:?}", h.calls());
}

/// An incomplete archive the relay kept from being set aside keeps its name,
/// and the run still says that it is incomplete.
#[tokio::test]
async fn an_incomplete_archive_the_relay_keeps_from_being_renamed_is_reported() {
    let h = harness(
        Relay::Up,
        &[(
            "MOCK_BORG_CREATE_WARNING",
            "/mnt/nas/a: read: [Errno 5] Input/output error",
        )],
    )
    .await;
    h.relay.after_next_answer(Relay::Refuses);
    h.link.report(LinkState::Down);

    let result = h.engine.run_backup(&h.target, None, None).await.unwrap();

    assert_eq!(
        result.warning_kind,
        shared::types::BackupWarningKind::SourceUnreadable
    );
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("borg rename (incomplete archive)")),
        "{:?}",
        result.warnings
    );
    assert!(h.calls_of("prune").is_empty(), "{:?}", h.calls());
}

/// The canary check of a written archive is no different: a check the relay
/// kept failing leaves the canary unchecked and the run a warning, instead
/// of reporting a canary mismatch.
#[tokio::test]
async fn a_canary_check_the_relay_keeps_failing_is_left_unchecked() {
    let h = harness(Relay::Up, &[]).await;
    h.relay.after_next_answer(Relay::Refuses);
    h.link.report(LinkState::Down);
    let canary = CanaryToken {
        nonce: "nonce-1".to_owned(),
        canary_path: PathBuf::from("/srv/data/.assimilate-canary"),
        expected_content: "{\"nonce\":\"nonce-1\"}".to_owned(),
    };

    let result = h
        .engine
        .run_backup(&h.target, Some(&canary), None)
        .await
        .unwrap();

    assert!(result.canary_result.is_none(), "{result:?}");
    assert_eq!(result.status, BackupStatus::Warning);
    assert!(
        result
            .warnings
            .iter()
            .any(|w| w.contains("borg extract (canary check)") && w.contains("not checked")),
        "{:?}",
        result.warnings
    );
}

/// A step that fails while the relay is fine failed on its own: it is not
/// retried, and borg's own message is what the run reports.
#[tokio::test]
async fn a_failure_without_a_relay_loss_is_not_put_down_to_the_relay() {
    let h = harness(
        Relay::Up,
        &[
            ("MOCK_BORG_EXIT_SUBCOMMAND", "prune"),
            ("MOCK_BORG_EXIT_CODE", "2"),
        ],
    )
    .await;

    let error = h
        .engine
        .run_backup(&h.target, None, None)
        .await
        .unwrap_err();

    let BackupError::BorgFailed(message) = error else {
        panic!("expected borg's own failure, got {error:?}");
    };
    assert!(
        message.contains("borg prune exited with code 2"),
        "{message}"
    );
    assert_eq!(h.calls_of("prune").len(), 1, "{:?}", h.calls());
}
