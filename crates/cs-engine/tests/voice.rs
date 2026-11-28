mod common;

use common::{Harness, TestGame};
use cs_probe::ProbeState;
use cs_proto48::messages::SvcMessage;

#[test]
fn server_voice_init_relay_vban_and_enable_flag() {
    let mut h = Harness::with_game(4, TestGame::default());
    let mut a = h.add_probe("Alice");
    let mut b = h.add_probe("Bob");
    h.step(&mut [&mut a, &mut b], 200);
    assert_eq!(a.state(), &ProbeState::InGame);
    assert_eq!(b.state(), &ProbeState::InGame);

    assert!(
        a.messages().iter().any(|m| matches!(
            m,
            SvcMessage::VoiceInit { codec, quality } if codec == "voice_opus" && *quality == 3
        )),
        "spawn tail must advertise sv_voicecodec and sv_voicequality"
    );

    a.clear_messages();
    b.clear_messages();

    let payload = vec![0x43, 0x53, 0x56, 0x4F, 1, 2, 3, 4];
    a.core_mut().send_voice_data(&payload);
    h.step(&mut [&mut a, &mut b], 20);

    assert!(
        b.messages().iter().any(|m| matches!(
            m,
            SvcMessage::VoiceData { player_slot: 0, data } if *data == payload
        )),
        "Bob must receive Alice's voice packet"
    );
    assert!(
        !a.messages().iter().any(|m| matches!(m, SvcMessage::VoiceData { .. })),
        "server must not echo sender's voice packet back to sender"
    );
    assert!(
        !b.core().fx().voice.pending().is_empty(),
        "clientcore VoiceQueue must record incoming VoiceData events"
    );

    // Bob mutes slot 0 via vban 1.
    b.clear_messages();
    b.send_stringcmd("vban 1");
    h.step(&mut [&mut a, &mut b], 10);

    a.core_mut().send_voice_data(&[9, 8, 7, 6]);
    h.step(&mut [&mut a, &mut b], 20);
    assert!(
        !b.messages().iter().any(|m| matches!(m, SvcMessage::VoiceData { .. })),
        "vban 1 must mute slot 0 for Bob"
    );

    // Unban, disable sv_voiceenable, and ensure relay stops.
    b.send_stringcmd("vban 0");
    h.step(&mut [&mut a, &mut b], 10);
    h.server.set_cvar("sv_voiceenable", "0");
    b.clear_messages();
    a.core_mut().send_voice_data(&[5, 6, 7, 8]);
    h.step(&mut [&mut a, &mut b], 20);
    assert!(
        !b.messages().iter().any(|m| matches!(m, SvcMessage::VoiceData { .. })),
        "sv_voiceenable 0 must block relay"
    );
}

/// What each of `probes` got of the voice of the sender, as the slots it came from.
fn voice_from(probe: &cs_probe::ProbeClient<cs_transport::LoopbackEndpoint>) -> Vec<u8> {
    probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::VoiceData { player_slot, .. } => Some(*player_slot),
            _ => None,
        })
        .collect()
}

#[test]
fn gap_002_a_game_that_keeps_the_masks_decides_who_hears_a_speaker() {
    let game = TestGame {
        manages_voice: true,
        ..TestGame::default()
    };
    let mut h = Harness::with_game(4, game);
    let mut a = h.add_probe("Alice");
    let mut b = h.add_probe("Bob");
    let mut c = h.add_probe("Carol");
    h.step(&mut [&mut a, &mut b, &mut c], 300);
    assert_eq!(c.state(), &ProbeState::InGame);
    for p in [&mut a, &mut b, &mut c] {
        p.clear_messages();
    }

    // Nobody listens to anybody until the game says so (a fresh connection's mask is 0).
    a.core_mut().send_voice_data(&[1, 2, 3, 4]);
    h.step(&mut [&mut a, &mut b, &mut c], 20);
    assert!(voice_from(&b).is_empty() && voice_from(&c).is_empty());

    // The game: slot 1 (Bob) listens to slot 0, slot 2 (Carol) does not.
    h.server
        .game_mut()
        .act(|eng| assert!(eng.voice_set_client_listening(1, 0, true)));
    h.step(&mut [&mut a, &mut b, &mut c], 3);
    a.core_mut().send_voice_data(&[5, 6, 7, 8]);
    h.step(&mut [&mut a, &mut b, &mut c], 20);
    assert_eq!(voice_from(&b), [0]);
    assert!(voice_from(&c).is_empty());
    assert!(voice_from(&a).is_empty(), "never echoed to the speaker");

    // Taking the listening back stops it; a slot out of range or free changes nothing.
    b.clear_messages();
    h.server.game_mut().act(|eng| {
        assert!(eng.voice_set_client_listening(1, 0, false));
        assert!(!eng.voice_set_client_listening(1, 3, true), "a free slot has no voice");
        assert!(!eng.voice_set_client_listening(1, 200, true));
        assert!(!eng.voice_set_client_listening(200, 0, true));
    });
    h.step(&mut [&mut a, &mut b, &mut c], 3);
    a.core_mut().send_voice_data(&[9, 9, 9, 9]);
    h.step(&mut [&mut a, &mut b, &mut c], 20);
    assert!(voice_from(&b).is_empty());
}

#[test]
fn gap_002_vban_goes_to_the_game_when_it_keeps_the_masks() {
    let game = TestGame {
        manages_voice: true,
        ..TestGame::default()
    };
    let mut h = Harness::with_game(4, game);
    let mut a = h.add_probe("Alice");
    h.step(&mut [&mut a], 200);
    a.send_stringcmd("vban 2");
    h.step(&mut [&mut a], 10);
    assert!(
        h.server
            .game()
            .commands
            .iter()
            .any(|c| c.first().map(String::as_str) == Some("vban") && c.get(1).map(String::as_str) == Some("2")),
        "{:?}",
        h.server.game().commands
    );
}

#[test]
fn gap_002_the_masks_of_a_slot_start_over_with_the_next_connection() {
    let game = TestGame {
        manages_voice: true,
        ..TestGame::default()
    };
    let mut h = Harness::with_game(4, game);
    let mut a = h.add_probe("Alice");
    let mut b = h.add_probe("Bob");
    h.step(&mut [&mut a, &mut b], 300);
    h.server
        .game_mut()
        .act(|eng| assert!(eng.voice_set_client_listening(1, 0, true)));
    h.step(&mut [&mut a, &mut b], 3);
    // Alice leaves and another client takes her slot: Bob does not listen to it.
    a.send_stringcmd("disconnect");
    h.step(&mut [&mut a, &mut b], 30);
    let mut a2 = h.add_probe("Alice2");
    h.step(&mut [&mut a2, &mut b], 300);
    b.clear_messages();
    a2.core_mut().send_voice_data(&[1, 2, 3, 4]);
    h.step(&mut [&mut a2, &mut b], 20);
    assert!(voice_from(&b).is_empty(), "{:?}", voice_from(&b));
}
