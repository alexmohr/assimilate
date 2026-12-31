// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Deleting archives only with an admin's approval on the host, for a host
//! whose policy says `destructive = "approve"`.
//!
//! A deletion the server asks for is named by an [`approval_id`] of its
//! repository and archives. Without an approval of that id the agent refuses
//! it, writes what it was asked into [`PENDING_APPROVALS_DIR`] and names the
//! id in its answer. An admin reads the request with
//! `assimilate-agent approve <id>` and approves it, which writes a root-owned
//! file into [`APPROVALS_DIR`]; the same deletion asked again within
//! [`APPROVAL_LIFETIME`] then goes ahead. The server can write neither
//! directory's trusted half: the pending request is only what the admin is
//! shown, checked against the id before it is approved.
//!
//! The id is short, so whoever controls the server can find a harmless
//! deletion that shares one with a harmful one. The approval therefore holds
//! the [`deletion_digest`] of what the admin was shown, and lets nothing else
//! through.

#[cfg(unix)]
use std::path::{Path, PathBuf};

use shared::host_policy::DestructivePolicy;
#[cfg(all(unix, any(target_os = "linux", test)))]
use shared::host_policy::is_approval_id;
#[cfg(unix)]
use shared::host_policy::{
    APPROVALS_DIR, PENDING_APPROVALS_DIR, approval_id, deletion_digest, is_deceptive,
};
#[cfg(unix)]
use tracing::warn;

#[cfg(unix)]
use super::{TrustError, TrustedOwner, read_trusted};

/// How long an approval lets the deletion it names go ahead.
#[cfg(unix)]
pub const APPROVAL_LIFETIME: std::time::Duration = std::time::Duration::from_hours(1);

/// The largest approval or pending request file the agent reads.
#[cfg(unix)]
const MAX_APPROVAL_BYTES: u64 = 256 * 1024;

/// What the host's policy lets the server delete.
#[derive(Debug, Clone, Default)]
pub enum DeletionRules {
    /// Whatever it asks to.
    #[default]
    Allow,
    /// What an admin on the host approved.
    #[cfg(unix)]
    Approve(Approvals),
    /// Nothing.
    Off,
}

impl DeletionRules {
    pub fn new(policy: DestructivePolicy) -> Self {
        match policy {
            DestructivePolicy::Allow => Self::Allow,
            #[cfg(unix)]
            DestructivePolicy::Approve => Self::Approve(Approvals::default()),
            // There is no telling who wrote an approval elsewhere, so none
            // counts.
            #[cfg(not(unix))]
            DestructivePolicy::Approve => Self::Off,
            DestructivePolicy::Off => Self::Off,
        }
    }

    /// Whether the server may delete `archives` from the repository at
    /// `repo` now.
    ///
    /// # Errors
    ///
    /// Returns why not.
    #[cfg(unix)]
    pub async fn check(&self, repo: &str, archives: &[String]) -> Result<(), DeletionRefusal> {
        match self {
            Self::Allow => Ok(()),
            Self::Approve(approvals) => approvals.check(repo, archives).await,
            Self::Off => Err(DeletionRefusal::Off),
        }
    }

    /// Whether the server may delete archives now: a host without approvals
    /// has nothing to wait for.
    ///
    /// # Errors
    ///
    /// Returns why not.
    #[cfg(not(unix))]
    pub fn check(
        &self,
        _repo: &str,
        _archives: &[String],
    ) -> std::future::Ready<Result<(), DeletionRefusal>> {
        std::future::ready(match self {
            Self::Allow => Ok(()),
            Self::Off => Err(DeletionRefusal::Off),
        })
    }
}

/// Why the host refuses a deletion.
#[derive(Debug, thiserror::Error)]
pub enum DeletionRefusal {
    #[error(
        "this host's policy ({}) turns deleting archives from the server off",
        shared::host_policy::POLICY_FILE
    )]
    Off,
    #[cfg(unix)]
    #[error(
        "this host's policy ({policy}) needs an admin on the host to approve deleting {count} \
         archive(s) from {repo}: run `sudo assimilate-agent approve {id}` there, then delete them \
         again within {minutes} minutes",
        policy = shared::host_policy::POLICY_FILE,
        minutes = APPROVAL_LIFETIME.as_secs() / 60
    )]
    NeedsApproval {
        id: String,
        count: usize,
        repo: String,
    },
    #[cfg(unix)]
    #[error("the approval for this deletion is not trusted: {0}")]
    Untrusted(TrustError),
    #[cfg(unix)]
    #[error(
        "the repository or an archive name holds control or invisible characters, so an admin \
         could not see what they approve"
    )]
    Deceptive,
}

/// What an admin's approval says: which deletion, and until when.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub id: String,
    /// The [`deletion_digest`] of the deletion the admin was shown.
    pub digest: String,
    /// Seconds since the Unix epoch.
    pub expires_at: i64,
}

/// A deletion waiting for an admin's approval, as the agent was asked it.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingDeletion {
    pub id: String,
    pub repo: String,
    pub archives: Vec<String>,
    /// Seconds since the Unix epoch.
    pub requested_at: i64,
}

#[cfg(any(target_os = "linux", test))]
#[cfg(unix)]
impl PendingDeletion {
    /// Whether the request is the deletion its id names, so what the admin
    /// is shown is what the approval lets through.
    #[must_use]
    pub fn matches_id(&self) -> bool {
        approval_id(&self.repo, &self.archives) == self.id
    }
}

#[cfg(unix)]
impl PendingDeletion {
    /// Whether the admin would see something else than what is deleted.
    fn is_deceptive(&self) -> bool {
        is_deceptive(&self.repo) || self.archives.iter().any(|name| is_deceptive(name))
    }
}

/// Where the host keeps approvals, and who must own them.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct Approvals {
    approved: PathBuf,
    pending: PathBuf,
    owner: TrustedOwner,
}

#[cfg(unix)]
impl Default for Approvals {
    fn default() -> Self {
        Self {
            approved: PathBuf::from(APPROVALS_DIR),
            pending: PathBuf::from(PENDING_APPROVALS_DIR),
            owner: TrustedOwner::ROOT,
        }
    }
}

#[cfg(any(target_os = "linux", test))]
/// Why `assimilate-agent approve` could not approve a deletion.
#[cfg(unix)]
#[derive(Debug, thiserror::Error)]
pub enum ApproveError {
    #[error("{0:?} is not an approval id: they are twelve hex digits, as the refusal names them")]
    BadId(String),
    #[error(
        "nothing waits for approval {0}; ask for the deletion from the server first, which \
         records it"
    )]
    NotPending(String),
    #[error("the request waiting as {0} is not the deletion that id names, so it is not approved")]
    Mismatch(String),
    #[error(
        "the request waiting as {0} holds control or invisible characters, so it cannot be shown \
         as it is and is not approved"
    )]
    Deceptive(String),
    #[error("could not read the request {}: {error}", path.display())]
    Read {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("the request {} is not readable: {error}", path.display())]
    Parse {
        path: PathBuf,
        error: serde_json::Error,
    },
    #[error("could not write the approval {}: {error}", path.display())]
    Write {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("approvals are only given as root, who alone can write {APPROVALS_DIR}")]
    NotRoot,
    #[error("could not talk to the terminal: {0}")]
    Output(std::io::Error),
}

#[cfg(unix)]
impl Approvals {
    /// Approvals in `approved`, owned by `owner`, and requests in `pending`,
    /// for tests.
    #[cfg(test)]
    pub fn in_dirs(approved: PathBuf, pending: PathBuf, owner: TrustedOwner) -> Self {
        Self {
            approved,
            pending,
            owner,
        }
    }

    /// Whether an admin approved deleting `archives` from `repo` within the
    /// last [`APPROVAL_LIFETIME`]. Without an approval, the request is
    /// recorded for the admin to see.
    async fn check(&self, repo: &str, archives: &[String]) -> Result<(), DeletionRefusal> {
        let id = approval_id(repo, archives);
        let request = PendingDeletion {
            id: id.clone(),
            repo: repo.to_owned(),
            archives: archives.to_vec(),
            requested_at: now(),
        };
        if request.is_deceptive() {
            return Err(DeletionRefusal::Deceptive);
        }
        let approval = read_trusted(&self.approved.join(&id), self.owner, MAX_APPROVAL_BYTES)
            .await
            .map_err(DeletionRefusal::Untrusted)?
            .and_then(|bytes| serde_json::from_slice::<Approval>(&bytes).ok());
        if approval.is_some_and(|approval| {
            approval.id == id
                && approval.digest == deletion_digest(repo, archives)
                && approval.expires_at > now()
        }) {
            return Ok(());
        }
        if let Err(error) = self.record(&request).await {
            warn!(%error, id, "could not record a deletion waiting for approval");
        }
        Err(DeletionRefusal::NeedsApproval {
            id,
            count: archives.len(),
            repo: repo.to_owned(),
        })
    }

    async fn record(&self, request: &PendingDeletion) -> std::io::Result<()> {
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(&self.pending).await?;
        let bytes = serde_json::to_vec_pretty(request).map_err(std::io::Error::other)?;
        write_replacing(&self.pending.join(&request.id), &bytes, 0o600).await
    }

    #[cfg(any(target_os = "linux", test))]
    /// The deletions waiting for approval, oldest first. One that cannot be
    /// read, or shown as it is, is left out.
    pub async fn pending(&self) -> Vec<PendingDeletion> {
        let Ok(mut entries) = tokio::fs::read_dir(&self.pending).await else {
            return Vec::new();
        };
        let mut found = Vec::new();
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name();
            if name.to_str().is_some_and(is_approval_id)
                && let Ok(request) = self.read_pending(&entry.path()).await
                && !request.is_deceptive()
            {
                found.push(request);
            }
        }
        found.sort_by_key(|request| request.requested_at);
        found
    }

    #[cfg(any(target_os = "linux", test))]
    /// The deletion waiting as `id`, checked to be the one `id` names.
    ///
    /// # Errors
    ///
    /// Returns why there is no such deletion to approve.
    pub async fn request(&self, id: &str) -> Result<PendingDeletion, ApproveError> {
        if !is_approval_id(id) {
            return Err(ApproveError::BadId(id.to_owned()));
        }
        let request = self.read_pending(&self.pending.join(id)).await?;
        if request.id != id || !request.matches_id() {
            return Err(ApproveError::Mismatch(id.to_owned()));
        }
        if request.is_deceptive() {
            return Err(ApproveError::Deceptive(id.to_owned()));
        }
        Ok(request)
    }

    #[cfg(any(target_os = "linux", test))]
    async fn read_pending(&self, path: &Path) -> Result<PendingDeletion, ApproveError> {
        let bytes = tokio::fs::read(path).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ApproveError::NotPending(
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                )
            } else {
                ApproveError::Read {
                    path: path.to_owned(),
                    error,
                }
            }
        })?;
        serde_json::from_slice(&bytes).map_err(|error| ApproveError::Parse {
            path: path.to_owned(),
            error,
        })
    }

    #[cfg(any(target_os = "linux", test))]
    /// Approves `request` for [`APPROVAL_LIFETIME`], and returns until when.
    ///
    /// # Errors
    ///
    /// Returns why the approval could not be written.
    pub async fn approve(&self, request: &PendingDeletion) -> Result<i64, ApproveError> {
        let lifetime = i64::try_from(APPROVAL_LIFETIME.as_secs()).unwrap_or(i64::MAX);
        let approval = Approval {
            id: request.id.clone(),
            digest: deletion_digest(&request.repo, &request.archives),
            expires_at: now().saturating_add(lifetime),
        };
        let path = self.approved.join(&request.id);
        let failed = |error| ApproveError::Write {
            path: path.clone(),
            error,
        };
        let mut builder = tokio::fs::DirBuilder::new();
        builder.recursive(true).mode(0o755);
        builder.create(&self.approved).await.map_err(failed)?;
        let bytes =
            serde_json::to_vec_pretty(&approval).map_err(|e| failed(std::io::Error::other(e)))?;
        write_replacing(&path, &bytes, 0o644)
            .await
            .map_err(failed)?;
        Ok(approval.expires_at)
    }
}

#[cfg(any(target_os = "linux", test))]
/// An admin's answer to "approve?". Anything but yes is no.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::EnumString)]
#[strum(ascii_case_insensitive)]
enum Answer {
    #[strum(serialize = "y", serialize = "yes")]
    Yes,
    #[strum(serialize = "n", serialize = "no")]
    No,
}

#[cfg(any(target_os = "linux", test))]
/// How `assimilate-agent approve` ended.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApproveOutcome {
    /// It listed what waits for approval.
    Listed,
    /// The deletion is approved until this many seconds after the epoch.
    Approved(i64),
    /// The admin said no.
    Declined,
}

#[cfg(any(target_os = "linux", test))]
#[cfg(unix)]
impl ApproveOutcome {
    /// Whether the command succeeded: a listing or an approval did, a
    /// declined deletion did not.
    #[must_use]
    pub fn succeeded(self) -> bool {
        !matches!(self, Self::Declined)
    }
}

#[cfg(any(target_os = "linux", test))]
/// `assimilate-agent approve [ID] [--yes]`: without an id, lists the
/// deletions waiting for approval; with one, shows that deletion and, once
/// the admin confirms on `input` or passed `--yes`, approves it.
///
/// # Errors
///
/// Returns why nothing was approved: a bad or unknown id, a request that is
/// not its id's deletion, a caller that is not root, or a file that could
/// not be read or written.
#[cfg(unix)]
pub async fn approve_command(
    approvals: &Approvals,
    id: Option<&str>,
    assume_yes: bool,
    is_root: bool,
    input: &mut impl std::io::BufRead,
    out: &mut impl std::io::Write,
) -> Result<ApproveOutcome, ApproveError> {
    let Some(id) = id else {
        let waiting = approvals.pending().await;
        if waiting.is_empty() {
            writeln!(out, "No deletion waits for approval.").map_err(ApproveError::Output)?;
        }
        for request in waiting {
            writeln!(
                out,
                "{}  {}  delete {} archive(s) from {}",
                request.id,
                timestamp(request.requested_at),
                request.archives.len(),
                request.repo
            )
            .map_err(ApproveError::Output)?;
        }
        return Ok(ApproveOutcome::Listed);
    };
    // Only root can approve, so nobody else needs the request read.
    if !is_root {
        return Err(ApproveError::NotRoot);
    }
    let request = approvals.request(id).await?;
    let shown = (|| {
        writeln!(
            out,
            "The server asked at {} to delete {} archive(s) from {}:",
            timestamp(request.requested_at),
            request.archives.len(),
            request.repo
        )?;
        for archive in &request.archives {
            writeln!(out, "  {archive}")?;
        }
        Ok(())
    })();
    shown.map_err(ApproveError::Output)?;
    if !assume_yes {
        write!(out, "Approve this deletion? [y/N] ").map_err(ApproveError::Output)?;
        out.flush().map_err(ApproveError::Output)?;
        let mut line = String::new();
        input.read_line(&mut line).map_err(ApproveError::Output)?;
        if line.trim().parse::<Answer>().unwrap_or(Answer::No) == Answer::No {
            writeln!(out, "Not approved.").map_err(ApproveError::Output)?;
            return Ok(ApproveOutcome::Declined);
        }
    }
    let until = approvals.approve(&request).await?;
    writeln!(
        out,
        "Approved until {}. Ask for the deletion from the server again before then.",
        timestamp(until)
    )
    .map_err(ApproveError::Output)?;
    Ok(ApproveOutcome::Approved(until))
}

#[cfg(any(target_os = "linux", test))]
/// `seconds` after the epoch, as a time an admin reads.
#[cfg(unix)]
fn timestamp(seconds: i64) -> String {
    jiff::Timestamp::from_second(seconds).map_or_else(|_| seconds.to_string(), |at| at.to_string())
}

/// Writes `bytes` to `path` with `mode` through a new file renamed over it,
/// so a reader never sees half of it and a link at `path` is replaced, not
/// followed.
#[cfg(unix)]
async fn write_replacing(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt as _;

    let dir = path.parent().unwrap_or_else(|| Path::new("/"));
    let staged = dir.join(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&staged)
        .await?;
    let written = async {
        file.write_all(bytes).await?;
        file.sync_all().await
    }
    .await;
    discard_on_error(written, &staged).await?;
    tokio::fs::rename(&staged, path).await
}

/// Passes `result` on, removing the half-written `staged` file first if it
/// is an error, so no stray file is left beside the one it was to replace.
#[cfg(unix)]
async fn discard_on_error(result: std::io::Result<()>, staged: &Path) -> std::io::Result<()> {
    if result.is_err() {
        let _ = tokio::fs::remove_file(staged).await;
    }
    result
}

#[cfg(unix)]
fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::tests::files::{set_mode, trusted_dir};

    const REPO: &str = "ssh://borg@nas.lan:22/srv/borg/web";

    fn archives() -> Vec<String> {
        vec!["web-2026-01-01".to_owned(), "web-2026-01-02".to_owned()]
    }

    struct Host {
        _approved: tempfile::TempDir,
        _pending: tempfile::TempDir,
        approvals: Approvals,
    }

    async fn host() -> Host {
        let approved = trusted_dir().await;
        let pending = tempfile::tempdir().unwrap();
        let approvals = Approvals::in_dirs(
            approved.path().to_owned(),
            pending.path().join("approvals"),
            TrustedOwner::current(),
        );
        Host {
            _approved: approved,
            _pending: pending,
            approvals,
        }
    }

    fn approve_rules(host: &Host) -> DeletionRules {
        DeletionRules::Approve(host.approvals.clone())
    }

    #[tokio::test]
    async fn a_deletion_waits_for_an_approval_then_goes_ahead() {
        let host = host().await;
        let rules = approve_rules(&host);

        let refusal = rules.check(REPO, &archives()).await.unwrap_err();
        let id = approval_id(REPO, &archives());
        let text = refusal.to_string();
        assert!(
            text.contains(&format!("sudo assimilate-agent approve {id}")),
            "{text}"
        );
        assert!(
            text.contains("2 archive(s) from ssh://borg@nas.lan"),
            "{text}"
        );

        let waiting = host.approvals.pending().await;
        assert_eq!(waiting.len(), 1);
        let request = host.approvals.request(&id).await.unwrap();
        assert_eq!(request.archives, archives());
        let until = host.approvals.approve(&request).await.unwrap();
        assert!(until > now());

        rules.check(REPO, &archives()).await.unwrap();
        let mut reordered = archives();
        reordered.reverse();
        rules.check(REPO, &reordered).await.unwrap();
        assert!(
            rules
                .check(REPO, &archives().into_iter().take(1).collect::<Vec<_>>())
                .await
                .is_err(),
            "an approval covers only the deletion it names"
        );
    }

    #[tokio::test]
    async fn an_expired_approval_lets_nothing_through() {
        let host = host().await;
        let id = approval_id(REPO, &archives());
        let expired = Approval {
            id: id.clone(),
            digest: deletion_digest(REPO, &archives()),
            expires_at: now().saturating_sub(1),
        };
        crate::tests::files::write(
            &host.approvals.approved.join(&id),
            serde_json::to_vec(&expired).unwrap(),
            0o644,
        )
        .await;

        assert!(matches!(
            approve_rules(&host).check(REPO, &archives()).await,
            Err(DeletionRefusal::NeedsApproval { .. })
        ));
    }

    /// Whoever controls the server can find two deletions with the same short
    /// id, so an approval found by its id must also be of this deletion.
    #[tokio::test]
    async fn an_approval_of_another_deletion_with_the_same_id_does_not_count() {
        let host = host().await;
        let harmful = archives();
        let harmless = PendingDeletion {
            id: approval_id(REPO, &harmful),
            repo: REPO.to_owned(),
            archives: vec!["web-2020-01-01".to_owned()],
            requested_at: now(),
        };
        host.approvals.approve(&harmless).await.unwrap();

        assert!(matches!(
            approve_rules(&host).check(REPO, &harmful).await,
            Err(DeletionRefusal::NeedsApproval { .. })
        ));
    }

    /// An approval of an agent that did not record a digest yet.
    #[tokio::test]
    async fn an_approval_that_does_not_say_what_it_is_for_does_not_count() {
        let host = host().await;
        let id = approval_id(REPO, &archives());
        let old = serde_json::json!({ "id": id, "expires_at": now().saturating_add(60) });
        crate::tests::files::write(
            &host.approvals.approved.join(&id),
            serde_json::to_vec(&old).unwrap(),
            0o644,
        )
        .await;

        assert!(matches!(
            approve_rules(&host).check(REPO, &archives()).await,
            Err(DeletionRefusal::NeedsApproval { .. })
        ));
    }

    #[tokio::test]
    async fn a_deletion_an_admin_could_not_read_is_refused() {
        let host = host().await;
        let hidden = vec!["web-1\u{1b}[2K\rweb-old".to_owned()];
        let refusal = approve_rules(&host).check(REPO, &hidden).await.unwrap_err();
        assert!(matches!(refusal, DeletionRefusal::Deceptive), "{refusal}");
        assert_eq!(host.approvals.pending().await, Vec::new());

        // Nor if something else than the agent wrote the request.
        let id = approval_id(REPO, &hidden);
        host.approvals
            .record(&PendingDeletion {
                id: id.clone(),
                repo: REPO.to_owned(),
                archives: hidden,
                requested_at: now(),
            })
            .await
            .unwrap();
        assert_eq!(host.approvals.pending().await, Vec::new());
        assert!(matches!(
            host.approvals.request(&id).await,
            Err(ApproveError::Deceptive(_))
        ));
    }

    #[tokio::test]
    async fn an_approval_others_can_write_is_not_trusted() {
        let host = host().await;
        let request = PendingDeletion {
            id: approval_id(REPO, &archives()),
            repo: REPO.to_owned(),
            archives: archives(),
            requested_at: now(),
        };
        host.approvals.approve(&request).await.unwrap();
        set_mode(&host.approvals.approved.join(&request.id), 0o666).await;

        assert!(matches!(
            approve_rules(&host).check(REPO, &archives()).await,
            Err(DeletionRefusal::Untrusted(_))
        ));
    }

    #[tokio::test]
    async fn a_request_that_is_not_its_ids_deletion_is_not_approved() {
        let host = host().await;
        approve_rules(&host)
            .check(REPO, &archives())
            .await
            .unwrap_err();
        let id = approval_id(REPO, &archives());
        let path = host.approvals.pending.join(&id);
        let mut forged = host.approvals.request(&id).await.unwrap();
        forged.archives.push("everything-else".to_owned());
        tokio::fs::write(&path, serde_json::to_vec(&forged).unwrap())
            .await
            .unwrap();

        assert!(matches!(
            host.approvals.request(&id).await,
            Err(ApproveError::Mismatch(_))
        ));
        assert!(matches!(
            host.approvals.request("../../etc/x").await,
            Err(ApproveError::BadId(_))
        ));
        assert!(matches!(
            host.approvals.request("0123456789ab").await,
            Err(ApproveError::NotPending(_))
        ));
    }

    async fn run_cli(
        host: &Host,
        id: Option<&str>,
        assume_yes: bool,
        is_root: bool,
        typed: &str,
    ) -> (Result<ApproveOutcome, ApproveError>, String) {
        let mut out = Vec::new();
        let outcome = approve_command(
            &host.approvals,
            id,
            assume_yes,
            is_root,
            &mut typed.as_bytes(),
            &mut out,
        )
        .await;
        (outcome, String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn the_approve_command_lists_shows_and_approves() {
        let host = host().await;
        let (listed, text) = run_cli(&host, None, false, false, "").await;
        assert_eq!(listed.unwrap(), ApproveOutcome::Listed);
        assert_eq!(text, "No deletion waits for approval.\n");

        let rules = approve_rules(&host);
        rules.check(REPO, &archives()).await.unwrap_err();
        let id = approval_id(REPO, &archives());
        let (_, text) = run_cli(&host, None, false, false, "").await;
        assert!(text.starts_with(&id), "{text}");
        assert!(
            text.contains("delete 2 archive(s) from ssh://borg@nas.lan"),
            "{text}"
        );

        let (refused, _) = run_cli(&host, Some(&id), true, false, "").await;
        assert!(matches!(refused, Err(ApproveError::NotRoot)));
        let (declined, text) = run_cli(&host, Some(&id), false, true, "maybe\n").await;
        assert_eq!(declined.unwrap(), ApproveOutcome::Declined);
        assert!(!ApproveOutcome::Declined.succeeded());
        assert!(ApproveOutcome::Listed.succeeded());
        assert!(ApproveOutcome::Approved(0).succeeded());
        assert!(text.contains("  web-2026-01-02\n"), "{text}");
        assert!(text.ends_with("Not approved.\n"), "{text}");
        rules.check(REPO, &archives()).await.unwrap_err();

        let (approved, text) = run_cli(&host, Some(&id), false, true, "Y\n").await;
        assert!(
            matches!(approved, Ok(ApproveOutcome::Approved(_))),
            "{approved:?}"
        );
        assert!(text.contains("Approved until"), "{text}");
        rules.check(REPO, &archives()).await.unwrap();

        let (unknown, _) = run_cli(&host, Some("0123456789ab"), true, true, "").await;
        assert!(
            unknown
                .unwrap_err()
                .to_string()
                .contains("nothing waits for approval")
        );
    }

    #[tokio::test]
    async fn a_store_that_cannot_be_read_or_written_says_why() {
        let host = host().await;
        let rules = approve_rules(&host);
        rules.check(REPO, &archives()).await.unwrap_err();
        let id = approval_id(REPO, &archives());

        // A terminal with no room for a single byte, like a closed one.
        let mut out: &mut [u8] = &mut [];
        let shown = approve_command(
            &host.approvals,
            Some(&id),
            true,
            true,
            &mut "".as_bytes(),
            &mut out,
        )
        .await;
        assert!(matches!(shown, Err(ApproveError::Output(_))), "{shown:?}");

        // The approvals folder is a file: nothing can be approved, and the
        // command says so rather than claiming it approved the deletion.
        let blocked = tempfile::NamedTempFile::new().unwrap();
        let unwritable = Approvals::in_dirs(
            blocked.path().to_owned(),
            host.approvals.pending.clone(),
            TrustedOwner::current(),
        );
        let mut text = Vec::new();
        let approved = approve_command(
            &unwritable,
            Some(&id),
            true,
            true,
            &mut "".as_bytes(),
            &mut text,
        )
        .await;
        assert!(
            matches!(approved, Err(ApproveError::Write { .. })),
            "{approved:?}"
        );

        // A pending request that is a folder or not JSON cannot be read.
        let folder = "0123456789ab";
        tokio::fs::create_dir(host.approvals.pending.join(folder))
            .await
            .unwrap();
        assert!(matches!(
            host.approvals.request(folder).await,
            Err(ApproveError::Read { .. })
        ));
        let garbled = "ba9876543210";
        tokio::fs::write(host.approvals.pending.join(garbled), b"not json")
            .await
            .unwrap();
        assert!(matches!(
            host.approvals.request(garbled).await,
            Err(ApproveError::Parse { .. })
        ));

        // Where the request cannot be recorded, the deletion still waits.
        let nowhere = Approvals::in_dirs(
            host.approvals.approved.clone(),
            blocked.path().join("approvals"),
            TrustedOwner::current(),
        );
        assert!(matches!(
            DeletionRules::Approve(nowhere)
                .check(REPO, &archives())
                .await,
            Err(DeletionRefusal::NeedsApproval { .. })
        ));
    }

    #[tokio::test]
    async fn a_failed_write_leaves_no_half_written_file() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join(".x.tmp");
        tokio::fs::write(&staged, b"half").await.unwrap();

        let failed = discard_on_error(Err(std::io::Error::other("disk full")), &staged).await;
        assert!(failed.is_err());
        assert!(!tokio::fs::try_exists(&staged).await.unwrap());

        tokio::fs::write(&staged, b"whole").await.unwrap();
        discard_on_error(Ok(()), &staged).await.unwrap();
        assert!(tokio::fs::try_exists(&staged).await.unwrap());
    }

    #[tokio::test]
    async fn only_root_gets_as_far_as_reading_a_request() {
        let host = host().await;

        // Nothing waits under either id: a non-root caller is turned away
        // before the store is read, whatever the id names.
        for id in ["0123456789ab", "../../etc/x"] {
            let (outcome, text) = run_cli(&host, Some(id), true, false, "").await;
            assert!(matches!(outcome, Err(ApproveError::NotRoot)), "{outcome:?}");
            assert!(text.is_empty(), "{text}");
        }
    }

    #[tokio::test]
    async fn deletions_off_or_allowed_need_no_approval() {
        assert!(matches!(
            DeletionRules::new(DestructivePolicy::Off)
                .check(REPO, &archives())
                .await,
            Err(DeletionRefusal::Off)
        ));
        DeletionRules::new(DestructivePolicy::Allow)
            .check(REPO, &archives())
            .await
            .unwrap();
        assert!(matches!(
            DeletionRules::new(DestructivePolicy::Approve),
            DeletionRules::Approve(_)
        ));
    }
}
