// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Undoing deletes on a real repository host, see [`RealHost`].

use std::collections::HashSet;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use shared::append_only::{
    AppendOnlyStatusResponse, UndoDeletesRequest, UndoPlanResponse, UndoRunResponse,
};
use sqlx::PgPool;

use super::*;
use crate::{
    api::{
        append_only::{self, undo as undo_api},
        audit_trail::{AuditTarget, ClientIp},
        auth::{AuthUser, RequireAdmin},
    },
    db::repo_copies::RepoCopySettings,
    error::ApiJson,
    maintenance::{
        self,
        listing::{BorgArchiveId, Listing},
        real_host::RealHost,
    },
    test_support::{assert_audited, insert_auth_user, insert_test_repo},
};

const NOBODY_HURRIES: Duration = Duration::from_mins(1);

fn vanished_alert() -> &'static str {
    "archives_vanished"
}

struct Admin<'a> {
    host: &'a RealHost,
    user: AuthUser,
}

impl<'a> Admin<'a> {
    async fn of(host: &'a RealHost) -> Self {
        Self {
            host,
            user: insert_auth_user(&host.state.pool, "admin-of-the-host").await,
        }
    }

    fn request(&self) -> (State<AppState>, RequireAdmin, ClientIp, Path<i64>) {
        (
            State(self.host.state.clone()),
            RequireAdmin(self.user.clone()),
            ClientIp(Some("203.0.113.7".parse().unwrap())),
            Path(self.host.repo_id),
        )
    }

    async fn status(&self) -> AppendOnlyStatusResponse {
        let (state, admin, _, repo) = self.request();
        let Json(status) = append_only::get_append_only(state, admin, repo)
            .await
            .unwrap();
        status
    }

    async fn last_undo(&self) -> UndoRunResponse {
        self.status().await.undo.unwrap()
    }

    /// The archives maintenance waits for, or `None` if it does not wait.
    async fn stopped_for(&self) -> Option<Vec<String>> {
        let maintenance = self.status().await.maintenance.unwrap();
        maintenance.stopped.map(|stopped| stopped.vanished_archives)
    }

    async fn plan(&self) -> Result<UndoPlanResponse, ApiError> {
        let (state, admin, _, repo) = self.request();
        undo_api::plan_undo_deletes(state, admin, repo)
            .await
            .map(|Json(plan)| plan)
    }

    async fn undo(&self, plan: &UndoPlanResponse) -> Result<StatusCode, ApiError> {
        let (state, admin, ip, repo) = self.request();
        let confirmed = UndoDeletesRequest {
            target_transaction: plan.target_transaction,
            last_transaction: plan.last_transaction,
        };
        // Boxed, as the handler's future is too large to hold in each test's own.
        let started = Box::pin(undo_api::undo_deletes(
            state,
            admin,
            ip,
            repo,
            ApiJson(confirmed),
        ))
        .await;
        self.host.settled().await;
        started
    }

    async fn put_back(&self) -> Result<StatusCode, ApiError> {
        let (state, admin, ip, repo) = self.request();
        // Boxed for the same reason as in `undo`.
        let started = Box::pin(undo_api::put_back_undone_deletes(state, admin, ip, repo)).await;
        self.host.settled().await;
        started
    }

    async fn remove_files(&self) -> Result<StatusCode, ApiError> {
        let (state, admin, ip, repo) = self.request();
        undo_api::remove_undone_deletes(state, admin, ip, repo).await
    }

    /// Has the agent's borg accept what its config says, as the agent does
    /// when the server sends it.
    async fn agent_takes_config(&self) {
        let rollback = db::undo_deletes::latest_rollback(&self.host.state.pool, self.host.repo_id)
            .await
            .unwrap()
            .unwrap();
        let base = self.host.path("agent");
        BorgDirs::from_env(|name| (name == "BORG_BASE_DIR").then(|| base.clone().into()))
            .accept(&rollback)
            .await
            .unwrap();
    }
}

fn conflict(result: Result<impl std::fmt::Debug, ApiError>) -> String {
    match result {
        Err(ApiError::Conflict(why)) => why,
        other => panic!("expected a conflict, got {other:?}"),
    }
}

/// The story the feature is for: someone with an agent's key deletes an
/// archive, and the next backup hides it from everyone but the server.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn a_deleted_archive_is_reported_once_and_comes_back(pool: PgPool) {
    RealHost::run(pool, "undo-story", async |host| {
        let admin = Admin::of(host).await;
        host.backup("web-1", "monday").await.unwrap();
        host.backup("web-2", "tuesday").await.unwrap();
        host.sync().await;
        assert_eq!(admin.stopped_for().await, None);
        assert!(conflict(admin.plan().await).contains("nothing to undo"));

        host.agent_borg(&["delete", "::web-1"]).await.unwrap();
        host.backup("web-3", "wednesday").await.unwrap();
        host.sync().await;
        host.sync().await;

        let alerts = host.alerts().await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        let (event_type, message) = alerts.first().unwrap();
        assert_eq!(*event_type, vanished_alert());
        assert!(message.contains(": web-1."), "{alerts:?}");
        assert_eq!(admin.stopped_for().await, Some(vec!["web-1".to_owned()]));

        let plan = admin.plan().await.unwrap();
        assert_eq!(plan.restored_archives, ["web-1"]);
        assert_eq!(plan.lost_archives, ["web-3"]);
        assert_eq!(plan.missing_archives, Vec::<String>::new());
        assert!(plan.target_transaction < plan.last_transaction);
        assert!(plan.target_time.unwrap() < Timestamp::now());
        assert_eq!(
            host.archives().await.unwrap(),
            ["web-2", "web-3"],
            "planning changes nothing"
        );

        let outdated = UndoPlanResponse {
            last_transaction: plan.target_transaction,
            ..plan.clone()
        };
        assert!(conflict(admin.undo(&outdated).await).contains("has changed"));

        assert_eq!(admin.undo(&plan).await.unwrap(), StatusCode::ACCEPTED);
        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::Done, "{undo:?}");
        assert_eq!(undo.detail, None);
        assert!(undo.files_set_aside);
        assert_audited(
            &host.state.pool,
            "undo_deletes",
            Some(AuditTarget::Repo(host.repo_id)),
        )
        .await;
        let status = admin.status().await;
        assert!(status.maintenance.unwrap().stopped.is_none());

        // The agent remembers the backup that is lost, and borg takes a
        // repository without it for a manipulated one, until the agent has
        // its new config.
        let refused = host.backup("web-4", "thursday").await.unwrap_err();
        assert!(refused.contains("is newer than repository"), "{refused}");
        admin.agent_takes_config().await;
        host.backup("web-4", "thursday").await.unwrap();
        assert_eq!(host.archives().await.unwrap(), ["web-1", "web-2", "web-4"]);
        host.agent_borg(&["extract", "--dry-run", "::web-1"])
            .await
            .unwrap();
        host.sync().await;
        assert_eq!(admin.stopped_for().await, None);
        assert_eq!(host.alerts().await.len(), 1);

        // Too late to change one's mind: that would lose the new backup.
        admin.put_back().await.unwrap();
        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::Done);
        assert!(undo.detail.unwrap().contains("written to since"));
        assert_eq!(host.archives().await.unwrap(), ["web-1", "web-2", "web-4"]);

        let folder = host.path(&format!("repo/{}", folder(undo.id)));
        assert!(tokio::fs::try_exists(&folder).await.unwrap());
        assert_eq!(admin.remove_files().await.unwrap(), StatusCode::NO_CONTENT);
        assert!(!tokio::fs::try_exists(&folder).await.unwrap());
        assert_audited(
            &host.state.pool,
            "remove_undone_deletes",
            Some(AuditTarget::Repo(host.repo_id)),
        )
        .await;
        assert!(!admin.last_undo().await.files_set_aside);
        assert!(conflict(admin.remove_files().await).contains("no files"));

        // Maintenance is content with the result.
        maintenance::run(&host.state, host.repo_id, "admin").await;
        let runs = admin.status().await.recent_runs;
        let run = runs.first().unwrap();
        assert_eq!(
            run.outcome,
            shared::append_only::MaintenanceOutcome::Ok,
            "{runs:?}"
        );
        assert_eq!(run.detail, None);
    })
    .await;
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undo_can_be_undone_while_nothing_was_written_since(pool: PgPool) {
    RealHost::run(pool, "undo-undone", async |host| {
        let admin = Admin::of(host).await;
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        host.agent_borg(&["delete", "::web-1"]).await.unwrap();
        host.backup("web-2", "tuesday").await.unwrap();
        host.sync().await;
        let before = snapshot_of(host).await;

        let plan = admin.plan().await.unwrap();
        admin.undo(&plan).await.unwrap();
        assert_eq!(host_archives(host).await, "web-1\n");

        admin.put_back().await.unwrap();
        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::PutBack, "{undo:?}");
        assert!(!undo.files_set_aside);
        assert_audited(
            &host.state.pool,
            "put_back_undone_deletes",
            Some(AuditTarget::Repo(host.repo_id)),
        )
        .await;
        assert_eq!(snapshot_of(host).await, before);
        assert_eq!(host.archives().await.unwrap(), ["web-2"]);
        assert_eq!(admin.stopped_for().await, Some(vec!["web-1".to_owned()]));
        maintenance::notices::sweep(&host.state).await;
        assert_eq!(host.alerts().await.len(), 1, "the admin knows");
        assert_eq!(
            db::undo_deletes::latest_rollback(&host.state.pool, host.repo_id)
                .await
                .unwrap(),
            None
        );

        // And it can be undone again.
        let plan = admin.plan().await.unwrap();
        admin.undo(&plan).await.unwrap();
        assert_eq!(admin.last_undo().await.state, UndoState::Done);
        assert_eq!(host_archives(host).await, "web-1\n");
    })
    .await;
}

/// Another repository's archives are copied into this one. A copy made after
/// the transaction it goes back to is lost, and has to be made again.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn copies_an_undo_loses_are_not_taken_for_copied_any_more(pool: PgPool) {
    RealHost::run(pool, "undo-copies", async |host| {
        let pool = &host.state.pool;
        let admin = Admin::of(host).await;
        let source = insert_test_repo(&host.state, "source").await;
        let settings = RepoCopySettings {
            target_repo_id: host.repo_id,
            enabled: true,
            after_backup: false,
            cron_expression: "0 5 * * *",
            max_lag_hours: None,
            next_run_at: None,
        };
        db::repo_copies::save(pool, source, &settings)
            .await
            .unwrap();
        for (name, id) in [("web-1", "a1"), ("web-2", "a2"), ("web-3", "a3")] {
            let id = BorgArchiveId::parse(id).unwrap();
            db::repo_copies::record_copied(pool, (source, host.repo_id), &id, name)
                .await
                .unwrap();
        }
        host.backup("web-1", "monday").await.unwrap();
        host.backup("web-2", "tuesday").await.unwrap();
        host.sync().await;
        host.agent_borg(&["delete", "::web-1"]).await.unwrap();
        host.backup("web-3", "wednesday").await.unwrap();
        host.sync().await;

        let plan = admin.plan().await.unwrap();
        assert_eq!(plan.lost_archives, ["web-3"]);
        admin.undo(&plan).await.unwrap();

        assert_eq!(admin.last_undo().await.state, UndoState::Done);
        let mut copied = db::repo_copies::copied(pool, source).await.unwrap();
        copied.sort();
        assert_eq!(copied, ["a1", "a2"]);
    })
    .await;
}

/// The files of the repository that matter, with their sizes.
async fn snapshot_of(host: &RealHost) -> Vec<(String, u64)> {
    let mut found = Vec::new();
    for dir in ["repo", "repo/data/0"] {
        let mut entries = tokio::fs::read_dir(host.path(dir)).await.unwrap();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            let name = entry.file_name().into_string().unwrap();
            // Written whenever borg opens the repository.
            if !name.starts_with("lock") && !name.starts_with("nonce") {
                let meta = entry.metadata().await.unwrap();
                found.push((name, if meta.is_file() { meta.len() } else { 0 }));
            }
        }
    }
    found.sort();
    found
}

/// The archives as someone sees them who never used the repository before.
async fn host_archives(host: &RealHost) -> String {
    let path = host.path("repo");
    host.host_borg_afresh(&["list", "--short", &path.to_string_lossy()])
        .await
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn data_deleted_from_an_archive_still_listed_stops_maintenance_and_comes_back(pool: PgPool) {
    RealHost::run(pool, "undo-data", async |host| {
        let admin = Admin::of(host).await;
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        // The first run has nothing to compare with.
        maintenance::run(&host.state, host.repo_id, "admin").await;
        host.backup("web-2", "tuesday").await.unwrap();
        // Set aside as incomplete, which borg does by deleting the archive's
        // old entry: nothing is wrong with that.
        host.agent_borg(&["rename", "::web-1", "renamed"])
            .await
            .unwrap();
        rename_record(&host.state.pool, host.repo_id, "web-1", "renamed").await;
        host.sync().await;
        maintenance::run(&host.state, host.repo_id, "admin").await;
        let runs = admin.status().await.recent_runs;
        assert!(runs.iter().all(|run| run.detail.is_none()), "{runs:?}");

        delete_data_of(host, "web-2").await;
        host.backup("web-3", "wednesday").await.unwrap();
        host.sync().await;
        assert_eq!(admin.stopped_for().await, None, "both are still listed");

        maintenance::run(&host.state, host.repo_id, "admin").await;
        let status = admin.status().await;
        let run = status.recent_runs.first().unwrap();
        assert_eq!(
            run.outcome,
            shared::append_only::MaintenanceOutcome::Stopped
        );
        assert!(run.detail.as_ref().unwrap().contains("(1 objects)"));
        let stopped = status.maintenance.unwrap().stopped.unwrap();
        assert_eq!(stopped.vanished_archives, Vec::<String>::new());
        assert_eq!(stopped.deleted_data.unwrap().objects, 1);
        let alerts = host.alerts().await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
        let (event_type, message) = alerts.first().unwrap();
        assert_eq!(*event_type, vanished_alert());
        assert!(message.contains("still listed"), "{alerts:?}");

        // It stays that way, and is not reported again.
        maintenance::run(&host.state, host.repo_id, "admin").await;
        assert!(admin.stopped_for().await.is_some());
        assert_eq!(host.alerts().await.len(), 1);

        let plan = admin.plan().await.unwrap();
        assert_eq!(plan.restored_archives, Vec::<String>::new());
        assert_eq!(plan.lost_archives, ["web-3"]);
        admin.undo(&plan).await.unwrap();
        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::Done, "{undo:?}");
        assert_eq!(admin.stopped_for().await, None);
        admin.agent_takes_config().await;
        host.agent_borg(&["extract", "--dry-run", "::web-2"])
            .await
            .unwrap();
    })
    .await;
}

async fn rename_record(pool: &PgPool, repo_id: i64, from: &str, to: &str) {
    sqlx::query!(
        "UPDATE archives SET name = $3, borg_id = NULL WHERE repo_id = $1 AND name = $2",
        repo_id,
        from,
        to,
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query!(
        "UPDATE backup_reports SET archive_name = $3 WHERE repo_id = $1 AND archive_name = $2",
        repo_id,
        from,
        to,
    )
    .execute(pool)
    .await
    .unwrap();
}

/// borg commits checkpoints of a long backup, and replaces what describes
/// the archive each time; so does a rename. Both between two runs is no
/// reason to stop, while deleting data of that same backup is.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn only_deletes_borg_does_not_make_itself_stop_maintenance(pool: PgPool) {
    RealHost::run(pool, "undo-checkpoints", async |host| {
        let admin = Admin::of(host).await;
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        maintenance::run(&host.state, host.repo_id, "admin").await;

        let slow = "for part in 1 2 3; do head -c 12000000 /dev/urandom; sleep 1.1; done";
        host.agent_borg(&[
            "create",
            "--checkpoint-interval",
            "1",
            "--content-from-command",
            "::web-2",
            "--",
            "sh",
            "-c",
            slow,
        ])
        .await
        .unwrap();
        host.agent_borg(&["rename", "::web-2", "web-2-aside"])
            .await
            .unwrap();
        let store = Store::connect(&host.state, host.repo_id).await.unwrap();
        let commits = store.layout().await.unwrap().transactions().count();
        assert!(commits > 5, "borg wrote checkpoints: {commits}");
        maintenance::run(&host.state, host.repo_id, "admin").await;
        let run = admin.status().await.recent_runs;
        assert_eq!(
            run.first().unwrap().outcome,
            shared::append_only::MaintenanceOutcome::Ok,
            "{run:?}"
        );

        host.backup("web-3", "tuesday").await.unwrap();
        delete_data_of(host, "web-3").await;
        maintenance::run(&host.state, host.repo_id, "admin").await;
        let stopped = admin.status().await.maintenance.unwrap().stopped.unwrap();
        assert_eq!(stopped.deleted_data.unwrap().objects, 1);
    })
    .await;
}

/// Deletes the content of the file in `archive` and leaves the archive
/// listed, with the agents' key.
async fn delete_data_of(host: &RealHost, archive: &str) {
    let dumped = host
        .agent_borg(&["debug", "dump-archive", &format!("::{archive}"), "-"])
        .await
        .unwrap();
    let dumped: serde_json::Value = serde_json::from_str(&dumped).unwrap();
    let object = dumped
        .pointer("/_items/0/chunks/0/0")
        .and_then(serde_json::Value::as_str)
        .unwrap()
        // borg marks hexadecimal text that stands for bytes, each version in
        // its own way.
        .trim_start_matches(|c: char| !c.is_ascii_hexdigit());
    let deleted = host
        .agent_borg(&["debug", "delete-obj", "::", object])
        .await
        .unwrap();
    assert!(deleted.contains(&format!("{object} deleted")), "{deleted}");
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn deletes_from_before_a_full_access_write_are_out_of_reach(pool: PgPool) {
    RealHost::run(pool, "undo-too-late", async |host| {
        let admin = Admin::of(host).await;
        host.backup("web-1", "monday").await.unwrap();
        host.backup("web-2", "tuesday").await.unwrap();
        host.sync().await;
        host.agent_borg(&["delete", "::web-1"]).await.unwrap();
        host.host_borg(&[
            "create",
            &format!("{}::host", host.path("repo").display()),
            "/etc/hostname",
        ])
        .await;
        host.backup("web-3", "wednesday").await.unwrap();
        host.sync().await;

        let refused = conflict(admin.plan().await);
        assert!(refused.contains("full access"), "{refused}");
        assert!(admin.status().await.undo.is_none());

        // Of two archives, the one deleted later can still be saved.
        host.agent_borg(&["delete", "::web-2"]).await.unwrap();
        host.sync().await;
        let plan = admin.plan().await.unwrap();
        assert_eq!(plan.restored_archives, ["web-2"]);
        assert_eq!(plan.missing_archives, ["web-1"]);
        admin.undo(&plan).await.unwrap();
        assert_eq!(admin.last_undo().await.state, UndoState::Done);
        assert_eq!(
            admin.stopped_for().await,
            Some(vec!["web-1".to_owned()]),
            "web-1 still has to be accepted"
        );
        assert_eq!(host.alerts().await.len(), 2);
    })
    .await;
}

/// The archive that comes back cannot be read: its data was deleted earlier.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undo_that_does_not_give_a_readable_archive_is_taken_back(pool: PgPool) {
    RealHost::run(pool, "undo-unreadable", async |host| {
        let admin = Admin::of(host).await;
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        delete_data_of(host, "web-1").await;
        host.backup("web-2", "tuesday").await.unwrap();
        host.sync().await;
        host.agent_borg(&["delete", "--force", "::web-1"])
            .await
            .unwrap();
        host.sync().await;
        let before = snapshot_of(host).await;

        let plan = admin.plan().await.unwrap();
        admin.undo(&plan).await.unwrap();

        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::Failed);
        assert!(!undo.files_set_aside);
        let detail = undo.detail.unwrap();
        assert!(detail.contains("was put back as it was"), "{detail}");
        assert!(detail.contains("web-1 cannot be read"), "{detail}");
        assert_eq!(snapshot_of(host).await, before);
        assert_eq!(host.archives().await.unwrap(), ["web-2"]);
        assert_eq!(admin.stopped_for().await, Some(vec!["web-1".to_owned()]));
    })
    .await;
}

/// A backup that starts while the repository is about to be put back is
/// noticed, however late: nothing of it is lost.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn a_backup_written_just_before_putting_back_is_kept(pool: PgPool) {
    RealHost::run(pool, "undo-race", async |host| {
        let admin = Admin::of(host).await;
        let (state, repo_id) = (&host.state, host.repo_id);
        let planned = deleted_and_planned(host).await;
        let transaction = planned.target.transaction;
        admin.undo(&admin.plan().await.unwrap()).await.unwrap();
        let undone = admin.last_undo().await;
        assert_eq!(undone.state, UndoState::Done);
        let undone_files = snapshot_of(host).await;

        // A backup has the lock while the server gets ready, and is written
        // before the server has it.
        let lock = host.path("repo/lock.exclusive");
        let holder = lock.join("laptop@1.7-0");
        tokio::fs::create_dir(&lock).await.unwrap();
        tokio::fs::write(&holder, "").await.unwrap();
        let written = host.path(&format!("repo/data/0/{}", transaction.saturating_add(1)));
        let backup = async {
            tokio::time::sleep(Duration::from_secs(3)).await;
            tokio::fs::write(&written, "a backup").await.unwrap();
            tokio::fs::remove_file(&holder).await.unwrap();
        };
        let (put_back, ()) = tokio::join!(admin.put_back(), backup);
        put_back.unwrap();

        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::Done);
        assert!(undo.files_set_aside);
        assert!(undo.detail.unwrap().contains("written to since"));
        assert_eq!(
            tokio::fs::read_to_string(&written).await.unwrap(),
            "a backup"
        );
        assert!(!tokio::fs::try_exists(&lock).await.unwrap(), "released");

        // Nor is it overwritten by an undo that did not finish.
        let error = move_back(state, repo_id, undo.id, transaction, false).await;
        assert!(error.unwrap_err().to_string().contains("written to since"));
        assert!(!tokio::fs::try_exists(&lock).await.unwrap(), "released");
        tokio::fs::remove_file(&written).await.unwrap();
        assert_eq!(snapshot_of(host).await, undone_files);

        // Without that backup the repository can still be put back.
        admin.put_back().await.unwrap();
        assert_eq!(admin.last_undo().await.state, UndoState::PutBack);
    })
    .await;
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undo_cut_short_by_a_restart_can_be_put_back(pool: PgPool) {
    RealHost::run(pool, "undo-interrupted", async |host| {
        let admin = Admin::of(host).await;
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        host.agent_borg(&["delete", "::web-1"]).await.unwrap();
        host.backup("web-2", "tuesday").await.unwrap();
        host.sync().await;
        let before = snapshot_of(host).await;
        let plan = plan::plan(&host.state, host.repo_id).await.unwrap();
        let undo_id = record_run(host, &plan).await;
        let store = Store::connect(&host.state, host.repo_id).await.unwrap();
        store.lock(NOBODY_HURRIES).await.unwrap();
        let layout = store.layout().await.unwrap();
        store
            .set_aside(&layout, plan.target.transaction, &folder(undo_id))
            .await
            .unwrap();
        drop(store);

        // Nothing can be done while it runs, for all anyone knows.
        assert!(conflict(admin.plan().await).contains("did not finish"));
        assert!(conflict(admin.put_back().await).contains("no files"));

        fail_interrupted(&host.state).await;
        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::Failed);
        assert!(undo.detail.unwrap().contains("restarted"));
        assert!(undo.files_set_aside);
        assert!(conflict(admin.plan().await).contains("did not finish"));

        admin.put_back().await.unwrap();
        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::PutBack, "{undo:?}");
        assert_eq!(snapshot_of(host).await, before);
        assert_eq!(host.archives().await.unwrap(), ["web-2"]);
    })
    .await;
}

async fn record_run(host: &RealHost, plan: &Plan) -> i64 {
    let run = NewUndoRun {
        repo_id: host.repo_id,
        requested_by: "admin",
        target_transaction: stored(plan.target.transaction).unwrap(),
        last_transaction: stored(plan.last_transaction).unwrap(),
        restored_archives: &plan.restored,
        lost_archives: &plan.lost,
        borg_repository_id: &plan.repository_id,
        manifest_timestamp: &plan.target.manifest_timestamp,
    };
    db::undo_deletes::start_undo_run(&host.state.pool, &run, Timestamp::now())
        .await
        .unwrap()
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn nothing_is_changed_when_the_repository_moved_on_or_is_in_use(pool: PgPool) {
    RealHost::run(pool, "undo-moved-on", async |host| {
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        host.agent_borg(&["delete", "::web-1"]).await.unwrap();
        host.backup("web-2", "tuesday").await.unwrap();
        host.sync().await;
        let plan = plan::plan(&host.state, host.repo_id).await.unwrap();
        host.backup("web-3", "wednesday").await.unwrap();

        let ended = roll_back(&host.state, host.repo_id, 1, &plan).await;
        assert_eq!(ended.state, UndoState::Failed);
        assert!(!ended.files_kept);
        let detail = ended.detail.unwrap();
        assert!(detail.starts_with("Nothing was changed"), "{detail}");
        assert!(detail.contains("in the meantime"), "{detail}");
        assert_eq!(host.archives().await.unwrap(), ["web-2", "web-3"]);

        let store = Store::connect(&host.state, host.repo_id).await.unwrap();
        let someone = host.path("repo/lock.exclusive/laptop@1.7-0");
        tokio::fs::create_dir(host.path("repo/lock.exclusive"))
            .await
            .unwrap();
        tokio::fs::write(&someone, "").await.unwrap();
        let busy = store.lock(Duration::ZERO).await.unwrap_err();
        assert_eq!(busy.kind(), std::io::ErrorKind::ResourceBusy);
        assert!(tokio::fs::try_exists(&someone).await.unwrap());

        tokio::fs::remove_file(&someone).await.unwrap();
        tokio::fs::write(
            host.path("repo/lock.roster"),
            r#"{"shared": [["laptop@1", 7, 0]]}"#,
        )
        .await
        .unwrap();
        let busy = store.lock(Duration::from_millis(1100)).await.unwrap_err();
        assert_eq!(busy.kind(), std::io::ErrorKind::ResourceBusy);
        assert!(
            !tokio::fs::try_exists(host.path("repo/lock.exclusive"))
                .await
                .unwrap()
        );
    })
    .await;
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn old_files_are_removed_and_a_host_that_is_away_is_tried_again(pool: PgPool) {
    RealHost::run(pool, "undo-old-files", async |host| {
        let admin = Admin::of(host).await;
        let pool = &host.state.pool;
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        host.agent_borg(&["delete", "::web-1"]).await.unwrap();
        host.sync().await;
        let plan = admin.plan().await.unwrap();
        admin.undo(&plan).await.unwrap();
        let undo = admin.last_undo().await;
        let folder = host.path(&format!("repo/{}", folder(undo.id)));

        remove_old_files(&host.state).await;
        host.settled().await;
        assert!(tokio::fs::try_exists(&folder).await.unwrap(), "too early");

        let due = Timestamp::now();
        db::undo_deletes::set_files_kept_until(pool, undo.id, Some(due))
            .await
            .unwrap();
        // Someone is using the repository.
        let lock = host.state.repo_lock.try_acquire(host.repo_id).await;
        remove_old_files(&host.state).await;
        host.settled().await;
        assert!(tokio::fs::try_exists(&folder).await.unwrap());
        drop(lock);

        // The host refuses the server.
        let keys = host.path("authorized_keys");
        let away = host.path("authorized_keys.away");
        tokio::fs::rename(&keys, &away).await.unwrap();
        remove_old_files(&host.state).await;
        host.settled().await;
        let run = db::undo_deletes::latest_undo_run(pool, host.repo_id)
            .await
            .unwrap()
            .unwrap();
        assert!(run.files_kept_until.unwrap() > due.saturating_add(shared::time::minutes(60)));
        // Not even that can be recorded.
        db::undo_deletes::set_files_kept_until(pool, undo.id, Some(due))
            .await
            .unwrap();
        sqlx::query!(
            "ALTER TABLE repo_undo_runs ADD CONSTRAINT not_later CHECK (files_kept_until <= NOW())",
        )
        .execute(pool)
        .await
        .unwrap();
        remove_old_files(&host.state).await;
        host.settled().await;
        assert!(tokio::fs::try_exists(&folder).await.unwrap());
        sqlx::query!("ALTER TABLE repo_undo_runs DROP CONSTRAINT not_later")
            .execute(pool)
            .await
            .unwrap();
        assert!(matches!(admin.plan().await, Err(ApiError::BadGateway(_))));
        admin.put_back().await.unwrap();
        let undo = admin.last_undo().await;
        assert_eq!(undo.state, UndoState::Failed);
        assert!(undo.files_set_aside);
        assert!(undo.detail.unwrap().contains("could not be put back"));

        tokio::fs::rename(&away, &keys).await.unwrap();
        // One that failed is left to the admin.
        db::undo_deletes::set_files_kept_until(pool, undo.id, Some(due))
            .await
            .unwrap();
        remove_old_files(&host.state).await;
        host.settled().await;
        assert!(tokio::fs::try_exists(&folder).await.unwrap());
        sqlx::query!("UPDATE repo_undo_runs SET state = 'done'")
            .execute(pool)
            .await
            .unwrap();
        remove_old_files(&host.state).await;
        host.settled().await;
        assert!(!tokio::fs::try_exists(&folder).await.unwrap());
        assert!(!admin.last_undo().await.files_set_aside);
    })
    .await;
}

/// Everything that runs on its own only logs what goes wrong.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_database_that_is_away_ends_nothing(pool: PgPool) {
    let state = crate::test_support::build_test_state(pool, b"undo-deletes");
    state.pool.close().await;

    fail_interrupted(&state).await;
    remove_old_files(&state).await;
    maintenance::notices::sweep(&state).await;
    maintenance::notices::announce(&state, 1).await;
    let lock = state.repo_lock.try_acquire(1).await.unwrap();
    in_background(&state, lock, 1, "admin", async {}).await;
    state
        .background_task_tracker
        .assert_idle(NOBODY_HURRIES)
        .await;
    finish(&state, 1, 1, &Ended::failed("gone".to_owned(), false)).await;
    refresh_archives(&state, 1).await;
    assert!(state.repo_op_tracker.get(1).await.is_none());
    assert!(state.repo_lock.try_acquire(1).await.is_some());
}

/// A repository `web-1` was deleted from, and what undoing that would do.
async fn deleted_and_planned(host: &RealHost) -> Plan {
    host.backup("web-1", "monday").await.unwrap();
    host.sync().await;
    host.agent_borg(&["delete", "::web-1"]).await.unwrap();
    host.sync().await;
    plan::plan(&host.state, host.repo_id).await.unwrap()
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undo_that_goes_wrong_leaves_the_repository_as_it_was(pool: PgPool) {
    RealHost::run(pool, "undo-goes-wrong", async |host| {
        let (state, repo_id) = (&host.state, host.repo_id);
        let planned = deleted_and_planned(host).await;
        let before = snapshot_of(host).await;
        let failed = async |undo_id: i64, plan: &Plan, why: &str| {
            let ended = roll_back(state, repo_id, undo_id, plan).await;
            assert_eq!(ended.state, UndoState::Failed);
            let detail = ended.detail.unwrap();
            assert!(detail.contains(why), "{detail}");
            ended.files_kept
        };

        // The server's borg would refuse it.
        let mut plan = planned.clone();
        "yesterday".clone_into(&mut plan.target.manifest_timestamp);
        assert!(!failed(1, &plan, "would refuse").await);
        assert_eq!(snapshot_of(host).await, before);

        // It holds something else than expected.
        let mut plan = planned.clone();
        plan.target.listing = [("web-9".to_owned(), None)].into_iter().collect();
        assert!(!failed(2, &plan, "does not list the archives").await);
        assert_eq!(snapshot_of(host).await, before);

        // Its files cannot be read.
        let data = host.path("repo/data");
        let away = host.path("repo/data.away");
        tokio::fs::rename(&data, &away).await.unwrap();
        assert!(!failed(3, &planned, "Nothing was changed").await);
        tokio::fs::create_dir(&data).await.unwrap();
        let error = plan::plan(state, repo_id).await.unwrap_err();
        assert!(error.to_string().contains("no complete transaction"));
        tokio::fs::remove_dir(&data).await.unwrap();
        tokio::fs::rename(&away, &data).await.unwrap();

        // Something is in the way of the files, and of putting them back.
        tokio::fs::write(host.path("repo/assimilate-undo-4"), "")
            .await
            .unwrap();
        assert!(failed(4, &planned, "could not be put back").await);
        let store = Store::connect(state, repo_id).await.unwrap();
        release(&store, repo_id).await;
        // That released what the failed undo had kept locked.
        release(&store, repo_id).await;
        assert_eq!(host.archives().await.unwrap(), Vec::<String>::new());

        // Nothing was set aside, or it is gone already.
        move_back(state, repo_id, 5, planned.target.transaction, false)
            .await
            .unwrap();
        remove_files(state, repo_id, 5).await.unwrap();

        let config = host.path("repo/config");
        let kept = tokio::fs::read_to_string(&config).await.unwrap();
        tokio::fs::write(&config, "[repository]\n").await.unwrap();
        let error = plan::plan(state, repo_id).await.unwrap_err();
        assert!(error.to_string().contains("names no id"), "{error}");
        tokio::fs::write(&config, kept).await.unwrap();
    })
    .await;
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn a_repository_without_archives_has_none_to_read(pool: PgPool) {
    RealHost::run(pool, "undo-empty", async |host| {
        let mut plan = deleted_and_planned(host).await;
        plan.restored.clear();
        plan.target.listing = Listing::default();
        let repo = Repo::open(&host.state, host.repo_id).await.unwrap();
        read_one(&repo, host.repo_id, &plan).await.unwrap();
    })
    .await;
}

/// An archive that was gone before append-only was turned on: no state the
/// repository can go back to holds it.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn an_archive_no_state_holds_cannot_come_back(pool: PgPool) {
    RealHost::run(pool, "undo-unknown", async |host| {
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        let pool = &host.state.pool;
        db::append_only::mark_vanished(pool, host.repo_id, &["web-0".to_owned()])
            .await
            .unwrap();
        let log = host.path("repo/transactions");
        let logged = tokio::fs::read_to_string(&log).await.unwrap();
        // Every transaction there is, the first ones included.
        let first: Vec<String> = (0..4).map(|n| format!("transaction {n}, UTC\n")).collect();
        let first = first.concat();
        tokio::fs::write(&log, format!("{first}{logged}"))
            .await
            .unwrap();

        let error = plan::plan(&host.state, host.repo_id).await;
        let why = conflict(error);
        assert!(why.contains("no earlier state"), "{why}");
    })
    .await;
}

#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn what_is_noticed_elsewhere_is_reported_and_what_is_back_lets_maintenance_go_on(
    pool: PgPool,
) {
    RealHost::run(pool, "undo-sweep", async |host| {
        let admin = Admin::of(host).await;
        let pool = &host.state.pool;
        let missing = ["web-1".to_owned()];
        db::append_only::reconcile_vanished(pool, host.repo_id, &missing, &[])
            .await
            .unwrap();
        maintenance::notices::sweep(&host.state).await;
        assert_eq!(host.alerts().await.len(), 1);
        assert_eq!(admin.stopped_for().await, Some(missing.to_vec()));

        db::append_only::reconcile_vanished(pool, host.repo_id, &[], &missing)
            .await
            .unwrap();
        maintenance::notices::sweep(&host.state).await;
        assert_eq!(host.alerts().await.len(), 1);
        let maintenance = admin.status().await.maintenance.unwrap();
        assert!(maintenance.stopped.is_none());
        assert!(maintenance.next_run_at.is_some());
        fail_interrupted(&host.state).await;
        assert!(admin.status().await.undo.is_none());
    })
    .await;
}

/// The look before a write finds what the one at the start of the run could
/// not have seen.
#[ignore = "requires DATABASE_URL, borg and sshd"]
#[sqlx::test(migrations = "./migrations")]
async fn data_deleted_during_maintenance_ends_it_before_the_next_write(pool: PgPool) {
    RealHost::run(pool, "undo-during", async |host| {
        host.backup("web-1", "monday").await.unwrap();
        host.sync().await;
        maintenance::run(&host.state, host.repo_id, "admin").await;
        delete_data_of(host, "web-1").await;

        let repo = Repo::open(&host.state, host.repo_id).await.unwrap();
        let mut writes = maintenance::Writes {
            state: &host.state,
            repo: &repo,
            repo_id: host.repo_id,
            kind: shared::append_only::MaintenanceRunKind::Full,
            expected: repo.list().await.unwrap(),
            explained: HashSet::new(),
            removed: HashSet::new(),
            problems: Vec::new(),
        };
        let ended = writes.verify().await.unwrap().unwrap();
        assert_eq!(
            ended.outcome,
            shared::append_only::MaintenanceOutcome::Stopped
        );
        assert!(ended.detail.unwrap().contains("still listed"));
    })
    .await;
}
