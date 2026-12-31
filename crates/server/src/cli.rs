// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The server's command line: without arguments it serves, with a command it
//! does that one thing and exits.

use std::path::{Path, PathBuf};

use clap::{Parser, Subcommand, error::ErrorKind};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::server_backup::{
    kit::{self, KitContents, KitError},
    recover::{self, RecoverError, Recovered, Source},
};

/// The variable the recovery passphrase is read from: an argument would show
/// in the process list.
const PASSPHRASE_VAR: &str = "ASSIMILATE_RECOVERY_PASSPHRASE";

/// Where the kit is read from standard input instead of a file.
const STDIN: &str = "-";

#[derive(Debug, Parser)]
#[command(name = "server", version, about = "The Assimilate server")]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

/// What the server can do besides serving.
#[derive(Debug, Clone, Subcommand)]
enum Command {
    /// Print the `ASSIMILATE_SECRET_KEY` held by a recovery kit.
    RecoverySecret {
        /// The recovery kit, or `-` for standard input.
        #[arg(long, default_value = STDIN)]
        kit: PathBuf,
    },
    /// Rebuild the server's database and SSH keys from a server backup. The
    /// database `DATABASE_URL` names must be empty.
    Recover {
        /// The recovery kit, or `-` for standard input.
        #[arg(long, default_value = STDIN)]
        kit: PathBuf,
        /// Recover from this repository of the kit only.
        #[arg(long)]
        repository: Option<String>,
        /// Recover this server backup instead of the newest.
        #[arg(long)]
        archive: Option<String>,
    },
}

/// Why a command failed.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    /// The passphrase is not set.
    #[error("set {PASSPHRASE_VAR} to the recovery kit's passphrase")]
    NoPassphrase,
    /// The database is not named.
    #[error("set DATABASE_URL to the new server's empty database")]
    NoDatabase,
    /// The kit cannot be read, or the result not be written.
    #[error("could not read the recovery kit or write the result: {0}")]
    Io(#[from] std::io::Error),
    /// The kit does not open.
    #[error(transparent)]
    Kit(#[from] KitError),
    /// The kit could not be opened in the background.
    #[error("opening the recovery kit was interrupted")]
    Interrupted,
    /// The recovery failed.
    #[error(transparent)]
    Recover(#[from] RecoverError),
}

/// Runs the command this process was started with and returns whether there
/// was one. Exits with an explanation if it fails, for arguments that make no
/// sense, and for `--help`.
pub async fn run_requested() -> bool {
    let Some(command) = Cli::parse().command else {
        return false;
    };
    if let Err(error) = execute(command).await {
        clap::Error::raw(ErrorKind::Io, format!("{error}\n")).exit();
    }
    true
}

async fn execute(command: Command) -> Result<(), CommandError> {
    match command {
        Command::RecoverySecret { kit } => {
            let kit = open_kit(&kit).await?;
            print(&format!("{}\n", kit.secret_key)).await
        }
        Command::Recover {
            kit,
            repository,
            archive,
        } => {
            tracing_subscriber::fmt()
                .with_writer(std::io::stderr)
                .init();
            let kit = open_kit(&kit).await?;
            let url = std::env::var("DATABASE_URL").map_err(|_| CommandError::NoDatabase)?;
            let pool = sqlx::PgPool::connect(&url)
                .await
                .map_err(RecoverError::from)?;
            crate::borg::probe().await;
            let source = Source {
                repository,
                archive,
            };
            let recovered =
                recover::recover(&pool, &kit, &source, &crate::ssh::ssh_key_dir()).await?;
            print(&summary(&recovered)).await
        }
    }
}

async fn open_kit(path: &Path) -> Result<KitContents, CommandError> {
    let passphrase = std::env::var(PASSPHRASE_VAR).map_err(|_| CommandError::NoPassphrase)?;
    let mut text = String::new();
    if path == Path::new(STDIN) {
        tokio::io::stdin().read_to_string(&mut text).await?;
    } else {
        text = tokio::fs::read_to_string(path).await?;
    }
    tokio::task::spawn_blocking(move || kit::open(&text, &passphrase))
        .await
        .map_err(|_| CommandError::Interrupted)?
        .map_err(CommandError::Kit)
}

async fn print(text: &str) -> Result<(), CommandError> {
    let mut out = tokio::io::stdout();
    out.write_all(text.as_bytes()).await?;
    Ok(out.flush().await?)
}

fn summary(recovered: &Recovered) -> String {
    let settings: Vec<String> = recovered
        .settings
        .iter()
        .map(|(name, value)| format!("  {name}={value}\n"))
        .collect();
    let passed_over: Vec<String> = recovered
        .passed_over
        .iter()
        .map(|(archive, why)| format!("Passed over {archive}: {why}\n"))
        .collect();
    format!(
        "{}Recovered the server from {} in {} (written on {} by server version {}).\nIt ran with \
         these settings; carry over the ones this server needs:\n{}\nStart the server with the \
         kit's ASSIMILATE_SECRET_KEY. Its agents then reconnect on their own.\n",
        passed_over.concat(),
        recovered.archive,
        recovered.repository,
        recovered.created_at,
        recovered.server_version,
        settings.concat()
    )
}
