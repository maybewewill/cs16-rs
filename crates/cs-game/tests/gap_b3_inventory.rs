//! GAP-057 (`CArmoury::ArmouryTouch` mp.dll 0x100be110), GAP-260 (`IsWeaponUseable` 0x10022980
//! consulted by `CanHavePlayerItem` 0x1007b030 and `CWeaponBox::Touch` 0x100c1270) and GAP-275
//! (`CHalfLifeMultiplay::PlayerSpawn` 0x10089c80, `CGamePlayerEquip` 0x10082d80 / 0x100837b0 /
//! 0x10082cb0): items.

mod common;

use common::{Bench, entity, spawns, stub_spawns};
use cs_engine::{EdictId, EngineApi, GameDll, ServerMap};
use cs_game::CsGame;
use cs_game::player::{ArmorType, Team};
use cs_game::weapons::WeaponId;

fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn has(game: &CsGame, slot: u8, id: WeaponId) -> bool {
    game.weapons_mask(slot)
        .is_some_and(|(mask, _)| mask & (1 << id as u32) != 0)
}

fn bench(extra: Vec<cs_assets::bsp::Entity>, teams: &[Team]) -> Bench {
    let mut map = stub_spawns();
    map.extend(extra);
    let slots = teams.len() as u8;
    let teams = teams.to_vec();
    let mut b = Bench::with_userinfo(ServerMap::stub_with_entities("test", map), slots, &[]);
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
    b
}

fn armoury(game: &mut CsGame, eng: &mut EngineApi<'_>, item: &str, count: &str) -> EdictId {
    let id = eng.create_entity("armoury_entity").expect("edict");
    eng.set_origin(id, glam::Vec3::new(0.0, 0.0, 500.0));
    assert!(game.spawn_entity(
        eng,
        id,
        "armoury_entity",
        &kv(&[("item", item), ("count", count)])
    ));
    id
}

#[test]
fn gap_057_armoury_gives_a_gun_but_not_to_the_vip_or_an_observer() {
    let mut b = bench(vec![], &[Team::Ct, Team::Ct, Team::Ct]);
    b.run(|game, eng| {
        // Slot 0 is the VIP, slot 1 an observer (`FL_SPECTATOR`), slot 2 an ordinary player.
        game.state_mut().players[0].as_mut().unwrap().is_vip = true;
        let spectator = eng.client_edict(1);
        eng.ent_mut(spectator).unwrap().flags |= cs_engine::consts::FL_SPECTATOR;
        let rack = armoury(game, eng, "4", "3"); // weapon_ak47
        game.touch(eng, rack, eng.client_edict(0));
        assert!(
            !has(game, 0, WeaponId::Ak47),
            "the VIP cannot take the rack's gun"
        );
        game.touch(eng, rack, eng.client_edict(1));
        assert!(!has(game, 1, WeaponId::Ak47), "an observer is not a player");
        game.touch(eng, rack, eng.client_edict(2));
        assert!(has(game, 2, WeaponId::Ak47), "an ordinary player takes it");
    });
}

#[test]
fn gap_057_kevlar_rack_refills_and_keeps_a_helmet_but_turns_a_plain_vest_away() {
    let mut b = bench(vec![], &[Team::Ct, Team::Ct]);
    b.run(|game, eng| {
        let rack = armoury(game, eng, "16", "5"); // ARMOURY_KEVLAR
        // A vest owner is turned away (`m_iKevlar != 1` fails).
        game.test_set_kevlar(0, ArmorType::Vest, 40.0);
        game.touch(eng, rack, eng.client_edict(0));
        let p = game.state().players[0].as_ref().unwrap();
        assert_eq!((p.kevlar, p.armor), (ArmorType::Vest, 40.0));
        // A helmet owner is not: `GiveNamedItem("item_kevlar")` refills to 100 and the helmet
        // stays (`m_iKevlar` is only set when it was 0).
        game.test_set_kevlar(1, ArmorType::VestHelm, 40.0);
        game.touch(eng, rack, eng.client_edict(1));
        let p = game.state().players[1].as_ref().unwrap();
        assert_eq!((p.kevlar, p.armor), (ArmorType::VestHelm, 100.0));
    });
}

#[test]
fn gap_260_bot_knives_only_refuses_every_gun_a_bot_is_given() {
    let mut b = Bench::with_slots(ServerMap::stub_with_entities("test", spawns(2, 2)), 6);
    let _ = b.server.console_command("mp_freezetime 0");
    let _ = b.server.console_command("bot_knives_only");
    let _ = b.server.console_command("bot_add_ct");
    b.step(150);
    let slot = b.run(|_, eng| {
        (0..eng.max_clients())
            .find(|&s| eng.is_fake_client(s))
            .expect("a bot")
    });
    b.run(move |game, eng| {
        // The spawn gear (`GiveDefaultItems`): the knife, not the pistol.
        assert!(
            has(game, slot, WeaponId::Knife),
            "the knife is always useable"
        );
        assert!(
            !has(game, slot, WeaponId::Usp),
            "bot_knives_only: no spawn pistol for a bot"
        );
        assert!(!game.test_give_named_item(eng, slot, "weapon_ak47"));
        assert!(!game.test_give_named_item(eng, slot, "weapon_hegrenade"));
        assert!(!has(game, slot, WeaponId::Ak47));
    });
    // `bot_pistols_only`: a pistol yes, a rifle no.
    let _ = b.server.console_command("bot_pistols_only");
    b.run(move |game, eng| {
        assert!(!game.test_give_named_item(eng, slot, "weapon_ak47"));
        assert!(game.test_give_named_item(eng, slot, "weapon_deagle"));
    });
    let _ = b.server.console_command("bot_snipers_only");
    b.run(move |game, eng| {
        assert!(game.test_give_named_item(eng, slot, "weapon_awp"));
    });
    let _ = b.server.console_command("bot_all_weapons");
    b.run(move |game, eng| {
        assert!(game.test_give_named_item(eng, slot, "weapon_hegrenade"));
        // A human is never refused: slot 0 is nobody here, so give it to a made-up player.
    });
}

#[test]
fn gap_260_the_restriction_is_for_bots_only() {
    let mut b = bench(vec![], &[Team::Ct]);
    let _ = b.server.console_command("bot_knives_only");
    b.run(|game, eng| {
        assert!(
            game.test_give_named_item(eng, 0, "weapon_ak47"),
            "a human takes any gun"
        );
        assert!(has(game, 0, WeaponId::Ak47));
    });
}

#[test]
fn gap_275_game_player_equip_use_only_still_replaces_the_default_items() {
    let mut b = bench(
        vec![entity(&[
            ("classname", "game_player_equip"),
            ("spawnflags", "1"), // SF_PLAYEREQUIP_USEONLY
            ("weapon_ak47", "1"),
        ])],
        &[Team::Ct],
    );
    b.run(|game, eng| {
        game.test_set_not_killed(0, false);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        assert!(
            !has(game, 0, WeaponId::Usp) && !has(game, 0, WeaponId::Knife),
            "an equip entity of any kind takes the default items away"
        );
        assert!(
            !has(game, 0, WeaponId::Ak47),
            "and a use-only one gives nothing on spawn"
        );
    });
}

#[test]
fn gap_275_game_player_equip_touch_equips_even_a_survivor_and_master_gates_it() {
    let mut b = bench(
        vec![
            entity(&[
                ("classname", "game_team_master"),
                ("targetname", "terrorists_only"),
                ("teamindex", "1"),
            ]),
            entity(&[
                ("classname", "game_player_equip"),
                ("weapon_ak47", "1"),
                ("master", "terrorists_only"),
            ]),
            entity(&[("classname", "game_player_equip"), ("weapon_deagle", "1")]),
        ],
        &[Team::Ct, Team::Terrorist],
    );
    b.run(|game, eng| {
        // A survivor (not killed since it last spawned) is equipped again; the defaults are
        // not given to it.
        for slot in 0..2u8 {
            game.test_set_not_killed(slot, true);
            let team = if slot == 0 { Team::Ct } else { Team::Terrorist };
            assert!(game.spawn_player(eng, slot, team, 0));
        }
        assert!(has(game, 0, WeaponId::Deagle) && has(game, 1, WeaponId::Deagle));
        assert!(
            !has(game, 0, WeaponId::Ak47),
            "the master says terrorists only"
        );
        assert!(has(game, 1, WeaponId::Ak47));
        assert!(
            !has(game, 0, WeaponId::Usp),
            "no defaults: equip entities exist"
        );
    });
}

#[test]
fn gap_275_the_vip_gets_the_default_items_besides_the_equip_entity() {
    let mut b = bench(
        vec![entity(&[
            ("classname", "game_player_equip"),
            ("weapon_ak47", "1"),
        ])],
        &[Team::Ct],
    );
    b.run(|game, eng| {
        game.state_mut().players[0].as_mut().unwrap().is_vip = true;
        game.test_set_not_killed(0, false);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        assert!(
            has(game, 0, WeaponId::Usp),
            "the VIP always gets the defaults"
        );
    });
}
