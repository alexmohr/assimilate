// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Starts the server binary with weak, rotated and strong `ASSIMILATE_SECRET_KEY` values.
//!
//! Run with: `DATABASE_URL=postgres://... cargo test -p server --test secret_key -- --ignored`

#[cfg(test)]
mod tests {
    use std::{path::Path, process::Stdio, time::Duration};

    use shared::{
        agent_channel::ChannelPrivateKey,
        crypto::{decrypt_passphrase, derive_key, encrypt_passphrase},
    };
    use sqlx::{ConnectOptions as _, PgPool};
    use tokio::process::{Child, Command};

    const SHORT_SECRET: &str = "short-old-secret";
    const NEW_SECRET: &str = "a-new-secret-that-is-long-enough-to-be-accepted";

    /// The server on `database_url`, logging to `log` in `dir`, with only the given secrets set.
    fn server(dir: &Path, log: &str, database_url: &str, secrets: &[(&str, &str)]) -> Command {
        let log = tempfile::Builder::new()
            .prefix(log)
            .rand_bytes(0)
            .tempfile_in(dir)
            .unwrap();
        let (log, _) = log.keep().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_server"));
        command
            .env_remove("ASSIMILATE_SECRET_KEY")
            .env_remove("ASSIMILATE_PREVIOUS_SECRET_KEY")
            .env_remove("RUST_LOG")
            .env("DATABASE_URL", database_url)
            .env("SSH_KEY_DIR", dir)
            .envs(secrets.iter().copied())
            .stdin(Stdio::null())
            .stderr(log.try_clone().unwrap())
            .stdout(log)
            .kill_on_drop(true);
        command
    }

    async fn read_log(dir: &Path, log: &str) -> String {
        tokio::fs::read_to_string(dir.join(log)).await.unwrap()
    }

    /// Starts `command` on a free port and waits until it answers.
    async fn start(command: &mut Command) -> Child {
        let port = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let child = command
            .env("ASSIMILATE_BIND_ADDR", format!("127.0.0.1:{port}"))
            .spawn()
            .unwrap();
        let health = format!("http://127.0.0.1:{port}/api/health");
        let answers = async {
            while reqwest::get(&health).await.is_err() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout(Duration::from_mins(1), answers)
            .await
            .expect("the server answers");
        child
    }

    /// Asks a server that [`start`] started to shut down, and waits until it has.
    async fn stop(mut child: Child) {
        let pid = child.id().unwrap();
        let asked = Command::new("sh")
            .args(["-c", &format!("kill -TERM {pid}")])
            .status()
            .await
            .unwrap();
        assert!(asked.success(), "{asked:?}");
        let status = tokio::time::timeout(Duration::from_mins(1), child.wait())
            .await
            .expect("the server stops")
            .unwrap();
        assert!(status.success(), "{status:?}");
    }

    /// Runs `command`, which must exit by itself with a failure.
    async fn refuses_to_start(command: &mut Command) {
        let status = tokio::time::timeout(Duration::from_mins(1), command.status())
            .await
            .expect("the server exits")
            .unwrap();
        assert!(!status.success(), "{status:?}");
    }

    #[tokio::test]
    async fn a_short_secret_is_refused_before_the_database_is_touched() {
        let dir = tempfile::tempdir().unwrap();
        let secrets = [("ASSIMILATE_SECRET_KEY", SHORT_SECRET)];

        // Nothing listens there: a server that got as far as connecting would retry for a minute.
        refuses_to_start(&mut server(
            dir.path(),
            "short.log",
            "postgres://nobody@127.0.0.1:1/none",
            &secrets,
        ))
        .await;

        let log = read_log(dir.path(), "short.log").await;
        assert!(
            log.contains("ASSIMILATE_SECRET_KEY is empty or too short"),
            "{log}"
        );
        assert!(log.contains("ASSIMILATE_PREVIOUS_SECRET_KEY"), "{log}");
        assert!(!log.contains(SHORT_SECRET), "{log}");
    }

    /// The way on for a server that ran with a short secret under an earlier version.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_server_with_a_short_secret_moves_on_by_rotating_it(pool: PgPool) {
        let old_key = derive_key(SHORT_SECRET.as_bytes()).unwrap();
        let new_key = derive_key(NEW_SECRET.as_bytes()).unwrap();
        let stored = encrypt_passphrase("bb-token", &old_key).unwrap();
        server::db::borgbase_account::set_api_token(&pool, &stored)
            .await
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let database_url = pool.connect_options().to_url_lossy().to_string();

        let short = [("ASSIMILATE_SECRET_KEY", SHORT_SECRET)];
        refuses_to_start(&mut server(dir.path(), "short.log", &database_url, &short)).await;
        assert_eq!(api_token(&pool).await, stored);

        let rotating = [
            ("ASSIMILATE_SECRET_KEY", NEW_SECRET),
            ("ASSIMILATE_PREVIOUS_SECRET_KEY", SHORT_SECRET),
        ];
        let running = start(&mut server(
            dir.path(),
            "rotate.log",
            &database_url,
            &rotating,
        ))
        .await;
        stop(running).await;
        let rotated = api_token(&pool).await;
        assert_eq!(decrypt_passphrase(&rotated, &new_key).unwrap(), "bb-token");
        let log = read_log(dir.path(), "rotate.log").await;
        let old_channel_key = ChannelPrivateKey::derive(SHORT_SECRET.as_bytes())
            .unwrap()
            .public_key()
            .unwrap()
            .fingerprint();
        assert!(log.contains(&old_channel_key), "{log}");
        assert!(!log.contains(SHORT_SECRET), "{log}");
        assert!(!log.contains(NEW_SECRET), "{log}");

        let done = [("ASSIMILATE_SECRET_KEY", NEW_SECRET)];
        let running = start(&mut server(dir.path(), "done.log", &database_url, &done)).await;
        stop(running).await;
        assert_eq!(api_token(&pool).await, rotated);
    }

    async fn api_token(pool: &PgPool) -> Vec<u8> {
        server::db::borgbase_account::get_api_token(pool)
            .await
            .unwrap()
            .unwrap()
    }
}
