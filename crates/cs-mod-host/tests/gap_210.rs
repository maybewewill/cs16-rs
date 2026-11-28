//! End-to-end behavioural tests for `GAP-210` (ServerExec quote-aware `;` splitting & full
//! command dispatch, `ClientModHost` `storage_writes` + `ClientExec` propagation from HUD/input,
//! C++ SDK `CS16_EXPORT_PLUGIN()` completeness, and every showcase mod source fix compiled into
//! a temporary directory so tracked `mods/**/*.wasm` files are NEVER modified).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

use cs_clientcore::{ConnState, Connection, ConnectionConfig};
use cs_cvar::CVarRegistry;
use cs_engine::{Server, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_mod_api::{
    DEFAULT_FUEL_PER_FRAME, DEFAULT_MEMORY_BYTES, HookId, HookPhase, ModManifest, Permission,
    Permissions, VfxOp,
};
use cs_mod_host::natives::{ActiveEvent, ClientSnap, EngineOp, EngineSnapshot, EntitySnap};
use cs_mod_host::runtime::ModExecContext;
use cs_mod_host::server_host::{split_server_exec_cfg, split_server_exec_commands};
use cs_mod_host::{
    ClientModHost, ClientModStatus, LoadedPackage, ModCallOutcome, ModInstance, ModRuntime,
    ModStatus, ModdedGame, PythonModRuntime, RuntimeError, ServerModHost, WasmiRuntime,
    compile_wat_to_wasm, load_package_dir,
};
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::DeltaRegistry;
use cs_sim::pmove::MoveParams;
use cs_sim::walk_game::WalkGame;
use cs_transport::{LoopbackHub, PeerAddr};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn temp_wasm_build_root() -> PathBuf {
    std::env::temp_dir().join("cs16_rs_gap210_wasm_build")
}

/// Serializes nested `cargo build` / `go build` calls against the shared temp cache so parallel
/// test threads never contend on the same output artifact, and NEVER writes under `mods/`.
fn build_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn build_rust_showcase_wasm(mod_rel_dir: &str, crate_name: &str) -> Vec<u8> {
    let _guard = build_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mod_dir = repo_root().join(mod_rel_dir);
    let manifest_path = mod_dir.join("Cargo.toml");
    let target_dir = temp_wasm_build_root().join("cargo-target");
    std::fs::create_dir_all(&target_dir).expect("create temp cargo target dir");

    // Preserve pre-existing Cargo.lock state (never dirty tracked/untracked files under `mods/`).
    let lock_path = mod_dir.join("Cargo.lock");
    let had_lock = lock_path.exists();

    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string()));
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(&manifest_path)
        .arg("--target")
        .arg("wasm32-unknown-unknown")
        .arg("--target-dir")
        .arg(&target_dir)
        .env("CARGO_BUILD_JOBS", "4")
        .env("CARGO_INCREMENTAL", "0");
    if had_lock {
        cmd.arg("--locked");
    }
    let output = cmd.output().expect("spawn cargo build for showcase mod");
    if !had_lock && lock_path.exists() {
        let _ = std::fs::remove_file(&lock_path);
    }
    assert!(
        output.status.success(),
        "cargo build failed for {mod_rel_dir}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let wasm_path = target_dir
        .join("wasm32-unknown-unknown")
        .join("debug")
        .join(format!("{crate_name}.wasm"));
    std::fs::read(&wasm_path)
        .unwrap_or_else(|e| panic!("failed to read compiled wasm {}: {e}", wasm_path.display()))
}

fn build_go_showcase_wasm(mod_rel_dir: &str) -> Vec<u8> {
    let _guard = build_lock().lock().unwrap_or_else(|e| e.into_inner());
    let mod_dir = repo_root().join(mod_rel_dir);
    let out_dir = temp_wasm_build_root().join("go-out");
    std::fs::create_dir_all(&out_dir).expect("create temp go out dir");
    let out_wasm = out_dir.join(format!("{}.wasm", mod_rel_dir.replace(['/', '\\'], "_")));

    let output = Command::new("go")
        .arg("build")
        .arg("-buildmode=c-shared")
        .arg("-o")
        .arg(&out_wasm)
        .arg(".")
        .current_dir(&mod_dir)
        .env("GOOS", "wasip1")
        .env("GOARCH", "wasm")
        .output()
        .expect("spawn go build for Go showcase mod");
    assert!(
        output.status.success(),
        "go build failed for {mod_rel_dir}:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    std::fs::read(&out_wasm)
        .unwrap_or_else(|e| panic!("failed to read Go wasm {}: {e}", out_wasm.display()))
}

fn load_pkg_with_override_wasm(mod_rel_dir: &str, server_wasm: Vec<u8>) -> LoadedPackage {
    let mut pkg = load_package_dir(&repo_root().join(mod_rel_dir)).expect("load showcase dir");
    pkg.server_wasm = Some(server_wasm);
    pkg
}

fn make_wat_pkg(id: &str, perms: Permissions, wat: &str) -> LoadedPackage {
    let wasm = compile_wat_to_wasm(wat).expect("compile wat");
    let manifest = ModManifest {
        id: id.to_string(),
        name: id.to_string(),
        version: "1.0.0".to_string(),
        api_version: cs_mod_api::ABI_VERSION,
        side: cs_mod_api::ModSide::Server,
        entry_server: Some("server.wasm".to_string()),
        entry_client: None,
        dependencies: Vec::new(),
        permissions: perms,
        http_hosts: Vec::new(),
        assets: Vec::new(),
        custom_usermsgs: Vec::new(),
        fuel_per_frame: DEFAULT_FUEL_PER_FRAME,
        max_memory_bytes: DEFAULT_MEMORY_BYTES,
    };
    LoadedPackage {
        manifest,
        server_wasm: Some(wasm),
        client_wasm: None,
        assets: BTreeMap::new(),
        source_path: None,
        client_bundle: None,
    }
}

fn pump_walk(
    server: &mut Server<ModdedGame<WalkGame>>,
    hub: &mut LoopbackHub,
    conn: &mut Connection<cs_transport::LoopbackEndpoint>,
    now: &mut f64,
    steps: usize,
) {
    for _ in 0..steps {
        *now += 0.01;
        conn.pump(*now);
        server.frame(hub, *now);
    }
}

#[test]
fn gap_210_server_exec_splits_semicolons_respecting_quotes_and_dispatches_all_commands() {
    // 1. Direct splitter tests: quoted `;` and `//` stay verbatim; unquoted `;` and `//` split/comment.
    let split = split_server_exec_commands(
        r#"hostname "Frag;Arena // 24/7"; sv_gravity 650 // low grav
mp_timelimit 35; banid 0 VALVE_0:1:42 kick"#,
    );
    assert_eq!(
        split,
        vec![
            r#"hostname "Frag;Arena // 24/7""#,
            "sv_gravity 650",
            "mp_timelimit 35",
            "banid 0 VALVE_0:1:42 kick",
        ]
    );
    assert_eq!(
        split_server_exec_commands("sv_gravity 700\0; changelevel de_nuke"),
        vec!["sv_gravity 700"]
    );

    // 2. End-to-end live server test: a WASM mod calls `server_exec` with quoted `;`, `exec`,
    //    `banid ... kick`, `kick`, and `changelevel`.
    let cfg_dir = temp_wasm_build_root().join("server_exec_cfgs");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("match.cfg"),
        "// match config\nmp_timelimit 42; mp_friendlyfire 1\n",
    )
    .unwrap();

    let wat = r#"
(module
  (import "cs16_mod" "hook_register" (func $hook_reg (param i32 i32 i32) (result i32)))
  (import "cs16_mod" "register_command" (func $reg_cmd (param i32 i32) (result i32)))
  (import "cs16_mod" "hook_arg_str" (func $arg_str (param i32 i32 i32) (result i32)))
  (import "cs16_mod" "server_exec" (func $sv_exec (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "run_exec")
  (data (i32.const 32) "hostname \"Frag;Arena // 24/7\"; sv_gravity 650; exec match.cfg")
  (data (i32.const 128) "changelevel de_inferno")
  (func (export "cs_mod_init") (result i32)
    (drop (call $hook_reg (i32.const 7) (i32.const 0) (i32.const 0)))
    (drop (call $reg_cmd (i32.const 0) (i32.const 8)))
    (i32.const 0)
  )
  (func (export "cs_mod_hook") (param $hook i32) (param $phase i32) (result i32)
    (local $n i32)
    ;; hook_arg_str(2) is full command line; `run_exec <payload>` or `run_exec` default batch.
    (local.set $n (call $arg_str (i32.const 0) (i32.const 256) (i32.const 64)))
    (if (i32.eq (local.get $n) (i32.const 8))
      (then
        (local.set $n (call $arg_str (i32.const 1) (i32.const 384) (i32.const 256)))
        (if (i32.gt_s (local.get $n) (i32.const 0))
          (then
            (if (i32.eq (i32.load8_u (i32.const 384)) (i32.const 99)) ;; 'c' -> changelevel
              (then (drop (call $sv_exec (i32.const 128) (i32.const 22))))
              (else (drop (call $sv_exec (i32.const 384) (local.get $n))))
            )
          )
          (else
            (drop (call $sv_exec (i32.const 32) (i32.const 61)))
          )
        )
        (return (i32.const 1))
      )
    )
    (i32.const 0)
  )
)
"#;
    let mut host = ServerModHost::new();
    host.set_configs_dir(&cfg_dir);
    host.load_package(make_wat_pkg(
        "exec_tester",
        Permissions::from_bits_truncate((Permission::Commands as u32) | (Permission::Cvars as u32)),
        wat,
    ))
    .unwrap();

    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );

    let mut hub = LoopbackHub::new();
    let ep = hub.connect();
    let mut conn = Connection::new(
        ep,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("bob", 76_561_197_960_265_730, &md5_hex(b"gap210")),
    );
    conn.connect();
    let mut now = 0.0;
    for _ in 0..250 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
        if conn.state() == &ConnState::InGame {
            break;
        }
    }
    assert_eq!(conn.state(), &ConnState::InGame);

    // Run semicolon-delimited command with quotes + `exec match.cfg`.
    conn.send_stringcmd("run_exec");
    pump_walk(&mut server, &mut hub, &mut conn, &mut now, 10);
    assert_eq!(server.cvar_str("hostname"), "Frag;Arena // 24/7");
    assert_eq!(server.cvar_i32("sv_gravity"), 650);
    assert_eq!(server.cvar_i32("mp_timelimit"), 42);
    assert_eq!(server.cvar_i32("mp_friendlyfire"), 1);

    // Issue `changelevel de_inferno` via ServerExec.
    conn.send_stringcmd("run_exec change");
    pump_walk(&mut server, &mut hub, &mut conn, &mut now, 10);
    assert_eq!(
        server.take_pending_change_level().as_deref(),
        Some("de_inferno")
    );

    // Issue `banid 0 VALVE_ID_LOOPBACK kick` via ServerExec -> kicks Bob AND blocks reconnect!
    conn.send_stringcmd("run_exec \"banid 0 VALVE_ID_LOOPBACK kick\"");
    pump_walk(&mut server, &mut hub, &mut conn, &mut now, 15);
    assert!(
        server
            .game_mut()
            .host
            .is_auth_id_banned("VALVE_ID_LOOPBACK", now),
        "banid must record VALVE_ID_LOOPBACK in ban_list"
    );
    assert_ne!(
        conn.state(),
        &ConnState::InGame,
        "banned player must be kicked"
    );

    // Reconnect attempt from the same loopback identity must be rejected by ModdedGame::client_connect.
    let ep2 = hub.connect();
    let mut conn2 = Connection::new(
        ep2,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("bob_retry", 76_561_197_960_265_730, &md5_hex(b"gap210b")),
    );
    conn2.connect();
    for _ in 0..80 {
        now += 0.01;
        conn2.pump(now);
        server.frame(&mut hub, now);
    }
    assert_ne!(
        conn2.state(),
        &ConnState::InGame,
        "banned player must not be allowed to reconnect"
    );
}

#[test]
fn gap_210_server_exec_large_cfg_past_1024_bytes_and_unclosed_quote_newline_reset() {
    // 1. Direct splitter check: unclosed `"` on line 1 MUST reset on `\n` and `\r\n` so line 2 runs.
    assert_eq!(
        split_server_exec_commands("hostname \"unclosed\nsv_gravity 400"),
        vec!["hostname \"unclosed", "sv_gravity 400"]
    );
    assert_eq!(
        split_server_exec_commands("hostname \"unclosed\r\nsv_gravity 450; mp_friendlyfire 1"),
        vec!["hostname \"unclosed", "sv_gravity 450", "mp_friendlyfire 1"]
    );

    // 2. Build a >1600-byte `.cfg` file with comments/CVars pushing `mp_friendlyfire 1` past byte
    //    1200, plus an unclosed quote line followed by `sv_gravity 400` and `mp_timelimit 55`.
    let mut large_cfg = String::new();
    for i in 0..32 {
        large_cfg.push_str(&format!(
            "// padding comment line {i:02} — ensures cfg exceeds 1024 bytes\n"
        ));
    }
    assert!(
        large_cfg.len() > 1200,
        "prefix must exceed MAX_CONSOLE_LINE (1024), got {}",
        large_cfg.len()
    );
    large_cfg.push_str("mp_friendlyfire 1\n");
    large_cfg.push_str("hostname \"UnclosedBanner\n");
    large_cfg.push_str("sv_gravity 400; mp_timelimit 55\n");
    assert!(large_cfg.len() > 1500);

    let cfg_cmds = split_server_exec_cfg(&large_cfg);
    assert!(
        cfg_cmds.iter().any(|c| c == "mp_friendlyfire 1"),
        "split_server_exec_cfg must preserve commands past byte 1200: {cfg_cmds:?}"
    );
    assert!(
        cfg_cmds.iter().any(|c| c == "sv_gravity 400"),
        "unclosed quote must not swallow subsequent cfg lines: {cfg_cmds:?}"
    );
    assert!(cfg_cmds.iter().any(|c| c == "mp_timelimit 55"));

    // 3. End-to-end live server test executing `exec large.cfg` via EngineOp::ServerExec.
    let cfg_dir = temp_wasm_build_root().join("server_exec_large_cfgs");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(cfg_dir.join("large.cfg"), &large_cfg).unwrap();

    let wat = r#"
(module
  (import "cs16_mod" "hook_register" (func $hook_reg (param i32 i32 i32) (result i32)))
  (import "cs16_mod" "register_command" (func $reg_cmd (param i32 i32) (result i32)))
  (import "cs16_mod" "server_exec" (func $sv_exec (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "run_bigcfg")
  (data (i32.const 32) "exec large.cfg")
  (func (export "cs_mod_init") (result i32)
    (drop (call $hook_reg (i32.const 7) (i32.const 0) (i32.const 0)))
    (drop (call $reg_cmd (i32.const 0) (i32.const 10)))
    (i32.const 0)
  )
  (func (export "cs_mod_hook") (param $hook i32) (param $phase i32) (result i32)
    (drop (call $sv_exec (i32.const 32) (i32.const 14)))
    (i32.const 1)
  )
)
"#;
    let mut host = ServerModHost::new();
    host.set_configs_dir(&cfg_dir);
    host.load_package(make_wat_pkg(
        "bigcfg_tester",
        Permissions::from_bits_truncate((Permission::Commands as u32) | (Permission::Cvars as u32)),
        wat,
    ))
    .unwrap();

    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );

    let mut hub = LoopbackHub::new();
    let ep = hub.connect();
    let mut conn = Connection::new(
        ep,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("alice", 76_561_197_960_265_739, &md5_hex(b"bigcfg")),
    );
    conn.connect();
    let mut now = 0.0;
    for _ in 0..250 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
        if conn.state() == &ConnState::InGame {
            break;
        }
    }
    assert_eq!(conn.state(), &ConnState::InGame);

    conn.send_stringcmd("run_bigcfg");
    pump_walk(&mut server, &mut hub, &mut conn, &mut now, 10);

    assert_eq!(
        server.cvar_i32("mp_friendlyfire"),
        1,
        "command past byte 1200 in >1500B cfg must execute"
    );
    assert_eq!(
        server.cvar_i32("sv_gravity"),
        400,
        "line following unclosed quote in cfg must execute"
    );
    assert_eq!(server.cvar_i32("mp_timelimit"), 55);
}

struct DummyPyInstance;

impl ModInstance for DummyPyInstance {
    fn call_init(&mut self, _ctx: &ModExecContext<'_>) -> Result<ModCallOutcome, RuntimeError> {
        Ok(ModCallOutcome::default())
    }
    fn call_hook(
        &mut self,
        _hook: HookId,
        _phase: HookPhase,
        _ctx: &ModExecContext<'_>,
    ) -> Result<ModCallOutcome, RuntimeError> {
        Ok(ModCallOutcome::default())
    }
    fn call_timer(
        &mut self,
        _cb_id: i32,
        _arg: i32,
        _ctx: &ModExecContext<'_>,
    ) -> Result<ModCallOutcome, RuntimeError> {
        Ok(ModCallOutcome::default())
    }
    fn call_client_hud(
        &mut self,
        _dt_ms: i32,
        _ctx: &ModExecContext<'_>,
    ) -> Result<ModCallOutcome, RuntimeError> {
        Ok(ModCallOutcome::default())
    }
    fn call_client_usermsg(
        &mut self,
        _ctx: &ModExecContext<'_>,
    ) -> Result<ModCallOutcome, RuntimeError> {
        Ok(ModCallOutcome::default())
    }
    fn call_client_input(
        &mut self,
        _key: i32,
        _pressed: bool,
        _ctx: &ModExecContext<'_>,
    ) -> Result<ModCallOutcome, RuntimeError> {
        Ok(ModCallOutcome::default())
    }
    fn memory_bytes(&self) -> usize {
        1024
    }
}

struct DummyPyRuntime;

impl ModRuntime for DummyPyRuntime {
    fn name(&self) -> &'static str {
        "dummy-python"
    }
    fn instantiate(
        &self,
        _mod_id: &str,
        _wasm_or_wat: &[u8],
        _permissions: Permissions,
        _max_memory_bytes: usize,
    ) -> Result<Box<dyn ModInstance>, RuntimeError> {
        Ok(Box::new(DummyPyInstance))
    }
}

impl PythonModRuntime for DummyPyRuntime {
    fn synthesize_manifest(
        &self,
        mod_id_fallback: &str,
        file_name: &str,
        _source: &str,
    ) -> Result<ModManifest, String> {
        Ok(ModManifest {
            id: mod_id_fallback.to_string(),
            name: mod_id_fallback.to_string(),
            version: "1.0.0".to_string(),
            api_version: cs_mod_api::ABI_VERSION,
            side: cs_mod_api::ModSide::Server,
            entry_server: Some(file_name.to_string()),
            entry_client: None,
            dependencies: Vec::new(),
            permissions: Permissions::from_bits_truncate(0),
            http_hosts: Vec::new(),
            assets: Vec::new(),
            custom_usermsgs: Vec::new(),
            fuel_per_frame: DEFAULT_FUEL_PER_FRAME,
            max_memory_bytes: DEFAULT_MEMORY_BYTES,
        })
    }
}

#[test]
fn gap_210_server_exec_mod_unload_clears_py_watch_and_blocks_autoreload() {
    let py_dir = temp_wasm_build_root().join("server_exec_py_unload");
    std::fs::create_dir_all(&py_dir).unwrap();
    let victim_path = py_dir.join("py_watch_victim.py");
    let keeper_path = py_dir.join("py_watch_keeper.py");
    std::fs::write(&victim_path, "# v1 victim\n").unwrap();
    std::fs::write(&keeper_path, "# v1 keeper\n").unwrap();

    let wat = r#"
(module
  (import "cs16_mod" "hook_register" (func $hook_reg (param i32 i32 i32) (result i32)))
  (import "cs16_mod" "register_command" (func $reg_cmd (param i32 i32) (result i32)))
  (import "cs16_mod" "server_exec" (func $sv_exec (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "do_unload")
  (data (i32.const 32) "mod_unload py_watch_victim")
  (func (export "cs_mod_init") (result i32)
    (drop (call $hook_reg (i32.const 7) (i32.const 0) (i32.const 0)))
    (drop (call $reg_cmd (i32.const 0) (i32.const 9)))
    (i32.const 0)
  )
  (func (export "cs_mod_hook") (param $hook i32) (param $phase i32) (result i32)
    (drop (call $sv_exec (i32.const 32) (i32.const 26)))
    (i32.const 1)
  )
)
"#;

    let mut host = ServerModHost::new();
    host.set_python_runtime(Box::new(DummyPyRuntime));
    let victim_id = host.load_python_file(&victim_path).expect("load victim py");
    let keeper_id = host.load_python_file(&keeper_path).expect("load keeper py");
    assert_eq!(victim_id, "py_watch_victim");
    assert_eq!(keeper_id, "py_watch_keeper");
    assert!(host.has_python_watch("py_watch_victim"));
    assert!(host.has_python_watch("py_watch_keeper"));

    host.load_package(make_wat_pkg(
        "unloader",
        Permissions::from_bits_truncate(Permission::Commands as u32),
        wat,
    ))
    .unwrap();

    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );

    let mut hub = LoopbackHub::new();
    let ep = hub.connect();
    let mut conn = Connection::new(
        ep,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("admin", 76_561_197_960_265_740, &md5_hex(b"pyunl")),
    );
    conn.connect();
    let mut now = 0.0;
    for _ in 0..250 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
        if conn.state() == &ConnState::InGame {
            break;
        }
    }
    assert_eq!(conn.state(), &ConnState::InGame);

    // Unload ONLY `py_watch_victim` via `EngineOp::ServerExec`.
    conn.send_stringcmd("do_unload");
    pump_walk(&mut server, &mut hub, &mut conn, &mut now, 10);

    assert!(
        !server.game_mut().host.has_python_watch("py_watch_victim"),
        "ServerExec `mod_unload` must remove the target from py_watch"
    );
    assert!(
        server.game_mut().host.has_python_watch("py_watch_keeper"),
        "unrelated Python mod must remain in py_watch"
    );
    assert!(
        server
            .game_mut()
            .host
            .list_mods()
            .iter()
            .all(|m| m.id != "py_watch_victim"),
        "unloaded Python mod must be removed from active load_order"
    );

    // Mutate BOTH scripts on disk (change length so stamp definitely changes) and trigger autoreload.
    std::fs::write(&victim_path, "# v2 victim modified after mod_unload\n").unwrap();
    std::fs::write(&keeper_path, "# v2 keeper modified while active\n").unwrap();
    let reloaded = server.game_mut().host.poll_autoreload(now + 5.0, true);
    assert_eq!(
        reloaded,
        vec![("py_watch_keeper".to_string(), Ok(()))],
        "poll_autoreload must reload keeper and MUST NOT resurrect unloaded victim"
    );
    assert!(
        server
            .game_mut()
            .host
            .list_mods()
            .iter()
            .all(|m| m.id != "py_watch_victim"),
        "unloaded Python mod must NOT resurrect after poll_autoreload"
    );
}

#[test]
fn gap_210_client_mod_host_propagates_storage_writes_and_client_exec_from_hud_and_input() {
    let wat = r#"
(module
  (import "cs16_mod" "storage_set" (func $set (param i32 i32 i32 i32) (result i32)))
  (import "cs16_mod" "client_exec" (func $cexec (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 0) "hud_key")
  (data (i32.const 16) "hud_val")
  (data (i32.const 32) "echo from_hud")
  (data (i32.const 64) "inp_key")
  (data (i32.const 80) "inp_val")
  (data (i32.const 96) "bind f9 say_hi")
  (func (export "cs_mod_init") (result i32) (i32.const 0))
  (func (export "cs_mod_client_hud") (param i32 i32 i32 i32)
    (drop (call $set (i32.const 0) (i32.const 7) (i32.const 16) (i32.const 7)))
    (drop (call $cexec (i32.const 32) (i32.const 13)))
  )
  (func (export "cs_mod_client_input") (param i32 i32) (result i32)
    (drop (call $set (i32.const 64) (i32.const 7) (i32.const 80) (i32.const 7)))
    (drop (call $cexec (i32.const 96) (i32.const 14)))
    (i32.const 1)
  )
)
"#;
    let wasm = compile_wat_to_wasm(wat).expect("compile client wat");
    let manifest = ModManifest {
        id: "hud_exec_mod".to_string(),
        name: "hud_exec_mod".to_string(),
        version: "1.0.0".to_string(),
        api_version: cs_mod_api::ABI_VERSION,
        side: cs_mod_api::ModSide::Client,
        entry_server: None,
        entry_client: Some("client.wasm".to_string()),
        dependencies: Vec::new(),
        permissions: Permissions::from_bits_truncate(
            (Permission::Hud as u32)
                | (Permission::Input as u32)
                | (Permission::Storage as u32)
                | (Permission::Commands as u32),
        ),
        http_hosts: Vec::new(),
        assets: Vec::new(),
        custom_usermsgs: Vec::new(),
        fuel_per_frame: DEFAULT_FUEL_PER_FRAME,
        max_memory_bytes: DEFAULT_MEMORY_BYTES,
    };

    let mut host = ClientModHost::new();
    host.load_client_mod(manifest, &wasm)
        .expect("load client mod");
    assert_eq!(host.status("hud_exec_mod"), Some(&ClientModStatus::Active));

    let _ = host.render_hud(16, 100, 100, 800);
    assert_eq!(host.storage_get("hud_exec_mod", "hud_key"), Some("hud_val"));
    assert_eq!(host.take_execs(), vec!["echo from_hud".to_string()]);

    assert_eq!(host.on_input(0x20, true), cs_mod_api::HookAction::Handled);
    assert_eq!(host.storage_get("hud_exec_mod", "inp_key"), Some("inp_val"));
    assert_eq!(host.take_execs(), vec!["bind f9 say_hi".to_string()]);
}

#[test]
fn gap_210_cpp_sdk_export_plugin_macro_declares_all_abi_v2_entrypoints() {
    let hpp = std::fs::read_to_string(repo_root().join("sdk/cpp/cs16_mod.hpp"))
        .expect("read sdk/cpp/cs16_mod.hpp");
    let macro_start = hpp
        .find("#define CS16_EXPORT_PLUGIN()")
        .expect("CS16_EXPORT_PLUGIN macro");
    let macro_body = &hpp[macro_start..];
    for sym in [
        "cs_mod_init(",
        "cs_mod_hook(",
        "cs_mod_timer(",
        "cs_mod_menu(",
        "cs_mod_rpc(",
        "cs_mod_event(",
        "cs_mod_webhook(",
        "cs_mod_client_hud(",
        "cs_mod_client_usermsg(",
        "cs_mod_client_input(",
        "cs_mod_cleanup(",
    ] {
        assert!(
            macro_body.contains(sym),
            "CS16_EXPORT_PLUGIN() must export `{sym}`"
        );
    }
    let restmenu = std::fs::read_to_string(repo_root().join("mods/std/restmenu/main.cpp"))
        .expect("read restmenu/main.cpp");
    assert!(restmenu.contains("CS16_ON_MENU("));
    assert!(!restmenu.contains("extern \"C\" CS16_EXPORT int32_t cs_mod_menu"));
}

#[test]
fn gap_210_retakes_plants_armed_c4_at_bombsite() {
    let wasm = build_rust_showcase_wasm("mods/gamemodes/retakes", "retakes");
    let pkg = load_pkg_with_override_wasm("mods/gamemodes/retakes", wasm);

    let mut host = ServerModHost::new();
    host.load_package(pkg).expect("load compiled retakes");

    let map_ents = vec![
        cs_assets::bsp::Entity {
            properties: vec![
                ("classname".into(), "info_player_start".into()),
                ("origin".into(), "420 2180 64".into()),
            ],
        },
        cs_assets::bsp::Entity {
            properties: vec![
                ("classname".into(), "info_player_deathmatch".into()),
                ("origin".into(), "1040 2680 128".into()),
            ],
        },
        cs_assets::bsp::Entity {
            properties: vec![
                ("classname".into(), "info_bomb_target".into()),
                ("origin".into(), "1120 2460 128".into()),
            ],
        },
    ];

    let mut server = Server::new(
        ServerConfig {
            max_clients: 8,
            ..ServerConfig::default()
        },
        ServerMap::stub_with_entities("de_dust2", map_ents),
        ModdedGame::new(CsGame::new(), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    let mut hub = LoopbackHub::new();

    // Connect 1 T and 1 CT so CsGame starts a real retake round.
    let ep_t = hub.connect();
    let mut conn_t = Connection::new(
        ep_t,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("T_Planter", 76_561_197_960_265_731, &md5_hex(b"rt1")),
    );
    conn_t.connect();
    let ep_ct = hub.connect();
    let mut conn_ct = Connection::new(
        ep_ct,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("CT_Defuser", 76_561_197_960_265_732, &md5_hex(b"rt2")),
    );
    conn_ct.connect();

    let mut now = 0.0;
    for _ in 0..300 {
        now += 0.01;
        conn_t.pump(now);
        conn_ct.pump(now);
        server.frame(&mut hub, now);
        if conn_t.state() == &ConnState::InGame && conn_ct.state() == &ConnState::InGame {
            break;
        }
    }
    assert_eq!(conn_t.state(), &ConnState::InGame);
    assert_eq!(conn_ct.state(), &ConnState::InGame);

    // Join T (team 1, class 1) and CT (team 2, class 1).
    conn_t.send_stringcmd("jointeam 1");
    conn_ct.send_stringcmd("jointeam 2");
    for _ in 0..20 {
        now += 0.01;
        conn_t.pump(now);
        conn_ct.pump(now);
        server.frame(&mut hub, now);
    }
    conn_t.send_stringcmd("joinclass 1");
    conn_ct.send_stringcmd("joinclass 1");

    // Advance enough frames for Game Commencing + RoundStart (3s delay + restart).
    for _ in 0..450 {
        now += 0.01;
        conn_t.pump(now);
        conn_ct.pump(now);
        server.frame(&mut hub, now);
        if server.edicts().iter_live().any(|(_, e)| {
            e.private
                .as_deref()
                .and_then(|p| p.downcast_ref::<Box<dyn cs_game::GameEntity>>())
                .is_some_and(|ge| ge.is_planted_live_c4())
        }) {
            break;
        }
    }

    let planted_c4_origin = server.edicts().iter_live().find_map(|(_, e)| {
        let is_live = e
            .private
            .as_deref()
            .and_then(|p| p.downcast_ref::<Box<dyn cs_game::GameEntity>>())
            .is_some_and(|ge| ge.is_planted_live_c4());
        is_live.then_some(e.vars.origin)
    });
    assert!(
        planted_c4_origin.is_some(),
        "retakes MUST plant a live armed C4 entity at the bombsite on RoundStart"
    );
    assert_eq!(
        server.game_mut().host.list_mods()[0].status,
        ModStatus::Active
    );
}

#[test]
fn gap_210_zombie_plague_golden_ak_lasermine_tripwire_frost_detonation_and_class_hp() {
    let wasm = build_rust_showcase_wasm("mods/gamemodes/zombie_plague", "zombie_plague");
    let pkg = load_pkg_with_override_wasm("mods/gamemodes/zombie_plague", wasm);
    let rt = WasmiRuntime::new();
    let mut inst = rt
        .instantiate(
            "zombie_plague",
            pkg.server_wasm.as_deref().unwrap(),
            pkg.manifest.permissions,
            DEFAULT_MEMORY_BYTES,
        )
        .expect("instantiate zombie_plague");

    let mut snap = EngineSnapshot {
        map_name: "zm_dust2".to_string(),
        max_clients: 4,
        time_secs: 1.0,
        ..Default::default()
    };
    snap.clients.push(ClientSnap {
        slot: 0,
        name: "Human".into(),
        active: true,
        alive: true,
        health: 100.0,
        max_health: 100.0,
        team: 2,
        aim_origin: [192.0, 0.0, 64.0],
        ..Default::default()
    });
    snap.clients.push(ClientSnap {
        slot: 1,
        name: "Zombie".into(),
        active: true,
        alive: true,
        health: 2200.0,
        max_health: 2200.0,
        team: 1,
        ..Default::default()
    });
    snap.entities.insert(
        1,
        EntitySnap {
            index: 1,
            classname: "player".into(),
            origin: [0.0, 0.0, 64.0],
            velocity: [0.0; 3],
            health: 100.0,
            flags: 0,
        },
    );
    snap.entities.insert(
        2,
        EntitySnap {
            index: 2,
            classname: "player".into(),
            origin: [350.0, 0.0, 64.0],
            velocity: [0.0; 3],
            health: 2200.0,
            flags: 0,
        },
    );
    // Thrown frost grenade entity #42 traveling near the zombie at x=340.
    snap.entities.insert(
        42,
        EntitySnap {
            index: 42,
            classname: "grenade".into(),
            origin: [340.0, 0.0, 64.0],
            velocity: [0.0; 3],
            health: 0.0,
            flags: 0,
        },
    );

    let storage = BTreeMap::new();
    let init_out = inst
        .call_init(&cs_mod_host::runtime::ModExecContext {
            snapshot: &snap,
            event: &ActiveEvent::default(),
            storage: &storage,
            fuel_budget: DEFAULT_FUEL_PER_FRAME,
        })
        .unwrap();

    // 1. Golden AK-47 uses stock retail `models/v_ak47.mdl` (never missing `v_golden_ak47.mdl`)
    //    and precaches stock sounds.
    let gold_spec = init_out.ops.iter().find_map(|op| match op {
        EngineOp::RegisterCustomWeapon(spec) if spec.id_name == "golden_ak47" => Some(spec),
        _ => None,
    });
    let gold_spec = gold_spec.expect("golden_ak47 registered");
    assert_eq!(gold_spec.v_model.as_deref(), Some("models/v_ak47.mdl"));
    assert_eq!(gold_spec.p_model.as_deref(), Some("models/p_ak47.mdl"));
    assert!(init_out.ops.iter().any(
        |op| matches!(op, EngineOp::PrecacheSound { sample } if sample == "weapons/ak47-1.wav")
    ));

    // Infect slot 1 via zp_infect, then switch class to Tank -> max_health updates immediately to 4000!
    let infect_ev = ActiveEvent {
        i32_args: [1, 0, 0, 0, 0, 0],
        str_args: ["zp_infect".into(), String::new(), "zp_infect".into()],
        ..Default::default()
    };
    let _ = inst
        .call_hook(
            HookId::ClientCommand,
            HookPhase::Pre,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &infect_ev,
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    let tank_ev = ActiveEvent {
        str_args: ["tank".into(), String::new(), String::new()],
        ..Default::default()
    };
    let tank_out = inst
        .call_menu(
            2,
            1,
            1,
            2,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &tank_ev,
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(
        tank_out.ops.iter().any(|op| matches!(
            op,
            EngineOp::SetPlayerMaxHealth { slot: 1, max_health } if (*max_health - 4000.0).abs() < 0.1
        )),
        "picking Tank class while infected must update max_health immediately: {:?}",
        tank_out.ops
    );

    // 2. Buying Frost Grenade in shop equips flashbang without exploding immediately at buyer's feet.
    let buy_frost_ev = ActiveEvent {
        str_args: ["frost_nade".into(), String::new(), String::new()],
        ..Default::default()
    };
    let buy_frost_out = inst
        .call_menu(
            1,
            0,
            1,
            1,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &buy_frost_ev,
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(buy_frost_out.ops.iter().any(|op| matches!(
        op,
        EngineOp::GiveItem { slot: 0, item } if item == "weapon_flashbang"
    )));
    assert!(
        !buy_frost_out
            .ops
            .iter()
            .any(|op| matches!(op, EngineOp::EmitVfx(VfxOp::ShockwaveRing { .. }))),
        "buying frost_nade must not immediately explode on purchase"
    );

    // Throwing the flashbang (ent #42 at x=340 near zombie at x=350) arms fuse, then detonates at
    // grenade's impact origin and freezes the zombie + removes entity #42!
    let throw_ev = ActiveEvent {
        i32_args: [0, 25, 42, 0, 0, 0],
        ..Default::default()
    };
    let throw_out = inst
        .call_hook(
            HookId::GrenadeThrow,
            HookPhase::Post,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &throw_ev,
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(
        throw_out.timers.iter().any(|t| t.cb_id == 34),
        "frost throw must schedule TIMER_FROST_TICK"
    );
    snap.time_secs = 2.6;
    let frost_det = inst
        .call_timer(
            34,
            0,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &ActiveEvent::default(),
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(frost_det.ops.iter().any(|op| matches!(
        op,
        EngineOp::EmitVfx(VfxOp::ShockwaveRing { origin, .. }) if (origin[0] - 340.0).abs() < 1.0
    )));
    assert!(frost_det.ops.iter().any(|op| matches!(
        op,
        EngineOp::SetPlayerMaxspeed { slot: 1, maxspeed } if *maxspeed <= 1.5
    )));
    assert!(
        frost_det
            .ops
            .iter()
            .any(|op| matches!(op, EngineOp::RemoveEntity { index: 42 }))
    );

    // 3. LaserMine tripwire: human places mine from (0,0,64) to (192,0,64); zombie walks onto
    //    (100,0,64) and trips it -> explosion VFX + 600 damage!
    let lm_ev = ActiveEvent {
        i32_args: [0, 0, 0, 0, 0, 0],
        str_args: ["/lm".into(), String::new(), String::new()],
        ..Default::default()
    };
    let lm_out = inst
        .call_hook(
            HookId::PlayerSay,
            HookPhase::Pre,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &lm_ev,
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(lm_out.timers.iter().any(|t| t.cb_id == 33));

    snap.entities.get_mut(&2).unwrap().origin = [100.0, 0.0, 64.0];
    snap.time_secs = 2.7;
    let trip_out = inst
        .call_timer(
            33,
            0,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &ActiveEvent::default(),
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(
        trip_out
            .ops
            .iter()
            .any(|op| matches!(op, EngineOp::EmitVfx(VfxOp::Explosion { .. })))
    );
    assert!(trip_out.ops.iter().any(|op| matches!(
        op,
        EngineOp::DamagePlayer {
            victim: 1,
            attacker: Some(0),
            damage,
            ..
        } if *damage >= 500.0
    )));
}

#[test]
fn gap_210_csdm_identity_keyed_prefs_and_weaponbox_cleanup() {
    let wasm = build_rust_showcase_wasm("mods/gamemodes/csdm", "csdm");
    let pkg = load_pkg_with_override_wasm("mods/gamemodes/csdm", wasm);
    let rt = WasmiRuntime::new();
    let mut inst = rt
        .instantiate(
            "csdm",
            pkg.server_wasm.as_deref().unwrap(),
            pkg.manifest.permissions,
            DEFAULT_MEMORY_BYTES,
        )
        .expect("instantiate csdm");

    let mut snap = EngineSnapshot {
        map_name: "de_dust2".to_string(),
        max_clients: 4,
        time_secs: 1.0,
        ..Default::default()
    };
    snap.clients.push(ClientSnap {
        slot: 0,
        name: "Alice".into(),
        steamid: "STEAM_0:1:1111".into(),
        active: true,
        alive: true,
        team: 1,
        ..Default::default()
    });
    // Dropped floor weaponbox at entity index 40.
    snap.entities.insert(
        40,
        EntitySnap {
            index: 40,
            classname: "weaponbox".into(),
            origin: [10.0, 20.0, 30.0],
            velocity: [0.0; 3],
            health: 0.0,
            flags: 0,
        },
    );

    let mut storage = BTreeMap::new();
    let init_out = inst
        .call_init(&cs_mod_host::runtime::ModExecContext {
            snapshot: &snap,
            event: &ActiveEvent::default(),
            storage: &storage,
            fuel_budget: DEFAULT_FUEL_PER_FRAME,
        })
        .unwrap();
    assert!(init_out.timers.iter().any(|t| t.cb_id == 13 && t.repeat));

    // Alice toggles remember ON and chooses weapon_awp -> stored under her SteamID, NOT `gun_0`!
    for info in ["__toggle_remember__", "weapon_awp"] {
        let ev = ActiveEvent {
            str_args: [info.into(), String::new(), String::new()],
            ..Default::default()
        };
        let out = inst
            .call_menu(
                1,
                0,
                1,
                0,
                &cs_mod_host::runtime::ModExecContext {
                    snapshot: &snap,
                    event: &ev,
                    storage: &storage,
                    fuel_budget: DEFAULT_FUEL_PER_FRAME,
                },
            )
            .unwrap();
        for (k, v) in out.storage_writes {
            if let Some(val) = v {
                storage.insert(k, val);
            } else {
                storage.remove(&k);
            }
        }
    }
    assert!(
        storage.keys().any(|k| k.contains("STEAM_0_1_1111")),
        "expected identity-keyed CSDM pref in {storage:?}"
    );
    assert!(!storage.contains_key("gun_0"));

    // Alice disconnects, Bob joins the SAME slot 0 -> Bob must NOT receive Alice's AWP!
    let _ = inst
        .call_hook(
            HookId::ClientDisconnect,
            HookPhase::Post,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &ActiveEvent {
                    i32_args: [0, 0, 0, 0, 0, 0],
                    ..Default::default()
                },
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();

    snap.clients[0].name = "Bob".into();
    snap.clients[0].steamid = "STEAM_0:1:2222".into();
    let bob_spawn = inst
        .call_hook(
            HookId::PlayerSpawn,
            HookPhase::Post,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &ActiveEvent {
                    i32_args: [0, 0, 0, 0, 0, 0],
                    ..Default::default()
                },
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(
        !bob_spawn
            .ops
            .iter()
            .any(|op| matches!(op, EngineOp::GiveItem { item, .. } if item == "weapon_awp")),
        "new player Bob on slot 0 must NOT inherit Alice's remembered AWP"
    );
    // Floor weaponbox #40 cleaned up!
    assert!(
        bob_spawn
            .ops
            .iter()
            .any(|op| matches!(op, EngineOp::RemoveEntity { index: 40 })),
        "dropped weaponbox entity must be cleaned up"
    );

    // Alice reconnects on DIFFERENT slot 1 -> Alice gets her remembered AWP automatically!
    snap.clients.push(ClientSnap {
        slot: 1,
        name: "Alice".into(),
        steamid: "STEAM_0:1:1111".into(),
        active: true,
        alive: true,
        team: 2,
        ..Default::default()
    });
    let alice_spawn = inst
        .call_hook(
            HookId::PlayerSpawn,
            HookPhase::Post,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &ActiveEvent {
                    i32_args: [1, 0, 0, 0, 0, 0],
                    ..Default::default()
                },
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(
        alice_spawn.ops.iter().any(|op| matches!(
            op,
            EngineOp::GiveItem { slot: 1, item } if item == "weapon_awp"
        )),
        "Alice reconnecting on slot 1 must restore her SteamID-keyed AWP preference"
    );
}

#[test]
fn gap_210_std_admin_ban_menu_issues_banid_and_kick() {
    let wasm = build_rust_showcase_wasm("mods/std/admin", "std_admin");
    let pkg = load_pkg_with_override_wasm("mods/std/admin", wasm);
    let rt = WasmiRuntime::new();
    let mut inst = rt
        .instantiate(
            "std_admin",
            pkg.server_wasm.as_deref().unwrap(),
            pkg.manifest.permissions,
            DEFAULT_MEMORY_BYTES,
        )
        .expect("instantiate std_admin");

    let services = cs_mod_api::services::SharedPlatformServices::new();
    services
        .lock()
        .admins
        .set_slot_flags(0, cs_mod_api::AdminFlags::parse_str("abcdefghijtu"));
    inst.configure_v2(services, Vec::new(), None);

    let mut snap = EngineSnapshot {
        map_name: "de_dust2".to_string(),
        max_clients: 4,
        ..Default::default()
    };
    snap.clients.push(ClientSnap {
        slot: 0,
        name: "Admin".into(),
        steamid: "STEAM_0:1:1".into(),
        admin_flags: cs_mod_api::AdminFlags::parse_str("abcdefghijtu").bits(),
        active: true,
        ..Default::default()
    });
    snap.clients.push(ClientSnap {
        slot: 1,
        name: "Cheater".into(),
        steamid: "STEAM_0:1:9999".into(),
        admin_flags: 0,
        active: true,
        ..Default::default()
    });
    let storage = BTreeMap::new();
    let _ = inst
        .call_init(&cs_mod_host::runtime::ModExecContext {
            snapshot: &snap,
            event: &ActiveEvent::default(),
            storage: &storage,
            fuel_budget: DEFAULT_FUEL_PER_FRAME,
        })
        .unwrap();

    // Selecting slot 1 in `CB_BAN_MENU` (cb_id = 3) MUST issue `banid 0 STEAM_0:1:9999 kick`!
    let ban_ev = ActiveEvent {
        str_args: ["1".into(), String::new(), String::new()],
        ..Default::default()
    };
    let ban_out = inst
        .call_menu(
            3,
            0,
            1,
            1,
            &cs_mod_host::runtime::ModExecContext {
                snapshot: &snap,
                event: &ban_ev,
                storage: &storage,
                fuel_budget: DEFAULT_FUEL_PER_FRAME,
            },
        )
        .unwrap();
    assert!(
        ban_out.ops.iter().any(|op| matches!(
            op,
            EngineOp::ServerExec { line } if line == "banid 0 STEAM_0:1:9999 kick"
        )),
        "CB_BAN_MENU must issue `banid 0 <steamid> kick`, got {:?}",
        ban_out.ops
    );
}

#[test]
fn gap_210_std_mapmanager_inits_current_map_from_engine_and_thetime_uses_wall_clock() {
    let wasm = build_go_showcase_wasm("mods/std/mapmanager");
    let pkg = load_pkg_with_override_wasm("mods/std/mapmanager", wasm);

    let mut host = ServerModHost::new();
    host.load_package(pkg).expect("load compiled Go mapmanager");

    let map_ents = vec![
        cs_assets::bsp::Entity {
            properties: vec![
                ("classname".into(), "info_player_start".into()),
                ("origin".into(), "0 0 64".into()),
            ],
        },
        cs_assets::bsp::Entity {
            properties: vec![
                ("classname".into(), "info_player_deathmatch".into()),
                ("origin".into(), "128 0 64".into()),
            ],
        },
    ];

    // Start server on `de_inferno` (NOT `de_dust2`!) using CsGame so PlayerSay hooks fire.
    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub_with_entities("de_inferno", map_ents),
        ModdedGame::new(CsGame::new(), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );

    let mut hub = LoopbackHub::new();
    let ep = hub.connect();
    let mut conn = Connection::new(
        ep,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("player", 76_561_197_960_265_730, &md5_hex(b"mm210")),
    );
    conn.connect();
    let mut now = 0.0;
    for _ in 0..250 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
        if conn.state() == &ConnState::InGame {
            break;
        }
    }
    assert_eq!(conn.state(), &ConnState::InGame);

    // Join a team so CsGame routes chat normally.
    conn.send_stringcmd("jointeam 1");
    for _ in 0..15 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
    }
    conn.send_stringcmd("joinclass 1");
    for _ in 0..15 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
    }

    // 1. `/maps` nomination menu must exclude the live map `de_inferno` and include `de_dust2`!
    conn.send_stringcmd("say \"/maps\"");
    for _ in 0..15 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
    }
    let menu = conn.fx().hud.menu.as_ref().expect("/maps menu opened");
    assert!(
        !menu.text.contains("de_inferno"),
        "current map de_inferno must be excluded from /maps menu: {}",
        menu.text
    );
    assert!(
        menu.text.contains("de_dust2"),
        "de_dust2 must appear in /maps menu when server is on de_inferno: {}",
        menu.text
    );

    // Wait past CsGame's 0.75s chat flood interval before sending `thetime`.
    for _ in 0..100 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
    }

    // 2. `thetime` must report real wall-clock UTC timestamp (e.g. `20xx-... UTC`), not uptime `00:00`.
    conn.send_stringcmd("say \"thetime\"");
    for _ in 0..25 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
    }
    assert!(
        conn.fx()
            .hud
            .chat
            .iter()
            .any(|c| c.text.contains("UTC") && c.text.contains("20")),
        "thetime must report real UTC wall clock, got {:?}",
        conn.fx().hud.chat
    );

    // 3. Sanity check: tracked `mods/std/mapmanager/server.wasm` was NOT overwritten.
    assert!(Path::new(&repo_root().join("mods/std/mapmanager/server.wasm")).is_file());
}
