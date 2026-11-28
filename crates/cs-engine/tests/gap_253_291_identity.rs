//! GAP-253 / GAP-291: the server decides who a client is. A connect string or a `setinfo`
//! cannot choose the uniqueid, the IP or the Steam id a mod or an admin check sees; bans filter
//! every datagram of an address; RCON state belongs to the IP, not the source port.

mod common;

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use common::Harness;
use cs_engine::ConsoleOutcome;
use cs_proto48::handshake::{
    OobPacket, default_cs16_protinfo, default_cs16_userinfo, encode_challenge_rcon,
    encode_connect_48, encode_getchallenge, encode_rcon, lan_steam_auth_ticket, parse_oob_packet,
};
use cs_transport::{PacketTransport, PeerAddr, TransportError};

fn udp(ip: [u8; 4], port: u16) -> PeerAddr {
    PeerAddr::Udp(SocketAddr::from((ip, port)))
}

/// Inbound datagrams are scripted; everything the server sends is recorded.
#[derive(Default)]
struct Scripted {
    inbound: VecDeque<(PeerAddr, Vec<u8>)>,
    sent: Vec<(PeerAddr, Vec<u8>)>,
}

impl PacketTransport for Scripted {
    fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
        self.inbound.pop_front()
    }
    fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), TransportError> {
        self.sent.push((to, data.to_vec()));
        Ok(())
    }
}

impl Scripted {
    fn run(&mut self, h: &mut Harness, from: PeerAddr, data: &[u8]) -> Vec<(PeerAddr, Vec<u8>)> {
        self.sent.clear();
        self.inbound.push_back((from, data.to_vec()));
        h.now += 0.01;
        h.server.frame(self, h.now);
        std::mem::take(&mut self.sent)
    }
}

fn print_text(pkt: &[u8]) -> Option<String> {
    match parse_oob_packet(pkt) {
        Ok(OobPacket::A2aPrint(t)) => Some(t),
        _ => None,
    }
}

#[test]
fn gap_253_auth_id_ignores_client_supplied_identity_and_is_port_independent() {
    use cs_engine::bans::derive_auth_id;
    let id = |p: PeerAddr, userid, lan, _hltv: bool| derive_auth_id(&p, userid, lan);
    let a = id(udp([203, 0, 113, 7], 27005), 1, false, false);
    let b = id(udp([203, 0, 113, 7], 40111), 9, false, false);
    let c = id(udp([203, 0, 113, 8], 27005), 1, false, false);
    assert_eq!(a, b, "same IP, other port and userid: same id");
    assert_ne!(a, c, "another IP: another id");
    // Retail `VALVE_%u:%u:%u`: universe 0, low bit, account >> 1.
    let parts: Vec<&str> = a
        .strip_prefix("VALVE_")
        .expect("prefix")
        .split(':')
        .collect();
    assert_eq!(parts.len(), 3, "{a}");
    assert_eq!(parts[0], "0");
    assert!(matches!(parts[1], "0" | "1"));
    assert!(parts[2].parse::<u32>().is_ok_and(|n| n < 1 << 31), "{a}");
    // In-process peer, LAN mode, HLTV: the fixed retail strings.
    assert_eq!(
        id(PeerAddr::Loopback(3), 5, false, false),
        "VALVE_ID_LOOPBACK"
    );
    assert_eq!(
        id(PeerAddr::Loopback(3), 5, true, false),
        "VALVE_ID_LOOPBACK"
    );
    assert_eq!(id(udp([203, 0, 113, 7], 1), 1, true, false), "VALVE_ID_LAN");
    // No client-chosen flag (such as an HLTV proxy connect) changes the derived id.
    assert_eq!(
        id(udp([203, 0, 113, 7], 1), 1, false, true),
        id(udp([203, 0, 113, 7], 1), 1, false, false)
    );
    // A UDP client on 127.0.0.1 is an ordinary IP client (retail: NA_IP, not NA_LOOPBACK).
    assert!(id(udp([127, 0, 0, 1], 27005), 1, false, false).starts_with("VALVE_0:"));
    // Browser peers: the reusable peer number never decides the id, the unique userid does.
    assert_ne!(
        id(PeerAddr::Web(4), 10, false, false),
        id(PeerAddr::Web(4), 11, false, false)
    );
    assert_eq!(
        id(PeerAddr::Web(4), 10, false, false),
        id(PeerAddr::Web(99), 10, false, false)
    );
}

#[test]
fn gap_253_connect_string_identity_keys_are_replaced_by_the_server_value() {
    let mut h = Harness::new(4);
    let mut c = h.hub.connect();
    let srv = PeerAddr::Loopback(0);
    c.send(srv, &encode_getchallenge(true)).unwrap();
    let mut challenge = None;
    for _ in 0..10 {
        h.step(&mut [], 1);
        if let Some((_, pkt)) = c.recv()
            && let Ok(OobPacket::S2cChallenge { challenge: ch, .. }) = parse_oob_packet(&pkt)
        {
            challenge = Some(ch);
            break;
        }
    }
    let challenge = challenge.expect("challenge");
    let mut userinfo = default_cs16_userinfo("Spoofer");
    userinfo.set("*sid", "STEAM_0:0:1337");
    userinfo.set("steamid", "STEAM_0:0:1337");
    userinfo.set("ip", "10.9.8.7:27005");
    c.send(
        srv,
        &encode_connect_48(
            challenge,
            &default_cs16_protinfo("0123456789abcdef0123456789abcdef"),
            &userinfo,
            &lan_steam_auth_ticket(76561197960265728 + 1337),
        ),
    )
    .unwrap();
    h.step(&mut [], 5);

    let seen = Arc::new(Mutex::new(None));
    let out = Arc::clone(&seen);
    h.server.game_mut().act(move |eng| {
        let slot = (0..eng.max_clients())
            .find(|s| eng.client_key(*s, "name") == Some("Spoofer"))
            .expect("slot");
        *out.lock().unwrap() = Some((
            eng.client_auth_id(slot).to_string(),
            eng.client_key(slot, "*sid").map(str::to_string),
            eng.client_key(slot, "steamid").map(str::to_string),
            eng.client_key(slot, "ip").map(str::to_string),
            eng.client_userid(slot),
            eng.client_ip(slot),
        ));
    });
    h.step(&mut [], 2);
    let (auth, sid, steamid, ip, userid, base_ip) = seen.lock().unwrap().take().expect("ran");
    assert_eq!(auth, "VALVE_ID_LOOPBACK");
    assert_eq!(
        sid.as_deref(),
        Some("VALVE_ID_LOOPBACK"),
        "`*sid` is server-written"
    );
    assert_eq!(steamid, None, "client `steamid` dropped");
    assert_eq!(ip, None, "client `ip` dropped");
    assert!(userid > 0, "userid is part of the view");
    assert_eq!(base_ip, "127.0.0.1");
}

#[test]
fn gap_253_a_banned_uniqueid_is_refused_whatever_sid_the_client_claims() {
    let mut h = Harness::new(4);
    // Ban the id the loopback peer gets; a client claiming another `*sid` is still refused.
    assert!(matches!(
        h.server.console_command("banid 0 VALVE_ID_LOOPBACK"),
        ConsoleOutcome::Output(_)
    ));
    let mut c = h.hub.connect();
    let srv = PeerAddr::Loopback(0);
    c.send(srv, &encode_getchallenge(true)).unwrap();
    let mut challenge = None;
    for _ in 0..10 {
        h.step(&mut [], 1);
        if let Some((_, pkt)) = c.recv()
            && let Ok(OobPacket::S2cChallenge { challenge: ch, .. }) = parse_oob_packet(&pkt)
        {
            challenge = Some(ch);
            break;
        }
    }
    let mut userinfo = default_cs16_userinfo("Evader");
    userinfo.set("*sid", "STEAM_0:0:424242");
    c.send(
        srv,
        &encode_connect_48(
            challenge.unwrap(),
            &default_cs16_protinfo("0123456789abcdef0123456789abcdef"),
            &userinfo,
            &lan_steam_auth_ticket(424242),
        ),
    )
    .unwrap();
    let mut rejected = false;
    for _ in 0..10 {
        h.step(&mut [], 1);
        if let Some((_, pkt)) = c.recv()
            && matches!(parse_oob_packet(&pkt), Ok(OobPacket::S2cReject(_)))
        {
            rejected = true;
            break;
        }
    }
    assert!(
        rejected,
        "claiming a different `*sid` does not evade an id ban"
    );
}

#[test]
fn gap_291_setinfo_cannot_set_steamid_or_ip() {
    let mut h = Harness::new(4);
    let mut p = h.add_probe("Setter");
    h.step(&mut [&mut p], 80);
    p.send_stringcmd("setinfo steamid STEAM_0:0:1");
    p.send_stringcmd("setinfo IP 1.2.3.4");
    p.send_stringcmd("setinfo *sid STEAM_0:0:1");
    p.send_stringcmd("setinfo model gign");
    h.step(&mut [&mut p], 20);
    let seen = Arc::new(Mutex::new(None));
    let out = Arc::clone(&seen);
    h.server.game_mut().act(move |eng| {
        let slot = (0..eng.max_clients())
            .find(|s| eng.client_key(*s, "name") == Some("Setter"))
            .expect("slot");
        *out.lock().unwrap() = Some((
            eng.client_key(slot, "steamid").is_none(),
            eng.client_key(slot, "ip").is_none(),
            eng.client_key(slot, "*sid") == Some(eng.client_auth_id(slot)),
            eng.client_key(slot, "model").map(str::to_string),
        ));
    });
    h.step(&mut [&mut p], 2);
    let (no_steamid, no_ip, sid_is_server_value, model) = seen.lock().unwrap().take().unwrap();
    assert!(no_steamid && no_ip && sid_is_server_value);
    assert_eq!(model.as_deref(), Some("gign"), "ordinary keys still work");
}

#[test]
fn gap_291_banid_and_addip_reject_injection_text() {
    let mut h = Harness::new(4);
    for line in [
        "banid 0 \"STEAM_0:0:1 kick;rcon_password pwn\"",
        "banid 0 \"a b\"",
        "banid 0 \"x;quit\"",
    ] {
        let ConsoleOutcome::Output(text) = h.server.console_command(line) else {
            panic!("expected output");
        };
        assert!(text.contains("Invalid uniqueid"), "{line}: {text:?}");
    }
    let ConsoleOutcome::Output(listing) = h.server.console_command("listid") else {
        panic!();
    };
    assert!(listing.contains("empty"), "nothing was stored: {listing:?}");
    let ConsoleOutcome::Output(text) = h.server.console_command("addip 0 \"1.2.3.4\\nquit\"")
    else {
        panic!();
    };
    assert!(text.contains("Invalid IP address"), "{text:?}");
    // Quoted `;` stays inside argv[2] (GAP-295 splits unquoted `;` into separate commands as
    // `Cbuf_Execute` does); `addip` must still reject `;` inside the IP pattern argument.
    let ConsoleOutcome::Output(text) = h.server.console_command("addip 0 \"loopback:3;quit\"")
    else {
        panic!();
    };
    assert!(text.contains("Invalid IP address"), "{text:?}");
    let ConsoleOutcome::Output(text) = h.server.console_command("addip 0 10.0.0.0/8") else {
        panic!();
    };
    assert!(text.contains("banned"), "{text:?}");
}

#[test]
fn gap_291_sv_filterban_drops_every_datagram_of_a_listed_ip() {
    let mut h = Harness::new(4);
    let mut net = Scripted::default();
    h.server.console_command("addip 0 10.1.1.1");
    let banned = udp([10, 1, 1, 1], 5000);
    let other = udp([10, 1, 1, 2], 5000);

    // A getchallenge, an rcon challenge request and a status query from the listed IP all
    // get the ban text only.
    for pkt in [
        encode_getchallenge(true),
        encode_challenge_rcon(),
        vec![0xFF, 0xFF, 0xFF, 0xFF, b'i'],
    ] {
        let replies = net.run(&mut h, banned, &pkt);
        assert_eq!(replies.len(), 1, "{replies:?}");
        assert_eq!(
            print_text(&replies[0].1).as_deref(),
            Some("You have been banned from this server.\n")
        );
    }
    // Another port of the same IP is just as filtered; another IP is served.
    let replies = net.run(&mut h, udp([10, 1, 1, 1], 6000), &encode_getchallenge(true));
    assert!(print_text(&replies[0].1).is_some_and(|t| t.contains("banned")));
    let replies = net.run(&mut h, other, &encode_getchallenge(true));
    assert!(matches!(
        parse_oob_packet(&replies[0].1),
        Ok(OobPacket::S2cChallenge { .. })
    ));

    // sv_filterban 0 turns the list into an allow list (hw.dll `SV_FilterPacket`).
    h.server.console_command("sv_filterban 0");
    let replies = net.run(&mut h, banned, &encode_getchallenge(true));
    assert!(matches!(
        parse_oob_packet(&replies[0].1),
        Ok(OobPacket::S2cChallenge { .. })
    ));
    let replies = net.run(&mut h, other, &encode_getchallenge(true));
    assert!(print_text(&replies[0].1).is_some_and(|t| t.contains("banned")));
}

#[test]
fn gap_291_rcon_challenge_and_failures_are_keyed_by_ip_not_port() {
    let mut h = Harness::new(4);
    let mut net = Scripted::default();
    h.server.console_command("rcon_password topsecret");
    h.server.console_command("sv_rcon_maxfailures 3");
    h.server.console_command("sv_rcon_minfailures 3");
    h.server.console_command("sv_rcon_banpenalty 0");

    // A challenge fetched from one source port is valid from another port of the same IP.
    let replies = net.run(
        &mut h,
        udp([198, 51, 100, 5], 1111),
        &encode_challenge_rcon(),
    );
    let Ok(OobPacket::S2cChallengeRcon(ch)) = parse_oob_packet(&replies[0].1) else {
        panic!("{replies:?}");
    };
    let replies = net.run(
        &mut h,
        udp([198, 51, 100, 5], 2222),
        &encode_rcon(ch, "topsecret", "status"),
    );
    assert!(
        print_text(&replies[0].1).is_some_and(|t| t.contains("hostname:")),
        "{replies:?}"
    );

    // Wrong passwords from rotating ports still add up to a ban of the IP (with a fresh
    // challenge per attempt, since failed auth invalidates the challenge per SEC-07).
    let attacker = [198, 51, 100, 9];
    let mut last = String::new();
    for port in [3001u16, 3002, 3003] {
        let replies = net.run(&mut h, udp(attacker, port), &encode_challenge_rcon());
        let Ok(OobPacket::S2cChallengeRcon(ch)) = parse_oob_packet(&replies[0].1) else {
            panic!("expected challenge on port {port}: {replies:?}");
        };
        let replies = net.run(
            &mut h,
            udp(attacker, port + 100),
            &encode_rcon(ch, "guess", "status"),
        );
        last = print_text(&replies[0].1).unwrap_or_default();
    }
    assert!(
        last.contains("banned"),
        "third failure bans the IP: {last:?}"
    );
    // The correct password no longer helps from any port of that IP.
    let replies = net.run(
        &mut h,
        udp(attacker, 3999),
        &encode_rcon(ch, "topsecret", "status"),
    );
    assert!(
        print_text(&replies[0].1).is_some_and(|t| t.contains("banned")),
        "{replies:?}"
    );
}

#[test]
fn sec_05_filter_packet_drops_short_datagrams_and_rate_limits_ban_replies() {
    let mut h = Harness::new(4);
    let mut net = Scripted::default();
    h.server.console_command("addip 0 10.9.9.9");
    let banned = udp([10, 9, 9, 9], 5000);

    // 1-byte non-OOB datagram gets 0 reply bytes (no 44x amplification).
    let replies = net.run(&mut h, banned, b"x");
    assert!(
        replies.is_empty(),
        "non-OOB banned datagram must be dropped silently"
    );

    // Single-frame burst of 50 OOB datagrams from rotating ports on the banned IP is capped
    // by the per-IP OobLimiter (burst = 20) without exhausting the global oob_budget.
    net.sent.clear();
    for port in 5000..5050u16 {
        net.inbound
            .push_back((udp([10, 9, 9, 9], port), encode_getchallenge(true)));
    }
    h.now += 0.01;
    h.server.frame(&mut net, h.now);
    assert_eq!(
        net.sent.len(),
        20,
        "banned OOB replies must be capped by per-IP OobLimiter"
    );

    // Global oob_budget was not exhausted: a legitimate peer still receives a challenge.
    let legit = net.run(
        &mut h,
        udp([10, 9, 9, 10], 5000),
        &encode_getchallenge(true),
    );
    assert_eq!(legit.len(), 1);
}

#[test]
fn sec_08_sv_allow_legacy_queries_cvar_toggles_via_console_and_rcon() {
    let mut h = Harness::new(4);
    let mut net = Scripted::default();
    let querier = udp([198, 51, 100, 42], 27005);

    // Registered by default as "0" — querying via console must NOT say "Unknown command".
    let ConsoleOutcome::Output(out) = h.server.console_command("sv_allow_legacy_queries") else {
        panic!("expected console output");
    };
    assert!(
        !out.contains("Unknown command") && out.contains("\"0\""),
        "sv_allow_legacy_queries must be registered with default 0: {out:?}"
    );

    // With default 0, legacy multi-KB OOB queries (players/rules/details) return a 9B challenge.
    for pkt in [
        b"\xFF\xFF\xFF\xFFplayers\0".as_slice(),
        b"\xFF\xFF\xFF\xFFrules\0".as_slice(),
        b"\xFF\xFF\xFF\xFFdetails\0".as_slice(),
    ] {
        let replies = net.run(&mut h, querier, pkt);
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0].1.len(),
            9,
            "legacy query must return 9-byte S2C_CHALLENGE when sv_allow_legacy_queries=0: {:?}",
            replies[0].1
        );
        assert_eq!(replies[0].1[4], b'A');
    }

    // Enable via RCON (`rcon_password` + `sv_allow_legacy_queries 1`).
    h.server.console_command("rcon_password secret");
    let ch_replies = net.run(
        &mut h,
        udp([198, 51, 100, 1], 1234),
        &encode_challenge_rcon(),
    );
    let Ok(OobPacket::S2cChallengeRcon(ch)) = parse_oob_packet(&ch_replies[0].1) else {
        panic!("expected rcon challenge: {ch_replies:?}");
    };
    let rcon_out = net.run(
        &mut h,
        udp([198, 51, 100, 1], 1234),
        &encode_rcon(ch, "secret", "sv_allow_legacy_queries 1"),
    );
    assert!(
        !rcon_out
            .first()
            .and_then(|(_, pkt)| print_text(pkt))
            .unwrap_or_default()
            .contains("Unknown command"),
        "RCON toggle must recognize sv_allow_legacy_queries: {rcon_out:?}"
    );
    assert_eq!(h.server.cvar_str("sv_allow_legacy_queries"), "1");

    // Now legacy queries serve their full legacy responses (`D` players / `m` details).
    let players_reply = net.run(&mut h, querier, b"\xFF\xFF\xFF\xFFplayers\0");
    assert_eq!(players_reply.len(), 1);
    assert_eq!(players_reply[0].1[4], b'D');

    let details_reply = net.run(&mut h, querier, b"\xFF\xFF\xFF\xFFdetails\0");
    assert_eq!(details_reply.len(), 1);
    assert_eq!(details_reply[0].1[4], b'm');

    // Toggle back to 0 via console -> returns 9-byte challenge again.
    h.server.console_command("sv_allow_legacy_queries 0");
    let blocked = net.run(&mut h, querier, b"\xFF\xFF\xFF\xFFdetails\0");
    assert_eq!(blocked[0].1.len(), 9);
    assert_eq!(blocked[0].1[4], b'A');
}

#[test]
fn sec_01_04_peer_ip_lru_protects_active_slots_and_clears_on_disconnect() {
    use std::net::{IpAddr, Ipv4Addr};

    struct IpAwareScripted {
        inner: Scripted,
        ips: std::collections::HashMap<PeerAddr, IpAddr>,
    }

    impl PacketTransport for IpAwareScripted {
        fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
            self.inner.recv()
        }
        fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), TransportError> {
            self.inner.send(to, data)
        }
        fn peer_ip(&self, addr: &PeerAddr) -> Option<IpAddr> {
            self.ips
                .get(addr)
                .copied()
                .or_else(|| self.inner.peer_ip(addr))
        }
    }

    let mut h = Harness::new(4);
    let mut net = IpAwareScripted {
        inner: Scripted::default(),
        ips: std::collections::HashMap::new(),
    };
    let active_peer = PeerAddr::Web(1);
    let active_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 55));
    net.ips.insert(active_peer, active_ip);

    // Drive Web(1) through connect so it occupies an active client slot.
    net.inner
        .inbound
        .push_back((active_peer, encode_getchallenge(true)));
    h.now += 0.01;
    h.server.frame(&mut net, h.now);
    let ch = match parse_oob_packet(&net.inner.sent[0].1) {
        Ok(OobPacket::S2cChallenge { challenge, .. }) => challenge,
        other => panic!("expected challenge: {other:?}"),
    };
    net.inner.sent.clear();
    let connect = encode_connect_48(
        ch,
        &default_cs16_protinfo("0123456789abcdef0123456789abcdef"),
        &default_cs16_userinfo("WebActive"),
        &lan_steam_auth_ticket(76_561_197_960_265_800),
    );
    net.inner.inbound.push_back((active_peer, connect));
    h.now += 0.01;
    h.server.frame(&mut net, h.now);
    assert_eq!(h.server.peer_ip(&active_peer), Some(active_ip));

    // Flood 4200 stale non-connected Web peers: active slot Web(1)'s IP MUST NOT be evicted.
    for i in 10..4210u32 {
        h.server.set_peer_ip(
            PeerAddr::Web(i),
            IpAddr::V4(Ipv4Addr::new(
                198,
                51,
                ((i >> 8) & 0xFF) as u8,
                (i & 0xFF) as u8,
            )),
        );
    }
    assert_eq!(
        h.server.peer_ip(&active_peer),
        Some(active_ip),
        "active client slot must never be evicted from peer_ips LRU"
    );

    // Kicking/disconnecting the client clears its stale peer_ip entry.
    h.server.console_command("kick WebActive");
    assert_eq!(
        h.server.peer_ip(&active_peer),
        None,
        "free_slot/release_slot must clear peer_ip on disconnect"
    );
}
