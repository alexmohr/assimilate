// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A Windows agent backing up to a Linux repository host with a key that only
//! the server's SSH agent has: borg for Windows (`BORG_BINARY`) starts
//! Windows' own `ssh.exe`, which asks the agent's named pipe for a signature,
//! and the agent relays the request over its encrypted channel.
//!
//! The server's end of the relay is played here, with a key made for the run
//! that is never written to disk. The repository host is a real one (see
//! `scripts/wsl-borg-host.sh`), and CI starts it.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::{SinkExt as _, StreamExt as _};
use rustls::{
    SignatureScheme,
    crypto::ring::sign::any_eddsa_type,
    pki_types::{PrivatePkcs8KeyDer, SubjectPublicKeyInfoDer},
    sign::SigningKey,
};
use shared::{
    protocol::AgentToServer,
    task_registry::TaskRegistry,
    types::{BorgEncryption, RepoId, build_repo_url},
};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_tungstenite::tungstenite::Message;

use super::{
    FreeTaskContext, RestoreTaskParams, archives::run_restore_task,
    maintenance::run_init_repo_task, transport::setup_ssh_forward,
};
use crate::{
    ServerEndpoint,
    backup::{BackupEngine, BackupTarget, borg_env},
    borg::Borg,
    host_policy::RestoreRules,
};

const HOSTNAME: &str = "windows-relay-test";
const PASSPHRASE: &str = "ci-relay-test";
const SSH_USER: &str = "borg";
const SSH_PORT: u16 = 2222;
/// Each step below takes seconds, unless `ssh.exe` hangs.
const STEP_LIMIT: Duration = Duration::from_mins(3);

/// The part of the server that signs logins: an SSH agent with one key.
struct KeyHolder {
    key: Arc<dyn SigningKey>,
    /// The repository host's key, as `ssh-ed25519 <base64>`.
    host_key: String,
    signatures: AtomicUsize,
}

/// `bytes` as an SSH string: its length, then the bytes.
fn ssh_string(bytes: &[u8]) -> Vec<u8> {
    let mut string = u32::try_from(bytes.len()).unwrap().to_be_bytes().to_vec();
    string.extend_from_slice(bytes);
    string
}

/// The SSH string `bytes` starts with, and what follows it. `None` until it
/// is complete.
fn read_string(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (length, rest) = bytes.split_first_chunk::<4>()?;
    rest.split_at_checked(usize::try_from(u32::from_be_bytes(*length)).ok()?)
}

/// An Ed25519 public key as `ssh-ed25519 <base64>`. Neither key is secret, so
/// a plain encoder does.
fn key_line(key: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut line = "ssh-ed25519 ".to_owned();
    // An encoded Ed25519 key has 51 bytes, so there is nothing to pad.
    let (groups, []) = key.as_chunks::<3>() else {
        panic!("not an Ed25519 key: {} bytes", key.len());
    };
    for [a, b, c] in groups {
        let group = u32::from_be_bytes([0, *a, *b, *c]);
        for shift in [18, 12, 6, 0] {
            let index = usize::try_from((group >> shift) & 63).unwrap();
            line.push(char::from(*ALPHABET.get(index).unwrap()));
        }
    }
    line
}

/// The answers of an SSH agent (draft-miller-ssh-agent).
const FAILURE: u8 = 5;
const SUCCESS: u8 = 6;
const IDENTITIES_ANSWER: u8 = 12;
const SIGN_RESPONSE: u8 = 14;

/// The requests a login makes of an SSH agent.
const REQUEST_IDENTITIES: u8 = 11;
const SIGN_REQUEST: u8 = 13;
const EXTENSION: u8 = 27;

impl KeyHolder {
    /// One with a new key. Its seed goes into the shortest PKCS#8 form of an
    /// Ed25519 key (RFC 8410).
    fn new(host_key: String) -> Self {
        let mut pkcs8 =
            b"\x30\x2e\x02\x01\x00\x30\x05\x06\x03\x2b\x65\x70\x04\x22\x04\x20".to_vec();
        pkcs8.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        pkcs8.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
        Self {
            key: any_eddsa_type(&PrivatePkcs8KeyDer::from(pkcs8)).unwrap(),
            host_key,
            signatures: AtomicUsize::new(0),
        }
    }

    /// The public key, as SSH encodes it.
    fn public_key(&self) -> Vec<u8> {
        let spki: SubjectPublicKeyInfoDer<'_> = self.key.public_key().unwrap();
        // The key is the last field of its X.509 form.
        let key = spki.last_chunk::<32>().unwrap();
        [ssh_string(b"ssh-ed25519"), ssh_string(key)].concat()
    }

    /// The answer to `request`. Like the server, it signs only on a
    /// connection that was `bound` to the repository host before.
    fn answer(&self, request: &[u8], bound: &mut bool) -> Vec<u8> {
        let (kind, body) = request.split_first().unwrap();
        match *kind {
            REQUEST_IDENTITIES => [
                vec![IDENTITIES_ANSWER],
                1u32.to_be_bytes().to_vec(),
                ssh_string(&self.public_key()),
                ssh_string(b"relayed"),
            ]
            .concat(),
            EXTENSION => {
                let (name, body) = read_string(body).unwrap();
                assert_eq!(name, b"session-bind@openssh.com");
                let (host_key, _) = read_string(body).unwrap();
                assert_eq!(key_line(host_key), self.host_key);
                *bound = true;
                vec![SUCCESS]
            }
            SIGN_REQUEST if *bound => {
                let (key, body) = read_string(body).unwrap();
                assert_eq!(key, self.public_key());
                let (login, _flags) = read_string(body).unwrap();
                let signer = self.key.choose_scheme(&[SignatureScheme::ED25519]).unwrap();
                let signature = signer.sign(login).unwrap();
                self.signatures.fetch_add(1, Ordering::SeqCst);
                let signature = [ssh_string(b"ssh-ed25519"), ssh_string(&signature)].concat();
                [vec![SIGN_RESPONSE], ssh_string(&signature)].concat()
            }
            _ => vec![FAILURE],
        }
    }

    /// Serves the relay's connections from `listener`, as the server does.
    async fn serve(self: Arc<Self>, listener: TcpListener) {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let holder = Arc::clone(&self);
            tokio::spawn(async move {
                let (mut sink, mut stream) = crate::ws::tests::accept_encrypted_on(tcp).await;
                let token = stream.next().await.unwrap().unwrap();
                assert_eq!(token, Message::Text("token".into()));
                let (mut received, mut bound) = (Vec::new(), false);
                while let Some(Ok(message)) = stream.next().await {
                    received.extend_from_slice(&message.into_data());
                    while let Some((request, rest)) = read_string(&received) {
                        let answer = ssh_string(&holder.answer(request, &mut bound));
                        received = rest.to_vec();
                        sink.send(Message::Binary(answer.into())).await.unwrap();
                    }
                }
            });
        }
    }
}

/// The repository host, and the folder it shares with this test.
struct RepositoryHost {
    address: String,
    dir: PathBuf,
    /// Its host key, as `ssh-ed25519 <base64>`.
    key: String,
}

impl RepositoryHost {
    async fn from_env() -> Self {
        let dir = PathBuf::from(std::env::var_os("ASSIMILATE_TEST_BORG_HOST_DIR").unwrap());
        let key = tokio::fs::read_to_string(dir.join("host_key.pub"))
            .await
            .unwrap();
        let key: Vec<&str> = key.split_whitespace().take(2).collect();
        Self {
            address: std::env::var("ASSIMILATE_TEST_BORG_HOST").unwrap(),
            dir,
            key: key.join(" "),
        }
    }

    /// Lets `key` in, for `borg serve` only, and no other key.
    async fn authorize(&self, key: &[u8]) {
        let line = format!(
            "restrict,command=\"borg serve --restrict-to-path /home/borg\" {}\n",
            key_line(key)
        );
        tokio::fs::write(self.dir.join("authorized_keys"), line)
            .await
            .unwrap();
    }

    fn target(&self, source: &Path, repo_path: &str) -> BackupTarget {
        BackupTarget {
            ssh_user: SSH_USER.to_owned(),
            ssh_host: self.address.clone(),
            ssh_port: SSH_PORT,
            ssh_host_key: self.key.clone(),
            repo_path: repo_path.to_owned(),
            passphrase: PASSPHRASE.to_owned(),
            hostname: HOSTNAME.to_owned(),
            backup_sources: vec![source.to_string_lossy().into_owned()],
            keep_daily: 1,
            ..BackupTarget::default()
        }
    }
}

/// The words of `command`, split like borg splits `BORG_RSH`: at spaces
/// outside single quotes, with a backslash between quotes taking the next
/// character as it is.
fn words(command: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let (mut quoted, mut chars) = (false, command.chars());
    while let Some(c) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            ' ' if !quoted => words.push(String::new()),
            '\\' if !quoted => words.last_mut().unwrap().extend(chars.next()),
            _ => words.last_mut().unwrap().push(c),
        }
    }
    words
}

/// What `ssh` itself says about logging in to `target`'s repository host the
/// way borg does. borg for Windows seldom passes on why `ssh` gave up. None
/// of it is secret: the key and the passphrase are not known to `ssh`.
async fn ssh_verdict(target: &BackupTarget) -> String {
    let env = borg_env(target);
    let (_, rsh) = env.iter().find(|(name, _)| name == "BORG_RSH").unwrap();
    let rsh_words = words(rsh);
    let (program, options) = rsh_words.split_first().unwrap();
    let ssh = tokio::process::Command::new(program)
        .args(options)
        .args(["-v", "-p", &SSH_PORT.to_string()])
        .arg(format!("{SSH_USER}@{}", target.ssh_host))
        .args(["borg", "serve"])
        .envs(
            target
                .ssh_auth_sock
                .iter()
                .map(|pipe| ("SSH_AUTH_SOCK", pipe)),
        )
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let said = match tokio::time::timeout(Duration::from_secs(30), ssh).await {
        Ok(Ok(output)) => format!(
            "{}\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ),
        Ok(Err(e)) => format!("it did not start: {e}"),
        Err(_) => "it hangs".to_owned(),
    };
    format!("BORG_RSH is {rsh}\nssh -v ended with {said}")
}

/// Fails the test at `what`, with what `ssh` says about it.
async fn fail(what: &str, reason: &str, target: &BackupTarget) -> ! {
    let verdict = ssh_verdict(target).await;
    panic!("{what} failed: {reason}\n{verdict}")
}

/// Runs `step`, which must not hang: borg for Windows warns that some
/// versions of Windows' `ssh.exe` never pass on what borg writes to them.
async fn within_limit<T>(what: &str, target: &BackupTarget, step: impl Future<Output = T>) -> T {
    match tokio::time::timeout(STEP_LIMIT, step).await {
        Ok(value) => value,
        Err(_) => fail(what, "it hangs", target).await,
    }
}

/// Nothing else on this machine opens the repository host: once the pipe is
/// gone, borg is refused, and it is the login that `ssh` gives as the reason.
async fn refused_without_the_relay(host: &RepositoryHost, mut target: BackupTarget, borg: &Borg) {
    let known_hosts = host.dir.join("known hosts");
    tokio::fs::write(
        &known_hosts,
        format!("[{}]:{SSH_PORT} {}\n", host.address, host.key),
    )
    .await
    .unwrap();
    target.known_hosts_path = Some(known_hosts);
    let refused = within_limit(
        "borg list without the relay",
        &target,
        borg.run(&["list", "--short"], &borg_env(&target)),
    )
    .await
    .unwrap();
    assert!(!refused.status.success());
    let verdict = ssh_verdict(&target).await;
    assert!(
        verdict.contains("Permission denied (publickey)"),
        "{verdict}"
    );
}

/// Creates a repository, backs up to it, and restores from it, with nothing
/// but the relayed key to log in with.
#[tokio::test]
#[ignore = "requires BORG_BINARY, a Windows borg, and a repository host (ASSIMILATE_TEST_BORG_HOST \
            and ASSIMILATE_TEST_BORG_HOST_DIR)"]
async fn a_windows_agent_backs_up_to_a_linux_host_with_the_relayed_key() {
    shared::ssh::locate_ssh().await;
    let host = RepositoryHost::from_env().await;
    let holder = Arc::new(KeyHolder::new(host.key.clone()));
    host.authorize(&holder.public_key()).await;
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/ws/agent", relay.local_addr().unwrap());
    let server: ServerEndpoint = crate::endpoint::test_support::endpoint(&url);
    tokio::spawn(Arc::clone(&holder).serve(relay));

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source");
    tokio::fs::create_dir(&source).await.unwrap();
    // More than one message of the borg protocol holds.
    let content: Vec<u8> = (0..200_000u32).flat_map(u32::to_le_bytes).collect();
    tokio::fs::write(source.join("file.bin"), &content)
        .await
        .unwrap();
    let repo_path = format!("/home/borg/{}", uuid::Uuid::new_v4());
    let mut target = host.target(&source, &repo_path);
    let transport = setup_ssh_forward(&mut target, HOSTNAME, &server).await;

    let repo_url = build_repo_url(SSH_USER, &host.address, SSH_PORT, &repo_path);
    let init = run_init_repo_task(
        &repo_url,
        PASSPHRASE,
        BorgEncryption::RepokeyBlake2,
        HOSTNAME,
        &server,
        TaskRegistry::default(),
        Some(super::maintenance::PinnedHostKey {
            host: host.address.clone(),
            port: SSH_PORT,
            key: host.key.clone(),
        }),
    );
    if let Err(e) = within_limit("borg init", &target, init).await {
        fail("borg init", &e, &target).await;
    }
    let logins = holder.signatures.load(Ordering::SeqCst);
    assert!(logins > 0, "borg init logged in without the relay");

    let engine = BackupEngine::new(TaskRegistry::default());
    let backup = Box::pin(engine.run_backup(&target, None, None));
    let result = match within_limit("the backup", &target, backup).await {
        Ok(result) => result,
        Err(e) => fail("the backup", &e.to_string(), &target).await,
    };
    assert_eq!(result.warnings, Vec::<String>::new());
    assert!(holder.signatures.load(Ordering::SeqCst) > logins);

    let borg = Borg::new(TaskRegistry::default());
    let env = borg_env(&target);
    let listed = within_limit("borg list", &target, borg.run(&["list", "--short"], &env))
        .await
        .unwrap();
    if !listed.status.success() {
        fail("borg list", &format!("{listed:?}"), &target).await;
    }
    let archive_name = String::from_utf8(listed.stdout).unwrap().trim().to_owned();

    let restored = dir.path().join("restored");
    let archived = crate::snapshot::archived_path(&source.join("file.bin").to_string_lossy());
    let (outbound_tx, mut outbound_rx) = mpsc::channel(8);
    let restore = run_restore_task(
        RestoreTaskParams {
            rules: RestoreRules::Anywhere,
            repo_id: RepoId(1),
            target: target.clone(),
            archive_name,
            paths: vec![archived.clone()],
            target_path: restored.to_string_lossy().into_owned(),
            request_id: "restore".to_owned(),
        },
        FreeTaskContext {
            hostname: HOSTNAME,
            server: &server,
            outbound_tx: &outbound_tx,
        },
        &borg,
    );
    within_limit("borg extract", &target, restore).await;
    let report = outbound_rx.recv().await.unwrap();
    assert!(
        matches!(
            report,
            AgentToServer::RestoreCompleted {
                success: true,
                files_restored: 1,
                ..
            }
        ),
        "{report:?}"
    );
    let read_back = tokio::fs::read(restored.join(&archived)).await.unwrap();
    assert!(read_back == content, "the restored file differs");

    // Drops the pipe, and with it the only way to the key.
    drop(transport);
    refused_without_the_relay(&host, target, &borg).await;
}
