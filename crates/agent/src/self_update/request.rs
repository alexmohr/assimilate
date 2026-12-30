// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The agent's half of an update: fetch the build the server offers, check
//! it, and leave it for the host's updater, or on Windows install it.

use std::path::{Path, PathBuf};

use shared::{host_policy::HostPolicy, protocol::AgentToServer};

use super::{
    Host, LAST_ERROR, Platform, ReleaseKey, STAGED_BUILD, STAGED_SIGNATURE, UPDATE_REQUEST,
    download::{BuildSource, DownloadError, HttpSource, fetch_build},
    signature::{self, BuildIdentity, Refusal},
    status, unavailable_reason,
};

/// Why a build was not handed to the updater.
#[derive(Debug, thiserror::Error)]
pub enum UpdateError {
    #[error("{0}")]
    Unavailable(String),
    #[error("this agent has no release key to check a build against")]
    NoKey,
    #[error(transparent)]
    Download(#[from] DownloadError),
    #[error("refusing the build: {0}")]
    Refused(#[from] Refusal),
    #[cfg(any(windows, test))]
    #[error("could not install the package: {0}")]
    Package(#[from] super::package::PackageError),
    #[error("could not hand the build to the updater in {dir}: {source}")]
    Stage { dir: String, source: std::io::Error },
}

/// Answers the server's request to update to `version`: `UpdateStaged` once
/// the host's updater has a build that passed the checks, or on Windows once
/// it is installed, else `OperationFailed` saying why.
pub async fn handle_update_request(
    server_url: &str,
    policy: HostPolicy,
    request_id: String,
    version: &str,
) -> AgentToServer {
    let update = Update {
        host: Host::probe().await,
        policy,
        key: super::release_key().await,
        running: BuildIdentity::running(),
        dir: &update_dir(),
    };
    update
        .answer(&HttpSource::new(server_url), request_id, version)
        .await
}

/// Where a checked build goes: to the host's updater.
#[cfg(not(windows))]
fn update_dir() -> PathBuf {
    PathBuf::from(super::UPDATE_DIR)
}

/// Where a checked build goes: over the installation the agent runs from.
#[cfg(windows)]
fn update_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned))
        .unwrap_or_default()
}

/// What answering an update request takes from the host.
struct Update<'a> {
    host: Host,
    policy: HostPolicy,
    key: Option<ReleaseKey>,
    running: BuildIdentity,
    /// Where the build is left for the updater, or on Windows installed.
    dir: &'a Path,
}

impl Update<'_> {
    /// [`handle_update_request`], with the build from `source`.
    async fn answer(
        self,
        source: &impl BuildSource,
        request_id: String,
        version: &str,
    ) -> AgentToServer {
        let status = status(self.host, &self.policy, self.key.as_ref());
        let staged = match (unavailable_reason(status), self.key.clone()) {
            (None, Some(key)) => self.hand_over(source, &key, version).await,
            // A host without a key is never ready, so it always has a reason.
            (reason, _) => Err(reason.map_or(UpdateError::NoKey, UpdateError::Unavailable)),
        };
        match staged {
            Ok(version) => {
                tracing::info!(version = %version, "a new build is ready to run");
                AgentToServer::UpdateStaged {
                    request_id,
                    version,
                }
            }
            Err(e) => {
                tracing::warn!("update refused: {e}");
                AgentToServer::OperationFailed {
                    request_id,
                    error: e.to_string(),
                }
            }
        }
    }

    /// Fetches and checks the build, and gives it to what installs it on
    /// this platform.
    async fn hand_over(
        &self,
        source: &impl BuildSource,
        key: &ReleaseKey,
        version: &str,
    ) -> Result<String, UpdateError> {
        match self.host.platform {
            #[cfg(any(windows, test))]
            Platform::WindowsService => {
                let (package, _signature, signed) =
                    fetch_checked(source, key, &self.running, version).await?;
                super::package::install(self.dir, package).await?;
                Ok(signed.version)
            }
            Platform::Linux | Platform::Other => {
                stage_update(source, key, &self.running, version, self.dir).await
            }
        }
    }
}

/// Fetches the build from `source` with its signature, and checks it: that
/// `key` signed it, and that it is the `requested` one, for this platform and
/// newer than `running`.
async fn fetch_checked(
    source: &impl BuildSource,
    key: &ReleaseKey,
    running: &BuildIdentity,
    requested: &str,
) -> Result<(Vec<u8>, Vec<u8>, BuildIdentity), UpdateError> {
    let (build, signature) = fetch_build(source, std::env::consts::ARCH).await?;
    let signed = signature::verify(key, &build, &signature)?;
    signature::accept(&signed, running, Some(requested))?;
    Ok((build, signature, signed))
}

/// Fetches the build from `source`, checks it like the updater will, and
/// leaves it with its signature in `dir`, writing the request file that
/// starts the updater last. Returns the version the signature names.
pub async fn stage_update(
    source: &impl BuildSource,
    key: &ReleaseKey,
    running: &BuildIdentity,
    requested: &str,
    dir: &Path,
) -> Result<String, UpdateError> {
    let (build, signature, signed) = fetch_checked(source, key, running, requested).await?;
    let stage_error = |source| UpdateError::Stage {
        dir: dir.display().to_string(),
        source,
    };
    // A failure the updater recorded before is about an older request.
    remove_if_present(&dir.join(LAST_ERROR))
        .await
        .map_err(stage_error)?;
    write_replacing(dir, STAGED_BUILD, &build)
        .await
        .map_err(stage_error)?;
    write_replacing(dir, STAGED_SIGNATURE, &signature)
        .await
        .map_err(stage_error)?;
    write_replacing(dir, UPDATE_REQUEST, signed.version.as_bytes())
        .await
        .map_err(stage_error)?;
    Ok(signed.version)
}

async fn remove_if_present(path: &Path) -> std::io::Result<()> {
    match tokio::fs::remove_file(path).await {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// Writes `name` in `dir` whole or not at all: to a temporary file first,
/// then renamed over the old one.
async fn write_replacing(dir: &Path, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    use tokio::io::AsyncWriteExt as _;

    let temp = dir.join(format!(".{name}.tmp"));
    remove_if_present(&temp).await?;
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .await?;
    file.write_all(bytes).await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&temp, dir.join(name)).await
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use crate::{
        self_update::signature::tests::{
            BUILD, PACKAGE, PACKAGE_SIGNATURE, X86_64, key, older_windows, older_x86_64,
            package_key,
        },
        tests::files::count,
    };

    /// Serves fixed bodies by path, ignoring the query.
    struct Fixed(HashMap<&'static str, Vec<u8>>);

    impl BuildSource for Fixed {
        fn fetch(
            &self,
            path: &str,
            limit: u64,
        ) -> impl std::future::Future<Output = Result<Vec<u8>, DownloadError>> {
            let path = path.split_once('?').map_or(path, |(path, _)| path);
            let body = self.0.get(path).cloned().unwrap_or_default();
            let fetched = if u64::try_from(body.len()).unwrap() > limit {
                Err(DownloadError::TooLarge {
                    url: path.to_owned(),
                    limit,
                })
            } else {
                Ok(body)
            };
            std::future::ready(fetched)
        }
    }

    fn server(signature: &str) -> Fixed {
        Fixed(HashMap::from([
            ("/download/agent", BUILD.to_vec()),
            ("/download/agent.minisig", signature.as_bytes().to_vec()),
        ]))
    }

    /// The test vectors are signed for x86-64 Linux.
    #[cfg(target_arch = "x86_64")]
    #[tokio::test]
    async fn a_good_build_is_left_for_the_updater() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join(LAST_ERROR), "old failure")
            .await
            .unwrap();

        let version = stage_update(
            &server(X86_64),
            &key(),
            &older_x86_64(),
            "0.9.4",
            dir.path(),
        )
        .await
        .unwrap();

        assert_eq!(version, "0.9.4");
        assert_eq!(
            tokio::fs::read(dir.path().join(STAGED_BUILD))
                .await
                .unwrap(),
            BUILD
        );
        assert_eq!(
            tokio::fs::read_to_string(dir.path().join(STAGED_SIGNATURE))
                .await
                .unwrap(),
            X86_64
        );
        assert!(
            tokio::fs::try_exists(dir.path().join(UPDATE_REQUEST))
                .await
                .unwrap()
        );
        assert!(
            !tokio::fs::try_exists(dir.path().join(LAST_ERROR))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_bad_build_leaves_nothing_for_the_updater() {
        let dir = tempfile::tempdir().unwrap();
        let forged = X86_64.replace("version=0.9.4", "version=0.9.5");

        let staged = stage_update(
            &server(&forged),
            &key(),
            &older_x86_64(),
            "0.9.5",
            dir.path(),
        )
        .await;

        assert!(matches!(staged, Err(UpdateError::Refused(_))), "{staged:?}");
        assert_eq!(count(dir.path()).await, 0);
    }

    #[cfg(target_arch = "x86_64")]
    #[tokio::test]
    async fn a_build_other_than_the_requested_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();

        let staged = stage_update(
            &server(X86_64),
            &key(),
            &older_x86_64(),
            "1.0.0",
            dir.path(),
        )
        .await;

        assert!(matches!(
            staged,
            Err(UpdateError::Refused(Refusal::NotRequested { .. }))
        ));
        assert!(
            !tokio::fs::try_exists(dir.path().join(UPDATE_REQUEST))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn an_oversized_signature_is_not_fetched_whole() {
        let dir = tempfile::tempdir().unwrap();
        let huge = "x".repeat(usize::try_from(super::super::MAX_SIGNATURE_BYTES).unwrap() + 1);

        let staged =
            stage_update(&server(&huge), &key(), &older_x86_64(), "0.9.4", dir.path()).await;

        let too_large = matches!(
            staged,
            Err(UpdateError::Download(DownloadError::TooLarge { .. }))
        );
        assert!(too_large, "{staged:?}");
        assert_eq!(count(dir.path()).await, 0);
    }

    #[cfg(target_arch = "x86_64")]
    #[tokio::test]
    async fn a_build_that_cannot_be_handed_over_says_where() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");

        let staged =
            stage_update(&server(X86_64), &key(), &older_x86_64(), "0.9.4", &missing).await;

        let error = staged.unwrap_err();
        assert!(matches!(error, UpdateError::Stage { .. }), "{error}");
        assert!(
            error.to_string().contains(&missing.display().to_string()),
            "{error}"
        );
    }

    const READY: Host = Host {
        platform: Platform::Linux,
        systemd: true,
        updater: true,
    };

    fn update(dir: &Path, key: Option<ReleaseKey>) -> Update<'_> {
        Update {
            host: READY,
            policy: HostPolicy::default(),
            key,
            running: older_x86_64(),
            dir,
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[tokio::test]
    async fn a_ready_host_answers_with_the_staged_version() {
        let dir = tempfile::tempdir().unwrap();

        let answer = update(dir.path(), Some(key()))
            .answer(&server(X86_64), "req-1".to_owned(), "0.9.4")
            .await;

        assert!(
            matches!(
                &answer,
                AgentToServer::UpdateStaged { request_id, version }
                    if request_id == "req-1" && version == "0.9.4"
            ),
            "{answer:?}"
        );
        assert!(
            tokio::fs::try_exists(dir.path().join(UPDATE_REQUEST))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn a_refused_build_is_answered_with_the_reason() {
        let dir = tempfile::tempdir().unwrap();
        let forged = X86_64.replace("version=0.9.4", "version=0.9.5");

        let answer = update(dir.path(), Some(key()))
            .answer(&server(&forged), "req-2".to_owned(), "0.9.5")
            .await;

        assert!(
            matches!(
                &answer,
                AgentToServer::OperationFailed { request_id, error }
                    if request_id == "req-2" && error.starts_with("refusing the build")
            ),
            "{answer:?}"
        );
        assert_eq!(count(dir.path()).await, 0);
    }

    #[tokio::test]
    async fn a_host_without_a_key_or_an_updater_refuses_before_fetching() {
        let dir = tempfile::tempdir().unwrap();
        // Nothing to fetch: an update that got as far as fetching would
        // fail on the empty signature, not on the host.
        let nothing = Fixed(HashMap::new());

        let no_key = update(dir.path(), None)
            .answer(&nothing, "req-3".to_owned(), "0.9.4")
            .await;
        let no_updater = Update {
            host: Host {
                updater: false,
                ..READY
            },
            ..update(dir.path(), Some(key()))
        }
        .answer(&nothing, "req-4".to_owned(), "0.9.4")
        .await;

        assert!(
            matches!(
                &no_key,
                AgentToServer::OperationFailed { request_id, error }
                    if request_id == "req-3" && error.contains("no release key")
            ),
            "{no_key:?}"
        );
        assert!(
            matches!(
                &no_updater,
                AgentToServer::OperationFailed { request_id, error }
                    if request_id == "req-4" && error.contains("has no updater")
            ),
            "{no_updater:?}"
        );
        assert_eq!(count(dir.path()).await, 0);
    }

    /// The Windows service installs the package itself, over the agent it
    /// runs from.
    #[tokio::test]
    async fn a_windows_service_installs_the_package() {
        let dir = tempfile::tempdir().unwrap();
        let agent = dir.path().join("assimilate-agent.exe");
        tokio::fs::write(&agent, "old agent").await.unwrap();
        let service = |running| Update {
            host: Host {
                platform: Platform::WindowsService,
                systemd: false,
                updater: false,
            },
            policy: HostPolicy::default(),
            key: Some(package_key()),
            running,
            dir: dir.path(),
        };
        let server = Fixed(HashMap::from([
            ("/download/agent", PACKAGE.to_vec()),
            ("/download/agent.minisig", PACKAGE_SIGNATURE.to_vec()),
        ]));

        let answer = service(older_windows())
            .answer(&server, "req-6".to_owned(), "0.9.4")
            .await;

        assert!(
            matches!(
                &answer,
                AgentToServer::UpdateStaged { request_id, version }
                    if request_id == "req-6" && version == "0.9.4"
            ),
            "{answer:?}"
        );
        assert_eq!(
            tokio::fs::read_to_string(&agent).await.unwrap(),
            "new agent"
        );

        // The same package again, on a host that cannot take it.
        tokio::fs::remove_file(&agent).await.unwrap();
        let answer = service(older_windows())
            .answer(&server, "req-7".to_owned(), "0.9.4")
            .await;
        assert!(
            matches!(
                &answer,
                AgentToServer::OperationFailed { request_id, error }
                    if request_id == "req-7" && error.starts_with("could not install the package")
            ),
            "{answer:?}"
        );
        // A Linux agent never takes the Windows package, whoever signed it.
        let answer = service(older_x86_64())
            .answer(&server, "req-8".to_owned(), "0.9.4")
            .await;
        assert!(
            matches!(
                &answer,
                AgentToServer::OperationFailed { error, .. }
                    if error.contains("the build is for windows-x86_64")
            ),
            "{answer:?}"
        );
    }

    /// Whatever this host is, a policy that turns updates off, or a
    /// platform without an updater, refuses before anything is fetched
    /// from the (unreachable) server.
    #[tokio::test]
    async fn the_running_host_refuses_an_update_its_policy_turns_off() {
        let policy = HostPolicy {
            updates: shared::host_policy::UpdatePolicy::Off,
            ..HostPolicy::default()
        };

        let answer =
            handle_update_request("ws://127.0.0.1:9", policy, "req-5".to_owned(), "0.9.4").await;

        assert!(
            matches!(
                &answer,
                AgentToServer::OperationFailed { request_id, error }
                    if request_id == "req-5"
                        && (error.contains("turns updates from the server off")
                            || error.contains("cannot update itself"))
            ),
            "{answer:?}"
        );
    }
}
