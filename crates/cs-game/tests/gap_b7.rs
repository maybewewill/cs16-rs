//! Batch B7 behavioural regression tests against retail CS 1.6 Build 10210 (`mp.dll` / `hw.dll` /
//! `swds.dll`):
//! - GAP-068: unknown `ClientCommand` emits `#Game_unknown_command` (truncated to 127 bytes).
//! - GAP-069: `UpdateStatusBar` smoke blocking, `OBS_IN_EYE` target ignore, dead hostage filter.
//! - GAP-071: per-ammo pickup models (`w_shotbox.mdl` vs `w_9mmclip.mdl`), retail `item_generic`
//!   absence pin, map-placed vs dropped `item_thighpack` 30 s respawn.
//! - GAP-073: `AddToFullPack` `GoldSrcEntityState` (`spectator`, `EFLAG_FLESH_SOUND`) + mod hook.
//! - GAP-082: `FireBullets` underwater `TE_BUBBLETRAIL`, `FireBullets3` solid-break guard, knife
//!   flesh hit sound on hostages (`Classify` == `CLASS_HUMAN_PASSIVE`).
//! - GAP-103: `bot_goto_mark`, `bot_memory_usage`, `bot_kick` quota decrement + retail `netname`
//!   pin, `bot_defer_to_human` C4 handoff.
//! - GAP-104: `mapcycle.txt` `\minplayers\N`/`\maxplayers\N` case-sensitivity retail pin (INVALID).
//! - GAP-247: `FuncVehicle` retail 6-sound table (`vehicle1..4,6,7`, no `vehicle5.wav`).
//! - GAP-263: `LightEnvironment` 4th brightness scalar + qrad curve + named switchable entity.
//! - GAP-289: `FuncVehicle::Blocked` rider carry / knockback / 0.85x slowdown / 150 crush +
//!   `CLASS_VEHICLE` driver kill attribution (`DeathMsg` killer 0 `"vehicle"`, driver frags/money).
//! - GAP-298: `CustomWeaponRegistry` unbind on drop/death/remove_all_items + `WeaponBox` custom
//!   `w_model` and rebind on pickup.

#![forbid(unsafe_code)]

mod common;

use std::sync::{Arc, Mutex};

use common::{
    Bench, command, discover, enter, entity, join, map_named, run_cmd, spawn_at, spawns,
    stub_spawns,
};
use cs_assets::bsp::{BspMap, BspModel, ClipNode, Entity, Leaf, LightmapAtlas, Node, Plane};
use cs_assets::nav::{
    HidingSpot, HidingSpotFlags, NavArea, NavAttribute, NavDir, NavFile, SpotEncounter, SpotOrder,
};
use cs_bot::nav_mesh::NavMesh;
use cs_engine::collision::{CONTENTS_EMPTY, CONTENTS_SOLID, CONTENTS_WATER};
use cs_engine::consts::{
    EF_MUZZLEFLASH, EF_NODRAW, FL_ONGROUND, FL_SPECTATOR, SOLID_NOT, SOLID_TRIGGER,
};
use cs_engine::{
    ConsoleOutcome, EngineApi, FullPackCtx, GameDll, LinkSnapshot, ServerConfig, ServerMap,
};
use cs_game::bullets::Bullet;
use cs_game::mod_hooks::{self, CsHookSink, give_custom_weapon, register_custom_weapon};
use cs_game::player::DEAD_DEAD;
use cs_game::weapons::{BulletType, WeaponId};
use cs_game::{CsGame, GameState};
use cs_mod_api::{CustomWeaponSpec, HookAction, HookPhase};
use cs_proto48::delta::{GoldSrcEntityState, GoldSrcUserCmd};
use cs_proto48::messages::SvcMessage;
use cs_proto48::tempent::te;
use cs_proto48::usermsg::CsUserMsg;
use cs_sim::pm::consts::{IN_ATTACK, IN_ATTACK2, IN_BACK};
use cs_vfs::Vfs;
use glam::Vec3;

fn retail_vfs() -> Option<Vfs> {
    if let Some(vfs) = discover() {
        return Some(vfs);
    }
    let require =
        std::env::var_os("CS16_REQUIRE_RETAIL").is_some_and(|v| !v.is_empty() && v != "0");
    if require {
        panic!(
            "CS16_REQUIRE_RETAIL=1 set but retail Half-Life / cstrike VFS could not be discovered"
        );
    }
    eprintln!("skipping retail-asset check: Half-Life / cstrike directory not found");
    None
}

fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn console_text(out: ConsoleOutcome) -> String {
    match out {
        ConsoleOutcome::Output(s) => s,
        other => format!("{other:?}"),
    }
}

fn press(game: &mut CsGame, eng: &mut EngineApi<'_>, slot: u8, buttons: u16) {
    let id = eng.client_edict(slot);
    let viewangles = eng.ent(id).unwrap().v_angle;
    eng.ent_mut(id).unwrap().button = i32::from(buttons);
    run_cmd(
        game,
        eng,
        slot,
        &GoldSrcUserCmd {
            msec: 10,
            buttons,
            viewangles,
            ..Default::default()
        },
        0,
    );
}

fn spawned_bench(max_clients: u8, extra: Vec<cs_assets::bsp::Entity>) -> Bench {
    let mut map = spawns(4, 4);
    map.extend(extra);
    let mut b = Bench::with_userinfo(ServerMap::stub_with_entities("test", map), max_clients, &[]);
    b.idle_cmds = true;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
    });
    b.step(2);
    b
}

// ============================================================================
// GAP-068: Unknown ClientCommand emits #Game_unknown_command (127-byte cap)
// ============================================================================

#[test]
fn gap_068_unknown_client_command_emits_game_unknown_command_and_truncates() {
    let mut b = Bench::stub(stub_spawns());
    join(&mut b, 0, 2, 1);
    b.probe.clear_messages();

    command(&mut b, 0, "totally_unknown_cmd extra_arg");
    let unknown_msgs: Vec<_> = b
        .messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::TextMsg {
                dest,
                message,
                params,
            } if message == "#Game_unknown_command" => Some((dest, params)),
            _ => None,
        })
        .collect();
    assert_eq!(
        unknown_msgs,
        vec![(2, vec!["totally_unknown_cmd".to_string()])],
        "unknown client command must send HUD_PRINTCONSOLE #Game_unknown_command with argv[0]"
    );

    // Overlong command (> 127 bytes) is truncated at 127 UTF-8 bytes (`mp.dll 0x10063230`).
    b.probe.clear_messages();
    let long_cmd = "z".repeat(200);
    command(&mut b, 0, &long_cmd);
    let truncated: Vec<_> = b
        .messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::TextMsg {
                dest,
                message,
                params,
            } if message == "#Game_unknown_command" => Some((dest, params)),
            _ => None,
        })
        .collect();
    assert_eq!(truncated.len(), 1);
    assert_eq!(truncated[0].0, 2);
    assert_eq!(truncated[0].1.len(), 1);
    assert_eq!(truncated[0].1[0].len(), 127);

    // Known command (`timeleft`) must not emit `#Game_unknown_command`.
    b.probe.clear_messages();
    command(&mut b, 0, "timeleft");
    let bogus = b.messages().into_iter().any(|m| {
        matches!(
            m,
            CsUserMsg::TextMsg { message, .. } if message == "#Game_unknown_command"
        )
    });
    assert!(
        !bogus,
        "known client command must not emit #Game_unknown_command"
    );
}

// ============================================================================
// GAP-069: UpdateStatusBar smoke, OBS_IN_EYE, dead hostages
// ============================================================================

#[test]
fn gap_069_status_bar_blocks_smoke_ignores_obs_in_eye_target_and_dead_hostages() {
    let mut b = spawned_bench(4, vec![]);
    join(&mut b, 0, 2, 1);
    enter(&mut b, 1);
    join(&mut b, 1, 1, 1);
    enter(&mut b, 2);
    join(&mut b, 2, 1, 1);
    b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        game.end_freeze_period(eng);
    });
    b.step(4);

    // 1. Clear line of sight: CT slot 0 sees enemy T slot 1.
    b.probe.clear_messages();
    b.run(|game, eng| {
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 64.0));
        game.place_player(eng, 1, Vec3::new(260.0, 0.0, 64.0));
        game.place_player(eng, 2, Vec3::new(0.0, 2000.0, 64.0));
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.v_angle = Vec3::ZERO;
            v.angles = Vec3::ZERO;
        }
        game.update_client_data(eng, 0);
    });
    b.step(10);
    let saw_enemy = b
        .messages()
        .into_iter()
        .any(|m| matches!(m, CsUserMsg::StatusValue { index: 2, value: 2 }));
    assert!(
        saw_enemy,
        "slot 0 should see enemy slot 1 with clear line of sight"
    );

    // 2. Detonate a real smoke grenade between slot 0 and slot 1 -> status bar must clear/block.
    let smoke_id = b.run(|game, eng| {
        assert!(game.test_give_named_item(eng, 0, "weapon_smokegrenade"));
        assert!(game.select_weapon(eng, 0, WeaponId::SmokeGrenade));
        game.end_freeze_period(eng);
        game.set_next_attack(0, 0.0);
        if let Some(w) = game.weapon_mut(0, WeaponId::SmokeGrenade) {
            w.next_primary_attack = 0.0;
            w.next_secondary_attack = 0.0;
            w.time_weapon_idle = 0.0;
        }
        press(game, eng, 0, IN_ATTACK as u16);
        if let Some(w) = game.weapon_mut(0, WeaponId::SmokeGrenade) {
            w.time_weapon_idle = 0.0;
        }
        press(game, eng, 0, 0);
        let gid = game
            .grenades(eng)
            .into_iter()
            .last()
            .expect("smoke grenade spawned");
        let world = eng.world();
        if let Some(v) = eng.ent_mut(gid) {
            v.origin = Vec3::new(130.0, 0.0, 64.0);
            v.velocity = Vec3::ZERO;
            v.flags |= FL_ONGROUND;
            v.groundentity = Some(world);
        }
        eng.set_origin(gid, Vec3::new(130.0, 0.0, 64.0));
        gid
    });
    // Advance past the 1.5 s smoke fuse so SG_Detonate fires and activates the smoke cloud.
    b.step(200);
    // Let the previous 2 s status-bar hold expire while blocked by smoke.
    b.step(240);
    b.probe.clear_messages();
    b.run(move |game, eng| {
        let _ = smoke_id;
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 64.0));
        game.place_player(eng, 1, Vec3::new(260.0, 0.0, 64.0));
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.v_angle = Vec3::ZERO;
            v.angles = Vec3::ZERO;
        }
        game.update_client_data(eng, 0);
    });
    b.step(10);
    let saw_through_smoke = b
        .messages()
        .into_iter()
        .any(|m| matches!(m, CsUserMsg::StatusValue { index: 2, value: 2 }));
    assert!(
        !saw_through_smoke,
        "UpdateStatusBar must not identify enemies through an active smoke cloud"
    );

    // 3. OBS_IN_EYE: dead slot 0 follows living slot 1 looking at slot 2 -> must identify slot 2
    //    (edict index 3), NOT hit slot 1's own hull (edict index 2).
    b.run(|game, eng| {
        game.damage_player(eng, 0, None, 200.0, 0);
        game.place_player(eng, 1, Vec3::new(0.0, 1000.0, 64.0));
        game.place_player(eng, 2, Vec3::new(200.0, 1000.0, 64.0));
        let p0 = eng.client_edict(0);
        let p1 = eng.client_edict(1);
        if let Some(v) = eng.ent_mut(p1) {
            v.v_angle = Vec3::ZERO;
            v.angles = Vec3::ZERO;
        }
        if let Some(v) = eng.ent_mut(p0) {
            v.origin = Vec3::new(0.0, 1000.0, 64.0);
            v.v_angle = Vec3::ZERO;
            v.iuser1 = cs_game::observer::OBS_IN_EYE;
            v.iuser2 = i32::from(p1.index);
        }
    });
    b.probe.clear_messages();
    b.run(|game, eng| game.update_client_data(eng, 0));
    b.step(10);
    let obs_ids: Vec<i16> = b
        .messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::StatusValue { index: 2, value } => Some(value),
            _ => None,
        })
        .collect();
    assert!(
        obs_ids.contains(&3) && !obs_ids.contains(&2),
        "OBS_IN_EYE must ignore followed target (2) and identify player in front (3), got {obs_ids:?}"
    );

    // 4. Dead hostages must not trigger hostage StatusText.
    let mut b2 = spawned_bench(
        2,
        vec![entity(&[
            ("classname", "hostage_entity"),
            ("origin", "150 0 64"),
        ])],
    );
    join(&mut b2, 0, 2, 1);
    b2.step(4);
    let hostage_id = b2.run(|game, eng| {
        let h = eng
            .find_by_classname(None, "hostage_entity")
            .expect("hostage");
        eng.set_origin(h, Vec3::new(150.0, 0.0, 64.0));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 64.0));
        if let Some(v) = eng.ent_mut(eng.client_edict(0)) {
            v.v_angle = Vec3::ZERO;
            v.angles = Vec3::ZERO;
        }
        game.update_client_data(eng, 0);
        h
    });
    b2.step(25);
    let saw_living_hostage = b2
        .messages()
        .into_iter()
        .any(|m| matches!(m, CsUserMsg::StatusValue { index: 1, value: 3 }));
    assert!(
        saw_living_hostage,
        "living hostage should send SBAR_TARGETTYPE_HOSTAGE (StatusValue index=1, value=3)"
    );

    // Kill the hostage and wait past the 2 s status-bar hold; looking at the dead hostage must
    // never re-emit SBAR_TARGETTYPE_HOSTAGE.
    b2.run(move |_, eng| {
        if let Some(v) = eng.ent_mut(hostage_id) {
            v.deadflag = DEAD_DEAD;
            v.health = 0.0;
        }
    });
    b2.step(240);
    b2.probe.clear_messages();
    b2.run(|game, eng| game.update_client_data(eng, 0));
    b2.step(25);
    let saw_dead_hostage = b2
        .messages()
        .into_iter()
        .any(|m| matches!(m, CsUserMsg::StatusValue { index: 1, value: 3 }));
    assert!(
        !saw_dead_hostage,
        "UpdateStatusBar must exclude dead hostages (deadflag != DEAD_NO || health <= 0)"
    );
}

// ============================================================================
// GAP-071: Ammo models, item_generic retail pin, ItemThighPack 30 s respawn
// ============================================================================

#[test]
fn gap_071_ammo_models_item_generic_pin_and_thighpack_respawn() {
    // Retail Build 10210 pin: `item_generic` does not exist in `mp.dll`.
    assert!(
        cs_game::create_entity("item_generic").is_none(),
        "item_generic is absent from retail CS 1.6 mp.dll"
    );

    let mut b = spawned_bench(
        2,
        vec![
            entity(&[("classname", "ammo_buckshot"), ("origin", "200 0 64")]),
            entity(&[("classname", "ammo_9mm"), ("origin", "260 0 64")]),
            entity(&[("classname", "ammo_556nato"), ("origin", "320 0 64")]),
        ],
    );
    join(&mut b, 0, 2, 1);

    // Check per-ammo world models (`mp.dll 0x10055e70` vs `0x10055e50`).
    b.run(|_, eng| {
        let buck = eng
            .find_by_classname(None, "ammo_buckshot")
            .expect("ammo_buckshot");
        let nine = eng.find_by_classname(None, "ammo_9mm").expect("ammo_9mm");
        let nato = eng
            .find_by_classname(None, "ammo_556nato")
            .expect("ammo_556nato");
        let shotbox_idx = eng
            .model_index("models/w_shotbox.mdl")
            .expect("shotbox precached");
        let clip_idx = eng
            .model_index("models/w_9mmclip.mdl")
            .expect("9mmclip precached");
        assert_eq!(eng.ent(buck).unwrap().modelindex, shotbox_idx);
        assert_eq!(eng.ent(nine).unwrap().modelindex, clip_idx);
        assert_eq!(eng.ent(nato).unwrap().modelindex, clip_idx);
        assert_ne!(shotbox_idx, clip_idx);
    });

    // Map-placed `item_thighpack` (no SF_NORESPAWN): hides & materializes after 30 s (`0x10081d80`).
    let (map_kit, drop_kit) = b.run(|game, eng| {
        let mk = game
            .test_spawn_entity(eng, "item_thighpack", &kv(&[("origin", "400 0 64")]))
            .expect("map-placed item_thighpack");
        let dk = game
            .test_spawn_entity(
                eng,
                "item_thighpack",
                &kv(&[("origin", "460 0 64"), ("spawnflags", "1073741824")]),
            )
            .expect("dropped item_thighpack");
        (mk, dk)
    });

    // CT slot 0 picks up the dropped kit (SF_NORESPAWN) -> removed immediately.
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        game.touch(eng, drop_kit, p0);
        assert!(game.state().players[0].as_ref().unwrap().has_defuser);
        assert!(
            eng.ent(drop_kit).is_none(),
            "SF_NORESPAWN dropped item_thighpack must be removed on pickup"
        );
    });

    // Clear defuser, pick up map-placed kit -> hidden with EF_NODRAW, SOLID_NOT, nextthink +30s.
    let expected_think = b.run(move |game, eng| {
        game.test_set_defuser(0, false);
        let p0 = eng.client_edict(0);
        let now = eng.time();
        game.touch(eng, map_kit, p0);
        assert!(game.state().players[0].as_ref().unwrap().has_defuser);
        let v = eng
            .ent(map_kit)
            .expect("map-placed item_thighpack must not be deleted");
        assert_ne!(v.effects & EF_NODRAW, 0);
        assert_eq!(v.solid, SOLID_NOT);
        assert!((v.nextthink - (now + 30.0)).abs() < 0.05);
        v.nextthink
    });
    let _ = expected_think;

    // Trigger Materialize think -> clears EF_NODRAW, sets EF_MUZZLEFLASH + SOLID_TRIGGER, plays sound.
    b.probe.clear_messages();
    b.run(move |game, eng| {
        game.think(eng, map_kit);
        let v = eng.ent(map_kit).expect("materialized item_thighpack");
        assert_eq!(v.effects & EF_NODRAW, 0);
        assert_ne!(v.effects & EF_MUZZLEFLASH, 0);
        assert_eq!(v.solid, SOLID_TRIGGER);
    });
    b.step(4);
    let has_respawn_sound = b.run(|_, eng| eng.sound_index("items/suitchargeok1.wav").is_some());
    assert!(
        has_respawn_sound,
        "items/suitchargeok1.wav must be precached by ItemThighPack"
    );

    if let Some(vfs) = retail_vfs() {
        assert!(
            vfs.exists("models/w_shotbox.mdl"),
            "retail w_shotbox.mdl missing"
        );
        assert!(
            vfs.exists("models/w_9mmclip.mdl"),
            "retail w_9mmclip.mdl missing"
        );
        assert!(
            vfs.exists("sound/items/suitchargeok1.wav"),
            "retail items/suitchargeok1.wav missing"
        );
    }
}

// ============================================================================
// GAP-073: AddToFullPack state mutation (spectator, EFLAG_FLESH_SOUND) + hook
// ============================================================================

struct FullPackTestSink {
    calls: Arc<Mutex<Vec<(HookPhase, u16)>>>,
    override_ent: u16,
    hide_ent: Arc<Mutex<Option<u16>>>,
}

impl CsHookSink for FullPackTestSink {
    fn on_add_to_full_pack(
        &mut self,
        _g: &mut GameState,
        _eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &FullPackCtx<'_>,
        state: &mut GoldSrcEntityState,
    ) -> HookAction {
        self.calls.lock().unwrap().push((phase, ctx.ent));
        if phase == HookPhase::Pre {
            if *self.hide_ent.lock().unwrap() == Some(ctx.ent) {
                return HookAction::Supercede;
            }
            if ctx.ent == self.override_ent {
                state.rendermode = 5;
            }
        }
        HookAction::Continue
    }
}

#[test]
fn gap_073_add_to_full_pack_sets_spectator_flesh_sound_and_runs_mod_hook() {
    let mut b = spawned_bench(
        2,
        vec![
            entity(&[("classname", "hostage_entity"), ("origin", "150 0 64")]),
            entity(&[("classname", "info_target"), ("origin", "250 0 64")]),
        ],
    );
    join(&mut b, 0, 2, 1);
    enter(&mut b, 1);
    join(&mut b, 1, 1, 1);
    b.step(4);

    let (p1, hostage, wall) = b.run(|_, eng| {
        let p1 = eng.client_edict(1);
        let h = eng
            .find_by_classname(None, "hostage_entity")
            .expect("hostage");
        let w = eng
            .find_by_classname(None, "info_target")
            .expect("info_target");
        // Ensure info_target has a valid modelindex so AddToFullPack packs it.
        if let Some(v) = eng.ent_mut(w) {
            v.modelindex = 1;
        }
        (p1, h, w)
    });

    let calls = Arc::new(Mutex::new(Vec::new()));
    let hide_ent = Arc::new(Mutex::new(None));
    let calls_c = Arc::clone(&calls);
    let hide_c = Arc::clone(&hide_ent);
    b.run(move |game, _| {
        game.set_hook_sink(Box::new(FullPackTestSink {
            calls: calls_c,
            override_ent: hostage.index,
            hide_ent: hide_c,
        }));
    });

    let leaves = LinkSnapshot {
        leafnums: vec![1],
        headnode: -1,
        area: None,
    };

    // Living player -> spectator = 0, EFLAG_FLESH_SOUND (0x02) set.
    let l1 = leaves.clone();
    let (ok_p1, st_p1) = b.run(move |game, eng| {
        let mut st = GoldSrcEntityState::default();
        let ctx = FullPackCtx {
            ent: p1.index,
            ent_id: p1,
            viewer: 0,
            viewer_id: eng.client_edict(0),
            hostflags: 0,
            in_pvs: true,
            viewer_leaves: &l1,
        };
        let ok = game.add_to_full_pack(eng, &ctx, &mut st);
        (ok, st)
    });
    assert!(ok_p1);
    assert!(!st_p1.spectator);
    assert_ne!(
        st_p1.eflags & 0x02,
        0,
        "living player must have EFLAG_FLESH_SOUND"
    );

    // Spectator player (`FL_SPECTATOR`) is hidden from other viewers (`!is_host`), and packed
    // for itself (`is_host`) with `state.spectator = true` (`mp.dll 0x100604ee`).
    let l2 = leaves.clone();
    let (ok_spec_other, ok_spec_self, st_spec) = b.run(move |game, eng| {
        if let Some(v) = eng.ent_mut(p1) {
            v.flags |= FL_SPECTATOR;
        }
        let mut st_other = GoldSrcEntityState::default();
        let ctx_other = FullPackCtx {
            ent: p1.index,
            ent_id: p1,
            viewer: 0,
            viewer_id: eng.client_edict(0),
            hostflags: 0,
            in_pvs: true,
            viewer_leaves: &l2,
        };
        let ok_other = game.add_to_full_pack(eng, &ctx_other, &mut st_other);

        let mut st_self = GoldSrcEntityState::default();
        let ctx_self = FullPackCtx {
            ent: p1.index,
            ent_id: p1,
            viewer: 1,
            viewer_id: p1,
            hostflags: 0,
            in_pvs: true,
            viewer_leaves: &l2,
        };
        let ok_self = game.add_to_full_pack(eng, &ctx_self, &mut st_self);
        (ok_other, ok_self, st_self)
    });
    assert!(
        !ok_spec_other,
        "FL_SPECTATOR must be hidden from other viewers"
    );
    assert!(
        ok_spec_self,
        "FL_SPECTATOR must be packed for self (is_host)"
    );
    assert!(st_spec.spectator);

    // Hostage (`CLASS_HUMAN_PASSIVE`) -> EFLAG_FLESH_SOUND set + mod hook rendermode override.
    let l3 = leaves.clone();
    let (ok_h, st_h) = b.run(move |game, eng| {
        let mut st = GoldSrcEntityState::default();
        let ctx = FullPackCtx {
            ent: hostage.index,
            ent_id: hostage,
            viewer: 0,
            viewer_id: eng.client_edict(0),
            hostflags: 0,
            in_pvs: true,
            viewer_leaves: &l3,
        };
        let ok = game.add_to_full_pack(eng, &ctx, &mut st);
        (ok, st)
    });
    assert!(ok_h);
    assert_ne!(st_h.eflags & 0x02, 0, "hostage must have EFLAG_FLESH_SOUND");
    assert_eq!(
        st_h.rendermode, 5,
        "Pre hook mutation must persist on GoldSrcEntityState"
    );

    // `func_wall` (`CLASS_NONE`) -> EFLAG_FLESH_SOUND cleared.
    let l4 = leaves.clone();
    let (ok_w, st_w) = b.run(move |game, eng| {
        let mut st = GoldSrcEntityState {
            eflags: 0x02,
            ..Default::default()
        };
        let ctx = FullPackCtx {
            ent: wall.index,
            ent_id: wall,
            viewer: 0,
            viewer_id: eng.client_edict(0),
            hostflags: 0,
            in_pvs: true,
            viewer_leaves: &l4,
        };
        let ok = game.add_to_full_pack(eng, &ctx, &mut st);
        (ok, st)
    });
    assert!(ok_w);
    assert_eq!(
        st_w.eflags & 0x02,
        0,
        "non-flesh func_wall must clear EFLAG_FLESH_SOUND"
    );

    // Pre hook returning Supercede hides the entity.
    *hide_ent.lock().unwrap() = Some(hostage.index);
    let l5 = leaves.clone();
    let ok_hidden = b.run(move |game, eng| {
        let mut st = GoldSrcEntityState::default();
        let ctx = FullPackCtx {
            ent: hostage.index,
            ent_id: hostage,
            viewer: 0,
            viewer_id: eng.client_edict(0),
            hostflags: 0,
            in_pvs: true,
            viewer_leaves: &l5,
        };
        game.add_to_full_pack(eng, &ctx, &mut st)
    });
    assert!(
        !ok_hidden,
        "HookAction::Supercede in on_add_to_full_pack must suppress entity"
    );
    assert!(
        calls
            .lock()
            .unwrap()
            .iter()
            .any(|&(p, e)| p == HookPhase::Post && e == hostage.index),
        "Post phase must fire for packed entities"
    );
}

// ============================================================================
// GAP-082: Knife flesh hit on hostage, FireBullets bubbles, FireBullets3 solid
// ============================================================================

#[test]
fn gap_082_knife_uses_flesh_sound_on_hostage_and_fire_bullets_underwater_bubbles() {
    // 1. Knife swing & stab against a living hostage must emit flesh sounds, NOT knife_hitwall1.
    let mut b = spawned_bench(
        2,
        vec![entity(&[
            ("classname", "hostage_entity"),
            ("origin", "40 0 64"),
        ])],
    );
    join(&mut b, 0, 2, 1);
    b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        game.end_freeze_period(eng);
    });
    b.step(4);

    let (hit_wall_idx, stab_idx, flesh_indices) = b.run(|game, eng| {
        let h = eng
            .find_by_classname(None, "hostage_entity")
            .expect("hostage");
        eng.set_origin(h, Vec3::new(36.0, 0.0, 64.0));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 64.0));
        if let Some(v) = eng.ent_mut(eng.client_edict(0)) {
            v.v_angle = Vec3::ZERO;
            v.angles = Vec3::ZERO;
        }
        assert!(game.select_weapon(eng, 0, WeaponId::Knife));
        let wall = eng.sound_index("weapons/knife_hitwall1.wav");
        let stab = eng.sound_index("weapons/knife_stab.wav");
        let flesh: Vec<u16> = [
            "weapons/knife_hit1.wav",
            "weapons/knife_hit2.wav",
            "weapons/knife_hit3.wav",
            "weapons/knife_hit4.wav",
        ]
        .iter()
        .filter_map(|s| eng.sound_index(s))
        .collect();
        (wall, stab, flesh)
    });
    // Drain deploy sound before swinging, clear deploy timer, and issue primary attack.
    b.step(4);
    b.probe.clear_messages();
    b.run(|game, eng| {
        game.end_freeze_period(eng);
        game.set_next_attack(0, 0.0);
        if let Some(w) = game.weapon_mut(0, WeaponId::Knife) {
            w.next_primary_attack = 0.0;
            w.next_secondary_attack = 0.0;
        }
        press(game, eng, 0, IN_ATTACK as u16);
    });
    b.step(4);
    let swing_sounds: Vec<u16> = b
        .probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::Sound(s) => Some(s.sound_index),
            _ => None,
        })
        .collect();
    assert!(
        swing_sounds.iter().any(|s| flesh_indices.contains(s)),
        "knife swing on hostage must play flesh hit sound, got {swing_sounds:?} (flesh={flesh_indices:?})"
    );
    if let Some(w) = hit_wall_idx {
        assert!(
            !swing_sounds.contains(&w),
            "knife swing on hostage must NOT play knife_hitwall1.wav"
        );
    }

    // Secondary stab after cooldown.
    b.probe.clear_messages();
    b.run(|game, eng| {
        game.set_next_attack(0, 0.0);
        if let Some(w) = game.weapon_mut(0, WeaponId::Knife) {
            w.next_primary_attack = 0.0;
            w.next_secondary_attack = 0.0;
        }
        press(game, eng, 0, IN_ATTACK2 as u16);
    });
    b.step(4);
    let stab_sounds: Vec<u16> = b
        .probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::Sound(s) => Some(s.sound_index),
            _ => None,
        })
        .collect();
    assert!(
        stab_idx.is_some_and(|st| stab_sounds.contains(&st)),
        "knife stab on hostage must play knife_stab.wav, got {stab_sounds:?} (stab={stab_idx:?})"
    );

    // 2. Retail map (`de_aztec`): FireBullets underwater emits TE_BUBBLETRAIL (`114`), dry air
    //    emits none, and FireBullets3 hitting thick solid terminates cleanly via solid guard.
    let Some(vfs) = retail_vfs() else {
        return;
    };
    let map = map_named(&vfs, "de_aztec");
    let mut b_az = Bench::with_userinfo(map, 2, &[]);
    b_az.idle_cmds = true;
    b_az.step(4);
    b_az.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
    });
    join(&mut b_az, 0, 2, 1);
    b_az.step(4);

    // Find a verified underwater coordinate inside de_aztec's `func_water` volumes (at least
    // 10 units below the water surface so UTIL_BubbleTrail's >= 8 u depth check triggers).
    let water_pos = b_az.run(|_, eng| {
        let mut cur = None;
        while let Some(id) = eng.find_by_classname(cur, "func_water") {
            cur = Some(id);
            if let Some(v) = eng.ent(id) {
                let depth = v.absmax.z - v.absmin.z;
                if depth >= 16.0 {
                    let p = Vec3::new(
                        (v.absmin.x + v.absmax.x) * 0.5,
                        (v.absmin.y + v.absmax.y) * 0.5,
                        v.absmin.z + 4.0,
                    );
                    if eng.point_contents_ents(p) == CONTENTS_WATER {
                        return Some(p);
                    }
                }
            }
        }
        None
    });
    let water_pos = water_pos.expect("de_aztec must contain deep func_water CONTENTS_WATER region");

    // Dry-air buckshot: no TE_BUBBLETRAIL.
    b_az.probe.clear_messages();
    b_az.run(|game, eng| {
        let p0 = eng.ent(eng.client_edict(0)).unwrap().origin + Vec3::new(0.0, 0.0, 17.0);
        assert_ne!(eng.point_contents_ents(p0), CONTENTS_WATER);
        game.test_fire_buckshot(eng, 0, Vec3::ZERO, 1, p0, Vec3::ZERO, 512.0);
    });
    b_az.step(4);
    let dry_bubbles = b_az.probe.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::TempEntity { te_type, .. } if *te_type == te::BUBBLETRAIL
        )
    });
    assert!(
        !dry_bubbles,
        "dry-air FireBullets must not emit TE_BUBBLETRAIL"
    );

    // Underwater buckshot: must emit TE_BUBBLETRAIL (`mp.dll 0x1006ac6e`).
    b_az.probe.clear_messages();
    b_az.run(move |game, eng| {
        game.place_player(eng, 0, water_pos);
        game.test_fire_buckshot(eng, 0, Vec3::ZERO, 1, water_pos, Vec3::ZERO, 512.0);
    });
    b_az.step(4);
    let wet_bubbles = b_az.probe.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::TempEntity { te_type, .. } if *te_type == te::BUBBLETRAIL
        )
    });
    assert!(
        wet_bubbles,
        "underwater FireBullets must emit TE_BUBBLETRAIL"
    );

    // FireBullets3 solid-break guard (`bullets.rs:547-549`):
    // Enable `sv_cheats 1` + `sv_showimpacts 1` to assert impact counts directly:
    // (a) Starting inside deep world solid (`all_solid` / `start_solid` on step 0): breaks
    //     immediately with 0 recorded impacts (without the guard, records 3 impacts).
    // (b) Firing from empty air into thick solid ground (`step > 0` `start_solid`): records
    //     only the single surface impact, then breaks when the penetrated origin lands inside
    //     solid earth (without the guard, penetrates repeatedly inside solid).
    b_az.run(|game, eng| {
        eng.set_cvar("sv_cheats", "1");
        eng.set_cvar("sv_showimpacts", "1");

        // (a) Inside deep solid: 0 impacts.
        let solid_pt = Vec3::new(3500.0, 3500.0, 3500.0);
        assert_eq!(
            eng.point_contents_ents(solid_pt),
            CONTENTS_SOLID,
            "test point must lie inside world CONTENTS_SOLID"
        );
        game.state_mut().practice_impacts.clear();
        let bullet_solid = Bullet {
            src: solid_pt,
            dir: Vec3::X,
            spread: 0.0,
            distance: 8192.0,
            penetration: 3,
            kind: BulletType::Player762mm,
            damage: 36,
            range_modifier: 0.98,
            pistol: false,
            shared_rand: 0,
        };
        let _ = game.test_fire_bullets3(eng, 0, Some(WeaponId::Ak47), Vec3::ZERO, &bullet_solid);
        assert!(
            game.state().practice_impacts.is_empty(),
            "FireBullets3 starting inside solid must break on step 0 with 0 impacts, got {:?}",
            game.state().practice_impacts
        );

        // (b) Empty air straight down into thick solid floor: exactly 1 surface impact, then
        //     step 1 enters solid earth (39 u below entry) and breaks cleanly.
        let spawn_origin = eng
            .find_by_classname(None, "info_player_start")
            .and_then(|id| eng.ent(id))
            .map(|v| v.origin)
            .expect("de_aztec CT spawn");
        assert_eq!(
            eng.point_contents_ents(spawn_origin),
            CONTENTS_EMPTY,
            "spawn point must be in CONTENTS_EMPTY"
        );
        game.state_mut().practice_impacts.clear();
        let bullet_floor = Bullet {
            src: spawn_origin,
            dir: -Vec3::Z,
            spread: 0.0,
            distance: 8192.0,
            penetration: 3,
            kind: BulletType::Player762mm,
            damage: 36,
            range_modifier: 0.98,
            pistol: false,
            shared_rand: 0,
        };
        let _ = game.test_fire_bullets3(
            eng,
            0,
            Some(WeaponId::Ak47),
            Vec3::new(90.0, 0.0, 0.0),
            &bullet_floor,
        );
        assert_eq!(
            game.state().practice_impacts.len(),
            1,
            "FireBullets3 hitting thick solid floor must break at step 1 (1 impact, not 2-3), got {:?}",
            game.state().practice_impacts
        );
        let floor_hit = game.state().practice_impacts[0].origin;
        assert_eq!(
            eng.point_contents_ents(floor_hit - Vec3::Z * 39.0),
            CONTENTS_SOLID,
            "step 1 penetrated origin must lie inside thick world solid"
        );
    });
}

// ============================================================================
// GAP-103: bot_goto_mark, bot_memory_usage, bot_kick quota + prefix, C4 defer
// ============================================================================

fn test_nav_mesh() -> NavMesh {
    let mut a1 = NavArea {
        id: 1,
        attributes: NavAttribute::empty(),
        nw_corner: Vec3::new(-256.0, -256.0, 0.0),
        se_corner: Vec3::new(0.0, 256.0, 0.0),
        ne_z: 0.0,
        sw_z: 0.0,
        connections: [vec![], vec![2], vec![], vec![]],
        hiding_spots: vec![HidingSpot {
            id: 1,
            pos: Vec3::new(-128.0, 0.0, 0.0),
            flags: HidingSpotFlags::IN_COVER,
        }],
        approach_spots: vec![],
        encounters: vec![SpotEncounter {
            from_id: 1,
            from_dir: NavDir::West,
            to_id: 2,
            to_dir: NavDir::East,
            spots: vec![SpotOrder { spot_id: 1, t: 0.5 }],
        }],
        place_id: 0,
        ladders_up: vec![],
        ladders_down: vec![],
    };
    let a2 = NavArea {
        id: 2,
        attributes: NavAttribute::empty(),
        nw_corner: Vec3::new(0.0, -256.0, 0.0),
        se_corner: Vec3::new(256.0, 256.0, 0.0),
        ne_z: 0.0,
        sw_z: 0.0,
        connections: [vec![], vec![], vec![], vec![1]],
        hiding_spots: vec![],
        approach_spots: vec![],
        encounters: vec![],
        place_id: 0,
        ladders_up: vec![],
        ladders_down: vec![],
    };
    a1.id = 1;
    NavMesh::from_nav_file(NavFile {
        version: 5,
        bsp_size: 0,
        places: vec![],
        areas: vec![a1, a2],
        ladders: vec![],
    })
}

fn minimal_bsp_raw() -> Vec<u8> {
    let mut raw = vec![0u8; 4 + 15 * 8];
    raw[..4].copy_from_slice(&30i32.to_le_bytes());
    raw
}

/// Real flat floor BSP (`z < 0` solid across all 4 hulls) so bots stand and steer normally.
fn floor_bsp(name: &str, entities: Vec<Entity>) -> ServerMap {
    let leaf = |contents: i32| Leaf {
        contents,
        vis_offset: -1,
        mins: [0; 3],
        maxs: [0; 3],
        first_mark_surface: 0,
        num_mark_surfaces: 0,
        ambient_levels: [0; 4],
    };
    let planes = vec![
        Plane {
            normal: Vec3::Z,
            dist: 0.0,
            plane_type: 2,
        },
        Plane {
            normal: Vec3::Z,
            dist: 36.0,
            plane_type: 2,
        },
        Plane {
            normal: Vec3::Z,
            dist: 32.0,
            plane_type: 2,
        },
        Plane {
            normal: Vec3::Z,
            dist: 18.0,
            plane_type: 2,
        },
    ];
    let nodes = vec![
        Node {
            plane: 0,
            children: [-2, -1],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        },
        Node {
            plane: 0,
            children: [-2, -1],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 0,
            num_faces: 0,
        },
    ];
    let clipnodes = vec![
        ClipNode {
            plane: 1,
            children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
        },
        ClipNode {
            plane: 2,
            children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
        },
        ClipNode {
            plane: 3,
            children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
        },
        ClipNode {
            plane: 3,
            children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
        },
    ];
    let leafs = vec![leaf(CONTENTS_SOLID), leaf(CONTENTS_EMPTY)];
    let models = vec![BspModel {
        mins: Vec3::new(-4096.0, -4096.0, -64.0),
        maxs: Vec3::new(4096.0, 4096.0, 4096.0),
        origin: Vec3::ZERO,
        head_nodes: [0, 0, 1, 2],
        vis_leafs: 1,
        first_face: 0,
        num_faces: 0,
    }];
    let bsp = BspMap {
        name: name.into(),
        skyname: String::new(),
        entities,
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
        leafs,
        mark_surfaces: Vec::new(),
        edges: Vec::new(),
        surf_edges: Vec::new(),
        models,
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
    ServerMap::from_bsp(name, &minimal_bsp_raw(), Arc::new(bsp)).expect("BSP header")
}

#[test]
fn gap_103_bot_commands_quota_decrement_prefix_pin_and_human_c4_handoff() {
    let mut map = vec![entity(&[("classname", "worldspawn")])];
    for i in 0..4 {
        map.push(spawn_at(
            "info_player_start",
            &format!("{} 1500 36", 100 + 160 * i),
        ));
        map.push(spawn_at(
            "info_player_deathmatch",
            &format!("{} -1500 36", -100 - 160 * i),
        ));
    }
    map.push(entity(&[
        ("classname", "func_bomb_target"),
        ("origin", "0 -1500 0"),
    ]));
    let mut game = CsGame::new();
    game.enable_cvar_bot_quota();
    let cfg = ServerConfig {
        max_clients: 8,
        max_edicts: 256,
        max_update_rate: 102,
        ..ServerConfig::default()
    };
    let mut b = Bench::with_game(
        floor_bsp("de_test", map),
        cfg,
        &[],
        true,
        &[],
        game,
    );
    b.idle_cmds = true;
    let _ = b.server.console_command("mp_freezetime 0");
    let _ = b.server.console_command("mp_limitteams 0");
    let _ = b.server.console_command("mp_autoteambalance 0");
    let _ = b.server.console_command("bot_join_after_player 0");
    let _ = b.server.console_command("bot_stop 1");
    let _ = b.server.console_command("bot_defer_to_human 1");

    // Human slot 0 joins Terrorists, plus 2 Terrorist bots and 1 CT bot.
    join(&mut b, 0, 1, 1);
    let _ = b.server.console_command("bot_prefix [BOT]");
    let _ = b.server.console_command("bot_add_t Cliffe");
    let _ = b.server.console_command("bot_add_t Minh");
    let _ = b.server.console_command("bot_add_ct Goose");
    b.step(10);

    // 1. Human C4 handoff (`mp.dll 0x100880a0..0x10088293`): with bot_defer_to_human 1,
    //    every round C4 goes to human T (slot 0), never to a bot T.
    for round in 0..4 {
        b.run(|game, eng| game.restart_round_now(eng));
        b.step(4);
        let human_has_c4 =
            b.run(|game, _| game.state().players[0].as_ref().is_some_and(|p| p.has_c4));
        assert!(
            human_has_c4,
            "round {round}: bot_defer_to_human 1 must hand C4 to human Terrorist"
        );
    }

    // With bot_defer_to_human 0, C4 rotates across all living Ts including bots.
    let _ = b.server.console_command("bot_defer_to_human 0");
    let mut bot_got_c4 = false;
    for _ in 0..4 {
        b.run(|game, eng| game.restart_round_now(eng));
        b.step(4);
        if b.run(|game, eng| {
            (0..eng.max_clients()).any(|s| {
                eng.is_fake_client(s)
                    && game.state().players[usize::from(s)]
                        .as_ref()
                        .is_some_and(|p| p.has_c4)
            })
        }) {
            bot_got_c4 = true;
            break;
        }
    }
    assert!(
        bot_got_c4,
        "bot_defer_to_human 0 must allow C4 rotation to Terrorist bots"
    );

    // 2. `bot_memory_usage` (`mp.dll 0x10023cb0..0x10023db3`) reports real nav area, hiding spot,
    //    and encounter byte counts.
    b.run(|game, _| {
        game.test_set_nav_mesh(test_nav_mesh());
    });
    let mem_out = console_text(b.server.console_command("bot_memory_usage"));
    assert!(
        mem_out.contains("Memory usage:"),
        "unexpected output: {mem_out}"
    );
    assert!(
        mem_out.contains("bytes per bot"),
        "unexpected output: {mem_out}"
    );
    assert!(
        mem_out.contains("2 Navigation Areas @"),
        "expected 2 nav areas in bot_memory_usage: {mem_out}"
    );
    assert!(
        mem_out.contains("1 Hiding Spots @"),
        "expected 1 hiding spot in bot_memory_usage: {mem_out}"
    );
    assert!(
        mem_out.contains("Encounter Spot data =")
            && !mem_out.contains("Encounter Spot data = 0 bytes"),
        "expected non-zero encounter data in bot_memory_usage: {mem_out}"
    );

    // 3. `bot_goto_mark` (`mp.dll 0x10023bce..0x10023cad`): place the first living bot in area #1
    //    `(-128, 0, 36)`, mark area #2 (center `(128, 0, 0)`), issue `bot_goto_mark`, unpause
    //    (`bot_stop 0`), and step real frames to verify `bots.rs:3340-3358` actually steers the
    //    bot all the way to the marked area center (< 48 u arrival threshold).
    let first_bot_slot = b.run(|game, eng| {
        game.end_freeze_period(eng);
        let s = (0..eng.max_clients())
            .find(|&s| {
                eng.is_fake_client(s)
                    && game.state().players[usize::from(s)]
                        .as_ref()
                        .is_some_and(|p| p.alive)
            })
            .expect("living bot");
        game.place_player(eng, s, Vec3::new(-128.0, 0.0, 36.0));
        // Keep other bots/players far away so combat does not kill the walking bot.
        for other in 0..eng.max_clients() {
            if other != s && game.state().players[usize::from(other)].is_some() {
                game.place_player(eng, other, Vec3::new(0.0, 3000.0, 36.0));
            }
        }
        s
    });
    let mark_out = console_text(b.server.console_command("bot_nav_mark 2"));
    assert!(
        mark_out.contains("#2"),
        "expected marked area #2: {mark_out}"
    );
    let goto_out = console_text(b.server.console_command("bot_goto_mark"));
    assert!(
        goto_out.contains("#2") && goto_out.contains("128"),
        "bot_goto_mark should report moving bot to area #2 center (128, 0, 0): {goto_out}"
    );
    let _ = b.server.console_command("bot_stop 0");
    let target_xy = Vec3::new(128.0, 0.0, 0.0);
    let start_pos = b.run(move |_, eng| eng.ent(eng.client_edict(first_bot_slot)).unwrap().origin);
    let start_dist = (start_pos - target_xy).truncate().length();
    assert!(
        start_dist > 200.0,
        "bot must start well away from marked area #2 center, start_dist={start_dist}"
    );
    let mut min_dist = start_dist;
    for _ in 0..80 {
        b.step(5);
        let pos = b.run(move |_, eng| eng.ent(eng.client_edict(first_bot_slot)).unwrap().origin);
        let d = (pos - target_xy).truncate().length();
        if d < min_dist {
            min_dist = d;
        }
        if min_dist < 48.0 {
            break;
        }
    }
    assert!(
        min_dist < 48.0,
        "unpaused bot_goto_mark must steer the bot into marked area #2 (< 48 u arrival), start_dist={start_dist:.1}, min_dist={min_dist:.1}"
    );
    let _ = b.server.console_command("bot_stop 1");

    // 4. `bot_kill` retail full-netname pin (`mp.dll 0x10023121`): unprefixed `Minh` must not
    //    match `[BOT] Minh`; quoted `"[BOT] Minh"` slays the bot.
    let minh_slot = b.run(|_, eng| {
        (0..eng.max_clients())
            .find(|&s| {
                eng.is_fake_client(s)
                    && eng
                        .client_key(s, "name")
                        .is_some_and(|n| n.eq_ignore_ascii_case("[BOT] Minh"))
            })
            .expect("[BOT] Minh slot")
    });
    assert!(b.run(move |game, _| {
        game.state().players[usize::from(minh_slot)]
            .as_ref()
            .is_some_and(|p| p.alive)
    }));
    let kill_unprefixed = console_text(b.server.console_command("bot_kill Minh"));
    assert!(
        kill_unprefixed.contains("Killed 0"),
        "retail mp.dll 0x10023121 bot_kill matches full pev->netname only: {kill_unprefixed}"
    );
    assert!(
        b.run(move |game, _| {
            game.state().players[usize::from(minh_slot)]
                .as_ref()
                .is_some_and(|p| p.alive)
        }),
        "unprefixed bot_kill must leave [BOT] Minh alive"
    );
    let kill_quoted = console_text(b.server.console_command("bot_kill \"[BOT] Minh\""));
    assert!(
        kill_quoted.contains("Killed 1"),
        "quoted full netname bot_kill must slay [BOT] Minh: {kill_quoted}"
    );
    assert!(
        !b.run(move |game, _| {
            game.state().players[usize::from(minh_slot)]
                .as_ref()
                .is_some_and(|p| p.alive)
        }),
        "quoted bot_kill must leave [BOT] Minh dead"
    );

    // 5. `bot_kick` retail netname pin (`mp.dll 0x10023270`) + quota decrement (`0x100232b2`):
    //    unprefixed name does not match `[BOT] Cliffe`; quoted full netname kicks and decrements
    //    `bot_quota` by 1.
    let quota_before = b.run(|_, eng| eng.cvar_f32("bot_quota") as i32);
    assert_eq!(quota_before, 3);
    let unprefixed = console_text(b.server.console_command("bot_kick Cliffe"));
    assert!(
        unprefixed.contains("Kicked 0"),
        "retail mp.dll 0x10023270 matches full pev->netname only: {unprefixed}"
    );
    let quoted = console_text(b.server.console_command("bot_kick \"[BOT] Cliffe\""));
    assert!(
        quoted.contains("Kicked 1"),
        "quoted full netname must kick: {quoted}"
    );
    let quota_after = b.run(|_, eng| eng.cvar_f32("bot_quota") as i32);
    assert_eq!(
        quota_after,
        quota_before - 1,
        "bot_kick <name> must decrement bot_quota by 1 per retail mp.dll 0x100232b2"
    );
}

// ============================================================================
// GAP-247: FuncVehicle retail 6-sound table (no vehicle5.wav)
// ============================================================================

#[test]
fn gap_247_func_vehicle_uses_retail_six_sound_table_without_vehicle5() {
    let cases = [
        (0, "plats/vehicle3.wav"),
        (1, "plats/vehicle1.wav"),
        (2, "plats/vehicle2.wav"),
        (3, "plats/vehicle3.wav"),
        (4, "plats/vehicle4.wav"),
        (5, "plats/vehicle6.wav"),
        (6, "plats/vehicle7.wav"),
    ];
    for (idx, expected_wav) in cases {
        let idx_str = idx.to_string();
        let mut b = spawned_bench(
            1,
            vec![entity(&[
                ("classname", "func_vehicle"),
                ("sounds", &idx_str),
            ])],
        );
        b.run(move |_, eng| {
            assert!(
                eng.find_by_classname(None, "func_vehicle").is_some(),
                "func_vehicle sounds={idx} should spawn"
            );
            assert!(
                eng.sound_index(expected_wav).is_some(),
                "sounds={idx} must precache {expected_wav}"
            );
            assert!(
                eng.sound_index("plats/vehicle5.wav").is_none(),
                "non-existent retail sound plats/vehicle5.wav must never be precached"
            );
            assert!(eng.sound_index("plats/vehicle_brake1.wav").is_some());
            assert!(eng.sound_index("plats/vehicle_start1.wav").is_some());
        });
    }

    if let Some(vfs) = retail_vfs() {
        for wav in [
            "sound/plats/vehicle1.wav",
            "sound/plats/vehicle2.wav",
            "sound/plats/vehicle3.wav",
            "sound/plats/vehicle4.wav",
            "sound/plats/vehicle6.wav",
            "sound/plats/vehicle7.wav",
            "sound/plats/vehicle_brake1.wav",
            "sound/plats/vehicle_start1.wav",
        ] {
            assert!(
                vfs.exists(wav),
                "expected retail vehicle sound {wav} to exist"
            );
        }
        assert!(
            !vfs.exists("sound/plats/vehicle5.wav"),
            "retail CS 1.6 does not ship sound/plats/vehicle5.wav"
        );
    }
}

// ============================================================================
// GAP-263: LightEnvironment 4th scalar, qrad curve, named switchable entity
// ============================================================================

#[test]
fn gap_263_light_environment_scales_brightness_and_keeps_named_switchable_entity() {
    let mut b = spawned_bench(
        2,
        vec![
            entity(&[
                ("classname", "light_environment"),
                ("_light", "228 114 0 255"),
            ]),
            entity(&[
                ("classname", "light_environment"),
                ("targetname", "sun_switch"),
                ("style", "32"),
                ("_light", "255 255 255 200"),
            ]),
        ],
    );
    let named = b.run(|_, eng| {
        // Unnamed light_environment despawns; named one survives (`mp.dll 0x100829e9..0x10082a62`).
        let mut found = Vec::new();
        let mut cur = None;
        while let Some(id) = eng.find_by_classname(cur, "light_environment") {
            found.push(id);
            cur = Some(id);
        }
        assert_eq!(
            found.len(),
            1,
            "only the named switchable light_environment should survive spawn"
        );
        let named = found[0];
        assert_eq!(eng.ent(named).unwrap().targetname, "sun_switch");

        // Verify qrad curve on named `_light "255 255 255 200"`:
        // 255 * 200 / 255 = 200 -> pow(200/114, 0.6) * 264 = 369.9888 -> truncated to 369.
        assert_eq!(eng.cvar_f32("sv_skycolor_r"), 369.0);
        named
    });

    // Toggle off via `use_` -> style 32 switches to "a", then back to "m".
    b.probe.clear_messages();
    b.run(move |game, eng| {
        game.test_use_entity(eng, named);
        game.test_use_entity(eng, named);
    });
    b.step(4);
    let styles: Vec<String> = b
        .probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::LightStyle { index: 32, pattern } => Some(pattern.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        styles,
        vec!["a".to_string(), "m".to_string()],
        "named light_environment must toggle style 32 off (\"a\") and on (\"m\")"
    );
}

// ============================================================================
// GAP-289: FuncVehicle::Blocked + CLASS_VEHICLE driver kill attribution
// ============================================================================

#[test]
fn gap_289_func_vehicle_blocked_and_driver_kill_attribution() {
    let mut b = spawned_bench(4, vec![]);
    join(&mut b, 0, 2, 1); // CT driver
    enter(&mut b, 1);
    join(&mut b, 1, 1, 1); // T victim / rider
    enter(&mut b, 2);
    join(&mut b, 2, 2, 1); // CT teammate for TK test
    b.step(4);

    // 1. Verify `pev->dmg == 0` with `speed == 300` (`mp.dll 0x100ba6f2` `+0x1e0 = pev->dmg`):
    //    horizontal knockback must be 0 (not 300!), Z knockback +300, `v.velocity *= 0.85`,
    //    and `v.speed` untouched (`0x100ba73a..0x100ba76a`).
    b.run(|game, eng| {
        let id = eng.create_entity("func_vehicle").expect("edict");
        if let Some(v) = eng.ent_mut(id) {
            v.origin = Vec3::new(0.0, 0.0, 64.0);
            v.mins = Vec3::new(-40.0, -24.0, 0.0);
            v.maxs = Vec3::new(40.0, 24.0, 32.0);
        }
        assert!(game.spawn_entity(
            eng,
            id,
            "func_vehicle",
            &kv(&[
                ("speed", "300"),
                ("dmg", "0"),
                ("length", "80"),
                ("width", "48"),
            ]),
        ));
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, id, p0);
        game.test_use_entity_by(eng, id, p0);
        game.test_use_entity_by(eng, id, p0);
        assert!(mod_hooks::set_player_max_health(game.state_mut(), 1, 300.0));
        assert!(mod_hooks::set_player_health(
            game.state_mut(),
            eng,
            1,
            300.0
        ));
        let vel0 = eng.ent(id).unwrap().velocity;
        let spd0 = eng.ent(id).unwrap().speed;
        assert!(
            vel0.x > 200.0 && (vel0.x - spd0).abs() < 0.5,
            "forward gear should set matching positive speed/velocity, got vel={vel0:?}, spd={spd0}"
        );

        let p1 = eng.client_edict(1);
        game.place_player(eng, 1, Vec3::new(120.0, 0.0, 64.0));
        if let Some(v) = eng.ent_mut(p1) {
            v.flags &= !FL_ONGROUND;
            v.groundentity = None;
            v.velocity = Vec3::ZERO;
        }
        game.blocked(eng, id, p1);
        let push = eng.ent(p1).unwrap().velocity;
        let vel1 = eng.ent(id).unwrap().velocity;
        let spd1 = eng.ent(id).unwrap().speed;
        assert!(
            push.x.abs() < 0.01 && push.y.abs() < 0.01 && (push.z - 300.0).abs() < 0.1,
            "dmg=0, speed={spd0} must push (0, 0, 300) per mp.dll 0x100ba6f2, got {push:?}"
        );
        assert!(
            (vel1.x - vel0.x * 0.85).abs() < 0.5,
            "v.velocity must slow by 0.85x: before={vel0:?}, after={vel1:?}"
        );
        assert!(
            (spd1 - spd0).abs() < 0.01,
            "pev->speed must remain untouched by Blocked per mp.dll 0x100ba73a: before={spd0}, after={spd1}"
        );
        eng.remove_entity(id);
    });

    // 2. Reversing vehicle with `dmg = 50`, `speed = -66` (`velocity = (-66, 0, 0)`):
    let veh = b.run(|game, eng| {
        let id = eng.create_entity("func_vehicle").expect("edict");
        if let Some(v) = eng.ent_mut(id) {
            v.origin = Vec3::new(0.0, 0.0, 64.0);
            v.mins = Vec3::new(-40.0, -24.0, 0.0);
            v.maxs = Vec3::new(40.0, 24.0, 32.0);
        }
        assert!(game.spawn_entity(
            eng,
            id,
            "func_vehicle",
            &kv(&[
                ("speed", "165"),
                ("dmg", "50"),
                ("length", "80"),
                ("width", "48"),
            ]),
        ));
        // Mount slot 0 as driver and hold IN_BACK through `FuncVehicle::think` to reverse at -66.
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, id, p0);
        if let Some(v) = eng.ent_mut(p0) {
            v.button |= IN_BACK;
        }
        for _ in 0..8 {
            game.think(eng, id);
        }
        if let Some(v) = eng.ent_mut(p0) {
            v.button &= !IN_BACK;
        }
        id
    });

    // 2a. Standing rider on the vehicle (`FL_ONGROUND` + `groundentity == Some(veh)`) is carried
    //     unharmed with the vehicle's velocity (`mp.dll 0x100ba62b`).
    b.run(move |game, eng| {
        assert!(mod_hooks::set_player_health(
            game.state_mut(),
            eng,
            1,
            200.0
        ));
        let v_vel = eng.ent(veh).unwrap().velocity;
        assert!(v_vel.x < -60.0, "vehicle should be reversing, got {v_vel:?}");
        let p1 = eng.client_edict(1);
        game.place_player(eng, 1, Vec3::new(0.0, 0.0, 100.0));
        if let Some(v) = eng.ent_mut(p1) {
            v.flags |= FL_ONGROUND;
            v.groundentity = Some(veh);
            v.velocity = Vec3::ZERO;
        }
        game.blocked(eng, veh, p1);
        assert_eq!(
            game.state().players[1].as_ref().unwrap().health,
            200.0,
            "rider standing on func_vehicle must not be crushed"
        );
        assert!(
            (eng.ent(p1).unwrap().velocity - v_vel).length() < 0.01,
            "standing rider must inherit vehicle velocity"
        );
    });

    // 2b. Non-`FL_ONGROUND` blocker INSIDE the oriented cabin box (`[-40..40, -24..24, 64..128]`):
    //     gets knocked & slows `v.velocity`, but takes ZERO crush damage (`0x100ba857..0x100ba8c2`).
    b.run(move |game, eng| {
        let vel0 = eng.ent(veh).unwrap().velocity;
        let p1 = eng.client_edict(1);
        game.place_player(eng, 1, Vec3::new(0.0, 0.0, 80.0));
        if let Some(v) = eng.ent_mut(p1) {
            v.flags &= !FL_ONGROUND;
            v.groundentity = None;
            v.velocity = Vec3::ZERO;
        }
        game.blocked(eng, veh, p1);
        assert_eq!(
            game.state().players[1].as_ref().unwrap().health,
            200.0,
            "blocker inside oriented cabin box must take 0 crush damage"
        );
        let push = eng.ent(p1).unwrap().velocity;
        assert!(
            (push.z - 350.0).abs() < 0.5,
            "interior blocker above vehicle origin (+Z dir) must get dir*dmg + 300 = 350 Z, got {push:?}"
        );
        let vel1 = eng.ent(veh).unwrap().velocity;
        assert!(
            (vel1.x - vel0.x * 0.85).abs() < 0.5,
            "v.velocity must slow by 0.85x on interior block"
        );
    });

    // 2c. External enemy blocker at `(120, 0, 64)` against reversing (`speed = -66`) vehicle with
    //     `dmg = 50`:
    //     - pushed AWAY horizontally at `+50.0` (`dir * pev->dmg`), NOT pulled in at `-66.0`
    //     - `v.velocity` slows `0.85x` while `v.speed` stays `-66.0`
    //     - takes `150.0 DMG_CRUSH` (`200 -> 50 HP`)
    let (vel_before, vel_after, spd_before, spd_after, push_vec, hp_after_first_hit) =
        b.run(move |game, eng| {
            let v0 = eng.ent(veh).unwrap().velocity;
            let spd0 = eng.ent(veh).unwrap().speed;
            let p1 = eng.client_edict(1);
            game.place_player(eng, 1, Vec3::new(120.0, 0.0, 64.0));
            if let Some(v) = eng.ent_mut(p1) {
                v.flags &= !FL_ONGROUND;
                v.groundentity = None;
                v.velocity = Vec3::ZERO;
            }
            game.blocked(eng, veh, p1);
            let v1 = eng.ent(veh).unwrap().velocity;
            let spd1 = eng.ent(veh).unwrap().speed;
            let push = eng.ent(p1).unwrap().velocity;
            let hp = game.state().players[1].as_ref().unwrap().health;
            (v0, v1, spd0, spd1, push, hp)
        });
    assert!(
        (push_vec.x - 50.0).abs() < 0.5 && (push_vec.z - 300.0).abs() < 0.5,
        "reversing vehicle (dmg=50, speed=-66) must push blocker away (+50, 0, 300), got {push_vec:?}"
    );
    assert!(
        (vel_after.x - vel_before.x * 0.85).abs() < 0.5,
        "v.velocity must slow by 0.85x: before={vel_before:?}, after={vel_after:?}"
    );
    assert!(
        (spd_after - spd_before).abs() < 0.01,
        "pev->speed must stay intact across Blocked: before={spd_before}, after={spd_after}"
    );
    assert!(
        (hp_after_first_hit - 50.0).abs() < 0.5,
        "first crush hit must deal 150 DMG_CRUSH (200 -> 50 HP), got {hp_after_first_hit}"
    );

    //    Second hit finishes the 50 HP victim:
    //    - DeathMsg reports killer_index = 0, weapon = "vehicle" (`0x10087350`)
    //    - Driver (slot 0) receives +1 frag and +$300 (`0x10089820..0x1008983e`)
    b.probe.clear_messages();
    let money_before = b.run(move |game, eng| {
        let money = game.state().players[0].as_ref().unwrap().money;
        let p1 = eng.client_edict(1);
        game.place_player(eng, 1, Vec3::new(120.0, 0.0, 64.0));
        game.blocked(eng, veh, p1);
        money
    });
    b.step(4);

    let (driver_frags, driver_money, victim_alive) = b.run(move |game, _| {
        let frags = game.state().players[0].as_ref().unwrap().frags;
        let money = game.state().players[0].as_ref().unwrap().money;
        let alive = game.state().players[1].as_ref().unwrap().alive;
        (frags, money, alive)
    });
    assert!(
        !victim_alive,
        "second 150 DMG_CRUSH hit must kill 50 HP victim"
    );
    assert_eq!(driver_frags, 1, "vehicle driver must receive +1 frag");
    assert_eq!(
        driver_money,
        money_before + 300,
        "vehicle driver must receive +$300 kill award"
    );

    let death_msgs: Vec<_> = b
        .messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::DeathMsg {
                killer_id,
                victim_id,
                weapon,
                ..
            } => Some((killer_id, victim_id, weapon)),
            _ => None,
        })
        .collect();
    assert!(
        death_msgs.contains(&(0, 2, "vehicle".to_string())),
        "DeathMsg must report killer=0, victim=2, weapon=\"vehicle\" per mp.dll 0x10087350; got {death_msgs:?}"
    );

    // 3. Running over a teammate (slot 2 CT) attributes TK penalty (-1 frag, -$3300) to driver.
    let money_pre_tk = b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, veh, p0);
        game.test_use_entity_by(eng, veh, p0);
        let m = game.state().players[0].as_ref().unwrap().money;
        let p2 = eng.client_edict(2);
        game.place_player(eng, 2, Vec3::new(120.0, 0.0, 64.0));
        if let Some(v) = eng.ent_mut(p2) {
            v.flags &= !FL_ONGROUND;
            v.groundentity = None;
        }
        game.blocked(eng, veh, p2);
        m
    });
    let (frags_tk, money_tk) = b.run(|game, _| {
        (
            game.state().players[0].as_ref().unwrap().frags,
            game.state().players[0].as_ref().unwrap().money,
        )
    });
    assert_eq!(
        frags_tk, 0,
        "vehicle teamkill must subtract 1 frag from driver"
    );
    assert_eq!(
        money_tk,
        (money_pre_tk - 3300).max(0),
        "vehicle teamkill must deduct $3300 from driver"
    );
}

// ============================================================================
// GAP-298: CustomWeaponRegistry ownership lifecycle & WeaponBox custom w_model
// ============================================================================

#[test]
fn gap_298_custom_weapon_unbinds_on_drop_death_restart_and_preserves_weaponbox_identity() {
    // Register "golden_ak47" with a distinct precached w_model (`models/w_m4a1.mdl`, distinct
    // from stock `models/w_ak47.mdl`) and 2.5x damage multiplier.
    let mut game = CsGame::new();
    register_custom_weapon(
        game.state_mut(),
        None,
        CustomWeaponSpec {
            id_name: "golden_ak47".to_string(),
            base_weapon: WeaponId::Ak47 as i32 as u8,
            display_name: "Golden AK-47".to_string(),
            w_model: Some("models/w_m4a1.mdl".to_string()),
            damage_mult: 2.5,
            clip_size: Some(45),
            ..Default::default()
        },
    );
    let cfg = ServerConfig {
        max_clients: 4,
        max_edicts: 256,
        max_update_rate: 102,
        ..ServerConfig::default()
    };
    let mut b = Bench::with_game(
        ServerMap::stub_with_entities("test", spawns(4, 4)),
        cfg,
        &[],
        true,
        &[],
        game,
    );
    b.idle_cmds = true;
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
    });
    join(&mut b, 0, 2, 1);
    enter(&mut b, 1);
    join(&mut b, 1, 1, 1);
    b.step(4);

    let gold_w_idx = b.run(|game, eng| {
        assert!(give_custom_weapon(game.state_mut(), eng, 0, "golden_ak47"));
        assert_eq!(
            game.state()
                .custom_weapons
                .active_name_for(0, WeaponId::Ak47),
            Some("golden_ak47")
        );
        assert_eq!(mod_hooks::get_weapon_clip(game.state(), 0, 28), 45);
        let custom_idx = eng
            .model_index("models/w_m4a1.mdl")
            .expect("custom w_model precached");
        let stock_idx = eng
            .model_index("models/w_ak47.mdl")
            .expect("stock ak47 w_model precached");
        assert_ne!(custom_idx, stock_idx);
        custom_idx
    });

    // 1. Dropping "golden_ak47":
    //    - unbinds `(0, Ak47)` immediately
    //    - spawns a `weaponbox` wearing `models/w_ak47_gold.mdl`
    command(&mut b, 0, "drop weapon_ak47");
    let drop_box = b.run(move |game, eng| {
        assert_eq!(
            game.state()
                .custom_weapons
                .active_name_for(0, WeaponId::Ak47),
            None,
            "dropping a custom weapon must unbind (slot, WeaponId)"
        );
        let wb = eng
            .find_by_classname(None, "weaponbox")
            .expect("dropped weaponbox");
        assert_eq!(
            eng.ent(wb).unwrap().modelindex,
            gold_w_idx,
            "dropped WeaponBox must use custom w_model instead of stock w_ak47.mdl"
        );
        // Mark the box on the ground so slot 1 can pick it up.
        if let Some(v) = eng.ent_mut(wb) {
            v.flags |= FL_ONGROUND;
        }
        wb
    });

    // 2. Slot 1 touches the grounded WeaponBox -> picks up and rebinds "golden_ak47".
    b.run(move |game, eng| {
        if let Some(v) = eng.ent_mut(drop_box) {
            v.flags |= FL_ONGROUND;
        }
        let p1 = eng.client_edict(1);
        game.touch(eng, drop_box, p1);
        assert_eq!(
            game.state()
                .custom_weapons
                .active_name_for(1, WeaponId::Ak47),
            Some("golden_ak47"),
            "picking up a custom WeaponBox must rebind custom identity on picker"
        );
    });

    // 3. Slot 0 acquires a normal stock AK-47 -> must NOT inherit 2.5x damage from the old drop!
    let stock_dmg = b.run(|game, eng| {
        assert!(game.test_give_named_item(eng, 0, "weapon_ak47"));
        assert_eq!(
            game.state()
                .custom_weapons
                .active_name_for(0, WeaponId::Ak47),
            None
        );
        let hp_before = game.state().players[1].as_ref().unwrap().health;
        game.test_trace_attack(eng, 1, 0, Some(WeaponId::Ak47), 36.0, 2); // chest
        let hp_after = game.state().players[1].as_ref().unwrap().health;
        hp_before - hp_after
    });
    assert!(
        (stock_dmg - 36.0).abs() < 1.0,
        "stock AK-47 after drop must deal normal 36 dmg (not 2.5x = 90), got {stock_dmg}"
    );

    // 4. Slot 1 dies while holding "golden_ak47":
    //    - `(1, Ak47)` binding is cleared IMMEDIATELY on death
    //    - `PlayerDeathThink` -> `PackDeadPlayerItems` drops a `WeaponBox` with custom `w_model`
    b.run(|game, eng| {
        game.damage_player(eng, 1, None, 200.0, 0);
        assert_eq!(
            game.state()
                .custom_weapons
                .active_name_for(1, WeaponId::Ak47),
            None,
            "dying must immediately clear (slot, WeaponId) custom binding"
        );
    });
    // Run PlayerDeathThink on slot 1 so PackDeadPlayerItems packs the dead player's golden_ak47.
    let death_box = b.run(move |game, eng| {
        let p1 = eng.client_edict(1);
        game.think(eng, p1);
        let wb = eng
            .find_by_classname(None, "weaponbox")
            .expect("death weaponbox");
        assert_eq!(
            eng.ent(wb).unwrap().modelindex,
            gold_w_idx,
            "death-dropped WeaponBox must preserve custom w_model"
        );
        wb
    });
    let _ = death_box;

    // 5. Round restart + buying/giving a normal stock AK-47 to slot 1 -> no leak (normal damage).
    b.run(|game, eng| game.restart_round_now(eng));
    b.step(4);
    let post_restart_dmg = b.run(|game, eng| {
        assert_eq!(
            game.state()
                .custom_weapons
                .active_name_for(1, WeaponId::Ak47),
            None
        );
        assert!(game.test_give_named_item(eng, 1, "weapon_ak47"));
        assert_eq!(
            game.state()
                .custom_weapons
                .active_name_for(1, WeaponId::Ak47),
            None
        );
        let hp_before = game.state().players[0].as_ref().unwrap().health;
        game.test_trace_attack(eng, 0, 1, Some(WeaponId::Ak47), 36.0, 2);
        let hp_after = game.state().players[0].as_ref().unwrap().health;
        hp_before - hp_after
    });
    assert!(
        (post_restart_dmg - 36.0).abs() < 1.0,
        "stock AK-47 after death + round restart must deal normal 36 dmg, got {post_restart_dmg}"
    );
}
