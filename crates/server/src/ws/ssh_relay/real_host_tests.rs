// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Certificates against OpenSSH's own `sshd`, `ssh` and `ssh-agent` and a real
//! borg: what a job's certificate opens, and everything it must not.

use std::{path::PathBuf, process::Output, time::Duration};

use futures_util::{sink, stream};
use shared::{
    append_only::{
        AppendOnlyStatusResponse, ReapplyAppendOnlyRequest, SetAppendOnlyRequest,
        SetCertificatesRequest,
    },
    time::{Timestamp, hours},
};
use sqlx::PgPool;
use tokio::{
    net::{UnixListener, UnixStream},
    process::{Child, Command},
};

use super::{
    tests::{hand_backup, violations},
    *,
};
use crate::{
    api::{
        append_only::{self, certificates as api},
        auth::{AuthUser, RequireAdmin},
    },
    db,
    error::ApiJson,
    maintenance::{
        self,
        real_host::{PASSPHRASE, RealHost},
    },
    ssh::{
        certificates::{Authority, Holder, Scope},
        keys,
    },
    test_support::insert_agent_schedule,
};

/// Printed by a command the host must not run.
const MARKER: &str = "opened-a-shell";

fn admin() -> RequireAdmin {
    RequireAdmin(AuthUser {
        user_id: 1,
        username: "admin".to_owned(),
        session_id: None,
        token: None,
    })
}

async fn switch(host: &RealHost, enabled: bool) -> AppendOnlyStatusResponse {
    let state = State(host.state.clone());
    let request = ApiJson(SetCertificatesRequest { enabled });
    api::set_certificates(state, admin(), Path(host.repo_id), request)
        .await
        .unwrap()
        .0
}

/// Whether the last check found nothing wrong.
fn is_healthy(status: &AppendOnlyStatusResponse) -> bool {
    status.setup_failure.is_none()
        && status.check.as_ref().is_some_and(|check| {
            check.backup_key_ok
                && check.maintenance_key_ok
                && check.restriction_in_place
                && check.error.is_none()
        })
}

async fn authorized_keys(host: &RealHost) -> String {
    tokio::fs::read_to_string(host.path("authorized_keys"))
        .await
        .unwrap()
}

/// An agent's machine. Its `ssh` reaches the server's SSH agent through a
/// relay of its own on every connection, as the agent lends it to borg.
struct Machine<'a> {
    host: &'a RealHost,
    id: i64,
    relayed: PathBuf,
    _ssh_agent: Child,
}

impl<'a> Machine<'a> {
    /// A machine with a schedule to the host's repository but no job, and the
    /// server's SSH agent with the key it borrows.
    async fn new(host: &'a RealHost) -> Self {
        let pool = &host.state.pool;
        let id = db::insert_agent(pool, "machine", None, "hash", None, None)
            .await
            .unwrap()
            .id;
        insert_agent_schedule(pool, host.repo_id, id, "machine").await;

        let (agent, relayed) = (host.path("server-agent"), host.path("relayed-agent"));
        let ssh_agent = Command::new("ssh-agent")
            .args(["-D", "-a"])
            .arg(&agent)
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        while UnixStream::connect(&agent).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let added = Command::new("ssh-add")
            .arg(host.path("keys/id_ed25519"))
            .env("SSH_AUTH_SOCK", &agent)
            .output()
            .await
            .unwrap();
        assert!(added.status.success(), "{added:?}");

        let listener = UnixListener::bind(&relayed).unwrap();
        let state = host.state.clone();
        tokio::spawn(crate::ssh::with_the_same_test_keys(async move {
            while let Ok((client, _)) = listener.accept().await {
                let (state, agent) = (state.clone(), agent.clone());
                tokio::spawn(crate::ssh::with_the_same_test_keys(async move {
                    let agent = UnixStream::connect(agent).await.unwrap();
                    relay_for(client, agent, &state, id).await;
                }));
            }
        }));
        Self {
            host,
            id,
            relayed,
            _ssh_agent: ssh_agent,
        }
    }

    async fn hand_backup(&self, repo_id: i64, run_id: &str) {
        hand_backup(&self.host.state.pool, self.id, repo_id, run_id).await;
    }

    async fn finish_backup(&self, repo_id: i64, run_id: &str) {
        db::repo_jobs::end_backup(&self.host.state.pool, self.id, repo_id, Some(run_id))
            .await
            .unwrap();
    }

    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .env("PATH", &self.host.borg_path)
            .env("SSH_AUTH_SOCK", &self.relayed)
            .env("HOME", self.host.path("machine-home"))
            .env("BORG_BASE_DIR", self.host.path("machine-borg"))
            .env("BORG_PASSPHRASE", PASSPHRASE)
            .env("BORG_RSH", format!("ssh {}", OPTIONS.join(" ")))
            .current_dir(self.host.dir.path());
        command
    }

    async fn borg<S: AsRef<std::ffi::OsStr>>(&self, args: &[S]) -> Result<String, String> {
        let output = self.command("borg").args(args).output().await.unwrap();
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).into_owned())
        } else {
            Err(String::from_utf8_lossy(&output.stderr).into_owned())
        }
    }

    /// Runs `ssh` with `extra` options before the host, and `command` there.
    async fn ssh(&self, extra: &[&str], command: &[&str]) -> Output {
        let user = self.host.url.strip_prefix("ssh://").unwrap();
        let user = user.split('@').next().unwrap();
        self.command("ssh")
            .args(OPTIONS)
            .args(["-p", &self.host.port.to_string()])
            .args(extra)
            .arg(format!("{user}@127.0.0.1"))
            .args(command)
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .unwrap()
    }

    /// Whether `ssh` with `extra` options gets the login refused.
    async fn login_is_refused(&self, extra: &[&str]) -> bool {
        let output = self.ssh(extra, &["echo", MARKER]).await;
        let stderr = String::from_utf8_lossy(&output.stderr);
        output.status.code() == Some(255) && stderr.contains("Permission denied (publickey")
    }
}

const OPTIONS: [&str; 6] = [
    "-oBatchMode=yes",
    "-oLogLevel=ERROR",
    "-oStrictHostKeyChecking=no",
    "-oUserKnownHostsFile=/dev/null",
    "-oIdentityFile=none",
    "-oConnectTimeout=20",
];

/// Relays `client`'s SSH agent requests for agent `id` the way its WebSocket
/// does.
async fn relay_for(client: UnixStream, agent: UnixStream, state: &AppState, id: i64) {
    let (read, write) = client.into_split();
    let requests = stream::unfold(read, |mut read| async {
        let mut bytes = vec![0; 4096];
        let len = read.read(&mut bytes).await.ok().filter(|len| *len > 0)?;
        bytes.truncate(len);
        let frame = Ok::<_, std::io::Error>(Message::Binary(bytes.into()));
        Some((frame, read))
    });
    let replies = sink::unfold(write, |mut write, reply: Message| async {
        write.write_all(&reply.into_data()).await?;
        Ok::<_, std::io::Error>(write)
    });
    let destinations = db::list_relay_destinations_for_agent(&state.pool, id).await;
    let scope = RelayScope::new(destinations.unwrap(), "machine");
    let of = RelayAgent {
        state,
        id,
        hostname: "machine",
    };
    let ends = RelayEnds {
        shutdown: &state.shutdown_token,
        revoked: &CancellationToken::new(),
    };
    let (requests, replies) = (Box::pin(requests), Box::pin(replies));
    relay(replies, requests, agent, Session::new(scope), &of, ends).await;
}

#[ignore = "requires DATABASE_URL, sshd and borg"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_gets_a_certificate_for_its_repository_and_nothing_else(pool: PgPool) {
    RealHost::run(pool, "certified", async |host| {
        let machine = Machine::new(host).await;
        let (other_id, other_url) = host.add_sibling("other").await;
        let status = switch(host, true).await;
        assert!(is_healthy(&status), "{status:?}");
        let ca_line = status.certificate_authority.unwrap().authorized_keys_line;
        assert!(ca_line.starts_with("cert-authority,restrict ssh-ed25519 "));
        let keys = authorized_keys(host).await;
        assert!(keys.contains(&ca_line), "{keys}");
        assert!(!keys.contains("assimilate-server"), "{keys}");

        // Nothing without a job, and the admin hears of the attempt.
        assert!(machine.login_is_refused(&[]).await);
        let reported = violations(&host.state.pool).await;
        assert!(
            matches!(reported.as_slice(), [one] if one.contains("no job that needs a repository")),
            "{reported:?}"
        );

        // A backup and a restore with one.
        machine.hand_backup(host.repo_id, "run").await;
        tokio::fs::write(host.path("source"), "precious")
            .await
            .unwrap();
        let archive = format!("{}::first", host.url);
        machine.borg(&["create", &archive, "source"]).await.unwrap();
        tokio::fs::remove_file(host.path("source")).await.unwrap();
        machine.borg(&["extract", &archive]).await.unwrap();
        let restored = tokio::fs::read_to_string(host.path("source")).await;
        assert_eq!(restored.unwrap(), "precious");

        // No shell, no command, no file transfer, no terminal, no forwarding.
        for extra in [&[][..], &["-tt"]] {
            let shell = machine.ssh(extra, &["echo", MARKER]).await;
            let stdout = String::from_utf8_lossy(&shell.stdout);
            assert!(!stdout.contains(MARKER), "{shell:?}");
        }
        let sftp = machine.ssh(&["-s"], &["sftp"]).await;
        assert!(sftp.stdout.is_empty(), "{sftp:?}");
        let forward = ["-oExitOnForwardFailure=yes", "-R", "0:127.0.0.1:1", "-N"];
        let forward = machine.ssh(&forward, &[]).await;
        assert!(!forward.status.success(), "{forward:?}");

        // Not another repository on the same login, until its own job runs too.
        let refused = machine.borg(&["list", &other_url]).await.unwrap_err();
        assert!(refused.contains("Repository path not allowed"), "{refused}");
        machine.hand_backup(other_id, "other-run").await;
        insert_agent_schedule(&host.state.pool, other_id, machine.id, "other").await;
        let list = |url: &str| ["list".to_owned(), "--short".to_owned(), url.to_owned()];
        let (one, two) = (list(&host.url), list(&other_url));
        let (first, second) = tokio::join!(machine.borg(&one), machine.borg(&two));
        assert_eq!(
            (first.unwrap().trim(), second.unwrap().trim()),
            ("first", "")
        );
        machine.finish_backup(host.repo_id, "run").await;
        let refused = machine.borg(&["list", &host.url]).await.unwrap_err();
        assert!(refused.contains("Repository path not allowed"), "{refused}");
        machine.finish_backup(other_id, "other-run").await;
        assert!(machine.login_is_refused(&[]).await);
    })
    .await;
}

#[ignore = "requires DATABASE_URL, sshd and borg"]
#[sqlx::test(migrations = "./migrations")]
async fn the_key_alone_and_an_expired_certificate_are_refused(pool: PgPool) {
    RealHost::run(pool, "expired", async |host| {
        let machine = Machine::new(host).await;
        switch(host, true).await;

        let key = format!("-oIdentityFile={}", host.path("keys/id_ed25519").display());
        let only_file = ["-oIdentityAgent=none", "-oIdentitiesOnly=yes", key.as_str()];
        assert!(machine.login_is_refused(&only_file).await);

        // The same login with a certificate from the authority: the time it is
        // signed is all that differs.
        let ca = Authority::load(&host.state.pool, &host.state.encryption_key)
            .await
            .unwrap();
        let backup = keys::read_backup_public_key().await.unwrap();
        let (repo, now) = (host.path("repo"), Timestamp::now());
        let user = db::get_repo_by_id(&host.state.pool, host.repo_id).await;
        let user = user.unwrap().ssh_user;
        let refused_at = async |at: Timestamp, user: &str| {
            let scope = Scope {
                user,
                remote_borg: None,
                repo_paths: &[repo.to_string_lossy().into_owned()],
            };
            let signed = ca.sign_at(&backup, Holder::Check, scope, at).unwrap();
            let file = host.path("signed-cert.pub");
            tokio::fs::write(&file, signed.to_openssh().unwrap())
                .await
                .unwrap();
            let file = format!("-oCertificateFile={}", file.display());
            let extra = [&only_file[..], &[file.as_str()]].concat();
            machine.login_is_refused(&extra).await
        };
        assert!(!refused_at(now, &user).await);
        assert!(refused_at(now.saturating_sub(hours(1)), &user).await);
        assert!(refused_at(now.saturating_add(hours(1)), &user).await);
        assert!(refused_at(now, "someone-else").await);
    })
    .await;
}

#[ignore = "requires DATABASE_URL, sshd and borg"]
#[sqlx::test(migrations = "./migrations")]
async fn the_server_works_with_the_repository_as_before(pool: PgPool) {
    RealHost::run(pool, "servers", async |host| {
        host.backup("first", "one").await.unwrap();
        switch(host, true).await;

        host.sync().await;
        let archives = db::list_archive_names_for_repo(&host.state.pool, host.repo_id).await;
        assert_eq!(archives.unwrap().len(), 1);
        maintenance::run(&host.state, host.repo_id, "admin").await;
        let runs = db::append_only::list_recent_runs(&host.state.pool, host.repo_id, 1).await;
        let runs = runs.unwrap();
        let outcomes: Vec<_> = runs.iter().map(|run| run.outcome).collect();
        assert_eq!(
            outcomes,
            [shared::append_only::MaintenanceOutcome::Ok],
            "{runs:?}"
        );
        assert_eq!(violations(&host.state.pool).await, [] as [String; 0]);
    })
    .await;
}

#[ignore = "requires DATABASE_URL, sshd and borg"]
#[sqlx::test(migrations = "./migrations")]
async fn a_key_line_that_came_back_is_noticed_and_never_signed_with(pool: PgPool) {
    RealHost::run(pool, "came-back", async |host| {
        let machine = Machine::new(host).await;
        let original = authorized_keys(host).await;
        switch(host, true).await;
        let certified = authorized_keys(host).await;

        // As a backup of the file put back by hand, without the authority.
        tokio::fs::write(host.path("authorized_keys"), &original)
            .await
            .unwrap();
        machine.hand_backup(host.repo_id, "run").await;
        assert!(machine.login_is_refused(&[]).await);
        api::watch(&host.state, host.repo_id).await;
        api::watch(&host.state, host.repo_id).await;
        let reported = violations(&host.state.pool).await;
        assert!(
            matches!(reported.as_slice(), [one] if one.contains("without a certificate again")),
            "{reported:?}"
        );

        let reapply = ApiJson(ReapplyAppendOnlyRequest { password: None });
        let state = State(host.state.clone());
        let status = append_only::reapply_append_only(state, admin(), Path(host.repo_id), reapply)
            .await
            .unwrap();
        assert!(is_healthy(&status), "{status:?}");
        let now = authorized_keys(host).await;
        let sorted = |text: &str| {
            let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
            lines.sort();
            lines
        };
        assert_eq!(sorted(&now), sorted(&certified));
        machine.borg(&["list", &host.url]).await.unwrap();
    })
    .await;
}

#[ignore = "requires DATABASE_URL, sshd and borg"]
#[sqlx::test(migrations = "./migrations")]
async fn the_way_back_restricts_the_key_again(pool: PgPool) {
    RealHost::run(pool, "way-back", async |host| {
        let machine = Machine::new(host).await;
        switch(host, true).await;

        let status = switch(host, false).await;

        assert!(is_healthy(&status), "{status:?}");
        assert!(status.certificate_authority.is_none());
        let keys = authorized_keys(host).await;
        assert!(!keys.contains("cert-authority"), "{keys}");
        machine.hand_backup(host.repo_id, "run").await;
        machine.borg(&["list", &host.url]).await.unwrap();

        // Turning append-only off altogether works from certificates too.
        switch(host, true).await;
        let off = ApiJson(SetAppendOnlyRequest {
            enabled: false,
            password: None,
        });
        let state = State(host.state.clone());
        let status = append_only::set_append_only(state, admin(), Path(host.repo_id), off)
            .await
            .unwrap();
        assert!(
            !status.enabled && status.setup_failure.is_none(),
            "{status:?}"
        );
        let keys = authorized_keys(host).await;
        assert!(!keys.contains("cert-authority"), "{keys}");
        // The key was not on the host before append-only, so it stays limited to
        // the repository.
        assert!(
            keys.starts_with("command=\"borg serve --restrict-to-repository "),
            "{keys}"
        );
        machine.borg(&["list", &host.url]).await.unwrap();
    })
    .await;
}

#[ignore = "requires DATABASE_URL, sshd and borg"]
#[sqlx::test(migrations = "./migrations")]
async fn a_new_authority_replaces_the_old_one_on_the_hosts(pool: PgPool) {
    RealHost::run(pool, "replaced", async |host| {
        let machine = Machine::new(host).await;
        let before = switch(host, true).await.certificate_authority.unwrap();

        let regenerate = async || {
            api::regenerate_ssh_certificate_authority(State(host.state.clone()), admin())
                .await
                .unwrap()
                .0
        };
        let replaced = regenerate().await;

        assert_eq!(replaced.failed_repos, []);
        let line = replaced.authorized_keys_line.unwrap();
        assert_ne!(line, before.authorized_keys_line);
        let keys = authorized_keys(host).await;
        assert!(keys.contains(&line), "{keys}");
        assert!(!keys.contains(&before.authorized_keys_line), "{keys}");
        machine.hand_backup(host.repo_id, "run").await;
        machine.borg(&["list", &host.url]).await.unwrap();
        let shown = api::ssh_certificate_authority(State(host.state.clone()), admin()).await;
        assert_eq!(shown.unwrap().authorized_keys_line, Some(line));

        // A host that is not reached keeps the old one, and is named.
        sqlx::query!("UPDATE repo_hosts SET ssh_port = 1")
            .execute(&host.state.pool)
            .await
            .unwrap();
        let failed = regenerate().await.failed_repos;
        assert!(matches!(failed.as_slice(), [repo] if repo.id == host.repo_id));
        assert_eq!(authorized_keys(host).await, keys);
    })
    .await;
}
