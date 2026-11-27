//! Retail detail-texture mapping (`maps/<mapname>_detail.txt`, hw.dll "Loading Detail Textures...").
//!
//! Each non-comment line is `<base texture> <detail texture> <hscale> <vscale>`; the detail
//! image is `gfx/<detail texture>.tga`.

use cs_vfs::Vfs;

use crate::scheme::{RgbaImageData, load_image_rgba};

#[derive(Debug, Clone, PartialEq)]
pub struct DetailMapping {
    pub texture: String,
    pub detail: String,
    pub hscale: f32,
    pub vscale: f32,
}

/// A mapping with its decoded detail image.
#[derive(Debug, Clone)]
pub struct DetailTexture {
    pub mapping: DetailMapping,
    pub image: RgbaImageData,
}

/// Parses a `_detail.txt` file. Malformed lines are skipped.
pub fn parse_detail_txt(text: &str) -> Vec<DetailMapping> {
    text.lines()
        .filter_map(|line| {
            let line = line.split("//").next().unwrap_or("").trim();
            let mut it = line.split_whitespace();
            let texture = it.next()?;
            let detail = it.next()?;
            let hscale: f32 = it.next()?.parse().ok()?;
            let vscale: f32 = it.next()?.parse().ok()?;
            (hscale.is_finite() && vscale.is_finite() && hscale != 0.0 && vscale != 0.0).then(
                || DetailMapping {
                    texture: texture.to_string(),
                    detail: detail.to_string(),
                    hscale,
                    vscale,
                },
            )
        })
        .collect()
}

/// Loads `maps/<map>_detail.txt` and every detail image it names that exists as
/// `gfx/<detail>.tga` (missing images are skipped, as the engine only logs them).
pub fn load_detail_textures(vfs: &Vfs, map_name: &str) -> Vec<DetailTexture> {
    let base = map_name
        .trim_start_matches("maps/")
        .trim_end_matches(".bsp");
    let Ok(text) = vfs.read_string_lossy(&format!("maps/{base}_detail.txt")) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for mapping in parse_detail_txt(&text) {
        if let Ok(image) = load_image_rgba(vfs, &format!("gfx/{}.tga", mapping.detail)) {
            out.push(DetailTexture { mapping, image });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TXT: &str = "// Detail texture map file for de_x level\n// [texture name]\t[detail]\t[h]\t[v]\n\n{cstrike_le6lad\t\tdetail/dt_metal1 \t\t5.0\t\t5.0\n-0Rock\t\t\tdetail/dt_stone1\t\t10.0\t\t8.0 // trailing\nbroken line\n";

    #[test]
    fn gap_169_detail_txt_parses_retail_lines() {
        let m = parse_detail_txt(TXT);
        assert_eq!(m.len(), 2);
        assert_eq!(m[0].texture, "{cstrike_le6lad");
        assert_eq!(m[0].detail, "detail/dt_metal1");
        assert_eq!((m[0].hscale, m[0].vscale), (5.0, 5.0));
        assert_eq!((m[1].hscale, m[1].vscale), (10.0, 8.0));
    }

    #[test]
    fn gap_169_detail_images_load_from_gfx_and_missing_ones_are_skipped() {
        let mut tga = Vec::new();
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            2,
            2,
            image::Rgba([128, 128, 128, 255]),
        ))
        .write_to(&mut std::io::Cursor::new(&mut tga), image::ImageFormat::Tga)
        .unwrap();
        let vfs = Vfs::from_memory([
            ("maps/de_x_detail.txt".to_string(), TXT.as_bytes().to_vec()),
            ("gfx/detail/dt_metal1.tga".to_string(), tga),
        ]);
        let loaded = load_detail_textures(&vfs, "de_x");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].mapping.texture, "{cstrike_le6lad");
        assert_eq!((loaded[0].image.width, loaded[0].image.height), (2, 2));
        assert!(load_detail_textures(&vfs, "de_none").is_empty());
    }
}
