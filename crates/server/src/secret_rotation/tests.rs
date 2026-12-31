// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use sqlx::PgPool;

use super::*;

fn key(material: &[u8]) -> [u8; 32] {
    shared::crypto::derive_key(material).unwrap()
}

fn current() -> [u8; 32] {
    key(b"rotation-test-current-secret")
}

fn previous() -> [u8; 32] {
    key(b"rotation-test-previous-secret")
}

fn keys() -> RotationKeys {
    RotationKeys::new(current(), previous())
}

fn encrypt(plaintext: &str, key: &[u8; 32]) -> Vec<u8> {
    encrypt_passphrase(plaintext, key).unwrap()
}

fn decrypts_to(stored: &[u8], key: &[u8; 32]) -> Option<String> {
    decrypt_passphrase(stored, key).ok()
}

async fn insert_repo(pool: &PgPool, name: &str, passphrase: &[u8]) -> i64 {
    crate::db::insert_repo(
        pool,
        &crate::db::InsertRepoParams {
            name,
            repo_path: &format!("/srv/borg/{name}"),
            ssh_user: "borg",
            ssh_host: "backup.example.com",
            ssh_port: 22,
            passphrase_encrypted: passphrase,
            compression: "lz4",
            encryption: "repokey",
            owner_id: None,
            sync_schedule: None,
        },
    )
    .await
    .unwrap()
    .id
}

async fn repo_passphrase(pool: &PgPool, id: i64) -> Vec<u8> {
    sqlx::query_scalar!("SELECT passphrase_encrypted FROM repos WHERE id = $1", id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn insert_offsite_copy(pool: &PgPool, repo_id: i64, secret: &[u8]) {
    sqlx::query!(
        "INSERT INTO offsite_copies (repo_id, enabled, endpoint, region, bucket, prefix, \
         access_key_id, secret_access_key_encrypted, cron_expression, after_maintenance)
         VALUES ($1, true, 'https://s3.example.com', 'r', 'b', 'p', 'k', $2, '0 5 * * *', false)",
        repo_id,
        secret,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn offsite_copy_key(pool: &PgPool, repo_id: i64) -> Vec<u8> {
    sqlx::query_scalar!(
        "SELECT secret_access_key_encrypted FROM offsite_copies WHERE repo_id = $1",
        repo_id,
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn insert_totp_user(pool: &PgPool, username: &str, secret: Option<&[u8]>) -> i64 {
    let user = crate::test_support::insert_auth_user(pool, username).await;
    sqlx::query!(
        "UPDATE users SET totp_secret_encrypted = $2 WHERE id = $1",
        user.user_id,
        secret,
    )
    .execute(pool)
    .await
    .unwrap();
    user.user_id
}

async fn totp_secret(pool: &PgPool, id: i64) -> Option<Vec<u8>> {
    sqlx::query_scalar!("SELECT totp_secret_encrypted FROM users WHERE id = $1", id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn insert_email_channel(pool: &PgPool, name: &str, password: Option<&[u8]>) -> i64 {
    sqlx::query_scalar!(
        "INSERT INTO notification_channels (name, channel_type, config, smtp_password_encrypted) \
         VALUES ($1, 'email', '{}'::jsonb, $2) RETURNING id",
        name,
        password,
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn smtp_password(pool: &PgPool, id: i64) -> Option<Vec<u8>> {
    sqlx::query_scalar!(
        "SELECT smtp_password_encrypted FROM notification_channels WHERE id = $1",
        id
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn insert_header(pool: &PgPool, channel_id: i64, name: &str, value: Option<&[u8]>) {
    sqlx::query!(
        "INSERT INTO notification_channel_headers (channel_id, name, value_encrypted) VALUES ($1, \
         $2, $3)",
        channel_id,
        name,
        value,
    )
    .execute(pool)
    .await
    .unwrap();
}

async fn header_value(pool: &PgPool, channel_id: i64, name: &str) -> Option<Vec<u8>> {
    sqlx::query_scalar!(
        "SELECT value_encrypted FROM notification_channel_headers WHERE channel_id = $1 AND name \
         = $2",
        channel_id,
        name,
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn every_kind_of_secret_moves_to_the_current_key(pool: PgPool) {
    let repo = insert_repo(&pool, "rotate-repo", &encrypt("repo-pass", &previous())).await;
    let user = insert_totp_user(
        &pool,
        "rotate-totp-user",
        Some(&encrypt("totp-seed", &previous())),
    )
    .await;
    let channel = insert_email_channel(
        &pool,
        "rotate-email",
        Some(&encrypt("smtp-pass", &previous())),
    )
    .await;
    insert_header(
        &pool,
        channel,
        "Authorization",
        Some(&encrypt("Bearer abc", &previous())),
    )
    .await;
    crate::db::borgbase_account::set_api_token(&pool, &encrypt("bb-token", &previous()))
        .await
        .unwrap();
    save_client_secret(&pool, &encrypt("sso-secret", &previous())).await;
    insert_offsite_copy(&pool, repo, &encrypt("s3-secret", &previous())).await;

    let rotated = rotate_stored_secrets(&pool, &keys()).await.unwrap();

    assert_eq!(
        rotated,
        RotatedSecrets {
            repository_passphrases: 1,
            totp_secrets: 1,
            smtp_passwords: 1,
            webhook_header_values: 1,
            channel_secrets: 0,
            borgbase_api_tokens: 1,
            sso_client_secrets: 1,
            offsite_copy_keys: 1,
        }
    );
    assert_eq!(rotated.total(), 7);
    assert_eq!(
        decrypts_to(&client_secret(&pool).await, &current()).as_deref(),
        Some("sso-secret")
    );
    let offsite = offsite_copy_key(&pool, repo).await;
    assert_eq!(
        decrypts_to(&offsite, &current()).as_deref(),
        Some("s3-secret")
    );
    let again = rotate_stored_secrets(&pool, &keys()).await.unwrap();
    assert_eq!(again, RotatedSecrets::default());
    assert_eq!(offsite_copy_key(&pool, repo).await, offsite);
    let repo = repo_passphrase(&pool, repo).await;
    assert_eq!(decrypts_to(&repo, &current()).as_deref(), Some("repo-pass"));
    assert_eq!(decrypts_to(&repo, &previous()), None);
    let totp = totp_secret(&pool, user).await.unwrap();
    assert_eq!(decrypts_to(&totp, &current()).as_deref(), Some("totp-seed"));
    let smtp = smtp_password(&pool, channel).await.unwrap();
    assert_eq!(decrypts_to(&smtp, &current()).as_deref(), Some("smtp-pass"));
    let header = header_value(&pool, channel, "Authorization").await.unwrap();
    assert_eq!(
        decrypts_to(&header, &current()).as_deref(),
        Some("Bearer abc")
    );
    let token = crate::db::borgbase_account::get_api_token(&pool)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(decrypts_to(&token, &current()).as_deref(), Some("bb-token"));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_second_run_finds_nothing_left_to_do(pool: PgPool) {
    insert_repo(&pool, "rotate-twice", &encrypt("repo-pass", &previous())).await;

    let first = rotate_stored_secrets(&pool, &keys()).await.unwrap();
    let second = rotate_stored_secrets(&pool, &keys()).await.unwrap();

    assert_eq!(first.repository_passphrases, 1);
    assert_eq!(second, RotatedSecrets::default());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn values_already_under_the_current_key_are_left_untouched(pool: PgPool) {
    let repo_secret = encrypt("saved-after-rotation", &current());
    let totp_secret_value = encrypt("totp-after-rotation", &current());
    let smtp_secret = encrypt("smtp-after-rotation", &current());
    let header_secret = encrypt("header-after-rotation", &current());
    let repo = insert_repo(&pool, "rotate-current", &repo_secret).await;
    let user = insert_totp_user(&pool, "rotate-current-totp", Some(&totp_secret_value)).await;
    let channel = insert_email_channel(&pool, "rotate-current-smtp", Some(&smtp_secret)).await;
    insert_header(&pool, channel, "X-Current", Some(&header_secret)).await;

    let rotated = rotate_stored_secrets(&pool, &keys()).await.unwrap();

    assert_eq!(rotated, RotatedSecrets::default());
    assert_eq!(repo_passphrase(&pool, repo).await, repo_secret);
    assert_eq!(totp_secret(&pool, user).await, Some(totp_secret_value));
    assert_eq!(smtp_password(&pool, channel).await, Some(smtp_secret));
    assert_eq!(
        header_value(&pool, channel, "X-Current").await,
        Some(header_secret)
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undecryptable_two_factor_secret_names_its_user(pool: PgPool) {
    insert_totp_user(
        &pool,
        "rotate-foreign-totp",
        Some(&encrypt("seed", &key(b"some other server"))),
    )
    .await;

    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();

    assert!(
        matches!(
            &error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::TotpSecret,
                owner,
            } if owner.contains("rotate-foreign-totp")
        ),
        "{error}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undecryptable_header_value_names_its_header_and_channel(pool: PgPool) {
    let channel = insert_email_channel(&pool, "rotate-foreign-hook", None).await;
    insert_header(
        &pool,
        channel,
        "Authorization",
        Some(&encrypt("Bearer x", &key(b"some other server"))),
    )
    .await;

    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();

    assert!(
        matches!(
            &error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::WebhookHeaderValue,
                owner,
            } if owner.contains("Authorization") && owner.contains("rotate-foreign-hook")
        ),
        "{error}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn absent_secrets_are_skipped(pool: PgPool) {
    let user = insert_totp_user(&pool, "rotate-no-totp", None).await;
    let channel = insert_email_channel(&pool, "rotate-no-smtp", None).await;
    insert_header(&pool, channel, "X-Empty", None).await;

    let rotated = rotate_stored_secrets(&pool, &keys()).await.unwrap();

    assert_eq!(rotated, RotatedSecrets::default());
    assert_eq!(totp_secret(&pool, user).await, None);
    assert_eq!(smtp_password(&pool, channel).await, None);
    assert_eq!(header_value(&pool, channel, "X-Empty").await, None);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_value_under_neither_key_aborts_without_changing_anything(pool: PgPool) {
    let pending = encrypt("repo-pass", &previous());
    let repo = insert_repo(&pool, "rotate-pending", &pending).await;
    let channel = insert_email_channel(
        &pool,
        "rotate-foreign",
        Some(&encrypt("smtp-pass", &key(b"some other server"))),
    )
    .await;

    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();

    assert!(
        matches!(
            &error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::SmtpPassword,
                owner,
            } if owner.contains("rotate-foreign")
        ),
        "{error}"
    );
    assert!(error.to_string().contains("ASSIMILATE_PREVIOUS_SECRET_KEY"));
    assert_eq!(repo_passphrase(&pool, repo).await, pending);
    assert!(smtp_password(&pool, channel).await.is_some());
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_wrong_previous_secret_is_reported_and_changes_nothing(pool: PgPool) {
    let stored = encrypt("repo-pass", &previous());
    let repo = insert_repo(&pool, "rotate-wrong-previous", &stored).await;

    let wrong = RotationKeys::new(current(), key(b"not the previous secret"));
    let error = rotate_stored_secrets(&pool, &wrong).await.unwrap_err();

    assert!(
        matches!(
            error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::RepositoryPassphrase,
                ..
            }
        ),
        "{error}"
    );
    assert_eq!(repo_passphrase(&pool, repo).await, stored);
}

#[test]
fn rotation_keys_are_redacted_in_debug_output() {
    assert_eq!(format!("{:?}", keys()), "RotationKeys([REDACTED])");
}

#[test]
fn the_error_names_the_secret_without_its_value() {
    let error = SecretRotationError::Undecryptable {
        kind: StoredSecretKind::WebhookHeaderValue,
        owner: "header \"Authorization\" of notification channel \"ops\"".to_owned(),
    };
    let shown = error.to_string();
    assert!(shown.starts_with("the webhook header value of header \"Authorization\""));
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_borgbase_token_already_under_the_current_key_is_left_untouched(pool: PgPool) {
    let token = encrypt("saved-after-rotation", &current());
    crate::db::borgbase_account::set_api_token(&pool, &token)
        .await
        .unwrap();

    let rotated = rotate_stored_secrets(&pool, &keys()).await.unwrap();

    assert_eq!(rotated, RotatedSecrets::default());
    assert_eq!(
        crate::db::borgbase_account::get_api_token(&pool)
            .await
            .unwrap(),
        Some(token)
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undecryptable_borgbase_token_names_the_account(pool: PgPool) {
    crate::db::borgbase_account::set_api_token(
        &pool,
        &encrypt("token", &key(b"some other server")),
    )
    .await
    .unwrap();

    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();

    assert!(
        matches!(
            &error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::BorgbaseApiToken,
                owner,
            } if owner.contains("BorgBase")
        ),
        "{error}"
    );
}

/// Stores `encrypted` as the client secret of a single sign-on provider.
async fn save_client_secret(pool: &PgPool, encrypted: &[u8]) {
    let provider = crate::db::oidc::ProviderRow {
        enabled: false,
        issuer: "https://idp.example".to_owned(),
        client_id: "assimilate".to_owned(),
        client_secret_encrypted: Some(encrypted.to_vec()),
        scopes: "openid".to_owned(),
        button_label: "SSO".to_owned(),
        username_claim: "preferred_username".to_owned(),
        groups_claim: None,
        auto_provision: false,
        break_glass_user_id: None,
    };
    crate::db::oidc::save_provider(pool, &provider, &[])
        .await
        .unwrap();
}

async fn client_secret(pool: &PgPool) -> Vec<u8> {
    crate::db::oidc::get_provider(pool)
        .await
        .unwrap()
        .unwrap()
        .client_secret_encrypted
        .unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_client_secret_already_under_the_current_key_is_left_untouched(pool: PgPool) {
    let secret = encrypt("saved-after-rotation", &current());
    save_client_secret(&pool, &secret).await;

    let rotated = rotate_stored_secrets(&pool, &keys()).await.unwrap();

    assert_eq!(rotated, RotatedSecrets::default());
    assert_eq!(client_secret(&pool).await, secret);
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undecryptable_client_secret_names_the_provider(pool: PgPool) {
    save_client_secret(&pool, &encrypt("secret", &key(b"some other server"))).await;

    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();

    assert!(
        error
            .to_string()
            .starts_with("the client secret of the single sign-on provider"),
        "{error}"
    );
}

async fn insert_service_channel(pool: &PgPool, name: &str, secret: &[u8]) -> i64 {
    sqlx::query_scalar!(
        "INSERT INTO notification_channels (name, channel_type, config, secret_encrypted) VALUES \
         ($1, 'slack', '{}'::jsonb, $2) RETURNING id",
        name,
        secret,
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn a_messaging_service_secret_moves_to_the_current_key(pool: PgPool) {
    let channel =
        insert_service_channel(&pool, "rotate-slack", &encrypt("hook-url", &previous())).await;
    insert_service_channel(&pool, "rotated-slack", &encrypt("other-url", &current())).await;

    let rotated = rotate_stored_secrets(&pool, &keys()).await.unwrap();

    assert_eq!((rotated.channel_secrets, rotated.total()), (1, 1));
    let stored = sqlx::query_scalar!(
        r#"SELECT secret_encrypted AS "secret!" FROM notification_channels WHERE id = $1"#,
        channel,
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        decrypts_to(&stored, &current()).as_deref(),
        Some("hook-url")
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undecryptable_messaging_service_secret_names_its_channel(pool: PgPool) {
    let foreign = encrypt("hook-url", &key(b"some other server"));
    insert_service_channel(&pool, "rotate-foreign-slack", &foreign).await;

    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();

    assert!(
        matches!(
            &error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::ChannelSecret,
                owner,
            } if owner.contains("rotate-foreign-slack")
        ),
        "{error}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn an_undecryptable_offsite_copy_key_names_its_repository(pool: PgPool) {
    let repo = insert_repo(&pool, "rotate-offsite", &encrypt("p", &current())).await;
    insert_offsite_copy(&pool, repo, &encrypt("s", &key(b"some other server"))).await;

    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();

    assert!(
        matches!(
            &error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::OffsiteCopyKey,
                owner,
            } if owner.contains("rotate-offsite")
        ),
        "{error}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_certificate_authority_moves_to_the_current_key(pool: PgPool) {
    use crate::ssh::certificates::Authority;

    let authority = Authority::generate().unwrap();
    authority.store(&pool, &previous()).await.unwrap();

    for _ in 0..2 {
        rotate_stored_secrets(&pool, &keys()).await.unwrap();
        let rotated = Authority::load(&pool, &current()).await.unwrap();
        assert_eq!(rotated.public_key(), authority.public_key());
    }

    let foreign = key(b"some other server");
    authority.store(&pool, &foreign).await.unwrap();
    let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();
    assert!(
        matches!(
            &error,
            SecretRotationError::Undecryptable {
                kind: StoredSecretKind::CertificateAuthorityKey,
                owner,
            } if owner == "the SSH certificate authority"
        ),
        "{error}"
    );
}

#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_vapid_private_key_moves_to_the_current_key(pool: PgPool) {
    use crate::notifications::vapid;

    let store = async |value: &str| {
        crate::db::set_setting(&pool, vapid::PRIVATE_KEY_SETTING, value)
            .await
            .unwrap();
    };
    let stored = async || {
        crate::db::get_setting(&pool, vapid::PRIVATE_KEY_SETTING)
            .await
            .unwrap()
            .unwrap()
    };

    store(&vapid::seal("push-key", &previous()).unwrap()).await;
    for _ in 0..2 {
        rotate_stored_secrets(&pool, &keys()).await.unwrap();
        let Ok(vapid::StoredPrivateKey::Sealed(encrypted)) = stored().await.parse() else {
            panic!("the key is no longer encrypted");
        };
        assert_eq!(
            decrypt_passphrase(&encrypted, &current()).unwrap(),
            "push-key"
        );
    }

    // One an older version left in plaintext is encrypted later at startup.
    store("plain-key").await;
    rotate_stored_secrets(&pool, &keys()).await.unwrap();
    assert_eq!(stored().await, "plain-key");

    let foreign = vapid::seal("push-key", &key(b"some other server")).unwrap();
    for unusable in [foreign.as_str(), "enc:v1:%"] {
        store(unusable).await;
        let error = rotate_stored_secrets(&pool, &keys()).await.unwrap_err();
        assert!(
            matches!(
                &error,
                SecretRotationError::Undecryptable {
                    kind: StoredSecretKind::VapidPrivateKey,
                    owner,
                } if owner == "the VAPID key pair"
            ),
            "{error}"
        );
        assert_eq!(stored().await, unusable);
    }
}
