// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Links and junctions below a source on Windows. A junction needs no
//! privilege to make; a symbolic link may, so its test is skipped where the
//! runner may not make one.

use std::os::windows::{ffi::OsStrExt as _, fs::OpenOptionsExt as _, io::AsRawHandle as _};

use windows_sys::Win32::{
    Foundation::ERROR_PRIVILEGE_NOT_HELD,
    Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
    System::{
        IO::DeviceIoControl, Ioctl::FSCTL_SET_REPARSE_POINT,
        SystemServices::IO_REPARSE_TAG_MOUNT_POINT,
    },
};

use super::*;

/// The UTF-16 units of `path`, without a verbatim `\\?\` prefix.
fn wide(path: &Path) -> Vec<u16> {
    let path = path.to_str().unwrap();
    std::ffi::OsStr::new(path.trim_start_matches(r"\\?\"))
        .encode_wide()
        .collect()
}

/// The mount point reparse data that points a junction at `target`: the
/// tag, the length of the rest, and the names' offsets and lengths in bytes
/// (without their terminating NUL), then the names.
fn mount_point(target: &Path) -> Vec<u8> {
    let target = wide(target);
    let substitute: Vec<u16> = r"\??\"
        .encode_utf16()
        .chain(target.iter().copied())
        .chain([0])
        .collect();
    let print: Vec<u16> = target.into_iter().chain([0]).collect();
    let bytes = |units: &[u16]| u16::try_from(size_of_val(units)).unwrap();
    let unterminated = |units: &[u16]| bytes(units.split_last().unwrap().1);
    let payload: Vec<u16> = [
        0,
        unterminated(&substitute),
        bytes(&substitute),
        unterminated(&print),
    ]
    .into_iter()
    .chain(substitute.iter().copied())
    .chain(print.iter().copied())
    .collect();
    IO_REPARSE_TAG_MOUNT_POINT
        .to_le_bytes()
        .into_iter()
        .chain(bytes(&payload).to_le_bytes())
        .chain([0, 0])
        .chain(payload.iter().flat_map(|unit| unit.to_le_bytes()))
        .collect()
}

/// Makes `junction` a junction to the directory `target`.
async fn junction(target: &Path, junction: &Path) {
    tokio::fs::create_dir(junction).await.unwrap();
    let dir = std::fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(junction)
        .unwrap();
    let data = mount_point(target);
    let mut returned = 0;
    // SAFETY: `dir` is a live handle, `data` holds exactly the length passed
    // and outlives the call, no output buffer is asked for, and `returned`
    // is a local written to only.
    let done = unsafe {
        DeviceIoControl(
            dir.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            u32::try_from(data.len()).unwrap(),
            std::ptr::null_mut(),
            0,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(done, 0, "{}", std::io::Error::last_os_error());
}

#[tokio::test]
async fn a_junction_to_a_directory_outside_the_source_is_refused() {
    let (_dir, root, _path) = source().await;
    let outside = outside().await;
    junction(outside.path(), &root.join("etc/linked")).await;
    assert_eq!(
        tokio::fs::read_to_string(root.join("etc/linked/secret"))
            .await
            .unwrap(),
        "s3cret",
        "the junction leads outside"
    );

    let secret = archive_path_of(&root.join("etc/linked/secret"));

    assert_eq!(
        read(vec![root], &secret).await,
        refused(LiveReadRefusal::NotInSources)
    );
}

#[tokio::test]
async fn a_junction_that_stays_inside_the_source_is_refused() {
    let (_dir, root, _path) = source().await;
    junction(&root.join("etc"), &root.join("conf")).await;

    for name in ["conf/app.conf", "conf"] {
        assert_eq!(
            read(vec![root.clone()], &archive_path_of(&root.join(name))).await,
            refused(LiveReadRefusal::NotRegularFile),
            "{name}"
        );
    }
}

/// The source itself may run through a junction: an administrator chose it.
#[tokio::test]
async fn a_source_configured_through_a_junction_is_read() {
    let (_dir, root, _path) = source().await;
    let links = tempfile::tempdir().unwrap();
    let linked_root = links.path().join("app");
    junction(&root, &linked_root).await;

    let file = read(
        vec![linked_root.clone()],
        &archive_path_of(&linked_root.join("etc/app.conf")),
    )
    .await;
    assert!(matches!(file, LiveFile::Text { size: 10, .. }), "{file:?}");
}

#[tokio::test]
async fn a_file_symlink_is_refused() {
    let (_dir, root, _path) = source().await;
    let outside = outside().await;
    let made = tokio::fs::symlink_file(outside.path().join("secret"), root.join("link")).await;
    if let Err(error) = &made
        && error.raw_os_error() == i32::try_from(ERROR_PRIVILEGE_NOT_HELD).ok()
    {
        return;
    }
    made.unwrap();
    tokio::fs::symlink_file("app.conf", root.join("etc/alias.conf"))
        .await
        .unwrap();

    assert_eq!(
        read(vec![root.clone()], &archive_path_of(&root.join("link"))).await,
        refused(LiveReadRefusal::NotInSources)
    );
    assert_eq!(
        read(
            vec![root.clone()],
            &archive_path_of(&root.join("etc/alias.conf"))
        )
        .await,
        refused(LiveReadRefusal::NotRegularFile)
    );
}

#[tokio::test]
async fn a_file_below_a_missing_directory_is_not_found() {
    let (_dir, root, _path) = source().await;
    let missing = archive_path_of(&root.join("etc/gone/app.conf"));
    assert_eq!(
        read(vec![root], &missing).await,
        refused(LiveReadRefusal::NotFound)
    );
}
