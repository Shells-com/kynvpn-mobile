//! Answering what the tunnel can't carry.
//!
//! Our servers carry IPv4 only, but IPv6 is routed into the tunnel all the
//! same, so that it doesn't leave beside it. Dropped there in silence, every
//! connection to a host that has an IPv6 address would wait out a timeout
//! before trying IPv4. So the engine answers such a packet itself, with the
//! ICMPv6 error a router with no route would send, and the app falls back
//! to IPv4 at once.

const IPV6_HEADER: usize = 40;
const ICMPV6_HEADER: usize = 8;
const NEXT_ICMPV6: u8 = 58;
/// An ICMPv6 error is no bigger than the smallest MTU IPv6 allows.
const MAX_REPLY: usize = 1280;

/// The ICMPv6 "destination unreachable, no route" (type 1, code 0) to send
/// back for the IPv6 `packet`, or `None` for a packet that must not be
/// answered (RFC 4443, section 2.4): another ICMPv6 error, one from no
/// address or sent to (or from) a multicast one, or one too short to be IPv6.
pub fn icmpv6_no_route(packet: &[u8]) -> Option<Vec<u8>> {
    if packet.len() < IPV6_HEADER || packet[0] >> 4 != 6 {
        return None;
    }
    let src = &packet[8..24];
    let dst = &packet[24..40];
    let unspecified = src.iter().all(|b| *b == 0);
    if unspecified || src[0] == 0xff || dst[0] == 0xff {
        return None;
    }
    // ICMPv6 errors are types 0 to 127. (Behind an extension header one
    // would slip through; such a packet's error is still only an error.)
    if packet[6] == NEXT_ICMPV6 && packet.get(IPV6_HEADER).is_none_or(|t| *t < 128) {
        return None;
    }

    let quoted = &packet[..packet.len().min(MAX_REPLY - IPV6_HEADER - ICMPV6_HEADER)];
    let icmp_len = ICMPV6_HEADER + quoted.len();
    let mut out = Vec::with_capacity(IPV6_HEADER + icmp_len);
    out.extend([0x60, 0, 0, 0]);
    out.extend((icmp_len as u16).to_be_bytes());
    out.push(NEXT_ICMPV6);
    out.push(64); // hop limit
    // From the address that couldn't be reached, to who asked.
    out.extend(dst);
    out.extend(src);
    out.extend([1, 0, 0, 0, 0, 0, 0, 0]); // type, code, checksum, unused
    out.extend(quoted);

    let sum = checksum(&out[8..40], &out[IPV6_HEADER..]);
    out[IPV6_HEADER + 2..IPV6_HEADER + 4].copy_from_slice(&sum.to_be_bytes());
    Some(out)
}

/// The ICMPv6 checksum: the Internet checksum over the pseudo-header (both
/// addresses, the message's length, the next header) and the message.
fn checksum(addresses: &[u8], message: &[u8]) -> u16 {
    let mut sum = 0u32;
    let mut add = |bytes: &[u8]| {
        for pair in bytes.chunks(2) {
            let word = u16::from_be_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]);
            sum += word as u32;
            sum = (sum & 0xffff) + (sum >> 16);
        }
    };
    add(addresses);
    add(&(message.len() as u32).to_be_bytes());
    add(&[0, 0, 0, NEXT_ICMPV6]);
    add(message);
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv6Addr;

    /// An IPv6 packet with `payload` after the header.
    fn v6(src: &str, dst: &str, next: u8, payload: &[u8]) -> Vec<u8> {
        let mut p = vec![0x60, 0, 0, 0];
        p.extend((payload.len() as u16).to_be_bytes());
        p.extend([next, 64]);
        p.extend(src.parse::<Ipv6Addr>().unwrap().octets());
        p.extend(dst.parse::<Ipv6Addr>().unwrap().octets());
        p.extend(payload);
        p
    }

    #[test]
    fn answers_a_tcp_syn_with_no_route() {
        let syn = v6("2001:db8::2", "2606:4700::1111", 6, &[0xAB; 20]);
        let reply = icmpv6_no_route(&syn).unwrap();
        assert_eq!(reply[0] >> 4, 6);
        assert_eq!(
            u16::from_be_bytes([reply[4], reply[5]]) as usize,
            8 + syn.len()
        );
        assert_eq!(reply[6], 58);
        // Addressed back to the sender, from where it was going.
        assert_eq!(&reply[8..24], &syn[24..40]);
        assert_eq!(&reply[24..40], &syn[8..24]);
        assert_eq!(&reply[40..42], &[1, 0], "destination unreachable, no route");
        assert_eq!(&reply[44..48], &[0; 4]);
        assert_eq!(&reply[48..], &syn[..], "the packet it is about");
        // A receiver's check: the sum over it all, checksum included, is zero.
        assert_eq!(checksum(&reply[8..40], &reply[40..]), 0);
        assert_ne!(&reply[42..44], &[0, 0]);
    }

    #[test]
    fn the_checksum_is_the_internet_checksum() {
        // An echo request worked out by hand: ::1 to ::1, id 0, sequence 0.
        let msg = [128u8, 0, 0, 0, 0, 0, 0, 0];
        let one = Ipv6Addr::LOCALHOST.octets();
        let addrs = [one, one].concat();
        // Words: 1 + 1 (addresses) + 8 (length) + 58 (next) + 0x8000 = 0x8044.
        assert_eq!(checksum(&addrs, &msg), !0x8044);
        // An odd length is padded with a zero byte.
        assert_eq!(checksum(&addrs, &[128, 0, 0, 0, 7]), !(0x8041 + 0x0700));
    }

    #[test]
    fn a_long_packet_is_quoted_up_to_the_minimum_mtu() {
        let big = v6("2001:db8::2", "2001:db8::3", 17, &vec![7; 1400]);
        let reply = icmpv6_no_route(&big).unwrap();
        assert_eq!(reply.len(), 1280);
        assert_eq!(&reply[48..], &big[..1232]);
        assert_eq!(checksum(&reply[8..40], &reply[40..]), 0);
    }

    #[test]
    fn what_must_not_be_answered() {
        assert!(icmpv6_no_route(&[0x60; 39]).is_none(), "too short");
        assert!(icmpv6_no_route(&[0x45; 60]).is_none(), "IPv4");
        let unreachable = v6("2001:db8::2", "2001:db8::3", 58, &[1, 0, 0, 0]);
        assert!(icmpv6_no_route(&unreachable).is_none(), "an ICMPv6 error");
        let truncated = v6("2001:db8::2", "2001:db8::3", 58, &[]);
        assert!(icmpv6_no_route(&truncated).is_none(), "ICMPv6 with no type");
        assert!(icmpv6_no_route(&v6("::", "2001:db8::3", 6, &[0; 20])).is_none());
        assert!(icmpv6_no_route(&v6("2001:db8::2", "ff02::1", 17, &[0; 8])).is_none());
        assert!(icmpv6_no_route(&v6("ff02::1", "2001:db8::2", 17, &[0; 8])).is_none());
        // An echo request is not an error: it gets its answer.
        let ping = v6(
            "2001:db8::2",
            "2001:db8::3",
            58,
            &[128, 0, 0, 0, 0, 1, 0, 1],
        );
        assert!(icmpv6_no_route(&ping).is_some());
    }
}
