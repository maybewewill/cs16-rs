mod common;

use common::Harness;
use cs_engine::ClientState;
use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::crypto::{com_munge2, md5_digest, md5_digest_hex};
use cs_proto48::messages::SvcMessage;
use cs_proto48::netchan::make_frag_id;
use cs_transport::{PacketTransport, PeerAddr};

const SPRAY_WAD_BZ2: &[u8] = &[
    0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0x0c, 0xe1, 0x8b, 0x9e, 0x00, 0x00,
    0x2f, 0xdf, 0xc0, 0xe6, 0xc4, 0x40, 0x40, 0x08, 0x00, 0x2c, 0x00, 0x04, 0x80, 0x00, 0xc4, 0x80,
    0x18, 0x01, 0x00, 0x00, 0x08, 0xa0, 0x00, 0x54, 0x35, 0x06, 0x80, 0x00, 0x68, 0xd0, 0x49, 0x14,
    0xf5, 0x07, 0xa4, 0x68, 0x34, 0x34, 0x58, 0xba, 0x31, 0x87, 0x20, 0x92, 0x8f, 0x4a, 0xe5, 0x82,
    0x14, 0xea, 0xf2, 0xee, 0xcc, 0x22, 0x59, 0x24, 0x71, 0x5a, 0x59, 0xa0, 0xf0, 0xbf, 0xda, 0x20,
    0x38, 0x6c, 0x35, 0x91, 0x86, 0x20, 0xf0, 0x40, 0xd0, 0xa5, 0x7c, 0x5d, 0xc9, 0x14, 0xe1, 0x42,
    0x40, 0x33, 0x86, 0x2e, 0x78,
];

fn expected_spray_wad() -> Vec<u8> {
    let (width, height) = (32u32, 32u32);
    let mip0 = (width * height) as usize;
    let mip1 = ((width / 2) * (height / 2)) as usize;
    let mip2 = ((width / 4) * (height / 4)) as usize;
    let mip3 = ((width / 8) * (height / 8)) as usize;
    let miptex_len = 40 + mip0 + mip1 + mip2 + mip3 + 2 + 256 * 3;
    let mut miptex = vec![0u8; miptex_len];
    miptex[0..6].copy_from_slice(b"{logo\0");
    miptex[16..20].copy_from_slice(&width.to_le_bytes());
    miptex[20..24].copy_from_slice(&height.to_le_bytes());
    let off0 = 40u32;
    let off1 = off0 + mip0 as u32;
    let off2 = off1 + mip1 as u32;
    let off3 = off2 + mip2 as u32;
    miptex[24..28].copy_from_slice(&off0.to_le_bytes());
    miptex[28..32].copy_from_slice(&off1.to_le_bytes());
    miptex[32..36].copy_from_slice(&off2.to_le_bytes());
    miptex[36..40].copy_from_slice(&off3.to_le_bytes());
    let pal_hdr = off3 as usize + mip3;
    miptex[pal_hdr..pal_hdr + 2].copy_from_slice(&256u16.to_le_bytes());
    let last_rgb = pal_hdr + 2 + 255 * 3;
    miptex[last_rgb..last_rgb + 3].copy_from_slice(&[0, 0, 255]);

    let dir_off = 12 + miptex.len();
    let mut wad = Vec::with_capacity(dir_off + 32);
    wad.extend_from_slice(b"WAD3");
    wad.extend_from_slice(&1u32.to_le_bytes());
    wad.extend_from_slice(&(dir_off as u32).to_le_bytes());
    wad.extend_from_slice(&miptex);
    let mut dir = [0u8; 32];
    dir[0..4].copy_from_slice(&12u32.to_le_bytes());
    dir[4..8].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[8..12].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[12] = 0x43;
    dir[16..22].copy_from_slice(b"{logo\0");
    wad.extend_from_slice(&dir);
    wad
}

fn file_stream_packet(seq: u32, idx: u16, total: u16, piece: &[u8]) -> Vec<u8> {
    let mut w = MsgWriter::new();
    w.write_u32(seq | (1 << 30));
    w.write_u32(0);
    // Stream 0 (`FRAG_NORMAL_STREAM`): absent.
    w.write_u8(0);
    // Stream 1 (`FRAG_FILE_STREAM`): present.
    w.write_u8(1);
    w.write_u32(make_frag_id(idx, total));
    w.write_u16(0);
    w.write_u16(piece.len() as u16);
    w.write_bytes(piece);
    let mut bytes = w.into_bytes();
    com_munge2(&mut bytes[8..], (seq as u8) as i32);
    bytes
}

#[test]
fn gap_020_frag_file_stream_bz2_spray_upload_decompresses_and_broadcasts() {
    let mut h = Harness::new(4);
    h.server.console_command("sv_allowupload 1");
    let mut uploader = h.add_probe("Uploader");
    let mut observer = h.add_probe("Observer");
    h.step(&mut [&mut uploader, &mut observer], 200);
    assert_eq!(h.server.client_state(0), ClientState::Active);
    assert_eq!(h.server.client_state(1), ClientState::Active);
    observer.clear_messages();

    let wad = expected_spray_wad();
    let md5 = md5_digest(&wad);
    let filename = format!("!MD5{}", md5_digest_hex(&md5));

    // Retail Build 10210 `FRAG_FILE_STREAM` per-file framing:
    // `name\0` + `"bz2\0"` + `u32 uncompressed_size` + bzip2 body.
    let mut stream = Vec::new();
    stream.extend_from_slice(filename.as_bytes());
    stream.push(0);
    stream.extend_from_slice(b"bz2\0");
    stream.extend_from_slice(&(wad.len() as u32).to_le_bytes());
    stream.extend_from_slice(SPRAY_WAD_BZ2);

    let seq = uploader.outgoing_sequence().expect("connected");
    let pkt = file_stream_packet(seq, 1, 1, &stream);
    uploader
        .transport_mut()
        .send(PeerAddr::Loopback(0), &pkt)
        .expect("send file stream");
    h.step(&mut [&mut observer], 5);

    assert!(
        h.server.customization_store().contains_md5(&md5),
        "server must decompress bz2 FRAG_FILE_STREAM spray upload and cache by MD5"
    );
    assert_eq!(
        h.server
            .customization_store()
            .get_by_md5_filename(&filename),
        Some(wad.as_slice())
    );
    let got_custom = observer.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::Customization(c) if c.player == 0 && c.md5 == Some(md5)
        )
    });
    assert!(
        got_custom,
        "observer must receive svc_customization broadcast after bz2 spray upload"
    );
}
