// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Typed accessors for runtime-tunable `system_settings` values.
//!
//! Each value is read from the database on every use, so a change saved on the
//! System page takes effect on the next operation without a server restart.

use std::time::Duration;

use sqlx::PgPool;

use crate::{db, error::ApiError};

/// What one whole-number setting with a range accepts.
pub trait Bounded {
    /// The `system_settings` key holding it.
    const KEY: &'static str;
    /// The smallest value the API accepts.
    const MIN: u64;
    /// The largest value the API accepts.
    const MAX: u64;
    /// Applied when the setting is unset or holds an unusable value.
    const DEFAULT: u64;
    /// What the number counts, for error messages.
    const UNIT: &'static str;
    /// Whether a stored zero means "unset" (and so the default) rather than
    /// a value to hold to [`Self::MIN`].
    const STORED_ZERO_IS_UNSET: bool = false;
    /// Why a value is refused.
    type Error;
    /// The error for `value`, which lies outside [`Self::MIN`]..=[`Self::MAX`].
    fn refused(value: u64) -> Self::Error;
}

/// A whole-number setting held to the range its [`Bounded`] spec gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoundedSetting<B> {
    value: u64,
    spec: std::marker::PhantomData<B>,
}

/// A requested value outside its setting's range.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{key} must be between {min} and {max} {unit}")]
pub struct OutOfRange {
    key: &'static str,
    min: u64,
    max: u64,
    unit: &'static str,
}

impl OutOfRange {
    /// The error for any value outside `B`'s range.
    const fn of<B: Bounded>() -> Self {
        Self {
            key: B::KEY,
            min: B::MIN,
            max: B::MAX,
            unit: B::UNIT,
        }
    }
}

impl From<OutOfRange> for ApiError {
    fn from(e: OutOfRange) -> Self {
        Self::BadRequest(e.to_string())
    }
}

impl<B: Bounded> TryFrom<u64> for BoundedSetting<B> {
    type Error = B::Error;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if (B::MIN..=B::MAX).contains(&value) {
            Ok(Self::new(value))
        } else {
            Err(B::refused(value))
        }
    }
}

impl<B: Bounded> Default for BoundedSetting<B> {
    fn default() -> Self {
        Self::new(B::DEFAULT)
    }
}

impl<B: Bounded> BoundedSetting<B> {
    const fn new(value: u64) -> Self {
        Self {
            value,
            spec: std::marker::PhantomData,
        }
    }

    /// The value, in the spec's unit.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.value
    }

    /// Interprets a stored value: unset (or zero, where
    /// [`Bounded::STORED_ZERO_IS_UNSET`]) falls back to the default, and a
    /// value out of range (which the API never writes, but an older release
    /// could have) is held to it, so a large one keeps meaning "a long time".
    fn from_stored(value: Option<u64>) -> Self {
        let value = value.filter(|&v| v != 0 || !B::STORED_ZERO_IS_UNSET);
        Self::new(value.map_or(B::DEFAULT, |v| v.clamp(B::MIN, B::MAX)))
    }

    /// Reads the configured value.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Database`] if the database query fails.
    pub async fn load(pool: &PgPool) -> Result<Self, ApiError> {
        Ok(Self::from_stored(
            db::get_parsed_setting::<u64>(pool, B::KEY).await?,
        ))
    }

    /// Persists this value.
    ///
    /// # Errors
    ///
    /// Returns [`ApiError::Database`] if the database query fails.
    pub async fn store(self, pool: &PgPool) -> Result<(), ApiError> {
        db::set_setting(pool, B::KEY, &self.value.to_string()).await
    }
}

/// How long an agent's `borg create` may go without progress before the
/// agent stops it. Sent to agents with each repository's configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupStallTimeoutSpec {}

impl Bounded for BackupStallTimeoutSpec {
    const KEY: &'static str = "backup_stall_timeout_secs";
    const MIN: u64 = shared::borg::MIN_STALL_TIMEOUT_SECS;
    const MAX: u64 = shared::borg::MAX_STALL_TIMEOUT_SECS;
    const DEFAULT: u64 = shared::borg::DEFAULT_STALL_TIMEOUT_SECS;
    const UNIT: &'static str = "seconds";
    type Error = OutOfRange;

    fn refused(_: u64) -> OutOfRange {
        OutOfRange::of::<Self>()
    }
}

/// See [`BackupStallTimeoutSpec`].
pub type BackupStallTimeout = BoundedSetting<BackupStallTimeoutSpec>;

/// How long a database dump may go without sending data before the agent
/// stops the backup. Sent to agents next to their configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DumpStallTimeoutSpec {}

impl Bounded for DumpStallTimeoutSpec {
    const KEY: &'static str = "dump_stall_timeout_secs";
    const MIN: u64 = shared::borg::MIN_STALL_TIMEOUT_SECS;
    const MAX: u64 = shared::borg::MAX_STALL_TIMEOUT_SECS;
    const DEFAULT: u64 = shared::borg::DEFAULT_DUMP_STALL_TIMEOUT_SECS;
    const UNIT: &'static str = "seconds";
    type Error = OutOfRange;

    fn refused(_: u64) -> OutOfRange {
        OutOfRange::of::<Self>()
    }
}

/// See [`DumpStallTimeoutSpec`].
pub type DumpStallTimeout = BoundedSetting<DumpStallTimeoutSpec>;

/// How long a backup run may stay `started` before the server stops it and
/// marks it failed: the backstop for a run its agent no longer reports on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartedRunLimitSpec {}

impl Bounded for StartedRunLimitSpec {
    const KEY: &'static str = "started_run_limit_hours";
    const MIN: u64 = 1;
    /// Thirty days.
    const MAX: u64 = 30 * 24;
    /// Two days: past what a first backup of a large host over a slow link
    /// takes, well short of the three days a stuck run once held its
    /// repository.
    const DEFAULT: u64 = 48;
    const UNIT: &'static str = "hours";
    type Error = OutOfRange;

    fn refused(_: u64) -> OutOfRange {
        OutOfRange::of::<Self>()
    }
}

/// See [`StartedRunLimitSpec`].
pub type StartedRunLimit = BoundedSetting<StartedRunLimitSpec>;

/// How many jobs a limit can allow at most. Past any real installation, so a
/// larger number is a typing mistake.
const MAX_JOB_LIMIT: u64 = 1000;

/// Defines a limit on jobs that run at the same time; zero is no limit.
macro_rules! job_limit {
    ($(#[$doc:meta])* $spec:ident, $name:ident, $key:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $spec {}

        impl Bounded for $spec {
            const KEY: &'static str = $key;
            const MIN: u64 = 0;
            const MAX: u64 = MAX_JOB_LIMIT;
            const DEFAULT: u64 = 0;
            const UNIT: &'static str = "jobs";
            type Error = OutOfRange;

            fn refused(_: u64) -> OutOfRange {
                OutOfRange::of::<Self>()
            }
        }

        $(#[$doc])*
        pub type $name = BoundedSetting<$spec>;
    };
}

job_limit!(
    /// How many jobs run at the same time on the whole server.
    MaxJobsSpec,
    MaxJobs,
    "max_concurrent_jobs"
);
job_limit!(
    /// How many jobs run at the same time per host that holds repositories.
    MaxJobsPerRepoHostSpec,
    MaxJobsPerRepoHost,
    "max_concurrent_jobs_per_repo_host"
);
job_limit!(
    /// How many jobs run at the same time per agent.
    MaxJobsPerAgentSpec,
    MaxJobsPerAgent,
    "max_concurrent_jobs_per_agent"
);

/// Upper bound on a single `borg list`/`borg info` invocation.
///
/// The database is the only source: the `ASSIMILATE_BORG_QUERY_TIMEOUT_SECS`
/// environment variable that used to back it is no longer read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorgQueryTimeoutSpec {}

impl Bounded for BorgQueryTimeoutSpec {
    const KEY: &'static str = "borg_query_timeout_secs";
    const MIN: u64 = 1;
    /// A week: long enough for any listing over a slow link, short enough
    /// that a hung connection is still noticed.
    const MAX: u64 = 7 * 24 * 60 * 60;
    const DEFAULT: u64 = 300;
    const UNIT: &'static str = "seconds";
    /// Zero would kill every borg query at once, so one stored by an older
    /// release reads as unset.
    const STORED_ZERO_IS_UNSET: bool = true;
    type Error = InvalidBorgQueryTimeout;

    fn refused(value: u64) -> InvalidBorgQueryTimeout {
        if value == 0 {
            InvalidBorgQueryTimeout::Zero
        } else {
            InvalidBorgQueryTimeout::TooLong
        }
    }
}

/// See [`BorgQueryTimeoutSpec`].
pub type BorgQueryTimeout = BoundedSetting<BorgQueryTimeoutSpec>;

/// Why a requested borg query timeout was rejected.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidBorgQueryTimeout {
    /// Zero would kill every borg query immediately.
    #[error("{} must be greater than zero", BorgQueryTimeout::KEY)]
    Zero,
    /// Longer than [`BorgQueryTimeout::MAX_SECS`].
    #[error(
        "{} must be at most {} seconds",
        BorgQueryTimeout::KEY,
        BorgQueryTimeout::MAX_SECS
    )]
    TooLong,
}

impl From<InvalidBorgQueryTimeout> for ApiError {
    fn from(e: InvalidBorgQueryTimeout) -> Self {
        Self::BadRequest(e.to_string())
    }
}

impl BorgQueryTimeout {
    /// The `system_settings` key holding the timeout, in seconds.
    pub const KEY: &str = BorgQueryTimeoutSpec::KEY;
    /// Applied when the setting is unset or holds an unusable value.
    pub const DEFAULT: Self = Self::new(BorgQueryTimeoutSpec::DEFAULT);
    /// See [`BorgQueryTimeoutSpec::MAX`].
    pub const MAX_SECS: u64 = BorgQueryTimeoutSpec::MAX;

    /// The timeout in whole seconds.
    #[must_use]
    pub const fn as_secs(self) -> u64 {
        self.get()
    }

    /// The timeout as a [`Duration`].
    #[must_use]
    pub const fn duration(self) -> Duration {
        Duration::from_secs(self.get())
    }
}

/// A `*_retention_days` setting as the API accepts it: `0` keeps the records
/// forever, anything else is a whole number of days up to
/// [`RetentionDays::MAX_DAYS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionDays(i64);

/// Why a requested retention was rejected, naming the setting.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum InvalidRetentionDays {
    /// Below zero.
    #[error("{0} must be non-negative")]
    Negative(&'static str),
    /// Longer than [`RetentionDays::MAX_DAYS`].
    #[error("{0} must be at most {max} days", max = RetentionDays::MAX_DAYS)]
    TooLong(&'static str),
}

impl From<InvalidRetentionDays> for ApiError {
    fn from(e: InvalidRetentionDays) -> Self {
        Self::BadRequest(e.to_string())
    }
}

impl RetentionDays {
    /// A hundred years: longer than anyone keeps a backup report, and far
    /// enough below the representable range that the cutoff "now minus this
    /// many days" always exists.
    pub const MAX_DAYS: i64 = 36_500;

    /// Checks a requested retention for the setting `key`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidRetentionDays`] when `days` is negative or above
    /// [`Self::MAX_DAYS`].
    pub fn parse(key: &'static str, days: i64) -> Result<Self, InvalidRetentionDays> {
        match days {
            d if d < 0 => Err(InvalidRetentionDays::Negative(key)),
            d if d > Self::MAX_DAYS => Err(InvalidRetentionDays::TooLong(key)),
            d => Ok(Self(d)),
        }
    }
}

impl std::fmt::Display for RetentionDays {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_settings_accept_their_range_and_name_it_when_refusing() {
        assert_eq!(BackupStallTimeout::try_from(900).unwrap().get(), 900);
        assert_eq!(StartedRunLimit::try_from(720).unwrap().get(), 720);
        let message = ApiError::from(BackupStallTimeout::try_from(899).unwrap_err()).to_string();
        assert!(
            message.contains("backup_stall_timeout_secs must be between 900 and 604800 seconds"),
            "{message}"
        );
        let message = ApiError::from(StartedRunLimit::try_from(0).unwrap_err()).to_string();
        assert!(
            message.contains("started_run_limit_hours must be between 1 and 720 hours"),
            "{message}"
        );
        assert!(StartedRunLimit::try_from(721).is_err());
    }

    #[test]
    fn the_dump_limit_has_a_default_of_its_own_and_the_stall_limits_range() {
        assert_eq!(DumpStallTimeout::from_stored(None).get(), 21_600);
        assert_eq!(DumpStallTimeout::try_from(604_800).unwrap().get(), 604_800);
        let message = ApiError::from(DumpStallTimeout::try_from(899).unwrap_err()).to_string();
        assert!(
            message.contains("dump_stall_timeout_secs must be between 900 and 604800 seconds"),
            "{message}"
        );
    }

    #[test]
    fn bounded_settings_default_when_unset_and_clamp_what_is_stored() {
        assert_eq!(BackupStallTimeout::from_stored(None).get(), 3600);
        assert_eq!(BackupStallTimeout::default().get(), 3600);
        assert_eq!(StartedRunLimit::from_stored(None).get(), 48);
        assert_eq!(StartedRunLimit::from_stored(Some(0)).get(), 1);
        assert_eq!(StartedRunLimit::from_stored(Some(u64::MAX)).get(), 720);
    }

    #[test]
    fn a_job_limit_is_off_unless_set_and_takes_up_to_a_thousand() {
        assert_eq!(MaxJobs::from_stored(None).get(), 0);
        assert_eq!(MaxJobsPerAgent::try_from(0).unwrap().get(), 0);
        assert_eq!(MaxJobsPerRepoHost::try_from(1000).unwrap().get(), 1000);
        let message = ApiError::from(MaxJobsPerAgent::try_from(1001).unwrap_err()).to_string();
        assert!(
            message.contains("max_concurrent_jobs_per_agent must be between 0 and 1000 jobs"),
            "{message}"
        );
    }

    #[test]
    fn retention_days_accepts_zero_through_the_maximum() {
        for days in [0, 1, RetentionDays::MAX_DAYS] {
            assert_eq!(
                RetentionDays::parse("report_retention_days", days)
                    .unwrap()
                    .to_string(),
                days.to_string()
            );
        }
    }

    #[test]
    fn retention_days_rejects_negative_and_oversized_values_by_name() {
        assert_eq!(
            RetentionDays::parse("report_retention_days", -1),
            Err(InvalidRetentionDays::Negative("report_retention_days"))
        );
        for days in [RetentionDays::MAX_DAYS + 1, 999_999_999_999, i64::MAX] {
            assert_eq!(
                RetentionDays::parse("retention_days", days),
                Err(InvalidRetentionDays::TooLong("retention_days"))
            );
        }
        let message = ApiError::from(InvalidRetentionDays::TooLong("retention_days")).to_string();
        assert!(
            message.contains("retention_days must be at most 36500 days"),
            "{message}"
        );
        let message =
            ApiError::from(InvalidRetentionDays::Negative("run_event_retention_days")).to_string();
        assert!(
            message.contains("run_event_retention_days must be non-negative"),
            "{message}"
        );
    }

    #[test]
    fn rejects_zero() {
        assert_eq!(
            BorgQueryTimeout::try_from(0),
            Err(InvalidBorgQueryTimeout::Zero)
        );
    }

    #[test]
    fn rejects_more_than_the_maximum() {
        assert_eq!(
            BorgQueryTimeout::try_from(BorgQueryTimeout::MAX_SECS + 1),
            Err(InvalidBorgQueryTimeout::TooLong)
        );
        assert_eq!(
            BorgQueryTimeout::try_from(u64::MAX),
            Err(InvalidBorgQueryTimeout::TooLong)
        );
    }

    #[test]
    fn accepts_the_whole_valid_range() {
        assert_eq!(BorgQueryTimeout::try_from(1).unwrap().as_secs(), 1);
        assert_eq!(
            BorgQueryTimeout::try_from(BorgQueryTimeout::MAX_SECS)
                .unwrap()
                .duration(),
            Duration::from_secs(BorgQueryTimeout::MAX_SECS)
        );
    }

    #[test]
    fn errors_name_the_field_for_the_400_body() {
        let message = ApiError::from(InvalidBorgQueryTimeout::TooLong).to_string();
        assert!(message.contains("borg_query_timeout_secs"), "{message}");
        assert!(message.contains("604800"), "{message}");
    }

    #[test]
    fn unset_or_zero_stored_values_use_the_default() {
        assert_eq!(
            BorgQueryTimeout::from_stored(None),
            BorgQueryTimeout::DEFAULT
        );
        assert_eq!(
            BorgQueryTimeout::from_stored(Some(0)),
            BorgQueryTimeout::DEFAULT
        );
        assert_eq!(BorgQueryTimeout::default().as_secs(), 300);
    }

    #[test]
    fn oversized_stored_values_are_capped() {
        assert_eq!(
            BorgQueryTimeout::from_stored(Some(u64::MAX)).as_secs(),
            BorgQueryTimeout::MAX_SECS
        );
        assert_eq!(BorgQueryTimeout::from_stored(Some(42)).as_secs(), 42);
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn load_defaults_when_unset_and_round_trips_a_stored_value(pool: PgPool) {
        assert_eq!(
            BorgQueryTimeout::load(&pool).await.unwrap(),
            BorgQueryTimeout::DEFAULT
        );

        BorgQueryTimeout::try_from(42)
            .unwrap()
            .store(&pool)
            .await
            .unwrap();
        assert_eq!(BorgQueryTimeout::load(&pool).await.unwrap().as_secs(), 42);
        assert_eq!(
            db::get_setting(&pool, BorgQueryTimeout::KEY).await.unwrap(),
            Some("42".to_owned())
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    #[ignore = "requires DATABASE_URL"]
    async fn load_ignores_an_unparsable_stored_value(pool: PgPool) {
        db::set_setting(&pool, BorgQueryTimeout::KEY, "soon")
            .await
            .unwrap();
        assert_eq!(
            BorgQueryTimeout::load(&pool).await.unwrap(),
            BorgQueryTimeout::DEFAULT
        );
    }
}
