//! GAP-261: `Blocked()` parity of doors and movers with retail `mp.dll`:
//! `CBaseDoor::Blocked` 0x1006d880 (damage through the virtual `TakeDamage`, `m_flWait >= 0`
//! gate, 0.25 s throttle, same-`targetname` pieces reversed), `CFuncPlat::Blocked` 0x1008ea50
//! (1.0 `DMG_CRUSH`, reverse), `CFuncTrain::Blocked` 0x1008ecb0 (`pev->dmg`, 0.5 s throttle).

mod common;

use common::{Bench, stub_spawns};
use cs_engine::{EdictId, EngineApi, GameDll};
use cs_game::CsGame;
use cs_game::player::Team;
use glam::Vec3;

fn setup() -> Bench {
    let map = stub_spawns();
    let mut b = Bench::with_userinfo(
        cs_engine::ServerMap::stub_with_entities("test", map),
        1,
        &[],
    );
    b.idle_cmds = true;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
    });
    // Let `gpGlobals->time` pass the 0.25 s of the door throttle.
    b.step(60);
    b
}

fn spawn_box(
    game: &mut CsGame,
    eng: &mut EngineApi<'_>,
    classname: &str,
    origin: Vec3,
    size: Vec3,
    spawnflags: u32,
    keys: &[(&str, &str)],
) -> EdictId {
    let id = eng.create_entity(classname).expect("free edict");
    eng.set_origin(id, origin);
    eng.set_size(id, Vec3::ZERO, size);
    if let Some(v) = eng.ent_mut(id) {
        v.spawnflags = spawnflags;
        for (k, val) in keys {
            match *k {
                "targetname" => v.targetname = (*val).to_string(),
                "target" => v.target = (*val).to_string(),
                "health" => v.health = val.parse().unwrap(),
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

fn victim(game: &mut CsGame, eng: &mut EngineApi<'_>) -> EdictId {
    spawn_box(
        game,
        eng,
        "func_breakable",
        Vec3::new(-800.0, -800.0, 0.0),
        Vec3::splat(16.0),
        0,
        &[("health", "100"), ("material", "1")],
    )
}

#[test]
fn gap_261_door_crushes_any_entity_not_just_players() {
    let mut b = setup();
    b.run(|game, eng| {
        let door = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 300.0, 0.0),
            Vec3::splat(64.0),
            0,
            &[("dmg", "7"), ("speed", "100")],
        );
        let v = victim(game, eng);
        let before = eng.ent(v).unwrap().health;
        game.blocked(eng, door, v);
        let after = eng.ent(v).unwrap().health;
        assert!(
            (before - after - 7.0).abs() < 0.01,
            "breakable took {} (before {before}, after {after})",
            before - after
        );
    });
}

#[test]
fn gap_261_door_reverses_on_wait_not_on_no_auto_return_flag() {
    let mut b = setup();
    // SF_DOOR_NO_AUTO_RETURN (32) with a positive wait: retail still reverses; `wait -1`
    // "would never come back if blocked" so it keeps its course.
    let (door, stay, v) = b.run(|game, eng| {
        let door = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 300.0, 0.0),
            Vec3::splat(64.0),
            32,
            &[("wait", "3"), ("speed", "100")],
        );
        let stay = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(300.0, 300.0, 0.0),
            Vec3::splat(64.0),
            0,
            &[("wait", "-1"), ("speed", "100")],
        );
        game.test_use_entity(eng, door);
        game.test_use_entity(eng, stay);
        (door, stay, victim(game, eng))
    });
    b.step(3);
    b.run(move |game, eng| {
        let up = eng.ent(door).unwrap().velocity;
        assert!(up.length() > 0.0, "door opens: {up:?}");
        game.blocked(eng, door, v);
        let rev = eng.ent(door).unwrap().velocity;
        assert!(
            rev.dot(up) < 0.0,
            "blocked going-up door reverses: {up:?} -> {rev:?}"
        );

        let before = eng.ent(stay).unwrap().velocity;
        assert!(before.length() > 0.0);
        game.blocked(eng, stay, v);
        assert_eq!(eng.ent(stay).unwrap().velocity, before);
    });
}

#[test]
fn gap_261_door_reversal_is_throttled_to_quarter_second() {
    let mut b = setup();
    let (door, v) = b.run(|game, eng| {
        let door = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 300.0, 0.0),
            Vec3::splat(64.0),
            0,
            &[("speed", "100")],
        );
        game.test_use_entity(eng, door);
        (door, victim(game, eng))
    });
    b.step(3);
    b.run(move |game, eng| {
        let up = eng.ent(door).unwrap().velocity;
        game.blocked(eng, door, v);
        let first = eng.ent(door).unwrap().velocity;
        assert!(first.dot(up) < 0.0);
        // Same frame: `time - m_flBlockedTime < 0.25`, nothing happens (not a second flip).
        game.blocked(eng, door, v);
        assert_eq!(eng.ent(door).unwrap().velocity, first);
    });
}

#[test]
fn gap_261_blocked_door_reverses_same_targetname_pieces() {
    let mut b = setup();
    let (a, c, other_name, stuck, v) = b.run(|game, eng| {
        let keys = [("targetname", "twin"), ("speed", "100")];
        let a = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 300.0, 0.0),
            Vec3::splat(64.0),
            0,
            &keys,
        );
        let c = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 500.0, 0.0),
            Vec3::splat(64.0),
            0,
            &keys,
        );
        // A door of another name and a `wait -1` piece of the same name stay out of it.
        let other_name = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 700.0, 0.0),
            Vec3::splat(64.0),
            0,
            &[("targetname", "solo"), ("speed", "100")],
        );
        let stuck = spawn_box(
            game,
            eng,
            "func_door",
            Vec3::new(0.0, 900.0, 0.0),
            Vec3::splat(64.0),
            0,
            &[("targetname", "twin"), ("wait", "-1"), ("speed", "100")],
        );
        for d in [a, c, other_name, stuck] {
            game.test_use_entity(eng, d);
        }
        (a, c, other_name, stuck, victim(game, eng))
    });
    b.step(3);
    b.run(move |game, eng| {
        let a_up = eng.ent(a).unwrap().velocity;
        let c_up = eng.ent(c).unwrap().velocity;
        let o_before = eng.ent(other_name).unwrap().velocity;
        let s_before = eng.ent(stuck).unwrap().velocity;
        assert!(c_up.length() > 0.0 && a_up.length() > 0.0);
        game.blocked(eng, a, v);
        assert!(
            eng.ent(a).unwrap().velocity.dot(a_up) < 0.0,
            "blocked piece"
        );
        assert!(
            eng.ent(c).unwrap().velocity.dot(c_up) < 0.0,
            "same-name piece"
        );
        assert_eq!(eng.ent(other_name).unwrap().velocity, o_before);
        assert_eq!(eng.ent(stuck).unwrap().velocity, s_before);
    });
}

#[test]
fn gap_261_rotating_door_blocked_uses_wait_gate_and_damage() {
    let mut b = setup();
    let (door, v) = b.run(|game, eng| {
        let door = spawn_box(
            game,
            eng,
            "func_door_rotating",
            Vec3::new(0.0, 300.0, 0.0),
            Vec3::splat(64.0),
            32,
            &[("dmg", "3"), ("wait", "2"), ("distance", "90")],
        );
        game.test_use_entity(eng, door);
        (door, victim(game, eng))
    });
    b.step(3);
    b.run(move |game, eng| {
        let before = eng.ent(door).unwrap().avelocity;
        assert!(before.length() > 0.0, "rotating door opens");
        let h0 = eng.ent(v).unwrap().health;
        game.blocked(eng, door, v);
        let after = eng.ent(door).unwrap().avelocity;
        assert!(after.dot(before) < 0.0, "reversed: {before:?} -> {after:?}");
        assert!((h0 - eng.ent(v).unwrap().health - 3.0).abs() < 0.01);
    });
}

#[test]
fn gap_261_plat_and_platrot_crush_for_one_and_reverse() {
    let mut b = setup();
    let (plats, v) = b.run(|game, eng| {
        let mut plats = Vec::new();
        for (i, class) in ["func_plat", "func_platrot"].into_iter().enumerate() {
            let plat = spawn_box(
                game,
                eng,
                class,
                Vec3::new(300.0 * i as f32, 300.0, 0.0),
                Vec3::new(64.0, 64.0, 64.0),
                0,
                &[("height", "100")],
            );
            game.test_use_entity(eng, plat);
            plats.push((class, plat));
        }
        (plats, victim(game, eng))
    });
    b.step(3);
    b.run(move |game, eng| {
        for (class, plat) in plats {
            let moving = eng.ent(plat).unwrap().velocity;
            assert!(moving.z > 0.0, "{class} goes up first: {moving:?}");
            let h0 = eng.ent(v).unwrap().health;
            game.blocked(eng, plat, v);
            assert!(
                (h0 - eng.ent(v).unwrap().health - 1.0).abs() < 0.01,
                "{class} hurts the blocker by 1"
            );
            assert!(
                eng.ent(plat).unwrap().velocity.z < 0.0,
                "{class} reverses when blocked going up"
            );
        }
    });
}

#[test]
fn gap_261_train_crushes_by_dmg_default_two_throttled_half_second() {
    let mut b = setup();
    let (train, v) = b.run(|game, eng| {
        let train = spawn_box(
            game,
            eng,
            "func_train",
            Vec3::new(0.0, 300.0, 0.0),
            Vec3::splat(64.0),
            0,
            &[],
        );
        let v = victim(game, eng);
        let h0 = eng.ent(v).unwrap().health;
        game.blocked(eng, train, v);
        assert!(
            (h0 - eng.ent(v).unwrap().health - 2.0).abs() < 0.01,
            "pev->dmg defaults to 2"
        );
        // The same instant again: 0.5 s not over.
        game.blocked(eng, train, v);
        assert!(
            (h0 - eng.ent(v).unwrap().health - 2.0).abs() < 0.01,
            "throttled"
        );
        let custom = spawn_box(
            game,
            eng,
            "func_train",
            Vec3::new(300.0, 300.0, 0.0),
            Vec3::splat(64.0),
            0,
            &[("dmg", "9")],
        );
        let h1 = eng.ent(v).unwrap().health;
        game.blocked(eng, custom, v);
        assert!((h1 - eng.ent(v).unwrap().health - 9.0).abs() < 0.01);
        (train, v)
    });
    // After half a second it hurts again.
    b.step(60);
    b.run(move |game, eng| {
        let h = eng.ent(v).unwrap().health;
        game.blocked(eng, train, v);
        assert!((h - eng.ent(v).unwrap().health - 2.0).abs() < 0.01);
    });
}
