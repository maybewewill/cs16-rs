//! Batch B9 behavioural regression tests pinned against retail CS 1.6 Build 10210
//! (`mp.dll`, `hw.dll`, `swds.dll`):
//! - GAP-070: shield carrier drops ONLY `weapon_shield`, never both shield and pistol (`mp.dll 0x1009b500`).
//! - GAP-072: `jointeam 5` emits `#All_Teams_Full` (`mp.dll 0x10065ebe`); `choose_spectator` sends
//!   `Money(0)` only and no `Account` broadcast (`mp.dll 0x10066322`, sub-claim 2 INVALID).
//! - GAP-075: `CheckGameOver` bot-only servers change after `mp_chattime` (`UTIL_HumansInGame`,
//!   `mp.dll 0x1008bb8b`) and `ChangeLevel` dynamically reloads changed `mapcyclefile` (`0x10085d92`).
//! - GAP-083: scripted map-placed `weapon_c4` (`detonatedelay`, `detonatetarget`, `defusetarget`,
//!   `Spawn` with `targetname`, `Use` planting for player 1, and `PrimaryAttack` `pev->speed`
//!   override, `mp.dll 0x10003350`, `0x100039d0`, `0x10003a90`, `0x100036a7`).
//! - GAP-242: `client_kill` exact `"Can't suicide -- already dead!\n"` (`hw.dll 0x102be080` /
//!   `swds.dll 0x102b6d90`), edict `v.health` check, and observer/`!in_play` guard before arming
//!   `next_suicide_time` (`mp.dll 0x10063461..0x1006348a`).
//! - GAP-277: `trigger_counter` (`mp.dll 0x100b4e70` / `0x100b2690`): `"count" "0"` -> `2`,
//!   no `center_print` spam, decrement happens before `ActivateMultiTrigger` master check.
//! - GAP-278: `target_cdaudio` `"radius"` proximity `Think` (`mp.dll 0x100b53e0`) and `-1..=30`
//!   track bounds (`mp.dll 0x100b41a0`).
//! - GAP-279: `trigger_changetarget` mutates only the first matching entity (`mp.dll 0x100b5f7d`).
//! - GAP-290: global `FireTargets` hooks `"game_playerjoin"`, `"game_playerspawn"`,
//!   `"game_playerdie"`, `"game_playerkill"`, and `"game_playerleave"` (`mp.dll 0x100a3d0e`,
//!   `0x100a3d49`, `0x1008984d`, `0x10089ae1`, `0x100871f7`).
//! - Non-audit ZBot follow-up integration: teammate killed in LOS triggers surviving bot's hurry
//!   timer (`mp.dll 0x1001dfe6..0x1001e08e`).

#![forbid(unsafe_code)]

mod common;

use common::{Bench, Rig, command, entity, spawns, stub_spawns};
use cs_cvar::CVarRegistry;
use cs_engine::consts::{EF_NODRAW, FL_ONGROUND, MOVETYPE_NONE, SOLID_NOT};
use cs_engine::{EdictId, GameDll, Server, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_game::entity::{DispatchEvent, UseType};
use cs_game::observer::{OBS_NONE, OBS_ROAMING};
use cs_game::player::{Team, dmg};
use cs_game::targets::fire_targets;
use cs_game::weapons::WeaponId;
use cs_probe::ProbeClient;
use cs_proto48::delta::{DeltaRegistry, GoldSrcUserCmd};
use cs_proto48::messages::SvcMessage;
use cs_proto48::usermsg::CsUserMsg;
use cs_sim::pm::consts::IN_ATTACK;
use cs_transport::{LoopbackEndpoint, LoopbackHub};
use cs_vfs::Vfs;
use glam::Vec3;

fn setup_bench(extra: Vec<cs_assets::bsp::Entity>, max_clients: u8) -> Bench {
    let mut ents = spawns(4, 4);
    ents.extend(extra);
    let mut b = Bench::stub_slots(ents, max_clients);
    b.server.console_command("mp_freezetime 0");
    b.step(1);
    b
}

fn step_all(b: &mut Bench, others: &mut [&mut ProbeClient<LoopbackEndpoint>], frames: usize) {
    for _ in 0..frames {
        b.probe.pump(b.now);
        for p in others.iter_mut() {
            p.pump(b.now);
        }
        b.now = ((b.now / 0.01).round() + 1.0) * 0.01;
        b.server.frame(&mut b.hub, b.now);
    }
}

#[test]
fn gap_070_shield_carrier_drops_only_shield_not_pistol_on_death() {
    let extra = vec![entity(&[
        ("classname", "weapon_shield"),
        ("origin", "100 0 0"),
    ])];
    let mut b = setup_bench(extra, 4);
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        assert!(game.test_give_named_item(eng, 0, "weapon_usp"));
        let shield = eng
            .find_by_classname(None, "weapon_shield")
            .expect("map weapon_shield");
        let p0 = eng.client_edict(0);
        game.touch(eng, shield, p0);
        assert!(game.state().players[0].as_ref().unwrap().owns_shield);
        assert!(game.carried_weapons(0).contains(&WeaponId::Usp));
        assert!(
            eng.find_by_classname(None, "weapon_shield").is_none(),
            "world weapon_shield must be consumed on pickup"
        );
    });
    // Kill the shield carrier and step past PlayerDeathThink so PackDeadPlayerItems runs.
    b.run(|game, eng| {
        assert!(!game.damage_player(eng, 0, None, 200.0, dmg::BULLET));
        assert!(!game.state().players[0].as_ref().unwrap().alive);
    });
    b.step(20);
    b.run(|game, eng| {
        let mut shields = 0usize;
        let mut cursor = None;
        while let Some(id) = eng.find_by_classname(cursor, "weapon_shield") {
            shields += 1;
            cursor = Some(id);
        }
        let mut boxes = 0usize;
        let mut cursor = None;
        while let Some(id) = eng.find_by_classname(cursor, "weaponbox") {
            boxes += 1;
            cursor = Some(id);
        }
        assert_eq!(shields, 1, "shield carrier must drop weapon_shield on death");
        assert_eq!(
            boxes, 0,
            "retail PackDeadPlayerItems (mp.dll 0x1009b500..0x1009b544) skips pistol weaponbox when shield was dropped"
        );
        let p0 = game.state().players[0].as_ref().unwrap();
        assert!(!p0.owns_shield);
        assert!(game.carried_weapons(0).is_empty());
    });

    // Control: a dead player WITHOUT a shield DOES drop their pistol in a weaponbox.
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        assert!(game.test_give_named_item(eng, 0, "weapon_deagle"));
        assert!(!game.state().players[0].as_ref().unwrap().owns_shield);
        assert!(!game.damage_player(eng, 0, None, 200.0, dmg::BULLET));
        assert!(!game.state().players[0].as_ref().unwrap().alive);
    });
    b.step(20);
    b.run(|_, eng| {
        let wb = eng.find_by_classname(None, "weaponbox");
        assert!(
            wb.is_some(),
            "non-shield player must still drop their pistol in a weaponbox on death"
        );
    });
}

#[test]
fn gap_242_client_kill_prints_already_dead_checks_edict_health_and_orders_lockout() {
    let mut b = setup_bench(Vec::new(), 2);
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
    });
    b.step(2);

    // 1. Edict `v.health <= 0.0` (even if `p.health` is desynced positive) refuses kill and
    // prints Build 10210 `"Can't suicide -- already dead!\n"` (not HL1 `"allready"`).
    b.probe.clear_messages();
    b.run(|game, eng| {
        let id = eng.client_edict(0);
        game.state_mut().players[0].as_mut().unwrap().health = 100.0;
        eng.ent_mut(id).unwrap().health = 0.0;
    });
    command(&mut b, 0, "kill");
    b.step(2);
    let prints: Vec<String> = b
        .probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::Print(s) => Some(s.clone()),
            _ => None,
        })
        .collect();
    assert!(
        prints
            .iter()
            .any(|s| s == "Can't suicide -- already dead!\n"),
        "expected exact retail Build 10210 message, got {prints:?}"
    );
    assert!(
        !prints.iter().any(|s| s.contains("allready")),
        "must not emit typo 'allready', got {prints:?}"
    );
    b.run(|game, _| {
        assert!(
            game.state().players[0].as_ref().unwrap().alive,
            "v.health <= 0 check must abort before killing"
        );
    });

    // 2. Observer (`iuser1 != OBS_NONE`) refusal must NOT arm the 1 s `next_suicide_time` lockout.
    b.run(|game, eng| {
        let id = eng.client_edict(0);
        eng.ent_mut(id).unwrap().health = 100.0;
        eng.ent_mut(id).unwrap().iuser1 = OBS_ROAMING;
        game.client_command(eng, 0, &["kill".to_string()]);
        assert!(
            game.state().players[0].as_ref().unwrap().alive,
            "observer must not suicide"
        );
        // Clear observer flag on the very same timestamp: kill must now succeed immediately.
        eng.ent_mut(id).unwrap().iuser1 = OBS_NONE;
        game.client_command(eng, 0, &["kill".to_string()]);
        assert!(
            !game.state().players[0].as_ref().unwrap().alive,
            "observer refusal must not have armed the 1s next_suicide_time lockout"
        );
    });

    // 3. After a genuine suicide, a second suicide within 1 s IS blocked by `next_suicide_time`.
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        game.client_command(eng, 0, &["kill".to_string()]);
        assert!(
            game.state().players[0].as_ref().unwrap().alive,
            "1s suicide lockout must block an immediate second suicide"
        );
    });
    b.step(120); // > 1.0 s
    b.run(|game, eng| {
        game.client_command(eng, 0, &["kill".to_string()]);
        assert!(
            !game.state().players[0].as_ref().unwrap().alive,
            "suicide must succeed once the 1s lockout expires"
        );
    });
}

#[test]
fn gap_072_auto_select_full_teams_prints_all_teams_full_and_spectator_matches_retail() {
    // 1 CT spawn + 1 T spawn so both teams fill at 1 player each.
    let ents = vec![
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
        entity(&[
            ("classname", "info_player_deathmatch"),
            ("origin", "200 0 36"),
        ]),
    ];
    let mut b = Bench::stub_slots(ents, 4);
    b.server.console_command("mp_freezetime 0");
    b.server.console_command("allow_spectators 1");
    let mut p1 = b.add_probe("P1");
    let mut p2 = b.add_probe("P2");
    step_all(&mut b, &mut [&mut p1, &mut p2], 5);

    // Put slot 1 on T and slot 2 on CT so both 1-spawn teams are full.
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 1, Team::Terrorist, 1));
        assert!(game.spawn_player(eng, 2, Team::Ct, 1));
    });
    step_all(&mut b, &mut [&mut p1, &mut p2], 3);
    b.probe.clear_messages();

    // Slot 0 chooses auto-select (`jointeam 5`) -> both teams full -> `#All_Teams_Full`.
    command(&mut b, 0, "jointeam 5");
    step_all(&mut b, &mut [&mut p1, &mut p2], 3);
    let saw_all_full = b.probe.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::UserMsg {
                decoded: CsUserMsg::TextMsg { dest: 4, message, .. },
                ..
            } if message == "#All_Teams_Full"
        )
    });
    assert!(
        saw_all_full,
        "jointeam 5 when both teams are full must emit HUD_PRINTCENTER #All_Teams_Full (mp.dll 0x10065ebe)"
    );
    b.run(|game, _| {
        assert_eq!(
            game.state().players[0].as_ref().unwrap().team,
            Team::Unassigned
        );
    });

    // Sub-claim 2 retail pin (mp.dll 0x10066322..0x1006647a): switching a dead CT to spectator
    // clears their money via `Money(0)` to themselves and does NOT emit `Account` to others.
    b.run(|game, eng| {
        game.state_mut().players[2].as_mut().unwrap().money = 5000;
        assert!(!game.damage_player(eng, 2, None, 200.0, dmg::BULLET));
        assert!(!game.state().players[2].as_ref().unwrap().alive);
    });
    step_all(&mut b, &mut [&mut p1, &mut p2], 5);
    b.probe.clear_messages();
    p2.clear_messages();
    b.run(|game, eng| {
        game.client_command(eng, 2, &["jointeam".to_string(), "6".to_string()]);
    });
    step_all(&mut b, &mut [&mut p1, &mut p2], 5);

    b.run(|game, _| {
        let pl2 = game.state().players[2].as_ref().unwrap();
        assert_eq!(pl2.team, Team::Spectator);
        assert_eq!(pl2.money, 0);
    });
    let p2_got_money_zero = p2.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::UserMsg {
                decoded: CsUserMsg::Money { amount: 0, .. },
                ..
            }
        )
    });
    assert!(p2_got_money_zero, "spectator must receive Money(0)");
    let p0_got_account = b.probe.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::UserMsg {
                decoded: CsUserMsg::Account { player_id: 3, .. },
                ..
            }
        )
    });
    assert!(
        !p0_got_account,
        "retail mp.dll ChooseSpectator (0x10066322..0x1006647a) never sends gmsgAccount"
    );
}

#[test]
fn gap_075_check_game_over_bot_only_advances_after_chattime_and_reloads_mapcyclefile() {
    let vfs = Vfs::from_memory([
        ("maps/de_alpha.bsp".to_string(), b"stub".to_vec()),
        ("maps/de_beta.bsp".to_string(), b"stub".to_vec()),
        ("cycle_a.txt".to_string(), b"de_alpha\n".to_vec()),
        ("cycle_b.txt".to_string(), b"de_beta\n".to_vec()),
    ]);

    // Build a bot-only server (NO human players connected!) with mp_chattime=2 and mp_timelimit=0.05 (3 s).
    let map = ServerMap::stub_with_entities("b9_over", stub_spawns());
    let mut cvars = CVarRegistry::new_with_defaults();
    cvars.set("mp_freezetime", "0");
    cvars.set("mp_chattime", "2");
    cvars.set("mp_timelimit", "0.05");
    cvars.set("mapcyclefile", "cycle_a.txt");
    let mut game = CsGame::new();
    game.load_bot_assets(&vfs);
    let rig = Rig {
        game,
        actions: Vec::new(),
        precache_events: Vec::new(),
    };
    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        map,
        rig,
        DeltaRegistry::cs16_default(),
        cvars,
    );
    let mut hub = LoopbackHub::new();

    // Add 1 bot via `bot_add_ct` (no humans in game!).
    server.console_command("bot_add_ct");
    let mut t = 0.0_f64;
    let mut step_server = |srv: &mut Server<Rig>, hub: &mut LoopbackHub, n: usize| {
        for _ in 0..n {
            t += 0.05;
            srv.frame(hub, t);
        }
    };
    step_server(&mut server, &mut hub, 5);
    assert!(
        server
            .game()
            .game
            .state()
            .players
            .iter()
            .any(Option::is_some),
        "bot must be connected"
    );

    // Switch `mapcyclefile` dynamically BEFORE intermission triggers `ChangeLevel`.
    server.console_command("mapcyclefile cycle_b.txt");

    // Advance past mp_timelimit (3 s) so `GoToIntermission` fires.
    step_server(&mut server, &mut hub, 70); // +3.5 s (t = 3.75 s)
    assert!(
        server.game().game.state().rules.game_over(),
        "timelimit must trigger game_over"
    );
    // Still inside `mp_chattime` (2 s): no map change requested yet.
    assert_eq!(server.take_pending_change_level(), None);

    // Advance past `mp_chattime` (2.75 s more, total < 7 s, far below 120 s MAX_INTERMISSION_TIME).
    step_server(&mut server, &mut hub, 55); // +2.75 s (t = 6.5 s)
    assert_eq!(
        server.take_pending_change_level().as_deref(),
        Some("de_beta"),
        "bot-only server must change map right after mp_chattime using dynamically reloaded mapcyclefile"
    );

    // Contrast: with a human player connected and no button pressed, `CheckGameOver` waits past `mp_chattime`.
    let mut b = setup_bench(Vec::new(), 4);
    b.server.console_command("mp_chattime 2");
    b.server.console_command("mp_timelimit 0.05");
    b.step(350); // +3.5 s -> enters intermission at ~3.0 s
    assert!(
        b.server.game().game.state().rules.game_over(),
        "human server must also enter game_over on timelimit"
    );
    b.step(300); // +3.0 s (> mp_chattime=2, < 120 s MAX_INTERMISSION_TIME)
    assert_eq!(
        b.server.take_pending_change_level(),
        None,
        "with a human in game and no button press, intermission must NOT end right after mp_chattime"
    );
}

#[test]
fn gap_083_scripted_weapon_c4_keyvalues_spawn_use_and_primary_attack_delay() {
    let ents = vec![
        entity(&[
            ("classname", "weapon_c4"),
            ("targetname", "script_c4"),
            ("origin", "120 0 16"),
            ("detonatedelay", "12"),
            ("detonatetarget", "boom_target"),
            ("defusetarget", "defuse_target"),
        ]),
        entity(&[
            ("classname", "func_bomb_target"),
            ("targetname", "site_a"),
            ("origin", "0 0 36"),
            ("mins", "-64 -64 -64"),
            ("maxs", "64 64 64"),
        ]),
    ];
    let mut b = setup_bench(ents, 4);

    // 1. Scripted `weapon_c4` with `targetname` spawns hidden (`EF_NODRAW`, `SOLID_NOT`,
    // `MOVETYPE_NONE`), `body = 3`, `speed = 12`, `target = "defuse_target"`.
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Terrorist, 1));
        let c4_id = eng
            .find_by_classname(None, "weapon_c4")
            .expect("scripted weapon_c4");
        let v = eng.ent(c4_id).unwrap();
        assert_ne!(v.effects & EF_NODRAW, 0, "targetname C4 must set EF_NODRAW");
        assert_eq!(v.solid, SOLID_NOT);
        assert_eq!(v.movetype, MOVETYPE_NONE);
        assert_eq!(v.body, 3);
        assert_eq!(v.speed, 12.0);
        assert_eq!(v.target, "defuse_target");

        // Pre-seed player 0's `cur_bomb_target` so we verify `CC4::Use` saves/zeroes/restores it.
        let site = eng.find_by_classname(None, "func_bomb_target").unwrap();
        game.state_mut().players[0]
            .as_mut()
            .unwrap()
            .cur_bomb_target = Some(site);

        // Trigger the scripted C4 (`CC4::Use`, mp.dll 0x10003a90..0x10003bea).
        fire_targets(
            game.state_mut(),
            eng,
            "script_c4",
            Some(eng.client_edict(0)),
            Some(eng.client_edict(0)),
            UseType::Toggle,
            0.0,
        );

        assert!(
            eng.find_by_classname(None, "weapon_c4").is_none(),
            "CC4::Use must remove the weapon_c4 entity"
        );
        assert_eq!(
            game.state().rules.c4_timer,
            12,
            "CC4::Use must override m_iC4Timer from detonatedelay (pev->speed)"
        );
        assert_eq!(
            game.state().players[0].as_ref().unwrap().cur_bomb_target,
            Some(site),
            "CC4::Use must restore player 1's cur_bomb_target"
        );

        let bomb_id = eng
            .find_by_classname(None, "grenade")
            .expect("CC4::Use must spawn planted grenade C4");
        let bv = eng.ent(bomb_id).unwrap();
        assert_eq!(bv.owner, Some(eng.client_edict(0)));
        assert_eq!(bv.target, "defuse_target");
        let ent_priv = eng
            .private::<Box<dyn cs_game::entity::GameEntity>>(bomb_id)
            .unwrap();
        assert!(ent_priv.is_planted_live_c4());
        assert_eq!(ent_priv.c4_detonate_target(), Some("boom_target"));
        let blow = ent_priv.c4_blow_time().unwrap();
        assert!(
            (blow - (eng.time() as f32 + 12.0)).abs() < 0.25,
            "planted bomb blow time must reflect detonatedelay=12 (got {blow}, now={})",
            eng.time()
        );
    });

    // 2. Un-named map-placed `weapon_c4` with `"detonatedelay" "17"` carries `speed = 17.0` on
    // pickup and overrides `m_iC4Timer` inside `CC4::PrimaryAttack` (mp.dll 0x100036a7).
    let ents2 = vec![
        entity(&[
            ("classname", "weapon_c4"),
            ("origin", "100 0 0"),
            ("detonatedelay", "17"),
        ]),
        entity(&[("classname", "func_bomb_target"), ("origin", "0 0 0")]),
    ];
    let mut b2 = setup_bench(ents2, 2);
    b2.probe.suppress_moves(true);
    // Let `WorldWeapon::think` materialize the un-named `weapon_c4` (on a stub map without a
    // floor brush, freeze toss physics and set `FL_ONGROUND` so `FallThink` runs `Materialize`).
    b2.run(|_, eng| {
        eng.set_cvar("sv_gravity", "0");
        let c4_ent = eng
            .find_by_classname(None, "weapon_c4")
            .expect("un-named map weapon_c4");
        let now = eng.time();
        let v = eng.ent_mut(c4_ent).unwrap();
        v.movetype = MOVETYPE_NONE;
        v.flags |= FL_ONGROUND;
        v.nextthink = now + 0.01;
    });
    b2.step(5);
    let site2 = b2.run(|game, eng| {
        game.end_freeze_period(eng);
        assert!(game.spawn_player(eng, 0, Team::Terrorist, 1));
        let c4_ent = eng
            .find_by_classname(None, "weapon_c4")
            .expect("materialized map weapon_c4");
        assert_eq!(
            eng.ent(c4_ent).unwrap().solid,
            cs_engine::consts::SOLID_TRIGGER
        );
        let p0 = eng.client_edict(0);
        // Touch the world `weapon_c4` to pick it up, preserving `detonatedelay = 17`.
        game.touch(eng, c4_ent, p0);
        assert!(
            game.carried_weapons(0).contains(&WeaponId::C4),
            "player must pick up un-named map weapon_c4"
        );
        // Retail `CBombTarget::BombTargetTouch` checks `m_bHasC4` (normally set by `GiveC4` /
        // `CWeaponBox::Touch` / `CHalfLifeTraining::PlayerSpawn`).
        game.state_mut().players[0].as_mut().unwrap().has_c4 = true;
        if !game.select_weapon(eng, 0, WeaponId::C4) {
            assert_eq!(game.player_weapon_state(0).unwrap().2, Some(WeaponId::C4));
        }
        assert_eq!(game.weapon_mut(0, WeaponId::C4).unwrap().speed, 17.0);
        game.set_next_attack(0, 0.0);
        game.weapon_mut(0, WeaponId::C4)
            .unwrap()
            .next_primary_attack = 0.0;
        let site = eng.find_by_classname(None, "func_bomb_target").unwrap();
        eng.set_size(site, Vec3::splat(-150.0), Vec3::splat(150.0));
        eng.set_origin(site, Vec3::ZERO);
        eng.set_origin(p0, Vec3::ZERO);
        eng.ent_mut(p0).unwrap().flags |= FL_ONGROUND;
        site
    });
    // Let `HandleSignals` (runs every 0.5 s in PostThink) latch `SIGNAL_BOMB` from touching `site2`.
    for _ in 0..60 {
        b2.run(move |game, eng| {
            let p0 = eng.client_edict(0);
            let cmd = GoldSrcUserCmd {
                msec: 10,
                buttons: 0,
                ..GoldSrcUserCmd::default()
            };
            eng.ent_mut(p0).unwrap().button = 0;
            game.run_usercmd(eng, 0, &cmd, 0);
            eng.ent_mut(p0).unwrap().flags |= FL_ONGROUND;
            game.touch(eng, site2, p0);
            game.post_usercmd(eng, 0, &cmd);
        });
    }
    // Hold IN_ATTACK inside `func_bomb_target` for > 3.0 s so C4 plants.
    for _ in 0..360 {
        let planted = b2.run(move |game, eng| {
            let p0 = eng.client_edict(0);
            let cmd = GoldSrcUserCmd {
                msec: 10,
                buttons: IN_ATTACK as u16,
                ..GoldSrcUserCmd::default()
            };
            eng.ent_mut(p0).unwrap().button = i32::from(IN_ATTACK as u16);
            game.run_usercmd(eng, 0, &cmd, 0);
            eng.ent_mut(p0).unwrap().flags |= FL_ONGROUND;
            game.touch(eng, site2, p0);
            game.post_usercmd(eng, 0, &cmd);
            eng.find_by_classname(None, "grenade").is_some()
        });
        if planted {
            break;
        }
    }
    b2.run(|game, eng| {
        assert!(
            eng.find_by_classname(None, "grenade").is_some(),
            "carried C4 must plant"
        );
        assert_eq!(
            game.state().rules.c4_timer,
            17,
            "CC4::PrimaryAttack must override m_iC4Timer from pev->speed"
        );
    });
}

#[test]
fn gap_277_trigger_counter_count_zero_defaults_to_two_no_center_print_and_master_order() {
    let ents = vec![
        entity(&[("classname", "test_target"), ("targetname", "out_zero")]),
        entity(&[
            ("classname", "trigger_counter"),
            ("targetname", "cnt_zero"),
            ("count", "0"),
            ("target", "out_zero"),
            // spawnflags = 0 (SF_COUNT_NOMESSAGE NOT set): retail STILL never center_prints!
        ]),
        entity(&[("classname", "test_target"), ("targetname", "out_master")]),
        entity(&[("classname", "multisource"), ("targetname", "ms_gate")]),
        entity(&[
            ("classname", "trigger_counter"),
            ("targetname", "cnt_master"),
            ("count", "2"),
            ("master", "ms_gate"),
            ("target", "out_master"),
        ]),
        entity(&[("classname", "test_target"), ("targetname", "out_locked")]),
        entity(&[("classname", "multisource"), ("targetname", "ms_locked")]),
        entity(&[
            ("classname", "trigger_counter"),
            ("targetname", "cnt_locked"),
            ("count", "1"),
            ("master", "ms_locked"),
            ("target", "out_locked"),
        ]),
        entity(&[
            ("classname", "func_button"),
            ("targetname", "btn_gate"),
            ("target", "ms_gate"),
        ]),
        entity(&[
            ("classname", "func_button"),
            ("targetname", "btn_locked"),
            ("target", "ms_locked"),
        ]),
    ];
    let mut b = setup_bench(ents, 2);
    b.step(20); // let MultiSource post-spawn Register think run
    b.probe.clear_messages();

    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        game.state_mut().dispatch_log.clear();

        // 1. `"count" "0"` defaults to 2 (mp.dll 0x100b4e70), NOT 1.
        fire_targets(
            game.state_mut(),
            eng,
            "cnt_zero",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert!(
            game.state().dispatch_log.is_empty(),
            "count=0 must default to 2 so the 1st use does NOT fire"
        );
        fire_targets(
            game.state_mut(),
            eng,
            "cnt_zero",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(
            game.state().dispatch_log.len(),
            1,
            "count=0 (default 2) must fire on the 2nd use"
        );

        // 2. Master check order: use #1 while `ms_gate` is locked STILL decrements 2 -> 1!
        game.state_mut().dispatch_log.clear();
        fire_targets(
            game.state_mut(),
            eng,
            "cnt_master",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert!(game.state().dispatch_log.is_empty());
        // Unlock `ms_gate` by using it from its registered input (`btn_gate`).
        let btn_gate = eng.find_by_classname(None, "func_button").unwrap();
        fire_targets(
            game.state_mut(),
            eng,
            "ms_gate",
            Some(p0),
            Some(btn_gate),
            UseType::On,
            0.0,
        );
        // Use #2 now reaches 0 with master unlocked -> fires immediately (proving use #1 decremented!).
        fire_targets(
            game.state_mut(),
            eng,
            "cnt_master",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert_eq!(
            game.state().dispatch_log.len(),
            1,
            "locked master must not block decrementing before reaching 0"
        );

        // 3. When hitting 0 while master IS locked, counter decrements to 0 and master blocks fire;
        // unlocking later and using again hits -1 (< 0) and does NOT fire.
        game.state_mut().dispatch_log.clear();
        fire_targets(
            game.state_mut(),
            eng,
            "cnt_locked",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert!(game.state().dispatch_log.is_empty());
        let btn_locked = eng
            .find_by_classname(Some(btn_gate), "func_button")
            .unwrap();
        fire_targets(
            game.state_mut(),
            eng,
            "ms_locked",
            Some(p0),
            Some(btn_locked),
            UseType::On,
            0.0,
        );
        fire_targets(
            game.state_mut(),
            eng,
            "cnt_locked",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        assert!(
            game.state().dispatch_log.is_empty(),
            "counter that already hit 0 while master was locked must not fire on subsequent uses"
        );
    });

    // 4. Zero `CenterPrint` / Quake `"more to go..."` / `"Sequence completed!"` messages sent to player!
    b.step(2);
    let saw_center = b.probe.messages().iter().any(|m| {
        matches!(m, SvcMessage::CenterPrint(_))
            || matches!(
                m,
                SvcMessage::UserMsg {
                    decoded: CsUserMsg::TextMsg { message, .. },
                    ..
                } if message.contains("more to go") || message.contains("Sequence completed")
            )
    });
    assert!(
        !saw_center,
        "retail CBaseTrigger::CounterUse (mp.dll 0x100b2690) only logs at_aiconsole, never center_prints"
    );
}

#[test]
fn gap_278_target_cdaudio_radius_think_and_track_bounds() {
    let ents = vec![
        entity(&[
            ("classname", "target_cdaudio"),
            ("targetname", "cd_prox"),
            ("origin", "400 0 36"),
            ("health", "5"),
            ("radius", "64"),
        ]),
        entity(&[
            ("classname", "target_cdaudio"),
            ("targetname", "cd_oob_hi"),
            ("health", "31"),
        ]),
        entity(&[
            ("classname", "target_cdaudio"),
            ("targetname", "cd_oob_lo"),
            ("health", "-2"),
        ]),
        entity(&[
            ("classname", "target_cdaudio"),
            ("targetname", "cd_stop"),
            ("health", "-1"),
        ]),
        entity(&[
            ("classname", "target_cdaudio"),
            ("targetname", "cd_max"),
            ("health", "30"),
        ]),
    ];
    let mut b = setup_bench(ents, 2);
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        assert!(game.place_player(eng, 0, Vec3::new(0.0, 0.0, 36.0)));
    });
    b.probe.clear_messages();

    let stuffed = |b: &Bench| -> Vec<String> {
        b.probe
            .messages()
            .iter()
            .filter_map(|m| match m {
                SvcMessage::StuffText(s) if s.starts_with("cd ") => Some(s.clone()),
                _ => None,
            })
            .collect()
    };

    // 1. Out-of-range tracks (31, -2) must NOT emit any `cd` stufftext (mp.dll 0x100b41c2).
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "cd_oob_hi",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        fire_targets(
            game.state_mut(),
            eng,
            "cd_oob_lo",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
    });
    b.step(2);
    assert!(
        stuffed(&b).is_empty(),
        "out-of-bounds CD tracks (31, -2) must emit nothing, got {:?}",
        stuffed(&b)
    );

    // 2. Valid boundary tracks: -1 -> `"cd stop\n"`, 30 -> `"cd play  30\n"`.
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "cd_stop",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        fire_targets(
            game.state_mut(),
            eng,
            "cd_max",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
    });
    b.step(2);
    assert_eq!(
        stuffed(&b),
        vec!["cd stop\n".to_string(), "cd play  30\n".to_string()]
    );

    // 3. `target_cdaudio` with `radius = 64` at (400, 0, 36): player at (0, 0, 36) does NOT trigger
    // after 1.6 s of thinks; moving player inside radius (380, 0, 36) triggers within 0.6 s and
    // removes the entity (mp.dll 0x100b53e0..0x100b54a8).
    b.probe.clear_messages();
    b.step(160); // 1.6 s while player is 400 u away
    assert!(
        stuffed(&b).is_empty(),
        "target_cdaudio must not trigger outside radius"
    );
    b.run(|game, eng| {
        assert!(game.place_player(eng, 0, Vec3::new(380.0, 0.0, 36.0)));
    });
    b.step(60); // 0.6 s (> 0.5 s think interval)
    assert_eq!(
        stuffed(&b),
        vec!["cd play   5\n".to_string()],
        "target_cdaudio radius Think must trigger PlayCDTrack when player 1 enters radius"
    );
    b.run(|_, eng| {
        assert!(
            eng.find_by_classname(None, "target_cdaudio").is_none(),
            "target_cdaudio must remove itself after playing"
        );
    });
}

#[test]
fn gap_279_trigger_changetarget_mutates_only_first_matching_entity() {
    let ents = vec![
        entity(&[
            ("classname", "trigger_relay"),
            ("targetname", "dup_relay"),
            ("target", "old_dest"),
        ]),
        entity(&[
            ("classname", "trigger_relay"),
            ("targetname", "dup_relay"),
            ("target", "old_dest"),
        ]),
        entity(&[
            ("classname", "trigger_changetarget"),
            ("targetname", "chg_first"),
            ("target", "dup_relay"),
            ("m_iszNewTarget", "new_dest"),
        ]),
    ];
    let mut b = setup_bench(ents, 2);
    b.run(|game, eng| {
        let first = eng.find_by_classname(None, "trigger_relay").unwrap();
        let second = eng.find_by_classname(Some(first), "trigger_relay").unwrap();
        assert_ne!(first, second);

        let p0 = eng.client_edict(0);
        fire_targets(
            game.state_mut(),
            eng,
            "chg_first",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );

        assert_eq!(
            eng.ent(first).unwrap().target,
            "new_dest",
            "first matching entity must be retargeted"
        );
        assert_eq!(
            eng.ent(second).unwrap().target,
            "old_dest",
            "retail CChangeTarget::Use (mp.dll 0x100b5f7d) mutates only the first match"
        );
    });
}

#[test]
fn gap_290_global_game_player_fire_targets_join_spawn_die_kill_leave() {
    let ents = vec![
        entity(&[
            ("classname", "test_target"),
            ("targetname", "game_playerjoin"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "game_playerspawn"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "game_playerdie"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "game_playerkill"),
        ]),
        entity(&[
            ("classname", "test_target"),
            ("targetname", "game_playerleave"),
        ]),
    ];
    let mut b = setup_bench(ents, 4);
    let mut p1 = b.add_probe("Victim");
    b.step_both(&mut p1, 5);

    // Identify the 5 test_target edicts by targetname.
    let (e_join, e_spawn, e_die, e_kill, e_leave) = b.run(|_, eng| {
        let find = |name: &str| {
            let mut cur = None;
            while let Some(id) = eng.find_by_classname(cur, "test_target") {
                if eng.ent(id).is_some_and(|v| v.targetname == name) {
                    return id;
                }
                cur = Some(id);
            }
            panic!("missing {name}");
        };
        (
            find("game_playerjoin"),
            find("game_playerspawn"),
            find("game_playerdie"),
            find("game_playerkill"),
            find("game_playerleave"),
        )
    });

    fn count_uses(log: &[DispatchEvent], target_id: EdictId, activator: EdictId) -> usize {
        log.iter()
            .filter(|ev| {
                matches!(
                    ev,
                    DispatchEvent::Use { id, activator: act, .. }
                    if *id == target_id && *act == Some(activator)
                )
            })
            .count()
    }

    // 1. First entry: both `game_playerjoin` and `game_playerspawn` fire for slot 0 and slot 1.
    let (ed0, ed1) = b.run(move |game, eng| {
        let ed0 = eng.client_edict(0);
        let ed1 = eng.client_edict(1);
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_join, ed0),
            1,
            "game_playerjoin must fire once on slot 0 first HUD init"
        );
        assert!(
            count_uses(&game.state().dispatch_log, e_spawn, ed0) >= 1,
            "game_playerspawn must fire on slot 0 HUD init"
        );
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_join, ed1),
            1,
            "game_playerjoin must fire once on slot 1 first HUD init"
        );
        (ed0, ed1)
    });

    // 2. Respawn: `game_playerspawn` fires again, `game_playerjoin` does NOT fire again.
    b.run(|game, eng| {
        game.state_mut().dispatch_log.clear();
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        assert!(game.spawn_player(eng, 1, Team::Terrorist, 1));
    });
    b.step_both(&mut p1, 5);
    b.run(move |game, _| {
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_join, ed0),
            0,
            "game_playerjoin must NOT refire on subsequent respawns"
        );
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_spawn, ed0),
            1,
            "game_playerspawn must fire on respawn"
        );
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_spawn, ed1),
            1,
            "game_playerspawn must fire for slot 1 on respawn"
        );
    });

    // 3. Player 0 kills player 1 -> `game_playerdie` (victim=ed1) + `game_playerkill` (killer=ed0).
    b.run(move |game, eng| {
        game.state_mut().dispatch_log.clear();
        assert!(!game.damage_player(eng, 1, Some(0), 200.0, dmg::BULLET));
        assert!(!game.state().players[1].as_ref().unwrap().alive);
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_die, ed1),
            1,
            "game_playerdie must fire with victim as activator"
        );
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_kill, ed0),
            1,
            "game_playerkill must fire with killer as activator"
        );
    });

    // 4. Suicide: `game_playerdie` fires (activator=ed0), `game_playerkill` does NOT fire.
    b.run(move |game, eng| {
        game.state_mut().dispatch_log.clear();
        game.client_command(eng, 0, &["kill".to_string()]);
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_die, ed0),
            1,
            "game_playerdie must fire on suicide"
        );
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_kill, ed0),
            0,
            "game_playerkill must NOT fire on suicide"
        );
    });

    // 5. Disconnect: `game_playerleave` fires with departing player as activator.
    b.run(move |game, eng| {
        game.state_mut().dispatch_log.clear();
        game.client_disconnect(eng, 1);
        assert_eq!(
            count_uses(&game.state().dispatch_log, e_leave, ed1),
            1,
            "game_playerleave must fire on disconnect"
        );
    });
}

#[test]
fn zbot_teammate_killed_in_sight_triggers_hurry_timer_in_cs_game() {
    let mut b = setup_bench(Vec::new(), 6);
    b.server.console_command("bot_add_ct");
    b.server.console_command("bot_add_ct");
    b.step(10);

    // Find the two CT bot slots and put slot 0 on T.
    let (bot_a, bot_b) = b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Terrorist, 1));
        let mut bots = Vec::new();
        for s in 1..6u8 {
            if eng.is_fake_client(s) && game.state().players[usize::from(s)].is_some() {
                assert!(game.spawn_player(eng, s, Team::Ct, 1));
                bots.push(s);
            }
        }
        assert!(bots.len() >= 2, "expected 2 CT bots, got {bots:?}");
        // Place both CT bots in clear line-of-sight of each other on flat ground.
        assert!(game.place_player(eng, bots[0], Vec3::new(0.0, 0.0, 36.0)));
        assert!(game.place_player(eng, bots[1], Vec3::new(100.0, 0.0, 36.0)));
        assert!(game.place_player(eng, 0, Vec3::new(200.0, 0.0, 36.0)));
        (bots[0], bots[1])
    });

    // T (slot 0) kills CT `bot_b`: surviving CT `bot_a` has LOS and arms its 10..15 s hurry timer.
    b.run(move |game, eng| {
        let now = eng.time() as f32;
        assert!(!game.damage_player(eng, bot_b, Some(0), 200.0, dmg::BULLET));
        assert!(!game.state().players[usize::from(bot_b)].as_ref().unwrap().alive);
        let hurry_until = game.bot_hurry_until(bot_a).expect("bot_a state");
        assert!(
            hurry_until >= now + 9.99 && hurry_until <= now + 15.01,
            "surviving teammate bot in sight must hurry for 10..15 s (now={now}, hurry_until={hurry_until})"
        );
    });
}
