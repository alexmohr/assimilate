// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Run with: `DATABASE_URL=postgres://... cargo test -p server --test integration -- --ignored`

use std::{os::unix::fs::PermissionsExt, sync::OnceLock};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
    routing::{delete, get, post, put},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use server::{
    api::tokens::hash_token,
    archive_index::codec::{self, DirEntry},
};
use shared::time::Timestamp;
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::sync::Mutex;
use tower::{Service, ServiceExt};

const TEST_SESSION_ID: &str = "test-integration-session-id-00000000";
static BORG_BINARY_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

/// Points `BORG_BINARY` at a fake borg script while it lives and puts the
/// previous value back on drop. Hold `borg_binary_lock` for as long as it lives.
struct BorgBinaryGuard {
    previous: Option<String>,
}

#[cfg(test)]
impl BorgBinaryGuard {
    /// Writes `script` as an executable `borg` into `dir` and points `BORG_BINARY` at it.
    async fn install(dir: &std::path::Path, script: &str) -> Self {
        let borg_path = dir.join("borg");
        tokio::fs::write(&borg_path, script).await.unwrap();
        tokio::fs::set_permissions(&borg_path, std::fs::Permissions::from_mode(0o755))
            .await
            .unwrap();
        let previous = std::env::var("BORG_BINARY").ok();
        // SAFETY: tests serialize BORG_BINARY changes with borg_binary_lock.
        unsafe { std::env::set_var("BORG_BINARY", &borg_path) };
        Self { previous }
    }
}

impl Drop for BorgBinaryGuard {
    fn drop(&mut self) {
        match self.previous.take() {
            // SAFETY: tests serialize BORG_BINARY changes with borg_binary_lock.
            Some(previous) => unsafe { std::env::set_var("BORG_BINARY", previous) },
            // SAFETY: tests serialize BORG_BINARY changes with borg_binary_lock.
            None => unsafe { std::env::remove_var("BORG_BINARY") },
        }
    }
}

/// [`BorgBinaryGuard::install`]s `script` into a fresh temp dir, which the caller keeps alive.
#[cfg(test)]
async fn install_borg_script(script: &str) -> (TempDir, BorgBinaryGuard) {
    let tempdir = tempfile::tempdir().unwrap();
    let guard = BorgBinaryGuard::install(tempdir.path(), script).await;
    (tempdir, guard)
}

/// Sets one of the `FAKE_BORG_*` switches of the fake borg [`install_fake_borg`]
/// put in `dir`. The switch is a file in `dir` rather than a variable of the
/// test's environment, which the server does not pass on to borg; it goes
/// with the fake borg's directory.
#[cfg(test)]
async fn set_fake_borg_switch(dir: &std::path::Path, name: &str, value: &str) {
    tokio::fs::write(
        dir.join(format!("{name}.switch")),
        format!("{name}={value}\n"),
    )
    .await
    .unwrap();
}

#[cfg(test)]
async fn oneshot(app: &mut Router, req: Request<Body>) -> axum::response::Response {
    ServiceExt::<Request<Body>>::ready(app)
        .await
        .unwrap()
        .call(req)
        .await
        .unwrap()
}

/// Build a JSON POST request with a `ConnectInfo<SocketAddr>` extension
/// pre-inserted, needed by any handler (e.g. `totp_verify_login`,
/// `totp_recovery`) that resolves the caller's IP for rate limiting /
/// brute-force tracking. `oneshot()` calls the router directly, bypassing
/// the `into_make_service_with_connect_info` wrapper that normally
/// supplies this extension.
#[cfg(test)]
fn json_post_request_with_connect_info(uri: &str, body: &Value) -> Request<Body> {
    let mut req = Request::builder()
        .uri(uri)
        .method("POST")
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_string(body).unwrap()))
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            "127.0.0.1:54321".parse().unwrap(),
        ));
    req
}

/// [`json_post_request_with_connect_info`], sent as the session `session_id`.
#[cfg(test)]
fn session_post_request_with_connect_info(
    uri: &str,
    body: &Value,
    session_id: &str,
) -> Request<Body> {
    let mut req = json_post_request_with_connect_info(uri, body);
    req.headers_mut()
        .insert("cookie", format!("session={session_id}").parse().unwrap());
    req
}

#[cfg(test)]
async fn body_json(response: axum::response::Response) -> Value {
    let body = response.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&body).unwrap()
}

#[cfg(test)]
fn build_test_state(pool: PgPool) -> server::AppState {
    let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();
    let ui_broadcast = server::ws::ui_broadcast::UiBroadcast::new();
    let server_addr: std::net::SocketAddr = "127.0.0.1:8080".parse().unwrap();
    let tunnel_manager =
        server::tunnel::TunnelManager::new(pool.clone(), ui_broadcast.clone(), server_addr);
    server::AppState {
        pool: pool.clone(),
        encryption_key,
        secret_key: server::secret_key::SecretKey::new("0123456789abcdef".repeat(4)).unwrap(),
        server_backup: server::server_backup::RunSlot::default(),
        channel_keys: std::sync::Arc::new(
            shared::agent_channel::ChannelPrivateKey::derive(b"test-secret-key-for-integration")
                .unwrap()
                .into(),
        ),
        registry: server::ws::registry::AgentRegistry::new(),
        ui_broadcast,
        tunnel_manager,
        log_buffer: server::log_buffer::LogBuffer::default(),
        notification_service: server::notifications::NotificationService::new(pool, encryption_key),
        pending_dryruns: server::new_pending_map(),
        pending_vm_scans: server::new_pending_map(),
        pending_database_scans: server::new_pending_map(),
        pending_vm_builds: server::new_pending_map(),
        pending_vm_stages: server::new_pending_map(),
        pending_migrations: server::new_pending_map(),
        pending_deletes: server::new_pending_map(),
        pending_live_reads: server::new_pending_map(),
        pending_restore_tests: server::new_pending_map(),
        completion_bus: server::ws::completion_bus::CompletionBus::new(),
        repo_op_tracker: server::repo_op_tracker::RepoOpTracker::default(),
        background_task_tracker: server::background_tasks::BackgroundTaskTracker::default(),
        repo_lock: server::RepoLock::default(),
        archive_reads: server::archive_reads::ArchiveReads::default(),
        in_flight_schedules: server::scheduler::InFlightSchedules::default(),
        import_tasks: server::ImportTaskRegistry::default(),
        session_idle_timeout_minutes: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(480)),
        shutdown_token: tokio_util::sync::CancellationToken::new(),
        client_ip_resolver: server::client_ip::ClientIpResolver::new(),
        ui_origins: server::ws::ui_origin::UiOriginPolicy::default(),
        task_registry: shared::task_registry::TaskRegistry::default(),

        user_rate_limiter: server::rate_limit::UserRateLimiter::new(
            60,
            std::time::Duration::from_mins(1),
        ),
        agent_auth_failures: server::ws::pre_auth::agent_auth_failure_limiter(),
        refusal_reports: server::ws::ssh_relay::RefusalReports::default(),
        power_sessions: server::power::PowerSessionTracker::default(),
        deployment_mode: shared::types::DeploymentMode::default(),
        cookie_security: server::cookies::CookieSecurity::default(),
        private_endpoints: server::private_endpoints::PrivateEndpoints::default(),
        metrics: server::metrics::MetricsState::default(),
        deploy_jobs: server::deploy_jobs::DeployJobs::default(),
        pending_agent_updates: server::new_pending_map(),
        upgrade_rollouts: server::upgrade_rollout::UpgradeRollouts::default(),
    }
}

#[cfg(test)]
fn test_app_core_routes() -> Router<server::AppState> {
    Router::new()
        // The VM endpoints go through the same router the binary builds, so
        // the auth extractors, the hostname lookup and the JSON shapes are
        // exercised rather than assumed. The agent-side staging logic has its
        // own doubles; none of that covers this plumbing.
        .route(
            "/api/agents/{hostname}/databases",
            get(server::api::databases::get_agent_databases),
        )
        .route(
            "/api/agents/{hostname}/databases/scan",
            post(server::api::databases::scan_agent_databases),
        )
        .route(
            "/api/agents/{hostname}/databases/sources",
            put(server::api::databases::update_agent_database_source),
        )
        .route(
            "/api/agents/{hostname}/database-backup",
            put(server::api::databases::update_agent_database_backup),
        )
        .route(
            "/api/agents/{hostname}/vms",
            get(server::api::vms::get_agent_vms),
        )
        .route(
            "/api/agents/{hostname}/vms/scan",
            post(server::api::vms::scan_agent_vms),
        )
        .route(
            "/api/agents/{hostname}/vms/{name}",
            put(server::api::vms::update_agent_vm),
        )
        .route(
            "/api/agents/{hostname}/vms/{name}/snapshot",
            post(server::api::vms::snapshot_agent_vm),
        )
        .route(
            "/api/agents/{hostname}/vm-snapshot",
            put(server::api::vms::update_agent_vm_snapshot),
        )
        .route("/api/health", get(server::api::health::health))
        .route("/api/system/mode", get(server::api::health::system_mode))
        .route("/api/auth/login", post(server::api::auth::login))
        .route("/api/auth/logout", post(server::api::auth::logout))
        .route("/api/auth/me", get(server::api::auth::me))
        .route(
            "/api/auth/refresh",
            post(server::api::auth::refresh_session),
        )
        .route(
            "/api/auth/totp/verify-login",
            post(server::api::totp::totp_verify_login),
        )
        .route(
            "/api/auth/totp/disable",
            post(server::api::totp::totp_disable),
        )
        .route(
            "/api/auth/totp/recovery",
            post(server::api::totp::totp_recovery),
        )
        .route("/api/auth/sessions", get(server::api::auth::list_sessions))
        .route(
            "/api/auth/sessions/{session_id}",
            delete(server::api::auth::revoke_session),
        )
        .route(
            "/api/users",
            get(server::api::users::list_users).post(server::api::users::create_user),
        )
        .route("/api/users/{id}", delete(server::api::users::delete_user))
        .route(
            "/api/agents",
            get(server::api::agents::list_agents).post(server::api::agents::create_agent),
        )
        .route(
            "/api/agents/{hostname}",
            get(server::api::agents::get_agent)
                .put(server::api::agents::update_agent)
                .delete(server::api::agents::delete_agent),
        )
        .route(
            "/api/agents/{hostname}/reports",
            get(server::api::reports::list_reports),
        )
        .route(
            "/api/agents/{hostname}/process",
            put(server::api::agents::update_agent_process),
        )
        .route(
            "/api/agents/{hostname}/reports/failed",
            delete(server::api::reports::delete_failed_reports),
        )
        .route(
            "/api/agents/{hostname}/reports/failed/count",
            get(server::api::reports::count_failed_reports),
        )
        .route(
            "/api/agents/{hostname}/repos/{repo_id}/cancel-backup",
            post(server::api::agents::cancel_agent_backup),
        )
}

fn test_app_dependency_host_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/dependency-hosts",
            get(server::api::dependency_hosts::list_dependency_hosts)
                .post(server::api::dependency_hosts::create_dependency_host),
        )
        .route(
            "/api/dependency-hosts/test",
            post(server::api::dependency_hosts::test_dependency_address),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}",
            get(server::api::dependency_hosts::get_dependency_host)
                .put(server::api::dependency_hosts::update_dependency_host)
                .delete(server::api::dependency_hosts::delete_dependency_host),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}/machine",
            put(server::api::dependency_hosts::update_dependency_host_machine),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}/test",
            post(server::api::dependency_hosts::test_dependency_host),
        )
        .route(
            "/api/dependency-hosts/{dependency_host_id}/usage",
            get(server::api::dependency_hosts::list_dependency_host_usage),
        )
        .route(
            "/api/schedules/{id}/dependencies",
            get(server::api::dependency_hosts::get_schedule_dependencies)
                .put(server::api::dependency_hosts::update_schedule_dependencies),
        )
        .route(
            "/api/agents/{hostname}/dependencies",
            get(server::api::dependency_hosts::get_agent_dependencies)
                .put(server::api::dependency_hosts::update_agent_dependencies),
        )
        .route(
            "/api/machines/{machine_id}",
            get(server::api::machines::get_machine),
        )
        .route(
            "/api/machines/{machine_id}/power",
            put(server::api::machines::update_machine_power),
        )
        .route(
            "/api/machines/{machine_id}/availability",
            put(server::api::machines::update_machine_availability),
        )
        .route(
            "/api/machines/{machine_id}/location",
            put(server::api::machines::update_machine_location),
        )
        .route(
            "/api/locations",
            get(server::api::locations::list_locations)
                .post(server::api::locations::create_location),
        )
        .route(
            "/api/locations/{location_id}",
            put(server::api::locations::rename_location)
                .delete(server::api::locations::delete_location),
        )
        .route(
            "/api/machines/{machine_id}/check",
            post(server::api::machines::check_machine_now),
        )
        .route(
            "/api/schedules/{id}/machines",
            get(server::api::machines::get_schedule_machines)
                .put(server::api::machines::update_schedule_machines),
        )
}

#[cfg(test)]
fn test_app_repo_host_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/repo-hosts",
            get(server::api::repo_hosts::list_repo_hosts),
        )
        .route(
            "/api/repo-hosts/providers",
            get(server::api::repo_hosts::list_host_providers),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}",
            get(server::api::repo_hosts::get_repo_host)
                .put(server::api::repo_hosts::update_repo_host)
                .delete(server::api::repo_hosts::delete_repo_host),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}/dependencies",
            get(server::api::repo_hosts::get_repo_host_dependencies)
                .put(server::api::repo_hosts::update_repo_host_dependencies),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}/ssh-host-key/scan",
            post(server::api::repo_hosts::scan_repo_host_key),
        )
        .route(
            "/api/repo-hosts/{repo_host_id}/ssh-host-key",
            post(server::api::repo_hosts::accept_repo_host_key),
        )
        .route(
            "/api/server-quotas",
            get(server::api::server_quotas::list_server_quotas),
        )
        .route(
            "/api/server-quotas/{ssh_host}",
            put(server::api::server_quotas::upsert_server_quota)
                .delete(server::api::server_quotas::delete_server_quota),
        )
}

#[cfg(test)]
fn test_app_repo_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/repos",
            get(server::api::repos::list_repos).post(server::api::repos::create_repo),
        )
        .route(
            "/api/repos/stats",
            get(server::api::repos::list_repos_with_stats),
        )
        .route(
            "/api/repos/{repo_id}/quota",
            get(server::api::quota::get_quota).put(server::api::quota::upsert_quota),
        )
        .route(
            "/api/repos/{repo_id}",
            get(server::api::repos::get_repo)
                .put(server::api::repos::update_repo)
                .delete(server::api::repos::delete_repo),
        )
        .route(
            "/api/repos/{repo_id}/archives",
            get(server::api::archives::list_archives),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}",
            delete(server::api::archives::delete_archive),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/contents",
            get(server::api::archives::list_contents),
        )
        .route(
            "/api/repos/{repo_id}/search",
            get(server::api::search::cross_archive_search),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/search",
            get(server::api::search::search_archive),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/index-status",
            get(server::api::archives::get_archive_index_status),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/tags",
            get(server::api::tags::list_archive_tags).post(server::api::tags::add_archive_tag),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/tags/{tag}",
            delete(server::api::tags::remove_archive_tag),
        )
        .route(
            "/api/repos/{repo_id}/sync",
            post(server::api::repos::sync_repo),
        )
        .route(
            "/api/repos/{repo_id}/reset-import",
            post(server::api::repos::reset_import),
        )
        .route(
            "/api/repos/{repo_id}/schedules",
            get(server::api::repos::list_schedules_for_repo),
        )
        .route(
            "/api/excludes",
            get(server::api::excludes::get_excludes).put(server::api::excludes::set_excludes),
        )
        .route(
            "/api/config/export",
            get(server::api::config_io::export_config),
        )
        .route(
            "/api/config/import",
            post(server::api::config_io::import_config),
        )
}

#[cfg(test)]
fn test_app_schedule_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/schedules",
            get(server::api::schedules::list_schedules)
                .post(server::api::schedules::create_schedule),
        )
        .route(
            "/api/schedules/{id}",
            get(server::api::schedules::get_schedule)
                .put(server::api::schedules::update_schedule)
                .delete(server::api::schedules::delete_schedule),
        )
        .route(
            "/api/schedules/{id}/reports",
            get(server::api::schedules::list_schedule_reports),
        )
        .route(
            "/api/schedules/{id}/reports/failed",
            delete(server::api::schedules::delete_failed_schedule_reports),
        )
        .route(
            "/api/schedules/{id}/reports/failed/count",
            get(server::api::schedules::count_failed_schedule_reports),
        )
        .route(
            "/api/schedules/{id}/sources",
            get(server::api::schedules::list_schedule_backup_sources),
        )
        .route(
            "/api/schedules/{id}/targets",
            get(server::api::schedules::list_schedule_targets),
        )
        .route(
            "/api/schedules/{id}/repos",
            get(server::api::schedules::list_schedule_repos),
        )
        .route(
            "/api/schedules/{id}/catch-up",
            get(server::api::schedules::list_schedule_catch_up_sources),
        )
        .route(
            "/api/schedules/{id}/run",
            post(server::api::schedules::run_schedule_now),
        )
        .route(
            "/api/schedules/{id}/cancel",
            post(server::api::schedules::cancel_running_backup),
        )
}

#[cfg(test)]
fn test_app_password_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/auth/change-password",
            post(server::api::auth::change_password),
        )
        .route(
            "/api/users/{id}/password",
            put(server::api::users::update_password),
        )
        .route(
            "/api/groups/{group_id}/permissions",
            get(server::api::group_grants::list_for_group),
        )
        .route(
            "/api/groups/{group_id}/permissions/{repo_id}",
            put(server::api::group_grants::set_for_group),
        )
}

#[cfg(test)]
fn test_app_stats_and_notification_routes() -> Router<server::AppState> {
    Router::new()
        .route("/api/stats/storage", get(server::api::stats::storage))
        .route("/api/stats/activity", get(server::api::stats::activity))
        .route(
            "/api/stats/dashboard-overview",
            get(server::api::stats::dashboard_overview),
        )
        .route("/api/stats/health", get(server::api::stats::health))
        .route("/api/stats/summary", get(server::api::stats::summary))
        .route(
            "/api/stats/storage-breakdown",
            get(server::api::stats::storage_breakdown),
        )
        .route(
            "/api/stats/activity/{id}/acknowledge",
            post(server::api::stats::acknowledge_activity_entry)
                .delete(server::api::stats::unacknowledge_activity_entry),
        )
        .route(
            "/api/stats/activity/acknowledge-all",
            post(server::api::stats::acknowledge_all_activity),
        )
        .route(
            "/api/stats/activity/outstanding",
            get(server::api::stats::outstanding_acknowledgements),
        )
        .route(
            "/api/stats/system-events",
            get(server::api::stats::system_events),
        )
        .route(
            "/api/stats/system-events/{id}/acknowledge",
            post(server::api::stats::acknowledge_system_event)
                .delete(server::api::stats::unacknowledge_system_event),
        )
        .route("/api/stats/calendar", get(server::api::stats::calendar))
        .route("/api/stats/trends", get(server::api::stats::trends))
        .route(
            "/api/stats/storage-trends",
            get(server::api::stats::storage_trends),
        )
        .route(
            "/api/stats/storage-trends/by-repo",
            get(server::api::stats::storage_trends_by_repo),
        )
        .route("/api/audit-log", get(server::api::audit::list_audit_log))
        .route(
            "/api/auth/preferences",
            get(server::api::auth::get_preferences).put(server::api::auth::update_preferences),
        )
        .route("/api/logs", get(server::api::logs::get_logs))
        .route(
            "/api/runs/{run_id}/events",
            get(server::api::reports::list_run_events),
        )
        .route(
            "/api/notifications/channels",
            get(server::api::notifications::list_channels)
                .post(server::api::notifications::create_channel),
        )
        .route(
            "/api/notifications/channels/{id}",
            put(server::api::notifications::update_channel)
                .delete(server::api::notifications::delete_channel),
        )
        .route(
            "/api/notifications/channels/{id}/test",
            post(server::api::notifications::test_channel),
        )
        .merge(summary_report_routes())
        .route(
            "/api/notifications/validate-smtp",
            post(server::api::notifications::validate_smtp),
        )
        .route(
            "/api/notifications/rules",
            get(server::api::notifications::list_rules)
                .post(server::api::notifications::create_rule),
        )
        .route(
            "/api/notifications/rules/{id}",
            delete(server::api::notifications::delete_rule),
        )
        .route(
            "/api/notifications/deliveries",
            get(server::api::notifications::list_deliveries),
        )
        .merge(tunnel_routes())
        .route(
            "/api/system/settings",
            get(server::api::system::get_settings).put(server::api::system::update_settings),
        )
}

#[cfg(test)]
fn summary_report_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/notifications/channels/{id}/report",
            put(server::api::notifications::update_report),
        )
        .route(
            "/api/notifications/channels/{id}/report/preview",
            get(server::api::notifications::preview_report),
        )
        .route(
            "/api/notifications/channels/{id}/report/send",
            post(server::api::notifications::send_report),
        )
}

#[cfg(test)]
fn tunnel_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/tunnels",
            get(server::api::tunnels::list_tunnels).post(server::api::tunnels::create_tunnel),
        )
        .route(
            "/api/tunnels/{id}",
            get(server::api::tunnels::get_tunnel)
                .put(server::api::tunnels::update_tunnel)
                .delete(server::api::tunnels::delete_tunnel),
        )
        .route(
            "/api/tunnels/{id}/ssh-host-key/scan",
            post(server::api::tunnels::scan_tunnel_host_key),
        )
        .route(
            "/api/tunnels/{id}/ssh-host-key",
            post(server::api::tunnels::accept_tunnel_host_key),
        )
}

#[cfg(test)]
fn build_test_app(pool: PgPool) -> Router {
    build_test_app_with_state(pool).0
}

/// Like [`build_test_app`], but also hands back the [`server::AppState`] so a test
/// can wait on `background_task_tracker.any_active()` after a request that fires a
/// fire-and-forget background task (e.g. archive-stat enrichment after a sync).
#[cfg(test)]
fn build_test_app_with_state(pool: PgPool) -> (Router, server::AppState) {
    build_test_app_with_idle_timeout(pool, 480)
}

/// Build a test app with a custom session idle timeout (in minutes).
#[cfg(test)]
fn build_test_app_with_idle_timeout(
    pool: PgPool,
    idle_timeout_minutes: i64,
) -> (Router, server::AppState) {
    let state = build_test_state(pool);
    state
        .session_idle_timeout_minutes
        .store(idle_timeout_minutes, std::sync::atomic::Ordering::Relaxed);

    let router = Router::new()
        .merge(test_app_core_routes())
        .merge(test_app_metrics_routes())
        .merge(test_app_repo_routes())
        .merge(test_app_schedule_routes())
        .merge(test_app_password_routes())
        .merge(test_app_repo_host_routes())
        .merge(test_app_dependency_host_routes())
        .merge(test_app_stats_and_notification_routes())
        .merge(test_app_text_limit_routes())
        .merge(test_app_append_only_routes())
        .merge(test_app_borg_console_routes())
        .merge(test_app_server_ssh_key_routes())
        .merge(test_app_job_routes())
        .with_state(state.clone());
    (router, state)
}

/// The server's own SSH key pair.
#[cfg(test)]
fn test_app_server_ssh_key_routes() -> Router<server::AppState> {
    Router::new()
        .route(
            "/api/system/ssh-public-key",
            get(server::api::system::ssh_public_key),
        )
        .route(
            "/api/system/ssh-regenerate-key",
            post(server::api::system::ssh_regenerate_key),
        )
        .route(
            "/api/system/ssh-regenerate-admin-key",
            post(server::api::system::ssh_regenerate_admin_key),
        )
}

/// The job queue.
#[cfg(test)]
fn test_app_job_routes() -> Router<server::AppState> {
    Router::new()
        .route("/api/jobs", get(server::api::jobs::list_jobs))
        .route("/api/jobs/{id}/cancel", post(server::api::jobs::cancel_job))
}

/// A repository's Borg console.
#[cfg(test)]
fn test_app_borg_console_routes() -> Router<server::AppState> {
    Router::new().route(
        "/api/repos/{repo_id}/exec",
        post(server::api::repos::exec_borg),
    )
}

/// Append-only repositories' settings, maintenance and queued deletions.
#[cfg(test)]
fn test_app_append_only_routes() -> Router<server::AppState> {
    use server::api::append_only as ao;
    Router::new()
        .route(
            "/api/repos/{repo_id}/append-only",
            get(ao::get_append_only).put(ao::set_append_only),
        )
        .route(
            "/api/repos/{repo_id}/append-only/check",
            post(ao::check_append_only),
        )
        .route(
            "/api/repos/{repo_id}/append-only/reapply",
            post(ao::reapply_append_only),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance",
            put(ao::update_maintenance),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance/snapshot",
            put(ao::snapshot::set_maintenance_snapshot).post(ao::snapshot::take_snapshot_now),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance/run",
            post(ao::run_maintenance),
        )
        .route(
            "/api/repos/{repo_id}/append-only/maintenance/resume",
            post(ao::resume_maintenance),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes/plan",
            post(ao::undo::plan_undo_deletes),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes",
            post(ao::undo::undo_deletes),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes/put-back",
            post(ao::undo::put_back_undone_deletes),
        )
        .route(
            "/api/repos/{repo_id}/append-only/undo-deletes/files",
            delete(ao::undo::remove_undone_deletes),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/deletion",
            delete(ao::cancel_archive_deletion),
        )
        .route(
            "/api/repos/{repo_id}/archives/{archive_name}/deletion/now",
            post(ao::delete_archive_now),
        )
}

/// The Prometheus endpoint and its settings, mounted like the binary mounts
/// them: `/metrics` authenticates on its own.
#[cfg(test)]
fn test_app_metrics_routes() -> Router<server::AppState> {
    Router::new()
        .route("/metrics", get(server::api::metrics::scrape))
        .route(
            "/api/system/metrics",
            get(server::api::metrics::get_metrics_settings)
                .put(server::api::metrics::update_metrics_settings),
        )
}

/// Create/update endpoints only exercised by the over-length string tests.
#[cfg(test)]
fn test_app_text_limit_routes() -> Router<server::AppState> {
    Router::new()
        .route("/api/repos/init", post(server::api::repos::init_repo))
        .route(
            "/api/agents/{hostname}/hostname-patterns",
            post(server::api::agents::add_hostname_pattern),
        )
        .route(
            "/api/agents/{hostname}/merge-from/{source_id}",
            post(server::api::agents::merge_agent),
        )
        .route(
            "/api/agents/{hostname}/deploy",
            post(server::api::deploy::deploy_agent)
                .get(server::api::deploy::deploy_status)
                .delete(server::api::deploy::dismiss_deploy),
        )
        .route(
            "/api/agent-upgrades",
            post(server::api::agent_upgrades::start_rollout)
                .get(server::api::agent_upgrades::get_rollout)
                .delete(server::api::agent_upgrades::dismiss_rollout),
        )
        .route(
            "/api/agent-upgrades/stop",
            post(server::api::agent_upgrades::stop_rollout),
        )
        .route(
            "/api/agent-upgrades/hosts/{agent_id}/retry",
            post(server::api::agent_upgrades::retry_host),
        )
        .route("/api/tags", post(server::api::tags::create_tag))
        .route("/api/tokens", post(server::api::tokens::create_token))
        .route("/api/groups", post(server::api::rbac::create_group))
        .route("/api/groups/{id}", put(server::api::rbac::update_group))
        .route(
            "/api/notifications/push/subscribe",
            post(server::api::notifications::subscribe_push),
        )
        .route(
            "/api/notifications/push/unsubscribe",
            post(server::api::notifications::unsubscribe_push),
        )
        .route(
            "/api/notifications/push/subscriptions",
            get(server::api::notifications::list_push_subscriptions),
        )
}

#[cfg(test)]
async fn setup_pool() -> PgPool {
    let database_url =
        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set for integration tests");
    let pool = PgPool::connect(&database_url).await.unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    pool
}

#[cfg(test)]
async fn create_test_user_and_session(pool: &PgPool) {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('integration-admin', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') ON CONFLICT (username) DO \
         UPDATE SET username = EXCLUDED.username RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    grant_role(pool, user_id, "admin").await;

    upsert_session(pool, user_id, TEST_SESSION_ID).await;
}

/// Inserts the admin `username`, who need not change their password, and returns its id.
#[cfg(test)]
async fn insert_admin_user(pool: &PgPool, username: &str) -> i64 {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, must_change_password) VALUES ($1, \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx', false) RETURNING id",
    )
    .bind(username)
    .fetch_one(pool)
    .await
    .unwrap();
    grant_role(pool, user_id, "admin").await;
    user_id
}

/// Gives `user_id` the built-in role called `role_name`, if it doesn't have it yet.
#[cfg(test)]
async fn grant_role(pool: &PgPool, user_id: i64, role_name: &str) {
    let role_id: i64 = sqlx::query_scalar("SELECT id FROM roles WHERE name = $1")
        .bind(role_name)
        .fetch_one(pool)
        .await
        .unwrap();

    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(user_id)
        .bind(role_id)
        .execute(pool)
        .await
        .unwrap();
}

/// Inserts the session `session_id` for `user_id`, valid for the next 24 hours.
#[cfg(test)]
async fn insert_session(pool: &PgPool, user_id: i64, session_id: &str) {
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    sqlx::query("INSERT INTO sessions (id, user_id, expires_at) VALUES ($1, $2, $3)")
        .bind(hash_token(session_id))
        .bind(user_id)
        .bind(expires)
        .execute(pool)
        .await
        .unwrap();
}

/// Inserts the session `session_id` for `user_id`, last used at `last_seen_at`,
/// and returns the hash it is stored under.
#[cfg(test)]
async fn insert_session_last_seen(
    pool: &PgPool,
    user_id: i64,
    session_id: &str,
    expires_at: Timestamp,
    last_seen_at: Timestamp,
    remember_me: bool,
) -> String {
    let hashed_id = hash_token(session_id);
    sqlx::query(
        "INSERT INTO sessions (id, user_id, expires_at, last_seen_at, remember_me) VALUES ($1, \
         $2, $3, $4, $5)",
    )
    .bind(&hashed_id)
    .bind(user_id)
    .bind(expires_at)
    .bind(last_seen_at)
    .bind(remember_me)
    .execute(pool)
    .await
    .unwrap();
    hashed_id
}

/// Stores the session `session_id` for `user_id`, valid for the next 24 hours,
/// or renews it when it already exists.
#[cfg(test)]
async fn upsert_session(pool: &PgPool, user_id: i64, session_id: &str) {
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    sqlx::query(
        "INSERT INTO sessions (id, user_id, expires_at) VALUES ($1, $2, $3) ON CONFLICT (id) DO \
         UPDATE SET expires_at = EXCLUDED.expires_at",
    )
    .bind(hash_token(session_id))
    .bind(user_id)
    .bind(expires)
    .execute(pool)
    .await
    .unwrap();
}

/// A migrated database with only the integration admin and its session in it.
#[cfg(test)]
async fn setup_authed_pool() -> PgPool {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    pool
}

/// Creates the integration admin's session in `pool` and builds the test app on it.
#[cfg(test)]
async fn authed_app_on(pool: &PgPool) -> Router {
    create_test_user_and_session(pool).await;
    build_test_app(pool.clone())
}

/// The test app on a database holding only the integration admin and its session.
#[cfg(test)]
async fn authed_app() -> Router {
    authed_test_app().await.1
}

/// [`setup_authed_pool`] plus the test app built on it.
#[cfg(test)]
async fn authed_test_app() -> (PgPool, Router) {
    let pool = setup_authed_pool().await;
    let app = build_test_app(pool.clone());
    (pool, app)
}

/// [`authed_test_app`], also handing back the app's [`server::AppState`].
#[cfg(test)]
async fn authed_test_app_with_state() -> (PgPool, Router, server::AppState) {
    let pool = setup_authed_pool().await;
    let (app, state) = build_test_app_with_state(pool.clone());
    (pool, app, state)
}

#[cfg(test)]
async fn borg_binary_lock() -> tokio::sync::MutexGuard<'static, ()> {
    BORG_BINARY_LOCK.get_or_init(|| Mutex::new(())).lock().await
}

#[cfg(test)]
async fn install_fake_borg(
    list_json: &str,
    info_all_json: &str,
    info_repo_json: &str,
    repo_list_lines: &str,
    json_lines: &str,
) -> (TempDir, BorgBinaryGuard) {
    let tempdir = tempfile::tempdir().unwrap();
    // Every invoked subcommand is appended here so tests can assert which
    // borg operations actually ran (e.g. that compact follows a delete).
    let calls_log = tempdir.path().join("calls.log").display().to_string();
    // `set_fake_borg_switch` leaves its switches here.
    let switches = tempdir.path().display().to_string();
    let script = format!(
        r#"#!/bin/sh
set -eu
echo "$1" >> "{calls_log}"
for _switch in LIST DELETE COMPACT; do
  _file="{switches}/FAKE_BORG_${{_switch}}_EXIT.switch"
  if [ -f "$_file" ]; then . "$_file"; fi
done
case "$1" in
  list)
    if [ -n "${{FAKE_BORG_LIST_EXIT:-}}" ]; then
      echo "fake list failure" >&2
      exit "$FAKE_BORG_LIST_EXIT"
    fi
    case " $* " in
      *" --json-lines "*)
        for _a; do _last="$_a"; done
        case "$_last" in
          *::*) cat <<'EOF'
{json_lines}
EOF
            ;;
          *) cat <<'EOF'
{repo_list_lines}
EOF
            ;;
        esac
        ;;
      *) cat <<'EOF'
{list_json}
EOF
        ;;
    esac
    ;;
  info)
    case " $* " in
      *" --glob-archives "*) cat <<'EOF'
{info_all_json}
EOF
        ;;
      *"::"*) cat <<'EOF'
{info_all_json}
EOF
        ;;
      *) cat <<'EOF'
{info_repo_json}
EOF
        ;;
    esac
    ;;
  delete)
    if [ -n "${{FAKE_BORG_DELETE_EXIT:-}}" ]; then
      echo "fake delete failure" >&2
      exit "$FAKE_BORG_DELETE_EXIT"
    fi
    exit 0
    ;;
  compact)
    if [ -n "${{FAKE_BORG_COMPACT_EXIT:-}}" ]; then
      echo "fake compact failure" >&2
      exit "$FAKE_BORG_COMPACT_EXIT"
    fi
    exit 0
    ;;
  *)
    exit 1
    ;;
esac
"#
    );

    let guard = BorgBinaryGuard::install(tempdir.path(), &script).await;
    (tempdir, guard)
}

const EMPTY_ARCHIVE_LIST: &str = r#"{"archives": []}"#;
const EMPTY_REPO_INFO: &str = r#"{
  "cache": {
    "stats": {
      "total_size": 0,
      "total_csize": 0,
      "unique_csize": 0,
      "total_chunks": 0,
      "total_unique_chunks": 0
    }
  }
}"#;

/// Installs [`install_fake_borg`] serving a repository that holds no archives.
#[cfg(test)]
async fn install_empty_fake_borg() -> (TempDir, BorgBinaryGuard) {
    install_fake_borg(
        EMPTY_ARCHIVE_LIST,
        EMPTY_ARCHIVE_LIST,
        EMPTY_REPO_INFO,
        "",
        "",
    )
    .await
}

/// Installs a fake borg where `list` returns an empty archive set immediately
/// but `info` sleeps indefinitely. Used to reproduce the bug where
/// `refresh_repo_info_stats` had no timeout, causing repos with no archives
/// to hang forever with `importing = true`.
#[cfg(test)]
async fn install_borg_empty_list_hanging_info() -> (TempDir, BorgBinaryGuard) {
    let script = concat!(
        "#!/bin/sh\n",
        "case \"$1\" in\n",
        "  list)\n",
        "    case \" $* \" in\n",
        "      *\" --json-lines \"*) ;;\n",
        "      *) echo '{\"archives\":[]}'  ;;\n",
        "    esac;;\n",
        "  info) sleep 120;;\n",
        "  *) exit 1;;\n",
        "esac\n",
    );
    install_borg_script(script).await
}

/// Installs a fake borg whose `list` returns an empty archive list after
/// sleeping for `delay_secs`. Used to verify that the scheduler dispatches
/// repo syncs concurrently instead of sequentially.
#[cfg(test)]
async fn install_slow_borg_list(delay_secs: u64) -> (TempDir, BorgBinaryGuard) {
    let info_json = concat!(
        r#"{"cache":{"stats":{"total_size":0,"total_csize":0,"#,
        r#""unique_csize":0,"total_chunks":0,"total_unique_chunks":0}}}"#
    );
    let script = format!(
        r#"#!/bin/sh
case "$1" in
  list)
    case " $* " in
      *" --json-lines "*) sleep {delay_secs} ;;
      *) sleep {delay_secs}; echo '{{"archives":[]}}' ;;
    esac ;;
  info) echo '{info_json}' ;;
  *) exit 1 ;;
esac
"#
    );
    install_borg_script(&script).await
}

/// Installs a fake borg whose `list` hangs, to exercise the query timeout.
#[cfg(test)]
async fn install_hanging_borg() -> (TempDir, BorgBinaryGuard) {
    install_borg_script("#!/bin/sh\ncase \"$1\" in\n  list) sleep 60 ;;\n  *) exit 1 ;;\nesac\n")
        .await
}

/// Polls `install_fake_borg`'s call log until `subcommand` has been invoked
/// at least `expected` times, then returns the count actually observed.
#[cfg(test)]
async fn wait_for_calls_log_count(tempdir: &TempDir, subcommand: &str, expected: usize) -> usize {
    use tokio::time::{Duration, timeout};

    timeout(Duration::from_secs(10), async {
        loop {
            let content = tokio::fs::read_to_string(tempdir.path().join("calls.log"))
                .await
                .unwrap_or_default();
            let count = content.lines().filter(|l| *l == subcommand).count();
            if count >= expected {
                return count;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!("timed out waiting for {expected} '{subcommand}' call(s) in the fake borg log")
    })
}

#[cfg(test)]
async fn wait_for_archive_index(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> (String, Option<i64>) {
    use tokio::time::{Duration, timeout};

    timeout(Duration::from_secs(10), async move {
        loop {
            let row = sqlx::query_as::<_, (String, Option<i64>)>(
                "SELECT j.status, j.file_count FROM archive_index_jobs j JOIN archives a ON a.id \
                 = j.archive_id WHERE a.repo_id = $1 AND a.name = $2",
            )
            .bind(repo_id)
            .bind(archive_name)
            .fetch_optional(pool)
            .await
            .unwrap();

            if let Some(row) = row
                && row.0 == "done"
            {
                return row;
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap()
}

/// Poll the `importing` flag until the background sync/reset task finishes.
#[cfg(test)]
async fn wait_for_import_completion(pool: &PgPool, repo_id: i64) {
    use tokio::time::{Duration, timeout};

    timeout(Duration::from_secs(30), async move {
        loop {
            let importing: bool =
                sqlx::query_scalar("SELECT importing FROM repo_import_state WHERE repo_id = $1")
                    .bind(repo_id)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            if !importing {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("import did not complete within 30 seconds");
}

#[cfg(test)]
async fn clean_tables(pool: &PgPool) {
    sqlx::query(
        "TRUNCATE TABLE audit_log, login_attempts, system_events, system_settings, server_quotas, \
         notification_deliveries, notification_rules, ssh_tunnels, agent_hostname_patterns, \
         agent_tags, schedule_targets, per_agent_excludes, per_agent_includes, \
         per_agent_commands, per_agent_file_change_patterns, archive_dirs, archive_tags, \
         archive_index_jobs, archive_paths, archives, backup_sources, backup_run_events, \
         backup_reports, canary_results, repo_tags, repo_stats, repo_import_state, repo_last_op, \
         repo_quotas, repo_relocation_pending_hosts, schedules, dismissed_dashboard_findings, \
         push_subscriptions, api_tokens, sessions, user_roles, user_groups, repo_permissions, \
         totp_attempts, users, groups, tags, repos, repo_hosts, agents, notification_channels, \
         dependency_hosts, machines CASCADE",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE excludes_global_config SET raw_text = ''")
        .execute(pool)
        .await
        .unwrap();
    reset_system_settings(pool).await;
}

/// Restores `system_settings` to the state a freshly migrated database has.
///
/// These tests share one database, and unlike the other tables `system_settings`
/// was never reset between them, so any test that writes a setting silently
/// changed the behaviour of every test that ran afterwards. That is not
/// hypothetical: the settings partial-update test persists
/// `borg_query_timeout_secs = 120`, which the borg-hang tests (back when they
/// set their 1 s timeout through an environment variable the setting
/// outranked) silently picked up, and blew past their own wait. CI hid it by starting from an
/// empty database every run; running the suite twice against one database, as one
/// does locally, reproduced it every time.
///
/// Only `retention_days` and `session_idle_timeout_minutes` are seeded by
/// migrations (`0001_schema.sql` and `20260707163000_account_security.sql`), so
/// clearing the table and re-inserting those two reproduces a fresh database
/// exactly.
#[cfg(test)]
async fn reset_system_settings(pool: &PgPool) {
    sqlx::query("DELETE FROM system_settings")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO system_settings (key, value) VALUES ('retention_days', '7'), \
         ('session_idle_timeout_minutes', '480')",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Inserts a repo directly into DB, bypassing the API (which requires SSH connectivity).
/// Records a backup by `agent_id` to `repo_id` that finished with `status`.
#[cfg(test)]
async fn insert_finished_report(pool: &PgPool, agent_id: i64, repo_id: i64, status: &str) {
    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, matched) \
         VALUES ($1, $2, NOW(), NOW(), $3, true)",
    )
    .bind(agent_id)
    .bind(repo_id)
    .bind(status)
    .execute(pool)
    .await
    .unwrap();
}

/// Records a failed backup by `agent_id` to `repo_id`, and returns its id.
#[cfg(test)]
async fn insert_failed_report(pool: &PgPool, agent_id: i64, repo_id: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, matched) \
         VALUES ($1, $2, NOW(), NOW(), 'failed', true) RETURNING id",
    )
    .bind(agent_id)
    .bind(repo_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Records a backup by `agent_id` to `repo_id` that is still running, and returns its id.
#[cfg(test)]
async fn insert_started_report(pool: &PgPool, agent_id: i64, repo_id: i64) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status) VALUES \
         ($1, $2, NOW(), NOW(), 'started') RETURNING id",
    )
    .bind(agent_id)
    .bind(repo_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The status the backup report `report_id` is in.
#[cfg(test)]
async fn backup_report_status(pool: &PgPool, report_id: i64) -> String {
    sqlx::query_scalar("SELECT status FROM backup_reports WHERE id = $1")
        .bind(report_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Records a successful backup by `agent_id` to `repo_id` that created `archive_name`.
#[cfg(test)]
async fn insert_archive_report(pool: &PgPool, agent_id: i64, repo_id: i64, archive_name: &str) {
    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, matched, \
         archive_name) VALUES ($1, $2, NOW(), NOW(), 'success', true, $3)",
    )
    .bind(agent_id)
    .bind(repo_id)
    .bind(archive_name)
    .execute(pool)
    .await
    .unwrap();
}

/// Inserts an agent named `hostname` and returns its id.
#[cfg(test)]
async fn insert_test_agent(pool: &PgPool, hostname: &str) -> i64 {
    sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ($1, 'hash') RETURNING id",
    )
    .bind(hostname)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[cfg(test)]
async fn insert_test_repo(pool: &PgPool, name: &str) -> i64 {
    let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();
    let passphrase_encrypted = shared::crypto::encrypt_passphrase("test-pass", &encryption_key)
        .expect("encryption should not fail");
    sqlx::query_scalar(
        "WITH host AS (INSERT INTO repo_hosts (ssh_host, ssh_port) VALUES ($4, $5) ON CONFLICT \
         (ssh_host) DO UPDATE SET ssh_port = EXCLUDED.ssh_port RETURNING id) INSERT INTO repos \
         (name, repo_path, ssh_user, repo_host_id, passphrase_encrypted, compression, encryption) \
         SELECT $1, $2, $3, host.id, $6, $7, $8 FROM host RETURNING id",
    )
    .bind(name)
    .bind("/backups/test")
    .bind("backup")
    .bind("storage.local")
    .bind(22i32)
    .bind(&passphrase_encrypted)
    .bind("lz4")
    .bind("repokey")
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The repository host `repo_id` lives on.
/// Sets an agent's power the way the agent page does since agents became a
/// role of a machine: the agent-process half through the agent's own
/// endpoint, the wake and shutdown half through its machine's. Returns the
/// first refusal, or the agent as it now reads.
#[cfg(test)]
async fn put_agent_power(
    app: &mut Router,
    hostname: &str,
    body: Value,
) -> axum::response::Response {
    let resp = oneshot(app, get_request(&format!("/api/agents/{hostname}"))).await;
    let machine_id = body_json(resp)
        .await
        .get("machine_id")
        .and_then(Value::as_i64)
        .expect("agent machine_id");
    let mut process = body.clone();
    if let Some(fields) = process.as_object_mut() {
        fields.remove("wake");
    }
    let resp = oneshot(
        app,
        json_request(
            "PUT",
            &format!("/api/agents/{hostname}/process"),
            Some(process),
        ),
    )
    .await;
    if !resp.status().is_success() {
        return resp;
    }
    let wake = body.get("wake").cloned().unwrap_or_else(|| json!({}));
    let resp = oneshot(
        app,
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/power"),
            Some(wake),
        ),
    )
    .await;
    if !resp.status().is_success() {
        return resp;
    }
    oneshot(app, get_request(&format!("/api/agents/{hostname}"))).await
}

/// The integration admin's app with a fresh agent named `power-host`, whose
/// last deploy used the SSH user `last_ssh_user` (`None`: never deployed).
#[cfg(test)]
async fn power_host_app(last_ssh_user: Option<&str>) -> Router {
    let (pool, app) = authed_test_app().await;
    server::db::insert_agent(&pool, "power-host", None, "hash", None, None)
        .await
        .unwrap();
    if let Some(last_ssh_user) = last_ssh_user {
        sqlx::query("UPDATE agents SET last_ssh_user = $1 WHERE hostname = 'power-host'")
            .bind(last_ssh_user)
            .execute(&pool)
            .await
            .unwrap();
    }
    app
}

/// Copies every field of the `overrides` object over the `base` object.
#[cfg(test)]
fn merged(mut base: Value, overrides: Value) -> Value {
    let Value::Object(overrides) = overrides else {
        panic!("overrides must be a JSON object, got {overrides}");
    };
    base.as_object_mut().unwrap().extend(overrides);
    base
}

/// An agent power body with wake, shutdown and agent start all off and no SSH
/// host, but for the fields in `wake` (merged into its `wake` object) and in
/// `fields` (merged into the body).
#[cfg(test)]
fn agent_power_body(wake: Value, fields: Value) -> Value {
    let wake = merged(
        json!({
            "wake_enabled": false,
            "wake_mac_address": null,
            "wake_broadcast_address": null,
            "shutdown_after_backup": false
        }),
        wake,
    );
    merged(
        json!({
            "wake": wake,
            "start_agent_enabled": false,
            "stop_agent_after_backup": false,
            "ssh_host": null
        }),
        fields,
    )
}

/// Sets a repository host's wake settings through its machine. Returns the
/// refusal, or the host as it now reads.
#[cfg(test)]
async fn put_repo_host_power(
    app: &mut Router,
    repo_host_id: i64,
    body: Value,
) -> axum::response::Response {
    let resp = oneshot(app, get_request(&format!("/api/repo-hosts/{repo_host_id}"))).await;
    let machine_id = body_json(resp)
        .await
        .get("machine_id")
        .and_then(Value::as_i64)
        .expect("repository host machine_id");
    let resp = oneshot(
        app,
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/power"),
            Some(body),
        ),
    )
    .await;
    if !resp.status().is_success() {
        return resp;
    }
    oneshot(app, get_request(&format!("/api/repo-hosts/{repo_host_id}"))).await
}

#[cfg(test)]
async fn repo_host_id_of(pool: &PgPool, repo_id: i64) -> i64 {
    sqlx::query_scalar("SELECT repo_host_id FROM repos WHERE id = $1")
        .bind(repo_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[cfg(test)]
fn session_cookie() -> String {
    format!("session={TEST_SESSION_ID}")
}

#[cfg(test)]
fn json_request(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    let builder = Request::builder()
        .uri(uri)
        .method(method)
        .header("content-type", "application/json")
        .header("cookie", session_cookie());
    match body {
        Some(val) => builder
            .body(Body::from(serde_json::to_vec(&val).unwrap()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

#[cfg(test)]
fn get_request(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("GET")
        .header("cookie", session_cookie())
        .body(Body::empty())
        .unwrap()
}

/// The JSON body of a `GET` of `uri`, whatever its status.
#[cfg(test)]
async fn get_json(app: &mut Router, uri: &str) -> Value {
    body_json(oneshot(app, get_request(uri)).await).await
}

#[cfg(test)]
fn delete_request(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("DELETE")
        .header("cookie", session_cookie())
        .body(Body::empty())
        .unwrap()
}

/// A POST with no body and no `Content-Type` header at all - unlike
/// `json_request(.., None)`, which still sends `Content-Type: application/json`
/// with an empty body (a JSON parse error, not "no body"). Used to simulate a
/// caller predating an endpoint's JSON body being introduced.
#[cfg(test)]
fn post_request_without_body(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("POST")
        .header("cookie", session_cookie())
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_crud() {
    let mut app = authed_app().await;

    let req = json_request(
        "POST",
        "/api/agents",
        Some(json!({
            "hostname": "test-host-1",
            "display_name": "Test Host 1"
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("agent").unwrap().get("hostname").unwrap(),
        "test-host-1"
    );
    assert_eq!(
        body.get("agent").unwrap().get("display_name").unwrap(),
        "Test Host 1"
    );
    assert!(
        body.get("token")
            .unwrap()
            .as_str()
            .is_some_and(|t| t.len() == 64)
    );

    let req = get_request("/api/agents/test-host-1");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert!(body.is_object());
    assert_eq!(body.get("hostname").unwrap(), "test-host-1");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_wake_enabled_without_mac() {
    let mut app = power_host_app(None).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_enabled": true
            }),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_malformed_mac_even_with_wake_disabled() {
    let mut app = power_host_app(None).await;

    // The UI keeps a MAC typed while wake was on in the form even after the
    // toggle is switched off, so this combination must not be able to reach
    // the DB's unconditional CHECK constraint as an opaque 500.
    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_mac_address": "not-a-mac"
            }),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_malformed_broadcast_address() {
    let mut app = power_host_app(None).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_broadcast_address": "not-an-ip"
            }),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// Shutting down requires a MAC address rather than the host's own wake
/// toggle: a schedule's `wake_override` can wake a host whose toggle is off,
/// and that host still has to be allowed a shutdown afterwards. A host with
/// no MAC address has nothing that could ever wake it, so it stays rejected.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_shutdown_without_a_mac_address() {
    let mut app = power_host_app(None).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "shutdown_after_backup": true
            }),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_start_agent_without_ssh_host() {
    let mut app = power_host_app(None).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({}),
            json!({
                "start_agent_enabled": true
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_start_agent_with_empty_service_name() {
    let mut app = power_host_app(Some("root")).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({}),
            json!({
                "start_agent_enabled": true,
                "ssh_host": "192.168.1.10",
                "agent_service_name": "   "
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_ipv6_broadcast_address() {
    let mut app = power_host_app(None).await;

    // Wake-on-LAN has no real IPv6 equivalent (IPv6 uses multicast, not
    // broadcast), and send_wol_packet binds an IPv4-only UdpSocket, so a
    // syntactically valid IPv6 address must still be rejected here rather
    // than persisting and failing silently at wake time.
    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_broadcast_address": "::1"
            }),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_shutdown_after_backup_without_ssh_host() {
    let mut app = power_host_app(None).await;

    // A wake-only host (agent already runs as a persistent service, so
    // start_agent_enabled stays off) still needs an SSH destination to shut
    // the host down -- shutdown always goes over SSH.
    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_enabled": true,
                "wake_mac_address": "3C:97:0E:2B:9A:44",
                "shutdown_after_backup": true
            }),
            json!({}),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_accepts_shutdown_after_backup_without_start_agent_given_ssh_host()
{
    // shutdown_after_backup always goes over SSH regardless of
    // start_agent_enabled, so it needs the same recorded last_ssh_user
    // start_agent_enabled requires -- see the rejection test below.
    let mut app = power_host_app(Some("root")).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_enabled": true,
                "wake_mac_address": "3C:97:0E:2B:9A:44",
                "shutdown_after_backup": true
            }),
            json!({
                "ssh_host": "192.168.1.10"
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_shutdown_after_backup_without_recorded_ssh_user() {
    // No deploy has ever happened for this agent, so last_ssh_user is NULL.
    let mut app = power_host_app(None).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_enabled": true,
                "wake_mac_address": "3C:97:0E:2B:9A:44",
                "shutdown_after_backup": true
            }),
            json!({
                "ssh_host": "192.168.1.10"
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_start_agent_without_recorded_ssh_user() {
    // No deploy has ever happened for this agent, so last_ssh_user is NULL.
    let mut app = power_host_app(None).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({}),
            json!({
                "start_agent_enabled": true,
                "ssh_host": "192.168.1.10"
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_rejects_ssh_port_out_of_range() {
    let mut app = power_host_app(Some("root")).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({}),
            json!({
                "start_agent_enabled": true,
                "ssh_host": "192.168.1.10",
                "ssh_port": 99999
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_persists_and_returns_nested_settings() {
    let mut app = power_host_app(Some("root")).await;

    let resp = put_agent_power(
        &mut app,
        "power-host",
        agent_power_body(
            json!({
                "wake_enabled": true,
                "wake_mac_address": "3C:97:0E:2B:9A:44",
                "wake_broadcast_address": "192.168.1.255",
                "wake_timeout_seconds": 240,
                "shutdown_after_backup": true
            }),
            json!({
                "start_agent_enabled": true,
                "stop_agent_after_backup": true,
                "ssh_host": "192.168.1.10",
                "ssh_port": 2222,
                "agent_service_name": "assimilate-agent"
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let power = body.get("power").unwrap();
    assert_eq!(
        power.get("wake").unwrap().get("wake_enabled").unwrap(),
        true
    );
    assert_eq!(
        power.get("wake").unwrap().get("wake_mac_address").unwrap(),
        "3C:97:0E:2B:9A:44"
    );
    assert_eq!(power.get("start_agent_enabled").unwrap(), true);
    assert_eq!(power.get("ssh_port").unwrap(), 2222);

    // Round-trips through a fresh GET, not just the PUT response.
    let req = get_request("/api/agents/power-host");
    let resp = oneshot(&mut app, req).await;
    let body = body_json(resp).await;
    assert_eq!(
        body.get("power")
            .unwrap()
            .get("wake")
            .unwrap()
            .get("wake_enabled")
            .unwrap(),
        true
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_repo_power_rejects_wake_enabled_without_mac() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "power-repo-1").await;

    let repo_host_id = repo_host_id_of(&pool, repo_id).await;

    let resp = put_repo_host_power(
        &mut app,
        repo_host_id,
        json!({
            "wake_enabled": true,
            "wake_mac_address": null,
            "wake_broadcast_address": null,
            "shutdown_after_backup": false
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_repo_power_rejects_malformed_mac_even_with_wake_disabled() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "power-repo-2").await;

    let repo_host_id = repo_host_id_of(&pool, repo_id).await;

    let resp = put_repo_host_power(
        &mut app,
        repo_host_id,
        json!({
            "wake_enabled": false,
            "wake_mac_address": "not-a-mac",
            "wake_broadcast_address": null,
            "shutdown_after_backup": false
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// The repository-host counterpart to
/// `test_update_agent_power_allows_shutdown_with_a_mac_but_wake_off`: a
/// shutdown keys off having a MAC address rather than off the host's own
/// wake toggle, since a schedule's override can wake a host the toggle
/// leaves alone. `update_repo_power` shares `validate_host_wake` with the
/// agent endpoint, and this pins that the shared relaxation is actually
/// reached through the repo route rather than only at the DB layer.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_repo_power_allows_shutdown_with_a_mac_but_wake_off() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "power-repo-shutdown-no-wake").await;

    let repo_host_id = repo_host_id_of(&pool, repo_id).await;

    let resp = put_repo_host_power(
        &mut app,
        repo_host_id,
        json!({
            "wake_enabled": false,
            "wake_mac_address": "9C:B6:D0:1A:44:7F",
            "wake_broadcast_address": null,
            "shutdown_after_backup": true
        }),
    )
    .await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let power = body.get("power").unwrap();
    assert_eq!(power.get("wake_enabled").unwrap(), false);
    assert_eq!(power.get("shutdown_after_backup").unwrap(), true);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_repo_power_rejects_malformed_broadcast_address() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "power-repo-3").await;

    let repo_host_id = repo_host_id_of(&pool, repo_id).await;

    let resp = put_repo_host_power(
        &mut app,
        repo_host_id,
        json!({
            "wake_enabled": false,
            "wake_mac_address": null,
            "wake_broadcast_address": "not-an-ip",
            "shutdown_after_backup": false
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_repo_power_persists_and_returns_settings() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "power-repo-2").await;

    let repo_host_id = repo_host_id_of(&pool, repo_id).await;

    let resp = put_repo_host_power(
        &mut app,
        repo_host_id,
        json!({
            "wake_enabled": true,
            "wake_mac_address": "9C:B6:D0:1A:44:7F",
            "wake_broadcast_address": "192.168.1.255",
            "wake_timeout_seconds": 240,
            "shutdown_after_backup": true
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("power").unwrap().get("wake_enabled").unwrap(),
        true
    );
    assert_eq!(
        body.get("power").unwrap().get("wake_mac_address").unwrap(),
        "9C:B6:D0:1A:44:7F"
    );
    // Setting the power must not touch the host's address, and the settings
    // read back through the repository that lives on it.
    assert_eq!(body.get("ssh_host").unwrap(), "storage.local");
    let resp = oneshot(&mut app, get_request(&format!("/api/repos/{repo_id}"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let repo = body_json(resp).await;
    assert_eq!(repo.get("name").unwrap(), "power-repo-2");
    assert_eq!(
        repo.get("power").unwrap().get("wake_mac_address").unwrap(),
        "9C:B6:D0:1A:44:7F"
    );
}

/// Inserts a user with a role granting no elevated permissions at all (no
/// `can_delete_repo`, no `can_view_all_repos`) and an active session for
/// them, returning the session cookie value. Used by the wake-secret
/// redaction regression tests below, which need a viewer who can see an
/// agent/repo but isn't an operator/admin.
#[cfg(test)]
async fn insert_viewer_only_session(pool: &PgPool, label: &str) -> String {
    insert_session_with_role(pool, label, false).await
}

/// Grants `username` `can_view` on a repository, which is what lets a user
/// who is not an admin see it at all.
#[cfg(test)]
async fn grant_repo_view(pool: &PgPool, username: &str, repo_id: i64) {
    sqlx::query(
        "INSERT INTO repo_permissions (user_id, repo_id, can_view) SELECT id, $2, true FROM users \
         WHERE username = $1 ON CONFLICT (user_id, repo_id) DO UPDATE SET can_view = true",
    )
    .bind(username)
    .bind(repo_id)
    .execute(pool)
    .await
    .unwrap();
}

/// Lets `username` see `agent_id` the way a user who is not an admin does:
/// a repository they may read with a schedule that backs the agent up.
#[cfg(test)]
async fn let_user_see_agent(pool: &PgPool, username: &str, agent_id: i64) -> i64 {
    let repo_id = insert_test_repo(pool, &format!("{username}-{agent_id}-seen-repo")).await;
    grant_repo_view(pool, username, repo_id).await;
    insert_test_schedule(pool, agent_id, repo_id).await
}

/// Inserts a user holding one custom role and an active session for them,
/// returning the session cookie value. `can_view_all_repos` is the operator
/// tier's distinguishing permission: it grants sight of the wake
/// MAC/broadcast address without granting the admin's `can_delete_repo`.
#[cfg(test)]
async fn insert_session_with_role(pool: &PgPool, label: &str, can_view_all_repos: bool) -> String {
    let user = server::db::insert_user(pool, &format!("{label}-user"), "hash")
        .await
        .unwrap();
    // `roles` isn't in `clean_tables`'s TRUNCATE list (other tests rely on
    // migration-seeded roles like "admin" surviving it), so a plain INSERT
    // here would collide with itself on a second consecutive run of the
    // suite against one persistent local database - upsert on the unique
    // `name` instead, matching `create_test_user_and_session`'s own
    // `ON CONFLICT (username) DO UPDATE` idiom for the same reason.
    let role_id: i64 = sqlx::query_scalar(
        "INSERT INTO roles (name, can_create_agent, can_delete_agent, can_delete_own_agent, \
         can_create_repo, can_delete_repo, can_delete_own_repo, can_create_schedule, \
         can_delete_schedule, can_delete_own_schedule, can_manage_tags, can_view_all_repos, \
         can_manage_tunnels, can_upgrade_agent) VALUES ($1, false, false, false, false, false, \
         false, false, false, false, false, $2, false, false) ON CONFLICT (name) DO UPDATE SET \
         can_view_all_repos = EXCLUDED.can_view_all_repos RETURNING id",
    )
    .bind(format!("{label}-role"))
    .bind(can_view_all_repos)
    .fetch_one(pool)
    .await
    .unwrap();
    server::db::set_user_roles(pool, user.id, &[role_id])
        .await
        .unwrap();

    let session_id = format!("{label}-session-0000000000000000000");
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    sqlx::query("INSERT INTO sessions (id, user_id, expires_at) VALUES ($1, $2, $3)")
        .bind(hash_token(&session_id))
        .bind(user.id)
        .bind(expires)
        .execute(pool)
        .await
        .unwrap();
    session_id
}

/// GETs the repository list at `uri` as `session_id` and returns its entry for `repo_id`.
#[cfg(test)]
async fn listed_repo_as(app: &mut Router, uri: &str, session_id: &str, repo_id: i64) -> Value {
    let resp = oneshot(app, get_request_as(uri, session_id)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    body.as_array()
        .unwrap()
        .iter()
        .find(|r| r.get("id").unwrap() == repo_id)
        .expect("repo visible to any authenticated viewer")
        .clone()
}

#[cfg(test)]
fn get_request_as(uri: &str, session_id: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("GET")
        .header("cookie", format!("session={session_id}"))
        .body(Body::empty())
        .unwrap()
}

/// Regression test: an agent's Wake-on-LAN MAC/broadcast address let anyone
/// who has them power the host on remotely, so - like `quota` on repos -
/// they must be redacted for a viewer who can see the agent but isn't an
/// operator/admin, in both the list and single-agent responses.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_responses_redact_wake_secrets_for_non_privileged_viewer() {
    let (pool, mut app) = authed_test_app().await;

    let agent = server::db::insert_agent(&pool, "wake-secret-host", None, "hash", None, None)
        .await
        .unwrap();
    sqlx::query("UPDATE agents SET last_ssh_user = 'root' WHERE hostname = 'wake-secret-host'")
        .execute(&pool)
        .await
        .unwrap();
    let resp = put_agent_power(
        &mut app,
        "wake-secret-host",
        json!({
            "wake": {
                "wake_enabled": true,
                "wake_mac_address": "3C:97:0E:2B:9A:44",
                "wake_broadcast_address": "192.168.1.255",
                "wake_timeout_seconds": 240,
                "shutdown_after_backup": false
            },
            "start_agent_enabled": false,
            "stop_agent_after_backup": false,
            "ssh_host": "192.168.1.10",
            "ssh_port": 2222,
            "agent_service_name": "assimilate-agent"
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let viewer_session = insert_viewer_only_session(&pool, "agent-wake-secret").await;
    let_user_see_agent(&pool, "agent-wake-secret-user", agent.id).await;

    let resp = oneshot(
        &mut app,
        get_request_as("/api/agents/wake-secret-host", &viewer_session),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let wake = body.get("power").unwrap().get("wake").unwrap();
    assert!(
        wake.get("wake_mac_address").unwrap().is_null(),
        "non-privileged viewer must not see the WOL MAC address: {wake}"
    );
    assert!(
        wake.get("wake_broadcast_address").unwrap().is_null(),
        "non-privileged viewer must not see the WOL broadcast address: {wake}"
    );
    // Non-secret settings must still be visible.
    assert_eq!(wake.get("wake_enabled").unwrap(), true);

    let resp = oneshot(&mut app, get_request_as("/api/agents", &viewer_session)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let agent = body
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a.get("hostname").unwrap() == "wake-secret-host")
        .expect("agent visible to any authenticated viewer");
    assert!(
        agent
            .get("power")
            .unwrap()
            .get("wake")
            .unwrap()
            .get("wake_mac_address")
            .unwrap()
            .is_null(),
        "list_agents must also redact the MAC address for a non-privileged viewer"
    );
}

/// Regression test: same redaction as
/// [`test_agent_responses_redact_wake_secrets_for_non_privileged_viewer`],
/// but for a repository's Wake-on-LAN settings.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_responses_redact_wake_secrets_for_non_privileged_viewer() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "wake-secret-repo").await;

    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    let resp = put_repo_host_power(
        &mut app,
        repo_host_id,
        json!({
            "wake_enabled": true,
            "wake_mac_address": "9C:B6:D0:1A:44:7F",
            "wake_broadcast_address": "192.168.1.255",
            "wake_timeout_seconds": 240,
            "shutdown_after_backup": false
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let viewer_session = insert_viewer_only_session(&pool, "repo-wake-secret").await;
    grant_repo_view(&pool, "repo-wake-secret-user", repo_id).await;

    let resp = oneshot(
        &mut app,
        get_request_as(&format!("/api/repos/{repo_id}"), &viewer_session),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let power = body.get("power").unwrap();
    assert!(
        power.get("wake_mac_address").unwrap().is_null(),
        "non-privileged viewer must not see the WOL MAC address: {power}"
    );
    assert!(power.get("wake_broadcast_address").unwrap().is_null());
    assert_eq!(power.get("wake_enabled").unwrap(), true);

    let repo = listed_repo_as(&mut app, "/api/repos", &viewer_session, repo_id).await;
    assert!(
        repo.get("power")
            .unwrap()
            .get("wake_mac_address")
            .unwrap()
            .is_null(),
        "list_repos must also redact the MAC address for a non-privileged viewer"
    );

    let repo = listed_repo_as(&mut app, "/api/repos/stats", &viewer_session, repo_id).await;
    assert!(
        repo.get("power")
            .unwrap()
            .get("wake_mac_address")
            .unwrap()
            .is_null(),
        "list_repos_with_stats must also redact the MAC address for a non-privileged viewer"
    );
}

/// The schedule's Power read-out tells "this host has no MAC address" apart
/// from "the address was redacted for you" using `/auth/me`'s
/// `can_view_wake_secrets`. It must follow the same rule the redaction
/// itself does - `can_delete_repo` OR `can_view_all_repos` - and not the
/// admin role, or an operator would be told a host cannot be woken purely
/// because the UI assumed it had been redacted.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_auth_me_reports_wake_secret_visibility_per_permission() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    let mut app = build_test_app(pool.clone());

    let viewer = insert_session_with_role(&pool, "me-wake-viewer", false).await;
    let resp = oneshot(&mut app, get_request_as("/api/auth/me", &viewer)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("can_view_wake_secrets").unwrap(),
        false,
        "a viewer whose wake addresses are redacted must be told so: {body}"
    );

    let operator = insert_session_with_role(&pool, "me-wake-operator", true).await;
    let resp = oneshot(&mut app, get_request_as("/api/auth/me", &operator)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("can_view_wake_secrets").unwrap(),
        true,
        "can_view_all_repos alone grants sight of the wake addresses: {body}"
    );
    assert_eq!(
        body.get("role").unwrap(),
        "me-wake-operator-role",
        "this must be an operator, not an admin: {body}"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_list_run_events_returns_chronological_order() {
    let (pool, mut app) = authed_test_app().await;

    let agent = server::db::insert_agent(&pool, "run-events-host", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "run-events-repo").await;

    server::db::run_events::insert_run_event(
        &pool,
        "run-xyz",
        agent.id,
        repo_id,
        shared::types::RunEventTarget::Source,
        shared::types::RunEventType::ReachabilityCheck,
        "Checked agent -- no response",
    )
    .await
    .unwrap();
    server::db::run_events::insert_run_event(
        &pool,
        "run-xyz",
        agent.id,
        repo_id,
        shared::types::RunEventTarget::Source,
        shared::types::RunEventType::WakeSent,
        "Sent Wake-on-LAN packet to 3C:97:0E:2B:9A:44",
    )
    .await
    .unwrap();

    let req = get_request(&format!(
        "/api/runs/run-xyz/events?agent_id={}&repo_id={repo_id}",
        agent.id
    ));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let events = body.as_array().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(
        events.first().unwrap().get("event_type").unwrap(),
        "reachability_check"
    );
    assert_eq!(
        events.get(1).unwrap().get("event_type").unwrap(),
        "wake_sent"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_list_run_events_for_unknown_run_returns_empty_array() {
    let (pool, mut app) = authed_test_app().await;

    let agent = server::db::insert_agent(&pool, "run-events-host-2", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "run-events-repo-2").await;

    let req = get_request(&format!(
        "/api/runs/does-not-exist/events?agent_id={}&repo_id={repo_id}",
        agent.id
    ));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_channels_list() {
    let mut app = authed_app().await;

    let req = get_request("/api/notifications/channels");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert!(body.is_array());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_channel_create_webhook() {
    let mut app = authed_app().await;

    let req = json_request(
        "POST",
        "/api/notifications/channels",
        Some(json!({
            "name": "test-webhook",
            "channel_type": "webhook",
            "config": {
                "url": "https://hooks.example.com/notify"
            }
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = body_json(resp).await;
    assert_eq!(body.get("name").unwrap(), "test-webhook");
    assert_eq!(body.get("channel_type").unwrap(), "webhook");
}

#[cfg(test)]
async fn integration_admin_id(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE username = 'integration-admin'")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[cfg(test)]
async fn create_channel(app: &mut Router, body: Value) -> Value {
    let resp = oneshot(
        app,
        json_request("POST", "/api/notifications/channels", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    body_json(resp).await
}

/// Creates the webhook channel `hook` and returns its id.
#[cfg(test)]
async fn create_hook_channel(app: &mut Router) -> i64 {
    let created = create_channel(
        app,
        json!({
            "name": "hook",
            "channel_type": "webhook",
            "config": { "url": "https://hooks.example.com/notify" },
        }),
    )
    .await;
    created.get("id").and_then(Value::as_i64).unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_channel_web_push_pushes_to_its_creator_not_a_client_chosen_user() {
    let pool = setup_authed_pool().await;
    let admin_id = integration_admin_id(&pool).await;
    let other_user_id = admin_id.checked_add(1000).unwrap();
    let mut app = build_test_app(pool.clone());

    let created = create_channel(
        &mut app,
        json!({
            "name": "push",
            "channel_type": "web_push",
            "config": { "user_id": other_user_id },
        }),
    )
    .await;
    assert_eq!(created.pointer("/config/user_id"), Some(&json!(admin_id)));

    let id = created.get("id").and_then(Value::as_i64).unwrap();
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/notifications/channels/{id}"),
            Some(json!({
                "channel_type": "web_push",
                "config": { "user_id": other_user_id, "title_template": "{{event}}" },
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let updated = body_json(resp).await;
    assert_eq!(updated.pointer("/config/user_id"), Some(&json!(admin_id)));
    assert_eq!(
        updated.pointer("/config/title_template"),
        Some(&json!("{{event}}"))
    );
}

/// Asks to subscribe the user holding `session_id` to web push on `endpoint` with `keys`.
#[cfg(test)]
async fn push_subscribe_response(
    app: &mut Router,
    session_id: &str,
    endpoint: &str,
    keys: &str,
) -> axum::response::Response {
    let body = json!({ "endpoint": endpoint, "keys": { "p256dh": keys, "auth": keys } });
    oneshot(
        app,
        request_as(
            "POST",
            "/api/notifications/push/subscribe",
            session_id,
            Some(&body),
        ),
    )
    .await
}

/// Subscribes the user holding `session_id` to web push on `endpoint` with `keys`.
#[cfg(test)]
async fn subscribe_push_as(app: &mut Router, session_id: &str, endpoint: &str, keys: &str) {
    let resp = push_subscribe_response(app, session_id, endpoint, keys).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(
        resp.into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .is_empty()
    );
}

/// Who holds `endpoint`, and its keys.
#[cfg(test)]
async fn push_subscription_in_db(pool: &PgPool, endpoint: &str) -> (i64, String, String) {
    sqlx::query_as("SELECT user_id, p256dh, auth FROM push_subscriptions WHERE endpoint = $1")
        .bind(endpoint)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A user who knows another user's push endpoint cannot overwrite its keys and so break
/// that user's notifications; the answer is `409`. The holder's own re-subscribe still
/// updates the keys, and the other user's own endpoint is stored for them.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_push_subscribe_cannot_overwrite_another_users_subscription() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let admin_id = integration_admin_id(&pool).await;
    let viewer_id = viewer_user_id(&pool).await;
    let mut app = build_test_app(pool.clone());
    // An IP literal resolves without DNS and passes the outbound check.
    let endpoint = "https://1.1.1.1/push/owner-check-admin";
    let viewer_endpoint = "https://1.1.1.1/push/owner-check-viewer";

    subscribe_push_as(&mut app, TEST_SESSION_ID, endpoint, "admin-keys").await;
    let resp =
        push_subscribe_response(&mut app, NON_ADMIN_SESSION_ID, endpoint, "viewer-keys").await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
    assert_eq!(
        push_subscription_in_db(&pool, endpoint).await,
        (admin_id, "admin-keys".to_owned(), "admin-keys".to_owned())
    );

    subscribe_push_as(&mut app, TEST_SESSION_ID, endpoint, "new-admin-keys").await;
    assert_eq!(
        push_subscription_in_db(&pool, endpoint).await,
        (
            admin_id,
            "new-admin-keys".to_owned(),
            "new-admin-keys".to_owned()
        )
    );

    subscribe_push_as(
        &mut app,
        NON_ADMIN_SESSION_ID,
        viewer_endpoint,
        "viewer-keys",
    )
    .await;
    assert_eq!(
        push_subscription_in_db(&pool, viewer_endpoint).await,
        (
            viewer_id,
            "viewer-keys".to_owned(),
            "viewer-keys".to_owned()
        )
    );
}

/// The `409` for an endpoint another user holds names neither the endpoint nor its holder.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_push_subscribe_conflict_names_neither_the_holder_nor_the_endpoint() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let endpoint = "https://1.1.1.1/push/conflict-message";
    subscribe_push_as(&mut app, TEST_SESSION_ID, endpoint, "admin-keys").await;

    let resp =
        push_subscribe_response(&mut app, NON_ADMIN_SESSION_ID, endpoint, "viewer-keys").await;

    assert_eq!(resp.status(), StatusCode::CONFLICT);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("error"),
        Some(&json!(
            "this browser's push subscription belongs to another user"
        ))
    );
    let body = body.to_string();
    assert!(!body.contains("admin"), "{body}");
    assert!(!body.contains("1.1.1.1"), "{body}");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_channel_update_rejects_a_config_for_another_transport() {
    let (pool, mut app) = authed_test_app().await;

    let id = create_hook_channel(&mut app).await;

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/notifications/channels/{id}"),
            Some(json!({ "channel_type": "web_push", "config": {} })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let stored: String =
        sqlx::query_scalar("SELECT channel_type FROM notification_channels WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, "webhook");
}

/// "Send test" reaches the channel's delivery: a webhook on a loopback address is refused
/// as an outbound target, which the admin is told as a server error rather than a silent
/// success, and a channel that does not exist is a 404.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_channel_test_reports_a_refused_delivery_and_a_missing_channel() {
    let (pool, mut app) = authed_test_app().await;
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO notification_channels (name, channel_type, config, enabled) VALUES \
         ('loopback-hook', 'webhook', $1, true) RETURNING id",
    )
    .bind(json!({ "url": "http://127.0.0.1:9/hook" }))
    .fetch_one(&pool)
    .await
    .unwrap();

    let refused = oneshot(
        &mut app,
        post_request_without_body(&format!("/api/notifications/channels/{id}/test")),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let missing = oneshot(
        &mut app,
        post_request_without_body("/api/notifications/channels/999999/test"),
    )
    .await;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_channel_update_rejects_a_config_it_cannot_parse() {
    let (pool, mut app) = authed_test_app().await;

    let id = create_hook_channel(&mut app).await;

    for body in [
        json!({ "config": { "url": "https://elsewhere.example.com" } }),
        json!({ "channel_type": "webhook", "config": { "headers": {} } }),
    ] {
        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                &format!("/api/notifications/channels/{id}"),
                Some(body.clone()),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{body}");
    }

    let url: String =
        sqlx::query_scalar("SELECT config->>'url' FROM notification_channels WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(url, "https://hooks.example.com/notify");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_rule_create_rejects_an_unknown_event_type() {
    let mut app = authed_app().await;

    let channel_id = create_hook_channel(&mut app).await;

    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/notifications/rules",
            Some(json!({ "channel_id": channel_id, "event_type": "backup_exploded" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/notifications/rules",
            Some(json!({ "channel_id": channel_id, "event_type": "backup_failed" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    assert_eq!(
        body_json(resp).await.get("event_type"),
        Some(&json!("backup_failed"))
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_notification_deliveries_list_returns_the_recorded_event() {
    let (pool, mut app) = authed_test_app().await;

    let channel_id = create_hook_channel(&mut app).await;
    sqlx::query(
        "INSERT INTO notification_deliveries (channel_id, event_type, payload, status, \
         attempted_at) VALUES ($1, 'backup_failed', $2, 'failed', NOW())",
    )
    .bind(channel_id)
    .bind(json!({
        "event_type": "backup_failed",
        "hostname": "web-01",
        "repo_name": "daily",
        "status": "failed",
        "timestamp": "2026-01-15T03:00:12Z",
    }))
    .execute(&pool)
    .await
    .unwrap();

    let resp = oneshot(&mut app, get_request("/api/notifications/deliveries")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.pointer("/0/status"), Some(&json!("failed")));
    assert_eq!(body.pointer("/0/payload/hostname"), Some(&json!("web-01")));
    assert_eq!(body.pointer("/0/payload/warnings"), Some(&json!([])));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_preferences_round_trip_and_reject_an_unknown_theme() {
    let mut app = authed_app().await;

    let resp = oneshot(&mut app, get_request("/api/auth/preferences")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await, json!({}));

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/auth/preferences",
            Some(json!({ "theme": "sepia" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/auth/preferences",
            Some(json!({ "theme": "dark" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(&mut app, get_request("/api/auth/preferences")).await;
    assert_eq!(body_json(resp).await, json!({ "theme": "dark" }));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_audit_log_returns_each_entry_as_its_action_and_details() {
    let (pool, mut app) = authed_test_app().await;
    server::db::audit::insert_audit_entry(
        &pool,
        &server::db::audit::NewAuditEntry {
            user_id: None,
            username: "integration-admin",
            event: shared::audit::AuditEvent::DeleteArchive {
                archive: "nightly-2026-01-01".to_owned(),
                forced: false,
                unconfirmed: false,
            },
            target_type: Some("archive"),
            target_id: Some(1),
            ip_address: None,
        },
    )
    .await
    .unwrap();

    let resp = oneshot(&mut app, get_request("/api/audit-log")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.pointer("/items/0/action"),
        Some(&json!("delete_archive"))
    );
    assert_eq!(
        body.pointer("/items/0/details"),
        Some(&json!({ "archive": "nightly-2026-01-01" }))
    );
}

const SMTP_SECRET: &str = "correct-horse-battery-staple";

/// An email channel config for `host`, with `smtp_password` set when one is given.
#[cfg(test)]
fn email_channel_config(host: &str, password: Option<&str>) -> Value {
    let mut config = json!({
        "smtp_host": host,
        "smtp_port": 587,
        "smtp_user": "alerts",
        "from_address": "alerts@example.com",
        "to_addresses": ["ops@example.com"],
        "security": "starttls",
    });
    if let (Some(password), Some(fields)) = (password, config.as_object_mut()) {
        fields.insert("smtp_password".to_owned(), json!(password));
    }
    config
}

#[cfg(test)]
async fn create_email_channel(app: &mut Router, password: &str) -> (i64, Value) {
    let config = email_channel_config("smtp.example.com", Some(password));
    let req = json_request(
        "POST",
        "/api/notifications/channels",
        Some(json!({ "name": "test-email", "channel_type": "email", "config": config })),
    );
    let resp = oneshot(app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = body_json(resp).await;
    (body.get("id").and_then(Value::as_i64).unwrap(), body)
}

/// The stored ciphertext for `id`, decrypted with the server's key, alongside the raw config.
#[cfg(test)]
async fn stored_smtp_password(
    pool: &PgPool,
    state: &server::AppState,
    id: i64,
) -> (Value, Option<String>) {
    let row = sqlx::query!(
        "SELECT config, smtp_password_encrypted FROM notification_channels WHERE id = $1",
        id,
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let password = row.smtp_password_encrypted.map(|encrypted| {
        assert!(
            !encrypted
                .windows(SMTP_SECRET.len())
                .any(|w| w == SMTP_SECRET.as_bytes()),
            "the stored password must not be plaintext"
        );
        shared::crypto::decrypt_passphrase(&encrypted, &state.encryption_key).unwrap()
    });
    (row.config, password)
}

#[cfg(test)]
fn has_password(channel: &Value) -> Option<bool> {
    channel.get("has_password").and_then(Value::as_bool)
}

#[cfg(test)]
fn config_has_password_field(channel: &Value) -> bool {
    channel
        .get("config")
        .and_then(|config| config.get("smtp_password"))
        .is_some()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_email_channel_password_is_encrypted_and_never_returned() {
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let (id, created) = create_email_channel(&mut app, SMTP_SECRET).await;
    assert!(!created.to_string().contains(SMTP_SECRET));
    assert!(!config_has_password_field(&created));
    assert_eq!(has_password(&created), Some(true));

    let resp = oneshot(&mut app, get_request("/api/notifications/channels")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let listed = body_json(resp).await;
    assert!(!listed.to_string().contains(SMTP_SECRET));
    let channel = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c.get("id").and_then(Value::as_i64) == Some(id))
        .unwrap();
    assert!(!config_has_password_field(channel));
    assert_eq!(has_password(channel), Some(true));

    let (config, password) = stored_smtp_password(&pool, &state, id).await;
    assert!(config.get("smtp_password").is_none());
    assert_eq!(password.as_deref(), Some(SMTP_SECRET));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_email_channel_without_password_reports_none_stored() {
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let (id, created) = create_email_channel(&mut app, "").await;
    assert_eq!(has_password(&created), Some(false));
    let (_, password) = stored_smtp_password(&pool, &state, id).await;
    assert!(password.is_none());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_email_channel_update_without_password_keeps_the_stored_one() {
    let (pool, mut app, state) = authed_test_app_with_state().await;
    let (id, _) = create_email_channel(&mut app, SMTP_SECRET).await;
    let uri = format!("/api/notifications/channels/{id}");

    for config in [
        email_channel_config("smtp.example.com", None),
        email_channel_config("smtp.example.com", Some("")),
    ] {
        let req = json_request(
            "PUT",
            &uri,
            Some(json!({ "channel_type": "email", "config": config })),
        );
        let resp = oneshot(&mut app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let updated = body_json(resp).await;
        assert_eq!(has_password(&updated), Some(true));
        assert!(!updated.to_string().contains(SMTP_SECRET));
        let (_, password) = stored_smtp_password(&pool, &state, id).await;
        assert_eq!(password.as_deref(), Some(SMTP_SECRET));
    }

    let req = json_request("PUT", &uri, Some(json!({ "enabled": false })));
    assert_eq!(oneshot(&mut app, req).await.status(), StatusCode::OK);
    let (_, password) = stored_smtp_password(&pool, &state, id).await;
    assert_eq!(password.as_deref(), Some(SMTP_SECRET));

    let replaced = email_channel_config("smtp.example.com", Some("a-new-password"));
    let req = json_request(
        "PUT",
        &uri,
        Some(json!({ "channel_type": "email", "config": replaced })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(!body_json(resp).await.to_string().contains("a-new-password"));
    let (_, password) = stored_smtp_password(&pool, &state, id).await;
    assert_eq!(password.as_deref(), Some("a-new-password"));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_email_channel_new_host_requires_the_password_again() {
    let (pool, mut app, state) = authed_test_app_with_state().await;
    let (id, _) = create_email_channel(&mut app, SMTP_SECRET).await;

    let moved = email_channel_config("smtp.attacker.example", None);
    let req = json_request(
        "PUT",
        &format!("/api/notifications/channels/{id}"),
        Some(json!({ "channel_type": "email", "config": moved })),
    );
    assert_eq!(
        oneshot(&mut app, req).await.status(),
        StatusCode::BAD_REQUEST
    );
    let (config, password) = stored_smtp_password(&pool, &state, id).await;
    assert_eq!(
        config.get("smtp_host").and_then(Value::as_str),
        Some("smtp.example.com")
    );
    assert_eq!(password.as_deref(), Some(SMTP_SECRET));

    let req = json_request(
        "POST",
        "/api/notifications/validate-smtp",
        Some(json!({
            "smtp_host": "smtp.attacker.example",
            "smtp_port": 587,
            "smtp_user": "alerts",
            "security": "starttls",
            "channel_id": id,
        })),
    );
    assert_eq!(
        oneshot(&mut app, req).await.status(),
        StatusCode::BAD_REQUEST
    );
}

/// Same host, but another port or a weaker security mode: the stored password must not be
/// sent there either - not by an update, and not by `validate-smtp`, which would otherwise log
/// in to a listener of the caller's choosing with the decrypted password.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_email_channel_new_port_or_security_requires_the_password_again() {
    let (pool, mut app, state) = authed_test_app_with_state().await;
    let (id, _) = create_email_channel(&mut app, SMTP_SECRET).await;

    for (port, security) in [(2525, "starttls"), (587, "none")] {
        let mut moved = email_channel_config("smtp.example.com", None);
        let fields = moved.as_object_mut().unwrap();
        fields.insert("smtp_port".to_owned(), json!(port));
        fields.insert("security".to_owned(), json!(security));
        let req = json_request(
            "PUT",
            &format!("/api/notifications/channels/{id}"),
            Some(json!({ "channel_type": "email", "config": moved })),
        );
        let resp = oneshot(&mut app, req).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(
            body_json(resp)
                .await
                .to_string()
                .contains("enter the SMTP password again")
        );

        let req = json_request(
            "POST",
            "/api/notifications/validate-smtp",
            Some(json!({
                "smtp_host": "smtp.example.com",
                "smtp_port": port,
                "smtp_user": "alerts",
                "security": security,
                "channel_id": id,
            })),
        );
        let resp = oneshot(&mut app, req).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert!(
            body_json(resp)
                .await
                .to_string()
                .contains("enter the SMTP password again"),
            "validate-smtp must refuse before logging in anywhere"
        );
    }

    let (config, password) = stored_smtp_password(&pool, &state, id).await;
    assert_eq!(config.get("smtp_port").and_then(Value::as_u64), Some(587));
    assert_eq!(password.as_deref(), Some(SMTP_SECRET));
}

const WEBHOOK_SECRET: &str = "Bearer tr0ub4dor-and-3";

#[cfg(test)]
fn webhook_channel_config(url: &str, headers: &Value) -> Value {
    json!({ "url": url, "headers": headers })
}

#[cfg(test)]
async fn create_webhook_channel(app: &mut Router, headers: &Value) -> (i64, Value) {
    let req = json_request(
        "POST",
        "/api/notifications/channels",
        Some(json!({
            "name": "test-webhook-headers",
            "channel_type": "webhook",
            "config": webhook_channel_config("https://hooks.example.com/notify", headers),
        })),
    );
    let resp = oneshot(app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = body_json(resp).await;
    (body.get("id").and_then(Value::as_i64).unwrap(), body)
}

/// The stored headers for `id` as `(name, decrypted value)`, alongside the raw config.
#[cfg(test)]
async fn stored_webhook_headers(
    pool: &PgPool,
    state: &server::AppState,
    id: i64,
) -> (Value, Vec<(String, Option<String>)>) {
    let config = sqlx::query_scalar!("SELECT config FROM notification_channels WHERE id = $1", id)
        .fetch_one(pool)
        .await
        .unwrap();
    let headers = sqlx::query!(
        "SELECT name, value_encrypted FROM notification_channel_headers WHERE channel_id = $1 \
         ORDER BY lower(name)",
        id,
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|row| {
        let value = row.value_encrypted.map(|encrypted| {
            assert!(
                !encrypted
                    .windows(WEBHOOK_SECRET.len())
                    .any(|w| w == WEBHOOK_SECRET.as_bytes()),
                "a stored header value must not be plaintext"
            );
            shared::crypto::decrypt_passphrase(&encrypted, &state.encryption_key).unwrap()
        });
        (row.name, value)
    })
    .collect();
    (config, headers)
}

#[cfg(test)]
fn stored_header(name: &str, value: Option<&str>) -> (String, Option<String>) {
    (name.to_owned(), value.map(str::to_owned))
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_webhook_header_values_are_encrypted_and_never_returned() {
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let (id, created) = create_webhook_channel(
        &mut app,
        &json!({ "Authorization": WEBHOOK_SECRET, "X-Empty": "" }),
    )
    .await;
    let expected = json!([
        { "name": "Authorization", "has_value": true },
        { "name": "X-Empty", "has_value": false },
    ]);
    assert!(!created.to_string().contains(WEBHOOK_SECRET));
    assert!(created.get("config").unwrap().get("headers").is_none());
    assert_eq!(created.get("webhook_headers"), Some(&expected));

    let resp = oneshot(&mut app, get_request("/api/notifications/channels")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let listed = body_json(resp).await;
    assert!(!listed.to_string().contains(WEBHOOK_SECRET));
    let channel = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c.get("id").and_then(Value::as_i64) == Some(id))
        .unwrap();
    assert!(channel.get("config").unwrap().get("headers").is_none());
    assert_eq!(channel.get("webhook_headers"), Some(&expected));

    let (config, headers) = stored_webhook_headers(&pool, &state, id).await;
    assert!(config.get("headers").is_none());
    assert_eq!(
        headers,
        [
            stored_header("Authorization", Some(WEBHOOK_SECRET)),
            stored_header("X-Empty", None),
        ]
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_webhook_update_keeps_blank_header_values() {
    let (pool, mut app, state) = authed_test_app_with_state().await;
    let (id, _) = create_webhook_channel(
        &mut app,
        &json!({ "Authorization": WEBHOOK_SECRET, "X-Team": "ops" }),
    )
    .await;
    let uri = format!("/api/notifications/channels/{id}");

    // A blank or null value keeps the stored one, a header left out is removed, and a new
    // path on the same host needs nothing entered again.
    let config = webhook_channel_config(
        "https://hooks.example.com/other-path",
        &json!({ "Authorization": "", "X-New": null }),
    );
    let req = json_request(
        "PUT",
        &uri,
        Some(json!({ "channel_type": "webhook", "config": config })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let updated = body_json(resp).await;
    assert!(!updated.to_string().contains(WEBHOOK_SECRET));
    assert_eq!(
        updated.get("webhook_headers"),
        Some(&json!([
            { "name": "Authorization", "has_value": true },
            { "name": "X-New", "has_value": false },
        ]))
    );
    let (_, headers) = stored_webhook_headers(&pool, &state, id).await;
    assert_eq!(
        headers,
        [
            stored_header("Authorization", Some(WEBHOOK_SECRET)),
            stored_header("X-New", None),
        ]
    );

    // No `headers` at all, or no config at all, leaves them untouched.
    let config = json!({ "url": "https://hooks.example.com/other-path" });
    for body in [
        json!({ "channel_type": "webhook", "config": config }),
        json!({ "enabled": false }),
    ] {
        let req = json_request("PUT", &uri, Some(body));
        assert_eq!(oneshot(&mut app, req).await.status(), StatusCode::OK);
        let (_, kept) = stored_webhook_headers(&pool, &state, id).await;
        assert_eq!(kept, headers);
    }

    let config = webhook_channel_config(
        "https://hooks.example.com/other-path",
        &json!({ "Authorization": "Bearer replaced" }),
    );
    let req = json_request(
        "PUT",
        &uri,
        Some(json!({ "channel_type": "webhook", "config": config })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !body_json(resp)
            .await
            .to_string()
            .contains("Bearer replaced")
    );
    let (_, headers) = stored_webhook_headers(&pool, &state, id).await;
    assert_eq!(
        headers,
        [stored_header("Authorization", Some("Bearer replaced"))]
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_webhook_new_host_requires_the_header_values_again() {
    let (pool, mut app, state) = authed_test_app_with_state().await;
    let (id, _) =
        create_webhook_channel(&mut app, &json!({ "Authorization": WEBHOOK_SECRET })).await;
    let uri = format!("/api/notifications/channels/{id}");

    for headers in [None, Some(json!({ "Authorization": "" }))] {
        let mut config = json!({ "url": "https://hooks.attacker.example/notify" });
        if let Some(headers) = headers {
            config
                .as_object_mut()
                .unwrap()
                .insert("headers".to_owned(), headers);
        }
        let req = json_request(
            "PUT",
            &uri,
            Some(json!({ "channel_type": "webhook", "config": config })),
        );
        assert_eq!(
            oneshot(&mut app, req).await.status(),
            StatusCode::BAD_REQUEST
        );
        let (config, headers) = stored_webhook_headers(&pool, &state, id).await;
        assert_eq!(
            config.get("url").and_then(Value::as_str),
            Some("https://hooks.example.com/notify")
        );
        assert_eq!(
            headers,
            [stored_header("Authorization", Some(WEBHOOK_SECRET))]
        );
    }

    let config = webhook_channel_config(
        "https://hooks.attacker.example/notify",
        &json!({ "Authorization": "Bearer entered-again" }),
    );
    let req = json_request(
        "PUT",
        &uri,
        Some(json!({ "channel_type": "webhook", "config": config })),
    );
    assert_eq!(oneshot(&mut app, req).await.status(), StatusCode::OK);
    let (_, headers) = stored_webhook_headers(&pool, &state, id).await;
    assert_eq!(
        headers,
        [stored_header("Authorization", Some("Bearer entered-again"))]
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_webhook_headers_are_never_stored_for_email_and_rejected_when_invalid() {
    let (pool, mut app) = authed_test_app().await;

    // An email config has no `headers` field, so a stray one is dropped when the request is
    // parsed: nothing of it is stored or returned.
    let mut email = email_channel_config("smtp.example.com", None);
    email.as_object_mut().unwrap().insert(
        "headers".to_owned(),
        json!({ "Authorization": WEBHOOK_SECRET }),
    );
    let req = json_request(
        "POST",
        "/api/notifications/channels",
        Some(json!({ "name": "email-with-headers", "channel_type": "email", "config": email })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = body_json(resp).await;
    assert!(!created.to_string().contains(WEBHOOK_SECRET));
    assert_eq!(created.get("webhook_headers"), Some(&json!([])));
    let stored =
        sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM notification_channel_headers"#)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored, 0);
    let config = sqlx::query_scalar!("SELECT config FROM notification_channels")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!config.to_string().contains(WEBHOOK_SECRET));

    let req = json_request(
        "POST",
        "/api/notifications/channels",
        Some(json!({
            "name": "bad-header",
            "channel_type": "webhook",
            "config": webhook_channel_config(
                "https://hooks.example.com/notify",
                &json!({ "X-Token": "hunter2\r\nX-Injected: 1" }),
            ),
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(!body_json(resp).await.to_string().contains("hunter2"));
    let count = sqlx::query_scalar!(r#"SELECT COUNT(*) AS "count!" FROM notification_channels"#)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_tunnels_list() {
    let mut app = authed_app().await;

    let req = get_request("/api/tunnels");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert!(body.is_array());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_tunnel_create() {
    let (pool, mut app) = authed_test_app().await;

    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, display_name, agent_token_hash) VALUES ('tunnel-host', \
         'Tunnel Host', 'fakehash') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let req = json_request(
        "POST",
        "/api/tunnels",
        Some(json!({
            "agent_id": agent_id,
            "ssh_host": "remote.example.com",
            "ssh_user": "backup",
            "ssh_port": 22,
            "tunnel_port": 2222,
            "enabled": false
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = body_json(resp).await;
    assert_eq!(body.get("ssh_host").unwrap(), "remote.example.com");
    assert_eq!(body.get("tunnel_port").unwrap(), 2222);
}

/// Only an admin may scan or accept a tunnel's host key: the refusal comes
/// before anything is looked up, so the tunnel need not exist.
#[sqlx::test(migrations = "./migrations")]
#[ignore = "requires DATABASE_URL"]
async fn a_tunnels_host_key_is_admin_only(pool: PgPool) {
    let session = insert_session_with_role(&pool, "tunnel-key-viewer", true).await;
    let mut app = build_test_app(pool);
    let key = json!({ "ssh_host": "nas.lan", "ssh_port": 22, "host_key": IMPORT_HOST_KEY });

    for uri in [
        "/api/tunnels/1/ssh-host-key/scan",
        "/api/tunnels/1/ssh-host-key",
    ] {
        let resp = oneshot(&mut app, request_as("POST", uri, &session, Some(&key))).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_agent() {
    let mut app = authed_app().await;

    let req = json_request(
        "POST",
        "/api/agents",
        Some(json!({ "hostname": "to-delete" })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    let req = delete_request("/api/agents/to-delete");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let req = get_request("/api/agents/to-delete");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_update() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "update-repo").await;

    let req = json_request(
        "PUT",
        &format!("/api/repos/{repo_id}"),
        Some(json!({
            "repo_path": "/backups/test",
            "ssh_host": "storage.local",
            "compression": "zstd"
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("compression").unwrap(), "zstd,3");
}

/// Saves a repository inserted by [`insert_test_repo`] with `changes` on top of
/// its address, and returns the sync schedule the response reports, checked
/// against the one the repository reads back with.
#[cfg(test)]
async fn save_sync_schedule(app: &mut Router, repo_id: i64, changes: Value) -> Value {
    let uri = format!("/api/repos/{repo_id}");
    let address = json!({ "repo_path": "/backups/test", "ssh_host": "storage.local" });
    let resp = oneshot(
        app,
        json_request("PUT", &uri, Some(merged(address, changes))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let saved = body_json(resp).await;
    let read_back = body_json(oneshot(app, get_request(&uri)).await).await;
    let sync_schedule = saved.get("sync_schedule").unwrap();
    assert_eq!(read_back.get("sync_schedule"), Some(sync_schedule));
    sync_schedule.clone()
}

/// A string sets the sync schedule, leaving the field out keeps it, and `null`
/// clears it.
#[sqlx::test(migrations = "./migrations")]
async fn test_repo_update_sets_keeps_and_clears_sync_schedule(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let repo_id = insert_test_repo(&pool, "sync-schedule-repo").await;

    let set = json!({ "sync_schedule": "0 5 * * *" });
    assert_eq!(
        save_sync_schedule(&mut app, repo_id, set).await,
        "0 5 * * *"
    );
    assert_eq!(
        save_sync_schedule(&mut app, repo_id, json!({ "name": "renamed" })).await,
        "0 5 * * *",
        "leaving the field out must keep the schedule"
    );
    assert_eq!(
        save_sync_schedule(&mut app, repo_id, json!({ "sync_schedule": null })).await,
        Value::Null,
        "null must switch the schedule off"
    );
    assert_eq!(
        save_sync_schedule(&mut app, repo_id, json!({ "name": "again" })).await,
        Value::Null,
        "a later save without the field must leave it off"
    );
}

/// A repository whose sync is overdue is left alone by the running scheduler
/// once its sync schedule is switched off.
#[sqlx::test(migrations = "./migrations")]
async fn test_scheduler_skips_repo_after_sync_is_switched_off(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;
    let (mut app, state) = build_test_app_with_state(pool.clone());
    let repo_id = insert_test_repo(&pool, "sync-off-repo").await;
    // Never synced, so an every-minute schedule is due at once.
    let due = json!({ "sync_schedule": "* * * * *" });
    save_sync_schedule(&mut app, repo_id, due).await;
    save_sync_schedule(&mut app, repo_id, json!({ "sync_schedule": null })).await;

    server::scheduler::run_repo_sync(
        &pool,
        &state.encryption_key,
        &state.ui_broadcast,
        &state.repo_op_tracker,
        &state.repo_lock,
        &state.background_task_tracker,
        &state.task_registry,
    )
    .await;

    assert!(
        !state.repo_op_tracker.any_active().await,
        "a repository with sync switched off must not be synced"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_accept_ssh_host_key() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "accept-host-key-repo").await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    // Stored as `algorithm base64`, without the comment it was accepted with.
    let ssh_host_key =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFBNcbprxcCBe2J4jOg+0kVX/zutBM1qj+LlLjN1dY+B";

    let req = json_request(
        "POST",
        &format!("/api/repo-hosts/{repo_host_id}/ssh-host-key"),
        Some(json!({ "ssh_host_key": format!("{ssh_host_key} root@nas") })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("ssh_host_key").unwrap(), ssh_host_key);

    let stored: Option<String> = sqlx::query_scalar(
        "SELECT h.ssh_host_key FROM repos r JOIN repo_hosts h ON h.id = r.repo_host_id WHERE r.id \
         = $1",
    )
    .bind(repo_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored.as_deref(), Some(ssh_host_key));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_delete() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "delete-repo").await;

    let req = delete_request(&format!("/api/repos/{repo_id}"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let req = get_request(&format!("/api/repos/{repo_id}"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_list_archives_deduplicates_archive_names() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "archive-list-repo").await;
    let agent_id = insert_test_agent(&pool, "archive-host").await;

    for (started_at, finished_at, original_size, archive_name) in [
        (
            "2026-06-01T10:00:00Z",
            "2026-06-01T10:05:00Z",
            100i64,
            "dup-archive",
        ),
        (
            "2026-06-02T10:00:00Z",
            "2026-06-02T10:05:00Z",
            200i64,
            "dup-archive",
        ),
        (
            "2026-06-03T10:00:00Z",
            "2026-06-03T10:05:00Z",
            300i64,
            "unique-archive",
        ),
    ] {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             original_size, compressed_size, deduplicated_size, repo_unique_csize, \
             files_processed, duration_secs, error_message, warnings, borg_version, matched, \
             archive_name, borg_command) VALUES ($1, $2, $3, $4, 'success', $5, $6, $7, $8, $9, \
             $10, NULL, ARRAY[]::text[], NULL, true, $11, NULL)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(started_at.parse::<Timestamp>().unwrap())
        .bind(finished_at.parse::<Timestamp>().unwrap())
        .bind(original_size)
        .bind(original_size - 10)
        .bind(original_size - 20)
        .bind(original_size - 30)
        .bind(original_size - 40)
        .bind(original_size - 50)
        .bind(archive_name)
        .execute(&pool)
        .await
        .unwrap();
    }

    let req = get_request(&format!("/api/repos/{repo_id}/archives"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let archives = body.as_array().unwrap();
    assert_eq!(archives.len(), 2);
    assert_eq!(
        archives.first().unwrap().get("name").unwrap(),
        "unique-archive"
    );
    assert_eq!(
        archives.first().unwrap().get("start").unwrap(),
        "2026-06-03T10:00:00.000000Z"
    );
    assert_eq!(archives.get(1).unwrap().get("name").unwrap(), "dup-archive");
    assert_eq!(
        archives.get(1).unwrap().get("start").unwrap(),
        "2026-06-02T10:00:00.000000Z"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_list_archives_names_the_schedule_that_created_each() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "archive-schedule-repo").await;
    let agent_id = insert_test_agent(&pool, "schedule-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    for (started_at, archive_name, schedule) in [
        ("2026-06-01T10:00:00Z", "by-hand", None),
        ("2026-06-02T10:00:00Z", "by-schedule", Some(schedule_id)),
    ] {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             original_size, compressed_size, deduplicated_size, repo_unique_csize, \
             files_processed, duration_secs, warnings, matched, archive_name, schedule_id) VALUES \
             ($1, $2, $3, $3, 'success', 0, 0, 0, 0, 0, 0, ARRAY[]::text[], true, $4, $5)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(started_at.parse::<Timestamp>().unwrap())
        .bind(archive_name)
        .bind(schedule)
        .execute(&pool)
        .await
        .unwrap();
    }

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/repos/{repo_id}/archives")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let archives = body.as_array().unwrap();
    assert_eq!(archives.len(), 2);
    let by_schedule = archives.first().unwrap();
    assert_eq!(by_schedule.get("name").unwrap(), "by-schedule");
    assert_eq!(by_schedule.get("schedule_id").unwrap(), schedule_id);
    let by_hand = archives.get(1).unwrap();
    assert_eq!(by_hand.get("name").unwrap(), "by-hand");
    assert!(by_hand.get("schedule_id").is_none());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_system_mode_reports_the_configured_mode_without_a_session() {
    let pool = setup_pool().await;
    let mode_request = || {
        Request::builder()
            .uri("/api/system/mode")
            .body(Body::empty())
            .unwrap()
    };

    let mut app = build_test_app(pool.clone());
    let resp = oneshot(&mut app, mode_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.get("mode").unwrap(), "server");

    let state = server::AppState {
        deployment_mode: shared::types::DeploymentMode::Desktop,
        cookie_security: server::cookies::CookieSecurity::default(),
        ..build_test_state(pool)
    };
    let mut app = test_app_core_routes().with_state(state);
    let resp = oneshot(&mut app, mode_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.get("mode").unwrap(), "desktop");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_health_reports_background_tasks_in_flight() {
    let pool = setup_pool().await;
    let (mut app, state) = build_test_app_with_state(pool);

    let health_request = || {
        Request::builder()
            .uri("/api/health")
            .body(Body::empty())
            .unwrap()
    };

    let resp = oneshot(&mut app, health_request()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("status").unwrap(), "ok");
    assert_eq!(body.get("background_ops_in_flight").unwrap(), false);

    let guard = state.background_task_tracker.begin();
    let body = body_json(oneshot(&mut app, health_request()).await).await;
    assert_eq!(
        body.get("background_ops_in_flight").unwrap(),
        true,
        "a running background task must be reported as in flight"
    );

    drop(guard);
    let body = body_json(oneshot(&mut app, health_request()).await).await;
    assert_eq!(body.get("background_ops_in_flight").unwrap(), false);
}

/// Starts a sync of `repo_id`, waits for its import to finish and returns the
/// repository as it then reads.
#[cfg(test)]
async fn sync_repo_until_imported(
    app: &mut Router,
    pool: &PgPool,
    repo_id: i64,
) -> server::db::RepoWithStatsRow {
    let req = json_request("POST", &format!("/api/repos/{repo_id}/sync"), None);
    let resp = oneshot(app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::ACCEPTED,
        "sync should be accepted immediately, got {}",
        resp.status()
    );

    wait_for_import_completion(pool, repo_id).await;

    server::db::get_repo_with_stats(pool, repo_id)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_repo_unreachable_returns_error_and_clears_importing() {
    // sync_repo now accepts the sync request immediately (202) and runs the
    // actual sync in a background task. The test verifies that the background
    // task clears importing and stores the error message.
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let repo_id = insert_test_repo(&pool, "sync-accepted-repo").await;

    let stats = sync_repo_until_imported(&mut app, &pool, repo_id).await;
    assert!(
        !stats.importing,
        "importing should be cleared after sync fails"
    );
    assert!(
        stats.import_error.is_some(),
        "import_error should be set after sync fails"
    );

    // The sync/import runs as a tracked background task that acquires the repo
    // lock and runs borg. Wait for it rather than letting it run on into the
    // next test, where it would race that test's own borg calls.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_mins(1))
        .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_repo_times_out_on_hanging_borg_and_clears_importing() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    // A borg that never returns must not hang the import forever.
    let (_borg_dir, _borg_guard) = install_hanging_borg().await;
    server::db::set_setting(&pool, "borg_query_timeout_secs", "1")
        .await
        .unwrap();

    let (mut app, state) = build_test_app_with_state(pool.clone());
    let repo_id = insert_test_repo(&pool, "hanging-borg-repo").await;

    let started = std::time::Instant::now();
    let req = json_request("POST", &format!("/api/repos/{repo_id}/sync"), None);
    let resp = oneshot(&mut app, req).await;
    let elapsed = started.elapsed();

    assert_eq!(
        resp.status(),
        StatusCode::ACCEPTED,
        "sync should be accepted immediately, got {}",
        resp.status()
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "sync should return quickly, took {elapsed:?}"
    );

    wait_for_import_completion(&pool, repo_id).await;
    // The wait above only polls the `importing` DB flag, which
    // `handle_repo_sync_failure` clears from inside the task's `tokio::select!`
    // while `finish_server_sync_task` still has to run. Waiting on the tracker
    // keeps the task from running on into the next test.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_mins(1))
        .await;

    let stats = server::db::get_repo_with_stats(&pool, repo_id)
        .await
        .unwrap();
    assert!(
        !stats.importing,
        "importing must be cleared after a timeout"
    );
    assert!(
        stats.import_error.is_some(),
        "import_error should be set after a timeout"
    );
}

/// What borg prints for `list --json-lines`: a file and a directory under `etc`, a file
/// elsewhere, a line with no readable mtime, and a line that is not JSON at all.
#[cfg(test)]
const LISTED_LINES: &str = concat!(
    r#"{"path":"etc/hosts","type":"-","size":214,"mtime":"2026-03-04T05:06:07.123456"}"#,
    "\n",
    r#"{"path":"etc","type":"d","size":0,"mtime":"2026-03-04T05:00:00Z"}"#,
    "\n",
    r#"{"path":"srv/data.txt","type":"-","size":9,"mtime":"2026-03-05T00:00:00+01:00"}"#,
    "\n",
    r#"{"path":"srv/no-time.txt","type":"-","size":1}"#,
    "\n",
    "this line is not json",
);

/// The field `key` of a JSON object, which the test knows is there.
#[cfg(test)]
fn field<'a>(value: &'a Value, key: &str) -> &'a Value {
    value.get(key).unwrap()
}

/// The `index`th item of a JSON array, which the test knows is there.
#[cfg(test)]
fn item(items: &[Value], index: usize) -> &Value {
    items.get(index).unwrap()
}

/// A search of one archive reads borg's listing, drops lines that are not JSON, keeps the
/// entries under the requested prefix, and gives an entry without a readable time the epoch.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_search_archive_reads_borgs_listing() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;
    let (_borg_dir, _borg_guard) = install_fake_borg("{}", "{}", "{}", "", LISTED_LINES).await;
    let mut app = build_test_app(pool.clone());
    let repo_id = insert_test_repo(&pool, "search-repo").await;

    let all = oneshot(
        &mut app,
        get_request(&format!(
            "/api/repos/{repo_id}/archives/daily-1/search?pattern=*"
        )),
    )
    .await;
    assert_eq!(all.status(), StatusCode::OK);
    let body = body_json(all).await;
    assert_eq!(
        field(&body, "total_matched"),
        4,
        "the line that is not JSON is skipped"
    );
    let items = field(&body, "items").as_array().unwrap();
    assert_eq!(field(item(items, 0), "path"), "etc/hosts");
    assert_eq!(
        field(item(items, 0), "mtime"),
        "2026-03-04T05:06:07.123456Z"
    );
    assert_eq!(
        field(item(items, 2), "mtime"),
        "2026-03-04T23:00:00Z",
        "an offset is read as the same instant"
    );
    assert_eq!(
        field(item(items, 3), "mtime"),
        "1970-01-01T00:00:00Z",
        "no mtime is the epoch"
    );

    let under_etc = oneshot(
        &mut app,
        get_request(&format!(
            "/api/repos/{repo_id}/archives/daily-1/search?pattern=*&path_prefix=etc"
        )),
    )
    .await;
    assert_eq!(under_etc.status(), StatusCode::OK);
    assert_eq!(field(&body_json(under_etc).await, "total_matched"), 2);
}

/// A search across archives lists them, searches each, and reports a path once however
/// many archives hold it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_cross_archive_search_lists_each_path_once() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;
    let archives = r#"{"archives": [
        {"name": "daily-1", "start": "2026-03-04T02:00:00"},
        {"name": "daily-2", "start": "2026-03-05T02:00:00"}
    ]}"#;
    let (_borg_dir, _borg_guard) = install_fake_borg(archives, "{}", "{}", "", LISTED_LINES).await;
    let mut app = build_test_app(pool.clone());
    let repo_id = insert_test_repo(&pool, "cross-search-repo").await;

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/repos/{repo_id}/search?pattern=*")),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(field(&body, "total_archives_searched"), 2);
    let items = field(&body, "items").as_array().unwrap();
    assert_eq!(items.len(), 4, "each path once, not once per archive");
    assert_eq!(field(item(items, 0), "path"), "etc");
    assert_eq!(field(item(items, 0), "mtime"), "2026-03-04T05:00:00Z");
    assert_eq!(
        field(item(items, 1), "archive_name"),
        "daily-2",
        "the newest archive reports the path"
    );
}

/// Builds the test app on `pool` with an agent `hostname` that backed up to a
/// new repository `repo_name`, creating its archive `delete-me`. Returns the
/// app, its state and the repository's id.
#[cfg(test)]
async fn app_with_deletable_archive(
    pool: &PgPool,
    hostname: &str,
    repo_name: &str,
) -> (Router, server::AppState, i64) {
    let (app, state) = build_test_app_with_state(pool.clone());
    let agent_id = insert_test_agent(pool, hostname).await;
    let repo_id = insert_test_repo(pool, repo_name).await;
    insert_archive_report(pool, agent_id, repo_id, "delete-me").await;
    (app, state, repo_id)
}

/// Asks the API to delete `archive_name` from `repo_id`, which it accepts to run in the background.
#[cfg(test)]
async fn request_archive_delete(app: &mut Router, repo_id: i64, archive_name: &str) {
    let req = delete_request(&format!("/api/repos/{repo_id}/archives/{archive_name}"));
    let resp = oneshot(app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
}

/// How many archive deletions from `repo_id` the audit log holds.
#[cfg(test)]
async fn delete_archive_audit_rows(pool: &PgPool, repo_id: i64) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE action = 'delete_archive' AND target_id = $1",
    )
    .bind(repo_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Waits up to `within` for the audit log to hold `expected` archive deletions from `repo_id`.
#[cfg(test)]
async fn wait_for_delete_archive_audits(
    pool: &PgPool,
    repo_id: i64,
    expected: i64,
    within: std::time::Duration,
) -> Result<(), tokio::time::error::Elapsed> {
    tokio::time::timeout(within, async {
        while delete_archive_audit_rows(pool, repo_id).await != expected {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
}

/// The next message on the UI broadcast channel, skipping over any lag.
#[cfg(test)]
async fn next_ui_broadcast(
    ws_rx: &mut tokio::sync::broadcast::Receiver<shared::protocol::ServerToUi>,
) -> shared::protocol::ServerToUi {
    loop {
        match ws_rx.recv().await {
            Ok(m) => return m,
            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
            Err(e) => panic!("ui broadcast channel closed unexpectedly: {e}"),
        }
    }
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_archive_runs_in_background() {
    use tokio::time::Duration;

    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let (_borg_dir, _borg_guard) = install_empty_fake_borg().await;

    let (mut app, state, repo_id) =
        app_with_deletable_archive(&pool, "del-host", "delete-archive-repo").await;
    let delete_archive_id: i64 = sqlx::query_scalar(
        "INSERT INTO archives (repo_id, name) VALUES ($1, $2) ON CONFLICT (repo_id, name) DO \
         UPDATE SET name = EXCLUDED.name RETURNING id",
    )
    .bind(repo_id)
    .bind("delete-me")
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO archive_index_jobs (archive_id, status) VALUES ($1, 'done') ON CONFLICT DO \
         NOTHING",
    )
    .bind(delete_archive_id)
    .execute(&pool)
    .await
    .unwrap();

    request_archive_delete(&mut app, repo_id, "delete-me").await;

    // Waiting for the audit entry confirms the borg delete and DB cleanup ran.
    // It is not the end of the task, though: finalize_archive_deletion goes on
    // to refresh the archive list and clear the import-progress state after
    // writing it, which is why the tracker wait at the end of this test is what
    // actually bounds the task.
    wait_for_delete_archive_audits(&pool, repo_id, 1, Duration::from_secs(10))
        .await
        .expect("background deletion should write an audit entry for this repo");

    let remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE repo_id = $1 AND archive_name = $2",
    )
    .bind(repo_id)
    .bind("delete-me")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0, "the archive report should be removed");

    let index_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM archive_index_jobs j JOIN archives a ON a.id = j.archive_id WHERE \
         a.repo_id = $1 AND a.name = $2",
    )
    .bind(repo_id)
    .bind("delete-me")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        index_rows, 0,
        "index job rows should be removed with the archive"
    );

    // The archive deletion runs as a tracked background task whose tail (the
    // post-delete archive-list refresh) continues past the audit-log write.
    // Wait for the task itself rather than for one of its intermediate side
    // effects, so the runtime can't tear down mid-flight.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_archive_runs_compact_afterwards() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let (borg_dir, _borg_guard) = install_empty_fake_borg().await;

    let (mut app, state, repo_id) =
        app_with_deletable_archive(&pool, "compact-host", "delete-archive-compact-repo").await;

    request_archive_delete(&mut app, repo_id, "delete-me").await;

    // A single delete should trigger exactly one compact once it finishes.
    let count = wait_for_calls_log_count(&borg_dir, "compact", 1).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let settled = wait_for_calls_log_count(&borg_dir, "compact", count).await;
    assert_eq!(
        settled, 1,
        "exactly one compact should run after a single archive delete"
    );

    // The archive deletion runs as a tracked background task whose tail (the
    // post-delete archive-list refresh) continues past the audit-log write.
    // Wait for the task itself rather than for one of its intermediate side
    // effects, so the runtime can't tear down mid-flight.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

#[cfg(test)]
/// Deletes the archive `delete-me` of a new repository named `repo_name`
/// through the API, with a fake borg whose `fail_env` subcommand exits 2, and
/// returns once the request is accepted. The caller holds the returned fake
/// borg until the deletion it started has finished.
async fn delete_archive_with_failing_borg(
    pool: &PgPool,
    fail_env: &'static str,
    repo_name: &str,
) -> FailingBorgDelete {
    let fake_borg = install_empty_fake_borg().await;
    set_fake_borg_switch(fake_borg.0.path(), fail_env, "2").await;

    let (mut app, state, repo_id) =
        app_with_deletable_archive(pool, &format!("{repo_name}-host"), repo_name).await;

    request_archive_delete(&mut app, repo_id, "delete-me").await;
    FailingBorgDelete {
        state,
        repo_id,
        _fake_borg: fake_borg,
    }
}

#[cfg(test)]
/// A deletion [`delete_archive_with_failing_borg`] started, and the fake borg
/// it runs against.
struct FailingBorgDelete {
    state: server::AppState,
    repo_id: i64,
    _fake_borg: (TempDir, BorgBinaryGuard),
}

#[cfg(test)]
/// Waits for the system events of `event_type` about `repo_id` and returns
/// how many there are.
async fn wait_for_repo_system_events(pool: &PgPool, event_type: &str, repo_id: i64) -> i64 {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let rows: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM system_events WHERE event_type = $1 AND repo_id = $2",
            )
            .bind(event_type)
            .bind(repo_id)
            .fetch_one(pool)
            .await
            .unwrap();
            if rows > 0 {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {event_type} system event about repo {repo_id}"))
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_archive_logs_system_event_when_compact_fails() {
    use tokio::time::Duration;

    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;
    sqlx::query("DELETE FROM system_events WHERE event_type = 'archive_compact_failed'")
        .execute(&pool)
        .await
        .unwrap();
    let deletion = delete_archive_with_failing_borg(
        &pool,
        "FAKE_BORG_COMPACT_EXIT",
        "delete-archive-compact-fail-repo",
    )
    .await;
    let repo_id = deletion.repo_id;

    // The delete itself must still succeed even though the compact that
    // follows it fails.
    wait_for_delete_archive_audits(&pool, repo_id, 1, Duration::from_secs(10))
        .await
        .expect("the delete should complete even though the follow-up compact fails");

    let event_rows = wait_for_repo_system_events(&pool, "archive_compact_failed", repo_id).await;
    assert_eq!(event_rows, 1);

    // The archive deletion runs as a tracked background task whose tail (the
    // post-delete archive-list refresh) continues past the audit-log write.
    // Wait for the task itself rather than for one of its intermediate side
    // effects, so the runtime can't tear down mid-flight.
    deletion
        .state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

/// A borg delete that fails records an `archive_delete_failed` event about
/// the repository.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn a_failed_archive_delete_logs_a_system_event_about_its_repository() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;
    let deletion = delete_archive_with_failing_borg(
        &pool,
        "FAKE_BORG_DELETE_EXIT",
        "delete-archive-delete-fail-repo",
    )
    .await;

    let event_rows =
        wait_for_repo_system_events(&pool, "archive_delete_failed", deletion.repo_id).await;
    assert_eq!(event_rows, 1);
    deletion
        .state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_archive_finishes_when_post_delete_refresh_fails() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let empty_list = r#"{"archives": []}"#;
    let (borg_dir, _borg_guard) = install_fake_borg(empty_list, empty_list, "{}", "", "").await;

    // Every `borg list` fails with a non-lock error, so the post-delete
    // archive-list refresh fails on its first attempt instead of retrying.
    set_fake_borg_switch(borg_dir.path(), "FAKE_BORG_LIST_EXIT", "2").await;

    let (mut app, state, repo_id) = app_with_deletable_archive(
        &pool,
        "refresh-fail-host",
        "delete-archive-refresh-fail-repo",
    )
    .await;

    request_archive_delete(&mut app, repo_id, "delete-me").await;

    // The failed refresh must not stop the deletion from finishing: the
    // compact that follows it still runs.
    wait_for_calls_log_count(&borg_dir, "list", 1).await;
    wait_for_calls_log_count(&borg_dir, "compact", 1).await;
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;

    let calls = tokio::fs::read_to_string(borg_dir.path().join("calls.log"))
        .await
        .unwrap();
    let list_calls = calls.lines().filter(|line| *line == "list").count();
    assert_eq!(
        list_calls, 1,
        "a non-lock list failure should not be retried"
    );

    let audit_rows = delete_archive_audit_rows(&pool, repo_id).await;
    assert_eq!(audit_rows, 1, "the delete should still be audited");

    let remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE repo_id = $1 AND archive_name = $2",
    )
    .bind(repo_id)
    .bind("delete-me")
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0, "the archive report should still be removed");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_archive_transitions_straight_to_compact_without_a_stale_drained_broadcast() {
    use tokio::time::{Duration, timeout};

    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let (_borg_dir, _borg_guard) = install_empty_fake_borg().await;

    let (mut app, state, repo_id) = app_with_deletable_archive(
        &pool,
        "broadcast-order-host",
        "delete-archive-broadcast-order-repo",
    )
    .await;
    let mut ws_rx = state.ui_broadcast.subscribe();

    request_archive_delete(&mut app, repo_id, "delete-me").await;

    // Collect every RepoOpChanged kind broadcast for this repo (as
    // Option<RepoOpKind>, None meaning "op cleared") until the compact
    // phase begins.
    let mut kinds: Vec<Option<shared::protocol::RepoOpKind>> = Vec::new();
    timeout(Duration::from_secs(10), async {
        loop {
            let msg = next_ui_broadcast(&mut ws_rx).await;
            if let shared::protocol::ServerToUi::RepoOpChanged { repo_id: rid, op } = msg
                && rid == repo_id
            {
                let kind = op.map(|o| o.kind);
                let reached_compact = kind == Some(shared::protocol::RepoOpKind::CompactRepo);
                kinds.push(kind);
                if reached_compact {
                    return;
                }
            }
        }
    })
    .await
    .expect("should observe the delete phase transition into the compact phase");

    let delete_idx = kinds
        .iter()
        .position(|k| *k == Some(shared::protocol::RepoOpKind::DeleteArchive))
        .expect("should have broadcast a delete_archive op");
    let compact_idx = kinds
        .iter()
        .position(|k| *k == Some(shared::protocol::RepoOpKind::CompactRepo))
        .expect("should have broadcast a compact_repo op");

    // A `None` here would tell clients this repo's delete queue has fully
    // drained while the compact that follows this very delete hasn't even
    // started yet - wiping every archive's client-side "deleting" state
    // prematurely (see PR #410 review).
    assert!(
        !kinds
            .get(delete_idx..compact_idx)
            .expect("delete_idx and compact_idx should be valid bounds into kinds")
            .contains(&None),
        "no RepoOpChanged with a cleared op should be broadcast between the delete and compact \
         phases of the same archive deletion, got {kinds:?}"
    );

    // The archive deletion runs as a tracked background task whose tail (the
    // post-delete archive-list refresh) continues past the audit-log write.
    // Wait for the task itself rather than for one of its intermediate side
    // effects, so the runtime can't tear down mid-flight.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

/// The exact race a follow-up review flagged: when a repo has no operation
/// already active, `enqueue()` alone never sets `active`, so a broadcast
/// fired right after it (before the spawned task's `begin()` runs) carries
/// `op: None` - indistinguishable to clients from "this repo's delete queue
/// has fully drained". The frontend clears its per-archive "deleting" state
/// on exactly that signal, so a client that had just set its own "deleting"
/// state for the archive it asked to delete could see it wiped out by this
/// stale broadcast a moment later. The fix is to skip the enqueue-time
/// broadcast entirely when nothing was already active, since the spawned
/// task's `begin()` broadcasts the real `delete_archive` state moments
/// later regardless.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_archive_does_not_broadcast_a_drained_op_before_it_ever_begins() {
    use tokio::time::{Duration, timeout};

    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let (_borg_dir, _borg_guard) = install_empty_fake_borg().await;

    let (mut app, state, repo_id) = app_with_deletable_archive(
        &pool,
        "enqueue-broadcast-host",
        "delete-archive-enqueue-broadcast-repo",
    )
    .await;
    let mut ws_rx = state.ui_broadcast.subscribe();

    request_archive_delete(&mut app, repo_id, "delete-me").await;

    // The first RepoOpChanged broadcast for this repo must already report
    // the delete as active - never a cleared (`None`) op sent while it was
    // merely queued.
    let first_kind = timeout(Duration::from_secs(10), async {
        loop {
            let msg = next_ui_broadcast(&mut ws_rx).await;
            if let shared::protocol::ServerToUi::RepoOpChanged { repo_id: rid, op } = msg
                && rid == repo_id
            {
                return op.map(|o| o.kind);
            }
        }
    })
    .await
    .expect("should observe a RepoOpChanged broadcast for this repo");

    assert_eq!(
        first_kind,
        Some(shared::protocol::RepoOpKind::DeleteArchive),
        "the first RepoOpChanged broadcast for a freshly queued delete must not report a cleared \
         op - a client that just marked this archive as deleting client-side would see that state \
         wiped out by a stale 'nothing happening' signal"
    );

    // The archive deletion runs as a tracked background task whose tail (the
    // post-delete archive-list refresh) continues past the broadcasts asserted
    // above. Wait for the task itself, so it can't run on into the next test.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_archive_broadcasts_archive_deleted_before_data_changed() {
    use tokio::time::{Duration, timeout};

    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let (_borg_dir, _borg_guard) = install_empty_fake_borg().await;

    let (mut app, state, repo_id) = app_with_deletable_archive(
        &pool,
        "archive-deleted-host",
        "archive-deleted-broadcast-repo",
    )
    .await;
    let mut ws_rx = state.ui_broadcast.subscribe();

    request_archive_delete(&mut app, repo_id, "delete-me").await;

    // The precise ArchiveDeleted event must name the deleted archive and
    // arrive before the generic DataChanged refresh signal - a client
    // reacting to it directly shouldn't have to wait on (or race) the
    // broader refetch-and-diff path.
    let (archive_deleted_at, data_changed_at) = timeout(Duration::from_secs(10), async {
        let mut archive_deleted_at = None;
        let mut data_changed_at = None;
        let mut position = 0usize;
        loop {
            let msg = next_ui_broadcast(&mut ws_rx).await;
            match msg {
                shared::protocol::ServerToUi::ArchiveDeleted {
                    repo_id: rid,
                    archive_name,
                } if rid == repo_id => {
                    assert_eq!(archive_name, "delete-me");
                    archive_deleted_at = Some(position);
                }
                shared::protocol::ServerToUi::DataChanged if archive_deleted_at.is_some() => {
                    data_changed_at = Some(position);
                }
                _ => {}
            }
            if let (Some(a), Some(d)) = (archive_deleted_at, data_changed_at) {
                return (a, d);
            }
            position += 1;
        }
    })
    .await
    .expect("should observe both ArchiveDeleted and a subsequent DataChanged");

    assert!(
        archive_deleted_at < data_changed_at,
        "ArchiveDeleted should broadcast before DataChanged"
    );

    // The archive deletion runs as a tracked background task whose tail (the
    // post-delete archive-list refresh) continues past the broadcasts asserted
    // above. Wait for the task itself, so it can't run on into the next test.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_multiple_archives_queues_without_conflict() {
    use tokio::time::Duration;

    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let (borg_dir, _borg_guard) = install_empty_fake_borg().await;

    let (mut app, state) = build_test_app_with_state(pool.clone());
    let agent_id = insert_test_agent(&pool, "multi-del").await;
    let repo_id = insert_test_repo(&pool, "multi-delete-repo").await;

    let names = ["arch-a", "arch-b", "arch-c"];
    for name in names {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             matched, archive_name) VALUES ($1, $2, NOW(), NOW(), 'success', true, $3)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(name)
        .execute(&pool)
        .await
        .unwrap();
    }

    // Fire all deletions back to back; none should be rejected with a conflict.
    for name in names {
        let req = delete_request(&format!("/api/repos/{repo_id}/archives/{name}"));
        let resp = oneshot(&mut app, req).await;
        assert_eq!(
            resp.status(),
            StatusCode::ACCEPTED,
            "concurrent deletes should be queued, not rejected"
        );
    }

    wait_for_delete_archive_audits(
        &pool,
        repo_id,
        i64::try_from(names.len()).unwrap_or(i64::MAX),
        Duration::from_secs(15),
    )
    .await
    .expect("all queued deletions should eventually complete");

    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM backup_reports WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0, "every queued archive should be deleted");

    // Each queued delete runs its own compact once it completes.
    let count = wait_for_calls_log_count(&borg_dir, "compact", names.len()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let settled = wait_for_calls_log_count(&borg_dir, "compact", count).await;
    assert_eq!(
        settled,
        names.len(),
        "each successful delete in the batch should trigger its own compact"
    );

    // Three deletions are dispatched here, each a tracked background task
    // whose tail (the post-delete archive-list refresh) outlives the compact
    // log entry asserted above. Wait for all three, so none runs on into the
    // next test.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_repo_returns_409_when_already_importing() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "sync-conflict-repo").await;

    // pre-set importing = true to simulate in-progress sync
    server::db::set_repo_importing(&pool, repo_id, true)
        .await
        .unwrap();

    let req = json_request("POST", &format!("/api/repos/{repo_id}/sync"), None);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    // flag must still be true (we didn't touch it)
    let importing: bool =
        sqlx::query_scalar("SELECT importing FROM repo_import_state WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        importing,
        "importing should remain true after rejected sync"
    );
}

/// Inserts a completed backup report, archive, and fully-indexed archive
/// files/paths for a stale archive that a sync should prune away.
#[cfg(test)]
async fn insert_stale_archive_with_index(pool: &PgPool, agent_id: i64, repo_id: i64) {
    let stale_started_at = Timestamp::now().checked_sub(shared::time::days(1)).unwrap();
    let stale_finished_at = stale_started_at
        .checked_add(shared::time::minutes(5))
        .unwrap();
    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
         status, original_size, compressed_size, deduplicated_size, repo_unique_csize, \
         files_processed, duration_secs, error_message, warnings, borg_version, matched, \
         archive_name, borg_command) VALUES ($1, $2, NULL, $3, $4, 'success', 10, 5, 5, 5, 1, \
         300, NULL, '{}'::text[], NULL, true, $5, NULL)",
    )
    .bind(agent_id)
    .bind(repo_id)
    .bind(stale_started_at)
    .bind(stale_finished_at)
    .bind("stale-archive")
    .execute(pool)
    .await
    .unwrap();
    let stale_archive_id: i64 =
        sqlx::query_scalar("INSERT INTO archives (repo_id, name) VALUES ($1, $2) RETURNING id")
            .bind(repo_id)
            .bind("stale-archive")
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO archive_index_jobs (archive_id, status, file_count) VALUES ($1, 'done', 1)",
    )
    .bind(stale_archive_id)
    .execute(pool)
    .await
    .unwrap();
    // Only directories get an archive_paths row; file names live inside the blob.
    let root_path_id: i64 = sqlx::query_scalar(
        "INSERT INTO archive_paths (repo_id, path) VALUES ($1, $2) RETURNING id",
    )
    .bind(repo_id)
    .bind("")
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO archive_dirs (archive_id, dir_path_id, chunk_no, entries) VALUES ($1, $2, 0, \
         $3)",
    )
    .bind(stale_archive_id)
    .bind(root_path_id)
    .bind(codec::encode(&[DirEntry {
        name: "stale.txt".to_owned(),
        entry_type: "-".to_owned(),
        size: 1,
        mtime: String::new(),
        mode: String::new(),
        link_target: None,
    }]))
    .execute(pool)
    .await
    .unwrap();
}

/// Total number of indexed entries for an archive, summed across its stored
/// directory blobs.
#[cfg(test)]
async fn count_indexed_entries(pool: &PgPool, repo_id: i64, archive_name: &str) -> i64 {
    let blobs: Vec<Vec<u8>> = sqlx::query_scalar(
        "SELECT d.entries FROM archive_dirs d JOIN archives a ON a.id = d.archive_id WHERE \
         a.repo_id = $1 AND a.name = $2",
    )
    .bind(repo_id)
    .bind(archive_name)
    .fetch_all(pool)
    .await
    .unwrap();

    blobs
        .iter()
        .map(|blob| i64::try_from(codec::decode(blob).unwrap().len()).unwrap())
        .sum()
}

#[cfg(test)]
async fn assert_stale_archive_purged(pool: &PgPool, repo_id: i64) {
    let stale_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE repo_id = $1 AND archive_name = $2",
    )
    .bind(repo_id)
    .bind("stale-archive")
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(stale_count, 0);
    let stale_index_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM archive_index_jobs j JOIN archives a ON a.id = j.archive_id WHERE \
         a.repo_id = $1 AND a.name = $2",
    )
    .bind(repo_id)
    .bind("stale-archive")
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(stale_index_rows, 0);
    let stale_file_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM archive_dirs d JOIN archives a ON a.id = d.archive_id WHERE \
         a.repo_id = $1 AND a.name = $2",
    )
    .bind(repo_id)
    .bind("stale-archive")
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(stale_file_rows, 0);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_repo_indexes_new_archive_after_success() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let list_json = r#"{
  "archives": [
    {
      "name": "sync-archive-1",
      "hostname": "web-server-01",
      "start": "2026-06-05T10:00:00Z",
      "end": "2026-06-05T10:05:00Z",
      "duration": 300.0,
      "stats": {
        "original_size": 1000,
        "compressed_size": 500,
        "deduplicated_size": 250,
        "nfiles": 2
      }
    }
  ]
}"#;
    let info_all_json = list_json;
    let info_repo_json = r#"{
  "cache": {
    "stats": {
      "total_size": 1000,
      "total_csize": 600,
      "unique_csize": 500,
      "total_chunks": 10,
      "unique_chunks": 8
    }
  }
}"#;
    let json_lines = concat!(
        r#"{"type":"d","path":"docs","size":0,"mtime":"2026-06-05T10:00:00Z","#,
        r#""mode":"drwxr-xr-x"}"#,
        "\n",
        r#"{"type":"f","path":"docs/manual.txt","size":12,"mtime":"2026-06-05T10:00:00Z","#,
        r#""mode":"-rw-r--r--"}"#,
    );
    let repo_list_lines = concat!(
        r#"{"name":"sync-archive-1","hostname":"web-server-01","#,
        r#""start":"2026-06-05T10:00:00Z","end":"2026-06-05T10:05:00Z","#,
        r#""duration":300.0,"stats":{"original_size":1000,"compressed_size":500,"#,
        r#""deduplicated_size":250,"nfiles":2}}"#,
    );

    let (_borg_dir, _borg_guard) = install_fake_borg(
        list_json,
        info_all_json,
        info_repo_json,
        repo_list_lines,
        json_lines,
    )
    .await;

    let (mut app, state) = build_test_app_with_state(pool.clone());
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, display_name, agent_token_hash) VALUES ($1, $2, $3) \
         RETURNING id",
    )
    .bind("stale-host")
    .bind("Stale Host")
    .bind("token-hash")
    .fetch_one(&pool)
    .await
    .unwrap();
    let repo_id = insert_test_repo(&pool, "sync-success-repo").await;

    insert_stale_archive_with_index(&pool, agent_id, repo_id).await;

    let req = json_request(
        "POST",
        &format!("/api/repos/{repo_id}/sync?build_index=true"),
        None,
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    wait_for_import_completion(&pool, repo_id).await;

    let (status, file_count) = wait_for_archive_index(&pool, repo_id, "sync-archive-1").await;
    assert_eq!(status, "done");
    assert_eq!(file_count, Some(2));

    assert_stale_archive_purged(&pool, repo_id).await;

    let file_rows = count_indexed_entries(&pool, repo_id, "sync-archive-1").await;
    assert_eq!(file_rows, 2);

    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(5))
        .await;
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_stats_summary_returns_200() {
    let mut app = authed_app().await;

    let req = get_request("/api/stats/summary");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert!(body.is_object(), "summary should be a JSON object");
    assert!(body.get("total_agents").unwrap().is_number());
    assert!(body.get("total_repos").unwrap().is_number());
    assert!(body.get("total_storage_bytes").unwrap().is_number());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_storage_breakdown_empty() {
    let mut app = authed_app().await;

    let req = get_request("/api/stats/storage-breakdown");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert!(body.is_array(), "storage breakdown should be a JSON array");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_storage_breakdown_with_data() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "breakdown-repo").await;
    server::db::update_repo_info_stats(
        &pool,
        repo_id,
        &server::db::RepoInfoStats {
            compressed_size: 500_000,
            deduplicated_size: 250_000,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let req = get_request("/api/stats/storage-breakdown");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let entries = body.as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries.first().unwrap().get("name").unwrap(),
        "breakdown-repo"
    );
    assert_eq!(
        entries.first().unwrap().get("compressed_size").unwrap(),
        500_000
    );
    assert_eq!(
        entries.first().unwrap().get("deduplicated_size").unwrap(),
        250_000
    );
    // sole repo owns 100 % of storage
    let pct = entries
        .first()
        .unwrap()
        .get("percentage")
        .unwrap()
        .as_f64()
        .unwrap();
    assert!(
        (pct - 100.0).abs() < 0.01,
        "single repo should be 100%, got {pct}"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_reset_import_clears_state() {
    let pool = setup_authed_pool().await;
    // Plain `build_test_app`: `reset_import` cancels the in-flight import task and
    // clears the DB flags synchronously, spawning no tracked background work, so a
    // tracker wait here would return instantly and prove nothing.
    let mut app = build_test_app(pool.clone());

    let repo_id = insert_test_repo(&pool, "reset-import-repo").await;

    // Simulate a stuck import
    server::db::set_repo_importing(&pool, repo_id, true)
        .await
        .unwrap();
    server::db::set_repo_import_error(&pool, repo_id, Some("stuck error"))
        .await
        .unwrap();

    let req = json_request("POST", &format!("/api/repos/{repo_id}/reset-import"), None);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let stats = server::db::get_repo_with_stats(&pool, repo_id)
        .await
        .unwrap();
    assert!(!stats.importing, "importing should be cleared after reset");
    assert!(
        stats.import_error.is_none(),
        "import_error should be cleared after reset"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_reset_import_cancels_active_sync() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;
    let (_borg_dir, _borg_guard) = install_slow_borg_list(30).await;

    let mut app = build_test_app(pool.clone());
    let repo_id = insert_test_repo(&pool, "cancel-active-import-repo").await;

    let sync_req = json_request("POST", &format!("/api/repos/{repo_id}/sync"), None);
    let sync_resp = oneshot(&mut app, sync_req).await;
    assert_eq!(sync_resp.status(), StatusCode::ACCEPTED);

    let mut saw_importing = false;
    for _ in 0..20 {
        let stats = server::db::get_repo_with_stats(&pool, repo_id)
            .await
            .unwrap();
        if stats.importing {
            saw_importing = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(saw_importing, "sync should mark repo as importing");

    let reset_req = json_request("POST", &format!("/api/repos/{repo_id}/reset-import"), None);
    let reset_resp = oneshot(&mut app, reset_req).await;
    assert_eq!(reset_resp.status(), StatusCode::NO_CONTENT);

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let stats = server::db::get_repo_with_stats(&pool, repo_id)
        .await
        .unwrap();
    assert!(
        !stats.importing,
        "reset-import should cancel the active sync and clear importing"
    );
    assert!(
        stats.import_error.is_none(),
        "reset-import should not leave an import error behind"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_auth_me_without_session() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    let mut app = build_test_app(pool.clone());

    let req = Request::builder()
        .uri("/api/auth/me")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_sessions_stored_as_hashes_not_plaintext(pool: sqlx::PgPool) {
    let plaintext_id = "verify-hash-storage-session-000000000000";

    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('hash-verify-user', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    grant_role(&pool, user_id, "admin").await;

    insert_session(&pool, user_id, plaintext_id).await;
    let hashed_id = hash_token(plaintext_id);

    // Verify the stored session id is NOT the plaintext value
    let stored_id: String = sqlx::query_scalar("SELECT id FROM sessions WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_ne!(
        stored_id, plaintext_id,
        "session id must not be stored in plaintext"
    );

    // Verify the stored session id IS the SHA-256 hash of the plaintext
    let expected_hash = server::api::tokens::hash_token(plaintext_id);
    assert_eq!(
        stored_id, expected_hash,
        "stored session id must be SHA-256 hash of the original session id"
    );

    // Also verify that a lookup with the hashed value finds the session
    let found_session = server::db::get_session(&pool, &hashed_id).await.unwrap();
    assert_eq!(found_session.user_id, user_id);

    // Verify that a lookup with the plaintext does NOT find a session
    let plaintext_lookup = server::db::get_session(&pool, plaintext_id).await;
    assert!(
        plaintext_lookup.is_err(),
        "looking up session by plaintext should fail"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_login_response_includes_role(pool: sqlx::PgPool) {
    let mut app = build_test_app(pool.clone());

    // Create a test user with a known bcrypt hash and the 'viewer' role.
    let password = "viewer-password";
    let hash = tokio::task::spawn_blocking(move || bcrypt::hash(password, 4))
        .await
        .unwrap()
        .unwrap();

    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, must_change_password)
         VALUES ('login-role-viewer', $1, false) RETURNING id",
    )
    .bind(&hash)
    .fetch_one(&pool)
    .await
    .unwrap();

    let viewer_role_id: i64 = sqlx::query_scalar("SELECT id FROM roles WHERE name = 'viewer'")
        .fetch_one(&pool)
        .await
        .unwrap();

    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(user_id)
        .bind(viewer_role_id)
        .execute(&pool)
        .await
        .unwrap();

    // Login as this user and verify the role field is present.
    // The login handler extracts ConnectInfo<SocketAddr> from the request
    // extensions, so we must provide one.
    let body =
        serde_json::json!({ "username": "login-role-viewer", "password": "viewer-password" });
    let req = json_post_request_with_connect_info("/api/auth/login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK, "login should succeed");

    let json: serde_json::Value = body_json(resp).await;
    assert!(
        json.get("user").and_then(|u| u.get("role")).is_some(),
        "login response must include user.role"
    );
    assert_eq!(
        json.get("user").and_then(|u| u.get("role")).unwrap(),
        "viewer",
        "viewer user should have 'viewer' role"
    );
}

/// Drives the full account-lockout flow through the real `login()` HTTP
/// handler: enough failed attempts to cross `MAX_ACCOUNT_FAILURES`, then
/// verifies a *correct* password is also rejected while the account is
/// locked. Locked/wrong-password both return 401 "invalid credentials" by
/// design (anti-enumeration), so a correct-password attempt is the only way
/// to observe that lockout, rather than just another wrong password, is
/// actually in effect.
///
/// Failed attempts are spread across several source IPs because
/// `MAX_LOGIN_ATTEMPTS` (5 failures per username+IP within
/// `LOGIN_WINDOW_MINUTES`) blocks a 6th attempt from the *same* IP with 429
/// before it ever reaches the account-wide counter -- one IP alone can never
/// reach `MAX_ACCOUNT_FAILURES` (10).
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn test_account_lockout_rejects_correct_password_while_locked(pool: sqlx::PgPool) {
    use std::net::SocketAddr;

    let mut app = build_test_app(pool.clone());

    let username = "lockout-integration-user";
    let correct_password = "correct-horse-battery-staple";
    let hash = tokio::task::spawn_blocking({
        let correct_password = correct_password.to_string();
        move || bcrypt::hash(correct_password, 4)
    })
    .await
    .unwrap()
    .unwrap();
    sqlx::query("INSERT INTO users (username, password_hash) VALUES ($1, $2)")
        .bind(username)
        .bind(&hash)
        .execute(&pool)
        .await
        .unwrap();

    let login_request = |ip: &str, password: &str| {
        let mut req = Request::builder()
            .uri("/api/auth/login")
            .method("POST")
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_string(&json!({ "username": username, "password": password }))
                    .unwrap(),
            ))
            .unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo::<SocketAddr>(
                ip.parse().unwrap(),
            ));
        req
    };

    // 10 wrong-password attempts, 5 per source IP so neither IP alone trips
    // the per-(username, IP) limiter before the account-wide threshold.
    for ip in ["10.0.1.1:1", "10.0.1.2:1"] {
        for _ in 0..5 {
            let resp = oneshot(&mut app, login_request(ip, "wrong-password")).await;
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        }
    }

    let user: (Option<Timestamp>,) =
        sqlx::query_as("SELECT locked_until FROM users WHERE username = $1")
            .bind(username)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        user.0
            .is_some_and(|locked_until| locked_until > Timestamp::now()),
        "account should be locked after {} failed attempts",
        10
    );

    // A correct password from an unused (0 prior failures) IP would
    // normally succeed -- confirm it's rejected instead, proving the
    // lockout itself is blocking it and not a coincidental wrong password.
    let resp = oneshot(&mut app, login_request("10.0.1.3:1", correct_password)).await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "correct password should still be rejected while the account is locked"
    );
}

/// Drives real HTTP requests through `auth_tracking_middleware` (rather than
/// unit-testing `UserRateLimiter` in isolation) to prove the per-user 60
/// req/min limit on mutating authenticated routes actually engages: an
/// authenticated caller gets 429 after its 60th mutating request within the
/// window, and reads are never throttled.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn test_user_rate_limiter_returns_429_after_60_mutating_requests(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;

    let state = build_test_state(pool);
    let mut app = Router::new()
        .route(
            "/api/excludes",
            get(server::api::excludes::get_excludes).put(server::api::excludes::set_excludes),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            server::rate_limit::auth_tracking_middleware,
        ))
        .with_state(state);

    let put_excludes =
        || json_request("PUT", "/api/excludes", Some(json!({ "raw_text": "*.tmp" })));

    for i in 0..60 {
        let resp = oneshot(&mut app, put_excludes()).await;
        assert_eq!(resp.status(), StatusCode::OK, "request {i} should succeed");
    }

    let resp = oneshot(&mut app, put_excludes()).await;
    assert_eq!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "61st mutating request within the window should be rate-limited"
    );

    // Reads are never throttled, even once the mutating-request budget is spent.
    let resp = oneshot(&mut app, get_request("/api/excludes")).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "GET requests must not count against the mutating-request limiter"
    );
}

/// Drives real HTTP requests through `ip_rate_limit_middleware` (rather than
/// unit-testing `IpRateLimiter` in isolation, which `rate_limit.rs`'s own
/// tests already cover) to prove the middleware itself returns 429 once the
/// limiter is exhausted, with a `ConnectInfo<SocketAddr>` extension present
/// the same way `into_make_service_with_connect_info` supplies it in
/// production - so this exercises the real peer-IP extraction path that
/// `/api/auth/login` and the TOTP endpoints rely on, not just the
/// no-`ConnectInfo` fallback. Needs no database, unlike most of this file.
#[tokio::test]
async fn test_ip_rate_limit_middleware_returns_429_after_limit_exceeded() {
    fn probe_request() -> Request<Body> {
        let mut req = Request::builder()
            .uri("/probe")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
                "127.0.0.1:54321".parse().unwrap(),
            ));
        req
    }

    let state = server::rate_limit::IpRateLimitMiddlewareState {
        limiter: server::rate_limit::IpRateLimiter::new(2, std::time::Duration::from_mins(1)),
        resolver: server::client_ip::ClientIpResolver::new(),
    };
    let mut app = Router::new().route("/probe", get(|| async { "ok" })).layer(
        axum::middleware::from_fn_with_state(state, server::rate_limit::ip_rate_limit_middleware),
    );

    for i in 0..2 {
        let resp = oneshot(&mut app, probe_request()).await;
        assert_eq!(resp.status(), StatusCode::OK, "request {i} should succeed");
    }

    let resp = oneshot(&mut app, probe_request()).await;
    assert_eq!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "3rd request within the window should be rate-limited"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_session_idle_timeout_revokes_inactive_session(pool: sqlx::PgPool) {
    let mut app = build_test_app_with_idle_timeout(pool.clone(), 1).0;

    let user_id = insert_admin_user(&pool, "idle-timeout-user").await;

    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    let idle_since = Timestamp::now()
        .checked_sub(shared::time::minutes(2))
        .unwrap();
    let session_id = "idle-timeout-session-id-00000000000";
    let hashed_id =
        insert_session_last_seen(&pool, user_id, session_id, expires, idle_since, false).await;

    let req = get_request_as("/api/auth/me", session_id);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "idle session older than timeout must be rejected"
    );

    // The rejected session should also be deleted from the database.
    let still_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
            .bind(&hashed_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(!still_exists, "idle session must be deleted on rejection");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_session_idle_timeout_exempts_remember_me_session(pool: sqlx::PgPool) {
    let mut app = build_test_app_with_idle_timeout(pool.clone(), 1).0;

    let user_id = insert_admin_user(&pool, "remember-me-idle-user").await;

    // Idle far beyond the configured 1-minute idle timeout, but still well
    // within the session's own (remember-me) absolute expiry.
    let expires = Timestamp::now().checked_add(shared::time::days(7)).unwrap();
    let idle_since = Timestamp::now()
        .checked_sub(shared::time::hours(9))
        .unwrap();
    let session_id = "remember-me-idle-session-id-000000000";
    let hashed_id =
        insert_session_last_seen(&pool, user_id, session_id, expires, idle_since, true).await;

    let req = get_request_as("/api/auth/me", session_id);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a remember-me session must not be revoked by the idle timeout"
    );

    let still_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
            .bind(&hashed_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        still_exists,
        "remember-me session must survive despite being idle"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_session_idle_timeout_resets_on_activity(pool: sqlx::PgPool) {
    let mut app = build_test_app_with_idle_timeout(pool.clone(), 10).0;

    let user_id = insert_admin_user(&pool, "idle-active-user").await;

    let session_id = "idle-active-session-id-000000000000";
    insert_session(&pool, user_id, session_id).await;

    let req = get_request_as("/api/auth/me", session_id);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "active session must not be rejected"
    );
}

// Regression test: `me()`'s `can_upgrade_agent` field must fold in the
// codebase-wide admin-bypass (can_delete_repo - see
// docs/access-control.md), matching require_upgrade_agent's own bypass
// (deploy.rs). Without this, a custom "admin-like" role with
// can_delete_repo=true but can_upgrade_agent left false is correctly
// authorized by the backend but the frontend never renders the
// Deploy/Upgrade button, since it gates purely on this field.
#[sqlx::test(migrations = "./migrations")]
async fn test_me_can_upgrade_agent_reflects_admin_bypass(pool: sqlx::PgPool) {
    let mut app = build_test_app(pool.clone());

    let user = server::db::insert_user(&pool, "admin-like-me", "hash")
        .await
        .expect("insert user");
    let role = server::db::insert_role(
        &pool,
        &server::db::InsertRoleParams {
            name: "admin-like-me-role",
            can_create_agent: false,
            can_delete_agent: false,
            can_delete_own_agent: false,
            can_create_repo: false,
            can_delete_repo: true,
            can_delete_own_repo: false,
            can_create_schedule: false,
            can_delete_schedule: false,
            can_delete_own_schedule: false,
            can_manage_tags: false,
            can_view_all_repos: false,
            can_manage_tunnels: false,
            can_upgrade_agent: false,
            can_view_all_agents: false,
        },
    )
    .await
    .expect("insert role");
    server::db::set_user_roles(&pool, user.id, &[role.id])
        .await
        .expect("assign role");

    let session_id = "admin-bypass-me-session-0000000000";
    insert_session(&pool, user.id, session_id).await;

    let req = get_request_as("/api/auth/me", session_id);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("can_upgrade_agent").unwrap(),
        true,
        "can_delete_repo should bypass into can_upgrade_agent, matching require_upgrade_agent"
    );
}

/// Inserts the user `username` with the password `password` and returns its id.
#[cfg(test)]
async fn insert_user_with_password(pool: &PgPool, username: &str, password: &str) -> i64 {
    let password_hash = server::api::helpers::hash_password(password.to_string())
        .await
        .unwrap();
    sqlx::query_scalar("INSERT INTO users (username, password_hash) VALUES ($1, $2) RETURNING id")
        .bind(username)
        .bind(&password_hash)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Turns TOTP on for `user_id` with the shared `secret` and the hashed `recovery_codes`.
#[cfg(test)]
async fn enable_test_totp(
    pool: &PgPool,
    state: &server::AppState,
    user_id: i64,
    secret: &[u8],
    recovery_codes: Vec<String>,
) {
    let encrypted =
        shared::crypto::encrypt_passphrase(&hex::encode(secret), &state.encryption_key).unwrap();
    server::db::set_user_totp_secret(pool, user_id, &encrypted, &recovery_codes)
        .await
        .unwrap();
    server::db::enable_user_totp(pool, user_id, 0)
        .await
        .unwrap();
}

/// The authenticator a user would set up with the TOTP `secret`.
#[cfg(test)]
fn test_totp(secret: Vec<u8>) -> totp_rs::Totp {
    totp_rs::Builder::new()
        .with_algorithm(totp_rs::Algorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(secret)
        .build()
        .unwrap()
}

/// Regression test: for a TOTP-enabled account, entering the correct
/// password alone must NOT clear the account's password-lockout escalation
/// state or record a successful `login_attempts` row -- login isn't
/// actually complete until the TOTP step also succeeds. Only
/// `totp_verify_login` should record the real success.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn test_totp_login_defers_lockout_clear_until_totp_step_succeeds(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());

    let username = "totp-defer-lockout-user";
    let password = "correct-horse-battery-staple";
    let user_id = insert_user_with_password(&pool, username, password).await;

    let secret = vec![0x55u8; 20];
    enable_test_totp(&pool, &state, user_id, &secret, Vec::new()).await;

    // Simulate an account that has previously been through a lockout cycle
    // (escalation level 2) but whose lockout has since expired -- a
    // realistic pre-condition, since a *currently* locked account would be
    // rejected by login() before ever reaching the TOTP branch.
    sqlx::query(
        "UPDATE users SET lockout_escalation_level = 2, locked_until = NOW() - INTERVAL '1 \
         minute' WHERE id = $1",
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .unwrap();

    // Step 1: correct password. Should succeed with totp_required, but must
    // not touch the lockout state or record a success yet.
    let body = serde_json::json!({ "username": username, "password": password });
    let req = json_post_request_with_connect_info("/api/auth/login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "password step should succeed"
    );
    let json = body_json(resp).await;
    assert_eq!(json.get("totp_required").unwrap(), true);
    let temp_token = json
        .get("temp_token")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();

    let escalation_after_password: i32 =
        sqlx::query_scalar("SELECT lockout_escalation_level FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        escalation_after_password, 2,
        "the password step alone must not reset the lockout escalation level"
    );

    let success_count_after_password: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM login_attempts WHERE username = $1 AND success = true",
    )
    .bind(username)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        success_count_after_password, 0,
        "the password step alone must not record a successful login_attempts row"
    );

    // Step 2: complete login with the correct TOTP code.
    let totp = test_totp(secret);
    let code = totp.generate_current().to_string();
    let body = serde_json::json!({ "code": code, "temp_token": temp_token });
    let req = json_post_request_with_connect_info("/api/auth/totp/verify-login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK, "TOTP step should succeed");

    let escalation_after_totp: i32 =
        sqlx::query_scalar("SELECT lockout_escalation_level FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        escalation_after_totp, 0,
        "completing the TOTP step must reset the lockout escalation level"
    );

    let success_count_after_totp: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM login_attempts WHERE username = $1 AND success = true",
    )
    .bind(username)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        success_count_after_totp, 1,
        "completing the TOTP step must record exactly one successful login_attempts row"
    );
}

/// Same regression as `test_totp_login_defers_lockout_clear_until_totp_step_succeeds`,
/// but for the recovery-code completion path (`totp_recovery`) instead of
/// the TOTP-code one (`totp_verify_login`). Both are ways login can
/// actually finish for a TOTP-enabled account, and both must reset the
/// password-lockout state on success -- `totp_recovery` was initially
/// missed when `db::record_successful_login` was introduced.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn test_totp_recovery_resets_lockout_state_on_success(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());

    let username = "totp-recovery-lockout-user";
    let password = "correct-horse-battery-staple";
    let user_id = insert_user_with_password(&pool, username, password).await;

    let secret = vec![0x66u8; 20];
    let recovery_code = "abcd-1234-ef56-7890";
    let normalized_code = recovery_code.replace('-', "").to_lowercase();
    let recovery_code_hash = tokio::task::spawn_blocking(move || {
        bcrypt::hash(normalized_code, bcrypt::DEFAULT_COST).unwrap()
    })
    .await
    .unwrap();
    enable_test_totp(&pool, &state, user_id, &secret, vec![recovery_code_hash]).await;

    // Simulate an account that previously went through a lockout cycle
    // (escalation level 2), currently expired but not yet reset.
    sqlx::query(
        "UPDATE users SET lockout_escalation_level = 2, locked_until = NOW() - INTERVAL '1 \
         minute' WHERE id = $1",
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .unwrap();

    // Password step.
    let body = serde_json::json!({ "username": username, "password": password });
    let req = json_post_request_with_connect_info("/api/auth/login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "password step should succeed"
    );
    let json = body_json(resp).await;
    let temp_token = json
        .get("temp_token")
        .unwrap()
        .as_str()
        .unwrap()
        .to_string();

    // Recovery-code step.
    let body = serde_json::json!({ "code": recovery_code, "temp_token": temp_token });
    let req = json_post_request_with_connect_info("/api/auth/totp/recovery", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "recovery-code step should succeed"
    );

    let escalation_after_recovery: i32 =
        sqlx::query_scalar("SELECT lockout_escalation_level FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        escalation_after_recovery, 0,
        "a successful recovery-code login must reset the lockout escalation level"
    );

    let success_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM login_attempts WHERE username = $1 AND success = true",
    )
    .bind(username)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        success_count, 1,
        "a successful recovery-code login must record a successful login_attempts row"
    );
}

/// Starts a login whose password step is done, held by `temp_token`.
#[cfg(test)]
async fn insert_pending_totp_session(pool: &PgPool, user_id: i64, temp_token: &str) {
    let expires = Timestamp::now()
        .checked_add(shared::time::minutes(5))
        .unwrap();
    server::db::insert_session(pool, &hash_token(temp_token), user_id, expires, false, true)
        .await
        .unwrap();
}

#[cfg(test)]
async fn failed_totp_attempts(pool: &PgPool, user_id: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM totp_attempts WHERE user_id = $1 AND NOT success")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Mistyped codes stop counting once the login they belong to is completed,
/// but a right code that cannot complete one (a replay) forgives nothing.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_completed_totp_login_clears_earlier_wrong_codes(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());
    let user = server::db::insert_user(&pool, "totp-typo-user", "hash")
        .await
        .unwrap();
    let secret = vec![0x55u8; 20];
    enable_test_totp(&pool, &state, user.id, &secret, Vec::new()).await;
    let code = test_totp(secret).generate_current().to_string();
    let verify = |code: &str, temp_token: &str| {
        json_post_request_with_connect_info(
            "/api/auth/totp/verify-login",
            &json!({ "code": code, "temp_token": temp_token }),
        )
    };

    insert_pending_totp_session(&pool, user.id, "totp-typo-first").await;
    for _ in 0..4 {
        let resp = oneshot(&mut app, verify("not-a-code", "totp-typo-first")).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(failed_totp_attempts(&pool, user.id).await, 4);

    let resp = oneshot(&mut app, verify(&code, "totp-typo-first")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(failed_totp_attempts(&pool, user.id).await, 0);

    insert_pending_totp_session(&pool, user.id, "totp-typo-second").await;
    let resp = oneshot(&mut app, verify("not-a-code", "totp-typo-second")).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = oneshot(&mut app, verify(&code, "totp-typo-second")).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "a replayed code");
    assert_eq!(failed_totp_attempts(&pool, user.id).await, 1);
}

/// Wrong codes that use up an account's attempts are reported once, and the
/// owner still gets in from where they logged in before.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn using_up_the_second_factor_attempts_is_a_system_event(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());
    let user = server::db::insert_user(&pool, "totp-guessed-user", "hash")
        .await
        .unwrap();
    enable_test_totp(&pool, &state, user.id, &[0x56u8; 20], Vec::new()).await;
    insert_pending_totp_session(&pool, user.id, "totp-guessed").await;

    for status in [StatusCode::UNAUTHORIZED; 5]
        .into_iter()
        .chain([StatusCode::TOO_MANY_REQUESTS; 2])
    {
        let request = json_post_request_with_connect_info(
            "/api/auth/totp/verify-login",
            &json!({ "code": "not-a-code", "temp_token": "totp-guessed" }),
        );
        assert_eq!(oneshot(&mut app, request).await.status(), status);
    }

    let tracker = &state.background_task_tracker;
    assert!(
        tracker
            .wait_until_idle(std::time::Duration::from_secs(10))
            .await
    );
    let events: Vec<String> =
        sqlx::query_scalar("SELECT message FROM system_events WHERE event_type = 'account_locked'")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        matches!(events.as_slice(), [event] if event.contains("'totp-guessed-user'")),
        "{events:?}"
    );
}

/// Codes stored by a setup that was never finished are no second factor.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_recovery_code_is_refused_while_totp_is_not_enabled(pool: sqlx::PgPool) {
    let mut app = build_test_app(pool.clone());
    let user = server::db::insert_user(&pool, "totp-off-user", "hash")
        .await
        .unwrap();
    let code_hash = bcrypt::hash("abcd1234", 4).unwrap();
    server::db::set_user_totp_secret(&pool, user.id, b"secret", std::slice::from_ref(&code_hash))
        .await
        .unwrap();
    insert_pending_totp_session(&pool, user.id, "totp-off-temp-token").await;

    let resp = oneshot(
        &mut app,
        json_post_request_with_connect_info(
            "/api/auth/totp/recovery",
            &json!({ "code": "abcd-1234", "temp_token": "totp-off-temp-token" }),
        ),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let fields = server::db::get_user_totp_fields(&pool, user.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        fields.recovery_codes,
        [code_hash],
        "the code is not used up"
    );
    assert_eq!(failed_totp_attempts(&pool, user.id).await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_totp_login_rejects_replayed_code_within_window(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());

    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('totp-replay-user', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let secret = vec![0x42u8; 20];
    enable_test_totp(&pool, &state, user_id, &secret, Vec::new()).await;

    let totp = test_totp(secret);
    let code = totp.generate_current().to_string();

    let expires = Timestamp::now()
        .checked_add(shared::time::minutes(5))
        .unwrap();

    // First login: a fresh pending_totp session verified with a fresh code succeeds.
    let temp_token_a = "totp-replay-temp-token-aaaaaaaaaaaaaaaaaaaa";
    server::db::insert_session(
        &pool,
        &hash_token(temp_token_a),
        user_id,
        expires,
        false,
        true,
    )
    .await
    .unwrap();

    let body = serde_json::json!({ "code": code, "temp_token": temp_token_a });
    let req = json_post_request_with_connect_info("/api/auth/totp/verify-login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "first login with a fresh code should succeed"
    );

    // Second login attempt: a brand new pending session (e.g. re-entering the
    // password), but replaying the SAME code that was just consumed. Even
    // though the code is still cryptographically within its valid TOTP
    // period, the replay-protection window must reject it.
    let temp_token_b = "totp-replay-temp-token-bbbbbbbbbbbbbbbbbbbb";
    server::db::insert_session(
        &pool,
        &hash_token(temp_token_b),
        user_id,
        expires,
        false,
        true,
    )
    .await
    .unwrap();

    let body = serde_json::json!({ "code": code, "temp_token": temp_token_b });
    let req = json_post_request_with_connect_info("/api/auth/totp/verify-login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "replaying the same TOTP code within the dedup window must be rejected"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_totp_login_accepts_different_code_from_next_step(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());

    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('totp-multidevice-user', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let secret = vec![0x77u8; 20];
    enable_test_totp(&pool, &state, user_id, &secret, Vec::new()).await;

    let totp = test_totp(secret);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let current_step = now.checked_div(totp.step()).unwrap();
    let code_a = totp
        .generate(current_step.checked_mul(totp.step()).unwrap())
        .to_string();
    // A different, still-valid code from the very next time-step - within
    // the same ~90s wall-clock window as `code_a`, but not the same code.
    let next_step = current_step.checked_add(1).unwrap();
    let code_b = totp
        .generate(next_step.checked_mul(totp.step()).unwrap())
        .to_string();
    assert_ne!(
        code_a, code_b,
        "test setup requires two distinct codes across adjacent steps"
    );

    let expires = Timestamp::now()
        .checked_add(shared::time::minutes(5))
        .unwrap();

    // First device logs in with code_a.
    let temp_token_a = "totp-multidevice-temp-token-aaaaaaaaaaaaaaa";
    server::db::insert_session(
        &pool,
        &hash_token(temp_token_a),
        user_id,
        expires,
        false,
        true,
    )
    .await
    .unwrap();

    let body = serde_json::json!({ "code": code_a, "temp_token": temp_token_a });
    let req = json_post_request_with_connect_info("/api/auth/totp/verify-login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "first device's login with a fresh code should succeed"
    );

    // Second device logs in shortly after, with a different, currently-valid
    // code from the next time-step. This must succeed - it is not a replay
    // of code_a, even though it falls within the same wall-clock window a
    // naive timestamp-only dedup window would have blocked.
    let temp_token_b = "totp-multidevice-temp-token-bbbbbbbbbbbbbbb";
    server::db::insert_session(
        &pool,
        &hash_token(temp_token_b),
        user_id,
        expires,
        false,
        true,
    )
    .await
    .unwrap();

    let body = serde_json::json!({ "code": code_b, "temp_token": temp_token_b });
    let req = json_post_request_with_connect_info("/api/auth/totp/verify-login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a different, currently-valid code from a later time-step must not be rejected as a replay"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_totp_login_locks_account_after_repeated_failed_codes(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());

    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('totp-lockout-user', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let secret = vec![0x11u8; 20];
    enable_test_totp(&pool, &state, user_id, &secret, Vec::new()).await;

    let totp = test_totp(secret);
    let valid_code = totp.generate_current().to_string();
    // Guaranteed-wrong code: differs from the valid one in the first digit
    // (wrapping so it's never identical even in the 9xxxxx case).
    let wrong_code: String = valid_code
        .chars()
        .enumerate()
        .map(|(i, c)| {
            if i == 0 {
                let d = c.to_digit(10).unwrap();
                char::from_digit(d.wrapping_add(1) % 10, 10).unwrap()
            } else {
                c
            }
        })
        .collect();
    assert_ne!(wrong_code, valid_code);

    let expires = Timestamp::now()
        .checked_add(shared::time::minutes(5))
        .unwrap();
    let temp_token = "totp-lockout-temp-token-aaaaaaaaaaaaaaaaaaa";
    server::db::insert_session(
        &pool,
        &hash_token(temp_token),
        user_id,
        expires,
        false,
        true,
    )
    .await
    .unwrap();

    // A failed attempt doesn't consume the temp session, so the same
    // pending login can be retried with the wrong code repeatedly - exactly
    // the scenario the account-level lockout must catch.
    for attempt in 0..5 {
        let body = serde_json::json!({ "code": wrong_code, "temp_token": temp_token });
        let req = json_post_request_with_connect_info("/api/auth/totp/verify-login", &body);
        let resp = oneshot(&mut app, req).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} with a wrong code should be rejected as invalid"
        );
    }

    // The account is now locked out - even a correct, currently-valid code
    // must be rejected, since an attacker who already has the password
    // could otherwise keep guessing indefinitely (this is the account-level
    // backstop on top of the coarser per-IP rate limiter).
    let body = serde_json::json!({ "code": valid_code, "temp_token": temp_token });
    let req = json_post_request_with_connect_info("/api/auth/totp/verify-login", &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the correct code must still be rejected once the account is locked out"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_totp_disable_locks_account_after_repeated_wrong_passwords(pool: sqlx::PgPool) {
    let (mut app, state) = build_test_app_with_state(pool.clone());

    let password_hash = server::api::helpers::hash_password("correct-horse-battery".to_string())
        .await
        .unwrap();
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('totp-disable-lockout-user', $1) \
         RETURNING id",
    )
    .bind(&password_hash)
    .fetch_one(&pool)
    .await
    .unwrap();

    let secret = vec![0x33u8; 20];
    enable_test_totp(&pool, &state, user_id, &secret, Vec::new()).await;

    let session_id = "totp-disable-lockout-session-0000000";
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    server::db::insert_session(
        &pool,
        &hash_token(session_id),
        user_id,
        expires,
        false,
        false,
    )
    .await
    .unwrap();

    // Hijacking an authenticated session must not grant unlimited password
    // guesses against this endpoint, the same way login/TOTP-verify are
    // account-locked after repeated failures.
    for attempt in 0..5 {
        let body = serde_json::json!({ "password": "wrong-password" });
        let req =
            session_post_request_with_connect_info("/api/auth/totp/disable", &body, session_id);
        let resp = oneshot(&mut app, req).await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "attempt {attempt} with a wrong password should be rejected"
        );
    }

    let body = serde_json::json!({ "password": "correct-horse-battery" });
    let req = session_post_request_with_connect_info("/api/auth/totp/disable", &body, session_id);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "the correct password must still be rejected once the account is locked out"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_revoke_session_rejects_own_current_session(pool: sqlx::PgPool) {
    let mut app = build_test_app(pool.clone());

    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('revoke-self-user', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let session_id = "revoke-self-session-id-0000000000000";
    insert_session(&pool, user_id, session_id).await;
    let hashed_id = hash_token(session_id);

    let req = Request::builder()
        .uri(format!("/api/auth/sessions/{hashed_id}"))
        .method("DELETE")
        .header("cookie", format!("session={session_id}"))
        .body(Body::empty())
        .unwrap();
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "revoking one's own current session must be rejected"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_revoke_session_returns_404_for_unknown_session(pool: sqlx::PgPool) {
    let mut app = build_test_app(pool.clone());

    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('revoke-unknown-user', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let session_id = "revoke-unknown-caller-session-id-000";
    insert_session(&pool, user_id, session_id).await;

    let req = Request::builder()
        .uri("/api/auth/sessions/this-session-id-does-not-exist")
        .method("DELETE")
        .header("cookie", format!("session={session_id}"))
        .body(Body::empty())
        .unwrap();
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "revoking a nonexistent session must return 404"
    );
}

// -- Excludes API tests --

/// Helper: insert a schedule directly into the DB (bypasses SSH check in the API).
#[cfg(test)]
async fn insert_test_schedule(pool: &sqlx::PgPool, agent_id: i64, repo_id: i64) -> i64 {
    let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();
    let passphrase_encrypted = shared::crypto::encrypt_passphrase("pass", &encryption_key).unwrap();
    sqlx::query_scalar("UPDATE repos SET passphrase_encrypted = $2 WHERE id = $1 RETURNING id")
        .bind(repo_id)
        .bind(&passphrase_encrypted)
        .fetch_one(pool)
        .await
        .unwrap_or(repo_id);

    let schedule_id: i64 = sqlx::query_scalar(
        "INSERT INTO schedules (repo_id, name, schedule_type, cron_expression, enabled, \
         canary_enabled, exclude_patterns_raw, ignore_global_excludes, keep_daily, keep_weekly, \
         keep_monthly, keep_yearly, compact_enabled, pre_backup_commands, post_backup_commands, \
         execution_mode, on_failure) VALUES ($1, 'test', 'backup', '0 3 * * *', true, false, $2, \
         false, 7, 4, 6, 0, true, '[]', '[]', 'sequential', 'stop') RETURNING id",
    )
    .bind(repo_id)
    .bind("")
    .fetch_one(pool)
    .await
    .unwrap();

    // The repository a schedule writes into lives in `schedule_repos`, which
    // `db::insert_schedule` seeds; this helper builds the row by hand, so it
    // has to seed it too or the schedule is one no dispatch or repo listing
    // can see.
    sqlx::query(
        "INSERT INTO schedule_repos (schedule_id, repo_id, execution_order, required) VALUES ($1, \
         $2, 0, TRUE)",
    )
    .bind(schedule_id)
    .bind(repo_id)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO schedule_targets (schedule_id, agent_id, execution_order) VALUES ($1, $2, 0)",
    )
    .bind(schedule_id)
    .bind(agent_id)
    .execute(pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO backup_sources (schedule_id, path, sort_order) VALUES ($1, '/home', 0)",
    )
    .bind(schedule_id)
    .execute(pool)
    .await
    .unwrap();

    schedule_id
}

/// A schedule saved before the cron parser became stricter can hold an
/// expression it now refuses, and never runs again. The schedule list and
/// detail report that, with the parser's reason, so the UI can point at it; a
/// schedule whose expression parses reads as valid.
/// Every template the server hands out creates a schedule as it is, sent the
/// way the new-schedule wizard sends an unedited one, and is served to signed-in
/// users only.
#[sqlx::test(migrations = "./migrations")]
async fn every_schedule_template_creates_a_schedule(pool: sqlx::PgPool) {
    const URI: &str = "/api/schedules/templates";
    let templates_route = Router::new()
        .route(
            URI,
            get(server::api::schedules::templates::list_schedule_templates),
        )
        .with_state(build_test_state(pool.clone()));
    let mut app = authed_app_on(&pool).await.merge(templates_route);
    let agent_id = insert_test_agent(&pool, "template-host").await;
    let repo_id = insert_test_repo(&pool, "template-repo").await;

    let anonymous = Request::builder().uri(URI).body(Body::empty()).unwrap();
    assert_eq!(
        oneshot(&mut app, anonymous).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let templates = get_json(&mut app, URI).await;
    let templates = templates.as_array().unwrap();
    assert_eq!(templates.len(), 4);
    for template in templates {
        let mut body = template.clone();
        body.as_object_mut().unwrap().extend(
            json!({
                "agent_ids": [agent_id],
                "repo_id": repo_id,
                "enabled": false,
                "files_mode": "own",
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let resp = oneshot(&mut app, json_request("POST", "/api/schedules", Some(body))).await;
        assert_eq!(resp.status(), StatusCode::CREATED, "{template}");
        let created = body_json(resp).await;
        for field in [
            "name",
            "exclude_patterns_raw",
            "database_backup_enabled",
            "cron_expression",
            "missed_backup_threshold",
            "keep_hourly",
            "keep_daily",
            "keep_weekly",
            "keep_monthly",
            "keep_yearly",
        ] {
            assert_eq!(created.get(field), template.get(field), "{field}");
        }
        let sources = format!("/api/schedules/{}/sources", created.get("id").unwrap());
        assert_eq!(
            get_json(&mut app, &sources).await.get("backup_sources"),
            template.get("backup_sources")
        );
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn schedules_report_a_saved_cron_expression_that_no_longer_parses(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "stale-cron-host").await;
    let repo_id = insert_test_repo(&pool, "stale-cron-repo").await;
    let stale = insert_test_schedule(&pool, agent_id, repo_id).await;
    let fine = insert_test_schedule(&pool, agent_id, repo_id).await;
    // Written straight to the table: the API refuses the expression on save.
    sqlx::query("UPDATE schedules SET cron_expression = '0 0 * * jan' WHERE id = $1")
        .bind(stale)
        .execute(&pool)
        .await
        .unwrap();
    let reason = shared::schedule::validate_cron("0 0 * * jan").unwrap_err();
    let invalid = json!({ "status": "invalid", "reason": reason });
    let valid = json!({ "status": "valid" });

    let detail = get_json(&mut app, &format!("/api/schedules/{stale}")).await;
    assert_eq!(detail.get("cron_status"), Some(&invalid));
    assert_eq!(detail.get("cron_expression").unwrap(), "0 0 * * jan");

    let listed = get_json(&mut app, "/api/schedules").await;
    let status_of = |id: i64| {
        listed
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s.get("id").unwrap() == id)
            .and_then(|s| s.get("cron_status"))
            .cloned()
    };
    assert_eq!(status_of(stale), Some(invalid));
    assert_eq!(status_of(fine), Some(valid));
}

/// The `hook_timeout_seconds` field (the timeout applied to each pre/post-backup
/// hook command on the agent) must be persisted through the actual `PUT
/// /api/schedules/{id}` handler and reflected back in the response body.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_persists_hook_timeout_seconds(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "hook-timeout-host").await;
    let repo_id = insert_test_repo(&pool, "hook-timeout-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "hook_timeout_seconds": 300,
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("hook_timeout_seconds").unwrap(), 300);

    let persisted: i32 =
        sqlx::query_scalar("SELECT hook_timeout_seconds FROM schedules WHERE id = $1")
            .bind(schedule_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(persisted, 300);
}

/// A schedule with its own files runs the hosts' commands only once asked to,
/// whatever `run_host_commands` says, and an update that leaves the option out
/// keeps it.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_with_own_files_runs_host_commands_only_when_asked(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "own-files-host").await;
    let repo_id = insert_test_repo(&pool, "own-files-repo").await;
    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/schedules",
            Some(json!({
                "agent_ids": [agent_id],
                "repo_id": repo_id,
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "files_mode": "own",
                "run_host_commands": true,
                "backup_sources": ["/data"],
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = body_json(resp).await;
    assert_eq!(
        created.get("run_host_commands_with_own_files").unwrap(),
        false
    );

    let uri = format!("/api/schedules/{}", created.get("id").unwrap());
    for change in [
        json!({ "cron_expression": "0 3 * * *", "run_host_commands_with_own_files": true }),
        json!({ "cron_expression": "0 4 * * *" }),
    ] {
        let resp = oneshot(&mut app, json_request("PUT", &uri, Some(change))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let updated = body_json(resp).await;
        assert_eq!(
            updated.get("run_host_commands_with_own_files").unwrap(),
            true
        );
    }
}

/// A schedule's filesystem snapshot mode and LVM snapshot size are taken on
/// create, kept by an update that leaves them out, and a size outside 1-100
/// percent is refused.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_fs_snapshot_settings_are_saved_and_validated(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "fs-snapshot-host").await;
    let repo_id = insert_test_repo(&pool, "fs-snapshot-repo").await;
    let create = |percent: u8| {
        json_request(
            "POST",
            "/api/schedules",
            Some(json!({
                "agent_ids": [agent_id],
                "repo_id": repo_id,
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "backup_sources": ["/data"],
                "fs_snapshot": "required",
                "lvm_snapshot_percent": percent,
            })),
        )
    };
    assert_eq!(
        oneshot(&mut app, create(101)).await.status(),
        StatusCode::BAD_REQUEST
    );
    let resp = oneshot(&mut app, create(20)).await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = body_json(resp).await;
    assert_eq!(body.get("fs_snapshot").unwrap(), "required");
    assert_eq!(body.get("lvm_snapshot_percent").unwrap(), 20);
    let schedule_id = body.get("id").unwrap().as_i64().unwrap();

    let update = |changes| schedule_update_request(schedule_id, agent_id, changes);
    let resp = oneshot(&mut app, update(json!({ "fs_snapshot": "best_effort" }))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("fs_snapshot").unwrap(), "best_effort");
    assert_eq!(body.get("lvm_snapshot_percent").unwrap(), 20);

    let resp = oneshot(&mut app, update(json!({ "lvm_snapshot_percent": 0 }))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = oneshot(&mut app, update(json!({ "lvm_snapshot_percent": 100 }))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let persisted: (String, i16) =
        sqlx::query_as("SELECT fs_snapshot, lvm_snapshot_percent FROM schedules WHERE id = $1")
            .bind(schedule_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(persisted, ("best_effort".to_owned(), 100));
}

/// A schedule taking each host's files reads every host's own paths, so each
/// host has to list some. Before this, only the first host was checked, and
/// a later one with none backed up nothing.
#[sqlx::test(migrations = "./migrations")]
async fn creating_a_schedule_of_each_hosts_files_needs_every_host_to_list_paths(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;

    let with_paths: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash, default_backup_paths) VALUES \
         ('create-paths-host', 'hash', ARRAY['/etc']) RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let without_paths = insert_test_agent(&pool, "create-bare-host").await;
    let repo_id = insert_test_repo(&pool, "create-paths-repo").await;
    let create = |agent_ids: &[i64]| {
        json_request(
            "POST",
            "/api/schedules",
            Some(json!({
                "agent_ids": agent_ids,
                "repo_id": repo_id,
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "files_mode": "host",
            })),
        )
    };

    // Not only the first host: a later one that lists none is refused too.
    let resp = oneshot(&mut app, create(&[with_paths, without_paths])).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = oneshot(&mut app, create(&[without_paths, with_paths])).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    sqlx::query("UPDATE agents SET default_backup_paths = ARRAY['/srv'] WHERE id = $1")
        .bind(without_paths)
        .execute(&pool)
        .await
        .unwrap();
    let resp = oneshot(&mut app, create(&[with_paths, without_paths])).await;
    assert_eq!(resp.status(), StatusCode::CREATED);

    // Without a files mode and without paths it takes each host's files,
    // which never read the schedule's own excludes, patterns or commands:
    // sending them is refused rather than stored and silently unused.
    let without_mode = |extra: serde_json::Value| {
        let mut payload = json!({
            "agent_ids": [with_paths],
            "repo_id": repo_id,
            "cron_expression": "0 3 * * *",
            "enabled": false,
        });
        payload
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json_request("POST", "/api/schedules", Some(payload))
    };
    for unused in [
        json!({ "exclude_patterns_raw": "*.tmp" }),
        json!({ "include_patterns_raw": "/etc/keep" }),
        json!({ "file_change_patterns_raw": "/var/** ignore" }),
        json!({ "pre_backup_commands": [{ "command": "sync" }] }),
        json!({ "exclude_patterns_per_agent": [{ "agent_id": with_paths, "raw_text": "*.log" }] }),
        json!({ "commands_per_agent": [{
            "agent_id": with_paths,
            "pre_backup_commands": [],
            "post_backup_commands": [{ "command": "sync" }],
        }] }),
    ] {
        let resp = oneshot(&mut app, without_mode(unused.clone())).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{unused}");
    }
    // Comments alone set no rule; an explicit mode is taken as meant.
    let resp = oneshot(
        &mut app,
        without_mode(json!({ "exclude_patterns_raw": "# none yet\n" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = oneshot(
        &mut app,
        without_mode(json!({ "files_mode": "host", "exclude_patterns_raw": "*.tmp" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
}

/// A `PUT` of `schedule_id` as a disabled 03:00 schedule for `agent_id`, with `changes` on top.
#[cfg(test)]
fn schedule_update_request(schedule_id: i64, agent_id: i64, changes: Value) -> Request<Body> {
    let payload = merged(
        json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
        }),
        changes,
    );
    json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(payload),
    )
}

/// The scheduler's failure bookkeeping for `schedule_id`: whether it is enabled,
/// whether it was auto-disabled for an unreachable agent, which agent caused
/// that, and how many runs failed in a row.
#[cfg(test)]
async fn schedule_failure_bookkeeping(
    pool: &PgPool,
    schedule_id: i64,
) -> (bool, bool, Option<i64>, i32) {
    sqlx::query_as(
        "SELECT enabled, auto_disabled_agent_unreachable, auto_disabled_by_agent_id, \
         consecutive_failures FROM schedules WHERE id = $1",
    )
    .bind(schedule_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Adds `agent_id` as the second target of `schedule_id`.
#[cfg(test)]
async fn add_schedule_target(pool: &PgPool, schedule_id: i64, agent_id: i64) {
    sqlx::query(
        "INSERT INTO schedule_targets (schedule_id, agent_id, execution_order) VALUES ($1, $2, 1)",
    )
    .bind(schedule_id)
    .bind(agent_id)
    .execute(pool)
    .await
    .unwrap();
}

/// Marks `schedule_id` as auto-disabled by the scheduler after three runs that
/// failed because `agent_id` could not be reached.
#[cfg(test)]
async fn auto_disable_schedule_for(pool: &PgPool, schedule_id: i64, agent_id: i64) {
    sqlx::query(
        "UPDATE schedules SET enabled = false, auto_disabled_agent_unreachable = true, \
         auto_disabled_by_agent_id = $2, consecutive_failures = 3, \
         failure_streak_pure_connectivity = true WHERE id = $1",
    )
    .bind(schedule_id)
    .bind(agent_id)
    .execute(pool)
    .await
    .unwrap();
}

/// An edit is held to the same rule as a create: a backup schedule has to
/// be left with something to back up. Before this, only creating one was
/// checked, so a schedule could be edited into reading nothing at all.
#[sqlx::test(migrations = "./migrations")]
async fn an_edit_cannot_leave_a_backup_schedule_with_nothing_to_back_up(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "edit-sources-host").await;
    let repo_id = insert_test_repo(&pool, "edit-sources-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let update = |changes| schedule_update_request(schedule_id, agent_id, changes);

    // Own files with no path, and no files with neither VMs nor databases.
    let resp = oneshot(
        &mut app,
        update(json!({ "files_mode": "own", "backup_sources": [] })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = oneshot(&mut app, update(json!({ "files_mode": "off" }))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // The host lists no paths, so switching to its files is refused too.
    sqlx::query(
        "UPDATE schedules SET files_mode = 'off', database_backup_enabled = true WHERE id = $1",
    )
    .bind(schedule_id)
    .execute(&pool)
    .await
    .unwrap();
    let resp = oneshot(&mut app, update(json!({ "files_mode": "host" }))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Each of these leaves it something to back up.
    let resp = oneshot(
        &mut app,
        update(json!({ "files_mode": "own", "backup_sources": ["/srv"] })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    // Paths left out of the request keep the stored ones.
    let resp = oneshot(&mut app, update(json!({ "name": "renamed" }))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        &mut app,
        update(json!({
            "files_mode": "own",
            "backup_sources": [],
            "backup_sources_per_agent": [{ "agent_id": agent_id, "paths": ["/opt"] }],
        })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        &mut app,
        update(json!({ "files_mode": "off", "database_backup_enabled": true })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // An edit that leaves the hosts out checks the schedule's own targets.
    let to_host_files = || {
        json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}"),
            Some(json!({
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "files_mode": "host",
            })),
        )
    };
    let resp = oneshot(&mut app, to_host_files()).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    sqlx::query("UPDATE agents SET default_backup_paths = ARRAY['/etc'] WHERE id = $1")
        .bind(agent_id)
        .execute(&pool)
        .await
        .unwrap();
    let resp = oneshot(&mut app, to_host_files()).await;
    assert_eq!(resp.status(), StatusCode::OK);

    // Staying on the hosts' files, retargeting is not checked: a schedule
    // can be moved to a host whose paths are set up afterwards.
    let bare_host = insert_test_agent(&pool, "edit-sources-bare").await;
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}"),
            Some(json!({
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "agent_ids": [agent_id, bare_host],
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    // With no target left there is no host whose files it could take.
    sqlx::query("UPDATE schedules SET files_mode = 'off' WHERE id = $1")
        .bind(schedule_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM schedule_targets WHERE schedule_id = $1")
        .bind(schedule_id)
        .execute(&pool)
        .await
        .unwrap();
    let resp = oneshot(&mut app, to_host_files()).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // A schedule that backs nothing up (a check) has no sources to lose.
    sqlx::query(
        "UPDATE schedules SET schedule_type = 'check', database_backup_enabled = false WHERE id = \
         $1",
    )
    .bind(schedule_id)
    .execute(&pool)
    .await
    .unwrap();
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}"),
            Some(json!({
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "files_mode": "off",
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

/// Regression test for: saving an already-enabled schedule re-probed SSH
/// reachability on every field, so a transient outage on one target blocked
/// even a plain rename or retention edit. Only a change to the target list,
/// or coming back from disabled (where the target may have gone stale while
/// paused), should need the probe.
#[sqlx::test(migrations = "./migrations")]
async fn saving_an_enabled_schedule_with_its_targets_unchanged_skips_the_reachability_probe(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "unreachable-repo-host").await;
    // `insert_test_repo` points at "storage.local", which never resolves in
    // the test environment, so any SSH probe against it fails.
    let repo_id = insert_test_repo(&pool, "unreachable-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "name": "renamed while the repo is down",
            "cron_expression": "0 4 * * *",
            "enabled": true,
            "agent_ids": [agent_id],
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "an unrelated edit to an already-enabled schedule must not require its unchanged target \
         to be reachable"
    );

    // Re-enabling from disabled must still probe: the repository may have
    // gone stale while the schedule was paused.
    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 4 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
        })),
    );
    assert_eq!(oneshot(&mut app, req).await.status(), StatusCode::OK);

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 4 * * *",
            "enabled": true,
            "agent_ids": [agent_id],
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "re-enabling a schedule must still confirm its target is reachable"
    );
}

/// A `hook_timeout_seconds` outside the allowed range must be rejected with a
/// 400, not silently clamped or accepted into the DB (which would only be
/// caught later, less clearly, by the `hook_timeout_seconds > 0` CHECK
/// constraint).
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_rejects_invalid_hook_timeout_seconds(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "bad-hook-timeout-host").await;
    let repo_id = insert_test_repo(&pool, "bad-hook-timeout-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "hook_timeout_seconds": 0,
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A `keep_*` count outside 0 to 1000000 is refused by create, update and
/// config import alike, naming the field, and nothing is stored: a negative
/// one used to break config assembly for every agent the schedule targets.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_writes_reject_out_of_range_keep_counts(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "bad-keep-host").await;
    let repo_id = insert_test_repo(&pool, "bad-keep-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    let schedule_uri = format!("/api/schedules/{schedule_id}");

    for (field, count) in [
        ("keep_hourly", -1),
        ("keep_daily", -1),
        ("keep_weekly", 1_000_001),
        ("keep_monthly", -7),
        ("keep_yearly", 1_000_001),
    ] {
        let body = merged(
            json!({
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "agent_ids": [agent_id],
                "repo_id": repo_id,
                "backup_sources": ["/etc"],
            }),
            json!({ field: count }),
        );
        let import = json!({
            "version": 1,
            "exported_at": "2026-01-01T00:00:00Z",
            "repos": [],
            "hosts": [{
                "hostname": "bad-keep-imported-host",
                "default_backup_paths": [],
                "default_exclude_patterns": [],
                "default_pre_backup_commands": [],
                "default_post_backup_commands": [],
                "hostname_patterns": [],
            }],
            "schedules": [exported_schedule(merged(
                json!({
                    "name": "bad-keep-import",
                    "repo_name": "bad-keep-repo",
                    "backup_sources": ["/etc"],
                    "targets": [],
                }),
                json!({ field: count }),
            ))],
        });
        for (method, uri, body, at) in [
            ("POST", "/api/schedules", body.clone(), ""),
            ("PUT", schedule_uri.as_str(), body, ""),
            ("POST", "/api/config/import", import, "schedules[0]."),
        ] {
            let resp = oneshot(&mut app, json_request(method, uri, Some(body))).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{method} {uri}");
            let error = body_json(resp).await.to_string();
            assert!(
                error.contains(&format!("{at}{field} must be between 0 and 1000000")),
                "{method} {uri}: {error}"
            );
        }
    }

    let schedules: Vec<(i64, i32, i32)> =
        sqlx::query_as("SELECT id, keep_daily, keep_yearly FROM schedules")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(schedules, [(schedule_id, 7, 0)]);
    let imported_hosts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE hostname = 'bad-keep-imported-host'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(imported_hosts, 0);
}

/// A negative rate limit used to be stored by an import and then broke config
/// assembly for every agent the schedule targets. Zero means no limit.
#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_refuses_a_negative_rate_limit(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_agent(&pool, "rate-host").await;
    insert_test_repo(&pool, "rate-repo").await;
    let payload = |limit: i32| {
        json!({
            "version": 1,
            "exported_at": "2026-01-01T00:00:00Z",
            "repos": [],
            "hosts": [],
            "schedules": [exported_schedule(json!({
                "name": "rate-import",
                "repo_name": "rate-repo",
                "backup_sources": ["/etc"],
                "targets": [{
                    "hostname": "rate-host",
                    "execution_order": 0,
                    "backup_sources": [],
                    "exclude_patterns": "",
                }],
                "rate_limit_kbps": limit,
            }))],
        })
    };

    let refused = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(payload(-1))),
    )
    .await;

    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);
    let error = body_json(refused).await.to_string();
    assert!(
        error.contains("schedules[0].rate_limit_kbps must not be negative"),
        "{error}"
    );
    let limits = async || -> Vec<Option<i32>> {
        sqlx::query_scalar("SELECT rate_limit_kbps FROM schedules")
            .fetch_all(&pool)
            .await
            .unwrap()
    };
    assert!(limits().await.is_empty(), "nothing is imported");

    import_config(&mut app, payload(0)).await;
    assert_eq!(limits().await, [Some(0)]);
}

/// Both ends of the range are stored as sent.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_accepts_keep_count_bounds(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "keep-bounds-host").await;
    let repo_id = insert_test_repo(&pool, "keep-bounds-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "keep_daily": 0,
            "keep_yearly": 1_000_000,
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("keep_daily").unwrap(), 0);
    assert_eq!(body.get("keep_yearly").unwrap(), 1_000_000);
}

/// A hook command may carry its own `timeout_seconds`, overriding the
/// schedule-wide default for that one command. It must survive the handler and
/// land in the stored JSONB, since that value is the whole point of the field:
/// a hypervisor dump needs hours where a `systemctl stop` beside it should
/// still give up in a minute.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_persists_per_command_hook_timeout(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "cmd-timeout-host").await;
    let repo_id = insert_test_repo(&pool, "cmd-timeout-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "hook_timeout_seconds": 60,
            "pre_backup_commands": [
                {"command": "vzdump --all 1", "timeout_seconds": 7200},
                {"command": "echo quick"},
            ],
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let commands = body.get("pre_backup_commands").unwrap().as_array().unwrap();
    assert_eq!(
        commands.first().unwrap().get("timeout_seconds").unwrap(),
        7200
    );
    assert!(
        commands
            .get(1)
            .unwrap()
            .get("timeout_seconds")
            .unwrap()
            .is_null(),
        "a command with no timeout of its own inherits the schedule's"
    );

    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT pre_backup_commands FROM schedules WHERE id = $1")
            .bind(schedule_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        json!([
            {"command": "vzdump --all 1", "timeout_seconds": 7200},
            {"command": "echo quick", "timeout_seconds": null},
        ])
    );
}

/// An API client written against the shape hook commands had before per-command
/// timeouts sends a plain array of strings. That must keep working and be
/// stored in the current shape, rather than 400 on a field the caller has never
/// heard of.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_accepts_bare_string_hook_commands(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "legacy-cmd-host").await;
    let repo_id = insert_test_repo(&pool, "legacy-cmd-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "pre_backup_commands": ["systemctl stop app"],
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let stored: serde_json::Value =
        sqlx::query_scalar("SELECT pre_backup_commands FROM schedules WHERE id = $1")
            .bind(schedule_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        json!([{"command": "systemctl stop app", "timeout_seconds": null}])
    );
}

/// A per-command timeout outside the accepted range must be rejected with a
/// 400. Zero would mean a command that can never run; an unbounded one would
/// let a stuck hook hold a schedule open indefinitely, which is what every hook
/// timeout exists to prevent.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_rejects_out_of_range_command_timeout(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "bad-cmd-timeout-host").await;
    let repo_id = insert_test_repo(&pool, "bad-cmd-timeout-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    for timeout in [json!(0), json!(86_401)] {
        let req = json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}"),
            Some(json!({
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "agent_ids": [agent_id],
                "pre_backup_commands": [{"command": "sleep 1", "timeout_seconds": timeout}],
            })),
        );
        let resp = oneshot(&mut app, req).await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "timeout_seconds {timeout} must be rejected"
        );
    }
}

/// An agent's default hook commands go through their own handler, so they need
/// the same per-command timeout support - an agent-level `vzdump` is exactly
/// the case the field was added for, and it is merged into every schedule
/// targeting that host regardless of what those schedules set.
#[sqlx::test(migrations = "./migrations")]
async fn test_agent_update_persists_per_command_hook_timeout(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('defaults-host', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let req = json_request(
        "PUT",
        "/api/agents/defaults-host",
        Some(json!({
            "default_pre_backup_commands": [
                {"command": "vzdump --all 1", "timeout_seconds": 7200},
            ],
            "default_post_backup_commands": ["rm -f /tmp/dump"],
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("default_pre_backup_commands").unwrap(),
        &json!([{"command": "vzdump --all 1", "timeout_seconds": 7200}])
    );
    assert_eq!(
        body.get("default_post_backup_commands").unwrap(),
        &json!([{"command": "rm -f /tmp/dump", "timeout_seconds": null}])
    );
}

/// The same bound applies to an agent's defaults, through the agent handler.
#[sqlx::test(migrations = "./migrations")]
async fn test_agent_update_rejects_out_of_range_command_timeout(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('bad-defaults-host', 'hash')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let req = json_request(
        "PUT",
        "/api/agents/bad-defaults-host",
        Some(json!({
            "default_pre_backup_commands": [{"command": "sleep 1", "timeout_seconds": 86401}],
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// The `missed_backup_threshold` field (how many consecutive missed backups a
/// schedule tolerates before it is marked failed and auto-disabled) must be
/// persisted through the actual `PUT /api/schedules/{id}` handler and reflected
/// back in the response body.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_persists_missed_backup_threshold(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "missed-threshold-host").await;
    let repo_id = insert_test_repo(&pool, "missed-threshold-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "missed_backup_threshold": 7,
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("missed_backup_threshold").unwrap(), 7);

    let persisted: i32 =
        sqlx::query_scalar("SELECT missed_backup_threshold FROM schedules WHERE id = $1")
            .bind(schedule_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(persisted, 7);
}

/// A `missed_backup_threshold` outside the allowed range must be rejected with a
/// 400, not silently accepted into the DB (which would only be caught later,
/// less clearly, by the `missed_backup_threshold > 0` CHECK constraint).
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_rejects_invalid_missed_backup_threshold(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "bad-missed-threshold-host").await;
    let repo_id = insert_test_repo(&pool, "bad-missed-threshold-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "missed_backup_threshold": 0,
        })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// How often a schedule tests its archives is saved, left alone by an update
/// that does not name it, and refused outside its bounds.
#[sqlx::test(migrations = "./migrations")]
async fn a_schedule_keeps_its_restore_test_interval(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let agent_id = insert_test_agent(&pool, "restore-tested-host").await;
    let repo_id = insert_test_repo(&pool, "restore-tested-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    let uri = format!("/api/schedules/{schedule_id}");
    let settings = json!({
        "cron_expression": "0 3 * * *",
        "enabled": false,
        "agent_ids": [agent_id],
    });
    let with_interval = |days: i32| {
        let mut body = settings.clone();
        let interval = [("restore_test_interval_days".to_owned(), json!(days))];
        body.as_object_mut().unwrap().extend(interval);
        body
    };

    for (body, status, kept) in [
        (settings.clone(), StatusCode::OK, 0),
        (with_interval(7), StatusCode::OK, 7),
        (settings.clone(), StatusCode::OK, 7),
        (with_interval(366), StatusCode::BAD_REQUEST, 7),
        (with_interval(-1), StatusCode::BAD_REQUEST, 7),
        (with_interval(0), StatusCode::OK, 0),
    ] {
        let resp = oneshot(&mut app, json_request("PUT", &uri, Some(body))).await;
        assert_eq!(resp.status(), status);
        let saved = get_json(&mut app, &uri).await;
        assert_eq!(saved.get("restore_test_interval_days"), Some(&json!(kept)));
    }

    let mut created = with_interval(30);
    created.as_object_mut().unwrap().extend([
        ("repo_id".to_owned(), json!(repo_id)),
        ("name".to_owned(), json!("tested")),
        ("backup_sources".to_owned(), json!(["/srv"])),
    ]);
    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/schedules", Some(created)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = body_json(resp).await;
    assert_eq!(created.get("restore_test_interval_days"), Some(&json!(30)));
}

/// `GET /api/stats/health` must expose a schedule's live miss count and its
/// configured threshold, not just the boolean `is_overdue` - the frontend needs
/// both to tell a "still under threshold" warning apart from a schedule that has
/// actually crossed it and been auto-disabled.
#[sqlx::test(migrations = "./migrations")]
async fn test_health_summary_exposes_missed_backup_counters(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "health-missed-host").await;
    let repo_id = insert_test_repo(&pool, "health-missed-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    sqlx::query(
        "UPDATE schedules SET consecutive_failures = 2, missed_backup_threshold = 5 WHERE id = $1",
    )
    .bind(schedule_id)
    .execute(&pool)
    .await
    .unwrap();

    let req = json_request("GET", "/api/stats/health", None);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let entry = body
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e.get("schedule_id").unwrap() == schedule_id)
        .expect("health summary must include the schedule");
    assert_eq!(entry.get("consecutive_missed_backups").unwrap(), 2);
    assert_eq!(entry.get("missed_backup_threshold").unwrap(), 5);
}

/// A target whose backup is running right now is not overdue: the run that
/// would clear the overdue state is already under way, so flagging it only
/// nags about work in progress.
#[sqlx::test(migrations = "./migrations")]
async fn test_health_summary_target_is_not_overdue_while_backup_runs(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "health-running-host").await;
    let repo_id = insert_test_repo(&pool, "health-running-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    sqlx::query("UPDATE schedules SET cron_expression = '0 * * * *' WHERE id = $1")
        .bind(schedule_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
         status, matched) VALUES ($1, $2, $3, NOW() - INTERVAL '3 days', NOW() - INTERVAL '3 \
         days', 'success', true)",
    )
    .bind(agent_id)
    .bind(repo_id)
    .bind(schedule_id)
    .execute(&pool)
    .await
    .unwrap();

    let is_overdue = |body: serde_json::Value| {
        body.as_array()
            .unwrap()
            .iter()
            .find(|e| e.get("schedule_id").unwrap() == schedule_id)
            .expect("health summary must include the schedule")
            .get("is_overdue")
            .unwrap()
            .as_bool()
            .unwrap()
    };

    let resp = oneshot(&mut app, json_request("GET", "/api/stats/health", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        is_overdue(body_json(resp).await),
        "control: a target with a stale success and nothing running is overdue"
    );

    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
         status, matched) VALUES ($1, $2, $3, NOW(), NOW(), 'started', true)",
    )
    .bind(agent_id)
    .bind(repo_id)
    .bind(schedule_id)
    .execute(&pool)
    .await
    .unwrap();

    let resp = oneshot(&mut app, json_request("GET", "/api/stats/health", None)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !is_overdue(body_json(resp).await),
        "a target with a backup in progress must not read as overdue"
    );
}

/// `GET /api/stats/health?schedule_id=` must answer for that schedule alone.
/// The schedule detail page renders one schedule's hosts, and the unfiltered
/// summary walks every schedule target in the installation to build a response
/// it then throws almost all of away.
#[sqlx::test(migrations = "./migrations")]
async fn test_health_summary_can_be_scoped_to_one_schedule(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "health-scope-host").await;
    let repo_id = insert_test_repo(&pool, "health-scope-repo").await;
    let wanted_schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    let other_schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request("GET", "/api/stats/health", None);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let all = body_json(resp).await;
    let all = all.as_array().unwrap().clone();
    assert!(
        all.iter()
            .any(|e| e.get("schedule_id").unwrap() == other_schedule_id),
        "an unfiltered summary must still cover every schedule"
    );

    let req = json_request(
        "GET",
        &format!("/api/stats/health?schedule_id={wanted_schedule_id}"),
        None,
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let scoped = body_json(resp).await;
    let scoped = scoped.as_array().unwrap();
    assert_eq!(scoped.len(), 1);
    assert_eq!(
        scoped.first().unwrap().get("schedule_id").unwrap(),
        wanted_schedule_id
    );
}

/// Retargeting an auto-disabled schedule away from the agent that caused the disable,
/// through the actual `PUT /api/schedules/{id}` handler (not just the DB function it
/// delegates to), must clear the stale auto-disable bookkeeping so the dropped agent
/// can never incorrectly re-enable this schedule again on a later reconnect.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_clears_auto_disable_bookkeeping_for_dropped_agent(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;

    let old_agent_id = insert_test_agent(&pool, "retarget-old-host").await;
    let new_agent_id = insert_test_agent(&pool, "retarget-new-host").await;

    let repo_id = insert_test_repo(&pool, "retarget-repo").await;
    let schedule_id = insert_test_schedule(&pool, old_agent_id, repo_id).await;

    // Simulate the scheduler having already auto-disabled this schedule after
    // repeated failures against the old (now permanently broken) agent.
    auto_disable_schedule_for(&pool, schedule_id, old_agent_id).await;

    // The realistic remediation: retarget to a working agent, leaving `enabled`
    // unchanged (false) in the same request.
    let req = schedule_update_request(schedule_id, new_agent_id, json!({}));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let row = schedule_failure_bookkeeping(&pool, schedule_id).await;
    assert!(!row.0, "retargeting alone must not re-enable the schedule");
    assert!(
        !row.1,
        "the stale auto-disable flag must be cleared once the causing agent is dropped"
    );
    assert_eq!(row.2, None);
    assert_eq!(row.3, 0);

    // The dropped agent is no longer a target, so its reconnect must never touch
    // this schedule again.
    let reenabled = server::db::reenable_system_disabled_schedules_for_agent(
        &pool,
        old_agent_id,
        Timestamp::now(),
    )
    .await
    .unwrap();
    assert_eq!(reenabled, Vec::<i64>::new());
}

/// For a multi-target schedule, retargeting through the actual `PUT
/// /api/schedules/{id}` handler must not forgive a still-targeted, still-broken
/// agent just because an unrelated sibling target was dropped in the same edit -
/// scheduler.rs's DB-level tests only covered this via
/// `db::reset_schedule_failure_tracking_if_target_dropped` directly; this exercises
/// the same scenario through the production entry point.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_does_not_reset_bookkeeping_when_only_a_sibling_target_is_dropped(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;

    let causing_agent_id = insert_test_agent(&pool, "multi-http-causing").await;
    let sibling_agent_id = insert_test_agent(&pool, "multi-http-sibling").await;

    let repo_id = insert_test_repo(&pool, "multi-http-repo").await;
    let schedule_id = insert_test_schedule(&pool, causing_agent_id, repo_id).await;
    add_schedule_target(&pool, schedule_id, sibling_agent_id).await;

    // Simulate the scheduler having already auto-disabled this schedule because of
    // causing_agent_id specifically, with sibling_agent_id an unrelated, healthy target.
    auto_disable_schedule_for(&pool, schedule_id, causing_agent_id).await;

    // Drop only the unrelated sibling; the causing agent stays a target.
    let req = schedule_update_request(schedule_id, causing_agent_id, json!({}));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let row = schedule_failure_bookkeeping(&pool, schedule_id).await;
    assert!(!row.0);
    assert!(
        row.1,
        "dropping an unrelated sibling must not clear bookkeeping the causing agent is still \
         responsible for"
    );
    assert_eq!(row.2, Some(causing_agent_id));
    assert_eq!(row.3, 3);
}

/// The inverse of the above, through the same production entry point: dropping the
/// agent actually recorded as the cause must clear the bookkeeping, even though an
/// unrelated sibling target stays on the schedule.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_clears_bookkeeping_when_causing_agent_dropped_multi_target(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;

    let causing_agent_id = insert_test_agent(&pool, "multi-http-causing-2").await;
    let sibling_agent_id = insert_test_agent(&pool, "multi-http-sibling-2").await;

    let repo_id = insert_test_repo(&pool, "multi-http-repo-2").await;
    let schedule_id = insert_test_schedule(&pool, causing_agent_id, repo_id).await;
    add_schedule_target(&pool, schedule_id, sibling_agent_id).await;

    auto_disable_schedule_for(&pool, schedule_id, causing_agent_id).await;

    // Drop the causing agent; the unrelated sibling stays a target.
    let req = schedule_update_request(schedule_id, sibling_agent_id, json!({}));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let row = schedule_failure_bookkeeping(&pool, schedule_id).await;
    assert!(!row.0, "retargeting alone must not re-enable the schedule");
    assert!(
        !row.1,
        "dropping the causing agent must clear the stale bookkeeping"
    );
    assert_eq!(row.2, None);
    assert_eq!(row.3, 0);
}

/// A schedule's `enabled`, `ignore_global_excludes`, `file_change_patterns_raw`,
/// `consecutive_failures` and `next_run_at`, as stored.
#[cfg(test)]
async fn schedule_update_state(
    pool: &PgPool,
    schedule_id: i64,
) -> (bool, bool, String, i32, Option<Timestamp>) {
    sqlx::query_as(
        "SELECT enabled, ignore_global_excludes, file_change_patterns_raw, consecutive_failures, \
         next_run_at FROM schedules WHERE id = $1",
    )
    .bind(schedule_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A `PUT /api/schedules/{id}` with only `cron_expression` and the given
/// fields - no `enabled`, unlike `schedule_update_request`.
#[cfg(test)]
fn bare_schedule_update_request(schedule_id: i64, changes: Value) -> Request<Body> {
    json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(merged(json!({ "cron_expression": "0 3 * * *" }), changes)),
    )
}

/// Gives `schedule_id` a disabled state, non-default settings and an
/// occurrence that came due an hour ago, as a schedule a user paused (or quota
/// enforcement disabled) after a couple of failures looks.
#[cfg(test)]
async fn set_schedule_update_state(pool: &PgPool, schedule_id: i64, enabled: bool) -> Timestamp {
    // Whole seconds, so it reads back from Postgres unchanged.
    let due = Timestamp::now()
        .saturating_sub(shared::time::SignedDuration::from_hours(1))
        .trunc_subsecs(0);
    sqlx::query(
        "UPDATE schedules SET enabled = $2, ignore_global_excludes = true, \
         file_change_patterns_raw = '/etc/** warn', consecutive_failures = 2, next_run_at = $3 \
         WHERE id = $1",
    )
    .bind(schedule_id)
    .bind(enabled)
    .bind(due)
    .execute(pool)
    .await
    .unwrap();
    due
}

/// An update that leaves out `enabled`, `ignore_global_excludes` and
/// `file_change_patterns_raw` keeps what the schedule has: renaming a paused
/// schedule must not re-enable it, clear its failure count, re-arm its next
/// run or reset its other settings.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_keeps_omitted_fields(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let agent_id = insert_test_agent(&pool, "omitted-fields-host").await;
    let repo_id = insert_test_repo(&pool, "omitted-fields-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    let due = set_schedule_update_state(&pool, schedule_id, false).await;

    let req = bare_schedule_update_request(schedule_id, json!({ "name": "renamed" }));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("name").unwrap(), "renamed");

    let (enabled, ignore_global_excludes, file_change_patterns_raw, failures, next_run_at) =
        schedule_update_state(&pool, schedule_id).await;
    assert!(
        !enabled,
        "an omitted `enabled` must not re-enable the schedule"
    );
    assert!(ignore_global_excludes);
    assert_eq!(file_change_patterns_raw, "/etc/** warn");
    assert_eq!(failures, 2, "failure bookkeeping must survive a rename");
    assert_eq!(next_run_at, Some(due));
}

/// The same fields, when sent, are applied - including the values the old
/// code fell back to, so they are not mistaken for "omitted".
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_applies_sent_fields(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let agent_id = insert_test_agent(&pool, "sent-fields-host").await;
    let repo_id = insert_test_repo(&pool, "sent-fields-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    let due = set_schedule_update_state(&pool, schedule_id, true).await;

    let req = bare_schedule_update_request(
        schedule_id,
        json!({
            "enabled": false,
            "ignore_global_excludes": false,
            "file_change_patterns_raw": "",
        }),
    );
    let before = Timestamp::now();
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let (enabled, ignore_global_excludes, file_change_patterns_raw, failures, next_run_at) =
        schedule_update_state(&pool, schedule_id).await;
    assert!(!enabled);
    assert!(!ignore_global_excludes);
    assert_eq!(file_change_patterns_raw, "");
    assert_eq!(
        failures, 0,
        "turning a schedule off resets its failure count"
    );
    let next_run_at = next_run_at.unwrap();
    assert_ne!(
        next_run_at, due,
        "disabling the schedule moves its next run"
    );
    assert!(next_run_at >= before);
}

/// Saving an enabled schedule without changing its cron expression keeps an
/// occurrence that is due but not yet dispatched; changing the expression
/// recomputes it, and an enabled schedule with no next run is given one.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_recomputes_next_run_only_when_timing_changes(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let agent_id = insert_test_agent(&pool, "next-run-host").await;
    let repo_id = insert_test_repo(&pool, "next-run-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    let due = set_schedule_update_state(&pool, schedule_id, true).await;

    let unchanged = json!({ "name": "renamed", "enabled": true });
    let resp = oneshot(
        &mut app,
        bare_schedule_update_request(schedule_id, unchanged.clone()),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (enabled, _, _, failures, next_run_at) = schedule_update_state(&pool, schedule_id).await;
    assert!(enabled);
    assert_eq!(failures, 2);
    assert_eq!(
        next_run_at,
        Some(due),
        "a save that does not change the timing must keep the due occurrence"
    );

    let before = Timestamp::now();
    let resp = oneshot(
        &mut app,
        bare_schedule_update_request(schedule_id, json!({ "cron_expression": "0 4 * * *" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (_, _, _, _, next_run_at) = schedule_update_state(&pool, schedule_id).await;
    assert!(
        next_run_at.unwrap() > before,
        "a new cron expression recomputes the next run"
    );

    sqlx::query("UPDATE schedules SET next_run_at = NULL WHERE id = $1")
        .bind(schedule_id)
        .execute(&pool)
        .await
        .unwrap();
    let resp = oneshot(
        &mut app,
        bare_schedule_update_request(
            schedule_id,
            merged(unchanged, json!({ "cron_expression": "0 4 * * *" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (_, _, _, _, next_run_at) = schedule_update_state(&pool, schedule_id).await;
    assert!(
        next_run_at.unwrap() > before,
        "an enabled schedule with no next run is given one"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_global_excludes_get_initially_empty(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let resp = oneshot(&mut app, get_request("/api/excludes")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("raw_text").unwrap(), "");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_global_excludes_roundtrip_preserves_blank_lines_and_comments(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let raw = "# System paths\n/proc\n/sys\n\n# Cache\n*.cache\npp:__pycache__";

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/excludes",
            Some(serde_json::json!({"raw_text": raw})),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(&mut app, get_request("/api/excludes")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("raw_text").unwrap(), raw);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_global_excludes_overwrite_replaces_fully(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    for text in &["first\nsecond\nthird", "only-this-one"] {
        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                "/api/excludes",
                Some(serde_json::json!({"raw_text": text})),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let resp = oneshot(&mut app, get_request("/api/excludes")).await;
    let body = body_json(resp).await;
    assert_eq!(body.get("raw_text").unwrap(), "only-this-one");
}

/// Global excludes apply to every schedule on every host, so a non-admin
/// replacing them could silently drop data from every backup. A viewer may
/// read them but not change them.
#[sqlx::test(migrations = "./migrations")]
async fn test_global_excludes_put_forbidden_for_non_admin(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/excludes",
            Some(serde_json::json!({"raw_text": "*.tmp"})),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let viewer_put = Request::builder()
        .uri("/api/excludes")
        .method("PUT")
        .header("content-type", "application/json")
        .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
        .body(Body::from(serde_json::json!({"raw_text": "*"}).to_string()))
        .unwrap();
    let resp = oneshot(&mut app, viewer_put).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a viewer must not be able to replace the global excludes"
    );

    let resp = oneshot(&mut app, non_admin_get_request("/api/excludes")).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a viewer may still read them"
    );
    let body = body_json(resp).await;
    assert_eq!(
        body.get("raw_text").unwrap(),
        "*.tmp",
        "a rejected change must leave the excludes as they were"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_global_excludes_change_is_audited_with_before_and_after(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    for text in ["*.tmp", "*.tmp\n/var/cache"] {
        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                "/api/excludes",
                Some(serde_json::json!({"raw_text": text})),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }

    let rows: Vec<(String, String, Option<Value>)> = sqlx::query_as(
        "SELECT username, action, details FROM audit_log WHERE action = 'set_global_excludes' \
         ORDER BY id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            (
                "integration-admin".to_owned(),
                "set_global_excludes".to_owned(),
                Some(serde_json::json!({"before": "", "after": "*.tmp"})),
            ),
            (
                "integration-admin".to_owned(),
                "set_global_excludes".to_owned(),
                Some(serde_json::json!({"before": "*.tmp", "after": "*.tmp\n/var/cache"})),
            ),
        ]
    );
}

/// Regression test for `project_upcoming_schedule_events`'s batch-hostname rewrite: the
/// projected "Scheduled" calendar event for an enabled schedule must still carry its target
/// agent's hostname, now that the lookup is a single batched query instead of one query per
/// schedule inside the loop.
#[sqlx::test(migrations = "./migrations")]
async fn test_calendar_upcoming_schedule_includes_target_hostname(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('calendar-host', 'hash-cal') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let repo_id = insert_test_repo(&pool, "calendar-repo").await;
    insert_test_schedule(&pool, agent_id, repo_id).await;

    // The seeded schedule runs daily at 03:00 UTC, so its next occurrence is
    // "later today" or "tomorrow" almost always -- except when this test
    // itself runs on the last day of the month, past 03:00 UTC, where the
    // only remaining occurrence rolls into next month. Check both months
    // rather than assuming "this month" always has an upcoming occurrence,
    // so the test doesn't flake once a month depending on when it runs.
    let now = Timestamp::now();
    let this_month = format!("{}-{:02}", now.strftime("%Y"), now.strftime("%m"));
    let next_month_date = now
        .to_zoned(jiff::tz::TimeZone::UTC)
        .date()
        .checked_add(jiff::Span::new().months(1))
        .unwrap();
    let next_month = format!(
        "{}-{:02}",
        next_month_date.strftime("%Y"),
        next_month_date.strftime("%m")
    );

    let mut scheduled_event = None;
    for month in [&this_month, &next_month] {
        let req = get_request(&format!("/api/stats/calendar?month={month}"));
        let resp = oneshot(&mut app, req).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        scheduled_event = body
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|d| d.get("events").and_then(|e| e.as_array()).unwrap().clone())
            .find(|e| e.get("status").and_then(|s| s.as_str()) == Some("scheduled"));
        if scheduled_event.is_some() {
            break;
        }
    }
    let event = scheduled_event
        .expect("an upcoming scheduled event for the new schedule, in this month or next");
    assert_eq!(
        event.get("hostname").and_then(|h| h.as_str()),
        Some("calendar-host")
    );
}

/// The backup sources of `schedule_id`, as its sources endpoint reports them.
#[cfg(test)]
async fn schedule_sources(app: &mut Router, schedule_id: i64) -> Value {
    let resp = oneshot(
        app,
        get_request(&format!("/api/schedules/{schedule_id}/sources")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await
}

/// The per-agent overrides of `schedule_id` listed under `field` of its sources.
#[cfg(test)]
async fn per_agent_patterns(app: &mut Router, schedule_id: i64, field: &str) -> Vec<Value> {
    schedule_sources(app, schedule_id)
        .await
        .get(field)
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

#[sqlx::test(migrations = "./migrations")]
async fn test_per_agent_excludes_roundtrip_preserves_raw_text(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    // Set up agent and repo directly
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('exc-host', 'hash-exc') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let repo_id = insert_test_repo(&pool, "exc-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let raw = "# Cache dirs\n*.cache\npp:__pycache__\n\n# Runtime\n/proc\n/sys";

    sqlx::query(
        "INSERT INTO per_agent_excludes (schedule_id, agent_id, raw_text) VALUES ($1, $2, $3)",
    )
    .bind(schedule_id)
    .bind(agent_id)
    .bind(raw)
    .execute(&pool)
    .await
    .unwrap();

    let per_agent = per_agent_patterns(&mut app, schedule_id, "exclude_patterns_per_agent").await;
    assert_eq!(per_agent.len(), 1);
    assert_eq!(
        per_agent.first().unwrap().get("agent_id").unwrap(),
        agent_id
    );
    assert_eq!(per_agent.first().unwrap().get("raw_text").unwrap(), raw);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_per_agent_includes_roundtrip_preserves_raw_text(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('inc-host', 'hash-inc') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let repo_id = insert_test_repo(&pool, "inc-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let raw = "# Keep these\n/home/keep\n\n/var/keep";

    sqlx::query(
        "INSERT INTO per_agent_includes (schedule_id, agent_id, raw_text) VALUES ($1, $2, $3)",
    )
    .bind(schedule_id)
    .bind(agent_id)
    .bind(raw)
    .execute(&pool)
    .await
    .unwrap();

    let per_agent = per_agent_patterns(&mut app, schedule_id, "include_patterns_per_agent").await;
    assert_eq!(per_agent.len(), 1);
    assert_eq!(
        per_agent.first().unwrap().get("agent_id").unwrap(),
        agent_id
    );
    assert_eq!(per_agent.first().unwrap().get("raw_text").unwrap(), raw);
}

/// Unlike the roundtrip test above (which seeds `per_agent_includes` by hand),
/// this drives the create endpoint itself so `insert_per_agent_includes` -
/// the create-time counterpart to the update path already exercised
/// elsewhere - actually runs.
#[sqlx::test(migrations = "./migrations")]
async fn test_create_schedule_with_per_agent_include_patterns(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('create-inc-host', \
         'hash-create-inc') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let repo_id = insert_test_repo(&pool, "create-inc-repo").await;

    let payload = json!({
        "agent_ids": [agent_id],
        "repo_id": repo_id,
        "cron_expression": "0 3 * * *",
        "enabled": false,
        "backup_sources": ["/data"],
        "include_patterns_per_agent": [
            { "agent_id": agent_id, "raw_text": "/home/keep" }
        ],
    });

    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/schedules", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let body = body_json(resp).await;
    let schedule_id = body.get("id").unwrap().as_i64().unwrap();

    let per_agent = per_agent_patterns(&mut app, schedule_id, "include_patterns_per_agent").await;
    assert_eq!(per_agent.len(), 1);
    assert_eq!(
        per_agent.first().unwrap().get("agent_id").unwrap(),
        agent_id
    );
    assert_eq!(
        per_agent.first().unwrap().get("raw_text").unwrap(),
        "/home/keep"
    );
}

/// Overrides are only for the agents a schedule runs on: one naming another
/// agent, existing or not, is refused the same way before anything is stored,
/// and an agent taken off the schedule leaves none behind.
#[sqlx::test(migrations = "./migrations")]
async fn test_per_agent_overrides_are_only_for_the_schedules_agents(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let own = insert_test_agent(&pool, "override-own").await;
    let other = insert_test_agent(&pool, "override-other").await;
    let repo_id = insert_test_repo(&pool, "override-repo").await;
    let payload = |field: &str, agent_id: i64, value: Value| {
        let mut entry = json!({ "agent_id": agent_id });
        entry
            .as_object_mut()
            .unwrap()
            .extend(value.as_object().unwrap().clone());
        let mut payload = json!({
            "agent_ids": [own],
            "repo_id": repo_id,
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "backup_sources": ["/data"],
        });
        payload
            .as_object_mut()
            .unwrap()
            .insert(field.to_owned(), json!([entry]));
        payload
    };
    let text = json!({ "raw_text": "*.tmp" });
    let fields = [
        ("backup_sources_per_agent", json!({ "paths": ["/srv"] })),
        ("exclude_patterns_per_agent", text.clone()),
        ("include_patterns_per_agent", text.clone()),
        ("file_change_patterns_per_agent", text),
        (
            "commands_per_agent",
            json!({ "pre_backup_commands": [], "post_backup_commands": [] }),
        ),
    ];
    for (field, value) in fields {
        let mut answers = Vec::new();
        for agent_id in [other, 999_999] {
            let request = payload(field, agent_id, value.clone());
            let resp = oneshot(
                &mut app,
                json_request("POST", "/api/schedules", Some(request)),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{field}");
            let body = body_json(resp).await.to_string();
            answers.push(body.replace(&agent_id.to_string(), "N"));
        }
        assert_eq!(answers.first(), answers.get(1), "{field}");
    }
    let stored: Option<i64> = sqlx::query_scalar("SELECT COUNT(*) FROM schedules")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, Some(0));

    let excludes = json!({ "raw_text": "*.bak" });
    let request = payload("exclude_patterns_per_agent", own, excludes.clone());
    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/schedules", Some(request)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let schedule_id = body_json(resp).await.get("id").unwrap().as_i64().unwrap();
    let uri = format!("/api/schedules/{schedule_id}");
    let request = payload("exclude_patterns_per_agent", other, excludes);
    let resp = oneshot(&mut app, json_request("PUT", &uri, Some(request))).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let moved = json!({ "agent_ids": [other], "cron_expression": "0 3 * * *" });
    let resp = oneshot(&mut app, json_request("PUT", &uri, Some(moved))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let left = per_agent_patterns(&mut app, schedule_id, "exclude_patterns_per_agent").await;
    assert_eq!(left, Vec::<Value>::new());
}

/// A schedule target's per-agent exclude/include/file-change-pattern
/// overrides must survive a full export -> import round trip: exported into
/// the target's own `exclude_patterns`/`include_patterns`/
/// `file_change_patterns` fields, then re-applied to the newly imported
/// schedule.
#[sqlx::test(migrations = "./migrations")]
async fn test_export_import_schedule_target_roundtrip_preserves_per_agent_overrides(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;

    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('roundtrip-host', \
         'hash-roundtrip') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let repo_id = insert_test_repo(&pool, "roundtrip-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    sqlx::query(
        "INSERT INTO per_agent_excludes (schedule_id, agent_id, raw_text) VALUES ($1, $2, $3)",
    )
    .bind(schedule_id)
    .bind(agent_id)
    .bind("*.cache")
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO per_agent_includes (schedule_id, agent_id, raw_text) VALUES ($1, $2, $3)",
    )
    .bind(schedule_id)
    .bind(agent_id)
    .bind("/home/keep")
    .execute(&pool)
    .await
    .unwrap();

    let export_resp = oneshot(&mut app, get_request("/api/config/export")).await;
    assert_eq!(export_resp.status(), StatusCode::OK);
    let export_body = body_json(export_resp).await;

    let schedules = export_body.get("schedules").unwrap().as_array().unwrap();
    assert_eq!(schedules.len(), 1);
    let schedule = schedules.first().unwrap();
    let targets = schedule.get("targets").unwrap().as_array().unwrap();
    assert_eq!(targets.len(), 1);
    let target = targets.first().unwrap();
    assert_eq!(target.get("hostname").unwrap(), "roundtrip-host");
    assert_eq!(target.get("exclude_patterns").unwrap(), "*.cache");
    assert_eq!(target.get("include_patterns").unwrap(), "/home/keep");
    assert_eq!(
        schedule
            .get("backup_sources")
            .unwrap()
            .as_array()
            .unwrap()
            .first()
            .unwrap(),
        "/home"
    );

    let import_resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(export_body)),
    )
    .await;
    assert_eq!(import_resp.status(), StatusCode::OK);
    let import_result = body_json(import_resp).await;
    assert_eq!(import_result.get("schedules_created").unwrap(), 1);

    let new_schedule_id: i64 =
        sqlx::query_scalar("SELECT id FROM schedules WHERE id != $1 ORDER BY id DESC LIMIT 1")
            .bind(schedule_id)
            .fetch_one(&pool)
            .await
            .unwrap();

    let sources_resp = oneshot(
        &mut app,
        get_request(&format!("/api/schedules/{new_schedule_id}/sources")),
    )
    .await;
    assert_eq!(sources_resp.status(), StatusCode::OK);
    let sources_body = body_json(sources_resp).await;

    let exclude_per_agent = sources_body
        .get("exclude_patterns_per_agent")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(exclude_per_agent.len(), 1);
    assert_eq!(
        exclude_per_agent.first().unwrap().get("agent_id").unwrap(),
        agent_id
    );
    assert_eq!(
        exclude_per_agent.first().unwrap().get("raw_text").unwrap(),
        "*.cache"
    );

    let include_per_agent = sources_body
        .get("include_patterns_per_agent")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(include_per_agent.len(), 1);
    assert_eq!(
        include_per_agent.first().unwrap().get("agent_id").unwrap(),
        agent_id
    );
    assert_eq!(
        include_per_agent.first().unwrap().get("raw_text").unwrap(),
        "/home/keep"
    );
}

/// The configuration export, as the API hands it out.
#[cfg(test)]
async fn export_config(app: &mut Router) -> Value {
    let resp = oneshot(app, get_request("/api/config/export")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await
}

/// The hosts of the configuration export.
#[cfg(test)]
async fn exported_hosts(app: &mut Router) -> Vec<Value> {
    export_config(app)
        .await
        .get("hosts")
        .unwrap()
        .as_array()
        .unwrap()
        .clone()
}

/// A schedule as a configuration export lists it: an enabled 03:00 backup that
/// runs its targets in parallel, keeps 7 daily, 4 weekly and 6 monthly
/// archives, compacts, and has no hooks, excludes or rate limit, but for the
/// `fields` given.
#[cfg(test)]
fn exported_schedule(fields: Value) -> Value {
    merged(
        json!({
            "schedule_type": "backup",
            "cron_expression": "0 3 * * *",
            "enabled": true,
            "canary_enabled": false,
            "execution_mode": "parallel",
            "on_failure": "stop",
            "exclude_patterns_raw": "",
            "ignore_global_excludes": false,
            "keep_hourly": 0,
            "keep_daily": 7,
            "keep_weekly": 4,
            "keep_monthly": 6,
            "keep_yearly": 0,
            "compact_enabled": true,
            "rate_limit_kbps": null,
            "pre_backup_commands": [],
            "post_backup_commands": [],
        }),
        fields,
    )
}

/// Imports the configuration `payload` and returns the import's summary.
#[cfg(test)]
async fn import_config(app: &mut Router, payload: Value) -> Value {
    let resp = oneshot(
        app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    body_json(resp).await
}

#[sqlx::test(migrations = "./migrations")]
async fn test_export_config_empty(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let body = export_config(&mut app).await;
    assert_eq!(body.get("version").unwrap(), 1);
    assert!(body.get("exported_at").unwrap().is_string());
    assert_eq!(body.get("hosts").unwrap().as_array().unwrap().len(), 0);
    assert_eq!(body.get("schedules").unwrap().as_array().unwrap().len(), 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_export_config_with_hosts(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query(
        "INSERT INTO agents (hostname, display_name, agent_token_hash, default_backup_paths, \
         default_exclude_patterns) VALUES ('export-host', 'Export Host', 'real-token', \
         ARRAY['/etc','/home'], ARRAY['*.log'])",
    )
    .execute(&pool)
    .await
    .unwrap();

    let hosts = exported_hosts(&mut app).await;
    assert_eq!(hosts.len(), 1);
    assert_eq!(
        hosts.first().unwrap().get("hostname").unwrap(),
        "export-host"
    );
    assert_eq!(
        hosts.first().unwrap().get("display_name").unwrap(),
        "Export Host"
    );
    assert_eq!(
        hosts
            .first()
            .unwrap()
            .get("default_backup_paths")
            .unwrap()
            .get(0)
            .unwrap(),
        "/etc"
    );
    assert_eq!(
        hosts
            .first()
            .unwrap()
            .get("default_backup_paths")
            .unwrap()
            .get(1)
            .unwrap(),
        "/home"
    );
    assert_eq!(
        hosts
            .first()
            .unwrap()
            .get("default_exclude_patterns")
            .unwrap()
            .get(0)
            .unwrap(),
        "*.log"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_export_config_skips_imported_token_hosts(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('real-host', 'real-token'), \
         ('imported-host', 'imported:no-auth')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let hosts = exported_hosts(&mut app).await;
    assert_eq!(hosts.len(), 1);
    assert_eq!(hosts.first().unwrap().get("hostname").unwrap(), "real-host");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_rescan_cleans_up_placeholders_whatever_they_are_called(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;
    let mut app = Router::new()
        .route(
            "/api/repos/{repo_id}/rescan",
            post(server::api::repos::rescan_repo),
        )
        .with_state(build_test_state(pool.clone()));
    sqlx::query(
        "INSERT INTO agents (hostname, display_name, agent_token_hash) VALUES ('real-host', \
         'real-host (imported)', 'real-token'), ('imported-host', 'Renamed', 'imported:no-auth')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let repo_id = insert_test_repo(&pool, "rescan-placeholder-repo").await;

    let resp = oneshot(
        &mut app,
        json_request("POST", &format!("/api/repos/{repo_id}/rescan"), None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let left: Vec<String> = sqlx::query_scalar("SELECT hostname FROM agents")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(left, ["real-host"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_creates_hosts(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [
            {
                "hostname": "new-host-1",
                "display_name": "New Host 1",
                "default_backup_paths": ["/etc", "/home"],
                "default_exclude_patterns": ["*.log"],
                "default_pre_backup_commands": [],
                "default_post_backup_commands": [],
                "hostname_patterns": []
            }
        ],
        "schedules": []
    });

    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("hosts_created").unwrap(), 1);
    assert_eq!(body.get("hosts_updated").unwrap(), 0);
    assert_eq!(body.get("schedules_created").unwrap(), 0);

    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE hostname = 'new-host-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_updates_existing_host(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('existing-host', 'real-token')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [
            {
                "hostname": "existing-host",
                "display_name": "Updated Name",
                "default_backup_paths": ["/var"],
                "default_exclude_patterns": [],
                "default_pre_backup_commands": [],
                "default_post_backup_commands": [],
                "hostname_patterns": []
            }
        ],
        "schedules": []
    });

    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("hosts_created").unwrap(), 0);
    assert_eq!(body.get("hosts_updated").unwrap(), 1);
}

/// The hostname patterns of the agent called `hostname`, in order.
#[cfg(test)]
async fn patterns_of(pool: &PgPool, hostname: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT p.pattern FROM agent_hostname_patterns p JOIN agents a ON a.id = p.agent_id WHERE \
         a.hostname = $1 ORDER BY p.pattern",
    )
    .bind(hostname)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn an_import_adds_the_hostname_patterns_a_host_does_not_have_yet(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let web = insert_test_agent(&pool, "web").await;
    server::db::patterns::add_hostname_pattern(&pool, web, "web-*")
        .await
        .unwrap();
    let host = |hostname: &str, patterns: [&str; 2]| {
        json!({
            "hostname": hostname,
            "display_name": null,
            "default_backup_paths": [],
            "default_exclude_patterns": [],
            "default_pre_backup_commands": [],
            "default_post_backup_commands": [],
            "hostname_patterns": patterns,
        })
    };
    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [host("web", ["web-*", "www-*"]), host("mail", ["mail-*", "mx-*"])],
        "schedules": [],
    });

    let body = import_config(&mut app, payload).await;

    assert_eq!(body.get("hosts_updated").unwrap(), 1);
    assert_eq!(body.get("hosts_created").unwrap(), 1);
    assert_eq!(patterns_of(&pool, "web").await, ["web-*", "www-*"]);
    assert_eq!(patterns_of(&pool, "mail").await, ["mail-*", "mx-*"]);
}

/// Regression test: two agents sharing a hostname but distinguished by
/// domain used to collide during an export/import round trip, because the
/// import matched existing hosts by hostname alone. Both agents' domains
/// would drift onto whichever one the hostname-only lookup happened to
/// return, and the second update then violated the (hostname, domain)
/// unique index instead of updating its own row.
#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_round_trip_preserves_hosts_sharing_a_hostname(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query(
        "INSERT INTO agents (hostname, domain, display_name, agent_token_hash) VALUES \
         ('dup-host', 'a.example.com', 'Dup Host A', 'token-a'), ('dup-host', 'b.example.com', \
         'Dup Host B', 'token-b')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let export_resp = oneshot(&mut app, get_request("/api/config/export")).await;
    assert_eq!(export_resp.status(), StatusCode::OK);
    let export_body = body_json(export_resp).await;

    let import_resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(export_body)),
    )
    .await;
    assert_eq!(import_resp.status(), StatusCode::OK);
    let import_result = body_json(import_resp).await;
    assert_eq!(import_result.get("hosts_created").unwrap(), 0);
    assert_eq!(import_result.get("hosts_updated").unwrap(), 2);

    let domains: Vec<Option<String>> =
        sqlx::query_scalar("SELECT domain FROM agents WHERE hostname = 'dup-host' ORDER BY domain")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        domains,
        vec![
            Some("a.example.com".to_string()),
            Some("b.example.com".to_string())
        ]
    );
}

/// The option to run the hosts' commands with own files survives a round trip,
/// and an export from before it existed starts none of them.
#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_keeps_whether_own_files_run_host_commands(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let agent_id = insert_test_agent(&pool, "own-commands-host").await;
    let repo_id = insert_test_repo(&pool, "own-commands-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    sqlx::query(
        "UPDATE schedules SET name = 'exported', files_mode = 'own', \
         run_host_commands_with_own_files = TRUE WHERE id = $1",
    )
    .bind(schedule_id)
    .execute(&pool)
    .await
    .unwrap();
    let export = get_json(&mut app, "/api/config/export").await;

    for (option, expected) in [(Some(true), true), (None, false)] {
        let mut payload = export.clone();
        let schedule = payload
            .pointer_mut("/schedules/0")
            .and_then(Value::as_object_mut)
            .unwrap();
        assert_eq!(
            schedule.remove("run_host_commands_with_own_files"),
            Some(json!(true))
        );
        if let Some(option) = option {
            schedule.insert("run_host_commands_with_own_files".to_owned(), json!(option));
        }
        let name = format!("imported {expected}");
        schedule.insert("name".to_owned(), json!(name));

        let result = import_config(&mut app, payload).await;

        assert_eq!(result.get("schedules_created").unwrap(), 1);
        let imported: bool = sqlx::query_scalar(
            "SELECT run_host_commands_with_own_files FROM schedules WHERE name = $1",
        )
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(imported, expected);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_rejects_wrong_version(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = json!({
        "version": 999,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": []
    });

    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A real ed25519 host key, in the `algorithm base64` form keys are stored in.
const IMPORT_HOST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIFBNcbprxcCBe2J4jOg+0kVX/zutBM1qj+LlLjN1dY+B";

fn repo_import_payload(name: &str, host: &str, port: i64, provider: Option<&str>) -> Value {
    let mut repo = json!({
        "name": name,
        "repo_path": "./backups/offsite",
        "ssh_user": "u1",
        "ssh_host": host,
        "ssh_port": port,
        "compression": "lz4",
        "encryption": "repokey-blake2",
        "enabled": true,
        "sync_schedule": null,
        "ssh_host_key": null,
    });
    if let (Some(provider), Some(fields)) = (provider, repo.as_object_mut()) {
        fields.insert("provider".to_owned(), json!(provider));
    }
    json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [],
        "repos": [repo],
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_creates_a_provider_host_with_its_provider(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = repo_import_payload("offsite", "u1.your-storagebox.de", 23, Some("hetzner"));
    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.get("repos_created").unwrap(), 1);

    let hosts = body_json(oneshot(&mut app, get_request("/api/repo-hosts")).await).await;
    let host = hosts.as_array().unwrap().first().unwrap().clone();
    assert_eq!(host.get("ssh_host").unwrap(), "u1.your-storagebox.de");
    assert_eq!(host.get("ssh_port").unwrap(), 23);
    assert_eq!(host.get("provider").unwrap(), "hetzner");

    // The provider is exported again, so a restored server keeps it.
    let export = body_json(oneshot(&mut app, get_request("/api/config/export")).await).await;
    let repo = export
        .get("repos")
        .unwrap()
        .as_array()
        .unwrap()
        .first()
        .unwrap()
        .clone();
    assert_eq!(repo.get("provider").unwrap(), "hetzner");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_without_a_provider_is_a_generic_host(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = repo_import_payload("plain", "nas.lan", 22, None);
    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let hosts = body_json(oneshot(&mut app, get_request("/api/repo-hosts")).await).await;
    let host = hosts.as_array().unwrap().first().unwrap().clone();
    assert_eq!(host.get("provider").unwrap(), "generic");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_refuses_a_provider_on_the_wrong_port(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = repo_import_payload("offsite", "u1.your-storagebox.de", 22, Some("hetzner"));
    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A repository import payload whose repository carries `ssh_host_key`.
#[cfg(test)]
fn repo_import_payload_with_host_key(ssh_host_key: &str) -> Value {
    let mut payload = repo_import_payload("keyed", "nas.lan", 2222, None);
    *payload.pointer_mut("/repos/0/ssh_host_key").unwrap() = json!(ssh_host_key);
    payload
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_normalises_and_pins_a_host_key(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = repo_import_payload_with_host_key(&format!("  {IMPORT_HOST_KEY}  root@nas "));
    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("repos_created").unwrap(), 1);

    let stored: Option<String> = sqlx::query_scalar(
        "SELECT h.ssh_host_key FROM repos r JOIN repo_hosts h ON h.id = r.repo_host_id WHERE \
         r.name = 'keyed'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored.as_deref(), Some(IMPORT_HOST_KEY));
    let pinned = server::db::ssh_host_keys::get_pin(&pool, "nas.lan", 2222)
        .await
        .unwrap();
    assert_eq!(pinned.as_deref(), Some(IMPORT_HOST_KEY));

    // Importing it again updates the repository and keeps the same pin.
    let payload = repo_import_payload_with_host_key(&format!("{IMPORT_HOST_KEY} again"));
    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("repos_updated").unwrap(), 1);
    let pinned = server::db::ssh_host_keys::get_pin(&pool, "nas.lan", 2222)
        .await
        .unwrap();
    assert_eq!(pinned.as_deref(), Some(IMPORT_HOST_KEY));
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_refuses_a_host_key_that_is_not_one_and_writes_nothing(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;
    let unknown_algorithm =
        "foo@example.com \
         AAAAD2Zvb0BleGFtcGxlLmNvbQAAACB4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eA==";

    for key in ["ssh-ed25519 AAAA root@nas", "garbage", unknown_algorithm] {
        let resp = oneshot(
            &mut app,
            json_request(
                "POST",
                "/api/config/import",
                Some(repo_import_payload_with_host_key(key)),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{key}");
        let message = body_json(resp).await.to_string();
        assert!(
            message.contains("repos[0].ssh_host_key "),
            "{key}: {message}"
        );
    }

    let repos: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM repos")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(repos, 0);
    let pins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ssh_host_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(pins, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_provider_presets_endpoint_lists_every_provider(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let resp = oneshot(&mut app, get_request("/api/repo-hosts/providers")).await;

    assert_eq!(resp.status(), StatusCode::OK);
    let presets = body_json(resp).await;
    let providers: Vec<&str> = presets
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.get("provider").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(providers, ["generic", "hetzner", "rsync_net", "borgbase"]);
    let hetzner = presets.as_array().unwrap().get(1).unwrap();
    assert_eq!(
        hetzner.get("defaults").unwrap().get("ssh_port").unwrap(),
        23
    );
    assert_eq!(
        hetzner.get("defaults").unwrap().get("remote_borg").unwrap(),
        "borg-1.4"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_warns_on_missing_repo(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('sched-host', 'real-token')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [
            exported_schedule(json!({
                "name": "orphan-schedule",
                "repo_name": "nonexistent-repo",
                "backup_sources": [],
                "targets": [
                    {
                        "hostname": "sched-host",
                        "execution_order": 0,
                        "backup_sources": [],
                        "exclude_patterns": ""
                    }
                ]
            }))
        ]
    });

    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("schedules_created").unwrap(), 0);
    let warnings = body.get("warnings").unwrap().as_array().unwrap();
    assert_ne!(warnings.len(), 0);
}

/// An export from before files modes that sets only some of a schedule's
/// own file fields is imported as "own", and the host values that schedule
/// used to inherit are written into it, as the migration does: its paths
/// when the export gives none, and its excludes, file change patterns and
/// commands combined with the schedule's. Without that it would back up
/// nothing at all.
#[sqlx::test(migrations = "./migrations")]
async fn importing_an_older_export_keeps_what_its_backups_read(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "older-repo").await;

    let full: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash, default_backup_paths, \
         default_exclude_patterns, default_file_change_patterns_raw, default_pre_backup_commands, \
         default_post_backup_commands) VALUES ('older-full', 'real-token', ARRAY['/etc', '/srv'], \
         ARRAY['*.cache'], '/var/** ignore', '[{\"command\": \"stop app\"}]', '[{\"command\": \
         \"start app\"}]') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let bare: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('older-bare', 'real-token') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let split: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash, default_exclude_patterns, \
         default_file_change_patterns_raw) VALUES ('older-split', 'real-token', ARRAY['*.bak'], \
         '/opt/** fatal') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    // No files_mode: written before there was one.
    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [exported_schedule(json!({
            "name": "older-schedule",
            "enabled": false,
            "exclude_patterns_raw": "*.tmp",
            "pre_backup_commands": ["sync"],
            "repo_name": "older-repo",
            "backup_sources": [],
            "targets": [
                { "hostname": "older-full", "execution_order": 0, "backup_sources": [],
                  "exclude_patterns": "" },
                { "hostname": "older-bare", "execution_order": 1, "backup_sources": [],
                  "exclude_patterns": "" },
                { "hostname": "older-split", "execution_order": 2, "backup_sources": ["/opt"],
                  "exclude_patterns": "*.log", "file_change_patterns": "/opt/db/** ignore" }
            ]
        }))]
    });
    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let (schedule_id, files_mode): (i64, String) =
        sqlx::query_as("SELECT id, files_mode FROM schedules WHERE name = 'older-schedule'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(files_mode, "own");

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/schedules/{schedule_id}/sources")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let sources = body_json(resp).await;
    let for_host = |field: &str, agent_id: i64| {
        sources
            .get(field)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry.get("agent_id").unwrap().as_i64() == Some(agent_id))
            .cloned()
    };

    // The full host's own values, as the old merge read them.
    assert_eq!(
        for_host("backup_sources_per_agent", full)
            .unwrap()
            .get("paths")
            .unwrap(),
        &json!(["/etc", "/srv"])
    );
    assert_eq!(
        for_host("exclude_patterns_per_agent", full)
            .unwrap()
            .get("raw_text")
            .unwrap(),
        &json!("*.cache\n*.tmp")
    );
    assert_eq!(
        for_host("file_change_patterns_per_agent", full)
            .unwrap()
            .get("raw_text")
            .unwrap(),
        &json!("/var/** ignore")
    );
    let commands = for_host("commands_per_agent", full).unwrap();
    let names = |list: &serde_json::Value| -> Vec<String> {
        list.as_array()
            .unwrap()
            .iter()
            .map(|c| c.get("command").unwrap().as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(
        names(commands.get("pre_backup_commands").unwrap()),
        ["stop app", "sync"]
    );
    assert_eq!(
        names(commands.get("post_backup_commands").unwrap()),
        ["start app"]
    );

    // A target's own values replaced the schedule's, so the host's are
    // combined with those; its own paths are kept as they are.
    assert_eq!(
        for_host("backup_sources_per_agent", split)
            .unwrap()
            .get("paths")
            .unwrap(),
        &json!(["/opt"])
    );
    assert_eq!(
        for_host("exclude_patterns_per_agent", split)
            .unwrap()
            .get("raw_text")
            .unwrap(),
        &json!("*.bak\n*.log")
    );
    assert_eq!(
        for_host("file_change_patterns_per_agent", split)
            .unwrap()
            .get("raw_text")
            .unwrap(),
        &json!("/opt/db/** ignore\n/opt/** fatal")
    );
    assert!(for_host("commands_per_agent", split).is_none());

    // A host with nothing of its own adds nothing, and read no paths before.
    for field in [
        "backup_sources_per_agent",
        "exclude_patterns_per_agent",
        "file_change_patterns_per_agent",
        "commands_per_agent",
    ] {
        assert!(for_host(field, bare).is_none(), "{field}");
    }
}

/// A schedule naming a host this server does not know gets a placeholder
/// host, and keeps that target's own include and file change patterns; two
/// repositories sharing a tag share one tag row.
#[sqlx::test(migrations = "./migrations")]
async fn importing_creates_placeholder_hosts_and_reuses_tags(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let repo = |name: &str, path: &str| {
        json!({
            "name": name,
            "repo_path": path,
            "ssh_user": "borg",
            "ssh_host": "remote",
            "ssh_port": 22,
            "compression": "lz4",
            "encryption": "repokey",
            "enabled": true,
            "sync_schedule": "0 0 * * *",
            "quota_warn_bytes": null,
            "quota_critical_bytes": null,
            "quota_warn_action": "",
            "quota_critical_action": "",
            "tags": ["shared"]
        })
    };
    let payload = json!({
        "version": 1,
        "exported_at": "2026-06-01T00:00:00Z",
        "hosts": [],
        "repos": [repo("ghost-repo", "/backups/ghost"), repo("ghost-repo-2", "/backups/ghost2")],
        "schedules": [exported_schedule(json!({
            "name": "ghost-schedule",
            "enabled": false,
            "files_mode": "own",
            "repo_name": "ghost-repo",
            "backup_sources": ["/srv"],
            "targets": [{
                "hostname": "ghost-host",
                "execution_order": 0,
                "backup_sources": [],
                "exclude_patterns": "",
                "include_patterns": "/srv/keep",
                "file_change_patterns": "/srv/db/** ignore"
            }]
        }))]
    });
    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("schedules_created").unwrap(), 1);
    let warnings = body.get("warnings").unwrap().to_string();
    assert!(
        warnings.contains("created placeholder agent \\\"ghost-host\\\""),
        "{warnings}"
    );

    let (agent_id, token): (i64, String) =
        sqlx::query_as("SELECT id, agent_token_hash FROM agents WHERE hostname = 'ghost-host'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(token, server::db::IMPORTED_TOKEN_HASH);
    let patterns: (String, String) = sqlx::query_as(
        "SELECT i.raw_text, f.raw_text FROM per_agent_includes i JOIN \
         per_agent_file_change_patterns f ON f.schedule_id = i.schedule_id AND f.agent_id = \
         i.agent_id WHERE i.agent_id = $1",
    )
    .bind(agent_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        patterns,
        ("/srv/keep".to_owned(), "/srv/db/** ignore".to_owned())
    );

    let tags: Vec<i64> = sqlx::query_scalar(
        "SELECT rt.tag_id FROM repo_tags rt JOIN repos r ON r.id = rt.repo_id WHERE r.name LIKE \
         'ghost-repo%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(tags.len(), 2);
    assert_eq!(tags.first(), tags.get(1), "both repositories share one tag");
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_creates_schedule_with_matching_repo(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let repo_id = insert_test_repo(&pool, "import-repo").await;
    let _ = repo_id;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('import-target', 'real-token')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [
            exported_schedule(json!({
                "name": "import-schedule",
                "pre_backup_commands": ["/usr/bin/pre.sh"],
                "repo_name": "import-repo",
                "backup_sources": ["/home"],
                "targets": [
                    {
                        "hostname": "import-target",
                        "execution_order": 0,
                        "backup_sources": ["/etc"],
                        "exclude_patterns": "*.tmp"
                    }
                ]
            }))
        ]
    });

    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("schedules_created").unwrap(), 1);
    assert_eq!(body.get("warnings").unwrap().as_array().unwrap().len(), 0);
}

/// A config import is untrusted input (an uploaded file, not a value that
/// already passed through the `POST`/`PUT /api/schedules` handlers' own
/// `validate_hook_timeout_seconds` check) - an out-of-range value must be
/// clamped into the same 1..=3600 bound those handlers enforce, not inserted
/// verbatim.
#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_clamps_out_of_range_hook_timeout_seconds(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    insert_test_repo(&pool, "import-repo-clamp").await;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('import-clamp-target', \
         'real-token')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [
            exported_schedule(json!({
                "name": "import-schedule-too-high",
                "hook_timeout_seconds": 999_999_999,
                "repo_name": "import-repo-clamp",
                "backup_sources": ["/home"],
                "targets": [
                    {
                        "hostname": "import-clamp-target",
                        "execution_order": 0,
                        "backup_sources": ["/etc"],
                        "exclude_patterns": ""
                    }
                ]
            })),
            exported_schedule(json!({
                "name": "import-schedule-too-low",
                "cron_expression": "0 4 * * *",
                "hook_timeout_seconds": -5,
                "repo_name": "import-repo-clamp",
                "backup_sources": ["/home"],
                "targets": [
                    {
                        "hostname": "import-clamp-target",
                        "execution_order": 0,
                        "backup_sources": ["/etc"],
                        "exclude_patterns": ""
                    }
                ]
            }))
        ]
    });

    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("schedules_created").unwrap(), 2);

    let timeouts: Vec<i32> = sqlx::query_scalar(
        "SELECT hook_timeout_seconds FROM schedules WHERE name IN ('import-schedule-too-high', \
         'import-schedule-too-low') ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // Alphabetical: "import-schedule-too-high" sorts before "import-schedule-too-low".
    assert_eq!(timeouts, vec![3600, 1]);
}

/// An import keeps how often a schedule tests its archives, within the
/// bounds the schedule handlers accept; an export from before restore tests
/// leaves them off.
#[sqlx::test(migrations = "./migrations")]
async fn an_import_takes_over_the_restore_test_interval(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "import-repo-tested").await;
    insert_test_agent(&pool, "import-host-tested").await;
    let schedule = |name: &str, interval: Value| {
        let mut schedule = exported_schedule(json!({
            "name": name,
            "repo_name": "import-repo-tested",
            "backup_sources": ["/home"],
            "targets": [{
                "hostname": "import-host-tested",
                "execution_order": 0,
                "backup_sources": [],
                "exclude_patterns": "",
            }],
        }));
        if !interval.is_null() {
            let fields = schedule.as_object_mut().unwrap();
            fields.insert("restore_test_interval_days".to_owned(), interval);
        }
        schedule
    };
    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [
            schedule("a-weekly", json!(7)),
            schedule("b-too-high", json!(5000)),
            schedule("c-negative", json!(-1)),
            schedule("d-older", Value::Null),
        ]
    });
    import_config(&mut app, payload).await;

    let intervals: Vec<i32> =
        sqlx::query_scalar("SELECT restore_test_interval_days FROM schedules ORDER BY name")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(intervals, [7, 365, 0, 0]);
    let exported = export_config(&mut app).await;
    let first = exported.pointer("/schedules/0").unwrap();
    assert_eq!(first.get("restore_test_interval_days"), Some(&json!(7)));
}

/// The LVM snapshot size an import names is clamped into the 1..=100 the
/// schedule handlers accept, like the hook timeout above, rather than
/// rejecting the whole upload.
#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_clamps_out_of_range_lvm_snapshot_percent(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    insert_test_repo(&pool, "import-repo-lvm").await;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('import-lvm-target', \
         'real-token')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [
            exported_schedule(json!({
                "name": "import-lvm-too-high",
                "fs_snapshot": "best_effort",
                "lvm_snapshot_percent": 250,
                "repo_name": "import-repo-lvm",
                "backup_sources": ["/home"],
                "targets": [
                    {
                        "hostname": "import-lvm-target",
                        "execution_order": 0,
                        "backup_sources": ["/etc"],
                        "exclude_patterns": ""
                    }
                ]
            })),
            exported_schedule(json!({
                "name": "import-lvm-too-low",
                "cron_expression": "0 4 * * *",
                "fs_snapshot": "best_effort",
                "lvm_snapshot_percent": 0,
                "repo_name": "import-repo-lvm",
                "backup_sources": ["/home"],
                "targets": [
                    {
                        "hostname": "import-lvm-target",
                        "execution_order": 0,
                        "backup_sources": ["/etc"],
                        "exclude_patterns": ""
                    }
                ]
            }))
        ]
    });

    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("schedules_created").unwrap(), 2);

    let percents: Vec<i16> = sqlx::query_scalar(
        "SELECT lvm_snapshot_percent FROM schedules WHERE name IN ('import-lvm-too-high', \
         'import-lvm-too-low') ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // Alphabetical: "import-lvm-too-high" sorts before "import-lvm-too-low".
    assert_eq!(percents, vec![100, 1]);
}

/// Same reasoning as the schedule-wide timeout above, for the per-command one:
/// an import is best-effort across many schedules, so an out-of-range value on
/// one hook is clamped into the accepted bound rather than aborting the whole
/// upload.
#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_clamps_out_of_range_command_timeout(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    insert_test_repo(&pool, "import-repo-cmd-clamp").await;

    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('import-cmd-clamp-target', \
         'real-token')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let payload = json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [
            exported_schedule(json!({
                "name": "import-schedule-cmd-clamp",
                "pre_backup_commands": [
                    {"command": "sleep 1", "timeout_seconds": 999_999_999},
                    {"command": "sleep 2", "timeout_seconds": 0},
                    "systemctl stop app",
                ],
                "hook_timeout_seconds": 60,
                "repo_name": "import-repo-cmd-clamp",
                "backup_sources": ["/home"],
                "targets": [
                    {
                        "hostname": "import-cmd-clamp-target",
                        "execution_order": 0,
                        "backup_sources": ["/etc"],
                        "exclude_patterns": ""
                    }
                ]
            }))
        ]
    });

    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let stored: serde_json::Value = sqlx::query_scalar(
        "SELECT pre_backup_commands FROM schedules WHERE name = 'import-schedule-cmd-clamp'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        json!([
            {"command": "sleep 1", "timeout_seconds": 86_400},
            {"command": "sleep 2", "timeout_seconds": 1},
            {"command": "systemctl stop app", "timeout_seconds": null},
        ])
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_export_then_import_roundtrip(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query(
        "INSERT INTO agents (hostname, display_name, agent_token_hash, default_backup_paths, \
         default_exclude_patterns) VALUES ('roundtrip-host', 'RT Host', 'real-token', \
         ARRAY['/etc'], ARRAY['*.swp'])",
    )
    .execute(&pool)
    .await
    .unwrap();

    let export = export_config(&mut app).await;

    sqlx::query("DELETE FROM agents WHERE hostname = 'roundtrip-host'")
        .execute(&pool)
        .await
        .unwrap();

    let body = import_config(&mut app, export).await;
    assert_eq!(body.get("hosts_created").unwrap(), 1);

    let paths: Vec<String> = sqlx::query_scalar(
        "SELECT default_backup_paths FROM agents WHERE hostname = 'roundtrip-host'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(paths, vec!["/etc"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_config_repo_with_tags(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = json!({
        "version": 1,
        "exported_at": "2026-06-01T00:00:00Z",
        "hosts": [],
        "schedules": [],
        "repos": [
            {
                "name": "tagged-repo",
                "repo_path": "/backups/tagged",
                "ssh_user": "borg",
                "ssh_host": "remote",
                "ssh_port": 22,
                "compression": "lz4",
                "encryption": "repokey",
                "enabled": true,
                "sync_schedule": "0 0,12 * * *",
                "quota_warn_bytes": null,
                "quota_critical_bytes": null,
                "quota_warn_action": "",
                "quota_critical_action": "",
                "tags": ["critical", "production"]
            }
        ]
    });

    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("repos_created").unwrap(), 1);

    let repo_id: i64 = sqlx::query_scalar("SELECT id FROM repos WHERE name = 'tagged-repo'")
        .fetch_one(&pool)
        .await
        .unwrap();

    assert_tagged_critical_and_production(&pool, repo_id).await;
}

/// Asserts that `repo_id` carries exactly the repository tags `critical` and `production`.
#[cfg(test)]
async fn assert_tagged_critical_and_production(pool: &PgPool, repo_id: i64) {
    let tag_rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.name, t.scope FROM tags t JOIN repo_tags rt ON rt.tag_id = t.id WHERE \
         rt.repo_id = $1 ORDER BY t.name",
    )
    .bind(repo_id)
    .fetch_all(pool)
    .await
    .unwrap();

    assert_eq!(tag_rows.len(), 2);
    assert_eq!(
        tag_rows.first().unwrap(),
        &("critical".to_string(), "repo".to_string())
    );
    assert_eq!(
        tag_rows.get(1).unwrap(),
        &("production".to_string(), "repo".to_string())
    );
}

/// The agents `schedule_id` has a pending backup report for.
#[cfg(test)]
async fn pending_report_agents(pool: &PgPool, schedule_id: i64) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT agent_id FROM backup_reports WHERE schedule_id = $1 AND status = 'pending'",
    )
    .bind(schedule_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn test_export_then_import_repo_roundtrip(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;

    // Create a repo with all the trimmings: quota, SSH host key, tags.
    let encryption_key: [u8; 32] =
        shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();
    let passphrase_encrypted =
        shared::crypto::encrypt_passphrase("borg-pass", &encryption_key).unwrap();
    let repo_id: i64 = sqlx::query_scalar(
        "WITH host AS (INSERT INTO repo_hosts (ssh_host, ssh_port) VALUES ($4, $5) ON CONFLICT \
         (ssh_host) DO UPDATE SET ssh_port = EXCLUDED.ssh_port RETURNING id) INSERT INTO repos \
         (name, repo_path, ssh_user, repo_host_id, passphrase_encrypted, compression, encryption, \
         sync_schedule) SELECT $1, $2, $3, host.id, $6, $7, $8, NULL FROM host RETURNING id",
    )
    .bind("roundtrip-repo")
    .bind("/backups/roundtrip")
    .bind("borg")
    .bind("remote-host")
    .bind(2222i32)
    .bind(&passphrase_encrypted)
    .bind("lz4")
    .bind("repokey")
    .fetch_one(&pool)
    .await
    .unwrap();

    // Insert SSH host key
    sqlx::query(
        "UPDATE repo_hosts SET ssh_host_key = $2 WHERE id = (SELECT repo_host_id FROM repos WHERE \
         name = $1)",
    )
    .bind("roundtrip-repo")
    .bind(IMPORT_HOST_KEY)
    .execute(&pool)
    .await
    .unwrap();

    // Insert quota
    sqlx::query(
        "INSERT INTO repo_quotas (repo_id, warn_bytes, critical_bytes, warn_action, \
         critical_action, enabled, updated_at) VALUES ($1, $2, $3, $4, $5, true, NOW())",
    )
    .bind(repo_id)
    .bind(1_000_000_000i64)
    .bind(2_000_000_000i64)
    .bind("notify_only")
    .bind("block_backups")
    .execute(&pool)
    .await
    .unwrap();

    // Create tags and associate them with the repo
    let tag1_id: i64 = sqlx::query_scalar(
        "INSERT INTO tags (name, color, scope) VALUES ('critical', '#EF4444', 'repo') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let tag2_id: i64 = sqlx::query_scalar(
        "INSERT INTO tags (name, color, scope) VALUES ('production', '#3B82F6', 'repo') RETURNING \
         id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO repo_tags (repo_id, tag_id) VALUES ($1, $2)")
        .bind(repo_id)
        .bind(tag1_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO repo_tags (repo_id, tag_id) VALUES ($1, $2)")
        .bind(repo_id)
        .bind(tag2_id)
        .execute(&pool)
        .await
        .unwrap();

    // Export config
    let mut app = build_test_app(pool.clone());
    let export = export_config(&mut app).await;

    // The export must contain one repo
    let repos = export.get("repos").and_then(|v| v.as_array()).unwrap();
    assert_eq!(repos.len(), 1);
    let repo = repos.first().unwrap();
    assert_eq!(repo["name"], "roundtrip-repo");
    assert_eq!(repo["ssh_host_key"], IMPORT_HOST_KEY);
    assert_eq!(repo["quota_warn_bytes"], 1_000_000_000);
    assert_eq!(repo["quota_critical_bytes"], 2_000_000_000);
    assert_eq!(repo["quota_warn_action"], "notify_only");
    assert_eq!(repo["quota_critical_action"], "block_backups");
    assert!(
        repo["tags"]
            .as_array()
            .unwrap()
            .contains(&json!("critical"))
    );
    assert!(
        repo["tags"]
            .as_array()
            .unwrap()
            .contains(&json!("production"))
    );
    // Passphrase must never be exported
    assert!(repo.get("passphrase").is_none());

    // Repo was created without a sync schedule; the export must preserve that
    assert!(
        repo.get("sync_schedule").and_then(|v| v.as_str()).is_none(),
        "sync_schedule must be null in the export when the repo has none"
    );

    // Wipe the repo
    sqlx::query("DELETE FROM repo_tags WHERE repo_id = $1")
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM tags")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM repo_quotas WHERE repo_id = $1")
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE repo_hosts SET ssh_host_key = NULL WHERE id = (SELECT repo_host_id FROM repos \
         WHERE name = 'roundtrip-repo')",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM repos WHERE id = $1")
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();

    // Re-import the same export
    let body = import_config(&mut app, export).await;
    assert_eq!(body.get("repos_created").unwrap(), 1);

    // Verify the repo was restored
    let new_repo_id: i64 = sqlx::query_scalar("SELECT id FROM repos WHERE name = 'roundtrip-repo'")
        .fetch_one(&pool)
        .await
        .unwrap();

    // Check SSH host key
    let host_key: String = sqlx::query_scalar(
        "SELECT h.ssh_host_key FROM repos r JOIN repo_hosts h ON h.id = r.repo_host_id WHERE \
         r.name = 'roundtrip-repo'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(host_key, IMPORT_HOST_KEY);

    // Check quota
    let (warn_bytes, critical_bytes, warn_action, critical_action): (
        Option<i64>,
        Option<i64>,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT warn_bytes, critical_bytes, warn_action, critical_action FROM repo_quotas WHERE \
         repo_id = $1",
    )
    .bind(new_repo_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(warn_bytes, Some(1_000_000_000));
    assert_eq!(critical_bytes, Some(2_000_000_000));
    assert_eq!(warn_action, "notify_only");
    assert_eq!(critical_action, "block_backups");

    // Check tags (scope must be 'repo', not 'global')
    assert_tagged_critical_and_production(&pool, new_repo_id).await;

    // Repo was created without a sync schedule; re-import must preserve null
    let imported_sync_schedule: Option<String> =
        sqlx::query_scalar("SELECT sync_schedule FROM repos WHERE id = $1")
            .bind(new_repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        imported_sync_schedule.is_none(),
        "re-imported repo must have null sync_schedule (not DB default)"
    );

    // The imported repo should be marked as importing (placeholder passphrase)
    let importing: bool =
        sqlx::query_scalar("SELECT importing FROM repo_import_state WHERE repo_id = $1")
            .bind(new_repo_id)
            .fetch_optional(&pool)
            .await
            .unwrap()
            .unwrap_or(false);
    assert!(
        importing,
        "imported repo must be guarded against scheduler sync"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_repo_updates_existing(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;

    // Start with a repo
    let encryption_key: [u8; 32] =
        shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();
    let passphrase_encrypted =
        shared::crypto::encrypt_passphrase("original-pass", &encryption_key).unwrap();
    let repo_id: i64 = sqlx::query_scalar(
        "WITH host AS (INSERT INTO repo_hosts (ssh_host, ssh_port) VALUES ($4, $5) ON CONFLICT \
         (ssh_host) DO UPDATE SET ssh_port = EXCLUDED.ssh_port RETURNING id) INSERT INTO repos \
         (name, repo_path, ssh_user, repo_host_id, passphrase_encrypted, compression, encryption) \
         SELECT $1, $2, $3, host.id, $6, $7, $8 FROM host RETURNING id",
    )
    .bind("update-repo")
    .bind("/backups/original")
    .bind("borg")
    .bind("old-host")
    .bind(22i32)
    .bind(&passphrase_encrypted)
    .bind("lz4")
    .bind("repokey")
    .fetch_one(&pool)
    .await
    .unwrap();

    // Give it a tag so we can verify update-side tag sync
    let tag_id: i64 = sqlx::query_scalar(
        "INSERT INTO tags (name, color, scope) VALUES ('legacy', '#888888', 'repo') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO repo_tags (repo_id, tag_id) VALUES ($1, $2)")
        .bind(repo_id)
        .bind(tag_id)
        .execute(&pool)
        .await
        .unwrap();

    // Give it an SSH host key
    sqlx::query(
        "UPDATE repo_hosts SET ssh_host_key = $2 WHERE id = (SELECT repo_host_id FROM repos WHERE \
         name = $1)",
    )
    .bind("update-repo")
    .bind("old-host-key")
    .execute(&pool)
    .await
    .unwrap();

    // Give it a quota
    sqlx::query(
        "INSERT INTO repo_quotas (repo_id, warn_bytes, critical_bytes, warn_action, \
         critical_action, enabled, updated_at) VALUES ($1, $2, $3, $4, $5, true, NOW())",
    )
    .bind(repo_id)
    .bind(500_000_000i64)
    .bind(1_000_000_000i64)
    .bind("notify_only")
    .bind("notify_only")
    .execute(&pool)
    .await
    .unwrap();

    // Import a config that matches the same repo name but with different settings
    let payload = json!({
        "version": 1,
        "exported_at": "2026-06-01T00:00:00Z",
        "hosts": [],
        "schedules": [],
        "repos": [
            {
                "name": "update-repo",
                "repo_path": "/backups/updated",
                "ssh_user": "borg",
                "ssh_host": "new-host",
                "ssh_port": 2222,
                "compression": "zstd",
                "encryption": "repokey",
                "enabled": true,
                "sync_schedule": "0 */6 * * *",
                "ssh_host_key": IMPORT_HOST_KEY,
                "quota_warn_bytes": 2_000_000_000,
                "quota_critical_bytes": 2_000_000_000,
                "quota_warn_action": "notify_only",
                "quota_critical_action": "block_backups",
                "tags": ["updated-tag"]
            }
        ]
    });

    let mut app = build_test_app(pool.clone());
    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("repos_updated").unwrap(), 1);
    assert_eq!(body.get("repos_created").unwrap(), 0);

    // Verify the repo was updated, not duplicated
    let repo_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM repos WHERE name = 'update-repo'")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(repo_ids.len(), 1);
    let updated_id = *repo_ids.first().unwrap();
    assert_eq!(updated_id, repo_id);

    // Verify updated fields
    let (repo_path, ssh_host, ssh_port, compression, sync_schedule): (
        String,
        String,
        i32,
        String,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT r.repo_path, h.ssh_host, h.ssh_port, r.compression, r.sync_schedule FROM repos r \
         JOIN repo_hosts h ON h.id = r.repo_host_id WHERE r.id = $1",
    )
    .bind(updated_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(repo_path, "/backups/updated");
    assert_eq!(ssh_host, "new-host");
    assert_eq!(ssh_port, 2222);
    assert_eq!(compression, "zstd,3");
    assert_eq!(sync_schedule.as_deref(), Some("0 */6 * * *"));

    // Verify SSH host key was updated
    let host_key: String = sqlx::query_scalar(
        "SELECT h.ssh_host_key FROM repos r JOIN repo_hosts h ON h.id = r.repo_host_id WHERE \
         r.name = 'update-repo'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(host_key, IMPORT_HOST_KEY);

    // Verify quota was upserted
    let (warn_bytes, critical_bytes, warn_action, critical_action): (
        Option<i64>,
        Option<i64>,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT warn_bytes, critical_bytes, warn_action, critical_action FROM repo_quotas WHERE \
         repo_id = $1",
    )
    .bind(updated_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(warn_bytes, Some(2_000_000_000));
    assert_eq!(critical_bytes, Some(2_000_000_000));
    assert_eq!(warn_action, "notify_only");
    assert_eq!(critical_action, "block_backups");

    // Verify tags were synced (old tag replaced by new one)
    let tag_names: Vec<String> = sqlx::query_scalar(
        "SELECT t.name FROM tags t JOIN repo_tags rt ON rt.tag_id = t.id WHERE rt.repo_id = $1 \
         ORDER BY t.name",
    )
    .bind(updated_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(tag_names, vec!["updated-tag"]);
}

#[sqlx::test(migrations = "./migrations")]
async fn test_import_repo_clears_sync_schedule(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;

    // Create a repo WITH a sync schedule
    let encryption_key: [u8; 32] =
        shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();
    let passphrase_encrypted =
        shared::crypto::encrypt_passphrase("borg-pass", &encryption_key).unwrap();
    let repo_id: i64 = sqlx::query_scalar(
        "WITH host AS (INSERT INTO repo_hosts (ssh_host, ssh_port) VALUES ($4, $5) ON CONFLICT \
         (ssh_host) DO UPDATE SET ssh_port = EXCLUDED.ssh_port RETURNING id) INSERT INTO repos \
         (name, repo_path, ssh_user, repo_host_id, passphrase_encrypted, compression, encryption, \
         sync_schedule) SELECT $1, $2, $3, host.id, $6, $7, $8, $9 FROM host RETURNING id",
    )
    .bind("clear-schedule-repo")
    .bind("/backups/scheduled")
    .bind("borg")
    .bind("old-host")
    .bind(22i32)
    .bind(&passphrase_encrypted)
    .bind("lz4")
    .bind("repokey")
    .bind("0 0,12 * * *")
    .fetch_one(&pool)
    .await
    .unwrap();

    // Import a config that matches the same repo name with sync_schedule: null
    let payload = json!({
        "version": 1,
        "exported_at": "2026-06-01T00:00:00Z",
        "hosts": [],
        "schedules": [],
        "repos": [
            {
                "name": "clear-schedule-repo",
                "repo_path": "/backups/scheduled",
                "ssh_user": "borg",
                "ssh_host": "old-host",
                "ssh_port": 22,
                "compression": "lz4",
                "encryption": "repokey",
                "enabled": true,
                "sync_schedule": null
            }
        ]
    });

    let mut app = build_test_app(pool.clone());
    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("repos_updated").unwrap(), 1);

    // Verify the repo still exists (single row)
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM repos WHERE name = 'clear-schedule-repo'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(count, 1);

    // Verify sync_schedule was cleared to NULL
    let sync_schedule: Option<String> =
        sqlx::query_scalar("SELECT sync_schedule FROM repos WHERE id = $1")
            .bind(repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        sync_schedule.is_none(),
        "importing with null sync_schedule must clear the existing schedule"
    );
}

/// A second host key, for a host that already trusts [`IMPORT_HOST_KEY`].
const OTHER_IMPORT_HOST_KEY: &str =
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8g";

/// An import of the repository [`insert_test_repo`] created as `name`, at
/// its own address and settings but for `fields`.
#[cfg(test)]
fn existing_repo_import(name: &str, fields: Value) -> Value {
    let repo = merged(
        json!({
            "name": name,
            "repo_path": "/backups/test",
            "ssh_user": "backup",
            "ssh_host": "storage.local",
            "ssh_port": 22,
            "compression": "lz4",
            "encryption": "repokey",
            "enabled": true,
            "sync_schedule": null,
            "ssh_host_key": null,
        }),
        fields,
    );
    json!({
        "version": 1,
        "exported_at": "2026-01-01T00:00:00Z",
        "hosts": [],
        "schedules": [],
        "repos": [repo],
    })
}

/// Posts the import `payload`, expecting it refused with `status`, and returns
/// the refusal's message.
#[cfg(test)]
async fn refused_import(app: &mut Router, payload: Value, status: StatusCode) -> String {
    let resp = oneshot(
        app,
        json_request("POST", "/api/config/import", Some(payload)),
    )
    .await;
    assert_eq!(resp.status(), status);
    body_json(resp).await.to_string()
}

/// The count the `SELECT COUNT(*) ...` statement `count` returns.
#[cfg(test)]
async fn row_count(pool: &PgPool, count: &'static str) -> i64 {
    sqlx::query_scalar(count).fetch_one(pool).await.unwrap()
}

/// The stored compression, encryption, path and relocation flag of `name`.
#[cfg(test)]
async fn stored_repo(pool: &PgPool, name: &str) -> (String, String, String, bool) {
    sqlx::query_as(
        "SELECT compression, encryption, repo_path, relocation_pending FROM repos WHERE name = $1",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn an_import_with_a_bogus_compression_or_encryption_writes_nothing(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "kept").await;

    for (field, value) in [("compression", "bogus"), ("encryption", "rot13")] {
        let mut payload = existing_repo_import("kept", json!({ "compression": "zstd,9" }));
        let bogus = merged(
            payload.pointer("/repos/0").unwrap().clone(),
            json!({ "name": "new-one", field: value }),
        );
        payload
            .get_mut("repos")
            .unwrap()
            .as_array_mut()
            .unwrap()
            .push(bogus);
        *payload.get_mut("hosts").unwrap() = json!([{
            "hostname": "imported-host",
            "display_name": null,
            "default_backup_paths": [],
            "default_exclude_patterns": [],
            "default_pre_backup_commands": [],
            "default_post_backup_commands": [],
            "hostname_patterns": [],
        }]);

        let message = refused_import(&mut app, payload, StatusCode::BAD_REQUEST).await;
        assert!(message.contains(&format!("repos[1].{field}")), "{message}");
    }

    // Neither the valid repository before it nor the host was written.
    assert_eq!(
        stored_repo(&pool, "kept").await,
        (
            "lz4".to_owned(),
            "repokey".to_owned(),
            "/backups/test".to_owned(),
            false
        )
    );
    assert_eq!(row_count(&pool, "SELECT COUNT(*) FROM repos").await, 1);
    assert_eq!(
        row_count(
            &pool,
            "SELECT COUNT(*) FROM agents WHERE hostname = 'imported-host'"
        )
        .await,
        0
    );
    // Every repository still reads back, so the repository pages work.
    let resp = oneshot(&mut app, get_request("/api/repos")).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[sqlx::test(migrations = "./migrations")]
async fn an_imported_compression_is_stored_in_its_normal_form(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "kept").await;

    let payload = existing_repo_import(
        "kept",
        json!({ "compression": " zlib ", "encryption": "keyfile-blake2" }),
    );
    import_config(&mut app, payload).await;

    let (compression, encryption, _, _) = stored_repo(&pool, "kept").await;
    assert_eq!(compression, "zlib,6");
    assert_eq!(encryption, "keyfile-blake2");
}

#[sqlx::test(migrations = "./migrations")]
async fn the_database_refuses_a_compression_or_encryption_it_cannot_read(pool: sqlx::PgPool) {
    const COMPRESSION: &str = "UPDATE repos SET compression = $2 WHERE id = $1";
    const ENCRYPTION: &str = "UPDATE repos SET encryption = $2 WHERE id = $1";
    let repo_id = insert_test_repo(&pool, "kept").await;

    for (update, value) in [
        (COMPRESSION, "bogus"),
        (COMPRESSION, "zstd,"),
        (COMPRESSION, "zstd,99999999999"),
        (ENCRYPTION, "rot13"),
    ] {
        let refused = sqlx::query(update)
            .bind(repo_id)
            .bind(value)
            .execute(&pool)
            .await;
        assert!(refused.is_err(), "{update} with {value} was stored");
    }
    for (update, value) in [
        (COMPRESSION, "none"),
        (COMPRESSION, "zstd"),
        (COMPRESSION, "zstd,22"),
        (COMPRESSION, "zlib,-1"),
        (ENCRYPTION, "authenticated-blake2"),
        (ENCRYPTION, "none"),
    ] {
        sqlx::query(update)
            .bind(repo_id)
            .bind(value)
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_failure_part_way_through_an_import_leaves_nothing_imported(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    // The first repository is valid and would be created; the second names a
    // provider that refuses its port, which only the write finds out.
    let mut payload = repo_import_payload("first", "nas.lan", 22, None);
    let second = repo_import_payload("second", "u1.your-storagebox.de", 22, Some("hetzner"));
    payload
        .get_mut("repos")
        .unwrap()
        .as_array_mut()
        .unwrap()
        .push(second.pointer("/repos/0").unwrap().clone());

    refused_import(&mut app, payload, StatusCode::BAD_REQUEST).await;

    assert_eq!(row_count(&pool, "SELECT COUNT(*) FROM repos").await, 0);
    assert_eq!(row_count(&pool, "SELECT COUNT(*) FROM repo_hosts").await, 0);
    assert_eq!(
        row_count(&pool, "SELECT COUNT(*) FROM repo_import_state").await,
        0
    );
    assert_eq!(
        row_count(&pool, "SELECT COUNT(*) FROM repo_quotas").await,
        0
    );
    let entry = sqlx::query_scalar::<_, Value>(
        "SELECT details FROM audit_log WHERE action = 'import_config'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(entry.to_string().contains("\"repos_created\":0"), "{entry}");
}

#[sqlx::test(migrations = "./migrations")]
async fn importing_an_existing_repository_checks_it_like_an_edit(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "kept").await;

    // A port out of range.
    let message = refused_import(
        &mut app,
        existing_repo_import("kept", json!({ "ssh_port": 0 })),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(message.contains("repos[0].ssh_port"), "{message}");

    // A move onto a known host that trusts a key: the host has to present it,
    // and this one does not answer.
    sqlx::query("INSERT INTO repo_hosts (ssh_host, ssh_port, ssh_host_key) VALUES ($1, 1, $2)")
        .bind("127.0.0.1")
        .bind(IMPORT_HOST_KEY)
        .execute(&pool)
        .await
        .unwrap();
    let message = refused_import(
        &mut app,
        existing_repo_import("kept", json!({ "ssh_host": "127.0.0.1", "ssh_port": 1 })),
        StatusCode::BAD_GATEWAY,
    )
    .await;
    assert!(message.contains("repos[0]: "), "{message}");

    assert_eq!(
        stored_repo(&pool, "kept").await,
        (
            "lz4".to_owned(),
            "repokey".to_owned(),
            "/backups/test".to_owned(),
            false
        )
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn importing_a_repository_off_its_append_only_login_keeps_queued_deletions(
    pool: sqlx::PgPool,
) {
    let mut app = authed_app_on(&pool).await;
    let repo_id = insert_test_repo(&pool, "vault").await;
    sqlx::query(
        "INSERT INTO append_only_logins (repo_host_id, ssh_user) SELECT repo_host_id, ssh_user \
         FROM repos WHERE id = $1",
    )
    .bind(repo_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO repo_pending_deletions (repo_id, archive_name, due_at) VALUES ($1, 'old', \
         NOW())",
    )
    .bind(repo_id)
    .execute(&pool)
    .await
    .unwrap();

    let message = refused_import(
        &mut app,
        existing_repo_import("vault", json!({ "ssh_user": "somebody-else" })),
        StatusCode::CONFLICT,
    )
    .await;
    assert!(
        message.contains("repos[0]: archive deletions are queued"),
        "{message}"
    );
    let ssh_user: String = sqlx::query_scalar("SELECT ssh_user FROM repos WHERE id = $1")
        .bind(repo_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(ssh_user, "backup");
}

#[sqlx::test(migrations = "./migrations")]
async fn importing_a_repository_at_a_new_path_marks_it_relocated(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "kept").await;

    let body = import_config(
        &mut app,
        existing_repo_import("kept", json!({ "repo_path": "/backups/moved" })),
    )
    .await;
    assert_eq!(body.get("repos_updated").unwrap(), 1);

    let (_, _, repo_path, relocation_pending) = stored_repo(&pool, "kept").await;
    assert_eq!(repo_path, "/backups/moved");
    assert!(relocation_pending);
}

/// The import is stored before its moves are followed, so one that cannot be
/// followed is a warning beside the counts, not a failed import.
#[sqlx::test(migrations = "./migrations")]
async fn an_import_whose_move_cannot_be_followed_is_still_reported_as_stored(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "kept").await;
    sqlx::raw_sql(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE EXCEPTION \
         'refused'; END $$; CREATE TRIGGER refuse BEFORE DELETE ON repo_maintenance FOR EACH \
         STATEMENT EXECUTE FUNCTION refuse()",
    )
    .execute(&pool)
    .await
    .unwrap();

    let body = import_config(
        &mut app,
        existing_repo_import("kept", json!({ "repo_path": "/backups/moved" })),
    )
    .await;

    assert_eq!(body.get("repos_updated").unwrap(), 1);
    let warnings = body.get("warnings").unwrap().to_string();
    assert!(warnings.contains("append-only state"), "{warnings}");
    assert!(!warnings.contains("refused"), "{warnings}");
    let (_, _, repo_path, _) = stored_repo(&pool, "kept").await;
    assert_eq!(repo_path, "/backups/moved");
    let entry = sqlx::query_scalar::<_, Value>(
        "SELECT details FROM audit_log WHERE action = 'import_config'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(entry.to_string().contains("\"repos_updated\":1"), "{entry}");
}

/// A repository without a quota still has none after its own export, which
/// names no quota, is imported back.
#[sqlx::test(migrations = "./migrations")]
async fn importing_a_repository_without_a_quota_gives_it_none(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "kept").await;
    let export = body_json(oneshot(&mut app, get_request("/api/config/export")).await).await;
    assert_eq!(export.pointer("/repos/0/quota_enabled"), Some(&Value::Null));

    import_config(&mut app, export).await;

    assert_eq!(
        row_count(&pool, "SELECT COUNT(*) FROM repo_quotas").await,
        0
    );
}

/// A quota action this server does not know does not fail the import: it is
/// warned about, and the quota only notifies.
#[sqlx::test(migrations = "./migrations")]
async fn an_import_with_an_unknown_quota_action_warns_and_only_notifies(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    insert_test_repo(&pool, "kept").await;

    let body = import_config(
        &mut app,
        existing_repo_import(
            "kept",
            json!({
                "quota_warn_bytes": 100,
                "quota_warn_action": "explode",
                "quota_critical_action": "block_backups",
            }),
        ),
    )
    .await;

    let warnings = body.get("warnings").unwrap().as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = warnings.first().unwrap().as_str().unwrap();
    assert!(
        warning.starts_with(
            "repo \"kept\": invalid quota_warn_action \"explode\", falling back to default: "
        ),
        "{warning}"
    );
    let actions: (String, String) =
        sqlx::query_as("SELECT warn_action, critical_action FROM repo_quotas")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        actions,
        ("notify_only".to_owned(), "block_backups".to_owned())
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn an_import_keeps_the_host_key_a_shared_host_already_trusts(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let payload = repo_import_payload_with_host_key(IMPORT_HOST_KEY);
    import_config(&mut app, payload).await;

    // Another repository on the same host, exported with another key.
    let mut payload = repo_import_payload_with_host_key(OTHER_IMPORT_HOST_KEY);
    *payload.pointer_mut("/repos/0/name").unwrap() = json!("neighbour");
    let body = import_config(&mut app, payload).await;
    assert_eq!(body.get("repos_created").unwrap(), 1);
    let warnings = body.get("warnings").unwrap().to_string();
    assert!(
        warnings.contains("kept the SSH host key already trusted for nas.lan:2222"),
        "{warnings}"
    );

    let host_key: Option<String> =
        sqlx::query_scalar("SELECT ssh_host_key FROM repo_hosts WHERE ssh_host = 'nas.lan'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(host_key.as_deref(), Some(IMPORT_HOST_KEY));
    let pinned = server::db::ssh_host_keys::get_pin(&pool, "nas.lan", 2222)
        .await
        .unwrap();
    assert_eq!(pinned.as_deref(), Some(IMPORT_HOST_KEY));
}

/// Whether the quota of `name` is enabled.
#[cfg(test)]
async fn quota_enabled(pool: &PgPool, name: &str) -> bool {
    sqlx::query_scalar(
        "SELECT q.enabled FROM repo_quotas q JOIN repos r ON r.id = q.repo_id WHERE r.name = $1",
    )
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_disabled_quota_stays_disabled_through_export_and_import(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;
    let repo_id = insert_test_repo(&pool, "kept").await;
    sqlx::query(
        "INSERT INTO repo_quotas (repo_id, warn_bytes, warn_action, critical_action, enabled) \
         VALUES ($1, 100, 'notify_only', 'block_backups', false)",
    )
    .bind(repo_id)
    .execute(&pool)
    .await
    .unwrap();

    let export = export_config(&mut app).await;
    assert_eq!(export.pointer("/repos/0/quota_enabled").unwrap(), false);
    import_config(&mut app, export.clone()).await;
    assert!(!quota_enabled(&pool, "kept").await);

    // An export from before the flag was exported keeps the existing quota's.
    let mut older = export.clone();
    older
        .pointer_mut("/repos/0")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("quota_enabled");
    import_config(&mut app, older.clone()).await;
    assert!(!quota_enabled(&pool, "kept").await);

    // ... and enables a quota the repository did not have.
    *older.pointer_mut("/repos/0/name").unwrap() = json!("new-one");
    import_config(&mut app, older).await;
    assert!(quota_enabled(&pool, "new-one").await);

    // The flag, when present, is applied.
    let mut enabled = export;
    *enabled.pointer_mut("/repos/0/quota_enabled").unwrap() = json!(true);
    import_config(&mut app, enabled).await;
    assert!(quota_enabled(&pool, "kept").await);
}

// -- admin-only enforcement on agent-mutating endpoints --

const NON_ADMIN_SESSION_ID: &str = "non-admin-session-id-000000000000000";

#[cfg(test)]
async fn create_non_admin_user_and_session(pool: &PgPool) {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ('integration-viewer', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx') ON CONFLICT (username) DO \
         UPDATE SET username = EXCLUDED.username RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    grant_role(pool, user_id, "viewer").await;

    upsert_session(pool, user_id, NON_ADMIN_SESSION_ID).await;
}

/// The id of the `integration-viewer` user [`create_non_admin_user_and_session`] creates.
#[cfg(test)]
async fn viewer_user_id(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT id FROM users WHERE username = $1")
        .bind("integration-viewer")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Lets `integration-viewer` see `repo_id` and change the schedules that write to it.
#[cfg(test)]
async fn let_viewer_modify_schedules_on(pool: &PgPool, repo_id: i64) {
    sqlx::query(
        "INSERT INTO repo_permissions (user_id, repo_id, can_view, can_modify_schedules) VALUES \
         ($1, $2, true, true)",
    )
    .bind(viewer_user_id(pool).await)
    .bind(repo_id)
    .execute(pool)
    .await
    .unwrap();
}

/// Adds `repo_id` to `schedule_id` as a second, optional copy.
#[cfg(test)]
async fn add_optional_schedule_copy(pool: &PgPool, schedule_id: i64, repo_id: i64) {
    sqlx::query(
        "INSERT INTO schedule_repos (schedule_id, repo_id, execution_order, required) VALUES ($1, \
         $2, 1, FALSE)",
    )
    .bind(schedule_id)
    .bind(repo_id)
    .execute(pool)
    .await
    .unwrap();
}

/// A clean database with only `integration-viewer` and its session, and the test app on it.
#[cfg(test)]
async fn non_admin_test_app() -> (PgPool, Router) {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let app = build_test_app(pool.clone());
    (pool, app)
}

/// A JSON `PUT` of `body` to `uri` as `integration-viewer`.
#[cfg(test)]
fn non_admin_put_request(uri: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("PUT")
        .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap()
}

#[cfg(test)]
fn non_admin_delete_request(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("DELETE")
        .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
        .body(Body::empty())
        .unwrap()
}

#[cfg(test)]
fn non_admin_get_request(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("GET")
        .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
        .body(Body::empty())
        .unwrap()
}

#[cfg(test)]
fn non_admin_post_request_without_body(uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method("POST")
        .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
        .body(Body::empty())
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn repo_list_hides_quota_config_from_viewer_but_shows_it_to_admin(pool: sqlx::PgPool) {
    let repo_id = insert_test_repo(&pool, "quota-visibility-repo").await;
    server::db::quota::upsert_quota(
        &pool,
        repo_id,
        Some(500),
        Some(1_000),
        shared::types::QuotaAction::NotifyOnly,
        shared::types::QuotaAction::BlockBackups,
        true,
    )
    .await
    .unwrap();

    create_non_admin_user_and_session(&pool).await;
    grant_repo_view(&pool, "integration-viewer", repo_id).await;
    create_test_user_and_session(&pool).await;
    let mut app = build_test_app(pool);

    let viewer_resp = oneshot(&mut app, non_admin_get_request("/api/repos/stats")).await;
    let viewer_status = viewer_resp.status();
    let viewer_repos = body_json(viewer_resp).await;
    assert_eq!(viewer_status, StatusCode::OK, "body: {viewer_repos:?}");
    let viewer_repo = viewer_repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r.get("name").is_some_and(|n| n == "quota-visibility-repo"))
        .expect("viewer should still see the repo itself");
    assert!(
        viewer_repo.get("quota").is_some_and(Value::is_null),
        "a viewer must not see quota configuration, which is otherwise gated to operators/admins"
    );

    let admin_resp = oneshot(&mut app, get_request("/api/repos/stats")).await;
    assert_eq!(admin_resp.status(), StatusCode::OK);
    let admin_repos = body_json(admin_resp).await;
    let admin_repo = admin_repos
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r.get("name").is_some_and(|n| n == "quota-visibility-repo"))
        .expect("admin should see the repo");
    let admin_quota = admin_repo.get("quota").unwrap();
    assert_eq!(admin_quota.get("warn_bytes").unwrap(), 500);
    assert_eq!(admin_quota.get("critical_bytes").unwrap(), 1_000);
    assert_eq!(admin_quota.get("critical_action").unwrap(), "block_backups");
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_agent_forbidden_for_non_admin(pool: sqlx::PgPool) {
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('guarded-host', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        non_admin_delete_request("/api/agents/guarded-host"),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a non-admin user must not be able to delete an agent"
    );

    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE hostname = 'guarded-host'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        remaining, 1,
        "the agent must still exist after a rejected delete"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn delete_agent_allowed_for_admin(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('admin-host', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let resp = oneshot(&mut app, delete_request("/api/agents/admin-host")).await;
    assert_eq!(
        resp.status(),
        StatusCode::NO_CONTENT,
        "an admin user must be able to delete an agent"
    );

    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE hostname = 'admin-host'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        remaining, 0,
        "the agent should be removed by an admin delete"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn get_logs_forbidden_for_non_admin(pool: sqlx::PgPool) {
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool);

    let resp = oneshot(&mut app, non_admin_get_request("/api/logs")).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a non-admin user must not be able to read logs"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn get_logs_allowed_for_admin(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;
    let mut app = build_test_app(pool);

    let resp = oneshot(&mut app, get_request("/api/logs")).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "an admin user must be able to read logs"
    );
}

// -- must_change_password enforcement --

const MCP_SESSION_ID: &str = "must-change-password-session-0000000";

#[cfg(test)]
async fn create_must_change_password_user_and_session(pool: &PgPool) {
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, must_change_password) VALUES ('mcp-user', \
         '$2b$12$xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx', true) ON CONFLICT \
         (username) DO UPDATE SET must_change_password = true RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    grant_role(pool, user_id, "admin").await;

    upsert_session(pool, user_id, MCP_SESSION_ID).await;
}

#[cfg(test)]
fn mcp_session_request(method: &str, uri: &str) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method(method)
        .header("cookie", format!("session={MCP_SESSION_ID}"))
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn must_change_password_blocks_regular_endpoints() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_must_change_password_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    let resp = oneshot(&mut app, mcp_session_request("GET", "/api/agents")).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "must_change_password should block access to /api/agents"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn must_change_password_allows_me_endpoint() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_must_change_password_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    let resp = oneshot(&mut app, mcp_session_request("GET", "/api/auth/me")).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "/api/auth/me should be accessible even with must_change_password"
    );
    let body = body_json(resp).await;
    assert_eq!(body.get("must_change_password").unwrap(), true);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_list_schedules_for_repo() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "sched-repo-endpoint").await;
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('sched-endpoint-host', 'hash2') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    // Returns schedules for the correct repo
    let req = get_request(&format!("/api/repos/{repo_id}/schedules"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let schedules = body.as_array().unwrap();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules.first().unwrap().get("id").unwrap(), schedule_id);
    assert_eq!(
        schedules
            .first()
            .unwrap()
            .get("target_hostnames")
            .unwrap()
            .as_array()
            .unwrap()
            .first()
            .unwrap(),
        "sched-endpoint-host"
    );

    // Returns empty list for a different repo
    let other_repo_id = insert_test_repo(&pool, "sched-repo-other").await;
    let req = get_request(&format!("/api/repos/{other_repo_id}/schedules"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.as_array().unwrap().len(), 0);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_run_schedule_now_restricted_to_agent_ids() {
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let repo_id = insert_test_repo(&pool, "run-now-repo").await;
    let agent_a: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('run-now-a', 'hash-a') RETURNING \
         id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let agent_b: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('run-now-b', 'hash-b') RETURNING \
         id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let schedule_id = insert_test_schedule(&pool, agent_a, repo_id).await;
    sqlx::query(
        "INSERT INTO schedule_targets (schedule_id, agent_id, execution_order) VALUES ($1, $2, 1)",
    )
    .bind(schedule_id)
    .bind(agent_b)
    .execute(&pool)
    .await
    .unwrap();

    // Restricting to agent_a only should insert a pending report for agent_a, not agent_b.
    let req = json_request(
        "POST",
        &format!("/api/schedules/{schedule_id}/run"),
        Some(json!({ "agent_ids": [agent_a] })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let pending_agents = pending_report_agents(&pool, schedule_id).await;
    assert_eq!(pending_agents, vec![agent_a]);

    // An agent_id that isn't a target of this schedule is rejected.
    let req = json_request(
        "POST",
        &format!("/api/schedules/{schedule_id}/run"),
        Some(json!({ "agent_ids": [999_999_999] })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // Omitting agent_ids runs every target.
    sqlx::query("DELETE FROM backup_reports WHERE schedule_id = $1")
        .bind(schedule_id)
        .execute(&pool)
        .await
        .unwrap();
    let req = json_request(
        "POST",
        &format!("/api/schedules/{schedule_id}/run"),
        Some(json!({})),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let mut pending_agents: Vec<i64> = sqlx::query_scalar(
        "SELECT agent_id FROM backup_reports WHERE schedule_id = $1 AND status = 'pending'",
    )
    .bind(schedule_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    pending_agents.sort_unstable();
    let mut expected = vec![agent_a, agent_b];
    expected.sort_unstable();
    assert_eq!(pending_agents, expected);

    // The manual run is dispatched to a tracked background task; wait for it
    // rather than letting the runtime tear down mid-flight. Racing it left
    // this module's coverage differing between runs of identical code.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

/// Regression test for: `run_schedule_now` used to require a JSON body
/// unconditionally, which would reject any pre-existing caller (a saved
/// script, an external integration) that sends no body and no `Content-Type`
/// at all - the contract before `agent_ids` filtering was added. The body is
/// now optional, and an absent one is treated the same as `{}`.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_run_schedule_now_without_a_body_runs_every_target() {
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let repo_id = insert_test_repo(&pool, "run-now-no-body-repo").await;
    let agent_id = insert_test_agent(&pool, "run-now-no-body").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = post_request_without_body(&format!("/api/schedules/{schedule_id}/run"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let pending_agents = pending_report_agents(&pool, schedule_id).await;
    assert_eq!(pending_agents, vec![agent_id]);

    // The manual run is dispatched to a tracked background task; wait for it
    // rather than letting the runtime tear down mid-flight. Racing it left
    // this module's coverage differing between runs of identical code.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

/// The bug this guards: manual "Run now" dispatched from the denormalised
/// `schedules.repo_id` alone, so a two-target schedule quietly wrote only its
/// primary copy - while the scheduler, rewired onto `schedule_repos`, wrote
/// both. Same schedule, two different outcomes depending on who started it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_run_schedule_now_covers_every_target_repository() {
    let (pool, mut app) = authed_test_app().await;

    let primary = insert_test_repo(&pool, "run-now-primary-repo").await;
    let offsite = insert_test_repo(&pool, "run-now-offsite-repo").await;
    let agent_id = insert_test_agent(&pool, "run-now-two-targets").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, primary).await;
    add_optional_schedule_copy(&pool, schedule_id, offsite).await;

    let req = post_request_without_body(&format!("/api/schedules/{schedule_id}/run"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let mut pending_repos: Vec<i64> = sqlx::query_scalar(
        "SELECT repo_id FROM backup_reports WHERE schedule_id = $1 AND status = 'pending'",
    )
    .bind(schedule_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    pending_repos.sort_unstable();
    let mut expected = vec![primary, offsite];
    expected.sort_unstable();
    assert_eq!(
        pending_repos, expected,
        "a manual run must queue every target the scheduler would write"
    );
}

/// A schedule whose repository was deleted keeps existing with `repo_id`
/// set to NULL (the foreign key is `ON DELETE SET NULL`). Running or
/// cancelling it has no repository to check permissions against or write to,
/// so both are refused up front instead of queueing a run with no target.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_run_and_cancel_refuse_a_schedule_without_a_repository() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "run-now-orphaned-repo").await;
    let agent_id = insert_test_agent(&pool, "run-now-orphaned").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
    sqlx::query("DELETE FROM repos WHERE id = $1")
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();

    for action in ["run", "cancel"] {
        let req = post_request_without_body(&format!("/api/schedules/{schedule_id}/{action}"));
        let resp = oneshot(&mut app, req).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{action}");
        let body = body_json(resp).await;
        assert_eq!(
            body.get("error").and_then(Value::as_str),
            Some("schedule has no repository assigned"),
            "{action}"
        );
    }
    assert_eq!(
        pending_report_agents(&pool, schedule_id).await,
        Vec::<i64>::new()
    );
}

/// Retrying one failed copy from the Logs tab names its (host, repository)
/// pair: only that repository is queued, not the copies that succeeded, and a
/// repository the schedule does not write is refused.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_run_schedule_now_restricted_to_repo_ids() {
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let primary = insert_test_repo(&pool, "run-now-retry-primary").await;
    let offsite = insert_test_repo(&pool, "run-now-retry-offsite").await;
    let unrelated = insert_test_repo(&pool, "run-now-retry-unrelated").await;
    let agent_id = insert_test_agent(&pool, "run-now-retry").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, primary).await;
    add_optional_schedule_copy(&pool, schedule_id, offsite).await;

    let req = json_request(
        "POST",
        &format!("/api/schedules/{schedule_id}/run"),
        Some(json!({ "agent_ids": [agent_id], "repo_ids": [offsite] })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let pending_repos: Vec<i64> = sqlx::query_scalar(
        "SELECT repo_id FROM backup_reports WHERE schedule_id = $1 AND status = 'pending'",
    )
    .bind(schedule_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        pending_repos,
        vec![offsite],
        "a retry of one copy must not re-run the others"
    );

    let req = json_request(
        "POST",
        &format!("/api/schedules/{schedule_id}/run"),
        Some(json!({ "repo_ids": [unrelated] })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

/// The bug this guards: a manual run was authorised against the schedule's
/// primary alone while dispatching to every target, so an operator holding
/// nothing on the offsite copy could start a real borg run into it on demand.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn running_a_schedule_needs_permission_on_every_target_repository() {
    let (pool, mut app) = non_admin_test_app().await;

    let granted_repo = insert_test_repo(&pool, "run-perm-granted-repo").await;
    let ungranted_repo = insert_test_repo(&pool, "run-perm-ungranted-repo").await;
    let agent_id = insert_test_agent(&pool, "run-perm-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, granted_repo).await;
    add_optional_schedule_copy(&pool, schedule_id, ungranted_repo).await;

    let_viewer_modify_schedules_on(&pool, granted_repo).await;

    let req = Request::builder()
        .uri(format!("/api/schedules/{schedule_id}/run"))
        .method("POST")
        .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
        .body(Body::empty())
        .unwrap();
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "starting a run that writes into a repository the caller cannot modify must be refused"
    );

    let pending: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE schedule_id = $1 AND status = 'pending'",
    )
    .bind(schedule_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pending, 0, "the refused run must not queue anything");
}

/// Retrying one copy only writes into that repository, so permission on that
/// one (and the schedule's primary, which gates the schedule itself) is enough:
/// an operator who administers the primary can retry its failed copy even
/// without rights on the schedule's other targets.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn retrying_one_repository_needs_permission_only_on_that_repository() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let (mut app, state) = build_test_app_with_state(pool.clone());

    let granted_repo = insert_test_repo(&pool, "retry-perm-granted-repo").await;
    let ungranted_repo = insert_test_repo(&pool, "retry-perm-ungranted-repo").await;
    let agent_id = insert_test_agent(&pool, "retry-perm-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, granted_repo).await;
    add_optional_schedule_copy(&pool, schedule_id, ungranted_repo).await;
    let_viewer_modify_schedules_on(&pool, granted_repo).await;

    let retry = |repo_id: i64| {
        Request::builder()
            .uri(format!("/api/schedules/{schedule_id}/run"))
            .method("POST")
            .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "repo_ids": [repo_id] }).to_string()))
            .unwrap()
    };

    let resp = oneshot(&mut app, retry(ungranted_repo)).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "retrying into a repository the caller cannot modify must be refused"
    );

    let resp = oneshot(&mut app, retry(granted_repo)).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let pending_repos: Vec<i64> = sqlx::query_scalar(
        "SELECT repo_id FROM backup_reports WHERE schedule_id = $1 AND status = 'pending'",
    )
    .bind(schedule_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(pending_repos, vec![granted_repo]);

    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

/// Regression test for: duplicate `agent_ids` entries used to be compared
/// against the (deduplicated) filtered-targets count, so a request like
/// `{"agent_ids": [a, a]}` for a genuinely valid target `a` was wrongly
/// rejected as containing an id that isn't a target of this schedule.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_run_schedule_now_allows_duplicate_agent_ids() {
    let (pool, mut app, state) = authed_test_app_with_state().await;

    let repo_id = insert_test_repo(&pool, "run-now-dup-repo").await;
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('run-now-dup', 'hash') RETURNING \
         id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "POST",
        &format!("/api/schedules/{schedule_id}/run"),
        Some(json!({ "agent_ids": [agent_id, agent_id] })),
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    // The manual run is dispatched to a tracked background task; wait for it
    // rather than letting the runtime tear down mid-flight. Racing it left
    // this module's coverage differing between runs of identical code.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(30))
        .await;
}

/// Regression test for: `cancel_running_backup`'s offline-agent fallback (the
/// branch that cancels the backup report directly in the DB when
/// `registry.send_to` fails because no agent is connected) had no dedicated
/// test. The test registry is always empty in this suite, so `send_to`
/// deterministically fails for every hostname, which is exactly the
/// condition this branch exists for - asserts the in-progress backup report
/// is marked cancelled rather than merely checking the HTTP status.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_cancel_running_backup_marks_report_cancelled_when_agent_offline() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "cancel-offline-repo").await;
    let agent_id = insert_test_agent(&pool, "cancel-offline-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let backup_report_id = insert_started_report(&pool, agent_id, repo_id).await;

    let req = json_request(
        "POST",
        &format!("/api/schedules/{schedule_id}/cancel"),
        None,
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let status = backup_report_status(&pool, backup_report_id).await;
    assert_eq!(
        status, "cancelled",
        "offline-agent fallback must cancel the in-progress backup report"
    );
}

/// Regression test for: the agent-overview "cancel backup in progress" button
/// has no schedule to key off (a manually-triggered run may have
/// `schedule_id = NULL`), so it must be able to cancel by hostname + repo id
/// directly. Mirrors the schedule-scoped offline-agent fallback test above,
/// but through `cancel_agent_backup`.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_cancel_agent_backup_marks_report_cancelled_when_agent_offline() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "cancel-agent-offline-repo").await;
    let agent_id = insert_test_agent(&pool, "cancel-agent-offline-host").await;

    let backup_report_id = insert_started_report(&pool, agent_id, repo_id).await;

    let req = json_request(
        "POST",
        &format!("/api/agents/cancel-agent-offline-host/repos/{repo_id}/cancel-backup"),
        None,
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    let status = backup_report_status(&pool, backup_report_id).await;
    assert_eq!(
        status, "cancelled",
        "offline-agent fallback must cancel the in-progress backup report"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_cancel_agent_backup_unknown_hostname_returns_not_found() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "cancel-agent-404-repo").await;

    let req = json_request(
        "POST",
        &format!("/api/agents/no-such-host/repos/{repo_id}/cancel-backup"),
        None,
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

// -- failed report cleanup --

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_failed_reports_removes_only_failed_agent_reports() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "delete-failed-agent-repo").await;
    let agent_id = insert_test_agent(&pool, "delete-failed-host").await;

    for status in ["failed", "success"] {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             matched) VALUES ($1, $2, NOW(), NOW(), $3, true)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }

    let req = get_request("/api/agents/delete-failed-host/reports/failed/count");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("count").unwrap(), 1);

    let req = delete_request("/api/agents/delete-failed-host/reports/failed");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("deleted").unwrap(), 1);

    let req = get_request("/api/agents/delete-failed-host/reports/failed/count");
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("count").unwrap(), 0);

    let req = get_request("/api/agents/delete-failed-host/reports");
    let resp = oneshot(&mut app, req).await;
    let remaining: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let statuses: Vec<&str> = remaining
        .get("reports")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.get("status").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["success"]);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn delete_failed_reports_forbidden_for_non_admin() {
    let (pool, mut app) = non_admin_test_app().await;

    let repo_id = insert_test_repo(&pool, "delete-failed-agent-forbidden-repo").await;
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES \
         ('delete-failed-agent-forbidden-host', 'hash') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, matched) \
         VALUES ($1, $2, NOW(), NOW(), 'failed', true)",
    )
    .bind(agent_id)
    .bind(repo_id)
    .execute(&pool)
    .await
    .unwrap();

    let req =
        non_admin_delete_request("/api/agents/delete-failed-agent-forbidden-host/reports/failed");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a non-admin user must not be able to delete an agent's failed reports"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_delete_failed_schedule_reports_removes_only_failed_schedule_reports() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "delete-failed-schedule-repo").await;
    let agent_id = insert_test_agent(&pool, "delete-failed-sched-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    for status in ["failed", "success"] {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
             status, matched) VALUES ($1, $2, $3, NOW(), NOW(), $4, true)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(schedule_id)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();
    }

    let req = get_request(&format!(
        "/api/schedules/{schedule_id}/reports/failed/count"
    ));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("count").unwrap(), 1);

    let req = delete_request(&format!("/api/schedules/{schedule_id}/reports/failed"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("deleted").unwrap(), 1);

    let req = get_request(&format!(
        "/api/schedules/{schedule_id}/reports/failed/count"
    ));
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("count").unwrap(), 0);

    let remaining: Vec<(String,)> =
        sqlx::query_as("SELECT status FROM backup_reports WHERE schedule_id = $1")
            .bind(schedule_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, vec![("success".to_string(),)]);
}

/// Regression test for: this endpoint used to gate on global `RequireAdmin`,
/// stricter than every other schedule-mutating endpoint (`delete_schedule`,
/// `update_schedule`, `run_schedule_now`, ...), which use the repo-scoped
/// `can_modify_schedules` permission - a strict superset of global admin. A
/// user with neither must still be refused.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn delete_failed_schedule_reports_forbidden_without_repo_permission() {
    let (pool, mut app) = non_admin_test_app().await;

    let repo_id = insert_test_repo(&pool, "failed-sched-forbidden-repo").await;
    let agent_id = insert_test_agent(&pool, "failed-sched-forbidden-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = non_admin_delete_request(&format!("/api/schedules/{schedule_id}/reports/failed"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a viewer with no repo-scoped can_modify_schedules permission must not be able to delete \
         failed reports"
    );
}

/// Regression test for: the "clean up failed backups" confirmation dialog's
/// count came from `reports.value`, which the report-list endpoint's own
/// `limit` bounds - so it could understate how many records the unbounded
/// delete was actually about to remove. The count endpoint must report the
/// true total regardless of what a small list `limit` returns.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_failed_report_count_is_not_bounded_by_the_report_list_limit() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "count-unbounded-repo").await;
    let agent_id = insert_test_agent(&pool, "count-unbounded-host").await;

    for _ in 0..3 {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             matched) VALUES ($1, $2, NOW(), NOW(), 'failed', true)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    let req = get_request("/api/agents/count-unbounded-host/reports?limit=1");
    let resp = oneshot(&mut app, req).await;
    let list: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(list.get("reports").unwrap().as_array().unwrap().len(), 1);

    let req = get_request("/api/agents/count-unbounded-host/reports/failed/count");
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body.get("count").unwrap(),
        3,
        "count must not shrink to match the report list's own limit"
    );
}

/// The `offset`/`total` pagination added to `/api/agents/{hostname}/reports`
/// and `/api/schedules/{id}/reports` is covered at the DB-query layer
/// (`db_queries.rs`) and `validate_pagination` is covered as a unit, but
/// nothing exercised the two together through a real HTTP request - so a
/// wiring bug (e.g. `offset` silently dropped between the query-param parse
/// and the DB call) would not have been caught.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_reports_endpoint_honors_offset_and_reports_total() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "reports-offset-repo").await;
    let agent_id = insert_test_agent(&pool, "reports-offset-host").await;

    // Staggered started_at so DESC ordering is deterministic: index 0 is
    // newest (NOW()), index 4 is oldest (NOW() - 4 minutes).
    for minutes_ago in 0..5i64 {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             matched) VALUES ($1, $2, NOW() - ($3 || ' minutes')::interval, NOW(), 'success', \
             true)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(minutes_ago.to_string())
        .execute(&pool)
        .await
        .unwrap();
    }

    let req = get_request("/api/agents/reports-offset-host/reports?limit=5&offset=0");
    let resp = oneshot(&mut app, req).await;
    let full: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let full_ids: Vec<&Value> = full
        .get("reports")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.get("id").unwrap())
        .collect();
    assert_eq!(full_ids.len(), 5);
    assert_eq!(full.get("total").unwrap(), 5);

    let req = get_request("/api/agents/reports-offset-host/reports?limit=2&offset=2");
    let resp = oneshot(&mut app, req).await;
    let paged: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let paged_ids: Vec<&Value> = paged
        .get("reports")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.get("id").unwrap())
        .collect();
    assert_eq!(
        paged_ids,
        vec![*full_ids.get(2).unwrap(), *full_ids.get(3).unwrap()],
        "offset=2, limit=2 must return the third and fourth newest reports"
    );
    assert_eq!(
        paged.get("total").unwrap(),
        5,
        "total must reflect every matching report, not just the page returned"
    );
}

/// `validate_pagination` itself is unit-tested directly, but nothing
/// confirmed a caller actually hitting the route with an out-of-range
/// `limit`/`offset` gets a real `400` back through the full request/response
/// cycle, for either of the two endpoints it guards.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_reports_endpoints_reject_out_of_range_pagination_over_http() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "reports-badrange-repo").await;
    let agent_id = insert_test_agent(&pool, "reports-badrange-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    for (path, query) in [
        ("/api/agents/reports-badrange-host/reports", "limit=-1"),
        ("/api/agents/reports-badrange-host/reports", "limit=1001"),
        ("/api/agents/reports-badrange-host/reports", "offset=-1"),
        ("/api/schedules/{schedule_id}/reports", "limit=-1"),
        ("/api/schedules/{schedule_id}/reports", "limit=1001"),
        ("/api/schedules/{schedule_id}/reports", "offset=-1"),
    ] {
        let path = path.replace("{schedule_id}", &schedule_id.to_string());
        let req = get_request(&format!("{path}?{query}"));
        let resp = oneshot(&mut app, req).await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "{path}?{query} must be rejected with a 400, not reach the database"
        );
    }
}

// -- activity acknowledgement --

/// Acknowledges the activity entry of the backup report `report_id`.
#[cfg(test)]
async fn acknowledge_activity(app: &mut Router, report_id: i64) {
    let req = post_request_without_body(&format!("/api/stats/activity/{report_id}/acknowledge"));
    let resp = oneshot(app, req).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_acknowledge_and_unacknowledge_activity_entry() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "acknowledge-activity-repo").await;
    let agent_id = insert_test_agent(&pool, "acknowledge-activity-host").await;
    let report_id = insert_failed_report(&pool, agent_id, repo_id).await;

    acknowledge_activity(&mut app, report_id).await;

    let rows = get_json(
        &mut app,
        "/api/stats/activity?hostname=acknowledge-activity-host",
    )
    .await;
    assert_eq!(
        rows.as_array()
            .unwrap()
            .first()
            .unwrap()
            .get("acknowledged")
            .unwrap(),
        true
    );

    let req = delete_request(&format!("/api/stats/activity/{report_id}/acknowledge"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    let rows = get_json(
        &mut app,
        "/api/stats/activity?hostname=acknowledge-activity-host",
    )
    .await;
    assert_eq!(
        rows.as_array()
            .unwrap()
            .first()
            .unwrap()
            .get("acknowledged")
            .unwrap(),
        false
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_activity_entry_forbidden_without_repo_permission() {
    let (pool, mut app) = non_admin_test_app().await;

    let repo_id = insert_test_repo(&pool, "acknowledge-activity-forbidden-repo").await;
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES \
         ('acknowledge-activity-forbidden-host', 'hash') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let report_id = insert_failed_report(&pool, agent_id, repo_id).await;

    let req = non_admin_post_request_without_body(&format!(
        "/api/stats/activity/{report_id}/acknowledge"
    ));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a viewer with no repo-scoped can_modify_schedules permission must not be able to \
         acknowledge a run"
    );

    let req = non_admin_delete_request(&format!("/api/stats/activity/{report_id}/acknowledge"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a viewer with no repo-scoped can_modify_schedules permission must not be able to \
         unacknowledge a run"
    );
}

/// Regression test for: the frontend only shows the Acknowledge button for a
/// warning/failed run ("a successful run has nothing to review"), but the
/// server had no equivalent check - any caller with repo permission could
/// acknowledge a successful run directly against the API.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_activity_entry_rejects_a_successful_report() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "acknowledge-success-repo").await;
    let agent_id = insert_test_agent(&pool, "acknowledge-success-host").await;
    let report_id: i64 = sqlx::query_scalar(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, matched) \
         VALUES ($1, $2, NOW(), NOW(), 'success', true) RETURNING id",
    )
    .bind(agent_id)
    .bind(repo_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    let req = post_request_without_body(&format!("/api/stats/activity/{report_id}/acknowledge"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "a successful run has nothing to review and must not be acknowledgeable"
    );

    let acknowledged: bool =
        sqlx::query_scalar("SELECT acknowledged FROM backup_reports WHERE id = $1")
            .bind(report_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !acknowledged,
        "the rejected request must not have flipped the acknowledged flag"
    );
}

/// The whole point of acknowledging: the entry stops showing up in the feed
/// unless the caller explicitly asks for acknowledged ones.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn activity_feed_hides_acknowledged_entries_behind_a_filter() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "ack-filter-repo").await;
    let agent_id = insert_test_agent(&pool, "ack-filter-host").await;
    let report_id = insert_failed_report(&pool, agent_id, repo_id).await;

    acknowledge_activity(&mut app, report_id).await;

    let rows = get_json(&mut app, "/api/stats/activity?acknowledged=unacknowledged").await;
    assert!(
        rows.as_array().unwrap().is_empty(),
        "an acknowledged run must not come back in the default Activity Log feed"
    );

    let rows = get_json(&mut app, "/api/stats/activity?acknowledged=acknowledged").await;
    assert_eq!(rows.as_array().unwrap().len(), 1);

    // No filter at all still means "everything", so the dashboard's own
    // history queries are unaffected.
    let rows = get_json(&mut app, "/api/stats/activity").await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_and_unacknowledge_a_failed_periodic_sync() {
    let (pool, mut app) = authed_test_app().await;

    let event_id: i64 = sqlx::query_scalar(
        "INSERT INTO system_events (event_type, hostname, message) VALUES ('repo_sync_failed', \
         'sync-host', 'Periodic sync failed') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let rows = get_json(&mut app, "/api/stats/system-events").await;
    let event = rows.as_array().unwrap().first().unwrap();
    assert_eq!(event.get("severity").unwrap(), "failed");
    assert_eq!(event.get("acknowledgeable").unwrap(), true);
    assert_eq!(event.get("acknowledged").unwrap(), false);

    let req =
        post_request_without_body(&format!("/api/stats/system-events/{event_id}/acknowledge"));
    assert_eq!(
        oneshot(&mut app, req).await.status(),
        StatusCode::NO_CONTENT
    );

    let rows = get_json(
        &mut app,
        "/api/stats/system-events?acknowledged=unacknowledged",
    )
    .await;
    assert_eq!(rows.as_array().unwrap().len(), 0);

    let req = delete_request(&format!("/api/stats/system-events/{event_id}/acknowledge"));
    assert_eq!(
        oneshot(&mut app, req).await.status(),
        StatusCode::NO_CONTENT
    );

    let rows = get_json(
        &mut app,
        "/api/stats/system-events?acknowledged=unacknowledged",
    )
    .await;
    assert_eq!(rows.as_array().unwrap().len(), 1);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_system_event_rejects_an_informational_event_and_a_non_admin() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    let ok_id: i64 = sqlx::query_scalar(
        "INSERT INTO system_events (event_type, message) VALUES ('repo_sync', 'Synced') RETURNING \
         id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let failed_id: i64 = sqlx::query_scalar(
        "INSERT INTO system_events (event_type, message) VALUES ('repo_sync_failed', 'Sync \
         failed') RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let req = post_request_without_body(&format!("/api/stats/system-events/{ok_id}/acknowledge"));
    assert_eq!(
        oneshot(&mut app, req).await.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "a successful sync has nothing to review"
    );

    let req = non_admin_post_request_without_body(&format!(
        "/api/stats/system-events/{failed_id}/acknowledge"
    ));
    assert_eq!(
        oneshot(&mut app, req).await.status(),
        StatusCode::FORBIDDEN,
        "system events are global, so only an admin acknowledges one"
    );
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_all_clears_every_outstanding_warning_and_failure() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "ack-all-repo").await;
    let agent_id = insert_test_agent(&pool, "ack-all-host").await;
    for status in ["failed", "warning", "success"] {
        insert_finished_report(&pool, agent_id, repo_id, status).await;
    }
    sqlx::query(
        "INSERT INTO system_events (event_type, message) VALUES ('repo_sync_failed', 'Periodic \
         sync failed'), ('repo_sync', 'Synced')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let req = post_request_without_body("/api/stats/activity/acknowledge-all");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("backup_reports").unwrap(), 2);
    assert_eq!(body.get("system_events").unwrap(), 1);

    let unacknowledged: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE acknowledged = false AND status IN ('failed', \
         'warning')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(unacknowledged, 0);

    let success_untouched: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE acknowledged = true AND status = 'success'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(success_untouched, 0);
}

/// The dashboard's Backup stats panel clears the failures it is showing, so a
/// bulk acknowledge narrowed to one repository and window must leave every
/// other repository, every older run, and the system events untouched - and
/// the count that gates its button must agree with what the write did.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_all_scoped_to_a_repo_and_window_leaves_the_rest_outstanding() {
    let (pool, mut app) = authed_test_app().await;

    let scoped_repo_id = insert_test_repo(&pool, "ack-scope-repo").await;
    let other_repo_id = insert_test_repo(&pool, "ack-scope-other-repo").await;
    let agent_id = insert_test_agent(&pool, "ack-scope-host").await;
    // In the window and in scope; in scope but older than the window; in the
    // window but in another repository.
    for (repo_id, age_days) in [
        (scoped_repo_id, 1),
        (scoped_repo_id, 20),
        (other_repo_id, 1),
    ] {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             matched) VALUES ($1, $2, NOW() - make_interval(days => $3), NOW() - \
             make_interval(days => $3), 'failed', true)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(age_days)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO system_events (event_type, message) VALUES ('repo_sync_failed', 'Periodic \
         sync failed')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let scope = format!("repo_id={scoped_repo_id}&days=7");
    let req = get_request(&format!("/api/stats/activity/outstanding?{scope}"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body.get("backup_reports").unwrap(),
        1,
        "only the run inside the scoped repo and window is counted"
    );
    assert_eq!(
        body.get("system_events").unwrap(),
        0,
        "a scoped request is about backup runs, so it must not offer to clear system events"
    );

    let req = post_request_without_body(&format!("/api/stats/activity/acknowledge-all?{scope}"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("backup_reports").unwrap(), 1);
    assert_eq!(body.get("system_events").unwrap(), 0);

    let still_outstanding: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM backup_reports WHERE acknowledged = false")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        still_outstanding, 2,
        "the older run and the other repository's run must still await review"
    );

    let events_outstanding: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM system_events WHERE acknowledged = false")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(events_outstanding, 1);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_all_leaves_repos_the_caller_may_not_touch_alone() {
    let (pool, mut app) = non_admin_test_app().await;

    let repo_id = insert_test_repo(&pool, "ack-all-forbidden-repo").await;
    let agent_id = insert_test_agent(&pool, "ack-all-forbidden-host").await;
    sqlx::query(
        "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, matched) \
         VALUES ($1, $2, NOW(), NOW(), 'failed', true)",
    )
    .bind(agent_id)
    .bind(repo_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO system_events (event_type, message) VALUES ('repo_sync_failed', 'x')")
        .execute(&pool)
        .await
        .unwrap();

    let req = non_admin_post_request_without_body("/api/stats/activity/acknowledge-all");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body.get("backup_reports").unwrap(),
        0,
        "bulk acknowledge must not reach a repo the caller cannot acknowledge one-by-one"
    );
    assert_eq!(
        body.get("system_events").unwrap(),
        0,
        "system events stay untouched for a non-admin"
    );

    let unacknowledged: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM backup_reports WHERE acknowledged = false")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(unacknowledged, 1);
}

/// `acknowledge_scope` re-derives `check_repo_permission(.., |p|
/// p.can_modify_schedules)`'s rule rather than calling it, so that the bulk
/// endpoints can resolve the whole reach in two queries instead of one per
/// repository. That trade buys speed at the cost of a rule living in two
/// places, so this pins the two against each other on one fixture: for every
/// repository, the bulk endpoint acknowledges it if and only if the per-entry
/// endpoint would have let the same caller acknowledge it alone. A future
/// change to either rule that does not reach the other fails here.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn bulk_and_per_entry_acknowledge_agree_on_who_may_touch_what() {
    let (pool, mut app) = non_admin_test_app().await;

    let granted_repo = insert_test_repo(&pool, "agreement-granted-repo").await;
    let view_only_repo = insert_test_repo(&pool, "agreement-view-only-repo").await;
    let ungranted_repo = insert_test_repo(&pool, "agreement-ungranted-repo").await;
    let agent_id = insert_test_agent(&pool, "agreement-host").await;

    let user_id = viewer_user_id(&pool).await;
    // A grant that carries can_modify_schedules, and one that deliberately
    // does not - the case a `can_view_all_repos`-style view permission
    // produces, which must not widen either path.
    for (repo_id, can_modify) in [(granted_repo, true), (view_only_repo, false)] {
        sqlx::query(
            "INSERT INTO repo_permissions (user_id, repo_id, can_view, can_modify_schedules) \
             VALUES ($1, $2, true, $3)",
        )
        .bind(user_id)
        .bind(repo_id)
        .bind(can_modify)
        .execute(&pool)
        .await
        .unwrap();
    }

    // One failed report per repository, kept so we can ask the per-entry
    // endpoint about each one individually.
    let mut report_ids = Vec::new();
    for repo_id in [granted_repo, view_only_repo, ungranted_repo] {
        let report_id: i64 = sqlx::query_scalar(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             matched) VALUES ($1, $2, NOW(), NOW(), 'failed', true) RETURNING id",
        )
        .bind(agent_id)
        .bind(repo_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        report_ids.push((repo_id, report_id));
    }

    // What the per-entry endpoint (check_repo_permission) allows, one at a time.
    let mut per_entry_allows = Vec::new();
    for (repo_id, report_id) in &report_ids {
        let req = non_admin_post_request_without_body(&format!(
            "/api/stats/activity/{report_id}/acknowledge"
        ));
        let status = oneshot(&mut app, req).await.status();
        assert!(
            status == StatusCode::NO_CONTENT || status == StatusCode::FORBIDDEN,
            "unexpected per-entry status {status} for repo {repo_id}"
        );
        per_entry_allows.push((*repo_id, status == StatusCode::NO_CONTENT));
    }
    assert_eq!(
        per_entry_allows,
        vec![
            (granted_repo, true),
            (view_only_repo, false),
            (ungranted_repo, false)
        ],
        "per-entry acknowledge must follow the can_modify_schedules grant"
    );

    // Reset, then let the bulk endpoint decide the same question in one go.
    sqlx::query("UPDATE backup_reports SET acknowledged = false")
        .execute(&pool)
        .await
        .unwrap();
    let req = non_admin_post_request_without_body("/api/stats/activity/acknowledge-all");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);

    let mut bulk_allows: Vec<(i64, bool)> =
        sqlx::query_as("SELECT repo_id, acknowledged FROM backup_reports ORDER BY repo_id")
            .fetch_all(&pool)
            .await
            .unwrap();
    bulk_allows.sort_by_key(|(repo_id, _)| *repo_id);
    let mut expected = per_entry_allows.clone();
    expected.sort_by_key(|(repo_id, _)| *repo_id);
    assert_eq!(
        bulk_allows, expected,
        "acknowledge_scope and check_repo_permission must agree on every repository"
    );
}

/// A multi-target schedule is editable by whoever runs it, not only by
/// whoever can reach every repository it writes to.
///
/// `ScheduleDetailView` sends the whole target list on every save, so
/// permission for "new" targets was originally measured against the schedule's
/// denormalised primary alone - which made every *secondary* target look new
/// on every edit. An operator granted `can_modify_schedules` on the local
/// repository but not on the offsite copy could then never rename, pause or
/// re-time that schedule again.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn a_secondary_target_the_caller_cannot_reach_does_not_block_editing_a_schedule() {
    let (pool, mut app) = non_admin_test_app().await;

    let granted_repo = insert_test_repo(&pool, "targets-granted-repo").await;
    let ungranted_repo = insert_test_repo(&pool, "targets-ungranted-repo").await;
    let agent_id = insert_test_agent(&pool, "targets-perm-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, granted_repo).await;
    add_optional_schedule_copy(&pool, schedule_id, ungranted_repo).await;

    let_viewer_modify_schedules_on(&pool, granted_repo).await;

    // Renaming it, resending the target list exactly as it already is.
    // Left disabled so the save stops at the permission check rather than the
    // SSH reachability probe an enabled schedule also runs.
    let body = serde_json::json!({
        "name": "renamed by the operator",
        "cron_expression": "0 3 * * *",
        "enabled": false,
        "repo_targets": [
            { "repo_id": granted_repo, "required": true },
            { "repo_id": ungranted_repo, "required": false },
        ],
    });
    let req = non_admin_put_request(&format!("/api/schedules/{schedule_id}"), &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "re-sending a schedule's existing targets must not need permission on each of them"
    );

    // Adding a repository the caller cannot reach is still refused.
    let third_repo = insert_test_repo(&pool, "targets-third-repo").await;
    let body = serde_json::json!({
        "cron_expression": "0 3 * * *",
        "enabled": false,
        "repo_targets": [
            { "repo_id": granted_repo, "required": true },
            { "repo_id": third_repo, "required": false },
        ],
    });
    let req = non_admin_put_request(&format!("/api/schedules/{schedule_id}"), &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "pointing a schedule at a repository the caller cannot modify must still be refused"
    );
}

/// The bug this guards: only the targets an update *added* were permission
/// checked, so an operator holding nothing on the offsite copy could drop it
/// off a shared schedule - permanently stopping backups to a repository they
/// have no rights over - and get a 200 with no check ever touching it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn dropping_a_target_the_caller_has_no_permission_on_is_refused() {
    let (pool, mut app) = non_admin_test_app().await;

    let granted_repo = insert_test_repo(&pool, "drop-granted-repo").await;
    let ungranted_repo = insert_test_repo(&pool, "drop-ungranted-repo").await;
    let agent_id = insert_test_agent(&pool, "drop-target-host").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, granted_repo).await;
    add_optional_schedule_copy(&pool, schedule_id, ungranted_repo).await;

    let_viewer_modify_schedules_on(&pool, granted_repo).await;

    let body = serde_json::json!({
        "cron_expression": "0 3 * * *",
        "enabled": false,
        "repo_targets": [{ "repo_id": granted_repo, "required": true }],
    });
    let req = non_admin_put_request(&format!("/api/schedules/{schedule_id}"), &body);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "dropping a target the caller cannot modify must be refused"
    );

    let remaining: Vec<i64> =
        sqlx::query_scalar("SELECT repo_id FROM schedule_repos WHERE schedule_id = $1 ORDER BY id")
            .bind(schedule_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert!(
        remaining.contains(&ungranted_repo),
        "the refused update must leave the target it tried to drop in place"
    );
}

/// Inserts an agent owned by a fresh user who shares no group with the
/// non-admin test user, so that user cannot see it in the agent list.
#[cfg(test)]
async fn insert_foreign_private_agent(pool: &PgPool, hostname: &str) -> i64 {
    let owner_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash) VALUES ($1, 'hash') RETURNING id",
    )
    .bind(format!("{hostname}-owner"))
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash, owner_id, visibility) VALUES ($1, \
         'hash', $2, 'private') RETURNING id",
    )
    .bind(hostname)
    .bind(owner_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Gives the non-admin test user a role with the **Create Schedule**
/// capability, on top of its viewer role.
#[cfg(test)]
async fn grant_non_admin_create_schedule(pool: &PgPool) {
    sqlx::query(
        "INSERT INTO roles (name, can_create_schedule) VALUES ('schedule-creator', true) ON \
         CONFLICT (name) DO UPDATE SET can_create_schedule = true",
    )
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO user_roles (user_id, role_id) SELECT u.id, r.id FROM users u, roles r WHERE \
         u.username = 'integration-viewer' AND r.name = 'schedule-creator' ON CONFLICT DO NOTHING",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Grants the non-admin test user `can_modify_schedules` on `repo_id`.
#[cfg(test)]
async fn grant_non_admin_schedule_permission(pool: &PgPool, repo_id: i64) {
    sqlx::query(
        "INSERT INTO repo_permissions (user_id, repo_id, can_view, can_modify_schedules) SELECT \
         id, $1, true, true FROM users WHERE username = 'integration-viewer'",
    )
    .bind(repo_id)
    .execute(pool)
    .await
    .unwrap();
}

/// The bug this guards: `create_schedule` checked the repositories but never
/// the agents, so anyone holding `can_modify_schedules` on one repository
/// could point a schedule with their own hook commands at another user's
/// private agent and run them there as the agent's user.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn creating_a_schedule_on_an_agent_the_caller_cannot_see_is_refused() {
    let (pool, mut app) = non_admin_test_app().await;

    let repo_id = insert_test_repo(&pool, "hidden-agent-create-repo").await;
    grant_non_admin_schedule_permission(&pool, repo_id).await;
    grant_non_admin_create_schedule(&pool).await;
    let foreign_agent = insert_foreign_private_agent(&pool, "hidden-agent-create-host").await;
    let visible_agent = insert_test_agent(&pool, "shared-agent-create-host").await;
    // A schedule on a repository the caller may read already backs it up,
    // which is what makes it visible to them.
    let_user_see_agent(&pool, "integration-viewer", visible_agent).await;
    let schedules_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schedules")
        .fetch_one(&pool)
        .await
        .unwrap();

    let create = |agent_ids: Vec<i64>| {
        non_admin_json_request(
            "POST",
            "/api/schedules",
            &json!({
                "agent_ids": agent_ids,
                "repo_id": repo_id,
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "backup_sources": ["/"],
                "pre_backup_commands": [{ "command": "id" }],
            }),
        )
    };

    let resp = oneshot(&mut app, create(vec![visible_agent, foreign_agent])).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "an agent the caller cannot see must be refused exactly like one that does not exist"
    );
    let targeting: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM schedule_targets WHERE agent_id = $1")
            .bind(foreign_agent)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        targeting, 0,
        "the refused request must not target the agent"
    );
    let schedules: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schedules")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        schedules, schedules_before,
        "the refused request must not create a schedule"
    );

    let resp = oneshot(&mut app, create(vec![visible_agent])).await;
    assert_eq!(
        resp.status(),
        StatusCode::CREATED,
        "an agent the caller can see can still be targeted"
    );
}

/// Same hole through `update_schedule`: its agent list was replaced without
/// any check. Agents the schedule already runs on are not re-checked, so an
/// operator can still edit a schedule an admin pointed at a host they cannot
/// see, but they cannot add one.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn adding_an_agent_the_caller_cannot_see_to_a_schedule_is_refused() {
    let (pool, mut app) = non_admin_test_app().await;

    let repo_id = insert_test_repo(&pool, "hidden-agent-update-repo").await;
    grant_non_admin_schedule_permission(&pool, repo_id).await;
    let existing_hidden = insert_foreign_private_agent(&pool, "hidden-agent-existing-host").await;
    let added_hidden = insert_foreign_private_agent(&pool, "hidden-agent-added-host").await;
    let schedule_id = insert_test_schedule(&pool, existing_hidden, repo_id).await;

    let update = |agent_ids: Vec<i64>| {
        non_admin_json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}"),
            &json!({
                "name": "edited by the operator",
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "agent_ids": agent_ids,
            }),
        )
    };

    let resp = oneshot(&mut app, update(vec![existing_hidden])).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "re-sending the agents a schedule already has must not need visibility of each"
    );

    let resp = oneshot(&mut app, update(vec![existing_hidden, added_hidden])).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "adding an agent the caller cannot see must be refused"
    );
    let targets: Vec<i64> =
        sqlx::query_scalar("SELECT agent_id FROM schedule_targets WHERE schedule_id = $1")
            .bind(schedule_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        targets,
        vec![existing_hidden],
        "the refused update must leave the agent list unchanged"
    );
}

/// Every read of a single schedule returned it to any signed-in user, while
/// `GET /api/schedules` already hid schedules the user cannot see. The
/// schedule and its per-host sources carry hook commands, which often hold
/// credentials, so each of these reads must hide it the same way.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn reading_a_schedule_the_caller_cannot_see_is_refused() {
    let (pool, mut app) = non_admin_test_app().await;

    let repo_id = insert_test_repo(&pool, "hidden-schedule-repo").await;
    let agent_id = insert_foreign_private_agent(&pool, "hidden-schedule-host").await;
    let hidden = insert_test_schedule(&pool, agent_id, repo_id).await;
    let owner_id: i64 = sqlx::query_scalar("SELECT owner_id FROM agents WHERE id = $1")
        .bind(agent_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE schedules SET owner_id = $2, visibility = 'private' WHERE id = $1")
        .bind(hidden)
        .bind(owner_id)
        .execute(&pool)
        .await
        .unwrap();
    let shared_agent = insert_test_agent(&pool, "shared-schedule-host").await;
    // Visibility follows the repository grant: the hidden schedule's
    // repository is not granted, this one's is.
    let visible_repo = insert_test_repo(&pool, "visible-schedule-repo").await;
    grant_repo_view(&pool, "integration-viewer", visible_repo).await;
    let shared = insert_test_schedule(&pool, shared_agent, visible_repo).await;

    let reads = [
        "",
        "/reports",
        "/reports/failed/count",
        "/targets",
        "/repos",
        "/sources",
        "/catch-up",
        "/machines",
        "/dependencies",
    ];
    for suffix in reads {
        let get = |id: i64| {
            Request::builder()
                .uri(format!("/api/schedules/{id}{suffix}"))
                .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
                .body(Body::empty())
                .unwrap()
        };
        let resp = oneshot(&mut app, get(hidden)).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "GET /api/schedules/{{id}}{suffix} must hide a schedule the caller cannot see"
        );
        let resp = oneshot(&mut app, get(shared)).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "GET /api/schedules/{{id}}{suffix} must still return a shared schedule"
        );
    }
}

/// A user with a real password and two signed-in sessions, the way the
/// password-change tests need one.
#[cfg(test)]
struct PasswordTestUser {
    id: i64,
    /// The session making the change.
    own_session: &'static str,
    /// Another session of the same user, as a thief's would be.
    other_session: &'static str,
}

#[cfg(test)]
async fn insert_password_test_user(
    pool: &PgPool,
    username: &str,
    password: &'static str,
    must_change_password: bool,
) -> PasswordTestUser {
    let hash = tokio::task::spawn_blocking(move || bcrypt::hash(password, 4))
        .await
        .unwrap()
        .unwrap();
    let id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, must_change_password) VALUES ($1, $2, $3) \
         RETURNING id",
    )
    .bind(username)
    .bind(hash)
    .bind(must_change_password)
    .fetch_one(pool)
    .await
    .unwrap();
    let user = PasswordTestUser {
        id,
        own_session: "password-change-own-session-0000000",
        other_session: "password-change-other-session-00000",
    };
    let expires = Timestamp::now()
        .checked_add(shared::time::hours(24))
        .unwrap();
    for session in [user.own_session, user.other_session] {
        server::db::insert_session(pool, &hash_token(session), id, expires, false, false)
            .await
            .unwrap();
    }
    user
}

#[cfg(test)]
async fn session_exists(pool: &PgPool, session: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sessions WHERE id = $1)")
        .bind(hash_token(session))
        .fetch_one(pool)
        .await
        .unwrap()
}

#[cfg(test)]
async fn api_token_count(pool: &PgPool, user_id: i64) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens WHERE user_id = $1")
        .bind(user_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[cfg(test)]
fn change_password_request(session: &str, body: &Value) -> Request<Body> {
    let mut req = Request::builder()
        .uri("/api/auth/change-password")
        .method("POST")
        .header("content-type", "application/json")
        .header("cookie", format!("session={session}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            "127.0.0.1:54321".parse().unwrap(),
        ));
    req
}

/// The bug this guards: the endpoint took only the new password, so a stolen
/// session cookie alone was enough to take the account over, and the change
/// left every other session - the thief's included - signed in.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn changing_your_password_needs_the_current_one_and_signs_out_other_sessions() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    let mut app = build_test_app(pool.clone());
    let user = insert_password_test_user(&pool, "pw-change-user", "old-passw0rd", false).await;
    server::db::insert_api_token(&pool, user.id, "pw-change-token", &hash_token("tok-1"))
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        change_password_request(user.own_session, &json!({ "new_password": "n3w-passw0rd" })),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "a change without the current password must be refused"
    );

    let resp = oneshot(
        &mut app,
        change_password_request(
            user.own_session,
            &json!({ "current_password": "not-it-at-all", "new_password": "n3w-passw0rd" }),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "a wrong current password must be refused"
    );
    assert!(
        session_exists(&pool, user.other_session).await,
        "a refused change must sign nothing out"
    );

    let resp = oneshot(
        &mut app,
        change_password_request(
            user.own_session,
            &json!({ "current_password": "old-passw0rd", "new_password": "n3w-passw0rd" }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(
        session_exists(&pool, user.own_session).await,
        "the session making the change stays signed in"
    );
    assert!(
        !session_exists(&pool, user.other_session).await,
        "every other session of the account must be signed out"
    );
    assert_eq!(
        api_token_count(&pool, user.id).await,
        1,
        "API tokens stay unless their deletion is asked for"
    );

    let resp = oneshot(
        &mut app,
        change_password_request(
            user.own_session,
            &json!({
                "current_password": "n3w-passw0rd",
                "new_password": "an0ther-passw0rd",
                "revoke_api_tokens": true,
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        api_token_count(&pool, user.id).await,
        0,
        "asked to, the change deletes the account's API tokens"
    );
}

/// An API token must not be able to change the password at all: it would
/// turn a leaked token into the account.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn an_api_token_cannot_change_the_password() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    let mut app = build_test_app(pool.clone());
    let user = insert_password_test_user(&pool, "pw-token-user", "old-passw0rd", false).await;
    server::db::insert_api_token(&pool, user.id, "pw-token", &hash_token("plain-token"))
        .await
        .unwrap();

    let mut req = Request::builder()
        .uri("/api/auth/change-password")
        .method("POST")
        .header("content-type", "application/json")
        .header("authorization", "Bearer plain-token")
        .body(Body::from(
            json!({ "current_password": "old-passw0rd", "new_password": "n3w-passw0rd" })
                .to_string(),
        ))
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            "127.0.0.1:54321".parse().unwrap(),
        ));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// A forced change has no current password to ask for: the user signed in
/// with the one an admin set and is being made to replace it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn a_forced_password_change_does_not_ask_for_the_current_password() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    let mut app = build_test_app(pool.clone());
    let user = insert_password_test_user(&pool, "pw-forced-user", "temp-passw0rd", true).await;

    let resp = oneshot(
        &mut app,
        change_password_request(user.own_session, &json!({ "new_password": "n3w-passw0rd" })),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!session_exists(&pool, user.other_session).await);
}

/// An admin resetting a compromised account's password must evict whoever
/// holds it: every session ends, and the API tokens go too when asked.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn an_admin_password_reset_signs_the_user_out_everywhere() {
    let (pool, mut app) = authed_test_app().await;
    let user = insert_password_test_user(&pool, "pw-reset-user", "old-passw0rd", false).await;
    server::db::insert_api_token(&pool, user.id, "pw-reset-token", &hash_token("tok-2"))
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/users/{}/password", user.id),
            Some(json!({ "password": "res3t-passw0rd", "revoke_api_tokens": true })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert!(!session_exists(&pool, user.own_session).await);
    assert!(!session_exists(&pool, user.other_session).await);
    assert_eq!(api_token_count(&pool, user.id).await, 0);
}

/// A group's repository grant reaches every member: they see the repository
/// as if it were granted to them, a user outside the group still does not,
/// and revoking the grant takes it away again.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn a_group_grant_lets_its_members_read_a_repository() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    let repo_id = insert_test_repo(&pool, "group-granted-repo").await;
    let member_id = viewer_user_id(&pool).await;
    let group = server::db::insert_group(&pool, "granted-team", None)
        .await
        .unwrap();
    server::db::set_group_members(&pool, group.id, &[member_id])
        .await
        .unwrap();
    let outsider = insert_viewer_only_session(&pool, "group-outsider").await;
    let repo_uri = format!("/api/repos/{repo_id}");

    let resp = oneshot(&mut app, non_admin_get_request(&repo_uri)).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "without any grant the repository stays hidden"
    );

    let grant_uri = format!("/api/groups/{}/permissions/{repo_id}", group.id);
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &grant_uri,
            Some(json!({ "permissions": ["view", "backup"] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await.get("permissions").unwrap(),
        &json!(["view", "backup"])
    );

    let resp = oneshot(&mut app, non_admin_get_request(&repo_uri)).await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "a member holds what their group was granted"
    );
    let resp = oneshot(&mut app, get_request_as(&repo_uri, &outsider)).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "a user outside the group gains nothing from its grant"
    );

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/groups/{}/permissions", group.id)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await,
        json!([{ "group_id": group.id, "repo_id": repo_id, "permissions": ["view", "backup"] }])
    );

    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_log WHERE action = 'set_group_repo_permission'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(actions.len(), 1, "setting a group grant is audited");

    let resp = oneshot(
        &mut app,
        json_request("PUT", &grant_uri, Some(json!({ "permissions": [] }))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(&mut app, non_admin_get_request(&repo_uri)).await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "revoking the group grant takes the repository away again"
    );
}

/// Group grants are admin-only to change.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn setting_a_group_grant_needs_an_admin() {
    let (pool, mut app) = non_admin_test_app().await;
    let repo_id = insert_test_repo(&pool, "group-grant-admin-repo").await;
    let group = server::db::insert_group(&pool, "self-granted-team", None)
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        non_admin_json_request(
            "PUT",
            &format!("/api/groups/{}/permissions/{repo_id}", group.id),
            &json!({ "permissions": ["view"] }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// A new agent has no schedule yet, so only a role that sees every agent
/// shows it to a user who is not an admin: that is how whoever sets up new
/// agents gets to them.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn view_all_agents_shows_an_agent_no_schedule_backs_up_yet() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    let mut app = build_test_app(pool.clone());
    server::db::insert_agent(&pool, "brand-new-host", None, "hash", None, None)
        .await
        .unwrap();

    let plain = insert_viewer_only_session(&pool, "no-agent-view").await;
    let resp = oneshot(
        &mut app,
        get_request_as("/api/agents/brand-new-host", &plain),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "a plain viewer does not see an agent nothing backs up"
    );

    let setup_user = insert_viewer_only_session(&pool, "agent-setup").await;
    sqlx::query("UPDATE roles SET can_view_all_agents = true WHERE name = 'agent-setup-role'")
        .execute(&pool)
        .await
        .unwrap();
    let resp = oneshot(
        &mut app,
        get_request_as("/api/agents/brand-new-host", &setup_user),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(&mut app, get_request_as("/api/agents", &setup_user)).await;
    let agents = body_json(resp).await;
    assert!(
        agents
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent.get("hostname").unwrap() == "brand-new-host"),
        "View All Agents lists the new agent too"
    );
}

/// The dashboard figures count only what the caller may read: a viewer
/// granted one repository is told about one repository, not the whole
/// installation.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn dashboard_statistics_cover_only_readable_repositories() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let readable = insert_test_repo(&pool, "stats-readable-repo").await;
    insert_test_repo(&pool, "stats-hidden-repo").await;
    grant_repo_view(&pool, "integration-viewer", readable).await;

    let resp = oneshot(&mut app, non_admin_get_request("/api/stats/summary")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.get("total_repos").unwrap(), 1);
    let resp = oneshot(&mut app, get_request("/api/stats/summary")).await;
    assert_eq!(body_json(resp).await.get("total_repos").unwrap(), 2);

    let resp = oneshot(
        &mut app,
        non_admin_get_request("/api/stats/storage-breakdown"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let names: Vec<Value> = body_json(resp)
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry.get("name").unwrap().clone())
        .collect();
    assert_eq!(names, vec![json!("stats-readable-repo")]);
}

/// Storage, health and trend figures cover only what the caller may read,
/// and a trend for a repository they may not read is reported missing.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn storage_health_and_trend_statistics_cover_only_readable_repositories() {
    let (pool, mut app) = non_admin_test_app().await;
    let agent_id = insert_test_agent(&pool, "stats-scope-host").await;
    let readable = insert_test_repo(&pool, "stats-scope-readable").await;
    let hidden = insert_test_repo(&pool, "stats-scope-hidden").await;
    grant_repo_view(&pool, "integration-viewer", readable).await;
    let readable_schedule = insert_test_schedule(&pool, agent_id, readable).await;
    insert_test_schedule(&pool, agent_id, hidden).await;
    for (repo_id, archive) in [(readable, "readable-archive"), (hidden, "hidden-archive")] {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             original_size, compressed_size, deduplicated_size, matched, archive_name) VALUES \
             ($1, $2, NOW(), NOW(), 'success', 100, 80, 60, true, $3)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .bind(archive)
        .execute(&pool)
        .await
        .unwrap();
    }

    let resp = oneshot(&mut app, non_admin_get_request("/api/stats/storage")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let storage = body_json(resp).await;
    let targets: Vec<&Value> = storage
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.get("target_name").unwrap())
        .collect();
    assert_eq!(targets, vec![&json!("stats-scope-readable")]);

    let resp = oneshot(&mut app, non_admin_get_request("/api/stats/health")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let schedules: Vec<Value> = body_json(resp)
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row.get("schedule_id").unwrap().clone())
        .collect();
    assert_eq!(schedules, vec![json!(readable_schedule)]);

    let resp = oneshot(
        &mut app,
        non_admin_get_request("/api/stats/storage-trends/by-repo?days=7"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let trend = body_json(resp).await;
    let trend = trend.as_array().unwrap();
    assert!(!trend.is_empty(), "the readable repository has a trend");
    assert!(
        trend
            .iter()
            .all(|entry| entry.get("repo_id").unwrap() == readable),
        "no trend entry for a repository the viewer may not read: {trend:?}"
    );

    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/stats/trends?repo_id={readable}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/stats/trends?repo_id={hidden}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// The size trend gives each day's share of new data, and 0 for a day whose
/// backups reported no sizes.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn the_trend_of_a_day_without_sizes_has_no_share_of_new_data() {
    let (pool, mut app) = authed_test_app().await;
    let agent_id = insert_test_agent(&pool, "trend-host").await;
    let measured = insert_test_repo(&pool, "trend-measured").await;
    let unmeasured = insert_test_repo(&pool, "trend-unmeasured").await;
    for repo_id in [measured, unmeasured] {
        insert_finished_report(&pool, agent_id, repo_id, "success").await;
    }
    sqlx::query(
        "UPDATE backup_reports SET original_size = 1000, deduplicated_size = 250 WHERE repo_id = \
         $1",
    )
    .bind(measured)
    .execute(&pool)
    .await
    .unwrap();

    for (repo_id, original_size, dedup_ratio) in [(measured, 1000, 25.0), (unmeasured, 0, 0.0)] {
        let days = get_json(&mut app, &format!("/api/stats/trends?repo_id={repo_id}")).await;
        assert_eq!(days.as_array().map(Vec::len), Some(1), "{days}");
        assert_eq!(
            days.pointer("/0/original_size"),
            Some(&json!(original_size))
        );
        assert_eq!(days.pointer("/0/dedup_ratio"), Some(&json!(dedup_ratio)));
    }
}

/// Every `days` window and `limit` on the stats and delivery endpoints is
/// bounded: an oversized, zero or negative value is a 400 that names the
/// range, before it can reach `generate_series`/`LIMIT` as a huge query or a
/// database error, while the values the UI sends keep working.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn out_of_range_days_and_limits_are_rejected() {
    let (_pool, mut app) = authed_test_app().await;
    let rejected = [
        "/api/stats/storage-trends/by-repo?days=2000000",
        "/api/stats/storage-trends/by-repo?days=2147483647",
        "/api/stats/storage-trends?days=3651",
        "/api/stats/trends?days=-1",
        "/api/stats/trends?days=0",
        "/api/stats/activity?days=-7",
        "/api/stats/activity?days=7&limit_per_schedule=-1",
        "/api/stats/activity?limit=-1",
        "/api/stats/activity?limit=1001",
        "/api/stats/system-events?limit=-1",
        "/api/stats/system-events?limit=9223372036854775807",
        "/api/notifications/deliveries?limit=-1",
        "/api/notifications/deliveries?limit=100000",
    ];
    for uri in rejected {
        let resp = oneshot(&mut app, get_request(uri)).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{uri}");
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(body.contains("must be between 1 and"), "{uri}: {body}");
    }

    let accepted = [
        "/api/stats/storage-trends/by-repo?days=365",
        "/api/stats/storage-trends/by-repo?days=3650",
        "/api/stats/storage-trends?days=14",
        "/api/stats/trends?days=90",
        "/api/stats/trends",
        "/api/stats/activity?days=7&limit_per_schedule=1",
        "/api/stats/activity?days=30&limit_per_schedule=10",
        "/api/stats/activity?limit=1000",
        "/api/stats/activity",
        "/api/stats/system-events?limit=50",
        "/api/stats/system-events",
        "/api/notifications/deliveries?limit=200",
        "/api/notifications/deliveries",
    ];
    for uri in accepted {
        let resp = oneshot(&mut app, get_request(uri)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{uri}");
    }
}

/// A schedule that writes a further copy into a repository the viewer may
/// read is visible to them, together with the agent it runs on, even when its
/// primary repository is one they may not read.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn a_schedule_copying_into_a_readable_repository_is_visible() {
    let (pool, mut app) = non_admin_test_app().await;
    let agent_id = insert_test_agent(&pool, "copy-target-host").await;
    let primary = insert_test_repo(&pool, "copy-primary-hidden").await;
    let copy = insert_test_repo(&pool, "copy-secondary-readable").await;
    grant_repo_view(&pool, "integration-viewer", copy).await;
    let schedule_id = insert_test_schedule(&pool, agent_id, primary).await;
    add_optional_schedule_copy(&pool, schedule_id, copy).await;

    let resp = oneshot(&mut app, non_admin_get_request("/api/schedules")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let ids: Vec<Value> = body_json(resp)
        .await
        .as_array()
        .unwrap()
        .iter()
        .map(|schedule| schedule.get("id").unwrap().clone())
        .collect();
    assert_eq!(ids, vec![json!(schedule_id)]);

    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/repos/{copy}/schedules")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.as_array().unwrap().len(), 1);

    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/schedules/{schedule_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(&mut app, non_admin_get_request("/api/agents")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let agents = body_json(resp).await;
    assert!(
        agents
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent.get("hostname").unwrap() == "copy-target-host"),
        "the schedule's agent is visible too: {agents}"
    );
}

/// A system event about a repository reaches only those who may read that
/// repository; one about neither an agent nor a repository reaches everyone.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn repository_system_events_reach_only_readers_of_the_repository() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let readable = insert_test_repo(&pool, "events-readable-repo").await;
    let hidden = insert_test_repo(&pool, "events-hidden-repo").await;
    grant_repo_view(&pool, "integration-viewer", readable).await;
    for (repo_id, message) in [
        (readable, "readable repo synced"),
        (hidden, "hidden repo synced"),
    ] {
        server::db::insert_repo_system_event(
            &pool,
            shared::types::SystemEventType::RepoSync,
            repo_id,
            message,
        )
        .await
        .unwrap();
    }
    server::db::insert_system_event(
        &pool,
        shared::types::SystemEventType::RepoSync,
        None,
        "an event about nothing in particular",
    )
    .await
    .unwrap();

    let messages = |events: Value| -> Vec<Value> {
        let mut messages: Vec<Value> = events
            .as_array()
            .unwrap()
            .iter()
            .map(|event| event.get("message").unwrap().clone())
            .collect();
        messages.sort_by_key(ToString::to_string);
        messages
    };
    let resp = oneshot(&mut app, non_admin_get_request("/api/stats/system-events")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        messages(body_json(resp).await),
        vec![
            json!("an event about nothing in particular"),
            json!("readable repo synced"),
        ]
    );
    let resp = oneshot(&mut app, get_request("/api/stats/system-events")).await;
    assert_eq!(
        messages(body_json(resp).await).len(),
        3,
        "an admin sees all three"
    );
}

/// A hidden agent is hidden from a user who sees every agent but is not an
/// admin, on its own page as much as in the list; an admin still reaches it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn a_hidden_agent_is_hidden_from_every_non_admin_view() {
    let pool = setup_authed_pool().await;
    let session = insert_session_with_role(&pool, "hidden-all-agents", true).await;
    let mut app = build_test_app(pool.clone());
    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash, is_hidden) VALUES ('legacy-nas', 'hash', \
         true)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let resp = oneshot(&mut app, get_request_as("/api/agents/legacy-nas", &session)).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = oneshot(&mut app, get_request_as("/api/agents", &session)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !body_json(resp)
            .await
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent.get("hostname").unwrap() == "legacy-nas")
    );
    let resp = oneshot(&mut app, get_request("/api/agents/legacy-nas")).await;
    assert_eq!(resp.status(), StatusCode::OK);
}

/// View All Repos without View All Agents still shows every agent, as
/// Access Control documents: it reads the whole installation.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn view_all_repos_lists_every_agent() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    let session = insert_session_with_role(&pool, "all-repos-agents", true).await;
    let mut app = build_test_app(pool.clone());
    sqlx::query(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('unscheduled-host', 'hash')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let resp = oneshot(&mut app, get_request_as("/api/agents", &session)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let agents = body_json(resp).await;
    assert!(
        agents
            .as_array()
            .unwrap()
            .iter()
            .any(|agent| agent.get("hostname").unwrap() == "unscheduled-host"),
        "View All Repos lists an agent no schedule backs up: {agents}"
    );
}

/// A user whose roles lack Create Schedule cannot create one, even with
/// `can_modify_schedules` on the repository.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn creating_a_schedule_needs_the_create_schedule_capability() {
    let (pool, mut app) = non_admin_test_app().await;
    let repo_id = insert_test_repo(&pool, "no-create-capability-repo").await;
    grant_non_admin_schedule_permission(&pool, repo_id).await;
    let agent_id = insert_test_agent(&pool, "no-create-host").await;

    let resp = oneshot(
        &mut app,
        non_admin_json_request(
            "POST",
            "/api/schedules",
            &json!({
                "agent_ids": [agent_id],
                "repo_id": repo_id,
                "cron_expression": "0 3 * * *",
                "enabled": false,
                "backup_sources": ["/data"],
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let schedules: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schedules")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(schedules, 0);
}

/// The realistic middle case between the two extremes the other bulk tests
/// cover: a non-admin holding `can_modify_schedules` on one repository but not
/// on another that also has outstanding reports. This is the
/// `granted.contains(repo_id)` filter itself - the bulk endpoint must
/// acknowledge exactly the granted repository and leave the other alone, and
/// the outstanding count must agree with what it did.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledge_all_reaches_only_the_repos_the_caller_was_granted() {
    let (pool, mut app) = non_admin_test_app().await;

    let granted_repo = insert_test_repo(&pool, "ack-all-granted-repo").await;
    let ungranted_repo = insert_test_repo(&pool, "ack-all-ungranted-repo").await;
    let agent_id = insert_test_agent(&pool, "ack-all-partial-host").await;
    for repo_id in [granted_repo, ungranted_repo] {
        sqlx::query(
            "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
             matched) VALUES ($1, $2, NOW(), NOW(), 'failed', true)",
        )
        .bind(agent_id)
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    let_viewer_modify_schedules_on(&pool, granted_repo).await;

    let req = non_admin_get_request("/api/stats/activity/outstanding");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(
        body.get("backup_reports").unwrap(),
        1,
        "only the granted repo's report is within the caller's reach"
    );

    let req = non_admin_post_request_without_body("/api/stats/activity/acknowledge-all");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("backup_reports").unwrap(), 1);
    assert_eq!(
        body.get("system_events").unwrap(),
        0,
        "a non-admin never acknowledges global system events"
    );

    let acknowledged_repos: Vec<i64> = sqlx::query_scalar(
        "SELECT repo_id FROM backup_reports WHERE acknowledged = true ORDER BY repo_id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        acknowledged_repos,
        vec![granted_repo],
        "the repo the caller holds no can_modify_schedules grant on must be untouched"
    );
}

/// Both directions of the acknowledgment toggle validate the event type the
/// same way, so an informational event is rejected rather than reported as
/// cleared.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn unacknowledging_an_informational_system_event_is_rejected() {
    let (pool, mut app) = authed_test_app().await;

    let event_id: i64 = sqlx::query_scalar(
        "INSERT INTO system_events (event_type, message) VALUES ('repo_sync', 'nothing wrong') \
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();

    let req = delete_request(&format!("/api/stats/system-events/{event_id}/acknowledge"));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(
        resp.status(),
        StatusCode::UNPROCESSABLE_ENTITY,
        "an event type that reports nothing to review cannot be unacknowledged either"
    );

    let missing = delete_request("/api/stats/system-events/999999/acknowledge");
    let resp = oneshot(&mut app, missing).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// The Acknowledge all button is driven by this endpoint rather than by the
/// rows on screen, so it must report what the bulk endpoint would act on -
/// including for a caller who may not act on anything.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn outstanding_acknowledgements_report_the_callers_own_reach() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    let repo_id = insert_test_repo(&pool, "outstanding-repo").await;
    let agent_id = insert_test_agent(&pool, "outstanding-host").await;
    for status in ["failed", "warning", "success"] {
        insert_finished_report(&pool, agent_id, repo_id, status).await;
    }
    sqlx::query(
        "INSERT INTO system_events (event_type, message) VALUES ('repo_sync_failed', 'boom'), \
         ('repo_sync', 'fine')",
    )
    .execute(&pool)
    .await
    .unwrap();

    let req = get_request("/api/stats/activity/outstanding");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("backup_reports").unwrap(), 2);
    assert_eq!(body.get("system_events").unwrap(), 1);

    // A caller with no repo permission and no admin rights has nothing to
    // clear, so the button must not appear for them.
    let req = non_admin_get_request("/api/stats/activity/outstanding");
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("backup_reports").unwrap(), 0);
    assert_eq!(body.get("system_events").unwrap(), 0);

    // After the bulk acknowledge there is nothing left to report.
    let req = post_request_without_body("/api/stats/activity/acknowledge-all");
    assert_eq!(oneshot(&mut app, req).await.status(), StatusCode::OK);

    let req = get_request("/api/stats/activity/outstanding");
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body.get("backup_reports").unwrap(), 0);
    assert_eq!(body.get("system_events").unwrap(), 0);
}

/// The dashboard's "error count" is the Needs Attention finding list, so an
/// acknowledged failure has to drop out of it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn acknowledging_a_failed_run_drops_its_dashboard_finding() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "ack-finding-repo").await;
    let agent_id = insert_test_agent(&pool, "ack-finding-host").await;
    let schedule_id: i64 = sqlx::query_scalar(
        "INSERT INTO schedules (repo_id, name, cron_expression, enabled) VALUES ($1, \
         'ack-finding-schedule', '0 3 * * *', true) RETURNING id",
    )
    .bind(repo_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO schedule_repos (schedule_id, repo_id, execution_order, required) VALUES ($1, \
         $2, 0, TRUE)",
    )
    .bind(schedule_id)
    .bind(repo_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO schedule_targets (schedule_id, agent_id) VALUES ($1, $2)")
        .bind(schedule_id)
        .bind(agent_id)
        .execute(&pool)
        .await
        .unwrap();
    let report_id: i64 = sqlx::query_scalar(
        "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, started_at, finished_at, \
         status, error_message, matched) VALUES ($1, $2, $3, NOW(), NOW(), 'failed', 'boom', \
         true) RETURNING id",
    )
    .bind(agent_id)
    .bind(repo_id)
    .bind(schedule_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    let req = get_request("/api/stats/dashboard-overview");
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let before = body.get("summary").unwrap().get("needs_attention").unwrap();
    assert!(
        body.get("findings")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f.get("kind").unwrap() == "backup_failed"),
        "expected a backup_failed finding before acknowledging, got {body}"
    );
    let before = before.as_i64().unwrap();

    acknowledge_activity(&mut app, report_id).await;

    let req = get_request("/api/stats/dashboard-overview");
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    let after = body
        .get("summary")
        .unwrap()
        .get("needs_attention")
        .unwrap()
        .as_i64()
        .unwrap();
    assert!(
        after < before,
        "acknowledging must reduce the dashboard error count ({before} -> {after})"
    );
    assert!(
        !body
            .get("findings")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f.get("kind").unwrap() == "backup_failed"),
    );

    // The "Last failure" tile follows the same rule.
    let req = get_request("/api/stats/summary");
    let resp = oneshot(&mut app, req).await;
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(body.get("last_failure_at").unwrap().is_null());
}

// -- archive resync reliability --

/// Regression test for: repos with no backups getting stuck in "Listing archives..." forever.
///
/// `refresh_repo_info_stats` was called after an empty borg-list result without any
/// timeout guard. If `borg info` hung (e.g. due to a stalled SSH connection), the
/// importing flag was never cleared and the repo appeared stuck indefinitely.
///
/// This test installs a fake borg that returns an empty archive list immediately but
/// hangs on `borg info`, sets the per-command timeout to 1 s, and verifies that the
/// sync endpoint returns quickly and always clears the importing flag.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_empty_repo_does_not_hang_when_borg_info_hangs() {
    let _borg_lock = borg_binary_lock().await;

    let (_borg_dir, _borg_guard) = install_borg_empty_list_hanging_info().await;

    let pool = setup_authed_pool().await;
    server::db::set_setting(&pool, "borg_query_timeout_secs", "1")
        .await
        .unwrap();
    let (mut app, state) = build_test_app_with_state(pool.clone());
    let repo_id = insert_test_repo(&pool, "empty-repo-hanging-info").await;

    let started = std::time::Instant::now();
    let req = json_request("POST", &format!("/api/repos/{repo_id}/sync"), None);

    // Without the fix the handler blocks on `borg info` until killed; the outer
    // timeout catches that hang and fails the test.
    let resp = tokio::time::timeout(std::time::Duration::from_secs(15), oneshot(&mut app, req))
        .await
        .expect("sync must complete within 15 s even when borg info hangs");

    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "sync should return quickly once borg info times out, took {elapsed:?}"
    );
    assert_eq!(
        resp.status(),
        StatusCode::ACCEPTED,
        "sync should be accepted immediately, got {}",
        resp.status()
    );

    wait_for_import_completion(&pool, repo_id).await;
    // Same reason as the hanging-borg timeout test above: the wait polls the
    // `importing` DB flag, which the task clears while it still has
    // `finish_server_sync_task` to run, so the tracker is what actually says the
    // task is done.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_mins(1))
        .await;

    let importing: bool =
        sqlx::query_scalar("SELECT importing FROM repo_import_state WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !importing,
        "importing must be cleared even when borg info hangs"
    );
}

/// Seeds a repo with one already-synced archive: an agent, a successful
/// backup report, an `archives` row, and matching `repo_stats` totals.
#[cfg(test)]
async fn seed_synced_archive(pool: &PgPool, repo_id: i64, agent_host: &str, archive_name: &str) {
    let agent_id: i64 = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ($1, 'hash') RETURNING id",
    )
    .bind(agent_host)
    .fetch_one(pool)
    .await
    .unwrap();
    insert_archive_report(pool, agent_id, repo_id, archive_name).await;
    sqlx::query(
        "INSERT INTO archives (repo_id, name) VALUES ($1, $2) ON CONFLICT (repo_id, name) DO \
         UPDATE SET name = EXCLUDED.name",
    )
    .bind(repo_id)
    .bind(archive_name)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO repo_stats (repo_id, archive_count, deduplicated_size) VALUES ($1, 1, \
         247700000000) ON CONFLICT (repo_id) DO UPDATE SET archive_count = \
         EXCLUDED.archive_count, deduplicated_size = EXCLUDED.deduplicated_size",
    )
    .bind(repo_id)
    .execute(pool)
    .await
    .unwrap();
}

/// Regression test for: a full resync that got back an unexpectedly empty
/// `borg list` result (e.g. a transient SSH hiccup or a relocated/misconfigured
/// repo path) used to prune every known archive and backup report for the
/// repo, zeroing "Archives" and "Last Backup" in the UI while the repo's
/// deduplicated size (read separately from `borg info`'s local cache) stayed
/// unchanged. The sync must now refuse to prune when `borg list` reports zero
/// archives but the DB already knows about some, surfacing an import error
/// instead of silently wiping the archive history.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_refuses_to_prune_all_archives_when_borg_list_returns_empty() {
    let _borg_lock = borg_binary_lock().await;

    let empty_list = r#"{"archives": []}"#;
    let info_repo_json = r#"{
  "cache": {
    "stats": {
      "total_size": 100000,
      "total_csize": 50000,
      "unique_csize": 50000,
      "total_chunks": 10,
      "total_unique_chunks": 10
    }
  }
}"#;
    let (_borg_dir, _borg_guard) =
        install_fake_borg(empty_list, info_repo_json, info_repo_json, "", "").await;

    let (pool, mut app, state) = authed_test_app_with_state().await;

    let repo_id = insert_test_repo(&pool, "spurious-empty-list-repo").await;
    seed_synced_archive(&pool, repo_id, "spurious-host", "keep-me").await;

    let req = json_request(
        "POST",
        &format!("/api/repos/{repo_id}/sync?build_index=true"),
        None,
    );
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    wait_for_import_completion(&pool, repo_id).await;

    let import_error: Option<String> =
        sqlx::query_scalar("SELECT error FROM repo_import_state WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        import_error.is_some_and(|e| e.contains("refusing to prune")),
        "sync must surface an import error instead of silently succeeding"
    );

    let archive_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM archives WHERE repo_id = $1")
        .bind(repo_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        archive_count, 1,
        "existing archive record must not be pruned"
    );

    let backup_report_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM backup_reports WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        backup_report_count, 1,
        "existing backup report must not be pruned"
    );

    let stats_archive_count: i32 =
        sqlx::query_scalar("SELECT archive_count FROM repo_stats WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stats_archive_count, 1,
        "repo_stats.archive_count must not be zeroed out by the aborted sync"
    );

    // The sync/import runs as a tracked background task that acquires the repo
    // lock and runs borg. Wait for it rather than letting it run on into the
    // next test, where it would race that test's own borg calls.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_mins(1))
        .await;
}

/// Regression test for: the scheduled-sync loop blocking on each repo sequentially.
///
/// `run_repo_sync` previously called `sync_existing_archives` inline in a `for`
/// loop, so a slow repo held up every subsequent repo. With two repos that each
/// take `BORG_DELAY_SECS` seconds, sequential processing would block for at least
/// `BORG_DELAY_SECS` * 2; concurrent dispatching should return almost immediately
/// and let both syncs run in parallel.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_scheduler_dispatches_repo_syncs_concurrently() {
    // Each borg call sleeps for this long, simulating a slow network / large repo.
    const BORG_DELAY_SECS: u64 = 2;

    let _borg_lock = borg_binary_lock().await;

    let pool = setup_authed_pool().await;

    let (_borg_dir, _borg_guard) = install_slow_borg_list(BORG_DELAY_SECS).await;

    let repo_a = insert_test_repo(&pool, "concurrent-sync-repo-a").await;
    let repo_b = insert_test_repo(&pool, "concurrent-sync-repo-b").await;

    // Both repos are enabled and have a sync schedule that is already due.
    for repo_id in [repo_a, repo_b] {
        sqlx::query("UPDATE repos SET enabled = true, sync_schedule = '* * * * *' WHERE id = $1")
            .bind(repo_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO repo_stats (repo_id, last_synced_at) VALUES ($1, '1970-01-01T00:00:00Z') \
             ON CONFLICT (repo_id) DO UPDATE SET last_synced_at = EXCLUDED.last_synced_at",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
    }

    let encryption_key = shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();
    let ui_broadcast = server::ws::ui_broadcast::UiBroadcast::new();
    let repo_op_tracker = server::repo_op_tracker::RepoOpTracker::default();

    let repo_lock = server::RepoLock::default();
    let started = std::time::Instant::now();
    server::scheduler::run_repo_sync(
        &pool,
        &encryption_key,
        &ui_broadcast,
        &repo_op_tracker,
        &repo_lock,
        &server::background_tasks::BackgroundTaskTracker::default(),
        &shared::task_registry::TaskRegistry::default(),
    )
    .await;
    let dispatch_elapsed = started.elapsed();

    // Sequential (buggy): run_repo_sync blocks for >= BORG_DELAY_SECS per repo.
    // Concurrent (fixed): run_repo_sync dispatches tasks and returns immediately.
    assert!(
        dispatch_elapsed < std::time::Duration::from_secs(BORG_DELAY_SECS),
        "run_repo_sync should dispatch all syncs without blocking on each one; took \
         {dispatch_elapsed:?} (sequential would take >={}s)",
        BORG_DELAY_SECS * 2,
    );

    // Wait for both background tasks to finish and verify the importing flag is cleared.
    for repo_id in [repo_a, repo_b] {
        tokio::time::timeout(std::time::Duration::from_secs(BORG_DELAY_SECS + 5), async {
            loop {
                let importing: bool = sqlx::query_scalar(
                    "SELECT importing FROM repo_import_state WHERE repo_id = $1",
                )
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
                if !importing {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("repo {repo_id} sync did not complete within expected time"));
    }
}

/// Regression test: full sync must keep the fast manifest-only `borg list`
/// path, then fetch authoritative per-archive metadata only after discovery.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_fetches_missing_hostname_via_borg_info() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let list_json = r#"{
  "archives": [
    {
      "name": "web-server-01-backup-2026-06-05T02:00:00",
      "start": "2026-06-05T02:00:00Z",
      "duration": 300.0
    }
  ]
}"#;
    let info_all_json = r#"{
  "archives": [
    {
      "name": "web-server-01-backup-2026-06-05T02:00:00",
      "hostname": "web-server-01",
      "start": "2026-06-05T02:00:00Z",
      "end": "2026-06-05T02:05:00Z",
      "duration": 300.0
    }
  ]
}"#;
    let info_repo_json = r#"{
  "cache": {
    "stats": {
      "total_size": 1000,
      "total_csize": 600,
      "unique_csize": 500,
      "total_chunks": 10,
      "unique_chunks": 8
    }
  }
}"#;

    let (_borg_dir, _borg_guard) =
        install_fake_borg(list_json, info_all_json, info_repo_json, "", "").await;

    let (mut app, state) = build_test_app_with_state(pool.clone());
    let repo_id = insert_test_repo(&pool, "hostname-format-repo").await;

    let req = json_request("POST", &format!("/api/repos/{repo_id}/sync"), None);
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);

    wait_for_import_completion(&pool, repo_id).await;

    let imported_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM backup_reports WHERE repo_id = $1 AND archive_name IS NOT NULL",
    )
    .bind(repo_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(imported_count, 1, "archive should have been imported");

    let unknown_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE hostname = 'unknown'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        unknown_count, 0,
        "no placeholder agent should be created with hostname 'unknown'"
    );

    let correct_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE hostname = 'web-server-01'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        correct_count, 1,
        "placeholder agent should be created with hostname from borg list --format output"
    );

    let token_hash: String =
        sqlx::query_scalar("SELECT agent_token_hash FROM agents WHERE hostname = 'web-server-01'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        token_hash, "imported:no-auth",
        "placeholder agent should carry the imported sentinel token"
    );

    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_secs(5))
        .await;
}

/// Regression test: borg list exits 0 but outputs unparseable text.
///
/// Previously, a parse failure was silently treated as an empty archive list,
/// which would prune all existing archive records. Now it must be a hard error
/// so no records are touched.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_returns_error_on_malformed_borg_list_json() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let info_repo_json = r#"{"cache": {"stats": {"total_size": 0, "total_csize": 0}}}"#;

    // borg list exits 0 but stdout is not valid JSON
    let (_borg_dir, _borg_guard) =
        install_fake_borg("this is not valid json", "{}", info_repo_json, "", "").await;

    let (mut app, state) = build_test_app_with_state(pool.clone());
    let repo_id = insert_test_repo(&pool, "malformed-json-repo").await;

    let stats = sync_repo_until_imported(&mut app, &pool, repo_id).await;
    assert!(
        stats.import_error.is_some(),
        "import_error should be set after malformed JSON sync fails"
    );

    // The sync/import runs as a tracked background task that acquires the repo
    // lock and runs borg. Wait for it rather than letting it run on into the
    // next test, where it would race that test's own borg calls.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_mins(1))
        .await;
}

/// Regression test: borg list exits 0 with valid JSON but no `archives` key.
///
/// The `archives` array is required; a missing key must be a hard error for the
/// same reason as malformed JSON - silently treating it as empty would prune
/// all existing archive records.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_sync_returns_error_when_borg_list_json_has_no_archives_key() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let info_repo_json = r#"{"cache": {"stats": {"total_size": 0, "total_csize": 0}}}"#;

    // borg list exits 0 with valid JSON but no `archives` field
    let (_borg_dir, _borg_guard) = install_fake_borg(
        r#"{"encryption": {"mode": "none"}}"#,
        "{}",
        info_repo_json,
        "",
        "",
    )
    .await;

    let (mut app, state) = build_test_app_with_state(pool.clone());
    let repo_id = insert_test_repo(&pool, "missing-archives-key-repo").await;

    let stats = sync_repo_until_imported(&mut app, &pool, repo_id).await;
    assert!(
        stats.import_error.is_some(),
        "import_error should be set after no-archives-key sync fails"
    );

    // The sync/import runs as a tracked background task that acquires the repo
    // lock and runs borg. Wait for it rather than letting it run on into the
    // next test, where it would race that test's own borg calls.
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_mins(1))
        .await;
}

/// `PUT`s the system settings `body`.
#[cfg(test)]
async fn put_settings(app: &mut Router, body: Value) -> axum::response::Response {
    oneshot(app, json_request("PUT", "/api/system/settings", Some(body))).await
}

/// Asserts that the settings `body` holds every value the full `PUT` in
/// [`test_update_settings_partial_put_reflects_persisted_values_not_request_defaults`] set.
#[cfg(test)]
fn assert_full_settings(body: &Value) {
    assert_eq!(body.get("report_retention_days").unwrap(), 45);
    assert_eq!(body.get("failed_report_retention_days").unwrap(), 200);
    assert_eq!(body.get("system_event_retention_days").unwrap(), 30);
    assert_eq!(
        body.get("notification_delivery_retention_days").unwrap(),
        15
    );
    assert_eq!(body.get("run_event_retention_days").unwrap(), 45);
    assert_eq!(body.get("session_idle_timeout_minutes").unwrap(), 60);
    assert_eq!(body.get("timezone").unwrap(), "UTC");
    assert_eq!(body.get("borg_query_timeout_secs").unwrap(), 120);
}

/// Regression test for the stale-echo bug: `PUT /api/system/settings` used to
/// build its response from the request body's fields (falling back to
/// request-derived defaults for omitted optional fields) instead of reading
/// back what was actually persisted. A partial update that omits an
/// already-configured field must still report the previously persisted
/// value, not a default.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_settings_partial_put_reflects_persisted_values_not_request_defaults() {
    let mut app = authed_app().await;

    // First PUT sets every optional field to a non-default value.
    let full_body = json!({
        "retention_days": 7,
        "report_retention_days": 45,
        "failed_report_retention_days": 200,
        "system_event_retention_days": 30,
        "notification_delivery_retention_days": 15,
        "run_event_retention_days": 45,
        "timezone": "UTC",
        "borg_query_timeout_secs": 120,
        "session_idle_timeout_minutes": 60,
    });
    let resp = put_settings(&mut app, full_body).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_full_settings(&body);

    // Second PUT omits all the optional fields except the required
    // retention_days. Their values must still reflect what was persisted
    // above, not request-derived defaults (0/365/90/absent/300/system-tz).
    let partial_body = json!({ "retention_days": 7 });
    let resp = put_settings(&mut app, partial_body).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("report_retention_days").unwrap(),
        45,
        "omitted field must echo the persisted value, not a request-derived default"
    );
    assert_eq!(
        body.get("failed_report_retention_days").unwrap(),
        200,
        "omitted field must echo the persisted value, not a request-derived default"
    );
    assert_eq!(
        body.get("system_event_retention_days").unwrap(),
        30,
        "omitted field must echo the persisted value, not a request-derived default"
    );
    assert_eq!(
        body.get("notification_delivery_retention_days").unwrap(),
        15,
        "omitted field must echo the persisted value, not a request-derived default"
    );
    assert_eq!(
        body.get("run_event_retention_days").unwrap(),
        45,
        "omitted field must echo the persisted value, not a request-derived default"
    );
    assert_eq!(
        body.get("session_idle_timeout_minutes").unwrap(),
        60,
        "omitted field must echo the persisted value, not a request-derived default"
    );
    assert_eq!(
        body.get("timezone").unwrap(),
        "UTC",
        "omitted timezone must not be silently reset to the system default"
    );
    assert_eq!(
        body.get("borg_query_timeout_secs").unwrap(),
        120,
        "omitted borg_query_timeout_secs must not be silently reset to 300"
    );

    // GET must agree with what the PUT response reported.
    let req = get_request("/api/system/settings");
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_full_settings(&body);
}

/// The archive content-index retention defaults to "keep forever" (`0`), is
/// persisted by a PUT, survives a partial PUT that omits it, and rejects a
/// negative value.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_archive_index_retention_setting_round_trips() {
    let mut app = authed_app().await;

    let resp = oneshot(&mut app, get_request("/api/system/settings")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp)
            .await
            .get("archive_index_retention_days")
            .unwrap(),
        0
    );

    let body = json!({ "retention_days": 7, "archive_index_retention_days": 30 });
    let resp = oneshot(
        &mut app,
        json_request("PUT", "/api/system/settings", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp)
            .await
            .get("archive_index_retention_days")
            .unwrap(),
        30
    );

    let body = json!({ "retention_days": 7 });
    let resp = oneshot(
        &mut app,
        json_request("PUT", "/api/system/settings", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp)
            .await
            .get("archive_index_retention_days")
            .unwrap(),
        30,
        "an omitted retention leaves the persisted one alone"
    );

    let body = json!({ "retention_days": 7, "archive_index_retention_days": -1 });
    let resp = oneshot(
        &mut app,
        json_request("PUT", "/api/system/settings", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// A retention beyond a hundred years is rejected like every other retention
/// setting's, naming the field, and nothing is stored; the cap itself is
/// still accepted.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_archive_index_retention_setting_rejects_values_beyond_the_cap() {
    let (pool, mut app) = authed_test_app().await;

    for oversized in [
        36_501,
        i64::from(u32::MAX),
        i64::from(u32::MAX) + 1,
        i64::MAX,
    ] {
        let body = json!({ "retention_days": 7, "archive_index_retention_days": oversized });
        let resp = oneshot(
            &mut app,
            json_request("PUT", "/api/system/settings", Some(body)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{oversized}");
        let error = body_json(resp).await;
        assert_eq!(
            error.get("error").and_then(serde_json::Value::as_str),
            Some("archive_index_retention_days must be at most 36500 days"),
            "the error names the field and the cap: {error}"
        );
    }
    assert_eq!(
        server::db::get_setting(&pool, "archive_index_retention_days")
            .await
            .unwrap(),
        None,
        "a rejected value is never stored"
    );

    let body = json!({ "retention_days": 7, "archive_index_retention_days": 36_500 });
    let resp = oneshot(
        &mut app,
        json_request("PUT", "/api/system/settings", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp)
            .await
            .get("archive_index_retention_days")
            .unwrap(),
        36_500
    );
}

/// Every capped retention setting refuses a value beyond a hundred years with
/// a `400` naming the field, and stores nothing; the cap itself is accepted.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_settings_rejects_retention_beyond_the_cap() {
    let (pool, mut app) = authed_test_app().await;
    let keys = [
        "retention_days",
        "report_retention_days",
        "failed_report_retention_days",
        "system_event_retention_days",
        "notification_delivery_retention_days",
        "run_event_retention_days",
    ];

    for key in keys {
        for oversized in [36_501, 999_999_999_999, i64::MAX] {
            let mut body = json!({ "retention_days": 7, "report_retention_days": 5 });
            body.as_object_mut()
                .unwrap()
                .insert(key.to_owned(), json!(oversized));
            let resp = oneshot(
                &mut app,
                json_request("PUT", "/api/system/settings", Some(body.clone())),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{body}");
            let error = body_json(resp).await;
            assert_eq!(
                error.get("error").and_then(serde_json::Value::as_str),
                Some(format!("{key} must be at most 36500 days").as_str()),
                "{body}"
            );
            let stored = futures_util::future::join_all(
                keys.map(|stored_key| server::db::get_setting(&pool, stored_key)),
            )
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect::<Vec<_>>();
            assert_eq!(
                stored,
                [Some("7".to_owned()), None, None, None, None, None],
                "nothing is stored for {body}"
            );
        }
    }

    let body: serde_json::Map<_, _> = keys
        .into_iter()
        .map(|key| (key.to_owned(), json!(36_500)))
        .collect();
    let body = serde_json::Value::Object(body);
    let resp = oneshot(
        &mut app,
        json_request("PUT", "/api/system/settings", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let saved = body_json(resp).await;
    for key in keys {
        assert_eq!(saved.get(key).unwrap(), 36_500, "{key}");
    }
}

/// Browses `archive` at `path` and returns the reported index status and the
/// listed paths.
#[cfg(test)]
async fn browse_archive(
    app: &mut Router,
    repo_id: i64,
    archive: &str,
    path: &str,
) -> (String, Vec<String>) {
    let uri = format!("/api/repos/{repo_id}/archives/{archive}/contents?path={path}");
    let resp = oneshot(app, get_request(&uri)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let status = body
        .get("index_status")
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned();
    let paths = body
        .get("entries")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry.get("path").unwrap().as_str().unwrap().to_owned())
        .collect();
    (status, paths)
}

/// Browses `archive` until its index has been built, waiting out the
/// background job the first browse starts.
#[cfg(test)]
async fn browse_indexed_archive(
    app: &mut Router,
    state: &server::AppState,
    repo_id: i64,
    archive: &str,
) -> Vec<String> {
    let (status, _) = browse_archive(app, repo_id, archive, "docs").await;
    assert_eq!(status, "pending", "a browse without an index starts one");
    state
        .background_task_tracker
        .assert_idle(std::time::Duration::from_mins(1))
        .await;
    let (status, paths) = browse_archive(app, repo_id, archive, "docs").await;
    assert_eq!(status, "done");
    paths
}

/// An archive whose content index was evicted is browsed exactly like one
/// that was never indexed: the browse starts a rebuild, and once it finishes
/// the listing is served from the index again.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_browsing_an_evicted_archive_index_rebuilds_it() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;

    let json_lines = concat!(
        r#"{"type":"-","path":"docs/notes.txt","size":3,"#,
        r#""mtime":"2026-06-05T10:00:00Z","mode":"-rw-r--r--"}"#,
    );
    let (_borg_dir, _borg_guard) = install_fake_borg("{}", "{}", "{}", "", json_lines).await;

    let (mut app, state) = build_test_app_with_state(pool.clone());
    let repo_id = insert_test_repo(&pool, "evicted-index-repo").await;
    sqlx::query("INSERT INTO archives (repo_id, name) VALUES ($1, 'daily-1')")
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();

    let listed = browse_indexed_archive(&mut app, &state, repo_id, "daily-1").await;
    assert_eq!(listed, ["docs/notes.txt"]);

    sqlx::query(
        "UPDATE archive_index_jobs SET finished_at = NOW() - INTERVAL '40 days', last_accessed_at \
         = NOW() - INTERVAL '40 days'",
    )
    .execute(&pool)
    .await
    .unwrap();
    server::db::set_setting(&pool, "archive_index_retention_days", "30")
        .await
        .unwrap();
    let evicted = server::archive_index::eviction::run_index_eviction(&pool, &state.repo_lock)
        .await
        .unwrap();
    assert_eq!(evicted.archives, 1);

    let listed = browse_indexed_archive(&mut app, &state, repo_id, "daily-1").await;
    assert_eq!(
        listed,
        ["docs/notes.txt"],
        "the rebuilt index lists the same"
    );
}

/// Browsing an archive while its index is still being built reports how far
/// that is and lists nothing, rather than asking borg or starting over.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_browsing_an_archive_while_it_is_indexed_reports_the_progress() {
    let (pool, mut app) = authed_test_app().await;
    let repo_id = insert_test_repo(&pool, "indexing-repo").await;
    sqlx::query(
        "WITH archive AS (INSERT INTO archives (repo_id, name) VALUES ($1, 'daily-1') RETURNING \
         id) INSERT INTO archive_index_jobs (archive_id, status) SELECT id, 'pending' FROM archive",
    )
    .bind(repo_id)
    .execute(&pool)
    .await
    .unwrap();

    for expected in ["pending", "indexing"] {
        sqlx::query("UPDATE archive_index_jobs SET status = $1")
            .bind(expected)
            .execute(&pool)
            .await
            .unwrap();

        let (status, paths) = browse_archive(&mut app, repo_id, "daily-1", "docs").await;

        assert_eq!(status, expected);
        assert!(paths.is_empty(), "{expected}: {paths:?}");
    }
}

/// An archive no index job has been started for yet reports its index as
/// pending, with no file count and no error, rather than failing the request.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_archive_never_indexed_reports_a_pending_index() {
    let (pool, mut app) = authed_test_app().await;
    let repo_id = insert_test_repo(&pool, "never-indexed-repo").await;

    let resp = oneshot(
        &mut app,
        get_request(&format!(
            "/api/repos/{repo_id}/archives/daily-1/index-status"
        )),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await,
        json!({ "status": "pending", "file_count": null, "error": null })
    );
}

/// Browsing an archive whose index is still being built reports that state with
/// no entries, rather than starting a second build or reading through borg.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_browsing_an_archive_being_indexed_reports_it() {
    let (pool, mut app) = authed_test_app().await;
    let repo_id = insert_test_repo(&pool, "busy-index-repo").await;

    for status in ["pending", "indexing"] {
        sqlx::query(
            "WITH archive AS (INSERT INTO archives (repo_id, name) VALUES ($1, $2) RETURNING id) \
             INSERT INTO archive_index_jobs (archive_id, status) SELECT id, $2 FROM archive",
        )
        .bind(repo_id)
        .bind(status)
        .execute(&pool)
        .await
        .unwrap();

        let (reported, paths) = browse_archive(&mut app, repo_id, status, "docs").await;
        assert_eq!(reported, status);
        assert!(paths.is_empty(), "{paths:?}");
    }
}

/// The borg query timeout lives only in `system_settings`: it reads back the
/// typed default when unset, round-trips a saved value, and rejects zero or
/// more than a week with a 400 naming the field, storing nothing.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_borg_query_timeout_setting_defaults_round_trips_and_validates() {
    let (pool, mut app) = authed_test_app().await;

    let resp = oneshot(&mut app, get_request("/api/system/settings")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp)
            .await
            .get("borg_query_timeout_secs")
            .unwrap(),
        300
    );

    for rejected in [0, 604_801] {
        let body = json!({ "retention_days": 7, "borg_query_timeout_secs": rejected });
        let resp = oneshot(
            &mut app,
            json_request("PUT", "/api/system/settings", Some(body)),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{rejected}");
        let error = body_json(resp).await;
        assert!(
            error
                .get("error")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|message| message.contains("borg_query_timeout_secs")),
            "the error names the field: {error}"
        );
    }
    assert_eq!(
        server::db::get_setting(&pool, "borg_query_timeout_secs")
            .await
            .unwrap(),
        None,
        "a rejected value is never stored"
    );

    let body = json!({ "retention_days": 7, "borg_query_timeout_secs": 604_800 });
    let resp = oneshot(
        &mut app,
        json_request("PUT", "/api/system/settings", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp)
            .await
            .get("borg_query_timeout_secs")
            .unwrap(),
        604_800
    );
    assert_eq!(
        server::settings::BorgQueryTimeout::load(&pool)
            .await
            .unwrap()
            .as_secs(),
        604_800,
        "the value the repository code reads is the one just saved"
    );
}

/// The stalled-backup and longest-backup limits read back their defaults when
/// unset, round-trip a saved value, and reject a value out of range with a 400
/// naming the field, storing nothing.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_backup_stall_and_run_limit_settings_default_round_trip_and_validate() {
    let (pool, mut app) = authed_test_app().await;

    let resp = oneshot(&mut app, get_request("/api/system/settings")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("backup_stall_timeout_secs").unwrap(), 3600);
    assert_eq!(body.get("started_run_limit_hours").unwrap(), 48);

    for (key, rejected) in [
        ("backup_stall_timeout_secs", 899),
        ("backup_stall_timeout_secs", 604_801),
        ("started_run_limit_hours", 0),
        ("started_run_limit_hours", 721),
    ] {
        let body = json!({ "retention_days": 7, key: rejected });
        let resp = put_settings(&mut app, body).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{key}={rejected}");
        let error = body_json(resp).await;
        assert!(
            error
                .get("error")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|message| message.contains(key)),
            "the error names the field: {error}"
        );
        assert_eq!(
            server::db::get_setting(&pool, key).await.unwrap(),
            None,
            "a rejected {key} is never stored"
        );
    }

    let body = json!({
        "retention_days": 7,
        "backup_stall_timeout_secs": 1800,
        "started_run_limit_hours": 24,
    });
    let resp = put_settings(&mut app, body).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("backup_stall_timeout_secs").unwrap(), 1800);
    assert_eq!(body.get("started_run_limit_hours").unwrap(), 24);
    assert_eq!(
        server::settings::BackupStallTimeout::load(&pool)
            .await
            .unwrap()
            .get(),
        1800,
        "the value sent to agents is the one just saved"
    );
    assert_eq!(
        server::settings::StartedRunLimit::load(&pool)
            .await
            .unwrap()
            .get(),
        24,
        "the value the sweep reads is the one just saved"
    );

    let resp = put_settings(&mut app, json!({ "retention_days": 7 })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("backup_stall_timeout_secs").unwrap(),
        1800,
        "an omitted limit leaves the persisted one alone"
    );
    assert_eq!(body.get("started_run_limit_hours").unwrap(), 24);
}

/// The limit for a database dump that sends nothing starts at its default,
/// refuses values out of range, and round trips without touching the limit
/// for a stalled borg.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dump_stall_limit_defaults_round_trips_and_validates() {
    let (pool, mut app) = authed_test_app().await;

    let resp = oneshot(&mut app, get_request("/api/system/settings")).await;
    let body = body_json(resp).await;
    assert_eq!(body.get("dump_stall_timeout_secs").unwrap(), 21_600);

    for rejected in [899, 604_801] {
        let body = json!({ "retention_days": 7, "dump_stall_timeout_secs": rejected });
        let resp = put_settings(&mut app, body).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{rejected}");
        let stored = server::db::get_setting(&pool, "dump_stall_timeout_secs").await;
        assert_eq!(stored.unwrap(), None, "a rejected limit is never stored");
    }

    for body in [
        json!({ "retention_days": 7, "dump_stall_timeout_secs": 43_200 }),
        // An omitted limit leaves the saved one alone.
        json!({ "retention_days": 7 }),
    ] {
        let resp = put_settings(&mut app, body).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(body.get("dump_stall_timeout_secs").unwrap(), 43_200);
        assert_eq!(body.get("backup_stall_timeout_secs").unwrap(), 3600);
    }
}

/// A PUT that fails validation on any one field leaves every setting as it
/// was, including the fields listed before the bad one.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_settings_rejected_request_writes_nothing() {
    let (pool, mut app) = authed_test_app().await;

    for body in [
        json!({ "retention_days": 21, "report_retention_days": 5,
                "session_idle_timeout_minutes": 0 }),
        json!({ "retention_days": 21, "report_retention_days": 5,
                "public_url": "ftp://backups.example.com" }),
        json!({ "retention_days": 21, "report_retention_days": 5,
                "borg_query_timeout_secs": 0 }),
    ] {
        let resp = oneshot(
            &mut app,
            json_request("PUT", "/api/system/settings", Some(body.clone())),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(
            server::db::get_setting(&pool, "retention_days")
                .await
                .unwrap()
                .as_deref(),
            Some("7"),
            "{body}"
        );
        assert_eq!(
            server::db::get_setting(&pool, "report_retention_days")
                .await
                .unwrap(),
            None,
            "{body}"
        );
    }
}

/// How many jobs of the queue `body` lists are in `state`.
#[cfg(test)]
fn jobs_in_state(body: &Value, state: &str) -> usize {
    body.get("jobs")
        .and_then(Value::as_array)
        .expect("a list of jobs")
        .iter()
        .filter(|job| job.get("state").and_then(Value::as_str) == Some(state))
        .count()
}

/// Many backups on hosts and in repositories of their own, against a limit of
/// one: they reach their agents one after the other, the queue says what
/// waits and for what, and one cancelled while it waits never starts.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_limit_of_one_runs_many_jobs_one_after_the_other(pool: sqlx::PgPool) {
    const JOBS: usize = 8;
    create_test_user_and_session(&pool).await;
    let (mut app, state) = build_test_app_with_state(pool.clone());
    let settings = json!({ "retention_days": 7, "max_concurrent_jobs": 1 });
    let resp = put_settings(&mut app, settings).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let saved = body_json(resp).await;
    assert_eq!(saved.get("max_concurrent_jobs"), Some(&json!(1)));
    assert_eq!(saved.get("max_concurrent_jobs_per_agent"), Some(&json!(0)));

    // Every agent reports the backups it is told to run into one channel.
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    for n in 0..JOBS {
        let name = format!("limited-{n}");
        let agent_id = insert_test_agent(&pool, &name).await;
        let repo_id = insert_test_repo(&pool, &name).await;
        server::db::update_repo_ssh_host_key(&pool, repo_id, "ssh-ed25519 AAAATEST")
            .await
            .unwrap();
        let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;
        let (tx, mut rx) = tokio::sync::mpsc::channel(32);
        state
            .registry
            .register(agent_id, tx, false, None, None)
            .await;
        let started = started.clone();
        tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                if matches!(
                    message,
                    shared::protocol::ServerToAgent::RunBackupNow { .. }
                ) {
                    started.send((agent_id, repo_id)).unwrap();
                }
            }
        });
        let run = post_request_without_body(&format!("/api/schedules/{schedule_id}/run"));
        assert_eq!(oneshot(&mut app, run).await.status(), StatusCode::ACCEPTED);
    }

    let next_start = async |starts: &mut tokio::sync::mpsc::UnboundedReceiver<(i64, i64)>| {
        tokio::time::timeout(std::time::Duration::from_secs(30), starts.recv())
            .await
            .expect("the next backup must start")
            .expect("an agent is left")
    };
    let mut current = next_start(&mut starts).await;
    while state.repo_lock.jobs().list().len() < JOBS {
        tokio::task::yield_now().await;
    }
    let queue = get_json(&mut app, "/api/jobs").await;
    assert_eq!(queue.pointer("/limits/overall"), Some(&json!(1)));
    assert_eq!(jobs_in_state(&queue, "running"), 1);
    assert_eq!(jobs_in_state(&queue, "waiting"), JOBS - 1);
    assert_eq!(
        queue.pointer("/jobs/1/waiting_for"),
        Some(&json!(["overall_limit"]))
    );

    let cancelled = queue.pointer("/jobs/1").unwrap();
    let id = cancelled.get("id").and_then(Value::as_str).unwrap();
    let cancelled_repo = cancelled.get("repo_id").and_then(Value::as_i64).unwrap();
    let cancel = post_request_without_body(&format!("/api/jobs/{id}/cancel"));
    assert_eq!(
        oneshot(&mut app, cancel).await.status(),
        StatusCode::ACCEPTED
    );

    let mut ran = vec![current.1];
    for _ in 2..JOBS {
        assert!(starts.is_empty(), "only one backup at a time");
        let queue = get_json(&mut app, "/api/jobs").await;
        assert_eq!(jobs_in_state(&queue, "running"), 1);
        assert_eq!(jobs_in_state(&queue, "starting"), 0);
        let (agent_id, repo_id) = current;
        state
            .completion_bus
            .publish(server::ws::completion_bus::OperationOutcome {
                agent_id,
                repo_id,
                kind: shared::types::ScheduleType::Backup,
                run_id: None,
                success: true,
            });
        current = next_start(&mut starts).await;
        ran.push(current.1);
    }

    assert!(!ran.contains(&cancelled_repo), "a cancelled job never runs");
    ran.sort_unstable();
    ran.dedup();
    assert_eq!(ran.len(), JOBS - 1, "every other one runs once");
    let status: String = sqlx::query_scalar("SELECT status FROM backup_reports WHERE repo_id = $1")
        .bind(cancelled_repo)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "cancelled");
}

/// A job limit past its range is refused, and changes nothing.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_job_limit_out_of_range_is_refused(pool: sqlx::PgPool) {
    create_test_user_and_session(&pool).await;
    let mut app = build_test_app(pool);
    for key in [
        "max_concurrent_jobs",
        "max_concurrent_jobs_per_repo_host",
        "max_concurrent_jobs_per_agent",
    ] {
        let mut body = json!({ "retention_days": 7 });
        body.as_object_mut()
            .unwrap()
            .insert(key.to_owned(), json!(1001));

        let resp = put_settings(&mut app, body).await;

        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let error = body_json(resp).await.to_string();
        assert!(error.contains(&format!("{key} must be between 0 and 1000 jobs")));
        let saved = get_json(&mut app, "/api/system/settings").await;
        assert_eq!(saved.get(key), Some(&json!(0)));
    }
}

/// The effective `ASSIMILATE_SECURE_COOKIES` value is reported read-only, and
/// is the one the state was built with rather than a fresh environment read.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_settings_report_the_effective_secure_cookies_value() {
    let mut app = authed_app().await;
    let resp = oneshot(&mut app, get_request("/api/system/settings")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.get("secure_cookies").unwrap(), true);

    // Not a field the PUT accepts: sending it changes nothing.
    let body = json!({ "retention_days": 7, "secure_cookies": false });
    let resp = oneshot(
        &mut app,
        json_request("PUT", "/api/system/settings", Some(body)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.get("secure_cookies").unwrap(), true);
}

/// `public_url` builds the absolute Activity Log links a failed/warning backup
/// notification includes -- it must persist, survive an omitted PUT (rather than
/// resetting like the stale-echo bug above), reject a non-http(s) scheme, and be
/// clearable with an empty string.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_settings_public_url_persists_validates_and_clears() {
    let mut app = authed_app().await;

    let resp = put_settings(
        &mut app,
        json!({
            "retention_days": 7,
            "public_url": "https://backups.example.com/",
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("public_url").unwrap(),
        "https://backups.example.com",
        "trailing slash must be normalized away"
    );

    // Omitting public_url on a later PUT must not reset it.
    let resp = put_settings(&mut app, json!({ "retention_days": 7 })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("public_url").unwrap(),
        "https://backups.example.com"
    );

    // Surrounding whitespace must not survive into the stored value -- the
    // URL parser tolerates it during validation, so the stored value has to
    // come from the parsed/normalized form rather than the raw input, or a
    // stray space would end up embedded in every notification's
    // activity_url.
    let resp = put_settings(
        &mut app,
        json!({
            "retention_days": 7,
            "public_url": " https://backups.example.org/ ",
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("public_url").unwrap(),
        "https://backups.example.org",
        "surrounding whitespace must be normalized away"
    );

    // A non-http(s) scheme is rejected.
    let resp = put_settings(
        &mut app,
        json!({ "retention_days": 7, "public_url": "ftp://backups.example.com" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // A URL with a path is rejected -- it must be a bare origin, since
    // build_absolute_activity_url concatenates it directly with the Activity
    // Log's own path.
    let resp = put_settings(
        &mut app,
        json!({ "retention_days": 7, "public_url": "https://backups.example.com/app" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // A URL with a query string is rejected for the same reason.
    let resp = put_settings(
        &mut app,
        json!({ "retention_days": 7, "public_url": "https://backups.example.com?x=1" }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // A URL with embedded credentials is rejected -- otherwise they'd be
    // stored verbatim and end up in every notification's activity_url.
    let resp = put_settings(
        &mut app,
        json!({
            "retention_days": 7,
            "public_url": "https://user:pass@backups.example.com",
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // The public_url from before these rejected attempts must be unchanged.
    let resp = put_settings(&mut app, json!({ "retention_days": 7 })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("public_url").unwrap(),
        "https://backups.example.org"
    );

    // An empty string clears it.
    let resp = put_settings(&mut app, json!({ "retention_days": 7, "public_url": "" })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert!(body.get("public_url").is_none());
}

/// The VM endpoints are the only path by which the UI reads or changes a
/// host's staging settings, and none of the agent-side doubles touch them.
/// These drive the real router so the extractors, the hostname lookup, the
/// COALESCE-based upserts and the response shapes are covered by something.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_vms_defaults_and_settings_round_trip() {
    let (pool, mut app) = authed_test_app().await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('vm-host', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    // A host that has never been scanned still answers, with staging off and
    // no domains, rather than 404ing the settings pane.
    let response = oneshot(&mut app, get_request("/api/agents/vm-host/vms")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert!(body.get("settings").unwrap().get("enabled").is_none());
    assert_eq!(body.get("vms").unwrap().as_array().unwrap().len(), 0);

    let response = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/agents/vm-host/vm-snapshot",
            Some(serde_json::json!({
                "selection": "all",
                "staging_dir": "/var/lib/assimilate/vms",
                "full_interval": 7,
                "timeout_seconds": 900,
                "default_limit_bytes": 0,
            })),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let settings = body_json(response).await;
    let settings = settings.get("settings").unwrap();
    assert!(settings.get("enabled").is_none());
    assert_eq!(settings.get("full_interval").unwrap(), 7);
    assert_eq!(
        settings.get("staging_dir").unwrap(),
        "/var/lib/assimilate/vms"
    );

    // Read back through a fresh request: the write has to have landed in the
    // database, not just in the response it echoed.
    let response = oneshot(&mut app, get_request("/api/agents/vm-host/vms")).await;
    let body = body_json(response).await;
    assert_eq!(
        body.get("settings")
            .unwrap()
            .get("timeout_seconds")
            .unwrap(),
        900
    );
}

/// A settings write that omits `selection` must leave the stored value alone.
/// Read-then-write here would let two operators saving different sections of
/// the same pane silently revert each other.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_vm_settings_partial_update_keeps_selection() {
    let (pool, mut app) = authed_test_app().await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('vm-sel', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let base = serde_json::json!({
        "enabled": true,
        "selection": "selected",
        "staging_dir": "/srv/vms",
        "full_interval": 5,
        "timeout_seconds": 600,
        "default_limit_bytes": 0,
    });
    let response = oneshot(
        &mut app,
        json_request("PUT", "/api/agents/vm-sel/vm-snapshot", Some(base)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);

    let response = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/agents/vm-sel/vm-snapshot",
            Some(serde_json::json!({
                "enabled": true,
                "staging_dir": "/srv/vms",
                "full_interval": 9,
                "timeout_seconds": 600,
                "default_limit_bytes": 0,
            })),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let settings = body_json(response).await;
    let settings = settings.get("settings").unwrap();
    assert_eq!(settings.get("full_interval").unwrap(), 9);
    assert_eq!(
        settings.get("selection").unwrap(),
        "selected",
        "a write that did not mention selection must not reset it"
    );
}

/// Asking an agent that is not connected to scan cannot hang the request or
/// pretend it worked - the oneshot channel has no one on the other end.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_scan_agent_vms_without_a_connected_agent_fails_cleanly() {
    let (pool, mut app) = authed_test_app().await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('vm-offline', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let response = oneshot(
        &mut app,
        json_request("POST", "/api/agents/vm-offline/vms/scan", None),
    )
    .await;
    assert_ne!(
        response.status(),
        StatusCode::OK,
        "a scan with no agent behind it must not report success"
    );
    assert!(
        response.status().is_client_error() || response.status().is_server_error(),
        "got {}",
        response.status()
    );
}

/// Asking an agent that is not connected to snapshot one domain right now
/// cannot hang the request or pretend it worked, the same as a scan.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_snapshot_agent_vm_without_a_connected_agent_fails_cleanly() {
    let (pool, mut app) = authed_test_app().await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('vm-offline', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let response = oneshot(
        &mut app,
        json_request("POST", "/api/agents/vm-offline/vms/web01/snapshot", None),
    )
    .await;
    assert_ne!(
        response.status(),
        StatusCode::OK,
        "a snapshot with no agent behind it must not report success"
    );
    assert!(
        response.status().is_client_error() || response.status().is_server_error(),
        "got {}",
        response.status()
    );
}

/// A domain name a snapshot request would send has to be one the
/// agent-reported path would also accept - the same rule `update_agent_vm`
/// enforces.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_snapshot_agent_vm_rejects_an_unsafe_domain_name() {
    let (pool, mut app) = authed_test_app().await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('vm-offline', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let response = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/vm-offline/vms/web01%20restored/snapshot",
            None,
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

/// An unknown hostname must 404 rather than creating settings for a host that
/// does not exist.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_vms_unknown_host_is_not_found() {
    let mut app = authed_app().await;

    let response = oneshot(&mut app, get_request("/api/agents/no-such-host/vms")).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_update_agent_power_allows_shutdown_with_a_mac_but_wake_off() {
    let (pool, mut app) = authed_test_app().await;

    let agent = server::db::insert_agent(&pool, "power-host", None, "hash", None, None)
        .await
        .unwrap();
    // Shutting down goes over SSH, so the endpoint requires the key to have
    // been deployed to the host at least once already.
    server::db::update_last_ssh_user(&pool, agent.id, "borg")
        .await
        .unwrap();

    let resp = put_agent_power(
        &mut app,
        "power-host",
        json!({
            "wake": {
                "wake_enabled": false,
                "wake_mac_address": "9C:B6:D0:1A:44:7F",
                "wake_broadcast_address": null,
                "shutdown_after_backup": true
            },
            "start_agent_enabled": false,
            "stop_agent_after_backup": false,
            "ssh_host": "power-host"
        }),
    )
    .await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
}

/// Omitting `wake_override` on an update leaves the stored value alone -
/// every other field the form does not send behaves the same way, and a
/// silent reset to the host default would quietly undo the setting.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_leaves_wake_override_alone_when_omitted(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "wake-keep-host").await;
    let repo_id = insert_test_repo(&pool, "wake-keep-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let set = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "wake_override": "disabled",
        })),
    );
    assert_eq!(oneshot(&mut app, set).await.status(), StatusCode::OK);

    let untouched = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 4 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
        })),
    );
    let resp = oneshot(&mut app, untouched).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("wake_override").unwrap(), "disabled");
}

/// An unknown value is a deserialization failure, not a silently stored
/// string the scheduler would later have to guess at.
#[sqlx::test(migrations = "./migrations")]
async fn test_schedule_update_rejects_an_unknown_wake_override(pool: sqlx::PgPool) {
    let mut app = authed_app_on(&pool).await;

    let agent_id = insert_test_agent(&pool, "wake-bogus-host").await;
    let repo_id = insert_test_repo(&pool, "wake-bogus-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent_id, repo_id).await;

    let req = json_request(
        "PUT",
        &format!("/api/schedules/{schedule_id}"),
        Some(json!({
            "cron_expression": "0 3 * * *",
            "enabled": false,
            "agent_ids": [agent_id],
            "wake_override": "sometimes",
        })),
    );
    let resp = oneshot(&mut app, req).await;
    let status = resp.status();
    let body = body_json(resp).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert!(
        body.get("error")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|e| e.contains("wake_override")),
        "the rejection must name the offending field: {body:?}"
    );
}

/// A repository host lists every repository on it, and reads the same through
/// its own endpoint.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_hosts_list_their_repositories() {
    let (pool, mut app) = authed_test_app().await;

    let first = insert_test_repo(&pool, "host-list-a").await;
    let second = insert_test_repo(&pool, "host-list-b").await;
    let repo_host_id = repo_host_id_of(&pool, first).await;
    assert_eq!(repo_host_id, repo_host_id_of(&pool, second).await);

    let resp = oneshot(&mut app, get_request("/api/repo-hosts")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let hosts = body.as_array().unwrap();
    assert_eq!(hosts.len(), 1);
    let host = hosts.first().unwrap();
    assert_eq!(host.get("ssh_host").unwrap(), "storage.local");
    let names: Vec<&str> = host
        .get("repositories")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r.get("name").unwrap().as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["host-list-a", "host-list-b"]);

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/repo-hosts/{repo_host_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await.get("id").unwrap(), repo_host_id);

    let resp = oneshot(&mut app, get_request("/api/repo-hosts/999999999")).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// Renaming a host moves every repository on it; a name another host already
/// has is refused, and so is a port outside the TCP range.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_host_rename_moves_its_repositories() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "rename-host-repo").await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/repo-hosts/{repo_host_id}"),
            Some(json!({ "ssh_host": "nas.lan", "ssh_port": 2222 })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(body.get("ssh_host").unwrap(), "nas.lan");
    assert_eq!(body.get("ssh_port").unwrap(), 2222);

    let resp = oneshot(&mut app, get_request(&format!("/api/repos/{repo_id}"))).await;
    let repo = body_json(resp).await;
    assert_eq!(repo.get("ssh_host").unwrap(), "nas.lan");
    assert_eq!(repo.get("ssh_port").unwrap(), 2222);
    assert_eq!(repo.get("relocation_pending").unwrap(), true);

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/repo-hosts/{repo_host_id}"),
            Some(json!({ "ssh_host": "nas.lan", "ssh_port": 0 })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    // storage.local is free again, so this repository gets a host of its own.
    let other = insert_test_repo(&pool, "rename-other-repo").await;
    let other_host = repo_host_id_of(&pool, other).await;
    assert_ne!(other_host, repo_host_id);
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/repo-hosts/{other_host}"),
            Some(json!({ "ssh_host": "nas.lan", "ssh_port": 2222 })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);
}

/// A host still in use cannot be removed.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_host_in_use_cannot_be_deleted() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "delete-host-repo").await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;

    let resp = oneshot(
        &mut app,
        delete_request(&format!("/api/repo-hosts/{repo_host_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    let resp = oneshot(&mut app, delete_request(&format!("/api/repos/{repo_id}"))).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = oneshot(
        &mut app,
        delete_request(&format!("/api/repo-hosts/{repo_host_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
}

/// "When the host is offline" is set on the host's machine and read back,
/// read-only, through each repository on it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_host_availability_applies_to_its_repositories() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "availability-host-repo").await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    let machine_id = machine_id_at(&mut app, &format!("/api/repo-hosts/{repo_host_id}")).await;

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/availability"),
            Some(json!({
                "intermittent": true,
                "catch_up_recheck_minutes": 30,
                "catch_up_give_up_minutes": 2880
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(&mut app, get_request(&format!("/api/repos/{repo_id}"))).await;
    let repo = body_json(resp).await;
    let repo_host = repo.get("repo_host").unwrap();
    assert_eq!(repo_host.get("id").unwrap(), repo_host_id);
    assert_eq!(repo_host.get("machine_id").unwrap(), machine_id);
    assert_eq!(repo_host.get("intermittent").unwrap(), true);

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/machines/{machine_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(at(&body, "/availability/intermittent"), true);
    assert_eq!(at(&body, "/availability/catch_up_recheck_minutes"), 30);
    assert_eq!(at(&body, "/availability/catch_up_give_up_minutes"), 2880);
    assert_eq!(at(&body, "/roles/repo_host/id"), repo_host_id);

    // A window shorter than one re-check is refused on the machine as it was
    // on the host.
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/availability"),
            Some(json!({
                "intermittent": true,
                "catch_up_recheck_minutes": 60,
                "catch_up_give_up_minutes": 30
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

/// An admin's list of locations: a name is one location whatever its case, and
/// one a machine is in can be renamed but not deleted.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_locations_are_managed_and_set_on_a_machine() {
    let (pool, mut app) = authed_test_app().await;
    sqlx::query("UPDATE machines SET location_id = NULL")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM locations")
        .execute(&pool)
        .await
        .unwrap();
    let agent = server::db::insert_agent(&pool, "located-host", None, "hash", None, None)
        .await
        .unwrap();
    let machine_uri = format!("/api/machines/{}", agent.machine_id);
    let location_uri = format!("{machine_uri}/location");

    let named = |name: &str| Some(json!({ "name": name }));
    let resp = oneshot(
        &mut app,
        json_request("POST", "/api/locations", named(" Office ")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let office = body_json(resp).await;
    assert_eq!(at(&office, "/name"), "Office");
    let office_id = at(&office, "/id").as_i64().unwrap();
    let office_uri = format!("/api/locations/{office_id}");

    let too_long = "x".repeat(256);
    for (name, status) in [
        ("office", StatusCode::CONFLICT),
        ("  ", StatusCode::BAD_REQUEST),
        ("two\nlines", StatusCode::BAD_REQUEST),
        (too_long.as_str(), StatusCode::BAD_REQUEST),
    ] {
        let resp = oneshot(
            &mut app,
            json_request("POST", "/api/locations", named(name)),
        )
        .await;
        assert_eq!(resp.status(), status, "{name}");
    }

    let resp = oneshot(&mut app, get_request(&machine_uri)).await;
    assert!(at(&body_json(resp).await, "/location").is_null());
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &location_uri,
            Some(json!({ "location_id": office_id })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(at(&body_json(resp).await, "/location/name"), "Office");

    let resp = oneshot(
        &mut app,
        json_request("PUT", &office_uri, named("Head office")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(&mut app, get_request("/api/locations")).await;
    assert_eq!(
        body_json(resp).await,
        json!([{ "id": office_id, "name": "Head office", "machines": ["located-host"] }])
    );
    let resp = oneshot(&mut app, delete_request(&office_uri)).await;
    assert_eq!(resp.status(), StatusCode::CONFLICT);

    let resp = oneshot(
        &mut app,
        json_request("PUT", &location_uri, Some(json!({ "location_id": null }))),
    )
    .await;
    assert!(at(&body_json(resp).await, "/location").is_null());
    let resp = oneshot(&mut app, delete_request(&office_uri)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);

    // Nothing is left to delete, rename or choose.
    let resp = oneshot(&mut app, delete_request(&office_uri)).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = oneshot(&mut app, json_request("PUT", &office_uri, named("Attic"))).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &location_uri,
            Some(json!({ "location_id": office_id })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/machines/9223372036854775807/location",
            Some(json!({ "location_id": null })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// The list names every machine, seen or not, so it is the admin's alone.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_locations_are_for_admins_only() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool);
    let resp = oneshot(&mut app, non_admin_get_request("/api/locations")).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// The value at a JSON pointer in a response body, so the assertions below read
/// as paths rather than chains of `.get(..).unwrap()`.
#[cfg(test)]
fn at<'a>(body: &'a Value, pointer: &str) -> &'a Value {
    body.pointer(pointer)
        .unwrap_or_else(|| panic!("{pointer} missing from {body}"))
}

#[cfg(test)]
async fn create_dependency(app: &mut Router, body: Value) -> axum::response::Response {
    oneshot(
        app,
        json_request("POST", "/api/dependency-hosts", Some(body)),
    )
    .await
}

/// Read back on its own, a machine's Power & dependencies pane shows the
/// availability that was last saved.
#[cfg(test)]
async fn assert_availability_reads_back(app: &mut Router, machine_id: i64, saved: &Value) {
    let resp = oneshot(app, get_request(&format!("/api/machines/{machine_id}"))).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let read_back = body_json(resp).await;
    assert_eq!(at(&read_back, "/availability"), at(saved, "/availability"));
    assert_eq!(at(&read_back, "/availability/catch_up_recheck_minutes"), 15);
    assert_eq!(
        at(&read_back, "/availability/catch_up_give_up_minutes"),
        1440
    );
}

#[cfg(test)]
async fn create_dependency_id(app: &mut Router, name: &str, port: u16) -> i64 {
    let resp = create_dependency(
        app,
        json!({ "name": name, "address": format!("{name}.lan"), "port": port }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    at(&body_json(resp).await, "/id").as_i64().unwrap()
}

/// A repository host that wakes with its own MAC address and a 240-second
/// wait, for a dependency to share.
#[cfg(test)]
async fn waking_repo_host(pool: &PgPool, app: &mut Router) -> i64 {
    let repo_id = insert_test_repo(pool, "dependency-shared-repo").await;
    let repo_host_id = repo_host_id_of(pool, repo_id).await;
    let resp = put_repo_host_power(
        app,
        repo_host_id,
        json!({
            "wake_enabled": true,
            "wake_mac_address": "11:22:33:44:55:66",
            "wake_timeout_seconds": 240,
            "shutdown_after_backup": false
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    repo_host_id
}

/// The machine a dependency, an agent or a repository host is on, read off
/// its own response.
#[cfg(test)]
async fn machine_id_at(app: &mut Router, uri: &str) -> i64 {
    let resp = oneshot(app, get_request(uri)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    at(&body_json(resp).await, "/machine_id").as_i64().unwrap()
}

/// Creating, renaming and removing a dependency host, and refusing what does
/// not make sense.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dependency_hosts_crud_and_validation() {
    let mut app = authed_app().await;

    let resp = create_dependency(
        &mut app,
        json!({ "name": "nas-media", "address": "nas-media.lan", "port": 70000 }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "port out of range");
    let resp = create_dependency(
        &mut app,
        json!({ "name": "nas-media", "address": "smb://nas-media", "port": 445 }),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "a URL is not an address"
    );

    let resp = create_dependency(
        &mut app,
        json!({
            "name": " nas-media ",
            "address": "nas-media.lan",
            "port": 445,
            "description": "Media share"
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let created = body_json(resp).await;
    let id = at(&created, "/id").as_i64().unwrap();
    assert_eq!(at(&created, "/name"), "nas-media");
    assert_eq!(at(&created, "/intermittent"), false);

    let resp = create_dependency(
        &mut app,
        json!({ "name": "nas-media", "address": "other.lan", "port": 2049 }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CONFLICT, "names are unique");

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/dependency-hosts/{id}"),
            Some(json!({ "name": "nas-media", "address": "10.0.20.9", "port": 2049 })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let updated = body_json(resp).await;
    assert_eq!(at(&updated, "/address"), "10.0.20.9");
    assert_eq!(at(&updated, "/port"), 2049);

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{id}/usage")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await, json!([]));

    let resp = oneshot(
        &mut app,
        delete_request(&format!("/api/dependency-hosts/{id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// How a dependency is woken - its machine's settings, shared with a
/// repository host when they are one machine.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dependency_host_power() {
    let (pool, mut app) = authed_test_app().await;
    let id = create_dependency_id(&mut app, "nas-media", 445).await;
    let own_machine = machine_id_at(&mut app, &format!("/api/dependency-hosts/{id}")).await;
    let put = |path: String, body: Value| json_request("PUT", &path, Some(body));

    let resp = oneshot(
        &mut app,
        put(
            format!("/api/machines/{own_machine}/power"),
            json!({
                "wake_enabled": true,
                "wake_mac_address": null,
                "shutdown_after_backup": false
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "waking needs a MAC");
    let resp = oneshot(
        &mut app,
        put(
            format!("/api/machines/{own_machine}/power"),
            json!({
                "wake_enabled": true,
                "wake_mac_address": "AA:BB:CC:DD:EE:FF",
                "shutdown_after_backup": true
            }),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "a machine that is only a dependency is never shut down"
    );

    // The same machine as a repository host: that host's settings are the
    // ones a run uses, because they are now one machine.
    let repo_host_id = waking_repo_host(&pool, &mut app).await;
    let resp = oneshot(
        &mut app,
        put(
            format!("/api/dependency-hosts/{id}/machine"),
            json!({ "repo_host_id": repo_host_id }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(at(&body, "/repo_host/id"), repo_host_id);
    let shared_machine = machine_id_at(&mut app, &format!("/api/repo-hosts/{repo_host_id}")).await;
    assert_eq!(at(&body, "/machine_id"), shared_machine);
    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/machines/{shared_machine}")),
    )
    .await;
    let machine = body_json(resp).await;
    assert_eq!(at(&machine, "/power/wake_mac_address"), "11:22:33:44:55:66");
    assert_eq!(at(&machine, "/power/wake_timeout_seconds"), 240);
    assert_eq!(at(&machine, "/roles/dependencies/0/id"), id);

    let resp = oneshot(
        &mut app,
        put(
            format!("/api/dependency-hosts/{id}/machine"),
            json!({ "repo_host_id": 999_999 }),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "unknown repository host"
    );
}

/// When a dependency is waited for: its machine's settings, which a Check now
/// answers; moved back onto a machine of its own, it starts from the
/// defaults.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dependency_host_availability() {
    let (pool, mut app) = authed_test_app().await;
    let id = create_dependency_id(&mut app, "nas-media", 445).await;
    let put = |path: String, body: Value| json_request("PUT", &path, Some(body));
    let repo_host_id = waking_repo_host(&pool, &mut app).await;
    let resp = oneshot(
        &mut app,
        put(
            format!("/api/dependency-hosts/{id}/machine"),
            json!({ "repo_host_id": repo_host_id }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let shared_machine = machine_id_at(&mut app, &format!("/api/repo-hosts/{repo_host_id}")).await;

    let resp = oneshot(
        &mut app,
        put(
            format!("/api/machines/{shared_machine}/availability"),
            json!({
                "intermittent": true,
                "catch_up_recheck_minutes": 60,
                "catch_up_give_up_minutes": 30
            }),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "a window shorter than one re-check is refused"
    );
    let resp = oneshot(
        &mut app,
        put(
            format!("/api/machines/{shared_machine}/availability"),
            json!({
                "intermittent": true,
                "catch_up_recheck_minutes": 15,
                "catch_up_give_up_minutes": 1440
            }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let availability = body_json(resp).await;
    assert_eq!(at(&availability, "/availability/intermittent"), true);
    assert_eq!(at(&availability, "/waiting"), &json!([]));

    assert_availability_reads_back(&mut app, shared_machine, &availability).await;

    let resp = oneshot(
        &mut app,
        post_request_without_body(&format!("/api/machines/{shared_machine}/check")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        at(&body_json(resp).await, "/started"),
        0,
        "nothing was waiting"
    );

    // Back on a machine of its own, it starts from the defaults.
    let resp = oneshot(
        &mut app,
        put(
            format!("/api/dependency-hosts/{id}/machine"),
            json!({ "repo_host_id": null }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(at(&body, "/repo_host"), &Value::Null);
    assert_ne!(at(&body, "/machine_id"), shared_machine);
    assert_eq!(at(&body, "/intermittent"), false);
}

/// Testing a saved dependency asks its own address and port, and remembers
/// the answer - the list's badge and the run check read the same record.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_saved_dependency_test_records_the_answer() {
    let mut app = authed_app().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let resp = create_dependency(
        &mut app,
        json!({ "name": "files-01", "address": "127.0.0.1", "port": port }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let id = at(&body_json(resp).await, "/id").as_i64().unwrap();
    let test = || post_request_without_body(&format!("/api/dependency-hosts/{id}/test"));
    let last_check = |body: &Value| at(body, "/last_check_reachable").clone();

    let resp = oneshot(&mut app, test()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(at(&body, "/reachable"), true);
    assert_eq!(at(&body, "/address"), "127.0.0.1");
    assert_eq!(at(&body, "/port"), port);
    assert_eq!(at(&body, "/timeout_seconds"), 5);
    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{id}")),
    )
    .await;
    assert_eq!(last_check(&body_json(resp).await), json!(true));

    drop(listener);
    let resp = oneshot(&mut app, test()).await;
    assert_eq!(at(&body_json(resp).await, "/reachable"), false);
    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{id}")),
    )
    .await;
    assert_eq!(last_check(&body_json(resp).await), json!(false));

    let resp = oneshot(
        &mut app,
        post_request_without_body("/api/dependency-hosts/999999/test"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// Testing an address actually connects: a listening port answers, and the
/// answer is what comes back.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dependency_address_test_connects_to_the_port() {
    let mut app = authed_app().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let test = || {
        json_request(
            "POST",
            "/api/dependency-hosts/test",
            Some(json!({ "address": "127.0.0.1", "port": port })),
        )
    };

    let resp = oneshot(&mut app, test()).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(at(&body, "/reachable"), true);
    assert_eq!(at(&body, "/port"), port);
    // The UI quotes this in "did not answer within N seconds".
    assert_eq!(at(&body, "/timeout_seconds"), 5);

    drop(listener);
    let resp = oneshot(&mut app, test()).await;
    assert_eq!(at(&body_json(resp).await, "/reachable"), false);
}

/// A viewer who sees a schedule that needs a dependency can see it - the
/// schedule's own pane names it - but only an admin changes it, and wake
/// secrets stay hidden from a viewer.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dependency_hosts_are_read_only_and_redacted_for_a_viewer() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let id = create_dependency_id(&mut app, "nas-media", 445).await;
    let agent = server::db::insert_agent(&pool, "viewer-dep-agent", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "viewer-dep-repo").await;
    grant_repo_view(&pool, "integration-viewer", repo_id).await;
    let schedule_id = insert_test_schedule(&pool, agent.id, repo_id).await;
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}/dependencies"),
            Some(json!({ "dependencies": [{ "agent_id": agent.id, "dependency_host_id": id }] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let machine_id = machine_id_at(&mut app, &format!("/api/dependency-hosts/{id}")).await;
    let wake = json!({
        "wake_enabled": true,
        "wake_mac_address": "AA:BB:CC:DD:EE:FF",
        "shutdown_after_backup": false
    });
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/power"),
            Some(wake.clone()),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(&mut app, non_admin_get_request("/api/dependency-hosts")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let listed = body_json(resp).await;
    assert_eq!(at(&listed, "/0/name"), "nas-media");
    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/machines/{machine_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let machine = body_json(resp).await;
    assert_eq!(at(&machine, "/power/wake_mac_address"), &Value::Null);
    assert_eq!(at(&machine, "/power/wake_enabled"), true);
    assert_eq!(
        at(&machine, "/schedule_overrides"),
        &json!([]),
        "only an admin sees which schedules override a machine"
    );

    let resp = oneshot(
        &mut app,
        non_admin_delete_request(&format!("/api/dependency-hosts/{id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = oneshot(
        &mut app,
        non_admin_post_request_without_body(&format!("/api/dependency-hosts/{id}/test")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

#[cfg(test)]
fn non_admin_json_request(method: &str, uri: &str, body: &Value) -> Request<Body> {
    Request::builder()
        .uri(uri)
        .method(method)
        .header("content-type", "application/json")
        .header("cookie", format!("session={NON_ADMIN_SESSION_ID}"))
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap()
}

/// The Power & dependencies pane of a machine: which roles it plays and its
/// settings, changed by an admin only.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_machine_pane_names_its_roles_and_who_overrides_it() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let agent = server::db::insert_agent(&pool, "pane-agent", None, "hash", None, None)
        .await
        .unwrap();
    let agent_machine = machine_id_at(&mut app, "/api/agents/pane-agent").await;
    assert_eq!(agent_machine, agent.machine_id);

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/machines/{agent_machine}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let pane = body_json(resp).await;
    assert_eq!(at(&pane, "/roles/agent/hostname"), "pane-agent");
    assert_eq!(at(&pane, "/roles/repo_host"), &Value::Null);
    assert_eq!(at(&pane, "/can_shut_down"), true);
    assert_eq!(at(&pane, "/availability/intermittent"), false);
    assert_eq!(at(&pane, "/waiting"), &json!([]));

    // An agent is never asked, so its window need not hold a re-check.
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/machines/{agent_machine}/availability"),
            Some(json!({
                "intermittent": true,
                "catch_up_recheck_minutes": 60,
                "catch_up_give_up_minutes": 30
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        &mut app,
        non_admin_json_request(
            "PUT",
            &format!("/api/machines/{agent_machine}/power"),
            &json!({ "wake_enabled": false, "shutdown_after_backup": false }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = oneshot(
        &mut app,
        non_admin_post_request_without_body(&format!("/api/machines/{agent_machine}/check")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// An agent marked as not always online lists the runs waiting for it on its
/// machine; Check now answers whether it is connected; marking it as always
/// online again drops those waits.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_intermittent_agents_machine_lists_its_waits_until_marked_always_online() {
    let (pool, mut app) = authed_test_app().await;
    let agent = server::db::insert_agent(&pool, "laptop-01", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "laptop-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent.id, repo_id).await;
    let machine_id = agent.machine_id;
    let availability = |intermittent: bool| {
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/availability"),
            Some(json!({
                "intermittent": intermittent,
                "catch_up_recheck_minutes": 15,
                "catch_up_give_up_minutes": 1440
            })),
        )
    };
    let resp = oneshot(&mut app, availability(true)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let pending_for = Timestamp::now();
    server::db::catch_up::mark_catch_up_pending(&pool, schedule_id, agent.id, pending_for)
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/machines/{machine_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let pane = body_json(resp).await;
    assert_eq!(at(&pane, "/waiting").as_array().unwrap().len(), 1);
    assert_eq!(at(&pane, "/waiting/0/role"), "agent");
    assert_eq!(at(&pane, "/waiting/0/schedule_id"), schedule_id);
    assert_eq!(at(&pane, "/waiting/0/hostname"), "laptop-01");
    assert_eq!(at(&pane, "/waiting/0/repo_id"), &Value::Null);
    assert_ne!(
        at(&pane, "/waiting/0/give_up_at"),
        &Value::Null,
        "it is given up on a day after the miss"
    );

    let resp = oneshot(
        &mut app,
        post_request_without_body(&format!("/api/machines/{machine_id}/check")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let check = body_json(resp).await;
    assert_eq!(
        at(&check, "/reachable"),
        false,
        "the agent is not connected"
    );
    assert_eq!(at(&check, "/started"), 0);

    let resp = oneshot(&mut app, availability(false)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let pane = body_json(resp).await;
    assert_eq!(at(&pane, "/availability/intermittent"), false);
    assert_eq!(at(&pane, "/waiting"), &json!([]));
    assert!(
        server::db::catch_up::list_agent_catch_up_waits(&pool, agent.id)
            .await
            .unwrap()
            .is_empty(),
        "the miss recorded while it was marked must not run later"
    );
}

/// Check now on a repository host nothing is waiting for still asks it, so
/// the button answers the question it is labelled with, and the answer is
/// remembered on the machine.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_checking_a_repo_host_nothing_waits_for_asks_it_anyway() {
    let (pool, mut app) = authed_test_app().await;
    let repo_id = insert_test_repo(&pool, "check-now-repo").await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    // A port bound and then released refuses the connection at once.
    let closed_port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    server::db::repo_hosts::update_repo_host_address(
        &pool,
        repo_host_id,
        "127.0.0.1",
        i32::from(closed_port),
    )
    .await
    .unwrap();
    let machine_id = machine_id_at(&mut app, &format!("/api/repo-hosts/{repo_host_id}")).await;

    let resp = oneshot(
        &mut app,
        post_request_without_body(&format!("/api/machines/{machine_id}/check")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let check = body_json(resp).await;
    assert_eq!(at(&check, "/reachable"), false);
    assert_eq!(at(&check, "/started"), 0);

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/machines/{machine_id}")),
    )
    .await;
    let pane = body_json(resp).await;
    assert_eq!(at(&pane, "/last_check_reachable"), false);
    assert_ne!(at(&pane, "/last_checked_at"), &Value::Null);
}

/// Marking a repository host's machine as always online drops the runs
/// waiting on it: a machine with no agent on it has only its repositories'
/// and dependencies' waits to clear.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_repo_hosts_machine_marked_always_online_drops_its_waits() {
    let (pool, mut app) = authed_test_app().await;
    let agent = server::db::insert_agent(&pool, "nas-writer", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "nas-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent.id, repo_id).await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    let machine_id = machine_id_at(&mut app, &format!("/api/repo-hosts/{repo_host_id}")).await;
    let availability = |intermittent: bool| {
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/availability"),
            Some(json!({
                "intermittent": intermittent,
                "catch_up_recheck_minutes": 15,
                "catch_up_give_up_minutes": 0
            })),
        )
    };
    let resp = oneshot(&mut app, availability(true)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    server::db::catch_up::mark_repo_catch_up_pending(
        &pool,
        schedule_id,
        repo_id,
        Timestamp::now(),
        None,
    )
    .await
    .unwrap();
    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/machines/{machine_id}")),
    )
    .await;
    let pane = body_json(resp).await;
    assert_eq!(at(&pane, "/waiting/0/role"), "repo_host");

    let resp = oneshot(&mut app, availability(false)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let pane = body_json(resp).await;
    assert_eq!(at(&pane, "/availability/intermittent"), false);
    assert_eq!(at(&pane, "/waiting"), &json!([]));
}

/// A dependency on the same machine as a schedule's repository host is one
/// machine of the schedule, with both roles; every dependency the host needs
/// is listed on the schedule as inherited from that one host, and its usage
/// names the host as why.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_repo_host_that_is_also_a_dependency_is_one_machine_of_the_schedule() {
    let (pool, mut app) = authed_test_app().await;
    let agent = server::db::insert_agent(&pool, "both-roles-agent", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "both-roles-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent.id, repo_id).await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    let repo_machine = machine_id_at(&mut app, &format!("/api/repo-hosts/{repo_host_id}")).await;
    let share = create_dependency_id(&mut app, "nas-smb", 445).await;
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/dependency-hosts/{share}/machine"),
            Some(json!({ "repo_host_id": repo_host_id })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let switch = create_dependency_id(&mut app, "nas-power-switch", 80).await;
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/repo-hosts/{repo_host_id}/dependencies"),
            Some(json!({ "dependency_host_ids": [share, switch] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/schedules/{schedule_id}/machines")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let machines = body_json(resp).await;
    assert_eq!(at(&machines, "/machines").as_array().unwrap().len(), 3);
    assert_eq!(at(&machines, "/machines/1/machine_id"), repo_machine);
    assert_eq!(
        at(&machines, "/machines/1/roles"),
        &json!(["repo_host", "dependency"])
    );
    assert_eq!(at(&machines, "/machines/2/roles"), &json!(["dependency"]));

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/schedules/{schedule_id}/dependencies")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let dependencies = at(&body, "/dependencies").as_array().unwrap();
    assert_eq!(dependencies.len(), 2);
    for dependency in dependencies {
        assert_eq!(at(dependency, "/source"), "repo_host");
        assert_eq!(at(dependency, "/repo_host/id"), repo_host_id);
    }

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{switch}/usage")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let usage = body_json(resp).await;
    assert_eq!(at(&usage, "/0/schedule_id"), schedule_id);
    assert_eq!(at(&usage, "/0/hostname"), "both-roles-agent");
    assert_eq!(at(&usage, "/0/source"), "repo_host");
}

/// A schedule's own choice for each machine it needs: refused for a machine it
/// does not need, twice for one machine, or to wait for an agent; once set,
/// the machine names the schedule among those that override it. The viewer
/// may read the repository, which is what lets them see its host's machine.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_schedule_machine_choices_are_validated_and_listed_on_the_machine() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let agent = server::db::insert_agent(&pool, "choice-agent", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "choice-repo").await;
    grant_repo_view(&pool, "integration-viewer", repo_id).await;
    let schedule_id = insert_test_schedule(&pool, agent.id, repo_id).await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    let agent_machine = agent.machine_id;
    let repo_machine = machine_id_at(&mut app, &format!("/api/repo-hosts/{repo_host_id}")).await;

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/schedules/{schedule_id}/machines")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let machines = body_json(resp).await;
    assert_eq!(at(&machines, "/machines/0/machine_id"), agent_machine);
    assert_eq!(at(&machines, "/machines/0/roles"), &json!(["agent"]));
    assert_eq!(at(&machines, "/machines/0/can_wait"), false);
    assert_eq!(at(&machines, "/machines/1/machine_id"), repo_machine);
    assert_eq!(at(&machines, "/machines/1/roles"), &json!(["repo_host"]));
    assert_eq!(at(&machines, "/machines/1/can_wait"), true);
    assert_eq!(at(&machines, "/machines/1/mode"), &Value::Null);

    let set = |machines: Value| {
        json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}/machines"),
            Some(json!({ "machines": machines })),
        )
    };
    for (choices, why) in [
        (
            json!([{ "machine_id": agent_machine, "mode": "wait" }]),
            "an agent cannot be waited for",
        ),
        (
            json!([{ "machine_id": 999_999, "mode": "wake" }]),
            "only a machine the schedule needs",
        ),
        (
            json!([
                { "machine_id": repo_machine, "mode": "wait" },
                { "machine_id": repo_machine, "mode": "wake" }
            ]),
            "one choice per machine",
        ),
    ] {
        let resp = oneshot(&mut app, set(choices)).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{why}");
    }
    let resp = oneshot(
        &mut app,
        set(json!([
            { "machine_id": repo_machine, "mode": "wait" },
            { "machine_id": agent_machine, "mode": "no_wake" }
        ])),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let machines = body_json(resp).await;
    assert_eq!(at(&machines, "/machines/0/mode"), "no_wake");
    assert_eq!(at(&machines, "/machines/1/mode"), "wait");

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/machines/{repo_machine}")),
    )
    .await;
    let pane = body_json(resp).await;
    assert_eq!(at(&pane, "/schedule_overrides/0/schedule_id"), schedule_id);
    assert_eq!(at(&pane, "/schedule_overrides/0/mode"), "wait");
    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/machines/{repo_machine}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        at(&body_json(resp).await, "/schedule_overrides"),
        &json!([])
    );
}

/// A repository host's dependencies are set on the host, need no admin to
/// read on the schedule, and show there as inherited from the host.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_repo_host_dependencies_show_on_its_schedules() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let agent = server::db::insert_agent(&pool, "deps-agent", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "deps-repo").await;
    grant_repo_view(&pool, "integration-viewer", repo_id).await;
    let schedule_id = insert_test_schedule(&pool, agent.id, repo_id).await;
    let repo_host_id = repo_host_id_of(&pool, repo_id).await;
    let switch = create_dependency_id(&mut app, "nas-power-switch", 80).await;
    let uri = format!("/api/repo-hosts/{repo_host_id}/dependencies");

    let resp = oneshot(&mut app, get_request(&uri)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        at(&body_json(resp).await, "/dependency_host_ids"),
        &json!([])
    );
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &uri,
            Some(json!({ "dependency_host_ids": [999_999] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "unknown dependency");
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &uri,
            Some(json!({ "dependency_host_ids": [switch] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        at(&body_json(resp).await, "/dependency_host_ids"),
        &json!([switch])
    );
    let resp = oneshot(&mut app, non_admin_get_request(&uri)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/schedules/{schedule_id}/dependencies")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        at(&body, "/dependencies/0/dependency_name"),
        "nas-power-switch"
    );
    assert_eq!(at(&body, "/dependencies/0/source"), "repo_host");
    assert_eq!(at(&body, "/dependencies/0/repo_host/id"), repo_host_id);

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/schedules/{schedule_id}/machines")),
    )
    .await;
    let machines = body_json(resp).await;
    assert_eq!(
        at(&machines, "/machines/2/roles"),
        &json!(["dependency"]),
        "the host's dependency is a machine the schedule needs"
    );
}

/// A schedule sets dependencies per target agent, an agent's defaults add to
/// them, and the schedule's view lists the inherited ones as such.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_schedule_and_agent_dependencies_round_trip() {
    let (pool, mut app) = authed_test_app().await;

    let agent = server::db::insert_agent(&pool, "media-store-01", None, "hash", None, None)
        .await
        .unwrap();
    let stranger = server::db::insert_agent(&pool, "not-a-target", None, "hash", None, None)
        .await
        .unwrap();
    let repo_id = insert_test_repo(&pool, "dependency-schedule-repo").await;
    let schedule_id = insert_test_schedule(&pool, agent.id, repo_id).await;
    let nas = create_dependency_id(&mut app, "nas-media", 445).await;
    let files = create_dependency_id(&mut app, "files-01", 2049).await;
    let set_schedule = |pairs: Value| {
        json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}/dependencies"),
            Some(json!({ "dependencies": pairs })),
        )
    };

    let resp = oneshot(
        &mut app,
        set_schedule(json!([{ "agent_id": stranger.id, "dependency_host_id": nas }])),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "only a target of the schedule can need something for it"
    );
    let resp = oneshot(
        &mut app,
        set_schedule(json!([
            { "agent_id": agent.id, "dependency_host_id": nas },
            { "agent_id": agent.id, "dependency_host_id": files }
        ])),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/agents/media-store-01/dependencies",
            Some(json!({ "dependency_host_ids": [nas] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        at(&body_json(resp).await, "/dependency_host_ids"),
        &json!([nas])
    );

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/schedules/{schedule_id}/dependencies")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(at(&body, "/dependencies").as_array().unwrap().len(), 2);
    assert_eq!(at(&body, "/dependencies/0/dependency_name"), "files-01");
    assert_eq!(at(&body, "/dependencies/0/source"), "schedule");
    assert_eq!(at(&body, "/dependencies/1/dependency_name"), "nas-media");
    assert_eq!(
        at(&body, "/dependencies/1/source"),
        "agent_default",
        "required by the defaults, so it cannot be removed on the schedule"
    );
    assert_eq!(at(&body, "/waiting"), &json!([]));

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{nas}/usage")),
    )
    .await;
    let usage = body_json(resp).await;
    assert_eq!(at(&usage, "/0/hostname"), "media-store-01");
    assert_eq!(at(&usage, "/0/source"), "schedule");

    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{nas}")),
    )
    .await;
    let card = body_json(resp).await;
    assert_eq!(at(&card, "/schedule_count"), 1);
    assert_eq!(at(&card, "/agent_default_count"), 1);
}

/// Two agents, each backed up by a schedule into its own repository, and the
/// dependencies an admin set up around them - for the tests of who sees
/// which.
#[cfg(test)]
struct ScopedDependencies {
    seen_schedule: i64,
    seen_agent: i64,
    hidden_agent: i64,
    /// Set on the seen schedule for the seen agent.
    seen: i64,
    /// Required by the seen agent's backup defaults.
    seen_default: i64,
    /// Set on the hidden schedule only.
    hidden: i64,
    /// Set on both schedules.
    shared: i64,
    /// Needed by nothing.
    unused: i64,
    /// On the machine of a repository host the viewer reads nothing on, and
    /// set on the seen schedule.
    on_hidden_host: i64,
}

/// Sets up [`ScopedDependencies`], with the non-admin viewer granted
/// `can_view` on the seen schedule's repository only.
#[cfg(test)]
async fn scoped_dependencies(pool: &PgPool, app: &mut Router) -> ScopedDependencies {
    let seen_agent = server::db::insert_agent(pool, "scope-seen-01", None, "hash", None, None)
        .await
        .unwrap();
    let hidden_agent = server::db::insert_agent(pool, "scope-hidden-01", None, "hash", None, None)
        .await
        .unwrap();
    let seen_repo = insert_test_repo(pool, "scope-seen-repo").await;
    let hidden_repo = insert_test_repo(pool, "scope-hidden-repo").await;
    grant_repo_view(pool, "integration-viewer", seen_repo).await;
    let seen_schedule = insert_test_schedule(pool, seen_agent.id, seen_repo).await;
    let hidden_schedule = insert_test_schedule(pool, hidden_agent.id, hidden_repo).await;
    let hidden_host: i64 = sqlx::query_scalar(
        "INSERT INTO repo_hosts (ssh_host, ssh_port) VALUES ('scope-hidden-store.lan', 22) \
         RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();

    let seen = create_dependency_id(app, "scope-seen", 445).await;
    let seen_default = create_dependency_id(app, "scope-seen-default", 445).await;
    let hidden = create_dependency_id(app, "scope-hidden", 445).await;
    let shared = create_dependency_id(app, "scope-shared", 445).await;
    let unused = create_dependency_id(app, "scope-unused", 445).await;
    let resp = create_dependency(
        app,
        json!({
            "name": "scope-on-hidden-host",
            "address": "scope-on-hidden-host.lan",
            "port": 445,
            "repo_host_id": hidden_host
        }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let on_hidden_host = at(&body_json(resp).await, "/id").as_i64().unwrap();

    let set = |schedule_id: i64, pairs: Value| {
        json_request(
            "PUT",
            &format!("/api/schedules/{schedule_id}/dependencies"),
            Some(json!({ "dependencies": pairs })),
        )
    };
    let resp = oneshot(
        app,
        set(
            seen_schedule,
            json!([
                { "agent_id": seen_agent.id, "dependency_host_id": seen },
                { "agent_id": seen_agent.id, "dependency_host_id": shared },
                { "agent_id": seen_agent.id, "dependency_host_id": on_hidden_host }
            ]),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        app,
        set(
            hidden_schedule,
            json!([
                { "agent_id": hidden_agent.id, "dependency_host_id": hidden },
                { "agent_id": hidden_agent.id, "dependency_host_id": shared }
            ]),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        app,
        json_request(
            "PUT",
            "/api/agents/scope-seen-01/dependencies",
            Some(json!({ "dependency_host_ids": [seen_default] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        app,
        json_request(
            "PUT",
            "/api/agents/scope-hidden-01/dependencies",
            Some(json!({ "dependency_host_ids": [shared] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    ScopedDependencies {
        seen_schedule,
        seen_agent: seen_agent.id,
        hidden_agent: hidden_agent.id,
        seen,
        seen_default,
        hidden,
        shared,
        unused,
        on_hidden_host,
    }
}

#[cfg(test)]
fn names_of(list: &Value) -> Vec<&str> {
    list.as_array()
        .unwrap()
        .iter()
        .map(|host| at(host, "/name").as_str().unwrap())
        .collect()
}

/// A user who is not an admin lists, reads and counts only the dependencies
/// the schedules and agents they see need; any other reads as not found,
/// directly or through its machine. An admin still sees every one.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dependency_hosts_are_scoped_to_what_the_caller_sees() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_dependencies(&pool, &mut app).await;

    let resp = oneshot(&mut app, non_admin_get_request("/api/dependency-hosts")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let listed = body_json(resp).await;
    assert_eq!(
        names_of(&listed),
        [
            "scope-on-hidden-host",
            "scope-seen",
            "scope-seen-default",
            "scope-shared"
        ],
        "only what the viewer's schedule and agent need"
    );
    let shared = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|host| at(host, "/id") == fx.shared)
        .unwrap();
    assert_eq!(
        at(shared, "/schedule_count"),
        1,
        "the hidden schedule is not counted"
    );
    assert_eq!(
        at(shared, "/agent_default_count"),
        0,
        "the hidden agent's defaults are not counted"
    );
    let on_hidden_host = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|host| at(host, "/id") == fx.on_hidden_host)
        .unwrap();
    assert_eq!(
        at(on_hidden_host, "/repo_host"),
        &Value::Null,
        "a repository host the viewer reads nothing on is not named"
    );

    let resp = oneshot(&mut app, get_request("/api/dependency-hosts")).await;
    let listed = body_json(resp).await;
    assert_eq!(
        names_of(&listed),
        [
            "scope-hidden",
            "scope-on-hidden-host",
            "scope-seen",
            "scope-seen-default",
            "scope-shared",
            "scope-unused"
        ],
        "an admin sees every dependency"
    );
    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{}", fx.shared)),
    )
    .await;
    let card = body_json(resp).await;
    assert_eq!(at(&card, "/schedule_count"), 2);
    assert_eq!(at(&card, "/agent_default_count"), 1);
    let resp = oneshot(
        &mut app,
        get_request(&format!("/api/dependency-hosts/{}", fx.on_hidden_host)),
    )
    .await;
    assert_eq!(
        at(&body_json(resp).await, "/repo_host/ssh_host"),
        "scope-hidden-store.lan"
    );
}

/// A dependency a user who is not an admin may not see reads as not found,
/// on its own, through its usage and through its machine, while one they see
/// reads as it is - with only the schedules and agents they see.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_dependency_hosts_the_caller_does_not_see_read_as_not_found() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_dependencies(&pool, &mut app).await;

    for id in [fx.hidden, fx.unused] {
        for uri in [
            format!("/api/dependency-hosts/{id}"),
            format!("/api/dependency-hosts/{id}/usage"),
        ] {
            let resp = oneshot(&mut app, non_admin_get_request(&uri)).await;
            assert_eq!(
                resp.status(),
                StatusCode::NOT_FOUND,
                "{uri} reads as not found"
            );
        }
        let machine_id = machine_id_at(&mut app, &format!("/api/dependency-hosts/{id}")).await;
        let resp = oneshot(
            &mut app,
            non_admin_get_request(&format!("/api/machines/{machine_id}")),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "a machine that is only a hidden dependency reads as not found"
        );
    }
    let resp = oneshot(
        &mut app,
        non_admin_get_request("/api/dependency-hosts/999999"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    for id in [fx.seen, fx.seen_default] {
        let resp = oneshot(
            &mut app,
            non_admin_get_request(&format!("/api/dependency-hosts/{id}")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
    }
    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/dependency-hosts/{}/usage", fx.shared)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let usage = body_json(resp).await;
    assert_eq!(usage.as_array().unwrap().len(), 1);
    assert_eq!(at(&usage, "/0/agent_id"), fx.seen_agent);
    let machine_id = machine_id_at(&mut app, &format!("/api/dependency-hosts/{}", fx.seen)).await;
    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/machines/{machine_id}")),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        at(&body_json(resp).await, "/roles/dependencies/0/name"),
        "scope-seen"
    );

    let resp = oneshot(
        &mut app,
        non_admin_get_request(&format!("/api/schedules/{}/dependencies", fx.seen_schedule)),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    let on_host = at(&body, "/dependencies")
        .as_array()
        .unwrap()
        .iter()
        .find(|d| at(d, "/dependency_host_id") == fx.on_hidden_host)
        .unwrap();
    assert_eq!(at(on_host, "/source"), "schedule");
}

/// [`ScopedDependencies`] with an admin's wake and shut-down set on the
/// machine `on_hidden_host` shares with the repository host the viewer reads
/// nothing on. Returns the app, the fixture and that machine's id.
#[cfg(test)]
async fn shut_down_machine_of_dependency_on_hidden_host() -> (Router, ScopedDependencies, i64) {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_dependencies(&pool, &mut app).await;
    let machine_id = machine_id_at(
        &mut app,
        &format!("/api/dependency-hosts/{}", fx.on_hidden_host),
    )
    .await;
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/machines/{machine_id}/power"),
            Some(json!({
                "wake_enabled": true,
                "wake_mac_address": "AA:BB:CC:DD:EE:FF",
                "shutdown_after_backup": true
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    (app, fx, machine_id)
}

/// A machine that is a dependency the viewer sees and a repository host they
/// read nothing on shows the viewer only the dependency, and neither that the
/// machine can be shut down nor that it is - either would name the hidden
/// repository host. An admin still sees both.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_machine_hides_the_shut_down_of_a_role_the_caller_does_not_see() {
    let (mut app, _, machine_id) = shut_down_machine_of_dependency_on_hidden_host().await;
    let uri = format!("/api/machines/{machine_id}");

    let resp = oneshot(&mut app, non_admin_get_request(&uri)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let machine = body_json(resp).await;
    assert_eq!(at(&machine, "/roles/repo_host"), &Value::Null);
    assert_eq!(
        names_of(at(&machine, "/roles/dependencies")),
        ["scope-on-hidden-host"]
    );
    assert_eq!(
        at(&machine, "/can_shut_down"),
        false,
        "only the hidden repository host lets it be shut down"
    );
    assert_eq!(at(&machine, "/power/shutdown_after_backup"), false);

    let machine = get_json(&mut app, &uri).await;
    assert_eq!(
        at(&machine, "/roles/repo_host/ssh_host"),
        "scope-hidden-store.lan"
    );
    assert_eq!(at(&machine, "/can_shut_down"), true);
    assert_eq!(at(&machine, "/power/shutdown_after_backup"), true);
}

/// A schedule's machine whose only role there is a dependency, and whose
/// other role is a repository host the viewer reads nothing on, does not show
/// the viewer that it is shut down after backup - that would name the hidden
/// host. An admin still sees it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_schedule_machines_hide_the_shut_down_of_a_role_the_caller_does_not_see() {
    let (mut app, fx, machine_id) = shut_down_machine_of_dependency_on_hidden_host().await;
    let uri = format!("/api/schedules/{}/machines", fx.seen_schedule);
    let shut_down_of = |body: &Value| {
        at(body, "/machines")
            .as_array()
            .unwrap()
            .iter()
            .find(|m| at(m, "/machine_id") == machine_id)
            .map(|m| at(m, "/power/shutdown_after_backup").clone())
            .unwrap()
    };

    let resp = oneshot(&mut app, non_admin_get_request(&uri)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        shut_down_of(&body_json(resp).await),
        false,
        "only the hidden repository host lets it be shut down"
    );
    assert_eq!(shut_down_of(&get_json(&mut app, &uri).await), true);
}

/// Two agents backing up into two repositories on two repository hosts, the
/// non-admin viewer granted `can_view` on the first repository only.
#[cfg(test)]
struct ScopedMachines {
    seen_schedule: i64,
    seen_agent_machine: i64,
    seen_repo_machine: i64,
    other_agent: i64,
    other_agent_machine: i64,
    other_repo: i64,
    other_repo_machine: i64,
}

#[cfg(test)]
async fn scoped_machines(pool: &PgPool, app: &mut Router) -> ScopedMachines {
    let seen_agent = server::db::insert_agent(pool, "mscope-seen", None, "hash", None, None)
        .await
        .unwrap();
    let other_agent = server::db::insert_agent(pool, "mscope-other", None, "hash", None, None)
        .await
        .unwrap();
    let seen_repo = insert_test_repo(pool, "mscope-seen-repo").await;
    let other_repo = insert_test_repo(pool, "mscope-other-repo").await;
    let other_host: i64 = sqlx::query_scalar(
        "INSERT INTO repo_hosts (ssh_host, ssh_port) VALUES ('mscope-other-store.lan', 22) \
         RETURNING id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE repos SET repo_host_id = $2 WHERE id = $1")
        .bind(other_repo)
        .bind(other_host)
        .execute(pool)
        .await
        .unwrap();
    grant_repo_view(pool, "integration-viewer", seen_repo).await;
    let seen_schedule = insert_test_schedule(pool, seen_agent.id, seen_repo).await;
    insert_test_schedule(pool, other_agent.id, other_repo).await;
    let seen_host = repo_host_id_of(pool, seen_repo).await;
    ScopedMachines {
        seen_schedule,
        seen_agent_machine: seen_agent.machine_id,
        seen_repo_machine: machine_id_at(app, &format!("/api/repo-hosts/{seen_host}")).await,
        other_agent: other_agent.id,
        other_agent_machine: other_agent.machine_id,
        other_repo,
        other_repo_machine: machine_id_at(app, &format!("/api/repo-hosts/{other_host}")).await,
    }
}

/// Makes the seen schedule also run on the other agent, hidden from everyone
/// but an admin, and copy into the other repository, and lets the viewer edit
/// it.
#[cfg(test)]
async fn widen_seen_schedule(pool: &PgPool, fx: &ScopedMachines) {
    add_schedule_target(pool, fx.seen_schedule, fx.other_agent).await;
    hide_agent(pool, fx.other_agent).await;
    add_optional_schedule_copy(pool, fx.seen_schedule, fx.other_repo).await;
    let_viewer_modify_granted_schedules(pool).await;
}

/// Hides `agent_id` from everyone but an admin.
#[cfg(test)]
async fn hide_agent(pool: &PgPool, agent_id: i64) {
    sqlx::query("UPDATE agents SET is_hidden = true WHERE id = $1")
        .bind(agent_id)
        .execute(pool)
        .await
        .unwrap();
}

/// Lets `integration-viewer` change the schedules of every repository it has
/// already been granted, and takes its `can_view` there away: a grant of its
/// own, which editing a schedule does not need.
#[cfg(test)]
async fn let_viewer_only_modify_granted_schedules(pool: &PgPool) {
    sqlx::query(
        "UPDATE repo_permissions SET can_view = false, can_modify_schedules = true WHERE user_id \
         = $1",
    )
    .bind(viewer_user_id(pool).await)
    .execute(pool)
    .await
    .unwrap();
}

/// Lets `integration-viewer` change the schedules of every repository it has
/// already been granted.
#[cfg(test)]
async fn let_viewer_modify_granted_schedules(pool: &PgPool) {
    sqlx::query("UPDATE repo_permissions SET can_modify_schedules = true WHERE user_id = $1")
        .bind(viewer_user_id(pool).await)
        .execute(pool)
        .await
        .unwrap();
}

/// A user who is not an admin reads the machine of an agent they see and of
/// a repository host they read a repository on; any other machine reads as
/// not found. An admin reads every one.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_machines_are_scoped_to_what_the_caller_sees() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_machines(&pool, &mut app).await;

    for (machine_id, role) in [
        (fx.seen_agent_machine, "/roles/agent/hostname"),
        (fx.seen_repo_machine, "/roles/repo_host/ssh_host"),
    ] {
        let resp = oneshot(
            &mut app,
            non_admin_get_request(&format!("/api/machines/{machine_id}")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(at(&body_json(resp).await, role).is_string());
    }
    for machine_id in [fx.other_agent_machine, fx.other_repo_machine] {
        let uri = format!("/api/machines/{machine_id}");
        let resp = oneshot(&mut app, non_admin_get_request(&uri)).await;
        assert_eq!(
            resp.status(),
            StatusCode::NOT_FOUND,
            "{uri} reads as not found"
        );
        let resp = oneshot(&mut app, get_request(&uri)).await;
        assert_eq!(resp.status(), StatusCode::OK, "an admin reads {uri}");
    }
}

/// A schedule's machines leave out those of the agents and repositories the
/// caller does not see, and a schedule editor's choices leave the schedule's
/// choices for those machines as they are.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_schedule_machines_leave_out_what_the_caller_does_not_see() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_machines(&pool, &mut app).await;
    widen_seen_schedule(&pool, &fx).await;
    let uri = format!("/api/schedules/{}/machines", fx.seen_schedule);
    let machine_ids = |body: &Value| -> Vec<i64> {
        at(body, "/machines")
            .as_array()
            .unwrap()
            .iter()
            .map(|m| at(m, "/machine_id").as_i64().unwrap())
            .collect()
    };

    let resp = oneshot(&mut app, get_request(&uri)).await;
    let all = machine_ids(&body_json(resp).await);
    assert!(all.contains(&fx.other_agent_machine) && all.contains(&fx.other_repo_machine));
    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &uri,
            Some(json!({ "machines": [{ "machine_id": fx.other_repo_machine, "mode": "wait" }] })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(&mut app, non_admin_get_request(&uri)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        machine_ids(&body_json(resp).await),
        [fx.seen_agent_machine, fx.seen_repo_machine],
        "only the machines of what the viewer sees"
    );
    let resp = oneshot(
        &mut app,
        non_admin_json_request(
            "PUT",
            &uri,
            &json!({ "machines": [{ "machine_id": fx.other_repo_machine, "mode": "wake" }] }),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "a machine the editor does not see is not one they can choose for"
    );
    let resp = oneshot(
        &mut app,
        non_admin_json_request(
            "PUT",
            &uri,
            &json!({ "machines": [{ "machine_id": fx.seen_repo_machine, "mode": "no_wake" }] }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(&mut app, get_request(&uri)).await;
    let body = body_json(resp).await;
    let mode_of = |machine_id: i64| {
        at(&body, "/machines")
            .as_array()
            .unwrap()
            .iter()
            .find(|m| at(m, "/machine_id") == machine_id)
            .map(|m| at(m, "/mode").clone())
            .unwrap()
    };
    assert_eq!(mode_of(fx.seen_repo_machine), "no_wake");
    assert_eq!(
        mode_of(fx.other_repo_machine),
        "wait",
        "the admin's choice for a machine the editor does not see stays"
    );
}

/// A user who may edit a schedule but is not an admin can make it need only
/// a dependency they see - one they do not see is refused exactly like one
/// that does not exist - and keeps what it sets for an agent they do not see.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_schedule_dependencies_only_take_what_the_editor_sees() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_dependencies(&pool, &mut app).await;
    let_viewer_modify_granted_schedules(&pool).await;
    // The hidden agent is a target of the seen schedule too, but hidden from
    // everyone but an admin, with a dependency of its own there.
    add_schedule_target(&pool, fx.seen_schedule, fx.hidden_agent).await;
    hide_agent(&pool, fx.hidden_agent).await;
    sqlx::query(
        "INSERT INTO schedule_dependencies (schedule_id, agent_id, dependency_host_id) VALUES \
         ($1, $2, $3)",
    )
    .bind(fx.seen_schedule)
    .bind(fx.hidden_agent)
    .bind(fx.hidden)
    .execute(&pool)
    .await
    .unwrap();
    let uri = format!("/api/schedules/{}/dependencies", fx.seen_schedule);
    let put = |pairs: Value| non_admin_json_request("PUT", &uri, &json!({ "dependencies": pairs }));

    let resp = oneshot(&mut app, non_admin_get_request(&uri)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert!(
        at(&body, "/dependencies")
            .as_array()
            .unwrap()
            .iter()
            .all(|d| at(d, "/agent_id") == fx.seen_agent),
        "the hidden agent's dependencies are not shown: {body}"
    );

    for refused in [fx.hidden, fx.unused, 999_999] {
        let resp = oneshot(
            &mut app,
            put(json!([{ "agent_id": fx.seen_agent, "dependency_host_id": refused }])),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        assert_eq!(at(&body_json(resp).await, "/error"), "unknown dependency");
    }
    let resp = oneshot(
        &mut app,
        put(json!([{ "agent_id": fx.hidden_agent, "dependency_host_id": fx.seen }])),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "an agent the editor does not see is not a target they can set"
    );

    let resp = oneshot(
        &mut app,
        put(json!([
            { "agent_id": fx.seen_agent, "dependency_host_id": fx.seen_default }
        ])),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let kept: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT agent_id, dependency_host_id FROM schedule_dependencies WHERE schedule_id = $1 \
         ORDER BY agent_id, dependency_host_id",
    )
    .bind(fx.seen_schedule)
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut expected = vec![
        (fx.seen_agent, fx.seen_default),
        (fx.hidden_agent, fx.hidden),
    ];
    expected.sort_unstable();
    assert_eq!(
        kept, expected,
        "the editor's choice replaces theirs, the hidden agent's stays"
    );
}

/// A user who may change a schedule without viewing its repository saves the
/// dependencies of the schedule's own agents, as they could before
/// dependencies were scoped to what a user sees; a hidden agent and a
/// dependency nothing they may edit needs stay out of reach.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_schedule_editor_without_view_saves_its_dependencies() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_dependencies(&pool, &mut app).await;
    let_viewer_only_modify_granted_schedules(&pool).await;
    add_schedule_target(&pool, fx.seen_schedule, fx.hidden_agent).await;
    hide_agent(&pool, fx.hidden_agent).await;
    let uri = format!("/api/schedules/{}/dependencies", fx.seen_schedule);
    let put = |pairs: Value| non_admin_json_request("PUT", &uri, &json!({ "dependencies": pairs }));

    let resp = oneshot(
        &mut app,
        put(json!([
            { "agent_id": fx.seen_agent, "dependency_host_id": fx.shared },
            { "agent_id": fx.seen_agent, "dependency_host_id": fx.seen_default }
        ])),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let kept: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT agent_id, dependency_host_id FROM schedule_dependencies WHERE schedule_id = $1 \
         ORDER BY dependency_host_id",
    )
    .bind(fx.seen_schedule)
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut expected = vec![(fx.seen_agent, fx.shared), (fx.seen_agent, fx.seen_default)];
    expected.sort_unstable_by_key(|pair| pair.1);
    assert_eq!(kept, expected);

    let resp = oneshot(
        &mut app,
        put(json!([{ "agent_id": fx.seen_agent, "dependency_host_id": fx.hidden }])),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert_eq!(at(&body_json(resp).await, "/error"), "unknown dependency");
    let resp = oneshot(
        &mut app,
        put(json!([{ "agent_id": fx.hidden_agent, "dependency_host_id": fx.seen }])),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "a hidden agent");
}

/// A user who may change a schedule without viewing its repository saves the
/// choices for the machines of the schedule's own agents and of the
/// repositories they may change schedules on; a hidden agent's machine and
/// that of a repository they hold no grant on stay out of reach.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_schedule_editor_without_view_saves_its_machines() {
    let pool = setup_pool().await;
    clean_tables(&pool).await;
    create_test_user_and_session(&pool).await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let fx = scoped_machines(&pool, &mut app).await;
    widen_seen_schedule(&pool, &fx).await;
    let_viewer_only_modify_granted_schedules(&pool).await;
    let uri = format!("/api/schedules/{}/machines", fx.seen_schedule);

    let resp = oneshot(
        &mut app,
        non_admin_json_request(
            "PUT",
            &uri,
            &json!({ "machines": [
                { "machine_id": fx.seen_agent_machine, "mode": "no_wake" },
                { "machine_id": fx.seen_repo_machine, "mode": "wait" }
            ] }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let saved: Vec<(i64, String)> = sqlx::query_as(
        "SELECT machine_id, mode FROM schedule_machine_wake WHERE schedule_id = $1 ORDER BY \
         machine_id",
    )
    .bind(fx.seen_schedule)
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut expected = vec![
        (fx.seen_agent_machine, "no_wake".to_owned()),
        (fx.seen_repo_machine, "wait".to_owned()),
    ];
    expected.sort_unstable();
    assert_eq!(saved, expected);

    for machine_id in [fx.other_agent_machine, fx.other_repo_machine] {
        let resp = oneshot(
            &mut app,
            non_admin_json_request(
                "PUT",
                &uri,
                &json!({ "machines": [{ "machine_id": machine_id, "mode": "wake" }] }),
            ),
        )
        .await;
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "machine {machine_id}"
        );
    }
}

/// Every create/update path caps its user-supplied strings, so an oversized
/// value is refused with a `400` naming the field instead of being stored
/// verbatim. The limits themselves are unit-tested next to each request type;
/// this checks the handlers actually apply them, through the full
/// request/response cycle and before anything is written.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_create_and_update_reject_over_length_strings_over_http() {
    let (pool, mut app) = authed_test_app().await;

    let repo_id = insert_test_repo(&pool, "max-len-repo").await;
    let agent_id = insert_test_agent(&pool, "max-len-host").await;

    let cases = over_length_cases(agent_id, repo_id)
        .into_iter()
        .chain(over_length_nested_cases(agent_id, repo_id))
        .map(|(method, uri, body, field)| (method, uri.to_owned(), body, field));
    assert_over_length_rejected(&mut app, cases).await;

    let stored_users: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE length(username) > 255")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored_users, 0,
        "an over-length username must not be stored"
    );
    let stored_repos: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM repos WHERE length(name) > 255")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(stored_repos, 0, "an over-length import must not be stored");
    let stored_schedules: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schedules")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        stored_schedules, 0,
        "a schedule refused for an over-length string must not be stored"
    );
    let stored_overrides: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM per_agent_commands) + (SELECT COUNT(*) FROM backup_sources)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored_overrides, 0,
        "no per-agent override of a refused schedule may be stored"
    );
    let stored_channels: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM notification_channels")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        stored_channels, 0,
        "an over-length channel config must not be stored"
    );
}

/// One request per guarded endpoint, each carrying a single string one past
/// its limit, with the field the `400` must name.
#[cfg(test)]
fn over_length_cases(
    agent_id: i64,
    repo_id: i64,
) -> Vec<(&'static str, &'static str, Value, &'static str)> {
    let name = "n".repeat(256);
    let hostname = "h".repeat(254);
    let text = "t".repeat(65_537);
    vec![
        (
            "POST",
            "/api/users",
            json!({ "username": name, "password": "correct-horse" }),
            "username",
        ),
        (
            "POST",
            "/api/agents",
            json!({ "hostname": hostname }),
            "hostname",
        ),
        (
            "PUT",
            "/api/agents/max-len-host",
            json!({ "display_name": name }),
            "display_name",
        ),
        (
            "POST",
            "/api/schedules",
            json!({
                "agent_ids": [agent_id],
                "repo_id": repo_id,
                "cron_expression": "0 2 * * *",
                "name": name,
            }),
            "name",
        ),
        (
            "POST",
            "/api/tunnels",
            json!({ "agent_id": agent_id, "ssh_host": hostname, "tunnel_port": 18_080 }),
            "ssh_host",
        ),
        (
            "PUT",
            "/api/excludes",
            json!({ "raw_text": text }),
            "raw_text",
        ),
        (
            "PUT",
            "/api/system/settings",
            json!({ "retention_days": 30, "timezone": name }),
            "timezone",
        ),
        (
            "POST",
            "/api/config/import",
            json!({
                "version": 1,
                "exported_at": "2026-01-01T00:00:00Z",
                "hosts": [],
                "schedules": [],
                "repos": [{
                    "name": name,
                    "repo_path": "/srv/borg/imported",
                    "ssh_user": "borg",
                    "ssh_host": "backup.example.com",
                    "ssh_port": 22,
                    "compression": "lz4",
                    "encryption": "repokey-blake2",
                    "enabled": true,
                    "sync_schedule": null,
                    "ssh_host_key": null,
                }],
            }),
            "repos[0].name",
        ),
    ]
}

/// Like [`over_length_cases`], for strings nested in a per-agent override or a
/// channel configuration. The schedule carries a valid per-agent override
/// ahead of the over-length one, which must not be stored either.
#[cfg(test)]
fn over_length_nested_cases(
    agent_id: i64,
    repo_id: i64,
) -> Vec<(&'static str, &'static str, Value, &'static str)> {
    let text = "t".repeat(65_537);
    vec![
        (
            "POST",
            "/api/schedules",
            json!({
                "agent_ids": [agent_id],
                "repo_id": repo_id,
                "cron_expression": "0 2 * * *",
                "name": "per-agent hooks",
                "enabled": false,
                "backup_sources_per_agent": [{ "agent_id": agent_id, "paths": ["/etc"] }],
                "commands_per_agent": [{
                    "agent_id": agent_id,
                    "pre_backup_commands": [{ "command": "true" }],
                    "post_backup_commands": [{ "command": text }],
                }],
            }),
            "commands_per_agent[0].post_backup_commands[0]",
        ),
        (
            "POST",
            "/api/notifications/channels",
            json!({
                "name": "ops webhook",
                "channel_type": "webhook",
                "config": { "url": format!("https://hooks.example.com/{}", "u".repeat(2048)) },
            }),
            "config.url",
        ),
    ]
}

/// Sends each `(method, uri, body, field)` request and asserts it is refused
/// with a `400` naming `field` as over its length limit.
#[cfg(test)]
async fn assert_over_length_rejected(
    app: &mut Router,
    cases: impl IntoIterator<Item = (&'static str, String, Value, &'static str)>,
) {
    for (method, uri, body, field) in cases {
        let resp = oneshot(app, json_request(method, &uri, Some(body))).await;
        let status = resp.status();
        let body = body_json(resp).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{method} {uri}: {body:?}");
        let error = body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            error.starts_with(&format!("{field} must be at most ")),
            "{method} {uri}: the rejection must name {field}: {body:?}"
        );
    }
}

/// The repo, agent, deploy, tag, token, group, tunnel and push-subscription
/// endpoints refuse an over-length string with a `400` naming it, before
/// anything is created or changed.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_more_endpoints_reject_over_length_strings_over_http() {
    let (pool, mut app) = authed_test_app().await;

    let agent_ids: Vec<i64> = sqlx::query_scalar(
        "INSERT INTO agents (hostname, agent_token_hash) VALUES ('max-len-host', 'hash'), \
         ('max-len-source', 'hash') RETURNING id",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let [target_id, source_id]: [i64; 2] = agent_ids.try_into().unwrap();
    let group_id: i64 =
        sqlx::query_scalar("INSERT INTO groups (name) VALUES ('max-len-group') RETURNING id")
            .fetch_one(&pool)
            .await
            .unwrap();
    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/tunnels",
            Some(json!({
                "agent_id": target_id,
                "ssh_host": "tunnel.example.com",
                "ssh_user": "backup",
                "tunnel_port": 18_081,
                "enabled": false,
            })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let tunnel_id = body_json(resp)
        .await
        .get("id")
        .and_then(Value::as_i64)
        .unwrap();

    let cases = more_over_length_cases(source_id)
        .into_iter()
        .chain(over_length_group_tunnel_push_cases(group_id, tunnel_id));
    assert_over_length_rejected(&mut app, cases).await;

    let created: i64 = sqlx::query_scalar(
        "SELECT (SELECT COUNT(*) FROM repos) + (SELECT COUNT(*) FROM agent_hostname_patterns) + \
         (SELECT COUNT(*) FROM tags) + (SELECT COUNT(*) FROM api_tokens) + (SELECT COUNT(*) FROM \
         push_subscriptions) + (SELECT COUNT(*) FROM groups WHERE id <> $1)",
    )
    .bind(group_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(created, 0, "no refused create may store a row");
    let agents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        agents, 2,
        "a refused merge must leave its source agent in place"
    );
    let (group_name, group_description): (String, Option<String>) =
        sqlx::query_as("SELECT name, description FROM groups WHERE id = $1")
            .bind(group_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (group_name.as_str(), group_description),
        ("max-len-group", None),
        "a refused group update must not change the group"
    );
    let (ssh_host, ssh_user): (String, String) =
        sqlx::query_as("SELECT ssh_host, ssh_user FROM ssh_tunnels WHERE id = $1")
            .bind(tunnel_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        (ssh_host.as_str(), ssh_user.as_str()),
        ("tunnel.example.com", "backup"),
        "a refused tunnel update must not change the tunnel"
    );
}

/// Like [`over_length_cases`], for the repo, agent, deploy, tag
/// and token endpoints; `source_id` is the agent merged into `max-len-host`.
#[cfg(test)]
fn more_over_length_cases(source_id: i64) -> Vec<(&'static str, String, Value, &'static str)> {
    let name = "n".repeat(256);
    let repo = json!({
        "name": "max-len-repo",
        "repo_path": "/srv/borg/max-len",
        "ssh_host": "backup.example.com",
        "passphrase": "correct-horse",
        "encryption": "repokey",
    });
    let with = |field: &str, value: &str| {
        let mut body = repo.clone();
        body.as_object_mut()
            .unwrap()
            .insert(field.to_owned(), json!(value));
        body
    };
    vec![
        ("POST", "/api/repos".to_owned(), with("name", &name), "name"),
        (
            "POST",
            "/api/repos/init".to_owned(),
            with("ssh_host", &"h".repeat(254)),
            "ssh_host",
        ),
        (
            "POST",
            "/api/agents/max-len-host/hostname-patterns".to_owned(),
            json!({ "pattern": name }),
            "pattern",
        ),
        (
            "POST",
            format!("/api/agents/max-len-host/merge-from/{source_id}"),
            json!({ "create_pattern": name }),
            "create_pattern",
        ),
        (
            "POST",
            "/api/agents/max-len-host/deploy".to_owned(),
            json!({
                "ssh_host": "web-01.example.com",
                "server_url": format!("https://{}", "u".repeat(2048)),
            }),
            "server_url",
        ),
        (
            "POST",
            "/api/tokens".to_owned(),
            json!({ "name": name }),
            "token name",
        ),
        (
            "POST",
            "/api/tags".to_owned(),
            json!({ "name": name, "scope": "repo" }),
            "name",
        ),
        (
            "POST",
            "/api/tags".to_owned(),
            json!({ "name": "tag", "color": name, "scope": "repo" }),
            "color",
        ),
        (
            "POST",
            "/api/tags".to_owned(),
            json!({ "name": "tag", "scope": name }),
            "scope",
        ),
    ]
}

/// Like [`over_length_cases`], for the group, tunnel and push-subscription
/// endpoints; `group_id` and `tunnel_id` are the rows the updates target.
#[cfg(test)]
fn over_length_group_tunnel_push_cases(
    group_id: i64,
    tunnel_id: i64,
) -> Vec<(&'static str, String, Value, &'static str)> {
    let name = "n".repeat(256);
    let groups = format!("/api/groups/{group_id}");
    let tunnels = format!("/api/tunnels/{tunnel_id}");
    let endpoint = "https://push.example.com/send";
    let long_endpoint = format!("{endpoint}/{}", "e".repeat(2048));
    let push = |endpoint: &str, p256dh: &str, auth: &str, field| {
        (
            "POST",
            "/api/notifications/push/subscribe".to_owned(),
            json!({ "endpoint": endpoint, "keys": { "p256dh": p256dh, "auth": auth } }),
            field,
        )
    };
    vec![
        (
            "POST",
            "/api/groups".to_owned(),
            json!({ "name": name }),
            "name",
        ),
        ("PUT", groups.clone(), json!({ "name": name }), "name"),
        (
            "PUT",
            groups,
            json!({ "name": "max-len-group", "description": "d".repeat(1025) }),
            "description",
        ),
        (
            "PUT",
            tunnels.clone(),
            json!({ "ssh_host": "h".repeat(254) }),
            "ssh_host",
        ),
        ("PUT", tunnels, json!({ "ssh_user": name }), "ssh_user"),
        push(&long_endpoint, "key", "auth", "endpoint"),
        push(endpoint, &name, "auth", "keys.p256dh"),
        push(endpoint, "key", &name, "keys.auth"),
    ]
}

/// The database dump endpoints are how the UI reads and changes a host's
/// dump settings; they go through the real router like the VM ones.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_databases_settings_and_sources_round_trip() {
    let pool = setup_authed_pool().await;
    create_non_admin_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('db-host', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    // The settings name the host's engine socket, OS user and directories, so
    // only an admin reads them, as only an admin changes them.
    let response = oneshot(
        &mut app,
        non_admin_get_request("/api/agents/db-host/databases"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);

    let response = oneshot(&mut app, get_request("/api/agents/db-host/databases")).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    let settings = body.get("settings").unwrap();
    assert!(settings.get("enabled").is_none());
    assert_eq!(
        settings.get("dump_dir").unwrap(),
        "/var/lib/assimilate/database-dumps"
    );
    assert_eq!(body.get("sources").unwrap().as_array().unwrap().len(), 0);

    let response = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/agents/db-host/database-backup",
            Some(serde_json::json!({
                "dump_dir": "/srv/dumps",
                "runtimes": {
                    "kubernetes": true,
                    "kubeconfig_path": " /etc/assimilate/kubeconfig ",
                    "docker": true,
                    "host": true,
                    "host_os_user": "",
                    "host_port": 5433,
                },
                "selection": "selected",
            })),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    let settings = body.get("settings").unwrap();
    assert!(settings.get("enabled").is_none());
    assert_eq!(settings.get("dump_dir").unwrap(), "/srv/dumps");
    let runtimes = settings.get("runtimes").unwrap();
    assert_eq!(
        runtimes.get("kubeconfig_path").unwrap(),
        "/etc/assimilate/kubeconfig"
    );
    assert_eq!(runtimes.get("docker").unwrap(), true);
    assert_eq!(runtimes.get("host").unwrap(), true);
    assert!(runtimes.get("host_os_user").unwrap().is_null());
    assert_eq!(runtimes.get("host_port").unwrap(), 5433);
    assert_eq!(settings.get("selection").unwrap(), "selected");

    // A source can be chosen before any scan has seen it, in any runtime.
    for (runtime, namespace, name) in [("kubernetes", "apps", "pg"), ("docker", "", "wiki-db")] {
        let response = oneshot(
            &mut app,
            json_request(
                "PUT",
                "/api/agents/db-host/databases/sources",
                Some(serde_json::json!({
                    "runtime": runtime,
                    "namespace": namespace,
                    "name": name,
                    "included": true,
                })),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
    }
    let body =
        body_json(oneshot(&mut app, get_request("/api/agents/db-host/databases")).await).await;
    let sources = body.get("sources").unwrap().as_array().unwrap();
    assert_eq!(sources.len(), 2);
    let source = sources.first().unwrap();
    assert_eq!(source.get("runtime").unwrap(), "docker");
    assert_eq!(source.get("name").unwrap(), "wiki-db");
    let source = sources.last().unwrap();
    assert_eq!(source.get("runtime").unwrap(), "kubernetes");
    assert_eq!(source.get("namespace").unwrap(), "apps");
    assert_eq!(source.get("included").unwrap(), true);
    assert!(source.get("engine").unwrap().is_null());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_agent_databases_refuse_bad_input_and_offline_scans() {
    let (pool, mut app) = authed_test_app().await;

    sqlx::query("INSERT INTO agents (hostname, agent_token_hash) VALUES ('db-bad', 'hash')")
        .execute(&pool)
        .await
        .unwrap();

    let response = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/agents/db-bad/database-backup",
            Some(serde_json::json!({ "enabled": true, "dump_dir": "/run/dumps" })),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = oneshot(
        &mut app,
        json_request(
            "PUT",
            "/api/agents/db-bad/databases/sources",
            Some(serde_json::json!({
                "runtime": "kubernetes",
                "namespace": "Apps",
                "name": "pg",
                "included": true,
            })),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/db-bad/databases/scan",
            Some(serde_json::json!({ "runtimes": { "docker": true, "docker_socket": "sock" } })),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/db-bad/databases/scan",
            Some(serde_json::json!({})),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}

/// A remember-me session is extended by `POST /api/auth/refresh`, which sets
/// the session cookie again with the state's cookie security and moves the
/// expiry a week out. A session without remember-me is refused.
#[sqlx::test(migrations = "./migrations")]
async fn test_refresh_extends_a_remember_me_session(pool: sqlx::PgPool) {
    let session_id = insert_viewer_only_session(&pool, "refresh-remember").await;
    let refresh = |session_id: &str| {
        Request::builder()
            .uri("/api/auth/refresh")
            .method("POST")
            .header("cookie", format!("session={session_id}"))
            .body(Body::empty())
            .unwrap()
    };
    let mut app = build_test_app(pool.clone());

    let resp = oneshot(&mut app, refresh(&session_id)).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    sqlx::query("UPDATE sessions SET remember_me = true WHERE id = $1")
        .bind(hash_token(&session_id))
        .execute(&pool)
        .await
        .unwrap();
    let resp = oneshot(&mut app, refresh(&session_id)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let cookie = resp
        .headers()
        .get(axum::http::header::SET_COOKIE)
        .expect("refresh sets the session cookie")
        .to_str()
        .unwrap()
        .to_owned();
    assert!(cookie.contains(&format!("={session_id}")), "{cookie}");
    assert!(cookie.contains("Secure"), "{cookie}");

    let expires_at: Timestamp = sqlx::query_scalar("SELECT expires_at FROM sessions WHERE id = $1")
        .bind(hash_token(&session_id))
        .fetch_one(&pool)
        .await
        .unwrap();
    let six_days_out = Timestamp::now().checked_add(shared::time::days(6)).unwrap();
    assert!(expires_at > six_days_out);
}

/// A GET carrying `Authorization: Bearer <token>` (when given) and no session
/// cookie, from `peer`.
#[cfg(test)]
fn bearer_get_request(uri: &str, token: Option<&str>, peer: &str) -> Request<Body> {
    let builder = Request::builder().uri(uri).method("GET");
    let builder = match token {
        Some(token) => builder.header("authorization", format!("Bearer {token}")),
        None => builder,
    };
    let mut req = builder.body(Body::empty()).unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            peer.parse().unwrap(),
        ));
    req
}

/// Inserts an API token with a known plaintext, returning that plaintext.
#[cfg(test)]
async fn insert_token_with_scope(
    pool: &PgPool,
    plaintext: &str,
    scope: shared::types::ApiTokenScope,
) -> String {
    let user_id = integration_admin_id(pool).await;
    server::db::insert_api_token_with_scope(
        pool,
        user_id,
        &format!("{scope} token"),
        &hash_token(plaintext),
        scope,
    )
    .await
    .unwrap();
    plaintext.to_owned()
}

#[cfg(test)]
async fn set_metrics_settings(app: &mut Router, settings: Value) -> axum::response::Response {
    oneshot(
        app,
        json_request("PUT", "/api/system/metrics", Some(settings)),
    )
    .await
}

#[cfg(test)]
async fn body_text(response: axum::response::Response) -> String {
    let body = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(body.to_vec()).unwrap()
}

const PEER: &str = "203.0.113.7:40000";

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_metrics_endpoint_is_off_until_enabled() {
    let (pool, mut app) = authed_test_app().await;
    let token = insert_token_with_scope(
        &pool,
        "monitoring-token-off",
        shared::types::ApiTokenScope::Monitoring,
    )
    .await;

    let resp = oneshot(&mut app, get_request("/api/system/metrics")).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await,
        json!({ "enabled": false, "allowed_networks": [] })
    );

    let resp = oneshot(&mut app, bearer_get_request("/metrics", Some(&token), PEER)).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_monitoring_token_created_through_the_api_scrapes_metrics() {
    let (pool, mut app) = authed_test_app().await;
    server::db::insert_agent(&pool, "metrics-host", None, "hash", None, None)
        .await
        .unwrap();

    let resp = set_metrics_settings(&mut app, json!({ "enabled": true })).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/tokens",
            Some(json!({ "name": "prometheus", "scope": "monitoring" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let created = body_json(resp).await;
    assert_eq!(
        created.get("token").and_then(|t| t.get("scope")),
        Some(&json!("monitoring"))
    );
    let token = created
        .get("plaintext")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();

    let resp = oneshot(&mut app, bearer_get_request("/metrics", Some(&token), PEER)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("content-type").unwrap(),
        "text/plain; version=0.0.4; charset=utf-8"
    );
    let text = body_text(resp).await;
    assert!(text.contains("# TYPE assimilate_agent_connected gauge\n"));
    assert!(text.contains("assimilate_agent_connected{host=\"metrics-host\"} 0\n"));
    assert!(text.contains("assimilate_jobs_running 0\n"));

    let last_used: Option<Timestamp> =
        sqlx::query_scalar("SELECT last_used_at FROM api_tokens WHERE name = 'prometheus'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(last_used.is_some(), "a scrape marks the token as used");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_metrics_refuses_sessions_full_tokens_and_unknown_tokens() {
    let (pool, mut app) = authed_test_app().await;
    let full = insert_token_with_scope(
        &pool,
        "full-token-for-metrics",
        shared::types::ApiTokenScope::Full,
    )
    .await;
    assert_eq!(
        set_metrics_settings(&mut app, json!({ "enabled": true }))
            .await
            .status(),
        StatusCode::OK
    );

    let mut with_session = get_request("/metrics");
    with_session
        .extensions_mut()
        .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            PEER.parse().unwrap(),
        ));
    let resp = oneshot(&mut app, with_session).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = oneshot(&mut app, bearer_get_request("/metrics", Some(&full), PEER)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = oneshot(
        &mut app,
        bearer_get_request("/metrics", Some("not-a-real-token"), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = oneshot(&mut app, bearer_get_request("/metrics", None, PEER)).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

/// Inserts a token with a known plaintext that expires at `expires_at`.
#[cfg(test)]
async fn insert_token_expiring(
    pool: &PgPool,
    plaintext: &str,
    scope: shared::types::ApiTokenScope,
    expires_at: Timestamp,
) -> String {
    let user_id = integration_admin_id(pool).await;
    server::db::insert_api_token_expiring(
        pool,
        user_id,
        plaintext,
        &hash_token(plaintext),
        scope,
        Some(expires_at),
    )
    .await
    .unwrap();
    plaintext.to_owned()
}

/// Expiry is enforced by the request extractors, not only by the lookup
/// query: an expired token gets a 401 from an API route and from `/metrics`,
/// while one still in date is let through on both.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_expired_token_is_refused_over_http() {
    use shared::types::ApiTokenScope;

    let (pool, mut app) = authed_test_app().await;
    assert_eq!(
        set_metrics_settings(&mut app, json!({ "enabled": true }))
            .await
            .status(),
        StatusCode::OK
    );
    let past = Timestamp::now()
        .checked_sub(shared::time::hours(1))
        .unwrap();
    let future = Timestamp::now()
        .checked_add(shared::time::days(30))
        .unwrap();

    let stale_full = insert_token_expiring(&pool, "stale-full", ApiTokenScope::Full, past).await;
    let fresh_full = insert_token_expiring(&pool, "fresh-full", ApiTokenScope::Full, future).await;
    let stale_metrics =
        insert_token_expiring(&pool, "stale-metrics", ApiTokenScope::Monitoring, past).await;
    let fresh_metrics =
        insert_token_expiring(&pool, "fresh-metrics", ApiTokenScope::Monitoring, future).await;

    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/auth/me", Some(&stale_full), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/auth/me", Some(&fresh_full), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    let resp = oneshot(
        &mut app,
        bearer_get_request("/metrics", Some(&stale_metrics), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = oneshot(
        &mut app,
        bearer_get_request("/metrics", Some(&fresh_metrics), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_monitoring_token_is_refused_by_every_other_endpoint() {
    let (pool, mut app) = authed_test_app().await;
    let monitoring = insert_token_with_scope(
        &pool,
        "monitoring-token-scope",
        shared::types::ApiTokenScope::Monitoring,
    )
    .await;
    let full = insert_token_with_scope(
        &pool,
        "full-token-scope",
        shared::types::ApiTokenScope::Full,
    )
    .await;

    for uri in [
        "/api/agents",
        "/api/auth/me",
        "/api/auth/sessions",
        "/api/users",
        "/api/system/metrics",
    ] {
        let resp = oneshot(&mut app, bearer_get_request(uri, Some(&monitoring), PEER)).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "a monitoring token must not read {uri}"
        );
    }

    let mut create = Request::builder()
        .uri("/api/tokens")
        .method("POST")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {monitoring}"))
        .body(Body::from(
            serde_json::to_vec(&json!({ "name": "escalate" })).unwrap(),
        ))
        .unwrap();
    create
        .extensions_mut()
        .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            PEER.parse().unwrap(),
        ));
    let resp = oneshot(&mut app, create).await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let last_used: Option<Timestamp> =
        sqlx::query_scalar("SELECT last_used_at FROM api_tokens WHERE token_hash = $1")
            .bind(hash_token(&monitoring))
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        last_used.is_none(),
        "a refused request does not mark the token as used"
    );

    // Full tokens and the endpoints they reach are unaffected.
    for uri in ["/api/agents", "/api/auth/me"] {
        let resp = oneshot(&mut app, bearer_get_request(uri, Some(&full), PEER)).await;
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "a full token still reads {uri}"
        );
    }
}

/// A request with a JSON `body` carrying `Authorization: Bearer <token>` and
/// no session cookie.
#[cfg(test)]
fn bearer_json_request(method: &str, uri: &str, token: &str, body: &Value) -> Request<Body> {
    let mut req = Request::builder()
        .uri(uri)
        .method(method)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo::<std::net::SocketAddr>(
            PEER.parse().unwrap(),
        ));
    req
}

/// Creates a token through the API as the integration admin, returning the
/// response's status and body.
#[cfg(test)]
async fn create_token_as_admin(app: &mut Router, body: Value) -> (StatusCode, Value) {
    let resp = oneshot(app, json_request("POST", "/api/tokens", Some(body))).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

/// The plaintext of a token [`create_token_as_admin`] created.
#[cfg(test)]
fn plaintext_of(created: &Value) -> String {
    created
        .get("plaintext")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned()
}

/// The ids of the repositories `GET /api/repos` lists to `token`.
#[cfg(test)]
async fn repo_ids_seen_by(app: &mut Router, token: &str) -> Vec<i64> {
    let resp = oneshot(app, bearer_get_request("/api/repos", Some(token), PEER)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let mut ids: Vec<i64> = body_json(resp)
        .await
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|repo| repo.get("id").and_then(Value::as_i64))
        .collect();
    ids.sort_unstable();
    ids
}

/// An admin's token limited to one repository sees that repository only,
/// is no admin, and cannot mint itself another token.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_restricted_token_only_reaches_what_it_was_given() {
    let (pool, mut app) = authed_test_app().await;
    let kept = insert_test_repo(&pool, "restricted-kept").await;
    let other = insert_test_repo(&pool, "restricted-other").await;

    let (status, created) = create_token_as_admin(
        &mut app,
        json!({
            "name": "ci-one-repo",
            "scope": "restricted",
            "permissions": {
                "role_permissions": ["create_schedule"],
                "repo_permissions": ["view", "backup", "view"],
                "repo_ids": [kept, kept],
            },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(
        created.get("token").and_then(|t| t.get("permissions")),
        Some(&json!({
            "role_permissions": ["create_schedule"],
            "repo_permissions": ["view", "backup"],
            "repo_ids": [kept],
        })),
        "the stored permissions are sorted and without repeats"
    );
    let token = plaintext_of(&created);

    assert_eq!(repo_ids_seen_by(&mut app, &token).await, [kept]);
    let resp = oneshot(
        &mut app,
        bearer_get_request(&format!("/api/repos/{kept}"), Some(&token), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(
        &mut app,
        bearer_get_request(&format!("/api/repos/{other}"), Some(&token), PEER),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "a repository outside the token's list reads as missing"
    );

    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/users", Some(&token), PEER),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "the owner is an admin, the token is not"
    );

    let resp = oneshot(
        &mut app,
        bearer_json_request(
            "POST",
            "/api/tokens",
            &token,
            &json!({ "name": "escalate" }),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/auth/sessions", Some(&token), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
}

/// A push subscription receives the owner's notifications, whatever
/// repository they are about, so a restricted token can neither add one, nor
/// read or remove its owner's, nor change its owner's preferences.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_restricted_token_cannot_touch_push_subscriptions_or_preferences() {
    let (pool, mut app) = authed_test_app().await;
    let endpoint = "https://1.1.1.1/push/owner";
    subscribe_push_as(&mut app, TEST_SESSION_ID, endpoint, "owner-keys").await;
    let (status, created) = create_token_as_admin(
        &mut app,
        json!({
            "name": "view-only",
            "scope": "restricted",
            "permissions": { "role_permissions": [], "repo_permissions": ["view"] },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let token = plaintext_of(&created);
    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/auth/preferences", Some(&token), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "reading them is allowed");
    let preferences = body_json(resp).await;

    let attempts = [
        bearer_json_request(
            "POST",
            "/api/notifications/push/subscribe",
            &token,
            &json!({
                "endpoint": "https://1.1.1.1/push/attacker",
                "keys": { "p256dh": "k", "auth": "k" },
            }),
        ),
        bearer_json_request(
            "POST",
            "/api/notifications/push/unsubscribe",
            &token,
            &json!({ "endpoint": endpoint }),
        ),
        bearer_get_request("/api/notifications/push/subscriptions", Some(&token), PEER),
        bearer_json_request("PUT", "/api/auth/preferences", &token, &preferences),
    ];
    for request in attempts {
        let uri = request.uri().clone();
        let resp = oneshot(&mut app, request).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{uri}");
    }

    let endpoints: Vec<String> = sqlx::query_scalar("SELECT endpoint FROM push_subscriptions")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(
        endpoints,
        [endpoint],
        "the owner's subscription is untouched"
    );
}

/// The owner's own session lists and removes their subscriptions.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_session_lists_and_removes_its_push_subscriptions() {
    let (_pool, mut app) = authed_test_app().await;
    let endpoint = "https://1.1.1.1/push/mine";
    subscribe_push_as(&mut app, TEST_SESSION_ID, endpoint, "keys").await;
    let list = || {
        request_as(
            "GET",
            "/api/notifications/push/subscriptions",
            TEST_SESSION_ID,
            None,
        )
    };

    let listed = body_json(oneshot(&mut app, list()).await).await;
    assert_eq!(
        listed.pointer("/0/endpoint").and_then(Value::as_str),
        Some(endpoint)
    );

    let resp = oneshot(
        &mut app,
        request_as(
            "POST",
            "/api/notifications/push/unsubscribe",
            TEST_SESSION_ID,
            Some(&json!({ "endpoint": endpoint })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let listed = body_json(oneshot(&mut app, list()).await).await;
    assert_eq!(listed, json!([]));
}

/// A restricted token reads a repository only with the view permission, and
/// without a repository list it reads every repository its owner does.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_restricted_tokens_repository_permissions_decide_what_it_reads() {
    let (pool, mut app) = authed_test_app().await;
    let kept = insert_test_repo(&pool, "restricted-kept").await;
    let other = insert_test_repo(&pool, "restricted-other").await;

    let (status, created) = create_token_as_admin(
        &mut app,
        json!({
            "name": "backup-only",
            "scope": "restricted",
            "permissions": { "role_permissions": [], "repo_permissions": ["backup"] },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let backup_only = plaintext_of(&created);
    assert_eq!(
        repo_ids_seen_by(&mut app, &backup_only).await,
        Vec::<i64>::new(),
        "without view it reads no repository"
    );

    let (status, created) = create_token_as_admin(
        &mut app,
        json!({
            "name": "every-repo",
            "scope": "restricted",
            "permissions": { "role_permissions": [], "repo_permissions": ["view"] },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let mut both = vec![kept, other];
    both.sort_unstable();
    assert_eq!(
        repo_ids_seen_by(&mut app, &plaintext_of(&created)).await,
        both,
        "without a list it reads every repository its owner does"
    );
}

/// A restricted token with **View All Repos** but no repository permission
/// reads no repository, and with it no quota configuration, no wake-on-LAN
/// secret and no agent.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_restricted_tokens_role_alone_opens_no_repository_settings() {
    let (pool, mut app) = authed_test_app().await;
    let repo = insert_test_repo(&pool, "restricted-settings").await;

    let (status, created) = create_token_as_admin(
        &mut app,
        json!({
            "name": "view-all-without-view",
            "scope": "restricted",
            "permissions": { "role_permissions": ["view_all_repos"], "repo_permissions": [] },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let token = plaintext_of(&created);

    let resp = oneshot(
        &mut app,
        bearer_get_request(&format!("/api/repos/{repo}/quota"), Some(&token), PEER),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "a token that reads no repository reads no quota"
    );
    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/auth/me", Some(&token), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await.get("can_view_wake_secrets"),
        Some(&json!(false))
    );
    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/agents", Some(&token), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(body_json(resp).await, json!([]), "it sees no agent");
}

/// Every way of asking for a restricted token that cannot be honoured is
/// refused, and nothing is stored for it.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_restricted_token_that_cannot_be_honoured_is_refused() {
    let (pool, mut app) = authed_test_app().await;
    let repo = insert_test_repo(&pool, "restricted-validation").await;
    let past = Timestamp::now()
        .checked_sub(shared::time::minutes(5))
        .unwrap();

    let cases = [
        (
            json!({ "name": "none", "scope": "restricted" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({
                "name": "empty",
                "scope": "restricted",
                "permissions": { "role_permissions": [], "repo_permissions": [] },
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({
                "name": "full-with-permissions",
                "scope": "full",
                "permissions": { "role_permissions": [], "repo_permissions": ["view"] },
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({
                "name": "spanning",
                "scope": "restricted",
                "permissions": {
                    "role_permissions": ["delete_repo"],
                    "repo_permissions": ["view"],
                    "repo_ids": [repo],
                },
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({
                "name": "admin-without-every-repository-permission",
                "scope": "restricted",
                "permissions": {
                    "role_permissions": ["delete_repo"],
                    "repo_permissions": ["view", "backup", "modify_schedules", "extract"],
                },
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({
                "name": "no-repos",
                "scope": "restricted",
                "permissions": {
                    "role_permissions": [],
                    "repo_permissions": ["view"],
                    "repo_ids": [],
                },
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({
                "name": "unknown-repo",
                "scope": "restricted",
                "permissions": {
                    "role_permissions": [],
                    "repo_permissions": ["view"],
                    "repo_ids": [repo, 987_654_321],
                },
            }),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({
                "name": "unknown-permission",
                "scope": "restricted",
                "permissions": { "role_permissions": ["root"], "repo_permissions": [] },
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({
                "name": "expired",
                "scope": "restricted",
                "expires_at": past,
                "permissions": { "role_permissions": [], "repo_permissions": ["view"] },
            }),
            StatusCode::BAD_REQUEST,
        ),
    ];
    for (body, expected) in cases {
        let (status, response) = create_token_as_admin(&mut app, body.clone()).await;
        assert_eq!(status, expected, "{body} -> {response}");
    }
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_tokens")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

/// A restricted token keeps the expiry it was created with, works until
/// then, and is refused once it has passed.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_restricted_token_expires() {
    let (pool, mut app) = authed_test_app().await;
    let future = Timestamp::now().checked_add(shared::time::days(7)).unwrap();
    let (status, created) = create_token_as_admin(
        &mut app,
        json!({
            "name": "short-lived",
            "scope": "restricted",
            "expires_at": future,
            "permissions": { "role_permissions": [], "repo_permissions": ["view"] },
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let stored: Timestamp = serde_json::from_value(
        created
            .get("token")
            .and_then(|t| t.get("expires_at"))
            .cloned()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stored.unix_micros(), future.unix_micros());
    let token = plaintext_of(&created);
    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/auth/me", Some(&token), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);

    sqlx::query(
        "UPDATE api_tokens SET expires_at = NOW() - INTERVAL '1 minute' WHERE token_hash = $1",
    )
    .bind(hash_token(&token))
    .execute(&pool)
    .await
    .unwrap();
    let resp = oneshot(
        &mut app,
        bearer_get_request("/api/auth/me", Some(&token), PEER),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_metrics_allowed_network_scrapes_without_a_token() {
    let mut app = authed_app().await;

    let resp = set_metrics_settings(
        &mut app,
        json!({ "enabled": true, "allowed_networks": ["10.20.0.0/16", "192.0.2.1"] }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        body_json(resp).await,
        json!({ "enabled": true, "allowed_networks": ["10.20.0.0/16", "192.0.2.1/32"] })
    );

    for peer in ["10.20.3.4:5000", "192.0.2.1:5000"] {
        let resp = oneshot(&mut app, bearer_get_request("/metrics", None, peer)).await;
        assert_eq!(resp.status(), StatusCode::OK, "{peer} is allowed in");
        assert!(body_text(resp).await.contains("assimilate_build_info"));
    }

    for peer in ["10.21.0.1:5000", "192.0.2.2:5000"] {
        let resp = oneshot(&mut app, bearer_get_request("/metrics", None, peer)).await;
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "{peer} is outside every allowed network"
        );
    }
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_metrics_settings_reject_an_invalid_network() {
    let mut app = authed_app().await;

    let resp = set_metrics_settings(
        &mut app,
        json!({ "enabled": true, "allowed_networks": ["10.0.0.0/8", "everyone"] }),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let resp = oneshot(&mut app, get_request("/api/system/metrics")).await;
    assert_eq!(
        body_json(resp).await,
        json!({ "enabled": false, "allowed_networks": [] }),
        "a refused update changes nothing"
    );
}

/// Reads the deploy status of `hostname` until the deploy is no longer running;
/// `None` if it never finishes.
async fn finished_deploy_status(app: &mut axum::Router, hostname: &str) -> Option<Value> {
    for _ in 0..200 {
        let resp = oneshot(app, get_request(&format!("/api/agents/{hostname}/deploy"))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        if body.get("state") != Some(&json!("running")) {
            return Some(body);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    None
}

/// The body of a deploy request to `ssh_host:ssh_port`.
fn deploy_body(ssh_host: &str, ssh_port: u16) -> Value {
    json!({
        "ssh_host": ssh_host,
        "ssh_port": ssh_port,
        "ssh_user": "root",
        "server_url": "https://backup.example.com",
        "force": true,
    })
}

/// A deploy runs on the server, not for the length of the request: the request
/// starts it and answers at once, and the deploy to a host that refuses SSH
/// still stages a fresh token, then reports the failure in the step it failed
/// in.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_deploy_to_an_unreachable_host_reports_the_ssh_failure() {
    let (pool, mut app) = authed_test_app().await;
    server::db::insert_agent(&pool, "deploy-host", None, "hash", None, None)
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/deploy-host/deploy",
            Some(deploy_body("127.0.0.1", 1)),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let started = body_json(resp).await;
    assert_eq!(started.get("token"), Some(&Value::Null), "{started}");

    let body = finished_deploy_status(&mut app, "deploy-host")
        .await
        .expect("the deploy finishes");
    assert_eq!(body.get("state"), Some(&json!("failed")), "{body}");
    assert!(
        body.get("error").and_then(Value::as_str).is_some(),
        "{body}"
    );
    assert_eq!(body.get("token"), Some(&Value::Null), "{body}");
    let steps: Vec<(&str, &str)> = body
        .get("steps")
        .and_then(Value::as_array)
        .expect("steps")
        .iter()
        .map(|s| {
            (
                s.get("step").and_then(Value::as_str).unwrap(),
                s.get("status").and_then(Value::as_str).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        steps,
        [
            ("connect", "failed"),
            ("upload", "pending"),
            ("install", "pending"),
            ("restart", "pending"),
            ("reconnect", "pending"),
        ],
        "{body}"
    );
}

/// An agent has one deploy at a time: a second request while one is still
/// running is refused rather than racing it over the same token and host.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_second_deploy_while_one_runs_is_a_conflict() {
    let (pool, mut app) = authed_test_app().await;
    server::db::insert_agent(&pool, "busy-host", None, "hash", None, None)
        .await
        .unwrap();
    // A host that accepts the connection and then says nothing keeps the
    // deploy in its first step.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    let _held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            open.push(stream);
        }
    });

    let first = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/busy-host/deploy",
            Some(deploy_body("127.0.0.1", port)),
        ),
    )
    .await;
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    let started = body_json(first).await;
    assert_eq!(started.get("state"), Some(&json!("running")), "{started}");

    // Dismissing a deploy that is still running does nothing, so it cannot be
    // used to free the agent for a second deploy on the same host.
    let dismissed = oneshot(
        &mut app,
        json_request("DELETE", "/api/agents/busy-host/deploy", None),
    )
    .await;
    assert_eq!(dismissed.status(), StatusCode::NO_CONTENT);

    let second = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/busy-host/deploy",
            Some(deploy_body("127.0.0.1", port)),
        ),
    )
    .await;
    assert_eq!(second.status(), StatusCode::CONFLICT);
}

/// There is nothing to read for an agent that was never deployed, and a
/// finished deploy's result, token included, is forgotten once dismissed.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_deploy_result_is_read_until_it_is_dismissed() {
    let (pool, mut app) = authed_test_app().await;
    server::db::insert_agent(&pool, "dismiss-host", None, "hash", None, None)
        .await
        .unwrap();

    let none = oneshot(&mut app, get_request("/api/agents/dismiss-host/deploy")).await;
    assert_eq!(none.status(), StatusCode::NOT_FOUND);

    let started = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/dismiss-host/deploy",
            Some(deploy_body("127.0.0.1", 1)),
        ),
    )
    .await;
    assert_eq!(started.status(), StatusCode::ACCEPTED);
    finished_deploy_status(&mut app, "dismiss-host")
        .await
        .expect("the deploy finishes");
    let again =
        body_json(oneshot(&mut app, get_request("/api/agents/dismiss-host/deploy")).await).await;
    assert_eq!(
        again.get("token"),
        Some(&Value::Null),
        "the API never answers with the token: {again}"
    );

    let dismissed = oneshot(
        &mut app,
        json_request("DELETE", "/api/agents/dismiss-host/deploy", None),
    )
    .await;
    assert_eq!(dismissed.status(), StatusCode::NO_CONTENT);
    let gone = oneshot(&mut app, get_request("/api/agents/dismiss-host/deploy")).await;
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);

    let twice = oneshot(
        &mut app,
        json_request("DELETE", "/api/agents/dismiss-host/deploy", None),
    )
    .await;
    assert_eq!(
        twice.status(),
        StatusCode::NO_CONTENT,
        "dismissing is idempotent"
    );
}

/// Signs in a user who holds **Upgrade Agent** and nothing else - no admin
/// rights - and returns their session id.
#[cfg(test)]
async fn insert_upgrader_session(pool: &PgPool, label: &str) -> String {
    let user = server::db::insert_user(pool, &format!("{label}-user"), "hash")
        .await
        .unwrap();
    let role_id: i64 = sqlx::query_scalar(
        "INSERT INTO roles (name, can_upgrade_agent) VALUES ($1, true) ON CONFLICT (name) DO \
         UPDATE SET can_upgrade_agent = true RETURNING id",
    )
    .bind(format!("{label}-role"))
    .fetch_one(pool)
    .await
    .unwrap();
    server::db::set_user_roles(pool, user.id, &[role_id])
        .await
        .unwrap();
    let session_id = format!("{label}-session-0000000000000000000");
    insert_session(pool, user.id, &session_id).await;
    session_id
}

/// Records `host`:`port` as the agent's SSH host and `user` as the user it was
/// last deployed as, as an admin's power settings and earlier deploy would.
#[cfg(test)]
async fn record_ssh_destination(pool: &PgPool, agent_id: i64, host: &str, port: i32, user: &str) {
    sqlx::query("UPDATE agents SET ssh_host = $2, ssh_port = $3, last_ssh_user = $4 WHERE id = $1")
        .bind(agent_id)
        .bind(host)
        .bind(port)
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

/// A holder of **Upgrade Agent** who is not an admin may only deploy to the
/// SSH destination recorded for the agent: a deploy uploads the agent's new
/// token to the host it connects to. Any other host, port or user is refused
/// before a token is staged.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_upgrader_may_only_deploy_to_the_recorded_destination() {
    let (pool, mut app) = authed_test_app().await;
    let agent = server::db::insert_agent(&pool, "recorded-host", None, "hash", None, None)
        .await
        .unwrap();
    let session = insert_upgrader_session(&pool, "destination-upgrader").await;
    let deploy = |body: Value| {
        request_as(
            "POST",
            "/api/agents/recorded-host/deploy",
            &session,
            Some(&body),
        )
    };

    let resp = oneshot(&mut app, deploy(deploy_body("recorded-host", 22))).await;
    assert_eq!(
        resp.status(),
        StatusCode::FORBIDDEN,
        "no SSH user is on record before an admin's first deploy"
    );

    record_ssh_destination(&pool, agent.id, "10.0.0.5", 2222, "borg").await;
    for (host, port, user) in [
        ("attacker.example", 22, "borg"),
        ("10.0.0.5", 22, "borg"),
        ("10.0.0.5", 2222, "root"),
    ] {
        let body = merged(deploy_body(host, port), json!({ "ssh_user": user }));
        let resp = oneshot(&mut app, deploy(body)).await;
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "{host}:{port} as {user}"
        );
    }

    let pending = server::db::get_agent_token_hashes(&pool, "recorded-host")
        .await
        .unwrap()
        .first()
        .and_then(|agent| agent.pending_token_hash.clone());
    assert_eq!(pending, None, "a refused deploy stages no token");
    let audited: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_log WHERE target_type = 'agent' AND target_id = $1",
    )
    .bind(agent.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audited, 0, "a refused deploy never started");
}

/// Reads the deploy status of `hostname` as `session_id` until the deploy is
/// no longer running.
#[cfg(test)]
async fn finished_deploy_status_as(
    app: &mut axum::Router,
    hostname: &str,
    session_id: &str,
) -> Value {
    for _ in 0..200 {
        let resp = oneshot(
            app,
            get_request_as(&format!("/api/agents/{hostname}/deploy"), session_id),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        if body.get("state") != Some(&json!("running")) {
            return body;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the deploy of {hostname} never finished");
}

/// A holder of **Upgrade Agent** who is not an admin never reads the agent
/// token a deploy generates - the token would let them connect as the agent
/// and receive its repositories' passphrases - and a deploy that fails leaves
/// the token the running agent holds valid.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_upgrader_never_reads_the_token_and_a_failed_deploy_keeps_the_agents_own() {
    let (pool, mut app) = authed_test_app().await;
    let old_token = "the-running-agents-own-token";
    let old_hash = bcrypt::hash(old_token, 4).unwrap();
    let agent = server::db::insert_agent(&pool, "upgrader-host", None, &old_hash, None, None)
        .await
        .unwrap();
    record_ssh_destination(&pool, agent.id, "127.0.0.1", 1, "root").await;
    let session = insert_upgrader_session(&pool, "deploy-upgrader").await;

    let resp = oneshot(
        &mut app,
        request_as(
            "POST",
            "/api/agents/upgrader-host/deploy",
            &session,
            Some(&deploy_body("127.0.0.1", 1)),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let body = finished_deploy_status_as(&mut app, "upgrader-host", &session).await;

    assert_eq!(body.get("state"), Some(&json!("failed")), "{body}");
    assert_eq!(body.get("token"), Some(&Value::Null), "{body}");
    let candidates = server::db::get_agent_token_hashes(&pool, "upgrader-host")
        .await
        .unwrap();
    let [agent] = candidates.as_slice() else {
        panic!("one agent");
    };
    assert!(
        bcrypt::verify(old_token, &agent.agent_token_hash).unwrap(),
        "the running agent's token still works"
    );
}

/// With no rollout, an upgrader reads, stops, retries and dismisses nothing;
/// a rollout without hosts, or for a hidden agent, is refused before it
/// starts.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_upgrader_without_a_rollout_is_answered_and_refused() {
    let (pool, mut app) = authed_test_app().await;
    let agent = server::db::insert_agent(&pool, "hidden-rollout-host", None, "hash", None, None)
        .await
        .unwrap();
    server::db::set_agent_hidden(&pool, agent.id, true)
        .await
        .unwrap();
    let session = insert_upgrader_session(&pool, "rollout-upgrader").await;
    let empty = serde_json::json!({ "hosts": [], "concurrency": 1 });
    let hidden = serde_json::json!({
        "hosts": [{ "agent_id": agent.id, "method": "ssh", "ssh": { "user": "root" } }],
        "concurrency": 1,
    });
    let retry = format!("/api/agent-upgrades/hosts/{}/retry", agent.id);
    let no_body = serde_json::json!({});

    for (method, uri, body, expected) in [
        ("GET", "/api/agent-upgrades", None, StatusCode::NOT_FOUND),
        (
            "POST",
            "/api/agent-upgrades/stop",
            None,
            StatusCode::NOT_FOUND,
        ),
        (
            "POST",
            retry.as_str(),
            Some(&no_body),
            StatusCode::NOT_FOUND,
        ),
        (
            "DELETE",
            "/api/agent-upgrades",
            None,
            StatusCode::NO_CONTENT,
        ),
        (
            "POST",
            "/api/agent-upgrades",
            Some(&empty),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let resp = oneshot(&mut app, request_as(method, uri, &session, body)).await;
        assert_eq!(resp.status(), expected, "{method} {uri}");
    }
    let resp = oneshot(
        &mut app,
        request_as("POST", "/api/agent-upgrades", &session, Some(&hidden)),
    )
    .await;
    assert!(
        matches!(
            resp.status(),
            StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST
        ),
        "a hidden agent is never upgraded: {}",
        resp.status()
    );
    let resp = oneshot(
        &mut app,
        request_as("GET", "/api/agent-upgrades", &session, None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND, "nothing started");
}

/// A hidden agent is the admin's alone: a holder of **Upgrade Agent** who is
/// not an admin can neither deploy it nor read or dismiss its deploy, and is
/// answered exactly as for an agent that does not exist.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_upgrader_cannot_deploy_a_hidden_agent() {
    let (pool, mut app) = authed_test_app().await;
    let agent = server::db::insert_agent(&pool, "hidden-deploy-host", None, "hash", None, None)
        .await
        .unwrap();
    server::db::set_agent_hidden(&pool, agent.id, true)
        .await
        .unwrap();
    let session = insert_upgrader_session(&pool, "hidden-upgrader").await;
    let body = deploy_body("127.0.0.1", 1);

    for (method, host, body) in [
        ("POST", "hidden-deploy-host", Some(&body)),
        ("POST", "no-such-deploy-host", Some(&body)),
        ("GET", "hidden-deploy-host", None),
        ("GET", "no-such-deploy-host", None),
        ("DELETE", "hidden-deploy-host", None),
        ("DELETE", "no-such-deploy-host", None),
    ] {
        let resp = oneshot(
            &mut app,
            request_as(
                method,
                &format!("/api/agents/{host}/deploy"),
                &session,
                body,
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "{method} {host}");
    }
    assert_eq!(
        server::db::get_agent_token_hashes(&pool, "hidden-deploy-host")
            .await
            .unwrap()
            .first()
            .and_then(|agent| agent.pending_token_hash.clone()),
        None,
        "no deploy was started"
    );
}

/// Every deploy is audited: its start, with where it went, and its outcome,
/// with why it failed. The token is never part of either entry.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_deploy_is_audited_from_its_start_to_its_outcome() {
    let (pool, mut app) = authed_test_app().await;
    let agent = server::db::insert_agent(&pool, "audited-host", None, "hash", None, None)
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            "/api/agents/audited-host/deploy",
            Some(deploy_body("127.0.0.1", 1)),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    finished_deploy_status(&mut app, "audited-host")
        .await
        .expect("the deploy finishes");

    let mut entries: Vec<(String, String, Value)> = Vec::new();
    for _ in 0..100 {
        entries = sqlx::query_as(
            "SELECT action, username, details FROM audit_log WHERE target_type = 'agent' AND \
             target_id = $1 ORDER BY id",
        )
        .bind(agent.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        if entries.len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let [(started, starter, start), (finished, finisher, outcome)] = entries.as_slice() else {
        panic!("a start and an outcome: {entries:?}");
    };
    assert_eq!(started, "start_agent_deploy");
    assert_eq!(finished, "finish_agent_deploy");
    assert_eq!(starter, "integration-admin");
    assert_eq!(finisher, "integration-admin");
    assert_eq!(
        start,
        &json!({
            "hostname": "audited-host",
            "domain": null,
            "ssh_host": "127.0.0.1",
            "ssh_user": "root",
            "ssh_port": 1,
            "server_url": "https://backup.example.com",
            "force": true,
        })
    );
    assert_eq!(outcome.get("outcome"), Some(&json!("failed")), "{outcome}");
    assert!(
        outcome.get("error").and_then(Value::as_str).is_some(),
        "{outcome}"
    );
    // A token is 64 hex digits; no recorded value is one.
    let recorded = format!("{entries:?}");
    assert!(
        !recorded
            .split(|c: char| !c.is_ascii_hexdigit())
            .any(|word| word.len() >= 64),
        "{recorded}"
    );
}

/// Regenerating the server's SSH key replaces both halves on disk: the new
/// private key parses, is readable only by its owner and belongs to the
/// public key the endpoint returns, which is also what the public-key endpoint
/// serves from then on.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_regenerating_the_server_ssh_key_replaces_both_halves() {
    let _borg_lock = borg_binary_lock().await;
    let keys = append_only::KeyDir::new().await;
    let dir = keys.dir.path();
    let old_public = tokio::fs::read_to_string(dir.join("id_ed25519.pub"))
        .await
        .unwrap();
    let (_pool, mut app) = authed_test_app().await;

    let resp = oneshot(
        &mut app,
        post_request_without_body("/api/system/ssh-regenerate-key"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let returned = body_json(resp)
        .await
        .get("public_key")
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    assert_ne!(returned, old_public.trim());
    assert!(returned.ends_with(" assimilate-server"), "{returned}");

    let private_pem = tokio::fs::read_to_string(dir.join("id_ed25519"))
        .await
        .unwrap();
    let private_key = ssh_key::PrivateKey::from_openssh(&private_pem).unwrap();
    assert_eq!(private_key.algorithm(), ssh_key::Algorithm::Ed25519);
    let public_key = ssh_key::PublicKey::from_openssh(&returned).unwrap();
    assert_eq!(private_key.public_key().key_data(), public_key.key_data());
    let mode = tokio::fs::metadata(dir.join("id_ed25519"))
        .await
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);

    let served =
        body_json(oneshot(&mut app, get_request("/api/system/ssh-public-key")).await).await;
    assert_eq!(
        served.get("public_key").and_then(Value::as_str),
        Some(returned.as_str())
    );
}

/// The System page shows the admin key beside the repository key, and
/// regenerating it replaces only the admin key, which stays private on disk.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_the_admin_ssh_key_is_served_and_regenerated_apart_from_the_repository_key() {
    let _borg_lock = borg_binary_lock().await;
    let keys = append_only::KeyDir::new().await;
    let dir = keys.dir.path();
    let (_pool, mut app) = authed_test_app().await;

    let served =
        body_json(oneshot(&mut app, get_request("/api/system/ssh-public-key")).await).await;
    let repository = served.get("public_key").and_then(Value::as_str).unwrap();
    let admin = served
        .get("admin_public_key")
        .and_then(Value::as_str)
        .unwrap()
        .to_owned();
    assert!(repository.ends_with(" assimilate-server"), "{repository}");
    assert!(admin.ends_with(" assimilate-admin"), "{admin}");
    let admin_key = ssh_key::PublicKey::from_openssh(&admin).unwrap();
    let repository_key = ssh_key::PublicKey::from_openssh(repository).unwrap();
    assert_ne!(admin_key.key_data(), repository_key.key_data());

    let resp = oneshot(
        &mut app,
        post_request_without_body("/api/system/ssh-regenerate-admin-key"),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let regenerated = body_json(resp).await;
    let new_admin = regenerated
        .get("admin_public_key")
        .and_then(Value::as_str)
        .unwrap();
    assert_ne!(new_admin, admin);
    assert_eq!(
        regenerated.get("public_key").and_then(Value::as_str),
        Some(repository)
    );

    let private_pem = tokio::fs::read_to_string(dir.join("id_ed25519_admin"))
        .await
        .unwrap();
    let private_key = ssh_key::PrivateKey::from_openssh(&private_pem).unwrap();
    assert_eq!(
        private_key.public_key().key_data(),
        ssh_key::PublicKey::from_openssh(new_admin)
            .unwrap()
            .key_data()
    );
    let mode = tokio::fs::metadata(dir.join("id_ed25519_admin"))
        .await
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

/// Regenerating the repository key reads the admin key it answers with first,
/// so a request that cannot answer fails before the old key is replaced,
/// never after.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_repository_key_regeneration_that_cannot_answer_keeps_the_old_key() {
    let _borg_lock = borg_binary_lock().await;
    let keys = append_only::KeyDir::new().await;
    let dir = keys.dir.path();
    tokio::fs::write(dir.join("id_ed25519_admin"), b"not a key")
        .await
        .unwrap();
    let old_public = tokio::fs::read(dir.join("id_ed25519.pub")).await.unwrap();
    let (_pool, mut app) = authed_test_app().await;

    let resp = oneshot(
        &mut app,
        post_request_without_body("/api/system/ssh-regenerate-key"),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        tokio::fs::read(dir.join("id_ed25519.pub")).await.unwrap(),
        old_public
    );
    assert!(!tokio::fs::try_exists(dir.join("id_ed25519")).await.unwrap());
}

/// A regeneration that cannot store the new key fails and leaves the old key
/// in place, never no key at all.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_repository_key_regeneration_that_cannot_store_the_key_keeps_the_old_one() {
    let _borg_lock = borg_binary_lock().await;
    let keys = append_only::KeyDir::new().await;
    let public_path = keys.dir.path().join("id_ed25519.pub");
    let before = tokio::fs::read_to_string(&public_path).await.unwrap();
    // The new key cannot be staged where a directory with something in it is.
    let blocker = keys.dir.path().join("id_ed25519.new");
    tokio::fs::create_dir(&blocker).await.unwrap();
    tokio::fs::write(blocker.join("x"), b"x").await.unwrap();
    let (_pool, mut app) = authed_test_app().await;

    let request = post_request_without_body("/api/system/ssh-regenerate-key");
    let status = oneshot(&mut app, request).await.status();

    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let after = tokio::fs::read_to_string(&public_path).await.unwrap();
    assert_eq!(after, before);
}

/// Regenerating the repository key swaps it in the server's SSH agent, so
/// agents sign with the new key without a restart, and names the append-only
/// repositories whose hosts still restrict only the old key.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_regenerating_the_repository_key_reloads_the_ssh_agent() {
    use russh::keys::agent::{client::AgentClient, server as agent_server};

    let _borg_lock = borg_binary_lock().await;
    let keys = append_only::KeyDir::new().await;
    let socket = keys.dir.path().join("agent.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let connections = Box::pin(futures_util::stream::unfold(
        listener,
        |listener| async move {
            let accepted = listener.accept().await.map(|(stream, _)| stream);
            Some((accepted, listener))
        },
    ));
    tokio::spawn(agent_server::serve(connections, ()));
    let (pool, mut app) = authed_test_app().await;
    let repo_id = insert_test_repo(&pool, "append-only-rotation").await;
    let repo = server::db::get_repo_by_id(&pool, repo_id).await.unwrap();
    server::db::append_only::upsert_login(&pool, repo.repo_host_id, &repo.ssh_user)
        .await
        .unwrap();

    // SAFETY: these tests run one at a time, under the borg binary lock.
    unsafe { std::env::set_var("SSH_AUTH_SOCK", &socket) };
    let resp = oneshot(
        &mut app,
        post_request_without_body("/api/system/ssh-regenerate-key"),
    )
    .await;
    // SAFETY: as above.
    unsafe { std::env::remove_var("SSH_AUTH_SOCK") };

    assert_eq!(resp.status(), StatusCode::OK);
    let body = body_json(resp).await;
    assert_eq!(
        body.get("ssh_agent"),
        Some(&json!({ "status": "reloaded" }))
    );
    assert_eq!(
        body.get("append_only_repos"),
        Some(&json!([{ "id": repo_id, "name": "append-only-rotation" }]))
    );
    let returned =
        ssh_key::PublicKey::from_openssh(body.get("public_key").and_then(Value::as_str).unwrap())
            .unwrap();
    let held = AgentClient::connect(tokio::net::UnixStream::connect(&socket).await.unwrap())
        .request_identities()
        .await
        .unwrap();
    let held: Vec<_> = held
        .iter()
        .map(|identity| identity.public_key().key_data().clone())
        .collect();
    assert_eq!(held, vec![returned.key_data().clone()]);
}

/// Regenerating the admin key reads the repository key it answers with first,
/// so a request that cannot answer fails before the old admin key is
/// replaced, never after.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_an_admin_key_regeneration_that_cannot_answer_keeps_the_old_key() {
    let _borg_lock = borg_binary_lock().await;
    let keys = append_only::KeyDir::new().await;
    let dir = keys.dir.path();
    let (_pool, mut app) = authed_test_app().await;
    let served = oneshot(&mut app, get_request("/api/system/ssh-public-key")).await;
    assert_eq!(served.status(), StatusCode::OK);
    let old_admin = tokio::fs::read(dir.join("id_ed25519_admin")).await.unwrap();
    tokio::fs::remove_file(dir.join("id_ed25519.pub"))
        .await
        .unwrap();

    let resp = oneshot(
        &mut app,
        post_request_without_body("/api/system/ssh-regenerate-admin-key"),
    )
    .await;

    assert_eq!(resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        tokio::fs::read(dir.join("id_ed25519_admin")).await.unwrap(),
        old_admin
    );
}

/// Append-only repositories: server-side maintenance, queued deletions and the
/// settings endpoints.
#[cfg(test)]
mod append_only {
    use super::*;

    /// Points `SSH_KEY_DIR` at a fresh directory holding the server's own key,
    /// as `docker-entrypoint.sh` leaves it, until dropped.
    pub(super) struct KeyDir {
        pub(super) dir: TempDir,
    }

    impl KeyDir {
        pub(super) async fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let key = ssh_key::PrivateKey::random(
                &mut rand::rand_core::UnwrapErr(rand::rngs::SysRng),
                ssh_key::Algorithm::Ed25519,
            )
            .unwrap();
            tokio::fs::write(
                dir.path().join("id_ed25519.pub"),
                format!(
                    "{} assimilate-server\n",
                    key.public_key().to_openssh().unwrap()
                ),
            )
            .await
            .unwrap();
            // SAFETY: these tests run one at a time, under the borg binary lock.
            unsafe { std::env::set_var("SSH_KEY_DIR", dir.path()) };
            Self { dir }
        }
    }

    impl Drop for KeyDir {
        fn drop(&mut self) {
            // SAFETY: see `KeyDir::new`.
            unsafe { std::env::remove_var("SSH_KEY_DIR") };
        }
    }

    /// The part of [`FakeRepo`]'s borg that holds an archive, the one named in
    /// `corrupt`, whose item metadata does not unpack. An ordinary delete of
    /// it crashes. So does a prune, after naming what it removed; as a dry run
    /// it names all that is due. With `gone_after_crash`, no borg is left to
    /// run once it has crashed.
    const CORRUPT_ARCHIVE: &str = r#"
crash_on_metadata() {
  echo '  File "borg/archive.py", line 1109, in delete' >&2
  echo "borg.helpers.msgpack.UnpackException: unhashable type: 'dict'" >&2
  [ ! -f "$D/gone_after_crash" ] || rm -- "$0"
  exit 2
}
if [ -f "$D/corrupt" ]; then
  corrupt="$(cat "$D/corrupt")"
  case " $* " in
    *" --force "*) ;;
    " delete "*"::$corrupt ") crash_on_metadata ;;
    " prune "*)
      while read -r v; do
        case " $* " in
          *" --dry-run "*) what="Would prune:" ;;
          *) [ "$v" != "$corrupt" ] || crash_on_metadata
             what="Pruning archive (1/2):" ;;
        esac
        echo "$what   $v   Mon, 2026-12-14 00:00:00 [$(id_of "$v")]" >&2
      done < "$D/prune_victims"
      exit 0 ;;
  esac
fi
"#;

    /// How [`FakeRepo`]'s borg renames an archive.
    const FAKE_RENAME: &str = r#"
  rename)
    [ ! -f "$D/rename_exit" ] || exit "$(cat "$D/rename_exit")"
    for a; do new="$a"; done
    # The archive to rename is the argument before the last.
    while [ "$#" -gt 2 ]; do shift; done
    remove "${1##*::}"
    echo "$new" >> "$D/archives"
    ;;"#;

    /// How [`FakeRepo`]'s borg compacts: not while `compact_gate` exists.
    const FAKE_COMPACT: &str = r#"
  compact)
    while [ -f "$D/compact_gate" ]; do sleep 0.05; done
    if [ -f "$D/compact_exit" ]; then
      echo "fake compact failure" >&2
      exit "$(cat "$D/compact_exit")"
    fi
    echo "compaction freed about 1.00 GB repository space." >&2
    ;;"#;

    /// A fake borg that keeps the repository's archives in a file, so a
    /// `delete` or a `prune` really removes them, and records every call with
    /// the SSH environment it was given.
    struct FakeRepo {
        dir: TempDir,
        _guard: BorgBinaryGuard,
    }

    impl FakeRepo {
        async fn new(archives: &[&str]) -> Self {
            let dir = tempfile::tempdir().unwrap();
            tokio::fs::write(dir.path().join("archives"), archives.join("\n") + "\n")
                .await
                .unwrap();
            let script = Self::script(&dir.path().display().to_string());
            let guard = BorgBinaryGuard::install(dir.path(), &script).await;
            Self { dir, _guard: guard }
        }

        /// The fake borg, keeping its state in `d`.
        fn script(d: &str) -> String {
            format!(
                r#"#!/bin/sh
set -eu
D="{d}"
echo "$*" >> "$D/calls.log"
echo "$1 BORG_RSH=${{BORG_RSH:-}} SSH_AUTH_SOCK=${{SSH_AUTH_SOCK:-unset}}" >> "$D/env.log"
remove() {{ grep -vx -- "$1" "$D/archives" > "$D/a.new" || true; mv "$D/a.new" "$D/archives"; }}
# An archive's id: what "id.NAME" says, as for one created again under its
# name, or else one derived from the name.
id_of() {{
  if [ -f "$D/id.$1" ]; then cat "$D/id.$1"; else printf '%s' "$1" | sha256sum | cut -c1-64; fi
}}
{CORRUPT_ARCHIVE}case "$1" in
  list)
    if [ -f "$D/list_exit" ]; then
      echo "fake list failure" >&2
      exit "$(cat "$D/list_exit")"
    fi
    if [ -f "$D/fail_lists_after_delete" ] && grep -q '^delete ' "$D/calls.log"; then
      echo "fake crash after delete" >&2
      exit 2
    fi
    case " $* " in
      *" --lock-wait 60 "*)
        if [ -f "$D/refresh_exit" ]; then
          echo "fake refresh failure" >&2
          exit "$(cat "$D/refresh_exit")"
        fi ;;
    esac
    case " $* " in
      *" --json-lines "*) exit 0 ;;
    esac
    printf '{{"archives":['
    first=1
    while read -r n; do
      [ -z "$n" ] && continue
      [ "$first" = 1 ] || printf ','
      printf '{{"name":"%s","id":"%s"}}' "$n" "$(id_of "$n")"
      first=0
    done < "$D/archives"
    printf ']}}\n'
    ;;
  check) cat "$D/check_adds" >> "$D/archives" 2>/dev/null || true
    [ ! -f "$D/check_removes" ] || remove "$(cat "$D/check_removes")"
    if [ -f "$D/check_exit" ]; then
      echo "fake check failure" >&2
      exit "$(cat "$D/check_exit")"
    fi
    ;;
  delete)
    if [ -f "$D/delete_exit" ]; then
      if [ -f "$D/delete_stderr" ]; then
        cat "$D/delete_stderr" >&2
      else
        echo "fake delete failure" >&2
      fi
      exit "$(cat "$D/delete_exit")"
    fi
    for a; do last="$a"; done
    remove "${{last##*::}}"
    # Somebody else deletes over the append-only connection meanwhile.
    [ ! -f "$D/delete_also_removes" ] || remove "$(cat "$D/delete_also_removes")"
    # Or creates another archive under the name of one, just deleted or gone.
    n="$(cat "$D/delete_replaces" 2>/dev/null)" || n=
    [ -z "$n" ] || printf '%064d' 1 > "$D/id.$n"
    [ -z "$n" ] || grep -qx -- "$n" "$D/archives" || echo "$n" >> "$D/archives"
    ;;
  prune)
    if [ -f "$D/prune_exit" ]; then
      echo "fake prune failure" >&2
      exit "$(cat "$D/prune_exit")"
    fi
    if [ -f "$D/prune_victims" ]; then
      while read -r v; do
        if grep -qx -- "$v" "$D/archives"; then
          echo "Pruning archive (1/1):   $v   Mon, 2026-12-14 00:00:00 [$(id_of "$v")]" >&2
          remove "$v"
        fi
      done < "$D/prune_victims"
    fi
    # Somebody else deletes over the append-only connection meanwhile.
    [ ! -f "$D/prune_also_removes" ] || remove "$(cat "$D/prune_also_removes")"
    ;;{FAKE_RENAME}{FAKE_COMPACT}
  info)
    [ ! -f "$D/info_exit" ] || exit "$(cat "$D/info_exit")"
    # An archive's, or with the repository's name, as borg never would.
    for a; do n="${{a##*::}}"; done
    printf '{{"archives":[{{"name":"%s","id":"%s"}}],' "$n" "$(id_of "$n")"
    printf '%s' '"cache":{{"stats":{{"total_size":0,"total_csize":0,'
    echo '"unique_csize":0,"total_chunks":0,"total_unique_chunks":0}}}}}}'
    ;;
  *)
    exit 1
    ;;
esac
"#
            )
        }

        async fn read(&self, file: &str) -> String {
            tokio::fs::read_to_string(self.dir.path().join(file))
                .await
                .unwrap_or_default()
        }

        async fn calls(&self) -> Vec<String> {
            self.read("calls.log")
                .await
                .lines()
                .map(str::to_owned)
                .collect()
        }

        async fn archives(&self) -> Vec<String> {
            self.read("archives")
                .await
                .lines()
                .map(str::to_owned)
                .collect()
        }

        fn ran(calls: &[String], subcommand: &str) -> bool {
            calls
                .iter()
                .any(|c| c.split_whitespace().next() == Some(subcommand))
        }
    }

    /// An append-only repository with a report for each of `archives`.
    async fn append_only_repo(pool: &PgPool, name: &str, archives: &[&str]) -> i64 {
        let repo_id = insert_test_repo(pool, name).await;
        sqlx::query(
            "INSERT INTO append_only_logins (repo_host_id, ssh_user) SELECT repo_host_id, \
             ssh_user FROM repos WHERE id = $1 ON CONFLICT DO NOTHING",
        )
        .bind(repo_id)
        .execute(pool)
        .await
        .unwrap();
        // Without a waiting time, so that a test sees what a deletion does. The
        // tests about the waiting time set one.
        sqlx::query("INSERT INTO repo_maintenance (repo_id, deletion_delay_days) VALUES ($1, 0)")
            .bind(repo_id)
            .execute(pool)
            .await
            .unwrap();
        let agent_id: i64 = sqlx::query_scalar(
            "INSERT INTO agents (hostname, agent_token_hash) VALUES ($1, 'hash') RETURNING id",
        )
        .bind(format!("{name}-host"))
        .fetch_one(pool)
        .await
        .unwrap();
        for archive in archives {
            sqlx::query(
                "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
                 matched, archive_name) VALUES ($1, $2, NOW(), NOW(), 'success', true, $3)",
            )
            .bind(agent_id)
            .bind(repo_id)
            .bind(*archive)
            .execute(pool)
            .await
            .unwrap();
        }
        repo_id
    }

    /// A daily-retention schedule that backs `repo_id` up from `hostname`.
    async fn add_schedule(pool: &PgPool, repo_id: i64, hostname: &str) -> i64 {
        let schedule_id: i64 = sqlx::query_scalar(
            "INSERT INTO schedules (repo_id, name, keep_daily, keep_weekly, keep_monthly, \
             keep_yearly, keep_hourly) VALUES ($1, 's', 7, 0, 0, 0, 0) RETURNING id",
        )
        .bind(repo_id)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO schedule_repos (schedule_id, repo_id) VALUES ($1, $2)")
            .bind(schedule_id)
            .bind(repo_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO schedule_targets (schedule_id, agent_id) SELECT $1, id FROM agents WHERE \
             hostname = $2",
        )
        .bind(schedule_id)
        .bind(hostname)
        .execute(pool)
        .await
        .unwrap();
        schedule_id
    }

    /// The value at a JSON pointer, or null.
    fn at(value: &Value, pointer: &str) -> Value {
        value.pointer(pointer).cloned().unwrap_or(Value::Null)
    }

    async fn run_maintenance(state: &server::AppState, repo_id: i64) {
        server::maintenance::run(state, repo_id, "test").await;
    }

    async fn last_op(pool: &PgPool, repo_id: i64) -> Option<(String, String)> {
        sqlx::query_as("SELECT kind, by_text FROM repo_last_op WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_optional(pool)
            .await
            .unwrap()
    }

    async fn latest_run(pool: &PgPool, repo_id: i64) -> (String, i64, i64, Option<String>) {
        sqlx::query_as(
            "SELECT outcome, archives_removed, bytes_freed, detail FROM repo_maintenance_runs \
             WHERE repo_id = $1 ORDER BY id DESC LIMIT 1",
        )
        .bind(repo_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn report_names(pool: &PgPool, repo_id: i64) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT archive_name FROM backup_reports WHERE repo_id = $1 ORDER BY archive_name",
        )
        .bind(repo_id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_when_an_archive_vanishes_during_the_check() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-during-check", &["a-1", "a-2"]).await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        // Somebody deletes a-2 over the append-only connection while the
        // check is still running.
        tokio::fs::write(borg.dir.path().join("check_removes"), "a-2")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert!(FakeRepo::ran(&calls, "check"), "{calls:?}");
        for writing in ["delete", "prune", "compact"] {
            assert!(
                !FakeRepo::ran(&calls, writing),
                "{writing} must not run: {calls:?}"
            );
        }
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped");
        assert!(detail.unwrap().contains("a-2"));
    }

    /// Runs maintenance while whoever holds the agents' key makes an archive
    /// up, during the `during` that reads `hook`, which the prune would take
    /// for one of the schedule's. The run has to stop before its next write.
    /// Returns how many archives it removed.
    async fn run_while_an_archive_is_made_up(during: &str, hook: &str) -> i64 {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-planted", &["a-1", "a-2"]).await;
        let schedule_id = add_schedule(&pool, repo_id, "ao-planted-host").await;
        queue_deletion(&pool, repo_id, "a-2").await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        let planted = format!("ao-planted-host-s{schedule_id}-2026-11-03T02:00:00\n");
        let hook = borg.dir.path().join(hook);
        tokio::fs::write(hook, &planted).await.unwrap();

        let (_app, state) = build_test_app_with_state(pool.clone());
        run_maintenance(&state, repo_id).await;

        assert_nothing_written_after(&borg.calls().await, during);
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped", "{detail:?}");
        assert!(detail.is_some_and(|d| d.contains(planted.trim())));
        removed
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_when_an_archive_no_run_wrote_appears() {
        let during_check = run_while_an_archive_is_made_up("check", "check_adds").await;
        assert_eq!(during_check, 0);
        let during_delete = run_while_an_archive_is_made_up("delete", "delete_replaces").await;
        assert_eq!(during_delete, 1, "only the queued deletion was carried out");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_without_writing_when_archives_vanished() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-vanished", &["a-1", "a-2"]).await;
        // a-2 was deleted over the append-only connection.
        let borg = FakeRepo::new(&["a-1"]).await;
        queue_deletion(&pool, repo_id, "a-1").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert!(FakeRepo::ran(&calls, "list"), "{calls:?}");
        for writing in ["check", "delete", "prune", "compact"] {
            assert!(
                !FakeRepo::ran(&calls, writing),
                "{writing} ran although archives had vanished: {calls:?}"
            );
        }
        assert_eq!(
            borg.archives().await,
            vec!["a-1"],
            "nothing was removed from the repository"
        );

        let (outcome, removed, freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped");
        assert_eq!((removed, freed), (0, 0));
        assert!(detail.unwrap().contains("a-2"));
        assert_eq!(
            last_op(&pool, repo_id).await,
            Some(("maintenance".to_owned(), "test".to_owned())),
            "a run is the repository's last operation, whatever its outcome"
        );

        let stopped: Option<Timestamp> =
            sqlx::query_scalar("SELECT stopped_at FROM repo_maintenance WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(stopped.is_some());
        let next: Option<Timestamp> =
            sqlx::query_scalar("SELECT next_run_at FROM repo_maintenance WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(next.is_none(), "a stopped repository has no next run");
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-1", "a-2"],
            "records are kept"
        );
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued, 1, "the queued deletion is still queued");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_deletes_queued_archives_prunes_and_compacts() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-ok", &["a-1", "a-2", "a-3"]).await;
        let borg = FakeRepo::new(&["a-1", "a-2", "a-3"]).await;
        // The retention prunes a-1; a user queued a-2.
        tokio::fs::write(borg.dir.path().join("prune_victims"), "a-1\n")
            .await
            .unwrap();
        queue_deletion(&pool, repo_id, "a-2").await;
        let schedule_id = add_schedule(&pool, repo_id, "ao-ok-host").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        let position = |sub: &str| {
            calls
                .iter()
                .position(|c| c.split_whitespace().next() == Some(sub))
                .unwrap_or_else(|| panic!("{sub} never ran: {calls:?}"))
        };
        assert!(position("list") < position("check"));
        assert!(position("check") < position("delete"));
        assert!(position("delete") < position("prune"));
        assert!(position("prune") < position("compact"));
        // The schedule prunes the archives it wrote, and archives from before
        // schedule ids are pruned on their own with the most any schedule keeps.
        let scheduled = format!("-a ao-ok-host-s{schedule_id}-*");
        for glob in [
            scheduled.as_str(),
            "-a ao-ok-host-[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]T*",
        ] {
            assert!(
                calls.iter().any(|c| c.starts_with("prune ")
                    && c.contains(glob)
                    && c.contains("--keep-daily 7")),
                "no prune with {glob}: {calls:?}"
            );
        }

        assert_eq!(borg.archives().await, vec!["a-3"]);
        assert_eq!(report_names(&pool, repo_id).await, vec!["a-3"]);
        let (outcome, removed, freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        assert_eq!(removed, 2);
        assert_eq!(freed, 1_000_000_000);
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued, 0);
        let next: Option<Timestamp> =
            sqlx::query_scalar("SELECT next_run_at FROM repo_maintenance WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(next.is_some_and(|t| t > Timestamp::now()));
    }

    async fn mark_incomplete(pool: &PgPool, repo_id: i64, archive: &str) {
        sqlx::query(
            "UPDATE backup_reports SET incomplete = true WHERE repo_id = $1 AND archive_name = $2",
        )
        .bind(repo_id)
        .bind(archive)
        .execute(pool)
        .await
        .unwrap();
    }

    /// The globs of the prunes among `calls`.
    fn pruned_globs(calls: &[String]) -> Vec<&str> {
        calls
            .iter()
            .filter(|call| call.starts_with("prune "))
            .filter_map(|call| {
                call.split_whitespace()
                    .skip_while(|arg| *arg != "-a")
                    .nth(1)
            })
            .collect()
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_sets_an_incomplete_archive_aside_and_prunes_it_on_its_own() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-incomplete", &["a-1", "a-2"]).await;
        add_schedule(&pool, repo_id, "ao-incomplete-host").await;
        mark_incomplete(&pool, repo_id, "a-2").await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        assert_eq!(borg.archives().await, vec!["a-1", "incomplete:a-2"]);
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-1", "incomplete:a-2"]
        );
        let calls = borg.calls().await;
        let (set_aside, complete): (Vec<&str>, Vec<&str>) = pruned_globs(&calls)
            .into_iter()
            .partition(|glob| glob.starts_with("incomplete:"));
        assert_eq!(complete.len(), 2, "{calls:?}");
        assert_eq!(set_aside.len(), 2, "{calls:?}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_prunes_nothing_while_an_incomplete_archive_looks_complete() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-unmarked", &["a-1", "a-2"]).await;
        add_schedule(&pool, repo_id, "ao-unmarked-host").await;
        mark_incomplete(&pool, repo_id, "a-2").await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        tokio::fs::write(borg.dir.path().join("rename_exit"), "2")
            .await
            .unwrap();
        // Nor is there an archive under the new name already.
        tokio::fs::write(borg.dir.path().join("info_exit"), "2")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert!(!FakeRepo::ran(&calls, "prune"), "{calls:?}");
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed");
        assert_eq!(removed, 0);
        assert!(detail.is_some_and(|d| d.contains("nothing was pruned")));
        assert_eq!(borg.archives().await, vec!["a-1", "a-2"]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_reports_a_failed_delete_and_keeps_the_deletion_queued() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-del", &["a-1", "a-2"]).await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        tokio::fs::write(borg.dir.path().join("delete_exit"), "2")
            .await
            .unwrap();
        queue_deletion(&pool, repo_id, "a-2").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, removed, _freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed", "{detail:?}");
        assert_eq!(removed, 0);
        assert!(detail.is_some_and(|d| d.contains("a-2")));
        assert_eq!(borg.archives().await, vec!["a-1", "a-2"]);
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued, 1, "a deletion that failed stays queued");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_reports_a_failed_prune_and_a_failed_compact() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-prune", &["a-1"]).await;
        add_schedule(&pool, repo_id, "ao-prune-host").await;
        let borg = FakeRepo::new(&["a-1"]).await;
        for failing in ["prune_exit", "compact_exit"] {
            tokio::fs::write(borg.dir.path().join(failing), "2")
                .await
                .unwrap();
        }
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _removed, freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed", "{detail:?}");
        assert_eq!(freed, 0);
        let detail = detail.unwrap();
        assert!(detail.contains("borg prune failed"), "{detail}");
        assert!(detail.contains("borg compact failed"), "{detail}");
        let calls = borg.calls().await;
        assert!(FakeRepo::ran(&calls, "compact"), "{calls:?}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_reports_a_prune_borg_could_not_be_started_for_and_still_compacts() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-prune-spawn", &["a-1"]).await;
        // The hostname goes only into prune's archive glob, and Linux refuses
        // to start a program with an argument longer than 128 KiB.
        let hostname = "h".repeat(140_000);
        sqlx::query("UPDATE agents SET hostname = $1 WHERE hostname = 'ao-prune-spawn-host'")
            .bind(&hostname)
            .execute(&pool)
            .await
            .unwrap();
        add_schedule(&pool, repo_id, &hostname).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _removed, freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed", "{detail:?}");
        assert!(freed > 0, "compact still ran: {detail:?}");
        let detail = detail.unwrap();
        assert!(detail.starts_with(&hostname), "{detail:.200}");
        assert!(detail.contains("failed to run borg"), "{detail:.200}");
        let calls = borg.calls().await;
        assert!(!FakeRepo::ran(&calls, "prune"), "{calls:?}");
        assert!(FakeRepo::ran(&calls, "compact"), "{calls:?}");
        assert_eq!(borg.archives().await, vec!["a-1"]);
    }

    async fn borg_id(pool: &PgPool, repo_id: i64, name: &str) -> Option<String> {
        sqlx::query_scalar("SELECT borg_id FROM archives WHERE repo_id = $1 AND name = $2")
            .bind(repo_id)
            .bind(name)
            .fetch_optional(pool)
            .await
            .unwrap()
            .flatten()
    }

    /// Records `id` as the borg id Assimilate knows `name` by.
    async fn record_id(pool: &PgPool, repo_id: i64, name: &str, id: &str) {
        sqlx::query(
            "INSERT INTO archives (repo_id, name, borg_id) VALUES ($1, $2, $3) ON CONFLICT \
             (repo_id, name) DO UPDATE SET borg_id = $3",
        )
        .bind(repo_id)
        .bind(name)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }

    fn assert_nothing_written_after(calls: &[String], last: &str) {
        let after = calls
            .iter()
            .rposition(|c| c.split_whitespace().next() == Some(last))
            .unwrap_or_else(|| panic!("{last} never ran: {calls:?}"));
        for writing in ["delete", "prune", "compact"] {
            assert!(
                !calls
                    .iter()
                    .skip(after)
                    .skip(1)
                    .any(|c| c.split_whitespace().next() == Some(writing)),
                "{writing} ran after {last}: {calls:?}"
            );
        }
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_records_archive_ids_the_first_time_without_flagging_anything() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-first-ids", &["a-1", "a-2"]).await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        assert_eq!(vanished(&pool, repo_id).await, Vec::<String>::new());
        for name in ["a-1", "a-2"] {
            let id = borg_id(&pool, repo_id, name).await;
            assert!(
                id.as_ref().is_some_and(|id| id.len() == 64),
                "{name}: {id:?}"
            );
        }
        assert!(FakeRepo::ran(&borg.calls().await, "compact"));
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_when_an_archive_was_replaced_under_its_name() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-replaced", &["a-1", "a-2"]).await;
        add_schedule(&pool, repo_id, "ao-replaced-host").await;
        // a-2 was deleted over the append-only connection and junk created
        // under its name: borg lists it with an id other than the recorded one.
        record_id(&pool, repo_id, "a-2", &"0".repeat(64)).await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        for writing in ["check", "delete", "prune", "compact"] {
            assert!(
                !FakeRepo::ran(&calls, writing),
                "{writing} ran although an archive was replaced: {calls:?}"
            );
        }
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped");
        assert!(detail.unwrap().contains("a-2"));
        assert_eq!(vanished(&pool, repo_id).await, vec!["a-2"]);
        assert_eq!(report_names(&pool, repo_id).await, vec!["a-1", "a-2"]);
        assert_eq!(
            borg_id(&pool, repo_id, "a-2").await,
            Some("0".repeat(64)),
            "the recorded id is the evidence, and is kept"
        );

        // A sync sees the same and does not take the junk for the archive.
        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();
        assert_eq!(vanished(&pool, repo_id).await, vec!["a-2"]);
        assert_eq!(borg_id(&pool, repo_id, "a-2").await, Some("0".repeat(64)));
    }

    /// The id a-2 had when Assimilate recorded it, before it was replaced.
    fn original_a_2_id() -> String {
        "0".repeat(64)
    }

    /// An append-only repository whose a-2 a user queued for deletion and
    /// that was then replaced under its name: borg lists it with an id other
    /// than the recorded one.
    async fn a_2_replaced_while_queued(pool: &PgPool, name: &str) -> (i64, FakeRepo) {
        let repo_id = append_only_repo(pool, name, &["a-1", "a-2"]).await;
        add_schedule(pool, repo_id, &format!("{name}-host")).await;
        record_id(pool, repo_id, "a-2", &original_a_2_id()).await;
        queue_deletion(pool, repo_id, "a-2").await;
        (repo_id, FakeRepo::new(&["a-1", "a-2"]).await)
    }

    /// a-2 is marked vanished, and its records, recorded id and queued
    /// deletion are all kept.
    async fn assert_a_2_kept_as_replaced(pool: &PgPool, repo_id: i64, recorded: &str) {
        assert_eq!(vanished(pool, repo_id).await, vec!["a-2"]);
        assert!(
            report_names(pool, repo_id)
                .await
                .contains(&"a-2".to_owned())
        );
        assert_eq!(
            borg_id(pool, repo_id, "a-2").await.as_deref(),
            Some(recorded),
            "the recorded id is the evidence, and is kept"
        );
        let queued: Vec<String> = server::db::append_only::list_pending_deletions(pool, repo_id)
            .await
            .unwrap()
            .into_iter()
            .map(|pending| pending.archive_name)
            .collect();
        assert_eq!(queued, vec!["a-2"], "the queued deletion stays queued");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_when_an_archive_queued_for_deletion_was_replaced() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let (repo_id, borg) = a_2_replaced_while_queued(&pool, "ao-queued-replaced").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        for writing in ["check", "delete", "prune", "compact"] {
            assert!(
                !FakeRepo::ran(&calls, writing),
                "{writing} ran although a queued archive was replaced: {calls:?}"
            );
        }
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped", "{detail:?}");
        assert_eq!(removed, 0);
        assert!(detail.unwrap().contains("a-2"));
        assert_eq!(borg.archives().await, vec!["a-1", "a-2"]);
        assert_a_2_kept_as_replaced(&pool, repo_id, &original_a_2_id()).await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_marks_an_archive_queued_for_deletion_that_was_replaced() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let (repo_id, borg) = a_2_replaced_while_queued(&pool, "ao-sync-queued-replaced").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();
        assert_a_2_kept_as_replaced(&pool, repo_id, &original_a_2_id()).await;

        // A full sync imports what it lists, but not the junk over a-2.
        server::api::repos::sync_existing_archives(
            &state.pool,
            &state.encryption_key,
            repo_id,
            &state.ui_broadcast,
            &state.background_task_tracker,
            &state.task_registry,
        )
        .await
        .unwrap();
        let calls = borg.calls().await;
        let read = |name: &str| {
            calls
                .iter()
                .any(|c| c.starts_with("info ") && c.ends_with(name))
        };
        assert!(read("::a-1") && !read("::a-2"), "{calls:?}");
        assert_a_2_kept_as_replaced(&pool, repo_id, &original_a_2_id()).await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_does_not_delete_a_queued_archive_replaced_during_the_run() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-replaced-mid-run", &["a-1", "a-2"]).await;
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        queue_deletion(&pool, repo_id, "a-1").await;
        queue_deletion(&pool, repo_id, "a-2").await;
        // While a-1 is deleted, after the last look, somebody replaces a-2.
        tokio::fs::write(borg.dir.path().join("delete_replaces"), "a-2")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        let deletes: Vec<&String> = calls.iter().filter(|c| c.starts_with("delete ")).collect();
        assert_eq!(deletes.len(), 1, "{calls:?}");
        assert!(deletes.iter().all(|c| c.ends_with("::a-1")), "{calls:?}");
        assert_nothing_written_after(&calls, "delete");
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped", "{detail:?}");
        assert_eq!(removed, 1, "the deletion of a-1 was carried out");
        assert!(detail.unwrap().contains("a-2"));
        // The first look recorded the id a-2 had then.
        let first_seen = borg_id(&pool, repo_id, "a-2").await.unwrap();
        assert_ne!(first_seen, format!("{:064}", 1));
        assert_a_2_kept_as_replaced(&pool, repo_id, &first_seen).await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_does_not_forget_an_already_gone_queued_archive_recreated_during_the_run() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        // An earlier run deleted a-2 but died before forgetting its record
        // and its queued deletion, so it is gone when this run first looks.
        let repo_id = append_only_repo(&pool, "ao-gone-recreated", &["a-1", "a-2"]).await;
        record_id(&pool, repo_id, "a-2", &original_a_2_id()).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        queue_deletion(&pool, repo_id, "a-1").await;
        queue_deletion(&pool, repo_id, "a-2").await;
        // While a-1 is deleted, after the last look, somebody creates another
        // archive under a-2's name.
        tokio::fs::write(borg.dir.path().join("delete_replaces"), "a-2")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert_nothing_written_after(&calls, "delete");
        assert!(
            calls.last().is_some_and(|c| c.starts_with("list ")),
            "a look came before a-2's record was forgotten: {calls:?}"
        );
        let deleted: Vec<&str> = calls
            .iter()
            .filter_map(|c| c.strip_prefix("delete ")?.rsplit_once("::"))
            .map(|(_, archive)| archive)
            .collect();
        assert_eq!(deleted, vec!["a-1"], "only a-1 was deleted: {calls:?}");
        assert_eq!(borg.archives().await, vec!["a-2"]);
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!((outcome.as_str(), removed), ("stopped", 1), "{detail:?}");
        assert!(detail.is_some_and(|d| d.contains("a-2")));
        assert_a_2_kept_as_replaced(&pool, repo_id, &original_a_2_id()).await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_when_an_archive_vanishes_after_a_delete() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-mid-delete", &["a-1", "a-2", "a-3"]).await;
        add_schedule(&pool, repo_id, "ao-mid-delete-host").await;
        let borg = FakeRepo::new(&["a-1", "a-2", "a-3"]).await;
        queue_deletion(&pool, repo_id, "a-2").await;
        // Somebody deletes a-3 over the append-only connection while the
        // queued deletion runs, after the last look.
        tokio::fs::write(borg.dir.path().join("delete_also_removes"), "a-3")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert_nothing_written_after(&calls, "delete");
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped", "{detail:?}");
        assert_eq!(removed, 1, "the queued deletion was carried out");
        assert!(detail.unwrap().contains("a-3"));
        assert_eq!(vanished(&pool, repo_id).await, vec!["a-3"]);
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-1", "a-3"],
            "the record of the archive that vanished is kept"
        );
    }

    /// Runs maintenance on a repository holding a-1, a-2 and a-3, with no
    /// schedule writing there (so nothing is pruned) and `queued` waiting to
    /// be deleted, while somebody deletes a-3 over the append-only connection
    /// during the first queued deletion. Returns the borg calls made.
    async fn run_while_a_3_vanishes_behind_a_delete(
        pool: &PgPool,
        name: &str,
        queued: &[&str],
    ) -> (i64, Vec<String>) {
        let repo_id = append_only_repo(pool, name, &["a-1", "a-2", "a-3"]).await;
        let borg = FakeRepo::new(&["a-1", "a-2", "a-3"]).await;
        sqlx::query(
            "INSERT INTO repo_pending_deletions (repo_id, archive_name, due_at) SELECT $1, \
             UNNEST($2::text[]), NOW()",
        )
        .bind(repo_id)
        .bind(queued)
        .execute(pool)
        .await
        .unwrap();
        tokio::fs::write(borg.dir.path().join("delete_also_removes"), "a-3")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert_nothing_written_after(&calls, "delete");
        assert_eq!(
            calls.iter().filter(|c| c.starts_with("delete ")).count(),
            1,
            "only the first queued deletion was carried out: {calls:?}"
        );
        assert!(!FakeRepo::ran(&calls, "compact"), "{calls:?}");
        let (outcome, removed, bytes_freed, detail) = latest_run(pool, repo_id).await;
        assert_eq!(outcome, "stopped", "{detail:?}");
        assert_eq!((removed, bytes_freed), (1, 0), "a-1 was deleted");
        let detail = detail.unwrap();
        assert!(
            detail.contains("a-3") && !detail.contains("a-1"),
            "{detail}"
        );
        assert_eq!(vanished(pool, repo_id).await, vec!["a-3"]);
        (repo_id, calls)
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_before_the_next_queued_deletion_when_an_archive_vanishes() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;

        let (repo_id, _) =
            run_while_a_3_vanishes_behind_a_delete(&pool, "ao-next-queued", &["a-1", "a-2"]).await;

        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-2", "a-3"],
            "the deleted archive is forgotten; the vanished and the still queued ones are kept"
        );
        let still_queued: Vec<String> = sqlx::query_scalar(
            "SELECT archive_name FROM repo_pending_deletions WHERE repo_id = $1",
        )
        .bind(repo_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(still_queued, vec!["a-2"], "a-2's deletion stays queued");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_before_compacting_when_an_archive_vanishes() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;

        let (repo_id, calls) =
            run_while_a_3_vanishes_behind_a_delete(&pool, "ao-before-compact", &["a-1"]).await;

        assert!(!FakeRepo::ran(&calls, "prune"), "{calls:?}");
        assert!(
            calls.last().is_some_and(|c| c.starts_with("list ")),
            "the last look came after the delete: {calls:?}"
        );
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-2", "a-3"],
            "the deleted archive is forgotten; the vanished one is kept"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_stops_when_an_archive_the_prune_kept_vanishes() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-mid-prune", &["a-1", "a-2", "a-3"]).await;
        add_schedule(&pool, repo_id, "ao-mid-prune-host").await;
        let borg = FakeRepo::new(&["a-1", "a-2", "a-3"]).await;
        // The prune removes a-1 and says so; a-3 goes meanwhile, unexplained.
        tokio::fs::write(borg.dir.path().join("prune_victims"), "a-1\n")
            .await
            .unwrap();
        tokio::fs::write(borg.dir.path().join("prune_also_removes"), "a-3")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert_nothing_written_after(&calls, "prune");
        assert!(!FakeRepo::ran(&calls, "compact"), "{calls:?}");
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped", "{detail:?}");
        assert_eq!(removed, 1, "the prune removed a-1");
        let detail = detail.unwrap();
        assert!(
            detail.contains("a-3") && !detail.contains("a-1"),
            "{detail}"
        );
        assert_eq!(vanished(&pool, repo_id).await, vec!["a-3"]);
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-2", "a-3"],
            "what the prune removed is forgotten; what vanished is kept"
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_still_runs_when_it_cannot_record_its_own_history(pool: PgPool) {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let repo_id = append_only_repo(&pool, "ao-nohistory", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        sqlx::query("DROP TABLE repo_maintenance_runs")
            .execute(&pool)
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert!(FakeRepo::ran(&calls, "compact"), "{calls:?}");
        let next: Option<Timestamp> =
            sqlx::query_scalar("SELECT next_run_at FROM repo_maintenance WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(next.is_some(), "the next run is still scheduled");
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn the_scheduler_does_nothing_when_it_cannot_read_the_schedules(pool: PgPool) {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        append_only_repo(&pool, "ao-noschedule", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        sqlx::query("DROP TABLE repo_maintenance CASCADE")
            .execute(&pool)
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::maintenance::run_due(&state).await;

        assert_eq!(borg.calls().await, Vec::<String>::new());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn the_scheduler_leaves_a_repository_it_cannot_claim_for_the_next_tick(pool: PgPool) {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let repo_id = append_only_repo(&pool, "ao-noclaim", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        sqlx::query("UPDATE repo_maintenance SET next_run_at = NOW() - INTERVAL '1 hour'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "CREATE FUNCTION refuse_claims() RETURNS trigger AS $$ BEGIN RAISE EXCEPTION 'claims \
             refused'; END $$ LANGUAGE plpgsql",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER refuse_claims BEFORE UPDATE ON repo_maintenance FOR EACH ROW EXECUTE \
             FUNCTION refuse_claims()",
        )
        .execute(&pool)
        .await
        .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::maintenance::run_due(&state).await;
        assert!(
            state
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_secs(5))
                .await
        );

        assert_eq!(
            borg.calls().await,
            Vec::<String>::new(),
            "nothing ran for {repo_id}"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_scheduler_starts_only_the_maintenance_that_is_due() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let due = append_only_repo(&pool, "ao-due", &["a-1"]).await;
        let later = append_only_repo(&pool, "ao-later", &["b-1"]).await;
        let _borg = FakeRepo::new(&["a-1"]).await;
        sqlx::query(
            "UPDATE repo_maintenance SET next_run_at = CASE WHEN repo_id = $1 THEN NOW() - \
             INTERVAL '1 hour' ELSE NOW() + INTERVAL '1 day' END",
        )
        .bind(due)
        .execute(&pool)
        .await
        .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::maintenance::run_due(&state).await;
        assert!(
            state
                .background_task_tracker
                .wait_until_idle(std::time::Duration::from_mins(1))
                .await
        );

        let (outcome, _removed, _freed, detail) = latest_run(&pool, due).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        let runs: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_maintenance_runs WHERE repo_id = $1")
                .bind(later)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(runs, 0, "a repository that is not due is left alone");
        let next: Option<Timestamp> =
            sqlx::query_scalar("SELECT next_run_at FROM repo_maintenance WHERE repo_id = $1")
                .bind(due)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(next.is_some_and(|t| t > Timestamp::now()));
    }

    /// Queues a deletion whose waiting time is over.
    async fn queue_deletion(pool: &PgPool, repo_id: i64, archive: &str) {
        sqlx::query(
            "INSERT INTO repo_pending_deletions (repo_id, archive_name, due_at)
             VALUES ($1, $2, NOW())",
        )
        .bind(repo_id)
        .bind(archive)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_queued_deletion_for_an_archive_that_is_already_gone_is_simply_dropped() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-ghost", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        queue_deletion(&pool, repo_id, "ghost").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, removed, _freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        assert_eq!(removed, 0);
        assert!(
            !FakeRepo::ran(&borg.calls().await, "delete"),
            "nothing to delete"
        );
        let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(queued, 0);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_finishes_even_when_refreshing_the_archive_list_fails() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-refresh", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        // Only the refresh afterwards lists with a lock wait of a minute.
        tokio::fs::write(borg.dir.path().join("refresh_exit"), "2")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _removed, _freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        // The refresh did fail: it listed, and never got as far as reading
        // an archive.
        let calls = borg.calls().await;
        assert!(
            calls
                .iter()
                .any(|c| c.starts_with("list ") && c.contains("--lock-wait 60 ")),
            "{calls:?}"
        );
        assert!(!FakeRepo::ran(&calls, "info"), "{calls:?}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_archive_maintenance_deleted_is_forgotten_even_if_the_run_dies_right_after() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-crash", &["keep", "drop"]).await;
        let borg = FakeRepo::new(&["keep", "drop"]).await;
        queue_deletion(&pool, repo_id, "drop").await;
        // Whatever lists the repository after the delete fails, as if the
        // server went down at that moment.
        tokio::fs::write(borg.dir.path().join("fail_lists_after_delete"), "")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        assert_eq!(borg.archives().await, vec!["keep"]);
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["keep"],
            "no record is left of an archive Assimilate deleted itself"
        );
        // So the next run does not mistake it for one that vanished.
        let (outcome, _removed, _freed, detail) = latest_run(&pool, repo_id).await;
        assert_ne!(outcome, "stopped", "{detail:?}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_borg_failure_that_names_a_cause_keeps_that_cause() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-lock", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        queue_deletion(&pool, repo_id, "a-1").await;
        tokio::fs::write(borg.dir.path().join("delete_exit"), "1")
            .await
            .unwrap();
        // Exit code 1 is a warning to maintenance, so use a failure code with
        // a message that borg classifies as a connection problem.
        tokio::fs::write(borg.dir.path().join("delete_exit"), "2")
            .await
            .unwrap();
        tokio::fs::write(
            borg.dir.path().join("delete_stderr"),
            "ssh: connect to host backup.lan port 22: Connection refused\n",
        )
        .await
        .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _removed, _freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed");
        assert!(
            detail.is_some_and(|d| d.contains("SSH connection failed")),
            "the classified cause is reported as it is"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_connects_with_the_maintenance_key_and_not_the_ssh_agent() {
        let _borg_lock = borg_binary_lock().await;
        let keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-key", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        // SAFETY: serialised by the borg binary lock.
        unsafe { std::env::set_var("SSH_AUTH_SOCK", "/tmp/agent-with-the-restricted-key") };
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        // SAFETY: as above.
        unsafe { std::env::remove_var("SSH_AUTH_SOCK") };
        let env_log = borg.read("env.log").await;
        let lines: Vec<&str> = env_log.lines().collect();
        // The runs's own commands: the look at the repository first, then
        // everything that writes. The archive-list refresh afterwards only
        // reads, and uses the agents' key like every other sync.
        let privileged: Vec<&&str> = lines
            .iter()
            .enumerate()
            .filter(|(i, line)| {
                *i == 0
                    || ["check ", "delete ", "prune ", "compact "]
                        .iter()
                        .any(|s| line.starts_with(s))
            })
            .map(|(_, line)| line)
            .collect();
        assert!(privileged.len() >= 3, "{lines:?}");
        for line in privileged {
            assert!(line.contains("id_ed25519_maintenance"), "{line}");
            assert!(line.contains("IdentitiesOnly=yes"), "{line}");
            assert!(line.contains("IdentityAgent=none"), "{line}");
            assert!(line.contains("SSH_AUTH_SOCK=unset"), "{line}");
        }
        assert!(
            tokio::fs::try_exists(keys.dir.path().join("id_ed25519_maintenance"))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_does_not_prune_when_the_check_fails() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-check", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        tokio::fs::write(borg.dir.path().join("check_exit"), "2")
            .await
            .unwrap();
        queue_deletion(&pool, repo_id, "a-1").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        for writing in ["delete", "prune", "compact"] {
            assert!(
                !FakeRepo::ran(&calls, writing),
                "{writing} ran after a failed check"
            );
        }
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "check_failed");
        assert!(detail.unwrap().contains("fake check failure"));
        let stopped: Option<Timestamp> =
            sqlx::query_scalar("SELECT stopped_at FROM repo_maintenance WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            stopped.is_none(),
            "a failed check does not stop the schedule"
        );
    }

    /// Unlike borg's other commands, a check without `--repair` ends with
    /// exit code 1 because of damage, not of something harmless.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_does_not_prune_when_the_check_finds_damage() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-damage", &["a-1"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        tokio::fs::write(borg.dir.path().join("check_exit"), "1")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "check_failed", "{detail:?}");
        assert!(detail.unwrap().contains("fake check failure"));
        let passed: Vec<bool> =
            sqlx::query_scalar("SELECT success FROM check_results WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(passed, [false], "the damage counts as a failed check");
        let calls = borg.calls().await;
        assert!(!FakeRepo::ran(&calls, "prune"), "{calls:?}");
        assert!(!FakeRepo::ran(&calls, "compact"), "{calls:?}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_skips_the_check_when_it_is_off() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-nocheck", &["a-1"]).await;
        sqlx::query("UPDATE repo_maintenance SET check_before_prune = false WHERE repo_id = $1")
            .bind(repo_id)
            .execute(&pool)
            .await
            .unwrap();
        let borg = FakeRepo::new(&["a-1"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert!(!FakeRepo::ran(&calls, "check"), "{calls:?}");
        assert!(FakeRepo::ran(&calls, "compact"), "{calls:?}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn maintenance_refuses_an_empty_listing_for_a_repository_with_records() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-empty", &["a-1"]).await;
        let borg = FakeRepo::new(&[]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert!(
            !FakeRepo::ran(&calls, "prune") && !FakeRepo::ran(&calls, "compact"),
            "{calls:?}"
        );
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed");
        assert!(detail.unwrap().contains("refusing"));
        assert_eq!(report_names(&pool, repo_id).await, vec!["a-1"]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_maintenance_run_that_did_not_end_ok_sends_an_alert() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-alert", &["a-1"]).await;
        let _borg = FakeRepo::new(&[]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        let channel_id: i64 = sqlx::query_scalar(
            "INSERT INTO notification_channels (name, channel_type, config) VALUES ('hook', \
             'webhook', $1) RETURNING id",
        )
        .bind(json!({ "url": "https://hooks.example.com/notify" }))
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO notification_rules (channel_id, event_type) VALUES ($1, 'check_failed')",
        )
        .bind(channel_id)
        .execute(&pool)
        .await
        .unwrap();

        // The run ends `failed`: borg lists nothing for a repository with records.
        run_maintenance(&state, repo_id).await;

        // Delivery is attempted in the background; whether the webhook answers
        // does not matter, the attempt is recorded either way.
        let mut payload = None;
        for _ in 0..300 {
            payload = sqlx::query_scalar::<_, Value>(
                "SELECT payload FROM notification_deliveries WHERE channel_id = $1 AND event_type \
                 = 'check_failed'",
            )
            .bind(channel_id)
            .fetch_optional(&pool)
            .await
            .unwrap();
            if payload.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let payload = payload.expect("the alert was sent to the channel");
        assert_eq!(at(&payload, "/repo_name"), "ao-alert");
        assert!(
            at(&payload, "/error_message")
                .as_str()
                .unwrap()
                .starts_with("maintenance failed:"),
            "{payload}"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_append_only_endpoints_refuse_a_user_who_is_not_an_admin() {
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-guarded", &["a-1"]).await;
        let viewer = insert_viewer_only_session(&pool, "ao-viewer").await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let base = format!("/api/repos/{repo_id}");
        let calls = [
            ("GET", format!("{base}/append-only"), None),
            (
                "PUT",
                format!("{base}/append-only"),
                Some(json!({ "enabled": false })),
            ),
            ("POST", format!("{base}/append-only/check"), None),
            (
                "POST",
                format!("{base}/append-only/reapply"),
                Some(json!({ "password": null })),
            ),
            (
                "PUT",
                format!("{base}/append-only/maintenance"),
                Some(json!({ "cron_expression": "30 4 * * 0", "check_before_prune": true })),
            ),
            (
                "PUT",
                format!("{base}/append-only/maintenance/snapshot"),
                Some(json!({ "login": null })),
            ),
            (
                "POST",
                format!("{base}/append-only/maintenance/snapshot"),
                Some(json!({ "ssh_host": "nas", "ssh_port": 22, "ssh_user": "snap" })),
            ),
            ("POST", format!("{base}/append-only/maintenance/run"), None),
            (
                "POST",
                format!("{base}/append-only/maintenance/resume"),
                None,
            ),
            (
                "POST",
                format!("{base}/append-only/undo-deletes/plan"),
                None,
            ),
            (
                "POST",
                format!("{base}/append-only/undo-deletes"),
                Some(json!({ "target_transaction": 5, "last_transaction": 9 })),
            ),
            (
                "POST",
                format!("{base}/append-only/undo-deletes/put-back"),
                None,
            ),
            (
                "DELETE",
                format!("{base}/append-only/undo-deletes/files"),
                None,
            ),
            ("DELETE", format!("{base}/archives/a-1/deletion"), None),
            (
                "POST",
                format!("{base}/archives/a-1/deletion/now"),
                Some(json!({ "current_password": "any" })),
            ),
        ];
        for (method, uri, body) in calls {
            let request = Request::builder()
                .uri(&uri)
                .method(method)
                .header("content-type", "application/json")
                .header("cookie", format!("session={viewer}"))
                .body(body.map_or_else(Body::empty, |value| {
                    Body::from(serde_json::to_vec(&value).unwrap())
                }))
                .unwrap();
            let resp = oneshot(&mut app, request).await;
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method} {uri}");
        }

        let logins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM append_only_logins")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(logins, 1, "a refused request changed nothing");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn undoing_deletes_needs_an_append_only_repository_and_an_undo_to_put_back() {
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-undo-refused", &["a-1"]).await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());
        let base = format!("/api/repos/{repo_id}/append-only/undo-deletes");

        let mut refusal = async |method: &str, path: &str| {
            let request = Request::builder()
                .uri(format!("{base}/{path}"))
                .method(method)
                .header("cookie", session_cookie())
                .body(Body::empty())
                .unwrap();
            let resp = oneshot(&mut app, request).await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "{method} {path}");
            at(&body_json(resp).await, "/error").to_string()
        };
        for (method, path) in [("POST", "put-back"), ("DELETE", "files")] {
            let error = refusal(method, path).await;
            assert!(error.contains("no files of an undo"), "{path}: {error}");
        }

        sqlx::query("DELETE FROM append_only_logins")
            .execute(&pool)
            .await
            .unwrap();
        let error = refusal("POST", "plan").await;
        assert!(error.contains("not turned on"), "{error}");
    }

    /// The archives that vanished were all there were, which a sync of any
    /// other repository takes for a borg that did not work.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_notices_that_every_archive_of_an_append_only_repository_vanished() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-all-gone", &["a-1", "a-2"]).await;
        let _borg = FakeRepo::new(&[]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();

        assert_eq!(vanished(&pool, repo_id).await, vec!["a-1", "a-2"]);
        assert_eq!(report_names(&pool, repo_id).await, vec!["a-1", "a-2"]);
        let settings = server::db::append_only::get_maintenance(&pool, repo_id)
            .await
            .unwrap()
            .unwrap();
        assert!(settings.stopped_at.is_some() && settings.next_run_at.is_none());

        run_maintenance(&state, repo_id).await;
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped", "{detail:?}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_rolled_back_repository_is_no_longer_vanished() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-rollback", &["a-1", "a-2"]).await;
        sqlx::query(
            "INSERT INTO repo_vanished_archives (repo_id, archive_name) VALUES ($1, 'a-2')",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
        // The admin rolled the repository back on the host: a-2 is listed again.
        let borg = FakeRepo::new(&["a-1", "a-2"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        assert!(FakeRepo::ran(&borg.calls().await, "compact"));
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn deleting_an_archive_only_queues_it_while_maintenance_is_stopped() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-delete", &["keep", "drop"]).await;
        stop_maintenance(&pool, repo_id).await;
        let borg = FakeRepo::new(&["keep", "drop"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());

        let resp = oneshot(
            &mut app,
            delete_request(&format!("/api/repos/{repo_id}/archives/drop")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        // The answer says it was queued, so a client that guessed otherwise can
        // correct itself.
        let body = body_json(resp).await;
        assert_eq!(body.get("queued"), Some(&json!(true)), "{body}");

        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(
            borg.calls().await,
            Vec::<String>::new(),
            "nothing touches a repository whose maintenance is stopped"
        );
        let reason = waiting_reason(&pool, repo_id, "drop").await.unwrap();
        assert!(reason.contains("Maintenance is stopped"), "{reason}");
        assert_eq!(report_names(&pool, repo_id).await, vec!["drop", "keep"]);
        let queued: Vec<(String, Option<String>)> = sqlx::query_as(
            "SELECT archive_name, requested_by FROM repo_pending_deletions WHERE repo_id = $1",
        )
        .bind(repo_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            queued,
            vec![("drop".to_owned(), Some("integration-admin".to_owned()))]
        );

        // Deleting it again changes nothing.
        let resp = oneshot(
            &mut app,
            delete_request(&format!("/api/repos/{repo_id}/archives/drop")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 1);

        // An archive Assimilate has no record of cannot be queued.
        let resp = oneshot(
            &mut app,
            delete_request(&format!("/api/repos/{repo_id}/archives/nope")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    const IDLE: std::time::Duration = std::time::Duration::from_secs(60);

    async fn stop_maintenance(pool: &PgPool, repo_id: i64) {
        sqlx::query("UPDATE repo_maintenance SET stopped_at = NOW() WHERE repo_id = $1")
            .bind(repo_id)
            .execute(pool)
            .await
            .unwrap();
    }

    /// Why the queued deletion of `archive` waits; `None` if it is underway.
    async fn waiting_reason(pool: &PgPool, repo_id: i64, archive: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT waiting_reason FROM repo_pending_deletions WHERE repo_id = $1 AND \
             archive_name = $2",
        )
        .bind(repo_id)
        .bind(archive)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn queued_count(pool: &PgPool, repo_id: i64) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
            .bind(repo_id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// The kind and outcome of every run in the history, oldest first.
    async fn runs(pool: &PgPool, repo_id: i64) -> Vec<(String, String)> {
        sqlx::query_as(
            "SELECT kind, outcome FROM repo_maintenance_runs WHERE repo_id = $1 ORDER BY id",
        )
        .bind(repo_id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    fn deletion_run(outcome: &str) -> (String, String) {
        ("deletion".to_owned(), outcome.to_owned())
    }

    /// When maintenance is due next, ran last and was stopped.
    async fn schedule_state(
        pool: &PgPool,
        repo_id: i64,
    ) -> (Option<Timestamp>, Option<Timestamp>, Option<Timestamp>) {
        sqlx::query_as(
            "SELECT next_run_at, last_run_at, stopped_at FROM repo_maintenance WHERE repo_id = $1",
        )
        .bind(repo_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// The subcommands borg was called with, in order.
    async fn subcommands(borg: &FakeRepo) -> Vec<String> {
        borg.calls()
            .await
            .iter()
            .filter_map(|call| call.split_whitespace().next().map(str::to_owned))
            .collect()
    }

    async fn times_run(borg: &FakeRepo, subcommand: &str) -> usize {
        subcommands(borg)
            .await
            .iter()
            .filter(|ran| *ran == subcommand)
            .count()
    }

    async fn events(pool: &PgPool, repo_id: i64, event_type: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT message FROM system_events WHERE event_type = $1 AND repo_id = $2 ORDER BY id",
        )
        .bind(event_type)
        .bind(repo_id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn deleting_an_archive_of_an_append_only_repository_takes_effect_right_away() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-now", &["keep", "drop"]).await;
        sqlx::query(
            "UPDATE repo_maintenance SET check_before_prune = true, next_run_at = NOW() + \
             INTERVAL '3 days', last_run_at = NOW() - INTERVAL '4 days' WHERE repo_id = $1",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
        let scheduled = schedule_state(&pool, repo_id).await;
        let borg = FakeRepo::new(&["keep", "drop"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        let mut updates = state.ui_broadcast.subscribe();

        let resp = oneshot(
            &mut app,
            delete_request(&format!("/api/repos/{repo_id}/archives/drop")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let body = body_json(resp).await;
        assert_eq!(body.get("queued"), Some(&json!(false)), "{body}");
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(report_names(&pool, repo_id).await, ["keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
        let ran = subcommands(&borg).await;
        let writes = ran
            .iter()
            .position(|ran| ran == "delete")
            .expect("borg deletes");
        assert!(
            ran.iter().take(writes).all(|ran| ran == "list") && writes > 0,
            "it looks before it writes: {ran:?}"
        );
        assert_eq!(times_run(&borg, "compact").await, 1);
        for full_run_only in ["check", "prune"] {
            assert_eq!(times_run(&borg, full_run_only).await, 0, "{full_run_only}");
        }

        assert_eq!(runs(&pool, repo_id).await, [deletion_run("ok")]);
        let (_, removed, freed, _) = latest_run(&pool, repo_id).await;
        assert_eq!((removed, freed), (1, 1_000_000_000));
        assert_eq!(schedule_state(&pool, repo_id).await, scheduled);
        assert_eq!(last_op(&pool, repo_id).await, None);

        let mut ops = Vec::new();
        let mut deleted = Vec::new();
        while let Ok(update) = updates.try_recv() {
            match update {
                shared::protocol::ServerToUi::RepoOpChanged { op, .. } => {
                    ops.push(op.map(|op| op.kind));
                }
                shared::protocol::ServerToUi::ArchiveDeleted { archive_name, .. } => {
                    deleted.push(archive_name);
                }
                _ => {}
            }
        }
        assert_eq!(
            ops,
            [
                Some(shared::protocol::RepoOpKind::DeleteArchive),
                Some(shared::protocol::RepoOpKind::CompactRepo),
                None
            ]
        );
        assert_eq!(deleted, ["drop"]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn deletions_waiting_for_the_repository_are_carried_out_together() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-many", &["a", "b", "c", "keep"]).await;
        let borg = FakeRepo::new(&["a", "b", "c", "keep"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());

        // A backup, a check or anything else has the repository.
        let guard = state.repo_lock.acquire(repo_id).await;
        for archive in ["a", "b", "c"] {
            request_archive_delete(&mut app, repo_id, archive).await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(borg.calls().await, Vec::<String>::new());
        assert_eq!(queued_count(&pool, repo_id).await, 3);
        drop(guard);
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(times_run(&borg, "delete").await, 3);
        assert_eq!(times_run(&borg, "compact").await, 1);
        assert_eq!(
            runs(&pool, repo_id).await,
            [deletion_run("ok")],
            "the runs that found nothing left are not recorded"
        );
        assert!(state.repo_op_tracker.get(repo_id).await.is_none());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_asked_for_while_a_run_compacts_is_not_forgotten() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-late", &["first", "late", "keep"]).await;
        let borg = FakeRepo::new(&["first", "late", "keep"]).await;
        let gate = borg.dir.path().join("compact_gate");
        tokio::fs::write(&gate, "").await.unwrap();
        let (mut app, state) = build_test_app_with_state(pool.clone());

        request_archive_delete(&mut app, repo_id, "first").await;
        for _ in 0..600 {
            if times_run(&borg, "compact").await == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(times_run(&borg, "compact").await, 1);
        request_archive_delete(&mut app, repo_id, "late").await;
        assert_eq!(borg.archives().await, ["late", "keep"]);
        assert_eq!(waiting_reason(&pool, repo_id, "late").await, None);
        tokio::fs::remove_file(&gate).await.unwrap();
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
        assert_eq!(
            runs(&pool, repo_id).await,
            [deletion_run("ok"), deletion_run("ok")]
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_run_stops_before_it_writes_when_an_archive_vanished() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-gone-now", &["drop", "gone", "keep"]).await;
        sqlx::query("UPDATE repo_maintenance SET next_run_at = NOW() + INTERVAL '3 days'")
            .execute(&pool)
            .await
            .unwrap();
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());

        request_archive_delete(&mut app, repo_id, "drop").await;
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(subcommands(&borg).await, ["list"], "only the look ran");
        assert_eq!(runs(&pool, repo_id).await, [deletion_run("stopped")]);
        let (next, last, stopped) = schedule_state(&pool, repo_id).await;
        assert_eq!((next, last), (None, None));
        assert!(stopped.is_some(), "an admin has to look into it");
        let reason = waiting_reason(&pool, repo_id, "drop").await.unwrap();
        assert!(reason.contains("gone"), "{reason}");

        // Whatever is deleted now waits as well, without touching the
        // repository, until maintenance is resumed.
        request_archive_delete(&mut app, repo_id, "keep").await;
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(subcommands(&borg).await, ["list"]);
        assert_eq!(queued_count(&pool, repo_id).await, 2);

        let resumed = oneshot(
            &mut app,
            post_request_without_body(&format!(
                "/api/repos/{repo_id}/append-only/maintenance/resume"
            )),
        )
        .await;
        assert!(resumed.status().is_success(), "{}", resumed.status());
        run_maintenance(&state, repo_id).await;
        assert_eq!(borg.archives().await, Vec::<String>::new());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_run_that_waited_while_maintenance_was_stopped_writes_nothing() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-stopped-meanwhile", &["drop"]).await;
        let borg = FakeRepo::new(&["drop"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());

        let guard = state.repo_lock.acquire(repo_id).await;
        request_archive_delete(&mut app, repo_id, "drop").await;
        stop_maintenance(&pool, repo_id).await;
        drop(guard);
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.calls().await, Vec::<String>::new());
        assert_eq!(runs(&pool, repo_id).await, []);
        let reason = waiting_reason(&pool, repo_id, "drop").await.unwrap();
        assert!(reason.contains("Maintenance is stopped"), "{reason}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_borg_refuses_says_why_and_is_tried_again() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-refuses", &["one", "two", "keep"]).await;
        let borg = FakeRepo::new(&["one", "two", "keep"]).await;
        let refuses = borg.dir.path().join("delete_exit");
        tokio::fs::write(&refuses, "2").await.unwrap();
        let (mut app, state) = build_test_app_with_state(pool.clone());

        request_archive_delete(&mut app, repo_id, "one").await;
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(times_run(&borg, "compact").await, 0, "nothing to reclaim");
        assert_eq!(runs(&pool, repo_id).await, [deletion_run("failed")]);
        let status = body_json(
            oneshot(
                &mut app,
                get_request(&format!("/api/repos/{repo_id}/append-only")),
            )
            .await,
        )
        .await;
        let reason = at(&status, "/pending_deletions/0/waiting_reason");
        assert!(
            reason.as_str().unwrap().contains("fake delete failure"),
            "{status}"
        );
        assert_eq!(at(&status, "/recent_runs/0/kind"), "deletion");
        let failures = events(&pool, repo_id, "archive_delete_failed").await;
        assert_eq!(failures.len(), 1, "{failures:?}");
        assert!(failures.concat().contains("one: "), "{failures:?}");

        // The next deletion takes the one left waiting along.
        tokio::fs::remove_file(&refuses).await.unwrap();
        request_archive_delete(&mut app, repo_id, "two").await;
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_waits_when_the_repository_cannot_be_reached() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-unreachable", &["drop", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let unreachable = borg.dir.path().join("list_exit");
        tokio::fs::write(&unreachable, "2").await.unwrap();
        let (mut app, state) = build_test_app_with_state(pool.clone());

        request_archive_delete(&mut app, repo_id, "drop").await;
        state.background_task_tracker.assert_idle(IDLE).await;
        let reason = waiting_reason(&pool, repo_id, "drop").await.unwrap();
        assert!(reason.contains("fake list failure"), "{reason}");
        assert_eq!(
            events(&pool, repo_id, "archive_delete_failed").await.len(),
            1
        );

        // The scheduled run retries it.
        tokio::fs::remove_file(&unreachable).await.unwrap();
        run_maintenance(&state, repo_id).await;
        assert_eq!(borg.archives().await, ["keep"]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_failed_compact_or_refresh_after_a_deletion_does_not_bring_it_back() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-no-compact", &["drop", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        for file in ["compact_exit", "refresh_exit"] {
            tokio::fs::write(borg.dir.path().join(file), "2")
                .await
                .unwrap();
        }
        let (mut app, state) = build_test_app_with_state(pool.clone());

        request_archive_delete(&mut app, repo_id, "drop").await;
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(report_names(&pool, repo_id).await, ["keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
        assert_eq!(runs(&pool, repo_id).await, [deletion_run("failed")]);
        let failures = events(&pool, repo_id, "archive_compact_failed").await;
        assert_eq!(failures.len(), 1, "{failures:?}");
    }

    /// Has deletions on the repository wait for `days` from now on.
    async fn wait_before_deleting(app: &mut axum::Router, repo_id: i64, days: i32) {
        let resp = oneshot(app, set_deletion_delay(repo_id, days)).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let status = body_json(resp).await;
        assert_eq!(at(&status, "/maintenance/deletion_delay_days"), days);
    }

    fn set_deletion_delay(repo_id: i64, days: i32) -> Request<Body> {
        json_request(
            "PUT",
            &format!("/api/repos/{repo_id}/append-only/maintenance"),
            Some(json!({
                "cron_expression": "30 4 * * 0",
                "check_before_prune": true,
                "deletion_delay_days": days,
            })),
        )
    }

    /// A channel told about every event in `event_types`.
    async fn subscribe(pool: &PgPool, event_types: &[&str]) -> i64 {
        let channel_id: i64 = sqlx::query_scalar(
            "INSERT INTO notification_channels (name, channel_type, config) VALUES ('hook', \
             'webhook', $1) RETURNING id",
        )
        .bind(json!({ "url": "https://hooks.example.com/notify" }))
        .fetch_one(pool)
        .await
        .unwrap();
        for event_type in event_types {
            sqlx::query("INSERT INTO notification_rules (channel_id, event_type) VALUES ($1, $2)")
                .bind(channel_id)
                .bind(*event_type)
                .execute(pool)
                .await
                .unwrap();
        }
        channel_id
    }

    /// The type and message of what was sent to the channel, oldest first, once
    /// `count` were. Whether the webhook answers does not matter: an attempt is
    /// recorded either way.
    async fn sent(pool: &PgPool, channel_id: i64, count: usize) -> Vec<(String, String)> {
        for _ in 0..300 {
            let sent: Vec<(String, String)> = sqlx::query_as(
                "SELECT event_type, payload->>'error_message' FROM notification_deliveries WHERE \
                 channel_id = $1 ORDER BY id",
            )
            .bind(channel_id)
            .fetch_all(pool)
            .await
            .unwrap();
            if sent.len() >= count {
                return sent;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("fewer than {count} notifications were sent");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_requested_deletion_is_told_to_the_channels() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        set_admin_password(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-told", &["drop", "keep"]).await;
        let _borg = FakeRepo::new(&["drop", "keep"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 7).await;
        let channel_id = subscribe(&pool, &["archive_deletion_requested", "check_failed"]).await;

        request_archive_delete(&mut app, repo_id, "drop").await;
        let first = sent(&pool, channel_id, 1).await;
        let resp = oneshot(&mut app, delete_now(repo_id, "drop", Some(PASSWORD))).await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        state.background_task_tracker.assert_idle(IDLE).await;
        let both = sent(&pool, channel_id, 2).await;

        let [(kind, message)] = first.as_slice() else {
            panic!("one notification: {first:?}");
        };
        assert_eq!(kind, "archive_deletion_requested");
        assert!(
            message.starts_with("integration-admin asked to delete drop; it can be kept until 2"),
            "{message}"
        );
        assert_eq!(both.len(), 2, "{both:?}");
        assert_eq!(
            both.last().unwrap().1,
            "integration-admin asked to delete drop without waiting"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_repository_somebody_emptied_is_reported_once() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-hacked", &["a-1", "a-2"]).await;
        // Everything is gone, as after somebody emptied the repository.
        let _borg = FakeRepo::new(&[]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        let channel_id = subscribe(&pool, &["archives_vanished", "check_failed"]).await;

        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();
        assert_eq!(report_names(&pool, repo_id).await, ["a-1", "a-2"]);
        let first = sent(&pool, channel_id, 1).await;
        let [(kind, message)] = first.as_slice() else {
            panic!("one notification: {first:?}");
        };
        assert_eq!(kind, "archives_vanished");
        assert!(message.starts_with("2 archives are gone"), "{message}");
        assert!(message.contains("a-1, a-2"), "{message}");

        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();
        server::maintenance::notices::sweep(&state).await;
        assert_eq!(sent(&pool, channel_id, 1).await, first);
    }

    /// The run that stops for vanished archives says so as what it is, not as a
    /// failed check, and they are not reported a second time.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_run_that_stops_reports_the_vanished_archives_itself() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-stops", &["a-1", "a-2"]).await;
        let _borg = FakeRepo::new(&["a-1"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        let channel_id = subscribe(&pool, &["archives_vanished", "check_failed"]).await;

        run_maintenance(&state, repo_id).await;

        let sent = sent(&pool, channel_id, 1).await;
        let [(kind, message)] = sent.as_slice() else {
            panic!("one notification: {sent:?}");
        };
        assert_eq!(kind, "archives_vanished");
        assert!(message.starts_with("1 archive is gone"), "{message}");
        assert!(message.contains("a-2"), "{message}");
    }

    /// Lets the waiting time of every queued deletion end.
    async fn let_the_wait_end(pool: &PgPool) {
        sqlx::query("UPDATE repo_pending_deletions SET due_at = NOW()")
            .execute(pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deleted_archive_is_kept_until_its_waiting_time_is_over() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-wait", &["drop", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 7).await;

        let resp = oneshot(
            &mut app,
            delete_request(&format!("/api/repos/{repo_id}/archives/drop")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let body = body_json(resp).await;
        assert_eq!(at(&body, "/queued"), true);
        let due: Timestamp = at(&body, "/due_at").as_str().unwrap().parse().unwrap();
        let days_left = (due - Timestamp::now()).as_secs_f64() / 86_400.0;
        assert!((6.9..=7.0).contains(&days_left), "{days_left}");

        // Neither the passing of time nor maintenance touches it before then.
        server::maintenance::run_due(&state).await;
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(borg.calls().await, Vec::<String>::new());
        run_maintenance(&state, repo_id).await;
        assert_eq!(borg.archives().await, ["drop", "keep"]);
        let status = body_json(
            oneshot(
                &mut app,
                get_request(&format!("/api/repos/{repo_id}/append-only")),
            )
            .await,
        )
        .await;
        assert_eq!(at(&status, "/pending_deletions/0/state"), "scheduled");
        assert_eq!(
            at(&status, "/pending_deletions/0/due_at"),
            at(&body, "/due_at")
        );

        let_the_wait_end(&pool).await;
        server::maintenance::run_due(&state).await;
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
        assert_eq!(runs(&pool, repo_id).await.last(), Some(&deletion_run("ok")));
    }

    /// Whoever holds the agents' key must not get an archive deleted early, and
    /// unnoticed, because somebody asked for its deletion: until the waiting
    /// time is over it can still be kept.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_archive_that_vanishes_during_its_waiting_time_stops_maintenance() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-early", &["wanted-later", "keep"]).await;
        let borg = FakeRepo::new(&["keep"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 7).await;
        request_archive_delete(&mut app, repo_id, "wanted-later").await;

        run_maintenance(&state, repo_id).await;

        assert_eq!(subcommands(&borg).await, ["list"], "nothing was written");
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "stopped");
        assert!(detail.unwrap().contains("wanted-later"));
        assert_eq!(report_names(&pool, repo_id).await, ["keep", "wanted-later"]);
        assert_eq!(
            waiting_reason(&pool, repo_id, "wanted-later").await,
            None,
            "it was not due, so the run did not leave it waiting"
        );
    }

    const PASSWORD: &str = "the-admins-own-password";

    async fn set_admin_password(pool: &PgPool) {
        let hash = server::api::helpers::hash_password(PASSWORD.to_owned())
            .await
            .unwrap();
        sqlx::query("UPDATE users SET password_hash = $1 WHERE username = 'integration-admin'")
            .bind(hash)
            .execute(pool)
            .await
            .unwrap();
    }

    fn delete_now(repo_id: i64, archive: &str, password: Option<&str>) -> Request<Body> {
        json_request(
            "POST",
            &format!("/api/repos/{repo_id}/archives/{archive}/deletion/now"),
            Some(json!({ "current_password": password })),
        )
    }

    /// A stolen session is not enough to delete an archive for good, neither
    /// directly nor by shortening the waiting time first.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn ending_or_shortening_the_waiting_time_takes_the_password() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        set_admin_password(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-password", &["drop", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 7).await;
        request_archive_delete(&mut app, repo_id, "drop").await;
        let shorten = |password: Option<&str>| {
            json_request(
                "PUT",
                &format!("/api/repos/{repo_id}/append-only/maintenance"),
                Some(json!({
                    "cron_expression": "30 4 * * 0",
                    "check_before_prune": true,
                    "deletion_delay_days": 1,
                    "current_password": password,
                })),
            )
        };

        for password in [None, Some("a-guess")] {
            for request in [delete_now(repo_id, "drop", password), shorten(password)] {
                let resp = oneshot(&mut app, request).await;
                assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{password:?}");
            }
        }
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(borg.calls().await, Vec::<String>::new());
        let maintenance = server::db::append_only::get_maintenance(&pool, repo_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(maintenance.deletion_delay_days, 7);

        let resp = oneshot(&mut app, shorten(Some(PASSWORD))).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let status = body_json(resp).await;
        assert_eq!(at(&status, "/maintenance/deletion_delay_days"), 1);

        // Whoever only ever signed in through a provider has none to give.
        sqlx::query("UPDATE users SET has_password = false WHERE username = 'integration-admin'")
            .execute(&pool)
            .await
            .unwrap();
        let to_none = json_request(
            "PUT",
            &format!("/api/repos/{repo_id}/append-only/maintenance"),
            Some(json!({
                "cron_expression": "30 4 * * 0",
                "check_before_prune": true,
                "deletion_delay_days": 0,
                "current_password": PASSWORD,
            })),
        );
        for request in [delete_now(repo_id, "drop", Some(PASSWORD)), to_none] {
            let resp = oneshot(&mut app, request).await;
            assert_eq!(resp.status(), StatusCode::CONFLICT);
        }
        let maintenance = server::db::append_only::get_maintenance(&pool, repo_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(maintenance.deletion_delay_days, 1);
    }

    /// The desktop app signs in with a password nobody knows.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_desktop_app_deletes_now_without_a_password() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-desktop", &["drop", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        let state = server::AppState {
            deployment_mode: shared::types::DeploymentMode::Desktop,
            ..state
        };
        let mut app = test_app_append_only_routes().with_state(state.clone());
        server::db::append_only::queue_deletion(&pool, repo_id, "drop", "admin", false)
            .await
            .unwrap();
        sqlx::query("UPDATE repo_pending_deletions SET due_at = NOW() + INTERVAL '7 days'")
            .execute(&pool)
            .await
            .unwrap();

        let resp = oneshot(&mut app, delete_now(repo_id, "drop", None)).await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(borg.archives().await, ["keep"]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_admin_can_end_the_waiting_time() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-now", &["drop", "later", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "later", "keep"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 7).await;
        for archive in ["drop", "later"] {
            request_archive_delete(&mut app, repo_id, archive).await;
        }
        set_admin_password(&pool).await;

        let resp = oneshot(&mut app, delete_now(repo_id, "keep", Some(PASSWORD))).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        let resp = oneshot(&mut app, delete_now(repo_id, "drop", Some(PASSWORD))).await;
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.archives().await, ["later", "keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 1);
        let audited: Vec<(String, Value)> = sqlx::query_as(
            "SELECT action, details FROM audit_log WHERE target_id = $1 AND action IN \
             ('delete_archive_now', 'set_deletion_delay') ORDER BY id",
        )
        .bind(repo_id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            audited,
            [
                (
                    "set_deletion_delay".to_owned(),
                    json!({ "before": 0, "after": 7 })
                ),
                (
                    "delete_archive_now".to_owned(),
                    json!({ "archive": "drop" })
                ),
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_archive_can_be_kept_while_a_backup_holds_the_repository() {
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-keep-busy", &["waits", "due"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 7).await;
        request_archive_delete(&mut app, repo_id, "waits").await;
        queue_deletion(&pool, repo_id, "due").await;
        let _backup = state.repo_lock.acquire(repo_id).await;
        let keep = |archive: &str| {
            delete_request(&format!("/api/repos/{repo_id}/archives/{archive}/deletion"))
        };

        let resp = oneshot(&mut app, keep("waits")).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        // One that is due may be being deleted right now.
        let resp = oneshot(&mut app, keep("due")).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        assert_eq!(queued_count(&pool, repo_id).await, 1);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_waiting_time_is_checked_and_left_alone_when_not_given() {
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-delay", &["a-1"]).await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 90).await;

        for days in [-1, 91] {
            let resp = oneshot(&mut app, set_deletion_delay(repo_id, days)).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{days}");
        }
        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                &format!("/api/repos/{repo_id}/append-only/maintenance"),
                Some(json!({ "cron_expression": "0 3 * * 1", "check_before_prune": false })),
            ),
        )
        .await;
        let status = body_json(resp).await;
        assert_eq!(at(&status, "/maintenance/cron_expression"), "0 3 * * 1");
        assert_eq!(at(&status, "/maintenance/deletion_delay_days"), 90);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_that_comes_due_while_maintenance_is_stopped_waits() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-due-stopped", &["drop"]).await;
        let borg = FakeRepo::new(&["drop"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        queue_deletion(&pool, repo_id, "drop").await;
        stop_maintenance(&pool, repo_id).await;

        server::maintenance::run_due(&state).await;
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.calls().await, Vec::<String>::new());
        let reason = waiting_reason(&pool, repo_id, "drop").await.unwrap();
        assert!(reason.contains("Maintenance is stopped"), "{reason}");
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn nothing_is_deleted_now_while_maintenance_is_stopped() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        set_admin_password(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-now-stopped", &["drop"]).await;
        let borg = FakeRepo::new(&["drop"]).await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        wait_before_deleting(&mut app, repo_id, 7).await;
        request_archive_delete(&mut app, repo_id, "drop").await;
        stop_maintenance(&pool, repo_id).await;

        let resp = oneshot(&mut app, delete_now(repo_id, "drop", Some(PASSWORD))).await;

        assert_eq!(resp.status(), StatusCode::CONFLICT);
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(borg.calls().await, Vec::<String>::new());
        assert_eq!(queued_count(&pool, repo_id).await, 1);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn due_deletions_that_cannot_be_read_start_nothing(pool: PgPool) {
        let _keys = KeyDir::new().await;
        let repo_id = append_only_repo(&pool, "ao-unreadable", &["drop"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        sqlx::query("DROP TABLE repo_pending_deletions")
            .execute(&pool)
            .await
            .unwrap();

        server::maintenance::deletion::run_due(&state).await;
        server::maintenance::deletion::carry_out(&state, repo_id, "admin").await;

        state.background_task_tracker.assert_idle(IDLE).await;
        assert!(state.repo_op_tracker.get(repo_id).await.is_none());
        assert_eq!(runs(&pool, repo_id).await, []);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_interrupted_by_a_restart_is_started_again() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-restart", &["drop", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        queue_deletion(&pool, repo_id, "drop").await;
        // The run that took it on ended with the server.
        server::db::append_only::claim_due_deletions(&pool, repo_id)
            .await
            .unwrap();
        server::maintenance::deletion::run_due(&state).await;
        state.background_task_tracker.assert_idle(IDLE).await;
        assert_eq!(borg.calls().await, Vec::<String>::new());

        server::maintenance::deletion::release_interrupted(&pool).await;
        server::maintenance::deletion::run_due(&state).await;
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
        // The next start finds nothing that was interrupted.
        server::maintenance::deletion::release_interrupted(&pool).await;
        assert_eq!(queued_count(&pool, repo_id).await, 0);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_run_that_cannot_read_the_queue_touches_nothing(pool: PgPool) {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-no-queue", &["drop"]).await;
        let borg = FakeRepo::new(&["drop"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        queue_deletion(&pool, repo_id, "drop").await;
        let guard = state.repo_lock.acquire(repo_id).await;
        server::maintenance::deletion::carry_out(&state, repo_id, "admin").await;
        sqlx::query("DROP TABLE repo_pending_deletions")
            .execute(&pool)
            .await
            .unwrap();
        drop(guard);
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.calls().await, Vec::<String>::new());
        assert!(state.repo_op_tracker.get(repo_id).await.is_none());
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_run_goes_on_when_it_cannot_note_its_progress(pool: PgPool) {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-no-notes", &["drop", "gone", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        queue_deletion(&pool, repo_id, "drop").await;
        let guard = state.repo_lock.acquire(repo_id).await;
        server::maintenance::deletion::carry_out(&state, repo_id, "admin").await;
        for statement in [
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE \
             EXCEPTION 'read only'; END $$",
            "CREATE TRIGGER refuse BEFORE UPDATE ON repo_pending_deletions FOR EACH ROW EXECUTE \
             FUNCTION refuse()",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        drop(guard);
        state.background_task_tracker.assert_idle(IDLE).await;

        // It still stops for the vanished archive, before anything is written.
        assert_eq!(subcommands(&borg).await, ["list"]);
        assert_eq!(runs(&pool, repo_id).await, [deletion_run("stopped")]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_that_waited_while_append_only_was_turned_on_is_carried_out() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_authed_pool().await;
        let borg = FakeRepo::new(&["delete-me", "keep"]).await;
        let (mut app, state, repo_id) =
            app_with_deletable_archive(&pool, "turned-on-host", "ao-turned-on").await;
        let guard = state.repo_lock.acquire(repo_id).await;
        request_archive_delete(&mut app, repo_id, "delete-me").await;
        while state.repo_lock.queued(repo_id).await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        for statement in [
            "INSERT INTO append_only_logins (repo_host_id, ssh_user) SELECT repo_host_id, \
             ssh_user FROM repos WHERE id = $1",
            "INSERT INTO repo_maintenance (repo_id, deletion_delay_days) VALUES ($1, 0)",
        ] {
            sqlx::query(statement)
                .bind(repo_id)
                .execute(&pool)
                .await
                .unwrap();
        }
        drop(guard);
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(runs(&pool, repo_id).await, [deletion_run("ok")]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_is_done_even_when_the_end_of_its_run_cannot_be_recorded(pool: PgPool) {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-no-end", &["drop", "keep"]).await;
        let borg = FakeRepo::new(&["drop", "keep"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());
        queue_deletion(&pool, repo_id, "drop").await;
        for statement in [
            "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN RAISE \
             EXCEPTION 'read only'; END $$",
            "CREATE TRIGGER refuse BEFORE UPDATE ON repo_maintenance_runs FOR EACH ROW EXECUTE \
             FUNCTION refuse()",
        ] {
            sqlx::query(statement).execute(&pool).await.unwrap();
        }

        server::maintenance::deletion::carry_out(&state, repo_id, "admin").await;
        state.background_task_tracker.assert_idle(IDLE).await;

        assert_eq!(borg.archives().await, ["keep"]);
        assert_eq!(queued_count(&pool, repo_id).await, 0);
        assert_eq!(
            runs(&pool, repo_id).await,
            [deletion_run("failed")],
            "a run without an end reads as failed"
        );
    }

    /// Marks `archive` as one whose item metadata borg cannot unpack.
    async fn corrupt(borg: &FakeRepo, archive: &str) {
        tokio::fs::write(borg.dir.path().join("corrupt"), archive)
            .await
            .unwrap();
    }

    /// The details of the last archive deletion the audit log holds.
    async fn last_deletion_audited(pool: &PgPool, repo_id: i64) -> Value {
        sqlx::query_scalar(
            "SELECT details FROM audit_log WHERE action = 'delete_archive' AND target_id = $1 \
             ORDER BY id DESC LIMIT 1",
        )
        .bind(repo_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn force_deletes_an_archive_an_ordinary_delete_cannot() {
        let _borg_lock = borg_binary_lock().await;
        let pool = setup_authed_pool().await;
        let borg = FakeRepo::new(&["delete-me", "keep"]).await;
        corrupt(&borg, "delete-me").await;
        let (mut app, state, repo_id) =
            app_with_deletable_archive(&pool, "force-host", "force-delete-repo").await;
        let idle = std::time::Duration::from_secs(30);

        request_archive_delete(&mut app, repo_id, "delete-me").await;
        state.background_task_tracker.assert_idle(idle).await;
        assert_eq!(borg.archives().await, vec!["delete-me", "keep"]);
        let event: String = sqlx::query_scalar(
            "SELECT message FROM system_events WHERE event_type = 'archive_delete_failed' AND \
             repo_id = $1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(event.contains("the archive 'delete-me'"), "{event}");
        assert!(event.contains("'Force delete'"), "{event}");
        assert_eq!(delete_archive_audit_rows(&pool, repo_id).await, 0);

        request_archive_delete(&mut app, repo_id, "delete-me?force=true").await;
        state.background_task_tracker.assert_idle(idle).await;
        assert_eq!(borg.archives().await, vec!["keep"]);
        let calls = borg.calls().await;
        let forced: Vec<&String> = calls.iter().filter(|c| c.contains("--force")).collect();
        let [forced] = forced.as_slice() else {
            panic!("one forced borg call: {calls:?}");
        };
        assert!(
            forced.starts_with("delete --lock-wait 60 --force -- ssh://"),
            "{forced}"
        );
        assert!(forced.ends_with("::delete-me"), "{forced}");
        assert!(FakeRepo::ran(&calls, "compact"), "{calls:?}");
        assert_eq!(
            last_deletion_audited(&pool, repo_id).await,
            json!({ "archive": "delete-me", "forced": true })
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_forced_delete_of_an_unknown_archive_never_reaches_borg() {
        let _borg_lock = borg_binary_lock().await;
        let pool = setup_authed_pool().await;
        let borg = FakeRepo::new(&["delete-me"]).await;
        let (mut app, _state, repo_id) =
            app_with_deletable_archive(&pool, "force-unknown-host", "force-unknown-repo").await;

        let resp = oneshot(
            &mut app,
            delete_request(&format!("/api/repos/{repo_id}/archives/nope?force=true")),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(borg.calls().await, Vec::<String>::new());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_user_who_may_delete_archives_may_not_force_it() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let session = insert_viewer_only_session(&pool, "force-user").await;
        let append_only = append_only_repo(&pool, "ao-force-user", &["a-1"]).await;
        let ordinary = insert_test_repo(&pool, "force-user-repo").await;
        for repo_id in [append_only, ordinary] {
            sqlx::query(
                "INSERT INTO repo_permissions (user_id, repo_id, can_view, can_delete) SELECT id, \
                 $2, true, true FROM users WHERE username = $1",
            )
            .bind("force-user-user")
            .bind(repo_id)
            .execute(&pool)
            .await
            .unwrap();
        }
        let borg = FakeRepo::new(&["a-1"]).await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());
        let mut delete = async |repo_id: i64, query: &str| {
            let request = Request::builder()
                .uri(format!("/api/repos/{repo_id}/archives/a-1{query}"))
                .method("DELETE")
                .header("cookie", format!("session={session}"))
                .body(Body::empty())
                .unwrap();
            oneshot(&mut app, request).await.status()
        };

        for repo_id in [append_only, ordinary] {
            assert_eq!(delete(repo_id, "?force=true").await, StatusCode::FORBIDDEN);
        }
        assert_eq!(borg.calls().await, Vec::<String>::new());
        let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(queued, 0);

        assert_eq!(delete(append_only, "").await, StatusCode::ACCEPTED);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn forcing_a_deletion_left_waiting_carries_it_out() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-force", &["keep", "bad"]).await;
        let borg = FakeRepo::new(&["keep", "bad"]).await;
        corrupt(&borg, "bad").await;
        let (mut app, state) = build_test_app_with_state(pool.clone());

        request_archive_delete(&mut app, repo_id, "bad").await;
        state.background_task_tracker.assert_idle(IDLE).await;
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed");
        let detail = detail.unwrap();
        assert!(detail.contains("the archive 'bad'"), "{detail}");
        assert!(detail.contains("'Force delete'"), "{detail}");
        let reason = waiting_reason(&pool, repo_id, "bad").await.unwrap();
        assert!(reason.contains("'Force delete'"), "{reason}");

        // Something else holds the repository, so the request is seen waiting.
        let guard = state.repo_lock.acquire(repo_id).await;
        request_archive_delete(&mut app, repo_id, "bad?force=true").await;
        assert_eq!(
            last_deletion_audited(&pool, repo_id).await,
            json!({ "archive": "bad", "forced": true })
        );
        assert!(
            !borg.calls().await.iter().any(|c| c.contains("--force")),
            "the deletion waits for the repository"
        );
        let status = body_json(
            oneshot(
                &mut app,
                get_request(&format!("/api/repos/{repo_id}/append-only")),
            )
            .await,
        )
        .await;
        assert_eq!(at(&status, "/pending_deletions/0/forced"), json!(true));
        assert_eq!(
            at(&status, "/pending_deletions/0/waiting_reason"),
            json!(null)
        );

        drop(guard);
        state.background_task_tracker.assert_idle(IDLE).await;
        let (outcome, removed, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        assert_eq!(removed, 1);
        assert_eq!(borg.archives().await, vec!["keep"]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_maintenance_prune_that_crashes_on_item_metadata_names_that_archive() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-crash", &["good", "bad", "older"]).await;
        add_schedule(&pool, repo_id, "ao-crash-host").await;
        let borg = FakeRepo::new(&["good", "bad", "older"]).await;
        corrupt(&borg, "bad").await;
        tokio::fs::write(borg.dir.path().join("prune_victims"), "good\nbad\nolder\n")
            .await
            .unwrap();
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed", "{detail:?}");
        let detail = detail.unwrap();
        assert!(detail.contains("the archive 'bad'"), "{detail}");
        assert!(!detail.contains("the archive 'good'"), "{detail}");
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["bad", "good", "older"],
            "borg rolled the prune back"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_borg_gone_after_a_prune_crash_fails_maintenance_and_forgets_no_archive() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-gone", &["good", "bad"]).await;
        add_schedule(&pool, repo_id, "ao-gone-host").await;
        let borg = FakeRepo::new(&["good", "bad"]).await;
        corrupt(&borg, "bad").await;
        for (file, content) in [("prune_victims", "good\nbad\n"), ("gone_after_crash", "")] {
            tokio::fs::write(borg.dir.path().join(file), content)
                .await
                .unwrap();
        }
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let calls = borg.calls().await;
        assert!(!calls.iter().any(|c| c.contains("--dry-run")), "{calls:?}");
        let (outcome, _, _, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "failed", "{detail:?}");
        let detail = detail.unwrap();
        assert!(
            detail.contains("failed to run borg"),
            "neither the dry run nor what follows it can start: {detail}"
        );
        assert_eq!(report_names(&pool, repo_id).await, vec!["bad", "good"]);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_waits_for_the_login_and_is_refused_once_append_only_is_off() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-race", &["keep", "drop"]).await;
        let (app, _state) = build_test_app_with_state(pool.clone());

        let (host, user): (String, String) = sqlx::query_as(
            "SELECT h.ssh_host, r.ssh_user FROM repos r JOIN repo_hosts h ON h.id = \
             r.repo_host_id WHERE r.id = $1",
        )
        .bind(repo_id)
        .fetch_one(&pool)
        .await
        .unwrap();

        // Turning append-only off holds the login while the request waits.
        let login = server::ssh::lock_login(&host, &user).await;
        let mut waiting_app = app.clone();
        let uri = format!("/api/repos/{repo_id}/archives/drop");
        let request =
            tokio::spawn(async move { oneshot(&mut waiting_app, delete_request(&uri)).await });
        // Let the request get past its own checks, which still see append-only
        // on, and park at the login's lock. It makes a handful of queries to
        // get there, so a second is a wide margin even on a slow runner.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(!request.is_finished(), "the request waits for the login");
        sqlx::query("DELETE FROM append_only_logins")
            .execute(&pool)
            .await
            .unwrap();
        drop(login);
        let resp = request.await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "nothing is queued with nothing to carry it out");
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_is_queued_even_when_the_audit_log_cannot_be_written(pool: PgPool) {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-noaudit", &["drop"]).await;
        let _borg = FakeRepo::new(&["drop"]).await;
        sqlx::query("DROP TABLE audit_log")
            .execute(&pool)
            .await
            .unwrap();
        let (mut app, state) = build_test_app_with_state(pool.clone());
        let _guard = state.repo_lock.acquire(repo_id).await;

        let resp = oneshot(
            &mut app,
            delete_request(&format!("/api/repos/{repo_id}/archives/drop")),
        )
        .await;

        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued, 1);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_privileged_environment_of_an_ordinary_repository_is_the_ordinary_one() {
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = insert_test_repo(&pool, "plain-env").await;
        let key = shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();

        let privileged = server::api::archives::get_repo_env_privileged(&pool, &key, repo_id)
            .await
            .unwrap();
        let ordinary = server::api::archives::get_repo_env(&pool, &key, repo_id)
            .await
            .unwrap();

        assert_eq!(
            privileged, ordinary,
            "no maintenance key for a repository that is not append-only"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_queued_deletion_can_be_cancelled_once() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-cancel", &["drop"]).await;
        queue_deletion(&pool, repo_id, "drop").await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let uri = format!("/api/repos/{repo_id}/archives/drop/deletion");
        let resp = oneshot(&mut app, delete_request(&uri)).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
        let resp = oneshot(&mut app, delete_request(&uri)).await;
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_deletion_cannot_be_taken_back_while_the_repository_is_busy() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-busy", &["drop"]).await;
        queue_deletion(&pool, repo_id, "drop").await;
        let (mut app, state) = build_test_app_with_state(pool.clone());
        let uri = format!("/api/repos/{repo_id}/archives/drop/deletion");

        // Maintenance holds the repository's lock while it works through the
        // queue, so keeping an archive then would say "kept" about one the run
        // is about to delete.
        let maintenance = state.repo_lock.acquire(repo_id).await;
        let resp = oneshot(&mut app, delete_request(&uri)).await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let queued: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions WHERE repo_id = $1")
                .bind(repo_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(queued, 1, "the deletion is still queued");

        drop(maintenance);
        let resp = oneshot(&mut app, delete_request(&uri)).await;
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_archive_whose_deletion_is_queued_is_not_taken_for_one_that_vanished() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        // borg no longer lists a-2, but its record and its queued deletion are
        // both still here: what is left behind when a run died after the
        // delete and before forgetting it.
        let repo_id = append_only_repo(&pool, "ao-leftover", &["a-1", "a-2"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        queue_deletion(&pool, repo_id, "a-2").await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        run_maintenance(&state, repo_id).await;

        let (outcome, _removed, _freed, detail) = latest_run(&pool, repo_id).await;
        assert_eq!(outcome, "ok", "{detail:?}");
        assert_eq!(report_names(&pool, repo_id).await, vec!["a-1"]);
        assert!(!FakeRepo::ran(&borg.calls().await, "delete"));
        assert_eq!(vanished(&pool, repo_id).await, Vec::<String>::new());
        let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM repo_pending_deletions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(queued, 0);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_status_lists_keys_siblings_pending_deletions_and_runs() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-status", &["drop"]).await;
        let sibling = insert_test_repo(&pool, "ao-status-sibling").await;
        sqlx::query(
            "INSERT INTO repo_pending_deletions (repo_id, archive_name, requested_by, due_at) \
             VALUES ($1, 'drop', 'admin', NOW())",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO repo_maintenance_runs (repo_id, outcome, archives_removed) VALUES ($1, \
             'ok', 3)",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let resp = oneshot(
            &mut app,
            get_request(&format!("/api/repos/{repo_id}/append-only")),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;

        assert_eq!(at(&body, "/enabled"), true);
        assert_eq!(at(&body, "/login/ssh_user"), "backup");
        assert_eq!(at(&body, "/login/sibling_repos/0/id"), sibling);
        assert!(
            at(&body, "/backup_key/fingerprint")
                .as_str()
                .unwrap()
                .starts_with("SHA256:")
        );
        let line_value = at(&body, "/backup_key/authorized_keys_line");
        let line = line_value.as_str().unwrap();
        assert!(
            line.starts_with("command=\"borg serve --append-only"),
            "{line}"
        );
        assert!(
            line.contains("--restrict-to-repository '/backups/test'"),
            "{line}"
        );
        assert!(
            at(&body, "/maintenance_key").is_null(),
            "the key is generated when append-only is turned on"
        );
        assert_eq!(at(&body, "/maintenance/check_before_prune"), true);
        assert_eq!(at(&body, "/pending_deletions/0/archive_name"), "drop");
        assert_eq!(at(&body, "/pending_deletions/0/requested_by"), "admin");
        assert_eq!(at(&body, "/recent_runs/0/outcome"), "ok");
        assert_eq!(at(&body, "/recent_runs/0/archives_removed"), 3);
        assert!(at(&body, "/setup_failure").is_null());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_status_of_a_repository_that_is_not_append_only_has_no_maintenance() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = insert_test_repo(&pool, "plain").await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let resp = oneshot(
            &mut app,
            get_request(&format!("/api/repos/{repo_id}/append-only")),
        )
        .await;
        let body = body_json(resp).await;
        assert_eq!(at(&body, "/enabled"), false);
        assert!(at(&body, "/maintenance").is_null());
        assert!(at(&body, "/check").is_null());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn turning_it_on_for_an_unreachable_host_reports_the_failure_and_changes_nothing() {
        let _borg_lock = borg_binary_lock().await;
        let keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = insert_test_repo(&pool, "unreachable").await;
        sqlx::query("UPDATE repo_hosts SET ssh_host = '127.0.0.1', ssh_port = 1")
            .execute(&pool)
            .await
            .unwrap();
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                &format!("/api/repos/{repo_id}/append-only"),
                Some(json!({"enabled": true})),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(at(&body, "/enabled"), false);
        assert_eq!(at(&body, "/setup_failure/needs_password"), false);
        assert_ne!(at(&body, "/setup_failure/message"), json!(""));
        assert!(at(&body, "/setup_failure/message").is_string());
        let logins: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM append_only_logins")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(logins, 0);
        // The maintenance key was made, ready for the retry.
        assert!(
            tokio::fs::try_exists(keys.dir.path().join("id_ed25519_maintenance"))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn append_only_cannot_be_turned_off_while_deletions_are_queued() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-off", &["drop"]).await;
        queue_deletion(&pool, repo_id, "drop").await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                &format!("/api/repos/{repo_id}/append-only"),
                Some(json!({"enabled": false})),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CONFLICT);
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn reapply_and_maintenance_settings_need_append_only_to_be_on() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = insert_test_repo(&pool, "plain-2").await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        for (method, path, body) in [
            ("POST", "reapply", json!({})),
            (
                "PUT",
                "maintenance",
                json!({"cron_expression": "0 3 * * *", "check_before_prune": true}),
            ),
            ("POST", "maintenance/run", json!({})),
            ("POST", "maintenance/resume", json!({})),
        ] {
            let resp = oneshot(
                &mut app,
                json_request(
                    method,
                    &format!("/api/repos/{repo_id}/append-only/{path}"),
                    Some(body),
                ),
            )
            .await;
            assert_eq!(resp.status(), StatusCode::CONFLICT, "{method} {path}");
        }
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_maintenance_schedule_is_validated_and_moves_the_next_run() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-cron", &[]).await;
        let (mut app, _state) = build_test_app_with_state(pool.clone());
        let uri = format!("/api/repos/{repo_id}/append-only/maintenance");

        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                &uri,
                Some(json!({"cron_expression": "not cron", "check_before_prune": true})),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        let resp = oneshot(
            &mut app,
            json_request(
                "PUT",
                &uri,
                Some(json!({"cron_expression": "15 3 * * *", "check_before_prune": false})),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let body = body_json(resp).await;
        assert_eq!(at(&body, "/maintenance/cron_expression"), "15 3 * * *");
        assert_eq!(at(&body, "/maintenance/check_before_prune"), false);
        assert!(at(&body, "/maintenance/next_run_at").is_string());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn resuming_forgets_the_vanished_archives_and_schedules_the_next_run() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-resume", &["a-1", "a-2"]).await;
        sqlx::query(
            "INSERT INTO repo_vanished_archives (repo_id, archive_name) VALUES ($1, 'a-2')",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE repo_maintenance SET stopped_at = NOW(), next_run_at = NULL WHERE repo_id = $1",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let resp = oneshot(
            &mut app,
            json_request("GET", &format!("/api/repos/{repo_id}/append-only"), None),
        )
        .await;
        let before = body_json(resp).await;
        assert_eq!(
            at(&before, "/maintenance/stopped/vanished_archives/0"),
            "a-2"
        );
        assert!(at(&before, "/maintenance/next_run_at").is_null());

        let resp = oneshot(
            &mut app,
            json_request(
                "POST",
                &format!("/api/repos/{repo_id}/append-only/maintenance/resume"),
                Some(json!({})),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::OK);
        let after = body_json(resp).await;
        assert!(at(&after, "/maintenance/stopped").is_null());
        assert!(at(&after, "/maintenance/next_run_at").is_string());
        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-1"],
            "the vanished archive's records are gone"
        );
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_repository_list_reports_append_only_and_queued_deletions() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        create_test_user_and_session(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-list", &["a"]).await;
        sqlx::query(
            "INSERT INTO repo_pending_deletions (repo_id, archive_name, due_at) VALUES ($1, 'a', \
             NOW())",
        )
        .bind(repo_id)
        .execute(&pool)
        .await
        .unwrap();
        let (mut app, _state) = build_test_app_with_state(pool.clone());

        let resp = oneshot(&mut app, get_request(&format!("/api/repos/{repo_id}"))).await;
        let body = body_json(resp).await;
        assert_eq!(at(&body, "/append_only/maintenance_stopped"), false);
        assert_eq!(at(&body, "/append_only/pending_deletion_count"), 1);

        // A repository on a login that is not append-only has no summary.
        let plain_id = insert_test_repo(&pool, "ao-list-plain").await;
        sqlx::query("UPDATE repos SET ssh_user = 'other' WHERE id = $1")
            .bind(plain_id)
            .execute(&pool)
            .await
            .unwrap();
        let resp = oneshot(&mut app, get_request(&format!("/api/repos/{plain_id}"))).await;
        assert!(
            body_json(resp)
                .await
                .get("append_only")
                .is_some_and(Value::is_null)
        );
    }

    async fn vanished(pool: &PgPool, repo_id: i64) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT archive_name FROM repo_vanished_archives WHERE repo_id = $1 ORDER BY \
             archive_name",
        )
        .bind(repo_id)
        .fetch_all(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_keeps_the_records_of_archives_gone_from_an_append_only_repository() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-sync", &["a-1", "a-2"]).await;
        let borg = FakeRepo::new(&["a-1"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();

        assert_eq!(
            report_names(&pool, repo_id).await,
            vec!["a-1", "a-2"],
            "records are kept"
        );
        assert_eq!(vanished(&pool, repo_id).await, vec!["a-2"]);

        // The admin rolled the repository back on the host: a-2 is listed again.
        tokio::fs::write(borg.dir.path().join("archives"), "a-1\na-2\n")
            .await
            .unwrap();
        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();
        assert_eq!(vanished(&pool, repo_id).await, Vec::<String>::new());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_does_not_mark_an_archive_whose_deletion_is_still_queued() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-sync-queued", &["a-1", "a-2"]).await;
        // Maintenance deleted a-2, then the server restarted before it forgot
        // the record and the queued deletion.
        queue_deletion(&pool, repo_id, "a-2").await;
        let _borg = FakeRepo::new(&["a-1"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();

        assert_eq!(vanished(&pool, repo_id).await, Vec::<String>::new());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_sync_still_drops_the_records_of_archives_pruned_from_an_ordinary_repository() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "plain-sync", &["a-1", "a-2"]).await;
        sqlx::query("DELETE FROM append_only_logins")
            .execute(&pool)
            .await
            .unwrap();
        let _borg = FakeRepo::new(&["a-1"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        server::api::repos::sync_new_archives(&state, repo_id, None)
            .await
            .unwrap();

        assert_eq!(report_names(&pool, repo_id).await, vec!["a-1"]);
        assert_eq!(vanished(&pool, repo_id).await, Vec::<String>::new());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn the_archive_a_backup_just_wrote_is_never_counted_as_vanished() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-just-written", &["a-1", "a-new"]).await;
        let _borg = FakeRepo::new(&["a-1"]).await;
        let (_app, state) = build_test_app_with_state(pool.clone());

        // borg does not list it yet, but the run reported writing it.
        server::api::repos::sync_new_archives(&state, repo_id, Some("a-new"))
            .await
            .unwrap();

        assert_eq!(vanished(&pool, repo_id).await, Vec::<String>::new());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_agent_is_told_when_its_repository_is_append_only() {
        let _borg_lock = borg_binary_lock().await;
        let _keys = KeyDir::new().await;
        let pool = setup_pool().await;
        clean_tables(&pool).await;
        let repo_id = append_only_repo(&pool, "ao-config", &[]).await;
        let plain_id = insert_test_repo(&pool, "plain-config").await;
        sqlx::query("UPDATE repos SET ssh_user = 'other' WHERE id = $1")
            .bind(plain_id)
            .execute(&pool)
            .await
            .unwrap();
        let agent_id: i64 =
            sqlx::query_scalar("SELECT id FROM agents WHERE hostname = 'ao-config-host'")
                .fetch_one(&pool)
                .await
                .unwrap();
        for (name, id) in [("ao", repo_id), ("plain", plain_id)] {
            let schedule_id: i64 = sqlx::query_scalar(
                "INSERT INTO schedules (repo_id, name) VALUES ($1, $2) RETURNING id",
            )
            .bind(id)
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO schedule_repos (schedule_id, repo_id) VALUES ($1, $2)")
                .bind(schedule_id)
                .bind(id)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("INSERT INTO schedule_targets (schedule_id, agent_id) VALUES ($1, $2)")
                .bind(schedule_id)
                .bind(agent_id)
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("UPDATE repo_hosts SET ssh_host_key = 'ssh-ed25519 AAAA'")
            .execute(&pool)
            .await
            .unwrap();
        let encryption_key =
            shared::crypto::derive_key(b"test-secret-key-for-integration").unwrap();

        let config = server::config_assembler::assemble_config(&pool, &encryption_key, agent_id)
            .await
            .unwrap();

        let append_only_of = |name: &str| {
            config
                .repos
                .iter()
                .find(|r| r.name == name)
                .unwrap_or_else(|| panic!("{name} missing from the config"))
                .append_only
        };
        assert!(append_only_of("ao-config"));
        assert!(!append_only_of("plain-config"));
    }
}

#[cfg(test)]
async fn exec_borg_audit_entries(pool: &PgPool, repo_id: i64) -> Vec<(String, Value)> {
    sqlx::query_as(
        "SELECT action, details FROM audit_log WHERE action = 'exec_borg' AND target_id = $1",
    )
    .bind(repo_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_exec_borg_refuses_an_option_that_runs_a_command() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;
    let (borg_dir, _borg_guard) = install_fake_borg(r#"{"archives": []}"#, "", "", "", "").await;
    let mut app = build_test_app(pool.clone());
    let repo_id = insert_test_repo(&pool, "exec-rsh-repo").await;

    for args in [
        json!(["list", "--rsh", "sh -c 'id>/tmp/p' #"]),
        json!(["list", "--remote-path=sh -c 'id'"]),
        json!(["list", "::a", "--patterns-from", "/etc/shadow"]),
        json!(["list", "ssh://attacker.example/./repo"]),
    ] {
        let response = oneshot(
            &mut app,
            json_request(
                "POST",
                &format!("/api/repos/{repo_id}/exec"),
                Some(json!({ "args": args })),
            ),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{args}");
    }

    assert!(
        !tokio::fs::try_exists(borg_dir.path().join("calls.log"))
            .await
            .unwrap(),
        "borg must not run for a refused command"
    );
    assert_eq!(exec_borg_audit_entries(&pool, repo_id).await, Vec::new());
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_exec_borg_runs_an_allowed_command_and_audits_it() {
    let _borg_lock = borg_binary_lock().await;
    let pool = setup_authed_pool().await;
    let (borg_dir, _borg_guard) = install_fake_borg("nightly-1\nnightly-2", "", "", "", "").await;
    let mut app = build_test_app(pool.clone());
    let repo_id = insert_test_repo(&pool, "exec-allowed-repo").await;

    let response = oneshot(
        &mut app,
        json_request(
            "POST",
            &format!("/api/repos/{repo_id}/exec"),
            Some(json!({ "args": ["list", "--short", "-a", "nightly-*"] })),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = body_json(response).await;
    assert_eq!(body.get("exit_code"), Some(&json!(0)));
    assert!(
        body.get("stdout")
            .and_then(Value::as_str)
            .is_some_and(|stdout| stdout.contains("nightly-1")),
        "{body}"
    );

    let calls = tokio::fs::read_to_string(borg_dir.path().join("calls.log"))
        .await
        .unwrap();
    assert_eq!(calls.trim(), "list");

    let entries = exec_borg_audit_entries(&pool, repo_id).await;
    assert_eq!(
        entries,
        vec![(
            "exec_borg".to_owned(),
            json!({ "subcommand": "list", "args": ["--short", "--glob-archives", "nightly-*"] }),
        )]
    );
}

/// Sends `method` to `uri` as the user holding `session_id`, with an optional
/// JSON body.
#[cfg(test)]
fn request_as(method: &str, uri: &str, session_id: &str, body: Option<&Value>) -> Request<Body> {
    let builder = Request::builder()
        .uri(uri)
        .method(method)
        .header("cookie", format!("session={session_id}"));
    match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(serde_json::to_vec(body).unwrap())),
        None => builder.body(Body::empty()),
    }
    .unwrap()
}

/// The tags on one archive, straight from the database.
#[cfg(test)]
async fn archive_tags_in_db(pool: &PgPool, repo_id: i64, archive_name: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT t.tag FROM archive_tags t JOIN archives a ON a.id = t.archive_id WHERE a.repo_id \
         = $1 AND a.name = $2 ORDER BY t.tag",
    )
    .bind(repo_id)
    .bind(archive_name)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Asserts that listing, adding and removing tags on an archive in `repo_id`
/// as `session_id` each answer exactly like a repository that does not exist.
#[cfg(test)]
async fn assert_archive_tags_look_missing(app: &mut Router, session_id: &str, repo_id: i64) {
    let resp = oneshot(
        app,
        get_request_as(
            &format!("/api/repos/{repo_id}/archives/nightly/tags"),
            session_id,
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "listing tags in repo {repo_id} must look like a repository that does not exist"
    );

    let resp = oneshot(
        app,
        request_as(
            "POST",
            &format!("/api/repos/{repo_id}/archives/probe/tags"),
            session_id,
            Some(&json!({ "tag": "planted" })),
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "tagging an archive in repo {repo_id} must look like a repository that does not exist"
    );

    let resp = oneshot(
        app,
        request_as(
            "DELETE",
            &format!("/api/repos/{repo_id}/archives/nightly/tags/baseline"),
            session_id,
            None,
        ),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "removing a tag in repo {repo_id} must look like a repository that does not exist"
    );
}

/// Holding **Manage Tags** lets a user tag archives only in repositories they
/// may read. Every archive tag endpoint answers for a repository they may
/// not read exactly as for one that does not exist, so it neither lists,
/// adds nor removes its tags, nor confirms which archives it holds.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_archive_tags_are_limited_to_repositories_the_caller_may_read() {
    let (pool, mut app) = authed_test_app().await;

    let tagger = insert_session_with_role(&pool, "archive-tagger", false).await;
    sqlx::query("UPDATE roles SET can_manage_tags = true WHERE name = $1")
        .bind("archive-tagger-role")
        .execute(&pool)
        .await
        .unwrap();
    let readable = insert_test_repo(&pool, "tagger-readable-repo").await;
    let hidden = insert_test_repo(&pool, "tagger-hidden-repo").await;
    let missing = hidden + 1000;
    grant_repo_view(&pool, "archive-tagger-user", readable).await;
    // Only an archive the server knows can be tagged.
    let agent_id = insert_test_agent(&pool, "archive-tagger-host").await;
    for repo_id in [readable, hidden] {
        insert_archive_report(&pool, agent_id, repo_id, "nightly").await;
    }

    for repo_id in [readable, hidden] {
        let resp = oneshot(
            &mut app,
            json_request(
                "POST",
                &format!("/api/repos/{repo_id}/archives/nightly/tags"),
                Some(json!({ "tag": "baseline" })),
            ),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    for repo_id in [hidden, missing] {
        assert_archive_tags_look_missing(&mut app, &tagger, repo_id).await;
    }
    assert_eq!(
        archive_tags_in_db(&pool, hidden, "nightly").await,
        vec!["baseline".to_owned()],
        "the hidden repository's tag survives the refused removal"
    );
    let probe_rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM archives WHERE repo_id = $1 AND name = 'probe'")
            .bind(hidden)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        probe_rows, 0,
        "a refused tag must not create an archive row"
    );

    let uri = format!("/api/repos/{readable}/archives/nightly/tags");
    let resp = oneshot(&mut app, get_request_as(&uri, &tagger)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let tags = body_json(resp).await;
    let names: Vec<&str> = tags
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|tag| tag.get("tag").and_then(Value::as_str))
        .collect();
    assert_eq!(names, vec!["baseline"], "{tags}");

    let resp = oneshot(
        &mut app,
        request_as(
            "POST",
            &uri,
            &tagger,
            Some(&json!({ "tag": "pre-upgrade" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::CREATED);
    let resp = oneshot(
        &mut app,
        request_as("DELETE", &format!("{uri}/baseline"), &tagger, None),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        archive_tags_in_db(&pool, readable, "nightly").await,
        vec!["pre-upgrade".to_owned()]
    );
}

/// Read access alone does not let a user manage archive tags: without
/// **Manage Tags** every archive tag endpoint refuses them, in a repository
/// they may read as in one they may not, so the refusal reveals nothing
/// about the repository.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_archive_tags_need_the_manage_tags_permission() {
    let (pool, mut app) = authed_test_app().await;

    let viewer = insert_viewer_only_session(&pool, "archive-tag-viewer").await;
    let readable = insert_test_repo(&pool, "tag-viewer-readable-repo").await;
    let hidden = insert_test_repo(&pool, "tag-viewer-hidden-repo").await;
    grant_repo_view(&pool, "archive-tag-viewer-user", readable).await;

    for repo_id in [readable, hidden] {
        let uri = format!("/api/repos/{repo_id}/archives/nightly/tags");
        let resp = oneshot(&mut app, get_request_as(&uri, &viewer)).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let resp = oneshot(
            &mut app,
            request_as("POST", &uri, &viewer, Some(&json!({ "tag": "x" }))),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
        let resp = oneshot(
            &mut app,
            request_as("DELETE", &format!("{uri}/x"), &viewer, None),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
}

/// Tagging an archive in a repository that does not exist is a 404, also for
/// an admin, who reads every repository.
#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_admin_tagging_an_archive_in_a_missing_repository_is_not_found() {
    let (pool, mut app) = authed_test_app().await;
    let repo_id = insert_test_repo(&pool, "tag-missing-neighbour").await;

    let resp = oneshot(
        &mut app,
        json_request(
            "POST",
            &format!("/api/repos/{}/archives/nightly/tags", repo_id + 1000),
            Some(json!({ "tag": "baseline" })),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
}

/// Every quota change in the audit log, oldest first, as its action, target
/// type, target id and details.
#[cfg(test)]
async fn quota_audit_entries(pool: &PgPool) -> Vec<(String, Option<String>, Option<i64>, Value)> {
    sqlx::query_as(
        "SELECT action, target_type, target_id, details FROM audit_log WHERE action IN \
         ('set_repo_quota', 'set_server_quota', 'delete_server_quota') ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// A quota body whose critical action stops the repository's backups.
#[cfg(test)]
fn blocking_quota_body() -> Value {
    json!({
        "warn_bytes": 1,
        "critical_bytes": 2,
        "warn_action": "notify_only",
        "critical_action": "block_backups",
        "enabled": true,
    })
}

/// View All Repos is read-only: its holder reads any repository's quota but
/// may not change it, since a quota's critical action can stop that
/// repository's backups.
#[sqlx::test(migrations = "./migrations")]
async fn view_all_repos_reads_a_repo_quota_but_cannot_change_it(pool: sqlx::PgPool) {
    let repo_id = insert_test_repo(&pool, "quota-guarded-repo").await;
    server::db::quota::upsert_quota(
        &pool,
        repo_id,
        Some(500),
        Some(1_000),
        shared::types::QuotaAction::NotifyOnly,
        shared::types::QuotaAction::NotifyOnly,
        true,
    )
    .await
    .unwrap();
    let reader = insert_session_with_role(&pool, "quota-reader", true).await;
    let mut app = build_test_app(pool.clone());
    let uri = format!("/api/repos/{repo_id}/quota");

    let resp = oneshot(
        &mut app,
        request_as("PUT", &uri, &reader, Some(&blocking_quota_body())),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let resp = oneshot(&mut app, get_request_as(&uri, &reader)).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let quota = body_json(resp).await;
    assert_eq!(quota.get("critical_bytes").unwrap(), 1_000);
    assert_eq!(quota.get("critical_action").unwrap(), "notify_only");
    assert_eq!(quota_audit_entries(&pool).await, Vec::new());
}

/// Reading a quota's configuration stays with those who read every
/// repository, as on the repository list: a viewer granted `can_view` on the
/// repository sees the repository but not its quota.
#[sqlx::test(migrations = "./migrations")]
async fn a_repo_viewer_cannot_read_or_change_its_quota(pool: sqlx::PgPool) {
    let repo_id = insert_test_repo(&pool, "quota-viewed-repo").await;
    create_non_admin_user_and_session(&pool).await;
    grant_repo_view(&pool, "integration-viewer", repo_id).await;
    let mut app = build_test_app(pool.clone());
    let uri = format!("/api/repos/{repo_id}/quota");

    let resp = oneshot(&mut app, get_request_as(&uri, NON_ADMIN_SESSION_ID)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = oneshot(
        &mut app,
        request_as(
            "PUT",
            &uri,
            NON_ADMIN_SESSION_ID,
            Some(&blocking_quota_body()),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(
        server::db::quota::get_quota(&pool, repo_id)
            .await
            .unwrap()
            .is_none()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn an_admin_repo_quota_change_is_audited(pool: sqlx::PgPool) {
    let repo_id = insert_test_repo(&pool, "quota-audited-repo").await;
    create_test_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());

    let resp = oneshot(
        &mut app,
        json_request(
            "PUT",
            &format!("/api/repos/{repo_id}/quota"),
            Some(blocking_quota_body()),
        ),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let quota = body_json(resp).await;
    assert_eq!(quota.get("critical_action").unwrap(), "block_backups");

    assert_eq!(
        quota_audit_entries(&pool).await,
        vec![(
            "set_repo_quota".to_owned(),
            Some("repo".to_owned()),
            Some(repo_id),
            json!({
                "limits": {
                    "warn_bytes": 1,
                    "critical_bytes": 2,
                    "warn_action": "notify_only",
                    "critical_action": "block_backups",
                    "enabled": true,
                },
            }),
        )]
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_server_quota_is_admin_only_and_each_change_is_audited(pool: sqlx::PgPool) {
    let reader = insert_session_with_role(&pool, "server-quota-reader", true).await;
    create_test_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let uri = "/api/server-quotas/nas.local";

    let resp = oneshot(
        &mut app,
        request_as("PUT", uri, &reader, Some(&blocking_quota_body())),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    let resp = oneshot(&mut app, request_as("DELETE", uri, &reader, None)).await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(quota_audit_entries(&pool).await, Vec::new());

    let resp = oneshot(
        &mut app,
        json_request("PUT", uri, Some(blocking_quota_body())),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = oneshot(&mut app, delete_request(uri)).await;
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = oneshot(&mut app, delete_request(uri)).await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    assert_eq!(
        quota_audit_entries(&pool).await,
        vec![
            (
                "set_server_quota".to_owned(),
                None,
                None,
                json!({
                    "ssh_host": "nas.local",
                    "limits": {
                        "warn_bytes": 1,
                        "critical_bytes": 2,
                        "warn_action": "notify_only",
                        "critical_action": "block_backups",
                        "enabled": true,
                    },
                }),
            ),
            (
                "delete_server_quota".to_owned(),
                None,
                None,
                json!({ "ssh_host": "nas.local" }),
            ),
        ]
    );
}

/// A quota body with the given thresholds and a backup-blocking critical action.
#[cfg(test)]
fn quota_body_with(warn_bytes: i64, critical_bytes: i64) -> Value {
    json!({
        "warn_bytes": warn_bytes,
        "critical_bytes": critical_bytes,
        "warn_action": "notify_only",
        "critical_action": "block_backups",
        "enabled": true,
    })
}

/// A negative threshold or a warning above the critical threshold is refused
/// on both the repository and the host quota, and nothing is stored or audited.
#[sqlx::test(migrations = "./migrations")]
async fn invalid_quota_thresholds_are_refused(pool: sqlx::PgPool) {
    let repo_id = insert_test_repo(&pool, "quota-validated-repo").await;
    create_test_user_and_session(&pool).await;
    let mut app = build_test_app(pool.clone());
    let repo_uri = format!("/api/repos/{repo_id}/quota");
    let host_uri = "/api/server-quotas/nas.local";

    let refusals = [
        (quota_body_with(-1, 2), "warn_bytes must not be negative"),
        (
            quota_body_with(1, -2),
            "critical_bytes must not be negative",
        ),
        (
            quota_body_with(3, 2),
            "warn_bytes (3) must not exceed critical_bytes (2)",
        ),
    ];
    for (body, message) in refusals {
        for uri in [repo_uri.as_str(), host_uri] {
            let resp = oneshot(&mut app, json_request("PUT", uri, Some(body.clone()))).await;
            assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{uri} {body}");
            let error = body_json(resp).await;
            assert!(
                error.to_string().contains(message),
                "{uri}: {error} should name {message:?}"
            );
        }
    }

    assert!(
        server::db::quota::get_quota(&pool, repo_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        server::db::server_quota::get_server_quota(&pool, "nas.local")
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(quota_audit_entries(&pool).await, Vec::new());
}

const SERVICE_SECRET: &str = "tk_MARKERMARKERMARKER";

/// The settings a messaging service channel is created with, without its secret.
#[cfg(test)]
fn ntfy_channel(name: &str) -> Value {
    json!({
        "name": name,
        "channel_type": "ntfy",
        "config": { "server_url": "http://127.0.0.1:1", "topic": "backups", "tags": ["ops"] },
    })
}

#[cfg(test)]
async fn create_ntfy_channel_with_token(app: &mut Router) -> i64 {
    let mut body = ntfy_channel("service-ntfy");
    body.as_object_mut()
        .unwrap()
        .insert("secret".to_owned(), json!(SERVICE_SECRET));
    let created = create_channel(app, body).await;
    assert!(!created.to_string().contains("MARKER"), "{created}");
    assert_eq!(created.get("has_secret"), Some(&json!(true)));
    created.get("id").unwrap().as_i64().unwrap()
}

#[cfg(test)]
async fn update_service_channel(app: &mut Router, id: i64, body: Value) -> (StatusCode, Value) {
    let path = format!("/api/notifications/channels/{id}");
    let resp = oneshot(app, json_request("PUT", &path, Some(body))).await;
    let status = resp.status();
    (status, body_json(resp).await)
}

#[cfg(test)]
async fn stored_service_secret(pool: &PgPool, id: i64) -> Option<Vec<u8>> {
    sqlx::query_scalar("SELECT secret_encrypted FROM notification_channels WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_every_messaging_service_channel_is_created_without_returning_its_secret() {
    let (pool, mut app) = authed_test_app().await;
    let services = [
        (
            "gotify",
            json!({ "server_url": "https://gotify.example.com", "priority": 5 }),
            "MARKERMARKER",
        ),
        (
            "telegram",
            json!({ "chat_id": "-1001" }),
            "123456:MARKERMARKER",
        ),
        ("pushover", json!({ "user_key": "userkey" }), "MARKERMARKER"),
        (
            "slack",
            json!({}),
            "https://hooks.slack.com/services/MARKER",
        ),
        (
            "discord",
            json!({}),
            "https://discord.com/api/webhooks/1/MARKER",
        ),
    ];
    for (channel_type, config, secret) in services {
        let without = json!({
            "name": format!("svc-{channel_type}"),
            "channel_type": channel_type,
            "config": config,
        });
        let path = "/api/notifications/channels";
        let refused = oneshot(&mut app, json_request("POST", path, Some(without.clone()))).await;
        assert_eq!(refused.status(), StatusCode::BAD_REQUEST);

        let mut with = without;
        with.as_object_mut()
            .unwrap()
            .insert("secret".to_owned(), json!(secret));
        let created = create_channel(&mut app, with).await;
        assert_eq!(created.get("channel_type"), Some(&json!(channel_type)));
        assert_eq!(created.get("has_secret"), Some(&json!(true)));
        assert!(!created.to_string().contains("MARKER"), "{created}");

        let id = created.get("id").unwrap().as_i64().unwrap();
        let stored = stored_service_secret(&pool, id).await.unwrap();
        assert!(!String::from_utf8_lossy(&stored).contains("MARKER"));
    }
    let listed = oneshot(&mut app, get_request("/api/notifications/channels")).await;
    assert!(!body_json(listed).await.to_string().contains("MARKER"));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_messaging_service_secret_is_kept_replaced_and_removed_on_update() {
    let (pool, mut app) = authed_test_app().await;
    let id = create_ntfy_channel_with_token(&mut app).await;
    let created = stored_service_secret(&pool, id).await.unwrap();

    let (status, _) = update_service_channel(&mut app, id, json!({ "name": "renamed" })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        stored_service_secret(&pool, id).await.as_ref(),
        Some(&created)
    );

    // Moving to another server without entering the token again would hand it to that server.
    let moved = json!({
        "channel_type": "ntfy",
        "config": { "server_url": "https://ntfy.attacker.example", "topic": "backups" },
    });
    let (status, body) = update_service_channel(&mut app, id, moved).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("again"), "{body}");

    let (status, body) =
        update_service_channel(&mut app, id, json!({ "secret": "tk_MARKERsecond" })).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body.to_string().contains("MARKER"), "{body}");
    let replaced = stored_service_secret(&pool, id).await.unwrap();
    assert_ne!(replaced, created);

    let (status, body) =
        update_service_channel(&mut app, id, json!({ "clear_secret": true })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.get("has_secret"), Some(&json!(false)));
    assert_eq!(stored_service_secret(&pool, id).await, None);

    let (status, _) = update_service_channel(&mut app, id, json!({ "name": " " })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = update_service_channel(&mut app, 999_999, json!({ "name": "x" })).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_a_messaging_service_test_reports_the_failure_and_audits_no_secret() {
    let (pool, mut app) = authed_test_app().await;
    let id = create_ntfy_channel_with_token(&mut app).await;

    let path = format!("/api/notifications/channels/{id}/test");
    let resp = oneshot(&mut app, json_request("POST", &path, None)).await;
    assert!(!resp.status().is_success());
    let body = body_json(resp).await.to_string();
    assert!(body.contains("private/reserved"), "{body}");
    assert!(!body.contains("MARKER"), "{body}");

    let audited: String = sqlx::query_scalar(
        "SELECT COALESCE(string_agg(to_jsonb(a)::text, ' '), '') FROM audit_log a",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(audited.contains("service-ntfy"), "{audited}");
    assert!(!audited.contains("MARKER"), "{audited}");
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_messaging_service_settings_are_validated() {
    let mut app = authed_app().await;
    let mut body = ntfy_channel("bad-topic");
    body.as_object_mut().unwrap().insert(
        "config".to_owned(),
        json!({ "server_url": "https://ntfy.sh", "topic": "a/b" }),
    );
    let req = json_request("POST", "/api/notifications/channels", Some(body));
    let resp = oneshot(&mut app, req).await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    assert!(body_json(resp).await.to_string().contains("topic"));
}

#[tokio::test]
#[ignore = "requires DATABASE_URL"]
async fn test_summary_reports_are_set_previewed_and_sent_by_admins_only() {
    let (pool, mut app) = authed_test_app().await;
    let id = create_ntfy_channel_with_token(&mut app).await;
    let path = format!("/api/notifications/channels/{id}/report");
    let weekly = json!({ "frequency": "weekly", "weekday": "friday", "time": "06:30" });

    let saved = oneshot(&mut app, json_request("PUT", &path, Some(weekly.clone()))).await;
    assert_eq!(saved.status(), StatusCode::OK);
    assert_eq!(body_json(saved).await.get("report"), Some(&weekly));
    let bad = json!({ "frequency": "daily", "time": "25:00" });
    let refused = oneshot(&mut app, json_request("PUT", &path, Some(bad))).await;
    assert!(refused.status().is_client_error());

    let preview = oneshot(&mut app, get_request(&format!("{path}/preview"))).await;
    assert_eq!(preview.status(), StatusCode::OK);
    let preview = body_json(preview).await.to_string();
    assert!(preview.contains("Weekly backup report"), "{preview}");

    let viewer = insert_viewer_only_session(&pool, "summary-report").await;
    for (method, uri, body) in [
        ("PUT", path.clone(), Some(weekly)),
        ("GET", format!("{path}/preview"), None),
        ("POST", format!("{path}/send"), None),
    ] {
        let mut request = json_request(method, &uri, body);
        request
            .headers_mut()
            .insert("cookie", format!("session={viewer}").parse().unwrap());
        let resp = oneshot(&mut app, request).await;
        assert_eq!(resp.status(), StatusCode::FORBIDDEN, "{method} {uri}");
    }
}

/// What roles, repository grants and API tokens let someone do, and that a
/// refused change leaves nothing behind.
#[cfg(test)]
mod access {
    use std::time::Duration;

    use server::{db, pending::Claim};
    use shared::protocol::ServerToAgent;
    use tokio::sync::mpsc;

    use super::*;

    /// A user with a session and no role, and that session's id.
    async fn user(pool: &PgPool, name: &str) -> (i64, String) {
        let id = db::insert_user(pool, name, "hash").await.unwrap().id;
        let session = format!("{name}-session-000000000000000000000000");
        insert_session(pool, id, &session).await;
        (id, session)
    }

    /// An administrator's session id.
    async fn admin(pool: &PgPool) -> String {
        let (id, session) = user(pool, "access-admin").await;
        grant_role(pool, id, "admin").await;
        session
    }

    /// Gives `user_id` a role of their own that holds `capabilities` alone.
    async fn give_role(pool: &PgPool, user_id: i64, capabilities: &[&str]) {
        let name = format!("role-{user_id}");
        sqlx::query("INSERT INTO roles (name) VALUES ($1)")
            .bind(&name)
            .execute(pool)
            .await
            .unwrap();
        for capability in capabilities {
            let set = format!("UPDATE roles SET {capability} = true WHERE name = $1");
            sqlx::query(sqlx::AssertSqlSafe(set))
                .bind(&name)
                .execute(pool)
                .await
                .unwrap();
        }
        grant_role(pool, user_id, &name).await;
    }

    /// Gives `user_id` `can_view` and `grants` on `repo_id`.
    async fn grant(pool: &PgPool, user_id: i64, repo_id: i64, grants: &[&str]) {
        db::upsert_repo_permission(
            pool,
            &db::UpsertRepoPermissionParams {
                user_id,
                repo_id,
                can_view: true,
                can_backup: grants.contains(&"backup"),
                can_modify_schedules: grants.contains(&"modify_schedules"),
                can_extract: false,
                can_delete: false,
            },
        )
        .await
        .unwrap();
    }

    /// Sends a request in `session` and returns the answer's status and body.
    async fn send(
        app: &mut Router,
        method: &str,
        uri: &str,
        session: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        answer(app, request_as(method, uri, session, body.as_ref())).await
    }

    async fn answer(app: &mut Router, request: Request<Body>) -> (StatusCode, Value) {
        let response = oneshot(app, request).await;
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// A restricted token of the user of `session`.
    async fn token(app: &mut Router, session: &str, permissions: Value) -> String {
        let body = json!({ "name": "t", "scope": "restricted", "permissions": permissions });
        let (status, created) = send(app, "POST", "/api/tokens", session, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        plaintext_of(&created)
    }

    async fn texts(pool: &PgPool, sql: &'static str, id: i64) -> Vec<String> {
        sqlx::query_scalar(sql)
            .bind(id)
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// Everything a schedule save writes, to compare before and after one.
    async fn stored(pool: &PgPool, schedule_id: i64) -> Vec<String> {
        let mut stored = Vec::new();
        for sql in [
            "SELECT to_jsonb(s)::text FROM schedules s WHERE id = $1",
            "SELECT to_jsonb(b)::text FROM backup_sources b WHERE schedule_id = $1 ORDER BY id",
            "SELECT to_jsonb(t)::text FROM schedule_targets t WHERE schedule_id = $1 ORDER BY \
             agent_id",
            "SELECT to_jsonb(r)::text FROM schedule_repos r WHERE schedule_id = $1 ORDER BY \
             repo_id",
            "SELECT to_jsonb(c)::text FROM per_agent_commands c WHERE schedule_id = $1",
        ] {
            stored.extend(texts(pool, sql, schedule_id).await);
        }
        stored
    }

    async fn paths(pool: &PgPool, schedule_id: i64) -> Vec<String> {
        texts(
            pool,
            "SELECT path FROM backup_sources WHERE schedule_id = $1 ORDER BY agent_id NULLS \
             FIRST, sort_order",
            schedule_id,
        )
        .await
    }

    /// A schedule save that sets `extra` on top of the required fields.
    fn save(extra: Value) -> Value {
        let mut body = json!({
            "name": "docs",
            "cron_expression": "0 3 * * *",
            "enabled": true,
            "files_mode": "own",
        });
        let Value::Object(extra) = extra else {
            panic!("extra fields must be an object")
        };
        body.as_object_mut().unwrap().extend(extra);
        body
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_refused_schedule_save_changes_nothing(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let admin = admin(&pool).await;
        let first = insert_test_agent(&pool, "save-1").await;
        let second = insert_test_agent(&pool, "save-2").await;
        let repo = insert_test_repo(&pool, "save-repo").await;
        let other = insert_test_repo(&pool, "save-other").await;
        let schedule = insert_test_schedule(&pool, first, repo).await;
        let uri = format!("/api/schedules/{schedule}");
        let commands = |timeout: Value| {
            json!([{
                "agent_id": first,
                "pre_backup_commands": [{ "command": "dump-db", "timeout_seconds": timeout }],
                "post_backup_commands": [],
            }])
        };
        // Disabled, so that no save is refused for an unreachable repository.
        let good = save(json!({
            "enabled": false,
            "agent_ids": [first, second],
            "backup_sources": ["/etc", "/home"],
            "commands_per_agent": commands(json!(30)),
        }));
        let (status, body) = send(&mut app, "PUT", &uri, &admin, Some(good)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let before = stored(&pool, schedule).await;

        for refused in [
            json!({ "agent_ids": [first, 987_654_321] }),
            json!({ "agent_ids": [first, first] }),
            json!({ "agent_ids": [] }),
            json!({ "commands_per_agent": commands(json!(0)) }),
            json!({ "exclude_patterns_per_agent": [{ "agent_id": 987_654_321, "raw_text": "x" }] }),
        ] {
            let mut extra = json!({
                "enabled": false,
                "name": "renamed",
                "repo_targets": [{ "repo_id": other }],
                "backup_sources": ["/srv"],
            });
            extra
                .as_object_mut()
                .unwrap()
                .extend(refused.as_object().unwrap().clone());
            let (status, _) = send(&mut app, "PUT", &uri, &admin, Some(save(extra))).await;
            assert_ne!(status, StatusCode::OK, "{refused}");
            assert_eq!(stored(&pool, schedule).await, before, "{refused}");
        }
        // Without the refused part the same save goes through.
        let rest = json!({
            "enabled": false,
            "repo_targets": [{ "repo_id": other }],
            "backup_sources": ["/srv"],
        });
        let (status, body) = send(&mut app, "PUT", &uri, &admin, Some(save(rest))).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        // Neither does a refused new schedule leave one behind.
        for refused in [
            json!({ "commands_per_agent": commands(json!(0)) }),
            json!({ "agent_ids": [first, first] }),
        ] {
            let mut extra = json!({
                "name": "brand new", "enabled": false, "repo_id": repo, "agent_ids": [first],
            });
            extra
                .as_object_mut()
                .unwrap()
                .extend(refused.as_object().unwrap().clone());
            let (status, _) = send(
                &mut app,
                "POST",
                "/api/schedules",
                &admin,
                Some(save(extra)),
            )
            .await;
            assert_ne!(status, StatusCode::CREATED, "{refused}");
        }
        let schedules: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM schedules")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(schedules, 1);
    }

    /// Every kind of per-host setting is stored by a create and replaced by
    /// a save, and a save that names another repository moves the schedule.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn per_host_settings_are_stored_and_replaced(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let admin = admin(&pool).await;
        let agent = insert_test_agent(&pool, "per-host").await;
        let repo = insert_test_repo(&pool, "per-host-repo").await;
        let other = insert_test_repo(&pool, "per-host-other").await;
        let settings = |text: &str, repo_id: i64| {
            let raw = json!([{ "agent_id": agent, "raw_text": text }]);
            save(json!({
                "enabled": false,
                "repo_id": repo_id,
                "agent_ids": [agent],
                "backup_sources": ["/etc"],
                "exclude_patterns_per_agent": raw,
                "include_patterns_per_agent": raw,
                "file_change_patterns_per_agent": raw,
                "commands_per_agent": [{
                    "agent_id": agent,
                    "pre_backup_commands": [{ "command": text }],
                    "post_backup_commands": [],
                }],
            }))
        };

        let body = Some(settings("/first", repo));
        let (status, created) = send(&mut app, "POST", "/api/schedules", &admin, body).await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let id = created.get("id").and_then(Value::as_i64).unwrap();
        let uri = format!("/api/schedules/{id}");
        for (text, repo_id) in [("/first", repo), ("/second", other)] {
            let body = Some(settings(text, repo_id));
            if repo_id == other {
                let (status, saved) = send(&mut app, "PUT", &uri, &admin, body).await;
                assert_eq!(status, StatusCode::OK, "{saved}");
            }
            let sources = format!("{uri}/sources");
            let (status, shown) = send(&mut app, "GET", &sources, &admin, None).await;
            assert_eq!(status, StatusCode::OK, "{shown}");
            for field in [
                "exclude_patterns_per_agent",
                "include_patterns_per_agent",
                "file_change_patterns_per_agent",
                "commands_per_agent",
            ] {
                let stored = shown.get(field).unwrap().to_string();
                assert!(stored.contains(text), "{field}: {stored}");
                assert_eq!(stored.matches("agent_id").count(), 1, "{field}: {stored}");
            }
            let repos = "SELECT repo_id::text FROM schedule_repos WHERE schedule_id = $1";
            assert_eq!(texts(&pool, repos, id).await, [repo_id.to_string()]);
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_path_listed_twice_is_stored_once(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let admin = admin(&pool).await;
        let agent = insert_test_agent(&pool, "twice").await;
        let repo = insert_test_repo(&pool, "twice-repo").await;
        let lists = json!({
            "backup_sources": ["/srv", "/etc", "/srv", "/home", "/etc"],
            "backup_sources_per_agent": [
                { "agent_id": agent, "paths": ["/var", "/opt", "/var"] },
                { "agent_id": agent, "paths": ["/opt"] },
            ],
        });
        let once = ["/srv", "/etc", "/home", "/var", "/opt"];

        let mut create = lists.clone();
        create.as_object_mut().unwrap().extend(
            json!({ "enabled": false, "repo_id": repo, "agent_ids": [agent] })
                .as_object()
                .unwrap()
                .clone(),
        );
        let (status, created) = send(
            &mut app,
            "POST",
            "/api/schedules",
            &admin,
            Some(save(create)),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        let schedule = created.get("id").and_then(Value::as_i64).unwrap();
        assert_eq!(paths(&pool, schedule).await, once);

        let mut update = lists;
        update
            .as_object_mut()
            .unwrap()
            .insert("enabled".to_owned(), json!(false));
        let uri = format!("/api/schedules/{schedule}");
        let (status, body) = send(&mut app, "PUT", &uri, &admin, Some(save(update))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(paths(&pool, schedule).await, once);
    }

    /// Runs `change` as a save that got the schedule's row first, while a
    /// save of `body` waits for it, and returns the answer to the latter.
    async fn save_during(
        pool: &PgPool,
        schedule: i64,
        session: &str,
        body: Value,
        change: &'static str,
    ) -> StatusCode {
        let mut first = pool.begin().await.unwrap();
        sqlx::query("SELECT id FROM schedules WHERE id = $1 FOR UPDATE")
            .bind(schedule)
            .execute(&mut *first)
            .await
            .unwrap();
        let mut app = build_test_app(pool.clone());
        let uri = format!("/api/schedules/{schedule}");
        let session = session.to_owned();
        let second =
            tokio::spawn(async move { send(&mut app, "PUT", &uri, &session, Some(body)).await.0 });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE datname = current_database() \
                 AND wait_event_type = 'Lock')",
            )
            .fetch_one(pool)
            .await
            .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the second save waits for the first");
        sqlx::query(change)
            .bind(schedule)
            .execute(&mut *first)
            .await
            .unwrap();
        first.commit().await.unwrap();
        second.await.unwrap()
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn two_saves_at_once_do_not_mix(pool: PgPool) {
        let admin = admin(&pool).await;
        let agent = insert_test_agent(&pool, "at-once").await;
        let repo = insert_test_repo(&pool, "at-once-repo").await;
        let schedule = insert_test_schedule(&pool, agent, repo).await;

        // What the second save leaves out keeps what the first one stored.
        let mut body = save(json!({ "backup_sources": ["/etc"] }));
        body.as_object_mut().unwrap().remove("name");
        let rename = "UPDATE schedules SET name = 'first' WHERE id = $1";
        let status = save_during(&pool, schedule, &admin, body.clone(), rename).await;
        assert_eq!(status, StatusCode::OK);
        let row = db::get_schedule_by_id(&pool, schedule).await.unwrap();
        assert_eq!(row.name, "first");
        assert_eq!(paths(&pool, schedule).await, ["/etc"]);

        // The second one's permissions were checked against other hosts.
        insert_test_agent(&pool, "at-once-new").await;
        let add_host = "INSERT INTO schedule_targets (schedule_id, agent_id, execution_order) \
                        SELECT $1, id, 1 FROM agents WHERE hostname = 'at-once-new'";
        body = save(json!({ "name": "second" }));
        let status = save_during(&pool, schedule, &admin, body, add_host).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let row = db::get_schedule_by_id(&pool, schedule).await.unwrap();
        assert_eq!(row.name, "first");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_imported_schedule_gets_its_next_run(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let admin = admin(&pool).await;
        let agent = insert_test_agent(&pool, "imported").await;
        let repo = insert_test_repo(&pool, "imported-repo").await;
        let schedule = insert_test_schedule(&pool, agent, repo).await;
        let (status, mut export) = send(&mut app, "GET", "/api/config/export", &admin, None).await;
        assert_eq!(status, StatusCode::OK);
        sqlx::query("DELETE FROM schedules WHERE id = $1")
            .bind(schedule)
            .execute(&pool)
            .await
            .unwrap();
        let exported = export.pointer("/schedules/0").unwrap().clone();
        let with = |field: &str, value: Value, name: &str| {
            let mut schedule = exported.clone();
            *schedule.get_mut(field).unwrap() = value;
            *schedule.get_mut("name").unwrap() = json!(name);
            schedule
        };
        *export.pointer_mut("/schedules").unwrap() = json!([
            with("enabled", json!(true), "on"),
            with("enabled", json!(false), "off"),
            with("cron_expression", json!("every now and then"), "unreadable"),
        ]);

        let (status, imported) =
            send(&mut app, "POST", "/api/config/import", &admin, Some(export)).await;
        assert_eq!(status, StatusCode::OK, "{imported}");

        let next_runs: Vec<(String, bool)> = sqlx::query_as(
            "SELECT name, next_run_at IS NOT NULL AND next_run_at > NOW() FROM schedules ORDER BY \
             name",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            next_runs,
            [
                ("off".to_owned(), false),
                ("on".to_owned(), true),
                ("unreadable".to_owned(), false),
            ]
        );
        let warnings = imported.get("warnings").unwrap().to_string();
        assert!(
            warnings.contains("will not run until its cron expression is corrected"),
            "{warnings}"
        );
    }

    /// An agent `web-old` whose alias `web-*` also matches a registered agent
    /// and an imported placeholder, all with archives in one repository that
    /// `web-live` is connected for.
    struct Archives {
        app: Router,
        state: server::AppState,
        pool: PgPool,
        session: String,
        repo: i64,
        live: i64,
        inbox: mpsc::Receiver<ServerToAgent>,
    }

    impl Archives {
        async fn new(pool: &PgPool) -> Self {
            let (_, state) = build_test_app_with_state(pool.clone());
            let app = Router::new()
                .route(
                    "/api/agents/{hostname}/delete-archives",
                    post(server::api::agents::delete_agent_archives),
                )
                .with_state(state.clone());
            let session = admin(pool).await;
            let old = insert_test_agent(pool, "web-old").await;
            let live = insert_test_agent(pool, "web-live").await;
            let placeholder = insert_test_agent(pool, "web-older (imported)").await;
            let repo = insert_test_repo(pool, "web-repo").await;
            // Comes first, but is not connected.
            insert_test_schedule(pool, old, repo).await;
            insert_test_schedule(pool, live, repo).await;
            sqlx::query(
                "INSERT INTO agent_hostname_patterns (agent_id, pattern) VALUES ($1, 'web-*')",
            )
            .bind(old)
            .execute(pool)
            .await
            .unwrap();
            for (agent, archive) in [
                (old, "web-old-1"),
                (old, "web-old-2"),
                (live, "web-live-1"),
                (placeholder, "web-older-1"),
            ] {
                insert_archive_report(pool, agent, repo, archive).await;
            }
            let (sender, inbox) = mpsc::channel(8);
            state
                .registry
                .register(live, sender, false, None, None)
                .await;
            Self {
                app,
                state,
                pool: pool.clone(),
                session,
                repo,
                live,
                inbox,
            }
        }

        /// Asks for the deletion and lets the agent handle it with `agent`,
        /// which is handed the archives it is to delete.
        async fn delete<F>(&mut self, agent: impl FnOnce(Vec<String>, Claim<Reply>) -> F) -> Value
        where
            F: Future<Output = ()>,
        {
            let uri = "/api/agents/web-old/delete-archives";
            let request = send(&mut self.app, "POST", uri, &self.session, None);
            let work = async {
                let Some(ServerToAgent::DeleteArchives {
                    request_id,
                    archive_names,
                    ..
                }) = self.inbox.recv().await
                else {
                    panic!("the agent is told to delete the archives")
                };
                let claim = self
                    .state
                    .pending_deletes
                    .claim(&request_id, self.live)
                    .await;
                agent(archive_names, claim).await;
            };
            let ((status, body), ()) = tokio::join!(request, work);
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }

        /// Asks for the deletion, which is to stop before any agent is told.
        async fn refused(&mut self) -> String {
            let uri = "/api/agents/web-old/delete-archives";
            let (status, body) = send(&mut self.app, "POST", uri, &self.session, None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(body.get("success"), Some(&json!(false)));
            assert_eq!(self.audited().await, Vec::<String>::new());
            self.assert_kept().await;
            only_error(&body)
        }

        /// The archives the audit log says were deleted, and from where.
        async fn audited(&self) -> Vec<String> {
            texts(
                &self.pool,
                "SELECT details->>'archive' FROM audit_log WHERE action = 'delete_archive' AND \
                 target_type = 'repo' AND target_id = $1 ORDER BY id",
                self.repo,
            )
            .await
        }

        async fn archives(&self) -> Vec<String> {
            texts(
                &self.pool,
                "SELECT archive_name FROM backup_reports WHERE repo_id = $1 ORDER BY archive_name",
                self.repo,
            )
            .await
        }

        async fn assert_kept(&self) {
            db::get_agent_by_hostname(&self.pool, "web-old", None)
                .await
                .expect("the agent stays while archives of it are left");
        }
    }

    type Reply = (bool, u32, Option<String>);

    /// The answer of an agent that got through `deleted` of the archives.
    fn reply(claim: Claim<Reply>, reply: Reply) {
        let Claim::Claimed(answer) = claim else {
            panic!("the request waits for this agent")
        };
        answer.send(reply).unwrap();
    }

    fn only_error(body: &Value) -> String {
        let [error] = body
            .get("errors")
            .and_then(Value::as_array)
            .unwrap()
            .as_slice()
        else {
            panic!("expected one error: {body}")
        };
        error.as_str().unwrap().to_owned()
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn deleting_an_agents_archives_spares_other_agents_and_is_recorded(pool: PgPool) {
        let mut web = Archives::new(&pool).await;

        let mut told = Vec::new();
        let body = web
            .delete(async |archives, claim| {
                told = archives;
                reply(claim, (true, 3, None));
            })
            .await;

        let own = ["web-old-1", "web-old-2", "web-older-1"];
        assert_eq!(told, own);
        assert_eq!(body.get("success"), Some(&json!(true)));
        assert_eq!(body.get("total_deleted"), Some(&json!(3)));
        assert_eq!(web.audited().await, own);
        assert_eq!(web.archives().await, ["web-live-1"]);
        assert!(
            db::get_agent_by_hostname(&pool, "web-old", None)
                .await
                .is_err()
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_the_archives_an_agent_got_through_are_recorded(pool: PgPool) {
        let mut web = Archives::new(&pool).await;

        let body = web
            .delete(async |_, claim| reply(claim, (false, 1, Some("no space".to_owned()))))
            .await;
        assert_eq!(only_error(&body), format!("repo {}: no space", web.repo));
        assert_eq!(body.get("total_deleted"), Some(&json!(1)));
        assert_eq!(web.audited().await, ["web-old-1"]);
        assert_eq!(
            web.archives().await,
            ["web-live-1", "web-old-2", "web-older-1"]
        );
        web.assert_kept().await;

        // Its records cannot be cleaned up: it still counts as deleted.
        sqlx::query("ALTER TABLE archive_dirs RENAME TO archive_dirs_away")
            .execute(&pool)
            .await
            .unwrap();
        let body = web
            .delete(async |_, claim| reply(claim, (false, 1, None)))
            .await;
        assert_eq!(
            only_error(&body),
            format!("repo {}: unknown error", web.repo)
        );
        assert_eq!(web.audited().await, ["web-old-1", "web-old-2"]);
        web.assert_kept().await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_deletion_without_an_answer_is_recorded_too(pool: PgPool) {
        let mut web = Archives::new(&pool).await;
        let all = ["web-old-1", "web-old-2", "web-older-1"];

        let body = web.delete(async |_, claim| drop(claim)).await;
        assert_eq!(
            only_error(&body),
            format!("repo {}: response channel closed", web.repo)
        );
        assert_eq!(web.audited().await, all);
        assert_eq!(web.archives().await.len(), 4);

        let mut unanswered = None;
        let body = web
            .delete(async |_, claim| {
                unanswered = Some(claim);
                tokio::time::pause();
                tokio::time::advance(Duration::from_secs(301)).await;
                tokio::time::resume();
            })
            .await;
        assert_eq!(only_error(&body), format!("repo {}: timed out", web.repo));
        assert_eq!(web.audited().await, [all, all].concat());
        web.assert_kept().await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_a_deletion_without_an_answer_is_recorded_as_unconfirmed(pool: PgPool) {
        let mut web = Archives::new(&pool).await;

        web.delete(async |_, claim| reply(claim, (false, 1, None)))
            .await;
        web.delete(async |_, claim| drop(claim)).await;

        let recorded = texts(
            &pool,
            "SELECT (details->>'archive') || ' ' || COALESCE(details->>'unconfirmed', 'done') \
             FROM audit_log WHERE action = 'delete_archive' AND target_id = $1 ORDER BY id",
            web.repo,
        )
        .await;
        assert_eq!(
            recorded,
            ["web-old-1 done", "web-old-2 true", "web-older-1 true"]
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn archives_that_cannot_be_deleted_now_are_skipped(pool: PgPool) {
        let mut web = Archives::new(&pool).await;

        let busy = web.state.repo_lock.try_acquire(web.repo).await.unwrap();
        assert!(web.refused().await.contains("is busy"));
        drop(busy);

        web.inbox.close();
        assert!(web.refused().await.contains("failed to send to agent"));
        sqlx::query("DELETE FROM schedule_targets")
            .execute(&pool)
            .await
            .unwrap();
        assert!(web.refused().await.contains("no connected agent"));

        sqlx::query(
            "INSERT INTO append_only_logins (repo_host_id, ssh_user) SELECT repo_host_id, \
             ssh_user FROM repos WHERE id = $1",
        )
        .bind(web.repo)
        .execute(&pool)
        .await
        .unwrap();
        assert!(web.refused().await.contains("is append-only"));
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_role_decides_who_creates_and_deletes_agents(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let admin = admin(&pool).await;
        let (nobody_id, nobody) = user(&pool, "nobody").await;
        give_role(&pool, nobody_id, &["can_view_all_agents"]).await;
        let (creator_id, creator) = user(&pool, "creator").await;
        give_role(
            &pool,
            creator_id,
            &["can_create_agent", "can_delete_own_agent"],
        )
        .await;
        let (deleter_id, deleter) = user(&pool, "deleter").await;
        give_role(&pool, deleter_id, &["can_delete_agent"]).await;
        let (operator_id, operator) = user(&pool, "operator").await;
        grant_role(&pool, operator_id, "operator").await;
        let host = |name: &str| Some(json!({ "hostname": name }));

        let (status, _) = send(&mut app, "POST", "/api/agents", &nobody, host("x")).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        for name in ["own", "own-hidden", "own-foreign"] {
            let (status, body) = send(&mut app, "POST", "/api/agents", &creator, host(name)).await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
        }
        let (status, _) = send(&mut app, "POST", "/api/agents", &admin, host("admins")).await;
        assert_eq!(status, StatusCode::CREATED);
        sqlx::query("UPDATE agents SET is_hidden = true WHERE hostname = 'own-hidden'")
            .execute(&pool)
            .await
            .unwrap();

        for (session, name, expected) in [
            // Seeing an agent is not enough to delete it.
            (&nobody, "own", StatusCode::FORBIDDEN),
            // Nor is the right to delete one's own enough for another's.
            (&operator, "own", StatusCode::FORBIDDEN),
            // One the caller cannot see does not exist for them.
            (&deleter, "own", StatusCode::NOT_FOUND),
            (&creator, "own-hidden", StatusCode::NOT_FOUND),
            (&creator, "admins", StatusCode::NOT_FOUND),
            (&creator, "own", StatusCode::NO_CONTENT),
            (&admin, "own-hidden", StatusCode::NO_CONTENT),
        ] {
            let uri = format!("/api/agents/{name}");
            let (status, _) = send(&mut app, "DELETE", &uri, session, None).await;
            assert_eq!(status, expected, "{name}");
        }

        // The deleter sees the agent once they may read what it backs up to,
        // and a token of theirs only counts for the repositories it names.
        let agent = db::get_agent_by_hostname(&pool, "own-foreign", None)
            .await
            .unwrap()
            .id;
        let repo = insert_test_repo(&pool, "deleter-repo").await;
        let other = insert_test_repo(&pool, "deleter-other").await;
        let schedule = insert_test_schedule(&pool, agent, repo).await;
        add_optional_schedule_copy(&pool, schedule, other).await;
        grant(&pool, deleter_id, repo, &[]).await;
        grant(&pool, deleter_id, other, &[]).await;
        for (repo_ids, expected) in [
            (json!([repo]), StatusCode::FORBIDDEN),
            (json!([repo, other]), StatusCode::NO_CONTENT),
        ] {
            let limited = token(
                &mut app,
                &deleter,
                json!({
                    "role_permissions": ["delete_agent"],
                    "repo_permissions": ["view"],
                    "repo_ids": repo_ids,
                }),
            )
            .await;
            let request =
                bearer_json_request("DELETE", "/api/agents/own-foreign", &limited, &json!({}));
            let (status, body) = answer(&mut app, request).await;
            assert_eq!(status, expected, "{body}");
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_role_decides_who_deletes_schedules(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let agent = insert_test_agent(&pool, "schedule-host").await;
        let repo = insert_test_repo(&pool, "schedule-repo").await;
        let other = insert_test_repo(&pool, "schedule-other").await;
        let (any_id, any) = user(&pool, "deletes-any").await;
        give_role(&pool, any_id, &["can_delete_schedule"]).await;
        let (own_id, own) = user(&pool, "deletes-own").await;
        give_role(&pool, own_id, &["can_delete_own_schedule"]).await;
        grant(&pool, own_id, repo, &[]).await;
        let theirs = insert_test_schedule(&pool, agent, repo).await;
        let foreign = insert_test_schedule(&pool, agent, repo).await;
        sqlx::query("UPDATE schedules SET owner_id = $1 WHERE id = $2")
            .bind(own_id)
            .bind(theirs)
            .execute(&pool)
            .await
            .unwrap();
        let uri = |id: i64| format!("/api/schedules/{id}");

        // The role does not reach a schedule the caller cannot see.
        let (status, _) = send(&mut app, "DELETE", &uri(foreign), &any, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = send(&mut app, "DELETE", &uri(foreign), &own, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, body) = send(&mut app, "DELETE", &uri(theirs), &own, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

        // One whose repository is gone is the admin's to delete.
        let orphan = insert_test_schedule(&pool, agent, repo).await;
        sqlx::query("UPDATE schedules SET repo_id = NULL WHERE id = $1")
            .bind(orphan)
            .execute(&pool)
            .await
            .unwrap();
        let (status, _) = send(&mut app, "DELETE", &uri(orphan), &any, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (repos_id, repos) = user(&pool, "deletes-repos").await;
        give_role(&pool, repos_id, &["can_delete_repo"]).await;
        let (status, body) = send(&mut app, "DELETE", &uri(orphan), &repos, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

        grant(&pool, any_id, repo, &[]).await;
        grant(&pool, any_id, other, &[]).await;
        add_optional_schedule_copy(&pool, foreign, other).await;
        for (repo_ids, expected) in [
            (json!([repo]), StatusCode::FORBIDDEN),
            (json!([repo, other]), StatusCode::NO_CONTENT),
        ] {
            let limited = token(
                &mut app,
                &any,
                json!({
                    "role_permissions": ["delete_schedule"],
                    "repo_permissions": ["view"],
                    "repo_ids": repo_ids,
                }),
            )
            .await;
            let request = bearer_json_request("DELETE", &uri(foreign), &limited, &json!({}));
            let (status, body) = answer(&mut app, request).await;
            assert_eq!(status, expected, "{body}");
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_backup_grant_allows_run_now(pool: PgPool) {
        let (mut app, state) = build_test_app_with_state(pool.clone());
        let agent = insert_test_agent(&pool, "run-host").await;
        let unreachable = insert_test_repo(&pool, "run-unreachable").await;
        let repo = insert_test_repo(&pool, "run-repo").await;
        let schedule = insert_test_schedule(&pool, agent, unreachable).await;
        add_optional_schedule_copy(&pool, schedule, repo).await;
        let (viewer_id, viewer) = user(&pool, "run-viewer").await;
        grant(&pool, viewer_id, repo, &[]).await;
        let (runner_id, runner) = user(&pool, "runner").await;
        grant(&pool, runner_id, repo, &["backup"]).await;
        let run = format!("/api/schedules/{schedule}/run");
        let one = json!({ "repo_ids": [repo] });

        for (session, body, expected) in [
            (&viewer, one.clone(), StatusCode::FORBIDDEN),
            (&runner, json!({}), StatusCode::FORBIDDEN),
            (&runner, one, StatusCode::ACCEPTED),
        ] {
            let (status, answer) = send(&mut app, "POST", &run, session, Some(body)).await;
            assert_eq!(status, expected, "{answer}");
        }
        assert_eq!(pending_report_agents(&pool, schedule).await, [agent]);
        // Starting a backup is not changing the schedule, nor stopping one.
        for (method, uri) in [
            ("POST", format!("/api/schedules/{schedule}/cancel")),
            ("DELETE", format!("/api/schedules/{schedule}")),
        ] {
            let (status, _) = send(&mut app, method, &uri, &runner, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        }
        state
            .background_task_tracker
            .assert_idle(Duration::from_secs(30))
            .await;
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_schedule_shows_only_runs_of_repositories_the_caller_reads(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let admin = admin(&pool).await;
        let agent = insert_test_agent(&pool, "runs-host").await;
        let seen = insert_test_repo(&pool, "runs-seen").await;
        let secret = insert_test_repo(&pool, "runs-secret").await;
        let schedule = insert_test_schedule(&pool, agent, seen).await;
        add_optional_schedule_copy(&pool, schedule, secret).await;
        for repo in [seen, secret] {
            let report = insert_failed_report(&pool, agent, repo).await;
            sqlx::query("UPDATE backup_reports SET schedule_id = $1 WHERE id = $2")
                .bind(schedule)
                .bind(report)
                .execute(&pool)
                .await
                .unwrap();
        }
        let (reader_id, reader) = user(&pool, "runs-reader").await;
        grant(&pool, reader_id, seen, &[]).await;
        let base = format!("/api/schedules/{schedule}");
        let failed = format!("{base}/reports/failed");
        let repos_of = |list: &Value| -> Vec<i64> {
            list.as_array()
                .unwrap()
                .iter()
                .filter_map(|entry| entry.get("repo_id").and_then(Value::as_i64))
                .collect()
        };

        for (session, expected) in [(&reader, vec![seen]), (&admin, vec![seen, secret])] {
            let count = json!(expected.len());
            let uri = format!("{base}/reports");
            let (status, body) = send(&mut app, "GET", &uri, session, None).await;
            assert_eq!(status, StatusCode::OK);
            let mut reported = repos_of(body.get("reports").unwrap());
            reported.sort_unstable();
            assert_eq!(reported, expected);
            assert_eq!(body.get("total"), Some(&count));
            let uri = format!("{failed}/count");
            let (_, body) = send(&mut app, "GET", &uri, session, None).await;
            assert_eq!(body.get("count"), Some(&count));
            let uri = format!("{base}/repos");
            let (_, body) = send(&mut app, "GET", &uri, session, None).await;
            assert_eq!(repos_of(&body), expected);
        }

        let (status, _) = send(&mut app, "DELETE", &failed, &reader, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        grant(&pool, reader_id, seen, &["modify_schedules"]).await;
        for (session, left) in [(&reader, vec![secret]), (&admin, vec![])] {
            let (status, body) = send(&mut app, "DELETE", &failed, session, None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body.get("deleted"), Some(&json!(1)));
            let repos: Vec<i64> = sqlx::query_scalar("SELECT repo_id FROM backup_reports")
                .fetch_all(&pool)
                .await
                .unwrap();
            assert_eq!(repos, left);
        }

        // Changing the repositories would drop the one they cannot see.
        let body = save(json!({ "repo_targets": [{ "repo_id": seen }] }));
        let (status, body) = send(&mut app, "PUT", &base, &reader, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.to_string().contains("you may not see"), "{body}");
        let (status, body) = send(&mut app, "PUT", &base, &reader, Some(save(json!({})))).await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn the_dashboard_keeps_quotas_from_whoever_may_not_see_them(pool: PgPool) {
        let mut app = build_test_app(pool.clone());
        let admin = admin(&pool).await;
        let repo = insert_test_repo(&pool, "capacity-repo").await;
        db::quota::upsert_quota(
            &pool,
            repo,
            Some(1_000),
            Some(2_000),
            shared::types::QuotaAction::NotifyOnly,
            shared::types::QuotaAction::NotifyOnly,
            true,
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO repo_stats (repo_id, deduplicated_size) VALUES ($1, 5000) ON CONFLICT \
             (repo_id) DO UPDATE SET deduplicated_size = 5000",
        )
        .bind(repo)
        .execute(&pool)
        .await
        .unwrap();
        let (reader_id, reader) = user(&pool, "quota-reader").await;
        grant(&pool, reader_id, repo, &["backup", "modify_schedules"]).await;
        let (auditor_id, auditor) = user(&pool, "quota-auditor").await;
        give_role(&pool, auditor_id, &["can_view_all_repos"]).await;

        for (session, limit, finding) in [
            (&reader, Value::Null, false),
            (&auditor, json!(2_000), true),
            (&admin, json!(2_000), true),
        ] {
            let uri = "/api/stats/dashboard-overview";
            let (status, body) = send(&mut app, "GET", uri, session, None).await;
            assert_eq!(status, StatusCode::OK);
            let capacity = body.pointer("/repository_capacity/0").unwrap();
            assert_eq!(capacity.get("quota_bytes"), Some(&limit), "{capacity}");
            assert_eq!(
                capacity.get("quota_utilization_percent").unwrap().is_null(),
                !finding,
                "{capacity}"
            );
            let findings = body.get("findings").unwrap().to_string();
            assert_eq!(findings.contains("quota"), finding, "{findings}");
        }
    }
}
