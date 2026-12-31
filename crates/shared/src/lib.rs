// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Domain types, WebSocket protocol schema, and crypto utilities shared
//! between the `server` and `agent` crates.

/// The encrypted agent channel: a Noise handshake against the server's
/// static key, then authenticated, encrypted frames in both directions.
pub mod agent_channel;
/// Append-only repositories: the key setup, the maintenance schedule and the
/// deletions waiting for it.
pub mod append_only;
/// Where an archive's deduplicated size sits: the data per folder and file
/// that no other archive in its repository holds.
pub mod archive_growth;
/// Archive naming and the patterns that match it.
pub mod archive_names;
/// The actions recorded in the audit log, each with its own details.
pub mod audit;
/// The paths a schedule backs up, and which of them no host can.
pub mod backup_source;
/// Shared borg process handling: the `Borg` wrappers' common spawn/wait/log
/// pattern and graceful SIGTERM/SIGKILL child termination, environment and
/// pattern-file building (`borg::env`), and typed `--log-json` parsing
/// (`borg::log_json`).
pub mod borg;
/// BorgBase account management types shared by the server API and the frontend.
pub mod borgbase;
/// Stopping a console child the way Ctrl+C would, including on Windows,
/// where that needs the child on a console of its own.
pub mod console;
/// The session cookie's name and parsing of `Cookie`/`Set-Cookie` headers,
/// shared by the server and the desktop app's provisioning client.
pub mod cookies;
/// Encryption and decryption helpers used to protect secrets (e.g. borg
/// repository passphrases) at rest.
pub mod crypto;
/// Database dumps: the engines and Kubernetes workloads an agent dumps into a
/// backup, its per-host settings, and the manifest written into each archive.
pub mod database;
/// Postgres `TEXT` column support for domain enums, so the server's rows hold
/// the enums themselves and an unknown stored value is a read error.
#[cfg(feature = "sqlx")]
pub mod db_text;
/// Wire types for dependency hosts: machines a backup needs besides its agent
/// and repository.
pub mod dependency_hosts;
/// Single-use tokens that let a new host enroll itself as an agent.
pub mod enrollment;
/// Human-readable formatting shared by the agent's VM staging output and the
/// server's notification content.
pub mod format;
/// Pre- and post-backup hook commands and their per-command timeouts.
pub mod hooks;
pub mod host_policy;
/// Windows job objects: a child and everything it starts, killed as one.
#[cfg(windows)]
pub mod job;
/// The server's job queue as the API reports it.
pub mod job_queue;
/// Reading a file as it is on a host now, to compare it with its backups.
pub mod live_file;
/// Locations: the places machines stand in.
pub mod locations;
/// Machines: what is woken, shut down, and expected to be online or not.
pub mod machines;
/// Notification channel, rule and delivery wire types.
pub mod mounts;
pub mod notifications;
/// Offsite copies of a repository to S3-compatible storage.
pub mod offsite;
/// How well a host is protected: its score and what it misses.
pub mod protection;
/// Message types exchanged over the agent/server WebSocket connection.
pub mod protocol;
/// Provider presets for repository hosts: Hetzner, rsync.net, BorgBase.
pub mod provider;
/// The retention arguments of `borg prune`.
pub mod prune;
/// `Debug` output without the secrets a type carries.
pub mod redact;
/// The checked SSH user, host and path that locate a borg repository.
pub mod repo_address;
/// Copies of a repository's archives in another repository.
pub mod repo_copy;
/// API response DTOs returned by the server's REST endpoints.
pub mod responses;
/// Where on a host a restore writes its files.
pub mod restore;
/// Extracting a sample of an archive to prove that it restores.
pub mod restore_test;
/// Types describing backup schedules and their configuration.
pub mod schedule;
pub mod schedule_template;
/// The server's backup of itself: its API types and archive names.
pub mod server_backup;
/// The signals that ask the server or the agent to stop.
pub mod shutdown;
/// Filesystem snapshots a backup reads from instead of the live files.
pub mod snapshot;
/// Types and helpers for SSH agent forwarding between server and agent.
pub mod ssh;
/// The SSH host keys the server pins per host and port before it logs in.
pub mod ssh_host_keys;
/// Single sign-on types shared by the server API and the frontend.
pub mod sso;
/// A notification channel's scheduled summary report.
pub mod summary_report;
/// Tracks fire-and-forget background tasks so shutdown can join them.
pub mod task_registry;
/// The instant type shared by every crate, built on jiff, with its Postgres, TypeScript
/// and OpenAPI integrations.
pub mod time;
/// Core domain types (identifiers, hosts, repositories, backup reports, etc.)
/// used throughout the workspace.
pub mod types;
/// Types describing the libvirt/QEMU domains an agent stages before a backup.
pub mod vm;
/// Files and named pipes with a DACL that keeps other local users out.
#[cfg(windows)]
pub mod windows_acl;
