// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Offering an agent certificates in place of the key it borrows.
//!
//! On a repository host login that is switched to certificates the key alone
//! opens nothing. When the agent machine's `ssh` lists the keys, after its
//! `session-bind` proved which host it is on, the relay signs a certificate
//! for each such login the agent's jobs there need, for those jobs'
//! repositories only. `ssh` then asks for a signature with the certificate,
//! which the server's SSH agent has never heard of, so the relay puts the
//! plain key in its place. A login that takes certificates is signed only
//! with one this connection was given: neither the plain key nor any other
//! certificate is.

use std::collections::BTreeMap;

use russh::keys::ssh_key::{PublicKey, public::KeyData};
use shared::{provider::RemoteBorg, time::Timestamp};

use super::{
    RelayAgent,
    agent_protocol::{IDENTITIES_ANSWER, SIGN_REQUEST, encode},
    scope::{Refusal, Session},
    wire::{self, Reader},
};
use crate::{
    db,
    error::ApiError,
    repo_jobs::{self, NoJob},
    ssh::{
        certificates::{self, Authority, CertificateError, Holder, Scope},
        keys,
    },
};

/// How many certificates one connection keeps. `ssh` lists the keys once per
/// login, so more than this only a client with something else in mind asks for.
const MAX_ISSUED: usize = 16;

/// A certificate this connection was given.
#[derive(Debug)]
struct Issued {
    host_key: KeyData,
    user: String,
    /// The certificate as SSH sends it.
    blob: Vec<u8>,
    valid_before: Timestamp,
}

/// The certificates one relay connection was given.
#[derive(Debug, Default)]
pub struct Certificates {
    issued: Vec<Issued>,
}

/// What a key listing is answered with.
#[derive(Debug, PartialEq, Eq)]
pub enum Listing {
    /// What the server's SSH agent holds: no login on the bound host takes
    /// certificates, or the host is not known.
    Keys,
    /// These certificates.
    Certificates {
        /// The certificates' entries, as in the agent's own answer.
        entries: Vec<u8>,
        count: u32,
        /// Whether the keys the SSH agent holds follow them, for a login on
        /// the same host that takes the key.
        and_keys: bool,
    },
}

/// Why no certificate was signed.
#[derive(Debug, thiserror::Error)]
pub enum OfferError {
    /// The agent may not have one now.
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// The server could not sign one.
    #[error(transparent)]
    Failed(#[from] CertificateError),
}

impl From<ApiError> for OfferError {
    fn from(error: ApiError) -> Self {
        Self::Failed(error.into())
    }
}

/// The repositories of the agent's jobs on one login.
#[derive(Debug, Default)]
struct JobRepos {
    remote_borg: Option<RemoteBorg>,
    paths: Vec<String>,
}

impl Certificates {
    /// Signs the certificates `of` may have on the host `session` is bound
    /// to, and says what to answer a key listing with.
    ///
    /// # Errors
    ///
    /// Refuses when every login there takes certificates and no job needs
    /// one; `ssh` would not ask for a signature then, so this is where such
    /// an attempt shows.
    pub async fn offer(
        &mut self,
        session: &Session,
        of: &RelayAgent<'_>,
    ) -> Result<Listing, OfferError> {
        let Some(host_key) = session.bound_host() else {
            return Ok(Listing::Keys);
        };
        let taking = users_taking_certificates(of, host_key).await?;
        let (certified, plain): (Vec<&str>, Vec<&str>) = session
            .users_on_bound_host()
            .partition(|user| taking.iter().any(|taking| taking == user));
        if certified.is_empty() {
            return Ok(Listing::Keys);
        }
        let and_keys = !plain.is_empty();

        let jobs = match job_repos(of, host_key).await? {
            Ok(jobs) => jobs,
            Err(_) if and_keys => return Ok(Listing::Keys),
            Err(no_job) => return Err(Refusal::from(no_job).into()),
        };
        let mut entries = Vec::new();
        let mut count = 0u32;
        for (user, repos) in jobs
            .iter()
            .filter(|(user, _)| certified.contains(&user.as_str()))
        {
            let issued = issue(of, host_key, user, repos).await?;
            entries.extend(wire::string(&issued.blob));
            entries.extend(wire::string(b"assimilate job certificate"));
            count = count.saturating_add(1);
            self.issued.push(issued);
        }
        let surplus = self.issued.len().saturating_sub(MAX_ISSUED);
        self.issued.drain(..surplus);
        if count == 0 && !and_keys {
            return Err(Refusal::from(NoJob::OtherRepository).into());
        }
        Ok(Listing::Certificates {
            entries,
            count,
            and_keys,
        })
    }

    /// The sign request to pass to the server's SSH agent for `body`, a login
    /// `session` allows: `None` for the request as it came.
    ///
    /// # Errors
    ///
    /// Refuses a login that takes certificates, unless the request is for one
    /// this connection was given for it that has not run out.
    pub async fn authorize_sign(
        &self,
        session: &Session,
        of: &RelayAgent<'_>,
        body: &[u8],
    ) -> Result<Option<Vec<u8>>, OfferError> {
        let login = session.authorize_sign(body)?;
        let taking = users_taking_certificates(of, login.host_key()).await?;
        if !taking.iter().any(|user| login.is_as(user)) {
            return Ok(None);
        }
        let key = backup_key_blob().await?;
        let (blob, rest) = split_sign_request(body)?;
        if blob == key {
            return Err(Refusal::PlainKey.into());
        }
        let certificate = self
            .issued
            .iter()
            .find(|issued| {
                issued.blob == blob
                    && issued.host_key == *login.host_key()
                    && login.is_as(&issued.user)
            })
            .ok_or(Refusal::UnknownCertificate)?;
        if Timestamp::now() >= certificate.valid_before {
            return Err(Refusal::ExpiredCertificate.into());
        }
        Ok(Some(encode(
            SIGN_REQUEST,
            &[wire::string(&key).as_slice(), rest].concat(),
        )))
    }
}

#[cfg(test)]
impl Certificates {
    /// Has every certificate of the connection run out.
    pub fn expire(&mut self) {
        for issued in &mut self.issued {
            issued.valid_before = Timestamp::now();
        }
    }
}

/// The key a sign request asks for, and the rest of its body.
fn split_sign_request(body: &[u8]) -> Result<(&[u8], &[u8]), Refusal> {
    let mut reader = Reader::new(body);
    let blob = reader
        .string()
        .map_err(|e| Refusal::Sign(super::sign_request::SignError::Malformed(e)))?;
    Ok((blob, reader.rest()))
}

/// The key the agents borrow, as SSH sends it.
async fn backup_key_blob() -> Result<Vec<u8>, OfferError> {
    let key = keys::read_backup_public_key()
        .await
        .map_err(CertificateError::from)?;
    Ok(key.to_bytes().map_err(CertificateError::from)?)
}

/// The users whose logins on the host with `host_key` take certificates. Two
/// repository hosts may be the same machine; if either's login does, both do.
async fn users_taking_certificates(
    of: &RelayAgent<'_>,
    host_key: &KeyData,
) -> Result<Vec<String>, ApiError> {
    Ok(db::append_only::list_certificate_logins(&of.state.pool)
        .await?
        .into_iter()
        .filter(|login| {
            login
                .ssh_host_key
                .as_deref()
                .is_some_and(|pinned| is_key(pinned, host_key))
        })
        .map(|login| login.ssh_user)
        .collect())
}

fn is_key(openssh: &str, key: &KeyData) -> bool {
    PublicKey::from_openssh(openssh).is_ok_and(|pinned| pinned.key_data() == key)
}

/// The repositories the jobs `of` is running now need on the host with
/// `host_key`, by user.
async fn job_repos(
    of: &RelayAgent<'_>,
    host_key: &KeyData,
) -> Result<Result<BTreeMap<String, JobRepos>, NoJob>, ApiError> {
    let jobs = match repo_jobs::running(of.state, of.id).await? {
        Ok(jobs) => jobs,
        Err(no_job) => return Ok(Err(no_job)),
    };
    let mut repos: BTreeMap<String, JobRepos> = BTreeMap::new();
    for job in jobs.iter().filter(|job| {
        job.ssh_host_key
            .as_deref()
            .is_some_and(|pinned| is_key(pinned, host_key))
    }) {
        let repo = db::get_repo_with_passphrase(&of.state.pool, job.repo_id).await?;
        let of_login = repos.entry(repo.ssh_user).or_default();
        of_login.remote_borg = repo.provider.defaults().remote_borg;
        if !of_login.paths.contains(&repo.repo_path) {
            of_login.paths.push(repo.repo_path);
        }
    }
    Ok(Ok(repos))
}

/// Signs a certificate for `of` to log in as `user`, to `repos` only.
async fn issue(
    of: &RelayAgent<'_>,
    host_key: &KeyData,
    user: &str,
    repos: &JobRepos,
) -> Result<Issued, CertificateError> {
    let certificate = Authority::load(&of.state.pool, &of.state.encryption_key)
        .await?
        .sign(
            &keys::read_backup_public_key().await?,
            Holder::Agent {
                id: of.id,
                hostname: of.hostname,
            },
            Scope {
                user,
                remote_borg: repos.remote_borg,
                repo_paths: &repos.paths,
            },
        )?;
    let (serial, repositories) = (certificate.serial(), repos.paths.len());
    tracing::info!(
        hostname = %of.hostname,
        user,
        serial,
        repositories,
        "ssh relay: signed a certificate for the agent's jobs"
    );
    Ok(Issued {
        host_key: host_key.clone(),
        user: user.to_owned(),
        blob: certificate.to_bytes()?,
        valid_before: certificates::valid_before(&certificate),
    })
}

/// The answer to a key listing: `count` certificates as `entries`, then what
/// `keys`, the SSH agent's own answer, holds.
pub fn identities_answer(entries: &[u8], count: u32, keys: Option<&[u8]>) -> Vec<u8> {
    let (held, held_entries) = keys.and_then(held_keys).unwrap_or((0, &[]));
    let total = held.saturating_add(count);
    encode(
        IDENTITIES_ANSWER,
        &[total.to_be_bytes().as_slice(), entries, held_entries].concat(),
    )
}

/// How many keys `answer` lists, and their entries; `None` if it is no
/// listing.
fn held_keys(answer: &[u8]) -> Option<(u32, &[u8])> {
    let mut reader = Reader::new(answer);
    reader.u32().ok()?;
    if reader.byte().ok()? != IDENTITIES_ANSWER {
        return None;
    }
    let count = reader.u32().ok()?;
    Some((count, reader.rest()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws::ssh_relay::agent_protocol::FAILURE_REPLY;

    #[test]
    fn certificates_come_before_the_keys_the_agent_holds() {
        let key = [wire::string(b"key"), wire::string(b"comment")].concat();
        let keys = encode(12, &[&[0, 0, 0, 1], key.as_slice()].concat());

        let answer = identities_answer(b"certificate", 1, Some(&keys));

        let expected = [&[0, 0, 0, 2], b"certificate".as_slice(), &key].concat();
        assert_eq!(answer, encode(12, &expected));
        let alone = encode(12, &[&[0, 0, 0, 1], b"certificate".as_slice()].concat());
        for no_keys in [None, Some(FAILURE_REPLY.as_slice()), Some(&[][..])] {
            assert_eq!(identities_answer(b"certificate", 1, no_keys), alone);
        }
    }
}
