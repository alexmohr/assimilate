// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! A host with no agent token trading a single-use enrollment token for one.
//! This runs inside the encrypted agent channel, so the exchange only happens
//! with a server holding the key the host pinned.

use axum::extract::ws::Message;
use futures_util::{Sink, SinkExt};
use shared::{audit::AuditEvent, enrollment::ENROLLMENT_REFUSED, protocol::ServerToAgent};

use crate::{
    AppState,
    api::{
        audit_trail::{self, AuditTarget},
        helpers::{self, MaxLen},
        tokens::hash_token,
    },
    db::enrollment_tokens::{EnrollError, enroll_agent, enrollment_token_is_usable},
    ws::pre_auth::{AgentHostname, has_forbidden_character},
};

/// What an agent sends to enroll.
pub(super) struct EnrollRequest {
    pub(super) hostname: String,
    pub(super) domain: Option<String>,
    pub(super) enrollment_token: String,
}

/// Why a request was turned down, and what the host is told.
enum Refusal {
    /// The token cannot be used. The same words for every cause.
    Token,
    /// The host's name or domain is not acceptable.
    Invalid(String),
    /// The agent already exists, or the server failed.
    Other(&'static str),
}

impl Refusal {
    fn reason(self) -> String {
        match self {
            Self::Token => ENROLLMENT_REFUSED.to_owned(),
            Self::Invalid(reason) => reason,
            Self::Other(reason) => reason.to_owned(),
        }
    }
}

/// Why a domain that could forge a log line is turned down.
const FORBIDDEN_DOMAIN_REASON: &str = "the domain holds a control character or line break";

/// Checks the request's hostname the way a `Hello`'s is checked, and its
/// domain's length and characters by the same rules, so that no line break
/// or control sequence in either reaches a log line or the database. Neither
/// refusal repeats what was sent.
fn validate(request: &EnrollRequest) -> Result<AgentHostname<'_>, Refusal> {
    let hostname =
        AgentHostname::parse(&request.hostname).map_err(|e| Refusal::Invalid(e.to_string()))?;
    helpers::validate_opt_max_len(request.domain.as_deref(), "domain", MaxLen::Hostname)
        .map_err(|e| Refusal::Invalid(e.to_string()))?;
    if request
        .domain
        .as_deref()
        .is_some_and(has_forbidden_character)
    {
        return Err(Refusal::Invalid(FORBIDDEN_DOMAIN_REASON.to_owned()));
    }
    Ok(hostname)
}

async fn send<Si>(ws_sink: &mut Si, message: &ServerToAgent)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    // The answers are plain data, so they always serialize; only the send can fail.
    let json = serde_json::to_string(message).unwrap_or_default();
    if let Err(e) = ws_sink.send(Message::Text(json.into())).await {
        tracing::debug!(error = %e, "ws send failed");
    }
}

/// Spends the token on a new agent named `hostname` and returns the agent's
/// own token.
async fn enroll(
    state: &AppState,
    hostname: AgentHostname<'_>,
    request: &EnrollRequest,
) -> Result<String, Refusal> {
    // Before the bcrypt hash below, which costs real CPU: this endpoint answers
    // anyone who can reach the server, so a token that does not exist must not.
    let token_hash = hash_token(&request.enrollment_token);
    let usable = enrollment_token_is_usable(&state.pool, &token_hash, hostname.as_str()).await;
    if !usable.map_err(|_| Refusal::Other("enrollment failed"))? {
        return Err(Refusal::Token);
    }

    let agent_token = helpers::generate_random_hex(32);
    let to_hash = agent_token.clone();
    let agent_token_hash =
        tokio::task::spawn_blocking(move || bcrypt::hash(to_hash, bcrypt::DEFAULT_COST))
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(Refusal::Other("enrollment failed"))?;

    let enrolled = enroll_agent(
        &state.pool,
        &token_hash,
        hostname.as_str(),
        request.domain.as_deref(),
        &agent_token_hash,
    )
    .await
    .map_err(|e| match e {
        EnrollError::Refused => Refusal::Token,
        EnrollError::AgentExists => {
            Refusal::Other("an agent with this hostname already exists on the server")
        }
        EnrollError::Database(error) => {
            tracing::error!(error = %error, "enrollment failed");
            Refusal::Other("enrollment failed")
        }
    })?;

    audit_trail::record_system(
        &state.pool,
        Some(AuditTarget::EnrollmentToken(enrolled.token_id)),
        AuditEvent::UseEnrollmentToken {
            hostname: hostname.as_str().to_owned(),
            domain: request.domain.clone(),
        },
    )
    .await;
    tracing::info!(hostname = %hostname, "agent enrolled");
    Ok(agent_token)
}

/// Answers an enrollment request. The connection ends after this: the agent
/// reconnects with its new token and a `Hello`.
pub(super) async fn handle_enroll<Si>(ws_sink: &mut Si, state: &AppState, request: EnrollRequest)
where
    Si: Sink<Message> + Unpin,
    Si::Error: std::fmt::Display,
{
    let answer = match validate(&request) {
        Ok(hostname) => match enroll(state, hostname, &request).await {
            Ok(token) => ServerToAgent::Enrolled { token },
            Err(refusal) => {
                tracing::warn!(hostname = %hostname, "enrollment refused");
                ServerToAgent::EnrollRefused {
                    reason: refusal.reason(),
                }
            }
        },
        Err(refusal) => {
            // The hostname may be what is wrong, so it is left out.
            let reason = refusal.reason();
            tracing::warn!(reason = %reason, "enrollment refused for its hostname or domain");
            ServerToAgent::EnrollRefused { reason }
        }
    };
    send(ws_sink, &answer).await;
}

#[cfg(test)]
mod tests {
    use futures_util::sink;

    use super::*;

    fn request(hostname: &str, domain: Option<&str>) -> EnrollRequest {
        EnrollRequest {
            hostname: hostname.to_owned(),
            domain: domain.map(str::to_owned),
            enrollment_token: "enr_unused".to_owned(),
        }
    }

    #[test]
    fn an_ordinary_hostname_and_domain_are_accepted() {
        assert!(validate(&request("web-01", Some("lab.example.com"))).is_ok());
        assert!(validate(&request("web-01", None)).is_ok());
    }

    #[test]
    fn a_blank_or_oversized_hostname_or_domain_is_turned_down_with_a_reason() {
        let too_long = "h".repeat(300);

        for bad in [
            request("", None),
            request(&too_long, None),
            request("web-01", Some(&too_long)),
        ] {
            let reason = validate(&bad).err().map(Refusal::reason);
            assert!(reason.is_some_and(|reason| !reason.is_empty()));
        }
    }

    #[test]
    fn a_hostname_that_could_forge_log_lines_is_turned_down_without_repeating_it() {
        for bad in [
            "forged-host\nfake line",
            "ansi-host\u{1b}[2J",
            "rtl-host\u{202e}",
        ] {
            let reason = validate(&request(bad, None)).err().map(Refusal::reason);
            assert!(
                reason
                    .as_deref()
                    .is_some_and(|reason| !reason.contains("-host")),
                "{reason:?}"
            );
        }
    }

    #[test]
    fn a_domain_that_could_forge_log_lines_is_turned_down() {
        let refused = ["lab\nfake line", "lab\u{1b}[2J", "lab\u{202e}"].map(|domain| {
            validate(&request("web-01", Some(domain)))
                .err()
                .map(Refusal::reason)
        });
        assert_eq!(
            refused,
            [(); 3].map(|()| Some(FORBIDDEN_DOMAIN_REASON.to_owned()))
        );
    }

    #[test]
    fn a_refused_token_gets_the_same_words_whatever_the_cause() {
        assert_eq!(Refusal::Token.reason(), ENROLLMENT_REFUSED);
        assert_eq!(
            Refusal::Other("enrollment failed").reason(),
            "enrollment failed"
        );
    }

    #[tokio::test]
    async fn an_answer_that_cannot_be_sent_is_only_logged() {
        let mut broken = Box::pin(sink::unfold((), |(), _message: Message| async {
            Err::<(), String>("connection gone".to_owned())
        }));

        let ((), logs) = crate::test_support::formatted_logs_while(send(
            &mut broken,
            &ServerToAgent::EnrollRefused {
                reason: "no".to_owned(),
            },
        ))
        .await;

        assert!(logs.contains("ws send failed"), "{logs}");
    }
}
