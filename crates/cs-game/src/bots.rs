// SPDX-License-Identifier: GPL-3.0-or-later
//! Server-side CS 1.6 / Condition Zero ZBot driver over [`cs_bot`] and ReHLDS fake clients
//! (`EngineApi::create_fake_client`, `EngineApi::run_player_move`, ReGameDLL_CS
//! `bot/cs_bot_manager.cpp`, `bot/cs_bot.cpp`, `bot/cs_bot_nav.cpp`, `gs/bot.cpp`).
//!
//! `quota_enabled` defaults to `false` so existing unit/integration tests and the legacy offline
//! registry (which registers `bot_quota = "9"`) do not spawn bots behind a test's back; dedicated
//! `--proto48` servers and `LocalGame` call [`crate::CsGame::enable_cvar_bot_quota`], and
//! `bot_add*` / `bot_kick` / `bot_nav_*` console commands work everywhere.

use std::collections::HashMap;

use cs_assets::nav::{
    HidingSpotFlags, NAV_VERSION, NavArea, NavAttribute, NavCorner, NavDir, NavFile,
    UNDEFINED_PLACE,
};
use cs_bot::buy::{BuyContext, BuyPlan, decide_bot_buy};
use cs_bot::chatter::{BotChatterDb, ChatterPriority};
use cs_bot::combat::{CombatInventory, angle_diff, step_look_spring};
use cs_bot::nav_gen::{
    GENERATION_STEP_SIZE, NavGenConfig, NavLadderHint, NavWorld, NavZoneHint, NavZoneKind,
    generate_nav_mesh, link_world_ladders_into_nav,
};
use cs_bot::nav_mesh::NavMesh;
use cs_bot::path::{
    NavPath, PathAction, PathCostParams, PathObstacles, PathScratch, find_path_with_scratch,
};
use cs_bot::profile::{BotDifficulty, BotProfile, BotProfileDb, BotTeam, BotWeapon};
use cs_bot::tactics::{
    BotChatterEvent, BotJoinTeam, BotSettings, BotTacticalBrain, BotTacticalState, GroundPickup,
    GroundPickupKind, IncomingRadio, PerceivedEnemyCandidate, RadioMessage, SmokeCloud, SoundEvent,
    SoundKind, TacticalContext, TacticalDecision, TacticalHostage, TacticalSpot,
};
use cs_engine::collision::{Hull, TraceResult};
use cs_engine::consts::{
    EF_NODRAW, FL_DUCKING, FL_FROZEN, FL_ONGROUND, FL_SPECTATOR, MOVETYPE_FLY, SOLID_NOT,
};
use cs_engine::{EdictId, EngineApi, MoveFilter, MsgDest};
use cs_platform::ConfigStorage;
use cs_proto48::usermsg::CsUserMsg;
use cs_sim::pm::consts::{
    IN_ATTACK, IN_ATTACK2, IN_BACK, IN_DUCK, IN_FORWARD, IN_JUMP, IN_MOVELEFT, IN_MOVERIGHT,
    IN_RELOAD, IN_USE, PITCH_NORM,
};
use glam::Vec3;

use crate::GameState;
use crate::buy::{SIGNAL_BOMB, SIGNAL_BUY};
use crate::entity::GameEntity;
use crate::inventory::{KNIFE_SLOT, PISTOL_SLOT, PRIMARY_WEAPON_SLOT};
use crate::player::{self, DEAD_NO, MAX_PLAYERS, Team};
use crate::teams::{
    self, JoinState, MENU_SLOT_TEAM_CT, MENU_SLOT_TEAM_TERRORIST, handle_menu_choose_appearance,
    handle_menu_choose_team,
};
use crate::weapons::{AmmoType, WeaponId, item_info};

const MAX_SOUND_EVENTS: usize = 64;
const MAX_RADIO_EVENTS: usize = 32;
/// `SF_DOOR_USE_ONLY` (`doors.rs` / ReGameDLL `doors.h`): door opens via `+use` only.
const SF_DOOR_USE_ONLY: u32 = 1 << 8;
/// `SF_BREAK_TRIGGER_ONLY` (`breakables.rs` / ReGameDLL `func_break.h`): cannot be damaged by weapons.
const SF_BREAK_TRIGGER_ONLY: u32 = 1 << 0;

/// Engine-backed [`NavWorld`] bridge for Condition Zero automatic navmesh generation.
struct EngineNavWorld<'a, 'b>(&'a EngineApi<'b>);

impl NavWorld for EngineNavWorld<'_, '_> {
    fn trace_hull(&self, start: Vec3, end: Vec3, hull: Hull) -> TraceResult {
        self.0
            .trace_hull_ents(start, end, hull, MoveFilter::NoMonsters, None)
            .trace
    }

    fn trace_line(&self, start: Vec3, end: Vec3) -> TraceResult {
        self.0
            .trace_line(start, end, MoveFilter::NoMonsters, None)
            .trace
    }

    fn point_contents(&self, pos: Vec3, hull: Hull) -> i32 {
        self.0.point_contents(pos, hull)
    }

    fn seed_points(&self) -> Vec<Vec3> {
        let mut seeds = Vec::new();
        for class in [
            "info_player_start",
            "info_player_deathmatch",
            "info_vip_start",
            "hostage_entity",
            "info_bomb_target",
            "info_hostage_rescue",
            "armoury_entity",
            "game_player_equip",
        ] {
            let mut cursor = None;
            while let Some(id) = self.0.find_by_classname(cursor, class) {
                if let Some(v) = self.0.ent(id) {
                    seeds.push(v.origin + Vec3::new(0.0, 0.0, 4.0));
                }
                cursor = Some(id);
            }
        }
        for class in [
            "func_bomb_target",
            "func_hostage_rescue",
            "func_vip_safetyzone",
            "func_escapezone",
            "func_buyzone",
        ] {
            let mut cursor = None;
            while let Some(id) = self.0.find_by_classname(cursor, class) {
                if let Some(v) = self.0.ent(id) {
                    let c = zone_floor_point(v.absmin, v.absmax);
                    let hx = ((v.absmax.x - v.absmin.x) * 0.5 - 16.0).clamp(0.0, 64.0);
                    let hy = ((v.absmax.y - v.absmin.y) * 0.5 - 16.0).clamp(0.0, 64.0);
                    for (ox, oy) in [(0.0, 0.0), (hx, 0.0), (-hx, 0.0), (0.0, hy), (0.0, -hy)] {
                        seeds.push(c + Vec3::new(ox, oy, 4.0));
                    }
                }
                cursor = Some(id);
            }
        }
        seeds
    }

    fn ladders(&self) -> Vec<NavLadderHint> {
        let mut out = Vec::new();
        let mut cursor = None;
        while let Some(id) = self.0.find_by_classname(cursor, "func_ladder") {
            if let Some(v) = self.0.ent(id) {
                out.push(NavLadderHint {
                    mins: v.absmin,
                    maxs: v.absmax,
                });
            }
            cursor = Some(id);
        }
        out
    }

    fn zone_hints(&self) -> Vec<NavZoneHint> {
        let mut hints = Vec::new();
        let mapping = [
            ("info_player_start", NavZoneKind::CtSpawn, false),
            ("info_player_deathmatch", NavZoneKind::TSpawn, false),
            ("func_bomb_target", NavZoneKind::BombSite, true),
            ("info_bomb_target", NavZoneKind::BombSite, false),
            ("hostage_entity", NavZoneKind::Hostage, false),
            ("func_hostage_rescue", NavZoneKind::HostageRescue, true),
            ("info_hostage_rescue", NavZoneKind::HostageRescue, false),
            ("func_vip_safetyzone", NavZoneKind::VipRescue, true),
        ];
        for (class, kind, is_brush) in mapping {
            let mut cursor = None;
            while let Some(id) = self.0.find_by_classname(cursor, class) {
                if let Some(v) = self.0.ent(id) {
                    hints.push(NavZoneHint {
                        kind,
                        origin: if is_brush {
                            zone_floor_point(v.absmin, v.absmax)
                        } else {
                            v.origin
                        },
                        mins: is_brush.then_some(v.absmin),
                        maxs: is_brush.then_some(v.absmax),
                        label: None,
                    });
                }
                cursor = Some(id);
            }
        }
        hints
    }

    fn trace_line_ignore_obstacles(&self, start: Vec3, end: Vec3) -> TraceResult {
        let is_passable_brush = |id: EdictId| -> bool {
            self.0.ent(id).is_some_and(|v| match v.classname.as_str() {
                "func_door" => v.skin == 0,
                "func_door_rotating" => true,
                "func_breakable" => {
                    v.health > 0.0
                        && (v.spawnflags & SF_BREAK_TRIGGER_ONLY) == 0
                        && crate::entity::entity_takes_damage(self.0, id)
                }
                _ => false,
            })
        };
        let tr = self.0.trace_line(start, end, MoveFilter::NoMonsters, None);
        let Some(hit_id) = tr.ent.filter(|&id| is_passable_brush(id)) else {
            return tr.trace;
        };
        let tr2 = self
            .0
            .trace_line(start, end, MoveFilter::NoMonsters, Some(hit_id));
        if tr2.ent.is_some_and(is_passable_brush) {
            self.0.trace_hull(start, end, Hull::Point)
        } else {
            tr2.trace
        }
    }
}

/// Flattened per-frame movement and action output emitted to `run_player_move` at 100 Hz.
#[derive(Debug, Clone, Copy, Default)]
struct BotCmd {
    yaw_deg: f32,
    pitch_deg: f32,
    forward: f32,
    right: f32,
    attack: bool,
    secondary_attack: bool,
    jump: bool,
    duck: bool,
    use_key: bool,
    reload: bool,
    walk: bool,
    desired_weapon: Option<BotWeapon>,
    want_c4: bool,
}

/// Per-bot ZBot personality, tactical brain, path state, 100 Hz steering/look state, and buy tracking.
#[derive(Debug, Clone)]
struct BotSlot {
    profile: BotProfile,
    brain: BotTacticalBrain,
    path: Option<NavPath>,
    path_wp_idx: usize,
    path_goal: Option<Vec3>,
    path_replan_time: f64,
    move_goal: Option<Vec3>,
    /// Explicit destination set by `bot_goto_mark` (mp.dll `0x10023bce`), cleared upon arrival
    /// or round reset.
    goto_mark_goal: Option<Vec3>,
    look_target_angles: Option<(f32, f32)>,
    look_attacking: bool,
    has_enemy_target: bool,
    is_blind: bool,
    stop_to_shoot: bool,
    strafe_bias: f32,
    base_duck: bool,
    base_use_key: bool,
    base_walk: bool,
    is_planting_c4: bool,
    defuse_bomb_pos: Option<Vec3>,
    on_ladder: bool,
    ladder_look: Option<(f32, f32)>,
    spawn_yaw: Option<f32>,
    crouch_jump_until: f64,
    /// `m_isJumpCrouching` with `m_jumpCrouchTimestamp`: when the last ground jump was issued;
    /// the duck key is held in the retail window after it (GAP-092).
    jump_crouch_since: Option<f64>,
    wiggle_until: f64,
    wiggle_sign: f32,
    next_full_think: f64,
    next_feeler_time: f64,
    cached_feeler_adj: glam::Vec2,
    cached_climb_jump: bool,
    prev_cmd_time: f64,
    cmd: BotCmd,
    last_buttons: u16,
    cmd_tick_count: u64,
    done_buying: bool,
    buy_retries: u8,
    last_pos: Vec3,
    stuck_ticks: u8,
    hostage_use_cooldown: f64,
    hostage_use_target: Option<(EdictId, Vec3)>,
    door_use_cooldown: f64,
    last_used_door: Option<(EdictId, f64)>,
    breakable_target: Option<(EdictId, Vec3, f32)>,
}

impl BotSlot {
    fn new(now: f64, profile: BotProfile, settings: &BotSettings, seed: u64) -> Self {
        let mut brain = BotTacticalBrain::default();
        brain.on_round_reset(&profile, settings, seed);
        Self {
            profile,
            brain,
            path: None,
            path_wp_idx: 0,
            path_goal: None,
            path_replan_time: 0.0,
            move_goal: None,
            goto_mark_goal: None,
            look_target_angles: None,
            look_attacking: false,
            has_enemy_target: false,
            is_blind: false,
            stop_to_shoot: false,
            strafe_bias: 0.0,
            base_duck: false,
            base_use_key: false,
            base_walk: false,
            is_planting_c4: false,
            defuse_bomb_pos: None,
            on_ladder: false,
            ladder_look: None,
            spawn_yaw: None,
            crouch_jump_until: 0.0,
            jump_crouch_since: None,
            wiggle_until: 0.0,
            wiggle_sign: 1.0,
            next_full_think: now,
            next_feeler_time: now,
            cached_feeler_adj: glam::Vec2::ZERO,
            cached_climb_jump: false,
            prev_cmd_time: now,
            cmd: BotCmd::default(),
            last_buttons: 0,
            cmd_tick_count: 0,
            done_buying: false,
            buy_retries: 0,
            last_pos: Vec3::ZERO,
            stuck_ticks: 0,
            hostage_use_cooldown: 0.0,
            hostage_use_target: None,
            door_use_cooldown: 0.0,
            last_used_door: None,
            breakable_target: None,
        }
    }
}

/// Server-wide ZBot manager held on [`GameState`].
pub(crate) struct BotManager {
    pub(crate) quota_enabled: bool,
    pub(crate) settings: BotSettings,
    pub(crate) profile_db: BotProfileDb,
    pub(crate) chatter_db: BotChatterDb,
    loaded_profile_db_name: String,
    /// A `BotProfile.db` was read from the game files: bots are then added exactly as retail
    /// does (no bot when no profile fits, no invented profile for a name). Without one the
    /// builtin roster is the no-data fallback and picks leniently.
    profile_db_from_file: bool,
    pub(crate) nav_mesh: Option<NavMesh>,
    nav_map_name: String,
    pub(crate) nav_loaded_from_file: bool,
    pub(crate) nav_loaded_from_cache: bool,
    #[cfg(not(target_arch = "wasm32"))]
    nav_cache_dir_override: Option<std::path::PathBuf>,
    nav_cache_storage: Option<Box<dyn ConfigStorage + Send>>,
    nav_edit_marked_area: Option<usize>,
    nav_edit_begin_pos: Option<Vec3>,
    nav_edit_selected_corner: NavCorner,
    nav_paint_place: Option<String>,
    nav_place_mode: bool,
    nav_place_painting: bool,
    incoming_radios: Vec<IncomingRadio>,
    next_radio_seq: u64,
    last_team_radio_time: [f64; 2],
    last_team_event_time: [HashMap<BotChatterEvent, f64>; 2],
    sound_events: Vec<SoundEvent>,
    /// `CBotManager::m_activeGrenadeList` for the smoke grenades (see [`TrackedSmoke`]).
    smoke_clouds: Vec<TrackedSmoke>,
    /// The voice banks of the chatter database: `BotChatter.db` itself, then each `VoiceBank` a
    /// profile names (mp.dll `0x100327B0`), so a profile's bank is its position here.
    voice_banks: Vec<String>,
    /// The time a bot's current phrase ends (`m_voiceEndTimestamp`, 0 when it says nothing),
    /// by slot: `BotVoice` stops then.
    voice_end: [f64; MAX_PLAYERS],
    next_quota_check: f64,
    slots: [Option<BotSlot>; MAX_PLAYERS],
    path_scratch: PathScratch,
}

impl Default for BotManager {
    fn default() -> Self {
        Self {
            quota_enabled: false,
            settings: BotSettings::default(),
            profile_db: BotProfileDb::builtin(),
            chatter_db: BotChatterDb::builtin(),
            loaded_profile_db_name: String::from("BotProfile.db"),
            profile_db_from_file: false,
            nav_mesh: None,
            nav_map_name: String::new(),
            nav_loaded_from_file: false,
            nav_loaded_from_cache: false,
            #[cfg(not(target_arch = "wasm32"))]
            nav_cache_dir_override: None,
            nav_cache_storage: None,
            nav_edit_marked_area: None,
            nav_edit_begin_pos: None,
            nav_edit_selected_corner: NavCorner::NorthWest,
            nav_paint_place: None,
            nav_place_mode: false,
            nav_place_painting: false,
            incoming_radios: Vec::new(),
            next_radio_seq: 1,
            last_team_radio_time: [-100.0; 2],
            last_team_event_time: [HashMap::new(), HashMap::new()],
            sound_events: Vec::new(),
            smoke_clouds: Vec::new(),
            voice_banks: vec![String::from("BotChatter.db")],
            voice_end: [0.0; MAX_PLAYERS],
            next_quota_check: 0.0,
            slots: std::array::from_fn(|_| None),
            path_scratch: PathScratch::new(),
        }
    }
}

impl BotManager {
    /// `CBasePlayer::IsBot()` (the virtual only a ZBot answers `true` to) for `slot`.
    pub(crate) fn is_zbot(&self, slot: u8) -> bool {
        self.slots
            .get(usize::from(slot))
            .is_some_and(Option::is_some)
    }

    pub(crate) fn reset(&mut self) {
        let quota_enabled = self.quota_enabled;
        let settings = self.settings.clone();
        let profile_db = self.profile_db.clone();
        let chatter_db = self.chatter_db.clone();
        let loaded_profile_db_name = self.loaded_profile_db_name.clone();
        let profile_db_from_file = self.profile_db_from_file;
        #[cfg(not(target_arch = "wasm32"))]
        let nav_cache_dir_override = self.nav_cache_dir_override.take();
        let nav_cache_storage = self.nav_cache_storage.take();
        *self = Self::default();
        self.quota_enabled = quota_enabled;
        self.settings = settings;
        self.profile_db = profile_db;
        self.chatter_db = chatter_db;
        self.loaded_profile_db_name = loaded_profile_db_name;
        self.profile_db_from_file = profile_db_from_file;
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.nav_cache_dir_override = nav_cache_dir_override;
        }
        self.nav_cache_storage = nav_cache_storage;
    }

    /// Loads the chatter banks (mp.dll `0x100218A0`, `0x1001B2A0`): `BotChatter.db` as bank 0,
    /// then the file of every `VoiceBank` the loaded profiles name, each as the next bank. A
    /// missing or broken file leaves its bank without phrases; the first error of a file ends
    /// its read and the phrases before it stay.
    pub(crate) fn load_chatter_db(&mut self, vfs: &cs_vfs::Vfs) {
        let read = |name: &str| -> Option<String> {
            [name.to_string(), format!("cstrike/{name}")]
                .iter()
                .find_map(|cand| vfs.read_bytes(cand).ok())
                .and_then(|bytes| String::from_utf8(bytes).ok())
        };
        let mut db = BotChatterDb::builtin();
        if let Some(text) = read("BotChatter.db")
            && let Err(err) = db.load_bank(&text, 0)
        {
            tracing::warn!(
                ?err,
                "error parsing BotChatter.db, keeping the phrases read before it"
            );
        }
        let mut banks = vec![String::from("BotChatter.db")];
        for profile in &self.profile_db.profiles {
            if let Some(bank) = profile.voice_bank.as_deref()
                && !banks.iter().any(|b| b.eq_ignore_ascii_case(bank))
            {
                banks.push(bank.to_string());
            }
        }
        for (index, name) in banks.iter().enumerate().skip(1) {
            if let Some(text) = read(name)
                && let Err(err) = db.load_bank(&text, index)
            {
                tracing::warn!(?err, bank = %name, "error parsing a voice bank, keeping the phrases read before it");
            }
        }
        self.chatter_db = db;
        self.voice_banks = banks;
    }

    /// The voice bank of a profile (`BotProfile::m_voiceBank`): its `VoiceBank` file's position
    /// in the bank list, 0 (`BotChatter.db`) without one.
    pub(crate) fn voice_bank_of(&self, profile: &BotProfile) -> usize {
        profile.voice_bank.as_deref().map_or(0, |name| {
            self.voice_banks
                .iter()
                .position(|b| b.eq_ignore_ascii_case(name))
                .unwrap_or(0)
        })
    }

    pub(crate) fn load_profile_db(&mut self, vfs: &cs_vfs::Vfs, path: &str) {
        self.load_profile_db_file(vfs, path);
        // The voice banks come after the profiles, which name them.
        self.load_chatter_db(vfs);
    }

    fn load_profile_db_file(&mut self, vfs: &cs_vfs::Vfs, path: &str) {
        let trimmed = path.trim();
        let candidates = [
            trimmed.to_string(),
            format!("cstrike/{trimmed}"),
            "BotProfile.db".to_string(),
            "cstrike/BotProfile.db".to_string(),
        ];
        for cand in candidates {
            if cand.is_empty() {
                continue;
            }
            if let Ok(bytes) = vfs.read_bytes(&cand)
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                // mp.dll `0x10032AC0`: the first error ends the read and the profiles before it
                // stay, so a file with an unknown template reference still gives its earlier
                // profiles.
                let db = BotProfileDb::parse(text);
                if let Some(err) = &db.parse_error {
                    tracing::warn!(%err, path = %cand, "error parsing BotProfile.db, keeping the profiles read before it");
                }
                // A file that is there is the roster, whatever it holds (retail has no other).
                self.profile_db = db;
                self.profile_db_from_file = true;
                self.loaded_profile_db_name = trimmed.to_string();
                return;
            }
        }
        // No `BotProfile.db` at all: the builtin roster is the no-data fallback.
        self.profile_db_from_file = false;
        self.profile_db = BotProfileDb::builtin();
        self.loaded_profile_db_name = trimmed.to_string();
    }
}

/// Syncs `BotSettings` from registered `bot_*` console variables.
fn sync_settings_from_cvars(g: &mut GameState, eng: &EngineApi<'_>) {
    const CVARS: [&str; 29] = [
        "bot_enable",
        "bot_quota",
        "bot_quota_match",
        "bot_difficulty",
        "bot_prefix",
        "bot_profile_db",
        "bot_join_after_player",
        "bot_join_team",
        "bot_auto_vacate",
        "bot_chatter",
        "bot_defer_to_human",
        "bot_walk",
        "bot_stop",
        "bot_zombie",
        "bot_debug",
        "bot_nav_edit",
        "bot_nav_zdraw",
        "bot_quicksave",
        "bot_show_danger",
        "bot_show_nav",
        "bot_traceview",
        "bot_allow_pistols",
        "bot_allow_shotguns",
        "bot_allow_sub_machine_guns",
        "bot_allow_rifles",
        "bot_allow_snipers",
        "bot_allow_machine_guns",
        "bot_allow_grenades",
        "bot_allow_shield",
    ];
    for name in CVARS {
        if let Some(val) = eng.cvar_str(name) {
            g.bots.settings.apply_cvar(name, &val);
        }
    }
    if let Some(val) = eng.cvar_str("bot_allow_rogues") {
        g.bots.settings.apply_cvar("bot_allow_rogues", &val);
    }
    g.bots.settings.bot_nav_autogen = eng.cvar_str("bot_nav_autogen").is_none_or(|val| {
        let s = val.trim();
        matches!(s, "1" | "true" | "TRUE" | "yes" | "on") || s.eq_ignore_ascii_case("true")
    });
    if let Some(vfs) = g.vfs.clone()
        && g.bots.settings.bot_profile_db != g.bots.loaded_profile_db_name
    {
        let db_name = g.bots.settings.bot_profile_db.clone();
        g.bots.load_profile_db(&vfs, &db_name);
    }
}

fn sync_weapon_restriction_cvars(settings: &BotSettings, eng: &mut EngineApi<'_>) {
    let r = settings.weapon_restrictions;
    let b = |v: bool| if v { "1" } else { "0" };
    eng.set_cvar("bot_allow_pistols", b(r.allow_pistols));
    eng.set_cvar("bot_allow_shotguns", b(r.allow_shotguns));
    eng.set_cvar("bot_allow_sub_machine_guns", b(r.allow_sub_machine_guns));
    eng.set_cvar("bot_allow_rifles", b(r.allow_rifles));
    eng.set_cvar("bot_allow_snipers", b(r.allow_snipers));
    eng.set_cvar("bot_allow_machine_guns", b(r.allow_machine_guns));
    eng.set_cvar("bot_allow_grenades", b(r.allow_grenades));
    eng.set_cvar("bot_allow_shield", b(r.allow_shield));
}

fn zone_floor_point(absmin: Vec3, absmax: Vec3) -> Vec3 {
    Vec3::new(
        (absmin.x + absmax.x) * 0.5,
        (absmin.y + absmax.y) * 0.5,
        absmin.z + ((absmax.z - absmin.z) * 0.5).min(36.0),
    )
}

fn try_load_nav_from_vfs(vfs: &cs_vfs::Vfs, map_name: &str) -> Option<NavMesh> {
    let candidates = [
        format!("maps/{map_name}.nav"),
        format!("cstrike/maps/{map_name}.nav"),
    ];
    for path in candidates {
        if let Ok(bytes) = vfs.read_bytes(&path) {
            match NavFile::parse(&bytes) {
                Ok(file) => return Some(NavMesh::from_nav_file(file)),
                Err(err) => {
                    tracing::warn!(%err, %path, "invalid .nav file in VFS, regenerating");
                }
            }
        }
    }
    None
}

fn build_nav_config(eng: &EngineApi<'_>, quicksave: bool, full_manual: bool) -> NavGenConfig {
    let minimal_arena = !full_manual && eng.entity_ids().len() < 12;
    if minimal_arena {
        NavGenConfig {
            max_nodes: 2048,
            compute_hiding_spots: true,
            compute_sniper_spots: false,
            compute_encounters: false,
            tag_places: true,
            ..NavGenConfig::default()
        }
    } else {
        NavGenConfig {
            max_nodes: 65_536,
            compute_hiding_spots: true,
            compute_sniper_spots: !quicksave,
            compute_encounters: !quicksave && full_manual,
            tag_places: true,
            ..NavGenConfig::default()
        }
    }
}

/// Overrides the native `nav_cache` directory used for auto-generated `.nav` meshes (for tests).
#[cfg(not(target_arch = "wasm32"))]
pub fn set_nav_cache_dir(g: &mut GameState, dir: Option<std::path::PathBuf>) {
    g.bots.nav_cache_dir_override = dir;
}

/// Injects an explicit [`ConfigStorage`] backend for `nav_cache` persistence (wasm32 / tests).
pub fn set_nav_cache_storage(g: &mut GameState, storage: Option<Box<dyn ConfigStorage + Send>>) {
    g.bots.nav_cache_storage = storage;
}

/// Returns `true` if the active navmesh was mounted from the `nav_cache` rather than VFS or
/// fresh generation.
pub fn nav_loaded_from_cache(g: &GameState) -> bool {
    g.bots.nav_loaded_from_cache
}

/// Clears the mounted navmesh so the next frame reloads it from VFS / `nav_cache` (for tests).
pub fn clear_nav_cache_mesh(g: &mut GameState) {
    g.bots.nav_mesh = None;
    g.bots.nav_map_name.clear();
    g.bots.nav_loaded_from_file = false;
    g.bots.nav_loaded_from_cache = false;
}

fn read_map_bsp_crc_and_len(vfs: &cs_vfs::Vfs, map_name: &str) -> Option<(u32, u32)> {
    let candidates = [
        format!("maps/{map_name}.bsp"),
        format!("cstrike/maps/{map_name}.bsp"),
    ];
    for path in candidates {
        if let Ok(raw) = vfs.read_bytes(&path)
            && let Some(crc) = cs_proto48::crypto::crc_map_bsp(&raw)
        {
            return Some((crc, u32::try_from(raw.len()).unwrap_or(u32::MAX)));
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_native_nav_cache_path(
    override_dir: Option<&std::path::Path>,
    map_name: &str,
    bsp_crc32: u32,
) -> Option<std::path::PathBuf> {
    let filename = cs_platform::xdg::nav_cache_filename(map_name, bsp_crc32)?;
    if let Some(dir) = override_dir {
        return Some(dir.join(filename));
    }
    cs_platform::xdg::nav_cache_path("cs16-rs", map_name, bsp_crc32)
}

fn try_load_nav_from_cache(g: &GameState, map_name: &str, bsp_crc32: u32) -> Option<NavMesh> {
    if let Some(storage) = g.bots.nav_cache_storage.as_deref()
        && let Some(bytes) = cs_platform::load_nav_cache_storage(storage, map_name, bsp_crc32)
    {
        match NavFile::parse(&bytes) {
            Ok(file) => return Some(NavMesh::from_nav_file(file)),
            Err(err) => {
                tracing::warn!(%err, map_name, "invalid cached .nav in ConfigStorage, regenerating");
            }
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(path) = resolve_native_nav_cache_path(
        g.bots.nav_cache_dir_override.as_deref(),
        map_name,
        bsp_crc32,
    ) && let Ok(bytes) = std::fs::read(&path)
    {
        match NavFile::parse(&bytes) {
            Ok(file) => return Some(NavMesh::from_nav_file(file)),
            Err(err) => {
                tracing::warn!(%err, path = %path.display(), "invalid cached .nav file, regenerating");
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    if g.bots.nav_cache_storage.is_none()
        && let Some(bytes) =
            cs_platform::load_nav_cache_storage(&cs_platform::WebLocalStorage, map_name, bsp_crc32)
        && let Ok(file) = NavFile::parse(&bytes)
    {
        return Some(NavMesh::from_nav_file(file));
    }
    None
}

fn save_nav_to_cache(g: &mut GameState, map_name: &str, bsp_crc32: u32, bytes: &[u8]) {
    if let Some(storage) = g.bots.nav_cache_storage.as_deref_mut() {
        if let Err(err) = cs_platform::save_nav_cache_storage(storage, map_name, bsp_crc32, bytes) {
            tracing::warn!(%err, map_name, "failed to save .nav into ConfigStorage nav_cache");
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(path) = resolve_native_nav_cache_path(
        g.bots.nav_cache_dir_override.as_deref(),
        map_name,
        bsp_crc32,
    ) {
        if let Some(parent) = path.parent()
            && let Err(err) = std::fs::create_dir_all(parent)
        {
            tracing::warn!(%err, path = %parent.display(), "failed to create nav_cache directory");
            return;
        }
        if let Err(err) = std::fs::write(&path, bytes) {
            tracing::warn!(%err, path = %path.display(), "failed to write cached .nav file");
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let mut store = cs_platform::WebLocalStorage;
        if let Err(err) =
            cs_platform::save_nav_cache_storage(&mut store, map_name, bsp_crc32, bytes)
        {
            tracing::warn!(%err, map_name, "failed to save .nav into WebLocalStorage nav_cache");
        }
    }
}

fn upgrade_loaded_nav_ladders(eng: &EngineApi<'_>, mesh: NavMesh) -> (NavMesh, bool) {
    if !mesh.ladders().is_empty() || eng.find_by_classname(None, "func_ladder").is_none() {
        return (mesh, false);
    }
    let mut file = mesh.to_nav_file();
    let linked = link_world_ladders_into_nav(&EngineNavWorld(eng), &mut file, GENERATION_STEP_SIZE);
    if linked == 0 {
        return (NavMesh::from_nav_file(file), false);
    }
    file.version = NAV_VERSION;
    (NavMesh::from_nav_file(file), true)
}

fn ensure_nav(g: &mut GameState, eng: &EngineApi<'_>) {
    let map_name = eng.map_name().to_string();
    if g.bots.nav_mesh.is_some() && g.bots.nav_map_name == map_name {
        return;
    }
    if let Some(vfs) = g.vfs.as_ref()
        && let Some(mesh) = try_load_nav_from_vfs(vfs, &map_name)
    {
        let (mesh, _) = upgrade_loaded_nav_ladders(eng, mesh);
        g.bots.nav_mesh = Some(mesh);
        g.bots.nav_map_name = map_name;
        g.bots.nav_loaded_from_file = true;
        g.bots.nav_loaded_from_cache = false;
        return;
    }
    let bsp_info = g
        .vfs
        .as_ref()
        .and_then(|vfs| read_map_bsp_crc_and_len(vfs, &map_name));
    if let Some((crc32, bsp_len)) = bsp_info
        && let Some(mesh) = try_load_nav_from_cache(g, &map_name, crc32)
    {
        let (mut mesh, upgraded) = upgrade_loaded_nav_ladders(eng, mesh);
        if upgraded {
            mesh.set_bsp_size(bsp_len);
            let mut file = mesh.to_nav_file();
            file.version = NAV_VERSION;
            file.bsp_size = bsp_len;
            if let Ok(bytes) = file.to_bytes() {
                save_nav_to_cache(g, &map_name, crc32, &bytes);
            }
        }
        g.bots.nav_mesh = Some(mesh);
        g.bots.nav_map_name = map_name;
        g.bots.nav_loaded_from_file = true;
        g.bots.nav_loaded_from_cache = true;
        return;
    }
    if !g.bots.settings.bot_nav_autogen {
        return;
    }
    let cfg = build_nav_config(eng, g.bots.settings.bot_quicksave, false);
    let mut mesh = generate_nav_mesh(&EngineNavWorld(eng), &cfg);
    if let Some((crc32, bsp_len)) = bsp_info {
        mesh.set_bsp_size(bsp_len);
        let mut file = mesh.to_nav_file();
        file.version = NAV_VERSION;
        file.bsp_size = bsp_len;
        if let Ok(bytes) = file.to_bytes() {
            save_nav_to_cache(g, &map_name, crc32, &bytes);
        }
    }
    g.bots.nav_mesh = Some(mesh);
    g.bots.nav_map_name = map_name;
    g.bots.nav_loaded_from_file = false;
    g.bots.nav_loaded_from_cache = false;
}

fn to_bot_team(team: Team) -> Option<BotTeam> {
    match team {
        Team::Terrorist => Some(BotTeam::Terrorist),
        Team::Ct => Some(BotTeam::CounterTerrorist),
        Team::Unassigned | Team::Spectator => None,
    }
}

fn to_bot_weapon(id: WeaponId) -> Option<BotWeapon> {
    Some(match id {
        WeaponId::P228 => BotWeapon::P228,
        WeaponId::Scout => BotWeapon::Scout,
        WeaponId::HeGrenade => BotWeapon::HeGrenade,
        WeaponId::Xm1014 => BotWeapon::Xm1014,
        WeaponId::C4 => BotWeapon::C4,
        WeaponId::Mac10 => BotWeapon::Mac10,
        WeaponId::Aug => BotWeapon::Aug,
        WeaponId::SmokeGrenade => BotWeapon::SmokeGrenade,
        WeaponId::Elite => BotWeapon::Elite,
        WeaponId::FiveSeven => BotWeapon::FiveSeven,
        WeaponId::Ump45 => BotWeapon::Ump45,
        WeaponId::Sg550 => BotWeapon::Sg550,
        WeaponId::Galil => BotWeapon::Galil,
        WeaponId::Famas => BotWeapon::Famas,
        WeaponId::Usp => BotWeapon::Usp,
        WeaponId::Glock18 | WeaponId::Glock => BotWeapon::Glock18,
        WeaponId::Awp => BotWeapon::Awp,
        WeaponId::Mp5n => BotWeapon::Mp5n,
        WeaponId::M249 => BotWeapon::M249,
        WeaponId::M3 => BotWeapon::M3,
        WeaponId::M4a1 => BotWeapon::M4a1,
        WeaponId::Tmp => BotWeapon::Tmp,
        WeaponId::G3sg1 => BotWeapon::G3sg1,
        WeaponId::Flashbang => BotWeapon::Flashbang,
        WeaponId::Deagle => BotWeapon::Deagle,
        WeaponId::Sg552 => BotWeapon::Sg552,
        WeaponId::Ak47 => BotWeapon::Ak47,
        WeaponId::Knife => BotWeapon::Knife,
        WeaponId::P90 => BotWeapon::P90,
        WeaponId::ShieldGun => BotWeapon::ShieldGun,
        WeaponId::None => return None,
    })
}

fn to_weapon_id(w: BotWeapon) -> WeaponId {
    match w {
        BotWeapon::Glock18 => WeaponId::Glock18,
        BotWeapon::Usp => WeaponId::Usp,
        BotWeapon::P228 => WeaponId::P228,
        BotWeapon::Deagle => WeaponId::Deagle,
        BotWeapon::FiveSeven => WeaponId::FiveSeven,
        BotWeapon::Elite => WeaponId::Elite,
        BotWeapon::M3 => WeaponId::M3,
        BotWeapon::Xm1014 => WeaponId::Xm1014,
        BotWeapon::Mac10 => WeaponId::Mac10,
        BotWeapon::Tmp => WeaponId::Tmp,
        BotWeapon::Mp5n => WeaponId::Mp5n,
        BotWeapon::Ump45 => WeaponId::Ump45,
        BotWeapon::P90 => WeaponId::P90,
        BotWeapon::Galil => WeaponId::Galil,
        BotWeapon::Famas => WeaponId::Famas,
        BotWeapon::Ak47 => WeaponId::Ak47,
        BotWeapon::M4a1 => WeaponId::M4a1,
        BotWeapon::Aug => WeaponId::Aug,
        BotWeapon::Sg552 => WeaponId::Sg552,
        BotWeapon::Scout => WeaponId::Scout,
        BotWeapon::Awp => WeaponId::Awp,
        BotWeapon::Sg550 => WeaponId::Sg550,
        BotWeapon::G3sg1 => WeaponId::G3sg1,
        BotWeapon::M249 => WeaponId::M249,
        BotWeapon::ShieldGun => WeaponId::ShieldGun,
        BotWeapon::HeGrenade => WeaponId::HeGrenade,
        BotWeapon::Flashbang => WeaponId::Flashbang,
        BotWeapon::SmokeGrenade => WeaponId::SmokeGrenade,
        BotWeapon::Knife => WeaponId::Knife,
        BotWeapon::C4 => WeaponId::C4,
    }
}

fn build_inventory_snapshot(p: &player::Player) -> CombatInventory {
    let read_slot = |slot_idx: usize| -> (Option<BotWeapon>, u16, u16) {
        let Some(item) = p.items[slot_idx].first() else {
            return (None, 0, 0);
        };
        let bw = to_bot_weapon(item.weapon.id);
        let clip = item.weapon.clip.max(0) as u16;
        let reserve = usize::try_from(item.weapon.primary_ammo_type)
            .ok()
            .and_then(|t| p.ammo.get(t).copied())
            .unwrap_or(0)
            .max(0) as u16;
        (bw, clip, reserve)
    };
    let (primary, primary_clip, primary_reserve) = read_slot(PRIMARY_WEAPON_SLOT);
    let (secondary, secondary_clip, secondary_reserve) = read_slot(PISTOL_SLOT);
    let active_weapon = p.active_item.and_then(to_bot_weapon);
    let ammo_of =
        |t: AmmoType| -> u8 { p.ammo.get(t as usize).copied().unwrap_or(0).clamp(0, 255) as u8 };
    CombatInventory {
        primary,
        primary_clip,
        primary_reserve,
        secondary,
        secondary_clip,
        secondary_reserve,
        active_weapon,
        has_knife: !p.items[KNIFE_SLOT].is_empty(),
        has_shield: p.owns_shield,
        shield_drawn: p.shield_drawn,
        he_count: ammo_of(AmmoType::HeGrenade),
        flash_count: ammo_of(AmmoType::Flashbang),
        smoke_count: ammo_of(AmmoType::SmokeGrenade),
    }
}

fn select_bot_profile_and_name(
    g: &mut GameState,
    eng: &EngineApi<'_>,
    requested_diff: Option<BotDifficulty>,
    requested_name: Option<&str>,
    team: Team,
) -> Option<(BotProfile, String)> {
    // `GetRandomProfile(difficulty, team)` (mp.dll `0x10032940`, called by the bot add command
    // `0x10022280`) with the team the bot will join (`Team = T | CT | ANY` of the profile).
    let profile_team = match team {
        Team::Terrorist => Some(cs_bot::profile::BotTeam::Terrorist),
        Team::Ct => Some(cs_bot::profile::BotTeam::CounterTerrorist),
        _ => None,
    };
    let diff = requested_diff.unwrap_or(g.bots.settings.bot_difficulty);
    let max_clients = usize::from(eng.max_clients());
    let prefix = g.bots.settings.bot_prefix.trim();
    let active_names: Vec<String> = (0..max_clients)
        .filter_map(|s| eng.client_key(s as u8, "name").map(str::to_string))
        .collect();
    let stripped_names: Vec<String> = active_names
        .iter()
        .map(|n| {
            if !prefix.is_empty() && n.starts_with(prefix) {
                n[prefix.len()..].trim().to_string()
            } else {
                n.clone()
            }
        })
        .collect();
    let used_refs: Vec<&str> = stripped_names.iter().map(String::as_str).collect();

    let strict = g.bots.profile_db_from_file;
    let profile = if let Some(req) = requested_name.filter(|s| !s.trim().is_empty()) {
        let found = g.bots.profile_db.find_by_name(req).cloned();
        if strict {
            // `Error - %s is already in the game.` / `Error - no profile for '%s' exists.`
            // (mp.dll `0x10022280`): no bot, and no invented profile.
            let p = found.filter(|p| p.is_valid_for_team(profile_team))?;
            if used_refs.iter().any(|u| u.eq_ignore_ascii_case(&p.name)) {
                return None;
            }
            p
        } else {
            found.unwrap_or_else(|| BotProfile::fallback(req, diff))
        }
    } else {
        let seed = u64::from(g.rng) ^ ((eng.time() * 1000.0) as u64);
        g.rng = g.rng.wrapping_add(1);
        if strict {
            // "All bot profiles at this difficulty level are in use.": no bot.
            g.bots
                .profile_db
                .pick_strict(diff, profile_team, &used_refs, seed)?
        } else {
            g.bots
                .profile_db
                .select_profile_for_team(diff, profile_team, &used_refs, seed)
        }
    };

    let base_name = requested_name
        .filter(|s| !s.trim().is_empty())
        .map_or_else(|| profile.name.clone(), ToString::to_string);

    let full_name = if prefix.is_empty() {
        base_name
    } else {
        format!("{prefix} {base_name}")
    };

    Some((profile, full_name))
}

/// Spawns one fake-client bot, joins a team + class, and queues it to spawn.
pub(crate) fn add_bot(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    team_pref: Option<Team>,
    arg1: Option<&str>,
    arg2: Option<&str>,
) -> Option<u8> {
    sync_settings_from_cvars(g, eng);
    if !g.bots.settings.bot_enable {
        return None;
    }

    let eff_team_pref = team_pref.or(match g.bots.settings.bot_join_team {
        BotJoinTeam::Terrorist => Some(Team::Terrorist),
        BotJoinTeam::CounterTerrorist => Some(Team::Ct),
        BotJoinTeam::Any => None,
    });

    // Support `bot_add [easy|normal|hard|expert] [name]` as well as `bot_add <name>`.
    let (req_diff, req_name) = match (arg1, arg2) {
        (Some(a1), Some(a2)) => (BotDifficulty::parse(a1), Some(a2)),
        (Some(a1), None) => match BotDifficulty::parse(a1) {
            Some(d) => (Some(d), None),
            None => (None, Some(a1)),
        },
        (None, _) => (None, None),
    };

    // Settle the team before creating the fake client so a full team costs no slot.
    let team = teams::bot_team_slot(g, eng, eff_team_pref)?;
    let (profile, chosen_name) = select_bot_profile_and_name(g, eng, req_diff, req_name, team)?;

    let slot = eng.create_fake_client(&chosen_name)?;
    player::put_in_server(g, eng, slot);

    if let Some(p) = g
        .players
        .get_mut(usize::from(slot))
        .and_then(Option::as_mut)
    {
        p.joining = JoinState::PickingTeam;
    }

    let choice = if team == Team::Terrorist {
        MENU_SLOT_TEAM_TERRORIST
    } else {
        MENU_SLOT_TEAM_CT
    };

    if !handle_menu_choose_team(g, eng, slot, choice) {
        eng.kick(slot, "Could not join team");
        return None;
    }

    let skin = if (1..=4).contains(&profile.skin) {
        i32::from(profile.skin)
    } else {
        g.random_range(1, 4)
    };
    handle_menu_choose_appearance(g, eng, slot, skin);

    let now = eng.time();
    let seed = u64::from(g.rng) ^ u64::from(slot);
    g.bots.slots[usize::from(slot)] = Some(BotSlot::new(now, profile, &g.bots.settings, seed));
    Some(slot)
}

/// Kicks matching bot(s): `"all"`/`None`, `"t"`, `"ct"`, or a bot's name.
pub(crate) fn kick_bots(g: &mut GameState, eng: &mut EngineApi<'_>, target: Option<&str>) -> usize {
    let filter = target.map(str::trim).filter(|s| !s.is_empty());
    let mut kicked = 0;
    let max_clients = usize::from(eng.max_clients());
    for slot in 0..max_clients.min(MAX_PLAYERS) {
        let slot_u8 = slot as u8;
        if !eng.is_fake_client(slot_u8) || g.bots.slots[slot].is_none() {
            continue;
        }
        let team = g.players[slot].as_ref().map(|p| p.team);
        let name = eng.client_key(slot_u8, "name").unwrap_or("");
        let matches = match filter {
            None => true,
            Some(f) if f.eq_ignore_ascii_case("all") => true,
            Some(f) if f.eq_ignore_ascii_case("t") => team == Some(Team::Terrorist),
            Some(f) if f.eq_ignore_ascii_case("ct") => team == Some(Team::Ct),
            Some(f) => name.eq_ignore_ascii_case(f),
        };
        if matches {
            eng.kick(slot_u8, "Kicked");
            kicked += 1;
        }
    }
    kicked
}

/// Slays matching living bot(s): `"all"`/`None`, `"t"`, `"ct"`, or a bot's name.
pub(crate) fn kill_bots(g: &mut GameState, eng: &mut EngineApi<'_>, target: Option<&str>) -> usize {
    let filter = target.map(str::trim).filter(|s| !s.is_empty());
    let mut killed = 0;
    let max_clients = usize::from(eng.max_clients());
    for slot in 0..max_clients.min(MAX_PLAYERS) {
        let slot_u8 = slot as u8;
        if !eng.is_fake_client(slot_u8) || g.bots.slots[slot].is_none() {
            continue;
        }
        let Some(p) = g.players[slot].as_ref() else {
            continue;
        };
        if !p.alive {
            continue;
        }
        let team = p.team;
        let name = eng.client_key(slot_u8, "name").unwrap_or("");
        let matches = match filter {
            None => true,
            Some(f) if f.eq_ignore_ascii_case("all") => true,
            Some(f) if f.eq_ignore_ascii_case("t") => team == Team::Terrorist,
            Some(f) if f.eq_ignore_ascii_case("ct") => team == Team::Ct,
            Some(f) => name.eq_ignore_ascii_case(f),
        };
        if matches {
            player::client_command(g, eng, slot_u8, &["kill".to_string()]);
            killed += 1;
        }
    }
    killed
}

fn maintain_quota(g: &mut GameState, eng: &mut EngineApi<'_>) {
    if !g.bots.settings.bot_enable {
        return;
    }
    let max_clients = usize::from(eng.max_clients()).min(MAX_PLAYERS);
    let mut humans = 0usize;
    let mut bots = 0usize;
    for (slot, player) in g.players.iter().enumerate().take(max_clients) {
        if player.is_none() {
            continue;
        }
        if eng.is_fake_client(slot as u8) {
            bots += 1;
        } else {
            humans += 1;
        }
    }

    if g.bots.settings.bot_join_after_player && humans == 0 {
        return;
    }

    let raw_quota = if g.bots.settings.bot_quota_match > 0.0 {
        ((humans as f32) * g.bots.settings.bot_quota_match)
            .round()
            .max(0.0) as usize
    } else {
        eng.cvar_f32("bot_quota").max(0.0) as usize
    };
    let desired = raw_quota.min(max_clients.saturating_sub(humans));

    if bots < desired {
        add_bot(g, eng, None, None, None);
    } else if bots > desired && (g.bots.settings.bot_auto_vacate || humans + bots > max_clients) {
        for slot in (0..max_clients).rev() {
            if eng.is_fake_client(slot as u8) && g.bots.slots[slot].is_some() {
                eng.kick(slot as u8, "Bot quota reduced");
                break;
            }
        }
    }
}

fn team_average_money(g: &GameState, team: Team) -> i32 {
    let mut sum = 0i32;
    let mut count = 0i32;
    for p in g.players.iter().flatten() {
        if p.team == team {
            sum += p.money;
            count += 1;
        }
    }
    if count > 0 { sum / count } else { 800 }
}

fn maybe_buy(g: &mut GameState, eng: &mut EngineApi<'_>, slot: usize, knife_only_arena: bool) {
    let Some(bot) = g.bots.slots[slot].as_ref() else {
        return;
    };
    if bot.done_buying {
        return;
    }
    let Some(p) = g.players[slot].as_ref() else {
        return;
    };
    let team_cant_buy = match p.team {
        Team::Ct => g.rules.ct_cant_buy(),
        Team::Terrorist => g.rules.t_cant_buy(),
        _ => true,
    };
    if team_cant_buy
        || knife_only_arena
        || g.bots.settings.weapon_restrictions.is_knives_only()
        || has_spawn_game_player_equip(eng)
    {
        if let Some(bot) = g.bots.slots[slot].as_mut() {
            bot.done_buying = true;
        }
        return;
    }
    if !p.alive || p.joining != JoinState::Joined || p.signals.state() & SIGNAL_BUY == 0 {
        return;
    }
    let Some(bot_team) = to_bot_team(p.team) else {
        return;
    };

    let inv = build_inventory_snapshot(p);
    let total_rounds = g.rules.total_rounds_played().max(0) as u32;
    let consecutive_losses = match p.team {
        Team::Ct => g.rules.economy().consecutive_ct_loses().max(0) as u32,
        Team::Terrorist => g.rules.economy().consecutive_terrorist_loses().max(0) as u32,
        _ => 0,
    };
    let team_avg_money = team_average_money(g, p.team);
    let seed = u64::from(g.rng) ^ ((eng.time() * 100.0) as u64).wrapping_add(slot as u64);

    let plan: BuyPlan = {
        let ctx = BuyContext {
            team: bot_team,
            money: p.money,
            round_number: total_rounds,
            consecutive_losses,
            team_avg_money,
            is_pistol_round: total_rounds == 0 && p.money <= 1000,
            is_bomb_map: g.rules.map_has_bomb_target(),
            is_vip_map: g.rules.map_has_vip_safety_zone(),
            is_vip: p.is_vip,
            has_primary: inv.primary,
            has_secondary: inv.secondary,
            has_shield: p.owns_shield,
            armor: p.armor,
            has_helmet: p.kevlar == player::ArmorType::VestHelm,
            has_defuser: p.has_defuser,
            he_count: inv.he_count,
            flash_count: inv.flash_count,
            smoke_count: inv.smoke_count,
            needs_primary_ammo: inv.primary.is_some(),
            needs_secondary_ammo: inv.secondary.is_some(),
            profile: &bot.profile,
            restrictions: &g.bots.settings.weapon_restrictions,
            seed,
        };
        decide_bot_buy(&ctx)
    };

    let slot_u8 = slot as u8;
    for item in &plan.items {
        player::client_command(g, eng, slot_u8, &[item.to_buy_command().to_string()]);
    }

    let now_primary = g.players[slot]
        .as_ref()
        .is_some_and(|p| p.has_primary || p.owns_shield);
    if let Some(bot) = g.bots.slots[slot].as_mut() {
        bot.buy_retries += 1;
        if plan.items.is_empty() || now_primary || bot.buy_retries >= 3 {
            bot.done_buying = true;
        }
    }
}

fn collect_entities_floor(
    eng: &EngineApi<'_>,
    brush_class: &str,
    point_class: Option<&str>,
) -> Vec<Vec3> {
    let mut out = Vec::new();
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, brush_class) {
        if let Some(v) = eng.ent(id) {
            out.push(zone_floor_point(v.absmin, v.absmax));
        }
        cursor = Some(id);
    }
    if let Some(pc) = point_class {
        let mut cursor = None;
        while let Some(id) = eng.find_by_classname(cursor, pc) {
            if let Some(v) = eng.ent(id) {
                out.push(v.origin);
            }
            cursor = Some(id);
        }
    }
    out
}

fn find_planted_c4(eng: &EngineApi<'_>, now_f32: f32) -> (Option<Vec3>, Option<f32>) {
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "grenade") {
        if let Some(ent) = eng.private::<Box<dyn GameEntity>>(id)
            && ent.is_planted_live_c4()
            && let Some(v) = eng.ent(id)
        {
            let center = if v.size.length_squared() > 0.0 {
                v.absmin + v.size * 0.5
            } else {
                v.origin
            };
            let rem = ent.c4_blow_time().map(|blow| (blow - now_f32).max(0.0));
            return (Some(center), rem);
        }
        cursor = Some(id);
    }
    (None, None)
}

/// The player currently defusing the planted C4 (`m_pBombDefuser`) and the seconds until that
/// defuse completes.
fn planted_c4_defuse(eng: &EngineApi<'_>, now_f32: f32) -> (Option<u32>, Option<f32>) {
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "grenade") {
        if let Some(ent) = eng.private::<Box<dyn GameEntity>>(id)
            && ent.is_planted_live_c4()
        {
            return (
                ent.c4_defuser().map(u32::from),
                ent.c4_defuse_end().map(|end| (end - now_f32).max(0.0)),
            );
        }
        cursor = Some(id);
    }
    (None, None)
}

fn find_dropped_c4(eng: &EngineApi<'_>) -> Option<Vec3> {
    for id in eng.entity_ids() {
        if let Some(ent) = eng.private::<Box<dyn GameEntity>>(id)
            && let Some(v) = eng.ent(id)
            && let Some(pos) = ent.dropped_bomb_origin(v.origin)
        {
            return Some(pos);
        }
    }
    None
}

/// An `ActiveGrenade` of a smoke grenade (mp.dll `0x100319F0`, made by `CGrenade::SG_Detonate`
/// `0x1007D2E0` with the grenade's origin): valid while the grenade entity exists
/// (`0x10031440`), and for 4 more seconds after it is gone (`0x100315C0`: type 9 sets the die
/// time to `gpGlobals->time + 4.0`).
#[derive(Debug, Clone, Copy)]
pub(crate) struct TrackedSmoke {
    entity: EdictId,
    center: Vec3,
    gone_at: Option<f32>,
}

/// How long a smoke cloud still blocks bots' sight after its grenade entity is gone.
const SMOKE_LINGER_SECS: f32 = 4.0;

/// `CCSBotManager::IsLineBlockedBySmoke` (`mp.dll` `0x10031B90`): updates the tracked active
/// smoke clouds from live `grenade` entities at `eng.time()` (including the 4 s post-removal
/// linger) and tests whether the segment `from..to` accumulates more than 80.5 units inside
/// smoke spheres of radius 115.0.
pub(crate) fn is_line_blocked_by_smoke(
    g: &mut GameState,
    eng: &EngineApi<'_>,
    from: Vec3,
    to: Vec3,
) -> bool {
    let clouds = track_smoke_clouds(g, eng, eng.time() as f32);
    cs_bot::tactics::segment_blocked_by_smoke(from, to, &clouds)
}

/// Updates the tracked smoke clouds from the grenade entities and returns the clouds that are
/// valid at `now`. The sphere sits on `m_vSmokeDetonate` itself (mp.dll `0x10031B90`).
fn track_smoke_clouds(g: &mut GameState, eng: &EngineApi<'_>, now: f32) -> Vec<SmokeCloud> {
    let mut live = Vec::new();
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "grenade") {
        if let Some(ent) = eng.private::<Box<dyn GameEntity>>(id)
            && let Some(origin) = ent.smoke_cloud_center()
        {
            live.push((id, origin));
        }
        cursor = Some(id);
    }
    advance_smoke_clouds(&mut g.bots.smoke_clouds, &live, now)
}

/// The bookkeeping of [`track_smoke_clouds`] on the list of smoking grenades `live` (entity and
/// detonation origin): new ones are tracked, one whose entity is gone starts its 4 s of
/// lingering, and a cloud past that is dropped.
fn advance_smoke_clouds(
    tracked: &mut Vec<TrackedSmoke>,
    live: &[(EdictId, Vec3)],
    now: f32,
) -> Vec<SmokeCloud> {
    for cloud in tracked.iter_mut() {
        let alive = live
            .iter()
            .any(|&(id, c)| id == cloud.entity && c == cloud.center);
        if !alive && cloud.gone_at.is_none() {
            cloud.gone_at = Some(now + SMOKE_LINGER_SECS);
        }
    }
    tracked.retain(|c| c.gone_at.is_none_or(|t| now <= t));
    for &(id, center) in live {
        if !tracked
            .iter()
            .any(|c| c.entity == id && c.center == center && c.gone_at.is_none())
        {
            tracked.push(TrackedSmoke {
                entity: id,
                center,
                gone_at: None,
            });
        }
    }
    tracked
        .iter()
        .map(|c| SmokeCloud {
            center: c.center,
            radius: cs_bot::tactics::SMOKE_SPHERE_RADIUS,
        })
        .collect()
}

fn collect_obstacles(eng: &EngineApi<'_>) -> PathObstacles {
    let mut obs = PathObstacles::default();
    for class in ["func_door", "func_door_rotating"] {
        let mut cursor = None;
        while let Some(id) = eng.find_by_classname(cursor, class) {
            if let Some(v) = eng.ent(id)
                && v.solid != SOLID_NOT
                && !(class == "func_door" && v.skin != 0)
            {
                obs.doors.push((v.absmin, v.absmax));
            }
            cursor = Some(id);
        }
    }
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "func_breakable") {
        if let Some(v) = eng.ent(id)
            && v.solid != SOLID_NOT
            && v.health > 0.0
            && (v.spawnflags & SF_BREAK_TRIGGER_ONLY) == 0
            && crate::entity::entity_takes_damage(eng, id)
        {
            obs.breakables.push((v.absmin, v.absmax));
        }
        cursor = Some(id);
    }
    obs
}

fn find_hostages(g: &GameState, eng: &EngineApi<'_>) -> Vec<TacticalHostage> {
    let mut out = Vec::new();
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "hostage_entity") {
        if let Some(e) = eng.private::<Box<dyn GameEntity>>(id)
            && e.is_hostage()
            && e.is_alive(eng, id)
            && !e.is_hostage_rescued()
            && let Some(v) = eng.ent(id)
        {
            out.push(TacticalHostage {
                id: u32::from(id.index),
                pos: v.origin,
                follower_id: e
                    .hostage_follower()
                    .and_then(|fid| player::player_slot(g, eng, fid))
                    .map(|s| s as u32),
                rescued: false,
            });
        }
        cursor = Some(id);
    }
    out
}

fn find_vip_pos(g: &GameState, eng: &EngineApi<'_>, max_clients: usize) -> Option<Vec3> {
    for (slot, slot_player) in g.players.iter().enumerate().take(max_clients) {
        if let Some(p) = slot_player.as_ref()
            && p.alive
            && p.is_vip
            && let Some(v) = eng.ent(eng.client_edict(slot as u8))
        {
            return Some(v.origin);
        }
    }
    None
}

fn gather_enemy_candidates(
    g: &GameState,
    eng: &EngineApi<'_>,
    my_slot: usize,
    my_team: Team,
    my_eye: Vec3,
    max_clients: usize,
) -> Vec<PerceivedEnemyCandidate> {
    let mut out = Vec::new();
    for (other, slot_player) in g.players.iter().enumerate().take(max_clients) {
        if other == my_slot {
            continue;
        }
        let Some(op) = slot_player.as_ref() else {
            continue;
        };
        if !op.alive || !op.team.plays() || op.team == my_team {
            continue;
        }
        let oid = eng.client_edict(other as u8);
        if let Some(ov) = eng.ent(oid)
            && ov.deadflag == DEAD_NO
            && (ov.flags & cs_engine::consts::FL_NOTARGET) == 0
        {
            let enemy_eye = ov.origin + ov.view_ofs;
            let aim = ov.origin.lerp(enemy_eye, 0.72);
            let has_los = eng
                .trace_line(my_eye, aim, MoveFilter::NoMonsters, None)
                .trace
                .fraction
                >= 1.0;
            out.push(PerceivedEnemyCandidate {
                id: other as u32,
                pos: ov.origin,
                eye: enemy_eye,
                vel: ov.velocity,
                has_los,
                has_primary: op.has_primary,
                is_vip: op.is_vip,
            });
        }
    }
    out
}

fn find_cover_spots_near(
    mesh: Option<&NavMesh>,
    origin: Vec3,
    focus_target: Vec3,
) -> Vec<TacticalSpot> {
    let Some(mesh) = mesh else {
        return Vec::new();
    };
    let flags = HidingSpotFlags::IN_COVER
        | HidingSpotFlags::GOOD_SNIPER_SPOT
        | HidingSpotFlags::IDEAL_SNIPER_SPOT;
    mesh.find_hiding_spots(origin, 1400.0, flags, None, true)
        .into_iter()
        .take(16)
        .map(|s| TacticalSpot {
            pos: s.pos,
            look_at: focus_target,
            is_sniper_spot: s
                .flags
                .intersects(HidingSpotFlags::GOOD_SNIPER_SPOT | HidingSpotFlags::IDEAL_SNIPER_SPOT),
            is_cover: s.flags.contains(HidingSpotFlags::IN_COVER),
        })
        .collect()
}

fn pickup_kind_from_model(model: &str) -> Option<GroundPickupKind> {
    let lower = model.trim().to_ascii_lowercase();
    let kind = match lower.as_str() {
        "models/w_p228.mdl" => GroundPickupKind::Weapon(BotWeapon::P228),
        "models/w_scout.mdl" => GroundPickupKind::Weapon(BotWeapon::Scout),
        "models/w_hegrenade.mdl" => GroundPickupKind::Weapon(BotWeapon::HeGrenade),
        "models/w_xm1014.mdl" => GroundPickupKind::Weapon(BotWeapon::Xm1014),
        "models/w_mac10.mdl" => GroundPickupKind::Weapon(BotWeapon::Mac10),
        "models/w_aug.mdl" => GroundPickupKind::Weapon(BotWeapon::Aug),
        "models/w_smokegrenade.mdl" => GroundPickupKind::Weapon(BotWeapon::SmokeGrenade),
        "models/w_elite.mdl" => GroundPickupKind::Weapon(BotWeapon::Elite),
        "models/w_fiveseven.mdl" => GroundPickupKind::Weapon(BotWeapon::FiveSeven),
        "models/w_ump45.mdl" => GroundPickupKind::Weapon(BotWeapon::Ump45),
        "models/w_sg550.mdl" => GroundPickupKind::Weapon(BotWeapon::Sg550),
        "models/w_galil.mdl" => GroundPickupKind::Weapon(BotWeapon::Galil),
        "models/w_famas.mdl" => GroundPickupKind::Weapon(BotWeapon::Famas),
        "models/w_usp.mdl" => GroundPickupKind::Weapon(BotWeapon::Usp),
        "models/w_glock18.mdl" => GroundPickupKind::Weapon(BotWeapon::Glock18),
        "models/w_awp.mdl" => GroundPickupKind::Weapon(BotWeapon::Awp),
        "models/w_mp5.mdl" => GroundPickupKind::Weapon(BotWeapon::Mp5n),
        "models/w_m249.mdl" => GroundPickupKind::Weapon(BotWeapon::M249),
        "models/w_m3.mdl" => GroundPickupKind::Weapon(BotWeapon::M3),
        "models/w_m4a1.mdl" => GroundPickupKind::Weapon(BotWeapon::M4a1),
        "models/w_tmp.mdl" => GroundPickupKind::Weapon(BotWeapon::Tmp),
        "models/w_g3sg1.mdl" => GroundPickupKind::Weapon(BotWeapon::G3sg1),
        "models/w_flashbang.mdl" => GroundPickupKind::Weapon(BotWeapon::Flashbang),
        "models/w_deagle.mdl" => GroundPickupKind::Weapon(BotWeapon::Deagle),
        "models/w_sg552.mdl" => GroundPickupKind::Weapon(BotWeapon::Sg552),
        "models/w_ak47.mdl" => GroundPickupKind::Weapon(BotWeapon::Ak47),
        "models/w_p90.mdl" => GroundPickupKind::Weapon(BotWeapon::P90),
        "models/w_kevlar.mdl" => GroundPickupKind::Kevlar,
        "models/w_assault.mdl" => GroundPickupKind::AssaultSuit,
        _ => return None,
    };
    Some(kind)
}

fn has_spawn_game_player_equip(eng: &EngineApi<'_>) -> bool {
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "game_player_equip") {
        if eng.ent(id).is_some_and(|v| (v.spawnflags & 1) == 0) {
            return true;
        }
        cursor = Some(id);
    }
    false
}

fn collect_ground_pickups(eng: &EngineApi<'_>) -> Vec<GroundPickup> {
    let mut out = Vec::new();
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "armoury_entity") {
        if let Some(v) = eng.ent(id)
            && (v.effects & EF_NODRAW) == 0
            && let Some(kind) = pickup_kind_from_model(&v.model)
        {
            out.push(GroundPickup {
                pos: v.origin,
                kind,
            });
        }
        cursor = Some(id);
    }
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "weaponbox") {
        if let Some(ent) = eng.private::<Box<dyn GameEntity>>(id)
            && !ent.is_dropped_bomb()
            && let Some(v) = eng.ent(id)
            && (v.effects & EF_NODRAW) == 0
            && let Some(kind) = pickup_kind_from_model(&v.model)
        {
            out.push(GroundPickup {
                pos: v.origin,
                kind,
            });
        }
        cursor = Some(id);
    }
    out
}

fn reachable_pickups_for_bot(
    pickups: &[GroundPickup],
    mesh: Option<&NavMesh>,
    obstacles: &PathObstacles,
    origin: Vec3,
    profile: &BotProfile,
    scratch: &mut PathScratch,
) -> Vec<GroundPickup> {
    let Some(mesh) = mesh.filter(|m| !m.areas().is_empty()) else {
        return pickups.to_vec();
    };
    let mut ranked: Vec<(f32, GroundPickup)> = pickups
        .iter()
        .copied()
        .map(|p| {
            let score = f32::from(p.kind.base_priority(profile)) * 20.0 - origin.distance(p.pos);
            (score, p)
        })
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0));

    let params = PathCostParams::default();
    let mut reachable = Vec::new();
    for (_, pickup) in ranked.into_iter().take(12) {
        if find_path_with_scratch(mesh, origin, pickup.pos, &params, obstacles, scratch).is_some() {
            reachable.push(pickup);
        }
    }
    reachable
}

fn select_desired_weapon(g: &mut GameState, eng: &mut EngineApi<'_>, slot: u8, cmd: &BotCmd) {
    let Some(p) = g.players.get(usize::from(slot)).and_then(Option::as_ref) else {
        return;
    };
    if cmd.want_c4 && p.has_c4 {
        if p.active_item != Some(WeaponId::C4) {
            player::client_command(g, eng, slot, &["weapon_c4".to_string()]);
        }
        return;
    }
    if let Some(desired) = cmd.desired_weapon {
        let wid = if desired == BotWeapon::ShieldGun {
            p.items[PISTOL_SLOT]
                .first()
                .or_else(|| p.items[KNIFE_SLOT].first())
                .map(|i| i.weapon.id)
        } else {
            Some(to_weapon_id(desired))
        };
        if let Some(id) = wid
            && p.active_item != Some(id)
            && p.items.iter().flatten().any(|i| i.weapon.id == id)
            && let Some(info) = item_info(id)
        {
            player::client_command(g, eng, slot, &[info.name.to_string()]);
            return;
        }
    }
    if matches!(p.active_item, Some(WeaponId::C4) | None) {
        let best = p.items[PRIMARY_WEAPON_SLOT]
            .first()
            .or_else(|| p.items[PISTOL_SLOT].first())
            .or_else(|| p.items[KNIFE_SLOT].first())
            .map(|item| item.weapon.id);
        if let Some(id) = best
            && p.active_item != Some(id)
            && let Some(info) = item_info(id)
        {
            player::client_command(g, eng, slot, &[info.name.to_string()]);
        }
    }
}

fn encode_buttons(cmd: &BotCmd) -> u16 {
    let mut b = 0i32;
    if cmd.forward > 0.1 {
        b |= IN_FORWARD;
    } else if cmd.forward < -0.1 {
        b |= IN_BACK;
    }
    if cmd.right > 0.1 {
        b |= IN_MOVERIGHT;
    } else if cmd.right < -0.1 {
        b |= IN_MOVELEFT;
    }
    if cmd.attack {
        b |= IN_ATTACK;
    }
    if cmd.secondary_attack {
        b |= IN_ATTACK2;
    }
    if cmd.jump {
        b |= IN_JUMP;
    }
    if cmd.duck {
        b |= IN_DUCK;
    }
    if cmd.use_key {
        b |= IN_USE;
    }
    if cmd.reload {
        b |= IN_RELOAD;
    }
    b as u16
}

fn world_dir_to_move(dir_xy: glam::Vec2, yaw_deg: f32) -> (f32, f32) {
    let len = dir_xy.length();
    if len < 1e-3 {
        return (0.0, 0.0);
    }
    let d = dir_xy / len;
    let rad = yaw_deg.to_radians();
    let (sy, cy) = (rad.sin(), rad.cos());
    let fwd = glam::Vec2::new(cy, sy);
    let right = glam::Vec2::new(sy, -cy);
    (d.dot(fwd).clamp(-1.0, 1.0), d.dot(right).clamp(-1.0, 1.0))
}

fn string_pull_engine_path(mesh: &NavMesh, eng: &EngineApi<'_>, path: &mut NavPath) {
    if path.waypoints.len() < 3 {
        return;
    }
    let is_pullable = |w: &cs_bot::path::PathWaypoint| {
        w.action == PathAction::Walk
            && !w.has_door
            && !w.has_breakable
            && !matches!(
                w.traverse,
                cs_bot::path::TraverseKind::JumpDown(_)
                    | cs_bot::path::TraverseKind::Jump
                    | cs_bot::path::TraverseKind::LadderUp
                    | cs_bot::path::TraverseKind::LadderDown
            )
    };

    let mut pulled = Vec::with_capacity(path.waypoints.len());
    let mut anchor = 0usize;
    pulled.push(path.waypoints[0].clone());

    while anchor + 1 < path.waypoints.len() {
        let mut furthest = anchor + 1;
        for cand in (anchor + 2)..path.waypoints.len() {
            let mid = &path.waypoints[cand - 1];
            let target = &path.waypoints[cand];
            if !is_pullable(mid) || !is_pullable(target) {
                break;
            }
            let a = path.waypoints[anchor].pos;
            let b = target.pos;
            let clear_los = eng
                .trace_line(
                    a + Vec3::new(0.0, 0.0, 22.0),
                    b + Vec3::new(0.0, 0.0, 22.0),
                    MoveFilter::NoMonsters,
                    None,
                )
                .trace
                .fraction
                >= 1.0
                && eng
                    .trace_line(
                        a + Vec3::new(0.0, 0.0, 54.0),
                        b + Vec3::new(0.0, 0.0, 54.0),
                        MoveFilter::NoMonsters,
                        None,
                    )
                    .trace
                    .fraction
                    >= 1.0;
            if !clear_los {
                break;
            }
            let dist = a.distance(b);
            let steps = ((dist / 24.0).ceil() as usize).max(2);
            let mut corridor_ok = true;
            for i in 0..=steps {
                let t = i as f32 / steps as f32;
                let p = a.lerp(b, t);
                let Some(idx) = mesh.get_nav_area(p + Vec3::new(0.0, 0.0, 12.0), 48.0) else {
                    corridor_ok = false;
                    break;
                };
                let area = &mesh.areas()[idx];
                if area.attributes.contains(NavAttribute::PRECISE)
                    || area.attributes.contains(NavAttribute::JUMP)
                    || area.attributes.contains(NavAttribute::CROUCH)
                    || mesh.is_area_blocked(idx)
                    || (area.z_at(p.x, p.y) - p.z).abs() > 36.0
                {
                    corridor_ok = false;
                    break;
                }
            }
            if corridor_ok {
                furthest = cand;
            } else {
                break;
            }
        }
        pulled.push(path.waypoints[furthest].clone());
        anchor = furthest;
    }

    path.waypoints = pulled;
}

#[allow(clippy::too_many_arguments)]
fn replan_path_if_needed(
    bot: &mut BotSlot,
    mesh: Option<&NavMesh>,
    eng: &EngineApi<'_>,
    obstacles: &PathObstacles,
    origin: Vec3,
    goal: Vec3,
    my_team: BotTeam,
    now: f64,
    scratch: &mut PathScratch,
) {
    let Some(mesh) = mesh.filter(|m| !m.areas().is_empty()) else {
        bot.path = None;
        bot.path_wp_idx = 0;
        bot.path_goal = Some(goal);
        return;
    };

    let need_replan = bot.path.is_none()
        || bot
            .path_goal
            .is_none_or(|g| g.distance_squared(goal) > 64.0 * 64.0)
        || now >= bot.path_replan_time;

    if need_replan {
        let params = PathCostParams {
            team: usize::from(my_team == BotTeam::CounterTerrorist),
            now,
            danger_weight: 150.0 * (1.0 - bot.profile.aggression * 0.5),
            ..PathCostParams::default()
        };
        if let Some(mut p) = find_path_with_scratch(mesh, origin, goal, &params, obstacles, scratch)
        {
            string_pull_engine_path(mesh, eng, &mut p);
            bot.path_wp_idx = usize::from(p.waypoints.len() > 1);
            bot.path = Some(p);
        } else {
            bot.path = None;
            bot.path_wp_idx = 0;
        }
        bot.path_goal = Some(goal);
        bot.path_replan_time = now + 1.0;
    }
}

/// Computes a smooth look-ahead target point ~160 units forward along the active nav path
/// (`CCSBot::UpdateLookAround`) so navigating bots smoothly turn into corners instead of staring
/// downward at the nearest floor node.
fn path_look_ahead_point(path: Option<&NavPath>, wp_idx: usize, origin: Vec3) -> Option<Vec3> {
    let path = path?;
    if path.waypoints.is_empty() {
        return None;
    }
    let start_idx = wp_idx.min(path.waypoints.len() - 1);
    let mut prev = origin;
    let mut remain = 160.0_f32;
    for wp in &path.waypoints[start_idx..] {
        let seg = wp.pos - prev;
        let len = seg.length();
        if len >= remain && len > 1e-3 {
            let pt = prev + seg * (remain / len);
            return Some(pt + Vec3::new(0.0, 0.0, 48.0));
        }
        remain -= len;
        prev = wp.pos;
    }
    path.waypoints
        .last()
        .map(|w| w.pos + Vec3::new(0.0, 0.0, 48.0))
}

/// Lateral whisker/feeler obstacle reflex (`CCSBot::FeelerReflexAdjustment`, `cs_bot_pathfind.cpp`).
///
/// Casts left/right forward feelers around the bot's hull (`±19u` lateral offset, `42u` forward)
/// to steer smoothly around doorframes, crates, and corners without zig-zagging, and detects low
/// climbable obstacles (`18..58u`) that require a jump / crouch-jump.
fn feeler_reflex_adjustment(
    eng: &EngineApi<'_>,
    self_edict: cs_engine::EdictId,
    origin: Vec3,
    ducking: bool,
    dir_xy: glam::Vec2,
) -> (glam::Vec2, bool) {
    let len = dir_xy.length();
    if len < 1e-3 {
        return (glam::Vec2::ZERO, false);
    }
    let fwd = dir_xy / len;
    let right = glam::Vec2::new(fwd.y, -fwd.x);
    let feeler_z = if ducking { 12.0 } else { 22.0 };
    let lateral = 19.0_f32;
    let reach = 42.0_f32;

    let left_start = origin + Vec3::new(-right.x * lateral, -right.y * lateral, feeler_z);
    let left_end = left_start + Vec3::new(fwd.x * reach, fwd.y * reach, 0.0);
    let right_start = origin + Vec3::new(right.x * lateral, right.y * lateral, feeler_z);
    let right_end = right_start + Vec3::new(fwd.x * reach, fwd.y * reach, 0.0);

    let left_tr = eng
        .trace_line(
            left_start,
            left_end,
            MoveFilter::NoMonsters,
            Some(self_edict),
        )
        .trace;
    let right_tr = eng
        .trace_line(
            right_start,
            right_end,
            MoveFilter::NoMonsters,
            Some(self_edict),
        )
        .trace;

    let left_hit = left_tr.fraction < 1.0 || left_tr.start_solid;
    let right_hit = right_tr.fraction < 1.0 || right_tr.start_solid;

    let mut adjust = glam::Vec2::ZERO;
    if left_hit && !right_hit {
        let strength = (1.0 - left_tr.fraction).clamp(0.25, 1.0) * 0.90;
        adjust = right * strength;
    } else if right_hit && !left_hit {
        let strength = (1.0 - right_tr.fraction).clamp(0.25, 1.0) * 0.90;
        adjust = -right * strength;
    }

    // Detect low climbable crate/step between knee (`+18.5u`) and head (`+54u`) clearance.
    let mut want_climb_jump = false;
    if (left_hit || right_hit) && !ducking {
        let low_start = origin + Vec3::new(0.0, 0.0, 18.5);
        let low_end = low_start + Vec3::new(fwd.x * 36.0, fwd.y * 36.0, 0.0);
        let high_start = origin + Vec3::new(0.0, 0.0, 54.0);
        let high_end = high_start + Vec3::new(fwd.x * 36.0, fwd.y * 36.0, 0.0);
        let low_tr = eng
            .trace_line(low_start, low_end, MoveFilter::NoMonsters, Some(self_edict))
            .trace;
        let high_tr = eng
            .trace_line(
                high_start,
                high_end,
                MoveFilter::NoMonsters,
                Some(self_edict),
            )
            .trace;
        if (low_tr.fraction < 0.85 || low_tr.start_solid)
            && high_tr.fraction >= 1.0
            && !high_tr.start_solid
        {
            want_climb_jump = true;
        }
    }

    (adjust, want_climb_jump)
}

/// Smooth repulsion vector away from nearby alive teammates so bots fan smoothly through
/// spawn exits and doorways instead of clumping or locking shoulders.
fn teammate_separation(
    g: &GameState,
    eng: &EngineApi<'_>,
    self_slot: usize,
    my_team: Team,
    origin: Vec3,
    max_clients: usize,
) -> glam::Vec2 {
    let mut push = glam::Vec2::ZERO;
    for (other, slot_player) in g.players.iter().enumerate().take(max_clients) {
        if other == self_slot {
            continue;
        }
        let Some(op) = slot_player.as_ref() else {
            continue;
        };
        if !op.alive || op.team != my_team {
            continue;
        }
        let Some(ov) = eng.ent(eng.client_edict(other as u8)) else {
            continue;
        };
        if (ov.origin.z - origin.z).abs() > 48.0 {
            continue;
        }
        let delta = (origin - ov.origin).truncate();
        let dist_sq = delta.length_squared();
        if dist_sq > 1.0 && dist_sq < 46.0 * 46.0 {
            let dist = dist_sq.sqrt();
            let weight = ((46.0 - dist) / 46.0) * 0.70;
            push += (delta / dist) * weight;
        }
    }
    push
}

fn point_to_aabb_distance(p: Vec3, lo: Vec3, hi: Vec3) -> f32 {
    let gap = |c: f32, a: f32, b: f32| {
        if c < a {
            a - c
        } else if c > b {
            c - b
        } else {
            0.0
        }
    };
    let dx = gap(p.x, lo.x, hi.x);
    let dy = gap(p.y, lo.y, hi.y);
    let dz = gap(p.z, lo.z, hi.z);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

fn compute_flash_alpha(p: &player::Player, now_f32: f32) -> f32 {
    let hold_end = p.blind_start_time + p.blind_hold_time;
    let fade_end = (hold_end + p.blind_fade_time).max(p.blind_until_time);
    if now_f32 >= fade_end {
        return 0.0;
    }
    let base_alpha = if p.blind_alpha > 0 {
        p.blind_alpha as f32
    } else if now_f32 < p.blind_until_time {
        255.0
    } else {
        0.0
    };
    if base_alpha <= 0.0 {
        return 0.0;
    }
    let effective = if now_f32 <= hold_end || p.blind_fade_time <= 0.001 {
        base_alpha
    } else {
        base_alpha * ((fade_end - now_f32) / p.blind_fade_time).clamp(0.0, 1.0)
    };
    (effective / 255.0).clamp(0.0, 1.0)
}

fn find_touching_func_ladder(
    eng: &EngineApi<'_>,
    origin: Vec3,
    ducking: bool,
) -> Option<(Vec3, Vec3)> {
    let half_z = if ducking { 18.0 } else { 36.0 };
    let p_min = origin - Vec3::new(20.0, 20.0, half_z + 2.0);
    let p_max = origin + Vec3::new(20.0, 20.0, half_z + 2.0);
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, "func_ladder") {
        if let Some(v) = eng.ent(id)
            && v.absmin.x <= p_max.x
            && v.absmax.x >= p_min.x
            && v.absmin.y <= p_max.y
            && v.absmax.y >= p_min.y
            && v.absmin.z <= p_max.z
            && v.absmax.z >= p_min.z
        {
            return Some((v.absmin, v.absmax));
        }
        cursor = Some(id);
    }
    None
}

/// Probes ahead along the bot's steering vector for a closed/stationary usable door
/// (`func_door` with `SF_DOOR_USE_ONLY`, or closed `func_door_rotating`).
fn find_blocking_door(
    eng: &EngineApi<'_>,
    self_edict: EdictId,
    origin: Vec3,
    eye: Vec3,
    dir_xy: glam::Vec2,
    last_used_door: Option<(EdictId, f64)>,
    now: f64,
) -> Option<(EdictId, Vec3, f32, bool)> {
    let fwd = dir_xy.normalize_or_zero();
    let mut best: Option<(EdictId, Vec3, f32, bool)> = None;
    let check_door = |id: EdictId, best: &mut Option<(EdictId, Vec3, f32, bool)>| {
        if let Some((prev_id, used_at)) = last_used_door
            && prev_id == id
            && now - used_at < 1.2
        {
            return;
        }
        let Some(v) = eng.ent(id) else {
            return;
        };
        if v.solid == SOLID_NOT {
            return;
        }
        let is_rot = v.classname == "func_door_rotating";
        let is_slide = v.classname == "func_door" && v.skin == 0;
        if !is_rot && !is_slide {
            return;
        }
        let is_use_only = (v.spawnflags & SF_DOOR_USE_ONLY) != 0;
        if !is_use_only && !is_rot {
            return;
        }
        // Skip doors already swinging/sliding open so we never toggle them back shut.
        if v.velocity.length_squared() > 1.0 || v.avelocity.length_squared() > 1.0 {
            return;
        }
        let center = v.absmin + v.size * 0.5;
        let dist_box = point_to_aabb_distance(origin, v.absmin, v.absmax);
        if dist_box > 96.0 {
            return;
        }
        if fwd.length_squared() > 0.01 {
            let to_door = (center - origin).truncate().normalize_or_zero();
            if to_door.dot(fwd) < 0.25 && dist_box > 28.0 {
                return;
            }
        }
        if best.is_none_or(|(_, _, bd, _)| dist_box < bd) {
            *best = Some((id, center, dist_box, is_use_only));
        }
    };

    if fwd.length_squared() > 0.01 {
        let step = Vec3::new(fwd.x * 72.0, fwd.y * 72.0, 0.0);
        for start in [origin + Vec3::new(0.0, 0.0, 24.0), eye] {
            let tr = eng.trace_line(
                start,
                start + step,
                MoveFilter::NoMonsters,
                Some(self_edict),
            );
            if let Some(hit_id) = tr.ent {
                check_door(hit_id, &mut best);
            }
        }
    }
    for class in ["func_door", "func_door_rotating"] {
        let mut cursor = None;
        while let Some(id) = eng.find_by_classname(cursor, class) {
            check_door(id, &mut best);
            cursor = Some(id);
        }
    }
    best
}

/// Probes ahead along the current nav segment for a damageable blocking `func_breakable`
/// (excluding `SF_BREAK_TRIGGER_ONLY = 1` and unbreakable glass).
fn find_blocking_breakable(
    eng: &EngineApi<'_>,
    self_edict: EdictId,
    origin: Vec3,
    eye: Vec3,
    target_pos: Vec3,
    wp_has_breakable: bool,
) -> Option<(EdictId, Vec3, f32)> {
    let seg = target_pos - origin;
    let seg_len = seg.length();
    let probe_len = seg_len.clamp(32.0, 140.0);
    let dir_xy = seg.truncate().normalize_or_zero();
    let probe_delta = if seg_len > 1.0 {
        (seg / seg_len) * probe_len
    } else {
        Vec3::new(dir_xy.x * probe_len, dir_xy.y * probe_len, 0.0)
    };

    let is_valid_breakable = |id: EdictId| -> Option<(EdictId, Vec3, f32)> {
        let v = eng.ent(id)?;
        if v.classname != "func_breakable"
            || v.solid == SOLID_NOT
            || v.health <= 0.0
            || (v.spawnflags & SF_BREAK_TRIGGER_ONLY) != 0
            || !crate::entity::entity_takes_damage(eng, id)
        {
            return None;
        }
        let center = (v.absmin + v.absmax) * 0.5;
        let dist_box = point_to_aabb_distance(origin, v.absmin, v.absmax);
        Some((id, center, dist_box))
    };

    for z_off in [12.0_f32, 26.0, (eye.z - origin.z).max(16.0)] {
        let start = Vec3::new(origin.x, origin.y, origin.z + z_off);
        let end = start + Vec3::new(probe_delta.x, probe_delta.y, 0.0);
        let tr = eng.trace_line(start, end, MoveFilter::NoMonsters, Some(self_edict));
        if let Some(hit_id) = tr.ent
            && let Some(found) = is_valid_breakable(hit_id)
        {
            return Some(found);
        }
    }

    if wp_has_breakable {
        let mut best: Option<(EdictId, Vec3, f32)> = None;
        let mut cursor = None;
        while let Some(id) = eng.find_by_classname(cursor, "func_breakable") {
            if let Some(found @ (_, center, dist_box)) = is_valid_breakable(id)
                && dist_box < 140.0
            {
                let to_brk = (center - origin).truncate().normalize_or_zero();
                if (dir_xy.length_squared() < 0.01 || to_brk.dot(dir_xy) > 0.25 || dist_box < 36.0)
                    && best.is_none_or(|(_, _, bd)| dist_box < bd)
                {
                    best = Some(found);
                }
            }
            cursor = Some(id);
        }
        return best;
    }

    None
}

struct SteerResult {
    fwd: f32,
    right: f32,
    duck: bool,
    jump: bool,
    on_ladder_path: bool,
    ladder_look: Option<(f32, f32)>,
    steer_target: Vec3,
    steer_dir_xy: glam::Vec2,
    wp_has_breakable: bool,
}

/// Continuous 100 Hz path steering (`CCSBot::MaintainPath`) projecting world steering + amortized
/// 30 Hz feeler reflex + teammate separation + 3D ladder climb + wiggle onto `(forward, right)`.
#[allow(clippy::too_many_arguments)]
fn steer_path_100hz(
    bot: &mut BotSlot,
    mesh: Option<&NavMesh>,
    eng: &EngineApi<'_>,
    self_edict: EdictId,
    origin: Vec3,
    ducking: bool,
    yaw_deg: f32,
    now: f64,
    teammate_push: glam::Vec2,
    on_ladder: bool,
    touching_ladder: Option<(Vec3, Vec3)>,
) -> SteerResult {
    let Some(goal) = bot.move_goal else {
        return SteerResult {
            fwd: 0.0,
            right: 0.0,
            duck: false,
            jump: false,
            on_ladder_path: on_ladder,
            ladder_look: None,
            steer_target: origin,
            steer_dir_xy: glam::Vec2::ZERO,
            wp_has_breakable: false,
        };
    };

    if !on_ladder
        && origin.truncate().distance(goal.truncate()) < 22.0
        && (origin.z - goal.z).abs() < 48.0
    {
        return SteerResult {
            fwd: 0.0,
            right: 0.0,
            duck: false,
            jump: false,
            on_ladder_path: false,
            ladder_look: None,
            steer_target: goal,
            steer_dir_xy: glam::Vec2::ZERO,
            wp_has_breakable: false,
        };
    }

    let feet_z = origin.z - if ducking { 18.0 } else { 36.0 };

    // 1. Advance reached waypoints (NEVER skip a LadderTraverse waypoint by 2D bottom distance!).
    if let Some(path) = bot.path.as_ref() {
        while bot.path_wp_idx + 1 < path.waypoints.len() {
            let wp = &path.waypoints[bot.path_wp_idx];
            match wp.action {
                PathAction::LadderTraverse {
                    ladder_idx,
                    ascending,
                    ..
                } => {
                    let ladder = mesh.and_then(|m| m.ladder(ladder_idx));
                    let completed = if ascending {
                        let top_z = ladder
                            .map(|l| l.top.z)
                            .or_else(|| touching_ladder.map(|(_, mx)| mx.z))
                            .unwrap_or(goal.z);
                        !on_ladder && feet_z >= top_z - 12.0
                    } else {
                        let bot_z = ladder
                            .map(|l| l.bottom.z)
                            .or_else(|| touching_ladder.map(|(mn, _)| mn.z))
                            .unwrap_or(goal.z);
                        !on_ladder && feet_z <= bot_z + 18.0
                    };
                    if completed {
                        bot.path_wp_idx += 1;
                    } else {
                        break;
                    }
                }
                _ => {
                    if origin.truncate().distance(wp.pos.truncate()) <= 34.0
                        && (origin.z - wp.pos.z).abs() < 64.0
                    {
                        bot.path_wp_idx += 1;
                    } else {
                        break;
                    }
                }
            }
        }
    }

    // 2. Active 3D ladder traversal (planned LadderTraverse waypoint OR direct func_ladder contact).
    let planned_ladder = bot.path.as_ref().and_then(|path| {
        let wp = path.waypoints.get(bot.path_wp_idx)?;
        if let PathAction::LadderTraverse {
            ladder_idx,
            ascending,
            dir,
            ..
        } = wp.action
        {
            let dismount = path
                .waypoints
                .get(bot.path_wp_idx + 1)
                .map(|n| n.pos)
                .unwrap_or(goal);
            Some((ladder_idx, ascending, dir, dismount))
        } else {
            None
        }
    });

    if planned_ladder.is_some() || on_ladder {
        let (ascending, ladder_xy, into_xy, top_z, bottom_z, dismount_pos) =
            if let Some((l_idx, asc, dir, dismount)) = planned_ladder {
                let ladder = mesh.and_then(|m| m.ladder(l_idx));
                let l_xy = touching_ladder
                    .map(|(mn, mx)| ((mn + mx) * 0.5).truncate())
                    .or_else(|| ladder.map(|l| l.bottom.truncate()))
                    .unwrap_or(goal.truncate());
                let t_z = ladder
                    .map(|l| l.top.z)
                    .or_else(|| touching_ladder.map(|(_, mx)| mx.z))
                    .unwrap_or(dismount.z);
                let b_z = ladder
                    .map(|l| l.bottom.z)
                    .or_else(|| touching_ladder.map(|(mn, _)| mn.z))
                    .unwrap_or(origin.z - 128.0);
                let into = dir.opposite().to_vec2();
                (asc, l_xy, into, t_z, b_z, dismount)
            } else {
                let (l_xy, t_z, b_z) = if let Some((mn, mx)) = touching_ladder {
                    (((mn + mx) * 0.5).truncate(), mx.z, mn.z)
                } else {
                    (goal.truncate(), goal.z, goal.z - 128.0)
                };
                let into = (l_xy - origin.truncate()).normalize_or_zero();
                let into = if into.length_squared() > 0.01 {
                    into
                } else {
                    (goal - origin).truncate().normalize_or_zero()
                };
                let asc = goal.z >= origin.z - 16.0;
                (asc, l_xy, into, t_z, b_z, goal)
            };

        let into_yaw = into_xy.y.atan2(into_xy.x).to_degrees().rem_euclid(360.0);
        // Gently bias yaw by up to ±12° toward ladder centerline so we stay centered without
        // pressing IN_MOVELEFT/IN_MOVERIGHT (which blast at full 200 u/s in PM_LadderMove).
        let right_vec = glam::Vec2::new(into_xy.y, -into_xy.x);
        let lateral_off = (ladder_xy - origin.truncate()).dot(right_vec);
        let center_bias_deg = (-lateral_off * 0.6).clamp(-12.0, 12.0);
        let climb_yaw = (into_yaw + center_bias_deg).rem_euclid(360.0);

        let (target_yaw, target_pitch, fwd, right, steer_target) = if ascending {
            if feet_z < top_z + 2.0 {
                if !on_ladder {
                    let approach_dir = (ladder_xy - origin.truncate()).normalize_or_zero();
                    let ay = approach_dir
                        .y
                        .atan2(approach_dir.x)
                        .to_degrees()
                        .rem_euclid(360.0);
                    let (pf, pr) = world_dir_to_move(approach_dir, yaw_deg);
                    (
                        ay,
                        -35.0,
                        pf,
                        pr,
                        Vec3::new(ladder_xy.x, ladder_xy.y, origin.z),
                    )
                } else {
                    // On ladder ascending: look -60° up facing the ladder normal + IN_FORWARD ONLY!
                    let yaw_ok = angle_diff(yaw_deg, climb_yaw).abs() < 65.0;
                    let f = if yaw_ok { 1.0 } else { 0.0 };
                    (
                        climb_yaw,
                        -60.0,
                        f,
                        0.0,
                        Vec3::new(ladder_xy.x, ladder_xy.y, top_z),
                    )
                }
            } else {
                // Feet reached/cleared top ledge: step cleanly forward onto the top ledge!
                let dis_dir = (dismount_pos - origin).truncate().normalize_or_zero();
                let dis_yaw = if dis_dir.length_squared() > 0.01 {
                    dis_dir.y.atan2(dis_dir.x).to_degrees().rem_euclid(360.0)
                } else {
                    into_yaw
                };
                let dis_pitch = if on_ladder { -15.0 } else { 0.0 };
                let (pf, pr) = if on_ladder {
                    let yaw_ok = angle_diff(yaw_deg, dis_yaw).abs() < 65.0;
                    (if yaw_ok { 1.0 } else { 0.0 }, 0.0)
                } else {
                    world_dir_to_move(dis_dir, yaw_deg)
                };
                (dis_yaw, dis_pitch, pf, pr, dismount_pos)
            }
        } else if feet_z > bottom_z + 12.0 {
            if !on_ladder {
                let approach_dir = (ladder_xy - origin.truncate()).normalize_or_zero();
                let (pf, pr) = world_dir_to_move(approach_dir, yaw_deg);
                (
                    into_yaw,
                    60.0,
                    pf,
                    pr,
                    Vec3::new(ladder_xy.x, ladder_xy.y, origin.z),
                )
            } else {
                // On ladder descending: look +60° down facing the ladder normal + IN_FORWARD ONLY!
                let yaw_ok = angle_diff(yaw_deg, climb_yaw).abs() < 65.0;
                let f = if yaw_ok { 1.0 } else { 0.0 };
                (
                    climb_yaw,
                    60.0,
                    f,
                    0.0,
                    Vec3::new(ladder_xy.x, ladder_xy.y, bottom_z),
                )
            }
        } else {
            let dis_dir = (dismount_pos - origin).truncate().normalize_or_zero();
            let dis_yaw = if dis_dir.length_squared() > 0.01 {
                dis_dir.y.atan2(dis_dir.x).to_degrees().rem_euclid(360.0)
            } else {
                into_yaw
            };
            let (pf, pr) = world_dir_to_move(dis_dir, yaw_deg);
            (dis_yaw, 0.0, pf, pr, dismount_pos)
        };

        return SteerResult {
            fwd,
            right,
            duck: false,
            jump: false, // STRICTLY FORBID IN_JUMP on ladders!
            on_ladder_path: true,
            ladder_look: Some((target_yaw, target_pitch)),
            steer_target,
            steer_dir_xy: (steer_target - origin).truncate().normalize_or_zero(),
            wp_has_breakable: false,
        };
    }

    // 3. Normal walkable / crouch / jump waypoint steering.
    let (target_pos, next_pos, path_crouch, path_jump, wp_has_breakable) =
        if let Some(path) = bot.path.as_ref() {
            if let Some(wp) = path.waypoints.get(bot.path_wp_idx) {
                let next_flat = path
                    .waypoints
                    .get(bot.path_wp_idx + 1)
                    .filter(|n| {
                        wp.action == PathAction::Walk
                            && n.action == PathAction::Walk
                            && !wp.has_door
                            && !n.has_door
                            && !wp.has_breakable
                            && !n.has_breakable
                            && (n.pos.z - wp.pos.z).abs() <= 18.0
                    })
                    .map(|n| n.pos);
                let crouch = matches!(wp.action, PathAction::CrouchRequired);
                let dist_xy = origin.truncate().distance(wp.pos.truncate());
                let jump = (matches!(wp.action, PathAction::JumpRequired)
                    || (wp.pos.z - origin.z > 18.5 && wp.pos.z - origin.z <= 58.0))
                    && dist_xy < 76.0;
                (wp.pos, next_flat, crouch, jump, wp.has_breakable)
            } else {
                (goal, None, false, false, false)
            }
        } else {
            (goal, None, false, false, false)
        };

    // Smooth corner anticipation: blend toward the next flat waypoint when approaching a corner.
    let mut world_dir = (target_pos - origin).truncate().normalize_or_zero();
    if let Some(next_pt) = next_pos {
        let dist_to_corner = origin.truncate().distance(target_pos.truncate());
        if dist_to_corner < 54.0 {
            let next_dir = (next_pt - origin).truncate().normalize_or_zero();
            let blend = ((54.0 - dist_to_corner) / 54.0).clamp(0.0, 0.55);
            world_dir = (world_dir * (1.0 - blend) + next_dir * blend).normalize_or_zero();
        }
    }

    // Amortized 30 Hz whisker/feeler obstacle reflex around doorframes/crates.
    if now >= bot.next_feeler_time {
        let (adj, climb_jump) =
            feeler_reflex_adjustment(eng, self_edict, origin, ducking || path_crouch, world_dir);
        bot.cached_feeler_adj = adj;
        bot.cached_climb_jump = climb_jump;
        bot.next_feeler_time = now + 1.0 / 30.0;
    }
    let feeler_adj = bot.cached_feeler_adj;
    let climb_jump = bot.cached_climb_jump;
    let mut steer = world_dir + feeler_adj + teammate_push;

    // Smooth diagonal wiggle during stuck recovery (continuous rotated angle, never binary ±1).
    if now < bot.wiggle_until && world_dir.length_squared() > 1e-4 {
        let angle = bot.wiggle_sign * 65.0_f32.to_radians();
        let (s, c) = (angle.sin(), angle.cos());
        let wiggled = glam::Vec2::new(
            world_dir.x * c - world_dir.y * s,
            world_dir.x * s + world_dir.y * c,
        );
        steer = (wiggled + feeler_adj * 0.5).normalize_or_zero();
    }

    let (fwd, right) = world_dir_to_move(steer, yaw_deg);
    SteerResult {
        fwd,
        right,
        duck: path_crouch,
        jump: path_jump || climb_jump,
        on_ladder_path: false,
        ladder_look: None,
        steer_target: target_pos,
        steer_dir_xy: world_dir,
        wp_has_breakable,
    }
}

/// Emits an acoustic event into the ZBot world perception buffer.
pub(crate) fn emit_sound_event(
    g: &mut GameState,
    source_slot: Option<u8>,
    team: Option<Team>,
    pos: Vec3,
    kind: SoundKind,
    now: f64,
) {
    if g.bots.slots.iter().all(Option::is_none) {
        return;
    }
    if g.bots.sound_events.len() >= MAX_SOUND_EVENTS {
        g.bots.sound_events.remove(0);
    }
    g.bots.sound_events.push(SoundEvent {
        source_id: source_slot.map(u32::from),
        team: team.and_then(to_bot_team),
        pos,
        kind,
        radius: kind.default_radius(),
        time: now as f32,
    });
}

#[cfg(feature = "test-hooks")]
pub(crate) fn bot_hurry_until(g: &GameState, slot: u8) -> Option<f32> {
    g.bots
        .slots
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .map(|b| b.brain.hurry_until)
}

/// Propagates navmesh danger heat when a player is killed and triggers `EnemyDown` chatter on
/// the killer bot.
pub(crate) fn on_player_killed(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    victim_slot: u8,
    killer_slot: Option<u8>,
) {
    let Some(victim_team) = g
        .players
        .get(usize::from(victim_slot))
        .and_then(Option::as_ref)
        .and_then(|p| to_bot_team(p.team))
    else {
        return;
    };
    let Some(pos) = eng.ent(eng.client_edict(victim_slot)).map(|v| v.origin) else {
        return;
    };
    let now = eng.time();
    if let Some(mesh) = g.bots.nav_mesh.as_mut()
        && let Some(area_idx) = mesh.get_nearest_nav_area(pos, true)
    {
        let team_idx = usize::from(victim_team == BotTeam::CounterTerrorist);
        mesh.increase_danger_nearby(team_idx, 1.0, area_idx, pos, 600.0, now);
    }

    if let Some(k_slot) = killer_slot
        && k_slot != victim_slot
        && eng.is_fake_client(k_slot)
    {
        let k_idx = usize::from(k_slot);
        let killer_info = g
            .players
            .get(k_idx)
            .and_then(Option::as_ref)
            .and_then(|kp| {
                let kt = to_bot_team(kp.team)?;
                (kp.alive && kt != victim_team).then_some(kt)
            });
        if let Some(killer_team) = killer_info
            && let Some(k_pos) = eng.ent(eng.client_edict(k_slot)).map(|v| v.origin)
        {
            let place = g
                .bots
                .nav_mesh
                .as_ref()
                .and_then(|m| m.get_place(k_pos))
                .map(ToString::to_string);
            let mode = g.bots.settings.bot_chatter;
            let pitch = g.bots.slots[k_idx]
                .as_ref()
                .map_or(PITCH_NORM as u16, |b| b.profile.voice_pitch);
            let out_radio = g.bots.slots[k_idx].as_mut().and_then(|b| {
                b.brain.on_enemy_killed(place.as_deref(), now as f32, mode);
                b.brain.pending_radio_reply.take()
            });
            if let Some(out) = out_radio {
                dispatch_bot_radio(g, eng, k_slot, killer_team, k_pos, pitch, &out);
            }
        }
    }

    // Retail `CCSBot::OnEvent` (`mp.dll 0x1001dfe6..0x1001e08e`): when a teammate is killed by an
    // enemy player within line of sight, surviving teammate bots start a 10..15 s hurry timer.
    if let Some(k_slot) = killer_slot
        && k_slot != victim_slot
        && g.players
            .get(usize::from(k_slot))
            .and_then(Option::as_ref)
            .and_then(|kp| to_bot_team(kp.team))
            .is_some_and(|kt| kt != victim_team)
    {
        let max_clients = usize::from(eng.max_clients()).min(MAX_PLAYERS);
        for slot in 0..max_clients {
            if slot == usize::from(victim_slot) || !eng.is_fake_client(slot as u8) {
                continue;
            }
            let same_team_alive = g.players[slot]
                .as_ref()
                .is_some_and(|p| p.alive && to_bot_team(p.team) == Some(victim_team));
            if !same_team_alive {
                continue;
            }
            let Some(eye) = eng
                .ent(eng.client_edict(slot as u8))
                .map(|v| v.origin + v.view_ofs)
            else {
                continue;
            };
            let visible = eng
                .trace_line(eye, pos, MoveFilter::NoMonsters, None)
                .trace
                .fraction
                >= 1.0;
            if visible && let Some(b) = g.bots.slots[slot].as_mut() {
                let seed = (now.to_bits()) ^ ((slot as u64) << 16) ^ u64::from(victim_slot);
                b.brain.on_teammate_killed_by_enemy(now as f32, seed);
            }
        }
    }
}

/// Delivers a human or bot radio call to teammate ZBot brains.
pub(crate) fn on_player_radio(g: &mut GameState, eng: &EngineApi<'_>, slot: u8, alias: &str) {
    let Some(message) = RadioMessage::from_alias(alias) else {
        return;
    };
    let Some(sender_team) = g
        .players
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .and_then(|p| to_bot_team(p.team))
    else {
        return;
    };
    let sender_pos = eng
        .ent(eng.client_edict(slot))
        .map_or(Vec3::ZERO, |v| v.origin);
    let sender_place = g
        .bots
        .nav_mesh
        .as_ref()
        .and_then(|m| m.get_place(sender_pos))
        .map(ToString::to_string);
    let is_human = !eng.is_fake_client(slot);
    if g.bots.incoming_radios.len() >= MAX_RADIO_EVENTS {
        g.bots.incoming_radios.remove(0);
    }
    let event_seq = g.bots.next_radio_seq;
    g.bots.next_radio_seq = event_seq.wrapping_add(1).max(1);
    g.bots.incoming_radios.push(IncomingRadio {
        event_seq,
        sender_id: u32::from(slot),
        sender_team,
        sender_pos,
        sender_place,
        message,
        time: eng.time() as f32,
        is_human,
    });
}

/// A bot says a `BotChatter.db` phrase instead of the radio call (`BotStatement::Update`, mp.dll
/// `0x1001D970`): unless the chatter is radio only (`bot_chatter radio`), the phrase of the
/// event or radio message that fits the bot's place is picked in its voice bank
/// ([`BotChatterDb::speakable`]); the sample goes to the team as `SendAudio` with the bot's
/// `VoicePitch` (`0x1009D140`) and every teammate is sent `BotVoice(1, bot)` (`0x10029AA0`),
/// which ends one second after the sample (`BotVoice(0, bot)` to everyone, `0x100293A0`).
/// Returns whether a sample was said; otherwise the caller says the radio message.
fn bot_speak(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    slot: u8,
    pitch: u16,
    out_radio: &cs_bot::tactics::OutgoingRadio,
) -> bool {
    use cs_bot::tactics::BotChatterMode;
    if !matches!(
        g.bots.settings.bot_chatter,
        BotChatterMode::Normal | BotChatterMode::Minimal
    ) {
        return false;
    }
    let Some(name) = out_radio
        .chatter_event
        .and_then(cs_bot::tactics::BotChatterEvent::phrase_name)
        .or_else(|| out_radio.message.phrase_name())
    else {
        return false;
    };
    let Some(profile) = g.bots.slots[usize::from(slot)].as_ref().map(|b| &b.profile) else {
        return false;
    };
    let bank = g.bots.voice_bank_of(profile);
    let vfs = g.vfs.clone();
    let wav_ms = |path: &str| -> u32 {
        vfs.as_ref().map_or(0, |vfs| {
            [path.to_string(), format!("cstrike/{path}")]
                .iter()
                .find_map(|cand| vfs.read_bytes(cand).ok())
                .map_or(0, |bytes| cs_bot::chatter::wav_play_length_ms(&bytes))
        })
    };
    // Retail passes the count of enemies seen for `EnemySpotted`; the radio call carries none, so
    // the samples for many enemies and those with no count are the ones that fit.
    let Some((file, duration)) =
        g.bots
            .chatter_db
            .speakable(name, bank, out_radio.place_name.as_deref(), 4, &wav_ms)
    else {
        return false;
    };
    crate::hud_misc::radio_with_place(
        g,
        eng,
        slot,
        &file,
        "",
        None,
        i16::try_from(pitch).unwrap_or(PITCH_NORM as i16),
        false,
    );
    let bot_index = eng.client_edict(slot).index.min(u16::from(u8::MAX)) as u8;
    let team = g
        .players
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .map(|p| p.team);
    for listener in 0..eng.max_clients() {
        let Some(other) = g
            .players
            .get(usize::from(listener))
            .and_then(Option::as_ref)
        else {
            continue;
        };
        let hears = if eng
            .ent(eng.client_edict(listener))
            .is_some_and(|v| v.flags & FL_SPECTATOR != 0)
        {
            other
                .obs
                .target
                .and_then(|t| g.players.get(usize::from(t)).and_then(Option::as_ref))
                .is_some_and(|t| Some(t.team) == team)
        } else {
            Some(other.team) == team
        };
        if hears {
            eng.send_usermsg(
                MsgDest::One(listener),
                &CsUserMsg::BotVoice {
                    active: true,
                    player: bot_index,
                },
            );
        }
    }
    g.bots.voice_end[usize::from(slot)] = eng.time() + f64::from(duration) + 1.0;
    true
}

/// `BotVoice(0, bot)` to everyone for each bot whose phrase has ended or that has died
/// (mp.dll `0x100293A0`).
fn stop_finished_voices(g: &mut GameState, eng: &mut EngineApi<'_>, now: f64) {
    for slot in 0..MAX_PLAYERS {
        let end = g.bots.voice_end[slot];
        if end <= 0.0 {
            continue;
        }
        let alive = g.players[slot].as_ref().is_some_and(|p| p.alive);
        if now >= end || !alive {
            g.bots.voice_end[slot] = 0.0;
            let bot_index = eng.client_edict(slot as u8).index.min(u16::from(u8::MAX)) as u8;
            eng.send_usermsg(
                MsgDest::All,
                &CsUserMsg::BotVoice {
                    active: false,
                    player: bot_index,
                },
            );
        }
    }
}

fn dispatch_bot_radio(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    slot: u8,
    team: BotTeam,
    pos: Vec3,
    pitch: u16,
    out_radio: &cs_bot::tactics::OutgoingRadio,
) {
    let now = eng.time();
    let team_idx = usize::from(team == BotTeam::CounterTerrorist);
    let priority = g.bots.chatter_db.priority(out_radio.chatter_event);
    let min_team_gap = if priority >= ChatterPriority::Critical {
        0.5
    } else {
        1.5
    };
    if now - g.bots.last_team_radio_time[team_idx] < min_team_gap {
        return;
    }
    if let Some(ev) = out_radio.chatter_event {
        let repeat = f64::from(g.bots.chatter_db.team_repeat_cooldown(Some(ev)));
        if let Some(&prev) = g.bots.last_team_event_time[team_idx].get(&ev)
            && now - prev < repeat
        {
            return;
        }
        g.bots.last_team_event_time[team_idx].insert(ev, now);
    }
    g.bots.last_team_radio_time[team_idx] = now;

    let spoke = bot_speak(g, eng, slot, pitch, out_radio);
    if !spoke
        && let Some((sentence, text)) = crate::hud_misc::radio_payload(out_radio.message.alias())
    {
        crate::hud_misc::radio_with_place(
            g,
            eng,
            slot,
            sentence,
            text,
            out_radio.place_name.as_deref(),
            i16::try_from(pitch).unwrap_or(PITCH_NORM as i16),
            true,
        );
    }
    if g.bots.incoming_radios.len() >= MAX_RADIO_EVENTS {
        g.bots.incoming_radios.remove(0);
    }
    let event_seq = g.bots.next_radio_seq;
    g.bots.next_radio_seq = event_seq.wrapping_add(1).max(1);
    g.bots.incoming_radios.push(IncomingRadio {
        event_seq,
        sender_id: u32::from(slot),
        sender_team: team,
        sender_pos: pos,
        sender_place: out_radio.place_name.clone(),
        message: out_radio.message,
        time: now as f32,
        is_human: false,
    });
}

/// Drives bot quota maintenance, 100 Hz physics/look-spring command generation, and amortized
/// 10 Hz ZBot tactical AI updates every server frame (`CCSBotManager::StartFrame`).
pub(crate) fn start_frame(g: &mut GameState, eng: &mut EngineApi<'_>) {
    sync_settings_from_cvars(g, eng);
    let now = eng.time();
    if g.bots.quota_enabled && now >= g.bots.next_quota_check {
        g.bots.next_quota_check = now + 0.5;
        maintain_quota(g, eng);
    }

    // A server without bots (every human match) pays nothing here: no navmesh generation, no
    // scan of the objective entities.
    let max_clients = usize::from(eng.max_clients()).min(MAX_PLAYERS);
    let has_bots = (0..max_clients).any(|slot| eng.is_fake_client(slot as u8));
    let has_humans =
        (0..max_clients).any(|slot| g.players[slot].is_some() && !eng.is_fake_client(slot as u8));
    let quota_pending = g.bots.quota_enabled
        && g.bots.settings.bot_enable
        && g.bots.settings.bot_nav_autogen
        && eng.cvar_f32("bot_quota") > 0.0
        && (!g.bots.settings.bot_join_after_player || has_humans);
    if !has_bots && !quota_pending {
        return;
    }

    ensure_nav(g, eng);
    if !has_bots {
        return;
    }

    let now_f32 = now as f32;
    stop_finished_voices(g, eng, now);
    let frame_dt = f64::from(eng.frametime()).clamp(0.001, 0.1);
    g.bots.sound_events.retain(|s| now_f32 - s.time <= 2.5);
    g.bots.incoming_radios.retain(|r| now_f32 - r.time <= 4.0);

    // Emit periodic footstep sound events for sprinting players.
    for slot in 0..max_clients {
        let Some(p) = g.players[slot].as_ref() else {
            continue;
        };
        if !p.alive {
            continue;
        }
        if let Some(v) = eng.ent(eng.client_edict(slot as u8))
            && (v.flags & FL_ONGROUND) != 0
            && (v.flags & FL_DUCKING) == 0
            && v.velocity.truncate().length_squared() > 155.0 * 155.0
            && ((now * 100.0) as u64 + slot as u64).is_multiple_of(30)
        {
            emit_sound_event(
                g,
                Some(slot as u8),
                Some(p.team),
                v.origin,
                SoundKind::Footstep,
                now,
            );
        }
    }

    let freeze_period = g.rules.is_freeze_period();
    let any_full_due = !freeze_period
        && (0..max_clients).any(|slot| {
            eng.is_fake_client(slot as u8)
                && g.players[slot]
                    .as_ref()
                    .is_some_and(|p| p.alive && p.joining == JoinState::Joined)
                && g.bots.slots[slot]
                    .as_ref()
                    .is_some_and(|b| now >= b.next_full_think)
        });
    let any_needs_buy = (0..max_clients).any(|slot| {
        eng.is_fake_client(slot as u8)
            && g.players[slot]
                .as_ref()
                .is_some_and(|p| p.alive && p.joining == JoinState::Joined)
            && g.bots.slots[slot].as_ref().is_some_and(|b| !b.done_buying)
    });

    // Amortize expensive entity scans: only run when at least one bot has a 10 Hz full think
    // or pending round-start buy on this tick.
    let (
        bomb_sites,
        planted_pos,
        bomb_rem,
        active_defuser_id,
        defuse_remaining,
        dropped_bomb_pos,
        hostages,
        rescue_zones,
        vip_safety_zones,
        vip_pos,
        smokes,
        obstacles,
        has_buyzones,
        has_spawn_equip,
        ground_pickups,
        knife_only_arena,
        within_buytime,
        patrol_waypoints,
    ) = if any_full_due || any_needs_buy {
        let bomb_sites = collect_entities_floor(eng, "func_bomb_target", Some("info_bomb_target"));
        let (planted_pos, bomb_rem) = find_planted_c4(eng, now_f32);
        let (active_defuser_id, defuse_remaining) = planted_c4_defuse(eng, now_f32);
        let dropped_bomb_pos = if planted_pos.is_none() {
            find_dropped_c4(eng)
        } else {
            None
        };
        let hostages = find_hostages(g, eng);
        let rescue_zones = if hostages.is_empty() {
            Vec::new()
        } else {
            let mut zones =
                collect_entities_floor(eng, "func_hostage_rescue", Some("info_hostage_rescue"));
            if zones.is_empty() {
                zones = collect_entities_floor(eng, "info_player_start", None);
            }
            zones
        };
        let vip_safety_zones = collect_entities_floor(eng, "func_vip_safetyzone", None);
        let vip_pos = if vip_safety_zones.is_empty() {
            None
        } else {
            find_vip_pos(g, eng, max_clients)
        };
        let smokes = track_smoke_clouds(g, eng, now_f32);
        let obstacles = collect_obstacles(eng);
        let has_buyzones = g.rules.map_has_buy_zone();
        let has_spawn_equip = has_spawn_game_player_equip(eng);
        let ground_pickups = collect_ground_pickups(eng);
        let map_lower = eng.map_name().to_ascii_lowercase();
        let any_player_has_firearm = (0..max_clients)
            .filter_map(|s| g.players[s].as_ref())
            .any(|p| p.alive && (p.has_primary || !p.items[PISTOL_SLOT].is_empty()));
        let has_gun_pickup = ground_pickups.iter().any(|gp| {
            matches!(
                gp.kind,
                GroundPickupKind::Weapon(w) if w.is_primary() || w.is_pistol()
            )
        });
        let knife_only_arena = g.bots.settings.weapon_restrictions.is_knives_only()
            || ((map_lower.starts_with("35hp") || map_lower.starts_with("ka_"))
                && !has_gun_pickup
                && !any_player_has_firearm)
            || (has_spawn_equip && !has_buyzones && !has_gun_pickup && !any_player_has_firearm);
        let buy_secs = (eng.cvar_f32("mp_buytime") * 60.0).max(15.0);
        let within_buytime = now - g.rules.round_start_time() <= f64::from(buy_secs);

        let mut patrol_waypoints = Vec::new();
        patrol_waypoints.extend_from_slice(&bomb_sites);
        patrol_waypoints.extend_from_slice(&vip_safety_zones);
        patrol_waypoints.extend(hostages.iter().map(|h| h.pos));
        if patrol_waypoints.is_empty() {
            patrol_waypoints.extend(collect_entities_floor(eng, "info_player_start", None));
            patrol_waypoints.extend(collect_entities_floor(eng, "info_player_deathmatch", None));
        }
        (
            bomb_sites,
            planted_pos,
            bomb_rem,
            active_defuser_id,
            defuse_remaining,
            dropped_bomb_pos,
            hostages,
            rescue_zones,
            vip_safety_zones,
            vip_pos,
            smokes,
            obstacles,
            has_buyzones,
            has_spawn_equip,
            ground_pickups,
            knife_only_arena,
            within_buytime,
            patrol_waypoints,
        )
    } else {
        (
            Vec::new(),
            None,
            None,
            None,
            None,
            None,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            None,
            Vec::new(),
            PathObstacles::default(),
            false,
            false,
            Vec::new(),
            false,
            false,
            Vec::new(),
        )
    };

    for slot in 0..max_clients {
        let slot_u8 = slot as u8;
        if !eng.is_fake_client(slot_u8) || g.bots.slots[slot].is_none() {
            continue;
        }

        let Some((alive, joining, my_team)) = g.players[slot]
            .as_ref()
            .map(|p| (p.alive, p.joining, p.team))
        else {
            continue;
        };

        if !alive || joining != JoinState::Joined {
            let prev = g.bots.slots[slot].as_ref().map_or(now, |b| b.prev_cmd_time);
            let dt_sec = if now > prev { now - prev } else { frame_dt };
            let msec = (dt_sec * 1000.0).round().clamp(1.0, 255.0) as u8;
            if let Some(b) = g.bots.slots[slot].as_mut() {
                b.prev_cmd_time = now;
            }
            eng.run_player_move(slot_u8, Vec3::ZERO, 0.0, 0.0, 0.0, 0, 0, msec);
            continue;
        }

        maybe_buy(g, eng, slot, knife_only_arena);

        // During `mp_freezetime`, bots finish buying and stand completely calm at their spawn
        // orientation (zero twitching, spinning, firing, or radio spam) until FreezeTimeEnd.
        if freeze_period {
            let id = eng.client_edict(slot_u8);
            let spawn_yaw = {
                let ent_yaw = eng.ent(id).map_or(0.0, |v| v.angles.y);
                let Some(b) = g.bots.slots[slot].as_mut() else {
                    continue;
                };
                let yaw = *b.spawn_yaw.get_or_insert(ent_yaw);
                b.brain.combat.yaw_deg = yaw;
                b.brain.combat.pitch_deg = 0.0;
                b.brain.combat.yaw_vel = 0.0;
                b.brain.combat.pitch_vel = 0.0;
                b.look_target_angles = Some((yaw, 0.0));
                b.look_attacking = false;
                b.move_goal = None;
                b.cmd = BotCmd {
                    yaw_deg: yaw,
                    pitch_deg: 0.0,
                    ..BotCmd::default()
                };
                b.prev_cmd_time = now;
                b.next_full_think = now;
                yaw
            };
            let viewangles = Vec3::new(0.0, spawn_yaw, 0.0);
            if let Some(v) = eng.ent_mut(id) {
                v.v_angle = viewangles;
                v.angles = viewangles;
            }
            eng.run_player_move(slot_u8, viewangles, 0.0, 0.0, 0.0, 0, 0, 0);
            continue;
        }

        let full_due = g.bots.slots[slot]
            .as_ref()
            .is_some_and(|b| now >= b.next_full_think);
        if full_due {
            let id = eng.client_edict(slot_u8);
            let (Some(hv), Some(p)) = (eng.ent(id), g.players[slot].as_ref()) else {
                continue;
            };
            let Some(bot_team) = to_bot_team(my_team) else {
                continue;
            };

            let eye = hv.origin + hv.view_ofs;
            let inv = build_inventory_snapshot(p);
            let enemy_candidates = gather_enemy_candidates(g, eng, slot, my_team, eye, max_clients);
            let place_name = g
                .bots
                .nav_mesh
                .as_ref()
                .and_then(|m| m.get_place(hv.origin))
                .map(ToString::to_string);
            let focus_pt = planted_pos
                .or_else(|| bomb_sites.first().copied())
                .or_else(|| hostages.first().map(|h| h.pos))
                .or(vip_pos)
                .unwrap_or(hv.origin + Vec3::X * 300.0);
            let cover_spots = find_cover_spots_near(g.bots.nav_mesh.as_ref(), hv.origin, focus_pt);

            let (human_teammate_alive, human_near_objective) = (0..max_clients)
                .filter(|&s| !eng.is_fake_client(s as u8))
                .filter_map(|s| g.players[s].as_ref().map(|hp| (s, hp)))
                .filter(|(_, hp)| hp.alive && hp.team == my_team)
                .fold((false, false), |(_, near), (s, _)| {
                    let h_pos = eng
                        .ent(eng.client_edict(s as u8))
                        .map_or(Vec3::ZERO, |v| v.origin);
                    let close_to_obj = bomb_sites.iter().any(|b| b.distance(h_pos) < 350.0)
                        || dropped_bomb_pos.is_some_and(|d| d.distance(h_pos) < 350.0)
                        || hostages.iter().any(|h| h.pos.distance(h_pos) < 350.0);
                    (true, near || close_to_obj)
                });

            let seed = u64::from(g.rng) ^ ((now * 100.0) as u64).wrapping_add(slot as u64);
            let flash_alpha = compute_flash_alpha(p, now_f32);

            let (mut brain, profile, prev_spring, follow_leader_id) = {
                let b = g.bots.slots[slot].as_ref().unwrap();
                let sp = (
                    b.brain.combat.yaw_deg,
                    b.brain.combat.pitch_deg,
                    b.brain.combat.yaw_vel,
                    b.brain.combat.pitch_vel,
                );
                (
                    b.brain.clone(),
                    b.profile.clone(),
                    sp,
                    b.brain.follow_leader_id,
                )
            };

            let (follow_leader_pos, follow_leader_dead) = if let Some(lid) = follow_leader_id {
                let l_idx = lid as usize;
                if let Some(lp) = g.players.get(l_idx).and_then(Option::as_ref)
                    && lp.alive
                    && lp.team == my_team
                {
                    let lpos = eng.ent(eng.client_edict(lid as u8)).map(|v| v.origin);
                    (lpos, lpos.is_none())
                } else {
                    (None, true)
                }
            } else {
                (None, false)
            };

            let bot_pickups = if p.has_primary || knife_only_arena {
                Vec::new()
            } else {
                reachable_pickups_for_bot(
                    &ground_pickups,
                    g.bots.nav_mesh.as_ref(),
                    &obstacles,
                    hv.origin,
                    &profile,
                    &mut g.bots.path_scratch,
                )
            };
            let team_cant_buy = match my_team {
                Team::Ct => g.rules.ct_cant_buy(),
                Team::Terrorist => g.rules.t_cant_buy(),
                _ => true,
            };
            let can_buy = !team_cant_buy
                && !has_spawn_equip
                && !knife_only_arena
                && within_buytime
                && (p.signals.state() & SIGNAL_BUY != 0)
                && p.money >= 1250;

            let decision: TacticalDecision = {
                let ctx = TacticalContext {
                    self_id: slot as u32,
                    team: bot_team,
                    now: now_f32,
                    round_elapsed: (now - g.rules.round_start_time()) as f32,
                    dt: 0.1,
                    pos: hv.origin,
                    eye,
                    vel: hv.velocity,
                    yaw_deg: hv.v_angle.y,
                    pitch_deg: hv.v_angle.x,
                    punch_angle_deg: hv.punchangle,
                    fov_deg: if p.fov == 0 { 90 } else { p.fov },
                    on_ground: (hv.flags & FL_ONGROUND) != 0,
                    is_crouching: (hv.flags & FL_DUCKING) != 0,
                    health: p.health,
                    flash_alpha,
                    place_name: place_name.as_deref(),
                    inventory: inv,
                    profile: &profile,
                    settings: &g.bots.settings,
                    enemy_candidates: &enemy_candidates,
                    smokes: &smokes,
                    sounds: &g.bots.sound_events,
                    incoming_radio: &g.bots.incoming_radios,
                    follow_leader_pos,
                    follow_leader_dead,
                    human_teammate_alive,
                    human_near_objective,
                    has_c4: p.has_c4,
                    has_defuser: p.has_defuser,
                    in_bomb_zone: (p.signals.state() & SIGNAL_BOMB) != 0,
                    bomb_sites: &bomb_sites,
                    dropped_bomb_pos,
                    planted_bomb_pos: planted_pos,
                    bomb_time_remaining: bomb_rem,
                    active_defuser_id,
                    defuse_remaining,
                    hostages: &hostages,
                    rescue_zones: &rescue_zones,
                    is_vip: p.is_vip,
                    vip_pos,
                    vip_safety_zones: &vip_safety_zones,
                    cover_spots: &cover_spots,
                    patrol_waypoints: &patrol_waypoints,
                    ground_pickups: &bot_pickups,
                    has_buyzones,
                    can_buy,
                    knife_only_arena,
                    has_armor: p.armor > 0.0,
                    has_helmet: p.kevlar == player::ArmorType::VestHelm,
                    rng_seed: seed,
                };
                brain.step(&ctx)
            };

            let is_blind = decision.state == BotTacticalState::Blind;
            let is_planting_c4 =
                !is_blind && decision.want_c4 && p.has_c4 && (p.signals.state() & SIGNAL_BOMB) != 0;
            let goto_goal = if let Some(b) = g.bots.slots[slot].as_mut() {
                if let Some(goal) = b.goto_mark_goal {
                    let horiz = (hv.origin - goal).truncate().length();
                    let vert = (hv.origin.z - goal.z).abs();
                    if horiz < 48.0 && vert < 72.0 {
                        b.goto_mark_goal = None;
                        None
                    } else {
                        Some(goal)
                    }
                } else {
                    None
                }
            } else {
                None
            };
            let mut move_goal = if let Some(goal) = goto_goal {
                Some(goal)
            } else if is_planting_c4 {
                None
            } else {
                decision.move_goal
            };

            // Replan navmesh A* path at 10 Hz when the goal changes or expires (never chase
            // live enemies while Blind).
            if let Some(goal) = move_goal {
                let mut temp_bot = g.bots.slots[slot].take().unwrap();
                replan_path_if_needed(
                    &mut temp_bot,
                    g.bots.nav_mesh.as_ref(),
                    eng,
                    &obstacles,
                    hv.origin,
                    goal,
                    bot_team,
                    now,
                    &mut g.bots.path_scratch,
                );
                g.bots.slots[slot] = Some(temp_bot);
            } else if is_blind && let Some(b) = g.bots.slots[slot].as_mut() {
                b.path = None;
                b.path_wp_idx = 0;
            }

            // Desired look target angles for the 100 Hz critically damped look spring.
            let mut look_attacking = !is_blind && decision.visible_enemy_count > 0;
            let mut look_target_angles = (
                decision.combat.desired_yaw_deg,
                decision.combat.desired_pitch_deg,
            );
            let mut defuse_bomb_pos = None;
            if !is_blind
                && decision.state == BotTacticalState::DefuseBomb
                && decision.visible_enemy_count == 0
                && let Some(bpos) = planted_pos
                && hv.origin.distance(bpos) < 110.0
            {
                look_target_angles = cs_bot::tactics::yaw_pitch_to(eye, bpos);
                look_attacking = true;
                defuse_bomb_pos = Some(bpos);
            } else if !is_blind
                && decision.visible_enemy_count == 0
                && decision.heard_noise.is_none()
                && !matches!(
                    decision.state,
                    BotTacticalState::AmbushCamp | BotTacticalState::HoldPosition
                )
                && let Some(look_pt) = g.bots.slots[slot]
                    .as_ref()
                    .and_then(|b| path_look_ahead_point(b.path.as_ref(), b.path_wp_idx, hv.origin))
            {
                look_target_angles = cs_bot::tactics::yaw_pitch_to(eye, look_pt);
            }

            // Multi-hostage gathering & escort pacing (`cs_italy`, `cs_office`, `cs_assault`).
            let mut base_use_key = decision.use_key;
            let mut hostage_use_target: Option<(EdictId, Vec3)> = None;
            if !is_blind
                && decision.state == BotTacticalState::RescueHostage
                && decision.visible_enemy_count == 0
            {
                let following_me: Vec<&TacticalHostage> = hostages
                    .iter()
                    .filter(|h| h.follower_id == Some(slot as u32))
                    .collect();

                if base_use_key {
                    // Gathering an unfollowed hostage `< 60u` (works for hostage #1 AND #2..#4!):
                    // target strictly an UNFOLLOWED hostage so we never toggle a follower off!
                    base_use_key = false;
                    let mut best_unfollowed: Option<(EdictId, Vec3, f32)> = None;
                    let mut cursor = None;
                    while let Some(hid) = eng.find_by_classname(cursor, "hostage_entity") {
                        if let Some(ent) = eng.private::<Box<dyn GameEntity>>(hid)
                            && ent.is_hostage()
                            && ent.is_alive(eng, hid)
                            && !ent.is_hostage_rescued()
                            && ent.hostage_follower().is_none()
                            && let Some(hvars) = eng.ent(hid)
                        {
                            let d = hvars.origin.distance(hv.origin);
                            if d < 64.0 && best_unfollowed.is_none_or(|(_, _, bd)| d < bd) {
                                let aim_pt = hvars.absmin + hvars.size * 0.5;
                                best_unfollowed = Some((hid, aim_pt, d));
                            }
                        }
                        cursor = Some(hid);
                    }
                    if let Some((hid, aim_pt, _)) = best_unfollowed {
                        move_goal = None;
                        hostage_use_target = Some((hid, aim_pt));
                        look_target_angles = cs_bot::tactics::yaw_pitch_to(eye, aim_pt);
                        look_attacking = true;
                    }
                } else if !following_me.is_empty() {
                    let mut furthest: Option<(&TacticalHostage, f32)> = None;
                    for &h in &following_me {
                        let d = h.pos.distance(hv.origin);
                        if furthest.is_none_or(|(_, fd)| d > fd) {
                            furthest = Some((h, d));
                        }
                    }
                    let max_dist = furthest.map_or(0.0, |(_, d)| d);
                    let in_rescue_center = rescue_zones.iter().find(|rz| {
                        hv.origin.truncate().distance(rz.truncate()) < 28.0
                            && (hv.origin.z - rz.z).abs() < 64.0
                    });
                    if let Some(&rz) = in_rescue_center {
                        // Deep inside `func_hostage_rescue`: wait for following hostages to touch
                        // the rescue trigger; if one stopped just outside, step slightly deeper.
                        if max_dist > 72.0 {
                            let hpos = furthest.map_or(hv.origin, |(h, _)| h.pos);
                            let away = (rz - hpos).truncate().normalize_or_zero();
                            move_goal = Some(rz + Vec3::new(away.x * 40.0, away.y * 40.0, 0.0));
                        } else {
                            move_goal = None;
                        }
                    } else if max_dist > 340.0
                        && let Some((lag_h, _)) = furthest
                    {
                        // Hostage lagged far behind -> step back briefly so it catches up.
                        move_goal = Some(lag_h.pos);
                    } else if max_dist > 220.0 {
                        // Pause briefly so hostages keep formation.
                        move_goal = None;
                    }
                }
            }

            // Restore pre-step spring state so the 100 Hz loop advances the look spring smoothly
            // every 10 ms instead of double-stepping in 100 ms chunks.
            brain.combat.yaw_deg = prev_spring.0;
            brain.combat.pitch_deg = prev_spring.1;
            brain.combat.yaw_vel = prev_spring.2;
            brain.combat.pitch_vel = prev_spring.3;

            let stop_to_shoot = !is_blind
                && decision.combat.want_stop_to_shoot
                && decision.visible_enemy_count > 0
                && !matches!(
                    decision.state,
                    BotTacticalState::EscapeFromBomb | BotTacticalState::EscortVip
                );
            let strafe_bias = if !is_blind && decision.visible_enemy_count > 0 {
                decision.combat.strafe_bias
            } else {
                0.0
            };

            let on_ladder_now = hv.movetype == MOVETYPE_FLY
                || find_touching_func_ladder(eng, hv.origin, (hv.flags & FL_DUCKING) != 0)
                    .is_some();

            // Stuck detection (3D progress on ladders, never 2D `.truncate()`, never IN_JUMP on ladder!).
            let mut want_stuck_recenter = false;
            let mut stuck_tick_val = 0usize;
            if let Some(b) = g.bots.slots[slot].as_mut() {
                let on_ladder_wp = b
                    .path
                    .as_ref()
                    .and_then(|p| p.waypoints.get(b.path_wp_idx))
                    .is_some_and(|w| matches!(w.action, PathAction::LadderTraverse { .. }));
                let ladder_active = on_ladder_now || on_ladder_wp;
                let moving_unblocked = (hv.flags & FL_FROZEN) == 0
                    && hv.max_speed > 5.0
                    && !base_use_key
                    && hostage_use_target.is_none()
                    && b.breakable_target.is_none()
                    && !is_planting_c4
                    && !stop_to_shoot
                    && !is_blind
                    && move_goal.is_some();

                if moving_unblocked {
                    let moved = if ladder_active {
                        hv.origin.distance(b.last_pos)
                    } else {
                        hv.origin.truncate().distance(b.last_pos.truncate())
                    };
                    if moved < 5.0 {
                        b.stuck_ticks = b.stuck_ticks.saturating_add(1);
                    } else {
                        b.stuck_ticks = 0;
                    }
                    if ladder_active {
                        // Never trigger jump/wiggle while climbing a ladder normally.
                        b.crouch_jump_until = 0.0;
                        if b.stuck_ticks >= 14 {
                            b.path_replan_time = 0.0;
                            b.stuck_ticks = 0;
                        }
                    } else {
                        if b.stuck_ticks >= 3 {
                            b.wiggle_sign = if ((slot as u8) ^ (b.stuck_ticks / 4)) & 1 == 0 {
                                1.0
                            } else {
                                -1.0
                            };
                            b.wiggle_until = now + 0.35;
                            if b.stuck_ticks.is_multiple_of(3) {
                                b.crouch_jump_until = now + 0.45;
                            }
                        }
                        if b.stuck_ticks >= 7 {
                            want_stuck_recenter = true;
                            stuck_tick_val = usize::from(b.stuck_ticks);
                            b.path_replan_time = 0.0;
                        }
                        if b.stuck_ticks >= 14 {
                            b.path = None;
                            b.stuck_ticks = 0;
                        }
                    }
                } else {
                    b.stuck_ticks = 0;
                }

                b.last_pos = hv.origin;
                b.move_goal = move_goal;
                b.look_target_angles = Some(look_target_angles);
                b.look_attacking = look_attacking;
                b.has_enemy_target = !is_blind && decision.visible_enemy_count > 0;
                b.is_blind = is_blind;
                b.stop_to_shoot = stop_to_shoot;
                b.strafe_bias = strafe_bias;
                b.base_duck = decision.duck;
                b.base_use_key = base_use_key;
                b.base_walk = decision.walk;
                b.is_planting_c4 = is_planting_c4;
                b.defuse_bomb_pos = defuse_bomb_pos;
                b.hostage_use_target = hostage_use_target;
                b.brain = brain;
                b.cmd.attack = if is_planting_c4 {
                    true
                } else {
                    decision.combat.primary_attack
                };
                b.cmd.secondary_attack = decision.combat.secondary_attack;
                b.cmd.reload = decision.combat.reload;
                b.cmd.walk = decision.walk;
                b.cmd.desired_weapon = if hostage_use_target.is_some() {
                    None
                } else {
                    decision.combat.desired_weapon
                };
                b.cmd.want_c4 = decision.want_c4;
                // Stagger bots across the 100ms full-think window so 31 bots never spike on 1 tick.
                let stagger = if b.cmd_tick_count <= 2 {
                    0.01 + ((slot % 10) as f64) * 0.01
                } else {
                    0.1
                };
                b.next_full_think = now + stagger;
            }

            if want_stuck_recenter
                && let Some(mesh) = g.bots.nav_mesh.as_ref()
                && let Some(curr) = mesh.get_nearest_nav_area(hv.origin, true)
            {
                let mut candidates = Vec::new();
                for dir in NavDir::ALL {
                    for &adj in mesh.adjacent_indices(curr, dir) {
                        if let Some(area) = mesh.area(adj) {
                            candidates.push(area.center());
                        }
                    }
                }
                if let Some(&target_pt) = (!candidates.is_empty())
                    .then(|| &candidates[(slot + stuck_tick_val) % candidates.len()])
                    && let Some(b) = g.bots.slots[slot].as_mut()
                {
                    b.move_goal = Some(target_pt);
                    b.path = None;
                }
            }

            if let Some(out_radio) = decision.outgoing_radio.as_ref() {
                dispatch_bot_radio(
                    g,
                    eng,
                    slot_u8,
                    bot_team,
                    hv.origin,
                    profile.voice_pitch,
                    out_radio,
                );
            }
        }

        let cmd_copy = g.bots.slots[slot]
            .as_ref()
            .map(|b| b.cmd)
            .unwrap_or_default();
        select_desired_weapon(g, eng, slot_u8, &cmd_copy);

        let id = eng.client_edict(slot_u8);
        let Some(hv) = eng.ent(id) else {
            continue;
        };
        let frozen =
            hv.flags & FL_FROZEN != 0 || g.bots.settings.bot_stop || g.bots.settings.bot_zombie;
        let on_ground = (hv.flags & FL_ONGROUND) != 0;
        let ducking = (hv.flags & FL_DUCKING) != 0;
        let oldbuttons = hv.oldbuttons;
        let origin = hv.origin;
        let eye = hv.origin + hv.view_ofs;
        let max_speed = if hv.max_speed > 1.0 {
            hv.max_speed
        } else {
            250.0
        };
        let touching_ladder = if !frozen {
            find_touching_func_ladder(eng, origin, ducking)
        } else {
            None
        };
        let on_ladder = !frozen && (hv.movetype == MOVETYPE_FLY || touching_ladder.is_some());
        let teammate_push = if !frozen && !on_ladder {
            teammate_separation(g, eng, slot, my_team, origin, max_clients)
        } else {
            glam::Vec2::ZERO
        };
        let (active_is_knife, active_is_pistol, has_gun_ammo) = g.players[slot]
            .as_ref()
            .map(|p| {
                let knife = p.active_item == Some(WeaponId::Knife);
                let pistol = p
                    .active_item
                    .and_then(to_bot_weapon)
                    .is_some_and(BotWeapon::is_pistol);
                let inv = build_inventory_snapshot(p);
                (
                    knife,
                    pistol,
                    inv.primary_clip > 0 || inv.secondary_clip > 0,
                )
            })
            .unwrap_or((false, false, false));

        // Pre-query usable hostage / door / breakable candidates with immutable `eng`.
        let difficulty = g.bots.settings.bot_difficulty;
        let mut emit_hostage_chatter = false;

        let nav_mesh_ref = g.bots.nav_mesh.as_ref();
        let Some(b) = g.bots.slots[slot].as_mut() else {
            continue;
        };
        let dt_sec = if now > b.prev_cmd_time {
            now - b.prev_cmd_time
        } else {
            frame_dt
        };
        let cmd_dt = dt_sec.clamp(0.001, 0.1) as f32;
        let msec = if hv.flags & FL_FROZEN != 0 {
            0
        } else {
            (dt_sec * 1000.0).round().clamp(1.0, 255.0) as u8
        };
        b.prev_cmd_time = now;
        b.on_ladder = on_ladder;

        // 100 Hz continuous analog path steering, 3D ladder climb, door +use, & breakable shatter.
        let mut override_look: Option<(f32, f32, bool)> = None;
        let mut breakable_attack = false;
        if !frozen {
            let mut fwd = 0.0_f32;
            let mut right = 0.0_f32;
            let mut duck = b.base_duck;
            let mut jump = false;
            let mut use_key = b.base_use_key;
            let mut ladder_active = on_ladder;
            let mut steer_target = b.move_goal.unwrap_or(origin);
            let mut steer_dir_xy = glam::Vec2::ZERO;
            let mut wp_has_breakable = false;

            if !b.is_planting_c4 && (b.move_goal.is_some() || on_ladder) {
                let steer = steer_path_100hz(
                    b,
                    nav_mesh_ref,
                    eng,
                    id,
                    origin,
                    ducking,
                    b.cmd.yaw_deg,
                    now,
                    teammate_push,
                    on_ladder,
                    touching_ladder,
                );
                fwd = steer.fwd;
                right = steer.right;
                duck |= steer.duck;
                jump |= steer.jump;
                ladder_active |= steer.on_ladder_path;
                b.ladder_look = steer.ladder_look;
                steer_target = steer.steer_target;
                steer_dir_xy = steer.steer_dir_xy;
                wp_has_breakable = steer.wp_has_breakable;
                if let Some((ly, lp)) = steer.ladder_look
                    && !b.has_enemy_target
                {
                    override_look = Some((ly, lp, true));
                }
            } else {
                b.ladder_look = None;
            }

            // Door `+use` edge interaction (`< 52u`, facing door, rising `!was_using -> IN_USE`).
            if !b.is_blind
                && !ladder_active
                && !b.is_planting_c4
                && b.defuse_bomb_pos.is_none()
                && b.hostage_use_target.is_none()
                && b.move_goal.is_some()
                && let Some((door_id, door_center, dist_box, _is_use_only)) =
                    find_blocking_door(eng, id, origin, eye, steer_dir_xy, b.last_used_door, now)
            {
                if dist_box < 96.0 {
                    // Prevent knife switch deploy delay right before `+use`.
                    if b.cmd.desired_weapon == Some(BotWeapon::Knife) {
                        b.cmd.desired_weapon = None;
                    }
                }
                if dist_box < 52.0 {
                    let (dy, dp) = cs_bot::tactics::yaw_pitch_to(eye, door_center);
                    if !b.has_enemy_target {
                        override_look = Some((dy, dp, true));
                    }
                    let (look_fwd, _, _) = cs_sim::pm::math::angle_vectors(Vec3::new(
                        b.cmd.pitch_deg,
                        b.cmd.yaw_deg,
                        0.0,
                    ));
                    let to_door = (door_center - eye).normalize_or_zero();
                    let aligned = look_fwd.dot(to_door) > 0.72;
                    if aligned && (oldbuttons & IN_USE) == 0 && now >= b.door_use_cooldown {
                        use_key = true;
                        b.door_use_cooldown = now + 0.35;
                        b.last_used_door = Some((door_id, now));
                    } else if !aligned {
                        fwd *= 0.2;
                        right *= 0.2;
                    }
                }
            }

            // `func_breakable` vent/window detection & destruction (when no live enemy visible).
            b.breakable_target = None;
            if !b.is_blind
                && !b.has_enemy_target
                && !ladder_active
                && !b.is_planting_c4
                && b.defuse_bomb_pos.is_none()
                && b.hostage_use_target.is_none()
                && b.move_goal.is_some()
                && let Some((brk_id, brk_center, dist_box)) =
                    find_blocking_breakable(eng, id, origin, eye, steer_target, wp_has_breakable)
            {
                b.breakable_target = Some((brk_id, brk_center, dist_box));
                let (by, bp) = cs_bot::tactics::yaw_pitch_to(eye, brk_center);
                override_look = Some((by, bp, true));
                let aligned = angle_diff(b.cmd.yaw_deg, by).abs() < 16.0
                    && (b.cmd.pitch_deg - bp).abs() < 16.0;
                let stop_dist = if active_is_knife || !has_gun_ammo {
                    28.0
                } else {
                    52.0
                };
                if dist_box < stop_dist {
                    fwd = 0.0;
                    right = 0.0;
                }
                if !has_gun_ammo {
                    b.cmd.desired_weapon = Some(BotWeapon::Knife);
                }
                if aligned {
                    if active_is_knife || !has_gun_ammo {
                        if dist_box <= 46.0 {
                            breakable_attack = true;
                        }
                    } else if dist_box <= 150.0 {
                        breakable_attack = true;
                    }
                }
            }

            // Hostage `+use` edge pulse (strictly facing the target unfollowed hostage).
            if let Some((h_edict, h_aim)) = b.hostage_use_target
                && !b.is_blind
                && !b.has_enemy_target
            {
                let (hy, hp) = cs_bot::tactics::yaw_pitch_to(eye, h_aim);
                override_look = Some((hy, hp, true));
                fwd = 0.0;
                right = 0.0;
                let (look_fwd, _, _) =
                    cs_sim::pm::math::angle_vectors(Vec3::new(b.cmd.pitch_deg, b.cmd.yaw_deg, 0.0));
                let to_h = (h_aim - eye).normalize_or_zero();
                let target_dot = look_fwd.dot(to_h);
                // Ensure no already-following hostage beats `target_dot` inside `MAX_PLAYER_USE_RADIUS`.
                let mut blocked_by_follower = false;
                for obj in eng.entities_in_sphere(origin, crate::world::MAX_PLAYER_USE_RADIUS) {
                    if obj == h_edict {
                        continue;
                    }
                    if let Some(ent) = eng.private::<Box<dyn GameEntity>>(obj)
                        && ent.is_hostage()
                        && ent.hostage_follower() == Some(id)
                        && let Some(ov) = eng.ent(obj)
                    {
                        let other_dot =
                            look_fwd.dot(((ov.absmin + ov.size * 0.5) - eye).normalize_or_zero());
                        if other_dot >= target_dot {
                            blocked_by_follower = true;
                            break;
                        }
                    }
                }
                if target_dot > 0.78
                    && !blocked_by_follower
                    && (oldbuttons & IN_USE) == 0
                    && now >= b.hostage_use_cooldown
                {
                    use_key = true;
                    b.hostage_use_cooldown = now + 0.55;
                    b.hostage_use_target = None;
                    emit_hostage_chatter = true;
                }
            }

            // Combat stop-to-shoot or smooth combat strafe (re-normalized onto continuous unit disk).
            if b.stop_to_shoot && !ladder_active {
                fwd = 0.0;
                right = 0.0;
            } else if b.strafe_bias.abs() > 0.01 && !ladder_active {
                right += b.strafe_bias;
                let mag = fwd.hypot(right);
                if mag > 1.0 {
                    fwd /= mag;
                    right /= mag;
                }
            }

            // Defuse C4: hold position once close and hold `+use` once aimed inside VIEW_FIELD_NARROW.
            if let Some(bpos) = b.defuse_bomb_pos
                && !b.is_blind
            {
                let dist = origin.distance(bpos);
                if dist < 58.0 {
                    fwd = 0.0;
                    right = 0.0;
                    duck = true;
                    let (by, bp) = cs_bot::tactics::yaw_pitch_to(eye, bpos);
                    override_look = Some((by, bp, true));
                    let aligned = angle_diff(b.cmd.yaw_deg, by).abs() < 30.0
                        && (b.cmd.pitch_deg - bp).abs() < 30.0;
                    use_key = aligned;
                }
            }

            // Reliable jump / crouch-jump over crates and ledges — STRICTLY FORBIDDEN on ladders!
            if ladder_active {
                jump = false;
                b.crouch_jump_until = 0.0;
                b.jump_crouch_since = None;
            } else {
                if jump && on_ground {
                    b.crouch_jump_until = b.crouch_jump_until.max(now + 0.45);
                } else if now < b.crouch_jump_until && on_ground && b.stuck_ticks >= 3 {
                    jump = true;
                }
                let (allowed, hold_duck) =
                    jump_crouch_step(&mut b.jump_crouch_since, jump, on_ground, now);
                // `CCSBot::Jump` refuses while `m_isJumpCrouching` is set.
                jump = allowed;
                if hold_duck {
                    duck = true;
                }
            }

            b.cmd.forward = fwd;
            b.cmd.right = right;
            b.cmd.duck = duck;
            b.cmd.jump = jump;
            b.cmd.use_key = use_key;
        }

        // 100 Hz critically damped angular look spring (`UpdateLookAngles`).
        if !frozen {
            let target_look = if let Some((ty, tp, atk)) = override_look {
                Some((ty, tp, atk))
            } else {
                b.look_target_angles
                    .map(|(ty, tp)| (ty, tp, b.look_attacking))
            };
            if let Some((ty, tp, atk)) = target_look {
                let spring = b.profile.look_spring;
                step_look_spring(
                    &mut b.brain.combat,
                    ty,
                    tp,
                    cmd_dt,
                    atk,
                    difficulty,
                    &spring,
                );
                b.cmd.yaw_deg = b.brain.combat.yaw_deg;
                b.cmd.pitch_deg = b.brain.combat.pitch_deg;
            }
        }

        let mut cmd = b.cmd;
        if breakable_attack {
            cmd.attack = true;
        }
        // Semi-auto pistols require a rising IN_ATTACK edge per shot in CS 1.6.
        if cmd.attack && active_is_pistol && !b.is_planting_c4 && (oldbuttons & IN_ATTACK) != 0 {
            cmd.attack = false;
        }
        let speed_scale = if cmd.walk { 0.5 } else { 1.0 };
        let viewangles = Vec3::new(cmd.pitch_deg, cmd.yaw_deg, 0.0);
        let forwardmove = if frozen {
            0.0
        } else {
            cmd.forward * max_speed * speed_scale
        };
        let sidemove = if frozen {
            0.0
        } else {
            cmd.right * max_speed * speed_scale
        };
        let buttons = if frozen { 0 } else { encode_buttons(&cmd) };
        b.last_buttons = buttons;
        b.cmd_tick_count = b.cmd_tick_count.saturating_add(1);
        let bot_pitch = b.profile.voice_pitch;

        if let Some(v) = eng.ent_mut(id) {
            v.v_angle = viewangles;
            v.angles = Vec3::new(-viewangles.x / 3.0, viewangles.y, 0.0);
        }
        eng.run_player_move(
            slot_u8,
            viewangles,
            forwardmove,
            sidemove,
            0.0,
            buttons,
            0,
            msec,
        );

        if emit_hostage_chatter && let Some(bot_team) = to_bot_team(my_team) {
            let place = g
                .bots
                .nav_mesh
                .as_ref()
                .and_then(|m| m.get_place(origin))
                .map(ToString::to_string);
            let out_radio = cs_bot::tactics::OutgoingRadio {
                message: RadioMessage::FollowMe,
                place_name: place.clone(),
                chatter_event: Some(BotChatterEvent::HostageTaken),
                formatted_callout: match place {
                    Some(p) => format!("[{p}] followme"),
                    None => String::from("followme"),
                },
            };
            dispatch_bot_radio(g, eng, slot_u8, bot_team, origin, bot_pitch, &out_radio);
        }
    }
}

/// Resets per-round bot tactical, path, and buy state (`RestartRound`).
pub(crate) fn on_round_restart(g: &mut GameState) {
    let settings = g.bots.settings.clone();
    g.bots.incoming_radios.clear();
    g.bots.last_team_radio_time = [-100.0; 2];
    g.bots.last_team_event_time[0].clear();
    g.bots.last_team_event_time[1].clear();
    g.bots.sound_events.clear();
    // `CBotManager::RestartRound` forgets the active grenades.
    g.bots.smoke_clouds.clear();
    if let Some(mesh) = g.bots.nav_mesh.as_mut() {
        mesh.clear_blocked();
    }
    for (slot, entry) in g.bots.slots.iter_mut().enumerate() {
        if let Some(b) = entry.as_mut() {
            let seed = u64::from(g.rng) ^ (slot as u64);
            b.brain.on_round_reset(&b.profile, &settings, seed);
            b.path = None;
            b.path_wp_idx = 0;
            b.path_goal = None;
            b.path_replan_time = 0.0;
            b.move_goal = None;
            b.goto_mark_goal = None;
            b.look_target_angles = None;
            b.look_attacking = false;
            b.has_enemy_target = false;
            b.is_blind = false;
            b.stop_to_shoot = false;
            b.strafe_bias = 0.0;
            b.base_duck = false;
            b.base_use_key = false;
            b.base_walk = false;
            b.is_planting_c4 = false;
            b.defuse_bomb_pos = None;
            b.on_ladder = false;
            b.ladder_look = None;
            b.spawn_yaw = None;
            b.crouch_jump_until = 0.0;
            b.jump_crouch_since = None;
            b.wiggle_until = 0.0;
            b.wiggle_sign = 1.0;
            b.next_feeler_time = 0.0;
            b.cached_feeler_adj = glam::Vec2::ZERO;
            b.cached_climb_jump = false;
            b.done_buying = false;
            b.buy_retries = 0;
            b.cmd = BotCmd::default();
            b.last_buttons = 0;
            b.last_pos = Vec3::ZERO;
            b.stuck_ticks = 0;
            b.hostage_use_cooldown = 0.0;
            b.hostage_use_target = None;
            b.door_use_cooldown = 0.0;
            b.last_used_door = None;
            b.breakable_target = None;
        }
    }
}

/// Returns the current tactical FSM state of bot `slot`, if active.
pub fn bot_tactical_state(g: &GameState, slot: u8) -> Option<BotTacticalState> {
    g.bots
        .slots
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .map(|b| b.brain.state)
}

/// Returns the current `follow_leader_id` of bot `slot`, if active.
pub fn bot_follow_leader_id(g: &GameState, slot: u8) -> Option<u32> {
    g.bots
        .slots
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .and_then(|b| b.brain.follow_leader_id)
}

/// Returns the last button bitmask emitted by bot `slot` to `run_player_move`.
pub fn bot_last_buttons(g: &GameState, slot: u8) -> u16 {
    g.bots
        .slots
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .map_or(0, |b| b.last_buttons)
}

/// Returns the cumulative count of `run_player_move` ticks executed by bot `slot`.
pub fn bot_cmd_tick_count(g: &GameState, slot: u8) -> u64 {
    g.bots
        .slots
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .map_or(0, |b| b.cmd_tick_count)
}

/// Returns whether bot `slot` is currently detected as on a ladder.
pub fn bot_on_ladder(g: &GameState, slot: u8) -> bool {
    g.bots
        .slots
        .get(usize::from(slot))
        .and_then(Option::as_ref)
        .is_some_and(|b| b.on_ladder)
}

/// Delivers a player radio command directly (test/public wrapper around `on_player_radio`).
pub fn send_player_radio(g: &mut GameState, eng: &EngineApi<'_>, slot: u8, alias: &str) {
    on_player_radio(g, eng, slot, alias);
}

/// Releases bot bookkeeping when a fake client leaves (`ClientDisconnect`).
pub(crate) fn on_disconnect(g: &mut GameState, slot: u8) {
    if let Some(entry) = g.bots.slots.get_mut(usize::from(slot)) {
        *entry = None;
    }
}

fn active_editor_pos(g: &GameState, eng: &EngineApi<'_>) -> Vec3 {
    let max_clients = usize::from(eng.max_clients()).min(MAX_PLAYERS);
    let mut fallback = None;
    for (slot, slot_player) in g.players.iter().enumerate().take(max_clients) {
        if let Some(p) = slot_player.as_ref()
            && p.alive
            && let Some(v) = eng.ent(eng.client_edict(slot as u8))
        {
            if !eng.is_fake_client(slot as u8) {
                return v.origin;
            }
            fallback.get_or_insert(v.origin);
        }
    }
    fallback.unwrap_or(Vec3::ZERO)
}

fn target_edit_area_idx(
    g: &BotManager,
    _eng: &EngineApi<'_>,
    arg: Option<&str>,
    fallback_pos: Vec3,
) -> Option<usize> {
    let mesh = g.nav_mesh.as_ref()?;
    if let Some(id) = arg.and_then(|s| s.parse::<u32>().ok()) {
        return mesh.area_index_by_id(id);
    }
    if let Some(marked) = g.nav_edit_marked_area
        && marked < mesh.areas().len()
    {
        return Some(marked);
    }
    mesh.get_nearest_nav_area(fallback_pos, true)
}

fn rebuild_nav_mesh(mesh: &mut Option<NavMesh>, mut file: NavFile) {
    for (idx, area) in file.areas.iter_mut().enumerate() {
        if area.id == 0 {
            area.id = (idx + 1) as u32;
        }
    }
    *mesh = Some(NavMesh::from_nav_file(file));
}

fn handle_nav_command(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    cmd: &str,
    argv: &[String],
) -> Option<String> {
    let pos = active_editor_pos(g, eng);
    match cmd {
        "bot_nav_generate" | "bot_nav_analyze" => {
            sync_settings_from_cvars(g, eng);
            let cfg = build_nav_config(eng, g.bots.settings.bot_quicksave, true);
            let mesh = generate_nav_mesh(&EngineNavWorld(eng), &cfg);
            let area_count = mesh.areas().len();
            let ladder_count = mesh.ladders().len();
            let place_count = mesh.places().len();
            g.bots.nav_mesh = Some(mesh);
            g.bots.nav_map_name = eng.map_name().to_string();
            g.bots.nav_loaded_from_file = false;
            g.bots.nav_loaded_from_cache = false;
            Some(format!(
                "Generated navmesh for '{}': {area_count} areas, {ladder_count} ladders, {place_count} places\n",
                eng.map_name()
            ))
        }
        "bot_nav_load" => {
            let map_name = eng.map_name().to_string();
            if let Some(path) = argv.get(1) {
                match std::fs::read(path)
                    .ok()
                    .and_then(|b| NavFile::parse(&b).ok())
                {
                    Some(file) => {
                        let n = file.areas.len();
                        g.bots.nav_mesh = Some(NavMesh::from_nav_file(file));
                        g.bots.nav_map_name = map_name;
                        g.bots.nav_loaded_from_file = true;
                        return Some(format!("Loaded {n} nav areas from {path}\n"));
                    }
                    None => return Some(format!("Failed to load navmesh from {path}\n")),
                }
            }
            if let Some(vfs) = g.vfs.as_ref()
                && let Some(mesh) = try_load_nav_from_vfs(vfs, &map_name)
            {
                let n = mesh.areas().len();
                g.bots.nav_mesh = Some(mesh);
                g.bots.nav_map_name = map_name;
                g.bots.nav_loaded_from_file = true;
                Some(format!("Loaded {n} nav areas from VFS\n"))
            } else {
                Some(format!("No .nav file found for '{map_name}'\n"))
            }
        }
        "bot_nav_save" => {
            ensure_nav(g, eng);
            let Some(mesh) = g.bots.nav_mesh.as_ref() else {
                return Some("No navigation mesh to save\n".to_string());
            };
            let file = mesh.to_nav_file();
            let Ok(bytes) = file.to_bytes() else {
                return Some("Failed to serialize navigation mesh\n".to_string());
            };
            let target_path = if let Some(explicit) = argv.get(1) {
                Some(std::path::PathBuf::from(explicit))
            } else if let Some(vfs) = g.vfs.as_ref()
                && !vfs.root().as_os_str().is_empty()
                && vfs.root().join("cstrike").is_dir()
            {
                Some(
                    vfs.root()
                        .join("cstrike")
                        .join("maps")
                        .join(format!("{}.nav", eng.map_name())),
                )
            } else {
                None
            };
            let Some(path) = target_path else {
                return Some(format!(
                    "Serialized {} bytes ({} areas); pass a path when using in-memory VFS\n",
                    bytes.len(),
                    file.areas.len()
                ));
            };
            if let Some(parent) = path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            match std::fs::write(&path, &bytes) {
                Ok(()) => Some(format!(
                    "Saved navigation mesh ({} areas, {} bytes) to {}\n",
                    file.areas.len(),
                    bytes.len(),
                    path.display()
                )),
                Err(err) => Some(format!("Failed to write {}: {err}\n", path.display())),
            }
        }
        "bot_nav_mark" => {
            ensure_nav(g, eng);
            let idx = if let Some(id) = argv.get(1).and_then(|s| s.parse::<u32>().ok()) {
                g.bots
                    .nav_mesh
                    .as_ref()
                    .and_then(|m| m.area_index_by_id(id))
            } else {
                g.bots
                    .nav_mesh
                    .as_ref()
                    .and_then(|m| m.get_nearest_nav_area(pos, true))
            };
            g.bots.nav_edit_marked_area = idx;
            match idx.and_then(|i| g.bots.nav_mesh.as_ref()?.area(i)) {
                Some(a) => Some(format!("Marked nav area #{}\n", a.id)),
                None => Some("No nav area to mark\n".to_string()),
            }
        }
        "bot_nav_delete" => {
            let Some(idx) =
                target_edit_area_idx(&g.bots, eng, argv.get(1).map(String::as_str), pos)
            else {
                return Some("No nav area selected\n".to_string());
            };
            let mut file = g.bots.nav_mesh.as_ref()?.to_nav_file();
            let removed_id = file.areas.remove(idx).id;
            for area in &mut file.areas {
                for dir_list in &mut area.connections {
                    dir_list.retain(|&id| id != removed_id);
                }
            }
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            g.bots.nav_edit_marked_area = None;
            Some(format!("Deleted nav area #{removed_id}\n"))
        }
        "bot_nav_split" => {
            let Some(idx) =
                target_edit_area_idx(&g.bots, eng, argv.get(1).map(String::as_str), pos)
            else {
                return Some("No nav area selected\n".to_string());
            };
            let mut file = g.bots.nav_mesh.as_ref()?.to_nav_file();
            let orig = file.areas[idx].clone();
            let next_id = file.areas.iter().map(|a| a.id).max().unwrap_or(0) + 1;
            let sx = (orig.se_corner.x - orig.nw_corner.x).abs();
            let sy = (orig.se_corner.y - orig.nw_corner.y).abs();
            let (mut a, mut b) = (orig.clone(), orig.clone());
            b.id = next_id;
            if sx >= sy {
                let mid_x = (orig.nw_corner.x + orig.se_corner.x) * 0.5;
                let mid_nz = (orig.nw_corner.z + orig.ne_z) * 0.5;
                let mid_sz = (orig.sw_z + orig.se_corner.z) * 0.5;
                a.se_corner.x = mid_x;
                a.ne_z = mid_nz;
                a.se_corner.z = mid_sz;
                b.nw_corner.x = mid_x;
                b.nw_corner.z = mid_nz;
                b.sw_z = mid_sz;
                a.connections[NavDir::East.as_index()] = vec![b.id];
                b.connections[NavDir::West.as_index()] = vec![a.id];
            } else {
                let mid_y = (orig.nw_corner.y + orig.se_corner.y) * 0.5;
                let mid_wz = (orig.nw_corner.z + orig.sw_z) * 0.5;
                let mid_ez = (orig.ne_z + orig.se_corner.z) * 0.5;
                a.se_corner.y = mid_y;
                a.sw_z = mid_wz;
                a.se_corner.z = mid_ez;
                b.nw_corner.y = mid_y;
                b.nw_corner.z = mid_wz;
                b.ne_z = mid_ez;
                a.connections[NavDir::South.as_index()] = vec![b.id];
                b.connections[NavDir::North.as_index()] = vec![a.id];
            }
            file.areas[idx] = a;
            file.areas.push(b);
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            Some(format!("Split area #{} creating #{next_id}\n", orig.id))
        }
        "bot_nav_merge" => {
            let mesh = g.bots.nav_mesh.as_ref()?;
            let idx_a = argv
                .get(1)
                .and_then(|s| s.parse::<u32>().ok())
                .and_then(|id| mesh.area_index_by_id(id))
                .or(g.bots.nav_edit_marked_area)?;
            let idx_b = argv
                .get(2)
                .and_then(|s| s.parse::<u32>().ok())
                .and_then(|id| mesh.area_index_by_id(id))
                .or_else(|| mesh.get_nearest_nav_area(pos, true))?;
            if idx_a == idx_b {
                return Some("Select two distinct areas to merge\n".to_string());
            }
            let mut file = mesh.to_nav_file();
            let a = file.areas[idx_a].clone();
            let b = file.areas[idx_b].clone();
            let mut merged = a.clone();
            merged.nw_corner.x = a.nw_corner.x.min(b.nw_corner.x);
            merged.nw_corner.y = a.nw_corner.y.min(b.nw_corner.y);
            merged.se_corner.x = a.se_corner.x.max(b.se_corner.x);
            merged.se_corner.y = a.se_corner.y.max(b.se_corner.y);
            file.areas[idx_a] = merged;
            let removed_id = b.id;
            file.areas.remove(idx_b);
            for area in &mut file.areas {
                for dir_list in &mut area.connections {
                    for cid in dir_list.iter_mut() {
                        if *cid == removed_id {
                            *cid = a.id;
                        }
                    }
                    dir_list.sort_unstable();
                    dir_list.dedup();
                }
            }
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            Some(format!("Merged area #{removed_id} into #{}\n", a.id))
        }
        "bot_nav_connect" | "bot_nav_disconnect" => {
            let mesh = g.bots.nav_mesh.as_ref()?;
            let idx_a = argv
                .get(1)
                .and_then(|s| s.parse::<u32>().ok())
                .and_then(|id| mesh.area_index_by_id(id))
                .or(g.bots.nav_edit_marked_area)?;
            let idx_b = argv
                .get(2)
                .and_then(|s| s.parse::<u32>().ok())
                .and_then(|id| mesh.area_index_by_id(id))
                .or_else(|| mesh.get_nearest_nav_area(pos, true))?;
            if idx_a == idx_b {
                return Some("Cannot connect an area to itself\n".to_string());
            }
            let mut file = mesh.to_nav_file();
            let id_a = file.areas[idx_a].id;
            let id_b = file.areas[idx_b].id;
            let delta = file.areas[idx_b].center() - file.areas[idx_a].center();
            let dir = if delta.x.abs() >= delta.y.abs() {
                if delta.x >= 0.0 {
                    NavDir::East
                } else {
                    NavDir::West
                }
            } else if delta.y >= 0.0 {
                NavDir::South
            } else {
                NavDir::North
            };
            if cmd == "bot_nav_connect" {
                let list_a = &mut file.areas[idx_a].connections[dir.as_index()];
                if !list_a.contains(&id_b) {
                    list_a.push(id_b);
                }
                let list_b = &mut file.areas[idx_b].connections[dir.opposite().as_index()];
                if !list_b.contains(&id_a) {
                    list_b.push(id_a);
                }
                rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
                Some(format!("Connected #{id_a} <-> #{id_b}\n"))
            } else {
                for list in &mut file.areas[idx_a].connections {
                    list.retain(|&id| id != id_b);
                }
                for list in &mut file.areas[idx_b].connections {
                    list.retain(|&id| id != id_a);
                }
                rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
                Some(format!("Disconnected #{id_a} and #{id_b}\n"))
            }
        }
        "bot_nav_begin_area" => {
            let p = parse_vec3_args(argv.get(1..)).unwrap_or(pos);
            g.bots.nav_edit_begin_pos = Some(p);
            Some(format!(
                "Nav area start corner set to ({:.1}, {:.1}, {:.1})\n",
                p.x, p.y, p.z
            ))
        }
        "bot_nav_end_area" => {
            ensure_nav(g, eng);
            let p1 = g.bots.nav_edit_begin_pos.take().unwrap_or(pos);
            let p2 = parse_vec3_args(argv.get(1..)).unwrap_or(pos + Vec3::new(100.0, 100.0, 0.0));
            let mut file = g.bots.nav_mesh.as_ref()?.to_nav_file();
            let next_id = file.areas.iter().map(|a| a.id).max().unwrap_or(0) + 1;
            file.areas.push(NavArea {
                id: next_id,
                attributes: NavAttribute::NONE,
                nw_corner: Vec3::new(p1.x.min(p2.x), p1.y.min(p2.y), p1.z),
                se_corner: Vec3::new(p1.x.max(p2.x), p1.y.max(p2.y), p2.z),
                ne_z: p1.z,
                sw_z: p2.z,
                connections: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
                hiding_spots: Vec::new(),
                approach_spots: Vec::new(),
                encounters: Vec::new(),
                place_id: UNDEFINED_PLACE,
                ladders_up: Vec::new(),
                ladders_down: Vec::new(),
            });
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            Some(format!("Created nav area #{next_id}\n"))
        }
        "bot_nav_splice" => {
            let mesh = g.bots.nav_mesh.as_ref()?;
            let idx_a = g.bots.nav_edit_marked_area?;
            let idx_b = mesh.get_nearest_nav_area(pos, true)?;
            let mut file = mesh.to_nav_file();
            let ca = file.areas[idx_a].center();
            let cb = file.areas[idx_b].center();
            let next_id = file.areas.iter().map(|a| a.id).max().unwrap_or(0) + 1;
            let mid = (ca + cb) * 0.5;
            file.areas.push(NavArea {
                id: next_id,
                attributes: NavAttribute::NONE,
                nw_corner: Vec3::new(mid.x - 25.0, mid.y - 25.0, mid.z),
                se_corner: Vec3::new(mid.x + 25.0, mid.y + 25.0, mid.z),
                ne_z: mid.z,
                sw_z: mid.z,
                connections: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
                hiding_spots: Vec::new(),
                approach_spots: Vec::new(),
                encounters: Vec::new(),
                place_id: UNDEFINED_PLACE,
                ladders_up: Vec::new(),
                ladders_down: Vec::new(),
            });
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            Some(format!("Spliced new nav area #{next_id}\n"))
        }
        "bot_nav_crouch" | "bot_nav_jump" | "bot_nav_precise" | "bot_nav_no_jump"
        | "bot_nav_avoid" => {
            ensure_nav(g, eng);
            let Some(idx) =
                target_edit_area_idx(&g.bots, eng, argv.get(1).map(String::as_str), pos)
            else {
                return Some("No nav area selected\n".to_string());
            };
            let attr = match cmd {
                "bot_nav_crouch" => NavAttribute::CROUCH,
                "bot_nav_jump" => NavAttribute::JUMP,
                "bot_nav_precise" => NavAttribute::PRECISE,
                "bot_nav_no_jump" => NavAttribute::NO_JUMP,
                _ => NavAttribute::AVOID,
            };
            let mut file = g.bots.nav_mesh.as_ref()?.to_nav_file();
            let id = file.areas[idx].id;
            if file.areas[idx].attributes.contains(attr) {
                file.areas[idx].attributes.remove(attr);
            } else {
                file.areas[idx].attributes.insert(attr);
            }
            let active = file.areas[idx].attributes.contains(attr);
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            Some(format!("Area #{id} {cmd}: {active}\n"))
        }
        "bot_nav_corner_select" => {
            g.bots.nav_edit_selected_corner =
                match argv.get(1).map(|s| s.to_ascii_lowercase()).as_deref() {
                    Some("ne") => NavCorner::NorthEast,
                    Some("se") => NavCorner::SouthEast,
                    Some("sw") => NavCorner::SouthWest,
                    _ => NavCorner::NorthWest,
                };
            Some(format!(
                "Selected corner {:?}\n",
                g.bots.nav_edit_selected_corner
            ))
        }
        "bot_nav_corner_raise" | "bot_nav_corner_lower" => {
            let Some(idx) = target_edit_area_idx(&g.bots, eng, None, pos) else {
                return Some("No nav area selected\n".to_string());
            };
            let step = argv
                .get(1)
                .and_then(|s| s.parse::<f32>().ok())
                .unwrap_or(5.0);
            let delta = if cmd == "bot_nav_corner_raise" {
                step
            } else {
                -step
            };
            let mut file = g.bots.nav_mesh.as_ref()?.to_nav_file();
            let area = &mut file.areas[idx];
            match g.bots.nav_edit_selected_corner {
                NavCorner::NorthWest => area.nw_corner.z += delta,
                NavCorner::NorthEast => area.ne_z += delta,
                NavCorner::SouthEast => area.se_corner.z += delta,
                NavCorner::SouthWest => area.sw_z += delta,
            }
            let id = area.id;
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            Some(format!(
                "Adjusted corner {:?} of area #{id} by {delta}\n",
                g.bots.nav_edit_selected_corner
            ))
        }
        "bot_nav_place_pick" => {
            ensure_nav(g, eng);
            let picked = g
                .bots
                .nav_mesh
                .as_ref()
                .and_then(|m| m.get_place(pos))
                .map(ToString::to_string);
            g.bots.nav_paint_place = picked.clone();
            Some(format!(
                "Picked place: {}\n",
                picked.as_deref().unwrap_or("<none>")
            ))
        }
        "bot_nav_place_set" => {
            ensure_nav(g, eng);
            let Some(place) = argv
                .get(1)
                .cloned()
                .or_else(|| g.bots.nav_paint_place.clone())
            else {
                return Some("Usage: bot_nav_place_set <name>\n".to_string());
            };
            let Some(idx) =
                target_edit_area_idx(&g.bots, eng, argv.get(2).map(String::as_str), pos)
            else {
                return Some("No nav area selected\n".to_string());
            };
            let mesh = g.bots.nav_mesh.as_mut()?;
            let pid = mesh.set_area_place(idx, &place);
            Some(format!(
                "Assigned place '{place}' (id {pid}) to area index {idx}\n"
            ))
        }
        "bot_nav_place_floodfill" => {
            ensure_nav(g, eng);
            let place = argv
                .get(1)
                .cloned()
                .or_else(|| g.bots.nav_paint_place.clone())
                .unwrap_or_else(|| "CustomPlace".to_string());
            let Some(start_idx) = target_edit_area_idx(&g.bots, eng, None, pos) else {
                return Some("No nav area selected\n".to_string());
            };
            let mesh = g.bots.nav_mesh.as_mut()?;
            let orig_place = mesh.area(start_idx)?.place_id;
            let mut queue = std::collections::VecDeque::from([start_idx]);
            let mut visited = std::collections::HashSet::from([start_idx]);
            let mut count = 0usize;
            while let Some(idx) = queue.pop_front() {
                mesh.set_area_place(idx, &place);
                count += 1;
                for dir in NavDir::ALL {
                    for &adj in mesh.adjacent_indices(idx, dir).to_vec().iter() {
                        if visited.insert(adj)
                            && mesh.area(adj).is_some_and(|a| a.place_id == orig_place)
                        {
                            queue.push_back(adj);
                        }
                    }
                }
            }
            Some(format!(
                "Flood-filled place '{place}' across {count} areas\n"
            ))
        }
        "bot_nav_place_list" => {
            ensure_nav(g, eng);
            let places = g.bots.nav_mesh.as_ref().map_or(&[][..], NavMesh::places);
            Some(format!(
                "Places ({}): {}\n",
                places.len(),
                places.join(", ")
            ))
        }
        "bot_nav_toggle_place_mode" => {
            g.bots.nav_place_mode = !g.bots.nav_place_mode;
            Some(format!("Place mode: {}\n", g.bots.nav_place_mode))
        }
        "bot_nav_toggle_place_painting" => {
            g.bots.nav_place_painting = !g.bots.nav_place_painting;
            Some(format!("Place painting: {}\n", g.bots.nav_place_painting))
        }
        "bot_nav_strip" => {
            let mut file = g.bots.nav_mesh.as_ref()?.to_nav_file();
            for area in &mut file.areas {
                area.hiding_spots.clear();
                area.approach_spots.clear();
                area.encounters.clear();
            }
            rebuild_nav_mesh(&mut g.bots.nav_mesh, file);
            Some("Stripped hiding spots, approach spots, and encounters from navmesh\n".to_string())
        }
        "bot_nav_check_consistency" => {
            ensure_nav(g, eng);
            let mesh = g.bots.nav_mesh.as_ref()?;
            let mut missing_links = 0usize;
            for area in mesh.areas() {
                for dir_list in &area.connections {
                    for &target_id in dir_list {
                        if mesh.area_index_by_id(target_id).is_none() {
                            missing_links += 1;
                        }
                    }
                }
            }
            Some(format!(
                "NavMesh consistency: {} areas, {} ladders, {} dangling links\n",
                mesh.areas().len(),
                mesh.ladders().len(),
                missing_links
            ))
        }
        _ => None,
    }
}

fn parse_vec3_args(args: Option<&[String]>) -> Option<Vec3> {
    let a = args?;
    if a.len() < 3 {
        return None;
    }
    Some(Vec3::new(
        a[0].parse::<f32>().ok()?,
        a[1].parse::<f32>().ok()?,
        a[2].parse::<f32>().ok()?,
    ))
}

#[cfg(feature = "test-hooks")]
pub(crate) fn debug_summary(g: &GameState, eng: &EngineApi<'_>) -> String {
    let mut out = String::new();
    if let Some(m) = g.bots.nav_mesh.as_ref() {
        out.push_str(&format!(
            "nav(areas={}, ladders={}, places={:?})\n",
            m.areas().len(),
            m.ladders().len(),
            m.places()
        ));
    } else {
        out.push_str("nav=None\n");
    }
    for (slot, b_opt) in g.bots.slots.iter().enumerate() {
        let Some(b) = b_opt.as_ref() else { continue };
        let pos = eng.ent(eng.client_edict(slot as u8)).map(|v| v.origin);
        let p = g.players[slot].as_ref();
        let path_info = b.path.as_ref().map(|path| {
            (
                path.reached_goal,
                path.waypoints.len(),
                b.path_wp_idx,
                path.waypoints.get(b.path_wp_idx).map(|w| w.pos),
                path.endpoint(),
            )
        });
        let start_area = g.bots.nav_mesh.as_ref().and_then(|m| {
            let pos = pos?;
            let idx = m.get_nearest_nav_area(pos, false)?;
            let a = &m.areas()[idx];
            Some((idx, a.id, a.nw_corner, a.se_corner, a.connections.clone()))
        });
        let goal_area = g.bots.nav_mesh.as_ref().and_then(|m| {
            let goal = b.brain.move_goal?;
            let idx = m.get_nav_area(goal, 120.0)?;
            let a = &m.areas()[idx];
            Some((idx, a.id, a.nw_corner, a.se_corner))
        });
        out.push_str(&format!(
            "  slot={slot} name={} pos={pos:?} state={:?} goal={:?} has_c4={:?} in_bomb={:?} stuck={} cmd=({:.2},{:.2},yaw={:.1}) path={path_info:?}\n    start_area={start_area:?}\n    goal_area={goal_area:?}\n",
            b.profile.name,
            b.brain.state,
            b.brain.move_goal,
            p.map(|x| x.has_c4),
            p.map(|x| x.signals.state() & SIGNAL_BOMB != 0),
            b.stuck_ticks,
            b.cmd.forward,
            b.cmd.right,
            b.cmd.yaw_deg,
        ));
    }
    out
}

/// `GameDll::server_command` handler for `bot_add*`, `bot_kick`, `bot_kill`, weapon presets,
/// `bot_about`, and `bot_nav_*` mesh commands.
pub(crate) fn server_command(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    argv: &[String],
) -> Option<String> {
    let cmd = argv.first()?.to_ascii_lowercase();
    let arg1 = argv.get(1).map(String::as_str);
    let arg2 = argv.get(2).map(String::as_str);
    match cmd.as_str() {
        "bot_add" | "bot_add_t" | "bot_add_ct" => {
            let team = match cmd.as_str() {
                "bot_add_t" => Some(Team::Terrorist),
                "bot_add_ct" => Some(Team::Ct),
                _ => None,
            };
            if add_bot(g, eng, team, arg1, arg2).is_some() {
                if g.bots.quota_enabled {
                    let count = (0..eng.max_clients())
                        .filter(|&s| eng.is_fake_client(s))
                        .count() as i32;
                    if (eng.cvar_f32("bot_quota") as i32) < count {
                        eng.set_cvar("bot_quota", &count.to_string());
                        g.bots.settings.bot_quota = count as u32;
                    }
                }
                Some(String::new())
            } else {
                Some(match team {
                    Some(Team::Terrorist) => "Failed to add terrorist bot\n".to_string(),
                    Some(Team::Ct) => "Failed to add CT bot\n".to_string(),
                    _ => "Failed to add bot\n".to_string(),
                })
            }
        }
        "bot_kick" => {
            let n = kick_bots(g, eng, arg1);
            if g.bots.quota_enabled {
                if arg1.is_none_or(|t| t.eq_ignore_ascii_case("all")) {
                    eng.set_cvar("bot_quota", "0");
                    g.bots.settings.bot_quota = 0;
                } else if n > 0 {
                    // Retail mp.dll 0x100232b2..0x10023316: decrement `bot_quota` by 1 per
                    // kicked bot, clamping at 0 so MaintainBotQuota does not re-add them.
                    let cur = eng.cvar_f32("bot_quota").max(0.0) as i32;
                    let next = (cur - n as i32).max(0);
                    eng.set_cvar("bot_quota", &next.to_string());
                    g.bots.settings.bot_quota = next as u32;
                }
            }
            Some(format!("Kicked {n} bot(s)\n"))
        }
        "bot_kill" => {
            let n = kill_bots(g, eng, arg1);
            Some(format!("Killed {n} bot(s)\n"))
        }
        "bot_goto_mark" => Some(handle_bot_goto_mark(g, eng)),
        "bot_memory_usage" => Some(handle_bot_memory_usage(g)),
        "bot_knives_only" | "bot_pistols_only" | "bot_snipers_only" | "bot_all_weapons" => {
            sync_settings_from_cvars(g, eng);
            g.bots.settings.apply_cvar(&cmd, "1");
            sync_weapon_restriction_cvars(&g.bots.settings, eng);
            Some(String::new())
        }
        "bot_about" => Some(format!(
            "cs16-rs ZBot AI (cs-bot, GPL-3.0-or-later) — {} profiles loaded\n",
            g.bots.profile_db.profiles.len()
        )),
        c if c.starts_with("bot_nav_") => handle_nav_command(g, eng, c, argv),
        _ => None,
    }
}

/// Retail `bot_goto_mark` (`mp.dll 0x10023bce..0x10023cad`): orders the first living ZBot to move
/// to the center of the currently marked nav area (`bot_nav_mark`).
fn handle_bot_goto_mark(g: &mut GameState, eng: &EngineApi<'_>) -> String {
    let Some((area_id, center)) = g
        .bots
        .nav_edit_marked_area
        .and_then(|idx| g.bots.nav_mesh.as_ref()?.area(idx))
        .map(|a| (a.id, a.center()))
    else {
        return "No nav area is marked\n".to_string();
    };
    let max_clients = usize::from(eng.max_clients()).min(MAX_PLAYERS);
    for slot in 0..max_clients {
        let slot_u8 = slot as u8;
        if !eng.is_fake_client(slot_u8) {
            continue;
        }
        let alive = g.players[slot].as_ref().is_some_and(|p| p.alive)
            && eng
                .ent(eng.client_edict(slot_u8))
                .is_some_and(|v| v.deadflag == player::DEAD_NO);
        if !alive {
            continue;
        }
        if let Some(b) = g.bots.slots[slot].as_mut() {
            b.goto_mark_goal = Some(center);
            b.move_goal = Some(center);
            b.brain.move_goal = Some(center);
            b.path = None;
            b.path_wp_idx = 0;
            b.path_goal = None;
            b.path_replan_time = 0.0;
            let name = eng.client_key(slot_u8, "name").unwrap_or("bot");
            return format!(
                "Bot {name} moving to marked nav area #{area_id} ({:.0}, {:.0}, {:.0})\n",
                center.x, center.y, center.z
            );
        }
    }
    "No living bot found\n".to_string()
}

/// Retail `bot_memory_usage` (`mp.dll 0x10023cb0..0x10023db3`): reports per-bot, nav area, hiding
/// spot, and encounter spot memory usage.
fn handle_bot_memory_usage(g: &GameState) -> String {
    let bot_bytes = std::mem::size_of::<BotSlot>();
    let area_size = std::mem::size_of::<cs_assets::nav::NavArea>();
    let hiding_size = std::mem::size_of::<cs_assets::nav::HidingSpot>();
    let (area_count, hiding_count, encounter_bytes) = match g.bots.nav_mesh.as_ref() {
        Some(mesh) => {
            let areas = mesh.areas();
            let hiding: usize = areas.iter().map(|a| a.hiding_spots.len()).sum();
            let enc_bytes: usize = areas
                .iter()
                .flat_map(|a| a.encounters.iter())
                .map(|e| {
                    std::mem::size_of::<cs_assets::nav::SpotEncounter>()
                        + e.spots.len() * std::mem::size_of::<cs_assets::nav::SpotOrder>()
                })
                .sum();
            (areas.len(), hiding, enc_bytes)
        }
        None => (0, 0, 0),
    };
    format!(
        "Memory usage:\n  {bot_bytes} bytes per bot\n  {area_count} Navigation Areas @ {area_size} bytes each = {} bytes\n  {hiding_count} Hiding Spots @ {hiding_size} bytes each = {} bytes\n  Encounter Spot data = {encounter_bytes} bytes\n",
        area_count * area_size,
        hiding_count * hiding_size,
    )
}

/// The jump-crouch of retail `CCSBot::Upkeep` (mp.dll 0x1002b300) and `CCSBot::Jump` (0x100248f0):
/// a bot that jumps from the ground sets `m_isJumpCrouching` and the timestamp (and stands up);
/// from 0.05 s after the jump it crouches until 0.6 s, then stands, and the flag clears after
/// 0.75 s. `Jump` returns without jumping while the flag is set. Returns `(jump, duck)`: whether
/// the jump key may be pressed this tick and whether the duck key must be held.
fn jump_crouch_step(
    since: &mut Option<f64>,
    jump_requested: bool,
    on_ground: bool,
    now: f64,
) -> (bool, bool) {
    const CROUCH_AFTER: f64 = 0.05;
    const STAND_AFTER: f64 = 0.6;
    const CLEAR_AFTER: f64 = 0.75;
    if since.is_some_and(|at| now - at > CLEAR_AFTER) {
        *since = None;
    }
    let jump = jump_requested && since.is_none();
    if jump && on_ground {
        *since = Some(now);
    }
    let duck = since.is_some_and(|at| {
        let dt = now - at;
        dt > CROUCH_AFTER && dt < STAND_AFTER
    });
    (jump, duck)
}

#[cfg(test)]
mod gap_092_tests {
    use super::jump_crouch_step;

    #[test]
    fn gap_092_duck_window_follows_the_retail_jump_crouch_timing() {
        let mut since = None;
        // The tick of the jump command: the jump goes out, nothing to crouch yet.
        assert_eq!(
            jump_crouch_step(&mut since, true, true, 10.0),
            (true, false)
        );
        // Retail Upkeep: crouch from 0.05 s to 0.6 s after the jump, stand after that.
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 10.04),
            (false, false)
        );
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 10.06),
            (false, true)
        );
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 10.59),
            (false, true)
        );
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 10.61),
            (false, false)
        );
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 10.74),
            (false, false)
        );
        // The flag clears after 0.75 s; a fall (no jump) never crouches, a new jump re-arms.
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 10.76),
            (false, false)
        );
        assert!(since.is_none());
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 11.0),
            (false, false)
        );
        assert_eq!(
            jump_crouch_step(&mut since, true, true, 12.0),
            (true, false)
        );
        assert_eq!(
            jump_crouch_step(&mut since, false, false, 12.3),
            (false, true)
        );
    }

    #[test]
    fn gap_092_jump_is_refused_while_the_jump_crouch_flag_is_set() {
        let mut since = None;
        assert_eq!(
            jump_crouch_step(&mut since, true, true, 20.0),
            (true, false)
        );
        // Retail `Jump` (0x100248f0) returns 0 at once while `m_isJumpCrouching`: a second
        // request on the ground, even one that lands inside the window, does nothing.
        assert_eq!(
            jump_crouch_step(&mut since, true, true, 20.3),
            (false, true)
        );
        assert_eq!(
            jump_crouch_step(&mut since, true, true, 20.7),
            (false, false)
        );
        assert_eq!(
            since,
            Some(20.0),
            "the refused jump does not re-stamp the time"
        );
        // After 0.75 s the flag is gone and the jump goes out again.
        assert_eq!(
            jump_crouch_step(&mut since, true, true, 20.76),
            (true, false)
        );
        assert_eq!(since, Some(20.76));
    }
}

#[cfg(test)]
mod gap_262_tests {
    use super::{TrackedSmoke, advance_smoke_clouds, compute_flash_alpha};
    use crate::player::Player;
    use cs_engine::EdictId;
    use glam::Vec3;

    fn edict(index: u16) -> EdictId {
        EdictId { index, serial: 1 }
    }

    /// `ActiveGrenade::OnEntityGone` (mp.dll `0x100315C0`): a smoke's entity gone, the cloud still
    /// blocks for 4.0 s (`IsValid` `0x10031440`), then it is dropped. The sphere is the detonation
    /// origin (no height offset).
    #[test]
    fn gap_262_a_smoke_cloud_lingers_four_seconds_after_its_grenade_is_gone() {
        let mut tracked: Vec<TrackedSmoke> = Vec::new();
        let origin = Vec3::new(10.0, 20.0, 4.0);
        let clouds = advance_smoke_clouds(&mut tracked, &[(edict(9), origin)], 100.0);
        assert_eq!(clouds.len(), 1);
        assert_eq!(
            clouds[0].center, origin,
            "the sphere sits on m_vSmokeDetonate, z + 0"
        );
        assert_eq!(clouds[0].radius, 115.0);
        // Still there while the entity lives.
        assert_eq!(
            advance_smoke_clouds(&mut tracked, &[(edict(9), origin)], 120.0).len(),
            1
        );
        // The entity is gone at t = 121.1: the cloud stays 4 more seconds.
        assert_eq!(advance_smoke_clouds(&mut tracked, &[], 121.1).len(), 1);
        assert_eq!(advance_smoke_clouds(&mut tracked, &[], 125.0).len(), 1);
        assert_eq!(advance_smoke_clouds(&mut tracked, &[], 125.2).len(), 0);
    }

    /// A new grenade that reuses the edict slot (another serial) is a new cloud, the old one
    /// lingers on its own.
    #[test]
    fn gap_262_a_reused_edict_slot_is_a_new_cloud() {
        let mut tracked = Vec::new();
        let a = Vec3::new(0.0, 0.0, 0.0);
        let b = Vec3::new(500.0, 0.0, 0.0);
        advance_smoke_clouds(&mut tracked, &[(edict(9), a)], 10.0);
        let reused = EdictId {
            index: 9,
            serial: 2,
        };
        let clouds = advance_smoke_clouds(&mut tracked, &[(reused, b)], 11.0);
        assert_eq!(clouds.len(), 2);
        let clouds = advance_smoke_clouds(&mut tracked, &[(reused, b)], 15.5);
        assert_eq!(clouds.len(), 1);
        assert_eq!(clouds[0].center, b);
    }

    /// GAP-099 (flash part): a flash holds its whole `blind_alpha` for the hold time, then fades
    /// linearly to nothing over the fade time.
    #[test]
    fn gap_099_the_flash_alpha_holds_blind_alpha_then_fades() {
        let mut p = Player::new(800);
        p.blind(10.0, 0.99, 2.0, 3.0, 200);
        // During the hold: the full alpha, not scaled by the short `blind_until_time`.
        let hold = compute_flash_alpha(&p, 11.5);
        assert!((hold - 200.0 / 255.0).abs() < 1e-5, "{hold}");
        // Half way through the fade.
        let mid = compute_flash_alpha(&p, 13.5);
        assert!((mid - 100.0 / 255.0).abs() < 1e-4, "{mid}");
        assert_eq!(compute_flash_alpha(&p, 15.1), 0.0);
    }
}
