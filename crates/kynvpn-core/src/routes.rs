//! Which addresses go into the tunnel.

use pktkit::IpPrefix;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// The local networks "Allow LAN access" keeps out of the tunnel: private,
/// link-local, multicast and broadcast (printers, casting, a router's page).
const LAN_V4: [(Ipv4Addr, u8); 6] = [
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(224, 0, 0, 0), 4),
    (Ipv4Addr::new(255, 255, 255, 255), 32),
];
const LAN_V6: [(Ipv6Addr, u8); 3] = [
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7),
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10),
    (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8),
];

/// The routes of a full tunnel.
///
/// IPv6 is routed in as well although the servers carry only IPv4: with no
/// IPv6 address on the interface nothing can be sent there, and so nothing
/// leaves over the network's own IPv6 next to the tunnel.
///
/// With `allow_lan`, the local ranges are left out, except the `inside`
/// addresses (the tunnel's DNS server, the server's own address), which are
/// private addresses that must still go in.
pub fn full_tunnel(allow_lan: bool, inside: &[IpAddr]) -> Vec<IpPrefix> {
    let v4_all = IpPrefix::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    let v6_all = IpPrefix::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0);
    if !allow_lan {
        return vec![v4_all, v6_all];
    }
    let lan_v4: Vec<IpPrefix> = LAN_V4
        .iter()
        .map(|(a, b)| IpPrefix::new(IpAddr::V4(*a), *b))
        .collect();
    let lan_v6: Vec<IpPrefix> = LAN_V6
        .iter()
        .map(|(a, b)| IpPrefix::new(IpAddr::V6(*a), *b))
        .collect();
    let mut routes = subtract(v4_all, &lan_v4);
    for a in inside {
        let host = IpPrefix::new(*a, if a.is_ipv4() { 32 } else { 128 });
        let excluded = lan_v4.iter().chain(&lan_v6).any(|l| l.contains(*a));
        if excluded && !routes.contains(&host) {
            routes.push(host);
        }
    }
    routes.extend(subtract(v6_all, &lan_v6));
    routes
}

/// `from` without `holes`, as the fewest prefixes. All of one family.
pub fn subtract(from: IpPrefix, holes: &[IpPrefix]) -> Vec<IpPrefix> {
    let mut out = Vec::new();
    let width = if from.is_v4() { 32 } else { 128 };
    let holes: Vec<(u128, u8)> = holes
        .iter()
        .filter(|h| h.is_v4() == from.is_v4())
        .map(|h| (bits_of(h.masked().addr()), h.bits()))
        .collect();
    carve(
        bits_of(from.masked().addr()),
        from.bits(),
        width,
        &holes,
        &mut out,
    );
    out.into_iter()
        .map(|(a, b)| IpPrefix::new(addr_of(a, width), b))
        .collect()
}

fn carve(addr: u128, bits: u8, width: u8, holes: &[(u128, u8)], out: &mut Vec<(u128, u8)>) {
    let covers = |(a, b): (u128, u8), (c, d): (u128, u8)| b <= d && prefix_of(c, b, width) == a;
    // Inside a hole: nothing left.
    if holes.iter().any(|h| covers(*h, (addr, bits))) {
        return;
    }
    // No hole inside: all of it.
    if !holes.iter().any(|h| covers((addr, bits), *h)) {
        out.push((addr, bits));
        return;
    }
    // A hole strictly inside means bits < width: split in two.
    let half = 1u128 << (width - bits - 1);
    carve(addr, bits + 1, width, holes, out);
    carve(addr | half, bits + 1, width, holes, out);
}

/// The first `bits` bits of `addr`, the rest zero.
fn prefix_of(addr: u128, bits: u8, width: u8) -> u128 {
    if bits == 0 {
        0
    } else {
        addr & (!0u128 << (width - bits)) & width_mask(width)
    }
}

fn width_mask(width: u8) -> u128 {
    if width == 128 {
        !0
    } else {
        (1u128 << width) - 1
    }
}

fn bits_of(a: IpAddr) -> u128 {
    match a {
        IpAddr::V4(a) => u32::from(a) as u128,
        IpAddr::V6(a) => u128::from(a),
    }
}

fn addr_of(bits: u128, width: u8) -> IpAddr {
    if width == 32 {
        IpAddr::V4(Ipv4Addr::from(bits as u32))
    } else {
        IpAddr::V6(Ipv6Addr::from(bits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> IpPrefix {
        s.parse().unwrap()
    }

    fn covered(routes: &[IpPrefix], a: &str) -> bool {
        let a: IpAddr = a.parse().unwrap();
        routes.iter().any(|r| r.contains(a))
    }

    #[test]
    fn everything_without_lan_access() {
        assert_eq!(full_tunnel(false, &[]), [p("0.0.0.0/0"), p("::/0")]);
    }

    #[test]
    fn lan_ranges_stay_out_and_the_tunnels_own_addresses_stay_in() {
        let dns: IpAddr = "10.0.0.243".parse().unwrap();
        let vip: IpAddr = "10.9.1.37".parse().unwrap();
        let public: IpAddr = "9.9.9.9".parse().unwrap();
        let r = full_tunnel(true, &[dns, vip, dns, public]);
        for a in [
            "8.8.8.8",
            "1.1.1.1",
            "100.64.0.1",
            "172.32.0.1",
            "223.255.255.255",
            "9.9.9.9",
            "240.0.0.1",
        ] {
            assert!(covered(&r, a), "{a} should be tunnelled");
        }
        for a in [
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "169.254.1.1",
            "224.0.0.251",
            "239.255.255.250",
            "255.255.255.255",
        ] {
            assert!(!covered(&r, a), "{a} should stay local");
        }
        assert!(covered(&r, "10.0.0.243") && covered(&r, "10.9.1.37"));
        // Each inside address once, and only those that needed it.
        let count = |h: &str| r.iter().filter(|x| **x == p(h)).count();
        assert_eq!((count("10.0.0.243/32"), count("10.9.1.37/32")), (1, 1));
        assert_eq!(count("9.9.9.9/32"), 0);

        assert!(covered(&r, "2001:db8::1") && covered(&r, "2606:4700::1111"));
        for a in ["fe80::1", "fd00::1", "fc00::1", "ff02::fb"] {
            assert!(!covered(&r, a), "{a} should stay local");
        }
    }

    #[test]
    fn subtraction_is_exact_and_minimal() {
        assert_eq!(subtract(p("0.0.0.0/0"), &[]), [p("0.0.0.0/0")]);
        assert_eq!(subtract(p("10.0.0.0/8"), &[p("0.0.0.0/0")]), []);
        assert_eq!(subtract(p("10.0.0.0/8"), &[p("10.0.0.0/8")]), []);
        assert_eq!(
            subtract(p("10.0.0.0/8"), &[p("11.0.0.0/8")]),
            [p("10.0.0.0/8")]
        );
        assert_eq!(
            subtract(p("192.168.0.0/22"), &[p("192.168.1.0/24")]),
            [p("192.168.0.0/24"), p("192.168.2.0/23")]
        );
        assert_eq!(
            subtract(p("0.0.0.0/0"), &[p("128.0.0.0/1"), p("0.0.0.0/2")]),
            [p("64.0.0.0/2")]
        );
        // Another family's holes don't apply.
        assert_eq!(subtract(p("::/0"), &[p("0.0.0.0/0")]), [p("::/0")]);
        assert_eq!(subtract(p("::/0"), &[p("8000::/1")]), [p("::/1")]);
        // A host route carved out of everything: 32 pieces, none the host.
        let r = subtract(p("0.0.0.0/0"), &[p("203.0.113.7/32")]);
        assert_eq!(r.len(), 32);
        assert!(!covered(&r, "203.0.113.7") && covered(&r, "203.0.113.6"));
    }
}
