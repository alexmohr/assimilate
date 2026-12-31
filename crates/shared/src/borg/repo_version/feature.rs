// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What only works with borg 1.x repositories so far. `docs/borg-2.md` lists
//! the same for users.

use super::CommandLine;

/// Something Assimilate does with borg 1.x repositories only. Its text is
/// what the refusal calls it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, strum_macros::Display, strum_macros::EnumIter)]
pub enum Borg1Feature {
    /// Mounting an archive on a host.
    #[strum(to_string = "Mounting an archive")]
    Mount,
    /// Loading a dump into a running database: borg 2 does not tell a damaged
    /// dump before it is loaded.
    #[strum(to_string = "Restoring a database dump into its database")]
    DatabaseRestore,
    /// A schedule's upload limit, an option borg 2 dropped.
    #[strum(to_string = "A bandwidth limit")]
    BandwidthLimit,
    /// Restricting the agents' keys, and undoing what they deleted.
    #[strum(to_string = "Append-only access")]
    AppendOnly,
    /// The borg console, which runs what a user types.
    #[strum(to_string = "The borg console")]
    Console,
    /// Copying the repository to an S3 bucket, whose checks know the files of
    /// borg 1.x repositories.
    #[strum(to_string = "An off-site copy")]
    OffsiteCopy,
    /// Copying archives to or from another repository.
    #[strum(to_string = "Copying archives between repositories")]
    Copy,
    /// Changing the encryption, which borg 1.x can do in place.
    #[strum(to_string = "Changing the encryption")]
    ChangeEncryption,
    /// Undoing the deletion of archives.
    #[strum(to_string = "Undoing a deletion")]
    UndoDelete,
    /// Deleting an archive borg cannot read, an option borg 2 dropped.
    #[strum(to_string = "Forced deletion")]
    ForcedDeletion,
    /// What an archive added, by folder: borg 2 does not say what a file takes
    /// up.
    #[strum(to_string = "The breakdown of an archive's growth")]
    ArchiveGrowth,
    /// Limits on the repository's size, which borg 2 does not report.
    #[strum(to_string = "A storage quota")]
    Quota,
}

/// The repository's borg version lacks a feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0} is not available for borg 2 repositories")]
pub struct NotWithBorg2(Borg1Feature);

impl Borg1Feature {
    /// Whether a repository of `version` has the feature.
    ///
    /// # Errors
    ///
    /// Returns [`NotWithBorg2`], which names the feature, if it does not.
    pub const fn check(self, version: CommandLine) -> Result<(), NotWithBorg2> {
        match version {
            CommandLine::V1 => Ok(()),
            CommandLine::V2 => Err(NotWithBorg2(self)),
        }
    }
}

#[cfg(test)]
mod tests {
    use strum::IntoEnumIterator as _;

    use super::*;

    #[test]
    fn a_refusal_names_the_feature() {
        for feature in Borg1Feature::iter() {
            assert_eq!(feature.check(CommandLine::V1), Ok(()));
            let refusal = feature.check(CommandLine::V2).unwrap_err().to_string();
            assert!(refusal.starts_with(&feature.to_string()), "{refusal}");
            assert!(refusal.contains("borg 2"), "{refusal}");
        }
    }
}
