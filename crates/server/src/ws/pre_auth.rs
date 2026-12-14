// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What an agent connection may cost the server before it has proved who it
//! is. Anyone holding the server's channel public key, which is not secret,
//! can complete the encrypted channel's handshake, so everything after it on
//! `/ws/agent` and `/ws/ssh-agent` is bounded until the agent's token checks
//! out: the time it has to authenticate, the size of the message it
//! authenticates with, the hostname it names, and how often one address may
//! fail.

use std::{
    fmt,
    net::{IpAddr, Ipv4Addr},
    time::Duration,
};

use shared::agent_channel::MessageLimit;

use crate::{
    AppState,
    api::{audit_trail::ClientIp, helpers::MaxLen},
    rate_limit::IpFailureLimiter,
    ws::handler::{AuthenticatedAgent, verify_agent_token},
};

/// How long an agent has to send its `Hello` once the channel is up. The
/// agent probes its borg binary (for up to 10 seconds) before sending it.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(30);

/// How long an SSH relay connection has to send its token once the channel
/// is up. The relay sends it straight away.
pub const RELAY_TOKEN_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest first message, the one an agent authenticates with, either
/// connection accepts. A `Hello` is usually a few hundred bytes, and one with
/// every free-text field at [`MAX_HELLO_DETAIL_CHARS`] stays well under
/// 32 KiB; the margin is for agents from before that cut, which send a
/// broken borg's output whole. The 64 MiB a message may hold after
/// authentication is only for an authenticated agent.
///
/// [`MAX_HELLO_DETAIL_CHARS`]: shared::protocol::MAX_HELLO_DETAIL_CHARS
pub const PRE_AUTH_MESSAGE_LIMIT: MessageLimit = MessageLimit::bytes(64 * 1024);

/// How many failed agent authentications one address may have in
/// [`AUTH_FAILURE_WINDOW`] before it is refused without being checked.
pub(crate) const AUTH_FAILURES_PER_WINDOW: u32 = 10;

/// The sliding window [`AUTH_FAILURES_PER_WINDOW`] counts over.
const AUTH_FAILURE_WINDOW: Duration = Duration::from_mins(1);

/// The limiter for failed agent authentications on both agent endpoints.
#[must_use]
pub fn agent_auth_failure_limiter() -> IpFailureLimiter {
    IpFailureLimiter::new(AUTH_FAILURES_PER_WINDOW, AUTH_FAILURE_WINDOW)
}

/// A hostname an unauthenticated agent reported, checked to be one the
/// server can look up, log and store as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentHostname<'a>(&'a str);

/// Why a reported hostname was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidHostname {
    /// The hostname is empty.
    #[error("the hostname is empty")]
    Empty,
    /// The hostname is longer than any registered one can be.
    #[error("the hostname is longer than {} characters", MaxLen::Hostname.chars())]
    TooLong,
    /// The hostname holds a control character or a line break, which could
    /// forge or split log lines.
    #[error("the hostname holds a control character or line break")]
    ForbiddenCharacter,
}

impl<'a> AgentHostname<'a> {
    /// Accepts `raw` if it is not empty, no longer than a registered
    /// hostname may be, and holds no control character and no whitespace
    /// other than a plain space.
    ///
    /// # Errors
    ///
    /// Returns the first [`InvalidHostname`] `raw` breaks.
    pub fn parse(raw: &'a str) -> Result<Self, InvalidHostname> {
        if raw.is_empty() {
            return Err(InvalidHostname::Empty);
        }
        // `nth` stops after one character past the limit instead of walking
        // a long string to its end.
        if raw.chars().nth(MaxLen::Hostname.chars()).is_some() {
            return Err(InvalidHostname::TooLong);
        }
        if raw.chars().any(is_forbidden) {
            return Err(InvalidHostname::ForbiddenCharacter);
        }
        Ok(Self(raw))
    }

    /// The hostname as reported.
    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }
}

impl fmt::Display for AgentHostname<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

fn is_forbidden(c: char) -> bool {
    c.is_control() || (c.is_whitespace() && c != ' ')
}

/// How checking an agent's token turned out.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AgentAuth {
    /// The token belongs to this agent.
    Authenticated(AuthenticatedAgent),
    /// The token matches no agent of that hostname.
    Refused,
    /// The address failed too often lately; the token was not checked.
    Throttled,
}

/// Checks `token` for `hostname`, unless `client` failed too often lately,
/// and counts a failure against `client`.
pub(crate) async fn authenticate(
    state: &AppState,
    client: ClientIp,
    hostname: AgentHostname<'_>,
    token: &str,
) -> AgentAuth {
    // Only a connection not served from a socket (in tests) has no address;
    // like the IP rate-limit middleware, count those under one key.
    let ip = client.0.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    if !state.agent_auth_failures.allows(ip).await {
        return AgentAuth::Throttled;
    }
    if let Some(agent) = verify_agent_token(&state.pool, hostname.as_str(), token).await {
        return AgentAuth::Authenticated(agent);
    }
    state.agent_auth_failures.record_failure(ip).await;
    AgentAuth::Refused
}

#[cfg(test)]
mod tests;
