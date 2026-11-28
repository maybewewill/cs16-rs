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
use glam::Vec3;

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
fn spawn_now(
    game: &mut CsGame,
    eng: &mut EngineApi<'_>,
    class: &str,
    keys: &[(&str, &str)],
) -> EdictId {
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
        assert!(
            f64::from(air) > now + 11.0,
            "12 more seconds of air: {air} at {now}"
        );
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
        assert!(
            eng.ent(tank).unwrap().model.is_empty(),
            "the explosion hides the tank"
        );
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
    assert!(
        b.probe
            .messages()
            .iter()
            .any(|m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == 0))
    );
    b.step(60);
    b.run(|_, eng| assert!(gone(eng, "monster_mortar")));
}

#[test]
fn gap_084_dead_hev_is_a_short_lived_corpse_with_the_pose_sequence() {
    let mut b = setup(vec![]);
    b.run(|game, eng| {
        let e = spawn_now(
            game,
            eng,
            "monster_hevsuit_dead",
            &[("pose", "2"), ("origin", "300 0 100")],
        );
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
        fire_targets(
            game.state_mut(),
            eng,
            "ls",
            Some(me),
            Some(me),
            UseType::Toggle,
            0.0,
        );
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
    assert!(
        !msgs.iter().any(|m| matches!(m, CsUserMsg::HudText { .. })),
        "not yet"
    );
    b.step(40);
    assert!(
        b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::HudText { text, .. } if text.starts_with("RELOADING"))),
        "the message is shown after messagetime"
    );
}

fn count_class(eng: &EngineApi<'_>, class: &str) -> usize {
    let mut n = 0;
    let mut after = None;
    while let Some(e) = eng.find_by_classname(after, class) {
        if eng.ent(e).is_some_and(|v| v.flags & FL_KILLME == 0) {
            n += 1;
        }
        after = Some(e);
    }
    n
}

#[test]
fn gap_084_item_sodacan_is_a_class_and_env_beverage_dispenses_through_it() {
    // Retail mp.dll exports `item_sodacan`: the class resolves on its own.
    let can = create_entity("item_sodacan").expect("item_sodacan is registered");
    assert_eq!(can.classname(), "item_sodacan");

    let mut b = setup(vec![entity(&[
        ("classname", "env_beverage"),
        ("targetname", "soda"),
        ("origin", "1500 1500 0"),
        ("health", "2"),
        ("skin", "6"),
    ])]);
    b.run(|game, eng| {
        let disp = find(eng, "env_beverage");
        let p0 = eng.client_edict(0);
        assert_eq!(eng.ent(disp).unwrap().health, 2.0);
        game.test_use_entity_by(eng, disp, p0);
        assert_eq!(count_class(eng, "item_sodacan"), 1);
        let v = eng.ent(disp).unwrap();
        assert_eq!(
            (v.health, v.frags),
            (1.0, 1.0),
            "one can used, the latch is set"
        );
        let can = find(eng, "item_sodacan");
        assert_eq!(eng.ent(can).unwrap().owner, Some(disp));
        assert!(
            eng.ent(can).unwrap().skin < 6,
            "skin 6 picks one of the first six"
        );
        // Latched: a second use before the can is taken does nothing.
        game.test_use_entity_by(eng, disp, p0);
        assert_eq!(count_class(eng, "item_sodacan"), 1);
        assert_eq!(eng.ent(disp).unwrap().health, 1.0);
        // The can is not touchable while it falls (retail: half a second).
        assert_eq!(eng.ent(can).unwrap().solid, cs_engine::consts::SOLID_NOT);
        game.state_mut().players[0].as_mut().unwrap().health = 50.0;
        game.touch(eng, can, p0);
        assert_eq!(game.state().players[0].as_ref().unwrap().health, 50.0);
    });
    b.step(60);
    b.run(|game, eng| {
        let disp = find(eng, "env_beverage");
        let p0 = eng.client_edict(0);
        let can = find(eng, "item_sodacan");
        assert_eq!(
            eng.ent(can).unwrap().solid,
            cs_engine::consts::SOLID_TRIGGER
        );
        // A non-player does not take it.
        game.touch(eng, can, disp);
        assert_eq!(count_class(eng, "item_sodacan"), 1);
        assert_eq!(eng.ent(disp).unwrap().frags, 1.0);
        game.state_mut().players[0].as_mut().unwrap().health = 50.0;
        game.touch(eng, can, p0);
        assert_eq!(
            game.state().players[0].as_ref().unwrap().health,
            51.0,
            "+1 HP"
        );
        assert_eq!(
            eng.ent(disp).unwrap().frags,
            0.0,
            "the dispenser's latch is free again"
        );
    });
    b.step(2);
    b.run(|game, eng| {
        assert_eq!(count_class(eng, "item_sodacan"), 0, "the can went away");
        let disp = find(eng, "env_beverage");
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, disp, p0);
        assert_eq!(count_class(eng, "item_sodacan"), 1);
        assert_eq!(eng.ent(disp).unwrap().health, 0.0);
    });
    b.step(60);
    b.run(|game, eng| {
        // The dispenser is empty: even with the latch freed there is no next can.
        let disp = find(eng, "env_beverage");
        let can = find(eng, "item_sodacan");
        let p0 = eng.client_edict(0);
        game.touch(eng, can, p0);
        assert_eq!(eng.ent(disp).unwrap().frags, 0.0);
    });
    b.step(2);
    b.run(|game, eng| {
        let disp = find(eng, "env_beverage");
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, disp, p0);
        assert_eq!(count_class(eng, "item_sodacan"), 0, "no cans left");
    });
}

#[test]
fn gap_084_mortar_field_makes_monster_mortar_shells_that_explode_later() {
    use cs_proto48::messages::SvcMessage;
    let mut b = setup(vec![entity(&[
        ("classname", "func_mortar_field"),
        ("targetname", "field"),
        ("origin", "0 0 128"),
        ("m_iCount", "3"),
        ("m_flSpread", "0"),
        ("m_fControl", "1"),
    ])]);
    b.run(|game, eng| {
        let field = find(eng, "func_mortar_field");
        let p0 = eng.client_edict(0);
        let at = eng.ent(p0).unwrap().origin;
        let now = eng.time();
        game.test_use_entity_by(eng, field, p0);
        // Three shells, owned by the activator, at the ground under it (control 1, no spread).
        assert_eq!(count_class(eng, "monster_mortar"), 3);
        let mut times = Vec::new();
        let mut after = None;
        while let Some(m) = eng.find_by_classname(after, "monster_mortar") {
            after = Some(m);
            let v = eng.ent(m).unwrap();
            assert_eq!(v.owner, Some(p0));
            assert_eq!((v.origin.x, v.origin.y), (at.x, at.y));
            assert!(
                v.origin.z < at.z,
                "the shell is on the ground under the start"
            );
            times.push(v.nextthink - now);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert!(
            (times[0] - 2.5).abs() < 0.05,
            "first shell after 2.5 s: {times:?}"
        );
        // One danger sound (`bits_SOUND_DANGER`, volume 400) at the first shell's landing
        // point, for 0.3 s: not one per shell.
        let sounds = game.test_world_sounds();
        assert_eq!(sounds.len(), 1, "{sounds:?}");
        let (origin, kind, expiry, volume) = sounds[0];
        assert_eq!((kind, volume), (1 << 5, 400));
        assert!((expiry - (now + 0.3)).abs() < 0.05);
        assert_eq!((origin.x, origin.y), (at.x, at.y));
        assert!(
            times[1] - times[0] >= 0.19 && times[1] - times[0] <= 0.51,
            "{times:?}"
        );
        assert!(
            times[2] - times[1] >= 0.19 && times[2] - times[1] <= 0.51,
            "{times:?}"
        );
    });
    b.probe.clear_messages();
    // Nothing explodes at once: no beam from the sky yet.
    b.step(100);
    assert!(
        !b.probe
            .messages()
            .iter()
            .any(|m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == 0)),
        "the shells wait for their think"
    );
    b.step(350);
    let beams = b
        .probe
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == 0))
        .count();
    assert_eq!(beams, 3, "each shell draws its beam when it goes off");
}

#[test]
fn gap_084_mortar_field_without_control_starts_inside_its_box_and_spreads() {
    let mut b = setup(vec![entity(&[
        ("classname", "func_mortar_field"),
        ("origin", "0 0 128"),
        ("m_iCount", "4"),
        ("m_flSpread", "50"),
    ])]);
    b.run(|game, eng| {
        let field = find(eng, "func_mortar_field");
        // A box of 400 x 400 around (1000, 1000).
        {
            let v = eng.ent_mut(field).unwrap();
            v.mins = Vec3::new(800.0, 800.0, 0.0);
            v.maxs = Vec3::new(1200.0, 1200.0, 64.0);
        }
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, field, p0);
        assert_eq!(count_class(eng, "monster_mortar"), 4);
        let mut after = None;
        while let Some(m) = eng.find_by_classname(after, "monster_mortar") {
            after = Some(m);
            let o = eng.ent(m).unwrap().origin;
            // Start in the box (mins..maxs), then up to 50 of spread.
            assert!(o.x >= 750.0 && o.x <= 1250.0, "x {}", o.x);
            assert!(o.y >= 750.0 && o.y <= 1250.0, "y {}", o.y);
        }
    });
}

#[test]
fn gap_084_mortar_field_with_no_count_makes_no_shell() {
    // Retail has no default for `m_iCount`: zero shells (the sound still plays).
    let mut b = setup(vec![entity(&[
        ("classname", "func_mortar_field"),
        ("origin", "0 0 128"),
    ])]);
    b.run(|game, eng| {
        let field = find(eng, "func_mortar_field");
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, field, p0);
        assert_eq!(count_class(eng, "monster_mortar"), 0);
    });
}

#[test]
fn gap_084_test_effect_grows_beams_for_three_seconds_then_removes_them() {
    let mut b = setup(vec![entity(&[
        ("classname", "test_effect"),
        ("targetname", "fx"),
        ("origin", "200 0 100"),
    ])]);
    b.run(|game, eng| {
        let fx = find(eng, "test_effect");
        let p0 = eng.client_edict(0);
        assert_eq!(count_class(eng, "beam"), 0);
        game.test_use_entity_by(eng, fx, p0);
    });
    b.step(35);
    b.run(|_, eng| {
        let n = count_class(eng, "beam");
        assert!(
            (2..=4).contains(&n),
            "about one beam per tenth of a second: {n}"
        );
        let beam = find(eng, "beam");
        let v = eng.ent(beam).unwrap();
        assert_ne!(v.flags & cs_engine::consts::FL_CUSTOMENTITY, 0);
        assert_eq!(v.rendercolor, [255, 180, 100]);
        assert_eq!(v.scale, 100.0);
        assert_eq!(v.animtime, 12.0);
        assert_eq!(v.model, "sprites/lgtning.spr");
        // The beam starts at the effect and ends at most 128 units away.
        assert_eq!(v.origin, Vec3::new(200.0, 0.0, 100.0));
        assert!(v.angles.distance(v.origin) <= 128.5);
    });
    b.step(230);
    b.run(|_, eng| {
        assert_eq!(count_class(eng, "beam"), 24, "at most 24 beams");
        // The older the beam, the brighter it is.
        let mut levels = Vec::new();
        let mut after = None;
        while let Some(e) = eng.find_by_classname(after, "beam") {
            after = Some(e);
            levels.push(eng.ent(e).unwrap().renderamt);
        }
        assert!(levels.iter().max().unwrap() > levels.iter().min().unwrap());
    });
    b.step(80);
    b.run(|_, eng| {
        assert_eq!(
            count_class(eng, "beam"),
            0,
            "the beams are removed after 3 s"
        )
    });
    // Quiet after it ended: no new beams without another use.
    b.step(50);
    b.run(|_, eng| assert_eq!(count_class(eng, "beam"), 0));
}
