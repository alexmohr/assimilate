// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use shared::{
    database::{
        DatabaseRestore, DatabaseRestoreTarget, DatabaseRuntime, DatabaseSourceId, DumpFormat,
    },
    mounts::{MountRequest, UnmountReason},
    restore_test::{RestoreTestReport, RestoreTestRequest},
    time::hours,
    types::{BackupWarningKind, BorgEncryption},
};
use tokio::sync::mpsc;

use super::*;
use crate::{
    api::auth::RequireAdmin,
    error::ApiJson,
    test_support::{
        backup_report, build_test_state, insert_agent_schedule, insert_auth_user, insert_test_repo,
        jobs_on_record, make_admin, warnings_while,
    },
};

const HOST_KEY: &str = "ssh-ed25519 AAAATEST";
const RUN: &str = "run-1";

struct Fixture {
    state: AppState,
    agent_id: i64,
    repo_id: i64,
}

impl Fixture {
    /// An agent that is not connected, and a repository on a host pinned to
    /// [`HOST_KEY`].
    async fn new(pool: PgPool) -> Self {
        let state = build_test_state(pool, b"repo-jobs-test-secret-key");
        let agent_id = crate::db::insert_agent(&state.pool, "jobs-host", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        let repo_id = insert_test_repo(&state, "jobs-repo").await;
        crate::db::update_repo_ssh_host_key(&state.pool, repo_id, HOST_KEY)
            .await
            .unwrap();
        Self {
            state,
            agent_id,
            repo_id,
        }
    }

    async fn connected(pool: PgPool, instance: Option<&str>) -> Self {
        let fx = Self::new(pool).await;
        fx.connect(instance).await;
        fx
    }

    async fn connect(&self, instance: Option<&str>) {
        let (tx, mut rx) = mpsc::channel(8);
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
        self.state
            .registry
            .register(self.agent_id, tx, false, None, instance.map(str::to_owned))
            .await;
        self.state
            .registry
            .record_instance(self.agent_id, instance)
            .await;
    }

    async fn send(&self, msg: ServerToAgent) {
        send(&self.state.pool, &self.state.registry, self.agent_id, msg)
            .await
            .unwrap();
    }

    async fn hear(&self, msg: &AgentToServer) {
        observe(&self.state.pool, self.agent_id, msg).await;
    }

    async fn cancel(&self) -> bool {
        send_cancel(
            &self.state.pool,
            &self.state.registry,
            self.agent_id,
            self.repo_id,
        )
        .await
        .is_ok()
    }

    /// Whether a login to the repository's host as its user is covered now.
    async fn login(&self) -> Result<(), NoJob> {
        login_with(&self.state, self.agent_id).await
    }

    async fn settle(&self, reconnect: Reconnect<'_>) {
        settle_reconnect(&self.state.pool, self.agent_id, reconnect).await;
    }

    /// Makes every job on record `by` older.
    async fn age(&self, by: SignedDuration) {
        let sent_at = Timestamp::now().saturating_sub(by);
        sqlx::query!(
            "UPDATE repo_jobs SET sent_at = $1::TIMESTAMPTZ, started_at = CASE WHEN started_at IS \
             NULL THEN NULL ELSE $1::TIMESTAMPTZ END",
            sent_at
        )
        .execute(&self.state.pool)
        .await
        .unwrap();
    }

    async fn forget_all(&self) {
        sqlx::query!("DELETE FROM repo_jobs")
            .execute(&self.state.pool)
            .await
            .unwrap();
    }

    async fn on_record(&self) -> usize {
        repo_jobs::list(&self.state.pool, self.agent_id)
            .await
            .unwrap()
            .len()
    }

    fn backup(&self, run_id: Option<&str>) -> ServerToAgent {
        backup_of(self.repo_id, run_id)
    }

    fn completed(&self, run_id: Option<&str>) -> AgentToServer {
        completed_of(self.agent_id, self.repo_id, run_id)
    }

    fn started(&self) -> AgentToServer {
        AgentToServer::BackupStarted {
            repo_id: RepoId(self.repo_id),
            schedule_id: None,
            started_at: Timestamp::now(),
            borg_command: None,
            run_id: Some(RUN.to_owned()),
        }
    }
}

async fn login_with(state: &AppState, agent_id: i64) -> Result<(), NoJob> {
    covers_login(state, agent_id, |host_key, user| {
        host_key == HOST_KEY && user == "backup"
    })
    .await
    .unwrap()
}

fn backup_of(repo_id: i64, run_id: Option<&str>) -> ServerToAgent {
    ServerToAgent::RunBackupNow {
        repo_id: RepoId(repo_id),
        schedule_id: None,
        request_id: None,
        run_id: run_id.map(str::to_owned),
    }
}

fn completed_of(agent_id: i64, repo_id: i64, run_id: Option<&str>) -> AgentToServer {
    AgentToServer::BackupCompleted {
        report: shared::types::BackupReport {
            run_id: run_id.map(str::to_owned),
            ..backup_report(agent_id, repo_id, None)
        },
        warning_kind: BackupWarningKind::default(),
        only_canary_failed: false,
        incomplete: false,
    }
}

fn request() -> String {
    "request-1".to_owned()
}

fn failed() -> AgentToServer {
    AgentToServer::OperationFailed {
        request_id: request(),
        error: "borg failed".to_owned(),
    }
}

fn unsupported() -> AgentToServer {
    AgentToServer::UnsupportedMessage {
        request_id: request(),
        message_type: "Newer".to_owned(),
    }
}

/// Every message that makes an agent log in to a repository, each with every
/// message that reports its end.
fn jobs(fx: &Fixture) -> Vec<(ServerToAgent, Vec<AgentToServer>)> {
    let repo_id = RepoId(fx.repo_id);
    let mut jobs = vec![
        (
            fx.backup(Some(RUN)),
            vec![
                fx.completed(Some(RUN)),
                // From an agent too old to name the run.
                fx.completed(None),
                AgentToServer::BackupRejected {
                    repo_id,
                    reason: "refused by the host's policy".to_owned(),
                },
            ],
        ),
        (
            ServerToAgent::RunCheckNow {
                repo_id,
                request_id: None,
            },
            vec![AgentToServer::CheckCompleted {
                repo_id,
                success: false,
                duration_secs: 1,
                error_message: None,
            }],
        ),
        (
            ServerToAgent::RunVerifyNow {
                repo_id,
                request_id: None,
            },
            vec![AgentToServer::VerifyCompleted {
                repo_id,
                success: true,
                duration_secs: 1,
                error_message: None,
                files_verified: 1,
            }],
        ),
    ];
    jobs.extend(requests(repo_id));
    jobs
}

/// A restore test, with what may end it.
fn restore_test(repo_id: RepoId) -> (ServerToAgent, Vec<AgentToServer>) {
    (
        ServerToAgent::RestoreTest(RestoreTestRequest {
            request_id: request(),
            repo_id,
            archive_name: "nightly".to_owned(),
            files: Vec::new(),
        }),
        vec![
            AgentToServer::RestoreTestCompleted {
                request_id: request(),
                report: RestoreTestReport {
                    files_verified: 1,
                    bytes_verified: 9,
                    failure: None,
                },
            },
            failed(),
            unsupported(),
        ],
    )
}

/// The part of [`jobs`] that is told apart by a request id.
fn requests(repo_id: RepoId) -> Vec<(ServerToAgent, Vec<AgentToServer>)> {
    let restored = || AgentToServer::RestoreCompleted {
        request_id: request(),
        success: true,
        files_restored: 1,
        error_message: None,
    };
    vec![
        (
            ServerToAgent::RestoreFiles {
                request_id: request(),
                repo_id,
                archive_name: "nightly".to_owned(),
                paths: Vec::new(),
                target_path: "/restore".to_owned(),
            },
            vec![restored(), failed(), unsupported()],
        ),
        (
            ServerToAgent::RestoreDatabase {
                request_id: request(),
                repo_id,
                archive_name: "nightly".to_owned(),
                restore: DatabaseRestore {
                    source: DatabaseSourceId {
                        runtime: DatabaseRuntime::Docker,
                        namespace: String::new(),
                        name: "db".to_owned(),
                    },
                    database: "shop".to_owned(),
                    archive_path: "shop.pgdump".to_owned(),
                    format: DumpFormat::PgCustom,
                    target: DatabaseRestoreTarget::Original,
                },
            },
            vec![restored(), failed(), unsupported()],
        ),
        restore_test(repo_id),
        (
            ServerToAgent::DryRun {
                request_id: request(),
                repo_id,
                schedule_id: 1,
            },
            vec![
                AgentToServer::DryRunResult {
                    request_id: request(),
                    files: Vec::new(),
                    total_size: 0,
                    error_message: None,
                },
                failed(),
            ],
        ),
        (
            ServerToAgent::DeleteArchives {
                request_id: request(),
                repo_id,
                archive_names: vec!["one".to_owned(), "two".to_owned()],
            },
            vec![
                AgentToServer::DeleteArchivesResult {
                    request_id: request(),
                    success: true,
                    deleted_count: 2,
                    error_message: None,
                },
                failed(),
            ],
        ),
        (
            ServerToAgent::MountArchive(MountRequest {
                request_id: request(),
                repo_id,
                archive_name: None,
                mount_point: None,
                idle_timeout_minutes: 30,
            }),
            vec![
                AgentToServer::ArchiveUnmounted {
                    request_id: request(),
                    reason: UnmountReason::Requested,
                },
                failed(),
                unsupported(),
            ],
        ),
    ]
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_login_is_covered_from_the_job_message_until_its_end_is_reported(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle));

    for (msg, ends) in jobs(&fx) {
        for end in ends {
            fx.send(msg.clone()).await;
            // More than one login each: every borg command makes its own.
            assert_eq!(fx.login().await, Ok(()), "{msg:?}");
            assert_eq!(fx.login().await, Ok(()), "{msg:?}");
            fx.hear(&end).await;
            assert_eq!(fx.login().await, Err(NoJob::Idle), "{msg:?} after {end:?}");
        }
    }
}

/// A backup's prune, compact and canary check, and a try again after the
/// connection dropped, all come before its report: nothing the agent sends
/// until then ends the job.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn what_an_agent_says_during_a_backup_does_not_end_it(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    fx.send(fx.backup(Some(RUN))).await;

    let during = [
        fx.started(),
        AgentToServer::Pong,
        AgentToServer::CheckCompleted {
            repo_id: RepoId(fx.repo_id),
            success: true,
            duration_secs: 1,
            error_message: None,
        },
        fx.completed(Some("another-run")),
        failed(),
    ];
    for msg in &during {
        fx.hear(msg).await;
        assert_eq!(fx.login().await, Ok(()), "{msg:?}");
    }
}

#[test]
fn messages_that_need_no_repository_hand_over_no_job() {
    let repo_id = RepoId(1);
    let messages = [
        ServerToAgent::Ping,
        ServerToAgent::UnmountArchive {
            request_id: request(),
        },
        ServerToAgent::KeyExport {
            request_id: request(),
            repo_id,
        },
        ServerToAgent::InitRepo {
            repo_path: "/backups/new".to_owned(),
            ssh_user: "borg".to_owned(),
            ssh_host: "storage.local".to_owned(),
            ssh_port: 22,
            passphrase: String::new(),
            encryption: BorgEncryption::default(),
            request_id: None,
        },
    ];
    for msg in &messages {
        assert_eq!(handed(msg), None, "{msg:?}");
    }
}

/// One run can write several repositories under one run id; each has its own
/// job, and only its own host may be logged in to.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn each_repository_of_a_run_has_a_job_of_its_own(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    let copy = insert_test_repo(&fx.state, "jobs-copy").await;
    sqlx::query!("UPDATE repos SET ssh_user = 'other' WHERE id = $1", copy)
        .execute(&fx.state.pool)
        .await
        .unwrap();

    fx.send(fx.backup(Some(RUN))).await;
    fx.send(backup_of(copy, Some(RUN))).await;
    let repos: Vec<i64> = running(&fx.state, fx.agent_id)
        .await
        .unwrap()
        .unwrap()
        .iter()
        .map(|job| job.repo_id)
        .collect();
    assert_eq!(repos, [fx.repo_id, copy]);
    fx.hear(&completed_of(fx.agent_id, copy, Some(RUN))).await;
    assert_eq!(fx.login().await, Ok(()));

    fx.send(backup_of(copy, Some(RUN))).await;
    fx.hear(&fx.completed(Some(RUN))).await;
    assert_eq!(fx.login().await, Err(NoJob::OtherRepository));
}

/// Two backups queued on the agent: the first one's end leaves the other's
/// login covered, in whichever order an agent that names its runs ends them.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_queued_job_is_covered_until_its_own_end(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    fx.send(fx.backup(Some("first"))).await;
    fx.send(fx.backup(Some("second"))).await;

    fx.hear(&fx.completed(Some("second"))).await;
    assert_eq!(fx.login().await, Ok(()));
    fx.hear(&fx.completed(Some("first"))).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_cancelled_backup_may_clean_up_for_a_few_minutes(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    fx.send(fx.backup(Some(RUN))).await;

    assert!(fx.cancel().await);
    assert_eq!(fx.on_record().await, 1, "the backup itself is over");
    fx.hear(&AgentToServer::BackupCancelled {
        repo_id: RepoId(fx.repo_id),
    })
    .await;
    assert_eq!(fx.login().await, Ok(()), "to delete the checkpoint");

    fx.age(CANCEL_GRACE).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_cancel_with_nothing_to_stop_leaves_no_login(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;

    assert!(fx.cancel().await);
    fx.hear(&AgentToServer::BackupNotRunning {
        repo_id: RepoId(fx.repo_id),
    })
    .await;

    assert_eq!(fx.login().await, Err(NoJob::Idle));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn cancelling_a_backup_of_an_agent_that_is_away_ends_its_job(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    fx.send(fx.backup(Some(RUN))).await;
    fx.state.registry.unregister(fx.agent_id).await;

    assert!(!fx.cancel().await);

    assert_eq!(fx.login().await, Err(NoJob::Idle));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_nobody_reports_the_end_of_expires(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    let limit = run_limit(&fx.state.pool).await.unwrap();

    for (msg, _) in jobs(&fx) {
        let longest = handed(&msg).unwrap().kind.longest(limit);
        fx.send(msg.clone()).await;
        fx.age(longest.saturating_sub(minutes(1))).await;
        assert_eq!(fx.login().await, Ok(()), "{msg:?}");
        fx.age(longest).await;
        assert_eq!(fx.login().await, Err(NoJob::Idle), "{msg:?}");
        fx.forget_all().await;
    }

    fx.send(fx.backup(Some(RUN))).await;
    fx.age(limit.saturating_add(MARGIN).saturating_add(minutes(1)))
        .await;
    crate::stale_runs::sweep(&fx.state).await;
    assert_eq!(fx.on_record().await, 0, "the sweep drops what expired");
}

/// A backup may wait on the agent for as long as it then runs, so its time
/// counts from its start; saying so again does not win more.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_time_of_a_backup_counts_from_its_first_start(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    let expired = run_limit(&fx.state.pool)
        .await
        .unwrap()
        .saturating_add(MARGIN);
    fx.send(fx.backup(Some(RUN))).await;
    fx.age(expired).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle));

    fx.hear(&fx.started()).await;
    assert_eq!(fx.login().await, Ok(()));

    fx.age(expired).await;
    fx.hear(&fx.started()).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle));
}

/// A server restart loses everything it holds in memory while the agent
/// carries on, and logs in again to prune, before or after it reconnects.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_outlives_a_server_restart(pool: PgPool) {
    let fx = Fixture::connected(pool.clone(), Some("a")).await;
    fx.send(fx.backup(Some(RUN))).await;

    let fx = Fixture {
        state: build_test_state(pool, b"repo-jobs-test-secret-key"),
        ..fx
    };
    assert_eq!(fx.login().await, Ok(()), "before the agent is back");

    fx.connect(Some("a")).await;
    fx.settle(Reconnect {
        at: Timestamp::now(),
        new_process: false,
        instance: Some("a"),
        running: Some(&[RUN.to_owned()]),
    })
    .await;
    assert_eq!(fx.login().await, Ok(()), "once it is");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_agent_keeps_its_logins_through_a_short_drop_only(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    fx.send(fx.backup(Some(RUN))).await;

    fx.state.registry.unregister(fx.agent_id).await;
    assert_eq!(fx.login().await, Ok(()));

    let long_ago = Instant::now().checked_sub(Duration::from_mins(6)).unwrap();
    fx.state.registry.set_left_at(fx.agent_id, long_ago).await;
    assert_eq!(fx.login().await, Err(NoJob::Away));

    fx.connect(Some("a")).await;
    assert_eq!(fx.login().await, Ok(()), "back as the same process");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_new_agent_process_does_not_inherit_jobs(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    fx.send(fx.backup(Some(RUN))).await;

    fx.connect(Some("b")).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle), "before it is settled");
    let connected_at = Timestamp::now();
    // A catch-up run can be under way before the old jobs are settled.
    fx.send(fx.backup(Some("catch-up"))).await;
    fx.settle(Reconnect {
        at: connected_at,
        new_process: false,
        instance: Some("b"),
        running: None,
    })
    .await;

    assert_eq!(fx.on_record().await, 1);
    assert_eq!(fx.login().await, Ok(()), "for the run sent since");
}

/// An old agent names no process, so only the server knows that this is
/// another one.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_replaced_agent_that_names_no_process_loses_its_jobs(pool: PgPool) {
    let fx = Fixture::connected(pool, None).await;
    let back = |new_process| Reconnect {
        at: Timestamp::now().saturating_add(minutes(1)),
        new_process,
        instance: None,
        running: None,
    };
    fx.send(fx.backup(None)).await;

    fx.settle(back(false)).await;
    assert_eq!(fx.login().await, Ok(()));
    fx.settle(back(true)).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle));
}

/// The trigger can be lost with the connection it was sent on. Only backups
/// are listed by the agent, so nothing else is taken for lost.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_the_agent_does_not_hold_is_over(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    let back = Reconnect {
        at: Timestamp::now().saturating_add(minutes(1)),
        new_process: false,
        instance: Some("a"),
        running: Some(&[]),
    };
    fx.send(fx.backup(Some(RUN))).await;
    fx.settle(back).await;
    assert_eq!(fx.login().await, Err(NoJob::Idle));

    fx.send(ServerToAgent::RunCheckNow {
        repo_id: RepoId(fx.repo_id),
        request_id: None,
    })
    .await;
    fx.settle(back).await;
    assert_eq!(fx.login().await, Ok(()));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_message_that_is_not_sent_leaves_no_job(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let (pool, registry) = (&fx.state.pool, &fx.state.registry);
    let unsent = send(pool, registry, fx.agent_id, fx.backup(Some(RUN))).await;
    assert!(unsent.is_err());
    assert_eq!(fx.on_record().await, 0, "not connected");

    fx.connect(Some("a")).await;
    let prepared = prepare(pool, registry, fx.agent_id, fx.backup(Some(RUN))).await;
    assert_eq!(fx.on_record().await, 1);
    prepared.discard(pool).await;
    assert_eq!(fx.on_record().await, 0, "discarded");
    let ping = prepare(pool, registry, fx.agent_id, ServerToAgent::Ping).await;
    ping.discard(pool).await;

    let prepared = prepare(pool, registry, fx.agent_id, fx.backup(Some(RUN))).await;
    registry.unregister(fx.agent_id).await;
    assert!(prepared.send(pool, registry).await.is_err());
    assert_eq!(fx.on_record().await, 0, "gone meanwhile");
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_follows_the_agent_to_the_process_it_is_sent_to(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    let (pool, registry) = (&fx.state.pool, &fx.state.registry);
    let prepared = prepare(pool, registry, fx.agent_id, fx.backup(Some(RUN))).await;

    fx.connect(Some("b")).await;
    prepared.send(pool, registry).await.unwrap();

    assert_eq!(fx.on_record().await, 1);
    assert_eq!(fx.login().await, Ok(()));
}

/// Losing the record costs the job its logins, not the job.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_that_cannot_be_recorded_is_still_sent(pool: PgPool) {
    let fx = Fixture::connected(pool, Some("a")).await;
    sqlx::query!("ALTER TABLE repo_jobs RENAME TO repo_jobs_unreadable")
        .execute(&fx.state.pool)
        .await
        .unwrap();

    let warnings = warnings_while(async {
        fx.send(fx.backup(Some(RUN))).await;
        crate::stale_runs::sweep(&fx.state).await;
    })
    .await;

    assert!(crate::test_support::logged(
        &warnings,
        "failed to record which jobs an agent has"
    ));
    assert!(crate::test_support::logged(
        &warnings,
        "could not drop the records of expired jobs"
    ));
}

/// Runs `call`, whose handler sends the connected agent one message that
/// hands over a job and waits for the answer. Returns the jobs on record
/// once the message is there; the wait then ends without an answer.
async fn jobs_while<T, F: Future>(
    fx: &Fixture,
    waiting: &crate::pending::PendingRequests<T>,
    call: F,
) -> (Vec<RepoJobKind>, F::Output) {
    let (tx, mut rx) = mpsc::channel(8);
    fx.state
        .registry
        .register(fx.agent_id, tx, false, None, None)
        .await;
    let agent = async {
        let msg = rx.recv().await.unwrap();
        let jobs = jobs_on_record(&fx.state.pool, fx.agent_id).await;
        waiting
            .remove(handed(&msg).unwrap().request_id.unwrap())
            .await;
        jobs
    };
    tokio::join!(agent, call)
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_dry_run_and_an_archive_deletion_are_put_on_record(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let schedule_id =
        insert_agent_schedule(&fx.state.pool, fx.repo_id, fx.agent_id, "jobs-schedule").await;
    let admin = insert_auth_user(&fx.state.pool, "jobs-admin").await;
    make_admin(&fx.state.pool, admin.user_id).await;

    let (jobs, answer) = jobs_while(
        &fx,
        &fx.state.pending_dryruns,
        crate::api::dryrun::dry_run(
            State(fx.state.clone()),
            admin.clone(),
            Path(fx.repo_id),
            ApiJson(crate::api::dryrun::DryRunRequest { schedule_id }),
        ),
    )
    .await;
    assert_eq!(jobs, [RepoJobKind::DryRun]);
    assert!(answer.is_err(), "nothing answered it");

    fx.forget_all().await;
    sqlx::query!(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
         archive_name) VALUES ($1, $2, now(), now(), 'success', 'nightly')",
        fx.agent_id,
        fx.repo_id
    )
    .execute(&fx.state.pool)
    .await
    .unwrap();
    let (jobs, answer) = jobs_while(
        &fx,
        &fx.state.pending_deletes,
        crate::api::agents::delete_agent_archives(
            State(fx.state.clone()),
            RequireAdmin(admin),
            crate::api::audit_trail::ClientIp::default(),
            Path("jobs-host".to_owned()),
            Query(crate::api::helpers::DomainQuery { domain: None }),
        ),
    )
    .await;
    assert_eq!(jobs, [RepoJobKind::DeleteArchives]);
    assert!(!answer.unwrap().success, "nothing answered it");
}

#[test]
fn a_mount_outlasts_its_longest_life() {
    let lifetime = SignedDuration::try_from(MAX_MOUNT_LIFETIME).unwrap();
    assert!(RepoJobKind::Mount.longest(hours(1)) > lifetime);
}
