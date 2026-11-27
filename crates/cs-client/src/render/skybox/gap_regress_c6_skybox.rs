//! C6 fix-round-2 regression test for GAP-224:
//! Tests the real production `build_goldsrc_sky_cube()` vertex/UV builder in `skybox.rs`
//! (NOT the duplicate `goldsrc_sky_face_quads()` helper).

use super::*;
use cs_assets::scheme::{RgbaImageData, SkyboxTextures};
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

fn open_retail_vfs() -> Option<Vfs> {
    if let Ok(vfs) = Vfs::discover(None, VfsConfig::default()) {
        return Some(vfs);
    }
    if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
        panic!(
            "CS16_REQUIRE_RETAIL=1 set but Half-Life/cstrike retail assets could not be discovered"
        );
    }
    eprintln!("skipping retail check: Half-Life/cstrike retail assets not discovered");
    None
}

/// Extract `(tl, tr, br, bl)` positions directly from a 6-vertex face slice emitted by
/// `build_goldsrc_sky_cube()` using each vertex's actual `uv` coordinates.
fn extract_face_quad_from_cube_verts(face_verts: &[SkyVertex]) -> [[f32; 3]; 4] {
    assert_eq!(face_verts.len(), 6);
    let find_uv = |u: f32, v: f32| -> [f32; 3] {
        face_verts
            .iter()
            .find(|vert| (vert.uv[0] - u).abs() < 1e-6 && (vert.uv[1] - v).abs() < 1e-6)
            .unwrap_or_else(|| panic!("missing UV ({u}, {v}) in build_goldsrc_sky_cube face"))
            .position
    };
    let tl = find_uv(0.0, 0.0);
    let tr = find_uv(1.0, 0.0);
    let br = find_uv(1.0, 1.0);
    let bl = find_uv(0.0, 1.0);
    // Verify the 2 triangles use exact corners (tl, bl, br) and (tl, br, tr).
    assert_eq!(face_verts[0].position, tl);
    assert_eq!(face_verts[1].position, bl);
    assert_eq!(face_verts[2].position, br);
    assert_eq!(face_verts[3].position, tl);
    assert_eq!(face_verts[4].position, br);
    assert_eq!(face_verts[5].position, tr);
    [tl, tr, br, bl]
}

fn seam_mse(faces: &[RgbaImageData; 6], quads: &[[[f32; 3]; 4]; 6], cap_idx: usize) -> f64 {
    let edge_verts = |q: [[f32; 3]; 4], e: usize| [q[e], q[(e + 1) % 4]];
    let sample_edge = |img: &[u8], w: usize, h: usize, edge: usize, t: f32| -> [f32; 3] {
        let max_x = (w - 1) as f32;
        let max_y = (h - 1) as f32;
        let (u, v) = match edge {
            0 => (t, 0.0),
            1 => (1.0, t),
            2 => (1.0 - t, 1.0),
            _ => (0.0, 1.0 - t),
        };
        let px = (u * max_x).round() as usize;
        let py = (v * max_y).round() as usize;
        let off = (py * w + px) * 4;
        [
            f32::from(img[off]),
            f32::from(img[off + 1]),
            f32::from(img[off + 2]),
        ]
    };

    let cap = &faces[cap_idx];
    let mut sum = 0.0f64;
    let mut n = 0usize;
    for (side_idx, side) in faces.iter().enumerate().take(4) {
        for ce in 0..4 {
            let [ca, cb] = edge_verts(quads[cap_idx], ce);
            for se in 0..4 {
                let [sa, sb] = edge_verts(quads[side_idx], se);
                let same = ca == sa && cb == sb;
                let rev = ca == sb && cb == sa;
                if !same && !rev {
                    continue;
                }
                for k in 0..16 {
                    let t = k as f32 / 15.0;
                    let ts = if same { t } else { 1.0 - t };
                    let c0 = sample_edge(&cap.rgba, cap.width as usize, cap.height as usize, ce, t);
                    let c1 = sample_edge(
                        &side.rgba,
                        side.width as usize,
                        side.height as usize,
                        se,
                        ts,
                    );
                    for ch in 0..3 {
                        let d = f64::from(c0[ch] - c1[ch]);
                        sum += d * d;
                    }
                    n += 3;
                }
            }
        }
    }
    assert!(n > 0, "cap {cap_idx} must match all 4 side edges");
    sum / (n as f64)
}

#[test]
fn gap_224_build_goldsrc_sky_cube_up_and_dn_uv_seams_align_with_sides() {
    let verts = build_goldsrc_sky_cube();
    assert_eq!(verts.len(), 36, "skybox cube must have 6 faces * 6 verts");

    let quads: [[[f32; 3]; 4]; 6] =
        std::array::from_fn(|fi| extract_face_quad_from_cube_verts(&verts[fi * 6..(fi + 1) * 6]));

    // Directly pin `up` (+Z) and `dn` (-Z) UV corner mapping on `build_goldsrc_sky_cube()`:
    // `up` (face 4): TL=(-s, s, s), TR=(-s, -s, s), BR=(s, -s, s), BL=(s, s, s) (90 deg CCW).
    // `dn` (face 5): TL=(s, s, -s), TR=(s, -s, -s), BR=(-s, -s, -s), BL=(-s, s, -s) (90 deg CW).
    let s = 100.0f32;
    assert_eq!(
        quads[4],
        [[-s, s, s], [-s, -s, s], [s, -s, s], [s, s, s]],
        "build_goldsrc_sky_cube up (+Z) UV corners must match GoldSrc 90 deg CCW orientation"
    );
    assert_eq!(
        quads[5],
        [[s, s, -s], [s, -s, -s], [-s, -s, -s], [-s, s, -s]],
        "build_goldsrc_sky_cube dn (-Z) UV corners must match GoldSrc 90 deg CW orientation"
    );

    // Synthetic continuous 3D skybox cube projected onto `build_goldsrc_sky_cube()`'s own UVs.
    let w = 16usize;
    let h = 16usize;
    let synth: [RgbaImageData; 6] = std::array::from_fn(|fi| {
        let q = quads[fi];
        let mut rgba = vec![0u8; w * h * 4];
        for py in 0..h {
            let v = py as f32 / (h - 1) as f32;
            for px in 0..w {
                let u = px as f32 / (w - 1) as f32;
                let top = Vec3::from(q[0]).lerp(Vec3::from(q[1]), u);
                let bot = Vec3::from(q[3]).lerp(Vec3::from(q[2]), u);
                let p = top.lerp(bot, v).normalize();
                let off = (py * w + px) * 4;
                rgba[off] = ((p.x * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[off + 1] = ((p.y * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[off + 2] = ((p.z * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[off + 3] = 255;
            }
        }
        RgbaImageData {
            width: w as u32,
            height: h as u32,
            rgba,
        }
    });

    let mut unrotated = quads;
    unrotated[4] = [[-s, -s, s], [s, -s, s], [s, s, s], [-s, s, s]];
    unrotated[5] = [[-s, s, -s], [s, s, -s], [s, -s, -s], [-s, -s, -s]];

    assert!(seam_mse(&synth, &quads, 4) < 2.0);
    assert!(seam_mse(&synth, &quads, 5) < 2.0);
    assert!(seam_mse(&synth, &unrotated, 4) > 500.0);
    assert!(seam_mse(&synth, &unrotated, 5) > 500.0);

    // Retail skybox seam verification directly against `build_goldsrc_sky_cube()` vertices.
    if let Some(vfs) = open_retail_vfs() {
        for (name, max_up, max_dn) in [("office", 25.0, 25.0), ("desert", 30.0, 150.0)] {
            let sky = SkyboxTextures::load(&vfs, name);
            let up_mse = seam_mse(&sky.faces, &quads, 4);
            let dn_mse = seam_mse(&sky.faces, &quads, 5);
            let bad_up = seam_mse(&sky.faces, &unrotated, 4);
            let bad_dn = seam_mse(&sky.faces, &unrotated, 5);
            assert!(
                up_mse < max_up && up_mse < bad_up * 0.25,
                "{name} build_goldsrc_sky_cube up seam MSE={up_mse:.2} (unrotated={bad_up:.2})"
            );
            assert!(
                dn_mse < max_dn && dn_mse < bad_dn * 0.25,
                "{name} build_goldsrc_sky_cube dn seam MSE={dn_mse:.2} (unrotated={bad_dn:.2})"
            );
        }
    }
}
