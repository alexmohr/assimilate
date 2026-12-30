// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

use crate::{
    borg::{
        log_json::truncate_chars,
        version::{BorgVersion, TESTED_SERIES},
    },
    protocol::MAX_HELLO_DETAIL_CHARS,
};

/// `text` cut to [`MAX_HELLO_DETAIL_CHARS`], marked where it was cut.
fn detail(text: String) -> String {
    truncate_chars(text, MAX_HELLO_DETAIL_CHARS)
}

/// Whether an agent's host can run borg, as the agent found out by asking the
/// executable it would use for its version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
pub enum BorgStatus {
    /// Borg ran and reported its version.
    Available {
        /// Borg's version, such as `1.4.1`.
        version: String,
    },
    /// There is no executable at the path the agent looked at.
    Missing {
        /// The executable the agent tried to run: `borg` when it relies on
        /// `PATH`.
        binary: String,
    },
    /// The executable exists but did not report a version.
    Broken {
        /// The executable the agent tried to run.
        binary: String,
        /// Why asking it for its version failed.
        reason: String,
    },
}

/// A borg that can be used but is not of the release series Assimilate is
/// tested with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct UntestedBorg {
    /// The version on the host, such as `1.2.8`.
    pub version: String,
    /// The release series Assimilate is tested with, such as `1.4`.
    pub tested_series: String,
}

impl BorgStatus {
    /// The borg on the host, if it can be used but is not of the release
    /// series Assimilate is tested with.
    #[must_use]
    pub fn untested(&self) -> Option<UntestedBorg> {
        let Self::Available { version } = self else {
            return None;
        };
        let tested = version
            .parse::<BorgVersion>()
            .is_ok_and(|version| version.is_tested());
        (!tested).then(|| UntestedBorg {
            version: version.clone(),
            tested_series: TESTED_SERIES.to_owned(),
        })
    }

    /// Borg ran and reported `version`, cut to [`MAX_HELLO_DETAIL_CHARS`].
    #[must_use]
    pub fn available(version: String) -> Self {
        Self::Available {
            version: detail(version),
        }
    }

    /// There is no executable at `binary`, cut to [`MAX_HELLO_DETAIL_CHARS`].
    #[must_use]
    pub fn missing(binary: String) -> Self {
        Self::Missing {
            binary: detail(binary),
        }
    }

    /// The executable at `binary` did not report a version, for `reason`;
    /// each is cut to [`MAX_HELLO_DETAIL_CHARS`], since a broken borg can
    /// print anything, a whole traceback included.
    #[must_use]
    pub fn broken(binary: String, reason: String) -> Self {
        Self::Broken {
            binary: detail(binary),
            reason: detail(reason),
        }
    }

    /// The version out of `borg --version` output such as `borg 1.4.1`.
    #[must_use]
    pub fn version_from_output(stdout: &str) -> Option<String> {
        stdout
            .split_whitespace()
            .nth(1)
            .map(ToOwned::to_owned)
            .filter(|version| version.starts_with(|c: char| c.is_ascii_digit()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_text_a_status_is_built_with_is_cut_to_the_hello_limit() {
        let long = "\u{e9}".repeat(MAX_HELLO_DETAIL_CHARS.saturating_mul(10));
        let cut = format!("{}...", "\u{e9}".repeat(MAX_HELLO_DETAIL_CHARS));
        assert_eq!(
            BorgStatus::available(long.clone()),
            BorgStatus::Available {
                version: cut.clone()
            }
        );
        assert_eq!(
            BorgStatus::missing(long.clone()),
            BorgStatus::Missing {
                binary: cut.clone()
            }
        );
        assert_eq!(
            BorgStatus::broken(long.clone(), long),
            BorgStatus::Broken {
                binary: cut.clone(),
                reason: cut
            }
        );
        assert_eq!(
            BorgStatus::broken("borg".to_owned(), "short".to_owned()),
            BorgStatus::Broken {
                binary: "borg".to_owned(),
                reason: "short".to_owned()
            }
        );
    }

    #[test]
    fn the_version_is_the_second_word_of_the_output() {
        assert_eq!(
            BorgStatus::version_from_output("borg 1.4.1\n").as_deref(),
            Some("1.4.1")
        );
    }

    #[test]
    fn output_that_is_not_a_version_gives_none() {
        for output in ["", "borg", "borg unknown", "command not found: borg"] {
            assert_eq!(BorgStatus::version_from_output(output), None, "{output}");
        }
    }

    #[test]
    fn a_usable_borg_of_another_series_is_untested() {
        let status = BorgStatus::available("1.2.8".to_owned());
        assert_eq!(
            status.untested(),
            Some(UntestedBorg {
                version: "1.2.8".to_owned(),
                tested_series: TESTED_SERIES.to_owned(),
            })
        );
        for status in [
            BorgStatus::available("1.4.1".to_owned()),
            BorgStatus::missing("borg".to_owned()),
            BorgStatus::broken("borg".to_owned(), "no".to_owned()),
        ] {
            assert_eq!(status.untested(), None, "{status:?}");
        }
    }

    #[test]
    fn the_status_is_tagged_by_state_on_the_wire() {
        let json = serde_json::to_string(&BorgStatus::Missing {
            binary: "borg".into(),
        })
        .unwrap();
        assert_eq!(json, r#"{"state":"missing","binary":"borg"}"#);
        let back: BorgStatus = serde_json::from_str(&json).unwrap();
        assert_eq!(
            back,
            BorgStatus::Missing {
                binary: "borg".into()
            }
        );
    }
}
