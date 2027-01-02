// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::HeaderMap,
    response::Response,
};
use rand::{Rng, rand_core::UnwrapErr, rngs::SysRng};
use serde::Deserialize;
use shared::{
    audit::LoginMethod,
    responses::{LoginResponse, TotpSetupResponse, TotpVerifyResponse},
    types::DeploymentMode,
};
use totp_rs::{Algorithm, Builder, Totp};

use super::{
    audit_trail::ClientIp,
    auth::{AuthUser, SessionOrigin},
};
use crate::{
    AppState, db,
    error::{ApiError, ApiJson},
};

const RECOVERY_CODE_COUNT: usize = 10;
const RECOVERY_CODE_BYTES: usize = 8;

/// Account-level brute-force protection for TOTP code / recovery-code
/// verification, independent of the coarser per-IP `totp_rate_limiter` - an
/// attacker who already has a valid password could otherwise distribute
/// guesses across many source IPs with no per-account backstop. Mirrors
/// the password step's `MAX_LOGIN_ATTEMPTS`/`LOGIN_WINDOW_MINUTES` in
/// `api::auth`.
const TOTP_MAX_ATTEMPTS: i64 = 5;
const TOTP_ATTEMPTS_WINDOW_MINUTES: i32 = 15;

/// Reserves one attempt against the account-level limit above, then runs
/// `check`, which judges the guess: `Some` for a right one, `None` for a
/// wrong one. Reserving before the check means concurrent guesses cannot get
/// past the limit.
///
/// The reservation is stored as a failure. A right guess drops it, a wrong
/// one keeps it, and an error in `check` drops it too: nothing was judged,
/// so it must not count toward the lockout. `check` is the only code that
/// runs between the reservation and its outcome, so no early return can
/// leave a spurious failure behind. Dropping the reservation of a right
/// guess is best effort: if it fails, the right guess is still returned
/// rather than replaced by that error.
async fn check_attempt<T>(
    state: &AppState,
    user_id: i64,
    ip: &str,
    throttled_message: &str,
    check: impl Future<Output = Result<Option<T>, ApiError>>,
) -> Result<Option<T>, ApiError> {
    let attempt = match db::begin_totp_attempt(
        &state.pool,
        user_id,
        ip,
        TOTP_MAX_ATTEMPTS,
        TOTP_ATTEMPTS_WINDOW_MINUTES,
    )
    .await?
    {
        db::TotpGate::Throttled => {
            return Err(ApiError::TooManyRequests(throttled_message.to_owned()));
        }
        db::TotpGate::Admitted(attempt) => attempt,
    };

    match check.await {
        Ok(Some(matched)) => {
            db::release_totp_attempt(&state.pool, attempt).await;
            Ok(Some(matched))
        }
        Ok(None) => {
            if attempt.is_last() {
                report_limit_reached(state, user_id);
            }
            Ok(None)
        }
        Err(err) => Err(db::abandon_totp_attempt(&state.pool, attempt, err).await),
    }
}

/// Tells the admins that an account's attempts are used up. In the background,
/// so that the attempt that did it takes no longer than any other.
fn report_limit_reached(state: &AppState, user_id: i64) {
    let pool = state.pool.clone();
    state.background_task_tracker.spawn_tracked(async move {
        db::record_totp_limit_reached(&pool, user_id, TOTP_ATTEMPTS_WINDOW_MINUTES)
            .await
            .inspect_err(|error| {
                tracing::warn!(user_id, %error, "could not record that an account is throttled");
            })
    });
}

/// Refuses to start or finish TOTP enrollment in desktop mode. The desktop
/// app signs in as its built-in admin with only a password; once TOTP is on,
/// that login stops at the second-factor step and the app can never open
/// again. Managing an account that already has TOTP (signing in with it,
/// using a recovery code, disabling it) stays possible.
fn ensure_totp_enrollment_allowed(mode: DeploymentMode) -> Result<(), ApiError> {
    match mode {
        DeploymentMode::Server => Ok(()),
        DeploymentMode::Desktop => Err(ApiError::Forbidden(
            "Two-factor authentication isn't available in the desktop app, because the app signs \
             in automatically"
                .to_string(),
        )),
    }
}

fn generate_recovery_codes() -> Vec<String> {
    (0..RECOVERY_CODE_COUNT)
        .map(|_| {
            let mut bytes = vec![0u8; RECOVERY_CODE_BYTES];
            UnwrapErr(SysRng).fill_bytes(&mut bytes);
            hex_grouped(&bytes)
        })
        .collect()
}

fn hex_grouped(bytes: &[u8]) -> String {
    let capacity = bytes
        .len()
        .saturating_mul(2)
        .saturating_add(bytes.len() / 4);
    let mut out = String::with_capacity(capacity);
    for (i, chunk) in bytes.chunks(4).enumerate() {
        if i > 0 {
            out.push('-');
        }
        for b in chunk {
            use std::fmt::Write;
            let _ = write!(out, "{b:02x}");
        }
    }
    out
}

fn normalize_recovery_code(code: &str) -> String {
    code.replace('-', "").to_lowercase()
}

async fn hash_recovery_code(code: &str) -> Result<String, ApiError> {
    let normalized = normalize_recovery_code(code);
    tokio::task::spawn_blocking(move || {
        bcrypt::hash(&normalized, super::helpers::BCRYPT_COST)
            .map_err(|e| ApiError::Internal(format!("failed to hash recovery code: {e}")))
    })
    .await
    .map_err(|e| ApiError::Internal(format!("spawn blocking failed: {e}")))?
}

/// Returns the exact stored hash that matched `input`, if any. The hash
/// (rather than an index into the caller's snapshot of the code list) is
/// what callers should use to consume the code, so the consumption can be
/// an atomic "remove this exact value" DB operation instead of a
/// read-modify-write of the whole array.
async fn verify_recovery_code(
    input: &str,
    hashed_codes: &[String],
) -> Result<Option<String>, ApiError> {
    let normalized_input = normalize_recovery_code(input);
    let hashes = hashed_codes.to_vec();
    tokio::task::spawn_blocking(move || -> Result<Option<String>, ApiError> {
        for hash in hashes {
            if bcrypt::verify(&normalized_input, &hash)
                .map_err(|e| ApiError::Internal(format!("failed to verify recovery code: {e}")))?
            {
                return Ok(Some(hash));
            }
        }
        Ok(None)
    })
    .await
    .map_err(|e| ApiError::Internal(format!("spawn blocking failed: {e}")))?
}

fn generate_qr_code_uri(uri: &str) -> Result<String, ApiError> {
    use image::Luma;
    use qrcode::{EcLevel, QrCode};

    let qr = QrCode::with_error_correction_level(uri, EcLevel::M)
        .map_err(|e| ApiError::Internal(format!("failed to generate QR code: {e}")))?;

    let image = qr.render::<Luma<u8>>().min_dimensions(400, 400).build();

    let mut png_bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut png_bytes),
            image::ImageFormat::Png,
        )
        .map_err(|e| ApiError::Internal(format!("failed to encode QR code: {e}")))?;

    let b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_bytes);
    Ok(format!("data:image/png;base64,{b64}"))
}

fn create_totp(secret: &[u8]) -> Result<Totp, ApiError> {
    create_totp_with_label(secret, None, String::new())
}

/// Same RFC 6238 parameters as [`create_totp`], but with an issuer/account
/// name label for the `otpauth://` URI shown during enrollment.
fn create_totp_with_label(
    secret: &[u8],
    issuer: Option<String>,
    account_name: String,
) -> Result<Totp, ApiError> {
    // Use RFC 6238 defaults: 30-second period, 6 digits, SHA-1
    Builder::new()
        .with_algorithm(Algorithm::SHA1)
        .with_digits(6)
        .with_skew(1)
        .with_step_duration(30)
        .with_secret(secret)
        .with_issuer(issuer)
        .with_account_name(account_name)
        .build()
        .map_err(|e| ApiError::Internal(format!("failed to create TOTP: {e}")))
}

fn generate_totp_secret() -> Vec<u8> {
    let mut secret = vec![0u8; 20];
    UnwrapErr(SysRng).fill_bytes(&mut secret);
    secret
}

/// The code an authenticator app shows at `time` (Unix seconds), as text.
/// totp-rs zero-pads it to the configured digit count, so a code below
/// 100000 keeps its leading zeros and still matches what the user types.
fn code_at(totp: &Totp, time: u64) -> String {
    totp.generate(time).to_string()
}

/// Compares two strings in constant time (with respect to their contents),
/// to avoid leaking how many leading bytes of a guessed TOTP code matched
/// the real one through response-timing differences.
fn constant_time_str_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.bytes()
        .zip(b.bytes())
        .fold(0u8, |diff, (x, y)| diff | (x ^ y))
        == 0
}

/// Verify a TOTP code against the user's stored encrypted secret.
///
/// Returns the matched time-step index (`unix_time / totp.step`) if the
/// code is valid for one of the steps within the allowed skew, or `None`
/// if it doesn't match any of them. The step index (rather than just a
/// bool) lets callers implement precise replay protection: reject only a
/// code whose step was already consumed, not every code submitted within
/// some wall-clock window.
fn verify_totp_code(
    state: &AppState,
    encrypted_secret: &[u8],
    code: &str,
) -> Result<Option<i64>, ApiError> {
    let decrypted = shared::crypto::decrypt_passphrase(encrypted_secret, &state.encryption_key)?;
    let secret = hex::decode(&decrypted)
        .map_err(|e| ApiError::Internal(format!("failed to decode TOTP secret: {e}")))?;

    let totp = create_totp(&secret)?;
    let code = code.trim();

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| ApiError::Internal(format!("system time error: {e}")))?
        .as_secs();
    let current_step = i64::try_from(now.checked_div(totp.step()).unwrap_or(0)).unwrap_or(i64::MAX);
    let skew = i64::from(totp.skew());
    let neg_skew = skew.checked_neg().unwrap_or(i64::MIN);

    for offset in neg_skew..=skew {
        let Some(step) = current_step.checked_add(offset) else {
            continue;
        };
        let Ok(step_u64) = u64::try_from(step) else {
            continue;
        };
        let Some(step_time) = step_u64.checked_mul(totp.step()) else {
            continue;
        };
        if constant_time_str_eq(&code_at(&totp, step_time), code) {
            return Ok(Some(step));
        }
    }
    Ok(None)
}

/// Request payload for TOTP verification during setup.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct TotpVerifyRequest {
    /// The TOTP code to verify.
    pub code: String,
}

shared::redacted_debug!(
    struct TotpVerifyRequest {
        code: _,
    }
);

/// Request payload for disabling TOTP.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct TotpDisableRequest {
    /// The user's current password (required for security).
    pub password: String,
}

shared::redacted_debug!(
    struct TotpDisableRequest {
        password: _,
    }
);

/// Request payload for logging in with a recovery code.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct TotpRecoveryRequest {
    /// The recovery code.
    pub code: String,
    /// The temporary token from the first login step.
    pub temp_token: String,
}

shared::redacted_debug!(
    struct TotpRecoveryRequest {
        code: _,
        temp_token: _,
    }
);

/// Request payload for completing login with a TOTP code.
#[derive(Deserialize, utoipa::ToSchema)]
pub struct TotpLoginVerifyRequest {
    /// The TOTP code.
    pub code: String,
    /// The temporary token from the first login step.
    pub temp_token: String,
}

shared::redacted_debug!(
    struct TotpLoginVerifyRequest {
        code: _,
        temp_token: _,
    }
);

#[utoipa::path(
    post,
    path = "/api/auth/totp/setup",
    tag = "Authentication",
    operation_id = "totp_setup",
    summary = "Generate TOTP setup info (secret + QR code + recovery codes)",
    responses(
        (status = 200, description = "TOTP setup info", body = TotpSetupResponse),
        (status = 401, description = "Not authenticated"),
        (status = 403, description = "Desktop mode, where TOTP can't be enrolled"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Forbidden`] in desktop mode. Returns
/// [`ApiError::Internal`] if TOTP creation, QR generation, or encryption
/// fails. Returns [`ApiError::Database`] if the DB query fails.
pub async fn totp_setup(
    State(state): State<AppState>,
    auth: AuthUser,
) -> Result<Json<TotpSetupResponse>, ApiError> {
    auth.require_account_access()?;
    ensure_totp_enrollment_allowed(state.deployment_mode)?;

    // Re-running setup while TOTP is already enabled would silently overwrite
    // the working secret and recovery codes for anyone with API access to an
    // authenticated session (e.g. via XSS) - require disabling first, which
    // is password-gated.
    let existing = db::get_user_totp_fields(&state.pool, auth.user_id).await?;
    if existing.is_some_and(|f| f.enabled) {
        return Err(ApiError::BadRequest(
            "TOTP is already enabled; disable it before setting it up again".to_string(),
        ));
    }

    // Generate a new secret
    let secret = generate_totp_secret();

    // Create TOTP object with issuer and account name for the URL
    let totp = create_totp_with_label(
        &secret,
        Some("Assimilate".to_string()),
        auth.username.clone(),
    )?;

    let otpauth_uri = totp
        .to_url()
        .map_err(|e| ApiError::Internal(format!("failed to build TOTP URI: {e}")))?;

    // Encrypt the secret
    let encrypted =
        shared::crypto::encrypt_passphrase(&hex::encode(&secret), &state.encryption_key)?;

    // Generate recovery codes
    let recovery_codes = generate_recovery_codes();
    let mut hashed_codes = Vec::with_capacity(recovery_codes.len());
    for code in &recovery_codes {
        hashed_codes.push(hash_recovery_code(code).await?);
    }

    // Store encrypted secret and hashed recovery codes (but don't enable yet)
    db::set_user_totp_secret(&state.pool, auth.user_id, &encrypted, &hashed_codes).await?;

    // Generate QR code as base64 PNG
    let qr_uri = generate_qr_code_uri(&otpauth_uri)?;

    Ok(Json(TotpSetupResponse {
        secret: hex::encode(&secret),
        qr_uri,
        recovery_codes,
    }))
}

#[utoipa::path(
    post,
    path = "/api/auth/totp/verify",
    tag = "Authentication",
    operation_id = "totp_verify",
    summary = "Verify a TOTP code and enable 2FA",
    responses(
        (status = 200, description = "TOTP verification result", body = TotpVerifyResponse),
        (status = 401, description = "Not authenticated"),
        (status = 400, description = "Invalid code"),
        (status = 403, description = "Desktop mode, where TOTP can't be enabled"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Forbidden`] in desktop mode, even for a secret stored
/// by an earlier setup in server mode. Returns [`ApiError::BadRequest`] if
/// TOTP is not set up or the code is invalid. Returns
/// [`ApiError::TooManyRequests`] if the account has too many recent failed
/// attempts. Returns [`ApiError::Internal`] if decryption or TOTP
/// verification fails. Returns [`ApiError::Database`] if the DB query fails.
pub async fn totp_verify(
    State(state): State<AppState>,
    auth: AuthUser,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<TotpVerifyRequest>,
) -> Result<Json<TotpVerifyResponse>, ApiError> {
    auth.require_account_access()?;
    ensure_totp_enrollment_allowed(state.deployment_mode)?;

    let ip = state
        .client_ip_resolver
        .resolve(peer.ip(), &headers)
        .to_string();
    let totp_fields = db::get_user_totp_fields(&state.pool, auth.user_id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("TOTP not set up".to_string()))?;

    let Some(ref encrypted) = totp_fields.secret_encrypted else {
        return Err(ApiError::BadRequest("TOTP not set up".to_string()));
    };

    // Same account-level lockout as totp_disable: a hijacked authenticated
    // session (stolen cookie, XSS) belonging to a user who started but
    // hasn't finished enrollment could otherwise brute-force this
    // guessable 6-digit code with no rate limit at all.
    let checked = check_attempt(
        &state,
        auth.user_id,
        &ip,
        "Too many failed attempts. Try again later.",
        async { verify_totp_code(&state, encrypted, &req.code) },
    )
    .await?;
    let Some(step) = checked else {
        return Err(ApiError::BadRequest(
            "Invalid verification code".to_string(),
        ));
    };

    db::enable_user_totp(&state.pool, auth.user_id, step).await?;

    let backup_codes_remaining =
        Some(i32::try_from(totp_fields.recovery_codes.len()).unwrap_or(i32::MAX));

    Ok(Json(TotpVerifyResponse {
        success: true,
        backup_codes_remaining,
    }))
}

#[utoipa::path(
    post,
    path = "/api/auth/totp/verify-login",
    tag = "Authentication",
    operation_id = "totp_verify_login",
    summary = "Complete login with TOTP code (two-step login)",
    responses(
        (status = 200, description = "Login complete", body = LoginResponse),
        (status = 401, description = "Invalid code or temp token"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Unauthorized`] if the temp token or TOTP code is
/// invalid. Returns [`ApiError::BadRequest`] if TOTP is not configured.
/// Returns [`ApiError::Internal`] if session creation fails.
/// Returns [`ApiError::Database`] if the DB query fails.
pub async fn totp_verify_login(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<TotpLoginVerifyRequest>,
) -> Result<Response, ApiError> {
    // Verify the temp token session exists
    let temp_hashed = crate::api::tokens::hash_token(&req.temp_token);
    let temp_session = db::get_session(&state.pool, &temp_hashed)
        .await
        .map_err(|_| ApiError::Unauthorized("invalid or expired temp token".to_string()))?;

    // A temp_token must be a pending_totp session - a fully authenticated
    // session's raw ID should never satisfy this endpoint's contract, even
    // though ownership already requires possessing a valid session token.
    if !temp_session.pending_totp {
        return Err(ApiError::Unauthorized(
            "invalid or expired temp token".to_string(),
        ));
    }

    let user = db::get_user_by_id(&state.pool, temp_session.user_id).await?;
    let client_ip = state.client_ip_resolver.resolve(peer.ip(), &headers);
    let ip = client_ip.to_string();

    let totp_fields = db::get_user_totp_fields(&state.pool, user.id)
        .await?
        .ok_or_else(|| ApiError::BadRequest("TOTP not set up".to_string()))?;

    if !totp_fields.enabled {
        return Err(ApiError::BadRequest("TOTP not enabled".to_string()));
    }

    // Verify the TOTP code and find which time-step it matches.
    let Some(ref encrypted) = totp_fields.secret_encrypted else {
        return Err(ApiError::BadRequest("TOTP not configured".to_string()));
    };

    let checked = check_attempt(
        &state,
        user.id,
        &ip,
        "Too many failed verification attempts. Try again later.",
        async { verify_totp_code(&state, encrypted, &req.code) },
    )
    .await?;
    let Some(step) = checked else {
        return Err(ApiError::Unauthorized(
            "invalid verification code".to_string(),
        ));
    };

    // TOTP replay protection: reject only if this code's time-step is at or
    // before the last one actually consumed - not merely because a prior
    // login happened recently. A wall-clock-only window would also reject a
    // second, different, currently-valid code from a different device
    // logging in shortly after the first (a real scenario given this PR's
    // multi-device session support), even though it isn't a replay at all.
    //
    // The check and the write happen in one atomic statement (rather than
    // read-then-write) so two requests racing the same code can't both
    // observe "not yet used" before either write lands.
    if !db::try_consume_totp_step(&state.pool, user.id, step).await? {
        return Err(ApiError::Unauthorized("TOTP code already used".to_string()));
    }

    // The TOTP step is the actual completion of login for a TOTP-enabled
    // account -- the password step (login()) deliberately deferred clearing
    // the account lockout / recording success until here, so a correct
    // password alone (without the TOTP code) can't reset the password-
    // lockout escalation tier or be recorded as a successful login.
    complete_second_factor_login(
        &state,
        user,
        &temp_hashed,
        temp_session.remember_me,
        SessionOrigin {
            ip: client_ip,
            method: LoginMethod::Totp,
        },
    )
    .await
}

/// Finishes a login whose second factor was just verified: records the
/// success, swaps the pending temp session for a real one, and audits it.
async fn complete_second_factor_login(
    state: &AppState,
    user: db::UserRow,
    temp_hashed: &str,
    remember_me: bool,
    origin: SessionOrigin,
) -> Result<Response, ApiError> {
    db::record_successful_login(&state.pool, &user.username, &origin.ip.to_string()).await?;
    db::delete_session(&state.pool, temp_hashed).await?;
    let user_resp = super::users::user_row_to_response(&state.pool, user).await?;
    super::auth::create_session_response(state, user_resp, remember_me, origin).await
}

#[utoipa::path(
    post,
    path = "/api/auth/totp/disable",
    tag = "Authentication",
    operation_id = "totp_disable",
    summary = "Disable TOTP/2FA (requires current password)",
    responses(
        (status = 200, description = "TOTP disabled"),
        (status = 401, description = "Not authenticated"),
        (status = 400, description = "Incorrect password"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the password is incorrect.
/// Returns [`ApiError::TooManyRequests`] if the account has too many recent
/// failed attempts.
/// Returns [`ApiError::Database`] if the DB query fails.
pub async fn totp_disable(
    State(state): State<AppState>,
    auth: AuthUser,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<TotpDisableRequest>,
) -> Result<Json<TotpVerifyResponse>, ApiError> {
    auth.require_account_access()?;
    verify_current_password(&state, &auth, peer, &headers, req.password.clone()).await?;

    db::disable_user_totp(&state.pool, auth.user_id).await?;

    Ok(Json(TotpVerifyResponse {
        success: true,
        backup_codes_remaining: None,
    }))
}

/// Checks a password a signed-in user re-enters to confirm a sensitive
/// change, such as turning off two-factor authentication or setting a new
/// password.
///
/// It shares the account-level lockout of the TOTP and recovery login steps:
/// these endpoints accept a password guess from an already-authenticated
/// session, which an attacker with a hijacked session (stolen cookie, XSS)
/// could otherwise use to brute-force the real password with no rate limit at
/// all, since they are not behind the login router either.
///
/// # Errors
///
/// Returns [`ApiError::TooManyRequests`] while the account is locked out, or
/// [`ApiError::BadRequest`] for a wrong password, which also counts as a
/// failed attempt.
pub(crate) async fn verify_current_password(
    state: &AppState,
    auth: &AuthUser,
    peer: SocketAddr,
    headers: &HeaderMap,
    password: String,
) -> Result<(), ApiError> {
    let ip = state.client_ip_resolver.resolve(peer.ip(), headers);
    verify_current_password_from(state, auth, ClientIp(Some(ip)), password).await
}

/// [`verify_current_password`] for a caller whose address is already resolved.
///
/// # Errors
///
/// Like [`verify_current_password`].
pub(crate) async fn verify_current_password_from(
    state: &AppState,
    auth: &AuthUser,
    ip: ClientIp,
    password: String,
) -> Result<(), ApiError> {
    let ip =
        ip.0.map_or_else(|| "unknown".to_owned(), |ip| ip.to_string());
    let checked = check_attempt(
        state,
        auth.user_id,
        &ip,
        "Too many failed attempts. Try again later.",
        async {
            let hash = db::get_user_password_hash_by_id(&state.pool, auth.user_id).await?;
            let valid = super::helpers::verify_password(password, hash)
                .await
                .map_err(|_| ApiError::BadRequest("incorrect password".to_string()))?;
            Ok(valid.then_some(()))
        },
    )
    .await?;
    checked.ok_or_else(|| ApiError::BadRequest("incorrect password".to_string()))
}

#[utoipa::path(
    post,
    path = "/api/auth/totp/recovery",
    tag = "Authentication",
    operation_id = "totp_recovery",
    summary = "Verify a recovery code during login (completes the login)",
    responses(
        (status = 200, description = "Recovery accepted, login complete", body = LoginResponse),
        (status = 401, description = "Invalid recovery code or temp token"),
    )
)]
/// # Errors
///
/// Returns [`ApiError::Unauthorized`] if the temp token or recovery code
/// is invalid. Returns [`ApiError::BadRequest`] if TOTP is not enabled.
/// Returns [`ApiError::Internal`] if session creation fails.
/// Returns [`ApiError::Database`] if the DB query fails.
pub async fn totp_recovery(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    ApiJson(req): ApiJson<TotpRecoveryRequest>,
) -> Result<Response, ApiError> {
    // Validate the temp_token and get the user
    let temp_hashed = crate::api::tokens::hash_token(&req.temp_token);
    let session = db::get_session(&state.pool, &temp_hashed)
        .await
        .map_err(|_| ApiError::Unauthorized("invalid temp token".to_string()))?;

    // A temp_token must be a pending_totp session - a fully authenticated
    // session's raw ID should never satisfy this endpoint's contract, even
    // though ownership already requires possessing a valid session token.
    if !session.pending_totp {
        return Err(ApiError::Unauthorized("invalid temp token".to_string()));
    }

    let client_ip = state.client_ip_resolver.resolve(peer.ip(), &headers);
    let ip = client_ip.to_string();

    let matched_hash = check_attempt(
        &state,
        session.user_id,
        &ip,
        "Too many failed verification attempts. Try again later.",
        async {
            let totp_fields = db::get_user_totp_fields(&state.pool, session.user_id)
                .await?
                .ok_or_else(|| ApiError::BadRequest("TOTP not set up".to_string()))?;
            if !totp_fields.enabled {
                return Err(ApiError::BadRequest("TOTP not enabled".to_string()));
            }
            verify_recovery_code(&req.code, &totp_fields.recovery_codes).await
        },
    )
    .await?;
    let Some(matched_hash) = matched_hash else {
        return Err(ApiError::Unauthorized("invalid recovery code".to_string()));
    };

    // Consume the matched code atomically (remove-if-present in one
    // statement) so a second request racing the same code can't also
    // observe it as still present and consume it a second time.
    if !db::try_consume_totp_recovery_code(&state.pool, session.user_id, &matched_hash).await? {
        return Err(ApiError::Unauthorized("invalid recovery code".to_string()));
    }

    // Recovery-code verification completes login the same way the TOTP-code
    // path does -- reset the password-lockout state and record the success,
    // matching totp_verify_login (see the reasoning in login()'s TOTP
    // branch: only a fully-completed login should do either).
    let user = db::get_user_by_id(&state.pool, session.user_id).await?;
    complete_second_factor_login(
        &state,
        user,
        &temp_hashed,
        session.remember_me,
        SessionOrigin {
            ip: client_ip,
            method: LoginMethod::RecoveryCode,
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_time_str_eq_matches_string_equality() {
        assert!(constant_time_str_eq("123456", "123456"));
        assert!(!constant_time_str_eq("123456", "123457"));
        assert!(!constant_time_str_eq("123456", "12345"));
        assert!(!constant_time_str_eq("", "123456"));
        assert!(constant_time_str_eq("", ""));
    }

    #[test]
    fn generate_recovery_codes_produces_unique_codes() {
        let codes = generate_recovery_codes();
        assert_eq!(codes.len(), RECOVERY_CODE_COUNT);
        let mut sorted = codes.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), codes.len(), "recovery codes must be unique");
    }

    #[tokio::test]
    async fn recovery_code_hash_and_verify_roundtrip() {
        let code = "abcd-1234-ef56-7890";
        let hashed = hash_recovery_code(code).await.unwrap();
        let matched = verify_recovery_code("abcd-1234-ef56-7890", std::slice::from_ref(&hashed))
            .await
            .unwrap();
        assert_eq!(matched, Some(hashed));
    }

    #[tokio::test]
    async fn recovery_code_verify_is_case_insensitive_and_ignores_dashes() {
        let code = "ABCD-1234-EF56-7890";
        let hashed = hash_recovery_code(code).await.unwrap();
        let matched = verify_recovery_code("abcd1234ef567890", std::slice::from_ref(&hashed))
            .await
            .unwrap();
        assert_eq!(matched, Some(hashed));
    }

    #[tokio::test]
    async fn recovery_code_wrong_code_returns_none() {
        let code = "abcd-1234-ef56-7890";
        let hashed = hash_recovery_code(code).await.unwrap();
        let idx = verify_recovery_code("zzzz-zzzz-zzzz-zzzz", &[hashed])
            .await
            .unwrap();
        assert!(idx.is_none());
    }

    #[test]
    fn totp_secret_generation_returns_random_bytes() {
        let secret1 = generate_totp_secret();
        let secret2 = generate_totp_secret();
        assert_eq!(secret1.len(), 20);
        assert_ne!(secret1, secret2);
    }

    #[test]
    fn create_totp_from_secret_succeeds() {
        let secret = generate_totp_secret();
        let totp = create_totp(&secret);
        assert!(totp.is_ok());
    }

    /// RFC 6238 Appendix B, SHA-1, T = 1111111109: the 8-digit code is
    /// 07081804, so the 6-digit code is its last six digits, which begin
    /// with a zero.
    #[test]
    fn a_code_with_a_leading_zero_keeps_it() {
        let totp = create_totp(b"12345678901234567890").unwrap();

        assert_eq!(code_at(&totp, 1_111_111_109), "081804");
    }

    #[test]
    fn create_totp_refuses_a_secret_shorter_than_128_bits() {
        let result = create_totp(&[7u8; 15]);

        assert!(matches!(
            result,
            Err(ApiError::Internal(msg)) if msg.starts_with("failed to create TOTP")
        ));
    }

    #[test]
    fn totp_enrollment_is_refused_only_in_desktop_mode() {
        assert!(ensure_totp_enrollment_allowed(DeploymentMode::Server).is_ok());
        assert!(matches!(
            ensure_totp_enrollment_allowed(DeploymentMode::Desktop),
            Err(ApiError::Forbidden(msg)) if msg.contains("desktop app")
        ));
    }

    mod enrollment {
        use axum::{
            extract::{ConnectInfo, State},
            http::HeaderMap,
        };
        use shared::types::DeploymentMode;
        use sqlx::PgPool;

        use super::super::{
            TotpVerifyRequest, create_totp, generate_totp_secret, totp_setup, totp_verify,
        };
        use crate::{
            AppState, db,
            error::{ApiError, ApiJson},
            test_support::{build_test_state, insert_auth_user},
        };

        const KEY: &[u8] = b"totp-enrollment-test-key";

        fn state_in(pool: &PgPool, mode: DeploymentMode) -> AppState {
            AppState {
                deployment_mode: mode,
                ..build_test_state(pool.clone(), KEY)
            }
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn setup_is_refused_in_desktop_mode(pool: PgPool) {
            let auth = insert_auth_user(&pool, "desktop-setup-user").await;
            let user_id = auth.user_id;

            let result = totp_setup(State(state_in(&pool, DeploymentMode::Desktop)), auth).await;

            assert!(matches!(result, Err(ApiError::Forbidden(_))));
            assert!(
                db::get_user_totp_fields(&pool, user_id)
                    .await
                    .unwrap()
                    .is_none(),
                "a refused setup must not store a secret"
            );
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn enabling_is_refused_in_desktop_mode(pool: PgPool) {
            let auth = insert_auth_user(&pool, "desktop-verify-user").await;
            let user_id = auth.user_id;
            let state = state_in(&pool, DeploymentMode::Desktop);

            // A secret left by a setup started before the switch to desktop
            // mode, with the code the authenticator would show right now.
            let secret = generate_totp_secret();
            let encrypted =
                shared::crypto::encrypt_passphrase(&hex::encode(&secret), &state.encryption_key)
                    .unwrap();
            db::set_user_totp_secret(&pool, user_id, &encrypted, &[])
                .await
                .unwrap();
            let code = create_totp(&secret).unwrap().generate_current().to_string();

            let result = totp_verify(
                State(state),
                auth,
                ConnectInfo("198.51.100.30:40000".parse().unwrap()),
                HeaderMap::new(),
                ApiJson(TotpVerifyRequest { code }),
            )
            .await;

            assert!(matches!(result, Err(ApiError::Forbidden(_))));
            let fields = db::get_user_totp_fields(&pool, user_id)
                .await
                .unwrap()
                .unwrap();
            assert!(!fields.enabled, "TOTP must stay off in desktop mode");
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_code_that_errors_before_it_is_judged_is_not_counted(pool: PgPool) {
            let auth = insert_auth_user(&pool, "undecryptable-secret-user").await;
            let user_id = auth.user_id;
            // A secret that cannot be decrypted makes the check fail with an
            // error after the attempt is reserved.
            db::set_user_totp_secret(&pool, user_id, b"not an encrypted secret", &[])
                .await
                .unwrap();

            for _ in 0..7 {
                let result = totp_verify(
                    State(state_in(&pool, DeploymentMode::Server)),
                    auth.clone(),
                    ConnectInfo("198.51.100.31:40000".parse().unwrap()),
                    HeaderMap::new(),
                    ApiJson(TotpVerifyRequest {
                        code: "123456".to_owned(),
                    }),
                )
                .await;
                assert!(
                    matches!(result, Err(ApiError::Crypto(_))),
                    "an errored attempt must never be throttled: {result:?}"
                );
            }

            assert!(
                matches!(
                    db::begin_totp_attempt(&pool, user_id, "198.51.100.31", 1, 15)
                        .await
                        .unwrap(),
                    db::TotpGate::Admitted(_)
                ),
                "no reserved attempt may be left behind as a failure"
            );
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn a_right_code_is_kept_when_its_attempt_cannot_be_dropped(pool: PgPool) {
            let auth = insert_auth_user(&pool, "undroppable-attempt-user").await;
            let state = state_in(&pool, DeploymentMode::Server);

            // The check renames the column the drop needs, so the reserved
            // attempt of this right guess cannot be dropped afterwards.
            let checked = super::super::check_attempt(
                &state,
                auth.user_id,
                "198.51.100.32",
                "throttled",
                async {
                    sqlx::query!("ALTER TABLE totp_attempts RENAME COLUMN id TO hidden_id")
                        .execute(&pool)
                        .await
                        .map_err(ApiError::Database)?;
                    Ok(Some("matched"))
                },
            )
            .await;

            assert!(
                matches!(checked, Ok(Some("matched"))),
                "a right guess must not be replaced by the failed drop: {checked:?}"
            );
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn setup_still_works_in_server_mode(pool: PgPool) {
            let auth = insert_auth_user(&pool, "server-setup-user").await;
            let user_id = auth.user_id;

            let response = totp_setup(State(state_in(&pool, DeploymentMode::Server)), auth)
                .await
                .unwrap();

            assert_eq!(response.recovery_codes.len(), super::RECOVERY_CODE_COUNT);
            let fields = db::get_user_totp_fields(&pool, user_id)
                .await
                .unwrap()
                .unwrap();
            assert!(fields.secret_encrypted.is_some());
            assert!(!fields.enabled, "setup alone must not enable TOTP");
        }

        #[ignore = "requires DATABASE_URL"]
        #[sqlx::test(migrations = "./migrations")]
        async fn setup_without_an_account_name_stores_nothing(pool: PgPool) {
            // The otpauth URI needs an account name, so a session without a
            // username cannot be enrolled - and must not leave a secret behind.
            let mut auth = insert_auth_user(&pool, "nameless-setup-user").await;
            auth.username = String::new();
            let user_id = auth.user_id;

            let result = totp_setup(State(state_in(&pool, DeploymentMode::Server)), auth).await;

            assert!(matches!(
                result,
                Err(ApiError::Internal(msg)) if msg.starts_with("failed to build TOTP URI")
            ));
            assert!(
                db::get_user_totp_fields(&pool, user_id)
                    .await
                    .unwrap()
                    .is_none(),
                "a failed setup must not store a secret"
            );
        }
    }

    #[tokio::test]
    async fn hash_recovery_code_uses_bcrypt() {
        let code = "test-code-1234";
        let hashed = hash_recovery_code(code).await.unwrap();
        // bcrypt hashes start with $2b$ or $2a$
        assert!(
            hashed.starts_with("$2"),
            "expected bcrypt hash, got: {hashed}"
        );
    }
}
