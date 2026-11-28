//! GoldSrc Sprite v2 (`IDSP`) decoder for HUD sprites (`640hud*.spr`, `radar640.spr`)
//! and world sprites (`muzzleflash*.spr`, `smokepuff.spr`).

use cs_vfs::Vfs;
use thiserror::Error;

use crate::bounds;

pub const SPR_MAGIC: &[u8; 4] = b"IDSP";
pub const SPR_VERSION: i32 = 2;

/// `IDSP` header `type` field, values 0..=4 as stored on disk.
///
/// Xash3D FWGS names the same values `SPR_FWD_PARALLEL_UPRIGHT`, `SPR_FACING_UPRIGHT`,
/// `SPR_FWD_PARALLEL`, `SPR_ORIENTED`, `SPR_FWD_PARALLEL_ORIENTED`
/// (`ref/gl/gl_sprite.c`, `R_DrawSpriteModel`, read 2026-11-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpriteType {
    ParallelUpright = 0,
    FacingUpright = 1,
    Parallel = 2,
    Oriented = 3,
    ParallelOriented = 4,
}

impl SpriteType {
    pub fn from_raw(raw: i32) -> Self {
        match raw {
            0 => Self::ParallelUpright,
            1 => Self::FacingUpright,
            3 => Self::Oriented,
            4 => Self::ParallelOriented,
            _ => Self::Parallel,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpriteTexFormat {
    Normal = 0,
    Additive = 1,
    IndexAlpha = 2,
    AlphaTest = 3,
}

#[derive(Debug, Error)]
pub enum SprError {
    #[error("invalid SPR header or version (expected IDSP v2)")]
    InvalidHeader,
    #[error("truncated SPR data: {0}")]
    Truncated(&'static str),
    #[error("SPR exceeds a decoder limit: {0}")]
    TooLarge(&'static str),
    #[error("VFS error: {0}")]
    Vfs(#[from] cs_vfs::VfsError),
}

#[derive(Debug, Clone)]
pub struct SpriteFrame {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// One top-level frame entry of the sprite (`ent.frame` indexes these, not the pixel frames): a
/// single image, or an `SPR_GROUP` of timed sub-frames.
#[derive(Debug, Clone, PartialEq)]
pub struct SpriteEntry {
    /// Index of the entry's first image in [`GoldSrcSprite::frames`].
    pub first: usize,
    /// Number of images (`1` for a single frame).
    pub count: usize,
    /// Cumulative end time of each sub-frame in seconds (empty for a single frame).
    pub intervals: Vec<f32>,
}

#[derive(Debug, Clone)]
pub struct GoldSrcSprite {
    pub sprite_type: SpriteType,
    pub tex_format: SpriteTexFormat,
    pub max_width: u32,
    pub max_height: u32,
    /// Every decoded image in file order (group sub-frames included).
    pub frames: Vec<SpriteFrame>,
    /// The sprite's top-level frames (`R_GetSpriteFrame` indexes these); a group is one entry.
    pub entries: Vec<SpriteEntry>,
}

impl GoldSrcSprite {
    /// Index into [`Self::frames`] of the image shown by top-level frame `entry` at `time`
    /// (`R_GetSpriteFrame`: a group cycles through its sub-frames by interval; an out-of-range
    /// `entry` clamps like the engine does).
    pub fn frame_index_at(&self, entry: usize, time: f32) -> Option<usize> {
        entry_frame_index(&self.entries, entry, time)
    }

    pub fn load(vfs: &Vfs, rel_path: &str) -> Result<Self, SprError> {
        let bytes = vfs.read_bytes(rel_path)?;
        Self::parse(&bytes)
    }

    pub fn parse(data: &[u8]) -> Result<Self, SprError> {
        if data.len() < 42 || &data[0..4] != SPR_MAGIC {
            return Err(SprError::InvalidHeader);
        }
        let version = read_i32(data, 4)?;
        if version != SPR_VERSION {
            return Err(SprError::InvalidHeader);
        }
        let sprite_type = SpriteType::from_raw(read_i32(data, 8)?);
        let tex_fmt_raw = read_i32(data, 12)?;
        let tex_format = match tex_fmt_raw {
            1 => SpriteTexFormat::Additive,
            2 => SpriteTexFormat::IndexAlpha,
            3 => SpriteTexFormat::AlphaTest,
            _ => SpriteTexFormat::Normal,
        };
        let max_width = read_i32(data, 20)?.max(1) as u32;
        let max_height = read_i32(data, 24)?.max(1) as u32;
        let num_frames = read_i32(data, 28)?.max(0) as usize;

        let pal_colors = u16::from_le_bytes([data[40], data[41]]) as usize;
        let pal_start = 42;
        let pal_end = pal_start + pal_colors * 3;
        if pal_end > data.len() {
            return Err(SprError::Truncated("palette"));
        }
        // Every frame takes at least its 4-byte group word, so a header that announces more
        // frames than the remaining bytes could hold is not trusted as an allocation size.
        let mut pixel_budget = bounds::MAX_SPRITE_PIXELS;
        let palette = &data[pal_start..pal_end];

        let mut offset = pal_end;
        let mut frames = Vec::with_capacity(bounds::capacity(data.len() - pal_end, num_frames, 20));
        let mut entries = Vec::with_capacity(frames.capacity());

        for _ in 0..num_frames {
            if offset + 4 > data.len() {
                break;
            }
            let group = read_i32(data, offset)?;
            offset += 4;
            if group == 0 {
                let (frame, next) = read_single_frame(
                    data,
                    offset,
                    palette,
                    pal_colors,
                    tex_format,
                    &mut pixel_budget,
                )?;
                entries.push(SpriteEntry {
                    first: frames.len(),
                    count: 1,
                    intervals: Vec::new(),
                });
                frames.push(frame);
                offset = next;
            } else {
                let count = read_i32(data, offset)?.max(0) as usize;
                // `count` interval floats follow the count word itself.
                if !bounds::elems_fit(data.len(), offset + 4, count, 4, 4) {
                    return Err(SprError::Truncated("group intervals"));
                }
                let intervals: Vec<f32> = (0..count)
                    .map(|i| {
                        let at = offset + 4 + i * 4;
                        f32::from_bits(read_i32(data, at).unwrap_or(0) as u32)
                    })
                    .collect();
                offset += 4 + count * 4;
                let first = frames.len();
                for _ in 0..count {
                    let (frame, next) = read_single_frame(
                        data,
                        offset,
                        palette,
                        pal_colors,
                        tex_format,
                        &mut pixel_budget,
                    )?;
                    frames.push(frame);
                    offset = next;
                }
                if count > 0 {
                    entries.push(SpriteEntry {
                        first,
                        count,
                        intervals,
                    });
                }
            }
        }

        Ok(Self {
            sprite_type,
            tex_format,
            max_width,
            max_height,
            frames,
            entries,
        })
    }
}

/// `R_GetSpriteFrame` on a list of top-level `entries`: image index for `entry` at `time`.
pub fn entry_frame_index(entries: &[SpriteEntry], entry: usize, time: f32) -> Option<usize> {
    let e = entries.get(entry.min(entries.len().checked_sub(1)?))?;
    if e.count <= 1 || e.intervals.is_empty() {
        return Some(e.first);
    }
    let full = *e.intervals.last()?;
    if !(full > 0.0 && full.is_finite() && time.is_finite()) {
        return Some(e.first);
    }
    let target = time - (time / full).floor() * full;
    let sub = e
        .intervals
        .iter()
        .take(e.count - 1)
        .position(|&end| end > target)
        .unwrap_or(e.count - 1);
    Some(e.first + sub)
}

fn read_single_frame(
    data: &[u8],
    offset: usize,
    palette: &[u8],
    pal_colors: usize,
    tex_format: SpriteTexFormat,
    pixel_budget: &mut usize,
) -> Result<(SpriteFrame, usize), SprError> {
    if !bounds::elems_fit(data.len(), offset, 1, 16, 16) {
        return Err(SprError::Truncated("frame header"));
    }
    let origin_x = read_i32(data, offset)?;
    let origin_y = read_i32(data, offset + 4)?;
    let width = read_i32(data, offset + 8)?.max(1) as usize;
    let height = read_i32(data, offset + 12)?.max(1) as usize;
    let pix_count = bounds::image_pixels(width, height)
        .ok_or(SprError::TooLarge("frame dimensions above 4096"))?;
    let pix_start = offset + 16;
    let pix_end = pix_start
        .checked_add(pix_count)
        .filter(|&end| end <= data.len())
        .ok_or(SprError::Truncated("frame pixels"))?;
    // Frames of a group are read one after another, so the file bounds their total already;
    // the budget also stops a sprite from claiming more pixels than a texture could hold.
    *pixel_budget = pixel_budget
        .checked_sub(pix_count)
        .ok_or(SprError::TooLarge("sprite pixel total"))?;
    let (width, height) = (width as u32, height as u32);

    let mut rgba = Vec::with_capacity(pix_count * 4);
    let last_color_off = pal_colors.saturating_sub(1) * 3;
    for &idx in &data[pix_start..pix_end] {
        let (r, g, b) = if pal_colors > 0 {
            let ci = (idx as usize).min(pal_colors - 1);
            let p = ci * 3;
            (palette[p], palette[p + 1], palette[p + 2])
        } else {
            (255, 255, 255)
        };
        match tex_format {
            SpriteTexFormat::Additive => {
                // Luminance becomes alpha so additive sprites compose cleanly in 2D UI & 3D
                let a = r.max(g).max(b);
                rgba.extend_from_slice(&[r, g, b, a]);
            }
            SpriteTexFormat::IndexAlpha => {
                let (br, bg, bb) = if pal_colors > 0 {
                    (
                        palette[last_color_off],
                        palette[last_color_off + 1],
                        palette[last_color_off + 2],
                    )
                } else {
                    (255, 255, 255)
                };
                rgba.extend_from_slice(&[br, bg, bb, idx]);
            }
            SpriteTexFormat::AlphaTest => {
                if idx == 255 {
                    rgba.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    rgba.extend_from_slice(&[r, g, b, 255]);
                }
            }
            SpriteTexFormat::Normal => {
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
    }

    Ok((
        SpriteFrame {
            origin_x,
            origin_y,
            width,
            height,
            rgba,
        },
        pix_end,
    ))
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, SprError> {
    let arr: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(SprError::Truncated("i32"))?
        .try_into()
        .map_err(|_| SprError::Truncated("i32"))?;
    Ok(i32::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One 1x1 frame, 2-colour palette, with the given header `type` and `texFormat`.
    fn tiny_sprite(sprite_type: i32, tex_format: i32) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(SPR_MAGIC);
        for v in [SPR_VERSION, sprite_type, tex_format, 0, 1, 1, 1, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&2u16.to_le_bytes());
        d.extend_from_slice(&[10, 20, 30, 40, 50, 60]);
        d.extend_from_slice(&0i32.to_le_bytes()); // single frame
        for v in [-1i32, 1, 1, 1] {
            d.extend_from_slice(&v.to_le_bytes()); // origin x/y, width, height
        }
        d.push(0);
        d
    }

    /// A sprite whose frame list is: single frame (color 0), a 3-frame group with intervals
    /// 0.1 / 0.3 / 0.6 (colors 1, 2, 3), then another single frame (color 4).
    fn grouped_sprite() -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(SPR_MAGIC);
        for v in [SPR_VERSION, 2, 0, 0, 1, 1, 3, 0, 0] {
            // header `num_frames` is the TOP-LEVEL count (3 entries), not the image count.
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&5u16.to_le_bytes());
        for c in 0..5u8 {
            d.extend_from_slice(&[c, c, c]);
        }
        let frame = |d: &mut Vec<u8>, color: u8| {
            for v in [0i32, 0, 1, 1] {
                d.extend_from_slice(&v.to_le_bytes());
            }
            d.push(color);
        };
        d.extend_from_slice(&0i32.to_le_bytes());
        frame(&mut d, 0);
        d.extend_from_slice(&1i32.to_le_bytes()); // group
        d.extend_from_slice(&3i32.to_le_bytes());
        for t in [0.1f32, 0.3, 0.6] {
            d.extend_from_slice(&t.to_le_bytes());
        }
        frame(&mut d, 1);
        frame(&mut d, 2);
        frame(&mut d, 3);
        d.extend_from_slice(&0i32.to_le_bytes());
        frame(&mut d, 4);
        d
    }

    #[test]
    fn gap_251_spr_group_keeps_its_subframes_and_intervals() {
        let spr = GoldSrcSprite::parse(&grouped_sprite()).expect("parse grouped sprite");
        // Five images decoded, but only three top-level frames: indices are not shifted.
        assert_eq!(spr.frames.len(), 5);
        assert_eq!(spr.entries.len(), 3);
        assert_eq!(spr.entries[0].count, 1);
        assert_eq!(spr.entries[1].first, 1);
        assert_eq!(spr.entries[1].count, 3);
        assert_eq!(spr.entries[1].intervals, vec![0.1, 0.3, 0.6]);
        assert_eq!(spr.entries[2].first, 4);

        let color_at = |entry: usize, t: f32| {
            let i = spr.frame_index_at(entry, t).unwrap();
            spr.frames[i].rgba[0]
        };
        // `ent.frame 2` is the frame AFTER the group (it used to be a sub-frame of it).
        assert_eq!(color_at(0, 5.0), 0);
        assert_eq!(color_at(2, 0.0), 4);
        // The group cycles by interval and wraps at its full length (0.6 s).
        assert_eq!(color_at(1, 0.05), 1);
        assert_eq!(color_at(1, 0.2), 2);
        assert_eq!(color_at(1, 0.45), 3);
        assert_eq!(color_at(1, 0.65), 1, "wraps: 0.65 % 0.6 = 0.05");
        assert_eq!(color_at(1, 1.25), 1, "1.25 wraps twice to 0.05");
        // Out-of-range entries clamp to the last one; a bad time falls back to the first image.
        assert_eq!(color_at(99, 0.0), 4);
        assert_eq!(spr.frame_index_at(1, f32::NAN), Some(1));
    }

    #[test]
    fn header_type_is_parsed() {
        for (raw, want) in [
            (0, SpriteType::ParallelUpright),
            (1, SpriteType::FacingUpright),
            (2, SpriteType::Parallel),
            (3, SpriteType::Oriented),
            (4, SpriteType::ParallelOriented),
            (9, SpriteType::Parallel),
        ] {
            let spr = GoldSrcSprite::parse(&tiny_sprite(raw, 0)).expect("parse");
            assert_eq!(spr.sprite_type, want, "raw type {raw}");
            assert_eq!(spr.frames.len(), 1);
            assert_eq!((spr.frames[0].origin_x, spr.frames[0].origin_y), (-1, 1));
        }
    }

    #[test]
    fn index_alpha_uses_last_palette_entry_rgb_and_pixel_index_as_alpha() {
        let mut d = Vec::new();
        d.extend_from_slice(SPR_MAGIC);
        for v in [SPR_VERSION, 2, 2, 0, 2, 1, 1, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&256u16.to_le_bytes());
        for i in 0..255u8 {
            d.extend_from_slice(&[i, i, i]);
        }
        d.extend_from_slice(&[255, 255, 255]); // palette[255] = white base tint
        d.extend_from_slice(&0i32.to_le_bytes());
        for v in [-1i32, 1, 2, 1] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&[0u8, 180u8]);
        let spr = GoldSrcSprite::parse(&d).expect("parse index_alpha");
        assert_eq!(spr.tex_format, SpriteTexFormat::IndexAlpha);
        assert_eq!(&spr.frames[0].rgba[0..4], &[255, 255, 255, 0]);
        assert_eq!(&spr.frames[0].rgba[4..8], &[255, 255, 255, 180]);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn steam_blood_sprites_modulate_to_crimson_with_zero_white_puff() {
        let steam = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
        if !steam.exists() {
            return;
        }
        let Ok(vfs) = Vfs::open(steam, cs_vfs::VfsConfig::default()) else {
            return;
        };
        let pal = vfs
            .read_bytes("gfx/palette.lmp")
            .expect("valve/gfx/palette.lmp");
        assert!(pal.len() >= 768);
        // Blood ramp indices 247..=250 must be pure dark crimson in palette.lmp.
        let blood_rgb = [pal[249 * 3], pal[249 * 3 + 1], pal[249 * 3 + 2]];
        assert!(
            blood_rgb[0] > 150 && blood_rgb[1] < 10 && blood_rgb[2] < 10,
            "{blood_rgb:?}"
        );

        for path in ["sprites/bloodspray.spr", "sprites/blood.spr"] {
            let spr = GoldSrcSprite::load(&vfs, path).expect("load blood sprite");
            assert!(!spr.frames.is_empty(), "{path} has frames");
            let mut crimson_pixels = 0usize;
            let mut white_or_grey_pixels = 0usize;
            let mut transparent_pixels = 0usize;
            for px in spr.frames[0].rgba.as_chunks::<4>().0 {
                if px[3] == 0 {
                    transparent_pixels += 1;
                    continue;
                }
                let r = (u32::from(px[0]) * u32::from(blood_rgb[0]) / 255) as u8;
                let g = (u32::from(px[1]) * u32::from(blood_rgb[1]) / 255) as u8;
                let b = (u32::from(px[2]) * u32::from(blood_rgb[2]) / 255) as u8;
                if r > 100 && g < 30 && b < 30 {
                    crimson_pixels += 1;
                }
                if g >= 30 || b >= 30 {
                    white_or_grey_pixels += 1;
                }
            }
            assert!(transparent_pixels > 0, "{path} must have transparent edges");
            assert!(
                crimson_pixels > 0,
                "{path} must produce rich crimson pixels"
            );
            assert_eq!(
                white_or_grey_pixels, 0,
                "{path} must never produce white/grey pixels"
            );
        }
    }

    #[test]
    fn gap_251_spr_alphtest_makes_index_255_transparent_and_everything_else_opaque() {
        // Palette index 255 is the transparent colour of SPR_ALPHTEST sprites (`Puff*.spr`,
        // `wall_puff*.spr`, `shadow_circle.spr`). The decoder bakes it into alpha 0, and the sprite
        // shader discards alpha < 0.004 in every render mode (including `kRenderNormal`), so a
        // Normal-mode ALPHTEST sprite already alpha-tests without a per-sprite format switch.
        let mut d = Vec::new();
        d.extend_from_slice(SPR_MAGIC);
        for v in [SPR_VERSION, 2, 3, 0, 2, 1, 1, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&256u16.to_le_bytes());
        for i in 0..256u32 {
            d.extend_from_slice(&[(i % 250) as u8 + 1, 7, 9]);
        }
        d.extend_from_slice(&0i32.to_le_bytes());
        for v in [0i32, 0, 2, 1] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&[255u8, 3u8]);
        let spr = GoldSrcSprite::parse(&d).expect("parse alphtest");
        assert_eq!(spr.tex_format, SpriteTexFormat::AlphaTest);
        assert_eq!(spr.frames[0].rgba[3], 0, "index 255 is transparent");
        assert_eq!(spr.frames[0].rgba[7], 255, "other indices are opaque");
    }
}
