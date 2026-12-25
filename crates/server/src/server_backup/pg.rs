// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Dumping and restoring the server's own database with `pg_dump` and
//! `pg_restore`: no library writes or reads that format.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
};

use sqlx::{
    ConnectOptions,
    postgres::{PgConnectOptions, PgSslMode},
};

/// How the `PostgreSQL` programs reach the server's database. They take it
/// from their environment, so the password never shows in a process list.
pub struct PgConnection {
    env: HashMap<String, String>,
}

shared::redacted_debug!(
    struct PgConnection {
        env: _,
    }
);

/// The connection parameters of a database URL's query that name a program's
/// environment variable. The rest is about the pool.
const QUERY_VARS: [(&str, &str); 4] = [
    ("hostaddr", "PGHOSTADDR"),
    ("sslrootcert", "PGSSLROOTCERT"),
    ("sslcert", "PGSSLCERT"),
    ("sslkey", "PGSSLKEY"),
];

const fn ssl_mode(mode: PgSslMode) -> &'static str {
    match mode {
        PgSslMode::Disable => "disable",
        PgSslMode::Allow => "allow",
        PgSslMode::Prefer => "prefer",
        PgSslMode::Require => "require",
        PgSslMode::VerifyCa => "verify-ca",
        PgSslMode::VerifyFull => "verify-full",
    }
}

/// `text` without its percent-encoding.
fn percent_decoded(text: &str) -> Option<String> {
    let url = reqwest::Url::parse(&format!("http://localhost/?v={text}")).ok()?;
    url.query_pairs()
        .next()
        .map(|(_, value)| value.into_owned())
}

impl PgConnection {
    /// The connection the pool with `options` uses.
    #[must_use]
    pub fn of(options: &PgConnectOptions) -> Self {
        let host = options.get_socket().map_or_else(
            || options.get_host().to_owned(),
            |socket| socket.to_string_lossy().into_owned(),
        );
        // The options do not tell their password; their URL does.
        let url = options.to_url_lossy();
        let mut env: HashMap<String, String> = url
            .query_pairs()
            .filter_map(|(key, value)| {
                let (_, var) = QUERY_VARS.iter().find(|(name, _)| *name == key)?;
                Some(((*var).to_owned(), value.into_owned()))
            })
            .chain([
                ("PGHOST".to_owned(), host),
                ("PGPORT".to_owned(), options.get_port().to_string()),
                ("PGUSER".to_owned(), options.get_username().to_owned()),
                (
                    "PGSSLMODE".to_owned(),
                    ssl_mode(options.get_ssl_mode()).to_owned(),
                ),
                (
                    "PGDATABASE".to_owned(),
                    options
                        .get_database()
                        .unwrap_or_else(|| options.get_username())
                        .to_owned(),
                ),
            ])
            .collect();
        if let Some(password) = url.password().and_then(percent_decoded) {
            env.insert("PGPASSWORD".to_owned(), password);
        }
        Self { env }
    }
}

/// Why the database could not be dumped or restored.
#[derive(Debug, thiserror::Error)]
pub enum PgToolError {
    /// The program is not installed.
    #[error(
        "`{program}` was not found: install the PostgreSQL client programs, version {major} or \
         newer, or set {var} to the program's path",
        program = .0.program(), major = .1, var = .0.path_var()
    )]
    NotInstalled(Tool, PgMajor),
    /// The program could not be run, or its file could not be used.
    #[error("could not run {program}: {error}", program = .0.program(), error = .1)]
    Io(Tool, #[source] std::io::Error),
    /// The program failed.
    #[error("{program} failed ({status}): {stderr}", program = .tool.program())]
    Failed {
        /// The program.
        tool: Tool,
        /// How it exited.
        status: std::process::ExitStatus,
        /// What it said.
        stderr: String,
    },
}

/// The database server's major version, which its client programs have to
/// match or exceed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgMajor(pub u32);

impl std::fmt::Display for PgMajor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// One of the `PostgreSQL` client programs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// `pg_dump`.
    Dump,
    /// `pg_restore`.
    Restore,
}

impl Tool {
    const fn program(self) -> &'static str {
        match self {
            Self::Dump => "pg_dump",
            Self::Restore => "pg_restore",
        }
    }

    /// The variable that names the program's path.
    const fn path_var(self) -> &'static str {
        match self {
            Self::Dump => "PG_DUMP_BINARY",
            Self::Restore => "PG_RESTORE_BINARY",
        }
    }

    const fn args(self) -> &'static [&'static str] {
        match self {
            // Uncompressed, so that borg can deduplicate it. Sessions are left
            // out: a recovered server should not bring old logins back.
            Self::Dump => &[
                "--format=custom",
                "--compress=0",
                "--no-owner",
                "--no-privileges",
                "--exclude-table-data=sessions",
                "--no-password",
            ],
            // `--dbname=` with nothing in it takes the name from PGDATABASE,
            // and makes pg_restore connect at all.
            Self::Restore => &[
                "--single-transaction",
                "--exit-on-error",
                "--no-owner",
                "--no-privileges",
                "--no-password",
                "--dbname=",
            ],
        }
    }
}

#[cfg(test)]
tokio::task_local! {
    /// Where a test keeps its client programs, for the task running it.
    pub(crate) static TEST_PROGRAM_DIR: PathBuf;
}

/// Where the client programs are.
#[derive(Debug, Clone)]
pub struct PgTools {
    dump: PathBuf,
    restore: PathBuf,
    major: PgMajor,
}

impl PgTools {
    /// The programs named by `PG_DUMP_BINARY` and `PG_RESTORE_BINARY`, or else
    /// those on the `PATH`, for a database server of version `major`.
    #[must_use]
    pub fn from_env(major: PgMajor) -> Self {
        #[cfg(test)]
        if let Ok(tools) = TEST_PROGRAM_DIR.try_with(|dir| Self::in_dir(dir)) {
            return tools;
        }
        let path = |tool: Tool| {
            std::env::var_os(tool.path_var())
                .map_or_else(|| PathBuf::from(tool.program()), PathBuf::from)
        };
        Self {
            dump: path(Tool::Dump),
            restore: path(Tool::Restore),
            major,
        }
    }

    /// The programs in `dir`.
    #[cfg(test)]
    pub(crate) fn in_dir(dir: &Path) -> Self {
        Self {
            dump: dir.join(Tool::Dump.program()),
            restore: dir.join(Tool::Restore.program()),
            major: PgMajor(19),
        }
    }

    /// Dumps the database into `file`, which must exist and be private.
    ///
    /// # Errors
    ///
    /// Returns [`PgToolError`] if `pg_dump` is missing or fails.
    pub async fn dump(&self, from: &PgConnection, file: &Path) -> Result<(), PgToolError> {
        let opened = tokio::fs::OpenOptions::new().write(true).open(file).await;
        let file = opened.map_err(|e| PgToolError::Io(Tool::Dump, e))?;
        let output = Stdio::from(file.into_std().await);
        self.run(Tool::Dump, from, Stdio::null(), output).await
    }

    /// Restores a dump into an empty database, all of it or nothing.
    ///
    /// # Errors
    ///
    /// Returns [`PgToolError`] if `pg_restore` is missing or fails.
    pub async fn restore(&self, into: &PgConnection, file: &Path) -> Result<(), PgToolError> {
        let opened = tokio::fs::File::open(file).await;
        let file = opened.map_err(|e| PgToolError::Io(Tool::Restore, e))?;
        let input = Stdio::from(file.into_std().await);
        self.run(Tool::Restore, into, input, Stdio::null()).await
    }

    async fn run(
        &self,
        tool: Tool,
        connection: &PgConnection,
        stdin: Stdio,
        stdout: Stdio,
    ) -> Result<(), PgToolError> {
        let binary = match tool {
            Tool::Dump => &self.dump,
            Tool::Restore => &self.restore,
        };
        let output = tokio::process::Command::new(binary)
            .args(tool.args())
            .env_clear()
            .envs(crate::borg::isolated_env(&connection.env))
            .stdin(stdin)
            .stdout(stdout)
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| self.spawn_error(tool, e))?
            .wait_with_output()
            .await
            .map_err(|e| PgToolError::Io(tool, e))?;
        if output.status.success() {
            return Ok(());
        }
        Err(PgToolError::Failed {
            tool,
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        })
    }

    fn spawn_error(&self, tool: Tool, error: std::io::Error) -> PgToolError {
        if error.kind() == std::io::ErrorKind::NotFound {
            PgToolError::NotInstalled(tool, self.major)
        } else {
            PgToolError::Io(tool, error)
        }
    }
}

/// The major version of the server behind `pool`.
///
/// # Errors
///
/// Returns the query's error, or a decode error for a version that is no
/// number.
pub async fn server_major(pool: &sqlx::PgPool) -> Result<PgMajor, sqlx::Error> {
    let version = sqlx::query_scalar!(
        "SELECT current_setting('server_version_num')::INTEGER / 10000 AS \"major!\""
    )
    .fetch_one(pool)
    .await?;
    u32::try_from(version)
        .map(PgMajor)
        .map_err(|e| sqlx::Error::Decode(Box::new(e)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::write_script;

    fn connection(url: &str) -> PgConnection {
        PgConnection::of(&url.parse::<PgConnectOptions>().unwrap())
    }

    #[test]
    fn the_programs_get_the_pools_connection_with_its_password_decoded() {
        let connection = connection(
            "postgres://borg:p%40ss%20%2B%25@db.local:5433/assimilate?sslmode=verify-full&\
             sslrootcert=/etc/ssl/db.pem",
        );
        for (name, value) in [
            ("PGHOST", "db.local"),
            ("PGPORT", "5433"),
            ("PGUSER", "borg"),
            ("PGPASSWORD", "p@ss +%"),
            ("PGDATABASE", "assimilate"),
            ("PGSSLMODE", "verify-full"),
        ] {
            assert_eq!(
                connection.env.get(name).map(String::as_str),
                Some(value),
                "{name}"
            );
        }
        assert!(connection.env.contains_key("PGSSLROOTCERT"));
        assert_eq!(
            format!("{connection:?}"),
            r#"PgConnection { env: "[REDACTED]" }"#
        );
    }

    #[test]
    fn a_socket_directory_is_the_host_and_the_user_names_the_database() {
        let connection = connection("postgres://borg@%2Fvar%2Frun%2Fpostgresql/");
        assert_eq!(
            connection.env.get("PGHOST").map(String::as_str),
            Some("/var/run/postgresql")
        );
        assert_eq!(
            connection.env.get("PGDATABASE").map(String::as_str),
            Some("borg")
        );
    }

    #[test]
    fn every_ssl_mode_has_the_programs_name() {
        for name in [
            "disable",
            "allow",
            "prefer",
            "require",
            "verify-ca",
            "verify-full",
        ] {
            assert_eq!(ssl_mode(name.parse().unwrap()), name);
        }
    }

    #[tokio::test]
    async fn a_missing_program_says_which_version_to_install() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dump");
        tokio::fs::write(&file, "").await.unwrap();
        let tools = PgTools::in_dir(dir.path());
        let connection = connection("postgres://borg@localhost/borg");

        let error = tools.dump(&connection, &file).await.unwrap_err();

        assert_eq!(
            error.to_string(),
            "`pg_dump` was not found: install the PostgreSQL client programs, version 19 or \
             newer, or set PG_DUMP_BINARY to the program's path"
        );
        let error = tools.restore(&connection, &file).await.unwrap_err();
        assert!(error.to_string().contains("PG_RESTORE_BINARY"), "{error}");
    }

    #[tokio::test]
    async fn a_program_that_cannot_start_or_fails_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("dump");
        let tools = PgTools::in_dir(dir.path());
        let connection = connection("postgres://borg:hunter2@localhost/borg");

        let missing_file = tools.restore(&connection, &file).await.unwrap_err();
        assert!(matches!(missing_file, PgToolError::Io(Tool::Restore, _)));
        let missing_file = tools.dump(&connection, &file).await.unwrap_err();
        assert!(matches!(missing_file, PgToolError::Io(Tool::Dump, _)));

        tokio::fs::write(&file, "").await.unwrap();
        tokio::fs::write(dir.path().join("pg_dump"), "")
            .await
            .unwrap();
        let not_executable = tools.dump(&connection, &file).await.unwrap_err();
        assert!(
            not_executable
                .to_string()
                .starts_with("could not run pg_dump")
        );

        write_script(
            &dir.path().join("pg_restore"),
            "#!/bin/sh\necho \"no: $*\" >&2\nexit 3\n",
        )
        .await;
        let failed = tools
            .restore(&connection, &file)
            .await
            .unwrap_err()
            .to_string();
        assert!(failed.contains("pg_restore failed"), "{failed}");
        assert!(failed.contains("--single-transaction"), "{failed}");
        assert!(!failed.contains("hunter2"), "{failed}");
    }
}
