//! Batch A8 behavioural regression tests in `cs-game` pinned against retail CS 1.6 Build 10210:
//! - GAP-257: `Light::spawn` empty `"pattern" ""` defaults to `"m"` (`mp.dll 0x10082868..0x100828a1`,
//!   `0x10082a39..0x10082a5f`, `0x10082ad3..0x10082b03`) and `worldspawn` `"sounds"` emits
//!   `svc_cdtrack` (`swds.dll / hw.dll 0x1020ddb0`).
//! - GAP-236: spawned human and fake-client players keep `EntVars::colormap == slot + 1`,
//!   matching player spawn baseline (`swds.dll 0x1020eb00`, `baseline_state_from_vars`).

#![forbid(unsafe_code)]

mod common;

use common::{Bench, entity, spawns};
use cs_engine::GameDll;
use cs_game::entity::UseType;
use cs_game::player::Team;
use cs_game::targets::fire_targets;
use cs_proto48::messages::SvcMessage;

#[test]
fn gap_257_light_spawn_empty_pattern_defaults_to_m_and_toggles() {
    let mut ents = spawns(2, 2);
    ents.push(entity(&[
        ("classname", "light"),
        ("targetname", "hall_lamp"),
        ("style", "32"),
        ("pattern", ""),
        ("origin", "0 0 64"),
    ]));
    ents.push(entity(&[
        ("classname", "light_environment"),
        ("targetname", "sun_lamp"),
        ("style", "33"),
        ("pattern", ""),
        ("_light", "255 255 200 200"),
        ("pitch", "-60"),
    ]));

    let mut b = Bench::stub_slots(ents, 4);
    b.step(10);

    let light_styles = |probe: &cs_probe::ProbeClient<cs_transport::LoopbackEndpoint>| {
        probe
            .messages()
            .iter()
            .filter_map(|m| match m {
                SvcMessage::LightStyle { index, pattern } => Some((*index, pattern.clone())),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    let initial = light_styles(&b.probe);
    assert!(
        initial.iter().any(|(idx, pat)| *idx == 32 && pat == "m"),
        "light with empty pattern must default to \"m\", got {initial:?}"
    );
    assert!(
        initial.iter().any(|(idx, pat)| *idx == 33 && pat == "m"),
        "light_environment with empty pattern must default to \"m\", got {initial:?}"
    );

    // Toggle off -> "a", then toggle back on -> "m" (never "").
    b.probe.clear_messages();
    b.run(|game, eng| {
        fire_targets(
            game.state_mut(),
            eng,
            "hall_lamp",
            None,
            None,
            UseType::Toggle,
            0.0,
        );
    });
    b.step(10);
    let after_off = light_styles(&b.probe);
    assert!(
        after_off.iter().any(|(idx, pat)| *idx == 32 && pat == "a"),
        "toggled-off light must emit \"a\", got {after_off:?}"
    );

    b.probe.clear_messages();
    b.run(|game, eng| {
        fire_targets(
            game.state_mut(),
            eng,
            "hall_lamp",
            None,
            None,
            UseType::Toggle,
            0.0,
        );
    });
    b.step(10);
    let after_on = light_styles(&b.probe);
    assert!(
        after_on.iter().any(|(idx, pat)| *idx == 32 && pat == "m"),
        "toggled-on light with empty pattern must emit \"m\", got {after_on:?}"
    );
}

#[test]
fn gap_257_worldspawn_sounds_emits_svc_cdtrack_on_signon() {
    let mut ents = vec![entity(&[("classname", "worldspawn"), ("sounds", "7")])];
    ents.extend(spawns(2, 2));
    let b = Bench::stub_slots(ents, 4);

    let cd_tracks: Vec<(i8, i8)> = b
        .probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::CdTrack { track, loop_track } => Some((*track, *loop_track)),
            _ => None,
        })
        .collect();
    assert_eq!(
        cd_tracks,
        vec![(7, 7)],
        "worldspawn sounds=7 must be sent as svc_cdtrack(7, 7)"
    );
}

#[test]
fn gap_236_cs_game_player_and_bot_spawn_sets_colormap_to_entity_index() {
    let mut b = Bench::stub_slots(spawns(4, 4), 4);
    b.server.console_command("mp_freezetime 0");
    b.step(1);

    let bot_slot = b.run(|game, eng| {
        // Human player in slot 0.
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        let p0 = eng.client_edict(0);
        assert_eq!(
            eng.ent(p0).unwrap().colormap,
            p0.index,
            "human player colormap must equal edict index (slot + 1)"
        );

        // Fake client (bot) created via create_fake_client + spawned.
        let slot = eng
            .create_fake_client("BotColormap")
            .expect("free bot slot");
        let bot_id = eng.client_edict(slot);
        assert_eq!(
            eng.ent(bot_id).unwrap().colormap,
            bot_id.index,
            "fake client colormap must equal edict index immediately after create_fake_client"
        );
        game.client_put_in_server(eng, slot);
        assert!(game.spawn_player(eng, slot, Team::Terrorist, 1));
        assert_eq!(
            eng.ent(bot_id).unwrap().colormap,
            bot_id.index,
            "bot colormap must remain edict index after spawn"
        );
        slot
    });
    assert!(bot_slot > 0);
}
