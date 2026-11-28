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

pub(super) fn try_new_headless_demo_app(width: u32, height: u32) -> Option<Cs16App> {
    let renderer = match Renderer::new_headless(width, height) {
        Ok(r) => r,
        Err(err) => {
            if std::env::var("CS16_REQUIRE_GPU").as_deref() == Ok("1") {
                panic!("CS16_REQUIRE_GPU=1 but headless wgpu renderer failed: {err}");
            }
            eprintln!("skipping headless GPU app test: {err}");
            return None;
        }
    };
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
    Some(app)
}

pub(super) fn spawn_on_team(app: &mut Cs16App, team: &str) {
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

fn angle_diff_deg(a: f32, b: f32) -> f32 {
    (a - b + 180.0).rem_euclid(360.0) - 180.0
}

fn server_player_v_angle(app: &mut Cs16App) -> glam::Vec3 {
    let slot = app
        .session
        .local_slot()
        .expect("local player slot must be assigned");
    app.session
        .with_local_game_mut(|game| {
            game.edicts()
                .by_index(u16::from(slot) + 1)
                .map(|(_, e)| e.vars.v_angle)
        })
        .flatten()
        .expect("local player edict must exist on server")
}

/// Captures `(width, height)` passed to `winit::window::Icon::from_rgba` via its built-in
/// `tracing::debug_span!("winit::Icon::from_rgba", width, height)` without touching production code.
fn capture_window_icon_dims(vfs: Option<&Vfs>) -> (Option<winit::window::Icon>, Vec<(u64, u64)>) {
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing::span::{Attributes, Id, Record};
    use tracing::{Event, Metadata, Subscriber};

    #[derive(Default)]
    struct DimVisitor {
        width: Option<u64>,
        height: Option<u64>,
    }

    impl Visit for DimVisitor {
        fn record_u64(&mut self, field: &Field, value: u64) {
            match field.name() {
                "width" => self.width = Some(value),
                "height" => self.height = Some(value),
                _ => {}
            }
        }

        fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
    }

    struct CaptureSub(Arc<Mutex<Vec<(u64, u64)>>>);

    impl Subscriber for CaptureSub {
        fn enabled(&self, _metadata: &Metadata<'_>) -> bool {
            true
        }

        fn new_span(&self, span: &Attributes<'_>) -> Id {
            if span.metadata().name() == "winit::Icon::from_rgba" {
                let mut v = DimVisitor::default();
                span.record(&mut v);
                if let (Some(w), Some(h)) = (v.width, v.height) {
                    self.0.lock().unwrap().push((w, h));
                }
            }
            Id::from_u64(1)
        }

        fn record(&self, _span: &Id, _values: &Record<'_>) {}
        fn record_follows_from(&self, _span: &Id, _follows: &Id) {}
        fn event(&self, _event: &Event<'_>) {}
        fn enter(&self, _span: &Id) {}
        fn exit(&self, _span: &Id) {}
    }

    let dims = Arc::new(Mutex::new(Vec::new()));
    let sub = CaptureSub(Arc::clone(&dims));
    let icon = tracing::subscriber::with_default(sub, || load_window_icon(vfs));
    let recorded = dims.lock().unwrap().clone();
    (icon, recorded)
}

#[cfg(target_os = "windows")]
fn with_windowed_app_via_resumed<F>(width: u32, height: u32, vfs: Option<Vfs>, f: F)
where
    F: FnOnce(&mut Cs16App) + Send + 'static,
{
    use std::sync::{OnceLock, mpsc};
    use winit::application::ApplicationHandler;
    use winit::platform::pump_events::EventLoopExtPumpEvents;
    use winit::platform::windows::EventLoopBuilderExtWindows;

    type Job = Box<dyn FnOnce(&mut winit::event_loop::EventLoop<()>) + Send + 'static>;
    static EVENT_LOOP_TX: OnceLock<mpsc::Sender<Job>> = OnceLock::new();

    let tx = EVENT_LOOP_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("d4-winit-event-loop".to_string())
            .spawn(move || {
                let mut builder = winit::event_loop::EventLoop::builder();
                builder.with_any_thread(true);
                let mut event_loop = builder.build().expect("create shared winit event loop");
                while let Ok(job) = rx.recv() {
                    job(&mut event_loop);
                }
            })
            .expect("spawn winit event-loop thread");
        tx
    });

    struct ResumeOnce<'a>(&'a mut Cs16App);

    impl ApplicationHandler for ResumeOnce<'_> {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.0.runtime.is_none() {
                self.0.resumed(event_loop);
            }
        }

        fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
            if self.0.runtime.is_none() {
                self.0.resumed(event_loop);
            }
        }

        fn window_event(
            &mut self,
            _event_loop: &ActiveEventLoop,
            _window_id: winit::window::WindowId,
            _event: winit::event::WindowEvent,
        ) {
        }
    }

    let (done_tx, done_rx) = mpsc::channel::<std::thread::Result<()>>();
    tx.send(Box::new(move |event_loop| {
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let launch = LaunchConfig {
                width,
                height,
                headless: false,
                ..LaunchConfig::default()
            };
            let mut app = Cs16App::new(launch);
            app.headless_fixed_dt = Some(0.016);
            app.vfs = vfs;

            let mut handler = ResumeOnce(&mut app);
            let _ = event_loop.pump_app_events(Some(Duration::ZERO), &mut handler);
            assert!(
                app.runtime
                    .as_ref()
                    .and_then(|rt| rt.window.as_ref())
                    .is_some(),
                "Cs16App::resumed must create a real winit Window"
            );
            f(&mut app);
        }));
        let _ = done_tx.send(res);
    }))
    .expect("send job to winit event-loop thread");

    match done_rx.recv().expect("receive result from winit thread") {
        Ok(()) => {}
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

#[test]
fn gap_157_mouse_filter_single_pass_usercmd_sync_and_customaccel_mode2_exp() {
    let _gpu = cs_client::render::headless_gpu_test_lock();
    // Drive the REAL `render_and_step` loop and assert the PRODUCED usercmd viewangles
    // received by the server (`edict.v.v_angle`), not only `camera.yaw_deg`.
    let Some(mut app) = try_new_headless_demo_app(320, 240) else {
        return;
    };
    spawn_on_team(&mut app, "jointeam 2");
    app.cvars.set("cl_cmdrate", "100");
    app.cvars.set("sensitivity", "3.0");
    app.cvars.set("m_yaw", "0.022");
    app.cvars.set("m_pitch", "0.022");
    app.cvars.set("m_customaccel", "0");
    app.cvars.set("m_filter", "1");

    // Settle two zero-delta frames so prev_mouse_delta == (0, 0) and server v_angle is synced.
    app.pending_mouse_delta = (0.0, 0.0);
    app.prev_mouse_delta = (0.0, 0.0);
    app.render_and_step(None);
    app.render_and_step(None);

    let v0 = server_player_v_angle(&mut app);
    assert!(
        angle_diff_deg(v0.y, app.camera.yaw_deg).abs() < 0.02
            && (v0.x - app.camera.pitch_deg).abs() < 0.02,
        "GAP-157: baseline usercmd angles {v0:?} must match camera ({}, {})",
        app.camera.pitch_deg,
        app.camera.yaw_deg
    );

    // 1. m_filter=1 through `render_and_step`:
    //    Frame 1 with raw (20, 10) must apply 0.5x to BOTH camera AND produced usercmd same-frame.
    app.accumulate_raw_mouse_delta(20.0, 10.0);
    app.render_and_step(None);
    let v1 = server_player_v_angle(&mut app);
    let expected_half_yaw = 10.0 * 3.0 * 0.022;
    let expected_half_pitch = 5.0 * 3.0 * 0.022;
    assert!(
        angle_diff_deg(v1.y, app.camera.yaw_deg).abs() < 0.02
            && (v1.x - app.camera.pitch_deg).abs() < 0.02,
        "GAP-157: frame 1 usercmd angles {v1:?} must equal camera angles ({}, {})",
        app.camera.pitch_deg,
        app.camera.yaw_deg
    );
    let f1_yaw_delta = angle_diff_deg(v0.y, v1.y);
    let f1_pitch_delta = v1.x - v0.x;
    assert!(
        (f1_yaw_delta - expected_half_yaw).abs() < 0.02,
        "GAP-157: frame 1 usercmd yaw delta with m_filter=1 must be 0.5x ({expected_half_yaw}), got {f1_yaw_delta}"
    );
    assert!(
        (f1_pitch_delta - expected_half_pitch).abs() < 0.02,
        "GAP-157: frame 1 usercmd pitch delta with m_filter=1 must be 0.5x ({expected_half_pitch}), got {f1_pitch_delta}"
    );
    assert_eq!(
        app.pending_mouse_delta,
        (0.0, 0.0),
        "GAP-157: pending_mouse_delta must be consumed in the same frame"
    );

    // Frame 2 with zero new raw mouse movement applies the remaining 0.5x -> total 1.0x (NOT 1.5x).
    app.render_and_step(None);
    let v2 = server_player_v_angle(&mut app);
    let expected_full_yaw = 20.0 * 3.0 * 0.022;
    let expected_full_pitch = 10.0 * 3.0 * 0.022;
    assert!(
        angle_diff_deg(v2.y, app.camera.yaw_deg).abs() < 0.02
            && (v2.x - app.camera.pitch_deg).abs() < 0.02,
        "GAP-157: frame 2 usercmd angles {v2:?} must equal camera angles ({}, {})",
        app.camera.pitch_deg,
        app.camera.yaw_deg
    );
    let total_yaw_delta = angle_diff_deg(v0.y, v2.y);
    let total_pitch_delta = v2.x - v0.x;
    assert!(
        (total_yaw_delta - expected_full_yaw).abs() < 0.02,
        "GAP-157: 2-frame usercmd yaw total with m_filter=1 must be 1.0x ({expected_full_yaw}), not 1.5x (got {total_yaw_delta})"
    );
    assert!(
        (total_pitch_delta - expected_full_pitch).abs() < 0.02,
        "GAP-157: 2-frame usercmd pitch total with m_filter=1 must be 1.0x ({expected_full_pitch}), not 1.5x (got {total_pitch_delta})"
    );

    // Frame 3 with zero raw movement must produce zero additional turn and stay synced.
    app.render_and_step(None);
    let v3 = server_player_v_angle(&mut app);
    assert!(
        angle_diff_deg(v3.y, v2.y).abs() < 0.02 && (v3.x - v2.x).abs() < 0.02,
        "GAP-157: frame 3 with zero delta must not drift (v2={v2:?}, v3={v3:?})"
    );
    assert!(
        angle_diff_deg(v3.y, app.camera.yaw_deg).abs() < 0.02
            && (v3.x - app.camera.pitch_deg).abs() < 0.02,
        "GAP-157: frame 3 usercmd angles {v3:?} must equal camera angles ({}, {})",
        app.camera.pitch_deg,
        app.camera.yaw_deg
    );

    // 2. m_customaccel mode 2 through the REAL `render_and_step` path:
    //    scale=0 must produce exact mode-0 turn angle in usercmd (NOT 45.45x slower!).
    app.cvars.set("m_filter", "0");
    app.cvars.set("m_customaccel", "2");
    app.cvars.set("m_customaccel_scale", "0.0");
    app.cvars.set("m_customaccel_max", "0.0");
    app.cvars.set("m_customaccel_exponent", "1.0");
    let before_m2_zero = server_player_v_angle(&mut app);
    app.accumulate_raw_mouse_delta(100.0, 0.0);
    app.render_and_step(None);
    let after_m2_zero = server_player_v_angle(&mut app);
    let m2_zero_delta = angle_diff_deg(before_m2_zero.y, after_m2_zero.y);
    let expected_m2_zero = 100.0 * 3.0 * 0.022;
    assert!(
        angle_diff_deg(after_m2_zero.y, app.camera.yaw_deg).abs() < 0.02,
        "GAP-157: mode 2 scale=0 usercmd yaw {} must equal camera yaw {}",
        after_m2_zero.y,
        app.camera.yaw_deg
    );
    assert!(
        (m2_zero_delta - expected_m2_zero).abs() < 0.03,
        "GAP-157: mode 2 scale=0 through render_and_step must not double-multiply m_yaw (expected {expected_m2_zero}, got {m2_zero_delta})"
    );

    // 3. m_customaccel mode 2 with scale=1.0, exp=2.0 through `render_and_step`:
    //    mag = 100 * 0.022 = 2.2, pow(exp - 1.0) = 2.2^1 = 2.2 -> sens = 5.2 -> yaw = 11.44 deg.
    app.cvars.set("m_customaccel_scale", "1.0");
    app.cvars.set("m_customaccel_exponent", "2.0");
    let before_m2_exp2 = server_player_v_angle(&mut app);
    app.accumulate_raw_mouse_delta(100.0, 0.0);
    app.render_and_step(None);
    let after_m2_exp2 = server_player_v_angle(&mut app);
    let m2_exp2_delta = angle_diff_deg(before_m2_exp2.y, after_m2_exp2.y);
    let expected_m2_exp2 = 100.0 * (3.0 + 2.2) * 0.022;
    assert!(
        angle_diff_deg(after_m2_exp2.y, app.camera.yaw_deg).abs() < 0.02,
        "GAP-157: mode 2 exp=2 usercmd yaw {} must equal camera yaw {}",
        after_m2_exp2.y,
        app.camera.yaw_deg
    );
    assert!(
        (m2_exp2_delta - expected_m2_exp2).abs() < 0.03,
        "GAP-157: mode 2 exp=2 through render_and_step must weight mag by m_yaw and use pow(exp-1) (expected {expected_m2_exp2}, got {m2_exp2_delta})"
    );

    // 4. m_customaccel mode 1 exponent uses pow(exp - 1.0), NOT pow(exp), through `render_and_step`:
    //    mag = 100, exp = 1.0, scale = 0.5 -> pow(0) = 1.0 -> sens = 3.5 -> yaw = 7.7 deg
    //    (pow(exp) would give sens = 53.0 -> yaw = 116.6 deg!).
    app.cvars.set("m_customaccel", "1");
    app.cvars.set("m_customaccel_scale", "0.5");
    app.cvars.set("m_customaccel_exponent", "1.0");
    let before_m1_exp1 = server_player_v_angle(&mut app);
    app.accumulate_raw_mouse_delta(100.0, 0.0);
    app.render_and_step(None);
    let after_m1_exp1 = server_player_v_angle(&mut app);
    let m1_exp1_delta = angle_diff_deg(before_m1_exp1.y, after_m1_exp1.y);
    let expected_m1_exp1 = 100.0 * 3.5 * 0.022;
    assert!(
        angle_diff_deg(after_m1_exp1.y, app.camera.yaw_deg).abs() < 0.02,
        "GAP-157: mode 1 exp=1 usercmd yaw {} must equal camera yaw {}",
        after_m1_exp1.y,
        app.camera.yaw_deg
    );
    assert!(
        (m1_exp1_delta - expected_m1_exp1).abs() < 0.03,
        "GAP-157: mode 1 exp=1 through render_and_step must use pow(exp-1) (expected {expected_m1_exp1}, got {m1_exp1_delta})"
    );
}

#[test]
fn gap_221_window_icon_prefers_retail_game_tga_and_fallback() {
    // 1. Assert the ACTUAL window title string "Counter-Strike" from the real window-attributes
    //    builder in `Cs16App::resumed` (and preserved across map load / end_session).
    #[cfg(target_os = "windows")]
    {
        let pack = build_instant_demo_pack();
        with_windowed_app_via_resumed(320, 240, Some(pack.to_vfs()), |win_app| {
            let title_initial = win_app
                .runtime
                .as_ref()
                .and_then(|rt| rt.window.as_ref())
                .expect("real window")
                .title();
            assert_eq!(
                title_initial, "Counter-Strike",
                "GAP-221: real window-attributes builder in resumed() must set title to Counter-Strike"
            );
            win_app.start_local_map(DEMO_MAP_NAME);
            let title_in_map = win_app
                .runtime
                .as_ref()
                .and_then(|rt| rt.window.as_ref())
                .expect("real window")
                .title();
            assert_eq!(
                title_in_map, "Counter-Strike",
                "GAP-221: window title must stay Counter-Strike after map load"
            );
            win_app.end_session();
            let title_after_end = win_app
                .runtime
                .as_ref()
                .and_then(|rt| rt.window.as_ref())
                .expect("real window")
                .title();
            assert_eq!(
                title_after_end, "Counter-Strike",
                "GAP-221: window title must stay Counter-Strike after end_session"
            );
        });
    }

    // 2. Verify `load_window_icon(None)` chooses the embedded fallback icon (`fb_w x fb_h`).
    let (fb_w, fb_h, _fb_rgba) =
        decode_app_icon_rgba().expect("GAP-221: embedded fallback icon PNG must decode");
    let (icon_none, dims_none) = capture_window_icon_dims(None);
    assert!(
        icon_none.is_some(),
        "GAP-221: load_window_icon(None) must return fallback icon"
    );
    assert_eq!(
        dims_none,
        vec![(u64::from(fb_w), u64::from(fb_h))],
        "GAP-221: load_window_icon(None) must pass embedded fallback dimensions to Icon::from_rgba"
    );

    // 3. Icon source PRIORITY when BOTH `resource/game.tga` (17x19) AND `game.tga` (23x25) exist
    //    in ONE VFS: `resource/game.tga` MUST win over `game.tga` and over the embedded fallback.
    let seq = D4_TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let root =
        std::env::temp_dir().join(format!("cs16_gap221_prio_{}_{}", std::process::id(), seq));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("cstrike/resource")).unwrap();
    std::fs::write(
        root.join("cstrike/resource/game.tga"),
        make_tga_rgba(17, 19, [255, 180, 0, 255]),
    )
    .unwrap();
    std::fs::write(
        root.join("cstrike/game.tga"),
        make_tga_rgba(23, 25, [0, 180, 255, 255]),
    )
    .unwrap();

    let vfs_both = Vfs::open(&root, VfsConfig::default()).unwrap();
    let (chosen_both, dims_both) = capture_window_icon_dims(Some(&vfs_both));
    assert!(
        chosen_both.is_some(),
        "GAP-221: VFS with both icons must load"
    );
    assert_eq!(
        dims_both,
        vec![(17, 19)],
        "GAP-221: resource/game.tga (17x19) must take priority over game.tga (23x25) and fallback ({fb_w}x{fb_h})"
    );

    // 4. Remove `resource/game.tga` so ONLY `game.tga` (23x25) remains in the same VFS:
    //    `game.tga` MUST win over the embedded fallback.
    std::fs::remove_file(root.join("cstrike/resource/game.tga")).unwrap();
    let vfs_root_only = Vfs::open(&root, VfsConfig::default()).unwrap();
    let (chosen_root, dims_root) = capture_window_icon_dims(Some(&vfs_root_only));
    assert!(
        chosen_root.is_some(),
        "GAP-221: VFS with only game.tga must load"
    );
    assert_eq!(
        dims_root,
        vec![(23, 25)],
        "GAP-221: game.tga (23x25) must be chosen over embedded fallback ({fb_w}x{fb_h}) when resource/game.tga is absent"
    );
    let _ = std::fs::remove_dir_all(&root);

    // 5. Retail VFS check via Vfs::discover(None): assert exact priority-chosen icon dimensions.
    if let Some(retail_vfs) = open_retail_vfs() {
        let retail_img = cs_assets::scheme::load_image_rgba(&retail_vfs, "resource/game.tga")
            .or_else(|_| cs_assets::scheme::load_image_rgba(&retail_vfs, "game.tga"))
            .expect("GAP-221: retail cstrike/game.tga or resource/game.tga must decode");
        let (chosen_retail, dims_retail) = capture_window_icon_dims(Some(&retail_vfs));
        assert!(
            chosen_retail.is_some(),
            "GAP-221: retail game.tga must produce a valid winit Icon"
        );
        assert_eq!(
            dims_retail,
            vec![(u64::from(retail_img.width), u64::from(retail_img.height))],
            "GAP-221: retail load_window_icon must load the highest-priority retail game.tga"
        );
    }
}

#[test]
fn gap_222_backend_switch_rebuilds_egui_context_and_clears_texture_caches() {
    let _gpu = cs_client::render::headless_gpu_test_lock();
    // Drive the PRODUCTION live backend-switch path (`Options -> Video Apply` ->
    // `options_ui.video_apply_requested` -> `Cs16App::apply_video_request`) on a real windowed
    // `Cs16App` created via `Cs16App::resumed`, without rebuilding the renderer by hand.
    #[cfg(target_os = "windows")]
    {
        let pack = build_instant_demo_pack();
        with_windowed_app_via_resumed(320, 240, Some(pack.to_vfs()), |app| {
            app.cvars.set("bot_quota", "0");
            app.cvars.set("mp_freezetime", "0");
            app.cvars.set("mp_startmoney", "16000");
            app.cvars.set("mp_buy_anywhere", "1");
            app.start_local_map(DEMO_MAP_NAME);
            app.session.server_console("mp_freezetime 0");
            app.session.server_console("mp_buy_anywhere 1");
            app.session.server_console("mp_startmoney 16000");

            // 1. Populate all texture caches on the initial GPU device + egui_ctx.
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

            let initial_backend = app.active_backend_cvar.clone();
            let target_backend = if initial_backend == "dx12" {
                "auto"
            } else {
                "dx12"
            };

            // 2. Trigger the REAL production Options -> Video Apply path via `video_apply_requested`,
            //    which `render_and_step` dispatches into `Cs16App::apply_video_request`.
            app.options_ui.video_apply_requested = Some(VideoApplyRequest {
                width: 320,
                height: 240,
                fullscreen: false,
                backend: target_backend.to_string(),
            });
            app.render_and_step(None);

            // Verify `apply_video_request` actually switched the backend (did not skip or error).
            assert_eq!(
                app.active_backend_cvar, target_backend,
                "GAP-222: production apply_video_request must complete the live backend switch to {target_backend}"
            );
            // Verify `apply_video_request` invalidated stale texture/VGUI caches.
            assert!(
                app.vgui_rt.doc("resource/UI/Gap222Dummy.res").is_none(),
                "GAP-222: production apply_video_request must invalidate vgui_rt cache"
            );
            assert!(
                app.overview_tex.is_none() && app.overview_map_name.is_empty(),
                "GAP-222: production apply_video_request must clear overview_tex and overview_map_name"
            );
            {
                let rt = app.runtime.as_ref().expect("rebuilt runtime");
                assert!(
                    rt.brand_logo.is_some(),
                    "GAP-222: brand_logo must be rebuilt on the new egui_ctx"
                );
                assert!(
                    rt.vgui_bank.steam_icon.is_some(),
                    "GAP-222: vgui_bank textures must be rebuilt on the new egui_ctx"
                );
            }

            // 3. Render both menu and spawned in-game HUD frames on the new renderer without panic.
            app.menu_ui.visible = true;
            for _ in 0..3 {
                app.render_and_step(None);
            }
            spawn_on_team(app, "jointeam 2");
            for _ in 0..3 {
                app.render_and_step(None);
            }
            assert!(
                app.frame_view.alive,
                "GAP-222: player must render alive in-game on the switched renderer"
            );
        });
    }
}

#[test]
fn gap_225_dynamic_crosshair_shots_fired_decays_after_firing_stops() {
    let _gpu = cs_client::render::headless_gpu_test_lock();
    let Some(mut app) = try_new_headless_demo_app(320, 240) else {
        return;
    };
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
