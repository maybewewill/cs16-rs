//! Test game and harness shared by the engine's integration tests.
#![allow(dead_code)]

use std::collections::BTreeSet;

use cs_cvar::CVarRegistry;
use cs_engine::consts::FL_KILLME;
use cs_engine::{
    EdictId, EngineApi, FullPackCtx, GameDll, MsgDest, PrecacheError, Server, ServerConfig,
    ServerMap, consts,
};
use cs_probe::{ProbeClient, ProbeConfig};
use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::{
    DeltaRegistry, GoldSrcClientData, GoldSrcEntityState, GoldSrcUserCmd, GoldSrcWeaponData,
};
use cs_proto48::messages::{svc, write_svc_print, write_svc_updateuserinfo};
use cs_proto48::netchan::MAX_MSGLEN;
use cs_proto48::usermsg::UserMsgRegistry;
use cs_transport::{LoopbackEndpoint, LoopbackHub, PacketTransport, PeerAddr, TransportError};
use glam::Vec3;

/// Seconds of one harness frame.
pub const FRAME: f64 = 0.01;

/// A `Server<TestGame>` on a stub map plus a loopback hub the probes connect through.
pub struct Harness {
    pub server: Server<TestGame>,
    pub hub: LoopbackHub,
    pub now: f64,
}

impl Harness {
    pub fn new(max_clients: u8) -> Self {
        Self::with_game(max_clients, TestGame::default())
    }

    pub fn with_game(max_clients: u8, game: TestGame) -> Self {
        let cfg = ServerConfig {
            max_clients,
            ..ServerConfig::default()
        };
        Self::with_config(cfg, game)
    }

    pub fn with_config(cfg: ServerConfig, game: TestGame) -> Self {
        Self::with_map(cfg, ServerMap::stub("test"), game)
    }

    /// A harness whose server starts on `map`.
    pub fn with_map(cfg: ServerConfig, map: ServerMap, game: TestGame) -> Self {
        let server = Server::new(
            cfg,
            map,
            game,
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        Self {
            server,
            hub: LoopbackHub::new(),
            now: 0.0,
        }
    }

    /// A probe on a new loopback endpoint; `connect()` was already called.
    pub fn add_probe(&mut self, name: &str) -> ProbeClient<LoopbackEndpoint> {
        let endpoint = self.hub.connect();
        let cfg = ProbeConfig {
            name: name.to_string(),
            steam_id: 76_561_197_960_265_728 + u64::from(endpoint.id()),
            cdkey_md5_hex: md5_hex(format!("probe {}", endpoint.id()).as_bytes()),
        };
        let mut probe = ProbeClient::new(endpoint, PeerAddr::Loopback(0), cfg);
        probe.connect();
        probe
    }

    /// Advances `frames` frames of [`FRAME`] seconds: each pumps every listed probe, then
    /// runs one server frame. Probes not listed are not pumped.
    pub fn step(&mut self, probes: &mut [&mut ProbeClient<LoopbackEndpoint>], frames: usize) {
        for _ in 0..frames {
            // Counted in whole frames so the clock does not drift.
            self.now = ((self.now / FRAME).round() + 1.0) * FRAME;
            for probe in probes.iter_mut() {
                probe.pump(self.now);
            }
            self.server.frame(&mut self.hub, self.now);
        }
    }

    /// Advances one frame like [`step`](Self::step), recording what the server reads and sends.
    pub fn step_tapped(&mut self, probes: &mut [&mut ProbeClient<LoopbackEndpoint>]) -> Tap {
        self.now = ((self.now / FRAME).round() + 1.0) * FRAME;
        for probe in probes.iter_mut() {
            probe.pump(self.now);
        }
        let mut tap = TapTransport {
            hub: &mut self.hub,
            log: Tap::default(),
        };
        self.server.frame(&mut tap, self.now);
        tap.log
    }
}

/// What the server did with the transport in one tapped frame.
#[derive(Debug, Default)]
pub struct Tap {
    /// Datagrams the server read.
    pub received: usize,
    /// Address and length of every datagram the server tried to send, in order.
    pub sent: Vec<(PeerAddr, usize)>,
}

impl Tap {
    /// Datagrams the server tried to send to `addr`.
    pub fn sent_to(&self, addr: PeerAddr) -> usize {
        self.sent.iter().filter(|(to, _)| *to == addr).count()
    }
}

/// The hub, with every read and send recorded in a [`Tap`].
struct TapTransport<'a> {
    hub: &'a mut LoopbackHub,
    log: Tap,
}

impl PacketTransport for TapTransport<'_> {
    fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
        let datagram = self.hub.recv()?;
        self.log.received += 1;
        Some(datagram)
    }

    fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), TransportError> {
        self.log.sent.push((to, data.len()));
        self.hub.send(to, data)
    }
}

/// Calls the game runs against the engine at the start of the next frame, queued by the test
/// with [`TestGame::act`].
#[derive(Default)]
pub struct Actions(Vec<Action>);

type Action = Box<dyn FnOnce(&mut EngineApi<'_>)>;

impl std::fmt::Debug for Actions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Actions({})", self.0.len())
    }
}

/// A call the test game makes at the end of every `run_usercmd`, with the slot of the command.
#[derive(Default)]
pub struct UsercmdHook(Option<Hook>);

type Hook = Box<dyn FnMut(&mut EngineApi<'_>, u8)>;

impl std::fmt::Debug for UsercmdHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UsercmdHook({})", self.0.is_some())
    }
}

impl UsercmdHook {
    pub fn set(&mut self, f: impl FnMut(&mut EngineApi<'_>, u8) + 'static) {
        self.0 = Some(Box::new(f));
    }
}

/// Sends `bytes` to `dest` in messages the engine accepts (each at most `MAX_MSGLEN` bytes).
/// Only for filler such as `svc_nop` bytes, which stay valid when cut anywhere.
pub fn send_chunked(eng: &mut EngineApi<'_>, dest: MsgDest, bytes: &[u8]) {
    for chunk in bytes.chunks(MAX_MSGLEN) {
        eng.send(dest, chunk);
    }
}

/// `svc_print` of `text` as bytes.
pub fn print_bytes(text: &str) -> Vec<u8> {
    let mut w = MsgWriter::new();
    write_svc_print(&mut w, text);
    w.into_bytes()
}

/// Minimal game: places players on a line, moves them forward by
/// `forwardmove`, and records every call.
#[derive(Debug, Default)]
pub struct TestGame {
    /// Reason `client_connect` refuses with, if any.
    pub refuse: Option<String>,
    /// Reason `client_connect` kicks the connecting slot with (and then accepts), if any.
    pub kick_on_connect: Option<String>,
    /// Bytes `client_command("flood")` writes into that client's reliable buffer.
    pub flood_bytes: usize,
    /// While non-zero, every `run_usercmd` writes this many bytes into that client's reliable
    /// buffer.
    pub flood_per_usercmd: usize,
    /// When set, `client_connect` also writes `flood_bytes` into the connecting slot's
    /// reliable buffer.
    pub flood_on_connect: bool,
    /// When set, `update_client_data` (called for every update sent to an active client)
    /// sends an `svc_nop` to `MsgDest::All` and sets a userinfo key on that client.
    pub broadcast_every_frame: bool,
    /// When set, `client_put_in_server` sends an `svc_print` of [`SHOUT`] to `MsgDest::All`.
    pub shout_on_put_in_server: bool,
    /// When set, `update_client_data` sends an `svc_print` of [`CLIENTDATA_PRINT`] to that
    /// client alone (`MsgDest::One`).
    pub print_in_update_client_data: bool,
    /// When set, `client_put_in_server` sends an `svc_print` of [`SHOUT`] to the joiner alone
    /// (`MsgDest::One`), which the engine throws away (`SV_WriteSpawn` clears the buffers).
    pub print_to_joiner_on_put_in_server: bool,
    /// What `client_put_in_server` sets on the joiner's edict: `fixangle` and `effects`; and a
    /// physics key (`"slj"`) when `physinfo_on_put_in_server` is set.
    pub fixangle_on_put_in_server: i32,
    pub effects_on_put_in_server: u32,
    pub physinfo_on_put_in_server: bool,
    /// Entities with `modelindex = 2` that `server_activate` creates.
    pub extra_entities: usize,
    /// When set, the extra entities get `EF_NODRAW` in `effects`.
    pub nodraw_extras: bool,
    /// When set, every extra entity gets a value in every baseline field, different from the
    /// other extras' (the largest spawn baselines the engine can be asked to send).
    pub rich_extras: bool,
    /// When set, every `update_client_data` call gives each extra entity field values that
    /// differ from its spawn baseline, from the other extras and from the previous call.
    pub churn_extras: bool,
    /// When set, `client_put_in_server` gives each extra entity field values that differ from
    /// its spawn baseline and from the other extras, once.
    pub scatter_extras: bool,
    /// Entity numbers `add_to_full_pack` was called for.
    pub add_to_full_pack_ents: BTreeSet<u16>,
    /// `(viewer slot, entity number)` of every `add_to_full_pack` call.
    pub add_to_full_pack_pairs: BTreeSet<(u8, u16)>,
    /// Slots `setup_visibility` was called for, in order.
    pub setup_visibility_slots: Vec<u8>,
    /// The viewpoint `setup_visibility` answers with, when it is set.
    pub visibility_eye: Option<glam::Vec3>,
    /// When set, `server_deactivate` writes an `svc_print` of [`DEACTIVATE_PRINT`] into the
    /// reliable buffer of every slot.
    pub print_on_deactivate: bool,
    /// Maps `server_deactivate` and `server_activate` ask the engine to change to.
    pub change_level_on_deactivate: Option<String>,
    pub change_level_on_activate: Option<String>,
    /// `skin` the extra entities get in `server_activate`.
    pub extra_skin: i16,
    /// Slots `EngineApi::is_client_active` reported active during the last `server_activate`.
    pub active_at_activate: Vec<u8>,
    /// Result of `precache_model("models/late.mdl")` in `client_put_in_server`.
    pub late_precache: Option<Result<u16, PrecacheError>>,
    /// Every `argv` received by `client_command`.
    pub commands: Vec<Vec<String>>,
    /// Every `argv` received by `server_command`.
    pub server_commands: Vec<Vec<String>>,
    /// Every `random_seed` received by `run_usercmd`, in call order.
    pub random_seeds: Vec<u32>,
    /// What `get_weapon_data` fills in (`(weapon index, data)`); `None` answers `false`.
    pub weapon_list: Option<Vec<(u8, GoldSrcWeaponData)>>,
    /// The slot of every `get_weapon_data` call, in call order.
    pub weapon_data_slots: Vec<u8>,
    /// The `msec` of every command `run_usercmd` received, in call order.
    pub usercmd_msecs: Vec<u8>,
    /// Every command `run_usercmd` received, in call order.
    pub usercmd_cmds: Vec<GoldSrcUserCmd>,
    /// Whether the game keeps the voice masks (`GameDll::manages_voice`).
    pub manages_voice: bool,

    /// `(classname, keys)` of every `spawn_entity` call, in call order.
    pub spawned: Vec<(String, Vec<(String, String)>)>,
    /// `"spawn:<classname>"` for every `spawn_entity` call and `"activate"` for every
    /// `server_activate`, in call order.
    pub call_order: Vec<String>,
    /// Result of the `precache_model` that `spawn_entity` made for each accepted entity with a
    /// `model` key.
    pub spawn_precache: Vec<Result<u16, PrecacheError>>,
    /// `eng.time()` of every `spawn_entity` call.
    pub spawn_times: Vec<f64>,

    /// `nextthink` the extra entities get in `server_activate`; 0 schedules nothing.
    pub extra_nextthink: f64,
    /// When set, every `think` sets the entity's `nextthink` to the current time.
    pub think_reschedules: bool,
    /// When set, every `think` removes the entity itself.
    pub think_removes_self: bool,
    /// When set, every `think` precaches this model and records the result.
    pub think_precaches: Option<String>,
    /// Result of every precache a `think` made, in call order.
    pub think_precache_results: Vec<Result<u16, PrecacheError>>,
    /// When set, every `think` sets `FL_KILLME` on the entity.
    pub think_kills_self: bool,
    /// When set, every `think` sets the entity's `skin` to this value.
    pub think_sets_skin: Option<i16>,
    /// When set, every `think` removes the live entity with this index.
    pub think_removes_index: Option<u16>,
    /// `nextthink` of the n-th extra entity (0-based) where it overrides `extra_nextthink`.
    pub extra_nextthink_overrides: Vec<f64>,
    /// When set, a think of a `test_extra` entity creates a `test_child` that is due at once;
    /// it does so after `think_removes_index` took effect, so the child may take that slot.
    pub think_creates_child: bool,
    /// Index of every `test_child` created by a think, in creation order.
    pub children: Vec<u16>,
    /// `(entity index, eng.time())` of every `think` call, in call order.
    pub think_log: Vec<(u16, f64)>,
    /// `origin.x` of player slot 0 at every `think` call, in call order.
    pub think_player_x: Vec<f32>,
    /// `eng.time()` of every `start_frame` call.
    pub start_frame_times: Vec<f64>,
    /// `eng.time()` of every `run_usercmd` call.
    pub usercmd_times: Vec<f64>,
    /// `eng.frametime()` of every `run_usercmd` call.
    pub usercmd_frametimes: Vec<f32>,
    /// Entities every `run_usercmd` reports to `EngineApi::player_touched` for its player.
    pub usercmd_touches: Vec<EdictId>,
    /// `eng.time()` of every `server_activate` call.
    pub activate_times: Vec<f64>,
    /// `(eng.time(), touch_log.len())` at every `post_usercmd` call.
    pub post_usercmd_marks: Vec<(f64, usize)>,
    /// `eng.time()` of every `touch` call, parallel to `touch_log`.
    pub touch_times: Vec<f64>,
    /// `velocity` of the `other` entity of every `touch` call, parallel to `touch_log`.
    pub touch_other_velocities: Vec<Vec3>,

    pub server_activate_calls: usize,
    pub server_deactivate_calls: usize,
    pub client_connect_calls: usize,
    pub client_put_in_server_calls: usize,
    pub client_disconnect_calls: usize,
    pub client_command_calls: usize,
    pub client_userinfo_changed_calls: usize,
    pub run_usercmd_calls: usize,
    pub start_frame_calls: usize,
    pub update_client_data_calls: usize,
    pub add_to_full_pack_calls: usize,

    /// Sounds `server_activate` precaches.
    pub precache_sounds: Vec<String>,
    /// Event scripts `server_activate` precaches, in order.
    pub precache_events: Vec<String>,
    /// `(destination, bytes)` sent by `server_activate`, in order.
    pub activate_sends: Vec<(MsgDest, Vec<u8>)>,
    /// `(destination, bytes)` sent by `spawn_entity` for every entity of class
    /// `test_initmsg` (which it keeps).
    pub spawn_sends: Vec<(MsgDest, Vec<u8>)>,
    /// Where `client_put_in_server` puts each slot (index = slot), with a view offset of 17
    /// above it; slots without an entry stay on the default line.
    pub spawn_origins: Vec<Vec3>,
    /// When set, every `start_frame` sends 2 KB of `svc_nop` to `Broadcast`, 2 KB to `Pvs` at
    /// the world origin and 1 KB to `Init`, each in messages of 1000 bytes.
    pub message_flood: bool,
    /// Calls queued by the test, run at the start of the next frame.
    pub actions: Actions,
    /// Called at the end of every `run_usercmd`.
    pub usercmd_hook: UsercmdHook,

    /// `(toucher index, other index)` of every `touch` call, in call order.
    pub touch_log: Vec<(u16, u16)>,
    /// When set, every `touch` removes both entities.
    pub touch_removes_both: bool,
    /// `update_client_data_calls` at the time of every `touch` call.
    pub touch_update_marks: Vec<usize>,
    /// When set, every `touch` gives `other` this `skin`.
    pub touch_sets_other_skin: Option<i16>,
    /// When set (with at least two extras), `server_activate` makes extra 1 a `FOLLOW` entity
    /// of extra 2, which stands inside a new trigger: the follower's first physics step
    /// touches it.
    pub follow_into_trigger: bool,
    /// When non-zero, `server_activate` creates a trigger holding this many boxes and sets
    /// `force_retouch`, so every settle pass touches each box.
    pub activate_crowd: usize,
    /// When set, every `touch` removes every entity of this classname.
    pub touch_removes_class: Option<String>,
    /// When set, every `touch` marks the toucher `FL_KILLME`.
    pub touch_kills_toucher: bool,
    /// When set, every `touch` makes the toucher `SOLID_NOT`.
    pub touch_unsolids_toucher: bool,
    /// When set, every `touch` links `other` again, asking for its touches.
    pub touch_relinks_other: bool,
    /// When set, a `touch` by an `other` of class `mover` links every entity of this class,
    /// asking for its touches.
    pub touch_links_class: Option<String>,
    /// `(toucher index, origin, velocity, flags)` of the toucher at every `touch` call whose
    /// toucher is a `test_mover`.
    pub mover_touch_states: Vec<(u16, Vec3, Vec3, u32)>,
    /// When set, a `touch` by a `test_mover` gives it this velocity.
    pub mover_touch_velocity: Option<Vec3>,
    /// When set, a `touch` by a `test_mover` removes it.
    pub mover_touch_removes: bool,
    /// When set, a `touch` by a `test_mover` gives it this `movetype`.
    pub mover_touch_movetype: Option<u8>,
    /// `(pusher index, blocker index)` of every `blocked` call, in call order.
    pub blocked_log: Vec<(u16, u16)>,
    /// When set, every `blocked` removes the pusher.
    pub blocked_removes_pusher: bool,
    /// When set, every `blocked` stops the pusher (zero velocity and angular velocity).
    pub blocked_stops_pusher: bool,
    /// When set, every `blocked` removes the entity that blocked the pusher.
    pub blocked_removes_other: bool,
}

impl TestGame {
    /// Runs `f` against the engine at the start of the next frame.
    pub fn act(&mut self, f: impl FnOnce(&mut EngineApi<'_>) + 'static) {
        self.actions.0.push(Box::new(f));
    }
}

impl GameDll for TestGame {
    fn usermsgs(&self) -> UserMsgRegistry {
        UserMsgRegistry::cs16_default()
    }

    fn server_activate(&mut self, eng: &mut EngineApi<'_>) {
        self.server_activate_calls += 1;
        if let Some(map) = &self.change_level_on_activate {
            eng.change_level(map);
        }
        self.activate_times.push(eng.time());
        self.call_order.push("activate".to_string());
        self.active_at_activate = (0..32).filter(|&s| eng.is_client_active(s)).collect();
        // Lands at model index 2 on a stub map.
        eng.precache_model("models/test.mdl")
            .expect("precache before lock");
        for sound in &self.precache_sounds {
            eng.precache_sound(sound).expect("precache before lock");
        }
        for event in &self.precache_events {
            assert_ne!(eng.precache_event(event), 0, "precache before lock");
        }
        for (dest, bytes) in &self.activate_sends {
            eng.send(*dest, bytes);
        }
        for n in 1..=self.extra_entities {
            let id = eng.create_entity("test_extra").expect("free edict");
            let vars = eng.ent_mut(id).expect("just allocated");
            vars.modelindex = 2;
            vars.origin = Vec3::new(0.0, 0.0, 16.0 * n as f32);
            vars.skin = self.extra_skin;
            vars.nextthink = self
                .extra_nextthink_overrides
                .get(n - 1)
                .copied()
                .unwrap_or(self.extra_nextthink);
            if self.nodraw_extras {
                vars.effects |= EF_NODRAW;
            }
            if self.rich_extras {
                let k = n as f32;
                vars.origin = Vec3::new(4000.0 - k, -3000.0 + 2.0 * k, 100.5 + k);
                vars.angles = Vec3::new((k * 3.7) % 360.0, (k * 1.3) % 360.0, (k * 5.1) % 360.0);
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
            }
        }
        if self.activate_crowd > 0 {
            let trigger = eng.create_entity("crowd_trigger").expect("free edict");
            eng.ent_mut(trigger).unwrap().solid = consts::SOLID_TRIGGER;
            eng.set_size(trigger, Vec3::splat(-64.0), Vec3::splat(64.0));
            eng.set_origin(trigger, Vec3::new(0.0, 0.0, 500.0));
            for _ in 0..self.activate_crowd {
                let id = eng.create_entity("crowd").expect("free edict");
                eng.ent_mut(id).unwrap().solid = consts::SOLID_BBOX;
                eng.set_size(id, Vec3::splat(-8.0), Vec3::splat(8.0));
                eng.set_origin(id, Vec3::new(0.0, 0.0, 500.0));
            }
            eng.set_force_retouch(100.0);
        }
        if self.follow_into_trigger {
            let mut extras = Vec::new();
            while let Some(id) = eng.find_by_classname(extras.last().copied(), "test_extra") {
                extras.push(id);
            }
            let (follower, parent) = (extras[0], extras[1]);
            let trigger = eng.create_entity("test_trigger").expect("free edict");
            eng.ent_mut(trigger).unwrap().solid = consts::SOLID_TRIGGER;
            eng.set_size(trigger, Vec3::splat(-64.0), Vec3::splat(64.0));
            eng.set_origin(trigger, Vec3::new(0.0, 0.0, 500.0));
            eng.set_origin(parent, Vec3::new(0.0, 0.0, 500.0));
            let v = eng.ent_mut(follower).unwrap();
            v.solid = consts::SOLID_BBOX;
            v.movetype = consts::MOVETYPE_FOLLOW;
            v.aiment = Some(parent);
            eng.set_size(follower, Vec3::splat(-8.0), Vec3::splat(8.0));
        }
    }

    fn spawn_entity(
        &mut self,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        classname: &str,
        keys: &[(String, String)],
    ) -> bool {
        self.spawned.push((classname.to_string(), keys.to_vec()));
        self.call_order.push(format!("spawn:{classname}"));
        self.spawn_times.push(eng.time());
        if classname == "test_selfremove" {
            // Removes the entity itself and still refuses it.
            eng.remove_entity(id);
            return false;
        }
        if classname == "test_initmsg" {
            for (dest, bytes) in &self.spawn_sends {
                eng.send(*dest, bytes);
            }
            return true;
        }
        if !classname.starts_with("test_keep") {
            return false;
        }
        let model = keys.iter().find(|(k, _)| k == "model").map(|(_, v)| v);
        if let Some(model) = model
            && eng.ent(id).is_some_and(|v| v.model.is_empty())
        {
            let result = eng.precache_model(model);
            self.spawn_precache.push(result);
            eng.set_model(id, model);
        }
        true
    }

    fn server_deactivate(&mut self, eng: &mut EngineApi<'_>) {
        self.server_deactivate_calls += 1;
        self.call_order.push("deactivate".to_string());
        if let Some(map) = &self.change_level_on_deactivate {
            eng.change_level(map);
        }
        if self.print_on_deactivate {
            for slot in 0..32 {
                eng.send(MsgDest::One(slot), &print_bytes(DEACTIVATE_PRINT));
            }
        }
    }

    fn client_connect(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> Result<(), String> {
        self.client_connect_calls += 1;
        if let Some(reason) = &self.kick_on_connect {
            eng.kick(slot, reason);
        }
        if self.flood_on_connect {
            send_chunked(eng, MsgDest::One(slot), &vec![1; self.flood_bytes]);
        }
        match &self.refuse {
            Some(text) => Err(text.clone()),
            None => Ok(()),
        }
    }

    fn client_put_in_server(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        self.client_put_in_server_calls += 1;
        let id = eng.client_edict(slot);
        if let Some(vars) = eng.ent_mut(id) {
            vars.origin = Vec3::new(64.0 * f32::from(slot), 0.0, 0.0);
            if let Some(origin) = self.spawn_origins.get(usize::from(slot)) {
                vars.origin = *origin;
                vars.view_ofs = Vec3::new(0.0, 0.0, 17.0);
            }
            vars.modelindex = 2;
            vars.health = 100.0;
        }
        self.late_precache = Some(eng.precache_model("models/late.mdl"));
        if self.shout_on_put_in_server {
            eng.send(MsgDest::All, &print_bytes(SHOUT));
        }
        if self.print_to_joiner_on_put_in_server {
            eng.send(MsgDest::One(slot), &print_bytes(JOINER_PRINT));
        }
        if let Some(vars) = eng.ent_mut(id) {
            if self.fixangle_on_put_in_server != 0 {
                vars.fixangle = self.fixangle_on_put_in_server;
                vars.angles = Vec3::new(10.0, 90.0, 5.0);
                vars.avelocity = Vec3::new(0.0, 33.0, 0.0);
            }
            vars.effects = self.effects_on_put_in_server;
        }
        if self.physinfo_on_put_in_server {
            eng.set_physics_key(slot, "slj", "0");
        }
        if self.scatter_extras {
            churn_extras(eng, 0);
        }
    }

    fn client_disconnect(&mut self, _eng: &mut EngineApi<'_>, slot: u8) {
        self.client_disconnect_calls += 1;
        self.call_order.push(format!("disconnect:{slot}"));
    }

    fn server_command(&mut self, _eng: &mut EngineApi<'_>, argv: &[String]) -> Option<String> {
        self.server_commands.push(argv.to_vec());
        match argv.first().map(String::as_str) {
            Some("gamecmd") => Some("game says hi\n".to_string()),
            Some("gameesc") => Some("a\x1b[31mb\nc".to_string()),
            _ => None,
        }
    }

    fn client_command(&mut self, eng: &mut EngineApi<'_>, slot: u8, argv: &[String]) {
        self.client_command_calls += 1;
        if argv.first().is_some_and(|c| c == "flood") {
            // `svc_nop` bytes: harmless if they ever reached the client.
            send_chunked(eng, MsgDest::One(slot), &vec![1; self.flood_bytes]);
        }
        if argv.first().is_some_and(|c| c == "kickme") {
            eng.kick(slot, GAME_KICK_REASON);
        }
        if argv.first().is_some_and(|c| c == "rekey") {
            // A new value on every call, so every call is a real change.
            let value = (self.client_command_calls).to_string();
            eng.set_client_key(slot, "rekey", &value);
        }
        if let [cmd, slot, key, value] = argv
            && cmd == "setkey"
            && let Ok(slot) = slot.parse::<u8>()
        {
            // `setkey <slot> <key> <value>`: sets a userinfo key of any slot.
            eng.set_client_key(slot, key, value);
        }
        if argv.first().is_some_and(|c| c == "bigprint") {
            // Enough `svc_print` messages of `BIG_PRINT` to be sent as a fragmented stream.
            let text = big_print();
            for _ in 0..BIG_PRINT_COUNT {
                eng.send(MsgDest::One(slot), &print_bytes(&text));
            }
        }
        if argv.first().is_some_and(|c| c == "biginfo") {
            // A userinfo update of slot 15 whose text is `BIG_INFO`.
            let mut w = MsgWriter::new();
            write_svc_updateuserinfo(&mut w, 15, 99, &big_info(), &[0; 16]);
            eng.send(MsgDest::One(slot), w.as_slice());
        }
        self.commands.push(argv.to_vec());
    }

    fn client_userinfo_changed(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) {
        self.client_userinfo_changed_calls += 1;
    }

    fn manages_voice(&self) -> bool {
        self.manages_voice
    }

    fn run_usercmd(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        cmd: &GoldSrcUserCmd,
        random_seed: u32,
    ) {
        self.run_usercmd_calls += 1;
        self.usercmd_times.push(eng.time());
        self.usercmd_frametimes.push(eng.frametime());
        self.random_seeds.push(random_seed);
        self.usercmd_msecs.push(cmd.msec);
        self.usercmd_cmds.push(cmd.clone());
        if self.flood_per_usercmd > 0 {
            // `svc_nop` bytes.
            send_chunked(
                eng,
                MsgDest::One(slot),
                &vec![svc::NOP; self.flood_per_usercmd],
            );
        }
        let id = eng.client_edict(slot);
        if let Some(vars) = eng.ent_mut(id) {
            vars.origin.x += cmd.forwardmove * f32::from(cmd.msec) / 1000.0;
        }
        for &other in &self.usercmd_touches {
            eng.player_touched(id, other);
        }
        if let Some(hook) = self.usercmd_hook.0.as_mut() {
            hook(eng, slot);
        }
    }

    fn post_usercmd(&mut self, eng: &mut EngineApi<'_>, _slot: u8, _cmd: &GoldSrcUserCmd) {
        self.post_usercmd_marks
            .push((eng.time(), self.touch_log.len()));
    }

    fn start_frame(&mut self, eng: &mut EngineApi<'_>, _frametime: f32) {
        self.start_frame_calls += 1;
        self.start_frame_times.push(eng.time());
        for action in std::mem::take(&mut self.actions.0) {
            action(eng);
        }
        if self.message_flood {
            for _ in 0..2 {
                eng.send(MsgDest::Broadcast, &[svc::NOP; 1000]);
                eng.send(MsgDest::Pvs(Vec3::ZERO), &[svc::NOP; 1000]);
            }
            eng.send(MsgDest::Init, &[svc::NOP; 1000]);
        }
    }

    fn think(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        self.think_log.push((id.index, now));
        let player = eng.client_edict(0);
        self.think_player_x
            .push(eng.ent(player).map_or(f32::NAN, |v| v.origin.x));
        if self.think_reschedules
            && let Some(vars) = eng.ent_mut(id)
        {
            vars.nextthink = now;
        }
        if let Some(index) = self.think_removes_index
            && let Some(victim) = eng.entity_ids().into_iter().find(|v| v.index == index)
        {
            eng.remove_entity(victim);
        }
        if self.think_creates_child
            && eng.ent(id).is_some_and(|v| v.classname == "test_extra")
            && let Some(child) = eng.create_entity("test_child")
        {
            if let Some(vars) = eng.ent_mut(child) {
                vars.nextthink = now;
            }
            self.children.push(child.index);
        }
        if let Some(vars) = eng.ent_mut(id) {
            if self.think_kills_self {
                vars.flags |= FL_KILLME;
            }
            if let Some(skin) = self.think_sets_skin {
                vars.skin = skin;
            }
        }
        if self.think_removes_self {
            eng.remove_entity(id);
        }
        if let Some(model) = &self.think_precaches {
            self.think_precache_results.push(eng.precache_model(model));
        }
    }

    fn touch(&mut self, eng: &mut EngineApi<'_>, toucher: EdictId, other: EdictId) {
        self.touch_log.push((toucher.index, other.index));
        self.touch_times.push(eng.time());
        self.touch_other_velocities
            .push(eng.ent(other).map_or(Vec3::ZERO, |v| v.velocity));
        if let Some(v) = eng.ent(toucher).filter(|v| v.classname == "test_mover") {
            self.mover_touch_states
                .push((toucher.index, v.origin, v.velocity, v.flags));
            if let Some(velocity) = self.mover_touch_velocity {
                eng.ent_mut(toucher).unwrap().velocity = velocity;
            }
            if let Some(movetype) = self.mover_touch_movetype {
                eng.ent_mut(toucher).unwrap().movetype = movetype;
            }
            if self.mover_touch_removes {
                eng.remove_entity(toucher);
            }
        }
        self.touch_update_marks.push(self.update_client_data_calls);
        if let Some(skin) = self.touch_sets_other_skin {
            eng.ent_mut(other).unwrap().skin = skin;
        }
        if self.touch_removes_both {
            eng.remove_entity(toucher);
            eng.remove_entity(other);
        }
        if let Some(class) = &self.touch_removes_class {
            while let Some(id) = eng.find_by_classname(None, class) {
                eng.remove_entity(id);
            }
        }
        if self.touch_kills_toucher {
            eng.ent_mut(toucher).unwrap().flags |= consts::FL_KILLME;
        }
        if self.touch_unsolids_toucher {
            eng.ent_mut(toucher).unwrap().solid = consts::SOLID_NOT;
        }
        if self.touch_relinks_other {
            eng.link_entity(other, true);
        }
        if let Some(class) = &self.touch_links_class
            && eng.ent(other).is_some_and(|v| v.classname == "mover")
        {
            let mut linked = None;
            while let Some(id) = eng.find_by_classname(linked, class) {
                eng.link_entity(id, true);
                linked = Some(id);
            }
        }
    }

    fn blocked(&mut self, eng: &mut EngineApi<'_>, pusher: EdictId, other: EdictId) {
        self.blocked_log.push((pusher.index, other.index));
        if self.blocked_stops_pusher
            && let Some(v) = eng.ent_mut(pusher)
        {
            v.velocity = Vec3::ZERO;
            v.avelocity = Vec3::ZERO;
        }
        if self.blocked_removes_pusher {
            eng.remove_entity(pusher);
        }
        if self.blocked_removes_other {
            eng.remove_entity(other);
        }
    }

    fn update_client_data(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> GoldSrcClientData {
        self.update_client_data_calls += 1;
        if self.print_in_update_client_data {
            eng.send(MsgDest::One(slot), &print_bytes(CLIENTDATA_PRINT));
        }
        if self.broadcast_every_frame {
            eng.send(MsgDest::All, &[svc::NOP]);
            let frame = self.update_client_data_calls.to_string();
            eng.set_client_key(slot, "frame", &frame);
        }
        if self.churn_extras {
            churn_extras(eng, self.update_client_data_calls);
        }
        let id = eng.client_edict(slot);
        let vars = eng.ent(id).cloned().unwrap_or_default();
        GoldSrcClientData {
            origin: vars.origin,
            health: vars.health,
            maxspeed: 250.0,
            physinfo: eng.physics_info(slot),
            ..Default::default()
        }
    }

    fn get_weapon_data(
        &mut self,
        _eng: &mut EngineApi<'_>,
        slot: u8,
        out: &mut [GoldSrcWeaponData; 64],
    ) -> bool {
        self.weapon_data_slots.push(slot);
        let Some(list) = &self.weapon_list else {
            return false;
        };
        for (index, data) in list {
            out[usize::from(*index)] = *data;
        }
        true
    }

    fn setup_visibility(&mut self, _eng: &mut EngineApi<'_>, slot: u8) -> Option<glam::Vec3> {
        self.setup_visibility_slots.push(slot);
        self.visibility_eye
    }

    fn add_to_full_pack(
        &mut self,
        _eng: &mut EngineApi<'_>,
        ctx: &FullPackCtx<'_>,
        _state: &mut GoldSrcEntityState,
    ) -> bool {
        // The engine asks about every entity; this game, like the source without its PVS
        // history, takes the ones potentially visible (and the viewer's own) and records only
        // those.
        if !ctx.in_pvs && ctx.ent_id != ctx.viewer_id {
            return false;
        }
        self.add_to_full_pack_calls += 1;
        self.add_to_full_pack_ents.insert(ctx.ent);
        self.add_to_full_pack_pairs.insert((ctx.viewer, ctx.ent));
        true
    }
}

/// Sets the `nextthink` of the `test_extra` entities at the start of the next frame, after the
/// settle passes of activation (which run thinks due before about `sv_time + 0.1`): the n-th
/// gets `overrides[n]` where there is one, `default` otherwise.
pub fn schedule_extra_thinks(h: &mut Harness, default: f64, overrides: Vec<f64>) {
    h.server.game_mut().act(move |eng| {
        let mut after = None;
        let mut n = 0;
        while let Some(id) = eng.find_by_classname(after, "test_extra") {
            eng.ent_mut(id).expect("live").nextthink = overrides.get(n).copied().unwrap_or(default);
            after = Some(id);
            n += 1;
        }
    });
}

/// Reason of the kick `client_command("kickme")` issues.
pub const GAME_KICK_REASON: &str = "Kicked by the game";

/// Text of the `svc_print` that `print_on_deactivate` writes.
pub const DEACTIVATE_PRINT: &str = "old map\n";

/// `svc_print` messages `client_command("bigprint")` writes, each of [`big_print`].
pub const BIG_PRINT_COUNT: usize = 40;

/// Text of the `svc_print` messages `client_command("bigprint")` writes: 400 bytes.
pub fn big_print() -> String {
    format!("{}\n", "b".repeat(399))
}

/// Text of the `svc_print` that `print_to_joiner_on_put_in_server` sends to the joiner.
pub const JOINER_PRINT: &str = "for the joiner only";

/// Text of the `svc_print` that `print_in_update_client_data` sends.
pub const CLIENTDATA_PRINT: &str = "from update_client_data";

/// Text of the `svc_print` that `shout_on_put_in_server` broadcasts.
pub const SHOUT: &str = "shout\n";

/// Text of the userinfo update `client_command("biginfo")` sends: about 1900 bytes.
pub fn big_info() -> String {
    (0..95).map(|i| format!("\\key{i:03}\\{i:012}")).collect()
}

/// `EF_NODRAW` in `EntVars::effects`.
pub const EF_NODRAW: u32 = 128;

/// Gives every `test_extra` entity values derived from its index and `call`.
fn churn_extras(eng: &mut EngineApi<'_>, call: usize) {
    let mut ids = Vec::new();
    while let Some(id) = eng.find_by_classname(ids.last().copied(), "test_extra") {
        ids.push(id);
    }
    let k = call as f32;
    for id in ids {
        let n = f32::from(id.index);
        let vars = eng.ent_mut(id).expect("live");
        vars.origin = Vec3::new(8.0 * n + k, -4.0 * n - k, 16.0 * n + 0.5 * k);
        vars.angles = Vec3::new((n + k) % 90.0, (3.0 * n + k) % 360.0, (n * 7.0) % 180.0);
        vars.frame = (n + k) % 200.0;
        vars.framerate = 1.0 + (n % 7.0) * 0.25;
        vars.sequence = id.index % 50;
        vars.skin = (id.index % 13) as i16;
        vars.body = (id.index % 11) as u8;
        vars.renderamt = (id.index % 251) as u8;
    }
}
