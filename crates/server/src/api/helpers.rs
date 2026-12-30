// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

mod backup_sources;
mod content_disposition;
mod max_len;
mod query_bounds;

use std::collections::HashMap;

use serde::Deserialize;
use shared::{
    borg::{CommandLine, repo_version::env_for},
    ssh::{borg_rsh, borg_rsh_with_known_hosts},
    types::{BORG_REPO_ENV_KEY, Compression},
};

#[cfg(test)]
pub(crate) use self::max_len::rejection_message;
pub use self::{
    backup_sources::validate_backup_sources,
    content_disposition::attachment_disposition,
    max_len::{
        MaxLen, validate_each_command_max_len, validate_each_max_len, validate_max_len,
        validate_opt_max_len,
    },
    query_bounds::{
        Bounded, Days, ListingLimit, ListingOffset, MAX_DAYS, OutOfRange, PageLimit, ResultOffset,
    },
};
use crate::{error::ApiError, ssh, ssh::host_keys::HostKey};

/// Query parameter for disambiguating a hostname shared by agents in
/// different domains. An agent never reports its own domain (it has no
/// reliable way to learn it), so this is only ever supplied by an admin
/// acting through the UI/API, not by the agent itself.
#[derive(Debug, Default, Deserialize)]
pub struct DomainQuery {
    /// Domain to disambiguate the hostname with, if it is shared by more
    /// than one agent.
    pub domain: Option<String>,
}

/// Upper bound on a paginated `limit`, well above any page size the UI
/// requests in practice (the frontend pages 50 rows at a time, more as a
/// user clicks "Load more"), but well short of letting one request pull an
/// entire large table.
const MAX_PAGE_LIMIT: i64 = 1000;

/// The environment variable borg reads its time zone from.
const TZ_ENV_KEY: &str = "TZ";

/// Rejects a negative `limit`/`offset`, or a `limit` above [`MAX_PAGE_LIMIT`],
/// before either reaches a SQL `LIMIT`/`OFFSET` clause. Postgres itself
/// refuses a negative value there, which without this check surfaces as an
/// opaque `ApiError::Database` (a 500) instead of a 400 that actually names
/// the bad input - the difference between a caller bug and a database going
/// down. The upper bound additionally stops an authenticated caller from
/// requesting an entire table in one response.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if `limit` is negative or exceeds
/// [`MAX_PAGE_LIMIT`], or if `offset` is negative.
pub fn validate_pagination(limit: i64, offset: i64) -> Result<(), ApiError> {
    if limit < 0 {
        return Err(ApiError::BadRequest(
            "limit must be non-negative".to_owned(),
        ));
    }
    if limit > MAX_PAGE_LIMIT {
        return Err(ApiError::BadRequest(format!(
            "limit must not exceed {MAX_PAGE_LIMIT}"
        )));
    }
    if offset < 0 {
        return Err(ApiError::BadRequest(
            "offset must be non-negative".to_owned(),
        ));
    }
    Ok(())
}

/// Builds the base borg environment shared by all server-side borg invocations:
/// the repository passphrase, the SSH command, and the server's `SSH_AUTH_SOCK`
/// when one is present so borg can use the forwarded agent.
///
/// `SSH_AUTH_SOCK` is always forwarded when set, because the server reaches the
/// repository over its own SSH agent. The relocation override
/// (`BORG_RELOCATED_REPO_ACCESS_IS_OK`) is intentionally *not* part of the base:
/// it is added only by callers that have a confirmed pending relocation, so that
/// unrelated operations never silently accept a moved repository.
///
/// This uses `StrictHostKeyChecking=accept-new` against the process's own
/// default `known_hosts` file, so it is only appropriate before a repository
/// has an accepted host key on record (initial connection tests, `borg init`).
/// Once a repository has a pinned `ssh_host_key`, use [`borg_env_for_repo`]
/// instead so the pin is actually enforced.
#[must_use]
pub fn borg_base_env(passphrase: &str) -> HashMap<String, String> {
    let mut env = HashMap::from([
        ("BORG_PASSPHRASE".to_owned(), passphrase.to_owned()),
        ("BORG_RSH".to_owned(), borg_rsh()),
        // Borg 1.x prints local time without saying so; everything that reads
        // its output takes it for UTC.
        (TZ_ENV_KEY.to_owned(), "UTC".to_owned()),
    ]);
    if let Ok(sock) = std::env::var("SSH_AUTH_SOCK") {
        env.insert("SSH_AUTH_SOCK".to_owned(), sock);
    }
    env
}

/// `env` for a borg command that goes by the server's own time zone instead of
/// UTC: one whose output a person reads, or a prune, whose days and weeks end
/// at local midnight.
#[must_use]
pub(crate) fn in_local_time(env: &HashMap<String, String>) -> HashMap<String, String> {
    let mut env = env.clone();
    env.remove(TZ_ENV_KEY);
    env
}

/// [`borg_base_env`] for a borg 1.x repository on a host of `provider`: adds
/// `BORG_REMOTE_PATH` when the provider runs borg under another name than
/// `borg`. [`add_repo_version`] makes it one for borg 2.
#[must_use]
pub fn borg_base_env_for_provider(
    passphrase: &str,
    provider: shared::provider::HostProvider,
) -> HashMap<String, String> {
    let mut env = borg_base_env(passphrase);
    env_for(provider.remote_borg(CommandLine::V1), &mut env);
    env
}

/// Adds to `env`, borg's variables for a repository on a host of `provider`,
/// what a repository of `version` at `url` needs, whose host listens on
/// `ssh_port`. Borg 2 is told the repository by its environment only.
pub(crate) fn add_repo_version(
    env: &mut HashMap<String, String>,
    version: CommandLine,
    provider: shared::provider::HostProvider,
    url: &str,
    ssh_port: u16,
) {
    match version {
        CommandLine::V1 => {}
        CommandLine::V2 => {
            env_for(provider.remote_borg(version), env);
            env.insert(BORG_REPO_ENV_KEY.to_owned(), url.to_owned());
            let rsh = env.remove("BORG_RSH").unwrap_or_else(borg_rsh);
            env.insert("BORG_RSH".to_owned(), version.rsh(rsh, ssh_port));
        }
    }
}

/// Builds the borg environment for an operation against an existing
/// repository, pinning SSH host key verification to `ssh_host_key` when one
/// is on record (via a stable, repo-scoped `known_hosts` file - see
/// [`crate::ssh::write_pinned_known_hosts`]) instead of relying on the
/// process's own default `known_hosts` file.
///
/// Without this, a repo's "Accept SSH key" flow only updates the database and
/// never actually took effect: every server-side borg call still fell back to
/// the shared, unpinned `known_hosts` file, which could be left holding a
/// stale entry for the host, causing every subsequent operation to fail with
/// the same host-key-changed error the user had just accepted.
///
/// The provider's remote borg binary is part of every environment built here
/// (see [`borg_base_env_for_provider`]), so a caller cannot forget it.
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if a host key is pinned but its file cannot
/// be written: borg must not connect to a pinned host unchecked.
pub async fn borg_env_for_repo(
    passphrase: &str,
    repo_id: i64,
    ssh_host: &str,
    ssh_port: u16,
    ssh_host_key: Option<&str>,
    provider: shared::provider::HostProvider,
) -> Result<HashMap<String, String>, ApiError> {
    let mut env = borg_base_env_for_provider(passphrase, provider);

    let Some(host_key) = ssh_host_key else {
        return Ok(env);
    };

    let path = ssh::write_pinned_known_hosts(repo_id, ssh_host, ssh_port, host_key)
        .await
        .map_err(|e| {
            ApiError::Internal(format!(
                "not connecting to repository {repo_id}: its pinned SSH host key cannot be \
                 written to a known_hosts file in SSH_KEY_DIR: {e}"
            ))
        })?;
    env.insert("BORG_RSH".to_owned(), borg_rsh_with_known_hosts(&path));

    Ok(env)
}

/// Default SSH user for borg repository connections.
#[must_use]
pub fn default_ssh_user() -> String {
    "borg".to_string()
}

/// Validates that a field value is not empty, returning a `BadRequest` error with the field name.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub fn validate_non_empty(value: &str, field_name: &str) -> Result<(), ApiError> {
    if value.is_empty() {
        return Err(ApiError::BadRequest(format!(
            "{field_name} must not be empty"
        )));
    }
    Ok(())
}

/// Rejects a value that spans more than one line or holds another control
/// character, such as a host key that would add a second entry (an
/// `@cert-authority *` line, say) to the `known_hosts` file it is written to.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] naming the field.
pub fn validate_single_line(value: &str, field_name: &str) -> Result<(), ApiError> {
    if value.chars().any(char::is_control) {
        return Err(ApiError::BadRequest(format!(
            "{field_name} must be a single line without control characters"
        )));
    }
    Ok(())
}

/// Parses `value` as a single SSH host key, in the normalised form it is
/// stored, pinned and compared in.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] naming the field when `value` is not a
/// single OpenSSH public key of a known algorithm.
pub fn parse_host_key(value: &str, field_name: &str) -> Result<HostKey, ApiError> {
    value
        .parse()
        .map_err(|e| ApiError::BadRequest(format!("{field_name} {e}")))
}

/// Validates and normalizes the compression string from API requests.
/// Accepts: "none", "lz4", "zstd", "zstd,3", "zlib", "zlib,6", or None (defaults to "lz4").
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid.
pub fn validate_compression(value: Option<&str>) -> Result<String, ApiError> {
    parse_compression(value, "compression").map(|c| c.to_string())
}

/// Parses the compression a request or an upload names in `field_name`,
/// `lz4` when it names none.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] naming `field_name` if it is not a
/// compression borg knows.
pub fn parse_compression(value: Option<&str>, field_name: &str) -> Result<Compression, ApiError> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("lz4")
        .parse::<Compression>()
        .map_err(|e| {
            ApiError::BadRequest(format!(
                "invalid {field_name}: {e}. Valid values: none, lz4, zstd, zstd,<level>, zlib, \
                 zlib,<level>"
            ))
        })
}

/// The bcrypt cost of new password and recovery code hashes. Raising it keeps
/// existing hashes valid: each one names its own cost, [`verify_password`]
/// takes as long for a cheaper one, and a login replaces that one.
/// `DUMMY_BCRYPT_HASH` in `api::auth` has to be regenerated at the new cost.
pub const BCRYPT_COST: u32 = 12;

/// Hashes a password using bcrypt in a blocking task.
///
/// # Errors
///
/// Returns an error if:
/// - [`ApiError::Internal`]: an internal error occurs
/// - [`ApiError::Bcrypt`]: password hashing fails
pub async fn hash_password(password: String) -> Result<String, ApiError> {
    tokio::task::spawn_blocking(move || bcrypt::hash(password, BCRYPT_COST))
        .await
        .map_err(|e| ApiError::Internal(format!("join error: {e}")))?
        .map_err(ApiError::Bcrypt)
}

/// The cost `hash` was made at.
fn bcrypt_cost(hash: &str) -> Result<u32, bcrypt::BcryptError> {
    hash.parse::<bcrypt::HashParts>()
        .map(|parts| parts.get_cost())
}

/// Whether `hash` was made at a lower cost than [`BCRYPT_COST`].
pub(crate) fn is_below_current_cost(hash: &str) -> bool {
    bcrypt_cost(hash).is_ok_and(|cost| cost < BCRYPT_COST)
}

/// The costs to hash at, on top of checking a hash of `cost`, for the check
/// to take the work of one at [`BCRYPT_COST`]. Each step up doubles the work,
/// so `2^cost + 2^cost + 2^(cost+1) + ... + 2^(BCRYPT_COST-1)` adds up to
/// exactly `2^BCRYPT_COST`.
const fn padding_costs(cost: u32) -> std::ops::Range<u32> {
    cost..BCRYPT_COST
}

/// Verifies a password against a bcrypt hash in a blocking task.
///
/// A hash made at a lower cost takes as long to check as one at
/// [`BCRYPT_COST`]. Otherwise a login would answer faster for an account
/// whose hash predates a raised cost than for a username that does not exist,
/// and give away which accounts there are.
///
/// # Errors
///
/// Returns [`ApiError::Internal`] if an internal error occurs.
pub async fn verify_password(password: String, hash: String) -> Result<bool, ApiError> {
    let verify = move || {
        let valid = bcrypt::verify(&password, &hash)?;
        padding_costs(bcrypt_cost(&hash)?).try_for_each(|cost| {
            bcrypt::hash(&password, cost).map(|padding| drop(std::hint::black_box(padding)))
        })?;
        Ok(valid)
    };
    tokio::task::spawn_blocking(verify)
        .await
        .map_err(|e| ApiError::Internal(format!("join error: {e}")))?
        .map_err(|e: bcrypt::BcryptError| ApiError::Internal(format!("bcrypt verify error: {e}")))
}

/// Generates a cryptographically random hex string of the specified byte length.
#[must_use]
pub fn generate_random_hex(len_bytes: usize) -> String {
    use std::fmt::Write as _;

    use rand::{Rng, rand_core::UnwrapErr, rngs::SysRng};

    let mut bytes = vec![0u8; len_bytes];
    UnwrapErr(SysRng).fill_bytes(&mut bytes);
    bytes.iter().fold(String::new(), |mut acc, b| {
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

/// Checks that the directory borg will open for the repository path `path` can
/// be listed on the host, and tells the repository's borg version by what is in
/// it.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] if the request is invalid, and
/// [`ApiError::HostKeyRefused`] when the host's SSH key is not pinned or
/// changed.
pub async fn validate_path_exists(
    ssh_host: &str,
    ssh_user: &str,
    ssh_port: u16,
    path: &str,
) -> Result<CommandLine, ApiError> {
    let req = ssh::ListDirRequest {
        ssh_host: ssh_host.to_string(),
        ssh_user: ssh_user.to_string(),
        ssh_port: Some(ssh_port),
        path: crate::repo_dir::RepoDir::from(path).sftp(),
    };
    let res = ssh::list_dir(&req).await?;
    if let Some(err) = res.error {
        return Err(ApiError::BadRequest(format!(
            "repo_path '{path}' does not exist or is not accessible: {err}"
        )));
    }
    let dirs: Vec<&str> = res
        .entries
        .iter()
        .filter(|entry| entry.is_dir)
        .map(|entry| entry.name.as_str())
        .collect();
    Ok(crate::repo_dir::version_by_dirs(&dirs))
}

/// Pushes configuration to all currently connected agents.
pub async fn push_config_to_all_agents(state: &crate::AppState) {
    for agent_id in state.registry.connected_agents().await {
        crate::config_assembler::push_config_to_agent(state, agent_id).await;
    }
}

#[cfg(test)]
mod tests {
    use shared::provider::HostProvider;

    use super::{
        BCRYPT_COST, CommandLine, add_repo_version, borg_base_env, borg_base_env_for_provider,
        borg_env_for_repo, in_local_time, is_below_current_cost, padding_costs,
        validate_compression, validate_pagination, validate_path_exists, validate_single_line,
        verify_password,
    };
    use crate::{
        error::ApiError,
        ssh::append_only_tests::{Fixture, HostOptions},
    };

    /// Checking a hash costs the same work at every cost up to the current
    /// one, which is what keeps a login's timing the same for every account.
    #[test]
    fn padding_makes_up_the_work_a_cheaper_hash_saves() {
        for cost in 4..=BCRYPT_COST {
            let work = padding_costs(cost).fold(1u64 << cost, |sum, c| sum + (1 << c));
            assert_eq!(work, 1 << BCRYPT_COST, "cost {cost}");
        }
        assert!(padding_costs(BCRYPT_COST + 1).is_empty());
    }

    #[tokio::test]
    async fn a_hash_from_before_the_cost_was_raised_still_verifies() {
        let hash = bcrypt::hash("old-password", 10).unwrap();

        assert!(is_below_current_cost(&hash));
        assert!(
            verify_password("old-password".to_owned(), hash.clone())
                .await
                .unwrap()
        );
        assert!(
            !verify_password("other-password".to_owned(), hash)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_malformed_hash_is_an_error_not_a_mismatch() {
        let result = verify_password("any".to_owned(), "not-a-hash".to_owned()).await;

        assert!(matches!(result, Err(ApiError::Internal(_))));
        assert!(!is_below_current_cost("not-a-hash"));
    }

    #[test]
    fn a_single_line_passes_and_a_second_line_is_refused_by_name() {
        assert!(validate_single_line("ssh-ed25519 AAAA root@nas", "ssh_host_key").is_ok());
        for value in [
            "ssh-ed25519 AAAA\n@cert-authority * ssh-ed25519 BBBB",
            "a\rb",
            "a\tb",
        ] {
            assert!(
                matches!(
                    validate_single_line(value, "ssh_host_key"),
                    Err(ApiError::BadRequest(m)) if m.starts_with("ssh_host_key ")
                ),
                "{value:?}"
            );
        }
    }

    // borg_env_for_repo_pins_known_hosts_when_host_key_present lives in
    // ssh.rs's ssh_key_dir_scoped_helpers instead of here: it writes a real
    // pinned known_hosts file under SSH_KEY_DIR, and that env var is already
    // exclusively owned by ssh.rs's combined test to avoid races between
    // parallel tests mutating the same process-global var.

    #[test]
    fn a_provider_borg_is_selected_with_the_remote_path_variable() {
        let env = borg_base_env_for_provider("pw", HostProvider::RsyncNet);
        assert_eq!(
            env.get("BORG_REMOTE_PATH").map(String::as_str),
            Some("borg14")
        );
        let env = borg_base_env_for_provider("pw", HostProvider::Hetzner);
        assert_eq!(
            env.get("BORG_REMOTE_PATH").map(String::as_str),
            Some("borg-1.4")
        );
        assert_eq!(env.get("BORG_PASSPHRASE").map(String::as_str), Some("pw"));
    }

    #[tokio::test]
    async fn the_repo_environment_carries_the_providers_borg() {
        let env = borg_env_for_repo(
            "pw",
            555_000_003,
            "ab1.rsync.net",
            22,
            None,
            HostProvider::RsyncNet,
        )
        .await
        .unwrap();
        assert_eq!(
            env.get("BORG_REMOTE_PATH").map(String::as_str),
            Some("borg14")
        );
    }

    #[test]
    fn a_borg_2_repository_is_reached_at_its_port() {
        let mut env = borg_base_env("pw");
        let one = env.clone();
        let generic = HostProvider::Generic;
        add_repo_version(&mut env, CommandLine::V1, generic, "ssh://b@h:2222/r", 2222);
        assert_eq!(env, one);

        let url = "ssh://b@h:2222//r";
        add_repo_version(&mut env, CommandLine::V2, generic, url, 2222);
        assert_eq!(env.get("BORG_REPO").map(String::as_str), Some(url));
        let rsh = env.get("BORG_RSH").unwrap();
        assert!(rsh.ends_with(" -p 2222"), "{rsh}");
    }

    #[test]
    fn generic_and_borgbase_hosts_run_plain_borg() {
        for provider in [HostProvider::Generic, HostProvider::Borgbase] {
            let env = borg_base_env_for_provider("pw", provider);
            assert!(!env.contains_key("BORG_REMOTE_PATH"), "{provider}");
        }
    }

    #[tokio::test]
    async fn borg_env_for_repo_falls_back_to_accept_new_without_host_key() {
        let env = borg_env_for_repo(
            "hunter2",
            555_000_002,
            "repo.example.com",
            22,
            None,
            HostProvider::Generic,
        )
        .await
        .unwrap();

        let rsh = env.get("BORG_RSH").unwrap();
        assert!(rsh.contains("StrictHostKeyChecking=accept-new"));
        assert!(!rsh.contains("UserKnownHostsFile="));
    }

    /// A pinned host key that cannot be handed to ssh is an error, never an
    /// environment that would accept whatever key the host presents.
    #[tokio::test]
    async fn borg_env_for_repo_fails_when_the_pinned_key_cannot_be_written() {
        let not_a_dir = tempfile::NamedTempFile::new().unwrap();
        let env = borg_env_for_repo(
            "hunter2",
            555_000_004,
            "repo.example.com",
            22,
            Some("ssh-ed25519 AAAA"),
            HostProvider::Generic,
        );

        let env = crate::ssh::TEST_KEY_DIR
            .scope(not_a_dir.path().join("keys"), env)
            .await;

        assert!(
            matches!(&env, Err(ApiError::Internal(m)) if m.contains("known_hosts") && !m.contains("hunter2")),
            "{env:?}"
        );
    }

    #[test]
    fn borg_prints_utc_unless_it_is_to_go_by_the_servers_time_zone() {
        let env = borg_base_env_for_provider("pw", HostProvider::Generic);
        assert_eq!(env.get("TZ").map(String::as_str), Some("UTC"));

        let local = in_local_time(&env);
        assert!(!local.contains_key("TZ"));
        assert_eq!(local.len(), env.len() - 1);
    }

    #[test]
    fn validate_pagination_accepts_zero_and_positive_values() {
        assert!(validate_pagination(0, 0).is_ok());
        assert!(validate_pagination(50, 100).is_ok());
    }

    #[test]
    fn validate_pagination_rejects_a_negative_limit() {
        assert!(matches!(
            validate_pagination(-1, 0),
            Err(ApiError::BadRequest(_))
        ));
    }

    #[test]
    fn validate_pagination_rejects_a_negative_offset() {
        assert!(matches!(
            validate_pagination(50, -1),
            Err(ApiError::BadRequest(_))
        ));
    }

    #[test]
    fn validate_pagination_accepts_the_max_limit_but_rejects_above_it() {
        assert!(validate_pagination(1000, 0).is_ok());
        assert!(matches!(
            validate_pagination(1001, 0),
            Err(ApiError::BadRequest(_))
        ));
    }

    #[test]
    fn validate_compression_defaults_to_lz4_when_absent() {
        assert_eq!(validate_compression(None).unwrap(), "lz4");
        assert_eq!(validate_compression(Some("")).unwrap(), "lz4");
        assert_eq!(validate_compression(Some("  ")).unwrap(), "lz4");
    }

    #[test]
    fn validate_compression_normalizes_bare_zstd_and_zlib() {
        assert_eq!(validate_compression(Some("zstd")).unwrap(), "zstd,3");
        assert_eq!(validate_compression(Some("zlib")).unwrap(), "zlib,6");
    }

    #[test]
    fn validate_compression_passes_through_explicit_levels() {
        assert_eq!(validate_compression(Some("zstd,9")).unwrap(), "zstd,9");
        assert_eq!(validate_compression(Some("none")).unwrap(), "none");
        assert_eq!(validate_compression(Some("lz4")).unwrap(), "lz4");
    }

    #[test]
    fn validate_compression_rejects_unknown_algorithm() {
        assert!(validate_compression(Some("brotli")).is_err());
    }

    #[test]
    fn validate_compression_rejects_invalid_level() {
        assert!(validate_compression(Some("zstd,abc")).is_err());
    }

    #[tokio::test]
    async fn a_repository_path_the_host_does_not_list_is_refused_by_name() {
        let host = Fixture::start(HostOptions::default()).await;
        host.fault(|f| f.deny_listing = Some("/srv/private".to_owned()));
        let check = |path| host.scoped(validate_path_exists("127.0.0.1", "borg", host.port, path));

        let refused = check("/srv/private").await.unwrap_err().to_string();

        assert!(
            refused.starts_with(
                "bad request: repo_path '/srv/private' does not exist or is not accessible: "
            ),
            "{refused}"
        );
        assert!(check("/srv/borg").await.is_ok());

        // Borg opens this one in the root directory as well, not in the
        // login's home.
        let refused = check("srv/private").await.unwrap_err().to_string();
        assert!(
            refused.contains("repo_path 'srv/private' does not"),
            "{refused}"
        );
        assert!(check("./srv/private").await.is_ok());
    }
}
