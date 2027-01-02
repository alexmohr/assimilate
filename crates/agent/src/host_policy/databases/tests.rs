// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use shared::database::{
    DatabaseRestoreTarget, DatabaseSourceId, HostMongodb, HostMysql, HostSqlite,
};

use super::*;
use crate::tests::files::set_mode;

/// A guarded host whose trusted files are the ones below a directory of
/// their own.
struct Host {
    dir: tempfile::TempDir,
    rules: DatabaseRules,
}

impl Host {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        set_mode(dir.path(), 0o755).await;
        let rules = DatabaseRules::Guarded(Guard::below(dir.path()));
        Self { dir, rules }
    }

    fn path(&self, name: &str) -> String {
        self.dir.path().join(name).to_string_lossy().into_owned()
    }

    async fn directory(&self, name: &str, mode: u32) -> String {
        let path = self.path(name);
        tokio::fs::create_dir_all(&path).await.unwrap();
        set_mode(Path::new(&path), mode).await;
        path
    }

    async fn file(&self, name: &str, content: &[u8]) -> String {
        let path = self.path(name);
        tokio::fs::write(&path, content).await.unwrap();
        set_mode(Path::new(&path), 0o600).await;
        path
    }

    async fn refuses(&self, runtimes: &DatabaseRuntimes) -> String {
        let refused = self.rules.check_runtimes(runtimes).await;
        refused.unwrap_err().to_string()
    }
}

fn with_kubeconfig(path: String) -> DatabaseRuntimes {
    DatabaseRuntimes {
        kubernetes: true,
        kubeconfig_path: Some(path),
        ..DatabaseRuntimes::default()
    }
}

fn with_programs(dir: String) -> DatabaseRuntimes {
    DatabaseRuntimes {
        host: true,
        host_bin_dir: Some(dir),
        ..DatabaseRuntimes::default()
    }
}

fn restoring(runtime: DatabaseRuntime, format: DumpFormat, database: String) -> DatabaseRestore {
    DatabaseRestore {
        source: DatabaseSourceId {
            runtime,
            namespace: String::new(),
            name: "app".to_owned(),
        },
        database,
        archive_path: "dumps/manual/app.sql".to_owned(),
        format,
        target: DatabaseRestoreTarget::Original,
    }
}

#[test]
fn a_host_that_limits_hooks_is_guarded() {
    let rules = |hooks, database_dumps| {
        DatabaseRules::new(&HostPolicy {
            hooks,
            database_dumps,
            ..HostPolicy::default()
        })
    };
    let guarded = DatabaseRules::Guarded(Guard::of_the_host());

    assert_eq!(rules(HookPolicy::Any, true), DatabaseRules::Any);
    assert_eq!(rules(HookPolicy::Local, true), guarded);
    assert_eq!(rules(HookPolicy::Off, true), guarded);
    assert_eq!(rules(HookPolicy::Any, false), DatabaseRules::Off);
}

#[tokio::test]
async fn a_host_without_databases_refuses_everything_about_them() {
    let runtimes = DatabaseRuntimes::default();
    let restore = restoring(
        DatabaseRuntime::Host,
        DumpFormat::PgCustom,
        "shop".to_owned(),
    );

    let off = Err(PolicyRefusal::DatabaseDumpsOff);
    assert_eq!(DatabaseRules::Off.check_runtimes(&runtimes).await, off);
    assert_eq!(DatabaseRules::Off.check_restore(&restore).await, off);
    assert!(DatabaseRules::Any.check_runtimes(&runtimes).await.is_ok());
    assert!(DatabaseRules::Any.check_restore(&restore).await.is_ok());
}

#[tokio::test]
async fn programs_only_root_can_change_are_run() {
    let host = Host::new().await;
    let bin = host.directory("pg/bin", 0o755).await;

    let checked = host.rules.check_runtimes(&with_programs(bin.clone())).await;
    assert_eq!(checked, Ok(()));

    // Neither the directory itself nor one above it may be anyone's.
    set_mode(Path::new(&bin), 0o777).await;
    let refused = host.refuses(&with_programs(bin.clone())).await;
    assert!(
        refused.contains("the PostgreSQL programs directory"),
        "{refused}"
    );
    assert!(refused.contains("policy.toml"), "{refused}");
    set_mode(Path::new(&bin), 0o755).await;
    host.directory("pg", 0o775).await;
    let refused = host.refuses(&with_programs(bin)).await;
    assert!(refused.contains("writable by its group"), "{refused}");
}

#[tokio::test]
async fn programs_the_server_can_put_there_are_refused() {
    let host = Host::new().await;
    let restored = host.directory("agent/restore/bin", 0o755).await;
    let link = host.path("link");
    tokio::fs::symlink(&restored, &link).await.unwrap();

    let refused = host.refuses(&with_programs(restored)).await;
    assert!(refused.contains("the files the agent writes"), "{refused}");
    let refused = host.refuses(&with_programs(link)).await;
    assert!(refused.contains("symbolic link"), "{refused}");
    let refused = host.refuses(&with_programs("pg/bin".to_owned())).await;
    assert!(refused.contains("not an absolute path"), "{refused}");
}

#[tokio::test]
async fn every_engine_in_use_has_its_programs_checked() {
    let host = Host::new().await;
    let bin_dir = Some(host.directory("open", 0o777).await);
    let mysql = DatabaseRuntimes {
        host_mysql: HostMysql {
            enabled: true,
            bin_dir: bin_dir.clone(),
            ..HostMysql::default()
        },
        ..DatabaseRuntimes::default()
    };
    let mongodb = DatabaseRuntimes {
        host_mongodb: HostMongodb {
            enabled: true,
            bin_dir: bin_dir.clone(),
            ..HostMongodb::default()
        },
        ..DatabaseRuntimes::default()
    };
    let sqlite = DatabaseRuntimes {
        host_sqlite: HostSqlite {
            enabled: true,
            bin_dir,
            ..HostSqlite::default()
        },
        ..DatabaseRuntimes::default()
    };

    assert!(host.refuses(&mysql).await.contains("the MySQL programs"));
    assert!(
        host.refuses(&mongodb)
            .await
            .contains("the MongoDB programs")
    );
    assert!(host.refuses(&sqlite).await.contains("the SQLite programs"));
    let mut unused = sqlite;
    unused.host_sqlite.enabled = false;
    assert_eq!(host.rules.check_runtimes(&unused).await, Ok(()));
}

#[tokio::test]
async fn a_kubeconfig_has_to_be_roots() {
    let host = Host::new().await;
    let kubeconfig = host.file("kubeconfig", b"").await;

    let runtimes = with_kubeconfig(kubeconfig.clone());
    assert_eq!(host.rules.check_runtimes(&runtimes).await, Ok(()));

    set_mode(Path::new(&kubeconfig), 0o666).await;
    let refused = host.refuses(&runtimes).await;
    assert!(refused.contains("the kubeconfig is refused"), "{refused}");
    let missing = with_kubeconfig(host.path("missing"));
    assert!(host.refuses(&missing).await.contains("missing"));
}

#[tokio::test]
async fn dump_pipes_stay_below_the_agents_directory() {
    let host = Host::new().await;
    let config = |dump_dir: String| DatabaseBackupConfig {
        dump_dir,
        ..DatabaseBackupConfig::default()
    };

    for allowed in ["agent/dumps", "agent/dumps/db"] {
        let config = config(host.path(allowed));
        assert_eq!(host.rules.check(&config).await, Ok(()), "{allowed}");
    }
    for refused in ["etc", "agent", "agent/dumps/../../etc", "agent/dumps2"] {
        let config = config(host.path(refused));
        let refusal = host.rules.check(&config).await.unwrap_err().to_string();
        assert!(refusal.contains("the dump directory"), "{refusal}");
    }
    let anywhere = config("/srv/dumps".to_owned());
    assert_eq!(DatabaseRules::Any.check(&anywhere).await, Ok(()));
    let open = DatabaseBackupConfig {
        runtimes: with_programs(host.directory("open", 0o777).await),
        ..config(host.path("agent/dumps"))
    };
    assert!(host.rules.check(&open).await.is_err());
}

#[tokio::test]
async fn an_sqlite_restore_on_the_host_needs_a_database_there() {
    let host = Host::new().await;
    host.directory("agent", 0o755).await;
    let check = async |database: String| {
        let restore = restoring(DatabaseRuntime::Host, DumpFormat::SqliteSql, database);
        host.rules.check_restore(&restore).await
    };

    let database = host.file("app.db", b"SQLite format 3\0 and the rest").await;
    assert_eq!(check(database.clone()).await, Ok(()));

    let link = host.path("link.db");
    tokio::fs::symlink(&database, &link).await.unwrap();
    let planted = host.file("agent/app.db", b"SQLite format 3\0").await;
    tokio::fs::symlink(host.path("agent"), host.path("data"))
        .await
        .unwrap();
    let crontab = host.file("crontab", b"SQLite format").await;
    for (file, problem) in [
        (planted, "the files the agent writes"),
        (crontab, "is not an SQLite database"),
        (host.path("missing.db"), "cannot be read"),
        (link, "is a symbolic link"),
        (host.path("data/app.db"), "leads through the symbolic link"),
    ] {
        let refusal = check(file).await.unwrap_err().to_string();
        assert!(refusal.contains(problem), "{refusal}");
    }
}

#[tokio::test]
async fn databases_elsewhere_are_not_files_of_the_host() {
    let host = Host::new().await;
    for (runtime, format) in [
        (DatabaseRuntime::Docker, DumpFormat::SqliteSql),
        (DatabaseRuntime::Host, DumpFormat::PgCustom),
    ] {
        let restore = restoring(runtime, format, "/data/app.db".to_owned());
        assert_eq!(host.rules.check_restore(&restore).await, Ok(()));
    }
}
