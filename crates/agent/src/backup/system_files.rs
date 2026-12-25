// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What Windows keeps in the root of a drive for itself. No restore needs it:
//! Windows makes it anew, and it can be as large as the host's memory. A live
//! backup cannot even open it, but one that reads a snapshot would store it.

/// Exclude patterns for the files, on any drive.
const WINDOWS: [&str; 4] = [
    // Paged-out memory, and that of suspended apps.
    "fm:?:/pagefile.sys",
    "fm:?:/swapfile.sys",
    // The memory of a hibernated host.
    "fm:?:/hiberfil.sys",
    // The drive's snapshots, restore points and search index.
    "fm:?:/System Volume Information",
];

/// The exclude patterns every backup gets on a host that runs Windows, or
/// does not. A schedule's include pattern still wins over them.
pub(crate) fn never_backed_up(windows: bool) -> impl Iterator<Item = String> {
    WINDOWS
        .into_iter()
        .filter(move |_| windows)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_windows_host_leaves_its_page_file_out() {
        assert_eq!(never_backed_up(false).count(), 0);
        let patterns: Vec<String> = never_backed_up(true).collect();
        for name in ["pagefile.sys", "hiberfil.sys", "swapfile.sys"] {
            assert!(
                patterns.contains(&format!("fm:?:/{name}")),
                "{name}: {patterns:?}"
            );
        }
    }
}
