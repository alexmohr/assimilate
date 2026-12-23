// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::ffi::OsString;

use sqlx::PgPool;

use crate::{api::helpers, error::ApiError};

/// Names the password the first admin is created with, in place of the
/// default one. Read only while there is no user yet.
pub const PASSWORD_VAR: &str = "ASSIMILATE_INITIAL_ADMIN_PASSWORD";

/// The first admin's password when none is set. It has to be changed at the
/// first login.
const DEFAULT_PASSWORD: &str = "admin";

/// The shortest password accepted, as for every other password.
const MIN_PASSWORD_BYTES: usize = 8;

/// Why `ASSIMILATE_INITIAL_ADMIN_PASSWORD` can't be used. Never carries the
/// value itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum UnusablePassword {
    /// Set, but to nothing or to whitespace only.
    #[error("it is blank; set a password, or remove the variable")]
    Blank,
    /// Below the minimum length.
    #[error("it must be at least {MIN_PASSWORD_BYTES} characters")]
    TooShort,
    /// Not text, so nobody could type it at the login page.
    #[error("it is not valid UTF-8")]
    NotUtf8,
}

/// Why the first admin couldn't be created.
#[derive(Debug, thiserror::Error)]
pub enum FirstAdminError {
    /// The configured password is refused.
    #[error("{PASSWORD_VAR} can't be used for the first admin: {0}")]
    UnusablePassword(#[from] UnusablePassword),
    /// The password couldn't be hashed.
    #[error("hashing the first admin's password failed: {0}")]
    Hash(#[from] ApiError),
    /// A query failed.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

/// The password the first admin gets, and whether it has to be replaced at
/// the first login.
struct FirstPassword {
    password: String,
    must_change: bool,
}

impl FirstPassword {
    /// Takes `configured` if it is set, else the default. An unusable value is
    /// an error rather than a reason to fall back: falling back would leave
    /// the well-known password on a server meant not to have it.
    fn from_configured(configured: Option<OsString>) -> Result<Self, UnusablePassword> {
        let Some(password) = configured else {
            return Ok(Self {
                password: DEFAULT_PASSWORD.to_owned(),
                must_change: true,
            });
        };
        let password = password
            .into_string()
            .map_err(|_| UnusablePassword::NotUtf8)?;
        if password.trim().is_empty() {
            return Err(UnusablePassword::Blank);
        }
        if password.len() < MIN_PASSWORD_BYTES {
            return Err(UnusablePassword::TooShort);
        }
        Ok(Self {
            password,
            must_change: false,
        })
    }
}

/// Creates the built-in `admin` user if there is no user at all, with the
/// `configured` password (the value of [`PASSWORD_VAR`]) or the default one.
/// Once a user exists `configured` is ignored, so it neither resets a password
/// nor keeps an existing server from starting.
///
/// # Errors
///
/// Fails if `configured` is needed but unusable, or a query fails.
pub async fn create_if_missing(
    pool: &PgPool,
    configured: Option<OsString>,
) -> Result<(), FirstAdminError> {
    let count: i64 = sqlx::query_scalar!("SELECT COUNT(*) FROM users")
        .fetch_one(pool)
        .await?
        .unwrap_or(0);
    if count > 0 {
        return Ok(());
    }

    let first = FirstPassword::from_configured(configured)?;
    let hash = helpers::hash_password(first.password).await?;
    let user_id: i64 = sqlx::query_scalar!(
        "INSERT INTO users (username, password_hash, must_change_password) VALUES ('admin', $1, \
         $2) RETURNING id",
        &hash,
        first.must_change,
    )
    .fetch_one(pool)
    .await?;
    let admin_role_id: i64 = sqlx::query_scalar!("SELECT id FROM roles WHERE name = 'admin'",)
        .fetch_one(pool)
        .await?;
    sqlx::query!(
        "INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        user_id,
        admin_role_id,
    )
    .execute(pool)
    .await?;

    if first.must_change {
        tracing::info!(
            "default admin user created (password: admin) -- password change required on first \
             login"
        );
    } else {
        tracing::info!("admin user created with the password from {PASSWORD_VAR}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    const CONFIGURED: &str = "correct horse battery";

    /// The admin's password hash, whether it must be changed, and its roles.
    async fn admin(pool: &PgPool) -> (String, bool, Vec<String>) {
        let (user, hash) = db::get_user_password_hash(pool, "admin").await.unwrap();
        let roles = db::list_user_roles(pool, user.id).await.unwrap();
        let roles = roles.into_iter().map(|role| role.name).collect();
        (hash, user.must_change_password, roles)
    }

    #[sqlx::test]
    #[ignore = "requires DATABASE_URL"]
    async fn a_configured_password_replaces_the_default_one(pool: PgPool) {
        create_if_missing(&pool, Some(CONFIGURED.into()))
            .await
            .unwrap();

        let (hash, must_change, roles) = admin(&pool).await;
        assert!(bcrypt::verify(CONFIGURED, &hash).unwrap());
        assert!(!bcrypt::verify(DEFAULT_PASSWORD, &hash).unwrap());
        assert!(!must_change);
        assert_eq!(roles, ["admin"]);
    }

    #[sqlx::test]
    #[ignore = "requires DATABASE_URL"]
    async fn without_a_configured_password_the_default_one_must_be_changed(pool: PgPool) {
        create_if_missing(&pool, None).await.unwrap();

        let (hash, must_change, roles) = admin(&pool).await;
        assert!(bcrypt::verify(DEFAULT_PASSWORD, &hash).unwrap());
        assert!(must_change);
        assert_eq!(roles, ["admin"]);
    }

    /// Neither a new nor an unusable value matters once there is a user.
    #[sqlx::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_existing_admin_keeps_its_password(pool: PgPool) {
        create_if_missing(&pool, None).await.unwrap();
        let before = admin(&pool).await;

        create_if_missing(&pool, Some(CONFIGURED.into()))
            .await
            .unwrap();
        create_if_missing(&pool, Some("short".into()))
            .await
            .unwrap();

        assert_eq!(admin(&pool).await, before);
        assert_eq!(db::user_count(&pool).await.unwrap(), 1);
    }

    #[sqlx::test]
    #[ignore = "requires DATABASE_URL"]
    async fn an_unusable_password_creates_no_admin_and_is_not_repeated(pool: PgPool) {
        let refused = create_if_missing(&pool, Some("hunter2".into())).await;

        let message = refused.map_err(|e| e.to_string()).unwrap_err();
        assert_eq!(
            message,
            "ASSIMILATE_INITIAL_ADMIN_PASSWORD can't be used for the first admin: it must be at \
             least 8 characters"
        );
        assert_eq!(db::user_count(&pool).await.unwrap(), 0);
    }

    fn refusal(value: impl Into<OsString>) -> Option<UnusablePassword> {
        FirstPassword::from_configured(Some(value.into())).err()
    }

    #[test]
    fn blank_and_short_passwords_are_refused() {
        assert_eq!(refusal(""), Some(UnusablePassword::Blank));
        assert_eq!(refusal(" \t        "), Some(UnusablePassword::Blank));
        assert_eq!(refusal("1234567"), Some(UnusablePassword::TooShort));
        assert_eq!(refusal("12345678"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_password_that_is_not_text_is_refused() {
        use std::os::unix::ffi::OsStringExt;

        let value = OsString::from_vec(vec![0xFF; 12]);
        assert_eq!(refusal(value), Some(UnusablePassword::NotUtf8));
    }
}
