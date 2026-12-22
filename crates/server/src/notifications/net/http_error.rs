// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! What may be said about the URL of an outbound notification request.
//!
//! The URL of a webhook or a push subscription is a credential: whoever knows its path and
//! query can post to it. Errors end up in the server log and the delivery history, so only
//! the host may appear there.

/// Stands in for a secret part of a URL.
const REDACTED: &str = "[REDACTED]";

/// The shortest path segment or query part taken for a secret. Shorter ones are words such
/// as `send` or `v2`, and replacing those would garble an answer without hiding anything.
const MIN_SECRET_LEN: usize = 8;

/// Why an outbound notification request failed: the host it went to and the whole chain of
/// causes, but never the rest of its URL.
///
/// A [`reqwest::Error`] prints the full URL in both its `Display` and its `Debug` output, so
/// this keeps only the text, taken after the URL was removed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{description}")]
pub struct HttpError {
    description: String,
    timed_out: bool,
}

impl HttpError {
    /// Whether the request was given up because it, or its connection, took too long.
    #[must_use]
    pub const fn is_timeout(&self) -> bool {
        self.timed_out
    }
}

impl From<reqwest::Error> for HttpError {
    fn from(error: reqwest::Error) -> Self {
        let timed_out = error.is_timeout();
        let target = error
            .url()
            .and_then(reqwest::Url::host_str)
            .map_or_else(String::new, |host| format!(" to {host}"));
        let error = error.without_url();
        // reqwest's own text only says the request could not be sent; the reason (refused,
        // timed out, a TLS failure, ...) sits further down the chain.
        let causes: Vec<String> =
            std::iter::successors(Some(&error as &dyn std::error::Error), |e| e.source())
                .map(ToString::to_string)
                .collect();
        Self {
            description: format!("request{target} failed: {}", causes.join(" -> ")),
            timed_out,
        }
    }
}

/// The host of `url`, the only part of a webhook URL or push endpoint that may be logged.
pub(crate) fn loggable_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "unknown host".to_owned())
}

/// `text`, a server's answer to a request to `url`, without the secret parts of `url` it may
/// quote: error pages commonly name the path that was asked for.
pub(crate) fn redact_url_parts(text: &str, url: &reqwest::Url) -> String {
    let query = url.query().unwrap_or_default().split(['&', '=']);
    let mut secrets: Vec<&str> = url
        .path()
        .split('/')
        .chain(query)
        .filter(|part| part.len() >= MIN_SECRET_LEN)
        .collect();
    // Longest first, so that a part contained in another cannot leave the rest of it behind.
    secrets.sort_unstable_by_key(|part| std::cmp::Reverse(part.len()));
    secrets.into_iter().fold(text.to_owned(), |text, secret| {
        text.replace(secret, REDACTED)
    })
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::*;
    use crate::notifications::{
        NotificationError,
        net::{
            pinned_client,
            tests::{SHORT_TIMEOUTS, silent_endpoint},
        },
        web_push::tests::push_service,
    };

    /// A URL on `addr` with a marker everywhere but in the host.
    fn secret_url(scheme: &str, addr: SocketAddr) -> String {
        format!(
            "{scheme}://user-MARKER:pass-MARKER@127.0.0.1:{}/hook-MARKER?key=MARKER#MARKER",
            addr.port()
        )
    }

    /// Asserts that `error` names the host and `cause`, and that no way of printing it, or
    /// anything it says caused it, shows the rest of the URL.
    fn assert_only_the_host_shows(error: reqwest::Error, cause: &str) {
        assert!(
            error.to_string().contains("MARKER") && format!("{error:?}").contains("MARKER"),
            "the HTTP client's own error must carry the URL for this test to prove anything"
        );
        let error = NotificationError::from(error);
        let causes: Vec<String> =
            std::iter::successors(Some(&error as &dyn std::error::Error), |e| e.source())
                .map(|e| format!("{e} {e:?} {e:#?}"))
                .collect();
        let printed = causes.join("\n");
        assert!(!printed.contains("MARKER"), "{printed}");
        let message = error.to_string();
        assert!(
            message.starts_with("http error: request to 127.0.0.1 failed: "),
            "{message}"
        );
        assert!(message.contains(cause), "{message}");
    }

    /// The error of posting to the [`secret_url`] on `addr`.
    async fn failure(scheme: &str, addr: SocketAddr) -> reqwest::Error {
        pinned_client("127.0.0.1", &[addr], SHORT_TIMEOUTS)
            .unwrap()
            .post(secret_url(scheme, addr))
            .send()
            .await
            .unwrap_err()
    }

    #[tokio::test]
    async fn a_refused_connection_is_reported_without_the_url() {
        let closed = SocketAddr::from(([127, 0, 0, 1], 1));
        assert_only_the_host_shows(failure("http", closed).await, "Connection refused");
    }

    #[tokio::test]
    async fn a_timeout_is_reported_without_the_url_and_still_known_as_one() {
        let error = failure("http", silent_endpoint().await).await;
        assert!(HttpError::from(failure("http", silent_endpoint().await).await).is_timeout());
        assert_only_the_host_shows(error, "timed out");
    }

    #[tokio::test]
    async fn a_failed_tls_handshake_is_reported_without_the_url() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { drop(listener.accept().await.unwrap()) });

        let error = failure("https", addr).await;

        server.await.unwrap();
        assert!(!HttpError::from(failure("http", addr).await).is_timeout());
        assert_only_the_host_shows(error, "client error (Connect)");
    }

    /// Notification requests follow no redirect, but a client that does reports the URL it
    /// was sent on to, which is just as secret.
    #[tokio::test]
    async fn a_redirect_error_is_reported_without_the_url() {
        let (addr, server) = push_service(&[(
            "hook-MARKER?key=MARKER",
            "307 Temporary Redirect\r\nLocation: /next-MARKER?key=MARKER",
            "",
        )])
        .await;
        let error = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::limited(0))
            .build()
            .unwrap()
            .post(secret_url("http", addr))
            .send()
            .await
            .unwrap_err();

        server.await.unwrap();
        assert!(error.is_redirect(), "{error:?}");
        assert_only_the_host_shows(error, "too many redirects");
    }

    #[tokio::test]
    async fn an_error_without_a_url_names_no_host() {
        let error = reqwest::Client::new()
            .get("not a url")
            .send()
            .await
            .unwrap_err();
        let message = HttpError::from(error.without_url()).to_string();
        assert!(message.starts_with("request failed: "), "{message}");
    }

    #[test]
    fn only_the_host_of_a_url_is_loggable() {
        assert_eq!(
            loggable_host("https://user:pass@push.example.com:8443/send/MARKER?k=MARKER"),
            "push.example.com"
        );
        assert_eq!(loggable_host("not a url: MARKER"), "unknown host");
    }

    #[test]
    fn an_answer_quoting_the_url_loses_its_secret_parts() {
        let url =
            reqwest::Url::parse("https://p.example/send/token-one/token-one-more?auth=query-token")
                .unwrap();
        assert_eq!(
            redact_url_parts(
                "cannot send to /send/token-one/token-one-more?auth=query-token",
                &url
            ),
            "cannot send to /send/[REDACTED]/[REDACTED]?auth=[REDACTED]"
        );
        assert_eq!(redact_url_parts("try later", &url), "try later");
    }
}
