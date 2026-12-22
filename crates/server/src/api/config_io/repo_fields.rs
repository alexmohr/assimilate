// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The typed settings of each repository an uploaded configuration carries,
//! read before anything is written: a value the REST paths would refuse fails
//! the whole import with a 400, rather than reaching the database.

use std::collections::{HashMap, hash_map::Entry};

use shared::{
    repo_address::RepoLocation,
    types::{BorgEncryption, Compression},
};

use super::RepoExport;
use crate::{
    api::{helpers, repo_hosts},
    error::ApiError,
};

/// One repository of an upload, with its settings parsed.
#[derive(Debug)]
pub(super) struct ImportedRepo<'a> {
    /// Its position in the upload, such as `repos[2]`.
    pub at: String,
    /// The repository as uploaded.
    pub export: &'a RepoExport,
    /// Where it is reached.
    pub location: RepoLocation,
    /// How borg compresses what it writes there.
    pub compression: Compression,
    /// Its encryption mode.
    pub encryption: BorgEncryption,
}

/// Parses every repository of an upload, refusing the first one with a
/// setting the REST paths would refuse, naming it by its position, or one
/// whose name an earlier one already has.
///
/// # Errors
///
/// Returns [`ApiError::BadRequest`] naming the offending field.
pub(super) fn parse(repos: &[RepoExport]) -> Result<Vec<ImportedRepo<'_>>, ApiError> {
    let mut first_at: HashMap<&str, usize> = HashMap::new();
    repos
        .iter()
        .enumerate()
        .map(|(i, repo)| {
            let at = format!("repos[{i}]");
            match first_at.entry(repo.name.as_str()) {
                Entry::Occupied(first) => Err(ApiError::BadRequest(format!(
                    "{at}.name {:?} is already the name of repos[{}]",
                    repo.name,
                    first.get()
                ))),
                Entry::Vacant(slot) => {
                    slot.insert(i);
                    parse_repo(repo, at)
                }
            }
        })
        .collect()
}

fn parse_repo(repo: &RepoExport, at: String) -> Result<ImportedRepo<'_>, ApiError> {
    helpers::validate_non_empty(&repo.name, &format!("{at}.name"))?;
    helpers::validate_non_empty(&repo.repo_path, &format!("{at}.repo_path"))?;
    repo_hosts::validate_port(repo.ssh_port)
        .map_err(|_| ApiError::BadRequest(format!("{at}.ssh_port must be between 1 and 65535")))?;
    let location = RepoLocation::parse(&repo.ssh_user, &repo.ssh_host, &repo.repo_path)
        .map_err(|e| ApiError::BadRequest(format!("{at}.{} {}", e.field(), e.rule())))?;
    let compression =
        helpers::parse_compression(Some(&repo.compression), &format!("{at}.compression"))?;
    let encryption = repo.encryption.parse::<BorgEncryption>().map_err(|_| {
        ApiError::BadRequest(format!(
            "invalid {at}.encryption {:?}. Valid values: repokey, repokey-blake2, keyfile, \
             keyfile-blake2, authenticated, authenticated-blake2, none",
            repo.encryption
        ))
    })?;
    Ok(ImportedRepo {
        at,
        export: repo,
        location,
        compression,
        encryption,
    })
}

#[cfg(test)]
mod tests {
    use shared::provider::HostProvider;

    use super::*;

    fn repo(name: &str) -> RepoExport {
        RepoExport {
            name: name.to_owned(),
            repo_path: "/srv/borg/repo".to_owned(),
            ssh_user: "borg".to_owned(),
            ssh_host: "nas.lan".to_owned(),
            ssh_port: 22,
            compression: "zstd".to_owned(),
            encryption: "repokey-blake2".to_owned(),
            enabled: true,
            sync_schedule: None,
            ssh_host_key: None,
            provider: HostProvider::Generic,
            quota_warn_bytes: None,
            quota_critical_bytes: None,
            quota_warn_action: String::new(),
            quota_critical_action: String::new(),
            quota_enabled: None,
            tags: Vec::new(),
        }
    }

    fn refusal(repos: &[RepoExport]) -> String {
        match parse(repos) {
            Err(ApiError::BadRequest(message)) => message,
            other => panic!("expected a bad request, got {other:?}"),
        }
    }

    #[test]
    fn settings_are_read_into_their_types() {
        let repos = [repo("a")];
        let parsed = parse(&repos).unwrap();
        let [parsed] = parsed.as_slice() else {
            panic!("expected one repository");
        };
        assert_eq!(parsed.at, "repos[0]");
        assert_eq!(parsed.compression, Compression::Zstd { level: 3 });
        assert_eq!(parsed.encryption, BorgEncryption::RepokeyBlake2);
        assert_eq!(parsed.location.repo_path.as_str(), "/srv/borg/repo");
    }

    #[test]
    fn an_unknown_compression_is_refused_by_position() {
        let mut bogus = repo("b");
        bogus.compression = "bogus".to_owned();
        let message = refusal(&[repo("a"), bogus]);
        assert!(
            message.starts_with("invalid repos[1].compression: "),
            "{message}"
        );
    }

    #[test]
    fn an_unknown_encryption_is_refused_by_position() {
        let mut bogus = repo("a");
        bogus.encryption = "rot13".to_owned();
        let message = refusal(&[bogus]);
        assert!(
            message.starts_with("invalid repos[0].encryption \"rot13\""),
            "{message}"
        );
    }

    #[test]
    fn a_port_out_of_range_is_refused() {
        let mut far = repo("a");
        far.ssh_port = 70_000;
        assert_eq!(
            refusal(&[far]),
            "repos[0].ssh_port must be between 1 and 65535"
        );
    }

    #[test]
    fn an_empty_name_or_path_is_refused() {
        let mut nameless = repo("");
        assert_eq!(
            refusal(&[nameless.clone()]),
            "repos[0].name must not be empty"
        );
        nameless.name = "a".to_owned();
        nameless.repo_path = String::new();
        assert_eq!(refusal(&[nameless]), "repos[0].repo_path must not be empty");
    }

    #[test]
    fn a_name_used_twice_is_refused() {
        assert_eq!(
            refusal(&[repo("a"), repo("b"), repo("a")]),
            "repos[2].name \"a\" is already the name of repos[0]"
        );
    }
}
