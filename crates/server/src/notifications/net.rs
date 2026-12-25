// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{net::SocketAddr, time::Duration};

pub use self::http_error::HttpError;
pub(crate) use self::{
    http_error::{loggable_host, redact_url_parts},
    ip::Reach,
};
use super::NotificationError;

mod http_error;
mod ip;

/// The URL schemes callers care about telling apart, parsed at this one boundary rather
/// than matched as raw strings everywhere a scheme needs checking (e.g. outbound webhook
/// URL validation here, and the `public_url` system setting in `api::system`).
pub(crate) enum Scheme {
    Http,
    Https,
    Other(String),
}

impl From<&str> for Scheme {
    fn from(s: &str) -> Self {
        match s {
            "http" => Self::Http,
            "https" => Self::Https,
            other => Self::Other(other.to_owned()),
        }
    }
}

/// How long an outbound notification request (webhook POST, web push, messaging service) may take:
/// `connect` bounds opening the TCP (and TLS) connection, `request` the whole exchange from
/// connect to the last byte of the answer. Without them, an endpoint that accepts the connection
/// and never answers would hold its delivery task, and the channel's test request, forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HttpTimeouts {
    /// The longest opening the connection may take.
    pub connect: Duration,
    /// The longest the whole request may take, from connecting to the last byte of the answer.
    pub request: Duration,
}

impl HttpTimeouts {
    /// The limits every real delivery uses. Tests pass shorter ones.
    pub const DEFAULT: Self = Self {
        connect: Duration::from_secs(5),
        request: Duration::from_secs(15),
    };
}

/// Where one outbound notification request goes: a URL [`validate_outbound_url`] checked,
/// the addresses it resolved to, and how long the request may take.
#[derive(Debug, Clone, Copy)]
pub struct Destination<'a> {
    /// The checked URL.
    pub url: &'a reqwest::Url,
    /// The addresses the URL's host resolved to; the only ones connected to.
    pub addrs: &'a [SocketAddr],
    /// How long the request may take.
    pub timeouts: HttpTimeouts,
}

/// Builds the HTTP client for one outbound notification request to `host`: it connects
/// only to `addrs` (the addresses [`validate_outbound_url`] checked), follows no redirect
/// (which could lead to an unchecked address) and gives up after `timeouts`.
///
/// # Errors
///
/// Returns the [`reqwest::Error`] if the client cannot be built.
pub(crate) fn pinned_client(
    host: &str,
    addrs: &[SocketAddr],
    timeouts: HttpTimeouts,
) -> reqwest::Result<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .resolve_to_addrs(host, addrs)
        .connect_timeout(timeouts.connect)
        .timeout(timeouts.request)
        .build()
}

/// Checks that `url` is `http(s)` and resolves to public addresses only, and returns it with
/// those addresses.
pub(crate) async fn validate_outbound_url(
    url: &str,
) -> Result<(reqwest::Url, Vec<SocketAddr>), NotificationError> {
    validate_url_within(url, Reach::Public).await
}

/// [`validate_outbound_url`] for a request that may go to every address in `reach`.
pub(crate) async fn validate_url_within(
    url: &str,
    reach: Reach,
) -> Result<(reqwest::Url, Vec<SocketAddr>), NotificationError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| NotificationError::Config(format!("invalid URL: {e}")))?;

    match Scheme::from(parsed.scheme()) {
        Scheme::Http | Scheme::Https => {}
        Scheme::Other(scheme) => {
            return Err(NotificationError::Config(format!(
                "URL scheme '{scheme}' is not allowed; use http or https"
            )));
        }
    }

    let host = parsed
        .host_str()
        .ok_or_else(|| NotificationError::Config("URL has no host".to_string()))?;

    let addrs: Vec<SocketAddr> = tokio::net::lookup_host(format!("{host}:443"))
        .await
        .map_err(|e| NotificationError::Config(format!("failed to resolve host '{host}': {e}")))?
        .collect();

    for addr in &addrs {
        if !reach.allows(addr.ip()) {
            return Err(NotificationError::Config(format!(
                "URL resolves to a private/reserved address ({}) which is not allowed",
                addr.ip()
            )));
        }
    }

    Ok((parsed, addrs))
}

#[cfg(test)]
pub(super) mod tests {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    use super::{ip::is_private_ip, *};

    /// Timeouts short enough that a test waiting on one stays fast.
    pub(in crate::notifications) const SHORT_TIMEOUTS: HttpTimeouts = HttpTimeouts {
        connect: Duration::from_millis(500),
        request: Duration::from_millis(500),
    };

    /// The longest a test lets a request bounded by [`SHORT_TIMEOUTS`] take before calling
    /// it hung: well past the timeout, far short of a real one.
    pub(in crate::notifications) const HUNG_AFTER: Duration = Duration::from_secs(5);

    /// A local endpoint that takes every connection but never answers, like a stalled
    /// webhook receiver or push service. Nothing ever accepts on the listener: the kernel
    /// completes each handshake from its backlog and holds what the client sends. The
    /// listener is leaked so the endpoint stays up for the rest of the test.
    pub(in crate::notifications) async fn silent_endpoint() -> SocketAddr {
        let listener: &'static tokio::net::TcpListener = Box::leak(Box::new(
            tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap(),
        ));
        listener.local_addr().unwrap()
    }

    /// A client to an endpoint that never answers gives up after its request timeout
    /// instead of waiting forever.
    #[tokio::test]
    async fn a_request_to_an_endpoint_that_never_answers_times_out() {
        let addr = silent_endpoint().await;
        let client = pinned_client("hook.test", &[addr], SHORT_TIMEOUTS).unwrap();

        let result = tokio::time::timeout(
            HUNG_AFTER,
            client
                .post(format!("http://hook.test:{}/", addr.port()))
                .send(),
        )
        .await
        .expect("the request must give up on its own");

        assert!(result.is_err_and(|e| e.is_timeout()));
    }

    #[test]
    fn real_deliveries_connect_within_5s_and_finish_within_15s() {
        assert_eq!(HttpTimeouts::DEFAULT.connect, Duration::from_secs(5));
        assert_eq!(HttpTimeouts::DEFAULT.request, Duration::from_secs(15));
    }

    #[test]
    fn scheme_accepts_http_and_https() {
        assert!(matches!(Scheme::from("http"), Scheme::Http));
        assert!(matches!(Scheme::from("https"), Scheme::Https));
    }

    #[test]
    fn scheme_treats_everything_else_as_other() {
        assert!(matches!(Scheme::from("ftp"), Scheme::Other(s) if s == "ftp"));
        assert!(matches!(Scheme::from("file"), Scheme::Other(s) if s == "file"));
    }

    #[test]
    fn is_private_ip_rejects_loopback() {
        assert!(is_private_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_private_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }

    #[test]
    fn is_private_ip_rejects_private_ranges() {
        assert!(is_private_ip("10.0.0.1".parse().unwrap()));
        assert!(is_private_ip("172.16.0.1".parse().unwrap()));
        assert!(is_private_ip("192.168.1.1".parse().unwrap()));
    }

    #[test]
    fn is_private_ip_rejects_link_local() {
        assert!(is_private_ip("169.254.169.254".parse().unwrap()));
    }

    #[test]
    fn is_private_ip_rejects_unique_local_v6() {
        assert!(is_private_ip("fc00::1".parse().unwrap()));
        assert!(is_private_ip("fd12:3456::1".parse().unwrap()));
    }

    #[test]
    fn is_private_ip_rejects_link_local_v6() {
        assert!(is_private_ip("fe80::1".parse().unwrap()));
    }

    #[test]
    fn is_private_ip_rejects_ipv4_mapped() {
        // ::ffff:169.254.169.254 -- should be caught by the IPv4 rules
        let mapped: IpAddr = "::ffff:169.254.169.254".parse().unwrap();
        assert!(is_private_ip(mapped));
    }

    #[test]
    fn is_private_ip_allows_public() {
        assert!(!is_private_ip("1.1.1.1".parse().unwrap()));
        assert!(!is_private_ip("8.8.8.8".parse().unwrap()));
    }

    #[test]
    fn is_private_ip_allows_public_v6() {
        assert!(!is_private_ip("2001:db8::1".parse().unwrap()));
        assert!(!is_private_ip("2606:4700::1".parse().unwrap()));
    }

    #[tokio::test]
    async fn validate_rejects_non_http_scheme() {
        let result = validate_outbound_url("file:///etc/passwd").await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("not allowed"));
    }

    #[tokio::test]
    async fn validate_rejects_invalid_url() {
        let result = validate_outbound_url("not-a-url").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn validate_rejects_loopback_ip() {
        let result = validate_outbound_url("http://127.0.0.1/hook").await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("private/reserved"));
    }

    #[tokio::test]
    async fn validate_rejects_metadata_endpoint_behind_nat64() {
        let result = validate_outbound_url("http://[64:ff9b::a9fe:a9fe]/latest/meta-data/").await;
        assert!(result.unwrap_err().to_string().contains("private/reserved"));
    }

    #[tokio::test]
    async fn validate_accepts_a_private_network_only_within_reach() {
        let url = "http://192.168.1.20:8080/";
        let refused = validate_outbound_url(url).await.unwrap_err();
        assert!(refused.to_string().contains("private/reserved"));

        let (parsed, addrs) = validate_url_within(url, Reach::PrivateNetworks)
            .await
            .unwrap();
        assert_eq!(parsed.as_str(), url);
        let ips: Vec<IpAddr> = addrs.iter().map(SocketAddr::ip).collect();
        assert_eq!(ips, ["192.168.1.20".parse::<IpAddr>().unwrap()]);
    }

    #[tokio::test]
    async fn validate_rejects_metadata_endpoint() {
        let result = validate_outbound_url("http://169.254.169.254/latest/meta-data/").await;
        assert!(result.is_err());
    }
}
