//! GAP-063: `Location` user message, the `#Cstrike_Chat_*_Loc` team chat formats and where a
//! player's place name comes from (the navigation mesh's place, named by the chatter database).

mod common;

use common::{Bench, enter, join, spawns};
use cs_assets::nav::{NAV_VERSION, NavArea, NavAttribute, NavFile};
use cs_engine::{EngineApi, GameDll};
use cs_game::CsGame;
use cs_game::player::Team;
use cs_proto48::usermsg::CsUserMsg;
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

/// One nav area under the whole map, in the place `BombsiteA`, and a `BotChatter.db` that names
/// that place.
fn place_vfs(chatter_db: &str) -> Vfs {
    let area = NavArea {
        id: 1,
        attributes: NavAttribute::NONE,
        nw_corner: Vec3::new(-2000.0, -2000.0, 0.0),
        se_corner: Vec3::new(2000.0, 2000.0, 0.0),
        ne_z: 0.0,
        sw_z: 0.0,
        connections: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
        hiding_spots: Vec::new(),
        approach_spots: Vec::new(),
        encounters: Vec::new(),
        place_id: 1,
        ladders_up: Vec::new(),
        ladders_down: Vec::new(),
    };
    let nav = NavFile {
        version: NAV_VERSION,
        bsp_size: 0,
        places: vec!["BombsiteA".into()],
        areas: vec![area],
        ladders: Vec::new(),
    };
    Vfs::from_layered_memory(
        vec![
            ("cstrike/maps/test.nav".to_string(), nav.to_bytes().unwrap()),
            (
                "cstrike/BotChatter.db".to_string(),
                chatter_db.as_bytes().to_vec(),
            ),
        ],
        VfsConfig::default(),
    )
}

/// The probe (slot 0) and slot 2 are terrorists, slot 1 a counter-terrorist.
fn bench(chatter_db: &str) -> Bench {
    let mut b = Bench::stub_slots(spawns(3, 3), 3);
    b.idle_cmds = true;
    b.step(6);
    let vfs = place_vfs(chatter_db);
    b.run(move |g, _| g.load_bot_assets(&vfs));
    let _ = b.server.console_command("bot_nav_load");
    join(&mut b, 0, 1, 1);
    enter(&mut b, 1);
    join(&mut b, 1, 2, 1);
    enter(&mut b, 2);
    join(&mut b, 2, 1, 1);
    for _ in 0..40 {
        b.step(100);
        let rules = &b.server.game().game.state().rules;
        if !rules.is_freeze_period() && b.now > 30.0 {
            break;
        }
    }
    b
}

fn say_texts(b: &Bench) -> Vec<(String, Vec<String>)> {
    b.messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::SayText { text, params, .. } => Some((text, params)),
            _ => None,
        })
        .collect()
}

fn say(b: &mut Bench, slot: u8, argv: &[&str]) -> Vec<(String, Vec<String>)> {
    b.step(70);
    b.probe.clear_messages();
    let argv: Vec<String> = argv.iter().map(|s| (*s).to_string()).collect();
    b.run(move |game, eng| game.client_command(eng, slot, &argv));
    b.step(4);
    say_texts(b)
}

fn locations(b: &Bench) -> Vec<(u8, String)> {
    b.messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::Location { player, location } => Some((player, location)),
            _ => None,
        })
        .collect()
}

#[test]
fn gap_063_team_chat_names_the_place_the_database_names() {
    let mut b = bench("Place BombsiteA\nEnd\n");
    let got = say(&mut b, 2, &["say_team", "rush"]);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, "#Cstrike_Chat_T_Loc");
    assert_eq!(
        got[0].1,
        vec![String::new(), "rush\n".to_string(), "BombsiteA".to_string()]
    );
    // All chat carries no place.
    let all = say(&mut b, 2, &["say", "hello"]);
    assert_eq!(all[0].0, "#Cstrike_Chat_All");
    assert_eq!(all[0].1.len(), 2);
}

#[test]
fn gap_063_a_place_the_database_does_not_name_stays_out_of_chat() {
    let mut b = bench("Place Elsewhere\nEnd\n");
    let got = say(&mut b, 2, &["say_team", "rush"]);
    assert_eq!(got[0].0, "#Cstrike_Chat_T");
    assert_eq!(got[0].1.len(), 2);
}

#[test]
fn gap_063_the_line_is_cut_to_leave_room_for_the_place() {
    let mut b = bench("Place BombsiteA\nEnd\n");
    let long = "x".repeat(300);
    let got = say(&mut b, 2, &["say_team", &long]);
    let (key, params) = &got[0];
    assert_eq!(key, "#Cstrike_Chat_T_Loc");
    // 128 bytes for the line with its newline and terminator, the key and the place and its
    // separator.
    let room = 128 - (3 + key.len()) - (1 + "BombsiteA".len());
    assert_eq!(params[1].trim_end_matches('\n').len(), room);
}

#[test]
fn gap_063_cstrike_never_updates_location_but_czero_does() {
    let mut b = bench("Place BombsiteA\nEnd\n");
    // Retail Counter-Strike: no `Location` for a place, whoever spawns.
    b.probe.clear_messages();
    b.run(|game: &mut CsGame, eng: &mut EngineApi<'_>| game.restart_round_now(eng));
    b.step(10);
    assert!(
        locations(&b).iter().all(|(_, text)| text.is_empty()),
        "{:?}",
        locations(&b)
    );
    // Condition Zero (`UTIL_IsGame("czero")`): the teammates of a spawning player are told.
    b.run(|game, _| game.state_mut().is_czero = true);
    b.probe.clear_messages();
    b.run(|game: &mut CsGame, eng: &mut EngineApi<'_>| game.restart_round_now(eng));
    b.step(10);
    let told = locations(&b);
    assert!(
        told.contains(&(3, "#BombsiteA".to_string())),
        "the other terrorist's place reaches the probe: {told:?}"
    );
    // The counter-terrorist's place is not sent to a terrorist.
    assert!(
        !told.iter().any(|(p, text)| *p == 2 && !text.is_empty()),
        "{told:?}"
    );
}

#[test]
fn gap_063_a_leaver_loses_its_place_for_everyone() {
    let mut b = bench("Place BombsiteA\nEnd\n");
    b.probe.clear_messages();
    b.run(|game: &mut CsGame, eng: &mut EngineApi<'_>| game.client_disconnect(eng, 2));
    b.step(4);
    assert!(
        locations(&b).contains(&(3, String::new())),
        "{:?}",
        locations(&b)
    );
}

#[test]
fn gap_063_a_player_that_waits_for_the_next_round_has_no_place() {
    let mut b = Bench::stub_slots(spawns(3, 3), 4);
    b.idle_cmds = true;
    b.step(6);
    let vfs = place_vfs(
        "Place BombsiteA
End
",
    );
    b.run(move |g, _| g.load_bot_assets(&vfs));
    join(&mut b, 0, 1, 1);
    enter(&mut b, 1);
    join(&mut b, 1, 2, 1);
    for _ in 0..40 {
        b.step(100);
        let rules = &b.server.game().game.state().rules;
        if !rules.is_freeze_period() && b.now > 30.0 {
            break;
        }
    }
    // A late joiner cannot spawn in the running round: it watches (`GetIntoGame`).
    b.probe.clear_messages();
    enter(&mut b, 3);
    join(&mut b, 3, 1, 1);
    b.step(10);
    let got = locations(&b);
    assert!(got.contains(&(4, String::new())), "{got:?}");
    assert_eq!(
        b.server.game().game.state().players[3]
            .as_ref()
            .unwrap()
            .team,
        Team::Terrorist
    );
}
