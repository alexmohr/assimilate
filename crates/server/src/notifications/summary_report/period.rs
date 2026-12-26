// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! When a report is due and which time it is about, on the server's clock and
//! by the calculation every other schedule uses, so that daylight saving
//! neither skips nor doubles one.

use jiff::{ToSpan as _, tz::TimeZone};
use shared::{
    schedule::calculate_next_run,
    summary_report::{ReportFrequency, SummaryReportSettings},
    time::Timestamp,
};

/// The time a report is about: after `from`, up to and including `to`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Period {
    pub(super) from: Timestamp,
    pub(super) to: Timestamp,
}

impl Period {
    /// The day or week that ends at `to`. A calendar day rather than 24
    /// hours: on the day the clocks change it is an hour shorter or longer.
    pub(super) fn ending(to: Timestamp, frequency: ReportFrequency, timezone: &TimeZone) -> Self {
        let span = match frequency {
            ReportFrequency::Off | ReportFrequency::Daily => 1.day(),
            ReportFrequency::Weekly => 7.days(),
        };
        let from = to
            .to_zoned(timezone.clone())
            .checked_sub(span)
            .map_or(Timestamp::MIN, |zoned| zoned.timestamp().into());
        Self { from, to }
    }

    /// The same period, begun at `earlier` if that is before its start.
    pub(super) fn reaching_back_to(self, earlier: Timestamp) -> Self {
        Self {
            from: self.from.min(earlier),
            ..self
        }
    }
}

/// The latest scheduled time after `covered_until` that has come by `now`, or
/// `None` when no report is due. Times that passed while the server was down
/// are made up for by one report, not by one each.
///
/// # Errors
///
/// Returns an error if the next scheduled time cannot be worked out.
pub(super) fn due(
    settings: SummaryReportSettings,
    covered_until: Timestamp,
    now: Timestamp,
    timezone: &TimeZone,
) -> Result<Option<Timestamp>, String> {
    let Some(cron) = settings.cron_expression() else {
        return Ok(None);
    };
    let mut latest = None;
    loop {
        let next = calculate_next_run(&cron, latest.unwrap_or(covered_until), timezone)?;
        if next > now {
            return Ok(latest);
        }
        latest = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use shared::summary_report::ReportWeekday;

    use super::*;

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").unwrap()
    }

    fn at(text: &str) -> Timestamp {
        Timestamp::parse_assuming_utc(text).unwrap()
    }

    fn settings(frequency: ReportFrequency, time: &str) -> SummaryReportSettings {
        SummaryReportSettings {
            frequency,
            weekday: ReportWeekday::Friday,
            time: time.parse().unwrap(),
        }
    }

    #[test]
    fn a_daily_report_is_due_at_its_local_time_once() {
        let daily = settings(ReportFrequency::Daily, "07:00");
        let due = |covered: &str, now: &str| due(daily, at(covered), at(now), &berlin()).unwrap();
        // 07:00 in Berlin is 06:00 UTC in winter.
        assert_eq!(due("2026-12-24T06:00:00Z", "2026-12-25T05:59:59Z"), None);
        let slot = at("2026-12-25T06:00:00Z");
        assert_eq!(
            due("2026-12-24T06:00:00Z", "2026-12-25T06:00:00Z"),
            Some(slot)
        );
        assert_eq!(due("2026-12-25T06:00:00Z", "2026-12-25T06:00:40Z"), None);
    }

    #[test]
    fn reports_missed_while_the_server_was_down_come_as_one() {
        let daily = settings(ReportFrequency::Daily, "07:00");
        assert_eq!(
            due(
                daily,
                at("2026-12-20T06:00:00Z"),
                at("2026-12-25T12:00:00Z"),
                &berlin()
            ),
            Ok(Some(at("2026-12-25T06:00:00Z")))
        );
    }

    #[test]
    fn a_weekly_report_waits_for_its_day_and_an_off_one_for_ever() {
        let covered = at("2026-12-18T06:00:00Z");
        let now = at("2026-12-25T06:00:00Z");
        let due = |frequency| due(settings(frequency, "07:00"), covered, now, &berlin());
        assert_eq!(due(ReportFrequency::Weekly), Ok(Some(now)));
        assert_eq!(due(ReportFrequency::Off), Ok(None));
    }

    /// 02:30 does not exist on 29 March 2026 in Berlin and exists twice on 25
    /// October 2026; both days get one report.
    #[test]
    fn a_change_of_the_clocks_neither_skips_nor_doubles_a_report() {
        let daily = settings(ReportFrequency::Daily, "02:30");
        let sent = |covered: &str, now: &str| {
            let mut covered = at(covered);
            let now = at(now);
            let mut slots = Vec::new();
            let mut clock = covered;
            while clock <= now {
                if let Some(slot) = due(daily, covered, clock, &berlin()).unwrap() {
                    slots.push(slot.to_string());
                    covered = slot;
                }
                clock = clock.saturating_add(shared::time::minutes(1));
            }
            slots
        };
        assert_eq!(
            sent("2026-03-28T01:30:00Z", "2026-03-30T12:00:00Z"),
            ["2026-03-29T01:00:00Z", "2026-03-30T00:30:00Z"]
        );
        assert_eq!(
            sent("2026-10-24T00:30:00Z", "2026-10-26T12:00:00Z"),
            ["2026-10-25T00:30:00Z", "2026-10-26T01:30:00Z"]
        );
    }

    #[test]
    fn a_time_that_never_comes_is_an_error() {
        let daily = settings(ReportFrequency::Daily, "07:00");
        assert!(due(daily, Timestamp::MAX, Timestamp::MAX, &TimeZone::UTC).is_err());
    }

    #[test]
    fn a_period_is_a_calendar_day_or_week() {
        // The clocks went forward on 29 March 2026.
        let to = at("2026-03-29T05:00:00Z");
        let from = |frequency| Period::ending(to, frequency, &berlin()).from;
        assert_eq!(from(ReportFrequency::Daily), at("2026-03-28T06:00:00Z"));
        assert_eq!(from(ReportFrequency::Weekly), at("2026-03-22T06:00:00Z"));
        assert_eq!(
            Period::ending(Timestamp::MIN, ReportFrequency::Daily, &TimeZone::UTC).from,
            Timestamp::MIN
        );
    }

    #[test]
    fn a_period_reaches_back_to_the_last_report_but_is_never_shorter() {
        let to = at("2026-12-25T06:00:00Z");
        let period = Period::ending(to, ReportFrequency::Daily, &berlin());
        let earlier = at("2026-12-20T06:00:00Z");
        assert_eq!(period.reaching_back_to(earlier).from, earlier);
        assert_eq!(period.reaching_back_to(to), period);
    }
}
