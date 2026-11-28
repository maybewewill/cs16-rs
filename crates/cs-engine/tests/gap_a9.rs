//! Batch A9 behavioural regression tests in `cs-engine` pinned against retail CS 1.6 Build 10210
//! (`swds.dll`, `hw.dll`):
//! - GAP-005: `EntVars::clbasevelocity` (`edict + 0xb8`) cleared and captured from `basevelocity`
//!   around `SV_CheckMovingGround` (`swds.dll:0x1021b443..0x1021b6a6`).
//! - GAP-008: `ServerConfig::default().build == 10210`, retail `sv_maxupdaterate == 30.0`
//!   (`swds.dll:0x10312b7c`, `hw.dll:0x1031cbac`), caller-modified cvars not clobbered by
//!   `Server::new`, rate pacing, and `sendinfo_time` (1.0s) broadcast throttling.
//! - GAP-038: real wall-clock HL log timestamps (`L MM/DD/YYYY - HH:MM:SS:`), `logs/LMMDDNNN.log`
//!   creation/rotation/closing, `mp_logfile`, `writeid`/`writeip` disk writes skipping temporary
//!   bans and enforcing `.cfg` extension (`swds.dll:0x102021a0`, `0x1020e510`, `0x1020e630`).
//! - GAP-230: `fullupdate` requires `ClientState::Active`, enforces `0.45s` per-client cooldown on
//!   `sv_time`, resends `svc_updateuserinfo` for all clients, and forwards to `GameDll::client_command`
//!   (`swds.dll:0x1021af40..0x1021b043`).
//! - GAP-254: RCON `challenges` and `failures` keyed by base IP, `failures` bounded to 32 entries
//!   evicting oldest (`swds.dll:0x1020421f`), empty RCON commands & replies emit 0 packets, and
//!   RCON bans integrate with `SV_FilterPacket` / `sv_filterban`.
//! - GAP-255: `SV_Physics_Toss` uses `overbounce = 1.0` (`swds.dll:0x102123fc`), zeroes both
//!   `velocity` and `avelocity` on flat landing (`swds.dll:0x1021256a..0x102125ca`), and does not
//!   leave `-basevelocity` when landing on a `func_conveyor`.
//! - GAP-272: `*hltv` proxies (and singleplayer) are exempt from `mp_consistency`
//!   (`swds.dll:0x1021cb10..0x1021cb6a`), and precached resource file sizes are cached per map
//!   (`spawn_count`) instead of re-reading every file on every join.
//! - GAP-295: `Server::console_command` splits `;`/newlines and strips `//` comments outside quotes,
//!   and `parse_rcon_datagram` preserves quotes in commands when the password is unquoted
//!   (`swds.dll:0x1020b1bf..0x1020b223`).

#![forbid(unsafe_code)]

mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Harness, TestGame};
use cs_assets::bsp::{BspMap, BspModel, ClipNode, Leaf, LightmapAtlas, Node, Plane};
use cs_cvar::CVarRegistry;
use cs_engine::consts::{
    FL_CONVEYOR, FL_ONGROUND, MOVETYPE_PUSH, MOVETYPE_TOSS, SOLID_BBOX, SOLID_BSP,
};
use cs_engine::downloads::{ConsistencyRule, RES_CHECKFILE};
use cs_engine::rcon::{
    MAX_RCON_FAILURE_ENTRIES, RconDatagram, RconDecision, RconPolicy, RconState, encode_rcon_reply,
    parse_rcon_datagram,
};
use cs_engine::{ConsoleOutcome, EdictId, Server, ServerConfig, ServerFileProvider, ServerMap};
use cs_probe::{ProbeClient, ProbeState};
use cs_proto48::crypto::md5_digest;
use cs_proto48::delta::{DeltaRegistry, GoldSrcUserCmd};
use cs_proto48::handshake::{
    OobPacket, encode_challenge_rcon, encode_getchallenge, encode_rcon, parse_oob_packet,
};
use cs_proto48::messages::SvcMessage;
use cs_transport::{LoopbackEndpoint, PacketTransport, PeerAddr, TransportError};
use glam::Vec3;

type Probe = ProbeClient<LoopbackEndpoint>;

fn joined(h: &mut Harness, name: &str, others: &mut [&mut Probe]) -> Probe {
    let mut probe = h.add_probe(name);
    for _ in 0..300 {
        let mut all: Vec<&mut Probe> = others.iter_mut().map(|p| &mut **p).collect();
        all.push(&mut probe);
        h.step(&mut all, 1);
        if probe.state() == &ProbeState::InGame {
            return probe;
        }
    }
    panic!("{name} did not reach InGame: {:?}", probe.state());
}

fn out(h: &mut Harness, line: &str) -> String {
    match h.server.console_command(line) {
        ConsoleOutcome::Output(text) => text,
        other => panic!("{line:?}: expected Output, got {other:?}"),
    }
}

fn udp(ip: [u8; 4], port: u16) -> PeerAddr {
    PeerAddr::Udp(SocketAddr::from((ip, port)))
}

#[derive(Default)]
struct Scripted {
    inbox: Vec<(PeerAddr, Vec<u8>)>,
    sent: Vec<(PeerAddr, Vec<u8>)>,
}

impl Scripted {
    fn run(&mut self, h: &mut Harness, from: PeerAddr, pkt: &[u8]) -> Vec<(PeerAddr, Vec<u8>)> {
        self.inbox.push((from, pkt.to_vec()));
        self.sent.clear();
        h.now += 0.05;
        h.server.frame(self, h.now);
        std::mem::take(&mut self.sent)
    }
}

impl PacketTransport for Scripted {
    fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
        if self.inbox.is_empty() {
            None
        } else {
            Some(self.inbox.remove(0))
        }
    }

    fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), TransportError> {
        self.sent.push((to, data.to_vec()));
        Ok(())
    }
}

fn print_text(raw: &[u8]) -> Option<String> {
    match parse_oob_packet(raw).ok()? {
        OobPacket::A2aPrint(s) => Some(s),
        _ => None,
    }
}

/// Synthetic BSP with world floor at `z = 0`, vertical wall at `x = 128`, and submodel `*1`
/// box `[-64..64, -64..64, -16..16]` for testing `MOVETYPE_TOSS` collisions & conveyors.
fn floor_wall_and_brush_map() -> ServerMap {
    const SOLID: i32 = -2;
    const EMPTY: i32 = -1;
    let mut planes = Vec::new();
    let mut nodes = Vec::new();
    let mut clipnodes = Vec::new();

    let mut add_plane = |axis: usize, dist: f32| -> usize {
        let mut normal = Vec3::ZERO;
        normal[axis] = 1.0;
        planes.push(Plane {
            normal,
            dist,
            plane_type: axis as i32,
        });
        planes.len() - 1
    };

    // World: empty where z >= 0 && x <= 128; solid below z = 0 OR beyond x = 128.
    let p_floor = add_plane(2, 0.0);
    let p_wall = add_plane(0, 128.0);
    // Node tree: if x >= 128 -> SOLID (leaf 0, child -1), else check z >= 0 -> EMPTY (-2) / SOLID (-1).
    let n_floor = nodes.len() as i16;
    nodes.push(Node {
        plane: p_floor as u32,
        children: [-2, -1],
        mins: [0; 3],
        maxs: [0; 3],
        first_face: 0,
        num_faces: 0,
    });
    let w_node = nodes.len() as i32;
    nodes.push(Node {
        plane: p_wall as u32,
        children: [-1, n_floor],
        mins: [0; 3],
        maxs: [0; 3],
        first_face: 0,
        num_faces: 0,
    });
    let c_floor = clipnodes.len() as i16;
    clipnodes.push(ClipNode {
        plane: p_floor as i32,
        children: [EMPTY as i16, SOLID as i16],
    });
    let w_clip = clipnodes.len() as i32;
    clipnodes.push(ClipNode {
        plane: p_wall as i32,
        children: [SOLID as i16, c_floor],
    });
    let world_model = BspModel {
        mins: Vec3::splat(-4096.0),
        maxs: Vec3::splat(4096.0),
        origin: Vec3::ZERO,
        head_nodes: [w_node, w_clip, w_clip, w_clip],
        vis_leafs: 1,
        first_face: 0,
        num_faces: 0,
    };

    // Submodel `*1`: box [-64..64, -64..64, -16..16].
    let mins = Vec3::new(-64.0, -64.0, -16.0);
    let maxs = Vec3::new(64.0, 64.0, 16.0);
    let p_x0 = add_plane(0, mins.x);
    let p_x1 = add_plane(0, maxs.x);
    let p_y0 = add_plane(1, mins.y);
    let p_y1 = add_plane(1, maxs.y);
    let p_z0 = add_plane(2, mins.z);
    let p_z1 = add_plane(2, maxs.z);

    let emit_box_nodes = |nodes: &mut Vec<Node>| -> i32 {
        let z1 = nodes.len() as i16;
        nodes.push(Node {
            plane: p_z1 as u32,
            children: [-2, -1],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        });
        let z0 = nodes.len() as i16;
        nodes.push(Node {
            plane: p_z0 as u32,
            children: [z1, -2],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        });
        let y1 = nodes.len() as i16;
        nodes.push(Node {
            plane: p_y1 as u32,
            children: [-2, z0],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        });
        let y0 = nodes.len() as i16;
        nodes.push(Node {
            plane: p_y0 as u32,
            children: [y1, -2],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        });
        let x1 = nodes.len() as i16;
        nodes.push(Node {
            plane: p_x1 as u32,
            children: [-2, y0],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        });
        let x0 = nodes.len() as i16;
        nodes.push(Node {
            plane: p_x0 as u32,
            children: [x1, -2],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        });
        i32::from(x0)
    };
    let emit_box_clip = |clipnodes: &mut Vec<ClipNode>| -> i32 {
        let z1 = clipnodes.len() as i16;
        clipnodes.push(ClipNode {
            plane: p_z1 as i32,
            children: [EMPTY as i16, SOLID as i16],
        });
        let z0 = clipnodes.len() as i16;
        clipnodes.push(ClipNode {
            plane: p_z0 as i32,
            children: [z1, EMPTY as i16],
        });
        let y1 = clipnodes.len() as i16;
        clipnodes.push(ClipNode {
            plane: p_y1 as i32,
            children: [EMPTY as i16, z0],
        });
        let y0 = clipnodes.len() as i16;
        clipnodes.push(ClipNode {
            plane: p_y0 as i32,
            children: [y1, EMPTY as i16],
        });
        let x1 = clipnodes.len() as i16;
        clipnodes.push(ClipNode {
            plane: p_x1 as i32,
            children: [EMPTY as i16, y0],
        });
        let x0 = clipnodes.len() as i16;
        clipnodes.push(ClipNode {
            plane: p_x0 as i32,
            children: [x1, EMPTY as i16],
        });
        i32::from(x0)
    };
    let b_node = emit_box_nodes(&mut nodes);
    let b_clip = emit_box_clip(&mut clipnodes);
    let brush_model = BspModel {
        mins,
        maxs,
        origin: Vec3::ZERO,
        head_nodes: [b_node, b_clip, b_clip, b_clip],
        vis_leafs: 1,
        first_face: 0,
        num_faces: 0,
    };

    let make_leaf = |contents: i32| Leaf {
        contents,
        vis_offset: -1,
        mins: [0; 3],
        maxs: [0; 3],
        first_mark_surface: 0,
        num_mark_surfaces: 0,
        ambient_levels: [0; 4],
    };
    let bsp = BspMap {
        name: "gap255".into(),
        skyname: String::new(),
        entities: Vec::new(),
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
        leafs: vec![make_leaf(SOLID), make_leaf(EMPTY)],
        mark_surfaces: Vec::new(),
        edges: Vec::new(),
        surf_edges: Vec::new(),
        models: vec![world_model, brush_model],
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
    };
    let mut raw = vec![0u8; 4 + 15 * 8];
    raw[..4].copy_from_slice(&30i32.to_le_bytes());
    ServerMap::from_bsp("gap255", &raw, Arc::new(bsp)).expect("valid synthetic BSP")
}

/// GAP-005: `SV_RunCmd` clears `clbasevelocity`, runs `SV_CheckMovingGround`, and captures
/// non-zero `basevelocity` into `clbasevelocity` on every command in a multi-cmd batch.
#[test]
fn gap_005_clbasevelocity_captured_before_pm_and_cleared_without_basevel() {
    let mut h = Harness::new(2);
    let mut p = joined(&mut h, "ConveyorRunner", &mut []);

    let observed = Rc::new(RefCell::new(Vec::<(Vec3, Vec3)>::new()));
    let sink = Rc::clone(&observed);
    h.server.game_mut().usercmd_hook.set(move |eng, slot| {
        let player = eng.client_edict(slot);
        let v = eng.ent(player).unwrap();
        sink.borrow_mut().push((v.basevelocity, v.clbasevelocity));
    });

    // Place a conveyor entity and stand the player on it.
    let conveyor_id = Rc::new(RefCell::new(None::<EdictId>));
    let conv_slot = Rc::clone(&conveyor_id);
    h.server.game_mut().act(move |eng| {
        let conv = eng.create_entity("func_conveyor").expect("conveyor");
        {
            let cv = eng.ent_mut(conv).unwrap();
            cv.flags |= FL_CONVEYOR;
            cv.movedir = Vec3::new(1.0, 0.0, 0.0);
            cv.speed = 180.0;
        }
        let player = eng.client_edict(0);
        {
            let pv = eng.ent_mut(player).unwrap();
            pv.flags |= FL_ONGROUND;
            pv.groundentity = Some(conv);
            pv.basevelocity = Vec3::ZERO;
            pv.clbasevelocity = Vec3::new(99.0, 99.0, 99.0);
        }
        *conv_slot.borrow_mut() = Some(conv);
    });
    h.step(&mut [&mut p], 1);
    observed.borrow_mut().clear();

    // Send 2 usercmds in a single client frame while standing on the conveyor.
    p.queue_cmd(GoldSrcUserCmd {
        msec: 10,
        ..Default::default()
    });
    p.queue_cmd(GoldSrcUserCmd {
        msec: 10,
        ..Default::default()
    });
    h.step(&mut [&mut p], 4);

    let samples = observed.borrow().clone();
    assert!(
        samples.len() >= 2,
        "expected >= 2 usercmds observed, got {samples:?}"
    );
    for (bv, clbv) in &samples {
        assert!(
            (*bv - Vec3::new(180.0, 0.0, 0.0)).length() < 0.01,
            "basevelocity should reflect conveyor: {bv:?}"
        );
        assert_eq!(
            *clbv, *bv,
            "clbasevelocity must capture basevelocity before PM_Move"
        );
    }

    // Step off the conveyor: clbasevelocity must clear back to Vec3::ZERO.
    h.server.game_mut().act(|eng| {
        let player = eng.client_edict(0);
        let pv = eng.ent_mut(player).unwrap();
        pv.flags &= !FL_ONGROUND;
        pv.groundentity = None;
        pv.basevelocity = Vec3::ZERO;
    });
    h.step(&mut [&mut p], 1);
    observed.borrow_mut().clear();

    p.queue_cmd(GoldSrcUserCmd {
        msec: 10,
        ..Default::default()
    });
    h.step(&mut [&mut p], 4);
    let after = observed.borrow().clone();
    assert!(!after.is_empty());
    assert_eq!(
        after.last().unwrap().1,
        Vec3::ZERO,
        "clbasevelocity must clear to ZERO when basevelocity is zero"
    );
}

/// GAP-008: `ServerConfig::default().build == 10210`, retail `sv_maxupdaterate == 30.0`,
/// `Server::new` preserves pre-set cvars when `ServerConfig` is default, and mid-game `setinfo`
/// respects `SENDINFO_INTERVAL_SECS` (1.0s).
#[test]
fn gap_008_default_build_10210_sv_maxupdaterate_not_clobbered_and_rate_pacing() {
    let default_cfg = ServerConfig::default();
    assert_eq!(default_cfg.build, 10210);
    assert_eq!(default_cfg.max_update_rate, 30);

    // Pre-set `+sv_maxupdaterate 100` and `+hostname` BEFORE `Server::new`: must NOT be overwritten.
    let mut cvars = CVarRegistry::new_with_defaults();
    assert_eq!(cvars.get_str("sv_maxupdaterate"), "30.0");
    cvars.set("sv_maxupdaterate", "100");
    cvars.set("hostname", "Custom Pre-Set HLDS");
    let srv = Server::new(
        ServerConfig::default(),
        ServerMap::stub("test"),
        TestGame::default(),
        DeltaRegistry::cs16_default(),
        cvars,
    );
    assert_eq!(srv.cvar_str("sv_maxupdaterate"), "100");
    assert_eq!(srv.config().max_update_rate, 100);
    assert_eq!(srv.hostname(), "Custom Pre-Set HLDS");

    // Explicit `ServerConfig` override still takes precedence over default cvars.
    let srv_override = Server::new(
        ServerConfig {
            max_update_rate: 60,
            hostname: "Explicit Config".into(),
            ..ServerConfig::default()
        },
        ServerMap::stub("test"),
        TestGame::default(),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    assert_eq!(srv_override.cvar_str("sv_maxupdaterate"), "60");
    assert_eq!(srv_override.config().max_update_rate, 60);
    assert_eq!(srv_override.hostname(), "Explicit Config");

    // Live probe receives `BUILD 10210 SERVER` signon banner, `version` prints build 10210,
    // and `sendinfo_time` throttles rapid setinfo updates.
    let mut h = Harness::new(4);
    assert!(
        out(&mut h, "version").contains("10210"),
        "version command must report build 10210"
    );
    let mut a = joined(&mut h, "Alpha", &mut []);
    let mut b = joined(&mut h, "Bravo", &mut [&mut a]);
    let has_build_banner = a
        .messages()
        .iter()
        .any(|m| matches!(m, SvcMessage::Print(s) if s.contains("BUILD 10210 SERVER")));
    assert!(
        has_build_banner,
        "signon banner must report BUILD 10210 SERVER"
    );

    // Let initial sendinfo_time expire (> 1.0s), then send two back-to-back setinfo changes.
    h.step(&mut [&mut a, &mut b], 120);
    b.clear_messages();
    a.send_stringcmd("setinfo topcolor 11");
    h.step(&mut [&mut a, &mut b], 5);
    let first_count = b
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::UpdateUserInfo { slot: 0, .. }))
        .count();
    assert_eq!(first_count, 1, "first setinfo must broadcast immediately");

    // Second change within 0.2s must be deferred until `sendinfo_time` (1.0s) elapses.
    b.clear_messages();
    a.send_stringcmd("setinfo topcolor 22");
    h.step(&mut [&mut a, &mut b], 20);
    let deferred = b
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::UpdateUserInfo { slot: 0, .. }))
        .count();
    assert_eq!(
        deferred, 0,
        "second setinfo within 1.0s must be deferred by sendinfo_time"
    );

    h.step(&mut [&mut a, &mut b], 100);
    let after_wait = b
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::UpdateUserInfo { slot: 0, .. }))
        .count();
    assert_eq!(
        after_wait, 1,
        "deferred setinfo must flush once 1.0s sendinfo_time elapses"
    );
}

/// GAP-038: real wall-clock timestamps (`L MM/DD/YYYY - HH:MM:SS:`), `logs/LMMDDNNN.log` creation
/// and sequential numbering, `mp_logfile 0`, `shutdown` closing log file, and `writeid`/`writeip`
/// persisting only permanent bans to disk with `.cfg` validation.
#[test]
fn gap_038_real_log_timestamps_mp_logfile_disk_files_and_writeid_writeip() {
    let unique = format!(
        "cs16_gap038_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(unique);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    let mut h = Harness::new(4);
    h.server.set_hpk_dir(root.clone());
    // 2024-11-28 12:10:45 UTC = 1_732_795_845.
    h.server
        .logger_mut()
        .set_unix_clock_base(Some(1_732_795_845));

    // `log on` creates `<root>/logs/L1128000.log` with real date/time header (not 01/01/1970).
    let on1 = out(&mut h, "log on");
    assert!(on1.contains("logs/L1128000.log"), "got: {on1}");
    let log0 = root.join("logs/L1128000.log");
    assert!(log0.is_file(), "expected {} on disk", log0.display());
    let contents0 = std::fs::read_to_string(&log0).unwrap();
    assert!(
        contents0
            .contains("L 11/28/2024 - 12:10:45: Log file started (file \"logs/L1128000.log\")"),
        "real timestamp header expected, got: {contents0:?}"
    );
    assert!(
        !contents0.contains("01/01/1970"),
        "must never hardcode 01/01/1970"
    );

    // `log off` appends `"Log file closed"`.
    let _ = out(&mut h, "log off");
    let contents0_closed = std::fs::read_to_string(&log0).unwrap();
    assert!(
        contents0_closed.contains("Log file closed"),
        "log off must write Log file closed: {contents0_closed:?}"
    );

    // Second `log on` opens sequential `L1128001.log`.
    let on2 = out(&mut h, "log on");
    assert!(on2.contains("logs/L1128001.log"), "got: {on2}");
    let log1 = root.join("logs/L1128001.log");
    assert!(log1.is_file());

    // `mp_logfile 0` disables disk log creation while still logging to history/console.
    let _ = out(&mut h, "log off");
    let _ = out(&mut h, "mp_logfile 0");
    let console_only = out(&mut h, "log on");
    assert!(
        console_only.contains("Server logging data to console."),
        "mp_logfile 0 must log to console only: {console_only:?}"
    );
    assert!(
        !root.join("logs/L1128002.log").exists(),
        "mp_logfile 0 must NOT create L1128002.log"
    );
    let _ = out(&mut h, "mp_logfile 1");
    let _ = out(&mut h, "log off");
    let _ = out(&mut h, "log on");
    let log2 = root.join("logs/L1128002.log");
    assert!(log2.is_file());

    // `writeid` writes only permanent bans (`0.00`) to `banned.cfg`, skipping timed bans.
    let _ = out(&mut h, "banid 0 STEAM_0:0:12345");
    let _ = out(&mut h, "banid 15 STEAM_0:0:99999");
    let wid = out(&mut h, "writeid");
    assert!(wid.contains("Writing banned.cfg."), "got: {wid:?}");
    let banned_cfg = std::fs::read_to_string(root.join("banned.cfg")).unwrap();
    assert!(
        banned_cfg.contains("banid 0.00 STEAM_0:0:12345"),
        "{banned_cfg:?}"
    );
    assert!(
        !banned_cfg.contains("STEAM_0:0:99999"),
        "temporary timed bans must not be written to banned.cfg: {banned_cfg:?}"
    );

    // `writeip` writes only permanent IP bans to `listip.cfg`, skipping timed bans.
    let _ = out(&mut h, "addip 0 198.51.100.42");
    let _ = out(&mut h, "addip 10 198.51.100.99");
    let wip = out(&mut h, "writeip");
    assert!(wip.contains("Writing listip.cfg."), "got: {wip:?}");
    let listip_cfg = std::fs::read_to_string(root.join("listip.cfg")).unwrap();
    assert!(
        listip_cfg.contains("addip 0.00 198.51.100.42"),
        "{listip_cfg:?}"
    );
    assert!(
        !listip_cfg.contains("198.51.100.99"),
        "temporary timed IP bans must not be written to listip.cfg: {listip_cfg:?}"
    );

    // Non-.cfg extension is rejected (`swds.dll:0x102be594`).
    let _ = out(&mut h, "bannedcfgfile pwned.txt");
    let bad_ext = out(&mut h, "writeid");
    assert!(
        bad_ext.contains("wrong file extension, must be .cfg"),
        "got: {bad_ext:?}"
    );

    // Server shutdown closes active log file cleanly.
    let mut net = Scripted::default();
    h.server.shutdown(&mut net, "test shutdown");
    let log2_final = std::fs::read_to_string(&log2).unwrap();
    assert!(
        log2_final.contains("Log file closed"),
        "shutdown must close active log file: {log2_final:?}"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// GAP-230: `fullupdate` requires `Active`, enforces `0.45s` cooldown on `sv_time`, resends
/// `svc_updateuserinfo` for all clients, and forwards to `GameDll::client_command`.
#[test]
fn gap_230_fullupdate_active_only_045s_cooldown_and_userinfo_refresh() {
    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "Alpha", &mut []);
    let mut b = joined(&mut h, "Bravo", &mut [&mut a]);

    // First fullupdate while Active: resends `svc_updateuserinfo` for both slots & forwards to game.
    a.clear_messages();
    h.server.game_mut().commands.clear();
    a.send_stringcmd("fullupdate");
    h.step(&mut [&mut a, &mut b], 5);

    let slots_refreshed: Vec<u8> = a
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::UpdateUserInfo { slot, .. } => Some(*slot),
            _ => None,
        })
        .collect();
    assert!(
        slots_refreshed.contains(&0) && slots_refreshed.contains(&1),
        "fullupdate must resend svc_updateuserinfo for all clients, got {slots_refreshed:?}"
    );
    assert!(
        h.server
            .game()
            .commands
            .iter()
            .any(|argv| argv.first().map(String::as_str) == Some("fullupdate")),
        "fullupdate must forward to GameDll::client_command"
    );

    // Second fullupdate 0.10s later (< 0.45s cooldown): must be ignored.
    a.clear_messages();
    h.server.game_mut().commands.clear();
    h.step(&mut [&mut a, &mut b], 5);
    a.send_stringcmd("fullupdate");
    h.step(&mut [&mut a, &mut b], 5);
    let spam_refreshes = a
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::UpdateUserInfo { .. }))
        .count();
    assert_eq!(
        spam_refreshes, 0,
        "fullupdate inside 0.45s cooldown must be ignored"
    );
    assert!(
        h.server.game().commands.is_empty(),
        "throttled fullupdate must not call GameDll::client_command"
    );

    // After > 0.45s total elapsed (another 45 frames = 0.45s), fullupdate succeeds again.
    h.step(&mut [&mut a, &mut b], 45);
    a.clear_messages();
    h.server.game_mut().commands.clear();
    a.send_stringcmd("fullupdate");
    h.step(&mut [&mut a, &mut b], 5);
    let after_cooldown: Vec<u8> = a
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::UpdateUserInfo { slot, .. } => Some(*slot),
            _ => None,
        })
        .collect();
    assert!(
        after_cooldown.contains(&0) && after_cooldown.contains(&1),
        "fullupdate after 0.45s cooldown must refresh userinfo again, got {after_cooldown:?}"
    );
    assert_eq!(h.server.game().commands.len(), 1);
}

/// GAP-254: RCON failure table bounded to 32 base IPs (evicting oldest), empty RCON command /
/// reply emits 0 packets, and RCON brute-force bans propagate into `SV_FilterPacket`.
#[test]
fn gap_254_rcon_base_ip_bounded_failures_filterban_and_empty_reply_ignored() {
    let mut rcon = RconState::new();
    let policy = RconPolicy::default();

    // 50 distinct source IPs fail RCON -> failure table stays bounded to 32 (`swds.dll:0x1020421f`).
    for i in 1..=50u8 {
        let addr = udp([198, 51, 100, i], 27005);
        let t = f64::from(i);
        let RconDecision::Reply(ch_pkts) =
            rcon.evaluate(addr, t, RconDatagram::ChallengeRequest, "secret", policy)
        else {
            panic!("expected challenge");
        };
        let OobPacket::S2cChallengeRcon(ch) = parse_oob_packet(&ch_pkts[0]).unwrap() else {
            panic!("expected S2cChallengeRcon");
        };
        let bad = RconDatagram::Command {
            challenge: ch,
            password: "wrong".into(),
            command: "status".into(),
        };
        let _ = rcon.evaluate(addr, t + 0.1, bad, "secret", policy);
    }
    assert_eq!(
        rcon.failure_entry_count(),
        MAX_RCON_FAILURE_ENTRIES,
        "RCON failure table must stay bounded to 32 base IP entries"
    );

    // Authenticated empty RCON command & empty reply emit 0 packets (`swds.dll:0x1020b1da`).
    let admin = udp([198, 51, 100, 200], 27005);
    let RconDecision::Reply(ch_pkts) = rcon.evaluate(
        admin,
        100.0,
        RconDatagram::ChallengeRequest,
        "secret",
        policy,
    ) else {
        panic!();
    };
    let OobPacket::S2cChallengeRcon(ch) = parse_oob_packet(&ch_pkts[0]).unwrap() else {
        panic!();
    };
    let empty_cmd = RconDatagram::Command {
        challenge: ch,
        password: "secret".into(),
        command: "   ".into(),
    };
    assert_eq!(
        rcon.evaluate(admin, 100.1, empty_cmd, "secret", policy),
        RconDecision::Reply(Vec::new()),
        "empty authenticated RCON command must send 0 packets"
    );
    assert!(
        encode_rcon_reply("").is_empty(),
        "encode_rcon_reply(\"\") must return 0 packets"
    );

    // Live server: 3 bad RCON passwords from rotating ports ban the IP in `self.bans` too, so
    // `SV_FilterPacket` blocks non-RCON traffic (`getchallenge`) from that IP immediately.
    let mut h = Harness::new(4);
    let mut net = Scripted::default();
    out(&mut h, "rcon_password topsecret");
    out(&mut h, "sv_rcon_maxfailures 3");
    out(&mut h, "sv_rcon_minfailures 3");
    out(&mut h, "sv_rcon_banpenalty 0");

    let attacker = [203, 0, 113, 7];
    for port in [4001u16, 4002, 4003] {
        let replies = net.run(&mut h, udp(attacker, port), &encode_challenge_rcon());
        let OobPacket::S2cChallengeRcon(ch) = parse_oob_packet(&replies[0].1).unwrap() else {
            panic!("expected challenge");
        };
        let _ = net.run(
            &mut h,
            udp(attacker, port + 100),
            &encode_rcon(ch, "wrong", "status"),
        );
    }
    assert!(
        h.server
            .bans_mut()
            .is_ip_banned(&udp(attacker, 4999), h.now),
        "RCON ban must propagate to Server BanList for SV_FilterPacket"
    );
    let filtered = net.run(&mut h, udp(attacker, 5555), &encode_getchallenge(true));
    assert!(
        print_text(&filtered[0].1).is_some_and(|t| t.contains("banned")),
        "SV_FilterPacket must drop subsequent getchallenge from RCON-banned IP: {filtered:?}"
    );
}

/// GAP-255: `SV_Physics_Toss` uses `overbounce = 1.0`, zeroes both `velocity` and `avelocity` on
/// flat floor landing, and carries entities on a `func_conveyor` without leaving `-basevelocity`.
#[test]
fn gap_255_physics_toss_overbounce_1_zero_avelocity_and_conveyor_carry() {
    let map = floor_wall_and_brush_map();
    let mut h = Harness::with_map(ServerConfig::default(), map, TestGame::default());

    let ids = Rc::new(RefCell::new(None::<(EdictId, EdictId, EdictId)>));
    let ids_slot = Rc::clone(&ids);
    h.server.game_mut().act(move |eng| {
        // 1) Entity thrown horizontally into vertical wall at x = 128 (`z = 200` well above floor).
        let wall_hit = eng.create_entity("toss_wall").unwrap();
        {
            let v = eng.ent_mut(wall_hit).unwrap();
            v.movetype = MOVETYPE_TOSS;
            v.solid = SOLID_BBOX;
            v.gravity = 0.0001; // near-zero gravity to isolate horizontal wall clip
            v.velocity = Vec3::new(400.0, 100.0, 0.0);
        }
        eng.set_size(wall_hit, Vec3::splat(-4.0), Vec3::splat(4.0));
        eng.set_origin(wall_hit, Vec3::new(122.0, 0.0, 200.0));

        // 2) Entity falling onto flat world floor at z = 0 with spin (`avelocity`).
        let floor_land = eng.create_entity("toss_floor").unwrap();
        {
            let v = eng.ent_mut(floor_land).unwrap();
            v.movetype = MOVETYPE_TOSS;
            v.solid = SOLID_BBOX;
            v.velocity = Vec3::new(50.0, 0.0, -200.0);
            v.avelocity = Vec3::new(120.0, 240.0, 360.0);
        }
        eng.set_size(floor_land, Vec3::splat(-4.0), Vec3::splat(4.0));
        eng.set_origin(floor_land, Vec3::new(-100.0, 0.0, 6.0));

        // 3) Brush conveyor (`*1`, top at z = 32) carrying a tossed item in +X.
        let conveyor = eng.create_entity("func_conveyor").unwrap();
        {
            let cv = eng.ent_mut(conveyor).unwrap();
            cv.solid = SOLID_BSP;
            cv.movetype = MOVETYPE_PUSH;
            cv.flags |= FL_CONVEYOR;
            cv.movedir = Vec3::new(1.0, 0.0, 0.0);
            cv.speed = 120.0;
        }
        assert!(eng.set_model(conveyor, "*1"));
        eng.set_origin(conveyor, Vec3::new(-200.0, 200.0, 16.0));

        let belt_item = eng.create_entity("toss_belt").unwrap();
        {
            let v = eng.ent_mut(belt_item).unwrap();
            v.movetype = MOVETYPE_TOSS;
            v.solid = SOLID_BBOX;
            v.velocity = Vec3::new(0.0, 0.0, -150.0);
            v.avelocity = Vec3::new(45.0, 90.0, 0.0);
            v.basevelocity = Vec3::new(120.0, 0.0, 0.0);
        }
        eng.set_size(belt_item, Vec3::splat(-4.0), Vec3::splat(4.0));
        eng.set_origin(belt_item, Vec3::new(-220.0, 200.0, 37.0));

        *ids_slot.borrow_mut() = Some((wall_hit, floor_land, belt_item));
    });

    h.step(&mut [], 2);
    let (wall_hit, floor_land, belt_item) = ids.borrow().expect("entities spawned");

    // 1) Overbounce 1.0 on vertical wall: velocity.x clips to 0.0 (slides along Y), never rebounds negative.
    let vw = &h.server.edicts().get(wall_hit).unwrap().vars;
    assert!(
        vw.velocity.x >= -0.01 && vw.velocity.x <= 0.01,
        "MOVETYPE_TOSS wall clip must use overbounce=1.0 (vx==0, no rebound), got {:?}",
        vw.velocity
    );
    assert!(
        vw.velocity.y > 50.0,
        "tangential Y velocity should slide along wall, got {:?}",
        vw.velocity
    );

    // Step 4 more frames so `floor_land` (starting at z=6.0) contacts the z=0 plane inside `fly_move`.
    h.step(&mut [], 4);

    // 2) Flat floor landing zeroes BOTH velocity AND avelocity.
    let vf = &h.server.edicts().get(floor_land).unwrap().vars;
    assert_ne!(vf.flags & FL_ONGROUND, 0, "entity must land on floor");
    assert_eq!(
        vf.velocity,
        Vec3::ZERO,
        "velocity must zero on toss landing"
    );
    assert_eq!(
        vf.avelocity,
        Vec3::ZERO,
        "avelocity must zero on toss landing"
    );

    // 3) Conveyor landing: velocity must NOT become `-120.0` (must be ~0), avelocity == 0,
    //    and entity must travel forward (+X) on the conveyor!
    let vb = &h.server.edicts().get(belt_item).unwrap().vars;
    assert!(
        vb.velocity.x >= -0.1,
        "conveyor landing must NOT leave -basevelocity in velocity.x, got {:?}",
        vb.velocity
    );
    assert_eq!(
        vb.avelocity,
        Vec3::ZERO,
        "avelocity must zero on conveyor landing"
    );
    assert!(
        vb.origin.x > -220.0,
        "item on conveyor must advance in +X, got origin {:?}",
        vb.origin
    );
}

struct CountingFiles {
    files: BTreeMap<String, Vec<u8>>,
    size_calls: Arc<AtomicUsize>,
    read_calls: Arc<AtomicUsize>,
}

impl ServerFileProvider for CountingFiles {
    fn read_file(&self, rel_path: &str) -> Option<Vec<u8>> {
        self.read_calls.fetch_add(1, Ordering::Relaxed);
        self.files.get(&rel_path.to_ascii_lowercase()).cloned()
    }

    fn file_size(&self, rel_path: &str) -> Option<u32> {
        self.size_calls.fetch_add(1, Ordering::Relaxed);
        self.files
            .get(&rel_path.to_ascii_lowercase())
            .map(|b| b.len() as u32)
    }
}

/// GAP-272: `*hltv` proxies are exempt from `mp_consistency` (`swds.dll:0x1021cb61`) and
/// precached resource file sizes are cached once per map (`spawn_count`).
#[test]
fn gap_272_hltv_proxy_exempt_from_consistency_and_file_sizes_cached() {
    let mut game = TestGame::default();
    game.precache_sounds.push("weapons/ak47-1.wav".into());
    let mut h = Harness::with_game(8, game);
    out(&mut h, "mp_consistency 1");
    out(&mut h, "sv_proxies 2");

    let wav_bytes = b"RIFF-fake-wav-payload".to_vec();
    let expected_md5 = md5_digest(&wav_bytes);
    let size_calls = Arc::new(AtomicUsize::new(0));
    let read_calls = Arc::new(AtomicUsize::new(0));
    let mut files = BTreeMap::new();
    files.insert("sound/weapons/ak47-1.wav".into(), wav_bytes);
    files.insert("maps/test.bsp".into(), vec![0u8; 256]);
    h.server.set_file_provider(Box::new(CountingFiles {
        files,
        size_calls: Arc::clone(&size_calls),
        read_calls: Arc::clone(&read_calls),
    }));
    h.server.set_consistency_rule(
        "sound/weapons/ak47-1.wav",
        ConsistencyRule::ExactFile { md5: expected_md5 },
    );

    // 1) HLTV proxy (`*hltv\1`) joins: gets 0 consistency indices, no RES_CHECKFILE, reaches InGame
    //    without sending `clc_fileconsistency`.
    let mut proxy = h.add_probe("HLTVProxy");
    proxy.set_userinfo("*hltv", "1");
    for _ in 0..300 {
        h.step(&mut [&mut proxy], 1);
        if proxy.state() == &ProbeState::InGame {
            break;
        }
    }
    assert_eq!(
        proxy.state(),
        &ProbeState::InGame,
        "HLTV proxy must reach InGame under mp_consistency 1 without clc_fileconsistency"
    );
    let proxy_reslist = proxy
        .messages()
        .iter()
        .find_map(|m| match m {
            SvcMessage::ResourceList {
                resources,
                consistency_indices,
            } => Some((resources.clone(), consistency_indices.clone())),
            _ => None,
        })
        .expect("proxy received svc_resourcelist");
    assert!(
        proxy_reslist.1.is_empty(),
        "HLTV proxy must receive 0 consistency indices, got {:?}",
        proxy_reslist.1
    );
    assert!(
        proxy_reslist
            .0
            .iter()
            .all(|r| (r.flags & RES_CHECKFILE) == 0),
        "HLTV proxy resources must not carry RES_CHECKFILE"
    );
    let calls_after_first_join = size_calls.load(Ordering::Relaxed);
    assert!(
        calls_after_first_join > 0,
        "first join must query file sizes"
    );
    assert_eq!(
        read_calls.load(Ordering::Relaxed),
        0,
        "sendres must use file_size(), not full read_file()"
    );

    // 2) Normal client joins: gets non-empty consistency indices AND ZERO additional file_size()
    //    calls (cached per map `spawn_count`).
    let mut p1 = h.add_probe("NormalPlayer1");
    let mut p2 = h.add_probe("NormalPlayer2");
    h.step(&mut [&mut proxy, &mut p1, &mut p2], 120);

    let p1_consistency = p1
        .messages()
        .iter()
        .find_map(|m| match m {
            SvcMessage::ResourceList {
                consistency_indices,
                ..
            } => Some(consistency_indices.clone()),
            _ => None,
        })
        .expect("p1 received svc_resourcelist");
    assert!(
        !p1_consistency.is_empty(),
        "normal player must still receive mp_consistency checks"
    );
    assert_eq!(
        size_calls.load(Ordering::Relaxed),
        calls_after_first_join,
        "subsequent joins on the same map must reuse cached resource sizes without re-statting"
    );
    assert_eq!(
        read_calls.load(Ordering::Relaxed),
        0,
        "normal joins must not call read_file() during sendres"
    );
}

/// GAP-295: `Server::console_command` splits `;`/newlines and strips `//` comments outside quotes,
/// and `parse_rcon_datagram` preserves quotes in the command when the password is unquoted.
#[test]
fn gap_295_console_semicolon_split_comments_quotes_and_rcon_unquoted_password() {
    let mut h = Harness::new(4);
    let combined = out(
        &mut h,
        "sv_gravity 400; mp_friendlyfire 1 // trailing comment\nhostname \"My; CS // 1.6\" ; echo done",
    );
    assert_eq!(h.server.cvar_str("sv_gravity"), "400");
    assert_eq!(h.server.cvar_str("mp_friendlyfire"), "1");
    assert_eq!(
        h.server.hostname(),
        "My; CS // 1.6",
        "semicolons and // inside quotes must be preserved"
    );
    assert!(combined.contains("done\n"), "got: {combined:?}");

    // Unquoted RCON password must preserve quotes in the trailing command (`swds.dll:0x1020b1bf`).
    let raw_unquoted = b"\xff\xff\xff\xffrcon 12345 secret hostname \"My CS 1.6 Server\"\n";
    let parsed = parse_rcon_datagram(raw_unquoted).expect("valid unquoted rcon packet");
    assert_eq!(
        parsed,
        RconDatagram::Command {
            challenge: 12345,
            password: "secret".into(),
            command: "hostname \"My CS 1.6 Server\"".into(),
        }
    );

    // End-to-end UDP RCON with unquoted password + quoted hostname + `;` second command.
    let mut net = Scripted::default();
    out(&mut h, "rcon_password secret");
    let admin = udp([198, 51, 100, 12], 27005);
    let replies = net.run(&mut h, admin, &encode_challenge_rcon());
    let OobPacket::S2cChallengeRcon(ch) = parse_oob_packet(&replies[0].1).unwrap() else {
        panic!("expected challenge");
    };
    let mut raw_cmd = Vec::from(&b"\xff\xff\xff\xff"[..]);
    raw_cmd.extend_from_slice(
        format!("rcon {ch} secret hostname \"Live RCON Server\"; sv_gravity 555\n").as_bytes(),
    );
    let _ = net.run(&mut h, admin, &raw_cmd);
    assert_eq!(h.server.hostname(), "Live RCON Server");
    assert_eq!(h.server.cvar_str("sv_gravity"), "555");
}
