// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Types describing the databases an agent dumps into a backup: the engines it
//! knows, the runtimes it finds them in (a Kubernetes cluster, Docker or Podman
//! containers, or the host itself), the per-host settings that choose which
//! ones are dumped, and the manifest written into each archive.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use utoipa::ToSchema;

/// Prefix of every pod annotation and container label the agent reads. A
/// domain the project owns through GitHub Pages, so it never collides with
/// another tool's keys.
pub const ANNOTATION_PREFIX: &str = "assimilate.alexmohr.github.io";

/// Annotation (on a pod) or label (on a container) naming the engine of a
/// database the operator marked by hand.
pub const ANNOTATION_DATABASE: &str = "assimilate.alexmohr.github.io/database";

/// Annotation naming the container the dump runs in. Without it, the pod's
/// first container is used.
pub const ANNOTATION_CONTAINER: &str = "assimilate.alexmohr.github.io/container";

/// Annotation or label naming the database role the dump connects as.
pub const ANNOTATION_USER: &str = "assimilate.alexmohr.github.io/user";

/// Annotation or label naming the variable in the database container's
/// environment that holds the password of [`ANNOTATION_USER`]. Its `_FILE`
/// twin, naming a file that holds it, is read too. Without it, the variables
/// the engine's official image is set up with are read.
pub const ANNOTATION_PASSWORD_ENV: &str = "assimilate.alexmohr.github.io/password-env";

/// Annotation or label listing the databases to dump, comma separated.
/// Without it, every database that accepts connections is dumped.
pub const ANNOTATION_DATABASES: &str = "assimilate.alexmohr.github.io/databases";

/// Role a dump connects as when the pod or container does not name one. Both
/// the official `postgres` image and `CloudNativePG` let it in over the local
/// socket. It is also the OS user a host dump runs as by default, which
/// peer authentication maps to the role of the same name.
pub const DEFAULT_POSTGRES_USER: &str = "postgres";

/// Account a `MySQL` or `MariaDB` dump connects as when the pod or container
/// does not name one.
pub const DEFAULT_MYSQL_USER: &str = "root";

/// Name of the source the host's own `PostgreSQL` server stands for. Every
/// server installed on the host is a source named after its engine.
pub const HOST_SOURCE_NAME: &str = "postgresql";

/// OS user a host `MySQL`, `MariaDB` or `MongoDB` dump runs as when the
/// settings name none. On Debian and Ubuntu, `root` reaches `MySQL` and
/// `MariaDB` over the socket without a password.
pub const DEFAULT_HOST_ROOT_USER: &str = "root";

/// Name of the one database an engine that dumps its whole server at once
/// reports: `Redis`, `Valkey` and `InfluxDB` 2 have no databases to pick
/// between, so the dump is named after the instance.
pub const INSTANCE_DATABASE: &str = "instance";

/// Directory the agent creates its dump pipes and manifest in when the
/// operator leaves it empty. Never below one of [`EXCLUDED_WHILE_DUMPING`],
/// which a run that dumps databases leaves out of the archive.
pub const DEFAULT_DUMP_DIR: &str = "/var/lib/assimilate/database-dumps";

/// Directories a run that dumps databases leaves out of its archive. Such a
/// run makes borg read special files as if they were regular ones, and these
/// hold the device nodes and kernel interfaces that would hang it or fill the
/// archive.
pub const EXCLUDED_WHILE_DUMPING: [&str; 4] = ["/dev", "/proc", "/sys", "/run"];

/// Path inside every archive that lists the database dumps it holds, relative
/// to the directory the dumps were streamed from.
pub const MANIFEST_FILE_NAME: &str = "databases.json";

/// Version of the manifest format, so a later reader can tell old archives
/// apart.
pub const MANIFEST_VERSION: u32 = 1;

/// A database engine the agent can dump.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum DatabaseEngine {
    /// `PostgreSQL`, dumped with `pg_dump` in custom format.
    Postgresql,
    /// `MySQL`, dumped with `mysqldump` as SQL.
    Mysql,
    /// `MariaDB`, dumped with `mariadb-dump` as SQL.
    Mariadb,
    /// `MongoDB`, dumped with `mongodump` as an archive.
    Mongodb,
    /// `SQLite`, a database file dumped with `sqlite3 .dump` as SQL. Its
    /// "databases" are the files' paths.
    Sqlite,
    /// `Redis`, its whole dataset dumped with `redis-cli --rdb` as an RDB
    /// file.
    Redis,
    /// `Valkey`, dumped like `Redis` with `valkey-cli --rdb`.
    Valkey,
    /// `InfluxDB` 2, all of it dumped with `influx backup` as a tar of the
    /// backup directory.
    Influxdb,
    /// `InfluxDB` 1, dumped one database at a time with `influxd backup
    /// -portable` as a tar of the backup directory.
    Influxdb1,
}

impl DatabaseEngine {
    /// File extension of one dump of this engine inside the archive.
    #[must_use]
    pub const fn dump_extension(self) -> &'static str {
        match self {
            Self::Postgresql => "pgdump",
            Self::Mysql | Self::Mariadb => "sql",
            Self::Mongodb => "mongoarchive",
            Self::Sqlite => "sqlite.sql",
            Self::Redis | Self::Valkey => "rdb",
            Self::Influxdb | Self::Influxdb1 => "influxbackup.tar",
        }
    }

    /// Format of one dump of this engine, as recorded in the manifest.
    #[must_use]
    pub const fn dump_format(self) -> DumpFormat {
        match self {
            Self::Postgresql => DumpFormat::PgCustom,
            Self::Mysql | Self::Mariadb => DumpFormat::MysqlSql,
            Self::Mongodb => DumpFormat::MongoArchive,
            Self::Sqlite => DumpFormat::SqliteSql,
            Self::Redis | Self::Valkey => DumpFormat::RedisRdb,
            Self::Influxdb | Self::Influxdb1 => DumpFormat::InfluxBackup,
        }
    }

    /// Whether the engine dumps its whole server in one go, under the single
    /// database [`INSTANCE_DATABASE`], instead of one database at a time.
    #[must_use]
    pub const fn dumps_whole_instance(self) -> bool {
        match self {
            Self::Redis | Self::Valkey | Self::Influxdb => true,
            Self::Postgresql
            | Self::Mysql
            | Self::Mariadb
            | Self::Mongodb
            | Self::Sqlite
            | Self::Influxdb1 => false,
        }
    }

    /// Whether a dump can be restored next to the database it came from. An
    /// engine that dumps its whole server holds one dataset, which a restore
    /// can only replace.
    #[must_use]
    pub const fn restores_into_new_database(self) -> bool {
        !self.dumps_whole_instance()
    }

    /// The account a dump connects as when the pod or container names none.
    /// Empty for `MongoDB`, whose account is read from the container's
    /// environment like its password, and for `SQLite`, which has no
    /// accounts, and for `Redis`, `Valkey` and `InfluxDB`, which sign in as
    /// their default account or with a token.
    #[must_use]
    pub const fn default_user(self) -> &'static str {
        match self {
            Self::Postgresql => DEFAULT_POSTGRES_USER,
            Self::Mysql | Self::Mariadb => DEFAULT_MYSQL_USER,
            Self::Mongodb
            | Self::Sqlite
            | Self::Redis
            | Self::Valkey
            | Self::Influxdb
            | Self::Influxdb1 => "",
        }
    }
}

/// How a database dump is encoded, so a restore knows which tool reads it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema, strum_macros::Display,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum DumpFormat {
    /// `pg_dump --format=custom`, read back with `pg_restore`.
    PgCustom,
    /// The SQL script `mysqldump` or `mariadb-dump` writes for one database,
    /// read back with the `mysql` or `mariadb` client.
    MysqlSql,
    /// `mongodump --archive` of one database, read back with `mongorestore`.
    MongoArchive,
    /// The SQL script `sqlite3 .dump` writes for one database file, read
    /// back with `sqlite3`.
    SqliteSql,
    /// The RDB file `redis-cli --rdb` or `valkey-cli --rdb` writes for a whole
    /// server, loaded back through a throwaway server it replicates from.
    RedisRdb,
    /// A tar of the directory `influx backup` (`InfluxDB` 2) or `influxd
    /// backup -portable` (`InfluxDB` 1) writes, read back with `influx
    /// restore` or `influxd restore -portable`.
    InfluxBackup,
}

/// Where a database source runs, which decides how the agent reaches it.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Default,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum DatabaseRuntime {
    /// A pod in the host's Kubernetes cluster, reached through the exec API.
    #[default]
    Kubernetes,
    /// A Docker or Podman container, reached through the engine's API socket.
    Docker,
    /// A server installed on the host, its clients run as a local OS user.
    Host,
}

/// How a database workload was found.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum DatabaseSourceKind {
    /// A `CloudNativePG` cluster, found by its `cnpg.io/cluster` label.
    CnpgCluster,
    /// A pod carrying the `assimilate.alexmohr.github.io/database` annotation.
    Annotated,
    /// A Docker or Podman container carrying the
    /// `assimilate.alexmohr.github.io/database` label.
    Container,
    /// A server installed on the host itself.
    Host,
}

/// Which database sources the per-source flags select.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    Default,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum DatabaseSelectionMode {
    /// Dump every source the agent finds except the ones turned off. A
    /// database deployed after the last scan is backed up rather than missed,
    /// which is why this is the default.
    #[default]
    All,
    /// Dump only the sources turned on.
    Selected,
}

impl DatabaseSelectionMode {
    /// Whether a source with no flag of its own is dumped under this mode.
    #[must_use]
    pub const fn includes_untouched(self) -> bool {
        match self {
            Self::All => true,
            Self::Selected => false,
        }
    }
}

/// Where a database source lives: unique per host. A pod or container would
/// change with every restart, so the workload or service is named instead.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, TS, ToSchema,
)]
#[ts(export)]
pub struct DatabaseSourceId {
    /// Where the source runs.
    #[serde(default)]
    pub runtime: DatabaseRuntime,
    /// The Kubernetes namespace, or the Compose project of a container.
    /// Empty for a container outside a Compose project and for the host.
    #[serde(default)]
    pub namespace: String,
    /// The `CloudNativePG` cluster, the annotated pod's owning workload, the
    /// container's Compose service or name, or [`HOST_SOURCE_NAME`].
    pub name: String,
}

impl std::fmt::Display for DatabaseSourceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.runtime {
            DatabaseRuntime::Kubernetes => write!(f, "{}/{}", self.namespace, self.name),
            DatabaseRuntime::Docker | DatabaseRuntime::Host if self.namespace.is_empty() => {
                write!(f, "{}:{}", self.runtime, self.name)
            }
            DatabaseRuntime::Docker | DatabaseRuntime::Host => {
                write!(f, "{}:{}/{}", self.runtime, self.namespace, self.name)
            }
        }
    }
}

/// How far a database dump of a running backup is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DumpPhase {
    /// The dump runs, but has sent no data yet: some engines write all of it
    /// to disk first.
    Preparing,
    /// Its data flows into the archive.
    Sending,
    /// All of it is in the archive.
    Finished,
    /// It failed, which stops the backup.
    Failed,
}

/// Where one database dump of a running backup is. Sent when the dump starts,
/// when its first byte arrives, every few seconds while it runs, and when it
/// ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DumpProgress {
    /// The source the database belongs to.
    pub source: DatabaseSourceId,
    /// The database, or [`INSTANCE_DATABASE`] for a dump of a whole server.
    pub database: String,
    /// How far the dump is.
    pub phase: DumpPhase,
    /// How long ago the dump started, in seconds.
    #[ts(type = "number")]
    pub elapsed_secs: u64,
    /// How many bytes it has sent so far.
    #[ts(type = "number")]
    pub bytes: u64,
}

impl DumpProgress {
    /// Whether the dump still runs.
    #[must_use]
    pub const fn is_running(&self) -> bool {
        match self.phase {
            DumpPhase::Preparing | DumpPhase::Sending => true,
            DumpPhase::Finished | DumpPhase::Failed => false,
        }
    }

    /// Whether `other` reports on the same dump.
    #[must_use]
    pub fn is_same_dump(&self, other: &Self) -> bool {
        self.source == other.source && self.database == other.database
    }
}

/// A database workload as the agent last saw it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct DiscoveredDatabaseSource {
    /// Where the source lives.
    #[serde(flatten)]
    #[ts(flatten)]
    pub id: DatabaseSourceId,
    /// How it was found.
    pub kind: DatabaseSourceKind,
    /// Its engine.
    pub engine: DatabaseEngine,
    /// Where a dump would run right now: the pod, the container's name, or
    /// the socket directory on the host (empty for the default one).
    pub pod: String,
    /// The container inside that pod, or the OS user a host dump runs as.
    /// Empty for a container, which is its own place to run.
    pub container: String,
    /// The databases a dump would include.
    pub databases: Vec<String>,
    /// Why the databases could not be listed, when they could not.
    #[serde(default)]
    pub error: Option<String>,
}

/// The operator's choice for one source, delivered to the agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseSourceConfig {
    /// Which source this is.
    #[serde(flatten)]
    pub id: DatabaseSourceId,
    /// Whether it is dumped, or `None` when nobody decided and the host's
    /// [`DatabaseBackupConfig::selection`] answers instead.
    #[serde(default)]
    pub included: Option<bool>,
}

/// Which `MySQL`-compatible server is installed on a host, which decides the
/// client programs.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    Serialize,
    Deserialize,
    TS,
    ToSchema,
    strum_macros::Display,
    strum_macros::EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[ts(export)]
pub enum MysqlEngine {
    /// `MySQL`, with `mysqldump` and `mysql`.
    #[default]
    Mysql,
    /// `MariaDB`, with `mariadb-dump` and `mariadb`.
    Mariadb,
}

impl From<MysqlEngine> for DatabaseEngine {
    fn from(engine: MysqlEngine) -> Self {
        match engine {
            MysqlEngine::Mysql => Self::Mysql,
            MysqlEngine::Mariadb => Self::Mariadb,
        }
    }
}

/// `MySQL` or `MariaDB` installed on the host. Its clients run as an OS user
/// that signs in on its own: over the socket as the account of the same
/// name, or with the password in its `~/.my.cnf`. Assimilate holds none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct HostMysql {
    /// Whether it is dumped.
    #[serde(default)]
    pub enabled: bool,
    /// Which server it is.
    #[serde(default)]
    pub engine: MysqlEngine,
    /// The OS user the clients run as, `None` for [`DEFAULT_HOST_ROOT_USER`].
    #[serde(default)]
    pub os_user: Option<String>,
    /// The server's Unix socket, `None` for the client's default.
    #[serde(default)]
    pub socket: Option<String>,
    /// The server's TCP port on `127.0.0.1`, `None` to connect over the
    /// socket.
    #[serde(default)]
    pub port: Option<u16>,
    /// Directory holding the client programs, `None` to find them on the
    /// agent's `PATH`.
    #[serde(default)]
    pub bin_dir: Option<String>,
}

/// `MongoDB` installed on the host. A server with access control on is
/// reached through a config file of the database tools naming its `uri`,
/// account and password included, which Assimilate never reads itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct HostMongodb {
    /// Whether it is dumped.
    #[serde(default)]
    pub enabled: bool,
    /// The OS user the programs run as, `None` for
    /// [`DEFAULT_HOST_ROOT_USER`].
    #[serde(default)]
    pub os_user: Option<String>,
    /// The server's port on `127.0.0.1`, `None` for 27017. Ignored when a
    /// config file names the server.
    #[serde(default)]
    pub port: Option<u16>,
    /// A `mongodump` config file holding `uri: mongodb://...`, `None` to
    /// connect without signing in.
    #[serde(default)]
    pub config_file: Option<String>,
    /// Directory holding the database tools and `mongosh`, `None` to find
    /// them on the agent's `PATH`.
    #[serde(default)]
    pub bin_dir: Option<String>,
}

/// `SQLite` database files on the host. `sqlite3` reads each file directly,
/// as an OS user allowed to; there is no server and no account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct HostSqlite {
    /// Whether they are dumped.
    #[serde(default)]
    pub enabled: bool,
    /// The OS user `sqlite3` runs as, `None` for [`DEFAULT_HOST_ROOT_USER`].
    #[serde(default)]
    pub os_user: Option<String>,
    /// The absolute paths of the database files.
    #[serde(default)]
    pub files: Vec<String>,
    /// Directory holding `sqlite3`, `None` to find it on the agent's `PATH`.
    #[serde(default)]
    pub bin_dir: Option<String>,
}

/// Which runtimes a host looks for databases in, and how it reaches each.
/// Every one the host turns on must be reachable for a backup that dumps
/// databases to run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct DatabaseRuntimes {
    /// Whether the host's Kubernetes cluster is searched.
    #[serde(default)]
    pub kubernetes: bool,
    /// Kubeconfig file on the agent host. `None` uses the in-cluster service
    /// account, or `$KUBECONFIG` and `~/.kube/config`.
    #[serde(default)]
    pub kubeconfig_path: Option<String>,
    /// Whether Docker or Podman containers are searched.
    #[serde(default)]
    pub docker: bool,
    /// The engine's API socket. `None` uses `$DOCKER_HOST`, or
    /// `/var/run/docker.sock`.
    #[serde(default)]
    pub docker_socket: Option<String>,
    /// Whether `PostgreSQL` installed on the host is dumped.
    #[serde(default)]
    pub host: bool,
    /// The OS user host dumps run as, `None` for [`DEFAULT_POSTGRES_USER`].
    /// Peer authentication lets it in as the role of the same name; a
    /// password setup reads that user's `~/.pgpass`.
    #[serde(default)]
    pub host_os_user: Option<String>,
    /// Directory of the server's Unix socket, `None` for the client's
    /// default.
    #[serde(default)]
    pub host_socket_dir: Option<String>,
    /// The server's port, `None` for the client's default (5432).
    #[serde(default)]
    pub host_port: Option<u16>,
    /// Directory holding `pg_dump` and `psql`, `None` to find them on the
    /// agent's `PATH`. Lets a host with several versions installed side by
    /// side pick the one matching its server.
    #[serde(default)]
    pub host_bin_dir: Option<String>,
    /// `MySQL` or `MariaDB` installed on the host.
    #[serde(default)]
    pub host_mysql: HostMysql,
    /// `MongoDB` installed on the host.
    #[serde(default)]
    pub host_mongodb: HostMongodb,
    /// `SQLite` database files on the host.
    #[serde(default)]
    pub host_sqlite: HostSqlite,
}

impl DatabaseRuntimes {
    /// Whether any runtime is turned on.
    #[must_use]
    pub const fn any(&self) -> bool {
        self.kubernetes || self.docker || self.dumps_host()
    }

    /// Whether any server installed on the host is dumped.
    #[must_use]
    pub const fn dumps_host(&self) -> bool {
        self.host
            || self.host_mysql.enabled
            || self.host_mongodb.enabled
            || self.host_sqlite.enabled
    }

    /// Whether `runtime` is turned on, so a source there can be reached.
    #[must_use]
    pub const fn searches(&self, runtime: DatabaseRuntime) -> bool {
        match runtime {
            DatabaseRuntime::Kubernetes => self.kubernetes,
            DatabaseRuntime::Docker => self.docker,
            DatabaseRuntime::Host => self.dumps_host(),
        }
    }

    /// The OS user host dumps run as.
    #[must_use]
    pub fn host_os_user(&self) -> &str {
        self.host_os_user
            .as_deref()
            .unwrap_or(DEFAULT_POSTGRES_USER)
    }
}

/// A host's database dump settings, delivered to the agent as part of its
/// configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DatabaseBackupConfig {
    /// Whether this host dumps databases at all. A server no longer has this
    /// switch and always sends `true`; an agent still honours `false` from an
    /// older server, which dumps none of them.
    pub enabled: bool,
    /// Absolute directory on the agent host that holds the dump pipes and the
    /// manifest while a backup runs. It is what the archive stores them under.
    #[serde(default = "default_dump_dir")]
    pub dump_dir: String,
    /// Where the host looks for databases.
    #[serde(flatten)]
    pub runtimes: DatabaseRuntimes,
    /// Which sources the per-source flags select.
    #[serde(default)]
    pub selection: DatabaseSelectionMode,
    /// Per-source flags, for the sources the operator has touched.
    #[serde(default)]
    pub sources: Vec<DatabaseSourceConfig>,
}

fn default_dump_dir() -> String {
    DEFAULT_DUMP_DIR.to_owned()
}

impl Default for DatabaseBackupConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            dump_dir: default_dump_dir(),
            runtimes: DatabaseRuntimes::default(),
            selection: DatabaseSelectionMode::default(),
            sources: Vec::new(),
        }
    }
}

/// Whether `path` is an absolute POSIX path holding no `..`, so it names the
/// same file or directory whichever directory a program starts in.
///
/// It is POSIX wherever this runs: it names a path on a Unix agent's host or
/// in a container, which a Windows server still reads as rooted without a
/// drive letter.
#[must_use]
pub fn is_absolute_posix_path(path: &str) -> bool {
    path.starts_with('/')
        && std::path::Path::new(path)
            .components()
            .all(|component| !matches!(component, std::path::Component::ParentDir))
}

/// Whether `dir` is somewhere the agent may create dump pipes: an absolute
/// path, not below a directory a dumping run leaves out of the archive, and
/// without `..` components that could step back into one.
#[must_use]
pub fn is_valid_dump_dir(dir: &str) -> bool {
    let path = std::path::Path::new(dir);
    // Dumps are a Unix-agent feature, so `dir` is a POSIX path wherever this
    // runs. A Windows server would read `//dev/x` as a network share and `\`
    // as a separator, so it wouldn't see `/dev/x` where the agent does: the
    // path must be spelled with single forward slashes only.
    !dir.contains("//")
        && !dir.contains('\\')
        && is_absolute_posix_path(dir)
        && path.parent().is_some()
        && !EXCLUDED_WHILE_DUMPING
            .iter()
            .any(|excluded| path.starts_with(excluded))
}

impl DatabaseBackupConfig {
    /// Whether a source is dumped, under whichever direction
    /// [`DatabaseBackupConfig::selection`] reads the flags in.
    #[must_use]
    pub fn includes(&self, id: &DatabaseSourceId) -> bool {
        self.sources
            .iter()
            .find(|source| &source.id == id)
            .and_then(|source| source.included)
            .unwrap_or_else(|| self.selection.includes_untouched())
    }

    /// The sources somebody turned on by name, as opposed to those only
    /// [`DatabaseBackupConfig::selection`] includes.
    pub fn selected(&self) -> impl Iterator<Item = &DatabaseSourceId> {
        self.sources
            .iter()
            .filter(|source| source.included == Some(true))
            .map(|source| &source.id)
    }
}

/// One dump inside an archive, as listed in its manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct DatabaseManifestEntry {
    /// The source the dump came from.
    #[serde(flatten)]
    #[ts(flatten)]
    pub source: DatabaseSourceId,
    /// How the source was found.
    pub kind: DatabaseSourceKind,
    /// Its engine.
    pub engine: DatabaseEngine,
    /// Where the dump ran: the pod, the container, or the host's socket
    /// directory.
    pub pod: String,
    /// The database dumped.
    pub database: String,
    /// The dump's path in the archive, relative to the manifest.
    pub path: String,
    /// How the dump is encoded.
    pub format: DumpFormat,
}

/// The list of database dumps an archive holds. Restores read it rather than
/// the server's tables, so an archive explains itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct DatabaseManifest {
    /// Format version, [`MANIFEST_VERSION`] for archives written by this build.
    pub version: u32,
    /// The dumps, in the order they were written.
    pub dumps: Vec<DatabaseManifestEntry>,
}

/// Longest database name `PostgreSQL` keeps, in bytes.
pub const MAX_DATABASE_NAME_BYTES: usize = 63;

/// Whether `name` may name the database a restore creates: 1 to
/// [`MAX_DATABASE_NAME_BYTES`] ASCII letters, digits, `_` and `-`, not
/// starting with `-` (so no client reads it as an option) or `pg_` (a
/// prefix `PostgreSQL` reserves).
#[must_use]
pub fn is_valid_new_database_name(name: &str) -> bool {
    (1..=MAX_DATABASE_NAME_BYTES).contains(&name.len())
        && !name.starts_with('-')
        && !name.starts_with("pg_")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Where a restore writes a dumped database.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[ts(export)]
pub enum DatabaseRestoreTarget {
    /// A new database of this name, created for the restore. The database
    /// the dump came from is left alone.
    NewDatabase {
        /// The new database's name.
        name: String,
    },
    /// The database the dump came from. What the dump holds is dropped
    /// there and recreated. `PostgreSQL` does that in one transaction, so a
    /// failed restore leaves the database as it was; `MySQL`, `MariaDB` and
    /// `MongoDB` replace one table or collection after the other, so a
    /// failed restore can leave some replaced and others not.
    Original,
}

/// A database dump restored where its source runs now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS, ToSchema)]
#[ts(export)]
pub struct DatabaseRestore {
    /// The source the dump came from. The agent looks up where it runs now,
    /// since its pod or container may have been replaced since.
    pub source: DatabaseSourceId,
    /// The database that was dumped.
    pub database: String,
    /// The dump's path in the archive.
    pub archive_path: String,
    /// How the dump is encoded.
    pub format: DumpFormat,
    /// Where it is restored to.
    pub target: DatabaseRestoreTarget,
}

impl DatabaseRestore {
    /// The database the restore writes into.
    #[must_use]
    pub fn target_database(&self) -> &str {
        match &self.target {
            DatabaseRestoreTarget::NewDatabase { name } => name,
            DatabaseRestoreTarget::Original => &self.database,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_runs_until_it_finishes_or_fails() {
        let dump = |database: &str, phase| DumpProgress {
            source: DatabaseSourceId {
                runtime: DatabaseRuntime::Docker,
                namespace: String::new(),
                name: "influxdb".to_owned(),
            },
            database: database.to_owned(),
            phase,
            elapsed_secs: 5,
            bytes: 0,
        };
        let preparing = dump(INSTANCE_DATABASE, DumpPhase::Preparing);
        assert!(preparing.is_running());
        assert!(dump(INSTANCE_DATABASE, DumpPhase::Sending).is_running());
        assert!(!dump(INSTANCE_DATABASE, DumpPhase::Finished).is_running());
        assert!(!dump(INSTANCE_DATABASE, DumpPhase::Failed).is_running());
        assert!(preparing.is_same_dump(&dump(INSTANCE_DATABASE, DumpPhase::Failed)));
        assert!(!preparing.is_same_dump(&dump("app", DumpPhase::Preparing)));
    }

    #[test]
    fn a_new_database_name_is_plain_and_short() {
        assert!(is_valid_new_database_name("orders_restored"));
        assert!(is_valid_new_database_name("wiki-2026-10-16"));
        assert!(is_valid_new_database_name(
            &"a".repeat(MAX_DATABASE_NAME_BYTES)
        ));
        for bad in [
            "",
            "-orders",
            "pg_orders",
            "orders db",
            "orders;drop",
            "\u{f6}rders",
        ] {
            assert!(!is_valid_new_database_name(bad), "{bad}");
        }
        assert!(!is_valid_new_database_name(
            &"a".repeat(MAX_DATABASE_NAME_BYTES + 1)
        ));
    }

    #[test]
    fn a_restore_writes_into_the_new_database_or_the_original() {
        let mut restore = DatabaseRestore {
            source: id("shop", "orders-db"),
            database: "orders".to_owned(),
            archive_path: "var/lib/assimilate/database-dumps/schedule-1/kubernetes/shop/orders-db/\
                           orders.pgdump"
                .to_owned(),
            format: DumpFormat::PgCustom,
            target: DatabaseRestoreTarget::Original,
        };
        assert_eq!(restore.target_database(), "orders");
        restore.target = DatabaseRestoreTarget::NewDatabase {
            name: "orders_restored".to_owned(),
        };
        assert_eq!(restore.target_database(), "orders_restored");
        assert_eq!(
            serde_json::to_value(&restore.target).unwrap(),
            serde_json::json!({"mode": "new_database", "name": "orders_restored"})
        );
    }

    fn id(namespace: &str, name: &str) -> DatabaseSourceId {
        DatabaseSourceId {
            runtime: DatabaseRuntime::Kubernetes,
            namespace: namespace.to_owned(),
            name: name.to_owned(),
        }
    }

    fn config(selection: DatabaseSelectionMode) -> DatabaseBackupConfig {
        DatabaseBackupConfig {
            enabled: true,
            dump_dir: DEFAULT_DUMP_DIR.to_owned(),
            runtimes: DatabaseRuntimes::default(),
            selection,
            sources: vec![
                DatabaseSourceConfig {
                    id: id("apps", "on"),
                    included: Some(true),
                },
                DatabaseSourceConfig {
                    id: id("apps", "off"),
                    included: Some(false),
                },
            ],
        }
    }

    #[test]
    fn a_flag_wins_over_the_selection_mode() {
        let all = config(DatabaseSelectionMode::All);
        assert!(all.includes(&id("apps", "on")));
        assert!(!all.includes(&id("apps", "off")));
        assert!(all.includes(&id("apps", "new")));

        let selected = config(DatabaseSelectionMode::Selected);
        assert!(selected.includes(&id("apps", "on")));
        assert!(!selected.includes(&id("apps", "off")));
        assert!(!selected.includes(&id("apps", "new")));
    }

    #[test]
    fn a_source_is_told_apart_by_its_namespace_and_runtime() {
        let selected = config(DatabaseSelectionMode::Selected);
        assert!(!selected.includes(&id("other", "on")));
        let in_docker = DatabaseSourceId {
            runtime: DatabaseRuntime::Docker,
            ..id("apps", "on")
        };
        assert!(!selected.includes(&in_docker));
    }

    #[test]
    fn each_runtime_names_its_sources_its_own_way() {
        let source = |runtime, namespace: &str, name: &str| {
            DatabaseSourceId {
                runtime,
                namespace: namespace.to_owned(),
                name: name.to_owned(),
            }
            .to_string()
        };
        assert_eq!(source(DatabaseRuntime::Kubernetes, "shop", "pg"), "shop/pg");
        assert_eq!(
            source(DatabaseRuntime::Docker, "", "wiki-db"),
            "docker:wiki-db"
        );
        assert_eq!(
            source(DatabaseRuntime::Docker, "wiki", "db"),
            "docker:wiki/db"
        );
        assert_eq!(
            source(DatabaseRuntime::Host, "", HOST_SOURCE_NAME),
            "host:postgresql"
        );
        assert_eq!(source(DatabaseRuntime::Host, "x", "y"), "host:x/y");
    }

    #[test]
    fn a_source_id_without_a_runtime_is_a_kubernetes_one() {
        let id: DatabaseSourceId = serde_json::from_str(r#"{"namespace":"a","name":"b"}"#).unwrap();
        assert_eq!(id.runtime, DatabaseRuntime::Kubernetes);
        let host: DatabaseSourceId =
            serde_json::from_str(r#"{"runtime":"host","name":"postgresql"}"#).unwrap();
        assert_eq!(host.namespace, "");
    }

    #[test]
    fn runtimes_say_whether_any_is_on_and_who_host_dumps_run_as() {
        let mut runtimes = DatabaseRuntimes::default();
        assert!(!runtimes.any());
        assert_eq!(runtimes.host_os_user(), DEFAULT_POSTGRES_USER);
        let turn_ons: [fn(&mut DatabaseRuntimes); 5] = [
            |r| r.kubernetes = true,
            |r| r.docker = true,
            |r| r.host = true,
            |r| r.host_mysql.enabled = true,
            |r| r.host_mongodb.enabled = true,
        ];
        for turn_on in turn_ons {
            let mut one = DatabaseRuntimes::default();
            turn_on(&mut one);
            assert!(one.any());
        }
        let mut mongodb = DatabaseRuntimes::default();
        mongodb.host_mongodb.enabled = true;
        assert!(mongodb.searches(DatabaseRuntime::Host));
        assert!(!mongodb.searches(DatabaseRuntime::Docker));
        runtimes.host_os_user = Some("pgadmin".to_owned());
        assert_eq!(runtimes.host_os_user(), "pgadmin");
    }

    #[test]
    fn absolute_posix_paths_start_at_the_root_and_never_step_back() {
        assert!(is_absolute_posix_path("/data/app.db"));
        assert!(is_absolute_posix_path("/data/backups..old"));
        assert!(!is_absolute_posix_path("data/app.db"));
        assert!(!is_absolute_posix_path("/data/../etc/shadow"));
        assert!(!is_absolute_posix_path(""));
    }

    #[test]
    fn dump_dirs_stay_out_of_the_excluded_trees() {
        assert!(is_valid_dump_dir(DEFAULT_DUMP_DIR));
        assert!(is_valid_dump_dir("/srv/dumps"));
        assert!(is_valid_dump_dir("/runner/dumps"));
        assert!(!is_valid_dump_dir("relative/dumps"));
        assert!(!is_valid_dump_dir("/"));
        assert!(!is_valid_dump_dir("/run/assimilate"));
        assert!(!is_valid_dump_dir("/dev"));
        assert!(!is_valid_dump_dir("/srv/../run/x"));
        // What a Windows server would parse differently from the agent.
        assert!(!is_valid_dump_dir("//dev/shm/x"));
        assert!(!is_valid_dump_dir("/srv//dumps"));
        assert!(!is_valid_dump_dir("\\dev\\shm"));
        assert!(!is_valid_dump_dir("/srv\\..\\dev"));
    }

    #[test]
    fn a_config_without_a_dump_dir_gets_the_default() {
        let config: DatabaseBackupConfig =
            serde_json::from_str(r#"{"enabled":true}"#).unwrap_or_default();
        assert!(config.enabled);
        assert_eq!(config.dump_dir, DEFAULT_DUMP_DIR);
        assert_eq!(config.runtimes, DatabaseRuntimes::default());
        assert_eq!(DatabaseBackupConfig::default().dump_dir, DEFAULT_DUMP_DIR);
    }

    #[test]
    fn engines_round_trip_through_their_wire_names() {
        assert_eq!(DatabaseEngine::Postgresql.to_string(), "postgresql");
        assert_eq!(
            "postgresql".parse::<DatabaseEngine>().ok(),
            Some(DatabaseEngine::Postgresql)
        );
        assert!("oracle".parse::<DatabaseEngine>().is_err());
        assert_eq!(DatabaseEngine::Postgresql.dump_extension(), "pgdump");
        assert_eq!(
            DatabaseEngine::Postgresql.dump_format(),
            DumpFormat::PgCustom
        );
    }

    #[test]
    fn every_engine_has_its_own_format_extension_and_account() {
        let engines = [
            (
                DatabaseEngine::Mysql,
                "mysql",
                "sql",
                DumpFormat::MysqlSql,
                "root",
            ),
            (
                DatabaseEngine::Mariadb,
                "mariadb",
                "sql",
                DumpFormat::MysqlSql,
                "root",
            ),
            (
                DatabaseEngine::Mongodb,
                "mongodb",
                "mongoarchive",
                DumpFormat::MongoArchive,
                "",
            ),
            (
                DatabaseEngine::Postgresql,
                "postgresql",
                "pgdump",
                DumpFormat::PgCustom,
                "postgres",
            ),
            (
                DatabaseEngine::Sqlite,
                "sqlite",
                "sqlite.sql",
                DumpFormat::SqliteSql,
                "",
            ),
            (
                DatabaseEngine::Redis,
                "redis",
                "rdb",
                DumpFormat::RedisRdb,
                "",
            ),
            (
                DatabaseEngine::Valkey,
                "valkey",
                "rdb",
                DumpFormat::RedisRdb,
                "",
            ),
            (
                DatabaseEngine::Influxdb,
                "influxdb",
                "influxbackup.tar",
                DumpFormat::InfluxBackup,
                "",
            ),
            (
                DatabaseEngine::Influxdb1,
                "influxdb1",
                "influxbackup.tar",
                DumpFormat::InfluxBackup,
                "",
            ),
        ];
        for (engine, name, extension, format, user) in engines {
            assert_eq!(name.parse::<DatabaseEngine>().ok(), Some(engine));
            assert_eq!(engine.to_string(), name);
            assert_eq!(engine.dump_extension(), extension);
            assert_eq!(engine.dump_format(), format);
            assert_eq!(engine.default_user(), user);
        }
        assert_eq!(DumpFormat::MysqlSql.to_string(), "mysql_sql");
        assert_eq!(DumpFormat::MongoArchive.to_string(), "mongo_archive");
        assert_eq!(DumpFormat::SqliteSql.to_string(), "sqlite_sql");
        assert_eq!(DumpFormat::RedisRdb.to_string(), "redis_rdb");
        assert_eq!(DumpFormat::InfluxBackup.to_string(), "influx_backup");
    }

    #[test]
    fn only_some_engines_dump_their_whole_server_and_restore_next_to_it() {
        let engines = [
            (DatabaseEngine::Postgresql, false, true),
            (DatabaseEngine::Mysql, false, true),
            (DatabaseEngine::Mariadb, false, true),
            (DatabaseEngine::Mongodb, false, true),
            (DatabaseEngine::Sqlite, false, true),
            (DatabaseEngine::Redis, true, false),
            (DatabaseEngine::Valkey, true, false),
            (DatabaseEngine::Influxdb, true, false),
            (DatabaseEngine::Influxdb1, false, true),
        ];
        for (engine, whole_instance, new_database) in engines {
            assert_eq!(engine.dumps_whole_instance(), whole_instance, "{engine}");
            assert_eq!(
                engine.restores_into_new_database(),
                new_database,
                "{engine}"
            );
        }
    }

    #[test]
    fn a_host_mysql_names_its_engine() {
        assert_eq!(
            DatabaseEngine::from(MysqlEngine::Mysql),
            DatabaseEngine::Mysql
        );
        assert_eq!(
            DatabaseEngine::from(MysqlEngine::Mariadb),
            DatabaseEngine::Mariadb
        );
        let runtimes: DatabaseRuntimes = serde_json::from_str(
            r#"{"host_mysql":{"enabled":true,"engine":"mariadb"},"host_mongodb":{"port":27018}}"#,
        )
        .unwrap();
        assert!(runtimes.host_mysql.enabled);
        assert_eq!(runtimes.host_mysql.engine, MysqlEngine::Mariadb);
        assert!(!runtimes.host_mongodb.enabled);
        assert_eq!(runtimes.host_mongodb.port, Some(27018));
    }

    #[test]
    fn host_sqlite_files_count_as_a_host_server() {
        let mut runtimes: DatabaseRuntimes =
            serde_json::from_str(r#"{"host_sqlite":{"files":["/srv/app/app.db"]}}"#).unwrap();
        assert_eq!(runtimes.host_sqlite.files, ["/srv/app/app.db"]);
        assert!(!runtimes.dumps_host());
        runtimes.host_sqlite.enabled = true;
        assert!(runtimes.dumps_host() && runtimes.searches(DatabaseRuntime::Host));
    }

    #[test]
    fn a_manifest_entry_names_its_source_flat() {
        let entry = DatabaseManifestEntry {
            source: id("apps", "pg"),
            kind: DatabaseSourceKind::CnpgCluster,
            engine: DatabaseEngine::Postgresql,
            pod: "pg-2".to_owned(),
            database: "shop".to_owned(),
            path: "apps/pg/shop.pgdump".to_owned(),
            format: DumpFormat::PgCustom,
        };
        let json = serde_json::to_value(&entry).unwrap_or_default();
        assert_eq!(
            json.get("runtime").and_then(|v| v.as_str()),
            Some("kubernetes")
        );
        assert_eq!(json.get("namespace").and_then(|v| v.as_str()), Some("apps"));
        assert_eq!(json.get("name").and_then(|v| v.as_str()), Some("pg"));
        assert_eq!(
            json.get("kind").and_then(|v| v.as_str()),
            Some("cnpg_cluster")
        );
        assert_eq!(
            json.get("format").and_then(|v| v.as_str()),
            Some("pg_custom")
        );
        assert_eq!(id("apps", "pg").to_string(), "apps/pg");
    }
}
