// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Requests to the provider: only to addresses outbound requests may reach, without following
//! redirects, and bounded in time and size.

use reqwest::{RequestBuilder, Url, header};
use serde::de::DeserializeOwned;

use super::{Endpoint, OidcError};
use crate::{
    notifications::net::{HttpError, HttpTimeouts, Scheme, pinned_client, validate_endpoint_url},
    private_endpoints::PrivateEndpoints,
};

/// Which addresses a provider may be at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutboundPolicy {
    /// HTTPS at a public address, the rules webhooks follow plus encryption, or on a private
    /// network if the operator allows that.
    Https(PrivateEndpoints),
    /// Plain HTTP to this machine, for a provider the tests run. It does not exist in a real
    /// build, so nothing can switch it on.
    #[cfg(test)]
    Loopback,
}

/// How much a request to the provider may cost.
#[derive(Debug, Clone, Copy)]
pub(super) struct RequestLimits {
    pub timeouts: HttpTimeouts,
    /// The longest answer read, in bytes.
    pub max_body: usize,
}

impl RequestLimits {
    pub const DEFAULT: Self = Self {
        timeouts: HttpTimeouts::DEFAULT,
        max_body: 512 * 1024,
    };
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Fetcher {
    pub policy: OutboundPolicy,
    pub limits: RequestLimits,
}

impl Fetcher {
    /// `url` parsed, if its scheme is one the provider may use.
    pub fn parse_url(self, url: &str) -> Result<Url, OidcError> {
        let url =
            Url::parse(url).map_err(|e| OidcError::BlockedUrl(format!("invalid URL: {e}")))?;
        let scheme = Scheme::from(url.scheme());
        let allowed = match self.policy {
            OutboundPolicy::Https(_) => matches!(scheme, Scheme::Https),
            #[cfg(test)]
            OutboundPolicy::Loopback => matches!(scheme, Scheme::Http),
        };
        if !allowed {
            return Err(OidcError::BlockedUrl("it must use https".to_owned()));
        }
        Ok(url)
    }

    /// Sends the request `build` makes to `url` and reads the JSON it answers with.
    pub async fn json<T: DeserializeOwned>(
        self,
        endpoint: Endpoint,
        url: &str,
        build: impl FnOnce(reqwest::Client, Url) -> RequestBuilder,
    ) -> Result<T, OidcError> {
        let url = self.parse_url(url)?;
        let addrs = match self.policy {
            OutboundPolicy::Https(private) => {
                validate_endpoint_url(url.as_str(), private)
                    .await
                    .map_err(|e| OidcError::BlockedUrl(e.to_string()))?
                    .1
            }
            #[cfg(test)]
            OutboundPolicy::Loopback => url.socket_addrs(|| None).unwrap_or_default(),
        };
        let host = url.host_str().unwrap_or_default().to_owned();
        let client = pinned_client(&host, &addrs, self.limits.timeouts).map_err(HttpError::from)?;
        let mut response = build(client, url)
            .header(header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(HttpError::from)?;
        let status = response.status();
        if !status.is_success() {
            return Err(OidcError::Status {
                endpoint,
                status: status.as_u16(),
            });
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(HttpError::from)? {
            if body.len().saturating_add(chunk.len()) > self.limits.max_body {
                return Err(OidcError::TooLarge(endpoint));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|_| OidcError::Malformed(endpoint))
    }
}
