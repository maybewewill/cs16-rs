//! D6 behavioural regression tests for `app.rs` seams:
//! - GAP-185: weapon selector confirm on any `+attack` key, cancel on `+attack2`.
//! - GAP-158: sequential `snapshot` file names and `hud_takesshots`.

use super::gap_regress_d4_app::{spawn_on_team, try_new_headless_demo_app};
use super::*;

fn open_pistol_selector(app: &mut Cs16App) {
    app.cvars.set("hud_fastswitch", "0");
    app.select_slot(2);
    assert_eq!(
        app.weapon_buckets.active_slot,
        Some(2),
        "slot2 press must open the selector with hud_fastswitch 0"
    );
}

#[test]
fn gap_185_any_attack_key_confirms_and_attack2_cancels_the_weapon_selector() {
    let _gpu = cs_client::render::headless_gpu_test_lock();
    let Some(mut app) = try_new_headless_demo_app(320, 240) else {
        return;
    };
    spawn_on_team(&mut app, "jointeam 2");

    // Enter is bound to `+attack` by default: it confirms (does not fire).
    open_pistol_selector(&mut app);
    assert_eq!(app.cvars.bind_for_key("enter"), Some("+attack"));
    assert!(app.handle_bound_key("enter", true, None));
    assert_eq!(
        app.weapon_buckets.active_slot, None,
        "Enter confirmed the selection"
    );
    assert!(
        !app.input_state.active_actions.contains("attack"),
        "the confirming press must not also fire"
    );
    app.handle_bound_key("enter", false, None);

    // mouse2 (+attack2) cancels instead of zooming/secondary attacking.
    open_pistol_selector(&mut app);
    assert!(app.handle_bound_key("mouse2", true, None));
    assert_eq!(
        app.weapon_buckets.active_slot, None,
        "+attack2 cancelled the selector"
    );
    assert!(!app.input_state.active_actions.contains("attack2"));
    app.handle_bound_key("mouse2", false, None);

    // With no selector open, +attack2 behaves normally.
    assert!(app.handle_bound_key("mouse2", true, None));
    assert!(app.input_state.active_actions.contains("attack2"));
    app.handle_bound_key("mouse2", false, None);
}

#[test]
fn gap_187_pickup_history_life_follows_hud_drawhistory_time() {
    let _gpu = cs_client::render::headless_gpu_test_lock();
    let Some(mut app) = try_new_headless_demo_app(320, 240) else {
        return;
    };
    app.cvars.set("hud_drawhistory_time", "2");
    app.session.with_hud_mut(|h| {
        h.ammo_pickups.push_back((4, 30));
        h.item_pickups.push_back("item_kevlar".to_string());
    });
    app.collect_hud_feeds(100.0);
    assert_eq!(app.feeds.pickups.len(), 2, "{:?}", app.feeds.pickups);
    for e in &app.feeds.pickups {
        assert_eq!(e.end_time, 102.0, "cards live hud_drawhistory_time seconds");
    }
    // Default retail value is 5 seconds.
    app.cvars.set("hud_drawhistory_time", "5");
    app.session
        .with_hud_mut(|h| h.ammo_pickups.push_back((7, 10)));
    app.collect_hud_feeds(200.0);
    let fresh = app
        .feeds
        .pickups
        .iter()
        .find(|e| matches!(e.kind, PickupKind::Ammo { ammo_id: 7, .. }))
        .expect("new ammo card");
    assert_eq!(fresh.end_time, 205.0);
    // 0 hides new cards immediately.
    app.cvars.set("hud_drawhistory_time", "0");
    app.session
        .with_hud_mut(|h| h.ammo_pickups.push_back((9, 1)));
    app.collect_hud_feeds(300.0);
    assert!(
        !app.feeds
            .pickups
            .iter()
            .any(|e| matches!(e.kind, PickupKind::Ammo { ammo_id: 9, .. })),
        "0 seconds: the card is never shown"
    );
}

#[test]
fn gap_158_snapshot_names_are_sequential_map_prefixed_bmp() {
    let dir = std::env::temp_dir().join(format!("cs16_gap158_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let first = next_snapshot_path(&dir, "de_dust2");
    assert_eq!(first.file_name().unwrap(), "de_dust20000.bmp");
    std::fs::write(&first, b"x").unwrap();
    std::fs::write(dir.join("de_dust20001.bmp"), b"x").unwrap();
    assert_eq!(
        next_snapshot_path(&dir, "de_dust2").file_name().unwrap(),
        "de_dust20002.bmp"
    );
    assert_eq!(
        next_snapshot_path(&dir, "Snapshot").file_name().unwrap(),
        "Snapshot0000.bmp"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // The F5 key issues `snapshot`, which queues a sequential `.bmp` capture.
    let _gpu = cs_client::render::headless_gpu_test_lock();
    let Some(mut app) = try_new_headless_demo_app(320, 240) else {
        return;
    };
    assert_eq!(app.cvars.bind_for_key("f5"), Some("snapshot"));
    app.queue_snapshot(None);
    let queued = app.pending_screenshot.clone().expect("queued");
    let name = queued.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.ends_with("0000.bmp") || name.ends_with(".bmp"),
        "{name}"
    );
    app.queue_snapshot(Some("custom.png".to_string()));
    assert_eq!(app.pending_screenshot, Some(PathBuf::from("custom.png")));
}

#[test]
fn gap_158_hud_takesshots_takes_one_snapshot_one_second_into_the_intermission() {
    let mut f = HudFeeds::default();
    // Not in intermission: nothing, and state is reset.
    assert!(!f.intermission_shot_due(false, true, 10.0));
    // Intermission starts: arm, then fire exactly once after 1.0 s.
    assert!(!f.intermission_shot_due(true, true, 20.0));
    assert!(!f.intermission_shot_due(true, true, 20.5));
    assert!(f.intermission_shot_due(true, true, 21.0));
    assert!(
        !f.intermission_shot_due(true, true, 22.0),
        "only one shot per intermission"
    );
    // The next map re-arms.
    assert!(!f.intermission_shot_due(false, true, 30.0));
    assert!(!f.intermission_shot_due(true, true, 40.0));
    assert!(f.intermission_shot_due(true, true, 41.2));
    // Disabled cvar never fires.
    let mut off = HudFeeds::default();
    assert!(!off.intermission_shot_due(true, false, 1.0));
    assert!(!off.intermission_shot_due(true, false, 5.0));
}

#[test]
fn gap_158_hud_takesshots_reads_intermission_from_the_session_hud() {
    let _gpu = cs_client::render::headless_gpu_test_lock();
    let Some(mut app) = try_new_headless_demo_app(320, 240) else {
        return;
    };
    app.cvars.set("hud_takesshots", "1");
    app.pending_screenshot = None;
    app.session.with_hud_mut(|h| h.intermission = true);
    app.collect_hud_feeds(50.0);
    assert!(app.pending_screenshot.is_none(), "armed, not yet due");
    app.collect_hud_feeds(51.5);
    assert!(
        app.pending_screenshot.is_some(),
        "snapshot queued one second after intermission"
    );
}

#[test]
fn gap_158_video_mode_pick_matches_size_and_closest_refresh() {
    let modes = [
        (1920, 1080, 60_000),
        (1920, 1080, 144_000),
        (1920, 1080, 143_981),
        (2560, 1440, 144_000),
    ];
    assert_eq!(pick_video_mode_index(&modes, 1920, 1080, 144), Some(1));
    assert_eq!(pick_video_mode_index(&modes, 1920, 1080, 60), Some(0));
    assert_eq!(pick_video_mode_index(&modes, 1920, 1080, 75), None);
    assert_eq!(pick_video_mode_index(&modes, 1280, 720, 60), None);
}

#[test]
fn gap_158_nosound_engine_has_no_device_and_accepts_commands() {
    let mut audio = cs_client::audio::AudioEngine::new_muted();
    audio.set_snd_occlusion(true);
    assert_eq!(
        audio.dropped_commands(),
        0,
        "muted engine still accepts commands"
    );
}

#[test]
fn gap_158_game_flag_switches_the_mounted_game_directory() {
    let root = std::env::temp_dir().join(format!("cs16_gap158_game_{}", std::process::id()));
    for d in ["cstrike", "czero", "valve"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("czero/only_cz.txt"), b"cz").unwrap();
    let launch = LaunchConfig {
        gamedir: Some(root.clone()),
        game: Some("czero".to_string()),
        headless: true,
        ..LaunchConfig::default()
    };
    let app = Cs16App::new(launch);
    let vfs = app.vfs.as_ref().expect("temp game root mounts");
    assert_eq!(vfs.game_dir(), "czero");
    assert!(vfs.exists("only_cz.txt"));
    // An unknown mod keeps the default game directory instead of failing.
    let launch = LaunchConfig {
        gamedir: Some(root.clone()),
        game: Some("nomod".to_string()),
        headless: true,
        ..LaunchConfig::default()
    };
    let app = Cs16App::new(launch);
    assert_eq!(app.vfs.as_ref().unwrap().game_dir(), "cstrike");
    let _ = std::fs::remove_dir_all(&root);
}
