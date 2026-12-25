// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A notification channel's summary report: when it is sent, and what the
//! preview of one looks like.

use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::notifications::ChannelType;

impl ChannelType {
    /// Whether a summary report fits in one of this transport's messages. A
    /// push notification shows a line or two, and Pushover cuts a message at
    /// 1024 characters.
    #[must_use]
    pub const fn carries_reports(self) -> bool {
        match self {
            Self::Email
            | Self::Webhook
            | Self::Ntfy
            | Self::Gotify
            | Self::Telegram
            | Self::Slack
            | Self::Discord => true,
            Self::WebPush | Self::Pushover => false,
        }
    }
}

/// How often a channel sends its summary report.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ReportFrequency {
    /// Not at all.
    #[default]
    Off,
    /// Every day, about the day before.
    Daily,
    /// Once a week, about the week before.
    Weekly,
}

/// The day a weekly report is sent on.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum ReportWeekday {
    /// Monday.
    #[default]
    Monday,
    /// Tuesday.
    Tuesday,
    /// Wednesday.
    Wednesday,
    /// Thursday.
    Thursday,
    /// Friday.
    Friday,
    /// Saturday.
    Saturday,
    /// Sunday.
    Sunday,
}

impl ReportWeekday {
    /// The day as cron counts it, from Sunday as 0.
    const fn cron_day(self) -> u8 {
        match self {
            Self::Sunday => 0,
            Self::Monday => 1,
            Self::Tuesday => 2,
            Self::Wednesday => 3,
            Self::Thursday => 4,
            Self::Friday => 5,
            Self::Saturday => 6,
        }
    }
}

/// A time of day to the minute, written `HH:MM` on a 24-hour clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, type = "string")]
#[serde(try_from = "String", into = "String")]
pub struct TimeOfDay {
    hour: u8,
    minute: u8,
}

impl Default for TimeOfDay {
    /// 07:00: after the night's backups, before the working day.
    fn default() -> Self {
        Self { hour: 7, minute: 0 }
    }
}

impl fmt::Display for TimeOfDay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

/// A text that is not a time of day.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a time of day between 00:00 and 23:59")]
pub struct InvalidTimeOfDay(String);

impl FromStr for TimeOfDay {
    type Err = InvalidTimeOfDay;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let two_digits = |part: &str, limit: u8| {
            (part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit()))
                .then(|| part.parse::<u8>().ok())
                .flatten()
                .filter(|value| *value < limit)
        };
        text.split_once(':')
            .and_then(|(hour, minute)| {
                Some(Self {
                    hour: two_digits(hour, 24)?,
                    minute: two_digits(minute, 60)?,
                })
            })
            .ok_or_else(|| InvalidTimeOfDay(text.to_owned()))
    }
}

impl TryFrom<String> for TimeOfDay {
    type Error = InvalidTimeOfDay;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<TimeOfDay> for String {
    fn from(time: TimeOfDay) -> Self {
        time.to_string()
    }
}

/// When a channel sends its summary report, in the server's timezone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct SummaryReportSettings {
    /// How often.
    pub frequency: ReportFrequency,
    /// The day of a weekly report. Kept, but not used, for the others.
    #[serde(default)]
    pub weekday: ReportWeekday,
    /// The time of day.
    #[serde(default)]
    #[schema(value_type = String, example = "07:00")]
    pub time: TimeOfDay,
}

impl SummaryReportSettings {
    /// The schedule as a cron expression; `None` while the report is off.
    #[must_use]
    pub fn cron_expression(self) -> Option<String> {
        let TimeOfDay { hour, minute } = self.time;
        match self.frequency {
            ReportFrequency::Off => None,
            ReportFrequency::Daily => Some(format!("{minute} {hour} * * *")),
            ReportFrequency::Weekly => {
                Some(format!("{minute} {hour} * * {}", self.weekday.cron_day()))
            }
        }
    }
}

/// A channel's summary report as it would be sent now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct SummaryReportPreview {
    /// The subject line of the email, or the title of a message.
    pub subject: String,
    /// An email's HTML; `None` for a channel that sends plain text.
    pub html: Option<String>,
    /// The plain text: an email's alternative to its HTML, or the message.
    pub text: String,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_time_of_day_is_two_digits_each_within_a_day() {
        assert_eq!("07:05".parse(), Ok(TimeOfDay { hour: 7, minute: 5 }));
        assert_eq!("23:59".parse::<TimeOfDay>().unwrap().to_string(), "23:59");
        for text in [
            "", "7:00", "24:00", "12:60", "12", "+1:00", "12:00:00", "ab:cd",
        ] {
            let error = text.parse::<TimeOfDay>().unwrap_err();
            assert!(error.to_string().contains("is not a time of day"), "{text}");
        }
    }

    #[test]
    fn settings_travel_as_plain_words_and_default_to_off() {
        let settings: SummaryReportSettings =
            serde_json::from_value(json!({ "frequency": "weekly" })).unwrap();
        assert_eq!(
            serde_json::to_value(settings).unwrap(),
            json!({ "frequency": "weekly", "weekday": "monday", "time": "07:00" })
        );
        assert_eq!(
            SummaryReportSettings::default().frequency,
            ReportFrequency::Off
        );
        assert!(
            serde_json::from_value::<SummaryReportSettings>(
                json!({ "frequency": "daily", "time": "25:00" })
            )
            .is_err()
        );
    }

    #[test]
    fn a_report_is_scheduled_like_a_cron_job() {
        let at = |frequency, weekday| SummaryReportSettings {
            frequency,
            weekday,
            time: "06:30".parse().unwrap(),
        };
        let cron = |frequency, weekday| at(frequency, weekday).cron_expression();
        assert_eq!(cron(ReportFrequency::Off, ReportWeekday::Monday), None);
        assert_eq!(
            cron(ReportFrequency::Daily, ReportWeekday::Friday).as_deref(),
            Some("30 6 * * *")
        );
        let days = [
            ReportWeekday::Sunday,
            ReportWeekday::Monday,
            ReportWeekday::Tuesday,
            ReportWeekday::Wednesday,
            ReportWeekday::Thursday,
            ReportWeekday::Friday,
            ReportWeekday::Saturday,
        ];
        for (number, day) in days.into_iter().enumerate() {
            let cron = cron(ReportFrequency::Weekly, day).unwrap();
            assert_eq!(cron, format!("30 6 * * {number}"));
            assert_eq!(crate::schedule::validate_cron(&cron), Ok(()));
        }
    }

    #[test]
    fn a_push_notification_is_too_short_for_a_report() {
        use strum::IntoEnumIterator as _;

        let without: Vec<_> = ChannelType::iter()
            .filter(|channel_type| !channel_type.carries_reports())
            .collect();
        assert_eq!(without, [ChannelType::WebPush, ChannelType::Pushover]);
    }
}
