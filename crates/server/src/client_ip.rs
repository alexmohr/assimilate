// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::net::{IpAddr, Ipv6Addr, SocketAddr};

use axum::http::HeaderMap;
use ipnetwork::IpNetwork;

/// Resolves the real client IP from the request, optionally walking
/// `X-Forwarded-For` right-to-left when a set of trusted proxies is configured.
///
/// When no trusted proxies are configured (the default) the header is
/// **never** honoured -- the socket peer address is always returned.
#[derive(Clone, Debug)]
pub struct ClientIpResolver {
    trusted: Vec<IpNetwork>,
}

impl Default for ClientIpResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientIpResolver {
    /// Create a resolver that trusts no upstream proxy.
    /// `X-Forwarded-For` is always ignored.
    #[must_use]
    pub fn new() -> Self {
        Self {
            trusted: Vec::new(),
        }
    }

    /// Create a resolver from a comma- or space-separated list of CIDR
    /// notations or single IP addresses.  Invalid entries are logged
    /// and silently skipped.
    #[must_use]
    pub fn from_env(env_value: Option<String>) -> Self {
        let trusted = env_value
            .into_iter()
            .flat_map(|val| {
                val.split([',', ' '])
                    .filter(|s| !s.is_empty())
                    .filter_map(|s| match s.parse::<IpNetwork>() {
                        Ok(net) => Some(net),
                        Err(e) => {
                            tracing::warn!(entry = %s, error = %e, "ignoring invalid proxy CIDR");
                            None
                        }
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        Self { trusted }
    }

    /// Resolve the real client IP.
    ///
    /// * `peer_ip` -- the socket peer address (from `ConnectInfo<SocketAddr>`).
    /// * `headers` -- the request headers (inspected for `X-Forwarded-For`).
    pub fn resolve(&self, peer_ip: IpAddr, headers: &HeaderMap) -> IpAddr {
        // No trusted proxies configured -- never trust the header.
        if self.trusted.is_empty() {
            tracing::debug!(%peer_ip, "no trusted proxies configured, returning peer IP");
            return peer_ip;
        }

        // Collect all X-Forwarded-For values from potentially multiple header
        // lines (RFC 7230-style duplicate headers) so we can log the raw value
        // even when the peer is not trusted.
        let xff_value: String = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .collect::<Vec<_>>()
            .join(",");

        // If the connecting peer is not itself a trusted proxy, do not honour
        // the X-Forwarded-For header -- this prevents external parties from
        // spoofing their IP.
        if !self.is_trusted(&peer_ip) {
            if xff_value.is_empty() {
                tracing::info!(%peer_ip, "peer IP is not a trusted proxy, returning peer IP");
            } else {
                tracing::info!(%peer_ip, %xff_value, "rejecting spoofed XFF from untrusted peer");
            }
            return peer_ip;
        }
        if xff_value.is_empty() {
            tracing::debug!(%peer_ip, "no X-Forwarded-For from trusted proxy, using peer IP");
            return peer_ip;
        }

        // Walk right-to-left: the rightmost hop is the most recent one, written
        // by the proxy that connected to us. Each hop to the left was written by
        // the hop to its right, so a hop is only as trustworthy as the proxy
        // that appended it: the walk stops at the first hop that is not a
        // trusted proxy, which is the client.
        let mut rightmost = None;
        for hop in xff_value.split(',').map(str::trim).rev() {
            // A hop that cannot be read stops the walk: everything to its left
            // may have been written by the client, so skipping it would let a
            // client-supplied entry be taken for the client's address.
            let Some(ip) = parse_hop(hop) else {
                return Self::unparseable_hop(hop, peer_ip);
            };
            if !self.is_trusted(&ip) {
                tracing::info!(%ip, %peer_ip, "resolved client IP from X-Forwarded-For header");
                return ip;
            }
            rightmost.get_or_insert(ip);
        }

        // Every hop is a trusted proxy -- return the rightmost.
        let result = rightmost.unwrap_or(peer_ip);
        if result == peer_ip {
            tracing::debug!(%peer_ip, "all X-Forwarded-For hops trusted, returning peer IP");
        } else {
            tracing::info!(%result, %peer_ip, "resolved last X-Forwarded-For hop as client IP");
        }
        result
    }

    /// The walk met a hop it cannot read. The header can no longer be told
    /// apart from what the client wrote, so only the socket peer is used.
    fn unparseable_hop(hop: &str, peer_ip: IpAddr) -> IpAddr {
        let hop: String = hop.chars().take(64).collect();
        tracing::warn!(
            %hop,
            %peer_ip,
            "unparseable X-Forwarded-For hop, ignoring the header and using the peer IP"
        );
        peer_ip
    }

    /// Whether `peer` is a configured trusted proxy, whose forwarded headers
    /// may be honoured. Always `false` when no proxies are configured.
    #[must_use]
    pub fn trusts(&self, peer: IpAddr) -> bool {
        self.is_trusted(&peer)
    }

    fn is_trusted(&self, ip: &IpAddr) -> bool {
        // Normalize IPv6-mapped IPv4 addresses (e.g. ::ffff:10.0.0.1 -> 10.0.0.1)
        // so CIDR rules like 10.0.0.0/8 match regardless of the wire format.
        let normalized = ip.to_canonical();
        self.trusted.iter().any(|net| net.contains(normalized))
    }
}

/// Parses one `X-Forwarded-For` hop as the address a proxy wrote. Accepts a
/// bare IPv4 or IPv6 address, `ip:port`, `[ipv6]` and `[ipv6]:port`; the port
/// is dropped. Anything else (`unknown`, an obfuscated identifier, an empty
/// entry) is `None`.
fn parse_hop(hop: &str) -> Option<IpAddr> {
    hop.parse::<IpAddr>()
        .ok()
        .or_else(|| hop.parse::<SocketAddr>().ok().map(|addr| addr.ip()))
        .or_else(|| {
            hop.strip_prefix('[')?
                .strip_suffix(']')?
                .parse::<Ipv6Addr>()
                .ok()
                .map(IpAddr::V6)
        })
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use axum::http::HeaderMap;

    use super::*;

    fn headers_with_xff(xff: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", xff.parse().unwrap());
        h
    }

    fn headers_with_xff_multi(values: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append("x-forwarded-for", v.parse().unwrap());
        }
        h
    }

    fn peer_v4(octets: [u8; 4]) -> IpAddr {
        IpAddr::V4(Ipv4Addr::from(octets))
    }

    fn ipv6_mapped_v4(octets: [u8; 4]) -> IpAddr {
        IpAddr::V6(Ipv6Addr::new(
            0,
            0,
            0,
            0,
            0,
            0xFFFF,
            u16::from_be_bytes([octets[0], octets[1]]),
            u16::from_be_bytes([octets[2], octets[3]]),
        ))
    }

    #[test]
    fn no_proxies_configured_returns_peer_ip() {
        let resolver = ClientIpResolver::new();
        let headers = headers_with_xff("1.2.3.4");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([10, 0, 0, 1])
        );
    }

    #[test]
    fn no_proxies_spoofed_header_ignored() {
        let resolver = ClientIpResolver::new();
        let headers = headers_with_xff("203.0.113.99");
        assert_eq!(
            resolver.resolve(peer_v4([192, 168, 1, 1]), &headers),
            peer_v4([192, 168, 1, 1])
        );
    }

    #[test]
    fn single_trusted_proxy_uses_xff() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let headers = headers_with_xff("203.0.113.99, 10.0.0.1");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([203, 0, 113, 99])
        );
    }

    #[test]
    fn multi_hop_skips_trusted_returns_first_untrusted() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8, 172.16.0.0/12".to_string()));
        let headers = headers_with_xff("203.0.113.99, 10.0.0.1, 172.16.0.1");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([203, 0, 113, 99])
        );
    }

    #[test]
    fn all_hops_trusted_returns_rightmost() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let headers = headers_with_xff("10.0.0.1, 10.0.0.2");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([10, 0, 0, 2])
        );
    }

    #[test]
    fn no_xff_header_returns_peer() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let headers = HeaderMap::new();
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([10, 0, 0, 1])
        );
    }

    #[test]
    fn invalid_cidr_in_env_is_skipped() {
        let resolver = ClientIpResolver::from_env(Some("not-a-cidr, 10.0.0.0/8".to_string()));
        let headers = headers_with_xff("203.0.113.99, 10.0.0.1");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([203, 0, 113, 99])
        );
    }

    #[test]
    fn empty_env_is_no_proxies() {
        let resolver = ClientIpResolver::from_env(Some(String::new()));
        let headers = headers_with_xff("1.2.3.4");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([10, 0, 0, 1])
        );
    }

    #[test]
    fn from_env_none_is_no_proxies() {
        let resolver = ClientIpResolver::from_env(None);
        let headers = headers_with_xff("1.2.3.4");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([10, 0, 0, 1])
        );
    }

    #[test]
    fn multiple_trusted_cidrs() {
        let resolver = ClientIpResolver::from_env(Some("192.168.0.0/16 10.0.0.0/8".to_string()));
        let headers = headers_with_xff("203.0.113.99, 10.0.0.1, 192.168.1.1");
        assert_eq!(
            resolver.resolve(peer_v4([192, 168, 1, 1]), &headers),
            peer_v4([203, 0, 113, 99])
        );
    }

    #[test]
    fn ipv6_trusted_proxy() {
        let resolver = ClientIpResolver::from_env(Some("fd00::/8".to_string()));
        let headers = headers_with_xff("2001:db8::1, fd00::1");
        let peer = IpAddr::V6(Ipv6Addr::new(0xFD00, 0, 0, 0, 0, 0, 0, 1));
        let expected = IpAddr::V6(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1));
        assert_eq!(resolver.resolve(peer, &headers), expected);
    }

    #[test]
    fn untrusted_peer_ignores_xff_header() {
        // trusted proxies configured, peer is NOT in trusted set,
        // X-Forwarded-For contains attacker-controlled value
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let headers = headers_with_xff("203.0.113.99");
        assert_eq!(
            resolver.resolve(peer_v4([192, 168, 1, 1]), &headers),
            peer_v4([192, 168, 1, 1])
        );
    }

    #[test]
    fn multiple_xff_header_lines_are_combined() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let headers = headers_with_xff_multi(&["203.0.113.99", "10.0.0.1"]);
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([203, 0, 113, 99])
        );
    }

    #[test]
    fn ipv6_mapped_peer_matches_ipv4_cidr() {
        // ::ffff:10.0.0.1 is the IPv6-mapped form of 10.0.0.1
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let headers = headers_with_xff("203.0.113.99, 10.0.0.1");
        let peer = ipv6_mapped_v4([10, 0, 0, 1]);
        assert_eq!(resolver.resolve(peer, &headers), peer_v4([203, 0, 113, 99]));
    }

    #[test]
    fn ipv6_mapped_hop_matches_ipv4_cidr() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        // X-Forwarded-For contains the IPv6-mapped form of the trusted proxy
        let headers = headers_with_xff("203.0.113.99, ::ffff:10.0.0.1");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([203, 0, 113, 99])
        );
    }

    #[test]
    fn every_hop_format_a_proxy_writes_is_understood() {
        let v4 = peer_v4([203, 0, 113, 99]);
        let v6 = IpAddr::V6(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1));
        let cases: [(&str, Option<IpAddr>); 13] = [
            ("203.0.113.99", Some(v4)),
            ("203.0.113.99:51234", Some(v4)),
            ("2001:db8::1", Some(v6)),
            ("[2001:db8::1]", Some(v6)),
            ("[2001:db8::1]:51234", Some(v6)),
            (
                "::ffff:203.0.113.99",
                Some(ipv6_mapped_v4([203, 0, 113, 99])),
            ),
            ("", None),
            ("unknown", None),
            ("_hidden", None),
            ("203.0.113.99:", None),
            ("203.0.113.99:99999", None),
            ("[203.0.113.99]", None),
            ("[2001:db8::1", None),
        ];
        for (hop, expected) in cases {
            assert_eq!(parse_hop(hop), expected, "hop {hop:?}");
        }
    }

    #[test]
    fn hops_with_ports_and_brackets_resolve_the_client() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8, fd00::/8".to_string()));
        let v6_client = IpAddr::V6(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 1));
        let cases: [(&str, IpAddr); 5] = [
            (
                "203.0.113.99:51234, 10.0.0.1:443",
                peer_v4([203, 0, 113, 99]),
            ),
            ("[2001:db8::1]:51234, 10.0.0.1", v6_client),
            ("[2001:db8::1], [fd00::1]:443", v6_client),
            // The issue's scenario: the client prepends its own entry, and the
            // proxy appends the real client address with a port. The real
            // address must win, not the prepended one.
            ("1.2.3.4, 203.0.113.99:51234", peer_v4([203, 0, 113, 99])),
            ("1.2.3.4, [2001:db8::1]:51234, [fd00::1]", v6_client),
        ];
        for (xff, expected) in cases {
            assert_eq!(
                resolver.resolve(peer_v4([10, 0, 0, 1]), &headers_with_xff(xff)),
                expected,
                "X-Forwarded-For {xff:?}"
            );
        }
    }

    #[test]
    fn an_unparseable_hop_stops_the_walk_at_the_peer() {
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let peer = peer_v4([10, 0, 0, 1]);
        let cases = [
            // An unparseable hop between two trusted proxies: the entry to its
            // left may be the client's own, so it is never reached.
            "1.2.3.4, garbage, 10.0.0.2",
            "1.2.3.4, unknown, 10.0.0.2, 10.0.0.3",
            "1.2.3.4, , 10.0.0.2",
            // The rightmost hop itself does not parse.
            "1.2.3.4, 10.0.0.2, garbage",
            "1.2.3.4, 203.0.113.99:",
            ",",
        ];
        for xff in cases {
            assert_eq!(
                resolver.resolve(peer, &headers_with_xff(xff)),
                peer,
                "X-Forwarded-For {xff:?}"
            );
        }
    }

    #[test]
    fn a_client_hop_right_of_an_unparseable_one_still_wins() {
        // The walk stops at the first untrusted hop before ever reaching the
        // unparseable one further left.
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let headers = headers_with_xff("garbage, 203.0.113.99, 10.0.0.2");
        assert_eq!(
            resolver.resolve(peer_v4([10, 0, 0, 1]), &headers),
            peer_v4([203, 0, 113, 99])
        );
    }

    #[test]
    fn a_prepended_entry_cannot_reach_the_metrics_allowed_networks() {
        use crate::metrics::settings::{MetricsSettings, parse_networks};

        let settings = MetricsSettings {
            enabled: true,
            allowed_networks: parse_networks(["192.168.50.0/24"]).unwrap(),
        };
        let resolver = ClientIpResolver::from_env(Some("10.0.0.0/8".to_string()));
        let peer = peer_v4([10, 0, 0, 1]);

        // An outside client claims an allowed address; the proxy appends the
        // real one with a port, or something that cannot be read.
        for xff in [
            "192.168.50.7, 203.0.113.99:51234",
            "192.168.50.7, garbage, 10.0.0.2",
        ] {
            let ip = resolver.resolve(peer, &headers_with_xff(xff));
            assert!(
                !settings.allows_without_token(ip),
                "X-Forwarded-For {xff:?} resolved to {ip}"
            );
        }

        // A real scraper inside the allowed network, behind the proxy, is
        // still let in when the proxy writes a port.
        let ip = resolver.resolve(peer, &headers_with_xff("192.168.50.7:40000"));
        assert!(settings.allows_without_token(ip), "resolved to {ip}");
    }
}
