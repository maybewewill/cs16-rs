//! GAP-287: `cs-hltv` `SignonSnapshot` preserves static entities (`SpawnStatic`), ambient static
//! sounds (`SpawnStaticSound`), map decals (`TempEntity(TE_BSPDECAL)`), and pause state
//! (`SetPause`) across delayed spectator joins and resets them on map change.

use cs_hltv::delay::{DelayBuffer, SignonSnapshot};
use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::messages::{
    ServerInfoMsg, SpawnStaticMsg, SpawnStaticRender, SpawnStaticSoundMsg, SvcMessage,
    SvcParseContext, parse_svc_stream_partial, write_svc_serverinfo, write_svc_setpause,
    write_svc_spawnstatic, write_svc_spawnstaticsound, write_svc_temp_entity,
};
use cs_proto48::tempent::te;
use glam::Vec3;

fn sample_server_info(map: &str, spawn_count: u32) -> ServerInfoMsg {
    ServerInfoMsg {
        protocol: 48,
        spawn_count,
        map_crc: 0x1234_5678,
        client_dll_md5: [0; 16],
        max_clients: 16,
        player_slot: 0,
        is_deathmatch: true,
        game_dir: "cstrike".into(),
        hostname: "HLTV Upstream".into(),
        map_path: format!("maps/{map}.bsp"),
        map_cycle: String::new(),
        vac_secure: false,
    }
}

fn encode_bspdecal(pos: Vec3, decal: i16, entity: i16) -> Vec<u8> {
    let mut w = MsgWriter::new();
    w.write_coord(pos.x);
    w.write_coord(pos.y);
    w.write_coord(pos.z);
    w.write_i16(decal);
    w.write_i16(entity);
    w.into_bytes()
}

fn encode_sparks(pos: Vec3) -> Vec<u8> {
    let mut w = MsgWriter::new();
    w.write_coord(pos.x);
    w.write_coord(pos.y);
    w.write_coord(pos.z);
    w.into_bytes()
}

#[test]
fn gap_287_signon_snapshot_preserves_static_entities_sounds_bspdecals_and_pause() {
    let static_ent = SpawnStaticMsg {
        model_index: 42,
        sequence: 1,
        frame: 0,
        colormap: 0,
        skin: 2,
        origin: Vec3::new(128.0, -64.0, 32.0),
        angles: [0, 64, 0],
        render_mode: 1,
        render: Some(SpawnStaticRender {
            amount: 200,
            color: [255, 128, 64],
            effects: 0,
        }),
    };
    let static_sound = SpawnStaticSoundMsg {
        origin: Vec3::new(10.0, 20.0, 30.0),
        sound_index: 15,
        volume: 200,
        attenuation: 64,
        entity: 7,
        pitch: 100,
        flags: 0,
    };
    let bspdecal_raw = encode_bspdecal(Vec3::new(100.0, 200.0, 300.0), 12, 0);
    let sparks_raw = encode_sparks(Vec3::new(1.0, 2.0, 3.0));

    let mut w = MsgWriter::new();
    write_svc_serverinfo(&mut w, &sample_server_info("de_dust2", 1));
    write_svc_spawnstatic(&mut w, &static_ent);
    write_svc_spawnstaticsound(&mut w, &static_sound);
    write_svc_temp_entity(&mut w, te::BSPDECAL, &bspdecal_raw);
    write_svc_temp_entity(&mut w, te::SPARKS, &sparks_raw);
    write_svc_setpause(&mut w, true);
    let signon_bytes = w.into_bytes();

    // Feed through DelayBuffer (real HLTV ingestion path) and drain past tv_delay.
    let mut delay = DelayBuffer::new(10.0);
    delay.push_frame(1.0, true, &signon_bytes);
    let released = delay.drain_due(12.0);
    assert_eq!(released.len(), 1);

    let snap = delay.snapshot_at(12.0);
    assert_eq!(snap.static_entities, vec![static_ent]);
    assert_eq!(snap.static_sounds, vec![static_sound]);
    assert_eq!(
        snap.static_decals,
        vec![(te::BSPDECAL, bspdecal_raw.clone())]
    );
    assert!(snap.paused);

    let spawn_pkt = snap
        .encode_spawn_stage(true)
        .expect("spawn stage encoded for late-joining spectator");
    let mut ctx = SvcParseContext::new();
    let (decoded, err) = parse_svc_stream_partial(&spawn_pkt, &mut ctx);
    assert!(err.is_none(), "spawn stage parse error: {err:?}");

    assert!(
        decoded
            .iter()
            .any(|m| matches!(m, SvcMessage::SpawnStatic(s) if **s == static_ent)),
        "replayed spawn stage missing SpawnStatic: {decoded:?}"
    );
    assert!(
        decoded
            .iter()
            .any(|m| matches!(m, SvcMessage::SpawnStaticSound(s) if *s == static_sound)),
        "replayed spawn stage missing SpawnStaticSound: {decoded:?}"
    );
    assert!(
        decoded.iter().any(|m| matches!(
            m,
            SvcMessage::TempEntity { te_type, raw }
                if *te_type == te::BSPDECAL && raw == &bspdecal_raw
        )),
        "replayed spawn stage missing TE_BSPDECAL: {decoded:?}"
    );
    assert!(
        !decoded
            .iter()
            .any(|m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == te::SPARKS)),
        "transient TE_SPARKS must not be persisted into signon snapshot"
    );
    assert!(
        decoded
            .iter()
            .any(|m| matches!(m, SvcMessage::SetPause(true))),
        "replayed spawn stage missing SetPause(true): {decoded:?}"
    );

    // Unpause clears paused state so newly joining spectators do not receive SetPause(true).
    let mut snap2 = snap.clone();
    snap2.apply_messages(&[SvcMessage::SetPause(false)]);
    assert!(!snap2.paused);
    let spawn_unpaused = snap2.encode_spawn_stage(true).unwrap();
    let mut ctx2 = SvcParseContext::new();
    let (decoded2, err2) = parse_svc_stream_partial(&spawn_unpaused, &mut ctx2);
    assert!(err2.is_none(), "unpaused spawn stage parse error: {err2:?}");
    assert!(
        !decoded2
            .iter()
            .any(|m| matches!(m, SvcMessage::SetPause(_)))
    );

    // A new ServerInfo (map change) resets all static lists and pause state.
    let mut snap3 = SignonSnapshot::default();
    snap3.apply_messages(&decoded);
    snap3.apply_messages(&[SvcMessage::ServerInfo(Box::new(sample_server_info(
        "de_inferno",
        2,
    )))]);
    assert!(snap3.static_entities.is_empty());
    assert!(snap3.static_sounds.is_empty());
    assert!(snap3.static_decals.is_empty());
    assert!(!snap3.paused);
}
