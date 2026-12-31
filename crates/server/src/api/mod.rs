// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

/// Upgrading many agents at once.
pub mod agent_upgrades;
/// Agent management endpoints.
pub mod agents;
/// Append-only repositories: key setup, maintenance and queued deletions.
pub mod append_only;
/// Database dumps inside an archive: listing and restoring them.
pub mod archive_databases;
/// Where an archive's deduplicated size sits.
pub mod archive_growth;
/// Whole-subtree reads of an archive's content index.
pub mod archive_tree;
/// Archive browsing, listing, and content endpoints.
pub mod archives;
/// Audit log endpoints.
pub mod audit;
/// Writing audit log entries for security-relevant changes.
pub mod audit_trail;
/// Authentication and session endpoints.
pub mod auth;
/// The bounds of a machine's "when the host is offline" settings.
pub mod availability;
/// The `--pattern` arguments that make `borg list` list only what a request asked for.
pub mod borg_patterns;
/// The `BorgBase` account: its API token, repositories and quota.
pub mod borgbase;
/// Configuration import/export endpoints.
pub mod config_io;
/// Database dump settings and the database workloads an agent found.
pub mod databases;
/// Dependency hosts: machines a backup needs besides its agent and repository.
pub mod dependency_hosts;
/// Agent deployment endpoints.
pub mod deploy;
/// Archive diff endpoints.
pub mod diff;
/// Backup dry-run endpoints.
pub mod dryrun;
/// Enrollment token endpoints.
pub mod enrollment;
/// Global exclude pattern endpoints.
pub mod excludes;
/// Archive export endpoints.
pub mod export;
/// Comparing one file between two archives.
pub mod file_diff;
pub mod file_history;
/// A group's per-repository permissions.
pub mod group_grants;
/// Health check and deployment mode endpoints.
pub mod health;
/// Shared helper functions for API handlers.
pub mod helpers;
/// The install scripts and agent download a new host fetches.
pub mod install;
/// The job queue: what runs, what waits, and cancelling a job.
pub mod jobs;
/// Repository key management endpoints.
pub mod keys;
/// Locations: the places machines stand in.
pub mod locations;
/// Server log endpoints.
pub mod logs;
/// Machines: wake, shutdown and availability for every role a box plays.
pub mod machines;
/// The Prometheus `/metrics` endpoint and its settings.
pub mod metrics;
/// Archives mounted on agents.
pub mod mounts;
/// Notification endpoints.
pub mod notifications;
/// Offsite copies of a repository to S3-compatible storage.
pub mod offsite;
/// Repository permission endpoints.
pub mod permissions;
/// Who a request acts as, and the permissions a restricted token narrows
/// that to.
pub mod principal;
/// Restore tests of schedule targets.
pub mod protection;
/// Repository quota endpoints.
pub mod quota;
/// Role-based access control (groups, roles) endpoints.
pub mod rbac;
/// Which repositories and agents a user may read.
pub mod read_scope;
/// Copies of a repository's archives in another repository.
pub mod repo_copies;
/// Repository hosts: the machines borg writes to, with their address, SSH
/// host key and power settings.
pub mod repo_hosts;
/// Backup report endpoints.
pub mod reports;
/// Repository management endpoints.
pub mod repos;
/// Archive restore endpoints.
pub mod restore;
pub mod restore_tests;
/// Backup schedule endpoints.
pub mod schedules;
/// Archive search endpoints.
pub mod search;
/// The server's backup of itself and its recovery kit.
pub mod server_backup;
/// Server-level quota endpoints.
pub mod server_quotas;
/// SSH connection endpoints.
pub mod ssh;
/// Scanning and pinning SSH host keys.
pub mod ssh_host_keys;
/// Single sign-on through an `OpenID` Connect provider.
pub mod sso;
/// Statistics and dashboard endpoints.
pub mod stats;
/// System management endpoints.
pub mod system;
/// Tag management endpoints.
pub mod tags;
/// API token endpoints.
pub mod tokens;
/// TOTP/2FA authentication endpoints (setup, verify, disable, recovery).
pub mod totp;
/// SSH tunnel endpoints.
pub mod tunnels;
/// User management endpoints.
pub mod users;
/// Virtual-machine staging settings and domains for a host.
pub mod vms;
