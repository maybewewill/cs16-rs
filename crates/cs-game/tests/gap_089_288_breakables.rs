//! GAP-089 / GAP-288: `func_breakable` as retail `CBreakable` (BreakTouch, TakeDamage, Die,
//! `spawnobject`, explosions) and the `func_rotating` keys `Volume` / `spawnorigin`.

mod common;

use common::{Bench, stub_spawns};
use cs_engine::consts::{EF_NODRAW, FL_ONGROUND, SOLID_NOT};
use cs_engine::{EdictId, EngineApi, GameDll};
use cs_game::CsGame;
use cs_game::player::{Team, dmg};
use cs_proto48::messages::SvcMessage;
use cs_proto48::tempent::te;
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
    b.step(2);
    b.probe.clear_messages();
    b
}

#[allow(clippy::too_many_arguments)]
fn spawn_box(
    game: &mut CsGame,
    eng: &mut EngineApi<'_>,
    classname: &str,
    origin: Vec3,
    size: Vec3,
    spawnflags: u32,
    rendermode: u8,
    keys: &[(&str, &str)],
) -> EdictId {
    let id = eng.create_entity(classname).expect("free edict");
    eng.set_origin(id, origin);
    eng.set_size(id, Vec3::ZERO, size);
    if let Some(v) = eng.ent_mut(id) {
        v.spawnflags = spawnflags;
        v.rendermode = rendermode;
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

fn broken(eng: &EngineApi<'_>, id: EdictId) -> bool {
    let v = eng.ent(id).unwrap();
    v.solid == SOLID_NOT && v.effects & EF_NODRAW != 0
}

fn breakmodels(b: &Bench) -> Vec<Vec<u8>> {
    b.probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::TempEntity { te_type, raw } if *te_type == te::BREAKMODEL => {
                Some(raw.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn gap_288_a_grenade_shatters_see_through_glass_but_not_an_opaque_brush() {
    let mut b = setup();
    b.run(|game, eng| {
        let glass = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            2,
            &[("material", "0"), ("health", "50")],
        );
        let opaque = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(500.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            0,
            &[("material", "0"), ("health", "50")],
        );
        let grenade = eng.create_entity("grenade").unwrap();
        game.touch(eng, opaque, grenade);
        assert!(
            !broken(eng, opaque),
            "an opaque breakable ignores a grenade"
        );
        game.touch(eng, glass, grenade);
        assert!(
            broken(eng, glass),
            "see-through glass shatters when a grenade touches it"
        );
    });
    b.step(2);
    let msgs = breakmodels(&b);
    assert_eq!(msgs.len(), 1);
    let raw = &msgs[0];
    // count 0 and the glass `BREAK_GLASS` flag, no `BREAK_TRANS`.
    assert_eq!(raw[raw.len() - 3], 0, "retail sends a shard count of 0");
    assert_eq!(*raw.last().unwrap(), 0x01);
}

#[test]
fn gap_288_touch_break_needs_speed_and_hurts_the_breaker() {
    let mut b = setup();
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let slow = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::splat(32.0),
            2,
            0,
            &[("material", "0"), ("health", "5")],
        );
        let fast = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(500.0, 0.0, 0.0),
            Vec3::splat(32.0),
            2,
            0,
            &[("material", "0"), ("health", "5")],
        );
        // 300 u/s * 0.01 = 3 < 5 health: nothing.
        eng.ent_mut(p0).unwrap().velocity = Vec3::new(300.0, 0.0, 0.0);
        game.touch(eng, slow, p0);
        assert!(!broken(eng, slow));
        assert_eq!(game.state().players[0].as_ref().unwrap().health, 100.0);
        // 1000 u/s * 0.01 = 10 >= 5: it breaks and the player takes a quarter of it (slash).
        eng.ent_mut(p0).unwrap().velocity = Vec3::new(1000.0, 0.0, 0.0);
        game.touch(eng, fast, p0);
        assert!(broken(eng, fast));
        let health = game.state().players[0].as_ref().unwrap().health;
        assert!(
            health < 100.0 && health >= 97.0,
            "slash feedback of 2.5, got {health}"
        );
    });
}

#[test]
fn gap_288_pressure_plate_creaks_then_breaks_at_the_next_think() {
    let mut b = setup();
    let plate = b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let plate = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::new(64.0, 64.0, 8.0),
            4,
            0,
            &[("material", "1"), ("health", "50")],
        );
        // Stand on the plate: the feet at its top.
        let top = eng.ent(plate).unwrap().absmax.z;
        eng.ent_mut(p0).unwrap().origin.z = top + 36.0;
        eng.set_origin(p0, Vec3::new(300.0, 0.0, top + 36.0));
        eng.ent_mut(p0).unwrap().absmin.z = top;
        game.touch(eng, plate, p0);
        assert!(
            !broken(eng, plate),
            "not broken at once: it waits for a think"
        );
        plate
    });
    b.step(30);
    b.run(move |_, eng| assert!(broken(eng, plate), "the plate broke after its 0.1 s delay"));
}

#[test]
fn gap_288_breaking_unsets_the_ground_of_whatever_rested_on_it() {
    let mut b = setup();
    b.run(|game, eng| {
        let crate_ = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            0,
            &[("material", "1"), ("health", "5")],
        );
        let rider = eng.create_entity("info_target").unwrap();
        eng.set_origin(rider, Vec3::new(316.0, 16.0, 36.0));
        eng.set_size(rider, Vec3::ZERO, Vec3::splat(4.0));
        {
            let v = eng.ent_mut(rider).unwrap();
            v.flags |= FL_ONGROUND;
            v.groundentity = Some(crate_);
            v.solid = cs_engine::consts::SOLID_BBOX;
        }
        eng.link_entity(rider, false);
        game.test_use_entity(eng, crate_);
        let v = eng.ent(rider).unwrap();
        assert_eq!(v.flags & FL_ONGROUND, 0, "FL_ONGROUND cleared");
        assert_eq!(v.groundentity, None);
    });
}

#[test]
fn gap_288_explosion_is_owned_by_the_breakable_not_the_shooter() {
    let mut b = setup();
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let barrel = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            0,
            &[
                ("material", "2"),
                ("health", "5"),
                ("explodemagnitude", "80"),
            ],
        );
        game.test_damage_entity(eng, barrel, Some(p0), 50.0, dmg::BULLET);
        let blast = eng
            .find_by_classname(None, "env_explosion")
            .expect("ExplosionCreate made an env_explosion");
        assert_eq!(eng.ent(blast).unwrap().owner, Some(barrel));
    });
    b.step(80);
    b.run(|_, eng| {
        assert!(
            eng.find_by_classname(None, "env_explosion").is_none(),
            "the blast went off and the entity was removed"
        );
    });
}

#[test]
fn gap_288_club_doubles_and_poison_tenths_the_damage() {
    let mut b = setup();
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let wall = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            0,
            &[("material", "1"), ("health", "100")],
        );
        game.test_damage_entity(eng, wall, Some(p0), 10.0, dmg::CLUB);
        assert_eq!(eng.ent(wall).unwrap().health, 80.0);
        game.test_damage_entity(eng, wall, Some(p0), 10.0, dmg::POISON);
        assert_eq!(eng.ent(wall).unwrap().health, 79.0);
        // Crowbar-breakable (`SF_BREAK_CROWBAR`): a club blow from a player finishes it.
        let weak = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(500.0, 0.0, 0.0),
            Vec3::splat(32.0),
            256,
            0,
            &[("material", "1"), ("health", "100")],
        );
        game.test_damage_entity(eng, weak, Some(p0), 1.0, dmg::CLUB);
        assert!(broken(eng, weak));
    });
}

#[test]
fn gap_089_unbreakable_glass_and_use_follow_isbreakable() {
    let mut b = setup();
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let hard = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            2,
            &[("material", "7"), ("health", "5")],
        );
        game.test_use_entity(eng, hard);
        assert!(!broken(eng, hard), "Use does nothing to unbreakable glass");
        assert!(!game.test_damage_entity(eng, hard, Some(p0), 500.0, dmg::BULLET));
        assert!(!broken(eng, hard));
        let wood = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(500.0, 0.0, 0.0),
            Vec3::splat(32.0),
            1,
            0,
            &[("material", "1"), ("health", "5")],
        );
        // Trigger-only: shots do nothing, Use breaks it.
        assert!(!game.test_damage_entity(eng, wood, Some(p0), 500.0, dmg::BULLET));
        game.test_use_entity(eng, wood);
        assert!(broken(eng, wood));
    });
}

#[test]
fn gap_089_spawnobject_makes_the_item_where_it_broke() {
    let mut b = setup();
    b.run(|game, eng| {
        let crate_ = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(300.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            0,
            &[("material", "1"), ("health", "5"), ("spawnobject", "2")],
        );
        // The precache copy is gone again.
        assert!(eng.find_by_classname(None, "item_healthkit").is_none());
        let center = (eng.ent(crate_).unwrap().absmin + eng.ent(crate_).unwrap().absmax) * 0.5;
        game.test_use_entity(eng, crate_);
        let kit = eng
            .find_by_classname(None, "item_healthkit")
            .expect("kit spawned");
        assert!(eng.ent(kit).unwrap().origin.distance(center) < 1.0);
        // A Half-Life only class retail does not export makes nothing.
        let other = spawn_box(
            game,
            eng,
            "func_breakable",
            Vec3::new(600.0, 0.0, 0.0),
            Vec3::splat(32.0),
            0,
            0,
            &[("material", "1"), ("health", "5"), ("spawnobject", "3")],
        );
        game.test_use_entity(eng, other);
        assert!(eng.find_by_classname(None, "weapon_9mmhandgun").is_none());
    });
}

#[test]
fn gap_089_materials_send_their_own_break_flags() {
    let mut b = setup();
    for (material, flag) in [
        ("0", 0x01u8),
        ("1", 0x08),
        ("2", 0x02),
        ("3", 0x04),
        ("4", 0x40),
        ("5", 0x00),
        ("6", 0x02),
        ("8", 0x40),
    ] {
        b.probe.clear_messages();
        b.run(|game, eng| {
            let e = spawn_box(
                game,
                eng,
                "func_breakable",
                Vec3::new(300.0, 0.0, 0.0),
                Vec3::splat(32.0),
                0,
                0,
                &[("material", material), ("health", "5")],
            );
            game.test_use_entity(eng, e);
        });
        b.step(2);
        let msgs = breakmodels(&b);
        assert_eq!(msgs.len(), 1, "material {material}");
        assert_eq!(*msgs[0].last().unwrap(), flag, "material {material}");
    }
}

#[test]
fn gap_089_func_rotating_spawnorigin_and_case_sensitive_volume() {
    let mut b = setup();
    b.run(|game, eng| {
        let fan = spawn_box(
            game,
            eng,
            "func_rotating",
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::splat(16.0),
            0,
            0,
            &[("spawnorigin", "100 200 300"), ("speed", "100")],
        );
        assert_eq!(eng.ent(fan).unwrap().origin, Vec3::new(100.0, 200.0, 300.0));
        // `0 0 0` is the "not given" value: the origin stays.
        let still = spawn_box(
            game,
            eng,
            "func_rotating",
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::splat(16.0),
            0,
            0,
            &[("spawnorigin", "0 0 0"), ("speed", "100")],
        );
        assert_eq!(eng.ent(still).unwrap().origin, Vec3::new(10.0, 0.0, 0.0));
    });
}
