//! EW2 behavioural regression tests covering:
//! - GAP-302: `WebClientState::disconnect` unmounts `.csmod` VFS overlays so Server A assets
//!   never leak into Server B or offline New Game.
//! - GAP-191: DOM UI pointer/wheel/key/text/paste events flow through `WebClientState::on_ui_*`
//!   and `on_key_event` -> `egui::RawInput` and drive live `egui` / VGUI2 widgets.
//! - GAP-192: `TitlesTable` VFS loading + every VGUI2 panel (`MainMenuUi`, `ConsoleUi`,
//!   `OptionsUi`, `ChatInputUi`, `MotdVguiUi`, `SpectatorVguiUi`, `CommandMenuUi`,
//!   `LoadingDialogUi`, `PlayerListDialogUi`, `DemoPlayerUi`, `ServerPasswordUi`,
//!   `DisconnectErrorDialog`, `draw_mod_approval_prompt`, `_vgui_menus` HUD/Scoreboard/ShowMenu)
//!   + `ConnState` dialog transitions & `ServerBrowser` password requests.
//! - GAP-194: `CVarRegistry` custom binds + every standard CS 1.6 key (`O, F1, F2, F5, T, F, N,
//!   M, I, Z/X/C, Y/U, H, K, comma, period, Backquote, Escape, Arrows, Mouse3..5`) through real
//!   `WebClientState::on_key_event` / `on_mouse_button_event`.
//! - GAP-199: Real `build_web_render_frame` viewmodel clock (`sess_now` != DOM `time_sec`),
//!   dynamic light sampling (`sample_light_point`), view bob/idle/death-roll, `gl_fog`,
//!   `wave_height`, third-person `attached_model` handles, and `tempdecal.wad` custom spray.
//! - GAP-223: Real `build_web_render_frame` + `compute_fov_projection` Hor+/Vert- projection math
//!   across `4:3`, `16:9`, AUG/SG552 `55°` zoom, and sniper zoom FOVs (`40`, `15`, `10`).

use std::collections::BTreeMap;

use cs_assets::demo_pack::DEMO_MAP_NAME;
use cs_assets::hpak::{MAX_SPRAY_WAD_BYTES, validate_spray_wad};
use cs_assets::scheme::{ClientVguiColors, VguiColors};
use cs_assets::wad::{DECAL_MIPTEX_TYPE, WAD3_MAGIC};
use cs_client::render::fog::FogSync;
use cs_client::ui::screens::{DemoTransportState, DemoUiAction, ServerBrowserEntry, VguiMenuKind};
use cs_client::ui::vgui_assets::ClientPalette;
use cs_client::ui::vgui_theme::{VguiPalette, apply_vgui2_theme};
use cs_client::view::FrameView;
use cs_client::world_range::MovevarsCvarSync;
use cs_clientcore::hud::{MenuState, VguiMenuState};
use cs_mod_api::{
    ClientModEntry, CsModArchive, MOD_CHUNK_MAX_DATA, ModChunkPacket, ModManifestPacket,
    USERMSG_MOD_CHUNK, USERMSG_MOD_MANIFEST, sha256_hex,
};
use cs_web::render_frame::build_web_render_frame;
use cs_web::state::{SessionMode, WebClientState, WebUiRenderCtx};
use glam::Vec3;

fn build_synthetic_spray_wad(width: u32, height: u32) -> Vec<u8> {
    let mip0 = (width * height) as usize;
    let mip1 = ((width / 2) * (height / 2)) as usize;
    let mip2 = ((width / 4) * (height / 4)) as usize;
    let mip3 = ((width / 8) * (height / 8)) as usize;
    let miptex_len = 40 + mip0 + mip1 + mip2 + mip3 + 2 + 256 * 3;
    let mut miptex = vec![0u8; miptex_len];
    miptex[0..6].copy_from_slice(b"{logo\0");
    miptex[16..20].copy_from_slice(&width.to_le_bytes());
    miptex[20..24].copy_from_slice(&height.to_le_bytes());
    let off0 = 40u32;
    let off1 = off0 + mip0 as u32;
    let off2 = off1 + mip1 as u32;
    let off3 = off2 + mip2 as u32;
    miptex[24..28].copy_from_slice(&off0.to_le_bytes());
    miptex[28..32].copy_from_slice(&off1.to_le_bytes());
    miptex[32..36].copy_from_slice(&off2.to_le_bytes());
    miptex[36..40].copy_from_slice(&off3.to_le_bytes());
    let pal_hdr = off3 as usize + mip3;
    miptex[pal_hdr..pal_hdr + 2].copy_from_slice(&256u16.to_le_bytes());
    let last_rgb = pal_hdr + 2 + 255 * 3;
    miptex[last_rgb..last_rgb + 3].copy_from_slice(&[0, 0, 255]);

    let dir_off = 12 + miptex.len();
    let mut wad = Vec::with_capacity(dir_off + 32);
    wad.extend_from_slice(WAD3_MAGIC);
    wad.extend_from_slice(&1u32.to_le_bytes());
    wad.extend_from_slice(&(dir_off as u32).to_le_bytes());
    wad.extend_from_slice(&miptex);
    let mut dir = [0u8; 32];
    dir[0..4].copy_from_slice(&12u32.to_le_bytes());
    dir[4..8].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[8..12].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[12] = DECAL_MIPTEX_TYPE;
    dir[16..22].copy_from_slice(b"{logo\0");
    wad.extend_from_slice(&dir);
    wad
}

fn build_csmod_archive(
    mod_id: &str,
    hud_bytes: &[u8],
    titles_text: Option<&str>,
    extra_path: &str,
) -> Vec<u8> {
    let mut assets_list = vec!["sprites/hud.txt".to_string(), extra_path.to_string()];
    if titles_text.is_some() {
        assets_list.push("titles.txt".to_string());
    }
    let assets_toml = assets_list
        .iter()
        .map(|a| format!("\"{a}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let manifest = format!(
        "id = \"{mod_id}\"\nname = \"{mod_id}\"\nversion = \"1.0.0\"\napi_version = {}\nside = \"client\"\npermissions = []\nassets = [{assets_toml}]\n",
        cs_mod_api::ABI_VERSION
    );
    let mut files = BTreeMap::new();
    files.insert("mod.toml".to_string(), manifest.into_bytes());
    files.insert("assets/sprites/hud.txt".to_string(), hud_bytes.to_vec());
    files.insert(format!("assets/{extra_path}"), b"mod-only-asset".to_vec());
    if let Some(titles) = titles_text {
        files.insert("assets/titles.txt".to_string(), titles.as_bytes().to_vec());
    }
    CsModArchive::write_zip(files.iter().map(|(k, v)| (k.as_str(), v.as_slice())))
        .expect("build test .csmod archive")
}

fn install_csmod_via_usermsg(st: &mut WebClientState, mod_index: u8, mod_id: &str, archive: &[u8]) {
    let manifest_pkt = ModManifestPacket {
        mod_index,
        total_mods: 1,
        entry: ClientModEntry {
            id: mod_id.to_string(),
            version: "1.0.0".to_string(),
            sha256_hex: sha256_hex(archive),
            byte_len: archive.len() as u32,
            permissions_mask: 0,
        },
    };
    let manifest_bytes = manifest_pkt.encode().expect("encode ModManifestPacket");
    st.ingest_mod_usermsg(USERMSG_MOD_MANIFEST, &manifest_bytes);
    assert!(st.mod_transfer.approve(mod_id), "approve {mod_id}");
    for (idx, chunk) in archive.chunks(MOD_CHUNK_MAX_DATA).enumerate() {
        let pkt = ModChunkPacket {
            mod_index,
            offset: (idx * MOD_CHUNK_MAX_DATA) as u32,
            data: chunk.to_vec(),
        };
        let chunk_bytes = pkt.encode().expect("encode ModChunkPacket");
        st.ingest_mod_usermsg(USERMSG_MOD_CHUNK, &chunk_bytes);
    }
    let errs = st.mod_transfer.take_errors();
    assert!(errs.is_empty(), "unexpected mod transfer errors: {errs:?}");
}

fn run_ui_frame(
    st: &mut WebClientState,
    ctx: &egui::Context,
    time_secs: f64,
    view: Option<&FrameView>,
) -> usize {
    ctx.set_zoom_factor(1.0);
    ctx.set_pixels_per_point(1.0);
    let raw = st.take_egui_raw_input(1280.0, 720.0, time_secs, 0.016);
    let ui_ctx = WebUiRenderCtx {
        hud_sprites: None,
        bg_texture: None,
        steam_icon: None,
        client_palette: ClientPalette::from(ClientVguiColors::default()),
        vgui_palette: VguiPalette::from(VguiColors::default()),
        view,
        gpu_adapter: "TestAdapter",
        gpu_backend: "WebGPU",
        rtx_supported: false,
        rtx_unavailable_reason: None,
    };
    let mut full = ctx.run_ui(raw, |ui| {
        st.draw_ui(ui.ctx(), &ui_ctx);
    });
    full.textures_delta.clear();
    ctx.tessellate(full.shapes, full.pixels_per_point).len()
}

fn step_until_view(st: &mut WebClientState, max_frames: usize) -> FrameView {
    let mut last = None;
    for _ in 0..max_frames {
        if let Some(fv) = st.step(0.016).view {
            last = Some(fv);
        }
    }
    last.expect("expected active FrameView from WebClientState::step")
}

#[test]
fn gap_302_web_disconnect_unmounts_mod_assets_and_restores_retail_files() {
    let mut st = WebClientState::default();
    st.mount_file("cstrike/sprites/hud.txt", b"RETAIL_HUD_V1".to_vec());
    st.mount_file(
        "cstrike/titles.txt",
        b"$color 255 255 255\nEW2_BANNER\n{\nRETAIL_BANNER\n}\n".to_vec(),
    );
    st.finish_mount();
    let _ = st.mount_instant_demo();
    st.cvars.set("bot_quota", "0");
    st.start_local(DEMO_MAP_NAME, 0)
        .expect("start_local session A");
    assert_eq!(
        st.read_file("sprites/hud.txt").as_deref(),
        Some(b"RETAIL_HUD_V1".as_slice())
    );
    assert_eq!(
        st.titles.get("EW2_BANNER").map(|e| e.text.as_str()),
        Some("RETAIL_BANNER")
    );

    // Server A pushes a `.csmod` overriding `sprites/hud.txt`, `titles.txt`, and adding a custom file.
    let archive_a = build_csmod_archive(
        "server_a_overlay",
        b"SERVER_A_HUD_OVERRIDE",
        Some("EW2_BANNER\n{\nSERVER_A_BANNER\n}\n"),
        "sprites/server_a_badge.txt",
    );
    install_csmod_via_usermsg(&mut st, 0, "server_a_overlay", &archive_a);
    assert_eq!(
        st.read_file("sprites/hud.txt").as_deref(),
        Some(b"SERVER_A_HUD_OVERRIDE".as_slice())
    );
    assert!(st.read_file("sprites/server_a_badge.txt").is_some());

    // Disconnecting MUST unmount Server A's overlay and restore retail assets & TitlesTable.
    st.disconnect();
    assert_eq!(
        st.read_file("sprites/hud.txt").as_deref(),
        Some(b"RETAIL_HUD_V1".as_slice()),
        "disconnect must restore retail sprites/hud.txt"
    );
    assert!(
        st.read_file("sprites/server_a_badge.txt").is_none(),
        "disconnect must remove Server A mod-only assets"
    );
    assert_eq!(
        st.titles.get("EW2_BANNER").map(|e| e.text.as_str()),
        Some("RETAIL_BANNER"),
        "disconnect must refresh TitlesTable from restored retail VFS"
    );

    // Direct transition from modded session to offline New Game (`start_local`) must also clear overlays.
    st.start_local(DEMO_MAP_NAME, 0)
        .expect("start_local session B");
    let archive_b = build_csmod_archive(
        "server_b_overlay",
        b"SERVER_B_HUD_OVERRIDE",
        None,
        "sprites/server_b_badge.txt",
    );
    install_csmod_via_usermsg(&mut st, 0, "server_b_overlay", &archive_b);
    assert_eq!(
        st.read_file("sprites/hud.txt").as_deref(),
        Some(b"SERVER_B_HUD_OVERRIDE".as_slice())
    );
    st.start_local(DEMO_MAP_NAME, 0)
        .expect("start_local offline New Game");
    assert_eq!(
        st.read_file("sprites/hud.txt").as_deref(),
        Some(b"RETAIL_HUD_V1".as_slice()),
        "starting New Game must unmount prior server mod overlays"
    );
    assert!(st.read_file("sprites/server_b_badge.txt").is_none());
}

#[test]
fn gap_191_web_dom_ui_events_flow_to_egui_raw_input_and_drive_widgets() {
    let mut st = WebClientState::default();
    assert!(
        !st.wants_mouse_capture(),
        "idle main menu must unlock pointer"
    );

    // 1. Verify full DOM -> egui::RawInput translation on `WebClientState::on_ui_*` + `on_key_event`.
    st.on_ui_pointer_move(320.0, 240.0);
    st.on_ui_pointer_move(f32::NAN, 100.0); // non-finite coords must be ignored
    st.on_ui_pointer_button(320.0, 240.0, 0, true, false, true, false, false);
    st.on_ui_pointer_button(320.0, 240.0, 0, false, false, true, false, false);
    st.on_ui_wheel(4.0, 120.0, 0, false, false, false, false);
    st.on_ui_wheel(0.0, -3.0, 1, false, false, false, false);
    st.on_ui_wheel(0.0, 2.0, 2, false, false, false, false);
    st.on_ui_pointer_gone();
    assert!(!st.on_key_event("KeyA", "a", true, false, false, false, false, false));
    assert!(!st.on_key_event("KeyC", "c", true, false, true, false, false, false));
    assert!(!st.on_key_event("KeyX", "x", true, false, true, false, false, false));
    st.on_ui_text("xyz");
    st.on_ui_paste("echo pasted_ok");

    let raw = st.take_egui_raw_input(1280.0, 720.0, 1.5, 0.016);
    assert_eq!(
        raw.viewports
            .get(&egui::ViewportId::ROOT)
            .and_then(|v| v.native_pixels_per_point),
        Some(1.0),
        "cs-web must lock pixels_per_point = 1.0"
    );
    assert!(raw.events.iter().any(|e| matches!(
        e,
        egui::Event::PointerMoved(p) if (*p - egui::pos2(320.0, 240.0)).length() < 0.01
    )));
    assert!(raw.events.iter().any(|e| matches!(
        e,
        egui::Event::PointerButton {
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers,
            ..
        } if modifiers.shift
    )));
    assert!(raw.events.iter().any(|e| matches!(
        e,
        egui::Event::PointerButton {
            button: egui::PointerButton::Primary,
            pressed: false,
            ..
        }
    )));
    // DOM deltaY > 0 scrolls down -> egui negative delta.y.
    assert!(raw.events.iter().any(|e| matches!(
        e,
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta,
            ..
        } if (delta.x + 4.0).abs() < 1e-4 && (delta.y + 120.0).abs() < 1e-4
    )));
    assert!(raw.events.iter().any(|e| matches!(
        e,
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line,
            delta,
            ..
        } if (delta.y - 3.0).abs() < 1e-4
    )));
    assert!(raw.events.iter().any(|e| matches!(
        e,
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Page,
            delta,
            ..
        } if (delta.y + 2.0).abs() < 1e-4
    )));
    assert!(
        raw.events
            .iter()
            .any(|e| matches!(e, egui::Event::PointerGone))
    );
    assert!(raw.events.iter().any(|e| matches!(
        e,
        egui::Event::Key {
            key: egui::Key::A,
            pressed: true,
            ..
        }
    )));
    assert!(
        raw.events
            .iter()
            .any(|e| matches!(e, egui::Event::Text(s) if s == "a"))
    );
    assert!(raw.events.iter().any(|e| matches!(e, egui::Event::Copy)));
    assert!(raw.events.iter().any(|e| matches!(e, egui::Event::Cut)));
    assert!(
        raw.events
            .iter()
            .any(|e| matches!(e, egui::Event::Text(s) if s == "xyz"))
    );
    assert!(
        raw.events
            .iter()
            .any(|e| matches!(e, egui::Event::Paste(s) if s == "echo pasted_ok"))
    );

    // 2. Drive real `egui::Context` widgets: type + paste a command into `ConsoleUi` and submit!
    let ctx = egui::Context::default();
    apply_vgui2_theme(&ctx, VguiPalette::from(VguiColors::default()));
    assert!(st.on_key_event("Backquote", "`", true, false, false, false, false, false));
    assert!(st.console_ui.open);
    let _ = run_ui_frame(&mut st, &ctx, 2.0, None);
    let _ = run_ui_frame(&mut st, &ctx, 2.02, None);
    st.on_ui_paste("echo ew2_gap191_live_paste");
    let _ = run_ui_frame(&mut st, &ctx, 2.04, None);
    assert!(!st.on_key_event("Enter", "Enter", true, false, false, false, false, false));
    assert!(!st.on_key_event("Enter", "Enter", false, false, false, false, false, false));
    let _ = run_ui_frame(&mut st, &ctx, 2.06, None);
    assert!(
        st.cvars
            .log_lines()
            .iter()
            .any(|l| l.text.contains("ew2_gap191_live_paste")),
        "DOM paste + Enter through egui::RawInput must execute inside ConsoleUi"
    );

    // 3. Drive real pointer click through `on_ui_pointer_move` + `on_ui_pointer_button` into an egui button.
    let mut clicked = false;
    let mut button_center = egui::pos2(0.0, 0.0);
    let mut out1 = ctx.run_ui(st.take_egui_raw_input(1280.0, 720.0, 2.10, 0.016), |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            let resp = ui.button("ClickMe");
            button_center = resp.rect.center();
            if resp.clicked() {
                clicked = true;
            }
        });
    });
    out1.textures_delta.clear();
    st.on_ui_pointer_move(button_center.x, button_center.y);
    st.on_ui_pointer_button(
        button_center.x,
        button_center.y,
        0,
        true,
        false,
        false,
        false,
        false,
    );
    let mut out2 = ctx.run_ui(st.take_egui_raw_input(1280.0, 720.0, 2.12, 0.016), |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            if ui.button("ClickMe").clicked() {
                clicked = true;
            }
        });
    });
    out2.textures_delta.clear();
    st.on_ui_pointer_button(
        button_center.x,
        button_center.y,
        0,
        false,
        false,
        false,
        false,
        false,
    );
    let mut out3 = ctx.run_ui(st.take_egui_raw_input(1280.0, 720.0, 2.14, 0.016), |ui| {
        egui::CentralPanel::default().show(ui, |ui| {
            if ui.button("ClickMe").clicked() {
                clicked = true;
            }
        });
    });
    out3.textures_delta.clear();
    assert!(
        clicked,
        "DOM pointerdown/up -> egui::RawInput must click egui buttons"
    );
}

#[test]
fn gap_192_web_vgui2_panels_and_titles_table_render_and_wire_actions() {
    let mut st = WebClientState::default();
    st.mount_file(
        "cstrike/titles.txt",
        b"$position -1 0.3\n$color 255 180 30\nEW2_CUSTOM_TITLE\n{\nBomb has been planted!\n}\nSpec_No_PIP\n{\nPicture-in-picture unavailable.\n}\n".to_vec(),
    );
    st.finish_mount();
    assert_eq!(
        st.titles.get("#EW2_CUSTOM_TITLE").map(|e| e.text.as_str()),
        Some("Bomb has been planted!"),
        "TitlesTable must load from VFS in cs-web"
    );

    let _ = st.start_instant_demo(1).expect("start_instant_demo");
    st.mark_map_loaded(DEMO_MAP_NAME);
    let mut fv = step_until_view(&mut st, 25);

    let ctx = egui::Context::default();
    apply_vgui2_theme(&ctx, VguiPalette::from(VguiColors::default()));
    let mut t = 1.0;

    // 1. MainMenuUi
    st.menu_ui.visible = true;
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.menu_ui.visible = false;
    t += 0.05;

    // 2. ConsoleUi
    st.console_ui.open = true;
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.console_ui.open = false;
    t += 0.05;

    // 3. OptionsUi
    st.options_ui.open = true;
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.options_ui.open = false;
    t += 0.05;

    // 4. ChatInputUi
    st.chat_ui.open_chat(false);
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.chat_ui.open = false;
    t += 0.05;

    // 5. MotdVguiUi
    if let SessionMode::Local { game, .. } = &mut st.session {
        let hud = &mut game.connection_mut().fx_mut().hud;
        hud.motd = "Welcome to EW2 Test Server".to_string();
        hud.motd_complete = true;
    }
    st.motd_ui.open = true;
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.motd_ui.open = false;
    t += 0.05;

    // 6. SpectatorVguiUi + spec_hud_bars
    let saved_alive = fv.alive;
    let saved_obs = fv.observer_mode;
    fv.alive = false;
    fv.observer_mode = 4;
    st.cvars.set("spec_hud_bars", "1");
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    fv.alive = saved_alive;
    fv.observer_mode = saved_obs;
    t += 0.05;

    // 7. CommandMenuUi
    st.command_menu_ui.set_open(true);
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.command_menu_ui.set_open(false);
    t += 0.05;

    // 8. LoadingDialogUi
    st.loading_ui.visible = true;
    st.loading_ui.status_text = "Connecting to server...".to_string();
    st.loading_ui.progress = 0.45;
    assert!(
        st.any_modal_open(),
        "loading_ui.visible must disengage pointer lock"
    );
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.loading_ui.visible = false;
    t += 0.05;

    // 9. PlayerListDialogUi
    st.player_list_ui.open = true;
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.player_list_ui.open = false;
    t += 0.05;

    // 10. DemoPlayerUi + real DemoUiAction wiring
    st.demo_player_ui.open = true;
    st.demo_player_ui.duration_secs = 60.0;
    st.apply_demo_ui_actions(vec![
        DemoUiAction::Load("match.dem".to_string()),
        DemoUiAction::SetSpeed(2.0),
        DemoUiAction::Seek(12.5),
        DemoUiAction::TogglePause,
    ]);
    assert_eq!(st.demo_player_ui.selected_demo, "match.dem");
    assert_eq!(st.demo_player_ui.speed, 2.0);
    assert!((st.demo_player_ui.current_secs - 12.5).abs() < 1e-6);
    assert_eq!(st.demo_player_ui.state, DemoTransportState::Paused);
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.apply_demo_ui_actions(vec![DemoUiAction::Stop]);
    assert_eq!(st.demo_player_ui.state, DemoTransportState::Stopped);
    st.demo_player_ui.open = false;
    t += 0.05;

    // 11. ServerPasswordUi + ServerBrowser password request wiring
    let locked_srv = ServerBrowserEntry {
        addr: "198.51.100.7:27015".to_string(),
        name: "Locked Server".to_string(),
        game: "cstrike".to_string(),
        map: "de_dust2".to_string(),
        players: 4,
        max_players: 16,
        ping_ms: 25,
        password: true,
        vac: true,
        spectate_port: false,
    };
    assert_eq!(st.menu_ui.server_browser.begin_join(&locked_srv), None);
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    assert!(
        st.password_ui.open && st.password_ui.target_addr == "198.51.100.7:27015",
        "draw_ui must forward ServerBrowser password request into ServerPasswordUi"
    );
    assert!(st.menu_ui.server_browser.modal_open);
    st.password_ui.open = false;
    t += 0.05;

    // 12. DisconnectErrorDialog
    st.disconnect_err_ui
        .trigger("Disconnected", "Kicked by console");
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.disconnect_err_ui.open = false;
    t += 0.05;

    // 13. draw_mod_approval_prompt (pending client mod download)
    let pending_pkt = ModManifestPacket {
        mod_index: 0,
        total_mods: 1,
        entry: ClientModEntry {
            id: "prompt_test_mod".to_string(),
            version: "1.0.0".to_string(),
            sha256_hex: "a".repeat(64),
            byte_len: 128,
            permissions_mask: 0,
        },
    };
    let pending_bytes = pending_pkt
        .encode()
        .expect("encode pending ModManifestPacket");
    st.ingest_mod_usermsg(USERMSG_MOD_MANIFEST, &pending_bytes);
    assert_eq!(st.mod_transfer.pending_approvals().len(), 1);
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    assert!(st.mod_transfer.deny("prompt_test_mod"));
    t += 0.05;

    // 14. Scoreboard (`show_scoreboard_vgui`) + `_vgui_menus 1` (BuyClassTeamMenuUi) vs `_vgui_menus 0` (ShowMenu/fallback)
    st.exec_console("+showscores");
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.exec_console("-showscores");
    t += 0.05;

    st.cvars.set("_vgui_menus", "1");
    st.buy_team_class_ui.open_kind(VguiMenuKind::Buy, true);
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    st.buy_team_class_ui.close();
    t += 0.05;

    st.cvars.set("_vgui_menus", "0");
    if let SessionMode::Local { game, .. } = &mut st.session {
        let hud = &mut game.connection_mut().fx_mut().hud;
        hud.menu = Some(MenuState {
            keys: 0b11,
            display_time: 10,
            multipart: false,
            text: "#EW2_CUSTOM_TITLE\n\\w1. Item One\n\\r2. Item Two".to_string(),
        });
    }
    assert!(run_ui_frame(&mut st, &ctx, t, Some(&fv)) > 0);
    if let SessionMode::Local { game, .. } = &mut st.session {
        let hud = &mut game.connection_mut().fx_mut().hud;
        hud.menu = None;
        hud.vgui_menu = Some(VguiMenuState {
            menu_id: 2,
            keys: 0b11,
            time: 10,
            multipart: false,
            name: String::new(),
        });
    }
    assert!(run_ui_frame(&mut st, &ctx, t + 0.05, Some(&fv)) > 0);

    // 15. Remote ConnState lifecycle -> LoadingDialogUi, ServerPasswordUi (`BADPASSWORD`),
    //     DisconnectErrorDialog, and S2C_REDIRECT.
    use cs_proto48::handshake::{
        encode_s2c_badpassword, encode_s2c_challenge, encode_s2c_redirect,
    };
    st.last_connect_addr = Some("203.0.113.10:27015".to_string());
    st.connect_remote()
        .expect("connect_remote for loading test");
    let _ = st.step(0.01);
    assert!(
        st.loading_ui.visible && st.loading_ui.progress > 0.0,
        "remote AwaitChallenge must show LoadingDialogUi"
    );
    // Advance AwaitChallenge -> AwaitConnection via real S2C_CHALLENGE, then send S2C_CONNREJECT (`BADPASSWORD`).
    st.push_net_packet(encode_s2c_challenge(4242, 90_071_992_547_409_920, false));
    let _ = st.step(0.01);
    assert!(
        st.loading_ui.visible && st.loading_ui.progress >= 0.4,
        "remote AwaitConnection must advance LoadingDialogUi progress"
    );
    st.push_net_packet(encode_s2c_badpassword());
    let _ = st.step(0.01);
    assert!(
        st.password_ui.open && !st.loading_ui.visible,
        "BADPASSWORD reject must open ServerPasswordUi and hide LoadingDialogUi"
    );
    assert_eq!(st.password_ui.target_addr, "203.0.113.10:27015");
    st.password_ui.open = false;

    // Generic reject (`b'9'`) -> opens DisconnectErrorDialog!
    st.connect_remote().expect("connect_remote for reject test");
    let _ = st.step(0.01);
    st.push_net_packet(b"\xff\xff\xff\xff9Server is full.\0".to_vec());
    let _ = st.step(0.01);
    assert!(
        st.disconnect_err_ui.open && !st.loading_ui.visible,
        "generic reject must open DisconnectErrorDialog"
    );
    st.disconnect_err_ui.open = false;

    // S2C_REDIRECT (`b'L'`) during AwaitConnection -> sets pending_remote_connect!
    st.connect_remote()
        .expect("connect_remote for redirect test");
    let _ = st.step(0.01);
    st.push_net_packet(encode_s2c_challenge(4243, 90_071_992_547_409_920, false));
    let _ = st.step(0.01);
    st.push_net_packet(encode_s2c_redirect("203.0.113.99:27016"));
    let _ = st.step(0.01);
    assert_eq!(
        st.take_pending_remote_connect().as_deref(),
        Some("203.0.113.99:27016"),
        "S2C_REDIRECT must queue reconnect address"
    );
}

#[test]
fn gap_194_web_cvar_keybinds_and_all_cs16_standard_keys_dispatch_commands() {
    let mut st = WebClientState::default();
    st.mount_file(
        "cstrike/autobuy.txt",
        b"m4a1\nak47\nprimammo\nvesthelm\n".to_vec(),
    );
    st.finish_mount();
    st.unlock_audio();
    let _ = st.start_instant_demo(0).expect("start_instant_demo");
    st.mark_map_loaded(DEMO_MAP_NAME);
    if let SessionMode::Local { game, .. } = &mut st.session {
        let _ = game.console("mp_startmoney 16000");
        let _ = game.console("mp_freezetime 0");
        let _ = game.console("mp_buy_anywhere 1");
        let _ = game.console("sv_restart 1");
    }
    let _ = step_until_view(&mut st, 120);
    assert!(st.wants_mouse_capture(), "must be in live gameplay");

    // 1. Custom `CVarRegistry` keybinds override / extend keys & mouse3..mouse5!
    st.exec_console("bind \"p\" \"sensitivity 4.75\"");
    assert!(st.on_key_event("KeyP", "p", true, false, false, false, false, false));
    assert!((st.cvars.get_f32("sensitivity") - 4.75).abs() < 1e-4);

    st.exec_console("bind \"mouse3\" \"+jump\"");
    st.exec_console("bind \"mouse4\" \"+voicerecord\"");
    st.exec_console("bind \"mouse5\" \"+duck\"");
    // DOM button 1 = mouse3, button 3 = mouse4, button 4 = mouse5.
    st.on_mouse_button_event(1, true);
    assert!(
        st.input.actions.contains("jump"),
        "mouse3 custom bind must activate +jump"
    );
    st.on_mouse_button_event(1, false);
    assert!(!st.input.actions.contains("jump"));

    st.on_mouse_button_event(3, true);
    assert!(
        st.input.actions.contains("voicerecord"),
        "mouse4 custom bind must activate +voicerecord"
    );
    st.on_mouse_button_event(3, false);
    assert!(!st.input.actions.contains("voicerecord"));

    st.on_mouse_button_event(4, true);
    assert!(
        st.input.actions.contains("duck"),
        "mouse5 custom bind must activate +duck"
    );
    st.on_mouse_button_event(4, false);
    assert!(!st.input.actions.contains("duck"));

    // 2. Standard CS 1.6 keys enumerated in GAP-194:
    // T (spray impulse 201), F (flashlight impulse 100)
    assert!(st.on_key_event("KeyT", "t", true, false, false, false, false, false));
    assert_eq!(st.input.pending_impulse, 201);
    st.input.pending_impulse = 0;

    assert!(st.on_key_event("KeyF", "f", true, false, false, false, false, false));
    assert_eq!(st.input.pending_impulse, 100);
    st.input.pending_impulse = 0;

    // F5 (snapshot -> queued screenshot)
    assert!(st.on_key_event("F5", "F5", true, false, false, false, false, false));
    assert!(
        st.take_pending_screenshot().is_some(),
        "F5 snapshot bind must queue screenshot"
    );

    // K (+voicerecord)
    assert!(st.on_key_event("KeyK", "k", true, false, false, false, false, false));
    assert!(st.input.actions.contains("voicerecord"));
    assert!(st.on_key_event("KeyK", "k", false, false, false, false, false, false));
    assert!(!st.input.actions.contains("voicerecord"));

    // Arrows (+forward, +back, +left, +right)
    for (code, action) in [
        ("ArrowUp", "forward"),
        ("ArrowDown", "back"),
        ("ArrowLeft", "left"),
        ("ArrowRight", "right"),
    ] {
        assert!(st.on_key_event(code, code, true, false, false, false, false, false));
        assert!(
            st.input.actions.contains(action),
            "{code} must activate +{action}"
        );
        assert!(st.on_key_event(code, code, false, false, false, false, false, false));
        assert!(
            !st.input.actions.contains(action),
            "{code} release must clear +{action}"
        );
    }

    // H (+commandmenu press & release)
    assert!(st.on_key_event("KeyH", "h", true, false, false, false, false, false));
    assert!(st.command_menu_ui.open);
    assert!(st.on_key_event("KeyH", "h", false, false, false, false, false, false));
    assert!(!st.command_menu_ui.open);

    // Y / U (messagemode / messagemode2) + Escape cancel
    assert!(st.on_key_event("KeyY", "y", true, false, false, false, false, false));
    assert!(st.chat_ui.open && !st.chat_ui.team_only);
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.chat_ui.open);

    assert!(st.on_key_event("KeyU", "u", true, false, false, false, false, false));
    assert!(st.chat_ui.open && st.chat_ui.team_only);
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.chat_ui.open);

    // I (showbriefing -> opens MOTD) + Escape cancel
    assert!(st.on_key_event("KeyI", "i", true, false, false, false, false, false));
    assert!(st.motd_ui.open);
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.motd_ui.open);

    // Backquote (toggleconsole) + Escape close
    assert!(st.on_key_event("Backquote", "`", true, false, false, false, false, false));
    assert!(st.console_ui.open);
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.console_ui.open);

    // Escape in live gameplay opens Main Menu, second Escape resumes gameplay
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(st.menu_ui.visible);
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.menu_ui.visible);

    // O (buyequip), M (chooseteam), Z/X/C (radio1..3), N (nightvision), F1/F2 (autobuy/rebuy), Comma/Period (buyammo1/2)
    // Verify each key dispatches cleanly through real CVarRegistry binds into the active local server!
    assert!(st.on_key_event("KeyO", "o", true, false, false, false, false, false));
    let _ = step_until_view(&mut st, 6);
    assert!(
        st.buy_team_class_ui.is_open(),
        "KeyO (buyequip) must open Buy Equipment menu"
    );
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.buy_team_class_ui.is_open());

    assert!(st.on_key_event("KeyM", "m", true, false, false, false, false, false));
    let _ = step_until_view(&mut st, 6);
    assert!(
        st.buy_team_class_ui.is_open(),
        "KeyM (chooseteam) must open Team Select menu"
    );
    assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    assert!(!st.buy_team_class_ui.is_open());

    for (code, key) in [("KeyZ", "z"), ("KeyX", "x"), ("KeyC", "c")] {
        assert!(st.on_key_event(code, key, true, false, false, false, false, false));
        let _ = step_until_view(&mut st, 4);
        let has_radio_menu = match &st.session {
            SessionMode::Local { game, .. } => game.connection().fx().hud.menu.is_some(),
            _ => false,
        };
        assert!(has_radio_menu, "{code} must open CS 1.6 radio menu");
        assert!(st.on_key_event("Escape", "Escape", true, false, false, false, false, false));
    }

    // Buy NVG and toggle with KeyN (`nightvision`), buy with F1 (`autobuy`), F2 (`rebuy`), Comma (`buyammo1`), Period (`buyammo2`)
    st.exec_console("nvgs");
    let _ = step_until_view(&mut st, 8);
    assert!(st.on_key_event("KeyN", "n", true, false, false, false, false, false));
    let _ = step_until_view(&mut st, 6);
    let nvg_on = match &st.session {
        SessionMode::Local { game, .. } => game.connection().fx().hud.night_vision,
        _ => false,
    };
    assert!(nvg_on, "KeyN (nightvision) must toggle nightvision on");

    assert!(st.on_key_event("F1", "F1", true, false, false, false, false, false));
    let _ = step_until_view(&mut st, 10);
    assert!(st.on_key_event("F2", "F2", true, false, false, false, false, false));
    assert!(st.on_key_event("Comma", ",", true, false, false, false, false, false));
    assert!(st.on_key_event("Period", ".", true, false, false, false, false, false));
    let _ = step_until_view(&mut st, 10);
    let weapons_mask = match &st.session {
        SessionMode::Local { game, .. } => game.connection().client_data().map_or(0, |d| d.weapons),
        _ => 0,
    };
    assert!(
        weapons_mask != 0,
        "F1 autobuy / F2 rebuy / Comma / Period must dispatch cleanly without dropping weapons"
    );
}

#[test]
fn gap_199_web_render_frame_sess_now_lighting_bob_idle_fog_wave_attached_and_spray() {
    let spray_wad = build_synthetic_spray_wad(64, 64);
    validate_spray_wad(&spray_wad, MAX_SPRAY_WAD_BYTES).expect("synthetic spray WAD valid");

    let mut st = WebClientState::default();
    st.mount_file("cstrike/tempdecal.wad", spray_wad.clone());
    st.finish_mount();
    let _ = st
        .start_instant_demo(1)
        .expect("start_instant_demo with 1 bot");
    st.mark_map_loaded(DEMO_MAP_NAME);
    // Advance ~1.0s of session simulation so `sess_now` is well-separated from DOM `time_sec`.
    let base_fv = step_until_view(&mut st, 65);
    assert!(
        base_fv.viewmodel.is_some(),
        "live local demo must produce an active first-person viewmodel"
    );

    // 1. `sess_now` vs DOM `time_sec`, `vm.animtime`, and non-fullbright dynamic light sampling!
    let mut fog_sync = FogSync::default();
    let mut mv_sync = MovevarsCvarSync::default();
    let huge_dom_time_sec = 98_765.0f32;
    let plan_bright = build_web_render_frame(
        &mut st,
        Some(base_fv.clone()),
        &mut fog_sync,
        &mut mv_sync,
        huge_dom_time_sec,
        0.0,
    );
    let vm_bright = plan_bright
        .viewmodel_studio_instance()
        .expect("plan must yield StudioInstance for viewmodel");
    assert!(
        (vm_bright.now - plan_bright.sess_now).abs() < 1e-4,
        "viewmodel StudioInstance.now ({}) must use sess_now ({}), never DOM time_sec ({huge_dom_time_sec})",
        vm_bright.now,
        plan_bright.sess_now
    );
    assert!(
        (vm_bright.now - huge_dom_time_sec).abs() > 1000.0,
        "viewmodel clock must remain decoupled from DOM performance.now()"
    );
    assert!(
        (vm_bright.animtime - base_fv.viewmodel.as_ref().unwrap().animtime).abs() < 1e-4,
        "viewmodel animtime must pass through verbatim"
    );

    // Dynamic lightstyle scaling proves `vm.light_rgb` comes from `sample_light_point`, NOT hardcoded `[1.0; 3]`.
    let mut dark_fv = base_fv.clone();
    dark_fv.lightstyles = [0.25f32; 64];
    let plan_dark = build_web_render_frame(
        &mut st,
        Some(dark_fv),
        &mut fog_sync,
        &mut mv_sync,
        huge_dom_time_sec,
        0.0,
    );
    let vm_dark = plan_dark.viewmodel_studio_instance().unwrap();
    assert!(
        vm_dark.light_rgb.length() < vm_bright.light_rgb.length() * 0.6,
        "lowering BSP lightstyles must darken vm.light_rgb (bright={:?}, dark={:?})",
        vm_bright.light_rgb,
        vm_dark.light_rgb
    );
    assert!(
        (vm_dark.light_rgb - Vec3::ONE).length() > 0.2,
        "vm.light_rgb must not be hardcoded fullbright [1.0; 3]"
    );

    // 2. View bob moves ONLY viewmodel transform Z (NOT world camera Z), `v_idlescale` adds idle sway,
    //    and `!alive && observer_mode == 0` applies 80-degree death roll!
    st.cvars.set("v_idlescale", "0");
    let mut fv_bob0 = base_fv.clone();
    fv_bob0.bob = 0.0;
    let plan_bob0 = build_web_render_frame(
        &mut st,
        Some(fv_bob0),
        &mut fog_sync,
        &mut mv_sync,
        1.25,
        0.0,
    );

    let mut fv_bob4 = base_fv.clone();
    fv_bob4.bob = 4.0;
    let plan_bob4 = build_web_render_frame(
        &mut st,
        Some(fv_bob4),
        &mut fog_sync,
        &mut mv_sync,
        1.25,
        0.0,
    );
    assert!(
        (plan_bob4.camera.position.z - plan_bob0.camera.position.z).abs() < 1e-4,
        "world camera Z must stay steady when bob changes"
    );
    let vm_z0 = plan_bob0.viewmodel.as_ref().unwrap().transform.w_axis.z;
    let vm_z4 = plan_bob4.viewmodel.as_ref().unwrap().transform.w_axis.z;
    assert!(
        (vm_z4 - vm_z0).abs() > 2.0,
        "cl_bob must displace viewmodel transform Z (z0={vm_z0}, z4={vm_z4})"
    );

    st.cvars.set("v_idlescale", "3.0");
    let plan_idle = build_web_render_frame(
        &mut st,
        Some(base_fv.clone()),
        &mut fog_sync,
        &mut mv_sync,
        1.25,
        0.0,
    );
    assert!(
        (plan_idle.camera.pitch_deg - plan_bob0.camera.pitch_deg).abs() > 0.01
            || (plan_idle.camera.yaw_deg - plan_bob0.camera.yaw_deg).abs() > 0.01
            || (plan_idle.camera.roll_deg - plan_bob0.camera.roll_deg).abs() > 0.01,
        "v_idlescale > 0 must perturb camera view idle angles"
    );
    st.cvars.set("v_idlescale", "0");

    let mut fv_dead = base_fv.clone();
    fv_dead.alive = false;
    fv_dead.observer_mode = 0;
    fv_dead.roll_deg = 0.0;
    fv_dead.punch = Vec3::ZERO;
    fv_dead.shake_roll = 0.0;
    let plan_dead = build_web_render_frame(
        &mut st,
        Some(fv_dead),
        &mut fog_sync,
        &mut mv_sync,
        1.25,
        0.0,
    );
    assert!(
        (plan_dead.camera.roll_deg - 80.0).abs() < 1e-3,
        "dead non-observer player must receive 80 deg death roll, got {}",
        plan_dead.camera.roll_deg
    );

    // 3. `gl_fog` gating and `wave_height` (`gl_wateramp` / map wave height)!
    let mut fv_fog = base_fv.clone();
    fv_fog.fog = Some(([0.2, 0.3, 0.4], 0.0025));
    st.cvars.set("gl_fog", "1");
    let plan_fog_on = build_web_render_frame(
        &mut st,
        Some(fv_fog.clone()),
        &mut fog_sync,
        &mut mv_sync,
        1.25,
        0.0,
    );
    assert!(
        plan_fog_on.render_settings().fog.is_some(),
        "gl_fog 1 must enable fog"
    );
    st.cvars.set("gl_fog", "0");
    let plan_fog_off = build_web_render_frame(
        &mut st,
        Some(fv_fog),
        &mut fog_sync,
        &mut mv_sync,
        1.25,
        0.0,
    );
    assert!(
        plan_fog_off.render_settings().fog.is_none(),
        "gl_fog 0 must disable fog"
    );

    st.cvars.set("gl_wateramp", "2.25");
    let plan_wave = build_web_render_frame(
        &mut st,
        Some(base_fv.clone()),
        &mut fog_sync,
        &mut mv_sync,
        1.25,
        1.5,
    );
    assert!(
        plan_wave.render_settings().wave_height >= 1.5,
        "wave_height must honor gl_wateramp / map_wave_height, got {}",
        plan_wave.render_settings().wave_height
    );

    // 4. Third-person bot entity in `EntityScene` carries `attached` weapon model (`attached_model` path),
    //    and `tempdecal.wad` in VFS loads onto `Connection` on both local and remote sessions!
    let has_attached = plan_wave
        .scene
        .as_ref()
        .is_some_and(|s| s.entities.iter().any(|e| e.attached.is_some()));
    assert!(
        has_attached,
        "live match with a bot must populate RenderEntity::attached for third-person p_*.mdl weapon"
    );

    let local_spray_loaded = match &st.session {
        SessionMode::Local { game, .. } => game.connection().has_custom_spray(),
        _ => false,
    };
    assert!(
        local_spray_loaded,
        "tempdecal.wad in VFS must be attached to LocalGame connection before signon"
    );

    st.connect_remote()
        .expect("connect_remote with tempdecal.wad");
    let remote_spray_loaded = match &st.session {
        SessionMode::Remote { conn, .. } => conn.has_custom_spray(),
        _ => false,
    };
    assert!(
        remote_spray_loaded,
        "tempdecal.wad in VFS must be attached to remote WebClientState connection"
    );
}

#[test]
fn gap_223_web_render_frame_fov_projection_hor_plus_and_sniper_zooms() {
    let mut st = WebClientState::default();
    st.cvars.set("default_fov", "90");
    st.cvars.set("viewmodel_fov", "90");
    st.cvars.set("vid_aspect_mode", "widescreen");
    st.cvars.set("gl_widescreen_yfov", "1");

    let mut fog_sync = FogSync::default();
    let mut mv_sync = MovevarsCvarSync::default();

    let build_for_fov = |st: &mut WebClientState,
                         fog_sync: &mut FogSync,
                         mv_sync: &mut MovevarsCvarSync,
                         fov: f32| {
        let fv = FrameView {
            fov,
            ..FrameView::default()
        };
        build_web_render_frame(st, Some(fv), fog_sync, mv_sync, 0.5, 0.0)
    };

    // 1. 4:3 (`1024x768`) at 90 deg -> 90.0 deg horizontal, 73.74 deg vertical.
    let plan_90 = build_for_fov(&mut st, &mut fog_sync, &mut mv_sync, 90.0);
    let proj_4_3 = plan_90.compute_fov_projection(1024.0, 768.0);
    assert!(
        (proj_4_3.world_hfov_deg - 90.0).abs() < 0.05,
        "4:3 hfov expected 90.0 deg, got {:.3}",
        proj_4_3.world_hfov_deg
    );
    assert!(
        (proj_4_3.world_vfov_deg - 73.74).abs() < 0.05,
        "4:3 vfov expected 73.74 deg, got {:.3}",
        proj_4_3.world_vfov_deg
    );

    // 2. 16:9 (`1920x1080`) with `gl_widescreen_yfov 1` (Build 10210 Hor+):
    //    vertical stays locked at 73.74 deg while horizontal expands to 106.26 deg!
    let proj_16_9 = plan_90.compute_fov_projection(1920.0, 1080.0);
    assert!(
        (proj_16_9.world_vfov_deg - 73.74).abs() < 0.05,
        "16:9 Hor+ vfov expected 73.74 deg, got {:.3}",
        proj_16_9.world_vfov_deg
    );
    assert!(
        (proj_16_9.world_hfov_deg - 106.26).abs() < 0.05,
        "16:9 Hor+ hfov expected 106.26 deg, got {:.3}",
        proj_16_9.world_hfov_deg
    );

    // 3. 16:9 with `gl_widescreen_yfov 0` (classic GoldSrc Vert-):
    //    horizontal stays locked at 90.0 deg while vertical narrows to 58.72 deg!
    st.cvars.set("gl_widescreen_yfov", "0");
    let plan_90_vert = build_for_fov(&mut st, &mut fog_sync, &mut mv_sync, 90.0);
    let proj_16_9_vert = plan_90_vert.compute_fov_projection(1920.0, 1080.0);
    assert!(
        (proj_16_9_vert.world_hfov_deg - 90.0).abs() < 0.05,
        "16:9 Vert- hfov expected 90.0 deg, got {:.3}",
        proj_16_9_vert.world_hfov_deg
    );
    assert!(
        (proj_16_9_vert.world_vfov_deg - 58.72).abs() < 0.05,
        "16:9 Vert- vfov expected 58.72 deg, got {:.3}",
        proj_16_9_vert.world_vfov_deg
    );
    st.cvars.set("gl_widescreen_yfov", "1");

    // 4. AUG / SG552 55-degree optical zoom proportionally scales `viewmodel_fov` in `build_web_render_frame`!
    let plan_55 = build_for_fov(&mut st, &mut fog_sync, &mut mv_sync, 55.0);
    assert!(
        (plan_55.viewmodel_fov - 55.0).abs() < 1e-3,
        "55-deg zoom must scale viewmodel_fov to 55.0, got {}",
        plan_55.viewmodel_fov
    );
    let proj_55 = plan_55.compute_fov_projection(1920.0, 1080.0);
    assert!(
        proj_55.viewmodel_vfov_deg < proj_16_9.viewmodel_vfov_deg - 20.0,
        "zoomed viewmodel projection vfov ({:.2}) must narrow vs unzoomed ({:.2})",
        proj_55.viewmodel_vfov_deg,
        proj_16_9.viewmodel_vfov_deg
    );

    // Proportional scaling invariance: `(default_fov=60, viewmodel_fov=60)` at `fov=55` also yields `55.0`.
    st.cvars.set("default_fov", "60");
    st.cvars.set("viewmodel_fov", "60");
    let plan_55_inv = build_for_fov(&mut st, &mut fog_sync, &mut mv_sync, 55.0);
    assert!(
        (plan_55_inv.viewmodel_fov - 55.0).abs() < 1e-3,
        "proportional scaling invariance violated: got {}",
        plan_55_inv.viewmodel_fov
    );
    st.cvars.set("default_fov", "90");
    st.cvars.set("viewmodel_fov", "90");

    // 5. Sniper zoom FOVs (`40`, `15`, `10`) on both `4:3` and `16:9` (Hor+):
    //    `4:3` hfov == target zoom FOV; `16:9` vfov matches `4:3` vfov while hfov widens Hor+.
    let expected_sniper = [
        (40.0f32, 30.51f32, 51.78f32),
        (15.0f32, 11.28f32, 19.90f32),
        (10.0f32, 7.51f32, 13.31f32),
    ];
    for (zoom_fov, exp_vfov, exp_16_9_hfov) in expected_sniper {
        let plan = build_for_fov(&mut st, &mut fog_sync, &mut mv_sync, zoom_fov);
        let p43 = plan.compute_fov_projection(1024.0, 768.0);
        let p169 = plan.compute_fov_projection(1920.0, 1080.0);

        assert!(
            (p43.world_hfov_deg - zoom_fov).abs() < 0.05,
            "sniper {zoom_fov} deg 4:3 hfov expected {zoom_fov}, got {:.3}",
            p43.world_hfov_deg
        );
        assert!(
            (p43.world_vfov_deg - exp_vfov).abs() < 0.05,
            "sniper {zoom_fov} deg 4:3 vfov expected {exp_vfov}, got {:.3}",
            p43.world_vfov_deg
        );
        assert!(
            (p169.world_vfov_deg - p43.world_vfov_deg).abs() < 0.02,
            "sniper {zoom_fov} deg 16:9 Hor+ vfov ({:.3}) must match 4:3 vfov ({:.3})",
            p169.world_vfov_deg,
            p43.world_vfov_deg
        );
        assert!(
            (p169.world_hfov_deg - exp_16_9_hfov).abs() < 0.05,
            "sniper {zoom_fov} deg 16:9 Hor+ hfov expected {exp_16_9_hfov}, got {:.3}",
            p169.world_hfov_deg
        );
    }
}
