// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The facts behind the protection score, read for every host at once.

use shared::{
    provider::HostProvider, snapshot::FsSnapshotMode, time::Timestamp, types::BorgEncryption,
};
use sqlx::PgPool;

use super::IMPORTED_TOKEN_HASH;
use crate::error::ApiError;

/// How borg ends the warning about a file that changed while it was read.
const FILE_CHANGED: &str = ": file changed while we backed it up";

/// A host that can be protected: neither hidden nor an imported placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRow {
    /// The host.
    pub agent_id: i64,
    /// Its hostname.
    pub hostname: String,
    /// Its domain.
    pub domain: Option<String>,
    /// Virtual machines found on it that are to be backed up.
    pub vms: i64,
    /// Databases found on it that are to be backed up.
    pub databases: i64,
}

/// One host's backups into one repository by an enabled schedule.
#[derive(Debug, Clone)]
pub struct TargetRow {
    /// The host.
    pub agent_id: i64,
    /// The schedule.
    pub schedule_id: i64,
    /// Its name, or its first repository's.
    pub schedule_name: String,
    /// When it runs.
    pub cron_expression: String,
    /// When it last ran.
    pub last_run_at: Option<Timestamp>,
    /// The paths it reads on this host.
    pub paths: Vec<String>,
    /// Whether it takes the host's virtual machines.
    pub takes_vms: bool,
    /// Whether it takes the host's databases.
    pub takes_databases: bool,
    /// Whether it reads files from filesystem snapshots.
    pub fs_snapshot: FsSnapshotMode,
    /// The repository.
    pub repo_id: i64,
    /// Its name.
    pub repo_name: String,
    /// Its encryption mode.
    pub encryption: BorgEncryption,
    /// Who runs the host the repository is on.
    pub provider: HostProvider,
    /// The machine the repository is on.
    pub repo_machine_id: i64,
    /// The machine the host runs on.
    pub host_machine_id: i64,
    /// Where the repository's machine is, if that is known.
    pub repo_location: Option<String>,
    /// Where the host's machine is, if that is known.
    pub host_location: Option<String>,
    /// Whether the repository's login is set to append-only.
    pub append_only: bool,
    /// Whether the latest look at the repository's host found the restriction.
    pub restriction_in_place: Option<bool>,
    /// Whether the repository's enabled copy in S3 storage succeeded last time,
    /// is not behind and holds a backup of the host. `None` without such a copy,
    /// or while it is too new to tell.
    pub s3_copy_current: Option<bool>,
    /// When a backup last wrote a complete archive.
    pub last_success_at: Option<Timestamp>,
    /// Whether that backup warned about a file that changed while it was read.
    pub files_changed: Option<bool>,
    /// When the backup that is under way started.
    pub running_since: Option<Timestamp>,
}

impl TargetRow {
    /// Whether no backup could have ended yet, so that having none says
    /// nothing.
    #[must_use]
    pub const fn awaits_first_run(&self) -> bool {
        self.last_run_at.is_none() || self.running_since.is_some()
    }
}

/// Every host that can be protected, by name.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn hosts(pool: &PgPool) -> Result<Vec<HostRow>, ApiError> {
    sqlx::query_as!(
        HostRow,
        r#"
        SELECT a.id AS agent_id, a.hostname, a.domain,
               (SELECT COUNT(*) FROM agent_vms v
                WHERE v.agent_id = a.id
                  AND COALESCE(v.included, a.vm_snapshot_selection = 'all')) AS "vms!",
               (SELECT COUNT(*) FROM agent_database_sources d
                WHERE d.agent_id = a.id
                  AND COALESCE(d.included, a.database_selection = 'all')) AS "databases!"
        FROM agents a
        WHERE NOT a.is_hidden AND a.agent_token_hash <> $1
        ORDER BY a.hostname, a.domain
        "#,
        IMPORTED_TOKEN_HASH,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}

/// Every target of the enabled backup schedules that write into an enabled
/// repository.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the database query fails.
pub async fn targets(pool: &PgPool) -> Result<Vec<TargetRow>, ApiError> {
    sqlx::query_as!(
        TargetRow,
        r#"
        SELECT a.id AS agent_id, s.id AS schedule_id,
               COALESCE(NULLIF(s.name, ''), r.name) AS "schedule_name!",
               s.cron_expression, s.last_run_at AS "last_run_at?: Timestamp",
               CASE s.files_mode
                   WHEN 'host' THEN a.default_backup_paths
                   WHEN 'own' THEN ARRAY(
                       SELECT b.path FROM backup_sources b
                       WHERE b.schedule_id = s.id AND b.agent_id IS NOT DISTINCT FROM (
                           SELECT o.agent_id FROM backup_sources o
                           WHERE o.schedule_id = s.id AND o.agent_id = a.id LIMIT 1))
                   ELSE '{}'
               END AS "paths!",
               s.vm_snapshot_enabled AS takes_vms, s.database_backup_enabled AS takes_databases,
               s.fs_snapshot AS "fs_snapshot: FsSnapshotMode",
               r.id AS repo_id, r.name AS repo_name,
               r.encryption AS "encryption: BorgEncryption", h.provider AS "provider: HostProvider",
               h.machine_id AS repo_machine_id, a.machine_id AS host_machine_id,
               rl.name AS "repo_location?", hl.name AS "host_location?",
               l.repo_host_id IS NOT NULL AS "append_only!",
               l.restriction_in_place AS "restriction_in_place?",
               CASE
                   WHEN o.last_outcome <> 'ok' OR COALESCE(o.last_synced_at, o.created_at)
                       < NOW() - make_interval(hours => o.max_lag_hours) THEN FALSE
                   WHEN EXISTS (
                       SELECT 1 FROM backup_reports br
                       WHERE br.schedule_id = s.id AND br.agent_id = a.id AND br.repo_id = r.id
                         AND br.status IN ('success', 'warning') AND NOT br.incomplete
                         AND br.finished_at <= o.last_synced_at) THEN TRUE
               END AS s3_copy_current,
               written.finished_at AS "last_success_at?", written.files_changed AS "files_changed?",
               (SELECT MAX(br.started_at) FROM backup_reports br
                WHERE br.schedule_id = s.id AND br.agent_id = a.id AND br.repo_id = r.id
                  AND br.status = 'started') AS "running_since?: Timestamp"
        FROM schedules s
        JOIN schedule_targets st ON st.schedule_id = s.id
        JOIN agents a ON a.id = st.agent_id
        JOIN schedule_repos sr ON sr.schedule_id = s.id
        JOIN repos r ON r.id = sr.repo_id
        JOIN repo_hosts h ON h.id = r.repo_host_id
        JOIN machines rm ON rm.id = h.machine_id
        LEFT JOIN locations rl ON rl.id = rm.location_id
        JOIN machines hm ON hm.id = a.machine_id
        LEFT JOIN locations hl ON hl.id = hm.location_id
        LEFT JOIN append_only_logins l
          ON l.repo_host_id = r.repo_host_id AND l.ssh_user = r.ssh_user
        LEFT JOIN offsite_copies o ON o.repo_id = r.id AND o.enabled
        LEFT JOIN LATERAL (
            SELECT br.finished_at,
                   EXISTS (SELECT 1 FROM UNNEST(br.warnings) w
                           WHERE RIGHT(w, LENGTH($1)) = $1) AS files_changed
            FROM backup_reports br
            WHERE br.schedule_id = s.id AND br.agent_id = a.id AND br.repo_id = r.id
              AND br.status IN ('success', 'warning') AND NOT br.incomplete
            ORDER BY br.started_at DESC
            LIMIT 1
        ) written ON TRUE
        WHERE s.enabled AND s.schedule_type = 'backup' AND r.enabled
        ORDER BY s.id, sr.execution_order
        "#,
        FILE_CHANGED,
    )
    .fetch_all(pool)
    .await
    .map_err(ApiError::Database)
}
