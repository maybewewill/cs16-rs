//! Batch B8 behavioural regression tests for `cs-game` audit gaps:
//! - GAP-048: `WeaponBox` dropper grace (0.6s + hull separation) & `WorldShield` dropper grace (0.5s)
//! - GAP-050: `WaterMove` `FL_INWATER` reset before hazard block, lava 0.2s & slime 1.0s gating
//! - GAP-059: Player edict model matches all 8 CS class `.mdl`s and `vip.mdl`
//! - GAP-060: `player_anim` `speed > 135` preserves unfinished reload/attack upper body,
//!   same-sequence retrigger calls `reset_sequence_info`, retail `head_flinch`/`gut_flinch`
//! - GAP-066: `impulse 201` emits `TE_PLAYERDECAL` (not `TE_BSPDECAL`)
//! - GAP-078: Planted C4 emits `CsUserMsg::Scenario { active: true, sprite: "bombticking", ... }`,
//!   re-sends to late joiners, and clears on blow
//! - GAP-079: Glock18 burst `fire_remaining` scales punch by `100.0` (not `10000.0`)
//! - GAP-081: Tactical Shield adds `+0.2` `flShieldRatio` in `player::take_damage_with`
//! - GAP-086: Doors & Buttons (`SF_DOOR_USE_ONLY`, `func_water` default skin, default `lip = 8`,
//!   rotating door two-way swing, hostage touch-open, double-door linkage, `SF_MOMENTARY_NOT_SOLID`,
//!   door/button audio)
//! - GAP-093: ZBot climbs vertical `func_ladder` with `bot_on_ladder == true` and zero jumps
//! - GAP-095: ZBot `run_player_move` ticks at 100 Hz (not 30 Hz)
//! - GAP-097: ZBot CT gathers adjacent hostages and escorts trailing hostages into rescue zone
//! - GAP-100: ZBot door `+use` edge-pulsed `< 52u` (never at `>= 64u`) and shoots `func_breakable`
//! - GAP-228: ZBot human radio orders wired end-to-end (`followme`, `holdpos`, `needbackup`, `report`)
#![cfg(feature = "test-hooks")]

mod common;

use std::sync::Arc;

use common::{Bench, command, discover, entity, run_cmd, stub_spawns};
use cs_assets::bsp::{BspMap, BspModel, ClipNode, Entity, Leaf, LightmapAtlas, Node, Plane};
use cs_bot::tactics::BotTacticalState;
use cs_engine::collision::{CONTENTS_WATER, Hull};
use cs_engine::consts::{FL_INWATER, FL_ONGROUND, SOLID_NOT};
use cs_engine::{EdictId, EngineApi, GameDll, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_game::bots::{
    bot_cmd_tick_count, bot_follow_leader_id, bot_last_buttons, bot_on_ladder, bot_tactical_state,
    send_player_radio,
};
use cs_game::entity::{FCAP_IMPULSE_USE, GameEntity};
use cs_game::player::{ArmorType, Team};
use cs_game::weapons::WeaponId;
use cs_game::weapons::core::PlayerAnim;
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::messages::SvcMessage;
use cs_proto48::tempent::te;
use cs_proto48::usermsg::CsUserMsg;
use cs_sim::pm::consts::{IN_ATTACK, IN_ATTACK2, IN_JUMP, IN_USE};
use glam::Vec3;

const CONTENTS_EMPTY: i32 = -1;
const CONTENTS_SOLID: i32 = -2;
const CONTENT_SLIME: i32 = -4;
const CONTENT_LAVA: i32 = -5;

const ACT_RUN: i32 = 4;
const ACT_RANGE_ATTACK1: i32 = 28;
const ACT_RANGE_ATTACK2: i32 = 29;
const ACT_RELOAD: i32 = 32;

const HITGROUP_HEAD: i32 = 1;
const HITGROUP_STOMACH: i32 = 3;
const HITGROUP_LEFTARM: i32 = 4;

fn minimal_bsp_raw() -> Vec<u8> {
    let mut raw = vec![0u8; 4 + 15 * 8];
    raw[..4].copy_from_slice(&30i32.to_le_bytes());
    raw
}

/// Real `BspMap` with solid floor at `z = 0` and axis-aligned brush submodels (`*1`, `*2`, ...).
fn bsp_with_boxes(name: &str, entities: Vec<Entity>, boxes: &[(Vec3, Vec3)]) -> ServerMap {
    let leaf = |contents: i32| Leaf {
        contents,
        vis_offset: -1,
        mins: [0; 3],
        maxs: [0; 3],
        first_mark_surface: 0,
        num_mark_surfaces: 0,
        ambient_levels: [0; 4],
    };
    let mut planes = vec![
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
    let mut nodes = vec![Node {
        plane: 0,
        children: [-2, -1],
        mins: [0; 3],
        maxs: [0; 3],
        first_face: 0,
        num_faces: 0,
    }];
    let mut clipnodes = vec![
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
    let mut leafs = vec![leaf(CONTENTS_SOLID), leaf(CONTENTS_EMPTY)];
    let mut models = vec![BspModel {
        mins: Vec3::new(-4096.0, -4096.0, -64.0),
        maxs: Vec3::new(4096.0, 4096.0, 4096.0),
        origin: Vec3::ZERO,
        head_nodes: [0, 0, 1, 2],
        vis_leafs: 1,
        first_face: 0,
        num_faces: 0,
    }];

    for (k, &(bmin, bmax)) in boxes.iter().enumerate() {
        leafs.push(leaf(CONTENTS_SOLID));
        let mut head_nodes = [0i32; 4];
        for hull in [Hull::Point, Hull::Standing, Hull::Large, Hull::Crouched] {
            let ext = match hull {
                Hull::Point => Vec3::ZERO,
                Hull::Standing => Vec3::new(16.0, 16.0, 36.0),
                Hull::Large => Vec3::new(32.0, 32.0, 32.0),
                Hull::Crouched => Vec3::new(16.0, 16.0, 18.0),
            };
            let lo = bmin - ext;
            let hi = bmax + ext;
            let plane_base = planes.len() as i32;
            for i in 0..6 {
                let axis = i >> 1;
                let mut normal = Vec3::ZERO;
                normal[axis] = 1.0;
                let dist = if i & 1 == 0 { hi[axis] } else { lo[axis] };
                planes.push(Plane {
                    normal,
                    dist,
                    plane_type: axis as i32,
                });
            }
            let first = if hull == Hull::Point {
                nodes.len()
            } else {
                clipnodes.len()
            } as i16;
            let outside = if hull == Hull::Point {
                -2
            } else {
                CONTENTS_EMPTY as i16
            };
            let inside_child = if hull == Hull::Point {
                -(2 + k as i16) - 1
            } else {
                CONTENTS_SOLID as i16
            };
            for i in 0..6i16 {
                let side = (i & 1) as usize;
                let mut children = [0i16; 2];
                children[side] = outside;
                children[side ^ 1] = if i != 5 { first + i + 1 } else { inside_child };
                if hull == Hull::Point {
                    nodes.push(Node {
                        plane: (plane_base + i32::from(i)) as u32,
                        children,
                        mins: [0; 3],
                        maxs: [0; 3],
                        first_face: 0,
                        num_faces: 0,
                    });
                } else {
                    clipnodes.push(ClipNode {
                        plane: plane_base + i32::from(i),
                        children,
                    });
                }
            }
            head_nodes[hull as usize] = i32::from(first);
        }
        models.push(BspModel {
            mins: bmin,
            maxs: bmax,
            origin: Vec3::ZERO,
            head_nodes,
            vis_leafs: 0,
            first_face: 0,
            num_faces: 0,
        });
    }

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
    ServerMap::from_bsp(name, &minimal_bsp_raw(), Arc::new(bsp)).expect("valid BSP")
}

fn setup_stub_bench(extra: Vec<Entity>, slots: u8) -> Bench {
    let mut map = stub_spawns();
    map.extend(extra);
    let mut b = Bench::with_userinfo(ServerMap::stub_with_entities("test", map), slots, &[]);
    b.idle_cmds = true;
    b.step(4);
    b.run(move |game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        for s in 1..slots {
            let _ = game.client_connect(eng, s);
            game.client_put_in_server(eng, s);
            eng.test_set_client_active(s, true);
        }
        game.restart_round_now(eng);
        for s in 0..slots {
            let team = if s % 2 == 0 {
                Team::Ct
            } else {
                Team::Terrorist
            };
            assert!(game.spawn_player(eng, s, team, 1));
        }
    });
    b.step(2);
    b.probe.clear_messages();
    b
}

#[allow(clippy::too_many_arguments)]
fn spawn_brush_box(
    game: &mut CsGame,
    eng: &mut EngineApi<'_>,
    classname: &str,
    origin: Vec3,
    angles: Vec3,
    size: Vec3,
    spawnflags: u32,
    keys: &[(&str, &str)],
) -> EdictId {
    let id = eng.create_entity(classname).expect("free edict");
    eng.set_origin(id, origin);
    eng.set_size(id, Vec3::ZERO, size);
    if let Some(v) = eng.ent_mut(id) {
        v.angles = angles;
        v.spawnflags = spawnflags;
        for (k, val) in keys {
            match *k {
                "targetname" => v.targetname = (*val).to_string(),
                "target" => v.target = (*val).to_string(),
                _ => {}
            }
        }
    }
    let kv: Vec<(String, String)> = keys
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    assert!(
        game.spawn_entity(eng, id, classname, &kv),
        "spawn {classname}"
    );
    id
}

fn setup_bot_bench(map: ServerMap, max_clients: u8) -> Bench {
    let mut b = Bench::with_config(
        map,
        ServerConfig {
            max_clients,
            max_edicts: 256,
            max_update_rate: 102,
            ..Default::default()
        },
        &[("cl_updaterate", "102")],
        false,
    );
    let _ = b.server.console_command("mp_freezetime 0");
    let _ = b.server.console_command("mp_autoteambalance 0");
    let _ = b.server.console_command("mp_limitteams 0");
    let _ = b.server.console_command("bot_chatter normal");
    b.run(|g, eng| g.end_freeze_period(eng));
    b.idle_cmds = true;
    b.step(3);
    b
}

fn bot_slots(eng: &EngineApi<'_>) -> Vec<u8> {
    (0..eng.max_clients())
        .filter(|&s| eng.is_fake_client(s))
        .collect()
}

fn require_retail() -> bool {
    std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1")
}

// ============================================================================
// GAP-048: WeaponBox dropper grace (0.6s + hull separation) & WorldShield (0.5s)
// ============================================================================

#[test]
fn gap_048_weaponbox_dropper_grace_requires_separation_and_06s() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "300 0 36"),
        ]),
    ];
    let map = bsp_with_boxes("gap_048_wb", ents, &[]);
    let mut b = Bench::with_userinfo(map, 2, &[]);
    b.idle_cmds = false;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        let _ = game.client_connect(eng, 1);
        game.client_put_in_server(eng, 1);
        eng.test_set_client_active(1, true);
        game.restart_round_now(eng);
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        assert!(game.spawn_player(eng, 1, Team::Terrorist, 1));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
        game.place_player(eng, 1, Vec3::new(300.0, 0.0, 36.0));
    });
    b.step(2);

    // 1. Drop AK47; place box on floor overlapping dropper's hull.
    let wb1 = b.run(|game, eng| {
        assert!(game.test_give_named_item(eng, 0, "weapon_ak47"));
        game.client_command(eng, 0, &["drop".to_string()]);
        assert!(!game.carried_weapons(0).contains(&WeaponId::Ak47));
        let wb = eng
            .find_by_classname(None, "weaponbox")
            .expect("drop must spawn weaponbox");
        if let Some(v) = eng.ent_mut(wb) {
            v.origin = Vec3::new(0.0, 0.0, 0.0);
            v.velocity = Vec3::ZERO;
            v.flags |= FL_ONGROUND;
        }
        eng.link_entity(wb, false);
        // Immediate touch (< 0.6s, overlapping) must NOT self-pickup.
        let p0 = eng.client_edict(0);
        game.touch(eng, wb, p0);
        assert!(
            !game.carried_weapons(0).contains(&WeaponId::Ak47),
            "dropper must not immediately self-pickup dropped weaponbox"
        );
        wb
    });

    // 2. Wait > 0.6s WITHOUT separating hulls -> dropper STILL cannot re-pickup.
    b.step(70); // 0.70s at 100 Hz
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(wb1) {
            v.flags |= FL_ONGROUND;
        }
        game.touch(eng, wb1, p0);
        assert!(
            !game.carried_weapons(0).contains(&WeaponId::Ak47),
            "dropper still overlapping box after 0.6s without separating must NOT re-pickup"
        );
        // Move player away so hull separates from the box.
        game.place_player(eng, 0, Vec3::new(200.0, 0.0, 36.0));
    });

    // 3. Step >= 0.1s so WeaponBox::think observes hull separation, then return & touch -> picks up!
    b.step(12);
    b.run(move |game, eng| {
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
        if let Some(v) = eng.ent_mut(wb1) {
            v.flags |= FL_ONGROUND;
        }
        let p0 = eng.client_edict(0);
        game.touch(eng, wb1, p0);
        assert!(
            game.carried_weapons(0).contains(&WeaponId::Ak47),
            "after both hull separation AND >= 0.6s elapsed, dropper must re-pickup AK47"
        );
    });

    // 4. Separate immediately (< 0.6s) and return BEFORE 0.6s -> STILL blocked until 0.6s elapses!
    let wb2 = b.run(|game, eng| {
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
        game.client_command(eng, 0, &["drop".to_string()]);
        let wb = eng
            .find_by_classname(None, "weaponbox")
            .expect("second drop must spawn weaponbox");
        if let Some(v) = eng.ent_mut(wb) {
            v.origin = Vec3::new(0.0, 0.0, 0.0);
            v.velocity = Vec3::ZERO;
            v.flags |= FL_ONGROUND;
        }
        eng.link_entity(wb, false);
        game.place_player(eng, 0, Vec3::new(200.0, 0.0, 36.0));
        wb
    });
    b.step(10); // 0.10s: separated, but < 0.6s
    b.run(move |game, eng| {
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
        if let Some(v) = eng.ent_mut(wb2) {
            v.flags |= FL_ONGROUND;
        }
        let p0 = eng.client_edict(0);
        game.touch(eng, wb2, p0);
        assert!(
            !game.carried_weapons(0).contains(&WeaponId::Ak47),
            "even after separation, dropper must be blocked before 0.6s grace expires"
        );
        // Meanwhile, a DIFFERENT player (slot 1) CAN pick up the box immediately!
        let p1 = eng.client_edict(1);
        game.touch(eng, wb2, p1);
        assert!(
            game.carried_weapons(1).contains(&WeaponId::Ak47),
            "another player must be able to pick up the weaponbox immediately during dropper grace"
        );
    });
}

#[test]
fn gap_048_shield_dropper_grace_05s() {
    let mut b = setup_stub_bench(Vec::new(), 2);

    let shield_ent = b.run(|game, eng| {
        game.state_mut().players[0].as_mut().unwrap().money = 16000;
        game.client_command(eng, 0, &["shield".to_string()]);
        assert!(game.state().players[0].as_ref().unwrap().owns_shield);
        game.client_command(eng, 0, &["drop".to_string()]);
        assert!(!game.state().players[0].as_ref().unwrap().owns_shield);
        let sh = eng
            .find_by_classname(None, "weapon_shield")
            .expect("dropping shield must spawn weapon_shield");
        let p0 = eng.client_edict(0);
        // Immediate touch (< 0.5s) must be ignored for dropper.
        game.touch(eng, sh, p0);
        assert!(
            !game.state().players[0].as_ref().unwrap().owns_shield,
            "dropper must not re-pickup shield before 0.5s grace expires"
        );
        sh
    });

    b.step(55); // 0.55s > 0.5s
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        game.touch(eng, shield_ent, p0);
        assert!(
            game.state().players[0].as_ref().unwrap().owns_shield,
            "dropper must be able to re-pickup shield after 0.5s grace expires"
        );
        assert!(
            eng.ent(shield_ent).is_none(),
            "picked-up weapon_shield entity must be removed"
        );
    });
}

// ============================================================================
// GAP-050: WaterMove FL_INWATER reset, lava 0.2s & slime 1.0s dmgtime gating
// ============================================================================

#[test]
fn gap_050_water_move_lava_and_slime_throttle_and_inwater_reset() {
    let mut b = Bench::stub_without_moves(stub_spawns());
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
    });
    b.step(2);
    let idle_cmd = || GoldSrcUserCmd {
        msec: 10,
        ..Default::default()
    };

    // 1. waterlevel == 0 clears FL_INWATER and returns BEFORE hazard block (zero damage).
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        {
            let v = eng.ent_mut(p0).unwrap();
            v.health = 100.0;
            v.waterlevel = 0;
            v.watertype = CONTENT_LAVA;
            v.flags |= FL_INWATER;
            v.dmgtime = 0.0;
        }
        run_cmd(game, eng, 0, &idle_cmd(), 0);
        let v = eng.ent(p0).unwrap();
        assert_eq!(
            v.flags & FL_INWATER,
            0,
            "waterlevel == 0 must clear FL_INWATER"
        );
        assert_eq!(
            v.health, 100.0,
            "waterlevel == 0 must return before lava/slime hazard damage"
        );
    });

    // 2. Lava: first entry resets stale dmgtime, deals waterlevel * 10 = 20, sets dmgtime = time + 0.2.
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        let now = eng.time() as f32;
        {
            let v = eng.ent_mut(p0).unwrap();
            v.health = 100.0;
            v.waterlevel = 2;
            v.watertype = CONTENT_LAVA;
            v.flags &= !FL_INWATER;
            v.dmgtime = 9999.0;
        }
        run_cmd(game, eng, 0, &idle_cmd(), 0);
        let v = eng.ent(p0).unwrap();
        assert_ne!(v.flags & FL_INWATER, 0, "entering lava must set FL_INWATER");
        assert_eq!(
            v.health, 80.0,
            "first frame in waterlevel=2 lava must deal 20 damage"
        );
        assert!(
            (v.dmgtime - (now + 0.2)).abs() < 0.05,
            "lava must set dmgtime = time + 0.2, got {} vs {}",
            v.dmgtime,
            now + 0.2
        );
    });
    // Next 10 ticks (0.10s < 0.20s) in lava must NOT deal additional damage.
    for _ in 0..10 {
        b.run(move |game, eng| {
            let p0 = eng.client_edict(0);
            if let Some(v) = eng.ent_mut(p0) {
                v.waterlevel = 2;
                v.watertype = CONTENT_LAVA;
            }
            run_cmd(game, eng, 0, &idle_cmd(), 0);
        });
        b.step(1);
    }
    b.run(|_, eng| {
        let hp = eng.ent(eng.client_edict(0)).unwrap().health;
        assert_eq!(
            hp, 80.0,
            "lava must throttle to 0.2s intervals, not deal 400-1000 DPS per usercmd"
        );
    });
    // Advance past 0.2s -> next lava tick deals another 20 damage (hp 60).
    b.step(15);
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.waterlevel = 2;
            v.watertype = CONTENT_LAVA;
        }
        run_cmd(game, eng, 0, &idle_cmd(), 0);
        assert_eq!(
            eng.ent(p0).unwrap().health,
            60.0,
            "lava must deal next 20 damage tick after 0.2s elapsed"
        );
    });

    // 3. Slime: exit water to clear FL_INWATER, enter slime with stale dmgtime -> 8 dmg, gated 1.0s.
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        {
            let v = eng.ent_mut(p0).unwrap();
            v.waterlevel = 0;
        }
        run_cmd(game, eng, 0, &idle_cmd(), 0);
        let now = eng.time() as f32;
        if let Some(p) = game.state_mut().players[0].as_mut() {
            p.health = 100.0;
        }
        {
            let v = eng.ent_mut(p0).unwrap();
            v.health = 100.0;
            v.waterlevel = 2;
            v.watertype = CONTENT_SLIME;
            v.dmgtime = 9999.0;
        }
        run_cmd(game, eng, 0, &idle_cmd(), 0);
        let v = eng.ent(p0).unwrap();
        assert_eq!(
            v.health, 92.0,
            "first frame in waterlevel=2 slime must deal 8 damage"
        );
        assert!(
            (v.dmgtime - (now + 1.0)).abs() < 0.05,
            "slime must set dmgtime = time + 1.0, got {} vs {}",
            v.dmgtime,
            now + 1.0
        );
    });
    // Next 30 ticks (0.30s < 1.0s) must deal 0 slime damage.
    for _ in 0..30 {
        b.run(move |game, eng| {
            let p0 = eng.client_edict(0);
            if let Some(v) = eng.ent_mut(p0) {
                v.waterlevel = 2;
                v.watertype = CONTENT_SLIME;
            }
            run_cmd(game, eng, 0, &idle_cmd(), 0);
        });
        b.step(1);
    }
    b.run(|_, eng| {
        assert_eq!(
            eng.ent(eng.client_edict(0)).unwrap().health,
            92.0,
            "slime must throttle to 1.0s interval"
        );
    });
    // Advance past 1.0s -> deals next 8 damage tick (hp 84).
    b.step(80);
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.waterlevel = 2;
            v.watertype = CONTENT_SLIME;
        }
        run_cmd(game, eng, 0, &idle_cmd(), 0);
        assert_eq!(
            eng.ent(p0).unwrap().health,
            84.0,
            "slime must deal next 8 damage tick after 1.0s elapsed"
        );
    });
}

// ============================================================================
// GAP-059: Player edict model uses selected CS class .mdl or vip.mdl
// ============================================================================

#[test]
fn gap_059_player_edict_model_matches_all_cs_classes_and_vip() {
    let mut b = setup_stub_bench(Vec::new(), 2);

    // 1. All 4 CT classes & all 4 T classes are precached and assigned onto the player edict.
    let cases = [
        (Team::Ct, 1u8, "models/player/urban/urban.mdl"),
        (Team::Ct, 2, "models/player/gsg9/gsg9.mdl"),
        (Team::Ct, 3, "models/player/sas/sas.mdl"),
        (Team::Ct, 4, "models/player/gign/gign.mdl"),
        (Team::Terrorist, 1, "models/player/terror/terror.mdl"),
        (Team::Terrorist, 2, "models/player/leet/leet.mdl"),
        (Team::Terrorist, 3, "models/player/arctic/arctic.mdl"),
        (Team::Terrorist, 4, "models/player/guerilla/guerilla.mdl"),
    ];
    b.run(move |game, eng| {
        for (team, class, expected) in cases {
            assert!(
                eng.model_index(expected).is_some(),
                "{expected} must be precached in world.rs"
            );
            assert!(game.spawn_player(eng, 0, team, class));
            let p0 = eng.client_edict(0);
            assert_eq!(
                eng.ent(p0).unwrap().model,
                expected,
                "spawn_player({team:?}, {class}) must assign {expected} onto edict"
            );
        }
        assert!(
            eng.model_index("models/player/vip/vip.mdl").is_some(),
            "vip.mdl must be precached"
        );
    });

    // 2. Choosing class via client_command (`jointeam` + `joinclass`) applies class .mdl onto edict.
    command(&mut b, 0, "jointeam 2");
    b.step(2);
    command(&mut b, 0, "joinclass 3");
    b.step(4);
    b.run(|_, eng| {
        let p0 = eng.client_edict(0);
        assert_eq!(
            eng.ent(p0).unwrap().model,
            "models/player/sas/sas.mdl",
            "joinclass 3 on CT must apply models/player/sas/sas.mdl via apply_model"
        );
    });

    // 3. VIP map round restart promotes a CT player to VIP and assigns vip.mdl onto edict.
    let vip_extra = vec![
        entity(&[("classname", "info_vip_start"), ("origin", "0 0 64")]),
        entity(&[("classname", "func_vip_safetyzone"), ("origin", "500 0 64")]),
    ];
    let mut b_vip = setup_stub_bench(vip_extra, 2);
    b_vip.run(|game, eng| {
        game.restart_round_now(eng);
        let p0 = eng.client_edict(0);
        let is_vip = game.state().players[0].as_ref().is_some_and(|p| p.is_vip);
        assert!(
            is_vip,
            "sole CT on VIP map must become VIP on round restart"
        );
        assert_eq!(
            eng.ent(p0).unwrap().model,
            "models/player/vip/vip.mdl",
            "VIP player edict must use models/player/vip/vip.mdl"
        );
    });
}

// ============================================================================
// GAP-060: player_anim speed > 135 upper-body guard, same-sequence retrigger, flinch
// ============================================================================

#[test]
fn gap_060_speed_over_135_preserves_reload_and_attack_upper_body() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    // Advance > 5s so `last_fired + 4.0 < time` is genuinely true!
    b.step(500);

    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        game.set_anim_extension(0, "onehanded");

        // 1. Unfinished ACT_RELOAD is preserved when running at speed = 250 > 135.
        game.set_animation(eng, 0, PlayerAnim::Reload, 0);
        assert_eq!(game.anim_state(0).unwrap().0, ACT_RELOAD);
        assert!(!game.anim_state(0).unwrap().2, "reload starts unfinished");
        if let Some(v) = eng.ent_mut(p0) {
            v.flags |= FL_ONGROUND;
            v.velocity = Vec3::new(250.0, 0.0, 0.0);
        }
        game.set_animation(eng, 0, PlayerAnim::Walk, 0);
        assert_eq!(
            game.anim_state(0).unwrap().0,
            ACT_RELOAD,
            "speed > 135 must NOT overwrite unfinished ACT_RELOAD"
        );

        // 2. Unfinished ACT_RANGE_ATTACK1 is preserved when running at speed = 250 > 135.
        game.set_animation(eng, 0, PlayerAnim::Attack1, 0);
        assert_eq!(game.anim_state(0).unwrap().0, ACT_RANGE_ATTACK1);
        game.set_animation(eng, 0, PlayerAnim::Walk, 0);
        assert_eq!(
            game.anim_state(0).unwrap().0,
            ACT_RANGE_ATTACK1,
            "speed > 135 must NOT overwrite unfinished ACT_RANGE_ATTACK1"
        );

        // 3. Unfinished ACT_RANGE_ATTACK2 is preserved when running at speed = 250 > 135.
        game.set_animation(eng, 0, PlayerAnim::Attack2, 0);
        assert_eq!(game.anim_state(0).unwrap().0, ACT_RANGE_ATTACK2);
        game.set_animation(eng, 0, PlayerAnim::Walk, 0);
        assert_eq!(
            game.anim_state(0).unwrap().0,
            ACT_RANGE_ATTACK2,
            "speed > 135 must NOT overwrite unfinished ACT_RANGE_ATTACK2"
        );
    });

    // 4. On a fresh spawn (upper body idle, last_fired = -15.0 < time - 4), speed > 135 transitions to ACT_RUN.
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.flags |= FL_ONGROUND;
            v.velocity = Vec3::new(250.0, 0.0, 0.0);
        }
        game.set_animation(eng, 0, PlayerAnim::Walk, 0);
        assert_eq!(
            game.anim_state(0).unwrap().0,
            ACT_RUN,
            "when upper body is not busy and last_fired + 4 < time, speed > 135 transitions to ACT_RUN"
        );
    });
}

#[test]
fn gap_060_same_sequence_retrigger_resets_sequence_info() {
    let mut b = setup_stub_bench(Vec::new(), 1);

    // 1. Same-sequence ACT_RELOAD retrigger resets frame=0, animtime=now, sequence_finished=false.
    let t1 = b.run(|game, eng| {
        game.set_anim_extension(0, "onehanded");
        game.set_animation(eng, 0, PlayerAnim::Reload, 0);
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.frame = 180.0;
        }
        eng.time() as f32
    });
    b.step(50); // +0.50s
    b.run(move |game, eng| {
        let now = eng.time() as f32;
        assert!(now > t1 + 0.4);
        game.set_animation(eng, 0, PlayerAnim::Reload, 0);
        let v = eng.ent(eng.client_edict(0)).unwrap();
        assert_eq!(v.frame, 0.0, "same-sequence reload retrigger must reset frame");
        assert!(
            (v.animtime - now).abs() < 0.02,
            "same-sequence reload retrigger must call reset_sequence_info (animtime={} vs now={now})",
            v.animtime
        );
        assert!(
            !game.anim_state(0).unwrap().2,
            "same-sequence reload retrigger must clear sequence_finished"
        );
    });

    // 2. Same-sequence ACT_RANGE_ATTACK1 retrigger resets frame=0, animtime=now, sequence_finished=false.
    let t2 = b.run(|game, eng| {
        game.set_animation(eng, 0, PlayerAnim::Attack1, 0);
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.frame = 200.0;
        }
        eng.time() as f32
    });
    b.step(50);
    b.run(move |game, eng| {
        let now = eng.time() as f32;
        assert!(now > t2 + 0.4);
        game.set_animation(eng, 0, PlayerAnim::Attack1, 0);
        let v = eng.ent(eng.client_edict(0)).unwrap();
        assert_eq!(
            v.frame, 0.0,
            "same-sequence Attack1 retrigger must reset frame"
        );
        assert!(
            (v.animtime - now).abs() < 0.02,
            "same-sequence Attack1 retrigger must call reset_sequence_info"
        );
        assert!(!game.anim_state(0).unwrap().2);
    });
}

#[test]
fn gap_060_flinch_uses_retail_head_and_gut_flinch_on_retail_mdl() {
    let Some(vfs) = discover() else {
        if require_retail() {
            panic!("CS16_REQUIRE_RETAIL=1 set but retail CS 1.6 assets were not discovered");
        }
        eprintln!(
            "skipping gap_060_flinch_uses_retail_head_and_gut_flinch_on_retail_mdl: retail assets absent"
        );
        return;
    };
    let mdl_bytes = vfs
        .read_bytes("models/player/urban/urban.mdl")
        .expect("retail urban.mdl must exist");
    let pose = cs_assets::mdl::StudioPoseData::parse(&mdl_bytes).expect("parse urban.mdl");

    // Verify retail urban.mdl only has head_flinch & gut_flinch (no left/right_arm_flinch or large_flinch).
    let seq_idx = |name: &str| {
        pose.sequences
            .iter()
            .position(|s| s.label.eq_ignore_ascii_case(name))
    };
    let head_idx = seq_idx("head_flinch").expect("retail urban.mdl must have head_flinch");
    let gut_idx = seq_idx("gut_flinch").expect("retail urban.mdl must have gut_flinch");
    assert!(
        seq_idx("left_arm_flinch").is_none(),
        "left_arm_flinch does not exist in retail urban.mdl"
    );
    assert!(
        seq_idx("right_arm_flinch").is_none(),
        "right_arm_flinch does not exist in retail urban.mdl"
    );
    assert!(
        seq_idx("large_flinch").is_none(),
        "large_flinch does not exist in retail urban.mdl"
    );

    let mut b = Bench::with_config(
        common::map_named(&vfs, "de_dust2"),
        ServerConfig {
            max_clients: 2,
            max_edicts: cs_engine::DEFAULT_MAX_EDICTS,
            ..ServerConfig::default()
        },
        &[],
        true,
    );
    b.server
        .set_model_loader(Arc::new(move |name| vfs.read_bytes(name).ok()));
    b.idle_cmds = true;
    b.step(4);
    b.run(move |game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        let p0 = eng.client_edict(0);
        game.set_animation(eng, 0, PlayerAnim::Flinch, HITGROUP_HEAD);
        assert_eq!(
            eng.ent(p0).unwrap().sequence as usize,
            head_idx,
            "HITGROUP_HEAD flinch must select head_flinch"
        );
        game.set_animation(eng, 0, PlayerAnim::Flinch, HITGROUP_LEFTARM);
        assert_eq!(
            eng.ent(p0).unwrap().sequence as usize,
            gut_idx,
            "HITGROUP_LEFTARM flinch must select gut_flinch"
        );
        game.set_animation(eng, 0, PlayerAnim::LargeFlinch, HITGROUP_STOMACH);
        assert_eq!(
            eng.ent(p0).unwrap().sequence as usize,
            gut_idx,
            "HITGROUP_STOMACH large flinch must select gut_flinch"
        );
    });
}

// ============================================================================
// GAP-066: impulse 201 emits TE_PLAYERDECAL (not TE_BSPDECAL)
// ============================================================================

#[test]
fn gap_066_impulse_201_emits_te_playerdecal() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "-200 0 36"),
        ]),
        entity(&[("classname", "func_wall"), ("model", "*1")]),
    ];
    let map = bsp_with_boxes(
        "gap_066_spray",
        ents,
        &[(Vec3::new(64.0, -128.0, 0.0), Vec3::new(128.0, 128.0, 128.0))],
    );
    let mut b = Bench::with_userinfo(map, 2, &[]);
    b.idle_cmds = false;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        eng.set_cvar("decalfrequency", "0");
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
    });
    b.step(2);
    b.probe.clear_messages();

    // Send impulse 201 facing +X toward the func_wall at x=64 (distance 64u <= 128u).
    b.probe.queue_cmd(GoldSrcUserCmd {
        msec: 10,
        viewangles: Vec3::new(0.0, 0.0, 0.0),
        impulse: 201,
        ..Default::default()
    });
    b.step(20); // 0.20s (> 0.1s SprayCan think delay)

    let mut player_decals = Vec::new();
    let mut bsp_decals = 0usize;
    for msg in b.probe.messages() {
        if let SvcMessage::TempEntity { te_type, raw } = msg {
            if *te_type == te::PLAYERDECAL {
                player_decals.push(raw.clone());
            } else if *te_type == te::BSPDECAL {
                bsp_decals += 1;
            }
        }
    }
    assert!(
        !player_decals.is_empty(),
        "impulse 201 must emit TE_PLAYERDECAL (112), got no PLAYERDECAL tempents"
    );
    assert_eq!(
        bsp_decals, 0,
        "impulse 201 must NOT emit hardcoded TE_BSPDECAL"
    );
    // TE_PLAYERDECAL payload starts with player_slot: u8 (1-based edict index).
    assert_eq!(
        player_decals[0][0], 1,
        "TE_PLAYERDECAL player_slot must be 1 for client slot 0"
    );
}

// ============================================================================
// GAP-078: Planted C4 emits CsUserMsg::Scenario("bombticking"), late joiner, clears
// ============================================================================

#[test]
fn gap_078_planted_c4_emits_scenario_bombticking_and_late_joiner_and_clears() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "400 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "0 0 36"),
        ]),
        entity(&[("classname", "func_bomb_target"), ("model", "*1")]),
    ];
    let map = bsp_with_boxes(
        "gap_078_c4",
        ents,
        &[(
            Vec3::new(-128.0, -128.0, 0.0),
            Vec3::new(128.0, 128.0, 128.0),
        )],
    );
    let mut b = Bench::with_config(
        map,
        ServerConfig {
            max_clients: 2,
            max_edicts: 256,
            max_update_rate: 102,
            ..Default::default()
        },
        &[],
        false,
    );
    b.idle_cmds = false;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        eng.set_cvar("mp_c4timer", "10");
        game.restart_round_now(eng);
        game.end_freeze_period(eng);
        assert!(game.spawn_player(eng, 0, Team::Terrorist, 1));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
        assert!(game.test_give_named_item(eng, 0, "weapon_c4"));
        if let Some(p) = game.state_mut().players[0].as_mut() {
            p.has_c4 = true;
        }
        game.client_command(eng, 0, &["weapon_c4".to_string()]);
        game.set_next_attack(0, 0.0);
        if let Some(bt) = eng.find_by_classname(None, "func_bomb_target") {
            let p0 = eng.client_edict(0);
            game.touch(eng, bt, p0);
        }
    });
    b.step(5);
    b.probe.clear_messages();

    // Hold IN_ATTACK inside func_bomb_target until C4 finishes its 3.0s plant (up to 4.5s).
    for _ in 0..450 {
        b.run(|game, eng| {
            let p0 = eng.client_edict(0);
            if let Some(bt) = eng.find_by_classname(None, "func_bomb_target") {
                game.touch(eng, bt, p0);
            }
            if let Some(v) = eng.ent_mut(p0) {
                v.flags |= FL_ONGROUND;
                v.button = IN_ATTACK;
            }
            run_cmd(
                game,
                eng,
                0,
                &GoldSrcUserCmd {
                    msec: 10,
                    buttons: IN_ATTACK as u16,
                    ..Default::default()
                },
                0,
            );
        });
        if b.messages().iter().any(|m| {
            matches!(
                m,
                CsUserMsg::Scenario {
                    active: true,
                    sprite,
                    ..
                } if sprite == "bombticking"
            )
        }) {
            break;
        }
    }

    let msgs = b.messages();
    assert!(
        msgs.iter().any(|m| matches!(
            m,
            CsUserMsg::Scenario {
                active: true,
                sprite,
                alpha: 255,
                flash: Some((140, 0)),
            } if sprite == "bombticking"
        )),
        "planting C4 must broadcast CsUserMsg::Scenario {{ active: true, sprite: \"bombticking\", alpha: 255, flash: Some((140, 0)) }}, got {msgs:?}"
    );

    // Late joiner connecting while C4 is ticking receives Scenario(active: true, "bombticking") in init_hud.
    let mut late = b.add_probe("late_joiner");
    b.step_both(&mut late, 10);
    let late_msgs: Vec<CsUserMsg> = late
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::UserMsg { decoded, .. } => Some(decoded.clone()),
            _ => None,
        })
        .collect();
    assert!(
        late_msgs.iter().any(|m| matches!(
            m,
            CsUserMsg::Scenario {
                active: true,
                sprite,
                alpha: 255,
                flash: Some((140, 0)),
            } if sprite == "bombticking"
        )),
        "late joiner while bomb is planted must receive Scenario bombticking in init_hud, got {late_msgs:?}"
    );

    // Wait for c4timer (clamped to >= 10s by CS 1.6 rules) to detonate -> Scenario { active: false }.
    b.probe.clear_messages();
    for _ in 0..1200 {
        b.step_both(&mut late, 1);
        if b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::Scenario { active: false, .. }))
        {
            break;
        }
    }
    let blow_msgs = b.messages();
    assert!(
        blow_msgs
            .iter()
            .any(|m| matches!(m, CsUserMsg::Scenario { active: false, .. })),
        "C4 detonation must clear Scenario with active: false"
    );
}

// ============================================================================
// GAP-079: Glock18 burst fire_remaining punch scale is 100.0 (not 10000.0)
// ============================================================================

#[test]
fn gap_079_glock18_burst_fire_remaining_scales_punch_by_100() {
    let mut b = Bench::stub_with_events(stub_spawns(), &["events/glock18.sc"]);
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.end_freeze_period(eng);
        assert!(game.spawn_player(eng, 0, Team::Terrorist, 1));
        assert!(game.test_give_named_item(eng, 0, "weapon_glock18"));
        game.client_command(eng, 0, &["weapon_glock18".to_string()]);
        game.set_next_attack(0, 0.0);
        if let Some(w) = game.weapon_mut(0, WeaponId::Glock18) {
            w.next_primary_attack = 0.0;
            w.next_secondary_attack = 0.0;
        }
    });
    b.step(2);

    // Toggle burst mode with IN_ATTACK2, then fire shot 1 + follow-up fire_remaining(true) with known punchangle.
    b.probe.clear_messages();
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        if let Some(v) = eng.ent_mut(p0) {
            v.button = IN_ATTACK2;
        }
        run_cmd(
            game,
            eng,
            0,
            &GoldSrcUserCmd {
                msec: 10,
                buttons: IN_ATTACK2 as u16,
                ..Default::default()
            },
            0,
        );
        game.set_next_attack(0, 0.0);
        if let Some(w) = game.weapon_mut(0, WeaponId::Glock18) {
            w.next_primary_attack = 0.0;
            w.next_secondary_attack = 0.0;
        }
        // Shot 1 (arms burst: glock18_shots_fired == 1, glock18_shoot > 0).
        if let Some(v) = eng.ent_mut(p0) {
            v.button = IN_ATTACK;
        }
        run_cmd(
            game,
            eng,
            0,
            &GoldSrcUserCmd {
                msec: 10,
                buttons: IN_ATTACK as u16,
                ..Default::default()
            },
            0,
        );
        let w = game.weapon_mut(0, WeaponId::Glock18).unwrap();
        assert_eq!(
            w.glock18_shots_fired, 1,
            "burst shot 1 must arm glock18_shots_fired"
        );

        // Shot 2 (triggers fire_remaining(true) with known punchangle (-2.5, 1.25, 0)).
        if let Some(v) = eng.ent_mut(p0) {
            v.button = 0;
            v.punchangle = Vec3::new(-2.5, 1.25, 0.0);
        }
        run_cmd(
            game,
            eng,
            0,
            &GoldSrcUserCmd {
                msec: 10,
                ..Default::default()
            },
            0,
        );
        let w = game.weapon_mut(0, WeaponId::Glock18).unwrap();
        assert_eq!(
            w.glock18_shots_fired, 2,
            "follow-up cmd must execute fire_remaining(true)"
        );
    });
    b.step(2);

    let burst_events: Vec<(i32, i32)> = b
        .probe
        .messages()
        .iter()
        .flat_map(|m| match m {
            SvcMessage::Event(evs) => evs
                .iter()
                .filter_map(|ev| ev.args.as_ref().map(|a| (a.iparam1, a.iparam2)))
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect();
    assert!(
        burst_events.len() >= 2,
        "Glock18 burst shot 1 + fire_remaining must emit >= 2 SvcMessage::Event, got {}",
        burst_events.len()
    );
    let (ip1, ip2) = burst_events[1];
    assert!(
        (-260..=-200).contains(&ip1),
        "Glock18 fire_remaining iparam1 must be 100x punch.x (~ -239 after 1-tick punch decay), NOT 10000x (~ -23900); got {ip1}"
    );
    assert!(
        (90..=130).contains(&ip2),
        "Glock18 fire_remaining iparam2 must be 100x punch.y (~ 115 after 1-tick punch decay), NOT 10000x (~ 11500); got {ip2}"
    );
}

// ============================================================================
// GAP-081: Tactical Shield +0.2 flShieldRatio in player::take_damage_with
// ============================================================================

#[test]
fn gap_081_tactical_shield_adds_02_armor_ratio_in_take_damage() {
    // Use real BSP floor so bullet traces hit player hulls cleanly.
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "120 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "0 0 36"),
        ]),
    ];
    let map = bsp_with_boxes("gap_081_shield", ents, &[]);
    let mut b = Bench::with_userinfo(map, 3, &[]);
    b.idle_cmds = false;
    b.step(4);

    // Measure HP and armor after a single USP shot to chest (from front, shield NOT drawn so
    // it hits chest, not shield hitbox) for unshielded vs shield-owning victim.
    let (hp_no_shield, armor_no_shield, hp_with_shield, armor_with_shield) = b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        for s in 1..3u8 {
            let _ = game.client_connect(eng, s);
            game.client_put_in_server(eng, s);
            eng.test_set_client_active(s, true);
        }
        game.restart_round_now(eng);
        game.end_freeze_period(eng);
        // Slot 0 = CT victim, Slot 1 = T attacker with M4A1 (primary slot, no pistol conflict)
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        assert!(game.spawn_player(eng, 1, Team::Terrorist, 1));
        assert!(game.test_give_named_item(eng, 1, "weapon_m4a1"));
        game.client_command(eng, 1, &["weapon_m4a1".to_string()]);
        game.set_next_attack(1, 0.0);
        if let Some(w) = game.weapon_mut(1, WeaponId::M4a1) {
            w.next_primary_attack = 0.0;
        }

        // Place attacker at (0,0,36) facing +X toward victim at (80,0,36).
        game.place_player(eng, 1, Vec3::new(0.0, 0.0, 36.0));
        game.place_player(eng, 0, Vec3::new(80.0, 0.0, 36.0));
        if let Some(v) = eng.ent_mut(eng.client_edict(1)) {
            v.v_angle = Vec3::ZERO;
            v.angles = Vec3::ZERO;
            v.punchangle = Vec3::ZERO;
            v.flags |= FL_ONGROUND;
        }
        if let Some(v) = eng.ent_mut(eng.client_edict(0)) {
            v.angles = Vec3::new(0.0, 180.0, 0.0);
        }

        // Case A: victim WITHOUT shield, 100 HP, 100 Vest armor.
        {
            let p0 = game.state_mut().players[0].as_mut().unwrap();
            p0.health = 100.0;
            p0.armor = 100.0;
            p0.kevlar = ArmorType::Vest;
            p0.owns_shield = false;
            p0.shield_drawn = false;
            if let Some(v) = eng.ent_mut(eng.client_edict(0)) {
                v.health = 100.0;
            }
        }
        if let Some(v) = eng.ent_mut(eng.client_edict(1)) {
            v.button = IN_ATTACK;
        }
        run_cmd(
            game,
            eng,
            1,
            &GoldSrcUserCmd {
                msec: 10,
                viewangles: Vec3::new(0.0, 0.0, 0.0),
                buttons: IN_ATTACK as u16,
                ..Default::default()
            },
            0,
        );
        let hp_a = game.state().players[0].as_ref().unwrap().health;
        let ar_a = game.state().players[0].as_ref().unwrap().armor;

        // Reset attacker cooldown & clip; Case B: victim WITH owns_shield = true (undrawn).
        game.set_next_attack(1, 0.0);
        if let Some(w) = game.weapon_mut(1, WeaponId::M4a1) {
            w.next_primary_attack = 0.0;
            w.clip = 30;
        }
        if let Some(v) = eng.ent_mut(eng.client_edict(1)) {
            v.button = 0;
            v.v_angle = Vec3::ZERO;
            v.punchangle = Vec3::ZERO;
        }
        run_cmd(
            game,
            eng,
            1,
            &GoldSrcUserCmd {
                msec: 10,
                viewangles: Vec3::new(0.0, 0.0, 0.0),
                buttons: 0,
                ..Default::default()
            },
            0,
        );
        {
            let p0 = game.state_mut().players[0].as_mut().unwrap();
            p0.health = 100.0;
            p0.armor = 100.0;
            p0.kevlar = ArmorType::Vest;
            p0.owns_shield = true;
            p0.shield_drawn = false;
            if let Some(v) = eng.ent_mut(eng.client_edict(0)) {
                v.health = 100.0;
            }
        }
        if let Some(v) = eng.ent_mut(eng.client_edict(1)) {
            v.button = IN_ATTACK;
            v.v_angle = Vec3::ZERO;
            v.punchangle = Vec3::ZERO;
        }
        run_cmd(
            game,
            eng,
            1,
            &GoldSrcUserCmd {
                msec: 10,
                viewangles: Vec3::new(0.0, 0.0, 0.0),
                buttons: IN_ATTACK as u16,
                ..Default::default()
            },
            0,
        );
        let hp_b = game.state().players[0].as_ref().unwrap().health;
        let ar_b = game.state().players[0].as_ref().unwrap().armor;
        (hp_a, ar_a, hp_b, ar_b)
    });

    assert!(
        hp_no_shield < 100.0 && armor_no_shield < 100.0,
        "unshielded armored victim must take bullet damage to both HP ({hp_no_shield}) and armor ({armor_no_shield})"
    );
    assert!(
        hp_with_shield < 100.0 && armor_with_shield < 100.0,
        "shield-owning armored victim must take bullet damage to both HP ({hp_with_shield}) and armor ({armor_with_shield})"
    );
    let hp_loss_no_shield = 100.0 - hp_no_shield;
    let hp_loss_with_shield = 100.0 - hp_with_shield;
    assert!(
        hp_loss_with_shield > hp_loss_no_shield,
        "owns_shield must add +0.2 flShieldRatio so victim takes MORE HP damage (shield loss={hp_loss_with_shield} vs unshielded loss={hp_loss_no_shield})"
    );
    assert!(
        armor_with_shield > armor_no_shield,
        "with higher armor ratio (0.7 vs 0.5), armor absorbs less damage (shield armor={armor_with_shield} vs unshielded armor={armor_no_shield})"
    );
}

// ============================================================================
// GAP-086: Doors & Buttons (all 8 sub-claims)
// ============================================================================

#[test]
fn gap_086_door_use_only_object_caps_and_plus_use() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        // 1. func_door with SF_DOOR_USE_ONLY (256)
        let door = spawn_brush_box(
            game,
            eng,
            "func_door",
            Vec3::new(140.0, 0.0, 16.0),
            Vec3::new(0.0, 90.0, 0.0),
            Vec3::new(64.0, 64.0, 64.0),
            256,
            &[("speed", "200")],
        );
        let caps = eng
            .private::<Box<dyn GameEntity>>(door)
            .unwrap()
            .object_caps();
        assert_ne!(
            caps & FCAP_IMPULSE_USE,
            0,
            "func_door SF_DOOR_USE_ONLY must return FCAP_IMPULSE_USE"
        );
        game.touch(eng, door, p0);
        assert_eq!(
            eng.ent(door).unwrap().velocity,
            Vec3::ZERO,
            "touch must NOT open SF_DOOR_USE_ONLY func_door"
        );
        eng.set_size(
            door,
            Vec3::new(-32.0, -32.0, -32.0),
            Vec3::new(32.0, 32.0, 32.0),
        );
        game.place_player(eng, 0, Vec3::new(100.0, 0.0, 0.0));
        run_cmd(
            game,
            eng,
            0,
            &GoldSrcUserCmd {
                msec: 10,
                viewangles: Vec3::ZERO,
                buttons: IN_USE as u16,
                ..Default::default()
            },
            0,
        );
        assert!(
            eng.ent(door).unwrap().velocity.length() > 1.0,
            "+use must open SF_DOOR_USE_ONLY func_door"
        );

        // 2. func_door_rotating with SF_DOOR_USE_ONLY (256)
        let rot = spawn_brush_box(
            game,
            eng,
            "func_door_rotating",
            Vec3::new(-140.0, 0.0, 16.0),
            Vec3::ZERO,
            Vec3::new(64.0, 16.0, 64.0),
            256,
            &[("speed", "200"), ("distance", "90")],
        );
        let rot_caps = eng
            .private::<Box<dyn GameEntity>>(rot)
            .unwrap()
            .object_caps();
        assert_ne!(
            rot_caps & FCAP_IMPULSE_USE,
            0,
            "func_door_rotating SF_DOOR_USE_ONLY must return FCAP_IMPULSE_USE"
        );
        game.touch(eng, rot, p0);
        assert_eq!(
            eng.ent(rot).unwrap().avelocity,
            Vec3::ZERO,
            "touch must NOT open SF_DOOR_USE_ONLY func_door_rotating"
        );
    });
}

#[test]
fn gap_086_func_water_defaults_to_contents_water_and_solid_not() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    b.run(|game, eng| {
        let water = spawn_brush_box(
            game,
            eng,
            "func_water",
            Vec3::new(0.0, 200.0, 0.0),
            Vec3::ZERO,
            Vec3::new(64.0, 64.0, 32.0),
            0,
            &[], // intentionally omit "skin"
        );
        let v = eng.ent(water).unwrap();
        assert_eq!(
            v.skin, CONTENTS_WATER as i16,
            "func_water without explicit skin must default to CONTENTS_WATER (-3)"
        );
        assert_eq!(
            v.solid, SOLID_NOT,
            "func_water without explicit skin must be SOLID_NOT, not SOLID_BSP brick"
        );
    });
}

#[test]
fn gap_086_func_door_default_lip_is_8() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    let door = b.run(|game, eng| {
        let d = spawn_brush_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 300.0, 0.0),
            Vec3::new(0.0, 0.0, 0.0), // +X movedir
            Vec3::new(64.0, 64.0, 64.0),
            0,
            &[("speed", "200"), ("wait", "-1")], // intentionally omit "lip"
        );
        game.test_use_entity(eng, d);
        d
    });
    b.step(40); // 0.40s > 56/200 = 0.28s
    b.run(move |_, eng| {
        let origin = eng.ent(door).unwrap().origin;
        assert!(
            (origin.x - 56.0).abs() < 0.1,
            "func_door with size 64 and omitted lip must travel 64 - 8 = 56u, got {}",
            origin.x
        );
    });
}

#[test]
fn gap_086_rotating_door_two_way_swings_away_from_activator() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    let (yaw_from_pos_y, yaw_from_neg_y) = b.run(|game, eng| {
        let rot = spawn_brush_box(
            game,
            eng,
            "func_door_rotating",
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::ZERO,
            Vec3::new(64.0, 8.0, 64.0),
            0, // two-way (not ONEWAY)
            &[("speed", "200"), ("distance", "90"), ("wait", "-1")],
        );
        let p0 = eng.client_edict(0);
        // Activate from +Y side
        game.place_player(eng, 0, Vec3::new(32.0, 48.0, 0.0));
        game.test_use_entity_by(eng, rot, p0);
        let avel_pos_y = eng.ent(rot).unwrap().avelocity.y;

        // Reset via restart_round_now, then activate from -Y side
        game.restart_round_now(eng);
        game.place_player(eng, 0, Vec3::new(32.0, -48.0, 0.0));
        game.test_use_entity_by(eng, rot, p0);
        let avel_neg_y = eng.ent(rot).unwrap().avelocity.y;
        (avel_pos_y, avel_neg_y)
    });
    assert!(
        yaw_from_pos_y.abs() > 1.0 && yaw_from_neg_y.abs() > 1.0,
        "two-way rotating door must rotate from both sides: pos_y={yaw_from_pos_y}, neg_y={yaw_from_neg_y}"
    );
    assert!(
        yaw_from_pos_y * yaw_from_neg_y < 0.0,
        "two-way rotating door must swing in opposite directions from opposite sides: pos_y={yaw_from_pos_y}, neg_y={yaw_from_neg_y}"
    );
}

#[test]
fn gap_086_hostage_can_touch_open_sliding_and_rotating_doors() {
    let extra = vec![entity(&[
        ("classname", "hostage_entity"),
        ("origin", "0 0 0"),
    ])];
    let mut b = setup_stub_bench(extra, 1);
    b.run(|game, eng| {
        let hostage = eng
            .find_by_classname(None, "hostage_entity")
            .expect("hostage must exist");
        let slide = spawn_brush_box(
            game,
            eng,
            "func_door",
            Vec3::new(200.0, 0.0, 0.0),
            Vec3::new(0.0, 90.0, 0.0),
            Vec3::new(64.0, 16.0, 64.0),
            0,
            &[("speed", "200")],
        );
        let rot = spawn_brush_box(
            game,
            eng,
            "func_door_rotating",
            Vec3::new(-200.0, 0.0, 0.0),
            Vec3::ZERO,
            Vec3::new(64.0, 16.0, 64.0),
            0,
            &[("speed", "200"), ("distance", "90")],
        );
        game.touch(eng, slide, hostage);
        game.touch(eng, rot, hostage);
        assert!(
            eng.ent(slide).unwrap().velocity.length() > 1.0,
            "hostage touching func_door must open it"
        );
        assert!(
            eng.ent(rot).unwrap().avelocity.length() > 1.0,
            "hostage touching func_door_rotating must open it"
        );
    });
}

#[test]
fn gap_086_double_sliding_doors_linked() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    b.run(|game, eng| {
        let door_a = spawn_brush_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 200.0, 0.0),
            Vec3::new(0.0, 180.0, 0.0),
            Vec3::new(64.0, 16.0, 64.0),
            0,
            &[("speed", "200")],
        );
        let door_b = spawn_brush_box(
            game,
            eng,
            "func_door",
            Vec3::new(64.0, 200.0, 0.0), // touching door_a at x=64
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(64.0, 16.0, 64.0),
            0,
            &[("speed", "200")],
        );
        let p0 = eng.client_edict(0);
        game.touch(eng, door_a, p0);
        assert!(
            eng.ent(door_a).unwrap().velocity.length() > 1.0,
            "touched door_a must open"
        );
        assert!(
            eng.ent(door_b).unwrap().velocity.length() > 1.0,
            "touching unnamed partner func_door door_b must open together with door_a"
        );
    });
}

#[test]
#[ignore = "GAP-086 not fixed: FuncDoorRotating lacks double-door partner linkage (trigger_touching_unnamed_partners is only called from FuncDoor)"]
fn gap_086_double_rotating_doors_linked() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    b.run(|game, eng| {
        let rot_a = spawn_brush_box(
            game,
            eng,
            "func_door_rotating",
            Vec3::new(0.0, 200.0, 0.0),
            Vec3::ZERO,
            Vec3::new(64.0, 16.0, 64.0),
            0,
            &[("speed", "200"), ("distance", "90")],
        );
        let rot_b = spawn_brush_box(
            game,
            eng,
            "func_door_rotating",
            Vec3::new(64.0, 200.0, 0.0),
            Vec3::ZERO,
            Vec3::new(64.0, 16.0, 64.0),
            0,
            &[("speed", "200"), ("distance", "90")],
        );
        let p0 = eng.client_edict(0);
        game.touch(eng, rot_a, p0);
        assert!(
            eng.ent(rot_a).unwrap().avelocity.length() > 1.0,
            "touched rot_a must open"
        );
        assert!(
            eng.ent(rot_b).unwrap().avelocity.length() > 1.0,
            "touching unnamed partner func_door_rotating rot_b must open together with rot_a"
        );
    });
}

#[test]
fn gap_086_momentary_rot_button_not_solid_flag_is_bit_0() {
    let mut b = setup_stub_bench(Vec::new(), 1);
    b.run(|game, eng| {
        let non_solid = spawn_brush_box(
            game,
            eng,
            "momentary_rot_button",
            Vec3::new(0.0, 200.0, 0.0),
            Vec3::ZERO,
            Vec3::new(32.0, 32.0, 32.0),
            1 << 0,
            &[],
        );
        let bit4_only = spawn_brush_box(
            game,
            eng,
            "momentary_rot_button",
            Vec3::new(100.0, 200.0, 0.0),
            Vec3::ZERO,
            Vec3::new(32.0, 32.0, 32.0),
            1 << 4,
            &[],
        );
        assert_eq!(
            eng.ent(non_solid).unwrap().solid,
            SOLID_NOT,
            "momentary_rot_button spawnflags (1 << 0) must set SOLID_NOT"
        );
        assert_ne!(
            eng.ent(bit4_only).unwrap().solid,
            SOLID_NOT,
            "momentary_rot_button spawnflags (1 << 4) must NOT set SOLID_NOT"
        );
    });
}

#[test]
fn gap_086_door_and_button_emit_move_stop_and_press_sounds() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "-200 0 36"),
        ]),
        entity(&[
            ("classname", "func_door"),
            ("targetname", "snd_door"),
            ("model", "*1"),
            ("angles", "0 90 0"),
            ("speed", "200"),
            ("wait", "-1"),
            ("movesnd", "1"),
            ("stopsnd", "1"),
        ]),
        entity(&[
            ("classname", "func_button"),
            ("targetname", "snd_btn"),
            ("model", "*2"),
            ("sounds", "1"),
        ]),
    ];
    let map = bsp_with_boxes(
        "gap_086_sounds",
        ents,
        &[
            (Vec3::new(32.0, 32.0, 0.0), Vec3::new(64.0, 64.0, 32.0)),
            (Vec3::new(32.0, -32.0, 0.0), Vec3::new(48.0, -16.0, 16.0)),
        ],
    );
    let mut b = Bench::with_userinfo(map, 1, &[]);
    b.idle_cmds = true;
    b.step(4);
    b.probe.clear_messages();

    b.run(|game, eng| {
        let door = eng.find_by_classname(None, "func_door").expect("door");
        let btn = eng.find_by_classname(None, "func_button").expect("button");
        game.test_use_entity(eng, door);
        game.test_use_entity(eng, btn);
    });
    b.step(30); // let door finish travel and emit stop sound

    let sound_count = b
        .probe
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::Sound(_)))
        .count();
    assert!(
        sound_count >= 3,
        "door move + door stop + button press must emit >= 3 SvcMessage::Sound events, got {sound_count}"
    );
}

// ============================================================================
// GAP-093: ZBot climbs vertical func_ladder with on_ladder & zero jumps
// ============================================================================

#[test]
fn gap_093_bot_climbs_func_ladder_sets_on_ladder_and_never_jumps() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "350 0 216"),
        ]),
        entity(&[("classname", "func_ladder"), ("model", "*1")]),
        entity(&[("classname", "func_wall"), ("model", "*2")]),
        entity(&[("classname", "func_bomb_target"), ("model", "*3")]),
    ];
    let map = bsp_with_boxes(
        "gap_093_ladder",
        ents,
        &[
            (Vec3::new(140.0, -32.0, 0.0), Vec3::new(164.0, 32.0, 180.0)),
            (Vec3::new(164.0, -96.0, 0.0), Vec3::new(420.0, 96.0, 180.0)),
            (
                Vec3::new(260.0, -64.0, 180.0),
                Vec3::new(380.0, 64.0, 260.0),
            ),
        ],
    );
    let mut b = setup_bot_bench(map, 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(5);

    let bot = b.run(|g, eng| {
        let slot = *bot_slots(eng).first().expect("CT bot must exist");
        g.place_player(eng, slot, Vec3::new(112.0, 0.0, 36.0));
        slot
    });

    let mut saw_on_ladder = false;
    let mut jump_while_on_ladder = 0u32;
    let mut max_z = 0.0f32;
    for _ in 0..450 {
        b.step(1);
        let (z, on_lad, buttons) = b.run(move |g, eng| {
            let z = eng.ent(eng.client_edict(bot)).map_or(0.0, |v| v.origin.z);
            (
                z,
                bot_on_ladder(g.state(), bot),
                bot_last_buttons(g.state(), bot),
            )
        });
        if on_lad {
            saw_on_ladder = true;
            if buttons & (IN_JUMP as u16) != 0 {
                jump_while_on_ladder += 1;
            }
        }
        max_z = max_z.max(z);
        if max_z >= 150.0 && saw_on_ladder {
            break;
        }
    }

    assert!(
        saw_on_ladder,
        "bot climbing func_ladder must detect on_ladder (MOVETYPE_FLY / func_ladder)"
    );
    assert!(
        max_z >= 120.0,
        "bot must climb vertical func_ladder > 120u, reached max_z={max_z}"
    );
    assert_eq!(
        jump_while_on_ladder, 0,
        "3D ladder stuck check must NEVER press IN_JUMP while on_ladder"
    );
}

// ============================================================================
// GAP-095: ZBot run_player_move runs at 100 Hz (not throttled to 30 Hz)
// ============================================================================

#[test]
fn gap_095_zbot_run_player_move_ticks_at_100hz() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "500 0 36"),
        ]),
    ];
    let map = bsp_with_boxes("gap_095_100hz", ents, &[]);
    let mut b = setup_bot_bench(map, 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(5);

    let (bot, start_ticks) = b.run(|g, eng| {
        let slot = *bot_slots(eng).first().expect("CT bot must exist");
        (slot, bot_cmd_tick_count(g.state(), slot))
    });
    b.step(100); // 1.00s at 100 Hz server tickrate
    let end_ticks = b.run(move |g, _| bot_cmd_tick_count(g.state(), bot));
    let delta = end_ticks.saturating_sub(start_ticks);
    assert!(
        delta >= 95,
        "ZBot run_player_move must execute at ~100 Hz (>= 95 ticks in 1.0s), got {delta} (30 Hz bug would be ~30)"
    );
}

// ============================================================================
// GAP-097: ZBot hostage escort gathers adjacent hostages & escorts trailing into rescue zone
// ============================================================================

#[test]
fn gap_097_ct_bot_gathers_both_hostages_and_escorts_trailing_into_rescue_zone() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "600 400 36"),
        ]),
        entity(&[("classname", "hostage_entity"), ("origin", "120 -30 36")]),
        entity(&[("classname", "hostage_entity"), ("origin", "120 40 36")]),
        entity(&[("classname", "func_hostage_rescue"), ("model", "*1")]),
    ];
    let map = bsp_with_boxes(
        "gap_097_hostages",
        ents,
        &[(Vec3::new(340.0, -96.0, 0.0), Vec3::new(480.0, 96.0, 128.0))],
    );
    let mut b = setup_bot_bench(map, 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(5);

    let bot = b.run(|g, eng| {
        let slot = *bot_slots(eng).first().expect("CT bot must exist");
        g.place_player(eng, slot, Vec3::new(40.0, 0.0, 36.0));
        slot
    });
    let _ = bot;

    let mut rescued_total = 0i32;
    for _ in 0..900 {
        b.step(1);
        rescued_total = b.run(|g, _| g.state().rules.hostages_rescued);
        if rescued_total >= 2 {
            break;
        }
    }
    assert!(
        rescued_total >= 2,
        "CT bot must gather BOTH adjacent hostages and escort trailing hostage all the way into func_hostage_rescue, rescued={rescued_total}"
    );
}

// ============================================================================
// GAP-100: ZBot door +use edge pulse (< 52u, never >= 64u) & shooting func_breakable
// ============================================================================

#[test]
fn gap_100_bot_door_use_is_edge_pulsed_inside_52u_and_opens_use_only_door() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "420 0 36"),
        ]),
        entity(&[
            ("classname", "func_door"),
            ("model", "*1"),
            ("angles", "0 90 0"),
            ("speed", "200"),
            ("wait", "4"),
            ("spawnflags", "256"), // SF_DOOR_USE_ONLY
        ]),
        entity(&[("classname", "func_wall"), ("model", "*2")]),
        entity(&[("classname", "func_wall"), ("model", "*3")]),
    ];
    let door_min = Vec3::new(180.0, -48.0, 0.0);
    let door_max = Vec3::new(196.0, 48.0, 96.0);
    let map = bsp_with_boxes(
        "gap_100_door",
        ents,
        &[
            (door_min, door_max),
            (Vec3::new(180.0, 48.0, 0.0), Vec3::new(196.0, 256.0, 128.0)),
            (
                Vec3::new(180.0, -256.0, 0.0),
                Vec3::new(196.0, -48.0, 128.0),
            ),
        ],
    );
    let mut b = setup_bot_bench(map, 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(5);

    let bot = b.run(|g, eng| {
        let slot = *bot_slots(eng).first().expect("CT bot must exist");
        g.place_player(eng, slot, Vec3::new(60.0, 0.0, 36.0));
        slot
    });

    let mut use_far_count = 0u32;
    let mut use_near_pulses = 0u32;
    let mut consecutive_use_frames = 0u32;
    let mut max_consecutive_use = 0u32;
    let mut passed_door = false;

    for _ in 0..400 {
        b.step(1);
        let (pos, buttons) = b.run(move |g, eng| {
            let pos = eng
                .ent(eng.client_edict(bot))
                .map_or(Vec3::ZERO, |v| v.origin);
            (pos, bot_last_buttons(g.state(), bot))
        });
        let closest = pos.clamp(door_min, door_max);
        let dist_box = (pos - closest).truncate().length();
        let using = buttons & (IN_USE as u16) != 0;
        if using {
            consecutive_use_frames += 1;
            max_consecutive_use = max_consecutive_use.max(consecutive_use_frames);
            if dist_box >= 64.0 {
                use_far_count += 1;
            } else if dist_box < 52.0 {
                use_near_pulses += 1;
            }
        } else {
            consecutive_use_frames = 0;
        }
        if pos.x > 220.0 {
            passed_door = true;
            break;
        }
    }

    assert_eq!(
        use_far_count, 0,
        "bot must NEVER press +use at >= 64u from door (old 88u bug)"
    );
    assert!(
        use_near_pulses >= 1,
        "bot must pulse +use when within < 52u of SF_DOOR_USE_ONLY door"
    );
    assert!(
        max_consecutive_use <= 1,
        "door +use must be edge-pulsed (not held continuously), max consecutive frames={max_consecutive_use}"
    );
    assert!(
        passed_door,
        "bot must open SF_DOOR_USE_ONLY door and pass through beyond x=220"
    );
}

#[test]
fn gap_100_bot_shoots_and_shatters_blocking_func_breakable() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "40 0 36")]),
        entity(&[
            ("classname", "func_breakable"),
            ("model", "*1"),
            ("health", "40"),
            ("material", "0"), // glass
        ]),
        entity(&[("classname", "func_wall"), ("model", "*2")]),
        entity(&[("classname", "func_wall"), ("model", "*3")]),
        entity(&[("classname", "info_bomb_target"), ("origin", "360 0 0")]),
    ];
    let map = bsp_with_boxes(
        "gap_100_breakable",
        ents,
        &[
            (Vec3::new(152.0, -56.0, 0.0), Vec3::new(168.0, 56.0, 96.0)),
            (Vec3::new(144.0, 56.0, 0.0), Vec3::new(176.0, 336.0, 128.0)),
            (
                Vec3::new(144.0, -336.0, 0.0),
                Vec3::new(176.0, -56.0, 128.0),
            ),
        ],
    );
    let mut b = setup_bot_bench(map, 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(10);

    let bot = b.run(|_, eng| *bot_slots(eng).first().expect("CT bot must exist"));

    let mut attacked = false;
    let mut shattered = false;
    let mut advanced = false;
    for _ in 0..840 {
        b.step(1);
        let (pos, buttons, breakable_alive) = b.run(move |g, eng| {
            let pos = eng
                .ent(eng.client_edict(bot))
                .map_or(Vec3::ZERO, |v| v.origin);
            let alive = eng
                .find_by_classname(None, "func_breakable")
                .and_then(|id| eng.ent(id))
                .is_some_and(|v| v.health > 0.0 && v.solid != SOLID_NOT);
            (pos, bot_last_buttons(g.state(), bot), alive)
        });
        if buttons & (IN_ATTACK as u16) != 0 {
            attacked = true;
        }
        if !breakable_alive {
            shattered = true;
        }
        if shattered && pos.x > 220.0 {
            advanced = true;
            break;
        }
    }

    assert!(
        attacked,
        "bot must press IN_ATTACK against blocking func_breakable"
    );
    assert!(
        shattered,
        "bot must shatter blocking func_breakable glass/vent"
    );
    assert!(
        advanced,
        "bot must advance past the shattered func_breakable"
    );
}

// ============================================================================
// GAP-228: ZBot human radio order compliance wired end-to-end in cs-game
// ============================================================================

#[test]
fn gap_228_game_human_radio_wires_to_bot_follow_hold_backup_report_dedup() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[("classname", "info_player_start"), ("origin", "220 0 36")]),
        entity(&[("classname", "info_bomb_target"), ("origin", "1400 0 0")]),
    ];
    let map = bsp_with_boxes("gap_228_radio", ents, &[]);
    let mut b = setup_bot_bench(map, 4);
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
    });
    let _ = b.server.console_command("bot_add_ct");
    b.step(20);

    let bot = b.run(|_, eng| *bot_slots(eng).first().expect("CT bot must exist"));
    b.run(move |game, eng| {
        game.place_player(eng, 0, Vec3::new(-180.0, 0.0, 36.0));
        game.place_player(eng, bot, Vec3::new(220.0, 0.0, 36.0));
    });
    b.probe.clear_messages();

    // 1. Human sends "followme" -> bot sets follow_leader_id = Some(0), state = Follow,
    //    and replies Affirmative/Roger exactly once (deduplicated).
    b.run(|g, eng| g.client_command(eng, 0, &["followme".to_string()]));
    b.step(120);
    let (leader, state) = b.run(move |g, _| {
        (
            bot_follow_leader_id(g.state(), bot),
            bot_tactical_state(g.state(), bot),
        )
    });
    assert_eq!(
        leader,
        Some(0),
        "followme must set follow_leader_id to human slot 0"
    );
    assert_eq!(state, Some(BotTacticalState::Follow));
    let affirm_count = b
        .messages()
        .iter()
        .filter(|m| {
            matches!(
                m,
                CsUserMsg::SendAudio { sender_id, audio_code, .. }
                    if *sender_id == bot + 1
                        && (audio_code.to_ascii_uppercase().contains("AFFIRM")
                            || audio_code.to_ascii_uppercase().contains("ROGER"))
            )
        })
        .count();
    assert_eq!(
        affirm_count, 1,
        "followme must trigger exactly 1 Affirmative/Roger reply (one-shot dedup), got {affirm_count}"
    );

    // 2. Human sends "holdpos" -> HoldPosition, clears follow_leader_id.
    b.step(160); // clear radio cooldown
    b.probe.clear_messages();
    b.run(|g, eng| g.client_command(eng, 0, &["holdpos".to_string()]));
    b.step(60);
    let (leader2, state2) = b.run(move |g, _| {
        (
            bot_follow_leader_id(g.state(), bot),
            bot_tactical_state(g.state(), bot),
        )
    });
    assert_eq!(leader2, None, "holdpos must clear follow_leader_id");
    assert_eq!(state2, Some(BotTacticalState::HoldPosition));

    // 3. Human moves 400u away and sends "needbackup" -> MoveTo.
    b.step(160);
    b.run(|g, eng| {
        g.place_player(eng, 0, Vec3::new(-500.0, 0.0, 36.0));
        send_player_radio(g.state_mut(), eng, 0, "needbackup");
    });
    b.step(20);
    let state3 = b.run(move |g, _| bot_tactical_state(g.state(), bot));
    assert_eq!(
        state3,
        Some(BotTacticalState::MoveTo),
        "needbackup must switch bot to MoveTo toward human"
    );

    // 4. Human sends "report" -> bot replies ReportingIn/Clear/Enemy.
    b.step(160);
    b.probe.clear_messages();
    b.run(|g, eng| send_player_radio(g.state_mut(), eng, 0, "report"));
    b.step(40);
    let report_msgs = b.messages();
    assert!(
        report_msgs.iter().any(|m| matches!(
            m,
            CsUserMsg::SendAudio { sender_id, audio_code, .. }
                if *sender_id == bot + 1
                    && (audio_code.to_ascii_uppercase().contains("REPRTINGIN")
                        || audio_code.to_ascii_uppercase().contains("REPORT")
                        || audio_code.to_ascii_uppercase().contains("CLEAR")
                        || audio_code.to_ascii_uppercase().contains("ENEMY"))
        )),
        "report radio must elicit a ReportingIn/Clear/Enemy reply, got {report_msgs:?}"
    );
}
