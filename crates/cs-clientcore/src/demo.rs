//! Client-side GoldSrc `HLDEMO` Protocol 5 recording, playback, `timedemo`, and seeking.
//!
//! Works platform-freely on both native and `wasm32-unknown-unknown`.

use std::collections::{BTreeMap, VecDeque};

use cs_proto48::bitbuf::ProtoError;
use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState, GoldSrcWeaponData};
use cs_proto48::demo::{
    DEMO_PROTOCOL, DemoClientData, DemoDirectoryEntry, DemoEvent, DemoEventArgs, DemoFile,
    DemoFrame, DemoFrameData, DemoHeader, DemoNetMsgFrame, DemoNetMsgInfo, DemoUserCmd, parse_demo,
    write_demo,
};
use cs_proto48::event::EventArgs;
use cs_proto48::messages::{
    MoveVarsMsg, ServerInfoMsg, SvcMessage, SvcParseContext, parse_svc_stream_partial,
};
use cs_proto48::usermsg::CsUserMsg;
use glam::Vec3;

use crate::connection::ViewAngleUpdate;
use crate::events::{FiredEvent, FxEnv};
use crate::frames::ClientFrames;
use crate::hud::{ClientEffects, HudState};
use crate::precache::PrecacheTables;
use crate::sound::{SoundCommand, SoundStart};
use crate::tempents::{FxWorld, NoWorld};

const KEYFRAME_INTERVAL_SECS: f64 = 2.0;
const MAX_DEMO_CONSOLE_LINES: usize = 256;

/// Live `.dem` recorder fed from inbound `svc_*` packets.
#[derive(Debug, Clone)]
pub struct DemoRecorder {
    map_name: String,
    game_dir: String,
    map_crc: u32,
    net_protocol: i32,
    start_time: Option<f64>,
    signon_frames: Vec<DemoFrame>,
    playback_frames: Vec<DemoFrame>,
    signon_complete: bool,
    frame_counter: i32,
    /// A mid-game `record`: nothing but the signon section is written until the first
    /// uncompressed (non-delta) entity update arrives, so playback never starts on a delta
    /// against a frame the demo does not hold.
    waiting_full_update: bool,
}

/// The signon messages (`svc_serverinfo` .. the first full update) of the current connection
/// as `DEMO_STARTUP` frames. The retail engine spools them into `demoheader.dmf` for every
/// connection (`CL_ParseServerInfo` reopens the file) so that `record` typed in game can still
/// write the `LOADING` section of the `.dem`.
#[derive(Debug, Clone, Default)]
pub struct SignonSpool {
    frames: Vec<DemoFrame>,
    start_time: Option<f64>,
    frame_counter: i32,
}

impl SignonSpool {
    /// `CL_ParseServerInfo`: the header file is reopened empty.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// Appends one raw `svc_*` stream (type 0, time, frame, netmsg info, sequence block, data).
    pub fn record(&mut self, now: f64, raw_svc_bytes: &[u8], info: DemoNetMsgInfo, seq: [i32; 7]) {
        if raw_svc_bytes.is_empty() {
            return;
        }
        let base = *self.start_time.get_or_insert(now);
        let frame = self.frame_counter;
        self.frame_counter = self.frame_counter.saturating_add(1);
        self.frames.push(netmsg_frame(
            0,
            (now - base).max(0.0) as f32,
            frame,
            raw_svc_bytes,
            info,
            seq,
        ));
    }
}

fn netmsg_frame(
    frame_type_raw: u8,
    time: f32,
    frame: i32,
    raw_svc_bytes: &[u8],
    info: DemoNetMsgInfo,
    sequences: [i32; 7],
) -> DemoFrame {
    DemoFrame {
        frame_type_raw,
        time,
        frame,
        data: DemoFrameData::NetMsg(Box::new(DemoNetMsgFrame {
            info,
            incoming_sequence: sequences[0],
            incoming_acknowledged: sequences[1],
            incoming_reliable_acknowledged: sequences[2],
            incoming_reliable_sequence: sequences[3],
            outgoing_sequence: sequences[4],
            reliable_sequence: sequences[5],
            last_reliable_sequence: sequences[6],
            msg: raw_svc_bytes.to_vec(),
        })),
    }
}

impl DemoRecorder {
    pub fn new(
        map_name: impl Into<String>,
        game_dir: impl Into<String>,
        map_crc: u32,
        net_protocol: i32,
    ) -> Self {
        Self {
            map_name: map_name.into(),
            game_dir: game_dir.into(),
            map_crc,
            net_protocol,
            start_time: None,
            signon_frames: Vec::new(),
            playback_frames: Vec::new(),
            signon_complete: false,
            frame_counter: 0,
            waiting_full_update: false,
        }
    }

    /// `CL_Record_f` typed in game: the `LOADING` section is the spooled signon followed by a
    /// `DEMO_NEXT_SECTION` frame, and the `Playback` section opens with a `DEMO_START` frame
    /// (`type 2, time, frame`). Playback frames wait for the first full entity update
    /// (see [`Self::release_full_update_wait`]) so the demo never opens on a delta.
    pub fn from_spool(
        map_name: impl Into<String>,
        game_dir: impl Into<String>,
        map_crc: u32,
        net_protocol: i32,
        spool: &SignonSpool,
        now: f64,
    ) -> Self {
        let mut rec = Self::new(map_name, game_dir, map_crc, net_protocol);
        rec.signon_frames = spool.frames.clone();
        rec.frame_counter = spool.frame_counter;
        let end = rec.signon_frames.last().map_or(0.0, |f| f.time);
        rec.signon_frames.push(DemoFrame {
            frame_type_raw: 5,
            time: end,
            frame: rec.frame_counter,
            data: DemoFrameData::NextSection,
        });
        rec.signon_complete = true;
        rec.start_time = Some(now);
        rec.playback_frames.push(DemoFrame {
            frame_type_raw: 2,
            time: 0.0,
            frame: rec.frame_counter,
            data: DemoFrameData::DemoStart,
        });
        rec.waiting_full_update = true;
        rec
    }

    /// True while a mid-game recording still waits for its first full entity update.
    pub fn is_waiting_full_update(&self) -> bool {
        self.waiting_full_update
    }

    /// The first uncompressed entity update arrived: packets are recorded from now on.
    pub fn release_full_update_wait(&mut self) {
        self.waiting_full_update = false;
    }

    pub fn set_map_info(&mut self, map_name: &str, game_dir: &str, map_crc: u32) {
        if !map_name.is_empty() {
            self.map_name = map_name.to_string();
        }
        if !game_dir.is_empty() {
            self.game_dir = game_dir.to_string();
        }
        if map_crc != 0 {
            self.map_crc = map_crc;
        }
    }

    fn rel_time(&mut self, now: f64) -> f32 {
        let base = *self.start_time.get_or_insert(now);
        (now - base).max(0.0) as f32
    }

    pub fn mark_signon_complete(&mut self, now: f64) {
        if self.signon_complete {
            return;
        }
        self.signon_complete = true;
        if !self.signon_frames.is_empty() {
            let t = self.rel_time(now);
            self.signon_frames.push(DemoFrame {
                frame_type_raw: 5,
                time: t,
                frame: self.frame_counter,
                data: DemoFrameData::NextSection,
            });
        }
    }

    pub fn record_svc_packet(
        &mut self,
        now: f64,
        is_signon: bool,
        raw_svc_bytes: &[u8],
        info: DemoNetMsgInfo,
        sequences: [i32; 7],
    ) {
        if raw_svc_bytes.is_empty() || self.waiting_full_update {
            return;
        }
        let time = self.rel_time(now);
        let frame_num = self.frame_counter;
        self.frame_counter = self.frame_counter.saturating_add(1);
        let frame_type_raw = if is_signon && !self.signon_complete {
            0
        } else {
            1
        };
        let frame = netmsg_frame(
            frame_type_raw,
            time,
            frame_num,
            raw_svc_bytes,
            info,
            sequences,
        );
        if is_signon && !self.signon_complete {
            self.signon_frames.push(frame);
        } else {
            self.playback_frames.push(frame);
        }
    }

    pub fn record_console_command(&mut self, now: f64, cmd: &str) {
        let time = self.rel_time(now);
        let frame_num = self.frame_counter;
        self.frame_counter = self.frame_counter.saturating_add(1);
        self.playback_frames.push(DemoFrame {
            frame_type_raw: 3,
            time,
            frame: frame_num,
            data: DemoFrameData::ConsoleCommand(cmd.to_string()),
        });
    }

    pub fn record_client_data(&mut self, now: f64, cd: DemoClientData) {
        let time = self.rel_time(now);
        let frame_num = self.frame_counter;
        self.frame_counter = self.frame_counter.saturating_add(1);
        self.playback_frames.push(DemoFrame {
            frame_type_raw: 4,
            time,
            frame: frame_num,
            data: DemoFrameData::ClientData(cd),
        });
    }

    /// Records a GoldSrc `DemoFrameData::Event` (opcode 6) frame (e.g. a locally predicted
    /// weapon/effect event fired during `cl_lw 1` gameplay).
    pub fn record_event(&mut self, now: f64, event: DemoEvent) {
        let time = self.rel_time(now);
        let frame_num = self.frame_counter;
        self.frame_counter = self.frame_counter.saturating_add(1);
        self.playback_frames.push(DemoFrame {
            frame_type_raw: 6,
            time,
            frame: frame_num,
            data: DemoFrameData::Event(event),
        });
    }

    /// Convenience helper converting a [`FiredEvent`] into a [`DemoEvent`] frame.
    pub fn record_fired_event(&mut self, now: f64, ev: &FiredEvent) {
        self.record_event(
            now,
            DemoEvent {
                flags: ev.flags as i32,
                index: i32::from(ev.index),
                delay: 0.0,
                args: DemoEventArgs {
                    flags: ev.args.flags,
                    entity_index: ev.args.entindex,
                    origin: ev.args.origin,
                    angles: ev.args.angles,
                    velocity: ev.velocity,
                    ducking: ev.args.ducking,
                    fparam1: ev.args.fparam1,
                    fparam2: ev.args.fparam2,
                    iparam1: ev.args.iparam1,
                    iparam2: ev.args.iparam2,
                    bparam1: ev.args.bparam1,
                    bparam2: ev.args.bparam2,
                },
            },
        );
    }

    pub fn frame_count(&self) -> usize {
        self.signon_frames.len() + self.playback_frames.len()
    }

    pub fn finish(mut self) -> Result<Vec<u8>, ProtoError> {
        let last_t = self
            .playback_frames
            .last()
            .or_else(|| self.signon_frames.last())
            .map(|f| f.time)
            .unwrap_or(0.0);

        if !self.playback_frames.is_empty()
            && !matches!(
                self.playback_frames.last().map(|f| &f.data),
                Some(DemoFrameData::NextSection)
            )
        {
            self.playback_frames.push(DemoFrame {
                frame_type_raw: 5,
                time: last_t,
                frame: self.frame_counter,
                data: DemoFrameData::NextSection,
            });
        }

        let mut directory = Vec::new();
        if !self.signon_frames.is_empty() {
            if !matches!(
                self.signon_frames.last().map(|f| &f.data),
                Some(DemoFrameData::NextSection)
            ) {
                let st = self.signon_frames.last().map(|f| f.time).unwrap_or(0.0);
                self.signon_frames.push(DemoFrame {
                    frame_type_raw: 5,
                    time: st,
                    frame: self.frame_counter,
                    data: DemoFrameData::NextSection,
                });
            }
            let signon_time = self.signon_frames.last().map(|f| f.time).unwrap_or(0.0);
            directory.push(DemoDirectoryEntry {
                entry_type: 0,
                description: "LOADING".into(),
                flags: 0,
                cd_track: 0,
                track_time: signon_time,
                frame_count: self.signon_frames.len() as i32,
                offset: 0,
                file_length: 0,
                frames: self.signon_frames,
            });
        }

        let play_frames = if self.playback_frames.is_empty() {
            vec![DemoFrame {
                frame_type_raw: 5,
                time: 0.0,
                frame: 0,
                data: DemoFrameData::NextSection,
            }]
        } else {
            self.playback_frames
        };
        directory.push(DemoDirectoryEntry {
            entry_type: 1,
            description: "Playback".into(),
            flags: 0,
            cd_track: 0,
            track_time: last_t,
            frame_count: play_frames.len() as i32,
            offset: 0,
            file_length: 0,
            frames: play_frames,
        });

        let demo = DemoFile {
            header: DemoHeader {
                demo_protocol: DEMO_PROTOCOL,
                net_protocol: self.net_protocol,
                map_name: self.map_name,
                game_dir: self.game_dir,
                map_crc: self.map_crc,
                directory_offset: 0,
            },
            directory,
        };
        write_demo(&demo)
    }
}

/// Queue of demo filenames for `startdemos` / `demos`.
#[derive(Debug, Default, Clone)]
pub struct DemoPlaylist {
    demos: Vec<String>,
    index: usize,
}

impl DemoPlaylist {
    pub fn start(&mut self, names: Vec<String>) -> Option<&str> {
        self.demos = names;
        self.index = 0;
        self.current()
    }

    pub fn current(&self) -> Option<&str> {
        self.demos.get(self.index).map(String::as_str)
    }

    pub fn advance(&mut self) -> Option<&str> {
        if self.demos.is_empty() {
            return None;
        }
        self.index = (self.index + 1) % self.demos.len();
        self.current()
    }

    pub fn clear(&mut self) {
        self.demos.clear();
        self.index = 0;
    }
}

/// Result summary of a `timedemo` unthrottled benchmark run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeDemoReport {
    pub frames: u64,
    pub elapsed_secs: f64,
    pub avg_fps: f64,
}

#[derive(Debug, Clone)]
struct TimelineFrame {
    time: f64,
    frame: DemoFrame,
}

#[derive(Debug, Clone)]
struct DemoSnapshotState {
    ctx: SvcParseContext,
    frames: ClientFrames,
    precache: PrecacheTables,
    fx: ClientEffects,
    latest_entities: BTreeMap<u16, GoldSrcEntityState>,
    server_info: Option<ServerInfoMsg>,
    movevars: Option<MoveVarsMsg>,
    client_data: Option<GoldSrcClientData>,
    weapon_data: BTreeMap<u8, GoldSrcWeaponData>,
    userinfos: BTreeMap<u8, String>,
    view_angles: Option<Vec3>,
    view_entity: Option<u16>,
    latest_cmd: Option<DemoUserCmd>,
    demo_client_data: Option<DemoClientData>,
    cursor: usize,
    playback_time: f64,
    finished: bool,
}

impl Default for DemoSnapshotState {
    fn default() -> Self {
        Self {
            ctx: SvcParseContext::new(),
            frames: ClientFrames::new(),
            precache: PrecacheTables::default(),
            fx: ClientEffects::default(),
            latest_entities: BTreeMap::new(),
            server_info: None,
            movevars: None,
            client_data: None,
            weapon_data: BTreeMap::new(),
            userinfos: BTreeMap::new(),
            view_angles: None,
            view_entity: None,
            latest_cmd: None,
            demo_client_data: None,
            cursor: 0,
            playback_time: 0.0,
            finished: false,
        }
    }
}

/// Complete platform-free GoldSrc `.dem` player with speed control, `timedemo`, and seeking.
pub struct DemoPlayer {
    demo: DemoFile,
    timeline: Vec<TimelineFrame>,
    state: DemoSnapshotState,
    keyframes: Vec<DemoSnapshotState>,
    fx_world: Box<dyn FxWorld>,
    paused: bool,
    speed: f32,
    total_duration: f64,
    console_lines: VecDeque<String>,
    pending_view_angles: Vec<ViewAngleUpdate>,
    timedemo_mode: bool,
    timedemo_frames: u64,
    timedemo_elapsed: f64,
    /// `dem_forcehltv`: the demo plays as an HLTV (spectator) demo.
    hltv: Option<HltvCamera>,
}

/// The spectator camera of a demo played in HLTV mode (`DemoPlayer.dll` forcehltv: the demo
/// server is told to treat the demo as an HLTV one, so the viewer is a spectator).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HltvCamera {
    /// `OBS_*` main mode: 1 chase locked, 2 chase free, 3 roaming, 4 in eye, 5 map free, 6 map chase.
    pub mode: i32,
    /// Entity number followed (0 until a player is chosen).
    pub target: u16,
    /// Roaming (`OBS_ROAMING`) position and velocity of the free camera.
    pub free_origin: Vec3,
    pub free_velocity: Vec3,
}

impl Default for HltvCamera {
    fn default() -> Self {
        Self {
            mode: 2,
            target: 0,
            free_origin: Vec3::ZERO,
            free_velocity: Vec3::ZERO,
        }
    }
}

fn make_fx_env<'a>(
    precache: &'a PrecacheTables,
    latest_entities: &'a BTreeMap<u16, GoldSrcEntityState>,
    server_info: Option<&'a ServerInfoMsg>,
    client_data: Option<&'a GoldSrcClientData>,
    world: &'a dyn FxWorld,
    time: f64,
) -> FxEnv<'a> {
    let mut env = FxEnv::new(time, precache, latest_entities, world);
    env.max_clients = server_info.map(|i| u16::from(i.max_clients)).unwrap_or(32);
    env.local_player = server_info
        .map(|i| u16::from(i.player_slot) + 1)
        .unwrap_or(0);
    // Demo playback replays server sound packets directly without local movement prediction.
    env.prediction_active = false;
    if let Some(cd) = client_data {
        env.local_origin = cd.origin;
        env.local_view_ofs = cd.view_ofs;
        env.local_velocity = cd.velocity;
    }
    env
}

impl DemoPlayer {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ProtoError> {
        let demo = parse_demo(bytes)?;
        let mut signon_frames = Vec::new();
        let mut raw_timeline = Vec::new();
        for entry in &demo.directory {
            if entry.entry_type == 0 {
                signon_frames.extend(entry.frames.iter().cloned());
            } else {
                raw_timeline.extend(entry.frames.iter().cloned());
            }
        }
        if raw_timeline.is_empty() && !signon_frames.is_empty() {
            raw_timeline = std::mem::take(&mut signon_frames);
        }

        let base_t = raw_timeline
            .iter()
            .filter(|f| !matches!(f.data, DemoFrameData::NextSection))
            .map(|f| f64::from(f.time))
            .filter(|t| t.is_finite())
            .min_by(|a, b| a.total_cmp(b))
            .unwrap_or(0.0);

        let mut timeline = Vec::with_capacity(raw_timeline.len());
        let mut max_t = 0.0f64;
        for f in raw_timeline {
            let t = if f.time.is_finite() {
                (f64::from(f.time) - base_t).max(0.0)
            } else {
                max_t
            };
            max_t = max_t.max(t);
            timeline.push(TimelineFrame { time: t, frame: f });
        }

        let mut player = Self {
            demo,
            timeline,
            state: DemoSnapshotState::default(),
            keyframes: Vec::new(),
            fx_world: Box::new(NoWorld),
            paused: false,
            speed: 1.0,
            total_duration: max_t,
            console_lines: VecDeque::new(),
            pending_view_angles: Vec::new(),
            timedemo_mode: false,
            timedemo_frames: 0,
            timedemo_elapsed: 0.0,
            hltv: None,
        };

        for f in &signon_frames {
            if !matches!(f.data, DemoFrameData::NextSection) {
                player.apply_demo_frame(f, 0.0, false);
            }
        }
        player.state.finished = false;
        player.keyframes.push(player.state.clone());
        Ok(player)
    }

    pub fn set_fx_world(&mut self, world: Box<dyn FxWorld>) {
        self.fx_world = world;
    }

    pub fn header(&self) -> &DemoHeader {
        &self.demo.header
    }

    pub fn map_name(&self) -> &str {
        if let Some(info) = &self.state.server_info {
            &info.map_path
        } else {
            &self.demo.header.map_name
        }
    }

    /// Whether the demo plays in HLTV (spectator) mode.
    pub fn force_hltv(&self) -> bool {
        self.hltv.is_some()
    }

    /// `dem_forcehltv` as the demo loads: spectator camera (chase free) instead of the
    /// recorded player's own view.
    pub fn set_force_hltv(&mut self, force: bool) {
        if force != self.hltv.is_some() {
            self.hltv = force.then(HltvCamera::default);
        }
    }

    pub fn hltv_camera(&self) -> Option<HltvCamera> {
        self.hltv
    }

    /// The player entities (1..=maxclients) in the latest entity update, in order.
    pub fn hltv_players(&self) -> Vec<u16> {
        let max = self
            .state
            .server_info
            .as_ref()
            .map_or(32, |i| u16::from(i.max_clients));
        self.state
            .latest_entities
            .keys()
            .copied()
            .filter(|&n| n >= 1 && n <= max)
            .collect()
    }

    /// The entity the camera follows: the chosen one while it is still around, else the first
    /// player.
    pub fn hltv_target(&self) -> Option<u16> {
        let cam = self.hltv?;
        let players = self.hltv_players();
        if players.contains(&cam.target) {
            Some(cam.target)
        } else {
            players.first().copied()
        }
    }

    /// `specmode N`: an `OBS_*` main mode (1..=6).
    pub fn hltv_set_mode(&mut self, mode: i32) -> bool {
        if self.hltv.is_none() || !(1..=6).contains(&mode) {
            return false;
        }
        // Roaming starts where the camera was looking from.
        let start = self.hltv_client_data().map(|cd| cd.origin);
        if let Some(cam) = self.hltv.as_mut() {
            if mode == 3 && cam.mode != 3 {
                cam.free_origin = start.unwrap_or(cam.free_origin);
                cam.free_velocity = Vec3::ZERO;
            }
            cam.mode = mode;
        }
        true
    }

    /// One movement command of the HLTV free camera (`OBS_ROAMING`): the retail spectator
    /// flight (`PM_SpectatorMove`, shared with the server and the client prediction in
    /// `cs-pm`) driven by the `+forward/+back/+moveleft/+moveright/+moveup/+movedown` command,
    /// at `sv_spectatormaxspeed`, with the demo's movevars. Does nothing in any other mode.
    pub fn hltv_fly(&mut self, cmd: &cs_proto48::delta::GoldSrcUserCmd) {
        let Some(cam) = self.hltv.as_mut() else {
            return;
        };
        if cam.mode != 3 {
            return;
        }
        let mv = self.state.movevars.as_ref();
        let params = cs_pm::pm::RoamParams {
            fmove: cmd.forwardmove,
            smove: cmd.sidemove,
            upmove: cmd.upmove,
            frametime: f32::from(cmd.msec) / 1000.0,
            friction: mv.map_or(4.0, |m| m.friction),
            stopspeed: mv.map_or(75.0, |m| m.stopspeed),
            accelerate: mv.map_or(5.0, |m| m.accelerate),
            spectatormaxspeed: mv.map_or(500.0, |m| m.spectatormaxspeed),
        };
        let (mut forward, mut right, _) = crate::events::angle_vectors(cmd.viewangles);
        cs_pm::pm::spectator_roam(
            &mut cam.free_origin,
            &mut cam.free_velocity,
            &mut forward,
            &mut right,
            &params,
        );
    }

    /// `follownext` / `followprev`: the next or previous player.
    pub fn hltv_follow(&mut self, forward: bool) {
        let players = self.hltv_players();
        let Some(cur) = self.hltv_target() else {
            return;
        };
        let Some(i) = players.iter().position(|&n| n == cur) else {
            return;
        };
        let len = players.len();
        let next = if forward {
            (i + 1) % len
        } else {
            (i + len - 1) % len
        };
        if let Some(cam) = self.hltv.as_mut() {
            cam.target = players[next];
        }
    }

    /// The stringcmds a spectator sends (`specmode N`, `follownext [1]`, `followprev`,
    /// `follow <name>`), answered by the demo itself since no server is there.
    pub fn hltv_command(&mut self, cmd: &str) -> bool {
        if self.hltv.is_none() {
            return false;
        }
        let mut words = cmd.split_whitespace();
        match words.next().map(str::to_ascii_lowercase).as_deref() {
            Some("specmode") => words
                .next()
                .and_then(|m| m.parse::<i32>().ok())
                .is_some_and(|m| self.hltv_set_mode(m)),
            Some("follownext") => {
                // `follownext 1` goes backwards (ReGameDLL `follownext <prev>`).
                let prev = words
                    .next()
                    .and_then(|w| w.parse::<i32>().ok())
                    .unwrap_or(0)
                    != 0;
                self.hltv_follow(!prev);
                true
            }
            Some("followprev") => {
                self.hltv_follow(false);
                true
            }
            Some("follow") => {
                let name = words.collect::<Vec<_>>().join(" ");
                let slot = self.state.userinfos.iter().find_map(|(&slot, info)| {
                    let trimmed = info.strip_prefix('\\').unwrap_or(info);
                    let mut parts = trimmed.split('\\');
                    while let Some(k) = parts.next() {
                        let v = parts.next().unwrap_or("");
                        if k.eq_ignore_ascii_case("name") {
                            return v.eq_ignore_ascii_case(&name).then_some(slot);
                        }
                    }
                    None
                });
                match slot {
                    Some(slot) if self.hltv_players().contains(&(u16::from(slot) + 1)) => {
                        if let Some(cam) = self.hltv.as_mut() {
                            cam.target = u16::from(slot) + 1;
                        }
                        true
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The `clientdata` the spectator view is built from (`iuser1` = mode, `iuser2` = target,
    /// not alive, positioned on the followed entity): `None` when the demo is not in HLTV mode.
    pub fn hltv_client_data(&self) -> Option<GoldSrcClientData> {
        let cam = self.hltv?;
        let mut cd = self.state.client_data.clone().unwrap_or_default();
        cd.iuser1 = cam.mode;
        let target = self.hltv_target();
        cd.iuser2 = target.map_or(0, i32::from);
        cd.deadflag = 0;
        cd.health = 0.0;
        cd.punchangle = Vec3::ZERO;
        cd.viewmodel = 0;
        cd.weaponanim = 0;
        if cd.view_ofs == Vec3::ZERO {
            cd.view_ofs = Vec3::new(0.0, 0.0, 17.0);
        }
        if cam.mode == 3 {
            cd.origin = cam.free_origin;
        } else if let Some(e) = target.and_then(|t| self.state.latest_entities.get(&t)) {
            cd.origin = e.origin;
        }
        Some(cd)
    }

    /// `dem_save`: the demo as `HLDEMO` bytes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ProtoError> {
        write_demo(&self.demo)
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn speed(&self) -> f32 {
        self.speed
    }

    pub fn set_speed(&mut self, speed: f32) {
        if speed.is_finite() {
            self.speed = speed.clamp(0.1, 8.0);
        }
    }

    pub fn current_time(&self) -> f64 {
        self.state.playback_time
    }

    pub fn total_duration(&self) -> f64 {
        self.total_duration
    }

    pub fn cursor(&self) -> usize {
        self.state.cursor
    }

    pub fn total_frames(&self) -> usize {
        self.timeline.len()
    }

    pub fn is_finished(&self) -> bool {
        self.state.finished
    }

    pub fn start_timedemo(&mut self) {
        self.timedemo_mode = true;
        self.timedemo_frames = 0;
        self.timedemo_elapsed = 0.0;
        self.paused = false;
    }

    pub fn is_timedemo(&self) -> bool {
        self.timedemo_mode
    }

    /// Consumes the remainder of the demo at unthrottled speed (1 frame per tick) and returns
    /// timing metrics.
    pub fn run_timedemo_all(&mut self, synthetic_dt_per_frame: f64) -> TimeDemoReport {
        self.start_timedemo();
        let step = if synthetic_dt_per_frame.is_finite() && synthetic_dt_per_frame > 0.0 {
            synthetic_dt_per_frame
        } else {
            1.0 / 60.0
        };
        while !self.state.finished && self.state.cursor < self.timeline.len() {
            self.step_frame();
            self.timedemo_frames = self.timedemo_frames.saturating_add(1);
            self.timedemo_elapsed += step;
        }
        let elapsed = self.timedemo_elapsed.max(f64::EPSILON);
        TimeDemoReport {
            frames: self.timedemo_frames,
            elapsed_secs: self.timedemo_elapsed,
            avg_fps: (self.timedemo_frames as f64) / elapsed,
        }
    }

    /// Advances demo playback by `dt` real seconds (scaled by `speed`, no-op when `paused`).
    pub fn advance(&mut self, dt: f64) -> Vec<FiredEvent> {
        if self.paused || self.state.finished || !dt.is_finite() || dt <= 0.0 {
            return Vec::new();
        }
        if self.timedemo_mode {
            let events = self.step_frame();
            self.timedemo_frames = self.timedemo_frames.saturating_add(1);
            self.timedemo_elapsed += dt;
            return events;
        }
        let scaled = dt * f64::from(self.speed);
        let target = (self.state.playback_time + scaled).min(self.total_duration + 0.001);
        while self.state.cursor < self.timeline.len() {
            let frame_time = self.timeline[self.state.cursor].time;
            if frame_time > target {
                break;
            }
            let frame = self.timeline[self.state.cursor].frame.clone();
            self.state.playback_time = frame_time;
            self.apply_demo_frame(&frame, frame_time, true);
            self.state.cursor += 1;
            self.maybe_store_keyframe();
        }
        self.state.playback_time = target;
        if self.state.cursor >= self.timeline.len() {
            self.state.finished = true;
        }
        self.state.frames.advance(scaled);
        self.update_effects(target)
    }

    /// Advances playback by exactly one demo frame.
    pub fn step_frame(&mut self) -> Vec<FiredEvent> {
        if self.state.cursor >= self.timeline.len() {
            self.state.finished = true;
            return Vec::new();
        }
        let entry = self.timeline[self.state.cursor].clone();
        let dt = (entry.time - self.state.playback_time).max(0.0);
        self.state.playback_time = entry.time;
        self.apply_demo_frame(&entry.frame, entry.time, true);
        self.state.cursor += 1;
        if self.state.cursor >= self.timeline.len() {
            self.state.finished = true;
        }
        self.maybe_store_keyframe();
        self.state.frames.advance(dt.max(1.0 / 100.0));
        self.update_effects(entry.time)
    }

    /// Seeks forward or backward to `target_secs` using the nearest preceding keyframe.
    pub fn seek(&mut self, target_secs: f64) {
        let clamped = if target_secs.is_finite() {
            target_secs.clamp(0.0, self.total_duration)
        } else {
            0.0
        };
        let kf = self
            .keyframes
            .iter()
            .rfind(|k| k.playback_time <= clamped)
            .cloned()
            .unwrap_or_else(|| self.keyframes[0].clone());
        self.state = kf;
        while self.state.cursor < self.timeline.len() {
            let ft = self.timeline[self.state.cursor].time;
            if ft > clamped {
                break;
            }
            let frame = self.timeline[self.state.cursor].frame.clone();
            self.state.playback_time = ft;
            self.apply_demo_frame(&frame, ft, false);
            self.state.cursor += 1;
            self.maybe_store_keyframe();
        }
        self.state.playback_time = clamped;
        self.state.finished = self.state.cursor >= self.timeline.len();
    }

    fn maybe_store_keyframe(&mut self) {
        let last_t = self
            .keyframes
            .last()
            .map(|k| k.playback_time)
            .unwrap_or(-10.0);
        if self.state.playback_time - last_t >= KEYFRAME_INTERVAL_SECS {
            self.keyframes.push(self.state.clone());
        }
    }

    fn update_effects(&mut self, now: f64) -> Vec<FiredEvent> {
        let gravity = self
            .state
            .movevars
            .as_ref()
            .map(|m| m.gravity)
            .unwrap_or(800.0);
        let env = make_fx_env(
            &self.state.precache,
            &self.state.latest_entities,
            self.state.server_info.as_ref(),
            self.state.client_data.as_ref(),
            self.fx_world.as_ref(),
            now,
        );
        self.state.fx.update(&env, gravity)
    }

    fn apply_demo_frame(&mut self, frame: &DemoFrame, now: f64, record_lines: bool) {
        match &frame.data {
            DemoFrameData::NetMsg(nm) => {
                self.state.view_angles = Some(nm.info.ref_params.viewangles);
                self.state.latest_cmd = Some(nm.info.cmd.clone());
                self.state.ctx.last_incoming_seq = nm.incoming_sequence as u8;
                let (msgs, _err) = parse_svc_stream_partial(&nm.msg, &mut self.state.ctx);
                let seq = u32::try_from(nm.incoming_sequence).unwrap_or(0);
                for msg in msgs {
                    self.handle_svc(msg, seq, now, record_lines);
                }
            }
            DemoFrameData::ConsoleCommand(cmd) => {
                if record_lines {
                    self.push_console_line(format!("] {cmd}"));
                }
            }
            DemoFrameData::ClientData(cd) => {
                self.state.demo_client_data = Some(*cd);
                self.state.view_angles = Some(cd.viewangles);
            }
            DemoFrameData::WeaponAnim { anim, body } => {
                let msg = SvcMessage::WeaponAnim {
                    anim: (*anim).clamp(0, 255) as u8,
                    body: (*body).clamp(0, 255) as u8,
                };
                self.handle_svc(msg, self.state.frames.parsecount, now, record_lines);
            }
            DemoFrameData::Sound {
                channel,
                sample,
                attenuation,
                volume,
                pitch,
                ..
            } => {
                if record_lines {
                    let name =
                        String::from_utf8_lossy(sample.split(|&b| b == 0).next().unwrap_or(sample))
                            .into_owned();
                    let origin = self
                        .state
                        .client_data
                        .as_ref()
                        .map(|c| c.origin)
                        .unwrap_or(Vec3::ZERO);
                    self.state
                        .fx
                        .sounds
                        .push(SoundCommand::Start(SoundStart::by_name(
                            &name,
                            0,
                            (*channel).clamp(0, 255) as u8,
                            origin,
                            volume.clamp(0.0, 1.0),
                            *attenuation,
                            (*pitch).clamp(2, 255) as u8,
                        )));
                }
            }
            DemoFrameData::Event(ev) => {
                let idx = u16::try_from(ev.index).unwrap_or(0);
                let is_decal_reset = self
                    .state
                    .precache
                    .event(idx)
                    .is_some_and(|n| n.eq_ignore_ascii_case("events/decal_reset.sc"));
                if is_decal_reset {
                    self.state.view_entity = None;
                }
                if idx != 0 && (record_lines || is_decal_reset) {
                    let args = EventArgs {
                        flags: ev.args.flags,
                        entindex: ev.args.entity_index,
                        origin: ev.args.origin,
                        angles: ev.args.angles,
                        ducking: ev.args.ducking,
                        fparam1: ev.args.fparam1,
                        fparam2: ev.args.fparam2,
                        iparam1: ev.args.iparam1,
                        iparam2: ev.args.iparam2,
                        bparam1: ev.args.bparam1,
                        bparam2: ev.args.bparam2,
                    };
                    let delay = if ev.delay.is_finite() {
                        ev.delay.max(0.0)
                    } else {
                        0.0
                    };
                    self.state.fx.events.queue(
                        ev.flags as u32,
                        idx,
                        delay,
                        now,
                        args,
                        ev.args.velocity,
                    );
                }
            }
            DemoFrameData::DemoStart | DemoFrameData::DemoBuffer(_) => {}
            DemoFrameData::NextSection => {
                self.state.finished = true;
            }
        }
    }

    fn handle_svc(
        &mut self,
        msg: SvcMessage,
        incoming_sequence: u32,
        now: f64,
        record_lines: bool,
    ) {
        let _ = self.state.frames.handle(
            &msg,
            &self.state.ctx,
            &self.state.precache,
            incoming_sequence,
            now,
        );
        if matches!(msg, SvcMessage::PacketEntities(_))
            && let Some(frame) = self.state.frames.current_frame()
        {
            self.state.latest_entities.clear();
            for fe in &frame.entities {
                self.state
                    .latest_entities
                    .insert(fe.state.number, fe.state.clone());
            }
        }

        let env = make_fx_env(
            &self.state.precache,
            &self.state.latest_entities,
            self.state.server_info.as_ref(),
            self.state.client_data.as_ref(),
            self.fx_world.as_ref(),
            now,
        );
        self.state.fx.handle(&msg, &env);

        match msg {
            SvcMessage::ServerInfo(info) => {
                self.state.precache.clear();
                self.state.userinfos.clear();
                self.state.latest_entities.clear();
                self.state.view_entity = None;
                self.state.server_info = Some(*info);
            }
            SvcMessage::SetView(ent) => {
                let local_ent = self
                    .state
                    .server_info
                    .as_ref()
                    .map(|i| u16::from(i.player_slot) + 1);
                self.state.view_entity = if ent == 0 || local_ent == Some(ent) {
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
                self.state.view_entity = None;
            }
            SvcMessage::NewMoveVars(mv) => {
                self.state.movevars = Some(*mv);
            }
            SvcMessage::ClientData { parsed, .. } => {
                self.state.client_data = Some(parsed);
            }
            SvcMessage::UpdateUserInfo { slot, userinfo, .. } => {
                if userinfo.is_empty() {
                    self.state.userinfos.remove(&slot);
                } else {
                    self.state.userinfos.insert(slot, userinfo);
                }
            }
            SvcMessage::ResourceList { resources, .. } => {
                self.state.precache.add(&resources);
            }
            SvcMessage::SetAngle(ang) => {
                self.state.view_angles = Some(ang);
                if record_lines {
                    self.pending_view_angles.push(ViewAngleUpdate::Set(ang));
                }
            }
            // `svc_addangle` turns the view by a yaw (`CL_ParseAddAngle`).
            SvcMessage::AddAngle(yaw) if yaw.is_finite() => {
                if let Some(angles) = self.state.view_angles.as_mut() {
                    angles.y += yaw;
                }
                if record_lines {
                    self.pending_view_angles.push(ViewAngleUpdate::AddYaw(yaw));
                }
            }
            // `svc_decalname`: the decal table entry the `Decal` messages refer to.
            SvcMessage::DecalName { index, name } => {
                self.state.precache.decals.insert(
                    u16::from(index),
                    crate::precache::PrecacheEntry {
                        name,
                        download_size: 0,
                        flags: 0,
                    },
                );
            }
            SvcMessage::Print(text) if record_lines => {
                self.push_console_line(text);
            }
            _ => {}
        }
    }

    fn push_console_line(&mut self, line: String) {
        while self.console_lines.len() >= MAX_DEMO_CONSOLE_LINES {
            self.console_lines.pop_front();
        }
        self.console_lines.push_back(line);
    }

    pub fn hud(&self) -> &HudState {
        &self.state.fx.hud
    }

    pub fn view_entity(&self) -> Option<u16> {
        self.state.view_entity
    }

    pub fn hud_mut(&mut self) -> &mut HudState {
        &mut self.state.fx.hud
    }

    pub fn frames(&self) -> &ClientFrames {
        &self.state.frames
    }

    pub fn frames_mut(&mut self) -> &mut ClientFrames {
        &mut self.state.frames
    }

    pub fn precache(&self) -> &PrecacheTables {
        &self.state.precache
    }

    pub fn fx(&self) -> &ClientEffects {
        &self.state.fx
    }

    pub fn fx_mut(&mut self) -> &mut ClientEffects {
        &mut self.state.fx
    }

    pub fn server_info(&self) -> Option<&ServerInfoMsg> {
        self.state.server_info.as_ref()
    }

    pub fn movevars(&self) -> Option<&MoveVarsMsg> {
        self.state.movevars.as_ref()
    }

    pub fn client_data(&self) -> Option<&GoldSrcClientData> {
        self.state.client_data.as_ref()
    }

    pub fn weapon_data(&self) -> &BTreeMap<u8, GoldSrcWeaponData> {
        &self.state.weapon_data
    }

    pub fn userinfos(&self) -> &BTreeMap<u8, String> {
        &self.state.userinfos
    }

    pub fn view_angles(&self) -> Option<Vec3> {
        self.state.view_angles
    }

    pub fn demo_client_data(&self) -> Option<DemoClientData> {
        self.state.demo_client_data
    }

    pub fn take_console_lines(&mut self) -> Vec<String> {
        self.console_lines.drain(..).collect()
    }

    pub fn take_sounds(&mut self) -> Vec<SoundCommand> {
        self.state.fx.sounds.drain()
    }

    /// Server-forced view changes (`svc_setangle`, `svc_addangle`) since the last call.
    pub fn take_view_angle_updates(&mut self) -> Vec<ViewAngleUpdate> {
        std::mem::take(&mut self.pending_view_angles)
    }

    /// The absolute angles of [`Self::take_view_angle_updates`] only.
    pub fn take_view_angles(&mut self) -> Vec<Vec3> {
        self.take_view_angle_updates()
            .into_iter()
            .filter_map(|u| match u {
                ViewAngleUpdate::Set(a) => Some(a),
                ViewAngleUpdate::AddYaw(_) => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_proto48::bitbuf::MsgWriter;
    use cs_proto48::messages::{
        write_svc_print, write_svc_serverinfo, write_svc_setangle, write_svc_time,
    };

    #[test]
    fn recorder_and_player_support_playback_timedemo_and_rewind_seek() {
        let mut rec = DemoRecorder::new("de_dust2", "cstrike", 0xABCD_1234, 48);

        let mut sw = MsgWriter::new();
        write_svc_serverinfo(
            &mut sw,
            &ServerInfoMsg {
                protocol: 48,
                spawn_count: 1,
                map_crc: 0xABCD_1234,
                client_dll_md5: [0; 16],
                max_clients: 16,
                player_slot: 0,
                is_deathmatch: true,
                game_dir: "cstrike".into(),
                hostname: "DemoTest".into(),
                map_path: "maps/de_dust2.bsp".into(),
                map_cycle: String::new(),
                vac_secure: false,
            },
        );
        rec.record_svc_packet(10.0, true, sw.as_slice(), DemoNetMsgInfo::default(), [1; 7]);
        rec.mark_signon_complete(10.05);

        for i in 0..=6 {
            let t = 11.0 + (i as f64) * 1.0;
            let mut pw = MsgWriter::new();
            write_svc_time(&mut pw, (i + 1) as f32);
            write_svc_setangle(&mut pw, Vec3::new(0.0, (i as f32) * 30.0, 0.0));
            write_svc_print(&mut pw, &format!("tick {i}\n"));
            let mut info = DemoNetMsgInfo::default();
            info.ref_params.viewangles = Vec3::new(0.0, (i as f32) * 30.0, 0.0);
            rec.record_svc_packet(t, false, pw.as_slice(), info, [i + 2; 7]);
        }

        let dem_bytes = rec.finish().unwrap();
        let mut player = DemoPlayer::from_bytes(&dem_bytes).unwrap();
        assert_eq!(player.map_name(), "maps/de_dust2.bsp");
        assert!(player.total_duration() >= 5.9);

        player.advance(3.2);
        let t_mid = player.current_time();
        assert!((3.1..=3.5).contains(&t_mid));
        assert!((player.view_angles().unwrap().y - 90.0).abs() < 0.01);

        // Seek backward to 1.2s -> must rewind viewangles back to ~30 deg (16-bit wire angle).
        player.seek(1.2);
        assert!((player.current_time() - 1.2).abs() < 1e-6);
        assert!((player.view_angles().unwrap().y - 30.0).abs() < 0.01);

        // TimeDemo runs remainder unthrottled to finish.
        let report = player.run_timedemo_all(1.0 / 100.0);
        assert!(report.frames >= 4);
        assert!(report.avg_fps > 10.0);
        assert!(player.is_finished());
    }

    #[test]
    fn gap_160_demo_playback_accumulates_every_additive_view_turn() {
        // `svc_addangle` after `svc_setangle`, twice: the playback view is the sum and the
        // session gets the updates in order (`Set`, `AddYaw`, `AddYaw`) so the shell can turn
        // the camera the same way.
        let mut rec = DemoRecorder::new("de_dust2", "cstrike", 1, 48);
        let mut sw = MsgWriter::new();
        write_svc_serverinfo(
            &mut sw,
            &ServerInfoMsg {
                protocol: 48,
                spawn_count: 1,
                map_crc: 1,
                client_dll_md5: [0; 16],
                max_clients: 1,
                player_slot: 0,
                is_deathmatch: false,
                game_dir: "cstrike".into(),
                hostname: "t".into(),
                map_path: "maps/de_dust2.bsp".into(),
                map_cycle: String::new(),
                vac_secure: false,
            },
        );
        rec.record_svc_packet(1.0, true, sw.as_slice(), DemoNetMsgInfo::default(), [1; 7]);
        rec.mark_signon_complete(1.05);
        let mut pw = MsgWriter::new();
        write_svc_setangle(&mut pw, Vec3::new(0.0, 100.0, 0.0));
        cs_proto48::messages::write_svc_addangle(&mut pw, 15.0);
        cs_proto48::messages::write_svc_addangle(&mut pw, -40.0);
        rec.record_svc_packet(2.0, false, pw.as_slice(), DemoNetMsgInfo::default(), [2; 7]);
        let mut player = DemoPlayer::from_bytes(&rec.finish().unwrap()).unwrap();
        player.advance(1.0);
        assert!((player.view_angles().unwrap().y - 75.0).abs() < 0.2);
        let updates = player.take_view_angle_updates();
        assert_eq!(updates.len(), 3);
        assert!(matches!(updates[0], ViewAngleUpdate::Set(_)));
        let yaws: Vec<f32> = updates
            .iter()
            .filter_map(|u| match u {
                ViewAngleUpdate::AddYaw(y) => Some(*y),
                _ => None,
            })
            .collect();
        assert_eq!(yaws.len(), 2);
        assert!((yaws[0] - 15.0).abs() < 0.01 && (yaws[1] + 40.0).abs() < 0.01);
    }

    #[test]
    fn gap_121_playback_applies_addangle_and_decalname() {
        let mut rec = DemoRecorder::new("de_dust2", "cstrike", 1, 48);
        let mut sw = MsgWriter::new();
        write_svc_serverinfo(
            &mut sw,
            &ServerInfoMsg {
                protocol: 48,
                spawn_count: 1,
                map_crc: 1,
                client_dll_md5: [0; 16],
                max_clients: 16,
                player_slot: 0,
                is_deathmatch: true,
                game_dir: "cstrike".into(),
                hostname: "t".into(),
                map_path: "maps/de_dust2.bsp".into(),
                map_cycle: String::new(),
                vac_secure: false,
            },
        );
        rec.record_svc_packet(1.0, true, sw.as_slice(), DemoNetMsgInfo::default(), [1; 7]);
        rec.mark_signon_complete(1.05);
        let mut pw = MsgWriter::new();
        write_svc_setangle(&mut pw, Vec3::new(0.0, 10.0, 0.0));
        cs_proto48::messages::write_svc_addangle(&mut pw, 30.0);
        let mut decal = vec![cs_proto48::messages::svc::DECALNAME, 7];
        decal.extend_from_slice(b"{shot1\0");
        pw.write_bytes(&decal);
        rec.record_svc_packet(2.0, false, pw.as_slice(), DemoNetMsgInfo::default(), [2; 7]);
        let mut player = DemoPlayer::from_bytes(&rec.finish().unwrap()).unwrap();
        player.advance(1.0);
        assert!((player.view_angles().unwrap().y - 40.0).abs() < 0.1);
        let updates = player.take_view_angle_updates();
        assert_eq!(updates.len(), 2);
        assert!(matches!(updates[0], ViewAngleUpdate::Set(_)));
        let ViewAngleUpdate::AddYaw(yaw) = updates[1] else {
            panic!("second update is the additive yaw");
        };
        assert!((yaw - 30.0).abs() < 0.01);
        assert_eq!(
            player.precache().decals.get(&7).map(|e| e.name.as_str()),
            Some("{shot1")
        );
    }

    #[test]
    fn gap_121_dem_save_roundtrips_and_dem_forcehltv_is_held_by_the_player() {
        let mut rec = DemoRecorder::new("de_dust2", "cstrike", 1, 48);
        let mut sw = MsgWriter::new();
        write_svc_serverinfo(
            &mut sw,
            &ServerInfoMsg {
                protocol: 48,
                spawn_count: 1,
                map_crc: 1,
                client_dll_md5: [0; 16],
                max_clients: 16,
                player_slot: 0,
                is_deathmatch: true,
                game_dir: "cstrike".into(),
                hostname: "t".into(),
                map_path: "maps/de_dust2.bsp".into(),
                map_cycle: String::new(),
                vac_secure: false,
            },
        );
        rec.record_svc_packet(1.0, true, sw.as_slice(), DemoNetMsgInfo::default(), [1; 7]);
        rec.mark_signon_complete(1.05);
        let mut pw = MsgWriter::new();
        write_svc_print(&mut pw, "hello\n");
        rec.record_svc_packet(2.0, false, pw.as_slice(), DemoNetMsgInfo::default(), [2; 7]);
        let mut player = DemoPlayer::from_bytes(&rec.finish().unwrap()).unwrap();
        assert!(!player.force_hltv());
        player.set_force_hltv(true);
        assert!(player.force_hltv());
        let saved = player.to_bytes().expect("dem_save bytes");
        let again = DemoPlayer::from_bytes(&saved).expect("the saved demo plays");
        assert_eq!(again.map_name(), "maps/de_dust2.bsp");
        assert!((again.total_duration() - player.total_duration()).abs() < 1e-6);
    }

    fn gap121_hltv_player() -> DemoPlayer {
        let mut rec = DemoRecorder::new("de_dust2", "cstrike", 1, 48);
        let mut sw = MsgWriter::new();
        write_svc_serverinfo(
            &mut sw,
            &ServerInfoMsg {
                protocol: 48,
                spawn_count: 1,
                map_crc: 1,
                client_dll_md5: [0; 16],
                max_clients: 16,
                player_slot: 0,
                is_deathmatch: true,
                game_dir: "cstrike".into(),
                hostname: "t".into(),
                map_path: "maps/de_dust2.bsp".into(),
                map_cycle: String::new(),
                vac_secure: false,
            },
        );
        rec.record_svc_packet(1.0, true, sw.as_slice(), DemoNetMsgInfo::default(), [1; 7]);
        rec.mark_signon_complete(1.05);
        let mut pw = MsgWriter::new();
        write_svc_print(&mut pw, "x\n");
        rec.record_svc_packet(2.0, false, pw.as_slice(), DemoNetMsgInfo::default(), [2; 7]);
        let mut player = DemoPlayer::from_bytes(&rec.finish().unwrap()).unwrap();
        for (n, x) in [(1u16, 10.0f32), (3, 30.0), (5, 50.0), (40, 400.0)] {
            player.state.latest_entities.insert(
                n,
                GoldSrcEntityState {
                    number: n,
                    origin: Vec3::new(x, 0.0, 0.0),
                    ..Default::default()
                },
            );
        }
        player
    }

    #[test]
    fn gap_121_forcehltv_off_keeps_the_recorded_players_own_view() {
        let mut player = gap121_hltv_player();
        assert!(!player.force_hltv());
        assert!(player.hltv_client_data().is_none());
        assert!(!player.hltv_command("specmode 4"));
    }

    #[test]
    fn gap_121_forcehltv_makes_a_spectator_camera_over_the_recorded_players() {
        let mut player = gap121_hltv_player();
        player.set_force_hltv(true);
        // Only player entities (1..=maxclients) can be followed, not entity 40.
        assert_eq!(player.hltv_players(), vec![1, 3, 5]);
        let cd = player.hltv_client_data().expect("spectator clientdata");
        // Chase free on the first player, not alive (iuser1 != 0), positioned on the target.
        assert_eq!((cd.iuser1, cd.iuser2), (2, 1));
        assert_eq!(cd.origin, Vec3::new(10.0, 0.0, 0.0));
        assert_eq!(cd.health, 0.0);

        // follownext walks the players and wraps; `follownext 1` goes back.
        assert!(player.hltv_command("follownext"));
        assert_eq!(player.hltv_target(), Some(3));
        assert!(player.hltv_command("follownext"));
        assert!(player.hltv_command("follownext"));
        assert_eq!(player.hltv_target(), Some(1));
        assert!(player.hltv_command("follownext 1"));
        assert_eq!(player.hltv_target(), Some(5));

        // specmode: in eye, roaming, and an invalid mode is refused.
        assert!(player.hltv_command("specmode 4"));
        assert_eq!(player.hltv_client_data().unwrap().iuser1, 4);
        assert!(player.hltv_command("specmode 3"));
        assert_eq!(player.hltv_camera().unwrap().mode, 3);
        assert!(!player.hltv_command("specmode 9"));
        assert_eq!(player.hltv_camera().unwrap().mode, 3);

        // A target that left the frame falls back to the first player.
        player.state.latest_entities.remove(&5);
        assert_eq!(player.hltv_target(), Some(1));
    }

    #[test]
    fn gap_121_forcehltv_follow_by_name_uses_the_recorded_userinfo() {
        let mut player = gap121_hltv_player();
        player.set_force_hltv(true);
        // Slot 2 is entity 3.
        player
            .state
            .userinfos
            .insert(2, "\\name\\Alice\\model\\gign".to_string());
        assert!(player.hltv_command("follow alice"));
        assert_eq!(player.hltv_target(), Some(3));
        assert!(!player.hltv_command("follow nobody"));
    }

    #[test]
    fn gap_121_forcehltv_roaming_flies_on_the_movement_commands() {
        use cs_proto48::delta::GoldSrcUserCmd;
        let mut player = gap121_hltv_player();
        player.set_force_hltv(true);
        let cmd = |fwd: f32, side: f32, up: f32, yaw: f32| GoldSrcUserCmd {
            msec: 10,
            forwardmove: fwd,
            sidemove: side,
            upmove: up,
            viewangles: Vec3::new(0.0, yaw, 0.0),
            ..Default::default()
        };
        // Not roaming: movement commands do nothing (chase camera sits on its target).
        player.hltv_fly(&cmd(400.0, 0.0, 0.0, 0.0));
        assert_eq!(
            player.hltv_client_data().unwrap().origin,
            Vec3::new(10.0, 0.0, 0.0)
        );

        // Roaming starts where the chase camera was and flies with +forward along the view.
        assert!(player.hltv_command("specmode 3"));
        let start = player.hltv_client_data().unwrap().origin;
        assert_eq!(start, Vec3::new(10.0, 0.0, 0.0));
        for _ in 0..50 {
            player.hltv_fly(&cmd(400.0, 0.0, 0.0, 90.0));
        }
        let o = player.hltv_client_data().unwrap().origin;
        assert!(o.y > start.y + 20.0, "flew along +y (yaw 90): {o:?}");
        assert!((o.x - start.x).abs() < 1.0 && (o.z - start.z).abs() < 1.0);
        // Speed is capped at the movevars' spectator max speed (default 500 u/s).
        let v = player.hltv_camera().unwrap().free_velocity.length();
        assert!(v <= 500.0 + 1.0, "{v}");

        // +moveup climbs, +moveleft strafes against the right vector.
        let before = player.hltv_client_data().unwrap().origin;
        for _ in 0..20 {
            player.hltv_fly(&cmd(0.0, 0.0, 400.0, 0.0));
        }
        assert!(player.hltv_client_data().unwrap().origin.z > before.z + 5.0);

        // Friction brings the camera to rest when the keys are released.
        for _ in 0..600 {
            player.hltv_fly(&cmd(0.0, 0.0, 0.0, 0.0));
        }
        assert_eq!(player.hltv_camera().unwrap().free_velocity, Vec3::ZERO);

        // Leaving and re-entering roaming restarts at the followed player, not the old spot.
        assert!(player.hltv_command("specmode 2"));
        assert_eq!(
            player.hltv_client_data().unwrap().origin,
            Vec3::new(10.0, 0.0, 0.0)
        );
    }
}
