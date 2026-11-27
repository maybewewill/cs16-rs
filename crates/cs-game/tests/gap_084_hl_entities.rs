//! GAP-084: the Half-Life items, chargers and triggers that retail mp.dll still exports.

mod common;

use common::{Bench, entity, stub_spawns};
use cs_engine::consts::FL_KILLME;
use cs_engine::{EdictId, EngineApi, GameDll};
use cs_game::CsGame;
use cs_game::entity::{UseType, create_entity};
use cs_game::player::Team;
use cs_game::targets::fire_targets;
use cs_proto48::usermsg::CsUserMsg;

fn setup(extra: Vec<cs_assets::bsp::Entity>) -> Bench {
    let mut map = stub_spawns();
    map.extend(extra);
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
    b.step(10);
    b.probe.clear_messages();
    b
}

fn find(eng: &EngineApi<'_>, class: &str) -> EdictId {
    eng.find_by_classname(None, class).expect(class)
}

/// Touches the item of `class` with the probe; true when the item is gone afterwards.
fn touch_item(game: &mut CsGame, eng: &mut EngineApi<'_>, class: &str) -> bool {
    let item = find(eng, class);
    let p0 = eng.client_edict(0);
    game.touch(eng, item, p0);
    eng.ent(item).is_none_or(|v| v.flags & FL_KILLME != 0)
}

#[test]
fn gap_084_every_ported_class_resolves() {
    for class in [
        "item_healthkit",
        "item_battery",
        "item_suit",
        "item_antidote",
        "item_security",
        "item_longjump",
        "world_items",
        "func_healthcharger",
        "func_recharge",
        "func_monsterclip",
        "info_landmark",
        "trigger_autosave",
        "trigger_endsection",
        "trigger_monsterjump",
        "trigger_transition",
        "trigger_changelevel",
    ] {
        let e = create_entity(class).unwrap_or_else(|| panic!("{class} is not registered"));
        assert_eq!(e.classname(), class);
    }
}

#[test]
fn gap_084_healthkit_heals_by_skill_data_and_is_taken() {
    let mut b = setup(vec![entity(&[
        ("classname", "item_healthkit"),
        ("origin", "0 0 0"),
    ])]);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let at = eng.ent(p0).unwrap().origin;
        eng.set_origin(find(eng, "item_healthkit"), at);
        // At full health the kit is refused (TakeHealth gives nothing).
        assert!(!touch_item(game, eng, "item_healthkit"));
        assert_eq!(game.state().players[0].as_ref().unwrap().health, 100.0);
        // Hurt: sk_healthkit (15 at skill 1) is given and the kit is gone.
        game.state_mut().players[0].as_mut().unwrap().health = 50.0;
        assert!(touch_item(game, eng, "item_healthkit"));
        assert_eq!(game.state().players[0].as_ref().unwrap().health, 65.0);
    });
    b.step(2);
    assert!(
        b.messages()
            .contains(&CsUserMsg::ItemPickup("item_healthkit".to_string()))
    );
}

#[test]
fn gap_084_battery_suit_and_longjump_follow_retail_my_touch() {
    let mut b = setup(vec![
        entity(&[("classname", "item_battery"), ("origin", "0 0 0")]),
        entity(&[("classname", "item_suit"), ("origin", "0 0 0")]),
        entity(&[("classname", "item_longjump"), ("origin", "0 0 0")]),
        entity(&[("classname", "item_antidote"), ("origin", "0 0 0")]),
    ]);
    b.run(|game, eng| {
        // Battery: sk_battery armor (15), the player has the suit.
        game.state_mut().players[0].as_mut().unwrap().armor = 0.0;
        assert!(touch_item(game, eng, "item_battery"));
        assert_eq!(game.state().players[0].as_ref().unwrap().armor, 15.0);

        // Suit: refused while the player has one.
        assert!(!touch_item(game, eng, "item_suit"));

        // Long jump: needs the suit, once.
        assert!(touch_item(game, eng, "item_longjump"));
        assert!(game.test_hl_items(0).unwrap().1);

        // Antidote is always taken and counted.
        assert!(touch_item(game, eng, "item_antidote"));
        assert_eq!(game.test_hl_items(0).unwrap().2[1], 1);
    });
    // Without the suit the suit is taken and the battery is refused.
    let mut b = setup(vec![
        entity(&[("classname", "item_battery"), ("origin", "0 0 0")]),
        entity(&[("classname", "item_suit"), ("origin", "0 0 0")]),
    ]);
    b.run(|game, eng| {
        game.test_set_suit(0, false);
        game.state_mut().players[0].as_mut().unwrap().armor = 0.0;
        assert!(!touch_item(game, eng, "item_battery"));
        assert_eq!(game.state().players[0].as_ref().unwrap().armor, 0.0);
        assert!(touch_item(game, eng, "item_suit"));
        assert!(game.test_hl_items(0).unwrap().0);
    });
}

#[test]
fn gap_084_world_items_makes_the_item_of_its_type_and_goes_away() {
    let mut b = setup(vec![entity(&[
        ("classname", "world_items"),
        ("type", "44"),
        ("targetname", "wi"),
        ("origin", "10 20 30"),
    ])]);
    b.run(|_, eng| {
        assert!(eng.find_by_classname(None, "world_items").is_none());
        let battery = find(eng, "item_battery");
        let v = eng.ent(battery).unwrap();
        assert_eq!(v.targetname, "wi");
        assert_eq!((v.origin.x, v.origin.y), (10.0, 20.0));
        assert!(v.origin.z <= 30.0, "dropped to the floor: {:?}", v.origin);
    });
}

#[test]
fn gap_084_wall_chargers_feed_a_player_every_tenth_of_a_second() {
    let mut b = setup(vec![
        entity(&[
            ("classname", "func_healthcharger"),
            ("targetname", "hc"),
            ("origin", "0 0 0"),
        ]),
        entity(&[
            ("classname", "func_recharge"),
            ("targetname", "rc"),
            ("origin", "0 0 0"),
        ]),
    ]);
    let use_it = |b: &mut Bench, name: &'static str| {
        b.run(move |game, eng| {
            let p0 = eng.client_edict(0);
            fire_targets(
                game.state_mut(),
                eng,
                name,
                Some(p0),
                Some(p0),
                UseType::Toggle,
                0.0,
            );
        });
    };
    b.run(|game, _| {
        let p = game.state_mut().players[0].as_mut().unwrap();
        p.health = 50.0;
        p.armor = 0.0;
    });
    let health = |b: &mut Bench| b.run(|game, _| game.state().players[0].as_ref().unwrap().health);
    use_it(&mut b, "hc");
    assert_eq!(health(&mut b), 51.0);
    // Within the tenth of a second nothing more is given.
    use_it(&mut b, "hc");
    assert_eq!(health(&mut b), 51.0);
    b.step(15);
    use_it(&mut b, "hc");
    assert_eq!(health(&mut b), 52.0);

    // The suit charger adds one armor point per use in the same way.
    use_it(&mut b, "rc");
    assert_eq!(
        b.run(|game, _| game.state().players[0].as_ref().unwrap().armor),
        1.0
    );
    // A player without the suit gets nothing.
    b.step(15);
    b.run(|game, _| {
        game.test_set_suit(0, false);
    });
    use_it(&mut b, "rc");
    assert_eq!(
        b.run(|game, _| game.state().players[0].as_ref().unwrap().armor),
        1.0
    );
}

#[test]
fn gap_084_single_player_triggers_leave_and_the_landmark_stays() {
    let mut b = setup(vec![
        entity(&[("classname", "trigger_autosave"), ("origin", "0 0 0")]),
        entity(&[("classname", "trigger_endsection"), ("origin", "0 0 0")]),
        entity(&[
            ("classname", "info_landmark"),
            ("targetname", "lm"),
            ("origin", "5 5 5"),
        ]),
    ]);
    b.run(|_, eng| {
        assert!(eng.find_by_classname(None, "trigger_autosave").is_none());
        assert!(eng.find_by_classname(None, "trigger_endsection").is_none());
        assert!(eng.find_by_classname(None, "info_landmark").is_some());
    });
}
