//! Protocol 48 packet sanity validation for the WS-to-UDP relay (prevents arbitrary UDP reflection).

use cs_transport::MAX_UDP_PACKET;

const OOB_PREFIX: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];
const SPLIT_PREFIX: [u8; 4] = [0xFE, 0xFF, 0xFF, 0xFF];

/// Client-to-server connectionless OOB message prefixes allowed across the relay.
const ALLOWED_C2S_OOB: &[&[u8]] = &[
    b"getchallenge",
    b"connect ",
    b"TSource Engine Query\0",
    b"info",
    b"players",
    b"rules",
    b"ping",
    b"details",
    b"challenge ",
    b"V",
    b"U",
    b"W",
];

/// Returns `true` if `data` is a GoldSrc connectionless `rcon ` OOB datagram.
pub fn is_rcon_oob(data: &[u8]) -> bool {
    data.len() <= MAX_UDP_PACKET
        && data.starts_with(&OOB_PREFIX)
        && data[4..].starts_with(b"rcon ")
}

/// Returns `true` only if `data` matches a valid GoldSrc Protocol 48 client datagram.
///
/// Permits `rcon ` OOB pass-through by default (matching `RelayPolicy::default().allow_rcon`);
/// use [`is_valid_c2s_protocol48_with_rcon`] when enforcing a configurable policy.
pub fn is_valid_c2s_protocol48(data: &[u8]) -> bool {
    is_valid_c2s_protocol48_with_rcon(data, true)
}

/// Like [`is_valid_c2s_protocol48`], gating `rcon ` OOB datagrams on `allow_rcon`.
pub fn is_valid_c2s_protocol48_with_rcon(data: &[u8], allow_rcon: bool) -> bool {
    if data.is_empty() || data.len() > MAX_UDP_PACKET {
        return false;
    }
    if data.starts_with(&OOB_PREFIX) {
        let body = &data[4..];
        if body.is_empty() {
            return false;
        }
        // GoldSrc / Source `A2A_PING` (`'i'` or `'i'\0`, 5 or 6 bytes exact — never arbitrary `'i'`).
        if body == b"i" || body == b"i\0" {
            return true;
        }
        if body.starts_with(b"rcon ") {
            return allow_rcon;
        }
        return ALLOWED_C2S_OOB
            .iter()
            .any(|prefix| body.starts_with(prefix));
    }
    if data.starts_with(&SPLIT_PREFIX) {
        return data.len() >= 9;
    }
    // Regular GoldSrc NetChan header requires at least 8 bytes (seq + ack).
    data.len() >= 8
}

/// Returns `true` only if `data` matches a valid GoldSrc Protocol 48 server datagram.
pub fn is_valid_s2c_protocol48(data: &[u8]) -> bool {
    if data.is_empty() || data.len() > MAX_UDP_PACKET {
        return false;
    }
    if data.starts_with(&OOB_PREFIX) {
        return data.len() >= 5;
    }
    if data.starts_with(&SPLIT_PREFIX) {
        return data.len() >= 9;
    }
    data.len() >= 8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_goldsrc_packets_and_rejects_arbitrary_udp_payloads() {
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffgetchallenge steam\n"));
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffconnect 48 1234 \"\\name\\p\""));
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffTSource Engine Query\0"));
        assert!(is_valid_c2s_protocol48(&[1, 0, 0, 0, 0, 0, 0, 0, 99]));

        // Reject arbitrary DNS/NTP/SSDP/empty/short payloads.
        assert!(!is_valid_c2s_protocol48(b""));
        assert!(!is_valid_c2s_protocol48(b"\xff\xff\xff\xffM-SEARCH * HTTP/1.1"));
        assert!(!is_valid_c2s_protocol48(&[0x17, 0x00, 0x03, 0x2a])); // monlist < 8 bytes
        assert!(!is_valid_c2s_protocol48(&vec![0xAA; MAX_UDP_PACKET + 1]));

        assert!(is_valid_s2c_protocol48(b"\xff\xff\xff\xffA00000000 123 3 1"));
        assert!(!is_valid_s2c_protocol48(&[1, 2, 3]));
    }

    #[test]
    fn gap_044_validates_a2a_ping_and_rcon_toggle_without_reflection() {
        // A2A_PING (`i` and `i\0`) allowed; arbitrary `i...` rejected to prevent UDP reflection.
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffi"));
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffi\0"));
        assert!(!is_valid_c2s_protocol48(b"\xff\xff\xff\xffinjected-payload"));

        // `rcon ` allowed by default (server still enforces rcon_password) and gated by allow_rcon.
        let rcon = b"\xff\xff\xff\xffrcon 12345 \"secret\" status";
        assert!(is_rcon_oob(rcon));
        assert!(is_valid_c2s_protocol48(rcon));
        assert!(is_valid_c2s_protocol48_with_rcon(rcon, true));
        assert!(!is_valid_c2s_protocol48_with_rcon(rcon, false));
        assert!(!is_rcon_oob(b"\xff\xff\xff\xffrcon"));
        assert!(!is_valid_c2s_protocol48(b"\xff\xff\xff\xffrcon"));
    }
}
