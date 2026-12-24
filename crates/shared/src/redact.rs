// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! `Debug` output for types that carry a plaintext secret.

/// What `Debug` output shows in place of a secret.
pub const REDACTED: &str = "[REDACTED]";

/// Implements `Debug` for a struct or an enum that carries a plaintext secret:
/// the same output as the derive, with [`REDACTED`] in place of every field
/// marked `: _`.
///
/// Use it instead of `#[derive(Debug)]` on every type that holds a passphrase,
/// password, token or private key. Each field and variant has to be listed, so
/// one added later does not compile until somebody decided whether it may be
/// shown.
///
/// ```
/// struct Login {
///     username: String,
///     password: String,
/// }
///
/// shared::redacted_debug!(struct Login { username, password: _ });
///
/// let login = Login {
///     username: "admin".to_owned(),
///     password: "hunter2".to_owned(),
/// };
/// assert_eq!(
///     format!("{login:?}"),
///     r#"Login { username: "admin", password: "[REDACTED]" }"#
/// );
/// ```
///
/// A field that is not listed is a compile error:
///
/// ```compile_fail,E0027
/// struct Login {
///     username: String,
///     password: String,
/// }
///
/// shared::redacted_debug!(struct Login { username });
/// ```
#[macro_export]
macro_rules! redacted_debug {
    (struct $name:ident { $($field:ident $(: $hidden:tt)?),+ $(,)? }) => {
        impl ::std::fmt::Debug for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                let Self { $($field $(: $hidden)?),+ } = self;
                $crate::redacted_debug!(@fields f $name { $($field $(: $hidden)?),+ })
            }
        }
    };
    (enum $name:ident {
        $($variant:ident $(($item:ident))? $({ $($field:ident $(: $hidden:tt)?),+ $(,)? })?),+
        $(,)?
    }) => {
        impl ::std::fmt::Debug for $name {
            fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                match self {
                    $(Self::$variant $(($item))? $({ $($field $(: $hidden)?),+ })? => {
                        $crate::redacted_debug!(
                            @fields f $variant $(($item))? $({ $($field $(: $hidden)?),+ })?
                        )
                    })+
                }
            }
        }
    };
    (@fields $f:ident $name:ident) => { $f.write_str(stringify!($name)) };
    (@fields $f:ident $name:ident ($item:ident)) => {
        $f.debug_tuple(stringify!($name)).field($item).finish()
    };
    (@fields $f:ident $name:ident { $($field:ident $(: $hidden:tt)?),+ }) => {
        $f.debug_struct(stringify!($name))
            $(.field(stringify!($field), $crate::redacted_debug!(@value $field $($hidden)?)))+
            .finish()
    };
    (@value $field:ident) => { $field };
    (@value $field:ident _) => { &$crate::redact::REDACTED };
}

#[cfg(test)]
mod tests {
    use serde::{Serialize, de::DeserializeOwned};
    use serde_json::{Value, json};

    use crate::{
        enrollment::{
            CreateEnrollmentTokenResponse, EnrollmentTokenResponse, EnrollmentTokenStatus,
        },
        protocol::{AgentToServer, ServerToAgent},
        responses::{
            ApiTokenResponse, CreateApiTokenResponse, DeployJobState, DeployStatusResponse,
            LoginResponse, PassphraseResponse, TotpSetupResponse, UserResponse,
        },
        time::Timestamp,
        types::{ApiTokenScope, RepoConfig},
    };

    const SECRET: &str = "hunter2";

    fn printed<T: std::fmt::Debug>(value: &T) -> String {
        let printed = format!("{value:?}");
        assert!(!printed.contains(SECRET), "{printed}");
        assert!(printed.contains("[REDACTED]"), "{printed}");
        printed
    }

    fn message<T: DeserializeOwned + Serialize>(wire: &Value) -> T {
        let message: T = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(&serde_json::to_value(&message).unwrap(), wire);
        message
    }

    fn repo() -> Value {
        json!({
            "repo_id": 1,
            "name": "nas",
            "repo_path": "/backup",
            "ssh_user": "borg",
            "ssh_host": "nas.example",
            "ssh_port": 22,
            "passphrase": SECRET,
            "compression": "lz4",
            "enabled": true,
            "schedules": [],
        })
    }

    #[test]
    fn a_repository_passphrase_stays_out_of_the_agents_config() {
        let config: RepoConfig = serde_json::from_value(repo()).unwrap();
        assert!(printed(&config).starts_with("RepoConfig { repo_id: RepoId(1), name: \"nas\""));
        assert_eq!(
            serde_json::to_value(&config).unwrap().get("passphrase"),
            Some(&json!(SECRET))
        );

        let update: ServerToAgent = serde_json::from_value(json!({
            "type": "ConfigUpdate",
            "payload": { "agent_hostname": "web-01", "repos": [repo()] },
        }))
        .unwrap();
        assert!(printed(&update).starts_with("ConfigUpdate(AgentConfig {"));
    }

    #[test]
    fn server_messages_hide_their_secrets_and_keep_their_wire_format() {
        let change: ServerToAgent = message(&json!({
            "type": "ChangePassphrase",
            "payload": { "request_id": "r1", "repo_id": 1, "new_passphrase": SECRET },
        }));
        assert_eq!(
            printed(&change),
            "ChangePassphrase { request_id: \"r1\", repo_id: RepoId(1), new_passphrase: \
             \"[REDACTED]\" }"
        );
        printed::<ServerToAgent>(&message(&json!({
            "type": "InitRepo",
            "payload": {
                "repo_path": "/backup",
                "ssh_user": "borg",
                "ssh_host": "nas.example",
                "ssh_port": 22,
                "passphrase": SECRET,
                "encryption": "repokey",
                "request_id": null,
            },
        })));
        printed::<ServerToAgent>(&message(&json!({
            "type": "KeyImport",
            "payload": { "request_id": "r1", "repo_id": 1, "key_data": SECRET },
        })));
        printed::<ServerToAgent>(&message(&json!({
            "type": "Enrolled",
            "payload": { "token": SECRET },
        })));
        assert_eq!(format!("{:?}", ServerToAgent::Ping), "Ping");
    }

    #[test]
    fn agent_messages_hide_their_secrets_and_keep_their_wire_format() {
        printed::<AgentToServer>(&message(&json!({
            "type": "Enroll",
            "payload": { "hostname": "web-01", "domain": null, "enrollment_token": SECRET },
        })));
        printed::<AgentToServer>(&message(&json!({
            "type": "KeyExportResult",
            "payload": { "request_id": "r1", "key_data": SECRET, "error_message": null },
        })));
        let hello: AgentToServer = serde_json::from_value(json!({
            "type": "Hello",
            "payload": { "hostname": "web-01", "token": SECRET, "agent_version": "1.0.0" },
        }))
        .unwrap();
        assert!(printed(&hello).contains("agent_version: \"1.0.0\""));
        assert_eq!(format!("{:?}", AgentToServer::Pong), "Pong");
    }

    #[test]
    fn responses_that_show_a_secret_once_do_not_debug_print_it() {
        let now = Timestamp::now();
        printed(&PassphraseResponse {
            passphrase: SECRET.to_owned(),
        });
        printed(&TotpSetupResponse {
            secret: SECRET.to_owned(),
            qr_uri: format!("otpauth://totp/assimilate?secret={SECRET}"),
            recovery_codes: vec![SECRET.to_owned()],
        });
        printed(&LoginResponse {
            user: UserResponse {
                id: 1,
                username: "admin".to_owned(),
                role: "admin".to_owned(),
                created_at: now,
                last_login_at: None,
                must_change_password: false,
            },
            session_expires_at: now,
            remember_me: false,
            totp_required: true,
            temp_token: Some(SECRET.to_owned()),
        });
        printed(&CreateApiTokenResponse {
            token: ApiTokenResponse {
                id: 1,
                user_id: 1,
                name: "ci".to_owned(),
                scope: ApiTokenScope::Full,
                permissions: None,
                last_used_at: None,
                expires_at: None,
                created_at: now,
            },
            plaintext: SECRET.to_owned(),
        });
        printed(&CreateEnrollmentTokenResponse {
            token: EnrollmentTokenResponse {
                id: 1,
                hint: "abcd".to_owned(),
                created_by: None,
                hostname: None,
                tag_ids: Vec::new(),
                status: EnrollmentTokenStatus::Pending,
                created_at: now,
                expires_at: now,
                used_by: None,
            },
            plaintext: SECRET.to_owned(),
        });
        printed(&DeployStatusResponse {
            state: DeployJobState::Succeeded,
            steps: Vec::new(),
            skipped: false,
            token: Some(SECRET.to_owned()),
            available_version: None,
            error: None,
        });
    }
}
