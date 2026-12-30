// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A backup the repository host did not let in has the login checked, when it
//! takes certificates.

use sqlx::PgPool;

use super::incomplete_tests::Fixture;
use crate::db;

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_refused_login_has_the_host_checked(pool: PgPool) {
    let fx = Fixture::new(pool).await;
    let pool = &fx.state.pool;
    // Nothing answers there, which is what the check then finds.
    sqlx::query!("UPDATE repo_hosts SET ssh_host = '127.0.0.1', ssh_port = 1")
        .execute(pool)
        .await
        .unwrap();
    let repo = db::get_repo_by_id(pool, fx.repo_id).await.unwrap();
    let (host, user) = (repo.repo_host_id, repo.ssh_user);
    db::append_only::upsert_login(pool, host, &user)
        .await
        .unwrap();
    db::append_only::set_certificates(pool, host, &user, true)
        .await
        .unwrap();
    let is_checked = async || {
        let login = db::append_only::get_login(pool, host, &user).await;
        login.unwrap().unwrap().checked_at.is_some()
    };

    fx.report_failure("borg create failed: Connection closed by remote host")
        .await;
    assert!(!is_checked().await);

    fx.report_failure("borg@host: Permission denied (publickey).")
        .await;
    assert!(is_checked().await);
}
