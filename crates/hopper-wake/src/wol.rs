//! Wake-on-LAN magic packets.

use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::str::FromStr;

/// A 48-bit Ethernet MAC address.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MacAddr(pub [u8; 6]);

impl FromStr for MacAddr {
    type Err = String;

    /// Accepts `AA:BB:CC:DD:EE:FF`, `AA-BB-CC-DD-EE-FF` (as Windows prints it),
    /// `AABB.CCDD.EEFF` and `AABBCCDDEEFF`, in any case.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let hex: String = s
            .trim()
            .chars()
            .filter(|c| !matches!(c, ':' | '-' | '.'))
            .collect();
        if hex.len() != 12 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(format!("invalid MAC address {s:?}"));
        }
        let mut out = [0u8; 6];
        for (i, byte) in out.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("checked hex");
        }
        Ok(MacAddr(out))
    }
}

impl fmt::Display for MacAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.0;
        write!(
            f,
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            m[0], m[1], m[2], m[3], m[4], m[5]
        )
    }
}

impl fmt::Debug for MacAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Builds the 102-byte magic packet: six `0xFF` bytes, then the MAC repeated 16 times.
pub fn magic_packet(mac: MacAddr) -> [u8; 102] {
    let mut pkt = [0xFFu8; 102];
    for i in 0..16 {
        pkt[6 + i * 6..12 + i * 6].copy_from_slice(&mac.0);
    }
    pkt
}

/// Where and how to send a magic packet.
#[derive(Clone, Debug)]
pub struct WakeTarget {
    pub mac: MacAddr,
    /// Broadcast address of the host's LAN, e.g. `192.168.1.255`. `255.255.255.255` works on
    /// most single-subnet home networks.
    pub broadcast: Ipv4Addr,
    /// UDP port; 9 (discard) is the convention, 7 also works on most NICs.
    pub port: u16,
    /// Optional local address to send from, to pick the LAN interface on multi-homed devices.
    pub source: Option<Ipv4Addr>,
}

/// How many copies of the packet to send. WoL is fire-and-forget UDP, so a few repeats
/// cover a dropped packet without any downside.
pub const REPEATS: usize = 3;

/// Broadcasts the magic packet for `target`. Returns the destination it was sent to.
pub fn send(target: &WakeTarget) -> io::Result<SocketAddr> {
    let src = SocketAddrV4::new(target.source.unwrap_or(Ipv4Addr::UNSPECIFIED), 0);
    let sock = UdpSocket::bind(src)?;
    sock.set_broadcast(true)?;
    let dest = SocketAddr::V4(SocketAddrV4::new(target.broadcast, target.port));
    let pkt = magic_packet(target.mac);
    for _ in 0..REPEATS {
        sock.send_to(&pkt, dest)?;
    }
    Ok(dest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_mac_formats() {
        let want = MacAddr([0xAA, 0xBB, 0xCC, 0x01, 0x02, 0x03]);
        for s in [
            "AA:BB:CC:01:02:03",
            "aa-bb-cc-01-02-03",
            "aabb.cc01.0203",
            "AABBCC010203",
            " aa:bb:cc:01:02:03 ",
        ] {
            assert_eq!(s.parse::<MacAddr>().unwrap(), want, "{s}");
        }
        assert_eq!(want.to_string(), "AA:BB:CC:01:02:03");
    }

    #[test]
    fn rejects_bad_macs() {
        for s in [
            "",
            "AA:BB:CC:01:02",
            "AA:BB:CC:01:02:03:04",
            "GG:BB:CC:01:02:03",
            "+a:bb:cc:01:02:03",
        ] {
            assert!(s.parse::<MacAddr>().is_err(), "{s}");
        }
    }

    #[test]
    fn magic_packet_layout() {
        let mac = MacAddr([1, 2, 3, 4, 5, 6]);
        let pkt = magic_packet(mac);
        assert_eq!(&pkt[..6], &[0xFF; 6]);
        for chunk in pkt[6..].chunks(6) {
            assert_eq!(chunk, &mac.0);
        }
    }

    #[test]
    fn sends_to_loopback() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let port = rx.local_addr().unwrap().port();
        let mac = MacAddr([9, 8, 7, 6, 5, 4]);
        send(&WakeTarget {
            mac,
            broadcast: Ipv4Addr::LOCALHOST,
            port,
            source: None,
        })
        .unwrap();
        let mut buf = [0u8; 200];
        let n = rx.recv(&mut buf).unwrap();
        assert_eq!(&buf[..n], &magic_packet(mac)[..]);
    }
}
