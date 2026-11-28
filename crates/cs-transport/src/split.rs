//! GoldSrc `-2` (`0xFFFF_FFFE`) split datagrams for transports whose path MTU is smaller than the
//! engine packets.
//!
//! A browser WebTransport session carries datagrams of roughly 1150..1172 bytes at most, while
//! the Protocol 48 netchan emits packets of up to ~1400 bytes (a 1024-byte reliable fragment plus
//! the unreliable payload). The engine answer is the split packet: `FE FF FF FF`, an `i32`
//! sequence id, one byte `index << 4 | total`, then up to `max - 9` payload bytes (ReHLDS
//! `net_ws.cpp` `NET_SendLong` / `NET_GetLong`). There is one implementation of that format, in
//! `cs-proto48` (`encode_split_packets`, `SplitPacketAssembler`, which the server's own send
//! path and the client core use too); this module only names it for transports.
//! [`split_datagram`] produces the pieces and [`SplitReassembler`] puts them back together.
//! Pure and `wasm32`-clean.

use cs_proto48::netchan::{MAX_SPLIT_CHUNKS, SPLIT_HEADER_LEN as PROTO_SPLIT_HEADER_LEN};

/// First four bytes of every split piece (`SPLIT_PACKET_HEADER`, `-2` little endian).
pub const SPLIT_MAGIC: [u8; 4] = [0xFE, 0xFF, 0xFF, 0xFF];
/// Bytes of a split piece before its payload: magic, sequence id, `index << 4 | total`.
pub const SPLIT_HEADER_LEN: usize = PROTO_SPLIT_HEADER_LEN;
/// Most pieces one packet may be split into (`total` is a 4-bit field).
pub const MAX_SPLIT_PIECES: usize = MAX_SPLIT_CHUNKS;

/// Reassembles [`split_datagram`] pieces of one peer: the engine's bounded
/// [`SplitPacketAssembler`](cs_proto48::netchan::SplitPacketAssembler) (a datagram that is not a
/// split piece is returned as is, a piece that completes its packet returns the whole packet,
/// any other piece and a malformed one return `None`).
pub type SplitReassembler = cs_proto48::netchan::SplitPacketAssembler;

/// Splits `packet` into pieces of at most `max_datagram` bytes each. `None` when `max_datagram`
/// leaves no room for payload or the packet would need more than [`MAX_SPLIT_PIECES`] pieces.
/// A packet that already fits is returned as a single unmodified piece.
pub fn split_datagram(packet: &[u8], split_seq: i32, max_datagram: usize) -> Option<Vec<Vec<u8>>> {
    cs_proto48::netchan::encode_split_packets(packet, split_seq, max_datagram)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 31 + 7) as u8).collect()
    }

    #[test]
    fn gap_280_oversized_packet_splits_to_the_path_mtu_and_reassembles_in_any_order() {
        let original = packet(1400);
        let pieces = split_datagram(&original, 77, 1150).unwrap();
        assert_eq!(pieces.len(), 2);
        assert!(pieces.iter().all(|p| p.len() <= 1150));
        assert!(pieces.iter().all(|p| p.starts_with(&SPLIT_MAGIC)));

        let mut rx = SplitReassembler::default();
        assert_eq!(rx.push(&pieces[1]), None);
        assert_eq!(rx.push(&pieces[0]), Some(original.clone()));

        // Interleaved packets with different ids do not mix.
        let other = packet(2000);
        let other_pieces = split_datagram(&other, 78, 1150).unwrap();
        let mut rx = SplitReassembler::default();
        assert_eq!(rx.push(&pieces[0]), None);
        assert_eq!(rx.push(&other_pieces[0]), None);
        assert_eq!(rx.push(&other_pieces[1]), Some(other));
        assert_eq!(rx.push(&pieces[1]), Some(original));
    }

    #[test]
    fn gap_280_small_packets_pass_through_and_hostile_pieces_are_dropped() {
        assert_eq!(
            split_datagram(b"hello", 1, 1150).unwrap(),
            vec![b"hello".to_vec()]
        );
        let mut rx = SplitReassembler::default();
        assert_eq!(rx.push(b"plain"), Some(b"plain".to_vec()));
        // Index beyond total, zero total, truncated header.
        let mut bad = SPLIT_MAGIC.to_vec();
        bad.extend_from_slice(&1i32.to_le_bytes());
        bad.push(0x32); // index 3 of total 2
        bad.push(0);
        assert_eq!(rx.push(&bad), None);
        bad[8] = 0x10; // total 0
        assert_eq!(rx.push(&bad), None);
        assert_eq!(rx.push(&SPLIT_MAGIC), None);
        // A piece whose total disagrees with the first one drops the packet.
        let a = split_datagram(&packet(3000), 5, 1150).unwrap();
        let mut liar = a[1].clone();
        liar[8] = (liar[8] & 0xF0) | 0x05;
        assert_eq!(rx.push(&a[0]), None);
        assert_eq!(rx.push(&liar), None);
        assert_eq!(rx.push(&a[1]), None);
        // Needs more than 15 pieces, or no room at all.
        assert!(split_datagram(&packet(20_000), 1, 1150).is_none());
        assert!(split_datagram(&packet(100), 1, 9).is_none());
        assert!(split_datagram(&packet(100), 1, 4).is_none());
    }

    #[test]
    fn gap_280_unfinished_packets_are_bounded() {
        let mut rx = SplitReassembler::default();
        for seq in 0..100 {
            let pieces = split_datagram(&packet(2000), seq, 1150).unwrap();
            assert_eq!(rx.push(&pieces[0]), None);
        }
        assert!(rx.in_flight_count() <= cs_proto48::netchan::MAX_SPLIT_IN_FLIGHT);
    }

    /// GAP-021: the transport split layer and the engine's `NET_SendLong` / `NET_GetLong` are
    /// the same implementation (`cs-proto48`), so their pieces are interchangeable.
    #[test]
    fn gap_021_transport_split_is_the_engine_split() {
        use cs_proto48::netchan::{SplitPacketAssembler, encode_split_packets};
        let original = packet(3000);
        assert_eq!(
            split_datagram(&original, 9, 1400),
            encode_split_packets(&original, 9, 1400)
        );
        let mut rx = SplitReassembler::default();
        let mut whole = None;
        for p in encode_split_packets(&original, 9, 1400).unwrap() {
            whole = rx.push(&p);
        }
        assert_eq!(whole, Some(original.clone()));
        let mut asm = SplitPacketAssembler::default();
        let mut whole = None;
        for p in split_datagram(&original, 10, 1150).unwrap() {
            whole = asm.push(&p);
        }
        assert_eq!(whole, Some(original));
    }
}
