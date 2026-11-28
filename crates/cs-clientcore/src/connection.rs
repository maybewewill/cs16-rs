//! The client's connection to a server: the connectionless handshake, the netchan, the sign-on
//! sequence and the commands the client sends.
//!
//! The state machine is `cs-probe`'s `ProbeClient` (it reaches `InGame` on stock HLDS build
//! 10210 and on `cs-engine`), moved here and extended with what a real client does and the
//! probe skipped: resource tables, file consistency, downloads, stufftext execution with
//! Xash's filter, cvar-driven userinfo and rates, `svc_sendcvarvalue` answers. The sequence is
//! checked against Xash3D FWGS `engine/client/cl_main.c` and `cl_parse.c` (read 2026-11-23):
//!
//! ```text
//! getchallenge -> challenge -> connect -> connection
//!   -> "new" -> svc_serverinfo -> "sendres" -> svc_resourcerequest (clc_resourcelist)
//!   -> svc_resourcelist -> [dlfile ..., clc_fileconsistency] -> "spawn <count> <crc>"
//!   -> svc_signonnum 1 -> "sendents" -> first svc_packetentities (InGame)
//! ```
//!
//! The core never reads a clock: the caller passes `now` to [`Connection::pump`].

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use cs_proto48::CONNECTIONLESS_HEADER;
use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::crypto::{com_munge2, md5_digest, md5_digest_hex};
use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState, GoldSrcUserCmd, GoldSrcWeaponData};
use cs_proto48::handshake::{
    OobPacket, default_cs16_protinfo, default_cs16_userinfo, encode_connect_48,
    encode_getchallenge, lan_steam_auth_ticket, parse_oob_packet,
};
use cs_proto48::info::InfoString;
use cs_proto48::messages::{
    MoveVarsMsg, PacketEntitiesMsg, ResourceEntry, ServerInfoMsg, SvcMessage, SvcParseContext,
    WeaponRecords, clc, clc_move_body_len, entity_schema_name, parse_svc_stream_partial,
    write_clc_cvarvalue2, write_clc_delta, write_clc_fileconsistency, write_clc_move,
    write_clc_resourcelist, write_clc_stringcmd, write_clc_voicedata,
};
use cs_proto48::netchan::{FRAGMENT_C2S_SIZE, NetChan, SplitPacketAssembler};
use cs_transport::{PacketTransport, PeerAddr};

use crate::commands::{CommandRegistry, ConsoleCommand, split_lines, stufftext_allowed, tokenize};

/// How deep alias bodies may call aliases before the buffer refuses (loop guard).
const MAX_ALIAS_DEPTH: u8 = 32;
use crate::cvars::{
    CVAR_PRIVILEGED, CVAR_PROTECTED, CVAR_SERVER_ONLY, CVAR_USERINFO, ClientCvars,
    RETAIL_BUILD_NUMBER,
};
use crate::demo::{DemoRecorder, SignonSpool};
use crate::events::{EventFx, FiredEvent, FxEnv, fev};
use crate::frames::{ClientFrames, FrameOutcome};
use crate::hud::ClientEffects;
use crate::net_graph::NetGraphTelemetry;
use crate::precache::PrecacheTables;
use crate::predict::{self, PredictInputs, Predictor};
use crate::resources::{
    AllFilesPresent, HttpFetcher, ResourceFiles, ResourceManager, parse_file_stream,
    parse_md5_filename,
};
use crate::tempents::{FxWorld, NoWorld};
use crate::weapons_predict::PredictedViewAnim;
use cs_proto48::demo::{DemoMoveVars, DemoNetMsgInfo, DemoUserCmd};
use cs_proto48::usermsg::CsUserMsg;

/// Reliable bytes the connection lets pile up unacknowledged before it gives the server up:
/// stuffed commands forwarded to a server that does not answer, mostly.
pub const MAX_RELIABLE_BACKLOG: usize = 64 * 1024;
/// Console commands waiting for the shell before the connection gives up on it.
pub const MAX_SHELL_COMMANDS: usize = 1024;
/// Opcodes [`Connection::opcode_log`] keeps at least (it drops the oldest half past twice this).
pub const OPCODE_LOG_CAPACITY: usize = 65536;
/// Seconds a sign-on may go without the server taking a step (server info, resource list,
/// sign-on number, a file) before the client leaves; any datagram counts while a download
/// is pending.
pub const SIGNON_TIMEOUT: f64 = 30.0;
/// Seconds the downloads of one sign-on may take in all, however many bytes keep coming.
pub const DOWNLOAD_TIMEOUT: f64 = 300.0;
/// A connectionless handshake packet is resent when no answer arrived within this time.
const HANDSHAKE_RESEND: f64 = 1.0;
/// Previously sent commands repeated in every `clc_move` as backups.
const MAX_BACKUP_CMDS: usize = 2;

/// Reason shown when the server rejects the `sv_password` (retail client prints this line).
pub const BAD_PASSWORD_REJECT_REASON: &str = "Invalid server password.";
/// Queued commands sent as new commands in one packet; the rest wait for the next packet, so
/// the `clc_move` body stays far below its one-byte length limit.
const MAX_NEW_CMDS: usize = 16;
/// `cl_cmdrate` bounds (`CL_WritePacket`).
pub const MIN_CMDRATE: f32 = 10.0;
pub const MAX_CMDRATE: f32 = 100.0;
/// Reason given when the server demands file consistency checks and the policy refuses them.
pub const CONSISTENCY_REASON: &str = "consistency required: set mp_consistency 0";
/// Messages [`Connection::messages`] keeps.
pub const MESSAGE_LOG_CAPACITY: usize = 1024;
/// Console lines [`Connection::console_log`] keeps.
pub const CONSOLE_LOG_CAPACITY: usize = 256;
/// Draining console buffer capacity ([`Connection::take_console_lines`]).
const PENDING_CONSOLE_CAPACITY: usize = 1024;
/// Reason given when `svc_resourcelist` arrives before `svc_serverinfo`.
pub const NO_SERVERINFO_REASON: &str = "resourcelist before serverinfo";

/// A view-angle change forced by the server (`svc_setangle` / `svc_addangle`) for the shell camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ViewAngleUpdate {
    Set(glam::Vec3),
    AddYaw(f32),
}

/// Identity and settings a connection starts with.
#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    pub name: String,
    pub steam_id: u64,
    pub cdkey_md5_hex: String,
    pub cvars: ClientCvars,
    pub consistency: ConsistencyPolicy,
    /// Send the server a stuffed command the client does not know (`Cmd_ForwardToServer`), as
    /// the original client does: a server that stuffs `kill` makes the player kill itself. A
    /// tool that only observes (the probe) turns it off.
    pub forward_stufftext: bool,
}

impl ConnectionConfig {
    pub fn new(name: &str, steam_id: u64, cdkey_md5_hex: &str) -> Self {
        Self {
            name: name.to_string(),
            steam_id,
            cdkey_md5_hex: cdkey_md5_hex.to_string(),
            cvars: ClientCvars::new(),
            consistency: ConsistencyPolicy::Answer,
            forward_stufftext: true,
        }
    }
}

/// What to do when the server asks for file consistency checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsistencyPolicy {
    /// Answer with `clc_fileconsistency`, as the original does.
    Answer,
    /// Leave the server ("consistency required"): for a client with no game files to hash.
    Refuse,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ConnState {
    Idle,
    AwaitChallenge,
    AwaitConnection,
    Signon,
    InGame,
    Rejected(String),
    /// The server answered `L<address>`: connect to `address` instead.
    Redirect(String),
    Disconnected(String),
}

impl ConnState {
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            ConnState::Rejected(_) | ConnState::Redirect(_) | ConnState::Disconnected(_)
        )
    }
}

#[derive(Default, Debug, Clone, Copy)]
pub struct ConnStats {
    pub datagrams_in: u64,
    pub bytes_in: u64,
    pub largest_datagram: usize,
    pub full_updates: u64,
    pub delta_updates: u64,
    /// Entity updates received during the last second of the caller's clock.
    pub frames_in_last_second: u32,
    /// Size in bytes of the most recent datagram received from the server.
    pub last_datagram: usize,
    /// Datagrams from the server that could not be parsed (or were not understood).
    pub parse_errors: u64,
}

/// Records every datagram of a connection (the probe's capture files).
pub trait DatagramTap: Send {
    /// `sent` is `true` for a datagram going to the server. An error ends the recording.
    fn record(&mut self, sent: bool, time: f64, data: &[u8]) -> std::io::Result<()>;
}

/// Client connection over any [`PacketTransport`].
pub struct Connection<T: PacketTransport> {
    transport: T,
    server: PeerAddr,
    cfg: ConnectionConfig,
    cvars: ClientCvars,
    commands: CommandRegistry,
    userinfo: InfoString,
    state: ConnState,
    signon_num: u8,
    chan: Option<NetChan>,
    /// `connect` ran at least once (`cls.servername` is set: `retry` has somewhere to go).
    has_connected: bool,
    ctx: SvcParseContext,
    splits: SplitPacketAssembler,
    challenge: u32,
    /// When the current connectionless handshake packet was last sent; `None` sends it on the
    /// next pump.
    handshake_sent_at: Option<f64>,
    /// Earliest time the next netchan packet may go out.
    next_send_at: f64,
    server_info: Option<ServerInfoMsg>,
    entities: BTreeMap<u16, GoldSrcEntityState>,
    /// Task 4 hook: frame ring, entity store and interpolation (`frames.rs`).
    frames: ClientFrames,
    /// The movement prediction of the local player (`predict.rs`).
    predict: Predictor,
    client_data: Option<GoldSrcClientData>,
    /// The `weapon_data_t` list of the last `svc_clientdata` received.
    weapon_records: WeaponRecords,
    userinfos: BTreeMap<u8, String>,
    movevars: Option<MoveVarsMsg>,
    opcode_log: Vec<u8>,
    /// The last [`MESSAGE_LOG_CAPACITY`] messages received, without the per-update ones.
    messages: VecDeque<SvcMessage>,
    stats: ConnStats,
    /// Arrival times of entity updates within the last second.
    frame_times: VecDeque<f64>,
    cmd_queue: VecDeque<GoldSrcUserCmd>,
    /// Last sent commands, newest first, repeated as backups.
    sent_cmds: VecDeque<GoldSrcUserCmd>,
    /// Queued outgoing voice payloads (`clc_voicedata`) written into unreliable datagrams.
    pending_voice: VecDeque<Vec<u8>>,
    /// Most recent command taken from the queue; repeated with `msec = 0` when the queue is empty.
    last_cmd: GoldSrcUserCmd,
    /// Low byte of the netchan sequence of the last entity update.
    last_entity_seq: Option<u8>,
    files: Box<dyn ResourceFiles>,
    resources: ResourceManager,
    precache: PrecacheTables,
    /// Events, temp entities, sounds and the HUD state the svc stream builds (task 6).
    fx: ClientEffects,
    /// What temp entities and events see of the world and the local weapon; the shell sets it.
    fx_local: FxLocal,
    fx_world: Box<dyn FxWorld>,
    /// The resource list arrived and a download or the `spawn` still waits.
    awaiting_resources: bool,
    console: VecDeque<String>,
    pending_console: VecDeque<String>,
    shell_commands: VecDeque<ConsoleCommand>,
    /// Allowed `(cvar, value)` assignments executed from unprivileged `svc_stufftext`, drained by
    /// the host shell (`cs-client` / `cs-web`) into `CVarRegistry::set_from_stufftext`.
    stuffed_cvars: Vec<(String, String)>,
    /// The user's aliases (`Cmd_Alias_f` table), lower-case name to body, mirrored by the shell
    /// with [`set_aliases`](Connection::set_aliases). Aliases run before commands and cvars.
    aliases: BTreeMap<String, String>,
    /// The command buffer (`Cbuf`): `(line, privileged, alias depth)`.
    cbuf: VecDeque<(String, bool, u8)>,
    /// `wait` was executed: the rest of the buffer runs on the next frame.
    cbuf_wait: bool,
    view_angle_updates: Vec<ViewAngleUpdate>,
    /// Active `svc_setview` entity override (`Some(ent)` for security cameras / `trigger_camera`,
    /// `None` when viewing the local player).
    view_entity: Option<u16>,
    /// When the sign-on last advanced; `None` until the next pump stamps it.
    signon_progress: Option<f64>,
    /// When the downloads of this sign-on started waiting; `None` when none wait.
    download_started: Option<f64>,
    /// Bytes the netchan had buffered of unfinished fragment streams at the last packet.
    buffered_fragments: usize,
    full_server_info: String,
    tap: Option<Box<dyn DatagramTap>>,
    tap_error: Option<std::io::Error>,
    forced_delta_seq: Option<u8>,
    /// Test hook: `clc_delta` is left out of outgoing packets.
    delta_suppressed: bool,
    /// Test hook: the reliable acknowledgement bit outgoing packets carry instead of the
    /// channel's own.
    withheld_reliable_ack: Option<u32>,
    /// Outgoing `clc_move` messages still to be sent with a corrupted checksum (test hook).
    corrupt_moves: u32,
    /// Test hook: no `clc_move` in outgoing packets, not even the `msec` 0 placeholder.
    moves_suppressed: bool,
    recorder: Option<DemoRecorder>,
    /// The current connection's signon messages, kept for a `record` typed in game.
    signon_spool: SignonSpool,
    /// Time of the last inbound packet (the demo clock `record` starts from).
    demo_clock: f64,
    /// `record` typed in game: the next uncompressed entity update is answered with
    /// `fullupdate` so the server resends the HUD state into the demo.
    record_fullupdate_pending: bool,
    http_fetcher: Option<Box<dyn HttpFetcher>>,
    custom_spray: Option<(Vec<u8>, [u8; 16])>,
    requested_sprays: BTreeSet<[u8; 16]>,
    net_graph: NetGraphTelemetry,
}

impl<T: PacketTransport> Connection<T> {
    pub fn new(transport: T, server: PeerAddr, mut cfg: ConnectionConfig) -> Self {
        cfg.cvars.set("name", &cfg.name.clone());
        let cvars = cfg.cvars.clone();
        let mut conn = Self {
            transport,
            server,
            cfg,
            cvars,
            commands: CommandRegistry::new(),
            aliases: BTreeMap::new(),
            cbuf: VecDeque::new(),
            cbuf_wait: false,
            userinfo: InfoString::new(),
            state: ConnState::Idle,
            signon_num: 0,
            chan: None,
            has_connected: false,
            ctx: SvcParseContext::new(),
            splits: SplitPacketAssembler::default(),
            challenge: 0,
            handshake_sent_at: None,
            next_send_at: f64::NEG_INFINITY,
            server_info: None,
            entities: BTreeMap::new(),
            frames: ClientFrames::new(),
            predict: Predictor::new(),
            client_data: None,
            weapon_records: WeaponRecords::new(),
            userinfos: BTreeMap::new(),
            movevars: None,
            opcode_log: Vec::new(),
            messages: VecDeque::new(),
            stats: ConnStats::default(),
            frame_times: VecDeque::new(),
            cmd_queue: VecDeque::new(),
            sent_cmds: VecDeque::new(),
            pending_voice: VecDeque::new(),
            last_cmd: GoldSrcUserCmd::default(),
            last_entity_seq: None,
            files: Box::new(AllFilesPresent),
            resources: ResourceManager::default(),
            precache: PrecacheTables::default(),
            fx: ClientEffects::default(),
            fx_local: FxLocal::default(),
            fx_world: Box::new(NoWorld),
            awaiting_resources: false,
            console: VecDeque::new(),
            pending_console: VecDeque::new(),
            shell_commands: VecDeque::new(),
            stuffed_cvars: Vec::new(),
            view_angle_updates: Vec::new(),
            view_entity: None,
            signon_progress: None,
            download_started: None,
            buffered_fragments: 0,
            full_server_info: String::new(),
            tap: None,
            tap_error: None,
            forced_delta_seq: None,
            delta_suppressed: false,
            withheld_reliable_ack: None,
            corrupt_moves: 0,
            moves_suppressed: false,
            recorder: None,
            signon_spool: SignonSpool::default(),
            demo_clock: 0.0,
            record_fullupdate_pending: false,
            http_fetcher: None,
            custom_spray: None,
            requested_sprays: BTreeSet::new(),
            net_graph: NetGraphTelemetry::new(),
        };
        conn.userinfo = conn.base_userinfo();
        conn
    }

    /// The `connect` userinfo: the CS 1.6 defaults, then every userinfo cvar.
    fn base_userinfo(&self) -> InfoString {
        let mut userinfo = default_cs16_userinfo(&self.cfg.name);
        for (key, value) in self.cvars.userinfo_pairs() {
            userinfo.set(key, value);
        }
        userinfo
    }

    /// Sets up a connectionless `getchallenge` on the next [`pump`](Self::pump). Like the
    /// engine's `connect` (`CL_Disconnect` first) it drops whatever an earlier session left
    /// behind: the netchannel, the other players' userinfos and the map state.
    pub fn connect(&mut self) {
        self.has_connected = true;
        self.chan = None;
        self.splits = SplitPacketAssembler::default();
        self.userinfos.clear();
        self.forget_map();
        self.challenge = 0;
        self.next_send_at = f64::NEG_INFINITY;
        self.state = ConnState::AwaitChallenge;
        self.handshake_sent_at = None;
    }

    /// hw.dll `CL_Retry_f` (`0x101a5100`): `retry` runs `connect <server>` again, or says
    /// there is nothing to retry.
    fn retry(&mut self) {
        if !self.has_connected {
            self.print("Can't retry, no previous connection");
            return;
        }
        self.print(format!("Commencing connection retry to {}", self.server));
        self.connect();
    }

    /// Receives everything waiting, advances the state, then sends: a connectionless handshake
    /// packet when one is due, or one netchan packet when `now` is past the `cl_cmdrate`
    /// interval since the previous one.
    pub fn pump(&mut self, now: f64) {
        // `Cbuf_Execute` of the new frame: a `wait` of the last one ends here.
        self.cbuf_wait = false;
        self.run_cbuf();
        // The clock the prediction stamps new commands with.
        self.predict.set_now(now);
        while let Some((from, data)) = self.transport.recv() {
            if from != self.server {
                continue;
            }
            self.record(false, now, &data);
            self.stats.datagrams_in += 1;
            self.stats.bytes_in += data.len() as u64;
            self.stats.largest_datagram = self.stats.largest_datagram.max(data.len());
            self.stats.last_datagram = data.len();
            self.handle_datagram(&data, now);
        }

        while self.frame_times.front().is_some_and(|&t| t <= now - 1.0) {
            self.frame_times.pop_front();
        }
        self.stats.frames_in_last_second = self.frame_times.len() as u32;
        self.net_graph.prune_windows(now);
        self.poll_http_downloads(now);

        match self.state {
            ConnState::AwaitChallenge | ConnState::AwaitConnection => {
                if self
                    .handshake_sent_at
                    .is_none_or(|t| now - t >= HANDSHAKE_RESEND)
                {
                    let packet = if self.state == ConnState::AwaitChallenge {
                        encode_getchallenge(true)
                    } else {
                        encode_connect_48(
                            self.challenge,
                            &default_cs16_protinfo(&self.cfg.cdkey_md5_hex),
                            &self.userinfo,
                            &lan_steam_auth_ticket(self.cfg.steam_id),
                        )
                    };
                    self.send(&packet, now);
                    self.handshake_sent_at = Some(now);
                }
            }
            ConnState::Signon | ConnState::InGame => {
                if self.state == ConnState::Signon {
                    if self
                        .download_started
                        .is_some_and(|t| self.awaiting_resources && now - t > DOWNLOAD_TIMEOUT)
                    {
                        self.disconnect_with(format!(
                            "downloads did not finish within {DOWNLOAD_TIMEOUT} seconds"
                        ));
                        return;
                    }
                    let since = *self.signon_progress.get_or_insert(now);
                    if now - since > SIGNON_TIMEOUT {
                        self.disconnect_with(format!(
                            "signon timed out after {SIGNON_TIMEOUT} seconds without progress"
                        ));
                        return;
                    }
                }
                if now >= self.next_send_at {
                    self.send_netchan_packet(now);
                    self.next_send_at = now + self.command_interval();
                }
            }
            ConnState::Idle
            | ConnState::Rejected(_)
            | ConnState::Redirect(_)
            | ConnState::Disconnected(_) => {}
        }
        // Replay the commands the server has not answered.
        self.run_prediction(now);
    }

    /// `cl.paused`: the server told this client (`svc_setpause`) that the game is paused.
    pub fn server_paused(&self) -> bool {
        self.frames.paused
    }

    /// `CL_PredictMovement`, once per pump, after the packets were read and the commands sent.
    fn run_prediction(&mut self, now: f64) {
        if self.state != ConnState::InGame {
            return;
        }
        let Some(chan) = self.chan.as_ref() else {
            return;
        };
        let (ack, outgoing) = (chan.incoming_acknowledged, chan.outgoing_sequence);
        self.predict.apply_cvars(&self.cvars);
        self.predict.set_paused(self.frames.paused);
        let poses = predict::player_poses(&mut self.frames);
        let movevars = self
            .movevars
            .as_ref()
            .map(predict::movevars_from_msg)
            .unwrap_or_default();
        let frames = &self.frames;
        let inputs = PredictInputs {
            now,
            incoming_acknowledged: ack,
            outgoing_sequence: outgoing,
            frame: if frames.valid_sequence != 0 {
                frames.current_frame()
            } else {
                None
            },
            playernum: frames.entities.playernum,
            max_clients: frames.entities.max_clients,
            precache: &self.precache,
            movevars,
            max_velocity: frames.entities.max_velocity,
            poses: &poses,
            entities: Some(&frames.entities),
            remote_is_local: frames.settings.remote_is_local,
            intermission: false,
        };
        self.predict.update(&inputs);
        if self.predict.cl_lw && self.predict.prediction().predicted {
            self.fx_local.weapon_state = self.predict.predicted_weapon_state();
            self.fx_local.holding_shield = self.predict.predicted_holding_shield();
        }
        let local_ent = self
            .server_info
            .as_ref()
            .map_or(0, |i| i32::from(i.player_slot) + 1);
        for mut ev in self.predict.take_weapon_events() {
            if let Some(idx) = self.precache.event_index(ev.event_name) {
                if ev.args.entindex == 0 {
                    ev.args.entindex = local_ent;
                }
                self.fx.events.push_local(idx, ev.args);
            }
        }
    }

    /// Seconds between two netchan packets: `1 / cl_cmdrate`, with the cvar clamped to 10..100
    /// and written back as `CL_WritePacket` does (Xash `cl_main.c`, read 2026-11-23).
    fn command_interval(&mut self) -> f64 {
        let rate = self.cvars.float("cl_cmdrate");
        if rate < MIN_CMDRATE {
            self.cvars.set("cl_cmdrate", "10");
        } else if rate > MAX_CMDRATE {
            self.cvars.set("cl_cmdrate", "100");
        }
        1.0 / f64::from(self.cvars.float("cl_cmdrate"))
    }

    /// Sets a userinfo key sent in the `connect` packet in place of the default (call before
    /// [`connect`](Self::connect)), e.g. `_vgui_menus` `0` for a client that wants text menus.
    pub fn set_userinfo(&mut self, key: &str, value: &str) {
        self.userinfo.set(key, value);
    }

    /// Updates a userinfo key (`_ah`, `_pw`, `_vgui_menus`, `name`, ...) locally and, if already
    /// connected and the value actually changed, notifies the server once with
    /// `setinfo "<key>" "<value>"` (`Setinfo_f`). Idempotent when called again with the same value
    /// so `execute_local("setinfo ...")` + `take_dirty_userinfo()` never double-send.
    pub fn set_userinfo_live(&mut self, key: &str, value: &str) {
        if key.is_empty()
            || key.starts_with('*')
            || key.contains(['\\', '"'])
            || value.contains(['\\', '"'])
        {
            return;
        }
        if let Some(var) = self.cvars.find(key)
            && var.flags & CVAR_USERINFO != 0
        {
            let name = var.name.clone();
            self.set_cvar(&name, value);
            return;
        }
        let current = self.userinfo.get(key).unwrap_or("");
        if current == value {
            return;
        }
        if value.is_empty() {
            self.userinfo.remove(key);
        } else {
            self.userinfo.set(key, value);
        }
        if self.chan.is_some() {
            self.send_stringcmd(&format!("setinfo \"{key}\" \"{value}\"\n"));
        }
    }

    pub fn queue_cmd(&mut self, cmd: GoldSrcUserCmd) {
        // The prediction runs the command before it is sent.
        self.predict.push_cmd(cmd.clone());
        if self.cmd_queue.len() >= crate::predict::MAX_PENDING_CMDS {
            self.cmd_queue.pop_front();
        }
        self.cmd_queue.push_back(cmd);
    }

    /// Queues a reliable string command. Ignored before the server accepted the connection
    /// (there is no channel to carry it yet).
    pub fn send_stringcmd(&mut self, cmd: &str) {
        let mut w = MsgWriter::new();
        write_clc_stringcmd(&mut w, cmd);
        self.queue_reliable(&w.into_bytes());
    }

    /// Queues an encoded `clc_voicedata` frame to be sent in the next unreliable datagram.
    pub fn send_voice_data(&mut self, data: &[u8]) {
        if self.chan.is_none() || data.is_empty() || data.len() > 4096 {
            return;
        }
        if self.pending_voice.len() >= 16 {
            self.pending_voice.pop_front();
        }
        self.pending_voice.push_back(data.to_vec());
    }

    fn queue_reliable(&mut self, bytes: &[u8]) {
        let Some(chan) = self.chan.as_mut() else {
            return;
        };
        if chan.pending_reliable_bytes() + bytes.len() > MAX_RELIABLE_BACKLOG {
            self.disconnect_with("reliable message queue overflow".to_string());
            return;
        }
        chan.write_reliable(bytes);
    }

    /// Ends the connection with `reason` unless it already ended.
    fn disconnect_with(&mut self, reason: String) {
        if !self.state.is_terminal() {
            self.state = ConnState::Disconnected(reason);
        }
    }

    // ---- cvars and console -------------------------------------------------------------

    pub fn cvars(&self) -> &ClientCvars {
        &self.cvars
    }

    /// Sets a cvar as the local user (`Cvar_DirectSet`). A change to a userinfo cvar updates the
    /// userinfo and, once connected, tells the server with `setinfo "<key>" "<value>"`
    /// (`CL_UpdateInfo`).
    pub fn set_cvar(&mut self, name: &str, value: &str) {
        if self.cvars.set(name, value).is_none() {
            return;
        }
        // Keep `cl_allow_download`/`cl_allowdownload` and `cl_allow_upload`/`cl_allowupload` mirrored.
        if name.eq_ignore_ascii_case("cl_allow_download") {
            let _ = self.cvars.set("cl_allowdownload", value);
        } else if name.eq_ignore_ascii_case("cl_allowdownload") {
            let _ = self.cvars.set("cl_allow_download", value);
        } else if name.eq_ignore_ascii_case("cl_allow_upload") {
            let _ = self.cvars.set("cl_allowupload", value);
        } else if name.eq_ignore_ascii_case("cl_allowupload") {
            let _ = self.cvars.set("cl_allow_upload", value);
        }
        // Task 4 hook: ex_interp / cl_nointerp / cl_updaterate may have changed.
        self.frames.apply_cvars(&self.cvars);
        let Some(var) = self.cvars.find(name) else {
            return;
        };
        if var.flags & CVAR_USERINFO != 0 {
            let key = var.name.clone();
            self.userinfo.set(key.as_str(), value);
            if self.chan.is_some() {
                self.send_stringcmd(&format!("setinfo \"{key}\" \"{value}\"\n"));
            }
        }
    }

    /// `CL_FullUpdate_f`: resets delta sequence so the next outgoing packet requests an
    /// uncompressed snapshot, and notifies the server with `fullupdate`.
    pub fn request_full_update(&mut self) {
        self.last_entity_seq = None;
        self.forced_delta_seq = None;
        self.frames.reset();
        if self.chan.is_some() {
            self.send_stringcmd("fullupdate");
        }
    }

    /// Clears the delta frame cache (`delta_clear`).
    pub fn delta_clear(&mut self) {
        self.last_entity_seq = None;
        self.forced_delta_seq = None;
        self.frames.reset();
    }

    /// Formats delta compression statistics (`delta_stats`).
    pub fn delta_stats_summary(&self) -> String {
        format!(
            "delta_stats: full_updates={} delta_updates={} last_dgram={}B valid_seq={}",
            self.stats.full_updates,
            self.stats.delta_updates,
            self.stats.last_datagram,
            self.frames.valid_sequence,
        )
    }

    pub fn userinfo(&self) -> &InfoString {
        &self.userinfo
    }

    pub fn commands(&self) -> &CommandRegistry {
        &self.commands
    }

    /// Registers a command the shell handles; it runs as [`ConsoleCommand`] in
    /// [`take_shell_commands`](Self::take_shell_commands).
    pub fn register_command(&mut self, name: &str, flags: u32) {
        self.commands.register(name, flags);
    }

    /// Replaces the alias table (`alias name body`) the command buffer resolves names against.
    /// Bodies are command text (`"echo hi\n"`); names are case-insensitive.
    pub fn set_aliases<'a>(&mut self, aliases: impl IntoIterator<Item = (&'a str, &'a str)>) {
        self.aliases = aliases
            .into_iter()
            .map(|(n, b)| (n.to_ascii_lowercase(), b.to_string()))
            .collect();
    }

    /// Runs a console line typed by the local user: no filtering.
    pub fn execute_local(&mut self, line: &str) {
        for line in split_lines(line) {
            self.cbuf.push_back((line, true, 0));
        }
        self.run_cbuf();
    }

    /// Commands the connection does not run itself, in arrival order.
    pub fn take_shell_commands(&mut self) -> Vec<ConsoleCommand> {
        self.shell_commands.drain(..).collect()
    }

    /// Drains allowed `(cvar, value)` assignments originating from `svc_stufftext` so the host
    /// shell can mirror them into `CVarRegistry::set_from_stufftext`.
    pub fn take_stuffed_cvars(&mut self) -> Vec<(String, String)> {
        std::mem::take(&mut self.stuffed_cvars)
    }

    /// The console output (`Con_Printf`) of the connection: server prints, `echo`, refusals.
    pub fn console_log(&self) -> &VecDeque<String> {
        &self.console
    }

    /// Drains new console lines since the last call without losing prints once `console_log`
    /// reaches capacity.
    pub fn take_console_lines(&mut self) -> Vec<String> {
        self.pending_console.drain(..).collect()
    }

    /// Server-forced view angle updates (`svc_setangle`, `svc_addangle`) since the last call.
    pub fn take_view_angle_updates(&mut self) -> Vec<ViewAngleUpdate> {
        std::mem::take(&mut self.view_angle_updates)
    }

    fn print(&mut self, line: impl Into<String>) {
        let text = line.into();
        if self.console.len() >= CONSOLE_LOG_CAPACITY {
            self.console.pop_front();
        }
        self.console.push_back(text.clone());
        if self.pending_console.len() >= PENDING_CONSOLE_CAPACITY {
            self.pending_console.pop_front();
        }
        self.pending_console.push_back(text);
    }

    /// `svc_stufftext` (`sub_101AA3E0`): `allow_autoaim` / `allow_shaders` set their cvar, any
    /// other text must pass [`stufftext_allowed`] or is refused with `Server tried to send
    /// invalid command`; allowed text joins the command buffer unprivileged and runs straight
    /// away (up to a `wait`).
    fn stufftext(&mut self, text: &str) {
        if self.cvars.float("cl_trace_stufftext") > 0.0 {
            self.print(format!("Stufftext: {}", text.trim_end_matches('\n')));
        }
        if let Some(first) = split_lines(text).first().and_then(|l| tokenize(l))
            && (first.name.eq_ignore_ascii_case("allow_autoaim")
                || first.name.eq_ignore_ascii_case("allow_shaders"))
        {
            if let Some(arg) = first.args.first() {
                let value = if arg.starts_with('0') { "0" } else { "1" };
                let name = first.name.to_ascii_lowercase();
                self.cvars.register(&name, value, 0);
            }
            return;
        }
        let filter = self.cvars.float("cl_filterstuffcmd");
        if !stufftext_allowed(text, filter) {
            self.print(format!("Server tried to send invalid command:\"{text}\""));
            return;
        }
        for line in split_lines(text) {
            self.cbuf.push_back((line, false, 0));
        }
        self.run_cbuf();
    }

    /// `Cbuf_Execute`: runs the buffered lines until it is empty or a `wait` defers the rest.
    fn run_cbuf(&mut self) {
        while !self.cbuf_wait {
            let Some((line, privileged, depth)) = self.cbuf.pop_front() else {
                break;
            };
            self.execute_line(&line, privileged, depth);
        }
    }

    /// `Cmd_ExecuteString` (retail `hw.dll:0x101b5f54..0x101b5fc6`): command (`cmd_functions`,
    /// including `wait`), then alias (`cmd_alias`), then cvar (`Cvar_Command`), then the server.
    fn execute_line(&mut self, line: &str, privileged: bool, depth: u8) {
        let Some(cmd) = tokenize(line) else {
            return;
        };
        let filter = self.cvars.float("cl_filterstuffcmd") > 0.0;
        if cmd.name.eq_ignore_ascii_case("wait") {
            self.cbuf_wait = true;
            return;
        }
        if self.commands.flags(&cmd.name).is_some() {
            if privileged || self.commands.stufftext_may_run(&cmd.name, filter) {
                self.run_command(cmd);
            } else {
                self.print(format!("Could not execute privileged command {}", cmd.name));
            }
            return;
        }
        if let Some(body) = self.aliases.get(&cmd.name.to_ascii_lowercase()).cloned() {
            // `Cbuf_InsertText`: the body runs before whatever followed the alias. The depth
            // cap only stops an alias that expands to itself from growing the buffer forever.
            if depth >= MAX_ALIAS_DEPTH {
                self.print(format!("Alias \"{}\" nests too deeply", cmd.name));
                return;
            }
            for l in split_lines(&body).into_iter().rev() {
                self.cbuf.push_front((l, privileged, depth + 1));
            }
            return;
        }
        if let Some(cvar) = self.cvars.find(&cmd.name).cloned() {
            if cmd.args.is_empty() {
                self.print(format!("\"{}\" is \"{}\"", cvar.name, cvar.value));
            } else if privileged || self.cvars.stufftext_may_set(&cvar) {
                self.set_cvar(&cvar.name, &cmd.args[0]);
                if !privileged && self.stuffed_cvars.len() < MAX_SHELL_COMMANDS {
                    self.stuffed_cvars.push((cvar.name, cmd.args[0].clone()));
                }
            } else {
                self.print(format!("{} is a privileged variable", cvar.name));
            }
            return;
        }
        // Engine/client CVars outside `ClientCvars` (e.g. `gl_*`, `m_*`, `r_*`, `hud_*` when
        // expanded from an alias): refuse privileged/filtered assignments instead of forwarding.
        if !privileged
            && !cmd.args.is_empty()
            && crate::cvars::is_engine_cvar_privileged_for_stufftext(&cmd.name, filter)
        {
            self.print(format!(
                "{} is a privileged variable",
                cmd.name.to_ascii_lowercase()
            ));
            return;
        }
        // `Cmd_ForwardToServer`: the game DLL parses what the engine does not know.
        if self.chan.is_some()
            && !self.state.is_terminal()
            && (privileged || self.cfg.forward_stufftext)
        {
            self.send_stringcmd(&cmd.forward_text());
        } else {
            self.print(format!("Unknown command \"{}\"", cmd.name));
        }
    }

    fn run_command(&mut self, cmd: ConsoleCommand) {
        match cmd.name.to_ascii_lowercase().as_str() {
            "reconnect" => {
                if matches!(self.state, ConnState::Signon | ConnState::InGame) {
                    self.state = ConnState::Signon;
                    self.forget_map();
                    self.send_stringcmd("new");
                }
            }
            "retry" => self.retry(),
            "disconnect" => {
                if !self.state.is_terminal() {
                    self.state = ConnState::Disconnected("disconnected".to_string());
                }
            }
            "echo" => self.print(cmd.args.join(" ")),
            "cmd" => {
                if self.chan.is_some() {
                    self.send_stringcmd(&cmd.forward_text());
                }
            }
            "fullserverinfo" => match cmd.args.as_slice() {
                [info] => self.full_server_info = info.clone(),
                _ => self.print("Usage: fullserverinfo <complete info string>"),
            },
            "setinfo" | "userinfo" => self.setinfo(&cmd),
            "upload" => {
                if self.cvars.float("cl_allowupload") > 0.0
                    && let Some((bytes, md5)) = &self.custom_spray
                    && let Some(chan) = self.chan.as_mut()
                {
                    let name = format!("!MD5{}", md5_digest_hex(md5));
                    let _ = chan.create_file_fragments(&name, bytes, false);
                }
            }
            _ => {
                if self.shell_commands.len() >= MAX_SHELL_COMMANDS {
                    self.disconnect_with(
                        "console command flood: the shell does not take them".to_string(),
                    );
                } else {
                    self.shell_commands.push_back(cmd);
                }
            }
        }
    }

    /// `CL_SetInfo_f`.
    fn setinfo(&mut self, cmd: &ConsoleCommand) {
        match cmd.args.as_slice() {
            [] => {
                let text = self.userinfo.to_wire_string();
                self.print(format!("User info settings: {text}"));
            }
            [key, value] => {
                // `set_userinfo_live` routes `CVAR_USERINFO` CVars through `set_cvar` and
                // deduplicates live `setinfo` wire emission on unchanged keys.
                self.set_userinfo_live(key, value);
            }
            _ => self.print("Usage: setinfo [ <key> <value> ]"),
        }
    }

    /// What `svc_sendcvarvalue` / `svc_sendcvarvalue2` are answered with
    /// (`CL_ParseCvarValue` / `CL_ParseCvarValue2`, hw.dll `0x101aa830` / `0x101aa8f0`).
    ///
    /// Retail looks the name up in the engine-wide cvar list: names of 255 bytes or more and
    /// unknown names answer `"Bad CVAR request"`, `FCVAR_PRIVILEGED` (0x400) `"CVAR is
    /// privileged"`, `FCVAR_SERVER` (4) `"CVAR is server-only"`, `FCVAR_PROTECTED` (0x20)
    /// `"CVAR is protected"` (checked in that order), anything else the current string. The
    /// connection's own table answers first; every other engine/client.dll cvar the
    /// standard registry (`cs-cvar`) carries answers with its registration default.
    fn cvar_report(&self, name: &str) -> String {
        if name.len() >= 255 {
            return "Bad CVAR request".to_string();
        }
        if name.eq_ignore_ascii_case("sv_version") {
            // `"%s,%i,%i"` of version string, protocol 48 and the build number (`0x101d2e5e`).
            return format!("1.1.2.2/Stdio,48,{RETAIL_BUILD_NUMBER}");
        }
        if let Some(c) = self.cvars.find(name) {
            return if c.flags & CVAR_PRIVILEGED != 0 {
                "CVAR is privileged".to_string()
            } else if c.flags & CVAR_SERVER_ONLY != 0 {
                "CVAR is server-only".to_string()
            } else if c.flags & CVAR_PROTECTED != 0 {
                "CVAR is protected".to_string()
            } else {
                c.value.clone()
            };
        }
        crate::cvars::engine_cvar_report(name)
    }

    // ---- test hooks --------------------------------------------------------------------

    /// Overrides the sequence sent in `clc_delta`; `None` restores the last entity update's.
    pub fn force_delta_seq(&mut self, seq: Option<u8>) {
        self.forced_delta_seq = seq;
    }

    /// Test hook: while `true`, outgoing packets carry no `clc_delta`, which asks the server for
    /// full updates.
    pub fn suppress_delta(&mut self, suppress: bool) {
        self.delta_suppressed = suppress;
    }

    /// Test hook: while `true`, outgoing packets keep acknowledging the reliable message state
    /// of the moment the hook was set, so the server never sees later reliable messages
    /// acknowledged and keeps resending them. `None` before the server accepted the connection.
    pub fn withhold_reliable_ack(&mut self, withhold: bool) {
        self.withheld_reliable_ack = if withhold {
            self.chan.as_ref().map(|c| c.incoming_reliable_sequence)
        } else {
            None
        };
    }

    /// Test hook: flips the checksum byte of the next `n` outgoing `clc_move` messages, so the
    /// server cannot parse the packets that carry them.
    pub fn corrupt_next_moves(&mut self, n: u32) {
        self.corrupt_moves = n;
    }

    /// Test hook: while `suppressed`, outgoing packets carry no `clc_move` at all (by default
    /// every packet has one: the queued commands, or the last one again with `msec` 0), so the
    /// server runs no command of this client. Queued commands wait.
    pub fn suppress_moves(&mut self, suppressed: bool) {
        self.moves_suppressed = suppressed;
    }

    /// Test hook: sequence number the next netchan packet will carry; `None` before the server
    /// accepted the connection.
    pub fn outgoing_sequence(&self) -> Option<u32> {
        self.chan.as_ref().map(|c| c.outgoing_sequence)
    }

    /// Test hook: sequence number of the last netchan packet received from the server; `None`
    /// before the server accepted the connection.
    pub fn incoming_sequence(&self) -> Option<u32> {
        self.chan.as_ref().map(|c| c.incoming_sequence)
    }

    /// The message parser's state (baselines, frame history), for tests.
    pub fn parse_context(&self) -> &SvcParseContext {
        &self.ctx
    }

    /// Low byte of the netchan sequence of the last entity update, for tests.
    pub fn last_entity_seq(&self) -> Option<u8> {
        self.last_entity_seq
    }

    // ---- accessors ---------------------------------------------------------------------

    pub fn state(&self) -> &ConnState {
        &self.state
    }

    /// The last `svc_signonnum` the server sent (0 before any).
    pub fn signon_num(&self) -> u8 {
        self.signon_num
    }

    pub fn server_info(&self) -> Option<&ServerInfoMsg> {
        self.server_info.as_ref()
    }

    pub fn player_slot(&self) -> Option<u8> {
        self.server_info.as_ref().map(|info| info.player_slot)
    }

    pub fn entities(&self) -> &BTreeMap<u16, GoldSrcEntityState> {
        &self.entities
    }

    /// Task 4 hook: the frame ring, the entity store and the clock.
    pub fn frames(&self) -> &ClientFrames {
        &self.frames
    }

    /// Task 4 hook: advance the clock (`advance`) and list the visible entities (`emit`).
    pub fn frames_mut(&mut self) -> &mut ClientFrames {
        &mut self.frames
    }

    /// The movement prediction (`cl.simorg`, the error checks, the sounds).
    pub fn predictor(&self) -> &Predictor {
        &self.predict
    }

    pub fn predictor_mut(&mut self) -> &mut Predictor {
        &mut self.predict
    }

    /// Active `svc_setview` camera entity override (`None` when viewing the local player).
    pub fn view_entity(&self) -> Option<u16> {
        self.view_entity
    }

    /// Drains predicted viewmodel animations (`EV_WeaponAnimation`) emitted on first-time
    /// `cl_lw` prediction steps for consumption by the viewmodel renderer.
    pub fn drain_view_anims(&mut self) -> Vec<PredictedViewAnim> {
        self.predict.drain_view_anims()
    }

    /// Pending predicted viewmodel animations (`EV_WeaponAnimation`) awaiting drain.
    pub fn predicted_view_anims(&self) -> &[PredictedViewAnim] {
        self.predict.predicted_view_anims()
    }

    /// The map's collision hulls, which the prediction walks in (the shell loads the BSP and
    /// calls this after each map change: `forget_map` clears it, and without it the player is
    /// not predicted).
    pub fn set_world_collision(
        &mut self,
        world: Option<std::sync::Arc<cs_pm::collision::WorldCollision>>,
    ) {
        self.predict.set_world(world);
    }

    /// Spawn baselines received for the current map, decoded, by entity number.
    pub fn baselines(&self) -> BTreeMap<u16, GoldSrcEntityState> {
        let deltas = &self.ctx.deltas;
        let max_clients = self.ctx.max_clients;
        self.ctx
            .baselines
            .iter()
            .filter_map(|(&number, (ent_type, rec))| {
                let schema = deltas.get(entity_schema_name(number, *ent_type, max_clients))?;
                Some((
                    number,
                    GoldSrcEntityState::from_delta(number, *ent_type, rec, schema),
                ))
            })
            .collect()
    }

    pub fn client_data(&self) -> Option<&GoldSrcClientData> {
        self.client_data.as_ref()
    }

    /// The `weapon_data_t` list of the last `svc_clientdata` the server sent, as the client
    /// rebuilds it from the deltas, by weapon index; an index not listed is all zero.
    pub fn weapon_data(&self) -> BTreeMap<u8, GoldSrcWeaponData> {
        let Some(schema) = self.ctx.deltas.get("weapon_data_t") else {
            return BTreeMap::new();
        };
        self.weapon_records
            .iter()
            .map(|(&index, record)| (index, GoldSrcWeaponData::from_delta(record, schema)))
            .collect()
    }

    /// The server's view of every player's userinfo, by slot.
    pub fn userinfos(&self) -> &BTreeMap<u8, String> {
        &self.userinfos
    }

    /// The movement variables of the last `svc_newmovevars`.
    pub fn movevars(&self) -> Option<&MoveVarsMsg> {
        self.movevars.as_ref()
    }

    /// The server info string of the last `fullserverinfo`.
    pub fn full_server_info(&self) -> &str {
        &self.full_server_info
    }

    /// The events, temp entities, sounds and HUD state built from the svc stream.
    pub fn fx(&self) -> &ClientEffects {
        &self.fx
    }

    pub fn fx_mut(&mut self) -> &mut ClientEffects {
        &mut self.fx
    }

    /// Gives the effects the world they collide with and the models they animate with (the
    /// shell's map and model cache); the default is [`NoWorld`].
    pub fn set_fx_world(&mut self, world: Box<dyn FxWorld>) {
        self.fx_world = world;
    }

    /// The local player's current weapon state bits (`m_iWeaponState`), whether a shield is
    /// held, and `cl_righthand`: what the weapon events consult.
    pub fn set_fx_local(&mut self, weapon_state: i32, holding_shield: bool, right_hand: bool) {
        self.fx_local = FxLocal {
            weapon_state,
            holding_shield,
            right_hand,
        };
    }

    /// Runs what the engine runs right before a frame is drawn: fires the due events and steps
    /// the temp entities (`CL_FireEvents`, `CL_TempEntUpdate`), at client time `now`.
    /// The gravity is the server's (`movevars.gravity`), 800 before the movevars arrive.
    pub fn update_effects(&mut self, now: f64) -> Vec<FiredEvent> {
        let gravity = self.movevars.as_ref().map_or(800.0, |v| v.gravity);
        let prediction_active = self.cvars.float("cl_nopred") == 0.0;
        let env = fx_env(
            now,
            &self.precache,
            &self.entities,
            self.ctx.max_clients,
            self.server_info.as_ref().map(|i| i.player_slot),
            self.client_data.as_ref(),
            self.fx_world.as_ref(),
            self.fx_local,
            prediction_active,
        );
        let fired = self.fx.update(&env, gravity);
        for ev in &fired {
            if matches!(ev.fx, EventFx::DecalReset) {
                self.view_entity = None;
            }
            if ev.flags & fev::CLIENT != 0
                && let Some(rec) = self.recorder.as_mut()
            {
                rec.record_fired_event(now, ev);
            }
        }
        fired
    }

    pub fn precache(&self) -> &PrecacheTables {
        &self.precache
    }

    pub fn resources(&self) -> &ResourceManager {
        &self.resources
    }

    /// Replaces the file view used for the missing-file check, the consistency answer and the
    /// downloads (default: every file exists).
    pub fn set_files(&mut self, files: Box<dyn ResourceFiles>) {
        self.files = files;
    }

    /// Installs an HTTP FastDL client used when `sv_downloadurl` provides HTTP locations.
    pub fn set_http_fetcher(&mut self, fetcher: Box<dyn HttpFetcher>) {
        self.http_fetcher = Some(fetcher);
    }

    /// `httpstop`: stops every HTTP FastDL transfer (they fail and fall back to the server).
    pub fn http_stop(&mut self) {
        if let Some(f) = self.http_fetcher.as_mut() {
            f.stop_all();
        }
    }

    /// Whether a custom spray (`tempdecal.wad`) is set for upload.
    #[must_use]
    pub fn has_custom_spray(&self) -> bool {
        self.custom_spray.is_some()
    }

    /// Sets the client's `tempdecal.wad` payload for custom spray upload (`cl_allowupload`).
    pub fn set_custom_spray(&mut self, wad_bytes: Vec<u8>) -> Result<(), String> {
        if wad_bytes.len() < 12 || !wad_bytes.starts_with(b"WAD3") {
            return Err("custom spray must be a valid WAD3 decal file".into());
        }
        if wad_bytes.len() > 65536 {
            return Err("custom spray exceeds 65536 byte GoldSrc limit".into());
        }
        let md5 = md5_digest(&wad_bytes);
        self.custom_spray = Some((wad_bytes, md5));
        Ok(())
    }

    /// Returns `(pending_downloads, active_filename)` for `scr_downloading` overlays.
    pub fn download_progress(&self) -> (usize, Option<String>) {
        self.resources.download_summary()
    }

    /// Forgets the logged messages, so a test can tell what arrives from now on.
    pub fn clear_messages(&mut self) {
        self.messages.clear();
    }

    /// The last 1024 messages received, oldest first, without `svc_nop`, `svc_time`,
    /// `svc_clientdata` and the entity updates that every frame carries. User messages are
    /// decoded. A map change does not clear it.
    pub fn messages(&self) -> &VecDeque<SvcMessage> {
        &self.messages
    }

    /// Opcode of every decoded server message in arrival order; a user message by its id.
    pub fn opcode_log(&self) -> &[u8] {
        &self.opcode_log
    }

    pub fn stats(&self) -> ConnStats {
        self.stats
    }

    pub fn net_graph(&self) -> &NetGraphTelemetry {
        &self.net_graph
    }

    pub fn server_addr(&self) -> PeerAddr {
        self.server
    }

    /// The transport the connection talks through.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.transport
    }

    /// Records every datagram exchanged with the server from now on.
    pub fn set_tap(&mut self, tap: Box<dyn DatagramTap>) {
        self.tap = Some(tap);
    }

    /// The error that stopped the recording, if writing failed.
    pub fn tap_error(&self) -> Option<&std::io::Error> {
        self.tap_error.as_ref()
    }

    pub fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    /// Starts recording inbound `svc_*` frames to a Protocol 5 `.dem` (`HLDEMO`) buffer.
    pub fn start_recording(&mut self, game_dir: &str) {
        let (map_name, dir, map_crc) = match &self.server_info {
            Some(info) => (info.map_path.as_str(), info.game_dir.as_str(), info.map_crc),
            None => ("", game_dir, 0),
        };
        if self.state == ConnState::InGame && !self.signon_spool.is_empty() {
            // `CL_Record_f`: LOADING = the spooled signon, Playback opens with DEMO_START, and
            // the next uncompressed entity update triggers `fullupdate` (`CL_ParsePacketEntities`).
            let rec = DemoRecorder::from_spool(
                map_name,
                dir,
                map_crc,
                48,
                &self.signon_spool,
                self.demo_clock,
            );
            self.recorder = Some(rec);
            // No `clc_delta` is sent until the uncompressed update arrives, so the server keeps
            // sending uncompressed entity updates (see `send_netchan_packet`).
            self.record_fullupdate_pending = true;
            self.last_entity_seq = None;
            self.forced_delta_seq = None;
            return;
        }
        let mut rec = DemoRecorder::new(map_name, dir, map_crc, 48);
        if self.state == ConnState::InGame {
            rec.mark_signon_complete(0.0);
        }
        self.recorder = Some(rec);
    }

    /// Stops any active `.dem` recording and serializes it into valid `HLDEMO` v5 bytes.
    pub fn stop_recording(&mut self) -> Result<Option<Vec<u8>>, cs_proto48::bitbuf::ProtoError> {
        self.record_fullupdate_pending = false;
        let Some(rec) = self.recorder.take() else {
            return Ok(None);
        };
        rec.finish().map(Some)
    }

    /// Parses, records and handles one inbound `svc_*` stream; true when it did not parse to
    /// its end.
    fn process_stream(
        &mut self,
        now: f64,
        stream: &[u8],
        snap: &(DemoNetMsgInfo, [i32; 7]),
    ) -> bool {
        let (messages, error) = parse_svc_stream_partial(stream, &mut self.ctx);
        if let Some(rec) = self.recorder.as_mut() {
            // `CL_ParseServerMessage`: while `record` waits for its first uncompressed entity
            // update (`CL_ParsePacketEntities` clears the flag) no frame is written.
            if rec.is_waiting_full_update()
                && messages
                    .iter()
                    .any(|m| matches!(m, SvcMessage::PacketEntities(p) if !p.is_delta))
            {
                rec.release_full_update_wait();
            }
            rec.record_svc_packet(
                now,
                self.state != ConnState::InGame,
                stream,
                snap.0.clone(),
                snap.1,
            );
        }
        for message in messages {
            self.opcode_log.push(message.opcode());
            self.log_message(&message);
            self.handle_svc(message, now);
        }
        // The signon spool (`demoheader.dmf`) takes the stream after it was handled, while the
        // client is not yet active: the packet that completes the sign-on is not spooled.
        if self.state != ConnState::InGame {
            self.signon_spool
                .record(now, stream, snap.0.clone(), snap.1);
        }
        error.is_some()
    }

    fn build_demo_info(&self, now: f64) -> (DemoNetMsgInfo, [i32; 7]) {
        let mut info = DemoNetMsgInfo {
            timestamp: now as f32,
            ..Default::default()
        };
        if let Some(cd) = &self.client_data {
            info.ref_params.vieworg = cd.origin + cd.view_ofs;
            info.ref_params.simorg = cd.origin;
            info.ref_params.simvel = cd.velocity;
            info.ref_params.viewheight = cd.view_ofs;
            info.ref_params.punchangle = cd.punchangle;
            info.ref_params.health = cd.health as i32;
            info.ref_params.viewsize = cd.fov;
            info.viewmodel = cd.viewmodel;
        }
        info.ref_params.viewangles = self.last_cmd.viewangles;
        info.ref_params.time = self.ctx.server_time as f32;
        info.cmd = DemoUserCmd::from(&self.last_cmd);
        if let Some(mv) = &self.movevars {
            info.movevars = DemoMoveVars::from(mv);
        }
        if let Some(si) = &self.server_info {
            info.ref_params.maxclients = i32::from(si.max_clients);
            info.ref_params.playernum = i32::from(si.player_slot);
            info.ref_params.viewentity = i32::from(si.player_slot) + 1;
        }
        let seqs = match &self.chan {
            Some(c) => [
                c.incoming_sequence as i32,
                c.incoming_acknowledged as i32,
                c.incoming_reliable_acknowledged as i32,
                c.incoming_reliable_sequence as i32,
                c.outgoing_sequence as i32,
                c.reliable_sequence as i32,
                c.last_reliable_sequence as i32,
            ],
            None => [0; 7],
        };
        (info, seqs)
    }

    fn record(&mut self, sent: bool, time: f64, data: &[u8]) {
        if let Some(tap) = self.tap.as_mut()
            && let Err(e) = tap.record(sent, time, data)
        {
            self.tap = None;
            self.tap_error = Some(e);
        }
    }

    /// Sends one datagram to the server. A send error is treated like a datagram lost on the
    /// network: handshake packets are resent and netchan reliable data is retransmitted.
    fn send(&mut self, data: &[u8], now: f64) {
        self.record(true, now, data);
        let _ = self.transport.send(self.server, data);
    }

    // ---- receiving ---------------------------------------------------------------------

    fn handle_datagram(&mut self, data: &[u8], now: f64) {
        let Some(datagram) = self.splits.push(data) else {
            return;
        };
        if datagram.starts_with(&CONNECTIONLESS_HEADER.to_le_bytes()) {
            self.handle_connectionless(&datagram);
        } else {
            self.handle_netchan(&datagram, now);
        }
    }

    fn handle_connectionless(&mut self, datagram: &[u8]) {
        match parse_oob_packet(datagram) {
            Err(_) | Ok(OobPacket::Unknown(_)) => self.stats.parse_errors += 1,
            Ok(OobPacket::S2cChallenge { challenge, .. })
                if self.state == ConnState::AwaitChallenge =>
            {
                self.challenge = challenge;
                self.state = ConnState::AwaitConnection;
                self.handshake_sent_at = None;
            }
            Ok(OobPacket::S2cConnection { .. }) if self.state == ConnState::AwaitConnection => {
                self.state = ConnState::Signon;
                self.signon_num = 0;
                self.chan = Some(NetChan::new(FRAGMENT_C2S_SIZE));
                self.net_graph.reset();
                self.next_send_at = f64::NEG_INFINITY;
                self.send_stringcmd("new");
            }
            Ok(OobPacket::S2cReject(reason))
                if matches!(
                    self.state,
                    ConnState::AwaitChallenge | ConnState::AwaitConnection
                ) =>
            {
                self.state = ConnState::Rejected(reason.trim_end_matches('\n').to_string());
            }
            // `S2C_CONNREJECT` (retail `swds.dll`): the only reply is `BADPASSWORD`, which the
            // client prints as "Invalid server password." and opens its password prompt for.
            Ok(OobPacket::S2cConnReject(_)) if self.state == ConnState::AwaitConnection => {
                self.state = ConnState::Rejected(BAD_PASSWORD_REJECT_REASON.to_string());
            }
            // `S2C_REDIRECT`: refused when the target could smuggle a second console command.
            Ok(OobPacket::S2cRedirect(address)) if self.state == ConnState::AwaitConnection => {
                self.state = if address.contains('\n') || address.contains(';') {
                    ConnState::Rejected(
                        "Invalid command separator in redirect server name, disconnecting."
                            .to_string(),
                    )
                } else {
                    ConnState::Redirect(address)
                };
            }
            // Late duplicates of handshake answers, prints and the like.
            Ok(_) => {}
        }
    }

    fn handle_netchan(&mut self, datagram: &[u8], now: f64) {
        let Some(chan) = self.chan.as_mut() else {
            self.stats.parse_errors += 1;
            return;
        };
        let prev_in_seq = chan.incoming_sequence;
        let incoming = match chan.process_packet(datagram) {
            Ok(Some(incoming)) => incoming,
            // Duplicate or out-of-order packet.
            Ok(None) => return,
            Err(_) => {
                self.stats.parse_errors += 1;
                return;
            }
        };
        self.ctx.last_incoming_seq = (incoming.sequence & 0xFF) as u8;
        let updaterate = self.cvars.float("cl_updaterate").clamp(10.0, 102.0);
        self.net_graph.record_incoming(
            incoming.sequence,
            prev_in_seq,
            incoming.sequence_ack,
            datagram.len(),
            now,
            updaterate,
        );

        // While a download is pending, progress is fragment bytes arriving (or a finished
        // file), not just any datagram: a server that sends nothing useful times out.
        let buffered = self
            .chan
            .as_ref()
            .map_or(0, |c| c.incoming_buffered_bytes());
        if self.resources.pending_downloads() > 0 && buffered > self.buffered_fragments {
            self.signon_progress = Some(now);
        }
        self.buffered_fragments = buffered;
        // A stream that does not parse to its end still yields the messages before the bad
        // one; the rest of that stream is lost (no message boundary), the connection goes on.
        let mut failed = false;
        self.demo_clock = now;
        let rec_snap = self.build_demo_info(now);
        let streams = std::iter::once(incoming.payload).chain(incoming.completed_normal_stream);
        for stream in streams {
            failed |= self.process_stream(now, &stream, &rec_snap);
        }
        if self.opcode_log.len() > 2 * OPCODE_LOG_CAPACITY {
            self.opcode_log.drain(..OPCODE_LOG_CAPACITY);
        }
        if failed {
            self.stats.parse_errors += 1;
        }
        if let Some(file) = incoming.completed_file_stream {
            self.on_file_stream(&file, now);
        }
    }

    /// Keeps `message` in the bounded message log unless it is one of the per-update ones.
    pub fn log_message(&mut self, message: &SvcMessage) {
        if matches!(
            message,
            SvcMessage::Nop
                | SvcMessage::Time(_)
                | SvcMessage::ClientData { .. }
                | SvcMessage::PacketEntities(_)
        ) {
            return;
        }
        if self.messages.len() >= MESSAGE_LOG_CAPACITY {
            self.messages.pop_front();
        }
        self.messages.push_back(message.clone());
    }

    fn handle_svc(&mut self, message: SvcMessage, now: f64) {
        // Task 6 hook: every parsed message also goes to the effect modules (events, temp
        // entities, sound, HUD). They run before the match below, so an event sees the entity
        // update of the message before it, which `apply_entities` stored.
        let prediction_active = self.cvars.float("cl_nopred") == 0.0;
        let env = fx_env(
            now,
            &self.precache,
            &self.entities,
            self.ctx.max_clients,
            self.server_info.as_ref().map(|i| i.player_slot),
            self.client_data.as_ref(),
            self.fx_world.as_ref(),
            self.fx_local,
            prediction_active,
        );
        let req_states = self.fx.hud.req_state_count;
        self.fx.handle(&message, &env);
        // `ReqState` of the game's voice manager: the client answers with its
        // `voice_modenable` (`VModEnable <0|1>`, client.dll), without which the game never lets
        // it hear anybody (`CVoiceGameMgr::ClientCommand`).
        if self.fx.hud.req_state_count != req_states {
            let enabled = self.cvars.float("voice_modenable") != 0.0;
            self.send_stringcmd(&format!("VModEnable {}", u8::from(enabled)));
        }

        let signon = self.state == ConnState::Signon;
        // Task 4 hook: every parsed message goes to the frame store first.
        if matches!(message, SvcMessage::PacketEntities(_)) {
            self.frames.apply_cvars(&self.cvars);
        }
        let sequence = self.chan.as_ref().map_or(0, |c| c.incoming_sequence);
        let frame_outcome = self
            .frames
            .handle(&message, &self.ctx, &self.precache, sequence, now);
        match message {
            SvcMessage::Disconnect(reason) if !self.state.is_terminal() => {
                self.state = ConnState::Disconnected(reason.trim_end_matches('\n').to_string());
            }
            SvcMessage::ServerInfo(info) => {
                // A server that changes level without the `reconnect` stufftext sends a fresh
                // `svc_serverinfo` while we are in game: start a new sign-on (drop the old
                // map's state, answer with `sendres`) instead of wedging in `InGame`.
                let restart = self.state == ConnState::InGame;
                if restart {
                    self.forget_map();
                    self.state = ConnState::Signon;
                }
                self.signon_progress = Some(now);
                self.view_entity = None;
                // `CL_ParseServerInfo` reopens `demoheader.dmf` empty.
                self.signon_spool.clear();
                if let Some(rec) = self.recorder.as_mut() {
                    rec.set_map_info(&info.map_path, &info.game_dir, info.map_crc);
                }
                self.server_info = Some(*info);
                if signon || restart {
                    self.send_stringcmd("sendres");
                }
            }
            // `CL_ParseResourceRequest`: announce client custom decal spray if `cl_allowupload` is on.
            SvcMessage::ResourceRequest { .. } if signon => {
                let mut entries = Vec::new();
                if self.cvars.float("cl_allowupload") > 0.0
                    && let Some((bytes, md5)) = &self.custom_spray
                {
                    entries.push(ResourceEntry {
                        res_type: crate::resources::res_type::DECAL,
                        filename: format!("!MD5{}", md5_digest_hex(md5)),
                        index: 0,
                        download_size: bytes.len() as u32,
                        flags: 4,
                        md5: Some(*md5),
                        reserved: None,
                    });
                }
                let mut w = MsgWriter::new();
                write_clc_resourcelist(&mut w, &entries);
                self.queue_reliable(&w.into_bytes());
            }
            SvcMessage::ResourceList {
                resources,
                consistency_indices,
            } if signon => {
                self.signon_progress = Some(now);
                self.on_resource_list(&resources, &consistency_indices, now);
            }
            SvcMessage::ResourceLocation(text) => {
                if let Err(reason) = self.resources.add_download_locations(&text) {
                    self.disconnect_with(reason);
                }
            }
            SvcMessage::FileTxferFailed(path) => {
                if self.resources.file_failed(&path) {
                    self.print(format!("Server failed to transfer {path}"));
                    self.signon_progress = Some(now);
                    if self.awaiting_resources && self.state == ConnState::Signon {
                        self.request_missing();
                    }
                }
            }
            SvcMessage::SignonNum(n) => {
                self.signon_progress = Some(now);
                self.signon_num = n;
                if signon && n == 1 {
                    self.send_stringcmd("sendents");
                }
            }
            // Task 4 hook: an update the frame store refused is not acknowledged (the server
            // then sends a full one).
            SvcMessage::PacketEntities(_) if matches!(frame_outcome, FrameOutcome::Refused(_)) => {
                self.last_entity_seq = None;
                self.net_graph.mark_invalid_delta(sequence);
            }
            SvcMessage::Choke => {
                self.net_graph.mark_choked(sequence);
            }
            SvcMessage::PacketEntities(update) => self.apply_entities(&update, now),
            SvcMessage::ClientData { parsed, .. } => {
                self.client_data = Some(parsed);
                self.weapon_records = self
                    .ctx
                    .weapondata_history
                    .get(&self.ctx.last_incoming_seq)
                    .cloned()
                    .unwrap_or_default();
            }
            // `svc_setview`: switches camera view to `ent` (e.g. `trigger_camera` monitors),
            // resetting back to `None` when `ent == 0` or `ent == local_player`.
            SvcMessage::SetView(ent) => {
                let local_ent = self
                    .server_info
                    .as_ref()
                    .map(|i| u16::from(i.player_slot) + 1);
                self.view_entity = if ent == 0 || local_ent == Some(ent) {
                    None
                } else {
                    Some(ent)
                };
            }
            SvcMessage::UserMsg {
                decoded:
                    CsUserMsg::ResetHud
                    | CsUserMsg::Hltv {
                        client: 0,
                        flags: 0,
                    },
                ..
            } => {
                self.view_entity = None;
            }
            // The client takes the view the server forces (`svc_setangle`), as the engine's
            // client does: the commands it sends from then on look that way.
            SvcMessage::SetAngle(angles) => {
                let clean = glam::Vec3::new(
                    if angles.x.is_finite() { angles.x } else { 0.0 },
                    if angles.y.is_finite() { angles.y } else { 0.0 },
                    if angles.z.is_finite() { angles.z } else { 0.0 },
                );
                self.last_cmd.viewangles = clean;
                self.view_angle_updates.push(ViewAngleUpdate::Set(clean));
            }
            // `svc_addangle` turns the view by a yaw.
            SvcMessage::AddAngle(yaw) => {
                if yaw.is_finite() {
                    self.last_cmd.viewangles.y += yaw;
                    self.view_angle_updates.push(ViewAngleUpdate::AddYaw(yaw));
                }
            }
            SvcMessage::UpdateUserInfo { slot, userinfo, .. } => {
                self.userinfos.insert(slot, userinfo);
            }
            SvcMessage::StuffText(text)
                if matches!(self.state, ConnState::Signon | ConnState::InGame) =>
            {
                self.stufftext(&text);
            }
            SvcMessage::Exec(text)
                if matches!(self.state, ConnState::Signon | ConnState::InGame) =>
            {
                self.stufftext(&text);
            }
            SvcMessage::Director(bytes)
                if matches!(self.state, ConnState::Signon | ConnState::InGame)
                    && bytes.first() == Some(&cs_proto48::messages::drc::CMD_STUFFTEXT)
                    && bytes.len() > 1 =>
            {
                let body = &bytes[1..];
                let end = body.iter().position(|&b| b == 0).unwrap_or(body.len());
                let cmd = String::from_utf8_lossy(&body[..end]);
                self.stufftext(&cmd);
            }
            SvcMessage::Print(text) => self.print(text.trim_end_matches('\n').to_string()),
            SvcMessage::NewMoveVars(vars) => self.movevars = Some(sanitize_movevars(*vars)),
            SvcMessage::DecalName { index, name } => {
                self.precache.decals.insert(
                    u16::from(index),
                    crate::precache::PrecacheEntry {
                        name,
                        download_size: 0,
                        flags: 0,
                    },
                );
            }
            SvcMessage::Customization(c)
                if self.state == ConnState::InGame
                    && self.cvars.float("cl_download_ingame") > 0.0
                    && c.res_type == crate::resources::res_type::DECAL =>
            {
                if let Some(md5) = parse_md5_filename(&c.filename)
                    && !self.fx.hud.custom_sprays.contains_key(&md5)
                    && self.requested_sprays.insert(md5)
                {
                    self.send_stringcmd(&format!("dlfile {}", c.filename));
                }
            }
            SvcMessage::SendCvarValue(name) => {
                let mut w = MsgWriter::new();
                w.write_u8(clc::CVARVALUE);
                w.write_str(&self.cvar_report(&name));
                self.queue_reliable(&w.into_bytes());
            }
            SvcMessage::SendCvarValue2 {
                request_id,
                cvar_name,
            } => {
                let mut w = MsgWriter::new();
                write_clc_cvarvalue2(
                    &mut w,
                    request_id,
                    &cvar_name,
                    &self.cvar_report(&cvar_name),
                );
                self.queue_reliable(&w.into_bytes());
            }
            _ => {}
        }
    }

    /// `CL_ParseResourceList` and `CL_StartResourceDownloading`: fill the precache tables, work
    /// out what files are missing and either wait for their downloads or go on to `spawn`.
    fn on_resource_list(
        &mut self,
        resources: &[cs_proto48::messages::ResourceEntry],
        consistency_indices: &[u16],
        now: f64,
    ) {
        self.download_started = Some(now);
        if self.cfg.consistency == ConsistencyPolicy::Refuse && !consistency_indices.is_empty() {
            self.state = ConnState::Disconnected(CONSISTENCY_REASON.to_string());
            return;
        }
        if self.server_info.is_none() {
            self.state = ConnState::Disconnected(NO_SERVERINFO_REASON.to_string());
            return;
        }
        self.precache.add(resources);
        let spawn_count = self.server_info.as_ref().map_or(0, |i| i.spawn_count);
        if let Err(reason) = self
            .resources
            .begin(resources, consistency_indices, spawn_count)
        {
            self.state = ConnState::Disconnected(reason);
            return;
        }
        self.resources.estimate_missing(self.files.as_ref());
        self.awaiting_resources = true;
        self.request_missing();
    }

    fn poll_http_downloads(&mut self, now: f64) {
        let Some(mut fetcher) = self.http_fetcher.take() else {
            return;
        };
        let (downloaded, activity) = self
            .resources
            .poll_http(fetcher.as_mut(), self.files.as_mut());
        let needs_fallback = self.resources.take_http_needs_fallback();
        let has_pending = fetcher.has_pending();
        self.http_fetcher = Some(fetcher);
        for path in &downloaded {
            self.print(format!("Downloaded {path} via HTTP"));
        }
        if activity || has_pending {
            self.signon_progress = Some(now);
        }
        if (!downloaded.is_empty() || needs_fallback)
            && self.awaiting_resources
            && self.state == ConnState::Signon
        {
            self.request_missing();
        }
    }

    /// `CL_BatchResourceRequest`: ask for the files still missing; when none is, finish.
    fn request_missing(&mut self) {
        let allow = self.cvars.float("cl_allowdownload") > 0.0;
        let mut fetcher = self.http_fetcher.take();
        let outcome = match fetcher.as_deref_mut() {
            Some(f) => self.resources.batch_request_with_http(allow, true, Some(f)),
            None => self.resources.batch_request_with_http(allow, true, None),
        };
        self.http_fetcher = fetcher;
        for line in outcome.skipped {
            self.print(line);
        }
        if let Some(path) = outcome.fatal {
            self.state = ConnState::Disconnected(format!(
                "missing required file {path} (the server does not allow it to be fetched, or downloads are off)"
            ));
            self.awaiting_resources = false;
            return;
        }
        for path in outcome.dlfiles {
            self.send_stringcmd(&format!("dlfile {path}"));
        }
        if outcome.done {
            self.finish_resources();
        }
    }

    /// `CL_RegisterResources`: the consistency answer when one is owed, then `spawn`.
    fn finish_resources(&mut self) {
        self.awaiting_resources = false;
        let Some(spawn_count) = self.server_info.as_ref().map(|i| i.spawn_count) else {
            self.state = ConnState::Disconnected(NO_SERVERINFO_REASON.to_string());
            return;
        };
        if let Some(payload) = self
            .resources
            .consistency_answer(self.files.as_ref(), spawn_count)
        {
            let mut w = MsgWriter::new();
            write_clc_fileconsistency(&mut w, &payload);
            self.queue_reliable(&w.into_bytes());
        }
        self.send_spawn();
    }

    /// A file arrived through the file stream (`CL_ProcessFile`). Only a file this client asked
    /// for with `dlfile` is kept: the name must match a pending request, which settles it
    /// before anything is stored. Anything else a server sends is dropped.
    fn on_file_stream(&mut self, stream: &[u8], now: f64) {
        let Some(file) = parse_file_stream(stream) else {
            self.print("file fragment received with a bad header, name or size, ignoring");
            return;
        };
        if let Some(md5) = parse_md5_filename(&file.name) {
            self.signon_progress = Some(now);
            if md5_digest(&file.data) == md5 {
                self.fx.hud.custom_sprays.insert(md5, file.data);
            }
            return;
        }
        if !self.resources.file_received(&file.name) {
            self.print(format!("unrequested file {} ignored", file.name));
            return;
        }
        self.signon_progress = Some(now);
        if !self.files.store(&file.name, &file.data) && !self.files.exists(&file.name) {
            self.print(format!("could not keep downloaded file {}", file.name));
        }
        if self.awaiting_resources && self.state == ConnState::Signon {
            self.request_missing();
        }
    }

    /// `spawn <spawn_count> <crc>`: the map CRC munged with `COM_Munge2` keyed by
    /// `(-1 - spawn_count) & 0xFF`, printed as a signed 32-bit integer.
    /// Without `svc_serverinfo` there is no spawn count or map CRC to answer with, so the client
    /// stops instead of waiting in `Signon` forever.
    ///
    /// The map CRC is the server's word: the client does not check it against a loaded BSP yet
    /// (the shell loads the map; the check belongs with it).
    fn send_spawn(&mut self) {
        let Some(info) = self.server_info.as_ref() else {
            self.state = ConnState::Disconnected(NO_SERVERINFO_REASON.to_string());
            return;
        };
        let spawn_count = info.spawn_count;
        let mut crc = info.map_crc.to_le_bytes();
        com_munge2(&mut crc, (-1i32).wrapping_sub(spawn_count as i32) & 0xFF);
        let crc = i32::from_le_bytes(crc);
        self.send_stringcmd(&format!("spawn {spawn_count} {crc}"));
    }

    /// Drops everything that belongs to the previous map before a `reconnect` sign-on. The
    /// channel, user infos, stats, opcode log, cvars and the caller's `force_delta_seq` stay.
    fn forget_map(&mut self) {
        self.record_fullupdate_pending = false;
        self.entities.clear();
        self.frames.reset();
        self.predict.reset();
        self.fx.clear_effects();
        self.ctx.baselines.clear();
        self.ctx.instance_baselines.clear();
        self.ctx.entity_frames.clear();
        self.ctx.clientdata_history.clear();
        self.ctx.weapondata_history.clear();
        self.weapon_records.clear();
        self.server_info = None;
        self.client_data = None;
        self.movevars = None;
        self.frame_times.clear();
        self.cmd_queue.clear();
        self.sent_cmds.clear();
        self.pending_voice.clear();
        self.view_angle_updates.clear();
        self.view_entity = None;
        self.last_entity_seq = None;
        self.resources.clear();
        self.precache.clear();
        self.awaiting_resources = false;
        self.signon_num = 0;
        self.signon_progress = None;
        self.download_started = None;
        self.buffered_fragments = 0;
    }

    /// Replaces the entity view with the complete frame the parser rebuilt from this update.
    fn apply_entities(&mut self, update: &PacketEntitiesMsg, now: f64) {
        let deltas = &self.ctx.deltas;
        let max_clients = self.ctx.max_clients;
        self.entities = update
            .entities
            .iter()
            .filter_map(|(&number, (ent_type, rec))| {
                let schema = deltas.get(entity_schema_name(number, *ent_type, max_clients))?;
                let state = GoldSrcEntityState::from_delta(number, *ent_type, rec, schema);
                Some((number, state))
            })
            .collect();

        if update.is_delta {
            self.stats.delta_updates += 1;
        } else {
            self.stats.full_updates += 1;
            if self.record_fullupdate_pending {
                // `CL_ParsePacketEntities`: the first uncompressed update after `record`.
                self.record_fullupdate_pending = false;
                self.send_stringcmd("fullupdate");
            }
        }
        self.frame_times.push_back(now);
        self.last_entity_seq = Some(self.ctx.last_incoming_seq);
        if self.state == ConnState::Signon {
            self.state = ConnState::InGame;
            if let Some(rec) = self.recorder.as_mut() {
                rec.mark_signon_complete(now);
            }
        }
    }

    // ---- sending -----------------------------------------------------------------------

    /// One netchan packet: `clc_move` with the queued commands (or the last command repeated
    /// with `msec = 0`) plus up to two backups, then `clc_delta` when there is a delta base.
    fn send_netchan_packet(&mut self, now: f64) {
        let Some(chan) = self.chan.as_mut() else {
            return;
        };
        let mut unreliable = MsgWriter::new();

        if let Some(schema) = self
            .ctx
            .deltas
            .get("usercmd_t")
            .filter(|_| !self.moves_suppressed)
        {
            let max_take = self.cmd_queue.len().min(MAX_NEW_CMDS);
            let take = if max_take == 0 {
                0
            } else {
                let newest_first_all: Vec<GoldSrcUserCmd> = self
                    .cmd_queue
                    .iter()
                    .take(max_take)
                    .rev()
                    .chain(self.sent_cmds.iter())
                    .cloned()
                    .collect();
                let backups = self.sent_cmds.len() as u8;
                let mut fit = max_take;
                while fit > 1
                    && clc_move_body_len(schema, backups, &newest_first_all[max_take - fit..]) > 255
                {
                    fit -= 1;
                }
                fit
            };
            let mut new_cmds: Vec<GoldSrcUserCmd> = self.cmd_queue.drain(..take).collect();
            // The prediction learns which packet carries which commands (the
            // server acknowledges packets).
            let mut placeholder = None;
            match new_cmds.last() {
                Some(last) => self.last_cmd = last.clone(),
                None => {
                    let held = GoldSrcUserCmd {
                        msec: 0,
                        ..self.last_cmd.clone()
                    };
                    placeholder = Some(held.clone());
                    new_cmds.push(held);
                }
            }
            self.predict
                .packet_sent(chan.outgoing_sequence, take, placeholder);

            let cmds_newest_first: Vec<GoldSrcUserCmd> = new_cmds
                .iter()
                .rev()
                .chain(self.sent_cmds.iter())
                .cloned()
                .collect();
            let mut mv = MsgWriter::new();
            write_clc_move(
                &mut mv,
                schema,
                chan.outgoing_sequence,
                0,
                self.sent_cmds.len() as u8,
                &cmds_newest_first,
            );
            let mut mv = mv.into_bytes();
            if self.corrupt_moves > 0 {
                self.corrupt_moves -= 1;
                // Opcode, length, then the checksum byte.
                mv[2] ^= 0xFF;
            }
            unreliable.write_bytes(&mv);
            for cmd in new_cmds {
                self.sent_cmds.push_front(cmd);
            }
            self.sent_cmds.truncate(MAX_BACKUP_CMDS);
        }

        if let Some(seq) = self.forced_delta_seq.or(self.last_entity_seq)
            && !self.delta_suppressed
            && !self.record_fullupdate_pending
        {
            write_clc_delta(&mut unreliable, seq);
        }
        while let Some(vdata) = self.pending_voice.pop_front() {
            write_clc_voicedata(&mut unreliable, &vdata);
        }
        let outgoing_seq = chan.outgoing_sequence;
        let packet = match self.withheld_reliable_ack {
            Some(ack) => {
                let own = std::mem::replace(&mut chan.incoming_reliable_sequence, ack);
                let packet = chan.build_packet(&unreliable.into_bytes());
                chan.incoming_reliable_sequence = own;
                packet
            }
            None => chan.build_packet(&unreliable.into_bytes()),
        };
        let lerp_msec = self.last_cmd.lerp_msec;
        let interp = self.frames.settings.interp;
        let cmd_lerp = if interp > 0.001 && self.frames.clock.time > 0.0 {
            ((self.frames.clock.time - self.frames.clock.mtime[0]) / f64::from(interp))
                .clamp(0.0, 3.0) as f32
        } else {
            (f32::from(lerp_msec) / 100.0).clamp(0.0, 3.0)
        };
        let cmdrate = self.cvars.float("cl_cmdrate");
        self.send(&packet, now);
        self.net_graph.record_outgoing(
            outgoing_seq,
            packet.len(),
            now,
            true,
            cmd_lerp,
            lerp_msec,
            cmdrate,
        );
    }
}

/// The local weapon facts the shell supplies to the weapon events.
#[derive(Debug, Clone, Copy, Default)]
struct FxLocal {
    weapon_state: i32,
    holding_shield: bool,
    right_hand: bool,
}

/// The environment of the effect modules, from the connection's fields (a function, not a
/// method, so the caller can borrow `fx` mutably beside it).
#[allow(clippy::too_many_arguments)]
fn fx_env<'a>(
    now: f64,
    precache: &'a PrecacheTables,
    entities: &'a BTreeMap<u16, GoldSrcEntityState>,
    max_clients: u8,
    player_slot: Option<u8>,
    client_data: Option<&GoldSrcClientData>,
    world: &'a dyn FxWorld,
    local: FxLocal,
    prediction_active: bool,
) -> FxEnv<'a> {
    let mut env = FxEnv::new(now, precache, entities, world);
    env.weapon_state = local.weapon_state;
    env.holding_shield = local.holding_shield;
    env.right_hand = local.right_hand;
    env.prediction_active = prediction_active;
    env.max_clients = u16::from(max_clients);
    env.local_player = player_slot.map_or(0, |slot| u16::from(slot) + 1);
    if let Some(cd) = client_data {
        env.local_origin = cd.origin;
        env.local_view_ofs = cd.view_ofs;
        env.local_velocity = cd.velocity;
    }
    env
}

fn sanitize_movevars(mut mv: MoveVarsMsg) -> MoveVarsMsg {
    let def = MoveVarsMsg::default();
    for (v, d) in [
        (&mut mv.gravity, def.gravity),
        (&mut mv.stopspeed, def.stopspeed),
        (&mut mv.maxspeed, def.maxspeed),
        (&mut mv.spectatormaxspeed, def.spectatormaxspeed),
        (&mut mv.accelerate, def.accelerate),
        (&mut mv.airaccelerate, def.airaccelerate),
        (&mut mv.wateraccelerate, def.wateraccelerate),
        (&mut mv.friction, def.friction),
        (&mut mv.edgefriction, def.edgefriction),
        (&mut mv.waterfriction, def.waterfriction),
        (&mut mv.entgravity, def.entgravity),
        (&mut mv.bounce, def.bounce),
        (&mut mv.stepsize, def.stepsize),
        (&mut mv.maxvelocity, def.maxvelocity),
        (&mut mv.zmax, def.zmax),
        (&mut mv.wave_height, def.wave_height),
        (&mut mv.rollangle, def.rollangle),
        (&mut mv.rollspeed, def.rollspeed),
    ] {
        if !v.is_finite() {
            *v = d;
        }
    }
    for (c, d) in mv.skycolor.iter_mut().zip(def.skycolor) {
        if !c.is_finite() {
            *c = d;
        }
    }
    for (v, d) in mv.skyvec.iter_mut().zip(def.skyvec) {
        if !v.is_finite() {
            *v = d;
        }
    }
    mv
}

#[cfg(test)]
mod fx_tests {
    use super::*;
    use crate::tempents::ModelRef;
    use cs_proto48::messages::ResourceEntry;
    use cs_transport::LoopbackHub;

    struct Frames(u32);

    impl FxWorld for Frames {
        fn frame_count(&self, _model: &ModelRef) -> u32 {
            self.0
        }
    }

    fn connection() -> Connection<cs_transport::LoopbackEndpoint> {
        let hub = LoopbackHub::new();
        let cfg = ConnectionConfig::new("t", 1, "0123456789abcdef0123456789abcdef");
        let mut conn = Connection::new(hub.connect(), PeerAddr::Loopback(0), cfg);
        conn.precache.add(&[ResourceEntry {
            res_type: crate::resources::res_type::MODEL,
            filename: "sprites/smoke.spr".into(),
            index: 4,
            download_size: 0,
            flags: 0,
            md5: None,
            reserved: None,
        }]);
        conn
    }

    fn smoke() -> SvcMessage {
        let te = cs_proto48::tempent::smoke(glam::Vec3::ZERO, 4, 20, 10);
        SvcMessage::TempEntity {
            te_type: te.te_type,
            raw: te.payload,
        }
    }

    #[test]
    fn the_shells_world_gives_sprites_their_frames() {
        // Without a world every sprite has one frame and its animation is over at once.
        let mut bare = connection();
        bare.handle_svc(smoke(), 0.0);
        assert_eq!(bare.fx().tempents.active().len(), 1);
        bare.update_effects(0.05);
        assert!(bare.fx().tempents.active().is_empty());

        // With a world that reports five frames the smoke lives its 0.4 seconds.
        let mut conn = connection();
        conn.set_fx_world(Box::new(Frames(5)));
        conn.handle_svc(smoke(), 0.0);
        conn.update_effects(0.05);
        assert_eq!(conn.fx().tempents.active().len(), 1);
        assert_eq!(conn.fx().tempents.active()[0].frame_max, 4);
        conn.update_effects(0.5);
        assert!(conn.fx().tempents.active().is_empty());
    }

    #[test]
    fn the_local_weapon_facts_reach_the_events() {
        let mut conn = connection();
        conn.set_fx_local(2, true, true);
        let env = fx_env(
            0.0,
            &conn.precache,
            &conn.entities,
            32,
            Some(0),
            None,
            conn.fx_world.as_ref(),
            conn.fx_local,
            true,
        );
        assert_eq!(
            (
                env.weapon_state,
                env.holding_shield,
                env.right_hand,
                env.local_player
            ),
            (2, true, true, 1)
        );
    }

    #[test]
    fn forget_map_clears_map_state_while_keeping_hud_and_queue_cmd_is_capped() {
        let mut conn = connection();
        conn.fx.hud.health = 77;
        conn.handle_svc(smoke(), 0.0);
        conn.frame_times.push_back(1.0);
        conn.buffered_fragments = 42;
        conn.movevars = Some(sanitize_movevars(MoveVarsMsg {
            gravity: f32::NAN,
            stepsize: f32::INFINITY,
            ..MoveVarsMsg::default()
        }));
        assert_eq!(conn.movevars.as_ref().unwrap().gravity, 800.0);
        assert_eq!(conn.movevars.as_ref().unwrap().stepsize, 18.0);

        for i in 0..(crate::predict::MAX_PENDING_CMDS + 10) {
            conn.queue_cmd(GoldSrcUserCmd {
                msec: 10,
                impulse: (i & 0xFF) as u8,
                ..Default::default()
            });
        }
        assert_eq!(conn.cmd_queue.len(), crate::predict::MAX_PENDING_CMDS);
        assert_eq!(conn.fx.tempents.active().len(), 1);

        conn.forget_map();
        assert!(conn.cmd_queue.is_empty());
        assert!(conn.frame_times.is_empty());
        assert_eq!(conn.buffered_fragments, 0);
        assert!(conn.movevars.is_none());
        assert!(conn.fx.tempents.active().is_empty());
        assert_eq!(conn.fx.hud.health, 77);
    }

    fn serverinfo_for(map: &str) -> ServerInfoMsg {
        ServerInfoMsg {
            protocol: 48,
            spawn_count: 2,
            map_crc: 0xABCD,
            client_dll_md5: [0; 16],
            max_clients: 32,
            player_slot: 0,
            is_deathmatch: true,
            game_dir: "cstrike".into(),
            hostname: "t".into(),
            map_path: map.into(),
            map_cycle: String::new(),
            vac_secure: false,
        }
    }

    #[test]
    fn gap_108_serverinfo_while_ingame_restarts_signon_and_sends_sendres() {
        let mut conn = connection();
        conn.chan = Some(NetChan::new(FRAGMENT_C2S_SIZE));
        conn.handle_svc(
            SvcMessage::ServerInfo(Box::new(serverinfo_for("maps/a.bsp"))),
            0.0,
        );
        conn.state = ConnState::InGame;
        conn.view_entity = Some(9);
        conn.frame_times.push_back(1.0);
        conn.signon_num = 3;
        let before = conn.chan.as_ref().unwrap().pending_reliable_bytes();

        conn.handle_svc(
            SvcMessage::ServerInfo(Box::new(serverinfo_for("maps/b.bsp"))),
            5.0,
        );

        assert_eq!(conn.state, ConnState::Signon, "must re-enter sign-on");
        assert_eq!(conn.view_entity, None);
        assert!(conn.frame_times.is_empty(), "old map frames forgotten");
        assert_eq!(conn.signon_num, 0);
        assert_eq!(conn.server_info().unwrap().map_path, "maps/b.bsp");
        let after = conn.chan.as_ref().unwrap().pending_reliable_bytes();
        assert!(after > before, "`sendres` must be queued for the new map");
    }

    #[test]
    fn gap_108_setview_switches_and_resets_camera_entity() {
        let mut conn = connection();
        conn.handle_svc(
            SvcMessage::ServerInfo(Box::new(serverinfo_for("maps/a.bsp"))),
            0.0,
        );
        conn.handle_svc(SvcMessage::SetView(77), 0.1);
        assert_eq!(conn.view_entity(), Some(77));
        // Local player is slot 0 -> entity 1: resets to the own view.
        conn.handle_svc(SvcMessage::SetView(1), 0.2);
        assert_eq!(conn.view_entity(), None);
        conn.handle_svc(SvcMessage::SetView(5), 0.3);
        conn.handle_svc(SvcMessage::SetView(0), 0.4);
        assert_eq!(conn.view_entity(), None);
    }

    /// Parses one inbound stream the way `handle_netchan` does: archive it, then handle it.
    fn gap121_feed(conn: &mut Connection<cs_transport::LoopbackEndpoint>, now: f64, bytes: &[u8]) {
        let snap = conn.build_demo_info(now);
        conn.demo_clock = now;
        assert!(
            !conn.process_stream(now, bytes, &snap),
            "fixture stream parses to its end"
        );
    }

    fn gap121_serverinfo_stream() -> Vec<u8> {
        let mut w = MsgWriter::new();
        cs_proto48::messages::write_svc_serverinfo(
            &mut w,
            &ServerInfoMsg {
                protocol: 48,
                spawn_count: 1,
                map_crc: 0x1234_5678,
                client_dll_md5: [0; 16],
                max_clients: 16,
                player_slot: 0,
                is_deathmatch: true,
                game_dir: "cstrike".into(),
                hostname: "Gap121".into(),
                map_path: "maps/de_dust2.bsp".into(),
                map_cycle: String::new(),
                vac_secure: false,
            },
        );
        w.into_bytes()
    }

    /// An empty uncompressed (`svc_packetentities`) or delta (`svc_deltapacketentities`)
    /// entity update: count 0, then the 16-bit zero terminator.
    fn gap121_entity_stream(delta: bool) -> Vec<u8> {
        if delta {
            vec![
                cs_proto48::messages::svc::DELTAPACKETENTITIES,
                0,
                0,
                0,
                0,
                0,
            ]
        } else {
            vec![cs_proto48::messages::svc::PACKETENTITIES, 0, 0, 0, 0]
        }
    }

    #[test]
    fn gap_121_mid_game_record_writes_loading_signon_then_waits_for_full_update() {
        use cs_proto48::demo::{DemoFrameData, parse_demo};
        let mut conn = connection();
        conn.chan = Some(NetChan::new(FRAGMENT_C2S_SIZE));
        // Sign-on: serverinfo, then a console print standing for the resource traffic.
        conn.state = ConnState::Signon;
        gap121_feed(&mut conn, 100.0, &gap121_serverinfo_stream());
        let mut pw = MsgWriter::new();
        cs_proto48::messages::write_svc_print(&mut pw, "signon resources\n");
        gap121_feed(&mut conn, 100.2, pw.as_slice());
        // First uncompressed update ends the sign-on.
        gap121_feed(&mut conn, 100.4, &gap121_entity_stream(false));
        assert_eq!(conn.state, ConnState::InGame);
        // The packet that completes the sign-on is not spooled (`state == 5` after the parse).
        assert_eq!(conn.signon_spool.len(), 2);
        let pending_before = conn.chan.as_ref().unwrap().pending_reliable_bytes();

        // `record` typed in game.
        conn.start_recording("cstrike");
        assert!(conn.is_recording());
        // A delta update before the first full one is not recorded (it would open the demo
        // on a delta against a frame the file does not hold).
        let mut dw = MsgWriter::new();
        cs_proto48::messages::write_svc_print(&mut dw, "before full\n");
        gap121_feed(&mut conn, 110.0, dw.as_slice());
        gap121_feed(&mut conn, 110.1, &gap121_entity_stream(true));
        assert_eq!(
            conn.chan.as_ref().unwrap().pending_reliable_bytes(),
            pending_before,
            "no fullupdate before an uncompressed update arrives"
        );
        // The first uncompressed update after `record` is recorded and answered with
        // `fullupdate`, whose HUD resend follows into the demo.
        gap121_feed(&mut conn, 110.2, &gap121_entity_stream(false));
        assert!(
            conn.chan.as_ref().unwrap().pending_reliable_bytes() > pending_before,
            "fullupdate queued on the first uncompressed update"
        );
        let mut hw = MsgWriter::new();
        cs_proto48::messages::write_svc_print(&mut hw, "hud resend\n");
        gap121_feed(&mut conn, 110.3, hw.as_slice());

        let bytes = conn.stop_recording().unwrap().expect("demo bytes");
        let demo = parse_demo(&bytes).expect("valid HLDEMO v5");
        assert_eq!(demo.directory.len(), 2);
        let loading = &demo.directory[0];
        assert_eq!(loading.description, "LOADING");
        assert_eq!(loading.entry_type, 0);
        // serverinfo + print, then the section terminator.
        assert_eq!(loading.frames.len(), 3);
        assert!(
            loading.frames[..2]
                .iter()
                .all(|f| f.frame_type_raw == 0 && matches!(f.data, DemoFrameData::NetMsg(_)))
        );
        assert!(matches!(loading.frames[2].data, DemoFrameData::NextSection));
        let play = &demo.directory[1];
        assert_eq!(play.description, "Playback");
        assert!(matches!(play.frames[0].data, DemoFrameData::DemoStart));
        let netmsgs: Vec<_> = play
            .frames
            .iter()
            .filter_map(|f| match &f.data {
                DemoFrameData::NetMsg(m) => Some(m.msg.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(
            netmsgs,
            vec![gap121_entity_stream(false), hw.as_slice().to_vec()],
            "only the full update and what follows are recorded"
        );
        assert!(matches!(
            play.frames.last().unwrap().data,
            DemoFrameData::NextSection
        ));

        // The result is a playable demo: the map comes from the spooled `svc_serverinfo`.
        let player = crate::demo::DemoPlayer::from_bytes(&bytes).expect("playable");
        assert_eq!(player.map_name(), "maps/de_dust2.bsp");
    }

    #[test]
    fn gap_121_new_serverinfo_reopens_the_signon_spool() {
        let mut conn = connection();
        conn.state = ConnState::Signon;
        gap121_feed(&mut conn, 1.0, &gap121_serverinfo_stream());
        let mut pw = MsgWriter::new();
        cs_proto48::messages::write_svc_print(&mut pw, "old map\n");
        gap121_feed(&mut conn, 1.1, pw.as_slice());
        gap121_feed(&mut conn, 1.2, &gap121_entity_stream(false));
        assert_eq!(conn.signon_spool.len(), 2);
        // A level change while in game: the next serverinfo clears the spool first.
        gap121_feed(&mut conn, 50.0, &gap121_serverinfo_stream());
        assert_eq!(conn.signon_spool.len(), 1);
    }

    #[test]
    fn send_netchan_packet_packs_cmds_within_255_byte_limit() {
        let mut conn = connection();
        conn.chan = Some(NetChan::new(FRAGMENT_C2S_SIZE));
        let ucmd_schema = cs_proto48::delta::DeltaRegistry::cs16_default()
            .get("usercmd_t")
            .unwrap()
            .clone();
        conn.ctx.deltas.insert(ucmd_schema);
        for i in 0..16u8 {
            conn.queue_cmd(GoldSrcUserCmd {
                msec: 10 + i,
                viewangles: glam::Vec3::new((i as f32) * 3.1, (i as f32) * 19.7, (i as f32) * 1.3),
                forwardmove: 250.0 - (i as f32) * 15.0,
                sidemove: if i % 2 == 0 { 250.0 } else { -250.0 },
                upmove: (i as f32) * 12.0,
                buttons: 1u16 << (i % 12),
                impulse: 100 + i,
                weaponselect: i + 1,
                impact_index: i32::from(i) * 7,
                impact_position: glam::Vec3::new(i as f32, -(i as f32), (i as f32) * 2.0),
                ..Default::default()
            });
        }
        conn.send_netchan_packet(1.0);
        assert!(
            !conn.cmd_queue.is_empty(),
            "overflow cmds kept for next packet"
        );
        assert!(conn.cmd_queue.len() < 16, "at least some cmds were sent");
    }

    #[test]
    fn setangle_and_console_lines_drain_past_ring_capacity() {
        let mut conn = connection();
        conn.handle_svc(
            SvcMessage::SetAngle(glam::Vec3::new(12.5, 90.0, f32::NAN)),
            0.0,
        );
        conn.handle_svc(SvcMessage::AddAngle(15.0), 0.0);
        assert_eq!(
            conn.take_view_angle_updates(),
            vec![
                ViewAngleUpdate::Set(glam::Vec3::new(12.5, 90.0, 0.0)),
                ViewAngleUpdate::AddYaw(15.0),
            ]
        );
        assert!(conn.take_view_angle_updates().is_empty());

        for i in 0..(CONSOLE_LOG_CAPACITY + 20) {
            conn.handle_svc(SvcMessage::Print(format!("line {i}\n")), 0.0);
        }
        let drained = conn.take_console_lines();
        assert_eq!(drained.len(), CONSOLE_LOG_CAPACITY + 20);
        assert_eq!(drained.last().map(String::as_str), Some("line 275"));
        conn.handle_svc(SvcMessage::Print("after full\n".to_string()), 0.0);
        assert_eq!(conn.take_console_lines(), vec!["after full".to_string()]);
    }

    #[test]
    fn connection_net_graph_tracks_drops_choke_invalid_delta_rtt_and_lerp() {
        use cs_proto48::messages::{
            write_svc_choke, write_svc_packetentities_delta, write_svc_time,
        };
        use cs_proto48::netchan::FRAGMENT_S2C_MAX_SIZE;

        let mut conn = connection();
        conn.chan = Some(NetChan::new(FRAGMENT_C2S_SIZE));
        let reg = cs_proto48::delta::DeltaRegistry::cs16_default();
        conn.ctx.deltas = reg.clone();
        conn.queue_cmd(GoldSrcUserCmd {
            msec: 10,
            lerp_msec: 33,
            ..Default::default()
        });
        conn.send_netchan_packet(1.000);
        assert_eq!(conn.net_graph().lerp_msec(), 33);
        assert!(conn.net_graph().last_out_bytes() > 0);
        assert_eq!(conn.net_graph().out_packets_per_sec(), 1.0);

        // Simulate server NetChan sending seq 1 (acking client seq 1 at t=1.040 -> 40 ms RTT).
        let mut srv = NetChan::new(FRAGMENT_S2C_MAX_SIZE);
        srv.incoming_sequence = 1;
        let mut payload1 = MsgWriter::new();
        write_svc_time(&mut payload1, 1.04);
        let pkt1 = srv.build_packet(&payload1.into_bytes());
        conn.handle_datagram(&pkt1, 1.040);

        assert_eq!(conn.net_graph().last_in_bytes(), pkt1.len() as u32);
        assert!((conn.net_graph().ping_ms() - 40.0).abs() < 0.1);
        assert_eq!(conn.net_graph().total_dropped(), 0);

        // Drop server seq 2 by advancing server outgoing_sequence once without delivering it.
        let _dropped = srv.build_packet(&[]);
        // Seq 3 carries `svc_choke` and a delta referencing unknown frame 99 (refused -> InvalidDelta).
        let empty_base: BTreeMap<u16, (u8, cs_proto48::delta::DeltaRecord)> = BTreeMap::new();
        let mut payload3 = MsgWriter::new();
        write_svc_choke(&mut payload3);
        write_svc_packetentities_delta(
            &mut payload3,
            &reg,
            32,
            99,
            &empty_base,
            &empty_base,
            &[],
            1.06,
        );
        let pkt3 = srv.build_packet(&payload3.into_bytes());
        conn.handle_datagram(&pkt3, 1.060);

        assert_eq!(conn.net_graph().total_dropped(), 1);
        assert_eq!(
            conn.net_graph().incoming_sample(2).status,
            crate::net_graph::PacketSampleStatus::Dropped
        );
        assert_eq!(conn.net_graph().total_choked(), 1);
        assert!(conn.net_graph().incoming_sample(3).choked);
        assert_eq!(conn.net_graph().total_invalid_delta(), 1);
        assert_eq!(
            conn.net_graph().incoming_sample(3).status,
            crate::net_graph::PacketSampleStatus::InvalidDelta
        );
        assert_eq!(conn.net_graph().in_packets_per_sec(), 2.0);
        assert!(conn.net_graph().loss_percent() > 0.0);
        assert!(conn.net_graph().choke_percent() > 0.0);
    }

    #[test]
    fn gap_229_connreject_and_redirect_replies_drive_the_connection_state() {
        use cs_proto48::handshake::{encode_s2c_badpassword, encode_s2c_redirect};
        let mut conn = connection();
        conn.state = ConnState::AwaitConnection;
        conn.handle_connectionless(&encode_s2c_badpassword());
        assert_eq!(
            conn.state,
            ConnState::Rejected(BAD_PASSWORD_REJECT_REASON.to_string())
        );

        let mut conn = connection();
        conn.state = ConnState::AwaitConnection;
        conn.handle_connectionless(&encode_s2c_redirect("203.0.113.9:27016"));
        assert_eq!(conn.state, ConnState::Redirect("203.0.113.9:27016".into()));
        assert!(conn.state.is_terminal());

        // A target that could smuggle a second console command is refused.
        let mut conn = connection();
        conn.state = ConnState::AwaitConnection;
        conn.handle_connectionless(&encode_s2c_redirect("1.2.3.4;quit"));
        assert!(matches!(conn.state, ConnState::Rejected(_)));

        // Only while connecting: a stray reject in game changes nothing.
        let mut conn = connection();
        conn.state = ConnState::InGame;
        conn.handle_connectionless(&encode_s2c_badpassword());
        assert_eq!(conn.state, ConnState::InGame);
    }
}

#[cfg(test)]
mod gap_107_tests {
    use super::*;
    use cs_transport::LoopbackHub;

    fn connection() -> Connection<cs_transport::LoopbackEndpoint> {
        let hub = LoopbackHub::new();
        let cfg = ConnectionConfig::new("t", 1, "0123456789abcdef0123456789abcdef");
        Connection::new(hub.connect(), PeerAddr::Loopback(0), cfg)
    }

    #[test]
    fn gap_107_sv_version_reports_build_10210() {
        let c = connection();
        assert_eq!(c.cvar_report("sv_version"), "1.1.2.2/Stdio,48,10210");
        assert_eq!(c.cvar_report("SV_VERSION"), "1.1.2.2/Stdio,48,10210");
    }

    #[test]
    fn gap_107_cmdrate_and_updaterate_defaults_come_from_dll_registration() {
        // hw.dll: `cl_cmdrate` (0x1031a080) and `cl_updaterate` (0x1031a15c) both register "60".
        let c = connection();
        assert_eq!(c.cvar_report("cl_cmdrate"), "60");
        assert_eq!(c.cvar_report("cl_updaterate"), "60");
    }

    #[test]
    fn gap_107_engine_cvars_beyond_the_connection_table_are_answered() {
        let c = connection();
        assert!(c.cvars().find("fps_override").is_none());
        assert_eq!(c.cvar_report("fps_max"), "100");
        assert_eq!(c.cvar_report("fps_override"), "0");
        assert_eq!(c.cvar_report("gamma"), "2.2");
        assert_eq!(c.cvar_report("brightness"), "0.0");
        assert_eq!(c.cvar_report("no_such_cvar_at_all"), "Bad CVAR request");
        assert_eq!(c.cvar_report(&"x".repeat(255)), "Bad CVAR request");
    }

    #[test]
    fn gap_107_privileged_server_only_and_protected_flags_answer_like_retail() {
        let mut c = connection();
        c.cvars.register("t_priv", "1", CVAR_PRIVILEGED);
        c.cvars
            .register("t_both", "1", CVAR_PRIVILEGED | CVAR_PROTECTED);
        c.cvars
            .register("t_srv", "1", CVAR_SERVER_ONLY | CVAR_PROTECTED);
        c.cvars.register("t_prot", "1", CVAR_PROTECTED);
        assert_eq!(c.cvar_report("t_priv"), "CVAR is privileged");
        assert_eq!(c.cvar_report("t_both"), "CVAR is privileged");
        assert_eq!(c.cvar_report("t_srv"), "CVAR is server-only");
        assert_eq!(c.cvar_report("t_prot"), "CVAR is protected");
        // Engine `sv_*` cvars are `FCVAR_SERVER`; game-DLL `mp_*` cvars do not exist client-side.
        assert_eq!(c.cvar_report("sv_gravity"), "CVAR is server-only");
        assert_eq!(c.cvar_report("mp_timelimit"), "Bad CVAR request");
    }

    #[test]
    fn gap_034_set_userinfo_live_propagates_non_cvar_setinfo_keys() {
        let mut c = connection();
        c.chan = Some(NetChan::new(FRAGMENT_C2S_SIZE));
        c.state = ConnState::InGame;

        c.set_userinfo_live("_pw", "secret");
        c.set_userinfo_live("_ah", "0");
        assert_eq!(c.userinfo().get("_pw"), Some("secret"));
        assert_eq!(c.userinfo().get("_ah"), Some("0"));
        // Repeat identical call (as `execute_local` + `take_dirty_userinfo`) must not duplicate wire sends.
        c.set_userinfo_live("_pw", "secret");
        c.execute_local("setinfo _pw secret");
        // Removing `_pw` via empty value removes from local userinfo and sends clear once.
        c.set_userinfo_live("_pw", "");
        assert_eq!(c.userinfo().get("_pw"), None);

        let pkt = c.chan.as_mut().unwrap().build_packet(&[]);
        let mut srv_chan = NetChan::new(FRAGMENT_C2S_SIZE);
        let incoming = srv_chan.process_packet(&pkt).unwrap().unwrap();
        let mut sent = Vec::new();
        let mut r = cs_proto48::bitbuf::MsgReader::new(&incoming.payload);
        while r.remaining() > 0 {
            if r.read_u8().unwrap() == cs_proto48::messages::clc::STRINGCMD {
                sent.push(r.read_str().unwrap());
            } else {
                break;
            }
        }
        assert_eq!(
            sent,
            vec![
                "setinfo \"_pw\" \"secret\"\n".to_string(),
                "setinfo \"_ah\" \"0\"\n".to_string(),
                "setinfo \"_pw\" \"\"\n".to_string(),
            ],
            "connected set_userinfo_live must emit exact deduplicated clc_stringcmd wire frames"
        );
    }
}
