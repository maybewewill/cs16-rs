//! Batch B5 regression tests: GAP-054 (`listplayers`, `vote <userid>`, `votemap`), GAP-065
//! (`AllowSpec`/`ForceCam` on a mid-map cvar change), GAP-259 (`trigger_push`), GAP-080 (SG552
//! zoom speed, USP idle), GAP-088 and GAP-067.

mod common;

use common::{Bench, command, entity, spawns};
use cs_engine::GameDll;
use cs_engine::consts::{FL_BASEVELOCITY, FL_ONGROUND, MOVETYPE_NOCLIP};
use cs_game::entity::UseType;
use cs_game::player::Team;
use cs_game::targets::fire_targets;
use cs_proto48::usermsg::CsUserMsg;
use glam::Vec3;

fn setup_bench(extra_entities: Vec<cs_assets::bsp::Entity>, slots: u8) -> Bench {
    let mut map = spawns(4, 4);
    map.extend(extra_entities);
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
            // Real clients to the engine (a `userid` and a name), without a connection.
            let made = eng.create_fake_client(&format!("Bot{s}"));
            assert_eq!(made, Some(s));
            let _ = game.client_connect(eng, s);
            game.client_put_in_server(eng, s);
            eng.test_set_client_active(s, true);
        }
        game.restart_round_now(eng);
        for s in 0..slots {
            let team = if s % 2 == 0 {
                Team::Ct
            } else {
                Team::Terrorist
            };
            assert!(game.spawn_player(eng, s, team, 0));
        }
    });
    b.step(2);
    b.probe.clear_messages();
    b
}

/// The `TextMsg`s the probe (slot 0) got: (dest, message, params).
fn texts(b: &Bench) -> Vec<(u8, String, Vec<String>)> {
    b.messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::TextMsg {
                dest,
                message,
                params,
            } => Some((dest, message, params)),
            _ => None,
        })
        .collect()
}

fn said(b: &Bench, msg: &str) -> Option<(u8, Vec<String>)> {
    texts(b)
        .into_iter()
        .find(|t| t.1 == msg)
        .map(|t| (t.0, t.2))
}

fn userid(b: &mut Bench, slot: u8) -> i32 {
    b.run(move |_, eng| eng.client_userid(slot))
}

/// Lets `secs` seconds of server time pass (a frame takes at most 0.25 s of it).
fn advance(b: &mut Bench, secs: f64) {
    let until = b.now + secs;
    while b.now < until {
        b.now += 0.24;
        b.step(1);
    }
}

// ------------------------------------------------------------------------------- GAP-054

/// `ListPlayers` (mp.dll `0x100678D0`): a console line `"\n<userid> : <name>"` for each player,
/// then `"\n"`; at most one answer every 0.3 seconds (`+0x9A8`).
#[test]
fn gap_054_listplayers_prints_userid_and_name_per_player() {
    let mut b = setup_bench(vec![], 4);
    let ids: Vec<i32> = (0..4).map(|s| userid(&mut b, s)).collect();
    assert!(ids.iter().all(|&i| i > 0));
    b.probe.clear_messages();
    command(&mut b, 0, "listplayers");
    let lines: Vec<String> = texts(&b)
        .into_iter()
        .filter(|t| t.0 == 2)
        .map(|t| t.1)
        .collect();
    assert_eq!(
        lines.len(),
        5,
        "four players and the closing newline: {lines:?}"
    );
    for (s, line) in lines.iter().take(4).enumerate() {
        assert!(
            line.starts_with(&format!("\n{} : ", ids[s])),
            "{line:?} for userid {}",
            ids[s]
        );
    }
    assert_eq!(lines[4], "\n");
    // Asked again at once, nothing comes.
    b.probe.clear_messages();
    b.run(|game, eng| {
        game.client_command(eng, 0, &["listplayers".to_string()]);
    });
    b.step(1);
    assert!(texts(&b).is_empty(), "0.3 s between two listplayers");
}

/// `votemap` (`0x10061681`): refused before 3 minutes of the map, then a vote is the 1-based
/// place of the map in the cycle; each vote shows the list and the votes needed
/// (`max(2, n * ratio + 0.5)` of the players with a team); the last one needed changes the map.
#[test]
fn gap_054_votemap_locks_three_minutes_counts_places_and_changes_the_map() {
    let mut b = setup_bench(vec![], 6);
    b.run(|game, eng| {
        game.state_mut()
            .map_cycle
            .test_set_maps(&["de_dust2", "cs_office", "de_inferno"]);
        eng.set_cvar("mp_mapvoteratio", "0.5");
    });
    // The first three minutes of the map.
    command(&mut b, 0, "votemap 2");
    assert_eq!(
        said(&b, "#Cannot_Vote_Map").map(|t| t.0),
        Some(2),
        "{:?}",
        texts(&b)
    );
    assert!(b.server.take_pending_change_level().is_none());
    // Past 3 minutes.
    advance(&mut b, 200.0);
    b.probe.clear_messages();
    // Not a place of the cycle, and a name is not a place.
    for bad in ["votemap 9", "votemap cs_office", "votemap 0", "votemap 2 3"] {
        b.probe.clear_messages();
        advance(&mut b, 3.2);
        command(&mut b, 0, bad);
        assert!(
            said(&b, "#Game_votemap_usage").is_some(),
            "{bad}: {:?}",
            texts(&b)
        );
        // The list comes first: `#Votes <place> <map> <votes>`.
        assert!(
            texts(&b).iter().any(|t| t.1 == "#Votes"
                && t.2 == ["2".to_string(), "cs_office".to_string(), "0".to_string()]),
            "{bad}"
        );
    }
    b.probe.clear_messages();
    advance(&mut b, 3.2);
    command(&mut b, 0, "votemap 2");
    assert_eq!(
        said(&b, "#Game_voted_for_map").map(|t| t.1),
        Some(vec!["2".to_string()])
    );
    // 6 players * 0.5 + 0.5 = 3 votes; one is not enough.
    assert_eq!(
        said(&b, "#Game_required_votes").map(|t| t.1),
        Some(vec!["3".to_string()])
    );
    assert!(
        texts(&b).iter().any(|t| t.1 == "#Vote"
            && t.2 == ["2".to_string(), "cs_office".to_string(), "1".to_string()]),
        "one vote reads #Vote: {:?}",
        texts(&b)
    );
    // The same player has to wait 3 seconds (`m_flNextVoteTime`), after the 0.3 s of the command.
    b.probe.clear_messages();
    advance(&mut b, 0.5);
    command(&mut b, 0, "votemap 2");
    assert!(said(&b, "#Wait_3_Seconds").is_some(), "{:?}", texts(&b));
    assert!(b.server.take_pending_change_level().is_none());
    command(&mut b, 1, "votemap 2");
    assert!(b.server.take_pending_change_level().is_none());
    command(&mut b, 2, "votemap 2");
    assert_eq!(
        b.server.take_pending_change_level().as_deref(),
        Some("cs_office")
    );
}

/// `DisplayMaps` with the map being played: the vote extends `mp_timelimit` by 30 minutes and
/// the votes start over (`0x100877D0`).
#[test]
fn gap_054_voting_for_the_current_map_extends_the_time_limit() {
    let mut b = setup_bench(vec![], 4);
    b.run(|game, eng| {
        game.state_mut()
            .map_cycle
            .test_set_maps(&["test", "cs_office"]);
        eng.set_cvar("mp_mapvoteratio", "0.5");
        eng.set_cvar("mp_timelimit", "20");
    });
    advance(&mut b, 200.0);
    command(&mut b, 0, "votemap 1");
    command(&mut b, 1, "votemap 1");
    b.run(|game, eng| {
        assert_eq!(eng.cvar_f32("mp_timelimit"), 50.0);
        assert!(game.state().players[0].is_some());
    });
    assert!(b.server.take_pending_change_level().is_none());
    assert!(
        b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::TextMsg { dest: 4, message, .. } if message == "#Map_Vote_Extend"))
    );
    // The votes start over: the first player may vote again and is the only vote.
    advance(&mut b, 3.2);
    b.probe.clear_messages();
    command(&mut b, 0, "votemap 2");
    assert!(
        texts(&b).iter().any(|t| t.1 == "#Vote"
            && t.2 == ["2".to_string(), "cs_office".to_string(), "1".to_string()])
    );
    assert!(
        texts(&b)
            .iter()
            .any(|t| t.1 == "#Votes"
                && t.2 == ["1".to_string(), "test".to_string(), "0".to_string()])
    );
}

/// `vote <userid>` (`0x10061330`) and `KickVote` (`0x10067DA0`): kick votes name a player of the
/// own team by `userid`; not yourself, a team of at least 3, `team * mp_kickpercent + 0.5` votes.
#[test]
fn gap_054_vote_kicks_a_teammate_by_userid_and_checks_the_voter() {
    let mut b = setup_bench(vec![], 6);
    b.run(|_, eng| eng.set_cvar("mp_kickpercent", "0.5"));
    let id: Vec<i32> = (0..6).map(|s| userid(&mut b, s)).collect();
    // Usage: no or a bad argument shows the players, then the usage.
    for bad in ["vote", "vote 0", "vote x"] {
        b.probe.clear_messages();
        advance(&mut b, 3.2);
        command(&mut b, 0, bad);
        assert!(
            said(&b, "#Game_vote_usage").is_some(),
            "{bad}: {:?}",
            texts(&b)
        );
    }
    // Not found, with the id.
    b.probe.clear_messages();
    advance(&mut b, 3.2);
    command(&mut b, 0, "vote 9999");
    assert_eq!(
        said(&b, "#Game_vote_player_not_found").map(|t| t.1),
        Some(vec!["9999".to_string()])
    );
    // An enemy.
    b.probe.clear_messages();
    advance(&mut b, 3.2);
    command(&mut b, 0, &format!("vote {}", id[1]));
    assert!(said(&b, "#Game_vote_players_on_your_team").is_some());
    // Yourself.
    b.probe.clear_messages();
    advance(&mut b, 3.2);
    command(&mut b, 0, &format!("vote {}", id[0]));
    assert!(said(&b, "#Game_vote_not_yourself").is_some());
    // And the 3 second wait that every `vote` and `votemap` starts.
    b.probe.clear_messages();
    command(&mut b, 0, &format!("vote {}", id[2]));
    assert!(said(&b, "#Wait_3_Seconds").is_some());
    // A real vote: 3 CTs * 0.5 + 0.5 = 2 votes.
    b.probe.clear_messages();
    advance(&mut b, 3.2);
    command(&mut b, 0, &format!("vote {}", id[2]));
    assert_eq!(
        said(&b, "#Game_vote_cast").map(|t| t.1),
        Some(vec![id[2].to_string()])
    );
    assert!(b.run(|game, _| game.state().players[2].is_some()));
    b.probe.clear_messages();
    command(&mut b, 4, &format!("vote {}", id[2]));
    b.step(3);
    assert!(
        !b.run(|game, _| game.state().players[2].is_some()),
        "the second vote kicks"
    );
    assert!(b.messages().iter().any(
        |m| matches!(m, CsUserMsg::TextMsg { dest: 4, message, .. } if message == "#Game_kicked")
    ));
}

#[test]
fn gap_054_vote_needs_three_players_on_the_team() {
    let mut b = setup_bench(vec![], 4);
    let other = userid(&mut b, 2);
    b.probe.clear_messages();
    command(&mut b, 0, &format!("vote {other}"));
    assert!(
        said(&b, "#Cannot_Vote_With_Less_Than_Three").is_some(),
        "{:?}",
        texts(&b)
    );
}

// ------------------------------------------------------------------------------- GAP-065

/// `Think` (mp.dll `0x1008BA07`, `0x1008BDF1`): `ForceCam` and `AllowSpec` go to everybody when
/// `mp_forcecamera`, `mp_forcechasecam`, `mp_fadetoblack` or `allow_spectators` changed.
#[test]
fn gap_065_cvar_changes_broadcast_force_cam_and_allow_spec() {
    let mut b = setup_bench(vec![], 2);
    b.step(3);
    b.probe.clear_messages();
    b.step(5);
    assert!(
        b.messages().is_empty(),
        "nothing changed: {:?}",
        b.messages()
    );
    b.run(|_, eng| eng.set_cvar("mp_forcecamera", "1"));
    b.step(2);
    assert!(
        b.messages().iter().any(|m| matches!(
            m,
            CsUserMsg::ForceCam {
                forcecam: 1,
                forcechasecam: 0,
                fadetoblack: 0
            }
        )),
        "{:?}",
        b.messages()
    );
    b.probe.clear_messages();
    // `mp_fadetoblack 2` is a byte of 1 (`!= 0`).
    b.run(|_, eng| {
        eng.set_cvar("mp_forcechasecam", "2");
        eng.set_cvar("mp_fadetoblack", "2");
    });
    b.step(2);
    assert!(
        b.messages().iter().any(|m| matches!(
            m,
            CsUserMsg::ForceCam {
                forcecam: 1,
                forcechasecam: 1,
                fadetoblack: 1
            }
        )),
        "{:?}",
        b.messages()
    );
    b.probe.clear_messages();
    b.run(|_, eng| eng.set_cvar("allow_spectators", "0"));
    b.step(2);
    assert!(
        b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::AllowSpec(false))),
        "{:?}",
        b.messages()
    );
    assert!(
        !b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::ForceCam { .. })),
        "ForceCam is not repeated"
    );
    b.probe.clear_messages();
    b.run(|_, eng| eng.set_cvar("allow_spectators", "1"));
    b.step(2);
    assert!(
        b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::AllowSpec(true)))
    );
}

// ------------------------------------------------------------------------------- GAP-259

fn push_ents(spawnflags: &str, angle: &str) -> Vec<cs_assets::bsp::Entity> {
    vec![entity(&[
        ("classname", "trigger_push"),
        ("targetname", "pad"),
        ("angles", angle),
        ("speed", "300"),
        ("spawnflags", spawnflags),
        ("origin", "3000 3000 3000"),
    ])]
}

fn size_trigger(game_eng: &mut cs_engine::EngineApi<'_>) -> cs_engine::EdictId {
    let id = game_eng.find_by_classname(None, "trigger_push").unwrap();
    game_eng.set_size(id, Vec3::splat(-32.0), Vec3::splat(32.0));
    let org = game_eng.ent(id).unwrap().origin;
    game_eng.set_origin(id, org);
    id
}

/// `SF_TRIGGER_PUSH_START_OFF` is bit 1, which `can_touch_trigger` read as `SF_TRIGGER_NOCLIENTS`:
/// a pad switched on never pushed a player. `CTriggerPush::Touch` (`0x100B5620`) has no such
/// filter; the push is `speed * movedir / frametime` (1 for no frame time) in `basevelocity`.
#[test]
fn gap_259_a_start_off_push_switched_on_pushes_players() {
    let mut b = setup_bench(push_ents("2", "0 0 0"), 1);
    b.run(|game, eng| {
        let pad = size_trigger(eng);
        let p0 = eng.client_edict(0);
        // Off: not touchable.
        game.touch(eng, pad, p0);
        assert_eq!(eng.ent(p0).unwrap().basevelocity, Vec3::ZERO);
        // `CBaseTrigger::ToggleUse` whatever the use type.
        fire_targets(
            game.state_mut(),
            eng,
            "pad",
            Some(p0),
            Some(p0),
            UseType::Off,
            0.0,
        );
        let pad = size_trigger(eng);
        game.touch(eng, pad, p0);
        let ft = if eng.frametime() == 0.0 {
            1.0
        } else {
            eng.frametime()
        };
        let v = eng.ent(p0).unwrap();
        assert!(v.flags & FL_BASEVELOCITY != 0);
        assert!(
            (v.basevelocity.x - 300.0 / ft).abs() < 0.5,
            "basevelocity {:?} for frametime {ft}",
            v.basevelocity
        );
    });
}

#[test]
fn gap_259_once_push_lifts_the_player_off_the_ground_and_goes_away() {
    // `angles 0 -1 0` is "up".
    let mut b = setup_bench(push_ents("1", "0 -1 0"), 1);
    b.run(|game, eng| {
        let pad = size_trigger(eng);
        let p0 = eng.client_edict(0);
        {
            let v = eng.ent_mut(p0).unwrap();
            v.flags |= FL_ONGROUND;
            v.velocity = Vec3::ZERO;
        }
        game.touch(eng, pad, p0);
        let v = eng.ent(p0).unwrap();
        assert_eq!(v.velocity.z, 300.0);
        assert_eq!(
            v.flags & FL_ONGROUND,
            0,
            "an upward push clears FL_ONGROUND"
        );
        // Once: the second touch does nothing.
        eng.ent_mut(p0).unwrap().velocity = Vec3::ZERO;
        game.touch(eng, pad, p0);
        assert_eq!(eng.ent(p0).unwrap().velocity, Vec3::ZERO);
    });
}

/// A sideways or downward `ONCE` push keeps the ground; things that do not move on their own
/// (`MOVETYPE_NOCLIP`) are never pushed.
#[test]
fn gap_259_push_skips_noclip_and_keeps_ground_for_a_flat_push() {
    let mut b = setup_bench(push_ents("1", "0 0 0"), 1);
    b.run(|game, eng| {
        let pad = size_trigger(eng);
        let p0 = eng.client_edict(0);
        eng.ent_mut(p0).unwrap().movetype = MOVETYPE_NOCLIP;
        game.touch(eng, pad, p0);
        assert_eq!(eng.ent(p0).unwrap().velocity, Vec3::ZERO);
        {
            let v = eng.ent_mut(p0).unwrap();
            v.movetype = cs_engine::consts::MOVETYPE_WALK;
            v.flags |= FL_ONGROUND;
        }
        game.touch(eng, pad, p0);
        let v = eng.ent(p0).unwrap();
        assert_eq!(v.velocity.x, 300.0);
        assert_ne!(v.flags & FL_ONGROUND, 0);
    });
}

// ------------------------------------------------------------------------------- GAP-088

fn bench_with_world(keys: &[(&str, &str)], extra: Vec<cs_assets::bsp::Entity>) -> Bench {
    let mut map = spawns(2, 2);
    let mut world = vec![("classname", "worldspawn")];
    world.extend_from_slice(keys);
    map[0] = entity(&world);
    map.extend(extra);
    Bench::with_userinfo(
        cs_engine::ServerMap::stub_with_entities("test", map),
        2,
        &[],
    )
}

/// `CWorld::KeyValue` (mp.dll `0x100C2150`) and `Precache` (`0x100C2440`): `sounds` is the CD
/// track every joining client is sent twice (hw.dll `0x1020DDB0`), `startdark` sets `v_dark`,
/// `newunit` sets `sv_newunit`, `gametitle` gives the first client data a `GameTitle`, and a
/// `chaptertitle` makes an `env_message` that shows it 0.3 seconds into the map.
#[test]
fn gap_088_worldspawn_keys_sounds_startdark_gametitle_newunit_chaptertitle() {
    let mut b = bench_with_world(
        &[
            ("sounds", "7"),
            ("startdark", "1"),
            ("gametitle", "1"),
            ("newunit", "1"),
            ("chaptertitle", "CHAPTER_ONE"),
            ("message", "Ignored title"),
        ],
        vec![],
    );
    assert!(
        b.probe.messages().iter().any(|m| matches!(
            m,
            cs_proto48::messages::SvcMessage::CdTrack {
                track: 7,
                loop_track: 7
            }
        )),
        "the sign-on carries the world's CD track"
    );
    b.step(60);
    b.run(|game, eng| {
        assert_eq!(eng.cvar_f32("v_dark"), 1.0);
        assert_eq!(eng.cvar_f32("sv_newunit"), 1.0);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
    });
    b.step(40);
    let titles = b
        .messages()
        .iter()
        .filter(|m| matches!(m, CsUserMsg::GameTitle(0)))
        .count();
    assert_eq!(titles, 1, "GameTitle once: {:?}", b.messages());
    // The chapter title is an `env_message` (`SF_MESSAGE_ONCE`) that used itself 0.3 seconds into
    // the map, before anybody was there to read it: its think is spent.
    b.run(|_, eng| {
        let msg = eng
            .find_by_classname(None, "env_message")
            .expect("the chapter title's env_message");
        let v = eng.ent(msg).unwrap();
        assert_eq!(v.spawnflags, 1);
        assert_eq!(v.nextthink, 0.0, "it thought at 0.3 s");
    });
    // A map without the keys: no title, `v_dark` 0.
    let mut b = bench_with_world(&[], vec![]);
    b.step(10);
    b.run(|game, eng| {
        assert_eq!(eng.cvar_f32("v_dark"), 0.0);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
    });
    b.step(20);
    assert!(
        !b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::GameTitle(_)))
    );
}

/// `CFuncWall::Use` (mp.dll `0x1005AB00`) is `ShouldToggle(useType, (int)frame)` and
/// `CleanUpMap` (`0x10086D50`) restarts a fixed list of classes with no `func_wall`; `killtarget`
/// is `UTIL_Remove` for good (`0x100B02E0`).
#[test]
fn gap_088_func_wall_use_follows_should_toggle_and_the_round_restart_leaves_walls_and_kills() {
    let mut b = setup_bench(vec![], 2);
    b.run(|game, eng| {
        let spawn = |game: &mut cs_game::CsGame,
                     eng: &mut cs_engine::EngineApi<'_>,
                     class: &str,
                     name: &str,
                     extra: &[(&str, &str)]| {
            let id = eng.create_entity(class).expect("free edict");
            if let Some(v) = eng.ent_mut(id) {
                v.targetname = name.to_string();
                v.model = "*1".to_string();
            }
            let mut keys: Vec<(String, String)> = vec![
                ("targetname".into(), name.into()),
                ("model".into(), "*1".into()),
            ];
            keys.extend(
                extra
                    .iter()
                    .map(|(k, v)| ((*k).to_string(), (*v).to_string())),
            );
            assert!(game.spawn_entity(eng, id, class, &keys), "spawn {class}");
        };
        spawn(game, eng, "func_wall", "monitor", &[]);
        spawn(game, eng, "func_wall", "victim", &[]);
        spawn(
            game,
            eng,
            "trigger_relay",
            "relay",
            &[("killtarget", "victim")],
        );
    });
    b.run(|game, eng| {
        let wall = eng.find_by_classname(None, "func_wall").unwrap();
        let p0 = eng.client_edict(0);
        let frame = |eng: &cs_engine::EngineApi<'_>| eng.ent(wall).unwrap().frame;
        assert_eq!(eng.ent(wall).unwrap().targetname, "monitor");
        assert_eq!(frame(eng), 0.0);
        let fire = |game: &mut cs_game::CsGame, eng: &mut cs_engine::EngineApi<'_>, t| {
            fire_targets(game.state_mut(), eng, "monitor", Some(p0), Some(p0), t, 0.0)
        };
        fire(game, eng, UseType::Off);
        assert_eq!(frame(eng), 0.0, "Off on frame 0 does nothing");
        fire(game, eng, UseType::On);
        assert_eq!(frame(eng), 1.0);
        fire(game, eng, UseType::On);
        assert_eq!(frame(eng), 1.0, "On on frame 1 does nothing");
        fire(game, eng, UseType::Toggle);
        assert_eq!(frame(eng), 0.0);
        fire(game, eng, UseType::Toggle);
        assert_eq!(frame(eng), 1.0);
        // The relay kills `victim`.
        fire_targets(
            game.state_mut(),
            eng,
            "relay",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
    });
    b.step(2);
    b.run(|game, eng| {
        let victims = |eng: &cs_engine::EngineApi<'_>| {
            let mut n = 0;
            let mut cursor = None;
            while let Some(id) = eng.find_by_classname(cursor, "func_wall") {
                cursor = Some(id);
                if eng.ent(id).unwrap().targetname == "victim" {
                    n += 1;
                }
            }
            n
        };
        assert_eq!(victims(eng), 0, "killtarget removed it");
        game.restart_round_now(eng);
        assert_eq!(
            victims(eng),
            0,
            "and it stays removed after the round restart"
        );
        let monitor = eng.find_by_classname(None, "func_wall").unwrap();
        assert_eq!(
            eng.ent(monitor).unwrap().frame,
            1.0,
            "the wall keeps its frame"
        );
    });
}

/// `CTriggerCamera::Use` (mp.dll `0x100B5910`): `SET_MODEL(camera, STRING(player->pev->model))`.
#[test]
fn gap_088_trigger_camera_takes_the_players_model_when_used() {
    let mut b = setup_bench(
        vec![entity(&[
            ("classname", "trigger_camera"),
            ("targetname", "cam"),
            ("origin", "0 0 500"),
        ])],
        1,
    );
    b.run(|game, eng| {
        let cam = eng.find_by_classname(None, "trigger_camera").unwrap();
        let p0 = eng.client_edict(0);
        let player_model = eng.ent(p0).unwrap().model.clone();
        assert!(!player_model.is_empty());
        assert_eq!(eng.ent(cam).unwrap().modelindex, 0, "no model before");
        fire_targets(
            game.state_mut(),
            eng,
            "cam",
            Some(p0),
            Some(p0),
            UseType::Toggle,
            0.0,
        );
        let v = eng.ent(cam).unwrap();
        assert_ne!(
            v.modelindex, 0,
            "a camera with no model is not sent to the clients"
        );
        assert_eq!(v.model, player_model);
    });
}

/// `GetPlayerSpawnSpot` (mp.dll `0x1007B0C0`) does not fire the spawn point's targets.
#[test]
fn gap_088_spawn_spot_does_not_fire_its_target() {
    let mut map = spawns(2, 2);
    map.push(entity(&[
        ("classname", "info_player_start"),
        ("origin", "900 900 0"),
        ("target", "spawn_target"),
    ]));
    map.push(entity(&[
        ("classname", "test_target"),
        ("targetname", "spawn_target"),
        ("caps", "8"),
    ]));
    let mut b = Bench::with_userinfo(
        cs_engine::ServerMap::stub_with_entities("test", map),
        1,
        &[],
    );
    b.step(4);
    b.run(|game, eng| {
        game.state_mut().dispatch_log.clear();
        for _ in 0..6 {
            assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        }
        assert!(
            !game
                .state()
                .dispatch_log
                .iter()
                .any(|e| matches!(e, cs_game::entity::DispatchEvent::Use { .. })),
            "{:?}",
            game.state().dispatch_log
        );
    });
}

/// End to end: a player standing in a (non-ONCE) push field is pushed by `speed * movedir /
/// frametime` of base velocity, which the movement applies for one `frametime`: of the order of
/// `speed` units per command (the undivided HL push would be `speed * 0.01` = 3 units).
/// (The retail formula is copied from mp.dll; how retail's own `pm` consumes it was not
/// verified here, so only the order of magnitude is pinned.)
#[test]
fn gap_259_a_push_field_moves_the_player_about_speed_units_per_command() {
    let mut b = setup_bench(push_ents("0", "0 0 0"), 1);
    let start = b.run(|_, eng| {
        let pad = size_trigger(eng);
        let p0 = eng.client_edict(0);
        let at = eng.ent(p0).unwrap().origin;
        eng.set_size(pad, Vec3::splat(-2000.0), Vec3::splat(2000.0));
        eng.set_origin(pad, at);
        at
    });
    b.step(20);
    let end = b.run(|_, eng| eng.ent(eng.client_edict(0)).unwrap().origin);
    let moved = end.x - start.x;
    assert!(
        moved > 20.0 * 300.0 * 0.2 && moved < 20.0 * 300.0 * 1.1,
        "moved {moved} in 20 commands"
    );
}

// ------------------------------------------------------------------------ fix round (053/054)

/// `KickVote` (`0x10067DA0`) runs `kick # %d` with no message: `Host_Kick_f` (swds.dll `0x102032be`,
/// `0x1020333f`) prints `"Kicked by Console\n"` to the target's console before dropping the client
/// with the reason `"Kicked"`.
#[test]
fn gap_054_a_passed_kick_vote_drops_the_player_with_the_retail_reason() {
    use cs_probe::ProbeState;
    use cs_proto48::messages::SvcMessage;
    let mut b = setup_bench(vec![], 6);
    b.run(|_, eng| eng.set_cvar("mp_kickpercent", "0.5"));
    let target = userid(&mut b, 0);
    advance(&mut b, 3.2);
    command(&mut b, 2, &format!("vote {target}"));
    advance(&mut b, 3.2);
    command(&mut b, 4, &format!("vote {target}"));
    b.step(10);
    assert_eq!(
        b.probe.state(),
        &ProbeState::Disconnected("Kicked".to_string())
    );
    assert!(
        b.probe
            .messages()
            .iter()
            .any(|m| matches!(m, SvcMessage::Print(s) if s == "Kicked by Console\n")),
        "expected `Kicked by Console\\n` print ahead of svc_disconnect, got {:?}",
        b.probe.messages()
    );
}

/// `mp_autokick_timeout` > 0 replaces the two-round idle limit (`0x1008554B`, `0x1008AAB0`).
#[test]
fn gap_053_mp_autokick_timeout_overrides_the_idle_period() {
    use cs_probe::ProbeState;
    for (timeout, kicked) in [("30", true), ("0", false)] {
        let mut b = setup_bench(vec![], 1);
        b.run(move |game, eng| {
            eng.set_cvar("mp_autokick", "1");
            eng.set_cvar("mp_roundtime", "9");
            eng.set_cvar("mp_autokick_timeout", timeout);
            game.restart_round_now(eng);
            assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        });
        b.step(10);
        assert_eq!(b.probe.state(), &ProbeState::InGame);
        advance(&mut b, 50.0);
        let still_in = b.probe.state() == &ProbeState::InGame;
        assert_eq!(still_in, !kicked, "mp_autokick_timeout {timeout}");
        if kicked {
            assert_eq!(
                b.probe.state(),
                &ProbeState::Disconnected("Kicked".to_string())
            );
        }
    }
}

// ------------------------------------------------------------------------------- GAP-074

/// `cs_set_user_money`, `cs_set_user_team` and `cs_set_user_deaths` (through the hook the AMXX
/// natives call) tell the clients: `Money` (with the flash) to the player, `TeamInfo` and
/// `ScoreInfo` to everyone, instead of writing the fields silently.
#[test]
fn gap_074_amxx_setters_send_the_hud_and_scoreboard_messages() {
    use cs_amxx::natives::AmxxCsHooks;
    use cs_game::amxx_hooks::GameStateAmxxHooks;
    let mut b = setup_bench(vec![], 2);
    // Slot 1 (a client of its own) is the player whose account, team and deaths change; the probe
    // (slot 0) hears the broadcasts.
    b.run(|game, eng| {
        let mut hooks = GameStateAmxxHooks(game.state_mut());
        hooks.set_user_money(0, eng, 4321, true);
        hooks.set_user_team(1, eng, 2);
        hooks.set_user_deaths(1, eng, 7, true);
        hooks.set_user_deaths(1, eng, 9, false);
    });
    b.step(2);
    let msgs = b.messages();
    assert!(
        msgs.iter().any(|m| matches!(
            m,
            CsUserMsg::Money {
                amount: 4321,
                flash: true
            }
        )),
        "{msgs:?}"
    );
    assert!(
        msgs.iter().any(
            |m| matches!(m, CsUserMsg::TeamInfo { player_id: 2, team_name } if team_name == "CT")
        ),
        "{msgs:?}"
    );
    // The first call announces 7 deaths; the second asked for no scoreboard line.
    let deaths: Vec<i16> = msgs
        .iter()
        .filter_map(|m| match m {
            CsUserMsg::ScoreInfo {
                player_id: 2,
                deaths,
                ..
            } => Some(*deaths),
            _ => None,
        })
        .collect();
    assert_eq!(deaths, vec![7], "{msgs:?}");
    let (money, team, died) = b.run(|game, _| {
        let hooks = GameStateAmxxHooks(game.state_mut());
        (
            hooks.get_user_money(0),
            hooks.get_user_team(1),
            hooks.get_user_deaths(1),
        )
    });
    assert_eq!((money, team, died), (4321, 2, 9));
}
