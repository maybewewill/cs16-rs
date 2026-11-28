//! GAP-002: who hears whom. The retail `mp.dll`'s voice manager (`CVoiceGameMgr`, with
//! Counter-Strike's `CanPlayerHearPlayer`) sets the engine's listening masks; the engine relays
//! a client's voice only to the clients that listen to it (`SV_ParseVoiceData`). The tests run
//! the real game and real clients: the probes answer the game's `ReqState` with `VModEnable`
//! as the retail client does, and send voice frames with `clc_voicedata`.

mod common;

use common::{Bench, command, spawns};
use cs_engine::EngineApi;
use cs_game::CsGame;
use cs_game::player::Team;
use cs_probe::{ProbeClient, ProbeConfig, ProbeState};
use cs_proto48::crypto::md5_hex;
use cs_proto48::messages::SvcMessage;
use cs_proto48::usermsg::CsUserMsg;
use cs_transport::{LoopbackEndpoint, PacketTransport, PeerAddr};

type Probe = ProbeClient<LoopbackEndpoint>;

/// Frames that make well over one update of the masks (0.3 s) and the clients' answers.
const SETTLE: usize = 80;

struct Table {
    b: Bench,
    /// Probes of slots 1.. (slot 0 is the bench's own).
    others: Vec<Probe>,
}

impl Table {
    fn new(players: u8) -> Self {
        let map = cs_engine::ServerMap::stub_with_entities("test", spawns(8, 8));
        let mut b = Bench::with_slots(map, players);
        b.idle_cmds = true;
        let mut t = Self {
            b,
            others: Vec::new(),
        };
        for n in 1..players {
            let endpoint = t.b.hub.connect();
            let cfg = ProbeConfig {
                name: format!("p{n}"),
                steam_id: 76_561_197_960_265_728 + u64::from(endpoint.id()),
                cdkey_md5_hex: md5_hex(format!("p{n}").as_bytes()),
            };
            let mut probe = ProbeClient::new(endpoint, PeerAddr::Loopback(0), cfg);
            probe.connect();
            t.others.push(probe);
            for _ in 0..400 {
                t.step(1);
                if t.others.last().unwrap().state() == &ProbeState::InGame {
                    break;
                }
            }
            assert_eq!(t.others.last().unwrap().state(), &ProbeState::InGame);
        }
        t
    }

    fn step(&mut self, frames: usize) {
        for _ in 0..frames {
            for p in &mut self.others {
                p.pump(self.b.now);
            }
            self.b.step(1);
        }
    }

    fn probe(&mut self, slot: usize) -> &mut Probe {
        if slot == 0 {
            &mut self.b.probe
        } else {
            &mut self.others[slot - 1]
        }
    }

    /// Slot `slot` joins `team` (1 terrorists, 2 counter-terrorists) with the first class.
    fn join(&mut self, slot: u8, team: u8) {
        command(&mut self.b, slot, &format!("jointeam {team}"));
        command(&mut self.b, slot, "joinclass 1");
    }

    /// Slot `speaker` sends one voice frame; the slots that got it.
    fn talk(&mut self, speaker: usize) -> Vec<usize> {
        let n = 1 + self.others.len();
        for s in 0..n {
            self.probe(s).clear_messages();
        }
        let payload = vec![0x43, 0x53, 0x56, 0x4F, speaker as u8, 2, 3, 4];
        self.probe(speaker).core_mut().send_voice_data(&payload);
        self.step(30);
        (0..n)
            .filter(|&s| {
                self.probe(s).messages().iter().any(|m| {
                    matches!(m, SvcMessage::VoiceData { player_slot, data }
                        if usize::from(*player_slot) == speaker && *data == payload)
                })
            })
            .collect()
    }

    fn run<T: 'static>(
        &mut self,
        f: impl FnOnce(&mut CsGame, &mut EngineApi<'_>) -> T + 'static,
    ) -> T {
        self.b.run(f)
    }

    /// The player of `slot` kills itself (`kill`): dead for the game, `deadflag` set, not yet an
    /// observer.
    fn kill(&mut self, slot: u8) {
        command(&mut self.b, slot, "kill");
    }

    /// What the game state of every slot is: `(deadflag, health, iuser1)`.
    fn states(&mut self) -> Vec<(i32, f32, i32)> {
        self.run(|_, eng| {
            (0..4u8)
                .map(|s| {
                    let v = eng.ent(eng.client_edict(s)).unwrap();
                    (v.deadflag, v.health, v.iuser1)
                })
                .collect::<Vec<_>>()
        })
    }
}

/// Slots 0 and 1 are counter-terrorists, slot 2 a terrorist, slot 3 a counter-terrorist.
fn table() -> Table {
    let mut t = Table::new(4);
    t.join(0, 2);
    t.join(1, 2);
    t.join(2, 1);
    t.join(3, 2);
    // The game commences a new round a few seconds after both teams have players: let it.
    t.step(1000);
    let teams: Vec<_> = (0..4)
        .map(|s| {
            t.b.server.game().game.state().players[s]
                .as_ref()
                .map(|p| p.team)
        })
        .collect();
    assert_eq!(
        teams,
        [
            Some(Team::Ct),
            Some(Team::Ct),
            Some(Team::Terrorist),
            Some(Team::Ct)
        ]
    );
    t
}

#[test]
fn gap_002_without_alltalk_only_the_own_team_hears() {
    let mut t = table();
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "0"));
    t.step(SETTLE);
    // A counter-terrorist is heard by the other counter-terrorists, not by the terrorist, and
    // not by itself.
    assert_eq!(t.talk(0), [1, 3]);
    assert_eq!(t.talk(1), [0, 3]);
    // The terrorist is alone on its side.
    assert_eq!(t.talk(2), Vec::<usize>::new());
}

#[test]
fn gap_002_alltalk_lets_everybody_hear_everybody() {
    let mut t = table();
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "1"));
    t.step(SETTLE);
    assert_eq!(t.talk(0), [1, 2, 3]);
    assert_eq!(t.talk(2), [0, 1, 3]);
    // Any value but 0 counts.
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "2"));
    t.step(SETTLE);
    assert_eq!(t.talk(2), [0, 1, 3]);
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "0"));
    t.step(SETTLE);
    assert_eq!(t.talk(2), Vec::<usize>::new());
}

#[test]
fn gap_002_the_living_hear_the_living_and_the_dead_hear_everybody_of_the_team() {
    let mut t = table();
    t.kill(3);
    t.step(20);
    let st = t.states();
    assert!(st[3].0 != 0 && st[3].1 <= 0.0, "slot 3 is dead: {st:?}");
    // The dead are observers at once (`iuser1` is set), and hear the whole team.
    assert!(st[3].2 != 0, "{st:?}");
    t.step(SETTLE);
    // The living do not hear a dead teammate ...
    assert_eq!(t.talk(3), Vec::<usize>::new());
    // ... the dead one hears the living teammates, and not the other team.
    assert_eq!(t.talk(0), [1, 3]);
    assert_eq!(t.talk(2), Vec::<usize>::new());
    // A second dead teammate: the dead hear each other, the living still hear neither.
    t.kill(1);
    t.step(20 + SETTLE);
    assert_eq!(t.talk(3), [1]);
    assert_eq!(t.talk(1), [3]);
    assert_eq!(t.talk(0), [1, 3]);
}

#[test]
fn gap_002_a_living_observer_hears_the_dead_of_its_team_and_the_other_team_stays_out() {
    let mut t = table();
    t.kill(3);
    t.step(20);
    // Slot 1 is alive and an observer (`iuser1`): it hears the dead teammate that the living
    // slot 0 does not.
    t.run(|_, eng| eng.ent_mut(eng.client_edict(1)).unwrap().iuser1 = 4);
    t.step(SETTLE);
    let st = t.states();
    assert_eq!(st[1], (0, 100.0, 4), "{st:?}");
    assert_eq!(t.talk(3), [1]);
    assert_eq!(t.talk(2), Vec::<usize>::new());
}

#[test]
fn gap_002_vban_is_the_games_mute_and_reaches_the_clients_voice_mask() {
    let mut t = table();
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "1"));
    t.step(SETTLE);
    assert_eq!(t.talk(1), [0, 2, 3]);
    // Slot 0 mutes slot 1 (bit 1): it hears everybody else, not slot 1.
    t.probe(0).send_stringcmd("vban 2");
    t.step(SETTLE);
    assert_eq!(t.talk(1), [2, 3]);
    assert_eq!(t.talk(2), [0, 1, 3]);
    t.probe(0).send_stringcmd("vban 0");
    t.step(SETTLE);
    assert_eq!(t.talk(1), [0, 2, 3]);
}

#[test]
fn gap_002_a_client_that_says_voice_modenable_0_hears_nobody() {
    let mut t = table();
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "1"));
    t.step(SETTLE);
    t.probe(2).send_stringcmd("VModEnable 0");
    t.step(SETTLE);
    assert_eq!(t.talk(0), [1, 3]);
    t.probe(2).send_stringcmd("VModEnable 1");
    t.step(SETTLE);
    assert_eq!(t.talk(0), [1, 2, 3]);
}

#[test]
fn gap_002_sv_voiceenable_0_relays_nothing() {
    let mut t = table();
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "1"));
    t.step(SETTLE);
    t.b.run(|_, eng| eng.set_cvar("sv_voiceenable", "0"));
    assert_eq!(t.talk(0), Vec::<usize>::new());
}

#[test]
fn gap_002_the_clients_are_told_their_voice_mask() {
    let mut t = table();
    t.b.run(|_, eng| eng.set_cvar("sv_alltalk", "0"));
    t.step(SETTLE);
    t.probe(0).clear_messages();
    t.probe(0).send_stringcmd("vban 4");
    t.step(SETTLE);
    // `VoiceMask`: what slot 0 can hear (itself, slots 1 and 3: its team) and what it banned.
    let masks: Vec<(u32, u32)> = t
        .probe(0)
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::UserMsg {
                decoded:
                    CsUserMsg::VoiceMask {
                        audible_mask,
                        server_banned_mask,
                        ..
                    },
                ..
            } => Some((*audible_mask as u32, *server_banned_mask as u32)),
            _ => None,
        })
        .collect();
    assert_eq!(masks.last(), Some(&(0b1011, 0b100)), "{masks:?}");
}

#[allow(dead_code)]
fn _transport<T: PacketTransport>(_: &T) {}
