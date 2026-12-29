// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! `assimilate-agent install-vm-helper`: writes the two systemd units the
//! helper runs from. The installer and the server's deploy run it too, so
//! there is one description of the units, in the binary they start.

use std::path::{Path, PathBuf};

use super::host::{HelperError, agent_user};
use crate::host_policy::{Expect, TrustError, TrustedOwner, check_path};

/// Where the units are installed.
const UNIT_DIR: &str = "/etc/systemd/system";
/// The unit that listens for the agent, as `systemctl` names it.
pub const SOCKET_UNIT: &str = "assimilate-agent-vm.socket";
/// The unit it starts.
pub const SERVICE_UNIT: &str = "assimilate-agent-vm.service";

/// Why the helper was not installed.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("installing the virtual machine helper needs root: run it with sudo")]
    NotRoot,
    #[error(transparent)]
    User(#[from] HelperError),
    #[error("the user {0:?} has no group")]
    NoGroup(String),
    #[error("the user or group name {0:?} cannot be written into a systemd unit")]
    BadName(String),
    #[error("cannot tell where this binary is: {0}")]
    Executable(std::io::Error),
    #[error("this binary's path {} cannot be written into a systemd unit", .0.display())]
    BadPath(PathBuf),
    #[error(
        "root must not run this binary: {0}; it and the folders above it must belong to root and \
         be writable by root only"
    )]
    Untrusted(TrustError),
    #[error("{} does not say which user the agent runs as; install it again", .0.display())]
    NoUser(PathBuf),
    #[error("could not write {}: {error}", path.display())]
    Write {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("could not write to the terminal: {0}")]
    Output(std::io::Error),
}

/// Installs the helper's units for the agent that runs as a user.
pub struct Installer {
    /// The folder the units go to.
    unit_dir: PathBuf,
    /// The binary the service runs.
    executable: PathBuf,
    /// Who must own the binary and the folders from `anchor` down to it.
    owner: TrustedOwner,
    anchor: PathBuf,
    /// Whether this process is root.
    root: bool,
}

impl Installer {
    /// The installer for this host and this binary.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError::Executable`] when the binary cannot be found.
    pub fn of_this_host() -> Result<Self, InstallError> {
        Ok(Self {
            unit_dir: PathBuf::from(UNIT_DIR),
            executable: std::env::current_exe().map_err(InstallError::Executable)?,
            owner: TrustedOwner::ROOT,
            anchor: PathBuf::from("/"),
            root: nix::unistd::geteuid().is_root(),
        })
    }

    /// Writes the units for the agent that runs as `user`, and says on `out`
    /// what to do next.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError`] when the units were not written.
    pub async fn install(
        &self,
        user: &str,
        out: &mut impl std::io::Write,
    ) -> Result<(), InstallError> {
        self.write_units(user, out).await?;
        writeln!(
            out,
            "Now set vm_staging_dir and vm_domains in {}, then run:\n  systemctl daemon-reload\n  \
             systemctl enable --now {SOCKET_UNIT}\n  systemctl restart assimilate-agent",
            shared::host_policy::POLICY_FILE
        )
        .map_err(InstallError::Output)
    }

    /// Rewrites the units of a helper that is installed, for the user they
    /// name, and leaves a host without one alone. Says on `out` what it did.
    ///
    /// # Errors
    ///
    /// Returns [`InstallError`] when the units were not written.
    pub async fn refresh(&self, out: &mut impl std::io::Write) -> Result<(), InstallError> {
        let path = self.unit_dir.join(SERVICE_UNIT);
        let Ok(service) = tokio::fs::read_to_string(&path).await else {
            return writeln!(
                out,
                "The virtual machine helper is not installed on this host."
            )
            .map_err(InstallError::Output);
        };
        let user = service
            .lines()
            .filter(|line| line.starts_with("ExecStart="))
            .find_map(|line| line.split_once(" --user "))
            .map(|(_, user)| user.trim())
            .ok_or(InstallError::NoUser(path))?;
        self.write_units(user, out).await
    }

    async fn write_units(
        &self,
        user: &str,
        out: &mut impl std::io::Write,
    ) -> Result<(), InstallError> {
        if !self.root {
            return Err(InstallError::NotRoot);
        }
        let account = agent_user(user)?;
        let group = nix::unistd::Group::from_gid(account.gid)
            .ok()
            .flatten()
            .ok_or_else(|| InstallError::NoGroup(user.to_owned()))?;
        check_unit_words(&[&account.name, &group.name])?;
        let executable = self.trusted_executable().await?;
        for (path, content) in [
            (
                self.unit_dir.join(SERVICE_UNIT),
                service_unit(executable, &account.name),
            ),
            (self.unit_dir.join(SOCKET_UNIT), socket_unit(&group.name)),
        ] {
            write_unit(&path, &content).await?;
            writeln!(out, "Wrote {}", path.display()).map_err(InstallError::Output)?;
        }
        Ok(())
    }

    /// The binary's path, if root may run it: whoever could change the
    /// binary would be root with the next snapshot.
    async fn trusted_executable(&self) -> Result<&str, InstallError> {
        let path = self
            .executable
            .to_str()
            .filter(|path| {
                path.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | '+'))
            })
            .ok_or_else(|| InstallError::BadPath(self.executable.clone()))?;
        check_path(&self.executable, Expect::Executable, self.owner)
            .await
            .map_err(InstallError::Untrusted)?;
        for folder in self
            .executable
            .ancestors()
            .skip(1)
            .take_while(|folder| folder.starts_with(&self.anchor))
        {
            check_path(folder, Expect::Directory, self.owner)
                .await
                .map_err(InstallError::Untrusted)?;
        }
        Ok(path)
    }
}

/// Checks that every one of `names` is a plain account name.
fn check_unit_words(names: &[&str]) -> Result<(), InstallError> {
    names
        .iter()
        .find(|name| !is_unit_word(name))
        .map_or(Ok(()), |bad| Err(InstallError::BadName((*bad).to_owned())))
}

/// Whether `name` is a plain account name, which means nothing special in a
/// unit file.
fn is_unit_word(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

/// Replaces the unit at `path` in one step, so systemd never reads half.
async fn write_unit(path: &Path, content: &str) -> Result<(), InstallError> {
    let new = path.with_extension("new");
    let written = async {
        tokio::fs::write(&new, content).await?;
        tokio::fs::rename(&new, path).await
    };
    written.await.map_err(|error| InstallError::Write {
        path: path.to_owned(),
        error,
    })
}

/// The unit that listens on the helper's socket, which only root and
/// `group` can connect to.
fn socket_unit(group: &str) -> String {
    format!(
        "\
[Unit]
Description=Socket of the Assimilate virtual machine helper

[Socket]
ListenStream={socket}
SocketUser=root
SocketGroup={group}
SocketMode=0660

[Install]
WantedBy=sockets.target
",
        socket = shared::host_policy::VM_HELPER_SOCKET,
    )
}

/// The service that runs the helper from `binary` for the agent's `user`.
///
/// It is stopped by asking only the helper itself: it still has to merge a
/// running snapshot back, and needs its `virsh` to live for that. `UMask` and
/// the home folders stay as they are because QEMU, as its own user, writes
/// into the staging folder, and images may be anywhere. Devices stay
/// visible, since a machine's disk can be one.
fn service_unit(binary: &str, user: &str) -> String {
    format!(
        "\
[Unit]
Description=Assimilate virtual machine helper
Requires={SOCKET_UNIT}
After={SOCKET_UNIT} libvirtd.service virtqemud.service
StartLimitIntervalSec=0

[Service]
Type=simple
User=root
ExecStart={binary} vm-helper --user {user}
StandardInput=socket
StandardOutput=journal
StandardError=journal
KillMode=mixed
TimeoutStopSec=1h
RestrictAddressFamilies=AF_UNIX
CapabilityBoundingSet=CAP_DAC_OVERRIDE CAP_DAC_READ_SEARCH CAP_FOWNER CAP_CHOWN
NoNewPrivileges=yes
ProtectSystem=full
ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
PrivateTmp=yes
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
SystemCallArchitectures=native
SystemCallFilter=@system-service
"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::files::{set_mode, trusted_dir, write};

    /// An installer into a folder of its own, for a binary only its owner
    /// can write.
    async fn installer(root: bool) -> (tempfile::TempDir, Installer) {
        let dir = trusted_dir().await;
        let executable = dir.path().join("assimilate-agent");
        write(&executable, "binary", 0o755).await;
        let installer = Installer {
            unit_dir: dir.path().to_owned(),
            executable,
            owner: TrustedOwner::current(),
            anchor: dir.path().to_owned(),
            root,
        };
        (dir, installer)
    }

    async fn install(installer: &Installer, user: &str) -> Result<String, InstallError> {
        let mut out = Vec::new();
        installer.install(user, &mut out).await?;
        Ok(String::from_utf8(out).unwrap())
    }

    async fn refresh(installer: &Installer) -> Result<String, InstallError> {
        let mut out = Vec::new();
        installer.refresh(&mut out).await?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[tokio::test]
    async fn the_units_start_this_binary_for_the_agents_user() {
        let (dir, installer) = installer(true).await;

        let said = install(&installer, "nobody").await.unwrap();

        assert!(
            said.contains("systemctl enable --now assimilate-agent-vm.socket"),
            "{said}"
        );
        let read = |name: &str| tokio::fs::read_to_string(dir.path().join(name));
        let service = read(SERVICE_UNIT).await.unwrap();
        assert!(
            service.contains(&format!(
                "ExecStart={} vm-helper --user nobody\n",
                installer.executable.display()
            )),
            "{service}"
        );
        for line in [
            "RestrictAddressFamilies=AF_UNIX",
            "StandardInput=socket",
            "TimeoutStopSec=1h",
        ] {
            assert!(service.contains(&format!("{line}\n")), "{service}");
        }
        let socket = read(SOCKET_UNIT).await.unwrap();
        for line in [
            "ListenStream=/run/assimilate/vm.sock",
            "SocketUser=root",
            "SocketMode=0660",
        ] {
            assert!(socket.contains(&format!("{line}\n")), "{socket}");
        }
        assert_eq!(crate::tests::files::count(dir.path()).await, 3);
    }

    #[tokio::test]
    async fn a_refresh_keeps_the_user_and_leaves_a_host_without_the_helper_alone() {
        let (dir, installer) = installer(true).await;
        let said = refresh(&installer).await.unwrap();
        assert!(said.contains("not installed"), "{said}");
        assert_eq!(crate::tests::files::count(dir.path()).await, 1);

        let service = dir.path().join(SERVICE_UNIT);
        let old = "[Service]\nExecStart=/old/agent vm-helper --user nobody\n";
        write(&service, old, 0o644).await;
        refresh(&installer).await.unwrap();
        let new = tokio::fs::read_to_string(&service).await.unwrap();
        assert_eq!(
            new,
            service_unit(installer.executable.to_str().unwrap(), "nobody")
        );

        write(&service, "[Service]\n", 0o644).await;
        let error = refresh(&installer).await.unwrap_err();
        assert!(matches!(error, InstallError::NoUser(_)), "{error}");
    }

    #[tokio::test]
    async fn nothing_is_installed_for_root_by_a_user_or_from_a_binary_others_can_write() {
        let (_dir, as_user) = installer(false).await;
        assert!(matches!(
            install(&as_user, "nobody").await,
            Err(InstallError::NotRoot)
        ));

        let (dir, mut installer) = installer(true).await;
        assert!(matches!(
            install(&installer, "root").await,
            Err(InstallError::User(HelperError::UserIsRoot(_)))
        ));

        set_mode(&installer.executable, 0o775).await;
        assert!(matches!(
            install(&installer, "nobody").await,
            Err(InstallError::Untrusted(_))
        ));
        set_mode(&installer.executable, 0o755).await;
        set_mode(dir.path(), 0o777).await;
        assert!(matches!(
            install(&installer, "nobody").await,
            Err(InstallError::Untrusted(_))
        ));

        installer.executable = dir.path().join("two words");
        assert!(matches!(
            install(&installer, "nobody").await,
            Err(InstallError::BadPath(_))
        ));
    }

    #[tokio::test]
    async fn a_unit_folder_that_is_not_there_is_an_error() {
        let (dir, mut installer) = installer(true).await;
        installer.unit_dir = dir.path().join("missing");

        let error = install(&installer, "nobody").await.unwrap_err();

        assert!(matches!(error, InstallError::Write { .. }), "{error}");
    }

    #[test]
    fn only_plain_names_go_into_a_unit() {
        assert!(check_unit_words(&["agent", "agents"]).is_ok());
        let refused = check_unit_words(&["agent", "a b"]);
        assert!(
            matches!(&refused, Err(InstallError::BadName(name)) if name == "a b"),
            "{refused:?}"
        );
        assert!(is_unit_word("assimilate"));
        assert!(is_unit_word("backup-user_1.x"));
        for name in ["", "-x", "a b", "a\nb", "%i"] {
            assert!(!is_unit_word(name), "{name:?}");
        }
    }

    #[test]
    fn this_hosts_installer_writes_where_systemd_reads() {
        let installer = Installer::of_this_host().unwrap();
        assert_eq!(installer.unit_dir, Path::new(UNIT_DIR));
        assert_eq!(installer.owner, TrustedOwner::ROOT);
        assert_eq!(installer.root, nix::unistd::geteuid().is_root());
    }
}
