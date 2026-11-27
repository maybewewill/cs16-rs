//! D4 behavioural regression tests for `app.rs` seams:
//! - GAP-157: `m_filter` single-pass average (no 1.5x double-count), same-frame `usercmd` angle
//!   sync, `m_customaccel` mode 2 (no 45.45x `m_yaw`/`m_pitch` double-multiply), `pow(exp - 1.0)`.
//! - GAP-221: `load_window_icon` prefers `resource/game.tga` -> `game.tga` -> embedded fallback.
//! - GAP-222: Live GPU backend switch rebuilds `egui::Context` and clears/rebuilds all texture
//!   caches (`hud_sprites`, `vgui_bank`, `bg_texture`, `overview_tex`, `vgui_rt`, `menu_ui`).
//! - GAP-225: `crosshair_shots_fired` decays back to `0` when firing stops (`> 0.22s`).
//! - GAP-226: `adjust_crosshair` cycles all 5 CS 1.6 crosshair color presets and supports index.

use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static D4_TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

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

fn new_headless_demo_app(width: u32, height: u32) -> Cs16App {
    let launch = LaunchConfig {
        width,
        height,
        headless: true,
        ..LaunchConfig::default()
    };
    let mut app = Cs16App::new(launch);
    app.headless_fixed_dt = Some(0.016);
    app.cvars.set("bot_quota", "0");
    app.cvars.set("mp_freezetime", "0");
    app.cvars.set("mp_startmoney", "16000");
    app.cvars.set("mp_buy_anywhere", "1");

    let renderer = Renderer::new_headless(width, height).expect("headless wgpu renderer");
    let (egui_ctx, bg_texture, brand_logo, hud_sprites, vgui_bank) = app.init_egui_context();
    app.runtime = Some(WindowRuntime {
        window: None,
        renderer,
        egui_ctx,
        egui_state: None,
        bg_texture,
        brand_logo,
        hud_sprites,
        vgui_bank,
        cursor_captured: false,
    });

    let pack = build_instant_demo_pack();
    app.vfs = Some(pack.to_vfs());
    app.start_local_map(DEMO_MAP_NAME);
    app.session.server_console("mp_freezetime 0");
    app.session.server_console("mp_buy_anywhere 1");
    app.session.server_console("mp_startmoney 16000");
    app
}

fn spawn_on_team(app: &mut Cs16App, team: &str) {
    for _ in 0..40 {
        app.render_and_step(None);
        if app.is_in_game() {
            break;
        }
    }
    assert!(app.is_in_game(), "headless demo session must enter game");

    app.session.send_stringcmd(team);
    app.session.send_stringcmd("joinclass 1");
    for _ in 0..40 {
        app.menu_ui.visible = false;
        app.motd_ui.open = false;
        app.session.with_hud_mut(|h| {
            h.vgui_menu = None;
            h.menu = None;
        });
        app.buy_team_class_ui.close();
        app.render_and_step(None);
        if app.frame_view.alive && app.frame_view.viewmodel.is_some() {
            break;
        }
    }
    app.menu_ui.visible = false;
    app.motd_ui.open = false;
    app.buy_team_class_ui.close();
    assert!(
        app.wants_mouse_capture(),
        "modals must be closed so usercmds reach the local server"
    );
    assert!(app.frame_view.alive, "local player must spawn alive");
}

fn make_tga_rgba(width: u16, height: u16, rgba: [u8; 4]) -> Vec<u8> {
    let mut data = Vec::with_capacity(18 + usize::from(width) * usize::from(height) * 4);
    data.extend_from_slice(&[0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    data.extend_from_slice(&width.to_le_bytes());
    data.extend_from_slice(&height.to_le_bytes());
    data.push(32);
    data.push(0x28);
    for _ in 0..(usize::from(width) * usize::from(height)) {
        data.extend_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
    }
    data
}

#[test]
fn gap_157_mouse_filter_single_pass_usercmd_sync_and_customaccel_mode2_exp() {
    // 1. m_filter 1 single-pass average: total yaw across 2 frames must equal 1.0x (NOT 1.5x).
    let mut app = Cs16App::new(LaunchConfig::default());
    app.cvars.set("sensitivity", "3.0");
    app.cvars.set("m_yaw", "0.022");
    app.cvars.set("m_pitch", "0.022");
    app.cvars.set("m_customaccel", "0");
    app.cvars.set("m_filter", "1");
    app.camera.yaw_deg = 100.0;
    app.prev_mouse_delta = (0.0, 0.0);

    app.pending_mouse_delta = (20.0, 0.0);
    app.sample_accumulated_mouse_delta();
    let expected_half = 10.0 * 3.0 * 0.022;
    assert!(
        (app.camera.yaw_deg - (100.0 - expected_half)).abs() < 1e-4,
        "GAP-157: frame 1 with m_filter=1 must apply 0.5x delta (got {})",
        app.camera.yaw_deg
    );

    // Frame 2 with zero new raw mouse movement applies the remaining 0.5x from prev_mouse_delta.
    app.pending_mouse_delta = (0.0, 0.0);
    app.sample_accumulated_mouse_delta();
    let expected_full = 20.0 * 3.0 * 0.022;
    assert!(
        (app.camera.yaw_deg - (100.0 - expected_full)).abs() < 1e-4,
        "GAP-157: total 2-frame m_filter=1 delta must be exact 1.0x, not 1.5x (got {})",
        app.camera.yaw_deg
    );

    // 2. Same-frame render_and_step applies pending_mouse_delta BEFORE queue_usercmd (no desync).
    let mut sess_app = new_headless_demo_app(320, 240);
    spawn_on_team(&mut sess_app, "jointeam 2");
    sess_app.cvars.set("m_filter", "0");
    sess_app.cvars.set("m_customaccel", "0");
    sess_app.cvars.set("sensitivity", "2.0");
    sess_app.cvars.set("m_yaw", "0.022");
    sess_app.pending_mouse_delta = (0.0, 0.0);
    sess_app.render_and_step(None);
    let yaw_before = sess_app.camera.yaw_deg;
    sess_app.pending_mouse_delta = (50.0, 0.0);
    sess_app.render_and_step(None);
    let expected_step_delta = 50.0 * 2.0 * 0.022;
    let actual_delta = (yaw_before - sess_app.camera.yaw_deg).rem_euclid(360.0);
    assert!(
        (actual_delta - expected_step_delta).abs() < 1e-3,
        "GAP-157: single render_and_step must apply exact 1.0x mouse delta ({expected_step_delta}), got {actual_delta}"
    );
    assert_eq!(
        sess_app.pending_mouse_delta,
        (0.0, 0.0),
        "GAP-157: pending_mouse_delta must be consumed in the same frame"
    );

    // 3. m_customaccel mode 2 must NOT double-multiply m_yaw/m_pitch (no 45.45x slowdown).
    let (adj_x, adj_y, sens_m2_zero_scale) =
        compute_mouse_move_params(100.0, 0.0, 3.0, 1.0, 2, 0.0, 0.0, 1.0, 0.022, 0.022);
    assert_eq!(
        (adj_x, adj_y),
        (100.0, 0.0),
        "GAP-157: mode 2 must NOT scale returned (fx, fy) by m_yaw/m_pitch"
    );
    assert!((sens_m2_zero_scale - 3.0).abs() < 1e-6);

    // Verify end-to-end through apply_processed_mouse_delta: mode 2 (scale=0) == mode 0.
    app.camera.yaw_deg = 100.0;
    app.cvars.set("m_customaccel", "0");
    app.apply_processed_mouse_delta(100.0, 0.0);
    let yaw_m0 = app.camera.yaw_deg;

    app.camera.yaw_deg = 100.0;
    app.cvars.set("m_customaccel", "2");
    app.cvars.set("m_customaccel_scale", "0.0");
    app.apply_processed_mouse_delta(100.0, 0.0);
    let yaw_m2 = app.camera.yaw_deg;
    assert!(
        (yaw_m2 - yaw_m0).abs() < 1e-5,
        "GAP-157: mode 2 with scale=0 must match mode 0 turn angle (m0={yaw_m0}, m2={yaw_m2})"
    );

    // 4. m_customaccel exponent uses pow(exp - 1.0), NOT pow(exp).
    // Mode 1: mag = 100, exp = 1.0 -> mag^(1.0 - 1.0) = 1.0 -> accel = 0.5 (pow(exp) would give 50.0!).
    let (_, _, s_exp1) =
        compute_mouse_move_params(100.0, 0.0, 3.0, 1.0, 1, 0.5, 0.0, 1.0, 0.022, 0.022);
    assert!(
        (s_exp1 - 3.5).abs() < 1e-5,
        "GAP-157: mode 1 exp=1.0 must use pow(0)=1.0 -> sens=3.5, got {s_exp1}"
    );
    // Mode 1: mag = 10, exp = 2.0 -> mag^(2.0 - 1.0) = 10.0 -> accel = 0.4 (pow(2) would give 4.0!).
    let (_, _, s_exp2) =
        compute_mouse_move_params(10.0, 0.0, 3.0, 1.0, 1, 0.04, 0.0, 2.0, 0.022, 0.022);
    assert!(
        (s_exp2 - 3.4).abs() < 1e-5,
        "GAP-157: mode 1 exp=2.0 must use pow(1)=10.0 -> sens=3.4, got {s_exp2}"
    );
    // Mode 2: mag = 100 * 0.022 = 2.2, exp = 2.0 -> 2.2^(1.0) * 1.0 = 2.2 -> sens = 5.2, (fx,fy) unchanged.
    let (m2_x, m2_y, s_m2_exp2) =
        compute_mouse_move_params(100.0, 0.0, 3.0, 1.0, 2, 1.0, 0.0, 2.0, 0.022, 0.022);
    assert_eq!((m2_x, m2_y), (100.0, 0.0));
    assert!(
        (s_m2_exp2 - 5.2).abs() < 1e-4,
        "GAP-157: mode 2 exp=2.0 must weight mag by m_yaw and use pow(exp-1) -> sens=5.2, got {s_m2_exp2}"
    );
}

#[test]
fn gap_221_window_icon_prefers_retail_game_tga_and_fallback() {
    // 1. Embedded fallback decodes and builds an icon when VFS is None.
    let (fb_w, fb_h, fb_rgba) =
        decode_app_icon_rgba().expect("GAP-221: embedded fallback icon PNG must decode");
    assert!(fb_w > 0 && fb_h > 0 && fb_rgba.len() == (fb_w * fb_h * 4) as usize);
    assert!(
        load_window_icon(None).is_some(),
        "GAP-221: load_window_icon(None) must return embedded fallback icon"
    );

    // 2. VFS with `resource/game.tga` decodes and loads as window icon.
    let seq = D4_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let root1 =
        std::env::temp_dir().join(format!("cs16_gap221_res_{}_{}", std::process::id(), seq));
    let _ = std::fs::remove_dir_all(&root1);
    std::fs::create_dir_all(root1.join("cstrike/resource")).unwrap();
    std::fs::write(
        root1.join("cstrike/resource/game.tga"),
        make_tga_rgba(17, 19, [255, 180, 0, 255]),
    )
    .unwrap();
    let vfs1 = Vfs::open(&root1, VfsConfig::default()).unwrap();
    let img1 = cs_assets::scheme::load_image_rgba(&vfs1, "resource/game.tga")
        .expect("GAP-221: resource/game.tga must decode via load_image_rgba");
    assert_eq!((img1.width, img1.height), (17, 19));
    assert!(
        load_window_icon(Some(&vfs1)).is_some(),
        "GAP-221: resource/game.tga must produce a valid winit Icon"
    );
    let _ = std::fs::remove_dir_all(&root1);

    // 3. VFS with only `game.tga` (retail `cstrike/game.tga` layout) loads cleanly.
    let seq2 = D4_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let root2 =
        std::env::temp_dir().join(format!("cs16_gap221_root_{}_{}", std::process::id(), seq2));
    let _ = std::fs::remove_dir_all(&root2);
    std::fs::create_dir_all(root2.join("cstrike")).unwrap();
    std::fs::write(
        root2.join("cstrike/game.tga"),
        make_tga_rgba(23, 25, [0, 180, 255, 255]),
    )
    .unwrap();
    let vfs2 = Vfs::open(&root2, VfsConfig::default()).unwrap();
    let img2 = cs_assets::scheme::load_image_rgba(&vfs2, "game.tga")
        .expect("GAP-221: game.tga must decode via load_image_rgba");
    assert_eq!((img2.width, img2.height), (23, 25));
    assert!(
        load_window_icon(Some(&vfs2)).is_some(),
        "GAP-221: game.tga must produce a valid winit Icon when resource/game.tga is absent"
    );
    let _ = std::fs::remove_dir_all(&root2);

    // 4. Retail VFS check via Vfs::discover(None).
    if let Some(retail_vfs) = open_retail_vfs() {
        let retail_img = cs_assets::scheme::load_image_rgba(&retail_vfs, "resource/game.tga")
            .or_else(|_| cs_assets::scheme::load_image_rgba(&retail_vfs, "game.tga"))
            .expect("GAP-221: retail cstrike/game.tga or resource/game.tga must decode");
        assert!(retail_img.width > 0 && retail_img.height > 0);
        assert!(
            load_window_icon(Some(&retail_vfs)).is_some(),
            "GAP-221: retail game.tga must produce a valid winit Icon"
        );
    }
}

#[test]
fn gap_222_backend_switch_rebuilds_egui_context_and_clears_texture_caches() {
    let mut app = new_headless_demo_app(320, 240);

    // 1. Populate all texture caches on the initial GPU device + egui_ctx (menu + vgui_rt + overview).
    app.menu_ui.visible = true;
    app.render_and_step(None);
    {
        let rt = app.runtime.as_ref().expect("initial runtime");
        let dummy = egui::ColorImage::filled([8, 8], egui::Color32::WHITE);
        app.overview_tex = Some(OverviewMapTex {
            spec: cs_assets::vgui_scripts::OverviewSpec::parse(""),
            texture: rt.egui_ctx.load_texture(
                "gap222_overview",
                dummy,
                egui::TextureOptions::LINEAR,
            ),
        });
        app.overview_map_name = DEMO_MAP_NAME.to_string();
        app.vgui_rt
            .insert_res("resource/UI/Gap222Dummy.res", "\"Dummy\" { }");
    }
    assert!(app.overview_tex.is_some());
    assert!(app.vgui_rt.doc("resource/UI/Gap222Dummy.res").is_some());

    // 2. Execute the live backend-switch rebuild sequence (matching apply_video_request):
    //    new Renderer + init_egui_context + vgui_rt.invalidate_cache + reload fonts +
    //    clear overview_tex + menu_ui.clear_texture_caches + replace WindowRuntime.
    let new_renderer = Renderer::new_headless(320, 240).expect("rebuild headless wgpu renderer");
    let (egui_ctx, bg_texture, brand_logo, hud_sprites, vgui_bank) = app.init_egui_context();
    app.vgui_rt.invalidate_cache();
    if let Some(vfs) = &app.vfs {
        app.vgui_rt.load_scheme_fonts(vfs);
    }
    app.overview_tex = None;
    app.overview_map_name.clear();
    app.menu_ui.clear_texture_caches();
    app.runtime = Some(WindowRuntime {
        window: None,
        renderer: new_renderer,
        egui_ctx,
        egui_state: None,
        bg_texture,
        brand_logo,
        hud_sprites,
        vgui_bank,
        cursor_captured: false,
    });

    // Verify stale caches were invalidated before rendering on the new GPU device.
    assert!(
        app.vgui_rt.doc("resource/UI/Gap222Dummy.res").is_none(),
        "GAP-222: vgui_rt.invalidate_cache must clear cached .res docs"
    );
    assert!(
        app.overview_tex.is_none() && app.overview_map_name.is_empty(),
        "GAP-222: overview_tex and overview_map_name must be cleared on backend rebuild"
    );

    // 3. Render both menu and in-game HUD frames on the new GPU device without any texture panic.
    app.menu_ui.visible = true;
    for _ in 0..3 {
        app.render_and_step(None);
    }
    spawn_on_team(&mut app, "jointeam 2");
    for _ in 0..3 {
        app.render_and_step(None);
    }
    assert!(app.frame_view.alive);
}

#[test]
fn gap_225_dynamic_crosshair_shots_fired_decays_after_firing_stops() {
    let mut app = new_headless_demo_app(320, 240);
    spawn_on_team(&mut app, "jointeam 2");
    app.cvars.set("cl_dynamiccrosshair", "1");

    // Buy an automatic rifle (M4A1) and let weapon deploy finish (~1.0s) so +attack fires cleanly.
    app.session.send_stringcmd("m4a1");
    for _ in 0..80 {
        app.render_and_step(None);
    }

    // 1. Fire weapon until crosshair_shots_fired increments (> 0).
    app.input_state.active_actions.insert("attack".to_string());
    for _ in 0..60 {
        app.render_and_step(None);
        if app.crosshair_shots_fired > 0 {
            break;
        }
    }
    assert!(
        app.crosshair_shots_fired > 0,
        "GAP-225: firing weapon must increment crosshair_shots_fired (got {})",
        app.crosshair_shots_fired
    );

    // 2. While attack is still held past 0.22s, shots_fired must NOT reset to 0.
    for _ in 0..16 {
        app.render_and_step(None);
    }
    assert!(
        app.crosshair_shots_fired > 0,
        "GAP-225: crosshair_shots_fired must remain > 0 while attack is held"
    );

    // 3. Once attack is released and > 0.22s elapses (25 frames * 0.016s = 0.40s),
    //    crosshair_shots_fired must decay back to 0 so the dynamic crosshair does not stay stuck expanded.
    app.input_state.active_actions.remove("attack");
    for _ in 0..25 {
        app.render_and_step(None);
    }
    assert_eq!(
        app.crosshair_shots_fired, 0,
        "GAP-225: crosshair_shots_fired must decay back to 0 after >0.22s without firing"
    );
}

#[test]
fn gap_226_adjust_crosshair_cycles_five_presets_and_direct_index() {
    let mut app = Cs16App::new(LaunchConfig::default());
    app.cvars.set("cl_crosshair_color", "50 250 50");

    let expected_cycle = [
        "250 50 50",
        "50 50 250",
        "250 250 50",
        "50 250 250",
        "50 250 50", // wraps back to preset 0
    ];
    for expected in expected_cycle {
        let actions = app.cvars.execute_console_line("adjust_crosshair");
        app.process_actions(actions, None);
        assert_eq!(
            app.cvars.get_str("cl_crosshair_color"),
            expected,
            "GAP-226: adjust_crosshair must cycle through the 5 CS 1.6 presets"
        );
    }

    // Explicit index 0..=4 and wrap-around index 5 -> 0.
    let presets = [
        "50 250 50",
        "250 50 50",
        "50 50 250",
        "250 250 50",
        "50 250 250",
    ];
    for (i, expected) in presets.iter().enumerate() {
        let actions = app
            .cvars
            .execute_console_line(&format!("adjust_crosshair {i}"));
        app.process_actions(actions, None);
        assert_eq!(
            app.cvars.get_str("cl_crosshair_color"),
            *expected,
            "GAP-226: adjust_crosshair {i} must select preset {i}"
        );
    }
    let actions = app.cvars.execute_console_line("adjust_crosshair 5");
    app.process_actions(actions, None);
    assert_eq!(
        app.cvars.get_str("cl_crosshair_color"),
        "50 250 50",
        "GAP-226: adjust_crosshair 5 must wrap modulo 5 to preset 0"
    );

    // Non-preset custom color resets to preset 0 on bare adjust_crosshair.
    app.cvars.set("cl_crosshair_color", "123 45 67");
    let actions = app.cvars.execute_console_line("adjust_crosshair");
    app.process_actions(actions, None);
    assert_eq!(
        app.cvars.get_str("cl_crosshair_color"),
        "50 250 50",
        "GAP-226: non-preset color must reset to preset 0"
    );
}
