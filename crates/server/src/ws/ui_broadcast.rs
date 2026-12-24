// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, RwLock},
};

use shared::{hooks::AgentLogLine, protocol::ServerToUi, time::Timestamp};
use tokio::sync::broadcast;

const CHANNEL_CAPACITY: usize = 128;

/// How many script output lines are kept per running backup for a client that
/// connects mid-run. Matches what the UI's progress card keeps.
const MAX_REPLAYED_HOOK_LINES: usize = 200;

/// Snapshot of a repository import operation's progress.
#[derive(Debug, Clone)]
pub struct ImportProgressSnapshot {
    /// Number of items processed so far.
    pub progress: i32,
    /// Total number of items to process.
    pub total: i32,
    /// Optional human-readable status message.
    pub message: Option<String>,
}

/// Snapshot of an actively running backup operation.
#[derive(Debug, Clone)]
pub struct ActiveBackupSnapshot {
    /// Hostname of the agent running the backup.
    pub hostname: String,
    /// Id of the agent running the backup; what decides who may see it.
    pub agent_id: i64,
    /// Display name of the repository being backed up.
    pub target_name: String,
    /// Borg archive name being created (set once the backup starts).
    pub archive_name: Option<String>,
    /// ID of the schedule that triggered this backup, if any.
    pub schedule_id: Option<i64>,
    /// Repository ID being backed up.
    pub repo_id: i64,
    /// Most recent archive progress line from the agent.
    pub progress_line: Option<String>,
    /// The newest lines the pre- and post-backup commands printed.
    pub hook_lines: VecDeque<String>,
    /// When the backup actually started.
    pub started_at: Timestamp,
}

/// Broadcast channel for real-time UI events sent to all connected browser clients.
#[derive(Debug, Clone)]
pub struct UiBroadcast {
    sender: Arc<broadcast::Sender<ServerToUi>>,
    import_progress: Arc<RwLock<HashMap<i64, ImportProgressSnapshot>>>,
    /// By repository and agent: several agents can back up into one
    /// repository, and none may take down another's progress.
    active_backups: Arc<RwLock<HashMap<(i64, i64), ActiveBackupSnapshot>>>,
}

impl Default for UiBroadcast {
    fn default() -> Self {
        Self::new()
    }
}

impl UiBroadcast {
    /// Create a new broadcast with a channel capacity of 128.
    #[must_use]
    pub fn new() -> Self {
        let (sender, _) = broadcast::channel(CHANNEL_CAPACITY);
        Self {
            sender: Arc::new(sender),
            import_progress: Arc::new(RwLock::new(HashMap::new())),
            active_backups: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    /// Broadcast an event to all connected UI clients and update internal state
    /// (import progress, active backup tracking) as needed.
    pub fn send(&self, event: ServerToUi) {
        match &event {
            ServerToUi::ImportProgress {
                repo_id,
                progress,
                total,
                message,
            } => {
                self.set_import_progress(
                    *repo_id,
                    ImportProgressSnapshot {
                        progress: *progress,
                        total: *total,
                        message: message.clone(),
                    },
                );
            }
            ServerToUi::BackupCompleted {
                agent_id, report, ..
            } => {
                self.clear_active_backup(report.repo_id.0, *agent_id);
            }
            ServerToUi::BackupStopped {
                agent_id, repo_id, ..
            } => {
                self.clear_active_backup(*repo_id, *agent_id);
            }
            ServerToUi::BackupLog {
                hostname,
                agent_id,
                schedule_id,
                repo_id,
                line,
            } => {
                self.update_active_backup_progress(
                    *repo_id,
                    hostname,
                    *agent_id,
                    *schedule_id,
                    line,
                );
            }
            _ => {}
        }
        if let Err(e) = self.sender.send(event) {
            tracing::trace!(error = %e, "ui broadcast: no receivers");
        }
    }

    /// Subscribe to the broadcast channel.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<ServerToUi> {
        self.sender.subscribe()
    }

    /// Record or update the import progress snapshot for a given repo.
    pub fn set_import_progress(&self, repo_id: i64, snapshot: ImportProgressSnapshot) {
        if let Ok(mut map) = self.import_progress.write() {
            map.insert(repo_id, snapshot);
        }
    }

    /// Remove the import progress snapshot for a given repo.
    pub fn clear_import_progress(&self, repo_id: i64) {
        if let Ok(mut map) = self.import_progress.write() {
            map.remove(&repo_id);
        }
    }

    /// Return all current import progress snapshots (repo ID + snapshot pairs).
    #[must_use]
    pub fn current_import_snapshots(&self) -> Vec<(i64, ImportProgressSnapshot)> {
        self.import_progress.read().map_or_else(
            |_| Vec::new(),
            |map| {
                map.iter()
                    .map(|(&repo_id, snap)| (repo_id, snap.clone()))
                    .collect()
            },
        )
    }

    /// Return all current active backup snapshots.
    #[must_use]
    pub fn current_active_backups(&self) -> Vec<ActiveBackupSnapshot> {
        self.active_backups
            .read()
            .map_or_else(|_| Vec::new(), |map| map.values().cloned().collect())
    }

    /// Record a new active backup of an agent into a repo.
    pub fn set_active_backup(&self, snapshot: ActiveBackupSnapshot) {
        if let Ok(mut map) = self.active_backups.write() {
            map.insert((snapshot.repo_id, snapshot.agent_id), snapshot);
        }
    }

    /// Announce every backup still recorded as active as stopped, which also
    /// clears it - for the system reset, which cancels them all at once.
    pub fn stop_all_active_backups(&self) {
        self.current_active_backups()
            .into_iter()
            .for_each(|backup| {
                self.send(ServerToUi::BackupStopped {
                    hostname: backup.hostname,
                    agent_id: backup.agent_id,
                    target_name: backup.target_name,
                    repo_id: backup.repo_id,
                    schedule_id: backup.schedule_id,
                });
            });
    }

    /// Remove the entry of `agent_id`'s active backup into a repo.
    pub fn clear_active_backup(&self, repo_id: i64, agent_id: i64) {
        if let Ok(mut map) = self.active_backups.write() {
            map.remove(&(repo_id, agent_id));
        }
    }

    /// Remove every active backup entry of an agent that was deleted, and so
    /// will never report the end of one.
    pub fn clear_active_backups_of(&self, agent_id: i64) {
        if let Ok(mut map) = self.active_backups.write() {
            map.retain(|_, backup| backup.agent_id != agent_id);
        }
    }

    fn update_active_backup_progress(
        &self,
        repo_id: i64,
        hostname: &str,
        agent_id: i64,
        schedule_id: Option<i64>,
        line: &str,
    ) {
        // Borg's final progress line before completion (`"finished": true`) omits
        // nfiles/original_size/path; skip it and keep the last known progress so a
        // client reconnecting mid-backup gets replayed real data instead of a
        // snapshot with those fields missing (mirrors the UI's
        // `parseArchiveProgress`, which applies the same rule when consuming it).
        let is_complete_archive_progress = serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|value| {
                value.get("type").and_then(serde_json::Value::as_str) == Some("archive_progress")
                    && value
                        .get("nfiles")
                        .is_some_and(serde_json::Value::is_number)
                    && value
                        .get("original_size")
                        .is_some_and(serde_json::Value::is_number)
                    && value.get("path").is_some_and(serde_json::Value::is_string)
            });
        let is_hook_output = serde_json::from_str::<AgentLogLine>(line).is_ok();
        if !is_complete_archive_progress && !is_hook_output {
            return;
        }
        if let Ok(mut map) = self.active_backups.write() {
            let entry = map
                .entry((repo_id, agent_id))
                .or_insert_with(|| ActiveBackupSnapshot {
                    hostname: hostname.to_owned(),
                    agent_id,
                    target_name: String::new(),
                    archive_name: None,
                    schedule_id,
                    repo_id,
                    progress_line: None,
                    hook_lines: VecDeque::new(),
                    started_at: Timestamp::now(),
                });
            hostname.clone_into(&mut entry.hostname);
            entry.schedule_id = schedule_id;
            if is_hook_output {
                if entry.hook_lines.len() == MAX_REPLAYED_HOOK_LINES {
                    entry.hook_lines.pop_front();
                }
                entry.hook_lines.push_back(line.to_owned());
            } else {
                entry.progress_line = Some(line.to_owned());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNNING_PROGRESS_LINE: &str =
        r#"{"type":"archive_progress","nfiles":42,"original_size":1024,"path":"/srv"}"#;

    /// Seeds a running backup snapshot for repo 20 and sends one complete
    /// `archive_progress` line for it.
    fn seed_running_backup(broadcast: &UiBroadcast) {
        broadcast.set_active_backup(ActiveBackupSnapshot {
            hostname: "web-server-01".to_string(),
            agent_id: 4,
            target_name: "server-daily".to_string(),
            archive_name: Some("server-daily-2026-06-27T00:00:00".to_string()),
            schedule_id: Some(8),
            repo_id: 20,
            progress_line: None,
            hook_lines: VecDeque::new(),
            started_at: Timestamp::now(),
        });
        broadcast.send(ServerToUi::BackupLog {
            hostname: "web-server-01".to_string(),
            agent_id: 4,
            schedule_id: Some(8),
            repo_id: 20,
            line: RUNNING_PROGRESS_LINE.to_string(),
        });
    }

    /// A client that reconnects mid-backup still gets progress for a run the server
    /// saw no start for: the first complete progress line creates its snapshot.
    #[test]
    fn a_progress_line_for_an_unseen_backup_creates_its_snapshot() {
        let broadcast = UiBroadcast::new();
        let before = Timestamp::now();

        broadcast.send(ServerToUi::BackupLog {
            hostname: "web-server-01".to_string(),
            agent_id: 4,
            schedule_id: Some(8),
            repo_id: 31,
            line: RUNNING_PROGRESS_LINE.to_string(),
        });

        let snapshots = broadcast.current_active_backups();
        let snapshot = snapshots.iter().find(|s| s.repo_id == 31).unwrap();
        assert_eq!(snapshot.hostname, "web-server-01");
        assert_eq!(snapshot.agent_id, 4);
        assert_eq!(snapshot.schedule_id, Some(8));
        assert_eq!(
            snapshot.progress_line.as_deref(),
            Some(RUNNING_PROGRESS_LINE)
        );
        assert!(snapshot.started_at >= before);
    }

    /// Two agents back up into repo 20: each one's end, and its deletion,
    /// leaves the other's progress alone.
    #[test]
    fn agents_sharing_a_repo_have_their_own_active_backup() {
        let broadcast = UiBroadcast::new();
        let active_agents = || {
            let mut ids: Vec<i64> = broadcast
                .current_active_backups()
                .iter()
                .map(|backup| backup.agent_id)
                .collect();
            ids.sort_unstable();
            ids
        };
        seed_running_backup(&broadcast);
        for agent_id in [5, 6, 7] {
            broadcast.send(ServerToUi::BackupLog {
                hostname: "web-server-01".to_string(),
                agent_id,
                schedule_id: Some(8),
                repo_id: 20,
                line: RUNNING_PROGRESS_LINE.to_string(),
            });
        }
        assert_eq!(active_agents(), [4, 5, 6, 7]);

        broadcast.send(ServerToUi::BackupCompleted {
            hostname: "web-server-01".to_string(),
            agent_id: 5,
            target_name: "server-daily".to_string(),
            report: Box::new(crate::test_support::backup_report(10, 20, Some(8))),
        });
        assert_eq!(active_agents(), [4, 6, 7]);

        broadcast.send(ServerToUi::BackupStopped {
            hostname: "web-server-01".to_string(),
            agent_id: 6,
            target_name: "server-daily".to_string(),
            repo_id: 20,
            schedule_id: Some(8),
        });
        assert_eq!(active_agents(), [4, 7]);

        broadcast.clear_active_backups_of(7);
        assert_eq!(active_agents(), [4]);
    }

    #[test]
    fn stopping_all_active_backups_announces_and_clears_each() {
        let broadcast = UiBroadcast::new();
        seed_running_backup(&broadcast);
        let mut rx = broadcast.subscribe();

        broadcast.stop_all_active_backups();

        assert!(broadcast.current_active_backups().is_empty());
        let stopped = rx.try_recv().unwrap();
        assert!(matches!(
            stopped,
            ServerToUi::BackupStopped {
                hostname,
                agent_id: 4,
                target_name,
                repo_id: 20,
                schedule_id: Some(8),
            } if hostname == "web-server-01" && target_name == "server-daily"
        ));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn import_progress_events_update_snapshots() {
        let broadcast = UiBroadcast::new();
        broadcast.send(ServerToUi::ImportProgress {
            repo_id: 7,
            progress: 3,
            total: 5,
            message: Some("Finalizing import\u{2026}".to_string()),
        });

        let snapshots = broadcast.current_import_snapshots();
        assert_eq!(snapshots.len(), 1);
        let (repo_id, snapshot) = snapshots.first().unwrap();
        assert_eq!(*repo_id, 7);
        assert_eq!(snapshot.progress, 3);
        assert_eq!(snapshot.total, 5);
        assert_eq!(
            snapshot.message.as_deref(),
            Some("Finalizing import\u{2026}")
        );
    }

    #[test]
    fn backup_events_update_and_clear_active_snapshots() {
        let broadcast = UiBroadcast::new();
        seed_running_backup(&broadcast);

        let snapshots = broadcast.current_active_backups();
        assert_eq!(snapshots.len(), 1);
        let snapshot = snapshots.first().unwrap();
        assert_eq!(snapshot.repo_id, 20);
        assert_eq!(snapshot.schedule_id, Some(8));
        assert_eq!(
            snapshot.progress_line.as_deref(),
            Some(RUNNING_PROGRESS_LINE)
        );

        broadcast.send(ServerToUi::BackupCompleted {
            hostname: "web-server-01".to_string(),
            agent_id: 4,
            target_name: "server-daily".to_string(),
            report: Box::new(crate::test_support::backup_report(10, 20, Some(8))),
        });

        assert_eq!(broadcast.current_active_backups().len(), 0);
    }

    /// A client connecting mid-run is replayed what the scripts printed, newest
    /// lines only, without losing the last progress line.
    #[test]
    fn hook_output_is_kept_up_to_the_cap_next_to_progress() {
        let broadcast = UiBroadcast::new();
        seed_running_backup(&broadcast);
        let hook_line = |n: usize| {
            format!(
                r#"{{"type":"hook_output","phase":"pre_backup","stream":"stdout","line":"{n}"}}"#
            )
        };

        for n in 0..=MAX_REPLAYED_HOOK_LINES {
            broadcast.send(ServerToUi::BackupLog {
                hostname: "web-server-01".to_string(),
                agent_id: 4,
                schedule_id: Some(8),
                repo_id: 20,
                line: hook_line(n),
            });
        }

        let snapshots = broadcast.current_active_backups();
        let snapshot = snapshots.first().unwrap();
        assert_eq!(snapshot.hook_lines.len(), MAX_REPLAYED_HOOK_LINES);
        assert_eq!(snapshot.hook_lines.front(), Some(&hook_line(1)));
        assert_eq!(
            snapshot.hook_lines.back(),
            Some(&hook_line(MAX_REPLAYED_HOOK_LINES))
        );
        assert_eq!(
            snapshot.progress_line.as_deref(),
            Some(RUNNING_PROGRESS_LINE)
        );
    }

    #[test]
    fn finished_archive_progress_line_does_not_clobber_last_known_progress() {
        let broadcast = UiBroadcast::new();
        seed_running_backup(&broadcast);

        // Borg's final progress line omits nfiles/original_size/path; it must be
        // ignored rather than overwriting the last complete progress line, or a
        // client reconnecting after this point would be replayed no usable data.
        broadcast.send(ServerToUi::BackupLog {
            hostname: "web-server-01".to_string(),
            agent_id: 4,
            schedule_id: Some(8),
            repo_id: 20,
            line: r#"{"type":"archive_progress","finished":true,"time":1750000000}"#.to_string(),
        });

        let snapshots = broadcast.current_active_backups();
        assert_eq!(snapshots.len(), 1);
        let snapshot = snapshots.first().unwrap();
        assert_eq!(
            snapshot.progress_line.as_deref(),
            Some(RUNNING_PROGRESS_LINE)
        );
    }
}
