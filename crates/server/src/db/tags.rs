// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use serde::Serialize;
use shared::time::Timestamp;
use sqlx::PgPool;

/// A user-assigned tag on a specific archive (e.g. `pre-upgrade`,
/// `weekly-baseline`), joined from the `archive_tags` and `archives` tables.
#[derive(Debug, Clone, Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ArchiveTag {
    /// Primary key of the tag row.
    pub id: i64,
    /// Repository the tagged archive belongs to, resolved via the
    /// `archives` table; `None` if the archive row could not be resolved.
    pub repo_id: Option<i64>,
    /// Name of the tagged archive, resolved via the `archives` table.
    pub archive_name: Option<String>,
    /// The tag text itself.
    pub tag: String,
    /// ID of the user who created the tag, if known.
    pub created_by: Option<i64>,
    /// Timestamp at which the tag was created.
    pub created_at: Timestamp,
}

/// Tags archive `archive_name` of `repo_id`, or returns `None` when the server
/// knows no such archive in that repository.
///
/// An archive is known once it has a row in `archives` (it was indexed, or
/// its borg id was recorded) or a backup report names it (it was created by a
/// backup or imported by a sync), which is also what the archive list shows.
/// A reported archive that has not been indexed yet gets its `archives` row
/// here; a name the server knows nothing about never does.
///
/// # Errors
///
/// Returns an error if the database query fails.
pub async fn add_tag(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    tag: &str,
    created_by: Option<i64>,
) -> Result<Option<ArchiveTag>, sqlx::Error> {
    sqlx::query!(
        "INSERT INTO archives (repo_id, name) SELECT $1, $2 WHERE EXISTS (SELECT 1 FROM \
         backup_reports WHERE repo_id = $1 AND archive_name = $2) ON CONFLICT (repo_id, name) DO \
         NOTHING",
        repo_id,
        archive_name,
    )
    .execute(pool)
    .await?;

    sqlx::query_as!(
        ArchiveTag,
        "INSERT INTO archive_tags (archive_id, tag, created_by)
         SELECT a.id, $3, $4 FROM archives a WHERE a.repo_id = $1 AND a.name = $2
         RETURNING id,
                   (SELECT repo_id FROM archives WHERE id = archive_tags.archive_id) AS repo_id,
                   (SELECT name   FROM archives WHERE id = archive_tags.archive_id) AS \
         archive_name,
                   tag, created_by, created_at",
        repo_id,
        archive_name,
        tag,
        created_by,
    )
    .fetch_optional(pool)
    .await
}

/// # Errors
///
/// Returns an error if the database query fails.
pub async fn remove_tag(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
    tag: &str,
) -> Result<bool, sqlx::Error> {
    let result = sqlx::query!(
        "DELETE FROM archive_tags t USING archives a WHERE a.id = t.archive_id AND a.repo_id = $1 \
         AND a.name = $2 AND t.tag = $3",
        repo_id,
        archive_name,
        tag,
    )
    .execute(pool)
    .await?;

    Ok(result.rows_affected() > 0)
}

/// # Errors
///
/// Returns an error if the database query fails.
pub async fn list_tags_for_archive(
    pool: &PgPool,
    repo_id: i64,
    archive_name: &str,
) -> Result<Vec<ArchiveTag>, sqlx::Error> {
    sqlx::query_as!(
        ArchiveTag,
        "SELECT t.id, a.repo_id, a.name AS archive_name, t.tag, t.created_by, t.created_at FROM \
         archive_tags t JOIN archives a ON a.id = t.archive_id WHERE a.repo_id = $1 AND a.name = \
         $2 ORDER BY t.tag",
        repo_id,
        archive_name,
    )
    .fetch_all(pool)
    .await
}

/// # Errors
///
/// Returns an error if the database query fails.
pub async fn list_archives_by_tag(
    pool: &PgPool,
    repo_id: i64,
    tag: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar!(
        "SELECT DISTINCT a.name FROM archive_tags t JOIN archives a ON a.id = t.archive_id WHERE \
         a.repo_id = $1 AND t.tag = $2 ORDER BY a.name",
        repo_id,
        tag,
    )
    .fetch_all(pool)
    .await
}
