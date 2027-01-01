// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Brings the database to the schema this server needs.
//!
//! `0001_baseline.sql` replaces the 153 migrations up to version
//! [`LAST_SQUASHED`]. A database that ran all of them has the baseline's
//! schema, so its history is rewritten to say so and nothing else changes. One
//! that ran only some of them is refused: the steps it lacks are gone.

use std::collections::HashMap;

use sqlx::{
    PgPool,
    migrate::{MigrateError, Migrator},
};

/// The migrations of this server.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// The migration that stands for the squashed ones.
const BASELINE: i64 = 1;

/// The newest squashed migration, and how many there were.
const LAST_SQUASHED: i64 = 20_261_230_110_000;
const SQUASHED: usize = 153;

/// The server that brings an older database to [`LAST_SQUASHED`].
const BRIDGE: &str = "server 0.1.1010 (image ghcr.io/alexmohr/assimilate:sha-6884633)";

/// Why the database could not be brought to this server's schema.
#[derive(Debug, thiserror::Error)]
pub enum SchemaError {
    /// A query on the migration history failed.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// A migration failed, or the history has one this server does not know.
    #[error("migration error: {0}")]
    Migration(#[from] MigrateError),
    /// The database did not run every squashed migration.
    #[error(
        "the database is from a version this server can no longer upgrade; nothing was changed. \
         Start {BRIDGE} on it once, then this version again. See \
         https://alexmohr.github.io/assimilate/docs/getting-started/#upgrading-an-older-server"
    )]
    TooOld,
}

/// Runs the migrations the database lacks.
///
/// # Errors
///
/// Returns [`SchemaError::TooOld`] for a database that did not run every
/// squashed migration, and any other [`SchemaError`] if a query or a migration
/// fails.
pub async fn run(pool: &PgPool) -> Result<(), SchemaError> {
    adopt_baseline(pool).await?;
    MIGRATOR.run(pool).await?;
    Ok(())
}

/// Records the baseline as applied in a database that ran the migrations it
/// replaces.
async fn adopt_baseline(pool: &PgPool) -> Result<(), SchemaError> {
    let has_history =
        sqlx::query_scalar!(r#"SELECT to_regclass('_sqlx_migrations') IS NOT NULL AS "found!""#)
            .fetch_one(pool)
            .await?;
    if !has_history {
        return Ok(());
    }

    let mut tx = pool.begin().await?;
    sqlx::query!("LOCK TABLE _sqlx_migrations IN EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    let applied: HashMap<i64, Vec<u8>> =
        sqlx::query!("SELECT version, checksum FROM _sqlx_migrations WHERE success")
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .map(|row| (row.version, row.checksum))
            .collect();
    let (Some(baseline), Some(first)) = (
        MIGRATOR.iter().find(|known| known.version == BASELINE),
        applied.get(&BASELINE),
    ) else {
        return Ok(());
    };
    if *first == *baseline.checksum {
        return Ok(());
    }

    // A migration this server still has is not one of the squashed ones, even
    // if its version is lower than theirs.
    let squashed: Vec<i64> = applied
        .into_keys()
        .filter(|version| *version == BASELINE || !MIGRATOR.version_exists(*version))
        .collect();
    if squashed.len() != SQUASHED || !squashed.contains(&LAST_SQUASHED) {
        // Returned from `main` it is printed as `TooOld`, without the way out.
        tracing::error!("{}", SchemaError::TooOld);
        return Err(SchemaError::TooOld);
    }
    sqlx::query!(
        "DELETE FROM _sqlx_migrations WHERE version = ANY($1)",
        &squashed
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query!(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES ($1, $2, true, $3, 0)",
        BASELINE,
        &*baseline.description,
        &*baseline.checksum,
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    tracing::info!("took over the database schema of an earlier version");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{logged, warnings_while};

    /// Makes the history look like that of a server from before the squash.
    async fn with_old_history(pool: &PgPool, versions: impl IntoIterator<Item = i64>) {
        let versions: Vec<i64> = versions.into_iter().collect();
        sqlx::query!("DELETE FROM _sqlx_migrations WHERE version = $1", BASELINE)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query!(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
             execution_time) SELECT version, 'old', true, 'old'::BYTEA, 1 FROM \
             UNNEST($1::BIGINT[]) AS version",
            &versions
        )
        .execute(pool)
        .await
        .unwrap();
    }

    /// Versions `1..` and the last one: as many as were squashed.
    fn every_squashed() -> impl Iterator<Item = i64> {
        (BASELINE..).take(SQUASHED - 1).chain([LAST_SQUASHED])
    }

    async fn history(pool: &PgPool) -> Vec<(i64, Vec<u8>)> {
        sqlx::query!("SELECT version, checksum FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await
            .unwrap()
            .into_iter()
            .map(|row| (row.version, row.checksum))
            .collect()
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = false)]
    async fn an_empty_database_gets_the_schema_and_a_second_start_changes_nothing(pool: PgPool) {
        run(&pool).await.unwrap();
        let first = history(&pool).await;
        assert_eq!(first.len(), MIGRATOR.iter().count());

        run(&pool).await.unwrap();
        assert_eq!(history(&pool).await, first);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_fully_migrated_database_is_taken_over_with_its_data(pool: PgPool) {
        let fresh = history(&pool).await;
        with_old_history(&pool, every_squashed()).await;
        sqlx::query!("INSERT INTO groups (name) VALUES ('kept')")
            .execute(&pool)
            .await
            .unwrap();

        run(&pool).await.unwrap();

        assert_eq!(history(&pool).await, fresh);
        let kept = sqlx::query_scalar!("SELECT name FROM groups")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(kept, ["kept"]);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_database_that_lacks_a_squashed_migration_is_refused_unchanged(pool: PgPool) {
        // One short, once at the end and once in the middle.
        for old in [
            (BASELINE..).take(SQUASHED - 1).collect::<Vec<_>>(),
            every_squashed().filter(|version| *version != 7).collect(),
        ] {
            sqlx::query!("DELETE FROM _sqlx_migrations")
                .execute(&pool)
                .await
                .unwrap();
            with_old_history(&pool, old).await;
            let before = history(&pool).await;

            let errors = warnings_while(async {
                let error = run(&pool).await.unwrap_err();
                assert!(matches!(error, SchemaError::TooOld), "{error}");
            })
            .await;

            assert!(logged(&errors, "nothing was changed"));
            assert!(logged(&errors, "sha-6884633"));
            assert_eq!(history(&pool).await, before);
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_database_a_newer_server_migrated_is_still_refused(pool: PgPool) {
        sqlx::query!(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, \
             execution_time) VALUES (99990101000000, 'newer', true, 'new'::BYTEA, 1)"
        )
        .execute(&pool)
        .await
        .unwrap();

        let error = run(&pool).await.unwrap_err();
        assert!(
            matches!(
                error,
                SchemaError::Migration(MigrateError::VersionMissing(99_990_101_000_000))
            ),
            "{error}"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = false)]
    async fn an_empty_history_counts_as_an_empty_database(pool: PgPool) {
        use sqlx::migrate::Migrate;

        let mut conn = pool.acquire().await.unwrap();
        conn.ensure_migrations_table("_sqlx_migrations")
            .await
            .unwrap();
        drop(conn);

        run(&pool).await.unwrap();
        assert_eq!(history(&pool).await.len(), MIGRATOR.iter().count());
    }
}
