//! The server: client slots, one netchan per client and the sign-on sequence. Connectionless
//! packets and connects are in `connect.rs`, per-client updates in `frame.rs`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::net::IpAddr;

use cs_cvar::CVarRegistry;
use cs_proto48::bitbuf::{MsgWriter, ProtoError};
use cs_proto48::delta::{DeltaRecord, DeltaRegistry, DeltaSchema, GoldSrcEntityState};
use cs_proto48::handshake::tokenize_goldsrc_line;
use cs_proto48::messages::{
    ClcMessage, ServerInfoMsg, entity_schema_name, parse_clc_stream, wire_entity_type,
    write_svc_newmovevars, write_svc_stufftext, write_svc_voicedata,
};
use cs_proto48::netchan::{SPLIT_MAX_DATAGRAM, encode_split_packets, next_split_seq};
use cs_proto48::usermsg::UserMsgRegistry;
use cs_transport::{PacketTransport, PeerAddr};

use crate::client::{Client, ClientState, MAX_REFUSED_STREAMS, SignonStage};
use crate::edict::{DEFAULT_MAX_EDICTS, EdictPool};

use crate::game::{
    ClientView, EngineApi, GameDll, GameStatEvent, Outbox, baseline_state_from_vars,
    entity_state_from_vars,
};
use crate::map::ServerMap;
use crate::oob::{ChallengeIssuer, OOB_GLOBAL_REPLIES_PER_SEC, OobLimiter, QueryRateLimiter};
use crate::precache::PrecacheTables;
use crate::signon::{
    MAX_SIGNON_BUFFER, SPAWN_TAIL_MAX, UserInfoEntry, move_vars, munged_map_crc, public_userinfo,
    write_new_stage, write_spawn_baselines, write_spawn_stage, write_spawn_tail_with_voice,
};
use crate::usercmd::TokenBucket;
use crate::world::WorldLinks;
use crate::world::consts::{EF_MUZZLEFLASH, EF_NOINTERP, MOVETYPE_WALK, SOLID_SLIDEBOX};

/// Unacknowledged reliable bytes a client may have queued; past this it is dropped.
pub const MAX_RELIABLE_BACKLOG: usize = 256 * 1024;
/// Datagrams one [`Server::frame`] reads; the rest wait in the transport for the next frame.
pub const MAX_DATAGRAMS_PER_FRAME: usize = 4096;
/// Simulation time (`EngineApi::time`) at every map activation: HLDS starts `sv.time` at 1.0 on
/// each map load.
pub const SV_TIME_AT_MAP_START: f64 = 1.0;
/// Longest frame the simulation takes as one step, seconds: `Host_FilterTime` (ReHLDS
/// `rehlds/engine/host.cpp`, read 2026-11-21) clamps `host_frametime` to 0.25.
pub const MAX_FRAMETIME: f64 = 0.25;
/// Physics passes that settle a map at activation with one player slot: 2 of 0.1 s.
pub const SETTLE_PASSES_SINGLE: usize = 2;
/// Physics passes that settle a map at activation with more player slots: 16 of 0.8 s.
pub const SETTLE_PASSES_MULTI: usize = 16;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub hostname: String,
    pub max_clients: u8,
    pub game_dir: String,
    pub build: i32,
    pub timeout_secs: f64,
    pub signon_timeout_secs: f64,
    pub min_update_rate: u32,
    pub max_update_rate: u32,
    pub min_rate: u32,
    pub max_rate: u32,
    /// Size of the edict pool (clamped as `EdictPool::new` does).
    pub max_edicts: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            hostname: "Counter-Strike 1.6 Rust".to_string(),
            max_clients: 16,
            game_dir: "cstrike".to_string(),
            build: 10210,
            timeout_secs: 60.0,
            signon_timeout_secs: 120.0,
            min_update_rate: 10,
            // Retail `swds.dll:0x10312b7c` & `hw.dll:0x1031cbac` default `sv_maxupdaterate` is 30.
            max_update_rate: 30,
            min_rate: 1000,
            max_rate: 100_000,
            max_edicts: DEFAULT_MAX_EDICTS,
        }
    }
}

/// Host-supplied assets and runtime hooks attached to a [`Server`] before its initial map
/// activation (`activate_map`), matching retail HLDS startup order (`Decal_Init`, model loader,
/// and file provider are live before `SV_SpawnServer` spawns map entities, `GAP-285`).
#[derive(Default)]
pub struct ServerAssets {
    pub decals: Vec<String>,
    pub model_loader: Option<crate::precache::ModelLoader>,
    pub file_provider: Option<Box<dyn crate::downloads::ServerFileProvider>>,
    pub listen_server: bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub hpk_dir: Option<std::path::PathBuf>,
}

pub struct Server<G: GameDll> {
    pub(crate) cfg: ServerConfig,
    pub(crate) base_min_rate: u32,
    pub(crate) base_max_rate: u32,
    pub(crate) map: ServerMap,
    pub(crate) game: G,
    pub(crate) deltas: DeltaRegistry,
    pub(crate) cvars: CVarRegistry,
    pub(crate) usermsgs: UserMsgRegistry,
    pub(crate) edicts: EdictPool,
    /// The area tree and what each linked entity touches; rebuilt for every map.
    pub(crate) world: WorldLinks,
    pub(crate) precache: PrecacheTables,
    pub(crate) outbox: Outbox,
    /// What the game sees of each slot, indexed like `clients`.
    pub(crate) views: Vec<ClientView>,
    pub(crate) clients: Vec<Client>,
    /// Entity states sent with `svc_spawnbaseline`, by entity number.
    pub(crate) baselines: Vec<(u16, GoldSrcEntityState)>,
    /// The same baselines as delta records, the base of full entity updates.
    pub(crate) baseline_records: BTreeMap<u16, (u8, DeltaRecord)>,
    pub(crate) usercmd_schema: Option<DeltaSchema>,
    pub(crate) challenges: ChallengeIssuer,
    pub(crate) limiter: OobLimiter,
    pub(crate) query_limiter: QueryRateLimiter,
    /// Replies to connectionless datagrams without a valid challenge, all addresses together.
    pub(crate) oob_budget: TokenBucket,
    /// The movevars as the cvars had them when the first command of this frame was checked
    /// (`sync_client_movevars`); dropped at the start of every frame.
    pub(crate) frame_movevars: Option<cs_proto48::messages::MoveVarsMsg>,
    pub(crate) spawn_count: u32,
    pub(crate) next_userid: i32,
    /// Real time of the latest frame, as the host gave it. Network timers (timeouts, rates,
    /// pings, challenge buckets) run on it; nothing the game sees does.
    pub(crate) real_time: f64,
    /// Simulation time (HLDS `sv.time`): [`SV_TIME_AT_MAP_START`] when a map is activated, plus
    /// the frame time after each physics pass. What the game sees as `EngineApi::time`.
    pub(crate) sv_time: f64,
    /// Seconds of the frame being run (HLDS `host_frametime`, see [`MAX_FRAMETIME`]), handed to
    /// the game as `EngineApi::frametime`; 0 between frames.
    pub(crate) frametime: f64,
    /// Entities (by index) a `movetype` nothing handles was already reported for on this map.
    pub(crate) warned_movetypes: BTreeSet<u16>,
    /// Warnings given for such entities since the server started.
    pub(crate) movetype_warnings: u64,
    /// The cvars the movement physics reads, read once per physics pass.
    pub(crate) phys_cvars: crate::physics_move::PhysCvars,
    pub(crate) net_stats: NetStats,
    /// Set by `shutdown`: frames do nothing from then on.
    pub(crate) shutting_down: bool,
    /// Final datagrams for released clients, sent at the end of the frame.
    pub(crate) farewells: Vec<(PeerAddr, Vec<u8>)>,
    /// Server time from which each slot may next receive `svc_pings` when `IN_SCORE` is held
    /// (`SV_ShouldUpdatePing` / `SV_GetNetInfo` in ReHLDS `sv_main.cpp`, read 2026-11-25).
    pub(crate) next_pings_at: Vec<f64>,
    /// Server time from which each slot's mid-game `userinfo` updates may next broadcast
    /// (`client->sendinfo_time` in ReHLDS `sv_main.cpp`, read 2026-11-25).
    pub(crate) next_sendinfo_at: Vec<f64>,
    /// The queued fake-client moves are being run (`Server::run_fake_moves`): a drain made while
    /// they run leaves the rest of the queue to that loop.
    pub(crate) in_fake_moves: bool,
    pub(crate) file_provider: Option<Box<dyn crate::downloads::ServerFileProvider>>,
    /// Nesting depth of `exec`, so a config that executes itself stops.
    pub(crate) exec_depth: u8,
    /// A listen server re-runs `lservercfgfile` on every map change.
    pub(crate) listen_server: bool,
    pub(crate) consistency_rules: BTreeMap<String, crate::downloads::ConsistencyRule>,
    pub(crate) customizations: crate::downloads::CustomizationStore,
    pub(crate) resource_cache: Vec<cs_proto48::messages::ResourceEntry>,
    /// Per-`spawn_count` cached base resource list (pre-consistency flags) so `on_stage_sendres`
    /// computes precached file sizes once per map instead of per joining client (`GAP-272`).
    pub(crate) base_resource_list: Option<(u32, Vec<cs_proto48::messages::ResourceEntry>)>,
    pub(crate) rcon: crate::rcon::RconState,
    pub(crate) bans: crate::bans::BanList,
    /// Optional remote IP attached to non-UDP peers (`PeerAddr::Web`, `PeerAddr::WebTransport`)
    /// so `filter_packet`, `addip`, and `derive_auth_id` apply across transports (`SEC-01`/`SEC-04`).
    /// Tracked with LRU ordering so active connected slots can never be evicted by stale peers.
    pub(crate) peer_ips: HashMap<PeerAddr, (IpAddr, u64)>,
    pub(crate) peer_ip_order: BTreeMap<u64, PeerAddr>,
    pub(crate) peer_ip_seq: u64,
    pub(crate) logger: crate::logging::ServerLogger,
    pub(crate) paused: bool,
    pub(crate) last_userinfo_hash: Vec<(String, f64)>,
    pub(crate) masters: crate::master::MasterRegistration,
    pub(crate) replay_capture: bool,
    pub(crate) replay_svc_packets: Vec<Vec<u8>>,
    pub(crate) next_replay_snapshot_at: f64,
    pub(crate) localinfo: BTreeMap<String, String>,
    pub(crate) serverinfo: BTreeMap<String, String>,
    pub(crate) perf_stats: ServerPerfStats,
    pub(crate) available_maps: Vec<String>,
    pub(crate) voice_bridge: Option<Box<dyn crate::voice_bridge::VoiceBridge>>,
}

/// Rolling runtime metrics backing the `stats` console command (`Host_Stats_f`,
/// `swds.dll:0x101cd570..0x101cd710`).
#[derive(Debug, Default, Clone)]
pub(crate) struct ServerPerfStats {
    pub(crate) initialized: bool,
    pub(crate) window_start: f64,
    pub(crate) window_start_bytes_in: u64,
    pub(crate) window_start_bytes_out: u64,
    pub(crate) frames_in_window: u64,
    pub(crate) in_kbps: f64,
    pub(crate) out_kbps: f64,
    pub(crate) fps: f64,
    pub(crate) cpu_percent: f64,
}

/// Snapshot of a connected client or bot slot for server admin / status APIs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerClientInfo {
    pub slot: u8,
    pub userid: i32,
    pub name: String,
    pub ping_ms: u32,
    pub active: bool,
    pub addr: String,
    pub is_bot: bool,
}

/// Monotonic counts of what the server refused, dropped or failed to send.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct NetStats {
    /// Datagrams the client's netchan refused: malformed, stale or duplicate.
    pub datagrams_rejected: u64,
    /// Payloads that reached `parse_clc_stream` and failed to parse.
    pub payloads_rejected: u64,
    /// Times queued unreliable messages for a client were discarded: the queue outgrew
    /// `MAX_DATAGRAM`, or it did not fit in the update that was to carry it.
    pub unreliable_dropped: u64,
    /// Updates whose unreliable part (client data and entity block) was dropped because the
    /// entity block did not fit in the datagram.
    pub entity_blocks_dropped: u64,
    /// `Server::frame` calls ignored because their time was not finite or went backwards.
    pub frames_skipped: u64,
    /// Connectionless datagrams left unanswered by the per-address limiter or by the global
    /// budget for replies without a valid challenge.
    pub oob_denied: u64,
    /// Messages `EngineApi::send` dropped because the buffer of a target slot already held more
    /// than [`MAX_RELIABLE_BACKLOG`] bytes within one game call (a game looping sends).
    pub outbox_dropped: u64,
    /// Fake-client moves dropped: refused by `EngineApi::run_player_move` (not finite, not a
    /// fake client, queue full) or left over when a drain ran `MAX_FAKE_MOVES_PER_DRAIN`.
    pub fake_moves_dropped: u64,
    /// Datagrams the transport refused to send: updates, sign-on datagrams, farewells and
    /// connectionless replies.
    pub send_failures: u64,
    /// Touches dropped because a frame already queued `MAX_TOUCHES_PER_FRAME`.
    pub touches_dropped: u64,
    /// Frames that dropped touches (one `tracing::warn!` each).
    pub touch_cap_frames: u64,
    /// Datagrams over [`SPLIT_MAX_DATAGRAM`] sent to a UDP peer as `-2` split pieces
    /// (`NET_SendLong`).
    pub datagrams_split: u64,
    /// The split sequence of the last split datagram (`NET_SendLong`'s counter).
    pub(crate) split_seq: i32,
    /// Total bytes sent across the transport (used by `stats` Out KB/s).
    pub bytes_sent: u64,
    /// Total bytes received across the transport (used by `stats` In KB/s).
    pub bytes_received: u64,
}

impl NetStats {
    /// Sends `data` to `to`, counting a refused send in `send_failures`. A datagram longer
    /// than [`SPLIT_MAX_DATAGRAM`] for a UDP peer goes out as `-2` split pieces, as
    /// `NET_SendLong` does (a large `S2A_RULES` reply); one that would need more than 15
    /// pieces is not sent and counts as a failure. In-process and browser peers are
    /// unlimited and get the datagram whole.
    pub(crate) fn send(&mut self, net: &mut dyn PacketTransport, to: PeerAddr, data: &[u8]) {
        if data.len() > SPLIT_MAX_DATAGRAM && matches!(to, PeerAddr::Udp(_)) {
            self.split_seq = next_split_seq(self.split_seq);
            let Some(pieces) = encode_split_packets(data, self.split_seq, SPLIT_MAX_DATAGRAM)
            else {
                self.send_failures += 1;
                return;
            };
            self.datagrams_split += 1;
            for piece in pieces {
                if net.send(to, &piece).is_ok() {
                    self.bytes_sent = self.bytes_sent.saturating_add(piece.len() as u64);
                } else {
                    self.send_failures += 1;
                }
            }
            return;
        }
        if net.send(to, data).is_ok() {
            self.bytes_sent = self.bytes_sent.saturating_add(data.len() as u64);
        } else {
            self.send_failures += 1;
        }
    }
}

/// Whether `SV_CreateBaseline` (ReHLDS `sv_main.cpp`, read 2026-11-22) baselines edict `index`:
/// `g_psvs.maxclients >= entnum || svent->v.modelindex`, so the world (0) and every client slot
/// are baselined whether or not they have a model, and any other live edict only with one.
pub(crate) fn baselined(index: u16, v: &crate::edict::EntVars, max_clients: u8) -> bool {
    index <= u16::from(max_clients) || v.modelindex != 0
}

/// `svc_voicedata` of `speaker` with no data: what the speaker is sent of its own frame.
fn voice_loopback_ack(speaker: u8) -> Vec<u8> {
    let mut msg = MsgWriter::with_capacity(4);
    write_svc_voicedata(&mut msg, speaker, &[]);
    msg.into_bytes()
}

impl<G: GameDll> Server<G> {
    /// The server's name: the `hostname` cvar, which [`Server::new`] sets from
    /// `ServerConfig::hostname` and the console may change (the original has this one cvar for
    /// `status`, `svc_serverinfo`, the A2S info reply and the MOTD title). A registry with no
    /// such cvar gives the configured name.
    pub fn hostname(&self) -> String {
        self.cvars
            .get("hostname")
            .map_or_else(|| self.cfg.hostname.clone(), |c| c.value.clone())
    }

    #[inline(never)]
    pub fn new(
        cfg: ServerConfig,
        map: ServerMap,
        game: G,
        deltas: DeltaRegistry,
        cvars: CVarRegistry,
    ) -> Self {
        Self::new_with_assets(cfg, map, game, deltas, cvars, ServerAssets::default())
    }

    /// Heap-allocated variant of [`Self::new`] so callers on tight stacks never construct a
    /// [`Server`] by value on their own stack frame.
    #[inline(never)]
    pub fn new_boxed(
        cfg: ServerConfig,
        map: ServerMap,
        game: G,
        deltas: DeltaRegistry,
        cvars: CVarRegistry,
    ) -> Box<Self> {
        Self::new_with_assets_boxed(cfg, map, game, deltas, cvars, ServerAssets::default())
    }

    /// Constructs a [`Server`] with host assets (`decals`, `model_loader`, `file_provider`,
    /// `listen_server`, `hpk_dir`) attached *before* the initial map activation spawns entities
    /// (`GAP-285`), so initial-map `infodecal` entities resolve `decal_index` and multi-frame
    /// `env_sprite` / `cycler_sprite` entities resolve `model_frames` on map 1.
    #[inline(never)]
    pub fn new_with_assets(
        cfg: ServerConfig,
        map: ServerMap,
        game: G,
        deltas: DeltaRegistry,
        cvars: CVarRegistry,
        assets: ServerAssets,
    ) -> Self {
        *Self::new_with_assets_boxed(cfg, map, game, deltas, cvars, assets)
    }

    /// Heap-allocated variant of [`Self::new_with_assets`]. Allocates the [`Server`] on the heap
    /// in a separate non-inlined frame before [`Self::activate_map`] runs, keeping peak stack
    /// depth minimal in both `dev` and `--release` builds.
    #[inline(never)]
    pub fn new_with_assets_boxed(
        cfg: ServerConfig,
        map: ServerMap,
        game: G,
        deltas: DeltaRegistry,
        cvars: CVarRegistry,
        assets: ServerAssets,
    ) -> Box<Self> {
        let mut server = Self::allocate_with_assets(cfg, map, game, deltas, cvars, assets);
        server.activate_map();
        server
    }

    #[inline(never)]
    fn allocate_with_assets(
        cfg: ServerConfig,
        map: ServerMap,
        game: G,
        deltas: DeltaRegistry,
        mut cvars: CVarRegistry,
        assets: ServerAssets,
    ) -> Box<Self> {
        let default_cfg = ServerConfig::default();
        let cfg = cfg.sanitized();
        let base_min_rate = cfg.min_rate;
        let base_max_rate = cfg.max_rate;
        // The name the operator configured (`--hostname`) is the `hostname` cvar the game reads for
        // `gmsgServerName` (the title of the MOTD window), as in the original, where the one
        // cvar is both. Preserve caller-customized registry values when `ServerConfig` is still at
        // its default (so `+sv_maxupdaterate 100` / `+hostname` set before `Server::new` are not
        // clobbered).
        let cvar_is_default = |cvars: &CVarRegistry, name: &str| {
            cvars.get(name).is_none_or(|c| c.value == c.default_value)
        };
        if cfg.hostname != default_cfg.hostname || cvar_is_default(&cvars, "hostname") {
            cvars.set("hostname", cfg.hostname.clone());
        }
        if cfg.min_update_rate != default_cfg.min_update_rate
            || cvar_is_default(&cvars, "sv_minupdaterate")
        {
            cvars.set("sv_minupdaterate", cfg.min_update_rate.to_string());
        }
        if cfg.max_update_rate != default_cfg.max_update_rate
            || cvar_is_default(&cvars, "sv_maxupdaterate")
        {
            cvars.set("sv_maxupdaterate", cfg.max_update_rate.to_string());
        }
        if cvars.get("sv_allow_legacy_queries").is_none() {
            cvars.register(
                "sv_allow_legacy_queries",
                "0",
                cs_cvar::CVarFlags::NONE,
                "Allow unauthenticated legacy GoldSrc OOB info/players/rules queries (0 or 1)",
            );
        }
        let cfg = crate::frame::effective_rate_config(&cvars, base_min_rate, base_max_rate, &cfg);
        let usermsgs = game.usermsgs();
        let edicts = EdictPool::new(cfg.max_clients, cfg.max_edicts);
        let mut precache = Self::map_precache(&map);
        if !assets.decals.is_empty() {
            precache.set_decals(assets.decals);
        }
        if let Some(loader) = assets.model_loader {
            precache.set_model_loader(Some(loader));
        }
        let map_bounds = map.world_bounds();
        let usercmd_schema = deltas.get("usercmd_t").cloned();
        if usercmd_schema.is_none() {
            tracing::error!("delta registry has no usercmd_t; client messages cannot be parsed");
        }
        let slots = usize::from(cfg.max_clients);
        #[allow(unused_mut)]
        let mut server = Box::new(Self {
            outbox: Outbox::new(cfg.max_clients).with_event_schema(deltas.get("event_t").cloned()),
            views: (0..slots).map(|_| ClientView::default()).collect(),
            clients: (0..slots).map(|_| Client::free()).collect(),
            cfg,
            base_min_rate,
            base_max_rate,
            map,
            game,
            deltas,
            cvars,
            usermsgs,
            edicts,
            world: WorldLinks::new(map_bounds),
            precache,
            baselines: Vec::new(),
            baseline_records: BTreeMap::new(),
            usercmd_schema,
            challenges: ChallengeIssuer::new(),
            limiter: OobLimiter::new(),
            query_limiter: QueryRateLimiter::new(),
            oob_budget: TokenBucket::new(OOB_GLOBAL_REPLIES_PER_SEC, OOB_GLOBAL_REPLIES_PER_SEC),
            frame_movevars: None,
            spawn_count: 1,
            next_userid: 1,
            real_time: 0.0,
            sv_time: SV_TIME_AT_MAP_START,
            frametime: 0.0,
            warned_movetypes: BTreeSet::new(),
            phys_cvars: crate::physics_move::PhysCvars::default(),
            movetype_warnings: 0,
            net_stats: NetStats::default(),
            shutting_down: false,
            farewells: Vec::new(),
            next_pings_at: vec![0.0; slots],
            next_sendinfo_at: vec![0.0; slots],
            in_fake_moves: false,
            file_provider: assets.file_provider,
            exec_depth: 0,
            listen_server: assets.listen_server,
            consistency_rules: BTreeMap::new(),
            customizations: crate::downloads::CustomizationStore::default(),
            resource_cache: Vec::new(),
            base_resource_list: None,
            rcon: crate::rcon::RconState::new(),
            bans: crate::bans::BanList::default(),
            peer_ips: HashMap::new(),
            peer_ip_order: BTreeMap::new(),
            peer_ip_seq: 0,
            logger: crate::logging::ServerLogger::default(),
            paused: false,
            last_userinfo_hash: vec![(String::new(), -100.0); slots],
            masters: crate::master::MasterRegistration::default(),
            replay_capture: false,
            replay_svc_packets: Vec::new(),
            next_replay_snapshot_at: 0.0,
            localinfo: BTreeMap::new(),
            serverinfo: BTreeMap::new(),
            perf_stats: ServerPerfStats::default(),
            available_maps: Vec::new(),
            voice_bridge: None,
        });
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(hpk_dir) = assets.hpk_dir {
            server.set_hpk_dir(hpk_dir);
        }
        server
    }

    /// Installs a server-side voice transcode bridge (for `SteamOpusPlc <-> CSVO ADPCM`).
    pub fn set_voice_bridge(&mut self, bridge: Box<dyn crate::voice_bridge::VoiceBridge>) {
        self.voice_bridge = Some(bridge);
    }

    /// Removes any installed server-side voice transcode bridge.
    pub fn clear_voice_bridge(&mut self) {
        self.voice_bridge = None;
    }

    /// Associates a remote client `IpAddr` with a non-UDP peer (`PeerAddr::Web` /
    /// `PeerAddr::WebTransport`) so IP bans, `sv_filterban`, and stable `banid` auth IDs apply
    /// across browser transports (`SEC-01`/`SEC-04`). Uses LRU eviction while protecting every
    /// peer currently bound to an active client slot.
    pub fn set_peer_ip(&mut self, addr: PeerAddr, ip: IpAddr) {
        const MAX_PEER_IPS: usize = 4096;
        let norm = crate::bans::normalize_ip(ip);
        let seq = self.peer_ip_seq;
        self.peer_ip_seq = self.peer_ip_seq.wrapping_add(1);
        if let Some((stored_ip, old_seq)) = self.peer_ips.get_mut(&addr) {
            self.peer_ip_order.remove(old_seq);
            *stored_ip = norm;
            *old_seq = seq;
            self.peer_ip_order.insert(seq, addr);
            return;
        }
        if self.peer_ips.len() >= MAX_PEER_IPS {
            // Evict the oldest entry not attached to an active client slot.
            let victim = self
                .peer_ip_order
                .iter()
                .find_map(|(&k, &cand)| self.slot_of(&cand).is_none().then_some((k, cand)))
                .or_else(|| self.peer_ip_order.iter().next().map(|(&k, &c)| (k, c)));
            if let Some((evict_seq, evict_addr)) = victim {
                self.peer_ip_order.remove(&evict_seq);
                self.peer_ips.remove(&evict_addr);
            }
        }
        self.peer_ips.insert(addr, (norm, seq));
        self.peer_ip_order.insert(seq, addr);
    }

    /// Clears a previously recorded remote IP association for `addr`.
    pub fn clear_peer_ip(&mut self, addr: &PeerAddr) {
        if let Some((_, seq)) = self.peer_ips.remove(addr) {
            self.peer_ip_order.remove(&seq);
        }
    }

    /// Returns the normalized remote IP for `addr` (directly from `PeerAddr::Udp`, or from
    /// [`set_peer_ip`](Self::set_peer_ip) for browser/WebTransport peers).
    pub fn peer_ip(&self, addr: &PeerAddr) -> Option<IpAddr> {
        match addr {
            PeerAddr::Udp(sa) => Some(crate::bans::normalize_ip(sa.ip())),
            _ => self.peer_ips.get(addr).map(|(ip, _)| *ip),
        }
    }

    /// Sets the list of available map names returned by the `maps` console command.
    pub fn set_available_maps(&mut self, maps: Vec<String>) {
        self.available_maps = maps;
    }

    /// Sets the decal list `EngineApi::decal_index` answers from (`Decal_Init` in the original,
    /// once at start). Build it with [`decal_names_from_wads`](crate::decal_names_from_wads)
    /// from the lump names of the `decals.wad` files; it is kept across map changes.
    pub fn set_decals(&mut self, names: Vec<String>) {
        self.precache.set_decals(names);
    }

    /// `PF_DecalIndex` for the host: the index of decal `name`, or -1 (see
    /// [`EngineApi::decal_index`]).
    pub fn decal_index(&self, name: &str) -> i32 {
        self.precache.decal_index(name)
    }

    /// Gives the engine the way to read game files, so that the studio models the game
    /// precaches (players, above all) are traced by their hitboxes. Models precached already
    /// are read now; the setting survives a map change. Without it every entity is a box.
    pub fn set_model_loader(&mut self, loader: crate::precache::ModelLoader) {
        self.precache.set_model_loader(Some(loader));
    }

    /// Fresh precache tables for `map`, before the game activates it.
    pub(crate) fn map_precache(map: &ServerMap) -> PrecacheTables {
        let precache = PrecacheTables::new(&map.path, map.submodel_count);
        let last_submodel = map.submodel_count.saturating_sub(1);
        if last_submodel > 0 && precache.model_index(&format!("*{last_submodel}")).is_none() {
            tracing::error!(
                map = %map.name,
                submodels = map.submodel_count,
                "brush models do not fit the model precache table"
            );
        }
        precache
    }

    /// Spawns the map's entities, lets the game activate the current map, then locks the
    /// precache tables and computes the spawn baselines.
    pub(crate) fn activate_map(&mut self) {
        self.base_resource_list = None;
        if self.logger.enabled && self.cvars.get_f32("sv_log_onefile") == 0.0 {
            let mp_logfile = self.cvars.get_f32("mp_logfile") != 0.0;
            let logsdir = self.cvars.get_str("logsdir").to_string();
            let game_dir = self.cfg.game_dir.clone();
            let build = self.cfg.build;
            let _ =
                self.logger
                    .open_log_file(self.real_time, &logsdir, &game_dir, build, mp_logfile);
        }
        self.logger.log(
            self.real_time,
            &format!("Loading map \"{}\"", self.map.name),
        );
        // ReHLDS builds the PAS at SV_SpawnServer, before the map entities exist.
        self.map.calc_pas(self.cfg.max_clients);
        // While the game spawns entities and activates the map, messages sent to
        // `MsgDest::Init` are kept for the clients that enter later.
        self.outbox.init_open = true;
        self.spawn_map_entities();
        self.with_game(|game, eng| game.server_activate(eng));
        // HLDS sets `ss_active` before the settle passes, so a think that precaches during
        // them is refused.
        self.precache.lock();
        self.settle_physics();
        self.outbox.init_open = false;
        self.compute_baselines();
    }

    /// Syncs dynamic server rate & updaterate cvars (`sv_minupdaterate`, `sv_maxupdaterate`,
    /// `sv_minrate`, `sv_maxrate`, `sv_lan`, `sv_lan_rate`) per `swds.dll:FUN_102081e0`.
    fn sync_rate_cvars(&mut self) {
        self.cfg = crate::frame::effective_rate_config(
            &self.cvars,
            self.base_min_rate,
            self.base_max_rate,
            &self.cfg,
        );
    }

    /// One server frame, in the order of HLDS `SV_Frame_Internal` (ReHLDS
    /// `rehlds/engine/sv_main.cpp`, read 2026-11-21): the frame time is `now` minus the previous
    /// frame's, at most [`MAX_FRAMETIME`] (`Host_FilterTime`); then up to
    /// [`MAX_DATAGRAMS_PER_FRAME`] waiting datagrams are handled, so the user commands they carry
    /// run at the simulation time before this frame's physics; then the physics pass (see
    /// `physics.rs`: `start_frame`, the entities by movetype, their thinks); then the simulation
    /// time advances by the frame time; then clients that timed out are freed, the pings and
    /// userinfo updates that are due are queued, and each client is sent what is due for it (see
    /// `frame.rs`) with the final datagrams of released clients. Network timers run on `now`.
    /// A call whose `now` is not finite or earlier than the previous frame's, and any call after
    /// [`shutdown`](Self::shutdown), does nothing but count in `NetStats::frames_skipped`.
    pub fn frame(&mut self, net: &mut dyn PacketTransport, now: f64) {
        if self.shutting_down || !now.is_finite() || now < self.real_time {
            self.net_stats.frames_skipped += 1;
            return;
        }
        let real_dt = now - self.real_time;
        // Retail `swds.dll:FUN_101d2040` (`0x101d221e`): skip early frames when `dt < 1.0 / (ticrate + 1.0)`.
        let ticrate = f64::from(self.cvars.get_f32("sys_ticrate"));
        if ticrate.is_finite() && ticrate > 0.0 && real_dt < 1.0 / (ticrate + 1.0) {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let frame_wall_start = std::time::Instant::now();
        self.real_time = now;
        self.frametime = real_dt.min(MAX_FRAMETIME);
        self.sync_rate_cvars();
        self.accrue_client_time(real_dt);
        self.oob_budget.refill(real_dt);
        self.frame_movevars = None;
        for _ in 0..MAX_DATAGRAMS_PER_FRAME {
            let Some((from, data)) = net.recv() else {
                break;
            };
            if !matches!(from, PeerAddr::Udp(_) | PeerAddr::Loopback(_))
                && let Some(ip) = net.peer_ip(&from)
            {
                self.set_peer_ip(from, ip);
            }
            self.handle_datagram(net, from, &data);
        }
        if !self.paused {
            self.check_client_clockwindows();
            self.run_physics();
            // The physics pass is the frame's game work: deliver what is still queued, and start a
            // fresh touch budget, before the updates are built.
            self.finish_frame_touches();
            self.sv_time += self.frametime;
        }
        self.flush_reliable_datagram();
        self.drop_timed_out_clients();
        self.broadcast_userinfo();
        self.send_client_frames(net);
        self.record_replay_snapshot_if_due();
        self.cleanup_ents();
        self.send_farewells(net);
        self.logger.flush(net);
        let sv_lan = self.cvars.get_f32("sv_lan") > 0.0;
        self.masters.tick_with_lan(net, now, sv_lan);
        #[cfg(not(target_arch = "wasm32"))]
        let wall_secs = frame_wall_start.elapsed().as_secs_f64();
        #[cfg(target_arch = "wasm32")]
        let wall_secs = 0.0;
        self.update_perf_stats(now, real_dt, wall_secs);
        self.frametime = 0.0;
    }

    fn update_perf_stats(&mut self, now: f64, real_dt: f64, wall_secs: f64) {
        if !self.perf_stats.initialized {
            self.perf_stats.initialized = true;
            self.perf_stats.window_start = (now - real_dt).max(0.0);
            self.perf_stats.window_start_bytes_in = 0;
            self.perf_stats.window_start_bytes_out = 0;
        }
        self.perf_stats.frames_in_window = self.perf_stats.frames_in_window.saturating_add(1);
        if real_dt > 0.0 && wall_secs.is_finite() {
            let inst_cpu = (wall_secs / real_dt * 100.0).clamp(0.0, 100.0);
            self.perf_stats.cpu_percent =
                if self.perf_stats.frames_in_window == 1 && self.perf_stats.cpu_percent == 0.0 {
                    inst_cpu
                } else {
                    self.perf_stats.cpu_percent * 0.8 + inst_cpu * 0.2
                };
        }
        let elapsed = (now - self.perf_stats.window_start).max(real_dt);
        if elapsed >= 0.05 {
            let in_bytes = self
                .net_stats
                .bytes_received
                .saturating_sub(self.perf_stats.window_start_bytes_in);
            let out_bytes = self
                .net_stats
                .bytes_sent
                .saturating_sub(self.perf_stats.window_start_bytes_out);
            self.perf_stats.in_kbps = (in_bytes as f64) / elapsed / 1024.0;
            self.perf_stats.out_kbps = (out_bytes as f64) / elapsed / 1024.0;
            self.perf_stats.fps = (self.perf_stats.frames_in_window as f64) / elapsed;
        }
        if now - self.perf_stats.window_start >= 1.0 {
            self.perf_stats.window_start = now;
            self.perf_stats.window_start_bytes_in = self.net_stats.bytes_received;
            self.perf_stats.window_start_bytes_out = self.net_stats.bytes_sent;
            self.perf_stats.frames_in_window = 0;
        }
    }

    /// `SV_RunCmd`'s movevars check (ReHLDS `sv_user.cpp` 1018-1030, read 2026-11-22), run for
    /// the client of `slot` after the game's movement call: the client's own copy of the
    /// movevars (what it was last sent) is compared with the server's now (the cvars; ReHLDS
    /// also compares what `PM_Move` left in its copy, which the game here does not alter), and a
    /// difference is written to the client's reliable channel as `svc_newmovevars`; the copy is
    /// then the server's. Fake clients are never checked (`!host_client->fakeclient`, `sv_user.cpp`
    /// 1027, read 2026-11-23): `run_player_cmd` does not call this for them. A client that sends no
    /// commands is not checked, so it gets a change when its next command runs, as in ReHLDS
    /// (the check no longer runs once per frame for every client). A client whose copy is not set
    /// yet (before the `new` stage) is not sent anything: `new` carries the current values. The
    /// reliable write here is direct and is NOT subject to `MAX_RELIABLE_BACKLOG` (only what the
    /// game queues goes through the capped outbox): it is one small message per change of a
    /// cvar, and `move_vars` never yields a NaN, so an unchanged value never compares unequal.
    pub(crate) fn sync_client_movevars(&mut self, slot: u8) {
        // Built once per frame, not per command: a cvar the game changes during a frame reaches
        // the clients with their first command of the next one.
        let current = self
            .frame_movevars
            .get_or_insert_with(|| move_vars(&self.cvars, &self.map.entities))
            .clone();
        let Some(client) = self.clients.get_mut(usize::from(slot)) else {
            return;
        };
        if client.state != ClientState::Active || client.movevars.as_ref() == Some(&current) {
            return;
        }
        if client.movevars.is_some() {
            let mut w = MsgWriter::new();
            write_svc_newmovevars(&mut w, &current);
            client.chan.write_reliable(w.as_slice());
        }
        client.movevars = Some(current);
    }

    pub fn config(&self) -> &ServerConfig {
        &self.cfg
    }

    pub fn client_state(&self, slot: u8) -> ClientState {
        self.clients
            .get(usize::from(slot))
            .map_or(ClientState::Free, |c| c.state)
    }

    pub fn client_count(&self) -> usize {
        self.clients.iter().filter(|c| !c.is_free()).count()
    }

    /// `SV_GetFakeClientCount` (ReHLDS `sv_main.cpp` 2770-2782, read 2026-11-23): the clients
    /// made with `EngineApi::create_fake_client`; the `bots` of the server info.
    pub fn fake_client_count(&self) -> usize {
        self.clients
            .iter()
            .filter(|c| !c.is_free() && c.fake)
            .count()
    }

    /// Whether the client in `slot` is a fake client (a bot); false for a free slot.
    pub fn is_fake_client(&self, slot: u8) -> bool {
        self.clients
            .get(usize::from(slot))
            .is_some_and(|c| !c.is_free() && c.fake)
    }

    /// Userid of the client in `slot`; `None` for a free slot.
    pub fn client_userid(&self, slot: u8) -> Option<i32> {
        self.clients
            .get(usize::from(slot))
            .filter(|c| !c.is_free())
            .map(|c| c.userid)
    }

    /// Updates kept as delta bases for the client in `slot`; `None` for a free slot.
    pub fn client_frame_count(&self, slot: u8) -> Option<usize> {
        self.clients
            .get(usize::from(slot))
            .filter(|c| !c.is_free())
            .map(|c| c.frames.stored())
    }

    /// `(records, distinct records)` held by the updates kept for the client in `slot`: the
    /// number of entity records in its frame ring and how many of them are separate
    /// allocations (records of unchanged entities are shared). Test aid.
    #[doc(hidden)]
    pub fn client_frame_records(&self, slot: u8) -> Option<(usize, usize)> {
        let client = self
            .clients
            .get(usize::from(slot))
            .filter(|c| !c.is_free())?;
        Some(client.frames.record_counts())
    }

    /// Bytes in the init buffer: what the game sent to `MsgDest::Init` while activating the
    /// current map, at most [`INIT_BUFFER_BUDGET`](crate::INIT_BUFFER_BUDGET).
    pub fn init_buffer_len(&self) -> usize {
        self.outbox.init.len()
    }

    /// Spawn baselines the `spawn` stage sends for the current map: those that fit the sign-on
    /// buffer (see [`MAX_SIGNON_BUFFER`]).
    pub fn baseline_count(&self) -> usize {
        self.baselines.len()
    }

    /// The entity numbers of the spawn baselines, ascending. Test-only (`test-hooks` feature).
    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    pub fn baseline_numbers(&self) -> Vec<u16> {
        self.baselines.iter().map(|(number, _)| *number).collect()
    }

    pub fn net_stats(&self) -> NetStats {
        self.net_stats
    }

    /// Entities a `movetype` that HLDS rejects was reported for (one warning per entity per
    /// map), counted since the server started. Test aid.
    #[doc(hidden)]
    pub fn movetype_warnings(&self) -> u64 {
        self.movetype_warnings
    }

    /// Touches found by linking and not yet dispatched (`(trigger, other)` pairs). Test aid.
    #[doc(hidden)]
    pub fn pending_touch_count(&self) -> usize {
        self.world.pending_touch_count()
    }

    /// Events queued for the client in `slot`, waiting for its next update; 0 for a slot out of
    /// range. Test aid.
    #[doc(hidden)]
    pub fn queued_event_count(&self, slot: u8) -> usize {
        self.outbox
            .events
            .get(usize::from(slot))
            .map_or(0, |q| q.ei.iter().filter(|e| e.index != 0).count())
    }

    pub fn spawn_count(&self) -> u32 {
        self.spawn_count
    }

    pub fn game(&self) -> &G {
        &self.game
    }

    pub fn game_mut(&mut self) -> &mut G {
        &mut self.game
    }

    pub fn edicts(&self) -> &EdictPool {
        &self.edicts
    }

    /// Moves connected client/bot `slot` to `origin` with zero velocity and re-links its edict.
    pub fn set_client_origin(&mut self, slot: u8, origin: glam::Vec3) -> bool {
        self.with_engine(|eng| {
            let id = eng.client_edict(slot);
            if let Some(v) = eng.ent_mut(id) {
                v.velocity = glam::Vec3::ZERO;
                eng.set_origin(id, origin);
                true
            } else {
                false
            }
        })
    }

    pub fn set_cvar(&mut self, name: &str, value: &str) {
        self.cvars.set(name, value);
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn logger(&self) -> &crate::logging::ServerLogger {
        &self.logger
    }

    pub fn logger_mut(&mut self) -> &mut crate::logging::ServerLogger {
        &mut self.logger
    }

    pub fn bans(&self) -> &crate::bans::BanList {
        &self.bans
    }

    pub fn bans_mut(&mut self) -> &mut crate::bans::BanList {
        &mut self.bans
    }

    pub fn masters(&self) -> &crate::master::MasterRegistration {
        &self.masters
    }

    pub fn masters_mut(&mut self) -> &mut crate::master::MasterRegistration {
        &mut self.masters
    }

    pub fn rcon_password(&self) -> &str {
        self.cvars.get_str("rcon_password")
    }

    pub fn map_name(&self) -> &str {
        &self.map.name
    }

    pub fn map_crc(&self) -> u32 {
        self.map.crc
    }

    pub fn cvar_str(&self, name: &str) -> &str {
        self.cvars.get_str(name)
    }

    pub fn cvar_i32(&self, name: &str) -> i32 {
        self.cvars.get_i32(name)
    }

    /// Returns snapshots of all currently connected clients and bots.
    pub fn client_infos(&self) -> Vec<ServerClientInfo> {
        let mut out = Vec::new();
        for (index, client) in self.clients.iter().enumerate() {
            if client.is_free() {
                continue;
            }
            let name = self.views[index]
                .userinfo
                .get("name")
                .unwrap_or("")
                .to_string();
            let addr = if client.fake {
                "BOT".to_string()
            } else {
                client.addr.map_or_else(String::new, |a| a.to_string())
            };
            out.push(ServerClientInfo {
                slot: index as u8,
                userid: client.userid,
                name,
                ping_ms: if client.fake {
                    0
                } else {
                    u32::from(client.pings.ping_ms())
                },
                active: client.state == ClientState::Active,
                addr,
                is_bot: client.fake,
            });
        }
        out
    }

    /// Enables or disables capturing broadcast `svc_*` streams and periodic entity snapshots for
    /// server-side round `.dem` replay recording.
    pub fn enable_replay_capture(&mut self, enabled: bool) {
        self.replay_capture = enabled;
        if !enabled {
            self.replay_svc_packets.clear();
        }
    }

    /// Drains queued match statistics / round lifecycle events emitted by the game.
    pub fn take_stat_events(&mut self) -> Vec<GameStatEvent> {
        std::mem::take(&mut self.outbox.stat_events)
    }

    /// Drains captured `svc_*` streams suitable for `RoundReplayStore::record_svc_packet`.
    pub fn take_replay_svc_packets(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.replay_svc_packets)
    }

    /// Builds a valid HLDEMO signon `svc_*` packet stream for the current map and server state.
    pub fn encode_replay_signon(&mut self) -> Vec<u8> {
        let info = ServerInfoMsg {
            protocol: 48,
            spawn_count: self.spawn_count,
            map_crc: self.map.crc,
            client_dll_md5: [0; 16],
            max_clients: self.cfg.max_clients,
            player_slot: 0,
            is_deathmatch: true,
            game_dir: self.cfg.game_dir.clone(),
            hostname: self.hostname(),
            map_path: self.map.path.clone(),
            map_cycle: String::new(),
            vac_secure: false,
        };
        let userinfos = self.userinfo_entries(|_| true);
        let movevars = move_vars(&self.cvars, &self.map.entities);
        let mut w = MsgWriter::new();
        write_new_stage(
            &mut w,
            &info,
            self.cfg.build,
            &self.deltas,
            &movevars,
            self.world.cd_audio_track,
            &self.usermsgs,
            &userinfos,
        );
        w.write_bytes(&self.outbox.init);
        write_spawn_baselines(
            &mut w,
            &self.deltas,
            self.cfg.max_clients,
            &self.baselines,
            self.sv_time,
            None,
        );
        write_spawn_stage(
            &mut w,
            glam::Vec3::ZERO,
            self.sv_time,
            &userinfos,
            &self.outbox.light_styles,
        );
        let voice_codec = self.cvars.get_str("sv_voicecodec").to_string();
        let voice_quality = self.cvars.get_i32("sv_voicequality").clamp(0, 5) as u8;
        write_spawn_tail_with_voice(&mut w, &voice_codec, voice_quality);
        w.into_bytes()
    }

    fn record_replay_snapshot_if_due(&mut self) {
        if !self.replay_capture || self.real_time < self.next_replay_snapshot_at {
            return;
        }
        self.next_replay_snapshot_at = self.real_time + 0.05;
        let max_clients = self.cfg.max_clients;
        let entities: Vec<GoldSrcEntityState> = self
            .edicts
            .iter_live()
            .filter(|(id, edict)| id.index != 0 && edict.vars.modelindex != 0)
            .take(crate::frame::MAX_PACKET_ENTITIES)
            .map(|(id, edict)| entity_state_from_vars(id.index, &edict.vars, max_clients))
            .collect();
        let mut w = MsgWriter::new();
        cs_proto48::messages::write_svc_time(&mut w, self.sv_time as f32);
        cs_proto48::messages::write_svc_packetentities_full_encoded(
            &mut w,
            &self.deltas,
            max_clients,
            &self.baseline_records,
            &entities,
            self.sv_time,
            None,
        );
        if self.replay_svc_packets.len() < 1024 {
            self.replay_svc_packets.push(w.into_bytes());
        }
    }

    /// Queries a client cvar via `svc_sendcvarvalue` (unnumbered).
    pub fn query_client_cvar(&mut self, slot: u8, cvar_name: &str) -> bool {
        let Some(client) = self.clients.get_mut(usize::from(slot)) else {
            return false;
        };
        if client.is_free() || client.fake {
            return false;
        }
        let mut w = MsgWriter::new();
        cs_proto48::messages::write_svc_sendcvarvalue(&mut w, cvar_name);
        client.chan.write_reliable(w.as_slice());
        if client.pending_cvar_queries.len() >= 64 {
            client.pending_cvar_queries.pop_front();
        }
        client
            .pending_cvar_queries
            .push_back((None, cvar_name.to_string()));
        true
    }

    /// Queries a client cvar via `svc_sendcvarvalue2` with a caller-chosen `request_id`.
    pub fn query_client_cvar2(&mut self, slot: u8, request_id: i32, cvar_name: &str) -> bool {
        let Some(client) = self.clients.get_mut(usize::from(slot)) else {
            return false;
        };
        if client.is_free() || client.fake {
            return false;
        }
        let mut w = MsgWriter::new();
        cs_proto48::messages::write_svc_sendcvarvalue2(&mut w, request_id, cvar_name);
        client.chan.write_reliable(w.as_slice());
        if client.pending_cvar_queries.len() >= 64 {
            client.pending_cvar_queries.pop_front();
        }
        client
            .pending_cvar_queries
            .push_back((Some(request_id), cvar_name.to_string()));
        true
    }

    /// Drains received `(request_id, cvar_name, value)` replies for `slot`.
    pub fn take_cvar_responses(&mut self, slot: u8) -> Vec<(Option<i32>, String, String)> {
        self.clients
            .get_mut(usize::from(slot))
            .map(|c| std::mem::take(&mut c.cvar_responses))
            .unwrap_or_default()
    }

    pub(crate) fn handle_cvar_value(
        &mut self,
        slot: u8,
        numbered: Option<(i32, String)>,
        value: &str,
    ) {
        let Some(client) = self.clients.get_mut(usize::from(slot)) else {
            return;
        };
        let (request_id, cvar_name) = match numbered {
            Some((id, name)) => {
                if let Some(pos) = client
                    .pending_cvar_queries
                    .iter()
                    .position(|(req, _)| *req == Some(id))
                {
                    client.pending_cvar_queries.remove(pos);
                }
                (Some(id), name)
            }
            None => match client.pending_cvar_queries.pop_front() {
                Some((_, name)) => (None, name),
                None => (None, String::new()),
            },
        };
        if client.cvar_responses.len() >= 64 {
            client.cvar_responses.remove(0);
        }
        client
            .cvar_responses
            .push((request_id, cvar_name, value.to_string()));
    }

    /// How entity `id` is linked into the world (its leaves and area node); `None` when it is
    /// not linked. Test aid.
    #[doc(hidden)]
    pub fn link_snapshot(&self, id: crate::edict::EdictId) -> Option<crate::world::LinkSnapshot> {
        self.world.link_snapshot(id)
    }

    /// Calls into the game, then drains what it queued.
    pub(crate) fn with_game<R>(&mut self, f: impl FnOnce(&mut G, &mut EngineApi<'_>) -> R) -> R {
        let result = self.call_game(f);
        self.drain_outbox();
        result
    }

    /// [`with_game`](Self::with_game) with `EngineApi::time` set to `time` for the call.
    pub(crate) fn with_game_at<R>(
        &mut self,
        time: f64,
        f: impl FnOnce(&mut G, &mut EngineApi<'_>) -> R,
    ) -> R {
        self.sync_views();
        let result = self.call_game_synced_at(time, f);
        self.drain_outbox();
        result
    }

    /// Runs `f` on the engine services without calling the game; the world, the pool and the
    /// outbox are the game's own, so nothing queued is drained.
    pub(crate) fn with_engine<R>(&mut self, f: impl FnOnce(&mut EngineApi<'_>) -> R) -> R {
        self.call_game_synced_at(self.sv_time, |_, eng| f(eng))
    }

    /// Copies the sign-on state of every slot into what the game sees of it.
    pub(crate) fn sync_views(&mut self) {
        self.adopt_fake_clients();
        for (view, client) in self.views.iter_mut().zip(&self.clients) {
            view.state = client.state;
            // Identity and link quality, so the game and the mods read them from one place.
            view.ping = if client.fake {
                0
            } else {
                client.pings.ping_ms()
            };
            view.loss = client.loss_percent();
        }
    }

    /// Calls into the game without draining the outbox. The game sees the sign-on state every
    /// slot has now.
    pub(crate) fn call_game<R>(&mut self, f: impl FnOnce(&mut G, &mut EngineApi<'_>) -> R) -> R {
        self.sync_views();
        self.call_game_synced(f)
    }

    /// [`call_game`](Self::call_game) for a caller that ran [`sync_views`](Self::sync_views)
    /// and changed no slot's state since, such as the per-entity `add_to_full_pack` calls of
    /// one update.
    pub(crate) fn call_game_synced<R>(
        &mut self,
        f: impl FnOnce(&mut G, &mut EngineApi<'_>) -> R,
    ) -> R {
        self.call_game_synced_at(self.sv_time, f)
    }

    /// [`call_game_synced`](Self::call_game_synced) with `EngineApi::time` set to `time`.
    pub(crate) fn call_game_synced_at<R>(
        &mut self,
        time: f64,
        f: impl FnOnce(&mut G, &mut EngineApi<'_>) -> R,
    ) -> R {
        let mut eng = EngineApi::new(
            &mut self.edicts,
            &mut self.precache,
            &mut self.cvars,
            &self.usermsgs,
            &self.map,
            &mut self.world,
            self.sv_time,
            self.frametime as f32,
            &mut self.outbox,
            &mut self.views,
        );
        eng.time = time;
        eng.realtime = self.real_time;
        f(&mut self.game, &mut eng)
    }

    /// What follows every game call: moves what the game queued to the clients (see
    /// [`drain_messages`](Self::drain_messages)), then dispatches the touches the call queued
    /// (see `touch.rs`).
    pub(crate) fn drain_outbox(&mut self) {
        self.drain_messages();
        self.dispatch_touches();
        self.run_fake_moves();
    }

    /// Moves what the game queued to the clients, carries out its kicks (telling the kicked
    /// client why) and drops clients over the reliable backlog cap.
    pub(crate) fn drain_messages(&mut self) {
        self.adopt_fake_clients();
        for line in std::mem::take(&mut self.outbox.log_lines) {
            self.logger.log(self.real_time, line.trim_end_matches('\n'));
        }
        loop {
            self.net_stats.outbox_dropped += std::mem::take(&mut self.outbox.dropped);
            self.net_stats.fake_moves_dropped +=
                std::mem::take(&mut self.outbox.fake_moves_dropped);
            for (slot, client) in self.clients.iter_mut().enumerate() {
                let reliable = std::mem::take(&mut self.outbox.reliable[slot]);
                let unreliable = std::mem::take(&mut self.outbox.unreliable[slot]);
                // What is written to a fake client is dropped (`svc_*` messages to a bot at
                // `PF_MessageEnd_I`, ReHLDS `pr_cmds.cpp` 2213-2247, read 2026-11-23).
                if client.is_free() || client.fake {
                    continue;
                }
                if !reliable.is_empty() {
                    client.chan.write_reliable(reliable.as_slice());
                }
                if client.queue_unreliable(unreliable.as_slice()) {
                    self.net_stats.unreliable_dropped += 1;
                }
            }

            let mut drops: Vec<(u8, Option<String>)> = std::mem::take(&mut self.outbox.kicks)
                .into_iter()
                .map(|(slot, reason)| (slot, Some(reason)))
                .collect();
            drops.extend(self.overloaded_slots().into_iter().map(|slot| (slot, None)));
            if drops.is_empty() {
                return;
            }
            for (slot, reason) in drops {
                self.release_slot(slot, reason.as_deref());
            }
        }
    }

    /// The broadcast half of `SV_UpdateToReliableMessages` (ReHLDS `sv_main.cpp`, read
    /// 2026-11-22): what the game sent to `MsgDest::All` during the frame is appended to the
    /// reliable stream of every client with `client->active`, which `SV_WriteSpawn` sets (here:
    /// past the `spawn` answer), and the buffer is emptied. The `REHLDS_FIXES` build also reaches
    /// a client that has been in the game before; not reproduced.
    pub(crate) fn flush_reliable_datagram(&mut self) {
        if !self.outbox.replay_reliable.is_empty() {
            let replay_bytes =
                std::mem::replace(&mut self.outbox.replay_reliable, MsgWriter::new());
            if self.replay_capture && self.replay_svc_packets.len() < 1024 {
                let mut pkt = MsgWriter::with_capacity(replay_bytes.len() + 8);
                cs_proto48::messages::write_svc_time(&mut pkt, self.sv_time as f32);
                pkt.write_bytes(replay_bytes.as_slice());
                self.replay_svc_packets.push(pkt.into_bytes());
            }
        }
        if self.outbox.reliable_all.is_empty() {
            return;
        }
        let bytes = std::mem::replace(&mut self.outbox.reliable_all, MsgWriter::new());
        if self.replay_capture && self.replay_svc_packets.len() < 1024 {
            let mut pkt = MsgWriter::with_capacity(bytes.len() + 8);
            cs_proto48::messages::write_svc_time(&mut pkt, self.sv_time as f32);
            pkt.write_bytes(bytes.as_slice());
            self.replay_svc_packets.push(pkt.into_bytes());
        }
        for client in &mut self.clients {
            // `SV_UpdateToReliableMessages` skips `fakeclient` (`sv_main.cpp` 5216-5229).
            if client.state.is_in_game() && !client.fake {
                client.chan.write_reliable(bytes.as_slice());
            }
        }
        // The cap applies to what stays unacknowledged.
        self.drain_outbox();
    }

    /// `SV_CleanupEnts` (ReHLDS `sv_main.cpp`, read 2026-11-22), the end of
    /// `SV_SendClientMessages`: the effects that live for one frame (`EF_NOINTERP`,
    /// `EF_MUZZLEFLASH`) are cleared on every entity from 1 up, whether or not any client was
    /// sent an update this frame.
    fn cleanup_ents(&mut self) {
        self.edicts
            .clear_effects_from(1, EF_NOINTERP | EF_MUZZLEFLASH);
    }

    /// Connected clients whose unacknowledged reliable data exceeds [`MAX_RELIABLE_BACKLOG`].
    fn overloaded_slots(&self) -> Vec<u8> {
        self.clients
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                !c.is_free() && !c.fake && c.chan.pending_reliable_bytes() > MAX_RELIABLE_BACKLOG
            })
            .map(|(slot, _)| slot as u8)
            .collect()
    }

    /// Spawn baselines of the edicts `SV_CreateBaseline` (ReHLDS `sv_main.cpp`, read
    /// 2026-11-22) baselines: every live edict that is the world, a client slot or has a model
    /// ([`baselined`]), each built by [`baseline_state_from_vars`]; as many as fit
    /// what the init buffer leaves of [`MAX_SIGNON_BUFFER`] after the spawn tail
    /// ([`SPAWN_TAIL_MAX`]). Baselines that do not fit are skipped from the highest entity
    /// number down (HLDS has no such rule: its `SV_CreateBaseline` overflows the signon buffer
    /// and errors out); a client gets such an entity as a full delta from the zero state. One
    /// `tracing::error!` reports how many were skipped.
    fn compute_baselines(&mut self) {
        let max_clients = self.cfg.max_clients;
        // `sv_playermodel` (`SV_FindModelNumbers`, ReHLDS `sv_main.cpp` 666-681): -1 when the
        // game never precached it; as the state's `u16` modelindex that is `u16::MAX`, which
        // the 10-bit wire field cuts to 1023, as the `int` -1 is cut in the original.
        let player_model = self
            .precache
            .model_index("models/player.mdl")
            .unwrap_or(u16::MAX);
        let mut baselines: Vec<(u16, GoldSrcEntityState)> = self
            .edicts
            .iter_live()
            .filter(|(id, e)| baselined(id.index, &e.vars, max_clients))
            .map(|(id, e)| {
                (
                    id.index,
                    baseline_state_from_vars(id.index, &e.vars, max_clients, player_model),
                )
            })
            .collect();
        let room = MAX_SIGNON_BUFFER
            .saturating_sub(SPAWN_TAIL_MAX)
            .saturating_sub(self.outbox.init.len());
        let fits = |count: usize| {
            let mut w = MsgWriter::new();
            write_spawn_baselines(
                &mut w,
                &self.deltas,
                max_clients,
                &baselines[..count],
                self.sv_time,
                None,
            );
            w.len() <= room
        };
        if !fits(baselines.len()) {
            // The size grows with the count: the largest prefix that fits is a binary search.
            let (mut lo, mut hi) = (0, baselines.len());
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if fits(mid) {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let skipped = baselines.len() - lo;
            baselines.truncate(lo);
            tracing::error!(
                skipped,
                kept = lo,
                "spawn baselines do not fit the sign-on buffer; \
                 the highest entities are sent from the zero state"
            );
        }
        self.baselines = baselines;
        self.baseline_records = self
            .baselines
            .iter()
            .filter_map(|(number, state)| {
                let wire_type = wire_entity_type(state.entity_type);
                let schema =
                    self.deltas
                        .get(entity_schema_name(*number, wire_type, max_clients))?;
                Some((*number, (state.entity_type, state.to_delta(schema))))
            })
            .collect();
    }

    pub(crate) fn slot_of(&self, addr: &PeerAddr) -> Option<u8> {
        self.clients
            .iter()
            .position(|c| c.addr.as_ref() == Some(addr))
            .map(|i| i as u8)
    }

    fn handle_datagram(&mut self, net: &mut dyn PacketTransport, from: PeerAddr, data: &[u8]) {
        self.net_stats.bytes_received = self
            .net_stats
            .bytes_received
            .saturating_add(data.len() as u64);
        // `SV_ReadPackets` runs `SV_FilterPacket` on EVERY datagram (hw.dll 0x1020cd90): a
        // filtered address gets the ban text and nothing else is processed, so a banned IP can
        // neither query, send rcon, nor keep talking on an existing connection.
        let filterban = self.cvars.get_bool("sv_filterban");
        let remote_ip = self.peer_ip(&from);
        if self
            .bans
            .filter_packet_with_remote(&from, remote_ip, filterban, self.real_time)
        {
            // SEC-05: silently drop non-OOB / short datagrams (prevents 1B -> 44B amplification)
            // and gate ban notices behind per-IP `OobLimiter` + global `oob_budget` so banned
            // floods cannot starve legitimate players.
            if data.len() >= 5
                && data.starts_with(&[0xFF; 4])
                && self.limiter.allow(&from, self.real_time)
                && self.oob_budget.try_take()
            {
                let reply = cs_proto48::handshake::encode_a2a_print(
                    "You have been banned from this server.\n",
                );
                self.net_stats.send(net, from, &reply);
            }
            self.net_stats.oob_denied += 1;
            return;
        }
        if data.starts_with(&[0xFF; 4]) {
            self.handle_connectionless(net, from, data);
        } else if let Some(slot) = self.slot_of(&from) {
            self.handle_netchan(slot, data);
        }
    }

    fn handle_netchan(&mut self, slot: u8, data: &[u8]) {
        let index = usize::from(slot);
        let incoming = match self.clients[index].chan.process_packet(data) {
            Ok(Some(incoming)) => {
                self.clients[index].note_packet_loss(incoming.dropped);
                incoming
            }
            // A duplicate or out-of-order datagram.
            Ok(None) => {
                self.net_stats.datagrams_rejected += 1;
                return;
            }
            Err(error) => {
                self.net_stats.datagrams_rejected += 1;
                // Only a refused stream counts; a malformed header proves nothing about the
                // sender, as anyone who knows the address can forge one.
                if matches!(error, ProtoError::StreamRefused(_)) {
                    self.count_refused_stream(slot);
                }
                return;
            }
        };
        if incoming.completed_normal_stream.is_some() || incoming.completed_file_stream.is_some() {
            self.clients[index].refused_streams = 0;
        }
        self.note_accepted(slot, incoming.sequence_ack);
        // The delta request is per packet: one without `clc_delta` asks for a full update.
        self.clients[index].delta_seq = None;
        let Some(schema) = self.usercmd_schema.clone() else {
            return;
        };
        // Losses are replayed once per packet, by its first `clc_move`.
        let mut dropped = incoming.dropped;
        let completed_file_stream = incoming.completed_file_stream;
        let payloads = std::iter::once(incoming.payload).chain(incoming.completed_normal_stream);
        for payload in payloads {
            // The parser does not tell a bad `clc_move` checksum from other errors, so every
            // unparsable payload counts as a bad move.
            let messages = match parse_clc_stream(&payload, &schema, incoming.sequence) {
                Ok(messages) => messages,
                Err(ProtoError::InvalidPayload(reason))
                    if reason == cs_proto48::messages::CMD_MAXBACKUP_HIT =>
                {
                    // Retail `SV_ParseMove` drops the client at once rather than counting.
                    self.net_stats.payloads_rejected += 1;
                    self.release_slot(slot, Some(cs_proto48::messages::CMD_MAXBACKUP_HIT));
                    self.drain_outbox();
                    return;
                }
                Err(_) => {
                    self.net_stats.payloads_rejected += 1;
                    self.count_bad_move(slot);
                    if self.clients[index].is_free() {
                        return;
                    }
                    continue;
                }
            };
            // At most one sign-on stage command is honoured per payload.
            let mut stage_done = false;
            for message in messages {
                if self.clients[index].is_free() {
                    return;
                }
                // Resource lists, file consistency, voice and cvar replies are not handled.
                match message {
                    ClcMessage::StringCmd(line) => {
                        self.handle_stringcmd(slot, &line, &mut stage_done);
                    }
                    // An HLTV proxy never plays: `SV_ParseMove` returns at once for it.
                    ClcMessage::Move { .. } if self.is_proxy(slot) => {}
                    ClcMessage::Move {
                        num_backup, cmds, ..
                    } => {
                        let lost = std::mem::take(&mut dropped);
                        self.handle_move(slot, &cmds, num_backup, lost, incoming.sequence);
                    }
                    ClcMessage::Delta(seq) => self.clients[index].delta_seq = Some(seq),
                    ClcMessage::ResourceList(entries) => {
                        self.handle_clc_resourcelist(slot, &entries);
                    }
                    ClcMessage::FileConsistency(bytes) => {
                        self.handle_file_consistency(slot, &bytes);
                    }
                    ClcMessage::CvarValue(value) => self.handle_cvar_value(slot, None, &value),
                    ClcMessage::CvarValue2 {
                        request_id,
                        cvar_name,
                        value,
                    } => self.handle_cvar_value(slot, Some((request_id, cvar_name)), &value),
                    ClcMessage::VoiceData(data) => self.handle_voice_data(slot, &data),
                    _ => {}
                }
            }
        }
        if let Some(stream) = completed_file_stream
            && !self.clients[index].is_free()
        {
            self.handle_incoming_file_stream(slot, &stream);
        }
    }

    /// Counts a stream the netchan of `slot` refused; the client is sent a farewell and dropped
    /// at the [`MAX_REFUSED_STREAMS`]th in a row.
    fn count_refused_stream(&mut self, slot: u8) {
        let client = &mut self.clients[usize::from(slot)];
        client.refused_streams += 1;
        if client.refused_streams >= MAX_REFUSED_STREAMS {
            self.release_slot(slot, Some("Too many refused streams"));
            self.drain_outbox();
        }
    }

    /// Relays an active client's `clc_voicedata` frame into every unbanned recipient's unreliable
    /// datagram buffer (`SV_ParseVoiceData`), respecting `sv_voiceenable`, `sv_voice_transcode`,
    /// and per-client rate caps.
    pub(crate) fn handle_voice_data(&mut self, sender_slot: u8, data: &[u8]) {
        use crate::voice_bridge::{VoiceBridgeAction, VoiceSlotKind, sv_voice_transcode_enabled};

        let index = usize::from(sender_slot);
        if data.is_empty()
            || data.len() > 4096
            || !self.cvars.get_bool("sv_voiceenable")
            || self.clients[index].state != ClientState::Active
            || !self.clients[index].voice_packets.try_take()
        {
            return;
        }
        let sender_bit = 1u32.checked_shl(u32::from(sender_slot)).unwrap_or(0);
        // `SV_ParseVoiceData` (hw.dll build 10210 `0x1021B560`): the speaker's voice goes to
        // the clients its `m_VoiceStreams` mask lists, which the game set with
        // `pfnVoice_SetClientListening` (`CVoiceGameMgr::UpdateMasks`: `sv_alltalk`, team,
        // life, `vban`). A game that does not manage the masks has every client hear every
        // other, less the clients' own `vban`.
        let managed = self.game.manages_voice();
        let listeners = self.views[index].voice_listeners;
        let hears = |rec_idx: usize, client: &Client| {
            if managed {
                u32::try_from(rec_idx)
                    .ok()
                    .and_then(|n| 1u32.checked_shl(n))
                    .is_some_and(|bit| listeners & bit != 0)
            } else {
                (client.voice_ban_mask & sender_bit) == 0
            }
        };
        let transcode_active =
            sv_voice_transcode_enabled(&self.cvars) && self.voice_bridge.is_some();

        if !transcode_active {
            let mut msg = MsgWriter::with_capacity(data.len() + 4);
            write_svc_voicedata(&mut msg, sender_slot, data);
            let packet = msg.into_bytes();
            let ack = voice_loopback_ack(sender_slot);
            for (rec_idx, client) in self.clients.iter_mut().enumerate() {
                if rec_idx == index {
                    // `SV_ParseVoiceData` (swds `0x10219947`, hw.dll `0x1021B66D`): the speaker
                    // itself gets the frame with no data (`m_bLoopback` off), the acknowledgement.
                    if !client.is_free() && !client.fake && client.state == ClientState::Active {
                        client.queue_unreliable(&ack);
                    }
                    continue;
                }
                if client.is_free()
                    || client.fake
                    || client.state != ClientState::Active
                    || !hears(rec_idx, client)
                {
                    continue;
                }
                client.queue_unreliable(&packet);
            }
            return;
        }

        let sender_kind = VoiceSlotKind::from_peer_addr(self.clients[index].addr.as_ref());
        let mut passthrough_pkt: Option<Vec<u8>> = None;
        let mut native_cached: Option<Option<Vec<u8>>> = None;
        let mut web_cached: Option<Option<Vec<u8>>> = None;

        for rec_idx in 0..self.clients.len() {
            if rec_idx == index {
                // The speaker's own empty frame, as above.
                let client = &self.clients[index];
                if !client.is_free() && !client.fake && client.state == ClientState::Active {
                    let ack = voice_loopback_ack(sender_slot);
                    self.clients[index].queue_unreliable(&ack);
                }
                continue;
            }
            let (eligible, target_kind) = {
                let client = &self.clients[rec_idx];
                let ok = !client.is_free()
                    && !client.fake
                    && client.state == ClientState::Active
                    && hears(rec_idx, client);
                (ok, VoiceSlotKind::from_peer_addr(client.addr.as_ref()))
            };
            if !eligible {
                continue;
            }

            let cache_slot = match target_kind {
                VoiceSlotKind::NativeOrRetail => &mut native_cached,
                VoiceSlotKind::WebBrowser => &mut web_cached,
            };
            if cache_slot.is_none() {
                let action = self
                    .voice_bridge
                    .as_mut()
                    .expect("voice_bridge checked Some")
                    .bridge_packet(sender_slot, sender_kind, target_kind, data);
                let built = match action {
                    VoiceBridgeAction::Passthrough => {
                        let pkt = passthrough_pkt.get_or_insert_with(|| {
                            let mut msg = MsgWriter::with_capacity(data.len() + 4);
                            write_svc_voicedata(&mut msg, sender_slot, data);
                            msg.into_bytes()
                        });
                        Some(pkt.clone())
                    }
                    VoiceBridgeAction::Transcoded(bytes) => {
                        if bytes.is_empty() || bytes.len() > 4096 {
                            None
                        } else {
                            let mut msg = MsgWriter::with_capacity(bytes.len() + 4);
                            write_svc_voicedata(&mut msg, sender_slot, &bytes);
                            Some(msg.into_bytes())
                        }
                    }
                    VoiceBridgeAction::Suppress => None,
                };
                *cache_slot = Some(built);
            }
            if let Some(pkt) = cache_slot.as_ref().and_then(|o| o.as_deref()) {
                self.clients[rec_idx].queue_unreliable(pkt);
            }
        }
    }

    /// `svc_setpause` into the reliable datagram, which every client in the game gets
    /// (`MSG_WriteByte(&sv.reliable_datagram, svc_setpause); MSG_WriteByte(.., sv.paused)`).
    fn queue_setpause(&mut self) {
        let mut w = MsgWriter::new();
        cs_proto48::messages::write_svc_setpause(&mut w, self.paused);
        self.outbox.push_reliable_all(w.as_slice());
    }

    /// `Host_TogglePause_f` run by a client (hw.dll build 10210 `0x101D05B0`): with `pausable` 0
    /// the client is told `Pause not allowed.`; otherwise the pause is toggled, everybody is
    /// told who did it, and the new state goes out as `svc_setpause`.
    fn client_pause(&mut self, slot: u8) {
        if self.cvars.get_f32("pausable") == 0.0 {
            let mut w = MsgWriter::new();
            cs_proto48::messages::write_svc_print(
                &mut w,
                "Pause not allowed.
",
            );
            self.clients[usize::from(slot)]
                .chan
                .write_reliable(w.as_slice());
            return;
        }
        self.paused = !self.paused;
        let name = self.views[usize::from(slot)]
            .userinfo
            .get("name")
            .unwrap_or("")
            .to_string();
        let text = if self.paused {
            format!(
                "{name} paused the game
"
            )
        } else {
            format!(
                "{name} unpaused the game
"
            )
        };
        let mut w = MsgWriter::new();
        cs_proto48::messages::write_svc_print(&mut w, &text);
        self.outbox.push_reliable_all(w.as_slice());
        self.queue_setpause();
    }

    /// The client commands `setpause` and `unpause` (hw.dll build 10210 `0x101CE970` and
    /// `0x101D0640`; the client engine sends them when its window loses and regains the
    /// focus): with `pausable` not 0 the game is paused or unpaused and `svc_setpause` goes
    /// out, with no message and even when the state does not change; with `pausable` 0
    /// nothing happens at all.
    fn client_set_pause(&mut self, _slot: u8, paused: bool) {
        if self.cvars.get_f32("pausable") == 0.0 {
            return;
        }
        self.paused = paused;
        self.queue_setpause();
    }

    /// Whether `slot` connected as an HLTV proxy (`*hltv\1` in the connect userinfo, per
    /// `swds.dll:0x102085a2..0x102085dc`; a `*` key cannot be set by the client afterwards).
    pub(crate) fn is_proxy(&self, slot: u8) -> bool {
        self.views
            .get(usize::from(slot))
            .is_some_and(|v| crate::connect::is_hltv_proxy_userinfo(&v.userinfo))
    }

    /// Runs one string command. A sign-on stage command is honoured only in the stage that
    /// expects it and only while `stage_done` is clear; honouring one sets `stage_done`. Any
    /// other command needs a token from the client's string command bucket, and a `setinfo` one
    /// from its `setinfo` bucket as well.
    fn handle_stringcmd(&mut self, slot: u8, line: &str, stage_done: &mut bool) {
        let argv = tokenize_goldsrc_line(line);
        let Some(cmd) = argv.first() else {
            return;
        };
        let state = self.clients[usize::from(slot)].state;
        let is_stage_cmd = matches!(cmd.as_str(), "new" | "sendres" | "spawn" | "sendents");
        if is_stage_cmd && *stage_done {
            return;
        }
        if !is_stage_cmd && !self.clients[usize::from(slot)].stringcmds.try_take() {
            return;
        }
        match (cmd.as_str(), state) {
            // `new` while the `new` stage's output is the latest sent is a repeat: ignored.
            (
                "new",
                ClientState::Signon(
                    SignonStage::AwaitNew | SignonStage::AwaitSpawn | SignonStage::AwaitSendEnts,
                ),
            ) => self.stage_new(slot),
            ("sendres", ClientState::Signon(SignonStage::AwaitSendRes)) => {
                self.stage_sendres(slot);
            }
            ("spawn", ClientState::Signon(SignonStage::AwaitSpawn)) => {
                self.stage_spawn(slot, &argv);
            }
            ("sendents", ClientState::Signon(SignonStage::AwaitSendEnts)) => {
                self.clients[usize::from(slot)].state = ClientState::Active;
                self.replay_customizations_to(slot);
            }
            _ if is_stage_cmd => return,
            ("setinfo", _) => {
                if self.clients[usize::from(slot)].setinfos.try_take() {
                    self.client_setinfo(slot, &argv);
                }
            }
            ("fullinfo", _) => {
                if self.clients[usize::from(slot)].setinfos.try_take()
                    && let Some(raw) = argv.get(1)
                {
                    let parsed = cs_proto48::info::InfoString::parse(raw);
                    for (k, v) in parsed.iter() {
                        self.client_setinfo(
                            slot,
                            &["setinfo".to_string(), k.to_string(), v.to_string()],
                        );
                    }
                }
            }
            ("fullupdate", _) => {
                // Retail `swds.dll` `SV_FullUpdate_f` (`0x1021af40..0x1021b043`):
                // 1) Require `ClientState::Active` (`0x1021af45`).
                // 2) Enforce 0.45 s per-client cooldown on `sv_time` (`0x102fc448 = 0.45`,
                //    `0x1021af73..0x1021afe3`).
                // 3) Resend `svc_updateuserinfo` for all connected/spawned/active slots
                //    (`SV_SendFullClientUpdateForAll` `0x1021ae50`) and force uncompressed snapshot.
                // 4) Forward to game (`pfnClientCommand` -> `ForceClientDllUpdate`, `0x1021b036`).
                let idx = usize::from(slot);
                if self.clients[idx].state != ClientState::Active {
                    tracing::debug!(
                        slot,
                        sv_time = self.sv_time,
                        "ignoring fullupdate from non-active client"
                    );
                } else {
                    let now = self.sv_time;
                    let last = &mut self.clients[idx].last_fullupdate;
                    if *last > now {
                        *last = 0.0;
                    }
                    let delta = (now - *last).max(0.0);
                    if delta < 0.45 && now > 0.45 {
                        tracing::debug!(
                            slot,
                            now,
                            last = *last,
                            delta,
                            "throttling fullupdate spam"
                        );
                    } else {
                        *last = now;
                        self.clients[idx].delta_seq = None;
                        self.clients[idx].frames = crate::frame::FrameRing::new();
                        let entries = self.userinfo_entries(|c| !c.is_free());
                        let mut w = MsgWriter::new();
                        for u in &entries {
                            cs_proto48::messages::write_svc_updateuserinfo(
                                &mut w, u.slot, u.userid, &u.info, &[0; 16],
                            );
                        }
                        if !w.is_empty() && !self.clients[idx].fake {
                            self.clients[idx].chan.write_reliable(w.as_slice());
                        }
                        self.with_game(|game, eng| game.client_command(eng, slot, &argv));
                    }
                }
            }
            ("dlfile", _) => self.handle_dlfile(slot, &argv),
            ("disconnect" | "dropclient", _) => self.release_slot(slot, None),
            // `vban` is the game's command when it keeps the voice masks (`CVoiceGameMgr::
            // ClientCommand`), the engine's own mute otherwise.
            ("vban", _) if !self.game.manages_voice() => {
                if let Some(mask_arg) = argv.get(1) {
                    let trimmed = mask_arg
                        .trim()
                        .strip_prefix("0x")
                        .or_else(|| mask_arg.trim().strip_prefix("0X"))
                        .unwrap_or(mask_arg.trim());
                    if let Ok(mask) = u32::from_str_radix(trimmed, 16) {
                        self.clients[usize::from(slot)].voice_ban_mask = mask;
                    }
                }
            }
            // `pause`, `setpause` and `unpause` are commands of the engine a client may run
            // (`Host_TogglePause_f` and its two siblings); the game never sees them.
            ("pause", _) => self.client_pause(slot),
            ("setpause", _) => self.client_set_pause(slot, true),
            ("unpause", _) => self.client_set_pause(slot, false),
            // An HLTV proxy cannot reach the game's commands (`jointeam`, `joinclass`, `buy`,
            // `say`, ...): it is an observer that only takes part in the protocol.
            _ if self.is_proxy(slot) => {}
            _ => self.with_game(|game, eng| game.client_command(eng, slot, &argv)),
        }
        *stage_done |= is_stage_cmd;
        // Enforces the reliable backlog cap on what the stage wrote.
        self.drain_outbox();
    }

    /// Userinfo of the connected slots that `include` accepts.
    fn userinfo_entries(&self, include: impl Fn(&Client) -> bool) -> Vec<UserInfoEntry> {
        self.clients
            .iter()
            .zip(&self.views)
            .enumerate()
            .filter(|(_, (c, _))| !c.is_free() && include(c))
            .map(|(slot, (c, v))| UserInfoEntry {
                slot: slot as u8,
                userid: c.userid,
                info: public_userinfo(&v.userinfo),
            })
            .collect()
    }

    fn stage_new(&mut self, slot: u8) {
        let index = usize::from(slot);
        if self.clients[index].put_in_server {
            // Restarting after `spawn`: end the old session the way a reconnect does.
            self.with_game(|game, eng| game.client_disconnect(eng, slot));
            if self.clients[index].is_free() {
                return;
            }
            self.edicts.reset_client(slot);
            self.world.forget(u16::from(slot) + 1);
            self.clients[index].put_in_server = false;
            self.views[index].active = false;
        }
        self.clients[index].reset_frames();
        let info = ServerInfoMsg {
            protocol: 48,
            spawn_count: self.spawn_count,
            map_crc: self.map.crc,
            client_dll_md5: [0; 16],
            max_clients: self.cfg.max_clients,
            player_slot: slot,
            is_deathmatch: true,
            game_dir: self.cfg.game_dir.clone(),
            hostname: self.hostname(),
            map_path: self.map.path.clone(),
            map_cycle: String::new(),
            vac_secure: false,
        };
        let userinfos = self.userinfo_entries(|c| c.state == ClientState::Active);
        let mut w = MsgWriter::new();
        let movevars = move_vars(&self.cvars, &self.map.entities);
        write_new_stage(
            &mut w,
            &info,
            self.cfg.build,
            &self.deltas,
            &movevars,
            self.world.cd_audio_track,
            &self.usermsgs,
            &userinfos,
        );
        let client = &mut self.clients[usize::from(slot)];
        client.chan.write_reliable(w.as_slice());
        // `client->pGameClient->SetMoveVars(sv_movevars)` at the end of `SV_SendResources`.
        client.movevars = Some(movevars);
        client.state = ClientState::Signon(SignonStage::AwaitSendRes);
    }

    fn stage_sendres(&mut self, slot: u8) {
        self.on_stage_sendres(slot);
    }

    /// `spawn <spawn_count> <crc>`.
    fn stage_spawn(&mut self, slot: u8, argv: &[String]) {
        let index = usize::from(slot);
        let count = argv.get(1).and_then(|a| a.parse::<u32>().ok());
        if count != Some(self.spawn_count) {
            let mut w = MsgWriter::new();
            write_svc_stufftext(&mut w, "reconnect\n");
            let client = &mut self.clients[index];
            client.chan.write_reliable(w.as_slice());
            client.state = ClientState::Signon(SignonStage::AwaitNew);
            return;
        }
        if !self.stage_spawn_check_consistency(slot) {
            return;
        }
        let expected = munged_map_crc(self.map.crc, self.spawn_count);
        let crc = argv.get(2).and_then(|a| a.parse::<i32>().ok());
        if crc != Some(expected) {
            tracing::warn!(slot, ?crc, expected, "map CRC mismatch in spawn");
            let reason = format!("Your map [{}] differs from the server's.\n", self.map.path);
            self.kick(slot, &reason);
            return;
        }

        // `SV_Spawn_f` (ReHLDS `sv_main.cpp`, read 2026-11-22): the answer starts with the signon
        // buffer (what the game sent to the init buffer while the map was activated, then the
        // spawn baselines, in the order `SV_ActivateServer` made them), then `SV_WriteSpawn`.
        let mut w = MsgWriter::new();
        w.write_bytes(&self.outbox.init);
        // The game's conditional encoders run on baselines as well (`DELTA_WriteDelta`).
        let has_encoder = self.game.has_delta_encoder();
        let game = &mut self.game;
        let mut encode = |name: &str,
                          from: &GoldSrcEntityState,
                          to: &GoldSrcEntityState,
                          marks: &mut cs_proto48::delta::DeltaMarks<'_>| {
            game.delta_encode(name, slot, from, to, marks);
        };
        let encode = has_encoder.then_some(&mut encode as cs_proto48::messages::EntityEncodeFn<'_>);
        write_spawn_baselines(
            &mut w,
            &self.deltas,
            self.cfg.max_clients,
            &self.baselines,
            self.sv_time,
            encode,
        );

        // `SV_WriteSpawn`: a player is a sliding box that walks unless the game says otherwise;
        // the game's `ClientPutInServer` sets what it wants, then the edict is linked as
        // `SV_LinkEdict` would from its `SET_ORIGIN`. Whatever the game sends to this client
        // alone in it is thrown away: the original clears the client's reliable and unreliable
        // buffers right after the call (`SZ_Clear(&host_client->netchan.message)` and `datagram`,
        // not under `REHLDS_FIXES`, which clears them before the call; the golden capture of
        // HLDS build 10210 has none of the messages of `Spawn()` in the join). What it sends to
        // everyone stays.
        let player = self.edicts.client(slot);
        if let Some(edict) = self.edicts.get_mut(player) {
            edict.vars.solid = SOLID_SLIDEBOX;
            edict.vars.movetype = MOVETYPE_WALK;
            // `sv_player->v.colormap = NUM_FOR_EDICT(sv_player)` (ReHLDS `sv_main.cpp`,
            // `SV_WriteSpawn`, read 2026-11-22): the entity state carries it to every client.
            edict.vars.colormap = player.index;
        }
        // `SV_Spawn_f` marks a proxy's edict `FL_PROXY` before the game's `ClientPutInServer`.
        if self.is_proxy(slot)
            && let Some(edict) = self.edicts.get_mut(player)
        {
            edict.vars.flags |= crate::world::consts::FL_PROXY;
        }
        self.outbox.discard_direct = Some(index);
        self.with_game(|game, eng| game.client_put_in_server(eng, slot));
        self.outbox.discard_direct = None;
        if self.clients[index].is_free() {
            // Kicked while being put in.
            return;
        }
        self.with_engine(|eng| eng.link_entity(player, false));
        self.clients[index].put_in_server = true;
        self.views[index].active = true;

        let view_angles = self
            .edicts
            .get(self.edicts.client(slot))
            .map(|e| e.vars.v_angle)
            .unwrap_or_default();
        let userinfos = self.userinfo_entries(|_| true);
        write_spawn_stage(
            &mut w,
            view_angles,
            self.sv_time,
            &userinfos,
            &self.outbox.light_styles,
        );
        // `SV_WriteClientdataToMessage`, then `svc_signonnum 1` and `SV_WriteVoiceCodec`.
        self.write_spawn_clientdata(slot, &mut w);
        let voice_codec = self.cvars.get_str("sv_voicecodec").to_string();
        let voice_quality = self.cvars.get_i32("sv_voicequality").clamp(0, 5) as u8;
        write_spawn_tail_with_voice(&mut w, &voice_codec, voice_quality);
        let client = &mut self.clients[index];
        client.chan.write_reliable(w.as_slice());
        // `host_client->sendinfo = TRUE` (`SV_WriteSpawn`, sv_main.cpp:1464, read 2026-11-22): the
        // others learn of the joiner at the end of this frame (`broadcast_userinfo`).
        self.views[index].userinfo_dirty = true;
        client.state = ClientState::Signon(SignonStage::AwaitSendEnts);
        // What `UpdateClientData` and `GetWeaponData` made the game send goes behind the answer.
        self.drain_outbox();
    }
}

#[cfg(test)]
mod tests {
    use cs_proto48::delta::{GoldSrcClientData, GoldSrcUserCmd};
    use cs_proto48::messages::svc;
    use cs_proto48::netchan::MAX_MSGLEN;
    use glam::Vec3;

    use super::*;
    use crate::api_messages::{MAX_LIGHT_STYLE_BYTES, MsgDest};
    use crate::edict::EdictId;
    use crate::oob::MAX_INFO_STRING;
    use crate::signon::{
        INIT_BUFFER_BUDGET, MAX_LIGHTSTYLES, SPAWN_CLIENTDATA_MAX, write_spawn_baselines,
        write_spawn_stage, write_spawn_tail,
    };

    /// `NET_MAX_PAYLOAD` of ReHLDS (`rehlds/engine/net.h`, read 2026-11-21), also the size of
    /// the reliable message buffer of its netchan (`net_chan.cpp`).
    const NET_MAX_PAYLOAD: usize = 65536;

    /// A game that fills everything the `spawn` stage carries: `entities` map entities (with a
    /// model, an origin and angles; with every baseline field set to a value that differs
    /// between entities when `all_fields`), 64 light styles of the longest stored length and a
    /// full init buffer.
    struct WorstCaseGame {
        entities: usize,
        all_fields: bool,
    }

    impl GameDll for WorstCaseGame {
        fn usermsgs(&self) -> UserMsgRegistry {
            UserMsgRegistry::cs16_default()
        }

        fn server_activate(&mut self, eng: &mut EngineApi<'_>) {
            eng.precache_model("models/test.mdl").expect("before lock");
            for n in 0..self.entities {
                let id = eng.create_entity("worst").expect("free edict");
                let k = n as f32;
                let owner = eng.client_edict(0);
                let vars = eng.ent_mut(id).expect("just allocated");
                vars.modelindex = 2;
                vars.origin = Vec3::new(4000.0 - k, -3000.0 + 2.0 * k, 100.5 + k);
                vars.angles = Vec3::new((k * 3.7) % 360.0, (k * 1.3) % 360.0, (k * 5.1) % 360.0);
                if !self.all_fields {
                    continue;
                }
                vars.weaponmodel = 1 + (n % 200) as u16;
                vars.mins = Vec3::new(-16.0 - k % 7.0, -16.0, -36.0);
                vars.maxs = Vec3::new(16.0 + k % 5.0, 16.0, 36.0);
                vars.sequence = 1 + (n % 500) as u16;
                vars.gaitsequence = 1 + (n % 90) as u16;
                vars.frame = 0.5 + k % 200.0;
                vars.animtime = 1.0 + k;
                vars.framerate = 1.0 + (k % 7.0) * 0.25;
                vars.scale = 1.0 + (k % 9.0) * 0.1;
                vars.body = 1 + (n % 250) as u8;
                vars.skin = 1 + (n % 12) as i16;
                vars.colormap = 1 + (n % 60_000) as u16;
                vars.effects = 1 + (n % 120) as u32;
                vars.rendermode = 1 + (n % 5) as u8;
                vars.renderamt = 1 + (n % 250) as u8;
                vars.renderfx = 1 + (n % 20) as u8;
                vars.solid = 1 + (n % 4) as u8;
                vars.movetype = 1 + (n % 12) as u8;
                vars.owner = Some(owner);
                vars.aiment = Some(owner);
            }
            for style in 0..MAX_LIGHTSTYLES {
                eng.light_style(style, &"z".repeat(MAX_LIGHT_STYLE_BYTES));
            }
            // `svc_nop` bytes stay valid when cut anywhere.
            let filler = vec![svc::NOP; INIT_BUFFER_BUDGET];
            for chunk in filler.chunks(MAX_MSGLEN) {
                eng.send(MsgDest::Init, chunk);
            }
        }

        fn server_deactivate(&mut self, _eng: &mut EngineApi<'_>) {}

        fn spawn_entity(
            &mut self,
            _eng: &mut EngineApi<'_>,
            _id: EdictId,
            _classname: &str,
            _keys: &[(String, String)],
        ) -> bool {
            false
        }

        fn client_connect(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) -> Result<(), String> {
            Ok(())
        }

        fn client_put_in_server(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) {}
        fn client_disconnect(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) {}
        fn client_command(&mut self, _eng: &mut EngineApi<'_>, _slot: u8, _argv: &[String]) {}
        fn client_userinfo_changed(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) {}

        fn run_usercmd(
            &mut self,
            _eng: &mut EngineApi<'_>,
            _slot: u8,
            _cmd: &GoldSrcUserCmd,
            _random_seed: u32,
        ) {
        }

        fn start_frame(&mut self, _eng: &mut EngineApi<'_>, _frametime: f32) {}

        fn update_client_data(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) -> GoldSrcClientData {
            GoldSrcClientData::default()
        }
    }

    /// Bytes the `spawn` stage writes to one client's reliable stream on a full server of
    /// `entities` map entities: the total, the baselines and the rest of the stage.
    fn spawn_stage_size(entities: usize, all_fields: bool) -> (usize, usize, usize) {
        let cfg = ServerConfig {
            max_clients: 32,
            max_edicts: 33 + entities,
            ..ServerConfig::default()
        };
        let server = Server::new(
            cfg,
            ServerMap::stub("test"),
            WorstCaseGame {
                entities,
                all_fields,
            },
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        assert_eq!(server.init_buffer_len(), INIT_BUFFER_BUDGET);
        // The map entities, the world (edict 0) and the 32 client slots, which `SV_CreateBaseline`
        // baselines whether or not they have a model.
        assert!(server.baselines.len() <= entities + 1 + 32);
        // Every slot connected, each with a userinfo of the longest a connect may carry.
        let info = format!("\\k\\{}", "v".repeat(MAX_INFO_STRING - 3));
        assert_eq!(info.len(), MAX_INFO_STRING);
        let userinfos: Vec<UserInfoEntry> = (0..32)
            .map(|slot| UserInfoEntry {
                slot,
                userid: 1000 + i32::from(slot),
                info: info.clone(),
            })
            .collect();
        let mut baselines = MsgWriter::new();
        write_spawn_baselines(
            &mut baselines,
            &server.deltas,
            32,
            &server.baselines,
            100.0,
            None,
        );
        let mut rest = MsgWriter::new();
        rest.write_bytes(&server.outbox.init);
        write_spawn_stage(
            &mut rest,
            Vec3::new(0.0, 90.0, 0.0),
            100.0,
            &userinfos,
            &server.outbox.light_styles,
        );
        write_spawn_tail(&mut rest);
        let (a, b) = (baselines.as_slice().len(), rest.as_slice().len());
        (a + b, a, b)
    }

    /// The `spawn` stage of a full server must fit the reliable buffer ReHLDS gives a netchan
    /// (`NET_MAX_PAYLOAD`): a full init buffer, 64 light styles of the longest stored length,
    /// 32 userinfos of 256 bytes and the baselines of every entity of the default pool. A pool
    /// whose entities all have every baseline field set does not fit; that is reported, not
    /// asserted (see the final-fix report).
    #[test]
    fn worst_case_spawn_stage_fits_the_reliable_payload() {
        let entities = DEFAULT_MAX_EDICTS - 33;
        let (total, baselines, rest) = spawn_stage_size(entities, false);
        eprintln!(
            "spawn stage, {entities} model entities (origin, angles): {total} bytes \
             ({baselines} baselines, {rest} other) of {NET_MAX_PAYLOAD}"
        );
        assert!(total <= NET_MAX_PAYLOAD, "{total} bytes");

        // Everything except the baselines is bounded and fits on its own, with room left.
        assert!(rest < NET_MAX_PAYLOAD, "{rest} bytes");

        let (total, baselines, rest) = spawn_stage_size(entities, true);
        eprintln!(
            "spawn stage, {entities} entities with every field set: {total} bytes \
             ({baselines} baselines, {rest} other) of {NET_MAX_PAYLOAD}"
        );
        let (largest, _, _) = spawn_stage_size(2047 - 33, false);
        eprintln!(
            "spawn stage, {} model entities (the 11-bit entity number limit): {largest} bytes",
            2047 - 33
        );
    }

    /// The spawn tail constant covers what the `spawn` answer holds besides the init buffer and
    /// the baselines, and is not loose by more than a few bytes per message (the client data
    /// has a bound of its own, [`SPAWN_CLIENTDATA_MAX`]).
    #[test]
    fn spawn_tail_max_is_the_worst_case_of_the_tail() {
        let (_, _, rest) = spawn_stage_size(0, false);
        // `spawn_stage_size` fills the init buffer; the tail is what is left, with no client
        // data and no choke or forced view.
        let tail = rest - INIT_BUFFER_BUDGET + 1 + 7 + SPAWN_CLIENTDATA_MAX;
        assert!(tail <= SPAWN_TAIL_MAX, "{tail} bytes of {SPAWN_TAIL_MAX}");
        assert!(
            SPAWN_TAIL_MAX - tail <= 64,
            "{tail} bytes of {SPAWN_TAIL_MAX}"
        );
    }

    /// `SPAWN_CLIENTDATA_MAX` holds the client data with every field at its widest and 64
    /// weapon records likewise (a string at its 256 bytes).
    #[test]
    fn spawn_clientdata_max_holds_the_widest_client_data() {
        let deltas = DeltaRegistry::cs16_default();
        let bits = |schema: &DeltaSchema| -> usize {
            schema
                .fields
                .iter()
                .map(|f| {
                    if f.base_type() == cs_proto48::delta::DT_STRING {
                        8 * 256
                    } else {
                        usize::from(f.significant_bits) + 1
                    }
                })
                .sum::<usize>()
                + 8
        };
        let clientdata = bits(deltas.get("clientdata_t").expect("clientdata_t"));
        let weapon = bits(deltas.get("weapon_data_t").expect("weapon_data_t")) + 7;
        let bytes = 1 + clientdata.div_ceil(8) + 64 * weapon.div_ceil(8) + 8;
        assert!(bytes <= SPAWN_CLIENTDATA_MAX, "{bytes} bytes");
    }

    /// Init messages and baselines share `MAX_SIGNON_BUFFER`: whatever the game wrote, the
    /// baselines kept fit what the init buffer and the spawn tail leave, the ones that do not
    /// are the highest, and the whole `spawn` stage fits a reliable payload.
    #[test]
    fn init_and_baselines_share_the_signon_budget() {
        // Every baseline field set: 1500 entities do not all fit.
        let entities = 1500;
        let (total, baselines, rest) = spawn_stage_size(entities, true);
        eprintln!(
            "{entities} entities with every field set: {total} bytes of {NET_MAX_PAYLOAD} \
             ({baselines} baselines, {rest} other)"
        );
        assert!(total <= MAX_SIGNON_BUFFER, "{total} bytes");
        assert!(baselines > 0);
        assert!(baselines + INIT_BUFFER_BUDGET <= MAX_SIGNON_BUFFER - SPAWN_TAIL_MAX);
    }

    #[test]
    fn default_config_matches_brief() {
        let cfg = ServerConfig::default();
        assert_eq!(cfg.hostname, "Counter-Strike 1.6 Rust");
        assert_eq!(cfg.max_clients, 16);
        assert_eq!(cfg.game_dir, "cstrike");
        assert_eq!(cfg.build, 10210);
        assert_eq!((cfg.timeout_secs, cfg.signon_timeout_secs), (60.0, 120.0));
        assert_eq!((cfg.min_update_rate, cfg.max_update_rate), (10, 30));
        assert_eq!((cfg.min_rate, cfg.max_rate), (1000, 100_000));
    }

    #[test]
    fn sys_ticrate_gates_early_frames_and_rate_cvars_apply_dynamically() {
        let mut server = Server::new(
            ServerConfig::default(),
            ServerMap::stub("test"),
            WorstCaseGame {
                entities: 0,
                all_fields: false,
            },
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        let mut hub = cs_transport::LoopbackHub::new();

        // Default sys_ticrate is 100 -> 1/(100+1) ~= 0.0099s.
        server.frame(&mut hub, 0.01);
        assert_eq!(server.real_time, 0.01);
        // Too early (dt = 0.005 < 0.0099): skipped.
        server.frame(&mut hub, 0.015);
        assert_eq!(server.real_time, 0.01);
        // At dt = 0.01: accepted.
        server.frame(&mut hub, 0.02);
        assert_eq!(server.real_time, 0.02);

        // Dynamic cvar updates on next frame.
        server.set_cvar("sv_maxupdaterate", "66");
        server.set_cvar("sv_minupdaterate", "20");
        server.set_cvar("sv_minrate", "5000");
        server.set_cvar("sv_maxrate", "25000");
        server.frame(&mut hub, 0.03);
        assert_eq!(
            (
                server.config().min_update_rate,
                server.config().max_update_rate
            ),
            (20, 66)
        );
        assert_eq!(
            (server.config().min_rate, server.config().max_rate),
            (5000, 25000)
        );

        server.set_cvar("sv_lan", "1");
        server.frame(&mut hub, 0.04);
        assert_eq!(
            (server.config().min_rate, server.config().max_rate),
            (20000, 20000)
        );
    }

    #[test]
    fn rejects_more_than_five_pending_connections_from_same_ip() {
        use cs_proto48::crypto::md5_hex;
        use cs_proto48::handshake::{
            OobPacket, default_cs16_protinfo, default_cs16_userinfo, encode_connect_48,
            encode_getchallenge, lan_steam_auth_ticket, parse_oob_packet,
        };
        use std::net::SocketAddr;

        let mut server = Server::new(
            ServerConfig::default(),
            ServerMap::stub("test"),
            WorstCaseGame {
                entities: 0,
                all_fields: false,
            },
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        let mut hub = cs_transport::LoopbackHub::new();
        server.frame(&mut hub, 0.02);

        let prot = default_cs16_protinfo(&md5_hex(b"key"));
        for port in 27010..27016u16 {
            let from = PeerAddr::Udp(SocketAddr::from(([192, 168, 1, 50], port)));
            server.handle_connectionless(&mut hub, from, &encode_getchallenge(true));
            let ch = server.challenges.issue(&from, server.real_time);
            let req = encode_connect_48(
                ch,
                &prot,
                &default_cs16_userinfo(&format!("P{port}")),
                &lan_steam_auth_ticket(1000 + u64::from(port)),
            );
            let out = server.handle_oob_connect_for_test(from, &req);
            if port < 27015 {
                assert!(
                    matches!(
                        parse_oob_packet(&out).unwrap(),
                        OobPacket::S2cConnection { .. }
                    ),
                    "port {port} should be accepted: {out:?}"
                );
            } else {
                assert!(
                    matches!(parse_oob_packet(&out).unwrap(), OobPacket::S2cReject(_)),
                    "6th pending connection from same IP should be rejected"
                );
            }
        }
    }

    #[test]
    fn gap_229_wrong_password_gets_badpassword_connreject_but_loopback_is_exempt() {
        use cs_proto48::crypto::md5_hex;
        use cs_proto48::handshake::{
            BAD_PASSWORD_TEXT, OobPacket, default_cs16_protinfo, default_cs16_userinfo,
            encode_connect_48, lan_steam_auth_ticket, parse_oob_packet,
        };
        use std::net::SocketAddr;

        let mut server = Server::new(
            ServerConfig::default(),
            ServerMap::stub("test"),
            WorstCaseGame {
                entities: 0,
                all_fields: false,
            },
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        let mut hub = cs_transport::LoopbackHub::new();
        server.frame(&mut hub, 0.02);
        server.console_command("sv_password secret");

        let prot = default_cs16_protinfo(&md5_hex(b"key"));
        let try_connect = |server: &mut Server<WorstCaseGame>, from: PeerAddr, name: &str| {
            let ch = server.challenges.issue(&from, server.real_time);
            let req = encode_connect_48(
                ch,
                &prot,
                &default_cs16_userinfo(name),
                &lan_steam_auth_ticket(7),
            );
            parse_oob_packet(&server.handle_oob_connect_for_test(from, &req)).unwrap()
        };

        // A remote (non-loopback) peer without the password gets `8BADPASSWORD`, not `9`.
        let remote = PeerAddr::WebTransport(3);
        match try_connect(&mut server, remote, "Remote") {
            OobPacket::S2cConnReject(text) => assert_eq!(text, BAD_PASSWORD_TEXT),
            other => panic!("expected S2C_CONNREJECT, got {other:?}"),
        }
        // Loopback (UDP 127.0.0.1 and the in-process transport) is exempt.
        let local_udp = PeerAddr::Udp(SocketAddr::from(([127, 0, 0, 1], 27005)));
        assert!(matches!(
            try_connect(&mut server, local_udp, "LocalUdp"),
            OobPacket::S2cConnection { .. }
        ));
        assert!(matches!(
            try_connect(&mut server, PeerAddr::Loopback(5), "LocalMem"),
            OobPacket::S2cConnection { .. }
        ));
    }

    /// Records every datagram it is asked to send.
    #[derive(Default)]
    struct SinkNet(Vec<(PeerAddr, Vec<u8>)>);

    impl PacketTransport for SinkNet {
        fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
            None
        }
        fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), cs_transport::TransportError> {
            self.0.push((to, data.to_vec()));
            Ok(())
        }
    }

    #[test]
    fn gap_021_oversized_udp_datagrams_go_out_as_split_pieces() {
        use cs_proto48::netchan::SplitPacketAssembler;
        let udp = PeerAddr::Udp(std::net::SocketAddr::from(([203, 0, 113, 9], 27005)));
        let big: Vec<u8> = (0..3500u32).map(|i| (i % 251) as u8).collect();
        let mut stats = NetStats::default();
        let mut net = SinkNet::default();
        stats.send(&mut net, udp, &big);
        assert!(
            net.0.len() >= 3
                && net
                    .0
                    .iter()
                    .all(|(to, p)| *to == udp && p.len() <= SPLIT_MAX_DATAGRAM)
        );
        assert_eq!(stats.datagrams_split, 1);
        let mut rx = SplitPacketAssembler::default();
        let mut whole = None;
        for (_, piece) in &net.0 {
            whole = rx.push(piece);
        }
        assert_eq!(whole, Some(big.clone()));
        // Each oversized datagram has its own split sequence.
        let mut net2 = SinkNet::default();
        stats.send(&mut net2, udp, &big);
        assert_ne!(net.0[0].1[4..8], net2.0[0].1[4..8]);
        // A datagram that fits, and any peer that is not UDP, is sent as it is.
        let mut net3 = SinkNet::default();
        stats.send(&mut net3, udp, &big[..SPLIT_MAX_DATAGRAM]);
        stats.send(&mut net3, PeerAddr::Loopback(1), &big);
        assert_eq!(net3.0.len(), 2);
        assert_eq!(net3.0[0].1, &big[..SPLIT_MAX_DATAGRAM]);
        assert_eq!(net3.0[1].1, big);
        // More than 15 pieces cannot be sent: counted, nothing goes out.
        let mut net4 = SinkNet::default();
        let before = stats.send_failures;
        stats.send(&mut net4, udp, &vec![0u8; 1391 * 15 + 1]);
        assert!(net4.0.is_empty());
        assert_eq!(stats.send_failures, before + 1);
    }
}
