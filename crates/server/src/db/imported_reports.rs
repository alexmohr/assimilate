// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Reports a sync made up from archives it found in a repository, and the
//! schedules those archives name.

use sqlx::PgPool;

use crate::error::ApiError;

/// Credits the repository's imported archives to the schedules that wrote
/// them, and returns how many it credited.
///
/// An archive is imported when the server has no report of the run that wrote
/// it. Its name still says which schedule that was
/// ([`shared::archive_names::archive_name`]). Without the link the schedule
/// looks like it never backed up its host, although the archive is there.
///
/// The name alone is not trusted. The schedule has to back up this host to
/// this repository, and no run on record may tell more about the archive: one
/// that is still going, one that was under way when the archive was begun, or
/// one that lists it.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if the update fails.
pub async fn link_to_schedules(pool: &PgPool, repo_id: i64) -> Result<u64, ApiError> {
    let linked = sqlx::query!(
        r#"UPDATE backup_reports br SET schedule_id = s.id
           FROM agents a
           JOIN schedule_targets st ON st.agent_id = a.id
           JOIN schedules s ON s.id = st.schedule_id AND s.schedule_type = 'backup'
           JOIN schedule_repos sr ON sr.schedule_id = s.id
           WHERE br.repo_id = $1 AND sr.repo_id = br.repo_id AND a.id = br.agent_id
             AND br.schedule_id IS NULL AND br.run_id IS NULL AND br.borg_command IS NULL
             AND br.status = 'success' AND NOT br.incomplete
             AND starts_with(br.archive_name, a.hostname || '-s' || s.id || '-')
             AND substr(br.archive_name, length(a.hostname || '-s' || s.id || '-') + 1)
                 ~ '^[0-9]{4}-[0-9]{2}-[0-9]{2}T'
             AND NOT EXISTS (
                 SELECT 1 FROM backup_reports run
                 WHERE run.repo_id = br.repo_id AND run.agent_id = br.agent_id
                   AND run.schedule_id = s.id
                   AND (run.status IN ('pending', 'started')
                        OR br.started_at BETWEEN run.started_at AND run.finished_at
                        OR run.archive_name = br.archive_name))"#,
        repo_id,
    )
    .execute(pool)
    .await
    .map_err(ApiError::Database)?
    .rows_affected();
    Ok(linked)
}

#[cfg(test)]
mod tests {
    use shared::time::Timestamp;

    use super::*;
    use crate::{
        db,
        test_support::{build_test_state, insert_agent_schedule, insert_test_repo},
    };

    const HOSTNAME: &str = "web1";
    const BEGUN: &str = "2026-12-29T14:27:52Z";

    struct Fixture {
        pool: PgPool,
        agent_id: i64,
        repo_id: i64,
        schedule_id: i64,
    }

    impl Fixture {
        async fn new(pool: PgPool) -> Self {
            let state = build_test_state(pool, b"imported-reports");
            let repo_id = insert_test_repo(&state, "imported-reports").await;
            let agent_id = db::insert_agent(&state.pool, HOSTNAME, None, "hash", None, None)
                .await
                .unwrap()
                .id;
            let schedule_id =
                insert_agent_schedule(&state.pool, repo_id, agent_id, "nightly").await;
            Self {
                pool: state.pool,
                agent_id,
                repo_id,
                schedule_id,
            }
        }

        /// The name the schedule gives the archive begun at [`BEGUN`].
        fn archive(&self) -> String {
            format!("{HOSTNAME}-s{}-2026-12-29T14:27:52", self.schedule_id)
        }

        async fn import(&self, archive_name: &str) -> i64 {
            sqlx::query_scalar!(
                "INSERT INTO backup_reports (agent_id, repo_id, started_at, finished_at, status, \
                 archive_name) VALUES ($1, $2, $3, $3, 'success', $4) RETURNING id",
                self.agent_id,
                self.repo_id,
                BEGUN.parse::<Timestamp>().unwrap(),
                archive_name,
            )
            .fetch_one(&self.pool)
            .await
            .unwrap()
        }

        /// Records a run of the schedule.
        async fn run(&self, status: &str, from: &str, to: &str, archive_name: Option<&str>) {
            sqlx::query!(
                "INSERT INTO backup_reports (agent_id, repo_id, schedule_id, run_id, started_at, \
                 finished_at, status, archive_name) VALUES ($1, $2, $3, 'run', $4, $5, $6, $7)",
                self.agent_id,
                self.repo_id,
                self.schedule_id,
                from.parse::<Timestamp>().unwrap(),
                to.parse::<Timestamp>().unwrap(),
                status,
                archive_name,
            )
            .execute(&self.pool)
            .await
            .unwrap();
        }

        async fn schedule_of(&self, report_id: i64) -> Option<i64> {
            sqlx::query_scalar!(
                "SELECT schedule_id FROM backup_reports WHERE id = $1",
                report_id
            )
            .fetch_one(&self.pool)
            .await
            .unwrap()
        }

        /// Imports `archive_name` and returns the schedule it is credited to.
        async fn credited(&self, archive_name: &str) -> Option<i64> {
            let report_id = self.import(archive_name).await;
            link_to_schedules(&self.pool, self.repo_id).await.unwrap();
            self.schedule_of(report_id).await
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_archive_counts_for_the_schedule_it_names(pool: PgPool) {
        let fx = Fixture::new(pool).await;
        // Failed before the archive was begun, so it says nothing about it.
        fx.run(
            "failed",
            "2026-12-29T14:16:13Z",
            "2026-12-29T14:26:17Z",
            None,
        )
        .await;
        let report_id = fx.import(&fx.archive()).await;

        let linked = link_to_schedules(&fx.pool, fx.repo_id).await.unwrap();

        assert_eq!(linked, 1);
        assert_eq!(fx.schedule_of(report_id).await, Some(fx.schedule_id));
        assert_eq!(link_to_schedules(&fx.pool, fx.repo_id).await.unwrap(), 0);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_name_that_is_not_the_schedules_is_not_credited(pool: PgPool) {
        let fx = Fixture::new(pool).await;
        let id = fx.schedule_id;
        for name in [
            format!("{HOSTNAME}-2026-12-29T14:27:52"),
            format!("{HOSTNAME}-s{id}-manual"),
            format!("{HOSTNAME}-s{id}0-2026-12-29T14:27:52"),
            format!("other-{HOSTNAME}-s{id}-2026-12-29T14:27:52"),
            format!("incomplete:{HOSTNAME}-s{id}-2026-12-29T14:27:52"),
        ] {
            assert_eq!(fx.credited(&name).await, None, "{name}");
        }
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_schedule_that_does_not_write_there_gets_no_credit(pool: PgPool) {
        let fx = Fixture::new(pool).await;
        let other = db::insert_agent(&fx.pool, "db1", None, "hash", None, None)
            .await
            .unwrap();
        let foreign = insert_agent_schedule(&fx.pool, fx.repo_id, other.id, "other host").await;
        let name = format!("{HOSTNAME}-s{foreign}-2026-12-29T14:27:52");
        assert_eq!(fx.credited(&name).await, None);

        db::replace_schedule_repos(&fx.pool, fx.schedule_id, &[])
            .await
            .unwrap();
        assert_eq!(fx.credited(&fx.archive()).await, None);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_check_schedule_gets_no_credit(pool: PgPool) {
        let fx = Fixture::new(pool).await;
        sqlx::query!(
            "UPDATE schedules SET schedule_type = 'check' WHERE id = $1",
            fx.schedule_id
        )
        .execute(&fx.pool)
        .await
        .unwrap();
        assert_eq!(fx.credited(&fx.archive()).await, None);
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_run_on_record_says_more_than_the_archives_name(pool: PgPool) {
        let fx = Fixture::new(pool).await;
        let archive = fx.archive();
        for (status, from, to, listed, why) in [
            (
                "started",
                "2026-12-29T15:00:00Z",
                "2026-12-29T15:00:00Z",
                None,
                "a run is still going",
            ),
            (
                "failed",
                "2026-12-29T14:27:00Z",
                "2026-12-29T14:40:00Z",
                None,
                "a run that failed was writing it",
            ),
            (
                "warning",
                "2026-12-29T14:27:53Z",
                "2026-12-29T14:40:00Z",
                Some(archive.as_str()),
                "a run lists it",
            ),
        ] {
            fx.run(status, from, to, listed).await;
            assert_eq!(fx.credited(&archive).await, None, "{why}");
            sqlx::query!("DELETE FROM backup_reports")
                .execute(&fx.pool)
                .await
                .unwrap();
        }
        assert_eq!(fx.credited(&archive).await, Some(fx.schedule_id));
    }
}
