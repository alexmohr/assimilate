// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The Volume Shadow Copy service, through its COM interface
//! `IVssBackupComponents`.
//!
//! No crate binds that interface: Microsoft's own metadata, which `windows`
//! and `windows-sys` are made from, leaves it out. The layouts here follow
//! `vsbackup.h` and `vss.h` of the Windows SDK, with only the methods the
//! agent calls.
//!
//! The interface belongs to the thread that made it, so each [`Requester`]
//! has a thread of its own, which lives as long as the snapshots do. They are
//! of the kind Windows deletes by itself when the interface is released or
//! the process ends (`VSS_CTX_FILE_SHARE_BACKUP`), and taken without the
//! applications' help (writers), so they hold what was on disk.

use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt as _, OsStringExt as _},
    path::PathBuf,
    ptr::{self, NonNull},
    sync::mpsc,
    time::Duration,
};

use tokio::sync::oneshot;
use uuid::Uuid;
use windows_sys::{
    Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize},
    core::GUID,
};

use super::{
    Prepared, ShadowCopies, ShadowCopy,
    reason::{self, E_ACCESSDENIED, VSS_E_OBJECT_NOT_FOUND, VSS_E_SNAPSHOT_SET_IN_PROGRESS},
};

const VSS_CTX_FILE_SHARE_BACKUP: i32 = 0x10;
const VSS_CTX_ALL: i32 = -1;
const VSS_BT_COPY: i32 = 5;
const VSS_OBJECT_SNAPSHOT_SET: i32 = 2;
const VSS_S_ASYNC_FINISHED: u32 = 0x0004_230A;

/// How long Windows may take to take a snapshot set.
const TAKE_TIMEOUT: Duration = Duration::from_mins(5);

/// How often, and how long apart, a set is started again while another program
/// is taking one: Windows takes one at a time.
const START_TRIES: usize = 60;
const START_PAUSE: Duration = Duration::from_secs(5);

/// The snapshot provider to use: whichever Windows picks.
const ANY_PROVIDER: GUID = GUID::from_u128(0);

type Method = usize;

#[repr(C)]
struct Components {
    methods: *const ComponentsMethods,
}

/// `IVssBackupComponents`, up to the last method used.
#[repr(C)]
struct ComponentsMethods {
    _query_interface_and_add_ref: [Method; 2],
    release: unsafe extern "system" fn(*mut Components) -> u32,
    _writer_components: [Method; 2],
    initialize_for_backup: unsafe extern "system" fn(*mut Components, *const u16) -> i32,
    set_backup_state: unsafe extern "system" fn(*mut Components, bool, bool, i32, bool) -> i32,
    _restore_and_writers: [Method; 28],
    set_context: unsafe extern "system" fn(*mut Components, i32) -> i32,
    start_snapshot_set: unsafe extern "system" fn(*mut Components, *mut GUID) -> i32,
    add_to_snapshot_set:
        unsafe extern "system" fn(*mut Components, *const u16, GUID, *mut GUID) -> i32,
    do_snapshot_set: unsafe extern "system" fn(*mut Components, *mut *mut Async) -> i32,
    delete_snapshots:
        unsafe extern "system" fn(*mut Components, GUID, i32, i32, *mut i32, *mut GUID) -> i32,
    _import_and_break: [Method; 2],
    get_snapshot_properties:
        unsafe extern "system" fn(*mut Components, GUID, *mut Properties) -> i32,
    _query: Method,
    is_volume_supported:
        unsafe extern "system" fn(*mut Components, GUID, *const u16, *mut i32) -> i32,
}

#[repr(C)]
struct Async {
    methods: *const AsyncMethods,
}

/// `IVssAsync`.
#[repr(C)]
struct AsyncMethods {
    _query_interface_and_add_ref: [Method; 2],
    release: unsafe extern "system" fn(*mut Async) -> u32,
    cancel: unsafe extern "system" fn(*mut Async) -> i32,
    wait: unsafe extern "system" fn(*mut Async, u32) -> i32,
    query_status: unsafe extern "system" fn(*mut Async, *mut i32, *mut i32) -> i32,
}

/// `VSS_SNAPSHOT_PROP`.
#[repr(C)]
struct Properties {
    snapshot: GUID,
    set: GUID,
    count: i32,
    device: *mut u16,
    volume: *mut u16,
    originating_machine: *mut u16,
    service_machine: *mut u16,
    exposed_name: *mut u16,
    exposed_path: *mut u16,
    provider: GUID,
    attributes: i32,
    created: i64,
    status: i32,
}

#[link(name = "vssapi", kind = "raw-dylib")]
unsafe extern "system" {
    fn CreateVssBackupComponentsInternal(components: *mut *mut Components) -> i32;
    fn VssFreeSnapshotPropertiesInternal(properties: *mut Properties);
}

/// Why a call failed.
struct Failure {
    step: &'static str,
    code: u32,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&reason::describe(self.step, self.code))
    }
}

/// The code of a call, which is one of success unless its top bit is set.
fn check(step: &'static str, code: i32) -> Result<(), Failure> {
    let failure = Failure {
        step,
        code: code.cast_unsigned(),
    };
    if code < 0 { Err(failure) } else { Ok(()) }
}

/// COM on this thread, until dropped.
struct Apartment;

impl Apartment {
    fn enter() -> Result<Self, Failure> {
        // SAFETY: the reserved pointer is null, as required.
        let code = unsafe { CoInitializeEx(ptr::null(), COINIT_MULTITHREADED.cast_unsigned()) };
        check("CoInitializeEx", code)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: matches the successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() };
    }
}

/// An operation Windows carries on with by itself.
struct Pending(NonNull<Async>);

impl Pending {
    /// Waits for it to finish, and gives it up once it takes too long.
    fn finish(&self, step: &'static str) -> Result<(), String> {
        let this = self.0.as_ptr();
        let limit = u32::try_from(TAKE_TIMEOUT.as_millis()).unwrap_or(u32::MAX);
        let mut status = 0;
        // SAFETY: `this` is a live IVssAsync, whose first field points at its
        // methods; `status` is a local written to only, and the reserved
        // pointer may be null.
        unsafe {
            let methods = &*(*this).methods;
            check(step, (methods.wait)(this, limit)).map_err(|e| e.to_string())?;
            check(
                step,
                (methods.query_status)(this, &raw mut status, ptr::null_mut()),
            )
            .map_err(|e| e.to_string())?;
            check(step, status).map_err(|e| e.to_string())?;
            if status.cast_unsigned() == VSS_S_ASYNC_FINISHED {
                return Ok(());
            }
            (methods.cancel)(this);
        }
        Err(format!(
            "{step} did not finish within {} seconds",
            TAKE_TIMEOUT.as_secs()
        ))
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        let this = self.0.as_ptr();
        // SAFETY: `this` is a live IVssAsync, released once.
        unsafe { ((*(*this).methods).release)(this) };
    }
}

/// The interface, on the thread that made it.
struct Service {
    components: NonNull<Components>,
    /// The identifiers of the snapshots the set started will hold.
    added: Vec<GUID>,
    // Dropped last: the interface is released in it.
    _apartment: Apartment,
}

impl Service {
    fn connect(context: i32) -> Result<Self, Failure> {
        let apartment = Apartment::enter()?;
        let mut components = ptr::null_mut();
        // SAFETY: `components` is a local written to only.
        let code = unsafe { CreateVssBackupComponentsInternal(&raw mut components) };
        check("CreateVssBackupComponents", code)?;
        let service = Self {
            components: NonNull::new(components).ok_or(Failure {
                step: "CreateVssBackupComponents",
                code: E_ACCESSDENIED,
            })?,
            added: Vec::new(),
            _apartment: apartment,
        };
        let (this, methods) = service.parts();
        // SAFETY: `this` is a live IVssBackupComponents; a null document
        // starts a new backup.
        unsafe {
            check(
                "InitializeForBackup",
                (methods.initialize_for_backup)(this, ptr::null()),
            )?;
            check("SetContext", (methods.set_context)(this, context))?;
            check(
                "SetBackupState",
                (methods.set_backup_state)(this, false, false, VSS_BT_COPY, false),
            )?;
        }
        Ok(service)
    }

    fn parts(&self) -> (*mut Components, &ComponentsMethods) {
        let this = self.components.as_ptr();
        // SAFETY: `components` is a live interface, whose first field points
        // at its methods for as long as it lives.
        (this, unsafe { &*(*this).methods })
    }

    /// Starts a set of `volumes`; see [`ShadowCopies::prepare`].
    fn prepare(&mut self, volumes: Vec<String>) -> Result<Prepared, String> {
        let (this, methods) = self.parts();
        let mut set = GUID::from_u128(0);
        let mut tries = START_TRIES;
        loop {
            // SAFETY: `this` is live and `set` a local written to only.
            let code = unsafe { (methods.start_snapshot_set)(this, &raw mut set) };
            tries = tries.saturating_sub(1);
            if code.cast_unsigned() != VSS_E_SNAPSHOT_SET_IN_PROGRESS || tries == 0 {
                check("StartSnapshotSet", code).map_err(|e| e.to_string())?;
                break;
            }
            std::thread::sleep(START_PAUSE);
        }
        let mut added = Vec::new();
        let mut refused = Vec::new();
        for volume in volumes {
            match self.add(&volume) {
                Ok(snapshot) => added.push(snapshot),
                Err(e) => refused.push((volume, e.to_string())),
            }
        }
        self.added = added;
        Ok(Prepared {
            set: uuid(set),
            refused,
        })
    }

    /// Adds `volume` to the set that was started.
    fn add(&self, volume: &str) -> Result<GUID, Failure> {
        let (this, methods) = self.parts();
        let name: Vec<u16> = OsString::from(volume).encode_wide().chain([0]).collect();
        let mut supported = 0;
        let mut snapshot = GUID::from_u128(0);
        // SAFETY: `this` is live, `name` ends with a NUL and outlives the
        // calls, and the other two are locals written to only.
        unsafe {
            check(
                "IsVolumeSupported",
                (methods.is_volume_supported)(
                    this,
                    ANY_PROVIDER,
                    name.as_ptr(),
                    &raw mut supported,
                ),
            )?;
            if supported == 0 {
                return Err(Failure {
                    step: "IsVolumeSupported",
                    code: reason::VSS_E_VOLUME_NOT_SUPPORTED,
                });
            }
            check(
                "AddToSnapshotSet",
                (methods.add_to_snapshot_set)(this, name.as_ptr(), ANY_PROVIDER, &raw mut snapshot),
            )?;
        }
        Ok(snapshot)
    }

    /// Takes the set that was started; see [`ShadowCopies::take`].
    fn take(&self) -> Result<Vec<ShadowCopy>, String> {
        let (this, methods) = self.parts();
        let mut pending = ptr::null_mut();
        // SAFETY: `this` is live and `pending` a local written to only.
        let code = unsafe { (methods.do_snapshot_set)(this, &raw mut pending) };
        check("DoSnapshotSet", code).map_err(|e| e.to_string())?;
        let pending = NonNull::new(pending).ok_or("DoSnapshotSet returned nothing to wait for")?;
        Pending(pending).finish("DoSnapshotSet")?;
        self.added
            .iter()
            .map(|&snapshot| self.describe(snapshot).map_err(|e| e.to_string()))
            .collect()
    }

    /// Where the snapshot `snapshot` is, and what of.
    fn describe(&self, snapshot: GUID) -> Result<ShadowCopy, Failure> {
        let (this, methods) = self.parts();
        // SAFETY: an all-zero VSS_SNAPSHOT_PROP is a valid value.
        let mut properties: Properties = unsafe { std::mem::zeroed() };
        // SAFETY: `this` is live and `properties` a local; on success its
        // strings are NUL-terminated or null until they are freed.
        unsafe {
            check(
                "GetSnapshotProperties",
                (methods.get_snapshot_properties)(this, snapshot, &raw mut properties),
            )?;
            let copy = ShadowCopy {
                volume: string(properties.volume).to_string_lossy().into_owned(),
                root: root_of(string(properties.device)),
            };
            VssFreeSnapshotPropertiesInternal(&raw mut properties);
            Ok(copy)
        }
    }

    /// Deletes the set `set`; see [`ShadowCopies::delete`].
    fn delete(&mut self, set: Uuid) -> Result<(), String> {
        let (this, methods) = self.parts();
        let mut deleted = 0;
        let mut stuck = GUID::from_u128(0);
        // SAFETY: `this` is live, and the other two are locals written to
        // only.
        let code = unsafe {
            (methods.delete_snapshots)(
                this,
                GUID::from_u128(set.as_u128()),
                VSS_OBJECT_SNAPSHOT_SET,
                1,
                &raw mut deleted,
                &raw mut stuck,
            )
        };
        self.added.clear();
        if code.cast_unsigned() == VSS_E_OBJECT_NOT_FOUND {
            return Ok(());
        }
        check("DeleteSnapshots", code).map_err(|e| e.to_string())
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let (this, methods) = self.parts();
        // SAFETY: `this` is a live interface, released once. With it go the
        // snapshots it took.
        unsafe { (methods.release)(this) };
    }
}

fn uuid(id: GUID) -> Uuid {
    Uuid::from_fields(id.data1, id.data2, id.data3, &id.data4)
}

/// The string at `text`, empty for a null pointer.
///
/// # Safety
///
/// `text` is null or points at a NUL-terminated string.
unsafe fn string(text: *const u16) -> OsString {
    if text.is_null() {
        return OsString::new();
    }
    let mut len = 0;
    // SAFETY: every unit up to the NUL can be read, and the string ends there.
    unsafe {
        while *text.add(len) != 0 {
            len = len.saturating_add(1);
        }
        OsString::from_wide(std::slice::from_raw_parts(text, len))
    }
}

/// The root folder of the snapshot whose device is `device`: without the
/// separator at the end, the path would name the device itself.
fn root_of(mut device: OsString) -> PathBuf {
    device.push(r"\");
    PathBuf::from(device)
}

/// What the thread of a [`Requester`] is asked to do.
enum Command {
    Prepare(Vec<String>, oneshot::Sender<Result<Prepared, String>>),
    Take(oneshot::Sender<Result<Vec<ShadowCopy>, String>>),
    Delete(Uuid, oneshot::Sender<Result<(), String>>),
}

/// The thread that holds the interface. Dropped, it ends the thread, which
/// deletes the snapshots it took.
#[derive(Debug)]
pub struct Requester {
    commands: mpsc::Sender<Command>,
}

impl Requester {
    /// Connects to the service to take snapshots.
    ///
    /// # Errors
    ///
    /// Returns why it cannot, such as an account that may not.
    pub async fn open() -> Result<Self, String> {
        Self::connect(VSS_CTX_FILE_SHARE_BACKUP).await
    }

    /// Connects to the service to delete snapshots of any kind.
    ///
    /// # Errors
    ///
    /// Returns why it cannot, such as an account that may not.
    pub async fn open_for_leftovers() -> Result<Self, String> {
        Self::connect(VSS_CTX_ALL).await
    }

    async fn connect(context: i32) -> Result<Self, String> {
        let (commands, received) = mpsc::channel();
        let (connected, answer) = oneshot::channel();
        std::thread::Builder::new()
            .name("vss".to_owned())
            .spawn(move || serve(context, connected, &received))
            .map_err(|e| format!("could not start a thread: {e}"))?;
        answer.await.map_err(|_| gone())??;
        Ok(Self { commands })
    }

    /// Sends the command `make` makes, and waits for its answer.
    async fn ask<T>(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<T, String>>) -> Command,
    ) -> Result<T, String> {
        let (reply, answer) = oneshot::channel();
        self.commands.send(make(reply)).map_err(|_| gone())?;
        answer.await.map_err(|_| gone())?
    }
}

fn gone() -> String {
    "the thread that takes the snapshots ended".to_owned()
}

/// Connects, says so to `connected`, then does what `commands` asks for until
/// there is nobody left to ask.
fn serve(
    context: i32,
    connected: oneshot::Sender<Result<(), String>>,
    commands: &mpsc::Receiver<Command>,
) {
    let mut service = match Service::connect(context) {
        Ok(service) => service,
        Err(e) => {
            connected.send(Err(e.to_string())).ok();
            return;
        }
    };
    connected.send(Ok(())).ok();
    // Nobody waits for an answer once the run is cancelled.
    while let Ok(command) = commands.recv() {
        match command {
            Command::Prepare(volumes, reply) => drop(reply.send(service.prepare(volumes))),
            Command::Take(reply) => drop(reply.send(service.take())),
            Command::Delete(set, reply) => drop(reply.send(service.delete(set))),
        }
    }
}

impl ShadowCopies for Requester {
    async fn prepare(&mut self, volumes: Vec<String>) -> Result<Prepared, String> {
        self.ask(|reply| Command::Prepare(volumes, reply)).await
    }

    async fn take(&mut self) -> Result<Vec<ShadowCopy>, String> {
        self.ask(Command::Take).await
    }

    async fn delete(&mut self, set: Uuid) -> Result<(), String> {
        self.ask(|reply| Command::Delete(set, reply)).await
    }
}
