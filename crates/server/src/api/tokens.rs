// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::collections::BTreeSet;

use axum::{
    Json,
    extract::{Path, State},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use shared::{
    audit::{AuditEvent, RepoPermission, RolePermission},
    responses::{
        ApiTokenResponse, CreateApiTokenResponse, DeleteApiTokenResponse, ListApiTokensResponse,
        RoleResponse,
    },
    time::Timestamp,
    types::{ApiTokenPermissions, ApiTokenScope},
};

use super::{
    audit_trail::{self, Actor, AuditTarget, ClientIp},
    helpers, principal,
};
use crate::{
    AppState,
    api::auth::AuthUser,
    db,
    error::{ApiError, ApiJson},
};

/// Request payload for creating a new API token.
#[derive(Debug, Deserialize, utoipa::ToSchema)]
pub struct CreateTokenRequest {
    /// Human-readable name for the token.
    pub name: String,
    /// What the token may be used for. Defaults to a full token; a
    /// monitoring token can only read `/metrics` and only an admin may
    /// create one, since it reads metrics about every host and repository.
    /// A restricted token needs `permissions`.
    #[serde(default)]
    pub scope: ApiTokenScope,
    /// What a restricted token may do. Required for one, refused for any
    /// other scope.
    #[serde(default)]
    pub permissions: Option<ApiTokenPermissions>,
    /// When the token stops working. It must lie in the future; without it
    /// the token works until it is deleted.
    #[serde(default)]
    pub expires_at: Option<Timestamp>,
}

/// The most repositories one token may name.
const MAX_TOKEN_REPOS: usize = 1000;

impl From<db::ApiTokenRow> for ApiTokenResponse {
    fn from(row: db::ApiTokenRow) -> Self {
        Self {
            id: row.id,
            user_id: row.user_id,
            name: row.name,
            scope: row.scope,
            permissions: row.permissions,
            last_used_at: row.last_used_at,
            expires_at: row.expires_at,
            created_at: row.created_at,
        }
    }
}

/// Checks what a restricted token asks for against what its owner, `auth`,
/// holds, and returns it in a canonical form: sorted and without repeats.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] for a token that grants nothing, names
/// no or too many repositories, or names repositories while holding a
/// permission that spans every repository; [`ApiError::Forbidden`] for a role
/// permission its owner does not hold; and [`ApiError::NotFound`] for a
/// repository its owner may not read.
async fn validate_permissions(
    state: &AppState,
    auth: &AuthUser,
    requested: ApiTokenPermissions,
) -> Result<ApiTokenPermissions, ApiError> {
    let role_permissions: Vec<RolePermission> = requested
        .role_permissions
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let repo_permissions: Vec<RepoPermission> = requested
        .repo_permissions
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let repo_ids: Option<Vec<i64>> = requested.repo_ids.map(|ids| {
        ids.into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    });
    if role_permissions.is_empty() && repo_permissions.is_empty() {
        return Err(ApiError::BadRequest(
            "a restricted token needs at least one permission".to_string(),
        ));
    }
    // The admin permission reaches every admin endpoint, several of which read
    // or change repository content - keys, restores, the configuration export
    // - without a per-repository check. A token holding it must therefore hold
    // every repository permission too, so it never touches more than those
    // say.
    if role_permissions.contains(&RolePermission::DeleteRepo)
        && RepoPermission::from_flags([true; 5])
            .iter()
            .any(|permission| !repo_permissions.contains(permission))
    {
        return Err(ApiError::BadRequest(format!(
            "a token holding {} must hold every repository permission",
            RolePermission::DeleteRepo
        )));
    }
    if let Some(ids) = &repo_ids {
        if ids.is_empty() {
            return Err(ApiError::BadRequest(
                "a token limited to repositories needs at least one".to_string(),
            ));
        }
        if ids.len() > MAX_TOKEN_REPOS {
            return Err(ApiError::BadRequest(format!(
                "a token may name at most {MAX_TOKEN_REPOS} repositories"
            )));
        }
        if let Some(spanning) = role_permissions
            .iter()
            .find(|permission| ApiTokenPermissions::SPANNING_ROLE_PERMISSIONS.contains(permission))
        {
            return Err(ApiError::BadRequest(format!(
                "a token limited to repositories cannot hold {spanning}, which reaches beyond them"
            )));
        }
    }

    let role = principal::effective_permissions(&state.pool, auth.principal()).await?;
    let held = RolePermission::granted_by(&RoleResponse::from(role.clone()));
    if let Some(missing) = role_permissions
        .iter()
        .find(|permission| !held.contains(permission))
    {
        return Err(ApiError::Forbidden(format!(
            "you do not hold {missing}, so a token of yours cannot either"
        )));
    }
    if let Some(ids) = &repo_ids {
        let existing: BTreeSet<i64> = db::list_all_repos(&state.pool)
            .await?
            .into_iter()
            .map(|repo| repo.id)
            .collect();
        let granted: BTreeSet<i64> =
            principal::effective_repo_permissions(&state.pool, auth.principal())
                .await?
                .into_iter()
                .map(|grant| grant.repo_id)
                .collect();
        let reaches_every_repo = role.can_delete_repo || role.can_view_all_repos;
        if let Some(unknown) = ids
            .iter()
            .find(|id| !existing.contains(id) || !(reaches_every_repo || granted.contains(id)))
        {
            return Err(ApiError::NotFound(format!("repo {unknown} not found")));
        }
    }

    Ok(ApiTokenPermissions {
        role_permissions,
        repo_permissions,
        repo_ids,
    })
}

fn generate_token() -> String {
    helpers::generate_random_hex(32)
}

/// Hash a plaintext token using SHA-256.
#[must_use]
pub fn hash_token(plaintext: &str) -> String {
    use std::fmt::Write as _;

    let mut hasher = Sha256::new();
    hasher.update(plaintext.as_bytes());
    let result = hasher.finalize();
    result.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

#[utoipa::path(
    post,
    path = "/api/tokens",
    tag = "API Tokens",
    operation_id = "create_token",
    request_body = CreateTokenRequest,
    responses(
        (status = 200, description = "Token created", body = CreateApiTokenResponse),
        (status = 400, description = "Invalid token name, expiry or permissions"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Only an admin can create a monitoring token, a token \
            cannot hold a permission its owner lacks, and a restricted token cannot create \
            tokens"),
        (status = 404, description = "A named repository does not exist or is not readable"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Create a new API token for the current user.
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn create_token(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    ApiJson(req): ApiJson<CreateTokenRequest>,
) -> Result<Json<CreateApiTokenResponse>, ApiError> {
    auth.require_account_access()?;
    helpers::validate_non_empty(req.name.trim(), "token name")?;
    helpers::validate_max_len(req.name.trim(), "token name", helpers::MaxLen::Name)?;
    let permissions = match (req.scope, req.permissions) {
        (ApiTokenScope::Full, None) => None,
        (ApiTokenScope::Monitoring, None) => {
            let effective = principal::effective_permissions(&state.pool, auth.principal()).await?;
            if !effective.can_delete_repo {
                return Err(ApiError::Forbidden(
                    "only an admin can create a monitoring token".to_string(),
                ));
            }
            None
        }
        (ApiTokenScope::Restricted, Some(requested)) => {
            Some(validate_permissions(&state, &auth, requested).await?)
        }
        (ApiTokenScope::Restricted, None) => {
            return Err(ApiError::BadRequest(
                "a restricted token needs permissions".to_string(),
            ));
        }
        (ApiTokenScope::Full | ApiTokenScope::Monitoring, Some(_)) => {
            return Err(ApiError::BadRequest(
                "only a restricted token takes permissions".to_string(),
            ));
        }
    };

    if let Some(expires_at) = req.expires_at
        && expires_at <= Timestamp::now()
    {
        return Err(ApiError::BadRequest(
            "a token's expiry must lie in the future".to_string(),
        ));
    }

    let plaintext = generate_token();
    let token_hash = hash_token(&plaintext);

    let token: ApiTokenResponse = db::insert_new_api_token(
        &state.pool,
        &db::NewApiToken {
            user_id: auth.user_id,
            name: req.name.trim(),
            token_hash: &token_hash,
            scope: req.scope,
            permissions: permissions.as_ref(),
            expires_at: req.expires_at,
        },
    )
    .await?
    .into();
    audit_trail::record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::ApiToken(token.id)),
        AuditEvent::CreateApiToken {
            name: token.name.clone(),
            permissions,
        },
    )
    .await;

    Ok(Json(CreateApiTokenResponse { token, plaintext }))
}

#[utoipa::path(
    get,
    path = "/api/tokens",
    tag = "API Tokens",
    operation_id = "list_tokens",
    responses(
        (status = 200, description = "List of tokens", body = ListApiTokensResponse),
        (status = 401, description = "Not authenticated"),
        (status = 500, description = "Internal server error"),
    )
)]
/// List API tokens (all tokens for admin, own tokens for regular users).
///
/// # Errors
///
/// Returns an error if the underlying operation fails.
pub async fn list_tokens(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<ListApiTokensResponse>, ApiError> {
    auth.require_account_access()?;
    let effective = principal::effective_permissions(&state.pool, auth.principal()).await?;
    let token_rows = if effective.can_delete_repo {
        db::list_all_api_tokens(&state.pool).await?
    } else {
        db::list_api_tokens_for_user(&state.pool, auth.user_id).await?
    };

    let tokens: Vec<ApiTokenResponse> = token_rows.into_iter().map(Into::into).collect();
    Ok(Json(ListApiTokensResponse { tokens }))
}

#[utoipa::path(
    delete,
    path = "/api/tokens/{id}",
    tag = "API Tokens",
    operation_id = "delete_token",
    params(
        ("id" = i64, Path, description = "Token ID"),
    ),
    responses(
        (status = 200, description = "Token deleted"),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Cannot delete another user's token"),
        (status = 404, description = "Token not found"),
        (status = 500, description = "Internal server error"),
    )
)]
/// Delete an API token.
///
/// # Errors
///
/// Returns [`ApiError::Forbidden`] if the caller lacks permission for this operation.
pub async fn delete_token(
    State(state): State<AppState>,
    auth: AuthUser,
    ip: ClientIp,
    Path(id): Path<i64>,
) -> Result<Json<DeleteApiTokenResponse>, ApiError> {
    auth.require_account_access()?;
    let effective = principal::effective_permissions(&state.pool, auth.principal()).await?;
    let owner_id = db::get_api_token_owner(&state.pool, id).await?;
    if !effective.can_delete_repo && owner_id != auth.user_id {
        return Err(ApiError::Forbidden(
            "cannot delete another user's token".to_string(),
        ));
    }

    // Everything the audit entry names is read before the token is deleted, so
    // a failed lookup can never turn a completed revocation into an error.
    let owner = db::get_user_by_id(&state.pool, owner_id).await?;
    let token = db::delete_api_token(&state.pool, id).await?;
    audit_trail::record(
        &state.pool,
        Actor::new(&auth, ip),
        Some(AuditTarget::ApiToken(id)),
        AuditEvent::DeleteApiToken {
            name: token.name,
            owner: owner.username,
        },
    )
    .await;
    Ok(Json(DeleteApiTokenResponse { deleted: true }))
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;
    use crate::test_support::{
        audit_entries, audit_events, build_test_state, insert_auth_user, insert_test_repo,
    };

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn creating_and_revoking_a_token_is_audited_without_the_token(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-audit-test-key");
        let user = insert_auth_user(&pool, "token-owner").await;

        let Json(created) = create_token(
            State(state.clone()),
            user.clone(),
            ClientIp::default(),
            ApiJson(CreateTokenRequest {
                name: " ci-pipeline ".to_owned(),
                scope: ApiTokenScope::Full,
                permissions: None,
                expires_at: None,
            }),
        )
        .await
        .unwrap();
        let Json(_) = delete_token(
            State(state),
            user.clone(),
            ClientIp::default(),
            Path(created.token.id),
        )
        .await
        .unwrap();

        assert_eq!(
            audit_events(&pool).await,
            [
                AuditEvent::DeleteApiToken {
                    name: "ci-pipeline".to_owned(),
                    owner: "token-owner".to_owned(),
                },
                AuditEvent::CreateApiToken {
                    name: "ci-pipeline".to_owned(),
                    permissions: None,
                },
            ]
        );
        let stored = serde_json::to_string(&audit_entries(&pool).await).unwrap();
        assert!(
            !stored.contains(&created.plaintext),
            "the token itself must never reach the audit log"
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_cannot_be_created_already_expired(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-expiry-test-key");
        let user = insert_auth_user(&pool, "expiry-owner").await;
        let request = |expires_at| {
            ApiJson(CreateTokenRequest {
                name: "nightly".to_owned(),
                scope: ApiTokenScope::Full,
                permissions: None,
                expires_at,
            })
        };

        let past = Timestamp::now()
            .checked_sub(shared::time::minutes(1))
            .unwrap();
        let refused = create_token(
            State(state.clone()),
            user.clone(),
            ClientIp::default(),
            request(Some(past)),
        )
        .await;
        assert!(matches!(refused, Err(ApiError::BadRequest(_))));

        let future = Timestamp::now()
            .checked_add(shared::time::days(90))
            .unwrap();
        let Json(created) = create_token(
            State(state),
            user.clone(),
            ClientIp::default(),
            request(Some(future)),
        )
        .await
        .unwrap();
        assert_eq!(
            created.token.expires_at.map(Timestamp::unix_micros),
            Some(future.unix_micros())
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn only_an_admin_can_create_a_monitoring_token(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-scope-test-key");
        let user = insert_auth_user(&pool, "not-an-admin").await;

        let result = create_token(
            State(state),
            user.clone(),
            ClientIp::default(),
            ApiJson(CreateTokenRequest {
                name: "prometheus".to_owned(),
                scope: ApiTokenScope::Monitoring,
                permissions: None,
                expires_at: None,
            }),
        )
        .await;

        assert!(matches!(result, Err(ApiError::Forbidden(_))));
        assert!(
            db::list_api_tokens_for_user(&pool, user.user_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_created_without_a_scope_is_a_full_token(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-scope-test-key");
        let user = insert_auth_user(&pool, "full-token-owner").await;
        let request: CreateTokenRequest = serde_json::from_str("{\"name\":\"ci\"}").unwrap();

        let Json(created) = create_token(State(state), user, ClientIp::default(), ApiJson(request))
            .await
            .unwrap();

        assert_eq!(created.token.scope, ApiTokenScope::Full);
    }

    fn restricted(
        role_permissions: &[RolePermission],
        repo_permissions: &[RepoPermission],
        repo_ids: Option<Vec<i64>>,
    ) -> ApiJson<CreateTokenRequest> {
        ApiJson(CreateTokenRequest {
            name: "scoped".to_owned(),
            scope: ApiTokenScope::Restricted,
            permissions: Some(ApiTokenPermissions {
                role_permissions: role_permissions.to_vec(),
                repo_permissions: repo_permissions.to_vec(),
                repo_ids,
            }),
            expires_at: None,
        })
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_never_holds_more_than_its_owner(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-restricted-test-key");
        let user = insert_auth_user(&pool, "viewer-of-one").await;
        let granted = insert_test_repo(&state, "granted-repo").await;
        let foreign = insert_test_repo(&state, "foreign-repo").await;
        db::upsert_repo_permission(
            &pool,
            &db::UpsertRepoPermissionParams {
                user_id: user.user_id,
                repo_id: granted,
                can_view: true,
                can_backup: false,
                can_modify_schedules: false,
                can_extract: false,
                can_delete: false,
            },
        )
        .await
        .unwrap();
        let create = |request| {
            create_token(
                State(state.clone()),
                user.clone(),
                ClientIp::default(),
                request,
            )
        };

        let refused = create(restricted(
            &[RolePermission::CreateSchedule],
            &[RepoPermission::View],
            None,
        ))
        .await;
        assert!(
            matches!(refused, Err(ApiError::Forbidden(_))),
            "the user holds no role permission at all"
        );
        let refused = create(restricted(
            &[],
            &[RepoPermission::View],
            Some(vec![foreign]),
        ))
        .await;
        assert!(
            matches!(refused, Err(ApiError::NotFound(_))),
            "the user cannot reach that repository"
        );

        let Json(created) = create(restricted(
            &[],
            &[RepoPermission::View, RepoPermission::Extract],
            Some(vec![granted]),
        ))
        .await
        .unwrap();
        let permissions = created.token.permissions.clone().unwrap();
        let token_user = crate::api::auth::AuthUser {
            token: Some(std::sync::Arc::new(permissions.clone())),
            ..user.clone()
        };
        let grants = principal::effective_repo_permissions(&pool, token_user.principal())
            .await
            .unwrap();
        assert_eq!(grants.len(), 1);
        let grant = grants.first().unwrap();
        assert_eq!(grant.repo_id, granted);
        assert!(grant.can_view);
        assert!(
            !grant.can_extract,
            "the token asked for extract, but its owner may only view"
        );
        assert_eq!(
            audit_events(&pool).await,
            [AuditEvent::CreateApiToken {
                name: "scoped".to_owned(),
                permissions: Some(permissions),
            }]
        );

        let refused = create_token(
            State(state.clone()),
            token_user.clone(),
            ClientIp::default(),
            ApiJson(serde_json::from_str("{\"name\":\"escalate\"}").unwrap()),
        )
        .await;
        assert!(
            matches!(refused, Err(ApiError::Forbidden(_))),
            "a restricted token cannot mint another token"
        );
        assert!(matches!(
            list_tokens(State(state), token_user).await,
            Err(ApiError::Forbidden(_))
        ));
    }

    // An empty list would read as "every repository" to anyone skimming the
    // token, while it reaches none: it is refused, and nothing is stored.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_limited_to_no_repository_is_refused(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-no-repos-test-key");
        let user = insert_auth_user(&pool, "limited-to-nothing").await;

        let refused = create_token(
            State(state),
            user.clone(),
            ClientIp::default(),
            restricted(&[], &[RepoPermission::View], Some(Vec::new())),
        )
        .await;

        assert!(
            matches!(refused, Err(ApiError::BadRequest(_))),
            "{refused:?}"
        );
        assert!(
            db::list_api_tokens_for_user(&pool, user.user_id)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(audit_events(&pool).await, Vec::<AuditEvent>::new());
    }

    // The cap bounds what each request on the token has to check against.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_naming_too_many_repositories_is_refused(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-many-repos-test-key");
        let user = insert_auth_user(&pool, "limited-to-too-many").await;
        let too_many = (0..=i64::try_from(MAX_TOKEN_REPOS).unwrap()).collect();

        let refused = create_token(
            State(state),
            user,
            ClientIp::default(),
            restricted(&[], &[RepoPermission::View], Some(too_many)),
        )
        .await;

        assert!(
            matches!(refused, Err(ApiError::BadRequest(_))),
            "{refused:?}"
        );
        assert_eq!(audit_events(&pool).await, Vec::<AuditEvent>::new());
    }

    // The admin permission needs every repository permission, and no
    // permission that spans every repository fits a token limited to some.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_token_cannot_hold_what_its_repository_permissions_or_list_cannot_bound(
        pool: PgPool,
    ) {
        let state = build_test_state(pool.clone(), b"tokens-spanning-test-key");
        let user = insert_auth_user(&pool, "spanning").await;
        let repo = insert_test_repo(&state, "spanned").await;
        let refused = |request| {
            let state = state.clone();
            let user = user.clone();
            async move {
                let result = create_token(State(state), user, ClientIp::default(), request).await;
                matches!(result, Err(ApiError::BadRequest(_)))
            }
        };

        assert!(
            refused(restricted(
                &[RolePermission::DeleteRepo],
                &[RepoPermission::View, RepoPermission::Backup],
                None,
            ))
            .await,
            "the admin permission without every repository permission"
        );
        assert!(
            refused(restricted(
                &[RolePermission::ViewAllRepos],
                &[RepoPermission::View],
                Some(vec![repo]),
            ))
            .await,
            "View All Repos on a token limited to one repository"
        );
        assert_eq!(audit_events(&pool).await, Vec::<AuditEvent>::new());
    }

    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_forbidden_revocation_is_not_audited(pool: PgPool) {
        let state = build_test_state(pool.clone(), b"tokens-audit-test-key");
        let owner = insert_auth_user(&pool, "owner").await;
        let other = insert_auth_user(&pool, "other").await;
        let token = db::insert_api_token(&pool, owner.user_id, "owned", "hash")
            .await
            .unwrap();

        let result = delete_token(State(state), other, ClientIp::default(), Path(token.id)).await;

        assert!(matches!(result, Err(ApiError::Forbidden(_))));
        assert_eq!(audit_events(&pool).await, Vec::<AuditEvent>::new());
    }
}
