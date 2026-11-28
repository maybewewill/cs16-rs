//! `cs-game`: the game logic of Counter-Strike 1.6 behind the server engine's [`GameDll`]
//! boundary (the `mp.dll` of the original), ported from ReGameDLL_CS. It reaches the engine only
//! through [`EngineApi`].
//!
//! This is the foundation: the entity registry ([`entity`]), the world and the static entities
//! of a map ([`world`]) and [`CsGame`], which dispatches the engine's calls to the entities. The
//! players are in [`player`]: their lifecycle, damage, death and movement; [`teams`] and [`menus`]
//! take them from the team menu into the game, and [`rules`] runs the rounds, the match and the
//! map cycle (`CHalfLifeMultiplay`); [`chat`] carries what the players say to each other, their
//! names and the text messages of the HUD; [`hud_misc`] has the radio, the radar, the status bar
//! and the night vision; [`buy`] has the buy zones and the purchase of the equipment. The dead
//! and the spectators watch through [`observer`].

pub mod amxx_hooks;
pub mod bots;
pub mod breakables;
pub mod bullets;
pub mod buttons;
pub mod buy;
pub mod chat;
pub mod cycler;
pub mod doors;
pub mod encoders;
pub mod entity;
pub mod env;
pub mod fullpack;
pub mod gibs;
pub mod grenade;
mod hint;
pub mod hl_items;
pub mod hostage;
pub mod hostage_localnav;
pub mod hud_misc;
pub mod intro;
pub mod inventory;
pub mod io;
pub mod items;
pub mod kz;
pub mod mapcycle;
pub mod menus;
mod messages;
pub mod mod_hooks;
pub mod money;
pub mod movers;
pub mod observer;
pub mod player;
mod player_anim;
mod pmove;
pub mod rules;
mod score;
pub mod spray;
mod suit;
pub mod targets;
pub mod teams;
pub mod triggers;
pub mod vip;
mod voice;
mod vote;
pub mod weapons;
pub mod world;
pub mod zones;

use cs_engine::{EdictId, EngineApi, GameDll};
use cs_proto48::delta::{DeltaMarks, GoldSrcClientData, GoldSrcEntityState, GoldSrcUserCmd};
use cs_proto48::usermsg::UserMsgRegistry;
use cs_sim::pm::{PmShared, pm_init};
use glam::Vec3;

pub use entity::{GameEntity, create_entity};

use entity::{attach, with_entity};
use player::{MAX_PLAYERS, Player};

/// Recorded practice impact / wallbang entry (`sv_showimpacts`).
#[derive(Debug, Clone, PartialEq)]
pub struct PracticeImpact {
    pub origin: Vec3,
    pub exit: Option<Vec3>,
    pub wallbang_line: Option<String>,
}

/// Per-attacker-to-victim damage accumulator within a single round (`sv_damage_print`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RoundDamageEntry {
    pub damage: i32,
    pub hits: u16,
    pub headshots: u16,
}

/// What the game keeps outside its entities: handed to every entity call.
pub struct GameState {
    /// `UTIL_IsGame("czero")`: the game directory is Condition Zero's. Retail Counter-Strike
    /// (`cstrike`, the default) is not, and then `UpdateLocation` sends nothing.
    pub is_czero: bool,
    /// The spawn point the last counter-terrorist spawned at (`g_pLastCTSpawn`).
    pub last_ct_spawn: Option<EdictId>,
    /// The spawn point the last terrorist spawned at (`g_pLastTerroristSpawn`).
    pub last_t_spawn: Option<EdictId>,
    /// The players, by slot, from `client_put_in_server` to `client_disconnect`.
    pub players: Box<[Option<Player>; MAX_PLAYERS]>,
    /// The message of the day, the bytes of `motd.txt` (`motdfile`): empty for none. See
    /// [`CsGame::load_motd`].
    pub motd: Vec<u8>,
    /// `m_iNumTerroristWins`: the rounds the terrorists have won, for `TeamScore`.
    pub num_terrorist_wins: i32,
    /// `m_iNumCTWins`: the rounds the counter-terrorists have won, for `TeamScore`.
    pub num_ct_wins: i32,
    /// The state of the round rules (`CHalfLifeMultiplay`); new for every map.
    pub rules: rules::Rules,
    /// `g_pMapInfo`: what the map's `info_map_parameters` says, if it has one ([`zones`]).
    pub map_info: Option<zones::MapInfo>,
    /// `mapcycle.txt` (or `mapcyclefile` cvar): the maps the match goes through. Outlives the map
    /// ([`CsGame::load_map_cycle`]).
    pub map_cycle: mapcycle::MapCycle,
    /// Filename last loaded into [`Self::map_cycle`], mirrored from retail `szLastMapCycleFile`
    /// (`mp.dll 0x10131478`) so `ChangeLevel` reloads when `mapcyclefile` changes.
    pub(crate) map_cycle_file: String,
    /// How many players have entered the server since the game started (the user id the team
    /// balance orders by).
    pub(crate) join_counter: u32,
    /// `gInitHUD` (player.cpp:31): true until the first `UpdateClientData` that starts a HUD over
    /// has run, in the life of the game module (it is not reset with the map). `Precache` makes a
    /// player start its HUD over while it is set; `Spawn` does so whatever it is.
    pub init_hud_global: bool,
    /// The map briefings that exist and are not empty: `maps/<map>.txt` and `maps/default.txt`
    /// (`CWorld::Spawn` loads one with `LOAD_FILE_FOR_ME` and precaches it as a generic file).
    /// Read by [`CsGame::load_motd`]; assumption: a file that exists is not empty.
    briefings: std::collections::BTreeSet<String>,
    /// State of the game's own random numbers (`RANDOM_LONG`).
    rng: u32,
    /// The statics of `pm_shared` (the stuck table, the texture materials, the wade-step skip
    /// counter), built by `PM_Init` ([`CsGame::load_motd`] reads `sound/materials.txt` for it).
    pm_shared: Box<PmShared>,
    /// The `delay` and `killtarget` keys of the map entities that have them
    /// (`CBaseDelay::m_flDelay`, `m_iszKillTarget`), by edict: what [`targets::use_targets`]
    /// reads for the entity that is being used up, which is out of its edict at the time.
    pub(crate) delay_keys: std::collections::HashMap<EdictId, targets::DelayKeys>,
    /// Global `CLocalNav` state (`node_value` CPU budget, FIFO queue, registered hostages).
    pub(crate) hostage_nav: hostage_localnav::LocalNavManager,
    /// `g_iHostageNumber`: 1-based counter incremented as each hostage spawns on the map.
    pub(crate) next_hostage_number: u8,
    /// Server-side engine bots (`BotManager`).
    pub(crate) bots: Box<bots::BotManager>,
    /// Optional VFS handle for loading map `.nav` meshes and `BotProfile.db`.
    pub(crate) vfs: Option<cs_vfs::Vfs>,
    /// Named global states controlled by `env_global` (`0=Off, 1=On, 2=Dead`).
    pub(crate) global_states: std::collections::BTreeMap<String, i32>,
    /// Active map fog from `env_fog` (`(rgb, density)`).
    pub(crate) map_fog: Option<([u8; 3], f32)>,
    /// Active map weather from `env_rain`/`func_rain` (`1`) or `env_snow`/`func_snow` (`2`).
    pub(crate) weather: u8,
    /// `sv.lastcheck` and `sv.lastchecktime` of the engine's `PF_FindClientInPvs`: the client it
    /// currently offers, and when it picked it (`env_sound` asks for it, see [`env`]).
    pub(crate) client_check: (usize, f64),
    /// `bodyque` corpse ring edicts and next slot index.
    pub(crate) bodyque: Vec<EdictId>,
    pub(crate) bodyque_head: usize,
    /// Active world sounds tracked for `soundent`: origin, `bits_SOUND_*` type, expiry time and
    /// volume (`CSound`).
    pub(crate) world_sounds: Vec<(Vec3, i32, f64, i32)>,
    /// `CBasePlayer::m_iMapVote` per player slot: the 1-based map-cycle index voted for, 0 none.
    pub(crate) map_votes: [i32; MAX_PLAYERS],
    /// `CBasePlayer::m_iVoteKickUserID` per player slot: the `userid` voted to kick, 0 none.
    pub(crate) kick_votes: [i32; MAX_PLAYERS],
    /// `CHalfLifeMultiplay::m_iMapVotes[1..=100]`: the votes each map of the cycle was last
    /// counted with (`CountMapVotes`); index 0 is unused.
    /// `gDisplayTitle`: `worldspawn` `gametitle` makes the first client data carry `GameTitle`.
    pub(crate) display_title: bool,
    pub(crate) map_vote_counts: [i32; vote::MAX_MAP_VOTES + 1],
    /// Recorded practice bullet impacts and wallbang exits (`sv_showimpacts`).
    pub practice_impacts: std::collections::VecDeque<PracticeImpact>,
    /// Per-round `[attacker_slot][victim_slot]` damage ledger for `sv_damage_print`.
    pub round_damage: [[RoundDamageEntry; MAX_PLAYERS]; MAX_PLAYERS],
    /// Whether `sv_damage_print` already sent this round's summary to `slot` (e.g. on death).
    pub damage_printed: [bool; MAX_PLAYERS],
    /// Built-in KZ checkpoints, map timer leaderboard, and server-side JumpStats.
    pub kz: Box<kz::KzState>,
    /// `CVoiceGameMgr`: bans and voice masks.
    pub(crate) voice: voice::VoiceMgr,
    /// Optional ABI v2 ReAPI hook receiver installed by a mod host (`None` in vanilla).
    pub(crate) hook_sink: Option<Box<dyn mod_hooks::CsHookSink>>,
    /// Declarative custom weapons registered by mods and per-player active weapon bindings.
    pub custom_weapons: mod_hooks::CustomWeaponRegistry,
    /// Active driver slot per `func_vehicle` edict, mirrored out of the entity private data so
    /// re-entrant `blocked` -> `take_damage` -> `score::player_killed` lookups still resolve the
    /// driver while `FuncVehicle` is checked out via [`entity::with_entity`].
    pub(crate) vehicle_drivers: std::collections::HashMap<EdictId, u8>,
    /// Every call the dispatch delivered to a `test_dispatch` entity. For tests only (feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub dispatch_log: Vec<entity::DispatchEvent>,
}

#[inline(never)]
fn boxed_empty_players() -> Box<[Option<Player>; MAX_PLAYERS]> {
    let mut v = Vec::with_capacity(MAX_PLAYERS);
    v.resize_with(MAX_PLAYERS, || None);
    v.into_boxed_slice()
        .try_into()
        .unwrap_or_else(|_| unreachable!("players vec always has MAX_PLAYERS entries"))
}

#[inline(never)]
fn boxed_pm_shared(materials: Option<&[u8]>) -> Box<PmShared> {
    Box::new(pm_init(materials))
}

#[inline(never)]
fn boxed_bot_manager() -> Box<bots::BotManager> {
    Box::new(bots::BotManager::default())
}

#[inline(never)]
fn boxed_kz_state() -> Box<kz::KzState> {
    Box::new(kz::KzState::default())
}

impl GameState {
    #[cfg(test)]
    #[inline(never)]
    fn new() -> Self {
        *Self::new_boxed()
    }

    #[inline(never)]
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            is_czero: false,
            last_ct_spawn: None,
            last_t_spawn: None,
            players: boxed_empty_players(),
            motd: Vec::new(),
            num_terrorist_wins: 0,
            num_ct_wins: 0,
            rules: rules::Rules::default(),
            map_info: None,
            map_cycle: mapcycle::MapCycle::default(),
            map_cycle_file: String::new(),
            join_counter: 0,
            init_hud_global: true,
            briefings: std::collections::BTreeSet::new(),
            rng: 0x2545_f491,
            pm_shared: boxed_pm_shared(None),
            delay_keys: std::collections::HashMap::new(),
            hostage_nav: hostage_localnav::LocalNavManager::default(),
            next_hostage_number: 0,
            bots: boxed_bot_manager(),
            vfs: None,
            global_states: std::collections::BTreeMap::new(),
            map_fog: None,
            weather: 0,
            client_check: (0, 0.0),
            bodyque: Vec::new(),
            bodyque_head: 0,
            world_sounds: Vec::new(),
            map_votes: [0; MAX_PLAYERS],
            kick_votes: [0; MAX_PLAYERS],
            display_title: false,
            map_vote_counts: [0; vote::MAX_MAP_VOTES + 1],
            practice_impacts: std::collections::VecDeque::new(),
            round_damage: [[RoundDamageEntry::default(); MAX_PLAYERS]; MAX_PLAYERS],
            damage_printed: [false; MAX_PLAYERS],
            kz: boxed_kz_state(),
            voice: voice::VoiceMgr::default(),
            hook_sink: None,
            custom_weapons: mod_hooks::CustomWeaponRegistry::default(),
            vehicle_drivers: std::collections::HashMap::new(),
            #[cfg(feature = "test-hooks")]
            dispatch_log: Vec::new(),
        })
    }

    /// A random number in `lo..=hi` (xorshift32: the engine offers the game no generator).
    pub(crate) fn random_range(&mut self, lo: i32, hi: i32) -> i32 {
        random_in(&mut self.rng, lo, hi)
    }

    /// Forgets what belonged to the previous map.
    fn reset_map(&mut self) {
        self.last_ct_spawn = None;
        self.last_t_spawn = None;
        self.num_terrorist_wins = 0;
        self.num_ct_wins = 0;
        self.rules = rules::Rules::default();
        self.delay_keys.clear();
        self.map_info = None;
        self.hostage_nav.reset();
        self.next_hostage_number = 0;
        self.bots.reset();
        self.global_states.clear();
        self.map_fog = None;
        self.weather = 0;
        self.client_check = (0, 0.0);
        self.bodyque.clear();
        self.bodyque_head = 0;
        self.world_sounds.clear();
        self.map_votes = [0; MAX_PLAYERS];
        self.kick_votes = [0; MAX_PLAYERS];
        self.map_vote_counts = [0; vote::MAX_MAP_VOTES + 1];
        self.practice_impacts.clear();
        for row in &mut self.round_damage {
            row.fill(RoundDamageEntry::default());
        }
        self.damage_printed = [false; MAX_PLAYERS];
        self.kz.reset_map();
        self.custom_weapons.clear_all_players();
        self.vehicle_drivers.clear();
    }
}

/// One step of the game's generator (xorshift32) over `state`, a number in `lo..=hi`.
pub(crate) fn random_in(state: &mut u32, lo: i32, hi: i32) -> i32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    let span = hi.wrapping_sub(lo).wrapping_add(1).max(1) as u32;
    lo.wrapping_add((*state % span) as i32)
}

/// The game: [`GameState`] (with the players) and the entities (in the private data of their
/// edicts).
pub struct CsGame {
    state: Box<GameState>,
    /// `g_PVSStatus`: when each client last saw each entity ([`fullpack`]).
    pvs_history: fullpack::PvsHistory,
}

impl Default for CsGame {
    fn default() -> Self {
        Self::new()
    }
}

impl CsGame {
    /// A game with no map: the entities arrive through `spawn_entity` as the engine activates a
    /// map.
    #[inline(never)]
    pub fn new() -> Self {
        Self {
            state: GameState::new_boxed(),
            pvs_history: fullpack::PvsHistory::default(),
        }
    }

    /// Heap-allocated variant of [`Self::new`] so callers on tight stacks (e.g. 1 MiB Windows
    /// default threads) never materialize game state on their own frame.
    #[inline(never)]
    pub fn new_boxed() -> Box<Self> {
        Box::new(Self::new())
    }

    /// Enables automatic `bot_quota` maintenance (used by `--proto48` dedicated servers; disabled
    /// by default because `cs-cvar` defaults `bot_quota` to `"9"` for the legacy offline client).
    pub fn enable_cvar_bot_quota(&mut self) {
        self.state.bots.quota_enabled = true;
    }

    /// Whether the bot navigation mesh has been built/loaded: it is built on the first frame
    /// that has a bot, so a server without bots never builds it.
    pub fn bot_nav_built(&self) -> bool {
        self.state.bots.nav_mesh.is_some()
    }

    /// Returns the active ZBot navigation mesh, if loaded or generated.
    pub fn bot_nav_mesh(&self) -> Option<&cs_bot::nav_mesh::NavMesh> {
        self.state.bots.nav_mesh.as_ref()
    }

    /// Returns the active ZBot settings.
    pub fn bot_settings(&self) -> &cs_bot::tactics::BotSettings {
        &self.state.bots.settings
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn debug_bot_summary(&self, eng: &EngineApi<'_>) -> String {
        bots::debug_summary(&self.state, eng)
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn bot_hurry_until(&self, slot: u8) -> Option<f32> {
        bots::bot_hurry_until(&self.state, slot)
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_nav_mesh(&mut self, mesh: cs_bot::nav_mesh::NavMesh) {
        self.state.bots.nav_mesh = Some(mesh);
    }

    /// Attaches a VFS handle and loads `BotProfile.db` (falling back to the built-in roster).
    pub fn load_bot_assets(&mut self, vfs: &cs_vfs::Vfs) {
        self.state.vfs = Some(vfs.clone());
        self.state.bots.load_profile_db(vfs, "BotProfile.db");
    }

    /// Reads the message of the day, `motd.txt` of the game directories (`LOAD_FILE_FOR_ME` of
    /// the `motdfile` cvar, which is not read: the name is fixed at its default), through
    /// `vfs`. A missing file means no
    /// message of the day, as in `SendMOTDToClient`, which then sends the server name alone.
    ///
    /// Also `PM_Init`: builds the statics of `pm_shared` from `sound/materials.txt` (the footstep
    /// materials of the textures). A missing file gives an empty table, every texture concrete.
    pub fn load_motd(&mut self, vfs: &cs_vfs::Vfs) {
        self.load_motd_file(vfs, "motd.txt");
    }

    /// Reads the message of the day from `motdfile` (defaulting to `motd.txt` when empty).
    pub fn load_motd_file(&mut self, vfs: &cs_vfs::Vfs, motdfile: &str) {
        self.load_bot_assets(vfs);
        let path = if motdfile.trim().is_empty() {
            "motd.txt"
        } else {
            motdfile.trim()
        };
        self.state.pm_shared =
            boxed_pm_shared(vfs.read_bytes("sound/materials.txt").ok().as_deref());
        self.state.briefings = vfs
            .list_dir("maps", Some("txt"))
            .into_iter()
            // `list_dir` names are lower case (`Vfs::normalize`).
            .map(|name| format!("maps/{name}"))
            .collect();
        self.state.motd = match vfs.read_bytes(path) {
            Ok(bytes) => bytes,
            Err(cs_vfs::VfsError::NotFound(_)) => Vec::new(),
            Err(err) => {
                tracing::warn!(%err, path, "motdfile could not be read");
                Vec::new()
            }
        };
    }

    /// Reads the map cycle, `mapcycle.txt`, through `vfs` (see [`mapcycle::MapCycle::load`]); the
    /// match asks for the next map of it when it ends.
    pub fn load_map_cycle(&mut self, vfs: &cs_vfs::Vfs) {
        if self.state.vfs.is_none() {
            self.state.vfs = Some(vfs.clone());
        }
        self.state.map_cycle = mapcycle::MapCycle::load(vfs);
        self.state.map_cycle_file = "mapcycle.txt".to_string();
    }

    pub fn state(&self) -> &GameState {
        &self.state
    }

    pub fn state_mut(&mut self) -> &mut GameState {
        &mut self.state
    }

    /// Installs an ABI v2 ReAPI gameplay hook sink on this game instance, returning any previous sink.
    pub fn set_hook_sink(
        &mut self,
        sink: Box<dyn mod_hooks::CsHookSink>,
    ) -> Option<Box<dyn mod_hooks::CsHookSink>> {
        self.state.hook_sink.replace(sink)
    }

    /// Removes and returns the currently installed hook sink, if any.
    pub fn take_hook_sink(&mut self) -> Option<Box<dyn mod_hooks::CsHookSink>> {
        self.state.hook_sink.take()
    }

    /// Precaches stock mod VFX sprites and all registered custom weapon models/sounds.
    ///
    /// Called only by mod hosts right after `CsGame::server_activate` (before the engine locks
    /// precaches) so vanilla servers without mods preserve exact stock precache indices.
    pub fn precache_mod_resources(&mut self, eng: &mut EngineApi<'_>) {
        mod_hooks::precache_vfx_sprites(eng);
        self.state.custom_weapons.precache_all(eng);
    }

    /// Spawns the player of `slot` on `team` with appearance `class` (1 to 4, 0 the team's
    /// default), as `jointeam`/`joinclass` do (see [`teams`]), without the menus. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn spawn_player(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        team: player::Team,
        class: u8,
    ) -> bool {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            teams::mark_joined(p);
        }
        player::spawn(&mut self.state, eng, slot, team, class)
    }

    /// Respawns the player of `slot` on its team (`respawn()`). For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn respawn_player(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> bool {
        player::respawn_player(&mut self.state, eng, slot)
    }

    /// Hurts the player of `slot` as `attacker` (a player's slot; `None` the world) would, with
    /// `TakeDamage`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn damage_player(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        attacker: Option<u8>,
        damage: f32,
        bits: u32,
    ) -> bool {
        let attacker = attacker.map(|a| eng.client_edict(a));
        player::take_damage(&mut self.state, eng, slot, attacker, attacker, damage, bits)
    }

    /// Sets the hit group the player of `slot` was last hit in (`m_LastHitGroup`; 1 is the
    /// head). For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_last_hit_group(&mut self, slot: u8, group: i32) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.last_hit_group = group;
        }
    }

    /// Hurts the player of `slot` as `TakeDamage` with the given attacker and inflictor edicts
    /// (either may be `None`, the world). For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn damage_player_by(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        attacker: Option<EdictId>,
        inflictor: Option<EdictId>,
        damage: f32,
        bits: u32,
    ) -> bool {
        player::take_damage(
            &mut self.state,
            eng,
            slot,
            inflictor,
            attacker,
            damage,
            bits,
        )
    }

    /// Gives the player of `slot` night vision (`m_bHasNightVision`, which the buy menu sets).
    /// `false` when nobody is in that slot. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn grant_night_vision(&mut self, slot: u8) -> bool {
        let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        else {
            return false;
        };
        p.has_night_vision = true;
        true
    }

    /// Sets `m_flVelocityModifier` of the player of `slot`. `false` when nobody is in that slot.
    /// For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_velocity_modifier(&mut self, slot: u8, value: f32) -> bool {
        let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        else {
            return false;
        };
        p.velocity_modifier = value;
        true
    }

    /// `m_flVelocityModifier` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn velocity_modifier(&self, slot: u8) -> Option<f32> {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map(|p| p.velocity_modifier)
    }

    /// `(edict number, is a player, has a model)` of each physent the movement of the player of
    /// `slot` sees, as `EnginePmWorld` answers `PmWorld::physent_is_player` and
    /// `physent_has_model`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn pm_world_flags(&self, eng: &mut EngineApi<'_>, slot: u8) -> Vec<(i32, bool, bool)> {
        pmove::world_flags(eng, slot)
    }

    /// Gives the player of `slot` the weapon `behavior` with `clip` rounds loaded and `reserve`
    /// rounds of its ammo, without the pickup rules (`AddPlayerItem` and `GiveNamedItem` of
    /// [`crate::inventory`] have them).
    /// `false` when nobody is in that slot or the weapon has no inventory slot. For tests only
    /// (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn give_weapon(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        behavior: Box<dyn weapons::WeaponBehavior>,
        clip: i32,
        reserve: i32,
    ) -> bool {
        weapons::core::give_weapon(&mut self.state, eng, slot, behavior, clip, reserve)
    }

    /// `SelectItem` for weapon `id` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn select_weapon(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        id: weapons::WeaponId,
    ) -> bool {
        weapons::core::select_item(&mut self.state, eng, slot, id)
    }

    /// The fields of weapon `id` the player of `slot` carries, to read or change. For tests only
    /// (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn weapon_mut(&mut self, slot: u8, id: weapons::WeaponId) -> Option<&mut weapons::Weapon> {
        let p = self.state.players.get_mut(usize::from(slot))?.as_mut()?;
        let (s, i) = p.find_item(id)?;
        Some(&mut p.items[s][i].weapon)
    }

    /// The weapons the player of `slot` carries, by inventory slot (primary first), the newest
    /// of a slot first. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn carried_weapons(&self, slot: u8) -> Vec<weapons::WeaponId> {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map(|p| p.items.iter().flatten().map(|i| i.weapon.id).collect())
            .unwrap_or_default()
    }

    /// Sets `m_pLastItem` of the player of `slot`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_last_item(&mut self, slot: u8, id: Option<weapons::WeaponId>) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.last_item = id;
        }
    }

    /// Drops weapon `id` of the player of `slot` in a box that lives `life` seconds (`DropPlayerItem`
    /// makes it `ITEM_KILL_DELAY`). The box's edict. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn drop_weapon_with_life(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        id: weapons::WeaponId,
        life: f32,
    ) -> Option<EdictId> {
        let model = inventory::cs_model_name(id)?;
        let ent = eng.client_edict(slot);
        let v = eng.ent(ent)?;
        let (origin, angles) = (v.origin, v.angles);
        inventory::create_weapon_box(
            &mut self.state,
            eng,
            Some(slot),
            id,
            model,
            origin,
            angles,
            Vec3::ZERO,
            life,
            false,
        )
    }

    /// `pev->weapons` and `m_bHasPrimary` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn weapons_mask(&self, slot: u8) -> Option<(u32, bool)> {
        let p = self.state.players.get(usize::from(slot))?.as_ref()?;
        Some((p.weapons, p.has_primary))
    }

    /// `(m_flNextAttack, m_bCanShoot, the active weapon, m_iFOV, m_iClientFOV)` of the player of
    /// `slot`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn player_weapon_state(
        &self,
        slot: u8,
    ) -> Option<(f32, bool, Option<weapons::WeaponId>, u8, u8)> {
        let p = self.state.players.get(usize::from(slot))?.as_ref()?;
        Some((
            p.next_attack,
            p.can_shoot,
            p.active_item,
            p.fov,
            p.client_fov,
        ))
    }

    /// `CBasePlayer::SetAnimation(anim)` for the player of `slot`, with `m_LastHitGroup` set to
    /// `hit_group` first. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_animation(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        anim: weapons::core::PlayerAnim,
        hit_group: i32,
    ) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.last_hit_group = hit_group;
        }
        player_anim::set_animation(&mut self.state, eng, slot, anim);
    }

    /// `m_Activity` and `m_IdealActivity` of the player of `slot`, and whether the sequence has
    /// finished (`m_fSequenceFinished`). For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn anim_state(&self, slot: u8) -> Option<(i32, i32, bool)> {
        let a = &self.state.players.get(usize::from(slot))?.as_ref()?.anim;
        Some((a.activity, a.ideal_activity, a.sequence_finished))
    }

    /// Sets `m_szAnimExtention` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_anim_extension(&mut self, slot: u8, ext: &str) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.anim_extension = ext.to_string();
        }
    }

    /// Sets `m_flNextAttack` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_next_attack(&mut self, slot: u8, value: f32) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.next_attack = value;
        }
    }

    /// Sets `m_iFOV` of the player of `slot` (a zoom, which a weapon would set). For tests only
    /// (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_fov(&mut self, slot: u8, fov: u8) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.fov = fov;
        }
    }

    /// `m_rgAmmo[index]` of the player of `slot`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn player_ammo(&self, slot: u8, index: usize) -> Option<i32> {
        self.state
            .players
            .get(usize::from(slot))?
            .as_ref()?
            .ammo
            .get(index)
            .copied()
    }

    /// `m_rgAmmo[index] = value` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_player_ammo(&mut self, slot: u8, index: usize, value: i32) {
        if let Some(a) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
            .and_then(|p| p.ammo.get_mut(index))
        {
            *a = value;
        }
    }

    /// The legacy `ammo_*` counters of `TabulateAmmo` of the player of `slot`. For tests only
    /// (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn tabulated_ammo(&self, slot: u8) -> Option<[i32; 10]> {
        Some(
            self.state
                .players
                .get(usize::from(slot))?
                .as_ref()?
                .tabulated_ammo,
        )
    }

    /// Ends the freeze period now (`OnRoundFreezeEnd`). For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn end_freeze_period(&mut self, eng: &mut EngineApi<'_>) {
        rules::on_round_freeze_end(&mut self.state, eng);
    }

    /// Sets `m_bGameOver` (no intermission). For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn force_game_over(&mut self, over: bool) {
        self.state.rules.force_game_over(over);
    }

    /// Closes the scope of the player of `slot` as a shot does (`m_bResumeZoom`, with
    /// `m_iLastZoom`). For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_resume_zoom(&mut self, slot: u8, last_zoom: i32) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.resume_zoom = true;
            p.last_zoom = last_zoom;
        }
    }

    /// Sets `m_bIsDefusing` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_defusing(&mut self, slot: u8, defusing: bool) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.is_defusing = defusing;
        }
    }

    /// Gives `weapon_c4` to `slot` and marks `has_c4 = true` / backpack body = 1. For tests
    /// only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_give_c4(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> bool {
        let already = self
            .state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.find_item(weapons::WeaponId::C4).is_some());
        if !already && !inventory::give_named_item(&mut self.state, eng, slot, "weapon_c4") {
            return false;
        }
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.has_c4 = true;
            if let Ok(i) = usize::try_from(weapons::ammo_index("C4")) {
                p.ammo[i] = 1;
            }
        }
        if let Some(v) = eng.ent_mut(eng.client_edict(slot)) {
            v.body = 1;
        }
        buy::set_bomb_icon(&self.state, eng, slot, false);
        true
    }

    /// Gives `weapon_c4` to `slot` via `CBasePlayer::MakeBomber` (`rules::give_c4`). For tests
    /// only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn give_c4(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> bool {
        rules::give_c4(&mut self.state, eng, slot)
    }

    /// Sets `m_bHasDefuser` of the player of `slot`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_defuser(&mut self, slot: u8, has: bool) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.has_defuser = has;
        }
    }

    /// Starts a progress bar of `seconds` on the player of `slot` (`SetProgressBarTime`) and
    /// puts the night vision goggles of the player on or off. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_progress_bar(&mut self, eng: &mut EngineApi<'_>, slot: u8, seconds: i32) {
        player::set_progress_bar_time(&mut self.state, eng, slot, seconds);
    }

    /// See [`Self::test_set_progress_bar`].
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_night_vision_on(&mut self, slot: u8, on: bool) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.night_vision_on = on;
        }
    }

    /// The live world sounds (`CSoundEnt`): origin, type, expiry time and volume. For tests only
    /// (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_world_sounds(&self) -> Vec<(Vec3, i32, f64, i32)> {
        self.state.world_sounds.clone()
    }

    /// Sets `m_rgAmmo[index]` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_ammo(&mut self, slot: u8, index: usize, count: i32) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
            && let Some(a) = p.ammo.get_mut(index)
        {
            *a = count;
        }
    }

    /// `m_rgAmmo[index]` of the player of `slot` (0 for none). For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_ammo(&self, slot: u8, index: usize) -> i32 {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .and_then(|p| p.ammo.get(index).copied())
            .unwrap_or(0)
    }

    /// Sets `m_iKevlar` and the armor value of the player of `slot`. For tests only (cargo
    /// feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_kevlar(&mut self, slot: u8, kevlar: player::ArmorType, armor: f32) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.kevlar = kevlar;
            p.armor = armor;
        }
    }

    /// Sets `m_bNotKilled` of the player of `slot` (false: the next spawn takes its items). For
    /// tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_not_killed(&mut self, slot: u8, not_killed: bool) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.not_killed = not_killed;
        }
    }

    /// Runs `ResetMaxSpeed` of the player of `slot`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn reset_max_speed(&self, eng: &mut EngineApi<'_>, slot: u8) {
        player::reset_max_speed(&self.state, eng, slot);
    }

    /// Runs `RestartRound` now (not the delayed `sv_restart`). For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn restart_round_now(&mut self, eng: &mut EngineApi<'_>) {
        rules::restart_round(&mut self.state, eng);
    }

    /// Uses the entity `id` (`CBaseEntity::Use` with no activator, `USE_TOGGLE`). For tests only
    /// (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_use_entity(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        entity::with_entity(&mut self.state, eng, id, |entity, g, eng| {
            entity.use_(g, eng, id, None, None, crate::entity::UseType::Toggle, 0.0);
        });
    }

    /// Uses the entity `id` with the use type `use_type` (no activator). For tests only (cargo
    /// feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_use_entity_typed(
        &mut self,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        use_type: crate::entity::UseType,
    ) {
        entity::with_entity(&mut self.state, eng, id, |entity, g, eng| {
            entity.use_(g, eng, id, None, None, use_type, 0.0);
        });
    }

    /// Damages entity `id` as `TakeDamage` for tests (`test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_damage_entity(
        &mut self,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        attacker: Option<EdictId>,
        damage: f32,
        bits: u32,
    ) -> bool {
        entity::take_damage_of(&mut self.state, eng, id, attacker, attacker, damage, bits)
    }

    /// Uses the entity `id` with `activator` (`USE_USE`). For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_use_entity_by(&mut self, eng: &mut EngineApi<'_>, id: EdictId, activator: EdictId) {
        entity::with_entity(&mut self.state, eng, id, |entity, g, eng| {
            entity.use_(
                g,
                eng,
                id,
                Some(activator),
                Some(activator),
                crate::entity::UseType::Toggle,
                0.0,
            );
        });
    }

    /// Makes and spawns an entity of `classname` with the map `keys` now, as the map loader
    /// does; `None` when the class is unknown or its spawn refuses. For tests only (cargo
    /// feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_spawn_entity(
        &mut self,
        eng: &mut EngineApi<'_>,
        classname: &str,
        keys: &[(String, String)],
    ) -> Option<EdictId> {
        let mut entity = entity::create_entity(classname)?;
        let id = eng.create_entity(classname)?;
        eng.apply_map_keys(id, keys);
        if !entity.spawn(eng, id, keys) {
            eng.remove_entity(id);
            return None;
        }
        if entity.is_delay() {
            targets::note_keys(&mut self.state, id, keys);
        }
        entity::attach(eng, id, entity);
        eng.link_entity(id, false);
        Some(id)
    }

    /// Gives or takes the suit bit of `slot` (`pev->weapons & (1 << WEAPON_SUIT)`) and tells
    /// whether the player carries the long-jump module. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_set_suit(&mut self, slot: u8, suit: bool) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            if suit {
                p.weapons |= 1 << weapons::WEAPON_SUIT;
            } else {
                p.weapons &= !(1 << weapons::WEAPON_SUIT);
            }
        }
    }

    /// Whether `slot` has the suit bit, the long-jump module and the counters of the antidote
    /// and security items. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_hl_items(&self, slot: u8) -> Option<(bool, bool, [i32; 4])> {
        let p = self.state.players.get(usize::from(slot))?.as_ref()?;
        Some((
            p.weapons & (1 << weapons::WEAPON_SUIT) != 0,
            p.long_jump,
            p.rg_items,
        ))
    }

    /// `GiveNamedItem` for `slot`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn test_give_named_item(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        classname: &str,
    ) -> bool {
        inventory::give_named_item(&mut self.state, eng, slot, classname)
    }

    /// Puts the player of `slot` at `origin`, stopped, to place a player
    /// mid-air or elsewhere in tests. `false` when nobody is in that slot. For tests only
    /// (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn place_player(&mut self, eng: &mut EngineApi<'_>, slot: u8, origin: Vec3) -> bool {
        if self
            .state
            .players
            .get(usize::from(slot))
            .is_none_or(Option::is_none)
        {
            return false;
        }
        let id = eng.client_edict(slot);
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.basevelocity = Vec3::ZERO;
            v.friction = 1.0;
            v.flags &= !(cs_engine::consts::FL_ONGROUND | cs_engine::consts::FL_BASEVELOCITY);
        }
        eng.set_origin(id, origin);
        buy::sync_buy_signal_after_move(&mut self.state, eng, slot);
        true
    }

    /// `m_iFlashBattery` of the player of `slot`. For tests only (cargo feature `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn flash_battery(&self, slot: u8) -> Option<i32> {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map(|p| p.flash_battery)
    }

    /// Sets `m_iFlashBattery` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_flash_battery(&mut self, slot: u8, battery: i32) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.flash_battery = battery;
        }
    }

    /// Sets `m_flDisplayHistory` of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn set_display_history(&mut self, slot: u8, history: u32) {
        if let Some(p) = self
            .state
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        {
            p.display_history = history;
        }
    }

    /// `m_flDisplayHistory` (`DHF_*`) of the player of `slot`. For tests only (cargo feature
    /// `test-hooks`).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn display_history(&self, slot: u8) -> Option<u32> {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map(|p| p.display_history)
    }
}

impl GameDll for CsGame {
    fn usermsgs(&self) -> UserMsgRegistry {
        messages::link_user_messages()
    }

    /// Every entity of the map has spawned: starts the rules of the map
    /// (the freeze period before the first round).
    fn server_activate(&mut self, eng: &mut EngineApi<'_>) {
        // `ServerActivate`: `g_pMapInfo->CheckMapInfo()`, `ReadMultiplayCvars()` and
        // `CheckMapConditions()` (the last two are the constructor's of the rules here).
        if let Some(vfs) = self.state.vfs.clone() {
            if let Some(motdfile) = eng.cvar_str("motdfile") {
                self.load_motd_file(&vfs, &motdfile);
            }
            if let Some(cycle) = eng.cvar_str("mapcyclefile")
                && !cycle.trim().is_empty()
            {
                let trimmed = cycle.trim();
                if !self.state.map_cycle_file.eq_ignore_ascii_case(trimmed) {
                    self.state.map_cycle = mapcycle::MapCycle::load_from(&vfs, trimmed);
                    self.state.map_cycle_file = trimmed.to_string();
                }
            }
        }
        self.state.rules = rules::Rules::new(eng);
        zones::check_map_info(&mut self.state);
        // `WriteSigonMessages`, after `LinkUserMessages`: the HUD's weapon table.
        inventory::write_sigon_messages(eng);
        // `ServerActivate`: `Activate()` of every entity that is not dormant.
        for id in eng.entity_ids() {
            if eng
                .ent(id)
                .is_none_or(|v| v.flags & cs_engine::consts::FL_DORMANT != 0)
            {
                continue;
            }
            entity::with_entity(&mut self.state, eng, id, |entity, g, eng| {
                entity.activate(g, eng, id);
            });
        }
    }

    fn server_deactivate(&mut self, _eng: &mut EngineApi<'_>) {
        for slot in self.state.players.iter_mut() {
            *slot = None;
        }
        self.state.reset_map();
        self.pvs_history.clear();
    }

    /// Makes the entity of class `classname` (see [`create_entity`]) and spawns it. A class the
    /// game does not know, and an entity that refuses to spawn, are refused: the engine frees
    /// the edict.
    fn spawn_entity(
        &mut self,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        classname: &str,
        keys: &[(String, String)],
    ) -> bool {
        let Some(mut entity) = create_entity(classname) else {
            tracing::debug!(classname, "map entity of an unknown class removed");
            return false;
        };
        if !entity.spawn(eng, id, keys) {
            return false;
        }
        if entity.is_delay() {
            targets::note_keys(&mut self.state, id, keys);
        }
        attach(eng, id, entity);
        if classname == "hostage_entity" || classname == "monster_scientist" {
            self.state.next_hostage_number = self.state.next_hostage_number.saturating_add(1);
            let hostage_index = self.state.next_hostage_number;
            with_entity(&mut self.state, eng, id, |ent, _, _| {
                ent.set_hostage_index(hostage_index);
            });
            self.state.hostage_nav.register_hostage(id);
        }
        if classname == "info_map_parameters" {
            zones::register_map_info(&mut self.state, keys);
        }
        if classname == "worldspawn" {
            world::precache_briefing(eng, &self.state.briefings);
            self.state
                .rules
                .init_allow_spectators(eng.cvar_f32("allow_spectators"));
            self.state.display_title = eng
                .ent(id)
                .is_some_and(|v| v.spawnflags & world::SF_WORLD_TITLE != 0);
            if let Some((_, title)) = keys.iter().find(|(k, _)| k == "chaptertitle") {
                env::spawn_chapter_title(&mut self.state, eng, title);
            }
        }
        match classname {
            "env_fog" => {
                let color = keys
                    .iter()
                    .rev()
                    .find(|(k, _)| k.eq_ignore_ascii_case("rendercolor"))
                    .map_or([128, 128, 128], |(_, v)| env::parse_rgb(v));
                let density = keys
                    .iter()
                    .rev()
                    .find(|(k, _)| k.eq_ignore_ascii_case("density"))
                    .map_or(0.001, |(_, v)| world::atof(v));
                self.state.map_fog = Some((color, density));
            }
            "env_rain" | "func_rain" => self.state.weather = 1,
            "env_snow" | "func_snow" => self.state.weather = 2,
            "bodyque" => self.state.bodyque.push(id),
            _ => {}
        }
        true
    }

    /// `CHalfLifeMultiplay::ClientConnected`: every client may connect.
    fn client_connect(&mut self, _eng: &mut EngineApi<'_>, slot: u8) -> Result<(), String> {
        // `CHalfLifeMultiplay::ClientConnected`: `g_VoiceGameMgr.ClientConnected`.
        voice::client_connected(&mut self.state, slot);
        Ok(())
    }

    /// The game keeps the voice masks (`CVoiceGameMgr`), see `voice.rs`.
    fn manages_voice(&self) -> bool {
        true
    }

    fn client_put_in_server(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        player::put_in_server(&mut self.state, eng, slot);
    }

    fn client_disconnect(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        bots::on_disconnect(&mut self.state, slot);
        player::disconnect(&mut self.state, eng, slot);
    }

    fn client_command(&mut self, eng: &mut EngineApi<'_>, slot: u8, argv: &[String]) {
        // `g_VoiceGameMgr.ClientCommand`: `vban` and `VModEnable`.
        if voice::client_command(&mut self.state, eng, slot, argv) {
            return;
        }
        player::client_command(&mut self.state, eng, slot, argv);
    }

    fn client_userinfo_changed(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        chat::name_changed(&mut self.state, eng, slot);
        player::userinfo_changed(&mut self.state, eng, slot);
    }

    fn run_usercmd(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        cmd: &GoldSrcUserCmd,
        random_seed: u32,
    ) {
        player::run_usercmd(&mut self.state, eng, slot, cmd, random_seed);
    }

    /// `PlayerPostThink` and `CmdEnd`, after the engine's `SV_ProcessImpacts`.
    fn post_usercmd(&mut self, eng: &mut EngineApi<'_>, slot: u8, _cmd: &GoldSrcUserCmd) {
        player::post_usercmd(&mut self.state, eng, slot);
    }

    /// `CHalfLifeMultiplay::Think`: the clock of the round and the match.
    fn start_frame(&mut self, eng: &mut EngineApi<'_>, frametime: f32) {
        hostage_localnav::think(&mut self.state, eng);
        bots::start_frame(&mut self.state, eng);
        // `CHalfLifeMultiplay::Think` starts with `g_VoiceGameMgr.Update(gpGlobals->frametime)`.
        voice::update(&mut self.state, eng, frametime);
        rules::think(&mut self.state, eng);
    }

    fn server_command(&mut self, eng: &mut EngineApi<'_>, argv: &[String]) -> Option<String> {
        let cmd = argv.first()?.to_ascii_lowercase();
        match cmd.as_str() {
            "motd" => {
                let text = String::from_utf8_lossy(&self.state.motd);
                if text.is_empty() {
                    return Some("(motd is empty)\n".to_string());
                }
                return Some(format!("{text}\n"));
            }
            "motd_write" => {
                let body = argv[1..].join(" ");
                self.state.motd = body.as_bytes().to_vec();
                return Some("MOTD updated\n".to_string());
            }
            "lo3" | "mp_live_on_three" => {
                rules::start_lo3(&mut self.state, eng);
                return Some("[LIVE] --- LIVE ON THREE RESTARTS ---\n".to_string());
            }
            _ => {}
        }
        bots::server_command(&mut self.state, eng, argv)
    }

    fn think(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        // A player's own think is `PlayerDeathThink` (set by `Killed`).
        if let Some(slot) = player::player_slot(&self.state, eng, id) {
            player::death_think_entity(&mut self.state, eng, slot as u8);
            return;
        }
        with_entity(&mut self.state, eng, id, |entity, g, eng| {
            entity.think(g, eng, id);
        });
    }

    /// `toucher`'s entity is touched by `other`; a toucher with no entity (a player, for now) is
    /// not told.
    fn touch(&mut self, eng: &mut EngineApi<'_>, toucher: EdictId, other: EdictId) {
        if mod_hooks::fire_hook(&mut self.state, eng, |sink, g, eng| {
            sink.on_entity_touch(g, eng, cs_mod_api::HookPhase::Pre, toucher, other)
        }) == cs_mod_api::HookAction::Supercede
        {
            return;
        }
        with_entity(&mut self.state, eng, toucher, |entity, g, eng| {
            entity.touch(g, eng, toucher, other);
        });
        let _ = mod_hooks::fire_hook(&mut self.state, eng, |sink, g, eng| {
            sink.on_entity_touch(g, eng, cs_mod_api::HookPhase::Post, toucher, other)
        });
    }

    fn blocked(&mut self, eng: &mut EngineApi<'_>, pusher: EdictId, other: EdictId) {
        with_entity(&mut self.state, eng, pusher, |entity, g, eng| {
            entity.blocked(g, eng, pusher, other);
        });
    }

    fn update_client_data(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> GoldSrcClientData {
        player::client_data(&mut self.state, eng, slot)
    }

    /// `GetWeaponData`: what the client with `cl_lw` needs to predict its weapons.
    fn get_weapon_data(
        &mut self,
        _eng: &mut EngineApi<'_>,
        slot: u8,
        out: &mut [cs_proto48::delta::GoldSrcWeaponData; 64],
    ) -> bool {
        player::weapon_data(&self.state, slot, out)
    }

    /// `SetupVisibility`: an observer sees what the player it follows sees.
    fn setup_visibility(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> Option<Vec3> {
        observer::setup_visibility(&self.state, eng, slot)
    }

    /// `AddToFullPack`: the filters, state adjustments, and mod hooks of [`fullpack`].
    fn add_to_full_pack(
        &mut self,
        eng: &mut EngineApi<'_>,
        ctx: &cs_engine::FullPackCtx<'_>,
        state: &mut GoldSrcEntityState,
    ) -> bool {
        fullpack::add_to_full_pack(&mut self.pvs_history, &mut self.state, eng, ctx, state)
    }

    /// `Entity_Encode`, `Player_Encode` and `Custom_Encode` (`RegisterEncoders`).
    fn delta_encode(
        &mut self,
        encoder: &str,
        current_player: u8,
        from: &GoldSrcEntityState,
        to: &GoldSrcEntityState,
        marks: &mut DeltaMarks<'_>,
    ) {
        encoders::delta_encode(encoder, current_player, from, to, marks);
    }
}
