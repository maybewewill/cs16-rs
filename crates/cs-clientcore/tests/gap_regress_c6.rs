mod predict_support;

use std::collections::BTreeMap;

use cs_clientcore::events::FxEnv;
use cs_clientcore::frames::{Frame, FrameEntity};
use cs_clientcore::hud::ClientEffects;
use cs_clientcore::precache::{PrecacheEntry, PrecacheTables};
use cs_clientcore::predict::{
    LocalState, MAX_PREDICTION_ERROR, PredictInputs, PredictSettings, Predictor,
};
use cs_clientcore::resources::{ReceivedFile, parse_file_stream};
use cs_clientcore::tempents::{ModelRef, NoWorld, bounce, te_bounce};
use cs_clientcore::weapons_predict::{
    IN_ATTACK, IN_RELOAD, PLAYER_CAN_SHOOT, PLAYER_HOLDING_SHIELD, PLAYER_IN_BOMB_ZONE,
    PredictedViewAnim, apply_weapon_deploy_ex, predict_weapon_step_ex, weapon_id,
};
use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::crypto::{com_munge2, md5_digest, md5_digest_hex};
use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState, GoldSrcUserCmd, GoldSrcWeaponData};
use cs_proto48::messages::SvcMessage;
use cs_proto48::netchan::{NetChan, make_frag_id};
use cs_proto48::tempent::te;
use cs_proto48::usermsg::{CsUserMsg, decode_cs_usermsg, encode_cs_usermsg};
use glam::Vec3;

const TEXT_BZ2: &[u8] = &[
    0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0xe4, 0x55, 0x0e, 0x1f, 0x00, 0x01,
    0x7f, 0x99, 0x80, 0x40, 0x02, 0x31, 0x00, 0x3b, 0x61, 0x1e, 0x50, 0x20, 0x00, 0x90, 0x29, 0x93,
    0x13, 0x20, 0xc8, 0xc0, 0xaa, 0xa6, 0x81, 0x93, 0x43, 0x69, 0x3d, 0x4f, 0x00, 0xe8, 0x0e, 0x00,
    0xc0, 0x15, 0x02, 0x80, 0x48, 0x16, 0x03, 0xd0, 0x2c, 0x06, 0x40, 0xa0, 0x19, 0x02, 0xe0, 0x6a,
    0x06, 0x00, 0x80, 0x30, 0x06, 0xc0, 0x7c, 0x04, 0x01, 0x50, 0x39, 0x02, 0x00, 0x90, 0x2e, 0x04,
    0x81, 0x20, 0x7e, 0x2e, 0xe4, 0x8a, 0x70, 0xa1, 0x21, 0xc8, 0xaa, 0x1c, 0x3e,
];

fn make_file_stream(name: &str, compressor: &str, declared_size: u32, body: &[u8]) -> Vec<u8> {
    let mut s = format!("{name}\0{compressor}\0").into_bytes();
    s.extend_from_slice(&declared_size.to_le_bytes());
    s.extend_from_slice(body);
    s
}

#[test]
fn gap_020_parse_file_stream_and_netchan_decompress_bz2_hlds_downloads_and_sprays() {
    let expected_text = b"cs16-rs netchan bz2 fixture ".repeat(64);
    let stream = make_file_stream(
        "models/custom.mdl",
        "bz2",
        expected_text.len() as u32,
        TEXT_BZ2,
    );

    // 1. Direct `parse_file_stream` decodes Build 10210 `name\0bz2\0<u32 size><body>`.
    assert_eq!(
        parse_file_stream(&stream),
        Some(ReceivedFile {
            name: "models/custom.mdl".to_string(),
            data: expected_text.clone(),
        })
    );

    // 2. Also handles `!MD5<hex>` spray payloads under `FRAG_FILE_STREAM` with `"bz2\0"`.
    let md5 = md5_digest(&expected_text);
    let spray_name = format!("!MD5{}", md5_digest_hex(&md5));
    let spray_stream = make_file_stream(&spray_name, "bz2", expected_text.len() as u32, TEXT_BZ2);
    assert_eq!(
        parse_file_stream(&spray_stream),
        Some(ReceivedFile {
            name: spray_name,
            data: expected_text.clone(),
        })
    );

    // 3. Declared-size mismatch and truncated bz2 body must still be rejected.
    let bad_size = make_file_stream("models/custom.mdl", "bz2", 123, TEXT_BZ2);
    assert_eq!(parse_file_stream(&bad_size), None);
    let bad_bz2 = make_file_stream("models/custom.mdl", "bz2", 16, &TEXT_BZ2[..12]);
    assert_eq!(parse_file_stream(&bad_bz2), None);

    // 4. End-to-end `NetChan` `FRAG_FILE_STREAM` delivery into `parse_file_stream`.
    let mut chan = NetChan::new(256);
    let mut w = MsgWriter::new();
    let seq = 1u32;
    w.write_u32(seq | (1 << 31) | (1 << 30));
    w.write_u32(0);
    w.write_u8(0); // FRAG_NORMAL_STREAM absent
    w.write_u8(1); // FRAG_FILE_STREAM present
    w.write_u32(make_frag_id(1, 1));
    w.write_u16(0);
    w.write_u16(stream.len() as u16);
    w.write_bytes(&stream);
    let mut pkt = w.into_bytes();
    com_munge2(&mut pkt[8..], (seq & 0xFF) as i32);

    let inc = chan
        .process_packet(&pkt)
        .expect("process file fragment")
        .expect("packet accepted");
    let raw_file_stream = inc
        .completed_file_stream
        .expect("completed_file_stream must arrive");
    assert_eq!(
        parse_file_stream(&raw_file_stream),
        Some(ReceivedFile {
            name: "models/custom.mdl".to_string(),
            data: expected_text,
        })
    );
}

#[test]
fn gap_110_prediction_error_smooths_offset_linearly_without_velocity_drag() {
    let (_, world) = predict_support::server_map(predict_support::map_entities(None));
    let precache = PrecacheTables::default();
    let make_frame = |seq: u32, time: f64, origin: Vec3| Frame {
        sequence: seq,
        valid: true,
        time,
        received_time: time,
        clientdata: Some(GoldSrcClientData {
            origin,
            maxspeed: 250.0,
            ..Default::default()
        }),
        entities: vec![FrameEntity {
            state: GoldSrcEntityState {
                number: 1,
                origin,
                ..Default::default()
            },
            is_new: false,
        }],
        ..Default::default()
    };
    fn make_inputs<'a>(
        now: f64,
        ack: u32,
        out: u32,
        frame: &'a Frame,
        precache: &'a PrecacheTables,
        local: bool,
    ) -> PredictInputs<'a> {
        PredictInputs {
            now,
            incoming_acknowledged: ack,
            outgoing_sequence: out,
            frame: Some(frame),
            playernum: 0,
            max_clients: 32,
            precache,
            movevars: Default::default(),
            max_velocity: 2000.0,
            poses: &[],
            entities: None,
            remote_is_local: local,
            intermission: false,
        }
    }

    // Remote server with `cl_smoothtime = 0.1`: X moves forward at full speed while Y receives a
    // +10.0u server correction. X MUST NOT experience velocity drag toward `lastorigin`, while
    // Y error offset decays linearly from 0.0 toward 10.0 over `0.1s`!
    let mut p = Predictor::new();
    p.set_world(Some(world.clone()));
    p.set_settings(PredictSettings {
        smoothtime: 0.1,
        nosmooth: false,
        ..Default::default()
    });

    let f1 = make_frame(1, 1.0, Vec3::new(0.0, 0.0, 36.0));
    p.set_now(1.01);
    p.push_cmd(GoldSrcUserCmd {
        msec: 10,
        forwardmove: 250.0,
        ..Default::default()
    });
    p.packet_sent(1, 1, None);
    p.update(&make_inputs(1.01, 0, 2, &f1, &precache, false));
    let pred1 = p.predicted_origin(1).unwrap();

    // Ack packet 1 with +10.0u Y discrepancy; send packet 2 at t=1.02 (dt=0.01s => 10% decayed).
    let f2 = make_frame(2, 1.02, pred1 + Vec3::new(0.0, 10.0, 0.0));
    p.set_now(1.02);
    p.push_cmd(GoldSrcUserCmd {
        msec: 10,
        forwardmove: 250.0,
        ..Default::default()
    });
    p.packet_sent(2, 1, None);
    p.update(&make_inputs(1.02, 1, 3, &f2, &precache, false));
    let sim_at_10ms = p.prediction().simorg;
    let pred2_x = p.predicted_origin(2).unwrap().x;
    assert!(
        (sim_at_10ms.x - pred2_x).abs() < 1e-3,
        "X movement must be 100% undamped during Y correction: sim={} vs pred={}",
        sim_at_10ms.x,
        pred2_x
    );
    assert!(
        (sim_at_10ms.y - 1.0).abs() < 0.25,
        "at 10ms of 100ms smoothtime, Y offset should be ~1.0 (90% remaining subtracted): got {}",
        sim_at_10ms.y
    );

    // Advance another 40ms (total 50ms => 50% decayed => ~5.0).
    let mut seq = 3u32;
    for step in 0..4 {
        let now = 1.03 + f64::from(step) * 0.01;
        p.set_now(now);
        p.push_cmd(GoldSrcUserCmd {
            msec: 10,
            forwardmove: 250.0,
            ..Default::default()
        });
        p.packet_sent(seq, 1, None);
        p.update(&make_inputs(now, 1, seq + 1, &f2, &precache, false));
        let sim = p.prediction().simorg;
        let unsmoothed_x = p.predicted_origin(seq).unwrap().x;
        assert!(
            (sim.x - unsmoothed_x).abs() < 1e-3,
            "step {step}: X velocity must never be dragged toward lastorigin"
        );
        seq += 1;
    }
    let sim_at_50ms = p.prediction().simorg;
    assert!(
        (sim_at_50ms.y - 5.0).abs() < 0.5,
        "at 50ms of 100ms smoothtime, Y offset should be ~5.0, got {}",
        sim_at_50ms.y
    );

    // Advance past 100ms total: Y error must converge cleanly to 10.0!
    for step in 0..6 {
        let now = 1.07 + f64::from(step) * 0.01;
        p.set_now(now);
        p.push_cmd(GoldSrcUserCmd {
            msec: 10,
            forwardmove: 250.0,
            ..Default::default()
        });
        p.packet_sent(seq, 1, None);
        p.update(&make_inputs(now, 1, seq + 1, &f2, &precache, false));
        seq += 1;
    }
    assert!(
        (p.prediction().simorg.y - 10.0).abs() < 0.05,
        "after smoothtime elapsed, Y must settle at 10.0, got {}",
        p.prediction().simorg.y
    );

    // Teleport (> MAX_PREDICTION_ERROR) must snap immediately with zero smoothing.
    let mut p_tp = Predictor::new();
    p_tp.set_world(Some(world));
    p_tp.set_now(1.01);
    p_tp.push_cmd(GoldSrcUserCmd {
        msec: 10,
        ..Default::default()
    });
    p_tp.packet_sent(1, 1, None);
    p_tp.update(&make_inputs(1.01, 0, 2, &f1, &precache, false));
    let pred_tp = p_tp.predicted_origin(1).unwrap();
    let f_tp = make_frame(
        2,
        1.02,
        pred_tp + Vec3::new(0.0, MAX_PREDICTION_ERROR + 16.0, 0.0),
    );
    p_tp.set_now(1.02);
    p_tp.push_cmd(GoldSrcUserCmd {
        msec: 10,
        ..Default::default()
    });
    p_tp.packet_sent(2, 1, None);
    p_tp.update(&make_inputs(1.02, 1, 3, &f_tp, &precache, false));
    assert!(
        (p_tp.prediction().simorg.y - (pred_tp.y + MAX_PREDICTION_ERROR + 16.0)).abs() < 0.1,
        "error > MAX_PREDICTION_ERROR must snap without smoothing: {:?}",
        p_tp.prediction().simorg
    );
}

#[test]
fn gap_113_grenade_pullpin_throw_draw_predicted_for_he_flash_and_smoke() {
    for wid in [
        weapon_id::HEGRENADE,
        weapon_id::FLASHBANG,
        weapon_id::SMOKEGRENADE,
    ] {
        let mut state = LocalState::default();
        state.iuser[2] = PLAYER_CAN_SHOOT;
        let mut extras = BTreeMap::new();
        let mut anims = Vec::new();
        let mut events = Vec::new();
        let mut sounds = Vec::new();

        apply_weapon_deploy_ex(&mut state, &mut extras, wid, true, true, &mut anims);
        assert_eq!(anims, vec![PredictedViewAnim { seq: 3, body: 0 }]);
        state.weapon.next_attack = 0.0;
        anims.clear();

        let step = |s: &mut LocalState,
                    ex: &mut BTreeMap<_, _>,
                    btns: u16,
                    old: u16,
                    ms: u8,
                    an: &mut Vec<_>,
                    ev: &mut Vec<_>,
                    sn: &mut Vec<_>| {
            let cmd = GoldSrcUserCmd {
                msec: ms,
                buttons: btns,
                ..Default::default()
            };
            predict_weapon_step_ex(s, ex, &cmd, old, 1, true, false, true, true, ev, sn, an);
            s.weapon.post_run_cmd(ms);
        };

        // Hold +attack: pulls pin (seq 1).
        step(
            &mut state,
            &mut extras,
            IN_ATTACK,
            0,
            50,
            &mut anims,
            &mut events,
            &mut sounds,
        );
        assert_eq!(
            anims,
            vec![PredictedViewAnim { seq: 1, body: 0 }],
            "grenade {wid} must emit pullpin (seq 1)"
        );

        // Hold +attack across 0.5s windup: must NOT throw yet while trigger held.
        anims.clear();
        for _ in 0..12 {
            step(
                &mut state,
                &mut extras,
                IN_ATTACK,
                IN_ATTACK,
                50,
                &mut anims,
                &mut events,
                &mut sounds,
            );
        }
        assert!(
            !anims.contains(&PredictedViewAnim { seq: 2, body: 0 }),
            "grenade {wid} must not throw while +attack is still held"
        );

        // Release +attack -> emits throw (seq 2), then after 0.75s emits draw (seq 3).
        step(
            &mut state,
            &mut extras,
            0,
            IN_ATTACK,
            50,
            &mut anims,
            &mut events,
            &mut sounds,
        );
        assert!(
            anims.contains(&PredictedViewAnim { seq: 2, body: 0 }),
            "grenade {wid} release must emit throw (seq 2), got {anims:?}"
        );
        anims.clear();
        for _ in 0..18 {
            step(
                &mut state,
                &mut extras,
                0,
                0,
                50,
                &mut anims,
                &mut events,
                &mut sounds,
            );
        }
        assert!(
            anims.contains(&PredictedViewAnim { seq: 3, body: 0 }),
            "grenade {wid} post-throw must emit draw (seq 3), got {anims:?}"
        );
    }
}

#[test]
fn gap_113_c4_arming_freezes_speed_plays_anims_and_cancels_on_release_or_zone_exit() {
    let mut c4 = LocalState::default();
    c4.iuser[2] = PLAYER_CAN_SHOOT | PLAYER_IN_BOMB_ZONE;
    c4.maxspeed = 250.0;
    let mut ex = BTreeMap::new();
    let mut anims = Vec::new();
    let mut events = Vec::new();
    let mut sounds = Vec::new();
    apply_weapon_deploy_ex(&mut c4, &mut ex, weapon_id::C4, true, true, &mut anims);
    c4.weapon.next_attack = 0.0;
    anims.clear();

    let mut step = |s: &mut LocalState,
                    extra: &mut BTreeMap<_, _>,
                    btns: u16,
                    old: u16,
                    ms: u8,
                    on_ground: bool,
                    an: &mut Vec<_>| {
        let cmd = GoldSrcUserCmd {
            msec: ms,
            buttons: btns,
            ..Default::default()
        };
        predict_weapon_step_ex(
            s,
            extra,
            &cmd,
            old,
            1,
            on_ground,
            false,
            true,
            true,
            &mut events,
            &mut sounds,
            an,
        );
        s.weapon.post_run_cmd(ms);
    };

    // Start arming inside bomb zone on ground -> maxspeed = 1.0, pressbutton (seq 3).
    step(&mut c4, &mut ex, IN_ATTACK, 0, 50, true, &mut anims);
    assert_eq!(c4.maxspeed, 1.0);
    assert_eq!(anims, vec![PredictedViewAnim { seq: 3, body: 0 }]);

    // Hold for 2.6s -> emits drop (seq 2) once `c4_arm_elapsed >= 2.25s`.
    anims.clear();
    for _ in 0..52 {
        step(&mut c4, &mut ex, IN_ATTACK, IN_ATTACK, 50, true, &mut anims);
    }
    assert!(
        anims.contains(&PredictedViewAnim { seq: 2, body: 0 }),
        "C4 must emit drop (seq 2) at >= 2.25s, got {anims:?}"
    );

    // Release +attack mid-plant -> cancels arming, restores maxspeed = 250.0, emits cancel seq 1.
    anims.clear();
    step(&mut c4, &mut ex, 0, IN_ATTACK, 50, true, &mut anims);
    assert_eq!(c4.maxspeed, 250.0);
    assert_eq!(anims, vec![PredictedViewAnim { seq: 1, body: 0 }]);

    // Leaving bomb zone mid-plant also cancels arming and restores maxspeed = 250.0.
    c4.weapon.next_attack = 0.0;
    for w in c4.weapon.weapons.values_mut() {
        w.m_fl_next_primary_attack = 0.0;
    }
    anims.clear();
    step(&mut c4, &mut ex, IN_ATTACK, 0, 50, true, &mut anims);
    assert_eq!(c4.maxspeed, 1.0);
    c4.iuser[2] &= !PLAYER_IN_BOMB_ZONE;
    for _ in 0..7 {
        step(&mut c4, &mut ex, IN_ATTACK, IN_ATTACK, 50, true, &mut anims);
    }
    assert_eq!(
        c4.maxspeed, 250.0,
        "exiting bomb zone mid-plant must restore maxspeed"
    );
}

#[test]
fn gap_113_c4_plant_completion_cancel_before_drop_idle_and_zone_refusal() {
    let mut c4 = LocalState::default();
    c4.iuser[2] = PLAYER_CAN_SHOOT; // NOT in bomb zone initially
    c4.maxspeed = 250.0;
    let mut ex = BTreeMap::new();
    let mut anims = Vec::new();
    let mut events = Vec::new();
    let mut sounds = Vec::new();
    apply_weapon_deploy_ex(&mut c4, &mut ex, weapon_id::C4, true, true, &mut anims);
    c4.weapon.next_attack = 0.0;
    for w in c4.weapon.weapons.values_mut() {
        w.m_fl_next_primary_attack = 0.0;
        w.m_fl_time_weapon_idle = 10.0;
    }
    anims.clear();

    let mut step = |s: &mut LocalState,
                    extra: &mut BTreeMap<_, _>,
                    btns: u16,
                    old: u16,
                    ms: u8,
                    on_ground: bool,
                    an: &mut Vec<_>| {
        let cmd = GoldSrcUserCmd {
            msec: ms,
            buttons: btns,
            ..Default::default()
        };
        predict_weapon_step_ex(
            s,
            extra,
            &cmd,
            old,
            1,
            on_ground,
            false,
            true,
            true,
            &mut events,
            &mut sounds,
            an,
        );
        s.weapon.post_run_cmd(ms);
    };

    // 1. Refusal to plant outside bomb zone (even on ground).
    let c4_key = weapon_id::C4 as u8;
    step(&mut c4, &mut ex, IN_ATTACK, 0, 50, true, &mut anims);
    assert_eq!(
        c4.maxspeed, 250.0,
        "outside bomb zone must not freeze speed"
    );
    assert!(
        anims.is_empty(),
        "outside bomb zone must not emit arming anim"
    );
    assert!(
        !ex.get(&weapon_id::C4).is_some_and(|e| e.c4_arming),
        "outside bomb zone must not enter c4_arming"
    );
    assert!(
        c4.weapon.weapons[&c4_key].m_fl_next_primary_attack > 0.9,
        "refusal must set 1.0s primary attack cooldown"
    );

    // 2. Refusal to plant when airborne inside bomb zone.
    c4.iuser[2] = PLAYER_CAN_SHOOT | PLAYER_IN_BOMB_ZONE;
    c4.weapon
        .weapons
        .get_mut(&c4_key)
        .unwrap()
        .m_fl_next_primary_attack = 0.0;
    step(&mut c4, &mut ex, IN_ATTACK, 0, 50, false, &mut anims);
    assert_eq!(c4.maxspeed, 250.0, "airborne must not freeze speed");
    assert!(anims.is_empty(), "airborne must not emit arming anim");
    assert!(!ex.get(&weapon_id::C4).is_some_and(|e| e.c4_arming));

    // 3. Cancel BEFORE drop (`c4_arm_elapsed < 2.25s`, `c4_drop_anim_sent == false`) returns to seq 0.
    c4.weapon
        .weapons
        .get_mut(&c4_key)
        .unwrap()
        .m_fl_next_primary_attack = 0.0;
    step(&mut c4, &mut ex, IN_ATTACK, 0, 50, true, &mut anims);
    assert_eq!(c4.maxspeed, 1.0);
    assert_eq!(anims, vec![PredictedViewAnim { seq: 3, body: 0 }]);
    anims.clear();
    for _ in 0..16 {
        // 0.8s < 2.25s: drop anim has NOT been sent yet.
        step(&mut c4, &mut ex, IN_ATTACK, IN_ATTACK, 50, true, &mut anims);
    }
    assert!(anims.is_empty(), "drop anim must not fire before 2.25s");
    step(&mut c4, &mut ex, 0, IN_ATTACK, 50, true, &mut anims);
    assert_eq!(
        c4.maxspeed, 250.0,
        "cancel-before-drop must restore maxspeed"
    );
    assert_eq!(
        anims,
        vec![PredictedViewAnim { seq: 0, body: 0 }],
        "cancel-before-drop must return to seq 0 (not seq 1)"
    );

    // 4. C4 idle sequence (`!c4_arming && m_fl_time_weapon_idle <= 0.0`) emits seq 0 and resets 20s timer.
    anims.clear();
    c4.weapon
        .weapons
        .get_mut(&c4_key)
        .unwrap()
        .m_fl_time_weapon_idle = 0.0;
    step(&mut c4, &mut ex, 0, 0, 50, true, &mut anims);
    assert_eq!(
        anims,
        vec![PredictedViewAnim { seq: 0, body: 0 }],
        "C4 idle must emit seq 0"
    );
    let idle_after = c4.weapon.weapons[&c4_key].m_fl_time_weapon_idle;
    assert!(
        (idle_after - 19.95).abs() < 0.05,
        "C4 idle must reset m_fl_time_weapon_idle to 20.0s (got {idle_after})"
    );

    // 5. Drive C4 arming all the way past 3.0s to plant completion -> restores maxspeed = 250.0.
    c4.weapon
        .weapons
        .get_mut(&c4_key)
        .unwrap()
        .m_fl_next_primary_attack = 0.0;
    anims.clear();
    step(&mut c4, &mut ex, IN_ATTACK, 0, 50, true, &mut anims);
    assert_eq!(c4.maxspeed, 1.0);
    assert_eq!(anims, vec![PredictedViewAnim { seq: 3, body: 0 }]);

    anims.clear();
    let mut completed_at_ms = None;
    for tick in 1..=80 {
        step(&mut c4, &mut ex, IN_ATTACK, IN_ATTACK, 50, true, &mut anims);
        if !ex[&weapon_id::C4].c4_arming {
            completed_at_ms = Some(tick * 50);
            break;
        }
    }
    let done_ms = completed_at_ms.expect("C4 arming must complete once c4_arm_elapsed >= 3.0s");
    assert!(
        (3000..=3600).contains(&done_ms),
        "C4 plant completion expected around 3.0s..3.3s, completed at {done_ms}ms"
    );
    assert_eq!(
        c4.maxspeed, 250.0,
        "C4 plant completion at >= 3.0s must restore maxspeed to 250.0"
    );
    assert!(
        anims.contains(&PredictedViewAnim { seq: 2, body: 0 }),
        "C4 must emit drop (seq 2) before 3.0s completion, got {anims:?}"
    );
    assert!(!ex[&weapon_id::C4].c4_drop_anim_sent);
}

#[test]
fn gap_119_brass_usermsg_9_coord_decodes_models_velocities_and_righthand_flip() {
    let mut precache = PrecacheTables::default();
    precache.models.insert(
        11,
        PrecacheEntry {
            name: "models/rshell.mdl".into(),
            download_size: 0,
            flags: 0,
        },
    );
    precache.models.insert(
        12,
        PrecacheEntry {
            name: "models/shotgunshell.mdl".into(),
            download_size: 0,
            flags: 0,
        },
    );
    let entities = BTreeMap::new();

    for (model_idx, sound_type, right_hand, shooter_id, expected_pos) in [
        // Local player (1) right-handed: `origin - left` = (100, 9, 50)
        (
            11u16,
            te_bounce::SHELL,
            true,
            1u8,
            Vec3::new(100.0, 9.0, 50.0),
        ),
        // Local player (1) left-handed: `origin + left` = (100, -9, 50)
        (
            12u16,
            te_bounce::SHOTSHELL,
            false,
            1u8,
            Vec3::new(100.0, -9.0, 50.0),
        ),
        // Remote shooter (2) while local is left-handed: always `origin - left`
        (
            11u16,
            te_bounce::SHELL,
            false,
            2u8,
            Vec3::new(100.0, 9.0, 50.0),
        ),
    ] {
        let brass = CsUserMsg::Brass {
            te_type: te::MODEL,
            origin: Vec3::new(100.0, 0.0, 50.0),
            left: Vec3::new(0.0, -9.0, 0.0),
            velocity: Vec3::new(30.0, 55.0, 130.0),
            rotation: 45.0,
            model_index: model_idx,
            sound_type,
            life: 25,
            player_id: shooter_id,
        };
        let (name, wire) = encode_cs_usermsg(&brass);
        assert_eq!(name, "Brass");
        assert_eq!(wire.len(), 25);
        let decoded = decode_cs_usermsg("Brass", &wire).expect("decode 25-byte Brass");

        let mut env = FxEnv::new(10.0, &precache, &entities, &NoWorld);
        env.local_player = 1;
        env.right_hand = right_hand;
        let mut fx = ClientEffects::with_seed(9);
        fx.handle(
            &SvcMessage::UserMsg {
                id: 133,
                name: "Brass".into(),
                decoded,
            },
            &env,
        );
        assert_eq!(fx.tempents.active().len(), 1);
        let shell = &fx.tempents.active()[0];
        assert_eq!(shell.model, ModelRef::Precached(model_idx));
        assert!(
            (shell.origin - expected_pos).length() < 0.25,
            "right_hand={right_hand} shooter={shooter_id}: expected {expected_pos:?}, got {:?}",
            shell.origin
        );
        assert!(
            (shell.velocity - Vec3::new(30.0, 55.0, 130.0)).length() < 0.25,
            "velocity must be preserved, got {:?}",
            shell.velocity
        );
        assert!((shell.die - 12.5).abs() < 1e-4, "2.5s lifetime");
        let expected_hit_sound = if sound_type == te_bounce::SHOTSHELL {
            bounce::SHOTSHELL
        } else {
            bounce::SHELL
        };
        assert_eq!(
            shell.hit_sound, expected_hit_sound,
            "shell bounce hit_sound mismatch: hit_sound={:#x}",
            shell.hit_sound
        );
    }
}

#[test]
fn gap_217_weapon_idle_emits_non_looping_idle_for_all_weapons() {
    for (wid, clip, weapon_state, holding_shield, expected_seq, expected_idle_time) in [
        (weapon_id::AK47, 30, 0, false, 0, 20.0),
        (weapon_id::USP, 12, 0, false, 8, 60.0),
        (weapon_id::USP, 12, 1, false, 0, 60.0), // silenced USP
        (weapon_id::M4A1, 30, 0, false, 7, 20.0),
        (weapon_id::M4A1, 30, 4, false, 0, 20.0), // silenced M4A1
        (weapon_id::ELITE, 2, 0, false, 0, 20.0),
        (weapon_id::ELITE, 1, 0, false, 1, 20.0), // ELITE_IDLE_LEFTEMPTY
        (weapon_id::KNIFE, 0, 0, false, 0, 20.0),
        (weapon_id::DEAGLE, 7, 0, true, 0, 20.0),
    ] {
        let mut state = LocalState::default();
        state.iuser[2] = PLAYER_CAN_SHOOT
            | if holding_shield {
                PLAYER_HOLDING_SHIELD
            } else {
                0
            };
        state.weapon.weapon_id = wid;
        state.weapon.weapons.insert(
            wid as u8,
            GoldSrcWeaponData {
                m_i_id: wid,
                m_i_clip: clip,
                m_i_weapon_state: weapon_state,
                m_fl_time_weapon_idle: 0.0,
                ..Default::default()
            },
        );
        let mut extras = BTreeMap::new();
        let mut events = Vec::new();
        let mut sounds = Vec::new();
        let mut anims = Vec::new();
        let cmd = GoldSrcUserCmd {
            msec: 10,
            ..Default::default()
        };
        predict_weapon_step_ex(
            &mut state,
            &mut extras,
            &cmd,
            0,
            1,
            true,
            false,
            true,
            true,
            &mut events,
            &mut sounds,
            &mut anims,
        );
        assert_eq!(
            anims,
            vec![PredictedViewAnim {
                seq: expected_seq,
                body: 0
            }],
            "weapon {wid} (state={weapon_state}, clip={clip}) idle seq mismatch"
        );
        let w = state.weapon.weapons.get(&(wid as u8)).unwrap();
        assert!(
            (w.m_fl_time_weapon_idle - expected_idle_time).abs() < 1e-4,
            "weapon {wid} idle timer expected {expected_idle_time}, got {}",
            w.m_fl_time_weapon_idle
        );

        // Also ensure reload does not prematurely fire idle.
        anims.clear();
        state
            .weapon
            .weapons
            .get_mut(&(wid as u8))
            .unwrap()
            .m_fl_time_weapon_idle = 0.0;
        let reload_cmd = GoldSrcUserCmd {
            msec: 10,
            buttons: IN_RELOAD,
            ..Default::default()
        };
        state.vuser[3] = Vec3::new(0.0, 30.0, 0.0);
        predict_weapon_step_ex(
            &mut state,
            &mut extras,
            &reload_cmd,
            0,
            1,
            true,
            false,
            true,
            true,
            &mut events,
            &mut sounds,
            &mut anims,
        );
    }
}
