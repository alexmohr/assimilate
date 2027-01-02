// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Setting append-only up on a stand-in repository host that behaves the way
//! sshd does where it matters: a key is accepted only while its line is in
//! `~/.ssh/authorized_keys`, and a key forced to a command gets that command
//! instead of the SFTP subsystem. The order of the setup steps is what keeps
//! the server from locking itself out, so it is tested against a host that can
//! actually lock it out.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use russh::{
    Channel, ChannelId,
    server::{Auth, ChannelOpenHandle, Handler, Msg, Server, Session},
};
use russh_sftp::protocol::{
    Attrs, Data, FileAttributes, Handle, Name, OpenFlags, SftpHandle, Status, StatusCode, Version,
};
use shared::{
    provider::RemoteBorg,
    time::{Timestamp, seconds},
};
use ssh_key::PublicKey;
use tokio::net::TcpListener;

use super::{
    TEST_KEY_DIR,
    append_only::{Access, BACKUP_COPY, KeysEdit, Login, SetupError, check, disable, enable, undo},
    authorized_keys::{self, MAINTENANCE_COMMENT, Restriction},
    keys, ssh2_keys,
};

const AUTHORIZED_KEYS: &str = ".ssh/authorized_keys";
const PASSWORD: &str = "s3cret";

/// What the stand-in host holds: its files, as sshd's user would see them.
#[derive(Default)]
struct HostState {
    files: HashMap<String, Vec<u8>>,
    /// How many times a key that sshd accepted was then given the SFTP
    /// subsystem, and how many times it was refused it.
    sftp_granted: usize,
    sftp_refused: usize,
    /// Directories that exist, so making one again fails as it does on sshd.
    dirs: HashSet<String>,
    /// Files whose latest open was for writing.
    open_for_writing: HashSet<String>,
    /// The commands run over `exec`, answered with success.
    commands: Vec<String>,
    /// The commands [`StuckCommands::Hang`] keeps running.
    hanging: Vec<(russh::server::Handle, ChannelId)>,
    /// When a file was last modified, for the files [`Fixture::put`] added.
    mtimes: HashMap<String, u32>,
    faults: Faults,
}

/// Marks a command whose exit status the host does not report.
pub(crate) struct Unreported;

/// What the host makes of certificates.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CertificateSupport {
    #[default]
    Full,
    /// It knows none, like Dropbear.
    Missing,
    /// It runs what the client asks for, whatever the certificate says.
    CommandIgnored,
    /// It lets the agents' key in although the file does not hold it.
    KeyAcceptedToo,
}

/// What the host's clock shows.
#[derive(Clone, Copy)]
pub(crate) enum Clock {
    /// This many seconds more than the server's.
    Ahead(i64),
    /// Nothing: files carry no time.
    Hidden,
}

impl Default for Clock {
    fn default() -> Self {
        Self::Ahead(0)
    }
}

impl Clock {
    fn now(self) -> Option<Timestamp> {
        match self {
            Self::Ahead(by) => Some(Timestamp::now().saturating_add(seconds(by))),
            Self::Hidden => None,
        }
    }
}

/// How a command on the host does not end.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum StuckCommands {
    /// It runs until [`Fixture::finish_commands`].
    Hang,
    /// The host stops answering anything once it starts.
    FreezeHost,
}

/// Ways the host misbehaves on purpose, set per test.
#[derive(Default)]
pub(crate) struct Faults {
    /// A path whose `stat` is denied rather than answered.
    pub(crate) deny_stat: Option<String>,
    /// A path the host does not support removing.
    pub(crate) deny_removal: Option<String>,
    /// A directory whose listing is denied.
    pub(crate) deny_listing: Option<String>,
    /// The status every command exits with: 0, success, unless set.
    pub(crate) exit_status: u32,
    /// Commands end without the host reporting how they went.
    pub(crate) exit_unreported: Option<Unreported>,
    /// What a command that starts does instead of ending.
    pub(crate) stuck_commands: Option<StuckCommands>,
    /// A path whose writes fail once this many have succeeded.
    pub(crate) fail_writes_to: Option<(String, usize)>,
    /// A path whose closes fail after it was opened for writing.
    pub(crate) fail_closes_of: Option<String>,
    writes_seen: HashMap<String, usize>,
    /// The agents' key is refused while the file holds it this way.
    pub(crate) refuse_backup_when: Option<Restriction>,
    /// A password login is accepted but gets no SFTP.
    pub(crate) password_without_sftp: bool,
    /// A write is acknowledged but not kept, as a full disk or a misbehaving
    /// host might.
    pub(crate) drop_writes: bool,
    /// The same, for the one write to `authorized_keys` with this index (the
    /// first is 0): later writes are kept again.
    pub(crate) drop_keys_write: Option<usize>,
    /// The host has no SFTP, only commands.
    pub(crate) without_sftp: bool,
    /// A path that is a symbolic link.
    pub(crate) symlink: Option<String>,
    /// A file whose reads fail.
    pub(crate) fail_reads_of: Option<String>,
    /// A file whose opening has another file appear with it, as if someone
    /// else wrote to the host at that moment.
    pub(crate) appears_with: Option<(String, String)>,
    /// What the host makes of certificates.
    pub(crate) certificates: CertificateSupport,
    pub(crate) clock: Clock,
}

type Shared = Arc<Mutex<HostState>>;

/// Sets one of the [`Faults`] on a host.
type Fault = fn(&mut Faults);

impl HostState {
    fn authorized_keys(&self) -> String {
        self.files
            .get(AUTHORIZED_KEYS)
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
            .unwrap_or_default()
    }

    /// Whether no files were [`Fixture::put`] on the host. It then answers
    /// for any directory as if that were there and a borg repository.
    fn unspecified(&self) -> bool {
        self.mtimes.is_empty()
    }

    /// The files and directories right under `dir`.
    fn entries_of(&self, dir: &str) -> Vec<russh_sftp::protocol::File> {
        let mut entries = HashMap::new();
        for (path, bytes) in &self.files {
            let Some(rest) = path
                .strip_prefix(dir)
                .and_then(|rest| rest.strip_prefix('/'))
            else {
                continue;
            };
            let (name, attrs) = match rest.split_once('/') {
                Some((name, _)) => (name, FileAttributes::dummy()),
                None => (
                    rest,
                    FileAttributes {
                        size: u64::try_from(bytes.len()).ok(),
                        mtime: Some(self.mtimes.get(path).copied().unwrap_or(1)),
                        ..FileAttributes::default()
                    },
                ),
            };
            entries.insert(name.to_owned(), attrs);
        }
        entries
            .into_iter()
            .map(|(name, attrs)| russh_sftp::protocol::File::new(name, attrs))
            .collect()
    }
}

struct Connection {
    state: Shared,
    sessions: HashMap<ChannelId, Channel<Msg>>,
    /// Whether this connection may open a shell or SFTP: not for a key forced
    /// to a command.
    full_access: bool,
    /// Whether every command is answered as the forced one.
    forced_command: bool,
    /// Keys the host never accepts, to stand in for one it ignores.
    refused_keys: Arc<Vec<PublicKey>>,
    /// The key the agents use, for the faults that single it out.
    backup: PublicKey,
}

impl Handler for Connection {
    type Error = russh::Error;

    fn auth_password(
        &mut self,
        _user: &str,
        password: &str,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        let accepted = password == PASSWORD;
        let sftp = !self
            .state
            .lock()
            .expect("state")
            .faults
            .password_without_sftp;
        self.full_access = accepted && sftp;
        std::future::ready(Ok(if accepted {
            Auth::Accept
        } else {
            Auth::reject()
        }))
    }

    fn auth_publickey(
        &mut self,
        _user: &str,
        public_key: russh::server::VerifiedPublicKey<'_>,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        let Ok(key) =
            PublicKey::from_openssh(&public_key.public_key.to_openssh().unwrap_or_default())
        else {
            return std::future::ready(Ok(Auth::reject()));
        };
        if self
            .refused_keys
            .iter()
            .any(|k| k.key_data() == key.key_data())
        {
            return std::future::ready(Ok(Auth::reject()));
        }
        let (text, refuse_when) = {
            let state = self.state.lock().expect("state");
            (
                state.authorized_keys(),
                state.faults.refuse_backup_when.clone(),
            )
        };
        let restriction = authorized_keys::restriction_of(&text, &key);
        if key.key_data() == self.backup.key_data() && refuse_when.as_ref() == Some(&restriction) {
            return std::future::ready(Ok(Auth::reject()));
        }
        let auth = match restriction {
            Restriction::Absent if self.keeps_accepting(&key) => Auth::Accept,
            Restriction::Absent => Auth::reject(),
            Restriction::Unrestricted => {
                self.full_access = true;
                Auth::Accept
            }
            Restriction::AppendOnly | Restriction::Other => {
                self.full_access = false;
                Auth::Accept
            }
        };
        std::future::ready(Ok(auth))
    }

    fn auth_openssh_certificate(
        &mut self,
        user: &str,
        certificate: &ssh_key::Certificate,
    ) -> impl Future<Output = Result<Auth, Self::Error>> + Send {
        let state = self.state.lock().expect("state");
        let now = state.faults.clock.now().unwrap_or_else(Timestamp::now);
        let now = u64::try_from(now.unix_secs()).expect("after 1970");
        let authority = PublicKey::from(certificate.signature_key().clone());
        let accepted = state.faults.certificates != CertificateSupport::Missing
            && authorized_keys::trusts_ca(&state.authorized_keys(), &authority)
            && certificate.valid_principals().iter().any(|p| p == user)
            && certificate
                .validate_at(now, &[authority.fingerprint(ssh_key::HashAlg::Sha256)])
                .is_ok();
        self.forced_command = state.faults.certificates != CertificateSupport::CommandIgnored;
        self.full_access = !self.forced_command;
        std::future::ready(Ok(if accepted {
            Auth::Accept
        } else {
            Auth::reject()
        }))
    }

    keep_offered_channels!();

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let frozen = self.state.lock().expect("state").faults.stuck_commands
            == Some(StuckCommands::FreezeHost);
        if frozen {
            std::future::pending::<()>().await;
        }
        self.exec(channel, data, session)
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let granted = {
            let mut state = self.state.lock().expect("state");
            let granted = self.full_access && !state.faults.without_sftp;
            if granted {
                state.sftp_granted = state.sftp_granted.saturating_add(1);
            } else {
                state.sftp_refused = state.sftp_refused.saturating_add(1);
            }
            granted
        };
        if !granted {
            // sshd runs the forced command instead; there is no SFTP.
            return session.channel_failure(channel);
        }
        if let Some(sftp) = self.sessions.remove(&channel) {
            session.channel_success(channel)?;
            russh_sftp::server::run(
                sftp.into_stream(),
                Files {
                    state: Arc::clone(&self.state),
                    listed: HashSet::new(),
                },
            )
            .await;
        }
        Ok(())
    }
}

impl Connection {
    /// Whether the host lets the agents' key `key` in without a line for it.
    fn keeps_accepting(&self, key: &PublicKey) -> bool {
        let state = self.state.lock().expect("state");
        key.key_data() == self.backup.key_data()
            && state.faults.certificates == CertificateSupport::KeyAcceptedToo
    }

    /// Runs a command the way a shell login would: recorded, and answered with
    /// success, but not for a key forced to a command.
    fn exec(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), russh::Error> {
        if self.forced_command {
            session.channel_success(channel)?;
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            return session.close(channel);
        }
        if !self.full_access {
            return session.channel_failure(channel);
        }
        let (exit_status, reported) = {
            let mut state = self.state.lock().expect("state");
            state
                .commands
                .push(String::from_utf8_lossy(data).into_owned());
            if state.faults.stuck_commands == Some(StuckCommands::Hang) {
                state.hanging.push((session.handle(), channel));
                return session.channel_success(channel);
            }
            (
                state.faults.exit_status,
                state.faults.exit_unreported.is_none(),
            )
        };
        session.channel_success(channel)?;
        if let Some(text) = data.strip_prefix(b"echo ") {
            session.data(channel, text.to_vec())?;
        }
        if reported {
            session.exit_status_request(channel, exit_status)?;
        }
        session.eof(channel)?;
        session.close(channel)
    }
}

/// The stand-in host's files over SFTP.
struct Files {
    state: Shared,
    /// Directories whose single page of entries was already handed out.
    listed: HashSet<String>,
}

fn status(id: u32, code: StatusCode) -> Status {
    Status {
        id,
        status_code: code,
        error_message: format!("{code:?}"),
        language_tag: "en-US".to_owned(),
    }
}

impl russh_sftp::server::Handler for Files {
    sftp_handler_basics!();

    fn realpath(
        &mut self,
        id: u32,
        path: String,
    ) -> impl Future<Output = Result<Name, Self::Error>> + Send {
        std::future::ready(Ok(Name {
            id,
            files: vec![russh_sftp::protocol::File::dummy(path)],
        }))
    }

    fn open(
        &mut self,
        id: u32,
        filename: String,
        flags: OpenFlags,
        _attrs: FileAttributes,
    ) -> impl Future<Output = Result<Handle, Self::Error>> + Send {
        let mut state = self.state.lock().expect("state");
        if flags.contains(OpenFlags::WRITE) {
            state.open_for_writing.insert(filename.clone());
        } else {
            state.open_for_writing.remove(&filename);
        }
        if let Some((_, other)) = state
            .faults
            .appears_with
            .take_if(|(opened, _)| *opened == filename)
        {
            state.files.insert(other, b"new".to_vec());
        }
        if state.unspecified() && filename.ends_with("/config") {
            state
                .files
                .insert(filename.clone(), b"[repository]\n".to_vec());
        }
        let exists = state.files.contains_key(&filename);
        let result = if !exists && !flags.contains(OpenFlags::CREATE) {
            Err(StatusCode::NoSuchFile)
        } else {
            if !exists || flags.contains(OpenFlags::TRUNCATE) {
                state.files.insert(filename.clone(), Vec::new());
            }
            Ok(Handle {
                id,
                handle: SftpHandle::from(filename),
            })
        };
        std::future::ready(result)
    }

    fn close(
        &mut self,
        id: u32,
        handle: SftpHandle,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let handle = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let state = self.state.lock().expect("state");
        let code = if state.faults.fail_closes_of.as_ref() == Some(&handle)
            && state.open_for_writing.contains(&handle)
        {
            StatusCode::Failure
        } else {
            StatusCode::Ok
        };
        std::future::ready(Ok(status(id, code)))
    }

    fn read(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        len: u32,
    ) -> impl Future<Output = Result<Data, Self::Error>> + Send {
        let handle = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let state = self.state.lock().expect("state");
        if state.faults.fail_reads_of.as_ref() == Some(&handle) {
            return std::future::ready(Err(StatusCode::Failure));
        }
        let bytes = state.files.get(&handle).map_or(&[][..], Vec::as_slice);
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let end = start
            .saturating_add(usize::try_from(len).unwrap_or(usize::MAX))
            .min(bytes.len());
        let result = match bytes.get(start..end) {
            Some(chunk) if !chunk.is_empty() => Ok(Data {
                id,
                data: chunk.to_vec(),
            }),
            _ => Err(StatusCode::Eof),
        };
        std::future::ready(result)
    }

    fn write(
        &mut self,
        id: u32,
        handle: SftpHandle,
        offset: u64,
        data: Vec<u8>,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let handle = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let mut state = self.state.lock().expect("state");
        if state.faults.drop_writes {
            return std::future::ready(Ok(status(id, StatusCode::Ok)));
        }
        if let Some(dropped) = state.faults.drop_keys_write
            && handle == AUTHORIZED_KEYS
        {
            let seen = state.faults.writes_seen.entry(handle.clone()).or_default();
            let this = *seen;
            *seen = seen.saturating_add(1);
            if this == dropped {
                return std::future::ready(Ok(status(id, StatusCode::Ok)));
            }
        }
        if let Some((path, allowed)) = state.faults.fail_writes_to.clone()
            && path == handle
        {
            let seen = state.faults.writes_seen.entry(handle.clone()).or_default();
            if *seen >= allowed {
                return std::future::ready(Ok(status(id, StatusCode::Failure)));
            }
            *seen = seen.saturating_add(1);
        }
        let file = state.files.entry(handle).or_default();
        // As on a real host, a write replaces only the bytes it covers: what
        // lies beyond them stays, unless opening the file truncated it (see
        // `open`). That is what tells `create` from a plain write.
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let end = start.saturating_add(data.len());
        if file.len() < end {
            file.resize(end, 0);
        }
        if let Some(target) = file.get_mut(start..end) {
            target.copy_from_slice(&data);
        }
        std::future::ready(Ok(status(id, StatusCode::Ok)))
    }

    fn stat(
        &mut self,
        id: u32,
        path: String,
    ) -> impl Future<Output = Result<Attrs, Self::Error>> + Send {
        let state = self.state.lock().expect("state");
        if state.faults.deny_stat.as_deref() == Some(path.as_str()) {
            return std::future::ready(Err(StatusCode::PermissionDenied));
        }
        let now = state
            .faults
            .clock
            .now()
            .map(|now| u32::try_from(now.unix_secs()).expect("before 2106"));
        let exists = state.files.contains_key(&path);
        let is_dir =
            !state.entries_of(&path).is_empty() || (state.unspecified() && path.ends_with("/data"));
        drop(state);
        std::future::ready(if is_dir {
            Ok(Attrs {
                id,
                attrs: FileAttributes::dummy(),
            })
        } else if exists {
            Ok(Attrs {
                id,
                attrs: FileAttributes {
                    mtime: now,
                    ..FileAttributes::default()
                },
            })
        } else {
            Err(StatusCode::NoSuchFile)
        })
    }

    fn remove(
        &mut self,
        id: u32,
        path: String,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let mut state = self.state.lock().expect("state");
        if state.faults.deny_removal.as_ref() == Some(&path) {
            return std::future::ready(Err(russh_sftp::server::Handler::unimplemented(self)));
        }
        let removed = state.files.remove(&path);
        let code = removed.map_or(StatusCode::NoSuchFile, |_| StatusCode::Ok);
        std::future::ready(Ok(status(id, code)))
    }

    fn lstat(
        &mut self,
        id: u32,
        path: String,
    ) -> impl Future<Output = Result<Attrs, Self::Error>> + Send {
        let is_link = self.state.lock().expect("state").faults.symlink.as_ref() == Some(&path);
        let stat = self.stat(id, path);
        async move {
            if is_link {
                let attrs = FileAttributes {
                    permissions: Some(0o120_777),
                    ..FileAttributes::default()
                };
                return Ok(Attrs { id, attrs });
            }
            stat.await
        }
    }

    fn opendir(
        &mut self,
        id: u32,
        path: String,
    ) -> impl Future<Output = Result<Handle, Self::Error>> + Send {
        let state = self.state.lock().expect("state");
        let denied = state.faults.deny_listing.as_deref() == Some(path.as_str());
        self.listed.remove(&path);
        let gone = !state.unspecified() && state.entries_of(&path).is_empty();
        drop(state);
        std::future::ready(if denied {
            Err(StatusCode::PermissionDenied)
        } else if gone {
            Err(StatusCode::NoSuchFile)
        } else {
            Ok(Handle {
                id,
                handle: SftpHandle::from(path),
            })
        })
    }

    fn readdir(
        &mut self,
        id: u32,
        handle: SftpHandle,
    ) -> impl Future<Output = Result<Name, Self::Error>> + Send {
        let handle = String::from_utf8_lossy(handle.as_bytes()).into_owned();
        let entries = self.state.lock().expect("state").entries_of(&handle);
        // Handed out once, then the end. A directory without files holds one
        // entry.
        std::future::ready(if self.listed.insert(handle) {
            Ok(Name {
                id,
                files: if entries.is_empty() {
                    vec![russh_sftp::protocol::File::dummy("repo")]
                } else {
                    entries
                },
            })
        } else {
            Err(StatusCode::Eof)
        })
    }

    fn mkdir(
        &mut self,
        id: u32,
        path: String,
        _attrs: FileAttributes,
    ) -> impl Future<Output = Result<Status, Self::Error>> + Send {
        let created = self.state.lock().expect("state").dirs.insert(path);
        std::future::ready(if created {
            Ok(status(id, StatusCode::Ok))
        } else {
            Err(StatusCode::Failure)
        })
    }
}

struct StandIn {
    state: Shared,
    refused_keys: Arc<Vec<PublicKey>>,
    backup: PublicKey,
}

impl Server for StandIn {
    type Handler = Connection;

    fn new_client(&mut self, _peer: Option<std::net::SocketAddr>) -> Connection {
        Connection {
            state: Arc::clone(&self.state),
            sessions: HashMap::new(),
            full_access: false,
            forced_command: false,
            refused_keys: Arc::clone(&self.refused_keys),
            backup: self.backup.clone(),
        }
    }
}

/// A stand-in host, the server's key directory, and what the host holds.
pub(crate) struct Fixture {
    pub(crate) port: u16,
    state: Shared,
    keys: tempfile::TempDir,
    backup: PublicKey,
}

pub(crate) struct HostOptions {
    /// What `authorized_keys` holds before anything is set up.
    pub(crate) authorized_keys: String,
    /// Whether the server's own key is in `authorized_keys` to begin with. A
    /// host that does not have it refuses the key until it is added.
    pub(crate) server_key_authorized: bool,
    /// Whether the host ignores the maintenance key.
    pub(crate) ignore_maintenance_key: bool,
    /// Whether the login has no `~/.ssh/authorized_keys` at all yet.
    pub(crate) no_authorized_keys: bool,
}

impl Default for HostOptions {
    fn default() -> Self {
        Self {
            authorized_keys: String::new(),
            server_key_authorized: true,
            ignore_maintenance_key: false,
            no_authorized_keys: false,
        }
    }
}

impl Fixture {
    /// Starts the host. The server's own key is in `authorized_keys` unless
    /// `options.authorized_keys` already has it.
    pub(crate) async fn start(options: HostOptions) -> Self {
        let keys = tempfile::tempdir().expect("key dir");
        let backup_private = crate::test_support::generate_ed25519_key();
        let mut backup = backup_private.public_key().clone();
        backup.set_comment("assimilate-server");
        tokio::fs::write(
            keys.path().join("id_ed25519"),
            backup_private
                .to_openssh(ssh_key::LineEnding::LF)
                .expect("encode"),
        )
        .await
        .expect("write key");
        tokio::fs::write(
            keys.path().join("id_ed25519.pub"),
            format!("{}\n", backup.to_openssh().expect("encode")),
        )
        .await
        .expect("write public key");

        let mut refused = Vec::new();
        if options.ignore_maintenance_key {
            let maintenance = TEST_KEY_DIR
                .scope(keys.path().to_owned(), keys::ensure_maintenance_key())
                .await
                .expect("maintenance key");
            refused.push(maintenance.public_key().clone());
        }

        let state = Shared::default();
        let text = if options.authorized_keys.is_empty() {
            if options.server_key_authorized {
                format!("{}\n", backup.to_openssh().expect("encode"))
            } else {
                String::new()
            }
        } else {
            options
                .authorized_keys
                .replace("{backup}", &backup.to_openssh().expect("encode"))
        };
        {
            let mut held = state.lock().expect("state");
            if !options.no_authorized_keys {
                held.files
                    .insert(AUTHORIZED_KEYS.to_owned(), text.into_bytes());
                held.dirs.insert(".ssh".to_owned());
            }
        }

        let host_key = crate::test_support::generate_test_key();
        let public = host_key.public_key().to_openssh().expect("encode host key");
        let config = Arc::new(russh::server::Config {
            keys: vec![host_key],
            auth_rejection_time: std::time::Duration::from_millis(1),
            auth_rejection_time_initial: Some(std::time::Duration::from_millis(1)),
            ..Default::default()
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("address").port();
        super::host_keys::remember("127.0.0.1", port, &public);
        let mut server = StandIn {
            state: Arc::clone(&state),
            refused_keys: Arc::new(refused),
            backup: backup.clone(),
        };
        tokio::spawn(async move {
            let _ = server.run_on_socket(config, &listener).await;
        });
        Self {
            port,
            state,
            keys,
            backup,
        }
    }

    pub(crate) fn login(&self) -> Login<'static> {
        Login {
            host: "127.0.0.1",
            user: "borg",
            port: self.port,
            host_key: None,
            remote_borg: None,
        }
    }

    /// Makes the host misbehave from now on.
    pub(crate) fn fault(&self, set: impl FnOnce(&mut Faults)) {
        set(&mut self.state.lock().expect("state").faults);
    }

    pub(crate) fn key_dir(&self) -> PathBuf {
        self.keys.path().to_owned()
    }

    pub(crate) fn authorized_keys(&self) -> String {
        self.state.lock().expect("state").authorized_keys()
    }

    /// How many writes to `authorized_keys` were counted since
    /// `drop_keys_write` was set.
    pub(crate) fn keys_writes(&self) -> usize {
        let state = self.state.lock().expect("state");
        state
            .faults
            .writes_seen
            .get(AUTHORIZED_KEYS)
            .copied()
            .unwrap_or(0)
    }

    /// Ends the commands that [`StuckCommands::Hang`] kept running, with success.
    pub(crate) async fn finish_commands(&self) {
        let hanging = std::mem::take(&mut self.state.lock().expect("state").hanging);
        for (session, channel) in hanging {
            session
                .exit_status_request(channel, 0)
                .await
                .expect("exit status");
            session.eof(channel).await.expect("eof");
            session.close(channel).await.expect("close");
        }
    }

    /// The commands run on the host over `exec`.
    pub(crate) fn commands(&self) -> Vec<String> {
        self.state.lock().expect("state").commands.clone()
    }

    fn file(&self, path: &str) -> Option<String> {
        self.state
            .lock()
            .expect("state")
            .files
            .get(path)
            .map(|b| String::from_utf8_lossy(b).into_owned())
    }

    /// Puts a file on the host, as modified at `mtime`.
    pub(crate) fn put(&self, path: &str, bytes: Vec<u8>, mtime: u32) {
        let mut state = self.state.lock().expect("state");
        state.files.insert(path.to_owned(), bytes);
        state.mtimes.insert(path.to_owned(), mtime);
    }

    /// Takes a file off the host.
    pub(crate) fn remove(&self, path: &str) {
        self.state.lock().expect("state").files.remove(path);
    }

    fn sftp_refused(&self) -> usize {
        self.state.lock().expect("state").sftp_refused
    }

    pub(crate) fn set_authorized_keys(&self, text: &str) {
        self.state
            .lock()
            .expect("state")
            .files
            .insert(AUTHORIZED_KEYS.to_owned(), text.as_bytes().to_vec());
    }

    fn set_authorized_keys_bytes(&self, bytes: &[u8]) {
        let mut state = self.state.lock().expect("state");
        state
            .files
            .insert(AUTHORIZED_KEYS.to_owned(), bytes.to_vec());
    }

    fn bytes(&self, path: &str) -> Vec<u8> {
        let state = self.state.lock().expect("state");
        state.files.get(path).cloned().unwrap_or_default()
    }

    async fn maintenance(&self) -> PublicKey {
        TEST_KEY_DIR
            .scope(self.key_dir(), keys::ensure_maintenance_key())
            .await
            .expect("maintenance key")
            .public_key()
            .clone()
    }

    /// Runs `future` with the server's key directory pointing at this fixture.
    pub(crate) async fn scoped<T>(&self, future: impl Future<Output = T>) -> T {
        TEST_KEY_DIR.scope(self.key_dir(), future).await
    }

    /// Restricts the server's key on this host to the repositories `repos`,
    /// logging in with that key.
    async fn enable_with_server_key(&self, repos: &[&str]) -> Result<KeysEdit, SetupError> {
        self.scoped(enable(self.login(), &paths(repos), Access::ServerKey))
            .await
    }
}

fn paths(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

fn lines_with(text: &str, needle: &str) -> usize {
    text.lines().filter(|l| l.contains(needle)).count()
}

#[tokio::test]
async fn turning_it_on_restricts_the_servers_key_and_lets_the_maintenance_key_in() {
    let host = Fixture::start(HostOptions::default()).await;

    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");

    let text = host.authorized_keys();
    let maintenance = host.maintenance().await;
    assert_eq!(
        authorized_keys::restriction_of(&text, &host.backup),
        Restriction::AppendOnly
    );
    assert_eq!(
        authorized_keys::restriction_of(&text, &maintenance),
        Restriction::Unrestricted,
        "the maintenance key keeps full access"
    );
    assert!(
        text.contains("--restrict-to-repository '/srv/borg/a'"),
        "{text}"
    );
    assert_eq!(lines_with(&text, MAINTENANCE_COMMENT), 1);
    assert_eq!(text.lines().count(), 2, "{text}");
}

#[tokio::test]
async fn the_file_as_it_was_is_kept_once_and_other_keys_survive() {
    let original = "# deploy keys\ncommand=\"/bin/true\",restrict ssh-ed25519 \
                    AAAAC3NzaC1lZDI1NTE5AAAAIOtherKeyOtherKeyOtherKeyOtherKeyOtherKeyOtherKey0 \
                    alice@laptop\n{backup}\n";
    let host = Fixture::start(HostOptions {
        authorized_keys: original.to_owned(),
        ..HostOptions::default()
    })
    .await;
    let before = host.authorized_keys();

    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");

    let text = host.authorized_keys();
    assert!(
        text.starts_with("# deploy keys\ncommand=\"/bin/true\",restrict ssh-ed25519 "),
        "{text}"
    );
    assert!(text.contains("alice@laptop"));
    assert_eq!(
        host.file(BACKUP_COPY),
        Some(before.clone()),
        "the first state is kept"
    );

    // A second run does not replace the copy with the first run's result.
    host.enable_with_server_key(&["/srv/borg/a", "/srv/borg/b"])
        .await
        .expect("reapply");
    assert_eq!(host.file(BACKUP_COPY), Some(before));
}

#[tokio::test]
async fn a_new_repository_is_let_in_through_the_maintenance_key() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    // The server's own key is restricted now, so only the maintenance key can
    // edit the file: this is what lets a second repository be added.
    host.enable_with_server_key(&["/srv/borg/a", "/srv/borg/b"])
        .await
        .expect("reapply through the maintenance key");
    let text = host.authorized_keys();
    assert!(
        text.contains("'/srv/borg/a'") && text.contains("'/srv/borg/b'"),
        "{text}"
    );
    assert_eq!(text.lines().count(), 2, "{text}");
}

#[tokio::test]
async fn a_host_that_ignores_the_maintenance_key_is_left_as_it_was() {
    let host = Fixture::start(HostOptions {
        ignore_maintenance_key: true,
        ..HostOptions::default()
    })
    .await;
    let before = host.authorized_keys();

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(
        matches!(result, Err(SetupError::MaintenanceKeyRejected)),
        "{result:?}"
    );
    assert_eq!(
        host.authorized_keys(),
        before,
        "the server's key was never restricted"
    );
    // The agents' key still works as before.
    assert_eq!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::Unrestricted
    );
}

#[tokio::test]
async fn the_servers_key_is_never_restricted_before_the_maintenance_key_is_proven() {
    // If the order were the other way round this host would be locked: the
    // server key restricted, the maintenance key not accepted.
    let host = Fixture::start(HostOptions {
        ignore_maintenance_key: true,
        ..HostOptions::default()
    })
    .await;

    let _ = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert_ne!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::AppendOnly
    );
}

#[tokio::test]
async fn a_host_that_refuses_the_servers_key_asks_for_the_password_once() {
    let host = Fixture::start(HostOptions {
        server_key_authorized: false,
        ..HostOptions::default()
    })
    .await;

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;
    assert!(
        matches!(result, Err(SetupError::NeedsPassword)),
        "{result:?}"
    );

    // With the password it works; the key is accepted for the agents again
    // afterwards because the host is told to accept it, restricted.
    let host_with_key_in_file = host;
    host_with_key_in_file
        .scoped(enable(
            host_with_key_in_file.login(),
            &paths(&["/srv/borg/a"]),
            Access::Password(PASSWORD),
        ))
        .await
        .expect("enable with the password");
    assert_eq!(
        authorized_keys::restriction_of(
            &host_with_key_in_file.authorized_keys(),
            &host_with_key_in_file.backup
        ),
        Restriction::AppendOnly
    );
}

#[tokio::test]
async fn a_wrong_password_is_reported_and_changes_nothing() {
    let host = Fixture::start(HostOptions {
        server_key_authorized: false,
        ..HostOptions::default()
    })
    .await;
    let before = host.authorized_keys();

    let result = host
        .scoped(enable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::Password("wrong"),
        ))
        .await;

    assert!(matches!(result, Err(SetupError::Ssh(_))), "{result:?}");
    assert_eq!(host.authorized_keys(), before);
}

#[tokio::test]
async fn a_host_that_does_not_answer_is_not_mistaken_for_a_refused_key() {
    let host = Fixture::start(HostOptions::default()).await;
    let closed = Login {
        port: 1,
        ..host.login()
    };

    let result = host
        .scoped(enable(closed, &paths(&["/srv/borg/a"]), Access::ServerKey))
        .await;

    assert!(matches!(result, Err(SetupError::Ssh(_))), "{result:?}");
}

#[tokio::test]
async fn a_path_that_cannot_go_in_a_forced_command_is_refused_before_the_host_is_touched() {
    let host = Fixture::start(HostOptions::default()).await;
    let before = host.authorized_keys();

    let result = host.enable_with_server_key(&["/srv/bo\"rg"]).await;

    assert!(matches!(result, Err(SetupError::Keys(_))), "{result:?}");
    assert_eq!(host.authorized_keys(), before);
    assert!(host.file(BACKUP_COPY).is_none());
}

#[tokio::test]
async fn turning_it_off_restores_the_plain_key_and_removes_the_maintenance_key() {
    const OTHER_USER_AND_BACKUP: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOtherKey0 bob\n{backup}\n";
    let host = Fixture::start(HostOptions {
        authorized_keys: OTHER_USER_AND_BACKUP.to_owned(),
        ..HostOptions::default()
    })
    .await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");

    host.scoped(disable(
        host.login(),
        &paths(&["/srv/borg/a"]),
        Access::ServerKey,
    ))
    .await
    .expect("disable");

    let text = host.authorized_keys();
    assert_eq!(
        authorized_keys::restriction_of(&text, &host.backup),
        Restriction::Unrestricted
    );
    assert!(!text.contains(MAINTENANCE_COMMENT), "{text}");
    assert!(text.contains("bob"), "{text}");
    assert!(!text.contains("command="), "{text}");
}

#[tokio::test]
async fn turning_it_off_restores_the_restriction_the_admin_had_set() {
    let host = Fixture::start(HostOptions::default()).await;
    // The password lets the server in, since its own key gets no SFTP.
    let by_hand = format!(
        "command=\"borg serve --restrict-to-path /srv\",restrict {}\n",
        host.backup.to_openssh().expect("key")
    );
    host.set_authorized_keys(&by_hand);
    host.scoped(enable(
        host.login(),
        &paths(&["/srv/borg/a"]),
        Access::Password(PASSWORD),
    ))
    .await
    .expect("enable");
    let restricted = host.authorized_keys();

    let edit = host
        .scoped(disable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::ServerKey,
        ))
        .await
        .expect("disable");

    assert_eq!(host.authorized_keys(), by_hand);

    // Neither key of the server's could edit the file now, so the session
    // that did is the one that undoes it.
    assert!(format!("{edit:?}").contains("Session"), "{edit:?}");
    host.scoped(undo(host.login(), &edit)).await.expect("undo");
    assert_eq!(host.authorized_keys(), restricted);
}

#[tokio::test]
async fn turning_it_off_without_a_copy_limits_the_key_to_its_repositories() {
    let host = Fixture::start(HostOptions::default()).await;
    let edit = host
        .enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    assert!(format!("{edit:?}").contains("Maintenance"), "{edit:?}");
    host.remove(BACKUP_COPY);

    host.scoped(disable(
        host.login(),
        &paths(&["/srv/borg/a"]),
        Access::ServerKey,
    ))
    .await
    .expect("disable");

    let text = host.authorized_keys();
    assert!(
        text.contains(
            "command=\"borg serve --restrict-to-repository '/srv/borg/a'\",restrict ssh-ed25519"
        ),
        "{text}"
    );
    assert!(!text.contains(MAINTENANCE_COMMENT), "{text}");
}

#[tokio::test]
async fn turning_it_off_with_no_repository_and_no_key_before_takes_the_key_out() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let restricted = host.authorized_keys();
    host.put(BACKUP_COPY, Vec::new(), 1);

    let edit = host
        .scoped(disable(host.login(), &[], Access::ServerKey))
        .await
        .expect("disable");

    assert_eq!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::Absent
    );
    host.scoped(undo(host.login(), &edit)).await.expect("undo");
    assert_eq!(host.authorized_keys(), restricted);
}

#[tokio::test]
async fn turning_it_off_works_without_a_copy_but_not_for_a_path_that_cannot_be_quoted() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let restricted = host.authorized_keys();
    host.remove(BACKUP_COPY);
    host.fault(|f| f.deny_stat = Some(BACKUP_COPY.to_owned()));
    let off = async |path: &str| {
        host.scoped(disable(host.login(), &paths(&[path]), Access::ServerKey))
            .await
    };

    let error = off("/srv/\"a").await.expect_err("the path is unsafe");
    assert!(error.to_string().contains("in a forced command"), "{error}");
    assert_eq!(host.authorized_keys(), restricted);

    off("/srv/borg/a").await.expect("disable");
    assert!(
        host.authorized_keys()
            .contains("borg serve --restrict-to-repository '/srv/borg/a'"),
        "{}",
        host.authorized_keys()
    );
}

#[tokio::test]
async fn a_copy_that_cannot_be_read_stops_turning_it_off() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let restricted = host.authorized_keys();
    host.fault(|f| f.fail_reads_of = Some(BACKUP_COPY.to_owned()));

    let result = host
        .scoped(disable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::ServerKey,
        ))
        .await;

    let error = result.expect_err("the copy is unreadable").to_string();
    assert!(
        error.contains("failed to read .ssh/authorized_keys.assimilate-backup"),
        "{error}"
    );
    assert_eq!(host.authorized_keys(), restricted);
}

/// A Storage Box: the provider's borg, a path relative to the home directory,
/// and the key also deployed in RFC 4716 format, as its port 22 wants it.
#[tokio::test]
async fn a_storage_box_runs_its_own_borg_and_loses_the_rfc_4716_copy_of_the_key() {
    let host = Fixture::start(HostOptions::default()).await;
    let copy = ssh2_keys::block(&host.backup);
    host.set_authorized_keys(&format!("{}{copy}", host.authorized_keys()));
    let login = Login {
        remote_borg: Some(RemoteBorg::HetznerBorg14),
        ..host.login()
    };
    let repos = paths(&["./backups/web"]);

    host.scoped(enable(login, &repos, Access::ServerKey))
        .await
        .expect("enable");

    let text = host.authorized_keys();
    assert!(
        text.contains(
            "command=\"borg-1.4 serve --append-only --restrict-to-repository \
             './backups/web'\",restrict "
        ),
        "{text}"
    );
    assert!(!text.contains("SSH2 PUBLIC KEY"), "{text}");
    let result = host.scoped(check(login, &repos)).await;
    assert!(result.restriction_in_place, "{result:?}");
    assert_eq!(result.error, None);
}

#[tokio::test]
async fn the_check_notices_the_key_without_the_restriction_next_to_the_restricted_one() {
    let host = Fixture::start(HostOptions::default()).await;
    let repos = paths(&["/srv/borg/a"]);
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let copy = ssh2_keys::block(&host.backup);
    host.set_authorized_keys(&format!("{}{copy}", host.authorized_keys()));

    let result = host.scoped(check(host.login(), &repos)).await;

    assert!(result.backup_key_ok && result.maintenance_key_ok);
    assert!(!result.restriction_in_place, "{result:?}");
    let error = result.error.expect("what is wrong");
    assert!(error.contains("without the restriction"), "{error}");

    // Reapply, which sets the login up again, takes the copy out.
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("reapply");
    let result = host.scoped(check(host.login(), &repos)).await;
    assert!(result.restriction_in_place, "{result:?}");
}

#[tokio::test]
async fn undoing_a_setup_puts_the_file_back_as_it_was() {
    let host = Fixture::start(HostOptions::default()).await;
    let before = host.authorized_keys();
    let edit = host
        .enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    assert_ne!(host.authorized_keys(), before);

    let restriction = host.scoped(undo(host.login(), &edit)).await.expect("undo");

    assert_eq!(host.authorized_keys(), before);
    assert_eq!(restriction, Restriction::Unrestricted);
}

#[tokio::test]
async fn undoing_a_removal_puts_the_restriction_back() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let restricted = host.authorized_keys();
    let edit = host
        .scoped(disable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::ServerKey,
        ))
        .await
        .expect("disable");
    assert_ne!(host.authorized_keys(), restricted);

    let restriction = host.scoped(undo(host.login(), &edit)).await.expect("undo");

    assert_eq!(host.authorized_keys(), restricted);
    assert_eq!(restriction, Restriction::AppendOnly);
}

#[tokio::test]
async fn undoing_leaves_a_file_someone_else_changed_alone() {
    let host = Fixture::start(HostOptions::default()).await;
    let edit = host
        .enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let changed = format!("{}ssh-ed25519 AAAA bob\n", host.authorized_keys());
    host.set_authorized_keys(&changed);

    let result = host.scoped(undo(host.login(), &edit)).await;

    assert!(
        matches!(result, Err(SetupError::ChangedMeanwhile)),
        "{result:?}"
    );
    assert_eq!(host.authorized_keys(), changed);
}

#[tokio::test]
async fn an_undo_the_host_does_not_keep_leaves_the_restriction_in_place() {
    let host = Fixture::start(HostOptions::default()).await;
    let edit = host
        .enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let restricted = host.authorized_keys();
    host.fault(|faults| faults.drop_keys_write = Some(0));

    let result = host.scoped(undo(host.login(), &edit)).await;

    assert!(matches!(result, Err(SetupError::NotWritten)), "{result:?}");
    assert_eq!(host.authorized_keys(), restricted);
}

#[tokio::test]
async fn the_check_reads_the_file_and_tries_both_keys() {
    let host = Fixture::start(HostOptions::default()).await;
    let repo = paths(&["/srv/borg/a"]);
    host.scoped(enable(host.login(), &repo, Access::ServerKey))
        .await
        .expect("enable");

    let result = host.scoped(check(host.login(), &repo)).await;

    assert!(result.backup_key_ok);
    assert!(result.maintenance_key_ok);
    assert!(result.restriction_in_place);
    assert_eq!(result.error, None);
}

#[tokio::test]
async fn the_check_notices_that_the_restriction_was_removed_by_hand() {
    let host = Fixture::start(HostOptions::default()).await;
    let repo = paths(&["/srv/borg/a"]);
    host.scoped(enable(host.login(), &repo, Access::ServerKey))
        .await
        .expect("enable");
    let maintenance = host.maintenance().await;
    // Someone put the agents' key back as a plain line.
    host.set_authorized_keys(&format!(
        "{}\n{}\n",
        host.backup.to_openssh().expect("encode"),
        authorized_keys::maintenance_line(&maintenance)
    ));

    let result = host.scoped(check(host.login(), &repo)).await;

    assert!(result.backup_key_ok && result.maintenance_key_ok);
    assert!(!result.restriction_in_place);
}

#[tokio::test]
async fn the_check_notices_a_repository_the_restriction_does_not_cover() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");

    let result = host
        .scoped(check(
            host.login(),
            &paths(&["/srv/borg/a", "/srv/borg/new"]),
        ))
        .await;

    assert!(!result.restriction_in_place);
}

#[tokio::test]
async fn the_check_reports_a_maintenance_key_the_host_no_longer_accepts() {
    let host = Fixture::start(HostOptions::default()).await;
    let repo = paths(&["/srv/borg/a"]);
    host.scoped(enable(host.login(), &repo, Access::ServerKey))
        .await
        .expect("enable");
    // The maintenance line was deleted from the file.
    host.set_authorized_keys("");

    let result = host.scoped(check(host.login(), &repo)).await;

    assert!(!result.maintenance_key_ok);
    assert!(!result.restriction_in_place);
    assert!(result.error.is_some());
}

#[tokio::test]
async fn a_restricted_key_is_not_given_the_sftp_subsystem_by_the_stand_in() {
    // Guards the stand-in itself: the tests above are only meaningful if a
    // restricted key really cannot use SFTP, as on a real host.
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let before = host.sftp_refused();

    let session = host
        .scoped(super::connect_as(
            super::KeyRole::Backup,
            "127.0.0.1",
            "borg",
            host.port,
            None,
        ))
        .await
        .expect("the restricted key still authenticates");
    let sftp = super::open_sftp(&session).await;

    assert!(
        sftp.is_err(),
        "a key forced to borg serve must not get SFTP"
    );
    assert_eq!(host.sftp_refused(), before + 1);
    let _ = Path::new(AUTHORIZED_KEYS);
}

#[tokio::test]
async fn a_server_key_that_is_already_restricted_asks_for_the_password() {
    // The login was restricted earlier and this process does not know it yet,
    // so it tries the server's key, which authenticates but gets no SFTP.
    let host = Fixture::start(HostOptions {
        authorized_keys: "command=\"borg serve --append-only --restrict-to-repository \
                          '/srv/borg/a'\",restrict {backup}\n"
            .to_owned(),
        ..HostOptions::default()
    })
    .await;
    let before = host.authorized_keys();

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(
        matches!(result, Err(SetupError::NeedsPassword)),
        "{result:?}"
    );
    assert_eq!(host.authorized_keys(), before, "nothing was changed");
}

#[tokio::test]
async fn a_host_that_does_not_keep_what_is_written_is_reported() {
    let host = Fixture::start(HostOptions::default()).await;
    host.fault(|f| f.drop_writes = true);

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(matches!(result, Err(SetupError::NotWritten)), "{result:?}");
    assert!(
        !host.authorized_keys().contains("--append-only"),
        "the server's key is never restricted on the strength of a write that did not stick"
    );
}

#[tokio::test]
async fn a_maintenance_key_that_does_not_stick_is_reported_and_the_file_is_put_back() {
    let host = Fixture::start(HostOptions::default()).await;
    let before = host.authorized_keys();
    // The very first write to the file is the one adding the maintenance key;
    // dropping it leaves the file empty until it is put back.
    host.fault(|f| f.drop_keys_write = Some(0));

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(matches!(result, Err(SetupError::NotWritten)), "{result:?}");
    assert_eq!(
        host.authorized_keys(),
        before,
        "the host's file is as it was, not left empty"
    );
}

#[tokio::test]
async fn a_restriction_that_does_not_stick_is_reported_and_the_file_is_put_back() {
    let host = Fixture::start(HostOptions::default()).await;
    // The first write adds the maintenance key; the one restricting the key is
    // dropped, which leaves the file empty until it is put back.
    host.fault(|f| f.drop_keys_write = Some(1));

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(matches!(result, Err(SetupError::NotWritten)), "{result:?}");
    assert_eq!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::Unrestricted,
        "the server's key is plain again, not gone"
    );
}

#[tokio::test]
async fn turning_it_off_with_a_write_that_does_not_stick_puts_the_file_back() {
    let host = Fixture::start(HostOptions::default()).await;
    // Count the writes to the file without dropping any.
    host.fault(|f| f.drop_keys_write = Some(usize::MAX));
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let restricted = host.authorized_keys();
    // The next write to the file is the one turning it off.
    let next = host.keys_writes();
    host.fault(|f| f.drop_keys_write = Some(next));

    let result = host
        .scoped(disable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::ServerKey,
        ))
        .await;

    assert!(matches!(result, Err(SetupError::NotWritten)), "{result:?}");
    assert_eq!(host.authorized_keys(), restricted);
}

#[tokio::test]
async fn a_login_without_an_authorized_keys_file_gets_one() {
    let host = Fixture::start(HostOptions {
        no_authorized_keys: true,
        server_key_authorized: false,
        ..HostOptions::default()
    })
    .await;

    host.scoped(enable(
        host.login(),
        &paths(&["/srv/borg/a"]),
        Access::Password(PASSWORD),
    ))
    .await
    .expect("enable from nothing");

    assert_eq!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::AppendOnly
    );
}

#[tokio::test]
async fn an_authorized_keys_file_that_cannot_be_looked_up_is_an_error() {
    let host = Fixture::start(HostOptions::default()).await;
    host.fault(|f| f.deny_stat = Some(AUTHORIZED_KEYS.to_owned()));

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(
        matches!(result, Err(SetupError::Ssh(super::SshError::Sftp(_)))),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_copy_that_cannot_be_kept_does_not_stop_the_setup() {
    for fault in ["stat", "write"] {
        let host = Fixture::start(HostOptions::default()).await;
        host.fault(|f| {
            if fault == "stat" {
                f.deny_stat = Some(BACKUP_COPY.to_owned());
            } else {
                f.fail_writes_to = Some((BACKUP_COPY.to_owned(), 0));
            }
        });

        host.enable_with_server_key(&["/srv/borg/a"])
            .await
            .unwrap_or_else(|e| panic!("{fault}: {e:?}"));

        assert_eq!(
            authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
            Restriction::AppendOnly,
            "{fault}"
        );
    }
}

#[tokio::test]
async fn a_password_login_without_sftp_is_an_ssh_error_not_a_request_for_the_password() {
    let host = Fixture::start(HostOptions {
        server_key_authorized: false,
        ..HostOptions::default()
    })
    .await;
    host.fault(|f| f.password_without_sftp = true);

    let result = host
        .scoped(enable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::Password(PASSWORD),
        ))
        .await;

    assert!(matches!(result, Err(SetupError::Ssh(_))), "{result:?}");
}

#[tokio::test]
async fn a_rejected_maintenance_key_is_taken_back_out_even_if_putting_the_file_back_fails() {
    let host = Fixture::start(HostOptions {
        ignore_maintenance_key: true,
        ..HostOptions::default()
    })
    .await;
    let before = host.authorized_keys();
    // The first write adds the maintenance key; putting the file back fails.
    host.fault(|f| f.fail_writes_to = Some((AUTHORIZED_KEYS.to_owned(), 1)));

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(
        matches!(result, Err(SetupError::MaintenanceKeyRejected)),
        "{result:?}"
    );
    assert_ne!(
        host.authorized_keys(),
        before,
        "the host was left to the admin"
    );
}

#[tokio::test]
async fn a_host_that_refuses_the_restricted_key_is_put_back() {
    let host = Fixture::start(HostOptions::default()).await;
    host.fault(|f| f.refuse_backup_when = Some(Restriction::AppendOnly));

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(
        matches!(result, Err(SetupError::BackupKeyRejected)),
        "{result:?}"
    );
    assert_eq!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::Unrestricted,
        "the agents' key works again"
    );
}

#[tokio::test]
async fn a_host_that_refuses_the_restricted_key_and_the_undo_is_reported_as_refused() {
    let host = Fixture::start(HostOptions::default()).await;
    host.fault(|f| {
        f.refuse_backup_when = Some(Restriction::AppendOnly);
        // The maintenance key and the restriction go in; the undo does not.
        f.fail_writes_to = Some((AUTHORIZED_KEYS.to_owned(), 2));
    });

    let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

    assert!(
        matches!(result, Err(SetupError::BackupKeyRejected)),
        "{result:?}"
    );
}

#[tokio::test]
async fn turning_it_off_puts_the_restriction_back_when_the_host_refuses_the_plain_key() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    let enabled = host.authorized_keys();
    host.fault(|f| f.refuse_backup_when = Some(Restriction::Unrestricted));

    let result = host
        .scoped(disable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::ServerKey,
        ))
        .await;

    assert!(
        matches!(result, Err(SetupError::BackupKeyRejected)),
        "{result:?}"
    );
    assert_eq!(
        host.authorized_keys(),
        enabled,
        "the host still enforces what the database says it enforces"
    );
}

#[tokio::test]
async fn turning_it_off_reports_a_host_that_refuses_the_plain_key_and_the_undo() {
    let host = Fixture::start(HostOptions::default()).await;
    host.enable_with_server_key(&["/srv/borg/a"])
        .await
        .expect("enable");
    host.fault(|f| {
        f.refuse_backup_when = Some(Restriction::Unrestricted);
        // Turning it off writes once; putting the file back would be the
        // second, which fails.
        f.fail_writes_to = Some((AUTHORIZED_KEYS.to_owned(), 1));
    });

    let result = host
        .scoped(disable(
            host.login(),
            &paths(&["/srv/borg/a"]),
            Access::ServerKey,
        ))
        .await;

    assert!(
        matches!(result, Err(SetupError::BackupKeyRejected)),
        "{result:?}"
    );
}

#[tokio::test]
async fn the_stand_in_answers_an_sftp_request_it_does_not_implement_with_an_error() {
    let host = Fixture::start(HostOptions::default()).await;
    let session = host
        .scoped(super::connect_as(
            super::KeyRole::Backup,
            "127.0.0.1",
            "borg",
            host.port,
            None,
        ))
        .await
        .expect("the unrestricted key authenticates");
    let sftp = super::open_sftp(&session).await.expect("sftp");

    assert!(sftp.remove_file("anything").await.is_err());
}

fn deploy_request(port: u16) -> super::DeployKeyRequest {
    super::DeployKeyRequest {
        ssh_host: "127.0.0.1".to_owned(),
        ssh_user: "borg".to_owned(),
        ssh_port: Some(port),
        password: PASSWORD.to_owned(),
        use_sftp: true,
    }
}

#[tokio::test]
async fn deploying_the_servers_key_puts_it_in_authorized_keys_and_proves_it_works() {
    let host = Fixture::start(HostOptions {
        server_key_authorized: false,
        ..HostOptions::default()
    })
    .await;

    let response = host
        .scoped(super::deploy_key(&deploy_request(host.port)))
        .await
        .unwrap();

    assert!(response.success, "{:?}", response.error);
    assert!(!response.already_deployed);
    assert_eq!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::Unrestricted
    );
}

#[tokio::test]
async fn a_key_that_is_already_deployed_is_left_alone() {
    let host = Fixture::start(HostOptions::default()).await;
    let before = host.authorized_keys();

    let response = host
        .scoped(super::deploy_key(&deploy_request(host.port)))
        .await
        .unwrap();

    assert!(response.success && response.already_deployed);
    assert_eq!(host.authorized_keys(), before);
}

#[tokio::test]
async fn a_key_the_host_then_refuses_is_reported_as_uploaded_but_unproven() {
    let host = Fixture::start(HostOptions {
        server_key_authorized: false,
        ..HostOptions::default()
    })
    .await;
    host.fault(|f| f.refuse_backup_when = Some(Restriction::Unrestricted));

    let response = host
        .scoped(super::deploy_key(&deploy_request(host.port)))
        .await
        .unwrap();

    assert!(!response.success);
    assert!(
        response
            .error
            .is_some_and(|e| e.contains("verification failed")),
    );
}

/// A host that does not have the server's key yet, so a deploy logs in with
/// the password.
async fn host_without_the_servers_key() -> Fixture {
    Fixture::start(HostOptions {
        server_key_authorized: false,
        ..HostOptions::default()
    })
    .await
}

/// Deploys the server's key with `request`, which fails, and returns why.
async fn failed_deploy(host: &Fixture, request: &super::DeployKeyRequest) -> String {
    let response = host
        .scoped(super::deploy_key(request))
        .await
        .expect("the host is pinned");
    assert!(!response.success && !response.already_deployed);
    response.error.expect("a failed deploy says why")
}

/// Deploys the server's key over SFTP to a host that misbehaves as `fault`
/// says, and returns why the deploy failed.
async fn failed_sftp_deploy(fault: impl FnOnce(&mut Faults)) -> String {
    let host = host_without_the_servers_key().await;
    host.fault(fault);

    let error = failed_deploy(&host, &deploy_request(host.port)).await;

    let key = tokio::fs::read_to_string(host.key_dir().join("id_ed25519.pub"))
        .await
        .expect("read the public key");
    let key_data = key.split_whitespace().nth(1).expect("the key's base64");
    assert!(
        !error.contains(key_data),
        "the error holds the key: {error}"
    );
    assert!(!error.contains("verification failed"), "{error}");
    error
}

#[tokio::test]
async fn an_sftp_deploy_whose_write_the_host_refuses_reports_the_write() {
    let error =
        failed_sftp_deploy(|f| f.fail_writes_to = Some((AUTHORIZED_KEYS.to_owned(), 0))).await;

    assert!(
        error.contains("failed to save authorized_keys: writing failed"),
        "{error}"
    );
}

#[tokio::test]
async fn an_sftp_deploy_that_cannot_read_the_file_leaves_it_alone() {
    let host = host_without_the_servers_key().await;
    host.set_authorized_keys("ssh-ed25519 AAAA bob\n");
    host.fault(|f| f.fail_reads_of = Some(AUTHORIZED_KEYS.to_owned()));

    let error = failed_deploy(&host, &deploy_request(host.port)).await;

    assert!(error.contains("failed to read authorized_keys"), "{error}");
    assert_eq!(host.authorized_keys(), "ssh-ed25519 AAAA bob\n");
}

#[tokio::test]
async fn a_refused_deploy_write_leaves_the_other_keys_in_place() {
    let host = host_without_the_servers_key().await;
    host.set_authorized_keys("ssh-ed25519 AAAA bob\n");
    host.fault(|f| f.fail_writes_to = Some((AUTHORIZED_KEYS.to_owned(), 0)));

    failed_deploy(&host, &deploy_request(host.port)).await;

    assert_eq!(host.authorized_keys(), "ssh-ed25519 AAAA bob\n");
}

#[tokio::test]
async fn an_sftp_deploy_adds_the_key_after_what_the_file_holds() {
    // Latin-1, and no newline at the end.
    const OTHERS: &[u8] = b"ssh-ed25519 AAAA J\xf6rg";
    let host = host_without_the_servers_key().await;
    host.set_authorized_keys_bytes(OTHERS);

    let response = host
        .scoped(super::deploy_key(&deploy_request(host.port)))
        .await
        .unwrap();

    assert!(response.success, "{:?}", response.error);
    let bytes = host.bytes(AUTHORIZED_KEYS);
    assert!(bytes.starts_with(OTHERS), "{bytes:?}");
    let added = bytes.get(OTHERS.len()..).expect("the added key");
    assert!(added.starts_with(b"\nssh-ed25519 "), "{added:?}");
    assert!(added.ends_with(b"\n"), "{added:?}");
}

#[tokio::test]
async fn an_sftp_deploy_creates_the_file_the_host_does_not_have() {
    let host = Fixture::start(HostOptions {
        server_key_authorized: false,
        no_authorized_keys: true,
        ..HostOptions::default()
    })
    .await;

    let response = host
        .scoped(super::deploy_key(&deploy_request(host.port)))
        .await
        .unwrap();

    assert!(response.success, "{:?}", response.error);
    let text = host.authorized_keys();
    assert!(text.starts_with("ssh-ed25519 "), "{text}");
    assert_eq!(text.lines().count(), 1);
}

#[tokio::test]
async fn an_sftp_deploy_whose_file_the_host_cannot_close_reports_the_close() {
    let error = failed_sftp_deploy(|f| f.fail_closes_of = Some(AUTHORIZED_KEYS.to_owned())).await;

    assert!(
        error.contains("failed to save authorized_keys: closing failed"),
        "{error}"
    );
}

#[tokio::test]
async fn a_refused_write_to_authorized_keys_stops_the_setup_with_the_write_error() {
    let faults: [(Fault, &str); 2] = [
        (
            |f| f.fail_writes_to = Some((AUTHORIZED_KEYS.to_owned(), 0)),
            "failed to save .ssh/authorized_keys: writing failed",
        ),
        (
            |f| f.fail_closes_of = Some(AUTHORIZED_KEYS.to_owned()),
            "failed to save .ssh/authorized_keys: closing failed",
        ),
    ];
    for (fault, expected) in faults {
        let host = Fixture::start(HostOptions::default()).await;
        host.fault(fault);

        let result = host.enable_with_server_key(&["/srv/borg/a"]).await;

        let message = match &result {
            Err(SetupError::Ssh(super::SshError::Sftp(message))) => message.as_str(),
            _ => panic!("{expected}: {result:?}"),
        };
        assert!(message.contains(expected), "{message}");
    }
}

#[tokio::test]
async fn a_wrong_deploy_password_is_reported_and_installs_nothing() {
    let host = host_without_the_servers_key().await;
    let mut request = deploy_request(host.port);
    request.password = "wrong".to_owned();

    let error = failed_deploy(&host, &request).await;

    assert!(error.contains("password authentication failed"), "{error}");
    assert_eq!(host.authorized_keys(), "");
}

#[tokio::test]
async fn a_server_without_its_public_key_has_nothing_to_deploy() {
    let host = host_without_the_servers_key().await;
    tokio::fs::remove_file(host.key_dir().join("id_ed25519.pub"))
        .await
        .expect("remove the public key");

    let error = failed_deploy(&host, &deploy_request(host.port)).await;

    assert!(error.contains("public key not found"), "{error}");
    assert_eq!(host.authorized_keys(), "");
}

#[tokio::test]
async fn a_shell_deploy_the_host_fails_is_reported_as_not_deployed() {
    let host = host_without_the_servers_key().await;
    host.fault(|f| f.exit_status = 1);
    let mut request = deploy_request(host.port);
    request.use_sftp = false;

    let error = failed_deploy(&host, &request).await;

    assert!(error.contains("exited with status 1"), "{error}");
    assert_eq!(
        authorized_keys::restriction_of(&host.authorized_keys(), &host.backup),
        Restriction::Absent
    );
}

#[tokio::test]
async fn a_folder_that_cannot_be_listed_is_reported_with_its_path() {
    let host = Fixture::start(HostOptions::default()).await;
    host.fault(|f| f.deny_listing = Some("/srv/private".to_owned()));

    let listed = host
        .scoped(super::list_dir(&super::ListDirRequest {
            ssh_host: "127.0.0.1".to_owned(),
            ssh_user: "borg".to_owned(),
            ssh_port: Some(host.port),
            path: "/srv/private".to_owned(),
        }))
        .await
        .expect("the host is pinned");

    assert_eq!(listed.path, "/srv/private");
    assert!(listed.entries.is_empty());
    let error = listed.error.expect("the denied listing is reported");
    assert!(error.contains("failed to read directory"), "{error}");
}

fn connection_test(port: u16) -> super::TestConnectionRequest {
    super::TestConnectionRequest {
        ssh_host: "127.0.0.1".to_owned(),
        ssh_user: "borg".to_owned(),
        ssh_port: Some(port),
        provider: None,
    }
}

#[tokio::test]
async fn a_host_without_borg_is_reported_as_reachable_without_it() {
    let host = Fixture::start(HostOptions::default()).await;
    host.fault(|f| f.exit_status = 127);

    let tested = host
        .scoped(super::test_connection(&connection_test(host.port)))
        .await
        .expect("the host is pinned");

    assert!(tested.ssh_ok);
    assert!(!tested.borg_installed);
    assert_eq!(tested.borg_version, None);
    assert_eq!(tested.error, None);
    assert_eq!(host.commands().len(), 1, "the borg probe ran");
}

#[tokio::test]
async fn a_host_that_runs_no_commands_is_reachable_but_its_borg_unknown() {
    // The fixture only provides the server's keys; the host accepts them but
    // opens no channel to run a command on.
    let keys = Fixture::start(HostOptions::default()).await;
    let server = crate::test_support::spawn_test_ssh_server().await;

    let tested = keys
        .scoped(super::test_connection(&connection_test(server.port)))
        .await
        .expect("the host is pinned");

    assert!(tested.ssh_ok);
    assert!(!tested.borg_installed);
    let error = tested.error.expect("the failed probe is reported");
    assert!(error.contains("failed to check borg"), "{error}");
    server.shutdown().await;
}

#[tokio::test]
async fn an_empty_folder_path_is_refused_before_connecting() {
    // Nothing listens on port 1: the request never gets that far.
    let refused = super::mkdir(&super::MkdirRequest {
        ssh_host: "127.0.0.1".to_owned(),
        ssh_user: "borg".to_owned(),
        ssh_port: Some(1),
        path: String::new(),
    })
    .await
    .expect("no host is contacted");

    assert!(!refused.success);
    assert_eq!(refused.error.as_deref(), Some("path must not be empty"));
}
