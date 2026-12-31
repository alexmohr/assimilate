// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/// Append-only repositories: logins, maintenance schedules and runs, vanished
/// archives and queued deletions.
pub mod append_only;
/// Audit log database queries.
pub mod audit;
/// The BorgBase account's encrypted API token.
pub mod borgbase_account;
/// Missed-run catch-up queries.
pub mod catch_up;
/// Dashboard summary queries.
pub mod dashboard;
/// A host's database dump settings and its database sources.
pub mod databases;
/// Runs skipped because a dependency host was away, waiting to be caught up.
pub mod dependency_catch_ups;
/// Dependency hosts: machines a backup needs besides its agent and repository.
pub mod dependency_hosts;
/// A run's report rows as its dispatch and a cancel of it see them.
pub mod dispatch;
/// Enrollment tokens: single-use tokens a new host trades for an agent token.
pub mod enrollment_tokens;
/// Imported archives and the schedules they name.
pub mod imported_reports;
/// Archives of runs that lost a backup source, and their one catch-up.
pub mod incomplete_archives;
/// What the job queue records in the reports of the runs it holds.
pub mod job_queue;
/// Locations: the places machines stand in.
pub mod locations;
/// Machines: the wake, shutdown and availability settings agents,
/// repository hosts and dependency hosts share.
pub mod machines;
/// What the Prometheus `/metrics` endpoint reads.
pub mod metrics;
/// Offsite copies: settings and how the last one went.
pub mod offsite;
/// Single sign-on: the provider, linked identities and sign-ins under way.
pub mod oidc;
/// Checks and verifies the server waits to hear back about.
pub mod open_checks;
/// Hostname pattern-matching queries.
pub mod patterns;
/// Persisted holds on power-managed hosts, so a restart mid-run does not
/// forget a machine it woke.
pub mod power_holds;
/// Restore tests and which archives are due for one.
pub mod protection;
/// The browsers each user receives web push notifications on.
pub mod push_subscriptions;
/// Quota database queries.
pub mod quota;
pub mod repo_checks;
/// Copies of a repository's archives in another repository.
pub mod repo_copies;
/// Repository hosts: the machines borg writes to, and their address, key,
/// power and availability settings.
pub mod repo_hosts;
/// Jobs that need a repository and that agents have outstanding.
pub mod repo_jobs;
/// Restores of archive files onto an agent.
pub mod restore_runs;
pub mod restore_tests;
/// Backup run power-management event log queries.
pub mod run_events;
/// When the pause over every schedule ends.
pub mod schedule_pause;
/// The server's backup of itself.
pub mod server_backup;
/// Server-level quota database queries.
pub mod server_quota;
/// The server's SSH certificate authority.
pub mod ssh_ca;
/// The SSH host key pinned for each host and port.
pub mod ssh_host_keys;
/// Scheduled summary reports: when each channel sends one, and what is in it.
pub mod summary_reports;
/// Tag database queries.
pub mod tags;
/// Reported deletes on append-only repositories, and undoing them.
pub mod undo_deletes;
/// Archives of append-only repositories no backup run accounts for.
pub mod unreported_archives;
/// Queries for a host's virtual-machine staging settings and its domains.
pub mod vms;

mod access;
mod admin_guard;
mod agents;
mod api_tokens;
mod events;
mod group_grants;
mod reports;
mod repos;
mod schedule_sources;
mod schedules;
mod settings;
mod stale_runs;
mod stats;
mod tag_catalog;
mod tunnels;
mod users;

pub use access::*;
pub use agents::*;
pub use api_tokens::*;
pub use events::*;
pub use group_grants::*;
pub use reports::*;
pub use repos::*;
pub use schedule_sources::*;
pub use schedules::*;
pub use settings::*;
use shared::hooks::HookCommand;
pub use stale_runs::*;
pub use stats::*;
pub use tag_catalog::*;
pub use tunnels::*;
pub use users::*;

/// Stored shape of a pre/post-backup hook command list.
///
/// Named rather than spelled out at every use site because a `query_as!`
/// column type override travels to the database as the column's alias, and
/// Postgres truncates identifiers at 63 bytes - the fully qualified
/// `sqlx::types::Json<Vec<HookCommand>>` pushes the longest of these aliases
/// past that limit and the macro then fails to parse the truncated name.
pub type HookCommands = sqlx::types::Json<Vec<HookCommand>>;
