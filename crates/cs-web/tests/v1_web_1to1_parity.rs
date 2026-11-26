//! Wave 2 Track 6 — Browser PWA (`cs-web`) 100% 1-to-1 Parity with Desktop (`cs-client`).
//!
//! Verifies:
//! 1. Physical `KeyboardEvent.code` keybinds (`KeyG` drop, `KeyB`->`Digit4`->`Digit2` buy, `F1`
//!    autobuy, `KeyT` spray, `KeyF` flashlight, `KeyO` buyequip, `KeyH` `+commandmenu`, `KeyY`
//!    chat, `Backquote` console) work identically regardless of Russian `ЙЦУКЕН` `event.key`
//!    (`"п"`, `"и"`, `"щ"`, `"ё"`, `"е"`, `"а"`, `"р"`, `"н"`).
//! 2. `ConsoleUi` opens in `cs-web`, typing `"cl_b"` populates live `m_pCompletionList`
//!    suggestions, and `Tab` cycles & completes `"cl_bob"` through `WebEguiBridge` -> `egui::RawInput`.
//! 3. All VGUI2 screens (`MainMenuUi`, `New Game` Bots tab, `ServerBrowser`, `OptionsUi` all 7 tabs,
//!    `BuyClassTeamMenuUi`, `MotdVguiUi`, `SpectatorVguiUi`, `CommandMenuUi`, `PlayerListDialogUi`,
//!    `DemoPlayerUi`, `show_scoreboard_vgui`) mount & render cleanly in `cs-web`, and
//!    `write_config_cfg()` persists custom binds + archive CVars across reload (`ConfigStorage`),
//!    alongside `config.cfg` -> `autoexec.cfg` -> `userconfig.cfg` + `autobuy.txt`.
//! 4. `WebAudioEvent` converts WAV `loop_start_sec`/`loop_end_sec` using the source WAV's
//!    `sample_rate`, keeps distant `SVC_SPAWNSTATICSOUND` loops tracked & updated per frame and
//!    stoppable via `StopChannel` (`SND_STOP`), plays & stops `media/gamestartup.mp3` gated by
//!    `MP3Volume`, handles direct-WAV + `%!MRAD_*` `SendAudio` with radar `radio_flashes`, and
//!    synthesizes `RoomDsp` (`sx_presets`) IR buffers when `room_type > 0 && !room_off` while
//!    keeping `room_type == 0` strictly dry.

use std::sync::{Arc, Mutex};

use cs_assets::scheme::{ClientVguiColors, VguiColors};
use cs_client::audio::encode_test_wav_pcm16;
use cs_client::audio::mixer::SND_FL_STOP;
use cs_client::ui::options::OptionsTab;
use cs_client::ui::screens::VguiMenuKind;
use cs_client::ui::vgui_assets::ClientPalette;
use cs_client::ui::vgui_theme::{VguiPalette, apply_vgui2_theme};
use cs_clientcore::SoundCommand;
use cs_clientcore::sound::SoundStart;
use cs_platform::ConfigStorage;
use cs_web::input_web::code_to_goldsrc;
use cs_web::state::{
    SessionMode, WebAudioEvent, WebClientState, WebUiRenderCtx, synthesize_room_ir,
};
use glam::Vec3;

#[derive(Clone, Default)]
struct SharedMemoryStorage {
    entries: Arc<Mutex<std::collections::BTreeMap<String, String>>>,
}

impl ConfigStorage for SharedMemoryStorage {
    fn load(&self, key: &str) -> Option<String> {
        self.entries.lock().ok()?.get(key).cloned()
    }

    fn save(&mut self, key: &str, value: &str) -> Result<(), String> {
        self.entries
            .lock()
            .map_err(|e| e.to_string())?
            .insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn remove(&mut self, key: &str) -> Result<(), String> {
        self.entries.lock().map_err(|e| e.to_string())?.remove(key);
        Ok(())
    }
}

fn step_n(st: &mut WebClientState, frames: usize) -> Vec<WebAudioEvent> {
    let mut out = Vec::new();
    for _ in 0..frames {
        let _ = st.step(0.01);
        out.extend(st.take_audio_events());
    }
    out
}

fn run_egui_frame(
    st: &mut WebClientState,
    ctx: &egui::Context,
    time_secs: f64,
    view: Option<&cs_client::view::FrameView>,
) -> usize {
    ctx.set_zoom_factor(1.0);
    ctx.set_pixels_per_point(1.0);
    let raw = st
        .egui_bridge
        .take_raw_input(1280.0, 720.0, time_secs, 0.016);
    assert_eq!(
        raw.viewports
            .get(&egui::ViewportId::ROOT)
            .and_then(|v| v.native_pixels_per_point),
        Some(1.0),
        "cs-web egui::RawInput must lock pixels_per_point = 1.0"
    );
    let ui_ctx = WebUiRenderCtx {
        hud_sprites: None,
        bg_texture: None,
        steam_icon: None,
        client_palette: ClientPalette::from(ClientVguiColors::default()),
        vgui_palette: VguiPalette::from(VguiColors::default()),
        view,
        gpu_adapter: "TestAdapter",
        gpu_backend: "WebGPU",
        rtx_supported: true,
        rtx_unavailable_reason: None,
    };
    let mut full_output = ctx.run_ui(raw, |ui| {
        st.draw_ui(ui.ctx(), &ui_ctx);
    });
    full_output.textures_delta.clear();
    let jobs = ctx.tessellate(full_output.shapes, full_output.pixels_per_point);
    jobs.len()
}

#[test]
fn physical_keybinds_work_identically_in_qwerty_and_russian_jcuken() {
    // 1. Canonical DOM KeyboardEvent.code -> GoldSrc bind name coverage.
    for (code, expected) in [
        ("KeyG", "g"),
        ("KeyB", "b"),
        ("KeyO", "o"),
        ("KeyT", "t"),
        ("KeyF", "f"),
        ("KeyN", "n"),
        ("KeyM", "m"),
        ("KeyZ", "z"),
        ("KeyX", "x"),
        ("KeyC", "c"),
        ("KeyY", "y"),
        ("KeyU", "u"),
        ("KeyH", "h"),
        ("Comma", ","),
        ("Period", "."),
        ("F1", "f1"),
        ("F2", "f2"),
        ("Digit0", "0"),
        ("Digit4", "4"),
        ("Tab", "tab"),
        ("Backquote", "`"),
        ("Escape", "escape"),
    ] {
        assert_eq!(
            code_to_goldsrc(code),
            Some(expected),
            "code_to_goldsrc({code}) mismatch"
        );
    }

    // 2. Live gameplay session using clean-room Instant Demo (zero Steam files required!).
    let mut st = WebClientState::default();
    st.mount_file(
        "cstrike/autobuy.txt",
        b"// Auto-buy test\nm4a1\nak47\nprimammo\nvesthelm\n".to_vec(),
    );
    st.finish_mount();
    st.unlock_audio();
    st.start_instant_demo(0)
        .expect("start_instant_demo must boot cleanly");
    st.mark_map_loaded(cs_assets::demo_pack::DEMO_MAP_NAME);
    step_n(&mut st, 15);
    assert!(
        st.wants_mouse_capture(),
        "live gameplay must want pointer lock"
    );

    // Give full money and disable freezetime so buy/drop/autobuy execute immediately.
    if let SessionMode::Local { game, .. } = &mut st.session {
        let _ = game.console("mp_startmoney 16000");
        let _ = game.console("mp_freezetime 0");
        let _ = game.console("sv_restart 1");
    }
    step_n(&mut st, 220);

    // Russian `ё` (`Backquote`) toggles console and releases pointer lock!
    assert!(st.on_key_event("Backquote", "ё", true, false, false, false, false, false));
    assert!(
        st.console_ui.open,
        "Backquote with Russian 'ё' must open console"
    );
    assert!(st.any_modal_open());
    assert!(!st.wants_mouse_capture());
    assert!(st.on_key_event("Backquote", "Ё", true, false, false, false, false, false));
    assert!(!st.console_ui.open, "second Backquote must close console");
    assert!(st.wants_mouse_capture());

    // Russian `е` (`KeyT`) fires impulse 201 (spray logo)!
    assert!(st.on_key_event("KeyT", "е", true, false, false, false, false, false));
    assert_eq!(
        st.input.pending_impulse, 201,
        "KeyT ('е') must fire impulse 201 spray"
    );
    st.input.pending_impulse = 0;

    // Russian `а` (`KeyF`) fires impulse 100 (flashlight)!
    assert!(st.on_key_event("KeyF", "а", true, false, false, false, false, false));
    assert_eq!(
        st.input.pending_impulse, 100,
        "KeyF ('а') must fire impulse 100 flashlight"
    );
    st.input.pending_impulse = 0;

    // Russian `р` (`KeyH`) opens & releases `+commandmenu`!
    assert!(st.on_key_event("KeyH", "р", true, false, false, false, false, false));
    assert!(
        st.command_menu_ui.open,
        "KeyH ('р') press must open CommandMenu"
    );
    assert!(!st.wants_mouse_capture());
    assert!(st.on_key_event("KeyH", "р", false, false, false, false, false, false));
    assert!(
        !st.command_menu_ui.open,
        "KeyH ('р') release must close CommandMenu"
    );
    assert!(st.wants_mouse_capture());

    // Russian `н` (`KeyY`) opens chat (`messagemode`), `Escape` closes it!
    assert!(st.on_key_event("KeyY", "н", true, false, false, false, false, false));
    assert!(st.chat_ui.open, "KeyY ('н') must open chat input");
    assert!(!st.wants_mouse_capture());
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.chat_ui.open);
    assert!(st.wants_mouse_capture());

    // Russian `и` (`KeyB`) -> `Digit4` -> `Digit2` buys a rifle cleanly in VGUI2 Buy menu!
    // Join Terrorist so `B-4-2` buys AK-47 (or CT where `B-4-3` buys M4A1; let's test T `B-4-2`!).
    st.exec_console("jointeam 1");
    step_n(&mut st, 8);
    st.exec_console("joinclass 1");
    step_n(&mut st, 20);
    if let SessionMode::Local { game, .. } = &mut st.session {
        let _ = game.console("sv_restart 1");
    }
    step_n(&mut st, 220);
    st.buy_team_class_ui.close();
    st.motd_ui.open = false;

    assert!(st.on_key_event("KeyB", "и", true, false, false, false, false, false));
    step_n(&mut st, 6);
    assert!(
        st.buy_team_class_ui.is_open(),
        "KeyB with Russian 'и' must open VGUI2 Buy menu"
    );
    assert!(!st.wants_mouse_capture());

    assert!(st.on_key_event("Digit4", "4", true, false, false, false, false, false));
    step_n(&mut st, 3);
    assert!(st.on_key_event("Digit2", "2", true, false, false, false, false, false));
    step_n(&mut st, 12);

    let (wid_after_buy, owned_after_buy) = match &st.session {
        SessionMode::Local { game, .. } => (
            game.connection()
                .fx()
                .hud
                .current_weapon
                .map(|w| w.weapon_id),
            game.connection().client_data().map_or(0, |d| d.weapons),
        ),
        _ => panic!("expected Local session"),
    };
    assert_eq!(
        wid_after_buy,
        Some(28),
        "Russian KeyB('и') -> Digit4 -> Digit2 must buy & equip AK-47 (id 28)"
    );
    assert_ne!(owned_after_buy & (1 << 28), 0, "player must own AK-47");

    // Verify `local_crosshair_state()` reports live AK-47 weapon id & clip.
    let (ch_wid, _ch_flags, _ch_ground, _ch_duck, _ch_spd, ch_clip) = st.local_crosshair_state();
    assert_eq!(ch_wid, 28);
    assert!(ch_clip > 0);

    // Russian `п` (`KeyG`) drops the AK-47!
    assert!(st.wants_mouse_capture());
    assert!(st.on_key_event("KeyG", "п", true, false, false, false, false, false));
    step_n(&mut st, 12);
    let owned_after_drop = match &st.session {
        SessionMode::Local { game, .. } => game.connection().client_data().map_or(0, |d| d.weapons),
        _ => panic!("expected Local session"),
    };
    assert_eq!(
        owned_after_drop & (1 << 28),
        0,
        "Russian KeyG('п') must drop AK-47 cleanly"
    );

    // `F1` autobuy (`autobuy.txt` -> `cl_setautobuy`) re-buys AK-47 on Terrorist!
    assert!(st.on_key_event("F1", "F1", true, false, false, false, false, false));
    step_n(&mut st, 12);
    let owned_after_autobuy = match &st.session {
        SessionMode::Local { game, .. } => game.connection().client_data().map_or(0, |d| d.weapons),
        _ => panic!("expected Local session"),
    };
    assert_ne!(
        owned_after_autobuy & (1 << 28),
        0,
        "F1 autobuy must re-purchase AK-47 from mounted autobuy.txt"
    );

    // Russian `щ` (`KeyO`) opens equipment buy menu (`buyequip`)!
    assert!(st.on_key_event("KeyO", "щ", true, false, false, false, false, false));
    step_n(&mut st, 6);
    assert!(
        st.buy_team_class_ui.is_open(),
        "Russian KeyO('щ') must open VGUI2 Equipment buy menu"
    );
}

#[test]
fn console_opens_populates_completion_dropdown_and_tab_completes_cl_bob() {
    let mut st = WebClientState::default();
    let _ = st.mount_instant_demo();
    let ctx = egui::Context::default();
    apply_vgui2_theme(&ctx, VguiPalette::from(VguiColors::default()));

    // Open Developer Console with physical `Backquote` (even with Russian `ё`).
    st.on_key_event("Backquote", "ё", true, false, false, false, false, false);
    assert!(st.console_ui.open);
    assert!(st.any_modal_open());

    // Warm up the first egui Area sizing pass, then render ConsoleUi with TextEdit focus active.
    let _ = run_egui_frame(&mut st, &ctx, 1.0, None);
    let jobs0 = run_egui_frame(&mut st, &ctx, 1.02, None);
    assert!(jobs0 > 0, "ConsoleUi must emit tessellated paint jobs");

    // Verify `cl_b` populates `m_pCompletionList` candidates including `cl_bob`.
    let candidates = st.cvars.completion_entries("cl_b", &st.available_maps);
    assert!(
        candidates.iter().any(|c| c.fill == "cl_bob"),
        "completion_entries(\"cl_b\") must include cl_bob, got {candidates:?}"
    );
    assert!(
        candidates.len() >= 2,
        "cl_b should yield multiple cl_bob* suggestions"
    );

    // Type "cl_b" via DOM key events through `WebEguiBridge` -> `egui::RawInput`.
    for (code, key, shift) in [
        ("KeyC", "c", false),
        ("KeyL", "l", false),
        ("Minus", "_", true),
        ("KeyB", "b", false),
    ] {
        st.on_key_event(code, key, true, false, false, shift, false, false);
        st.on_key_event(code, key, false, false, false, shift, false, false);
    }
    // Pass 1 applies TextEdit input + sizes the newly opened completion Area; pass 2 paints it.
    let _ = run_egui_frame(&mut st, &ctx, 1.05, None);
    let jobs_dropdown = run_egui_frame(&mut st, &ctx, 1.07, None);
    assert!(
        jobs_dropdown > jobs0,
        "typing \"cl_b\" must render the live m_pCompletionList popup dropdown ({jobs_dropdown} vs {jobs0})"
    );

    // Cycle `Tab` across `m_pCompletionList` (e.g. `cl_backspeed` -> `cl_bob`), then `Enter` to submit!
    let bob_idx = candidates
        .iter()
        .position(|c| c.fill == "cl_bob")
        .expect("cl_bob must be in cl_b completion list");
    let mut t = 1.10;
    for _ in 0..=bob_idx {
        st.on_key_event("Tab", "Tab", true, false, false, false, false, false);
        st.on_key_event("Tab", "Tab", false, false, false, false, false, false);
        let _ = run_egui_frame(&mut st, &ctx, t, None);
        t += 0.03;
    }

    st.on_key_event("Enter", "Enter", true, false, false, false, false, false);
    st.on_key_event("Enter", "Enter", false, false, false, false, false, false);
    let _ = run_egui_frame(&mut st, &ctx, t + 0.03, None);

    let log_text: String = st
        .cvars
        .log_lines()
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        log_text.contains("\"cl_bob\"") && log_text.contains("] cl_bob"),
        "Tab cycling + Enter on \"cl_b\" must complete & execute \"cl_bob\"; console log:\n{log_text}"
    );
}

#[test]
fn all_vgui2_screens_render_cleanly_and_config_cfg_persists_across_reload() {
    let storage = SharedMemoryStorage::default();
    let mut st = WebClientState::new(Box::new(storage.clone()));
    st.mount_file(
        "cstrike/autoexec.cfg",
        b"setinfo _web_autoexec \"ok\"\ncl_showfps \"1\"\n".to_vec(),
    );
    st.mount_file(
        "cstrike/userconfig.cfg",
        b"net_graph \"1\"\ncl_showpos \"1\"\n".to_vec(),
    );
    st.finish_mount();
    let _ = st.start_instant_demo(4);
    st.mark_map_loaded(cs_assets::demo_pack::DEMO_MAP_NAME);
    let out = st.step(0.01);
    let fv = out.view.as_ref();

    assert!(
        st.cvars.get_bool("cl_showfps"),
        "autoexec.cfg must run on VFS mount"
    );
    assert_eq!(
        st.cvars.get_i32("net_graph"),
        1,
        "userconfig.cfg must run on VFS mount"
    );
    assert!(
        st.cvars.get_bool("cl_showpos"),
        "userconfig.cfg cl_showpos must apply"
    );

    let ctx = egui::Context::default();
    apply_vgui2_theme(&ctx, VguiPalette::from(VguiColors::default()));

    // 1. MainMenuUi + New Game (Bots tab) + ServerBrowser
    st.menu_ui.visible = true;
    st.menu_ui.open_new_game_bots_tab();
    assert!(run_egui_frame(&mut st, &ctx, 2.0, fv) > 0);
    st.menu_ui.new_game_open = false;
    st.menu_ui.find_servers_open = true;
    st.menu_ui.server_browser.open = true;
    assert!(run_egui_frame(&mut st, &ctx, 2.05, fv) > 0);
    st.menu_ui.find_servers_open = false;
    st.menu_ui.visible = false;

    // 2. OptionsUi (all 7 tabs!)
    st.options_ui.open = true;
    for (idx, tab) in [
        OptionsTab::Multiplayer,
        OptionsTab::Keyboard,
        OptionsTab::Mouse,
        OptionsTab::Audio,
        OptionsTab::Video,
        OptionsTab::Voice,
        OptionsTab::Lock,
    ]
    .into_iter()
    .enumerate()
    {
        st.options_ui.tab = tab;
        let jobs = run_egui_frame(&mut st, &ctx, 2.1 + idx as f64 * 0.02, fv);
        assert!(jobs > 0, "OptionsUi tab {tab:?} must render cleanly");
    }
    st.options_ui.open = false;

    // 3. BuyClassTeamMenuUi + MotdVguiUi + SpectatorVguiUi + CommandMenuUi + PlayerListDialogUi + DemoPlayerUi + Scoreboard
    st.buy_team_class_ui.open_kind(VguiMenuKind::Buy, true);
    assert!(run_egui_frame(&mut st, &ctx, 2.5, fv) > 0);
    st.buy_team_class_ui.close();

    st.motd_ui.open = true;
    assert!(run_egui_frame(&mut st, &ctx, 2.55, fv) > 0);
    st.motd_ui.open = false;

    st.command_menu_ui.set_open(true);
    assert!(run_egui_frame(&mut st, &ctx, 2.6, fv) > 0);
    st.command_menu_ui.set_open(false);

    st.player_list_ui.open = true;
    assert!(run_egui_frame(&mut st, &ctx, 2.65, fv) > 0);
    st.player_list_ui.open = false;

    st.demo_player_ui.open = true;
    assert!(run_egui_frame(&mut st, &ctx, 2.7, fv) > 0);
    st.demo_player_ui.open = false;

    st.spectator_ui.menu_visible = true;
    st.input.apply_action_input("showscores", true);
    assert!(run_egui_frame(&mut st, &ctx, 2.75, fv) > 0);
    st.input.apply_action_input("showscores", false);

    // 4. Full `write_config_cfg()` persistence across reload (custom binds + archive CVars).
    st.exec_console("name \"WebParityTester\"");
    st.exec_console("sensitivity \"1.85\"");
    st.exec_console("cl_crosshair_size \"small\"");
    st.exec_console("bind \"mouse4\" \"+voicerecord\"");
    st.exec_console("bind \"f5\" \"say gg\"");
    st.save_config();

    let serialized = st.write_config_cfg();
    assert!(serialized.contains("bind \"mouse4\" \"+voicerecord\""));
    assert!(serialized.contains("bind \"f5\" \"say gg\""));
    assert!(serialized.contains("name \"WebParityTester\""));
    assert!(serialized.contains("sensitivity \"1.85\""));

    // Reload a fresh `WebClientState` backed by the same `ConfigStorage` + VFS with conflicting default config.cfg.
    let mut reloaded = WebClientState::new(Box::new(storage));
    reloaded.mount_file(
        "cstrike/config.cfg",
        b"name \"DefaultPlayer\"\nsensitivity \"3.0\"\n".to_vec(),
    );
    reloaded.finish_mount();
    assert_eq!(reloaded.cvars.get_str("name"), "WebParityTester");
    assert!((reloaded.cvars.get_f32("sensitivity") - 1.85).abs() < 1e-4);
    assert_eq!(reloaded.cvars.get_str("cl_crosshair_size"), "small");
    assert_eq!(reloaded.cvars.bind_for_key("mouse4"), Some("+voicerecord"));
    assert_eq!(reloaded.cvars.bind_for_key("f5"), Some("say gg"));
}

#[test]
fn webaudio_converts_loops_tracks_static_ambients_stops_menu_music_and_builds_room_ir() {
    let mut st = WebClientState::default();

    // 11,025 Hz WAV with smpl loop frames 1102..5512 -> MUST convert to seconds using 11025 Hz (NOT 48000 Hz!).
    let radio_wav =
        encode_test_wav_pcm16(11_025, 1, &vec![1000i16; 6000], None, Some((1102, 5512)));
    let direct_radio = encode_test_wav_pcm16(22_050, 1, &vec![500i16; 2205], None, None);
    st.mount_file("cstrike/sound/ambience/opera.wav", radio_wav);
    st.mount_file("cstrike/sound/radio/com_go.wav", direct_radio);
    st.mount_file(
        "cstrike/sound/sentences.txt",
        b"MRAD_GO radio/com_go\n".to_vec(),
    );
    st.mount_file(
        "cstrike/media/gamestartup.mp3",
        vec![0x49, 0x44, 0x33, 3, 0, 0],
    );
    st.finish_mount();

    // 1. Main menu `media/gamestartup.mp3` gated by `MP3Volume`, stopped immediately on session start!
    st.cvars.set("mp3volume", "0.65");
    st.unlock_audio();
    let menu_evs = step_n(&mut st, 2);
    assert!(
        menu_evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::PlayMusic { path, looping: true, volume }
                if path == "media/gamestartup.mp3" && (*volume - 0.65).abs() < 0.02
        )),
        "Main menu must play media/gamestartup.mp3 at MP3Volume, got {menu_evs:?}"
    );

    // Entering `SessionMode::Remote` or `SessionMode::Local` immediately stops `gamestartup.mp3`!
    st.connect_remote().expect("connect_remote");
    let stop_evs = st.take_audio_events();
    assert!(
        stop_evs
            .iter()
            .any(|e| matches!(e, WebAudioEvent::StopMusic)),
        "entering a game session must immediately emit StopMusic, got {stop_evs:?}"
    );

    // 2. Distant `SVC_SPAWNSTATICSOUND` ambient loop (e.g. `cs_italy` opera radio at 2500u away > 1000u clip)
    // stays tracked, converts loop points to seconds with 11025 Hz, updates gain/pan as player walks closer,
    // and stops cleanly via `SND_STOP` (`StopChannel`)!
    st.camera.position = Vec3::ZERO;
    let ambient = SoundStart::by_name(
        "ambience/opera.wav",
        42,
        6,
        Vec3::new(2500.0, 0.0, 0.0),
        1.0,
        1.0,
        100,
    );
    st.push_sound_event(
        SoundCommand::Ambient(ambient),
        [0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        Some(1),
    );
    assert!(
        st.has_tracked_channel(42, 6),
        "distant SVC_SPAWNSTATICSOUND ambient must remain tracked"
    );
    let spawn_evs = st.take_audio_events();
    let expected_ls = 1102.0 / 11_025.0;
    let expected_le = 5512.0 / 11_025.0;
    assert!(
        spawn_evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::Play3d {
                path,
                entity: 42,
                channel: 6,
                is_static: true,
                loop_start_sec: Some(ls),
                loop_end_sec: Some(le),
                ..
            } if path == "sound/ambience/opera.wav"
                && (*ls - expected_ls).abs() < 1e-6
                && (*le - expected_le).abs() < 1e-6
        )),
        "ambient Play3d must carry is_static=true and WAV-rate-converted loop seconds: {spawn_evs:?}"
    );

    // Walk close to the radio (100u away) -> per-frame spatialization emits `UpdateChannel` with audible volume!
    st.camera.position = Vec3::new(2400.0, 50.0, 0.0);
    let walk_evs = step_n(&mut st, 1);
    assert!(
        walk_evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::UpdateChannel {
                entity: 42,
                channel: 6,
                volume: Some(v),
                pan: Some(_),
                ..
            } if *v > 0.5
        )),
        "walking near distant ambient loop must update channel volume & pan: {walk_evs:?}"
    );

    // Shoot the radio (`SND_STOP` on entity 42, channel 6) -> emits `StopChannel` and removes tracked channel!
    let mut stop_radio =
        SoundStart::by_name("ambience/opera.wav", 42, 6, Vec3::ZERO, 0.0, 1.0, 100);
    stop_radio.flags = SND_FL_STOP;
    st.push_sound_event(
        SoundCommand::Start(stop_radio),
        [2400.0, 50.0, 0.0],
        [0.0, 1.0, 0.0],
        Some(1),
    );
    assert!(
        !st.has_tracked_channel(42, 6),
        "SND_STOP must untrack stopped ambient channel immediately"
    );
    let radio_stop_evs = st.take_audio_events();
    assert!(
        radio_stop_evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::StopChannel {
                entity: 42,
                channel: 6
            }
        )),
        "SND_STOP must emit StopChannel(42, 6): {radio_stop_evs:?}"
    );

    // 3. Direct-WAV + `%!MRAD_*` `SendAudio` + radar `radio_flashes`!
    st.play_send_audio_with_radar("radio/com_go.wav", 0.9, 100, 3, 10.0);
    st.play_send_audio_with_radar("%!MRAD_GO", 0.9, 100, 4, 10.0);
    assert!(st.hud_anim.radio_flashes.contains_key(&3));
    assert!(st.hud_anim.radio_flashes.contains_key(&4));
    let radio_evs = st.take_audio_events();
    let go_count = radio_evs
        .iter()
        .filter(
            |e| matches!(e, WebAudioEvent::Play2d { path, .. } if path == "sound/radio/com_go.wav"),
        )
        .count();
    assert_eq!(
        go_count, 2,
        "both direct WAV and %!MRAD_GO SendAudio must emit Play2d radio/com_go.wav"
    );

    // 4. `RoomDsp` (`sx_presets`) IR generation: dry at `room_type == 0`, wet IR at `room_type > 0 && !room_off`, dry on `room_off 1`.
    let (dry_l, dry_r) = synthesize_room_ir(0, 22_050);
    assert!(
        dry_l.is_empty() && dry_r.is_empty(),
        "room_type 0 must be 100% dry"
    );

    st.cvars.set("room_off", "0");
    st.cvars.set("room_type", "19");
    let ir_evs = step_n(&mut st, 1);
    assert!(
        ir_evs
            .iter()
            .any(|e| matches!(e, WebAudioEvent::SetRoomType(19)))
    );
    assert!(
        ir_evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::SetRoomIr { room_type: 19, left, right, .. }
                if left.len() >= 256 && left.len() == right.len() && left.iter().any(|s| s.abs() > 1e-3)
        )),
        "room_type 19 must emit non-empty RoomDsp IR: {ir_evs:?}"
    );

    st.cvars.set("room_off", "1");
    let off_evs = step_n(&mut st, 1);
    assert!(
        off_evs
            .iter()
            .any(|e| matches!(e, WebAudioEvent::SetRoomType(0))),
        "room_off 1 must reset WebAudio convolver to dry room_type 0"
    );
}
