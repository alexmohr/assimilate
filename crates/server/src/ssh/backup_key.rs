// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Regenerating the server's backup key, the one the agents borrow through
//! the SSH agent relay.
//!
//! Unlike the maintenance and admin keys, this key is loaded into the SSH
//! agent `docker-entrypoint.sh` starts, and borg on every agent signs with
//! whatever that agent holds. Replacing the files alone leaves the agent
//! offering the old key until the server restarts, so a regeneration also
//! loads the new key into the agent and takes the old one out.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use russh::keys::agent::client::AgentClient;
use shared::ssh::SshAgentReload;
use ssh_key::{PrivateKey, PublicKey};

use super::{SshError, keys};

/// The private key's file name; the public half is next to it with `.pub`.
const KEY_FILE: &str = "id_ed25519";

/// The comment on the key's `authorized_keys` line.
pub const BACKUP_COMMENT: &str = "assimilate-server";

/// How long the SSH agent gets to answer before the reload is given up.
const AGENT_TIMEOUT: Duration = Duration::from_secs(10);

/// Held while the key is regenerated and swapped in the SSH agent, so two
/// regenerations neither stage their halves over each other's nor reach the
/// agent out of order, which would leave it holding a superseded key.
static REGENERATING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A freshly regenerated backup key and the one it replaced.
pub struct Regenerated {
    key: PrivateKey,
    previous: Option<PublicKey>,
    line: String,
}

impl Regenerated {
    /// The new key's public half as an `authorized_keys` line, with
    /// [`BACKUP_COMMENT`].
    #[must_use]
    pub fn authorized_line(&self) -> &str {
        &self.line
    }

    /// The new key's public half.
    #[must_use]
    pub fn public_key(&self) -> &PublicKey {
        self.key.public_key()
    }

    /// The key it replaced, if the server had a readable one.
    #[must_use]
    pub fn previous(&self) -> Option<&PublicKey> {
        self.previous.as_ref()
    }
}

/// The key in `dir` now, from its private half or else its public one.
async fn current_public_key(dir: &Path) -> Option<PublicKey> {
    if let Ok(Some(key)) = keys::read_key_at(&dir.join(KEY_FILE)).await {
        return Some(key.public_key().clone());
    }
    let text = tokio::fs::read_to_string(public_path(dir)).await.ok()?;
    PublicKey::from_openssh(text.trim()).ok()
}

fn public_path(dir: &Path) -> PathBuf {
    dir.join(format!("{KEY_FILE}.pub"))
}

/// Removes a staged file that will not be used. A failure is harmless: the
/// next regeneration removes a leftover before staging.
async fn discard(staged: &Path) {
    tokio::fs::remove_file(staged).await.ok();
}

/// Replaces the backup key in `dir` with a newly generated one and swaps it in
/// the SSH agent at `socket` (the server's `SSH_AUTH_SOCK`).
///
/// Both steps run under one lock, so a regeneration that overlaps another
/// waits for it to finish with the agent too: the agent ends up holding the
/// key on disk, never one a later regeneration has already replaced.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the new key cannot be stored, and
/// [`SshError::Auth`] if it cannot be generated or encoded; the old key is
/// then left in place. The agent's reload does not fail the call: its outcome
/// is returned with the new key.
pub async fn regenerate_and_reload(
    dir: &Path,
    socket: Option<&str>,
) -> Result<(Regenerated, SshAgentReload), SshError> {
    let _regenerating = REGENERATING.lock().await;
    let regenerated = regenerate_at(dir).await?;
    let reload = reload_agent(socket, &regenerated).await;
    Ok((regenerated, reload))
}

/// Replaces the backup key in `dir` with a newly generated one. Callers hold
/// `REGENERATING` (see [`regenerate_and_reload`]).
///
/// Both halves are written next to the old ones first, the private one
/// readable only by its owner from the start, and are then renamed over them.
/// The old key stays in place until the new one is complete, and if the
/// public half cannot follow the private one the old private half is put
/// back (see [`install`]). A failure therefore leaves the server with its
/// old key, never with none and never with halves of two different keys.
///
/// # Errors
///
/// Returns [`SshError::Io`] if the new key cannot be stored, and
/// [`SshError::Auth`] if it cannot be generated or encoded.
async fn regenerate_at(dir: &Path) -> Result<Regenerated, SshError> {
    tokio::fs::create_dir_all(dir).await?;
    let previous = current_public_key(dir).await;

    let (key, pem) = keys::generate()?;
    let line = keys::authorized_line(&key, BACKUP_COMMENT)?;

    let private_path = dir.join(KEY_FILE);
    let public_path = public_path(dir);
    let staged_private = keys::stage_next_to(&private_path, &pem).await?;
    let staged_public = match stage_public(&public_path, &line).await {
        Ok(staged) => staged,
        Err(e) => {
            discard(&staged_private).await;
            return Err(e);
        }
    };
    if let Err(e) = install(dir, &staged_private, &staged_public).await {
        discard(&staged_private).await;
        discard(&staged_public).await;
        return Err(e);
    }

    Ok(Regenerated {
        key,
        previous,
        line,
    })
}

/// Renames the staged halves over the key in `dir`, the private one first.
///
/// The old private half is hard-linked to `id_ed25519.old` beforehand, so it
/// keeps its permissions and is never copied. If the private half cannot be
/// renamed into place, that link is removed again. If the public half cannot be
/// renamed into place, that link is renamed back over the new private half
/// (or, with no old private half, the new one is removed), so the two halves
/// on disk always belong to the same key.
async fn install(dir: &Path, staged_private: &Path, staged_public: &Path) -> Result<(), SshError> {
    let private_path = dir.join(KEY_FILE);
    let kept = dir.join(format!("{KEY_FILE}.old"));
    discard(&kept).await;
    let had_private = match tokio::fs::hard_link(&private_path, &kept).await {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if let Err(e) = tokio::fs::rename(staged_private, &private_path).await {
        discard(&kept).await;
        return Err(e.into());
    }
    if let Err(e) = tokio::fs::rename(staged_public, public_path(dir)).await {
        if had_private {
            tokio::fs::rename(&kept, &private_path).await?;
        } else {
            tokio::fs::remove_file(&private_path).await?;
        }
        return Err(e.into());
    }
    discard(&kept).await;
    Ok(())
}

/// Stages the public half. It is written private like any key file, then
/// made readable to others, as `ssh-keygen` leaves it, before it is renamed
/// into place.
async fn stage_public(path: &Path, line: &str) -> Result<PathBuf, SshError> {
    let staged = keys::stage_next_to(path, &format!("{line}\n")).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o644)).await?;
    }
    Ok(staged)
}

/// Why the SSH agent could not be reloaded.
#[derive(Debug, thiserror::Error)]
enum ReloadError {
    #[error("could not reach the SSH agent: {0}")]
    Connect(std::io::Error),
    #[error("the SSH agent did not take the new key: {0}")]
    Add(russh::keys::Error),
    #[error("the SSH agent did not list its keys: {0}")]
    List(russh::keys::Error),
    #[error("the SSH agent took the new key but kept the old one: {0}")]
    Remove(russh::keys::Error),
    #[error("the SSH agent did not answer within {} seconds", AGENT_TIMEOUT.as_secs())]
    Timeout,
}

/// Loads the new key into the SSH agent at `socket` (the server's
/// `SSH_AUTH_SOCK`) and takes the old one out of it. The new key goes in
/// first, so the agent is never left without a key.
async fn reload_agent(socket: Option<&str>, regenerated: &Regenerated) -> SshAgentReload {
    let Some(socket) = socket else {
        return SshAgentReload::NoAgent;
    };
    let reloaded = tokio::time::timeout(AGENT_TIMEOUT, swap_in_agent(socket, regenerated))
        .await
        .unwrap_or(Err(ReloadError::Timeout));
    match reloaded {
        Ok(()) => SshAgentReload::Reloaded,
        Err(e) => {
            tracing::warn!(error = %e, "the SSH agent still holds the old backup key");
            SshAgentReload::Failed {
                message: e.to_string(),
            }
        }
    }
}

async fn swap_in_agent(socket: &str, regenerated: &Regenerated) -> Result<(), ReloadError> {
    let stream = shared::ssh::connect_agent(socket)
        .await
        .map_err(ReloadError::Connect)?;
    let mut agent = AgentClient::connect(stream);
    agent
        .add_identity(&regenerated.key, &[])
        .await
        .map_err(ReloadError::Add)?;
    let Some(previous) = regenerated.previous() else {
        return Ok(());
    };
    let held = agent
        .request_identities()
        .await
        .map_err(ReloadError::List)?;
    if held
        .iter()
        .any(|identity| identity.public_key().key_data() == previous.key_data())
    {
        agent
            .remove_identity(previous)
            .await
            .map_err(ReloadError::Remove)?;
    }
    Ok(())
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use futures_util::stream;
    use russh::keys::agent::server;
    use tokio::net::{UnixListener, UnixStream};

    use super::*;

    async fn mode_of(path: &Path) -> u32 {
        tokio::fs::metadata(path)
            .await
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    /// An in-process SSH agent listening at a socket in `dir`, as the one
    /// `docker-entrypoint.sh` starts.
    fn stand_in_agent(dir: &Path) -> String {
        let path = dir.join("agent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let connections = Box::pin(stream::unfold(listener, |listener| async move {
            let accepted = listener.accept().await.map(|(stream, _)| stream);
            Some((accepted, listener))
        }));
        tokio::spawn(server::serve(connections, ()));
        path.to_str().unwrap().to_owned()
    }

    async fn agent_keys(socket: &str) -> Vec<ssh_key::public::KeyData> {
        let stream = UnixStream::connect(socket).await.unwrap();
        AgentClient::connect(stream)
            .request_identities()
            .await
            .unwrap()
            .iter()
            .map(|identity| identity.public_key().key_data().clone())
            .collect()
    }

    async fn load_into(socket: &str, key: &PrivateKey) {
        let stream = UnixStream::connect(socket).await.unwrap();
        AgentClient::connect(stream)
            .add_identity(key, &[])
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn regenerating_replaces_both_halves_and_keeps_the_private_one_private() {
        let dir = tempfile::tempdir().unwrap();
        let first = regenerate_at(dir.path()).await.unwrap();
        assert!(first.previous().is_none());

        let second = regenerate_at(dir.path()).await.unwrap();

        assert_eq!(
            second.previous().unwrap().key_data(),
            first.public_key().key_data()
        );
        let private = keys::read_key_at(&dir.path().join(KEY_FILE))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            private.public_key().key_data(),
            second.public_key().key_data()
        );
        let public = tokio::fs::read_to_string(public_path(dir.path()))
            .await
            .unwrap();
        assert_eq!(public, format!("{}\n", second.authorized_line()));
        assert!(
            public.trim_end().ends_with(" assimilate-server"),
            "{public}"
        );
        assert_eq!(mode_of(&dir.path().join(KEY_FILE)).await, 0o600);
        assert_eq!(mode_of(&public_path(dir.path())).await, 0o644);
        assert!(
            !tokio::fs::try_exists(dir.path().join(format!("{KEY_FILE}.new")))
                .await
                .unwrap()
        );
        assert!(
            !tokio::fs::try_exists(dir.path().join(format!("{KEY_FILE}.pub.new")))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn the_previous_key_is_read_from_the_public_half_without_a_private_one() {
        let dir = tempfile::tempdir().unwrap();
        let first = regenerate_at(dir.path()).await.unwrap();
        tokio::fs::remove_file(dir.path().join(KEY_FILE))
            .await
            .unwrap();

        let second = regenerate_at(dir.path()).await.unwrap();

        assert_eq!(
            second.previous().unwrap().key_data(),
            first.public_key().key_data()
        );
    }

    /// Regenerates the key in a directory where a directory with something
    /// in it is in the way of staging `blocked`, and checks that the old key
    /// is left as it was, with no staged file behind.
    async fn regenerating_with_a_blocked_stage_keeps_the_old_key(blocked: &str) {
        let dir = tempfile::tempdir().unwrap();
        regenerate_at(dir.path()).await.unwrap();
        let old_private = tokio::fs::read(dir.path().join(KEY_FILE)).await.unwrap();
        let old_public = tokio::fs::read(public_path(dir.path())).await.unwrap();
        block(&dir.path().join(blocked)).await;

        let result = regenerate_at(dir.path()).await;

        assert!(matches!(result, Err(SshError::Io(_))), "{:?}", result.err());
        assert_eq!(
            tokio::fs::read(dir.path().join(KEY_FILE)).await.unwrap(),
            old_private
        );
        assert_eq!(
            tokio::fs::read(public_path(dir.path())).await.unwrap(),
            old_public
        );
        let staged = [format!("{KEY_FILE}.new"), format!("{KEY_FILE}.pub.new")];
        for name in staged.iter().filter(|name| name.as_str() != blocked) {
            assert!(!tokio::fs::try_exists(dir.path().join(name)).await.unwrap());
        }
    }

    #[tokio::test]
    async fn a_public_half_that_cannot_be_staged_leaves_the_old_key_in_place() {
        regenerating_with_a_blocked_stage_keeps_the_old_key("id_ed25519.pub.new").await;
    }

    #[tokio::test]
    async fn a_private_half_that_cannot_be_staged_leaves_the_old_key_in_place() {
        regenerating_with_a_blocked_stage_keeps_the_old_key("id_ed25519.new").await;
    }

    #[tokio::test]
    async fn an_old_private_half_that_cannot_be_kept_aside_leaves_the_old_key_in_place() {
        regenerating_with_a_blocked_stage_keeps_the_old_key("id_ed25519.old").await;
    }

    /// Puts a directory with something in it at `path`, so no file can be
    /// renamed over it.
    async fn block(path: &Path) {
        tokio::fs::create_dir(path).await.unwrap();
        tokio::fs::write(path.join("x"), b"x").await.unwrap();
    }

    /// The staged halves and the kept-aside old private half in `dir`
    /// that are still there.
    async fn leftovers(dir: &Path) -> Vec<String> {
        let mut left = Vec::new();
        for name in ["new", "pub.new", "old"].map(|suffix| format!("{KEY_FILE}.{suffix}")) {
            let exists = tokio::fs::try_exists(dir.join(&name)).await.unwrap();
            left.extend(exists.then_some(name));
        }
        left
    }

    #[tokio::test]
    async fn a_public_half_that_cannot_be_renamed_puts_the_old_private_half_back() {
        let dir = tempfile::tempdir().unwrap();
        let first = regenerate_at(dir.path()).await.unwrap();
        let old_private = tokio::fs::read(dir.path().join(KEY_FILE)).await.unwrap();
        tokio::fs::remove_file(public_path(dir.path()))
            .await
            .unwrap();
        block(&public_path(dir.path())).await;

        let result = regenerate_at(dir.path()).await;

        assert!(matches!(result, Err(SshError::Io(_))), "{:?}", result.err());
        let private_path = dir.path().join(KEY_FILE);
        assert_eq!(mode_of(&private_path).await, 0o600);
        assert_eq!(tokio::fs::read(&private_path).await.unwrap(), old_private);
        assert_eq!(
            current_public_key(dir.path()).await.unwrap().key_data(),
            first.public_key().key_data()
        );
        assert_eq!(leftovers(dir.path()).await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_first_key_whose_public_half_cannot_be_renamed_leaves_no_private_half() {
        let dir = tempfile::tempdir().unwrap();
        block(&public_path(dir.path())).await;

        let result = regenerate_at(dir.path()).await;

        assert!(matches!(result, Err(SshError::Io(_))), "{:?}", result.err());
        assert!(
            !tokio::fs::try_exists(dir.path().join(KEY_FILE))
                .await
                .unwrap()
        );
        assert_eq!(leftovers(dir.path()).await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_private_half_that_cannot_be_renamed_leaves_no_old_private_half_behind() {
        let dir = tempfile::tempdir().unwrap();
        regenerate_at(dir.path()).await.unwrap();
        let old_key = key_halves(dir.path()).await;
        // Neither staged half exists, so the hard link is made and then the
        // private rename fails.
        let missing_private = dir.path().join(format!("{KEY_FILE}.new"));
        let missing_public = dir.path().join(format!("{KEY_FILE}.pub.new"));

        let result = install(dir.path(), &missing_private, &missing_public).await;

        assert!(matches!(result, Err(SshError::Io(_))), "{:?}", result.err());
        assert_eq!(key_halves(dir.path()).await, old_key);
        assert_eq!(leftovers(dir.path()).await, Vec::<String>::new());
    }

    /// The private and public half of the key in `dir`, as stored.
    async fn key_halves(dir: &Path) -> (Vec<u8>, Vec<u8>) {
        let private = tokio::fs::read(dir.join(KEY_FILE)).await.unwrap();
        let public = tokio::fs::read(public_path(dir)).await.unwrap();
        (private, public)
    }

    #[tokio::test]
    async fn a_successful_regeneration_leaves_no_old_private_half_behind() {
        let dir = tempfile::tempdir().unwrap();
        regenerate_at(dir.path()).await.unwrap();
        regenerate_at(dir.path()).await.unwrap();

        assert_eq!(leftovers(dir.path()).await, Vec::<String>::new());
    }

    #[tokio::test]
    async fn a_key_directory_that_cannot_be_created_is_an_io_error() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("a-file");
        tokio::fs::write(&blocker, b"x").await.unwrap();

        let result = regenerate_at(&blocker.join("keys")).await;

        assert!(matches!(result, Err(SshError::Io(_))), "{:?}", result.err());
    }

    #[tokio::test]
    async fn the_agent_swaps_the_old_key_for_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let socket = stand_in_agent(dir.path());
        let keys_dir = dir.path().join("keys");
        let first = regenerate_at(&keys_dir).await.unwrap();
        let old = keys::read_key_at(&keys_dir.join(KEY_FILE))
            .await
            .unwrap()
            .unwrap();
        load_into(&socket, &old).await;
        let unrelated = keys::generate().unwrap().0;
        load_into(&socket, &unrelated).await;

        let second = regenerate_at(&keys_dir).await.unwrap();
        let reload = reload_agent(Some(&socket), &second).await;

        assert_eq!(reload, SshAgentReload::Reloaded);
        let held = agent_keys(&socket).await;
        assert!(held.contains(second.public_key().key_data()), "{held:?}");
        assert!(!held.contains(first.public_key().key_data()), "{held:?}");
        assert!(held.contains(unrelated.public_key().key_data()), "{held:?}");
    }

    /// How long [`agent_holding_back_the_first_client`] holds its first
    /// client back while no other client has been served.
    const HOLD_BACK: Duration = Duration::from_secs(1);

    /// Passes clients through to the agent at `agent`, but holds the first
    /// one back until another has been served, or [`HOLD_BACK`] has passed.
    /// The receiver hears when the first client has connected.
    fn agent_holding_back_the_first_client(
        dir: &Path,
        agent: String,
    ) -> (String, tokio::sync::oneshot::Receiver<()>) {
        async fn forward(mut client: UnixStream, agent: &str) {
            let mut upstream = UnixStream::connect(agent).await.unwrap();
            tokio::io::copy_bidirectional(&mut client, &mut upstream)
                .await
                .ok();
        }

        let path = dir.join("held.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (connected, first_connected) = tokio::sync::oneshot::channel();
        let served = std::sync::Arc::new(tokio::sync::Notify::new());
        tokio::spawn(async move {
            let (first, _) = listener.accept().await.unwrap();
            connected.send(()).unwrap();
            let released = std::sync::Arc::clone(&served);
            let first_agent = agent.clone();
            tokio::spawn(async move {
                tokio::time::timeout(HOLD_BACK, released.notified())
                    .await
                    .ok();
                forward(first, &first_agent).await;
            });
            loop {
                let (client, _) = listener.accept().await.unwrap();
                forward(client, &agent).await;
                served.notify_one();
            }
        });
        (path.to_str().unwrap().to_owned(), first_connected)
    }

    #[tokio::test]
    async fn overlapping_regenerations_leave_the_agent_with_the_key_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let socket = stand_in_agent(dir.path());
        let keys_dir = dir.path().join("keys");
        regenerate_and_reload(&keys_dir, Some(&socket))
            .await
            .unwrap();
        let (held, first_connected) =
            agent_holding_back_the_first_client(dir.path(), socket.clone());

        // The first regeneration reaches the agent, and is held there while
        // the second one starts.
        let first = tokio::spawn({
            let keys_dir = keys_dir.clone();
            let held = held.clone();
            async move {
                regenerate_and_reload(&keys_dir, Some(&held))
                    .await
                    .unwrap()
                    .1
            }
        });
        first_connected.await.unwrap();
        let (_, second) = regenerate_and_reload(&keys_dir, Some(&held)).await.unwrap();

        assert_eq!(first.await.unwrap(), SshAgentReload::Reloaded);
        assert_eq!(second, SshAgentReload::Reloaded);
        let on_disk = current_public_key(&keys_dir).await.unwrap();
        assert_eq!(agent_keys(&socket).await, vec![on_disk.key_data().clone()]);
    }

    #[tokio::test]
    async fn an_agent_without_the_old_key_is_given_the_new_one() {
        let dir = tempfile::tempdir().unwrap();
        let socket = stand_in_agent(dir.path());
        let keys_dir = dir.path().join("keys");
        regenerate_at(&keys_dir).await.unwrap();
        let second = regenerate_at(&keys_dir).await.unwrap();

        assert_eq!(
            reload_agent(Some(&socket), &second).await,
            SshAgentReload::Reloaded
        );
        assert_eq!(
            agent_keys(&socket).await,
            vec![second.public_key().key_data().clone()]
        );
    }

    #[tokio::test]
    async fn a_first_key_is_only_added() {
        let dir = tempfile::tempdir().unwrap();
        let socket = stand_in_agent(dir.path());
        let first = regenerate_at(&dir.path().join("keys")).await.unwrap();

        assert_eq!(
            reload_agent(Some(&socket), &first).await,
            SshAgentReload::Reloaded
        );
        assert_eq!(
            agent_keys(&socket).await,
            vec![first.public_key().key_data().clone()]
        );
    }

    #[tokio::test]
    async fn without_an_agent_there_is_nothing_to_reload() {
        let dir = tempfile::tempdir().unwrap();
        let regenerated = regenerate_at(dir.path()).await.unwrap();

        assert_eq!(
            reload_agent(None, &regenerated).await,
            SshAgentReload::NoAgent
        );
    }

    #[tokio::test]
    async fn an_agent_that_is_not_there_is_reported_without_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let regenerated = regenerate_at(&dir.path().join("keys")).await.unwrap();
        let socket = dir.path().join("nothing.sock");

        let (reload, logs) =
            crate::test_support::formatted_logs_while(reload_agent(socket.to_str(), &regenerated))
                .await;

        assert_failed_with(&reload, "could not reach the SSH agent");
        assert!(logs.contains("still holds the old backup key"), "{logs}");
        let pem = tokio::fs::read_to_string(dir.path().join("keys").join(KEY_FILE))
            .await
            .unwrap();
        let secret = pem.lines().nth(1).unwrap();
        assert!(!logs.contains(secret), "{logs}");
        assert!(
            matches!(&reload, SshAgentReload::Failed { message } if !message.contains(secret)),
            "{reload:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_that_never_answers_is_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let regenerated = regenerate_at(&dir.path().join("keys")).await.unwrap();
        let path = dir.path().join("silent.sock");
        let listener = UnixListener::bind(&path).unwrap();
        // Accepts the connection and then says nothing.
        let held = tokio::spawn(async move { listener.accept().await.map(|(stream, _)| stream) });

        let reload = reload_agent(path.to_str(), &regenerated).await;

        assert_eq!(
            reload,
            SshAgentReload::Failed {
                message: "the SSH agent did not answer within 10 seconds".to_owned()
            }
        );
        drop(held);
    }

    /// An agent at a socket in `dir` that answers its first requests with
    /// `replies`, whatever they ask, and then hangs up.
    fn scripted_agent(dir: &Path, replies: Vec<Vec<u8>>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let path = dir.join("scripted.sock");
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            for reply in replies {
                let mut len = [0u8; 4];
                stream.read_exact(&mut len).await.unwrap();
                let mut request = vec![0u8; usize::try_from(u32::from_be_bytes(len)).unwrap()];
                stream.read_exact(&mut request).await.unwrap();
                let reply_len = u32::try_from(reply.len()).unwrap().to_be_bytes();
                stream.write_all(&reply_len).await.unwrap();
                stream.write_all(&reply).await.unwrap();
            }
        });
        path.to_str().unwrap().to_owned()
    }

    const SUCCESS: u8 = 6;
    const FAILURE: u8 = 5;
    const IDENTITIES_ANSWER: u8 = 12;

    /// An agent's answer listing `key` alone.
    fn identities_answer(key: &PublicKey) -> Vec<u8> {
        let blob = key.to_bytes().unwrap();
        [
            vec![IDENTITIES_ANSWER],
            1u32.to_be_bytes().to_vec(),
            u32::try_from(blob.len()).unwrap().to_be_bytes().to_vec(),
            blob,
            0u32.to_be_bytes().to_vec(),
        ]
        .concat()
    }

    /// Asserts that `reload` failed with a message starting with `prefix`.
    fn assert_failed_with(reload: &SshAgentReload, prefix: &str) {
        assert!(
            matches!(reload, SshAgentReload::Failed { message } if message.starts_with(prefix)),
            "{reload:?} does not start with {prefix:?}"
        );
    }

    async fn reload_against(replies: impl FnOnce(&Regenerated) -> Vec<Vec<u8>>) -> SshAgentReload {
        let dir = tempfile::tempdir().unwrap();
        let keys_dir = dir.path().join("keys");
        regenerate_at(&keys_dir).await.unwrap();
        let regenerated = regenerate_at(&keys_dir).await.unwrap();
        let socket = scripted_agent(dir.path(), replies(&regenerated));

        reload_agent(Some(&socket), &regenerated).await
    }

    #[tokio::test]
    async fn an_agent_that_refuses_the_new_key_is_reported() {
        let reload = reload_against(|_| vec![vec![FAILURE]]).await;
        assert_failed_with(&reload, "the SSH agent did not take the new key");
    }

    #[tokio::test]
    async fn an_agent_that_hangs_up_before_listing_its_keys_is_reported() {
        let reload = reload_against(|_| vec![vec![SUCCESS]]).await;
        assert_failed_with(&reload, "the SSH agent did not list its keys");
    }

    #[tokio::test]
    async fn an_agent_that_keeps_the_old_key_is_reported() {
        let reload = reload_against(|regenerated| {
            vec![
                vec![SUCCESS],
                identities_answer(regenerated.previous().unwrap()),
                vec![FAILURE],
            ]
        })
        .await;
        assert_failed_with(
            &reload,
            "the SSH agent took the new key but kept the old one",
        );
    }
}
