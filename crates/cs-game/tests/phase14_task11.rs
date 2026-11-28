//! Phase 14 Task 11 server/game integration tests:
//! `HealthInfo` and `Account` observer anti-leak rules and `.dem` replay inclusion.

mod common;

use cs_assets::bsp::Entity;
use cs_cvar::CVarRegistry;
use cs_engine::consts::FL_PROXY;
use cs_engine::{EdictId, GameDll, Server, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_game::player::Team;
use cs_probe::{ProbeClient, ProbeConfig, ProbeState};
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::DeltaRegistry;
use cs_proto48::messages::SvcMessage;
use cs_proto48::usermsg::CsUserMsg;
use cs_transport::{LoopbackEndpoint, LoopbackHub, PeerAddr};

fn entity(pairs: &[(&str, &str)]) -> Entity {
    Entity {
        properties: pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<Vec<_>>(),
    }
}

struct MultiBench {
    server: Server<common::Rig>,
    hub: LoopbackHub,
    probes: Vec<ProbeClient<LoopbackEndpoint>>,
    now: f64,
}

impl MultiBench {
    fn new(slots: u8) -> Self {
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
        let mut entities = vec![entity(&[("classname", "worldspawn")])];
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

    fn usermsgs(&self, probe_idx: usize) -> Vec<CsUserMsg> {
        self.probes[probe_idx]
            .messages()
            .iter()
            .filter_map(|m| match m {
                SvcMessage::UserMsg { decoded, .. } => Some(decoded.clone()),
                _ => None,
            })
            .collect()
    }
}

/// Retail Build 10210 sends `HealthInfo` and `Account` from `UpdateClientData` to every player,
/// by `mp_scoreboard_showhealth` / `mp_scoreboard_showmoney` (default 3: the player's own team
/// sees the value, anybody else gets -1; 5 adds the spectators). Nothing goes to an observer
/// because it observes, and nothing is a separate "replay" message (mp.dll `0x100A3B50`).
#[test]
fn gap_062_health_info_and_account_follow_the_scoreboard_settings_not_the_observer_state() {
    let mut b = MultiBench::new(6);
    let ct_live = b.join("CT_Live");
    let t_live = b.join("T_Live");
    let pure_spec = b.join("PureSpec");
    let ct_dead_obs = b.join("CT_Dead");
    let hltv_proxy = b.join("HLTV_Proxy");

    b.server.game_mut().actions.push(Box::new(move |game, eng| {
        eng.set_cvar("mp_forcecamera", "1");
        let proxy_edict: EdictId = eng.client_edict(hltv_proxy as u8);
        if let Some(v) = eng.ent_mut(proxy_edict) {
            v.flags |= FL_PROXY;
        }
        assert!(game.spawn_player(eng, ct_live as u8, Team::Ct, 0));
        assert!(game.spawn_player(eng, t_live as u8, Team::Terrorist, 0));
        assert!(game.spawn_player(eng, ct_dead_obs as u8, Team::Ct, 0));
        game.client_command(eng, pure_spec as u8, &["jointeam".into(), "6".into()]);
        game.client_command(eng, ct_dead_obs as u8, &["kill".into()]);
    }));
    b.step(350);
    b.server.game_mut().actions.push(Box::new(move |game, eng| {
        game.client_command(eng, ct_dead_obs as u8, &["kill".into()]);
    }));
    b.step(400);
    assert!(
        !b.server.game().game.state().players[ct_dead_obs]
            .as_ref()
            .unwrap()
            .alive
    );

    let seen = [
        b.usermsgs(ct_live).len(),
        b.usermsgs(t_live).len(),
        b.usermsgs(pure_spec).len(),
        b.usermsgs(ct_dead_obs).len(),
        b.usermsgs(hltv_proxy).len(),
    ];
    b.server.game_mut().actions.push(Box::new(move |game, eng| {
        eng.set_cvar("mp_buy_anywhere", "1");
        assert!(game.damage_player(eng, ct_live as u8, None, 37.0, 0));
        assert!(game.damage_player(eng, t_live as u8, None, 59.0, 0));
        game.client_command(eng, ct_live as u8, &["vest".into()]);
        game.client_command(eng, t_live as u8, &["vest".into()]);
    }));
    b.step(20);
    let ct_id = (ct_live + 1) as u8;
    let t_id = (t_live + 1) as u8;
    let of = |idx: usize, from: usize| b.usermsgs(idx)[from..].to_vec();
    let health_of = |msgs: &[CsUserMsg], id: u8| -> Vec<i32> {
        msgs.iter()
            .filter_map(|m| match m {
                CsUserMsg::HealthInfo { player_id, health } if *player_id == id => Some(*health),
                _ => None,
            })
            .collect()
    };
    let account_of = |msgs: &[CsUserMsg], id: u8| -> Vec<i32> {
        msgs.iter()
            .filter_map(|m| match m {
                CsUserMsg::Account { player_id, amount } if *player_id == id => Some(*amount),
                _ => None,
            })
            .collect()
    };
    let (ct_msgs, t_msgs) = (of(ct_live, seen[0]), of(t_live, seen[1]));
    let (spec_msgs, dead_msgs, hltv_msgs) = (
        of(pure_spec, seen[2]),
        of(ct_dead_obs, seen[3]),
        of(hltv_proxy, seen[4]),
    );

    // The team sees a teammate's health and money, the dead and the living alike.
    for (label, msgs) in [("live CT itself", &ct_msgs), ("dead CT", &dead_msgs)] {
        assert!(health_of(msgs, ct_id).contains(&63), "{label}: {msgs:?}");
        assert!(account_of(msgs, ct_id).contains(&150), "{label}: {msgs:?}");
    }
    // An enemy only ever gets -1 (it is told that the update happened, not what it says).
    assert!(
        health_of(&t_msgs, ct_id).iter().all(|h| *h == -1),
        "{t_msgs:?}"
    );
    assert!(account_of(&t_msgs, ct_id).iter().all(|a| *a == -1));
    assert!(
        health_of(&ct_msgs, t_id).iter().all(|h| *h == -1),
        "{ct_msgs:?}"
    );
    assert!(health_of(&dead_msgs, t_id).iter().all(|h| *h == -1));
    // With the default 3 a spectator or the proxy is no teammate of anybody.
    for (label, msgs) in [("spectator", &spec_msgs), ("hltv", &hltv_msgs)] {
        assert!(
            health_of(msgs, ct_id).iter().all(|h| *h == -1),
            "{label}: {msgs:?}"
        );
        assert!(health_of(msgs, t_id).iter().all(|h| *h == -1), "{label}");
    }

    // 5: the team and the spectators.
    let before = b.usermsgs(pure_spec).len();
    b.server.game_mut().actions.push(Box::new(move |game, eng| {
        eng.set_cvar("mp_scoreboard_showhealth", "5");
        eng.set_cvar("mp_scoreboard_showmoney", "5");
        assert!(game.damage_player(eng, t_live as u8, None, 12.0, 0));
    }));
    b.step(20);
    let after = b.usermsgs(pure_spec)[before..].to_vec();
    assert!(
        health_of(&after, t_id).iter().any(|h| *h > 0),
        "showhealth 5 lets the spectator see: {after:?}"
    );
    let ct_after = b.usermsgs(ct_live);
    assert!(
        health_of(&ct_after[seen[0]..], t_id)
            .iter()
            .all(|h| *h == -1),
        "but not the enemy team"
    );
}
