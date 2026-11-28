//! GAP-237: `env_sound` as retail `CEnvSound` (`mp.dll` Think 0x100aeac0, `FEnvSoundInRange`
//! 0x100ac370): the room type is per player (`m_pentSndLast`, `m_flSndRoomtype`,
//! `m_flSndRange`), the nearest zone with a clear line of sight wins, `SVC_ROOMTYPE` goes to
//! that player only when the zone takes over, the server-wide `room_type` cvar is not touched,
//! and the poll is 0.25 s (0.75 s with nobody around).

mod common;

use common::{Bench, stub_spawns};
use cs_engine::{EdictId, EngineApi, GameDll};
use cs_game::CsGame;
use cs_game::player::Team;
use cs_proto48::messages::SvcMessage;
use glam::Vec3;

fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn add_zone(
    game: &mut CsGame,
    eng: &mut EngineApi<'_>,
    origin: Vec3,
    radius: &str,
    roomtype: &str,
) -> EdictId {
    let id = eng.create_entity("env_sound").expect("edict");
    eng.set_origin(id, origin);
    assert!(game.spawn_entity(
        eng,
        id,
        "env_sound",
        &kv(&[("radius", radius), ("roomtype", roomtype)])
    ));
    id
}

fn roomtypes(b: &Bench) -> Vec<u16> {
    b.probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::RoomType(t) => Some(*t),
            _ => None,
        })
        .collect()
}

fn stub_setup() -> Bench {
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
        let p = eng.client_edict(0);
        eng.set_origin(p, Vec3::new(0.0, 0.0, 100.0));
    });
    b.step(2);
    b.probe.clear_messages();
    b
}

#[test]
fn gap_237_nearest_zone_sets_this_players_room_without_touching_the_server_cvar() {
    let mut b = stub_setup();
    b.run(|game, eng| {
        add_zone(game, eng, Vec3::new(300.0, 0.0, 100.0), "1000", "7");
        add_zone(game, eng, Vec3::new(100.0, 0.0, 100.0), "1000", "5");
    });
    b.step(300);
    let last = *roomtypes(&b).last().expect("a ROOMTYPE message");
    assert_eq!(
        last, 5,
        "the nearer zone (100 units) wins over the farther (300)"
    );
    b.run(|game, eng| {
        let p = game.state().players[0].as_ref().unwrap();
        assert_eq!(p.snd_roomtype, 5.0);
        // The line runs to the player's eyes (`origin + view_ofs`), a little over the 100 units.
        assert!(
            (100.0..120.0).contains(&p.snd_range),
            "range {}",
            p.snd_range
        );
        assert_eq!(
            eng.cvar_f32("room_type"),
            0.0,
            "the server-wide room_type cvar is no longer written"
        );
    });
}

#[test]
fn gap_237_roomtype_is_only_sent_when_a_zone_takes_over() {
    let mut b = stub_setup();
    b.run(|game, eng| {
        add_zone(game, eng, Vec3::new(100.0, 0.0, 100.0), "1000", "5");
    });
    b.step(600);
    let n = roomtypes(&b).iter().filter(|&&t| t == 5).count();
    assert_eq!(
        n,
        1,
        "one SVC_ROOMTYPE, not one per poll: {:?}",
        roomtypes(&b)
    );
}

#[test]
fn gap_237_leaving_the_radius_clears_the_players_range_and_type() {
    let mut b = stub_setup();
    b.run(|game, eng| {
        add_zone(game, eng, Vec3::new(100.0, 0.0, 100.0), "200", "5");
    });
    b.step(300);
    b.run(|game, _| {
        assert_eq!(game.state().players[0].as_ref().unwrap().snd_roomtype, 5.0);
    });
    b.run(|_, eng| {
        let p = eng.client_edict(0);
        eng.set_origin(p, Vec3::new(900.0, 0.0, 100.0));
    });
    b.step(300);
    b.run(|game, _| {
        let p = game.state().players[0].as_ref().unwrap();
        assert_eq!(p.snd_range, 0.0);
        assert_eq!(
            p.snd_roomtype, 0.0,
            "m_flSndRoomtype is cleared once it is out of range"
        );
    });
}

/// With a real map: a zone at the terrorist spawn cannot reach a player at the counter-terrorist
/// spawn through the walls however large its radius, while a zone next to the player does.
#[test]
fn gap_237_zone_behind_a_wall_does_not_bleed_through() {
    let Some(vfs) = common::discover() else {
        if std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1") {
            panic!("CS16_REQUIRE_RETAIL=1 but no retail assets");
        }
        eprintln!("skipped: no retail assets");
        return;
    };
    let map = common::dust2(&vfs);
    let mut b = Bench::with_userinfo(map, 1, &[]);
    b.idle_cmds = true;
    b.step(4);
    let (ct, t) = b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        let origin_of = |eng: &EngineApi<'_>, class: &str| {
            eng.find_by_classname(None, class)
                .and_then(|id| eng.ent(id).map(|v| v.origin))
                .expect(class)
        };
        (
            origin_of(eng, "info_player_start"),
            origin_of(eng, "info_player_deathmatch"),
        )
    });
    b.step(2);
    b.probe.clear_messages();
    b.run(move |game, eng| {
        let p = eng.client_edict(0);
        eng.set_origin(p, ct + Vec3::new(0.0, 0.0, 36.0));
        // The far spawn: out of sight of the player, huge radius.
        add_zone(game, eng, t + Vec3::new(0.0, 0.0, 36.0), "99999", "9");
    });
    b.step(400);
    assert!(
        roomtypes(&b).is_empty(),
        "no line of sight: no room type from the far zone: {:?}",
        roomtypes(&b)
    );
    b.run(move |game, eng| {
        add_zone(game, eng, ct + Vec3::new(0.0, 0.0, 50.0), "200", "4");
    });
    b.step(400);
    assert_eq!(
        roomtypes(&b).last().copied(),
        Some(4),
        "the zone beside the player works"
    );
}
