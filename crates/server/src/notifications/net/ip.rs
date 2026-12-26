// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Which IP addresses outbound notification requests (webhooks, Web Push endpoints) must
//! never reach: everything that is not a public unicast address, so a URL cannot be used to
//! reach the server's own network, the cloud metadata endpoint or a carrier-grade NAT /
//! Tailscale peer. A service people run themselves may be given [`Reach::PrivateNetworks`].

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// IPv4 blocks that are not public unicast (IANA IPv4 Special-Purpose Address Registry,
/// plus multicast and the reserved 240.0.0.0/4), as network address and prefix length.
const BLOCKED_V4: [(Ipv4Addr, u32); 15] = [
    (Ipv4Addr::UNSPECIFIED, 8),           // "this network", including 0.0.0.0
    (Ipv4Addr::new(10, 0, 0, 0), 8),      // private (RFC 1918)
    (Ipv4Addr::new(100, 64, 0, 0), 10),   // shared address space: CGNAT, Tailscale
    (Ipv4Addr::new(127, 0, 0, 0), 8),     // loopback
    (Ipv4Addr::new(169, 254, 0, 0), 16),  // link-local, including cloud metadata
    (Ipv4Addr::new(172, 16, 0, 0), 12),   // private (RFC 1918)
    (Ipv4Addr::new(192, 0, 0, 0), 24),    // IETF protocol assignments
    (Ipv4Addr::new(192, 0, 2, 0), 24),    // documentation (TEST-NET-1)
    (Ipv4Addr::new(192, 88, 99, 0), 24),  // 6to4 relay anycast (deprecated)
    (Ipv4Addr::new(192, 168, 0, 0), 16),  // private (RFC 1918)
    (Ipv4Addr::new(198, 18, 0, 0), 15),   // benchmarking
    (Ipv4Addr::new(198, 51, 100, 0), 24), // documentation (TEST-NET-2)
    (Ipv4Addr::new(203, 0, 113, 0), 24),  // documentation (TEST-NET-3)
    (Ipv4Addr::new(224, 0, 0, 0), 4),     // multicast
    (Ipv4Addr::new(240, 0, 0, 0), 4),     // reserved, including broadcast
];

/// IPv6 blocks that are not public unicast and embed no IPv4 address worth checking.
const BLOCKED_V6: [(Ipv6Addr, u32); 10] = [
    // Unspecified, loopback and the deprecated IPv4-compatible addresses (::a.b.c.d).
    (Ipv6Addr::UNSPECIFIED, 96),
    (Ipv6Addr::new(0x64, 0xFF9B, 1, 0, 0, 0, 0, 0), 48), // local-use NAT64
    (Ipv6Addr::new(0x100, 0, 0, 0, 0, 0, 0, 0), 64),     // discard-only
    // IETF protocol assignments, including Teredo (2001::/32) and benchmarking.
    (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
    (Ipv6Addr::new(0x3FFF, 0, 0, 0, 0, 0, 0, 0), 20), // documentation
    (Ipv6Addr::new(0x5F00, 0, 0, 0, 0, 0, 0, 0), 16), // SRv6 SIDs
    (Ipv6Addr::new(0xFC00, 0, 0, 0, 0, 0, 0, 0), 7),  // unique local
    (Ipv6Addr::new(0xFE80, 0, 0, 0, 0, 0, 0, 0), 10), // link-local
    (Ipv6Addr::new(0xFEC0, 0, 0, 0, 0, 0, 0, 0), 10), // site-local (deprecated)
    (Ipv6Addr::new(0xFF00, 0, 0, 0, 0, 0, 0, 0), 8),  // multicast
];

/// IPv6 blocks whose last 32 bits are an IPv4 address the packet ends up at.
const EMBEDDING_V4_LOW: [(Ipv6Addr, u32); 3] = [
    (Ipv6Addr::new(0, 0, 0, 0, 0, 0xFFFF, 0, 0), 96), // IPv4-mapped
    (Ipv6Addr::new(0, 0, 0, 0, 0xFFFF, 0, 0, 0), 96), // IPv4-translated (SIIT)
    (Ipv6Addr::new(0x64, 0xFF9B, 0, 0, 0, 0, 0, 0), 96), // NAT64 well-known prefix
];

/// The IPv4 blocks [`Reach::PrivateNetworks`] adds to the public addresses.
const PRIVATE_NETWORKS_V4: [(Ipv4Addr, u32); 4] = [
    (Ipv4Addr::new(10, 0, 0, 0), 8),     // private (RFC 1918)
    (Ipv4Addr::new(100, 64, 0, 0), 10),  // shared address space: CGNAT, Tailscale
    (Ipv4Addr::new(172, 16, 0, 0), 12),  // private (RFC 1918)
    (Ipv4Addr::new(192, 168, 0, 0), 16), // private (RFC 1918)
];

/// The IPv6 block [`Reach::PrivateNetworks`] adds: unique local addresses.
const PRIVATE_NETWORK_V6: (Ipv6Addr, u32) = (Ipv6Addr::new(0xFC00, 0, 0, 0, 0, 0, 0, 0), 7);

/// Cloud metadata endpoints inside those blocks, which stay out of reach.
const METADATA_V4: Ipv4Addr = Ipv4Addr::new(100, 100, 100, 200); // Alibaba Cloud
const METADATA_V6: [(Ipv6Addr, u32); 3] = [
    // AWS: instance metadata (::254), pod credentials (::23) and its other local services.
    (Ipv6Addr::new(0xFD00, 0xEC2, 0, 0, 0, 0, 0, 0), 32),
    (Ipv6Addr::new(0xFD20, 0xCE, 0, 0, 0, 0, 0, 0x254), 128), // Google Cloud
    (Ipv6Addr::new(0xFD00, 0x42, 0, 0, 0, 0, 0, 0x42), 128),  // Scaleway
];

/// The 6to4 block, whose bits 16 to 48 are the IPv4 address of the tunnel's other end.
const SIX_TO_FOUR: (Ipv6Addr, u32) = (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16);

/// Which addresses an outbound request may go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Public addresses only.
    Public,
    /// Public addresses and private networks, but never this machine itself, a link-local
    /// address or a cloud metadata endpoint.
    PrivateNetworks,
}

impl Reach {
    /// Whether a request may connect to `ip`.
    pub(crate) fn allows(self, ip: IpAddr) -> bool {
        !is_private_ip(ip) || (self == Self::PrivateNetworks && is_on_private_network(ip))
    }
}

fn is_on_private_network(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => {
            v4 != METADATA_V4
                && PRIVATE_NETWORKS_V4
                    .iter()
                    .any(|&block| in_v4_block(v4, block))
        }
        IpAddr::V6(v6) => {
            in_v6_block(v6, PRIVATE_NETWORK_V6)
                && !METADATA_V6.iter().any(|&block| in_v6_block(v6, block))
        }
    }
}

/// Whether `ip` is anything but a public unicast address, and so must not be the target of
/// an outbound request. An IPv6 address that embeds an IPv4 address (IPv4-mapped, NAT64,
/// 6to4) is judged by that IPv4 address.
pub(crate) fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_private_v4(ip: Ipv4Addr) -> bool {
    BLOCKED_V4.iter().any(|&block| in_v4_block(ip, block))
}

fn in_v4_block(ip: Ipv4Addr, (network, len): (Ipv4Addr, u32)) -> bool {
    ip.to_bits() & v4_mask(len) == network.to_bits()
}

fn is_private_v6(ip: Ipv6Addr) -> bool {
    BLOCKED_V6.iter().any(|&block| in_v6_block(ip, block))
        || embedded_v4(ip).is_some_and(is_private_v4)
}

/// The IPv4 address `ip` carries, if it is from a block that embeds one.
fn embedded_v4(ip: Ipv6Addr) -> Option<Ipv4Addr> {
    let octets = ip.octets();
    if EMBEDDING_V4_LOW.iter().any(|&block| in_v6_block(ip, block)) {
        let [.., a, b, c, d] = octets;
        Some(Ipv4Addr::new(a, b, c, d))
    } else if in_v6_block(ip, SIX_TO_FOUR) {
        let [_, _, a, b, c, d, ..] = octets;
        Some(Ipv4Addr::new(a, b, c, d))
    } else {
        None
    }
}

fn in_v6_block(ip: Ipv6Addr, (network, len): (Ipv6Addr, u32)) -> bool {
    let mask = u128::MAX.checked_shr(len).map_or(u128::MAX, |host| !host);
    ip.to_bits() & mask == network.to_bits()
}

fn v4_mask(len: u32) -> u32 {
    u32::MAX.checked_shr(len).map_or(u32::MAX, |host| !host)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Asserts `is_private_ip` gives `expected` for each address, naming every one it gets
    /// wrong.
    fn assert_all(addresses: &[&str], expected: bool) {
        let wrong: Vec<&str> = addresses
            .iter()
            .copied()
            .filter(|a| is_private_ip(a.parse().unwrap()) != expected)
            .collect();
        assert!(
            wrong.is_empty(),
            "expected private = {expected} for {wrong:?}"
        );
    }

    /// The addresses of `addresses` that `reach` allows.
    fn allowed<'a>(reach: Reach, addresses: &[&'a str]) -> Vec<&'a str> {
        addresses
            .iter()
            .copied()
            .filter(|a| reach.allows(a.parse().unwrap()))
            .collect()
    }

    const NONE: [&str; 0] = [];
    const ON_PRIVATE_NETWORKS: [&str; 8] = [
        "10.0.0.1",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.1.20",
        "100.64.0.1",
        "fc00::1",
        "fd12:3456::1",
        "::ffff:192.168.1.20",
    ];

    #[test]
    fn private_networks_are_in_reach_only_when_asked_for() {
        assert_eq!(
            allowed(Reach::PrivateNetworks, &ON_PRIVATE_NETWORKS),
            ON_PRIVATE_NETWORKS
        );
        assert_eq!(allowed(Reach::Public, &ON_PRIVATE_NETWORKS), NONE);
    }

    #[test]
    fn public_addresses_are_always_in_reach() {
        let public = ["1.1.1.1", "2606:4700::1"];
        assert_eq!(allowed(Reach::Public, &public), public);
        assert_eq!(allowed(Reach::PrivateNetworks, &public), public);
    }

    #[test]
    fn this_machine_link_local_and_metadata_addresses_are_never_in_reach() {
        let never = [
            "127.0.0.1",
            "::1",
            "::ffff:127.0.0.1",
            "0.0.0.0",
            "169.254.169.254",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "fe80::1",
            "100.100.100.200",
            "::ffff:100.100.100.200",
            "fd00:ec2::254",
            "224.0.0.1",
            "255.255.255.255",
        ];
        assert_eq!(allowed(Reach::PrivateNetworks, &never), NONE);
        assert_eq!(allowed(Reach::Public, &never), NONE);
    }

    #[test]
    fn private_networks_end_at_their_edges() {
        let inside = [
            "10.0.0.0",
            "10.255.255.255",
            "100.64.0.0",
            "100.100.100.199",
            "100.100.100.201",
            "100.127.255.255",
            "172.16.0.0",
            "172.31.255.255",
            "192.168.0.0",
            "192.168.255.255",
            "fc00::",
            "fd00:ec1:ffff::1",
            "fd00:ec3::1",
            "fd20:ce::253",
            "fd00:42::43",
            "fdff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
        ];
        assert_eq!(allowed(Reach::PrivateNetworks, &inside), inside);
        assert_eq!(allowed(Reach::Public, &inside), NONE);
        let public_neighbours = [
            "9.255.255.255",
            "11.0.0.0",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "192.169.0.0",
        ];
        assert_eq!(
            allowed(Reach::Public, &public_neighbours),
            public_neighbours
        );
    }

    /// The first and last address of what stays refused, and private addresses in forms that
    /// have no place on a private network.
    #[test]
    fn everything_else_reserved_stays_out_of_reach_at_its_edges() {
        let never = [
            "0.255.255.255",
            "127.0.0.0",
            "127.255.255.255",
            "169.254.0.0",
            "169.254.255.255",
            "224.0.0.0",
            "239.255.255.255",
            "240.0.0.0",
            "::",
            "fe80::",
            "febf:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
            "fec0::1",
            "ff00::",
            "::ffff:0.0.0.0",
            "::ffff:224.0.0.1",
            "64:ff9b::7f00:1",
            "2002:7f00:1::1",
            "2002:a9fe:a9fe::1",
            "64:ff9b::a00:1",
            "2002:a00:1::1",
            "::ffff:0:10.0.0.1",
            "fd00:ec2::",
            "fd00:ec2::23",
            "fd00:ec2:ffff:ffff:ffff:ffff:ffff:ffff",
            "fd20:ce::254",
            "fd00:42::42",
        ];
        assert_eq!(allowed(Reach::PrivateNetworks, &never), NONE);
        assert_eq!(allowed(Reach::Public, &never), NONE);
    }

    #[test]
    fn blocks_this_network_but_not_the_next_block() {
        assert_all(&["0.0.0.0", "0.1.2.3", "0.255.255.255"], true);
        assert_all(&["1.0.0.1"], false);
    }

    #[test]
    fn blocks_shared_address_space_used_by_cgnat_and_tailscale() {
        assert_all(&["100.64.0.1", "100.100.100.100", "100.127.255.254"], true);
        assert_all(&["100.63.255.254", "100.128.0.1"], false);
    }

    #[test]
    fn blocks_ietf_protocol_assignments() {
        assert_all(&["192.0.0.1", "192.0.0.170"], true);
        assert_all(&["192.0.1.1"], false);
    }

    #[test]
    fn blocks_the_6to4_relay_anycast_block() {
        assert_all(&["192.88.99.1"], true);
        assert_all(&["192.88.98.1", "192.88.100.1"], false);
    }

    #[test]
    fn blocks_benchmarking() {
        assert_all(&["198.18.0.1", "198.19.255.254"], true);
        assert_all(&["198.17.255.254", "198.20.0.1"], false);
    }

    #[test]
    fn blocks_documentation_v4() {
        assert_all(&["192.0.2.1", "198.51.100.1", "203.0.113.1"], true);
        assert_all(&["203.0.114.1"], false);
    }

    #[test]
    fn blocks_multicast_reserved_and_broadcast_v4() {
        assert_all(
            &[
                "224.0.0.1",
                "239.255.255.250",
                "240.0.0.1",
                "255.255.255.255",
            ],
            true,
        );
        assert_all(&["223.255.255.254"], false);
    }

    #[test]
    fn keeps_the_rfc_1918_edges() {
        assert_all(
            &["10.255.255.255", "172.31.255.255", "192.168.255.255"],
            true,
        );
        assert_all(&["11.0.0.1", "172.32.0.1", "192.169.0.1"], false);
    }

    #[test]
    fn judges_nat64_by_the_embedded_v4_address() {
        // 64:ff9b::/96 with 10.0.0.1, 169.254.169.254 and 127.0.0.1 inside.
        assert_all(
            &["64:ff9b::a00:1", "64:ff9b::a9fe:a9fe", "64:ff9b::7f00:1"],
            true,
        );
        assert_all(&["64:ff9b::808:808"], false);
    }

    #[test]
    fn blocks_local_use_nat64() {
        assert_all(&["64:ff9b:1::808:808", "64:ff9b:1:ffff::1"], true);
        assert_all(&["64:ff9b:2::1"], false);
    }

    #[test]
    fn judges_6to4_by_the_embedded_v4_address() {
        assert_all(
            &["2002:a00:1::1", "2002:7f00:1::", "2002:a9fe:a9fe::1"],
            true,
        );
        assert_all(&["2002:808:808::1"], false);
    }

    #[test]
    fn judges_ipv4_mapped_and_translated_by_the_embedded_v4_address() {
        assert_all(&["::ffff:100.64.0.1", "::ffff:0:10.0.0.1"], true);
        assert_all(&["::ffff:8.8.8.8", "::ffff:0:8.8.8.8"], false);
    }

    #[test]
    fn blocks_ipv4_compatible_addresses() {
        assert_all(&["::10.0.0.1", "::8.8.8.8"], true);
    }

    #[test]
    fn blocks_teredo_and_other_ietf_v6_assignments() {
        assert_all(&["2001::1", "2001:0:4136:e378::1", "2001:2::1"], true);
        assert_all(&["2001:200::1"], false);
    }

    #[test]
    fn blocks_discard_only_v6() {
        assert_all(&["100::1", "100::ffff:ffff:ffff:ffff"], true);
        assert_all(&["100:0:0:1::1"], false);
    }

    #[test]
    fn blocks_documentation_and_srv6_v6() {
        assert_all(&["3fff::1", "3fff:fff::1", "5f00::1"], true);
        assert_all(&["3fff:1000::1", "5f01::1"], false);
    }

    #[test]
    fn blocks_site_local_and_multicast_v6() {
        assert_all(&["fec0::1", "feff::1", "ff02::1", "ff0e::1"], true);
        assert_all(&["2606:4700::1"], false);
    }
}
