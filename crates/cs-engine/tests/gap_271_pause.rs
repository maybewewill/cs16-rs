//! GAP-271: the match pause. A client's `pause`, `setpause` and `unpause` commands (hw.dll build
//! 10210, `Host_TogglePause_f` `0x101D05B0`, `0x101CE970`, `0x101D0640`) pause the server, the
//! commands of every player are cleared while it is paused (`SV_ParseMove` `0x1021B249`), and a
//! new map starts unpaused (`SV_SpawnServer` `0x1020EC81`).

mod common;

use common::{FRAME, Harness};
use cs_engine::ServerMap;
use cs_probe::{ProbeClient, ProbeState};
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::messages::SvcMessage;
use cs_transport::LoopbackEndpoint;

type Probe = ProbeClient<LoopbackEndpoint>;

const IN_ATTACK: u16 = 1;

fn joined(h: &mut Harness, name: &str) -> Probe {
    let mut probe = h.add_probe(name);
    h.step(&mut [&mut probe], 200);
    assert_eq!(probe.state(), &ProbeState::InGame);
    probe
}

fn setpauses(probe: &Probe) -> Vec<bool> {
    probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::SetPause(p) => Some(*p),
            _ => None,
        })
        .collect()
}

fn prints(probe: &Probe) -> Vec<String> {
    probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::Print(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

fn origin_x(h: &Harness, slot: u8) -> f32 {
    let edicts = h.server.edicts();
    edicts.get(edicts.client(slot)).unwrap().vars.origin.x
}

/// A command that walks forward and fires.
fn walk_and_fire() -> GoldSrcUserCmd {
    GoldSrcUserCmd {
        msec: 10,
        forwardmove: 250.0,
        buttons: IN_ATTACK,
        impulse: 101,
        ..Default::default()
    }
}

#[test]
fn gap_271_a_client_pause_command_pauses_tells_everybody_and_toggles_back() {
    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "Alice");
    let mut b = joined(&mut h, "Bob");
    a.clear_messages();
    b.clear_messages();
    let frames = h.server.game().start_frame_calls;

    a.send_stringcmd("pause");
    h.step(&mut [&mut a, &mut b], 5);
    assert!(h.server.is_paused());
    // Both clients are told, and told who paused; the game saw nothing of the command.
    assert_eq!(setpauses(&a), [true]);
    assert_eq!(setpauses(&b), [true]);
    assert!(
        prints(&b).iter().any(|t| t == "Alice paused the game\n"),
        "{:?}",
        prints(&b)
    );
    assert!(a.core().server_paused() && b.core().server_paused());
    assert!(!h.server.game().commands.iter().any(|c| c[0] == "pause"));
    // The game's frames stand still while paused.
    let paused_at = h.server.game().start_frame_calls;
    h.step(&mut [&mut a, &mut b], 20);
    assert_eq!(h.server.game().start_frame_calls, paused_at);
    assert!(paused_at >= frames);

    b.send_stringcmd("pause");
    h.step(&mut [&mut a, &mut b], 5);
    assert!(!h.server.is_paused());
    assert_eq!(setpauses(&a), [true, false]);
    assert!(prints(&a).iter().any(|t| t == "Bob unpaused the game\n"));
    assert!(!a.core().server_paused());
    h.step(&mut [&mut a, &mut b], 20);
    assert!(
        h.server.game().start_frame_calls > paused_at,
        "the game runs again"
    );
}

#[test]
fn gap_271_pausable_zero_refuses_pause_and_ignores_setpause_and_unpause() {
    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "Alice");
    h.server.set_cvar("pausable", "0");
    a.clear_messages();
    a.send_stringcmd("pause");
    h.step(&mut [&mut a], 5);
    assert!(!h.server.is_paused());
    assert_eq!(prints(&a), ["Pause not allowed.\n"]);
    assert!(setpauses(&a).is_empty());
    a.clear_messages();
    a.send_stringcmd("setpause");
    h.step(&mut [&mut a], 5);
    assert!(!h.server.is_paused());
    assert!(prints(&a).is_empty() && setpauses(&a).is_empty());
}

#[test]
fn gap_271_setpause_and_unpause_set_the_state_without_a_message() {
    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "Alice");
    a.clear_messages();
    a.send_stringcmd("setpause");
    h.step(&mut [&mut a], 5);
    assert!(h.server.is_paused());
    // Again: no "already paused" answer, the state goes out again.
    a.send_stringcmd("setpause");
    h.step(&mut [&mut a], 5);
    assert_eq!(setpauses(&a), [true, true]);
    assert!(prints(&a).is_empty());
    a.send_stringcmd("unpause");
    h.step(&mut [&mut a], 5);
    assert!(!h.server.is_paused());
    assert_eq!(setpauses(&a), [true, true, false]);
}

#[test]
fn gap_271_a_paused_server_runs_no_movement_no_fire_and_no_impulse() {
    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "Alice");
    let start = origin_x(&h, 0);
    a.send_stringcmd("setpause");
    h.step(&mut [&mut a], 5);
    assert!(h.server.is_paused());

    let before = h.server.game().usercmd_cmds.len();
    for _ in 0..30 {
        a.queue_cmd(walk_and_fire());
        h.step(&mut [&mut a], 1);
    }
    h.step(&mut [&mut a], 5);
    // Whatever reached the game was emptied: no time, no move, no buttons.
    let reached = &h.server.game().usercmd_cmds[before..];
    assert!(
        reached
            .iter()
            .all(|c| c.msec == 0 && c.forwardmove == 0.0 && c.buttons == 0),
        "{reached:?}"
    );
    assert_eq!(origin_x(&h, 0), start, "nobody walks while paused");
    // The impulse of a paused (not frozen) player is not cleared by the pause.
    assert!(reached.iter().any(|c| c.impulse == 101), "{reached:?}");

    // Unpaused, the same commands move the player again.
    a.send_stringcmd("unpause");
    h.step(&mut [&mut a], 5);
    for _ in 0..30 {
        a.queue_cmd(walk_and_fire());
        h.step(&mut [&mut a], 1);
    }
    assert!(
        origin_x(&h, 0) > start + 1.0,
        "moved {}",
        origin_x(&h, 0) - start
    );
    let _ = FRAME;
}

#[test]
fn gap_271_a_new_map_starts_unpaused_and_clients_are_not_told() {
    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "Alice");
    a.send_stringcmd("pause");
    h.step(&mut [&mut a], 5);
    assert!(h.server.is_paused());
    a.clear_messages();
    h.server.change_map(ServerMap::stub("second"));
    assert!(!h.server.is_paused(), "SV_SpawnServer clears the pause");
    h.step(&mut [&mut a], 200);
    assert!(
        setpauses(&a).is_empty(),
        "no svc_setpause: the clients reconnect"
    );
}

#[test]
fn gap_271_a_client_that_joins_a_paused_server_is_not_sent_setpause() {
    // Retail `SV_SendServerinfo` (`0x1020DDB0`) and `SV_Spawn_f` (`0x102105A0`) write no
    // `svc_setpause`: the joining client's engine learns of the pause only from a later one.
    let mut h = Harness::new(4);
    let mut a = joined(&mut h, "Alice");
    a.send_stringcmd("pause");
    h.step(&mut [&mut a], 5);
    assert!(h.server.is_paused());
    let mut late = h.add_probe("Late");
    h.step(&mut [&mut a, &mut late], 200);
    assert_eq!(late.state(), &ProbeState::InGame);
    assert!(setpauses(&late).is_empty(), "{:?}", setpauses(&late));
    assert!(h.server.is_paused());
}
