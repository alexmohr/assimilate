// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What the error codes of the Volume Shadow Copy service mean to whoever
//! reads a run's report.

/// The caller may not use the service.
pub const E_ACCESSDENIED: u32 = 0x8007_0005;
/// Another program is taking a snapshot set.
pub const VSS_E_SNAPSHOT_SET_IN_PROGRESS: u32 = 0x8004_2316;
/// No snapshot or set has the identifier given.
pub const VSS_E_OBJECT_NOT_FOUND: u32 = 0x8004_2308;
/// The volume's file system has no snapshots.
pub const VSS_E_VOLUME_NOT_SUPPORTED: u32 = 0x8004_230C;

/// The codes that have more to say than their number.
const REASONS: [(u32, &str); 13] = [
    (
        E_ACCESSDENIED,
        "the agent's account may not take snapshots; it must be LocalSystem, an administrator or \
         a member of Backup Operators",
    ),
    (0x8007_0422, "the Volume Shadow Copy service is disabled"),
    (
        0x8004_2302,
        "the Volume Shadow Copy service failed; see the VSS entries in the Application event log",
    ),
    (0x8004_2306, "the snapshot provider refused"),
    (VSS_E_OBJECT_NOT_FOUND, "there is no such snapshot"),
    (
        VSS_E_VOLUME_NOT_SUPPORTED,
        "Windows cannot take snapshots of the volume; it must be NTFS or ReFS",
    ),
    (
        0x8004_230E,
        "Windows cannot take snapshots of the volume; it must be NTFS or ReFS",
    ),
    (
        0x8004_230F,
        "the snapshot provider failed; see the VSS and volsnap entries in the event log",
    ),
    (
        0x8004_2313,
        "the volume was too busy to be snapshotted: its writes could not be flushed in time",
    ),
    (
        0x8004_2314,
        "the volume was too busy to be snapshotted: its writes could not be held back in time",
    ),
    (
        VSS_E_SNAPSHOT_SET_IN_PROGRESS,
        "another program is taking a snapshot",
    ),
    (
        0x8004_2317,
        "the volume has the most snapshots Windows allows; delete old ones",
    ),
    (
        0x8004_231F,
        "there is too little free space for the snapshot; free some, or raise the volume's shadow \
         storage limit",
    ),
];

/// Why `step` failed with the code `code`.
#[must_use]
pub fn describe(step: &str, code: u32) -> String {
    REASONS
        .iter()
        .find(|(known, _)| *known == code)
        .map_or_else(
            || format!("{step} failed with code {code:#010x}"),
            |(_, reason)| format!("{reason} ({step} returned {code:#010x})"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_code_says_what_to_do_and_an_unknown_one_its_number() {
        let denied = describe("InitializeForBackup", E_ACCESSDENIED);
        assert!(
            denied.contains("Backup Operators") && denied.contains("InitializeForBackup"),
            "{denied}"
        );
        assert!(denied.contains("0x80070005"), "{denied}");
        assert_eq!(
            describe("DoSnapshotSet", 0x8000_4005),
            "DoSnapshotSet failed with code 0x80004005"
        );
        assert!(describe("x", VSS_E_SNAPSHOT_SET_IN_PROGRESS).contains("another program"));
        assert!(describe("x", VSS_E_OBJECT_NOT_FOUND).contains("no such snapshot"));
    }
}
