// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Snapshots on a real repository host, see [`RealHost`]: a second sshd is
//! the login on its storage, with a command forced on the maintenance key.

use std::process::Stdio;

use axum::{
    Json,
    extract::{Path, State},
};
use shared::append_only::{
    AppendOnlyStatusResponse, MaintenanceOutcome, MaintenanceRunKind, SetMaintenanceSnapshotRequest,
};
use sqlx::PgPool;
use tokio::process::{Child, Command};

use super::*;
use crate::{
    api::{
        append_only::{self, snapshot as snapshot_api},
        auth::RequireAdmin,
    },
    error::ApiJson,
    maintenance::{
        self,
        real_host::{RealHost, free_port, login, until_answered},
    },
    ssh::{host_keys, keys},
    test_support::insert_auth_user,
};

/// The storage's login, and the sshd that serves it.
struct Storage {
    login: SnapshotLogin,
    _sshd: Child,
}

impl Storage {
    /// A login that runs `command`, whatever it is asked for. Its host key is
    /// not confirmed yet.
    async fn start(host: &RealHost, command: &str) -> Self {
        let port = free_port().await;
        let at = host.dir.path().display();
        let key = keys::ensure_maintenance_key().await.unwrap();
        let line = format!(
            "command=\"{command}\",restrict {}\n",
            key.public_key().to_openssh().unwrap()
        );
        tokio::fs::write(host.path("storage_keys"), line)
            .await
            .unwrap();
        let config = format!(
            "Port {port}\nListenAddress 127.0.0.1\nHostKey {at}/host_key\nAuthorizedKeysFile \
             {at}/storage_keys\nStrictModes no\nPidFile none\nUsePAM no\nPasswordAuthentication \
             no\nPermitRootLogin yes\n"
        );
        tokio::fs::write(host.path("storage_config"), config)
            .await
            .unwrap();
        let sshd = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(host.path("storage_config"))
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        until_answered(port).await;
        Self {
            login: SnapshotLogin {
                ssh_host: "127.0.0.1".to_owned(),
                ssh_port: port,
                ssh_user: login().await,
            },
            _sshd: sshd,
        }
    }

    async fn confirm_host_key(&self) {
        let (host, port) = (&self.login.ssh_host, self.login.ssh_port);
        let scan = host_keys::scan(host, port).await.unwrap();
        host_keys::remember(host, port, &scan.host_key);
    }
}

struct Admin<'a> {
    host: &'a RealHost,
    user: RequireAdmin,
}

impl<'a> Admin<'a> {
    async fn of(host: &'a RealHost) -> Self {
        let user = insert_auth_user(&host.state.pool, "snapshot-admin").await;
        Self {
            host,
            user: RequireAdmin(user),
        }
    }

    fn request(&self) -> (State<AppState>, RequireAdmin, Path<i64>) {
        let RequireAdmin(user) = &self.user;
        (
            State(self.host.state.clone()),
            RequireAdmin(user.clone()),
            Path(self.host.repo_id),
        )
    }

    async fn status(&self) -> AppendOnlyStatusResponse {
        let (state, admin, repo) = self.request();
        let Json(status) = append_only::get_append_only(state, admin, repo)
            .await
            .unwrap();
        status
    }

    async fn set(&self, login: Option<&SnapshotLogin>) -> Result<Option<SnapshotLogin>, ApiError> {
        let (state, admin, repo) = self.request();
        let request = SetMaintenanceSnapshotRequest {
            login: login.cloned(),
        };
        snapshot_api::set_maintenance_snapshot(state, admin, repo, ApiJson(request))
            .await
            .map(|Json(status)| status.maintenance.unwrap().snapshot)
    }

    async fn take_now(&self, login: &SnapshotLogin) -> Result<String, ApiError> {
        let (state, admin, repo) = self.request();
        snapshot_api::take_snapshot_now(state, admin, repo, ApiJson(login.clone()))
            .await
            .map(|Json(taken)| taken.output)
    }

    /// Backs up two archives and queues the deletion of `web-1`, which does
    /// not wait before it may be carried out.
    async fn queue_a_deletion(&self) {
        self.host.backup("web-1", "monday").await.unwrap();
        self.host.backup("web-2", "tuesday").await.unwrap();
        self.host.sync().await;
        db::append_only::set_deletion_delay(&self.host.state.pool, self.host.repo_id, 0)
            .await
            .unwrap();
        self.queue("web-1").await;
    }

    async fn queue(&self, archive: &str) {
        let pool = &self.host.state.pool;
        db::append_only::queue_deletion(pool, self.host.repo_id, archive, "admin", false)
            .await
            .unwrap();
    }

    async fn maintain(&self) -> (MaintenanceOutcome, Option<String>) {
        maintenance::run(&self.host.state, self.host.repo_id, "admin").await;
        let runs = self.status().await.recent_runs;
        let run = runs.first().unwrap();
        (run.outcome, run.detail.clone())
    }
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_has_a_snapshot_taken_before_it_deletes_anything(pool: PgPool) {
    RealHost::run(pool, "snapshot-first", async |host| {
        let at = host.dir.path().display();
        let command = format!("rm -rf {at}/snap && cp -r {at}/repo {at}/snap && echo tank@one");
        let storage = Storage::start(host, &command).await;
        let admin = Admin::of(host).await;
        admin.queue_a_deletion().await;

        // A run could not ask about the storage's host key, so saving does.
        let refused = admin.set(Some(&storage.login)).await;
        assert!(
            matches!(refused, Err(ApiError::HostKeyRefused(_))),
            "{refused:?}"
        );
        let refused = admin.take_now(&storage.login).await;
        assert!(
            matches!(refused, Err(ApiError::HostKeyRefused(_))),
            "{refused:?}"
        );
        storage.confirm_host_key().await;
        assert_eq!(admin.take_now(&storage.login).await.unwrap(), "tank@one");
        let saved = admin.set(Some(&storage.login)).await.unwrap();
        assert_eq!(saved.as_ref(), Some(&storage.login));
        tokio::fs::remove_dir_all(host.path("snap")).await.unwrap();

        assert_eq!(admin.maintain().await, (MaintenanceOutcome::Ok, None));

        assert_eq!(host.archives().await.unwrap(), ["web-2"]);
        let snapshot = host.path("snap").to_string_lossy().into_owned();
        // The copy stands in for the repository, as a restored one would.
        tokio::fs::rename(host.path("repo"), host.path("after"))
            .await
            .unwrap();
        tokio::fs::rename(&snapshot, host.path("repo"))
            .await
            .unwrap();
        let repo = host.path("repo").to_string_lossy().into_owned();
        let kept = host.host_borg_afresh(&["list", "--short", &repo]).await;
        assert_eq!(kept.lines().collect::<Vec<_>>(), ["web-1", "web-2"]);
    })
    .await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_run_without_its_snapshot_writes_nothing(pool: PgPool) {
    RealHost::run(pool, "snapshot-fails", async |host| {
        let storage = Storage::start(host, "echo out of space >&2; exit 3").await;
        storage.confirm_host_key().await;
        let admin = Admin::of(host).await;
        admin.queue_a_deletion().await;
        admin.set(Some(&storage.login)).await.unwrap();

        let why = admin.take_now(&storage.login).await.unwrap_err();
        assert!(matches!(why, ApiError::BadGateway(_)), "{why:?}");

        let (outcome, detail) = admin.maintain().await;
        assert_eq!(outcome, MaintenanceOutcome::Failed);
        let detail = detail.unwrap();
        assert!(detail.contains("nothing was written"), "{detail}");
        assert!(detail.contains("exit code 3: out of space"), "{detail}");
        assert_eq!(host.archives().await.unwrap(), ["web-1", "web-2"]);
        assert_eq!(admin.status().await.pending_deletions.len(), 1);

        // Without the setting the run goes ahead as before.
        assert_eq!(admin.set(None).await.unwrap(), None);
        assert_eq!(admin.maintain().await, (MaintenanceOutcome::Ok, None));
        assert_eq!(host.archives().await.unwrap(), ["web-2"]);
        let alerts = host.alerts().await;
        assert_eq!(alerts.len(), 1, "{alerts:?}");
    })
    .await;
}

/// The short run that only carries out deletions writes too, so it needs its
/// snapshot as much as the full one does.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn deletions_alone_wait_for_their_snapshot_too(pool: PgPool) {
    RealHost::run(pool, "snapshot-deletion", async |host| {
        let at = host.dir.path().display();
        let command =
            format!("cat {at}/space >&2 || exit 3; cp -r {at}/repo {at}/snap && echo tank@one");
        let storage = Storage::start(host, &command).await;
        storage.confirm_host_key().await;
        let admin = Admin::of(host).await;
        admin.queue_a_deletion().await;
        host.backup("web-3", "wednesday").await.unwrap();
        host.sync().await;
        admin.set(Some(&storage.login)).await.unwrap();

        maintenance::deletion::carry_out(&host.state, host.repo_id, "admin").await;
        host.settled().await;

        let status = admin.status().await;
        let run = status.recent_runs.first().unwrap();
        assert_eq!(run.kind, MaintenanceRunKind::Deletion);
        assert_eq!(run.outcome, MaintenanceOutcome::Failed);
        assert_eq!(
            host.archives().await.unwrap(),
            ["web-1", "web-2", "web-3"],
            "nothing was written"
        );
        let [waiting] = status.pending_deletions.as_slice() else {
            panic!("one deletion is left: {:?}", status.pending_deletions);
        };
        let why = waiting.waiting_reason.as_deref().unwrap();
        assert!(why.contains("no storage snapshot was taken"), "{why}");
        let recorded = sqlx::query_scalar!(
            "SELECT message FROM system_events WHERE event_type = 'archive_delete_failed'"
        )
        .fetch_all(&host.state.pool)
        .await
        .unwrap();
        assert!(
            matches!(recorded.as_slice(), [message] if message.contains(why)),
            "{recorded:?}"
        );

        // The next deletion's run takes the one left waiting along.
        tokio::fs::write(host.path("space"), "").await.unwrap();
        admin.queue("web-2").await;
        maintenance::deletion::carry_out(&host.state, host.repo_id, "admin").await;
        host.settled().await;

        assert_eq!(host.archives().await.unwrap(), ["web-3"]);
        let snapshot = host.path("snap").to_string_lossy().into_owned();
        let taken = tokio::fs::metadata(&snapshot).await.unwrap();
        assert!(taken.is_dir(), "the snapshot was taken");
    })
    .await;
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_snapshot_login_that_cannot_work_is_refused(pool: PgPool) {
    RealHost::run(pool, "snapshot-login", async |host| {
        let admin = Admin::of(host).await;
        let status = admin.status().await;
        let repo = db::get_repo_by_id(&host.state.pool, host.repo_id)
            .await
            .unwrap();
        let own = SnapshotLogin {
            ssh_host: format!(" {} ", status.login.ssh_host),
            ssh_port: ssh_port(repo.ssh_port).unwrap(),
            ssh_user: status.login.ssh_user,
        };
        let other = SnapshotLogin {
            ssh_user: "snap".to_owned(),
            ..own.clone()
        };
        let incomplete = [
            SnapshotLogin {
                ssh_host: " ".to_owned(),
                ..other.clone()
            },
            SnapshotLogin {
                ssh_user: "two words".to_owned(),
                ..other.clone()
            },
            SnapshotLogin {
                ssh_port: 0,
                ..other.clone()
            },
        ];

        for login in incomplete.iter().chain([&own]) {
            let refused = admin.set(Some(login)).await;
            assert!(
                matches!(refused, Err(ApiError::BadRequest(_))),
                "{login:?}: {refused:?}"
            );
        }

        db::append_only::delete_maintenance(&host.state.pool, host.repo_id)
            .await
            .unwrap();
        let refused = admin.set(None).await;
        assert!(matches!(refused, Err(ApiError::Conflict(_))), "{refused:?}");
    })
    .await;
}
