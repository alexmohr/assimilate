// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The volumes of this host, as Windows lists them.

use std::io;

use windows_sys::Win32::{
    Foundation::{ERROR_MORE_DATA, ERROR_NO_MORE_FILES, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW,
    },
};

use super::Volume;

/// Longer than any volume name, which is `\\?\Volume{<id>}\`.
const NAME_LEN: usize = 64;

/// A search for volumes, closed when dropped.
struct Search(HANDLE);

impl Drop for Search {
    fn drop(&mut self) {
        // SAFETY: the handle came from FindFirstVolumeW and is closed once.
        unsafe { FindVolumeClose(self.0) };
    }
}

/// Every volume and where it is mounted.
pub fn list() -> io::Result<Vec<Volume>> {
    let mut name = [0u16; NAME_LEN];
    // SAFETY: `name` is valid for the length passed.
    let handle = unsafe { FindFirstVolumeW(name.as_mut_ptr(), length(&name)?) };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let search = Search(handle);
    let mut volumes = Vec::new();
    loop {
        volumes.push(Volume {
            name: strings(&name).into_iter().next().unwrap_or_default(),
            mounts: mounts(&name)?,
        });
        name = [0; NAME_LEN];
        // SAFETY: the search is open, and `name` is valid for the length
        // passed.
        if unsafe { FindNextVolumeW(search.0, name.as_mut_ptr(), length(&name)?) } == 0 {
            let error = io::Error::last_os_error();
            return if is(&error, ERROR_NO_MORE_FILES) {
                Ok(volumes)
            } else {
                Err(error)
            };
        }
    }
}

/// Where the volume with the NUL-terminated `name` is mounted.
fn mounts(name: &[u16]) -> io::Result<Vec<String>> {
    let mut paths = vec![0u16; 512];
    loop {
        let mut needed = 0;
        // SAFETY: `name` ends with a NUL, `paths` is valid for the length
        // passed, and `needed` is a local written to only.
        let done = unsafe {
            GetVolumePathNamesForVolumeNameW(
                name.as_ptr(),
                paths.as_mut_ptr(),
                length(&paths)?,
                &raw mut needed,
            )
        };
        if done != 0 {
            return Ok(strings(&paths));
        }
        let error = io::Error::last_os_error();
        let needed = usize::try_from(needed).map_err(io::Error::other)?;
        if !is(&error, ERROR_MORE_DATA) || needed <= paths.len() {
            return Err(error);
        }
        paths = vec![0; needed];
    }
}

fn length(buffer: &[u16]) -> io::Result<u32> {
    u32::try_from(buffer.len()).map_err(io::Error::other)
}

fn is(error: &io::Error, code: u32) -> bool {
    error.raw_os_error() == i32::try_from(code).ok()
}

/// The NUL-terminated strings in `buffer`, up to the first empty one.
fn strings(buffer: &[u16]) -> Vec<String> {
    buffer
        .split(|&unit| unit == 0)
        .take_while(|string| !string.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}
