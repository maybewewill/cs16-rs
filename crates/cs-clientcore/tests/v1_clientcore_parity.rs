//! Wave 1 ClientCore & Proto48 1:1 parity tests:
//! - Track 1.4: `cl_updaterate "60"` default + `ex_interp` clamping
//! - Track 2.1.c: `MOVETYPE_TOSS` `weaponbox` & `MOVETYPE_BOUNCE` grenade frame-0 visibility
//!   (zero `ex_interp` culling) & synthesized `cur_msg_time` `animtime` retention
//! - Track 2.4: All-28-weapon `PredictedViewAnim` (`EV_WeaponAnimation`) queue, `emit_fx` replay
//!   suppression, `time_weapon_idle = 1.5` on deploy, consecutive shotgun `insert` retriggers,
//!   grenade pullpin/throw, C4 arming/drop, knife slash/stab/shield
//! - Track 2.5: `ClCorpse` `CorpseRecord` scaling, pruning, and `NewRound` clearing
//! - Track 3.1.c/d: `2.0x` recoil parity across rifles/pistols/Glock18(`100.0`)/shotguns/Elites/
//!   snipers, remote shooter pitch unpacking, M3/XM1014 mid-reload `+attack` abort & auto-pump,
//!   SG552 zoomed `maxspeed = 200.0`, C4 plant `maxspeed = 1.0`, GoldSrc `prediction_error` decay
//! - Tracks 3.2/3.3/4.5/5.1: Build 10210 25B `Brass`, 25s `SG_Smoke` multi-puff retention on
//!   `first: false`, `{bproof1` + `TE_SPARKS`, `{bigshot1..5`, `TE_PLAYERDECAL`, per-weapon
//!   Build 10210 shot attenuations, `Geiger`/`Train`/`Scenario`, `SetView`, `DemoFrameData::Event`.

mod predict_support;

use std::collections::BTreeMap;

use cs_clientcore::connection::{Connection, ConnectionConfig};
use cs_clientcore::cvars::ClientCvars;
use cs_clientcore::demo::{DemoPlayer, DemoRecorder};
use cs_clientcore::entities::{ModelKind, movetype};
use cs_clientcore::events::{
    BulletType, EventFx, EventQueue, FxEnv, angle_vectors, bullet_impact_spec, char_tex, fev,
    weapon_shot_attenuation,
};
use cs_clientcore::frames::{ClientFrames, Frame, FrameEntity};
use cs_clientcore::hud::ClientEffects;
use cs_clientcore::interp::{EmitInputs, InterpSettings};
use cs_clientcore::precache::PrecacheTables;
use cs_clientcore::predict::{LocalState, PredictInputs, Predictor};
use cs_clientcore::resources::res_type;
use cs_clientcore::sound::SoundCommand;
use cs_clientcore::tempents::{
    FxRandom, ModelRef, NoWorld, ParticleEffect, RenderEffect, TempEnts, te_bounce,
};
use cs_clientcore::weapons_predict::{
    DEFAULT_FOV, IN_ATTACK, IN_ATTACK2, IN_RELOAD, PLAYER_CAN_SHOOT, PLAYER_HOLDING_SHIELD,
    PLAYER_IN_BOMB_ZONE, PredictWeaponExtras, PredictedViewAnim, WPNSTATE_GLOCK18_BURST_MODE,
    apply_weapon_deploy_ex, deploy_anim_for_weapon_ex, predict_weapon_step_ex, weapon_id,
};
use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::delta::{GoldSrcEntityState, GoldSrcUserCmd, GoldSrcWeaponData};
use cs_proto48::demo::{DemoEvent, DemoEventArgs};
use cs_proto48::event::{EventArgs, WireEvent};
use cs_proto48::messages::{
    ENTITY_NORMAL, PacketEntitiesMsg, ResourceEntry, ServerInfoMsg, SvcMessage, SvcParseContext,
    entity_schema_name, write_svc_resourcelist, write_svc_serverinfo, write_svc_setview,
    write_svc_usermsg,
};
use cs_proto48::tempent::TempEffect;
use cs_proto48::usermsg::{CsUserMsg, UserMsgRegistry};
use cs_transport::{LoopbackHub, PeerAddr};
use glam::Vec3;

fn resource_entry(res_kind: u8, name: &str, index: u16) -> ResourceEntry {
    ResourceEntry {
        res_type: res_kind,
        filename: name.to_string(),
        index,
        download_size: 0,
        flags: 0,
        md5: None,
        reserved: None,
    }
}

fn precache_models_and_events(models: &[&str], events: &[&str], decals: &[&str]) -> PrecacheTables {
    let mut t = PrecacheTables::default();
    let mut entries = Vec::new();
    for (i, &m) in models.iter().enumerate() {
        entries.push(resource_entry(res_type::MODEL, m, i as u16 + 1));
    }
    for (i, &e) in events.iter().enumerate() {
        entries.push(resource_entry(res_type::EVENTSCRIPT, e, i as u16 + 1));
    }
    for (i, &d) in decals.iter().enumerate() {
        entries.push(resource_entry(res_type::DECAL, d, i as u16 + 1));
    }
    t.add(&entries);
    t
}

// =========================================================================
// 1. Track 1.4 + Track 2.1.c: `MOVETYPE_TOSS` weaponbox frame-0 visibility
// =========================================================================

#[test]
fn movetype_toss_weaponbox_is_visible_at_frame_zero_and_preserves_animtime() {
    let cvars = ClientCvars::new();
    assert_eq!(cvars.string("cl_updaterate"), "60");
    let mut settings = InterpSettings::default();
    settings.apply_cvars(&cvars);
    assert!((settings.interp - 0.1).abs() < 1e-6);

    let precache =
        precache_models_and_events(&["maps/de_dust2.bsp", "models/w_ak47.mdl"], &[], &[]);
    let mut frames = ClientFrames::new();
    frames.entities.max_clients = 32;
    frames.entities.playernum = 0;
    frames.settings = settings.clone();

    let mut ctx = SvcParseContext::new();
    ctx.max_clients = 32;
    let pack =
        |ctx: &SvcParseContext, is_delta: bool, from: Option<u8>, state: &GoldSrcEntityState| {
            let name = entity_schema_name(state.number, ENTITY_NORMAL, 32);
            let schema = ctx.deltas.get(name).expect("entity schema");
            let mut entities = BTreeMap::new();
            entities.insert(state.number, (ENTITY_NORMAL, state.to_delta(schema)));
            SvcMessage::PacketEntities(Box::new(PacketEntitiesMsg {
                is_delta,
                delta_from_seq: from,
                expected_count: 1,
                entities,
                removed: Vec::new(),
            }))
        };

    // Server time 10.0: newly dropped `weaponbox` (`MOVETYPE_TOSS`, wire `animtime == 0.0`).
    let mut wb_state = GoldSrcEntityState {
        number: 42,
        entity_type: ENTITY_NORMAL,
        modelindex: 2,
        movetype: movetype::TOSS,
        origin: Vec3::new(100.0, 200.0, 64.0),
        angles: Vec3::new(0.0, 45.0, 0.0),
        animtime: 0.0,
        ..Default::default()
    };
    ctx.last_incoming_seq = 1;
    frames.handle(&SvcMessage::Time(10.0), &ctx, &precache, 1, 10.0);
    frames.handle(
        &pack(&ctx, false, None, &wb_state),
        &ctx,
        &precache,
        1,
        10.0,
    );
    // Render right after spawn: `t = 10.01 - 0.10 = 9.91 < t1 (10.0)`!
    frames.clock.time = 10.01;

    // Frame 0 (`t = 0.00s` after spawn, inside `ex_interp` window): weaponbox MUST be visible!
    let emitted0 = frames.emit(&EmitInputs::default());
    let vis0 = emitted0
        .entities
        .iter()
        .find(|e| e.number == 42)
        .expect("dropped MOVETYPE_TOSS weaponbox MUST NOT be culled during ex_interp window!");
    assert_eq!(vis0.model, ModelKind::Studio);
    assert!((vis0.origin - Vec3::new(100.0, 200.0, 64.0)).length() < 1e-3);

    // Synthesized `cur_msg_time` animtime must NOT have been overwritten back to `0.0` by emit!
    let ent = frames.entities.get(42).unwrap();
    assert!(
        (ent.curstate.animtime - 10.0).abs() < 1e-4,
        "link_packet_entities must preserve synthesized cur_msg_time animtime, got {}",
        ent.curstate.animtime
    );

    // Packet 2 at 10.05s: weaponbox moved mid-air (`wire animtime` still `0.0`).
    wb_state.origin = Vec3::new(120.0, 200.0, 56.0);
    ctx.last_incoming_seq = 2;
    frames.handle(&SvcMessage::Time(10.05), &ctx, &precache, 2, 10.05);
    frames.handle(
        &pack(&ctx, true, Some(1), &wb_state),
        &ctx,
        &precache,
        2,
        10.05,
    );

    // While `t = 9.95 < 10.0`, remains clamped to spawn pose `(100, 200, 64)` (zero pop/backtrack!).
    frames.clock.time = 10.05;
    let emitted1 = frames.emit(&EmitInputs::default());
    let vis1 = emitted1.entities.iter().find(|e| e.number == 42).unwrap();
    assert!((vis1.origin - Vec3::new(100.0, 200.0, 64.0)).length() < 1e-3);

    // At `clock.time = 10.125`, `t = 10.025` is halfway between 10.00 and 10.05 -> interpolated!
    frames.clock.time = 10.125;
    let emitted2 = frames.emit(&EmitInputs::default());
    let vis2 = emitted2.entities.iter().find(|e| e.number == 42).unwrap();
    assert!(
        (vis2.origin - Vec3::new(110.0, 200.0, 60.0)).length() < 0.2,
        "expected smooth midpoint interpolation, got {:?}",
        vis2.origin
    );
}

// =========================================================================
// 2. Track 2.4: All 28 weapons + C4 `PredictedViewAnim` queue & M3 reload
// =========================================================================

#[test]
fn all_28_weapons_emit_predicted_view_anims_only_on_first_prediction() {
    let all_weapons = [
        weapon_id::P228,
        weapon_id::SCOUT,
        weapon_id::HEGRENADE,
        weapon_id::XM1014,
        weapon_id::C4,
        weapon_id::MAC10,
        weapon_id::AUG,
        weapon_id::SMOKEGRENADE,
        weapon_id::ELITE,
        weapon_id::FIVESEVEN,
        weapon_id::UMP45,
        weapon_id::SG550,
        weapon_id::GALIL,
        weapon_id::FAMAS,
        weapon_id::USP,
        weapon_id::GLOCK18,
        weapon_id::AWP,
        weapon_id::MP5N,
        weapon_id::M249,
        weapon_id::M3,
        weapon_id::M4A1,
        weapon_id::TMP,
        weapon_id::G3SG1,
        weapon_id::FLASHBANG,
        weapon_id::DEAGLE,
        weapon_id::SG552,
        weapon_id::AK47,
        weapon_id::KNIFE,
        weapon_id::P90,
    ];
    assert_eq!(all_weapons.len(), 29);

    for wid in all_weapons {
        let mut state = LocalState::default();
        state.iuser[2] = PLAYER_CAN_SHOOT;
        let mut extras = BTreeMap::new();
        let mut events = Vec::new();
        let mut sounds = Vec::new();
        let mut anims = Vec::new();

        // Deploy via weaponselect with `runfuncs = true, cl_lw = true` emits draw anim AND sets idle timer = 1.5s.
        let select_cmd = GoldSrcUserCmd {
            msec: 10,
            weaponselect: wid as u8,
            ..Default::default()
        };
        predict_weapon_step_ex(
            &mut state,
            &mut extras,
            &select_cmd,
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
        let expected_draw = deploy_anim_for_weapon_ex(wid, 0, false);
        assert_eq!(
            anims,
            vec![PredictedViewAnim {
                seq: expected_draw,
                body: 0
            }],
            "weapon {wid} must emit deploy PredictedViewAnim"
        );
        let idle_timer = state.weapon.weapons[&(wid as u8)].m_fl_time_weapon_idle;
        assert!(
            (idle_timer - 1.5).abs() < 1e-4,
            "weapon {wid} deploy must set time_weapon_idle = 1.5, got {idle_timer}"
        );

        // Replay (`runfuncs = false`) MUST emit ZERO view anims!
        anims.clear();
        state.weapon.next_attack = 0.0;
        if let Some(w) = state.weapon.weapons.get_mut(&(wid as u8)) {
            w.m_fl_time_weapon_idle = 0.0;
            w.m_i_clip = 5;
        }
        let idle_cmd = GoldSrcUserCmd {
            msec: 10,
            ..Default::default()
        };
        predict_weapon_step_ex(
            &mut state,
            &mut extras,
            &idle_cmd,
            0,
            2,
            true,
            false,
            false, // replay!
            true,
            &mut events,
            &mut sounds,
            &mut anims,
        );
        assert!(
            anims.is_empty(),
            "weapon {wid} replay (runfuncs=false) must NEVER emit view anims"
        );

        // First-time prediction (`runfuncs = true`) emits `WeaponIdle` for EVERY weapon!
        if let Some(w) = state.weapon.weapons.get_mut(&(wid as u8)) {
            w.m_fl_time_weapon_idle = 0.0;
        }
        predict_weapon_step_ex(
            &mut state,
            &mut extras,
            &idle_cmd,
            0,
            3,
            true,
            false,
            true,
            true,
            &mut events,
            &mut sounds,
            &mut anims,
        );
        assert_eq!(
            anims.len(),
            1,
            "weapon {wid} must emit WeaponIdle PredictedViewAnim when idle timer expires"
        );
    }
}

#[test]
fn m3_shotgun_reload_consecutive_inserts_auto_pump_empty_attack_and_mid_reload_abort() {
    let mut state = LocalState::default();
    state.vuser[3] = glam::Vec3::new(1.0, 90.0, 0.0);
    state.iuser[2] = PLAYER_CAN_SHOOT;
    let mut extras = BTreeMap::new();
    let mut anims = Vec::new();
    let mut events = Vec::new();
    let mut sounds = Vec::new();
    state.weapon.weapons.insert(
        weapon_id::M3 as u8,
        GoldSrcWeaponData {
            m_i_id: weapon_id::M3,
            m_i_clip: 5,
            ..Default::default()
        },
    );
    apply_weapon_deploy_ex(
        &mut state,
        &mut extras,
        weapon_id::M3,
        true,
        true,
        &mut anims,
    );
    state.weapon.next_attack = 0.0;
    state
        .weapon
        .weapons
        .get_mut(&(weapon_id::M3 as u8))
        .unwrap()
        .m_fl_time_weapon_idle = 0.0;
    anims.clear();

    let run = |state: &mut LocalState,
               extras: &mut BTreeMap<i32, PredictWeaponExtras>,
               buttons: u16,
               old: u16,
               msec: u8,
               seed: u32,
               events: &mut Vec<_>,
               sounds: &mut Vec<_>,
               anims: &mut Vec<PredictedViewAnim>| {
        let cmd = GoldSrcUserCmd {
            msec,
            buttons,
            ..Default::default()
        };
        predict_weapon_step_ex(
            state, extras, &cmd, old, seed, true, false, true, true, events, sounds, anims,
        );
        state.weapon.post_run_cmd(msec);
    };

    // 1. Tap +reload once then release: must pump 3 shells (5 -> 8) automatically, emitting
    //    `start_reload (5)`, three distinct `insert (3)` retriggers, and `after_reload (4)`!
    run(
        &mut state,
        &mut extras,
        IN_RELOAD,
        0,
        50,
        1,
        &mut events,
        &mut sounds,
        &mut anims,
    );
    for i in 0..80u32 {
        run(
            &mut state,
            &mut extras,
            0,
            0,
            50,
            10 + i,
            &mut events,
            &mut sounds,
            &mut anims,
        );
        if state.weapon.weapons[&(weapon_id::M3 as u8)].m_f_in_special_reload == 0
            && state.weapon.weapons[&(weapon_id::M3 as u8)].m_i_clip == 8
        {
            break;
        }
    }
    assert_eq!(state.weapon.weapons[&(weapon_id::M3 as u8)].m_i_clip, 8);
    let seqs: Vec<i32> = anims.iter().map(|a| a.seq).collect();
    assert_eq!(
        seqs,
        vec![5, 3, 3, 3, 4],
        "M3 reload must emit start_reload(5), 3x consecutive insert(3), after_reload(4)"
    );

    // 2. Mid-reload `+attack` immediately aborts reload and fires!
    state
        .weapon
        .weapons
        .get_mut(&(weapon_id::M3 as u8))
        .unwrap()
        .m_i_clip = 4;
    anims.clear();
    events.clear();
    run(
        &mut state,
        &mut extras,
        IN_RELOAD,
        0,
        50,
        100,
        &mut events,
        &mut sounds,
        &mut anims,
    );
    // Advance past 0.55s `start_reload` into shell `insert` (stage 2) where `next_attack == 0`.
    for i in 0..13u32 {
        run(
            &mut state,
            &mut extras,
            0,
            0,
            50,
            101 + i,
            &mut events,
            &mut sounds,
            &mut anims,
        );
    }
    assert_eq!(
        state.weapon.weapons[&(weapon_id::M3 as u8)].m_f_in_special_reload,
        2,
        "should be mid-shell-insert"
    );
    assert!(
        state.weapon.next_attack <= 0.0,
        "insert timer must NOT block next_attack"
    );
    run(
        &mut state,
        &mut extras,
        IN_ATTACK,
        0,
        50,
        150,
        &mut events,
        &mut sounds,
        &mut anims,
    );
    assert_eq!(events.len(), 1, "+attack mid-reload must immediately fire!");
    assert_eq!(
        state.weapon.weapons[&(weapon_id::M3 as u8)].m_f_in_special_reload,
        0
    );
    assert_eq!(state.weapon.weapons[&(weapon_id::M3 as u8)].m_i_clip, 3);

    // 3. Empty `+attack` starts shotgun reload (`start_reload = 5`).
    state
        .weapon
        .weapons
        .get_mut(&(weapon_id::M3 as u8))
        .unwrap()
        .m_i_clip = 0;
    state
        .weapon
        .weapons
        .get_mut(&(weapon_id::M3 as u8))
        .unwrap()
        .m_fl_next_primary_attack = 0.0;
    anims.clear();
    events.clear();
    run(
        &mut state,
        &mut extras,
        IN_ATTACK,
        0,
        50,
        200,
        &mut events,
        &mut sounds,
        &mut anims,
    );
    assert!(events.is_empty());
    assert_eq!(
        state.weapon.weapons[&(weapon_id::M3 as u8)].m_f_in_special_reload,
        1
    );
    assert_eq!(anims, vec![PredictedViewAnim { seq: 5, body: 0 }]);
}

#[test]
fn grenade_c4_sg552_and_knife_prediction_parity() {
    // Grenade: pullpin (1) -> release -> throw (2) -> draw (3).
    let mut state = LocalState::default();
    state.iuser[2] = PLAYER_CAN_SHOOT;
    let mut extras = BTreeMap::new();
    let mut anims = Vec::new();
    let mut events = Vec::new();
    let mut sounds = Vec::new();
    apply_weapon_deploy_ex(
        &mut state,
        &mut extras,
        weapon_id::HEGRENADE,
        true,
        true,
        &mut anims,
    );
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
    assert_eq!(anims.last(), Some(&PredictedViewAnim { seq: 1, body: 0 })); // pullpin
    for _ in 0..12 {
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
    }
    assert!(anims.contains(&PredictedViewAnim { seq: 2, body: 0 })); // throw

    // C4: plant in bomb zone freezes `maxspeed = 1.0`, emits pressbutton (3) then drop (2) at 2.25s.
    let mut c4 = LocalState::default();
    c4.iuser[2] = PLAYER_CAN_SHOOT | PLAYER_IN_BOMB_ZONE;
    let mut c4_ex = BTreeMap::new();
    let mut c4_anims = Vec::new();
    apply_weapon_deploy_ex(
        &mut c4,
        &mut c4_ex,
        weapon_id::C4,
        true,
        true,
        &mut c4_anims,
    );
    c4.weapon.next_attack = 0.0;
    c4_anims.clear();
    step(
        &mut c4,
        &mut c4_ex,
        IN_ATTACK,
        0,
        50,
        &mut c4_anims,
        &mut events,
        &mut sounds,
    );
    assert_eq!(c4.maxspeed, 1.0, "C4 plant must freeze maxspeed = 1.0");
    assert_eq!(c4_anims, vec![PredictedViewAnim { seq: 3, body: 0 }]); // pressbutton
    for _ in 0..55 {
        step(
            &mut c4,
            &mut c4_ex,
            IN_ATTACK,
            IN_ATTACK,
            50,
            &mut c4_anims,
            &mut events,
            &mut sounds,
        );
    }
    assert!(c4_anims.contains(&PredictedViewAnim { seq: 2, body: 0 })); // drop

    // SG552: zoomed maxspeed = 200.0; reload resets FOV = 90.0 and maxspeed = 235.0.
    let mut sg = LocalState::default();
    sg.vuser[3] = glam::Vec3::new(1.0, 90.0, 0.0);
    sg.iuser[2] = PLAYER_CAN_SHOOT;
    sg.weapon.weapons.insert(
        weapon_id::SG552 as u8,
        GoldSrcWeaponData {
            m_i_id: weapon_id::SG552,
            m_i_clip: 20,
            ..Default::default()
        },
    );
    let mut sg_ex = BTreeMap::new();
    let mut sg_anims = Vec::new();
    apply_weapon_deploy_ex(
        &mut sg,
        &mut sg_ex,
        weapon_id::SG552,
        true,
        true,
        &mut sg_anims,
    );
    sg.weapon.next_attack = 0.0;
    step(
        &mut sg,
        &mut sg_ex,
        IN_ATTACK2,
        0,
        10,
        &mut sg_anims,
        &mut events,
        &mut sounds,
    );
    assert_eq!(sg.weapon.fov, 55.0);
    assert_eq!(sg.maxspeed, 200.0, "SG552 zoomed maxspeed must be 200.0");
    step(
        &mut sg,
        &mut sg_ex,
        IN_RELOAD,
        0,
        10,
        &mut sg_anims,
        &mut events,
        &mut sounds,
    );
    assert_eq!(sg.weapon.fov, DEFAULT_FOV);
    assert_eq!(
        sg.maxspeed, 235.0,
        "SG552 reload must restore unzoomed maxspeed 235.0"
    );

    // Knife: miss timers 0.35s slash / 1.0s stab; shield slash 1.0s / 1.2s seq 2.
    let mut kn = LocalState::default();
    kn.iuser[2] = PLAYER_CAN_SHOOT | PLAYER_HOLDING_SHIELD;
    let mut kn_ex = BTreeMap::new();
    let mut kn_anims = Vec::new();
    apply_weapon_deploy_ex(
        &mut kn,
        &mut kn_ex,
        weapon_id::KNIFE,
        true,
        true,
        &mut kn_anims,
    );
    kn.weapon.next_attack = 0.0;
    let cmd = GoldSrcUserCmd {
        msec: 10,
        buttons: IN_ATTACK,
        ..Default::default()
    };
    predict_weapon_step_ex(
        &mut kn,
        &mut kn_ex,
        &cmd,
        0,
        1,
        true,
        false,
        true,
        true,
        &mut events,
        &mut sounds,
        &mut kn_anims,
    );
    let w = &kn.weapon.weapons[&(weapon_id::KNIFE as u8)];
    assert_eq!(kn.weapon.weaponanim, 2);
    assert!((w.m_fl_next_primary_attack - 1.0).abs() < 1e-4);
    assert!((w.m_fl_next_secondary_attack - 1.2).abs() < 1e-4);
}

// =========================================================================
// 3. Track 3.1.c/d: 2.0x recoil parity, Glock18 scale 100.0, remote pitch,
//    and GoldSrc prediction_error offset decay
// =========================================================================

#[test]
fn bullet_recoil_2x_parity_glock_scale_and_remote_pitch_unpack() {
    let precache = precache_models_and_events(
        &[],
        &[
            "events/ak47.sc",
            "events/glock18.sc",
            "events/m3.sc",
            "events/elite_left.sc",
            "events/elite_right.sc",
        ],
        &[],
    );
    let viewangles = Vec3::new(10.0, 90.0, 0.0);
    let pre_punch = Vec3::new(-3.0, 1.5, 0.0);

    for (wid, ev_idx, is_glock_burst) in [
        (weapon_id::AK47, 1u16, false),
        (weapon_id::GLOCK18, 2u16, false),
        (weapon_id::GLOCK18, 2u16, true),
        (weapon_id::M3, 3u16, false),
        (weapon_id::ELITE, 5u16, false),
    ] {
        let mut state = LocalState::default();
        state.iuser[2] = PLAYER_CAN_SHOOT;
        state.punchangle = pre_punch;
        let mut extras = BTreeMap::new();
        state.weapon.weapons.insert(
            wid as u8,
            GoldSrcWeaponData {
                m_i_id: wid,
                m_i_clip: 10,
                m_i_weapon_state: if is_glock_burst {
                    WPNSTATE_GLOCK18_BURST_MODE
                } else {
                    0
                },
                ..Default::default()
            },
        );
        let mut anims = Vec::new();
        apply_weapon_deploy_ex(&mut state, &mut extras, wid, true, true, &mut anims);
        state.weapon.next_attack = 0.0;
        let mut events = Vec::new();
        let mut sounds = Vec::new();
        let cmd = GoldSrcUserCmd {
            msec: 10,
            buttons: IN_ATTACK,
            viewangles,
            ..Default::default()
        };
        predict_weapon_step_ex(
            &mut state,
            &mut extras,
            &cmd,
            0,
            42,
            true,
            false,
            true,
            true,
            &mut events,
            &mut sounds,
            &mut anims,
        );
        assert_eq!(events.len(), 1);
        let mut args = events[0].args;
        args.entindex = 1;
        if wid == weapon_id::GLOCK18 {
            // Glock18 MUST scale by 100.0 (NOT 10_000.0)!
            assert_eq!(args.iparam1, (pre_punch.x * 100.0) as i32);
            assert_eq!(args.iparam2, (pre_punch.y * 100.0) as i32);
        }

        // Fire through `EventQueue` and verify bullet `forward` matches `viewangles + 2.0 * pre_punch`!
        let mut entities = BTreeMap::new();
        entities.insert(
            1,
            GoldSrcEntityState {
                number: 1,
                ..Default::default()
            },
        );
        let mut env = FxEnv::new(1.0, &precache, &entities, &NoWorld);
        env.local_player = 1;
        let mut q = EventQueue::default();
        q.push_local(ev_idx, args);
        let fired = q.fire_due(&env, &mut FxRandom::new(7));
        let EventFx::Weapon(wfx) = &fired[0].fx else {
            panic!("expected weapon fx");
        };
        let b = wfx.bullets.as_ref().unwrap();
        let (expected_fwd, _, _) = angle_vectors(viewangles + pre_punch * 2.0);
        assert!(
            (b.forward - expected_fwd).length() < 1e-3,
            "wid {wid} (burst={is_glock_burst}) bullet forward {:?} != 2x punch {:?}",
            b.forward,
            expected_fwd
        );
    }

    // Remote shooter pitch unpacking: server packs `angles.x = -v_angle.x / 3.0`.
    // Both in-packet and out-of-packet remote events must unpack to exact `v_angle.x` ONCE (not 9x or 1/9x).
    let mut entities = BTreeMap::new();
    entities.insert(
        2,
        GoldSrcEntityState {
            number: 2,
            angles: Vec3::new(-10.0, 90.0, 0.0), // packed for looking DOWN at +30°
            ..Default::default()
        },
    );
    let mut env = FxEnv::new(1.0, &precache, &entities, &NoWorld);
    env.local_player = 1;
    let mut q = EventQueue::default();
    // Case A: invoker present in packet entities.
    q.handle(
        &SvcMessage::Event(vec![WireEvent {
            index: 1,
            packet_index: Some(0),
            fire_time: None,
            args: None,
        }]),
        &env,
    );
    // Case B: invoker absent from packet entities (`None` branch).
    q.handle(
        &SvcMessage::Event(vec![WireEvent {
            index: 1,
            packet_index: Some(99),
            fire_time: None,
            args: Some(EventArgs {
                entindex: 2,
                angles: Vec3::new(-10.0, 90.0, 0.0),
                ..Default::default()
            }),
        }]),
        &env,
    );
    let fired = q.fire_due(&env, &mut FxRandom::new(3));
    assert_eq!(fired.len(), 2);
    let (expect_down_30, _, _) = angle_vectors(Vec3::new(30.0, 90.0, 0.0));
    for (i, f) in fired.iter().enumerate() {
        let EventFx::Weapon(wfx) = &f.fx else {
            panic!();
        };
        assert!(
            (wfx.bullets.as_ref().unwrap().forward - expect_down_30).length() < 1e-3,
            "case {i} remote pitch unpacked wrong: {:?}",
            wfx.bullets.as_ref().unwrap().forward
        );
    }
}

#[test]
fn goldsrc_prediction_error_decay_does_not_damp_ongoing_movement() {
    let (_, world) = predict_support::server_map(predict_support::map_entities(None));
    let mut p = Predictor::new();
    p.set_world(Some(world));
    let precache = PrecacheTables::default();
    let frame1 = Frame {
        sequence: 1,
        valid: true,
        time: 1.0,
        received_time: 1.0,
        clientdata: Some(cs_proto48::delta::GoldSrcClientData {
            origin: Vec3::new(0.0, 0.0, 36.0),
            maxspeed: 250.0,
            ..Default::default()
        }),
        entities: vec![FrameEntity {
            state: GoldSrcEntityState {
                number: 1,
                origin: Vec3::new(0.0, 0.0, 36.0),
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
        f: &'a Frame,
        precache: &'a PrecacheTables,
    ) -> PredictInputs<'a> {
        PredictInputs {
            now,
            incoming_acknowledged: ack,
            outgoing_sequence: out,
            frame: Some(f),
            playernum: 0,
            max_clients: 32,
            precache,
            movevars: Default::default(),
            max_velocity: 2000.0,
            poses: &[],
            entities: None,
            remote_is_local: false,
            intermission: false,
        }
    }

    p.set_now(1.01);
    p.push_cmd(GoldSrcUserCmd {
        msec: 10,
        forwardmove: 250.0,
        ..Default::default()
    });
    p.packet_sent(1, 1, None);
    p.update(&make_inputs(1.01, 0, 2, &frame1, &precache));
    let pred1 = p.predicted_origin(1).unwrap();

    // Server disagrees by +4.0u on Y only (0.0 error on X).
    let mut frame2 = frame1.clone();
    frame2.sequence = 2;
    frame2.time = 1.02;
    frame2.clientdata.as_mut().unwrap().origin = pred1 + Vec3::new(0.0, 4.0, 0.0);
    p.set_now(1.02);
    p.push_cmd(GoldSrcUserCmd {
        msec: 10,
        forwardmove: 250.0,
        ..Default::default()
    });
    p.packet_sent(2, 1, None);
    p.update(&make_inputs(1.02, 1, 3, &frame2, &precache));
    let after = p.prediction().simorg;
    // Y error is smoothed (decays from 0 toward 4.0: ~0.4 after 10ms of 100ms smooth).
    assert!(after.y > 0.0 && after.y < 1.5, "Y should smooth: {after:?}");
    // X movement MUST NOT be dragged back toward `lastorigin`!
    let unsmoothed_x = p.predicted_origin(2).unwrap().x;
    assert!(
        (after.x - unsmoothed_x).abs() < 1e-3,
        "X movement must stay 100% undamped during Y correction: {} vs {}",
        after.x,
        unsmoothed_x
    );
}

// =========================================================================
// 4. Tracks 2.5, 3.2, 3.3, 4.5, 5.1: Brass, SG_Smoke, Decals, Attenuations,
//    CorpseRecord, Geiger/Train/Scenario, SetView, DemoFrameData::Event
// =========================================================================

#[test]
fn build_10210_brass_sg_smoke_25s_decals_and_shot_attenuations() {
    let precache = precache_models_and_events(
        &["models/rshell.mdl", "models/shotgunshell.mdl"],
        &[
            "events/createsmoke.sc",
            "events/decal_reset.sc",
            "events/awp.sc",
            "events/ak47.sc",
            "events/m4a1.sc",
            "events/usp.sc",
            "events/tmp.sc",
            "events/deagle.sc",
            "events/scout.sc",
            "events/g3sg1.sc",
            "events/sg550.sc",
            "events/m249.sc",
        ],
        &["{shot1", "{bproof1", "{bigshot1"],
    );
    let entities = BTreeMap::new();
    let mut env = FxEnv::new(10.0, &precache, &entities, &NoWorld);
    env.local_player = 1;
    env.right_hand = true;
    let mut fx = ClientEffects::with_seed(5);

    // 1. Build 10210 25-byte `Brass` UserMsg spawns shell with exact velocity & right-hand offset.
    let brass_msg = SvcMessage::UserMsg {
        id: 133,
        name: "Brass".into(),
        decoded: CsUserMsg::Brass {
            te_type: cs_proto48::tempent::te::MODEL,
            origin: Vec3::new(100.0, 0.0, 50.0),
            left: Vec3::new(0.0, -9.0, 0.0),
            velocity: Vec3::new(25.0, 60.0, 125.0),
            rotation: 90.0,
            model_index: 2,
            sound_type: te_bounce::SHOTSHELL,
            life: 25,
            player_id: 1,
        },
    };
    fx.handle(&brass_msg, &env);
    assert_eq!(fx.tempents.active().len(), 1);
    let shell = &fx.tempents.active()[0];
    assert_eq!(shell.model, ModelRef::Precached(2));
    assert!((shell.origin - Vec3::new(100.0, 9.0, 50.0)).length() < 0.25);
    assert!((shell.velocity - Vec3::new(25.0, 60.0, 125.0)).length() < 0.25);
    assert!((shell.die - 12.5).abs() < 1e-4);

    // 2. `SG_Smoke`: BOTH `first: true` AND `first: false` spawn puffs; cloud stays opaque past 25s!
    fx.events.queue(
        fev::SERVER,
        1,
        0.0,
        10.0,
        EventArgs {
            origin: Vec3::new(0.0, 0.0, 0.0),
            iparam2: 1,
            bparam2: 0,
            ..Default::default()
        },
        Vec3::ZERO,
    );
    fx.update(&env, 800.0);
    let after_detonate = fx.tempents.active_smoke_puff_count();
    // GAP-118: the retail burst is 18 `CPartSmokeGrenade` puffs (+ the 19 of the second ring).
    assert!(
        after_detonate == 18 || after_detonate == 18 + 19,
        "{after_detonate}"
    );

    // Follow-up 1Hz `SG_Smoke` tick (`first: false`, `iparam2 = 4`) MUST NOT be dropped!
    env.time = 11.0;
    fx.events.queue(
        fev::SERVER,
        1,
        0.0,
        11.0,
        EventArgs {
            origin: Vec3::new(10.0, 10.0, 20.0),
            angles: Vec3::new(0.0, 0.0, 0.0),
            fparam1: 4.0,
            fparam2: -3.0,
            iparam1: 200,
            iparam2: 4,
            bparam2: 0,
            ..Default::default()
        },
        Vec3::ZERO,
    );
    fx.update(&env, 800.0);
    let after_tick = fx.tempents.active_smoke_puff_count();
    assert!(
        after_tick > after_detonate,
        "SG_Smoke follow-up tick must spawn supplemental puffs: {after_tick} vs {after_detonate}"
    );
    // At t = 34.0 (24s after detonate) the 19 stationary puffs of the second ring (30 s life)
    // are still there; the 20 s burst puffs are gone.
    env.time = 34.0;
    fx.update(&env, 800.0);
    assert!(
        fx.tempents.active_smoke_puff_count() >= 19,
        "the second ring must stay across the 25s window"
    );

    // 3. Bullet impact decals (`{bproof1` + `TE_SPARKS` on metal/vent/grate/computer; `{bigshot1..5` on heavy pen)
    //    and `TE_PLAYERDECAL`.
    let mut te = TempEnts::default();
    let mut rng = FxRandom::new(1);
    for mat in [
        char_tex::METAL,
        char_tex::VENT,
        char_tex::GRATE,
        char_tex::COMPUTER,
    ] {
        let spec = bullet_impact_spec(mat, BulletType::Mm556, 0, 0);
        assert_eq!(spec.decal_name, "{bproof1");
        assert!(spec.emit_sparks);
    }
    let heavy = bullet_impact_spec(char_tex::CONCRETE, BulletType::Mag338, 1, 2);
    assert_eq!(heavy.decal_name, "{bigshot3");
    assert!(!heavy.emit_sparks);
    te.spawn_bullet_impact(
        Vec3::new(10.0, 20.0, 30.0),
        0,
        char_tex::METAL,
        BulletType::Mm762,
        0,
        0,
        &precache,
        &NoWorld,
        &mut rng,
        1.0,
    );
    let effs = te.take_effects();
    assert!(effs.iter().any(|e| matches!(
        e,
        RenderEffect::Decal { decal_name: Some(n), .. } if n == "{bproof1"
    )));
    assert!(
        effs.iter()
            .any(|e| matches!(e, RenderEffect::Particles(ParticleEffect::Sparks { .. })))
    );
    let mut sounds = cs_clientcore::sound::SoundQueue::default();
    te.spawn_effect(
        &TempEffect::PlayerDecal {
            player: 3,
            position: Vec3::new(5.0, 6.0, 7.0),
            entity: 0,
            decal: 1,
        },
        1.0,
        &precache,
        &NoWorld,
        &mut rng,
        &mut sounds,
    );
    assert!(te.take_effects().iter().any(|e| matches!(
        e,
        RenderEffect::PlayerDecal {
            player: 3,
            decal: 1,
            ..
        }
    )));

    // 4. Exact Build 10210 per-weapon shot attenuations.
    assert!((weapon_shot_attenuation("awp", false) - 0.28).abs() < 1e-5);
    assert!((weapon_shot_attenuation("ak47", false) - 0.40).abs() < 1e-5);
    assert!((weapon_shot_attenuation("g3sg1", false) - 0.40).abs() < 1e-5);
    assert!((weapon_shot_attenuation("sg550", false) - 0.40).abs() < 1e-5);
    assert!((weapon_shot_attenuation("m249", false) - 0.52).abs() < 1e-5);
    assert!((weapon_shot_attenuation("m4a1", false) - 0.52).abs() < 1e-5);
    assert!((weapon_shot_attenuation("m4a1", true) - 1.40).abs() < 1e-5);
    assert!((weapon_shot_attenuation("usp", false) - 0.80).abs() < 1e-5);
    assert!((weapon_shot_attenuation("usp", true) - 2.00).abs() < 1e-5);
    assert!((weapon_shot_attenuation("tmp", false) - 1.60).abs() < 1e-5);
    assert!((weapon_shot_attenuation("scout", false) - 1.60).abs() < 1e-5);
    assert!((weapon_shot_attenuation("deagle", false) - 0.60).abs() < 1e-5);
}

#[test]
fn clcorpse_geiger_train_scenario_setview_and_demo_event_roundtrip() {
    let precache =
        precache_models_and_events(&[], &["events/ak47.sc", "events/decal_reset.sc"], &[]);
    let entities = BTreeMap::new();
    let mut env = FxEnv::new(5.0, &precache, &entities, &NoWorld);
    env.local_player = 1;
    let mut fx = ClientEffects::with_seed(9);

    // ClCorpse scaled `/ 128.0`, delay `/ 100.0`, pruned by `corpse_stay`, cleared on `NewRound`.
    fx.handle(
        &SvcMessage::UserMsg {
            id: 116,
            name: "ClCorpse".into(),
            decoded: CsUserMsg::ClCorpse {
                model: "gign".into(),
                origin: [128 * 10, -128 * 20, 128 * 36],
                angles: Vec3::new(0.0, 90.0, 0.0),
                time_diff: -250,
                sequence: 101,
                body: 2,
                team: 2,
                player_id: 3,
            },
        },
        &env,
    );
    assert_eq!(fx.hud.corpses.len(), 1);
    let c = &fx.hud.corpses[0];
    assert_eq!(c.model, "gign");
    assert!((c.origin - Vec3::new(10.0, -20.0, 36.0)).length() < 1e-4);
    assert!((c.delay - (-2.5)).abs() < 1e-4);
    assert_eq!((c.sequence, c.body, c.team, c.player_id), (101, 2, 2, 3));
    assert_eq!(c.spawn_time, 5.0);

    // Prune after `corpse_stay` expires.
    fx.set_corpse_stay(10.0);
    env.time = 16.0;
    fx.update(&env, 800.0);
    assert!(fx.hud.corpses.is_empty(), "expired corpse must be pruned");

    // Geiger emits `player/geiger1..6.wav`, Train updates gear, Scenario tracks `bombticking`.
    fx.handle(
        &SvcMessage::UserMsg {
            id: 65,
            name: "Geiger".into(),
            decoded: CsUserMsg::Unknown {
                name: "Geiger".into(),
                payload: vec![10], // 40 units -> 95% click chance!
            },
        },
        &env,
    );
    fx.handle(
        &SvcMessage::UserMsg {
            id: 71,
            name: "Train".into(),
            decoded: CsUserMsg::Unknown {
                name: "Train".into(),
                payload: vec![3],
            },
        },
        &env,
    );
    fx.handle(
        &SvcMessage::UserMsg {
            id: 130,
            name: "Scenario".into(),
            decoded: CsUserMsg::Scenario {
                active: true,
                sprite: "bombticking".into(),
                alpha: 255,
                flash: Some((139, 0)),
            },
        },
        &env,
    );
    assert_eq!(fx.hud.geiger_range, 10);
    assert_eq!(fx.hud.train_speed, 3);
    assert_eq!(fx.hud.scenario.as_ref().unwrap().sprite, "bombticking");

    let mut saw_geiger = false;
    for step in 0..15 {
        env.time = 16.0 + step as f64 * 0.1;
        fx.update(&env, 800.0);
        for cmd in fx.sounds.drain() {
            if let SoundCommand::Start(s) = cmd
                && s.name
                    .as_deref()
                    .is_some_and(|n| n.starts_with("player/geiger"))
            {
                saw_geiger = true;
            }
        }
    }
    assert!(saw_geiger, "Geiger must emit player/geiger1..6.wav clicks");

    // DemoFrameData::Event + SvcMessage::SetView roundtrip via DemoRecorder -> DemoPlayer!
    let mut rec = DemoRecorder::new("cs_assault", "cstrike", 0x1234, 48);
    let mut signon = MsgWriter::new();
    let info = ServerInfoMsg {
        protocol: 48,
        spawn_count: 1,
        map_crc: 0x1234,
        client_dll_md5: [0; 16],
        max_clients: 32,
        player_slot: 0,
        is_deathmatch: true,
        game_dir: "cstrike".into(),
        hostname: "test".into(),
        map_path: "maps/cs_assault.bsp".into(),
        map_cycle: String::new(),
        vac_secure: false,
    };
    write_svc_serverinfo(&mut signon, &info);
    write_svc_resourcelist(
        &mut signon,
        &[resource_entry(res_type::EVENTSCRIPT, "events/ak47.sc", 1)],
    );
    let reg = UserMsgRegistry::cs16_default();
    let mut play = MsgWriter::new();
    write_svc_setview(&mut play, 77); // security camera entity 77!
    rec.record_svc_packet(
        0.0,
        true,
        signon.as_slice(),
        Default::default(),
        [1, 0, 0, 0, 1, 0, 0],
    );
    rec.mark_signon_complete(0.1);
    rec.record_svc_packet(
        0.2,
        false,
        play.as_slice(),
        Default::default(),
        [2, 1, 0, 0, 2, 0, 0],
    );
    rec.record_event(
        0.3,
        DemoEvent {
            flags: fev::CLIENT as i32,
            index: 1,
            delay: 0.0,
            args: DemoEventArgs {
                flags: 0,
                entity_index: 1,
                origin: Vec3::new(10.0, 20.0, 30.0),
                angles: Vec3::new(0.0, 90.0, 0.0),
                velocity: Vec3::ZERO,
                ducking: 0,
                fparam1: 0.01,
                fparam2: -0.01,
                iparam1: 0,
                iparam2: 0,
                bparam1: 0,
                bparam2: 0,
            },
        },
    );
    let mut reset_cam = MsgWriter::new();
    write_svc_setview(&mut reset_cam, 1); // local player entity 1 clears view_entity!
    let _ = write_svc_usermsg(&mut reset_cam, &reg, &CsUserMsg::ResetHud);
    rec.record_svc_packet(
        0.5,
        false,
        reset_cam.as_slice(),
        Default::default(),
        [3, 2, 0, 0, 3, 0, 0],
    );

    let bytes = rec.finish().expect("finish demo");
    let mut player = DemoPlayer::from_bytes(&bytes).expect("parse demo");
    let fired1 = player.advance(0.25);
    assert_eq!(player.view_entity(), Some(77));
    let fired2 = player.advance(0.15);
    assert!(
        fired1
            .iter()
            .chain(fired2.iter())
            .any(|e| matches!(&e.fx, EventFx::Weapon(w) if w.weapon == "ak47")),
        "DemoFrameData::Event must fire AK47 weapon event during playback"
    );
    let _ = player.advance(0.3);
    assert_eq!(player.view_entity(), None);

    // Verify `Connection::view_entity()` and `drain_view_anims()` APIs compile and initialize cleanly.
    let hub = LoopbackHub::new();
    let ep = hub.connect();
    let _srv = hub.connect();
    let mut conn = Connection::new(
        ep,
        PeerAddr::Loopback(1),
        ConnectionConfig::new("tester", 1, "00000000000000000000000000000000"),
    );
    assert_eq!(conn.view_entity(), None);
    assert!(conn.predicted_view_anims().is_empty());
    assert!(conn.drain_view_anims().is_empty());
}
