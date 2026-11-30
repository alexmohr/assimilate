// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Opening a file below a source on Windows, one name at a time.
//!
//! Win32 can only open a path from its start, so each name is opened with
//! the native `NtCreateFile` relative to a handle of the folder before it,
//! as `openat` does on Unix. The open does not follow a reparse point
//! (`FILE_OPEN_REPARSE_POINT`, plus `OBJ_DONT_REPARSE` where Windows knows
//! it), and the handle it returns is refused when it is one: a symbolic
//! link, a junction or any other reparse point. The walk holds the folder it
//! is in open, so renaming or replacing a folder on the way meanwhile cannot
//! lead it outside the source.

use std::{
    ffi::{OsStr, OsString},
    io,
    os::windows::{
        ffi::OsStrExt as _,
        fs::OpenOptionsExt as _,
        io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle},
    },
    path::{Path, PathBuf},
    ptr,
};

use shared::live_file::LiveReadRefusal;
use tokio::fs::File;
use windows_sys::{
    Wdk::{
        Foundation::OBJECT_ATTRIBUTES,
        Storage::FileSystem::{
            FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_REPARSE_POINT,
            FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_OPTIONS, NtCreateFile,
        },
    },
    Win32::{
        Foundation::{
            NTSTATUS, OBJ_DONT_REPARSE, OBJECT_ATTRIBUTE_FLAGS, RtlNtStatusToDosError,
            STATUS_FILE_IS_A_DIRECTORY, STATUS_INVALID_PARAMETER, STATUS_NOT_A_DIRECTORY,
            STATUS_REPARSE_POINT_ENCOUNTERED, STATUS_STOPPED_ON_SYMLINK, UNICODE_STRING,
        },
        Storage::FileSystem::{
            FILE_ACCESS_RIGHTS, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
            FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
            FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, FileAttributeTagInfo,
            GetFileInformationByHandleEx, SYNCHRONIZE,
        },
        System::IO::IO_STATUS_BLOCK,
    },
};

use super::Unopened;

/// Opens the regular file `names` lead to from the directory `root`,
/// without following a link or junction anywhere below `root`.
pub(super) async fn beneath(root: PathBuf, names: Vec<OsString>) -> Result<File, Unopened> {
    super::off_runtime(root, names, walk).await
}

fn walk(root: &Path, names: &[OsString]) -> Result<std::fs::File, Unopened> {
    let Some((name, dirs)) = names.split_last() else {
        return Err(Unopened::Refused(LiveReadRefusal::NotRegularFile));
    };
    let dir = dirs.iter().try_fold(open_root(root)?, |dir, name| {
        open_below(&dir, name, Kind::Directory)
    })?;
    open_below(&dir, name, Kind::File).map(std::fs::File::from)
}

/// Opens the source directory itself, following links in its own path.
fn open_root(root: &Path) -> Result<OwnedHandle, Unopened> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(root)?;
    if !file.metadata()?.is_dir() {
        return Err(io::Error::from(io::ErrorKind::NotADirectory).into());
    }
    Ok(OwnedHandle::from(file))
}

/// What a name on the way is opened as.
#[derive(Clone, Copy)]
enum Kind {
    /// A folder on the way, only to open the next name in.
    Directory,
    /// The file asked for, to be read.
    File,
}

impl Kind {
    fn access(self) -> FILE_ACCESS_RIGHTS {
        match self {
            Self::Directory => FILE_TRAVERSE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            Self::File => FILE_GENERIC_READ,
        }
    }

    fn options(self) -> NTCREATEFILE_CREATE_OPTIONS {
        let kind = match self {
            Self::Directory => FILE_DIRECTORY_FILE,
            Self::File => FILE_NON_DIRECTORY_FILE,
        };
        // Synchronous, as `std::fs::File` expects of the handle it reads.
        kind | FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT
    }
}

/// Opens `name` inside `dir`, refusing a reparse point.
fn open_below(dir: &OwnedHandle, name: &OsStr, kind: Kind) -> Result<OwnedHandle, Unopened> {
    // Windows before 10 1709 does not know `OBJ_DONT_REPARSE` and refuses
    // it as an invalid parameter. `FILE_OPEN_REPARSE_POINT` and the check
    // below refuse a reparse point without it.
    let handle = match nt_open(dir, name, kind, OBJ_DONT_REPARSE)? {
        Err(STATUS_INVALID_PARAMETER) => nt_open(dir, name, kind, 0)?,
        opened => opened,
    }
    .map_err(unopened)?;
    if attributes(&handle)? & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        Ok(handle)
    } else {
        Err(Unopened::ThroughLink)
    }
}

/// Opens the single name `name` relative to `dir`, as `kind` and without
/// following it should it be a reparse point.
fn nt_open(
    dir: &OwnedHandle,
    name: &OsStr,
    kind: Kind,
    flags: OBJECT_ATTRIBUTE_FLAGS,
) -> io::Result<Result<OwnedHandle, NTSTATUS>> {
    let mut wide: Vec<u16> = name.encode_wide().collect();
    let length = u16::try_from(wide.len().saturating_mul(2))
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidFilename))?;
    let object_name = UNICODE_STRING {
        Length: length,
        MaximumLength: length,
        Buffer: wide.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of_u32::<OBJECT_ATTRIBUTES>()?,
        RootDirectory: dir.as_raw_handle(),
        ObjectName: &raw const object_name,
        Attributes: flags,
        ..OBJECT_ATTRIBUTES::default()
    };
    let mut handle = ptr::null_mut();
    let mut status_block = IO_STATUS_BLOCK::default();
    // SAFETY: every pointer passed is valid for the whole call: `handle` and
    // `status_block` are locals written to only, `attributes` names
    // `object_name`, whose buffer `wide` holds exactly `length` bytes and
    // outlives the call, and `dir` is a live handle borrowed for it. The
    // allocation size and extended attributes are optional and passed as
    // null with a length of 0.
    let status = unsafe {
        NtCreateFile(
            &raw mut handle,
            kind.access(),
            &raw const attributes,
            &raw mut status_block,
            ptr::null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            kind.options(),
            ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Ok(Err(status));
    }
    // SAFETY: `NtCreateFile` succeeded, so `handle` is a new handle that
    // nothing else owns or closes.
    Ok(Ok(unsafe { OwnedHandle::from_raw_handle(handle) }))
}

/// The attributes of the file or folder `handle` refers to.
fn attributes(handle: &OwnedHandle) -> io::Result<u32> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: `handle` is a live handle, and `info` is a local
    // `FILE_ATTRIBUTE_TAG_INFO` of exactly the size passed, which is what
    // `FileAttributeTagInfo` writes.
    let done = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of_u32::<FILE_ATTRIBUTE_TAG_INFO>()?,
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.FileAttributes)
}

fn size_of_u32<T>() -> io::Result<u32> {
    u32::try_from(size_of::<T>()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// Why opening one name on the way failed. A name on the way that is not a
/// directory, or a file asked for that is one (a junction included), is
/// sorted out like a link: `through_link` tells which it is.
fn unopened(status: NTSTATUS) -> Unopened {
    match status {
        STATUS_NOT_A_DIRECTORY
        | STATUS_FILE_IS_A_DIRECTORY
        | STATUS_REPARSE_POINT_ENCOUNTERED
        | STATUS_STOPPED_ON_SYMLINK => Unopened::ThroughLink,
        other => {
            // SAFETY: a plain lookup from one status code to another; no
            // pointer is involved.
            let code = unsafe { RtlNtStatusToDosError(other) };
            i32::try_from(code)
                .map_or_else(
                    |_| io::Error::other("unknown status"),
                    io::Error::from_raw_os_error,
                )
                .into()
        }
    }
}
