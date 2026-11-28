//! GAP-297: AMXX health / max speed / team writes keep the game's own player state in sync.

mod common;

use common::{Bench, join, stub_spawns};
use cs_amxx::natives::AmxxCsHooks;
use cs_game::mod_hooks;
use cs_game::player::dmg;
use cs_mod_api::TeamKind;

fn team_bench(team: u8) -> Bench {
    let mut b = Bench::stub(stub_spawns());
    b.idle_cmds = true;
    b.step(6);
    b.run(|_, eng| eng.set_cvar("sv_gravity", "0"));
    join(&mut b, 0, team, 1);
    b.step(120);
    b
}

#[test]
fn gap_297_set_user_health_reaches_the_player_state_and_zero_kills() {
    let mut b = team_bench(1);
    b.run(|game, eng| {
        // The ZP boss: 2500 HP. The game's own copy of the health follows, so the first hit
        // takes 100 off 2500 instead of resetting the player to 80.
        assert!(AmxxCsHooks::set_user_health(game, 0, eng, 2500.0));
        let me = eng.client_edict(0);
        assert_eq!(eng.ent(me).unwrap().health, 2500.0);
        assert_eq!(game.state().players[0].as_ref().unwrap().health, 2500.0);
        game.damage_player(eng, 0, None, 100.0, dmg::GENERIC);
        let p = game.state().players[0].as_ref().unwrap();
        assert!(p.alive);
        assert!(p.health > 2300.0, "health after one hit was {}", p.health);

        // 0 HP (or less) kills the living player instead of freezing a 0 HP zombie.
        assert!(AmxxCsHooks::set_user_health(game, 0, eng, 0.0));
        assert!(!game.state().players[0].as_ref().unwrap().alive);
    });
}

#[test]
fn gap_297_set_user_maxspeed_goes_through_the_override() {
    let mut b = team_bench(2);
    b.run(|game, eng| {
        assert!(AmxxCsHooks::set_user_maxspeed(game, 0, eng, 400.0));
        let p = game.state().players[0].as_ref().unwrap();
        assert_eq!(p.maxspeed_override, Some(400.0));
        let me = eng.client_edict(0);
        assert_eq!(eng.ent(me).unwrap().max_speed, 400.0);
        // A value <= 0 restores the game's speed.
        assert!(AmxxCsHooks::set_user_maxspeed(game, 0, eng, -1.0));
        assert_eq!(
            game.state().players[0].as_ref().unwrap().maxspeed_override,
            None
        );
    });
}

#[test]
fn gap_297_team_change_strips_bomb_defuser_and_vip() {
    // A terrorist with the bomb moves to the CT team: the bomb is dropped.
    let mut b = team_bench(1);
    b.run(|game, eng| {
        assert!(game.test_give_c4(eng, 0));
        assert!(game.state().players[0].as_ref().unwrap().has_c4);
        assert!(mod_hooks::set_player_team(
            game.state_mut(),
            eng,
            0,
            TeamKind::Ct,
            None
        ));
        assert!(!game.state().players[0].as_ref().unwrap().has_c4);
        assert!(
            eng.find_by_classname(None, "weaponbox").is_some(),
            "the bomb lies on the ground"
        );
    });
    // A counter-terrorist with a defuse kit and the VIP role moves to the T team.
    let mut b = team_bench(2);
    b.run(|game, eng| {
        {
            let p = game.state_mut().players[0].as_mut().unwrap();
            p.has_defuser = true;
            p.is_vip = true;
        }
        assert!(mod_hooks::set_player_team(
            game.state_mut(),
            eng,
            0,
            TeamKind::Terrorist,
            None
        ));
        let p = game.state().players[0].as_ref().unwrap();
        assert!(!p.has_defuser);
        assert!(!p.is_vip);
    });
}

#[test]
fn gap_297_set_pev_health_zero_leaves_the_player_alive_until_the_next_damage() {
    let mut b = team_bench(1);
    b.run(|game, eng| {
        // Fakemeta writes the field only: no kill, the game's copy and the edict agree.
        assert!(AmxxCsHooks::set_pev_health(game, 0, eng, 0.0));
        let me = eng.client_edict(0);
        assert_eq!(eng.ent(me).unwrap().health, 0.0);
        let p = game.state().players[0].as_ref().unwrap();
        assert!(p.alive);
        assert_eq!(p.health, 0.0);
        // The next damage finishes the player.
        game.damage_player(eng, 0, None, 1.0, dmg::GENERIC);
        assert!(!game.state().players[0].as_ref().unwrap().alive);
    });
}

#[test]
fn gap_297_set_user_health_zero_is_a_client_kill() {
    let mut b = team_bench(1);
    b.run(|game, eng| {
        assert!(AmxxCsHooks::set_user_health(game, 0, eng, 0.0));
        let p = game.state().players[0].as_ref().unwrap();
        assert!(!p.alive, "ClientKill killed the player");
    });
}
