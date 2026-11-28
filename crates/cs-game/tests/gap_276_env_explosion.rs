//! GAP-276: `env_explosion` as retail `CEnvExplosion` (`mp.dll` Spawn 0x10075890, Use
//! 0x10075b90, Smoke 0x100757e0): the blast is credited to the explosion itself (so friendly
//! fire off and team-kill penalties do not apply to a map's own explosions), a no-fireball
//! explosion still sends the fireball message with scale 0, `Smoke` comes 0.3 s later, and up
//! to three `spark_shower`s are thrown.

mod common;

use common::{Bench, entity, stub_spawns};
use cs_engine::GameDll;
use cs_game::player::Team;
use cs_proto48::messages::SvcMessage;
use cs_proto48::tempent::te;
use glam::Vec3;

fn bench(extra: Vec<cs_assets::bsp::Entity>, teams: &[Team]) -> Bench {
    let mut map = stub_spawns();
    map.extend(extra);
    let slots = teams.len() as u8;
    let teams = teams.to_vec();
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
        for (s, team) in teams.iter().enumerate() {
            assert!(game.spawn_player(eng, s as u8, *team, 0));
        }
    });
    b.step(2);
    b.probe.clear_messages();
    b
}

fn explosions(b: &Bench) -> Vec<Vec<u8>> {
    b.probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::TempEntity { te_type, raw } if *te_type == te::EXPLOSION => {
                Some(raw.clone())
            }
            _ => None,
        })
        .collect()
}

fn smokes(b: &Bench) -> usize {
    b.probe
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == te::SMOKE))
        .count()
}

#[test]
fn gap_276_explosion_is_credited_to_itself_so_friendly_fire_off_does_not_protect() {
    let mut b = bench(
        vec![entity(&[
            ("classname", "env_explosion"),
            ("targetname", "boom"),
            ("origin", "0 0 300"),
            ("iMagnitude", "100"),
        ])],
        &[Team::Ct, Team::Ct],
    );
    let (expl, p0, p1) = b.run(|game, eng| {
        eng.set_cvar("mp_friendlyfire", "0");
        let (p0, p1) = (eng.client_edict(0), eng.client_edict(1));
        eng.set_origin(p0, Vec3::new(0.0, 0.0, 296.0));
        eng.set_origin(p1, Vec3::new(20.0, 0.0, 296.0));
        let expl = eng.find_by_classname(None, "env_explosion").unwrap();
        game.test_use_entity_by(eng, expl, p0);
        (expl, p0, p1)
    });
    let _ = (expl, p0, p1);
    b.run(|game, _| {
        let st = game.state();
        let victim = st.players[1].as_ref().unwrap();
        assert!(
            victim.health < 100.0 || !victim.alive,
            "the blast hurt a teammate of the activator with mp_friendlyfire 0 (health {})",
            victim.health
        );
        let activator = st.players[0].as_ref().unwrap();
        assert_eq!(activator.team_kills, 0, "no team-kill for the activator");
    });
}

#[test]
fn gap_276_nofireball_still_sends_the_explosion_with_scale_zero() {
    let mut b = bench(
        vec![
            entity(&[
                ("classname", "env_explosion"),
                ("targetname", "plain"),
                ("origin", "0 0 300"),
                ("iMagnitude", "100"),
            ]),
            entity(&[
                ("classname", "env_explosion"),
                ("targetname", "nofire"),
                ("origin", "0 0 300"),
                ("iMagnitude", "100"),
                ("spawnflags", "4"),
            ]),
        ],
        &[Team::Ct],
    );
    b.run(|game, eng| {
        let plain = cs_game::targets::find_by_targetname(eng, None, "plain").unwrap();
        game.test_use_entity(eng, plain);
    });
    b.step(3);
    let scales: Vec<u8> = explosions(&b).iter().map(|r| r[8]).collect();
    // `max(10, (100 - 50) * 0.6)`.
    assert_eq!(scales, vec![30], "the fireball");
    b.probe.clear_messages();
    b.run(|game, eng| {
        let nofire = cs_game::targets::find_by_targetname(eng, None, "nofire").unwrap();
        game.test_use_entity(eng, nofire);
    });
    b.step(3);
    let scales: Vec<u8> = explosions(&b).iter().map(|r| r[8]).collect();
    assert_eq!(
        scales,
        vec![0],
        "SF_ENVEXPLOSION_NOFIREBALL sends scale 0, not nothing"
    );
}

#[test]
fn gap_276_smoke_comes_300ms_later_and_the_entity_goes_unless_repeatable() {
    let mut b = bench(
        vec![
            entity(&[
                ("classname", "env_explosion"),
                ("targetname", "once"),
                ("origin", "0 0 300"),
                ("iMagnitude", "100"),
            ]),
            entity(&[
                ("classname", "env_explosion"),
                ("targetname", "nosmoke"),
                ("origin", "0 0 300"),
                ("iMagnitude", "100"),
                ("spawnflags", "8"),
            ]),
        ],
        &[Team::Ct],
    );
    b.run(|game, eng| {
        let once = cs_game::targets::find_by_targetname(eng, None, "once").unwrap();
        game.test_use_entity(eng, once);
    });
    assert_eq!(smokes(&b), 0, "no smoke at the blast");
    b.step(10);
    assert_eq!(smokes(&b), 0, "not yet at 0.1 s");
    b.step(30);
    assert_eq!(smokes(&b), 1, "TE_SMOKE 0.3 s after the blast");
    b.step(5);
    b.run(|_, eng| {
        assert!(
            cs_game::targets::find_by_targetname(eng, None, "once").is_none(),
            "SUB_Remove after Smoke"
        );
    });
    b.probe.clear_messages();
    b.run(|game, eng| {
        let ns = cs_game::targets::find_by_targetname(eng, None, "nosmoke").unwrap();
        game.test_use_entity(eng, ns);
    });
    b.step(50);
    assert_eq!(smokes(&b), 0, "SF_ENVEXPLOSION_NOSMOKE");
}

#[test]
fn gap_276_spark_showers_up_to_three_unless_nosparks() {
    let mut b = bench(
        vec![
            entity(&[
                ("classname", "env_explosion"),
                ("targetname", "sparky"),
                ("origin", "0 0 300"),
                ("iMagnitude", "10"),
                ("spawnflags", "2"), // repeatable
            ]),
            entity(&[
                ("classname", "env_explosion"),
                ("targetname", "quiet"),
                ("origin", "0 0 300"),
                ("iMagnitude", "10"),
                ("spawnflags", "34"), // repeatable + NOSPARKS
            ]),
        ],
        &[Team::Ct],
    );
    let (max_sparky, max_quiet) = b.run(|game, eng| {
        let count = |eng: &cs_engine::EngineApi<'_>| {
            let mut n = 0;
            let mut cursor = None;
            while let Some(id) = eng.find_by_classname(cursor, "spark_shower") {
                cursor = Some(id);
                n += 1;
            }
            n
        };
        let sparky = cs_game::targets::find_by_targetname(eng, None, "sparky").unwrap();
        let quiet = cs_game::targets::find_by_targetname(eng, None, "quiet").unwrap();
        let mut max_sparky = 0;
        let mut max_quiet = 0;
        for _ in 0..40 {
            let before = count(eng);
            game.test_use_entity(eng, sparky);
            max_sparky = max_sparky.max(count(eng) - before);
            let before = count(eng);
            game.test_use_entity(eng, quiet);
            max_quiet = max_quiet.max(count(eng) - before);
        }
        (max_sparky, max_quiet)
    });
    assert!(
        (1..=3).contains(&max_sparky),
        "RANDOM_LONG(0, 3) showers, got {max_sparky}"
    );
    assert_eq!(max_quiet, 0, "SF_ENVEXPLOSION_NOSPARKS");
}
