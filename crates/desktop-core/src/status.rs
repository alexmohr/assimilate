// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::sync::Arc;

use jiff::ZonedDateTime;
use shared::{responses::HealthSummaryResponse, time::Timestamp, types::BackupStatus};
use tokio::sync::Mutex;

use crate::{
    provision::{AdminSession, LocalServer, ProvisionError},
    secrets::Secret,
    tray::{BackupAction, TrayStatus, TrayView},
};

/// How this computer's backups are doing, as the tray icon shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupHealth {
    /// No enabled schedule backs anything up.
    NothingScheduled,
    /// Schedules exist, but none has finished a backup yet.
    Waiting,
    /// Every scheduled backup's last run succeeded and none is overdue.
    UpToDate,
    /// At least one scheduled backup needs looking at.
    NeedsAttention {
        /// Backups whose last finished run failed.
        failed: usize,
        /// Backups that are overdue, among those whose last run didn't fail.
        overdue: usize,
    },
}

impl BackupHealth {
    /// Sums up `/api/stats/health`: one entry per schedule and repository.
    ///
    /// A backup counts as failed by its last *finished* run, so a retry
    /// that is still running doesn't hide the failure. Disabled schedules
    /// are left out: nothing will run them, so an old failure there isn't
    /// news.
    #[must_use]
    pub fn from_entries(entries: &[HealthSummaryResponse]) -> Self {
        let scheduled: Vec<&HealthSummaryResponse> = entries
            .iter()
            .filter(|entry| entry.schedule_enabled != Some(false))
            .collect();
        let failed = scheduled
            .iter()
            .filter(|entry| entry.last_backup_status == Some(BackupStatus::Failed))
            .count();
        let overdue = scheduled
            .iter()
            .filter(|entry| entry.last_backup_status != Some(BackupStatus::Failed))
            .filter(|entry| entry.is_overdue)
            .count();
        if failed > 0 || overdue > 0 {
            Self::NeedsAttention { failed, overdue }
        } else if scheduled.is_empty() {
            Self::NothingScheduled
        } else if scheduled.iter().all(|entry| entry.last_backup_at.is_none()) {
            Self::Waiting
        } else {
            Self::UpToDate
        }
    }

    /// Whether the tray icon should draw attention to itself.
    #[must_use]
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::NeedsAttention { .. })
    }

    /// The failed backups alone, without any that are only overdue. `None`
    /// when none failed.
    #[must_use]
    pub fn failed(self) -> Option<Self> {
        match self {
            Self::NeedsAttention { failed, .. } if failed > 0 => {
                Some(Self::NeedsAttention { failed, overdue: 0 })
            }
            Self::NeedsAttention { .. }
            | Self::NothingScheduled
            | Self::Waiting
            | Self::UpToDate => None,
        }
    }

    /// The tray icon's tooltip.
    #[must_use]
    pub fn tooltip(self) -> String {
        match self {
            Self::NothingScheduled => "Assimilate: no backups scheduled".to_owned(),
            Self::Waiting => "Assimilate: waiting for the first backup".to_owned(),
            Self::UpToDate => "Assimilate: backups are up to date".to_owned(),
            Self::NeedsAttention { failed, overdue } => {
                let parts: Vec<String> = [(failed, "failed"), (overdue, "overdue")]
                    .into_iter()
                    .filter(|&(count, _)| count > 0)
                    .map(|(count, what)| format!("{} {what}", backups(count)))
                    .collect();
                format!("Assimilate: {}", parts.join(", "))
            }
        }
    }
}

/// "1 backup", "2 backups".
fn backups(count: usize) -> String {
    if count == 1 {
        "1 backup".to_owned()
    } else {
        format!("{count} backups")
    }
}

/// How the app is signed in to the local server.
#[derive(Debug)]
struct Access {
    session: AdminSession,
    /// The admin password, until the server refuses it.
    password: Option<Secret>,
}

/// Asks the local server how its backups are doing, and starts and pauses
/// them.
///
/// A session lasts a day, less than the app usually runs, so an expired one
/// is replaced by signing in again.
#[derive(Debug, Clone)]
pub struct BackupStatusSource {
    server: LocalServer,
    access: Arc<Mutex<Access>>,
}

impl BackupStatusSource {
    /// A source that asks `server` as the signed-in admin, whose `password`
    /// replaces `session` once that has expired.
    #[must_use]
    pub fn new(server: LocalServer, session: AdminSession, password: Secret) -> Self {
        Self {
            server,
            access: Arc::new(Mutex::new(Access {
                session,
                password: Some(password),
            })),
        }
    }

    /// The current [`BackupHealth`].
    ///
    /// # Errors
    ///
    /// Fails if the server can't be reached or refuses the request.
    pub async fn fetch(&self) -> Result<BackupHealth, ProvisionError> {
        Ok(self.tray_status().await?.health)
    }

    /// Everything the tray shows.
    ///
    /// # Errors
    ///
    /// Fails if the server can't be reached or refuses a request.
    pub async fn tray_status(&self) -> Result<TrayStatus, ProvisionError> {
        let session = self.session().await?;
        let entries = self.server.health_summary(&session).await?;
        let schedules = self.server.schedules(&session).await?;
        let running = self.server.schedules_in_flight(&session).await?;
        let paused_until = self.server.schedule_pause(&session).await?.paused_until;
        Ok(TrayStatus {
            health: BackupHealth::from_entries(&entries),
            last_backup: entries
                .iter()
                .filter_map(|entry| entry.last_success_at)
                .max(),
            next_backup: schedules
                .iter()
                .filter(|schedule| schedule.backs_up())
                .filter_map(|schedule| schedule.next_run_at)
                .min(),
            paused_until,
            running: schedules
                .iter()
                .any(|schedule| schedule.backs_up() && running.contains(&schedule.id)),
        })
    }

    /// What the tray shows now, with times in this computer's timezone.
    ///
    /// # Errors
    ///
    /// Fails if the server can't be reached or refuses a request.
    pub async fn view(&self) -> Result<TrayView, ProvisionError> {
        Ok(self.tray_status().await?.view(&ZonedDateTime::now()))
    }

    /// Does what a tray menu entry asks for.
    ///
    /// # Errors
    ///
    /// Fails if the server can't be reached or refuses a request.
    pub async fn perform(&self, action: BackupAction) -> Result<(), ProvisionError> {
        match action {
            BackupAction::BackUpNow => {
                let started = self.back_up_now().await?;
                tracing::info!(started, "backups started from the tray");
                Ok(())
            }
            BackupAction::Pause(pause) => self.pause(pause.until(&ZonedDateTime::now())?).await,
            BackupAction::Resume => self.resume().await,
        }
    }

    /// Starts every enabled backup schedule that isn't running already, and
    /// returns how many it started. A pause doesn't stop it.
    ///
    /// # Errors
    ///
    /// Fails if the server can't be reached or refuses a request; the other
    /// schedules are started all the same.
    pub async fn back_up_now(&self) -> Result<usize, ProvisionError> {
        let session = self.session().await?;
        let schedules = self.server.schedules(&session).await?;
        let running = self.server.schedules_in_flight(&session).await?;
        let mut started = 0usize;
        let mut failure = None;
        for schedule in schedules
            .iter()
            .filter(|schedule| schedule.backs_up() && !running.contains(&schedule.id))
        {
            match self.server.run_schedule(&session, schedule.id).await {
                Ok(()) => started = started.saturating_add(1),
                Err(e) => failure = failure.or(Some(e)),
            }
        }
        failure.map_or(Ok(started), Err)
    }

    /// Pauses every schedule until `until`.
    ///
    /// # Errors
    ///
    /// Fails if the server can't be reached or refuses the request.
    pub async fn pause(&self, until: Timestamp) -> Result<(), ProvisionError> {
        let session = self.session().await?;
        self.server.pause_schedules(&session, until).await
    }

    /// Ends the pause.
    ///
    /// # Errors
    ///
    /// Fails if the server can't be reached or refuses the request.
    pub async fn resume(&self) -> Result<(), ProvisionError> {
        let session = self.session().await?;
        self.server.resume_schedules(&session).await
    }

    /// A session the server accepts now.
    ///
    /// A password the server refuses, because it was changed in the web UI,
    /// is not tried again: once a minute, it would lock the admin out.
    async fn session(&self) -> Result<AdminSession, ProvisionError> {
        let mut access = self.access.lock().await;
        if self.server.is_signed_in(&access.session).await? {
            return Ok(access.session.clone());
        }
        let password = access.password.as_ref().ok_or(ProvisionError::SignedOut)?;
        match self.server.sign_in_again(password).await {
            Ok(session) => {
                access.session = session.clone();
                Ok(session)
            }
            Err(e) => {
                if matches!(
                    e,
                    ProvisionError::SignedOut | ProvisionError::TwoFactorEnabled
                ) {
                    access.password = None;
                }
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        status: Option<BackupStatus>,
        overdue: bool,
        enabled: Option<bool>,
    ) -> HealthSummaryResponse {
        HealthSummaryResponse {
            repo_id: 1,
            schedule_id: 1,
            hostname: "laptop".to_owned(),
            target_name: "home".to_owned(),
            last_status: status,
            last_backup_at: status.map(|_| Timestamp::now()),
            last_backup_status: status,
            last_success_at: None,
            is_overdue: overdue,
            last_error_message: None,
            cron_expression: Some("0 2 * * *".to_owned()),
            schedule_enabled: enabled,
            consecutive_missed_backups: 0,
            missed_backup_threshold: 3,
        }
    }

    const OK: Option<BackupStatus> = Some(BackupStatus::Success);
    const FAILED: Option<BackupStatus> = Some(BackupStatus::Failed);
    const ENABLED: Option<bool> = Some(true);

    #[test]
    fn nothing_scheduled_without_enabled_schedules() {
        assert_eq!(
            BackupHealth::from_entries(&[]),
            BackupHealth::NothingScheduled
        );
        assert_eq!(
            BackupHealth::from_entries(&[entry(OK, false, Some(false))]),
            BackupHealth::NothingScheduled
        );
    }

    #[test]
    fn waiting_until_a_backup_has_finished() {
        assert_eq!(
            BackupHealth::from_entries(&[entry(None, false, ENABLED)]),
            BackupHealth::Waiting
        );
    }

    #[test]
    fn up_to_date_when_every_backup_succeeded() {
        let entries = [
            entry(OK, false, ENABLED),
            entry(Some(BackupStatus::Warning), false, None),
        ];

        assert_eq!(BackupHealth::from_entries(&entries), BackupHealth::UpToDate);
    }

    #[test]
    fn counts_failed_and_overdue_backups() {
        let entries = [
            entry(FAILED, false, ENABLED),
            // Failed and overdue counts once, as failed.
            entry(FAILED, true, ENABLED),
            entry(OK, true, ENABLED),
            entry(OK, false, ENABLED),
        ];

        assert_eq!(
            BackupHealth::from_entries(&entries),
            BackupHealth::NeedsAttention {
                failed: 2,
                overdue: 1
            }
        );
    }

    #[test]
    fn a_failure_counts_by_the_last_finished_run() {
        // A retry is running (no outcome yet) after the last run failed.
        let mut retrying = entry(FAILED, false, ENABLED);
        retrying.last_status = None;

        assert!(BackupHealth::from_entries(&[retrying]).needs_attention());
    }

    #[test]
    fn a_disabled_schedule_never_needs_attention() {
        let entries = [entry(FAILED, true, Some(false)), entry(OK, false, ENABLED)];

        assert_eq!(BackupHealth::from_entries(&entries), BackupHealth::UpToDate);
    }

    #[test]
    fn the_tooltip_names_what_needs_attention() {
        let tooltip = |failed, overdue| BackupHealth::NeedsAttention { failed, overdue }.tooltip();

        assert_eq!(tooltip(1, 0), "Assimilate: 1 backup failed");
        assert_eq!(tooltip(0, 2), "Assimilate: 2 backups overdue");
        assert_eq!(
            tooltip(2, 1),
            "Assimilate: 2 backups failed, 1 backup overdue"
        );
        assert_eq!(
            BackupHealth::UpToDate.tooltip(),
            "Assimilate: backups are up to date"
        );
        assert_eq!(
            BackupHealth::Waiting.tooltip(),
            "Assimilate: waiting for the first backup"
        );
        assert_eq!(
            BackupHealth::NothingScheduled.tooltip(),
            "Assimilate: no backups scheduled"
        );
    }

    use std::collections::HashMap;

    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpListener,
        sync::mpsc,
    };

    use crate::tray::Pause;

    /// Requests as the fake server got them: "METHOD path", and the body.
    type Seen = mpsc::UnboundedReceiver<(String, String)>;

    /// Answers "METHOD path" with a status and a body until the test is over;
    /// anything else gets a 404. A login gets a session cookie.
    async fn serve(routes: &[(&'static str, u16, &'static str)]) -> (BackupStatusSource, Seen) {
        let routes: HashMap<_, _> = routes
            .iter()
            .map(|&(route, status, body)| (route, (status, body)))
            .collect();
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let server = LocalServer::new(listener.local_addr().unwrap().port()).unwrap();
        let (tell, seen) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (route, body) = read_request(&mut stream).await;
                let (status, reply) = routes.get(route.as_str()).copied().unwrap_or((404, ""));
                let _ = tell.send((route, body));
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: \
                     close\r\nSet-Cookie: session=renewed\r\n\r\n{reply}",
                    reply.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let source = BackupStatusSource::new(
            server,
            AdminSession::for_tests("first"),
            Secret::from_stored("password".to_owned()),
        );
        (source, seen)
    }

    async fn read_request(stream: &mut tokio::net::TcpStream) -> (String, String) {
        let mut text = String::new();
        let mut chunk = [0u8; 4096];
        while !is_whole_request(&text) {
            let read = stream.read(&mut chunk).await.unwrap();
            assert!(read > 0, "the request broke off after {text:?}");
            text.push_str(&String::from_utf8_lossy(chunk.get(..read).unwrap()));
        }
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let route = head.split(' ').take(2).collect::<Vec<_>>().join(" ");
        (route, body.to_owned())
    }

    fn is_whole_request(text: &str) -> bool {
        text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
            let length = head
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| line.strip_prefix("content-length: ")?.parse::<usize>().ok());
            body.len() >= length.unwrap_or(0)
        })
    }

    /// The requests that change something, in order.
    fn changes(seen: &mut Seen) -> Vec<(String, String)> {
        std::iter::from_fn(|| seen.try_recv().ok())
            .filter(|(route, _)| !route.starts_with("GET "))
            .collect()
    }

    const SIGNED_IN: (&str, u16, &str) = ("GET /api/auth/me", 200, "{}");
    const HEALTH: (&str, u16, &str) = (
        "GET /api/stats/health",
        200,
        r#"[{"repo_id":1,"schedule_id":1,"hostname":"laptop","target_name":"home",
            "last_status":"success","last_backup_at":"2026-10-17T02:05:00Z",
            "last_backup_status":"success","last_success_at":"2026-10-17T02:05:00Z",
            "is_overdue":false,"last_error_message":null,"cron_expression":"0 2 * * *",
            "schedule_enabled":true,"consecutive_missed_backups":0,"missed_backup_threshold":3}]"#,
    );
    /// Two backup schedules that run, and three that make no backups: one
    /// turned off, a check, and one without a repository.
    const SCHEDULES: (&str, u16, &str) = (
        "GET /api/schedules",
        200,
        r#"[{"id":1,"enabled":true,"schedule_type":"backup","repo_id":1,
             "next_run_at":"2026-10-18T02:00:00Z"},
            {"id":2,"enabled":true,"schedule_type":"backup","repo_id":1,
             "next_run_at":"2026-10-17T20:00:00Z"},
            {"id":3,"enabled":false,"schedule_type":"backup","repo_id":1,
             "next_run_at":"2026-10-17T03:00:00Z"},
            {"id":4,"enabled":true,"schedule_type":"check","repo_id":1,
             "next_run_at":"2026-10-17T04:00:00Z"},
            {"id":5,"enabled":true,"schedule_type":"backup","repo_id":null,"next_run_at":null}]"#,
    );
    const RUNS: &str = "GET /api/stats/activity?limit=200";
    const FIRST_IS_RUNNING: (&str, u16, &str) = (
        RUNS,
        200,
        r#"[{"schedule_id":1,"status":"started"},{"schedule_id":2,"status":"success"},
            {"schedule_id":null,"status":"pending"}]"#,
    );
    const NONE_IS_RUNNING: (&str, u16, &str) = (RUNS, 200, "[]");
    const PAUSE: &str = "GET /api/schedules/pause";
    const NOT_PAUSED: (&str, u16, &str) = (PAUSE, 200, r#"{"paused_until":null}"#);

    #[tokio::test]
    async fn the_tray_status_is_put_together_from_the_servers_answers() {
        let until = r#"{"paused_until":"2026-10-17T18:00:00Z"}"#;
        let (source, _seen) = serve(&[
            SIGNED_IN,
            HEALTH,
            SCHEDULES,
            FIRST_IS_RUNNING,
            (PAUSE, 200, until),
        ])
        .await;

        let status = source.tray_status().await.unwrap();

        assert_eq!(
            status,
            TrayStatus {
                health: BackupHealth::UpToDate,
                last_backup: Timestamp::utc(2026, 10, 17, 2, 5, 0),
                next_backup: Timestamp::utc(2026, 10, 17, 20, 0, 0),
                paused_until: Timestamp::utc(2026, 10, 17, 18, 0, 0),
                running: true,
            }
        );
        assert_eq!(source.fetch().await.unwrap(), BackupHealth::UpToDate);
        assert!(source.view().await.unwrap().can_resume);
    }

    #[tokio::test]
    async fn back_up_now_starts_every_backup_schedule_that_is_not_running() {
        let (source, mut seen) = serve(&[
            SIGNED_IN,
            SCHEDULES,
            FIRST_IS_RUNNING,
            ("POST /api/schedules/2/run", 202, ""),
        ])
        .await;

        source.perform(BackupAction::BackUpNow).await.unwrap();

        assert_eq!(
            changes(&mut seen),
            [("POST /api/schedules/2/run".to_owned(), String::new())]
        );
    }

    #[tokio::test]
    async fn one_schedule_that_cannot_start_does_not_stop_the_others() {
        let (source, mut seen) = serve(&[
            SIGNED_IN,
            SCHEDULES,
            NONE_IS_RUNNING,
            ("POST /api/schedules/1/run", 500, ""),
            ("POST /api/schedules/2/run", 202, ""),
        ])
        .await;

        let failed = source.back_up_now().await.unwrap_err();

        assert_eq!(
            failed.to_string(),
            "run schedule failed with HTTP 500 Internal Server Error"
        );
        assert_eq!(changes(&mut seen).len(), 2);
    }

    #[tokio::test]
    async fn a_pause_is_asked_for_and_ended() {
        let (source, mut seen) = serve(&[
            SIGNED_IN,
            ("PUT /api/schedules/pause", 200, "{}"),
            ("DELETE /api/schedules/pause", 200, "{}"),
        ])
        .await;
        let before = Timestamp::now();

        source
            .perform(BackupAction::Pause(Pause::OneHour))
            .await
            .unwrap();
        source.perform(BackupAction::Resume).await.unwrap();

        let changes = changes(&mut seen);
        let routes: Vec<_> = changes.iter().map(|(route, _)| route.as_str()).collect();
        assert_eq!(
            routes,
            ["PUT /api/schedules/pause", "DELETE /api/schedules/pause"]
        );
        let (_, body) = changes.first().unwrap();
        let asked: shared::responses::PauseSchedulesRequest = serde_json::from_str(body).unwrap();
        assert_eq!(asked.until.since(before).as_mins(), 60);
    }

    #[tokio::test]
    async fn an_expired_session_is_replaced_by_signing_in_again() {
        let (source, mut seen) = serve(&[
            ("GET /api/auth/me", 401, ""),
            ("POST /api/auth/login", 200, "{}"),
            ("DELETE /api/schedules/pause", 200, "{}"),
        ])
        .await;

        source.resume().await.unwrap();

        let changes = changes(&mut seen);
        let (login, credentials) = changes.first().unwrap();
        assert_eq!(login, "POST /api/auth/login");
        assert!(credentials.contains(r#""username":"admin""#));
        let session = source.access.lock().await.session.clone();
        assert_eq!(session.cookie_value().expose(), "renewed");
    }

    #[tokio::test]
    async fn a_refused_password_is_not_tried_again() {
        let (source, mut seen) = serve(&[
            ("GET /api/auth/me", 401, ""),
            ("POST /api/auth/login", 401, ""),
        ])
        .await;

        for _ in 0..2 {
            assert!(matches!(
                source.resume().await,
                Err(ProvisionError::SignedOut)
            ));
        }

        assert_eq!(changes(&mut seen).len(), 1, "one login, not two");
    }

    #[tokio::test]
    async fn a_login_that_fails_otherwise_is_tried_again() {
        let (source, mut seen) = serve(&[
            ("GET /api/auth/me", 401, ""),
            ("POST /api/auth/login", 500, ""),
        ])
        .await;

        for _ in 0..2 {
            source.resume().await.unwrap_err();
        }

        assert_eq!(changes(&mut seen).len(), 2);
    }

    #[tokio::test]
    async fn a_server_in_trouble_is_not_taken_for_an_expired_session() {
        let (source, mut seen) = serve(&[("GET /api/auth/me", 500, ""), NOT_PAUSED]).await;

        assert_eq!(
            source.resume().await.unwrap_err().to_string(),
            "session check failed with HTTP 500 Internal Server Error"
        );
        assert_eq!(changes(&mut seen), []);
    }
}
