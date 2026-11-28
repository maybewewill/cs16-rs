//! Platform-agnostic browser runtime state for `cs-web`: staged layered VFS mounting,
//! `ConfigStorage`, local (`LocalGame`) + remote (`ChannelTransport`) session management,
//! full VGUI2 screens & console autocomplete, layout-independent `CVarRegistry` keybinds,
//! gesture-gated 1-to-1 WebAudio event queueing, and headless `FrameView` generation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::sync::Arc;

use cs_assets::bsp::BspMap;
use cs_assets::demo_pack::{DEMO_MAP_NAME, build_instant_demo_pack};
use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_res::{ControlKind, VguiCoordMode};
use cs_assets::vgui_scripts::TitlesTable;
use cs_client::audio::dsp::{NUM_ROOM_TYPES, RoomDsp};
use cs_client::audio::mixer::{SND_FL_CHANGE_PITCH, SND_FL_CHANGE_VOL, SOUND_NOMINAL_CLIP_DIST};
use cs_client::audio::{
    MusicCommand, MusicController, SentenceTable, SoundFadeState, VoiceManager,
    normalize_sound_path, parse_wav_loop_points, reload_sound_path,
};
use cs_client::camera::Camera;
use cs_client::hudtext::{format_message_with_titles, format_saytext_with_titles};
use cs_client::input::{
    ConsoleRoute, KeyboardLookParams, MoveSpeeds, code_to_goldsrc, route_unknown,
    step_inventory_cycle_mode,
};
use cs_client::render::InsetRequest;
use cs_client::render::bsp_renderer::BspRenderStats;
use cs_client::render::scene::ModelRegistry;
use cs_client::resource_files::VfsResourceFiles;
use cs_client::ui::chat::ChatInputUi;
use cs_client::ui::console::{ConsoleRenderCtx, ConsoleUi};
use cs_client::ui::hud::{
    HudAnimState, HudChatEntry, HudExtrasContext, HudSprites, HudView, PickupHistoryEntry,
    PickupKind, compute_hud_visibility, draw_cs16_hud_with_runtime, draw_voice_speakers_retail,
};
use cs_client::ui::hud_extras::{
    OverviewMapTex, PausedPlaque, WeaponBucketSound, WeaponBucketState, draw_overview_map,
};
use cs_client::ui::main_menu::{MainMenuRenderCtx, MainMenuUi};
use cs_client::ui::mod_hud::{draw_mod_approval_prompt, draw_mod_hud};
use cs_client::ui::options::{OptionsRenderCtx, OptionsUi};
use cs_client::ui::scoreboard::{ScoreRow, ScoreboardRenderCtx, show_scoreboard_vgui};
use cs_client::ui::screens::buy_team_class::{
    BuyClassTeamMenuUi, BuyMenuRenderCtx, VguiMenuKind, find_button_by_hotkey,
};
use cs_client::ui::screens::{
    CommandMenuUi, DemoPlayerUi, DemoTransportState, DemoUiAction, DialogRenderCtx,
    DisconnectErrorDialog, LoadingDialogUi, MotdRenderCtx, MotdVguiUi, PlayerListDialogUi,
    ServerPasswordUi, SpecSidebarPlayer, SpectatorMode, SpectatorRenderCtx, SpectatorVguiUi,
    collect_spec_sidebar_players,
};
use cs_client::ui::server_menu::{
    draw_styled_text_menu_vgui, draw_text_menu_vgui, menu_key_enabled,
    menu_styled_lines_with_titles,
};
use cs_client::ui::vgui_assets::ClientPalette;
use cs_client::ui::vgui_theme::VguiPalette;
use cs_client::ui::vgui2::VguiRuntime;
use cs_client::ui::{
    CrosshairInputs, CrosshairState, FrameTelemetry, KeyDisplayState, draw_crosshair_vgui_dt,
    draw_ljstats, draw_net_graph_with_telemetry_held, draw_r_speeds, draw_showkeys, draw_showpos,
    draw_showspeed, draw_top_left_console_overlays, should_draw_dynamic_crosshair,
};
use cs_client::view::{FrameView, MapFxWorld, ViewBuilder, ViewInputs};
use cs_clientcore::hud::{DeathNotice, HudState, RADIO_FLASH_DURATION_SECS, VguiMenuState};
use cs_clientcore::sound::{PITCH_NORM, SoundStart};
use cs_clientcore::{
    ConnState, Connection, ConnectionConfig, ConsoleCommand, SoundCommand, ViewAngleUpdate,
    VoiceEvent,
};
use cs_cvar::{CVarFlags, CVarRegistry, EngineAction};
use cs_local::{
    FRAME_SECS, LocalGame, LocalOptions, ModLogEntry, PythonReloadReport, inspect_python_plugin,
    json_escape, mod_logs_to_json, normalize_python_plugin_name,
};
use cs_mod_api::{HudDrawCmd, MOD_CAPABILITY_KEY, ModManifestPacket, USERMSG_MOD_MANIFEST};
use cs_mod_host::{ClientModHost, ClientModTransfer};
use cs_platform::{ConfigStorage, MemoryStorage};
use cs_pm::collision::{Hull, WorldCollision};
use cs_pm::ljstats::{JumpFrameInput, JumpStats, JumpTracker};
use cs_proto48::crypto::md5_hex;
use cs_proto48::info::InfoString;
use cs_transport::{ChannelHandle, ChannelTransport, PeerAddr};
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

use crate::input_web::{WebEguiBridge, WebInputState, compute_mouse_move_params, dom_code_digit};

const MAX_STEP: f64 = 0.1;
/// Upper bound on 100 Hz local listen-server simulation ticks executed inside a single browser
/// animation frame. Prevents a single-threaded WASM hitch (>40 ms) from running 10 back-to-back
/// ticks and locking the browser tab in a 0 FPS spiral-of-death.
pub const MAX_LOCAL_STEPS_PER_FRAME: usize = 4;
const WEB_ROOM_IR_SAMPLE_RATE: u32 = 22_050;

/// Rolling performance snapshot exposed to JavaScript via `window.cs16Web.perfStats()`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WebPerfSnapshot {
    pub fps: f64,
    pub frame_ms: f64,
    pub step_ms: f64,
    pub ui_ms: f64,
    pub render_ms: f64,
    pub local_ticks: u32,
}

/// Lightweight rolling EMA frame-time tracker updated once per `step_and_render` call.
#[derive(Debug, Clone, Copy, Default)]
pub struct WebPerfTracker {
    samples: u64,
    fps: f64,
    frame_ms: f64,
    step_ms: f64,
    ui_ms: f64,
    render_ms: f64,
    local_ticks: u32,
}

impl WebPerfTracker {
    pub const fn new() -> Self {
        Self {
            samples: 0,
            fps: 0.0,
            frame_ms: 0.0,
            step_ms: 0.0,
            ui_ms: 0.0,
            render_ms: 0.0,
            local_ticks: 0,
        }
    }

    /// Records a single animation frame's wall-clock interval (`frame_interval_ms`), phase CPU
    /// durations (`step_ms`, `ui_ms`, `render_ms`), and `local_ticks` stepped this frame.
    pub fn record_frame(
        &mut self,
        frame_interval_ms: f64,
        step_ms: f64,
        ui_ms: f64,
        render_ms: f64,
        local_ticks: u32,
    ) {
        let clean = |v: f64| if v.is_finite() && v >= 0.0 { v } else { 0.0 };
        let step_ms = clean(step_ms);
        let ui_ms = clean(ui_ms);
        let render_ms = clean(render_ms);
        let cpu_ms = step_ms + ui_ms + render_ms;
        let dt_ms = if frame_interval_ms.is_finite() && frame_interval_ms > 0.0 {
            frame_interval_ms.clamp(0.1, 5000.0)
        } else {
            cpu_ms.max(0.1)
        };
        let inst_fps = (1000.0 / dt_ms).clamp(0.0, 1000.0);

        if self.samples == 0 {
            self.fps = inst_fps;
            self.frame_ms = dt_ms;
            self.step_ms = step_ms;
            self.ui_ms = ui_ms;
            self.render_ms = render_ms;
        } else {
            const ALPHA: f64 = 0.15;
            let keep = 1.0 - ALPHA;
            self.fps = self.fps * keep + inst_fps * ALPHA;
            self.frame_ms = self.frame_ms * keep + dt_ms * ALPHA;
            self.step_ms = self.step_ms * keep + step_ms * ALPHA;
            self.ui_ms = self.ui_ms * keep + ui_ms * ALPHA;
            self.render_ms = self.render_ms * keep + render_ms * ALPHA;
        }
        self.local_ticks = local_ticks;
        self.samples = self.samples.saturating_add(1);
    }

    pub fn snapshot(&self) -> WebPerfSnapshot {
        WebPerfSnapshot {
            fps: self.fps,
            frame_ms: self.frame_ms,
            step_ms: self.step_ms,
            ui_ms: self.ui_ms,
            render_ms: self.render_ms,
            local_ticks: self.local_ticks,
        }
    }

    pub fn sample_count(&self) -> u64 {
        self.samples
    }
}

/// Plain audio event forwarded to the browser's `WebAudioMixer`.
#[derive(Debug, Clone, PartialEq)]
pub enum WebAudioEvent {
    Play2d {
        path: String,
        volume: f32,
        pitch: u8,
        entity: u16,
        channel: u8,
        /// Loop start point in **seconds** (`frame as f64 / wav_sample_rate as f64`).
        loop_start_sec: Option<f64>,
        /// Loop end point in **seconds** (`frame as f64 / wav_sample_rate as f64`).
        loop_end_sec: Option<f64>,
        delay_sec: f32,
    },
    Play3d {
        path: String,
        volume: f32,
        pitch: u8,
        attenuation: f32,
        pos: [f32; 3],
        listener: [f32; 3],
        right: [f32; 3],
        occluded: bool,
        entity: u16,
        channel: u8,
        is_static: bool,
        /// Loop start point in **seconds** (`frame as f64 / wav_sample_rate as f64`).
        loop_start_sec: Option<f64>,
        /// Loop end point in **seconds** (`frame as f64 / wav_sample_rate as f64`).
        loop_end_sec: Option<f64>,
        delay_sec: f32,
    },
    UpdateChannel {
        entity: u16,
        channel: u8,
        volume: Option<f32>,
        pitch: Option<u8>,
        pos: Option<[f32; 3]>,
        pan: Option<f32>,
        occluded: Option<bool>,
    },
    StopChannel {
        entity: u16,
        channel: u8,
    },
    StopAll,
    SetRoomType(u16),
    /// Wet-only stereo impulse response synthesized directly from `cs_client::audio::dsp::RoomDsp`
    /// (`sx_presets[room_type]`) for WebAudio `ConvolverNode`.
    SetRoomIr {
        room_type: u16,
        sample_rate: u32,
        left: Vec<f32>,
        right: Vec<f32>,
    },
    SetUnderwater(bool),
    SetFade {
        gain: f32,
    },
    PlayMusic {
        path: String,
        looping: bool,
        volume: f32,
    },
    SetMusicVolume(f32),
    /// `mp3 pause` / `cd pause`.
    PauseMusic,
    /// `mp3 resume` / `cd resume`.
    ResumeMusic,
    StopMusic,
    VoicePcm {
        speaker: u8,
        sample_rate: u32,
        samples: Vec<f32>,
        volume: f32,
    },
    /// Starts (`true`) or stops (`false`) browser `getUserMedia` microphone capture bound to `+voicerecord`.
    SetVoiceCapture(bool),
}

/// Safe allowlisted `svc_stufftext` actions handled by the web shell without re-parsing untrusted
/// server arguments through `CVarRegistry::execute_script` (1-to-1 parity with `cs-client`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellStuffAction {
    CloseMenu,
    PlaySound(String),
    SpeakSentence(String),
    Mp3(Vec<String>),
    Cd(Vec<String>),
    StopSound,
    Echo(String),
}

/// Allowlisted `svc_stufftext` commands handled by the shell without re-parsing through `execute_script`.
pub fn classify_shell_command(cmd: &ConsoleCommand) -> Option<ShellStuffAction> {
    match cmd.name.to_ascii_lowercase().as_str() {
        "slot10" => Some(ShellStuffAction::CloseMenu),
        "stopsound" => Some(ShellStuffAction::StopSound),
        "echo" => Some(ShellStuffAction::Echo(cmd.args.join(" "))),
        "mp3"
            if matches!(
                cmd.args.first().map(String::as_str),
                Some("play" | "loop" | "stop")
            ) =>
        {
            Some(ShellStuffAction::Mp3(cmd.args.clone()))
        }
        "cd" if matches!(
            cmd.args.first().map(String::as_str),
            Some("play" | "loop" | "stop" | "off")
        ) =>
        {
            Some(ShellStuffAction::Cd(cmd.args.clone()))
        }
        "spk" | "speak" | "play" => {
            if cmd.args.len() != 1 {
                return None;
            }
            let sample = cmd.args[0].trim();
            if sample.is_empty()
                || sample.starts_with(['/', '\\'])
                || sample.contains("..")
                || sample.contains([';', '\n', '\r', '\0'])
            {
                return None;
            }
            if (cmd.name.eq_ignore_ascii_case("spk") || cmd.name.eq_ignore_ascii_case("speak"))
                && !sample.to_ascii_lowercase().ends_with(".wav")
            {
                Some(ShellStuffAction::SpeakSentence(sample.to_string()))
            } else {
                Some(ShellStuffAction::PlaySound(sample.to_string()))
            }
        }
        _ => None,
    }
}

/// Planned spectator picture-in-picture inset for the current frame (`spec_pip`).
pub struct WebInsetPlan {
    pub plan: cs_client::spectator_inset::InsetPlan,
    pub rect: [u32; 4],
    pub request: Option<InsetRequest>,
}

/// Synthesizes a wet-only stereo impulse response directly from the retail GoldSrc `RoomDsp`
/// (`sx_presets[room_type]`). Returns empty vectors for `room_type == 0` (100% dry passthrough).
pub fn synthesize_room_ir(room_type: u16, sample_rate: u32) -> (Vec<f32>, Vec<f32>) {
    let idx = usize::from(room_type);
    if idx == 0 || idx >= NUM_ROOM_TYPES {
        return (Vec::new(), Vec::new());
    }
    let sr = sample_rate.clamp(11_025, 48_000);
    let mut dsp = RoomDsp::new(sr);
    dsp.set_room_type(room_type);
    // Ramp `wet_ramp` close to 1.0 with zero input so all delay lines remain strictly silent.
    for _ in 0..600 {
        let _ = dsp.process_frame(0.0, 0.0);
    }
    let max_len = ((sr as usize) * 3) / 2; // up to 1.5 s tail
    let mut left = Vec::with_capacity(max_len);
    let mut right = Vec::with_capacity(max_len);
    // Feed 0.5 amplitude impulse so dry + wet never clips on sample 0, then subtract dry and scale x2.
    let (l0, r0) = dsp.process_frame(0.5, 0.5);
    left.push(((l0 - 0.5) * 2.0).clamp(-1.0, 1.0));
    right.push(((r0 - 0.5) * 2.0).clamp(-1.0, 1.0));
    let mut last_nonzero = 0usize;
    for i in 1..max_len {
        let (l, r) = dsp.process_frame(0.0, 0.0);
        let wl = (l * 2.0).clamp(-1.0, 1.0);
        let wr = (r * 2.0).clamp(-1.0, 1.0);
        if wl.abs() > 1e-4 || wr.abs() > 1e-4 {
            last_nonzero = i;
        }
        left.push(wl);
        right.push(wr);
    }
    let trimmed_len = (last_nonzero + 64).clamp(256, max_len);
    left.truncate(trimmed_len);
    right.truncate(trimmed_len);
    (left, right)
}

#[derive(Debug, Clone)]
struct TrackedWebChannel {
    entity: u16,
    channel: u8,
    is_static: bool,
    path: String,
    loop_start_sec: Option<f64>,
    loop_end_sec: Option<f64>,
    origin: Vec3,
    base_volume: f32,
    attenuation: f32,
    pitch: u8,
    last_gain: f32,
    last_pan: f32,
    last_occluded: bool,
    started: bool,
}

/// GPU/UI texture & palette context passed into [`WebClientState::draw_ui`].
pub struct WebUiRenderCtx<'a> {
    pub hud_sprites: Option<&'a HudSprites>,
    pub bg_texture: Option<&'a egui::TextureHandle>,
    pub steam_icon: Option<&'a egui::TextureHandle>,
    pub client_palette: ClientPalette,
    pub vgui_palette: VguiPalette,
    pub view: Option<&'a FrameView>,
    pub gpu_adapter: &'a str,
    pub gpu_backend: &'a str,
    pub rtx_supported: bool,
    pub rtx_unavailable_reason: Option<&'a str>,
}

pub enum SessionMode {
    Idle,
    Local {
        game: Box<LocalGame>,
        pending: f64,
    },
    Remote {
        conn: Box<Connection<ChannelTransport>>,
        handle: ChannelHandle,
        now: f64,
    },
}

/// Signal emitted when `WebClientState::step` detects the active map changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapSyncAction {
    None,
    Load(String),
    Unload,
}

/// Output of one simulation/view tick before GPU rendering.
pub struct StepOutput {
    pub view: Option<FrameView>,
    pub new_registry: Option<ModelRegistry>,
    pub map_sync: MapSyncAction,
    pub local_ticks: u32,
}

/// Complete non-GPU web client state, shared between native tests and the `wasm32` canvas loop.
pub struct WebClientState {
    staged_files: Vec<(String, Vec<u8>)>,
    pub vfs: Option<Vfs>,
    pub storage: Box<dyn ConfigStorage>,
    pub cvars: CVarRegistry,
    pub camera: Camera,
    /// `CAM_Think` state (`thirdperson` / `firstperson`), shared with the native shell.
    pub third_cam: cs_clientcore::camera::CameraState,
    pub input: WebInputState,
    pub egui_bridge: WebEguiBridge,
    pub view: ViewBuilder,
    pub session: SessionMode,
    loaded_map: Option<String>,
    loaded_bsp: Option<Arc<BspMap>>,
    collision: Option<Arc<WorldCollision>>,
    audio_unlocked: bool,
    queued_audio: Vec<WebAudioEvent>,
    tracked_channels: BTreeMap<(u16, u8), TrackedWebChannel>,
    next_static_anon_chan: u8,
    sentences: SentenceTable,
    sound_fade: SoundFadeState,
    music: MusicController,
    voice: VoiceManager,
    last_room_type: u16,
    last_underwater: bool,
    last_fade_gain: f32,
    last_voice_capture: bool,
    pending_mouse_delta: (f64, f64),
    prev_mouse_delta: (f32, f32),
    pub inset_texture_id: Option<egui::TextureId>,
    weapon_buckets: WeaponBucketState,
    crosshair_state: CrosshairState,
    crosshair_shots_fired: i32,
    crosshair_last_weapon: u8,
    crosshair_last_clip: i32,
    crosshair_last_shot_time: f64,
    last_dt: f32,
    fps_smooth: f32,
    frame_ms_smooth: f32,
    pub last_render_stats: BspRenderStats,
    pub mouse_sens_scale: f32,
    pub loc: Option<LocalizationTable>,
    pub titles: TitlesTable,
    pub available_maps: Vec<String>,
    pub vgui_rt: VguiRuntime,
    pub menu_ui: MainMenuUi,
    pub console_ui: ConsoleUi,
    pub options_ui: OptionsUi,
    pub chat_ui: ChatInputUi,
    pub buy_team_class_ui: BuyClassTeamMenuUi,
    pub motd_ui: MotdVguiUi,
    pub spectator_ui: SpectatorVguiUi,
    pub command_menu_ui: CommandMenuUi,
    pub loading_ui: LoadingDialogUi,
    pub player_list_ui: PlayerListDialogUi,
    pub demo_player_ui: DemoPlayerUi,
    pub password_ui: ServerPasswordUi,
    pub disconnect_err_ui: DisconnectErrorDialog,
    overview_tex: Option<OverviewMapTex>,
    /// `gfx.wad`'s `PAUSED` picture: not tried yet / tried and absent / loaded.
    paused_plaque: Option<Option<PausedPlaque>>,
    overview_map_name: String,
    scoreboard_toggled: bool,
    motd_shown: bool,
    was_modal_open: bool,
    buy_scripts_synced: bool,
    pub hud_anim: HudAnimState,
    time_sec: f32,
    pub mod_transfer: ClientModTransfer,
    pub mod_host: ClientModHost,
    mounted_mod_ids: Vec<String>,
    last_mod_hud: Vec<HudDrawCmd>,
    p2p_host: bool,
    pending_python_plugins: BTreeMap<String, (String, PythonReloadReport)>,
    mod_log_queue: Vec<ModLogEntry>,
    hud_deaths: Vec<(DeathNotice, f64)>,
    hud_chat: Vec<(HudChatEntry, f64)>,
    hud_notify: Vec<(String, f64)>,
    hud_center: Option<(String, f64)>,
    hud_pickups: Vec<PickupHistoryEntry>,
    last_hud_resets: u32,
    hud_menu_since: Option<(f64, String)>,
    console_notify_lines: Vec<(String, f64)>,
    last_log_seen: usize,
    voice_player_scales: [f32; 32],
    lj_tracker: JumpTracker,
    last_ljstats: Option<(f64, JumpStats)>,
    pub pending_remote_connect: Option<String>,
    pub pending_screenshot: Option<String>,
    pub hd_models_dirty: bool,
    pub last_connect_addr: Option<String>,
    synced_aliases: Vec<(String, String)>,
    wav_loop_cache: HashMap<String, (Option<f64>, Option<f64>)>,
    wav_dur_cache: HashMap<String, f32>,
}

#[derive(Clone, Copy)]
struct VoxSpatial {
    pos: [f32; 3],
    listener: [f32; 3],
    right: [f32; 3],
    attenuation: f32,
    entity: u16,
    channel: u8,
}

impl Default for WebClientState {
    fn default() -> Self {
        Self::new(Box::new(MemoryStorage::default()))
    }
}

impl WebClientState {
    pub fn new(storage: Box<dyn ConfigStorage>) -> Self {
        let mut cvars = CVarRegistry::new_with_defaults();
        if cvars.get("v_idlescale").is_none() {
            cvars.register(
                "v_idlescale",
                "0",
                CVarFlags::NONE,
                "GoldSrc V_AddIdle view sway scale",
            );
        }
        if let Some(cfg) = storage.load("config.cfg") {
            let _ = cvars.execute_script(&cfg);
        }
        cvars.clear_dirty();
        let last_log_seen = cvars.log_lines().len();
        Self {
            staged_files: Vec::new(),
            vfs: None,
            storage,
            cvars,
            camera: Camera::default(),
            third_cam: cs_clientcore::camera::CameraState::default(),
            input: WebInputState::new(),
            egui_bridge: WebEguiBridge::default(),
            view: ViewBuilder::new(),
            session: SessionMode::Idle,
            loaded_map: None,
            loaded_bsp: None,
            collision: None,
            audio_unlocked: false,
            queued_audio: Vec::new(),
            tracked_channels: BTreeMap::new(),
            next_static_anon_chan: 128,
            sentences: SentenceTable::default(),
            sound_fade: SoundFadeState::default(),
            music: MusicController::new(),
            voice: VoiceManager::new(),
            last_room_type: 0,
            last_underwater: false,
            last_fade_gain: 1.0,
            last_voice_capture: false,
            pending_mouse_delta: (0.0, 0.0),
            prev_mouse_delta: (0.0, 0.0),
            inset_texture_id: None,
            weapon_buckets: WeaponBucketState::default(),
            crosshair_state: CrosshairState::default(),
            crosshair_shots_fired: 0,
            crosshair_last_weapon: 0,
            crosshair_last_clip: 0,
            crosshair_last_shot_time: 0.0,
            last_dt: 0.016,
            fps_smooth: 60.0,
            frame_ms_smooth: 16.67,
            last_render_stats: BspRenderStats {
                draw_calls: 0,
                triangles: 0,
            },
            mouse_sens_scale: 1.0,
            loc: None,
            titles: TitlesTable::default(),
            available_maps: Vec::new(),
            vgui_rt: VguiRuntime::new(),
            menu_ui: MainMenuUi::default(),
            console_ui: ConsoleUi::default(),
            options_ui: OptionsUi::default(),
            chat_ui: ChatInputUi::default(),
            buy_team_class_ui: BuyClassTeamMenuUi::default(),
            motd_ui: MotdVguiUi::default(),
            spectator_ui: SpectatorVguiUi::default(),
            command_menu_ui: CommandMenuUi::default(),
            loading_ui: LoadingDialogUi::default(),
            player_list_ui: PlayerListDialogUi::default(),
            demo_player_ui: DemoPlayerUi::default(),
            password_ui: ServerPasswordUi::default(),
            disconnect_err_ui: DisconnectErrorDialog::default(),
            overview_tex: None,
            paused_plaque: None,
            overview_map_name: String::new(),
            scoreboard_toggled: false,
            motd_shown: false,
            was_modal_open: true,
            buy_scripts_synced: false,
            hud_anim: HudAnimState::default(),
            time_sec: 0.0,
            mod_transfer: ClientModTransfer::default(),
            mod_host: ClientModHost::new(),
            mounted_mod_ids: Vec::new(),
            last_mod_hud: Vec::new(),
            p2p_host: false,
            pending_python_plugins: BTreeMap::new(),
            mod_log_queue: Vec::new(),
            hud_deaths: Vec::new(),
            hud_chat: Vec::new(),
            hud_notify: Vec::new(),
            hud_center: None,
            hud_pickups: Vec::new(),
            last_hud_resets: 0,
            hud_menu_since: None,
            console_notify_lines: Vec::new(),
            last_log_seen,
            voice_player_scales: [1.0; 32],
            lj_tracker: JumpTracker::default(),
            last_ljstats: None,
            pending_remote_connect: None,
            pending_screenshot: None,
            hd_models_dirty: false,
            last_connect_addr: None,
            synced_aliases: Vec::new(),
            wav_loop_cache: HashMap::new(),
            wav_dur_cache: HashMap::new(),
        }
    }

    pub fn mount_file(&mut self, path: impl Into<String>, bytes: Vec<u8>) {
        self.staged_files.push((path.into(), bytes));
    }

    /// Extracts a ZIP archive (Stored or Deflate, CRC-32 verified, path-traversal guarded) and
    /// stages every accepted GoldSrc/mod asset into the layered VFS queue with automatic layer
    /// inference when the archive omits a `cstrike/` or `valve/` top-level prefix.
    pub fn mount_zip(&mut self, zip_bytes: &[u8]) -> Result<usize, String> {
        const MAX_VFS_ZIP_ENTRIES: usize = 32_768;
        const MAX_VFS_ZIP_BYTES: usize = 512 * 1024 * 1024;
        const LAYERS: &[&str] = &[
            "cstrike",
            "cstrike_hd",
            "cstrike_downloads",
            "cstrike_addon",
            "cstrike_lv",
            "valve",
            "valve_hd",
            "valve_addon",
            "valve_lv",
            "platform",
            "mods",
            "localization",
        ];
        const SUBDIRS: &[&str] = &[
            "maps",
            "models",
            "sprites",
            "sound",
            "gfx",
            "resource",
            "overviews",
            "media",
            "addons",
            "cl_dlls",
            "dlls",
            "events",
            "classes",
        ];
        const ALLOWED_EXT: &[&str] = &[
            "bsp", "wad", "mdl", "spr", "wav", "mp3", "tga", "bmp", "res", "txt", "cfg", "sc",
            "lst", "vdf", "db", "ttf", "fon", "nav", "rc", "scr", "dem", "gam", "ini", "amxx",
            "py", "wasm", "csmod",
        ];

        let entries = cs_mod_api::CsModArchive::read_zip_with_limits(
            zip_bytes,
            MAX_VFS_ZIP_ENTRIES,
            MAX_VFS_ZIP_BYTES,
        )
        .map_err(|e| e.to_string())?;

        let has_layer = entries.keys().any(|k| {
            k.split('/')
                .any(|seg| LAYERS.iter().any(|l| seg.eq_ignore_ascii_case(l)))
        });

        let mut count = 0usize;
        for (raw_path, data) in entries {
            let ext = raw_path
                .rsplit_once('.')
                .map(|(_, e)| e.to_ascii_lowercase());
            let Some(ext) = ext else {
                continue;
            };
            if !ALLOWED_EXT.contains(&ext.as_str()) {
                continue;
            }
            let norm_path = if has_layer {
                raw_path
            } else {
                let segs: Vec<&str> = raw_path.split('/').filter(|s| !s.is_empty()).collect();
                if segs.len() >= 2 && !SUBDIRS.iter().any(|d| segs[0].eq_ignore_ascii_case(d)) {
                    format!("cstrike/{}", segs[1..].join("/"))
                } else {
                    format!("cstrike/{}", segs.join("/"))
                }
            };
            self.mount_file(norm_path, data);
            count += 1;
        }
        Ok(count)
    }

    pub fn finish_mount(&mut self) {
        let entries = std::mem::take(&mut self.staged_files);
        if !entries.is_empty() {
            let vfs = Vfs::from_layered_memory(entries, VfsConfig::default());
            self.load_vfs_resources(&vfs);
            self.vfs = Some(vfs);
            self.exec_startup_config_chain();
        }
    }

    pub fn set_vfs(&mut self, vfs: Vfs) {
        self.load_vfs_resources(&vfs);
        self.vfs = Some(vfs);
        self.exec_startup_config_chain();
    }

    /// Generates and mounts the clean-room `dm_rusthouse` Instant Demo asset pack as a
    /// lowest-priority fallback layer (never shadowing already-mounted Steam `cstrike`/`valve`
    /// assets). Returns `(file_count, total_bytes)`.
    pub fn mount_instant_demo(&mut self) -> (usize, usize) {
        let pack = build_instant_demo_pack();
        let summary = (pack.file_count(), pack.total_bytes());
        match self.vfs.as_mut() {
            Some(vfs) => {
                pack.mount_as_fallback(vfs);
                self.available_maps = vfs.list_maps();
                self.vgui_rt.invalidate_cache();
                self.wav_loop_cache.clear();
                self.wav_dur_cache.clear();
            }
            None => {
                let vfs = pack.to_vfs();
                self.load_vfs_resources(&vfs);
                self.vfs = Some(vfs);
                self.exec_startup_config_chain();
            }
        }
        summary
    }

    /// Mounts the clean-room `dm_rusthouse` demo pack as a lowest-priority fallback and
    /// immediately launches a local ZBot match (e.g. `bots = 9` for 5v5) with auto-join into
    /// active gameplay.
    pub fn start_instant_demo(&mut self, bots: u32) -> Result<(usize, usize), String> {
        let summary = self.mount_instant_demo();
        self.start_local(DEMO_MAP_NAME, bots)?;
        self.motd_shown = true;
        self.motd_ui.open = false;
        if let SessionMode::Local { game, .. } = &mut self.session {
            let preserve_mod_menu = !self.pending_python_plugins.is_empty();
            game.connection_mut().execute_local("jointeam 2");
            game.run_frames(4);
            game.connection_mut().execute_local("joinclass 1");
            game.run_frames(8);
            let hud = &mut game.connection_mut().fx_mut().hud;
            if !preserve_mod_menu {
                hud.menu = None;
            }
            hud.vgui_menu = None;
        }
        self.buy_team_class_ui.close();
        Ok(summary)
    }

    fn load_vfs_resources(&mut self, vfs: &Vfs) {
        let mut sentences = SentenceTable::default();
        for bytes in vfs.read_all_layers("sound/sentences.txt") {
            sentences.parse_append(&String::from_utf8_lossy(&bytes));
        }
        if !sentences.is_empty() {
            self.sentences = sentences;
        }
        let lang = self.cvars.get_str("cl_language").to_string();
        self.loc = Some(LocalizationTable::load_language(vfs, &lang));
        self.titles = TitlesTable::load(vfs);
        self.available_maps = vfs.list_maps();
        self.vgui_rt.invalidate_cache();
        self.vgui_rt.load_scheme_fonts(vfs);
        self.menu_ui.load_resources(vfs, &lang);
        self.options_ui.load_resources(vfs);
        self.spectator_ui.load_assets(vfs);
        self.command_menu_ui.load_from_vfs(vfs);
        self.overview_tex = None;
        self.overview_map_name.clear();
        self.wav_loop_cache.clear();
        self.wav_dur_cache.clear();
    }

    /// Executes the GoldSrc startup config chain (`valve.rc` -> `config.cfg` -> `autoexec.cfg` ->
    /// `userconfig.cfg`) from mounted VFS + `ConfigStorage` (`localStorage`), with depth & cycle
    /// protection. User-saved `storage` `config.cfg` runs after VFS `config.cfg` so saved user
    /// binds & CVars persist cleanly across reloads.
    pub fn exec_startup_config_chain(&mut self) {
        let mut visited: HashSet<String> = HashSet::new();
        let mut stack: Vec<(String, usize)> = vec![
            ("userconfig.cfg".to_string(), 0),
            ("autoexec.cfg".to_string(), 0),
            ("config.cfg".to_string(), 0),
            ("valve.rc".to_string(), 0),
        ];
        while let Some((file, depth)) = stack.pop() {
            if depth > 16 {
                continue;
            }
            let norm = file.trim().replace('\\', "/").to_ascii_lowercase();
            if norm.is_empty() || !visited.insert(norm.clone()) {
                continue;
            }
            let mut sources: Vec<String> = Vec::new();
            if let Some(v) = &self.vfs
                && let Ok(content) = v.read_string_lossy(&file)
            {
                sources.push(content);
            }
            if let Some(content) = self.storage.load(&norm) {
                sources.push(content);
            }
            for content in sources {
                let actions = self.cvars.execute_script(&content);
                let mut nested: Vec<String> = actions
                    .into_iter()
                    .filter_map(|a| match a {
                        EngineAction::ExecFile(next) => Some(next),
                        _ => None,
                    })
                    .collect();
                nested.reverse();
                for next in nested {
                    stack.push((next, depth + 1));
                }
            }
        }
        self.cvars.clear_dirty();
    }

    /// Serializes ALL archived CVars + ALL `bind`s in retail CS 1.6 `config.cfg` format.
    pub fn write_config_cfg(&self) -> String {
        self.cvars.serialize_config()
    }

    /// Persists full `write_config_cfg()` to `ConfigStorage` (`localStorage` in browsers).
    pub fn save_config(&mut self) {
        let data = self.write_config_cfg();
        let _ = self.storage.save("config.cfg", &data);
        // Always clear dirty even if storage fails (e.g. private browsing / quota exceeded)
        // so `draw_ui` does not re-serialize and throw on every single animation frame.
        self.cvars.clear_dirty();
    }

    pub fn list_maps(&self) -> Vec<String> {
        self.vfs.as_ref().map_or_else(Vec::new, Vfs::list_maps)
    }

    pub fn read_file(&self, path: &str) -> Option<Vec<u8>> {
        self.vfs.as_ref()?.read_bytes(path).ok()
    }

    pub fn is_audio_unlocked(&self) -> bool {
        self.audio_unlocked
    }

    pub fn unlock_audio(&mut self) {
        self.audio_unlocked = true;
    }

    pub fn is_in_game(&self) -> bool {
        self.conn_state() == Some(ConnState::InGame)
    }

    /// Returns `true` when any VGUI2 menu, console, options, chat, buy/team/class, MOTD,
    /// command menu, or modal dialog is open (pointer lock MUST be disengaged).
    pub fn any_modal_open(&self) -> bool {
        self.menu_ui.visible
            || self.console_ui.open
            || self.options_ui.open
            || self.chat_ui.open
            || self.motd_ui.open
            || self.buy_team_class_ui.active_res.is_some()
            || self.command_menu_ui.open
            || self.loading_ui.visible
            || self.player_list_ui.open
            || self.demo_player_ui.open
            || self.password_ui.open
            || self.disconnect_err_ui.open
            || !self.mod_transfer.pending_approvals().is_empty()
    }

    /// Returns `true` when the browser canvas should hold pointer lock for live FPS gameplay.
    pub fn wants_mouse_capture(&self) -> bool {
        self.is_in_game() && !self.any_modal_open()
    }

    /// Returns the number of tracked 3D ambient/looping channels kept alive for per-frame updates.
    pub fn tracked_channel_count(&self) -> usize {
        self.tracked_channels.len()
    }

    /// Returns `true` if `(entity, channel)` is currently tracked as an active WebAudio channel.
    pub fn has_tracked_channel(&self, entity: u16, channel: u8) -> bool {
        self.tracked_channels.contains_key(&(entity, channel))
    }

    /// Takes any remote server address requested from in-canvas UI (`ServerBrowser` / `connect`).
    pub fn take_pending_remote_connect(&mut self) -> Option<String> {
        self.pending_remote_connect.take()
    }

    /// Takes any queued screenshot filename requested by `F5` (`snapshot` / `screenshot`).
    pub fn take_pending_screenshot(&mut self) -> Option<String> {
        self.pending_screenshot.take()
    }

    /// Forwards a DOM `pointermove` position (canvas physical pixels) to `egui::RawInput`.
    pub fn on_ui_pointer_move(&mut self, x: f32, y: f32) {
        self.egui_bridge.push_pointer_move(x, y);
    }

    /// Forwards a DOM `pointerdown`/`pointerup` event (canvas physical pixels) to `egui::RawInput`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_ui_pointer_button(
        &mut self,
        x: f32,
        y: f32,
        button: u32,
        pressed: bool,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) {
        self.egui_bridge
            .push_pointer_button(x, y, button, pressed, ctrl, shift, alt, meta);
    }

    /// Forwards a DOM `pointerleave` event to `egui::RawInput`.
    pub fn on_ui_pointer_gone(&mut self) {
        self.egui_bridge.push_pointer_gone();
    }

    /// Forwards a DOM `wheel` event while UI/menus are unlocked to `egui::RawInput`.
    #[allow(clippy::too_many_arguments)]
    pub fn on_ui_wheel(
        &mut self,
        dx: f32,
        dy: f32,
        delta_mode: u32,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) {
        self.egui_bridge
            .push_wheel(dx, dy, delta_mode, ctrl, shift, alt, meta);
    }

    /// Forwards direct DOM text input into `egui::RawInput`.
    pub fn on_ui_text(&mut self, text: &str) {
        self.egui_bridge.push_text(text);
    }

    /// Forwards a DOM `paste` clipboard payload into `egui::RawInput`.
    pub fn on_ui_paste(&mut self, text: &str) {
        self.egui_bridge.push_paste(text);
    }

    /// Drains queued DOM UI events into an `egui::RawInput` locked to `pixels_per_point = 1.0`.
    pub fn take_egui_raw_input(
        &mut self,
        width: f32,
        height: f32,
        time_secs: f64,
        dt: f32,
    ) -> egui::RawInput {
        self.egui_bridge
            .take_raw_input(width, height, time_secs, dt)
    }

    /// Ingests a custom server usermsg (`CsModManifest`, `CsModChunk`, or mod-defined usermsg),
    /// tracking every session mod ID whose `.csmod` assets may mount into [`Self::vfs`].
    pub fn ingest_mod_usermsg(&mut self, name: &str, payload: &[u8]) {
        if name == USERMSG_MOD_MANIFEST
            && let Some(pkt) = ModManifestPacket::decode(payload)
            && !self.mounted_mod_ids.iter().any(|id| id == &pkt.entry.id)
        {
            self.mounted_mod_ids.push(pkt.entry.id);
        }
        if !self
            .mod_transfer
            .ingest_usermsg(name, payload, &mut self.mod_host, self.vfs.as_mut())
        {
            self.mod_host.on_usermsg(name, payload);
        }
    }

    /// Unmounts every `.csmod` asset overlay installed during the current session so custom
    /// assets from Server A never leak into Server B or offline `New Game` sessions.
    pub fn unmount_session_mod_assets(&mut self) -> bool {
        let mut ids = std::mem::take(&mut self.mounted_mod_ids);
        for pending in self.mod_transfer.pending_approvals() {
            if !ids.iter().any(|id| id == &pending.entry.id) {
                ids.push(pending.entry.id);
            }
        }
        let mut any_unmounted = false;
        if let Some(vfs) = &mut self.vfs {
            for id in &ids {
                if vfs.unmount_mod_assets(id) {
                    any_unmounted = true;
                }
            }
        }
        if any_unmounted && let Some(vfs) = self.vfs.clone() {
            self.load_vfs_resources(&vfs);
        }
        any_unmounted
    }

    /// Samples the loaded BSP world lightmap at `pos` (`R_LightPoint`) with live lightstyles.
    pub fn sample_light_point(&self, pos: Vec3, lightstyles: &[f32; 64]) -> Vec3 {
        self.loaded_bsp
            .as_ref()
            .map(|b| b.sample_light_point_styled(pos, lightstyles))
            .unwrap_or(Vec3::splat(0.95))
    }

    pub fn start_local(&mut self, map: &str, bots: u32) -> Result<(), String> {
        self.start_local_mode(map, bots, 16, false)
    }

    /// Starts an in-browser listen server supporting the local host player plus external
    /// WebRTC DataChannel peers (`1..max_players`, clamped to `2..=16`).
    pub fn start_p2p_host(&mut self, map: &str, bots: u32, max_players: u8) -> Result<(), String> {
        self.start_local_mode(map, bots, max_players.clamp(2, 16), true)
    }

    fn start_local_mode(
        &mut self,
        map: &str,
        bots: u32,
        max_clients: u8,
        p2p_host: bool,
    ) -> Result<(), String> {
        self.disconnect();
        let vfs = self
            .vfs
            .as_ref()
            .ok_or_else(|| "no Half-Life / cstrike folder mounted".to_string())?
            .clone();
        let opts = self.local_options(bots, max_clients);
        let game = LocalGame::start(&vfs, map, &opts)?;
        let bsp = BspMap::load(&vfs, map).ok().map(Arc::new);
        self.configure_local_game(game, bsp, Some(vfs), p2p_host);
        Ok(())
    }

    fn local_options(&self, bots: u32, max_clients: u8) -> LocalOptions {
        let name = self.cvars.get_str("name").to_string();
        let initial_cvars: Vec<(String, String)> = [
            "bot_difficulty",
            "bot_join_team",
            "bot_chatter",
            "bot_join_after_player",
            "mp_startmoney",
            "mp_freezetime",
            "mp_roundtime",
            "mp_buytime",
            "mp_c4timer",
            "violence_hblood",
            "violence_ablood",
        ]
        .iter()
        .filter_map(|&k| {
            let v = self.cvars.get_str(k);
            (!v.is_empty()).then(|| (k.to_string(), v.to_string()))
        })
        .collect();
        let initial_python_plugins: Vec<(String, String)> = self
            .pending_python_plugins
            .iter()
            .map(|(id, (code, _))| (id.clone(), code.clone()))
            .collect();
        LocalOptions {
            max_clients,
            bots,
            player_name: if name.is_empty() {
                "Player".to_string()
            } else {
                name
            },
            text_menus: !self.cvars.get_bool("_vgui_menus"),
            initial_cvars,
            enable_mods: true,
            initial_python_plugins,
            ..LocalOptions::default()
        }
    }

    fn configure_local_game(
        &mut self,
        mut game: LocalGame,
        bsp: Option<Arc<BspMap>>,
        vfs: Option<Vfs>,
        p2p_host: bool,
    ) {
        let names = self.view.names();
        let coll = bsp
            .as_deref()
            .map(|b| Arc::new(WorldCollision::from_bsp(b)));
        self.collision = coll.clone();
        self.loaded_map = None;
        self.loaded_bsp = bsp.clone();
        self.view.reset_map();
        self.view.set_map_bounds(coll.as_deref());
        self.view.set_map_bsp(bsp);
        self.view.set_world_context(coll.clone(), vfs.clone());
        let materials_txt = vfs
            .as_ref()
            .and_then(|v| v.read_bytes("sound/materials.txt").ok());
        let conn = game.connection_mut();
        conn.frames_mut().set_remote_is_local(true);
        conn.set_world_collision(coll.clone());
        if let Some(txt) = materials_txt {
            conn.predictor_mut().set_materials(&txt);
        }
        // The custom spray and the mod capability were set before the connect
        // (`LocalGame::finish_start`).
        conn.set_fx_world(Box::new(MapFxWorld::new(coll, vfs, names)));
        self.p2p_host = p2p_host;
        self.session = SessionMode::Local {
            game: Box::new(game),
            pending: 0.0,
        };
        self.after_session_start();
    }

    #[cfg(test)]
    fn start_p2p_host_with_map(
        &mut self,
        map: cs_engine::ServerMap,
        bsp: Arc<BspMap>,
        bots: u32,
        max_players: u8,
    ) -> Result<(), String> {
        self.disconnect();
        let opts = self.local_options(bots, max_players.clamp(2, 16));
        let game = LocalGame::start_with_map(map, self.vfs.clone(), &opts)?;
        self.configure_local_game(game, Some(bsp), self.vfs.clone(), true);
        Ok(())
    }

    pub fn connect_remote(&mut self) -> Result<(), String> {
        self.disconnect();
        let (transport, handle) = ChannelTransport::new_pair(PeerAddr::Web(0));
        let name = {
            let n = self.cvars.get_str("name");
            if n.is_empty() { "Player" } else { n }
        };
        let steam_id = 76_561_197_960_265_728u64;
        let cfg = ConnectionConfig::new(name, steam_id, &md5_hex(b"cs16-rs web"));
        let mut conn = Connection::new(transport, PeerAddr::Web(0), cfg);
        if let Some(vfs) = &self.vfs {
            conn.set_files(Box::new(VfsResourceFiles::new(vfs.clone())));
            conn.set_http_fetcher(Box::new(crate::http_fetch::WebHttpFetcher::new()));
            if let Ok(wad) = vfs.read_bytes("tempdecal.wad")
                && cs_assets::hpak::validate_spray_wad(&wad, 65536).is_ok()
            {
                let _ = conn.set_custom_spray(wad);
            }
        }
        let vgui_flag = if self.cvars.get_bool("_vgui_menus") {
            "1"
        } else {
            "0"
        };
        conn.set_userinfo("_vgui_menus", vgui_flag);
        conn.set_userinfo(MOD_CAPABILITY_KEY, "1");
        let names = self.view.names();
        conn.set_fx_world(Box::new(MapFxWorld::new(None, self.vfs.clone(), names)));
        conn.connect();
        self.loaded_map = None;
        self.loaded_bsp = None;
        self.collision = None;
        self.view.reset_map();
        self.session = SessionMode::Remote {
            conn: Box::new(conn),
            handle,
            now: 0.0,
        };
        self.after_session_start();
        Ok(())
    }

    fn after_session_start(&mut self) {
        self.hud_deaths.clear();
        self.hud_chat.clear();
        self.hud_notify.clear();
        self.hud_center = None;
        self.hud_pickups.clear();
        self.last_hud_resets = 0;
        self.hud_menu_since = None;
        self.weapon_buckets = WeaponBucketState::default();
        self.buy_team_class_ui.close();
        self.motd_ui.open = false;
        self.motd_shown = false;
        self.command_menu_ui.set_open(false);
        self.loading_ui.visible = false;
        self.disconnect_err_ui.open = false;
        self.overview_tex = None;
        self.overview_map_name.clear();
        self.scoreboard_toggled = false;
        self.buy_scripts_synced = false;
        self.crosshair_last_shot_time = 0.0;
        self.menu_ui.visible = false;
        self.console_ui.open = false;
        self.options_ui.open = false;
        self.chat_ui.open = false;
        self.stop_music_immediate();
        self.cvars.set_forward_unknown(true);
        self.sync_client_cvars_to_session(true);
        self.was_modal_open = self.any_modal_open();
    }

    fn stop_music_immediate(&mut self) {
        let had_music = self.music.current_path().is_some();
        self.music.stop_immediate();
        let cmds = self.music.step(0.0);
        if self.audio_unlocked {
            let mut emitted_stop = false;
            for cmd in cmds {
                if matches!(cmd, MusicCommand::Stop) {
                    self.queued_audio.push(WebAudioEvent::StopMusic);
                    emitted_stop = true;
                }
            }
            if had_music && !emitted_stop {
                self.queued_audio.push(WebAudioEvent::StopMusic);
            }
        }
    }

    fn sync_client_cvars_to_session(&mut self, full: bool) {
        if matches!(self.session, SessionMode::Idle) {
            return;
        }
        const MIRROR_NAMES: [&str; 21] = [
            "cl_cmdrate",
            "cl_timeout",
            "cl_nopred",
            "cl_lw",
            "cl_nosmooth",
            "cl_smoothtime",
            "ex_interp",
            "cl_allowdownload",
            "cl_allowupload",
            "cl_shadows",
            "cl_minmodels",
            "cl_min_ct",
            "cl_min_t",
            "fastsprites",
            "max_smokepuffs",
            "mp_decals",
            "cl_corpsestay",
            "max_shells",
            "cl_observercrosshair",
            "cl_filterstuffcmd",
            "cl_trace_stufftext",
        ];
        let userinfo_pairs: Vec<(String, String)> = if full {
            let vars: Vec<(String, String)> = self
                .cvars
                .userinfo_vars()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let _ = self.cvars.take_dirty_userinfo();
            vars
        } else {
            self.cvars.take_dirty_userinfo()
        };
        let dirty_server = self.cvars.take_dirty_server();
        // Stuffed text resolves the user's aliases before commands (`alias` / `+alias`).
        // Compare against `self.synced_aliases` without allocating when unchanged.
        let aliases_changed = full || {
            let mut iter = self.cvars.alias_pairs();
            let mut same = true;
            for (sn, sb) in &self.synced_aliases {
                match iter.next() {
                    Some((n, b)) if n == sn.as_str() && b == sb.as_str() => {}
                    _ => {
                        same = false;
                        break;
                    }
                }
            }
            !(same && iter.next().is_none())
        };
        if aliases_changed {
            self.synced_aliases = self
                .cvars
                .alias_pairs()
                .map(|(n, b)| (n.to_string(), b.to_string()))
                .collect();
        }

        let cvars = &self.cvars;
        let synced_aliases = &self.synced_aliases;
        match &mut self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, .. } => {
                for (k, v) in dirty_server {
                    let _ = game.console(&format!("{k} {v}"));
                }
                let conn = game.connection_mut();
                if aliases_changed {
                    conn.set_aliases(synced_aliases.iter().map(|(n, b)| (n.as_str(), b.as_str())));
                }
                for (k, v) in &userinfo_pairs {
                    conn.set_userinfo_live(k, v);
                }
                for name in MIRROR_NAMES {
                    let desired = cvars.get_str(name);
                    if full || conn.cvars().find(name).map(|v| v.value.as_str()) != Some(desired) {
                        conn.set_cvar(name, desired);
                    }
                }
            }
            SessionMode::Remote { conn, .. } => {
                if aliases_changed {
                    conn.set_aliases(synced_aliases.iter().map(|(n, b)| (n.as_str(), b.as_str())));
                }
                for (k, v) in &userinfo_pairs {
                    conn.set_userinfo_live(k, v);
                }
                for name in MIRROR_NAMES {
                    let desired = cvars.get_str(name);
                    if full || conn.cvars().find(name).map(|v| v.value.as_str()) != Some(desired) {
                        conn.set_cvar(name, desired);
                    }
                }
            }
        }
    }

    pub fn disconnect(&mut self) {
        match &mut self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, .. } => game.shutdown(),
            SessionMode::Remote { conn, handle, .. } => {
                conn.execute_local("disconnect");
                handle.close();
            }
        }
        self.session = SessionMode::Idle;
        self.p2p_host = false;
        self.synced_aliases.clear();
        self.loaded_map = None;
        self.loaded_bsp = None;
        self.collision = None;
        self.view.reset_map();
        self.unmount_session_mod_assets();
        self.mod_transfer = ClientModTransfer::default();
        self.mod_host = ClientModHost::new();
        self.last_mod_hud.clear();
        self.hud_deaths.clear();
        self.hud_chat.clear();
        self.hud_notify.clear();
        self.hud_center = None;
        self.hud_pickups.clear();
        self.last_hud_resets = 0;
        self.hud_menu_since = None;
        self.hud_anim = HudAnimState::default();
        self.weapon_buckets = WeaponBucketState::default();
        self.crosshair_state = CrosshairState::default();
        self.crosshair_shots_fired = 0;
        self.crosshair_last_weapon = 0;
        self.crosshair_last_clip = 0;
        self.crosshair_last_shot_time = 0.0;
        self.buy_team_class_ui.close();
        self.motd_ui.open = false;
        self.motd_shown = false;
        self.command_menu_ui.set_open(false);
        self.loading_ui.visible = false;
        self.overview_tex = None;
        self.overview_map_name.clear();
        self.scoreboard_toggled = false;
        self.buy_scripts_synced = false;
        self.menu_ui.visible = true;
        self.cvars.set_forward_unknown(false);
        self.input.clear_held();
        self.pending_mouse_delta = (0.0, 0.0);
        self.prev_mouse_delta = (0.0, 0.0);
        self.inset_texture_id = None;
        self.tracked_channels.clear();
        self.next_static_anon_chan = 128;
        if self.last_voice_capture {
            self.last_voice_capture = false;
            self.queued_audio
                .push(WebAudioEvent::SetVoiceCapture(false));
        }
        self.queued_audio.push(WebAudioEvent::StopAll);
        self.was_modal_open = self.any_modal_open();
    }

    /// The slot count of the running game (`0` while idle or before `svc_serverinfo`).
    pub fn current_max_clients(&self) -> u8 {
        match &self.session {
            SessionMode::Idle => 0,
            SessionMode::Local { game, .. } => {
                game.connection().server_info().map_or(0, |i| i.max_clients)
            }
            SessionMode::Remote { conn, .. } => conn.server_info().map_or(0, |i| i.max_clients),
        }
    }

    /// Returns `(movevars.zmax, movevars.wave_height)` once `svc_newmovevars` arrived.
    pub fn movevars_world_range(&self) -> Option<(f32, f32)> {
        match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => game
                .connection()
                .movevars()
                .map(|m| (m.zmax, m.wave_height)),
            SessionMode::Remote { conn, .. } => conn.movevars().map(|m| (m.zmax, m.wave_height)),
        }
    }

    /// Returns `movevars.wave_height` from the active session's `svc_newmovevars` (or `0.0`).
    pub fn movevars_wave_height(&self) -> f32 {
        match &self.session {
            SessionMode::Idle => 0.0,
            SessionMode::Local { game, .. } => {
                game.connection().movevars().map_or(0.0, |m| m.wave_height)
            }
            SessionMode::Remote { conn, .. } => conn.movevars().map_or(0.0, |m| m.wave_height),
        }
    }

    /// Returns server sun lighting `(sky_vec, sky_color)` from `svc_newmovevars` when populated.
    pub fn movevars_sky_lighting(&self) -> Option<(Vec3, Option<[f32; 3]>)> {
        let mv = match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => game.connection().movevars(),
            SessionMode::Remote { conn, .. } => conn.movevars(),
        }?;
        let v = Vec3::from_array(mv.skyvec);
        let has_vec = v.is_finite() && v.length_squared() > 1e-4;
        let col = mv.skycolor;
        let has_col =
            col.iter().all(|c| c.is_finite()) && (col[0] > 0.0 || col[1] > 0.0 || col[2] > 0.0);
        if has_vec || has_col {
            Some((
                if has_vec {
                    v.normalize()
                } else {
                    Vec3::new(0.0, 0.0, -1.0)
                },
                has_col.then_some([
                    col[0].clamp(0.0, 255.0),
                    col[1].clamp(0.0, 255.0),
                    col[2].clamp(0.0, 255.0),
                ]),
            ))
        } else {
            None
        }
    }

    /// Crosshair inputs from prediction & HUD state (1-to-1 with `Session::local_crosshair_state`):
    /// `(weapon_id, weapon_flags, on_ground, ducking, speed_2d, clip)`.
    pub fn local_crosshair_state(&self) -> (u8, u32, bool, bool, f32, i32) {
        match &self.session {
            SessionMode::Idle => (0, 0, true, false, 0.0, -1),
            SessionMode::Local { game, .. } => extract_crosshair_state(game.connection()),
            SessionMode::Remote { conn, .. } => extract_crosshair_state(conn),
        }
    }

    /// Horizontal XY player speed (`u/s`) for `cl_showpos` / `cl_showspeed`.
    pub fn local_speed(&self) -> f32 {
        match &self.session {
            SessionMode::Idle => 0.0,
            SessionMode::Local { game, .. } => {
                let v = game.connection().predictor().prediction().simvel;
                Vec3::new(v.x, v.y, 0.0).length()
            }
            SessionMode::Remote { conn, .. } => {
                let v = conn.predictor().prediction().simvel;
                Vec3::new(v.x, v.y, 0.0).length()
            }
        }
    }

    /// Inspects in-memory `!MD5` custom spray WADs received via `svc_customization`.
    pub fn with_custom_sprays<R>(
        &self,
        f: impl FnOnce(&BTreeMap<[u8; 16], Vec<u8>>) -> R,
    ) -> Option<R> {
        match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => Some(f(&game.connection().fx().hud.custom_sprays)),
            SessionMode::Remote { conn, .. } => Some(f(&conn.fx().hud.custom_sprays)),
        }
    }

    pub fn push_net_packet(&mut self, bytes: Vec<u8>) {
        if let SessionMode::Remote { handle, .. } = &self.session {
            let _ = handle.push_inbound(bytes);
        }
    }

    pub fn take_net_packets(&mut self) -> Vec<Vec<u8>> {
        if let SessionMode::Remote { handle, .. } = &self.session {
            handle.drain_outbound()
        } else {
            Vec::new()
        }
    }

    /// Pushes an inbound Protocol 48 packet from WebRTC peer `peer_id` (`1..=16`) into the
    /// active P2P listen server.
    pub fn push_p2p_packet(&mut self, peer_id: u32, bytes: Vec<u8>) -> bool {
        if !self.p2p_host {
            return false;
        }
        if let SessionMode::Local { game, .. } = &self.session {
            game.push_p2p_packet(peer_id, bytes)
        } else {
            false
        }
    }

    /// Drains outbound `(peer_id, bytes)` packets from the P2P listen server for WebRTC DataChannels.
    pub fn drain_p2p_packets(&mut self) -> Vec<(u32, Vec<u8>)> {
        if !self.p2p_host {
            return Vec::new();
        }
        if let SessionMode::Local { game, .. } = &self.session {
            game.drain_p2p_packets()
        } else {
            Vec::new()
        }
    }

    pub fn is_p2p_host(&self) -> bool {
        self.p2p_host && matches!(self.session, SessionMode::Local { .. })
    }

    /// Returns `true` when either a local listen server or remote server session is active.
    pub fn is_session_active(&self) -> bool {
        !matches!(self.session, SessionMode::Idle)
    }

    /// Returns current session time in seconds (`game.time() + pending` or remote `now`).
    /// The engine `ScreenFade` the server last sent (drawn by the renderer's own pass).
    pub fn screen_fade(&self) -> Option<cs_clientcore::hud::ScreenFade> {
        match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => game.connection().fx().hud.screen_fade,
            SessionMode::Remote { conn, .. } => conn.fx().hud.screen_fade,
        }
    }

    pub fn session_time(&self) -> f64 {
        match &self.session {
            SessionMode::Idle => 0.0,
            SessionMode::Local { game, pending } => game.time() + *pending,
            SessionMode::Remote { now, .. } => *now,
        }
    }

    /// Returns the 0-based local player slot if connected.
    pub fn local_slot(&self) -> Option<u8> {
        match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => game.connection().player_slot(),
            SessionMode::Remote { conn, .. } => conn.player_slot(),
        }
    }

    /// Compiles and hot-reloads a Python 3 plugin on the active local listen server, or validates
    /// and queues it so starting Instant Demo / Offline immediately runs it on tick 0.
    pub fn reload_python_plugin_report(
        &mut self,
        name: &str,
        code: &str,
    ) -> Result<(PythonReloadReport, bool), String> {
        if let SessionMode::Local { game, .. } = &mut self.session {
            let report = game.reload_python_plugin(name, code)?;
            self.pending_python_plugins
                .insert(report.id.clone(), (code.to_string(), report.clone()));
            Ok((report, false))
        } else {
            let (fallback_id, _) = normalize_python_plugin_name(name);
            let report = match inspect_python_plugin(name, code) {
                Ok(r) => r,
                Err(err) => {
                    self.mod_log_queue.push(ModLogEntry {
                        level: "error".to_string(),
                        mod_id: fallback_id,
                        time_secs: f64::from(self.time_sec),
                        message: err.clone(),
                    });
                    return Err(err);
                }
            };
            self.mod_log_queue.push(ModLogEntry {
                level: "info".to_string(),
                mod_id: report.id.clone(),
                time_secs: f64::from(self.time_sec),
                message: format!(
                    "Queued `{}` v{} ({} hooks, {} chat cmds) — will run immediately on game start",
                    report.name, report.version, report.hook_count, report.chat_command_count
                ),
            });
            self.pending_python_plugins
                .insert(report.id.clone(), (code.to_string(), report.clone()));
            Ok((report, true))
        }
    }

    /// Compiles and hot-reloads (or queues) a Python 3 plugin and returns its JSON report.
    pub fn reload_python_plugin(&mut self, name: &str, code: &str) -> Result<String, String> {
        let (report, queued) = self.reload_python_plugin_report(name, code)?;
        Ok(report.to_json(queued))
    }

    /// Unloads a Python 3 plugin from both the active local session and queued startup list.
    pub fn unload_python_plugin(&mut self, name: &str) -> bool {
        let (norm_id, _) = normalize_python_plugin_name(name);
        let removed_pending = self.pending_python_plugins.remove(name).is_some()
            || (norm_id != name && self.pending_python_plugins.remove(&norm_id).is_some());
        let unloaded_live = if let SessionMode::Local { game, .. } = &mut self.session {
            game.unload_python_plugin(name)
        } else {
            false
        };
        if removed_pending && !unloaded_live {
            self.mod_log_queue.push(ModLogEntry {
                level: "info".to_string(),
                mod_id: norm_id.clone(),
                time_secs: f64::from(self.time_sec),
                message: format!("Unloaded queued plugin `{norm_id}`"),
            });
        }
        removed_pending || unloaded_live
    }

    /// Live per-plugin ResMon metrics serialized as JSON (`active`, `count`, `plugins`).
    pub fn mod_resmon_json(&self) -> String {
        if let SessionMode::Local { game, .. } = &self.session {
            return game.mod_resmon_json();
        }
        let mut out = String::with_capacity(self.pending_python_plugins.len() * 192 + 48);
        let _ = write!(
            out,
            "{{\"active\":false,\"count\":{},\"plugins\":[",
            self.pending_python_plugins.len()
        );
        for (idx, (id, (_, rep))) in self.pending_python_plugins.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"id\":\"{}\",\"name\":\"{}\",\"version\":\"{}\",\"language\":\"Python\",\"status\":\"Queued\",\"enabled\":true,\"hook_calls\":0,\"avg_us\":0.00,\"p99_us\":0,\"max_us\":0,\"fuel_used\":0,\"memory_bytes\":0,\"fault_count\":0,\"hooks\":",
                json_escape(id),
                json_escape(&rep.name),
                json_escape(&rep.version),
            );
            write_json_str_array(&mut out, &rep.hooks);
            out.push_str(",\"chat_commands\":");
            write_json_str_array(&mut out, &rep.chat_commands);
            out.push_str(",\"console_commands\":");
            write_json_str_array(&mut out, &rep.console_commands);
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// Drains queued and live mod logs (`print`, `mod.log`, reload notices, and hook fault traces)
    /// encoded as a JSON array.
    pub fn drain_mod_logs_json(&mut self) -> String {
        let mut entries = std::mem::take(&mut self.mod_log_queue);
        if let SessionMode::Local { game, .. } = &mut self.session {
            entries.extend(game.drain_mod_logs());
        }
        mod_logs_to_json(&entries)
    }

    /// Handles a browser DOM `keydown` / `keyup` event with layout-independent `KeyboardEvent.code`
    /// (`QWERTY` + Russian `ЙЦУКЕН`), routing to VGUI2 / `egui::RawInput` when modals are open
    /// and to `CVarRegistry::handle_key_bind` during live gameplay.
    #[allow(clippy::too_many_arguments)]
    pub fn on_key_event(
        &mut self,
        code: &str,
        key: &str,
        pressed: bool,
        repeat: bool,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) -> bool {
        // Console toggle (`Backquote` — works identically for `` ` `` and Russian `Ё`).
        if code == "Backquote" && pressed && !repeat {
            self.console_ui.toggle();
            if self.any_modal_open() {
                self.input.clear_held();
            }
            return true;
        }

        // Escape: dismiss console completion popup first, otherwise cascade-close modals / toggle Main Menu.
        if code == "Escape" && pressed && !repeat {
            if self.console_ui.dismiss_popup() {
                return true;
            }
            self.process_actions(vec![EngineAction::ToggleMenu]);
            return true;
        }

        // Always allow releasing TAB scoreboard even if a modal opened while held.
        if code == "Tab" {
            if !pressed {
                self.input.apply_action_input("showscores", false);
            }
            if !self.any_modal_open() && self.is_in_game() {
                self.input.apply_action_input("showscores", pressed);
                return true;
            }
        }

        // Allow releasing held `+commandmenu` (`H`) even while `command_menu_ui.open == true`.
        if !pressed
            && self.command_menu_ui.open
            && let Some(key_name) = code_to_goldsrc(code)
            && self
                .cvars
                .bind_for_key(key_name)
                .is_some_and(|b| b.to_ascii_lowercase().contains("+commandmenu"))
        {
            let actions = self.cvars.handle_key_bind(key_name, false);
            self.process_actions(actions);
            return true;
        }

        // Direct physical digit hotkeys (`0..9`, `F1`, `F2`) when VGUI2 Buy/Team/Class menu is topmost
        // (supports both browser interaction & headless tests regardless of `QWERTY` vs `ЙЦУКЕН`).
        let buy_topmost = self.buy_team_class_ui.is_open()
            && !self.console_ui.open
            && !self.chat_ui.open
            && !self.options_ui.open
            && !self.menu_ui.visible
            && !self.motd_ui.open
            && !self.player_list_ui.open
            && !self.demo_player_ui.open
            && !self.password_ui.open
            && !self.disconnect_err_ui.open;
        if buy_topmost && pressed && !repeat {
            if let Some(digit) = dom_code_digit(code) {
                self.handle_vgui_menu_digit(digit);
                return true;
            }
            if code == "F1" || code == "F2" {
                let cmd = if code == "F1" { "autobuy" } else { "rebuy" };
                self.send_stringcmd(cmd);
                self.buy_team_class_ui.close();
                self.clear_vgui_menu();
                return true;
            }
        }

        // When any modal is open (or idle on Main Menu), route key + text into `egui::RawInput`.
        if !self.wants_mouse_capture() {
            self.egui_bridge
                .push_key(code, key, pressed, repeat, ctrl, shift, alt, meta);
            return false;
        }

        // Classic text `ShowMenu` (`_vgui_menus 0`, radio `Z/X/C`, AMXX/Python menus) takes digit keys.
        if pressed
            && !repeat
            && let Some(digit) = dom_code_digit(code)
        {
            let text_keys = self
                .with_hud(|h| {
                    h.menu
                        .as_ref()
                        .filter(|m| !m.multipart && m.keys != 0 && !m.text.is_empty())
                        .map(|m| m.keys)
                })
                .flatten();
            if let Some(keys) = text_keys
                && menu_key_enabled(keys, digit)
            {
                let n = if digit == 0 { 10 } else { digit };
                self.send_stringcmd(&format!("menuselect {n}"));
                self.clear_text_menu();
                return true;
            }
            if !self.cvars.get_bool("_vgui_menus") {
                let vgui_target = self
                    .with_hud(|h| {
                        h.vgui_menu
                            .as_ref()
                            .filter(|v| {
                                !v.multipart && v.keys != 0 && menu_key_enabled(v.keys, digit)
                            })
                            .map(|v| v.menu_id)
                    })
                    .flatten();
                if let Some(menu_id) = vgui_target {
                    let n = if digit == 0 { 10 } else { digit };
                    let cmd = vgui_menu_select_command(menu_id, n);
                    self.send_stringcmd(&cmd);
                    self.clear_vgui_menu();
                    return true;
                }
            }
        }

        // Layout-independent physical keybind dispatch through `CVarRegistry::handle_key_bind`.
        if let Some(key_name) = code_to_goldsrc(code) {
            if repeat {
                return true;
            }
            let is_bound = self.cvars.bind_for_key(key_name).is_some();
            let actions = self.cvars.handle_key_bind(key_name, pressed);
            if !actions.is_empty() {
                self.process_actions(actions);
                return true;
            }
            if is_bound {
                return true;
            }
        }
        false
    }

    /// Handles pointer-lock mouse button press/release (`mouse1..mouse5`) via `CVarRegistry` binds,
    /// including confirming an open `weapon_buckets` selector on `mouse1` without firing.
    pub fn on_mouse_button_event(&mut self, button: u32, pressed: bool) {
        if !self.wants_mouse_capture() {
            if !pressed {
                self.input.clear_held();
            }
            return;
        }
        let Some(key_name) = WebInputState::mouse_button_to_goldsrc(button) else {
            return;
        };
        let actions = self.cvars.handle_key_bind(key_name, pressed);
        if actions.is_empty() {
            return;
        }
        if pressed
            && self.weapon_buckets.active_slot.is_some()
            && actions.iter().any(|a| {
                matches!(
                    a,
                    EngineAction::ActionInput { name, pressed: true } if name == "attack2"
                )
            })
            && let Some(snd) = self.weapon_buckets.cancel()
        {
            self.play_ui_sound(snd.vfs_path());
            let filtered: Vec<EngineAction> = actions
                .into_iter()
                .filter(|a| {
                    !matches!(
                        a,
                        EngineAction::ActionInput { name, pressed: true } if name == "attack2"
                    )
                })
                .collect();
            if !filtered.is_empty() {
                self.process_actions(filtered);
            }
            return;
        }
        if pressed
            && self.weapon_buckets.active_slot.is_some()
            && actions.iter().any(|a| {
                matches!(
                    a,
                    EngineAction::ActionInput { name, pressed: true } if name == "attack"
                )
            })
        {
            let confirmed = match &self.session {
                SessionMode::Idle => None,
                SessionMode::Local { game, .. } => self
                    .weapon_buckets
                    .confirm_selection(&game.connection().fx().hud),
                SessionMode::Remote { conn, .. } => {
                    self.weapon_buckets.confirm_selection(&conn.fx().hud)
                }
            };
            if let Some(wname) = confirmed {
                self.play_ui_sound(WeaponBucketSound::Select.vfs_path());
                self.send_stringcmd(&wname);
                let filtered: Vec<EngineAction> = actions
                    .into_iter()
                    .filter(|a| {
                        !matches!(
                            a,
                            EngineAction::ActionInput { name, pressed: true } if name == "attack"
                        )
                    })
                    .collect();
                if !filtered.is_empty() {
                    self.process_actions(filtered);
                }
                return;
            }
        }
        self.process_actions(actions);
    }

    /// Accumulates pointer-lock mouse look delta for the current frame; processed in
    /// [`Self::sample_accumulated_mouse_delta`] with `m_filter`, `m_customaccel*`,
    /// `zoom_sensitivity_ratio`, `m_yaw`/`m_pitch`, `cl_pitchup`/`cl_pitchdown`, and `+strafe`/`lookstrafe`.
    pub fn on_mouse_move_event(&mut self, dx: f32, dy: f32) {
        if !self.wants_mouse_capture() {
            return;
        }
        if dx.is_finite() {
            self.pending_mouse_delta.0 += f64::from(dx);
        }
        if dy.is_finite() {
            self.pending_mouse_delta.1 += f64::from(dy);
        }
    }

    /// Applies the frame's accumulated raw mouse delta to `self.camera` (and `+strafe` / `lookstrafe`),
    /// honoring `m_filter`, `m_customaccel*`, `zoom_sensitivity_ratio`, `m_yaw`/`m_pitch`,
    /// and `cl_pitchup`/`cl_pitchdown` (1-to-1 parity with desktop `cs-client`).
    pub fn sample_accumulated_mouse_delta(&mut self) {
        let (raw_x64, raw_y64) = std::mem::take(&mut self.pending_mouse_delta);
        let raw_dx = raw_x64 as f32;
        let raw_dy = raw_y64 as f32;
        let m_filter = self.cvars.get_bool("m_filter");
        let (fx, fy) = if m_filter {
            let (px, py) = self.prev_mouse_delta;
            ((raw_dx + px) * 0.5, (raw_dy + py) * 0.5)
        } else {
            (raw_dx, raw_dy)
        };
        self.prev_mouse_delta = (raw_dx, raw_dy);
        if fx == 0.0 && fy == 0.0 {
            return;
        }
        self.apply_processed_mouse_delta(fx, fy);
    }

    fn apply_processed_mouse_delta(&mut self, fx: f32, fy: f32) {
        let m_yaw = finite_or(self.cvars.get_f32("m_yaw"), 0.022);
        let m_pitch = finite_or(self.cvars.get_f32("m_pitch"), 0.022);
        let (adj_x, adj_y, sens) = compute_mouse_move_params(
            fx,
            fy,
            finite_or(self.cvars.get_f32("sensitivity"), 3.0).max(0.0),
            self.mouse_sens_scale,
            self.cvars.get_i32("m_customaccel"),
            finite_or(self.cvars.get_f32("m_customaccel_scale"), 0.04).max(0.0),
            finite_or(self.cvars.get_f32("m_customaccel_max"), 0.0).max(0.0),
            finite_or(self.cvars.get_f32("m_customaccel_exponent"), 1.0),
            m_yaw,
            m_pitch,
        );
        let pitch_up = self.cvars.get_f32("cl_pitchup");
        let pitch_down = self.cvars.get_f32("cl_pitchdown");
        let strafe_mode =
            self.input.actions.contains("strafe") || self.cvars.get_bool("lookstrafe");
        let yaw_delta_x = if strafe_mode {
            let m_side = finite_or(self.cvars.get_f32("m_side"), 0.8);
            self.input.strafe_sidemove += adj_x * sens * m_side;
            0.0
        } else {
            adj_x
        };
        self.camera.apply_mouse_delta_clamped(
            yaw_delta_x,
            adj_y,
            sens,
            m_yaw,
            m_pitch,
            pitch_up,
            pitch_down,
        );
    }

    /// Handles pointer-lock wheel scrolling through `mwheelup`/`mwheeldown` `CVarRegistry` binds.
    pub fn on_mouse_wheel_event(&mut self, delta_y: f32, delta_mode: u32) {
        if !self.wants_mouse_capture() {
            return;
        }
        let up_delta = -delta_y;
        let notches = match delta_mode {
            1 => cs_client::input::accumulate_wheel_notches(
                &mut self.input.wheel_line_accum,
                up_delta,
                true,
            ),
            _ => cs_client::input::accumulate_wheel_notches(
                &mut self.input.wheel_pixel_accum,
                up_delta,
                false,
            ),
        };
        let count = notches.unsigned_abs().min(16);
        let key_name = if notches >= 0 {
            "mwheelup"
        } else {
            "mwheeldown"
        };
        for _ in 0..count {
            let press = self.cvars.handle_key_bind(key_name, true);
            self.process_actions(press);
            let release = self.cvars.handle_key_bind(key_name, false);
            self.process_actions(release);
        }
    }

    /// Called when the browser exits pointer lock unexpectedly (e.g. user hit `Escape` to unlock).
    pub fn on_pointer_lock_lost(&mut self) {
        self.input.clear_held();
        self.pending_mouse_delta = (0.0, 0.0);
        self.prev_mouse_delta = (0.0, 0.0);
        self.egui_bridge.clear_modifiers();
        self.sync_voice_capture_event();
        if self.wants_mouse_capture() {
            self.menu_ui.visible = true;
        }
    }

    /// Called when the browser window loses focus or the tab becomes hidden (`blur` /
    /// `visibilitychange`), clearing held gameplay inputs and UI modifiers so `+forward`,
    /// `+attack`, or `Alt` never stick across Alt-Tab.
    pub fn on_blur(&mut self) {
        self.input.clear_held();
        self.pending_mouse_delta = (0.0, 0.0);
        self.prev_mouse_delta = (0.0, 0.0);
        self.egui_bridge.clear_modifiers();
        self.sync_voice_capture_event();
    }

    /// Executes a console or chat/gameplay command (used by Playground quick-action triggers such
    /// as `say /vip`, `give_money 16000`, `respawn`, `bot_add`, `sv_restart 1`).
    pub fn exec_command(&mut self, cmd: &str) {
        let trimmed = cmd.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("say ") || lower.starts_with("say_team ") {
            self.exec_single_command(trimmed);
            return;
        }
        for part in trimmed.split(';') {
            let piece = part.trim();
            if !piece.is_empty() {
                self.exec_single_command(piece);
            }
        }
    }

    fn exec_single_command(&mut self, trimmed: &str) {
        let lower = trimmed.to_ascii_lowercase();
        let is_client_only = lower.starts_with("say ")
            || lower.starts_with("say_team ")
            || lower.starts_with("menuselect ")
            || lower.starts_with("jointeam ")
            || lower.starts_with("joinclass ")
            || lower.starts_with("slot")
            || lower.starts_with("weapon_")
            || matches!(
                lower.as_str(),
                "buy"
                    | "buyequip"
                    | "autobuy"
                    | "rebuy"
                    | "drop"
                    | "kill"
                    | "nightvision"
                    | "chooseteam"
                    | "radio1"
                    | "radio2"
                    | "radio3"
            );
        if is_client_only {
            match &mut self.session {
                SessionMode::Local { game, .. } => {
                    game.connection_mut().execute_local(trimmed);
                }
                SessionMode::Remote { conn, .. } => {
                    conn.execute_local(trimmed);
                }
                SessionMode::Idle => {}
            }
            return;
        }
        if lower == "respawn" {
            if let SessionMode::Local { game, .. } = &mut self.session {
                let _ = game.console("sv_restart 1");
            }
            return;
        }
        if lower == "give_money" || lower.starts_with("give_money ") {
            let amount = trimmed
                .split_whitespace()
                .nth(1)
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(16000)
                .clamp(0, 16000);
            if let SessionMode::Local { game, .. } = &mut self.session {
                let _ = game.console(&format!("mp_startmoney {amount}"));
                let local_slot = game.connection().player_slot().unwrap_or(0);
                if let Some(p) = game
                    .cs_game_mut()
                    .state_mut()
                    .players
                    .get_mut(usize::from(local_slot))
                    .and_then(Option::as_mut)
                {
                    p.money = amount;
                }
                game.connection_mut().fx_mut().hud.money = amount;
                game.connection_mut().fx_mut().hud.money_flash = true;
            }
            return;
        }
        self.exec_console(trimmed);
    }

    pub fn take_audio_events(&mut self) -> Vec<WebAudioEvent> {
        std::mem::take(&mut self.queued_audio)
    }

    pub fn conn_state(&self) -> Option<ConnState> {
        match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => Some(game.connection().state().clone()),
            SessionMode::Remote { conn, .. } => Some(conn.state().clone()),
        }
    }

    pub fn loaded_map(&self) -> Option<&str> {
        self.loaded_map.as_deref()
    }

    pub fn loaded_bsp(&self) -> Option<&Arc<BspMap>> {
        self.loaded_bsp.as_ref()
    }

    pub fn mark_map_loaded(&mut self, map_name: &str) {
        self.loaded_map = Some(map_name.to_string());
        let target_norm = normalize_map_name(map_name);
        if let Some(existing_bsp) = &self.loaded_bsp
            && self.collision.is_some()
            && normalize_map_name(&existing_bsp.name).eq_ignore_ascii_case(&target_norm)
        {
            return;
        }
        if let Some(vfs) = &self.vfs
            && let Ok(bsp) = BspMap::load(vfs, map_name)
        {
            let bsp_arc = Arc::new(bsp);
            let coll = Arc::new(WorldCollision::from_bsp(&bsp_arc));
            self.collision = Some(coll.clone());
            self.loaded_bsp = Some(bsp_arc.clone());
            self.view.set_map_bounds(Some(coll.as_ref()));
            self.view.set_map_bsp(Some(bsp_arc));
            self.view
                .set_world_context(Some(coll.clone()), Some(vfs.clone()));
            let materials_txt = vfs.read_bytes("sound/materials.txt").ok();
            let names = self.view.names();
            let vfs_c = vfs.clone();
            match &mut self.session {
                SessionMode::Idle => {}
                SessionMode::Local { game, .. } => {
                    let c = game.connection_mut();
                    c.set_world_collision(Some(coll.clone()));
                    if let Some(txt) = materials_txt {
                        c.predictor_mut().set_materials(&txt);
                    }
                    c.set_fx_world(Box::new(MapFxWorld::new(Some(coll), Some(vfs_c), names)));
                }
                SessionMode::Remote { conn, .. } => {
                    conn.set_world_collision(Some(coll.clone()));
                    if let Some(txt) = materials_txt {
                        conn.predictor_mut().set_materials(&txt);
                    }
                    conn.set_fx_world(Box::new(MapFxWorld::new(Some(coll), Some(vfs_c), names)));
                }
            }
        }
    }

    fn exec_cfg_file(&mut self, filename: &str) -> Vec<EngineAction> {
        let norm = filename.trim().replace('\\', "/").to_ascii_lowercase();
        if let Some(content) = self.storage.load(&norm) {
            self.cvars
                .info(format!("Executing {filename} (storage)..."));
            return self.cvars.execute_script(&content);
        }
        if let Some(vfs) = &self.vfs
            && let Ok(content) = vfs.read_string_lossy(filename)
        {
            self.cvars.info(format!("Executing {filename} (VFS)..."));
            return self.cvars.execute_script(&content);
        }
        self.cvars.warn(format!("couldn't exec {filename}"));
        Vec::new()
    }

    /// Processes all [`EngineAction`]s emitted by console commands, keybinds, or VGUI2 screens
    /// (1-to-1 parity with Desktop `Cs16App::process_actions`).
    pub fn process_actions(&mut self, actions: Vec<EngineAction>) {
        let mut queue = actions;
        let mut guard = 0usize;
        while !queue.is_empty() && guard < 32 {
            guard += 1;
            let batch = std::mem::take(&mut queue);
            for action in batch {
                match action {
                    EngineAction::LoadMap(name) => {
                        let bots = self.cvars.get_i32("bot_quota").clamp(0, 15) as u32;
                        if let Err(err) = self.start_local(&name, bots) {
                            self.cvars.error(format!("map {name} failed: {err}"));
                        }
                    }
                    EngineAction::Disconnect
                    | EngineAction::ShutdownServer
                    | EngineAction::Quit => {
                        if self.cvars.is_dirty() {
                            self.save_config();
                        }
                        self.disconnect();
                        self.cvars.info("Disconnected to main menu.");
                    }
                    EngineAction::ExecFile(file) => queue.extend(self.exec_cfg_file(&file)),
                    EngineAction::WriteConfig => self.save_config(),
                    EngineAction::ToggleConsole => {
                        self.console_ui.toggle();
                        if self.any_modal_open() {
                            self.input.clear_held();
                        }
                    }
                    EngineAction::ToggleMenu => {
                        let has_text_menu = self
                            .with_hud(|h| {
                                h.menu.as_ref().is_some_and(|m| {
                                    !m.multipart && m.keys != 0 && !m.text.is_empty()
                                })
                            })
                            .unwrap_or(false);
                        if self.console_ui.open {
                            self.console_ui.open = false;
                        } else if self.motd_ui.open {
                            self.motd_ui.open = false;
                        } else if self.buy_team_class_ui.is_open() {
                            self.buy_team_class_ui.close();
                            self.clear_vgui_menu();
                        } else if has_text_menu {
                            self.clear_text_menu();
                        } else if let Some(snd) = self.weapon_buckets.cancel() {
                            self.play_ui_sound(snd.vfs_path());
                        } else if self.command_menu_ui.open {
                            self.command_menu_ui.set_open(false);
                        } else if self.player_list_ui.open {
                            self.player_list_ui.open = false;
                        } else if self.demo_player_ui.open {
                            self.demo_player_ui.open = false;
                        } else if self.password_ui.open {
                            self.password_ui.open = false;
                        } else if self.disconnect_err_ui.open {
                            self.disconnect_err_ui.open = false;
                        } else if self.chat_ui.open {
                            self.chat_ui.open = false;
                        } else if self.options_ui.open {
                            self.options_ui.cancel_and_close(&mut self.cvars);
                        } else if self.menu_ui.new_game_open {
                            self.menu_ui.new_game_open = false;
                        } else if self.menu_ui.find_servers_open {
                            self.menu_ui.find_servers_open = false;
                        } else if self.is_session_active() {
                            self.menu_ui.visible = !self.menu_ui.visible;
                        }
                        if self.any_modal_open() {
                            self.input.clear_held();
                        }
                    }
                    EngineAction::Connect(addr) => {
                        self.last_connect_addr = Some(addr.clone());
                        self.pending_remote_connect = Some(addr.clone());
                        self.menu_ui.find_servers_open = false;
                        self.cvars.info(format!("Connecting to {addr}..."));
                    }
                    EngineAction::Screenshot(custom_path) => {
                        let name = custom_path.unwrap_or_else(|| {
                            let map = self.loaded_map.as_deref().unwrap_or("snapshot");
                            format!("{map}.png")
                        });
                        self.cvars.info(format!("Snapshot queued: {name}"));
                        self.pending_screenshot = Some(name);
                    }
                    EngineAction::ActionInput { name, pressed } => {
                        if name == "commandmenu" {
                            self.command_menu_ui.set_open(pressed);
                            if pressed {
                                self.input.clear_held();
                            }
                        }
                        self.input.apply_action_input(name, pressed);
                    }
                    EngineAction::GetPos => {
                        let p = self.camera.position;
                        self.cvars.info(format!(
                            "setpos {:.2} {:.2} {:.2}; // yaw {:.1} pitch {:.1}",
                            p.x, p.y, p.z, self.camera.yaw_deg, self.camera.pitch_deg
                        ));
                    }
                    EngineAction::Status => {
                        let state = self.conn_state();
                        let map = self.loaded_map.as_deref().unwrap_or("<none>");
                        self.cvars.info(format!(
                            "map: {map} | state: {state:?} | fps: {:.1}",
                            self.fps_smooth
                        ));
                    }
                    EngineAction::OpenBuyMenu => self.send_stringcmd("buy"),
                    EngineAction::OpenBuyEquipMenu => self.send_stringcmd("buyequip"),
                    EngineAction::BuyItem(item) => self.send_stringcmd(&item),
                    EngineAction::ChooseTeam => self.send_stringcmd("chooseteam"),
                    EngineAction::GiveWeapon(w) => self.send_stringcmd(&format!("give {w}")),
                    EngineAction::ToggleGod => self.send_stringcmd("god"),
                    EngineAction::ToggleNoclip => self.send_stringcmd("noclip"),
                    EngineAction::Suicide => self.send_stringcmd("kill"),
                    EngineAction::DropWeapon => self.send_stringcmd("drop"),
                    EngineAction::LastInv => self.send_stringcmd("lastinv"),
                    EngineAction::InvNext => self.dispatch_command("invnext"),
                    EngineAction::InvPrev => self.dispatch_command("invprev"),
                    EngineAction::ToggleNightVision => self.send_stringcmd("nightvision"),
                    EngineAction::OpenRadio(group) => {
                        self.send_stringcmd(&format!("radio{group}"));
                    }
                    EngineAction::Say { team_only, text } => {
                        let cmd = if team_only { "say_team" } else { "say" };
                        self.send_stringcmd(&format!("{cmd} \"{}\"", quote_chat(&text)));
                    }
                    EngineAction::OpenChat { team_only } => {
                        if self.is_in_game() {
                            self.chat_ui.open_chat(team_only);
                            self.input.clear_held();
                        }
                    }
                    EngineAction::SelectSlot(slot) => {
                        self.dispatch_command(&format!("slot{slot}"));
                    }
                    EngineAction::Impulse(n) => self.input.pending_impulse = n,
                    EngineAction::Forward(tokens) => {
                        if let Some(cmd) = tokens.first().map(String::as_str)
                            && (cmd == "mod_approve" || cmd == "mod_deny")
                        {
                            if let Some(id) = tokens.get(1) {
                                let ok = if cmd == "mod_approve" {
                                    self.mod_transfer.approve(id)
                                } else {
                                    self.mod_transfer.deny(id)
                                };
                                if !ok {
                                    self.cvars.warn(format!("unknown pending mod `{id}`"));
                                }
                            }
                            continue;
                        }
                        match route_unknown(&tokens) {
                            ConsoleRoute::Server(line) => self.send_stringcmd(&line),
                            ConsoleRoute::Local(line) => match &mut self.session {
                                SessionMode::Local { game, .. } => {
                                    game.connection_mut().execute_local(&line);
                                }
                                SessionMode::Remote { conn, .. } => conn.execute_local(&line),
                                SessionMode::Idle => {}
                            },
                            ConsoleRoute::Denied => {
                                self.cvars.warn("that command stays on this machine");
                            }
                        }
                    }
                    EngineAction::RestartRound => self.server_console("sv_restart 1"),
                    EngineAction::BotAdd(team) => {
                        let line = team.map_or("bot_add".to_string(), |t| format!("bot_add_{t}"));
                        self.server_console(&line);
                    }
                    EngineAction::BotKick => self.server_console("bot_kick"),
                    EngineAction::Mp3Command(args) => self.music.handle_mp3_command(&args),
                    EngineAction::CdCommand(args) => self.music.handle_cd_command(&args),
                    EngineAction::HttpStop => match &mut self.session {
                        SessionMode::Idle => {}
                        SessionMode::Local { game, .. } => game.connection_mut().http_stop(),
                        SessionMode::Remote { conn, .. } => conn.http_stop(),
                    },
                    EngineAction::PlaySound { sample, volume } => {
                        let norm = normalize_sound_path(&sample);
                        let master = self.master_volume();
                        self.push_2d_event(norm, volume * master, 100, 0, 0, 0.0);
                    }
                    EngineAction::SpeakSentence(spec) => {
                        let suit = self.suit_volume();
                        self.queue_vox_sentence(&spec, suit, None);
                    }
                    EngineAction::StopSound => {
                        self.tracked_channels.clear();
                        self.queued_audio.push(WebAudioEvent::StopAll);
                    }
                    EngineAction::AdjustCrosshair(color_idx) => {
                        const PRESETS: [&str; 5] = [
                            "50 250 50",
                            "250 50 50",
                            "50 50 250",
                            "250 250 50",
                            "50 250 250",
                        ];
                        let cur = self.cvars.get_str("cl_crosshair_color").to_string();
                        let next = match color_idx {
                            Some(i) => PRESETS[usize::from(i) % PRESETS.len()],
                            None => {
                                let idx = PRESETS
                                    .iter()
                                    .position(|p| *p == cur)
                                    .map_or(0, |i| (i + 1) % PRESETS.len());
                                PRESETS[idx]
                            }
                        };
                        self.cvars.set("cl_crosshair_color", next);
                    }
                    EngineAction::ToggleScores => {
                        self.scoreboard_toggled = !self.scoreboard_toggled;
                    }
                    EngineAction::OpenPlayerList => {
                        self.player_list_ui.open = true;
                        self.input.clear_held();
                    }
                    EngineAction::OpenDemoPlayer(path) => {
                        if let Some(p) = path {
                            self.demo_player_ui.load_demo(&p);
                        }
                        self.demo_player_ui.open = true;
                        self.input.clear_held();
                    }
                    EngineAction::SpecMode(args) => {
                        use cs_client::spectator_inset::{
                            SPEC_MODE_USAGE, SpecModeRequest, parse_spec_mode,
                        };
                        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                        let pip = self.cvars.get_i32("spec_pip");
                        match parse_spec_mode(&refs, pip) {
                            SpecModeRequest::Usage => self.cvars.info(SPEC_MODE_USAGE),
                            SpecModeRequest::Ignored => {}
                            SpecModeRequest::Set { main, inset } => {
                                self.spec_set_modes(main, inset);
                            }
                        }
                    }
                    EngineAction::SpecToggleInset => {
                        let st = self.spec_state();
                        let next = cs_client::spectator_inset::toggle_inset(st.main_mode, st.pip);
                        self.spec_set_modes(-1, next);
                    }
                    EngineAction::SpecMenu(visible) => {
                        self.spectator_ui.menu_visible = visible != 0;
                    }
                    EngineAction::ShowBriefing => {
                        self.motd_ui.open = true;
                        self.input.clear_held();
                    }
                    EngineAction::ForceCenterView => {
                        self.camera.pitch_deg = 0.0;
                    }
                    EngineAction::RestartMap => {
                        if let Some(m) = self.loaded_map.clone() {
                            let bots = self.cvars.get_i32("bot_quota").clamp(0, 15) as u32;
                            let _ = self.start_local(&m, bots);
                        }
                    }
                    EngineAction::Retry | EngineAction::Reconnect => {
                        if let Some(addr) = self.last_connect_addr.clone() {
                            self.pending_remote_connect = Some(addr);
                        } else if let Some(m) = self.loaded_map.clone() {
                            let bots = self.cvars.get_i32("bot_quota").clamp(0, 15) as u32;
                            let _ = self.start_local(&m, bots);
                        }
                    }
                    EngineAction::VoiceScalePlayer { slot, scale } => {
                        if usize::from(slot) < self.voice_player_scales.len() {
                            self.voice_player_scales[usize::from(slot)] = scale.clamp(0.0, 2.0);
                        }
                    }
                    EngineAction::ServerCmd(tokens) => {
                        let line = tokens.join(" ");
                        self.server_console(&line);
                    }
                    _ => {}
                }
            }
        }
    }

    fn server_console(&mut self, line: &str) {
        if let SessionMode::Local { game, .. } = &mut self.session {
            let _ = game.console(line);
        }
    }

    pub fn exec_console(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(rest) = trimmed.strip_prefix('+') {
            if rest == "commandmenu" {
                self.command_menu_ui.set_open(true);
            }
            self.input.apply_action_input(rest, true);
            return;
        }
        if let Some(rest) = trimmed.strip_prefix('-') {
            if rest == "commandmenu" {
                self.command_menu_ui.set_open(false);
            }
            self.input.apply_action_input(rest, false);
            return;
        }
        if let Some(id) = trimmed
            .strip_prefix("mod_approve ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.mod_transfer.approve(id);
            return;
        }
        if let Some(id) = trimmed
            .strip_prefix("mod_deny ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.mod_transfer.deny(id);
            return;
        }
        self.cvars.set_forward_unknown(self.is_session_active());
        let actions = self.cvars.execute_script(trimmed);
        // Filter out `Forward` here because below we also forward to local server/connection console
        // (avoiding duplicate forwarding on `jointeam` / `buy` / `mp_startmoney`).
        let mut non_forward = Vec::new();
        let mut had_forward = false;
        for a in actions {
            if matches!(a, EngineAction::Forward(_)) {
                had_forward = true;
            } else {
                non_forward.push(a);
            }
        }
        self.process_actions(non_forward);
        if had_forward {
            match &mut self.session {
                SessionMode::Local { game, .. } => {
                    let _ = game.console(trimmed);
                    game.connection_mut().execute_local(trimmed);
                }
                SessionMode::Remote { conn, .. } => {
                    conn.execute_local(trimmed);
                }
                SessionMode::Idle => {}
            }
        }
        if self.cvars.is_dirty() {
            self.save_config();
        }
    }

    /// Returns `true` when browser microphone capture should be active (`+voicerecord` or `voice_loopback`).
    pub fn wants_voice_capture(&self) -> bool {
        self.cvars.get_bool("voice_enable")
            && self.cvars.get_bool("voice_modenable")
            && (self.input.actions.contains("voicerecord") || self.cvars.get_bool("voice_loopback"))
    }

    fn sync_voice_capture_event(&mut self) {
        let want = self.wants_voice_capture();
        if want != self.last_voice_capture {
            self.last_voice_capture = want;
            self.queued_audio.push(WebAudioEvent::SetVoiceCapture(want));
        }
    }

    fn is_intermission(&self) -> bool {
        match &self.session {
            SessionMode::Idle => false,
            SessionMode::Local { game, .. } => game.connection().fx().hud.intermission,
            SessionMode::Remote { conn, .. } => conn.fx().hud.intermission,
        }
    }

    fn local_team_number(&self) -> i32 {
        let Some(slot0) = self.local_slot() else {
            return 0;
        };
        self.with_hud(|h| {
            let team = h
                .players
                .get(&(slot0.saturating_add(1)))
                .map(|p| p.team.as_str())
                .unwrap_or("");
            if team.eq_ignore_ascii_case("TERRORIST") {
                1
            } else if team.eq_ignore_ascii_case("CT") {
                2
            } else {
                0
            }
        })
        .unwrap_or(0)
    }

    fn spec_state(&self) -> cs_client::spectator_inset::SpecState {
        cs_client::spectator_inset::SpecState {
            main_mode: self.spectator_ui.mode as i32,
            pip: self.cvars.get_i32("spec_pip"),
            intermission: self.is_intermission(),
        }
    }

    fn spec_set_modes(&mut self, main: i32, inset: i32) {
        let out = cs_client::spectator_inset::set_modes(self.spec_state(), main, inset);
        self.cvars.set("spec_pip", out.pip.to_string());
        if out.invalid {
            self.cvars
                .info(cs_client::spectator_inset::INVALID_MODE_MSG);
        } else if let Some(mode) = out.new_main {
            self.spectator_ui.mode = SpectatorMode::from_i32(mode);
            if self.is_in_game() {
                self.send_stringcmd(&format!("specmode {mode}"));
            }
        }
    }

    /// Per-frame `CHudSpectator::CheckSettings`: keeps `spec_pip` legal for the main view and
    /// displays `#Spec_No_PIP` when a team player in in-eye mode requests the inset.
    pub fn spec_check_inset(&mut self, view: &FrameView, now: f64) {
        let main_mode = view.observer_mode;
        if view.alive || main_mode == 0 {
            return;
        }
        let pip = self.cvars.get_i32("spec_pip");
        let out =
            cs_client::spectator_inset::check_settings(cs_client::spectator_inset::CheckInput {
                main_mode,
                pip,
                intermission: self.is_intermission(),
                team: self.local_team_number(),
            });
        if out.pip != pip {
            self.cvars.set("spec_pip", out.pip.to_string());
        }
        if out.no_pip_message {
            let text = format_message_with_titles(
                "#Spec_No_PIP",
                &[],
                self.loc.as_ref(),
                Some(&self.titles),
            );
            self.hud_center = Some((text, now));
        }
    }

    /// Plans the spectator picture-in-picture inset (`spec_pip`) for the current frame, returning
    /// its pixel rect and optional second-pass 3D [`InsetRequest`].
    pub fn plan_spectator_inset(
        &self,
        view: &FrameView,
        screen_w: f32,
        screen_h: f32,
    ) -> Option<WebInsetPlan> {
        if view.alive || view.observer_mode == 0 {
            return None;
        }
        let local_ent = self.local_slot().map_or(0, |s| u16::from(s) + 1);
        let plan = cs_client::spectator_inset::plan_inset(
            view.observer_mode,
            self.cvars.get_i32("spec_pip"),
            u16::from(view.observed_target),
            local_ent,
        )?;
        let default_spec = cs_assets::vgui_scripts::OverviewSpec::parse("");
        let spec = self
            .overview_tex
            .as_ref()
            .map_or(&default_spec, |ov| &ov.spec);
        let rect = cs_client::spectator_inset::inset_pixel_rect(spec, screen_w, screen_h);
        let request = if plan.renders_scene {
            view.inset_pose.map(|pose| InsetRequest {
                camera: Camera {
                    position: pose.eye,
                    pitch_deg: finite_or(pose.angles.x, 0.0).clamp(-89.0, 89.0),
                    yaw_deg: finite_or(pose.angles.y, 0.0).rem_euclid(360.0),
                    roll_deg: 0.0,
                },
                width: rect[2].max(1),
                height: rect[3].max(1),
            })
        } else {
            None
        };
        Some(WebInsetPlan {
            plan,
            rect,
            request,
        })
    }

    /// Executes allowlisted `svc_stufftext` shell commands without ever re-parsing untrusted
    /// server arguments through `CVarRegistry::execute_script` (matching desktop `cs-client`).
    pub fn apply_shell_stufftext_commands(&mut self, cmds: Vec<ConsoleCommand>) {
        let master = self.master_volume();
        let suit = self.suit_volume();
        for cmd in cmds {
            match classify_shell_command(&cmd) {
                Some(ShellStuffAction::CloseMenu) => {
                    self.buy_team_class_ui.close();
                    self.clear_vgui_menu();
                    self.clear_text_menu();
                }
                Some(ShellStuffAction::PlaySound(sample)) => {
                    self.push_2d_event(sample, master, PITCH_NORM, 0, 0, 0.0);
                }
                Some(ShellStuffAction::SpeakSentence(spec)) => {
                    self.queue_vox_sentence(&spec, suit * master, None);
                }
                Some(ShellStuffAction::Mp3(args)) => self.music.handle_mp3_command(&args),
                Some(ShellStuffAction::Cd(args)) => self.music.handle_cd_command(&args),
                Some(ShellStuffAction::StopSound) => {
                    self.tracked_channels.clear();
                    self.queued_audio.push(WebAudioEvent::StopAll);
                }
                Some(ShellStuffAction::Echo(text)) => self.cvars.info(text),
                None => {}
            }
        }
    }

    /// Accepts captured mono microphone PCM from the browser (Web Audio AudioWorklet / ScriptProcessor)
    /// when `+voicerecord` is active (or during local `voice_loopback` testing).
    pub fn push_voice_mic_pcm(&mut self, samples: &[f32], sample_rate: u32) {
        if samples.is_empty() {
            return;
        }
        let voice_enable =
            self.cvars.get_bool("voice_enable") && self.cvars.get_bool("voice_modenable");
        let voice_loopback = self.cvars.get_bool("voice_loopback");
        let recording = self.input.actions.contains("voicerecord") || voice_loopback;
        if !voice_enable || !recording {
            return;
        }
        let avg_gain = self.cvar_f32_clamped("voice_avggain", 0.5, 0.0, 5.0);
        let max_gain = self.cvar_f32_clamped("voice_maxgain", 5.0, 0.0, 20.0);
        let now = f64::from(self.time_sec);
        self.voice.push_mic_samples(
            samples,
            sample_rate,
            now,
            voice_enable,
            voice_loopback,
            avg_gain,
            max_gain,
        );
        let outgoing = self.voice.take_outgoing();
        for pkt in outgoing {
            match &mut self.session {
                SessionMode::Idle => {}
                SessionMode::Local { game, .. } => game.connection_mut().send_voice_data(&pkt),
                SessionMode::Remote { conn, .. } => conn.send_voice_data(&pkt),
            }
        }
    }

    /// Advances the active session by `dt_secs`, runs usercmds, queues audio events, and emits `FrameView`.
    pub fn step(&mut self, dt_secs: f64) -> StepOutput {
        let dt = dt_secs.clamp(0.0, MAX_STEP);
        self.last_dt = dt as f32;
        self.time_sec += dt as f32;
        if dt > 1e-5 {
            let inst_fps = (1.0 / dt) as f32;
            let inst_ms = (dt * 1000.0) as f32;
            self.fps_smooth = self.fps_smooth * 0.9 + inst_fps * 0.1;
            self.frame_ms_smooth = self.frame_ms_smooth * 0.9 + inst_ms * 0.1;
        }
        self.weapon_buckets.step(dt as f32);

        // Capture new console log lines for top-left `developer 1` / `contimes` notify overlay.
        let log_len = self.cvars.log_lines().len();
        if log_len > self.last_log_seen {
            let now_t = f64::from(self.time_sec);
            let new_entries: Vec<String> = self
                .cvars
                .log_lines()
                .iter()
                .skip(self.last_log_seen)
                .map(|entry| entry.text.clone())
                .collect();
            for text in new_entries {
                self.console_notify_lines.push((text, now_t));
            }
            if self.console_notify_lines.len() > 16 {
                let excess = self.console_notify_lines.len() - 16;
                self.console_notify_lines.drain(..excess);
            }
            self.last_log_seen = log_len;
        } else if log_len < self.last_log_seen {
            self.last_log_seen = log_len;
        }

        let multiplayer = self.current_max_clients() > 1;
        let local_cheats =
            matches!(self.session, SessionMode::Local { .. }) && self.cvars.get_bool("sv_cheats");
        self.cvars.set_exec_context(cs_cvar::CvarSetContext {
            multiplayer,
            cheats_enabled: local_cheats,
            trusted: false,
        });

        // Sync dirty userinfo / client CVars into active session.
        self.sync_client_cvars_to_session(false);

        let interp = match &self.session {
            SessionMode::Idle => 0.1,
            SessionMode::Local { game, .. } => game.connection().frames().settings.interp,
            SessionMode::Remote { conn, .. } => conn.frames().settings.interp,
        };
        let right_hand = self.cvars.get_bool("cl_righthand");
        let in_intermission = match &self.session {
            SessionMode::Idle => false,
            SessionMode::Local { game, .. } => game.connection().fx().hud.intermission,
            SessionMode::Remote { conn, .. } => conn.fx().hud.intermission,
        };
        // `V_CalcIntermissionRefdef` clears the view model during the intermission.
        let draw_viewmodel = self.cvars.get_bool("r_drawviewmodel") && !in_intermission;
        // `CAM_Think` (client.dll 0x10059cd0): `thirdperson` is refused with more than one slot.
        let max_clients = match &self.session {
            SessionMode::Idle => 0,
            SessionMode::Local { game, .. } => game
                .connection()
                .server_info()
                .map_or(0, |i| u32::from(i.max_clients)),
            SessionMode::Remote { conn, .. } => {
                conn.server_info().map_or(0, |i| u32::from(i.max_clients))
            }
        };
        let cam_view = [self.camera.pitch_deg, self.camera.yaw_deg, 0.0];
        let held_actions = &self.input.actions;
        self.third_cam.think_with_registry(
            &mut self.cvars,
            |n| held_actions.contains(n),
            max_clients,
            cam_view,
        );

        let pending_cmds = std::mem::take(&mut self.input.pending_commands);
        for cmd in pending_cmds {
            self.dispatch_command(&cmd);
        }

        // Confirm an open weapon bucket selection on `+attack` without firing a shot.
        if self.weapon_buckets.active_slot.is_some() && self.input.actions.contains("attack") {
            let confirmed = match &self.session {
                SessionMode::Idle => None,
                SessionMode::Local { game, .. } => self
                    .weapon_buckets
                    .confirm_selection(&game.connection().fx().hud),
                SessionMode::Remote { conn, .. } => {
                    self.weapon_buckets.confirm_selection(&conn.fx().hud)
                }
            };
            if let Some(wname) = confirmed {
                self.input.actions.remove("attack");
                self.play_ui_sound(WeaponBucketSound::Select.vfs_path());
                self.send_stringcmd(&wname);
            }
        }

        // Apply keyboard turn/look binds (`+left`, `+right`, `+lookup`, `+lookdown`, `+klook`).
        let look_params = KeyboardLookParams {
            dt: dt as f32,
            yawspeed: finite_or(self.cvars.get_f32("cl_yawspeed"), 210.0),
            pitchspeed: finite_or(self.cvars.get_f32("cl_pitchspeed"), 225.0),
            anglespeedkey: finite_or(self.cvars.get_f32("cl_anglespeedkey"), 0.67),
            pitch_up: finite_or(self.cvars.get_f32("cl_pitchup"), 89.0),
            pitch_down: finite_or(self.cvars.get_f32("cl_pitchdown"), 89.0),
        };
        self.input
            .apply_keyboard_angles(&mut self.camera, &look_params);

        // Apply accumulated frame mouse delta with m_filter, m_customaccel*, zoom ratio,
        // m_yaw/m_pitch, cl_pitchup/cl_pitchdown, and +strafe / lookstrafe right before usercmd!
        self.sample_accumulated_mouse_delta();

        let speeds = MoveSpeeds {
            forward: finite_or(self.cvars.get_f32("cl_forwardspeed"), 400.0),
            back: finite_or(self.cvars.get_f32("cl_backspeed"), 400.0),
            side: finite_or(self.cvars.get_f32("cl_sidespeed"), 400.0),
            up: finite_or(self.cvars.get_f32("cl_upspeed"), 320.0),
            walk_key: finite_or(self.cvars.get_f32("cl_movespeedkey"), 0.52),
        };
        let cmd = self
            .input
            .build_usercmd(&mut self.camera, dt, interp, &speeds, 180.0);

        let mut local_ticks = 0u32;
        match &mut self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, pending } => {
                let conn = game.connection_mut();
                if conn.state() == &ConnState::InGame {
                    conn.queue_cmd(cmd);
                }
                *pending += dt;
                let mut steps = 0usize;
                while *pending >= FRAME_SECS && steps < MAX_LOCAL_STEPS_PER_FRAME {
                    game.step();
                    *pending -= FRAME_SECS;
                    steps += 1;
                }
                if *pending >= FRAME_SECS {
                    // Drain any excess backlog after hitting the per-frame cap so slow single-threaded
                    // WASM frames gracefully slow game-time instead of spiraling to 0 FPS.
                    *pending = 0.0;
                }
                local_ticks = steps as u32;
            }
            SessionMode::Remote { conn, now, .. } => {
                if conn.state() == &ConnState::InGame {
                    conn.queue_cmd(cmd);
                }
                *now += dt;
                conn.pump(*now);
            }
        }

        // Drive LoadingDialogUi / ServerPasswordUi / DisconnectErrorDialog / S2C_REDIRECT from
        // live `ConnState` (1-to-1 parity with desktop `Cs16App::step`).
        if let Some(state) = self.conn_state() {
            if state.is_terminal() {
                let reason = match &state {
                    ConnState::Rejected(why) => Some(("Connection Rejected", why.clone())),
                    ConnState::Disconnected(why) => Some(("Disconnected", why.clone())),
                    _ => None,
                };
                let redirect = match &state {
                    ConnState::Redirect(addr) => Some(addr.clone()),
                    _ => None,
                };
                let last_addr = self.last_connect_addr.clone();
                self.disconnect();
                if let Some(addr) = redirect {
                    self.cvars
                        .info(format!("Redirecting connection to {addr}."));
                    self.last_connect_addr = Some(addr.clone());
                    self.pending_remote_connect = Some(addr);
                } else if let Some((title, why)) = reason {
                    self.cvars.error(format!("Disconnected: {why}"));
                    if why == cs_clientcore::connection::BAD_PASSWORD_REJECT_REASON
                        || why.to_ascii_lowercase().contains("bad password")
                        || why.to_ascii_lowercase().contains("invalid password")
                    {
                        if let Some(addr) = last_addr {
                            self.password_ui.target_addr = addr;
                        }
                        self.password_ui.password.clear();
                        self.password_ui.open = true;
                    } else {
                        self.disconnect_err_ui.trigger(title, why);
                    }
                }
            } else if !matches!(state, ConnState::InGame) {
                self.loading_ui.visible = true;
                let dl_progress = match &self.session {
                    SessionMode::Remote { conn, .. } => Some(conn.download_progress()),
                    SessionMode::Local { game, .. } => Some(game.connection().download_progress()),
                    SessionMode::Idle => None,
                };
                let (msg, prog) = match state {
                    ConnState::AwaitChallenge => (
                        "Establishing network connection to server...".to_string(),
                        0.2,
                    ),
                    ConnState::AwaitConnection => ("Connecting to server...".to_string(), 0.45),
                    ConnState::Signon => {
                        if let Some((pending, cur)) = dl_progress
                            && pending > 0
                        {
                            let file = cur.unwrap_or_else(|| "resources".to_string());
                            (format!("Downloading {file} ({pending} left)..."), 0.6)
                        } else {
                            ("Downloading resources and precaching...".to_string(), 0.8)
                        }
                    }
                    _ => ("Loading...".to_string(), 0.1),
                };
                self.loading_ui.status_text = msg;
                self.loading_ui.progress = prog;
            } else {
                self.loading_ui.visible = false;
            }
        } else {
            self.loading_ui.visible = false;
        }

        // Drain allowlisted `svc_stufftext` shell commands, privilege-checked cvar mutations,
        // and connection console lines (`Con_Printf` / stufftext refusals) matching `cs-client`.
        let (shell_cmds, stuffed_cvars, conn_console_lines) = match &mut self.session {
            SessionMode::Idle => (Vec::new(), Vec::new(), Vec::new()),
            SessionMode::Local { game, .. } => {
                let conn = game.connection_mut();
                (
                    conn.take_shell_commands(),
                    conn.take_stuffed_cvars(),
                    conn.take_console_lines(),
                )
            }
            SessionMode::Remote { conn, .. } => (
                conn.take_shell_commands(),
                conn.take_stuffed_cvars(),
                conn.take_console_lines(),
            ),
        };
        if !shell_cmds.is_empty() {
            self.apply_shell_stufftext_commands(shell_cmds);
        }
        for (name, value) in stuffed_cvars {
            if let Err(msg) = self.cvars.set_from_stufftext(&name, &value) {
                self.cvars.warn(msg);
            }
        }
        for line in conn_console_lines {
            self.cvars.info(line);
        }

        // Sync retail `autobuy.txt` / `rebuy.txt` once upon reaching `ConnState::InGame`.
        if self.is_in_game() && !self.buy_scripts_synced {
            self.buy_scripts_synced = true;
            if let Some(vfs) = self.vfs.clone() {
                if let Ok(text) = vfs.read_string_lossy("autobuy.txt") {
                    let tokens = parse_buy_script_file(&text);
                    if !tokens.is_empty() {
                        self.send_stringcmd(&format!("cl_setautobuy {}", tokens.join(" ")));
                    }
                }
                if let Ok(text) = vfs.read_string_lossy("rebuy.txt") {
                    let tokens = parse_buy_script_file(&text);
                    if !tokens.is_empty() {
                        self.send_stringcmd(&format!("cl_setrebuy {}", tokens.join(" ")));
                    }
                }
            }
        }

        let server_map = match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => game
                .connection()
                .precache()
                .world_model()
                .map(normalize_map_name),
            SessionMode::Remote { conn, .. } => {
                conn.precache().world_model().map(normalize_map_name)
            }
        };

        let map_sync = match (server_map, self.loaded_map.as_deref()) {
            (Some(srv), Some(cur)) if srv == cur => MapSyncAction::None,
            (Some(srv), _) => MapSyncAction::Load(srv),
            (None, Some(_)) if matches!(self.session, SessionMode::Idle) => MapSyncAction::Unload,
            _ => MapSyncAction::None,
        };

        let sess_now = self.session_time();
        let default_fov = self.cvars.get_f32("default_fov").clamp(60.0, 120.0);
        let corpsestay = {
            let v = self.cvars.get_f32("cl_corpsestay");
            if v.is_finite() { v.max(0.0) } else { 600.0 }
        };
        let cl_weather_i = self.cvars.get_i32("cl_weather").clamp(0, 3);
        let (view_entity, predicted_view_anims) = match &mut self.session {
            SessionMode::Idle => (None, Vec::new()),
            SessionMode::Local { game, .. } => {
                let conn = game.connection_mut();
                conn.fx_mut().set_corpse_stay(f64::from(corpsestay));
                conn.fx_mut().step_geiger(sess_now);
                (
                    conn.view_entity(),
                    conn.drain_view_anims()
                        .into_iter()
                        .map(|a| (a.seq, a.body))
                        .collect(),
                )
            }
            SessionMode::Remote { conn, .. } => {
                conn.fx_mut().set_corpse_stay(f64::from(corpsestay));
                conn.fx_mut().step_geiger(sess_now);
                (
                    conn.view_entity(),
                    conn.drain_view_anims()
                        .into_iter()
                        .map(|a| (a.seq, a.body))
                        .collect(),
                )
            }
        };
        let inputs = ViewInputs {
            now: sess_now,
            frametime: dt,
            right_hand,
            draw_viewmodel,
            trace_glow: self.cvars.get_bool("r_traceglow"),
            third_person: self.third_cam.third_person,
            default_fov,
            viewmodel_fov: self.cvars.get_f32("viewmodel_fov").clamp(50.0, 120.0),
            cl_bob: self.cvars.get_f32("cl_bob"),
            cl_bobcycle: self.cvars.get_f32("cl_bobcycle"),
            cl_bobup: self.cvars.get_f32("cl_bobup"),
            cl_rollangle: self.cvars.get_f32("cl_rollangle"),
            cl_rollspeed: self.cvars.get_f32("cl_rollspeed"),
            cl_viewmodel_lag: self.cvars.get_f32("cl_viewmodel_lag"),
            cl_weather: cl_weather_i > 0,
            cl_weather_density: cl_weather_i.max(1) as u8,
            sv_cheats: self.cvars.get_bool("sv_cheats"),
            sv_showimpacts: self.cvars.get_i32("sv_showimpacts"),
            sv_showhitboxes: self.cvars.get_bool("sv_showhitboxes"),
            spec_xray: self.cvars.get_bool("spec_xray"),
            spec_pip: self.cvars.get_i32("spec_pip"),
            cl_time: None,
            view_entity,
            predicted_view_anims,
            cl_lw: self.cvars.get_bool("cl_lw"),
            corpsestay,
            tracer: cs_client::render::particles::TracerParams::from_cvars(&self.cvars),
        };
        let view_angles = Vec3::new(self.camera.pitch_deg, self.camera.yaw_deg, 0.0);

        let mut built_view = None;
        let mut new_registry = None;
        let mut drained_sounds = Vec::new();
        let mut drained_voice: Vec<VoiceEvent> = Vec::new();
        let mut drained_predicted = Vec::new();
        let mut angle_updates = Vec::new();
        let mut unknown_msgs = Vec::new();
        let mut mod_hud_stats = (100i32, 0i32, 0i32);
        let mut local_entity = None;

        match &mut self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, .. } => {
                let conn = game.connection_mut();
                if conn.state() == &ConnState::InGame {
                    let (fv, reg) = self.view.build(conn, view_angles, &inputs);
                    built_view = Some(fv);
                    new_registry = reg;
                }
                local_entity = conn.player_slot().map(|s| u16::from(s) + 1);
                drained_sounds = conn.fx_mut().sounds.drain();
                drained_voice = conn.fx_mut().voice.drain();
                drained_predicted = conn.predictor_mut().take_sounds();
                unknown_msgs = conn.fx_mut().hud.unknown_messages.drain(..).collect();
                mod_hud_stats = (
                    i32::from(conn.fx().hud.health),
                    i32::from(conn.fx().hud.armor),
                    conn.fx().hud.money,
                );
                angle_updates = conn.take_view_angle_updates();
            }
            SessionMode::Remote { conn, .. } => {
                if conn.state() == &ConnState::InGame {
                    let (fv, reg) = self.view.build(&mut **conn, view_angles, &inputs);
                    built_view = Some(fv);
                    new_registry = reg;
                }
                local_entity = conn.player_slot().map(|s| u16::from(s) + 1);
                drained_sounds = conn.fx_mut().sounds.drain();
                drained_voice = conn.fx_mut().voice.drain();
                drained_predicted = conn.predictor_mut().take_sounds();
                unknown_msgs = conn.fx_mut().hud.unknown_messages.drain(..).collect();
                mod_hud_stats = (
                    i32::from(conn.fx().hud.health),
                    i32::from(conn.fx().hud.armor),
                    conn.fx().hud.money,
                );
                angle_updates = conn.take_view_angle_updates();
            }
        }

        // Update zoom sensitivity multiplier from active FOV (`zoom_sensitivity_ratio`) and
        // clamp `spec_pip` per retail `CHudSpectator::CheckSettings`.
        if let Some(fv) = &built_view {
            let base_fov = finite_or(fv.fov, default_fov).clamp(10.0, 120.0);
            let zoom_ratio = finite_or(self.cvars.get_f32("zoom_sensitivity_ratio"), 1.2).max(0.0);
            self.mouse_sens_scale = if default_fov > 1.0 && (base_fov - default_fov).abs() > 1e-4 {
                (base_fov / default_fov) * zoom_ratio
            } else {
                1.0
            };
            self.spec_check_inset(fv, sess_now);
        } else {
            self.mouse_sens_scale = 1.0;
        }

        for um in unknown_msgs {
            self.ingest_mod_usermsg(&um.name, &um.payload);
        }
        let _ = self.mod_transfer.take_errors();
        for cmd in self.mod_transfer.take_outgoing_commands() {
            self.send_stringcmd(&cmd);
        }
        for cmd in self.mod_host.take_execs() {
            self.send_stringcmd(&cmd);
        }
        self.last_mod_hud = if matches!(self.session, SessionMode::Idle) {
            Vec::new()
        } else {
            self.mod_host.render_hud(
                (dt * 1000.0).round() as i32,
                mod_hud_stats.0,
                mod_hud_stats.1,
                mod_hud_stats.2,
            )
        };

        for upd in angle_updates {
            match upd {
                ViewAngleUpdate::Set(v) => {
                    if v.x.is_finite() {
                        self.camera.pitch_deg = v.x.clamp(-89.0, 89.0);
                    }
                    if v.y.is_finite() {
                        self.camera.yaw_deg = v.y.rem_euclid(360.0);
                    }
                }
                ViewAngleUpdate::AddYaw(yaw) => {
                    if yaw.is_finite() {
                        self.camera.yaw_deg = (self.camera.yaw_deg + yaw).rem_euclid(360.0);
                    }
                }
            }
        }

        if let Some(fv) = &built_view
            && fv.eye.is_finite()
        {
            self.camera.position = fv.eye;
        }
        let anim_eye = built_view
            .as_ref()
            .map_or(self.camera.position, |fv| fv.eye);
        let anim_yaw = self.camera.yaw_deg;
        match &self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, .. } => {
                self.hud_anim.step_with_pose(
                    dt as f32,
                    &game.connection().fx().hud,
                    sess_now,
                    anim_eye,
                    anim_yaw,
                );
            }
            SessionMode::Remote { conn, .. } => {
                self.hud_anim.step_with_pose(
                    dt as f32,
                    &conn.fx().hud,
                    sess_now,
                    anim_eye,
                    anim_yaw,
                );
            }
        }

        let listener = self.camera.position.to_array();
        let right = if let Some(fv) = &built_view {
            fv.listener_right.to_array()
        } else {
            let yaw = self.camera.yaw_deg.to_radians();
            [yaw.sin(), -yaw.cos(), 0.0]
        };

        for ev in drained_voice {
            self.voice.handle_event(ev, sess_now);
        }

        self.step_music_and_dsp(
            dt as f32,
            built_view.as_ref().is_some_and(|v| v.waterlevel >= 3),
        );

        for sc in drained_sounds {
            self.push_sound_event(sc, listener, right, local_entity);
        }

        if let Some(fv) = &built_view {
            for impact in &fv.impact_sounds {
                self.push_sound_event(
                    SoundCommand::Start(impact.clone()),
                    listener,
                    right,
                    local_entity,
                );
            }
            let master = self.master_volume();
            for (sender, code, pitch) in &fv.radio_audio {
                self.play_send_audio_with_radar(code, master, *pitch, *sender, sess_now);
            }
            for (vol, kind) in &fv.reload_sounds {
                if self.audio_unlocked {
                    let v = (f32::from(*vol) / 255.0) * master;
                    self.push_2d_event(
                        reload_sound_path(*kind).to_string(),
                        v,
                        PITCH_NORM,
                        local_entity.unwrap_or(1),
                        0,
                        0.0,
                    );
                }
            }
            for path in &fv.anim_sounds {
                if self.audio_unlocked {
                    self.push_2d_event(
                        normalize_sound_path(path),
                        0.8 * master,
                        PITCH_NORM,
                        local_entity.unwrap_or(1),
                        1,
                        0.0,
                    );
                }
            }
        }

        for ps in drained_predicted {
            if ps.volume.is_finite() {
                let start = SoundStart::by_name(
                    &ps.sample,
                    local_entity.unwrap_or(1),
                    ps.channel.clamp(0, 7) as u8,
                    self.camera.position,
                    ps.volume,
                    ps.attenuation,
                    ps.pitch.clamp(2, 255) as u8,
                );
                self.push_sound_event(SoundCommand::Start(start), listener, right, local_entity);
            }
        }

        // Update tracked 3D ambient/looping channels for live listener movement & stereo pan!
        self.update_tracked_channels(listener, right, built_view.as_ref());

        // Voice playback honoring `voice_enable`, `voice_modenable`, `cl_mute_enemy_team`, and per-slot scales.
        let voice_enable =
            self.cvars.get_bool("voice_enable") && self.cvars.get_bool("voice_modenable");
        let voice_scale = self.cvar_f32_clamped("voice_scale", 1.0, 0.0, 4.0);
        let muted_mask = self.compute_enemy_voice_mute_mask();
        let decoded_voice = self.voice.drain_decoded(voice_enable);
        if self.audio_unlocked {
            for (speaker, sample_rate, samples) in decoded_voice {
                let idx = usize::from(speaker);
                if idx < 32 && (muted_mask & (1u32 << idx)) != 0 {
                    continue;
                }
                let p_scale = self
                    .voice_player_scales
                    .get(idx)
                    .copied()
                    .unwrap_or(1.0)
                    .clamp(0.0, 2.0);
                let gain = voice_scale * p_scale;
                if gain > 0.0 && !samples.is_empty() {
                    self.queued_audio.push(WebAudioEvent::VoicePcm {
                        speaker,
                        sample_rate,
                        samples,
                        volume: gain,
                    });
                }
            }
        }

        self.collect_hud_feeds(sess_now);
        self.sync_vgui_menu_state();

        // On rising edge of modal opening, clear held keys so movement doesn't stick.
        let modal_now = self.any_modal_open();
        if modal_now && !self.was_modal_open {
            self.input.clear_held();
            self.pending_mouse_delta = (0.0, 0.0);
            self.prev_mouse_delta = (0.0, 0.0);
        }
        self.was_modal_open = modal_now;
        self.sync_voice_capture_event();

        StepOutput {
            view: built_view,
            new_registry,
            map_sync,
            local_ticks,
        }
    }

    fn compute_enemy_voice_mute_mask(&self) -> u32 {
        if !self.cvars.get_bool("cl_mute_enemy_team") {
            return 0;
        }
        let Some(local_slot1) = self.local_slot().map(|s| s + 1) else {
            return 0;
        };
        let mut mask = 0u32;
        self.with_hud(|h| {
            let local_team = h
                .players
                .get(&local_slot1)
                .map(|p| p.team.as_str())
                .filter(|t| *t == "CT" || *t == "TERRORIST");
            if let Some(lt) = local_team {
                for (&slot1, pinfo) in &h.players {
                    if (1..=32).contains(&slot1)
                        && (pinfo.team == "CT" || pinfo.team == "TERRORIST")
                        && pinfo.team != lt
                    {
                        mask |= 1u32 << (slot1 - 1);
                    }
                }
            }
        });
        mask
    }

    fn collect_hud_feeds(&mut self, now: f64) {
        let loc = self.loc.as_ref();
        let titles = Some(&self.titles);
        let mute_enemy = self.cvars.get_bool("cl_mute_enemy_team");
        let feed_life = f64::from(finite_or(self.cvars.get_f32("hud_deathnotice_time"), 6.0));
        let chat_life = f64::from(finite_or(self.cvars.get_f32("hud_saytext_time"), 5.0));
        let center_life = f64::from(self.cvar_f32_clamped("scr_centertime", 2.0, 0.5, 15.0));
        let in_game = self.is_in_game();
        let local_slot1 = self.local_slot().map(|s| s + 1);
        let need_names = match &self.session {
            SessionMode::Idle => return,
            SessionMode::Local { game, .. } => game
                .connection()
                .fx()
                .hud
                .text
                .iter()
                .any(|l| l.dest == 3 || l.dest == 5),
            SessionMode::Remote { conn, .. } => conn
                .fx()
                .hud
                .text
                .iter()
                .any(|l| l.dest == 3 || l.dest == 5),
        };
        let names = if need_names {
            match &self.session {
                SessionMode::Idle => BTreeMap::new(),
                SessionMode::Local { game, .. } => extract_names(game.connection().userinfos()),
                SessionMode::Remote { conn, .. } => extract_names(conn.userinfos()),
            }
        } else {
            BTreeMap::new()
        };
        let hud = match &mut self.session {
            SessionMode::Idle => return,
            SessionMode::Local { game, .. } => &mut game.connection_mut().fx_mut().hud,
            SessionMode::Remote { conn, .. } => &mut conn.fx_mut().hud,
        };
        let local_team = local_slot1
            .and_then(|s| hud.players.get(&s))
            .map(|p| p.team.as_str())
            .filter(|t| *t == "CT" || *t == "TERRORIST")
            .map(str::to_string);

        for d in hud.deaths.drain(..) {
            self.hud_deaths.push((d, now));
        }
        for line in hud.chat.drain(..) {
            let team = hud.players.get(&line.sender).map(|p| p.team.clone());
            if mute_enemy
                && let (Some(lt), Some(st)) = (&local_team, &team)
                && (st == "CT" || st == "TERRORIST")
                && st != lt
            {
                continue;
            }
            let text = format_saytext_with_titles(&line.text, &line.params, loc, titles);
            if !text.is_empty() {
                self.hud_chat.push((HudChatEntry { text, team }, now));
            }
        }
        if hud.hud_resets != self.last_hud_resets {
            self.last_hud_resets = hud.hud_resets;
            self.hud_pickups.clear();
        }
        for wid in hud.weapon_pickups.drain(..) {
            let empty = matches!(hud.clips.get(&wid), Some(&0))
                && hud.weapons.get(&wid).is_some_and(|w| {
                    w.ammo1_type != 255 && hud.ammo.get(&w.ammo1_type).copied().unwrap_or(0) == 0
                });
            if let Some(existing) = self.hud_pickups.iter_mut().find(
                |e| matches!(e.kind, PickupKind::Weapon { weapon_id, .. } if weapon_id == wid),
            ) {
                existing.kind = PickupKind::Weapon {
                    weapon_id: wid,
                    empty,
                };
                existing.end_time = now + 5.0;
            } else {
                self.hud_pickups.push(PickupHistoryEntry {
                    kind: PickupKind::Weapon {
                        weapon_id: wid,
                        empty,
                    },
                    end_time: now + 5.0,
                });
            }
        }
        for (ammo_id, amount) in hud.ammo_pickups.drain(..) {
            if let Some(existing) = self
                .hud_pickups
                .iter_mut()
                .find(|e| matches!(e.kind, PickupKind::Ammo { ammo_id: id, .. } if id == ammo_id))
            {
                existing.kind = PickupKind::Ammo { ammo_id, amount };
                existing.end_time = now + 5.0;
            } else {
                self.hud_pickups.push(PickupHistoryEntry {
                    kind: PickupKind::Ammo { ammo_id, amount },
                    end_time: now + 5.0,
                });
            }
        }
        for classname in hud.item_pickups.drain(..) {
            if let Some(existing) = self
                .hud_pickups
                .iter_mut()
                .find(|e| matches!(&e.kind, PickupKind::Item { classname: c } if c == &classname))
            {
                existing.end_time = now + 5.0;
            } else {
                self.hud_pickups.push(PickupHistoryEntry {
                    kind: PickupKind::Item { classname },
                    end_time: now + 5.0,
                });
            }
        }
        if self.hud_pickups.len() > 12 {
            let excess = self.hud_pickups.len() - 12;
            self.hud_pickups.drain(..excess);
        }

        let mut got_dest4 = false;
        for line in hud.text.drain(..) {
            let is_chat = line.dest == 3 || line.dest == 5;
            let text = if is_chat {
                format_saytext_with_titles(&line.message, &line.params, loc, titles)
            } else {
                format_message_with_titles(&line.message, &line.params, loc, titles)
            };
            if text.is_empty() {
                continue;
            }
            match line.dest {
                4 => {
                    self.hud_center = Some((text, now));
                    got_dest4 = true;
                }
                3 | 5 => {
                    let team = (line.dest == 5)
                        .then(|| line.message.trim().parse::<u8>().ok())
                        .flatten()
                        .and_then(|slot1| hud.players.get(&slot1))
                        .map(|p| p.team.clone())
                        .or_else(|| {
                            line.params.iter().find_map(|param| {
                                names
                                    .iter()
                                    .find(|(_, n)| *n == param)
                                    .and_then(|(slot0, _)| slot0.checked_add(1))
                                    .and_then(|slot1| hud.players.get(&slot1))
                                    .map(|p| p.team.clone())
                            })
                        });
                    self.hud_chat.push((HudChatEntry { text, team }, now));
                }
                1 => self.hud_notify.push((text, now)),
                _ => {}
            }
        }
        if let Some(text) = hud.center_print.take()
            && !got_dest4
        {
            let text = format_message_with_titles(&text, &[], loc, titles);
            if !text.is_empty() {
                self.hud_center = Some((text, now));
            }
        }
        if hud
            .menu
            .as_ref()
            .is_some_and(|m| !m.multipart && (m.keys == 0 || m.text.is_empty()))
        {
            hud.menu = None;
        }
        match (&hud.menu, &self.hud_menu_since) {
            (Some(m), _) if m.multipart => self.hud_menu_since = None,
            (Some(m), Some((_, t))) if *t == m.text => {}
            (Some(m), _) => self.hud_menu_since = Some((now, m.text.clone())),
            (None, _) => self.hud_menu_since = None,
        }
        if let Some(m) = &hud.menu
            && !m.multipart
            && m.display_time > 0
            && let Some((since, _)) = &self.hud_menu_since
            && now - since > f64::from(m.display_time)
        {
            hud.menu = None;
        }

        if self.hud_deaths.len() > 8 {
            let excess = self.hud_deaths.len() - 8;
            self.hud_deaths.drain(..excess);
        }
        if self.hud_chat.len() > 10 {
            let excess = self.hud_chat.len() - 10;
            self.hud_chat.drain(..excess);
        }
        if self.hud_notify.len() > 8 {
            let excess = self.hud_notify.len() - 8;
            self.hud_notify.drain(..excess);
        }
        if feed_life <= 0.0 {
            self.hud_deaths.clear();
        } else {
            self.hud_deaths.retain(|(_, t)| now - *t <= feed_life);
        }
        if chat_life <= 0.0 {
            self.hud_chat.clear();
            self.hud_notify.clear();
        } else {
            self.hud_chat.retain(|(_, t)| now - *t <= chat_life);
            self.hud_notify.retain(|(_, t)| now - *t <= chat_life);
        }
        self.hud_pickups.retain(|e| now <= e.end_time);
        if self
            .hud_center
            .as_ref()
            .is_some_and(|(_, t)| now - *t > center_life)
        {
            self.hud_center = None;
        }

        // Open MOTD once when the complete MOTD arrives in-game.
        let motd_ready = hud.motd_complete && !hud.motd.is_empty();
        if !self.motd_shown && motd_ready && in_game {
            self.motd_shown = true;
            self.motd_ui.open = true;
        }
    }

    fn play_ui_sound(&mut self, path: &str) {
        let vol = self.master_volume();
        self.push_2d_event(path.to_string(), vol, PITCH_NORM, 0, 0, 0.0);
    }

    fn local_is_ct(&self) -> bool {
        let Some(s) = self.local_slot() else {
            return true;
        };
        self.with_hud(|h| h.players.get(&(s + 1)).is_some_and(|p| p.team == "CT"))
            .unwrap_or(true)
    }

    fn sync_vgui_menu_state(&mut self) {
        let use_vgui = self.cvars.get_bool("_vgui_menus");
        if !use_vgui {
            self.buy_team_class_ui.close();
            return;
        }
        let active = self
            .with_hud(|h| {
                h.vgui_menu
                    .as_ref()
                    .filter(|v| !v.multipart && v.keys != 0)
                    .cloned()
            })
            .flatten();
        if let Some(vm) = active
            && let Some(kind) = VguiMenuKind::from_vgui_menu_id(vm.menu_id, &vm.name)
        {
            let is_ct = self.local_is_ct();
            if kind.is_buy() && !self.buy_team_class_ui.is_open() {
                self.hud_center = None;
                self.hud_notify.retain(|(s, _)| !s.contains("BUY key"));
            }
            self.buy_team_class_ui.open_kind(kind, is_ct);
        }
    }

    fn dispatch_command(&mut self, cmd: &str) {
        if cmd == "invnext" || cmd == "invprev" {
            if self.buy_team_class_ui.is_open() {
                return;
            }
            let forward = cmd == "invnext";
            let owned = owned_set(self.owned_weapons());
            let fastswitch_mode = self.cvars.get_i32("hud_fastswitch");
            let (picked, snd) = match &self.session {
                SessionMode::Idle => (None, None),
                SessionMode::Local { game, .. } => step_inventory_cycle_mode(
                    &mut self.weapon_buckets,
                    &game.connection().fx().hud,
                    &owned,
                    forward,
                    fastswitch_mode,
                ),
                SessionMode::Remote { conn, .. } => step_inventory_cycle_mode(
                    &mut self.weapon_buckets,
                    &conn.fx().hud,
                    &owned,
                    forward,
                    fastswitch_mode,
                ),
            };
            if let Some(sound) = snd {
                self.play_ui_sound(sound.vfs_path());
            }
            if let Some(wname) = picked {
                self.send_stringcmd(&wname);
            }
            return;
        }
        if let Some(digit) = parse_slot_cmd(cmd) {
            if self.buy_team_class_ui.is_open() {
                self.handle_vgui_menu_digit(digit);
                return;
            }
            let menu_open = self
                .with_hud(|h| {
                    h.menu
                        .as_ref()
                        .is_some_and(|m| !m.multipart && m.keys != 0 && !m.text.is_empty())
                })
                .unwrap_or(false);
            if menu_open {
                let valid = self
                    .with_hud(|h| {
                        h.menu
                            .as_ref()
                            .is_some_and(|m| menu_key_enabled(m.keys, digit))
                    })
                    .unwrap_or(false);
                if valid {
                    let n = if digit == 0 { 10 } else { digit };
                    self.send_stringcmd(&format!("menuselect {n}"));
                    self.clear_text_menu();
                    return;
                }
            }
            if digit >= 1 {
                let owned = owned_set(self.owned_weapons());
                let fastswitch_mode = self.cvars.get_i32("hud_fastswitch");
                let (picked, snd) = match &self.session {
                    SessionMode::Idle => (None, None),
                    SessionMode::Local { game, .. } => self.weapon_buckets.on_slot_press_mode(
                        &game.connection().fx().hud,
                        &owned,
                        digit,
                        fastswitch_mode,
                    ),
                    SessionMode::Remote { conn, .. } => self.weapon_buckets.on_slot_press_mode(
                        &conn.fx().hud,
                        &owned,
                        digit,
                        fastswitch_mode,
                    ),
                };
                if let Some(sound) = snd {
                    self.play_ui_sound(sound.vfs_path());
                }
                if let Some(wname) = picked {
                    self.send_stringcmd(&wname);
                }
            }
            return;
        }
        self.send_stringcmd(cmd);
    }

    fn handle_vgui_menu_digit(&mut self, digit: u8) {
        let Some(res_path) = self.buy_team_class_ui.active_res.clone() else {
            return;
        };
        if digit == 0 {
            self.buy_team_class_ui.close();
            self.clear_vgui_menu();
            return;
        }
        if let Some(v) = &self.vfs {
            self.vgui_rt.load_res(v, &res_path);
        }
        let nodes = self.vgui_rt.compute_layout_mode(
            &res_path,
            [0.0, 0.0, 640.0, 480.0],
            VguiCoordMode::Proportional640,
            self.loc.as_ref(),
        );
        let buttons: Vec<_> = nodes
            .into_iter()
            .filter(|n| {
                n.visible
                    && matches!(
                        n.kind,
                        ControlKind::Button | ControlKind::MouseOverPanelButton
                    )
            })
            .collect();
        let lower = res_path.to_ascii_lowercase();
        let is_team = lower.contains("teammenu");
        let is_buy_submenu =
            !is_team && !lower.contains("classmenu") && !lower.contains("mainbuymenu");
        let money = self.with_hud(|h| h.money).unwrap_or(0);
        let ch = char::from(b'0' + digit);
        let is_ct = self.local_is_ct();
        if let Some(btn) = find_button_by_hotkey(&buttons, ch, is_team) {
            if btn.enabled
                && !(is_buy_submenu && btn.cost.is_some_and(|c| money < c as i32))
                && let Some(send) =
                    self.buy_team_class_ui
                        .handle_command(&btn.command, is_ct, self.vfs.as_ref())
            {
                self.send_stringcmd(&send);
                self.clear_vgui_menu();
            } else if !self.buy_team_class_ui.is_open() {
                self.clear_vgui_menu();
            }
        } else if buttons.is_empty()
            && let Some(cmd) = fallback_vgui_menu_command(&lower, digit, is_ct)
        {
            if let Some(send) = self
                .buy_team_class_ui
                .handle_command(cmd, is_ct, self.vfs.as_ref())
            {
                self.send_stringcmd(&send);
                self.clear_vgui_menu();
            } else if !self.buy_team_class_ui.is_open() {
                self.clear_vgui_menu();
            }
        }
    }

    fn clear_vgui_menu(&mut self) {
        match &mut self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, .. } => {
                game.connection_mut().fx_mut().hud.vgui_menu = None;
            }
            SessionMode::Remote { conn, .. } => conn.fx_mut().hud.vgui_menu = None,
        }
    }

    fn clear_text_menu(&mut self) {
        match &mut self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, .. } => game.connection_mut().fx_mut().hud.menu = None,
            SessionMode::Remote { conn, .. } => conn.fx_mut().hud.menu = None,
        }
    }

    fn send_stringcmd(&mut self, cmd: &str) {
        match &mut self.session {
            SessionMode::Idle => {}
            SessionMode::Local { game, .. } => game.connection_mut().send_stringcmd(cmd),
            SessionMode::Remote { conn, .. } => conn.send_stringcmd(cmd),
        }
    }

    fn owned_weapons(&self) -> u32 {
        match &self.session {
            SessionMode::Idle => 0,
            SessionMode::Local { game, .. } => {
                game.connection().client_data().map_or(0, |d| d.weapons)
            }
            SessionMode::Remote { conn, .. } => conn.client_data().map_or(0, |d| d.weapons),
        }
    }

    fn with_hud<R>(&self, f: impl FnOnce(&HudState) -> R) -> Option<R> {
        match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => Some(f(&game.connection().fx().hud)),
            SessionMode::Remote { conn, .. } => Some(f(&conn.fx().hud)),
        }
    }

    fn cvar_f32_clamped(&self, name: &str, default: f32, lo: f32, hi: f32) -> f32 {
        let v = self.cvars.get_f32(name);
        if v.is_finite() {
            v.clamp(lo, hi)
        } else {
            default
        }
    }

    fn master_volume(&self) -> f32 {
        self.cvar_f32_clamped("volume", 0.8, 0.0, 1.0)
    }

    fn suit_volume(&self) -> f32 {
        self.cvar_f32_clamped("suitvolume", 0.25, 0.0, 1.0)
    }

    fn step_music_and_dsp(&mut self, dt: f32, underwater: bool) {
        let mp3_vol = self.cvar_f32_clamped("mp3volume", 0.5, 0.0, 1.0);
        let bgm = self.cvars.get_bool("bgmvolume");
        let fade_time = self.cvar_f32_clamped("mp3fadetime", 2.0, 0.0, 30.0);
        self.music.set_params(mp3_vol, bgm, fade_time);

        let in_menu = matches!(self.session, SessionMode::Idle);
        if in_menu {
            if self.audio_unlocked {
                let menu_path = self.vfs.as_ref().and_then(|v| {
                    ["media/gamestartup.mp3", "media/Half-Life01.mp3"]
                        .into_iter()
                        .find(|p| v.exists(p))
                });
                self.music.sync_menu_music(true, menu_path);
            }
        } else {
            self.music.sync_menu_music(false, None);
        }

        self.sound_fade.step(dt);

        if !self.audio_unlocked {
            let _ = self.music.step(dt);
            return;
        }

        let fade_gain = self.sound_fade.gain();
        if (fade_gain - self.last_fade_gain).abs() > 0.005 {
            self.last_fade_gain = fade_gain;
            self.queued_audio
                .push(WebAudioEvent::SetFade { gain: fade_gain });
        }

        if underwater != self.last_underwater {
            self.last_underwater = underwater;
            self.queued_audio
                .push(WebAudioEvent::SetUnderwater(underwater));
        }

        let room_off = self.cvars.get_bool("room_off");
        let rt = if room_off {
            0
        } else {
            let raw = self.cvars.get_f32("room_type").max(0.0).round() as u16;
            if usize::from(raw) < NUM_ROOM_TYPES {
                raw
            } else {
                0
            }
        };
        if rt != self.last_room_type {
            self.last_room_type = rt;
            self.queued_audio.push(WebAudioEvent::SetRoomType(rt));
            if rt > 0 {
                let (left, right) = synthesize_room_ir(rt, WEB_ROOM_IR_SAMPLE_RATE);
                if !left.is_empty() {
                    self.queued_audio.push(WebAudioEvent::SetRoomIr {
                        room_type: rt,
                        sample_rate: WEB_ROOM_IR_SAMPLE_RATE,
                        left,
                        right,
                    });
                }
            }
        }

        for mcmd in self.music.step(dt) {
            match mcmd {
                MusicCommand::Play {
                    path,
                    looping,
                    volume,
                } => self.queued_audio.push(WebAudioEvent::PlayMusic {
                    path,
                    looping,
                    volume,
                }),
                MusicCommand::SetVolume(vol) => {
                    self.queued_audio.push(WebAudioEvent::SetMusicVolume(vol));
                }
                MusicCommand::Pause => self.queued_audio.push(WebAudioEvent::PauseMusic),
                MusicCommand::Resume => self.queued_audio.push(WebAudioEvent::ResumeMusic),
                MusicCommand::Stop => self.queued_audio.push(WebAudioEvent::StopMusic),
            }
        }
    }

    /// Converts WAV `cue ` / `smpl` loop frames to **seconds** using the WAV's native `sample_rate`.
    fn wav_loop_points_sec(&mut self, path: &str) -> (Option<f64>, Option<f64>) {
        let Some(vfs) = &self.vfs else {
            return (None, None);
        };
        let norm = normalize_sound_path(path);
        if let Some(&cached) = self.wav_loop_cache.get(&norm) {
            return cached;
        }
        let parsed = vfs
            .read_bytes(&norm)
            .ok()
            .and_then(|bytes| parse_wav_loop_points(&bytes))
            .map_or((None, None), |(start, end, rate)| {
                let sr = f64::from(rate.max(1));
                (Some(start as f64 / sr), Some(end as f64 / sr))
            });
        self.wav_loop_cache.insert(norm, parsed);
        parsed
    }

    fn wav_duration_sec(&mut self, path: &str) -> f32 {
        let Some(vfs) = &self.vfs else {
            return 0.35;
        };
        let norm = normalize_sound_path(path);
        if let Some(&cached) = self.wav_dur_cache.get(&norm) {
            return cached;
        }
        let dur = vfs
            .read_bytes(&norm)
            .ok()
            .and_then(|bytes| cs_client::audio::decode_wav(&bytes).ok())
            .map_or(0.35, |w| {
                w.frame_count() as f32 / w.sample_rate.max(1) as f32
            });
        self.wav_dur_cache.insert(norm, dur);
        dur
    }

    fn is_occluded(&self, listener: [f32; 3], pos: [f32; 3]) -> bool {
        if !self.cvars.get_bool("snd_occlusion")
            || self.cvar_f32_clamped("s_occfactor", 0.0, 0.0, 0.9) <= 0.0
        {
            return false;
        }
        let Some(coll) = &self.collision else {
            return false;
        };
        coll.trace_world(
            Vec3::from_array(listener),
            Vec3::from_array(pos),
            Hull::Point,
        )
        .fraction
            < 0.99
    }

    fn compute_3d_spatial(
        &self,
        pos: [f32; 3],
        listener: [f32; 3],
        right: [f32; 3],
        base_volume: f32,
        attenuation: f32,
        master: f32,
    ) -> (f32, f32, bool) {
        let dx = pos[0] - listener[0];
        let dy = pos[1] - listener[1];
        let dz = pos[2] - listener[2];
        let dist = (dx * dx + dy * dy + dz * dz).sqrt();
        let scale = if attenuation > 0.0 && dist.is_finite() {
            (1.0 - (dist * attenuation) / SOUND_NOMINAL_CLIP_DIST).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let pan = if dist > 1e-3 && dist.is_finite() {
            let dot = (dx * right[0] + dy * right[1] + dz * right[2]) / dist;
            (dot * 0.85).clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let occluded = scale > 0.0 && self.is_occluded(listener, pos);
        let occ_mul = if occluded { 0.65 } else { 1.0 };
        let gain = (base_volume * master * scale * occ_mul).clamp(0.0, 1.5);
        (gain, pan, occluded)
    }

    fn update_tracked_channels(
        &mut self,
        listener: [f32; 3],
        right: [f32; 3],
        view: Option<&FrameView>,
    ) {
        if !self.audio_unlocked || self.tracked_channels.is_empty() {
            return;
        }
        let master = self.master_volume();
        let keys: Vec<(u16, u8)> = self.tracked_channels.keys().copied().collect();
        for key in keys {
            let Some(ch) = self.tracked_channels.get(&key).cloned() else {
                continue;
            };
            let mut origin = ch.origin;
            if !ch.is_static
                && ch.entity > 0
                && let Some(fv) = view
                && let Some(Some(ent_pos)) = fv.entity_positions.get(usize::from(ch.entity))
            {
                origin = *ent_pos;
            }
            let pos = origin.to_array();
            let (gain, pan, occluded) = self.compute_3d_spatial(
                pos,
                listener,
                right,
                ch.base_volume,
                ch.attenuation,
                master,
            );
            if !ch.started {
                if let Some(entry) = self.tracked_channels.get_mut(&key) {
                    entry.origin = origin;
                    entry.last_gain = gain;
                    entry.last_pan = pan;
                    entry.last_occluded = occluded;
                    entry.started = true;
                }
                self.queued_audio.push(WebAudioEvent::Play3d {
                    path: ch.path,
                    volume: ch.base_volume * master,
                    pitch: ch.pitch,
                    attenuation: ch.attenuation,
                    pos,
                    listener,
                    right,
                    occluded,
                    entity: ch.entity,
                    channel: ch.channel,
                    is_static: ch.is_static,
                    loop_start_sec: ch.loop_start_sec,
                    loop_end_sec: ch.loop_end_sec,
                    delay_sec: 0.0,
                });
                continue;
            }
            let changed = (gain - ch.last_gain).abs() > 0.005
                || (gain == 0.0 && ch.last_gain > 0.0)
                || (pan - ch.last_pan).abs() > 0.015
                || occluded != ch.last_occluded
                || (origin - ch.origin).length_squared() > 1.0;
            if changed {
                if let Some(entry) = self.tracked_channels.get_mut(&key) {
                    entry.origin = origin;
                    entry.last_gain = gain;
                    entry.last_pan = pan;
                    entry.last_occluded = occluded;
                }
                self.queued_audio.push(WebAudioEvent::UpdateChannel {
                    entity: ch.entity,
                    channel: ch.channel,
                    volume: Some(gain),
                    pitch: None,
                    pos: Some(pos),
                    pan: Some(pan),
                    occluded: Some(occluded),
                });
            }
        }
    }

    fn push_2d_event(
        &mut self,
        path: String,
        volume: f32,
        pitch: u8,
        entity: u16,
        channel: u8,
        delay_sec: f32,
    ) {
        if !self.audio_unlocked || path.is_empty() {
            return;
        }
        let norm = normalize_sound_path(&path);
        let (loop_start_sec, loop_end_sec) = self.wav_loop_points_sec(&norm);
        self.queued_audio.push(WebAudioEvent::Play2d {
            path: norm,
            volume,
            pitch,
            entity,
            channel,
            loop_start_sec,
            loop_end_sec,
            delay_sec,
        });
    }

    /// Dispatches GoldSrc `SendAudio` (`%!MRAD_*` VOX sentences AND direct WAV paths) and arms
    /// radar `radio_flashes[sender]` for `3.3s` when `sender > 0`.
    pub fn play_send_audio_with_radar(
        &mut self,
        raw_spec: &str,
        volume: f32,
        pitch: u8,
        sender: u8,
        now: f64,
    ) {
        if sender > 0 {
            self.hud_anim
                .radio_flashes
                .insert(sender, now + RADIO_FLASH_DURATION_SECS);
        }
        if !self.audio_unlocked {
            return;
        }
        let spec = if raw_spec.trim().is_empty() {
            "misc/talk.wav"
        } else {
            raw_spec.trim()
        };
        let pitch = pitch.max(2);
        if let Some(rest) = spec.strip_prefix("%!") {
            let tok: String = rest
                .chars()
                .take_while(|c| (' '..='z').contains(c))
                .take(31)
                .collect();
            if tok.is_empty() {
                return;
            }
            self.queue_vox_sentence_with_pitch(&tok, volume, None, pitch);
        } else {
            self.push_2d_event(normalize_sound_path(spec), volume, pitch, 0, 2, 0.0);
        }
    }

    fn queue_vox_sentence(&mut self, spec: &str, volume: f32, spatial: Option<VoxSpatial>) {
        self.queue_vox_sentence_with_pitch(spec, volume, spatial, PITCH_NORM);
    }

    fn queue_vox_sentence_with_pitch(
        &mut self,
        spec: &str,
        volume: f32,
        spatial: Option<VoxSpatial>,
        base_pitch: u8,
    ) {
        if !self.audio_unlocked {
            return;
        }
        let Some(words) = self.sentences.resolve(spec) else {
            return;
        };
        let mut cursor_sec = 0.0f32;
        for w in words {
            if w.pause_sec > 0.0 {
                cursor_sec += w.pause_sec;
                continue;
            }
            let norm = normalize_sound_path(&w.path);
            let dur = self.wav_duration_sec(&norm);
            let vol = (volume * w.volume).clamp(0.0, 2.0);
            let word_pitch = if base_pitch != PITCH_NORM {
                ((f32::from(w.pitch) * f32::from(base_pitch) / f32::from(PITCH_NORM))
                    .round()
                    .clamp(20.0, 255.0)) as u8
            } else {
                w.pitch
            };
            if let Some(sp) = spatial {
                let occluded = self.is_occluded(sp.listener, sp.pos);
                let (loop_start_sec, loop_end_sec) = self.wav_loop_points_sec(&norm);
                self.queued_audio.push(WebAudioEvent::Play3d {
                    path: norm,
                    volume: vol,
                    pitch: word_pitch,
                    attenuation: sp.attenuation,
                    pos: sp.pos,
                    listener: sp.listener,
                    right: sp.right,
                    occluded,
                    entity: sp.entity,
                    channel: sp.channel,
                    is_static: false,
                    loop_start_sec,
                    loop_end_sec,
                    delay_sec: cursor_sec,
                });
            } else {
                self.push_2d_event(norm, vol, word_pitch, 0, 2, cursor_sec);
            }
            let pitch_rate = f32::from(word_pitch.max(20)) / f32::from(PITCH_NORM);
            cursor_sec += (dur / pitch_rate).max(0.04);
        }
    }

    fn stop_tracked_channel(&mut self, entity: u16, channel: u8) {
        if channel == 0 && entity != 0 {
            self.tracked_channels.retain(|&(e, _), _| e != entity);
        } else {
            self.tracked_channels.remove(&(entity, channel));
        }
        self.queued_audio
            .push(WebAudioEvent::StopChannel { entity, channel });
    }

    pub fn push_sound_event(
        &mut self,
        sc: SoundCommand,
        listener: [f32; 3],
        right: [f32; 3],
        local_entity: Option<u16>,
    ) {
        match sc {
            SoundCommand::RoomType(rt) => {
                self.cvars.set("room_type", rt.to_string());
                return;
            }
            SoundCommand::CdTrack { track, loop_track } => {
                self.music.handle_svc_cdtrack(track, loop_track);
                return;
            }
            SoundCommand::Fade {
                percent,
                hold_time,
                fade_out,
                fade_in,
            } => {
                self.sound_fade
                    .trigger(percent, hold_time, fade_out, fade_in);
                return;
            }
            _ => {}
        }

        let master = self.master_volume();
        let suit = self.suit_volume();
        let is_static_cmd = matches!(&sc, SoundCommand::Ambient(_));
        match sc {
            SoundCommand::Start(start) | SoundCommand::Ambient(start) => {
                let is_static = is_static_cmd;
                if start.is_stop() {
                    self.stop_tracked_channel(start.entity, start.channel);
                    return;
                }
                if !self.audio_unlocked && !is_static {
                    return;
                }
                if start.flags & (SND_FL_CHANGE_VOL | SND_FL_CHANGE_PITCH) != 0 {
                    let mut pan_upd = None;
                    let mut occ_upd = None;
                    let volume = if start.flags & SND_FL_CHANGE_VOL != 0 {
                        if let Some(ch_snapshot) = self
                            .tracked_channels
                            .get(&(start.entity, start.channel))
                            .cloned()
                        {
                            let pos = ch_snapshot.origin.to_array();
                            let (gain, pan, occ) = self.compute_3d_spatial(
                                pos,
                                listener,
                                right,
                                start.volume,
                                ch_snapshot.attenuation,
                                master,
                            );
                            if let Some(ch) = self
                                .tracked_channels
                                .get_mut(&(start.entity, start.channel))
                            {
                                ch.base_volume = start.volume;
                                ch.last_gain = gain;
                                ch.last_pan = pan;
                                ch.last_occluded = occ;
                            }
                            pan_upd = Some(pan);
                            occ_upd = Some(occ);
                            Some(gain)
                        } else {
                            Some(start.volume * master)
                        }
                    } else {
                        None
                    };
                    let pitch = if start.flags & SND_FL_CHANGE_PITCH != 0 {
                        if let Some(ch) = self
                            .tracked_channels
                            .get_mut(&(start.entity, start.channel))
                        {
                            ch.pitch = start.pitch;
                        }
                        Some(start.pitch)
                    } else {
                        None
                    };
                    if self.audio_unlocked {
                        self.queued_audio.push(WebAudioEvent::UpdateChannel {
                            entity: start.entity,
                            channel: start.channel,
                            volume,
                            pitch,
                            pos: Some(start.origin.to_array()),
                            pan: pan_upd,
                            occluded: occ_upd,
                        });
                    }
                    return;
                }
                let Some(raw) = self.resolve_sound_name(&start) else {
                    return;
                };
                if raw.starts_with('!') || raw.starts_with("%!") {
                    if !self.audio_unlocked {
                        return;
                    }
                    let is_2d = local_entity == Some(start.entity) || start.attenuation <= 0.0;
                    let base_vol = if is_2d {
                        start.volume * suit.max(0.25) * master
                    } else {
                        start.volume * master
                    };
                    let spatial = (!is_2d).then_some(VoxSpatial {
                        pos: start.origin.to_array(),
                        listener,
                        right,
                        attenuation: start.attenuation,
                        entity: start.entity,
                        channel: start.channel,
                    });
                    self.queue_vox_sentence(&raw, base_vol, spatial);
                    return;
                }
                let path = normalize_sound_path(&raw);
                let (loop_start_sec, loop_end_sec) = self.wav_loop_points_sec(&path);
                let is_looping = loop_start_sec.is_some() && loop_end_sec.is_some();
                let vol = start.volume * master;
                let (track_entity, track_channel) =
                    if (is_static || is_looping) && start.entity == 0 && start.channel == 0 {
                        let ch = self.next_static_anon_chan;
                        self.next_static_anon_chan = if ch == 255 { 128 } else { ch + 1 };
                        (0u16, ch)
                    } else {
                        (start.entity, start.channel)
                    };
                if local_entity == Some(start.entity) || start.attenuation <= 0.0 {
                    if self.audio_unlocked {
                        self.queued_audio.push(WebAudioEvent::Play2d {
                            path,
                            volume: vol,
                            pitch: start.pitch,
                            entity: track_entity,
                            channel: track_channel,
                            loop_start_sec,
                            loop_end_sec,
                            delay_sec: 0.0,
                        });
                    }
                } else {
                    let pos = start.origin.to_array();
                    let (gain, pan, occluded) = self.compute_3d_spatial(
                        pos,
                        listener,
                        right,
                        start.volume,
                        start.attenuation,
                        master,
                    );
                    if is_static || is_looping {
                        self.tracked_channels.insert(
                            (track_entity, track_channel),
                            TrackedWebChannel {
                                entity: track_entity,
                                channel: track_channel,
                                is_static,
                                path: path.clone(),
                                loop_start_sec,
                                loop_end_sec,
                                origin: start.origin,
                                base_volume: start.volume,
                                attenuation: start.attenuation,
                                pitch: start.pitch,
                                last_gain: gain,
                                last_pan: pan,
                                last_occluded: occluded,
                                started: self.audio_unlocked,
                            },
                        );
                    }
                    if self.audio_unlocked {
                        self.queued_audio.push(WebAudioEvent::Play3d {
                            path,
                            volume: vol,
                            pitch: start.pitch,
                            attenuation: start.attenuation,
                            pos,
                            listener,
                            right,
                            occluded,
                            entity: track_entity,
                            channel: track_channel,
                            is_static,
                            loop_start_sec,
                            loop_end_sec,
                            delay_sec: 0.0,
                        });
                    }
                }
            }
            SoundCommand::Stop { entity, channel } => {
                self.stop_tracked_channel(entity, channel);
            }
            SoundCommand::Fade { .. }
            | SoundCommand::RoomType(_)
            | SoundCommand::CdTrack { .. } => {}
        }
    }

    fn resolve_sound_name(&self, start: &cs_clientcore::SoundStart) -> Option<String> {
        if let Some(name) = &start.name {
            return Some(name.clone());
        }
        let precache = match &self.session {
            SessionMode::Idle => return None,
            SessionMode::Local { game, .. } => game.connection().precache(),
            SessionMode::Remote { conn, .. } => conn.precache(),
        };
        precache.sounds.get(&start.index).map(|e| e.name.clone())
    }

    /// Renders ALL CS 1.6 HUD overlays & VGUI2 screens (Main Menu, Console with live autocomplete,
    /// Options all 7 tabs, Buy/Team/Class, MOTD, Spectator + Overview, Scoreboard, CommandMenu,
    /// Chat, PlayerList, DemoPlayer, New Game, ServerBrowser, Telemetry) into `ctx`.
    pub fn draw_ui(&mut self, ctx: &egui::Context, r: &WebUiRenderCtx<'_>) {
        let mut pending_actions: Vec<EngineAction> = Vec::new();
        let mut should_resume = false;
        let mut sent_chat: Option<(bool, String)> = None;
        let mut motd_close = false;
        let mut vgui_cmd_out: Option<String> = None;
        let mut vgui_closed = false;
        let mut cmdmenu_exec: Option<String> = None;
        let mut cancel_loading = false;

        let in_game = self.is_in_game();
        let paused = self.any_modal_open();
        let sess_now = self.session_time();
        let map_name = self.loaded_map.clone().unwrap_or_default();
        if !map_name.is_empty()
            && self.overview_map_name != map_name
            && let Some(vfs) = &self.vfs
        {
            self.overview_map_name = map_name.clone();
            self.overview_tex = OverviewMapTex::load(ctx, vfs, &map_name);
        }

        let (names, owned, local_ping_ms) = match &self.session {
            SessionMode::Idle => (BTreeMap::new(), HashSet::new(), 0u16),
            SessionMode::Local { game, .. } => (
                extract_names(game.connection().userinfos()),
                owned_set(game.connection().client_data().map_or(0, |d| d.weapons)),
                game.connection()
                    .net_graph()
                    .ping_ms()
                    .round()
                    .clamp(0.0, 999.0) as u16,
            ),
            SessionMode::Remote { conn, .. } => (
                extract_names(conn.userinfos()),
                owned_set(conn.client_data().map_or(0, |d| d.weapons)),
                conn.net_graph().ping_ms().round().clamp(0.0, 999.0) as u16,
            ),
        };
        let local_slot = self.local_slot();

        if let Some(fv) = r.view {
            let scoped = fv.fov.is_finite() && fv.fov > 0.0 && fv.fov <= 40.0;
            let alive = fv.alive;
            let observer_mode = fv.observer_mode;
            let show_scores = self.input.actions.contains("showscores") || self.scoreboard_toggled;
            let (
                hud_health,
                hud_hidden,
                hud_timer_vis,
                hud_nvg,
                hud_money,
                active_vgui_menu,
                hostname,
                round_secs_left,
                spec_hp,
                local_team_owned,
                local_is_ct,
                local_has_team,
                styled_menu_now,
                fallback_vgui_lines,
                score_rows,
                ct_score,
                t_score,
                sb_health,
                sb_money,
                motd_raw,
            ) = self
                .with_hud(|h| {
                    let active_vgui = h
                        .vgui_menu
                        .as_ref()
                        .filter(|v| !v.multipart && v.keys != 0)
                        .cloned();
                    let styled_menu = h
                        .menu
                        .as_ref()
                        .filter(|m| !m.multipart && m.keys != 0 && !m.text.is_empty())
                        .map(|m| {
                            menu_styled_lines_with_titles(
                                &m.text,
                                self.loc.as_ref(),
                                Some(&self.titles),
                            )
                        });
                    let use_vgui = self.cvars.get_bool("_vgui_menus");
                    let fallback_lines = if !use_vgui && styled_menu.is_none() {
                        active_vgui.as_ref().map(vgui_menu_fallback_lines)
                    } else {
                        None
                    };
                    let l_team = local_slot
                        .and_then(|s0| h.players.get(&(s0 + 1)))
                        .map(|p| p.team.clone());
                    let is_ct = l_team.as_deref() == Some("CT");
                    let has_team = l_team
                        .as_deref()
                        .is_some_and(|t| !t.is_empty() && !t.eq_ignore_ascii_case("UNASSIGNED"));
                    let (rows, ct_s, t_s, hp, acct) = if show_scores {
                        let (rows, ct_s, t_s) =
                            build_score_rows(h, &names, local_slot, local_ping_ms);
                        let mut hp = h.player_health.clone();
                        let mut acct = h.player_money.clone();
                        if let Some(s0) = local_slot {
                            let pid1 = s0.saturating_add(1);
                            hp.entry(pid1).or_insert_with(|| i32::from(h.health));
                            acct.entry(pid1).or_insert(h.money);
                        }
                        (rows, ct_s, t_s, hp, acct)
                    } else {
                        (
                            Vec::new(),
                            h.team_scores.get("CT").copied().unwrap_or(0),
                            h.team_scores.get("TERRORIST").copied().unwrap_or(0),
                            BTreeMap::new(),
                            BTreeMap::new(),
                        )
                    };
                    let motd = self.motd_ui.open.then(|| h.motd.clone());
                    let hostname = if show_scores || self.motd_ui.open {
                        h.server_name.clone()
                    } else {
                        String::new()
                    };
                    (
                        i32::from(h.health),
                        h.hidden,
                        h.timer_visible,
                        h.night_vision,
                        h.money,
                        active_vgui,
                        hostname,
                        h.round_seconds_left(sess_now).max(0.0) as u32,
                        h.spec_health,
                        l_team,
                        is_ct,
                        has_team,
                        styled_menu,
                        fallback_lines,
                        rows,
                        ct_s,
                        t_s,
                        hp,
                        acct,
                        motd,
                    )
                })
                .unwrap_or_else(|| {
                    (
                        100,
                        0,
                        false,
                        false,
                        0,
                        None,
                        String::new(),
                        0,
                        None,
                        None,
                        true,
                        false,
                        None,
                        None,
                        Vec::new(),
                        0,
                        0,
                        BTreeMap::new(),
                        BTreeMap::new(),
                        None,
                    )
                });

            let hud_vis = compute_hud_visibility(alive, hud_health, hud_hidden, hud_timer_vis);
            let (wid, wflags, on_ground, ducking, ch_spd, clip) = self.local_crosshair_state();
            let allow_crosshair = hud_vis.crosshair
                || (!alive
                    && observer_mode == 4
                    && self.cvars.get_bool("cl_observercrosshair")
                    && (hud_hidden & (1 << 6)) == 0);
            if !paused && allow_crosshair && !scoped && should_draw_dynamic_crosshair(fv.fov, wid) {
                if wid != self.crosshair_last_weapon {
                    self.crosshair_shots_fired = 0;
                    self.crosshair_last_weapon = wid;
                    self.crosshair_last_clip = clip;
                    self.crosshair_last_shot_time = sess_now;
                } else if clip >= 0 {
                    if clip < self.crosshair_last_clip {
                        self.crosshair_shots_fired += self.crosshair_last_clip - clip;
                        self.crosshair_last_shot_time = sess_now;
                        if self.crosshair_shots_fired > 600 {
                            self.crosshair_shots_fired = 1;
                        }
                    } else if clip > self.crosshair_last_clip {
                        self.crosshair_shots_fired = 0;
                    }
                    self.crosshair_last_clip = clip;
                }
                let firing = self.input.actions.contains("attack");
                if !firing
                    && self.crosshair_shots_fired > 0
                    && sess_now - self.crosshair_last_shot_time > 0.22
                {
                    self.crosshair_shots_fired = 0;
                }
                let ch_inputs = CrosshairInputs {
                    weapon_id: wid,
                    weapon_flags: wflags,
                    on_ground,
                    ducking,
                    speed_2d: ch_spd,
                    shots_fired: self.crosshair_shots_fired,
                    night_vision: hud_nvg,
                    dynamic: self.cvars.get_bool("cl_dynamiccrosshair"),
                    hide_hud: hud_hidden,
                };
                draw_crosshair_vgui_dt(
                    ctx,
                    &self.cvars,
                    &mut self.crosshair_state,
                    &ch_inputs,
                    self.last_dt,
                );
            }

            let deaths: Vec<DeathNotice> = self.hud_deaths.iter().map(|(d, _)| d.clone()).collect();
            let death_times: Vec<f64> = self.hud_deaths.iter().map(|(_, t)| *t).collect();
            let chat_entries: Vec<HudChatEntry> =
                self.hud_chat.iter().map(|(c, _)| c.clone()).collect();
            let chat_times: Vec<f64> = self.hud_chat.iter().map(|(_, t)| *t).collect();
            let chat: Vec<String> = chat_entries.iter().map(|c| c.text.clone()).collect();
            let notify: Vec<String> = self.hud_notify.iter().map(|(n, _)| n.clone()).collect();
            let center = self.hud_center.as_ref().map(|(c, _)| c.as_str());

            // Draw HUD + overview map using shared `VguiRuntime` (`VguiFontAtlas`),
            // borrowing `&HudState` disjointly from `self.session` without cloning `HudState`.
            if let Some(h) = session_hud(&self.session) {
                let hv = HudView {
                    hud: h,
                    now: sess_now,
                    time_sec: self.time_sec,
                    names: &names,
                    owned: &owned,
                    feed: &deaths,
                    chat: &chat,
                    notify: &notify,
                    center,
                    weapon_switch_timer: 0.0,
                    alive,
                    scoped,
                    eye: fv.eye,
                    yaw_deg: self.camera.yaw_deg,
                    underwater_tint: fv.underwater_tint,
                };
                let mut extras = HudExtrasContext {
                    titles: Some(&self.titles),
                    loc: self.loc.as_ref(),
                    overview: self.overview_tex.as_ref(),
                    buckets: Some(&self.weapon_buckets),
                    anim: Some(&self.hud_anim),
                    chat_entries: Some(&chat_entries),
                    death_times: Some(&death_times),
                    chat_times: Some(&chat_times),
                    chat_input_open: self.chat_ui.open,
                    pickup_history: &self.hud_pickups,
                    observer_mode,
                    local_team: local_team_owned.as_deref(),
                    ..Default::default()
                };
                extras.apply_cvars(&self.cvars);
                draw_cs16_hud_with_runtime(
                    ctx,
                    r.hud_sprites,
                    &hv,
                    &extras,
                    &mut self.vgui_rt,
                    self.vfs.as_ref(),
                );
                // `SCR_DrawPause`: the plaque of a paused server (`cl.paused`).
                let server_paused = match &self.session {
                    SessionMode::Idle => false,
                    SessionMode::Local { game, .. } => game.connection().server_paused(),
                    SessionMode::Remote { conn, .. } => conn.server_paused(),
                };
                if server_paused {
                    let plaque = self.paused_plaque.get_or_insert_with(|| {
                        self.vfs
                            .as_ref()
                            .and_then(|vfs| PausedPlaque::load(ctx, vfs))
                    });
                    if let Some(plaque) = plaque {
                        let painter = ctx.layer_painter(egui::LayerId::new(
                            egui::Order::Foreground,
                            egui::Id::unique("cs16_paused_plaque"),
                        ));
                        plaque.paint(&painter, ctx.content_rect());
                    }
                }
                if !alive
                    && matches!(
                        self.spectator_ui.mode,
                        SpectatorMode::MapOverviewFree | SpectatorMode::MapOverviewChase
                    )
                    && let Some(ov) = &self.overview_tex
                {
                    let screen = ctx.content_rect();
                    let ov_rect = screen.shrink2(egui::vec2(32.0, 72.0));
                    let ov_painter = ctx.layer_painter(egui::LayerId::new(
                        egui::Order::Background,
                        egui::Id::unique("cs16_spectator_overview"),
                    ));
                    draw_overview_map(
                        &ov_painter,
                        ov_rect,
                        screen.width() / screen.height().max(1.0),
                        ov,
                        h,
                        fv.eye,
                        self.camera.yaw_deg,
                        self.cvars.get_bool("spec_drawcone"),
                        self.cvars.get_bool("spec_drawnames"),
                        &names,
                    );
                }
                // Spectator picture-in-picture inset (`spec_pip`), retail `V_CalcSpectatorRefdef`
                // second pass: overview map inset over 3D main views, or 3D scene texture over
                // overview main views (1-to-1 parity with desktop `cs-client`).
                let screen = ctx.content_rect();
                if let Some(pip) = self.plan_spectator_inset(fv, screen.width(), screen.height()) {
                    let [l, t, w, hgt] = pip.rect;
                    let pip_rect = egui::Rect::from_min_size(
                        screen.min + egui::vec2(l as f32, t as f32),
                        egui::vec2(w as f32, hgt as f32),
                    );
                    let pip_painter = ctx.layer_painter(egui::LayerId::new(
                        egui::Order::Middle,
                        egui::Id::unique("cs16_spectator_pip"),
                    ));
                    if pip.plan.renders_scene {
                        if let Some(tex) = self.inset_texture_id {
                            pip_painter.image(
                                tex,
                                pip_rect,
                                egui::Rect::from_min_max(
                                    egui::Pos2::ZERO,
                                    egui::Pos2::new(1.0, 1.0),
                                ),
                                egui::Color32::WHITE,
                            );
                            pip_painter.rect_stroke(
                                pip_rect,
                                0.0,
                                egui::Stroke::new(1.0, egui::Color32::from_gray(200)),
                                egui::StrokeKind::Outside,
                            );
                        }
                    } else if let Some(ov) = &self.overview_tex {
                        let centre = match pip.plan.camera {
                            cs_client::spectator_inset::InsetCamera::MapChase { follow: true } => {
                                fv.entity_positions
                                    .get(usize::from(fv.observed_target))
                                    .copied()
                                    .flatten()
                                    .unwrap_or(fv.eye)
                            }
                            _ => fv.eye,
                        };
                        draw_overview_map(
                            &pip_painter,
                            pip_rect,
                            screen.width() / screen.height().max(1.0),
                            ov,
                            h,
                            centre,
                            self.camera.yaw_deg,
                            self.cvars.get_bool("spec_drawcone"),
                            false,
                            &names,
                        );
                        pip_painter.rect_stroke(
                            pip_rect,
                            0.0,
                            egui::Stroke::new(1.0, egui::Color32::from_gray(200)),
                            egui::StrokeKind::Outside,
                        );
                    }
                }
            }

            let speakers = self.voice.active_speakers(sess_now);
            let local_talking = self.voice.is_local_transmitting(sess_now);
            if local_talking || !speakers.is_empty() {
                let voice_teams: BTreeMap<u8, String> = self
                    .with_hud(|h| {
                        h.players
                            .iter()
                            .map(|(&slot, p)| (slot, p.team.clone()))
                            .collect()
                    })
                    .unwrap_or_default();
                let voice_pl_tex =
                    self.vgui_rt
                        .ensure_texture(ctx, self.vfs.as_ref(), "gfx/vgui/icntlk_pl.tga");
                let voice_spk_tex = self
                    .vgui_rt
                    .ensure_texture(ctx, self.vfs.as_ref(), "gfx/vgui/speaker4.tga")
                    .or_else(|| {
                        self.vgui_rt.ensure_texture(
                            ctx,
                            self.vfs.as_ref(),
                            "gfx/vgui/icntlk_sv.tga",
                        )
                    });
                let voice_hud_font_h = r
                    .hud_sprites
                    .and_then(|sp| sp.font_height_for_width(ctx.content_rect().width()));
                draw_voice_speakers_retail(
                    ctx,
                    &names,
                    &voice_teams,
                    &speakers,
                    local_talking,
                    voice_pl_tex.as_ref(),
                    voice_spk_tex.as_ref(),
                    voice_hud_font_h,
                    Some(&mut self.vgui_rt),
                    self.vfs.as_ref(),
                );
            }
            draw_mod_hud(ctx, &self.last_mod_hud);

            if let Some(styled) = &styled_menu_now {
                let scale = (ctx.content_rect().height() / 768.0).clamp(0.85, 1.45);
                draw_styled_text_menu_vgui(
                    ctx,
                    &mut self.vgui_rt,
                    self.vfs.as_ref(),
                    styled,
                    scale,
                );
            } else if let Some(lines) = &fallback_vgui_lines {
                let scale = (ctx.content_rect().height() / 768.0).clamp(0.85, 1.45);
                draw_text_menu_vgui(ctx, &mut self.vgui_rt, self.vfs.as_ref(), lines, scale);
            }

            let modal_menu_open = self.motd_ui.open
                || self.buy_team_class_ui.active_res.is_some()
                || styled_menu_now.is_some()
                || fallback_vgui_lines.is_some();
            if observer_mode != 0 {
                self.spectator_ui.mode = SpectatorMode::from_i32(observer_mode);
            }
            let show_spec_gui = !alive && observer_mode != 0;
            let show_spec_bars = self.cvars.get_bool("spec_hud_bars") && show_spec_gui;
            if in_game && !modal_menu_open && (show_spec_gui || show_spec_bars) {
                let spec_players: Vec<(u8, String)> =
                    names.iter().map(|(&k, v)| (k + 1, v.clone())).collect();
                let sidebar_players: Vec<SpecSidebarPlayer> = if show_spec_bars {
                    session_hud(&self.session)
                        .map(|h| {
                            collect_spec_sidebar_players(
                                h,
                                &names,
                                &fv.player_weapons,
                                fv.observed_target,
                            )
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let spec_ctx = SpectatorRenderCtx {
                    vfs: self.vfs.as_ref(),
                    loc: self.loc.as_ref(),
                    titles: Some(&self.titles),
                    map_name: self.loaded_map.as_deref().unwrap_or(""),
                    ct_score,
                    t_score,
                    round_timer_secs: round_secs_left,
                    players: &spec_players,
                    spec_health: spec_hp,
                    sidebar_players: &sidebar_players,
                    hud_sprites: r.hud_sprites,
                    suppress_letterbox: !show_spec_gui,
                };
                let spec_actions =
                    self.spectator_ui
                        .show(ctx, &mut self.vgui_rt, &mut self.cvars, &spec_ctx);
                pending_actions.extend(spec_actions);
            }

            // Telemetry overlays (`cl_showfps`, `developer`, `cl_showpos`, `r_speeds`, `cl_showspeed`, `cl_showkeys`, `cl_ljstats`, `net_graph`).
            draw_top_left_console_overlays(
                ctx,
                &self.cvars,
                self.fps_smooth,
                &self.console_notify_lines,
                f64::from(self.time_sec),
                self.console_ui.open,
            );
            let local_speed = self.local_speed();
            let telemetry = FrameTelemetry {
                fps: self.fps_smooth,
                frame_ms: self.frame_ms_smooth,
                map_name: &map_name,
                pos: self.camera.position.to_array(),
                yaw_deg: self.camera.yaw_deg,
                pitch_deg: self.camera.pitch_deg,
                speed: local_speed,
                draw_calls: self.last_render_stats.draw_calls,
                triangles: self.last_render_stats.triangles,
            };
            draw_showpos(ctx, &self.cvars, &telemetry);
            draw_r_speeds(ctx, &self.cvars, &telemetry);
            if in_game {
                draw_showspeed(ctx, &self.cvars, local_speed);
                let keys_disp = KeyDisplayState {
                    forward: self.input.actions.contains("forward"),
                    back: self.input.actions.contains("back"),
                    left: self.input.actions.contains("moveleft"),
                    right: self.input.actions.contains("moveright"),
                    jump: self.input.actions.contains("jump")
                        || self.input.impulse_actions.contains("jump"),
                    duck: self.input.actions.contains("duck")
                        || self.input.impulse_actions.contains("duck"),
                };
                draw_showkeys(ctx, &self.cvars, &keys_disp);
                self.step_ljstats_overlay(ctx, &keys_disp);
            }
            let graph_held = self.input.actions.contains("graph");
            match &self.session {
                SessionMode::Local { game, .. } => {
                    draw_net_graph_with_telemetry_held(
                        ctx,
                        &self.cvars,
                        &telemetry,
                        Some(game.connection().net_graph()),
                        r.vgui_palette,
                        graph_held,
                    );
                }
                SessionMode::Remote { conn, .. } => {
                    draw_net_graph_with_telemetry_held(
                        ctx,
                        &self.cvars,
                        &telemetry,
                        Some(conn.net_graph()),
                        r.vgui_palette,
                        graph_held,
                    );
                }
                SessionMode::Idle => {
                    draw_net_graph_with_telemetry_held(
                        ctx,
                        &self.cvars,
                        &telemetry,
                        None,
                        r.vgui_palette,
                        graph_held,
                    );
                }
            }

            if show_scores {
                let sb_ctx = ScoreboardRenderCtx {
                    vfs: self.vfs.as_ref(),
                    loc: self.loc.as_ref(),
                    hostname: &hostname,
                    map_name: self.loaded_map.as_deref().unwrap_or(""),
                    ct_score,
                    t_score,
                    players: &score_rows,
                    local_slot,
                    short_headers: self.cvars.get_bool("scoreboard_shortheaders"),
                    show_health: self.cvars.get_bool("scoreboard_showhealth"),
                    show_money: self.cvars.get_bool("scoreboard_showmoney"),
                    player_health: Some(&sb_health),
                    player_money: Some(&sb_money),
                    fallback_palette: r.client_palette,
                };
                show_scoreboard_vgui(ctx, &mut self.vgui_rt, &sb_ctx);
            }

            if self.chat_ui.open {
                let mut con_ext = HudExtrasContext::default();
                con_ext.apply_cvars(&self.cvars);
                sent_chat =
                    self.chat_ui
                        .show(ctx, &mut self.vgui_rt, self.vfs.as_ref(), con_ext.con_color);
            }

            if let Some(raw_motd) = &motd_raw {
                let motd_ctx = MotdRenderCtx {
                    vfs: self.vfs.as_ref(),
                    loc: self.loc.as_ref(),
                    hostname: &hostname,
                    raw_motd,
                };
                if self.motd_ui.show(ctx, &mut self.vgui_rt, &motd_ctx) {
                    motd_close = true;
                }
            }

            if !self.motd_ui.open && !motd_close && self.buy_team_class_ui.is_open() {
                let can_cancel = if let Some(ref vm) = active_vgui_menu {
                    (vm.keys & (1u16 << 9)) != 0
                } else {
                    let res = self
                        .buy_team_class_ui
                        .active_res
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if res.contains("teammenu") {
                        local_has_team
                    } else if res.contains("classmenu") {
                        alive
                    } else {
                        true
                    }
                };
                let buy_ctx = BuyMenuRenderCtx {
                    vfs: self.vfs.as_ref(),
                    loc: self.loc.as_ref(),
                    map_name: self.loaded_map.as_deref().unwrap_or(""),
                    is_ct: local_is_ct,
                    allowed_keys: active_vgui_menu.as_ref().map_or(0, |v| v.keys),
                    can_cancel,
                    money: hud_money,
                };
                let was_open = self.buy_team_class_ui.is_open();
                vgui_cmd_out = self
                    .buy_team_class_ui
                    .show(ctx, &mut self.vgui_rt, &buy_ctx);
                if was_open && !self.buy_team_class_ui.is_open() {
                    vgui_closed = true;
                }
            }

            cmdmenu_exec = self.command_menu_ui.show_with_cvars(
                ctx,
                &mut self.vgui_rt,
                self.vfs.as_ref(),
                self.loc.as_ref(),
                &map_name,
                Some(&self.cvars),
            );
            if self.command_menu_ui.take_pending_briefing() {
                self.motd_ui.open = true;
            }
        }

        // Main Menu (`game_menu.tga` + `CS_logo.tga` + `New Game` with Bots tab + `ServerBrowser`).
        let session_active = self.is_session_active();
        let menu_cmds = self.menu_ui.show(
            ctx,
            &mut self.vgui_rt,
            &mut self.cvars,
            &MainMenuRenderCtx {
                vfs: self.vfs.as_ref(),
                loc: self.loc.as_ref(),
                available_maps: &self.available_maps,
                in_game: session_active,
                bg_texture: r.bg_texture,
                steam_icon: r.steam_icon,
                palette: r.vgui_palette,
            },
        );
        pending_actions.extend(menu_cmds.actions);
        if menu_cmds.open_options {
            self.options_ui.open = true;
        }
        if menu_cmds.open_player_list {
            self.player_list_ui.open = true;
        }
        if menu_cmds.open_demo_player {
            self.demo_player_ui.open = true;
        }
        if menu_cmds.resume_game {
            should_resume = true;
        }

        // Options Dialog (all 7 tabs: Multiplayer, Audio, Video, Aim, Keyboard, Voice, Content).
        if self.options_ui.open {
            self.options_ui.set_gpu_info(r.gpu_adapter, r.gpu_backend);
            self.options_ui
                .set_rtx_capability(r.rtx_supported, r.rtx_unavailable_reason);
        }
        self.options_ui.show(
            ctx,
            &mut self.vgui_rt,
            &mut self.cvars,
            &OptionsRenderCtx {
                vfs: self.vfs.as_ref(),
                loc: self.loc.as_ref(),
                palette: r.vgui_palette,
                steam_icon: r.steam_icon,
            },
        );

        // VGUI2 Dialogs: Loading, PlayerList, DemoPlayer, Password, DisconnectError, ModApproval.
        let dlg_ctx = DialogRenderCtx {
            vfs: self.vfs.as_ref(),
            loc: self.loc.as_ref(),
            palette: r.vgui_palette,
            steam_icon: r.steam_icon,
        };
        if self.loading_ui.show(ctx, &mut self.vgui_rt, &dlg_ctx) {
            cancel_loading = true;
        }
        let vban_cmd =
            self.player_list_ui
                .show(ctx, &mut self.vgui_rt, &names, local_slot, &dlg_ctx);
        let demo_actions = self.demo_player_ui.show(ctx, &mut self.vgui_rt, &dlg_ctx);
        let pw_submit = self.password_ui.show(ctx, &mut self.vgui_rt, &dlg_ctx);
        self.disconnect_err_ui
            .show(ctx, &mut self.vgui_rt, &dlg_ctx);

        let pending_mod_approvals = self.mod_transfer.pending_approvals();
        let mod_decisions = draw_mod_approval_prompt(ctx, &pending_mod_approvals);

        // Developer Console (`~` / `Ё`) with live `m_pCompletionList` autocomplete dropdown & Tab cycling!
        pending_actions.extend(self.console_ui.show(
            ctx,
            &mut self.vgui_rt,
            &mut self.cvars,
            &ConsoleRenderCtx {
                vfs: self.vfs.as_ref(),
                loc: self.loc.as_ref(),
                available_maps: &self.available_maps,
                palette: r.vgui_palette,
                steam_icon: r.steam_icon,
            },
        ));

        // Drain VGUI2 rollover/click UI sounds into WebAudio!
        for ui_snd in self.vgui_rt.take_ui_sounds() {
            self.play_ui_sound(ui_snd.vfs_path());
        }

        // Post-UI action application.
        for (mod_id, allow) in mod_decisions {
            if allow {
                self.mod_transfer.approve(&mod_id);
            } else {
                self.mod_transfer.deny(&mod_id);
            }
        }
        for cmd in self.mod_transfer.take_outgoing_commands() {
            self.send_stringcmd(&cmd);
        }
        if let Some((team_only, text)) = sent_chat {
            let cmd = if team_only { "say_team" } else { "say" };
            self.send_stringcmd(&format!("{cmd} \"{}\"", quote_chat(&text)));
        }
        if motd_close {
            self.motd_ui.open = false;
        }
        if let Some(cmd) = vgui_cmd_out {
            self.send_stringcmd(&cmd);
            self.clear_vgui_menu();
        } else if vgui_closed {
            self.clear_vgui_menu();
        }
        if let Some(cmd) = cmdmenu_exec {
            pending_actions.extend(self.cvars.execute_script(&cmd));
        }
        if let Some(vban) = vban_cmd {
            self.send_stringcmd(&vban);
        }
        self.apply_demo_ui_actions(demo_actions);
        if let Some(addr) = self.menu_ui.server_browser.take_password_request() {
            self.password_ui.target_addr = addr;
            self.password_ui.password.clear();
            self.password_ui.open = true;
        }
        self.menu_ui.server_browser.modal_open = self.password_ui.open;
        if let Some((addr, pw)) = pw_submit {
            self.cvars.set("password", &pw);
            self.pending_remote_connect = Some(addr);
        }
        if cancel_loading {
            self.disconnect();
        }
        if should_resume {
            self.menu_ui.visible = false;
            self.options_ui.open = false;
            self.console_ui.open = false;
            self.chat_ui.open = false;
        }
        if self.options_ui.hd_models_changed {
            self.options_ui.hd_models_changed = false;
            let enabled = self.cvars.get_bool("cl_hd_models");
            if let Some(vfs) = &mut self.vfs {
                vfs.set_hd_models(enabled);
                self.available_maps = vfs.list_maps();
                self.hd_models_dirty = true;
            }
        }
        let _ = self.options_ui.video_apply_requested.take();
        if self.options_ui.save_requested {
            self.options_ui.save_requested = false;
            self.save_config();
        }
        if !pending_actions.is_empty() {
            self.process_actions(pending_actions);
        }
        if self.cvars.is_dirty() {
            self.save_config();
        }
    }

    pub fn apply_demo_ui_actions(&mut self, actions: Vec<DemoUiAction>) {
        for act in actions {
            match act {
                DemoUiAction::Load(name) => {
                    self.demo_player_ui.load_demo(&name);
                    self.cvars.info(format!("Demo selected: {name}"));
                }
                DemoUiAction::TogglePause => {
                    self.demo_player_ui.state = match self.demo_player_ui.state {
                        DemoTransportState::Playing => DemoTransportState::Paused,
                        DemoTransportState::Paused | DemoTransportState::Stopped => {
                            DemoTransportState::Playing
                        }
                    };
                }
                DemoUiAction::Stop => {
                    self.demo_player_ui.state = DemoTransportState::Stopped;
                    self.demo_player_ui.current_secs = 0.0;
                    self.demo_player_ui.tick = 0;
                }
                DemoUiAction::SetSpeed(s) => {
                    self.demo_player_ui.speed = s.clamp(0.1, 4.0);
                }
                DemoUiAction::Seek(secs) => {
                    let max_dur = self.demo_player_ui.duration_secs.max(0.0);
                    let target = if max_dur > 0.0 {
                        secs.clamp(0.0, max_dur)
                    } else {
                        secs.max(0.0)
                    };
                    self.demo_player_ui.current_secs = target;
                    self.demo_player_ui.tick = (target * 100.0).round().max(0.0) as u32;
                }
                DemoUiAction::StepBack => {
                    self.demo_player_ui.step_command("stepb");
                }
                DemoUiAction::StepForward => {
                    self.demo_player_ui.step_command("stepf");
                }
                DemoUiAction::JumpStart => {
                    self.demo_player_ui.current_secs = 0.0;
                    self.demo_player_ui.tick = 0;
                }
                DemoUiAction::JumpEnd => {
                    self.demo_player_ui.current_secs = self.demo_player_ui.duration_secs;
                    self.demo_player_ui.tick = self.demo_player_ui.total_ticks;
                }
            }
        }
    }

    fn step_ljstats_overlay(&mut self, ctx: &egui::Context, keys_disp: &KeyDisplayState) {
        if !self.cvars.get_bool("cl_ljstats") {
            self.lj_tracker.invalidate();
            return;
        }
        let sample = match &self.session {
            SessionMode::Idle => None,
            SessionMode::Local { game, .. } => extract_lj_sample(game.connection()),
            SessionMode::Remote { conn, .. } => extract_lj_sample(conn),
        };
        if let Some((
            origin,
            velocity,
            on_ground,
            ducking,
            waterlevel,
            gravity,
            airaccel,
            maxspeed,
        )) = sample
        {
            let min_cvar = self.cvars.get_f32("cl_ljstats_min");
            let min_distance = if min_cvar > 0.0 { min_cvar } else { 215.0 };
            let sidemove = match (keys_disp.left, keys_disp.right) {
                (true, false) => -400.0,
                (false, true) => 400.0,
                _ => 0.0,
            };
            let forwardmove = match (keys_disp.forward, keys_disp.back) {
                (true, false) => 400.0,
                (false, true) => -400.0,
                _ => 0.0,
            };
            if let Some(stats) = self.lj_tracker.observe(JumpFrameInput {
                dt: self.last_dt,
                origin,
                velocity,
                on_ground,
                ducking,
                waterlevel: i32::from(waterlevel),
                on_ladder: false,
                noclip: false,
                jump_pressed: keys_disp.jump,
                sidemove,
                forwardmove,
                gravity,
                airaccelerate: airaccel,
                maxspeed,
                is_highjump_edge: false,
                min_distance,
            }) {
                self.cvars.info(stats.format_summary());
                self.last_ljstats = Some((f64::from(self.time_sec), stats));
            }
        }
        let active_stats = self
            .last_ljstats
            .as_ref()
            .filter(|(t, _)| f64::from(self.time_sec) - *t <= 5.0)
            .map(|(_, s)| s);
        draw_ljstats(ctx, &self.cvars, active_stats);
    }

    /// Backwards-compatible wrapper rendering HUD & VGUI2 UI into `ctx`.
    pub fn draw_hud_ui(
        &mut self,
        ctx: &egui::Context,
        hud_sprites: Option<&HudSprites>,
        client_palette: ClientPalette,
        vgui_palette: VguiPalette,
        view: Option<&FrameView>,
    ) {
        let render_ctx = WebUiRenderCtx {
            hud_sprites,
            bg_texture: None,
            steam_icon: None,
            client_palette,
            vgui_palette,
            view,
            gpu_adapter: "WebGPU/WebGL2",
            gpu_backend: "Web",
            rtx_supported: false,
            rtx_unavailable_reason: None,
        };
        self.draw_ui(ctx, &render_ctx);
    }
}

#[allow(clippy::type_complexity)]
fn extract_crosshair_state<T: cs_transport::PacketTransport>(
    c: &Connection<T>,
) -> (u8, u32, bool, bool, f32, i32) {
    let p = c.predictor().prediction();
    let cur_hud = c.fx().hud.current_weapon;
    let wid = if p.predicted && p.weapon.weapon_id > 0 {
        p.weapon.weapon_id as u8
    } else {
        cur_hud.map_or(0, |w| w.weapon_id)
    };
    let wstate = p
        .weapon
        .weapons
        .get(&wid)
        .map_or(0, |w| w.m_i_weapon_state as u32);
    let clip = p
        .weapon
        .weapons
        .get(&wid)
        .map(|w| w.m_i_clip)
        .or_else(|| cur_hud.map(|w| i32::from(w.clip)))
        .unwrap_or(-1);
    let cd = c.client_data();
    let on_ground = p.onground >= 0 || cd.is_some_and(|d| (d.flags & 0x200) != 0);
    let ducking = (p.flags & 0x4000) != 0 || cd.is_some_and(|d| (d.flags & 0x4000) != 0);
    let spd = if p.predicted {
        Vec3::new(p.simvel.x, p.simvel.y, 0.0).length()
    } else {
        cd.map_or(0.0, |d| Vec3::new(d.velocity.x, d.velocity.y, 0.0).length())
    };
    (wid, wstate, on_ground, ducking, spd, clip)
}

#[allow(clippy::type_complexity)]
fn extract_lj_sample<T: cs_transport::PacketTransport>(
    c: &Connection<T>,
) -> Option<(Vec3, Vec3, bool, bool, u8, f32, f32, f32)> {
    let p = c.predictor().prediction();
    if !p.predicted {
        return None;
    }
    let cd = c.client_data();
    let (gravity, airaccel) = c
        .movevars()
        .map_or((800.0, 10.0), |mv| (mv.gravity, mv.airaccelerate));
    let maxspeed = cd.map_or(250.0, |d| if d.maxspeed > 1.0 { d.maxspeed } else { 250.0 });
    let on_ground = p.onground >= 0 || cd.is_some_and(|d| (d.flags & 0x200) != 0);
    let ducking = (p.flags & 0x4000) != 0 || cd.is_some_and(|d| (d.flags & 0x4000) != 0);
    Some((
        p.simorg,
        p.simvel,
        on_ground,
        ducking,
        p.waterlevel.clamp(0, 3) as u8,
        gravity,
        airaccel,
        maxspeed,
    ))
}

fn session_hud(session: &SessionMode) -> Option<&HudState> {
    match session {
        SessionMode::Idle => None,
        SessionMode::Local { game, .. } => Some(&game.connection().fx().hud),
        SessionMode::Remote { conn, .. } => Some(&conn.fx().hud),
    }
}

fn build_score_rows(
    hud: &HudState,
    names: &BTreeMap<u8, String>,
    local_slot: Option<u8>,
    local_ping_ms: u16,
) -> (Vec<ScoreRow>, i16, i16) {
    let local = local_slot.and_then(|s| hud.players.get(&s.saturating_add(1)));
    let (see_bomb, see_vip_kit) = cs_client::ui::scoreboard::score_status_visibility(
        local.map(|p| p.team.as_str()),
        local.is_some_and(|p| p.attrib & 1 != 0),
    );
    let rows = hud
        .players
        .iter()
        .filter(|(slot, p)| {
            matches!(
                p.team.as_str(),
                "CT" | "TERRORIST" | "SPECTATOR" | "UNASSIGNED"
            ) || slot
                .checked_sub(1)
                .is_some_and(|s0| names.contains_key(&s0))
        })
        .filter_map(|(slot, p)| {
            let slot0 = slot.checked_sub(1)?;
            // `svc_pings` ping when the server sent one, else the measured local round trip.
            let ping = if p.ping > 0 {
                p.ping
            } else if local_slot == Some(slot0) {
                local_ping_ms
            } else {
                0
            };
            Some(ScoreRow {
                slot: slot0,
                name: names
                    .get(&slot0)
                    .cloned()
                    .unwrap_or_else(|| format!("player {slot}")),
                frags: p.frags,
                deaths: p.deaths,
                ping,
                team: p.team.clone(),
                dead: p.attrib & 1 != 0,
                bomb: p.attrib & 2 != 0 && see_bomb,
                vip: p.attrib & 4 != 0 && see_vip_kit,
                defuser: p.attrib & 8 != 0 && see_vip_kit,
                bot: false,
            })
        })
        .collect();
    (
        rows,
        hud.team_scores.get("CT").copied().unwrap_or(0),
        hud.team_scores.get("TERRORIST").copied().unwrap_or(0),
    )
}

fn vgui_menu_fallback_lines(menu: &VguiMenuState) -> Vec<String> {
    match menu.menu_id {
        2 => vec![
            "Select Team".into(),
            String::new(),
            "1. Terrorist Force".into(),
            "2. Counter-Terrorist Force".into(),
            String::new(),
            "5. Auto-Assign".into(),
            "6. Spectator".into(),
        ],
        3 | 26 => vec![
            "Select Class".into(),
            String::new(),
            "1 - 4. Choose Appearance".into(),
            "5. Auto-Select".into(),
        ],
        4..=10 => vec![
            "Buy Menu".into(),
            String::new(),
            "Press 1-8 to select, 0 to exit".into(),
        ],
        id => vec![
            format!("Server Menu #{id}"),
            String::new(),
            "Press number key to select, 0 to exit".into(),
        ],
    }
}

fn vgui_menu_select_command(menu_id: u8, n: u8) -> String {
    match menu_id {
        2 => format!("jointeam {n}"),
        3 | 26 => format!("joinclass {n}"),
        _ => format!("menuselect {n}"),
    }
}

/// Parse retail `cstrike/autobuy.txt` or `cstrike/rebuy.txt` into ordered tokens.
pub fn parse_buy_script_file(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    for raw_line in text.lines() {
        let code = raw_line.split("//").next().unwrap_or("").trim();
        for tok in code.split_whitespace() {
            if !tok.is_empty() {
                tokens.push(tok.to_string());
            }
        }
    }
    tokens
}

fn quote_chat(text: &str) -> String {
    text.replace(['"', '\n', '\r'], " ")
}

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

fn parse_slot_cmd(cmd: &str) -> Option<u8> {
    match cmd {
        "slot10" => Some(0),
        _ => cmd
            .strip_prefix("slot")
            .and_then(|s| s.parse::<u8>().ok())
            .filter(|n| (1..=9).contains(n)),
    }
}

/// Canonical CS 1.6 VGUI2 hotkey command fallback when Steam `resource/UI/*.res` files are not
/// mounted (e.g., clean-room Instant Demo in the browser without Steam assets).
fn fallback_vgui_menu_command(lower_res: &str, digit: u8, is_ct: bool) -> Option<&'static str> {
    if lower_res.contains("mainbuymenu") {
        return match digit {
            1 => Some("pistols"),
            2 => Some("shotguns"),
            3 => Some("submachineguns"),
            4 => Some("rifles"),
            5 => Some("machineguns"),
            6 => Some("primammo"),
            7 => Some("secammo"),
            8 => Some("equipment"),
            _ => None,
        };
    }
    if lower_res.contains("buypistols") {
        return match digit {
            1 => Some("glock"),
            2 => Some("usp"),
            3 => Some("p228"),
            4 => Some("deagle"),
            5 => Some(if is_ct { "fiveseven" } else { "elites" }),
            _ => None,
        };
    }
    if lower_res.contains("buyshotguns") {
        return match digit {
            1 => Some("m3"),
            2 => Some("xm1014"),
            _ => None,
        };
    }
    if lower_res.contains("buysubmachineguns") {
        return match digit {
            1 => Some(if is_ct { "tmp" } else { "mac10" }),
            2 => Some("mp5"),
            3 => Some("ump45"),
            4 => Some("p90"),
            _ => None,
        };
    }
    if lower_res.contains("buyrifles") {
        return if is_ct {
            match digit {
                1 => Some("famas"),
                2 => Some("scout"),
                3 => Some("m4a1"),
                4 => Some("aug"),
                5 => Some("sg550"),
                6 => Some("awp"),
                _ => None,
            }
        } else {
            match digit {
                1 => Some("galil"),
                2 => Some("ak47"),
                3 => Some("scout"),
                4 => Some("sg552"),
                5 => Some("awp"),
                6 => Some("g3sg1"),
                _ => None,
            }
        };
    }
    if lower_res.contains("buymachineguns") {
        return match digit {
            1 => Some("m249"),
            _ => None,
        };
    }
    if lower_res.contains("buyequipment") {
        return match digit {
            1 => Some("vest"),
            2 => Some("vesthelm"),
            3 => Some("flash"),
            4 => Some("hegren"),
            5 => Some("sgren"),
            6 => Some(if is_ct { "defuser" } else { "nvgs" }),
            7 => is_ct.then_some("nvgs"),
            8 => is_ct.then_some("shield"),
            _ => None,
        };
    }
    if lower_res.contains("teammenu") {
        return match digit {
            1 => Some("jointeam 1"),
            2 => Some("jointeam 2"),
            5 => Some("jointeam 5"),
            6 => Some("jointeam 6"),
            _ => None,
        };
    }
    if lower_res.contains("classmenu") {
        return match digit {
            1 => Some("joinclass 1"),
            2 => Some("joinclass 2"),
            3 => Some("joinclass 3"),
            4 => Some("joinclass 4"),
            5 => Some("joinclass 5"),
            _ => None,
        };
    }
    None
}

fn normalize_map_name(world_model: &str) -> String {
    world_model
        .trim_start_matches("maps/")
        .trim_end_matches(".bsp")
        .to_string()
}

fn extract_names(userinfos: &BTreeMap<u8, String>) -> BTreeMap<u8, String> {
    userinfos
        .iter()
        .filter_map(|(slot, raw)| {
            InfoString::parse(raw)
                .get("name")
                .map(|n| (*slot, n.to_string()))
        })
        .collect()
}

fn owned_set(bits: u32) -> HashSet<u8> {
    (0u8..32).filter(|id| bits & (1 << id) != 0).collect()
}

fn write_json_str_array(out: &mut String, items: &[String]) {
    out.push('[');
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        out.push_str(&json_escape(item));
        out.push('"');
    }
    out.push(']');
}

#[cfg(test)]
mod tests {
    use cs_engine::{Server, ServerConfig, ServerMap};
    use cs_proto48::delta::DeltaRegistry;
    use cs_sim::pmove::MoveParams;
    use cs_sim::walk_game::WalkGame;

    use super::*;

    #[test]
    fn layered_browser_vfs_mount_and_map_discovery() {
        let mut st = WebClientState::default();
        st.mount_file("Half-Life/valve/config.cfg", b"valve_line\n".to_vec());
        st.mount_file("Half-Life/cstrike/config.cfg", b"cstrike_line\n".to_vec());
        st.mount_file("Half-Life/cstrike/maps/de_dust2.bsp", vec![30, 0, 0, 0]);
        st.finish_mount();

        assert_eq!(
            st.read_file("config.cfg").as_deref(),
            Some(b"cstrike_line\n".as_slice())
        );
        assert_eq!(st.list_maps(), vec!["de_dust2".to_string()]);
    }

    #[test]
    fn audio_events_gated_until_user_gesture() {
        let mut st = WebClientState::default();
        assert!(!st.is_audio_unlocked());
        let start = cs_clientcore::SoundStart::by_name(
            "weapons/ak47-1.wav",
            1,
            1,
            Vec3::ZERO,
            1.0,
            0.8,
            100,
        );
        st.push_sound_event(
            SoundCommand::Start(start.clone()),
            [0.0; 3],
            [0.0, 1.0, 0.0],
            Some(1),
        );
        assert!(st.take_audio_events().is_empty());

        st.unlock_audio();
        assert!(st.is_audio_unlocked());
        st.push_sound_event(
            SoundCommand::Start(start),
            [0.0; 3],
            [0.0, 1.0, 0.0],
            Some(1),
        );
        let evs = st.take_audio_events();
        assert_eq!(evs.len(), 1);
        assert!(matches!(evs[0], WebAudioEvent::Play2d { .. }));
    }

    #[test]
    fn web_audio_backend_full_event_pipeline() {
        let mut st = WebClientState::default();
        let looped_wav = cs_client::audio::encode_test_wav_pcm16(
            22_050,
            1,
            &[0i16; 2205],
            None,
            Some((100, 2000)),
        );
        st.mount_file("Half-Life/valve/sound/ambience/hum.wav", looped_wav);
        st.mount_file(
            "Half-Life/valve/sound/vox/hello.wav",
            cs_client::audio::encode_test_wav_pcm16(22_050, 1, &[500i16; 4410], None, None),
        );
        st.mount_file(
            "Half-Life/valve/sound/sentences.txt",
            b"TEST_VOX vox/hello\n".to_vec(),
        );
        st.finish_mount();
        st.unlock_audio();

        // 1. Looped 3D sound + channel pitch/vol alter + room type + soundfade
        let start = SoundStart::by_name(
            "ambience/hum.wav",
            5,
            6,
            Vec3::new(100.0, 0.0, 0.0),
            0.9,
            0.8,
            120,
        );
        st.push_sound_event(
            SoundCommand::Start(start),
            [0.0; 3],
            [0.0, 1.0, 0.0],
            Some(1),
        );
        let mut alter = SoundStart::by_name(
            "ambience/hum.wav",
            5,
            6,
            Vec3::new(120.0, 0.0, 0.0),
            0.4,
            0.8,
            90,
        );
        alter.flags = SND_FL_CHANGE_VOL;
        st.push_sound_event(
            SoundCommand::Start(alter),
            [0.0; 3],
            [0.0, 1.0, 0.0],
            Some(1),
        );
        st.push_sound_event(
            SoundCommand::RoomType(14),
            [0.0; 3],
            [0.0, 1.0, 0.0],
            Some(1),
        );
        st.push_sound_event(
            SoundCommand::Fade {
                percent: 80,
                hold_time: 1,
                fade_out: 1,
                fade_in: 1,
            },
            [0.0; 3],
            [0.0, 1.0, 0.0],
            Some(1),
        );

        // 2. Music command + VOX sentence + voice loopback PCM
        st.exec_console("mp3fadetime 0");
        st.exec_console("mp3 play Half-Life02.mp3");
        st.exec_console("spk TEST_VOX");
        st.exec_console("voice_loopback 1");
        let mic = vec![0.25f32; 960];
        st.push_voice_mic_pcm(&mic, 24_000);
        let _ = st.step(0.5);

        let evs = st.take_audio_events();
        let expected_start_sec = 100.0 / 22_050.0;
        let expected_end_sec = 2000.0 / 22_050.0;
        assert!(evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::Play3d {
                path,
                pitch: 120,
                loop_start_sec: Some(ls),
                loop_end_sec: Some(le),
                ..
            } if path == "sound/ambience/hum.wav"
                && (*ls - expected_start_sec).abs() < 1e-6
                && (*le - expected_end_sec).abs() < 1e-6
        )));
        assert!(evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::UpdateChannel {
                entity: 5,
                channel: 6,
                ..
            }
        )));
        assert!(
            evs.iter()
                .any(|e| matches!(e, WebAudioEvent::SetRoomType(14)))
        );
        assert!(evs.iter().any(|e| matches!(
            e,
            WebAudioEvent::SetRoomIr { room_type: 14, left, right, .. }
                if !left.is_empty() && left.len() == right.len()
        )));
        assert!(
            evs.iter()
                .any(|e| matches!(e, WebAudioEvent::SetFade { gain } if *gain < 0.99))
        );
        assert!(evs.iter().any(|e| matches!(e, WebAudioEvent::PlayMusic { path, .. } if path == "media/Half-Life02.mp3")));
        assert!(evs.iter().any(
            |e| matches!(e, WebAudioEvent::Play2d { path, .. } if path == "sound/vox/hello.wav")
        ));
        assert!(evs.iter().any(|e| matches!(e, WebAudioEvent::VoicePcm { speaker: 255, samples, .. } if !samples.is_empty())));
    }

    #[test]
    fn remote_channel_session_completes_protocol48_signon() {
        let mut server = Server::new(
            ServerConfig {
                max_clients: 4,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            WalkGame::new(MoveParams::default()),
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        let (mut srv_tr, srv_handle) = ChannelTransport::new_pair(PeerAddr::Web(0));

        let mut st = WebClientState::default();
        st.connect_remote().unwrap();

        let mut in_game = false;
        let mut now = 0.0;
        for _ in 0..400 {
            now += 0.01;
            for pkt in st.take_net_packets() {
                let _ = srv_handle.push_inbound(pkt);
            }
            server.frame(&mut srv_tr, now);
            for pkt in srv_handle.drain_outbound() {
                st.push_net_packet(pkt);
            }
            let _ = st.step(0.01);
            if st.conn_state() == Some(ConnState::InGame) {
                in_game = true;
                break;
            }
        }
        assert!(
            in_game,
            "web ChannelTransport client should reach ConnState::InGame"
        );
    }

    #[test]
    fn local_game_with_bots_runs_headless_on_real_assets() {
        let Ok(real_vfs) = Vfs::discover(None, VfsConfig::default()) else {
            eprintln!("SKIPPED: no game directory (set CS16_GAMEDIR)");
            return;
        };
        let mut st = WebClientState::default();
        st.set_vfs(real_vfs);
        st.start_local("de_dust2", 2)
            .expect("start local game in cs-web");
        assert_eq!(st.conn_state(), Some(ConnState::InGame));
        let out = st.step(0.01);
        assert_eq!(out.map_sync, MapSyncAction::Load("de_dust2".to_string()));
        st.mark_map_loaded("de_dust2");
        let out2 = st.step(0.01);
        assert!(out2.view.is_some());
    }

    fn p2p_test_floor_map() -> (ServerMap, Arc<BspMap>) {
        use cs_assets::bsp::{
            BspMap, BspModel, ClipNode, Entity, Leaf, LightmapAtlas, Node, Plane,
        };
        use glam::Vec3;

        const CONTENTS_EMPTY: i32 = -1;
        const CONTENTS_SOLID: i32 = -2;

        let leaf = |contents: i32| Leaf {
            contents,
            vis_offset: -1,
            mins: [0; 3],
            maxs: [0; 3],
            first_mark_surface: 0,
            num_mark_surfaces: 0,
            ambient_levels: [0; 4],
        };
        let planes = vec![
            Plane {
                normal: Vec3::Z,
                dist: 0.0,
                plane_type: 2,
            },
            Plane {
                normal: Vec3::Z,
                dist: 36.0,
                plane_type: 2,
            },
            Plane {
                normal: Vec3::Z,
                dist: 32.0,
                plane_type: 2,
            },
            Plane {
                normal: Vec3::Z,
                dist: 18.0,
                plane_type: 2,
            },
        ];
        let clipnodes = vec![
            ClipNode {
                plane: 1,
                children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
            },
            ClipNode {
                plane: 2,
                children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
            },
            ClipNode {
                plane: 3,
                children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
            },
            ClipNode {
                plane: 3,
                children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
            },
        ];
        let nodes = vec![
            Node {
                plane: 0,
                children: [-2, -1],
                mins: [0; 3],
                maxs: [0; 3],
                first_face: 0,
                num_faces: 0,
            },
            Node {
                plane: 0,
                children: [-2, -1],
                mins: [0; 3],
                maxs: [0; 3],
                first_face: 0,
                num_faces: 0,
            },
        ];
        let model = BspModel {
            mins: Vec3::new(-4096.0, -4096.0, -64.0),
            maxs: Vec3::new(4096.0, 4096.0, 4096.0),
            origin: Vec3::ZERO,
            head_nodes: [0, 0, 1, 2],
            vis_leafs: 1,
            first_face: 0,
            num_faces: 0,
        };
        let spawn = |classname: &str, x: f32, y: f32| -> Entity {
            Entity::from_pairs([
                ("classname", classname.to_string()),
                ("origin", format!("{x} {y} 48")),
            ])
        };
        let entities = vec![
            spawn("info_player_start", 0.0, 0.0),
            spawn("info_player_start", 0.0, 128.0),
            spawn("info_player_deathmatch", 256.0, 0.0),
            spawn("info_player_deathmatch", 256.0, 128.0),
        ];
        let bsp = Arc::new(BspMap {
            name: "de_p2p_test".to_string(),
            skyname: String::new(),
            entities,
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes,
            vertices_raw: Vec::new(),
            visibility: Vec::new(),
            nodes,
            texinfos: Vec::new(),
            faces: Vec::new(),
            lighting: Vec::new(),
            clipnodes,
            leafs: vec![leaf(CONTENTS_SOLID), leaf(CONTENTS_EMPTY)],
            mark_surfaces: Vec::new(),
            edges: Vec::new(),
            surf_edges: Vec::new(),
            models: vec![model],
            textures: Vec::new(),
            lightmap_atlas: LightmapAtlas {
                width: 0,
                height: 0,
                rgba: Vec::new(),
                packed_faces: 0,
            },
            render_vertices: Vec::new(),
            render_indices: Vec::new(),
            batches: Vec::new(),
        });
        let mut raw = vec![0u8; 4 + 15 * 8];
        raw[..4].copy_from_slice(&30i32.to_le_bytes());
        let map =
            ServerMap::from_bsp("de_p2p_test", &raw, Arc::clone(&bsp)).expect("valid test BSP");
        (map, bsp)
    }

    #[test]
    fn p2p_host_exchanges_signon_movement_and_shots_with_web_peer() {
        let mut host = WebClientState::default();
        assert!(host.start_p2p_host("de_dust2", 0, 4).is_err());

        let (map, bsp) = p2p_test_floor_map();
        host.start_p2p_host_with_map(map, bsp, 0, 4)
            .expect("host signs on");
        assert!(host.is_p2p_host());
        assert_eq!(host.conn_state(), Some(ConnState::InGame));

        let mut guest = WebClientState::default();
        guest.connect_remote().expect("guest remote transport");

        let mut guest_in_game = false;
        for _ in 0..400 {
            for pkt in guest.take_net_packets() {
                assert!(host.push_p2p_packet(1, pkt));
            }
            let _ = host.step(0.01);
            for (peer_id, pkt) in host.drain_p2p_packets() {
                assert_eq!(peer_id, 1);
                guest.push_net_packet(pkt);
            }
            let _ = guest.step(0.01);
            if guest.conn_state() == Some(ConnState::InGame) {
                guest_in_game = true;
                break;
            }
        }
        assert!(guest_in_game, "WebRTC/Channel guest should reach InGame");

        // Join CT on host and T on guest, then advance past round freeze.
        host.exec_console("jointeam 2");
        host.exec_console("joinclass 1");
        guest.exec_console("jointeam 1");
        guest.exec_console("joinclass 1");

        let pump_both = |host: &mut WebClientState, guest: &mut WebClientState, frames: usize| {
            for _ in 0..frames {
                for pkt in guest.take_net_packets() {
                    let _ = host.push_p2p_packet(1, pkt);
                }
                let _ = host.step(0.01);
                for (_, pkt) in host.drain_p2p_packets() {
                    guest.push_net_packet(pkt);
                }
                let _ = guest.step(0.01);
            }
        };

        pump_both(&mut host, &mut guest, 120);
        if let SessionMode::Local { game, .. } = &mut host.session {
            let _ = game.console("mp_freezetime 0");
            let _ = game.console("sv_restart 1");
        }
        pump_both(&mut host, &mut guest, 220);

        let (start_pos, start_clip) = match &guest.session {
            SessionMode::Remote { conn, .. } => (
                conn.client_data().map_or(Vec3::ZERO, |d| d.origin),
                conn.fx().hud.current_weapon.map_or(0, |w| w.clip),
            ),
            _ => panic!("guest not in Remote session"),
        };

        // Guest moves forward and fires semi-auto Glock shots; verify position & clip change.
        guest.exec_console("+forward");
        for _ in 0..3 {
            guest.exec_console("+attack");
            pump_both(&mut host, &mut guest, 15);
            guest.exec_console("-attack");
            pump_both(&mut host, &mut guest, 15);
        }
        guest.exec_console("-forward");
        pump_both(&mut host, &mut guest, 20);

        let (end_pos, end_clip) = match &guest.session {
            SessionMode::Remote { conn, .. } => {
                assert_eq!(conn.stats().parse_errors, 0);
                (
                    conn.client_data().map_or(Vec3::ZERO, |d| d.origin),
                    conn.fx().hud.current_weapon.map_or(0, |w| w.clip),
                )
            }
            _ => panic!("guest not in Remote session"),
        };
        let moved_xy = (end_pos - start_pos).truncate().length();
        assert!(
            moved_xy > 10.0,
            "guest should move across P2P link (moved {moved_xy:.2} u)"
        );
        assert!(
            end_clip < start_clip,
            "guest shots should consume clip across P2P link ({start_clip} -> {end_clip})"
        );

        host.disconnect();
        assert!(!host.is_p2p_host());
    }

    #[test]
    fn gap_034_web_sync_propagates_non_cvar_setinfo_live() {
        let mut st = WebClientState::default();
        let _ = st.start_instant_demo(0).expect("start instant demo");
        assert_eq!(st.conn_state(), Some(ConnState::InGame));

        // 1) Pure dirty-userinfo sync path (`sync_client_cvars_to_session` -> `set_userinfo_live`).
        assert!(st.cvars.set_setinfo("_ah", "0"));
        // 2) Full console path (`exec_console("setinfo _pw websecret")`).
        st.exec_console("setinfo _pw websecret");
        st.step(0.02);

        let SessionMode::Local { game, .. } = &st.session else {
            panic!("expected local session");
        };
        assert_eq!(
            game.connection().userinfo().get("_ah"),
            Some("0"),
            "cs-web dirty userinfo sync must propagate non-cvar setinfo via set_userinfo_live"
        );
        assert_eq!(
            game.connection().userinfo().get("_pw"),
            Some("websecret"),
            "cs-web exec_console must propagate non-cvar setinfo keys via set_userinfo_live"
        );
        assert_eq!(st.cvars.get_setinfo("_pw"), Some("websecret"));
    }

    #[test]
    fn instant_demo_boots_without_steam_and_never_shadows_real_assets() {
        // 1. Fresh WebClientState with zero Steam files -> start_instant_demo works out of the box!
        let mut st = WebClientState::default();
        assert!(st.list_maps().is_empty());
        let (files, bytes) = st
            .start_instant_demo(9)
            .expect("start_instant_demo with 9 bots");
        assert!(files > 120 && bytes > 100_000);
        assert_eq!(st.conn_state(), Some(ConnState::InGame));
        assert!(st.list_maps().contains(&"dm_rusthouse".to_string()));

        let out = st.step(0.01);
        assert_eq!(
            out.map_sync,
            MapSyncAction::Load("dm_rusthouse".to_string())
        );
        st.mark_map_loaded("dm_rusthouse");
        let mut saw_view = false;
        for _ in 0..100 {
            let step = st.step(0.01);
            if step.view.is_some() {
                saw_view = true;
            }
        }
        assert!(saw_view, "Instant Demo should emit FrameView renders");

        // 2. Real Steam assets already mounted -> mount_instant_demo MUST NOT shadow them!
        let mut st_steam = WebClientState::default();
        let steam_sentinel = b"STEAM_CSTRIKE_AK47".to_vec();
        st_steam.mount_file("cstrike/models/v_ak47.mdl", steam_sentinel.clone());
        st_steam.finish_mount();
        let _ = st_steam.mount_instant_demo();
        assert_eq!(
            st_steam.read_file("models/v_ak47.mdl").as_deref(),
            Some(steam_sentinel.as_slice())
        );
        assert!(st_steam.read_file("maps/dm_rusthouse.bsp").is_some());
    }

    #[test]
    fn web_defaults_to_vgui_menus_and_no_fake_weapon_bar_on_spawn() {
        let st = WebClientState::default();
        assert!(st.cvars.get_bool("_vgui_menus"));
        let opts = st.local_options(4, 16);
        assert!(
            !opts.text_menus,
            "_vgui_menus 1 must request VGUI menus, not text_menus"
        );
        assert!(st.weapon_buckets.active_slot.is_none());
    }

    #[test]
    fn gap_193_on_blur_clears_held_keys_buttons_and_modifiers() {
        let mut st = WebClientState::default();
        // Start a local demo match so gameplay capture is active and keys bind to +forward/+attack.
        let _ = st.start_instant_demo(1).expect("start_instant_demo");
        assert!(st.wants_mouse_capture());

        // Hold W (+forward), AltLeft modifier, and Mouse0 (+attack).
        st.on_key_event("KeyW", "w", true, false, false, false, true, false);
        st.on_mouse_button_event(0, true);
        assert!(
            st.input.actions.contains("forward"),
            "KeyW should latch +forward"
        );
        assert!(
            st.input.actions.contains("attack") || st.input.mouse1,
            "Mouse0 should latch +attack"
        );

        // Also latch an egui Alt modifier (e.g. Alt-Tab starting while a menu/overlay was active).
        st.egui_bridge
            .push_pointer_button(10.0, 10.0, 0, true, false, false, true, false);
        let _ = st.egui_bridge.take_raw_input(1280.0, 720.0, 0.5, 0.016);

        // Simulate window blur / tab visibilitychange -> all held inputs & modifiers clear.
        st.on_blur();
        assert!(
            st.input.actions.is_empty(),
            "on_blur must clear held gameplay actions"
        );
        assert!(
            st.input.impulse_actions.is_empty(),
            "on_blur must clear impulse actions"
        );
        assert!(!st.input.mouse1 && !st.input.mouse2);
        assert_eq!(st.input.touch_mask, 0);
        assert_eq!(st.input.gamepad_mask, 0);

        let raw = st.egui_bridge.take_raw_input(1280.0, 720.0, 1.0, 0.016);
        assert!(
            raw.events.iter().any(
                |ev| matches!(ev, egui::Event::ModifiersChanged(m) if *m == egui::Modifiers::NONE)
            ),
            "on_blur must emit ModifiersChanged(NONE) to clear stuck Alt/Ctrl/Shift modifiers"
        );

        // Verify on_pointer_lock_lost also clears held inputs and opens the pause menu.
        st.on_key_event("KeyW", "w", true, false, false, false, false, false);
        assert!(st.input.actions.contains("forward"));
        st.on_pointer_lock_lost();
        assert!(st.input.actions.is_empty());
        assert!(
            st.menu_ui.visible,
            "pointer lock loss during play opens menu"
        );
    }

    #[test]
    fn gap_196_mount_zip_and_layerless_paths_preserve_extended_assets_and_decals() {
        fn minimal_wad3(lump_names: &[&str]) -> Vec<u8> {
            let mut out = Vec::new();
            out.extend_from_slice(b"WAD3");
            out.extend_from_slice(&(lump_names.len() as u32).to_le_bytes());
            let dir_ofs: u32 = 12;
            out.extend_from_slice(&dir_ofs.to_le_bytes());
            for name in lump_names {
                out.extend_from_slice(&0u32.to_le_bytes()); // filepos
                out.extend_from_slice(&0u32.to_le_bytes()); // disksize
                out.extend_from_slice(&0u32.to_le_bytes()); // size
                out.push(0x43); // mip type
                out.push(0); // compression
                out.extend_from_slice(&0u16.to_le_bytes()); // pad
                let mut name_buf = [0u8; 16];
                let b = name.as_bytes();
                let n = b.len().min(15);
                name_buf[..n].copy_from_slice(&b[..n]);
                out.extend_from_slice(&name_buf);
            }
            out
        }

        let valve_wad = minimal_wad3(&["{shot1", "{blood1"]);
        let cstrike_wad = minimal_wad3(&["{cstrike_decal"]);

        // 1. Layered ZIP containing valve/ + cstrike/ + extended asset types (.ttf, .nav, .rc,
        // .amxx, .py, .wasm, .csmod, .gam, .ini, .dem, .scr, .fon).
        let layered_zip = cs_mod_api::CsModArchive::write_zip([
            ("Half-Life/valve/decals.wad", valve_wad.as_slice()),
            ("Half-Life/cstrike/decals.wad", cstrike_wad.as_slice()),
            ("Half-Life/cstrike/maps/de_dust2.bsp", &[30, 0, 0, 0]),
            (
                "Half-Life/cstrike/maps/de_dust2.nav",
                b"NAV_DATA".as_slice(),
            ),
            (
                "Half-Life/cstrike/resource/tahoma.ttf",
                b"TTF_DATA".as_slice(),
            ),
            (
                "Half-Life/cstrike/valve.rc",
                b"exec config.cfg\n".as_slice(),
            ),
            (
                "Half-Life/cstrike/liblist.gam",
                b"game \"Counter-Strike\"\n".as_slice(),
            ),
            (
                "Half-Life/cstrike/addons/amxmodx/plugins/test.amxx",
                b"AMXX".as_slice(),
            ),
            (
                "Half-Life/cstrike/mods/community/demo.py",
                b"x = 1\n".as_slice(),
            ),
            (
                "Half-Life/cstrike/mods/std/admin/server.wasm",
                b"\0asm".as_slice(),
            ),
            (
                "Half-Life/cstrike/mods/demo.csmod",
                b"PK\x03\x04".as_slice(),
            ),
            ("Half-Life/cstrike/ignored.exe", b"MZ".as_slice()),
        ])
        .unwrap();

        let mut st = WebClientState::default();
        let mounted = st.mount_zip(&layered_zip).expect("mount layered zip");
        assert_eq!(mounted, 11, "all 11 allowed assets mounted; .exe excluded");
        st.finish_mount();

        let vfs = st.vfs.as_ref().expect("vfs built");
        assert!(vfs.read_bytes("maps/de_dust2.nav").is_ok());
        assert!(vfs.read_bytes("resource/tahoma.ttf").is_ok());
        assert!(vfs.read_bytes("valve.rc").is_ok());
        assert!(vfs.read_bytes("liblist.gam").is_ok());
        assert!(vfs.read_bytes("addons/amxmodx/plugins/test.amxx").is_ok());
        assert!(vfs.read_bytes("ignored.exe").is_err());

        let decals = cs_local::load_decal_names(vfs);
        // GoldSrc `Decal_Init` merges valve then cstrike via linked-list prepend (reversed order).
        assert_eq!(decals, vec!["{cstrike_decal", "{blood1", "{shot1"]);

        // 2. Layer-less ZIP (user zipped a custom folder `MyCS16/` without `cstrike/` in path)
        // preserves >=3-segment nested paths like `models/player/gign/gign.mdl`.
        let layerless_zip = cs_mod_api::CsModArchive::write_zip([
            ("MyCS16/models/player/gign/gign.mdl", b"IDST".as_slice()),
            ("MyCS16/maps/cs_office.nav", b"NAV".as_slice()),
        ])
        .unwrap();
        let mut st2 = WebClientState::default();
        assert_eq!(st2.mount_zip(&layerless_zip).unwrap(), 2);
        st2.finish_mount();
        let vfs2 = st2.vfs.as_ref().unwrap();
        assert_eq!(
            vfs2.read_bytes("models/player/gign/gign.mdl").unwrap(),
            b"IDST"
        );
        assert_eq!(vfs2.read_bytes("maps/cs_office.nav").unwrap(), b"NAV");
    }

    #[test]
    fn gap_195_mouse_filter_customaccel_zoom_inversion_and_strafe_parity() {
        // 1. Direct `compute_mouse_move_params` parity checks (modes 0/1/2/3, max cap, zoom scale).
        let (ax, ay, s0) =
            compute_mouse_move_params(10.0, 0.0, 2.0, 0.5, 0, 1.0, 0.0, 2.0, 0.022, 0.022);
        assert_eq!((ax, ay), (10.0, 0.0));
        assert!(
            (s0 - 1.0).abs() < 1e-6,
            "mode 0 must apply base_sens * zoom"
        );

        // Mode 1: base 2.0 + 10^(2-1)*1.0 = 12.0, capped by accel_max=5.0 -> 5.0 * 0.5 = 2.5.
        let (_, _, s1) =
            compute_mouse_move_params(10.0, 0.0, 2.0, 0.5, 1, 1.0, 5.0, 2.0, 0.022, 0.022);
        assert!((s1 - 2.5).abs() < 1e-6, "mode 1 cap + zoom mismatch: {s1}");

        // Mode 2 weights magnitude by m_yaw/m_pitch WITHOUT mutating returned (fx, fy).
        let (ax2, ay2, s2) =
            compute_mouse_move_params(100.0, -50.0, 2.0, 1.0, 2, 0.5, 0.0, 2.0, 0.022, 0.03);
        let expected_mag = ((100.0 * 0.022f32).powi(2) + (-50.0 * 0.03f32).powi(2)).sqrt();
        assert_eq!((ax2, ay2), (100.0, -50.0));
        assert!(
            (s2 - (2.0 + expected_mag * 0.5)).abs() < 1e-5,
            "mode 2 weighted accel mismatch: {s2}"
        );

        // 2. Live `WebClientState` `m_filter 1` two-frame average + `m_yaw`/`m_pitch` inversion.
        let mut st = WebClientState::default();
        let _ = st.start_instant_demo(0).expect("start_instant_demo");
        assert!(st.wants_mouse_capture());
        st.camera.yaw_deg = 180.0;
        st.camera.pitch_deg = 0.0;
        st.cvars.set("sensitivity", "2.0");
        st.cvars.set("m_yaw", "0.022");
        st.cvars.set("m_pitch", "-0.022"); // inverted pitch
        st.cvars.set("m_filter", "1");
        st.cvars.set("m_customaccel", "0");
        st.mouse_sens_scale = 1.0;

        // Frame 1: raw (20, 10) averaged with prev (0, 0) -> (10, 5).
        st.on_mouse_move_event(20.0, 10.0);
        st.sample_accumulated_mouse_delta();
        assert!(
            (st.camera.yaw_deg - (180.0 - 10.0 * 2.0 * 0.022)).abs() < 1e-4,
            "m_filter frame 1 yaw mismatch: {}",
            st.camera.yaw_deg
        );
        assert!(
            (st.camera.pitch_deg - (5.0 * 2.0 * -0.022)).abs() < 1e-4,
            "inverted m_pitch frame 1 mismatch: {}",
            st.camera.pitch_deg
        );

        // Frame 2: zero motion still averages with prev (20, 10) -> (10, 5).
        st.sample_accumulated_mouse_delta();
        assert!(
            (st.camera.yaw_deg - (180.0 - 20.0 * 2.0 * 0.022)).abs() < 1e-4,
            "m_filter frame 2 trailing yaw mismatch: {}",
            st.camera.yaw_deg
        );

        // Frame 3: zero motion with prev (0, 0) -> no movement.
        let yaw_after_f2 = st.camera.yaw_deg;
        st.sample_accumulated_mouse_delta();
        assert!((st.camera.yaw_deg - yaw_after_f2).abs() < 1e-6);

        // 3. `+strafe` and `lookstrafe 1` convert mouse-X to `cmd.sidemove` without turning yaw.
        st.cvars.set("m_filter", "0");
        st.cvars.set("m_side", "0.8");
        st.cvars.set("sensitivity", "3.0");
        st.mouse_sens_scale = 0.5;
        st.input.apply_action_input("strafe", true);
        let yaw_before_strafe = st.camera.yaw_deg;
        st.on_mouse_move_event(40.0, 0.0);
        st.sample_accumulated_mouse_delta();
        assert!(
            (st.camera.yaw_deg - yaw_before_strafe).abs() < 1e-6,
            "+strafe must NOT rotate camera yaw"
        );
        let expected_side = 40.0 * (3.0 * 0.5) * 0.8;
        assert!(
            (st.input.strafe_sidemove - expected_side).abs() < 1e-4,
            "+strafe sidemove mismatch: {}",
            st.input.strafe_sidemove
        );
        let cmd = st
            .input
            .build_usercmd(&mut st.camera, 0.01, 0.1, &MoveSpeeds::default(), 180.0);
        assert!(
            (cmd.sidemove - expected_side).abs() < 1e-4,
            "usercmd.sidemove must include mouse strafe delta: {}",
            cmd.sidemove
        );
        assert_eq!(
            st.input.strafe_sidemove, 0.0,
            "strafe_sidemove consumed once"
        );

        // `lookstrafe 1` without `+strafe` also routes mouse-X to `sidemove`.
        st.input.apply_action_input("strafe", false);
        st.cvars.set("lookstrafe", "1");
        st.on_mouse_move_event(-20.0, 0.0);
        st.sample_accumulated_mouse_delta();
        assert!((st.camera.yaw_deg - yaw_before_strafe).abs() < 1e-6);
        assert!(st.input.strafe_sidemove < -10.0);
    }

    #[test]
    fn gap_198_voice_capture_events_mic_pcm_and_distant_ambient_respatialization() {
        let mut st = WebClientState::default();
        let wav = cs_client::audio::encode_test_wav_pcm16(
            11_025,
            1,
            &vec![1200i16; 4096],
            None,
            Some((512, 3072)),
        );
        st.mount_file("cstrike/sound/ambience/wind.wav", wav);
        st.finish_mount();

        // 1. Distant `SVC_SPAWNSTATICSOUND` arriving BEFORE audio unlock stays tracked and
        // starts once audio unlocks, then continuously re-spatializes as the listener moves!
        st.camera.position = Vec3::ZERO;
        let distant = SoundStart::by_name(
            "ambience/wind.wav",
            0,
            0,
            Vec3::new(3000.0, 0.0, 0.0),
            1.0,
            1.0,
            100,
        );
        st.push_sound_event(
            SoundCommand::Ambient(distant),
            [0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            Some(1),
        );
        assert_eq!(
            st.tracked_channel_count(),
            1,
            "anonymous distant static ambient must be tracked even before audio unlock"
        );
        assert!(st.take_audio_events().is_empty());

        // Unlock audio and step -> deferred distant ambient emits Play3d with non-zero tracked channel!
        st.unlock_audio();
        let _ = st.step(0.016);
        let unlock_evs = st.take_audio_events();
        let play_chan = unlock_evs.iter().find_map(|e| match e {
            WebAudioEvent::Play3d {
                path,
                entity: 0,
                channel,
                is_static: true,
                ..
            } if path == "sound/ambience/wind.wav" && *channel >= 128 => Some(*channel),
            _ => None,
        });
        let anon_ch =
            play_chan.expect("unlock must emit deferred Play3d on anonymous tracked channel");

        // Move close to the ambient (2900, 40, 0) -> UpdateChannel emits audible gain > 0.5 & pan.
        st.camera.position = Vec3::new(2900.0, 40.0, 0.0);
        let _ = st.step(0.016);
        let near_evs = st.take_audio_events();
        assert!(
            near_evs.iter().any(|e| matches!(
                e,
                WebAudioEvent::UpdateChannel {
                    entity: 0,
                    channel,
                    volume: Some(v),
                    pan: Some(_),
                    ..
                } if *channel == anon_ch && *v > 0.5
            )),
            "moving near distant ambient must re-spatialize via UpdateChannel: {near_evs:?}"
        );

        // Move back out of range -> UpdateChannel cleanly drops volume to 0.0.
        st.camera.position = Vec3::new(0.0, 0.0, 0.0);
        let _ = st.step(0.016);
        let far_evs = st.take_audio_events();
        assert!(
            far_evs.iter().any(|e| matches!(
                e,
                WebAudioEvent::UpdateChannel {
                    entity: 0,
                    channel,
                    volume: Some(v),
                    ..
                } if *channel == anon_ch && *v == 0.0
            )),
            "moving out of range must mute ambient cleanly to 0.0: {far_evs:?}"
        );

        // 2. `+voicerecord` start/stop emits `SetVoiceCapture(true/false)`, `on_blur()` stops it,
        // and `push_voice_mic_pcm` encodes & plays back under `voice_loopback 1`.
        st.cvars.set("voice_enable", "1");
        st.cvars.set("voice_modenable", "1");
        st.cvars.set("voice_loopback", "0");
        assert!(!st.wants_voice_capture());

        st.input.apply_action_input("voicerecord", true);
        assert!(st.wants_voice_capture());
        let _ = st.step(0.016);
        assert!(
            st.take_audio_events()
                .iter()
                .any(|e| matches!(e, WebAudioEvent::SetVoiceCapture(true))),
            "+voicerecord must emit SetVoiceCapture(true)"
        );

        // Blur releases held `+voicerecord` and immediately emits `SetVoiceCapture(false)`.
        st.on_blur();
        assert!(!st.wants_voice_capture());
        assert!(
            st.take_audio_events()
                .iter()
                .any(|e| matches!(e, WebAudioEvent::SetVoiceCapture(false))),
            "on_blur must emit SetVoiceCapture(false)"
        );

        // With `voice_loopback 1`, feeding 24 kHz mono sine PCM produces decoded `VoicePcm`.
        st.cvars.set("voice_loopback", "1");
        let sine: Vec<f32> = (0..1920).map(|i| (i as f32 * 0.1).sin() * 0.4).collect();
        st.push_voice_mic_pcm(&sine, 24_000);
        let _ = st.step(0.016);
        let voice_evs = st.take_audio_events();
        assert!(
            voice_evs.iter().any(
                |e| matches!(e, WebAudioEvent::VoicePcm { samples, .. } if !samples.is_empty())
            ),
            "push_voice_mic_pcm with voice_loopback must emit decoded VoicePcm: {voice_evs:?}"
        );

        // 3. RoomDsp IR synthesis: room_type 0 is strictly dry; all 1..28 produce deterministic wet IR.
        let (l0, r0) = synthesize_room_ir(0, 22_050);
        assert!(l0.is_empty() && r0.is_empty());
        let (la, ra) = synthesize_room_ir(19, 22_050);
        let (lb, rb) = synthesize_room_ir(19, 22_050);
        assert_eq!(
            la, lb,
            "RoomDsp IR synthesis must be deterministic (zero random noise)"
        );
        assert_eq!(ra, rb);
        assert!(la.len() >= 256);
    }

    #[test]
    fn gap_200_stufftext_allowlist_privilege_gates_and_console_drain() {
        let mk = |name: &str, args: &[&str]| ConsoleCommand {
            name: name.to_string(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
        };

        // 1. Allowlist accepts safe shell commands and rejects privileged/injected commands.
        assert_eq!(
            classify_shell_command(&mk("slot10", &[])),
            Some(ShellStuffAction::CloseMenu)
        );
        assert_eq!(
            classify_shell_command(&mk("stopsound", &[])),
            Some(ShellStuffAction::StopSound)
        );
        assert_eq!(
            classify_shell_command(&mk("echo", &["hello", "world"])),
            Some(ShellStuffAction::Echo("hello world".into()))
        );
        assert_eq!(
            classify_shell_command(&mk("mp3", &["play", "media/song.mp3"])),
            Some(ShellStuffAction::Mp3(vec![
                "play".into(),
                "media/song.mp3".into()
            ]))
        );
        assert_eq!(
            classify_shell_command(&mk("cd", &["stop"])),
            Some(ShellStuffAction::Cd(vec!["stop".into()]))
        );
        assert_eq!(
            classify_shell_command(&mk("play", &["radio/com_go.wav"])),
            Some(ShellStuffAction::PlaySound("radio/com_go.wav".into()))
        );
        assert_eq!(
            classify_shell_command(&mk("spk", &["vox/bizwarn"])),
            Some(ShellStuffAction::SpeakSentence("vox/bizwarn".into()))
        );
        for blocked in [
            mk("quit", &[]),
            mk("bind", &["w", "quit"]),
            mk("unbindall", &[]),
            mk("connect", &["evil.example:27015"]),
            mk("retry", &[]),
            mk("exec", &["userconfig.cfg"]),
            mk("writecfg", &[]),
            mk("cl_filterstuffcmd", &["0"]),
            mk("mp3", &["exec", "evil.cfg"]),
            mk("play", &["../secret.wav"]),
            mk("play", &["/etc/passwd"]),
            mk("play", &["ok.wav;quit"]),
            mk("spk", &["a", "b"]),
        ] {
            assert_eq!(
                classify_shell_command(&blocked),
                None,
                "stufftext command must be blocked: {blocked:?}"
            );
        }

        // 2. Shell execution path handles allowed commands and enforces FCVAR_PRIVILEGED / FILTERABLE.
        let mut st = WebClientState::default();
        st.unlock_audio();
        st.buy_team_class_ui.active_res = Some("resource/UI/MainBuyMenu.res".to_string());
        st.apply_shell_stufftext_commands(vec![
            mk("slot10", &[]),
            mk("play", &["radio/com_go.wav"]),
            mk("echo", &["server-stuff-ok"]),
            mk("quit", &[]),
            mk("stopsound", &[]),
        ]);
        assert!(
            st.buy_team_class_ui.active_res.is_none(),
            "slot10 stufftext must close active buy/team/class menu"
        );
        assert!(
            st.cvars
                .log_lines()
                .iter()
                .any(|l| l.text.contains("server-stuff-ok")),
            "echo stufftext must log to web console"
        );
        let evs = st.take_audio_events();
        assert!(evs.iter().any(
            |e| matches!(e, WebAudioEvent::Play2d { path, .. } if path == "sound/radio/com_go.wav")
        ));
        assert!(evs.iter().any(|e| matches!(e, WebAudioEvent::StopAll)));

        // Privilege & filter gates on `set_from_stufftext`:
        assert!(
            st.cvars
                .set_from_stufftext("cl_filterstuffcmd", "0")
                .is_err(),
            "FCVAR_PRIVILEGED cl_filterstuffcmd must be refused from stufftext"
        );
        st.cvars.set("cl_filterstuffcmd", "1");
        assert!(
            st.cvars.set_from_stufftext("rate", "1000").is_err(),
            "FCVAR_FILTERABLE rate must be refused when cl_filterstuffcmd 1"
        );

        // 3. Live session `step()` drains `conn.take_shell_commands()` & `conn.take_console_lines()`.
        let _ = st.start_instant_demo(0).expect("start_instant_demo");
        let _ = st.step(0.02);
        let _ = st.take_audio_events();
        st.buy_team_class_ui.active_res = Some("resource/UI/MainBuyMenu.res".to_string());
        if let SessionMode::Local { game, .. } = &mut st.session {
            game.connection_mut()
                .execute_local("play radio/com_go.wav; slot10; echo live-drain-ok");
        }
        let _ = st.step(0.02);
        assert!(
            st.buy_team_class_ui.active_res.is_none(),
            "step() must drain slot10 from connection shell_commands"
        );
        let live_evs = st.take_audio_events();
        assert!(
            live_evs.iter().any(|e| matches!(
                e,
                WebAudioEvent::Play2d { path, .. } if path == "sound/radio/com_go.wav"
            )),
            "step() must drain allowlisted play from connection shell_commands: {live_evs:?}"
        );
        assert!(
            st.cvars
                .log_lines()
                .iter()
                .any(|l| l.text.contains("live-drain-ok")),
            "step() must drain echo/console lines from connection"
        );
    }

    #[test]
    fn gap_177_web_spec_pip_check_settings_plan_and_draw_ui() {
        let mut st = WebClientState::default();
        let _ = st.start_instant_demo(1).expect("start_instant_demo");
        let _ = st.step(0.016);

        // Team player (CT/T) in in-eye mode (4) cannot enable PIP -> clamped to 0 + #Spec_No_PIP.
        if let SessionMode::Local { game, .. } = &mut st.session {
            let local_slot1 = game.connection().player_slot().unwrap_or(0) + 1;
            game.connection_mut()
                .fx_mut()
                .hud
                .players
                .entry(local_slot1)
                .or_default()
                .team = "CT".to_string();
        }
        st.cvars.set("spec_pip", "3");
        let mut fv = cs_client::view::FrameView {
            alive: false,
            observer_mode: 4, // OBS_IN_EYE
            observed_target: 2,
            ..Default::default()
        };
        st.spec_check_inset(&fv, 10.0);
        assert_eq!(
            st.cvars.get_i32("spec_pip"),
            0,
            "team player in in-eye mode must have spec_pip clamped to 0"
        );
        assert!(
            st.hud_center.is_some(),
            "#Spec_No_PIP center notice must be shown for team player in in-eye mode"
        );

        // Spectator (team 0) in map overview mode (5) with map inset (3) clamps to 3D chase inset (1),
        // and `plan_spectator_inset` emits a 3D `InsetRequest` when `inset_pose` is available!
        if let SessionMode::Local { game, .. } = &mut st.session {
            let local_slot1 = game.connection().player_slot().unwrap_or(0) + 1;
            game.connection_mut()
                .fx_mut()
                .hud
                .players
                .entry(local_slot1)
                .or_default()
                .team = "SPECTATOR".to_string();
        }
        st.cvars.set("spec_pip", "3");
        fv.observer_mode = 5; // OBS_MAP_FREE
        fv.inset_pose = Some(cs_client::spectator_inset::InsetPose {
            eye: Vec3::new(100.0, 200.0, 64.0),
            angles: Vec3::new(10.0, 90.0, 0.0),
        });
        st.spec_check_inset(&fv, 11.0);
        assert_eq!(
            st.cvars.get_i32("spec_pip"),
            1,
            "map main view must clamp map inset (3) to 3D chase inset (1)"
        );
        let planned = st
            .plan_spectator_inset(&fv, 1280.0, 720.0)
            .expect("plan_spectator_inset must produce a 3D inset plan");
        assert!(planned.plan.renders_scene);
        let req = planned
            .request
            .expect("3D inset must populate InsetRequest");
        assert!(req.width > 0 && req.height > 0);
        assert_eq!(req.camera.position, Vec3::new(100.0, 200.0, 64.0));

        // 3D main view (2 = chase free) with 3D inset (1) clamps to map inset (3) and plans overview inset.
        st.cvars.set("spec_pip", "1");
        fv.observer_mode = 2;
        st.spec_check_inset(&fv, 12.0);
        assert_eq!(st.cvars.get_i32("spec_pip"), 3);
        let map_plan = st
            .plan_spectator_inset(&fv, 1280.0, 720.0)
            .expect("3D main view with spec_pip 3 must plan overview inset");
        assert!(!map_plan.plan.renders_scene);
        assert!(map_plan.request.is_none());

        // `draw_ui` with an attached 3D inset texture renders cleanly without panic.
        st.cvars.set("spec_pip", "1");
        fv.observer_mode = 5;
        st.inset_texture_id = Some(egui::TextureId::default());
        let ctx = egui::Context::default();
        let raw = st.egui_bridge.take_raw_input(1280.0, 720.0, 12.0, 0.016);
        let ui_ctx = WebUiRenderCtx {
            hud_sprites: None,
            bg_texture: None,
            steam_icon: None,
            client_palette: ClientPalette::from(cs_assets::scheme::ClientVguiColors::default()),
            vgui_palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
            view: Some(&fv),
            gpu_adapter: "Test",
            gpu_backend: "WebGPU",
            rtx_supported: false,
            rtx_unavailable_reason: None,
        };
        let mut out = ctx.run_ui(raw, |ui| {
            st.draw_ui(ui.ctx(), &ui_ctx);
        });
        assert!(!out.shapes.is_empty());
        out.textures_delta.clear();
        st.inset_texture_id = None;
    }

    #[test]
    fn local_tick_cap_prevents_spiral_of_death() {
        let mut st = WebClientState::default();
        let _ = st.start_instant_demo(2).expect("start_instant_demo");

        // A slow frame (`dt = 0.1` = 10 ticks at 100 Hz) must execute at most
        // `MAX_LOCAL_STEPS_PER_FRAME` (4) ticks and clear residual accumulator so the next frame
        // does not inherit a runaway backlog.
        let out_spike = st.step(0.1);
        assert_eq!(
            out_spike.local_ticks, MAX_LOCAL_STEPS_PER_FRAME as u32,
            "large dt spike must cap local ticks at MAX_LOCAL_STEPS_PER_FRAME"
        );
        if let SessionMode::Local { pending, .. } = &st.session {
            assert_eq!(
                *pending, 0.0,
                "residual accumulator must reset to 0.0 after hitting per-frame cap"
            );
        } else {
            panic!("expected Local session");
        }

        // Next sub-tick frame (5 ms < 10 ms) runs 0 ticks — proving backlog was drained.
        let out_small = st.step(0.005);
        assert_eq!(out_small.local_ticks, 0);

        // Normal 60 Hz frame pacing (16 ms) preserves fractional remainder cleanly:
        // 5 ms carried + 16 ms = 21 ms -> 2 ticks (1 ms left); then +16 ms = 17 ms -> 1 tick.
        let out_60_a = st.step(0.016);
        assert_eq!(out_60_a.local_ticks, 2);
        let out_60_b = st.step(0.016);
        assert_eq!(out_60_b.local_ticks, 1);
    }

    #[test]
    fn perf_tracker_rolling_counters_and_sanitization() {
        let mut tracker = WebPerfTracker::new();
        assert_eq!(tracker.sample_count(), 0);
        assert_eq!(tracker.snapshot(), WebPerfSnapshot::default());

        // First frame seeds the EMA directly.
        tracker.record_frame(16.0, 2.0, 1.0, 3.0, 2);
        let s1 = tracker.snapshot();
        assert_eq!(tracker.sample_count(), 1);
        assert!((s1.fps - 62.5).abs() < 1e-6);
        assert!((s1.frame_ms - 16.0).abs() < 1e-6);
        assert!((s1.step_ms - 2.0).abs() < 1e-6);
        assert!((s1.ui_ms - 1.0).abs() < 1e-6);
        assert!((s1.render_ms - 3.0).abs() < 1e-6);
        assert_eq!(s1.local_ticks, 2);

        // Subsequent slow frame (250 ms = 4 FPS) moves EMA downward truthfully (not masked at 10 FPS).
        tracker.record_frame(250.0, 120.0, 30.0, 80.0, 4);
        let s2 = tracker.snapshot();
        assert!(s2.fps < s1.fps);
        assert!(s2.frame_ms > s1.frame_ms);
        assert!(s2.step_ms > s1.step_ms);
        assert!(s2.ui_ms > s1.ui_ms);
        assert!(s2.render_ms > s1.render_ms);
        assert_eq!(s2.local_ticks, 4);

        // Non-finite / negative values must never poison rolling averages with NaN or Inf.
        tracker.record_frame(f64::NAN, -5.0, f64::INFINITY, -1.0, 0);
        let s3 = tracker.snapshot();
        assert!(s3.fps.is_finite() && s3.fps >= 0.0);
        assert!(s3.frame_ms.is_finite() && s3.frame_ms >= 0.0);
        assert!(s3.step_ms.is_finite() && s3.step_ms >= 0.0);
        assert!(s3.ui_ms.is_finite() && s3.ui_ms >= 0.0);
        assert!(s3.render_ms.is_finite() && s3.render_ms >= 0.0);
    }

    #[test]
    fn save_config_clears_dirty_even_on_storage_error() {
        struct FailingStorage;
        impl ConfigStorage for FailingStorage {
            fn load(&self, _key: &str) -> Option<String> {
                None
            }
            fn save(&mut self, _key: &str, _value: &str) -> Result<(), String> {
                Err("QuotaExceededError".to_string())
            }
            fn remove(&mut self, _key: &str) -> Result<(), String> {
                Ok(())
            }
        }

        let mut st = WebClientState::new(Box::new(FailingStorage));
        st.cvars.set("sensitivity", "2.5");
        assert!(st.cvars.is_dirty());
        st.save_config();
        assert!(
            !st.cvars.is_dirty(),
            "failed localStorage write must still clear dirty flag to prevent per-frame retry stall"
        );
    }
}
