// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Fetching a build and its signature from the server. Nothing fetched is
//! trusted until its signature has been checked; this only bounds how much
//! the server can make the agent hold in memory.

use std::future::Future;

/// Why a download failed.
#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("could not fetch {url}: {source}")]
    Request { url: String, source: reqwest::Error },
    #[error("{url} answered with status {status}")]
    Status {
        url: String,
        status: reqwest::StatusCode,
    },
    #[error("{url} is larger than {limit} bytes")]
    TooLarge { url: String, limit: u64 },
}

/// Where builds come from: the server, or a test's double.
pub trait BuildSource {
    /// The body at `path` (with its query) on the server, of at most
    /// `limit` bytes.
    fn fetch(&self, path: &str, limit: u64)
    -> impl Future<Output = Result<Vec<u8>, DownloadError>>;
}

/// The server's HTTP(S) base URL, from the URL the agent connects to.
pub fn http_base(server_url: &str) -> String {
    let url = server_url.trim_end_matches('/');
    if let Some(rest) = url.strip_prefix("wss://") {
        return format!("https://{rest}");
    }
    if let Some(rest) = url.strip_prefix("ws://") {
        return format!("http://{rest}");
    }
    if url.starts_with("https://") || url.starts_with("http://") {
        return url.to_owned();
    }
    format!("http://{url}")
}

/// The server, over HTTP(S).
pub struct HttpSource {
    client: reqwest::Client,
    base: String,
}

impl HttpSource {
    pub fn new(server_url: &str) -> Self {
        Self {
            client: reqwest::Client::new(),
            base: http_base(server_url),
        }
    }
}

impl BuildSource for HttpSource {
    async fn fetch(&self, path: &str, limit: u64) -> Result<Vec<u8>, DownloadError> {
        let url = format!("{}{path}", self.base);
        let request_error = |source| DownloadError::Request {
            url: url.clone(),
            source,
        };
        let too_large = || DownloadError::TooLarge {
            url: url.clone(),
            limit,
        };
        let mut response = self.client.get(&url).send().await.map_err(request_error)?;
        let status = response.status();
        if !status.is_success() {
            return Err(DownloadError::Status { url, status });
        }
        if response.content_length().is_some_and(|len| len > limit) {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(request_error)? {
            let total = u64::try_from(body.len().saturating_add(chunk.len())).unwrap_or(u64::MAX);
            if total > limit {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// The build for this agent's system and architecture, and its signature.
pub async fn fetch_build(
    source: &impl BuildSource,
    arch: &str,
) -> Result<(Vec<u8>, Vec<u8>), DownloadError> {
    let query = format!("?os={}&arch={arch}", std::env::consts::OS);
    let build = source
        .fetch(&format!("/download/agent{query}"), super::MAX_BUILD_BYTES)
        .await?;
    let signature = source
        .fetch(
            &format!("/download/agent.minisig{query}"),
            super::MAX_SIGNATURE_BYTES,
        )
        .await?;
    Ok((build, signature))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_websocket_url_becomes_the_http_base() {
        assert_eq!(http_base("wss://backup.example/"), "https://backup.example");
        assert_eq!(
            http_base("ws://backup.example:8080"),
            "http://backup.example:8080"
        );
        assert_eq!(
            http_base("https://backup.example/base/"),
            "https://backup.example/base"
        );
        assert_eq!(http_base("http://backup.example"), "http://backup.example");
        assert_eq!(http_base("backup.example"), "http://backup.example");
    }

    #[tokio::test]
    async fn a_body_over_the_limit_is_refused_while_it_streams() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _read = socket.read(&mut request).await.unwrap();
            // Chunked, so the length is not known up front.
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n8\r\n01234567\r\n8\r\n\
                      01234567\r\n0\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let source = HttpSource::new(&format!("ws://{addr}"));

        let fetched = source.fetch("/download/agent", 10).await;

        assert!(
            matches!(fetched, Err(DownloadError::TooLarge { limit: 10, .. })),
            "{fetched:?}"
        );
    }

    /// A server that answers one request with `response`, at the returned
    /// WebSocket URL.
    async fn answering_once(response: &'static [u8]) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _read = socket.read(&mut request).await.unwrap();
            socket.write_all(response).await.unwrap();
        });
        format!("ws://{addr}")
    }

    #[tokio::test]
    async fn a_body_within_the_limit_is_fetched_whole() {
        let url = answering_once(
            b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\nconnection: close\r\n\r\nbuild",
        )
        .await;

        let fetched = HttpSource::new(&url).fetch("/download/agent", 10).await;

        assert_eq!(fetched.unwrap(), b"build");
    }

    #[tokio::test]
    async fn a_body_announced_over_the_limit_is_not_read() {
        let url = answering_once(
            b"HTTP/1.1 200 OK\r\ncontent-length: 11\r\nconnection: close\r\n\r\n0123456789a",
        )
        .await;

        let fetched = HttpSource::new(&url).fetch("/download/agent", 10).await;

        assert!(
            matches!(fetched, Err(DownloadError::TooLarge { limit: 10, .. })),
            "{fetched:?}"
        );
    }

    #[tokio::test]
    async fn an_error_status_is_a_failed_download() {
        let url = answering_once(
            b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
        )
        .await;

        let fetched = HttpSource::new(&url).fetch("/download/agent", 10).await;

        assert!(
            matches!(
                &fetched,
                Err(DownloadError::Status { url, status })
                    if url.ends_with("/download/agent") && status.as_u16() == 404
            ),
            "{fetched:?}"
        );
    }

    #[tokio::test]
    async fn an_unreachable_server_is_a_failed_download() {
        // Bound, then closed, so nothing listens on the port.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let fetched = HttpSource::new(&format!("ws://{addr}"))
            .fetch("/download/agent", 10)
            .await;

        assert!(
            matches!(
                &fetched,
                Err(DownloadError::Request { url, .. }) if url.contains(&addr.to_string())
            ),
            "{fetched:?}"
        );
    }
}
