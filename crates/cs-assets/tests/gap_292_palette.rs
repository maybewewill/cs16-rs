//! GAP-292: a WAD3 miptex whose palette size is 0 or > 256 must be rejected with an error, not
//! decoded (previously `palette_colors == 0` produced an empty palette and the pixel loop
//! indexed it, panicking in both the decal and the BSP/WAD miptex decoders).

use cs_assets::wad::{WadError, decode_decal_miptex, decode_miptex};

/// Build a 16x16 miptex block whose palette header claims `palette_colors` entries.
/// `palette_rgb` is the number of palette RGB triples actually present.
fn miptex(name: &str, palette_colors: u16, palette_rgb: usize) -> Vec<u8> {
    let (w, h) = (16usize, 16usize);
    let header = 40usize;
    let mip0 = w * h;
    let mip1 = (w / 2) * (h / 2);
    let mip2 = (w / 4) * (h / 4);
    let mip3 = (w / 8) * (h / 8);
    let mut d = vec![0u8; header];
    d[..name.len()].copy_from_slice(name.as_bytes());
    d[16..20].copy_from_slice(&(w as u32).to_le_bytes());
    d[20..24].copy_from_slice(&(h as u32).to_le_bytes());
    let off0 = header;
    let off1 = off0 + mip0;
    let off2 = off1 + mip1;
    let off3 = off2 + mip2;
    for (i, off) in [off0, off1, off2, off3].iter().enumerate() {
        d[24 + i * 4..28 + i * 4].copy_from_slice(&(*off as u32).to_le_bytes());
    }
    d.extend(std::iter::repeat_n(7u8, mip0 + mip1 + mip2 + mip3)); // every pixel index 7
    d.extend_from_slice(&palette_colors.to_le_bytes());
    d.extend(std::iter::repeat_n(0x40u8, palette_rgb * 3));
    d
}

#[test]
fn gap_292_zero_palette_is_rejected_by_both_decoders() {
    let m = miptex("wall", 0, 0);
    assert!(matches!(
        decode_miptex(&m),
        Err(WadError::InvalidPalette(0))
    ));
    let d = miptex("{decal", 0, 0);
    assert!(matches!(
        decode_decal_miptex(&d),
        Err(WadError::InvalidPalette(0))
    ));
}

#[test]
fn gap_292_oversized_palette_is_rejected_by_both_decoders() {
    // 257 colours declared (and present): a valid GoldSrc palette never exceeds 256.
    let m = miptex("wall", 257, 257);
    assert!(matches!(
        decode_miptex(&m),
        Err(WadError::InvalidPalette(257))
    ));
    let d = miptex("{decal", 0xFFFF, 10);
    assert!(matches!(
        decode_decal_miptex(&d),
        Err(WadError::InvalidPalette(0xFFFF))
    ));
}

#[test]
fn gap_292_valid_palettes_still_decode_including_short_tables() {
    let full = miptex("wall", 256, 256);
    let t = decode_miptex(&full).expect("256-colour palette decodes");
    assert_eq!(t.rgba.len(), 16 * 16 * 4);
    assert_eq!(&t.rgba[..4], &[0x40, 0x40, 0x40, 255]);
    // A 1-colour palette is legal; out-of-range indices clamp to it instead of panicking.
    let one = miptex("wall", 1, 1);
    let t = decode_miptex(&one).expect("1-colour palette decodes");
    assert_eq!(&t.rgba[..4], &[0x40, 0x40, 0x40, 255]);
    let dec = miptex("{decal", 1, 1);
    assert!(decode_decal_miptex(&dec).is_ok());
}
