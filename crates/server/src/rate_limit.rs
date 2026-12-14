// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    collections::HashMap,
    hash::Hash,
    net::IpAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{ConnectInfo, FromRequestParts, Request},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio::sync::Mutex;

use crate::client_ip::ClientIpResolver;

/// Generic sliding-window rate limiter keyed by `K`.
#[derive(Clone)]
struct SlidingWindowRateLimiter<K> {
    state: Arc<Mutex<SlidingWindowState<K>>>,
    max_requests: u32,
    window: Duration,
}

struct SlidingWindowState<K> {
    requests: HashMap<K, Vec<Instant>>,
    last_cleanup: Instant,
}

impl<K: Hash + Eq + Clone> SlidingWindowRateLimiter<K> {
    /// Create a new sliding-window rate limiter.
    #[must_use]
    fn new(max_requests: u32, window: Duration) -> Self {
        Self {
            state: Arc::new(Mutex::new(SlidingWindowState {
                requests: HashMap::new(),
                last_cleanup: Instant::now(),
            })),
            max_requests,
            window,
        }
    }

    async fn check(&self, key: K) -> bool {
        self.admit(key, Admission::Record).await
    }

    /// Whether `key` has room left in its window, without using any of it.
    async fn has_room(&self, key: K) -> bool {
        self.admit(key, Admission::Peek).await
    }

    async fn admit(&self, key: K, admission: Admission) -> bool {
        let now = Instant::now();
        let mut state = self.state.lock().await;

        if now.duration_since(state.last_cleanup) > self.window.saturating_mul(2) {
            state.requests.retain(|_, timestamps| {
                timestamps
                    .iter()
                    .any(|t| now.duration_since(*t) < self.window)
            });
            state.last_cleanup = now;
        }

        let timestamps = state.requests.entry(key).or_default();
        timestamps.retain(|t| now.duration_since(*t) < self.window);

        if u32::try_from(timestamps.len()).unwrap_or(u32::MAX) >= self.max_requests {
            return false;
        }

        if admission == Admission::Record {
            timestamps.push(now);
        }
        true
    }
}

/// Whether an admitted request uses up room in its window.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Admission {
    /// Counts the request.
    Record,
    /// Only asks whether there is room.
    Peek,
}

/// IP-based rate limiter with a sliding window per IP address.
#[derive(Clone)]
pub struct IpRateLimiter {
    inner: SlidingWindowRateLimiter<IpAddr>,
}

impl IpRateLimiter {
    /// Create a new IP rate limiter.
    #[must_use]
    pub fn new(max_requests: u32, window: Duration) -> Self {
        Self {
            inner: SlidingWindowRateLimiter::new(max_requests, window),
        }
    }

    /// Check whether a request from `ip` is allowed.
    pub(crate) async fn check(&self, ip: IpAddr) -> bool {
        self.inner.check(ip).await
    }
}

/// Counts failures per IP address in a sliding window, and refuses an
/// address further attempts once it has failed too often - unlike
/// [`IpRateLimiter`], attempts that succeed cost nothing.
#[derive(Clone)]
pub struct IpFailureLimiter {
    inner: SlidingWindowRateLimiter<IpAddr>,
}

impl IpFailureLimiter {
    /// Allows `max_failures` failures per IP address in each `window`.
    #[must_use]
    pub fn new(max_failures: u32, window: Duration) -> Self {
        Self {
            inner: SlidingWindowRateLimiter::new(max_failures, window),
        }
    }

    /// Whether `ip` may make another attempt.
    pub(crate) async fn allows(&self, ip: IpAddr) -> bool {
        self.inner.has_room(ip).await
    }

    /// Counts a failed attempt from `ip`.
    pub(crate) async fn record_failure(&self, ip: IpAddr) {
        // A full window refuses the next attempt either way, so whether this
        // one still fitted does not matter.
        let _counted = self.inner.check(ip).await;
    }
}

/// State for the IP rate limit middleware.
#[derive(Clone)]
pub struct IpRateLimitMiddlewareState {
    /// The IP rate limiter.
    pub limiter: IpRateLimiter,
    /// Client IP resolver used to extract the real client IP.
    pub resolver: ClientIpResolver,
}

/// Middleware that rate-limits requests per IP address.
pub async fn ip_rate_limit_middleware(
    axum::extract::State(state): axum::extract::State<IpRateLimitMiddlewareState>,
    req: Request,
    next: Next,
) -> Response {
    let peer_ip = req
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map_or(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), |ci| ci.0.ip());

    let ip = state.resolver.resolve(peer_ip, req.headers());
    if state.limiter.check(ip).await {
        next.run(req).await
    } else {
        (
            StatusCode::TOO_MANY_REQUESTS,
            "too many requests, please try again later",
        )
            .into_response()
    }
}

/// Per-user sliding-window rate limiter for mutating / expensive endpoints.
#[derive(Clone)]
pub struct UserRateLimiter {
    inner: SlidingWindowRateLimiter<i64>,
}

impl UserRateLimiter {
    /// Create a new user rate limiter.
    #[must_use]
    pub fn new(max_requests: u32, window: Duration) -> Self {
        Self {
            inner: SlidingWindowRateLimiter::new(max_requests, window),
        }
    }

    /// Check whether a request from `user_id` is allowed.
    pub(crate) async fn check(&self, user_id: i64) -> bool {
        self.inner.check(user_id).await
    }
}

/// Wraps the auth extractor to populate request extensions with the
/// authenticated user so the handler's own extractor can reuse it,
/// and to apply per-user rate limiting to mutating requests.
pub async fn auth_tracking_middleware(
    axum::extract::State(state): axum::extract::State<crate::AppState>,
    req: Request,
    next: Next,
) -> Response {
    // Extract AuthUser and stash it in request extensions so the handler's
    // own `AuthUser` extractor can reuse it instead of doing a second DB
    // round trip.
    let (mut parts, body) = req.into_parts();
    let auth_user = crate::api::auth::AuthUser::from_request_parts(&mut parts, &state)
        .await
        .ok();
    if let Some(ref user) = auth_user {
        parts.extensions.insert(user.clone());
    }
    let req = Request::from_parts(parts, body);

    // Only rate-limit mutating requests (POST, PUT, PATCH, DELETE).
    // Reads (GET, HEAD, OPTIONS) are not throttled so E2E test suites
    // and UI polling are not blocked.
    let is_mutating = matches!(
        req.method(),
        &axum::http::Method::POST
            | &axum::http::Method::PUT
            | &axum::http::Method::PATCH
            | &axum::http::Method::DELETE
    );

    if let Some(user) = auth_user
        && is_mutating
    {
        let user_id = user.user_id;
        if state.user_rate_limiter.check(user_id).await {
            next.run(req).await
        } else {
            (
                StatusCode::TOO_MANY_REQUESTS,
                "too many requests, please try again later",
            )
                .into_response()
        }
    } else {
        next.run(req).await
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[tokio::test]
    async fn ip_rate_limiter_accepts_first_request() {
        let limiter = IpRateLimiter::new(5, Duration::from_mins(1));
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        assert!(limiter.check(ip).await);
    }

    #[tokio::test]
    async fn ip_rate_limiter_rejects_excess_requests() {
        let limiter = IpRateLimiter::new(2, Duration::from_mins(1));
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        assert!(limiter.check(ip).await);
        assert!(limiter.check(ip).await);
        assert!(!limiter.check(ip).await);
    }

    #[tokio::test]
    async fn ip_rate_limiter_allows_different_ips() {
        let limiter = IpRateLimiter::new(2, Duration::from_mins(1));
        let ip1 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        let ip2 = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
        assert!(limiter.check(ip1).await);
        assert!(limiter.check(ip1).await);
        assert!(limiter.check(ip2).await);
        assert!(!limiter.check(ip1).await);
    }

    #[tokio::test]
    async fn a_failure_limiter_refuses_an_ip_only_after_its_failures() {
        let limiter = IpFailureLimiter::new(2, Duration::from_mins(1));
        let ip = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 3));
        let other = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 4));
        // Asking does not count as a failure.
        assert!(limiter.allows(ip).await);
        assert!(limiter.allows(ip).await);
        limiter.record_failure(ip).await;
        assert!(limiter.allows(ip).await);
        limiter.record_failure(ip).await;
        assert!(!limiter.allows(ip).await);
        limiter.record_failure(ip).await;
        assert!(!limiter.allows(ip).await);
        assert!(limiter.allows(other).await);
    }

    #[tokio::test]
    async fn user_rate_limiter_accepts_first_request() {
        let limiter = UserRateLimiter::new(5, Duration::from_mins(1));
        assert!(limiter.check(42).await);
    }

    #[tokio::test]
    async fn user_rate_limiter_rejects_excess_requests() {
        let limiter = UserRateLimiter::new(2, Duration::from_mins(1));
        assert!(limiter.check(1).await);
        assert!(limiter.check(1).await);
        assert!(!limiter.check(1).await);
    }

    #[tokio::test]
    async fn user_rate_limiter_allows_different_users() {
        let limiter = UserRateLimiter::new(2, Duration::from_mins(1));
        assert!(limiter.check(10).await);
        assert!(limiter.check(10).await);
        assert!(limiter.check(20).await);
        assert!(!limiter.check(10).await);
    }
}
