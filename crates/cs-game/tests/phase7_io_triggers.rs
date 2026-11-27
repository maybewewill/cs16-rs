//! Step 1 Phase 7 integration tests: entity I/O (`multi_manager`, `multisource`, `master`,
//! `env_global`), `game_*` rule entities, `player_weaponstrip`, all `trigger_*` + `info_*` +
//! `infodecal`, active `trigger_camera`, and `votemap`/`vote`.

mod common;

use common::{Bench, command, entity, stub_spawns};
use cs_engine::GameDll;
use cs_game::entity::UseType;
use cs_game::player::Team;
use cs_game::targets::fire_targets;
use cs_game::weapons::{WeaponId, new_weapon};
use cs_proto48::messages::SvcMessage;
use glam::Vec3;

fn setup_bench(extra_entities: Vec<cs_assets::bsp::Entity>, slots: u8) -> Bench {
    let mut map = stub_spawns();
    map.extend(extra_entities);
    let mut b = Bench::with_userinfo(
        cs_engine::ServerMap::stub_with_entities("test", map),
        slots,
        &[],
    );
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
            assert!(game.spawn_player(eng, s, team, 0));
        }
    });
    b.step(2);
    b.probe.clear_messages();
    b
}

#[test]
fn multi_manager_fires_timed_targets() {
    let ents = vec![
        entity(&[
            ("classname", "multi_manager"),
            ("targetname", "mm_seq"),
            ("t_first", "0.02"),
            ("t_first#1", "0.05"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "t_first"),
            ("caps", "8"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        game.state_mut().dispatch_log.clear();
        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "mm_seq",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
    });
    b.step(20);
    b.run(|game, _| {
        assert!(
            game.state().dispatch_log.len() >= 2,
            "expected multi_manager delayed dispatches, got {:?}",
            game.state().dispatch_log
        );
    });
}

#[test]
fn multisource_and_env_global_gate_and_reset_on_restart() {
    let ents = vec![
        entity(&[
            ("classname", "env_global"),
            ("targetname", "t_global"),
            ("globalstate", "power_on"),
            ("triggermode", "1"),
        ]),
        entity(&[
            ("classname", "multisource"),
            ("targetname", "ms_gate"),
            ("globalstate", "power_on"),
            ("target", "t_after_gate"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "t_after_gate"),
            ("caps", "8"),
        ]),
        entity(&[
            ("classname", "trigger_once"),
            ("targetname", "once_trig"),
            ("master", "ms_gate"),
            ("target", "t_after_gate"),
            ("origin", "50 0 0"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        let id = eng.find_by_classname(None, "trigger_once").unwrap();
        eng.set_size(id, Vec3::splat(-32.0), Vec3::splat(32.0));
        let org = eng.ent(id).unwrap().origin;
        eng.set_origin(id, org);
        game.state_mut().dispatch_log.clear();

        let p0 = eng.client_edict(0);
        game.touch(eng, id, p0);
        assert!(
            game.state().dispatch_log.is_empty(),
            "master blocks trigger_once initially"
        );

        fire_targets(
            game.state_mut(),
            eng,
            "t_global",
            Some(p0),
            Some(p0),
            UseType::On,
            0.0,
        );
        fire_targets(
            game.state_mut(),
            eng,
            "ms_gate",
            Some(p0),
            Some(p0),
            UseType::On,
            0.0,
        );
        let after_gate = game.state().dispatch_log.len();
        game.touch(eng, id, p0);
        assert_eq!(game.state().dispatch_log.len(), after_gate + 1);

        // Restart resets trigger_once; the retail multisource has an empty `Restart`, so with the
        // global state still on its master stays triggered and the trigger fires once more.
        game.restart_round_now(eng);
        let p0 = eng.client_edict(0);
        let before_restart_touch = game.state().dispatch_log.len();
        game.touch(eng, id, p0);
        assert_eq!(
            game.state().dispatch_log.len(),
            before_restart_touch + 1,
            "trigger_once re-armed by the restart, master unchanged"
        );
    });
}

fn uses_of(game: &cs_game::CsGame, target: cs_engine::EdictId) -> usize {
    game.state()
        .dispatch_log
        .iter()
        .filter(|e| matches!(e, cs_game::entity::DispatchEvent::Use { id, .. } if *id == target))
        .count()
}

fn find_named(eng: &cs_engine::EngineApi<'_>, name: &str) -> cs_engine::EdictId {
    cs_game::targets::find_by_targetname(eng, None, name).expect(name)
}

fn multisource_triggered(game: &cs_game::CsGame, eng: &cs_engine::EngineApi<'_>) -> bool {
    let ms = eng.find_by_classname(None, "multisource").unwrap();
    eng.private::<Box<dyn cs_game::entity::GameEntity>>(ms)
        .unwrap()
        .is_triggered(game.state(), eng, ms, None)
}

#[test]
fn gap_085_multisource_registers_its_inputs_and_waits_for_all() {
    // Retail `CMultiSource`: 0.1 s after spawn `Register` collects the entities that target it;
    // each `Use` toggles the caller's input and the targets fire only once all are on. Before the
    // fix the first input alone fired it (expected mask 1 from lazy registration).
    let ents = vec![
        entity(&[
            ("classname", "multisource"),
            ("targetname", "ms2"),
            ("target", "dest"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "dest"),
            ("caps", "8"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "s1"),
            ("target", "ms2"),
            ("fires", "1"),
            ("caps", "8"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "s2"),
            ("target", "ms2"),
            ("fires", "1"),
            ("caps", "8"),
        ]),
    ];
    let mut b = setup_bench(ents, 1);
    b.step(30);
    b.run(|game, eng| {
        let dest = find_named(eng, "dest");
        let p0 = eng.client_edict(0);
        game.state_mut().dispatch_log.clear();
        // Input 1 alone: not triggered, nothing fires.
        fire_targets(
            game.state_mut(),
            eng,
            "s1",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(
            uses_of(game, dest),
            0,
            "first of two inputs must not fire the targets"
        );
        assert!(!multisource_triggered(game, eng));
        // Input 2: both on, the targets fire.
        fire_targets(
            game.state_mut(),
            eng,
            "s2",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(uses_of(game, dest), 1);
        assert!(multisource_triggered(game, eng));
        // Input 1 toggles off again: the gate is closed.
        fire_targets(
            game.state_mut(),
            eng,
            "s1",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert!(!multisource_triggered(game, eng));
    });
}

#[test]
fn gap_085_multisource_is_not_triggered_before_the_register_think() {
    let ents = vec![entity(&[
        ("classname", "multisource"),
        ("targetname", "ms3"),
    ])];
    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        let ms = eng.find_by_classname(None, "multisource").unwrap();
        // A fresh spawn has not registered (`SF_MULTI_INIT`): not triggered.
        let mut fresh = cs_game::entity::create_entity("multisource").unwrap();
        fresh.spawn(eng, ms, &[]);
        assert!(!fresh.is_triggered(game.state(), eng, ms, None));
    });
    b.step(30);
    b.run(|game, eng| {
        assert!(
            multisource_triggered(game, eng),
            "no inputs, no global state"
        );
    });
}

#[test]
fn gap_085_multi_manager_thread_flag_clones_per_use() {
    // `SF_MULTIMAN_THREAD` (1): every use runs its own timeline on a clone, so two uses fire the
    // target twice; without it a second use while the first runs is ignored (`SetUse(NULL)`).
    let build = |flags: &str| {
        vec![
            entity(&[
                ("classname", "multi_manager"),
                ("targetname", "mm"),
                ("spawnflags", flags),
                ("dest", "0.3"),
            ]),
            entity(&[
                ("classname", "test_target"),
                ("targetname", "dest"),
                ("caps", "8"),
            ]),
        ]
    };
    for (flags, expected) in [("0", 1_usize), ("1", 2_usize)] {
        let mut b = setup_bench(build(flags), 1);
        b.step(10);
        b.run(|game, eng| {
            game.state_mut().dispatch_log.clear();
            let p0 = eng.client_edict(0);
            fire_targets(
                game.state_mut(),
                eng,
                "mm",
                Some(p0),
                Some(p0),
                UseType::Toggle,
                0.0,
            );
        });
        b.step(5);
        b.run(|game, eng| {
            let p0 = eng.client_edict(0);
            fire_targets(
                game.state_mut(),
                eng,
                "mm",
                Some(p0),
                Some(p0),
                UseType::Toggle,
                0.0,
            );
        });
        b.step(80);
        b.run(move |game, eng| {
            let dest = find_named(eng, "dest");
            assert_eq!(uses_of(game, dest), expected, "spawnflags {flags}");
        });
        // Clones are gone once their timeline ran out.
        b.step(10);
        b.run(move |_, eng| {
            let mut count = 0;
            let mut after = None;
            while let Some(m) = eng.find_by_classname(after, "multi_manager") {
                after = Some(m);
                count += 1;
            }
            assert_eq!(count, 1, "clones removed after their run (flags {flags})");
        });
    }
}

#[test]
fn trigger_counter_relay_changetarget_and_auto() {
    let ents = vec![
        entity(&[
            ("classname", "test_target"),
            ("targetname", "t_first"),
            ("caps", "8"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "t_after_gate"),
            ("caps", "8"),
        ]),
        entity(&[
            ("classname", "env_global"),
            ("targetname", "t_global"),
            ("globalstate", "power_on"),
            ("triggermode", "1"),
        ]),
        entity(&[
            ("classname", "trigger_counter"),
            ("targetname", "tc_count"),
            ("count", "2"),
            ("target", "t_after_gate"),
            ("spawnflags", "1"),
        ]),
        entity(&[
            ("classname", "trigger_relay"),
            ("targetname", "tr_relay"),
            ("triggerstate", "1"),
            ("target", "t_first"),
            ("spawnflags", "1"),
        ]),
        entity(&[
            ("classname", "trigger_changetarget"),
            ("targetname", "tr_change"),
            ("target", "tr_relay"),
            ("m_iszNewTarget", "t_after_gate"),
        ]),
        entity(&[
            ("classname", "trigger_auto"),
            ("globalstate", "power_on"),
            ("target", "t_after_gate"),
            ("spawnflags", "1"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        game.state_mut().dispatch_log.clear();
        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "t_global",
            Some(p0),
            Some(p0),
            UseType::On,
            0.0,
        );
    });
    b.step(10);
    b.run(|game, eng| {
        assert!(
            !game.state().dispatch_log.is_empty(),
            "trigger_auto fires once global state activates"
        );

        let p0 = eng.client_edict(0);
        let cnt_before = game.state().dispatch_log.len();
        fire_targets(
            game.state_mut(),
            eng,
            "tc_count",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), cnt_before);
        fire_targets(
            game.state_mut(),
            eng,
            "tc_count",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), cnt_before + 1);

        fire_targets(
            game.state_mut(),
            eng,
            "tr_change",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        fire_targets(
            game.state_mut(),
            eng,
            "tr_relay",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), cnt_before + 2);
    });
}

#[test]
fn trigger_once_and_trigger_multiple_retrigger() {
    let ents = vec![
        entity(&[
            ("classname", "test_target"),
            ("targetname", "t_hit"),
            ("caps", "8"),
        ]),
        entity(&[
            ("classname", "trigger_once"),
            ("targetname", "once_trig"),
            ("target", "t_hit"),
            ("origin", "50 0 0"),
        ]),
        entity(&[
            ("classname", "trigger_multiple"),
            ("targetname", "mult_trig"),
            ("wait", "0.1"),
            ("target", "t_hit"),
            ("origin", "75 0 0"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        for cls in ["trigger_once", "trigger_multiple"] {
            let id = eng.find_by_classname(None, cls).unwrap();
            eng.set_size(id, Vec3::splat(-32.0), Vec3::splat(32.0));
            let org = eng.ent(id).unwrap().origin;
            eng.set_origin(id, org);
        }
        game.state_mut().dispatch_log.clear();

        let p0 = eng.client_edict(0);
        let once = eng.find_by_classname(None, "trigger_once").unwrap();
        game.touch(eng, once, p0);
        assert_eq!(game.state().dispatch_log.len(), 1);
        game.touch(eng, once, p0);
        assert_eq!(
            game.state().dispatch_log.len(),
            1,
            "trigger_once disables after first fire"
        );

        let mult = eng.find_by_classname(None, "trigger_multiple").unwrap();
        game.touch(eng, mult, p0);
        assert_eq!(game.state().dispatch_log.len(), 2);
        game.touch(eng, mult, p0);
        assert_eq!(
            game.state().dispatch_log.len(),
            2,
            "trigger_multiple respects wait cooldown"
        );
    });
    b.step(15);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let mult = eng.find_by_classname(None, "trigger_multiple").unwrap();
        let before = game.state().dispatch_log.len();
        game.touch(eng, mult, p0);
        assert_eq!(
            game.state().dispatch_log.len(),
            before + 1,
            "trigger_multiple re-arms after wait"
        );
    });
}

#[test]
fn trigger_teleport_and_info_destinations() {
    let ents = vec![
        entity(&[
            ("classname", "info_teleport_destination"),
            ("targetname", "tp_dest"),
            ("origin", "400 200 64"),
            ("angles", "0 90 0"),
        ]),
        entity(&[("classname", "info_intermission"), ("origin", "0 0 128")]),
        entity(&[("classname", "info_null"), ("targetname", "removed_null")]),
        entity(&[
            ("classname", "infodecal"),
            ("origin", "0 0 0"),
            ("texture", "{shot1"),
        ]),
        entity(&[
            ("classname", "trigger_teleport"),
            ("targetname", "tp_trig"),
            ("target", "tp_dest"),
            ("origin", "100 0 0"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        assert!(
            eng.find_by_classname(None, "info_null").is_none(),
            "info_null removes itself on spawn"
        );
        assert!(eng.find_by_classname(None, "info_intermission").is_some());
        let tp = eng.find_by_classname(None, "trigger_teleport").unwrap();
        eng.set_size(tp, Vec3::splat(-32.0), Vec3::splat(32.0));
        eng.set_origin(tp, Vec3::new(100.0, 0.0, 0.0));

        let p0 = eng.client_edict(0);
        game.touch(eng, tp, p0);
        // Retail `TeleportTouch`: a player's feet (origin.z - mins.z, 36 standing) go to the
        // destination, plus 1.
        assert!((eng.ent(p0).unwrap().origin - Vec3::new(400.0, 200.0, 101.0)).length() < 0.01);
    });
}

fn teleport_bench(trigger_flags: Option<&str>) -> Bench {
    let mut trig = vec![
        ("classname", "trigger_teleport"),
        ("targetname", "tp_trig"),
        ("target", "tp_dest"),
        ("origin", "100 0 0"),
    ];
    if let Some(f) = trigger_flags {
        trig.push(("spawnflags", f));
    }
    setup_bench(
        vec![
            entity(&[
                ("classname", "info_teleport_destination"),
                ("targetname", "tp_dest"),
                ("origin", "400 200 64"),
                ("angles", "10 90 0"),
            ]),
            entity(&trig),
        ],
        1,
    )
}

#[test]
fn gap_258_teleport_puts_feet_on_destination_and_clears_onground() {
    use cs_engine::consts::FL_ONGROUND;
    let mut b = teleport_bench(None);
    b.run(|game, eng| {
        let tp = eng.find_by_classname(None, "trigger_teleport").unwrap();
        eng.set_size(tp, Vec3::splat(-32.0), Vec3::splat(32.0));
        eng.set_origin(tp, Vec3::new(100.0, 0.0, 0.0));
        let p0 = eng.client_edict(0);

        // Standing: mins.z = -36 -> origin.z = 64 + 36 + 1.
        eng.ent_mut(p0).unwrap().flags |= FL_ONGROUND;
        eng.ent_mut(p0).unwrap().mins.z = -36.0;
        game.touch(eng, tp, p0);
        let v = eng.ent(p0).unwrap();
        assert_eq!(v.origin.z, 101.0);
        assert_eq!(v.flags & FL_ONGROUND, 0, "FL_ONGROUND must be cleared");
        assert_eq!(v.angles, Vec3::new(10.0, 90.0, 0.0));
        assert_eq!(v.v_angle, Vec3::new(10.0, 90.0, 0.0));
        assert_eq!(v.fixangle, 1);

        // Ducking: mins.z = -18 -> origin.z = 64 + 18 + 1.
        eng.ent_mut(p0).unwrap().mins.z = -18.0;
        eng.set_origin(p0, Vec3::new(100.0, 0.0, 0.0));
        game.touch(eng, tp, p0);
        assert_eq!(eng.ent(p0).unwrap().origin.z, 83.0);
    });
}

#[test]
fn gap_258_teleport_filters_toucher_like_retail() {
    use cs_engine::consts::{FL_CLIENT, FL_MONSTER};
    // The trigger's own flag NOCLIENTS (2) refuses a player; a plain entity (no FL_CLIENT /
    // FL_MONSTER) is never teleported; a monster needs ALLOWMONSTERS (1).
    let mut b = teleport_bench(Some("2"));
    b.run(|game, eng| {
        let tp = eng.find_by_classname(None, "trigger_teleport").unwrap();
        eng.set_size(tp, Vec3::splat(-32.0), Vec3::splat(32.0));
        eng.set_origin(tp, Vec3::new(100.0, 0.0, 0.0));
        let p0 = eng.client_edict(0);
        eng.set_origin(p0, Vec3::new(100.0, 0.0, 0.0));
        game.touch(eng, tp, p0);
        assert_eq!(
            eng.ent(p0).unwrap().origin,
            Vec3::new(100.0, 0.0, 0.0),
            "NOCLIENTS"
        );
    });
    let mut b = teleport_bench(None);
    b.run(|game, eng| {
        let tp = eng.find_by_classname(None, "trigger_teleport").unwrap();
        eng.set_size(tp, Vec3::splat(-32.0), Vec3::splat(32.0));
        eng.set_origin(tp, Vec3::new(100.0, 0.0, 0.0));
        let p0 = eng.client_edict(0);
        // Strip FL_CLIENT: a toucher that is neither client nor monster is ignored.
        let flags = eng.ent(p0).unwrap().flags;
        eng.ent_mut(p0).unwrap().flags = flags & !(FL_CLIENT | FL_MONSTER);
        eng.set_origin(p0, Vec3::new(100.0, 0.0, 0.0));
        game.touch(eng, tp, p0);
        assert_eq!(
            eng.ent(p0).unwrap().origin,
            Vec3::new(100.0, 0.0, 0.0),
            "class filter"
        );
    });
}

#[test]
fn trigger_hurt_push_gravity_and_cdaudio() {
    let ents = vec![
        entity(&[
            ("classname", "trigger_hurt"),
            ("targetname", "hurt_trig"),
            ("dmg", "40"),
            ("origin", "200 0 0"),
        ]),
        entity(&[
            ("classname", "trigger_push"),
            ("targetname", "push_trig"),
            ("angles", "0 0 0"),
            ("speed", "300"),
            ("origin", "300 0 0"),
        ]),
        entity(&[
            ("classname", "trigger_gravity"),
            ("targetname", "grav_trig"),
            ("gravity", "0.25"),
            ("origin", "350 0 0"),
        ]),
        entity(&[
            ("classname", "trigger_cdaudio"),
            ("health", "7"),
            ("origin", "90 0 0"),
        ]),
        entity(&[
            ("classname", "target_cdaudio"),
            ("targetname", "cd_target"),
            ("health", "9"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        for cls in [
            "trigger_hurt",
            "trigger_push",
            "trigger_gravity",
            "trigger_cdaudio",
        ] {
            let id = eng.find_by_classname(None, cls).unwrap();
            eng.set_size(id, Vec3::splat(-32.0), Vec3::splat(32.0));
            let org = eng.ent(id).unwrap().origin;
            eng.set_origin(id, org);
        }
        let p0 = eng.client_edict(0);

        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        let hp_before = game.state().players[0].as_ref().unwrap().health;
        game.touch(eng, hurt, p0);
        assert_eq!(
            game.state().players[0].as_ref().unwrap().health,
            hp_before - 20.0
        );

        let push = eng.find_by_classname(None, "trigger_push").unwrap();
        game.touch(eng, push, p0);
        assert!(eng.ent(p0).unwrap().basevelocity.x >= 299.0);

        let grav = eng.find_by_classname(None, "trigger_gravity").unwrap();
        game.touch(eng, grav, p0);
        assert_eq!(eng.ent(p0).unwrap().gravity, 0.25);

        let cd_trig = eng.find_by_classname(None, "trigger_cdaudio").unwrap();
        game.touch(eng, cd_trig, p0);
        fire_targets(
            game.state_mut(),
            eng,
            "cd_target",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
    });
}

#[test]
fn game_counter_and_game_counter_set() {
    let ents = vec![
        entity(&[
            ("classname", "game_counter"),
            ("targetname", "gc_one"),
            ("frags", "3"),
            ("target", "t_gc_done"),
        ]),
        entity(&[
            ("classname", "game_counter_set"),
            ("targetname", "gc_set"),
            ("frags", "2"),
            ("target", "gc_one"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "t_gc_done"),
            ("caps", "8"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "gc_set",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        let before = game.state().dispatch_log.len();
        fire_targets(
            game.state_mut(),
            eng,
            "gc_one",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), before + 1);
    });
}

#[test]
fn game_player_hurt_score_team_and_weaponstrip() {
    let ents = vec![
        entity(&[
            ("classname", "game_player_hurt"),
            ("targetname", "gp_hurt"),
            ("dmg", "25"),
        ]),
        entity(&[
            ("classname", "game_score"),
            ("targetname", "gp_score"),
            ("points", "5"),
        ]),
        entity(&[
            ("classname", "game_player_team"),
            ("targetname", "gp_team"),
            ("target", "TERRORIST"),
        ]),
        entity(&[
            ("classname", "player_weaponstrip"),
            ("targetname", "p_strip"),
        ]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);

        let hp = game.state().players[0].as_ref().unwrap().health;
        fire_targets(
            game.state_mut(),
            eng,
            "gp_hurt",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().players[0].as_ref().unwrap().health, hp - 25.0);

        let frags_before = game.state().players[0].as_ref().unwrap().frags;
        fire_targets(
            game.state_mut(),
            eng,
            "gp_score",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(
            game.state().players[0].as_ref().unwrap().frags,
            frags_before + 5
        );

        fire_targets(
            game.state_mut(),
            eng,
            "gp_team",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(
            game.state().players[0].as_ref().unwrap().team,
            Team::Terrorist
        );

        assert!(game.give_weapon(eng, 0, new_weapon(WeaponId::Ak47).unwrap(), 30, 90));
        assert!(!game.carried_weapons(0).is_empty());
        fire_targets(
            game.state_mut(),
            eng,
            "p_strip",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert!(game.carried_weapons(0).is_empty());
    });
}

#[test]
fn game_team_master_set_and_zone_player() {
    let ents = vec![
        entity(&[
            ("classname", "test_target"),
            ("targetname", "t_gc_done"),
            ("caps", "8"),
        ]),
        entity(&[
            ("classname", "game_team_master"),
            ("targetname", "tm_ct"),
            ("teamindex", "2"),
            ("triggerstate", "1"),
            ("target", "t_gc_done"),
        ]),
        entity(&[
            ("classname", "game_team_set"),
            ("targetname", "tm_set"),
            ("target", "tm_ct"),
        ]),
        entity(&[
            ("classname", "game_zone_player"),
            ("targetname", "gzp_zone"),
            ("origin", "0 0 0"),
            ("intarget", "t_gc_done"),
        ]),
    ];

    let mut b = setup_bench(ents, 2);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let p1 = eng.client_edict(1);

        let z = eng.find_by_classname(None, "game_zone_player").unwrap();
        let p0_org = eng.ent(p0).unwrap().origin;
        eng.set_size(z, Vec3::splat(-64.0), Vec3::splat(64.0));
        eng.set_origin(z, p0_org);
        eng.set_origin(p1, p0_org + Vec3::new(1000.0, 0.0, 0.0));

        let tm_before = game.state().dispatch_log.len();
        fire_targets(
            game.state_mut(),
            eng,
            "tm_ct",
            Some(p1),
            Some(p1),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), tm_before);
        fire_targets(
            game.state_mut(),
            eng,
            "tm_ct",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), tm_before + 1);
        fire_targets(
            game.state_mut(),
            eng,
            "tm_set",
            Some(p1),
            Some(p1),
            UseType::Toggle,
            0.0,
        );
        fire_targets(
            game.state_mut(),
            eng,
            "tm_ct",
            Some(p1),
            Some(p1),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), tm_before + 2);

        fire_targets(
            game.state_mut(),
            eng,
            "gzp_zone",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(game.state().dispatch_log.len(), tm_before + 3);
    });
}

#[test]
fn game_text_trigger_camera_and_game_end() {
    let ents = vec![
        entity(&[
            ("classname", "game_text"),
            ("targetname", "gt_msg"),
            ("message", "Welcome to sector 7"),
            ("spawnflags", "1"),
        ]),
        entity(&[
            ("classname", "info_target"),
            ("targetname", "cam_target"),
            ("origin", "200 0 0"),
        ]),
        entity(&[
            ("classname", "path_corner"),
            ("targetname", "cam_p1"),
            ("origin", "100 0 50"),
        ]),
        entity(&[
            ("classname", "trigger_camera"),
            ("targetname", "cam_main"),
            ("origin", "0 0 50"),
            ("target", "cam_target"),
            ("moveto", "cam_p1"),
            ("wait", "0.2"),
        ]),
        entity(&[("classname", "game_end"), ("targetname", "ge_finish")]),
    ];

    let mut b = setup_bench(ents, 1);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "gt_msg",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        fire_targets(
            game.state_mut(),
            eng,
            "cam_main",
            Some(p0),
            Some(p0),
            UseType::On,
            0.0,
        );
    });
    b.step(25);
    assert!(
        b.probe
            .messages()
            .iter()
            .any(|m| matches!(m, SvcMessage::TempEntity { te_type: 29, .. })),
        "expected TE_TEXTMESSAGE from game_text"
    );
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "ge_finish",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert!(game.state().rules.game_over());
    });
}

#[test]
fn votemap_and_vote_commands_tally_votes_and_trigger_actions() {
    let mut b = setup_bench(vec![], 4);
    b.run(|game, eng| {
        game.state_mut()
            .map_cycle
            .test_set_maps(&["de_dust2", "cs_office", "de_inferno"]);
        eng.set_cvar("mp_mapvoteratio", "0.5");
        eng.set_cvar("mp_kickpercent", "0.5");
    });

    // Two CTs (slots 0 and 2): 1 vote on 4 players (< 50%), 2nd vote hits 2/4 = 50% -> change_level.
    command(&mut b, 0, "votemap 2");
    assert!(b.server.take_pending_change_level().is_none());
    command(&mut b, 2, "votemap cs_office");
    assert_eq!(
        b.server.take_pending_change_level().as_deref(),
        Some("cs_office")
    );

    // Kick vote among CTs (slots 0 and 2): slot 2 votes to kick slot 0 (`vote 1`, 1/2 = 50% -> kicked).
    command(&mut b, 2, "vote 1");
    b.step(2);
    let slot0_present = b.run(|game, _| game.state().players[0].is_some());
    assert!(
        !slot0_present,
        "slot 0 should be kicked after 50% team vote"
    );
    assert!(matches!(
        b.probe.state(),
        cs_probe::ProbeState::Disconnected(_)
    ));
}
