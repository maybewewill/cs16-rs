//! The connection against a hand-played server (the state machine's details) and against
//! `cs-engine` over a loopback (the whole path).

use std::sync::{Arc, Mutex};

use cs_clientcore::resources::{ResourceFiles, res_type};
use cs_clientcore::{
    CMD_STUFFTEXT_OK, ConnState, Connection, ConnectionConfig, ConsistencyPolicy, MAX_CMDRATE,
    MIN_CMDRATE,
};
use cs_proto48::bitbuf::{MsgReader, MsgWriter};
use cs_proto48::crypto::{com_munge2, com_unmunge, md5_hex};
use cs_proto48::delta::DeltaRegistry;
use cs_proto48::handshake::{encode_s2c_challenge, encode_s2c_connection};
use cs_proto48::messages::{
    ClcMessage, ResourceEntry, ServerInfoMsg, parse_clc_stream, svc, write_svc_print,
    write_svc_resourcerequest, write_svc_serverinfo, write_svc_signonnum, write_svc_stufftext,
};
use cs_proto48::netchan::{FRAGMENT_S2C_MAX_SIZE, NetChan};
use cs_transport::{LoopbackEndpoint, LoopbackHub, PacketTransport, PeerAddr};

const SPAWN_COUNT: u32 = 3;
const MAP_CRC: u32 = 0xDEAD_BEEF;
const STEP: f64 = 0.01;

/// The test plays the server by hand on the hub side of a loopback.
struct Server {
    hub: LoopbackHub,
    client: PeerAddr,
    chan: NetChan,
    reg: DeltaRegistry,
}

fn config() -> ConnectionConfig {
    ConnectionConfig::new(
        "core",
        76_561_197_960_265_729,
        &md5_hex(b"cs-clientcore test key"),
    )
}

fn new_pair(cfg: ConnectionConfig) -> (Server, Connection<LoopbackEndpoint>) {
    let hub = LoopbackHub::new();
    let endpoint = hub.connect();
    let client = PeerAddr::Loopback(endpoint.id());
    let mut conn = Connection::new(endpoint, PeerAddr::Loopback(0), cfg);
    // These tests step the clock 10 ms per exchange: ask for the 100 Hz cadence explicitly
    // (the retail default `cl_cmdrate` is 60).
    conn.set_cvar("cl_cmdrate", "100");
    let server = Server {
        hub,
        client,
        chan: NetChan::new(FRAGMENT_S2C_MAX_SIZE),
        reg: DeltaRegistry::cs16_default(),
    };
    (server, conn)
}

impl Server {
    fn send_raw(&mut self, data: &[u8]) {
        self.hub.send(self.client, data).unwrap();
    }

    fn recv_raw(&mut self) -> Vec<Vec<u8>> {
        std::iter::from_fn(|| self.hub.recv().map(|(_, data)| data)).collect()
    }

    /// Every netchan packet the client sent since the last call, decoded.
    fn recv_clc(&mut self) -> Vec<Vec<ClcMessage>> {
        let schema = self.reg.get("usercmd_t").unwrap().clone();
        self.recv_raw()
            .iter()
            .filter_map(|d| self.chan.process_packet(d).unwrap())
            .map(|inc| parse_clc_stream(&inc.payload, &schema, inc.sequence).unwrap())
            .collect()
    }

    fn send_reliable(&mut self, reliable: &[u8]) {
        self.chan.write_reliable(reliable);
        let packet = self.chan.build_packet(&[]);
        self.send_raw(&packet);
    }
}

/// A netchan packet that carries `stream` as a one-piece file stream (`FRAG_FILE_STREAM`).
fn file_packet(server: &mut Server, stream: &[u8]) -> Vec<u8> {
    let seq = server.chan.outgoing_sequence;
    server.chan.outgoing_sequence += 1;
    let w1 = seq | (1 << 30);
    let w2 = server.chan.incoming_sequence | (server.chan.incoming_reliable_sequence << 31);
    let mut w = MsgWriter::new();
    w.write_u8(0); // no normal stream piece
    w.write_u8(1);
    w.write_u32(cs_proto48::netchan::make_frag_id(1, 1));
    w.write_u16(0);
    w.write_u16(stream.len() as u16);
    w.write_bytes(stream);
    let mut body = w.into_bytes();
    com_munge2(&mut body, (seq & 0xFF) as i32);
    let mut packet = w1.to_le_bytes().to_vec();
    packet.extend_from_slice(&w2.to_le_bytes());
    packet.extend_from_slice(&body);
    packet
}

fn string_cmds(packets: &[Vec<ClcMessage>]) -> Vec<String> {
    packets
        .iter()
        .flatten()
        .filter_map(|m| match m {
            ClcMessage::StringCmd(s) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

fn msg(write: impl FnOnce(&mut MsgWriter)) -> Vec<u8> {
    let mut w = MsgWriter::new();
    write(&mut w);
    w.into_bytes()
}

fn server_info() -> ServerInfoMsg {
    ServerInfoMsg {
        protocol: 48,
        spawn_count: SPAWN_COUNT,
        map_crc: MAP_CRC,
        client_dll_md5: [0; 16],
        max_clients: 32,
        player_slot: 0,
        is_deathmatch: true,
        game_dir: "cstrike".to_string(),
        hostname: "test".to_string(),
        map_path: "maps/de_dust2.bsp".to_string(),
        map_cycle: String::new(),
        vac_secure: false,
    }
}

/// Plays the handshake until the client is in `Signon` and has sent `new`; returns the time.
fn handshake(server: &mut Server, conn: &mut Connection<LoopbackEndpoint>) -> f64 {
    conn.connect();
    conn.pump(0.0);
    server.recv_raw();
    server.send_raw(&encode_s2c_challenge(0x1234_5678, 0, false));
    conn.pump(STEP);
    server.recv_raw();
    server.send_raw(&encode_s2c_connection(1, "loopback", false, 6153));
    conn.pump(2.0 * STEP);
    assert_eq!(conn.state(), &ConnState::Signon);
    assert_eq!(string_cmds(&server.recv_clc()), vec!["new".to_string()]);
    2.0 * STEP
}

/// Sends `reliable`, lets the client answer once and returns what it sent.
fn exchange(
    server: &mut Server,
    conn: &mut Connection<LoopbackEndpoint>,
    now: &mut f64,
    reliable: &[u8],
) -> Vec<Vec<ClcMessage>> {
    server.send_reliable(reliable);
    *now += STEP;
    conn.pump(*now);
    server.recv_clc()
}

/// `svc_serverinfo` and the request for the resource list.
fn up_to_resource_request(
    server: &mut Server,
    conn: &mut Connection<LoopbackEndpoint>,
    now: &mut f64,
) {
    let reply = exchange(
        server,
        conn,
        now,
        &msg(|w| write_svc_serverinfo(w, &server_info())),
    );
    assert_eq!(string_cmds(&reply), vec!["sendres".to_string()]);
    let request = msg(|w| write_svc_resourcerequest(w, SPAWN_COUNT as i32));
    exchange(server, conn, now, &request);
}

fn entry(res_type: u8, name: &str, index: u16, size: u32, flags: u8) -> ResourceEntry {
    ResourceEntry {
        res_type,
        filename: name.to_string(),
        index,
        download_size: size,
        flags,
        md5: None,
        reserved: None,
    }
}

/// `svc_resourcelist` with a consistency list of the given resource positions.
fn resource_list(resources: &[ResourceEntry], consistency: &[u32]) -> Vec<u8> {
    msg(|w| {
        w.write_u8(svc::RESOURCELIST);
        w.start_bit_writing();
        w.write_bits(resources.len() as u32, 12);
        for r in resources {
            w.write_bits(u32::from(r.res_type), 4);
            w.write_bit_string(&r.filename);
            w.write_bits(u32::from(r.index), 12);
            w.write_bits(r.download_size, 24);
            w.write_bits(u32::from(r.flags & 7), 3);
            w.write_one_bit(false);
        }
        w.write_one_bit(!consistency.is_empty());
        for &index in consistency {
            w.write_one_bit(true);
            w.write_one_bit(false); // absolute index
            w.write_bits(index, 10);
        }
        if !consistency.is_empty() {
            w.write_one_bit(false);
        }
        w.end_bit_writing();
    })
}

struct GameFiles {
    have: Vec<&'static str>,
    stored: Arc<Mutex<Vec<String>>>,
}

fn game_files(have: &[&'static str]) -> (GameFiles, Arc<Mutex<Vec<String>>>) {
    let stored = Arc::new(Mutex::new(Vec::new()));
    (
        GameFiles {
            have: have.to_vec(),
            stored: stored.clone(),
        },
        stored,
    )
}

impl ResourceFiles for GameFiles {
    fn exists(&self, path: &str) -> bool {
        self.have.contains(&path)
    }
    fn store(&mut self, path: &str, _data: &[u8]) -> bool {
        self.stored.lock().unwrap().push(path.to_string());
        true
    }
    fn md5(&self, path: &str) -> Option<[u8; 16]> {
        self.exists(path).then(|| {
            let mut h = [0u8; 16];
            h[..4].copy_from_slice(&(path.len() as u32).to_le_bytes());
            h
        })
    }
}

#[test]
fn fills_the_precache_tables_as_the_server_sent_them() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);

    let list = [
        entry(res_type::MODEL, "maps/de_dust2.bsp", 1, 1024, 1),
        entry(res_type::MODEL, "models/p_ak47.mdl", 7, 100, 0),
        entry(res_type::SOUND, "weapons/ak47-1.wav", 4, 50, 0),
        entry(res_type::EVENTSCRIPT, "events/ak47.sc", 2, 10, 0),
        entry(res_type::GENERIC, "gfx/env/desertbk.tga", 1, 8, 0),
        entry(res_type::DECAL, "{shot1", 3, 0, 0),
    ];
    let reply = exchange(&mut server, &mut conn, &mut now, &resource_list(&list, &[]));
    let tables = conn.precache();
    assert_eq!(tables.world_model(), Some("maps/de_dust2.bsp"));
    assert_eq!(tables.model(7), Some("models/p_ak47.mdl"));
    assert_eq!(tables.sound(4), Some("weapons/ak47-1.wav"));
    assert_eq!(tables.event(2), Some("events/ak47.sc"));
    assert_eq!(tables.generic(1), Some("gfx/env/desertbk.tga"));
    assert_eq!(tables.decals[&3].name, "{shot1");
    assert_eq!(tables.models.len(), 2);
    // Every file was there (no file view attached), so the client goes on to spawn.
    let cmds = string_cmds(&reply);
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    assert!(cmds[0].starts_with("spawn 3 "));
    assert_eq!(conn.resources().needed().len(), 0);

    // A `reconnect` starts the next map with empty tables.
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "reconnect\n")),
    );
    assert!(conn.precache().models.is_empty());
}

#[test]
fn missing_files_are_requested_then_the_client_spawns_when_they_arrive() {
    let (mut server, mut conn) = new_pair(config());
    let (files, stored) = game_files(&["maps/de_dust2.bsp"]);
    conn.set_files(Box::new(files));
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);

    let list = [
        entry(res_type::MODEL, "maps/de_dust2.bsp", 1, 1024, 1),
        entry(res_type::MODEL, "models/extra.mdl", 7, 100, 0),
        entry(res_type::SOUND, "extra/boom.wav", 4, 50, 0),
    ];
    let reply = exchange(&mut server, &mut conn, &mut now, &resource_list(&list, &[]));
    assert_eq!(
        string_cmds(&reply),
        vec!["dlfile models/extra.mdl", "dlfile sound/extra/boom.wav"]
    );
    assert_eq!(conn.resources().pending_downloads(), 2);

    // The files come as file streams: name, compressor, size, data.
    for (name, _) in [("models/extra.mdl", 0), ("sound/extra/boom.wav", 1)] {
        let mut stream = format!("{name}\0\0").into_bytes();
        stream.extend_from_slice(&4u32.to_le_bytes());
        stream.extend_from_slice(b"data");
        let packet = file_packet(&mut server, &stream);
        server.send_raw(&packet);
        now += STEP;
        conn.pump(now);
    }
    let cmds = string_cmds(&server.recv_clc());
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    assert!(cmds[0].starts_with("spawn 3 "), "{cmds:?}");
    assert_eq!(
        *stored.lock().unwrap(),
        vec!["models/extra.mdl", "sound/extra/boom.wav"]
    );
}

/// A file stream of the given name and body, delivered to the client.
fn deliver_file(
    server: &mut Server,
    conn: &mut Connection<LoopbackEndpoint>,
    now: &mut f64,
    name: &str,
    compressor: &str,
    size: u32,
    data: &[u8],
) {
    let mut stream = format!("{name}\0{compressor}\0").into_bytes();
    stream.extend_from_slice(&size.to_le_bytes());
    stream.extend_from_slice(data);
    let packet = file_packet(server, &stream);
    server.send_raw(&packet);
    *now += STEP;
    conn.pump(*now);
}

#[test]
fn a_hostile_server_cannot_make_the_client_store_files() {
    let (mut server, mut conn) = new_pair(config());
    let (files, stored) = game_files(&["maps/de_dust2.bsp"]);
    conn.set_files(Box::new(files));
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);
    let list = [
        entry(res_type::MODEL, "maps/de_dust2.bsp", 1, 1024, 1),
        entry(res_type::MODEL, "models/wanted.mdl", 7, 100, 0),
    ];
    let reply = exchange(&mut server, &mut conn, &mut now, &resource_list(&list, &[]));
    assert_eq!(string_cmds(&reply), vec!["dlfile models/wanted.mdl"]);

    // Names never requested, unsafe names, customizations, a wrong declared size, a size of
    // zero, a compressor nobody offered.
    for (name, compressor, size, data) in [
        ("models/unrequested.mdl", "", 3, &b"abc"[..]),
        ("!MD5abcdef", "", 3, b"abc"),
        ("models/x.dll", "", 3, b"abc"),
        ("models/x.dll.", "", 3, b"abc"),
        ("models/x.dll ", "", 3, b"abc"),
        ("models/con.mdl", "", 3, b"abc"),
        ("../models/wanted.mdl", "", 3, b"abc"),
        ("models/wanted.mdl", "", 99, b"abc"),
        ("models/wanted.mdl", "", 0, b""),
        ("models/wanted.mdl", "lzss", 3, b"abc"),
    ] {
        deliver_file(
            &mut server,
            &mut conn,
            &mut now,
            name,
            compressor,
            size,
            data,
        );
    }
    assert!(
        stored.lock().unwrap().is_empty(),
        "{:?}",
        stored.lock().unwrap()
    );
    assert_eq!(conn.resources().pending_downloads(), 1);
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l.contains("unrequested file models/unrequested.mdl"))
    );
    assert_eq!(conn.state(), &ConnState::Signon);

    // The one that was asked for is kept.
    deliver_file(
        &mut server,
        &mut conn,
        &mut now,
        "models/wanted.mdl",
        "",
        3,
        b"abc",
    );
    assert_eq!(*stored.lock().unwrap(), vec!["models/wanted.mdl"]);
    let cmds = string_cmds(&server.recv_clc());
    assert!(cmds.iter().any(|c| c.starts_with("spawn 3 ")), "{cmds:?}");
}

#[test]
fn flooding_the_reliable_queue_ends_the_connection() {
    let (mut server, mut conn) = new_pair(config());
    handshake(&mut server, &mut conn);
    // Commands forwarded to a server that does not acknowledge pile up; every forward a
    // stufftext causes goes through the same queue as a typed one.
    let line = format!("say {}", "x".repeat(1500));
    for _ in 0..100 {
        conn.execute_local(&line);
        if conn.state() != &ConnState::Signon {
            break;
        }
    }
    let ConnState::Disconnected(reason) = conn.state() else {
        panic!("expected Disconnected, got {:?}", conn.state());
    };
    assert!(reason.contains("reliable"), "{reason}");
}

#[test]
fn a_flood_of_shell_commands_ends_the_connection() {
    let (mut server, mut conn) = new_pair(config());
    conn.register_command("spk", CMD_STUFFTEXT_OK);
    let mut now = handshake(&mut server, &mut conn);
    let text = format!("{}\n", "spk a;".repeat(300));
    for _ in 0..10 {
        exchange(
            &mut server,
            &mut conn,
            &mut now,
            &msg(|w| write_svc_stufftext(w, &text)),
        );
        if conn.state() != &ConnState::Signon {
            break;
        }
    }
    let ConnState::Disconnected(reason) = conn.state() else {
        panic!("expected Disconnected, got {:?}", conn.state());
    };
    assert!(reason.contains("flood"), "{reason}");
}

#[test]
fn gap_235_retry_without_a_connection_says_so_and_does_not_connect() {
    // hw.dll `CL_Retry_f` (`0x101a5100`): "Can't retry, no previous connection".
    let (_server, mut conn) = new_pair(config());
    conn.execute_local("retry");
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l == "Can't retry, no previous connection")
    );
    assert_eq!(conn.state(), &ConnState::Idle);
}

#[test]
fn gap_235_retry_restarts_the_handshake_and_drops_the_stale_channel() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    assert_eq!(conn.state(), &ConnState::Signon);

    conn.execute_local("retry");
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l.starts_with("Commencing connection retry to "))
    );
    assert_eq!(conn.state(), &ConnState::AwaitChallenge);

    // The next pump sends a connectionless `getchallenge`, not a packet of the old netchannel:
    // the new channel is only made when the server accepts the connection.
    now += STEP;
    conn.pump(now);
    let sent = server.recv_raw();
    assert_eq!(sent.len(), 1, "one handshake packet");
    assert_eq!(&sent[0][..4], &[0xFF, 0xFF, 0xFF, 0xFF]);
    assert!(sent[0][4..].starts_with(b"getchallenge"));

    // A late netchannel datagram of the previous session is not taken for the new one.
    server.send_reliable(&msg(|w| write_svc_stufftext(w, "echo stale\n")));
    now += STEP;
    conn.pump(now);
    assert!(!conn.console_log().iter().any(|l| l == "stale"));
}

#[test]
fn gap_235_reconnect_while_connected_sends_new_again_on_the_same_channel() {
    // hw.dll `Host_Reconnect_f` (`0x101cec00`): with the client past `ca_connecting` it
    // restarts the signon with the string command `new` and no new handshake.
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    // The server acknowledges the first `new`, so the reliable channel is free again.
    let ack = server.chan.build_packet(&[]);
    server.send_raw(&ack);
    now += STEP;
    conn.pump(now);
    server.recv_raw();
    conn.execute_local("reconnect");
    assert_eq!(conn.state(), &ConnState::Signon);
    let mut cmds = Vec::new();
    for _ in 0..30 {
        now += STEP;
        conn.pump(now);
        cmds.extend(string_cmds(&server.recv_clc()));
    }
    assert_eq!(cmds, vec!["new".to_string()]);
}

#[test]
fn gap_106_text_with_exec_is_refused_whole_with_the_retail_message() {
    // hw.dll `0x101aa3e0`: text the filter refuses never reaches the command buffer, so the
    // `spk` after the `exec` does not run either.
    let (mut server, mut conn) = new_pair(config());
    conn.register_command("exec", 0);
    let mut now = handshake(&mut server, &mut conn);
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "exec evil.cfg; spk hi\n")),
    );
    assert!(conn.take_shell_commands().is_empty());
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l.starts_with("Server tried to send invalid command:\"exec evil.cfg"))
    );
    // The user runs it freely.
    conn.execute_local("exec mine.cfg");
    assert_eq!(conn.take_shell_commands()[0].name, "exec");
}

#[test]
fn gap_106_cl_filterstuffcmd_0_runs_every_command_but_the_retail_deny_list() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    assert_eq!(conn.cvars().string("cl_filterstuffcmd"), "0");
    // The shell-owned `speak`, `spk`, `slot10` ... reach the shell instead of being forwarded.
    let text = "echo hi; speak \"fvox/hello\"; spk \"vox/x\"; play ambience/a.wav; \
                stopsound; slot10; chooseteam; menuselect 1; jointeam 2; joinclass 3\n";
    let reply = exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, text)),
    );
    let shell: Vec<String> = conn
        .take_shell_commands()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(shell, ["speak", "spk", "play", "stopsound", "slot10"]);
    // The game DLL's own commands go to the server.
    let cmds = string_cmds(&reply);
    for want in ["chooseteam", "menuselect 1", "jointeam 2", "joinclass 3"] {
        assert!(cmds.contains(&want.to_string()), "{want}: {cmds:?}");
    }
    assert!(
        !cmds
            .iter()
            .any(|c| c.starts_with("spk") || c.starts_with("speak"))
    );
    // Cvars of every family are the server's to set at filter 0 ...
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "cl_lw 0; name renamed\n")),
    );
    assert_eq!(conn.cvars().string("cl_lw"), "0");
    assert_eq!(conn.cvars().string("name"), "renamed");
    // ... but the deny list refuses the whole text.
    for bad in [
        "quit",
        "unbindall",
        "bind k kill",
        "motd_write x",
        "connect 1.2.3.4",
    ] {
        exchange(
            &mut server,
            &mut conn,
            &mut now,
            &msg(|w| write_svc_stufftext(w, &format!("echo before; {bad}\n"))),
        );
        assert!(
            conn.console_log()
                .iter()
                .any(|l| l.contains(&format!("invalid command:\"echo before; {bad}"))),
            "{bad}"
        );
    }
    assert!(!conn.console_log().iter().any(|l| l == "before"));
}

#[test]
fn gap_106_filter_above_zero_refuses_filtered_prefixes_and_words() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    conn.set_cvar("cl_filterstuffcmd", "1");
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "echo ok; cl_lw 0\n")),
    );
    assert_eq!(conn.cvars().string("cl_lw"), "1");
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l.contains("invalid command:\"echo ok; cl_lw 0"))
    );
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "echo fine\n")),
    );
    assert!(conn.console_log().iter().any(|l| l == "fine"));
}

#[test]
fn gap_106_builtin_commands_run_before_aliases_and_wait_defers_the_rest() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    // Retail `hw.dll:0x101b5f54..0x101b5fc6` (`Cmd_ExecuteString`): `cmd_functions` (incl. `wait`)
    // are dispatched BEFORE `cmd_alias`, so aliases shadowing `echo` or `wait` must not hijack
    // built-in commands.
    conn.set_aliases([
        ("echo", "echo hijacked_echo\n"),
        ("wait", "echo hijacked_wait\n"),
        ("greet", "echo one; wait; echo two\n"),
        ("+duckjump", "echo down\n"),
    ]);
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "greet; echo three; +duckjump\n")),
    );
    let seen = |conn: &Connection<LoopbackEndpoint>| -> Vec<String> {
        conn.console_log()
            .iter()
            .filter(|l| {
                [
                    "one",
                    "two",
                    "three",
                    "down",
                    "hijacked_echo",
                    "hijacked_wait",
                ]
                .contains(&l.as_str())
            })
            .cloned()
            .collect()
    };
    // Built-in `wait` ends this frame's buffer (the `wait` alias is ignored) and `echo` runs
    // directly rather than expanding the `echo` alias.
    assert_eq!(seen(&conn), ["one"]);
    exchange(&mut server, &mut conn, &mut now, &msg(|_| {}));
    assert_eq!(seen(&conn), ["one", "two", "three", "down"]);
    // An alias that calls itself stops at the depth guard instead of looping forever.
    conn.set_aliases([("loop", "echo again; loop\n")]);
    conn.execute_local("loop");
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l.contains("nests too deeply"))
    );
}

#[test]
fn a_bad_message_in_a_reliable_packet_does_not_stop_the_signon() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    // Print, a temp entity of a type nobody knows, a print that is lost with the rest.
    let bad = msg(|w| {
        write_svc_print(w, "before\n");
        w.write_u8(svc::TEMP_ENTITY);
        w.write_u8(250);
        write_svc_print(w, "after\n");
    });
    exchange(&mut server, &mut conn, &mut now, &bad);
    assert!(conn.console_log().iter().any(|l| l == "before"));
    assert_eq!(conn.stats().parse_errors, 1);
    assert_eq!(conn.state(), &ConnState::Signon);
    // The sign-on carries on with the next message.
    let reply = exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_serverinfo(w, &server_info())),
    );
    assert_eq!(string_cmds(&reply), vec!["sendres".to_string()]);
}

#[test]
fn a_stalled_signon_times_out() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    now += 10.0;
    conn.pump(now);
    assert_eq!(conn.state(), &ConnState::Signon);
    // A step by the server restarts the clock.
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_serverinfo(w, &server_info())),
    );
    now += 29.0;
    conn.pump(now);
    assert_eq!(conn.state(), &ConnState::Signon);
    now += 2.0;
    conn.pump(now);
    let ConnState::Disconnected(reason) = conn.state() else {
        panic!("expected Disconnected, got {:?}", conn.state());
    };
    assert!(reason.contains("timed out"), "{reason}");
}

#[test]
fn a_fatal_missing_file_with_downloads_off_ends_the_connection_with_its_name() {
    let (mut server, mut conn) = new_pair(config());
    conn.set_files(Box::new(game_files(&[]).0));
    conn.set_cvar("cl_allowdownload", "0");
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);
    let list = [entry(res_type::MODEL, "maps/de_dust2.bsp", 1, 1024, 1)];
    let reply = exchange(&mut server, &mut conn, &mut now, &resource_list(&list, &[]));
    assert!(string_cmds(&reply).is_empty());
    let ConnState::Disconnected(reason) = conn.state() else {
        panic!("expected Disconnected, got {:?}", conn.state());
    };
    assert!(reason.contains("maps/de_dust2.bsp"), "{reason}");
}

#[test]
fn answers_consistency_as_the_original() {
    let (mut server, mut conn) = new_pair(config());
    conn.set_files(Box::new(
        game_files(&["maps/de_dust2.bsp", "models/p_ak47.mdl"]).0,
    ));
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);

    let list = [
        entry(res_type::MODEL, "maps/de_dust2.bsp", 1, 1024, 1),
        entry(res_type::MODEL, "models/p_ak47.mdl", 7, 100, 0),
    ];
    let reply = exchange(
        &mut server,
        &mut conn,
        &mut now,
        &resource_list(&list, &[1]),
    );
    let flat: Vec<&ClcMessage> = reply.iter().flatten().collect();
    let consistency = flat
        .iter()
        .position(|m| matches!(m, ClcMessage::FileConsistency(_)))
        .expect("clc_fileconsistency expected");
    let spawn = flat
        .iter()
        .position(|m| matches!(m, ClcMessage::StringCmd(s) if s.starts_with("spawn")))
        .expect("spawn expected");
    assert!(
        consistency < spawn,
        "the answer goes before spawn: {flat:?}"
    );

    let ClcMessage::FileConsistency(payload) = flat[consistency] else {
        unreachable!();
    };
    // Munged with the spawn count; bits: 1, index (12), md5 prefix (32), 0 (`SV_ParseConsistencyResponse`).
    let mut payload = payload.clone();
    com_unmunge(&mut payload, SPAWN_COUNT as i32);
    let mut r = MsgReader::new(&payload);
    r.start_bit_reading();
    assert!(r.read_one_bit());
    assert_eq!(r.read_bits(12), 1);
    assert_eq!(r.read_bits(32), "models/p_ak47.mdl".len() as u32);
    assert!(!r.read_one_bit());
}

#[test]
fn the_probe_policy_leaves_a_server_that_demands_consistency() {
    let mut cfg = config();
    cfg.consistency = ConsistencyPolicy::Refuse;
    let (mut server, mut conn) = new_pair(cfg);
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);
    let list = [entry(res_type::MODEL, "maps/de_dust2.bsp", 1, 1024, 1)];
    let reply = exchange(
        &mut server,
        &mut conn,
        &mut now,
        &resource_list(&list, &[0]),
    );
    assert!(string_cmds(&reply).iter().all(|c| !c.starts_with("spawn")));
    assert!(matches!(conn.state(), ConnState::Disconnected(_)));
}

#[test]
fn stufftext_runs_allowed_commands_only() {
    let (mut server, mut conn) = new_pair(config());
    conn.register_command("spk", CMD_STUFFTEXT_OK);
    let mut now = handshake(&mut server, &mut conn);

    let text = "echo hello; spk \"vox/ready\"; say_team hi; name stolen; \
                setinfo evil 1; fullserverinfo \"\\\\hostname\\\\x\"; sv_gravity 800\n";
    let reply = exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, text)),
    );

    // `echo` ran, `spk` went to the shell, unknown commands were forwarded to the server.
    assert!(conn.console_log().iter().any(|l| l == "hello"));
    let shell = conn.take_shell_commands();
    assert_eq!(shell.len(), 1);
    assert_eq!(shell[0].name, "spk");
    assert_eq!(shell[0].args, vec!["vox/ready"]);
    let cmds = string_cmds(&reply);
    assert!(cmds.contains(&"say_team hi".to_string()), "{cmds:?}");
    assert!(cmds.contains(&"sv_gravity 800".to_string()), "{cmds:?}");
    // `cl_filterstuffcmd 0`: a plain cvar is the server's to set; a privileged command is not.
    assert_eq!(conn.cvars().string("name"), "stolen");
    assert!(conn.userinfo().get("evil").is_none());
    let log: Vec<&String> = conn.console_log().iter().collect();
    assert!(
        log.iter().any(|l| l.contains("privileged command setinfo")),
        "{log:?}"
    );
    assert_eq!(conn.full_server_info(), "\\hostname\\x");

    // The deny list refuses `quit` and the text around it.
    let reply = exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "cl_lw 0; quit\n")),
    );
    assert_eq!(conn.cvars().string("cl_lw"), "1");
    assert!(!string_cmds(&reply).iter().any(|c| c.contains("quit")));
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l.contains("invalid command:\"cl_lw 0; quit"))
    );
    assert!(conn.take_shell_commands().is_empty());
}

#[test]
fn server_prints_and_cvar_queries_are_answered() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    let query = msg(|w| {
        write_svc_print(w, "welcome\n");
        w.write_u8(svc::SENDCVARVALUE2);
        w.write_i32(77);
        w.write_str("cl_updaterate");
        w.write_u8(svc::SENDCVARVALUE2);
        w.write_i32(78);
        w.write_str("cl_filterstuffcmd");
        w.write_u8(svc::SENDCVARVALUE2);
        w.write_i32(79);
        w.write_str("no_such_cvar");
        w.write_u8(svc::SENDCVARVALUE);
        w.write_str("sv_version");
    });
    let reply = exchange(&mut server, &mut conn, &mut now, &query);
    assert!(conn.console_log().iter().any(|l| l == "welcome"));
    let answers: Vec<&ClcMessage> = reply
        .iter()
        .flatten()
        .filter(|m| matches!(m, ClcMessage::CvarValue2 { .. } | ClcMessage::CvarValue(_)))
        .collect();
    let cvar2 = |id: i32, name: &str, value: &str| ClcMessage::CvarValue2 {
        request_id: id,
        cvar_name: name.to_string(),
        value: value.to_string(),
    };
    assert_eq!(answers[0], &cvar2(77, "cl_updaterate", "60"));
    assert_eq!(
        answers[1],
        &cvar2(78, "cl_filterstuffcmd", "CVAR is privileged")
    );
    assert_eq!(answers[2], &cvar2(79, "no_such_cvar", "Bad CVAR request"));
    assert_eq!(
        answers[3],
        &ClcMessage::CvarValue("1.1.2.2/Stdio,48,10210".to_string())
    );
}

/// Netchan packets the client sends over `seconds` of 1 ms steps with the given `cl_cmdrate`.
fn packets_over(rate: &str, seconds: usize) -> usize {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    server.recv_raw();
    conn.set_cvar("cl_cmdrate", rate);
    let mut count = 0;
    for _ in 0..seconds * 1000 {
        now += 0.001;
        conn.pump(now);
        count += server.recv_raw().len();
    }
    count
}

#[test]
fn cmd_rate_bounds_clc_move() {
    // A rate under 10 is raised to 10, one over 100 lowered to 100, a rate in range is kept.
    // The window opens after the first packet, so a count is the rate give or take one.
    let within = |count: usize, rate: usize| count + 1 >= rate && count <= rate + 1;
    let low = packets_over("1", 2);
    assert!(within(low, 20), "{low}");
    let high = packets_over("1000", 1);
    assert!(within(high, MAX_CMDRATE as usize), "{high}");
    let mid = packets_over("30", 1);
    assert!(within(mid, 30), "{mid}");
    assert_eq!(MIN_CMDRATE as usize, 10);
}

#[test]
fn cmd_rate_is_clamped_in_the_cvar_too() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    conn.set_cvar("cl_cmdrate", "5000");
    now += 0.5;
    conn.pump(now);
    assert_eq!(conn.cvars().string("cl_cmdrate"), "100");
    conn.set_cvar("cl_cmdrate", "0");
    now += 0.5;
    conn.pump(now);
    assert_eq!(conn.cvars().string("cl_cmdrate"), "10");
}

#[test]
fn signon_number_is_tracked_and_userinfo_follows_the_cvars() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_signonnum(w, 1)),
    );
    assert_eq!(conn.signon_num(), 1);
    assert_eq!(conn.userinfo().get("name"), Some("core"));
    assert_eq!(conn.userinfo().get("cl_updaterate"), Some("60"));
    assert_eq!(conn.userinfo().get("_vgui_menus"), Some("1"));
}

/// A client waiting for one download of a file the server lists.
fn waiting_for_a_download() -> (Server, Connection<LoopbackEndpoint>, f64) {
    let (mut server, mut conn) = new_pair(config());
    conn.set_files(Box::new(game_files(&["maps/de_dust2.bsp"]).0));
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);
    let list = [
        entry(res_type::MODEL, "maps/de_dust2.bsp", 1, 1024, 1),
        entry(res_type::MODEL, "models/slow.mdl", 7, 100, 0),
    ];
    let reply = exchange(&mut server, &mut conn, &mut now, &resource_list(&list, &[]));
    assert_eq!(string_cmds(&reply), vec!["dlfile models/slow.mdl"]);
    (server, conn, now)
}

#[test]
fn datagrams_alone_do_not_keep_a_pending_download_alive() {
    let (mut server, mut conn, mut now) = waiting_for_a_download();
    for _ in 0..40 {
        // An empty packet every second: no file bytes.
        let packet = server.chan.build_packet(&[]);
        server.send_raw(&packet);
        now += 1.0;
        conn.pump(now);
        server.recv_raw();
        if conn.state() != &ConnState::Signon {
            break;
        }
    }
    let ConnState::Disconnected(reason) = conn.state() else {
        panic!("expected Disconnected, got {:?}", conn.state());
    };
    assert!(reason.contains("timed out"), "{reason}");
}

#[test]
fn downloads_have_an_absolute_cap_even_with_signon_progress() {
    let (mut server, mut conn, mut now) = waiting_for_a_download();
    for _ in 0..40 {
        // Sign-on steps every 20 s keep the stall timer quiet; the download cap still fires.
        exchange(
            &mut server,
            &mut conn,
            &mut now,
            &msg(|w| write_svc_signonnum(w, 0)),
        );
        now += 20.0;
        conn.pump(now);
        if conn.state() != &ConnState::Signon {
            break;
        }
    }
    let ConnState::Disconnected(reason) = conn.state() else {
        panic!("expected Disconnected, got {:?}", conn.state());
    };
    assert!(reason.contains("downloads did not finish"), "{reason}");
}

#[test]
fn a_custom_map_wad_is_downloaded_by_its_exact_name() {
    let (mut server, mut conn) = new_pair(config());
    let (files, stored) = game_files(&["maps/custom.bsp"]);
    conn.set_files(Box::new(files));
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);
    let list = [
        entry(res_type::MODEL, "maps/custom.bsp", 1, 1024, 1),
        entry(res_type::GENERIC, "custom_tex.wad", 1, 10, 0),
        entry(res_type::GENERIC, "../x.dll", 2, 10, 0),
    ];
    let reply = exchange(&mut server, &mut conn, &mut now, &resource_list(&list, &[]));
    assert_eq!(string_cmds(&reply), vec!["dlfile custom_tex.wad"]);
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l.contains("not downloading ../x.dll"))
    );
    // Another name, even a safe one, is not what was asked for.
    deliver_file(&mut server, &mut conn, &mut now, "other.wad", "", 3, b"abc");
    assert!(stored.lock().unwrap().is_empty());
    deliver_file(
        &mut server,
        &mut conn,
        &mut now,
        "custom_tex.wad",
        "",
        3,
        b"abc",
    );
    assert_eq!(*stored.lock().unwrap(), vec!["custom_tex.wad"]);
}

#[test]
fn slowhack_defense_blocks_exec_director_and_restricted_cmds() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);

    let mut drc = vec![cs_proto48::messages::drc::CMD_STUFFTEXT];
    drc.extend_from_slice(b"bind k kill; motd_write pwn; alias x y; exec evil.cfg\0");
    let pkt = msg(|w| {
        cs_proto48::messages::write_svc_exec(w, "unbindall; rate 1000; echo safe_ok");
        cs_proto48::messages::write_svc_director(w, &drc);
    });
    let reply = exchange(&mut server, &mut conn, &mut now, &pkt);
    assert!(string_cmds(&reply).is_empty());
    assert_eq!(conn.cvars().string("rate"), "30000");
    // The deny list drops both texts whole: nothing of them ran, not even the harmless echo.
    assert!(!conn.console_log().iter().any(|l| l == "safe_ok"));
    for text in [
        "unbindall; rate 1000; echo safe_ok",
        "bind k kill; motd_write pwn",
    ] {
        assert!(
            conn.console_log()
                .iter()
                .any(|l| l.contains(&format!("invalid command:\"{text}"))),
            "{text}"
        );
    }
}

#[test]
fn autowepswitch_and_userinfo_live_sync_and_fullupdate() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);

    // Live userinfo changes emit setinfo reliably on the active connection.
    conn.set_cvar("_cl_autowepswitch", "0");
    conn.set_cvar("team", "ct");
    let reply = exchange(&mut server, &mut conn, &mut now, &msg(|_| {}));
    let cmds = string_cmds(&reply);
    assert!(
        cmds.iter()
            .any(|c| c.contains("setinfo \"_cl_autowepswitch\" \"0\"")),
        "expected _cl_autowepswitch setinfo, got {cmds:?}"
    );
    assert!(
        cmds.iter().any(|c| c.contains("setinfo \"team\" \"ct\"")),
        "expected team setinfo, got {cmds:?}"
    );

    conn.request_full_update();
    let reply2 = exchange(&mut server, &mut conn, &mut now, &msg(|_| {}));
    let cmds2 = string_cmds(&reply2);
    assert!(
        cmds2.iter().any(|c| c == "fullupdate"),
        "expected fullupdate stringcmd, got {cmds2:?}"
    );
}

#[test]
fn gap_175_vgui_menus_change_is_resent_live_as_setinfo() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);

    conn.set_cvar("_vgui_menus", "0");
    assert_eq!(conn.userinfo().get("_vgui_menus"), Some("0"));
    let reply = exchange(&mut server, &mut conn, &mut now, &msg(|_| {}));
    let cmds = string_cmds(&reply);
    assert!(
        cmds.iter()
            .any(|c| c.contains("setinfo \"_vgui_menus\" \"0\"")),
        "expected _vgui_menus setinfo, got {cmds:?}"
    );
}

#[test]
fn gap_034_connected_setinfo_live_dedup_and_retail_stufftext_cvar_privileges() {
    let (mut server, mut conn) = new_pair(config());
    let mut now = handshake(&mut server, &mut conn);
    up_to_resource_request(&mut server, &mut conn, &mut now);

    // 1) Non-cvar setinfo (`_pw`, `_ah`) emits exact `clc_stringcmd` once over a live connection,
    //    deduplicating `execute_local("setinfo ...")` + `set_userinfo_live(...)`.
    conn.execute_local("setinfo _pw secret");
    conn.set_userinfo_live("_pw", "secret");
    let reply = exchange(&mut server, &mut conn, &mut now, &msg(|_| {}));
    let cmds = string_cmds(&reply);
    let pw_sends = cmds
        .iter()
        .filter(|c| c.trim() == "setinfo \"_pw\" \"secret\"")
        .count();
    assert_eq!(
        pw_sends, 1,
        "setinfo _pw must emit exactly once (no duplicate wire send), got {cmds:?}"
    );
    assert_eq!(conn.userinfo().get("_pw"), Some("secret"));

    // 2) Retail `FCVAR_PRIVILEGED` (5 CVars) are blocked from `svc_stufftext` even at filter=0
    //    and are NOT forwarded to the server.
    let priv_stuff = "rcon_address 1.2.3.4; rcon_password pwned; rcon_port 1234; sv_logsecret 99\n";
    let reply_priv = exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, priv_stuff)),
    );
    assert!(
        string_cmds(&reply_priv).is_empty(),
        "privileged cvars must never forward to server: {:?}",
        string_cmds(&reply_priv)
    );
    assert_eq!(conn.cvars().string("rcon_address"), "");
    assert_eq!(conn.cvars().string("rcon_password"), "");
    assert_eq!(conn.cvars().string("rcon_port"), "27015");
    assert_eq!(conn.cvars().string("sv_logsecret"), "0");
    for name in ["rcon_address", "rcon_password", "rcon_port", "sv_logsecret"] {
        assert!(
            conn.console_log()
                .iter()
                .any(|l| l == &format!("{name} is a privileged variable")),
            "expected retail privileged variable refusal for {name}"
        );
    }

    // 3) At `cl_filterstuffcmd 0`, retail `FCVAR_FILTERABLE` CVars are settable and surfaced via
    //    `take_stuffed_cvars()` for host shell `CVarRegistry::set_from_stufftext` mirroring.
    let _ = conn.take_stuffed_cvars();
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "fps_max 72; volume 0.5; speak_enabled 0\n")),
    );
    assert_eq!(conn.cvars().string("fps_max"), "72");
    assert_eq!(conn.cvars().string("volume"), "0.5");
    assert_eq!(conn.cvars().string("speak_enabled"), "0");
    let stuffed = conn.take_stuffed_cvars();
    assert!(
        stuffed.contains(&("fps_max".to_string(), "72".to_string()))
            && stuffed.contains(&("volume".to_string(), "0.5".to_string()))
            && stuffed.contains(&("speak_enabled".to_string(), "0".to_string())),
        "expected allowed stuffed cvars for shell mirroring, got {stuffed:?}"
    );

    // 4) At `cl_filterstuffcmd 1`, ALL 9 retail `FCVAR_FILTERABLE` CVars + filtered engine prefixes
    //    are blocked even when expanded via an alias (bypassing raw text deny list).
    conn.set_cvar("cl_filterstuffcmd", "1");
    conn.set_aliases([(
        "sneaky",
        "fps_max 20; developer 2; volume 0.0; mp3volume 0.0; voice_enable 0; sys_ticrate 10; speak_enabled 1; gl_polyoffset 4\n",
    )]);
    exchange(
        &mut server,
        &mut conn,
        &mut now,
        &msg(|w| write_svc_stufftext(w, "sneaky\n")),
    );
    assert_eq!(conn.cvars().string("fps_max"), "72");
    assert_eq!(conn.cvars().string("developer"), "0");
    assert_eq!(conn.cvars().string("volume"), "0.5");
    assert_eq!(conn.cvars().string("mp3volume"), "0.8");
    assert_eq!(conn.cvars().string("voice_enable"), "1");
    assert_eq!(conn.cvars().string("sys_ticrate"), "100.0");
    assert_eq!(conn.cvars().string("speak_enabled"), "0");
    assert!(conn.take_stuffed_cvars().is_empty());
    assert!(
        conn.console_log()
            .iter()
            .any(|l| l == "gl_polyoffset is a privileged variable"),
        "engine cvar prefix gl_* must also be blocked via is_engine_cvar_privileged_for_stufftext"
    );
}
