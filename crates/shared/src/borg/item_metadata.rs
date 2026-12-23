// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Recognizing a `borg prune` or `borg delete` that crashed on an archive
//! whose item metadata is corrupt, and saying which archive that is.
//!
//! Such an archive stops every later prune: borg deletes in one transaction,
//! so the crash rolls back the other deletions too, and only
//! `borg delete --force` gets rid of it.
//!
//! borg logs `Pruning archive (n/m): NAME` only once `NAME` is deleted, in
//! 1.2 and 1.4 alike. The last archive named before the crash is therefore a
//! healthy one, and the corrupt one is not named at all. It is the first that
//! the same prune run as a dry run lists and the failed run did not.

use std::collections::HashSet;

use super::{
    log_json::{BorgLogLine, stderr_lines},
    output::is_incomplete,
};

/// The traceback frame of borg's `Archive.delete`, in which it unpacks the
/// item metadata of the archive it is deleting.
const DELETE_FRAME: &str = ", in delete";

/// What borg raises there for item metadata that does not unpack, or unpacks
/// to something that is not an item. `borg delete --force` skips exactly these.
const UNPACK_ERRORS: [&str; 3] = ["UnpackException", "TypeError", "ValueError"];

/// Whether `stderr`, plain or `--log-json`, is that of a borg that crashed on
/// the item metadata of an archive it was deleting.
#[must_use]
pub fn crashed_on(stderr: &str) -> bool {
    let in_delete = stderr
        .split(DELETE_FRAME)
        .skip(1)
        .any(|rest| !rest.starts_with(|next: char| next.is_ascii_alphanumeric() || next == '_'));
    in_delete && UNPACK_ERRORS.iter().any(|error| stderr.contains(error))
}

/// The arguments of the `borg prune --list` `prune` as a dry run, whose
/// output [`unpruned`] compares with the failed run's.
#[must_use]
pub fn dry_run_args<S: AsRef<str>>(prune: &[S]) -> Vec<String> {
    let mut args: Vec<String> = prune.iter().map(|arg| arg.as_ref().to_owned()).collect();
    args.insert(args.len().min(1), "--dry-run".to_owned());
    args
}

/// The archive a `borg prune --list` crashed on, from its stderr and that of
/// the same prune run as a dry run: the first one due that it had not pruned.
/// `None` when either output is incomplete: the wrong archive could be named.
#[must_use]
pub fn unpruned(failed: &str, dry_run: &str) -> Option<String> {
    if is_incomplete(failed) || is_incomplete(dry_run) {
        return None;
    }
    let pruned: HashSet<String> = messages(failed)
        .filter_map(|line| {
            let (_, archive) = line.strip_prefix("Pruning archive")?.split_once(':')?;
            Some(archive.trim().to_owned())
        })
        .collect();
    messages(dry_run)
        .filter_map(|line| Some(line.strip_prefix("Would prune:")?.trim().to_owned()))
        .find(|archive| !pruned.contains(archive))
        .and_then(|archive| listed_name(&archive).map(str::to_owned))
}

/// What to do about `archive`, whose item metadata a prune or delete crashed
/// on, or about an archive that could not be told.
#[must_use]
pub fn advice(archive: Option<&str>) -> String {
    let subject = archive.map_or_else(
        || "one of the archives it was deleting".to_owned(),
        |name| format!("the archive '{name}'"),
    );
    format!(
        "borg cannot read the item metadata of {subject}, so it can neither prune nor delete that \
         archive the normal way. Run 'check --archives-only --verbose' in the repository's Borg \
         console to confirm which archive is damaged, then have an administrator delete it with \
         'Force delete' ticked in the archive's delete dialog."
    )
}

/// borg's log messages in `stderr`, whether it logged them as JSON or not.
fn messages(stderr: &str) -> impl Iterator<Item = String> {
    stderr_lines(stderr).filter_map(|line| {
        serde_json::from_str::<BorgLogLine>(line)
            .map_or_else(|_| Some(line.to_owned()), |record| record.message)
    })
}

/// The name in an archive as borg lists it: the name, padded, then
/// `Fri, 2026-01-02 00:00:00 [id]`. Read from the end, since a name may hold
/// spaces and commas itself.
fn listed_name(listed: &str) -> Option<&str> {
    let (dated, _id) = listed.strip_suffix(']')?.rsplit_once(" [")?;
    let (name_and_weekday, _time) = dated.rsplit_once(", ")?;
    let (name, _weekday) = name_and_weekday.rsplit_once(' ')?;
    let name = name.trim_end();
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One archive as borg 1.2.8 and 1.4.5 list it, after what they say of it.
    fn listed(what: &str, name: &str, date: &str, id: &str) -> String {
        format!("{what:<44} {name:<36} {date} 00:00:00 [{id}]\n")
    }

    fn kept() -> String {
        listed(
            "Keeping archive (rule: daily #1):",
            "host-s3-a5",
            "Mon, 2026-01-05",
            "20",
        )
    }

    /// What borg 1.2.8 and 1.4.5 print for a prune that crashes on
    /// `host-s3-bad`, shortened to the frames that matter.
    fn failed() -> String {
        let pruned = listed(
            "Pruning archive (1/3):",
            "host-s3-a3",
            "Sat, 2026-01-03",
            "a2",
        );
        let crash = r#"Local Exception
Traceback (most recent call last):
  File "borg/archiver.py", line 1748, in do_prune
    archive.delete(stats, forced=args.forced)
  File "borg/archive.py", line 1109, in delete
    item = next(unpacker)
  File "borg/helpers/msgpack.py", line 106, in __next__
    raise UnpackException(e)
borg.helpers.msgpack.UnpackException: unhashable type: 'dict'
"#;
        [kept(), pruned, crash.to_owned()].concat()
    }

    /// The same prune as a dry run.
    fn dry_run() -> String {
        [
            kept(),
            listed("Would prune:", "host-s3-a3", "Sat, 2026-01-03", "a2"),
            listed("Would prune:", "host-s3-bad", "Fri, 2026-01-02", "50"),
            listed("Would prune:", "host-s3-a1", "Thu, 2026-01-01", "1f"),
        ]
        .concat()
    }

    /// `plain` as borg logs it with `--log-json`: one record per listing line,
    /// and the whole traceback in one.
    fn as_json(plain: &str) -> String {
        let (lines, traceback) = plain
            .split_once("Traceback")
            .map_or((plain, None), |(lines, rest)| (lines, Some(rest)));
        lines
            .lines()
            .map(str::to_owned)
            .chain(traceback.map(|rest| format!("Traceback{rest}")))
            .map(|message| {
                serde_json::json!({
                    "type": "log_message",
                    "time": 1.5,
                    "message": message,
                    "levelname": "INFO",
                    "name": "borg.output.list",
                })
                .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_crash_on_item_metadata_is_recognized_in_both_log_formats() {
        assert!(crashed_on(&failed()));
        assert!(crashed_on(&as_json(&failed())));
    }

    #[test]
    fn metadata_that_unpacks_to_something_else_is_recognized() {
        let stderr = "  File \"borg/archive.py\", line 1122, in delete\n    item = \
                      Item(internal_dict=item)\nTypeError: internal_dict must be dict\n";
        assert!(crashed_on(stderr));
    }

    #[test]
    fn other_failures_are_not_taken_for_corrupt_item_metadata() {
        for stderr in [
            "",
            "Failed to create/acquire the lock /repo/lock.exclusive (timeout).",
            // The manifest is unreadable, which deleting an archive does not cure.
            "File \"borg/helpers/manifest.py\", line 1, in load\nUnpackException: x",
            // Neither frame is `Archive.delete`.
            "line 1, in delete_segment\n  line 2, in _delete_archives\nValueError: x",
            // A failed decryption is not skipped by a single --force.
            "line 1105, in delete\n  line 9, in decrypt\nIntegrityError: Chunk x: Invalid envelope",
        ] {
            assert!(!crashed_on(stderr), "{stderr}");
        }
    }

    #[test]
    fn the_archive_crashed_on_is_the_first_one_due_that_was_not_pruned() {
        assert_eq!(
            unpruned(&failed(), &dry_run()).as_deref(),
            Some("host-s3-bad")
        );
        assert_eq!(
            unpruned(&as_json(&failed()), &as_json(&dry_run())).as_deref(),
            Some("host-s3-bad")
        );
    }

    #[test]
    fn the_first_archive_due_is_named_when_nothing_was_pruned_before_the_crash() {
        assert_eq!(
            unpruned("Local Exception", &dry_run()).as_deref(),
            Some("host-s3-a3")
        );
    }

    #[test]
    fn no_archive_is_named_when_the_dry_run_does_not_tell() {
        for listing in ["", "Connection refused", "Would prune:", "Would prune: x"] {
            assert_eq!(unpruned(&failed(), listing), None, "{listing}");
        }
    }

    #[tokio::test]
    async fn no_archive_is_named_from_an_incomplete_listing() {
        let filler = format!("{}\n", "x".repeat(1000)).repeat(9000);
        let long = [dry_run(), filler, dry_run()].concat();
        let keep = |_: &str| crate::borg::Keep::Yes;
        let cut = crate::borg::output::drain_lines(long.as_bytes(), keep)
            .await
            .unwrap();
        let cut = String::from_utf8(cut).unwrap();

        assert_eq!(unpruned(&failed(), &cut), None);
        assert_eq!(unpruned(&cut, &dry_run()), None);
    }

    #[test]
    fn a_name_with_spaces_commas_or_more_than_its_column_is_read_whole() {
        for name in [
            "my archive, the [old] one",
            "a-name-that-is-longer-than-the-thirty-six-columns-borg-pads-to",
        ] {
            let listing = format!("Would prune:  {name:<36} Fri, 2026-01-02 00:00:00 [50]");
            assert_eq!(unpruned("", &listing).as_deref(), Some(name));
        }
    }

    #[test]
    fn the_dry_run_is_the_same_prune() {
        assert_eq!(
            dry_run_args(&["prune", "--list", "-a", "x-*"]),
            ["prune", "--dry-run", "--list", "-a", "x-*"]
        );
        assert_eq!(dry_run_args::<&str>(&[]), ["--dry-run"]);
    }

    #[test]
    fn the_advice_names_the_archive_the_force_delete_and_the_check() {
        let named = advice(Some("host-s3-bad"));
        for part in ["'host-s3-bad'", "'Force delete'", "check --archives-only"] {
            assert!(named.contains(part), "{named}");
        }
        assert!(advice(None).contains("one of the archives"));
    }
}
