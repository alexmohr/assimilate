// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The rule about what opens a repository: whether it is kept anywhere but on
//! the server.

use shared::{
    protection::ProtectionFix,
    server_backup::{RecoveryKitState, ServerBackupHealth},
    types::BorgEncryption,
};

use super::verdict::Verdict;
use crate::db::protection::TargetRow;

/// What is known about keeping the repositories' passphrases outside the
/// server, which holds them for every host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Escrow {
    /// The viewer may not see how the server is backed up.
    Hidden,
    /// The desktop app does not back itself up.
    Unavailable,
    /// The state of the server's backups and of the kit that opens them.
    ServerBackup(ServerBackupHealth, RecoveryKitState),
}

/// Whether the repository of `target` could still be opened without the server,
/// which keeps its passphrase.
pub(super) fn escrowed(target: &TargetRow, escrow: Escrow) -> Verdict {
    use RecoveryKitState as Kit;
    use ServerBackupHealth as Health;

    let repo = &target.repo_name;
    let key_file = match target.encryption {
        BorgEncryption::None => {
            return Verdict::NotApplicable(format!("{repo} opens without a passphrase"));
        }
        BorgEncryption::Keyfile | BorgEncryption::KeyfileBlake2 => true,
        BorgEncryption::Repokey
        | BorgEncryption::RepokeyBlake2
        | BorgEncryption::Authenticated
        | BorgEncryption::AuthenticatedBlake2
        | BorgEncryption::Aes256Ocb
        | BorgEncryption::ChaCha20Poly1305
        | BorgEncryption::AuthenticatedSha256
        | BorgEncryption::AuthenticatedBlake3 => false,
    };
    let missing = |detail: &str| {
        Verdict::Missing(
            format!("The passphrase of {repo} may be lost with the server, {detail}"),
            ProtectionFix::ServerBackup,
        )
    };
    match escrow {
        Escrow::Hidden => {
            Verdict::Unknown("Only admins see how the server is backed up".to_owned())
        }
        Escrow::Unavailable => Verdict::Unknown(format!(
            "The app cannot tell whether the passphrase of {repo} is kept anywhere else"
        )),
        Escrow::ServerBackup(Health::NeverBackedUp, _) => missing("which has never been backed up"),
        Escrow::ServerBackup(Health::Stale, _) => missing("which has no recent backup"),
        Escrow::ServerBackup(Health::Current, Kit::Missing) => missing("which has no recovery kit"),
        Escrow::ServerBackup(Health::Current, Kit::Outdated) => {
            missing("whose recovery kit is out of date")
        }
        Escrow::ServerBackup(Health::Current, Kit::Current) if key_file => Verdict::Unknown(
            format!("The server cannot tell whether the key file of {repo} is kept elsewhere"),
        ),
        Escrow::ServerBackup(Health::Current, Kit::Current) => {
            Verdict::Met("A server backup and a recovery kit keep the passphrases".to_owned())
        }
    }
}
