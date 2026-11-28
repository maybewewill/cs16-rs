//! Wave 1 Track 1.4 & Track 5.2 verification suite for Smart, Human-Like 100 Hz ZBot AI:
//! 1. 100 Hz `run_player_move` produces smooth monotonic 10 ms origin steps (zero 30 Hz step-skipping).
//! 2. 3D ladder climbing (`func_ladder`): climbs > 120u onto the top ledge with 0 `IN_JUMP` presses.
//! 3. `+use` door opening (`SF_DOOR_USE_ONLY`): pulses `IN_USE` at < 52u while facing door and passes through.
//! 4. `func_breakable` glass/vent shattering: detects, shoots/knifes until `health <= 0`, and advances.
//! 5. Elevated smoke LoS occlusion (`smoke_origin + (0,0,55)`) AND flashbang `CCSBot::Blind` state
//!    (`blind_alpha >= 200`, never tracks a laterally moving enemy while blind).
//! 6. Multi-hostage CT gathering (`IN_USE`) and full escort into `func_hostage_rescue` until rescued.
//! 7. Human radio orders (`Follow Me`, `Hold This Position`): sets `follow_leader_id`, replies
//!    `"Affirmative"` once per call (zero spam), and follows/holds cleanly.

mod common;

use std::sync::Arc;

use common::{Bench, discover, entity, map_named};
use cs_assets::bsp::{BspMap, BspModel, ClipNode, Entity, Leaf, LightmapAtlas, Node, Plane};
use cs_bot::combat::angle_diff;
use cs_bot::tactics::BotTacticalState;
use cs_engine::collision::Hull;
use cs_engine::consts::SOLID_NOT;
use cs_engine::{EngineApi, GameDll, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_game::bots::{
    bot_cmd_tick_count, bot_follow_leader_id, bot_last_buttons, bot_on_ladder, bot_tactical_state,
};
use cs_game::entity::GameEntity;
use cs_game::player::Team;
use cs_game::weapons::{WEAPON_NOCLIP, WeaponId, new_weapon};
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::usermsg::CsUserMsg;
use cs_sim::pm::consts::{IN_ATTACK, IN_JUMP, IN_USE};
use glam::Vec3;

const CONTENTS_EMPTY: i32 = -1;
const CONTENTS_SOLID: i32 = -2;

fn minimal_bsp_raw() -> Vec<u8> {
    let mut raw = vec![0u8; 4 + 15 * 8];
    raw[..4].copy_from_slice(&30i32.to_le_bytes());
    raw
}

/// Real `BspMap` with a solid floor at `z = 0` (`z < 0` solid across all 4 GoldSrc hulls)
/// plus axis-aligned brush submodels (`*1`, `*2`, ...), each baked in GoldSrc world coordinates
/// `(mins, maxs)` (so `origin = 0 0 0` matches real compiled HL/CS BSP brush models, including
/// `PM_LadderMove`'s `ladder_center = (modelmins + modelmaxs) * 0.5`).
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
        // Sentinel clipnode so `hull_range(Hull::Crouched)` has `first (2) < last (>= 3)`
        // even when `boxes` is empty (ReHLDS `PM_RecursiveHullCheck` treats `first >= last`
        // as empty space!).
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

fn bot_slots(eng: &EngineApi<'_>) -> Vec<u8> {
    (0..eng.max_clients())
        .filter(|&s| eng.is_fake_client(s))
        .collect()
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
    b
}

fn point_to_aabb_dist(p: Vec3, lo: Vec3, hi: Vec3) -> f32 {
    let gap = |c: f32, a: f32, b: f32| {
        if c < a {
            a - c
        } else if c > b {
            c - b
        } else {
            0.0
        }
    };
    let dx = gap(p.x, lo.x, hi.x);
    let dy = gap(p.y, lo.y, hi.y);
    let dz = gap(p.z, lo.z, hi.z);
    (dx * dx + dy * dy + dz * dz).sqrt()
}

// -----------------------------------------------------------------------------------------------
// 1. 100 Hz Bot Upkeep: Smooth Monotonic 10 ms Origin Steps (Zero 30 Hz Step-Skipping)
// -----------------------------------------------------------------------------------------------

#[test]
fn scenario_1_100hz_bot_ticks_produce_smooth_monotonic_10ms_origin_steps() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "-900 0 36")]),
        entity(&[("classname", "info_bomb_target"), ("origin", "900 0 0")]),
    ];
    let mut b = setup_bot_bench(bsp_with_boxes("v1_100hz", ents, &[]), 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(40); // Spawn, accelerate to steady running speed toward +X bombsite.

    let bot = b.run(|_, eng| bot_slots(eng)[0]);
    let (mut prev_pos, mut prev_ticks) = b.run(move |g, eng| {
        (
            eng.ent(eng.client_edict(bot)).unwrap().origin,
            bot_cmd_tick_count(g.state(), bot),
        )
    });

    let mut step_deltas = Vec::new();
    let mut tick_increments = Vec::new();
    for _ in 0..25 {
        // Note: `b.run(...)` advances exactly ONE 10 ms server tick (`100 Hz`)!
        let (pos, ticks) = b.run(move |g, eng| {
            (
                eng.ent(eng.client_edict(bot)).unwrap().origin,
                bot_cmd_tick_count(g.state(), bot),
            )
        });
        tick_increments.push(ticks - prev_ticks);
        step_deltas.push(pos.x - prev_pos.x);
        prev_pos = pos;
        prev_ticks = ticks;
    }

    assert!(
        tick_increments.iter().all(|&inc| inc == 1),
        "bot run_player_move must execute on EVERY 10 ms server tick (100 Hz), got increments={tick_increments:?}"
    );
    assert!(
        step_deltas.iter().all(|&dx| dx > 0.5 && dx < 4.5),
        "every 10 ms tick must advance origin smoothly and monotonically without 30 Hz stall/jump spikes, got dx={step_deltas:?}"
    );

    // Real Steam `de_dust2`: verify 100 Hz bot upkeep runs every single 10 ms tick cleanly.
    if let Some(vfs) = discover()
        && vfs.exists("maps/de_dust2.bsp")
    {
        let mut game = CsGame::new();
        game.load_bot_assets(&vfs);
        let mut sb = Bench::with_game(
            map_named(&vfs, "de_dust2"),
            ServerConfig {
                max_clients: 6,
                ..Default::default()
            },
            &[],
            false,
            &[],
            game,
        );
        let _ = sb.server.console_command("mp_freezetime 0");
        sb.run(|g, eng| g.end_freeze_period(eng));
        let _ = sb.server.console_command("bot_add_ct");
        sb.step(30);
        let sbot = sb.run(|_, eng| bot_slots(eng)[0]);
        let mut prev_t = sb.run(move |g, _| bot_cmd_tick_count(g.state(), sbot));
        for _ in 0..10 {
            let cur_t = sb.run(move |g, _| bot_cmd_tick_count(g.state(), sbot));
            assert_eq!(
                cur_t - prev_t,
                1,
                "de_dust2 bot must run_player_move on every 10 ms tick"
            );
            prev_t = cur_t;
        }
    }
}

// -----------------------------------------------------------------------------------------------
// 2. 3D Ladder Climbing (`func_ladder`): > 120u Climb to Top Ledge, 0 `IN_JUMP` Presses
// -----------------------------------------------------------------------------------------------

#[test]
fn scenario_2_bot_climbs_vertical_func_ladder_to_top_ledge_with_zero_jumps() {
    // Upper ledge `*1` (`x in [160..420], y in [-140..140], z in [0..160]`),
    // Vertical `func_ladder` `*2` flush against its West face (`x in [148..160], y in [-28..28], z in [0..160]`).
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "60 0 36")]),
        entity(&[("classname", "func_wall"), ("model", "*1")]),
        entity(&[("classname", "func_ladder"), ("model", "*2")]),
        entity(&[("classname", "info_bomb_target"), ("origin", "310 0 160")]),
    ];
    let boxes = [
        (
            Vec3::new(160.0, -140.0, 0.0),
            Vec3::new(420.0, 140.0, 160.0),
        ),
        (Vec3::new(148.0, -28.0, 0.0), Vec3::new(160.0, 28.0, 160.0)),
    ];
    let mut b = setup_bot_bench(bsp_with_boxes("v1_ladder", ents, &boxes), 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(10);

    let bot = b.run(|_, eng| bot_slots(eng)[0]);
    let start_z = b.run(move |_, eng| eng.ent(eng.client_edict(bot)).unwrap().origin.z);

    let mut max_z = start_z;
    let mut saw_on_ladder = false;
    let mut jump_presses_on_ladder = 0usize;
    let mut reached_top_ledge = false;

    for _ in 0..900 {
        let (pos, on_lad, buttons) = b.run(move |g, eng| {
            (
                eng.ent(eng.client_edict(bot)).unwrap().origin,
                bot_on_ladder(g.state(), bot),
                bot_last_buttons(g.state(), bot),
            )
        });
        max_z = max_z.max(pos.z);
        if on_lad {
            saw_on_ladder = true;
            if (buttons & (IN_JUMP as u16)) != 0 {
                jump_presses_on_ladder += 1;
            }
        }
        if pos.z > start_z + 120.0 && pos.x > 165.0 && !on_lad {
            reached_top_ledge = true;
            break;
        }
    }

    assert!(saw_on_ladder, "bot must engage the vertical func_ladder");
    assert_eq!(
        jump_presses_on_ladder, 0,
        "bot must NEVER press IN_JUMP while on a ladder"
    );
    assert!(
        max_z - start_z > 120.0,
        "bot must climb > 120u vertically (start_z={start_z}, max_z={max_z})"
    );
    assert!(
        reached_top_ledge,
        "bot must dismount cleanly onto the top ledge (start_z={start_z}, max_z={max_z})"
    );

    // Real Steam stock ladder maps (`de_nuke`, `cs_assault`, `de_train`) when VFS is mounted.
    if let Some(vfs) = discover() {
        for map_name in ["de_nuke", "cs_assault", "de_train"] {
            if !vfs.exists(&format!("maps/{map_name}.bsp")) {
                continue;
            }
            let mut game = CsGame::new();
            game.load_bot_assets(&vfs);
            let mut sb = Bench::with_game(
                map_named(&vfs, map_name),
                ServerConfig {
                    max_clients: 4,
                    ..Default::default()
                },
                &[],
                false,
                &[],
                game,
            );
            let _ = sb.server.console_command("bot_add_ct");
            sb.step(5);
            let ladders = sb.run(|g, _| g.bot_nav_mesh().map_or(0, |m| m.ladders().len()));
            assert!(
                ladders > 0,
                "{map_name}: nav mesh must detect & link map func_ladder brushes"
            );
        }
    }
}

// -----------------------------------------------------------------------------------------------
// 3. `+use` Door (`SF_DOOR_USE_ONLY`): Pulses `IN_USE` at < 52u Facing Door & Passes Through
// -----------------------------------------------------------------------------------------------

#[test]
fn scenario_3_bot_opens_use_only_door_with_in_use_at_lt_52u_and_passes_through() {
    // Flanking solid walls `*2` and `*3` leave a single 112u doorway blocked by `SF_DOOR_USE_ONLY`
    // sliding `func_door` `*1` (slides +Y on `+use`).
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "40 0 36")]),
        entity(&[
            ("classname", "func_door"),
            ("model", "*1"),
            ("angles", "0 90 0"),
            ("spawnflags", "256"), // SF_DOOR_USE_ONLY
            ("speed", "220"),
            ("wait", "6"),
        ]),
        entity(&[("classname", "func_wall"), ("model", "*2")]),
        entity(&[("classname", "func_wall"), ("model", "*3")]),
        entity(&[("classname", "info_bomb_target"), ("origin", "360 0 0")]),
    ];
    let boxes = [
        (Vec3::new(150.0, -56.0, 0.0), Vec3::new(170.0, 56.0, 128.0)), // *1 door
        (Vec3::new(144.0, 56.0, 0.0), Vec3::new(176.0, 336.0, 128.0)), // *2 north wall
        (
            Vec3::new(144.0, -336.0, 0.0),
            Vec3::new(176.0, -56.0, 128.0),
        ), // *3 south wall
    ];
    let mut b = setup_bot_bench(bsp_with_boxes("v1_door_use", ents, &boxes), 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(10);

    let bot = b.run(|_, eng| bot_slots(eng)[0]);
    let mut use_distances = Vec::new();
    let mut max_door_y = 0.0_f32;
    let mut max_bot_x = 0.0_f32;

    for _ in 0..760 {
        // Inspect every single 10 ms tick so the 1-tick rising IN_USE pulse is always captured.
        let (pos, buttons, door_y, door_box) = b.run(move |g, eng| {
            let pos = eng.ent(eng.client_edict(bot)).unwrap().origin;
            let door_id = eng.find_by_classname(None, "func_door").unwrap();
            let dv = eng.ent(door_id).unwrap();
            (
                pos,
                bot_last_buttons(g.state(), bot),
                dv.origin.y,
                (dv.absmin, dv.absmax),
            )
        });
        max_door_y = max_door_y.max(door_y);
        max_bot_x = max_bot_x.max(pos.x);
        if (buttons & (IN_USE as u16)) != 0 {
            use_distances.push(point_to_aabb_dist(pos, door_box.0, door_box.1));
        }
        if max_door_y > 50.0 && max_bot_x > 230.0 {
            break;
        }
    }

    assert!(
        !use_distances.is_empty(),
        "bot must pulse IN_USE when approaching SF_DOOR_USE_ONLY door (max_door_y={max_door_y}, max_bot_x={max_bot_x})"
    );
    assert!(
        use_distances.iter().all(|&d| d < 52.0),
        "bot must only press IN_USE once within < 52u of door, got distances={use_distances:?}"
    );
    assert!(
        max_door_y > 50.0,
        "SF_DOOR_USE_ONLY door must open after bot IN_USE pulse (max_door_y={max_door_y})"
    );
    assert!(
        max_bot_x > 230.0,
        "bot must pass cleanly through the opened doorway (max_bot_x={max_bot_x})"
    );
}

// -----------------------------------------------------------------------------------------------
// 4. `func_breakable` Vent/Window: Shatters Blocking Glass (`health <= 0`) and Advances
// -----------------------------------------------------------------------------------------------

#[test]
fn scenario_4_bot_shatters_blocking_func_breakable_and_advances() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "40 0 36")]),
        entity(&[
            ("classname", "func_breakable"),
            ("model", "*1"),
            ("health", "40"),
            ("material", "0"),
        ]),
        entity(&[("classname", "func_wall"), ("model", "*2")]),
        entity(&[("classname", "func_wall"), ("model", "*3")]),
        entity(&[("classname", "info_bomb_target"), ("origin", "360 0 0")]),
    ];
    let boxes = [
        (Vec3::new(152.0, -56.0, 0.0), Vec3::new(168.0, 56.0, 96.0)), // *1 breakable glass/vent
        (Vec3::new(144.0, 56.0, 0.0), Vec3::new(176.0, 336.0, 128.0)), // *2 north wall
        (
            Vec3::new(144.0, -336.0, 0.0),
            Vec3::new(176.0, -56.0, 128.0),
        ), // *3 south wall
    ];
    let mut b = setup_bot_bench(bsp_with_boxes("v1_breakable", ents, &boxes), 4);
    let _ = b.server.console_command("bot_add_ct");
    b.step(10);

    let bot = b.run(|_, eng| bot_slots(eng)[0]);
    let mut shattered = false;
    let mut max_bot_x = 0.0_f32;

    for _ in 0..840 {
        let (pos, brk_hp, brk_solid) = b.run(move |_, eng| {
            let pos = eng.ent(eng.client_edict(bot)).unwrap().origin;
            let brk = eng.find_by_classname(None, "func_breakable").unwrap();
            let bv = eng.ent(brk).unwrap();
            (pos, bv.health, bv.solid)
        });
        max_bot_x = max_bot_x.max(pos.x);
        if brk_hp <= 0.0 && brk_solid == SOLID_NOT {
            shattered = true;
        }
        if shattered && max_bot_x > 230.0 {
            break;
        }
    }

    assert!(
        shattered,
        "bot must shatter blocking func_breakable (health <= 0, SOLID_NOT)"
    );
    assert!(
        max_bot_x > 230.0,
        "bot must advance through the shattered window/vent (max_bot_x={max_bot_x})"
    );

    // Real Steam `cs_office` / `cs_assault`: verify breakable windows & vents exist and navmesh builds cleanly.
    if let Some(vfs) = discover() {
        for map_name in ["cs_office", "cs_assault"] {
            if !vfs.exists(&format!("maps/{map_name}.bsp")) {
                continue;
            }
            let mut game = CsGame::new();
            game.load_bot_assets(&vfs);
            let mut sb = Bench::with_game(
                map_named(&vfs, map_name),
                ServerConfig {
                    max_clients: 4,
                    ..Default::default()
                },
                &[],
                false,
                &[],
                game,
            );
            let _ = sb.server.console_command("bot_add_ct");
            sb.step(5);
            let (areas, breakables) = sb.run(|g, eng| {
                let mut cnt = 0usize;
                let mut cur = None;
                while let Some(id) = eng.find_by_classname(cur, "func_breakable") {
                    cnt += 1;
                    cur = Some(id);
                }
                (g.bot_nav_mesh().map_or(0, |m| m.areas().len()), cnt)
            });
            assert!(
                areas > 0 && breakables > 0,
                "{map_name}: navmesh ({areas} areas) and func_breakable entities ({breakables}) must be live"
            );
        }
    }
}

// -----------------------------------------------------------------------------------------------
// 5. Smoke LoS (sphere on the detonation origin, mp.dll 0x10031B90) & Flashbang `Blind` (No Lateral Tracking)
// -----------------------------------------------------------------------------------------------

#[test]
fn scenario_5_elevated_smoke_blocks_standing_los_and_flashbang_triggers_blind() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "-240 0 36")]),
        entity(&[
            ("classname", "info_player_start"),
            ("origin", "-240 160 36"),
        ]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "240 0 36"),
        ]),
    ];
    let mut b = setup_bot_bench(bsp_with_boxes("v1_smoke_flash", ents, &[]), 6);
    let _ = b.server.console_command("bot_add_ct");
    let _ = b.server.console_command("bot_add_t");
    b.step(360); // Past Game_Commencing restart.

    let (ct, t) = b.run(|g, eng| {
        g.restart_round_now(eng);
        g.end_freeze_period(eng);
        let bots = bot_slots(eng);
        let ct = *bots
            .iter()
            .find(|&&s| g.state().players[usize::from(s)].as_ref().unwrap().team == Team::Ct)
            .unwrap();
        let t = *bots
            .iter()
            .find(|&&s| g.state().players[usize::from(s)].as_ref().unwrap().team == Team::Terrorist)
            .unwrap();
        // Give both high HP so neither dies during observation, and place CT looking at T.
        g.state_mut().players[usize::from(ct)]
            .as_mut()
            .unwrap()
            .health = 5000.0;
        g.state_mut().players[usize::from(t)]
            .as_mut()
            .unwrap()
            .health = 5000.0;
        g.place_player(eng, ct, Vec3::new(-240.0, 0.0, 36.0));
        g.place_player(eng, t, Vec3::new(240.0, 0.0, 36.0));
        if let Some(v) = eng.ent_mut(eng.client_edict(ct)) {
            v.v_angle = Vec3::new(0.0, 0.0, 0.0);
        }
        (ct, t)
    });

    // Confirm clear LoS first -> CT enters Attack.
    b.step(20);
    let state_clear = b.run(move |g, _| bot_tactical_state(g.state(), ct));
    assert_eq!(
        state_clear,
        Some(BotTacticalState::Attack),
        "CT bot facing unobstructed T bot must enter Attack"
    );

    // Part A: Detonate a real smoke grenade on the floor between CT and T (`x = 0, y = 0, z ~ 4`).
    // Use human slot 0 standing briefly at `(0, 0, 36)` to drop a SmokeGrenade straight down.
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
        if let Some(v) = eng.ent_mut(eng.client_edict(0)) {
            v.v_angle = Vec3::new(85.0, 0.0, 0.0);
        }
        assert!(game.give_weapon(
            eng,
            0,
            new_weapon(WeaponId::SmokeGrenade).unwrap(),
            WEAPON_NOCLIP,
            1
        ));
        assert!(game.select_weapon(eng, 0, WeaponId::SmokeGrenade));
        game.set_next_attack(0, 0.0);
        let w = game.weapon_mut(0, WeaponId::SmokeGrenade).unwrap();
        w.next_primary_attack = 0.0;
        w.time_weapon_idle = 0.0;
        let p0 = eng.client_edict(0);
        eng.ent_mut(p0).unwrap().button = IN_ATTACK;
        let cmd_pull = GoldSrcUserCmd {
            msec: 10,
            viewangles: Vec3::new(85.0, 0.0, 0.0),
            buttons: IN_ATTACK as u16,
            ..Default::default()
        };
        common::run_cmd(game, eng, 0, &cmd_pull, 1);
        game.weapon_mut(0, WeaponId::SmokeGrenade)
            .unwrap()
            .time_weapon_idle = 0.0;
        eng.ent_mut(p0).unwrap().button = 0;
        let cmd_rel = GoldSrcUserCmd {
            msec: 10,
            viewangles: Vec3::new(85.0, 0.0, 0.0),
            buttons: 0,
            ..Default::default()
        };
        common::run_cmd(game, eng, 0, &cmd_rel, 2);
        // Settle the thrown smoke grenade gently on the floor at `(0, 0, 4)` so it detonates
        // directly between CT (`-240, 0, 36`) and T (`+240, 0, 36`).
        let mut found_grenade = false;
        let mut cur = None;
        while let Some(gid) = eng.find_by_classname(cur, "grenade") {
            found_grenade = true;
            eng.set_origin(gid, Vec3::new(0.0, 0.0, 4.0));
            if let Some(gv) = eng.ent_mut(gid) {
                gv.velocity = Vec3::ZERO;
                gv.flags |= cs_engine::consts::FL_ONGROUND;
            }
            cur = Some(gid);
        }
        assert!(
            found_grenade,
            "throwing SmokeGrenade must spawn a grenade edict"
        );
        // Move thrower far away so thrower doesn't interfere.
        game.place_player(eng, 0, Vec3::new(0.0, -2500.0, 36.0));
    });

    // Step until the smoke grenade detonates on the ground, keeping CT & T on opposite sides.
    let mut smoke_blocked_attack = false;
    for _ in 0..240 {
        b.step(2);
        let (has_smoke, st) = b.run(move |g, eng| {
            // Hold CT and T at standing eye height across the smoke cloud (`z = 36 + 28 = 64`).
            g.place_player(eng, ct, Vec3::new(-240.0, 0.0, 36.0));
            g.place_player(eng, t, Vec3::new(240.0, 0.0, 36.0));
            let mut active_smoke = false;
            let mut cur = None;
            while let Some(id) = eng.find_by_classname(cur, "grenade") {
                if eng
                    .private::<Box<dyn GameEntity>>(id)
                    .is_some_and(|e| e.smoke_cloud_center().is_some())
                {
                    active_smoke = true;
                }
                cur = Some(id);
            }
            (active_smoke, bot_tactical_state(g.state(), ct))
        });
        if has_smoke && st != Some(BotTacticalState::Attack) {
            smoke_blocked_attack = true;
            break;
        }
    }
    assert!(
        smoke_blocked_attack,
        "elevated smoke cloud (`smoke_origin + (0,0,55)`) must block standing eye-to-eye LoS"
    );

    // Part B: Flashbang Blindness (`blind_alpha = 255 >= 200`) -> enters `Blind` state and
    // does NOT track a laterally moved enemy (`(240, 0, 36) -> (-240, 260, 36)` at yaw +90°).
    b.run(move |g, eng| {
        // Move CT & T clear of the smoke cloud to open ground at y = 800.
        g.place_player(eng, ct, Vec3::new(-240.0, 800.0, 36.0));
        g.place_player(eng, t, Vec3::new(240.0, 800.0, 36.0));
        if let Some(v) = eng.ent_mut(eng.client_edict(ct)) {
            v.v_angle = Vec3::new(0.0, 0.0, 0.0);
        }
        let now = eng.time() as f32;
        // Apply flashbang blindness (`blind_alpha = 255 >= 200`, 3s hold + 2s fade).
        g.set_blind(ct, now, 5.0, 3.0, 2.0, 255);
        // Immediately reposition the T enemy 90° laterally (`+Y`) while CT is blind!
        g.place_player(eng, t, Vec3::new(-240.0, 1060.0, 36.0));
    });

    let mut saw_blind_state = false;
    let mut tracked_moved_enemy = false;
    for _ in 0..60 {
        b.step(1);
        let (st, ct_pos, ct_yaw) = b.run(move |g, eng| {
            // Keep T laterally at +90° relative to CT's pre-flash heading (`yaw = 0°`).
            g.place_player(eng, t, Vec3::new(-240.0, 1060.0, 36.0));
            let v = eng.ent(eng.client_edict(ct)).unwrap();
            (bot_tactical_state(g.state(), ct), v.origin, v.v_angle.y)
        });
        if st == Some(BotTacticalState::Blind) {
            saw_blind_state = true;
            if angle_diff(ct_yaw, 90.0).abs() < 12.0 || ct_pos.y > 900.0 {
                tracked_moved_enemy = true;
            }
        }
    }
    assert!(
        saw_blind_state,
        "flashed bot (`blind_alpha >= 200`) must transition into BotTacticalState::Blind"
    );
    assert!(
        !tracked_moved_enemy,
        "blind bot must NEVER track or chase a laterally moving enemy while blind"
    );
}

// -----------------------------------------------------------------------------------------------
// 6. Multi-Hostage Rescue: CT Bot Gathers Hostages (`IN_USE`) & Escorts Into `func_hostage_rescue`
// -----------------------------------------------------------------------------------------------

#[test]
fn scenario_6_ct_bot_gathers_hostages_and_escorts_to_rescue_zone() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[("classname", "hostage_entity"), ("origin", "150 -24 0")]),
        entity(&[("classname", "hostage_entity"), ("origin", "150 24 0")]),
        entity(&[("classname", "func_hostage_rescue"), ("model", "*1")]),
    ];
    let boxes = [(Vec3::new(-296.0, -96.0, 0.0), Vec3::new(-104.0, 96.0, 96.0))]; // *1 rescue zone (`x in [-296..-104]`)
    let mut b = setup_bot_bench(bsp_with_boxes("v1_hostages", ents, &boxes), 4);
    let _ = b.server.console_command("bot_defer_to_human 0");
    let _ = b.server.console_command("bot_add_ct");
    b.step(10);

    let bot = b.run(|_, eng| bot_slots(eng)[0]);
    let mut max_following = 0usize;
    let mut rescued_count = 0usize;

    for _ in 0..1400 {
        b.step(2);
        let (following, rescued) = b.run(move |_, eng| {
            let bot_edict = eng.client_edict(bot);
            let mut f = 0usize;
            let mut r = 0usize;
            let mut cur = None;
            while let Some(id) = eng.find_by_classname(cur, "hostage_entity") {
                if let Some(ent) = eng.private::<Box<dyn GameEntity>>(id)
                    && ent.is_hostage()
                {
                    if ent.is_hostage_rescued() {
                        r += 1;
                    } else if ent.hostage_follower() == Some(bot_edict) {
                        f += 1;
                    }
                }
                cur = Some(id);
            }
            (f, r)
        });
        max_following = max_following.max(following);
        rescued_count = rescued_count.max(rescued);
        if rescued_count >= 2 {
            break;
        }
    }

    assert!(
        max_following >= 2 || rescued_count >= 2,
        "CT bot must gather multiple hostages with IN_USE (max_following={max_following}, rescued={rescued_count})"
    );
    assert!(
        rescued_count >= 2,
        "CT bot must escort gathered hostages all the way into func_hostage_rescue until is_hostage_rescued() completes (rescued={rescued_count})"
    );

    // Real Steam `cs_italy` & `cs_office`: verify CT bot enters `RescueHostage` with live hostages.
    if let Some(vfs) = discover() {
        for map_name in ["cs_italy", "cs_office"] {
            if !vfs.exists(&format!("maps/{map_name}.bsp")) {
                continue;
            }
            let mut game = CsGame::new();
            game.load_bot_assets(&vfs);
            let mut sb = Bench::with_game(
                map_named(&vfs, map_name),
                ServerConfig {
                    max_clients: 4,
                    ..Default::default()
                },
                &[],
                false,
                &[],
                game,
            );
            let _ = sb.server.console_command("mp_freezetime 0");
            let _ = sb.server.console_command("bot_defer_to_human 0");
            sb.run(|g, eng| g.end_freeze_period(eng));
            let _ = sb.server.console_command("bot_add_ct");
            sb.step(30);
            let st = sb.run(|g, eng| bot_tactical_state(g.state(), bot_slots(eng)[0]));
            assert_eq!(
                st,
                Some(BotTacticalState::RescueHostage),
                "{map_name}: CT bot must enter RescueHostage on real Steam cs_* map"
            );
        }
    }
}

// -----------------------------------------------------------------------------------------------
// 7. Human Radio Orders (`Follow Me` & `Hold This Position`): Deduplicated Once + Obeyed
// -----------------------------------------------------------------------------------------------

#[test]
fn scenario_7_human_radio_follow_me_and_hold_position_deduplicated_once() {
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[("classname", "info_player_start"), ("origin", "220 0 36")]),
        entity(&[("classname", "info_bomb_target"), ("origin", "1400 0 0")]),
    ];
    let mut b = setup_bot_bench(bsp_with_boxes("v1_radio", ents, &[]), 4);
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0));
    });
    let _ = b.server.console_command("bot_add_ct");
    b.step(20);

    let bot = b.run(|_, eng| bot_slots(eng)[0]);
    b.run(move |game, eng| {
        game.place_player(eng, 0, Vec3::new(-180.0, 0.0, 36.0));
        game.place_player(eng, bot, Vec3::new(220.0, 0.0, 36.0));
    });
    b.probe.clear_messages();

    // Human sends `"followme"` via real client radio command!
    b.run(|game, eng| {
        game.client_command(eng, 0, &["followme".to_string()]);
    });

    // Step 120 ticks (1.2s) -> bot must set `follow_leader_id = Some(0)`, reply Affirmative ONCE,
    // and move toward the human leader (`x = -180`).
    b.step(120);

    let (leader, state_follow, bot_x_after_follow) = b.run(move |g, eng| {
        (
            bot_follow_leader_id(g.state(), bot),
            bot_tactical_state(g.state(), bot),
            eng.ent(eng.client_edict(bot)).unwrap().origin.x,
        )
    });
    let affirm_count_follow = b
        .messages()
        .iter()
        .filter(|m| {
            matches!(
                m,
                CsUserMsg::SendAudio { sender_id, audio_code, .. }
                    if *sender_id == bot + 1
                        && (audio_code.to_ascii_uppercase().contains("ROGER")
                            || audio_code.to_ascii_uppercase().contains("AFFIRM"))
            )
        })
        .count();

    assert_eq!(
        leader,
        Some(0),
        "Follow Me radio must set follow_leader_id to human slot 0"
    );
    assert_eq!(state_follow, Some(BotTacticalState::Follow));
    assert_eq!(
        affirm_count_follow, 1,
        "Follow Me must trigger exactly ONE Affirmative/Roger reply (zero spam), got {affirm_count_follow}"
    );
    assert!(
        bot_x_after_follow < 120.0,
        "bot following human at x=-180 must move toward human instead of patrolling to +1400 (x={bot_x_after_follow})"
    );

    // Wait past radio cooldown, clear messages, and send `"holdpos"` (`Hold This Position`).
    b.step(160);
    let hold_start_pos = b.run(move |_, eng| eng.ent(eng.client_edict(bot)).unwrap().origin);
    b.probe.clear_messages();
    b.run(|game, eng| {
        game.place_player(eng, 0, Vec3::new(-600.0, 0.0, 36.0));
        game.client_command(eng, 0, &["holdpos".to_string()]);
    });

    b.step(100);
    let (leader_after_hold, state_hold, hold_end_pos) = b.run(move |g, eng| {
        (
            bot_follow_leader_id(g.state(), bot),
            bot_tactical_state(g.state(), bot),
            eng.ent(eng.client_edict(bot)).unwrap().origin,
        )
    });
    let affirm_count_hold = b
        .messages()
        .iter()
        .filter(|m| {
            matches!(
                m,
                CsUserMsg::SendAudio { sender_id, audio_code, .. }
                    if *sender_id == bot + 1
                        && (audio_code.to_ascii_uppercase().contains("ROGER")
                            || audio_code.to_ascii_uppercase().contains("AFFIRM"))
            )
        })
        .count();

    assert_eq!(
        leader_after_hold, None,
        "Hold This Position must clear follow_leader_id"
    );
    assert_eq!(state_hold, Some(BotTacticalState::HoldPosition));
    assert_eq!(
        affirm_count_hold, 1,
        "Hold This Position must trigger exactly ONE Affirmative/Roger reply, got {affirm_count_hold}"
    );
    assert!(
        hold_end_pos.distance(hold_start_pos) < 72.0,
        "bot obeying Hold This Position must stay at its hold spot (start={hold_start_pos:?}, end={hold_end_pos:?})"
    );
}
