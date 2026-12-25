// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Archives mounted read-only on this host with `borg mount`.
//!
//! borg serves a mount from a process of its own that holds the repository's
//! lock until it ends, so a mount nobody uses keeps backups waiting. Each one
//! is therefore watched for as long as it lives (see [`session`]) and ends by
//! itself. Its files are only there for the user the agent runs as: the mount
//! never allows other users, and its mount point is a directory only the
//! agent and root can reach through (see [`point`]).

mod fuse;
mod point;
mod session;

#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use shared::mounts::{AgentMount, DEFAULT_MOUNT_BASE, MountRequest, UnmountReason};
use tokio::sync::watch;

pub use self::{
    fuse::detach_leftovers,
    session::{MountJob, Timing},
};

/// Names the directory below which the agent makes mount points, for one that
/// doesn't run as root and so can't use [`DEFAULT_MOUNT_BASE`].
const MOUNT_DIR_VAR: &str = "BORG_MOUNT_DIR";

/// The directory `configured` names, or [`DEFAULT_MOUNT_BASE`] when it names
/// none or one relative to wherever the agent was started.
fn base_dir(configured: Option<OsString>) -> PathBuf {
    configured
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| PathBuf::from(DEFAULT_MOUNT_BASE))
}

/// Where mounts go and how the host is asked about them; everything but the
/// defaults is for tests.
#[derive(Debug, Clone)]
pub struct MountHost {
    /// The directory below which the agent makes mount points of its own.
    base: PathBuf,
    /// The directory above which nobody else's hand is checked: `/`.
    trusted_root: PathBuf,
    /// The kernel's list of mounts.
    mountinfo: PathBuf,
    /// The FUSE device.
    device: PathBuf,
}

impl Default for MountHost {
    fn default() -> Self {
        Self {
            base: base_dir(std::env::var_os(MOUNT_DIR_VAR)),
            trusted_root: PathBuf::from("/"),
            mountinfo: PathBuf::from(crate::snapshot::MOUNTINFO),
            device: PathBuf::from("/dev/fuse"),
        }
    }
}

#[cfg(test)]
impl MountHost {
    /// A host whose mount points, mount table and FUSE device are all below
    /// `root`, which stands in for `/`.
    #[must_use]
    pub fn for_tests(root: &Path) -> Self {
        Self {
            base: root.join("mounts"),
            trusted_root: root.to_owned(),
            mountinfo: root.join("mountinfo"),
            device: root.join("fuse"),
        }
    }

    /// This host's own FUSE, with mount points below `root`.
    #[must_use]
    pub fn real_below(root: &Path) -> Self {
        Self {
            base: root.join("mounts"),
            trusted_root: root.to_owned(),
            ..Self::default()
        }
    }
}

struct Held {
    mount: AgentMount,
    stop: watch::Sender<Option<UnmountReason>>,
}

/// The mounts this agent holds, from the moment one is asked for until it is
/// gone again.
#[derive(Clone, Default)]
pub struct Mounts(Arc<Mutex<BTreeMap<String, Held>>>);

impl Mounts {
    fn held(&self) -> MutexGuard<'_, BTreeMap<String, Held>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Lists the mount `request` asks for until the returned ticket is
    /// dropped. `None` when there is already one with its id.
    #[must_use]
    pub fn begin(&self, request: &MountRequest) -> Option<Ticket> {
        let mut held = self.held();
        if held.contains_key(&request.request_id) {
            return None;
        }
        let (stop, stopped) = watch::channel(None);
        let mount = AgentMount {
            request_id: request.request_id.clone(),
            repo_id: request.repo_id,
            archive_name: request.archive_name.clone(),
            mount_point: None,
            idle_timeout_minutes: request.idle_timeout_minutes,
        };
        held.insert(request.request_id.clone(), Held { mount, stop });
        drop(held);
        Some(Ticket {
            id: request.request_id.clone(),
            mounts: self.clone(),
            stopped,
        })
    }

    /// Asks for the mount `id` to end. Returns whether there is one.
    #[must_use]
    pub fn stop(&self, id: &str, reason: UnmountReason) -> bool {
        self.held()
            .get(id)
            .map(|held| held.stop_for(reason))
            .is_some()
    }

    /// Asks for every mount to end.
    pub fn stop_all(&self, reason: UnmountReason) {
        for held in self.held().values() {
            held.stop_for(reason);
        }
    }

    /// Every mount, those still being made included.
    #[must_use]
    pub fn list(&self) -> Vec<AgentMount> {
        self.held()
            .values()
            .map(|held| held.mount.clone())
            .collect()
    }

    /// borg patterns that keep mounted archives out of a backup, which would
    /// otherwise store them again.
    #[must_use]
    pub fn exclude_patterns(&self) -> Vec<String> {
        self.exclude_patterns_with(&base_dir(std::env::var_os(MOUNT_DIR_VAR)))
    }

    fn exclude_patterns_with(&self, base: &Path) -> Vec<String> {
        let elsewhere = self
            .held()
            .values()
            .filter_map(|held| held.mount.mount_point.clone())
            .filter(|point| !Path::new(point).starts_with(base))
            .collect::<Vec<_>>();
        std::iter::once(base.display().to_string())
            .chain(elsewhere)
            .map(|point| format!("pp:{point}"))
            .collect()
    }
}

impl Held {
    /// Asks for this mount to end; the first reason given is the one kept.
    fn stop_for(&self, reason: UnmountReason) {
        self.stop.send_if_modified(|stop| {
            let first = stop.is_none();
            stop.get_or_insert(reason);
            first
        });
    }
}

/// One mount's place in [`Mounts`], held by the task that serves it.
pub struct Ticket {
    id: String,
    mounts: Mounts,
    stopped: watch::Receiver<Option<UnmountReason>>,
}

impl Ticket {
    /// The mount's id.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Lists the mount as being at `point`.
    fn mounted_at(&self, point: &str) {
        if let Some(held) = self.mounts.held().get_mut(&self.id) {
            held.mount.mount_point = Some(point.to_owned());
        }
    }

    /// Waits until the mount is asked to end.
    async fn stopped(&mut self) -> UnmountReason {
        self.stopped
            .wait_for(Option::is_some)
            .await
            .ok()
            .and_then(|reason| *reason)
            .unwrap_or(UnmountReason::AgentStopped)
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.mounts.held().remove(&self.id);
    }
}
