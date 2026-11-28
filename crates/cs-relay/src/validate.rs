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
];

fn is_challenge_rcon_body(body: &[u8]) -> bool {
    let trimmed = body
        .iter()
        .position(|&b| b == 0)
        .map_or(body, |end| &body[..end]);
    let Ok(text) = std::str::from_utf8(trimmed) else {
        return false;
    };
    let mut words = text.split_whitespace();
    matches!(
        (words.next(), words.next(), words.next()),
        (Some(a), Some(b), None)
            if a.eq_ignore_ascii_case("challenge") && b.eq_ignore_ascii_case("rcon")
    )
}

/// Returns `true` if `data` is a GoldSrc connectionless RCON OOB datagram (`rcon ...` or
/// `challenge rcon`, `SEC-15`).
pub fn is_rcon_oob(data: &[u8]) -> bool {
    if data.len() > MAX_UDP_PACKET || !data.starts_with(&OOB_PREFIX) {
        return false;
    }
    let body = &data[4..];
    body.starts_with(b"rcon ") || is_challenge_rcon_body(body)
}

/// Returns `true` only if `data` matches a valid GoldSrc Protocol 48 client datagram.
///
/// Denies RCON OOB pass-through by default (matching `RelayPolicy::default().allow_rcon == false`,
/// `SEC-14`); use [`is_valid_c2s_protocol48_with_rcon`] when enforcing a configurable policy.
pub fn is_valid_c2s_protocol48(data: &[u8]) -> bool {
    is_valid_c2s_protocol48_with_rcon(data, false)
}

/// Like [`is_valid_c2s_protocol48`], gating `rcon ` and `challenge rcon` OOB datagrams on
/// `allow_rcon`.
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
        // SEC-15: gate both `rcon ` and `challenge rcon` on `allow_rcon`.
        if body.starts_with(b"rcon ") || is_challenge_rcon_body(body) {
            return allow_rcon;
        }
        // SEC-15: enforce exact A2S query lengths (5 bytes bare or 9 bytes with 4-byte challenge)
        // for single-byte A2S_PLAYER ('U'), A2S_RULES ('V'), and A2S_SERVERQUERY_GETCHALLENGE ('W').
        if matches!(body[0], b'U' | b'V' | b'W') {
            return matches!(data.len(), 5 | 9);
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
        assert!(is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffgetchallenge steam\n"
        ));
        assert!(is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffconnect 48 1234 \"\\name\\p\""
        ));
        assert!(is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffTSource Engine Query\0"
        ));
        assert!(is_valid_c2s_protocol48(&[1, 0, 0, 0, 0, 0, 0, 0, 99]));

        // Reject arbitrary DNS/NTP/SSDP/empty/short payloads.
        assert!(!is_valid_c2s_protocol48(b""));
        assert!(!is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffM-SEARCH * HTTP/1.1"
        ));
        assert!(!is_valid_c2s_protocol48(&[0x17, 0x00, 0x03, 0x2a])); // monlist < 8 bytes
        assert!(!is_valid_c2s_protocol48(&vec![0xAA; MAX_UDP_PACKET + 1]));

        assert!(is_valid_s2c_protocol48(
            b"\xff\xff\xff\xffA00000000 123 3 1"
        ));
        assert!(!is_valid_s2c_protocol48(&[1, 2, 3]));
    }

    #[test]
    fn gap_044_validates_a2a_ping_and_rcon_toggle_without_reflection() {
        // A2A_PING (`i` and `i\0`) allowed; arbitrary `i...` rejected to prevent UDP reflection.
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffi"));
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffi\0"));
        assert!(!is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffinjected-payload"
        ));

        // SEC-14/15: `rcon ` and `challenge rcon` are denied by default and gated by allow_rcon.
        let rcon = b"\xff\xff\xff\xffrcon 12345 \"secret\" status";
        let ch_rcon = b"\xff\xff\xff\xffchallenge rcon\n";
        assert!(is_rcon_oob(rcon));
        assert!(is_rcon_oob(ch_rcon));
        assert!(!is_valid_c2s_protocol48(rcon));
        assert!(!is_valid_c2s_protocol48(ch_rcon));
        assert!(is_valid_c2s_protocol48_with_rcon(rcon, true));
        assert!(is_valid_c2s_protocol48_with_rcon(ch_rcon, true));
        assert!(!is_valid_c2s_protocol48_with_rcon(rcon, false));
        assert!(!is_valid_c2s_protocol48_with_rcon(ch_rcon, false));
        assert!(!is_rcon_oob(b"\xff\xff\xff\xffrcon"));
        assert!(!is_valid_c2s_protocol48(b"\xff\xff\xff\xffrcon"));
        assert!(!is_valid_c2s_protocol48_with_rcon(
            b"\xff\xff\xff\xffchallenge arbitrary",
            true
        ));

        // SEC-15: A2S single-byte queries ('U', 'V', 'W') must have exact length 5 or 9.
        assert!(is_valid_c2s_protocol48(b"\xff\xff\xff\xffW"));
        assert!(is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffU\xff\xff\xff\xff"
        ));
        assert!(is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffV\x01\x02\x03\x04"
        ));
        assert!(!is_valid_c2s_protocol48(
            b"\xff\xff\xff\xffV_arbitrary_payload_reflection"
        ));
        assert!(!is_valid_c2s_protocol48(b"\xff\xff\xff\xffU12"));
        assert!(!is_valid_c2s_protocol48(b"\xff\xff\xff\xffW123456"));
    }
}
