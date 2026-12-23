// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Logging in to agent hosts with the admin key.
//!
//! The server deploys the agent, starts and stops it, shuts its host down and
//! opens reverse tunnels to it over SSH. It used to do all of that with the key
//! the agents borrow through the SSH agent relay, so an agent could have the
//! relay sign a login to every other agent's host. These logins now use the
//! admin key, which is never in the SSH agent.
//!
//! An agent host set up before the admin key existed authorises only the
//! backup key. Rather than break its deploys and power management on upgrade,
//! a login the host refuses with the admin key is tried once more with the key
//! the server used before, with a warning to deploy the admin key and remove
//! the old one. See `docs/ssh-agent-forwarding.md`.

use std::sync::Arc;

use russh::{
    client,
    keys::{PrivateKey, key::PrivateKeyWithHashAlg},
};
use tracing::warn;

use super::{
    KeyRole, SshClientHandler, SshError, connect_with_password, key_role_for, load_private_key,
    open_session,
};

/// Which key an agent host accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdminLogin {
    /// The admin key.
    AdminKey,
    /// The key the server used for this login before the admin key existed
    /// (as `key_role_for` picks it), which the host still authorises: usually
    /// the backup key the agents can borrow.
    LegacyKey,
}

/// Authenticates `session` as `user` on `host` with `admin`, the admin key,
/// falling back to the key the server used before it. `Ok(None)` when the
/// host accepts neither.
///
/// # Errors
///
/// Returns the SSH error that ended an attempt.
pub(crate) async fn authenticate<H: client::Handler>(
    session: &mut client::Handle<H>,
    host: &str,
    user: &str,
    admin: PrivateKey,
) -> Result<Option<AdminLogin>, russh::Error> {
    if try_key(session, user, admin).await? {
        return Ok(Some(AdminLogin::AdminKey));
    }
    // Without a backup key there is nothing to fall back to, which is the
    // same as the host refusing it.
    let Ok(legacy) = load_private_key(key_role_for(host, user)).await else {
        return Ok(None);
    };
    if !try_key(session, user, legacy).await? {
        return Ok(None);
    }
    warn!(
        host = %host,
        user = %user,
        "logged in to an agent host with the key the agents borrow, because the host does not \
         accept the admin key yet; deploy the SSH key to it again and remove the old key from its \
         authorized_keys"
    );
    Ok(Some(AdminLogin::LegacyKey))
}

async fn try_key<H: client::Handler>(
    session: &mut client::Handle<H>,
    user: &str,
    key: PrivateKey,
) -> Result<bool, russh::Error> {
    let key = PrivateKeyWithHashAlg::new(Arc::new(key), None);
    Ok(session.authenticate_publickey(user, key).await?.success())
}

/// Connects to the agent host `host` as `user` with the admin key, falling
/// back to the key used before it, and says which one the host accepted.
///
/// # Errors
///
/// Returns [`SshError::Connection`] if the host cannot be reached, and
/// [`SshError::Auth`] if it accepts neither key.
pub(crate) async fn connect(
    host: &str,
    user: &str,
    port: u16,
) -> Result<(client::Handle<SshClientHandler>, AdminLogin), SshError> {
    let mut session = open_session(host, port, None).await?;
    let admin = load_private_key(KeyRole::Admin).await?;
    let login = authenticate(&mut session, host, user, admin)
        .await
        .map_err(|e| SshError::Auth(e.to_string()))?
        .ok_or_else(|| SshError::Auth("public key authentication rejected".to_owned()))?;
    Ok((session, login))
}

/// Connects to the agent host `host`: with `password` when one is given, as a
/// deploy to a host without the admin key does, otherwise as [`connect`].
pub(crate) async fn connect_or_password(
    host: &str,
    user: &str,
    port: u16,
    password: Option<&str>,
) -> Result<client::Handle<SshClientHandler>, SshError> {
    match password {
        Some(pw) => connect_with_password(host, user, port, pw).await,
        None => connect(host, user, port).await.map(|(session, _)| session),
    }
}

#[cfg(test)]
mod tests {
    use super::{AdminLogin, connect, connect_or_password};
    use crate::ssh::{
        DeployKeyRequest, SshError, SystemctlAction,
        append_only_tests::{Fixture, HostOptions},
        authorized_keys::{self, Restriction},
        deploy_admin_key, keys, read_existing_unit, set_systemd_service, shutdown_agent_host,
        shutdown_host,
    };

    /// A host that authorises only the admin key.
    async fn admin_only_host() -> Fixture {
        let host = Fixture::start(HostOptions {
            server_key_authorized: false,
            ..HostOptions::default()
        })
        .await;
        let admin = host.scoped(keys::ensure_admin_key()).await.unwrap();
        host.set_authorized_keys(&format!(
            "{}\n",
            keys::admin_authorized_line(&admin).unwrap()
        ));
        host
    }

    async fn admin_public(host: &Fixture) -> ssh_key::PublicKey {
        host.scoped(keys::ensure_admin_key())
            .await
            .unwrap()
            .public_key()
            .clone()
    }

    async fn backup_public(host: &Fixture) -> ssh_key::PublicKey {
        let text = tokio::fs::read_to_string(host.key_dir().join("id_ed25519.pub"))
            .await
            .unwrap();
        ssh_key::PublicKey::from_openssh(text.trim()).unwrap()
    }

    #[tokio::test]
    async fn an_agent_host_with_the_admin_key_is_logged_in_to_with_it() {
        let host = admin_only_host().await;

        let (_, login) = host
            .scoped(connect("127.0.0.1", "borg", host.port))
            .await
            .unwrap();

        assert_eq!(login, AdminLogin::AdminKey);
    }

    #[tokio::test]
    async fn an_agent_host_set_up_before_the_admin_key_falls_back_with_a_warning() {
        // The host authorises only the key the agents borrow, as every agent
        // host did before the admin key existed.
        let host = Fixture::start(HostOptions::default()).await;

        let mut login = None;
        let warnings = crate::test_support::warnings_while(async {
            login = Some(
                Box::pin(host.scoped(connect("127.0.0.1", "borg", host.port)))
                    .await
                    .map(|(_, login)| login),
            );
        })
        .await;

        assert_eq!(login.unwrap().unwrap(), AdminLogin::LegacyKey);
        assert!(
            crate::test_support::logged(&warnings, "does not accept the admin key"),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().all(|w| !w.message.contains("PRIVATE KEY")),
            "{warnings:?}"
        );
    }

    #[tokio::test]
    async fn an_agent_host_that_accepts_neither_key_is_an_auth_error() {
        let host = Fixture::start(HostOptions {
            server_key_authorized: false,
            ..HostOptions::default()
        })
        .await;

        let result = host
            .scoped(connect("127.0.0.1", "borg", host.port))
            .await
            .map(|(_, login)| login);

        assert!(matches!(result, Err(SshError::Auth(_))), "{result:?}");
    }

    #[tokio::test]
    async fn without_the_relayed_key_there_is_nothing_to_fall_back_to() {
        // The host would accept the key the agents borrow, but the server no
        // longer has it.
        let host = Fixture::start(HostOptions::default()).await;
        tokio::fs::remove_file(host.key_dir().join("id_ed25519"))
            .await
            .unwrap();

        let result = host
            .scoped(connect("127.0.0.1", "borg", host.port))
            .await
            .map(|(_, login)| login);

        assert!(matches!(result, Err(SshError::Auth(_))), "{result:?}");
    }

    #[tokio::test]
    async fn the_agent_unit_on_an_agent_host_is_read_with_the_admin_key() {
        let host = admin_only_host().await;

        let content = host
            .scoped(async {
                let session = connect_or_password("127.0.0.1", "borg", host.port, None).await?;
                read_existing_unit(&session, None).await
            })
            .await;

        // The stand-in host answers every command with success and no output:
        // the unit is there but empty, which is no unit to keep.
        assert!(
            matches!(&content, Err(SshError::Exec(message)) if message.contains("is empty")),
            "{content:?}"
        );
        let commands = host.commands();
        let unit = "/etc/systemd/system/assimilate-agent.service";
        assert!(
            matches!(commands.as_slice(), [test, cat]
                if test.contains("test -e ") && test.contains(unit)
                    && cat.contains("cat ") && cat.contains(unit)),
            "{commands:?}"
        );
    }

    #[tokio::test]
    async fn starting_and_shutting_down_an_agent_use_the_admin_key() {
        let host = admin_only_host().await;

        host.scoped(set_systemd_service(
            "127.0.0.1",
            "borg",
            host.port,
            "assimilate-agent",
            SystemctlAction::Start,
        ))
        .await
        .unwrap();
        host.scoped(shutdown_agent_host("127.0.0.1", "borg", host.port))
            .await
            .unwrap();

        let commands = host.commands();
        assert!(
            commands.iter().any(|c| c.contains("systemctl start")),
            "{commands:?}"
        );
        assert!(
            commands.iter().any(|c| c.contains("shutdown -h now")),
            "{commands:?}"
        );
    }

    #[tokio::test]
    async fn shutting_down_a_repository_host_does_not_use_the_admin_key() {
        let host = admin_only_host().await;

        let result = host
            .scoped(shutdown_host("127.0.0.1", "borg", host.port))
            .await;

        assert!(matches!(result, Err(SshError::Auth(_))), "{result:?}");
        assert_eq!(host.commands(), Vec::<String>::new());
    }

    fn deploy_request(port: u16) -> DeployKeyRequest {
        DeployKeyRequest {
            ssh_host: "127.0.0.1".to_owned(),
            ssh_user: "borg".to_owned(),
            ssh_port: Some(port),
            password: "s3cret".to_owned(),
            use_sftp: true,
        }
    }

    #[tokio::test]
    async fn deploying_to_an_agent_host_installs_the_admin_key_not_the_relayed_one() {
        let host = Fixture::start(HostOptions {
            server_key_authorized: false,
            ..HostOptions::default()
        })
        .await;

        let response = host
            .scoped(deploy_admin_key(&deploy_request(host.port)))
            .await
            .unwrap();

        assert!(response.success, "{:?}", response.error);
        assert!(!response.already_deployed);
        let text = host.authorized_keys();
        assert_eq!(
            authorized_keys::restriction_of(&text, &admin_public(&host).await),
            Restriction::Unrestricted
        );
        assert_eq!(
            authorized_keys::restriction_of(&text, &backup_public(&host).await),
            Restriction::Absent
        );
        assert!(text.contains(keys::ADMIN_COMMENT), "{text}");
    }

    #[tokio::test]
    async fn a_host_with_only_the_relayed_key_still_gets_the_admin_key() {
        // The fallback must not make the old key pass for a deployed admin key.
        let host = Fixture::start(HostOptions::default()).await;

        let response = host
            .scoped(deploy_admin_key(&deploy_request(host.port)))
            .await
            .unwrap();

        assert!(response.success, "{:?}", response.error);
        assert!(!response.already_deployed);
        let (_, login) = host
            .scoped(connect("127.0.0.1", "borg", host.port))
            .await
            .unwrap();
        assert_eq!(login, AdminLogin::AdminKey);
    }

    #[tokio::test]
    async fn an_admin_key_already_on_the_host_is_left_alone() {
        let host = admin_only_host().await;
        let before = host.authorized_keys();

        let response = host
            .scoped(deploy_admin_key(&deploy_request(host.port)))
            .await
            .unwrap();

        assert!(response.success && response.already_deployed);
        assert_eq!(host.authorized_keys(), before);
    }

    /// Runs `docker-entrypoint.sh` against stand-ins for the tools it calls,
    /// with a key directory that already holds the server's other keys, and
    /// checks what was handed to `ssh-add`: the only way a key gets into the
    /// SSH agent the relay offers to agents.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_entrypoint_never_loads_the_admin_key_into_the_relayed_agent() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        let keys = dir.path().join("keys");
        tokio::fs::create_dir_all(&bin).await.unwrap();
        tokio::fs::create_dir_all(&keys).await.unwrap();
        tokio::fs::write(keys.join("id_ed25519_admin"), b"admin")
            .await
            .unwrap();
        tokio::fs::write(keys.join("id_ed25519_maintenance"), b"maintenance")
            .await
            .unwrap();
        let added = dir.path().join("added");
        let stubs = [
            ("chown", "exit 0".to_owned()),
            // Keeps the script away from a real /tmp/ssh-agent.sock on this host.
            ("rm", "exit 0".to_owned()),
            (
                "gosu",
                "shift; case \"$1\" in /app/server) exit 0;; esac; exec \"$@\"".to_owned(),
            ),
            (
                "ssh-keygen",
                "while [ $# -gt 0 ]; do [ \"$1\" = -f ] && f=$2; shift; done; echo k > \"$f\"; \
                 echo p > \"$f.pub\""
                    .to_owned(),
            ),
            (
                "ssh-agent",
                "echo 'SSH_AUTH_SOCK=/nowhere; export SSH_AUTH_SOCK;'".to_owned(),
            ),
            ("ssh-add", format!("echo \"$@\" >> '{}'", added.display())),
        ];
        for (name, body) in stubs {
            let path = bin.join(name);
            tokio::fs::write(&path, format!("#!/bin/sh\n{body}\n"))
                .await
                .unwrap();
            tokio::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .await
                .unwrap();
        }
        let entrypoint =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docker-entrypoint.sh");

        let output = tokio::process::Command::new("sh")
            .arg(&entrypoint)
            .env("SSH_KEY_DIR", &keys)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .output()
            .await
            .unwrap();

        assert!(output.status.success(), "{output:?}");
        let added = tokio::fs::read_to_string(&added).await.unwrap();
        assert_eq!(
            added.lines().collect::<Vec<_>>(),
            [keys.join("id_ed25519").display().to_string()],
        );
    }
}
