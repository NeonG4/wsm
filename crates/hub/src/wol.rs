//! Wake-on-LAN: the "magic packet" that wakes a sleeping or powered-off PC whose network
//! adapter is set up for it. Sent as a UDP broadcast on the hub's local network.

use std::net::UdpSocket;

/// "aa:bb:cc:dd:ee:ff" (or with dashes) → bytes.
pub fn parse_mac(mac: &str) -> Option<[u8; 6]> {
    let parts: Vec<u8> = mac.split([':', '-']).map(|p| u8::from_str_radix(p, 16)).collect::<Result<_, _>>().ok()?;
    parts.try_into().ok()
}

/// 6 × 0xFF, then the MAC repeated 16 times.
pub fn magic_packet(mac: [u8; 6]) -> [u8; 102] {
    let mut p = [0xFFu8; 102];
    for i in 0..16 {
        p[6 + i * 6..12 + i * 6].copy_from_slice(&mac);
    }
    p
}

/// Broadcast magic packets for every MAC (ports 9 and 7, the usual WoL ports).
pub fn wake(macs: &[String]) -> Result<usize, String> {
    let socket = UdpSocket::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
    socket.set_broadcast(true).map_err(|e| e.to_string())?;
    let mut sent = 0;
    for mac in macs.iter().filter_map(|m| parse_mac(m)) {
        let packet = magic_packet(mac);
        for port in [9, 7] {
            if socket.send_to(&packet, ("255.255.255.255", port)).is_ok() {
                sent += 1;
            }
        }
    }
    if sent == 0 { Err("no usable network address to wake".into()) } else { Ok(sent) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packet_layout() {
        let mac = parse_mac("AA:bb:cc:01:02:03").unwrap();
        let p = magic_packet(mac);
        assert_eq!(&p[..6], &[0xFF; 6]);
        assert_eq!(&p[6..12], &mac);
        assert_eq!(&p[96..102], &mac);
        assert_eq!(parse_mac("aa-bb-cc-01-02-03"), Some(mac));
        assert_eq!(parse_mac("nope"), None);
    }
}
