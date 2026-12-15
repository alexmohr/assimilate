// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Who is asking, and with which permissions.
//!
//! A session, a full API token and the server itself act with everything the
//! user holds. A restricted API token acts with only what both the user and
//! the token allow: the role permissions it lists, the repository permissions
//! it lists, and, when it names repositories, only on those. Every permission
//! check of a request goes through [`effective_permissions`] and
//! [`effective_repo_permissions`] here, so none of them can see more than the
//! token was given.
//!
//! The admin permission (**Delete Repo**) and **View All Repos** open every
//! repository without a per-repository grant. A token that names
//! repositories may not hold them; instead what they give its owner on a
//! named repository becomes a grant on it, so an admin's token for one
//! repository reaches that repository and nothing else.

use std::collections::{BTreeSet, HashMap};

use shared::{
    audit::{RepoPermission, RolePermission},
    types::ApiTokenPermissions,
};

use crate::{db, error::ApiError};

/// The identity a permission check is made for.
#[derive(Debug, Clone, Copy)]
pub struct Principal<'a> {
    /// The user acting.
    pub user_id: i64,
    /// What the restricted token used limits them to; `None` for a session,
    /// a full token or the server acting for the user.
    pub token: Option<&'a ApiTokenPermissions>,
}

impl Principal<'_> {
    /// `user_id` acting with everything they hold.
    #[must_use]
    pub const fn user(user_id: i64) -> Self {
        Self {
            user_id,
            token: None,
        }
    }
}

/// The role permissions `principal` acts with: the user's, narrowed to the
/// token's.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn effective_permissions(
    pool: &sqlx::PgPool,
    principal: Principal<'_>,
) -> Result<db::RoleRow, ApiError> {
    let role = db::get_effective_permissions(pool, principal.user_id).await?;
    Ok(principal
        .token
        .map_or_else(|| role.clone(), |token| narrow_role(&role, token)))
}

/// Whether `role`, as [`effective_permissions`] narrowed it for `principal`,
/// makes `principal` an admin over repository content: past every
/// per-repository grant, and into what only an admin sees, such as hidden
/// agents and system events.
///
/// A session or a full token is one whenever its role holds **Delete Repo**.
/// A restricted token holding **Delete Repo** is one only when it also holds
/// every repository permission, so that skipping the per-repository check
/// never gives it more than its own repository permissions do. Any other
/// token reaches repositories through [`effective_repo_permissions`] alone.
#[must_use]
pub fn administers_repos(principal: Principal<'_>, role: &db::RoleRow) -> bool {
    role.can_delete_repo
        && principal.token.is_none_or(|token| {
            RepoPermission::from_flags([true; 5])
                .into_iter()
                .all(|permission| token.has_repo(permission))
        })
}

/// Whether `role`'s **View All Repos** lets `principal` read every
/// repository without a per-repository grant: always for a session or a
/// full token, and for a restricted token only when it holds **View**.
#[must_use]
pub fn views_all_repos(principal: Principal<'_>, role: &db::RoleRow) -> bool {
    role.can_view_all_repos
        && principal
            .token
            .is_none_or(|token| token.has_repo(RepoPermission::View))
}

/// Whether `principal` reads every repository past per-repository grants,
/// and with that every repository's quota configuration and every host's
/// wake-on-LAN secrets: by [`administers_repos`] or [`views_all_repos`].
#[must_use]
pub fn reads_every_repo(principal: Principal<'_>, role: &db::RoleRow) -> bool {
    administers_repos(principal, role) || views_all_repos(principal, role)
}

/// Whether `principal` sees every agent: one who reads every repository by
/// [`reads_every_repo`], or holds **View All Agents** or **Upgrade Agent** -
/// deploying to a host means being able to see it.
#[must_use]
pub fn sees_all_agents(principal: Principal<'_>, role: &db::RoleRow) -> bool {
    reads_every_repo(principal, role) || role.can_view_all_agents || role.can_upgrade_agent
}

/// `role` with only what `token` keeps of it.
#[must_use]
pub fn narrow_role(role: &db::RoleRow, token: &ApiTokenPermissions) -> db::RoleRow {
    let keeps = |permission: RolePermission| {
        token.has_role(permission)
            && !(token.repo_ids.is_some()
                && ApiTokenPermissions::SPANNING_ROLE_PERMISSIONS.contains(&permission))
    };
    db::RoleRow {
        id: role.id,
        name: role.name.clone(),
        can_create_agent: role.can_create_agent && keeps(RolePermission::CreateAgent),
        can_delete_agent: role.can_delete_agent && keeps(RolePermission::DeleteAgent),
        can_delete_own_agent: role.can_delete_own_agent && keeps(RolePermission::DeleteOwnAgent),
        can_create_repo: role.can_create_repo && keeps(RolePermission::CreateRepo),
        can_delete_repo: role.can_delete_repo && keeps(RolePermission::DeleteRepo),
        can_delete_own_repo: role.can_delete_own_repo && keeps(RolePermission::DeleteOwnRepo),
        can_create_schedule: role.can_create_schedule && keeps(RolePermission::CreateSchedule),
        can_delete_schedule: role.can_delete_schedule && keeps(RolePermission::DeleteSchedule),
        can_delete_own_schedule: role.can_delete_own_schedule
            && keeps(RolePermission::DeleteOwnSchedule),
        can_manage_tags: role.can_manage_tags && keeps(RolePermission::ManageTags),
        can_view_all_repos: role.can_view_all_repos && keeps(RolePermission::ViewAllRepos),
        can_manage_tunnels: role.can_manage_tunnels && keeps(RolePermission::ManageTunnels),
        can_upgrade_agent: role.can_upgrade_agent && keeps(RolePermission::UpgradeAgent),
        can_view_all_agents: role.can_view_all_agents && keeps(RolePermission::ViewAllAgents),
        created_at: role.created_at,
    }
}

/// The per-repository grants `principal` acts with, one row per repository
/// that grants anything.
///
/// For a session or a full token these are the user's own and their groups'
/// grants. For a restricted token they are what its owner holds on each
/// repository it reaches - everything for an admin, view for a holder of
/// **View All Repos** - narrowed to the token's repository permissions.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn effective_repo_permissions(
    pool: &sqlx::PgPool,
    principal: Principal<'_>,
) -> Result<Vec<db::RepoPermissionRow>, ApiError> {
    let grants = db::list_effective_repo_permissions_for_user(pool, principal.user_id).await?;
    let Some(token) = principal.token else {
        return Ok(grants);
    };
    let role = db::get_effective_permissions(pool, principal.user_id).await?;
    let spans_every_repo = role.can_delete_repo || role.can_view_all_repos;
    let every_repo = if spans_every_repo {
        db::list_all_repos(pool)
            .await?
            .into_iter()
            .map(|repo| repo.id)
            .collect()
    } else {
        Vec::new()
    };
    Ok(token_grants(
        principal.user_id,
        &role,
        grants,
        &every_repo,
        token,
    ))
}

/// What `principal` holds on `repo_id`, under the rules of
/// [`effective_repo_permissions`]; `None` when nothing.
///
/// # Errors
///
/// Returns [`ApiError::Database`] if a query fails.
pub async fn effective_repo_permission(
    pool: &sqlx::PgPool,
    principal: Principal<'_>,
    repo_id: i64,
) -> Result<Option<db::RepoPermissionRow>, ApiError> {
    let grant = db::get_effective_repo_permission(pool, principal.user_id, repo_id).await?;
    let Some(token) = principal.token else {
        return Ok(grant);
    };
    let role = db::get_effective_permissions(pool, principal.user_id).await?;
    let spans_every_repo = role.can_delete_repo || role.can_view_all_repos;
    let every_repo = if spans_every_repo && db::repo_exists(pool, repo_id).await? {
        vec![repo_id]
    } else {
        Vec::new()
    };
    Ok(token_grants(
        principal.user_id,
        &role,
        grant.into_iter().collect(),
        &every_repo,
        token,
    )
    .into_iter()
    .find(|row| row.repo_id == repo_id))
}

/// The grants a restricted token acts with, given its owner's role, their
/// per-repository `grants` and, when their role spans every repository, the
/// ids of `every_repo`.
#[must_use]
pub fn token_grants(
    user_id: i64,
    role: &db::RoleRow,
    grants: Vec<db::RepoPermissionRow>,
    every_repo: &[i64],
    token: &ApiTokenPermissions,
) -> Vec<db::RepoPermissionRow> {
    let empty = |repo_id| db::RepoPermissionRow {
        user_id,
        repo_id,
        can_view: false,
        can_backup: false,
        can_modify_schedules: false,
        can_extract: false,
        can_delete: false,
    };
    let mut held: HashMap<i64, db::RepoPermissionRow> = grants
        .into_iter()
        .map(|grant| (grant.repo_id, grant))
        .collect();
    for &repo_id in every_repo {
        let grant = held.entry(repo_id).or_insert_with(|| empty(repo_id));
        if role.can_delete_repo {
            grant.can_view = true;
            grant.can_backup = true;
            grant.can_modify_schedules = true;
            grant.can_extract = true;
            grant.can_delete = true;
        } else if role.can_view_all_repos {
            grant.can_view = true;
        }
    }
    let repo_ids: BTreeSet<i64> = held.keys().copied().collect();
    repo_ids
        .into_iter()
        .filter(|&repo_id| token.reaches_repo(repo_id))
        .filter_map(|repo_id| held.remove(&repo_id))
        .map(|grant| db::RepoPermissionRow {
            can_view: grant.can_view && token.has_repo(RepoPermission::View),
            can_backup: grant.can_backup && token.has_repo(RepoPermission::Backup),
            can_modify_schedules: grant.can_modify_schedules
                && token.has_repo(RepoPermission::ModifySchedules),
            can_extract: grant.can_extract && token.has_repo(RepoPermission::Extract),
            can_delete: grant.can_delete && token.has_repo(RepoPermission::Delete),
            ..grant
        })
        .filter(|grant| {
            grant.can_view
                || grant.can_backup
                || grant.can_modify_schedules
                || grant.can_extract
                || grant.can_delete
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use shared::time::Timestamp;

    use super::*;

    fn role(admin: bool, view_all: bool) -> db::RoleRow {
        db::RoleRow {
            id: 0,
            name: "effective".to_owned(),
            can_create_agent: true,
            can_delete_agent: true,
            can_delete_own_agent: true,
            can_create_repo: true,
            can_delete_repo: admin,
            can_delete_own_repo: true,
            can_create_schedule: true,
            can_delete_schedule: true,
            can_delete_own_schedule: true,
            can_manage_tags: true,
            can_view_all_repos: view_all,
            can_manage_tunnels: true,
            can_upgrade_agent: true,
            can_view_all_agents: true,
            created_at: Timestamp::now(),
        }
    }

    fn grant(repo_id: i64, flags: [bool; 5]) -> db::RepoPermissionRow {
        let [
            can_view,
            can_backup,
            can_modify_schedules,
            can_extract,
            can_delete,
        ] = flags;
        db::RepoPermissionRow {
            user_id: 7,
            repo_id,
            can_view,
            can_backup,
            can_modify_schedules,
            can_extract,
            can_delete,
        }
    }

    fn token(
        role_permissions: &[RolePermission],
        repo_permissions: &[RepoPermission],
        repo_ids: Option<&[i64]>,
    ) -> ApiTokenPermissions {
        ApiTokenPermissions {
            role_permissions: role_permissions.to_vec(),
            repo_permissions: repo_permissions.to_vec(),
            repo_ids: repo_ids.map(<[i64]>::to_vec),
        }
    }

    fn flags(row: &db::RepoPermissionRow) -> (i64, [bool; 5]) {
        (
            row.repo_id,
            [
                row.can_view,
                row.can_backup,
                row.can_modify_schedules,
                row.can_extract,
                row.can_delete,
            ],
        )
    }

    #[test]
    fn a_token_keeps_only_the_role_permissions_both_it_and_the_user_hold() {
        let narrowed = narrow_role(
            &role(false, false),
            &token(
                &[RolePermission::CreateSchedule, RolePermission::DeleteRepo],
                &[],
                None,
            ),
        );
        assert!(narrowed.can_create_schedule);
        assert!(
            !narrowed.can_delete_repo,
            "the user is no admin, so the token is none either"
        );
        assert!(!narrowed.can_manage_tags, "the token was not given it");
        assert!(!narrowed.can_view_all_agents);
    }

    #[test]
    fn a_token_naming_repositories_never_spans_every_repository() {
        let narrowed = narrow_role(
            &role(true, true),
            &token(
                &ApiTokenPermissions::SPANNING_ROLE_PERMISSIONS,
                &[],
                Some(&[1]),
            ),
        );
        assert!(!narrowed.can_delete_repo);
        assert!(!narrowed.can_view_all_repos);
        assert!(!narrowed.can_view_all_agents);
        assert!(!narrowed.can_upgrade_agent);
        assert!(!sees_all_agents(Principal::user(1), &narrowed));
    }

    #[test]
    fn a_token_keeps_only_its_repository_permissions_of_the_users_grants() {
        let grants = vec![
            grant(1, [true, true, false, true, false]),
            grant(2, [false, true, false, false, false]),
        ];
        let rows = token_grants(
            7,
            &role(false, false),
            grants,
            &[],
            &token(&[], &[RepoPermission::View, RepoPermission::Delete], None),
        );
        assert_eq!(
            rows.iter().map(flags).collect::<Vec<_>>(),
            [(1, [true, false, false, false, false])],
            "repository 2 only granted backup, which the token lacks"
        );
    }

    #[test]
    fn an_admins_token_holds_its_permissions_on_the_repositories_it_names() {
        let rows = token_grants(
            7,
            &role(true, false),
            Vec::new(),
            &[1, 2, 3],
            &token(
                &[],
                &[RepoPermission::View, RepoPermission::Backup],
                Some(&[2, 9]),
            ),
        );
        assert_eq!(
            rows.iter().map(flags).collect::<Vec<_>>(),
            [(2, [true, true, false, false, false])],
            "repository 9 does not exist and 1 and 3 are not named"
        );
    }

    #[test]
    fn view_all_repos_becomes_a_view_grant_for_a_token() {
        let rows = token_grants(
            7,
            &role(false, true),
            vec![grant(3, [false, true, false, false, false])],
            &[3, 4],
            &token(&[], &[RepoPermission::View, RepoPermission::Backup], None),
        );
        assert_eq!(
            rows.iter().map(flags).collect::<Vec<_>>(),
            [
                (3, [true, true, false, false, false]),
                (4, [true, false, false, false, false]),
            ]
        );
    }

    #[test]
    fn a_token_never_gains_a_grant_its_owner_lacks() {
        let rows = token_grants(
            7,
            &role(false, false),
            vec![grant(5, [true, false, false, false, false])],
            &[],
            &token(
                &[],
                &[RepoPermission::View, RepoPermission::Extract],
                Some(&[5, 6]),
            ),
        );
        assert_eq!(
            rows.iter().map(flags).collect::<Vec<_>>(),
            [(5, [true, false, false, false, false])]
        );
    }

    // What a restricted token holds on one repository, which every
    // repository-scoped endpoint checks, follows the same rules as the list.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_holds_on_one_repository_what_it_holds_in_the_list(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"principal-test-key");
        let viewer = crate::test_support::insert_auth_user(&pool, "viewer").await;
        let admin = crate::test_support::insert_auth_user(&pool, "admin-owner").await;
        let named = crate::test_support::insert_test_repo(&state, "named").await;
        let other = crate::test_support::insert_test_repo(&state, "other").await;
        crate::test_support::grant_repo_view(&pool, viewer.user_id, named).await;
        crate::test_support::make_admin(&pool, admin.user_id).await;
        let backup_on_named = token(
            &[],
            &[RepoPermission::View, RepoPermission::Backup],
            Some(&[named]),
        );
        let on = |user_id, token: &ApiTokenPermissions, repo_id| {
            let pool = pool.clone();
            let token = token.clone();
            async move {
                effective_repo_permission(
                    &pool,
                    Principal {
                        user_id,
                        token: Some(&token),
                    },
                    repo_id,
                )
                .await
                .unwrap()
                .map(|row| flags(&row))
            }
        };

        assert_eq!(
            on(viewer.user_id, &backup_on_named, named).await,
            Some((named, [true, false, false, false, false])),
            "the token asked for backup, but its owner may only view"
        );
        assert_eq!(on(viewer.user_id, &backup_on_named, other).await, None);
        assert_eq!(
            on(admin.user_id, &backup_on_named, named).await,
            Some((named, [true, true, false, false, false])),
            "an admin's token holds what it names on what it names"
        );
        assert_eq!(
            on(admin.user_id, &backup_on_named, other).await,
            None,
            "the admin reaches every repository, the token only the one it names"
        );
        let anywhere = token(&[], &[RepoPermission::View], None);
        assert_eq!(
            on(admin.user_id, &anywhere, i64::MAX).await,
            None,
            "no such repository"
        );
        assert_eq!(
            effective_repo_permission(&pool, Principal::user(viewer.user_id), named)
                .await
                .unwrap()
                .map(|row| flags(&row)),
            Some((named, [true, false, false, false, false])),
            "without a token the user acts with their own grant"
        );
    }

    #[test]
    fn a_tokens_admin_shortcut_never_reaches_past_its_repository_permissions() {
        fn as_token(token: &ApiTokenPermissions) -> Principal<'_> {
            Principal {
                user_id: 1,
                token: Some(token),
            }
        }

        let every = [
            RepoPermission::View,
            RepoPermission::Backup,
            RepoPermission::ModifySchedules,
            RepoPermission::Extract,
            RepoPermission::Delete,
        ];
        let admin_role = role(true, false);
        let view_all_role = role(false, true);

        assert!(administers_repos(Principal::user(1), &admin_role));
        assert!(!administers_repos(Principal::user(1), &view_all_role));
        let full = token(&[RolePermission::DeleteRepo], &every, None);
        assert!(administers_repos(as_token(&full), &admin_role));
        let view_only = token(&[RolePermission::DeleteRepo], &[RepoPermission::View], None);
        assert!(
            !administers_repos(as_token(&view_only), &admin_role),
            "an admin's token that may only view is no admin over repositories"
        );
        let no_repo = token(&[RolePermission::DeleteRepo], &[], None);
        assert!(!administers_repos(as_token(&no_repo), &admin_role));

        assert!(views_all_repos(Principal::user(1), &view_all_role));
        assert!(!views_all_repos(Principal::user(1), &admin_role));
        assert!(views_all_repos(as_token(&view_only), &view_all_role));
        let backup_only = token(
            &[RolePermission::ViewAllRepos],
            &[RepoPermission::Backup],
            None,
        );
        assert!(
            !views_all_repos(as_token(&backup_only), &view_all_role),
            "a token without view reads no repository through View All Repos"
        );

        assert!(reads_every_repo(Principal::user(1), &view_all_role));
        assert!(reads_every_repo(as_token(&full), &admin_role));
        assert!(!reads_every_repo(as_token(&backup_only), &view_all_role));
        assert!(!reads_every_repo(as_token(&no_repo), &admin_role));
        let mut admin_without_agents = role(true, false);
        admin_without_agents.can_view_all_agents = false;
        admin_without_agents.can_upgrade_agent = false;
        assert!(sees_all_agents(Principal::user(1), &admin_without_agents));
        assert!(
            !sees_all_agents(as_token(&no_repo), &admin_without_agents),
            "an admin's token that reads no repository sees agents only by their own permissions"
        );
        assert!(
            sees_all_agents(as_token(&no_repo), &role(false, false)),
            "View All Agents opens every agent by itself"
        );
    }

    // An admin's token reaches a repository's content only through the
    // repository permissions it holds, in every check that guards it.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn an_admins_token_touches_repositories_only_as_far_as_its_repository_permissions(
        pool: sqlx::PgPool,
    ) {
        use crate::api::{permissions::check_repo_permission, read_scope};

        let state = crate::test_support::build_test_state(pool.clone(), b"principal-test-key");
        let mut admin = crate::test_support::insert_auth_user(&pool, "admin-owner").await;
        let repo = crate::test_support::insert_test_repo(&state, "guarded").await;
        crate::test_support::make_admin(&pool, admin.user_id).await;

        admin.token = Some(std::sync::Arc::new(token(
            &[RolePermission::DeleteRepo],
            &[RepoPermission::View],
            None,
        )));
        check_repo_permission(&pool, &admin, repo, |p| p.can_view)
            .await
            .expect("the token may view");
        for (what, check) in [
            (
                "back up",
                (|p: &db::RepoPermissionRow| p.can_backup) as fn(&_) -> bool,
            ),
            ("edit schedules", |p| p.can_modify_schedules),
            ("extract", |p| p.can_extract),
            ("delete archives", |p| p.can_delete),
        ] {
            assert!(
                matches!(
                    check_repo_permission(&pool, &admin, repo, check).await,
                    Err(ApiError::Forbidden(_))
                ),
                "an admin's view-only token may not {what}"
            );
        }
        assert_eq!(
            read_scope::readable_repos(&pool, admin.principal())
                .await
                .unwrap()
                .sql_ids(),
            Some(vec![repo]),
            "it reads every repository one by one, not as an admin"
        );

        admin.token = Some(std::sync::Arc::new(token(
            &[RolePermission::DeleteRepo],
            &[],
            None,
        )));
        assert!(matches!(
            check_repo_permission(&pool, &admin, repo, |p| p.can_view).await,
            Err(ApiError::Forbidden(_))
        ));
        assert_eq!(
            read_scope::readable_repos(&pool, admin.principal())
                .await
                .unwrap()
                .sql_ids(),
            Some(Vec::new()),
            "without repository permissions it reads no repository"
        );

        admin.token = None;
        check_repo_permission(&pool, &admin, repo, |p| p.can_delete)
            .await
            .expect("the admin themself may delete");
    }

    fn no_permission() -> db::RoleRow {
        db::RoleRow {
            can_create_agent: false,
            can_delete_agent: false,
            can_delete_own_agent: false,
            can_create_repo: false,
            can_delete_own_repo: false,
            can_create_schedule: false,
            can_delete_schedule: false,
            can_delete_own_schedule: false,
            can_manage_tags: false,
            can_manage_tunnels: false,
            can_upgrade_agent: false,
            can_view_all_agents: false,
            ..role(false, false)
        }
    }

    #[test]
    fn only_the_agent_capabilities_and_the_admin_see_every_agent() {
        let session = Principal::user(1);
        assert!(!sees_all_agents(session, &no_permission()));
        for role in [
            db::RoleRow {
                can_delete_repo: true,
                ..no_permission()
            },
            db::RoleRow {
                can_view_all_repos: true,
                ..no_permission()
            },
            db::RoleRow {
                can_view_all_agents: true,
                ..no_permission()
            },
            db::RoleRow {
                can_upgrade_agent: true,
                ..no_permission()
            },
        ] {
            assert!(sees_all_agents(session, &role));
        }
        let can_only_create = db::RoleRow {
            can_create_schedule: true,
            ..no_permission()
        };
        assert!(!sees_all_agents(session, &can_only_create));
    }

    // The wake-on-LAN addresses let anyone holding them power a host on, so
    // only an admin and an operator, who reads every repository, see them.
    // The frontend must not gate the read-out on the admin role alone.
    #[test]
    fn only_an_admin_or_an_operator_sees_wake_secrets() {
        let session = Principal::user(1);
        assert!(!reads_every_repo(session, &no_permission()));
        assert!(reads_every_repo(
            session,
            &db::RoleRow {
                can_delete_repo: true,
                ..no_permission()
            }
        ));
        assert!(reads_every_repo(
            session,
            &db::RoleRow {
                can_view_all_repos: true,
                ..no_permission()
            }
        ));
    }
}
