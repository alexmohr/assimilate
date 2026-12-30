// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A real repository host for tests: OpenSSH's sshd on the loopback address,
//! serving a real borg repository the way an append-only login does, and the
//! server and an agent that use it. What borg writes, and what it refuses to
//! open, is what undoing deletes depends on, so no stand-in will do.

use std::{path::PathBuf, process::Stdio, time::Duration};

use serde_json::Value;
use sqlx::PgPool;
use tokio::process::{Child, Command};

use crate::{
    AppState, db,
    ssh::{TEST_KEY_DIR, authorized_keys, keys},
    test_support::{build_test_state, generate_ed25519_key, install_fake_borg},
};

pub(crate) const PASSPHRASE: &str = "secret";

/// The host, the repository on it and everyone who uses it.
pub(crate) struct RealHost {
    pub(crate) state: AppState,
    pub(crate) repo_id: i64,
    /// Holds everything: the server's keys, the host's files and the agent's.
    pub(crate) dir: tempfile::TempDir,
    pub(crate) url: String,
    /// Where sshd listens.
    pub(crate) port: u16,
    channel_id: i64,
    _sshd: Child,
    _server_borg: (tempfile::TempDir, crate::borg::TestBinaryOverrideGuard),
    /// The `PATH` that has borg on it.
    pub(crate) borg_path: String,
}

pub(super) async fn free_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

pub(super) async fn login() -> String {
    let output = Command::new("id").arg("-un").output().await.unwrap();
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn ssh_command(key: &str) -> String {
    format!(
        "ssh -o BatchMode=yes -o LogLevel=ERROR -o StrictHostKeyChecking=no -o \
         UserKnownHostsFile=/dev/null -o IdentityAgent=none -o IdentitiesOnly=yes -i {key}"
    )
}

/// The `PATH`, after the directory of the borg `ASSIMILATE_TEST_BORG` names, if
/// it names one: CI keeps borg off the `PATH`, where other tests expect none.
fn path_with_borg() -> String {
    let borg = std::env::var_os("ASSIMILATE_TEST_BORG").map(std::path::PathBuf::from);
    let named = borg.iter().filter_map(|borg| borg.parent());
    let path = std::env::var_os("PATH").unwrap();
    let all = named.map(Into::into).chain(std::env::split_paths(&path));
    let joined = std::env::join_paths(all).unwrap();
    joined.into_string().unwrap()
}

pub(super) async fn until_answered(port: u16) {
    let mut tries = 0u32;
    while tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_err()
    {
        tries = tries.saturating_add(1);
        assert!(tries < 100, "sshd does not answer");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl RealHost {
    /// Runs `test` with a repository named `name` that is append-only for
    /// the agents. The tests that do must hold the borg binary gate.
    pub(crate) async fn run(pool: PgPool, name: &str, test: impl AsyncFnOnce(&Self)) {
        let _gate = crate::borg::acquire_test_binary_gate().await;
        let dir = tempfile::tempdir().unwrap();
        let keys = dir.path().join("keys");
        tokio::fs::create_dir(&keys).await.unwrap();
        TEST_KEY_DIR
            .scope(keys, async {
                let host = Self::start(pool, name, dir).await;
                Box::pin(test(&host)).await;
                host.forget().await;
            })
            .await;
    }

    /// Removes what the server's borg remembers of the repository: like in
    /// production it uses the default directories. The agent's are in `dir`.
    async fn forget(&self) {
        let home = std::env::home_dir().unwrap();
        let id = self.repository_id().await;
        for memory in [".config/borg/security", ".cache/borg"] {
            drop(tokio::fs::remove_dir_all(home.join(memory).join(&id)).await);
        }
    }

    async fn start(pool: PgPool, name: &str, dir: tempfile::TempDir) -> Self {
        let root = dir.path();
        let write = async |path: &str, text: String| {
            let path = root.join(path);
            tokio::fs::write(&path, text).await.unwrap();
            let mode = std::os::unix::fs::PermissionsExt::from_mode(0o600);
            tokio::fs::set_permissions(&path, mode).await.unwrap();
        };
        let lf = ssh_key::LineEnding::LF;
        let backup = generate_ed25519_key();
        let host_key = generate_ed25519_key();
        write(
            "keys/id_ed25519",
            backup.to_openssh(lf).unwrap().to_string(),
        )
        .await;
        let mut public = backup.public_key().clone();
        public.set_comment("assimilate-server");
        write("keys/id_ed25519.pub", public.to_openssh().unwrap()).await;
        write("host_key", host_key.to_openssh(lf).unwrap().to_string()).await;
        let maintenance = keys::ensure_maintenance_key().await.unwrap();
        let repo_path = root.join("repo").to_string_lossy().into_owned();
        // Where SFTP starts, with `.ssh/authorized_keys` leading to the file
        // sshd reads: whoever runs the tests keeps their own.
        tokio::fs::create_dir(root.join("home")).await.unwrap();
        tokio::fs::symlink(root, root.join("home/.ssh"))
            .await
            .unwrap();
        write(
            "authorized_keys",
            format!(
                "{}\n{}\n",
                authorized_keys::restricted_line(
                    backup.public_key(),
                    None,
                    std::slice::from_ref(&repo_path)
                )
                .unwrap(),
                authorized_keys::maintenance_line(maintenance.public_key()),
            ),
        )
        .await;

        let port = free_port().await;
        let at = root.display();
        let path = path_with_borg();
        write(
            "sshd_config",
            format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {at}/host_key\nAuthorizedKeysFile \
                 {at}/authorized_keys\nStrictModes no\nPidFile none\nUsePAM \
                 no\nPasswordAuthentication no\nPermitRootLogin yes\nSubsystem sftp internal-sftp \
                 -d {at}/home\nSetEnv PATH={path}\n"
            ),
        )
        .await;
        // From OpenSSH 9.8 on, sshd turns an address away for a while after
        // failed logins, which some tests make on purpose. Older ones do not
        // know the option.
        let no_penalties = ["-o", "PerSourcePenalties=no"];
        let known = Command::new("/usr/sbin/sshd")
            .args(["-t", "-f"])
            .arg(root.join("sshd_config"))
            .args(no_penalties)
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success());
        let no_penalties = known.then_some(no_penalties).into_iter().flatten();
        let sshd = Command::new("/usr/sbin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(root.join("sshd_config"))
            .args(no_penalties)
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .expect("the tests with a real repository host need OpenSSH's sshd");
        until_answered(port).await;

        // Without an SSH agent the server's borg has no backup key to offer,
        // so it is given the file; the maintenance key it names itself.
        // Two borgs that open a new repository at once can leave a lock behind,
        // which borg only breaks where a host keeps its id.
        let server_borg = install_fake_borg(&format!(
            "#!/bin/sh\ncase \"$BORG_RSH\" in\n*IdentityAgent=none*) ;;\n*) BORG_RSH=\"$BORG_RSH \
             -o IdentityAgent=none -o IdentitiesOnly=yes -i {at}/keys/id_ed25519\" \
             ;;\nesac\nexport BORG_RSH\nBORG_HOST_ID=server PATH='{path}' exec borg \"$@\"\n"
        ))
        .await;

        let state = build_test_state(pool, b"undo-deletes");
        let user = login().await;
        let url = shared::types::build_repo_url(&user, "127.0.0.1", port, &repo_path);
        let host_key = host_key.public_key().to_openssh().unwrap();
        let repo_id = Self::add_repo(&state, name, &repo_path, &user, port, &host_key).await;
        let host = Self {
            channel_id: Self::add_channel(&state.pool).await,
            state,
            repo_id,
            url,
            port,
            _sshd: sshd,
            _server_borg: server_borg,
            borg_path: path,
            dir,
        };
        host.host_borg(&["init", "-e", "repokey-blake2", &repo_path])
            .await;
        host
    }

    async fn add_repo(
        state: &AppState,
        name: &str,
        repo_path: &str,
        user: &str,
        port: u16,
        host_key: &str,
    ) -> i64 {
        let passphrase =
            shared::crypto::encrypt_passphrase(PASSPHRASE, &state.encryption_key).unwrap();
        let repo = db::insert_repo(
            &state.pool,
            &db::InsertRepoParams {
                name,
                repo_path,
                ssh_user: user,
                ssh_host: "127.0.0.1",
                ssh_port: i32::from(port),
                passphrase_encrypted: &passphrase,
                compression: "lz4",
                encryption: "repokey-blake2",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        db::update_repo_ssh_host_key(&state.pool, repo.id, host_key)
            .await
            .unwrap();
        db::append_only::upsert_login(&state.pool, repo.repo_host_id, user)
            .await
            .unwrap();
        db::append_only::ensure_maintenance(&state.pool, repo.id, None)
            .await
            .unwrap();
        repo.id
    }

    /// Creates another repository on the same login, in the directory `name`.
    /// Returns its id and URL.
    pub(crate) async fn add_sibling(&self, name: &str) -> (i64, String) {
        let path = self.path(name).to_string_lossy().into_owned();
        self.host_borg(&["init", "-e", "repokey-blake2", &path])
            .await;
        let (user, port) = (login().await, self.port);
        let host_key = tokio::fs::read_to_string(self.path("host_key")).await;
        let host_key = ssh_key::PrivateKey::from_openssh(host_key.unwrap()).unwrap();
        let host_key = host_key.public_key().to_openssh().unwrap();
        let id = Self::add_repo(&self.state, name, &path, &user, port, &host_key).await;
        let url = shared::types::build_repo_url(&user, "127.0.0.1", port, &path);
        (id, url)
    }

    /// A channel that hears about vanished archives and failed checks.
    async fn add_channel(pool: &PgPool) -> i64 {
        let channel_id = sqlx::query_scalar!(
            "INSERT INTO notification_channels (name, channel_type, config) VALUES ('hook', \
             'webhook', $1) RETURNING id",
            serde_json::json!({ "url": "http://127.0.0.1:9/" }),
        )
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query!(
            "INSERT INTO notification_rules (channel_id, event_type) VALUES ($1, \
             'archives_vanished'), ($1, 'check_failed')",
            channel_id,
        )
        .execute(pool)
        .await
        .unwrap();
        channel_id
    }

    /// Runs borg on the host itself, with full access.
    pub(crate) async fn host_borg(&self, args: &[&str]) -> String {
        self.borg("host", "", args).await.expect("borg on the host")
    }

    /// Runs borg on the host as someone who never used the repository.
    pub(crate) async fn host_borg_afresh(&self, args: &[&str]) -> String {
        let nobody = self.path("nobody");
        drop(tokio::fs::remove_dir_all(&nobody).await);
        self.borg("nobody", "", args)
            .await
            .expect("borg on the host")
    }

    /// Runs borg on the agent's machine, with the agents' key.
    pub(crate) async fn agent_borg(&self, args: &[&str]) -> Result<String, String> {
        let key = self.path("keys/id_ed25519");
        self.borg("agent", &ssh_command(&key.to_string_lossy()), args)
            .await
    }

    async fn borg(&self, who: &str, rsh: &str, args: &[&str]) -> Result<String, String> {
        let output = Command::new("borg")
            .args(args)
            .env("PATH", &self.borg_path)
            .env("BORG_BASE_DIR", self.path(who))
            .env("BORG_PASSPHRASE", PASSPHRASE)
            .env("BORG_RSH", rsh)
            .env("BORG_REPO", &self.url)
            .output()
            .await
            .expect("the tests with a real repository host need borg");
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    /// Backs `content` up as the archive `name`, from the agent.
    pub(crate) async fn backup(&self, name: &str, content: &str) -> Result<(), String> {
        let source = self.path("source");
        tokio::fs::write(&source, content).await.unwrap();
        self.agent_borg(&["create", &format!("::{name}"), &source.to_string_lossy()])
            .await
            .map(drop)
    }

    /// The archives the agent finds in the repository.
    pub(crate) async fn archives(&self) -> Result<Vec<String>, String> {
        let listed = self.agent_borg(&["list", "--short"]).await?;
        Ok(listed.lines().map(str::to_owned).collect())
    }

    /// What the server does after a backup, reading the new archives' files
    /// in the background included: borg holds the repository's lock for that.
    pub(crate) async fn sync(&self) {
        crate::api::repos::sync_new_archives(&self.state, self.repo_id, None)
            .await
            .unwrap();
        self.settled().await;
    }

    pub(crate) fn path(&self, path: &str) -> PathBuf {
        self.dir.path().join(path)
    }

    /// borg's id of the repository.
    pub(crate) async fn repository_id(&self) -> String {
        let config = tokio::fs::read_to_string(self.path("repo/config")).await;
        let config = config.unwrap();
        let id = config.lines().find_map(|line| line.strip_prefix("id = "));
        id.unwrap().to_owned()
    }

    /// What the notification channel was sent, oldest first: the type and
    /// the message of each event.
    pub(crate) async fn alerts(&self) -> Vec<(String, String)> {
        // Each delivery is a task of its own, which records it when it is done.
        self.settled().await;
        let left = self
            .state
            .task_registry
            .shutdown(Duration::from_mins(2))
            .await;
        assert_eq!(left, 0, "deliveries are still running");
        let sent = sqlx::query!(
            "SELECT event_type, payload FROM notification_deliveries WHERE channel_id = $1 ORDER \
             BY id",
            self.channel_id,
        )
        .fetch_all(&self.state.pool)
        .await
        .unwrap();
        sent.into_iter()
            .map(|delivery| {
                let message = delivery
                    .payload
                    .get("error_message")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                (delivery.event_type, message.to_owned())
            })
            .collect()
    }

    /// Waits for what a request left running.
    pub(crate) async fn settled(&self) {
        self.state
            .background_task_tracker
            .assert_idle(Duration::from_mins(2))
            .await;
    }
}
