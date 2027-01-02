// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Assimilate server binary.

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    middleware as axum_middleware,
    routing::{delete, get, post, put},
};
use server::{
    AppState, api, borgbase,
    client_ip::ClientIpResolver,
    db,
    log_buffer::{LogBuffer, LogBufferLayer},
    notifications::NotificationService,
    oidc::{OidcClient, OutboundPolicy},
    openapi::ApiDoc,
    rate_limit::{
        IpRateLimitMiddlewareState, IpRateLimiter, UserRateLimiter, auth_tracking_middleware,
        ip_rate_limit_middleware,
    },
    site::SiteDirs,
    tunnel::TunnelManager,
    ws,
};
use shared::{protocol::ServerToAgent, shutdown::ShutdownSignals, types::DeploymentMode};
use sqlx::PgPool;
use tracing_subscriber::{EnvFilter, Layer as _, layer::SubscriberExt, util::SubscriberInitExt};
use utoipa::OpenApi as _;

#[derive(Debug, thiserror::Error)]
enum StartupError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("migration error: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("missing env var: {0}")]
    EnvVar(#[from] std::env::VarError),
    #[error(transparent)]
    FirstAdmin(#[from] server::first_admin::FirstAdminError),
    #[error("crypto error: {0}")]
    Crypto(#[from] shared::crypto::CryptoError),
    #[error("agent channel key error: {0}")]
    ChannelKey(#[from] shared::agent_channel::ChannelError),
    #[error("{0}")]
    SecretKey(#[from] server::secret_key::SecretKeyError),
    #[error("failed to rotate ASSIMILATE_SECRET_KEY: {0}")]
    SecretRotation(#[from] server::secret_rotation::SecretRotationError),
    #[error("failed to encrypt legacy notification channel secrets: {0}")]
    ChannelSecretMigration(#[from] server::notifications::NotificationError),
    #[error("failed to install rustls crypto provider")]
    RustlsProvider,
    #[error("invalid ASSIMILATE_DEPLOYMENT_MODE (expected `server` or `desktop`): {0}")]
    DeploymentMode(#[from] strum::ParseError),
    #[error(transparent)]
    PrivateEndpoints(#[from] server::private_endpoints::InvalidPrivateEndpoints),
}

/// How startup keeps trying to reach a database that may still be booting.
#[derive(Debug, Clone, Copy)]
struct DbConnectRetry {
    /// Attempts before giving up; the first attempt always runs.
    max_attempts: u32,
    /// Delay between two attempts.
    retry_interval: Duration,
    /// How long a single attempt may take to acquire a connection.
    acquire_timeout: Duration,
}

const DB_CONNECT_RETRY: DbConnectRetry = DbConnectRetry {
    max_attempts: 30,
    retry_interval: Duration::from_secs(2),
    acquire_timeout: Duration::from_secs(10),
};

/// Extra time beyond borg's own SIGKILL-escalation delay ([`shared::borg::kill_escalation_delay`])
/// that shutdown waits for `AppState::task_registry` (every in-flight `Borg`
/// invocation's `GracefulChild` reaper) to drain, before giving up and letting the
/// process exit anyway.
const SHUTDOWN_GRACE_BUFFER: Duration = Duration::from_secs(10);

/// How long shutdown waits for `AppState::background_task_tracker` to go idle before giving up
/// and draining `task_registry` anyway. It covers every task that claims a tracker guard. That
/// is deliberately stated as a rule rather than a list: the list version of this comment went
/// stale three times, so read it as every `BackgroundTaskTracker::spawn_tracked` call site, plus
/// the three that thread a guard through by value instead (`resume_single_import`'s parameter,
/// and `scheduler.rs`'s `ScheduledRepoSync` and `SequentialExecution` fields). All of them claim
/// the guard synchronously, before the spawn, so `any_active()` reads true the instant the
/// spawning call returns rather than only once the task is first polled. These tasks
/// aren't themselves registered with `task_registry` - only the `GracefulChild` reapers a
/// *cancelled* borg call inside them would spawn are - so without this wait, a task still
/// normally running a borg call when shutdown lands would have that call force-dropped when
/// the runtime tears down, with nothing having ever tried to let it finish first.
const BACKGROUND_TASK_SHUTDOWN_GRACE: Duration = Duration::from_secs(20);

/// How long the HTTP server may keep draining open connections after the
/// shutdown signal before the process stops waiting for it.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// How [`serve_until_shutdown`] ended.
#[derive(Debug, PartialEq, Eq)]
enum ShutdownOutcome {
    /// The server finished draining its connections on its own.
    Graceful,
    /// The server was still draining `timeout` after the shutdown signal.
    TimedOut,
}

/// Runs `server` until it finishes, but gives up on it once `timeout` has
/// passed after `shutdown_rx` fires, so one stuck connection can't hold the
/// process open forever.
async fn serve_until_shutdown<F>(
    server: F,
    shutdown_rx: tokio::sync::oneshot::Receiver<()>,
    timeout: Duration,
) -> std::io::Result<ShutdownOutcome>
where
    F: std::future::IntoFuture<Output = std::io::Result<()>>,
{
    tokio::select! {
        result = server => {
            result?;
            Ok(ShutdownOutcome::Graceful)
        }
        () = async {
            let _ = shutdown_rx.await;
            tokio::time::sleep(timeout).await;
        } => {
            // Tracing skips its arguments when no subscriber listens, so compute
            // the value up front rather than inside the macro.
            let secs = timeout.as_secs();
            tracing::warn!("graceful shutdown timed out after {secs}s, exiting");
            Ok(ShutdownOutcome::TimedOut)
        }
    }
}

/// Moves notification channel secrets older versions stored in plaintext (SMTP passwords,
/// webhook header values) into their encrypted columns. Idempotent; see the two migrations.
async fn encrypt_legacy_channel_secrets(
    pool: &PgPool,
    encryption_key: &[u8; 32],
) -> Result<(), StartupError> {
    let encrypted_smtp_passwords =
        server::notifications::smtp_migration::encrypt_plaintext_smtp_passwords(
            pool,
            encryption_key,
        )
        .await?;
    if encrypted_smtp_passwords > 0 {
        tracing::info!(
            channels = encrypted_smtp_passwords,
            "encrypted legacy plaintext SMTP passwords"
        );
    }
    let encrypted_webhook_headers =
        server::notifications::webhook_header_migration::encrypt_plaintext_webhook_headers(
            pool,
            encryption_key,
        )
        .await?;
    if encrypted_webhook_headers > 0 {
        tracing::info!(
            channels = encrypted_webhook_headers,
            "encrypted legacy plaintext webhook headers"
        );
    }
    Ok(())
}

/// The keys derived from the previous secret during a rotation of `ASSIMILATE_SECRET_KEY`.
struct PreviousSecretKeys {
    encryption_key: [u8; 32],
    channel_key: shared::agent_channel::ChannelPrivateKey,
}

impl PreviousSecretKeys {
    /// Derives them from `previous`, or `None` when it is the current secret under another
    /// name, so there is nothing to rotate.
    fn derive(
        previous: Option<&str>,
        current_encryption_key: &[u8; 32],
    ) -> Result<Option<Self>, StartupError> {
        let Some(previous) = previous else {
            return Ok(None);
        };
        let encryption_key = shared::crypto::derive_key(previous.as_bytes())?;
        if encryption_key == *current_encryption_key {
            tracing::warn!(
                "ASSIMILATE_PREVIOUS_SECRET_KEY is the same as ASSIMILATE_SECRET_KEY; ignoring it"
            );
            return Ok(None);
        }
        Ok(Some(Self {
            encryption_key,
            channel_key: shared::agent_channel::ChannelPrivateKey::derive(previous.as_bytes())?,
        }))
    }
}

/// Re-encrypts every stored secret still under the previous secret's key, and returns the
/// channel keys that keep accepting agents pinned to the previous secret's channel key.
async fn rotate_secret_key(
    pool: &PgPool,
    encryption_key: [u8; 32],
    channel_key: shared::agent_channel::ChannelPrivateKey,
    previous: Option<PreviousSecretKeys>,
) -> Result<shared::agent_channel::ChannelKeys, StartupError> {
    let Some(previous) = previous else {
        return Ok(channel_key.into());
    };
    let keys = server::secret_rotation::RotationKeys::new(encryption_key, previous.encryption_key);
    let rotated = server::secret_rotation::rotate_stored_secrets(pool, &keys).await?;
    // Tracing skips its arguments when no subscriber listens, so compute the total up front.
    let total = rotated.total();
    tracing::info!(
        repository_passphrases = rotated.repository_passphrases,
        totp_secrets = rotated.totp_secrets,
        smtp_passwords = rotated.smtp_passwords,
        webhook_header_values = rotated.webhook_header_values,
        channel_secrets = rotated.channel_secrets,
        borgbase_api_tokens = rotated.borgbase_api_tokens,
        sso_client_secrets = rotated.sso_client_secrets,
        "re-encrypted {total} stored secrets under ASSIMILATE_SECRET_KEY"
    );
    let previous_fingerprint = previous.channel_key.public_key()?.fingerprint();
    tracing::warn!(
        previous_fingerprint = %previous_fingerprint,
        "ASSIMILATE_PREVIOUS_SECRET_KEY is set: agents pinned to the previous channel key are \
         still accepted. Give every agent the current BORG_SERVER_KEY, then remove \
         ASSIMILATE_PREVIOUS_SECRET_KEY"
    );
    Ok(shared::agent_channel::ChannelKeys::with_previous(
        channel_key,
        previous.channel_key,
    ))
}

fn deployment_mode() -> Result<DeploymentMode, StartupError> {
    let configured = std::env::var("ASSIMILATE_DEPLOYMENT_MODE").ok();
    Ok(DeploymentMode::from_env_value(configured.as_deref())?)
}

/// Ends what an earlier process of the server was stopped in the middle of.
async fn release_interrupted(state: &AppState) {
    // Before anything can start indexing again: jobs this process never ran would
    // otherwise block every future claim on their archive.
    server::archive_index::release_interrupted(&state.pool).await;
    server::archive_growth::release_interrupted(&state.pool).await;
    server::maintenance::deletion::release_interrupted(&state.pool).await;
    server::restore_tests::release_interrupted(&state.pool).await;
    server::server_backup::recover_interrupted(state).await;
    server::maintenance::undo::fail_interrupted(state).await;
    // Before the holds on machines are looked at, and before a new run is queued.
    server::job_queue::reports::settle_interrupted(&state.pool).await;
    state.repo_lock.jobs().refresh_limits(&state.pool).await;
}

#[tokio::main]
async fn main() -> Result<(), StartupError> {
    // On Windows this process may be started to stop one of its own borg children.
    shared::console::run_interrupt_helper_if_requested();
    rustls::crypto::ring::default_provider()
        .install_default()
        .map_err(|_| StartupError::RustlsProvider)?;
    if server::cli::run_requested().await {
        return Ok(());
    }

    let log_buffer = init_logging();
    #[cfg(windows)]
    shared::ssh::locate_ssh().await;

    let database_url = std::env::var("DATABASE_URL")?;
    let secret_key = server::secret_key::SecretKey::from_env()?;
    let deployment_mode = deployment_mode()?;
    let cookie_security = server::cookies::CookieSecurity::from_env();
    let private_endpoints = server::private_endpoints::PrivateEndpoints::from_env()?;

    let max_connections: u32 = std::env::var("ASSIMILATE_DB_MAX_CONN")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let pool = connect_with_retry(&database_url, max_connections, DB_CONNECT_RETRY).await?;
    sqlx::migrate!("./migrations").run(&pool).await?;

    bootstrap_admin(&pool).await?;
    prepare_ssh(&pool).await?;
    server::borg::probe().await;

    let encryption_key = shared::crypto::derive_key(secret_key.as_bytes())?;
    let channel_key = shared::agent_channel::ChannelPrivateKey::derive(secret_key.as_bytes())?;
    let channel_fingerprint = channel_key.public_key()?.fingerprint();
    tracing::info!(fingerprint = %channel_fingerprint, "agent channel key ready");
    let previous = server::secret_key::previous_from_env();
    let previous = PreviousSecretKeys::derive(previous.as_deref(), &encryption_key)?;
    let channel_keys = rotate_secret_key(&pool, encryption_key, channel_key, previous).await?;
    encrypt_legacy_channel_secrets(&pool, &encryption_key).await?;
    let (listener, addr) = listen().await?;
    let server_addr = server::tunnel::tunnel_target_addr(addr);
    let ui_broadcast = server::ws::ui_broadcast::UiBroadcast::new();
    let tunnel_manager = TunnelManager::new(pool.clone(), ui_broadcast.clone(), server_addr);

    let notification_service = NotificationService::new(pool.clone(), encryption_key);
    let vapid_seed = server::notifications::vapid::VapidEnvSeed::from_env();
    if let Err(e) = notification_service.ensure_vapid_keys(vapid_seed).await {
        tracing::warn!("failed to ensure VAPID keys: {e}");
    }

    let client_ip_resolver =
        ClientIpResolver::from_env(std::env::var("ASSIMILATE_TRUSTED_PROXIES").ok());
    let shutdown_token = tokio_util::sync::CancellationToken::new();

    let state = build_app_state(BuildAppStateArgs {
        pool,
        encryption_key,
        secret_key,
        channel_keys,
        ui_broadcast,
        tunnel_manager: tunnel_manager.clone(),
        log_buffer,
        notification_service,
        client_ip_resolver: client_ip_resolver.clone(),
        shutdown_token: shutdown_token.clone(),
        deployment_mode,
        cookie_security,
        private_endpoints,
    });

    // Load the cached session idle timeout from the database
    state.reload_session_idle_timeout().await;

    release_interrupted(&state).await;

    // Before the scheduler can start a run: a run started on a machine an
    // interrupted run still holds must count that hold, or it would shut the
    // machine down under it.
    state.power_sessions.recover().await;

    // Before the first background task or answered request, which a signal must not
    // cut off. Not earlier: nothing would act on a signal while the database is
    // still being waited for.
    let shutdown_signals = ShutdownSignals::install()?;

    spawn_background_tasks(&state, &tunnel_manager);

    let login_router = build_login_router(&state, &client_ip_resolver);
    let registry = state.registry.clone();
    let task_registry = state.task_registry.clone();
    let background_task_tracker = state.background_task_tracker.clone();
    let api = build_router(&state, login_router).with_state(state);
    let app = configure_docs_and_static(api, cookie_security)
        .await
        .layer(DefaultBodyLimit::max(10 * 1024 * 1024));

    tracing::info!("listening on {addr}");

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let server = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown_signal(shutdown_signals, registry, shutdown_token.clone()).await;
        let _ = shutdown_tx.send(());
    });

    serve_until_shutdown(server, shutdown_rx, GRACEFUL_SHUTDOWN_TIMEOUT).await?;

    // Give outer background tasks (scheduled sync, post-backup sync/indexing, initial
    // import) a chance to finish - including whatever borg call they're in the middle of
    // running - before task_registry.shutdown() below tries to join reaper tasks that
    // wouldn't exist yet if one of these got force-dropped by the runtime instead.
    if !background_task_tracker
        .wait_until_idle(BACKGROUND_TASK_SHUTDOWN_GRACE)
        .await
    {
        tracing::warn!("background tasks still running at shutdown deadline");
    }

    // Let every `Borg` invocation's GracefulChild reaper (SIGKILL-escalation +
    // break-lock, see shared::borg::kill_escalation_delay) finish before the process
    // exits out from under it, instead of abandoning whatever cleanup it promised.
    let outstanding = task_registry
        .shutdown(shared::borg::kill_escalation_delay().saturating_add(SHUTDOWN_GRACE_BUFFER))
        .await;
    if outstanding > 0 {
        tracing::warn!(
            outstanding,
            "background borg tasks still running at shutdown deadline"
        );
    }

    tunnel_manager.shutdown().await;
    Ok(())
}

fn init_logging() -> LogBuffer {
    let log_buffer = LogBuffer::default();

    let default_filter = "info,sqlx=info,russh=info";
    let noise_clamp = ",sqlx=info,russh=info";

    let env_filter = std::env::var("RUST_LOG").map_or_else(
        |_| EnvFilter::new(default_filter),
        |val| EnvFilter::new(format!("{val}{noise_clamp}")),
    );

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(env_filter))
        .with(LogBufferLayer::new(log_buffer.clone()).with_filter(EnvFilter::new(default_filter)))
        .init();

    log_buffer
}

fn resolve_bind_addr() -> Result<SocketAddr, StartupError> {
    let bind_addr =
        std::env::var("ASSIMILATE_BIND_ADDR").unwrap_or_else(|_| "0.0.0.0:8080".to_string());
    bind_addr.parse().map_err(|e| {
        StartupError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("invalid bind address: {e}"),
        ))
    })
}

struct BuildAppStateArgs {
    pool: PgPool,
    encryption_key: [u8; 32],
    secret_key: server::secret_key::SecretKey,
    channel_keys: shared::agent_channel::ChannelKeys,
    ui_broadcast: server::ws::ui_broadcast::UiBroadcast,
    tunnel_manager: TunnelManager,
    log_buffer: LogBuffer,
    notification_service: NotificationService,
    client_ip_resolver: ClientIpResolver,
    shutdown_token: tokio_util::sync::CancellationToken,
    deployment_mode: shared::types::DeploymentMode,
    cookie_security: server::cookies::CookieSecurity,
    private_endpoints: server::private_endpoints::PrivateEndpoints,
}

fn build_app_state(args: BuildAppStateArgs) -> AppState {
    let BuildAppStateArgs {
        pool,
        encryption_key,
        secret_key,
        channel_keys,
        ui_broadcast,
        tunnel_manager,
        log_buffer,
        notification_service,
        client_ip_resolver,
        shutdown_token,
        deployment_mode,
        cookie_security,
        private_endpoints,
    } = args;
    let task_registry = shared::task_registry::TaskRegistry::default();

    let user_rate_limiter = UserRateLimiter::new(60, Duration::from_mins(1));
    let repo_op_tracker = server::repo_op_tracker::RepoOpTracker::default();
    let repo_lock = server::RepoLock::default();
    let power_sessions = server::power::PowerSessionTracker::persistent(pool.clone())
        .watching(repo_op_tracker.clone(), repo_lock.clone());

    AppState {
        pool,
        encryption_key,
        secret_key,
        server_backup: server::server_backup::RunSlot::default(),
        channel_keys: std::sync::Arc::new(channel_keys),
        registry: server::ws::registry::AgentRegistry::new(),
        ui_broadcast,
        tunnel_manager,
        log_buffer,
        notification_service,
        completion_bus: server::ws::completion_bus::CompletionBus::new(),
        repo_op_tracker,
        background_task_tracker: server::background_tasks::BackgroundTaskTracker::default(),
        repo_lock,
        archive_reads: server::archive_reads::ArchiveReads::default(),
        in_flight_schedules: server::scheduler::InFlightSchedules::default(),
        pending_restore_tests: server::new_pending_map(),
        import_tasks: server::ImportTaskRegistry::default(),
        pending_dryruns: server::new_pending_map(),
        pending_vm_scans: server::new_pending_map(),
        pending_database_scans: server::new_pending_map(),
        pending_vm_builds: server::new_pending_map(),
        pending_vm_stages: server::new_pending_map(),
        pending_migrations: server::new_pending_map(),
        pending_deletes: server::new_pending_map(),
        pending_live_reads: server::new_pending_map(),
        shutdown_token,
        client_ip_resolver,
        ui_origins: server::ws::ui_origin::UiOriginPolicy::from_env(),
        task_registry,
        user_rate_limiter,
        agent_auth_failures: server::ws::pre_auth::agent_auth_failure_limiter(),
        refusal_reports: server::ws::ssh_relay::RefusalReports::default(),
        session_idle_timeout_minutes: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(480)),
        power_sessions,
        deployment_mode,
        cookie_security,
        private_endpoints,
        metrics: server::metrics::MetricsState::default(),
        deploy_jobs: server::deploy_jobs::DeployJobs::default(),
        pending_agent_updates: server::new_pending_map(),
        upgrade_rollouts: server::upgrade_rollout::UpgradeRollouts::default(),
    }
}

/// Runs `work` under `repo_id`'s repository lock unless `cancel` fires first,
/// returning whether it ran to completion.
///
/// The guard is taken here, outside the race against `cancel`, and dropped
/// only once that race has resolved: on a cancellation, `work`'s future has
/// already been torn down by then, so the lock never passes to a queued
/// indexing run or eviction while the cancelled work could still touch the
/// repository. A cancellation that lands while still queued for the lock
/// leaves without running `work` at all.
async fn run_locked_until_cancelled(
    repo_lock: &server::RepoLock,
    repo_id: i64,
    cancel: &tokio_util::sync::CancellationToken,
    work: impl std::future::Future<Output = ()>,
) -> bool {
    let repo_guard = tokio::select! {
        () = cancel.cancelled() => return false,
        guard = repo_lock.acquire(repo_id) => guard,
    };
    let completed = tokio::select! {
        () = cancel.cancelled() => false,
        () = work => true,
    };
    drop(repo_guard);
    completed
}

/// Resumes a single repository import that was interrupted (e.g. by a
/// server restart) while it was still marked as importing.
async fn resume_single_import(
    state: AppState,
    pool: PgPool,
    broadcast: server::ws::ui_broadcast::UiBroadcast,
    key: [u8; 32],
    repo_id: i64,
    _task_guard: server::background_tasks::BackgroundTaskGuard,
) {
    let (task_id, cancel) = state.import_tasks.start(repo_id).await;

    let op_clear_guard = server::api::repos::set_server_sync_op(&state, repo_id).await;
    // Held like the fresh import holds it: the full sync prunes vanished
    // archives' index rows and garbage-collects their directory paths, which
    // must not interleave with an indexing run or the content-index eviction
    // (both also start at boot) on the same repository.
    let sync = async {
        server::api::repos::begin_server_sync_op(&broadcast, repo_id, &op_clear_guard).await;
        if let Err(e) = server::api::repos::sync_existing_archives(
            &pool,
            &key,
            repo_id,
            &broadcast,
            &state.background_task_tracker,
            &state.task_registry,
        )
        .await
        {
            tracing::warn!(repo_id, error = %e, "failed to resume import");
            if state.import_tasks.is_current(repo_id, task_id).await {
                let _ = db::set_repo_import_error(&pool, repo_id, Some(&format!("{e}"))).await;
            }
        }
        if state.import_tasks.is_current(repo_id, task_id).await {
            let _ = db::set_repo_importing(&pool, repo_id, false).await;
            server::api::repos::clear_import_progress_state(&pool, &broadcast, repo_id).await;
            broadcast.send(shared::protocol::ServerToUi::DataChanged);
        }
    };
    if !run_locked_until_cancelled(&state.repo_lock, repo_id, &cancel, sync).await {
        tracing::info!(repo_id, "resumed import cancelled");
    }

    server::api::repos::finish_server_sync_task(
        &state.import_tasks,
        &broadcast,
        repo_id,
        task_id,
        op_clear_guard,
    )
    .await;
}

/// Finds repositories still marked as importing from before this server
/// process started (e.g. after a crash or restart) and resumes their sync.
async fn resume_interrupted_imports(state: AppState) {
    let pool = state.pool.clone();
    let key = state.encryption_key;
    let broadcast = state.ui_broadcast.clone();

    let repo_ids = match db::list_resumable_import_repo_ids(&pool).await {
        Ok(ids) => ids,
        Err(e) => {
            tracing::warn!("failed to query importing repos: {e}");
            return;
        }
    };
    for repo_id in repo_ids {
        tracing::info!(repo_id, "resuming interrupted import");
        // Claimed synchronously (before spawning), same as run_repo_sync's scheduled
        // syncs, so background_task_tracker.any_active() - and thus /api/health's
        // background_ops_in_flight - reflects this task immediately instead of only
        // once it gets its first poll.
        let task_guard = state.background_task_tracker.begin();
        tokio::spawn(resume_single_import(
            state.clone(),
            pool.clone(),
            broadcast.clone(),
            key,
            repo_id,
            task_guard,
        ));
    }
}

/// Spawns the server's long-lived, detached background loops and registers each
/// handle with `task_registry` so shutdown can join them (bounded by
/// `task_registry.shutdown`'s timeout) instead of the runtime aborting them
/// mid-work when the process exits. `scheduler::run` reacts to
/// `state.shutdown_token` and returns promptly; `tunnel_manager.run()` and
/// `resume_interrupted_imports` finish on their own shortly after startup
/// regardless, so registering them just gives shutdown visibility into stragglers.
fn spawn_background_tasks(state: &AppState, tunnel_manager: &TunnelManager) {
    let repair_handle = tokio::spawn(server::next_run_repair::run(state.pool.clone()));
    state.task_registry.register(repair_handle);

    let scheduler_handle = tokio::spawn(server::scheduler::run(state.clone()));
    state.task_registry.register(scheduler_handle);

    let tm = tunnel_manager.clone();
    let tunnel_handle = tokio::spawn(async move { tm.run().await });
    state.task_registry.register(tunnel_handle);

    let resume_handle = tokio::spawn(resume_interrupted_imports(state.clone()));
    state.task_registry.register(resume_handle);
}

/// Per-IP cap for both the login and TOTP-step rate limiters. 10/min proved
/// too tight even for legitimate traffic: a single office NAT (or a
/// sequential e2e test suite hitting /api/auth/login from one IP) can
/// plausibly exceed 10 login attempts within a minute with zero malicious
/// intent. The primary brute-force defense for password guessing is the
/// per-username+IP DB-tracked lockout (`MAX_LOGIN_ATTEMPTS`/`LOGIN_WINDOW_MINUTES`
/// in `api::auth`); this IP-only limiter is a coarser backstop, so it can afford more
/// headroom without meaningfully weakening protection.
const AUTH_RATE_LIMIT_PER_MINUTE: u32 = 30;

fn build_login_router(state: &AppState, client_ip_resolver: &ClientIpResolver) -> Router<AppState> {
    let login_ip_limiter = IpRateLimiter::new(AUTH_RATE_LIMIT_PER_MINUTE, Duration::from_mins(1));
    let login_rate_limit_state = IpRateLimitMiddlewareState {
        limiter: login_ip_limiter,
        resolver: client_ip_resolver.clone(),
    };
    let login = Router::new()
        .route("/api/auth/login", post(api::auth::login))
        .layer(axum_middleware::from_fn_with_state(
            login_rate_limit_state,
            ip_rate_limit_middleware,
        ));

    // TOTP verify-login and recovery complete a login using only a
    // temp_token, with no username/password - rate limit them too, or an
    // attacker who already has a valid password can brute-force the 6-digit
    // code (or a recovery code) with unlimited attempts. This uses its own
    // bucket rather than sharing login_ip_limiter's, so a burst of
    // ordinary password logins from the same IP (e.g. a shared office NAT)
    // can't starve a legitimate user's TOTP step of its own budget.
    let totp_ip_limiter = IpRateLimiter::new(AUTH_RATE_LIMIT_PER_MINUTE, Duration::from_mins(1));
    let totp_rate_limit_state = IpRateLimitMiddlewareState {
        limiter: totp_ip_limiter,
        resolver: client_ip_resolver.clone(),
    };
    let totp_login = Router::new()
        .route(
            "/api/auth/totp/verify-login",
            post(api::totp::totp_verify_login),
        )
        .route("/api/auth/totp/recovery", post(api::totp::totp_recovery))
        .layer(axum_middleware::from_fn_with_state(
            totp_rate_limit_state,
            ip_rate_limit_middleware,
        ));

    // Both ends of a sign-in through the single sign-on provider: either one
    // makes the server talk to the provider, for anyone who asks.
    let sso_rate_limit_state = IpRateLimitMiddlewareState {
        limiter: IpRateLimiter::new(AUTH_RATE_LIMIT_PER_MINUTE, Duration::from_mins(1)),
        resolver: client_ip_resolver.clone(),
    };
    let sso_login = Router::new()
        .route("/api/auth/sso/login", post(api::sso::start_login))
        .route(api::sso::CALLBACK_PATH, get(api::sso::callback::callback))
        .layer(axum_middleware::from_fn_with_state(
            sso_rate_limit_state,
            ip_rate_limit_middleware,
        ));

    login
        .merge(totp_login)
        .merge(sso_login)
        .with_state(state.clone())
}

fn core_routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/logout", post(api::auth::logout))
        .route("/api/auth/me", get(api::auth::me))
        .route("/api/auth/refresh", post(api::auth::refresh_session))
        .route(
            "/api/auth/change-password",
            post(api::auth::change_password),
        )
        .route(
            "/api/auth/preferences",
            get(api::auth::get_preferences).put(api::auth::update_preferences),
        )
        .route("/api/auth/totp/setup", post(api::totp::totp_setup))
        .route("/api/auth/totp/verify", post(api::totp::totp_verify))
        .route("/api/auth/totp/disable", post(api::totp::totp_disable))
        .route("/api/auth/sso/link", post(api::sso::start_link))
        .route(
            "/api/auth/sso/account",
            get(api::sso::account::get_own).delete(api::sso::account::unlink_own),
        )
        .route(
            "/api/users/{id}/sso",
            get(api::sso::account::get_user)
                .put(api::sso::account::link_user)
                .delete(api::sso::account::unlink_user),
        )
        .route(
            "/api/system/sso",
            get(api::sso::settings::get_settings).put(api::sso::settings::update_settings),
        )
        .route("/api/auth/sessions", get(api::auth::list_sessions))
        .route(
            "/api/auth/sessions/{session_id}",
            delete(api::auth::revoke_session),
        )
        .route(
            "/api/users",
            get(api::users::list_users).post(api::users::create_user),
        )
        .route("/api/users/{id}/password", put(api::users::update_password))
        .route("/api/users/{id}", delete(api::users::delete_user))
        .route("/ws/agent", get(ws::handler::ws_handler))
        .route("/ws/ui", get(ws::ui_handler::ui_ws_handler))
        .route(
            "/ws/ssh-agent/{hostname}",
            get(ws::ssh_relay::ssh_relay_handler),
        )
}

fn agent_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/agents",
            get(api::agents::list_agents).post(api::agents::create_agent),
        )
        .route(
            "/api/agents/{hostname}",
            get(api::agents::get_agent)
                .put(api::agents::update_agent)
                .delete(api::agents::delete_agent),
        )
        .route(
            "/api/agents/{hostname}/regenerate-token",
            post(api::agents::regenerate_token),
        )
        .route(
            "/api/agents/{hostname}/restart",
            post(api::agents::restart_agent),
        )
        .route(
            "/api/agents/{hostname}/check-borg",
            post(api::agents::check_agent_borg),
        )
        .route(
            "/api/agents/{hostname}/process",
            put(api::agents::update_agent_process),
        )
        .route(
            "/api/agents/{hostname}/hostname-patterns",
            get(api::agents::list_hostname_patterns).post(api::agents::add_hostname_pattern),
        )
        .route(
            "/api/agents/{hostname}/hostname-patterns/{pattern_id}",
            delete(api::agents::delete_hostname_pattern),
        )
        .route(
            "/api/agents/{hostname}/merge-from/{source_id}",
            post(api::agents::merge_agent),
        )
        .route("/api/agents/{hostname}/hide", put(api::agents::hide_agent))
        .route(
            "/api/agents/{hostname}/unhide",
            put(api::agents::unhide_agent),
        )
        .route(
            "/api/agents/{hostname}/delete-archives",
            post(api::agents::delete_agent_archives),
        )
        .route(
            "/api/agents/{hostname}/deploy",
            post(api::deploy::deploy_agent)
                .get(api::deploy::deploy_status)
                .delete(api::deploy::dismiss_deploy),
        )
        .route(
            "/api/agent-upgrades",
            post(api::agent_upgrades::start_rollout)
                .get(api::agent_upgrades::get_rollout)
                .delete(api::agent_upgrades::dismiss_rollout),
        )
        .route(
            "/api/agent-upgrades/stop",
            post(api::agent_upgrades::stop_rollout),
        )
        .route(
            "/api/agent-upgrades/hosts/{agent_id}/retry",
            post(api::agent_upgrades::retry_host),
        )
        .route(
            "/api/agents/{hostname}/tunnel",
            get(api::tunnels::get_agent_tunnel),
        )
        .route(
            "/api/agents/{hostname}/repos",
            get(api::repos::get_agent_repos),
        )
        .route(
            "/api/agents/{hostname}/repos/{repo_id}/cancel-backup",
            post(api::agents::cancel_agent_backup),
        )
        .route(
            "/api/agents/{hostname}/reports",
            get(api::reports::list_reports),
        )
        .route(
            "/api/agents/{hostname}/reports/failed",
            delete(api::reports::delete_failed_reports),
        )
        .route(
            "/api/agents/{hostname}/reports/failed/count",
            get(api::reports::count_failed_reports),
        )
        .route(
            "/api/agents/{hostname}/tags",
            get(api::tags::get_agent_tags).put(api::tags::set_agent_tags),
        )
}

fn agent_vm_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/agents/{hostname}/databases",
            get(api::databases::get_agent_databases),
        )
        .route(
            "/api/agents/{hostname}/databases/scan",
            post(api::databases::scan_agent_databases),
        )
        .route(
            "/api/agents/{hostname}/databases/sources",
            put(api::databases::update_agent_database_source),
        )
        .route(
            "/api/agents/{hostname}/database-backup",
            put(api::databases::update_agent_database_backup),
        )
        .route("/api/agents/{hostname}/vms", get(api::vms::get_agent_vms))
        .route(
            "/api/agents/{hostname}/vms/scan",
            post(api::vms::scan_agent_vms),
        )
        .route(
            "/api/agents/{hostname}/vms/build",
            post(api::vms::build_agent_vm),
        )
        .route(
            "/api/agents/{hostname}/vms/{name}",
            put(api::vms::update_agent_vm),
        )
        .route(
            "/api/agents/{hostname}/vms/{name}/snapshot",
            post(api::vms::snapshot_agent_vm),
        )
        .route(
            "/api/agents/{hostname}/vm-snapshot",
            put(api::vms::update_agent_vm_snapshot),
        )
}

/// Dependency hosts, and the schedule and agent settings that require them.
fn dependency_host_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/dependency-hosts",
            get(api::dependency_hosts::list_dependency_hosts)
                .post(api::dependency_hosts::create_dependency_host),
        )
        .route(
            "/api/dependency-hosts/test",
            post(api::dependency_hosts::test_dependency_address),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}",
            get(api::dependency_hosts::get_dependency_host)
                .put(api::dependency_hosts::update_dependency_host)
                .delete(api::dependency_hosts::delete_dependency_host),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}/machine",
            put(api::dependency_hosts::update_dependency_host_machine),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}/test",
            post(api::dependency_hosts::test_dependency_host),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}/usage",
            get(api::dependency_hosts::list_dependency_host_usage),
        )
        .route(
            "/api/schedules/{id}/dependencies",
            get(api::dependency_hosts::get_schedule_dependencies)
                .put(api::dependency_hosts::update_schedule_dependencies),
        )
        .route(
            "/api/agents/{hostname}/dependencies",
            get(api::dependency_hosts::get_agent_dependencies)
                .put(api::dependency_hosts::update_agent_dependencies),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}/dependencies",
            get(api::repo_hosts::get_repo_host_dependencies)
                .put(api::repo_hosts::update_repo_host_dependencies),
        )
}

/// Machines: wake, shutdown, availability and location for every role a box
/// plays, the locations themselves, and a schedule's own choice for each
/// machine it needs.
fn machine_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/machines/{machine_id}",
            get(api::machines::get_machine),
        )
        .route(
            "/api/machines/{machine_id}/power",
            put(api::machines::update_machine_power),
        )
        .route(
            "/api/machines/{machine_id}/availability",
            put(api::machines::update_machine_availability),
        )
        .route(
            "/api/machines/{machine_id}/location",
            put(api::machines::update_machine_location),
        )
        .route(
            "/api/locations",
            get(api::locations::list_locations).post(api::locations::create_location),
        )
        .route(
            "/api/locations/{location_id}",
            put(api::locations::rename_location).delete(api::locations::delete_location),
        )
        .route(
            "/api/machines/{machine_id}/check",
            post(api::machines::check_machine_now),
        )
        .route(
            "/api/schedules/{id}/machines",
            get(api::machines::get_schedule_machines).put(api::machines::update_schedule_machines),
        )
}

fn repo_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repos",
            get(api::repos::list_repos).post(api::repos::create_repo),
        )
        .route("/api/repos/init", post(api::repos::init_repo))
        .route("/api/repos/stats", get(api::repos::list_repos_with_stats))
        .route(
            "/api/repos/{repo_id}",
            get(api::repos::get_repo)
                .put(api::repos::update_repo)
                .delete(api::repos::delete_repo),
        )
        .route(
            "/api/repos/{repo_id}/destroy",
            post(api::repos::destroy_repo),
        )
        .route(
            "/api/repos/{repo_id}/key/export",
            post(api::keys::export_key),
        )
        .route(
            "/api/repos/{repo_id}/key/import",
            post(api::keys::import_key),
        )
        .route(
            "/api/repos/{repo_id}/key/change-passphrase",
            post(api::keys::change_passphrase),
        )
        .route(
            "/api/repos/{repo_id}/passphrase",
            get(api::repos::get_passphrase).put(api::keys::set_passphrase),
        )
        .route("/api/borgbase", get(api::borgbase::get_status))
        .route(
            "/api/borgbase/token",
            put(api::borgbase::set_token).delete(api::borgbase::delete_token),
        )
        .route(
            "/api/borgbase/repos",
            get(api::borgbase::list_repos).post(api::borgbase::create_repo),
        )
        .route("/api/repo-hosts", get(api::repo_hosts::list_repo_hosts))
        .route(
            "/api/repo-hosts/providers",
            get(api::repo_hosts::list_host_providers),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}",
            get(api::repo_hosts::get_repo_host)
                .put(api::repo_hosts::update_repo_host)
                .delete(api::repo_hosts::delete_repo_host),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}/ssh-host-key/scan",
            post(api::repo_hosts::scan_repo_host_key),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}/ssh-host-key",
            post(api::repo_hosts::accept_repo_host_key),
        )
        .route(
            "/api/repos/{repo_id}/schedules",
            get(api::repos::list_schedules_for_repo),
        )
        .route(
            "/api/repos/{repo_id}/confirm-relocation",
            post(api::repos::confirm_relocation),
        )
        .route(
            "/api/repos/{repo_id}/break-lock",
            post(api::repos::break_lock),
        )
        .route("/api/repos/{repo_id}/exec", post(api::repos::exec_borg))
        .route("/api/repos/{repo_id}/rescan", post(api::repos::rescan_repo))
        .route("/api/repos/{repo_id}/sync", post(api::repos::sync_repo))
        .route(
            "/api/repos/{repo_id}/reset-and-sync",
            post(api::repos::reset_and_sync_repo),
        )
        .route(
            "/api/repos/{repo_id}/reset-import",
            post(api::repos::reset_import),
        )
        .route("/api/repos/{repo_id}/dry-run", post(api::dryrun::dry_run))
        .route(
            "/api/repos/{repo_id}/tags",
            get(api::tags::get_repo_tags).put(api::tags::set_repo_tags),
        )
        .merge(repo_permission_routes())
}

fn repo_permission_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repos/{repo_id}/permissions",
            get(api::permissions::list_for_repo),
        )
        .route(
            "/api/repos/{repo_id}/permissions/{user_id}",
            put(api::permissions::upsert),
        )
        .route(
            "/api/repos/{id}/quota",
            get(api::quota::get_quota).put(api::quota::upsert_quota),
        )
}

fn schedule_and_config_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/excludes",
            get(api::excludes::get_excludes).put(api::excludes::set_excludes),
        )
        .route(
            "/api/schedules",
            get(api::schedules::list_schedules).post(api::schedules::create_schedule),
        )
        .route(
            "/api/schedules/cron-preview",
            get(api::schedules::preview_cron),
        )
        .route(
            "/api/schedules/pause",
            get(api::schedules::pause::get_schedule_pause)
                .put(api::schedules::pause::pause_schedules)
                .delete(api::schedules::pause::resume_schedules),
        )
        .route(
            "/api/schedules/templates",
            get(api::schedules::templates::list_schedule_templates),
        )
        .route(
            "/api/schedules/{id}",
            get(api::schedules::get_schedule)
                .put(api::schedules::update_schedule)
                .delete(api::schedules::delete_schedule),
        )
        .route(
            "/api/schedules/{id}/run",
            post(api::schedules::run_schedule_now),
        )
        .route(
            "/api/schedules/{id}/restore-test",
            post(api::restore_tests::run_restore_test_now),
        )
        .route(
            "/api/restore-tests",
            get(api::restore_tests::list_restore_tests),
        )
        .route(
            "/api/protection",
            get(api::protection::list_host_protection),
        )
        .route(
            "/api/schedules/{id}/cancel",
            post(api::schedules::cancel_running_backup),
        )
        .route(
            "/api/schedules/{id}/reports",
            get(api::schedules::list_schedule_reports),
        )
        .route(
            "/api/schedules/{id}/reports/failed",
            delete(api::schedules::delete_failed_schedule_reports),
        )
        .route(
            "/api/schedules/{id}/reports/failed/count",
            get(api::schedules::count_failed_schedule_reports),
        )
        .route(
            "/api/schedules/{id}/targets",
            get(api::schedules::list_schedule_targets),
        )
        .route(
            "/api/schedules/{id}/repos",
            get(api::schedules::list_schedule_repos),
        )
        .route(
            "/api/schedules/{id}/sources",
            get(api::schedules::list_schedule_backup_sources),
        )
        .route(
            "/api/schedules/{id}/catch-up",
            get(api::schedules::list_schedule_catch_up_sources),
        )
        .route("/api/config/export", get(api::config_io::export_config))
        .route("/api/config/import", post(api::config_io::import_config))
}

fn system_and_audit_routes() -> Router<AppState> {
    Router::new()
        .route("/api/audit-log", get(api::audit::list_audit_log))
        .route(
            "/api/system/agent-channel-key",
            get(api::system::agent_channel_key),
        )
        .route(
            "/api/system/ssh-public-key",
            get(api::system::ssh_public_key),
        )
        .route(
            "/api/system/ssh-regenerate-key",
            post(api::system::ssh_regenerate_key),
        )
        .route(
            "/api/system/ssh-certificate-authority",
            get(api::append_only::certificates::ssh_certificate_authority),
        )
        .route(
            "/api/system/ssh-certificate-authority/regenerate",
            post(api::append_only::certificates::regenerate_ssh_certificate_authority),
        )
        .route(
            "/api/system/ssh-regenerate-admin-key",
            post(api::system::ssh_regenerate_admin_key),
        )
        .route(
            "/api/system/settings",
            get(api::system::get_settings).put(api::system::update_settings),
        )
        .route(
            "/api/system/database-storage",
            get(api::system::get_database_storage),
        )
        .route("/api/system/version", get(api::system::get_version))
        .route(
            "/api/system/metrics",
            get(api::metrics::get_metrics_settings).put(api::metrics::update_metrics_settings),
        )
        .route("/api/system/reset", post(api::system::reset_system))
        .route("/api/ssh/test-connection", post(api::ssh::test_connection))
        .route("/api/ssh/deploy-key", post(api::ssh::deploy_key))
        .route(
            "/api/ssh/deploy-admin-key",
            post(api::ssh::deploy_admin_key),
        )
        .route("/api/ssh/list-dir", post(api::ssh::list_dir))
        .route("/api/ssh/mkdir", post(api::ssh::mkdir))
        .route(
            "/api/ssh/host-keys/scan",
            post(api::ssh_host_keys::scan_host_key),
        )
        .route("/api/ssh/host-keys", post(api::ssh_host_keys::pin_host_key))
}

fn stats_routes() -> Router<AppState> {
    Router::new()
        .route("/api/stats/summary", get(api::stats::summary))
        .route(
            "/api/stats/dashboard-overview",
            get(api::stats::dashboard_overview),
        )
        .route("/api/stats/storage", get(api::stats::storage))
        .route(
            "/api/stats/storage-breakdown",
            get(api::stats::storage_breakdown),
        )
        .route("/api/stats/activity", get(api::stats::activity))
        .route(
            "/api/stats/activity/{id}/acknowledge",
            post(api::stats::acknowledge_activity_entry)
                .delete(api::stats::unacknowledge_activity_entry),
        )
        .route(
            "/api/stats/activity/acknowledge-all",
            post(api::stats::acknowledge_all_activity),
        )
        .route(
            "/api/stats/activity/outstanding",
            get(api::stats::outstanding_acknowledgements),
        )
        .route("/api/stats/system-events", get(api::stats::system_events))
        .route(
            "/api/stats/system-events/{id}/acknowledge",
            post(api::stats::acknowledge_system_event)
                .delete(api::stats::unacknowledge_system_event),
        )
        .route("/api/stats/health", get(api::stats::health))
        .route("/api/stats/trends", get(api::stats::trends))
        .route("/api/stats/storage-trends", get(api::stats::storage_trends))
        .route(
            "/api/stats/storage-trends/by-repo",
            get(api::stats::storage_trends_by_repo),
        )
        .route("/api/stats/calendar", get(api::stats::calendar))
        .route(
            "/api/stats/schedule-counts",
            get(api::stats::schedule_counts),
        )
        .route(
            "/api/stats/findings/{finding_id}/dismiss",
            axum::routing::post(api::stats::dismiss_finding).delete(api::stats::undismiss_finding),
        )
        .route("/api/logs", get(api::logs::get_logs))
        .route(
            "/api/runs/{run_id}/events",
            get(api::reports::list_run_events),
        )
}

/// Readies the server's SSH logins: which ones are append-only, and the admin
/// key (see [`server::ssh::keys::prepare_admin_key`]).
async fn prepare_ssh(pool: &PgPool) -> Result<(), StartupError> {
    load_append_only_logins(pool).await?;
    load_pinned_host_keys(pool).await?;
    server::ssh::keys::prepare_admin_key().await;
    Ok(())
}

/// Tells the SSH layer which logins are append-only, so everything it does on
/// them besides borg uses the maintenance key.
async fn load_append_only_logins(pool: &PgPool) -> Result<(), StartupError> {
    let logins = server::db::append_only::list_logins_with_hosts(pool)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    server::ssh::replace_append_only_logins(logins);
    Ok(())
}

/// Loads the SSH host keys pinned per host and port, so that the server logs
/// in only to hosts that present them, and warns of the hosts a run's power
/// management will be refused for want of one.
async fn load_pinned_host_keys(pool: &PgPool) -> Result<(), StartupError> {
    let pins = server::db::ssh_host_keys::list_pins(pool)
        .await
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    server::ssh::host_keys::remember_all(pins);
    server::power::unpinned::warn_of_unpinned_hosts(pool).await;
    Ok(())
}

/// Append-only repositories: settings, maintenance and queued deletions.
fn append_only_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/deletion",
            delete(api::append_only::cancel_archive_deletion),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/deletion/now",
            post(api::append_only::delete_archive_now),
        )
        .route(
            "/api/repos/{repo_id}/append-only",
            get(api::append_only::get_append_only).put(api::append_only::set_append_only),
        )
        .route(
            "/api/repos/{repo_id}/append-only/check",
            post(api::append_only::check_append_only),
        )
        .route(
            "/api/repos/{repo_id}/append-only/reapply",
            post(api::append_only::reapply_append_only),
        )
        .route(
            "/api/repos/{repo_id}/append-only/certificates",
            put(api::append_only::certificates::set_certificates),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance",
            put(api::append_only::update_maintenance),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance/snapshot",
            put(api::append_only::snapshot::set_maintenance_snapshot)
                .post(api::append_only::snapshot::take_snapshot_now),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance/run",
            post(api::append_only::run_maintenance),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance/resume",
            post(api::append_only::resume_maintenance),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes/plan",
            post(api::append_only::undo::plan_undo_deletes),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes",
            post(api::append_only::undo::undo_deletes),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes/put-back",
            post(api::append_only::undo::put_back_undone_deletes),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes/files",
            delete(api::append_only::undo::remove_undone_deletes),
        )
}

/// The server's backup of itself.
fn server_backup_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/server-backup",
            get(api::server_backup::get_server_backup)
                .put(api::server_backup::update_server_backup),
        )
        .route(
            "/api/server-backup/run",
            post(api::server_backup::run_server_backup),
        )
        .route(
            "/api/server-backup/cancel",
            post(api::server_backup::cancel_server_backup),
        )
        .route(
            "/api/server-backup/recovery-kit",
            post(api::server_backup::export_recovery_kit),
        )
}

fn offsite_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repos/{repo_id}/offsite-copy",
            get(api::offsite::get_offsite_copy)
                .put(api::offsite::update_offsite_copy)
                .delete(api::offsite::delete_offsite_copy),
        )
        .route(
            "/api/repos/{repo_id}/offsite-copy/run",
            post(api::offsite::run_offsite_copy),
        )
        .route(
            "/api/repos/{repo_id}/repository-copy",
            get(api::repo_copies::get_repo_copy)
                .put(api::repo_copies::update_repo_copy)
                .delete(api::repo_copies::delete_repo_copy),
        )
        .route(
            "/api/repos/{repo_id}/repository-copy/run",
            post(api::repo_copies::run_repo_copy),
        )
}

fn archive_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repos/{repo_id}/archives/diff",
            get(api::diff::diff_archives),
        )
        .route(
            "/api/repos/{repo_id}/archives",
            get(api::archives::list_archives),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}",
            get(api::archives::archive_info),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}",
            delete(api::archives::delete_archive),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/contents",
            get(api::archives::list_contents),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/index-status",
            get(api::archives::get_archive_index_status),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/extract",
            get(api::archives::extract_file),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/file-diff",
            get(api::file_diff::diff_file),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/file-diff-live",
            get(api::file_diff::diff_file_live),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/file-history",
            get(api::file_history::file_history),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/file-history/index",
            post(api::file_history::index_file_history),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/export",
            get(api::export::export_archive),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/download",
            post(api::restore::download_files),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/tree-search",
            get(api::archive_tree::search_archive_tree),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/tree-totals",
            post(api::archive_tree::archive_tree_totals),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/restore",
            post(api::restore::restore_files),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/databases",
            get(api::archive_databases::list_archive_databases),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/growth",
            get(api::archive_growth::get_archive_growth)
                .post(api::archive_growth::recompute_archive_growth),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/databases/restore",
            post(api::archive_databases::restore_database),
        )
        .route("/api/restores", get(api::restore::list_restore_runs))
        .route("/api/restores/{id}", get(api::restore::get_restore_run))
        .route(
            "/api/restores/{id}/cancel",
            post(api::restore::cancel_restore_run),
        )
        .route(
            "/api/repos/{repo_id}/search",
            get(api::search::cross_archive_search),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/search",
            get(api::search::search_archive),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/tags",
            get(api::tags::list_archive_tags).post(api::tags::add_archive_tag),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/tags/{tag}",
            delete(api::tags::remove_archive_tag),
        )
}

fn mount_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/repos/{repo_id}/mounts",
            post(api::mounts::mount_archive),
        )
        .route("/api/mounts", get(api::mounts::list_mounts))
        .route("/api/jobs", get(api::jobs::list_jobs))
        .route("/api/jobs/{id}/cancel", post(api::jobs::cancel_job))
        .route("/api/mounts/{id}", delete(api::mounts::unmount_archive))
}

fn access_control_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/tokens",
            get(api::tokens::list_tokens).post(api::tokens::create_token),
        )
        .route("/api/tokens/{id}", delete(api::tokens::delete_token))
        .route(
            "/api/enrollment-tokens",
            get(api::enrollment::list_enrollment_tokens)
                .post(api::enrollment::create_enrollment_token),
        )
        .route(
            "/api/enrollment-tokens/{id}",
            delete(api::enrollment::revoke_enrollment_token),
        )
        .route(
            "/api/server-quotas",
            get(api::server_quotas::list_server_quotas),
        )
        .route(
            "/api/server-quotas/{ssh_host}",
            put(api::server_quotas::upsert_server_quota)
                .delete(api::server_quotas::delete_server_quota),
        )
        .route(
            "/api/users/{id}/permissions",
            get(api::permissions::list_for_user),
        )
        .route(
            "/api/tags",
            get(api::tags::list_tags).post(api::tags::create_tag),
        )
        .route("/api/tags/{id}", delete(api::tags::delete_tag))
        .route(
            "/api/agent-tags",
            get(api::tags::list_agent_tag_associations),
        )
        .route("/api/repo-tags", get(api::tags::list_repo_tag_associations))
        .merge(rbac_routes())
}

fn rbac_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/groups",
            get(api::rbac::list_groups).post(api::rbac::create_group),
        )
        .route(
            "/api/groups/{id}",
            put(api::rbac::update_group).delete(api::rbac::delete_group),
        )
        .route(
            "/api/groups/{id}/members",
            get(api::rbac::list_group_members).put(api::rbac::set_group_members),
        )
        .route(
            "/api/groups/{group_id}/permissions",
            get(api::group_grants::list_for_group),
        )
        .route(
            "/api/groups/{group_id}/permissions/{repo_id}",
            put(api::group_grants::set_for_group),
        )
        .route(
            "/api/roles",
            get(api::rbac::list_roles).post(api::rbac::create_role),
        )
        .route(
            "/api/roles/{id}",
            put(api::rbac::update_role).delete(api::rbac::delete_role),
        )
        .route(
            "/api/users/{id}/roles",
            get(api::rbac::list_user_roles).put(api::rbac::set_user_roles),
        )
        .route("/api/users/{id}/groups", get(api::rbac::list_user_groups))
        .route(
            "/api/users/{id}/effective-permissions",
            get(api::rbac::get_effective_permissions),
        )
}

fn tunnel_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/tunnels",
            get(api::tunnels::list_tunnels).post(api::tunnels::create_tunnel),
        )
        .route(
            "/api/tunnels/{id}",
            get(api::tunnels::get_tunnel)
                .put(api::tunnels::update_tunnel)
                .delete(api::tunnels::delete_tunnel),
        )
        .route(
            "/api/tunnels/{id}/enable",
            post(api::tunnels::enable_tunnel),
        )
        .route(
            "/api/tunnels/{id}/reconnect",
            post(api::tunnels::reconnect_tunnel),
        )
        .route(
            "/api/tunnels/{id}/disable",
            post(api::tunnels::disable_tunnel),
        )
        .route(
            "/api/tunnels/{id}/ssh-host-key/scan",
            post(api::tunnels::scan_tunnel_host_key),
        )
        .route(
            "/api/tunnels/{id}/ssh-host-key",
            post(api::tunnels::accept_tunnel_host_key),
        )
}

fn notification_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/notifications/channels",
            get(api::notifications::list_channels).post(api::notifications::create_channel),
        )
        .route(
            "/api/notifications/channels/{id}",
            put(api::notifications::update_channel).delete(api::notifications::delete_channel),
        )
        .route(
            "/api/notifications/channels/{id}/test",
            post(api::notifications::test_channel),
        )
        .route(
            "/api/notifications/channels/{id}/report",
            put(api::notifications::update_report),
        )
        .route(
            "/api/notifications/channels/{id}/report/preview",
            get(api::notifications::preview_report),
        )
        .route(
            "/api/notifications/channels/{id}/report/send",
            post(api::notifications::send_report),
        )
        .route(
            "/api/notifications/rules",
            get(api::notifications::list_rules).post(api::notifications::create_rule),
        )
        .route(
            "/api/notifications/rules/{id}",
            delete(api::notifications::delete_rule),
        )
        .route(
            "/api/notifications/push/vapid-key",
            get(api::notifications::get_vapid_key).put(api::notifications::set_vapid_keys),
        )
        .route(
            "/api/notifications/push/subscribe",
            post(api::notifications::subscribe_push),
        )
        .route(
            "/api/notifications/push/unsubscribe",
            post(api::notifications::unsubscribe_push),
        )
        .route(
            "/api/notifications/push/subscriptions",
            get(api::notifications::list_push_subscriptions),
        )
        .route(
            "/api/notifications/deliveries",
            get(api::notifications::list_deliveries),
        )
        .route(
            "/api/notifications/validate-smtp",
            post(api::notifications::validate_smtp),
        )
        .route(
            "/api/notifications/template-preview",
            post(api::notifications::preview_template),
        )
}

fn misc_routes() -> Router<AppState> {
    Router::new()
        .route("/api/health", get(api::health::health))
        .route("/api/system/mode", get(api::health::system_mode))
        .route("/api/auth/sso", get(api::sso::login_options))
        // What a new host fetches before it has any credentials: the install
        // scripts and the agent binary the server carries.
        .route(
            "/install.sh",
            get(|| std::future::ready(api::install::install_sh())),
        )
        .route(
            "/install.ps1",
            get(|| std::future::ready(api::install::install_ps1())),
        )
        .route("/download/agent", get(api::install::download_agent))
        .route(
            "/download/agent.sha256",
            get(api::install::download_agent_sha256),
        )
        .route(
            "/download/agent.minisig",
            get(api::install::download_agent_signature),
        )
        // Authenticates its own way - a monitoring token or an allowed
        // network - so it stays outside `auth_tracking_middleware`.
        .route("/metrics", get(api::metrics::scrape))
        .route(
            "/api/openapi.json",
            get(|| async { Json(ApiDoc::openapi()) }),
        )
}

fn build_router(state: &AppState, login_router: Router<AppState>) -> Router<AppState> {
    // auth_tracking_middleware does a session/user DB lookup for every
    // request it sees, so it must only wrap routes that actually require
    // authentication -- login_router (login, TOTP verify/recovery) and
    // misc_routes() (health check, OpenAPI docs) are intentionally
    // unauthenticated and merged in outside this layer. Wrapping
    // login_router in particular would run this lookup before its own
    // ip_rate_limit_middleware gets a chance to reject the request.
    let authenticated_routes = core_routes()
        .merge(agent_routes())
        .merge(agent_vm_routes())
        .merge(repo_routes())
        .merge(dependency_host_routes())
        .merge(machine_routes())
        .merge(schedule_and_config_routes())
        .merge(system_and_audit_routes())
        .merge(stats_routes())
        .merge(archive_routes())
        .merge(mount_routes())
        .merge(append_only_routes())
        .merge(offsite_routes())
        .merge(access_control_routes())
        .merge(tunnel_routes())
        .merge(notification_routes())
        .merge(server_backup_routes())
        .layer(axum_middleware::from_fn(
            server::server_backup::guard::refuse_server_backups,
        ))
        .layer(axum::Extension(api::borgbase::BorgbaseApiUrl(
            borgbase::api_url(),
        )))
        .layer(axum_middleware::from_fn_with_state(
            state.clone(),
            auth_tracking_middleware,
        ));

    Router::new()
        .merge(login_router)
        .merge(authenticated_routes)
        .merge(misc_routes())
        .layer(axum::Extension(OidcClient::new(OutboundPolicy::Https(
            state.private_endpoints,
        ))))
}

/// Adds the docs and the frontend build, where their directories exist, and
/// the security headers over everything (see [`server::site::router`]).
async fn configure_docs_and_static(
    api: Router,
    cookie_security: server::cookies::CookieSecurity,
) -> Router {
    let docs_dir = std::env::var("ASSIMILATE_DOCS_DIR")
        .map_or_else(|_| PathBuf::from("./docs_html"), PathBuf::from);
    let docs = existing_dir(&docs_dir).await;
    if docs.is_none() {
        tracing::warn!(
            "docs directory not found at {:?}, /docs route disabled",
            docs_dir
        );
    }

    let static_dir = std::env::var("ASSIMILATE_STATIC_DIR")
        .map_or_else(|_| PathBuf::from("./static"), PathBuf::from);
    let frontend = existing_dir(&static_dir).await;

    server::site::router(api, SiteDirs { docs, frontend }, cookie_security)
}

/// `dir` if it exists; `None` if it does not or cannot be checked.
async fn existing_dir(dir: &Path) -> Option<&Path> {
    tokio::fs::try_exists(dir)
        .await
        .unwrap_or(false)
        .then_some(dir)
}

/// Opens the database pool, retrying while the database is still starting up
/// (e.g. a fresh `docker compose up`). Gives up after `retry.max_attempts`
/// attempts and returns the last connection error.
async fn connect_with_retry(
    url: &str,
    max_connections: u32,
    retry: DbConnectRetry,
) -> Result<PgPool, StartupError> {
    let DbConnectRetry {
        max_attempts,
        retry_interval,
        acquire_timeout,
    } = retry;
    let mut attempt: u32 = 1;
    loop {
        match sqlx::postgres::PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(acquire_timeout)
            .connect(url)
            .await
        {
            Ok(pool) => {
                if attempt > 1 {
                    tracing::info!("database connection established after {attempt} attempts");
                }
                return Ok(pool);
            }
            Err(e) if attempt < max_attempts => {
                tracing::warn!(
                    "database connection attempt {attempt}/{max_attempts} failed: {e}, retrying \
                     in {retry_interval:?}"
                );
                tokio::time::sleep(retry_interval).await;
                attempt = attempt.saturating_add(1);
            }
            Err(e) => return Err(e.into()),
        }
    }
}

async fn shutdown_signal(
    signals: ShutdownSignals,
    registry: ws::registry::AgentRegistry,
    shutdown_token: tokio_util::sync::CancellationToken,
) {
    let signal = signals.received().await;

    tracing::info!(%signal, "shutdown signal received, notifying agents");

    announce_shutdown(&registry, &shutdown_token).await;
}

/// Tells every connected agent the server is going away, gives them a moment
/// to hear it, then lets the rest of the server shut down. Separate from the
/// signal wait so it can be run without a real signal.
async fn announce_shutdown(
    registry: &ws::registry::AgentRegistry,
    shutdown_token: &tokio_util::sync::CancellationToken,
) {
    let agents = registry.connected_agents().await;
    for agent_id in &agents {
        if let Err(e) = registry
            .send_to(*agent_id, ServerToAgent::ShuttingDown)
            .await
        {
            tracing::debug!(
                agent_id = *agent_id,
                error = %e,
                "failed to send shutdown message to agent"
            );
        }
    }

    if !agents.is_empty() {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    shutdown_token.cancel();

    tracing::info!("shutting down gracefully");
}

async fn bootstrap_admin(pool: &PgPool) -> Result<(), StartupError> {
    let password = std::env::var_os(server::first_admin::PASSWORD_VAR);
    server::first_admin::create_if_missing(pool, password)
        .await
        .inspect_err(|e| tracing::error!("{e}"))?;
    Ok(())
}

/// Binds the configured address. Done before anything that needs to know the
/// port, since the system picks it when port 0 is configured.
async fn listen() -> Result<(tokio::net::TcpListener, SocketAddr), StartupError> {
    let addr_file = std::env::var_os(server::listen::ADDR_FILE_VAR);
    Ok(server::listen::bind(resolve_bind_addr()?, addr_file).await?)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn token() -> tokio_util::sync::CancellationToken {
        tokio_util::sync::CancellationToken::new()
    }

    /// A connected agent is told the server is shutting down, given half a
    /// second to hear it, and only then is shutdown released.
    #[tokio::test(start_paused = true)]
    async fn announcing_shutdown_tells_each_agent_and_waits_before_cancelling() {
        let registry = ws::registry::AgentRegistry::new();
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        registry.register(1, tx, false, None, None).await;
        let shutdown_token = token();
        let started = tokio::time::Instant::now();

        announce_shutdown(&registry, &shutdown_token).await;

        assert!(matches!(rx.recv().await, Some(ServerToAgent::ShuttingDown)));
        assert!(shutdown_token.is_cancelled());
        assert_eq!(started.elapsed(), Duration::from_millis(500));
    }

    /// With nobody connected there is no one to wait for.
    #[tokio::test(start_paused = true)]
    async fn announcing_shutdown_with_no_agents_cancels_at_once() {
        let registry = ws::registry::AgentRegistry::new();
        let shutdown_token = token();
        let started = tokio::time::Instant::now();

        announce_shutdown(&registry, &shutdown_token).await;

        assert!(shutdown_token.is_cancelled());
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    /// An agent that has gone away cannot hear it, and that does not hold
    /// the shutdown up.
    #[tokio::test(start_paused = true)]
    async fn announcing_shutdown_goes_on_when_an_agent_cannot_be_reached() {
        let registry = ws::registry::AgentRegistry::new();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        registry.register(1, tx, false, None, None).await;
        drop(rx);
        let shutdown_token = token();

        announce_shutdown(&registry, &shutdown_token).await;

        assert!(shutdown_token.is_cancelled());
    }

    #[tokio::test]
    async fn serve_until_shutdown_returns_graceful_when_server_finishes() {
        let (_shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let outcome = serve_until_shutdown(
            std::future::ready(Ok(())),
            shutdown_rx,
            Duration::from_mins(1),
        )
        .await
        .unwrap();
        assert_eq!(outcome, ShutdownOutcome::Graceful);
    }

    #[tokio::test]
    async fn serve_until_shutdown_propagates_server_error() {
        let (_shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        let result = serve_until_shutdown(
            std::future::ready(Err(std::io::Error::other("accept failed"))),
            shutdown_rx,
            Duration::from_mins(1),
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn serve_until_shutdown_times_out_when_server_never_drains() {
        let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
        shutdown_tx.send(()).unwrap();
        let outcome = serve_until_shutdown(
            std::future::pending(),
            shutdown_rx,
            Duration::from_millis(10),
        )
        .await
        .unwrap();
        assert_eq!(outcome, ShutdownOutcome::TimedOut);
    }

    fn test_app_state(pool: PgPool) -> AppState {
        let ui_broadcast = server::ws::ui_broadcast::UiBroadcast::new();
        let server_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-main").unwrap();
        build_app_state(BuildAppStateArgs {
            encryption_key,
            secret_key: server::secret_key::SecretKey::new(
                "test-secret-key-for-main-of-32-bytes".to_owned(),
            )
            .unwrap(),
            channel_keys: shared::agent_channel::ChannelPrivateKey::derive(
                b"test-secret-key-for-main",
            )
            .unwrap()
            .into(),
            tunnel_manager: TunnelManager::new(pool.clone(), ui_broadcast.clone(), server_addr),
            ui_broadcast,
            log_buffer: LogBuffer::default(),
            notification_service: NotificationService::new(pool.clone(), encryption_key),
            client_ip_resolver: ClientIpResolver::from_env(None),
            shutdown_token: tokio_util::sync::CancellationToken::new(),
            deployment_mode: shared::types::DeploymentMode::default(),
            cookie_security: server::cookies::CookieSecurity::default(),
            private_endpoints: server::private_endpoints::PrivateEndpoints::default(),
            pool,
        })
    }

    /// Serialises the tests that point `BORG_BINARY` at a [`FakeBorg`]: the
    /// variable is process-wide.
    static BORG_BINARY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Exits non-zero for every subcommand, so the resumed sync fails.
    const FAILING_BORG: &str = "exit 2\n";

    /// Lists a repository without any archives, so the resumed sync succeeds.
    const EMPTY_REPO_BORG: &str =
        "case \"$1\" in\n  list) echo '{\"archives\":[]}' ;;\n  *) exit 1 ;;\nesac\n";

    /// A fake borg, installed as `BORG_BINARY` until dropped, that appends
    /// each invocation's subcommand to a log before running its body. Every
    /// resumed-import test installs one, so the outcome of its sync never
    /// depends on whether a real `borg` happens to be on `PATH`.
    struct FakeBorg {
        dir: tempfile::TempDir,
        _lock: tokio::sync::MutexGuard<'static, ()>,
    }

    impl FakeBorg {
        async fn install(body: &str) -> Self {
            use std::os::unix::fs::PermissionsExt as _;

            let lock = BORG_BINARY_LOCK.lock().await;
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("calls.log");
            let borg = dir.path().join("borg");
            tokio::fs::write(
                &borg,
                format!("#!/bin/sh\necho \"$1\" >> '{}'\n{body}", log.display()),
            )
            .await
            .unwrap();
            tokio::fs::set_permissions(&borg, std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
            // SAFETY: every test that touches BORG_BINARY holds BORG_BINARY_LOCK.
            unsafe { std::env::set_var("BORG_BINARY", &borg) };
            Self { dir, _lock: lock }
        }

        /// Whether anything ran this borg.
        async fn ran(&self) -> bool {
            tokio::fs::try_exists(self.dir.path().join("calls.log"))
                .await
                .unwrap()
        }
    }

    impl Drop for FakeBorg {
        fn drop(&mut self) {
            // SAFETY: BORG_BINARY_LOCK is still held; it is released after this.
            unsafe { std::env::remove_var("BORG_BINARY") };
        }
    }

    /// Inserts a repository left `importing = true`, as a server restart
    /// mid-import leaves it, and returns its id.
    async fn insert_importing_repo(pool: &PgPool, name: &str) -> i64 {
        let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-main").unwrap();
        let passphrase_encrypted =
            shared::crypto::encrypt_passphrase("test-pass", &encryption_key).unwrap();
        let repo = db::insert_repo(
            pool,
            &db::InsertRepoParams {
                name,
                repo_path: "/backup/test",
                ssh_user: "borg",
                ssh_host: "storage.local",
                ssh_port: 22,
                passphrase_encrypted: &passphrase_encrypted,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap();
        db::set_repo_importing(pool, repo.id, true).await.unwrap();
        repo.id
    }

    async fn is_importing(pool: &PgPool, repo_id: i64) -> bool {
        db::list_importing_repo_ids(pool)
            .await
            .unwrap()
            .contains(&repo_id)
    }

    async fn import_error(pool: &PgPool, repo_id: i64) -> Option<String> {
        db::get_repo_with_stats(pool, repo_id)
            .await
            .unwrap()
            .import_error
    }

    /// Resumes the interrupted imports and waits until every resumed import
    /// has finished.
    async fn resume_and_settle(pool: &PgPool) {
        let state = test_app_state(pool.clone());
        resume_interrupted_imports(state.clone()).await;
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;
    }

    /// Exercises `resume_interrupted_imports`/`resume_single_import` - the
    /// startup routine that resumes a repo left `importing = true` from before
    /// a server restart (e.g. after a crash). This was previously only ever
    /// incidentally covered when a demo container happened to restart
    /// mid-import during CI - the same non-deterministic-coverage class
    /// already fixed for `enrich_archive_stats_background` (#371) and
    /// `run_repo_sync` (`scheduler.rs`) - so it exercises the function
    /// directly and deterministically instead. A fake borg that fails every
    /// call drives the resume through its error-handling path.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn resume_interrupted_imports_clears_importing_flag_on_failure(pool: sqlx::PgPool) {
        let borg = FakeBorg::install(FAILING_BORG).await;
        let repo_id = insert_importing_repo(&pool, "resume-test-repo").await;

        resume_and_settle(&pool).await;

        assert!(borg.ran().await);
        assert!(!is_importing(&pool, repo_id).await);
        assert!(import_error(&pool, repo_id).await.is_some());
    }

    /// A config-imported repository held for its passphrase is importing but
    /// has nothing to resume: resuming it with the placeholder passphrase only
    /// ever failed, left an import error behind, and - while it ran - made
    /// setting the passphrase report a sync in progress.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn resume_interrupted_imports_skips_a_repo_held_for_its_passphrase(pool: sqlx::PgPool) {
        let borg = FakeBorg::install(FAILING_BORG).await;
        let repo_id = insert_importing_repo(&pool, "held-for-passphrase-repo").await;
        db::hold_repo_for_passphrase(&pool, repo_id).await.unwrap();

        resume_and_settle(&pool).await;

        assert!(!borg.ran().await);
        assert!(is_importing(&pool, repo_id).await);
        assert_eq!(import_error(&pool, repo_id).await, None);
    }

    /// A resumed import whose sync succeeds clears `importing` without
    /// recording an import error.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn resume_interrupted_imports_clears_importing_flag_on_success(pool: sqlx::PgPool) {
        let borg = FakeBorg::install(EMPTY_REPO_BORG).await;
        let repo_id = insert_importing_repo(&pool, "resume-success-repo").await;

        resume_and_settle(&pool).await;

        assert!(borg.ran().await);
        assert!(!is_importing(&pool, repo_id).await);
        assert!(import_error(&pool, repo_id).await.is_none());
    }

    /// The resumed import's full sync prunes index rows and garbage-collects
    /// directory paths, so it waits for the repository lock like the fresh
    /// import does instead of running alongside an indexing run or the
    /// content-index eviction.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn resumed_import_waits_for_the_repo_lock(pool: sqlx::PgPool) {
        let _borg = FakeBorg::install(FAILING_BORG).await;
        let repo_id = insert_importing_repo(&pool, "resume-lock-repo").await;

        let state = test_app_state(pool.clone());
        let held = state.repo_lock.acquire(repo_id).await;
        resume_interrupted_imports(state.clone()).await;

        tokio::time::timeout(Duration::from_secs(30), async {
            while state.repo_lock.queued(repo_id).await == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the resumed import never queued for the repository lock");
        assert!(
            import_error(&pool, repo_id).await.is_none(),
            "the sync must not run while the lock is held"
        );
        assert!(is_importing(&pool, repo_id).await);

        drop(held);
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;
        assert!(
            import_error(&pool, repo_id).await.is_some(),
            "the sync ran once released"
        );
        assert!(!is_importing(&pool, repo_id).await);
    }

    /// A resumed import superseded by a newer import of the same repository
    /// while it is still syncing leaves the repository's import state to that
    /// newer import: its own failure is neither recorded nor allowed to clear
    /// `importing`, and the newer import stays registered.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn superseded_resumed_import_leaves_the_import_state_alone(pool: sqlx::PgPool) {
        let borg = FakeBorg::install(FAILING_BORG).await;
        let repo_id = insert_importing_repo(&pool, "resume-superseded-repo").await;

        let state = test_app_state(pool.clone());
        let held = state.repo_lock.acquire(repo_id).await;
        resume_interrupted_imports(state.clone()).await;
        wait_until_queued(&state.repo_lock, repo_id).await;
        let (newer_task, newer_cancel) = state.import_tasks.start(repo_id).await;

        drop(held);
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;

        assert!(borg.ran().await, "the superseded sync never ran");
        assert!(import_error(&pool, repo_id).await.is_none());
        assert!(is_importing(&pool, repo_id).await);
        assert!(state.import_tasks.is_current(repo_id, newer_task).await);
        assert!(!newer_cancel.is_cancelled());
    }

    /// A resumed import cancelled while still queued for the repository lock
    /// never runs its sync, and leaves the repository's import state to
    /// whoever cancelled it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn resumed_import_cancelled_while_queued_never_syncs(pool: sqlx::PgPool) {
        let borg = FakeBorg::install(FAILING_BORG).await;
        let repo_id = insert_importing_repo(&pool, "resume-cancelled-repo").await;

        let state = test_app_state(pool.clone());
        let held = state.repo_lock.acquire(repo_id).await;
        resume_interrupted_imports(state.clone()).await;
        wait_until_queued(&state.repo_lock, repo_id).await;
        assert!(state.import_tasks.cancel(repo_id).await);

        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(5))
            .await;
        drop(held);

        assert!(!borg.ran().await, "the cancelled import ran its sync");
        assert!(import_error(&pool, repo_id).await.is_none());
        assert!(is_importing(&pool, repo_id).await);
    }

    /// Flags, when dropped, that the work future owning it has been torn down.
    struct TornDown(std::sync::Arc<std::sync::atomic::AtomicBool>);

    impl Drop for TornDown {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Stand-in for a resumed import's sync that never finishes on its own:
    /// reports through `polled` once it has been polled, and through its
    /// [`TornDown`] once it has been dropped.
    struct PendingWork {
        polled: tokio::sync::watch::Sender<bool>,
        _torn_down: TornDown,
    }

    impl std::future::Future for PendingWork {
        type Output = ();

        fn poll(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<()> {
            self.polled.send_replace(true);
            std::task::Poll::Pending
        }
    }

    /// A [`PendingWork`], with the receiver reporting whether it has been
    /// polled and the flag reporting whether it has been torn down.
    fn pending_work() -> (
        PendingWork,
        tokio::sync::watch::Receiver<bool>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) {
        let (polled, polled_rx) = tokio::sync::watch::channel(false);
        let torn_down = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let work = PendingWork {
            polled,
            _torn_down: TornDown(std::sync::Arc::clone(&torn_down)),
        };
        (work, polled_rx, torn_down)
    }

    async fn wait_until_queued(repo_lock: &server::RepoLock, repo_id: i64) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while repo_lock.queued(repo_id).await == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("nothing queued for the repository lock");
    }

    /// Cancelling a resumed import mid-sync must not hand the repository lock
    /// to an indexing run or eviction queued behind it while the sync is still
    /// in flight: the waiter only gets the lock once the sync future is gone.
    #[tokio::test]
    async fn cancelled_locked_work_holds_the_lock_until_torn_down() {
        let repo_lock = server::RepoLock::default();
        let cancel = tokio_util::sync::CancellationToken::new();
        let (work, mut polled, torn_down) = pending_work();

        let runner = tokio::spawn({
            let repo_lock = repo_lock.clone();
            let cancel = cancel.clone();
            async move { run_locked_until_cancelled(&repo_lock, 1, &cancel, work).await }
        });
        polled.wait_for(|polled| *polled).await.unwrap();

        let waiter = tokio::spawn({
            let repo_lock = repo_lock.clone();
            let torn_down = std::sync::Arc::clone(&torn_down);
            async move {
                let _guard = repo_lock.acquire(1).await;
                torn_down.load(std::sync::atomic::Ordering::SeqCst)
            }
        });
        wait_until_queued(&repo_lock, 1).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished(), "the waiter ran alongside the work");

        cancel.cancel();
        assert!(!runner.await.unwrap(), "cancelled work reported completion");
        assert!(
            waiter.await.unwrap(),
            "the waiter got the lock before the cancelled work was torn down"
        );
    }

    /// A cancellation that lands while the resumed import is still queued for
    /// the lock leaves without ever running the sync.
    #[tokio::test]
    async fn cancelled_while_queued_never_runs_the_work() {
        let repo_lock = server::RepoLock::default();
        let cancel = tokio_util::sync::CancellationToken::new();
        let (work, polled, torn_down) = pending_work();
        let held = repo_lock.acquire(1).await;

        let runner = tokio::spawn({
            let repo_lock = repo_lock.clone();
            let cancel = cancel.clone();
            async move { run_locked_until_cancelled(&repo_lock, 1, &cancel, work).await }
        });
        wait_until_queued(&repo_lock, 1).await;

        cancel.cancel();
        assert!(!runner.await.unwrap());
        assert!(!*polled.borrow(), "the work ran despite the cancellation");
        assert!(torn_down.load(std::sync::atomic::Ordering::SeqCst));
        drop(held);
    }

    /// Uncancelled work runs to completion with the lock held, and releases it
    /// afterwards.
    #[tokio::test]
    async fn uncancelled_locked_work_runs_to_completion() {
        let repo_lock = server::RepoLock::default();
        let cancel = tokio_util::sync::CancellationToken::new();
        let completed = run_locked_until_cancelled(&repo_lock, 1, &cancel, async {
            let contender =
                tokio::time::timeout(Duration::from_millis(20), repo_lock.acquire(1)).await;
            assert!(contender.is_err(), "the lock was not held during the work");
        })
        .await;
        assert!(completed);
        tokio::time::timeout(Duration::from_secs(5), repo_lock.acquire(1))
            .await
            .expect("the lock was not released after the work");
    }

    const UNREACHABLE_DB_URL: &str = "postgres://assimilate@127.0.0.1:1/assimilate";

    /// Nothing listens on port 1, so every attempt fails fast: the retry loop
    /// must give up after `max_attempts` and surface the connection error
    /// instead of panicking, having slept between attempts.
    #[tokio::test]
    async fn connect_with_retry_returns_error_after_max_attempts() {
        let retry = DbConnectRetry {
            max_attempts: 3,
            retry_interval: Duration::from_millis(50),
            acquire_timeout: Duration::from_millis(100),
        };
        let started = std::time::Instant::now();

        let result = connect_with_retry(UNREACHABLE_DB_URL, 1, retry).await;

        assert!(matches!(result, Err(StartupError::Database(_))));
        assert!(started.elapsed() >= retry.retry_interval.saturating_mul(2));
    }

    #[tokio::test]
    async fn connect_with_retry_with_zero_attempts_still_tries_once() {
        let retry = DbConnectRetry {
            max_attempts: 0,
            retry_interval: Duration::from_secs(30),
            acquire_timeout: Duration::from_millis(100),
        };

        let result = connect_with_retry(UNREACHABLE_DB_URL, 1, retry).await;

        assert!(matches!(result, Err(StartupError::Database(_))));
    }

    fn derive(secret: &[u8]) -> [u8; 32] {
        shared::crypto::derive_key(secret).unwrap()
    }

    async fn insert_repo_with_passphrase(pool: &PgPool, name: &str, passphrase: &[u8]) -> i64 {
        db::insert_repo(
            pool,
            &db::InsertRepoParams {
                name,
                repo_path: "/backup/rotated",
                ssh_user: "borg",
                ssh_host: "storage.local",
                ssh_port: 22,
                passphrase_encrypted: passphrase,
                compression: "lz4",
                encryption: "repokey",
                owner_id: None,
                sync_schedule: None,
            },
        )
        .await
        .unwrap()
        .id
    }

    fn channel_key(secret: &[u8]) -> shared::agent_channel::ChannelPrivateKey {
        shared::agent_channel::ChannelPrivateKey::derive(secret).unwrap()
    }

    #[test]
    fn no_previous_secret_means_no_rotation() {
        let previous = PreviousSecretKeys::derive(None, &derive(b"current")).unwrap();
        assert!(previous.is_none());
    }

    #[test]
    fn a_previous_secret_equal_to_the_current_one_is_ignored() {
        let previous = PreviousSecretKeys::derive(Some("current"), &derive(b"current")).unwrap();
        assert!(previous.is_none());
    }

    #[test]
    fn a_previous_secret_derives_both_of_its_keys() {
        let previous = PreviousSecretKeys::derive(Some("old"), &derive(b"current"))
            .unwrap()
            .unwrap();
        assert_eq!(previous.encryption_key, derive(b"old"));
        assert_eq!(
            previous.channel_key.public_key().unwrap(),
            channel_key(b"old").public_key().unwrap()
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn without_a_previous_secret_only_the_current_channel_key_is_held(pool: sqlx::PgPool) {
        let keys = rotate_secret_key(&pool, derive(b"current"), channel_key(b"current"), None)
            .await
            .unwrap();
        assert!(keys.previous().is_none());
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_rotation_re_encrypts_and_keeps_the_previous_channel_key(pool: sqlx::PgPool) {
        let stored = shared::crypto::encrypt_passphrase("repo-pass", &derive(b"old")).unwrap();
        let repo_id = insert_repo_with_passphrase(&pool, "rotated-at-startup", &stored).await;
        let previous = PreviousSecretKeys::derive(Some("old"), &derive(b"current")).unwrap();

        let keys = rotate_secret_key(&pool, derive(b"current"), channel_key(b"current"), previous)
            .await
            .unwrap();

        assert_eq!(
            keys.previous().unwrap().public_key().unwrap(),
            channel_key(b"old").public_key().unwrap()
        );
        let stored = sqlx::query_scalar!(
            "SELECT passphrase_encrypted FROM repos WHERE id = $1",
            repo_id
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            shared::crypto::decrypt_passphrase(&stored, &derive(b"current")).unwrap(),
            "repo-pass"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_failed_rotation_stops_startup(pool: sqlx::PgPool) {
        let foreign = shared::crypto::encrypt_passphrase("x", &derive(b"stranger")).unwrap();
        insert_repo_with_passphrase(&pool, "unrotatable", &foreign).await;
        let previous = PreviousSecretKeys::derive(Some("old"), &derive(b"current")).unwrap();

        let result =
            rotate_secret_key(&pool, derive(b"current"), channel_key(b"current"), previous).await;

        assert!(matches!(result, Err(StartupError::SecretRotation(_))));
    }

    /// Startup loads the pins and warns of an agent that is started over SSH
    /// but has none, in the Activity Log.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn loading_pinned_host_keys_warns_of_an_unpinned_agent_host(pool: sqlx::PgPool) {
        let agent = server::db::insert_agent(&pool, "startup-unpinned", None, "hash", None, None)
            .await
            .unwrap();
        server::db::update_agent_process(
            &pool,
            agent.id,
            server::db::AgentProcessPatch {
                start_agent_enabled: true,
                stop_agent_after_backup: false,
                ssh_host: Some("startup-unpinned.lan"),
                ssh_port: 22,
                agent_service_name: "assimilate-agent",
            },
        )
        .await
        .unwrap();

        load_pinned_host_keys(&pool).await.unwrap();

        let events = server::db::get_system_events(
            &pool,
            10,
            shared::types::AcknowledgedFilter::All,
            server::db::SystemEventScope::default(),
        )
        .await
        .unwrap();
        assert_eq!(events.len(), 1);
        let event = events.first().unwrap();
        assert_eq!(
            event.event_type,
            shared::types::SystemEventType::SshHostKeyUnpinned
        );
        assert_eq!(event.hostname.as_deref(), Some("startup-unpinned"));
    }
}
