// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Test-only helpers shared across this crate's unit test modules.

use std::{
    str::FromStr,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use base64::Engine as _;
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader},
    net::TcpListener,
};

/// Generates a fresh ed25519 key pair for use in SSH-related tests.
/// `russh::keys::PrivateKey` (used in `tunnel.rs`'s tests) pins its own
/// `ssh-key`/`rand_core` versions internally, distinct from this crate's
/// direct `ssh-key` dependency used here and in `ssh.rs`'s tests - callers
/// that need a `russh` key round-trip this through an OpenSSH PEM instead of
/// converting it directly.
pub(crate) fn generate_ed25519_key() -> ssh_key::PrivateKey {
    ssh_key::PrivateKey::random(
        &mut rand::rand_core::UnwrapErr(rand::rngs::SysRng),
        ssh_key::Algorithm::Ed25519,
    )
    .expect("generate test key")
}

/// Every audit log entry in `pool`, newest first.
pub(crate) async fn audit_entries(
    pool: &sqlx::PgPool,
) -> Vec<shared::responses::AuditEntryResponse> {
    crate::db::audit::list_audit_entries(
        pool,
        &crate::db::audit::AuditEntryFilters {
            page: 1,
            per_page: 200,
            filter_user_id: None,
            filter_action: None,
            filter_target_type: None,
            filter_from: None,
            filter_to: None,
        },
    )
    .await
    .expect("list audit entries")
    .0
}

/// The events of every audit log entry in `pool`, newest first.
pub(crate) async fn audit_events(pool: &sqlx::PgPool) -> Vec<shared::audit::AuditEvent> {
    audit_entries(pool)
        .await
        .into_iter()
        .map(|entry| entry.event)
        .collect()
}

/// The client address handlers are called from in tests that check it is
/// recorded in the audit log.
pub(crate) const TEST_CLIENT_IP: crate::api::audit_trail::ClientIp =
    crate::api::audit_trail::ClientIp(Some(std::net::IpAddr::V4(std::net::Ipv4Addr::new(
        203, 0, 113, 7,
    ))));

/// The newest audit entry in `pool`, after checking it records `action`, on
/// `target`, from [`TEST_CLIENT_IP`].
pub(crate) async fn assert_audited(
    pool: &sqlx::PgPool,
    action: &str,
    target: Option<crate::api::audit_trail::AuditTarget>,
) -> shared::responses::AuditEntryResponse {
    let entry = audit_entries(pool)
        .await
        .into_iter()
        .next()
        .expect("an audit entry, found none");
    let (stored_action, _) = entry.event.to_stored().expect("store audit event");
    assert_eq!(stored_action, action, "{entry:?}");
    assert_eq!(
        entry.target_type.as_deref(),
        target.map(crate::api::audit_trail::AuditTarget::kind),
        "{entry:?}"
    );
    assert_eq!(
        entry.target_id,
        target.map(crate::api::audit_trail::AuditTarget::id),
        "{entry:?}"
    );
    assert_eq!(
        entry.ip_address.as_deref(),
        Some("203.0.113.7"),
        "{entry:?}"
    );
    entry
}

/// An [`AuthUser`](crate::api::auth::AuthUser) for a freshly inserted user named `username`.
pub(crate) async fn insert_auth_user(
    pool: &sqlx::PgPool,
    username: &str,
) -> crate::api::auth::AuthUser {
    let user = crate::db::insert_user(pool, username, "hash")
        .await
        .expect("insert test user");
    crate::api::auth::AuthUser {
        user_id: user.id,
        username: username.to_owned(),
        session_id: None,
        token: None,
    }
}

/// Gives `user_id` the built-in admin role.
pub(crate) async fn make_admin(pool: &sqlx::PgPool, user_id: i64) {
    let admin = crate::db::list_roles(pool)
        .await
        .expect("list roles")
        .into_iter()
        .find(|role| role.can_delete_repo)
        .expect("the admin role is seeded");
    crate::db::set_user_roles(pool, user_id, &[admin.id])
        .await
        .expect("make admin");
}

/// Inserts a repository named `name` at `backup@storage.local:22/backups/<name>`
/// whose passphrase, `secret`, is encrypted with `state`'s key, and returns its id.
pub(crate) async fn insert_test_repo(state: &crate::AppState, name: &str) -> i64 {
    let passphrase = shared::crypto::encrypt_passphrase("secret", &state.encryption_key)
        .expect("encrypt test passphrase");
    crate::db::insert_repo(
        &state.pool,
        &crate::db::InsertRepoParams {
            name,
            repo_path: &format!("/backups/{name}"),
            ssh_user: "backup",
            ssh_host: "storage.local",
            ssh_port: 22,
            passphrase_encrypted: &passphrase,
            compression: "lz4",
            encryption: "repokey",
            owner_id: None,
            sync_schedule: None,
        },
    )
    .await
    .expect("insert test repo")
    .id
}

/// Turns repository `repo_id` into a borg 2 one.
pub(crate) async fn make_borg_2(pool: &sqlx::PgPool, repo_id: i64) {
    sqlx::query!(
        "UPDATE repos SET encryption = 'aes256-ocb', borg_version = '2' WHERE id = $1",
        repo_id,
    )
    .execute(pool)
    .await
    .expect("make it a borg 2 repository");
}

/// A fresh user named `username` who may extract from a fresh repository of
/// the same name, as made by [`insert_test_repo`], and that repository's id.
pub(crate) async fn insert_extractor(
    state: &crate::AppState,
    username: &str,
) -> (crate::api::auth::AuthUser, i64) {
    let user = insert_auth_user(&state.pool, username).await;
    let repo_id = insert_test_repo(state, username).await;
    crate::db::upsert_repo_permission(
        &state.pool,
        &crate::db::UpsertRepoPermissionParams {
            user_id: user.user_id,
            repo_id,
            can_view: true,
            can_backup: false,
            can_modify_schedules: false,
            can_extract: true,
            can_delete: false,
        },
    )
    .await
    .expect("grant extract");
    (user, repo_id)
}

/// Gives `user_id` a `can_view`-only grant on `repo_id`.
pub(crate) async fn grant_repo_view(pool: &sqlx::PgPool, user_id: i64, repo_id: i64) {
    crate::db::upsert_repo_permission(
        pool,
        &crate::db::UpsertRepoPermissionParams {
            user_id,
            repo_id,
            can_view: true,
            can_backup: false,
            can_modify_schedules: false,
            can_extract: false,
            can_delete: false,
        },
    )
    .await
    .expect("grant can_view");
}

/// Lets `user_id` see `agent_id` the way a user who is not an admin does: a
/// `can_view` grant on `repo_id` and a schedule there that backs the agent up.
pub(crate) async fn let_user_see_agent(
    pool: &sqlx::PgPool,
    user_id: i64,
    agent_id: i64,
    repo_id: i64,
) {
    grant_repo_view(pool, user_id, repo_id).await;
    let schedule_id = sqlx::query_scalar!(
        "INSERT INTO schedules (repo_id, cron_expression) VALUES ($1, '0 3 * * *') RETURNING id",
        repo_id,
    )
    .fetch_one(pool)
    .await
    .expect("insert schedule");
    crate::db::replace_schedule_repos(pool, schedule_id, &[(repo_id, true)])
        .await
        .expect("insert schedule repository");
    crate::db::insert_schedule_targets(pool, schedule_id, &[(agent_id, 0)])
        .await
        .expect("insert schedule target");
}

/// Has `agent_id` running a backup of `repo_id` that it started at
/// `started_at` without a run id, as its `BackupStarted` records one, so the
/// server accepts the completion for it. A run already settled at that time
/// is running again, so one test can report on it more than once.
pub(crate) async fn expect_backup_completion(
    pool: &sqlx::PgPool,
    agent_id: i64,
    repo_id: i64,
    started_at: shared::time::Timestamp,
) {
    sqlx::query!(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status) VALUES \
         ($1, $2, $3, $3, 'started') ON CONFLICT (repo_id, agent_id, started_at) WHERE \
         archive_name IS NULL DO UPDATE SET status = 'started'",
        agent_id,
        repo_id,
        started_at,
    )
    .execute(pool)
    .await
    .expect("record the backup the completion settles");
}

/// A schedule named `name` writing into `repo_id`, run by `agent_id` alone.
pub(crate) async fn insert_agent_schedule(
    pool: &sqlx::PgPool,
    repo_id: i64,
    agent_id: i64,
    name: &str,
) -> i64 {
    let schedule = crate::db::insert_schedule(
        pool,
        repo_id,
        &crate::db::ScheduleParams::for_test(name, "0 3 * * *"),
        None,
    )
    .await
    .expect("insert schedule");
    crate::db::insert_schedule_targets(pool, schedule.id, &[(agent_id, 0)])
        .await
        .expect("insert schedule target");
    schedule.id
}

/// What `agent_id` has outstanding that the SSH relay signs logins for.
pub(crate) async fn jobs_on_record(
    pool: &sqlx::PgPool,
    agent_id: i64,
) -> Vec<crate::repo_jobs::RepoJobKind> {
    crate::db::repo_jobs::list(pool, agent_id)
        .await
        .expect("list the agent's jobs")
        .into_iter()
        .map(|job| job.kind)
        .collect()
}

/// Lets only one job run at a time.
pub(crate) async fn allow_one_job(pool: &sqlx::PgPool) {
    crate::settings::MaxJobs::try_from(1)
        .expect("one is within the limit's range")
        .store(pool)
        .await
        .expect("store the job limit");
}

/// Lets only one job run at a time and takes that turn, with a job that uses
/// neither an agent nor a repository of the test. The turn is free again once
/// the returned ticket is dropped.
pub(crate) async fn take_the_only_turn(
    pool: &sqlx::PgPool,
    jobs: &crate::job_queue::JobQueue,
) -> crate::job_queue::JobTicket {
    allow_one_job(pool).await;
    let spec = crate::job_queue::JobSpec {
        kind: shared::protocol::RepoOpKind::Maintenance,
        origin: shared::job_queue::JobOrigin::Manual,
        repo: crate::job_queue::JobRepo::load(pool, -1).await,
        agent: None,
        schedule_id: None,
        run_id: None,
        due_at: shared::time::Timestamp::now(),
    };
    jobs.admit(pool, spec).await.expect("nothing else runs")
}

/// Waits until a job in the queue is held up for `reason`.
pub(crate) async fn wait_until_held_up(
    jobs: &crate::job_queue::JobQueue,
    reason: shared::job_queue::JobWaitReason,
) {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while !jobs.waits().0.contains_key(&reason) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("no job came to wait");
}

/// Whether `schedule_id` is enabled.
pub(crate) async fn schedule_enabled(pool: &sqlx::PgPool, schedule_id: i64) -> bool {
    crate::db::get_schedule_by_id(pool, schedule_id)
        .await
        .expect("load schedule")
        .enabled
}

/// A [`NotificationService`](crate::notifications::NotificationService) around `pool` for unit
/// tests that never deliver to an email channel with a stored password.
pub(crate) fn test_notification_service(
    pool: sqlx::PgPool,
) -> crate::notifications::NotificationService {
    crate::notifications::NotificationService::new(
        pool,
        shared::crypto::derive_key(b"notification-service-test-key").expect("derive test key"),
    )
}

/// An [`AppState`](crate::AppState) around `pool` for unit tests, with every
/// field a test never touches populated with an inert default.
///
/// Shared rather than rebuilt per module: the struct has two dozen fields, so
/// each private copy of this was a near-identical block that the duplicate-code
/// check counts as a cluster - and every new field on `AppState` meant editing
/// all of them. `key_material` is per module so two modules' encrypted
/// passphrases can never be read with one another's key by accident.
/// The agent channel key every test state holds, so a test agent can pin it.
pub(crate) fn test_channel_key() -> shared::agent_channel::ChannelPrivateKey {
    shared::agent_channel::ChannelPrivateKey::derive(b"server test channel key")
        .expect("derive test channel key")
}

/// A database dump of the container `name` that has sent nothing for 36
/// minutes.
pub(crate) fn running_dump(name: &str) -> shared::database::DumpProgress {
    shared::database::DumpProgress {
        source: shared::database::DatabaseSourceId {
            runtime: shared::database::DatabaseRuntime::Docker,
            namespace: String::new(),
            name: name.to_owned(),
        },
        database: shared::database::INSTANCE_DATABASE.to_owned(),
        phase: shared::database::DumpPhase::Preparing,
        elapsed_secs: 2160,
        bytes: 0,
    }
}

pub(crate) fn build_test_state(pool: sqlx::PgPool, key_material: &[u8]) -> crate::AppState {
    let ui_broadcast = crate::ws::ui_broadcast::UiBroadcast::new();
    let tunnel_manager = crate::tunnel::TunnelManager::new(
        pool.clone(),
        ui_broadcast.clone(),
        "127.0.0.1:0".parse().expect("valid socket address"),
    );

    let encryption_key = shared::crypto::derive_key(key_material).expect("derive test key");
    crate::AppState {
        pool: pool.clone(),
        encryption_key,
        secret_key: crate::secret_key::SecretKey::new("0123456789abcdef".repeat(4))
            .expect("valid test secret"),
        server_backup: crate::server_backup::RunSlot::default(),
        channel_keys: std::sync::Arc::new(test_channel_key().into()),
        registry: crate::ws::registry::AgentRegistry::new(),
        ui_broadcast,
        tunnel_manager,
        log_buffer: crate::log_buffer::LogBuffer::default(),
        notification_service: crate::notifications::NotificationService::new(pool, encryption_key),
        completion_bus: crate::ws::completion_bus::CompletionBus::new(),
        repo_op_tracker: crate::repo_op_tracker::RepoOpTracker::default(),
        background_task_tracker: crate::background_tasks::BackgroundTaskTracker::default(),
        repo_lock: crate::RepoLock::default(),
        archive_reads: crate::archive_reads::ArchiveReads::default(),
        in_flight_schedules: crate::scheduler::InFlightSchedules::default(),
        import_tasks: crate::ImportTaskRegistry::default(),
        pending_dryruns: crate::new_pending_map(),
        pending_vm_scans: crate::new_pending_map(),
        pending_database_scans: crate::new_pending_map(),
        pending_vm_builds: crate::new_pending_map(),
        pending_vm_stages: crate::new_pending_map(),
        pending_migrations: crate::new_pending_map(),
        pending_deletes: crate::new_pending_map(),
        pending_live_reads: crate::new_pending_map(),
        pending_restore_tests: crate::new_pending_map(),
        session_idle_timeout_minutes: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(480)),
        power_sessions: crate::power::PowerSessionTracker::default(),
        deployment_mode: shared::types::DeploymentMode::default(),
        cookie_security: crate::cookies::CookieSecurity::default(),
        private_endpoints: crate::private_endpoints::PrivateEndpoints::default(),
        metrics: crate::metrics::MetricsState::default(),
        deploy_jobs: crate::deploy_jobs::DeployJobs::default(),
        pending_agent_updates: crate::new_pending_map(),
        upgrade_rollouts: crate::upgrade_rollout::UpgradeRollouts::default(),
        shutdown_token: tokio_util::sync::CancellationToken::new(),
        client_ip_resolver: crate::client_ip::ClientIpResolver::new(),
        ui_origins: crate::ws::ui_origin::UiOriginPolicy::default(),
        task_registry: shared::task_registry::TaskRegistry::default(),
        user_rate_limiter: crate::rate_limit::UserRateLimiter::new(
            60,
            std::time::Duration::from_mins(1),
        ),
        agent_auth_failures: crate::ws::pre_auth::agent_auth_failure_limiter(),
        refusal_reports: crate::ws::ssh_relay::RefusalReports::default(),
    }
}

/// A successful [`BackupReport`](shared::types::BackupReport) with every
/// size and count zero, for tests that only care about who ran it where.
pub(crate) fn backup_report(
    agent_id: i64,
    repo_id: i64,
    schedule_id: Option<i64>,
) -> shared::types::BackupReport {
    shared::types::BackupReport {
        id: shared::types::ReportId(1),
        agent_id: shared::types::AgentId(agent_id),
        repo_id: shared::types::RepoId(repo_id),
        schedule_id,
        started_at: shared::time::Timestamp::now(),
        finished_at: shared::time::Timestamp::now(),
        status: shared::types::BackupStatus::Success,
        original_size: 0,
        compressed_size: 0,
        deduplicated_size: 0,
        repo_unique_csize: 0,
        files_processed: 0,
        duration_secs: 0,
        error_message: None,
        warnings: Vec::new(),
        borg_version: None,
        archive_name: None,
        borg_command: None,
        run_id: None,
        failed_command_source: None,
    }
}

/// Serves `app` on a fresh loopback port in the background and returns its address.
pub(crate) async fn serve_on_loopback(app: Router) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

/// Blocks every query on the `agents` table, an agent's token check among
/// them, until the returned transaction ends.
pub(crate) async fn lock_agents(pool: &sqlx::PgPool) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query!("LOCK TABLE agents IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await
        .expect("lock agents");
    tx
}

/// Waits until a query in this test's database is blocked behind a lock,
/// such as the one [`lock_agents`] takes.
pub(crate) async fn wait_for_blocked_query(pool: &sqlx::PgPool) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let blocked = sqlx::query_scalar!(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND \
                 datname = current_database()) AS \"blocked!\""
            )
            .fetch_one(pool)
            .await
            .expect("query activity");
            if blocked {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a query blocks");
}

/// Writes `script` to `path` as an executable.
pub(crate) async fn write_script(path: &std::path::Path, script: &str) {
    use std::os::unix::fs::PermissionsExt as _;

    tokio::fs::write(path, script).await.expect("write script");
    let mut permissions = tokio::fs::metadata(path)
        .await
        .expect("stat script")
        .permissions();
    permissions.set_mode(0o755);
    tokio::fs::set_permissions(path, permissions)
        .await
        .expect("make script executable");
}

/// Installs `script` as the borg binary until the returned guard is dropped; keep the
/// returned directory alive as long as the guard. Hold
/// [`acquire_test_binary_gate`](crate::borg::acquire_test_binary_gate) for the whole test.
pub(crate) async fn install_fake_borg(
    script: &str,
) -> (tempfile::TempDir, crate::borg::TestBinaryOverrideGuard) {
    let tempdir = tempfile::tempdir().expect("create temp dir");
    let borg_path = tempdir.path().join("borg");
    write_script(&borg_path, script).await;
    let guard = crate::borg::override_binary_for_tests(borg_path);
    (tempdir, guard)
}

/// Unsets `TZ` when dropped.
pub(crate) struct TimeZoneGuard;

impl Drop for TimeZoneGuard {
    fn drop(&mut self) {
        // SAFETY: the guard's holder also holds the borg binary gate.
        unsafe { std::env::remove_var("TZ") };
    }
}

/// Runs the server in the time zone `zone`. The caller holds
/// [`crate::borg::acquire_test_binary_gate`].
pub(crate) fn set_time_zone(zone: &str) -> TimeZoneGuard {
    // SAFETY: serialized by the borg binary gate.
    unsafe { std::env::set_var("TZ", zone) };
    TimeZoneGuard
}

/// One line from an SMTP client, as far as [`fake_smtp_server`] cares.
enum SmtpCommand {
    Hello,
    AuthPlain(String),
    Mail,
    Recipient,
    Data,
    EndOfData,
    Quit,
    Other,
}

impl FromStr for SmtpCommand {
    type Err = std::convert::Infallible;

    fn from_str(line: &str) -> Result<Self, Self::Err> {
        let mut words = line.split_whitespace();
        let verb = words.next().unwrap_or_default().to_ascii_uppercase();
        Ok(match verb.as_str() {
            "EHLO" | "HELO" => Self::Hello,
            "AUTH" => Self::AuthPlain(words.nth(1).unwrap_or_default().to_owned()),
            "MAIL" => Self::Mail,
            "RCPT" => Self::Recipient,
            "DATA" => Self::Data,
            "." => Self::EndOfData,
            "QUIT" => Self::Quit,
            _ => Self::Other,
        })
    }
}

/// Accepts one connection, answers like a server offering AUTH PLAIN, and returns the
/// `user\0password` it was sent, if any.
pub(crate) async fn fake_smtp_server() -> (u16, tokio::task::JoinHandle<Option<String>>) {
    let (port, server) = fake_mailbox().await;
    let credentials = async move { server.await.unwrap().0 };
    (port, tokio::spawn(credentials))
}

/// [`fake_smtp_server`], also returning the messages it was sent: headers and bodies as they
/// came, but for the soft line breaks and `=3D` of quoted-printable text.
pub(crate) async fn fake_mailbox() -> (u16, tokio::task::JoinHandle<(Option<String>, String)>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
        let mut credentials = None;
        let mut in_data = false;
        let mut mail = String::new();
        while let Ok(Some(line)) = lines.next_line().await {
            let command: SmtpCommand = line.parse().unwrap();
            let reply: &[u8] = match (in_data, command) {
                (true, SmtpCommand::EndOfData) => {
                    in_data = false;
                    b"250 queued\r\n"
                }
                (true, _) => {
                    mail.push_str(&line);
                    mail.push('\n');
                    continue;
                }
                (false, SmtpCommand::Hello) => b"250-fake\r\n250 AUTH PLAIN\r\n",
                (false, SmtpCommand::AuthPlain(encoded)) => {
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(encoded)
                        .unwrap();
                    credentials = Some(
                        String::from_utf8(decoded)
                            .unwrap()
                            .trim_start_matches('\0')
                            .to_owned(),
                    );
                    b"235 authenticated\r\n"
                }
                (false, SmtpCommand::Mail | SmtpCommand::Recipient) => b"250 ok\r\n",
                (false, SmtpCommand::Data) => {
                    in_data = true;
                    b"354 go ahead\r\n"
                }
                (false, SmtpCommand::Quit) => {
                    write.write_all(b"221 bye\r\n").await.unwrap();
                    break;
                }
                (false, SmtpCommand::EndOfData | SmtpCommand::Other) => b"500 unrecognised\r\n",
            };
            write.write_all(reply).await.unwrap();
        }
        (credentials, mail.replace("=\n", "").replace("=3D", "="))
    });
    (port, server)
}

/// An agent's wake settings and process settings in one, the way tests set
/// them up: the wake half is its machine's, the rest the agent's own.
pub(crate) struct AgentPowerPatch<'a> {
    pub wake: crate::db::machines::MachinePowerPatch<'a>,
    pub process: crate::db::AgentProcessPatch<'a>,
}

/// Wake settings for an agent that is shut down over SSH after its backup,
/// with `shutdown_after_backup` as given. Nothing listens on its SSH port, so
/// a shutdown attempt fails at once and only the run-event trail is under test.
pub(crate) fn unanswered_shutdown_power(shutdown_after_backup: bool) -> AgentPowerPatch<'static> {
    AgentPowerPatch {
        wake: crate::db::machines::MachinePowerPatch {
            wake_enabled: true,
            wake_mac_address: Some("3C:97:0E:2B:9A:44"),
            wake_broadcast_address: None,
            wake_timeout_seconds: 180,
            shutdown_after_backup,
        },
        process: crate::db::AgentProcessPatch {
            start_agent_enabled: false,
            stop_agent_after_backup: false,
            ssh_host: Some("127.0.0.1"),
            ssh_port: 1,
            agent_service_name: "assimilate-agent",
        },
    }
}

/// Sets an agent's machine's wake settings and its own process settings, and
/// returns the agent as it now reads them.
pub(crate) async fn update_agent_power(
    pool: &sqlx::PgPool,
    agent_id: i64,
    power: AgentPowerPatch<'_>,
) -> Result<crate::db::AgentRow, crate::error::ApiError> {
    let agent = crate::db::get_agent_by_id(pool, agent_id).await?;
    crate::db::machines::update_machine_power(pool, agent.machine_id, &power.wake).await?;
    crate::db::update_agent_process(pool, agent_id, power.process).await
}

/// A repository host's wake settings, the way tests set them up.
pub(crate) type RepoPowerPatch<'a> = crate::db::machines::MachinePowerPatch<'a>;

/// Sets the wake settings of a repository host's machine.
pub(crate) async fn update_repo_host_power(
    pool: &sqlx::PgPool,
    repo_host_id: i64,
    power: RepoPowerPatch<'_>,
) -> Result<(), crate::error::ApiError> {
    let machine_id = crate::db::machines::repo_host_machine_id(pool, repo_host_id).await?;
    crate::db::machines::update_machine_power(pool, machine_id, &power).await?;
    Ok(())
}

/// A dependency's wake settings the way tests set them up: shared with a
/// repository host's machine, or its own machine's.
pub(crate) struct DependencyPowerPatch<'a> {
    pub repo_host_id: Option<i64>,
    pub wake_enabled: bool,
    pub wake_mac_address: Option<&'a str>,
    pub wake_broadcast_address: Option<&'a str>,
    pub wake_timeout_seconds: i32,
}

/// Puts a dependency on a repository host's machine, or sets the wake
/// settings of a machine of its own.
pub(crate) async fn update_dependency_host_power(
    pool: &sqlx::PgPool,
    dependency_id: i64,
    patch: &DependencyPowerPatch<'_>,
) -> Result<crate::db::dependency_hosts::DependencyHostRow, crate::error::ApiError> {
    let dependency = crate::db::dependency_hosts::set_dependency_host_repo_host(
        pool,
        dependency_id,
        patch.repo_host_id,
    )
    .await?;
    if patch.repo_host_id.is_none() {
        crate::db::machines::update_machine_power(
            pool,
            dependency.machine_id,
            &crate::db::machines::MachinePowerPatch {
                wake_enabled: patch.wake_enabled,
                wake_mac_address: patch.wake_mac_address,
                wake_broadcast_address: patch.wake_broadcast_address,
                wake_timeout_seconds: patch.wake_timeout_seconds,
                shutdown_after_backup: false,
            },
        )
        .await?;
    }
    crate::db::dependency_hosts::get_dependency_host(pool, dependency_id).await
}

/// A dependency's "when the host is offline" settings, the way tests set them.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DependencyAvailability {
    pub intermittent: bool,
    pub recheck_minutes: i32,
    pub give_up_minutes: i32,
}

/// Sets the "when the host is offline" settings of a dependency's machine,
/// dropping what waited on it when it is no longer marked - as the machine's
/// own endpoint does.
pub(crate) async fn update_dependency_host_availability(
    pool: &sqlx::PgPool,
    dependency_id: i64,
    availability: DependencyAvailability,
) -> Result<crate::db::dependency_hosts::DependencyHostRow, crate::error::ApiError> {
    let dependency = crate::db::dependency_hosts::get_dependency_host(pool, dependency_id).await?;
    crate::db::machines::update_machine_availability(
        pool,
        dependency.machine_id,
        crate::db::machines::MachineAvailabilityPatch {
            intermittent: availability.intermittent,
            catch_up_recheck_minutes: availability.recheck_minutes,
            catch_up_give_up_minutes: availability.give_up_minutes,
        },
    )
    .await?;
    if !availability.intermittent {
        crate::db::dependency_catch_ups::clear_dependency_catch_ups_for_machine(
            pool,
            dependency.machine_id,
        )
        .await?;
    }
    crate::db::dependency_hosts::get_dependency_host(pool, dependency_id).await
}

/// Minimal local SSH server accepting any public key and granting any
/// `tcpip_forward` request except for a privileged port, which sshd refuses to
/// an ordinary user too, so code that connects over SSH - a tunnel, or the
/// reachability probe of a repository host - can be exercised against a real
/// SSH session instead of only through incidental background-task scheduling
/// during unrelated tests (see #440's coverage-diff investigation for how that
/// showed up as non-deterministic coverage on these functions).
struct AcceptAllHandler {
    /// When set, every granted `tcpip_forward` is followed by the server
    /// opening a `forwarded-tcpip` channel back to the client, whose server
    /// end is handed to the receiver.
    forwarded: Option<tokio::sync::mpsc::UnboundedSender<russh::Channel<russh::server::Msg>>>,
}

impl russh::server::Handler for AcceptAllHandler {
    type Error = russh::Error;

    fn auth_publickey(
        &mut self,
        _user: &str,
        _public_key: russh::server::VerifiedPublicKey<'_>,
    ) -> impl std::future::Future<Output = Result<russh::server::Auth, Self::Error>> {
        std::future::ready(Ok(russh::server::Auth::Accept))
    }

    fn tcpip_forward(
        &mut self,
        _address: &str,
        port: &mut u32,
        session: &mut russh::server::Session,
    ) -> impl std::future::Future<Output = Result<bool, Self::Error>> {
        if (1..1024).contains(port) {
            return std::future::ready(Ok(false));
        }
        if *port == 0 {
            *port = 2222;
        }
        if let Some(forwarded) = self.forwarded.clone() {
            let handle = session.handle();
            tokio::spawn(async move {
                if let Ok(channel) = handle
                    .channel_open_forwarded_tcpip("127.0.0.1", 2222, "127.0.0.1", 40000)
                    .await
                {
                    let _ = forwarded.send(channel);
                }
            });
        }
        std::future::ready(Ok(true))
    }
}

struct AcceptAllServer {
    forwarded: Option<tokio::sync::mpsc::UnboundedSender<russh::Channel<russh::server::Msg>>>,
}

impl russh::server::Server for AcceptAllServer {
    type Handler = AcceptAllHandler;

    fn new_client(&mut self, _peer_addr: Option<std::net::SocketAddr>) -> Self::Handler {
        AcceptAllHandler {
            forwarded: self.forwarded.clone(),
        }
    }
}

/// Generates a fresh ed25519 key pair. `russh::keys::PrivateKey` pins its
/// own `ssh-key`/`rand_core` versions internally (not the crate's direct
/// `ssh-key` dependency used elsewhere, e.g. in `api::system`), so this
/// generates with the crate's own `ssh_key::PrivateKey::random` and
/// round-trips through OpenSSH PEM - the same conversion
/// `crate::ssh::load_server_private_key` already does when loading a key
/// from disk.
pub(crate) fn generate_test_key() -> russh::keys::PrivateKey {
    let pem = generate_ed25519_key()
        .to_openssh(ssh_key::LineEnding::LF)
        .expect("encode test key as OpenSSH PEM");
    russh::keys::decode_secret_key(&pem, None).expect("decode test key")
}

/// An OpenSSH host certificate, signed by a throwaway CA, for exercising the
/// code that must refuse host certificates.
pub(crate) fn generate_test_host_certificate() -> russh::keys::Certificate {
    use russh::keys::ssh_key::certificate::{Builder, CertType};

    let ca = generate_test_key();
    let host = generate_test_key();
    let mut builder =
        Builder::new(vec![7u8; 32], host.public_key(), 0, u64::MAX).expect("certificate builder");
    builder.cert_type(CertType::Host).expect("cert type");
    builder.key_id("test-host").expect("key id");
    builder.valid_principal("localhost").expect("principal");
    builder.sign(&ca).expect("sign test host certificate")
}

/// A running [`AcceptAllServer`] test fixture. Call [`Self::shutdown`] to
/// deterministically drain it at the end of a test, instead of leaving it
/// running until the process exits - the same class of non-determinism
/// this whole set of changes exists to eliminate.
pub(crate) struct TestSshServer {
    /// The loopback port it listens on.
    pub(crate) port: u16,
    handle: russh::server::RunningServerHandle,
    join: tokio::task::JoinHandle<()>,
}

impl TestSshServer {
    pub(crate) async fn shutdown(self) {
        self.handle.shutdown(String::new());
        tokio::time::timeout(std::time::Duration::from_secs(5), self.join)
            .await
            .expect("test SSH server should shut down promptly")
            .expect("test SSH server task should not panic");
    }
}

/// Starts [`AcceptAllServer`] on an ephemeral loopback port.
pub(crate) async fn spawn_test_ssh_server() -> TestSshServer {
    spawn_test_ssh_server_with(None).await
}

/// Like [`spawn_test_ssh_server`], but the server also opens a
/// `forwarded-tcpip` channel to the client after granting a `tcpip_forward`,
/// the way a reverse tunnel carries a connection. The server end of each such
/// channel arrives on the returned receiver.
pub(crate) async fn spawn_test_ssh_server_forwarding() -> (
    TestSshServer,
    tokio::sync::mpsc::UnboundedReceiver<russh::Channel<russh::server::Msg>>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    (spawn_test_ssh_server_with(Some(tx)).await, rx)
}

async fn spawn_test_ssh_server_with(
    forwarded: Option<tokio::sync::mpsc::UnboundedSender<russh::Channel<russh::server::Msg>>>,
) -> TestSshServer {
    use russh::server::Server as _;

    let host_key = generate_test_key();
    let public = host_key.public_key().to_openssh().expect("encode host key");
    let config = std::sync::Arc::new(russh::server::Config {
        keys: vec![host_key],
        ..Default::default()
    });

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind test SSH server");
    let port = listener.local_addr().expect("listener addr").port();
    crate::ssh::host_keys::remember("127.0.0.1", port, &public);

    let (handle_tx, handle_rx) = tokio::sync::oneshot::channel();
    let join = tokio::spawn(async move {
        let mut server = AcceptAllServer { forwarded };
        let running = server.run_on_socket(config, &listener);
        let _ = handle_tx.send(running.handle());
        let _ = running.await;
    });
    let handle = handle_rx.await.expect("test SSH server handle");

    TestSshServer { port, handle, join }
}

/// Points `SSH_KEY_DIR` at a fresh tempdir containing a generated
/// `id_ed25519`, so `crate::ssh::load_server_private_key` (called for every
/// SSH connection the server makes with its own key) succeeds. Mirrors the
/// established pattern in `crate::ssh::tests::ssh_key_dir_scoped_helpers`.
/// Combined with `#[ignore = "requires DATABASE_URL"]`, this never runs in
/// the same process as that (non-ignored) test, so there's no risk of the
/// two racing on the shared env var.
///
/// # Safety
/// `std::env::set_var` is only unsound under concurrent access; every
/// place this codebase runs `#[ignore = "requires DATABASE_URL"]` tests
/// (the "Database Integration Tests" CI job, and the coverage job's
/// `--include-ignored` run) forces `--test-threads=1`.
pub(crate) struct TestSshKeyDir {
    _dir: tempfile::TempDir,
}

impl TestSshKeyDir {
    pub(crate) async fn setup() -> Self {
        let dir = tempfile::tempdir().expect("create tempdir");
        unsafe { std::env::set_var("SSH_KEY_DIR", dir.path()) };
        let pem = generate_ed25519_key()
            .to_openssh(ssh_key::LineEnding::LF)
            .expect("encode test server key as OpenSSH PEM");
        tokio::fs::write(dir.path().join("id_ed25519"), pem.as_bytes())
            .await
            .expect("write test server key");
        Self { _dir: dir }
    }
}

impl Drop for TestSshKeyDir {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("SSH_KEY_DIR") };
    }
}

/// Makes `subscriber` this thread's default for as long as the returned guard
/// lives, like [`tracing::subscriber::set_default`], in a way that is safe
/// while other tests run in parallel.
///
/// `tracing` caches each callsite's interest globally, the first time the
/// callsite is hit. While exactly one dispatcher is registered, it takes that
/// interest from the default dispatcher of whichever thread hits the callsite
/// first - so another test's thread, which has no subscriber, caches "never"
/// for every thread and this subscriber silently misses the event. A second
/// dispatcher that lives for the whole process keeps the count above one
/// whenever a test's subscriber is installed, and with more than one,
/// `tracing` asks every live dispatcher instead.
pub(crate) fn set_test_default(
    subscriber: impl tracing::Subscriber + Send + Sync + 'static,
) -> tracing::subscriber::DefaultGuard {
    static ANCHOR: std::sync::OnceLock<tracing::Dispatch> = std::sync::OnceLock::new();
    ANCHOR.get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
    tracing::subscriber::set_default(subscriber)
}

/// Everything logged at warning level or above while `run` ran.
pub(crate) async fn warnings_while<F: std::future::Future<Output = ()>>(
    run: F,
) -> Vec<crate::log_buffer::LogEntry> {
    use tracing_subscriber::layer::SubscriberExt as _;
    let logs = crate::log_buffer::LogBuffer::default();
    let subscriber =
        tracing_subscriber::registry().with(crate::log_buffer::LogBufferLayer::new(logs.clone()));
    let _subscriber_guard = set_test_default(subscriber);
    run.await;
    logs.entries(usize::MAX, Some("warn"), None)
}

/// Whether any of `entries` mentions `message`.
pub(crate) fn logged(entries: &[crate::log_buffer::LogEntry], message: &str) -> bool {
    entries.iter().any(|e| e.message.contains(message))
}

/// Everything logged at any level while `run` ran, formatted with each event's
/// fields, along with what `run` returned. The subscriber is the thread's
/// default, which suits the current-thread runtime the tests run on.
pub(crate) async fn formatted_logs_while<F: std::future::Future>(run: F) -> (F::Output, String) {
    // Leaked so the writer can be both handed to the subscriber and read back
    // here; one small buffer per test is not worth a writer type of its own.
    let logs: &'static std::sync::Mutex<Vec<u8>> = Box::leak(Box::default());
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .with_writer(move || tracing_subscriber::fmt::MakeWriter::make_writer(logs))
        .finish();
    let guard = set_test_default(subscriber);
    let output = run.await;
    drop(guard);
    let text = String::from_utf8_lossy(&logs.lock().expect("log buffer lock")).into_owned();
    (output, text)
}

/// The requests the stand-in has received: the `Authorization` header and the JSON body.
pub(crate) type Seen = Arc<Mutex<Vec<(Option<String>, Value)>>>;

type Responder = Arc<dyn Fn(&Value) -> (StatusCode, Value) + Send + Sync>;

#[derive(Clone)]
struct Mock {
    seen: Seen,
    respond: Responder,
}

async fn handle(
    State(mock): State<Mock>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let answer = (mock.respond)(&body);
    mock.seen.lock().unwrap().push((auth, body));
    (answer.0, Json(answer.1))
}

/// Starts a local stand-in for the `BorgBase` GraphQL API and returns its URL and the log of
/// requests it receives.
pub(crate) async fn start_graphql_stand_in(
    respond: impl Fn(&Value) -> (StatusCode, Value) + Send + Sync + 'static,
) -> (String, Seen) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mock = Mock {
        seen: Arc::clone(&seen),
        respond: Arc::new(respond),
    };
    let app = Router::new()
        .route("/graphql", post(handle))
        .with_state(mock);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/graphql"), seen)
}

/// Held by every test that changes `AGENT_BINARY_DIR`, so that one running in
/// parallel does not take the variable away from another.
/// [`TestAgentBinaryDir`] holds it for its whole life.
pub(crate) static AGENT_BINARY_DIR_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Points `AGENT_BINARY_DIR` at a fresh tempdir holding an agent binary that
/// reports `version` when asked, for the server's architecture and for the
/// `x86_64` the stand-in SSH host reports, with a minisign signature beside
/// it if `signed`. Holds [`AGENT_BINARY_DIR_GATE`], so a test can only have one
/// at a time.
#[cfg(unix)]
pub(crate) struct TestAgentBinaryDir {
    _dir: tempfile::TempDir,
    // Released after `drop` has removed the variable.
    _gate: tokio::sync::MutexGuard<'static, ()>,
}

#[cfg(unix)]
impl TestAgentBinaryDir {
    pub(crate) async fn setup(version: &str, signed: bool) -> Self {
        Self::setup_answering_after(version, signed, 0).await
    }

    /// Like [`Self::setup`], for a binary that takes `seconds` to say its
    /// version.
    pub(crate) async fn setup_answering_after(version: &str, signed: bool, seconds: u32) -> Self {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().expect("create tempdir");
        let gate = AGENT_BINARY_DIR_GATE.lock().await;
        let script = format!("#!/bin/sh\nsleep {seconds}\necho 'agent {version}'\n");
        for arch in [std::env::consts::ARCH, "x86_64"] {
            let binary = dir.path().join(format!("agent-{arch}"));
            tokio::fs::write(&binary, &script)
                .await
                .expect("write agent binary");
            tokio::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
                .await
                .expect("make the agent binary executable");
            if signed {
                tokio::fs::write(
                    dir.path().join(format!("agent-{arch}.minisig")),
                    "untrusted comment: signature\n",
                )
                .await
                .expect("write signature");
            }
        }
        unsafe { std::env::set_var("AGENT_BINARY_DIR", dir.path()) };
        Self {
            _dir: dir,
            _gate: gate,
        }
    }
}

#[cfg(unix)]
impl Drop for TestAgentBinaryDir {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("AGENT_BINARY_DIR") };
    }
}
