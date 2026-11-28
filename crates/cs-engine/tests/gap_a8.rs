//! Batch A8 behavioural regression tests in `cs-engine` pinned against retail CS 1.6 Build 10210
//! (`swds.dll`, `hw.dll`):
//! - GAP-009 (INVALID): retail `SV_PushRotate` (`swds.dll 0x10212b90`, `SV_LinkEdict` at
//!   `0x10212cc6`, bounds check at `0x10212d50..0x10212dc8`; `hw.dll 0x102146d0`, `0x10214806`)
//!   relinks the pusher BEFORE reading `(absmin, absmax)`.
//! - GAP-011: `RES_CHECKFILE` is `0x80` (`swds.dll 0x1021cb9b`), not `0x08` (`RES_REQUESTED`);
//!   `custom.hpk` persistence and `hpklist`/`hpkextract`/`hpkremove`/`hpkval` console commands
//!   (`swds.dll 0x101c86f0`, `0x101c7e20`, `0x101c8e90`, `0x101c9690`).
//! - GAP-014: `FEV_NOTHOST` compares `active_cmd_slot` (`host_client`, `swds.dll 0x101e1233`)
//!   while `FEV_HOSTONLY` compares `client->edict == invoker` (`swds.dll 0x101e1250`).
//! - GAP-015: `echo`, `cvarlist`, `cmdlist`, `restart`, `serverinfo <k> <v>` (`swds.dll 0x1020c6e0`),
//!   real `stats` (`CPU`/`In`/`Out`/`FPS`, `swds.dll 0x101cd570`), and `exec`/`mapchangecfgfile`.
//! - GAP-234: `*hltv` connect validation (`0` normal player, `1` proxy with `"Proxy slots are full.\n"`,
//!   `3` rejected with `"Please connect to HLTV master proxy.\n"`, other rejected with
//!   `"Unknown HLTV client type.\n"`, `swds.dll 0x10205c62..0x10205d2e`, `0x102085a2..0x102085dc`).
//! - GAP-236: `MAX_RATE = 100_000` (`swds.dll 0x10208465`, `0x1020870b`), retail `sv_lan` /
//!   `sv_lan_rate` `> 1000.0` threshold (`swds.dll 0x101da674..0x101da6b1`,
//!   `hw.dll 0x101dd2e4..0x101dd321`), and player/bot `EntVars::colormap == slot + 1`.
//! - GAP-257: map CRC mismatch kicks `"Your map [<path>] differs from the server's.\n"` and
//!   `worldspawn` `cdAudioTrack` emits `svc_cdtrack`.
//! - GAP-273: `sv_lan` gates master heartbeats & challenge replies (`swds.dll 0x102155fc..0x102156d4`),
//!   `\version\1.1.2.7/Stdio\`, `\region\<sv_region>\`, and `\max\<sv_visiblemaxplayers>\`.

#![forbid(unsafe_code)]

mod common;

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::rc::Rc;

use common::{Harness, TestGame};
use cs_cvar::CVarRegistry;
use cs_engine::consts::{MOVETYPE_NONE, MOVETYPE_PUSH, MOVETYPE_WALK, SOLID_BBOX, SOLID_BSP};
use cs_engine::downloads::{
    ConsistencyRule, MAX_CUSTOM_SPRAY_BYTES, RES_CHECKFILE, RES_REQUESTED, attach_consistency_rules,
};
use cs_engine::event_flags::{FEV_HOSTONLY, FEV_NOTHOST};
use cs_engine::frame::{MAX_RATE, clamp_rate};
use cs_engine::{
    ClientState, ConsoleOutcome, Server, ServerConfig, ServerFileProvider, ServerMap, SignonStage,
};
use cs_probe::{ProbeClient, ProbeState};
use cs_proto48::crypto::{md5_digest, md5_digest_hex};
use cs_proto48::delta::DeltaRegistry;
use cs_proto48::event::WireEvent;
use cs_proto48::messages::{ResourceEntry, SvcMessage};
use cs_proto48::query::A2S_RULES;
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

fn events_of(p: &Probe) -> Vec<WireEvent> {
    p.messages()
        .iter()
        .flat_map(|m| match m {
            SvcMessage::Event(events) => events.clone(),
            _ => Vec::new(),
        })
        .collect()
}

fn make_spray_wad(tag: u8) -> Vec<u8> {
    let (width, height) = (32u32, 32u32);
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
    miptex[off0 as usize] = tag;
    let pal_hdr = off3 as usize + mip3;
    miptex[pal_hdr..pal_hdr + 2].copy_from_slice(&256u16.to_le_bytes());
    let last_rgb = pal_hdr + 2 + 255 * 3;
    miptex[last_rgb..last_rgb + 3].copy_from_slice(&[0, 0, 255]);

    let dir_off = 12 + miptex.len();
    let mut wad = Vec::with_capacity(dir_off + 32);
    wad.extend_from_slice(b"WAD3");
    wad.extend_from_slice(&1u32.to_le_bytes());
    wad.extend_from_slice(&(dir_off as u32).to_le_bytes());
    wad.extend_from_slice(&miptex);
    let mut dir = [0u8; 32];
    dir[0..4].copy_from_slice(&12u32.to_le_bytes());
    dir[4..8].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[8..12].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[12] = 0x43;
    dir[16..22].copy_from_slice(b"{logo\0");
    wad.extend_from_slice(&dir);
    wad
}

struct MemFiles(BTreeMap<String, Vec<u8>>);

impl ServerFileProvider for MemFiles {
    fn read_file(&self, rel_path: &str) -> Option<Vec<u8>> {
        self.0.get(&rel_path.to_ascii_lowercase()).cloned()
    }
}

#[derive(Default)]
struct RecordingTransport {
    incoming: Vec<(PeerAddr, Vec<u8>)>,
    sent: Vec<(PeerAddr, Vec<u8>)>,
}

impl PacketTransport for RecordingTransport {
    fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
        if self.incoming.is_empty() {
            None
        } else {
            Some(self.incoming.remove(0))
        }
    }

    fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), TransportError> {
        self.sent.push((to, data.to_vec()));
        Ok(())
    }
}

/// GAP-009 (INVALID): pins retail `swds.dll:0x10212b90` (`SV_LinkEdict` at `0x10212cc6` before
/// reading `pusher->v.absmin/absmax` at `0x10212d50..0x10212dc8`; `hw.dll:0x102146d0`, `0x10214806`).
#[test]
fn gap_009_push_rotate_relinks_before_bounds_check_matching_retail() {
    let mut h = Harness::new(2);
    let ids = Rc::new(RefCell::new(None));
    let ids_out = Rc::clone(&ids);

    h.server.game_mut().act(move |eng| {
        // Rotating SOLID_BSP bar: rotated cube at yaw=10° is [-65,65]^3, axis-aligned at yaw=0° is
        // [-65,-5,-33]..[65,5,33]. In one 0.01s frame at avelocity.y = -1000 deg/s it lands on 0°.
        let pusher = eng.create_entity("func_door_rotating").unwrap();
        {
            let v = eng.ent_mut(pusher).unwrap();
            v.solid = SOLID_BSP;
            v.movetype = MOVETYPE_PUSH;
            v.angles = Vec3::new(0.0, 10.0, 0.0);
            v.avelocity = Vec3::new(0.0, -1000.0, 0.0);
            v.ltime = 0.0;
            v.nextthink = 0.01;
        }
        eng.set_size(
            pusher,
            Vec3::new(-64.0, -4.0, -32.0),
            Vec3::new(64.0, 4.0, 32.0),
        );
        eng.set_origin(pusher, Vec3::ZERO);

        // Entity A at (0, 40, 0): inside pre-relink rotated cube (y <= 65) but OUTSIDE post-relink
        // axis-aligned box (y <= 5). Overlaps wall_a so SV_TestEntityPosition(A) is true.
        let wall_a = eng.create_entity("wall_a").unwrap();
        {
            let v = eng.ent_mut(wall_a).unwrap();
            v.solid = SOLID_BBOX;
            v.movetype = MOVETYPE_NONE;
        }
        eng.set_size(wall_a, Vec3::splat(-8.0), Vec3::splat(8.0));
        eng.set_origin(wall_a, Vec3::new(0.0, 40.0, 0.0));

        let ent_a = eng.create_entity("ent_a").unwrap();
        {
            let v = eng.ent_mut(ent_a).unwrap();
            v.solid = SOLID_BBOX;
            v.movetype = MOVETYPE_WALK;
        }
        eng.set_size(ent_a, Vec3::splat(-8.0), Vec3::splat(8.0));
        eng.set_origin(ent_a, Vec3::new(0.0, 40.0, 0.0));

        // Entity B at (20, 0, 0): INSIDE post-relink axis-aligned box. Barely overlaps wall_b at
        // y=14 (overlap 2 units); rotating -10° moves B to y=-3.47, clearing wall_b cleanly.
        let wall_b = eng.create_entity("wall_b").unwrap();
        {
            let v = eng.ent_mut(wall_b).unwrap();
            v.solid = SOLID_BBOX;
            v.movetype = MOVETYPE_NONE;
        }
        eng.set_size(wall_b, Vec3::splat(-8.0), Vec3::splat(8.0));
        eng.set_origin(wall_b, Vec3::new(20.0, 14.0, 0.0));

        let ent_b = eng.create_entity("ent_b").unwrap();
        {
            let v = eng.ent_mut(ent_b).unwrap();
            v.solid = SOLID_BBOX;
            v.movetype = MOVETYPE_WALK;
        }
        eng.set_size(ent_b, Vec3::splat(-8.0), Vec3::splat(8.0));
        eng.set_origin(ent_b, Vec3::new(20.0, 0.0, 0.0));

        *ids_out.borrow_mut() = Some((pusher, ent_a, ent_b));
    });

    // Step 1 frame: pusher rotates from yaw=10° to yaw=0°, relinking before bounds sweep.
    h.step(&mut [], 1);
    let (pusher, ent_a, ent_b) = ids.borrow().expect("entities spawned");
    let p_vars = &h.server.edicts().get(pusher).unwrap().vars;
    let a_vars = &h.server.edicts().get(ent_a).unwrap().vars;
    let b_vars = &h.server.edicts().get(ent_b).unwrap().vars;

    assert!(
        p_vars.angles.y.abs() < 1e-4,
        "pusher must reach yaw=0 without being blocked by ent_a; got {:?}",
        p_vars.angles
    );
    assert_eq!(
        a_vars.origin,
        Vec3::new(0.0, 40.0, 0.0),
        "ent_a outside post-relink axis-aligned box must NOT be swept"
    );
    assert_eq!(a_vars.angles.y, 0.0);
    assert!(
        b_vars.origin.y < -1.0 && (b_vars.angles.y + 10.0).abs() < 1e-3,
        "ent_b inside post-relink axis-aligned box MUST be swept and turned: origin={:?} angles={:?}",
        b_vars.origin,
        b_vars.angles
    );
}

/// GAP-011: `RES_CHECKFILE` is `0x80` (not `0x08` `RES_REQUESTED`) on the wire and in
/// `attach_consistency_rules`.
#[test]
fn gap_011_consistency_sets_res_checkfile_0x80_not_0x08() {
    let mut rules = BTreeMap::new();
    rules.insert(
        "models/p_ak47.mdl".into(),
        ConsistencyRule::ExactFile { md5: [0x5Au8; 16] },
    );
    let mut resources = vec![ResourceEntry {
        res_type: cs_engine::res_type::MODEL,
        filename: "models/p_ak47.mdl".into(),
        index: 1,
        download_size: 256,
        flags: 0,
        md5: None,
        reserved: None,
    }];
    let indices = attach_consistency_rules(&mut resources, &rules, 1);
    assert_eq!(indices, vec![0]);
    assert_eq!(RES_CHECKFILE, 0x80);
    assert_eq!(RES_REQUESTED, 0x08);
    assert_ne!(
        resources[0].flags & RES_CHECKFILE,
        0,
        "RES_CHECKFILE (0x80) must be set"
    );
    assert_eq!(
        resources[0].flags & RES_REQUESTED,
        0,
        "RES_REQUESTED (0x08) must NOT be set by consistency rules"
    );

    // Also verify end-to-end on the wire in `svc_resourcelist` sent during signon.
    let game = TestGame {
        precache_sounds: vec!["weapons/check_test.wav".into()],
        ..TestGame::default()
    };
    let mut h = Harness::with_game(2, game);
    h.server.set_consistency_rule(
        "sound/weapons/check_test.wav",
        ConsistencyRule::ExactFile { md5: [0x11; 16] },
    );
    let mut p = h.add_probe("Checker");
    h.step(&mut [&mut p], 80);
    let (res_list, consistency_indices) = p
        .messages()
        .iter()
        .find_map(|m| match m {
            SvcMessage::ResourceList {
                resources,
                consistency_indices,
            } => Some((resources.clone(), consistency_indices.clone())),
            _ => None,
        })
        .expect("probe received svc_resourcelist");
    let (idx, _entry) = res_list
        .iter()
        .enumerate()
        .find(|(_, r)| r.filename == "weapons/check_test.wav")
        .expect("weapons/check_test.wav in resource list");
    assert!(
        consistency_indices.contains(&(idx as u16)),
        "svc_resourcelist consistency bitfield must include index {idx}: {consistency_indices:?}"
    );
    let cached = &h.server.resource_cache()[idx];
    assert_eq!(
        cached.flags & RES_CHECKFILE,
        RES_CHECKFILE,
        "server resource_cache must carry RES_CHECKFILE (0x80): {cached:?}"
    );
    assert_eq!(
        cached.flags & RES_REQUESTED,
        0,
        "server resource_cache must NOT set RES_REQUESTED (0x08): {cached:?}"
    );
}

/// GAP-011: `custom.hpk` persistence across server restarts and `hpklist`/`hpkval`/
/// `hpkextract`/`hpkremove` console commands.
#[test]
fn gap_011_custom_hpk_persistence_and_hpk_console_commands() {
    let unique = format!(
        "cs16_gap011_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let dir = std::env::temp_dir().join(unique);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let hpk_path = dir.join("custom.hpk");

    let wad1 = make_spray_wad(1);
    let wad2 = make_spray_wad(2);
    let md5_1 = md5_digest(&wad1);
    let md5_2 = md5_digest(&wad2);
    let hex_1 = md5_digest_hex(&md5_1);
    let hex_2 = md5_digest_hex(&md5_2);

    // Server 1: register two sprays and persist to custom.hpk.
    let mut h1 = Harness::new(2);
    assert_eq!(h1.server.set_custom_hpk_path(hpk_path.clone()).unwrap(), 0);
    h1.server
        .customization_store_mut()
        .register_spray(0, Some(md5_1), wad1.clone(), MAX_CUSTOM_SPRAY_BYTES)
        .unwrap();
    h1.server
        .customization_store_mut()
        .register_spray(1, Some(md5_2), wad2.clone(), MAX_CUSTOM_SPRAY_BYTES)
        .unwrap();
    h1.server
        .customization_store()
        .save_hpk_file(&hpk_path, 4.0)
        .unwrap();
    assert!(hpk_path.exists(), "custom.hpk must be persisted to disk");

    // Server 2: fresh server loads both sprays back from custom.hpk automatically.
    let mut h2 = Harness::new(2);
    let loaded = h2.server.set_custom_hpk_path(hpk_path.clone()).unwrap();
    assert_eq!(loaded, 2);
    assert_eq!(
        h2.server.customization_store().get_spray(&md5_1),
        Some(wad1.as_slice())
    );
    assert_eq!(
        h2.server.customization_store().get_spray(&md5_2),
        Some(wad2.as_slice())
    );

    // `hpklist custom.hpk` (also works without `.hpk` extension).
    let list = out(&mut h2, "hpklist custom");
    assert!(list.contains("Contents for custom.hpk."), "{list}");
    assert!(list.contains("# of Entries:  2"), "{list}");
    assert!(list.contains(&hex_1) && list.contains(&hex_2), "{list}");
    assert!(list.contains("decal"), "{list}");

    // `hpkval custom.hpk` prints retail headers and validates both entries as OK.
    let val_ok = out(&mut h2, "hpkval custom.hpk");
    assert!(val_ok.contains("Validating custom.hpk."), "{val_ok}");
    assert!(val_ok.contains("# of Entries:  2\n"), "{val_ok}");
    assert!(
        val_ok.contains("# Type Size FileName : MD5 Hash\n"),
        "{val_ok}"
    );
    assert_eq!(val_ok.matches(" OK\n").count(), 2, "{val_ok}");

    // Retail open-failure and non-HPAK error messages across hpklist/hpkval/hpkextract.
    assert!(out(&mut h2, "hpklist missing.hpk").contains("ERROR: couldn't open missing.hpk.\n"));
    assert!(out(&mut h2, "hpkval missing.hpk").contains("ERROR: couldn't open missing.hpk.\n"));
    assert!(
        out(&mut h2, "hpkextract missing.hpk all").contains("ERROR: couldn't open missing.hpk.\n")
    );
    let bogus_path = dir.join("bogus.hpk");
    std::fs::write(&bogus_path, b"NOT_HPAK_DATA").unwrap();
    assert!(out(&mut h2, "hpkval bogus.hpk").contains("bogus.hpk is not an HPAK file\n"));
    assert!(out(&mut h2, "hpkextract bogus.hpk all").contains("bogus.hpk is not an HPAK file\n"));

    // Corrupt a payload byte in a copy and confirm `hpkval` detects MISMATCHED.
    let mut corrupt_bytes = std::fs::read(&hpk_path).unwrap();
    corrupt_bytes[16] ^= 0xFF;
    let corrupt_path = dir.join("corrupt.hpk");
    std::fs::write(&corrupt_path, &corrupt_bytes).unwrap();
    let val_bad = out(&mut h2, "hpkval corrupt.hpk");
    assert!(val_bad.contains("MISMATCHED"), "{val_bad}");

    // `hpkextract custom.hpk all` prints retail headers and writes hpklmps/lmp0000.wad & lmp0001.wad.
    let ext = out(&mut h2, "hpkextract custom.hpk all");
    assert!(
        ext.contains("Extracting all lumps from custom.hpk."),
        "{ext}"
    );
    assert!(ext.contains("# of Entries:  2\n"), "{ext}");
    assert!(ext.contains("# Type Size FileName : MD5 Hash\n"), "{ext}");
    let extracted0 = std::fs::read(dir.join("hpklmps/lmp0000.wad")).unwrap();
    let extracted1 = std::fs::read(dir.join("hpklmps/lmp0001.wad")).unwrap();
    assert_eq!(extracted0, wad1);
    assert_eq!(extracted1, wad2);

    // Single-index `hpkextract` uses 0-based index (`swds.dll:0x101c7e99`, `0x101c805b`),
    // prints 1-based `i + 1` (`0x101c80e4`), and writes `lmp%04i.wad` with 0-based `i`.
    let _ = std::fs::remove_dir_all(dir.join("hpklmps"));
    let ext0 = out(&mut h2, "hpkextract custom.hpk 0");
    assert!(
        ext0.contains("Extracting lump 0 from custom.hpk\n"),
        "{ext0}"
    );
    assert!(ext0.contains("Extracting 1:"), "{ext0}");
    assert_eq!(
        std::fs::read(dir.join("hpklmps/lmp0000.wad")).unwrap(),
        wad1
    );
    assert!(!dir.join("hpklmps/lmp0001.wad").exists());

    let _ = std::fs::remove_dir_all(dir.join("hpklmps"));
    let ext1 = out(&mut h2, "hpkextract custom.hpk 1");
    assert!(
        ext1.contains("Extracting lump 1 from custom.hpk\n"),
        "{ext1}"
    );
    assert!(ext1.contains("Extracting 2:"), "{ext1}");
    assert!(!dir.join("hpklmps/lmp0000.wad").exists());
    assert_eq!(
        std::fs::read(dir.join("hpklmps/lmp0001.wad")).unwrap(),
        wad2
    );

    let _ = std::fs::remove_dir_all(dir.join("hpklmps"));
    let ext_oor = out(&mut h2, "hpkextract custom.hpk 2");
    assert!(
        !ext_oor.contains("Extracting 1:") && !ext_oor.contains("Extracting 2:"),
        "{ext_oor}"
    );
    assert!(!dir.join("hpklmps/lmp0000.wad").exists());
    assert!(!dir.join("hpklmps/lmp0001.wad").exists());

    // `hpkremove custom.hpk 1` removes first entry; removing the final entry deletes custom.hpk.
    let rem1 = out(&mut h2, "hpkremove custom.hpk 1");
    assert!(rem1.contains("Removing !MD5"), "{rem1}");
    assert!(!h2.server.customization_store().contains_md5(&md5_1));
    assert!(h2.server.customization_store().contains_md5(&md5_2));
    assert!(hpk_path.exists());

    let rem_oor = out(&mut h2, "hpkremove custom.hpk 99");
    assert!(
        rem_oor.contains("Could not locate resource 99 in custom.hpk"),
        "{rem_oor}"
    );

    let rem_last = out(&mut h2, "hpkremove custom.hpk 1");
    assert!(
        rem_last.contains("Removing final lump from HPAK, deleting HPAK:"),
        "{rem_last}"
    );
    assert!(
        !hpk_path.exists(),
        "deleting final lump must delete custom.hpk"
    );
    assert_eq!(h2.server.customization_store().spray_count(), 0);

    let _ = std::fs::remove_dir_all(&dir);
}

/// GAP-014: `FEV_NOTHOST` skips `active_cmd_slot` (`host_client`, `swds.dll:0x101e1233`) rather
/// than deriving it from `invoker`, while `FEV_HOSTONLY` checks `client->edict == invoker`
/// (`swds.dll:0x101e1250`).
#[test]
fn gap_014_fev_nothost_uses_active_cmd_slot_and_hostonly_uses_invoker() {
    let game = TestGame {
        precache_events: vec!["events/ak47.sc".into(), "events/glock18.sc".into()],
        ..TestGame::default()
    };
    let mut h = Harness::with_game(4, game);
    let mut a = joined(&mut h, "A", &mut []);
    let mut b = joined(&mut h, "B", &mut [&mut a]);
    a.clear_messages();
    b.clear_messages();

    // 1) Inside `SV_RunCmd` for slot 0 (`active_cmd_slot == Some(0)`), fire `FEV_NOTHOST` with
    //    `invoker = slot 1` (distinct from active cmd slot). Slot 0 (cl_lw=1) must be skipped,
    //    while slot 1 (even though it is `invoker`) MUST receive it!
    let fired_cmd = Rc::new(Cell::new(false));
    let fc = fired_cmd.clone();
    h.server.game_mut().usercmd_hook.set(move |eng, slot| {
        if slot == 0 && !fc.get() {
            fc.set(true);
            let invoker = eng.client_edict(1);
            eng.playback_event(
                FEV_NOTHOST,
                Some(invoker),
                1,
                0.0,
                Vec3::ZERO,
                Vec3::ZERO,
                0.0,
                0.0,
                0,
                0,
                false,
                false,
            );
            // Also fire FEV_HOSTONLY with invoker = slot 1 while active_cmd_slot == Some(0):
            // retail `swds.dll:0x101e1250` checks `client->edict == invoker`, so ONLY slot 1 gets it.
            eng.playback_event(
                FEV_HOSTONLY,
                Some(invoker),
                2,
                0.0,
                Vec3::ZERO,
                Vec3::ZERO,
                0.0,
                0.0,
                0,
                0,
                false,
                false,
            );
        }
    });
    h.step(&mut [&mut a, &mut b], 30);
    assert!(fired_cmd.get(), "slot 0 usercmd must have executed");
    assert!(
        events_of(&a).is_empty(),
        "slot 0 (active_cmd_slot with cl_lw=1) must skip FEV_NOTHOST and not get slot-1 FEV_HOSTONLY: {:?}",
        events_of(&a)
    );
    let b_indices: Vec<u16> = events_of(&b).iter().map(|e| e.index).collect();
    assert_eq!(
        b_indices,
        vec![1, 2],
        "slot 1 must receive both event 1 (not active_cmd_slot) and event 2 (FEV_HOSTONLY invoker)"
    );

    // 2) Outside `SV_RunCmd` (during `start_frame`, `active_cmd_slot == None`), fire `FEV_NOTHOST`
    //    with `invoker = slot 0`. Because no client command is predicting this event, slot 0 MUST
    //    receive it!
    a.clear_messages();
    b.clear_messages();
    h.server.game_mut().act(|eng| {
        let invoker = eng.client_edict(0);
        eng.playback_event(
            FEV_NOTHOST,
            Some(invoker),
            1,
            0.0,
            Vec3::ZERO,
            Vec3::ZERO,
            0.0,
            0.0,
            0,
            0,
            false,
            false,
        );
    });
    h.step(&mut [&mut a, &mut b], 30);
    assert_eq!(
        events_of(&a).iter().map(|e| e.index).collect::<Vec<_>>(),
        vec![1],
        "slot 0 must receive FEV_NOTHOST fired outside SV_RunCmd"
    );
    assert_eq!(
        events_of(&b).iter().map(|e| e.index).collect::<Vec<_>>(),
        vec![1]
    );
}

/// GAP-015: `echo`, `cvarlist`, `cmdlist`, `restart`, `serverinfo <k> <v>`, real `stats`
/// bandwidth/FPS, and `exec` / `mapchangecfgfile`.
#[test]
fn gap_015_console_echo_cvarlist_cmdlist_restart_serverinfo_stats_exec() {
    let mut h = Harness::new(4);
    let mut cfg_files = BTreeMap::new();
    cfg_files.insert(
        "extra.cfg".into(),
        b"sv_gravity 550\necho loaded_from_cfg\n".to_vec(),
    );
    cfg_files.insert("mapchange.cfg".into(), b"sv_gravity 725\n".to_vec());
    h.server.set_file_provider(Box::new(MemFiles(cfg_files)));

    // `echo`
    assert_eq!(out(&mut h, "echo hello world"), "hello world\n");

    // `cvarlist`
    let cv_grav = out(&mut h, "cvarlist sv_grav");
    assert!(
        cv_grav.contains("sv_gravity") && cv_grav.contains("1 CVars for [sv_grav]"),
        "{cv_grav}"
    );
    assert!(out(&mut h, "cvarlist ?").contains("cvarlist.txt"));
    let cv_srv = out(&mut h, "cvarlist -s");
    assert!(
        cv_srv.contains("sv_gravity") && cv_srv.contains("Total CVars"),
        "{cv_srv}"
    );

    // `cmdlist`
    let cl_hpk = out(&mut h, "cmdlist hpk");
    assert!(
        cl_hpk.contains("hpklist")
            && cl_hpk.contains("hpkextract")
            && cl_hpk.contains("hpkremove")
            && cl_hpk.contains("hpkval")
            && cl_hpk.contains("4 Commands for [hpk]"),
        "{cl_hpk}"
    );
    assert!(out(&mut h, "cmdlist ?").contains("cmdlist.txt"));

    // `cvarlist log` & `cmdlist log`: error when no gamedir is set; write files once configured.
    assert_eq!(
        out(&mut h, "cvarlist log sv_grav"),
        "Couldn't open [cvarlist00.txt] for writing!\n"
    );
    assert_eq!(
        out(&mut h, "cmdlist log hpk"),
        "Couldn't open [cmdlist.txt] for writing!\n"
    );
    let log_dir = std::env::temp_dir().join(format!(
        "cs16_gap015_log_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&log_dir);
    std::fs::create_dir_all(&log_dir).unwrap();
    h.server.set_hpk_dir(log_dir.clone());

    let cv_log0 = out(&mut h, "cvarlist log sv_grav");
    assert!(
        cv_log0.contains("cvarlist logged to cvarlist00.txt\n"),
        "{cv_log0}"
    );
    let cv_file0 = std::fs::read_to_string(log_dir.join("cvarlist00.txt")).unwrap();
    assert!(cv_file0.contains("sv_gravity"), "{cv_file0}");

    let cv_log1 = out(&mut h, "cvarlist log sv_grav");
    assert!(
        cv_log1.contains("cvarlist logged to cvarlist01.txt\n"),
        "{cv_log1}"
    );
    assert!(log_dir.join("cvarlist01.txt").exists());

    let cl_log = out(&mut h, "cmdlist log hpk");
    assert!(cl_log.contains("hpklist"), "{cl_log}");
    let cl_file = std::fs::read_to_string(log_dir.join("cmdlist.txt")).unwrap();
    assert!(
        cl_file.contains("hpklist")
            && cl_file.contains("hpkextract")
            && cl_file.contains("hpkremove")
            && cl_file.contains("hpkval"),
        "{cl_file}"
    );
    let _ = std::fs::remove_dir_all(&log_dir);

    // `restart`
    assert_eq!(
        h.server.console_command("restart"),
        ConsoleOutcome::ChangeLevel("test".into())
    );

    // `serverinfo <k> <v>` sets custom keys, folds case, blocks `*` & PROTECTED cvars, prints usage.
    assert_eq!(
        out(&mut h, "serverinfo *secret 1"),
        "Star variables cannot be changed.\n"
    );
    assert_eq!(
        out(&mut h, "serverinfo only_one"),
        "usage: serverinfo [ <key> <value> ]\n"
    );
    h.server.set_cvar("rcon_password", "topsecret");
    assert_eq!(
        out(&mut h, "serverinfo rcon_password leakedsecret"),
        "Protected variables cannot be changed via serverinfo.\n"
    );
    assert_eq!(out(&mut h, "serverinfo league esl"), "");
    assert!(out(&mut h, "serverinfo").contains("league"));
    assert!(out(&mut h, "showinfo LEAGUE").contains("\"league\" is \"esl\""));
    // Case-folding: setting uppercase `SV_GRAVITY` must update `sv_gravity` without duplicating keys.
    assert_eq!(out(&mut h, "serverinfo SV_GRAVITY 625"), "");
    assert_eq!(h.server.cvar_str("sv_gravity"), "625");
    out(&mut h, "sv_gravity 800");
    let si_dump = out(&mut h, "serverinfo");
    assert!(
        !si_dump.contains("SV_GRAVITY"),
        "uppercase duplicate key: {si_dump}"
    );
    assert!(
        !si_dump.contains("leakedsecret") && !si_dump.contains("topsecret"),
        "{si_dump}"
    );
    assert_eq!(si_dump.matches("sv_gravity").count(), 1, "{si_dump}");

    // `A2S_RULES` reflects custom `serverinfo` keys, never duplicates uppercase cvars,
    // and never leaks `PROTECTED` cvars such as `rcon_password`.
    let mut tr = RecordingTransport::default();
    let peer = PeerAddr::Udp(SocketAddr::from(([127, 0, 0, 1], 40001)));
    let mut rules_req = vec![0xFF, 0xFF, 0xFF, 0xFF, A2S_RULES];
    rules_req.extend_from_slice(&(-1i32).to_le_bytes());
    tr.incoming.push((peer, rules_req));
    h.now += 0.02;
    h.server.frame(&mut tr, h.now);
    assert_eq!(tr.sent.len(), 1);
    // Challenge reply; send challenged rules request.
    let chal = i32::from_le_bytes(tr.sent[0].1[5..9].try_into().unwrap());
    tr.sent.clear();
    let mut rules_req2 = vec![0xFF, 0xFF, 0xFF, 0xFF, A2S_RULES];
    rules_req2.extend_from_slice(&chal.to_le_bytes());
    tr.incoming.push((peer, rules_req2));
    h.now += 0.02;
    h.server.frame(&mut tr, h.now);
    let mut rules_bytes = Vec::new();
    for (_, pkt) in &tr.sent {
        if pkt.starts_with(&[0xFE, 0xFF, 0xFF, 0xFF]) && pkt.len() > 9 {
            rules_bytes.extend_from_slice(&pkt[9..]);
        } else {
            rules_bytes.extend_from_slice(pkt);
        }
    }
    let reply_str = String::from_utf8_lossy(&rules_bytes);
    assert!(
        reply_str.contains("league\0esl\0"),
        "A2S_RULES missing custom serverinfo key"
    );
    assert!(
        reply_str.contains("sv_gravity\0800\0") && !reply_str.contains("SV_GRAVITY"),
        "A2S_RULES must not emit stale/duplicate uppercase SV_GRAVITY: {reply_str:?}"
    );
    assert!(
        !reply_str.contains("leakedsecret") && !reply_str.contains("topsecret"),
        "A2S_RULES leaked PROTECTED rcon_password: {reply_str:?}"
    );

    // `exec`
    let exec_out = out(&mut h, "exec extra.cfg");
    assert!(exec_out.contains("loaded_from_cfg"), "{exec_out}");
    assert_eq!(h.server.cvar_str("sv_gravity"), "550");

    // `maps` and `localinfo`
    assert!(out(&mut h, "maps *").contains("test"));
    assert_eq!(out(&mut h, "localinfo matchid 42"), "");
    assert!(out(&mut h, "localinfo matchid").contains("42"));

    // `mapchangecfgfile` runs on `change_map`
    h.server.console_command("mapchangecfgfile mapchange.cfg");
    h.server.change_map(cs_engine::ServerMap::stub("de_nuke"));
    assert_eq!(h.server.cvar_str("sv_gravity"), "725");

    // `stats` skips fakeclients/bots (`swds.dll:0x101cd601`) and measures real In/Out KB/s & FPS.
    h.server.game_mut().act(|eng| {
        assert!(eng.create_fake_client("BotOnly").is_some());
    });
    h.step(&mut [], 4);
    let bot_only_stats = out(&mut h, "stats");
    let bot_only_cols: Vec<&str> = bot_only_stats
        .lines()
        .nth(1)
        .expect("stats data row")
        .split_whitespace()
        .collect();
    assert_eq!(
        bot_only_cols[6], "0",
        "stats Players must exclude fakeclients/bots (swds.dll:0x101cd601): {bot_only_stats}"
    );

    let mut a = joined(&mut h, "StatsClient", &mut []);
    h.step(&mut [&mut a], 40);
    let stats = out(&mut h, "stats");
    let row = stats.lines().nth(1).expect("stats data row");
    let cols: Vec<&str> = row.split_whitespace().collect();
    assert_eq!(cols.len(), 7, "expected 7 stats columns: {stats}");
    assert_eq!(
        cols[6], "1",
        "stats Players must count only the 1 human client (excluding bot): {stats}"
    );
    let in_kbps: f64 = cols[1].parse().unwrap();
    let out_kbps: f64 = cols[2].parse().unwrap();
    let fps: f64 = cols[5].parse().unwrap();
    assert!(
        in_kbps > 0.0,
        "stats In KB/s must be measured > 0, got {stats}"
    );
    assert!(
        out_kbps > 0.0,
        "stats Out KB/s must be measured > 0, got {stats}"
    );
    assert!(fps > 0.0, "stats FPS must be measured > 0, got {stats}");
}

/// GAP-234: `*hltv` parsing (`0` = normal player, `1` = proxy gated by `sv_proxies` with retail
/// `"Proxy slots are full.\n"`, `3` rejected with `"Please connect to HLTV master proxy.\n"`,
/// other values rejected with `"Unknown HLTV client type.\n"`).
#[test]
fn gap_234_hltv_userinfo_validation_and_retail_reject_strings() {
    let mut h = Harness::new(8);
    out(&mut h, "sv_proxies 1");

    // `*hltv\0`: normal player, NOT a proxy (allowed and does not consume proxy slots).
    let mut p0 = h.add_probe("NormalZero");
    p0.set_userinfo("*hltv", "0");
    h.step(&mut [&mut p0], 200);
    assert_eq!(p0.state(), &ProbeState::InGame);

    // `*hltv\1` #1: accepted as the single proxy slot.
    let mut proxy1 = h.add_probe("ProxyOne");
    proxy1.set_userinfo("*hltv", "1");
    h.step(&mut [&mut p0, &mut proxy1], 200);
    assert_eq!(proxy1.state(), &ProbeState::InGame);

    // `*hltv\1` #2: rejected with exact retail string `"Proxy slots are full."`.
    let mut proxy2 = h.add_probe("ProxyTwo");
    proxy2.set_userinfo("*hltv", "1");
    h.step(&mut [&mut p0, &mut proxy1, &mut proxy2], 25);
    assert_eq!(
        proxy2.state(),
        &ProbeState::Rejected("Proxy slots are full.".into())
    );

    // `*hltv\3` (`TYPE_CLIENT` / spectator): rejected with exact retail master-proxy redirect.
    let mut hltv_spec = h.add_probe("SpecThree");
    hltv_spec.set_userinfo("*hltv", "3");
    h.step(&mut [&mut p0, &mut proxy1, &mut hltv_spec], 25);
    assert_eq!(
        hltv_spec.state(),
        &ProbeState::Rejected("Please connect to HLTV master proxy.".into())
    );

    // `*hltv\2` and `*hltv\9`: rejected with exact retail unknown-type string.
    let mut hltv_bad = h.add_probe("BadTwo");
    hltv_bad.set_userinfo("*hltv", "2");
    h.step(&mut [&mut p0, &mut proxy1, &mut hltv_bad], 25);
    assert_eq!(
        hltv_bad.state(),
        &ProbeState::Rejected("Unknown HLTV client type.".into())
    );
}

/// GAP-236: `MAX_RATE = 100_000` ceiling, retail `sv_lan` + `sv_lan_rate` (`> 1000.0` overrides,
/// `<= 1000.0` falls back to normal clamped `chan->rate` per `swds.dll:0x101da674..0x101da6b1`
/// and `hw.dll:0x101dd2e4..0x101dd321`), and player/fake-client `EntVars::colormap == slot + 1`.
#[test]
fn gap_236_rate_max_100k_sv_lan_rate_and_player_colormap() {
    assert_eq!(MAX_RATE, 100_000);
    let huge_cfg = ServerConfig {
        min_rate: 1_000,
        max_rate: 500_000,
        ..ServerConfig::default()
    };
    assert_eq!(clamp_rate(Some("250000"), &huge_cfg), 100_000);

    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "RatePlayer", &mut []);

    // `sv_maxrate` above 100_000 is clamped to `MAX_RATE = 100_000`.
    out(&mut h, "sv_maxrate 250000");
    out(&mut h, "sv_minrate 1000");
    out(&mut h, "sv_lan 0");
    h.step(&mut [&mut a], 2);
    assert_eq!(h.server.config().max_rate, 100_000);

    // `sv_lan 1` with `sv_lan_rate 20000` (`> 1000.0`) overrides client rate to 20000.
    out(&mut h, "sv_lan 1");
    out(&mut h, "sv_lan_rate 20000");
    h.step(&mut [&mut a], 2);
    assert_eq!(h.server.config().min_rate, 20_000);
    assert_eq!(h.server.config().max_rate, 20_000);

    // `sv_lan 1` with `sv_lan_rate 500` (`<= 1000.0`): retail `Netchan_Transmit` skips the LAN
    // override and keeps normal `sv_minrate..=sv_maxrate` bounds (NOT forced to 1000).
    out(&mut h, "sv_lan_rate 500");
    out(&mut h, "sv_maxrate 50000");
    h.step(&mut [&mut a], 2);
    assert_eq!(h.server.config().min_rate, 1_000);
    assert_eq!(h.server.config().max_rate, 50_000);

    // Connected human player (slot 0) has `EntVars::colormap == 1`.
    let p0 = h.server.edicts().client(0);
    assert_eq!(h.server.edicts().get(p0).unwrap().vars.colormap, 1);

    // Fake client (bot) created via `create_fake_client` also gets `EntVars::colormap == slot + 1`.
    let bot_slot = Rc::new(Cell::new(None));
    let bs = bot_slot.clone();
    h.server.game_mut().act(move |eng| {
        bs.set(eng.create_fake_client("BotMap"));
    });
    h.step(&mut [&mut a], 2);
    let slot = bot_slot.get().expect("bot created");
    let bot_id = h.server.edicts().client(slot);
    assert_eq!(
        h.server.edicts().get(bot_id).unwrap().vars.colormap,
        u16::from(slot) + 1
    );
}

/// GAP-257: mismatched map CRC in `spawn <count> <crc>` kicks with retail
/// `"Your map [<path>] differs from the server's.\n"`, and `cd_audio_track` emits `svc_cdtrack`.
#[test]
fn gap_257_spawn_map_crc_mismatch_kicks_and_cd_track_emits() {
    let mut map = ServerMap::stub("de_dust2");
    map.crc = 0xDEAD_BEEF;

    let mut game = TestGame::default();
    game.act(|eng| {
        eng.set_cd_audio_track(5);
    });
    // Actually set cd_audio_track before the client joins via server_activate/first frame.
    let mut h = Harness::with_map(ServerConfig::default(), map, game);
    h.step(&mut [], 1);

    // 1) Good client receives `svc_cdtrack(5, 5)` and enters InGame cleanly.
    let mut good = joined(&mut h, "GoodMap", &mut []);
    let tracks: Vec<(i8, i8)> = good
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::CdTrack { track, loop_track } => Some((*track, *loop_track)),
            _ => None,
        })
        .collect();
    assert_eq!(tracks, vec![(5, 5)]);

    // 2) Bad client sends `spawn <valid_count> <wrong_crc>` at `AwaitSpawn` -> kicked!
    let mut bad = h.add_probe("BadMap");
    for _ in 0..200 {
        h.step(&mut [&mut good, &mut bad], 1);
        if h.server.client_state(1) == ClientState::Signon(SignonStage::AwaitSpawn) {
            break;
        }
    }
    assert_eq!(
        h.server.client_state(1),
        ClientState::Signon(SignonStage::AwaitSpawn)
    );
    let sc = h.server.spawn_count();
    bad.send_stringcmd(&format!("spawn {sc} 123456"));
    h.step(&mut [&mut good, &mut bad], 25);

    assert_eq!(h.server.client_state(1), ClientState::Free);
    assert_eq!(
        bad.state(),
        &ProbeState::Disconnected("Your map [maps/de_dust2.bsp] differs from the server's.".into())
    );
}

/// GAP-273: `sv_lan 1` gates master heartbeats & challenge replies; `sv_lan 0` emits
/// `\version\1.1.2.7/Stdio\`, `\region\<sv_region>\`, and `\max\<sv_visiblemaxplayers>\`.
#[test]
fn gap_273_master_heartbeat_lan_gate_region_version_visiblemaxplayers() {
    let mut srv = Server::new(
        ServerConfig {
            max_clients: 24,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        TestGame::default(),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    let master = PeerAddr::Udp(SocketAddr::from(([127, 0, 0, 1], 27010)));
    srv.console_command("setmaster add 127.0.0.1:27010");

    // 1) Under `sv_lan 1`, neither `"q"` ticks nor challenge-reply heartbeats may be sent.
    srv.console_command("sv_lan 1");
    let mut tr = RecordingTransport::default();
    srv.frame(&mut tr, 1.0);
    assert!(
        tr.sent.is_empty(),
        "sv_lan=1 must not send master heartbeat challenge requests: {:?}",
        tr.sent
    );
    let mut chal_pkt = b"\xFF\xFF\xFF\xFFs\n".to_vec();
    chal_pkt.extend_from_slice(&42u32.to_le_bytes());
    tr.incoming.push((master, chal_pkt.clone()));
    srv.frame(&mut tr, 2.0);
    assert!(
        tr.sent.is_empty(),
        "sv_lan=1 must ignore master challenge replies and not leak heartbeats: {:?}",
        tr.sent
    );

    // 2) Under `sv_lan 0`, with `sv_region 3` (Europe) and `sv_visiblemaxplayers 12`, server sends
    //    `"q"` and replies to challenge 42 with retail `1.1.2.7/Stdio`, `\region\3\`, `\max\12\`.
    srv.console_command("sv_lan 0");
    srv.console_command("sv_region 3");
    srv.console_command("sv_visiblemaxplayers 12");
    srv.frame(&mut tr, 3.0);
    assert_eq!(tr.sent.len(), 1, "sv_lan=0 must send 'q' to master");
    assert_eq!(tr.sent[0], (master, b"q".to_vec()));

    tr.sent.clear();
    tr.incoming.push((master, chal_pkt));
    srv.frame(&mut tr, 4.0);
    assert_eq!(tr.sent.len(), 1);
    let text = String::from_utf8(tr.sent[0].1.clone()).expect("utf8 heartbeat");
    assert!(
        text.starts_with("0\n\\protocol\\48\\challenge\\42\\"),
        "{text}"
    );
    assert!(
        text.contains("\\max\\12\\"),
        "missing sv_visiblemaxplayers=12: {text}"
    );
    assert!(text.contains("\\lan\\0\\"), "missing lan=0: {text}");
    assert!(
        text.contains("\\version\\1.1.2.7/Stdio\\"),
        "missing retail version 1.1.2.7/Stdio: {text}"
    );
    assert!(
        text.contains("\\region\\3\\"),
        "missing sv_region=3: {text}"
    );
}
