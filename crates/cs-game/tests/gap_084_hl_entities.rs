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
        "item_airtank",
        "monster_mortar",
        "monster_hevsuit_dead",
        "fireanddie",
        "player_loadsaved",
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

/// Makes and spawns an entity of `class` now (the bench runs about a second before a test body).
fn spawn_now(game: &mut CsGame, eng: &mut EngineApi<'_>, class: &str, keys: &[(&str, &str)]) -> EdictId {
    let keys: Vec<(String, String)> = keys
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    game.test_spawn_entity(eng, class, &keys).expect(class)
}

fn gone(eng: &EngineApi<'_>, class: &str) -> bool {
    eng.find_by_classname(None, class)
        .is_none_or(|e| eng.ent(e).is_none_or(|v| v.flags & FL_KILLME != 0))
}

#[test]
fn gap_084_airtank_gives_air_refills_and_explodes_when_shot() {
    let mut b = setup(vec![entity(&[
        ("classname", "item_airtank"),
        ("targetname", "tank"),
        ("origin", "0 0 0"),
    ])]);
    b.run(|game, eng| {
        let tank = find(eng, "item_airtank");
        let p0 = eng.client_edict(0);
        let now = eng.time();
        game.touch(eng, tank, p0);
        let air = eng.ent(p0).unwrap().air_finished;
        assert!(f64::from(air) > now + 11.0, "12 more seconds of air: {air} at {now}");
        // The tank is empty for 30 s: the next touch only makes the swim sound.
        let before = eng.ent(tank).unwrap().nextthink;
        assert!(before > now + 29.0);
        eng.ent_mut(p0).unwrap().air_finished = 0.0;
        game.touch(eng, tank, p0);
        assert_eq!(eng.ent(p0).unwrap().air_finished, 0.0);
        // Shot (20 health, a blast of 100 at its feet): it explodes and is gone after the smoke.
        let me = eng.client_edict(0);
        game.test_radius_damage(
            eng,
            eng.ent(tank).unwrap().origin,
            None,
            None,
            Some(me),
            100.0,
            350.0,
            cs_game::player::dmg::EXPLOSION,
        );
        assert!(eng.ent(tank).unwrap().model.is_empty(), "the explosion hides the tank");
    });
    b.step(60);
    b.run(|_, eng| assert!(gone(eng, "item_airtank")));
}

#[test]
fn gap_084_mortar_draws_its_beam_explodes_and_goes_away() {
    use cs_proto48::messages::SvcMessage;
    let mut b = setup(vec![entity(&[
        ("classname", "monster_mortar"),
        ("origin", "200 0 100"),
    ])]);
    b.run(|_, eng| {
        let m = find(eng, "monster_mortar");
        assert_eq!(eng.ent(m).unwrap().dmg, 200.0);
        // Nothing happens until the field sets its think.
        assert_eq!(eng.ent(m).unwrap().nextthink, 0.0);
        let at = eng.time() + 0.05;
        eng.ent_mut(m).unwrap().nextthink = at;
    });
    b.step(20);
    // TE_BEAMPOINTS (0) from the sky to the shell.
    assert!(b.probe.messages().iter().any(
        |m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == 0)
    ));
    b.step(60);
    b.run(|_, eng| assert!(gone(eng, "monster_mortar")));
}

#[test]
fn gap_084_dead_hev_is_a_short_lived_corpse_with_the_pose_sequence() {
    let mut b = setup(vec![]);
    b.run(|game, eng| {
        let e = spawn_now(game, eng, "monster_hevsuit_dead", &[("pose", "2"), ("origin", "300 0 100")]);
        let v = eng.ent(e).unwrap();
        assert_eq!(v.health, 8.0);
        assert_eq!(v.deadflag, 2);
        assert_eq!(v.body, 1);
        assert_eq!(v.model, "models/player.mdl");
        assert_eq!(v.solid, cs_engine::consts::SOLID_BBOX);
    });
    // Retail MonsterInitDead removes the corpse half a second later.
    b.step(80);
    b.run(|_, eng| assert!(gone(eng, "monster_hevsuit_dead")));
}

#[test]
fn gap_084_fireanddie_uses_its_targets_after_its_delay_and_goes() {
    let mut b = setup(vec![entity(&[
        ("classname", "test_target"),
        ("targetname", "dest"),
        ("caps", "8"),
    ])]);
    b.run(|game, eng| {
        game.state_mut().dispatch_log.clear();
        let f = spawn_now(
            game,
            eng,
            "fireanddie",
            &[("target", "dest"), ("delay", "0.3"), ("origin", "0 0 0")],
        );
        assert!(eng.ent(f).unwrap().nextthink > eng.time());
        let dest = find(eng, "test_target");
        assert_eq!(uses_of(game, dest), 0);
    });
    b.step(60);
    b.run(|game, eng| {
        let dest = find(eng, "test_target");
        assert_eq!(uses_of(game, dest), 1);
        assert!(gone(eng, "fireanddie"));
    });
}

fn uses_of(game: &CsGame, target: EdictId) -> usize {
    game.state()
        .dispatch_log
        .iter()
        .filter(|e| matches!(e, cs_game::entity::DispatchEvent::Use { id, .. } if *id == target))
        .count()
}

#[test]
fn gap_084_player_loadsaved_fades_everybody_then_shows_the_message() {
    let mut b = setup(vec![entity(&[
        ("classname", "player_loadsaved"),
        ("targetname", "ls"),
        ("message", "RELOADING"),
        ("duration", "1"),
        ("holdtime", "2"),
        ("messagetime", "0.2"),
        ("loadtime", "0.5"),
        ("rendercolor", "10 20 30"),
        ("renderamt", "200"),
    ])]);
    b.run(|game, eng| {
        let me = eng.client_edict(0);
        fire_targets(game.state_mut(), eng, "ls", Some(me), Some(me), UseType::Toggle, 0.0);
    });
    b.step(2);
    let msgs = b.messages();
    assert!(
        msgs.iter().any(|m| matches!(
            m,
            CsUserMsg::ScreenFade { flags: 1, color, .. } if *color == [10, 20, 30, 200]
        )),
        "FFADE_OUT with the entity colour: {msgs:?}"
    );
    assert!(!msgs.iter().any(|m| matches!(m, CsUserMsg::HudText { .. })), "not yet");
    b.step(40);
    assert!(
        b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::HudText { text, .. } if text.starts_with("RELOADING"))),
        "the message is shown after messagetime"
    );
}
