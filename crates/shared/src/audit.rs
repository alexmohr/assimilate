// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What an audit log entry records: the action taken and that action's own
//! details, as one type rather than a free-form action string beside an
//! arbitrary JSON blob.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

mod console;
mod grants;
mod quota;

pub use console::BorgConsoleSubcommand;
pub use grants::{RepoPermission, RolePermission};
pub use quota::{InvalidQuotaLimits, QuotaLimits, QuotaThreshold};

use crate::{
    notifications::{ChannelType, EventType},
    types::BorgEncryption,
};

/// How a user proved who they are when logging in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum LoginMethod {
    /// A password alone, for an account without two-factor authentication.
    Password,
    /// A password followed by a TOTP code.
    Totp,
    /// A password followed by a single-use recovery code.
    RecoveryCode,
    /// Single sign-on: the `OpenID` Connect provider vouched for them.
    Sso,
}

/// How an agent deploy ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum AgentDeployOutcome {
    /// Every step finished and the restarted agent connected back.
    Succeeded,
    /// Nothing was done: the agent already ran the version on offer.
    Skipped,
    /// A step failed; the agent's current token stays valid.
    Failed,
}

/// How an agent's update of itself ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum AgentSelfUpdateOutcome {
    /// The agent came back running the new version.
    Succeeded,
    /// It did not; the agent keeps running the build it had.
    Failed,
}

/// One host of an upgrade rollout, as its start is recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct UpgradeRolloutHost {
    /// The agent's id.
    #[ts(type = "number")]
    pub agent_id: i64,
    /// The agent's hostname.
    pub hostname: String,
    /// How it is upgraded.
    pub method: crate::responses::UpgradeMethod,
}

/// An audited action and its details, stored as the adjacent `action` and
/// `details` columns of the `audit_log` table and sent the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
#[serde(tag = "action", content = "details", rename_all = "snake_case")]
pub enum AuditEvent {
    /// An archive was deleted from a repository.
    DeleteArchive {
        /// The deleted archive.
        archive: String,
        /// Whether it was a forced deletion, which skips metadata borg
        /// cannot read. Absent for an ordinary one.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(optional, as = "Option<bool>")]
        forced: bool,
        /// Whether the agent asked to delete it never answered, so it may
        /// still be there. Absent for a deletion that is known to be done.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(optional, as = "Option<bool>")]
        unconfirmed: bool,
    },
    /// An append-only repository was rolled back to before archives vanished.
    UndoDeletes {
        /// The transaction it went back to.
        target_transaction: u64,
        /// The transaction it went back from.
        last_transaction: u64,
        /// The archives that came back.
        restored: Vec<String>,
        /// The archives written later, which were lost.
        lost: Vec<String>,
    },
    /// The files an undo of deletes had set aside were put back, which undid
    /// the undo.
    PutBackUndoneDeletes {},
    /// The files an undo of deletes had set aside were removed for good.
    RemoveUndoneDeletes {},
    /// An admin ended the waiting time of a deletion on an append-only
    /// repository, so that the archive is deleted right away.
    DeleteArchiveNow {
        /// The archive.
        archive: String,
    },
    /// An admin changed how many days archives deleted from an append-only
    /// repository are kept before they are really deleted.
    SetDeletionDelay {
        /// The days before.
        before: i32,
        /// The days from now on.
        after: i32,
    },
    /// Files from an archive were downloaded.
    DownloadFiles {
        /// The archive the files came from.
        archive: String,
        /// The downloaded paths inside the archive.
        paths: Vec<String>,
        /// How many paths the download asked for. Absent on entries
        /// recorded before it was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path_count: Option<usize>,
    },
    /// An archive, or one directory in it, was exported as a tar download.
    ExportArchive {
        /// The exported archive.
        archive: String,
        /// The directory inside the archive the export was limited to; absent
        /// for the whole archive.
        path: Option<String>,
    },
    /// A file was read from a host as it is now, to compare it with a backup.
    ReadLiveFile {
        /// The host it was read from.
        hostname: String,
        /// The file's path, as the archives hold it.
        path: String,
    },
    /// Files from an archive were restored onto an agent.
    RestoreFiles {
        /// The archive the files came from.
        archive: String,
        /// The restored paths inside the archive.
        paths: Vec<String>,
        /// How many paths the restore asked for. Absent on entries recorded
        /// before it was.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path_count: Option<usize>,
        /// The destination on the agent the paths were restored under, `/`
        /// for their original locations.
        target_path: String,
        /// The agent they were restored onto.
        hostname: String,
    },
    /// A database dump from an archive was restored into the database
    /// server its source runs on.
    RestoreDatabase {
        /// The archive the dump came from.
        archive: String,
        /// The dump's path inside the archive.
        archive_path: String,
        /// The source the dump came from.
        source: crate::database::DatabaseSourceId,
        /// The database that was dumped.
        database: String,
        /// Where it was restored to.
        target: crate::database::DatabaseRestoreTarget,
        /// The agent that restores it.
        hostname: String,
    },
    /// An archive was mounted on an agent.
    MountArchive {
        /// The mounted archive; absent for every archive of the repository.
        archive: Option<String>,
        /// The directory asked for; absent when the agent makes its own.
        mount_point: Option<String>,
        /// The agent it was mounted on.
        hostname: String,
    },
    /// A mounted archive was unmounted.
    UnmountArchive {
        /// The mounted archive; absent for every archive of the repository.
        archive: Option<String>,
        /// The agent it was mounted on.
        hostname: String,
        /// Why the mount ended.
        reason: crate::mounts::UnmountReason,
    },
    /// A repository's key was exported.
    KeyExport {},
    /// A repository's key was imported.
    KeyImport {},
    /// A repository's key passphrase was changed.
    KeyChangePassphrase {},
    /// The passphrase Assimilate uses for a repository was set, after borg
    /// accepted it. The repository's key itself is unchanged.
    SetRepoPassphrase {},
    /// The passphrase Assimilate holds for a repository was shown to an
    /// admin. The passphrase itself is never recorded.
    RevealRepoPassphrase {},
    /// An existing borg repository was added. Its passphrase is never recorded.
    CreateRepo {
        /// The repository's name.
        name: String,
        /// The host it lives on.
        ssh_host: String,
        /// Its path on that host.
        repo_path: String,
    },
    /// A new borg repository was initialised and added. Its passphrase is
    /// never recorded.
    InitRepo {
        /// The repository's name.
        name: String,
        /// The host it lives on.
        ssh_host: String,
        /// Its path on that host.
        repo_path: String,
        /// The encryption mode it was initialised with.
        encryption: BorgEncryption,
    },
    /// A repository's settings or location were changed.
    UpdateRepo {
        /// The repository's name now.
        name: String,
        /// The host it lives on now.
        ssh_host: String,
        /// Its path on that host now.
        repo_path: String,
    },
    /// A repository was removed from Assimilate; its data stays on disk.
    DeleteRepo {
        /// The removed repository's name.
        name: String,
    },
    /// A repository's data was deleted from its host and the repository
    /// removed from Assimilate.
    DestroyRepo {
        /// The destroyed repository's name.
        name: String,
        /// The host it lived on.
        ssh_host: String,
        /// The path that was deleted on that host.
        repo_path: String,
    },
    /// A stale lock on a repository was broken.
    BreakLock {},
    /// A repository's import state was reset, cancelling a sync that was running.
    ResetImport {},
    /// A configuration export was imported. Imported repositories get no
    /// passphrase, so none is recorded.
    ImportConfig {
        /// Hosts it created.
        hosts_created: u32,
        /// Hosts it updated.
        hosts_updated: u32,
        /// Schedules it created.
        schedules_created: u32,
        /// Repositories it created.
        repos_created: u32,
        /// Repositories it updated.
        repos_updated: u32,
    },
    /// A tag was created.
    CreateTag {
        /// The tag's name.
        name: String,
        /// What it tags: repositories or hosts.
        scope: String,
    },
    /// A tag was deleted, along with its assignments.
    DeleteTag {
        /// The deleted tag's name.
        name: String,
    },
    /// The tags of a repository were replaced.
    SetRepoTags {
        /// The names of the tags it has now.
        tags: Vec<String>,
    },
    /// The tags of a host were replaced.
    SetAgentTags {
        /// The host's hostname.
        hostname: String,
        /// The host's domain, if it has one.
        domain: Option<String>,
        /// The names of the tags it has now.
        tags: Vec<String>,
    },
    /// A tag was added to an archive.
    AddArchiveTag {
        /// The tagged archive.
        archive: String,
        /// The tag.
        tag: String,
    },
    /// A tag was removed from an archive.
    RemoveArchiveTag {
        /// The archive.
        archive: String,
        /// The removed tag.
        tag: String,
    },
    /// A repository was re-created with a different encryption mode.
    MigrateEncryption {
        /// The encryption mode it had.
        from: BorgEncryption,
        /// The encryption mode it has now.
        to: BorgEncryption,
        /// Where the original repository was preserved.
        migrated_path: String,
    },
    /// A command was run against a repository from its Borg console.
    ExecBorg {
        /// The borg subcommand that ran.
        subcommand: BorgConsoleSubcommand,
        /// The arguments after the subcommand, as validated and passed to
        /// borg. The console never accepts an argument that carries a secret.
        args: Vec<String>,
    },
    /// A user logged in and was given a session.
    Login {
        /// How they proved who they are.
        method: LoginMethod,
    },
    /// A user logged out, ending their session.
    Logout {},
    /// A user account was created.
    CreateUser {
        /// The new account's username.
        username: String,
    },
    /// A user account was deleted.
    DeleteUser {
        /// The deleted account's username.
        username: String,
    },
    /// An admin set another user's password. The password is never recorded.
    ResetPassword {
        /// The account whose password was set.
        username: String,
    },
    /// The roles a user holds were replaced.
    SetUserRoles {
        /// The user whose roles changed.
        username: String,
        /// The roles they held.
        before: Vec<String>,
        /// The roles they hold now.
        after: Vec<String>,
    },
    /// A group was created.
    CreateGroup {
        /// The new group's name.
        name: String,
    },
    /// A group was renamed or its description changed.
    UpdateGroup {
        /// The group's name now.
        name: String,
        /// The name it had.
        previous_name: String,
    },
    /// A group was deleted.
    DeleteGroup {
        /// The deleted group's name.
        name: String,
    },
    /// The members of a group were replaced.
    SetGroupMembers {
        /// The group whose members changed.
        group: String,
        /// The usernames of its members before.
        before: Vec<String>,
        /// The usernames of its members now.
        after: Vec<String>,
    },
    /// A role was created.
    CreateRole {
        /// The new role's name.
        name: String,
        /// What it grants.
        permissions: Vec<RolePermission>,
    },
    /// A role was renamed or what it grants changed.
    UpdateRole {
        /// The role's name now.
        name: String,
        /// The name it had.
        previous_name: String,
        /// What it granted.
        before: Vec<RolePermission>,
        /// What it grants now.
        after: Vec<RolePermission>,
    },
    /// A role was deleted.
    DeleteRole {
        /// The deleted role's name.
        name: String,
    },
    /// A user's permissions on one repository were granted or changed.
    SetRepoPermission {
        /// The user whose permissions changed.
        username: String,
        /// What they held on the repository; empty if they held nothing.
        before: Vec<RepoPermission>,
        /// What they hold on it now; empty if everything was revoked.
        after: Vec<RepoPermission>,
    },
    /// An admin set what a group's members may do on a repository.
    SetGroupRepoPermission {
        /// The group whose permissions changed.
        group: String,
        /// What it held on the repository; empty if it held nothing.
        before: Vec<RepoPermission>,
        /// What it holds on it now; empty if everything was revoked.
        after: Vec<RepoPermission>,
    },
    /// A user created an API token for themselves. The token is never recorded.
    CreateApiToken {
        /// The token's name.
        name: String,
        /// What a restricted token was given; `None` for any other token.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        permissions: Option<crate::types::ApiTokenPermissions>,
    },
    /// An API token was revoked.
    DeleteApiToken {
        /// The token's name.
        name: String,
        /// The user the token belonged to.
        owner: String,
    },
    /// A user created an enrollment token. The token is never recorded.
    CreateEnrollmentToken {
        /// The hostname the token is restricted to, if any.
        hostname: Option<String>,
        /// When the token stops working.
        expires_at: crate::time::Timestamp,
    },
    /// A host enrolled itself as an agent with an enrollment token.
    UseEnrollmentToken {
        /// The new agent's hostname.
        hostname: String,
        /// The new agent's domain, if it has one.
        domain: Option<String>,
    },
    /// An enrollment token was revoked before a host used it.
    RevokeEnrollmentToken {
        /// The hostname the token was restricted to, if any.
        hostname: Option<String>,
    },
    /// An agent's token was replaced with a new one. Neither token is recorded.
    RegenerateAgentToken {
        /// The agent's hostname.
        hostname: String,
        /// The agent's domain, if it has one.
        domain: Option<String>,
    },
    /// A deploy of the agent over SSH was started: a first install, an
    /// upgrade or a redeploy. Neither the SSH password nor the agent token is
    /// recorded.
    StartAgentDeploy {
        /// The agent's hostname.
        hostname: String,
        /// The agent's domain, if it has one.
        domain: Option<String>,
        /// The host the deploy connects to over SSH.
        ssh_host: String,
        /// The SSH user it connects as.
        ssh_user: String,
        /// The SSH port it connects to.
        ssh_port: u16,
        /// The server URL the deployed agent is told to connect to, or that
        /// the deploy was asked to keep; empty when it keeps the one the
        /// host's agent unit sets without being told which that is.
        server_url: String,
        /// Whether the deploy was forced on an agent that is already current.
        force: bool,
    },
    /// An agent deploy over SSH ended. The agent token is never recorded.
    FinishAgentDeploy {
        /// The agent's hostname.
        hostname: String,
        /// The agent's domain, if it has one.
        domain: Option<String>,
        /// How it ended.
        outcome: AgentDeployOutcome,
        /// Why it failed; absent unless it did.
        error: Option<String>,
    },
    /// An upgrade of several agents to the version the server carries was
    /// started. No SSH password is recorded.
    StartAgentUpgradeRollout {
        /// The version the hosts are upgraded to.
        target_version: String,
        /// How many hosts it upgrades at once.
        concurrency: u8,
        /// The hosts it upgrades, in order.
        hosts: Vec<UpgradeRolloutHost>,
    },
    /// An agent's update of itself, which an upgrade rollout asked for, ended.
    FinishAgentSelfUpdate {
        /// The agent's hostname.
        hostname: String,
        /// The agent's domain, if it has one.
        domain: Option<String>,
        /// The version it ran before.
        from_version: Option<String>,
        /// The version it was asked to update to.
        to_version: String,
        /// How it ended.
        outcome: AgentSelfUpdateOutcome,
        /// Why it failed; absent unless it did.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        error: Option<String>,
    },
    /// A notification channel was created.
    CreateNotificationChannel {
        /// The channel's name.
        name: String,
        /// How it delivers.
        channel_type: ChannelType,
    },
    /// A notification channel's name, configuration, scope or state was changed.
    /// Its configuration is never recorded, since it can hold credentials.
    UpdateNotificationChannel {
        /// The channel's name now.
        name: String,
        /// How it delivers.
        channel_type: ChannelType,
    },
    /// A notification channel was deleted, along with its rules.
    DeleteNotificationChannel {
        /// The deleted channel's name.
        name: String,
        /// How it delivered.
        channel_type: ChannelType,
    },
    /// A notification rule was created, routing an event to a channel.
    CreateNotificationRule {
        /// The channel the event is routed to.
        #[ts(type = "number")]
        channel_id: i64,
        /// The event routed.
        event_type: EventType,
        /// The repository the rule is limited to, if any.
        #[ts(type = "number | null")]
        repo_id: Option<i64>,
        /// The agent the rule is limited to, if any.
        #[ts(type = "number | null")]
        agent_id: Option<i64>,
    },
    /// A notification rule was deleted.
    DeleteNotificationRule {
        /// The channel the event was routed to.
        #[ts(type = "number")]
        channel_id: i64,
        /// The event it routed.
        event_type: EventType,
        /// The repository the rule was limited to, if any.
        #[ts(type = "number | null")]
        repo_id: Option<i64>,
        /// The agent the rule was limited to, if any.
        #[ts(type = "number | null")]
        agent_id: Option<i64>,
    },
    /// The server's web push (VAPID) key pair was replaced. Neither key is recorded.
    SetVapidKeys {},
    /// The global exclude patterns, which apply to every schedule on every
    /// host, were replaced.
    SetGlobalExcludes {
        /// The pattern text before the change.
        before: String,
        /// The pattern text after the change.
        after: String,
    },
    /// The server's backup of itself was configured.
    SetServerBackup {
        /// Whether it runs on its schedule.
        enabled: bool,
        /// When it runs.
        cron_expression: String,
        /// The repositories it goes into.
        repos: Vec<String>,
    },
    /// The server's backup of itself was started by hand.
    RunServerBackup {},
    /// A running backup of the server was stopped.
    CancelServerBackup {},
    /// A recovery kit was exported. It holds the server's secret key and the
    /// passphrases of the server backup's repositories, encrypted under a
    /// passphrase that is not recorded.
    ExportRecoveryKit {
        /// The repositories whose passphrases it holds.
        repos: Vec<String>,
    },
    /// The `BorgBase` API token was stored or replaced. The token is not recorded.
    SetBorgbaseToken {},
    /// The `BorgBase` API token was removed.
    DeleteBorgbaseToken {},
    /// A repository was created on `BorgBase`.
    CreateBorgbaseRepo {
        /// The repository's name on `BorgBase`.
        name: String,
    },
    /// A repository's storage quota was created or changed.
    SetRepoQuota {
        /// The limits it was set to.
        limits: QuotaLimits,
    },
    /// The storage quota every repository on a repository host shares was
    /// created or changed.
    SetServerQuota {
        /// The SSH host the quota applies to.
        ssh_host: String,
        /// The limits it was set to.
        limits: QuotaLimits,
    },
    /// The storage quota of a repository host was removed.
    DeleteServerQuota {
        /// The SSH host the quota applied to.
        ssh_host: String,
    },
    /// The key an SSH host presents was scanned, for an admin to confirm.
    ScanSshHostKey {
        /// The host that was scanned.
        ssh_host: String,
        /// Its SSH port.
        ssh_port: u16,
        /// The fingerprint of the key it presented.
        fingerprint: String,
    },
    /// An SSH host key was pinned for a host and port: the server logs in
    /// there only while the host presents it.
    PinSshHostKey {
        /// The host the key was pinned for.
        ssh_host: String,
        /// Its SSH port.
        ssh_port: u16,
        /// The fingerprint of the pinned key.
        fingerprint: String,
        /// The fingerprint of the key it replaced, if one was pinned before.
        previous_fingerprint: Option<String>,
    },
    /// The single sign-on settings were changed. The client secret is not
    /// recorded.
    UpdateSsoSettings {
        /// Whether single sign-on is on now.
        enabled: bool,
        /// The provider's issuer URL.
        issuer: String,
        /// Whether a new client secret was stored.
        client_secret_changed: bool,
        /// Whether users nobody linked get a new account.
        auto_provision: bool,
        /// The one account that can still sign in with a password; absent
        /// while everyone can.
        break_glass_user: Option<String>,
    },
    /// An account was linked to a user at the single sign-on provider.
    LinkSsoIdentity {
        /// The account.
        username: String,
        /// The provider's issuer URL.
        issuer: String,
        /// The user's permanent ID there.
        subject: String,
    },
    /// An account was unlinked from the single sign-on provider.
    UnlinkSsoIdentity {
        /// The account.
        username: String,
        /// The provider's issuer URL.
        issuer: String,
        /// The user's permanent ID there.
        subject: String,
    },
    /// An account was created at a first sign-in through the provider.
    ProvisionSsoUser {
        /// The new account's username.
        username: String,
        /// The provider's issuer URL.
        issuer: String,
        /// The user's permanent ID there.
        subject: String,
    },
    /// The groups a user has at the provider changed their roles or groups
    /// here when they signed in.
    SyncSsoAccess {
        /// The user.
        username: String,
        /// The roles they held.
        roles_before: Vec<String>,
        /// The roles they hold now.
        roles_after: Vec<String>,
        /// The groups they were in.
        groups_before: Vec<String>,
        /// The groups they are in now.
        groups_after: Vec<String>,
        /// Whether they kept a role the provider no longer gives them,
        /// because without it no admin would be left.
        admin_role_kept: bool,
    },
}

impl AuditEvent {
    /// The `action` and `details` column values to store for this event.
    ///
    /// # Errors
    ///
    /// Returns an error if the event cannot be serialized.
    pub fn to_stored(&self) -> Result<(String, serde_json::Value), serde_json::Error> {
        let mut stored = serde_json::to_value(self)?;
        let details = stored
            .get_mut("details")
            .map_or(serde_json::Value::Null, serde_json::Value::take);
        let action = stored
            .get("action")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| {
                <serde_json::Error as serde::ser::Error>::custom("audit event has no action tag")
            })?;
        Ok((action, details))
    }

    /// Parses a stored entry's `action` and `details` columns: the
    /// counterpart of [`Self::to_stored`].
    ///
    /// # Errors
    ///
    /// Returns an error if `action` is unknown or `details` do not fit it.
    pub fn from_stored(
        action: &str,
        details: Option<serde_json::Value>,
    ) -> Result<Self, serde_json::Error> {
        let details = details
            .filter(|details| !details.is_null())
            .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));
        serde_json::from_value(serde_json::json!({ "action": action, "details": details }))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::types::QuotaAction;

    #[test]
    fn stored_columns_round_trip_for_an_event_with_details() {
        let event = AuditEvent::MigrateEncryption {
            from: BorgEncryption::Repokey,
            to: BorgEncryption::RepokeyBlake2,
            migrated_path: "/backups/repo.migrated-2026-01-01".to_owned(),
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(action, "migrate_encryption");
        assert_eq!(details.get("to"), Some(&json!("repokey-blake2")));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );
    }

    #[test]
    fn only_a_forced_archive_deletion_is_stored_as_one() {
        let deletion = |forced| AuditEvent::DeleteArchive {
            archive: "a-1".to_owned(),
            forced,
            unconfirmed: false,
        };
        // An ordinary deletion is stored as before `forced` was, and an entry
        // from then reads back as one.
        for (forced, stored) in [
            (false, json!({ "archive": "a-1" })),
            (true, json!({ "archive": "a-1", "forced": true })),
        ] {
            let (action, details) = deletion(forced).to_stored().unwrap();
            assert_eq!(details, stored);
            assert_eq!(
                AuditEvent::from_stored(&action, Some(details)).unwrap(),
                deletion(forced)
            );
        }
    }

    #[test]
    fn an_unconfirmed_archive_deletion_is_stored_as_one() {
        let deletion = AuditEvent::DeleteArchive {
            archive: "a-1".to_owned(),
            forced: false,
            unconfirmed: true,
        };
        let (action, details) = deletion.to_stored().unwrap();
        assert_eq!(details, json!({ "archive": "a-1", "unconfirmed": true }));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            deletion
        );
    }

    #[test]
    fn stored_columns_round_trip_for_an_event_without_details() {
        let (action, details) = AuditEvent::KeyExport {}.to_stored().unwrap();
        assert_eq!(action, "key_export");
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            AuditEvent::KeyExport {}
        );
        assert_eq!(
            AuditEvent::from_stored(&action, None).unwrap(),
            AuditEvent::KeyExport {}
        );
    }

    #[test]
    fn a_key_entry_recorded_with_the_old_redundant_details_still_reads() {
        let event = AuditEvent::from_stored(
            "key_import",
            Some(json!({ "action": "key_import", "repo_id": 3 })),
        )
        .unwrap();
        assert_eq!(event, AuditEvent::KeyImport {});
    }

    #[test]
    fn a_restore_records_its_path_count_and_reads_back_without_one() {
        let event = AuditEvent::RestoreFiles {
            archive: "nightly".to_owned(),
            paths: vec!["etc/hosts".to_owned(), "var/www".to_owned()],
            path_count: Some(2),
            target_path: "/srv/restore".to_owned(),
            hostname: "web-01".to_owned(),
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(details.get("path_count"), Some(&json!(2)));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );

        let recorded_before = AuditEvent::from_stored(
            "restore_files",
            Some(json!({
                "archive": "nightly",
                "paths": ["etc/hosts"],
                "target_path": "/",
                "hostname": "web-01",
            })),
        )
        .unwrap();
        assert!(matches!(
            recorded_before,
            AuditEvent::RestoreFiles {
                path_count: None,
                ..
            }
        ));
    }

    #[test]
    fn a_download_records_its_path_count_and_reads_back_without_one() {
        let event = AuditEvent::DownloadFiles {
            archive: "nightly".to_owned(),
            paths: vec!["etc/hosts".to_owned()],
            path_count: Some(1),
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(details.get("path_count"), Some(&json!(1)));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );

        let recorded_before = AuditEvent::from_stored(
            "download_files",
            Some(json!({ "archive": "nightly", "paths": ["etc/hosts"] })),
        )
        .unwrap();
        assert!(matches!(
            recorded_before,
            AuditEvent::DownloadFiles {
                path_count: None,
                ..
            }
        ));
    }

    #[test]
    fn mounting_and_unmounting_round_trip() {
        let events = [
            AuditEvent::MountArchive {
                archive: Some("nightly".to_owned()),
                mount_point: None,
                hostname: "web-01".to_owned(),
            },
            AuditEvent::UnmountArchive {
                archive: None,
                hostname: "web-01".to_owned(),
                reason: crate::mounts::UnmountReason::Idle,
            },
        ];
        for (event, name) in events.into_iter().zip(["mount_archive", "unmount_archive"]) {
            let (action, details) = event.to_stored().unwrap();
            assert_eq!(action, name);
            assert_eq!(
                AuditEvent::from_stored(&action, Some(details)).unwrap(),
                event
            );
        }
    }

    #[test]
    fn a_login_records_how_the_user_proved_who_they_are() {
        let (action, details) = AuditEvent::Login {
            method: LoginMethod::RecoveryCode,
        }
        .to_stored()
        .unwrap();
        assert_eq!(action, "login");
        assert_eq!(details, json!({ "method": "recovery_code" }));
    }

    #[test]
    fn single_sign_on_events_round_trip() {
        let (_, details) = AuditEvent::Login {
            method: LoginMethod::Sso,
        }
        .to_stored()
        .unwrap();
        assert_eq!(details, json!({ "method": "sso" }));

        let identity = |event: fn(String, String, String) -> AuditEvent| {
            event(
                "erin".to_owned(),
                "https://idp.example".to_owned(),
                "user-1".to_owned(),
            )
        };
        let events = [
            identity(|username, issuer, subject| AuditEvent::LinkSsoIdentity {
                username,
                issuer,
                subject,
            }),
            identity(|username, issuer, subject| AuditEvent::UnlinkSsoIdentity {
                username,
                issuer,
                subject,
            }),
            identity(|username, issuer, subject| AuditEvent::ProvisionSsoUser {
                username,
                issuer,
                subject,
            }),
        ];
        let names = [
            "link_sso_identity",
            "unlink_sso_identity",
            "provision_sso_user",
        ];
        for (event, name) in events.into_iter().zip(names) {
            let (action, details) = event.to_stored().unwrap();
            assert_eq!(action, name);
            assert_eq!(
                AuditEvent::from_stored(&action, Some(details)).unwrap(),
                event
            );
        }
    }

    #[test]
    fn a_role_change_round_trips_its_before_and_after() {
        let event = AuditEvent::UpdateRole {
            name: "ops".to_owned(),
            previous_name: "operators".to_owned(),
            before: vec![RolePermission::CreateRepo],
            after: vec![RolePermission::CreateRepo, RolePermission::DeleteRepo],
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(action, "update_role");
        assert_eq!(
            details.get("after"),
            Some(&json!(["create_repo", "delete_repo"]))
        );
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );
    }

    #[test]
    fn a_notification_rule_round_trips_with_its_optional_scope() {
        let event = AuditEvent::CreateNotificationRule {
            channel_id: 4,
            event_type: EventType::BackupFailed,
            repo_id: None,
            agent_id: Some(9),
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(action, "create_notification_rule");
        assert_eq!(details.get("event_type"), Some(&json!("backup_failed")));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );
    }

    #[test]
    fn a_global_excludes_change_round_trips_its_before_and_after() {
        let event = AuditEvent::SetGlobalExcludes {
            before: "*.tmp".to_owned(),
            after: "*.tmp\n/home".to_owned(),
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(action, "set_global_excludes");
        assert_eq!(details.get("after"), Some(&json!("*.tmp\n/home")));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );
    }

    #[test]
    fn a_console_command_records_its_subcommand_and_arguments() {
        let event = AuditEvent::ExecBorg {
            subcommand: BorgConsoleSubcommand::List,
            args: vec!["--short".to_owned(), "::nightly".to_owned()],
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(action, "exec_borg");
        assert_eq!(
            details,
            json!({ "subcommand": "list", "args": ["--short", "::nightly"] })
        );
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );
    }

    #[test]
    fn an_agent_deploy_records_where_it_went_and_how_it_ended() {
        let started = AuditEvent::StartAgentDeploy {
            hostname: "web-01".to_owned(),
            domain: None,
            ssh_host: "10.0.0.5".to_owned(),
            ssh_user: "root".to_owned(),
            ssh_port: 22,
            server_url: "wss://backup.example".to_owned(),
            force: true,
        };
        let (action, details) = started.to_stored().unwrap();
        assert_eq!(action, "start_agent_deploy");
        assert_eq!(details.get("ssh_host"), Some(&json!("10.0.0.5")));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            started
        );

        let finished = AuditEvent::FinishAgentDeploy {
            hostname: "web-01".to_owned(),
            domain: Some("lab".to_owned()),
            outcome: AgentDeployOutcome::Failed,
            error: Some("connection refused".to_owned()),
        };
        let (action, details) = finished.to_stored().unwrap();
        assert_eq!(action, "finish_agent_deploy");
        assert_eq!(details.get("outcome"), Some(&json!("failed")));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            finished
        );
    }

    #[test]
    fn an_upgrade_rollout_and_a_self_update_round_trip() {
        let started = AuditEvent::StartAgentUpgradeRollout {
            target_version: "1.4.0".to_owned(),
            concurrency: 2,
            hosts: vec![UpgradeRolloutHost {
                agent_id: 7,
                hostname: "web-01".to_owned(),
                method: crate::responses::UpgradeMethod::SelfUpdate,
            }],
        };
        let (action, details) = started.to_stored().unwrap();
        assert_eq!(action, "start_agent_upgrade_rollout");
        assert_eq!(
            details.get("hosts"),
            Some(&json!([{"agent_id": 7, "hostname": "web-01", "method": "self_update"}]))
        );
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            started
        );

        let finished = AuditEvent::FinishAgentSelfUpdate {
            hostname: "web-01".to_owned(),
            domain: None,
            from_version: Some("1.3.0".to_owned()),
            to_version: "1.4.0".to_owned(),
            outcome: AgentSelfUpdateOutcome::Succeeded,
            error: None,
        };
        let (action, details) = finished.to_stored().unwrap();
        assert_eq!(action, "finish_agent_self_update");
        assert_eq!(details.get("outcome"), Some(&json!("succeeded")));
        assert_eq!(details.get("error"), None);
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            finished
        );
    }

    #[test]
    fn a_quota_change_round_trips_its_limits() {
        let limits = QuotaLimits {
            warn_bytes: Some(1_000),
            critical_bytes: None,
            warn_action: QuotaAction::NotifyOnly,
            critical_action: QuotaAction::DisableSchedule,
            enabled: true,
        };
        let event = AuditEvent::SetServerQuota {
            ssh_host: "nas.local".to_owned(),
            limits,
        };
        let (action, details) = event.to_stored().unwrap();
        assert_eq!(action, "set_server_quota");
        assert_eq!(
            details,
            json!({
                "ssh_host": "nas.local",
                "limits": {
                    "warn_bytes": 1_000,
                    "critical_bytes": null,
                    "warn_action": "notify_only",
                    "critical_action": "disable_schedule",
                    "enabled": true,
                },
            })
        );
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            event
        );

        let (action, details) = AuditEvent::SetRepoQuota { limits }.to_stored().unwrap();
        assert_eq!(action, "set_repo_quota");
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            AuditEvent::SetRepoQuota { limits }
        );
    }

    #[test]
    fn scanning_and_pinning_a_host_key_round_trip() {
        let scanned = AuditEvent::ScanSshHostKey {
            ssh_host: "nas.local".to_owned(),
            ssh_port: 2222,
            fingerprint: "SHA256:abc".to_owned(),
        };
        let (action, details) = scanned.to_stored().unwrap();
        assert_eq!(action, "scan_ssh_host_key");
        assert_eq!(details.get("ssh_port"), Some(&json!(2222)));
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            scanned
        );

        let pinned = AuditEvent::PinSshHostKey {
            ssh_host: "nas.local".to_owned(),
            ssh_port: 22,
            fingerprint: "SHA256:new".to_owned(),
            previous_fingerprint: Some("SHA256:old".to_owned()),
        };
        let (action, details) = pinned.to_stored().unwrap();
        assert_eq!(action, "pin_ssh_host_key");
        assert_eq!(
            details.get("previous_fingerprint"),
            Some(&json!("SHA256:old"))
        );
        assert_eq!(
            AuditEvent::from_stored(&action, Some(details)).unwrap(),
            pinned
        );
    }

    #[test]
    fn an_unknown_action_is_rejected() {
        assert!(AuditEvent::from_stored("repo.create", Some(json!({}))).is_err());
    }
}
