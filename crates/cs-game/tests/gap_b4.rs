//! Batch B4 regression tests (GAP-052/053/055/058/061/062/064/086/090/240), each pinned to the
//! retail Build 10210 `mp.dll` (decompiled addresses are in the doc of the code under test).

mod common;

use common::{Bench, command, enter, entity, join, spawns, stub_spawns};
use cs_assets::bsp::Entity;
use cs_cvar::CVarRegistry;
use cs_engine::consts::{FL_PROXY, SOLID_TRIGGER};
use cs_engine::{EdictId, EngineApi, GameDll, Server, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_game::player::Team;
use cs_game::rules::WinStatus;
use cs_probe::{ProbeClient, ProbeConfig, ProbeState};
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::DeltaRegistry;
use cs_proto48::messages::SvcMessage;
use cs_proto48::usermsg::{CsUserMsg, USERMSG_BASE_ID, UserMsgRegistry};
use cs_transport::{LoopbackEndpoint, LoopbackHub, PeerAddr};
use glam::Vec3;

// ------------------------------------------------------------------------------------ benches

/// A server with several probe clients, each seeing its own messages.
struct MultiBench {
    server: Server<common::Rig>,
    hub: LoopbackHub,
    probes: Vec<ProbeClient<LoopbackEndpoint>>,
    now: f64,
}

impl MultiBench {
    fn new(slots: u8, extra: Vec<Entity>) -> Self {
        let cfg = ServerConfig {
            max_clients: slots,
            max_edicts: 256,
            max_update_rate: 102,
            ..ServerConfig::default()
        };
        let rig = common::Rig {
            game: CsGame::new(),
            actions: Vec::new(),
            precache_events: Vec::new(),
        };
        let mut entities = stub_spawns();
        for i in 0..8 {
            for class in ["info_player_start", "info_player_deathmatch"] {
                let y = if class == "info_player_start" { 0 } else { 500 };
                entities.push(entity(&[
                    ("classname", class),
                    ("origin", &format!("{} {} 1", (i + 1) * 64, y)),
                    ("angles", "0 90 0"),
                ]));
            }
        }
        entities.extend(extra);
        let map = ServerMap::stub_with_entities("test", entities);
        let server = Server::new(
            cfg,
            map,
            rig,
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        Self {
            server,
            hub: LoopbackHub::new(),
            probes: Vec::new(),
            now: 0.0,
        }
    }

    fn join(&mut self, name: &str) -> usize {
        let endpoint = self.hub.connect();
        let cfg = ProbeConfig {
            name: name.to_string(),
            steam_id: 76_561_197_960_265_730 + u64::from(endpoint.id()),
            cdkey_md5_hex: md5_hex(name.as_bytes()),
        };
        let mut probe = ProbeClient::new(endpoint, PeerAddr::Loopback(0), cfg);
        probe.set_userinfo("cl_updaterate", "60");
        probe.connect();
        self.probes.push(probe);
        let idx = self.probes.len() - 1;
        for _ in 0..600 {
            self.step(1);
            if self.probes[idx].state() == &ProbeState::InGame {
                break;
            }
        }
        assert_eq!(self.probes[idx].state(), &ProbeState::InGame);
        idx
    }

    fn step(&mut self, frames: usize) {
        for _ in 0..frames {
            for p in &mut self.probes {
                p.pump(self.now);
            }
            self.now = ((self.now / 0.01).round() + 1.0) * 0.01;
            self.server.frame(&mut self.hub, self.now);
        }
    }

    fn act(&mut self, f: impl FnOnce(&mut CsGame, &mut EngineApi<'_>) + 'static) {
        self.server.game_mut().actions.push(Box::new(f));
        self.step(1);
    }

    fn msgs(&self, probe: usize) -> Vec<SvcMessage> {
        self.probes[probe].messages().iter().cloned().collect()
    }

    fn usermsgs(&self, probe: usize) -> Vec<CsUserMsg> {
        self.probes[probe]
            .messages()
            .iter()
            .filter_map(|m| match m {
                SvcMessage::UserMsg { decoded, .. } => Some(decoded.clone()),
                _ => None,
            })
            .collect()
    }

    fn clear(&mut self) {
        for p in &mut self.probes {
            p.clear_messages();
        }
    }
}

fn frames(secs: f64) -> usize {
    (secs * 100.0).round() as usize
}

fn escape_bench() -> Bench {
    let mut entities = spawns(4, 4);
    entities.push(entity(&[
        ("classname", "func_escapezone"),
        ("origin", "1000 0 0"),
    ]));
    let mut b = Bench::with_config(
        ServerMap::stub_with_entities("test_es", entities),
        ServerConfig {
            max_clients: 4,
            max_edicts: 256,
            ..Default::default()
        },
        &[("cl_lw", "0"), ("_vgui_menus", "0")],
        true,
    );
    b.idle_cmds = true;
    let _ = b.server.console_command("mp_freezetime 0");
    let _ = b.server.console_command("mp_autoteambalance 0");
    let _ = b.server.console_command("mp_limitteams 0");
    b.run(|_, eng| {
        eng.set_cvar("sv_gravity", "0");
        for id in eng.entity_ids() {
            if eng.ent(id).is_some_and(|v| v.solid == SOLID_TRIGGER) {
                let origin = eng.ent(id).unwrap().origin;
                eng.set_size(id, Vec3::splat(-150.0), Vec3::splat(150.0));
                eng.set_origin(id, origin);
            }
        }
    });
    b.step(6);
    b
}

// ------------------------------------------------------------------------------- GAP-052

/// Retail `CheckRoundTimeExpired` (mp.dll `0x1008B980`, the `#Terrorists_Not_Escaped` branch at
/// `0x1008C304`): `ctwin`, one more CT win, the message, `TerminateRound` and nothing else: no
/// `m_iAccountCT += REWARD_CTS_PREVENT_ESCAPE` (the audit's $3500 is the ratio reward of
/// `PrisonRoundEndCheck`, `0x1008...`, when the last terrorist dies). The bomb, hostage and VIP
/// branches next to it do add `3250`.
#[test]
fn gap_052_escape_round_time_expiry_is_a_ct_win_with_no_prevent_escape_reward() {
    let mut b = escape_bench();
    enter(&mut b, 1);
    enter(&mut b, 2);
    join(&mut b, 0, 1, 1);
    join(&mut b, 1, 1, 1);
    join(&mut b, 2, 2, 1);
    b.run(|game, eng| {
        eng.set_cvar("mp_roundtime", "1");
        game.restart_round_now(eng);
        game.end_freeze_period(eng);
    });
    b.step(6);
    let before = b.run(|game, _| game.state().rules.economy().account_ct());
    b.probe.clear_messages();
    b.step(frames(61.0));
    let (status, ct_wins, after) = b.run(|game, _| {
        (
            game.state().rules.win_status(),
            game.state().num_ct_wins,
            game.state().rules.economy().account_ct(),
        )
    });
    assert_eq!(status, WinStatus::Cts);
    assert_eq!(ct_wins, 1);
    assert_eq!(after, before, "retail adds no reward on this branch");
    let texts: Vec<String> = b
        .messages()
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::TextMsg {
                dest: 4, message, ..
            } => Some(message),
            _ => None,
        })
        .collect();
    assert!(
        texts.contains(&"#Terrorists_Not_Escaped".to_string()),
        "{texts:?}"
    );
}

// ------------------------------------------------------------------------------- GAP-053

/// `CBasePlayer::PreThink` (mp.dll `0x1009C5C0`): every 5 s a human that has not pressed a
/// button for the rules' idle period is kicked while `mp_autokick` is on.
#[test]
fn gap_053_idle_human_is_kicked_by_mp_autokick_and_kept_without_it() {
    for (autokick, kicked) in [("1", true), ("0", false)] {
        let mut b =
            Bench::with_userinfo(ServerMap::stub_with_entities("test", stub_spawns()), 1, &[]);
        b.idle_cmds = true;
        b.step(4);
        b.run(move |game, eng| {
            eng.set_cvar("mp_autokick", autokick);
            eng.set_cvar("mp_roundtime", "1");
            eng.set_cvar("mp_freezetime", "0");
            game.restart_round_now(eng);
            assert!(game.spawn_player(eng, 0, Team::Ct, 0));
        });
        b.step(10);
        assert_eq!(b.probe.state(), &ProbeState::InGame);
        // Two rounds of a minute without a button.
        b.step(frames(100.0));
        assert_eq!(
            b.probe.state(),
            &ProbeState::InGame,
            "not yet idle for two rounds"
        );
        b.step(frames(40.0));
        let still_in = b.probe.state() == &ProbeState::InGame;
        assert_eq!(still_in, !kicked, "mp_autokick {autokick}");
    }
}

// ------------------------------------------------------------------------------- GAP-055

/// `kz::handle_command` swallowed `/start`, `/cp` ... as KZ commands (printing "[KZ] Enable
/// sv_kz_mode 1") even with `sv_kz_mode 0`; they are ordinary chat then.
#[test]
fn gap_055_kz_words_are_plain_chat_while_sv_kz_mode_is_off() {
    let mut b = Bench::with_userinfo(ServerMap::stub_with_entities("test", stub_spawns()), 1, &[]);
    b.idle_cmds = true;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
    });
    b.step(4);
    let say = |b: &mut Bench| {
        b.probe.clear_messages();
        command(b, 0, "say /start");
        b.step(2);
        b.messages()
    };
    let off = say(&mut b);
    let chat = |msgs: &[CsUserMsg]| {
        msgs.iter().any(|m| matches!(m, CsUserMsg::SayText { text, params, .. } if text.contains("/start") || params.iter().any(|p| p.contains("/start"))))
    };
    let kz_line = |msgs: &[CsUserMsg]| {
        msgs.iter().any(|m| match m {
            CsUserMsg::TextMsg { message, .. } => message.contains("[KZ]"),
            CsUserMsg::SayText { text, .. } => text.contains("[KZ]"),
            _ => false,
        })
    };
    assert!(chat(&off), "with sv_kz_mode 0 the line is chat: {off:?}");
    assert!(!kz_line(&off), "no KZ answer: {off:?}");
    b.run(|_, eng| eng.set_cvar("sv_kz_mode", "1"));
    let on = say(&mut b);
    assert!(!chat(&on), "with sv_kz_mode 1 it is a KZ command: {on:?}");
}

// ------------------------------------------------------------------------------- GAP-058

/// `CBasePlayer::TakeDamage` (mp.dll `0x100A21B0`): hurting a teammate sends
/// `#Game_teammate_attack` with the attacker's name to every player of the victim's team, at
/// most once per 0.6 s per attacker.
#[test]
fn gap_058_team_attack_warning_goes_to_the_team_once_per_0_6_seconds() {
    let mut b = MultiBench::new(4, Vec::new());
    let a = b.join("Alpha");
    let v = b.join("Bravo");
    let e = b.join("Charlie");
    b.act(move |game, eng| {
        eng.set_cvar("mp_friendlyfire", "1");
        assert!(game.spawn_player(eng, a as u8, Team::Terrorist, 0));
        assert!(game.spawn_player(eng, v as u8, Team::Terrorist, 0));
        assert!(game.spawn_player(eng, e as u8, Team::Ct, 0));
    });
    b.step(20);
    b.clear();
    let warnings = |b: &MultiBench, slot: usize| {
        b.usermsgs(slot)
            .into_iter()
            .filter(|m| {
                matches!(m, CsUserMsg::TextMsg { dest: 3, message, params }
                if message == "#Game_teammate_attack" && params == &["Alpha".to_string()])
            })
            .count()
    };
    b.act(move |game, eng| {
        assert!(game.damage_player(eng, v as u8, Some(a as u8), 10.0, 1 << 1));
        // A second hit in the same instant is inside the 0.6 s.
        assert!(game.damage_player(eng, v as u8, Some(a as u8), 10.0, 1 << 1));
    });
    b.step(10);
    assert_eq!(warnings(&b, a), 1, "the attacker is on the team");
    assert_eq!(warnings(&b, v), 1, "the victim");
    assert_eq!(warnings(&b, e), 0, "an enemy is told nothing");
    b.step(frames(0.7));
    b.act(move |game, eng| {
        assert!(game.damage_player(eng, v as u8, Some(a as u8), 10.0, 1 << 1));
    });
    b.step(10);
    assert_eq!(warnings(&b, v), 2, "0.6 s later it warns again");
}

// ------------------------------------------------------------------------------- GAP-061

#[test]
fn gap_061_registry_is_the_85_message_table_of_build_10210() {
    let game = CsGame::new();
    let reg = game.usermsgs();
    let ours: Vec<(String, u8, i8)> = reg.iter().map(|d| (d.name.clone(), d.id, d.size)).collect();
    let retail = UserMsgRegistry::cs16_default();
    let theirs: Vec<(String, u8, i8)> = retail
        .iter()
        .map(|d| (d.name.clone(), d.id, d.size))
        .collect();
    assert_eq!(ours.len(), 85);
    assert_eq!(ours, theirs, "the game and the wire share one table");
    let id = |name: &str| ours.iter().find(|(n, ..)| n == name).map(|t| t.1);
    assert_eq!(id("VoiceMask"), Some(USERMSG_BASE_ID + 82));
    assert_eq!(id("ReqState"), Some(USERMSG_BASE_ID + 83));
    assert_eq!(id("Logo"), Some(USERMSG_BASE_ID + 84));
    // `GoingToGuard*` are BotChatter event names in the retail DLL, not user messages.
    assert!(ours.iter().all(|(n, ..)| !n.starts_with("GoingToGuard")));
}

fn voice_masks(b: &MultiBench, probe: usize) -> Vec<(u32, u32)> {
    b.msgs(probe)
        .into_iter()
        .filter_map(|m| match m {
            SvcMessage::UserMsg {
                name,
                decoded:
                    CsUserMsg::VoiceMask {
                        audible_mask,
                        server_banned_mask,
                        ..
                    },
                ..
            } if name == "VoiceMask" => Some((audible_mask as u32, server_banned_mask as u32)),
            _ => None,
        })
        .collect()
}

/// `CVoiceGameMgr` (mp.dll `0x100BD810` `ClientCommand`, `0x100BDBE0` `UpdateMasks`, the helper
/// `0x10085220`): `ReqState` until the client answers `VModEnable`, then `VoiceMask` with who it
/// hears (its own team, the living only while it lives) and who it banned (`vban`).
#[test]
fn gap_061_vban_and_vmodenable_drive_req_state_and_voice_mask() {
    let mut b = MultiBench::new(4, Vec::new());
    let a = b.join("Alpha");
    let t = b.join("Bravo");
    let c = b.join("Charlie");
    b.act(move |game, eng| {
        eng.set_cvar("sv_alltalk", "0");
        assert!(game.spawn_player(eng, a as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, t as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, c as u8, Team::Terrorist, 0));
    });
    b.step(80);
    let req = |b: &MultiBench| {
        b.msgs(a)
            .iter()
            .filter(|m| matches!(m, SvcMessage::UserMsg { name, .. } if name == "ReqState"))
            .count()
    };
    // The client core answers `ReqState` with `VModEnable` itself (client.dll).
    assert!(req(&b) >= 1, "the server asks the client for VModEnable");
    // The client bans slot 2.
    b.act(move |game, eng| {
        game.client_command(eng, a as u8, &["vban".into(), "0x4".into()]);
    });
    b.step(80);
    let (rules, ban) = *voice_masks(&b, a).last().expect("a VoiceMask was sent");
    assert_eq!(
        rules,
        (1 << a) | (1 << t),
        "the living team: itself and Bravo, not the enemy"
    );
    assert_eq!(ban, 0x4, "vban 0x4");
    let asks = req(&b);
    b.step(80);
    assert_eq!(req(&b), asks, "no more ReqState once it answered");
    // sv_alltalk lets everyone be heard.
    b.act(|_, eng| eng.set_cvar("sv_alltalk", "1"));
    b.step(80);
    let (rules, _) = *voice_masks(&b, a).last().unwrap();
    assert_eq!(rules, (1 << a) | (1 << t) | (1 << c));
}

// ------------------------------------------------------------------------------- GAP-062

fn health_infos(b: &MultiBench, slot: usize, subject: u8) -> Vec<i32> {
    b.usermsgs(slot)
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::HealthInfo { player_id, health } if player_id == subject => Some(health),
            _ => None,
        })
        .collect()
}

fn accounts(b: &MultiBench, slot: usize, subject: u8) -> Vec<i32> {
    b.usermsgs(slot)
        .into_iter()
        .filter_map(|m| match m {
            CsUserMsg::Account { player_id, amount } if player_id == subject => Some(amount),
            _ => None,
        })
        .collect()
}

/// `mp_scoreboard_showhealth` / `showmoney` (default 3): a team's health and money reach its
/// own team, living or not; everyone else gets -1 (mp.dll `0x100A3B50`, `0x10088770`).
#[test]
fn gap_062_health_info_and_account_go_to_living_teammates_and_hide_from_enemies() {
    let mut b = MultiBench::new(4, Vec::new());
    let ct1 = b.join("Ct1");
    let ct2 = b.join("Ct2");
    let t1 = b.join("T1");
    b.act(move |game, eng| {
        assert!(game.spawn_player(eng, ct1 as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, ct2 as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, t1 as u8, Team::Terrorist, 0));
    });
    b.step(30);
    b.clear();
    b.act(move |game, eng| {
        assert!(game.damage_player(eng, ct1 as u8, None, 37.0, 0));
    });
    b.step(20);
    let id = (ct1 + 1) as u8;
    let mate = health_infos(&b, ct2, id);
    assert!(mate.contains(&63), "the living teammate sees 63: {mate:?}");
    assert!(
        !health_infos(&b, t1, id).iter().any(|h| *h >= 0),
        "an enemy gets no health"
    );
    // Over a fifth of a minute every receiver hears the periodic update; the enemy's is -1.
    b.step(frames(6.0));
    assert!(
        health_infos(&b, t1, id).contains(&-1),
        "-1 on the 5 s timer"
    );
    assert!(accounts(&b, t1, id).contains(&-1));
    assert!(
        accounts(&b, ct2, id).iter().any(|m| *m >= 0),
        "the teammate sees the money"
    );
    // A change of the account reaches the team at once.
    b.clear();
    b.act(move |game, _eng| {
        game.state_mut().players[ct1].as_mut().unwrap().money = 4321;
    });
    b.step(10);
    assert!(accounts(&b, ct2, id).contains(&4321));
    assert!(!accounts(&b, t1, id).contains(&4321));
}

/// `mp_scoreboard_showhealth 4` shows everyone's health to everyone.
#[test]
fn gap_062_scoreboard_setting_four_shows_enemy_health() {
    let mut b = MultiBench::new(3, Vec::new());
    let ct = b.join("Ct");
    let t = b.join("T");
    b.act(move |game, eng| {
        eng.set_cvar("mp_scoreboard_showhealth", "4");
        assert!(game.spawn_player(eng, ct as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, t as u8, Team::Terrorist, 0));
    });
    b.step(30);
    b.clear();
    b.act(move |game, eng| {
        assert!(game.damage_player(eng, ct as u8, None, 10.0, 0));
    });
    b.step(20);
    assert!(health_infos(&b, t, (ct + 1) as u8).contains(&90));
}

/// `InitHUD` (mp.dll `0x10088770`): a newcomer is told every player's `HealthInfo` and `Account`
/// by the same rule.
#[test]
fn gap_062_init_hud_sends_health_info_and_account_by_the_rule() {
    let mut b = MultiBench::new(4, Vec::new());
    let ct = b.join("Ct");
    let t = b.join("T");
    b.act(move |game, eng| {
        assert!(game.spawn_player(eng, ct as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, t as u8, Team::Terrorist, 0));
    });
    b.step(30);
    let late = b.join("Late");
    b.act(move |game, eng| {
        assert!(game.spawn_player(eng, late as u8, Team::Ct, 0));
    });
    b.step(30);
    let ct_id = (ct + 1) as u8;
    let t_id = (t + 1) as u8;
    // The newcomer has no team when `InitHUD` runs, so the rule hides everything (-1) ...
    assert_eq!(health_infos(&b, late, ct_id).first(), Some(&-1));
    assert_eq!(accounts(&b, late, ct_id).first(), Some(&-1));
    // ... and once it is a CT the 5 s update of its teammate tells it the health.
    b.step(frames(6.0));
    assert!(
        health_infos(&b, late, ct_id).contains(&100),
        "the CT newcomer sees its teammate's health: {:?}",
        health_infos(&b, late, ct_id)
    );
    assert!(health_infos(&b, late, t_id).iter().all(|h| *h == -1));
    assert!(accounts(&b, late, t_id).iter().all(|m| *m == -1));
}

/// `SetScoreAttrib` (mp.dll `0x1009FE30`): dead, the bomb, the VIP and the defuse kit
/// (`1 << 3`), whoever the recipient is.
#[test]
fn gap_062_score_attrib_carries_the_defuse_kit_flag() {
    let mut b = MultiBench::new(3, Vec::new());
    let ct = b.join("Ct");
    let t = b.join("T");
    b.act(move |game, eng| {
        assert!(game.spawn_player(eng, ct as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, t as u8, Team::Terrorist, 0));
    });
    b.step(30);
    b.clear();
    b.act(move |game, eng| {
        game.test_set_defuser(ct as u8, true);
        assert!(game.test_give_c4(eng, t as u8));
        // A later death re-announces every flag.
        // (Killing hits return false: the player did not survive.)
        game.damage_player(eng, ct as u8, None, 1000.0, 0);
        game.damage_player(eng, t as u8, None, 1000.0, 0);
    });
    b.step(20);
    let flags_of = |b: &MultiBench, who: usize, subject: u8| -> Vec<u8> {
        b.usermsgs(who)
            .into_iter()
            .filter_map(|m| match m {
                CsUserMsg::ScoreAttrib { player_id, flags } if player_id == subject => Some(flags),
                _ => None,
            })
            .collect()
    };
    let ct_id = (ct + 1) as u8;
    let seen = flags_of(&b, t, ct_id);
    assert!(
        seen.iter().any(|f| f & (1 << 3) != 0 && f & 1 != 0),
        "dead with the kit (retail sends every flag to everyone): {seen:?}"
    );
    let t_id = (t + 1) as u8;
    let seen = flags_of(&b, ct, t_id);
    assert!(
        seen.iter().any(|f| f & (1 << 1) != 0),
        "the bomb carrier's flag reaches the enemy too (the client hides it): {seen:?}"
    );
}

// ------------------------------------------------------------------------------- GAP-064

/// `Observer_CheckProperties` (mp.dll `0x1008CBA0`) and `UpdateClientEffects` (`0x1008D5F0`):
/// in first person the observer gets the followed player's weapon, `c4` and `defuser` icons,
/// plant/defuse bar (`BarTime2` with the time already run) and night vision goggles.
#[test]
fn gap_064_in_eye_observer_copies_c4_defuser_weapon_bar_and_goggles() {
    let mut b = MultiBench::new(4, Vec::new());
    let target = b.join("Target");
    let obs = b.join("Observer");
    b.act(move |game, eng| {
        assert!(game.spawn_player(eng, target as u8, Team::Terrorist, 0));
        assert!(game.test_give_c4(eng, target as u8));
        game.test_set_defuser(target as u8, true);
        game.test_set_night_vision_on(target as u8, true);
        game.test_set_progress_bar(eng, target as u8, 10);
        game.client_command(eng, obs as u8, &["jointeam".into(), "6".into()]);
    });
    b.step(120);
    b.clear();
    b.act(move |game, eng| {
        game.client_command(eng, obs as u8, &["specmode".into(), "4".into()]);
    });
    b.step(60);
    let msgs = b.usermsgs(obs);
    let icon = |name: &str, status: u8| {
        msgs.iter().any(|m| {
            matches!(m, CsUserMsg::StatusIcon { status: s, sprite_name, color }
                if *s == status && sprite_name == name && *color == Some([0, 160, 0]))
        })
    };
    assert!(icon("c4", 1), "the carried bomb: {msgs:?}");
    assert!(icon("defuser", 1), "the defuse kit: {msgs:?}");
    assert!(
        msgs.iter().any(|m| matches!(m, CsUserMsg::NvgToggle(true))),
        "the goggles follow the target: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| matches!(m, CsUserMsg::BarTime2 { duration: 10, .. })),
        "the running bar: {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| matches!(m, CsUserMsg::CurWeapon { is_active: true, weapon_id, .. } if *weapon_id != 0)),
        "the target's weapon: {msgs:?}"
    );
    // Leaving first person clears them.
    b.clear();
    b.act(move |game, eng| {
        game.client_command(eng, obs as u8, &["specmode".into(), "2".into()]);
    });
    b.step(30);
    let msgs = b.usermsgs(obs);
    assert!(msgs.iter().any(
        |m| matches!(m, CsUserMsg::StatusIcon { status: 0, sprite_name, .. } if sprite_name == "c4")
    ));
    assert!(msgs
        .iter()
        .any(|m| matches!(m, CsUserMsg::StatusIcon { status: 0, sprite_name, .. } if sprite_name == "defuser")));
    assert!(
        msgs.iter()
            .any(|m| matches!(m, CsUserMsg::NvgToggle(false)))
    );
    assert!(msgs.iter().any(|m| matches!(m, CsUserMsg::BarTime(0))));
}

/// An observer looking through a `trigger_camera` (its client's view entity) uses the camera's
/// point for visibility; a spectator that follows a player uses the followed player's.
#[test]
fn gap_064_view_entity_decides_the_pvs_point_of_a_client() {
    let mut b = MultiBench::new(3, Vec::new());
    let p = b.join("Viewer");
    b.act(move |game, eng| {
        assert!(game.spawn_player(eng, p as u8, Team::Ct, 0));
    });
    b.step(30);
    b.act(move |game, eng| {
        let cam = eng.create_entity("trigger_camera").unwrap();
        eng.set_origin(cam, Vec3::new(500.0, 600.0, 700.0));
        let me = eng.client_edict(p as u8);
        eng.set_view(me, cam);
        let origin = game.setup_visibility(eng, p as u8).expect("a view point");
        assert!(
            (origin - Vec3::new(500.0, 600.0, 700.0)).length() < 0.5,
            "{origin:?}"
        );
        eng.set_view(me, me);
        let own = game.setup_visibility(eng, p as u8).unwrap();
        assert!((own - Vec3::new(500.0, 600.0, 700.0)).length() > 10.0);
    });
}

// ------------------------------------------------------------------------------- GAP-086/090/240 and helpers

fn world_bench(extra: Vec<Entity>) -> Bench {
    let mut map = stub_spawns();
    map.extend(extra);
    let mut b = Bench::with_userinfo(ServerMap::stub_with_entities("test", map), 1, &[]);
    b.idle_cmds = true;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
    });
    b.step(100);
    b.probe.clear_messages();
    b
}

fn find(eng: &EngineApi<'_>, class: &str) -> EdictId {
    eng.find_by_classname(None, class)
        .unwrap_or_else(|| panic!("no {class}"))
}

fn named(eng: &EngineApi<'_>, class: &str, targetname: &str) -> EdictId {
    let mut cursor = None;
    while let Some(id) = eng.find_by_classname(cursor, class) {
        if eng.ent(id).is_some_and(|v| v.targetname == targetname) {
            return id;
        }
        cursor = Some(id);
    }
    panic!("no {class} {targetname}");
}

/// `(channel, name)` of every sound message the probe got, with names from the precache.
fn sounds(b: &Bench, eng_names: &[(&str, u16)]) -> Vec<(u8, String, u8, f32)> {
    b.probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::Sound(s) => eng_names
                .iter()
                .find(|(_, i)| *i == s.sound_index)
                .map(|(n, _)| (s.channel, (*n).to_string(), s.volume, s.attenuation)),
            _ => None,
        })
        .collect()
}

const DOOR_SOUNDS: [&str; 6] = [
    "doors/doormove3.wav",
    "doors/doorstop2.wav",
    "buttons/button2.wav",
    "buttons/button3.wav",
    "buttons/button9.wav",
    "buttons/button1.wav",
];

fn door_sound_table(b: &mut Bench) -> Vec<(&'static str, u16)> {
    b.run(|_, eng| {
        DOOR_SOUNDS
            .iter()
            .filter_map(|n| eng.sound_index(n).map(|i| (*n, i)))
            .collect()
    })
}

/// `CBaseDoor` sounds (mp.dll `DoorGoUp` `0x1006DD70`, `DoorHitTop` `0x1006E1A0`,
/// `DoorHitBottom` `0x1006E080`, `PlayLockSounds` `0x1006E7C0`): the moving sound on
/// `CHAN_STATIC` (6) when the door starts, the arrived sound on the same channel when it stops,
/// the unlocked sound on `CHAN_ITEM` (3) when a touch opens it.
#[test]
fn gap_086_door_plays_move_stop_and_unlocked_sounds_on_their_channels() {
    let mut b = world_bench(vec![entity(&[
        ("classname", "func_door"),
        ("origin", "300 300 0"),
        ("movesnd", "3"),
        ("stopsnd", "2"),
        ("unlocked_sound", "3"),
        ("wait", "1"),
        ("speed", "100"),
    ])]);
    let table = door_sound_table(&mut b);
    assert_eq!(
        table.len(),
        3,
        "the keys precached 3 of the sounds: {table:?}"
    );
    let idx = |n: &str| table.iter().find(|(m, _)| *m == n).unwrap().1;
    b.run(|game, eng| {
        let door = find(eng, "func_door");
        let p0 = eng.client_edict(0);
        game.touch(eng, door, p0);
    });
    b.step(20);
    let got = sounds(&b, &table);
    assert!(
        got.iter()
            .any(|s| s.0 == 3 && s.1 == "buttons/button3.wav" && s.2 == 255),
        "unlocked sound on CHAN_ITEM: {got:?}"
    );
    assert!(
        got.iter().any(|s| s.0 == 6 && s.1 == "doors/doormove3.wav"),
        "moving sound on CHAN_STATIC: {got:?}"
    );
    assert!(
        got.iter().any(|s| s.0 == 6 && s.1 == "doors/doorstop2.wav"),
        "arrived sound on CHAN_STATIC: {got:?}"
    );
    let _ = idx;
}

/// A named door is somebody's target: touching it only plays the locked sound (`DoorTouch`,
/// mp.dll `0x1006E300`) and does not open it.
#[test]
fn gap_086_touching_a_named_door_plays_the_locked_sound_and_does_not_open_it() {
    let mut b = world_bench(vec![entity(&[
        ("classname", "func_door"),
        ("targetname", "vault"),
        ("origin", "300 300 0"),
        ("movesnd", "3"),
        ("locked_sound", "2"),
    ])]);
    let table = door_sound_table(&mut b);
    b.run(|game, eng| {
        let door = find(eng, "func_door");
        let p0 = eng.client_edict(0);
        game.touch(eng, door, p0);
        game.touch(eng, door, p0);
        assert_eq!(eng.ent(door).unwrap().velocity, Vec3::ZERO);
    });
    b.step(10);
    let got = sounds(&b, &table);
    let locked: Vec<_> = got
        .iter()
        .filter(|s| s.0 == 3 && s.1 == "buttons/button2.wav")
        .collect();
    assert_eq!(locked.len(), 1, "debounced for 3 s: {got:?}");
    assert!(
        got.iter().all(|s| s.1 != "doors/doormove3.wav"),
        "it did not open: {got:?}"
    );
}

/// The rotating door's swing side (mp.dll `DoorGoUp` `0x1006DD70`): the activator's place against
/// the door's box decides, and a door reversed while closing swings the other way.
#[test]
fn gap_086_rotating_door_swings_away_from_the_activator() {
    let mut b = world_bench(vec![entity(&[
        ("classname", "func_door_rotating"),
        ("origin", "0 500 0"),
        ("distance", "90"),
        ("speed", "90"),
    ])]);
    let signs: Vec<f32> = [Vec3::new(32.0, 460.0, 0.0), Vec3::new(32.0, 540.0, 0.0)]
        .into_iter()
        .map(|pos| {
            b.run(move |game, eng| {
                let door = find(eng, "func_door_rotating");
                // Closed again.
                game.restart_round_now(eng);
                let id = eng.client_edict(0);
                eng.set_origin(id, pos);
                eng.set_size(
                    door,
                    Vec3::new(-32.0, -4.0, 0.0),
                    Vec3::new(32.0, 4.0, 64.0),
                );
                game.test_use_entity_by(eng, door, id);
                eng.ent(door).unwrap().avelocity.y
            })
        })
        .collect();
    assert!(signs[0] != 0.0 && signs[1] != 0.0, "{signs:?}");
    assert!(
        signs[0].signum() != signs[1].signum(),
        "the two sides swing opposite ways: {signs:?}"
    );
}

/// "Double doors": two `func_door_rotating` with one `targetname` are one door to a trigger (both
/// open from one `fire_targets`), a blocked piece reverses its partner, and touching a named one
/// does nothing by itself (mp.dll `CBaseDoor::Blocked` `0x1006D820`).
#[test]
fn gap_086_double_rotating_doors_share_targetname_open_and_reverse_together() {
    let mut b = world_bench(vec![
        entity(&[
            ("classname", "func_door_rotating"),
            ("targetname", "pair"),
            ("origin", "0 300 0"),
            ("distance", "90"),
            ("speed", "90"),
        ]),
        entity(&[
            ("classname", "func_door_rotating"),
            ("targetname", "pair"),
            ("origin", "64 300 0"),
            ("distance", "90"),
            ("speed", "90"),
        ]),
    ]);
    b.run(|game, eng| {
        let mut cursor = None;
        let mut doors = Vec::new();
        while let Some(d) = eng.find_by_classname(cursor, "func_door_rotating") {
            cursor = Some(d);
            doors.push(d);
        }
        assert_eq!(doors.len(), 2);
        let p0 = eng.client_edict(0);
        // Touch alone does not open a named door.
        game.touch(eng, doors[0], p0);
        assert_eq!(eng.ent(doors[0]).unwrap().avelocity, Vec3::ZERO);
        cs_game::targets::fire_targets(
            game.state_mut(),
            eng,
            "pair",
            Some(p0),
            None,
            cs_game::entity::UseType::Toggle,
            0.0,
        );
        for d in &doors {
            assert!(eng.ent(*d).unwrap().avelocity.length() > 1.0, "both open");
        }
        // Blocking the first reverses the second.
        let before = eng.ent(doors[1]).unwrap().avelocity;
        game.blocked(eng, doors[0], p0);
        let after = eng.ent(doors[1]).unwrap().avelocity;
        assert!(
            before.dot(after) < 0.0 || after == Vec3::ZERO,
            "{before:?} -> {after:?}"
        );
    });
}

/// `func_button` (mp.dll `ButtonActivate` `0x1005AEC0`): its own sound on `CHAN_VOICE` (2)
/// first, the unlocked sound on `CHAN_ITEM` (3) after it.
#[test]
fn gap_086_button_plays_its_sound_then_the_unlocked_sound() {
    let mut b = world_bench(vec![entity(&[
        ("classname", "func_button"),
        ("origin", "300 300 0"),
        ("sounds", "9"),
        ("unlocked_sound", "1"),
    ])]);
    let table = door_sound_table(&mut b);
    b.run(|game, eng| {
        let button = find(eng, "func_button");
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, button, p0);
    });
    b.step(5);
    let got = sounds(&b, &table);
    assert!(
        got.iter().any(|s| s.0 == 2 && s.1 == "buttons/button9.wav"),
        "{got:?}"
    );
    assert!(
        got.iter().any(|s| s.0 == 3 && s.1 == "buttons/button1.wav"),
        "{got:?}"
    );
}

// ---- GAP-090 / 240

/// `CFuncTrackTrain` (retail): no use key (`FCAP_DIRECTIONAL_USE` only), and the nose points
/// along the path plus 180 degrees of yaw ("The train actually points west").
#[test]
fn gap_240_tracktrain_has_no_use_key_and_points_along_its_path_plus_180() {
    let mut b = world_bench(vec![
        entity(&[
            ("classname", "path_track"),
            ("targetname", "p1"),
            ("target", "p2"),
            ("origin", "0 800 0"),
        ]),
        entity(&[
            ("classname", "path_track"),
            ("targetname", "p2"),
            ("origin", "0 1000 0"),
        ]),
        entity(&[
            ("classname", "func_tracktrain"),
            ("target", "p1"),
            ("origin", "0 800 0"),
            ("speed", "200"),
            ("startspeed", "100"),
        ]),
    ]);
    b.step(30);
    b.run(|_, eng| {
        let train = find(eng, "func_tracktrain");
        let caps = cs_game::entity::object_caps_of(eng, train);
        assert_eq!(caps & cs_game::entity::FCAP_IMPULSE_USE, 0);
        assert_eq!(
            caps & cs_game::entity::FCAP_DIRECTIONAL_USE,
            cs_game::entity::FCAP_DIRECTIONAL_USE
        );
        // Heading +Y is yaw 90, the model's nose is 180 away.
        let yaw = eng.ent(train).unwrap().angles.y;
        assert!((yaw - 270.0).abs() < 1.0, "yaw {yaw}");
    });
}

/// `GAP-240` (`mp.dll:0x10093500`, `0x10091524`, `0x10001af0`):
/// - `CFuncTrackTrain::Use` ignores `SF_TRACKTRAIN_NOCONTROL` and player activators (map buttons
///   pass the player as activator and must still toggle start/stop).
/// - `SF_TRACKTRAIN_NOCONTROL` is enforced ONLY in `CFuncTrackTrain::OnControls`.
/// - `CFuncTrainControls::ObjectCaps` returns `0`.
#[test]
fn gap_240_nocontrol_tracktrain_toggles_on_use_but_blocks_on_controls() {
    let mut b = world_bench(vec![
        entity(&[
            ("classname", "path_track"),
            ("targetname", "q1"),
            ("target", "q2"),
            ("origin", "0 800 0"),
        ]),
        entity(&[
            ("classname", "path_track"),
            ("targetname", "q2"),
            ("origin", "0 1000 0"),
        ]),
        entity(&[
            ("classname", "func_tracktrain"),
            ("targetname", "nocontrol_train"),
            ("target", "q1"),
            ("origin", "0 800 0"),
            ("speed", "200"),
            ("spawnflags", "2"),
        ]),
        entity(&[
            ("classname", "func_tracktrain"),
            ("targetname", "ctrl_train"),
            ("target", "q1"),
            ("origin", "0 800 0"),
            ("speed", "200"),
        ]),
        entity(&[
            ("classname", "func_traincontrols"),
            ("target", "ctrl_train"),
            ("origin", "0 800 0"),
        ]),
    ]);
    b.step(30);
    b.run(|game, eng| {
        let nocontrol = named(eng, "func_tracktrain", "nocontrol_train");
        let controllable = named(eng, "func_tracktrain", "ctrl_train");
        let controls = find(eng, "func_traincontrols");
        assert_eq!(
            cs_game::entity::object_caps_of(eng, controls),
            0,
            "retail CFuncTrainControls::ObjectCaps returns 0 (mp.dll:0x10001af0)"
        );

        let p0 = eng.client_edict(0);
        let base_org = eng.ent(controllable).unwrap().origin;
        eng.set_size(
            controllable,
            Vec3::new(-16.0, 0.0, -16.0),
            Vec3::new(16.0, 32.0, 16.0),
        );
        eng.set_origin(p0, eng.ent(nocontrol).unwrap().origin);
        assert!(
            !cs_game::entity::on_controls_of(eng, nocontrol, p0),
            "SF_TRACKTRAIN_NOCONTROL must return false from OnControls"
        );
        // Retail `mp.dll:0x100915d7`: local Y is `-offset.dot(right)` (left-handed `v_right` is
        // `(0, -1, 0)` at angles=0). With asymmetric control box `y in [0, 32]`:
        // `+Y` (+16) MUST be inside (`local.y = +16`), `-Y` (-16) MUST be outside (`local.y = -16`).
        eng.ent_mut(controllable).unwrap().angles = Vec3::ZERO;
        eng.set_origin(p0, base_org + Vec3::new(0.0, 16.0, 0.0));
        assert!(
            cs_game::entity::on_controls_of(eng, controllable, p0),
            "offset (0, +16, 0) at angles=(0,0,0) has local.y=+16 inside [0, 32]"
        );
        eng.set_origin(p0, base_org + Vec3::new(0.0, -16.0, 0.0));
        assert!(
            !cs_game::entity::on_controls_of(eng, controllable, p0),
            "offset (0, -16, 0) at angles=(0,0,0) has local.y=-16 outside [0, 32]"
        );
        // Rotated `angles = (0, 90, 0)`: `forward = (0, 1, 0)`, `right = (1, 0, 0)`, so
        // `-offset.dot(right) = -offset.x`. Thus `(-16, 0, 0)` -> local.y = +16 (inside) and
        // `(+16, 0, 0)` -> local.y = -16 (outside).
        eng.ent_mut(controllable).unwrap().angles = Vec3::new(0.0, 90.0, 0.0);
        eng.set_origin(p0, base_org + Vec3::new(-16.0, 0.0, 0.0));
        assert!(
            cs_game::entity::on_controls_of(eng, controllable, p0),
            "offset (-16, 0, 0) at yaw=90 has local.y=+16 inside [0, 32]"
        );
        eng.set_origin(p0, base_org + Vec3::new(16.0, 0.0, 0.0));
        assert!(
            !cs_game::entity::on_controls_of(eng, controllable, p0),
            "offset (+16, 0, 0) at yaw=90 has local.y=-16 outside [0, 32]"
        );

        // `Use` toggles start/stop even when `activator` is a player and `NOCONTROL` is set.
        game.test_use_entity_by(eng, nocontrol, p0);
        assert!(
            eng.ent(nocontrol).unwrap().velocity.length() > 100.0,
            "Use(Toggle) with player activator must start a NOCONTROL tracktrain"
        );
        game.test_use_entity_by(eng, nocontrol, p0);
        assert_eq!(
            eng.ent(nocontrol).unwrap().velocity,
            Vec3::ZERO,
            "second Use(Toggle) must stop the tracktrain"
        );
    });
}

/// `GAP-090` (`mp.dll:0x10093690`, `0x10091960`, `0x100782b0`):
/// - `CFuncTrain::Use` ignores `useType` and unconditionally toggles start/stop.
/// - `CFuncPlat::PlatUse` responds only at `AT_TOP`/`AT_BOTTOM` (never reverses mid-flight).
/// - `CPushable::Use` breaks a `SF_PUSH_BREAKABLE` crate when activated by a non-player.
#[test]
fn gap_090_train_unconditional_use_plat_no_midflight_reverse_and_pushable_break_use() {
    let mut b = world_bench(vec![
        entity(&[
            ("classname", "path_corner"),
            ("targetname", "tc1"),
            ("target", "tc2"),
            ("origin", "0 800 0"),
        ]),
        entity(&[
            ("classname", "path_corner"),
            ("targetname", "tc2"),
            ("origin", "0 1400 0"),
        ]),
        entity(&[
            ("classname", "func_train"),
            ("targetname", "t_named"),
            ("target", "tc1"),
            ("origin", "0 800 0"),
            ("speed", "200"),
        ]),
        entity(&[
            ("classname", "func_plat"),
            ("targetname", "p_tog"),
            ("origin", "0 400 0"),
            ("height", "200"),
            ("speed", "100"),
            ("spawnflags", "1"),
        ]),
        entity(&[
            ("classname", "func_pushable"),
            ("targetname", "push_brk"),
            ("origin", "200 400 0"),
            ("spawnflags", "128"),
            ("health", "50"),
        ]),
    ]);
    b.step(20);
    b.run(|game, eng| {
        // Named `func_train` starts stopped (`retrigger == true`); `UseType::On` must start it
        // and `UseType::Off` (or even another `UseType::On`) must stop it unconditionally.
        let train = named(eng, "func_train", "t_named");
        assert_eq!(eng.ent(train).unwrap().velocity, Vec3::ZERO);
        game.test_use_entity_typed(eng, train, cs_game::entity::UseType::On);
        assert!(
            eng.ent(train).unwrap().velocity.y > 100.0,
            "UseType::On must start a stopped func_train"
        );
        game.test_use_entity_typed(eng, train, cs_game::entity::UseType::On);
        assert_eq!(
            eng.ent(train).unwrap().velocity,
            Vec3::ZERO,
            "CFuncTrain::Use ignores useType and toggles back to stopped"
        );
        game.test_use_entity_typed(eng, train, cs_game::entity::UseType::Off);
        assert!(
            eng.ent(train).unwrap().velocity.y > 100.0,
            "UseType::Off on stopped func_train also toggles to moving"
        );

        // `func_plat` (SF_PLAT_TOGGLE): `ShouldToggle(useType, state == AT_BOTTOM)` gates
        // `UseType::On` when already `AT_BOTTOM`; `UseType::Toggle` moves up and a second
        // `Use` mid-flight must NOT reverse.
        let plat = named(eng, "func_plat", "p_tog");
        game.test_use_entity_typed(eng, plat, cs_game::entity::UseType::On);
        assert_eq!(
            eng.ent(plat).unwrap().velocity,
            Vec3::ZERO,
            "toggle plat at AT_BOTTOM ignores UseType::On per mp.dll:0x10091978"
        );
        game.test_use_entity(eng, plat);
        let vz_up = eng.ent(plat).unwrap().velocity.z;
        assert!(vz_up > 50.0, "plat should move up: {vz_up}");
        game.test_use_entity(eng, plat);
        assert!(
            eng.ent(plat).unwrap().velocity.z > 50.0,
            "mid-flight Use must not reverse func_plat"
        );

        // `func_pushable` with `SF_PUSH_BREAKABLE` (128) breaks when used by a non-player.
        let push = named(eng, "func_pushable", "push_brk");
        assert_ne!(eng.ent(push).unwrap().solid, cs_engine::consts::SOLID_NOT);
        game.test_use_entity(eng, push);
        assert_eq!(
            eng.ent(push).unwrap().solid,
            cs_engine::consts::SOLID_NOT,
            "non-player Use must shatter SF_PUSH_BREAKABLE func_pushable"
        );
    });
}

/// `CFuncTrain` (`Next`/`Wait`, mp.dll `plats.cpp`): the speed of the corner left, a corner's
/// `wait`, the corner's `message` fired on arrival, the stop at the end of the path and the
/// `plats/*` sounds.
#[test]
fn gap_090_func_train_follows_corner_speed_wait_and_stops_at_the_end() {
    let mut b = world_bench(vec![
        entity(&[
            ("classname", "path_corner"),
            ("targetname", "c1"),
            ("target", "c2"),
            ("origin", "0 800 0"),
            ("speed", "400"),
            ("wait", "1"),
        ]),
        entity(&[
            ("classname", "path_corner"),
            ("targetname", "c2"),
            ("origin", "0 1200 0"),
            ("speed", "50"),
        ]),
        entity(&[
            ("classname", "func_train"),
            ("target", "c1"),
            ("origin", "0 800 0"),
            ("speed", "100"),
            ("movesnd", "3"),
            ("stopsnd", "2"),
        ]),
    ]);
    let table: Vec<(&str, u16)> = b.run(|_, eng| {
        ["plats/elevmove1.wav", "plats/bigstop2.wav"]
            .iter()
            .filter_map(|n| eng.sound_index(n).map(|i| (*n, i)))
            .collect()
    });
    assert_eq!(table.len(), 2, "{table:?}");
    // At 400 u/s over 400 units it needs a second; the corner's speed, not the train's 100.
    let v = b.run(|_, eng| eng.ent(find(eng, "func_train")).unwrap().velocity);
    assert!(v.y > 300.0, "uses the corner's speed 400: {v:?}");
    b.step(frames(5.0));
    let (pos, vel) = b.run(|_, eng| {
        let t = eng.ent(find(eng, "func_train")).unwrap();
        (t.origin, t.velocity)
    });
    assert!(
        (pos.y - 1200.0).abs() < 2.0,
        "ended on the last corner: {pos:?}"
    );
    assert_eq!(vel, Vec3::ZERO, "dead end: the train stays");
    let got = sounds(&b, &table);
    assert!(
        got.iter().any(|s| s.0 == 6 && s.1 == "plats/elevmove1.wav"),
        "{got:?}"
    );
    assert!(
        got.iter().any(|s| s.0 == 2 && s.1 == "plats/bigstop2.wav"),
        "{got:?}"
    );
}

/// `CFuncPlat` (`GoUp`, `HitTop`): movement sound on `CHAN_STATIC`, the stop sound on
/// `CHAN_WEAPON` when it arrives.
#[test]
fn gap_090_func_plat_plays_move_and_stop_sounds() {
    let mut b = world_bench(vec![entity(&[
        ("classname", "func_plat"),
        ("targetname", "lift"),
        ("origin", "300 300 0"),
        ("movesnd", "4"),
        ("stopsnd", "1"),
        ("height", "100"),
    ])]);
    let table: Vec<(&str, u16)> = b.run(|_, eng| {
        ["plats/elevmove2.wav", "plats/bigstop1.wav"]
            .iter()
            .filter_map(|n| eng.sound_index(n).map(|i| (*n, i)))
            .collect()
    });
    assert_eq!(table.len(), 2);
    b.run(|game, eng| {
        let plat = find(eng, "func_plat");
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, plat, p0);
    });
    b.step(frames(2.0));
    let got = sounds(&b, &table);
    assert!(
        got.iter().any(|s| s.0 == 6 && s.1 == "plats/elevmove2.wav"),
        "{got:?}"
    );
    assert!(
        got.iter().any(|s| s.0 == 1 && s.1 == "plats/bigstop1.wav"),
        "{got:?}"
    );
}

#[allow(dead_code)]
fn unused(_: &Bench) {
    let _ = (named, FL_PROXY);
}
