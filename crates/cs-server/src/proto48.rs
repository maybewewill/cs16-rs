//! The Protocol 48 server engine running the game on a UDP socket, for the original
//! Counter-Strike 1.6 client and for `cs-client`. The game is `cs_game::CsGame`; `--walk-game` runs the
//! older `cs_sim::walk_game::WalkGame` instead (players only walk: no weapons, rounds or HUD).

use std::any::Any;
use std::collections::HashMap;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

use cs_assets::demo_pack::{DEMO_MAP_NAME, build_instant_demo_pack};
use cs_engine::collision::Hull;
use cs_engine::{
    ConsoleOutcome, EdictId, GameDll, GameStatEvent, Server, ServerConfig, ServerMap,
    WorldCollision,
};
use cs_game::CsGame;
#[cfg(test)]
use cs_local::new_server;
use cs_local::{load_server_map, new_server_with_cvars};
use cs_platform::{Clock, NativeClock};
use cs_proto48::messages::{SvcMessage, SvcParseContext, parse_svc_stream_partial};
use cs_proto48::usermsg::CsUserMsg;
use cs_relay::{RelayHandle, RelayPolicy, TargetAllowlist};
use cs_sim::pmove::MoveParams;
use cs_sim::walk_game::WalkGame;
use cs_transport::ws_proto::HttpRequest;
use cs_transport::{
    HttpHook, MultiTransport, PacketTransport, PeerAddr, PeerKind, TransportError, UdpTransport,
    UpgradeHook, WsServerConfig, WsServerTransport, WtServerConfig, WtServerTransport,
};
use cs_vfs::{Vfs, VfsConfig};
use tracing::info;

use crate::admin_http::{
    AdminBackend, AdminHttpRequest, AdminHttpResponse, AdminRouter, InviteConfig,
    MAX_API_BODY_BYTES, ModStudioSandbox, PlayerSnapshot, ServerStatusSnapshot, encode_mods_json,
    handle_lobby_request, is_lobby_path, max_body_bytes_for_path, read_http_body,
};
use crate::console_io;
use crate::replays::{
    DEFAULT_MAX_REPLAY_ROUNDS, MapOverviewBundle, MatchStatsTracker, RoundReplayStore, RoundWinner,
    TeamSide, TimelineBombState, TimelineGrenadeKind, TimelinePlayerSample, escape_json_str,
    load_map_overview_from_vfs, valid_map_overview_name,
};
use cs_master::lobbies::LobbyRegistry;

/// The port a Half-Life server listens on by default.
const DEFAULT_PORT: u16 = 27015;

struct Options {
    gamedir: Option<PathBuf>,
    game: Option<String>,
    demo: bool,
    map: String,
    map_explicit: bool,
    ip: IpAddr,
    port: u16,
    max_players: u8,
    hostname: String,
    bots: Option<u8>,
    /// Run `WalkGame` instead of `CsGame`.
    walk_game: bool,
    web_port: Option<u16>,
    web_dir: Option<PathBuf>,
    webtransport_port: Option<u16>,
    wt_cert: Option<PathBuf>,
    wt_key: Option<PathBuf>,
    admin: bool,
    replay_rounds: usize,
    embed_web: bool,
    relay_allow: Vec<SocketAddr>,
    relay_allow_rcon: bool,
    mods_dir: Option<PathBuf>,
    amxx_dir: Option<PathBuf>,
    plugins_toml: Option<PathBuf>,
    import_amxx: Option<PathBuf>,
    out_dir: Option<PathBuf>,
    masters: Vec<SocketAddr>,
    sys_ticrate: Option<f64>,
    initial_cvars: Vec<(String, String)>,
    insecure: bool,
    nomaster: bool,
    pingboost: Option<u8>,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let mut opts = Options {
        gamedir: None,
        game: None,
        demo: false,
        map: "de_dust2".to_string(),
        map_explicit: false,
        ip: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        port: DEFAULT_PORT,
        max_players: 16,
        hostname: ServerConfig::default().hostname,
        bots: None,
        walk_game: false,
        web_port: None,
        web_dir: None,
        webtransport_port: None,
        wt_cert: None,
        wt_key: None,
        admin: false,
        replay_rounds: DEFAULT_MAX_REPLAY_ROUNDS,
        embed_web: false,
        relay_allow: Vec::new(),
        relay_allow_rcon: false,
        mods_dir: None,
        amxx_dir: None,
        plugins_toml: None,
        import_amxx: None,
        out_dir: None,
        masters: Vec::new(),
        sys_ticrate: None,
        initial_cvars: Vec::new(),
        insecure: false,
        nomaster: false,
        pingboost: None,
    };
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or(format!("{arg} needs a value"));
        match arg.as_str() {
            "--proto48" | "-console" => {}
            "--demo" => opts.demo = true,
            "--walk-game" => opts.walk_game = true,
            "--admin" => opts.admin = true,
            "--embed-web" => opts.embed_web = true,
            "--relay-allow-rcon" => opts.relay_allow_rcon = true,
            "--relay-no-rcon" => opts.relay_allow_rcon = false,
            "-insecure" => opts.insecure = true,
            "-nomaster" => opts.nomaster = true,
            "--replay-rounds" => {
                let v = value()?;
                opts.replay_rounds = v
                    .parse()
                    .map_err(|_| format!("{arg}: not a non-negative integer: {v}"))?;
            }
            "--gamedir" | "-g" => opts.gamedir = Some(PathBuf::from(value()?)),
            "-game" => {
                let v = value()?.trim();
                let valid = !v.is_empty()
                    && v.len() <= 64
                    && v.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
                if !valid {
                    return Err(format!("{arg}: invalid mod directory name `{v}`"));
                }
                opts.game = Some(v.to_string());
            }
            "--map" | "-m" | "+map" => {
                opts.map = value()?.clone();
                opts.map_explicit = true;
            }
            "-ip" | "+ip" | "--ip" => {
                let v = value()?;
                opts.ip = v
                    .parse()
                    .map_err(|_| format!("{arg}: not an IP address: {v}"))?;
            }
            "--port" | "-p" | "-port" | "+port" => {
                let v = value()?;
                opts.port = v.parse().map_err(|_| format!("{arg}: not a port: {v}"))?;
            }
            "--maxplayers" | "-maxplayers" | "+maxplayers" => {
                let v = value()?;
                opts.max_players = v
                    .parse()
                    .ok()
                    .filter(|n| (1..=32).contains(n))
                    .ok_or(format!("{arg}: not a number from 1 to 32: {v}"))?;
            }
            "--hostname" | "+hostname" => {
                let v = value()?.clone();
                opts.hostname = v.clone();
                opts.initial_cvars.push(("hostname".to_string(), v));
            }
            "-pingboost" => {
                let v = value()?;
                let level: u8 = v
                    .parse()
                    .ok()
                    .filter(|n: &u8| *n <= 3)
                    .ok_or_else(|| format!("{arg}: not a level from 0 to 3: {v}"))?;
                opts.pingboost = Some(level);
            }
            "--bots" | "-b" => {
                let v = value()?;
                let count = v
                    .parse()
                    .ok()
                    .filter(|n: &u8| *n <= 32)
                    .ok_or(format!("{arg}: not a number from 0 to 32: {v}"))?;
                opts.bots = Some(count);
            }
            "--web-port" => {
                let v = value()?;
                let p: u16 = v.parse().map_err(|_| format!("{arg}: not a port: {v}"))?;
                opts.web_port = Some(p);
            }
            "--web-dir" => opts.web_dir = Some(PathBuf::from(value()?)),
            "--webtransport-port" => {
                let v = value()?;
                let p: u16 = v.parse().map_err(|_| format!("{arg}: not a port: {v}"))?;
                opts.webtransport_port = Some(p);
            }
            "--wt-cert" => opts.wt_cert = Some(PathBuf::from(value()?)),
            "--wt-key" => opts.wt_key = Some(PathBuf::from(value()?)),
            "--mods-dir" => opts.mods_dir = Some(PathBuf::from(value()?)),
            "--amxx-dir" => opts.amxx_dir = Some(PathBuf::from(value()?)),
            "--plugins-toml" => opts.plugins_toml = Some(PathBuf::from(value()?)),
            "--import-amxx" => opts.import_amxx = Some(PathBuf::from(value()?)),
            "--out-dir" => opts.out_dir = Some(PathBuf::from(value()?)),
            "--master" => {
                let v = value()?;
                let addr: SocketAddr = v
                    .parse()
                    .map_err(|e| format!("{arg}: invalid <ip:port> `{v}`: {e}"))?;
                opts.masters.push(addr);
            }
            "--relay-allow" => {
                let v = value()?;
                let addr: SocketAddr = v
                    .parse()
                    .map_err(|e| format!("{arg}: invalid <ip:port> `{v}`: {e}"))?;
                opts.relay_allow.push(addr);
            }
            "-sys_ticrate" | "--sys-ticrate" | "+sys_ticrate" => {
                let v = value()?;
                let rate: f64 = v
                    .parse()
                    .ok()
                    .filter(|r: &f64| r.is_finite() && *r > 0.0)
                    .ok_or_else(|| format!("{arg}: not a positive number: {v}"))?;
                opts.sys_ticrate = Some(rate);
            }
            other if let Some(cvar) = other.strip_prefix('+') => {
                let valid = !cvar.is_empty()
                    && cvar.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
                if !valid {
                    return Err(format!("unknown argument `{other}`"));
                }
                let v = value()?.clone();
                opts.initial_cvars.push((cvar.to_string(), v));
            }
            other => return Err(format!("unknown argument `{other}`")),
        }
    }
    if opts.demo && !opts.map_explicit {
        opts.map = DEMO_MAP_NAME.to_string();
    }
    if !opts.relay_allow.is_empty() && opts.web_port.is_none() {
        return Err("--relay-allow requires --web-port".to_string());
    }
    if opts.wt_cert.is_some() != opts.wt_key.is_some() {
        return Err("--wt-cert and --wt-key must be provided together".to_string());
    }
    if (opts.wt_cert.is_some() || opts.wt_key.is_some()) && opts.webtransport_port.is_none() {
        return Err("--wt-cert/--wt-key require --webtransport-port".to_string());
    }
    if opts.amxx_dir.is_some() && opts.walk_game {
        return Err("--amxx-dir cannot be combined with --walk-game".to_string());
    }
    Ok(opts)
}

/// Runs the server until the operator types `quit` or `exit` or presses Ctrl+C, then exits
/// with code 0 after telling every client why. A start-up error (bad arguments, map not found,
/// port taken) is printed and ends the process with exit code 1.
pub fn run(args: &[String]) -> ! {
    match start(args) {
        Ok(()) => std::process::exit(0),
        Err(msg) => {
            eprintln!("error: {msg}");
            std::process::exit(1);
        }
    }
}

/// Carries out `changelevel <name>`: loads the map with `load_map`, switches the server to it,
/// and resets `Phase13Runtime` match stats, map overview, and replay capture when present.
/// A failure is printed and the server keeps running on its current map.
fn apply_level_change<G: GameDll>(
    load_map: &mut dyn FnMut(&str) -> Result<ServerMap, String>,
    server: &mut Server<G>,
    runtime: Option<&mut Phase13Runtime>,
    now: f64,
    name: &str,
) -> Result<(), String> {
    match load_map(name) {
        Ok(map) => {
            let next_coll = map.collision_arc();
            println!("changing level to {name}");
            server.change_map(map);
            if let Some(rt) = runtime {
                rt.stats.reset_match(name);
                rt.refresh_map_overview(next_coll, name);
                rt.begin_round_recording(server, now);
            }
            Ok(())
        }
        Err(msg) => {
            println!("changelevel failed: {msg}");
            Err(msg)
        }
    }
}

/// Runs the console lines that arrived since the last frame and checks Ctrl+C. Returns `true`
/// once the server was shut down (the caller then exits: `shutdown` already sent the
/// farewells). Closed or silent input is not a request to stop.
///
/// At most one map change happens per call: after a `changelevel` the remaining lines wait for
/// the next frame, so a map change is never followed by more commands in the same frame and
/// Ctrl+C pressed during a slow map load is honoured right after it. Lines after `quit` are
/// not run.
fn run_console<G: GameDll>(
    server: &mut Server<G>,
    net: &mut dyn PacketTransport,
    load_map: &mut dyn FnMut(&str) -> Result<ServerMap, String>,
    commands: &Receiver<String>,
    interrupted: &AtomicBool,
    runtime: Option<&mut Phase13Runtime>,
    now: f64,
) -> bool {
    let mut quit = interrupted.load(Ordering::SeqCst);
    while !quit {
        let Ok(line) = commands.try_recv() else {
            break;
        };
        match server.console_command(&line) {
            ConsoleOutcome::Output(text) => {
                if !text.is_empty() {
                    print!("{text}");
                }
            }
            ConsoleOutcome::ChangeLevel(name) => {
                let _ = apply_level_change(load_map, server, runtime, now, &name);
                quit = interrupted.load(Ordering::SeqCst);
                break;
            }
            ConsoleOutcome::Quit => quit = true,
        }
    }
    if quit {
        info!("shutting down");
        server.shutdown(net, "Server shutting down");
    }
    quit
}

fn discover_plugins_toml(explicit: Option<&Path>, vfs: &Vfs) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    let cstrike = vfs
        .root()
        .join("cstrike")
        .join("configs")
        .join("plugins.toml");
    if cstrike.is_file() {
        return Some(cstrike);
    }
    let cwd = Path::new("configs").join("plugins.toml");
    cwd.is_file().then_some(cwd)
}

#[cfg(test)]
fn load_mods_into_vfs(
    mods_dir: &Path,
    vfs: &mut Vfs,
) -> Result<cs_mod_host::ServerModHost, String> {
    build_unified_mod_host(Some(mods_dir), None, None, vfs)?
        .ok_or_else(|| "expected unified mod host".to_string())
}

fn build_unified_mod_host(
    mods_dir: Option<&Path>,
    amxx_dir: Option<&Path>,
    plugins_toml: Option<&Path>,
    vfs: &mut Vfs,
) -> Result<Option<cs_mod_host::ServerModHost>, String> {
    if mods_dir.is_none() && amxx_dir.is_none() && plugins_toml.is_none() {
        return Ok(None);
    }
    let mut host = cs_mod_host::ServerModHost::new();
    cs_mod_py::attach_python_runtime(&mut host);
    host.set_fault_dump_dir("logs/mod_faults");
    let _ = host.load_fault_dumps_from_dir(Path::new("logs/mod_faults"));
    let _ = host.load_configs_dir(vfs.root().join("cstrike"));
    let _ = host.load_configs_dir(".");

    if let Some(toml_path) = plugins_toml {
        let (w_cnt, a_cnt) = host.load_plugins_toml(toml_path)?;
        for (mod_id, entries) in host.loaded_mod_assets() {
            vfs.mount_mod_assets(&mod_id, entries)
                .map_err(|e| format!("failed to mount assets for mod `{mod_id}`: {e}"))?;
        }
        info!(
            path = %toml_path.display(),
            wasm_mods = w_cnt,
            amxx_plugins = a_cnt,
            "loaded unified plugins.toml"
        );
    }

    if let Some(dir) = mods_dir {
        let packages = cs_mod_host::discover_packages(dir)
            .map_err(|e| format!("failed to scan mods dir `{}`: {e}", dir.display()))?;
        host.set_mods_dir(dir);
        let mut loaded = 0usize;
        let mut loaded_ids = std::collections::BTreeSet::new();
        for pkg in packages {
            if !pkg.assets.is_empty() {
                let entries: Vec<(String, Vec<u8>)> = pkg
                    .assets
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                vfs.mount_mod_assets(&pkg.manifest.id, entries)
                    .map_err(|e| {
                        format!("failed to mount assets for mod `{}`: {e}", pkg.manifest.id)
                    })?;
            }
            let id = pkg.manifest.id.clone();
            host.load_package(pkg)
                .map_err(|e| format!("failed to load mod `{id}`: {e}"))?;
            loaded_ids.insert(id);
            loaded += 1;
        }
        for py_mod in cs_mod_py::discover_python_mods(dir)? {
            if !loaded_ids.contains(&py_mod.mod_id) {
                host.load_python_file(&py_mod.script_path)?;
                loaded += 1;
            }
        }
        info!(dir = %dir.display(), count = loaded, "loaded server mods");
    }

    if let Some(dir) = amxx_dir {
        let count = host.load_amxx_dir(dir)?;
        info!(dir = %dir.display(), count, "loaded AMXX plugins into unified mod host");
    }

    Ok(Some(host))
}

fn start(args: &[String]) -> Result<(), String> {
    let opts = parse(args)?;
    if let Some(ref src) = opts.import_amxx {
        let out_dir = opts.out_dir.clone().unwrap_or_else(|| PathBuf::from("."));
        let report = cs_mod_host::amxx_import::import_amxx_dir(src, &out_dir)
            .map_err(|e| format!("AMXX migration failed: {e}"))?;
        print!("{}", report.summary());
        return Ok(());
    }
    let mut vfs = if opts.demo {
        let t0 = std::time::Instant::now();
        let pack = build_instant_demo_pack();
        let mut v = match Vfs::discover(opts.gamedir.as_deref(), VfsConfig::default()) {
            Ok(mut real) => {
                let added = pack.mount_as_fallback(&mut real);
                info!(
                    added,
                    elapsed_ms = t0.elapsed().as_secs_f32() * 1000.0,
                    "Mounted clean-room Instant Demo pack as lowest-priority fallback below Steam assets"
                );
                real
            }
            Err(_) => {
                info!(
                    files = pack.file_count(),
                    bytes = pack.total_bytes(),
                    elapsed_ms = t0.elapsed().as_secs_f32() * 1000.0,
                    "Mounted clean-room Instant Demo pack (zero Steam files required)"
                );
                pack.to_vfs()
            }
        };
        let _ = &mut v;
        v
    } else {
        Vfs::discover(opts.gamedir.as_deref(), VfsConfig::default())
            .map_err(|e| format!("cannot find the Half-Life / CS 1.6 directory: {e}"))?
    };
    if let Some(ref game_dir) = opts.game
        && !game_dir.eq_ignore_ascii_case(vfs.game_dir())
    {
        vfs.set_game_dir(game_dir)
            .map_err(|e| format!("cannot select -game `{game_dir}`: {e}"))?;
    }
    let map = load_server_map(&vfs, &opts.map)?;
    let plugins_toml = discover_plugins_toml(opts.plugins_toml.as_deref(), &vfs);
    let host = build_unified_mod_host(
        opts.mods_dir.as_deref(),
        opts.amxx_dir.as_deref(),
        plugins_toml.as_deref(),
        &mut vfs,
    )?;
    if opts.walk_game {
        let game = WalkGame::new(MoveParams::default());
        match host {
            Some(h) => serve(
                &opts,
                &vfs,
                map,
                cs_mod_host::ModdedGame::new(game, h),
                "WalkGame + Mods",
            ),
            None => serve(&opts, &vfs, map, game, "WalkGame (walking only)"),
        }
    } else {
        let mut game = CsGame::new();
        game.load_motd(&vfs);
        game.load_map_cycle(&vfs);
        game.enable_cvar_bot_quota();
        match host {
            Some(h) => {
                let label = match (h.list_mods().is_empty(), h.has_amxx()) {
                    (false, true) => "CsGame + Unified (Mods + AMXX)",
                    (true, true) => "CsGame + Unified (AMXX)",
                    _ => "CsGame + Unified (Mods)",
                };
                serve(
                    &opts,
                    &vfs,
                    map,
                    cs_mod_host::ModdedGame::new(game, h),
                    label,
                )
            }
            None => serve(&opts, &vfs, map, game, "CsGame"),
        }
    }
}

enum ServerTransport {
    Udp(UdpTransport),
    Multi(MultiTransport),
}

impl PacketTransport for ServerTransport {
    fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
        match self {
            Self::Udp(t) => t.recv(),
            Self::Multi(m) => m.recv(),
        }
    }

    fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), TransportError> {
        match self {
            Self::Udp(t) => t.send(to, data),
            Self::Multi(m) => m.send(to, data),
        }
    }

    fn peer_ip(&self, addr: &PeerAddr) -> Option<std::net::IpAddr> {
        match self {
            Self::Udp(t) => t.peer_ip(addr),
            Self::Multi(m) => m.peer_ip(addr),
        }
    }
}

fn default_web_dir() -> Option<PathBuf> {
    let dist = Path::new("web/dist");
    if dist.is_dir() {
        return Some(dist.to_path_buf());
    }
    let plain = Path::new("web");
    plain.is_dir().then(|| plain.to_path_buf())
}

const EMBEDDED_INDEX_HTML: &[u8] = include_bytes!("../../../web/index.html");
const EMBEDDED_APP_JS: &[u8] = include_bytes!("../../../web/app.js");
const EMBEDDED_VFS_LOADER_JS: &[u8] = include_bytes!("../../../web/vfs_loader.js");
const EMBEDDED_TRANSPORT_JS: &[u8] = include_bytes!("../../../web/transport.js");
const EMBEDDED_INPUT_JS: &[u8] = include_bytes!("../../../web/input.js");
const EMBEDDED_AUDIO_JS: &[u8] = include_bytes!("../../../web/audio.js");
const EMBEDDED_SW_JS: &[u8] = include_bytes!("../../../web/sw.js");
const EMBEDDED_MANIFEST: &[u8] = include_bytes!("../../../web/manifest.webmanifest");
const EMBEDDED_ADMIN_HTML: &[u8] = include_bytes!("../../../web/admin.html");
const EMBEDDED_ADMIN_JS: &[u8] = include_bytes!("../../../web/admin.js");
const EMBEDDED_PLAYGROUND_HTML: &[u8] = include_bytes!("../../../web/playground/index.html");
const EMBEDDED_PLAYGROUND_JS: &[u8] = include_bytes!("../../../web/playground/playground.js");
const EMBEDDED_FAVICON_ICO: &[u8] = include_bytes!("../../../web/favicon.ico");
const EMBEDDED_ICON_512: &[u8] = include_bytes!("../../../web/icons/icon-512.png");
const EMBEDDED_ICON_192: &[u8] = include_bytes!("../../../web/icons/icon-192.png");
const EMBEDDED_APPLE_TOUCH_ICON: &[u8] = include_bytes!("../../../web/icons/apple-touch-icon.png");
const EMBEDDED_FAVICON_32: &[u8] = include_bytes!("../../../web/icons/favicon-32.png");

fn embedded_web_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    match path {
        "/" | "/index.html" => Some(("text/html; charset=utf-8", EMBEDDED_INDEX_HTML)),
        "/app.js" => Some(("text/javascript; charset=utf-8", EMBEDDED_APP_JS)),
        "/vfs_loader.js" => Some(("text/javascript; charset=utf-8", EMBEDDED_VFS_LOADER_JS)),
        "/transport.js" => Some(("text/javascript; charset=utf-8", EMBEDDED_TRANSPORT_JS)),
        "/input.js" => Some(("text/javascript; charset=utf-8", EMBEDDED_INPUT_JS)),
        "/audio.js" => Some(("text/javascript; charset=utf-8", EMBEDDED_AUDIO_JS)),
        "/sw.js" => Some(("text/javascript; charset=utf-8", EMBEDDED_SW_JS)),
        "/manifest.webmanifest" => Some((
            "application/manifest+json; charset=utf-8",
            EMBEDDED_MANIFEST,
        )),
        "/admin" | "/admin.html" => Some(("text/html; charset=utf-8", EMBEDDED_ADMIN_HTML)),
        "/admin.js" => Some(("text/javascript; charset=utf-8", EMBEDDED_ADMIN_JS)),
        "/playground/" | "/playground/index.html" => {
            Some(("text/html; charset=utf-8", EMBEDDED_PLAYGROUND_HTML))
        }
        "/playground/playground.js" => {
            Some(("text/javascript; charset=utf-8", EMBEDDED_PLAYGROUND_JS))
        }
        "/favicon.ico" => Some(("image/x-icon", EMBEDDED_FAVICON_ICO)),
        "/icons/icon-512.png" => Some(("image/png", EMBEDDED_ICON_512)),
        "/icons/icon-192.png" => Some(("image/png", EMBEDDED_ICON_192)),
        "/icons/apple-touch-icon.png" => Some(("image/png", EMBEDDED_APPLE_TOUCH_ICON)),
        "/icons/favicon-32.png" => Some(("image/png", EMBEDDED_FAVICON_32)),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct TrackedPlayerMeta {
    name: String,
    team: TeamSide,
    frags: i32,
    deaths: i32,
    is_bot: bool,
}

fn weapon_id_from_p_model(path: &str) -> u8 {
    let norm = path.replace('\\', "/").to_ascii_lowercase();
    let file = norm.rsplit('/').next().unwrap_or(&norm);
    match file {
        "p_p228.mdl" => 1,
        "p_scout.mdl" => 3,
        "p_hegrenade.mdl" => 4,
        "p_xm1014.mdl" => 5,
        "p_c4.mdl" => 6,
        "p_mac10.mdl" => 7,
        "p_aug.mdl" => 8,
        "p_smokegrenade.mdl" => 9,
        "p_elite.mdl" => 10,
        "p_fiveseven.mdl" => 11,
        "p_ump45.mdl" => 12,
        "p_sg550.mdl" => 13,
        "p_galil.mdl" => 14,
        "p_famas.mdl" => 15,
        "p_usp.mdl" => 16,
        "p_glock18.mdl" => 17,
        "p_awp.mdl" => 18,
        "p_mp5.mdl" => 19,
        "p_m249.mdl" => 20,
        "p_m3.mdl" => 21,
        "p_m4a1.mdl" => 22,
        "p_tmp.mdl" => 23,
        "p_g3sg1.mdl" => 24,
        "p_flashbang.mdl" => 25,
        "p_deagle.mdl" => 26,
        "p_sg552.mdl" => 27,
        "p_ak47.mdl" => 28,
        "p_knife.mdl" => 29,
        "p_p90.mdl" => 30,
        "p_shield.mdl" => 99,
        _ => 0,
    }
}

const fn is_firearm_weapon_id(id: u8) -> bool {
    !matches!(id, 0 | 4 | 6 | 9 | 25 | 29 | 99)
}

fn grenade_kind_from_model(model: &str) -> Option<TimelineGrenadeKind> {
    let lower = model.to_ascii_lowercase();
    if lower.contains("hegrenade") {
        Some(TimelineGrenadeKind::He)
    } else if lower.contains("flashbang") {
        Some(TimelineGrenadeKind::Flash)
    } else if lower.contains("smokegrenade") {
        Some(TimelineGrenadeKind::Smoke)
    } else {
        None
    }
}

/// Public WebTransport discovery metadata served by `GET /api/server-info`.
#[derive(Debug, Clone)]
struct WebTransportInfo {
    port: u16,
    path: String,
    cert_sha256_base64: String,
    cert_sha256_hex: String,
    self_signed: bool,
}

fn extract_host_from_header(host_header: Option<&str>) -> &str {
    let Some(raw) = host_header.map(str::trim).filter(|h| !h.is_empty()) else {
        return "127.0.0.1";
    };
    if let Some(rest) = raw.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            return &raw[..=end + 1];
        }
        return "127.0.0.1";
    }
    raw.split(':')
        .next()
        .map(str::trim)
        .filter(|h| !h.is_empty())
        .unwrap_or("127.0.0.1")
}

/// Live server-side replay store + match stats + player scoreboard cache for `AdminBackend`.
struct Phase13Runtime {
    replays: RoundReplayStore,
    replays_enabled: bool,
    stats: MatchStatsTracker,
    players: HashMap<u8, TrackedPlayerMeta>,
    started_at: f64,
    round_started_at: f64,
    game_port: u16,
    web_port: Option<u16>,
    webtransport: Option<WebTransportInfo>,
    available_maps: Vec<String>,
    admin_html: Option<Vec<u8>>,
    vfs: Option<Vfs>,
    world_collision: Option<Arc<WorldCollision>>,
    current_map_name: String,
    current_map_overview: Option<MapOverviewBundle>,
    svc_ctx: SvcParseContext,
    p_model_weapons: HashMap<u16, u8>,
    active_grenades: HashMap<EdictId, (u32, TimelineGrenadeKind, [f32; 3], bool)>,
    next_grenade_key: u32,
    prev_animtime: [f32; 32],
    last_shot_at: [f64; 32],
    flashed_until: [f64; 32],
    flashed_alpha: [u8; 32],
    last_bomb_pos: [f32; 3],
    lobbies: LobbyRegistry,
}

impl Phase13Runtime {
    fn new(
        map_name: &str,
        replay_rounds: usize,
        started_at: f64,
        game_port: u16,
        web_port: Option<u16>,
        available_maps: Vec<String>,
        static_dir: Option<&Path>,
    ) -> Self {
        let admin_html = static_dir
            .and_then(|d| std::fs::read(d.join("admin.html")).ok())
            .or_else(|| Some(EMBEDDED_ADMIN_HTML.to_vec()));
        Self {
            replays: RoundReplayStore::new(replay_rounds.max(1)),
            replays_enabled: replay_rounds > 0,
            stats: MatchStatsTracker::new(map_name),
            players: HashMap::new(),
            started_at,
            round_started_at: started_at,
            game_port,
            web_port,
            webtransport: None,
            available_maps,
            admin_html,
            vfs: None,
            world_collision: None,
            current_map_name: map_name.to_string(),
            current_map_overview: None,
            svc_ctx: SvcParseContext::new(),
            p_model_weapons: HashMap::new(),
            active_grenades: HashMap::new(),
            next_grenade_key: 1,
            prev_animtime: [0.0; 32],
            last_shot_at: [-10.0; 32],
            flashed_until: [0.0; 32],
            flashed_alpha: [0; 32],
            last_bomb_pos: [0.0; 3],
            lobbies: LobbyRegistry::default(),
        }
    }

    fn set_webtransport(&mut self, info: Option<WebTransportInfo>) {
        self.webtransport = info;
    }

    fn set_map_context(
        &mut self,
        vfs: Vfs,
        collision: Option<Arc<WorldCollision>>,
        map_name: &str,
    ) {
        self.vfs = Some(vfs);
        self.refresh_map_overview(collision, map_name);
    }

    fn refresh_map_overview(&mut self, collision: Option<Arc<WorldCollision>>, map_name: &str) {
        self.world_collision = collision;
        self.current_map_name = map_name.to_string();
        let fallback_bounds = self
            .world_collision
            .as_deref()
            .and_then(|c| c.model_bounds(0))
            .map(|(mn, mx)| ([mn.x, mn.y, mn.z], [mx.x, mx.y, mx.z]))
            .or(Some(([-2048.0, -2048.0, -512.0], [2048.0, 2048.0, 512.0])));
        self.current_map_overview = self
            .vfs
            .as_ref()
            .and_then(|v| load_map_overview_from_vfs(v, map_name, fallback_bounds))
            .or_else(|| {
                let (mins, maxs) = fallback_bounds?;
                valid_map_overview_name(map_name).then(|| MapOverviewBundle {
                    map: map_name
                        .strip_suffix(".bsp")
                        .unwrap_or(map_name)
                        .to_string(),
                    has_overview: false,
                    zoom: 1.0,
                    origin: [0.0; 3],
                    rotated: false,
                    mins,
                    maxs,
                    png_bytes: None,
                })
            });
    }

    fn resolve_map_overview(&self, map_name: &str) -> Option<MapOverviewBundle> {
        let clean = map_name.strip_suffix(".bsp").unwrap_or(map_name);
        if !valid_map_overview_name(clean) {
            return None;
        }
        if clean.eq_ignore_ascii_case(&self.current_map_name)
            && let Some(ref cached) = self.current_map_overview
        {
            return Some(cached.clone());
        }
        self.vfs
            .as_ref()
            .and_then(|v| load_map_overview_from_vfs(v, clean, None))
    }

    fn begin_round_recording<G: GameDll>(&mut self, server: &mut Server<G>, now: f64) {
        self.round_started_at = now;
        if !self.replays_enabled {
            return;
        }
        server.enable_replay_capture(true);
        self.replays
            .begin_round(server.map_name(), server.map_crc(), now);
        self.svc_ctx = SvcParseContext::new();
        self.p_model_weapons.clear();
        self.active_grenades.clear();
        self.prev_animtime = [0.0; 32];
        self.last_shot_at = [-10.0; 32];
        self.flashed_until = [0.0; 32];
        self.flashed_alpha = [0; 32];
        self.last_bomb_pos = [0.0; 3];

        let signon = server.encode_replay_signon();
        let (msgs, _) = parse_svc_stream_partial(&signon, &mut self.svc_ctx);
        for msg in msgs {
            if let SvcMessage::ResourceList { resources, .. } = msg {
                for r in resources {
                    if r.res_type == 2 {
                        let wid = weapon_id_from_p_model(&r.filename);
                        if wid != 0 {
                            self.p_model_weapons.insert(r.index, wid);
                        }
                    }
                }
            }
        }
        self.replays.record_svc_packet(now, true, &signon);
        self.replays.mark_signon_complete(now);
    }

    fn sync_players_from_server<G: GameDll>(&mut self, server: &Server<G>) {
        let infos = server.client_infos();
        for info in &infos {
            let entry = self
                .players
                .entry(info.slot)
                .or_insert_with(|| TrackedPlayerMeta {
                    name: info.name.clone(),
                    team: TeamSide::Unassigned,
                    frags: 0,
                    deaths: 0,
                    is_bot: info.is_bot,
                });
            entry.name = info.name.clone();
            entry.is_bot = info.is_bot;
            let key = format!("slot:{}", info.slot);
            self.stats
                .register_player(&key, &entry.name, entry.team, entry.is_bot);
            let team_id = match entry.team {
                TeamSide::Terrorist => 1,
                TeamSide::CounterTerrorist => 2,
                TeamSide::Spectator => 3,
                TeamSide::Unassigned => 0,
            };
            self.replays
                .set_timeline_player(info.slot + 1, &entry.name, team_id, entry.is_bot);
        }
    }

    fn trace_shot_end(&self, from: [f32; 3], angles: glam::Vec3) -> [f32; 3] {
        let pitch = angles.x.to_radians();
        let yaw = angles.y.to_radians();
        let dir = glam::Vec3::new(
            yaw.cos() * pitch.cos(),
            yaw.sin() * pitch.cos(),
            -pitch.sin(),
        );
        let start = glam::Vec3::from_array(from);
        let end = start + dir * 2048.0;
        if let Some(ref coll) = self.world_collision {
            let tr = coll.trace_world(start, end, Hull::Point);
            [tr.end_pos.x, tr.end_pos.y, tr.end_pos.z]
        } else {
            [end.x, end.y, end.z]
        }
    }

    fn apply_flash_detonation<G: GameDll>(&mut self, server: &Server<G>, pos: [f32; 3], now: f64) {
        let max_clients = server.config().max_clients;
        let flash_pos = glam::Vec3::from_array(pos);
        for slot in 0..max_clients {
            let Some((_, edict)) = server.edicts().by_index(u16::from(slot) + 1) else {
                continue;
            };
            let v = &edict.vars;
            if v.deadflag != 0 || v.health <= 0.0 {
                continue;
            }
            let eye = v.origin + glam::Vec3::new(0.0, 0.0, 17.0);
            let to_flash = flash_pos - eye;
            let dist = to_flash.length();
            if dist > 1500.0 {
                continue;
            }
            if let Some(ref coll) = self.world_collision {
                let tr = coll.trace_world(flash_pos, eye, Hull::Point);
                if tr.fraction < 0.99 {
                    continue;
                }
            }
            let falloff: f32 = (1.0 - dist / 1500.0).clamp(0.15, 1.0);
            let yaw = v.v_angle.y.to_radians();
            let fwd = glam::Vec3::new(yaw.cos(), yaw.sin(), 0.0);
            let dir_xy = to_flash.with_z(0.0).normalize_or_zero();
            let facing: f32 = if fwd.dot(dir_xy) > 0.25 { 1.0 } else { 0.45 };
            let alpha = (255.0_f32 * falloff * facing).round().clamp(30.0, 255.0) as u8;
            let dur = 1.8 + 2.4 * f64::from(falloff * facing);
            let idx = usize::from(slot);
            if alpha >= self.flashed_alpha[idx] {
                self.flashed_alpha[idx] = alpha;
                self.flashed_until[idx] = now + dur;
            }
        }
    }

    fn step_from_server<G: GameDll>(&mut self, server: &mut Server<G>, now: f64) {
        self.lobbies.expire_stale(now);
        self.sync_players_from_server(server);
        let max_clients = server.config().max_clients;
        let mut deathmsgs_seen: Vec<(u8, u8)> = Vec::new();
        let mut bomb_planted_seen = false;

        if self.replays_enabled {
            let pkts = server.take_replay_svc_packets();
            for pkt in pkts {
                self.replays.record_svc_packet(now, false, &pkt);
                let (msgs, _) = parse_svc_stream_partial(&pkt, &mut self.svc_ctx);
                for msg in msgs {
                    match msg {
                        SvcMessage::UserMsg { decoded, .. } => match decoded {
                            CsUserMsg::TeamInfo {
                                player_id,
                                team_name,
                            } if player_id > 0 => {
                                let slot0 = player_id - 1;
                                let team = match team_name.as_str() {
                                    "CT" => TeamSide::CounterTerrorist,
                                    "TERRORIST" => TeamSide::Terrorist,
                                    "SPECTATOR" => TeamSide::Spectator,
                                    _ => TeamSide::Unassigned,
                                };
                                if let Some(entry) = self.players.get_mut(&slot0) {
                                    entry.team = team;
                                    let tid = match team {
                                        TeamSide::Terrorist => 1,
                                        TeamSide::CounterTerrorist => 2,
                                        TeamSide::Spectator => 3,
                                        TeamSide::Unassigned => 0,
                                    };
                                    self.replays.set_timeline_player(
                                        player_id,
                                        &entry.name,
                                        tid,
                                        entry.is_bot,
                                    );
                                }
                            }
                            CsUserMsg::DeathMsg {
                                killer_id,
                                victim_id,
                                headshot,
                                weapon,
                            } => {
                                deathmsgs_seen.push((killer_id, victim_id));
                                let killer = (killer_id > 0).then_some(killer_id);
                                self.replays.record_timeline_kill(
                                    now, killer, victim_id, &weapon, headshot,
                                );
                            }
                            CsUserMsg::BombDrop { origin, planted } => {
                                let pos = [origin.x, origin.y, origin.z];
                                self.last_bomb_pos = pos;
                                let state = if planted {
                                    bomb_planted_seen = true;
                                    TimelineBombState::Planted
                                } else {
                                    TimelineBombState::Dropped
                                };
                                self.replays.record_timeline_bomb(now, state, pos);
                            }
                            CsUserMsg::BombPickup => {
                                self.replays.record_timeline_bomb(
                                    now,
                                    TimelineBombState::Pickup,
                                    self.last_bomb_pos,
                                );
                            }
                            _ => {}
                        },
                        SvcMessage::PacketEntities(pe) => {
                            let player_schema = self.svc_ctx.deltas.get("entity_state_player_t");
                            for (&ent_num, (_, rec)) in &pe.entities {
                                if ent_num >= 1 && ent_num <= u16::from(max_clients) {
                                    let effects =
                                        player_schema.map_or(0, |s| rec.get_i32(s, "effects"));
                                    if (effects & 2) != 0 {
                                        let slot = (ent_num - 1) as usize;
                                        if slot < 32
                                            && now - self.last_shot_at[slot] >= 0.04
                                            && let Some((_, edict)) =
                                                server.edicts().by_index(ent_num)
                                        {
                                            let v = &edict.vars;
                                            let wid = self
                                                .p_model_weapons
                                                .get(&v.weaponmodel)
                                                .copied()
                                                .unwrap_or(0);
                                            let eye = [v.origin.x, v.origin.y, v.origin.z + 17.0];
                                            let to = self.trace_shot_end(eye, v.v_angle);
                                            self.last_shot_at[slot] = now;
                                            self.replays.record_timeline_shot(
                                                now,
                                                ent_num as u8,
                                                eye,
                                                to,
                                                wid,
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        for ev in server.take_stat_events() {
            match ev {
                GameStatEvent::RoundStart { round_number } => {
                    if self.replays_enabled && self.replays.is_recording() {
                        let (ct, t) = self.stats.scores();
                        let _ = self.replays.finish_round(
                            RoundWinner::Draw,
                            "Round Restarted",
                            now,
                            ct,
                            t,
                            None,
                        );
                    }
                    self.stats.begin_round(round_number);
                    self.begin_round_recording(server, now);
                }
                GameStatEvent::RoundEnd { winner, reason } => {
                    if self.replays_enabled
                        && (reason.contains("Bombed") || reason.contains("Target_Bombed"))
                    {
                        self.replays.record_timeline_bomb(
                            now,
                            TimelineBombState::Exploded,
                            self.last_bomb_pos,
                        );
                    }
                    let w = match winner {
                        1 => RoundWinner::Terrorist,
                        2 => RoundWinner::CounterTerrorist,
                        _ => RoundWinner::Draw,
                    };
                    let duration = (now - self.round_started_at).max(0.0);
                    let summary = self.stats.end_round(w, &reason, duration, None);
                    if self.replays_enabled {
                        let _ = self.replays.finish_round(
                            w,
                            &reason,
                            now,
                            summary.score_ct,
                            summary.score_t,
                            summary.mvp_name,
                        );
                    }
                }
                GameStatEvent::Damage {
                    attacker_slot,
                    victim_slot,
                    damage,
                } => {
                    let att = attacker_slot.map(|s| format!("slot:{s}"));
                    let vic = format!("slot:{victim_slot}");
                    self.stats.record_damage(att.as_deref(), &vic, damage);
                    if self.replays_enabled
                        && let Some(a_slot) = attacker_slot
                        && usize::from(a_slot) < 32
                        && now - self.last_shot_at[usize::from(a_slot)] >= 0.04
                        && let Some((_, att_ed)) = server.edicts().by_index(u16::from(a_slot) + 1)
                        && let Some((_, vic_ed)) =
                            server.edicts().by_index(u16::from(victim_slot) + 1)
                    {
                        let wid = self
                            .p_model_weapons
                            .get(&att_ed.vars.weaponmodel)
                            .copied()
                            .unwrap_or(0);
                        let from = [
                            att_ed.vars.origin.x,
                            att_ed.vars.origin.y,
                            att_ed.vars.origin.z + 17.0,
                        ];
                        let to = [
                            vic_ed.vars.origin.x,
                            vic_ed.vars.origin.y,
                            vic_ed.vars.origin.z + 12.0,
                        ];
                        self.last_shot_at[usize::from(a_slot)] = now;
                        self.replays
                            .record_timeline_shot(now, a_slot + 1, from, to, wid);
                    }
                }
                GameStatEvent::Kill {
                    killer_slot,
                    victim_slot,
                    headshot,
                    friendly_fire,
                } => {
                    if let Some(v) = self.players.get_mut(&victim_slot) {
                        v.deaths += 1;
                    }
                    if let Some(ks) = killer_slot
                        && let Some(k) = self.players.get_mut(&ks)
                    {
                        if ks == victim_slot || friendly_fire {
                            k.frags -= 1;
                        } else {
                            k.frags += 1;
                        }
                    }
                    if self.replays_enabled {
                        let k_id = killer_slot.map_or(0, |s| s + 1);
                        let v_id = victim_slot + 1;
                        if !deathmsgs_seen.contains(&(k_id, v_id)) {
                            self.replays.record_timeline_kill(
                                now,
                                killer_slot.map(|s| s + 1),
                                v_id,
                                "weapon",
                                headshot,
                            );
                        }
                    }
                    let killer = killer_slot.map(|s| format!("slot:{s}"));
                    let victim = format!("slot:{victim_slot}");
                    self.stats.record_kill(
                        killer.as_deref(),
                        &victim,
                        None,
                        headshot,
                        friendly_fire,
                    );
                }
                GameStatEvent::BombPlant { slot } => {
                    self.stats.record_bomb_plant(&format!("slot:{slot}"));
                    if self.replays_enabled && !bomb_planted_seen {
                        let pos = server
                            .edicts()
                            .by_index(u16::from(slot) + 1)
                            .map_or(self.last_bomb_pos, |(_, e)| {
                                [e.vars.origin.x, e.vars.origin.y, e.vars.origin.z]
                            });
                        self.last_bomb_pos = pos;
                        self.replays
                            .record_timeline_bomb(now, TimelineBombState::Planted, pos);
                    }
                }
                GameStatEvent::BombDefuse { slot } => {
                    self.stats.record_bomb_defuse(&format!("slot:{slot}"));
                    if self.replays_enabled {
                        let pos = server
                            .edicts()
                            .by_index(u16::from(slot) + 1)
                            .map_or(self.last_bomb_pos, |(_, e)| {
                                [e.vars.origin.x, e.vars.origin.y, e.vars.origin.z]
                            });
                        self.replays
                            .record_timeline_bomb(now, TimelineBombState::Defused, pos);
                    }
                }
                GameStatEvent::HostageRescue { slot } => {
                    self.stats.record_hostage_rescue(&format!("slot:{slot}"));
                }
            }
        }

        if self.replays_enabled && self.replays.is_recording() {
            // Track active grenades and planted C4 edicts.
            let mut seen_grenades: Vec<EdictId> = Vec::new();
            for (eid, edict) in server.edicts().iter_live_from(usize::from(max_clients) + 1) {
                if edict.vars.classname != "grenade" {
                    continue;
                }
                let pos = [
                    edict.vars.origin.x,
                    edict.vars.origin.y,
                    edict.vars.origin.z,
                ];
                if edict.vars.model.to_ascii_lowercase().contains("w_c4") {
                    self.last_bomb_pos = pos;
                    continue;
                }
                let Some(kind) = grenade_kind_from_model(&edict.vars.model) else {
                    continue;
                };
                seen_grenades.push(eid);
                let nodraw = (edict.vars.effects & cs_engine::consts::EF_NODRAW) != 0;
                if let Some((gid, _, last_pos, detonated)) = self.active_grenades.get_mut(&eid) {
                    *last_pos = pos;
                    self.replays
                        .record_timeline_grenade_pos(now, *gid, kind, pos);
                    if kind == TimelineGrenadeKind::Smoke && nodraw && !*detonated {
                        *detonated = true;
                        self.replays.detonate_timeline_grenade(now, *gid, Some(pos));
                    }
                } else {
                    let gid = self.next_grenade_key;
                    self.next_grenade_key = self.next_grenade_key.saturating_add(1);
                    self.replays
                        .record_timeline_grenade_pos(now, gid, kind, pos);
                    self.active_grenades.insert(eid, (gid, kind, pos, false));
                }
            }

            let removed_grenades: Vec<EdictId> = self
                .active_grenades
                .keys()
                .copied()
                .filter(|eid| !seen_grenades.contains(eid))
                .collect();
            let mut flash_detonations: Vec<[f32; 3]> = Vec::new();
            for eid in removed_grenades {
                if let Some((gid, kind, last_pos, detonated)) = self.active_grenades.remove(&eid)
                    && !detonated
                {
                    self.replays
                        .detonate_timeline_grenade(now, gid, Some(last_pos));
                    if kind == TimelineGrenadeKind::Flash {
                        flash_detonations.push(last_pos);
                    }
                }
            }
            for fpos in flash_detonations {
                self.apply_flash_detonation(server, fpos, now);
            }

            // Detect per-frame player firearm shots via animtime/button transition and sample at 10 Hz.
            let mut samples = Vec::new();
            for info in server.client_infos() {
                let slot_idx = usize::from(info.slot);
                let Some((_, edict)) = server.edicts().by_index(u16::from(info.slot) + 1) else {
                    continue;
                };
                let v = &edict.vars;
                let alive = v.deadflag == 0 && v.health > 0.0;
                let weapon_id = self
                    .p_model_weapons
                    .get(&v.weaponmodel)
                    .copied()
                    .unwrap_or(0);
                if alive
                    && slot_idx < 32
                    && is_firearm_weapon_id(weapon_id)
                    && (v.button & 1 != 0 || v.oldbuttons & 1 != 0)
                    && (v.animtime - self.prev_animtime[slot_idx]).abs() > 1e-4
                    && now - self.last_shot_at[slot_idx] >= 0.04
                {
                    let eye = [v.origin.x, v.origin.y, v.origin.z + 17.0];
                    let to = self.trace_shot_end(eye, v.v_angle);
                    self.last_shot_at[slot_idx] = now;
                    self.replays
                        .record_timeline_shot(now, info.slot + 1, eye, to, weapon_id);
                }
                if slot_idx < 32 {
                    self.prev_animtime[slot_idx] = v.animtime;
                    if now >= self.flashed_until[slot_idx] {
                        self.flashed_alpha[slot_idx] = 0;
                    }
                }
                let team = self.players.get(&info.slot).map_or(0, |m| match m.team {
                    TeamSide::Terrorist => 1,
                    TeamSide::CounterTerrorist => 2,
                    TeamSide::Spectator => 3,
                    TeamSide::Unassigned => 0,
                });
                let has_c4 = v.body == 1 || weapon_id == 6;
                let flashed_alpha = if slot_idx < 32 && alive {
                    self.flashed_alpha[slot_idx]
                } else {
                    0
                };
                samples.push(TimelinePlayerSample {
                    slot: info.slot + 1,
                    team,
                    alive,
                    hp: if alive { v.health.round() as i32 } else { 0 },
                    x: v.origin.x,
                    y: v.origin.y,
                    z: v.origin.z,
                    yaw_deg: if v.v_angle != glam::Vec3::ZERO {
                        v.v_angle.y
                    } else {
                        v.angles.y
                    },
                    active_weapon_id: weapon_id,
                    has_c4,
                    flashed_alpha,
                });
            }
            self.replays.sample_timeline_if_due(now, &samples);
        }
    }

    fn servers_list_json<G: GameDll>(
        &self,
        server: &Server<G>,
        host_header: Option<&str>,
    ) -> String {
        let host = extract_host_from_header(host_header);
        let addr = format!("{host}:{}", self.game_port);
        let infos = server.client_infos();
        let players = infos.len();
        let bots = infos.iter().filter(|c| c.is_bot).count();
        let web_port_json = match self.web_port {
            Some(p) => p.to_string(),
            None => "null".to_string(),
        };
        format!(
            "[{{\"addr\":{},\"hostname\":{},\"gamedir\":{},\"map\":{},\"players\":{},\"max\":{},\"bots\":{},\"web_port\":{web_port_json}}}]",
            escape_json_str(&addr),
            escape_json_str(&server.hostname()),
            escape_json_str(&server.config().game_dir),
            escape_json_str(server.map_name()),
            players,
            server.config().max_clients,
            bots,
        )
    }

    fn server_info_json<G: GameDll>(
        &self,
        server: &Server<G>,
        host_header: Option<&str>,
    ) -> String {
        let host = extract_host_from_header(host_header);
        let web_port_json = match self.web_port {
            Some(p) => p.to_string(),
            None => "null".to_string(),
        };
        let wt_json = match &self.webtransport {
            Some(wt) => {
                let url = format!("https://{host}:{}{}", wt.port, wt.path);
                format!(
                    "{{\"port\":{},\"path\":{},\"url\":{},\"cert_sha256_base64\":{},\"cert_sha256_hex\":{},\"self_signed\":{}}}",
                    wt.port,
                    escape_json_str(&wt.path),
                    escape_json_str(&url),
                    escape_json_str(&wt.cert_sha256_base64),
                    escape_json_str(&wt.cert_sha256_hex),
                    wt.self_signed,
                )
            }
            None => "null".to_string(),
        };
        format!(
            "{{\"hostname\":{},\"map\":{},\"game_port\":{},\"web_port\":{web_port_json},\"webtransport\":{wt_json}}}",
            escape_json_str(&server.hostname()),
            escape_json_str(server.map_name()),
            self.game_port,
        )
    }
}

enum PendingHttpRequest {
    Admin {
        head: HttpRequest,
        body: Vec<u8>,
        reply: Sender<AdminHttpResponse>,
    },
    Lobby {
        head: HttpRequest,
        body: Vec<u8>,
        reply: Sender<AdminHttpResponse>,
    },
    ServersJson {
        host: Option<String>,
        reply: Sender<String>,
    },
    ServerInfoJson {
        host: Option<String>,
        reply: Sender<String>,
    },
}

struct ServerAdminBridge<'a, G: GameDll + 'static> {
    server: &'a mut Server<G>,
    runtime: &'a mut Phase13Runtime,
    now: f64,
    load_map: &'a mut dyn FnMut(&str) -> Result<ServerMap, String>,
    quit_requested: &'a mut bool,
    studio_root: PathBuf,
}

impl<G: GameDll + 'static> ServerAdminBridge<'_, G> {
    fn mod_host(&self) -> Option<&cs_mod_host::ServerModHost> {
        let g: &dyn Any = self.server.game();
        if let Some(m) = g.downcast_ref::<cs_mod_host::ModdedGame<CsGame>>() {
            return Some(&m.host);
        }
        if let Some(m) = g.downcast_ref::<cs_mod_host::ModdedGame<WalkGame>>() {
            return Some(&m.host);
        }
        None
    }

    fn mod_host_mut(&mut self) -> Option<&mut cs_mod_host::ServerModHost> {
        let is_cs = (self.server.game() as &dyn Any).is::<cs_mod_host::ModdedGame<CsGame>>();
        let is_walk = (self.server.game() as &dyn Any).is::<cs_mod_host::ModdedGame<WalkGame>>();
        let g: &mut dyn Any = self.server.game_mut();
        if is_cs {
            return g
                .downcast_mut::<cs_mod_host::ModdedGame<CsGame>>()
                .map(|m| &mut m.host);
        }
        if is_walk {
            return g
                .downcast_mut::<cs_mod_host::ModdedGame<WalkGame>>()
                .map(|m| &mut m.host);
        }
        None
    }

    fn sandbox(&self) -> ModStudioSandbox {
        ModStudioSandbox::new(&self.studio_root)
    }
}

impl<G: GameDll + 'static> AdminBackend for ServerAdminBridge<'_, G> {
    fn rcon_password(&self) -> &str {
        self.server.rcon_password()
    }

    fn status(&self) -> ServerStatusSnapshot {
        let infos = self.server.client_infos();
        let bots = infos.iter().filter(|c| c.is_bot).count() as u8;
        let (score_ct, score_t) = self.runtime.stats.scores();
        ServerStatusSnapshot {
            hostname: self.server.hostname(),
            map: self.server.map_name().to_string(),
            players: infos.len() as u8,
            bots,
            max_players: self.server.config().max_clients,
            uptime_secs: (self.now - self.runtime.started_at).max(0.0),
            tick_rate: self
                .server
                .cvar_str("sys_ticrate")
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite() && *v > 0.0)
                .map_or(100, |v| v.round().max(1.0) as u32),
            round_number: self.runtime.stats.current_round(),
            score_ct,
            score_t,
            game_port: self.runtime.game_port,
            web_port: self.runtime.web_port,
            bot_quota: self.server.cvar_i32("bot_quota").max(0) as u32,
            bot_difficulty: self.server.cvar_i32("bot_difficulty").clamp(0, 3) as u8,
            available_maps: self.runtime.available_maps.clone(),
        }
    }

    fn players(&self) -> Vec<PlayerSnapshot> {
        self.server
            .client_infos()
            .into_iter()
            .map(|c| {
                let meta = self.runtime.players.get(&c.slot);
                PlayerSnapshot {
                    slot: c.slot + 1,
                    userid: c.userid,
                    name: c.name,
                    team: meta.map_or("UNASSIGNED", |m| m.team.as_str()).to_string(),
                    frags: meta.map_or(0, |m| m.frags),
                    deaths: meta.map_or(0, |m| m.deaths),
                    ping_ms: c.ping_ms,
                    state: if c.active {
                        "active".to_string()
                    } else {
                        "connecting".to_string()
                    },
                    addr: c.addr,
                    is_bot: c.is_bot,
                }
            })
            .collect()
    }

    fn stats_json(&self) -> String {
        self.runtime.stats.to_json()
    }

    fn replays_index_json(&self) -> String {
        self.runtime.replays.to_json_index()
    }

    fn replay_dem(&self, id: &str) -> Option<Vec<u8>> {
        self.runtime.replays.get_demo(id).map(|b| b.to_vec())
    }

    fn replay_timeline_json(&self, id: &str) -> Option<String> {
        self.runtime
            .replays
            .get_timeline_json(id)
            .map(ToString::to_string)
    }

    fn map_overview_json(&self, map: &str) -> Option<String> {
        self.runtime.resolve_map_overview(map).map(|b| b.to_json())
    }

    fn map_overview_png(&self, map: &str) -> Option<Vec<u8>> {
        self.runtime
            .resolve_map_overview(map)
            .and_then(|b| b.png_bytes)
    }

    fn execute_rcon(&mut self, command: &str) -> Result<String, String> {
        if self.runtime.replays_enabled {
            self.runtime
                .replays
                .record_console_command(self.now, command);
        }
        match self.server.console_command(command) {
            ConsoleOutcome::Output(text) => Ok(text),
            ConsoleOutcome::ChangeLevel(name) => apply_level_change(
                self.load_map,
                self.server,
                Some(self.runtime),
                self.now,
                &name,
            )
            .map(|()| format!("changing level to {name}\n")),
            ConsoleOutcome::Quit => {
                *self.quit_requested = true;
                Ok("Server shutting down\n".to_string())
            }
        }
    }

    fn admin_html(&self) -> Option<&[u8]> {
        self.runtime.admin_html.as_deref()
    }

    fn invite_config(&self) -> InviteConfig {
        InviteConfig {
            default_host: "127.0.0.1".to_string(),
            web_port: self.runtime.web_port.unwrap_or(27016),
            game_port: self.runtime.game_port,
            default_room: "alpha".to_string(),
        }
    }

    fn mods_json(&self) -> String {
        let mut rows = self
            .mod_host()
            .map(cs_mod_host::ServerModHost::resmon_snapshot)
            .unwrap_or_default();
        let root_str = self.studio_root.to_string_lossy().replace('\\', "/");
        let prefix = format!("{}/", root_str.trim_end_matches('/'));
        for row in &mut rows {
            if let Some(ref mut sp) = row.source_path {
                let norm = sp.replace('\\', "/");
                if let Some(stripped) = norm.strip_prefix(&prefix) {
                    *sp = stripped.to_string();
                } else if let Some(stripped) = norm.strip_prefix("./") {
                    *sp = stripped.to_string();
                } else {
                    *sp = norm;
                }
            }
        }
        let editable = self.sandbox().list_editable_files();
        encode_mods_json(&rows, &editable)
    }

    fn toggle_mod(&mut self, id: &str, action: &str) -> Result<String, String> {
        let Some(host) = self.mod_host_mut() else {
            return Err("mod host not enabled on server".to_string());
        };
        match action {
            "pause" => {
                if host.pause_mod(id) {
                    Ok(format!("paused `{id}`"))
                } else {
                    Err(format!("mod `{id}` is not active or not found"))
                }
            }
            "unpause" => {
                if host.unpause_mod(id) {
                    Ok(format!("unpaused `{id}`"))
                } else {
                    Err(format!("mod `{id}` is not paused or not found"))
                }
            }
            "reload" => {
                host.reload_mod(id)?;
                Ok(format!("reloaded `{id}`"))
            }
            _ => Err(format!("unsupported action `{action}`")),
        }
    }

    fn mod_faults_json(&self) -> String {
        if let Some(host) = self.mod_host() {
            return host.list_faults_json();
        }
        "{\"count\":0,\"faults\":[]}".to_string()
    }

    fn mod_fault_detail_json(&self, id: &str) -> Option<String> {
        if let Some(host) = self.mod_host()
            && let Some(json) = host.get_fault_json(id)
        {
            return Some(json);
        }
        self.sandbox().read_fault_file(id)
    }

    fn read_mod_source(&self, rel_path: &str) -> Result<String, String> {
        self.sandbox().read_source(rel_path)
    }

    fn write_mod_source(&mut self, rel_path: &str, content: &str) -> Result<String, String> {
        let abs = self.sandbox().write_source(rel_path, content)?;
        let Some(host) = self.mod_host_mut() else {
            return Ok(format!("saved `{rel_path}`"));
        };
        if rel_path.to_ascii_lowercase().ends_with(".py") {
            match host.reload_by_source_path(&abs)? {
                Some(id) => Ok(format!("saved and hot-reloaded Python mod `{id}`")),
                None => Ok(format!("saved `{rel_path}`")),
            }
        } else if rel_path.starts_with("configs/") {
            let (langs, admins) = host.reload_configs();
            Ok(format!(
                "saved `{rel_path}` and reloaded configs ({langs} lang entries, {admins} admin accounts)"
            ))
        } else {
            Ok(format!("saved `{rel_path}`"))
        }
    }
}

fn write_cors_json_response(
    stream: &mut dyn Write,
    status_line: &str,
    body: &str,
    head_only: bool,
) {
    let head = format!(
        "HTTP/1.1 {status_line}\r\n\
         Content-Type: application/json; charset=utf-8\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    if !head_only && !body.is_empty() {
        let _ = stream.write_all(body.as_bytes());
    }
    let _ = stream.flush();
}

fn make_http_hook(
    tx: Sender<PendingHttpRequest>,
    static_dir: Option<PathBuf>,
    embed_web: bool,
) -> HttpHook {
    Arc::new(
        move |req: &HttpRequest, leftover: &[u8], stream, _peer_ip| {
            if req.path == "/servers" {
                if req.method != "GET" && req.method != "HEAD" {
                    write_cors_json_response(
                        stream,
                        "405 Method Not Allowed",
                        "{\"error\":\"method not allowed\"}",
                        false,
                    );
                    return true;
                }
                let (reply_tx, reply_rx) = mpsc::channel();
                if tx
                    .send(PendingHttpRequest::ServersJson {
                        host: req.header("host").map(str::to_string),
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    write_cors_json_response(
                        stream,
                        "503 Service Unavailable",
                        "{\"error\":\"server unavailable\"}",
                        false,
                    );
                    return true;
                }
                match reply_rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(json) => {
                        write_cors_json_response(stream, "200 OK", &json, req.method == "HEAD");
                    }
                    Err(_) => {
                        write_cors_json_response(
                            stream,
                            "503 Service Unavailable",
                            "{\"error\":\"server timeout\"}",
                            false,
                        );
                    }
                }
                return true;
            }

            if req.path == "/api/server-info" {
                if req.method == "OPTIONS" {
                    let _ = AdminHttpResponse::cors_no_content().write_to(stream, false);
                    return true;
                }
                if req.method != "GET" && req.method != "HEAD" {
                    write_cors_json_response(
                        stream,
                        "405 Method Not Allowed",
                        "{\"error\":\"method not allowed\"}",
                        false,
                    );
                    return true;
                }
                let (reply_tx, reply_rx) = mpsc::channel();
                if tx
                    .send(PendingHttpRequest::ServerInfoJson {
                        host: req.header("host").map(str::to_string),
                        reply: reply_tx,
                    })
                    .is_err()
                {
                    write_cors_json_response(
                        stream,
                        "503 Service Unavailable",
                        "{\"error\":\"server unavailable\"}",
                        false,
                    );
                    return true;
                }
                match reply_rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(json) => {
                        write_cors_json_response(stream, "200 OK", &json, req.method == "HEAD");
                    }
                    Err(_) => {
                        write_cors_json_response(
                            stream,
                            "503 Service Unavailable",
                            "{\"error\":\"server timeout\"}",
                            false,
                        );
                    }
                }
                return true;
            }

            if is_lobby_path(&req.path) {
                let body = match read_http_body(req, leftover, stream, MAX_API_BODY_BYTES) {
                    Ok(b) => b,
                    Err(crate::admin_http::HttpReadError::PayloadTooLarge) => {
                        let _ = AdminHttpResponse::cors_json_error(
                            413,
                            "Payload Too Large",
                            "request body too large",
                        )
                        .write_to(stream, false);
                        return true;
                    }
                    Err(_) => {
                        let _ = AdminHttpResponse::cors_json_error(
                            400,
                            "Bad Request",
                            "invalid HTTP request",
                        )
                        .write_to(stream, false);
                        return true;
                    }
                };
                let (reply_tx, reply_rx) = mpsc::channel();
                let pending = PendingHttpRequest::Lobby {
                    head: req.clone(),
                    body,
                    reply: reply_tx,
                };
                if tx.send(pending).is_err() {
                    let _ = AdminHttpResponse::cors_json_error(
                        503,
                        "Service Unavailable",
                        "server unavailable",
                    )
                    .write_to(stream, false);
                    return true;
                }
                match reply_rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(resp) => {
                        let _ = resp.write_to(stream, req.method == "HEAD");
                    }
                    Err(_) => {
                        let _ = AdminHttpResponse::cors_json_error(
                            503,
                            "Service Unavailable",
                            "server timeout",
                        )
                        .write_to(stream, false);
                    }
                }
                return true;
            }

            if AdminRouter::handles_path(&req.path) {
                let body_limit = max_body_bytes_for_path(&req.path);
                let body = match read_http_body(req, leftover, stream, body_limit) {
                    Ok(b) => b,
                    Err(crate::admin_http::HttpReadError::PayloadTooLarge) => {
                        let _ = AdminHttpResponse::json_error(
                            413,
                            "Payload Too Large",
                            "request body too large",
                        )
                        .write_to(stream, false);
                        return true;
                    }
                    Err(_) => {
                        let _ = AdminHttpResponse::json_error(
                            400,
                            "Bad Request",
                            "invalid HTTP request",
                        )
                        .write_to(stream, false);
                        return true;
                    }
                };
                let (reply_tx, reply_rx) = mpsc::channel();
                let pending = PendingHttpRequest::Admin {
                    head: req.clone(),
                    body,
                    reply: reply_tx,
                };
                if tx.send(pending).is_err() {
                    let _ = AdminHttpResponse::json_error(
                        503,
                        "Service Unavailable",
                        "server unavailable",
                    )
                    .write_to(stream, false);
                    return true;
                }
                match reply_rx.recv_timeout(Duration::from_secs(2)) {
                    Ok(resp) => {
                        let _ = resp.write_to(stream, req.method == "HEAD");
                    }
                    Err(_) => {
                        let _ = AdminHttpResponse::json_error(
                            503,
                            "Service Unavailable",
                            "server timeout",
                        )
                        .write_to(stream, false);
                    }
                }
                return true;
            }

            if (req.method == "GET" || req.method == "HEAD") && req.path == "/playground" {
                let location = match req.query.as_deref().filter(|q| !q.is_empty()) {
                    Some(q) => format!("/playground/?{q}"),
                    None => "/playground/".to_string(),
                };
                let _ = cs_transport::ws_native::send_http_redirect(
                    stream,
                    "308 Permanent Redirect",
                    &location,
                    req.method == "HEAD",
                );
                return true;
            }

            if (req.method == "GET" || req.method == "HEAD")
                && let Some((mime, bytes)) = embedded_web_asset(&req.path)
            {
                let disk_exists = !embed_web
                    && static_dir
                        .as_deref()
                        .and_then(|root| {
                            cs_transport::ws_proto::resolve_static_path(root, &req.path)
                        })
                        .is_some_and(|p| p.is_file());
                if !disk_exists {
                    let _ = cs_transport::ws_native::send_http_response(
                        stream,
                        "200 OK",
                        mime,
                        bytes,
                        req.method == "HEAD",
                    );
                    return true;
                }
            }

            false
        },
    )
}

fn process_pending_http<G: GameDll + 'static>(
    rx: &Receiver<PendingHttpRequest>,
    server: &mut Server<G>,
    runtime: &mut Phase13Runtime,
    now: f64,
    load_map: &mut dyn FnMut(&str) -> Result<ServerMap, String>,
) -> bool {
    let mut quit_requested = false;
    let studio_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    while let Ok(req) = rx.try_recv() {
        match req {
            PendingHttpRequest::ServersJson { host, reply } => {
                let json = runtime.servers_list_json(server, host.as_deref());
                let _ = reply.send(json);
            }
            PendingHttpRequest::ServerInfoJson { host, reply } => {
                let json = runtime.server_info_json(server, host.as_deref());
                let _ = reply.send(json);
            }
            PendingHttpRequest::Admin { head, body, reply } => {
                let view = AdminHttpRequest::from_http_request(&head, &body);
                let mut bridge = ServerAdminBridge {
                    server,
                    runtime,
                    now,
                    load_map,
                    quit_requested: &mut quit_requested,
                    studio_root: studio_root.clone(),
                };
                let resp = AdminRouter::handle(&view, &mut bridge);
                let _ = reply.send(resp);
            }
            PendingHttpRequest::Lobby { head, body, reply } => {
                let view = AdminHttpRequest::from_http_request(&head, &body);
                let resp = handle_lobby_request(&view, &mut runtime.lobbies, now);
                let _ = reply.send(resp);
            }
        }
    }
    quit_requested
}

/// Monotonic server simulation clock decoupling `Server::frame` timestamps from live
/// `sys_ticrate` edits so raising `sys_ticrate` never passes a backward timestamp.
struct ServerTickClock {
    last_real: f64,
    sim_time: f64,
}

impl ServerTickClock {
    fn new(start_now: f64, initial_ticrate: f64) -> Self {
        let initial_dt = if initial_ticrate.is_finite() && initial_ticrate > 0.0 {
            1.0 / initial_ticrate
        } else {
            0.01
        };
        Self {
            last_real: start_now,
            sim_time: initial_dt,
        }
    }

    fn advance(&mut self, now: f64) -> f64 {
        let dt = if now.is_finite() {
            (now - self.last_real).max(0.0)
        } else {
            0.0
        };
        if now.is_finite() && now > self.last_real {
            self.last_real = now;
        }
        self.sim_time += dt;
        self.sim_time
    }
}

/// Hybrid sleep + yield/spin deadline pacer maintaining 100+ Hz tick rates without `unsafe` FFI
/// even when the OS sleep granularity is coarse (such as the default 15.625 ms Windows timer).
struct FramePacer {
    sleep_margin_secs: f64,
    spin_tail_secs: f64,
    spin_only: bool,
}

impl FramePacer {
    fn probe(clock: &dyn Clock, pingboost: Option<u8>) -> Self {
        if pingboost == Some(3) {
            return Self {
                sleep_margin_secs: f64::INFINITY,
                spin_tail_secs: 0.0005,
                spin_only: true,
            };
        }
        // Two back-to-back 1 ms sleeps: the first aligns with an OS tick boundary so the second
        // deterministically measures the true sleep quantum (15.6 ms on default Windows vs ~1 ms).
        let mut worst = 0.001_f64;
        for _ in 0..2 {
            let t0 = clock.now();
            std::thread::sleep(Duration::from_millis(1));
            worst = worst.max(clock.now() - t0);
        }
        let base_margin = if worst > 0.003 {
            (worst + 0.002).clamp(0.016, 0.020)
        } else {
            0.0025
        };
        let sleep_margin_secs = match pingboost {
            Some(2) => (base_margin * 1.5).max(0.004),
            Some(1) => base_margin.max(0.003),
            _ => base_margin,
        };
        Self {
            sleep_margin_secs,
            spin_tail_secs: 0.0005,
            spin_only: false,
        }
    }

    fn sleep_until(&mut self, clock: &dyn Clock, deadline: f64) {
        loop {
            let now = clock.now();
            let remaining = deadline - now;
            if remaining <= 0.0 {
                break;
            }
            if !self.spin_only && remaining > self.sleep_margin_secs + 0.001 {
                let sleep_for = remaining - self.sleep_margin_secs;
                let before = now;
                std::thread::sleep(Duration::from_secs_f64(sleep_for));
                let actual = clock.now() - before;
                let overshoot = actual - sleep_for;
                if overshoot > 0.0015 {
                    self.sleep_margin_secs =
                        self.sleep_margin_secs.max((overshoot + 0.002).min(0.020));
                }
            } else if remaining > self.spin_tail_secs {
                std::thread::yield_now();
            } else {
                std::hint::spin_loop();
            }
        }
    }
}

fn current_ticrate<G: GameDll>(server: &Server<G>) -> f64 {
    server
        .cvar_str("sys_ticrate")
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(100.0)
}

fn apply_cli_options<G: GameDll>(server: &mut Server<G>, opts: &Options) {
    for (k, v) in &opts.initial_cvars {
        server.set_cvar(k, v);
    }
    if let Some(ticrate) = opts.sys_ticrate {
        server.set_cvar("sys_ticrate", &ticrate.to_string());
    }
    if let Some(n) = opts.bots {
        let _ = server.console_command(&format!("bot_quota {n}"));
    }
    if opts.nomaster {
        server.masters_mut().enabled = false;
    } else {
        for addr in &opts.masters {
            let _ = server.console_command(&format!("setmaster add {addr}"));
        }
    }
}

/// Binds the socket (and optional HTTP/WebSocket host) and runs `game` on `map`.
fn serve<G: GameDll + 'static>(
    opts: &Options,
    vfs: &Vfs,
    map: ServerMap,
    game: G,
    game_name: &str,
) -> Result<(), String> {
    let (map_name, map_crc) = (map.name.clone(), map.crc);

    let bind = SocketAddr::new(opts.ip, opts.port).to_string();
    let udp = UdpTransport::bind(&bind).map_err(|e| format!("cannot bind UDP {bind}: {e}"))?;
    let udp_addr = udp.local_addr();
    let effective_web_port = opts.web_port.or(opts.admin.then_some(27016));
    let static_dir = opts.web_dir.clone().or_else(default_web_dir);
    let (http_tx, http_rx) = mpsc::channel::<PendingHttpRequest>();
    let ws_srv = if let Some(web_port) = effective_web_port {
        let upgrade_hook: Option<UpgradeHook> = if !opts.relay_allow.is_empty() {
            let policy = RelayPolicy {
                allowlist: TargetAllowlist::from_addrs(opts.relay_allow.iter().copied()),
                allow_rcon: opts.relay_allow_rcon,
                ..RelayPolicy::default()
            };
            let relay = RelayHandle::new(policy);
            Some(Arc::new(move |req, stream, peer| {
                relay.handle_http_upgrade(req, stream, peer);
            }))
        } else {
            None
        };
        let ws_bind = SocketAddr::new(opts.ip, web_port).to_string();
        let http_hook = make_http_hook(http_tx, static_dir.clone(), opts.embed_web);
        let ws = WsServerTransport::bind(WsServerConfig {
            bind_addr: ws_bind.clone(),
            static_dir: static_dir.clone(),
            ws_path: "/ws".to_string(),
            max_clients: usize::from(opts.max_players) + 8,
            upgrade_hook,
            http_hook: Some(http_hook),
        })
        .map_err(|e| format!("cannot bind WebSocket/HTTP on {ws_bind}: {e}"))?;
        let ws_addr = ws.local_addr();
        info!(
            http = %format!("http://127.0.0.1:{}", ws_addr.port()),
            admin = %format!("http://127.0.0.1:{}/admin", ws_addr.port()),
            ws = %format!("ws://127.0.0.1:{}/ws", ws_addr.port()),
            static_dir = ?static_dir,
            embed_web = opts.embed_web,
            relay_targets = opts.relay_allow.len(),
            "Web client hosting and WebSocket transport enabled"
        );
        Some(ws)
    } else {
        None
    };

    let (wt_srv, wt_info) = if let Some(wt_port) = opts.webtransport_port {
        let wt_bind = SocketAddr::new(opts.ip, wt_port).to_string();
        let wt = WtServerTransport::bind(WtServerConfig {
            bind_addr: wt_bind.clone(),
            wt_path: "/wt".to_string(),
            max_clients: usize::from(opts.max_players) + 8,
            cert_path: opts.wt_cert.clone(),
            key_path: opts.wt_key.clone(),
            ..WtServerConfig::default()
        })
        .map_err(|e| format!("cannot bind WebTransport on {wt_bind}: {e}"))?;
        let wt_addr = wt.local_addr();
        let digest = wt.cert_sha256();
        let info_meta = WebTransportInfo {
            port: wt_addr.port(),
            path: "/wt".to_string(),
            cert_sha256_base64: digest.to_base64(),
            cert_sha256_hex: digest.to_colon_hex(),
            self_signed: wt.is_self_signed(),
        };
        info!(
            wt = %format!("https://127.0.0.1:{}/wt", wt_addr.port()),
            cert_sha256_base64 = %info_meta.cert_sha256_base64,
            cert_sha256_hex = %info_meta.cert_sha256_hex,
            self_signed = info_meta.self_signed,
            "HTTP/3 WebTransport datagram transport enabled"
        );
        (Some(wt), Some(info_meta))
    } else {
        (None, None)
    };

    let mut net = if ws_srv.is_some() || wt_srv.is_some() {
        let mut multi = MultiTransport::new();
        multi.add(PeerKind::Udp, udp);
        if let Some(ws) = ws_srv {
            multi.add(PeerKind::Web, ws);
        }
        if let Some(wt) = wt_srv {
            multi.add(PeerKind::WebTransport, wt);
        }
        ServerTransport::Multi(multi)
    } else {
        ServerTransport::Udp(udp)
    };

    let initial_collision = map.collision_arc();
    let cfg = ServerConfig {
        hostname: opts.hostname.clone(),
        max_clients: opts.max_players,
        game_dir: opts
            .game
            .clone()
            .unwrap_or_else(|| vfs.game_dir().to_string()),
        ..ServerConfig::default()
    };
    let mut server = new_server_with_cvars(cfg, map, game, vfs, &opts.initial_cvars);
    server.set_voice_bridge(Box::new(crate::voice_bridge::ServerVoiceBridge::new()));
    apply_cli_options(&mut server, opts);
    info!(
        addr = %udp_addr,
        map = %map_name,
        crc = format_args!("{map_crc:#010x}"),
        maxplayers = server.config().max_clients,
        hostname = %server.config().hostname,
        gamedir = %server.config().game_dir,
        game = game_name,
        insecure = opts.insecure,
        nomaster = opts.nomaster,
        pingboost = ?opts.pingboost,
        replay_rounds = opts.replay_rounds,
        "cs-server (Protocol 48) listening (type quit or press Ctrl+C to stop)"
    );

    let commands = console_io::spawn_line_reader(std::io::BufReader::new(std::io::stdin()));
    let interrupted = console_io::interrupt_flag();
    let clock = NativeClock::new();
    let mut pacer = FramePacer::probe(&clock, opts.pingboost);
    let start_now = clock.now();
    let mut tick_clock = ServerTickClock::new(start_now, current_ticrate(&server));
    let mut runtime = Phase13Runtime::new(
        &map_name,
        opts.replay_rounds,
        start_now,
        udp_addr.port(),
        effective_web_port,
        vfs.list_maps(),
        static_dir.as_deref(),
    );
    runtime.set_webtransport(wt_info);
    runtime.set_map_context(vfs.clone(), initial_collision, &map_name);
    runtime.begin_round_recording(&mut server, start_now);

    let mut next_frame = start_now;
    let mut load_map = |name: &str| load_server_map(vfs, name);
    loop {
        let now = clock.now();
        let sim_now = tick_clock.advance(now);
        server.frame(&mut net, sim_now);
        runtime.step_from_server(&mut server, now);
        if server.is_shutting_down() {
            // A UDP `rcon quit`/`exit` (or any other path into `shutdown`) already sent every
            // farewell and the master shutdown notice; leave the loop so the process ends.
            info!("server shut down; exiting");
            return Ok(());
        }
        if process_pending_http(&http_rx, &mut server, &mut runtime, now, &mut load_map) {
            info!("shutting down via admin RCON");
            server.shutdown(&mut net, "Server shutting down");
            return Ok(());
        }
        // A map change the game asked for (`CHANGE_LEVEL`), done as the console's `changelevel`.
        // A change leaves the console lines to the next frame, as a console `changelevel` does.
        let changed = match server.take_pending_change_level() {
            Some(name) => {
                let _ =
                    apply_level_change(&mut load_map, &mut server, Some(&mut runtime), now, &name);
                true
            }
            None => false,
        };
        // `shutdown` has already sent every farewell, so there is nothing left to run a frame
        // for.
        if !changed
            && run_console(
                &mut server,
                &mut net,
                &mut load_map,
                &commands,
                &interrupted,
                Some(&mut runtime),
                now,
            )
        {
            return Ok(());
        }
        let frame_secs = 1.0 / current_ticrate(&server);
        let after = clock.now();
        next_frame = (next_frame + frame_secs).min(after + frame_secs);
        if next_frame > after {
            pacer.sleep_until(&clock, next_frame);
        } else {
            // Behind schedule: start counting again from now instead of catching up.
            next_frame = after;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_cvar::CVarRegistry;
    use cs_proto48::delta::DeltaRegistry;

    type WalkServer = Server<WalkGame>;

    /// A server built as `serve` builds it knows the decals of the installed game.
    #[test]
    fn server_knows_the_decals_of_the_game() {
        let Ok(vfs) = Vfs::discover(None, VfsConfig::default()) else {
            eprintln!("SKIPPED: no game directory (set CS16_GAMEDIR)");
            return;
        };
        if !vfs.root().join("valve").join("decals.wad").is_file()
            && !vfs.root().join("cstrike").join("decals.wad").is_file()
        {
            eprintln!("SKIPPED: the game directory has no decals.wad");
            return;
        }
        let server = new_server(
            ServerConfig::default(),
            ServerMap::stub("start"),
            WalkGame::new(MoveParams::default()),
            &vfs,
        );
        assert!(server.decal_index("{shot1") >= 0);
        assert!(server.decal_index("{blood1") >= 0);
        assert_eq!(server.decal_index("{no such decal"), -1);
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn defaults_and_flags() {
        let o = parse(&args(&["--proto48"])).unwrap();
        assert_eq!(
            (o.map.as_str(), o.port, o.max_players, o.bots),
            ("de_dust2", 27015, 16, None)
        );
        assert_eq!(o.hostname, ServerConfig::default().hostname);
        assert!(!o.walk_game);

        let o = parse(&args(&[
            "--proto48",
            "--map",
            "cs_office",
            "--port",
            "27115",
            "--maxplayers",
            "8",
            "--hostname",
            "Test",
            "--gamedir",
            "C:/hl",
            "--bots",
            "3",
        ]))
        .unwrap();
        assert_eq!(
            (o.map.as_str(), o.port, o.max_players, o.bots),
            ("cs_office", 27115, 8, Some(3))
        );
        assert_eq!(o.hostname, "Test");
        assert_eq!(o.gamedir, Some(PathBuf::from("C:/hl")));
    }

    #[test]
    fn walk_game_flag_selects_the_old_game() {
        assert!(
            parse(&args(&["--proto48", "--walk-game"]))
                .unwrap()
                .walk_game
        );
    }

    #[test]
    fn bad_values_are_errors() {
        for bad in [
            &["--maxplayers", "0"][..],
            &["--maxplayers", "33"],
            &["--bots", "33"],
            &["--bots", "x"],
            &["--port", "x"],
            &["--map"],
            &["--frobnicate"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
    }

    fn stub_server() -> WalkServer {
        Server::new(
            ServerConfig::default(),
            ServerMap::stub("start"),
            WalkGame::new(MoveParams::default()),
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        )
    }

    fn map_of(server: &mut WalkServer) -> String {
        match server.console_command("status") {
            ConsoleOutcome::Output(text) => text
                .lines()
                .find_map(|l| l.strip_prefix("map: "))
                .unwrap_or_default()
                .to_string(),
            _ => String::new(),
        }
    }

    /// What one `run_console` call over a batch of lines did.
    struct Batch {
        quit: bool,
        /// Map names the loader was asked for; names starting with `bad` fail to load.
        loaded: Vec<String>,
        /// The channel, with the lines the call left unread.
        rest: Receiver<String>,
    }

    fn console_once(server: &mut WalkServer, lines: &[&str], interrupted: &AtomicBool) -> Batch {
        let (tx, rest) = std::sync::mpsc::channel();
        for l in lines {
            tx.send(l.to_string()).unwrap();
        }
        let mut loaded = Vec::new();
        let mut net = cs_transport::LoopbackHub::new();
        let mut load = |name: &str| {
            loaded.push(name.to_string());
            if name.starts_with("bad") {
                Err(format!("no map {name}"))
            } else {
                Ok(ServerMap::stub(name))
            }
        };
        let quit = run_console(server, &mut net, &mut load, &rest, interrupted, None, 0.0);
        Batch { quit, loaded, rest }
    }

    #[test]
    fn changelevel_then_quit_in_one_batch_changes_first_and_quits_next_frame() {
        let mut server = stub_server();
        let flag = AtomicBool::new(false);
        let b = console_once(&mut server, &["changelevel a", "quit"], &flag);
        assert!(!b.quit, "the quit line waits for the next frame");
        assert_eq!(b.loaded, ["a"]);
        assert_eq!(map_of(&mut server), "a");
        assert_eq!(b.rest.try_recv().as_deref(), Ok("quit"));
    }

    #[test]
    fn two_changelevels_in_one_batch_run_one_per_frame() {
        let mut server = stub_server();
        let flag = AtomicBool::new(false);
        let b = console_once(&mut server, &["changelevel a", "map b"], &flag);
        assert!(!b.quit);
        assert_eq!(b.loaded, ["a"]);
        assert_eq!(map_of(&mut server), "a");
        // The next frame picks up the second line.
        let mut net = cs_transport::LoopbackHub::new();
        let mut load = |name: &str| Ok(ServerMap::stub(name));
        assert!(!run_console(
            &mut server,
            &mut net,
            &mut load,
            &b.rest,
            &flag,
            None,
            0.0,
        ));
        assert_eq!(map_of(&mut server), "b");
    }

    #[test]
    fn a_failed_load_keeps_the_old_map() {
        let mut server = stub_server();
        let flag = AtomicBool::new(false);
        let b = console_once(&mut server, &["changelevel bad1"], &flag);
        assert!(!b.quit);
        assert_eq!(b.loaded, ["bad1"]);
        assert_eq!(map_of(&mut server), "start");
    }

    #[test]
    fn lines_after_quit_are_not_run() {
        let mut server = stub_server();
        let flag = AtomicBool::new(false);
        let b = console_once(&mut server, &["quit", "changelevel a"], &flag);
        assert!(b.quit);
        assert!(b.loaded.is_empty());
        assert_eq!(b.rest.try_recv().as_deref(), Ok("changelevel a"));
    }

    #[test]
    fn ctrl_c_during_a_load_quits_right_after_it() {
        let mut server = stub_server();
        let flag = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send("changelevel a".to_string()).unwrap();
        let mut net = cs_transport::LoopbackHub::new();
        let mut load = |name: &str| {
            flag.store(true, Ordering::SeqCst); // Ctrl+C arrives while the map loads.
            Ok(ServerMap::stub(name))
        };
        assert!(run_console(
            &mut server,
            &mut net,
            &mut load,
            &rx,
            &flag,
            None,
            0.0,
        ));
        assert_eq!(map_of(&mut server), "a");
    }

    #[test]
    fn ctrl_c_before_the_batch_runs_none_of_it() {
        let mut server = stub_server();
        let flag = AtomicBool::new(true);
        let b = console_once(&mut server, &["changelevel a"], &flag);
        assert!(b.quit);
        assert!(b.loaded.is_empty());
    }

    #[test]
    fn parses_web_and_relay_flags() {
        let o = parse(&args(&[
            "--web-port",
            "27120",
            "--web-dir",
            "web",
            "--relay-allow",
            "127.0.0.1:27016",
        ]))
        .unwrap();
        assert_eq!(o.web_port, Some(27120));
        assert_eq!(o.web_dir, Some(PathBuf::from("web")));
        assert_eq!(
            o.relay_allow,
            vec!["127.0.0.1:27016".parse::<SocketAddr>().unwrap()]
        );

        assert!(parse(&args(&["--relay-allow", "127.0.0.1:27016"])).is_err());
    }

    #[test]
    fn udp_and_websocket_clients_play_in_the_same_server() {
        use cs_clientcore::{ConnState, Connection, ConnectionConfig};
        use cs_proto48::crypto::md5_hex;
        use cs_transport::WsClientTransport;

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

        let mut udp_conn = Connection::new(
            UdpTransport::bind("127.0.0.1:0").unwrap(),
            PeerAddr::Udp(udp_addr),
            ConnectionConfig::new("udp-player", 76_561_197_960_265_740, &md5_hex(b"udp")),
        );
        let mut ws_conn = Connection::new(
            WsClientTransport::connect(&format!("ws://{ws_addr}/ws")).unwrap(),
            PeerAddr::Web(0),
            ConnectionConfig::new("ws-player", 76_561_197_960_265_741, &md5_hex(b"ws")),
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
        assert_eq!(udp_conn.stats().parse_errors, 0);
        assert_eq!(ws_conn.stats().parse_errors, 0);
    }

    #[test]
    fn parses_mods_dir_flag() {
        let o = parse(&args(&["--mods-dir", "mods"])).unwrap();
        assert_eq!(o.mods_dir, Some(PathBuf::from("mods")));
    }

    #[test]
    fn parses_import_amxx_flags() {
        let o = parse(&args(&[
            "--import-amxx",
            "legacy/cstrike",
            "--out-dir",
            "migrated",
        ]))
        .unwrap();
        assert_eq!(o.import_amxx, Some(PathBuf::from("legacy/cstrike")));
        assert_eq!(o.out_dir, Some(PathBuf::from("migrated")));
    }

    #[test]
    fn parses_repeatable_master_flag() {
        let o = parse(&args(&[
            "--master",
            "127.0.0.1:27010",
            "--master",
            "127.0.0.1:27011",
        ]))
        .unwrap();
        assert_eq!(
            o.masters,
            vec![
                "127.0.0.1:27010".parse::<SocketAddr>().unwrap(),
                "127.0.0.1:27011".parse::<SocketAddr>().unwrap(),
            ]
        );
        assert!(parse(&args(&["--master", "not-an-addr"])).is_err());
    }

    #[test]
    fn parses_amxx_dir_flag_and_rejects_walk_game() {
        let o = parse(&args(&["--amxx-dir", "addons/amxmodx/plugins"])).unwrap();
        assert_eq!(o.amxx_dir, Some(PathBuf::from("addons/amxmodx/plugins")));
        assert!(parse(&args(&["--walk-game", "--amxx-dir", "plugins"])).is_err());
    }

    #[test]
    fn modded_server_runs_reference_mod_for_clients() {
        use cs_clientcore::{ConnState, Connection, ConnectionConfig};
        use cs_mod_api::{MOD_CAPABILITY_KEY, USERMSG_MOD_MANIFEST};
        use cs_proto48::crypto::md5_hex;

        let mods_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../mods");
        let mut vfs = Vfs::from_layered_memory(Vec::new(), VfsConfig::default());
        let host = load_mods_into_vfs(&mods_dir, &mut vfs).unwrap();
        assert!(vfs.read_bytes("sprites/csdm_badge.txt").is_ok());
        assert!(vfs.read_bytes("sprites/zp_biohazard.txt").is_ok());

        let modded_game = cs_mod_host::ModdedGame::new(WalkGame::new(MoveParams::default()), host);
        let mut server = Server::new(
            ServerConfig {
                max_clients: 4,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            modded_game,
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );

        let mut srv_udp = UdpTransport::bind("127.0.0.1:0").unwrap();
        let srv_addr = srv_udp.local_addr();
        let cli_udp = UdpTransport::bind("127.0.0.1:0").unwrap();
        let mut conn = Connection::new(
            cli_udp,
            PeerAddr::Udp(srv_addr),
            ConnectionConfig::new("mod-player", 76_561_197_960_265_745, &md5_hex(b"mod")),
        );
        conn.set_userinfo(MOD_CAPABILITY_KEY, "1");
        conn.connect();

        let mut saw_manifest = false;
        let mut now = 0.0;
        for _ in 0..400 {
            now += 0.01;
            conn.pump(now);
            server.frame(&mut srv_udp, now);
            while let Some(um) = conn.fx_mut().hud.unknown_messages.pop_front() {
                if um.name == USERMSG_MOD_MANIFEST {
                    saw_manifest = true;
                }
            }
            if conn.state() == &ConnState::InGame && saw_manifest {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(conn.state(), &ConnState::InGame);
        assert!(
            saw_manifest,
            "mod-capable client should receive CsModManifest"
        );
    }

    #[test]
    fn parses_phase13_admin_replay_and_embed_flags() {
        let o = parse(&args(&[
            "--admin",
            "--replay-rounds",
            "12",
            "--embed-web",
            "-sys_ticrate",
            "66",
        ]))
        .unwrap();
        assert!(o.admin);
        assert_eq!(o.replay_rounds, 12);
        assert!(o.embed_web);
        assert_eq!(o.sys_ticrate, Some(66.0));

        assert!(parse(&args(&["-sys_ticrate", "0"])).is_err());
        assert!(parse(&args(&["-sys_ticrate", "abc"])).is_err());
        assert!(parse(&args(&["-sys_ticrate"])).is_err());

        let zero = parse(&args(&["--replay-rounds", "0"])).unwrap();
        assert_eq!(zero.replay_rounds, 0);

        assert!(parse(&args(&["--replay-rounds", "abc"])).is_err());
        assert!(parse(&args(&["--replay-rounds"])).is_err());
    }

    #[test]
    fn embedded_web_assets_include_branding_icons_with_accurate_mime_types() {
        let (ico_mime, ico_bytes) = embedded_web_asset("/favicon.ico").expect("favicon.ico");
        assert_eq!(ico_mime, "image/x-icon");
        assert!(ico_bytes.len() > 22 && &ico_bytes[..4] == b"\x00\x00\x01\x00");

        for path in [
            "/icons/icon-512.png",
            "/icons/icon-192.png",
            "/icons/apple-touch-icon.png",
            "/icons/favicon-32.png",
        ] {
            let (mime, bytes) =
                embedded_web_asset(path).unwrap_or_else(|| panic!("missing {path}"));
            assert_eq!(mime, "image/png", "{path}");
            assert!(
                bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
                "{path} must be valid PNG"
            );
        }

        let (pg_html_mime, pg_html) = embedded_web_asset("/playground/").expect("/playground/");
        assert_eq!(pg_html_mime, "text/html; charset=utf-8");
        assert!(
            pg_html
                .windows(b"playground-canvas".len())
                .any(|w| w == b"playground-canvas")
        );
        let (pg_js_mime, pg_js) =
            embedded_web_asset("/playground/playground.js").expect("/playground/playground.js");
        assert_eq!(pg_js_mime, "text/javascript; charset=utf-8");
        assert!(
            pg_js
                .windows(b"STARTER_TEMPLATES".len())
                .any(|w| w == b"STARTER_TEMPLATES")
        );
    }

    fn tcp_http_request(addr: SocketAddr, raw: &str) -> Vec<u8> {
        use std::io::{ErrorKind, Read};
        use std::net::TcpStream;

        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut out = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match s.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e)
                    if !out.is_empty()
                        && matches!(
                            e.kind(),
                            ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
                        ) =>
                {
                    break;
                }
                Err(e) => panic!("tcp_http_request read error: {e}"),
            }
        }
        out
    }

    #[test]
    fn admin_http_endpoints_replays_stats_rcon_and_servers_work_over_ws_transport() {
        let (http_tx, http_rx) = mpsc::channel::<PendingHttpRequest>();
        let http_hook = make_http_hook(http_tx, None, true);
        let ws_srv = WsServerTransport::bind(WsServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            static_dir: None,
            ws_path: "/ws".into(),
            max_clients: 8,
            upgrade_hook: None,
            http_hook: Some(http_hook),
        })
        .unwrap();
        let http_addr = ws_srv.local_addr();

        let mut server = Server::new(
            ServerConfig {
                hostname: "Phase13 Admin Test".into(),
                max_clients: 8,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            WalkGame::new(MoveParams::default()),
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        server.set_cvar("rcon_password", "op-secret");

        let mut runtime = Phase13Runtime::new(
            "de_dust2",
            4,
            0.0,
            27015,
            Some(http_addr.port()),
            vec!["de_dust2".into(), "de_inferno".into()],
            None,
        );
        runtime.set_map_context(Vfs::from_memory([]), None, "de_dust2");
        runtime.begin_round_recording(&mut server, 0.0);
        runtime.replays.sample_timeline_if_due(
            0.1,
            &[TimelinePlayerSample {
                slot: 1,
                team: 2,
                alive: true,
                hp: 100,
                x: -223.0,
                y: 1097.0,
                z: -192.0,
                yaw_deg: 90.0,
                active_weapon_id: 22,
                has_c4: false,
                flashed_alpha: 0,
            }],
        );
        runtime.players.insert(
            0,
            TrackedPlayerMeta {
                name: "Alice".into(),
                team: TeamSide::CounterTerrorist,
                frags: 2,
                deaths: 1,
                is_bot: false,
            },
        );
        runtime
            .stats
            .register_player("slot:0", "Alice", TeamSide::CounterTerrorist, false);
        runtime.stats.begin_round(1);
        runtime.stats.record_damage(Some("slot:0"), "slot:1", 100);
        runtime
            .stats
            .record_kill(Some("slot:0"), "slot:1", None, true, false);
        let summary =
            runtime
                .stats
                .end_round(RoundWinner::CounterTerrorist, "#CTs_Win", 24.0, None);
        let meta = runtime
            .replays
            .finish_round(
                RoundWinner::CounterTerrorist,
                "#CTs_Win",
                24.0,
                summary.score_ct,
                summary.score_t,
                summary.mvp_name.clone(),
            )
            .unwrap()
            .expect("round 1 replay saved");
        assert!(meta.byte_len > 544);

        let running = Arc::new(AtomicBool::new(true));
        let run_flag = Arc::clone(&running);
        let mut net = ws_srv;
        let handle = std::thread::spawn(move || {
            let mut load = |name: &str| Ok(ServerMap::stub(name));
            let mut t = 0.0;
            while run_flag.load(Ordering::Relaxed) {
                t += 0.01;
                server.frame(&mut net, t);
                runtime.step_from_server(&mut server, t);
                if process_pending_http(&http_rx, &mut server, &mut runtime, t, &mut load) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
        });

        let admin_html = String::from_utf8(tcp_http_request(
            http_addr,
            "GET /admin HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert!(admin_html.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(admin_html.contains("Web Admin Panel"));

        let admin_js = String::from_utf8(tcp_http_request(
            http_addr,
            "GET /admin.js HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert!(admin_js.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(admin_js.contains("cs16_admin_token"));

        let servers_resp = String::from_utf8(tcp_http_request(
            http_addr,
            "GET /servers HTTP/1.1\r\nHost: play.example.com:27016\r\n\r\n",
        ))
        .unwrap();
        assert!(servers_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(servers_resp.contains("Access-Control-Allow-Origin: *\r\n"));
        assert!(servers_resp.contains("\"map\":\"de_dust2\""));

        let unauth = String::from_utf8(tcp_http_request(
            http_addr,
            "GET /api/status HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert!(unauth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

        let status_ok = String::from_utf8(tcp_http_request(
            http_addr,
            "GET /api/status HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer op-secret\r\n\r\n",
        ))
        .unwrap();
        assert!(status_ok.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(status_ok.contains("\"hostname\":\"Phase13 Admin Test\""));

        let stats_ok = String::from_utf8(tcp_http_request(
            http_addr,
            "GET /api/stats HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer op-secret\r\n\r\n",
        ))
        .unwrap();
        assert!(stats_ok.contains("\"name\":\"Alice\""));
        assert!(stats_ok.contains("\"adr\":100.0"));

        let rcon_body = r#"{"command":"status"}"#;
        let rcon_req = format!(
            "POST /api/rcon HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer op-secret\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            rcon_body.len(),
            rcon_body
        );
        let rcon_resp = String::from_utf8(tcp_http_request(http_addr, &rcon_req)).unwrap();
        assert!(rcon_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(rcon_resp.contains("hostname: Phase13 Admin Test"));

        let replay_raw = tcp_http_request(
            http_addr,
            &format!(
                "GET /api/replays/{}.dem HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer op-secret\r\n\r\n",
                meta.id
            ),
        );
        let split = replay_raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .unwrap();
        let dem_bytes = &replay_raw[split + 4..];
        let parsed = cs_proto48::demo::parse_demo(dem_bytes).expect("valid downloaded .dem");
        assert_eq!(parsed.header.map_name, "de_dust2");

        let timeline_ok = String::from_utf8(tcp_http_request(
            http_addr,
            &format!(
                "GET /api/replays/{}/timeline HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer op-secret\r\n\r\n",
                meta.id
            ),
        ))
        .unwrap();
        assert!(timeline_ok.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(timeline_ok.contains("\"sample_rate_hz\":10"));

        let overview_ok = String::from_utf8(tcp_http_request(
            http_addr,
            "GET /api/map-overview/de_dust2 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer op-secret\r\n\r\n",
        ))
        .unwrap();
        assert!(overview_ok.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(overview_ok.contains("\"map\":\"de_dust2\""));

        // Public CORS WebRTC lobby signaling routes (/lobbies, /lobbies/<room>, /lobbies/<room>/signal).
        let lobby_body = r#"{"room":"p2p-1","host":"browser-p2p","port":443,"map":"de_dust2","players":1,"max_players":10,"mode":"webrtc","owner_token":"p2p-1-owner-token-abc"}"#;
        let lobby_req = format!(
            "POST /lobbies HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            lobby_body.len(),
            lobby_body
        );
        let lobby_resp = String::from_utf8(tcp_http_request(http_addr, &lobby_req)).unwrap();
        assert!(lobby_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(lobby_resp.contains("Access-Control-Allow-Origin: *\r\n"));
        assert!(lobby_resp.contains("\"room\":\"p2p-1\""));
        let sig_tok_prefix = "\"signal_token\":\"";
        let sig_tok_start = lobby_resp
            .find(sig_tok_prefix)
            .expect("POST /lobbies must return capability signal_token")
            + sig_tok_prefix.len();
        let sig_tok_end = lobby_resp[sig_tok_start..].find('"').unwrap() + sig_tok_start;
        let sig_token = &lobby_resp[sig_tok_start..sig_tok_end];
        assert!(sig_token.len() >= 16);

        let sig_body = r#"{"from":"host","to":"guest1","kind":"offer","payload":"v=0"}"#;
        let unauth_sig_req = format!(
            "POST /lobbies/p2p-1/signal HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            sig_body.len(),
            sig_body
        );
        let unauth_sig_resp =
            String::from_utf8(tcp_http_request(http_addr, &unauth_sig_req)).unwrap();
        assert!(
            unauth_sig_resp.starts_with("HTTP/1.1 403 Forbidden\r\n"),
            "unauthenticated signal must be rejected: {unauth_sig_resp}"
        );

        let sig_req = format!(
            "POST /lobbies/p2p-1/signal HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {sig_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            sig_body.len(),
            sig_body
        );
        let sig_resp = String::from_utf8(tcp_http_request(http_addr, &sig_req)).unwrap();
        assert!(sig_resp.starts_with("HTTP/1.1 200 OK\r\n"));

        let poll_resp = String::from_utf8(tcp_http_request(
            http_addr,
            &format!(
                "GET /lobbies/p2p-1/signal?since=0&to=guest1 HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {sig_token}\r\n\r\n"
            ),
        ))
        .unwrap();
        assert!(poll_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(poll_resp.contains("\"kind\":\"offer\""));

        let del_resp = String::from_utf8(tcp_http_request(
            http_addr,
            "DELETE /lobbies/p2p-1?token=p2p-1-owner-token-abc HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert!(del_resp.starts_with("HTTP/1.1 200 OK\r\n"));

        running.store(false, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn phase15_five_language_polyglot_resmon_and_studio_e2e() {
        use cs_amxx::amxxfile::build_test_amxx_plugin;
        use cs_amxx::vm::op::*;
        use cs_assets::bsp::Entity;
        use cs_clientcore::{ConnState, Connection, ConnectionConfig};
        use cs_mod_host::{ModStatus, ModdedGame, ServerModHost};
        use cs_proto48::crypto::md5_hex;
        use cs_transport::{LoopbackHub, PeerAddr};

        // 1. Locate repo root so we can load the real compiled showcase mods.
        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .unwrap()
            .to_path_buf();

        // Prepare a temporary sandbox root for live Plugin Studio editing & fault dumps.
        let tmp = std::env::temp_dir().join(format!("cs16_phase15_e2e_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("mods/community")).unwrap();
        std::fs::create_dir_all(tmp.join("configs/lang")).unwrap();
        std::fs::create_dir_all(tmp.join("logs/mod_faults")).unwrap();

        let live_py_path = tmp.join("mods/community/live_probe.py");
        let live_py_v1 = r#"from cs16 import mod, HookAction

@mod.info(id="live_probe", version="1.0.0", permissions=["messages", "commands", "rpc"])
def _meta():
    pass

@mod.export_fn("probe_ver")
def probe_ver():
    return 1

@mod.chat_command("/probe")
def on_probe(player, args):
    player.chat("PROBE_V1")
    return HookAction.SUPERCEDE
"#;
        std::fs::write(&live_py_path, live_py_v1).unwrap();

        // Grant admin flags to Alice's deterministic SteamID in configs/admins.toml.
        std::fs::write(
            tmp.join("configs/admins.toml"),
            "[[admins]]\nauth = \"STEAM_0:0:500001\"\nflags = \"abcdefghijklmnopqrstu\"\naccount_flags = \"ce\"\n",
        )
        .unwrap();

        // 2. Build unified ServerModHost with ALL 5 languages simultaneously!
        let mut host = ServerModHost::new();
        cs_mod_py::attach_python_runtime(&mut host);
        host.set_fault_dump_dir(tmp.join("logs/mod_faults"));
        let _ = host.load_configs_dir(&repo_root);
        let _ = host.load_configs_dir(&tmp);

        // (a) Rust -> WASM showcase mods
        for rel in [
            "mods/std/admin",
            "mods/std/statsx",
            "mods/gamemodes/zombie_plague",
        ] {
            let pkg = cs_mod_host::load_package_dir(&repo_root.join(rel))
                .unwrap_or_else(|e| panic!("failed to load Rust mod `{rel}`: {e}"));
            host.load_package(pkg)
                .unwrap_or_else(|e| panic!("failed to init Rust mod `{rel}`: {e}"));
        }

        // (b) C++20 -> WASM showcase mods
        for rel in ["mods/std/restmenu", "mods/gamemodes/semiclip"] {
            let pkg = cs_mod_host::load_package_dir(&repo_root.join(rel))
                .unwrap_or_else(|e| panic!("failed to load C++ mod `{rel}`: {e}"));
            host.load_package(pkg)
                .unwrap_or_else(|e| panic!("failed to init C++ mod `{rel}`: {e}"));
        }

        // (c) Go/WASI -> WASM showcase mod
        let go_pkg = cs_mod_host::load_package_dir(&repo_root.join("mods/std/mapmanager"))
            .expect("load Go std_mapmanager");
        host.load_package(go_pkg).expect("init Go std_mapmanager");

        // (d) Python 3 zero-compile showcase mods + live Studio probe + infinite-loop fault tester
        host.load_python_file(&repo_root.join("mods/community/resetscore.py"))
            .expect("load resetscore.py");
        host.load_python_file(&repo_root.join("mods/community/vip_system.py"))
            .expect("load vip_system.py");
        host.load_python_file(&live_py_path)
            .expect("load live_probe.py");

        let looper_src = r#"from cs16 import mod, HookAction

@mod.info(id="py_looper", version="1.0.0", permissions=["messages", "commands"])
def _meta():
    pass

@mod.chat_command("/hangme")
def on_hang(player, args):
    x = 0
    while True:
        x = x + 1
    return HookAction.SUPERCEDE
"#;
        host.load_python_source("py_looper", "py_looper.py", looper_src, None)
            .expect("load py_looper");

        // (e) Legacy `.amxx` Pawn 3.2 plugin running simultaneously
        let mut amx_data = Vec::new();
        let add_str = |buf: &mut Vec<u8>, s: &str| -> u32 {
            let addr = buf.len() as u32;
            for &b in s.as_bytes() {
                buf.extend_from_slice(&i32::from(b).to_le_bytes());
            }
            buf.extend_from_slice(&0i32.to_le_bytes());
            addr
        };
        let title_addr = add_str(&mut amx_data, "LegacyCompat");
        let ver_addr = add_str(&mut amx_data, "1.0.0");
        let auth_addr = add_str(&mut amx_data, "cs16-rs");
        let amx_code: Vec<u32> = vec![
            OP_HALT,
            0,
            OP_PROC,
            OP_PUSH_C,
            auth_addr,
            OP_PUSH_C,
            ver_addr,
            OP_PUSH_C,
            title_addr,
            OP_PUSH_C,
            12,
            OP_SYSREQ_C,
            0,
            OP_STACK,
            16,
            OP_ZERO_PRI,
            OP_RETN,
        ];
        let amxx_bytes = build_test_amxx_plugin(
            &[("plugin_init", 8)],
            &["register_plugin"],
            &[],
            &amx_code,
            &amx_data,
            4096,
            -1,
        );
        host.load_amxx_plugin("legacy_compat.amxx", &amxx_bytes)
            .expect("load legacy_compat.amxx");

        // 3. Boot Server<ModdedGame<CsGame>> with 2 players (EN + RU) and admin RCON password.
        let ents = vec![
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
            Entity {
                properties: vec![
                    ("classname".into(), "func_buyzone".into()),
                    ("team".into(), "0".into()),
                    ("origin".into(), "0 0 64".into()),
                ],
            },
        ];
        let map = ServerMap::stub_with_entities("de_dust2", ents);
        let mut cvars = CVarRegistry::new_with_defaults();
        cvars.set("rcon_password", "studio-secret");
        cvars.set("mp_freezetime", "0");
        cvars.set("mp_buy_anywhere", "1");
        cvars.set("bot_quota", "0");

        let mut server = Server::new(
            ServerConfig {
                max_clients: 8,
                ..ServerConfig::default()
            },
            map,
            ModdedGame::new(CsGame::new(), host),
            DeltaRegistry::cs16_default(),
            cvars,
        );

        let mut hub = LoopbackHub::new();
        let ep0 = hub.connect();
        let mut c0 = Connection::new(
            ep0,
            PeerAddr::Loopback(0),
            ConnectionConfig::new("Alice", 76_561_197_960_265_810, &md5_hex(b"alice")),
        );
        c0.set_userinfo("_vgui_menus", "0");
        c0.set_userinfo("*sid", "STEAM_0:0:500001");
        c0.connect();

        let ep1 = hub.connect();
        let mut c1 = Connection::new(
            ep1,
            PeerAddr::Loopback(0),
            ConnectionConfig::new("Boris", 76_561_197_960_265_811, &md5_hex(b"boris")),
        );
        c1.set_userinfo("_vgui_menus", "0");
        c1.connect();

        let mut now = 0.0;
        let step = |server: &mut Server<ModdedGame<CsGame>>,
                    hub: &mut LoopbackHub,
                    c0: &mut Connection<cs_transport::LoopbackEndpoint>,
                    c1: &mut Connection<cs_transport::LoopbackEndpoint>,
                    now: &mut f64,
                    ticks: usize| {
            for _ in 0..ticks {
                *now += 0.01;
                c0.pump(*now);
                c1.pump(*now);
                server.frame(hub, *now);
            }
        };

        for _ in 0..300 {
            step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 1);
            if c0.state() == &ConnState::InGame && c1.state() == &ConnState::InGame {
                break;
            }
        }
        assert_eq!(c0.state(), &ConnState::InGame);
        assert_eq!(c1.state(), &ConnState::InGame);

        // Join teams & spawn both players.
        c0.send_stringcmd("jointeam 2");
        c0.send_stringcmd("joinclass 1");
        c1.send_stringcmd("jointeam 1");
        c1.send_stringcmd("joinclass 1");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 60);

        // Verify zombie_plague registered its CustomWeapon on CsGame.
        assert!(
            server
                .game()
                .inner
                .state()
                .custom_weapons
                .get("golden_ak47")
                .is_some(),
            "zombie_plague should register CustomWeaponSpec `golden_ak47`"
        );

        // Verify C++20 `std_restmenu` blocks SG550 purchase via `CanBuyItem`.
        server.game_mut().inner.state_mut().players[0]
            .as_mut()
            .unwrap()
            .money = 16000;
        c0.send_stringcmd("buy sg550");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 15);
        assert_eq!(
            server.game().inner.state().players[0]
                .as_ref()
                .unwrap()
                .money,
            16000,
            "C++20 std_restmenu must supercede restricted sg550 purchase"
        );

        // Verify simultaneous Russian + English i18n via Python `resetscore.py`, Go `std_mapmanager`,
        // and Rust `std_statsx` `/rank` + `/top15` (spaced >= 0.80 s to respect GoldSrc Host_Say flood limit).
        c1.send_stringcmd("say /lang ru");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 10);
        c0.send_stringcmd("say /rs");
        c1.send_stringcmd("say /rs");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 85);
        c0.send_stringcmd("say nominate de_inferno");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 85);
        c0.send_stringcmd("say rtv");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 85);
        c0.send_stringcmd("say /top15");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 85);
        c0.send_stringcmd("say /probe");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 85);

        let chat0: Vec<String> = c0.fx().hud.chat.iter().map(|m| m.text.clone()).collect();
        let chat1: Vec<String> = c1.fx().hud.chat.iter().map(|m| m.text.clone()).collect();
        assert!(
            chat0.iter().any(|t| t.contains("PROBE_V1")),
            "live_probe.py v1 should reply: {chat0:?}"
        );
        assert!(
            chat0.iter().any(|t| t.contains("[RS]")),
            "English player should receive [RS] confirmation: {chat0:?}"
        );
        assert!(
            chat1
                .iter()
                .any(|t| t.contains("[RS]")
                    && t.chars().any(|c| ('\u{0400}'..='\u{04FF}').contains(&c))),
            "Russian player should receive localized Cyrillic [RS] confirmation: {chat1:?}"
        );
        assert!(
            c0.fx().hud.motd.contains("#000000")
                || c0.fx().hud.motd.contains("#ffb000")
                || c0.fx().hud.motd.contains("TOP"),
            "Rust std_statsx /top15 should send black-and-orange MOTD HTML: {:?}",
            c0.fx().hud.motd
        );

        // Verify unified console commands: `mod_list`, `amx_plugins`, `mod_stats`, `mod_pause`, `mod_unpause`.
        let list_out = match server.console_command("mod_list") {
            ConsoleOutcome::Output(s) => s,
            other => panic!("unexpected mod_list outcome: {other:?}"),
        };
        let amx_out = match server.console_command("amx_plugins") {
            ConsoleOutcome::Output(s) => s,
            other => panic!("unexpected amx_plugins outcome: {other:?}"),
        };
        assert_eq!(list_out, amx_out);
        for expected in [
            "Rust/WASM",
            "C++/WASM",
            "Go/WASM",
            "Python",
            "AMXX",
            "std_mapmanager",
            "legacy_compat.amxx",
        ] {
            assert!(
                list_out.contains(expected),
                "mod_list missing `{expected}`:\n{list_out}"
            );
        }
        let stats_out = match server.console_command("mod_stats") {
            ConsoleOutcome::Output(s) => s,
            other => panic!("unexpected mod_stats outcome: {other:?}"),
        };
        assert!(stats_out.contains("AVG us") && stats_out.contains("P99 us"));

        assert!(matches!(
            server.console_command("mod_pause legacy_compat.amxx"),
            ConsoleOutcome::Output(s) if s.contains("paused")
        ));
        assert!(matches!(
            server.console_command("mod_unpause legacy_compat.amxx"),
            ConsoleOutcome::Output(s) if s.contains("unpaused")
        ));

        // Trigger Python infinite-loop OutOfFuel fault -> server stays alive + emits ModFaultDump.
        c0.send_stringcmd("say /hangme");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 85);
        assert!(
            server
                .game()
                .host
                .list_mods()
                .iter()
                .any(|m| m.id == "py_looper" && matches!(m.status, ModStatus::Faulted(_))),
            "py_looper must fault cleanly on OutOfFuel"
        );
        let faults = server.game().host.list_faults();
        let py_dump_summary = faults
            .iter()
            .find(|f| f.mod_id == "py_looper")
            .expect("ModFaultDump recorded for py_looper");
        let dump_id = py_dump_summary.id.clone();

        // Verify HTTP Admin API via real ServerAdminBridge: /api/mods, /toggle, /faults, PUT /source hot-reload!
        let mut runtime = Phase13Runtime::new(
            "de_dust2",
            4,
            now,
            27015,
            Some(27016),
            vec!["de_dust2".into()],
            None,
        );
        let mut quit_flag = false;
        let mut load_map_stub = |_name: &str| Err::<ServerMap, String>("no map".into());
        {
            let mut bridge = ServerAdminBridge {
                server: &mut server,
                runtime: &mut runtime,
                now,
                load_map: &mut load_map_stub,
                quit_requested: &mut quit_flag,
                studio_root: tmp.clone(),
            };
            let auth_req =
                |method: &'static str, path: &'static str, body: &'static [u8]| AdminHttpRequest {
                    method,
                    path,
                    query: None,
                    authorization: Some("Bearer studio-secret"),
                    x_admin_token: None,
                    host: Some("127.0.0.1:27016"),
                    body,
                };

            let mods_resp = AdminRouter::handle(&auth_req("GET", "/api/mods", b""), &mut bridge);
            assert_eq!(mods_resp.status_code, 200);
            let mods_json = String::from_utf8(mods_resp.body).unwrap();
            assert!(mods_json.contains("\"language\":\"Rust/WASM\""));
            assert!(mods_json.contains("\"language\":\"C++/WASM\""));
            assert!(mods_json.contains("\"language\":\"Go/WASM\""));
            assert!(mods_json.contains("\"language\":\"Python\""));
            assert!(mods_json.contains("\"language\":\"AMXX\""));
            assert!(mods_json.contains("mods/community/live_probe.py"));

            let pause_resp = AdminRouter::handle(
                &auth_req(
                    "POST",
                    "/api/mods/resetscore/toggle",
                    br#"{"action":"pause"}"#,
                ),
                &mut bridge,
            );
            assert_eq!(pause_resp.status_code, 200);
            let resume_resp = AdminRouter::handle(
                &auth_req(
                    "POST",
                    "/api/mods/resetscore/toggle",
                    br#"{"action":"unpause"}"#,
                ),
                &mut bridge,
            );
            assert_eq!(resume_resp.status_code, 200);

            let faults_resp =
                AdminRouter::handle(&auth_req("GET", "/api/mods/faults", b""), &mut bridge);
            assert_eq!(faults_resp.status_code, 200);
            assert!(
                String::from_utf8(faults_resp.body)
                    .unwrap()
                    .contains(&dump_id)
            );

            let dl_path = format!("/api/mods/faults/{dump_id}.json");
            let dl_resp = AdminRouter::handle(
                &AdminHttpRequest {
                    method: "GET",
                    path: &dl_path,
                    query: None,
                    authorization: Some("Bearer studio-secret"),
                    x_admin_token: None,
                    host: None,
                    body: b"",
                },
                &mut bridge,
            );
            assert_eq!(dl_resp.status_code, 200);
            assert!(
                String::from_utf8(dl_resp.body)
                    .unwrap()
                    .contains("py_looper")
            );

            // Live edit & instant hot-reload of Python script via PUT /api/mods/source/...
            let v2_src = "from cs16 import mod, HookAction\n\n@mod.info(id=\"live_probe\", version=\"2.0.0\", permissions=[\"messages\", \"commands\", \"rpc\"])\ndef _meta():\n    pass\n\n@mod.chat_command(\"/probe\")\ndef on_probe(player, args):\n    player.chat(\"PROBE_V2_RELOADED\")\n    return HookAction.SUPERCEDE\n";
            let v2_body = format!("{{\"content\":{}}}", escape_json_str(v2_src));
            let put_resp = AdminRouter::handle(
                &AdminHttpRequest {
                    method: "PUT",
                    path: "/api/mods/source/mods/community/live_probe.py",
                    query: None,
                    authorization: Some("Bearer studio-secret"),
                    x_admin_token: None,
                    host: None,
                    body: v2_body.as_bytes(),
                },
                &mut bridge,
            );
            assert_eq!(
                put_resp.status_code,
                200,
                "PUT hot-reload failed: {}",
                String::from_utf8_lossy(&put_resp.body)
            );
        }

        // Verify hot-reloaded Python v2 executes immediately without restarting server!
        c0.send_stringcmd("say /probe");
        step(&mut server, &mut hub, &mut c0, &mut c1, &mut now, 15);
        let chat_after: Vec<String> = c0.fx().hud.chat.iter().map(|m| m.text.clone()).collect();
        assert!(
            chat_after.iter().any(|t| t.contains("PROBE_V2_RELOADED")),
            "PUT /api/mods/source hot-reload must take effect live: {chat_after:?}"
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_webtransport_cli_flags_and_validates_cert_key_pairs() {
        let o = parse(&args(&[
            "--webtransport-port",
            "27017",
            "--wt-cert",
            "certs/server.pem",
            "--wt-key",
            "certs/server.key",
        ]))
        .unwrap();
        assert_eq!(o.webtransport_port, Some(27017));
        assert_eq!(o.wt_cert, Some(PathBuf::from("certs/server.pem")));
        assert_eq!(o.wt_key, Some(PathBuf::from("certs/server.key")));

        assert!(
            parse(&args(&[
                "--webtransport-port",
                "27017",
                "--wt-cert",
                "only.pem"
            ]))
            .is_err()
        );
        assert!(
            parse(&args(&[
                "--webtransport-port",
                "27017",
                "--wt-key",
                "only.key"
            ]))
            .is_err()
        );
        assert!(parse(&args(&["--wt-cert", "c.pem", "--wt-key", "k.pem"])).is_err());
    }

    #[test]
    fn server_info_endpoint_exposes_webtransport_metadata_without_auth() {
        let (http_tx, http_rx) = mpsc::channel::<PendingHttpRequest>();
        let http_hook = make_http_hook(http_tx, None, true);
        let ws_srv = WsServerTransport::bind(WsServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            static_dir: None,
            ws_path: "/ws".into(),
            max_clients: 8,
            upgrade_hook: None,
            http_hook: Some(http_hook),
        })
        .unwrap();
        let http_addr = ws_srv.local_addr();

        let wt_srv = WtServerTransport::bind(WtServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            wt_path: "/wt".into(),
            max_clients: 8,
            ..WtServerConfig::default()
        })
        .unwrap();
        let wt_port = wt_srv.local_addr().port();
        let digest = wt_srv.cert_sha256();
        let expected_b64 = digest.to_base64();
        let expected_hex = digest.to_colon_hex();

        let mut server = Server::new(
            ServerConfig {
                hostname: "WT Discovery Server".into(),
                max_clients: 8,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            WalkGame::new(MoveParams::default()),
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        server.set_cvar("rcon_password", "top-secret-rcon");

        let mut runtime = Phase13Runtime::new(
            "de_dust2",
            0,
            0.0,
            27015,
            Some(http_addr.port()),
            vec!["de_dust2".into()],
            None,
        );
        runtime.set_webtransport(Some(WebTransportInfo {
            port: wt_port,
            path: "/wt".to_string(),
            cert_sha256_base64: expected_b64.clone(),
            cert_sha256_hex: expected_hex.clone(),
            self_signed: true,
        }));

        let running = Arc::new(AtomicBool::new(true));
        let run_flag = Arc::clone(&running);
        let handle = std::thread::spawn(move || {
            let mut multi = MultiTransport::new();
            multi.add(PeerKind::Web, ws_srv);
            multi.add(PeerKind::WebTransport, wt_srv);
            let mut load = |name: &str| Ok(ServerMap::stub(name));
            let mut t = 0.0;
            while run_flag.load(Ordering::Relaxed) {
                t += 0.01;
                server.frame(&mut multi, t);
                let _ = process_pending_http(&http_rx, &mut server, &mut runtime, t, &mut load);
                std::thread::sleep(Duration::from_millis(2));
            }
        });

        let raw_resp = tcp_http_request(
            http_addr,
            &format!(
                "GET /api/server-info HTTP/1.1\r\nHost: localhost:{}\r\n\r\n",
                http_addr.port()
            ),
        );
        running.store(false, Ordering::Relaxed);
        handle.join().unwrap();

        let text = String::from_utf8(raw_resp).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
        assert!(text.contains("Access-Control-Allow-Origin: *"), "{text}");
        assert!(
            text.contains("\"hostname\":\"WT Discovery Server\""),
            "{text}"
        );
        assert!(text.contains(&format!("\"port\":{wt_port}")), "{text}");
        assert!(
            text.contains(&format!("\"url\":\"https://localhost:{wt_port}/wt\"")),
            "{text}"
        );
        assert!(
            text.contains(&format!("\"cert_sha256_base64\":\"{expected_b64}\"")),
            "{text}"
        );
        assert!(
            text.contains(&format!("\"cert_sha256_hex\":\"{expected_hex}\"")),
            "{text}"
        );
        assert!(text.contains("\"self_signed\":true"), "{text}");
    }

    #[test]
    fn udp_websocket_and_webtransport_clients_exchange_oob_and_play_together() {
        use cs_clientcore::{ConnState, Connection, ConnectionConfig};
        use cs_proto48::crypto::md5_hex;
        use cs_proto48::query::{A2sInfoReply, decode_a2s_info_reply, encode_a2s_info_request};
        use cs_transport::{WsClientTransport, WtClientTransport};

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
        let wt_srv = WtServerTransport::bind(WtServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            wt_path: "/wt".into(),
            max_clients: 8,
            ..WtServerConfig::default()
        })
        .unwrap();
        let wt_addr = wt_srv.local_addr();
        let wt_digest = wt_srv.cert_sha256();
        let wt_url = format!("https://127.0.0.1:{}/wt", wt_addr.port());

        let mut multi = MultiTransport::new();
        multi.add(PeerKind::Udp, udp);
        multi.add(PeerKind::Web, ws_srv);
        multi.add(PeerKind::WebTransport, wt_srv);

        let mut server = Server::new(
            ServerConfig {
                hostname: "CS16 WebTransport Arena".into(),
                max_clients: 8,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            WalkGame::new(MoveParams::default()),
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );

        // 1. Verify Protocol 48 OOB (A2S_INFO with challenge flow) + malformed OOB resilience over WebTransport.
        let mut probe_wt = WtClientTransport::connect_with_cert_hash(&wt_url, wt_digest).unwrap();
        probe_wt
            .send(PeerAddr::WebTransport(0), b"\xff\xff\xff\xffMALFORMED_OOB")
            .unwrap();
        probe_wt
            .send(PeerAddr::WebTransport(0), &encode_a2s_info_request(None))
            .unwrap();

        let mut now = 0.0;
        let mut parsed_info = None;
        for _ in 0..400 {
            now += 0.01;
            server.frame(&mut multi, now);
            if let Some((_, pkt)) = probe_wt.recv() {
                match decode_a2s_info_reply(&pkt, &wt_url, 0).expect("valid A2S_INFO reply") {
                    A2sInfoReply::Challenge(ch) => {
                        probe_wt
                            .send(
                                PeerAddr::WebTransport(0),
                                &encode_a2s_info_request(Some(ch)),
                            )
                            .unwrap();
                    }
                    A2sInfoReply::Info(info) => {
                        parsed_info = Some(info);
                        break;
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let parsed_info = parsed_info.expect("WebTransport client must receive S2A_INFO response");
        assert_eq!(parsed_info.name, "CS16 WebTransport Arena");
        assert_eq!(parsed_info.map, "de_dust2");
        drop(probe_wt);

        // 2. Verify full Protocol 48 NetChan signon simultaneously across UDP, WebSocket, and WebTransport.
        let mut udp_conn = Connection::new(
            UdpTransport::bind("127.0.0.1:0").unwrap(),
            PeerAddr::Udp(udp_addr),
            ConnectionConfig::new("udp-player", 76_561_197_960_265_740, &md5_hex(b"udp")),
        );
        let mut ws_conn = Connection::new(
            WsClientTransport::connect(&format!("ws://{ws_addr}/ws")).unwrap(),
            PeerAddr::Web(0),
            ConnectionConfig::new("ws-player", 76_561_197_960_265_741, &md5_hex(b"ws")),
        );
        let mut wt_conn = Connection::new(
            WtClientTransport::connect_with_cert_hash(&wt_url, wt_digest).unwrap(),
            PeerAddr::WebTransport(0),
            ConnectionConfig::new("wt-player", 76_561_197_960_265_742, &md5_hex(b"wt")),
        );
        udp_conn.connect();
        ws_conn.connect();
        wt_conn.connect();

        for _ in 0..1000 {
            now += 0.01;
            udp_conn.pump(now);
            ws_conn.pump(now);
            wt_conn.pump(now);
            server.frame(&mut multi, now);
            if udp_conn.state() == &ConnState::InGame
                && ws_conn.state() == &ConnState::InGame
                && wt_conn.state() == &ConnState::InGame
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        assert_eq!(udp_conn.state(), &ConnState::InGame);
        assert_eq!(ws_conn.state(), &ConnState::InGame);
        assert_eq!(wt_conn.state(), &ConnState::InGame);
        assert_eq!(udp_conn.stats().parse_errors, 0);
        assert_eq!(ws_conn.stats().parse_errors, 0);
        assert_eq!(wt_conn.stats().parse_errors, 0);

        // Exchange additional active NetChan frames after reaching InGame.
        let initial_wt_dgrams = wt_conn.stats().datagrams_in;
        for _ in 0..30 {
            now += 0.01;
            udp_conn.pump(now);
            ws_conn.pump(now);
            wt_conn.pump(now);
            server.frame(&mut multi, now);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            wt_conn.stats().datagrams_in > initial_wt_dgrams,
            "WebTransport client should keep receiving NetChan game frames"
        );
        assert_eq!(wt_conn.stats().parse_errors, 0);
    }

    #[test]
    fn parse_demo_flag_defaults_map_to_dm_rusthouse_unless_explicit() {
        let to_args = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();

        let default_opts = parse(&to_args(&[])).expect("parse empty args");
        assert!(!default_opts.demo);
        assert_eq!(default_opts.map, "de_dust2");

        let demo_opts = parse(&to_args(&["--demo"])).expect("parse --demo");
        assert!(demo_opts.demo);
        assert_eq!(demo_opts.map, DEMO_MAP_NAME);

        let demo_explicit =
            parse(&to_args(&["--demo", "--map", "de_inferno"])).expect("parse --demo --map");
        assert!(demo_explicit.demo);
        assert_eq!(demo_explicit.map, "de_inferno");
    }

    #[test]
    fn gap_268_playground_redirects_to_trailing_slash_in_embedded_and_static_modes() {
        // Embedded asset table must not serve `/playground` directly (which breaks `./playground.js`).
        assert!(embedded_web_asset("/playground").is_none());
        assert!(embedded_web_asset("/playground/").is_some());

        let (http_tx, _http_rx) = mpsc::channel::<PendingHttpRequest>();
        let http_hook = make_http_hook(http_tx, None, true);
        let ws_srv = WsServerTransport::bind(WsServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            static_dir: None,
            ws_path: "/ws".into(),
            max_clients: 4,
            upgrade_hook: None,
            http_hook: Some(http_hook),
        })
        .unwrap();
        let addr = ws_srv.local_addr();

        let redir = String::from_utf8(tcp_http_request(
            addr,
            "GET /playground HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert!(
            redir.starts_with("HTTP/1.1 308 Permanent Redirect\r\n"),
            "{redir}"
        );
        assert!(redir.contains("Location: /playground/\r\n"), "{redir}");

        let redir_q = String::from_utf8(tcp_http_request(
            addr,
            "HEAD /playground?demo=1 HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert!(
            redir_q.starts_with("HTTP/1.1 308 Permanent Redirect\r\n"),
            "{redir_q}"
        );
        assert!(
            redir_q.contains("Location: /playground/?demo=1\r\n"),
            "{redir_q}"
        );

        let ok = String::from_utf8(tcp_http_request(
            addr,
            "GET /playground/ HTTP/1.1\r\nHost: localhost\r\n\r\n",
        ))
        .unwrap();
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
        assert!(ok.contains("./playground.js"), "{ok}");
    }

    #[test]
    fn gap_037_hlds_cli_flags_parse_and_apply_to_server() {
        let o = parse(&args(&[
            "-console",
            "-game",
            "cstrike",
            "+map",
            "de_nuke",
            "-maxplayers",
            "24",
            "+port",
            "27025",
            "-ip",
            "127.0.0.1",
            "+rcon_password",
            "hlds-pw",
            "+sv_lan",
            "1",
            "+mp_timelimit",
            "30",
            "+hostname",
            "HLDS Match",
            "-insecure",
            "-nomaster",
            "-pingboost",
            "2",
        ]))
        .unwrap();

        assert_eq!(o.game.as_deref(), Some("cstrike"));
        assert_eq!(o.map, "de_nuke");
        assert!(o.map_explicit);
        assert_eq!(o.max_players, 24);
        assert_eq!(o.port, 27025);
        assert_eq!(o.ip, "127.0.0.1".parse::<IpAddr>().unwrap());
        assert_eq!(o.hostname, "HLDS Match");
        assert!(o.insecure);
        assert!(o.nomaster);
        assert_eq!(o.pingboost, Some(2));
        assert!(
            o.initial_cvars
                .iter()
                .any(|(k, v)| k == "rcon_password" && v == "hlds-pw")
        );
        assert!(
            o.initial_cvars
                .iter()
                .any(|(k, v)| k == "sv_lan" && v == "1")
        );
        assert!(
            o.initial_cvars
                .iter()
                .any(|(k, v)| k == "mp_timelimit" && v == "30")
        );

        // Invalid HLDS flag values fail cleanly.
        for bad in [
            &["-game", "../etc"][..],
            &["-ip", "not-an-ip"],
            &["-pingboost", "4"],
            &["-maxplayers", "99"],
            &["+port", "abc"],
            &["+rcon_password"],
            &["+"],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }

        // Applying parsed options configures Server CVars and disables master registration on -nomaster.
        let mut server = stub_server();
        apply_cli_options(&mut server, &o);
        assert_eq!(server.rcon_password(), "hlds-pw");
        assert_eq!(server.cvar_str("sv_lan"), "1");
        assert_eq!(server.cvar_str("mp_timelimit"), "30");
        assert_eq!(server.cvar_str("hostname"), "HLDS Match");
        assert!(
            !server.masters().enabled,
            "-nomaster must disable master heartbeats"
        );
    }

    #[test]
    fn gap_039_hybrid_pacer_maintains_100hz_tickrate_above_windows_64hz_cap() {
        let clock = NativeClock::new();
        let mut pacer = FramePacer::probe(&clock, None);
        let frame_secs = 0.010; // 100 Hz
        let frames = 15;
        let t0 = clock.now();
        let mut next = t0;
        for _ in 0..frames {
            next += frame_secs;
            pacer.sleep_until(&clock, next);
        }
        let elapsed = clock.now() - t0;
        let avg_ms = (elapsed / f64::from(frames)) * 1000.0;
        assert!(
            (8.5..=12.5).contains(&avg_ms),
            "100 Hz pacer averaged {avg_ms:.2} ms/frame (would be ~15.6 ms if capped at 64 Hz)"
        );
    }

    #[test]
    fn gap_039_live_sys_ticrate_change_keeps_server_clock_monotonic_with_zero_skipped_frames() {
        let mut server = stub_server();
        server.set_cvar("sys_ticrate", "20");
        let mut net = cs_transport::LoopbackHub::new();

        let mut real_now = 1.0;
        let mut tick_clock = ServerTickClock::new(real_now, current_ticrate(&server));

        // First frame at 20 Hz (frame_secs = 0.050).
        let t1 = tick_clock.advance(real_now);
        server.frame(&mut net, t1);
        assert_eq!(server.net_stats().frames_skipped, 0);

        // Live-raise sys_ticrate from 20 Hz to 1000 Hz (old `now + frame_secs` went backward!).
        server.set_cvar("sys_ticrate", "1000");
        real_now += 0.002;
        let t2 = tick_clock.advance(real_now);
        assert!(
            t2 > t1,
            "tick clock must stay strictly monotonic ({t2} vs {t1})"
        );
        server.frame(&mut net, t2);
        assert_eq!(
            server.net_stats().frames_skipped,
            0,
            "raising sys_ticrate live must never trigger backward-timestamp frame skips"
        );

        // Lower sys_ticrate again and verify continued monotonic progression.
        server.set_cvar("sys_ticrate", "50");
        real_now += 0.025;
        let t3 = tick_clock.advance(real_now);
        assert!(t3 > t2);
        server.frame(&mut net, t3);
        assert_eq!(server.net_stats().frames_skipped, 0);
    }

    #[test]
    fn gap_039_stdin_changelevel_resets_phase13_runtime_stats_overview_and_replay() {
        let mut server = stub_server();
        let mut runtime = Phase13Runtime::new(
            "start",
            4,
            0.0,
            27015,
            None,
            vec!["start".into(), "de_inferno".into()],
            None,
        );
        runtime.set_map_context(Vfs::from_memory([]), None, "start");
        runtime.begin_round_recording(&mut server, 0.0);
        runtime.stats.begin_round(1);
        let _ = runtime
            .stats
            .end_round(RoundWinner::CounterTerrorist, "#CTs_Win", 15.0, None);
        assert_eq!(runtime.stats.scores(), (1, 0));
        assert_eq!(runtime.current_map_name, "start");

        let (tx, rx) = mpsc::channel();
        tx.send("changelevel de_inferno".to_string()).unwrap();
        let flag = AtomicBool::new(false);
        let mut net = cs_transport::LoopbackHub::new();
        let mut load = |name: &str| Ok(ServerMap::stub(name));

        let quit = run_console(
            &mut server,
            &mut net,
            &mut load,
            &rx,
            &flag,
            Some(&mut runtime),
            42.0,
        );
        assert!(!quit);
        assert_eq!(server.map_name(), "de_inferno");
        assert_eq!(runtime.current_map_name, "de_inferno");
        assert_eq!(
            runtime.stats.scores(),
            (0, 0),
            "stdin changelevel must reset match stats"
        );
        assert_eq!(
            runtime
                .current_map_overview
                .as_ref()
                .map(|o| o.map.as_str()),
            Some("de_inferno"),
            "stdin changelevel must refresh map overview"
        );
        assert_eq!(runtime.round_started_at, 42.0);
    }

    #[test]
    fn sec_01_04_ws_and_wt_banid_and_addip_persist_across_reconnects() {
        use cs_clientcore::{ConnState, Connection, ConnectionConfig};
        use cs_proto48::crypto::md5_hex;
        use cs_transport::{WsClientTransport, WtClientTransport};

        let udp = UdpTransport::bind("127.0.0.1:0").unwrap();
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
        let wt_srv = WtServerTransport::bind(WtServerConfig {
            bind_addr: "127.0.0.1:0".into(),
            wt_path: "/wt".into(),
            max_clients: 8,
            ..WtServerConfig::default()
        })
        .unwrap();
        let wt_addr = wt_srv.local_addr();
        let wt_digest = wt_srv.cert_sha256();
        let wt_url = format!("https://127.0.0.1:{}/wt", wt_addr.port());

        let mut multi = MultiTransport::new();
        multi.add(PeerKind::Udp, udp);
        multi.add(PeerKind::Web, ws_srv);
        multi.add(PeerKind::WebTransport, wt_srv);
        let mut net = ServerTransport::Multi(multi);

        let mut server = Server::new(
            ServerConfig {
                hostname: "SEC-01/04 Transport Ban Test".into(),
                max_clients: 8,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            WalkGame::new(MoveParams::default()),
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        // Disable sv_lan so IP-derived auth IDs are distinct from VALVE_ID_LAN.
        server.console_command("sv_lan 0");

        fn drive_in_game<T: PacketTransport>(
            server: &mut Server<WalkGame>,
            net: &mut ServerTransport,
            conn: &mut Connection<T>,
            now: &mut f64,
        ) -> bool {
            conn.connect();
            for _ in 0..800 {
                *now += 0.01;
                conn.pump(*now);
                server.frame(net, *now);
                if conn.state() == &ConnState::InGame {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            false
        }

        let mut now = 0.0;

        // 1. Connect WebSocket client -> ban by `#1` userid and kick -> verify `listid` recorded
        // a stable IP-derived `VALVE_0:*` auth_id (NOT ephemeral `web-session:*`).
        let mut ws1 = Connection::new(
            WsClientTransport::connect(&format!("ws://{ws_addr}/ws")).unwrap(),
            PeerAddr::Web(0),
            ConnectionConfig::new("ws-ban-test", 76_561_197_960_265_901, &md5_hex(b"ws1")),
        );
        assert!(drive_in_game(&mut server, &mut net, &mut ws1, &mut now));
        server.console_command("banid 0 #1 kick");
        let ConsoleOutcome::Output(listid_out) = server.console_command("listid") else {
            panic!("expected listid output");
        };
        let ws_auth = listid_out
            .split_whitespace()
            .find(|tok| tok.starts_with("VALVE_0:"))
            .unwrap_or_else(|| {
                panic!("WebSocket peer must get stable IP-derived VALVE_0:* auth_id in listid:\n{listid_out}")
            })
            .to_string();
        drop(ws1);

        // Reconnect as a brand-new WebSocket session (PeerAddr::Web(2)) from same IP -> refused!
        let mut ws2 = Connection::new(
            WsClientTransport::connect(&format!("ws://{ws_addr}/ws")).unwrap(),
            PeerAddr::Web(0),
            ConnectionConfig::new("ws-ban-evader", 76_561_197_960_265_902, &md5_hex(b"ws2")),
        );
        ws2.connect();
        let mut ws_rejected = false;
        for _ in 0..300 {
            now += 0.01;
            ws2.pump(now);
            server.frame(&mut net, now);
            if matches!(ws2.state(), ConnState::Rejected(r) if r.contains("banned")) {
                ws_rejected = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            ws_rejected,
            "banid must persist across WebSocket reconnects: {:?}",
            ws2.state()
        );
        drop(ws2);

        // 2. WebTransport client from the same IP is ALSO rejected by the same banid, and once
        // removed, connects cleanly with a stable VALVE_0:* auth_id.
        let mut wt_banned = Connection::new(
            WtClientTransport::connect_with_cert_hash(&wt_url, wt_digest).unwrap(),
            PeerAddr::WebTransport(0),
            ConnectionConfig::new("wt-ban-evader", 76_561_197_960_265_903, &md5_hex(b"wt1")),
        );
        wt_banned.connect();
        let mut wt_rejected = false;
        for _ in 0..300 {
            now += 0.01;
            wt_banned.pump(now);
            server.frame(&mut net, now);
            if matches!(wt_banned.state(), ConnState::Rejected(r) if r.contains("banned")) {
                wt_rejected = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            wt_rejected,
            "banid must persist across WebTransport reconnects: {:?}",
            wt_banned.state()
        );
        drop(wt_banned);

        // 3. Remove ID ban, add IP ban `addip 0 127.0.0.1` -> both WS and WT peers are filtered
        // at SV_FilterPacket before signon!
        server.console_command(&format!("removeid {ws_auth}"));
        server.console_command("addip 0 127.0.0.1");

        let mut ws3 = Connection::new(
            WsClientTransport::connect(&format!("ws://{ws_addr}/ws")).unwrap(),
            PeerAddr::Web(0),
            ConnectionConfig::new("ws-ip-banned", 76_561_197_960_265_904, &md5_hex(b"ws3")),
        );
        assert!(
            !drive_in_game(&mut server, &mut net, &mut ws3, &mut now),
            "addip 127.0.0.1 must block WebSocket client at SV_FilterPacket"
        );
        drop(ws3);

        let mut wt2 = Connection::new(
            WtClientTransport::connect_with_cert_hash(&wt_url, wt_digest).unwrap(),
            PeerAddr::WebTransport(0),
            ConnectionConfig::new("wt-ip-banned", 76_561_197_960_265_905, &md5_hex(b"wt2")),
        );
        assert!(
            !drive_in_game(&mut server, &mut net, &mut wt2, &mut now),
            "addip 127.0.0.1 must block WebTransport client at SV_FilterPacket"
        );
    }
}
