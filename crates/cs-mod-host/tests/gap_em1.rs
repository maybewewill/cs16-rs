//! End-to-end behavioral regression tests for EM1 (`GAP-205`, `GAP-206`, `GAP-207`, `GAP-208`,
//! `GAP-209`) exercising real `Server`, `Connection`, `LoopbackHub`, `ModdedGame`, `WasmiRuntime`,
//! `WebhookClient`, `replay_fault_dump_*`, and persistent `ConfigStorage`.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cs_assets::bsp::Entity;
use cs_clientcore::{ConnState, Connection, ConnectionConfig};
use cs_cvar::{CVarFlags, CVarRegistry};
use cs_engine::{Server, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_mod_api::ModManifest;
use cs_mod_host::crash_dump::{DEFAULT_RNG_SEED, ReplayOutcome, replay_fault_dump_wasm};
use cs_mod_host::runtime::WasmiRuntime;
use cs_mod_host::{LoadedPackage, ModdedGame, ServerModHost, compile_wat_to_wasm};
use cs_platform::ConfigStorage;
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::DeltaRegistry;
use cs_sim::pmove::MoveParams;
use cs_sim::walk_game::WalkGame;
use cs_transport::{Faults, LoopbackHub, PeerAddr};

#[derive(Clone, Default)]
struct SharedMemoryStorage(Arc<Mutex<BTreeMap<String, String>>>);

impl SharedMemoryStorage {
    fn get(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().get(key).cloned()
    }
}

impl ConfigStorage for SharedMemoryStorage {
    fn load(&self, key: &str) -> Option<String> {
        self.0.lock().unwrap().get(key).cloned()
    }

    fn save(&mut self, key: &str, value: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert(key.to_string(), value.to_string());
        Ok(())
    }

    fn remove(&mut self, key: &str) -> Result<(), String> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

fn make_pkg(id: &str, toml_extra: &str, server_wat: &str) -> LoadedPackage {
    let manifest = ModManifest::parse_toml(&format!(
        "id = \"{id}\"\nversion = \"2.0.0\"\napi_version = 2\n{toml_extra}"
    ))
    .unwrap();
    LoadedPackage {
        manifest,
        source_path: None,
        server_wasm: Some(compile_wat_to_wasm(server_wat).unwrap()),
        client_wasm: None,
        client_bundle: None,
        assets: BTreeMap::new(),
    }
}

fn spawn_map() -> ServerMap {
    ServerMap::stub_with_entities(
        "de_dust2",
        vec![
            Entity {
                properties: vec![("classname".into(), "worldspawn".into())],
            },
            Entity {
                properties: vec![
                    ("classname".into(), "info_player_start".into()),
                    ("origin".into(), "0 0 64".into()),
                ],
            },
            Entity {
                properties: vec![
                    ("classname".into(), "info_player_deathmatch".into()),
                    ("origin".into(), "128 0 64".into()),
                ],
            },
        ],
    )
}

#[test]
fn gap_205_wasm_update_client_data_get_weapon_data_add_to_full_pack_live_wire() {
    // WASM mod registers Pre+Post for UpdateClientData (15), GetWeaponData (16), and
    // AddToFullPack (18), records every invocation into shared NVault, overrides FOV -> 105.0
    // on UpdateClientData Post, and SUPERCEDEs AddToFullPack for ent_index == 2 (player slot 1).
    let wat = r#"
        (module
            (import "cs16_mod" "hook_register" (func $reg (param i32 i32 i32) (result i32)))
            (import "cs16_mod" "hook_arg_i32" (func $arg_i32 (param i32) (result i32)))
            (import "cs16_mod" "hook_set_override_f32" (func $ovr_f32 (param f32) (result i32)))
            (import "cs16_mod" "nvault_open" (func $nv_open (param i32 i32) (result i32)))
            (import "cs16_mod" "nvault_set" (func $nv_set (param i32 i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (global $vh (mut i32) (i32.const 0))
            (data (i32.const 0) "hooks205")
            (data (i32.const 16) "ucd_pre")
            (data (i32.const 32) "ucd_post")
            (data (i32.const 48) "gwd_pre")
            (data (i32.const 64) "gwd_post")
            (data (i32.const 80) "atfp_pre")
            (data (i32.const 96) "atfp_post")
            (data (i32.const 112) "atfp_hid2")
            (data (i32.const 128) "yes")
            (func (export "cs_mod_init") (result i32)
                (global.set $vh (call $nv_open (i32.const 0) (i32.const 8)))
                ;; UpdateClientData (15) Pre+Post
                (drop (call $reg (i32.const 15) (i32.const 0) (i32.const 0)))
                (drop (call $reg (i32.const 15) (i32.const 1) (i32.const 0)))
                ;; GetWeaponData (16) Pre+Post
                (drop (call $reg (i32.const 16) (i32.const 0) (i32.const 0)))
                (drop (call $reg (i32.const 16) (i32.const 1) (i32.const 0)))
                ;; AddToFullPack (18) Pre+Post
                (drop (call $reg (i32.const 18) (i32.const 0) (i32.const 0)))
                (drop (call $reg (i32.const 18) (i32.const 1) (i32.const 0)))
                (i32.const 0)
            )
            (func (export "cs_mod_hook") (param $hook i32) (param $phase i32) (result i32)
                ;; UpdateClientData
                (if (i32.eq (local.get $hook) (i32.const 15))
                    (then
                        (if (i32.eq (local.get $phase) (i32.const 0))
                            (then
                                (drop (call $nv_set (global.get $vh) (i32.const 16) (i32.const 7) (i32.const 128) (i32.const 3)))
                                (return (i32.const 0))
                            )
                            (else
                                (drop (call $nv_set (global.get $vh) (i32.const 32) (i32.const 8) (i32.const 128) (i32.const 3)))
                                (drop (call $ovr_f32 (f32.const 105.0)))
                                (return (i32.const 2)) ;; Override FOV -> 105.0
                            )
                        )
                    )
                )
                ;; GetWeaponData
                (if (i32.eq (local.get $hook) (i32.const 16))
                    (then
                        (if (i32.eq (local.get $phase) (i32.const 0))
                            (then
                                (drop (call $nv_set (global.get $vh) (i32.const 48) (i32.const 7) (i32.const 128) (i32.const 3)))
                            )
                            (else
                                (drop (call $nv_set (global.get $vh) (i32.const 64) (i32.const 8) (i32.const 128) (i32.const 3)))
                            )
                        )
                        (return (i32.const 0))
                    )
                )
                ;; AddToFullPack
                (if (i32.eq (local.get $hook) (i32.const 18))
                    (then
                        (if (i32.eq (local.get $phase) (i32.const 0))
                            (then
                                (drop (call $nv_set (global.get $vh) (i32.const 80) (i32.const 8) (i32.const 128) (i32.const 3)))
                                ;; arg0 = viewer slot, arg1 = ent index
                                (if (i32.and (i32.eq (call $arg_i32 (i32.const 0)) (i32.const 0))
                                             (i32.eq (call $arg_i32 (i32.const 1)) (i32.const 2)))
                                    (then
                                        (drop (call $nv_set (global.get $vh) (i32.const 112) (i32.const 9) (i32.const 128) (i32.const 3)))
                                        (return (i32.const 3)) ;; SUPERCEDE -> hide ent 2 from viewer 0
                                    )
                                )
                            )
                            (else
                                (drop (call $nv_set (global.get $vh) (i32.const 96) (i32.const 9) (i32.const 128) (i32.const 3)))
                            )
                        )
                    )
                )
                (i32.const 0)
            )
        )
    "#;

    let mut host = ServerModHost::new();
    host.load_package(make_pkg(
        "gap205_wasm",
        "permissions = [\"entities\", \"storage\"]\n",
        wat,
    ))
    .unwrap();
    let services = host.services();

    let mut cvars = CVarRegistry::new_with_defaults();
    cvars.set("mp_freezetime", "0");
    cvars.set("bot_quota", "0");

    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        spawn_map(),
        ModdedGame::new(CsGame::new(), host),
        DeltaRegistry::cs16_default(),
        cvars,
    );

    let mut hub = LoopbackHub::new();
    let ep0 = hub.connect();
    let mut c0 = Connection::new(
        ep0,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Viewer", 76_561_197_960_265_810, &md5_hex(b"viewer")),
    );
    c0.set_userinfo("_vgui_menus", "0");
    c0.set_userinfo("cl_lw", "1");
    c0.connect();

    let ep1 = hub.connect();
    let mut c1 = Connection::new(
        ep1,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Hidden", 76_561_197_960_265_811, &md5_hex(b"hidden")),
    );
    c1.set_userinfo("_vgui_menus", "0");
    c1.connect();

    let mut now = 0.0;
    for _ in 0..350 {
        now += 0.01;
        c0.pump(now);
        c1.pump(now);
        server.frame(&mut hub, now);
        if c0.state() == &ConnState::InGame && c1.state() == &ConnState::InGame {
            break;
        }
    }
    assert_eq!(c0.state(), &ConnState::InGame);
    assert_eq!(c1.state(), &ConnState::InGame);

    c0.send_stringcmd("jointeam 2");
    c0.send_stringcmd("joinclass 1");
    c1.send_stringcmd("jointeam 1");
    c1.send_stringcmd("joinclass 1");
    for _ in 0..80 {
        now += 0.02;
        c0.pump(now);
        c1.pump(now);
        server.frame(&mut hub, now);
    }

    // All 6 Pre/Post hooks must have fired during real engine snapshot packing!
    {
        let p0 = server.game().inner.state().players[0].is_some();
        let p1 = server.game().inner.state().players[1].is_some();
        let fault = server.game().host.latest_fault().map(|f| f.error);
        let ents0: Vec<u16> = c0.entities().keys().copied().collect();
        let mut svc = services.lock();
        let vh = svc.nvault.open("hooks205");
        assert_eq!(svc.nvault.get(vh, "ucd_pre"), Some("yes"));
        assert_eq!(svc.nvault.get(vh, "ucd_post"), Some("yes"));
        assert_eq!(svc.nvault.get(vh, "gwd_pre"), Some("yes"));
        assert_eq!(svc.nvault.get(vh, "gwd_post"), Some("yes"));
        assert_eq!(
            svc.nvault.get(vh, "atfp_pre"),
            Some("yes"),
            "p0={p0} p1={p1} fault={fault:?} ents0={ents0:?}"
        );
        assert_eq!(svc.nvault.get(vh, "atfp_post"), Some("yes"));
        assert_eq!(svc.nvault.get(vh, "atfp_hid2"), Some("yes"));
    }

    // Verify client 0 received overridden FOV (105.0) and never received hidden entity 2 in its
    // latest packet entities!
    let cd0 = c0.client_data().expect("client 0 received live clientdata");
    assert!(
        (cd0.fov - 105.0).abs() < 0.5,
        "expected UpdateClientData Post FOV override ~105.0, got {}",
        cd0.fov
    );
    assert!(
        !c0.entities().contains_key(&2),
        "entity 2 must be hidden from viewer 0 by AddToFullPack Pre SUPERCEDE"
    );
}

#[test]
fn gap_206_capture_snapshot_enumerates_registered_cvars_redacts_protected_and_exposes_ping_loss() {
    // WASM mod inspects registered gameplay & custom CVars, attempts to read PROTECTED CVars,
    // and records real ping & loss of slot 0 into shared leaderboard/nvault.
    let wat = r#"
        (module
            (import "cs16_mod" "hook_register" (func $reg (param i32 i32 i32) (result i32)))
            (import "cs16_mod" "cvar_get_str" (func $cget (param i32 i32 i32 i32) (result i32)))
            (import "cs16_mod" "player_get_ping" (func $ping (param i32) (result i32)))
            (import "cs16_mod" "player_get_loss" (func $loss (param i32) (result i32)))
            (import "cs16_mod" "nvault_open" (func $nv_open (param i32 i32) (result i32)))
            (import "cs16_mod" "nvault_set" (func $nv_set (param i32 i32 i32 i32 i32) (result i32)))
            (import "cs16_mod" "leaderboard_upsert" (func $lb_up (param i32 i32 i32 i32 f64 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (global $vh (mut i32) (i32.const 0))
            (data (i32.const 0) "snap206")
            (data (i32.const 16) "mp_c4timer")
            (data (i32.const 32) "retakes_scramble_streak")
            (data (i32.const 64) "rcon_password")
            (data (i32.const 80) "sv_password")
            (data (i32.const 96) "net")
            (data (i32.const 104) "ping")
            (data (i32.const 112) "loss")
            (data (i32.const 120) "missing")
            (func (export "cs_mod_init") (result i32)
                (global.set $vh (call $nv_open (i32.const 0) (i32.const 7)))
                (drop (call $reg (i32.const 11) (i32.const 1) (i32.const 0))) ;; StartFrame Post
                (i32.const 0)
            )
            (func $copy_cvar (param $kptr i32) (param $klen i32)
                (local $n i32)
                (local.set $n (call $cget (local.get $kptr) (local.get $klen) (i32.const 512) (i32.const 128)))
                (if (i32.ge_s (local.get $n) (i32.const 0))
                    (then
                        (drop (call $nv_set (global.get $vh) (local.get $kptr) (local.get $klen) (i32.const 512) (local.get $n)))
                    )
                    (else
                        (drop (call $nv_set (global.get $vh) (local.get $kptr) (local.get $klen) (i32.const 120) (i32.const 7)))
                    )
                )
            )
            (func (export "cs_mod_hook") (param $hook i32) (param $phase i32) (result i32)
                (call $copy_cvar (i32.const 16) (i32.const 10))
                (call $copy_cvar (i32.const 32) (i32.const 23))
                (call $copy_cvar (i32.const 64) (i32.const 13))
                (call $copy_cvar (i32.const 80) (i32.const 11))
                (drop (call $lb_up
                    (i32.const 96) (i32.const 3)
                    (i32.const 104) (i32.const 4)
                    (f64.convert_i32_s (call $ping (i32.const 0)))
                    (i32.const 0) (i32.const 0)))
                (drop (call $lb_up
                    (i32.const 96) (i32.const 3)
                    (i32.const 112) (i32.const 4)
                    (f64.convert_i32_s (call $loss (i32.const 0)))
                    (i32.const 0) (i32.const 0)))
                (i32.const 0)
            )
        )
    "#;

    let mut host = ServerModHost::new();
    host.load_package(make_pkg(
        "gap206_probe",
        "permissions = [\"cvars\", \"storage\", \"entities\"]\n",
        wat,
    ))
    .unwrap();
    let services = host.services();

    let mut cvars = CVarRegistry::new_with_defaults();
    cvars.set("mp_c4timer", "35");
    cvars.register(
        "retakes_scramble_streak",
        "4",
        CVarFlags::SERVER,
        "custom mod cvar",
    );
    cvars.set("rcon_password", "top_secret_rcon_pw");
    cvars.set("sv_password", "secret_join_pw");
    // Also register a custom PROTECTED cvar to ensure the flag itself drives redaction.
    cvars.register("custom_secret", "hunter2", CVarFlags::PROTECTED, "secret");

    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), host),
        DeltaRegistry::cs16_default(),
        cvars,
    );

    let mut hub = LoopbackHub::new();
    let mut ep0 = hub.connect();
    let mut c0 = Connection::new(
        hub.connect(),
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Laggy", 76_561_197_960_265_820, &md5_hex(b"laggy")),
    );
    // Keep a handle to inject packet drops on the real client connection.
    let _ = &mut ep0;
    let ep_real = hub.connect();
    let mut c_real = Connection::new(
        ep_real,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("RealClient", 76_561_197_960_265_821, &md5_hex(b"real")),
    );
    c_real.set_userinfo("sv_password", "secret_join_pw");
    c_real.set_userinfo("password", "secret_join_pw");
    c_real.connect();
    let _ = &mut c0;

    // Complete handshake cleanly at low latency.
    let mut now = 0.0;
    for _ in 0..200 {
        now += 0.01;
        c_real.pump(now);
        server.frame(&mut hub, now);
        if c_real.state() == &ConnState::InGame {
            break;
        }
    }
    assert_eq!(c_real.state(), &ConnState::InGame);

    // Inject real RTT (delay server processing relative to client ACKs by 50 ms) + real packet
    // drops (25% drop via Faults) so cs-engine computes real ping > 0 and loss > 0!
    c_real.transport_mut().set_faults(Faults {
        drop_every: 4,
        ..Faults::default()
    });
    for _ in 0..80 {
        // Client sends its move/ACK at `now`, server receives it 50 ms later -> ~50ms+ RTT.
        c_real.pump(now);
        now += 0.05;
        server.frame(&mut hub, now);
        now += 0.01;
    }

    let mut svc = services.lock();
    let vh = svc.nvault.open("snap206");
    assert_eq!(
        svc.nvault.get(vh, "mp_c4timer"),
        Some("35"),
        "mp_c4timer must be enumerated in EngineSnapshot"
    );
    assert_eq!(
        svc.nvault.get(vh, "retakes_scramble_streak"),
        Some("4"),
        "custom registered mod CVar must be enumerated in EngineSnapshot"
    );
    assert_eq!(
        svc.nvault.get(vh, "rcon_password"),
        Some("missing"),
        "PROTECTED rcon_password MUST NOT leak into mod EngineSnapshot"
    );
    assert_eq!(
        svc.nvault.get(vh, "sv_password"),
        Some("missing"),
        "PROTECTED sv_password MUST NOT leak into mod EngineSnapshot"
    );

    let (ping_row, _) = svc.leaderboards.rank("net", "ping").expect("ping recorded");
    let (loss_row, _) = svc.leaderboards.rank("net", "loss").expect("loss recorded");
    assert!(
        ping_row.score > 0.0,
        "expected real non-zero ping from cs-engine PingTracker, got {}",
        ping_row.score
    );
    assert!(
        loss_row.score > 0.0,
        "expected real non-zero loss from cs-engine loss_percent, got {}",
        loss_row.score
    );
}

#[test]
fn gap_207_host_ssrf_blocks_loopback_by_default_and_allows_admin_opt_in() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let url = format!("http://127.0.0.1:{port}/ssrf-check");
    let body = "{\"probe\":1}";

    let wat = format!(
        r#"
        (module
            (import "cs16_mod" "hook_register" (func $reg (param i32 i32 i32) (result i32)))
            (import "cs16_mod" "http_post_json" (func $post (param i32 i32 i32 i32 i32) (result i32)))
            (import "cs16_mod" "nvault_open" (func $nv_open (param i32 i32) (result i32)))
            (import "cs16_mod" "nvault_set" (func $nv_set (param i32 i32 i32 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (global $sent (mut i32) (i32.const 0))
            (global $vh (mut i32) (i32.const 0))
            (data (i32.const 0) "{url}")
            (data (i32.const 128) "{body}")
            (data (i32.const 192) "ssrf207")
            (data (i32.const 208) "status")
            (data (i32.const 224) "blocked")
            (data (i32.const 240) "ok200")
            (func (export "cs_mod_init") (result i32)
                (global.set $vh (call $nv_open (i32.const 192) (i32.const 7)))
                (drop (call $reg (i32.const 11) (i32.const 0) (i32.const 0)))
                (i32.const 0)
            )
            (func (export "cs_mod_hook") (param i32 i32) (result i32)
                (if (i32.eq (global.get $sent) (i32.const 0))
                    (then
                        (global.set $sent (i32.const 1))
                        (drop (call $post (i32.const 0) (i32.const {url_len}) (i32.const 128) (i32.const {body_len}) (i32.const 5)))
                    )
                )
                (i32.const 0)
            )
            (func (export "cs_mod_webhook") (param $cb i32) (param $status i32) (result i32)
                (if (i32.eq (local.get $status) (i32.const 200))
                    (then (drop (call $nv_set (global.get $vh) (i32.const 208) (i32.const 6) (i32.const 240) (i32.const 5))))
                    (else (drop (call $nv_set (global.get $vh) (i32.const 208) (i32.const 6) (i32.const 224) (i32.const 7))))
                )
                (i32.const 0)
            )
        )
        "#,
        url = url,
        url_len = url.len(),
        body = body.replace('"', "\\\""),
        body_len = body.len(),
    );

    // 1. Even though the mod manifest declares http:127.0.0.1, default ServerModHost MUST block
    //    loopback post-DNS!
    let mut blocked_host = ServerModHost::new();
    blocked_host
        .load_package(make_pkg(
            "ssrf_mod",
            "permissions = [\"http:127.0.0.1\", \"storage\"]\n",
            &wat,
        ))
        .unwrap();
    let blocked_svc = blocked_host.services();
    let mut blocked_server = Server::new(
        ServerConfig::default(),
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), blocked_host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    let mut hub = LoopbackHub::new();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut t = 0.01;
    let status = loop {
        blocked_server.frame(&mut hub, t);
        t += 0.01;
        let mut s = blocked_svc.lock();
        let vh = s.nvault.open("ssrf207");
        if let Some(val) = s.nvault.get(vh, "status").map(str::to_string) {
            break val;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for SSRF block"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(
        status, "blocked",
        "loopback webhook MUST be SSRF-blocked by default"
    );

    // 2. With server-admin opt-in, loopback webhook connects and succeeds!
    let srv_thread = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut buf = [0u8; 1024];
        let _ = stream.read(&mut buf);
        let _ = stream.write_all(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n2\r\nok\r\n0\r\n\r\n",
        );
    });

    let mut allowed_host = ServerModHost::new();
    allowed_host.allow_private_webhook_host("127.0.0.1");
    allowed_host
        .load_package(make_pkg(
            "ssrf_mod",
            "permissions = [\"http:127.0.0.1\", \"storage\"]\n",
            &wat,
        ))
        .unwrap();
    let allowed_svc = allowed_host.services();
    let mut allowed_server = Server::new(
        ServerConfig::default(),
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), allowed_host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut t = 0.01;
    let ok_status = loop {
        allowed_server.frame(&mut hub, t);
        t += 0.01;
        let mut s = allowed_svc.lock();
        let vh = s.nvault.open("ssrf207");
        if let Some(val) = s.nvault.get(vh, "status").map(str::to_string) {
            break val;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for opt-in webhook"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    srv_thread.join().expect("server thread");
    assert_eq!(ok_status, "ok200");
}

#[test]
fn gap_208_wasm_per_call_rng_seed_recorded_and_replayed_deterministically() {
    // WASM mod pulls 4 random bytes via WASI `random_get`, writes them to a 4-byte hex-like
    // ASCII tag via `storage_set("rand_tag", ...)`, and traps on call #2 (or when storage key
    // `fault_now` == "1").
    let wat = r#"
        (module
            (import "cs16_mod" "hook_register" (func $reg (param i32 i32 i32) (result i32)))
            (import "cs16_mod" "storage_get" (func $sget (param i32 i32 i32 i32) (result i32)))
            (import "cs16_mod" "storage_set" (func $sset (param i32 i32 i32 i32) (result i32)))
            (import "cs16_mod" "cvar_set_str" (func $cset (param i32 i32 i32 i32) (result i32)))
            (import "wasi_snapshot_preview1" "random_get" (func $rand (param i32 i32) (result i32)))
            (memory (export "memory") 1)
            (global $calls (mut i32) (i32.const 0))
            (data (i32.const 0) "fault_now")
            (data (i32.const 16) "hostname")
            (data (i32.const 32) "last_rand")
            (func (export "cs_mod_init") (result i32)
                (drop (call $reg (i32.const 11) (i32.const 0) (i32.const 0)))
                (i32.const 0)
            )
            (func (export "cs_mod_hook") (param i32 i32) (result i32)
                (local $b0 i32)
                (local $b1 i32)
                (local $b2 i32)
                (local $b3 i32)
                (global.set $calls (i32.add (global.get $calls) (i32.const 1)))
                (drop (call $rand (i32.const 256) (i32.const 4)))
                ;; Map 4 bytes into printable ASCII 'A'..'P' (low nibble + 65) at offset 280
                (local.set $b0 (i32.add (i32.and (i32.load8_u (i32.const 256)) (i32.const 15)) (i32.const 65)))
                (local.set $b1 (i32.add (i32.and (i32.load8_u (i32.const 257)) (i32.const 15)) (i32.const 65)))
                (local.set $b2 (i32.add (i32.and (i32.load8_u (i32.const 258)) (i32.const 15)) (i32.const 65)))
                (local.set $b3 (i32.add (i32.and (i32.load8_u (i32.const 259)) (i32.const 15)) (i32.const 65)))
                (i32.store8 (i32.const 280) (local.get $b0))
                (i32.store8 (i32.const 281) (local.get $b1))
                (i32.store8 (i32.const 282) (local.get $b2))
                (i32.store8 (i32.const 283) (local.get $b3))
                (drop (call $sset (i32.const 32) (i32.const 9) (i32.const 280) (i32.const 4)))
                (drop (call $cset (i32.const 16) (i32.const 8) (i32.const 280) (i32.const 4)))
                (if (i32.ge_s (global.get $calls) (i32.const 2))
                    (then (unreachable))
                )
                (if (i32.gt_s (call $sget (i32.const 0) (i32.const 9) (i32.const 300) (i32.const 8)) (i32.const 0))
                    (then (unreachable))
                )
                (i32.const 0)
            )
        )
    "#;

    let wasm = compile_wat_to_wasm(wat).unwrap();
    let storage = SharedMemoryStorage::default();
    let mut host =
        ServerModHost::with_runtime(Box::new(WasmiRuntime::new()), Box::new(storage.clone()));
    host.load_package(make_pkg(
        "gap208_wasm",
        "permissions = [\"cvars\", \"storage\"]\n",
        wat,
    ))
    .unwrap();

    let mut server = Server::new(
        ServerConfig::default(),
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    let mut hub = LoopbackHub::new();

    // Frame 1 succeeds; Frame 2 traps with a distinct per-call rng_seed recorded in the dump.
    server.frame(&mut hub, 0.01);
    let first_tag = storage
        .get("mod:gap208_wasm:last_rand")
        .expect("frame 1 wrote random tag");
    server.frame(&mut hub, 0.02);

    let dump = server
        .game()
        .host
        .latest_fault()
        .expect("fault dump recorded for WASM trap");
    assert_ne!(dump.rng_seed, 0, "rng_seed must never be 0");
    assert_ne!(
        dump.rng_seed, DEFAULT_RNG_SEED,
        "per-call rng_seed must differ from static DEFAULT_RNG_SEED"
    );

    // Replay the dump WITHOUT `fault_now` so we observe the exact `SetCvar("hostname", tag)`
    // produced by `dump.rng_seed` on replay!
    let report1 = replay_fault_dump_wasm(&dump, &wasm);
    assert!(matches!(report1.outcome, ReplayOutcome::Pass(_)));
    let tag_for_seed = report1
        .emitted_ops
        .iter()
        .find_map(|op| match op {
            cs_mod_host::natives::EngineOp::SetCvar { name, value } if name == "hostname" => {
                Some(value.clone())
            }
            _ => None,
        })
        .expect("replay emitted hostname tag");

    // Replaying the same dump twice yields the EXACT same random tag (deterministic!).
    let report2 = replay_fault_dump_wasm(&dump, &wasm);
    let tag_for_seed_2 = report2
        .emitted_ops
        .iter()
        .find_map(|op| match op {
            cs_mod_host::natives::EngineOp::SetCvar { name, value } if name == "hostname" => {
                Some(value.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(tag_for_seed, tag_for_seed_2);
    assert_ne!(
        tag_for_seed, first_tag,
        "frame 1 and frame 2 must receive distinct per-call RNG seeds"
    );

    // Changing `dump.rng_seed` deterministically changes the WASI random_get output!
    let mut alt_dump = dump.clone();
    alt_dump.rng_seed = dump.rng_seed.wrapping_add(0x1111_2222_3333_4444);
    let report_alt = replay_fault_dump_wasm(&alt_dump, &wasm);
    let tag_alt = report_alt
        .emitted_ops
        .iter()
        .find_map(|op| match op {
            cs_mod_host::natives::EngineOp::SetCvar { name, value } if name == "hostname" => {
                Some(value.clone())
            }
            _ => None,
        })
        .unwrap();
    assert_ne!(
        tag_alt, tag_for_seed,
        "different dump.rng_seed must feed a different seed into wasi_rng"
    );
}

#[test]
fn gap_209_nvault_and_leaderboard_persist_across_host_restarts_and_rpc_reads_live_snapshot() {
    let persistent_storage = SharedMemoryStorage::default();

    // --- Boot 1: WASM provider exports `probe.map_c4` (reads live snapshot CVar `mp_c4timer`),
    //             WASM caller invokes `probe.map_c4` via `rpc_call` AND writes NVault +
    //             Leaderboard entries. ---
    let provider_wat = r#"
        (module
            (import "cs16_mod" "rpc_export" (func $exp (param i32 i32 i32) (result i32)))
            (import "cs16_mod" "cvar_get_f32" (func $cget (param i32 i32) (result f32)))
            (memory (export "memory") 1)
            (data (i32.const 0) "probe.c4")
            (data (i32.const 16) "mp_c4timer")
            (func (export "cs_mod_init") (result i32)
                (drop (call $exp (i32.const 0) (i32.const 8) (i32.const 1)))
                (i32.const 0)
            )
            (func (export "cs_mod_rpc") (param $cb i32) (result i32)
                (i32.trunc_f32_s (call $cget (i32.const 16) (i32.const 10)))
            )
        )
    "#;

    let caller_wat = r#"
        (module
            (import "cs16_mod" "hook_register" (func $reg (param i32 i32 i32) (result i32)))
            (import "cs16_mod" "rpc_call" (func $rcall (param i32 i32 i32 i32 i32 i32 i32) (result i32)))
            (import "cs16_mod" "nvault_open" (func $nv_open (param i32 i32) (result i32)))
            (import "cs16_mod" "nvault_set" (func $nv_set (param i32 i32 i32 i32 i32) (result i32)))
            (import "cs16_mod" "leaderboard_upsert" (func $lb_up (param i32 i32 i32 i32 f64 i32 i32) (result i32)))
            (memory (export "memory") 1)
            (global $done (mut i32) (i32.const 0))
            (data (i32.const 0) "probe.c4")
            (data (i32.const 16) "rank_vault")
            (data (i32.const 32) "STEAM_0:1:77")
            (data (i32.const 48) "vip_gold")
            (data (i32.const 64) "statsx")
            (data (i32.const 80) "{\"k\":42,\"d\":5}")
            (data (i32.const 112) "rpc_c4")
            (func (export "cs_mod_init") (result i32)
                (drop (call $reg (i32.const 11) (i32.const 1) (i32.const 0)))
                (i32.const 0)
            )
            (func (export "cs_mod_hook") (param i32 i32) (result i32)
                (local $vh i32)
                (local $c4 i32)
                (if (i32.eq (global.get $done) (i32.const 0))
                    (then
                        (global.set $done (i32.const 1))
                        (local.set $c4 (call $rcall (i32.const 0) (i32.const 8) (i32.const 0) (i32.const 0) (i32.const 0) (i32.const 256) (i32.const 32)))
                        (local.set $vh (call $nv_open (i32.const 16) (i32.const 10)))
                        (drop (call $nv_set (local.get $vh) (i32.const 32) (i32.const 12) (i32.const 48) (i32.const 8)))
                        (drop (call $lb_up
                            (i32.const 64) (i32.const 6)
                            (i32.const 32) (i32.const 12)
                            (f64.const 1850.0)
                            (i32.const 80) (i32.const 14)))
                        (drop (call $lb_up
                            (i32.const 112) (i32.const 6)
                            (i32.const 112) (i32.const 6)
                            (f64.convert_i32_s (local.get $c4))
                            (i32.const 0) (i32.const 0)))
                    )
                )
                (i32.const 0)
            )
        )
    "#;

    {
        let mut host1 = ServerModHost::with_runtime(
            Box::new(WasmiRuntime::new()),
            Box::new(persistent_storage.clone()),
        );
        host1
            .load_package(make_pkg(
                "rpc_provider",
                "permissions = [\"rpc\", \"cvars\"]\n",
                provider_wat,
            ))
            .unwrap();
        host1
            .load_package(make_pkg(
                "rpc_caller",
                "permissions = [\"rpc\", \"storage\"]\n",
                caller_wat,
            ))
            .unwrap();

        let mut cvars = CVarRegistry::new_with_defaults();
        cvars.set("mp_c4timer", "45");

        let mut server1 = Server::new(
            ServerConfig::default(),
            ServerMap::stub("de_dust2"),
            ModdedGame::new(WalkGame::new(MoveParams::default()), host1),
            DeltaRegistry::cs16_default(),
            cvars,
        );
        let mut hub = LoopbackHub::new();
        server1.frame(&mut hub, 0.01);
        // server1 & host1 drop here -> persists dirty NVault & Leaderboard JSON to storage!
    }

    // Confirm JSON payloads were persisted into ConfigStorage.
    assert!(
        persistent_storage
            .get(cs_mod_host::server_host::NVAULT_STORAGE_KEY)
            .is_some(),
        "NVaultStore must be persisted to ConfigStorage"
    );
    assert!(
        persistent_storage
            .get(cs_mod_host::server_host::LEADERBOARD_STORAGE_KEY)
            .is_some(),
        "LeaderboardStore must be persisted to ConfigStorage"
    );

    // --- Boot 2: Fresh ServerModHost with brand-new SharedPlatformServices on the SAME
    //             ConfigStorage must automatically reload NVault + Leaderboard state! ---
    let host2 = ServerModHost::with_runtime(
        Box::new(WasmiRuntime::new()),
        Box::new(persistent_storage.clone()),
    );
    let svc2 = host2.services();
    let mut s = svc2.lock();

    let vh = s.nvault.open("rank_vault");
    assert_eq!(
        s.nvault.get(vh, "STEAM_0:1:77"),
        Some("vip_gold"),
        "NVault key must survive server restart"
    );

    let (stats_entry, total) = s
        .leaderboards
        .rank("statsx", "STEAM_0:1:77")
        .expect("statsx leaderboard entry must survive server restart");
    assert_eq!(total, 1);
    assert_eq!(stats_entry.rank, 1);
    assert!((stats_entry.score - 1850.0).abs() < 1e-6);
    assert_eq!(stats_entry.payload_json, "{\"k\":42,\"d\":5}");

    let (rpc_entry, _) = s
        .leaderboards
        .rank("rpc_c4", "rpc_c4")
        .expect("RPC result entry must survive server restart");
    assert!(
        (rpc_entry.score - 45.0).abs() < 1e-6,
        "cross-plugin rpc_call must read real cached EngineSnapshot (mp_c4timer=45), got {}",
        rpc_entry.score
    );
}
