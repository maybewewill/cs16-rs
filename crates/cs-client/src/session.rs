//! The session layer between the window and `cs-clientcore`: no session, a local game (the
//! engine and the game in this process over loopback) or a connection to a server over UDP.
//! Both run the same [`Connection`]; only the transport differs. Nothing here touches a window
//! or a GPU, so the tests run headless.

use std::collections::{BTreeMap, BTreeSet};
use std::net::ToSocketAddrs;
use std::sync::Arc;

use cs_clientcore::events::FiredEvent;
use cs_clientcore::hud::HudState;
use cs_clientcore::{
    ConnState, Connection, ConnectionConfig, ConsoleCommand, DemoPlayer, SoundCommand,
    ViewAngleUpdate, VoiceEvent,
};
use cs_local::{FRAME_SECS, LocalGame, LocalOptions};
use cs_pm::collision::WorldCollision;
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::info::InfoString;
use cs_transport::{PeerAddr, UdpTransport};
use cs_vfs::Vfs;
use glam::Vec3;

use cs_client::resource_files::VfsResourceFiles;
use cs_client::view::{FrameView, MapFxWorld, ViewBuilder, ViewInputs};

/// The port a server listens on when the address has none.
pub const DEFAULT_PORT: u16 = 27015;
/// The longest stretch of real time one frame steps the local server (a hitch is not caught up).
const MAX_STEP: f64 = 0.1;

/// Predicted local player kinematics sample used by client-side `cl_ljstats`.
#[derive(Debug, Clone, Copy)]
pub struct LocalLjSample {
    pub origin: Vec3,
    pub velocity: Vec3,
    pub on_ground: bool,
    pub ducking: bool,
    pub waterlevel: i32,
    pub teleported: bool,
    pub maxspeed: f32,
    pub gravity: f32,
    pub airaccelerate: f32,
}

enum Kind {
    None,
    Local {
        game: Box<LocalGame>,
        /// Real time not yet run as server frames.
        pending: f64,
    },
    Remote {
        conn: Box<Connection<UdpTransport>>,
        now: f64,
    },
    Demo {
        player: Box<DemoPlayer>,
        fired: Vec<FiredEvent>,
    },
}

/// Runs `$body` with `$conn` bound to the session's connection, whichever transport it has.
macro_rules! with_conn {
    ($self:expr, $conn:ident => $body:expr, else $none:expr) => {
        match &$self.kind {
            Kind::None | Kind::Demo { .. } => $none,
            Kind::Local { game, .. } => {
                let $conn = game.connection();
                $body
            }
            Kind::Remote { conn, .. } => {
                let $conn = &**conn;
                $body
            }
        }
    };
}

macro_rules! with_conn_mut {
    ($self:expr, $conn:ident => $body:expr, else $none:expr) => {
        match &mut $self.kind {
            Kind::None | Kind::Demo { .. } => $none,
            Kind::Local { game, .. } => {
                let $conn = game.connection_mut();
                $body
            }
            Kind::Remote { conn, .. } => {
                let $conn = &mut **conn;
                $body
            }
        }
    };
}

/// A session and the things the shell keeps for it.
pub struct Session {
    kind: Kind,
    pub view: ViewBuilder,
    map_name: Option<String>,
    collision: Option<Arc<WorldCollision>>,
    vfs: Option<Vfs>,
}

impl Session {
    pub fn none() -> Self {
        Self {
            kind: Kind::None,
            view: ViewBuilder::new(),
            map_name: None,
            collision: None,
            vfs: None,
        }
    }

    /// Starts a local game on `map` and signs the client on.
    #[inline(never)]
    pub fn start_local(vfs: &Vfs, map: &str, opts: &LocalOptions) -> Result<Self, String> {
        let game = LocalGame::start_boxed(vfs, map, opts)?;
        let mut s = Self::none();
        s.kind = Kind::Local { game, pending: 0.0 };
        s.vfs = Some(vfs.clone());
        s.map_name = Some(map.to_string());
        s.setup_connection(opts.player_name.as_str(), true);
        Ok(s)
    }

    #[inline(never)]
    fn build_remote_connection(
        transport: UdpTransport,
        peer: std::net::SocketAddr,
        cfg: ConnectionConfig,
        vfs: Option<&Vfs>,
        vgui_menus: bool,
    ) -> Box<Connection<UdpTransport>> {
        let mut conn = Box::new(Connection::new(transport, PeerAddr::Udp(peer), cfg));
        conn.set_http_fetcher(Box::new(cs_client::http_dl::NativeHttpFetcher::new()));
        if let Some(v) = vfs {
            conn.set_files(Box::new(VfsResourceFiles::new(v.clone())));
            if let Ok(wad) = v.read_bytes("tempdecal.wad")
                && cs_assets::hpak::validate_spray_wad(&wad, 65536).is_ok()
            {
                let _ = conn.set_custom_spray(wad);
            }
        }
        conn.set_userinfo("_vgui_menus", if vgui_menus { "1" } else { "0" });
        conn.set_userinfo(cs_mod_api::MOD_CAPABILITY_KEY, "1");
        conn.connect();
        conn
    }

    /// Connects to the server at `addr` (`host`, `host:port`); the answer comes in the frames.
    #[inline(never)]
    pub fn connect_remote(
        vfs: Option<&Vfs>,
        addr: &str,
        name: &str,
        vgui_menus: bool,
    ) -> Result<Self, String> {
        let target = if addr.contains(':') {
            addr.to_string()
        } else {
            format!("{addr}:{DEFAULT_PORT}")
        };
        let peer = target
            .to_socket_addrs()
            .map_err(|e| format!("cannot resolve {addr}: {e}"))?
            .find(std::net::SocketAddr::is_ipv4)
            .ok_or(format!("{addr} has no IPv4 address"))?;
        let transport = UdpTransport::bind("0.0.0.0:0").map_err(|e| e.to_string())?;
        let steam_id = 76_561_197_960_265_728 + u64::from(std::process::id());
        let cfg = ConnectionConfig::new(name, steam_id, &md5_hex(b"cs16-rs client"));
        let conn = Self::build_remote_connection(transport, peer, cfg, vfs, vgui_menus);
        let mut s = Self::none();
        s.kind = Kind::Remote { conn, now: 0.0 };
        s.vfs = vfs.cloned();
        s.setup_connection(name, false);
        Ok(s)
    }

    fn setup_connection(&mut self, _name: &str, local: bool) {
        let vfs = self.vfs.clone();
        let names = self.view.names();
        let collision = self.collision.clone();
        with_conn_mut!(self, c => {
            c.frames_mut().set_remote_is_local(local);
            c.set_fx_world(Box::new(MapFxWorld::new(collision, vfs, names)));
        }, else ());
    }

    /// Starts offline `.dem` playback from parsed `HLDEMO` Protocol 5 bytes.
    pub fn start_demo(vfs: Option<&Vfs>, bytes: &[u8]) -> Result<Self, String> {
        let player = DemoPlayer::from_bytes(bytes).map_err(|e| format!("bad demo: {e}"))?;
        let mut s = Self::none();
        s.vfs = vfs.cloned();
        s.kind = Kind::Demo {
            player: Box::new(player),
            fired: Vec::new(),
        };
        Ok(s)
    }

    pub fn is_demo(&self) -> bool {
        matches!(self.kind, Kind::Demo { .. })
    }

    pub fn demo_player(&self) -> Option<&DemoPlayer> {
        match &self.kind {
            Kind::Demo { player, .. } => Some(player),
            _ => None,
        }
    }

    pub fn demo_player_mut(&mut self) -> Option<&mut DemoPlayer> {
        match &mut self.kind {
            Kind::Demo { player, .. } => Some(player),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub fn is_recording(&self) -> bool {
        with_conn!(self, c => c.is_recording(), else false)
    }

    pub fn start_recording(&mut self, game_dir: &str) {
        with_conn_mut!(self, c => c.start_recording(game_dir), else ());
    }

    pub fn stop_recording(&mut self) -> Result<Option<Vec<u8>>, String> {
        with_conn_mut!(
            self,
            c => c.stop_recording().map_err(|e| format!("demo encode error: {e}")),
            else Ok(None)
        )
    }

    pub fn is_active(&self) -> bool {
        !matches!(self.kind, Kind::None)
    }

    pub fn is_local(&self) -> bool {
        matches!(self.kind, Kind::Local { .. })
    }

    pub fn with_local_game_mut<R>(&mut self, f: impl FnOnce(&mut LocalGame) -> R) -> Option<R> {
        match &mut self.kind {
            Kind::Local { game, .. } => Some(f(game)),
            _ => None,
        }
    }

    pub fn state(&self) -> Option<ConnState> {
        match &self.kind {
            Kind::Demo { .. } => Some(ConnState::InGame),
            _ => with_conn!(self, c => Some(c.state().clone()), else None),
        }
    }

    pub fn in_game(&self) -> bool {
        self.state() == Some(ConnState::InGame)
    }

    pub fn download_progress(&self) -> Option<(usize, Option<String>)> {
        with_conn!(self, c => Some(c.download_progress()), else None)
    }

    pub fn remote_udp_addr(&self) -> Option<std::net::SocketAddr> {
        match &self.kind {
            Kind::Remote { conn, .. } => match conn.server_addr() {
                PeerAddr::Udp(sa) => Some(sa),
                _ => None,
            },
            _ => None,
        }
    }

    /// The session clock: what the connection is pumped with and the effects run on.
    pub fn now(&self) -> f64 {
        match &self.kind {
            Kind::None => 0.0,
            Kind::Local { game, pending } => game.time() + pending,
            Kind::Remote { now, .. } => *now,
            Kind::Demo { player, .. } => player.current_time(),
        }
    }

    /// Steps the session by `dt` real seconds: a local game runs its 10 ms server frames, a
    /// remote one pumps the socket.
    pub fn advance(&mut self, dt: f64) {
        match &mut self.kind {
            Kind::None => {}
            Kind::Local { game, pending } => {
                *pending += dt.clamp(0.0, MAX_STEP);
                while *pending >= FRAME_SECS {
                    game.step();
                    *pending -= FRAME_SECS;
                }
            }
            Kind::Remote { conn, now } => {
                *now += dt;
                conn.pump(*now);
            }
            Kind::Demo { player, fired } => {
                fired.extend(player.advance(dt));
            }
        }
    }

    /// The map the server runs, once the resource list named it.
    pub fn server_map(&self) -> Option<String> {
        match &self.kind {
            Kind::Demo { player, .. } => {
                let m = player
                    .precache()
                    .world_model()
                    .unwrap_or_else(|| player.map_name());
                (!m.is_empty()).then(|| {
                    m.trim_start_matches("maps/")
                        .trim_end_matches(".bsp")
                        .to_string()
                })
            }
            _ => with_conn!(self, c => c
                .precache()
                .world_model()
                .map(|m| m.trim_start_matches("maps/").trim_end_matches(".bsp").to_string()),
                else None),
        }
    }

    pub fn loaded_map(&self) -> Option<&str> {
        self.map_name.as_deref()
    }

    pub fn set_map_bsp(&mut self, bsp: Option<Arc<cs_assets::bsp::BspMap>>) {
        self.view.set_map_bsp(bsp);
    }

    pub fn collision(&self) -> Option<&Arc<WorldCollision>> {
        self.collision.as_ref()
    }

    /// Gives the prediction and the temp entities the map's collision (after each map change).
    pub fn set_map(&mut self, name: &str, collision: Option<Arc<WorldCollision>>) {
        self.map_name = Some(name.to_string());
        self.collision = collision.clone();
        self.view.reset_map();
        self.view.set_map_bounds(collision.as_deref());
        self.view
            .set_world_context(collision.clone(), self.vfs.clone());
        let vfs = self.vfs.clone();
        let names = self.view.names();
        match &mut self.kind {
            Kind::Demo { player, .. } => {
                player.set_fx_world(Box::new(MapFxWorld::new(collision, vfs, names)));
            }
            _ => with_conn_mut!(self, c => {
                c.set_world_collision(collision.clone());
                c.set_fx_world(Box::new(MapFxWorld::new(collision, vfs, names)));
            }, else ()),
        }
    }

    pub fn send_stringcmd(&mut self, cmd: &str) {
        // No server is there in a demo; an HLTV-mode demo answers the spectator commands itself.
        if let Kind::Demo { player, .. } = &mut self.kind {
            player.hltv_command(cmd);
            return;
        }
        with_conn_mut!(self, c => c.send_stringcmd(cmd), else ());
    }

    /// A line of the connection's own console (`cmd`, `setinfo`).
    pub fn execute_local(&mut self, line: &str) {
        with_conn_mut!(self, c => c.execute_local(line), else ());
    }

    /// `ex_interp` after the bounds of `CL_ComputeClientInterpolationAmount`, in seconds.
    pub fn interp(&self) -> f32 {
        with_conn!(self, c => c.frames().settings.interp, else 0.1)
    }

    pub fn queue_cmd(&mut self, cmd: GoldSrcUserCmd) {
        // An HLTV-mode demo has no server to send commands to: its free camera flies on them.
        if let Kind::Demo { player, .. } = &mut self.kind {
            player.hltv_fly(&cmd);
            return;
        }
        with_conn_mut!(self, c => c.queue_cmd(cmd), else ());
    }

    /// Mirrors the user's `alias` table into the connection's command buffer (stuffed text may
    /// call an alias; retail resolves aliases before commands).
    pub fn set_aliases<'a>(&mut self, aliases: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let pairs: Vec<(&str, &str)> = aliases.into_iter().collect();
        with_conn_mut!(self, c => c.set_aliases(pairs.iter().copied()), else ());
    }

    pub fn take_shell_commands(&mut self) -> Vec<ConsoleCommand> {
        with_conn_mut!(self, c => c.take_shell_commands(), else Vec::new())
    }

    /// Drains allowed `(cvar, value)` assignments originating from `svc_stufftext`.
    pub fn take_stuffed_cvars(&mut self) -> Vec<(String, String)> {
        with_conn_mut!(self, c => c.take_stuffed_cvars(), else Vec::new())
    }

    /// The server console of a local game; `None` when the server is somewhere else.
    pub fn server_console(&mut self, line: &str) -> Option<String> {
        match &mut self.kind {
            Kind::Local { game, .. } => Some(game.console(line)),
            _ => None,
        }
    }

    /// Ends the session: a local server is shut down, a remote one told `disconnect`.
    pub fn close(&mut self) {
        match &mut self.kind {
            Kind::Local { game, .. } => game.shutdown(),
            Kind::Remote { conn, .. } => conn.execute_local("disconnect"),
            Kind::None | Kind::Demo { .. } => {}
        }
        *self = Self::none();
    }

    /// The sound commands since the last call.
    pub fn take_sounds(&mut self) -> Vec<SoundCommand> {
        match &mut self.kind {
            Kind::Demo { player, .. } => player.take_sounds(),
            _ => with_conn_mut!(self, c => c.fx_mut().sounds.drain(), else Vec::new()),
        }
    }

    /// Incoming `svc_voiceinit` and `svc_voicedata` events since the last call.
    pub fn take_voice_events(&mut self) -> Vec<VoiceEvent> {
        with_conn_mut!(self, c => c.fx_mut().voice.drain(), else Vec::new())
    }

    /// Queues an encoded outgoing `clc_voicedata` packet for the server.
    pub fn send_voice_data(&mut self, data: &[u8]) {
        with_conn_mut!(self, c => c.send_voice_data(data), else ());
    }

    pub fn with_hud<R>(&self, f: impl FnOnce(&HudState) -> R) -> Option<R> {
        match &self.kind {
            Kind::Demo { player, .. } => Some(f(player.hud())),
            _ => with_conn!(self, c => Some(f(&c.fx().hud)), else None),
        }
    }

    /// Whether the server the session is on is paused (`cl.paused`; `svc_setpause`).
    pub fn server_paused(&self) -> bool {
        match &self.kind {
            Kind::Demo { .. } => false,
            _ => with_conn!(self, c => c.server_paused(), else false),
        }
    }

    pub fn with_hud_mut<R>(&mut self, f: impl FnOnce(&mut HudState) -> R) -> Option<R> {
        match &mut self.kind {
            Kind::Demo { player, .. } => Some(f(player.hud_mut())),
            _ => with_conn_mut!(self, c => Some(f(&mut c.fx_mut().hud)), else None),
        }
    }

    /// Player names by slot, from the userinfo strings.
    pub fn player_names(&self) -> BTreeMap<u8, String> {
        let map = match &self.kind {
            Kind::Demo { player, .. } => player.userinfos(),
            _ => {
                return with_conn!(self, c => c
                    .userinfos()
                    .iter()
                    .filter_map(|(slot, raw)| {
                        InfoString::parse(raw)
                            .get("name")
                            .map(|n| (*slot, n.to_string()))
                    })
                    .collect(),
                    else BTreeMap::new());
            }
        };
        map.iter()
            .filter_map(|(slot, raw)| {
                InfoString::parse(raw)
                    .get("name")
                    .map(|n| (*slot, n.to_string()))
            })
            .collect()
    }

    /// Stable per-slot identity (`*sid` userinfo) used for the voice ban list.
    pub fn player_identities(&self) -> BTreeMap<u8, String> {
        let pick = |map: &BTreeMap<u8, String>| -> BTreeMap<u8, String> {
            map.iter()
                .filter_map(|(slot, raw)| {
                    InfoString::parse(raw)
                        .get("*sid")
                        .filter(|s| !s.is_empty())
                        .map(|s| (*slot, s.to_string()))
                })
                .collect()
        };
        match &self.kind {
            Kind::Demo { player, .. } => pick(player.userinfos()),
            _ => with_conn!(self, c => pick(c.userinfos()), else BTreeMap::new()),
        }
    }

    /// Slots whose userinfo carries `*bot` > 0 (the scoreboard shows `BOT` instead of a ping).
    pub fn bot_slots(&self) -> BTreeSet<u8> {
        let is_bot = |raw: &str| {
            InfoString::parse(raw)
                .get("*bot")
                .and_then(|v| v.trim().parse::<i32>().ok())
                .is_some_and(|v| v > 0)
        };
        match &self.kind {
            Kind::Demo { player, .. } => player
                .userinfos()
                .iter()
                .filter(|(_, raw)| is_bot(raw))
                .map(|(slot, _)| *slot)
                .collect(),
            _ => with_conn!(self, c => c
                .userinfos()
                .iter()
                .filter(|(_, raw)| is_bot(raw))
                .map(|(slot, _)| *slot)
                .collect(),
                else BTreeSet::new()),
        }
    }

    pub fn local_slot(&self) -> Option<u8> {
        match &self.kind {
            // An HLTV demo has no local player.
            Kind::Demo { player, .. } if player.force_hltv() => None,
            Kind::Demo { player, .. } => player.server_info().map(|i| i.player_slot),
            _ => with_conn!(self, c => c.player_slot(), else None),
        }
    }

    /// The weapons the player carries, as `weapon_id` bits of the client data.
    pub fn owned_weapons(&self) -> u32 {
        match &self.kind {
            Kind::Demo { player, .. } => player.client_data().map_or(0, |d| d.weapons),
            _ => with_conn!(self, c => c.client_data().map_or(0, |d| d.weapons), else 0),
        }
    }

    /// The footsteps and other sounds the prediction made.
    pub fn take_predicted_sounds(&mut self) -> Vec<cs_clientcore::predict::PredictedSound> {
        with_conn_mut!(self, c => c.predictor_mut().take_sounds(), else Vec::new())
    }

    /// `sound/materials.txt`, for the texture sounds of the prediction.
    pub fn connection_predictor_materials(&mut self, txt: &[u8]) {
        with_conn_mut!(self, c => c.predictor_mut().set_materials(txt), else ());
    }

    /// The horizontal speed of the local player, from the prediction.
    pub fn local_speed(&self) -> f32 {
        with_conn!(self, c => {
            let v = c.predictor().prediction().simvel;
            Vec3::new(v.x, v.y, 0.0).length()
        }, else 0.0)
    }

    /// Crosshair inputs from prediction & HUD state:
    /// `(weapon_id, weapon_flags, on_ground, ducking, speed_2d, clip)`.
    pub fn local_crosshair_state(&self) -> (u8, u32, bool, bool, f32, i32) {
        with_conn!(self, c => {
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
                .unwrap_or(0);
            let cd = c.client_data();
            let on_ground = p.onground >= 0 || cd.is_some_and(|d| (d.flags & 0x200) != 0);
            let ducking = (p.flags & 0x4000) != 0 || cd.is_some_and(|d| (d.flags & 0x4000) != 0);
            let spd = Vec3::new(p.simvel.x, p.simvel.y, 0.0).length();
            (wid, wstate, on_ground, ducking, spd, clip)
        }, else (0, 0, true, false, 0.0, 0))
    }

    /// Snapshot of predicted local player kinematics for client-side `cl_ljstats`.
    pub fn local_lj_sample(&self) -> Option<LocalLjSample> {
        with_conn!(self, c => {
            let p = c.predictor().prediction();
            if !p.predicted {
                return None;
            }
            let cd = c.client_data();
            let (gravity, airaccelerate) = c
                .movevars()
                .map_or((800.0, 10.0), |m| (m.gravity, m.airaccelerate));
            let on_ground = p.onground >= 0 || cd.is_some_and(|d| (d.flags & 0x200) != 0);
            let ducking = (p.flags & 0x4000) != 0 || cd.is_some_and(|d| (d.flags & 0x4000) != 0);
            let maxspeed = cd.map_or(250.0, |d| d.maxspeed);
            Some(LocalLjSample {
                origin: p.simorg,
                velocity: p.simvel,
                on_ground,
                ducking,
                waterlevel: p.waterlevel,
                teleported: p.teleported,
                maxspeed,
                gravity,
                airaccelerate,
            })
        }, else None)
    }

    /// Drains new console lines (`Con_Printf`) since the last call.
    pub fn take_console_lines(&mut self) -> Vec<String> {
        match &mut self.kind {
            Kind::Demo { player, .. } => player.take_console_lines(),
            _ => with_conn_mut!(self, c => c.take_console_lines(), else Vec::new()),
        }
    }

    /// Drains server-forced view angle updates (`svc_setangle`, `svc_addangle`) since the last call.
    pub fn take_view_angle_updates(&mut self) -> Vec<ViewAngleUpdate> {
        match &mut self.kind {
            Kind::Demo { player, .. } => player.take_view_angle_updates(),
            _ => with_conn_mut!(self, c => c.take_view_angle_updates(), else Vec::new()),
        }
    }

    /// Drains raw custom `UserMsg` packets not handled by built-in GoldSrc HUD reducers.
    pub fn drain_unknown_usermsgs(&mut self) -> Vec<cs_clientcore::hud::UnknownUserMsg> {
        match &mut self.kind {
            Kind::Demo { player, .. } => player.hud_mut().unknown_messages.drain(..).collect(),
            _ => {
                with_conn_mut!(self, c => c.fx_mut().hud.unknown_messages.drain(..).collect(), else Vec::new())
            }
        }
    }

    pub fn has_client_cvar(&self, name: &str) -> bool {
        with_conn!(self, c => c.cvars().find(name).is_some(), else false)
    }

    pub fn client_cvar(&self, name: &str) -> Option<String> {
        with_conn!(self, c => c.cvars().find(name).map(|v| v.value.clone()), else None)
    }

    pub fn set_client_cvar(&mut self, name: &str, value: &str) {
        with_conn_mut!(self, c => {
            if c.cvars().find(name).is_some() {
                c.set_cvar(name, value);
            } else {
                c.set_userinfo_live(name, value);
            }
        }, else ());
    }

    pub fn request_full_update(&mut self) {
        with_conn_mut!(self, c => c.request_full_update(), else ());
    }

    pub fn delta_clear(&mut self) {
        with_conn_mut!(self, c => c.delta_clear(), else ());
    }

    pub fn delta_stats_summary(&self) -> String {
        with_conn!(self, c => c.delta_stats_summary(), else "No active session.".to_string())
    }

    pub fn with_net_graph<R>(
        &self,
        f: impl FnOnce(&cs_clientcore::NetGraphTelemetry) -> R,
    ) -> Option<R> {
        with_conn!(self, c => Some(f(c.net_graph())), else None)
    }

    /// Active `svc_setview` camera entity (`None` or local player entity uses 1st-person eye).
    pub fn view_entity(&self) -> Option<u16> {
        match &self.kind {
            Kind::Demo { player, .. } => player.view_entity(),
            _ => with_conn!(self, c => c.view_entity(), else None),
        }
    }

    /// Drains predicted `EV_WeaponAnimation(seq, body)` events emitted on first-time client
    /// weapon prediction (`cl_lw 1`).
    pub fn drain_view_anims(&mut self) -> Vec<(i32, i32)> {
        with_conn_mut!(
            self,
            c => c
                .drain_view_anims()
                .into_iter()
                .map(|a| (a.seq, a.body))
                .collect(),
            else Vec::new()
        )
    }

    /// Updates `cl_corpsestay` corpse retention duration on the session's `ClientEffects`.
    pub fn set_corpse_stay(&mut self, secs: f64) {
        match &mut self.kind {
            Kind::Demo { player, .. } => player.fx_mut().set_corpse_stay(secs),
            _ => with_conn_mut!(self, c => c.fx_mut().set_corpse_stay(secs), else ()),
        }
    }

    /// Steps Geiger radiation clicks on the session's `ClientEffects` (throttled internally).
    pub fn step_geiger(&mut self, now: f64) {
        match &mut self.kind {
            Kind::Demo { player, .. } => player.fx_mut().step_geiger(now),
            _ => with_conn_mut!(self, c => c.fx_mut().step_geiger(now), else ()),
        }
    }

    /// `httpstop`: abandons running HTTP FastDL transfers of the active connection.
    pub fn http_stop(&mut self) {
        with_conn_mut!(self, c => c.http_stop(), else ());
    }

    /// Returns `(movevars.zmax, movevars.wave_height)` once `svc_newmovevars` arrived.
    pub fn movevars_world_range(&self) -> Option<(f32, f32)> {
        match &self.kind {
            Kind::Demo { player, .. } => player.movevars().map(|m| (m.zmax, m.wave_height)),
            _ => with_conn!(self, c => c.movevars().map(|m| (m.zmax, m.wave_height)), else None),
        }
    }

    /// Returns server sun lighting `(sky_vec, sky_color)` from `svc_newmovevars` when populated.
    pub fn movevars_sky_lighting(&self) -> Option<(Vec3, Option<[f32; 3]>)> {
        let extract = |m: &cs_proto48::messages::MoveVarsMsg| {
            let v = Vec3::from_array(m.skyvec);
            let has_vec = v.is_finite() && v.length_squared() > 1e-4;
            let col = m.skycolor;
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
        };
        match &self.kind {
            Kind::Demo { player, .. } => player.movevars().and_then(extract),
            _ => with_conn!(self, c => c.movevars().and_then(extract), else None),
        }
    }

    /// Inspects in-memory `!MD5` custom spray WADs received via `svc_customization`.
    pub fn with_custom_sprays<R>(
        &self,
        f: impl FnOnce(&BTreeMap<[u8; 16], Vec<u8>>) -> R,
    ) -> Option<R> {
        match &self.kind {
            Kind::Demo { player, .. } => Some(f(&player.hud().custom_sprays)),
            _ => with_conn!(self, c => Some(f(&c.fx().hud.custom_sprays)), else None),
        }
    }

    pub fn with_precache<R>(
        &self,
        f: impl FnOnce(&cs_clientcore::PrecacheTables) -> R,
    ) -> Option<R> {
        match &self.kind {
            Kind::Demo { player, .. } => Some(f(player.precache())),
            _ => with_conn!(self, c => Some(f(c.precache())), else None),
        }
    }

    pub fn precache_models_summary(&self) -> String {
        match &self.kind {
            Kind::Demo { player, .. } => {
                let mut out = format!("Cached models ({}):\n", player.precache().models.len());
                for (idx, e) in &player.precache().models {
                    out.push_str(&format!("  {idx:>3}: {}\n", e.name));
                }
                out
            }
            _ => with_conn!(self, c => {
                let mut out = format!("Cached models ({}):\n", c.precache().models.len());
                for (idx, e) in &c.precache().models {
                    out.push_str(&format!("  {idx:>3}: {}\n", e.name));
                }
                out
            }, else "No active session.".to_string()),
        }
    }

    #[cfg(test)]
    fn precache_model_names(&self) -> Vec<String> {
        match &self.kind {
            Kind::Demo { player, .. } => player
                .precache()
                .models
                .values()
                .map(|e| e.name.clone())
                .collect(),
            _ => {
                with_conn!(self, c => c.precache().models.values().map(|e| e.name.clone()).collect(), else Vec::new())
            }
        }
    }

    pub fn max_clients(&self) -> u8 {
        match &self.kind {
            Kind::Demo { player, .. } => player.server_info().map_or(0, |i| i.max_clients),
            _ => with_conn!(self, c => c.server_info().map_or(0, |i| i.max_clients), else 0),
        }
    }

    /// Builds the frame: advances the client clock, runs the effects, interpolates. `None`
    /// without a session or before the client is in the game.
    #[allow(dead_code)]
    pub fn build_view(
        &mut self,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> Option<(FrameView, Option<cs_client::render::scene::ModelRegistry>)> {
        let mut out = FrameView::default();
        let reg = self.build_view_into(&mut out, view_angles, inputs)?;
        Some((out, reg))
    }

    /// Zero-alloc variant of [`Self::build_view`] that reuses `out`'s internal `Vec` buffers
    /// across frames. Returns `None` without an active session; otherwise returns
    /// `Some(updated_registry)`.
    pub fn build_view_into(
        &mut self,
        out: &mut FrameView,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> Option<Option<cs_client::render::scene::ModelRegistry>> {
        let Session { kind, view, .. } = self;
        match kind {
            Kind::None => None,
            Kind::Local { game, .. } => {
                Some(view.build_into(out, game.connection_mut(), view_angles, inputs))
            }
            Kind::Remote { conn, .. } => {
                Some(view.build_into(out, &mut **conn, view_angles, inputs))
            }
            Kind::Demo { player, fired } => {
                let events = std::mem::take(fired);
                Some(view.build_demo_into(out, player, events, view_angles, inputs))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_assets::bsp::BspMap;
    use cs_client::input::{CmdParams, Held, MoveSpeeds, build_usercmd};
    use cs_client::view::ViewInputs;
    use cs_vfs::VfsConfig;
    use std::collections::HashSet;

    /// The app's session layer plays a local game headless: sign-on, map, usercmds, frames,
    /// the scene with the bots, the HUD and the camera that follows the predicted player.
    #[test]
    fn a_local_game_plays_through_the_session_layer() {
        let Ok(vfs) = Vfs::discover(None, VfsConfig::default()) else {
            eprintln!("SKIPPED: no game directory (set CS16_GAMEDIR)");
            return;
        };
        let opts = LocalOptions {
            bots: 3,
            max_clients: 8,
            text_menus: true,
            ..LocalOptions::default()
        };
        let mut s = Session::start_local(&vfs, "de_dust2", &opts).expect("local game");
        assert!(s.in_game());
        let map = BspMap::load(&vfs, "de_dust2").expect("map");
        s.set_map("de_dust2", Some(Arc::new(WorldCollision::from_bsp(&map))));
        assert_eq!(s.server_map().as_deref(), Some("de_dust2"));
        assert_eq!(s.loaded_map(), Some("de_dust2"));

        let inputs = |now: f64| ViewInputs {
            now,
            frametime: 0.01,
            right_hand: true,
            draw_viewmodel: true,
            default_fov: 90.0,
            ..ViewInputs::default()
        };
        // The server shows the team menu as a text menu (`_vgui_menus 0` was in the userinfo
        // before the sign-on); the shell answers it with `menuselect`, as a key press does.
        let mut answered = Vec::new();
        for choice in ["2", "1"] {
            let mut text = None;
            for _ in 0..600 {
                s.advance(0.01);
                text = s
                    .with_hud(|h| h.menu.as_ref().map(|m| m.text.clone()))
                    .flatten();
                if text.is_some() {
                    break;
                }
            }
            let text = text.unwrap_or_else(|| panic!("no menu appeared before choice {choice}"));
            answered.push(text);
            s.send_stringcmd(&format!("menuselect {choice}"));
            s.with_hud_mut(|h| h.menu = None);
        }
        assert_eq!(answered.len(), 2, "the team and the class menu");
        let walk: HashSet<String> = ["forward".to_string()].into_iter().collect();
        let mut first_eye = None;
        let mut last_eye = Vec3::ZERO;
        let mut farthest = 0.0f32;
        let mut most_studio = 0;
        let mut had_viewmodel = false;
        // 15 s covers freezetime and forward movement before enemy ZBots cross de_dust2 to kill the unarmed player.
        for frame in 0..1500 {
            // Freeze time first so the bots and the round start; then walk.
            let held = Held {
                actions: Some(&walk),
                ..Held::default()
            };
            // Turning while walking keeps the player off the walls.
            let angles = Vec3::new(0.0, (frame as f32 * 0.4) % 360.0, 0.0);
            let p = CmdParams {
                msec: 10,
                ..CmdParams::default()
            };
            s.queue_cmd(build_usercmd(&held, angles, p, &MoveSpeeds::default()));
            s.advance(0.01);
            let (view, _) = s.build_view(angles, &inputs(s.now())).expect("a view");
            if frame == 100 {
                first_eye = Some(view.eye);
            }
            if let Some(e0) = first_eye {
                farthest = farthest.max((view.eye - e0).length());
            }
            last_eye = view.eye;
            most_studio = most_studio.max(view.stats.studio);
            had_viewmodel |= view.viewmodel.is_some();
            assert!(view.eye.is_finite());
        }
        let hp = s.with_hud(|h| h.health).expect("hud");
        assert!(hp > 0, "the player is alive");
        assert!(
            most_studio > 0,
            "the bots are in the scene as studio models"
        );
        // `viewmodel` of the client data names the weapon in hand. The game sets it from the
        // precache table; the shell shows it when it is there (see the report: the game
        // precaches no `v_*.mdl`, so the local server sends 0 until it does).
        let v_models = s
            .precache_model_names()
            .iter()
            .filter(|n| n.contains("/v_"))
            .count();
        eprintln!("view models precached by the server: {v_models}, shown: {had_viewmodel}");
        assert!(
            had_viewmodel || v_models == 0,
            "a precached view model was not shown"
        );
        assert!(s.local_slot().is_some());
        // The camera follows the predicted player: walking forward moved it away
        // from where it stood at frame 100 (the freeze time ends before the walk is over).
        let _ = last_eye;
        assert!(
            farthest > 100.0,
            "the camera did not follow the walking player: {farthest}"
        );
        s.close();
        assert!(!s.is_active());
    }

    #[test]
    fn loopback_demo_record_playback_seek_and_timedemo() {
        let Ok(vfs) = Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            return;
        };
        if !vfs.exists("maps/de_dust2.bsp") {
            return;
        }
        let mut s = Session::start_local(&vfs, "de_dust2", &LocalOptions::default())
            .expect("local de_dust2");
        s.start_recording("cstrike");
        assert!(s.is_recording());
        let angles = Vec3::new(0.0, 45.0, 0.0);
        for _ in 0..80 {
            s.queue_cmd(build_usercmd(
                &Default::default(),
                angles,
                Default::default(),
                &MoveSpeeds::default(),
            ));
            s.advance(0.01);
        }
        assert!(s.in_game());
        let bytes = s.stop_recording().expect("finish").expect("demo bytes");
        assert!(!s.is_recording());
        s.close();

        let parsed = cs_proto48::demo::parse_demo(&bytes).expect("valid HLDEMO v5");
        assert!(!parsed.directory.is_empty());

        let mut demo = Session::start_demo(Some(&vfs), &bytes).expect("start demo");
        assert!(demo.is_demo());
        assert!(demo.in_game());
        let demo_inputs = |now: f64| ViewInputs {
            now,
            frametime: 0.01,
            right_hand: true,
            draw_viewmodel: true,
            default_fov: 90.0,
            ..ViewInputs::default()
        };
        for _ in 0..10 {
            demo.advance(0.05);
            let _ = demo.build_view(angles, &demo_inputs(demo.now()));
        }
        let mid_t = demo.now();
        demo.demo_player_mut().unwrap().seek(mid_t * 0.5);
        assert!(demo.now() <= mid_t * 0.5 + 1e-4);
        let report = demo
            .demo_player_mut()
            .unwrap()
            .run_timedemo_all(1.0 / 100.0);
        assert!(report.frames > 0);
        demo.close();
    }

    #[test]
    fn gap_121_loopback_record_typed_in_game_plays_back_from_a_full_update() {
        let Ok(vfs) = Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            if std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1") {
                panic!("CS16_REQUIRE_RETAIL=1 but no retail install was found");
            }
            eprintln!("skipped: no retail install");
            return;
        };
        if !vfs.exists("maps/de_dust2.bsp") {
            if std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1") {
                panic!("CS16_REQUIRE_RETAIL=1 but maps/de_dust2.bsp is missing");
            }
            eprintln!("skipped: maps/de_dust2.bsp missing");
            return;
        }
        let mut s = Session::start_local(&vfs, "de_dust2", &LocalOptions::default())
            .expect("local de_dust2");
        let angles = Vec3::new(0.0, 45.0, 0.0);
        let step = |s: &mut Session| {
            s.queue_cmd(build_usercmd(
                &Default::default(),
                angles,
                Default::default(),
                &MoveSpeeds::default(),
            ));
            s.advance(0.01);
        };
        // Play on until the client is active and the sign-on is long over, then `record`.
        for _ in 0..200 {
            step(&mut s);
        }
        assert!(s.in_game(), "the loopback client is active");
        s.start_recording("cstrike");
        assert!(s.is_recording());
        for _ in 0..200 {
            step(&mut s);
        }
        let bytes = s.stop_recording().expect("finish").expect("demo bytes");
        s.close();

        let parsed = cs_proto48::demo::parse_demo(&bytes).expect("valid HLDEMO v5");
        let loading = parsed
            .directory
            .iter()
            .find(|e| e.description == "LOADING")
            .expect("a record typed in game still writes the LOADING signon section");
        assert!(loading.frames.len() > 1, "the spooled signon is in LOADING");
        let playback = parsed
            .directory
            .iter()
            .find(|e| e.description == "Playback")
            .expect("Playback section");
        assert!(matches!(
            playback.frames[0].data,
            cs_proto48::demo::DemoFrameData::DemoStart
        ));
        assert!(
            playback.frames.len() > 3,
            "frames follow the first uncompressed update"
        );

        // The demo is playable and decodes entities without any frame from before `record`.
        let mut player = cs_clientcore::DemoPlayer::from_bytes(&bytes).expect("playable");
        assert!(!player.map_name().is_empty());
        player.advance(0.5);
        let frame = player.frames().current_frame().expect("a decoded frame");
        assert!(
            !frame.entities.is_empty(),
            "the first recorded update is uncompressed, so entities decode"
        );
    }

    /// Regression test for the Windows 1 MiB default main-thread stack overflow when entering a
    /// local map in unoptimized `dev` or `--release` builds. Spawns a strict 1 MiB thread (no
    /// `RUST_MIN_STACK` override) and runs `Session::start_local` with 9 ZBots + 50 steps across
    /// `dm_rusthouse` (clean-room instant demo) and retail `de_dust2` + `cs_office`.
    #[test]
    fn session_start_local_fits_within_1mib_stack_with_9_bots() {
        const ONE_MIB: usize = 1024 * 1024;
        let require_retail = std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1");

        // 1. Always exercise clean-room `dm_rusthouse` on a strict 1 MiB thread.
        let demo_handle = std::thread::Builder::new()
            .name("session-1mib-dm_rusthouse".to_string())
            .stack_size(ONE_MIB)
            .spawn(|| {
                let pack = cs_assets::demo_pack::build_instant_demo_pack();
                let vfs = pack.to_vfs();
                let opts = LocalOptions {
                    bots: 9,
                    max_clients: 16,
                    text_menus: true,
                    ..LocalOptions::default()
                };
                let mut s = Session::start_local(&vfs, cs_assets::demo_pack::DEMO_MAP_NAME, &opts)
                    .expect("Session::start_local(dm_rusthouse) on 1 MiB stack");
                assert!(s.in_game(), "dm_rusthouse should reach InGame");
                for _ in 0..50 {
                    s.advance(FRAME_SECS);
                }
                assert!(s.in_game(), "dm_rusthouse still InGame after 50 steps");
                s.close();
            })
            .expect("spawn 1 MiB thread for dm_rusthouse");
        demo_handle
            .join()
            .expect("1 MiB dm_rusthouse thread must not panic or overflow stack");

        // 2. Exercise retail `de_dust2` and `cs_office` when Steam Half-Life is present
        //    (mandatory when `CS16_REQUIRE_RETAIL=1`).
        let vfs = match Vfs::discover(None, VfsConfig::default()) {
            Ok(v) => v,
            Err(err) => {
                assert!(
                    !require_retail,
                    "CS16_REQUIRE_RETAIL=1 but no retail install was found: {err}"
                );
                eprintln!("SKIPPED retail 1 MiB stack check: {err}");
                return;
            }
        };

        for map_name in ["de_dust2", "cs_office"] {
            let map_path = format!("maps/{map_name}.bsp");
            if !vfs.exists(&map_path) {
                assert!(
                    !require_retail,
                    "CS16_REQUIRE_RETAIL=1 but {map_path} is missing"
                );
                eprintln!("SKIPPED retail 1 MiB stack check: {map_path} missing");
                continue;
            }
            let thread_vfs = vfs.clone();
            let map_owned = map_name.to_string();
            let handle = std::thread::Builder::new()
                .name(format!("session-1mib-{map_name}"))
                .stack_size(ONE_MIB)
                .spawn(move || {
                    let opts = LocalOptions {
                        bots: 9,
                        max_clients: 16,
                        text_menus: true,
                        ..LocalOptions::default()
                    };
                    let mut s = Session::start_local(&thread_vfs, &map_owned, &opts)
                        .unwrap_or_else(|e| {
                            panic!("Session::start_local({map_owned}) on 1 MiB stack failed: {e}")
                        });
                    assert!(s.in_game(), "{map_owned} should reach InGame");
                    for _ in 0..50 {
                        s.advance(FRAME_SECS);
                    }
                    assert!(s.in_game(), "{map_owned} still InGame after 50 steps");
                    s.close();
                })
                .expect("spawn 1 MiB thread");
            handle
                .join()
                .unwrap_or_else(|_| panic!("1 MiB {map_name} thread panicked"));
        }
    }
}
