// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Postgres support for domain types stored in `TEXT` columns.
//!
//! Each type below is read back from its stored `Display` form with
//! `FromStr`, so a stored value that names no variant fails the row read
//! instead of silently becoming some default.

use sqlx::{
    Decode, Postgres, Type,
    error::BoxDynError,
    postgres::{PgTypeInfo, PgValueRef},
};

use crate::{
    archive_growth::ArchiveGrowthStatus,
    database::{
        DatabaseEngine, DatabaseRuntime, DatabaseSelectionMode, DatabaseSourceKind, MysqlEngine,
    },
    hooks::HookSource,
    offsite::OffsiteCopyOutcome,
    protocol::RepoOpKind,
    provider::HostProvider,
    restore_test::RestoreTestStatus,
    server_backup::ServerBackupOutcome,
    snapshot::FsSnapshotMode,
    types::{
        ApiTokenScope, BorgEncryption, Compression, ExecutionMode, MachineWakeMode, OnFailure,
        QuotaAction, ReportStatus, RestoreRunStatus, RunEventTarget, RunEventType,
        ScheduleFilesMode, ScheduleType, ScheduleWakeOverride, Visibility,
    },
    vm::{VmSelectionMode, VmSnapshotMode, VmState},
};

macro_rules! text_column {
    ($($ty:ty),+ $(,)?) => {$(
        impl Type<Postgres> for $ty {
            fn type_info() -> PgTypeInfo {
                <String as Type<Postgres>>::type_info()
            }

            fn compatible(ty: &PgTypeInfo) -> bool {
                <String as Type<Postgres>>::compatible(ty)
            }
        }

        impl<'r> Decode<'r, Postgres> for $ty {
            fn decode(value: PgValueRef<'r>) -> Result<Self, BoxDynError> {
                let text = <&str as Decode<Postgres>>::decode(value)?;
                Ok(text.parse::<Self>()?)
            }
        }
    )+};
}

text_column!(
    ApiTokenScope,
    ArchiveGrowthStatus,
    BorgEncryption,
    Compression,
    DatabaseEngine,
    DatabaseRuntime,
    DatabaseSelectionMode,
    DatabaseSourceKind,
    ExecutionMode,
    FsSnapshotMode,
    HookSource,
    HostProvider,
    MachineWakeMode,
    MysqlEngine,
    OnFailure,
    QuotaAction,
    OffsiteCopyOutcome,
    RepoOpKind,
    ReportStatus,
    RestoreRunStatus,
    RestoreTestStatus,
    RunEventTarget,
    RunEventType,
    ScheduleFilesMode,
    ScheduleType,
    ScheduleWakeOverride,
    ServerBackupOutcome,
    Visibility,
    VmSelectionMode,
    VmSnapshotMode,
    VmState,
);
