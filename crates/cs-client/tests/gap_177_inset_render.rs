//! GAP-177: the spectator picture-in-picture inset is a real second 3D render of the world from the
//! inset camera into its own target. Needs a GPU adapter and retail `de_dust2`; both are skipped
//! when absent unless `CS16_REQUIRE_RETAIL=1`.

use std::path::Path;

use cs_assets::bsp::BspMap;
use cs_assets::scheme::SkyboxTextures;
use cs_client::camera::Camera;
use cs_client::render::{InsetRequest, RenderSettings, Renderer, SceneDynamicData};
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

fn require() -> bool {
    std::env::var_os("CS16_REQUIRE_RETAIL").is_some_and(|v| v == "1")
}

fn open_vfs() -> Option<Vfs> {
    let explicit = std::env::var_os("CS16_GAMEDIR").map(std::path::PathBuf::from);
    if let Some(dir) = explicit.as_deref()
        && let Ok(vfs) = Vfs::open(Path::new(dir), VfsConfig::default())
    {
        return Some(vfs);
    }
    Vfs::discover(explicit.as_deref(), VfsConfig::default()).ok()
}

fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    sum as f64 / a.len().max(1) as f64
}

fn skip(why: &str) {
    assert!(!require(), "CS16_REQUIRE_RETAIL=1 but {why}");
    eprintln!("SKIPPED gap_177 inset render test: {why}");
}

#[test]
fn gap_177_inset_pass_renders_a_second_world_view_without_touching_the_main_view() {
    let Some(vfs) = open_vfs() else {
        return skip("no retail install");
    };
    let Ok(map) = BspMap::load(&vfs, "de_dust2") else {
        return skip("de_dust2 not found");
    };
    let Ok(mut renderer) = Renderer::new_headless(640, 360) else {
        return skip("no GPU adapter");
    };
    renderer.load_map(&map, &SkyboxTextures::load(&vfs, &map.skyname));

    let spawn = map
        .spawns
        .first()
        .map(|s| (s.position + Vec3::new(0.0, 0.0, 64.0), s.yaw_deg))
        .unwrap_or((Vec3::new(0.0, 0.0, 64.0), 0.0));
    let main_cam = Camera {
        position: spawn.0,
        yaw_deg: spawn.1,
        pitch_deg: 6.0,
        roll_deg: 0.0,
    };
    let inset_cam = |yaw_off: f32| Camera {
        position: spawn.0,
        yaw_deg: spawn.1 + yaw_off,
        pitch_deg: 0.0,
        roll_deg: 0.0,
    };
    let settings = RenderSettings::default();
    let (iw, ih) = (160u32, 120u32);
    assert!(renderer.ensure_inset_target(iw, ih).is_some());

    let frame = |renderer: &mut Renderer, inset: Option<InsetRequest>| {
        let scene = SceneDynamicData {
            vfs: Some(&vfs),
            inset,
            ..SceneDynamicData::default()
        };
        let stats = renderer.render_frame(
            &main_cam,
            &settings,
            &scene,
            egui::TexturesDelta::default(),
            &[],
            1.0,
            None,
        );
        assert!(stats.is_some(), "headless render_frame must succeed");
        let main_px = renderer.readback_offscreen_rgba().expect("main readback").2;
        (
            main_px,
            renderer.last_inset_stats(),
            renderer.readback_inset_rgba(),
        )
    };

    // No inset requested: no inset pass, nothing counted.
    let (main_plain, stats, _) = frame(&mut renderer, None);
    assert!(stats.is_none());
    assert_eq!(renderer.inset_frames_rendered(), 0);

    // Inset facing the spawn direction.
    let req = |yaw_off| InsetRequest {
        camera: inset_cam(yaw_off),
        width: iw,
        height: ih,
    };
    let (main_with, stats, inset_a) = frame(&mut renderer, Some(req(0.0)));
    let stats = stats.expect("inset pass counted");
    assert!(
        stats.bsp_draw_calls > 0,
        "the inset draws the world: {stats:?}"
    );
    assert_eq!(renderer.inset_frames_rendered(), 1);
    let (w, h, inset_a) = inset_a.expect("inset readback");
    assert_eq!((w, h), (iw, ih));
    // The inset holds a real picture, not the clear colour or a flat fill.
    let first = &inset_a[..4];
    assert!(
        inset_a.as_chunks::<4>().0.iter().any(|px| px[..] != *first),
        "inset target is a flat colour"
    );
    // The main view is unaffected by the inset (per-frame uniforms of the second camera must not
    // leak into the main pass).
    assert!(
        mean_abs_diff(&main_plain, &main_with) < 1e-9,
        "main view changed when an inset was rendered"
    );

    // A different inset camera produces a different picture (it is not a copy of the main view).
    let (_, _, inset_b) = frame(&mut renderer, Some(req(180.0)));
    let (_, _, inset_b) = inset_b.expect("second inset readback");
    assert!(
        mean_abs_diff(&inset_a, &inset_b) > 0.5,
        "inset picture does not follow the inset camera"
    );
    assert_eq!(renderer.inset_frames_rendered(), 2);

    // Resizing the target keeps the registered id and re-renders at the new size.
    let id_small = renderer.ensure_inset_target(iw, ih).expect("id");
    let id_big = renderer.ensure_inset_target(iw * 2, ih * 2).expect("id");
    assert_eq!(id_small, id_big, "egui texture id is stable across resizes");
}
