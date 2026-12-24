// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use croner::{Cron, CronDateTime};
use jiff::{
    SignedDuration,
    civil::DateTime,
    tz::{AmbiguousOffset, TimeZone},
};

use crate::{time::Timestamp, types::CronStatus};

/// Upper bound on how far a local time is rolled forward out of a DST gap.
/// Regular DST gaps are one hour; the largest real-world gap (Samoa skipping
/// 2011-12-30 entirely) is a full day.
const MAX_GAP_MINUTES: i64 = 25 * 60;

/// Calculate the next run time for a cron expression, evaluating in the given
/// timezone. The cron expression is interpreted in the target timezone (e.g.,
/// "0 2 * * *" means 02:00 in `tz`), and the result is returned as UTC. It is
/// always strictly after `from`.
///
/// Daylight-saving transitions are resolved so no occurrence is skipped:
/// * A local time that falls into a spring-forward gap (e.g. 02:30 in
///   `Europe/Berlin` on the last Sunday of March) is rolled forward to the
///   first valid local time after the gap (03:00).
/// * A local time that occurs twice during a fall-back transition resolves to
///   its earliest instant, so the job runs once, before the clocks go back.
/// * An expression that fires in every hour of the day also runs in the
///   repeated hour, so an hourly schedule keeps its one-hour spacing.
///
/// # Errors
///
/// Returns an error if `cron_expression` fails to parse, if no next occurrence
/// exists, or if the computed local time cannot be mapped to an instant in
/// `tz`.
pub fn calculate_next_run(
    cron_expression: &str,
    from: Timestamp,
    tz: &TimeZone,
) -> Result<Timestamp, String> {
    calculate_next_run_within(cron_expression, from, tz, MAX_GAP_MINUTES)
}

/// [`calculate_next_run`] with the longest DST gap it will roll forward out of.
fn calculate_next_run_within(
    cron_expression: &str,
    from: Timestamp,
    tz: &TimeZone,
    max_gap_minutes: i64,
) -> Result<Timestamp, String> {
    let cron = cron_expression
        .parse::<Cron>()
        .map_err(|e| format!("invalid cron expression '{cron_expression}': {e}"))?;

    let zoned_from = from.to_zoned(tz.clone());
    let first_pass = next_first_pass_run(&cron, zoned_from.datetime(), from, tz, max_gap_minutes)?;
    if !fires_every_hour(&cron) {
        return Ok(first_pass);
    }
    // Searching along real instants also finds the runs in the second pass
    // through a repeated hour.
    let on_timeline = next_occurrence(&cron, &zoned_from)?.timestamp().into();
    Ok(first_pass.min(on_timeline))
}

/// The first run after `from` when a repeated local time only counts the first
/// time round.
///
/// The cron expression is evaluated against plain civil times, starting at
/// `local`, the wall-clock reading of `from`. That search never sees a DST
/// transition; those are resolved afterwards. While `from` lies in the second
/// pass through a repeated hour, the local times still ahead in that hour
/// resolve to instants before `from` and are passed over: they already had
/// their run.
fn next_first_pass_run(
    cron: &Cron,
    mut local: DateTime,
    from: Timestamp,
    tz: &TimeZone,
    max_gap_minutes: i64,
) -> Result<Timestamp, String> {
    loop {
        local = next_occurrence(cron, &local)?;
        let run = resolve_local_time(local, tz, max_gap_minutes).ok_or_else(|| {
            format!(
                "local time {local} for '{}' does not exist in timezone {}",
                cron.as_str(),
                tz.iana_name().unwrap_or("unknown")
            )
        })?;
        if run > from {
            return Ok(run);
        }
    }
}

fn next_occurrence<T: CronDateTime>(cron: &Cron, after: &T) -> Result<T, String> {
    cron.find_next_occurrence(after, false)
        .map_err(|e| format!("no next occurrence for '{}': {e}", cron.as_str()))
}

/// Whether the hour field covers the whole day (`*`, `*/1`, `0-23`), rather
/// than naming the local hours to run in.
fn fires_every_hour(cron: &Cron) -> bool {
    (0..24).all(|hour| cron.pattern.hour_match(hour).unwrap_or(false))
}

/// Map a local wall-clock time to UTC, rolling forward to the first valid
/// minute when `local` lies in a DST gap.
fn resolve_local_time(local: DateTime, tz: &TimeZone, max_gap_minutes: i64) -> Option<Timestamp> {
    (0..=max_gap_minutes).find_map(|minutes| {
        local
            .checked_add(SignedDuration::from_mins(minutes))
            .ok()
            .and_then(|candidate| {
                // A gap has no instant at all, which is what rolls the search forward;
                // a fold has two, of which the earlier one is the `before` offset.
                let offset = match tz.to_ambiguous_timestamp(candidate).offset() {
                    AmbiguousOffset::Unambiguous { offset }
                    | AmbiguousOffset::Fold { before: offset, .. } => offset,
                    AmbiguousOffset::Gap { .. } => return None,
                };
                offset.to_timestamp(candidate).ok()
            })
            .map(Timestamp::from)
    })
}

/// # Errors
///
/// Returns an error if `expression` is not a valid cron expression.
pub fn validate_cron(expression: &str) -> Result<(), String> {
    expression
        .parse::<Cron>()
        .map_err(|e| format!("invalid cron expression: {e}"))?;
    Ok(())
}

/// Whether `expression` still parses as a cron expression, and why not when
/// it does not.
#[must_use]
pub fn cron_status(expression: &str) -> CronStatus {
    validate_cron(expression).map_or_else(
        |reason| CronStatus::Invalid { reason },
        |()| CronStatus::Valid,
    )
}

/// Parse a timezone string (IANA format like "Europe/Berlin") into a [`TimeZone`].
/// When the string is empty, detects the system's local timezone.
/// Returns UTC only if the system timezone cannot be determined.
///
/// # Errors
///
/// Returns an error if `tz_str` is not empty, not `"utc"`, and not a valid IANA
/// timezone name.
pub fn parse_timezone(tz_str: &str) -> Result<TimeZone, String> {
    if tz_str.eq_ignore_ascii_case("utc") {
        return Ok(TimeZone::UTC);
    }
    if tz_str.is_empty() {
        return Ok(detect_system_timezone());
    }
    TimeZone::get(tz_str).map_err(|e| format!("invalid timezone '{tz_str}': {e}"))
}

fn detect_system_timezone() -> TimeZone {
    iana_time_zone::get_timezone()
        .ok()
        .and_then(|name| TimeZone::get(&name).ok())
        .unwrap_or(TimeZone::UTC)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(y: i16, mo: i8, d: i8, h: i8, m: i8) -> Timestamp {
        jiff::civil::datetime(y, mo, d, h, m, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .unwrap()
            .timestamp()
            .into()
    }

    fn tz(name: &str) -> TimeZone {
        TimeZone::get(name).unwrap()
    }

    #[test]
    fn hourly_cron() {
        let from = utc(2026, 1, 1, 10, 0);
        let next = calculate_next_run("0 */6 * * *", from, &TimeZone::UTC).unwrap();
        assert_eq!(next, utc(2026, 1, 1, 12, 0));
    }

    #[test]
    fn daily_cron_in_timezone_summer() {
        let from = utc(2026, 6, 30, 23, 0);
        let tz = tz("Europe/Berlin");
        let next = calculate_next_run("0 2 * * *", from, &tz).unwrap();
        assert_eq!(next, utc(2026, 7, 1, 0, 0));
    }

    #[test]
    fn daily_cron_in_timezone() {
        let from = utc(2026, 1, 1, 0, 0);
        let tz = tz("Europe/Berlin");
        let next = calculate_next_run("0 2 * * *", from, &tz).unwrap();
        assert_eq!(next, utc(2026, 1, 1, 1, 0));
    }

    #[test]
    fn weekly_cron() {
        let from = utc(2026, 1, 5, 8, 0);
        let next = calculate_next_run("0 10 * * 3", from, &TimeZone::UTC).unwrap();
        assert_eq!(next, utc(2026, 1, 7, 10, 0));
    }

    #[test]
    fn spring_forward_gap_rolls_forward_to_end_of_gap() {
        // 2026-03-29: Europe/Berlin jumps 02:00 CET -> 03:00 CEST, so 02:30 does
        // not exist. The job must run at 03:00 CEST (01:00 UTC), not be skipped.
        let tz = tz("Europe/Berlin");
        let from = utc(2026, 3, 28, 23, 0);
        let next = calculate_next_run("30 2 * * *", from, &tz).unwrap();
        assert_eq!(next, utc(2026, 3, 29, 1, 0));
    }

    #[test]
    fn spring_forward_gap_does_not_affect_following_day() {
        let tz = tz("Europe/Berlin");
        let from = utc(2026, 3, 29, 1, 0);
        let next = calculate_next_run("30 2 * * *", from, &tz).unwrap();
        assert_eq!(next, utc(2026, 3, 30, 0, 30));
    }

    #[test]
    fn spring_forward_gap_in_new_york() {
        // 2026-03-08: America/New_York jumps 02:00 EST -> 03:00 EDT.
        let tz = tz("America/New_York");
        let from = utc(2026, 3, 8, 5, 0);
        let next = calculate_next_run("15 2 * * *", from, &tz).unwrap();
        assert_eq!(next, utc(2026, 3, 8, 7, 0));
    }

    #[test]
    fn fall_back_ambiguous_time_uses_earliest_instant() {
        // 2026-10-25: Europe/Berlin falls back 03:00 CEST -> 02:00 CET, so 02:30
        // occurs twice. The first occurrence (CEST, 00:30 UTC) is chosen.
        let tz = tz("Europe/Berlin");
        let from = utc(2026, 10, 24, 23, 0);
        let next = calculate_next_run("30 2 * * *", from, &tz).unwrap();
        assert_eq!(next, utc(2026, 10, 25, 0, 30));
    }

    #[test]
    fn fall_back_runs_once_per_day() {
        // After the first 02:30 (CEST) the next run is the following day,
        // not the repeated 02:30 CET an hour later.
        let tz = tz("Europe/Berlin");
        let from = utc(2026, 10, 25, 0, 30);
        let next = calculate_next_run("30 2 * * *", from, &tz).unwrap();
        assert_eq!(next, utc(2026, 10, 26, 1, 30));
    }

    /// The first `count` runs after `from`, each computed from the one before.
    fn runs(cron: &str, from: Timestamp, tz: &TimeZone, count: usize) -> Vec<Timestamp> {
        std::iter::successors(Some(from), |prev| {
            Some(calculate_next_run(cron, *prev, tz).unwrap())
        })
        .skip(1)
        .take(count)
        .collect()
    }

    #[test]
    fn a_frequent_schedule_in_the_repeated_hour_runs_after_from() {
        // 01:10 UTC is 02:10 CET, the second pass through 02:00 to 03:00. The
        // next 02:15 is the CET one, not the CEST one 55 minutes earlier.
        let next = calculate_next_run(
            "*/15 * * * *",
            utc(2026, 10, 25, 1, 10),
            &tz("Europe/Berlin"),
        )
        .unwrap();
        assert_eq!(next, utc(2026, 10, 25, 1, 15));
    }

    #[test]
    fn a_fixed_time_does_not_run_again_from_inside_the_repeated_hour() {
        // At 02:10 CET the day's 02:30 has already been, at 02:30 CEST.
        let berlin = tz("Europe/Berlin");
        let from = utc(2026, 10, 25, 1, 10);
        for (cron, expected) in [
            ("30 2 * * *", utc(2026, 10, 26, 1, 30)),
            ("*/15 2 * * *", utc(2026, 10, 26, 1, 0)),
            ("30 2,14 * * *", utc(2026, 10, 25, 13, 30)),
        ] {
            let next = calculate_next_run(cron, from, &berlin).unwrap();
            assert_eq!(next, expected, "{cron}");
        }
    }

    #[test]
    fn an_hourly_schedule_keeps_its_spacing_through_the_repeated_hour() {
        let berlin = tz("Europe/Berlin");
        let expected: Vec<_> = (0..4).map(|hour| utc(2026, 10, 25, hour, 0)).collect();
        for cron in ["0 * * * *", "0 */1 * * *", "0 0-23 * * *"] {
            let runs = runs(cron, utc(2026, 10, 24, 23, 0), &berlin, 4);
            assert_eq!(runs, expected, "{cron}");
        }
    }

    #[test]
    fn a_schedule_that_names_its_hours_runs_each_local_time_once() {
        // 00:00 and 02:00 CEST, then 04:00 CET: 02:00 CET is not a run.
        let runs = runs(
            "0 */2 * * *",
            utc(2026, 10, 24, 21, 0),
            &tz("Europe/Berlin"),
            3,
        );
        assert_eq!(
            runs,
            [
                utc(2026, 10, 24, 22, 0),
                utc(2026, 10, 25, 0, 0),
                utc(2026, 10, 25, 3, 0),
            ]
        );
    }

    #[test]
    fn a_frequent_schedule_goes_straight_on_after_a_spring_forward_gap() {
        // 01:45 CET is followed by 03:00 CEST, one quarter of an hour later.
        let runs = runs(
            "*/15 * * * *",
            utc(2026, 3, 29, 0, 30),
            &tz("Europe/Berlin"),
            3,
        );
        assert_eq!(
            runs,
            [
                utc(2026, 3, 29, 0, 45),
                utc(2026, 3, 29, 1, 0),
                utc(2026, 3, 29, 1, 15),
            ]
        );
    }

    #[test]
    fn the_next_run_is_after_from_all_through_both_clock_changes() {
        // Lord Howe Island moves its clocks by half an hour; Havana falls back
        // from 01:00 to midnight.
        let zones = [
            "Europe/Berlin",
            "America/New_York",
            "Australia/Lord_Howe",
            "America/Havana",
        ]
        .map(tz);
        let crons = [
            "* * * * *",
            "*/15 * * * *",
            "30 * * * *",
            "0 */2 * * *",
            "0 0 * * *",
            "*/20 1-2 * * *",
            "30 2 * * *",
        ];
        for zone in &zones {
            let changes = [utc(2026, 1, 1, 0, 0), utc(2026, 7, 1, 0, 0)]
                .map(|start| zone.following(start.into()).next().unwrap().timestamp());
            for (change, minute) in changes
                .into_iter()
                .flat_map(|change| (-180..=180).map(move |minute| (change, minute)))
            {
                // Half a second off, so that `from` is never a whole second.
                let offset = SignedDuration::from_millis(minute * 60_000 + 500);
                let from = Timestamp::from(change + offset);
                for cron in crons {
                    let next = calculate_next_run(cron, from, zone).unwrap();
                    assert!(next > from, "{cron} from {from:?}: {next:?}");
                }
            }
        }
    }

    #[test]
    fn invalid_cron() {
        let result = calculate_next_run("invalid", utc(2026, 1, 1, 0, 0), &TimeZone::UTC);
        assert!(result.is_err());
    }

    #[test]
    fn a_local_time_in_a_gap_longer_than_the_limit_is_an_error() {
        // 02:30 on 2026-03-29 does not exist in Berlin; with no room to roll forward
        // out of the gap there is no instant to run at.
        let from = utc(2026, 3, 28, 23, 0);
        let err =
            calculate_next_run_within("30 2 * * *", from, &tz("Europe/Berlin"), 0).unwrap_err();
        assert!(
            err.contains("does not exist in timezone Europe/Berlin"),
            "{err}"
        );
    }

    #[test]
    fn a_cron_that_never_comes_due_has_no_next_run() {
        // February 31st does not exist, so the expression never matches.
        let result = calculate_next_run("0 0 31 2 *", utc(2026, 1, 1, 0, 0), &TimeZone::UTC);
        assert!(result.is_err());
    }

    #[test]
    fn validate_valid() {
        assert!(validate_cron("0 */6 * * *").is_ok());
        assert!(validate_cron("30 2 * * 1").is_ok());
    }

    #[test]
    fn validate_invalid() {
        assert!(validate_cron("not a cron").is_err());
    }

    #[test]
    fn names_are_only_accepted_in_their_own_field() {
        assert!(validate_cron("0 2 * * MON-FRI").is_ok());
        assert!(validate_cron("0 2 1 JAN *").is_ok());
        // A month name in day-of-week once ran on Mondays (`jan` = 1).
        assert!(validate_cron("0 0 * * jan").is_err());
        assert!(validate_cron("0 0 * mon *").is_err());
    }

    #[test]
    fn a_bare_l_in_day_of_week_is_rejected() {
        assert!(validate_cron("0 0 * * 5L").is_ok());
        assert!(validate_cron("0 0 L * *").is_ok());
        assert!(validate_cron("0 0 * * L").is_err());
        assert!(validate_cron("0 0 * * 1,L").is_err());
    }

    #[test]
    fn cron_status_reports_an_expression_the_parser_now_refuses() {
        assert_eq!(cron_status("0 2 * * MON-FRI"), CronStatus::Valid);
        assert_eq!(
            cron_status("0 0 * * jan"),
            CronStatus::Invalid {
                reason: validate_cron("0 0 * * jan").unwrap_err(),
            },
            "a month name in day-of-week must be reported as invalid"
        );
        assert!(matches!(
            cron_status("0 0 * * L"),
            CronStatus::Invalid { .. }
        ));
    }

    #[test]
    fn parse_timezone_valid() {
        assert_eq!(
            parse_timezone("Europe/Berlin").unwrap(),
            tz("Europe/Berlin")
        );
        assert_eq!(parse_timezone("UTC").unwrap(), TimeZone::UTC);
        assert_eq!(
            parse_timezone("America/New_York").unwrap(),
            tz("America/New_York")
        );
    }

    #[test]
    fn parse_timezone_empty_detects_system() {
        let tz = parse_timezone("").unwrap();
        assert!(tz.iana_name().is_some_and(|name| !name.is_empty()));
    }

    #[test]
    fn parse_timezone_invalid() {
        assert!(parse_timezone("Not/A/Zone").is_err());
    }
}
