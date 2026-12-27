// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Bounded numeric query parameters.
//!
//! A `days` window or a `limit` taken straight from a query string reaches a
//! SQL `generate_series`, `make_interval` or `LIMIT` unchecked: an oversized
//! value makes one authenticated `GET` materialise millions of rows (or fail
//! with a 500 once the date leaves the representable range), and a negative
//! one is refused by Postgres as an opaque 500. Typing the parameter as
//! [`Days`] or [`PageLimit`] instead checks it while the query string is
//! deserialized, so an out-of-range value is rejected with a 400 before the
//! handler runs.

use serde::Deserialize;

use super::MAX_PAGE_LIMIT;

/// An integer query parameter known to lie within `MIN..=MAX`.
///
/// Use it through the aliases [`Days`] and [`PageLimit`] rather than directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(try_from = "i64")]
pub struct Bounded<const MIN: i64, const MAX: i64>(i64);

/// A query parameter outside the range its type allows.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("must be between {min} and {max}, got {value}")]
pub struct OutOfRange {
    /// The rejected value.
    pub value: i64,
    /// The smallest value allowed.
    pub min: i64,
    /// The largest value allowed.
    pub max: i64,
}

impl<const MIN: i64, const MAX: i64> Bounded<MIN, MAX> {
    /// The smallest value allowed.
    pub const MIN: i64 = MIN;
    /// The largest value allowed.
    pub const MAX: i64 = MAX;

    /// The checked value.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// The checked value as a number of items. A range that starts at zero or
    /// above always fits.
    #[must_use]
    pub fn count(self) -> usize {
        usize::try_from(self.0).unwrap_or_default()
    }
}

impl<const MIN: i64, const MAX: i64> TryFrom<i64> for Bounded<MIN, MAX> {
    type Error = OutOfRange;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        if (MIN..=MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err(OutOfRange {
                value,
                min: MIN,
                max: MAX,
            })
        }
    }
}

/// Upper bound on a `days` look-back window: ten years. Far beyond the
/// longest range the UI offers (one year), yet small enough that a per-day
/// series over every repository stays a bounded amount of work.
pub const MAX_DAYS: i64 = 3650;

/// A `days` look-back window: 1 to [`MAX_DAYS`] days.
pub type Days = Bounded<1, MAX_DAYS>;

/// A `limit` on how many rows a list endpoint returns: 1 to
/// [`MAX_PAGE_LIMIT`] rows.
pub type PageLimit = Bounded<1, MAX_PAGE_LIMIT>;

/// A `limit` on how many entries of one directory a listing returns.
pub type ListingLimit = Bounded<1, 10_000>;

/// How many entries of one directory a listing may skip. The index is read
/// up to the page's end, so this only has to be past any real directory.
pub type ListingOffset = Bounded<0, 10_000_000>;

/// How many borg-listed results a page may skip. The server holds every
/// result up to the page's end in memory, so a page cannot start further in.
pub type ResultOffset = Bounded<0, 10_000>;

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Deserialize)]
    struct Params {
        days: Option<Days>,
        limit: Option<PageLimit>,
    }

    fn parse(query: &str) -> Result<Params, axum::extract::rejection::QueryRejection> {
        let uri: axum::http::Uri = format!("/?{query}").parse().unwrap();
        axum::extract::Query::try_from_uri(&uri).map(|q| q.0)
    }

    #[test]
    fn accepts_both_ends_of_the_range() {
        assert_eq!(Days::try_from(1).map(Days::get), Ok(1));
        assert_eq!(Days::try_from(MAX_DAYS).map(Days::get), Ok(MAX_DAYS));
        assert_eq!(PageLimit::try_from(1).map(PageLimit::get), Ok(1));
        assert_eq!(
            PageLimit::try_from(MAX_PAGE_LIMIT).map(PageLimit::get),
            Ok(MAX_PAGE_LIMIT)
        );
    }

    #[test]
    fn rejects_values_outside_the_range() {
        for value in [i64::MIN, -1, 0, MAX_DAYS + 1, i64::MAX] {
            assert_eq!(
                Days::try_from(value),
                Err(OutOfRange {
                    value,
                    min: 1,
                    max: MAX_DAYS
                })
            );
        }
        for value in [-1, 0, MAX_PAGE_LIMIT + 1] {
            assert!(PageLimit::try_from(value).is_err());
        }
    }

    #[test]
    fn the_error_names_the_allowed_range() {
        let err = PageLimit::try_from(-5).unwrap_err();
        assert_eq!(err.to_string(), "must be between 1 and 1000, got -5");
    }

    #[test]
    fn the_constants_expose_the_bounds() {
        assert_eq!((Days::MIN, Days::MAX), (1, 3650));
        assert_eq!((PageLimit::MIN, PageLimit::MAX), (1, 1000));
    }

    #[test]
    fn a_checked_value_counts_items() {
        assert_eq!(ResultOffset::try_from(0).map(ResultOffset::count), Ok(0));
        assert_eq!(
            ListingLimit::try_from(10_000).map(ListingLimit::count),
            Ok(10_000)
        );
        assert!(ListingLimit::try_from(10_001).is_err());
        assert!(ResultOffset::try_from(10_001).is_err());
    }

    #[test]
    fn a_query_string_is_checked_while_it_is_deserialized() {
        let params = parse("days=365&limit=500").unwrap();
        assert_eq!(params.days.map(Days::get), Some(365));
        assert_eq!(params.limit.map(PageLimit::get), Some(500));

        let absent = parse("").unwrap();
        assert!(absent.days.is_none() && absent.limit.is_none());

        assert!(parse("days=2000000").is_err());
        assert!(parse("days=-1").is_err());
        assert!(parse("limit=-1").is_err());
        assert!(parse("limit=1001").is_err());
        assert!(parse("limit=lots").is_err());
    }
}
