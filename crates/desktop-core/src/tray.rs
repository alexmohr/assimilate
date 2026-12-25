// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the tray icon's menu offers and says, apart from drawing it: the
//! actions behind its entries, how long each pause lasts, and the text for
//! the state the backups are in.

use jiff::{ToSpan as _, ZonedDateTime, civil::Weekday};
use shared::time::Timestamp;

use crate::status::BackupHealth;

/// The time of day a pause until another day ends: before most people start
/// work, so a backup it held back is done early.
const MORNING_HOUR: i8 = 8;

/// How long the tray pauses backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// For an hour.
    OneHour,
    /// For four hours.
    FourHours,
    /// Until tomorrow morning.
    Tomorrow,
    /// Until the morning of the next Monday after today.
    Monday,
}

impl Pause {
    /// Every choice, in the order the menu shows them.
    pub const ALL: [Self; 4] = [Self::OneHour, Self::FourHours, Self::Tomorrow, Self::Monday];

    /// The menu entry's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::OneHour => "For 1 hour",
            Self::FourHours => "For 4 hours",
            Self::Tomorrow => "Until tomorrow, 08:00",
            Self::Monday => "Until Monday, 08:00",
        }
    }

    /// When a pause that starts at `now` ends, in `now`'s timezone.
    ///
    /// # Errors
    ///
    /// Fails if that moment lies beyond the calendar.
    pub fn until(self, now: &ZonedDateTime) -> Result<Timestamp, jiff::Error> {
        let today = now.date();
        let day = match self {
            Self::OneHour => return Ok(now.checked_add(1.hour())?.timestamp().into()),
            Self::FourHours => return Ok(now.checked_add(4.hours())?.timestamp().into()),
            Self::Tomorrow => today.tomorrow()?,
            Self::Monday => today.nth_weekday(1, Weekday::Monday)?,
        };
        let morning = day
            .at(MORNING_HOUR, 0, 0, 0)
            .to_zoned_datetime(now.time_zone().clone())?;
        Ok(morning.timestamp().into())
    }
}

/// What a menu entry does to the backups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupAction {
    /// Run every backup schedule now.
    BackUpNow,
    /// Pause the schedules.
    Pause(Pause),
    /// End the pause.
    Resume,
}

/// What a menu entry does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    /// Show the window.
    Open,
    /// Start or pause backups.
    Backups(BackupAction),
    /// Stop everything and quit.
    Quit,
}

impl TrayAction {
    const ALL: [Self; 8] = [
        Self::Open,
        Self::Backups(BackupAction::BackUpNow),
        Self::Backups(BackupAction::Pause(Pause::OneHour)),
        Self::Backups(BackupAction::Pause(Pause::FourHours)),
        Self::Backups(BackupAction::Pause(Pause::Tomorrow)),
        Self::Backups(BackupAction::Pause(Pause::Monday)),
        Self::Backups(BackupAction::Resume),
        Self::Quit,
    ];

    /// The menu entry's id.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Backups(BackupAction::BackUpNow) => "back-up-now",
            Self::Backups(BackupAction::Pause(Pause::OneHour)) => "pause-1h",
            Self::Backups(BackupAction::Pause(Pause::FourHours)) => "pause-4h",
            Self::Backups(BackupAction::Pause(Pause::Tomorrow)) => "pause-tomorrow",
            Self::Backups(BackupAction::Pause(Pause::Monday)) => "pause-monday",
            Self::Backups(BackupAction::Resume) => "resume",
            Self::Quit => "quit",
        }
    }

    /// The action of the menu entry called `id`.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.id().eq(id))
    }
}

/// How this computer's backups stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrayStatus {
    /// How the last runs went.
    pub health: BackupHealth,
    /// When a backup last produced an archive.
    pub last_backup: Option<Timestamp>,
    /// When the next scheduled backup is due.
    pub next_backup: Option<Timestamp>,
    /// When the pause in force ends.
    pub paused_until: Option<Timestamp>,
    /// Whether a backup is running or queued.
    pub running: bool,
}

/// Everything the tray shows for a [`TrayStatus`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayView {
    /// The icon's tooltip, which is also the menu's first line: Linux desktops
    /// show no tooltip.
    pub tooltip: String,
    /// Whether the icon gets its red dot.
    pub attention: bool,
    /// The line that says when the last backup was.
    pub last_backup: String,
    /// The line that says when the next one is due.
    pub next_backup: String,
    /// The label of the entry that starts a backup.
    pub back_up_now: &'static str,
    /// Whether that entry can be picked.
    pub can_back_up: bool,
    /// Whether there is a pause to end.
    pub can_resume: bool,
}

impl TrayView {
    /// Before the server has said anything.
    #[must_use]
    pub fn starting() -> Self {
        Self {
            tooltip: "Assimilate".to_owned(),
            attention: false,
            last_backup: "Last backup: not known yet".to_owned(),
            next_backup: "Next backup: not known yet".to_owned(),
            back_up_now: BACK_UP_NOW,
            can_back_up: false,
            can_resume: false,
        }
    }
}

const BACK_UP_NOW: &str = "Back up now";

impl TrayStatus {
    /// What the tray shows at `now`, with times in `now`'s timezone.
    #[must_use]
    pub fn view(&self, now: &ZonedDateTime) -> TrayView {
        // Nobody asked for backups while they're paused, so one that is late
        // because of it isn't news. One that failed still is.
        let failed = self.health.failed();
        let paused = self
            .paused_until
            .map(|until| format!("paused until {}", moment(until, now)));
        let tooltip = match (&paused, failed) {
            (None, _) => self.health.tooltip(),
            (Some(paused), None) => format!("Assimilate: backups {paused}"),
            (Some(paused), Some(failed)) => format!("{}, {paused}", failed.tooltip()),
        };
        let last_backup = self
            .last_backup
            .map_or_else(|| "none yet".to_owned(), |at| moment(at, now));
        let next_backup = match (paused, self.next_backup) {
            (_, None) => "none scheduled".to_owned(),
            (Some(paused), Some(_)) => paused,
            (None, Some(at)) if at <= now.timestamp().into() => "due now".to_owned(),
            (None, Some(at)) => moment(at, now),
        };
        TrayView {
            tooltip,
            attention: if self.paused_until.is_some() {
                failed.is_some()
            } else {
                self.health.needs_attention()
            },
            last_backup: format!("Last backup: {last_backup}"),
            next_backup: format!("Next backup: {next_backup}"),
            back_up_now: if self.running {
                "Backing up..."
            } else {
                BACK_UP_NOW
            },
            can_back_up: !self.running && self.health != BackupHealth::NothingScheduled,
            can_resume: self.paused_until.is_some(),
        }
    }
}

/// "today, 14:00", "tomorrow, 08:00" or "Mon 4 Jan, 08:00", as seen at `now`.
fn moment(at: Timestamp, now: &ZonedDateTime) -> String {
    let at = at.to_zoned(now.time_zone().clone());
    let (today, day) = (now.date(), at.date());
    let is = |other: Result<jiff::civil::Date, jiff::Error>| other.is_ok_and(|other| other == day);
    let day = if day == today {
        "today".to_owned()
    } else if is(today.tomorrow()) {
        "tomorrow".to_owned()
    } else if is(today.yesterday()) {
        "yesterday".to_owned()
    } else {
        at.strftime("%a %-d %b").to_string()
    };
    format!("{day}, {}", at.strftime("%H:%M"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Friday afternoon in a timezone that isn't UTC.
    fn now() -> ZonedDateTime {
        "2026-12-25T15:30:00[Europe/Berlin]".parse().unwrap()
    }

    fn at(text: &str) -> Timestamp {
        format!("{text}[Europe/Berlin]")
            .parse::<ZonedDateTime>()
            .unwrap()
            .timestamp()
            .into()
    }

    fn up_to_date() -> TrayStatus {
        TrayStatus {
            health: BackupHealth::UpToDate,
            last_backup: Some(at("2026-12-25T02:04:00")),
            next_backup: Some(at("2026-12-26T02:00:00")),
            paused_until: None,
            running: false,
        }
    }

    #[test]
    fn a_pause_ends_when_its_label_says() {
        for (pause, until) in [
            (Pause::OneHour, "2026-12-25T16:30:00"),
            (Pause::FourHours, "2026-12-25T19:30:00"),
            (Pause::Tomorrow, "2026-12-26T08:00:00"),
            (Pause::Monday, "2026-12-28T08:00:00"),
        ] {
            assert_eq!(pause.until(&now()).unwrap(), at(until), "{}", pause.label());
        }
        // On a Monday it's the next one.
        let monday = "2026-12-28T07:00:00[Europe/Berlin]".parse().unwrap();
        assert_eq!(
            Pause::Monday.until(&monday).unwrap(),
            at("2027-01-04T08:00:00")
        );
    }

    #[test]
    fn the_pauses_are_offered_shortest_first() {
        assert_eq!(
            Pause::ALL.map(Pause::label),
            [
                "For 1 hour",
                "For 4 hours",
                "Until tomorrow, 08:00",
                "Until Monday, 08:00"
            ]
        );
    }

    #[test]
    fn every_entry_is_found_by_its_own_id() {
        for action in TrayAction::ALL {
            assert_eq!(TrayAction::from_id(action.id()), Some(action));
        }
        for pause in Pause::ALL {
            assert!(TrayAction::ALL.contains(&TrayAction::Backups(BackupAction::Pause(pause))));
        }
        assert_eq!(TrayAction::from_id("status"), None);
    }

    #[test]
    fn the_menu_says_when_the_last_and_the_next_backup_are() {
        let view = up_to_date().view(&now());

        assert_eq!(
            view,
            TrayView {
                tooltip: "Assimilate: backups are up to date".to_owned(),
                attention: false,
                last_backup: "Last backup: today, 02:04".to_owned(),
                next_backup: "Next backup: tomorrow, 02:00".to_owned(),
                back_up_now: "Back up now",
                can_back_up: true,
                can_resume: false,
            }
        );
    }

    #[test]
    fn other_days_are_named() {
        let status = TrayStatus {
            last_backup: Some(at("2026-12-24T23:59:00")),
            next_backup: Some(at("2027-01-04T02:00:00")),
            ..up_to_date()
        };
        let view = status.view(&now());
        assert_eq!(view.last_backup, "Last backup: yesterday, 23:59");
        assert_eq!(view.next_backup, "Next backup: Mon 4 Jan, 02:00");

        let late = TrayStatus {
            next_backup: Some(at("2026-12-25T15:30:00")),
            ..up_to_date()
        };
        assert_eq!(late.view(&now()).next_backup, "Next backup: due now");
    }

    #[test]
    fn nothing_can_be_backed_up_without_a_schedule() {
        let status = TrayStatus {
            health: BackupHealth::NothingScheduled,
            last_backup: None,
            next_backup: None,
            ..up_to_date()
        };
        let view = status.view(&now());

        assert_eq!(view.last_backup, "Last backup: none yet");
        assert_eq!(view.next_backup, "Next backup: none scheduled");
        assert!(!view.can_back_up);
    }

    #[test]
    fn a_running_backup_cannot_be_started_again() {
        let status = TrayStatus {
            running: true,
            ..up_to_date()
        };
        let view = status.view(&now());

        assert_eq!(view.back_up_now, "Backing up...");
        assert!(!view.can_back_up);
    }

    #[test]
    fn a_pause_is_shown_and_can_be_ended() {
        let paused = TrayStatus {
            health: BackupHealth::NeedsAttention {
                failed: 0,
                overdue: 1,
            },
            paused_until: Some(at("2026-12-25T19:30:00")),
            ..up_to_date()
        };
        let view = paused.view(&now());

        assert_eq!(
            view.tooltip,
            "Assimilate: backups paused until today, 19:30"
        );
        assert_eq!(view.next_backup, "Next backup: paused until today, 19:30");
        assert!(!view.attention, "late because of the pause");
        assert!(view.can_back_up, "a pause holds only scheduled backups");
        assert!(view.can_resume);
    }

    #[test]
    fn a_pause_does_not_hide_a_failure() {
        let paused = TrayStatus {
            health: BackupHealth::NeedsAttention {
                failed: 2,
                overdue: 1,
            },
            paused_until: Some(at("2026-12-26T08:00:00")),
            ..up_to_date()
        };
        let view = paused.view(&now());

        assert_eq!(
            view.tooltip,
            "Assimilate: 2 backups failed, paused until tomorrow, 08:00"
        );
        assert!(view.attention);
    }

    #[test]
    fn until_the_server_answers_nothing_can_be_done() {
        let view = TrayView::starting();
        assert_eq!(view.last_backup, "Last backup: not known yet");
        assert!(!view.can_back_up && !view.can_resume && !view.attention);
    }
}
