// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which volumes a backup's sources lie on, and where borg finds each source
//! below the folder it runs in.
//!
//! borg for Windows archives `C:\Users\me` as `C/Users/me`: it turns the
//! backslashes around and drops the colon behind the drive letter. A source
//! named relative to borg's working directory it archives as it is named, so
//! `C/Users/me`, read below a folder whose `C` is a link to the snapshot of
//! drive C, gets the same path as the live file.

/// The characters Windows separates folders with.
const SEPARATORS: [char; 2] = ['\\', '/'];

/// A volume of this host, and the folders it is mounted at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// Its name to Windows: `\\?\Volume{<id>}\`.
    pub name: String,
    /// Where it is mounted: a drive (`C:\`), or a folder on another volume
    /// (`C:\data\`).
    pub mounts: Vec<String>,
}

/// An absolute path on a drive, without its `.` and `..`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DrivePath {
    /// The drive letter, in the case it was written in: borg archives it
    /// that way too.
    letter: char,
    names: Vec<String>,
}

impl DrivePath {
    /// `None` for a path that names no folder on a drive: a relative one, a
    /// network share (`\\server\share`) or a device (`\\?\...`).
    #[must_use]
    pub fn parse(path: &str) -> Option<Self> {
        let (drive, rest) = path.split_once(':')?;
        let mut letters = drive.chars();
        let letter = letters.next().filter(char::is_ascii_alphabetic)?;
        if letters.next().is_some() || !rest.starts_with(SEPARATORS) {
            return None;
        }
        Some(Self {
            letter,
            names: names_in(rest),
        })
    }

    /// Whether this is the root of its drive.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.names.is_empty()
    }

    /// The path as borg archives it, which is also where the folder borg
    /// runs in has it.
    #[must_use]
    pub fn archived(&self) -> String {
        std::iter::once(self.letter.to_string())
            .chain(self.names.iter().cloned())
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The path as Windows knows it.
    fn live(&self) -> String {
        format!("{}:\\{}", self.letter, self.names.join("\\"))
    }

    /// Whether this is `other` or lies below it, compared as Windows does,
    /// without regard to case.
    fn is_within(&self, other: &Self) -> bool {
        self.letter.eq_ignore_ascii_case(&other.letter)
            && self.names.len() >= other.names.len()
            && self
                .names
                .iter()
                .zip(&other.names)
                .all(|(name, outer)| name.to_lowercase() == outer.to_lowercase())
    }
}

/// The names `path` consists of, without its `.` and `..`.
fn names_in(path: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in path.split(SEPARATORS) {
        match PathName::from(name) {
            PathName::Here => {}
            // Above the root is the root again, as for Windows.
            PathName::Up => drop(names.pop()),
            PathName::Named => names.push(name.to_owned()),
        }
    }
    names
}

/// The path borg archives the live file `path` under. It is always relative:
/// a file on a network share (`\\server\share\x`) is `server/share/x`.
#[must_use]
pub fn archived_path(path: &str) -> String {
    DrivePath::parse(path).map_or_else(|| names_in(path).join("/"), |path| path.archived())
}

/// One name of a path.
enum PathName {
    /// Nothing, or `.`.
    Here,
    /// `..`.
    Up,
    /// A folder or file.
    Named,
}

impl From<&str> for PathName {
    fn from(name: &str) -> Self {
        match name {
            "" | "." => Self::Here,
            ".." => Self::Up,
            _ => Self::Named,
        }
    }
}

/// A drive some source lies on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drive {
    pub letter: char,
    /// The [`Volume::name`] of what is mounted there.
    pub volume: String,
}

/// A source, and how borg gets to read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// From the snapshot of its drive.
    Snapshotted(DrivePath),
    /// Live, under the path it was configured with.
    Live(String),
}

/// What a backup of some sources snapshots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The drives to snapshot, each once. Two of them can be the same volume.
    pub drives: Vec<Drive>,
    /// Every source, in the order it was configured.
    pub sources: Vec<Source>,
    /// Why some of what the sources hold is in no snapshot.
    pub reasons: Vec<String>,
}

impl Plan {
    /// The plan for `sources` on a host with `volumes`.
    #[must_use]
    pub fn new(sources: &[String], volumes: &[Volume]) -> Self {
        let mounts: Vec<(DrivePath, &str, &str)> = volumes
            .iter()
            .flat_map(|volume| {
                volume.mounts.iter().filter_map(|mount| {
                    Some((
                        DrivePath::parse(mount)?,
                        mount.as_str(),
                        volume.name.as_str(),
                    ))
                })
            })
            .collect();
        let mut plan = Self {
            drives: Vec::new(),
            sources: Vec::new(),
            reasons: Vec::new(),
        };
        for source in sources {
            match on_drive(source, &mounts) {
                Ok((path, volume)) => {
                    let letter = path.letter;
                    if !plan
                        .drives
                        .iter()
                        .any(|drive| drive.letter.eq_ignore_ascii_case(&letter))
                    {
                        plan.drives.push(Drive {
                            letter,
                            volume: volume.to_owned(),
                        });
                    }
                    for (mount, shown, _) in &mounts {
                        if !mount.is_root() && mount.is_within(&path) {
                            plan.leave_out(format!(
                                "{shown} is another volume, mounted below a source, and is in no \
                                 snapshot"
                            ));
                        }
                    }
                    plan.sources.push(Source::Snapshotted(path));
                }
                Err(reason) => {
                    plan.leave_out(format!("{source} cannot be snapshotted: {reason}"));
                    plan.sources.push(Source::Live(source.clone()));
                }
            }
        }
        plan
    }

    /// Notes `reason`, once.
    fn leave_out(&mut self, reason: String) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    /// Reads the sources on the volumes of `refused` live, each for the reason
    /// given with it.
    pub fn refuse(&mut self, refused: &[(String, String)]) {
        for (volume, why) in refused {
            let drives = self.describe(volume);
            self.leave_out(format!("{drives} cannot be snapshotted: {why}"));
            let (gone, kept): (Vec<Drive>, Vec<Drive>) = std::mem::take(&mut self.drives)
                .into_iter()
                .partition(|drive| drive.volume == *volume);
            self.drives = kept;
            for source in &mut self.sources {
                if let Source::Snapshotted(path) = source
                    && gone
                        .iter()
                        .any(|drive| drive.letter.eq_ignore_ascii_case(&path.letter))
                {
                    *source = Source::Live(path.live());
                }
            }
        }
    }

    /// The names of the volumes to snapshot, each once.
    #[must_use]
    pub fn volumes(&self) -> Vec<String> {
        let mut volumes: Vec<String> = Vec::new();
        for drive in &self.drives {
            if !volumes.contains(&drive.volume) {
                volumes.push(drive.volume.clone());
            }
        }
        volumes
    }

    /// The drives `volume` is mounted at, in words: `drive C:`.
    #[must_use]
    pub fn describe(&self, volume: &str) -> String {
        let drives: Vec<String> = self
            .drives
            .iter()
            .filter(|drive| drive.volume == volume)
            .map(|drive| format!("drive {}:", drive.letter.to_ascii_uppercase()))
            .collect();
        drives.join(", ")
    }
}

/// `source` and the volume of the drive it lies on, or why it is on none
/// that can be snapshotted.
fn on_drive<'a>(
    source: &str,
    mounts: &[(DrivePath, &'a str, &'a str)],
) -> Result<(DrivePath, &'a str), String> {
    let not_local = || "it is not on a drive of this host".to_owned();
    let path = DrivePath::parse(source).ok_or_else(not_local)?;
    let (mount, shown, volume) = mounts
        .iter()
        .filter(|(mount, ..)| path.is_within(mount))
        .max_by_key(|(mount, ..)| mount.names.len())
        .ok_or_else(not_local)?;
    if mount.is_root() {
        Ok((path, volume))
    } else {
        Err(format!(
            "it is on the volume mounted at {shown}, not on the drive itself"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn volume(name: &str, mounts: &[&str]) -> Volume {
        Volume {
            name: name.to_owned(),
            mounts: mounts.iter().map(|&mount| mount.to_owned()).collect(),
        }
    }

    fn plan(sources: &[&str], volumes: &[Volume]) -> Plan {
        let sources: Vec<String> = sources.iter().map(|&source| source.to_owned()).collect();
        Plan::new(&sources, volumes)
    }

    fn host() -> Vec<Volume> {
        vec![
            volume("system", &[r"C:\"]),
            volume("data", &[r"D:\", r"E:\"]),
            volume("mail", &[r"C:\mail\"]),
            volume("recovery", &[]),
        ]
    }

    /// The paths borg-windows 1.4.5 gives live sources: `make_path_safe`
    /// turns `\` into `/` and drops the colon.
    #[test]
    fn a_source_is_read_where_borg_would_archive_the_live_one() {
        for (source, archived) in [
            (r"C:\Users\me", "C/Users/me"),
            (r"C:\Users\me\", "C/Users/me"),
            ("C:/Users//me", "C/Users/me"),
            (r"c:\Users\Me", "c/Users/Me"),
            (r"D:\a\.\b\..\c", "D/a/c"),
            (r"D:\..\a", "D/a"),
            ("D:\\with space\\\u{e4}", "D/with space/\u{e4}"),
            (r"D:\", "D"),
        ] {
            let path = DrivePath::parse(source).unwrap();
            assert_eq!(path.archived(), archived, "{source}");
        }
        assert!(DrivePath::parse(r"D:\").unwrap().is_root());
    }

    #[test]
    fn what_names_no_folder_on_a_drive_is_not_parsed() {
        for path in [
            r"\\server\share\x",
            r"\\?\C:\Users",
            "Users",
            r"\Users",
            "C:Users",
            "C:",
            r"CD:\x",
            r"1:\x",
            r":\x",
        ] {
            assert_eq!(DrivePath::parse(path), None, "{path}");
        }
    }

    /// What borg-windows 1.4.5 archives these as: `normpath`, then
    /// `make_path_safe`.
    #[test]
    fn a_live_file_has_the_path_borg_archives_it_under() {
        for (path, archived) in [
            (r"C:\Users\me\.canary", "C/Users/me/.canary"),
            (r"C:/Users/me\.canary", "C/Users/me/.canary"),
            (r"c:\.canary", "c/.canary"),
            (r"\\nas\share\.canary", "nas/share/.canary"),
            (r"//nas/share/docs\.canary", "nas/share/docs/.canary"),
            (r"\\nas\share\a\..\b\.\.canary", "nas/share/b/.canary"),
            (r"\\localhost\C$\x\.canary", "localhost/C$/x/.canary"),
            (r"\\?\C:\Users\.canary", "?/C:/Users/.canary"),
        ] {
            assert_eq!(archived_path(path), archived, "{path}");
        }
    }

    #[test]
    fn each_drive_is_snapshotted_once_however_many_sources_it_holds() {
        let plan = plan(
            &[r"C:\Users", r"c:\Windows", r"D:\db", r"E:\files"],
            &host(),
        );
        assert_eq!(plan.reasons, Vec::<String>::new());
        let drives: Vec<(char, &str)> = plan
            .drives
            .iter()
            .map(|drive| (drive.letter, drive.volume.as_str()))
            .collect();
        assert_eq!(drives, [('C', "system"), ('D', "data"), ('E', "data")]);
        assert_eq!(plan.volumes(), ["system", "data"]);
        assert_eq!(plan.describe("system"), "drive C:");
        assert_eq!(plan.describe("data"), "drive D:, drive E:");
        assert_eq!(plan.sources.len(), 4);
    }

    #[test]
    fn a_volume_that_cannot_be_snapshotted_leaves_its_sources_live() {
        let mut plan = plan(&[r"e:\files\", r"C:\Users", r"D:\"], &host());
        plan.refuse(&[("data".to_owned(), "it is not NTFS".to_owned())]);
        assert_eq!(
            plan.reasons,
            ["drive E:, drive D: cannot be snapshotted: it is not NTFS"]
        );
        assert_eq!(plan.volumes(), ["system"]);
        assert_eq!(
            plan.sources,
            [
                Source::Live(r"e:\files".to_owned()),
                Source::Snapshotted(DrivePath::parse(r"C:\Users").unwrap()),
                Source::Live(r"D:\".to_owned()),
            ]
        );
    }

    #[test]
    fn a_source_on_no_local_drive_is_read_live() {
        let plan = plan(&[r"\\nas\share", r"Z:\x", r"C:\MAIL\inbox"], &host());
        assert_eq!(
            plan.reasons,
            [
                r"\\nas\share cannot be snapshotted: it is not on a drive of this host",
                r"Z:\x cannot be snapshotted: it is not on a drive of this host",
                "C:\\MAIL\\inbox cannot be snapshotted: it is on the volume mounted at \
                 C:\\mail\\, not on the drive itself",
            ]
        );
        assert_eq!(plan.drives, []);
        assert_eq!(
            plan.sources.last(),
            Some(&Source::Live(r"C:\MAIL\inbox".to_owned()))
        );
    }

    /// The snapshot of drive C holds no more than the empty folder the other
    /// volume is mounted at.
    #[test]
    fn a_volume_mounted_below_a_source_is_named_once() {
        let plan = plan(&[r"C:\", r"C:\Mail", r"C:\Users"], &host());
        assert_eq!(plan.drives.len(), 1);
        assert_eq!(
            plan.reasons,
            [
                r"C:\mail\ is another volume, mounted below a source, and is in no snapshot",
                "C:\\Mail cannot be snapshotted: it is on the volume mounted at C:\\mail\\, not \
                 on the drive itself",
            ]
        );
    }
}
