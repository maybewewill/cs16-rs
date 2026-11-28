//! Headless Vulkan/GPU verification suite for Track 7:
//! - AMD FidelityFX Super Resolution 1.0 (`r_fsr`, EASU + RCAS, native 1.0x HUD/VGUI2)
//! - Real-Time GPU BVH Ray-Tracing (`r_rtx`, flat SAH BVH < 80 ms, shadows/reflections/GI + denoiser)
//! - 100% bit-identical vanilla GoldSrc RGB when `r_fsr 0, r_rtx 0`.

use std::path::Path;

use cs_assets::bsp::{BspMap, SURF_FLAG_WATER};
use cs_assets::scheme::SkyboxTextures;
use cs_client::camera::Camera;
use cs_client::render::fsr::{FsrConfig, FsrQuality};
use cs_client::render::rtx::RtxConfig;
use cs_client::render::{RenderSettings, Renderer, SceneDynamicData};
use cs_cvar::CVarRegistry;
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

fn open_steam_vfs() -> Option<Vfs> {
    let require = std::env::var_os("CS16_REQUIRE_RETAIL").is_some_and(|v| v == "1");
    let vfs = match std::env::var("CS16_GAMEDIR") {
        Ok(dir) if !dir.is_empty() => Vfs::open(Path::new(&dir), VfsConfig::default()).ok(),
        _ => Vfs::discover(None, VfsConfig::default()).ok(),
    };
    if vfs.is_none() {
        assert!(
            !require,
            "CS16_REQUIRE_RETAIL=1 but retail CS 1.6 assets could not be opened"
        );
        eprintln!("SKIPPED v1_fsr_rtx_test: retail CS 1.6 assets not available");
    }
    vfs
}

fn load_skybox_or_default(vfs: &Vfs, skyname: &str) -> SkyboxTextures {
    SkyboxTextures::load(vfs, skyname)
}

fn mean_abs_rgb_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let px = a.len() / 4;
    if px == 0 {
        return 0.0;
    }
    let mut sum = 0u64;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        sum += pa[0].abs_diff(pb[0]) as u64;
        sum += pa[1].abs_diff(pb[1]) as u64;
        sum += pa[2].abs_diff(pb[2]) as u64;
    }
    sum as f64 / (px as f64 * 3.0)
}

fn mean_rgb_luma(rgba: &[u8]) -> f64 {
    let px = rgba.len() / 4;
    if px == 0 {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for p in rgba.as_chunks::<4>().0 {
        sum += 0.299 * f64::from(p[0]) + 0.587 * f64::from(p[1]) + 0.114 * f64::from(p[2]);
    }
    sum / px as f64
}

fn render_validated(
    renderer: &mut Renderer,
    camera: &Camera,
    settings: &RenderSettings<'_>,
    vfs: Option<&Vfs>,
    egui_textures: egui::TexturesDelta,
    egui_jobs: &[egui::ClippedPrimitive],
) -> (u32, u32, Vec<u8>) {
    let scope = renderer
        .device
        .push_error_scope(wgpu::ErrorFilter::Validation);
    let scene = SceneDynamicData {
        vfs,
        ..SceneDynamicData::default()
    };
    let stats = renderer.render_frame(
        camera,
        settings,
        &scene,
        egui_textures,
        egui_jobs,
        1.0,
        None,
    );
    assert!(stats.is_some(), "headless render_frame must succeed");
    let err = pollster::block_on(scope.pop());
    assert!(
        err.is_none(),
        "wgpu validation error during render_frame: {err:?}"
    );
    renderer
        .readback_offscreen_rgba()
        .expect("headless offscreen readback")
}

fn dust2_outdoor_camera(map: &BspMap) -> Camera {
    let spawn = map
        .spawns
        .first()
        .map(|s| (s.position + Vec3::new(0.0, 0.0, 64.0), s.yaw_deg))
        .unwrap_or((Vec3::new(0.0, 0.0, 64.0), 0.0));
    Camera {
        position: spawn.0,
        yaw_deg: spawn.1,
        pitch_deg: 6.0,
        roll_deg: 0.0,
    }
}

fn aztec_water_camera(map: &BspMap) -> Camera {
    // Locate the centroid of the map's water geometry so the camera views real `de_aztec` water & arches.
    let mut best_center = None;
    let mut best_area = 0.0f32;
    for batch in &map.batches {
        let first = batch.first_index as usize;
        let end = first
            .saturating_add(batch.index_count as usize)
            .min(map.render_indices.len());
        let mut idx = first;
        while idx + 2 < end {
            let v0 = map.render_vertices[map.render_indices[idx] as usize];
            let v1 = map.render_vertices[map.render_indices[idx + 1] as usize];
            let v2 = map.render_vertices[map.render_indices[idx + 2] as usize];
            idx += 3;
            if (v0.flags & SURF_FLAG_WATER) == 0 {
                continue;
            }
            let p0 = Vec3::from_array(v0.position);
            let p1 = Vec3::from_array(v1.position);
            let p2 = Vec3::from_array(v2.position);
            let area = (p1 - p0).cross(p2 - p0).length() * 0.5;
            if area > best_area {
                best_area = area;
                best_center = Some((p0 + p1 + p2) / 3.0);
            }
        }
    }
    if let Some(wc) = best_center {
        let cam_pos = wc + Vec3::new(-140.0, -90.0, 95.0);
        let dir = (wc - cam_pos).normalize();
        let yaw_deg = dir.y.atan2(dir.x).to_degrees();
        let pitch_deg = (-dir.z).asin().to_degrees().clamp(-60.0, 60.0);
        Camera {
            position: cam_pos,
            yaw_deg,
            pitch_deg,
            roll_deg: 0.0,
        }
    } else {
        dust2_outdoor_camera(map)
    }
}

#[test]
fn fsr_and_rtx_cvars_default_off_and_sync_to_renderer() {
    let cvars = CVarRegistry::new_with_defaults();
    assert_eq!(cvars.get_str("r_fsr"), "0");
    assert_eq!(cvars.get_str("r_fsr_quality"), "0");
    assert_eq!(cvars.get_str("r_fsr_sharpness"), "0.2");
    assert_eq!(cvars.get_str("r_rtx"), "0");
    assert_eq!(cvars.get_str("r_rtx_shadows"), "1");
    assert_eq!(cvars.get_str("r_rtx_reflections"), "1");
    assert_eq!(cvars.get_str("r_rtx_gi"), "1");

    let _gpu = cs_client::render::headless_gpu_test_lock();
    let Ok(mut renderer) = Renderer::new_headless(320, 240) else {
        return;
    };
    renderer.sync_modern_graphics(&cvars);
    assert!(!renderer.fsr_config().enabled);
    assert!(!renderer.rtx_config().is_enabled());
}

#[test]
fn headless_gpu_fsr_1_0_and_rtx_bvh_on_steam_dust2_and_aztec() {
    let Some(vfs) = open_steam_vfs() else {
        return;
    };
    let Ok(dust2) = BspMap::load(&vfs, "de_dust2") else {
        return;
    };
    let Ok(aztec) = BspMap::load(&vfs, "de_aztec") else {
        return;
    };
    let _gpu = cs_client::render::headless_gpu_test_lock();
    let Ok(mut renderer) = Renderer::new_headless(1280, 720) else {
        return;
    };

    let settings = RenderSettings {
        time_sec: 1.5,
        ..RenderSettings::default()
    };

    // -------------------------------------------------------------------------
    // 1. Vanilla `de_dust2` (`r_fsr 0, r_rtx 0`) — zero BVH build overhead & exact parity
    // -------------------------------------------------------------------------
    let dust2_sky = load_skybox_or_default(&vfs, &dust2.skyname);
    renderer.load_map(&dust2, &dust2_sky);
    assert!(
        !renderer.rtx.has_bvh(),
        "r_rtx 0 map load must NOT build the BVH eagerly"
    );

    let dust2_cam = dust2_outdoor_camera(&dust2);
    let (w0, h0, vanilla_dust2) = render_validated(
        &mut renderer,
        &dust2_cam,
        &settings,
        Some(&vfs),
        egui::TexturesDelta::default(),
        &[],
    );
    assert_eq!((w0, h0), (1280, 720));
    assert_eq!(renderer.last_render_dimensions(), (1280, 720));
    assert!(
        mean_rgb_luma(&vanilla_dust2) > 15.0,
        "de_dust2 vanilla frame must be non-black"
    );

    // -------------------------------------------------------------------------
    // 2. FSR 1.0 (`Quality 0.67x`: 858x482 -> EASU + RCAS -> 1280x720 + crisp 1.0x HUD)
    // -------------------------------------------------------------------------
    renderer.set_fsr_config(FsrConfig {
        enabled: true,
        quality: FsrQuality::Quality,
        sharpness: 0.2,
    });
    // Paint a sharp 1280x720 native HUD bar via egui to confirm HUD renders AFTER FSR at 1.0x!
    let egui_ctx = egui::Context::default();
    let hud_raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::Vec2::new(1280.0, 720.0),
        )),
        ..Default::default()
    };
    let hud_out = egui_ctx.run_ui(hud_raw, |ui| {
        ui.painter().rect_filled(
            egui::Rect::from_min_size(egui::Pos2::new(100.0, 660.0), egui::Vec2::new(40.0, 20.0)),
            0.0,
            egui::Color32::from_rgb(255, 176, 0),
        );
    });
    let hud_jobs = egui_ctx.tessellate(hud_out.shapes, 1.0);
    let (wf, hf, fsr_dust2) = render_validated(
        &mut renderer,
        &dust2_cam,
        &settings,
        Some(&vfs),
        hud_out.textures_delta,
        &hud_jobs,
    );
    assert_eq!((wf, hf), (1280, 720));
    assert_eq!(
        renderer.last_render_dimensions(),
        (858, 482),
        "FSR Quality (0.67x) on 1280x720 must render 3D internally at 858x482"
    );
    assert!(mean_rgb_luma(&fsr_dust2) > 15.0);
    // Verify crisp native 1.0x HUD rectangle pixels at (110, 670) match exact RGB (255, 176, 0)!
    let hud_px = ((670 * 1280 + 110) * 4) as usize;
    assert_eq!(
        &fsr_dust2[hud_px..hud_px + 3],
        &[255, 176, 0],
        "2D HUD overlay must render at crisp native 1.0x after FSR upscale"
    );
    // Outside HUD region, FSR output should remain visually close to vanilla 3D scene.
    let top_half_bytes = (360 * 1280 * 4) as usize;
    let fsr_mae = mean_abs_rgb_diff(
        &fsr_dust2[..top_half_bytes],
        &vanilla_dust2[..top_half_bytes],
    );
    assert!(
        fsr_mae < 25.0,
        "FSR upscaled 3D scene should closely match vanilla scene (MAE={fsr_mae:.2})"
    );

    // -------------------------------------------------------------------------
    // 3. Real-Time GPU BVH Ray-Tracing (`r_rtx 1`) on `de_dust2`
    // -------------------------------------------------------------------------
    renderer.set_fsr_config(FsrConfig::default());
    if renderer.rtx_supported() {
        renderer.set_rtx_config(RtxConfig {
            mode: 1,
            shadows: true,
            reflections: true,
            gi: true,
        });
        let (wr, hr, rtx_dust2) = render_validated(
            &mut renderer,
            &dust2_cam,
            &settings,
            Some(&vfs),
            egui::TexturesDelta::default(),
            &[],
        );
        assert_eq!((wr, hr), (1280, 720));
        let build_ms = renderer.last_rtx_bvh_build_ms();
        let stats = renderer.rtx_bvh_stats().expect("dust2 BVH stats");
        assert!(
            build_ms < 80.0,
            "de_dust2 SAH BVH build took {build_ms:.2} ms (limit < 80 ms); stats={stats:?}"
        );
        let dust2_rtx_diff = mean_abs_rgb_diff(&rtx_dust2, &vanilla_dust2);
        let dust2_rtx_luma = mean_rgb_luma(&rtx_dust2);
        assert!(
            dust2_rtx_luma > 12.0,
            "de_dust2 RTX frame must be non-black (luma={dust2_rtx_luma:.2})"
        );
        assert!(
            dust2_rtx_diff > 2.0,
            "de_dust2 RTX sun shadows/AO must be visibly distinct from vanilla (MAE={dust2_rtx_diff:.2})"
        );

        // Combined FSR 1.0 + RTX BVH must also pass with 0 validation errors.
        renderer.set_fsr_config(FsrConfig {
            enabled: true,
            quality: FsrQuality::Quality,
            sharpness: 0.2,
        });
        let (_, _, combined_rgb) = render_validated(
            &mut renderer,
            &dust2_cam,
            &settings,
            Some(&vfs),
            egui::TexturesDelta::default(),
            &[],
        );
        assert_eq!(renderer.last_render_dimensions(), (858, 482));
        assert!(mean_rgb_luma(&combined_rgb) > 12.0);
        println!(
            "[dust2] BVH build={build_ms:.2}ms nodes={} tris={} depth={} rtx_mae={dust2_rtx_diff:.2} rtx_luma={dust2_rtx_luma:.2} fsr_mae={fsr_mae:.2}",
            stats.0, stats.1, stats.2
        );
    }

    // Disabling FSR & RTX restores 100% bit-identical vanilla output!
    renderer.set_fsr_config(FsrConfig::default());
    renderer.set_rtx_config(RtxConfig::default());
    let (_, _, vanilla_dust2_again) = render_validated(
        &mut renderer,
        &dust2_cam,
        &settings,
        Some(&vfs),
        egui::TexturesDelta::default(),
        &[],
    );
    assert_eq!(
        vanilla_dust2, vanilla_dust2_again,
        "Disabling r_fsr & r_rtx must restore 100% bit-identical vanilla GoldSrc RGB"
    );

    // -------------------------------------------------------------------------
    // 4. Real-Time GPU BVH Ray-Tracing on `de_aztec` (water reflections + shadows)
    // -------------------------------------------------------------------------
    let aztec_sky = load_skybox_or_default(&vfs, &aztec.skyname);
    renderer.load_map(&aztec, &aztec_sky);
    let aztec_cam = aztec_water_camera(&aztec);

    let (_, _, vanilla_aztec) = render_validated(
        &mut renderer,
        &aztec_cam,
        &settings,
        Some(&vfs),
        egui::TexturesDelta::default(),
        &[],
    );
    assert!(mean_rgb_luma(&vanilla_aztec) > 10.0);

    if renderer.rtx_supported() {
        renderer.set_rtx_config(RtxConfig {
            mode: 1,
            shadows: true,
            reflections: true,
            gi: true,
        });
        let (_, _, rtx_aztec_full) = render_validated(
            &mut renderer,
            &aztec_cam,
            &settings,
            Some(&vfs),
            egui::TexturesDelta::default(),
            &[],
        );
        let aztec_build_ms = renderer.last_rtx_bvh_build_ms();
        let aztec_stats = renderer.rtx_bvh_stats().expect("aztec BVH stats");
        assert!(
            aztec_build_ms < 80.0,
            "de_aztec SAH BVH build took {aztec_build_ms:.2} ms (limit < 80 ms); stats={aztec_stats:?}"
        );
        assert!(
            aztec_stats.3 > 0,
            "de_aztec BVH must classify canal water triangles (RTX_MAT_WATER)"
        );

        let aztec_rtx_diff = mean_abs_rgb_diff(&rtx_aztec_full, &vanilla_aztec);
        let aztec_rtx_luma = mean_rgb_luma(&rtx_aztec_full);
        assert!(
            aztec_rtx_luma > 10.0,
            "de_aztec RTX frame must be non-black (luma={aztec_rtx_luma:.2})"
        );
        assert!(
            aztec_rtx_diff > 2.0,
            "de_aztec RTX water reflections + shadows must be visibly distinct from vanilla (MAE={aztec_rtx_diff:.2})"
        );

        // Compare Full RTX (with water reflections) against Shadows+AO only (reflections disabled).
        renderer.set_rtx_config(RtxConfig {
            mode: 1,
            shadows: true,
            reflections: false,
            gi: true,
        });
        let (_, _, rtx_aztec_no_refl) = render_validated(
            &mut renderer,
            &aztec_cam,
            &settings,
            Some(&vfs),
            egui::TexturesDelta::default(),
            &[],
        );
        let refl_delta = mean_abs_rgb_diff(&rtx_aztec_full, &rtx_aztec_no_refl);
        assert!(
            refl_delta > 0.5,
            "de_aztec water reflections must visibly alter water pixels (delta={refl_delta:.2})"
        );
        println!(
            "[aztec] BVH build={aztec_build_ms:.2}ms nodes={} tris={} depth={} water_tris={} rtx_mae={aztec_rtx_diff:.2} refl_delta={refl_delta:.2}",
            aztec_stats.0, aztec_stats.1, aztec_stats.2, aztec_stats.3
        );
    }
}
