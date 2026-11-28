//! Re-exports [`cs_engine::voice_bridge::ServerVoiceBridge`] for `cs-server`
//! and hosts the UDP + WebSocket two-way integration test.

pub use cs_engine::voice_bridge::ServerVoiceBridge;

#[cfg(test)]
mod tests {
    use cs_engine::voice_bridge::{
        CSVO_CODEC_ADPCM, ServerVoiceBridge, SteamChunk, VOICE_FRAME_SAMPLES, VOICE_SAMPLE_RATE,
        encode_csvo_packet, encode_ima_adpcm, encode_steam_opus_frames, parse_csvo_packet,
        parse_steam_voice_packet,
    };

    fn sine_440_i16(samples: usize) -> Vec<i16> {
        (0..samples)
            .map(|i| {
                let s = (2.0 * std::f32::consts::PI * 440.0 * (i as f32)
                    / (VOICE_SAMPLE_RATE as f32))
                    .sin();
                (s * 12_000.0) as i16
            })
            .collect()
    }

    #[test]
    fn udp_and_websocket_server_bridges_voice_two_ways() {
        use cs_clientcore::{ConnState, Connection, ConnectionConfig};
        use cs_cvar::CVarRegistry;
        use cs_engine::{Server, ServerConfig, ServerMap};
        use cs_proto48::crypto::md5_hex;
        use cs_proto48::delta::DeltaRegistry;
        use cs_sim::pmove::MoveParams;
        use cs_sim::walk_game::WalkGame;
        use cs_transport::{
            MultiTransport, PeerAddr, PeerKind, UdpTransport, WsClientTransport, WsServerConfig,
            WsServerTransport,
        };
        use std::time::Duration;

        let udp = UdpTransport::bind("127.0.0.1:0").unwrap();
        let udp_addr = udp.local_addr();
        let ws_srv = WsServerTransport::bind(WsServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            static_dir: None,
            ws_path: "/ws".into(),
            max_clients: 8,
            upgrade_hook: None,
            http_hook: None,
        })
        .unwrap();
        let ws_addr = ws_srv.local_addr();

        let mut multi = MultiTransport::new();
        multi.add(PeerKind::Udp, udp);
        multi.add(PeerKind::Web, ws_srv);

        let mut server = Server::new(
            ServerConfig {
                max_clients: 8,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            WalkGame::new(MoveParams::default()),
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        server.set_voice_bridge(Box::new(ServerVoiceBridge::new()));

        let mut udp_conn = Connection::new(
            UdpTransport::bind("127.0.0.1:0").unwrap(),
            PeerAddr::Udp(udp_addr),
            ConnectionConfig::new("hl-player", 76_561_197_960_265_740, &md5_hex(b"udp")),
        );
        let mut ws_conn = Connection::new(
            WsClientTransport::connect(&format!("ws://{ws_addr}/ws")).unwrap(),
            PeerAddr::Web(0),
            ConnectionConfig::new("web-player", 76_561_197_960_265_741, &md5_hex(b"ws")),
        );
        udp_conn.connect();
        ws_conn.connect();

        let mut now = 0.0;
        for _ in 0..800 {
            now += 0.01;
            udp_conn.pump(now);
            ws_conn.pump(now);
            server.frame(&mut multi, now);
            if udp_conn.state() == &ConnState::InGame && ws_conn.state() == &ConnState::InGame {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(udp_conn.state(), &ConnState::InGame);
        assert_eq!(ws_conn.state(), &ConnState::InGame);
        let _ = udp_conn.fx_mut().voice.drain();
        let _ = ws_conn.fx_mut().voice.drain();

        // 1. UDP client sends SteamOpusPlc -> WS client receives CSVO ADPCM.
        let pcm = sine_440_i16(VOICE_FRAME_SAMPLES);
        let mut enc = opus::Encoder::new(
            VOICE_SAMPLE_RATE,
            opus::Channels::Mono,
            opus::Application::Voip,
        )
        .unwrap();
        let mut opus_buf = vec![0u8; 512];
        let opus_len = enc.encode(&pcm, &mut opus_buf).unwrap();
        opus_buf.truncate(opus_len);
        let steam_pkt = encode_steam_opus_frames(
            76_561_197_960_265_740,
            VOICE_SAMPLE_RATE as u16,
            &[(1, opus_buf)],
        );
        udp_conn.send_voice_data(&steam_pkt);

        let mut ws_got_csvo = false;
        for _ in 0..100 {
            now += 0.01;
            udp_conn.pump(now);
            ws_conn.pump(now);
            server.frame(&mut multi, now);
            for ev in ws_conn.fx_mut().voice.drain() {
                if let cs_clientcore::VoiceEvent::Data { data, .. } = ev {
                    let (_, tag, _) = parse_csvo_packet(&data).expect("WS must receive CSVO");
                    assert_eq!(tag, CSVO_CODEC_ADPCM);
                    ws_got_csvo = true;
                }
            }
            if ws_got_csvo {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            ws_got_csvo,
            "WebSocket client must receive transcoded CSVO ADPCM"
        );

        // 2. WS client sends CSVO ADPCM -> UDP client receives valid CRC32 SteamOpusPlc.
        let csvo_pkt = encode_csvo_packet(5, CSVO_CODEC_ADPCM, &encode_ima_adpcm(&pcm));
        ws_conn.send_voice_data(&csvo_pkt);

        let mut udp_got_steam = false;
        for _ in 0..100 {
            now += 0.01;
            udp_conn.pump(now);
            ws_conn.pump(now);
            server.frame(&mut multi, now);
            for ev in udp_conn.fx_mut().voice.drain() {
                if let cs_clientcore::VoiceEvent::Data { data, .. } = ev {
                    let parsed =
                        parse_steam_voice_packet(&data).expect("UDP must receive SteamOpusPlc");
                    assert_eq!(parsed.sample_rate, VOICE_SAMPLE_RATE as u16);
                    assert!(matches!(
                        parsed.chunks.first(),
                        Some(SteamChunk::OpusFrame { .. })
                    ));
                    udp_got_steam = true;
                }
            }
            if udp_got_steam {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            udp_got_steam,
            "UDP client must receive transcoded SteamOpusPlc"
        );
    }
}
