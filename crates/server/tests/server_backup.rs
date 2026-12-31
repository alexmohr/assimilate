// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Loses a server and gets it back: the real binary backs itself up with the
//! real borg and `pg_dump`, everything it had is thrown away, and
//! `server recover` rebuilds it.
//!
//! Needs borg and `PostgreSQL` client programs as new as the database server,
//! on the `PATH` or named by `ASSIMILATE_TEST_BORG`, `PG_DUMP_BINARY` and
//! `PG_RESTORE_BINARY`.
//!
//! Run with: `DATABASE_URL=postgres://... cargo test -p server --test server_backup -- --ignored`

#![cfg(all(test, unix))]

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Output, Stdio},
    time::Duration,
};

use futures_util::{SinkExt as _, StreamExt as _};
use reqwest::{Method, StatusCode, header};
use serde_json::{Value, json};
use shared::{
    agent_channel::{
        ChannelPrivateKey, ChannelPublicKey,
        ws::{DecryptedStream, EncryptedSink, TungsteniteCodec, initiate},
    },
    protocol::{AgentToServer, ServerToAgent},
    types::AgentConfig,
};
use sqlx::{ConnectOptions as _, PgPool};
use tokio::process::{Child, Command};
use tokio_tungstenite::tungstenite::Message;

const SECRET: &str = "the-secret-key-of-the-server-that-gets-lost";
const PASSWORD: &str = "the-admins-password";
const RECOVERY_PASSPHRASE: &str = "correct horse battery staple";
const REPO_PASSPHRASE: &str = "the-passphrase-of-the-repository";
const AGENT_TOKEN: &str = "the-token-the-agent-was-enrolled-with";

/// The repository host's pinned key, which nothing here ever checks.
const HOST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGvMw1rotrN849Iokftp7VazjY99ANExkCp7T8bNUt/c";

/// Runs what borg wants run on the repository host right here.
const SSH: &str =
    "#!/bin/sh\nwhile [ $# -gt 0 ] && [ \"$1\" != borg ]; do shift; done\nexec \"$@\"\n";

/// One installation of the server: its files, but not its database.
struct Machine {
    dir: tempfile::TempDir,
    database_url: String,
}

#[cfg(test)]
impl Machine {
    async fn new(pool: &PgPool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in ["bin", "home", "ssh", "tmp"] {
            tokio::fs::create_dir(dir.path().join(name)).await.unwrap();
        }
        let ssh = dir.path().join("bin/ssh");
        tokio::fs::write(&ssh, SSH).await.unwrap();
        tokio::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        if let Some(borg) = std::env::var_os("ASSIMILATE_TEST_BORG") {
            let link = dir.path().join("bin/borg");
            tokio::fs::symlink(borg, link).await.unwrap();
        }
        Self {
            dir,
            database_url: pool.connect_options().to_url_lossy().to_string(),
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// The server binary, in this machine's environment.
    fn server(&self) -> Command {
        let path = std::env::var("PATH").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
        command
            .env("PATH", format!("{}:{path}", self.path("bin").display()))
            .env("HOME", self.path("home"))
            .env("TMPDIR", self.path("tmp"))
            .env("SSH_KEY_DIR", self.path("ssh"))
            .env("DATABASE_URL", &self.database_url)
            .env("ASSIMILATE_BIND_ADDR", "127.0.0.1:0")
            .env("ASSIMILATE_LISTEN_ADDR_FILE", self.path("server.addr"))
            .env("NO_COLOR", "1")
            .env_remove("ASSIMILATE_SECRET_KEY")
            .env_remove("SSH_AUTH_SOCK")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        command
    }

    /// Starts serving with `secret` and logs in.
    async fn serve(&self, secret: &str) -> Serving {
        let log = tokio::fs::File::create(self.path("server.log"))
            .await
            .unwrap()
            .into_std()
            .await;
        let process = self
            .server()
            .env("ASSIMILATE_SECRET_KEY", secret)
            .env("ASSIMILATE_INITIAL_ADMIN_PASSWORD", PASSWORD)
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        let file = self.path("server.addr");
        let announced = async {
            while !tokio::fs::try_exists(&file).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        if tokio::time::timeout(Duration::from_mins(2), announced)
            .await
            .is_err()
        {
            panic!("the server does not start: {}", self.log().await);
        }
        let address = tokio::fs::read_to_string(&file).await.unwrap();
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let login = client
            .post(format!("http://{address}/api/auth/login"))
            .json(&json!({"username": "admin", "password": PASSWORD}))
            .send()
            .await
            .unwrap();
        assert_eq!(login.status(), StatusCode::OK);
        let cookies: Vec<&str> = login
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|cookie| cookie.to_str().ok()?.split(';').next())
            .collect();
        Serving {
            process,
            log: self.path("server.log"),
            cookie: cookies.join("; "),
            address,
            client,
        }
    }

    async fn log(&self) -> String {
        tokio::fs::read_to_string(self.path("server.log"))
            .await
            .unwrap_or_default()
    }

    /// Runs one of the server's commands with the kit and its passphrase.
    async fn command(&self, args: &[&str]) -> Output {
        self.recovery(args).output().await.unwrap()
    }

    /// The server binary with `args`, this machine's kit and its passphrase.
    fn recovery(&self, args: &[&str]) -> Command {
        let mut command = self.server();
        command
            .args(args)
            .arg("--kit")
            .arg(self.path("kit.json"))
            .env("ASSIMILATE_RECOVERY_PASSPHRASE", RECOVERY_PASSPHRASE);
        command
    }
}

struct Serving {
    process: Child,
    log: PathBuf,
    cookie: String,
    address: String,
    client: reqwest::Client,
}

#[cfg(test)]
impl Serving {
    async fn api(&self, method: Method, path: &str, body: Option<Value>) -> Value {
        let mut request = self
            .client
            .request(method, format!("http://{}{path}", self.address))
            .header(header::COOKIE, &self.cookie);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap_or(Value::Null)
    }

    async fn server_backup(&self) -> Value {
        self.api(Method::GET, "/api/server-backup", None).await
    }

    async fn finish_backup(&self) -> Value {
        for _ in 0..600 {
            let status = self.server_backup().await;
            if at(&status, "/running") == false && at(&status, "/runs/0/outcome").is_string() {
                return status;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        panic!("the server backup does not end");
    }

    /// Connects like the agent on `web-1`, which only trusts the server key
    /// it was enrolled with, and returns the configuration it gets.
    async fn connect_agent(&self, pinned: &ChannelPublicKey) -> AgentConfig {
        let (socket, _) =
            tokio_tungstenite::connect_async(format!("ws://{}/ws/agent", self.address))
                .await
                .unwrap();
        let (mut sink, mut stream) = socket.split();
        let (sealer, opener) =
            initiate::<TungsteniteCodec, _, _, _>(&mut sink, &mut stream, pinned)
                .await
                .unwrap();
        let mut sink = EncryptedSink::<TungsteniteCodec, _>::new(sink, sealer);
        let mut stream = DecryptedStream::<TungsteniteCodec, _>::new(stream, opener);
        let hello = AgentToServer::Hello {
            hostname: "web-1".to_owned(),
            token: AGENT_TOKEN.to_owned(),
            agent_version: "1.0.0".to_owned(),
            agent_git_sha: None,
            agent_build_time: None,
            agent_commit_count: None,
            supports_restart: false,
            restart_unavailable_reason: None,
            instance_id: None,
            snapshot_tools: Vec::new(),
            vss_snapshots: false,
            borg: None,
            running_backups: None,
        };
        let hello = serde_json::to_string(&hello).unwrap();
        sink.send(Message::Text(hello.into())).await.unwrap();
        let configured = async {
            loop {
                let message = stream.next().await.expect("the server lets the agent in");
                let text = message.unwrap().into_text().unwrap();
                if let Ok(ServerToAgent::ConfigUpdate(config)) = serde_json::from_str(&text) {
                    return config.config;
                }
            }
        };
        let Ok(config) = tokio::time::timeout(Duration::from_secs(30), configured).await else {
            let log = tokio::fs::read_to_string(&self.log).await.unwrap();
            panic!("the server does not configure the agent: {log}");
        };
        config
    }

    async fn stop(mut self) {
        let pid = self.process.id().unwrap().to_string();
        let asked = Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .await
            .unwrap();
        assert!(asked.success());
        tokio::time::timeout(Duration::from_mins(1), self.process.wait())
            .await
            .expect("the server stops")
            .unwrap();
    }
}

/// An encrypted repository in `dir`.
#[cfg(test)]
async fn init_repo(dir: &Path) -> String {
    let repo = dir.join("repo").display().to_string();
    let borg = std::env::var_os("ASSIMILATE_TEST_BORG").unwrap_or_else(|| "borg".into());
    let init = Command::new(borg)
        .args(["init", "--encryption", "repokey-blake2", &repo])
        .env("BORG_PASSPHRASE", REPO_PASSPHRASE)
        .env("BORG_BASE_DIR", dir)
        .output()
        .await
        .expect("borg is installed");
    assert!(init.status.success(), "{init:?}");
    repo
}

/// Gives the server a repository, a host with an agent, and a schedule.
/// Returns the repository's ID.
#[cfg(test)]
async fn set_up(pool: &PgPool, repo_path: &str) -> i64 {
    let key = shared::crypto::derive_key(SECRET.as_bytes()).unwrap();
    let passphrase = shared::crypto::encrypt_passphrase(REPO_PASSPHRASE, &key).unwrap();
    let repo_id = server::db::insert_repo(
        pool,
        &server::db::InsertRepoParams {
            name: "offsite",
            repo_path,
            ssh_user: "borg",
            ssh_host: "backup.test",
            ssh_port: 22,
            passphrase_encrypted: &passphrase,
            compression: "lz4",
            encryption: "repokey-blake2",
            owner_id: None,
            sync_schedule: None,
        },
    )
    .await
    .unwrap()
    .id;
    sqlx::query!("UPDATE repo_hosts SET ssh_host_key = $1", HOST_KEY)
        .execute(pool)
        .await
        .unwrap();
    let token_hash = bcrypt::hash(AGENT_TOKEN, 4).unwrap();
    sqlx::query!(
        "WITH agent AS (INSERT INTO agents (hostname, agent_token_hash) VALUES ('web-1', $1) \
         RETURNING id), schedule AS (INSERT INTO schedules (name, cron_expression) VALUES \
         ('nightly', '0 2 * * *') RETURNING id), destination AS (INSERT INTO schedule_repos \
         (schedule_id, repo_id) SELECT id, $2 FROM schedule) INSERT INTO schedule_targets \
         (schedule_id, agent_id) SELECT schedule.id, agent.id FROM schedule, agent",
        token_hash,
        repo_id
    )
    .execute(pool)
    .await
    .unwrap();
    repo_id
}

/// The value `pointer` leads to, which is null where there is none.
#[cfg(test)]
fn at<'a>(value: &'a Value, pointer: &str) -> &'a Value {
    value.pointer(pointer).unwrap_or(&Value::Null)
}

#[cfg(test)]
fn names(list: &Value, field: &str) -> Vec<String> {
    list.as_array()
        .or_else(|| list.get("items")?.as_array())
        .unwrap_or_else(|| panic!("a list: {list}"))
        .iter()
        .filter_map(|item| Some(item.get(field)?.as_str()?.to_owned()))
        .collect()
}

/// What the server says when `args` cannot work, with the passphrase and a kit
/// that is none.
#[cfg(test)]
async fn refusal(args: &[&str], passphrase: Option<&str>) -> String {
    let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
    command
        .args(args)
        .env_remove("DATABASE_URL")
        .env_remove("ASSIMILATE_RECOVERY_PASSPHRASE")
        .envs(passphrase.map(|passphrase| ("ASSIMILATE_RECOVERY_PASSPHRASE", passphrase)))
        .stdin(Stdio::null());
    let output = command.output().await.unwrap();
    assert!(!output.status.success(), "{output:?}");
    String::from_utf8(output.stderr).unwrap()
}

#[tokio::test]
async fn a_recovery_command_says_what_it_is_missing() {
    let said = refusal(&["recover"], None).await;
    assert!(
        said.contains("set ASSIMILATE_RECOVERY_PASSPHRASE"),
        "{said}"
    );

    let args = ["recovery-secret", "--kit", "/no/such/kit.json"];
    let said = refusal(&args, Some(RECOVERY_PASSPHRASE)).await;
    assert!(said.contains("could not read the recovery kit"), "{said}");

    let said = refusal(&["recovery-secret"], Some(RECOVERY_PASSPHRASE)).await;
    assert!(said.contains("not a recovery kit"), "{said}");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires DATABASE_URL"]
async fn a_lost_server_comes_back_from_its_backup_and_the_recovery_kit(pool: PgPool) {
    let storage = tempfile::tempdir().unwrap();
    let repo_path = init_repo(storage.path()).await;
    let lost = Machine::new(&pool).await;
    let old_key = lost.path("ssh/id_ed25519");
    tokio::fs::write(&old_key, "the old private key")
        .await
        .unwrap();
    tokio::fs::set_permissions(&old_key, std::fs::Permissions::from_mode(0o600))
        .await
        .unwrap();
    let server = lost.serve(SECRET).await;
    let repo_id = set_up(&pool, &repo_path).await;
    let pinned = ChannelPrivateKey::derive(SECRET.as_bytes())
        .unwrap()
        .public_key()
        .unwrap();
    server.connect_agent(&pinned).await;

    // The admin takes the kit away, and the server backs itself up.
    let settings = json!({
        "enabled": true, "cron_expression": "0 3 * * *",
        "keep_daily": 7, "keep_weekly": 4, "keep_monthly": 6, "repo_ids": [repo_id],
    });
    server
        .api(Method::PUT, "/api/server-backup", Some(settings))
        .await;
    let passphrase = json!({"passphrase": RECOVERY_PASSPHRASE});
    let kit = server
        .api(
            Method::POST,
            "/api/server-backup/recovery-kit",
            Some(passphrase),
        )
        .await;
    server
        .api(Method::POST, "/api/server-backup/run", None)
        .await;
    let status = server.finish_backup().await;
    assert_eq!(at(&status, "/health"), "current", "{status}");
    let status = server.server_backup().await;
    assert_eq!(at(&status, "/recovery_kit/state"), "current", "{status}");
    server.stop().await;
    let mut left = tokio::fs::read_dir(lost.path("tmp")).await.unwrap();
    assert!(
        left.next_entry().await.unwrap().is_none(),
        "staged files stay behind"
    );
    for secret in [SECRET, RECOVERY_PASSPHRASE, REPO_PASSPHRASE] {
        assert!(!lost.log().await.contains(secret));
    }

    // Everything but the repository is lost.
    drop(lost);
    sqlx::query!("DROP SCHEMA public CASCADE")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query!("CREATE SCHEMA public")
        .execute(&pool)
        .await
        .unwrap();

    // Somebody who knows the repository's passphrase, as every agent there
    // does, puts the backup in once more under the name of a newer one.
    let borg = async |args: &[&str]| {
        let borg = std::env::var_os("ASSIMILATE_TEST_BORG").unwrap_or_else(|| "borg".into());
        let output = Command::new(borg)
            .args(args)
            .current_dir(storage.path())
            .env("BORG_PASSPHRASE", REPO_PASSPHRASE)
            .env("BORG_BASE_DIR", storage.path())
            .env("BORG_RELOCATED_REPO_ACCESS_IS_OK", "yes")
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let genuine = borg(&["list", "--short", &repo_path]).await;
    let genuine = genuine.trim();
    borg(&["extract", &format!("{repo_path}::{genuine}")]).await;
    let forged = "assimilate-server:9999-01-01T00:00:00";
    let forged_archive = format!("{repo_path}::{forged}");
    borg(&["create", &forged_archive, "database.dump", "server.enc"]).await;

    let fresh = Machine::new(&pool).await;
    let kit = kit.get("content").and_then(Value::as_str).unwrap();
    tokio::fs::write(fresh.path("kit.json"), kit).await.unwrap();
    tokio::fs::write(fresh.path("ssh/id_ed25519"), "the new server's key")
        .await
        .unwrap();
    let secret = fresh.command(&["recovery-secret"]).await;
    let secret = String::from_utf8(secret.stdout).unwrap();
    assert_eq!(secret.trim(), SECRET);

    // A borg with another command line is refused, not run.
    let borg = fresh.path("borg-2");
    tokio::fs::write(&borg, "#!/bin/sh\necho 'borg 2.0.0b25'\n")
        .await
        .unwrap();
    tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
        .await
        .unwrap();
    let mut recover = fresh.recovery(&["recover"]);
    let refused = recover.env("BORG_BINARY", &borg).output().await.unwrap();
    let said = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(said.contains("borg 2.0.0b25 is not supported"), "{said}");

    let recovered = fresh.command(&["recover"]).await;
    let said = String::from_utf8_lossy(&recovered.stdout).into_owned();
    let logged = String::from_utf8_lossy(&recovered.stderr).into_owned();
    assert!(recovered.status.success(), "{said}{logged}");
    assert!(said.contains("in offsite"), "{said}");
    assert!(
        said.contains(&format!("the server from {genuine}")),
        "{said}"
    );
    assert!(said.contains(&format!("Passed over {forged}: ")), "{said}");
    for secret in [SECRET, RECOVERY_PASSPHRASE, REPO_PASSPHRASE] {
        assert!(!said.contains(secret) && !logged.contains(secret));
    }
    let key = fresh.path("ssh/id_ed25519");
    assert_eq!(
        tokio::fs::read_to_string(&key).await.unwrap(),
        "the old private key"
    );
    let mode = tokio::fs::metadata(&key)
        .await
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    // A second try must not touch the database that is in use now.
    let again = fresh.command(&["recover"]).await;
    assert!(!again.status.success());
    let said = String::from_utf8_lossy(&again.stderr);
    assert!(said.contains("the database is not empty"), "{said}");

    // The old password still logs in, and the agent with the key it pinned and
    // the token it has always had is let in.
    let server = fresh.serve(secret.trim()).await;
    let agents = server.api(Method::GET, "/api/agents", None).await;
    assert_eq!(names(&agents, "hostname"), ["web-1"]);
    let schedules = server.api(Method::GET, "/api/schedules", None).await;
    assert_eq!(names(&schedules, "name"), ["nightly"]);
    let config = server.connect_agent(&pinned).await;
    let repo = config.repos.first().unwrap();
    assert_eq!(repo.name, "offsite");
    assert_eq!(repo.passphrase, REPO_PASSPHRASE);
    assert_eq!(repo.schedules.len(), 1);
    let status = server.server_backup().await;
    assert_eq!(at(&status, "/enabled"), true, "{status}");
    assert_eq!(at(&status, "/recovery_kit/state"), "current", "{status}");
    server.stop().await;
}
