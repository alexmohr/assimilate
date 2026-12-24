// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Messages tests send, and taking apart those they expect, failing the test
//! on any other.

use shared::{
    database::{
        DatabaseRestore, DatabaseRestoreTarget, DatabaseRuntime, DatabaseSourceId,
        DiscoveredDatabaseSource, DumpFormat,
    },
    protocol::AgentToServer,
    time::Timestamp,
    types::{BackupWarningKind, RepoId},
};

use crate::executor::{ExecutorCommand, ScanDatabasesRequest, make_failed_report};

/// A restore of the `orders` database dumped from the `shop/db` Kubernetes
/// source, back onto that source.
pub fn orders_restore() -> DatabaseRestore {
    DatabaseRestore {
        source: DatabaseSourceId {
            runtime: DatabaseRuntime::Kubernetes,
            namespace: "shop".to_owned(),
            name: "db".to_owned(),
        },
        database: "orders".to_owned(),
        archive_path: "var/lib/assimilate/database-dumps/schedule-1/orders.pgdump".to_owned(),
        format: DumpFormat::PgCustom,
        target: DatabaseRestoreTarget::Original,
    }
}

/// The request id, sources and error of a database scan answer.
pub fn database_scan_result(
    reply: Option<AgentToServer>,
) -> (String, Vec<DiscoveredDatabaseSource>, Option<String>) {
    match reply {
        Some(AgentToServer::DatabaseScanResult {
            request_id,
            sources,
            error,
            ..
        }) => (request_id, sources, error),
        other => panic!("expected a database scan result, got {other:?}"),
    }
}

/// The scan request handed to the executor.
pub fn scan_databases_request(command: Option<ExecutorCommand>) -> ScanDatabasesRequest {
    match command {
        Some(ExecutorCommand::ScanDatabases(request)) => request,
        _ => panic!("expected a database scan request for the executor"),
    }
}

/// The completion of a backup run that failed.
pub fn completed(run_id: &str) -> AgentToServer {
    AgentToServer::BackupCompleted {
        report: make_failed_report(
            RepoId(1),
            None,
            Timestamp::now(),
            "failed".to_owned(),
            Some(run_id.to_owned()),
            None,
        ),
        warning_kind: BackupWarningKind::General,
        only_canary_failed: false,
        incomplete: false,
    }
}
