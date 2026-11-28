//! Live loopback integration tests for `cs-relay`: allowlist enforcement (403) and full
//! Protocol 48 sign-on through `WsClientTransport -> RelayServer -> UdpTransport -> cs-engine`.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use cs_clientcore::{ConnState, Connection, ConnectionConfig};
use cs_cvar::CVarRegistry;
use cs_engine::{Server, ServerConfig, ServerMap};
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::DeltaRegistry;
use cs_relay::{RelayPolicy, RelayServer, TargetAllowlist};
use cs_sim::pmove::MoveParams;
use cs_sim::walk_game::WalkGame;
use cs_transport::{PeerAddr, UdpTransport, WsClientTransport};

#[test]
fn relay_rejects_disallowed_target_with_403() {
    let allow: std::net::SocketAddr = "127.0.0.1:27901".parse().unwrap();
    let policy = RelayPolicy {
        allowlist: TargetAllowlist::from_addrs([allow]),
        ..RelayPolicy::default()
    };
    let relay = RelayServer::bind("127.0.0.1:0", policy).unwrap();
    let relay_addr = relay.local_addr();

    let mut tcp = TcpStream::connect(relay_addr).unwrap();
    let req = "GET /relay?target=127.0.0.1:27999 HTTP/1.1\r\n\
               Host: localhost\r\n\
               Upgrade: websocket\r\n\
               Connection: Upgrade\r\n\
               Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
    tcp.write_all(req.as_bytes()).unwrap();
    tcp.flush().unwrap();
    let mut resp = String::new();
    tcp.read_to_string(&mut resp).unwrap();
    assert!(resp.starts_with("HTTP/1.1 403"), "{resp}");
}

#[test]
fn relay_bridges_ws_client_to_udp_protocol48_server() {
    let mut udp = UdpTransport::bind("127.0.0.1:0").unwrap();
    let udp_addr = udp.local_addr();
    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        WalkGame::new(MoveParams::default()),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );

    let policy = RelayPolicy {
        allowlist: TargetAllowlist::from_addrs([udp_addr]),
        ..RelayPolicy::default()
    };
    let relay = RelayServer::bind("127.0.0.1:0", policy).unwrap();
    let relay_addr = relay.local_addr();

    let url = format!("ws://{relay_addr}/relay?target={udp_addr}");
    let ws = WsClientTransport::connect(&url).unwrap();
    let cfg = ConnectionConfig::new(
        "relay-player",
        76_561_197_960_265_731,
        &md5_hex(b"cs-relay test"),
    );
    let mut conn = Connection::new(ws, PeerAddr::Web(0), cfg);
    conn.connect();

    let mut now = 0.0;
    for _ in 0..800 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut udp, now);
        if conn.state() == &ConnState::InGame {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    assert_eq!(conn.state(), &ConnState::InGame, "{:?}", conn.messages());
    assert_eq!(conn.stats().parse_errors, 0);
    assert!(conn.stats().full_updates >= 1);
}

fn open_raw_relay_ws(relay_addr: std::net::SocketAddr, target: std::net::SocketAddr) -> TcpStream {
    let mut tcp = TcpStream::connect(relay_addr).unwrap();
    tcp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let req = format!(
        "GET /relay?target={target} HTTP/1.1\r\n\
         Host: localhost\r\n\
         Upgrade: websocket\r\n\
         Connection: Upgrade\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    tcp.write_all(req.as_bytes()).unwrap();
    tcp.flush().unwrap();
    let mut head = Vec::new();
    let mut b = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        tcp.read_exact(&mut b).unwrap();
        head.push(b[0]);
    }
    let text = String::from_utf8_lossy(&head);
    assert!(text.starts_with("HTTP/1.1 101"), "{text}");
    tcp
}

#[test]
fn gap_044_relay_passes_rcon_a2a_ping_rate_limits_rcon_and_reassembles_fragments() {
    use cs_transport::PacketTransport;
    use cs_transport::ws_proto::{WsFrame, WsOpcode, encode_frame};

    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.set_read_timeout(Some(Duration::from_millis(250)))
        .unwrap();
    let udp_addr = udp.local_addr().unwrap();

    // 1. Default policy allows rcon & A2A_PING, with per-IP rcon rate limit (burst 2).
    let policy = RelayPolicy {
        allowlist: TargetAllowlist::from_addrs([udp_addr]),
        allow_rcon: true,
        rcon_max_packets_per_sec: 0.0,
        rcon_burst_packets: 2.0,
        ..RelayPolicy::default()
    };
    let relay = RelayServer::bind("127.0.0.1:0", policy).unwrap();
    let relay_addr = relay.local_addr();

    let mut ws =
        WsClientTransport::connect(&format!("ws://{relay_addr}/relay?target={udp_addr}")).unwrap();

    // A2A_PING (`\xff\xff\xff\xffi\0`) passes through.
    ws.send(PeerAddr::Web(0), b"\xff\xff\xff\xffi\0").unwrap();
    let mut buf = [0u8; 256];
    let n = udp.recv(&mut buf).expect("relay forwards A2A_PING");
    assert_eq!(&buf[..n], b"\xff\xff\xff\xffi\0");

    // First two `rcon ` packets pass; third is dropped by the per-IP RCON limiter.
    let rcon_pkt = b"\xff\xff\xff\xffrcon 12345 \"pw\" status";
    ws.send(PeerAddr::Web(0), rcon_pkt).unwrap();
    ws.send(PeerAddr::Web(0), rcon_pkt).unwrap();
    ws.send(PeerAddr::Web(0), rcon_pkt).unwrap();
    let n1 = udp.recv(&mut buf).expect("first rcon forwarded");
    let n2 = udp.recv(&mut buf).expect("second rcon forwarded");
    assert_eq!(&buf[..n1], rcon_pkt);
    assert_eq!(&buf[..n2], rcon_pkt);
    assert!(
        udp.recv(&mut buf).is_err(),
        "third rcon must be dropped by per-IP RCON rate limit"
    );
    drop(ws);

    // 2. Fragmented RFC 6455 Binary + Continuation frames reassemble into one UDP datagram.
    let mut raw_ws = open_raw_relay_ws(relay_addr, udp_addr);
    let f1 = encode_frame(
        &WsFrame {
            fin: false,
            opcode: WsOpcode::Binary,
            payload: b"\xff\xff\xff\xffget".to_vec(),
        },
        Some([0x11, 0x22, 0x33, 0x44]),
    );
    let f2 = encode_frame(
        &WsFrame {
            fin: true,
            opcode: WsOpcode::Continuation,
            payload: b"challenge steam\n".to_vec(),
        },
        Some([0x55, 0x66, 0x77, 0x88]),
    );
    raw_ws.write_all(&f1).unwrap();
    raw_ws.write_all(&f2).unwrap();
    raw_ws.flush().unwrap();
    let n = udp
        .recv(&mut buf)
        .expect("relay reassembles fragmented binary frames");
    assert_eq!(&buf[..n], b"\xff\xff\xff\xffgetchallenge steam\n");
    drop(raw_ws);

    // 3. Default policy (`allow_rcon: false`, SEC-14/15) blocks BOTH `rcon ` and `challenge rcon`
    // while still forwarding `A2A_PING`.
    assert!(
        !RelayPolicy::default().allow_rcon,
        "allow_rcon must default to false"
    );
    let no_rcon_relay = RelayServer::bind(
        "127.0.0.1:0",
        RelayPolicy {
            allowlist: TargetAllowlist::from_addrs([udp_addr]),
            ..RelayPolicy::default()
        },
    )
    .unwrap();
    let mut ws2 = WsClientTransport::connect(&format!(
        "ws://{}/relay?target={udp_addr}",
        no_rcon_relay.local_addr()
    ))
    .unwrap();
    ws2.send(PeerAddr::Web(0), rcon_pkt).unwrap();
    ws2.send(PeerAddr::Web(0), b"\xff\xff\xff\xffchallenge rcon\n")
        .unwrap();
    ws2.send(PeerAddr::Web(0), b"\xff\xff\xff\xffi\0").unwrap();
    let n = udp.recv(&mut buf).expect("A2A_PING still arrives");
    assert_eq!(
        &buf[..n],
        b"\xff\xff\xff\xffi\0",
        "rcon and challenge rcon must be dropped when allow_rcon is false"
    );
}

#[test]
fn sec_12_pre_upgrade_worker_cap_rejects_excess_with_503() {
    let allow: std::net::SocketAddr = "127.0.0.1:27901".parse().unwrap();
    let policy = RelayPolicy {
        allowlist: TargetAllowlist::from_addrs([allow]),
        max_total_sessions: 1,
        ..RelayPolicy::default()
    };
    let relay = RelayServer::bind("127.0.0.1:0", policy).unwrap();
    let relay_addr = relay.local_addr();

    // Saturate all 16 pre-upgrade worker permits with idle TCP sockets.
    let mut held = Vec::new();
    for _ in 0..16 {
        held.push(TcpStream::connect(relay_addr).unwrap());
    }
    // Wait briefly for the accept loop to consume all 16 sockets.
    std::thread::sleep(Duration::from_millis(80));

    let mut overflow = TcpStream::connect(relay_addr).unwrap();
    overflow
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut resp = String::new();
    let _ = overflow.read_to_string(&mut resp);
    drop(held);
    assert!(
        resp.starts_with("HTTP/1.1 503"),
        "pre-upgrade worker saturation must reject with 503: {resp:?}"
    );
}
