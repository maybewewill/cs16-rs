//! GAP-089: `func_pendulum` as retail `CPendulum` (mp.dll 0x1005a1d0 Spawn, 0x1005a6e0 Swing,
//! 0x10059690 PendulumUse, 0x1005a690 Stop, 0x1005a8b0 Touch): a constant-acceleration swing
//! over `distance` about the centre `start + distance / 2`, angular speed capped at `speed`,
//! `damp`ing stops it at the centre, the axis comes from spawn flags 64 (Z) / 128 (X).

mod common;

use common::{Bench, stub_spawns};
use cs_engine::{EdictId, EngineApi, GameDll};
use cs_game::CsGame;
use cs_game::player::Team;
use glam::Vec3;

const START_ON: u32 = 1;
const AUTO_RETURN: u32 = 16;
const Z_AXIS: u32 = 64;
const X_AXIS: u32 = 128;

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
    b
}

fn spawn_pendulum(
    game: &mut CsGame,
    eng: &mut EngineApi<'_>,
    spawnflags: u32,
    speed: f32,
    dmg: f32,
    keys: &[(&str, &str)],
) -> EdictId {
    let id = eng.create_entity("func_pendulum").expect("free edict");
    eng.set_origin(id, Vec3::new(400.0, 0.0, 100.0));
    eng.set_size(id, Vec3::ZERO, Vec3::splat(32.0));
    {
        let v = eng.ent_mut(id).unwrap();
        v.spawnflags = spawnflags;
        v.speed = speed;
        v.dmg = dmg;
    }
    let kv: Vec<(String, String)> = keys
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    assert!(game.spawn_entity(eng, id, "func_pendulum", &kv));
    id
}

#[test]
fn gap_089_pendulum_axis_comes_from_spawn_flags_and_speed_is_taken_at_spawn() {
    let mut b = setup();
    b.run(|game, eng| {
        let y = spawn_pendulum(game, eng, 0, 0.0, 0.0, &[("distance", "90")]);
        let z = spawn_pendulum(game, eng, Z_AXIS, 50.0, 0.0, &[("distance", "90")]);
        let x = spawn_pendulum(game, eng, X_AXIS, 50.0, 0.0, &[("distance", "90")]);
        assert_eq!(eng.ent(y).unwrap().movedir, Vec3::Y);
        assert_eq!(eng.ent(z).unwrap().movedir, Vec3::Z);
        assert_eq!(eng.ent(x).unwrap().movedir, Vec3::X);
        // `pev->speed` is `m_maxSpeed` now; the brush itself starts at rest.
        for e in [y, z, x] {
            assert_eq!(eng.ent(e).unwrap().speed, 0.0);
            assert_eq!(
                eng.ent(e).unwrap().movetype,
                cs_engine::consts::MOVETYPE_PUSH
            );
        }
    });
}

#[test]
fn gap_089_pendulum_swings_over_distance_with_constant_acceleration() {
    let mut b = setup();
    let id = b.run(|game, eng| {
        let id = spawn_pendulum(game, eng, 0, 100.0, 0.0, &[("distance", "90")]);
        game.test_use_entity(eng, id);
        id
    });
    // accel = speed^2 / (2 |distance|) = 55.6 deg/s^2; the brush starts at angle 0 and the
    // centre is at 45, so it sweeps 0..90 with a peak speed of sqrt(2 * accel * 45) = 70.7.
    let mut min = f32::MAX;
    let mut max = f32::MIN;
    let mut peak = 0.0_f32;
    let mut first_speed = None;
    for _ in 0..700 {
        b.step(1);
        let (angle, avel) = b.run(move |_, eng| {
            let v = eng.ent(id).unwrap();
            (v.angles.y, v.avelocity)
        });
        assert_eq!(avel.x, 0.0, "only the Y axis swings");
        assert_eq!(avel.z, 0.0);
        if first_speed.is_none() && avel.y != 0.0 {
            first_speed = Some(avel.y);
        }
        min = min.min(angle);
        max = max.max(angle);
        peak = peak.max(avel.y.abs());
    }
    let first = first_speed.expect("the swing started");
    assert!(
        first > 0.0 && first < 20.0,
        "first think accelerates from rest, got {first}"
    );
    assert!(
        max > 85.0 && max < 112.0,
        "swings out to ~distance, max {max}"
    );
    assert!(
        min > -15.0 && min < 10.0,
        "and comes back to the start, min {min}"
    );
    assert!(
        (60.0..=80.0).contains(&peak),
        "peak speed below the cap, got {peak}"
    );
}

#[test]
fn gap_089_pendulum_z_axis_rolls_only_the_z_angle() {
    let mut b = setup();
    let id = b.run(|game, eng| {
        let id = spawn_pendulum(game, eng, Z_AXIS, 100.0, 0.0, &[("distance", "60")]);
        game.test_use_entity(eng, id);
        id
    });
    b.step(150);
    let (angles, avel) = b.run(move |_, eng| {
        let v = eng.ent(id).unwrap();
        (v.angles, v.avelocity)
    });
    assert!(angles.z > 1.0, "rolled about Z, got {angles:?}");
    assert_eq!(angles.x, 0.0);
    assert_eq!(angles.y, 0.0);
    assert!(avel.z != 0.0 && avel.x == 0.0 && avel.y == 0.0);
}

#[test]
fn gap_089_pendulum_damp_brings_it_to_rest_at_the_centre() {
    let mut b = setup();
    let id = b.run(|game, eng| {
        let id = spawn_pendulum(
            game,
            eng,
            0,
            100.0,
            0.0,
            &[("distance", "90"), ("damp", "500")],
        );
        game.test_use_entity(eng, id);
        id
    });
    // m_dampSpeed decays 100 * e^(-0.5 t) and stops the swing under 30 deg/s (about 2.4 s).
    b.step(800);
    let (angles, avel, think) = b.run(move |_, eng| {
        let v = eng.ent(id).unwrap();
        (v.angles, v.avelocity, v.nextthink)
    });
    assert_eq!(angles.y, 45.0, "stopped at the centre");
    assert_eq!(avel, Vec3::ZERO);
    assert_eq!(think, 0.0, "no think left");
}

#[test]
fn gap_089_pendulum_use_toggles_the_swing_and_auto_return_goes_home() {
    let mut b = setup();
    let (plain, auto) = b.run(|game, eng| {
        (
            spawn_pendulum(game, eng, 0, 100.0, 0.0, &[("distance", "90")]),
            spawn_pendulum(game, eng, AUTO_RETURN, 100.0, 0.0, &[("distance", "90")]),
        )
    });
    b.run(move |game, eng| {
        game.test_use_entity(eng, plain);
        game.test_use_entity(eng, auto);
    });
    b.step(60);
    let (a_plain, a_auto) = b.run(move |_, eng| {
        (
            eng.ent(plain).unwrap().avelocity.y,
            eng.ent(auto).unwrap().avelocity.y,
        )
    });
    assert!(a_plain != 0.0 && a_auto != 0.0, "both swing");

    // A second use stops the plain one dead where it is...
    b.run(move |game, eng| game.test_use_entity(eng, plain));
    let (avel, speed) = b.run(move |_, eng| {
        let v = eng.ent(plain).unwrap();
        (v.avelocity, v.speed)
    });
    assert_eq!(avel, Vec3::ZERO);
    assert_eq!(speed, 0.0);

    // ...while the auto-return one runs home at full speed and stops at the start angles.
    b.run(move |game, eng| game.test_use_entity(eng, auto));
    let avel = b.run(move |_, eng| eng.ent(auto).unwrap().avelocity);
    assert_eq!(avel, Vec3::new(0.0, 100.0, 0.0), "movedir * m_maxSpeed");
    b.step(400);
    let (angles, avel) = b.run(move |_, eng| {
        let v = eng.ent(auto).unwrap();
        (v.angles, v.avelocity)
    });
    assert_eq!(angles, Vec3::ZERO, "Stop puts it at m_start");
    assert_eq!(avel, Vec3::ZERO);
}

#[test]
fn gap_089_pendulum_without_distance_does_nothing() {
    let mut b = setup();
    let id = b.run(|game, eng| {
        let id = spawn_pendulum(game, eng, START_ON, 100.0, 0.0, &[]);
        game.test_use_entity(eng, id);
        id
    });
    b.step(100);
    let v = b.run(move |_, eng| {
        let v = eng.ent(id).unwrap();
        (v.avelocity, v.angles, v.speed)
    });
    assert_eq!(v.0, Vec3::ZERO);
    assert_eq!(v.1, Vec3::ZERO);
    // `m_maxSpeed` etc. were never set up, so `pev->speed` is untouched too.
    assert_eq!(v.2, 100.0);
}

#[test]
fn gap_089_pendulum_touch_hurts_by_dmg_times_speed_and_flings_away() {
    let mut b = setup();
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let id = spawn_pendulum(game, eng, 0, 100.0, 50.0, &[("distance", "90")]);
        // At rest (speed 0) the damage is 0: nothing happens to the player.
        eng.set_origin(p0, Vec3::new(400.0 + 16.0 + 40.0, 16.0, 116.0));
        game.touch(eng, id, p0);
        assert_eq!(game.state().players[0].as_ref().unwrap().health, 100.0);

        // dmg 50 * speed 80 * 0.01 = 40.
        eng.ent_mut(id).unwrap().speed = -80.0;
        eng.ent_mut(p0).unwrap().velocity = Vec3::ZERO;
        game.touch(eng, id, p0);
        let health = game.state().players[0].as_ref().unwrap().health;
        assert!(
            (health - 60.0).abs() < 1.0,
            "40 crush damage on 100 health, got {health}"
        );
        let v = eng.ent(p0).unwrap().velocity;
        assert!(
            (v.length() - 40.0).abs() < 0.01 && v.x > 0.0,
            "flung 40 u/s away from the brush centre, got {v:?}"
        );
    });
}

#[test]
fn gap_089_pendulum_start_on_swings_by_itself() {
    let mut b = setup();
    let id =
        b.run(|game, eng| spawn_pendulum(game, eng, START_ON, 100.0, 0.0, &[("distance", "90")]));
    let mut started = false;
    for _ in 0..400 {
        b.step(1);
        if b.run(move |_, eng| eng.ent(id).unwrap().avelocity.y) != 0.0 {
            started = true;
            break;
        }
    }
    assert!(started, "START_ON pendulum begins swinging on its own");
}
