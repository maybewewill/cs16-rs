//! Server-side mod host ([`ServerModHost`]) and [`ModdedGame<G>`] decorator wrapping any
//! [`cs_engine::GameDll`] (including [`cs_game::CsGame`]) with ABI v1 + v2 ReAPI pre/post hook
//! chains, CS/fun/engine/cstrike natives, custom weapons, 1-line VFX emission, paginated menus,
//! multilingual i18n, RBAC admin registry, synchronous polyglot RPC, `nvault` + $O(\log N)$
//! leaderboards, non-blocking allowlisted webhooks, hot reload, and client mod auto-download.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cs_amxx::messages::{
    args_to_wire_payload, cs_usermsg_to_args, msg_dest_to_amxx, raw_usermsg_to_args,
};
use cs_amxx::{
    AmxxCsHooks, AmxxExternalRpc, AmxxMsgArg, AmxxRuntime, HAM_SUPERCEDE, HudMessageStyle,
    MENU_EXIT, NoCsHooks, PLUGIN_HANDLED, PendingAmxxEvent, encode_weapon_ent,
};
use cs_engine::{
    EdictId, EngineApi, FullPackCtx, GameDll, MsgDest, UserMsgIntercept, UserMsgInterceptor,
};
use cs_game::amxx_hooks::GameStateAmxxHooks;
use cs_game::mod_hooks::{self as cs_hooks, CsHookSink};
use cs_game::player::{ArmorType, Team};
use cs_game::{CsGame, GameState};
use cs_mod_api::services::{MenuSelectOutcome, PluginRuntimeKind, SharedPlatformServices};
use cs_mod_api::{
    BombEventCtx, CMD_MOD_REQUEST, CanBuyItemCtx, CanHavePlayerItemCtx, ClientModEntry,
    CustomWeaponSpec, DhudMessageSpec, GrenadeThrowCtx, HookAction, HookId, HookPhase,
    HostageEventCtx, HudMessageSpec, MenuSelectCtx, ModChunkPacket, ModManifestPacket,
    PlayerJumpCtx, PlayerKilledCtx, PlayerPostThinkCtx, PlayerPreThinkCtx, PlayerSayCtx,
    PlayerSpawnCtx, PlayerTakeDamageCtx, PlayersShouldCollideCtx, RoundEndCtx, RoundStartCtx,
    RpcValue, USERMSG_MOD_CHUNK, USERMSG_MOD_EVENT, USERMSG_MOD_MANIFEST, WeaponEventCtx,
};
use cs_platform::{ConfigStorage, MemoryStorage};
use cs_proto48::delta::{
    DeltaMarks, GoldSrcClientData, GoldSrcEntityState, GoldSrcUserCmd, GoldSrcWeaponData,
};
use cs_proto48::usermsg::{CsUserMsg, UserMsgRegistry};
use glam::Vec3;
use tracing::warn;

use crate::admins::{load_admins_from_dir, sync_player_admin};
use crate::crash_dump::{
    DEFAULT_RNG_SEED, FAULT_DUMP_SCHEMA_VERSION, FaultDumpStore, FaultSummary, InvocationTrigger,
    ModFaultDump, PluginLanguage, catch_mod_call, current_timestamp_unix_ms, format_stack_trace,
    infer_fuel_consumed, plugin_sha256_hex, register_python_replay_runtime,
};
use crate::hookchain::HookTable;
use crate::lang::{handle_lang_chat_command, load_lang_dir, sync_player_lang_from_userinfo};
use crate::menu::send_rendered_menu;
use crate::natives::{
    ActiveEvent, ClientSnap, EngineOp, EngineSnapshot, EntitySnap, RpcDispatcher,
};
use crate::package::{LoadedPackage, PackageError, discover_packages};
use crate::runtime::{
    ModCallOutcome, ModExecContext, ModInstance, ModRuntime, PythonModRuntime, WasmiRuntime,
};
use crate::storage::{
    LEADERBOARD_STORAGE_KEY as STORAGE_LEADERBOARD_KEY, NVAULT_STORAGE_KEY as STORAGE_NVAULT_KEY,
    load_leaderboard_store, load_nvault_store,
};
use crate::webhook::WebhookClient;

const MAX_HOOK_DEPTH: u8 = 4;

/// [`ConfigStorage`] key storing the persisted JSON snapshot of shared [`NVaultStore`] vaults.
pub const NVAULT_STORAGE_KEY: &str = STORAGE_NVAULT_KEY;
/// [`ConfigStorage`] key storing the persisted JSON snapshot of shared [`LeaderboardStore`] tables.
pub const LEADERBOARD_STORAGE_KEY: &str = STORAGE_LEADERBOARD_KEY;

/// Live lifecycle status of one server mod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModStatus {
    Active,
    Paused,
    Faulted(String),
    Unloaded,
}

impl ModStatus {
    pub fn label(&self) -> String {
        match self {
            Self::Active => "Active".to_string(),
            Self::Paused => "Paused".to_string(),
            Self::Faulted(reason) => format!("Faulted({reason})"),
            Self::Unloaded => "Unloaded".to_string(),
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct PerfTimer(std::time::Instant);

#[cfg(not(target_arch = "wasm32"))]
impl PerfTimer {
    fn start() -> Self {
        Self(std::time::Instant::now())
    }

    fn elapsed_us(&self) -> u64 {
        self.0.elapsed().as_micros().min(u128::from(u64::MAX)) as u64
    }
}

#[cfg(target_arch = "wasm32")]
struct PerfTimer;

#[cfg(target_arch = "wasm32")]
impl PerfTimer {
    fn start() -> Self {
        Self
    }

    fn elapsed_us(&self) -> u64 {
        0
    }
}

/// Rolling per-plugin execution microsecond & call profiler (`128`-sample ring buffer).
#[derive(Debug, Clone)]
struct PluginProfiler {
    samples_us: [u64; 128],
    sample_len: usize,
    sample_cursor: usize,
    max_us: u64,
    hook_calls: u64,
    fault_count: u64,
}

impl Default for PluginProfiler {
    fn default() -> Self {
        Self {
            samples_us: [0; 128],
            sample_len: 0,
            sample_cursor: 0,
            max_us: 0,
            hook_calls: 0,
            fault_count: 0,
        }
    }
}

impl PluginProfiler {
    fn record_call(&mut self, duration_us: u64) {
        self.samples_us[self.sample_cursor] = duration_us;
        self.sample_cursor = (self.sample_cursor + 1) % self.samples_us.len();
        if self.sample_len < self.samples_us.len() {
            self.sample_len += 1;
        }
        if duration_us > self.max_us {
            self.max_us = duration_us;
        }
        self.hook_calls = self.hook_calls.saturating_add(1);
    }

    fn record_fault(&mut self) {
        self.fault_count = self.fault_count.saturating_add(1);
    }

    fn avg_us(&self) -> f64 {
        if self.sample_len == 0 {
            return 0.0;
        }
        let sum: u64 = self.samples_us[..self.sample_len].iter().copied().sum();
        sum as f64 / self.sample_len as f64
    }

    fn p99_us(&self) -> u64 {
        if self.sample_len == 0 {
            return 0;
        }
        let mut sorted: Vec<u64> = self.samples_us[..self.sample_len].to_vec();
        sorted.sort_unstable();
        let idx = ((self.sample_len * 99).div_ceil(100)).saturating_sub(1);
        sorted[idx.min(sorted.len() - 1)]
    }
}

/// Unified live ResMon snapshot row covering `.wasm`, `.py`, and `.amxx` plugins.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginResmon {
    pub id: String,
    pub version: String,
    pub language: String,
    pub status: String,
    pub enabled: bool,
    pub avg_us_per_tick: f64,
    pub p99_us_per_tick: u64,
    pub max_us: u64,
    pub fuel_used: u64,
    pub memory_bytes: usize,
    pub hook_calls: u64,
    pub fault_count: u64,
    pub source_path: Option<String>,
}

struct ServerTimer {
    #[allow(dead_code)]
    id: u32,
    local_id: u32,
    mod_id: String,
    due_secs: f64,
    interval_secs: Option<f64>,
    cb_id: i32,
    arg: i32,
}

struct HostedMod {
    package: LoadedPackage,
    binary_sha256: String,
    display_language: String,
    instance: Option<Arc<Mutex<Box<dyn ModInstance>>>>,
    status: ModStatus,
    storage_cache: BTreeMap<String, String>,
    registered_commands: BTreeSet<String>,
    total_fuel_used: u64,
    last_memory_bytes: usize,
    profiler: PluginProfiler,
}

/// Summary row for `mod_list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModInfo {
    pub id: String,
    pub version: String,
    pub status: ModStatus,
    pub total_fuel_used: u64,
}

struct ServerModHostCore {
    runtime: Box<dyn ModRuntime>,
    python_runtime: Option<Arc<dyn PythonModRuntime>>,
    mods: BTreeMap<String, HostedMod>,
    load_order: Vec<String>,
    hooks: HookTable,
    hook_mask: Arc<AtomicU64>,
    timers: Vec<ServerTimer>,
    next_timer_id: u32,
    storage: Box<dyn ConfigStorage + Send>,
    mods_dir: Option<PathBuf>,
    configs_dir: Option<PathBuf>,
    custom_usermsgs: BTreeSet<String>,
    pending_client_requests: Vec<(u8, u8, u32)>,
    pending_custom_weapons: Vec<CustomWeaponSpec>,
    services: SharedPlatformServices,
    webhooks: WebhookClient,
    rpc_side_effects: Arc<Mutex<Vec<(String, ModCallOutcome)>>>,
    wasi_logs: Vec<(String, String)>,
    hook_depth: Arc<AtomicU8>,
    amxx: Option<Arc<Mutex<AmxxRuntime>>>,
    has_amxx: Arc<AtomicBool>,
    amxx_bridge: Arc<Mutex<AmxxInterceptBridge>>,
    #[cfg(not(target_arch = "wasm32"))]
    py_watch: BTreeMap<String, (PathBuf, Option<std::time::SystemTime>, u64)>,
    #[cfg(not(target_arch = "wasm32"))]
    last_autoreload_poll_secs: Option<f64>,
    faults: FaultDumpStore,
    /// Latest live engine snapshot captured by the host so synchronous `rpc_call`, external
    /// events, and hot-loaded `call_init` never see an empty `EngineSnapshot::default()`.
    latest_snapshot: EngineSnapshot,
    /// Monotonic deterministic SplitMix64 counter generating distinct non-zero per-call PRNG
    /// seeds for live WASM/Python execution and exact offline fault replay.
    rng_counter: u64,
    last_persisted_nvault_rev: u64,
    last_persisted_leaderboard_rev: u64,
    /// Server-exec ban list (`banid`/`removeid`/`addip`/`removeip`) enforced in `client_connect`.
    ban_list: cs_engine::BanList,
}

impl ServerModHostCore {
    fn sync_hook_mask(&self) {
        let mask = self.hooks.low_hook_mask_where(|mod_id| {
            self.mods
                .get(mod_id)
                .is_some_and(|m| m.status == ModStatus::Active)
        });
        self.hook_mask.store(mask, Ordering::Release);
    }

    fn next_call_rng_seed(&mut self) -> u64 {
        self.rng_counter = self.rng_counter.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.rng_counter;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let out = z ^ (z >> 31);
        if out == 0 { DEFAULT_RNG_SEED } else { out }
    }

    fn persist_shared_services(&mut self) {
        let (nv_payload, lb_payload) = {
            let svc = self.services.lock();
            let nv_rev = svc.nvault.revision();
            let lb_rev = svc.leaderboards.revision();
            let nv =
                (nv_rev != self.last_persisted_nvault_rev).then(|| (nv_rev, svc.nvault.to_json()));
            let lb = (lb_rev != self.last_persisted_leaderboard_rev)
                .then(|| (lb_rev, svc.leaderboards.to_json()));
            (nv, lb)
        };
        if let Some((rev, json)) = nv_payload
            && self.storage.save(NVAULT_STORAGE_KEY, &json).is_ok()
        {
            self.last_persisted_nvault_rev = rev;
        }
        if let Some((rev, json)) = lb_payload
            && self.storage.save(LEADERBOARD_STORAGE_KEY, &json).is_ok()
        {
            self.last_persisted_leaderboard_rev = rev;
        }
    }
}

impl Drop for ServerModHostCore {
    fn drop(&mut self) {
        self.persist_shared_services();
    }
}

fn refresh_snapshot_services(snap: &mut EngineSnapshot, services: &SharedPlatformServices) {
    let svc = services.lock();
    for client in &mut snap.clients {
        client.admin_flags = svc.admins.player_flags(client.slot).bits();
        client.lang = svc.lang.player_lang(Some(client.slot)).to_string();
    }
}

struct HostRpcDispatcher {
    core: Arc<Mutex<ServerModHostCore>>,
    services: SharedPlatformServices,
    side_effects: Arc<Mutex<Vec<(String, ModCallOutcome)>>>,
}

impl RpcDispatcher for HostRpcDispatcher {
    fn call_rpc(&self, fn_name: &str, args: &[RpcValue]) -> Option<RpcValue> {
        let entry = {
            let svc = self.services.lock();
            svc.rpc.resolve_fn(fn_name).cloned()?
        };
        if entry.runtime == PluginRuntimeKind::Host {
            let svc = self.services.lock();
            return svc.rpc.call_host_fn(fn_name, args);
        }
        if entry.runtime == PluginRuntimeKind::Amxx {
            let amxx_arc = {
                let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                core.amxx.clone()
            }?;
            let Ok(mut amxx) = amxx_arc.try_lock() else {
                return None;
            };
            return amxx.invoke_registered_native_pure(
                entry.owner_index,
                &entry.callback_name,
                args,
            );
        }
        if !matches!(
            entry.runtime,
            PluginRuntimeKind::Wasm | PluginRuntimeKind::Python
        ) {
            return None;
        }
        let (inst_arc, storage, fuel_budget, mut snap, call_rng_seed) = {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            let snap = core.latest_snapshot.clone();
            let seed = core.next_call_rng_seed();
            let m = core.mods.get(&entry.owner_id)?;
            if m.status != ModStatus::Active {
                return None;
            }
            (
                m.instance.clone()?,
                m.storage_cache.clone(),
                m.package.manifest.fuel_per_frame,
                snap,
                seed,
            )
        };
        refresh_snapshot_services(&mut snap, &self.services);

        // Guard against self-reentrant RPC calls without deadlocking.
        let Ok(mut inst) = inst_arc.try_lock() else {
            return None;
        };

        let mut ev = ActiveEvent::default();
        let mut i32_cursor = 0usize;
        let mut f32_cursor = 0usize;
        let mut str_cursor = 0usize;
        for v in args {
            match v {
                RpcValue::Int(n) => {
                    if i32_cursor < ev.i32_args.len() {
                        ev.i32_args[i32_cursor] = *n;
                        i32_cursor += 1;
                    }
                }
                RpcValue::Float(f) => {
                    if f32_cursor < ev.f32_args.len() {
                        ev.f32_args[f32_cursor] = *f;
                        f32_cursor += 1;
                    }
                }
                RpcValue::Str(s) => {
                    if str_cursor < ev.str_args.len() {
                        ev.str_args[str_cursor] = s.clone();
                        str_cursor += 1;
                    }
                }
                RpcValue::Bytes(b) => {
                    ev.payload = b.clone();
                }
            }
        }
        let ctx = ModExecContext {
            snapshot: &snap,
            event: &ev,
            storage: &storage,
            fuel_budget,
        };
        inst.set_rng_seed(call_rng_seed);
        let timer = PerfTimer::start();
        let call_res = catch_mod_call(|| inst.call_rpc(entry.callback_id, &ctx));
        let elapsed_us = timer.elapsed_us();
        let mem_bytes = inst.memory_bytes();
        drop(inst);
        let (rc, outcome) = match call_res {
            Ok(v) => v,
            Err(err) => {
                let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                record_and_fault_mod_core(
                    &mut core,
                    &entry.owner_id,
                    InvocationTrigger::Rpc {
                        cb_id: entry.callback_id,
                        fn_name: fn_name.to_string(),
                    },
                    &ev,
                    &snap,
                    &storage,
                    fuel_budget,
                    call_rng_seed,
                    err.to_string(),
                );
                return None;
            }
        };
        {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = core.mods.get_mut(&entry.owner_id) {
                m.profiler.record_call(elapsed_us);
                m.last_memory_bytes = mem_bytes;
            }
            core.persist_shared_services();
        }
        let ret = match outcome.rpc_return_str.clone() {
            Some(s) => RpcValue::Str(s),
            None => RpcValue::Int(rc),
        };
        let mut se = self.side_effects.lock().unwrap_or_else(|e| e.into_inner());
        se.push((entry.owner_id, outcome));
        Some(ret)
    }
}

/// Bridge handed to [`AmxxRuntime`] so `.amxx` dynamic natives and `ExecuteForward` invoke
/// `.wasm` / `.py` mods hosted by [`ServerModHost`] synchronously without deadlocking.
struct HostAmxxExternalRpc {
    core: Arc<Mutex<ServerModHostCore>>,
    services: SharedPlatformServices,
    side_effects: Arc<Mutex<Vec<(String, ModCallOutcome)>>>,
}

impl AmxxExternalRpc for HostAmxxExternalRpc {
    fn call_external_rpc(&self, fn_name: &str, args: &[RpcValue]) -> Option<RpcValue> {
        let dispatcher = HostRpcDispatcher {
            core: Arc::clone(&self.core),
            services: self.services.clone(),
            side_effects: Arc::clone(&self.side_effects),
        };
        dispatcher.call_rpc(fn_name, args)
    }

    fn emit_external_event(&self, event_name: &str, args: &[RpcValue]) {
        let subs = {
            let svc = self.services.lock();
            svc.rpc.subscribers(event_name)
        };
        if subs.is_empty() {
            return;
        }
        let mut ev = ActiveEvent::default();
        ev.str_args[0] = event_name.to_string();
        let mut i32_cursor = 0usize;
        let mut f32_cursor = 0usize;
        let mut first_str: Option<String> = None;
        for v in args {
            match v {
                RpcValue::Int(n) => {
                    if i32_cursor < ev.i32_args.len() {
                        ev.i32_args[i32_cursor] = *n;
                        i32_cursor += 1;
                    }
                }
                RpcValue::Float(f) => {
                    if f32_cursor < ev.f32_args.len() {
                        ev.f32_args[f32_cursor] = *f;
                        f32_cursor += 1;
                    }
                }
                RpcValue::Str(s) => {
                    if first_str.is_none() {
                        first_str = Some(s.clone());
                    }
                }
                RpcValue::Bytes(b) => {
                    ev.payload = b.clone();
                }
            }
        }
        if let Some(s) = first_str {
            ev.payload = s.as_bytes().to_vec();
            ev.str_args[1] = s;
        }
        let mut snap = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.latest_snapshot.clone()
        };
        refresh_snapshot_services(&mut snap, &self.services);
        for sub in subs {
            if !matches!(
                sub.runtime,
                PluginRuntimeKind::Wasm | PluginRuntimeKind::Python
            ) {
                continue;
            }
            let target = {
                let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                let seed = core.next_call_rng_seed();
                core.mods.get(&sub.owner_id).and_then(|m| {
                    if m.status != ModStatus::Active {
                        return None;
                    }
                    m.instance.clone().map(|inst| {
                        (
                            inst,
                            m.storage_cache.clone(),
                            m.package.manifest.fuel_per_frame,
                            seed,
                        )
                    })
                })
            };
            let Some((inst_arc, storage, fuel_budget, call_rng_seed)) = target else {
                continue;
            };
            let Ok(mut inst) = inst_arc.try_lock() else {
                continue;
            };
            let ctx = ModExecContext {
                snapshot: &snap,
                event: &ev,
                storage: &storage,
                fuel_budget,
            };
            inst.set_rng_seed(call_rng_seed);
            let res = catch_mod_call(|| inst.call_event(sub.callback_id, &ctx));
            drop(inst);
            match res {
                Ok(outcome) => {
                    let mut se = self.side_effects.lock().unwrap_or_else(|e| e.into_inner());
                    se.push((sub.owner_id, outcome));
                    let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                    core.persist_shared_services();
                }
                Err(err) => {
                    let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                    record_and_fault_mod_core(
                        &mut core,
                        &sub.owner_id,
                        InvocationTrigger::RpcEvent {
                            cb_id: sub.callback_id,
                            event_name: event_name.to_string(),
                        },
                        &ev,
                        &snap,
                        &storage,
                        fuel_budget,
                        call_rng_seed,
                        err.to_string(),
                    );
                }
            }
        }
    }
}

/// Coordinates sandboxed server WASM mods, hook chains, timers, storage, shared platform
/// services (`MenuManager`, `LangCatalog`, `AdminRegistry`, `NVaultStore`, `LeaderboardStore`,
/// `RpcBus`), non-blocking webhooks, and client catalogs.
pub struct ServerModHost {
    core: Arc<Mutex<ServerModHostCore>>,
}

impl Default for ServerModHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ServerModHost {
    pub fn new() -> Self {
        Self::with_runtime(
            Box::new(WasmiRuntime::new()),
            Box::new(MemoryStorage::default()),
        )
    }

    pub fn with_runtime(
        runtime: Box<dyn ModRuntime>,
        storage: Box<dyn ConfigStorage + Send>,
    ) -> Self {
        Self::with_runtime_and_services(runtime, storage, SharedPlatformServices::new())
    }

    pub fn with_runtime_and_services(
        runtime: Box<dyn ModRuntime>,
        storage: Box<dyn ConfigStorage + Send>,
        services: SharedPlatformServices,
    ) -> Self {
        let mut faults = FaultDumpStore::new();
        faults.load_from_storage(&*storage);
        let (nv_rev, lb_rev) = {
            let mut svc = services.lock();
            if let Err(err) = load_nvault_store(&*storage, &mut svc.nvault) {
                warn!(%err, "failed to hydrate persisted NVaultStore from storage");
            }
            if let Err(err) = load_leaderboard_store(&*storage, &mut svc.leaderboards) {
                warn!(%err, "failed to hydrate persisted LeaderboardStore from storage");
            }
            (svc.nvault.revision(), svc.leaderboards.revision())
        };
        let core = ServerModHostCore {
            runtime,
            python_runtime: None,
            mods: BTreeMap::new(),
            load_order: Vec::new(),
            hooks: HookTable::default(),
            hook_mask: Arc::new(AtomicU64::new(0)),
            timers: Vec::new(),
            next_timer_id: 1,
            storage,
            mods_dir: None,
            configs_dir: None,
            custom_usermsgs: BTreeSet::new(),
            pending_client_requests: Vec::new(),
            pending_custom_weapons: Vec::new(),
            services,
            webhooks: WebhookClient::new(),
            rpc_side_effects: Arc::new(Mutex::new(Vec::new())),
            wasi_logs: Vec::new(),
            hook_depth: Arc::new(AtomicU8::new(0)),
            amxx: None,
            has_amxx: Arc::new(AtomicBool::new(false)),
            amxx_bridge: Arc::new(Mutex::new(AmxxInterceptBridge::default())),
            #[cfg(not(target_arch = "wasm32"))]
            py_watch: BTreeMap::new(),
            #[cfg(not(target_arch = "wasm32"))]
            last_autoreload_poll_secs: None,
            faults,
            latest_snapshot: EngineSnapshot::default(),
            rng_counter: DEFAULT_RNG_SEED,
            last_persisted_nvault_rev: nv_rev,
            last_persisted_leaderboard_rev: lb_rev,
            ban_list: cs_engine::BanList::default(),
        };
        Self {
            core: Arc::new(Mutex::new(core)),
        }
    }

    /// Registers a pure-Rust Python scripting runtime (`cs-mod-py`) so `.py` plugins can be
    /// discovered, loaded, executed, and hot-reloaded seamlessly alongside `.wasm` and `.amxx`.
    pub fn set_python_runtime(&mut self, runtime: Box<dyn PythonModRuntime>) {
        let rt: Arc<dyn PythonModRuntime> = Arc::from(runtime);
        register_python_replay_runtime(Arc::clone(&rt));
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.python_runtime = Some(rt);
    }

    /// Explicitly permits outbound webhooks to connect to private/loopback/link-local IPs
    /// resolved from `host` (e.g. `"127.0.0.1"` or `"localhost"`), overriding the default
    /// post-DNS SSRF block per server-admin configuration.
    pub fn allow_private_webhook_host(&mut self, host: impl Into<String>) {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.webhooks.allow_private_host(host);
    }

    /// Replaces the server-admin private/loopback webhook host allowlist.
    pub fn set_private_webhook_hosts(&mut self, hosts: Vec<String>) {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.webhooks.set_private_host_allowlist(hosts);
    }

    /// Flushes dirty `NVaultStore` and `LeaderboardStore` state to persistent `ConfigStorage`.
    pub fn flush_persistent_services(&self) {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.persist_shared_services();
    }

    fn hook_mask_arc(&self) -> Arc<AtomicU64> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(&core.hook_mask)
    }

    pub fn has_python_runtime(&self) -> bool {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.python_runtime.is_some()
    }

    pub fn services(&self) -> SharedPlatformServices {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.services.clone()
    }

    pub fn set_mods_dir(&mut self, dir: impl Into<PathBuf>) {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.mods_dir = Some(dir.into());
    }

    /// Sets the root config directory searched by `ServerExec`'s `exec <file>.cfg`.
    pub fn set_configs_dir(&mut self, dir: impl Into<PathBuf>) {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.configs_dir = Some(dir.into());
    }

    /// Returns whether `auth_id` is currently banned in the host's `ServerExec` ban list.
    pub fn is_auth_id_banned(&self, auth_id: &str, now: f64) -> bool {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.ban_list.is_id_banned(auth_id, now)
    }

    /// Returns whether an IPv4 address or peer label is banned in the host's `ServerExec` ban list.
    pub fn is_ip_str_banned(&self, ip_or_peer: &str, now: f64) -> bool {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.ban_list.prune(now);
        let trimmed = ip_or_peer.trim();
        let parsed_v4 = trimmed.parse::<std::net::Ipv4Addr>().ok();
        core.ban_list.ip_bans.iter().any(|b| {
            if let (Some((net, mask)), Some(v4)) = (b.ipv4_net, parsed_v4)
                && (u32::from(v4) & mask) == net
            {
                return true;
            }
            b.pattern == trimmed
        })
    }

    /// Returns whether `mod_id` is currently registered in the Python hot-reload file watcher.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn has_python_watch(&self, mod_id: &str) -> bool {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.py_watch.contains_key(mod_id)
    }

    /// Configures the disk directory (e.g. `logs/mod_faults`) where bounded JSON black-box
    /// crash dumps are written and ring-evicted (`<= 32` dumps).
    pub fn set_fault_dump_dir(&mut self, dir: impl Into<PathBuf>) {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.set_disk_dir(Some(dir.into()));
    }

    /// Returns the configured disk directory for black-box crash dumps, if any.
    pub fn fault_dump_dir(&self) -> Option<PathBuf> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.disk_dir().map(Path::to_path_buf)
    }

    /// Hydrates retained crash dumps from a disk directory (e.g. `logs/mod_faults`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn load_fault_dumps_from_dir(&mut self, dir: &Path) -> Result<usize, String> {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.load_from_dir(dir)
    }

    /// Lists retained black-box fault dump summaries ordered newest-first (`<= 32` entries).
    pub fn list_faults(&self) -> Vec<FaultSummary> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.list_faults()
    }

    /// Serializes [`list_faults`](Self::list_faults) as JSON for `GET /api/mods/faults`.
    pub fn list_faults_json(&self) -> String {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.list_faults_json()
    }

    /// Returns the exact bounded JSON payload for dump `id` (`<id>` or `<id>.json`).
    pub fn get_fault_json(&self, id: &str) -> Option<String> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.get_fault_json(id).map(str::to_string)
    }

    /// Returns a parsed clone of fault dump `id` (`<id>` or `<id>.json`).
    pub fn get_fault(&self, id: &str) -> Option<ModFaultDump> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.get_fault(id).cloned()
    }

    /// Returns the most recently captured [`ModFaultDump`], if any.
    pub fn latest_fault(&self) -> Option<ModFaultDump> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.faults.latest().cloned()
    }

    /// Clears all retained fault dumps from memory, storage, and configured disk directory.
    pub fn clear_faults(&mut self) {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        let ServerModHostCore {
            faults, storage, ..
        } = &mut *core;
        faults.clear(Some(&mut **storage));
    }

    /// Records an externally produced fault dump (e.g. from `.py` or `.amxx` runtimes) into the
    /// unified bounded ring buffer and persistence backend.
    pub fn record_external_fault(&mut self, dump: ModFaultDump) -> FaultSummary {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        let ServerModHostCore {
            faults, storage, ..
        } = &mut *core;
        faults.record(dump, Some(&mut **storage))
    }

    /// Loads `configs/lang/*.toml` + `data/lang/*.txt` and `configs/admins.toml` + `users.ini`
    /// rooted at `base_dir`.
    pub fn load_configs_dir(&mut self, base_dir: impl Into<PathBuf>) -> (usize, usize) {
        let dir = base_dir.into();
        let (services, amxx_opt) = {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.configs_dir = Some(dir.clone());
            (core.services.clone(), core.amxx.clone())
        };
        let lang_dirs = [
            dir.join("configs").join("lang"),
            dir.join("lang"),
            dir.join("data").join("lang"),
            dir.join("addons").join("amxmodx").join("data").join("lang"),
        ];
        if let Some(amxx_arc) = amxx_opt {
            let mut amxx = amxx_arc.lock().unwrap_or_else(|e| e.into_inner());
            for ld in &lang_dirs {
                amxx.add_lang_search_dir(ld);
            }
        }
        let mut svc = services.lock();
        let mut lang_entries = 0usize;
        for ld in &lang_dirs {
            lang_entries += load_lang_dir(&mut svc.lang, ld);
        }
        let admin_entries = load_admins_from_dir(&mut svc.admins, &dir);
        (lang_entries, admin_entries)
    }

    fn ensure_amxx(&self) -> Arc<Mutex<AmxxRuntime>> {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref existing) = core.amxx {
            return Arc::clone(existing);
        }
        let mut rt = AmxxRuntime::with_services(core.services.clone());
        rt.set_external_rpc(Arc::new(HostAmxxExternalRpc {
            core: Arc::clone(&self.core),
            services: core.services.clone(),
            side_effects: Arc::clone(&core.rpc_side_effects),
        }));
        if let Some(ref cfg_dir) = core.configs_dir {
            rt.add_lang_search_dir(cfg_dir.join("configs").join("lang"));
            rt.add_lang_search_dir(cfg_dir.join("lang"));
            rt.add_lang_search_dir(cfg_dir.join("data").join("lang"));
            rt.add_lang_search_dir(
                cfg_dir
                    .join("addons")
                    .join("amxmodx")
                    .join("data")
                    .join("lang"),
            );
        }
        let arc = Arc::new(Mutex::new(rt));
        core.amxx = Some(Arc::clone(&arc));
        {
            let mut bridge = core.amxx_bridge.lock().unwrap_or_else(|e| e.into_inner());
            bridge.amxx = Some(Arc::clone(&arc));
        }
        core.has_amxx.store(true, Ordering::Release);
        arc
    }

    /// Loads one `.amxx` plugin into the unified runtime sharing `SharedPlatformServices`,
    /// `MenuManager`, `LangCatalog`, `AdminRegistry`, `NVaultStore`, `LeaderboardStore`, and `RpcBus`.
    pub fn load_amxx_plugin(
        &mut self,
        name: impl Into<String>,
        bytes: &[u8],
    ) -> Result<usize, cs_amxx::AmxError> {
        let amxx_arc = self.ensure_amxx();
        let mut amxx = amxx_arc.lock().unwrap_or_else(|e| e.into_inner());
        amxx.load_plugin(name, bytes)
    }

    /// Loads a batch of `(name, bytes)` `.amxx` plugins into the unified runtime.
    pub fn load_amxx_plugins(&mut self, plugins: Vec<(String, Vec<u8>)>) {
        if plugins.is_empty() {
            return;
        }
        let amxx_arc = self.ensure_amxx();
        let mut amxx = amxx_arc.lock().unwrap_or_else(|e| e.into_inner());
        amxx.load_plugins(plugins);
    }

    /// Scans `dir` for `.amxx` / `.amx` plugins in lexicographical order and loads them into the
    /// unified runtime.
    pub fn load_amxx_dir(&mut self, dir: &Path) -> Result<usize, String> {
        let entries = std::fs::read_dir(dir)
            .map_err(|e| format!("failed to scan amxx dir `{}`: {e}", dir.display()))?;
        let mut paths = Vec::new();
        for entry in entries {
            let entry =
                entry.map_err(|e| format!("failed to read amxx dir `{}`: {e}", dir.display()))?;
            let path = entry.path();
            let is_amxx = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("amxx") || e.eq_ignore_ascii_case("amx"));
            if path.is_file() && is_amxx {
                paths.push(path);
            }
        }
        paths.sort();
        let mut batch = Vec::with_capacity(paths.len());
        for path in paths {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("plugin.amxx")
                .to_string();
            let bytes = std::fs::read(&path)
                .map_err(|e| format!("failed to read AMXX plugin `{}`: {e}", path.display()))?;
            batch.push((name, bytes));
        }
        let count = batch.len();
        self.load_amxx_plugins(batch);
        Ok(count)
    }

    /// Parses a `configs/plugins.toml` manifest and loads declared WASM/package mods, `.amxx`
    /// plugins, localization catalogs, and admin registries into this unified [`ServerModHost`].
    /// Returns `(wasm_mods_loaded, amxx_plugins_loaded)`.
    pub fn load_plugins_toml(&mut self, path: &Path) -> Result<(usize, usize), String> {
        let raw = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
        let toml_dir = path.parent().unwrap_or_else(|| Path::new("."));
        let _ = self.load_configs_dir(toml_dir);
        if toml_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("configs"))
            && let Some(parent) = toml_dir.parent()
        {
            let _ = self.load_configs_dir(parent);
        }

        let cfg = parse_plugins_toml(&raw);
        if let Some(ref extra_cfg) = cfg.configs_dir {
            let _ = self.load_configs_dir(resolve_rel(toml_dir, extra_cfg));
        }

        let mut wasm_count = 0usize;
        let mut amxx_count = 0usize;

        if let Some(ref mods_dir) = cfg.mods_dir {
            let resolved = resolve_rel(toml_dir, mods_dir);
            if resolved.is_dir() {
                wasm_count += self
                    .load_dir_skip_gamemodes(&resolved)
                    .map_err(|e| format!("plugins.toml mods_dir `{}`: {e}", resolved.display()))?;
            }
        }
        if let Some(ref amxx_dir) = cfg.amxx_dir {
            let resolved = resolve_rel(toml_dir, amxx_dir);
            if resolved.is_dir() {
                amxx_count += self.load_amxx_dir(&resolved)?;
            }
        }

        // Track paths mapped from `[native].enabled` so we deduplicate with explicit `mods = [...]`
        // entries and degrade gracefully when optional native bundles aren't staged next to an
        // isolated imported `configs/plugins.toml`.
        let native_mapped: BTreeSet<String> = cfg
            .native_enabled
            .iter()
            .map(|n| crate::amxx_import::native_mod_rel_path(n))
            .collect();
        let mut combined_entries: Vec<(String, bool)> = Vec::new();
        let mut seen_entries: BTreeSet<String> = BTreeSet::new();
        for entry_path in cfg.mod_entries {
            let is_native = native_mapped.contains(&entry_path);
            if seen_entries.insert(entry_path.clone()) {
                combined_entries.push((entry_path, is_native));
            }
        }
        for native_name in cfg.native_enabled {
            let mapped = crate::amxx_import::native_mod_rel_path(&native_name);
            if seen_entries.insert(mapped.clone()) {
                combined_entries.push((mapped, true));
            }
        }

        let py_enabled = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.python_runtime.is_some()
        };

        for (entry_path, is_native) in combined_entries {
            let p = resolve_rel(toml_dir, &entry_path);
            if !p.exists() && is_native {
                warn!(
                    path = %p.display(),
                    entry = %entry_path,
                    "native mod enabled in plugins.toml is not present on disk; skipping"
                );
                continue;
            }
            if p.is_file()
                && p.extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("py"))
            {
                if !py_enabled && is_native {
                    warn!(
                        path = %p.display(),
                        "native Python mod enabled in plugins.toml skipped (Python runtime not attached)"
                    );
                    continue;
                }
                self.load_python_file(&p)?;
                wasm_count += 1;
                continue;
            }
            if p.is_dir() && !p.join("mod.toml").is_file() && p.join("main.py").is_file() {
                if !py_enabled && is_native {
                    warn!(
                        path = %p.display(),
                        "native Python mod enabled in plugins.toml skipped (Python runtime not attached)"
                    );
                    continue;
                }
                self.load_python_file(&p.join("main.py"))?;
                wasm_count += 1;
                continue;
            }
            let pkg = if p.is_dir() {
                crate::package::load_package_dir(&p).map_err(|e| e.to_string())?
            } else {
                let bytes = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
                crate::package::load_package_csmod(&bytes, Some(p)).map_err(|e| e.to_string())?
            };
            self.load_package(pkg)?;
            wasm_count += 1;
        }

        for entry_path in cfg.amxx_entries {
            let p = resolve_rel(toml_dir, &entry_path);
            let bytes = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("plugin.amxx")
                .to_string();
            self.load_amxx_plugin(name, &bytes)
                .map_err(|e| format!("failed to load AMXX plugin `{}`: {e}", p.display()))?;
            amxx_count += 1;
        }

        Ok((wasm_count, amxx_count))
    }

    pub fn has_amxx(&self) -> bool {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.amxx.is_some()
    }

    pub fn amxx_plugin_count(&self) -> usize {
        let amxx_opt = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.amxx.clone()
        };
        amxx_opt.map_or(0, |a| {
            a.lock().unwrap_or_else(|e| e.into_inner()).plugin_count()
        })
    }

    pub fn amxx_server_prints(&self) -> Vec<String> {
        let amxx_opt = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.amxx.clone()
        };
        amxx_opt.map_or_else(Vec::new, |a| {
            a.lock()
                .unwrap_or_else(|e| e.into_inner())
                .state
                .server_prints()
                .to_vec()
        })
    }

    pub fn amxx_runtime(&self) -> Option<Arc<Mutex<AmxxRuntime>>> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.amxx.clone()
    }

    /// Returns all bundled VFS assets across currently active mod packages so servers can mount
    /// them into [`cs_vfs::Vfs`].
    #[allow(clippy::type_complexity)]
    pub fn loaded_mod_assets(&self) -> Vec<(String, Vec<(String, Vec<u8>)>)> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for id in &core.load_order {
            if let Some(m) = core.mods.get(id)
                && !m.package.assets.is_empty()
            {
                let entries = m
                    .package
                    .assets
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                out.push((m.package.manifest.id.clone(), entries));
            }
        }
        out
    }

    /// Drains captured WASI `stdout`/`stderr` log lines `(mod_id, line)`.
    pub fn take_wasi_logs(&mut self) -> Vec<(String, String)> {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut core.wasi_logs)
    }

    /// Discovers and loads all mods from `mods_dir` in dependency order (both WASM packages and
    /// standalone Python `*.py` / `<dir>/main.py` plugins when a Python runtime is attached).
    pub fn load_dir(&mut self, mods_dir: impl Into<PathBuf>) -> Result<usize, PackageError> {
        self.load_dir_inner(mods_dir.into(), false)
    }

    fn load_dir_skip_gamemodes(&mut self, mods_dir: &Path) -> Result<usize, PackageError> {
        self.load_dir_inner(mods_dir.to_path_buf(), true)
    }

    fn load_dir_inner(
        &mut self,
        dir: PathBuf,
        skip_gamemodes: bool,
    ) -> Result<usize, PackageError> {
        let py_enabled = {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.mods_dir = Some(dir.clone());
            core.python_runtime.is_some()
        };
        let packages: Vec<LoadedPackage> = discover_packages(&dir)?
            .into_iter()
            .filter(|pkg| {
                if !skip_gamemodes {
                    return true;
                }
                !pkg.source_path.as_ref().is_some_and(|p| {
                    p.strip_prefix(&dir).ok().is_some_and(|rel| {
                        rel.components().any(|c| {
                            c.as_os_str()
                                .to_str()
                                .is_some_and(|s| s.eq_ignore_ascii_case("gamemodes"))
                        })
                    })
                })
            })
            .collect();
        let mut count = 0usize;
        for pkg in packages {
            if let Err(err) = self.load_package(pkg) {
                warn!("failed to load mod package: {err}");
            } else {
                count += 1;
            }
        }
        if py_enabled && dir.is_dir() {
            let mut py_paths = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let p = entry.path();
                    if p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("py"))
                    {
                        py_paths.push(p);
                    } else if p.is_dir()
                        && !p.join("mod.toml").is_file()
                        && p.join("main.py").is_file()
                    {
                        py_paths.push(p.join("main.py"));
                    }
                }
            }
            py_paths.sort();
            for py_path in py_paths {
                match self.load_python_file(&py_path) {
                    Ok(_) => count += 1,
                    Err(err) => warn!(path = %py_path.display(), %err, "failed to load Python mod"),
                }
            }
        }
        Ok(count)
    }

    /// Loads or hot-reloads a standalone Python 3 script directly from source text while
    /// preserving any persisted `mod.storage`.
    ///
    /// Syntax and metadata are validated BEFORE replacing any previously running instance, so a
    /// broken edit leaves the previous live plugin intact.
    pub fn load_python_source(
        &mut self,
        mod_id_fallback: &str,
        file_name: &str,
        source: &str,
        source_path: Option<PathBuf>,
    ) -> Result<String, String> {
        let manifest = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            let py_rt = core
                .python_runtime
                .as_ref()
                .ok_or_else(|| "Python mod runtime is not enabled on ServerModHost".to_string())?;
            py_rt.synthesize_manifest(mod_id_fallback, file_name, source)?
        };
        let id = manifest.id.clone();
        let pkg = LoadedPackage {
            manifest,
            source_path,
            server_wasm: Some(source.as_bytes().to_vec()),
            client_wasm: None,
            client_bundle: None,
            assets: BTreeMap::new(),
        };
        self.load_package(pkg)?;
        Ok(id)
    }

    /// Reads and loads (or hot-reloads) a `.py` script from disk, synthesizing its manifest from
    /// `@mod.info(...)` (or using an adjacent `mod.toml` when loading `<dir>/main.py`).
    pub fn load_python_file(&mut self, path: &Path) -> Result<String, String> {
        let file_name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("plugin.py");
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("py_plugin");
        let fallback_id = if stem.eq_ignore_ascii_case("main") {
            path.parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("py_plugin")
        } else {
            stem
        };
        let source = std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read Python mod `{}`: {e}", path.display()))?;
        if stem.eq_ignore_ascii_case("main")
            && let Some(parent) = path.parent()
            && parent.join("mod.toml").is_file()
        {
            let pkg = crate::package::load_package_dir(parent).map_err(|e| e.to_string())?;
            let id = pkg.manifest.id.clone();
            // Validate syntax before replacing the running instance.
            {
                let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                let py_rt = core.python_runtime.as_ref().ok_or_else(|| {
                    "Python mod runtime is not enabled on ServerModHost".to_string()
                })?;
                let _ = py_rt.synthesize_manifest(&id, file_name, &source)?;
            }
            self.load_package(pkg)?;
            return Ok(id);
        }
        self.load_python_source(fallback_id, file_name, &source, Some(path.to_path_buf()))
    }

    fn make_rpc_dispatcher(&self) -> Arc<dyn RpcDispatcher> {
        let (services, side_effects) = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            (core.services.clone(), Arc::clone(&core.rpc_side_effects))
        };
        Arc::new(HostRpcDispatcher {
            core: Arc::clone(&self.core),
            services,
            side_effects,
        })
    }

    /// Loads or replaces a single mod package (`cs_mod_init` runs immediately).
    pub fn load_package(&mut self, pkg: LoadedPackage) -> Result<(), String> {
        let id = pkg.manifest.id.clone();
        let is_py = is_python_manifest(&pkg.manifest);
        let rpc_dispatcher = self.make_rpc_dispatcher();

        // Compile/instantiate before tearing down any existing live instance so broken reloads
        // cannot knock out an active plugin.
        let mut instance = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            match &pkg.server_wasm {
                Some(payload) => {
                    let mut boxed = if is_py {
                        let py_rt = core.python_runtime.as_ref().ok_or_else(|| {
                            format!("cannot load Python mod `{id}`: Python runtime is not enabled")
                        })?;
                        py_rt
                            .instantiate(
                                &id,
                                payload,
                                pkg.manifest.permissions,
                                pkg.manifest.max_memory_bytes,
                            )
                            .map_err(|e| e.to_string())?
                    } else {
                        core.runtime
                            .instantiate(
                                &id,
                                payload,
                                pkg.manifest.permissions,
                                pkg.manifest.max_memory_bytes,
                            )
                            .map_err(|e| e.to_string())?
                    };
                    boxed.configure_v2(
                        core.services.clone(),
                        pkg.manifest.http_hosts.clone(),
                        Some(Arc::clone(&rpc_dispatcher)),
                    );
                    Some(boxed)
                }
                None => None,
            }
        };

        self.unload_mod(&id);

        let (storage_cache, services, mut init_snap, init_rng_seed) = {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            for um in &pkg.manifest.custom_usermsgs {
                core.custom_usermsgs.insert(um.clone());
            }

            let mut storage_cache = BTreeMap::new();
            let index_key = format!("mod:{id}:__keys");
            if let Some(key_list) = core.storage.load(&index_key) {
                for k in key_list.lines().filter(|l| !l.is_empty()) {
                    let full = format!("mod:{id}:{k}");
                    if let Some(val) = core.storage.load(&full) {
                        storage_cache.insert(k.to_string(), val);
                    }
                }
            }
            let snap = core.latest_snapshot.clone();
            let seed = core.next_call_rng_seed();
            (storage_cache, core.services.clone(), snap, seed)
        };
        refresh_snapshot_services(&mut init_snap, &services);

        let binary_sha256 = plugin_sha256_hex(pkg.server_wasm.as_deref());
        let display_language = detect_display_language(&pkg);
        let mut init_outcome = ModCallOutcome::default();
        let mut init_profiler = PluginProfiler::default();
        let mut init_mem_bytes = instance.as_ref().map_or(0, |i| i.memory_bytes());

        if let Some(ref mut inst) = instance {
            let mut ev = ActiveEvent::default();
            ev.str_args[0] = init_snap.map_name.clone();
            let fuel_budget = pkg.manifest.fuel_per_frame;
            let ctx = ModExecContext {
                snapshot: &init_snap,
                event: &ev,
                storage: &storage_cache,
                fuel_budget,
            };
            inst.set_rng_seed(init_rng_seed);
            let timer = PerfTimer::start();
            match catch_mod_call(|| inst.call_init(&ctx)) {
                Ok(out) => {
                    init_profiler.record_call(timer.elapsed_us());
                    init_mem_bytes = inst.memory_bytes();
                    init_outcome = out;
                }
                Err(err) => {
                    let msg = err.to_string();
                    let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                    let storage_snap = storage_cache.clone();
                    init_profiler.record_call(timer.elapsed_us());
                    core.mods.insert(
                        id.clone(),
                        HostedMod {
                            package: pkg,
                            binary_sha256,
                            display_language,
                            instance: None,
                            status: ModStatus::Faulted(msg.clone()),
                            storage_cache,
                            registered_commands: BTreeSet::new(),
                            total_fuel_used: 0,
                            last_memory_bytes: init_mem_bytes,
                            profiler: init_profiler,
                        },
                    );
                    core.load_order.push(id.clone());
                    record_and_fault_mod_core(
                        &mut core,
                        &id,
                        InvocationTrigger::Init,
                        &ev,
                        &init_snap,
                        &storage_snap,
                        fuel_budget,
                        init_rng_seed,
                        msg.clone(),
                    );
                    return Err(msg);
                }
            }
        }

        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        for h in &init_outcome.hooks_registered {
            core.hooks.register(&id, h.hook, h.phase, h.priority);
        }
        let mut registered_commands = BTreeSet::new();
        for op in &init_outcome.ops {
            match op {
                EngineOp::RegisterCommand { name } => {
                    registered_commands.insert(name.clone());
                }
                EngineOp::RegisterCustomWeapon(spec) => {
                    core.pending_custom_weapons.push(spec.clone());
                }
                _ => {}
            }
        }
        for line in &init_outcome.wasi_logs {
            core.wasi_logs.push((id.clone(), line.clone()));
        }

        #[cfg(not(target_arch = "wasm32"))]
        if is_py && let Some(py_path) = resolve_python_watch_path(&pkg) {
            let (mtime, len) = py_file_stamp(&py_path);
            core.py_watch.insert(id.clone(), (py_path, mtime, len));
        }

        let _ = services;
        core.mods.insert(
            id.clone(),
            HostedMod {
                package: pkg,
                binary_sha256,
                display_language,
                instance: instance.map(|i| Arc::new(Mutex::new(i))),
                status: ModStatus::Active,
                storage_cache,
                registered_commands,
                total_fuel_used: init_outcome.fuel_used,
                last_memory_bytes: init_mem_bytes,
                profiler: init_profiler,
            },
        );
        core.load_order.push(id.clone());
        core.sync_hook_mask();
        schedule_timers_core(&mut core, &id, 0.0, &init_outcome);
        persist_storage_writes_core(&mut core, &id, &init_outcome.storage_writes);
        core.persist_shared_services();
        Ok(())
    }

    /// Pauses an active mod (WASM, Python, or AMXX) without losing its loaded state.
    pub fn pause_mod(&mut self, mod_id: &str) -> bool {
        let amxx_opt = {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = core.mods.get_mut(mod_id) {
                if m.status == ModStatus::Active {
                    m.status = ModStatus::Paused;
                    core.sync_hook_mask();
                    return true;
                }
                return false;
            }
            core.amxx.clone()
        };
        amxx_opt.is_some_and(|a| {
            a.lock()
                .unwrap_or_else(|e| e.into_inner())
                .pause_plugin(mod_id)
        })
    }

    /// Resumes a paused mod (WASM, Python, or AMXX).
    pub fn unpause_mod(&mut self, mod_id: &str) -> bool {
        let amxx_opt = {
            let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(m) = core.mods.get_mut(mod_id) {
                if m.status == ModStatus::Paused {
                    m.status = ModStatus::Active;
                    core.sync_hook_mask();
                    return true;
                }
                return false;
            }
            core.amxx.clone()
        };
        amxx_opt.is_some_and(|a| {
            a.lock()
                .unwrap_or_else(|e| e.into_inner())
                .unpause_plugin(mod_id)
        })
    }

    pub fn unload_mod(&mut self, mod_id: &str) -> bool {
        let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.hooks.unregister_mod(mod_id);
        core.sync_hook_mask();
        core.timers.retain(|t| t.mod_id != mod_id);
        core.load_order.retain(|id| id != mod_id);
        #[cfg(not(target_arch = "wasm32"))]
        core.py_watch.remove(mod_id);
        {
            let mut svc = core.services.lock();
            svc.menus.clear_owner(mod_id);
            svc.rpc.unregister_owner(mod_id);
        }
        if let Some(m) = core.mods.get_mut(mod_id) {
            m.instance = None;
            m.status = ModStatus::Unloaded;
            true
        } else {
            false
        }
    }

    /// Hot-reloads one mod from disk (`source_path` or `<mods_dir>/<id>`).
    pub fn reload_mod(&mut self, mod_id: &str) -> Result<(), String> {
        let src = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.mods
                .get(mod_id)
                .and_then(|m| m.package.source_path.clone())
                .or_else(|| core.mods_dir.as_ref().map(|d| d.join(mod_id)))
                .ok_or_else(|| format!("unknown source path for mod `{mod_id}`"))?
        };

        if src.is_file()
            && src
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("py"))
        {
            return self.load_python_file(&src).map(|_| ());
        }
        if src.is_dir() && !src.join("mod.toml").is_file() && src.join("main.py").is_file() {
            return self.load_python_file(&src.join("main.py")).map(|_| ());
        }

        let pkg = if src.is_dir() {
            crate::package::load_package_dir(&src).map_err(|e| e.to_string())?
        } else {
            let bytes = std::fs::read(&src).map_err(|e| format!("{}: {e}", src.display()))?;
            crate::package::load_package_csmod(&bytes, Some(src)).map_err(|e| e.to_string())?
        };
        self.load_package(pkg)
    }

    /// Hot-reloads every currently loaded mod that has a known disk source path.
    pub fn reload_all_mods(&mut self) -> Vec<(String, Result<(), String>)> {
        let ids: Vec<String> = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.load_order.clone()
        };
        let mut results = Vec::with_capacity(ids.len());
        for id in ids {
            let res = self.reload_mod(&id);
            results.push((id, res));
        }
        results
    }

    /// Hot-reloads any Python script mod backed by `path` (or loads it if newly created).
    pub fn reload_by_source_path(&mut self, path: &Path) -> Result<Option<String>, String> {
        let is_py = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("py"));
        if !is_py {
            return Ok(None);
        }
        let id = self.load_python_file(path)?;
        Ok(Some(id))
    }

    /// Re-reads `configs/lang/*.toml` and `configs/admins.toml` from the configured base dir.
    pub fn reload_configs(&mut self) -> (usize, usize) {
        let dir = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            core.configs_dir
                .clone()
                .unwrap_or_else(|| PathBuf::from("."))
        };
        self.load_configs_dir(dir)
    }

    pub fn mods_dir(&self) -> Option<PathBuf> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.mods_dir.clone()
    }

    pub fn configs_dir(&self) -> Option<PathBuf> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.configs_dir.clone()
    }

    /// Polls watched `.py` plugin files for `mtime`/size changes (at most once per `1.0 s` unless
    /// `force == true`) and hot-reloads any modified scripts while preserving `mod.storage`.
    pub fn poll_autoreload(
        &mut self,
        now_secs: f64,
        force: bool,
    ) -> Vec<(String, Result<(), String>)> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (now_secs, force);
            Vec::new()
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let changed: Vec<(String, PathBuf)> = {
                let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                if core.py_watch.is_empty() {
                    return Vec::new();
                }
                if !force
                    && let Some(prev) = core.last_autoreload_poll_secs
                    && now_secs >= prev
                    && (now_secs - prev) < 1.0
                {
                    return Vec::new();
                }
                core.last_autoreload_poll_secs = Some(now_secs);
                let mut dirty = Vec::new();
                for (mod_id, (path, last_mtime, last_len)) in &mut core.py_watch {
                    let (mtime, len) = py_file_stamp(path);
                    if mtime != *last_mtime || len != *last_len {
                        *last_mtime = mtime;
                        *last_len = len;
                        dirty.push((mod_id.clone(), path.clone()));
                    }
                }
                dirty
            };
            let mut results = Vec::with_capacity(changed.len());
            for (mod_id, path) in changed {
                let res = self.load_python_file(&path).map(|_| ());
                results.push((mod_id, res));
            }
            results
        }
    }

    pub fn list_mods(&self) -> Vec<ModInfo> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.load_order
            .iter()
            .filter_map(|id| core.mods.get(id))
            .map(|m| ModInfo {
                id: m.package.manifest.id.clone(),
                version: m.package.manifest.version.clone(),
                status: m.status.clone(),
                total_fuel_used: m.total_fuel_used,
            })
            .collect()
    }

    /// Unified ResMon metrics across all loaded `.wasm`, `.py`, and `.amxx` plugins.
    pub fn resmon_snapshot(&self) -> Vec<PluginResmon> {
        let (mut rows, amxx_opt) = {
            let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
            let mut rows = Vec::with_capacity(core.load_order.len());
            for id in &core.load_order {
                let Some(m) = core.mods.get(id) else {
                    continue;
                };
                let mem = m
                    .instance
                    .as_ref()
                    .and_then(|arc| arc.try_lock().ok().map(|i| i.memory_bytes()))
                    .unwrap_or(m.last_memory_bytes);
                rows.push(PluginResmon {
                    id: m.package.manifest.id.clone(),
                    version: m.package.manifest.version.clone(),
                    language: m.display_language.clone(),
                    status: m.status.label(),
                    enabled: m.status == ModStatus::Active,
                    avg_us_per_tick: m.profiler.avg_us(),
                    p99_us_per_tick: m.profiler.p99_us(),
                    max_us: m.profiler.max_us,
                    fuel_used: m.total_fuel_used,
                    memory_bytes: mem,
                    hook_calls: m.profiler.hook_calls,
                    fault_count: m.profiler.fault_count,
                    source_path: m
                        .package
                        .source_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().replace('\\', "/")),
                });
            }
            (rows, core.amxx.clone())
        };
        if let Some(amxx_arc) = amxx_opt {
            let amxx = amxx_arc.lock().unwrap_or_else(|e| e.into_inner());
            for p in amxx.plugin_resmon() {
                let (status_str, enabled) = match p.status {
                    cs_amxx::PluginStatus::Running => ("Active".to_string(), true),
                    cs_amxx::PluginStatus::Paused => ("Paused".to_string(), false),
                    cs_amxx::PluginStatus::Stopped => ("Unloaded".to_string(), false),
                    cs_amxx::PluginStatus::BadLoad(ref err) => (format!("Faulted({err})"), false),
                };
                rows.push(PluginResmon {
                    id: p.name,
                    version: p.version,
                    language: "AMXX".to_string(),
                    status: status_str,
                    enabled,
                    avg_us_per_tick: p.avg_us_per_tick,
                    p99_us_per_tick: p.p99_us_per_tick,
                    max_us: p.max_us,
                    fuel_used: p.fuel_used,
                    memory_bytes: p.memory_bytes,
                    hook_calls: p.hook_calls,
                    fault_count: p.fault_count,
                    source_path: None,
                });
            }
        }
        rows
    }

    /// Formats the unified `mod_list` / `amx_plugins` console table.
    pub fn list_plugins_table(&self) -> String {
        let rows = self.resmon_snapshot();
        if rows.is_empty() {
            return "no mods loaded\n".to_string();
        }
        let mut out = String::new();
        out.push_str(&format!(
            "{:<22} {:<10} {:<9} {:<10} {:>11} {:>8}\n",
            "ID", "LANGUAGE", "VERSION", "STATUS", "AVG us/tick", "MEM KB"
        ));
        for r in &rows {
            let status_short = if r.status.starts_with("Faulted(") {
                "Faulted"
            } else {
                r.status.as_str()
            };
            let mem_kb = r.memory_bytes as f64 / 1024.0;
            out.push_str(&format!(
                "{:<22} {:<10} {:<9} {:<10} {:>11.1} {:>8.1}\n",
                r.id, r.language, r.version, status_short, r.avg_us_per_tick, mem_kb
            ));
        }
        let amxx_n = rows.iter().filter(|r| r.language == "AMXX").count();
        if amxx_n > 0 {
            out.push_str(&format!(
                "{} plugins loaded (amxx plugins loaded: {amxx_n})\n",
                rows.len()
            ));
        } else {
            out.push_str(&format!("{} plugins loaded\n", rows.len()));
        }
        out
    }

    /// Formats the live `mod_stats` (`resmon`) console table sorted descending by CPU time.
    pub fn format_resmon_table(&self) -> String {
        let mut rows = self.resmon_snapshot();
        if rows.is_empty() {
            return "no mods loaded\n".to_string();
        }
        rows.sort_by(|a, b| {
            b.avg_us_per_tick
                .total_cmp(&a.avg_us_per_tick)
                .then_with(|| b.max_us.cmp(&a.max_us))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut out = String::new();
        out.push_str(&format!(
            "{:<22} {:<10} {:>8} {:>8} {:>8} {:>10} {:>8} {:>7} {:>6} {}\n",
            "PLUGIN",
            "LANG",
            "AVG us",
            "P99 us",
            "MAX us",
            "FUEL",
            "MEM KB",
            "CALLS",
            "FAULTS",
            "STATUS"
        ));
        for r in &rows {
            let mem_kb = r.memory_bytes as f64 / 1024.0;
            out.push_str(&format!(
                "{:<22} {:<10} {:>8.1} {:>8} {:>8} {:>10} {:>8.1} {:>7} {:>6} {}\n",
                r.id,
                r.language,
                r.avg_us_per_tick,
                r.p99_us_per_tick,
                r.max_us,
                r.fuel_used,
                mem_kb,
                r.hook_calls,
                r.fault_count,
                r.status
            ));
        }
        out
    }

    pub fn declared_custom_usermsgs(&self) -> Vec<String> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        core.custom_usermsgs.iter().cloned().collect()
    }

    /// Ordered client-downloadable mod packages (having client WASM and/or assets).
    pub fn client_catalog(&self) -> Vec<(ClientModEntry, Vec<u8>)> {
        let core = self.core.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        for id in &core.load_order {
            let Some(m) = core.mods.get(id) else {
                continue;
            };
            if m.status != ModStatus::Active {
                continue;
            }
            if let Some((ref bundle, ref sha)) = m.package.client_bundle {
                out.push((
                    ClientModEntry {
                        id: m.package.manifest.id.clone(),
                        version: m.package.manifest.version.clone(),
                        sha256_hex: sha.clone(),
                        byte_len: bundle.len() as u32,
                        permissions_mask: m.package.manifest.permissions.bits(),
                    },
                    bundle.clone(),
                ));
            }
        }
        out
    }

    /// Dispatches a hook chain (`HookId`, `HookPhase`), replaying queued `EngineOp`s cleanly.
    pub fn dispatch_hook(
        &mut self,
        eng: &mut EngineApi<'_>,
        hook: HookId,
        phase: HookPhase,
        event: &ActiveEvent,
    ) -> HookDispatchResult {
        dispatch_hook_core(&self.core, None, eng, hook, phase, event)
    }

    pub fn dispatch_hook_with_game(
        &mut self,
        game: Option<&mut GameState>,
        eng: &mut EngineApi<'_>,
        hook: HookId,
        phase: HookPhase,
        event: &ActiveEvent,
    ) -> HookDispatchResult {
        dispatch_hook_core(&self.core, game, eng, hook, phase, event)
    }

    pub fn tick_timers(&mut self, eng: &mut EngineApi<'_>) {
        tick_timers_core(&self.core, None, eng);
    }

    pub fn tick_timers_with_game(&mut self, game: Option<&mut GameState>, eng: &mut EngineApi<'_>) {
        tick_timers_core(&self.core, game, eng);
    }

    pub fn poll_webhooks_with_game(
        &mut self,
        game: Option<&mut GameState>,
        eng: &mut EngineApi<'_>,
    ) {
        poll_webhooks_core(&self.core, game, eng);
    }

    fn core_arc(&self) -> Arc<Mutex<ServerModHostCore>> {
        Arc::clone(&self.core)
    }
}

fn persist_storage_writes_core(
    core: &mut ServerModHostCore,
    mod_id: &str,
    writes: &[(String, Option<String>)],
) {
    if writes.is_empty() {
        return;
    }
    let Some(m) = core.mods.get_mut(mod_id) else {
        return;
    };
    for (k, val_opt) in writes {
        if !is_safe_storage_subkey(k) {
            continue;
        }
        let full = format!("mod:{mod_id}:{k}");
        match val_opt {
            Some(v) => {
                m.storage_cache.insert(k.clone(), v.clone());
                let _ = core.storage.save(&full, v);
            }
            None => {
                m.storage_cache.remove(k);
                let _ = core.storage.remove(&full);
            }
        }
    }
    let index_val: String = m
        .storage_cache
        .keys()
        .cloned()
        .collect::<Vec<_>>()
        .join("\n");
    let _ = core
        .storage
        .save(&format!("mod:{mod_id}:__keys"), &index_val);
}

fn schedule_timers_core(
    core: &mut ServerModHostCore,
    mod_id: &str,
    now_secs: f64,
    out: &ModCallOutcome,
) {
    if !out.cancel_timers.is_empty() {
        core.timers
            .retain(|t| !(t.mod_id == mod_id && out.cancel_timers.contains(&t.local_id)));
    }
    for req in &out.timers {
        if out.cancel_timers.contains(&req.local_id) {
            continue;
        }
        if core.timers.len() >= 256 {
            break;
        }
        let delay = (f64::from(req.delay_ms) / 1000.0).max(0.001);
        let id = core.next_timer_id;
        core.next_timer_id = core.next_timer_id.wrapping_add(1).max(1);
        let local_id = if req.local_id != 0 { req.local_id } else { id };
        core.timers.push(ServerTimer {
            id,
            local_id,
            mod_id: mod_id.to_string(),
            due_secs: now_secs + delay,
            interval_secs: req.repeat.then_some(delay),
            cb_id: req.cb_id,
            arg: req.arg,
        });
    }
}

fn fault_mod_core(core: &mut ServerModHostCore, mod_id: &str, reason: String) {
    warn!(mod_id, %reason, "mod faulted; unloading");
    core.hooks.unregister_mod(mod_id);
    core.sync_hook_mask();
    core.timers.retain(|t| t.mod_id != mod_id);
    {
        let mut svc = core.services.lock();
        svc.menus.clear_owner(mod_id);
        svc.rpc.unregister_owner(mod_id);
    }
    if let Some(m) = core.mods.get_mut(mod_id) {
        m.profiler.record_fault();
        m.instance = None;
        m.status = ModStatus::Faulted(reason);
    }
}

#[allow(clippy::too_many_arguments)]
fn record_and_fault_mod_core(
    core: &mut ServerModHostCore,
    mod_id: &str,
    trigger: InvocationTrigger,
    event: &ActiveEvent,
    snapshot: &EngineSnapshot,
    storage_cache: &BTreeMap<String, String>,
    fuel_budget: u64,
    rng_seed: u64,
    reason: String,
) {
    let timestamp_unix_ms = current_timestamp_unix_ms(snapshot.time_secs);
    let (
        version,
        language,
        source_path,
        binary_sha256,
        permissions_mask,
        http_hosts,
        max_memory_bytes,
    ) = match core.mods.get(mod_id) {
        Some(m) => (
            m.package.manifest.version.clone(),
            PluginLanguage::infer_from_entry(
                m.package.manifest.entry_server.as_deref(),
                m.package.server_wasm.is_some(),
            ),
            m.package
                .source_path
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            m.binary_sha256.clone(),
            m.package.manifest.permissions.bits(),
            m.package.manifest.http_hosts.clone(),
            m.package.manifest.max_memory_bytes,
        ),
        None => (
            String::new(),
            PluginLanguage::Unknown,
            None,
            String::new(),
            0,
            Vec::new(),
            cs_mod_api::DEFAULT_MEMORY_BYTES,
        ),
    };

    let fuel_consumed = infer_fuel_consumed(&reason, fuel_budget);
    let stack_trace = format_stack_trace(
        mod_id,
        language,
        &trigger,
        &reason,
        fuel_consumed,
        fuel_budget,
    );
    let dump_id = ModFaultDump::make_dump_id(timestamp_unix_ms, mod_id, &trigger);
    let dump = ModFaultDump {
        schema_version: FAULT_DUMP_SCHEMA_VERSION,
        dump_id,
        timestamp_unix_ms,
        mod_id: mod_id.to_string(),
        version,
        language,
        source_path,
        binary_sha256,
        permissions_mask,
        http_hosts,
        fuel_budget,
        max_memory_bytes,
        trigger,
        event: event.clone(),
        snapshot: snapshot.clone(),
        storage_cache: storage_cache.clone(),
        rng_seed: if rng_seed == 0 {
            DEFAULT_RNG_SEED
        } else {
            rng_seed
        },
        fuel_consumed_before_trap: fuel_consumed,
        error: reason.clone(),
        stack_trace,
        truncated: false,
    };

    let ServerModHostCore {
        faults, storage, ..
    } = &mut *core;
    let _ = faults.record(dump, Some(&mut **storage));
    fault_mod_core(core, mod_id, reason);
}

fn flush_rpc_side_effects_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
) {
    let now_secs = eng.time();
    let queued = {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        let side_effects = {
            let mut se = core
                .rpc_side_effects
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *se)
        };
        if side_effects.is_empty() {
            return;
        }
        let mut ops_out = Vec::new();
        for (callee_id, callee_out) in side_effects {
            if let Some(m) = core.mods.get_mut(&callee_id) {
                m.total_fuel_used = m.total_fuel_used.saturating_add(callee_out.fuel_used);
            }
            for line in &callee_out.wasi_logs {
                if core.wasi_logs.len() < 256 {
                    core.wasi_logs.push((callee_id.clone(), line.clone()));
                }
            }
            persist_storage_writes_core(&mut core, &callee_id, &callee_out.storage_writes);
            schedule_timers_core(&mut core, &callee_id, now_secs, &callee_out);
            if !callee_out.ops.is_empty() {
                ops_out.push((callee_id, callee_out.ops));
            }
        }
        ops_out
    };
    for (callee_id, ops) in queued {
        apply_ops_core(core_arc, game.as_deref_mut(), eng, &callee_id, ops);
    }
}

#[derive(Debug, Clone, Default)]
struct AmxxPlayerCache {
    money: i32,
    team: i32,
    deaths: i32,
    armor: i32,
    active_weapon: i32,
    active_clip: i32,
    active_bpammo: i32,
    has_defuse: bool,
    has_nvg: bool,
    frags: i32,
    model: String,
}

#[derive(Debug, Clone)]
enum PendingAmxxCsOp {
    SetMoney(u8, i32, bool),
    SetTeam(u8, i32),
    SetDeaths(u8, i32, bool),
    GiveItem(u8, String),
    StripWeapons(u8),
    SetArmor(u8, i32, i32),
    SetHealth(u8, f32),
    SetPevHealth(u8, f32),
    SetMaxSpeed(u8, f32),
    RoundRespawn(u8),
    SetWeaponClip(u8, u8, i32),
    SetUserBpammo(u8, u8, i32),
    SetDefuse(u8, bool),
    SetNvg(u8, bool),
    SetModel(u8, String),
    ResetModel(u8),
    SetFrags(u8, i32),
    SetFootsteps(u8, bool),
    SlapUser(u8, i32, bool),
    ResetMaxSpeed(u8),
}

#[derive(Debug, Clone)]
enum PendingAmxxPostHook {
    Spawn(u16, String),
    CsRoundRespawn(u16),
    CsPlayerResetMaxSpeed(u16),
    ItemDeploy(u16, String),
    ItemHolster(u16, String),
    ItemAttachToPlayer(u16, String, u16),
    Killed {
        victim: u16,
        killer: u16,
        killer_slot: Option<u8>,
        victim_slot: u8,
        weapon_id: i32,
        hitgroup: i32,
        team_kill: bool,
    },
}

struct DeferredAmxxCsHooks {
    cache: BTreeMap<u8, AmxxPlayerCache>,
    ops: Vec<PendingAmxxCsOp>,
}

impl AmxxCsHooks for DeferredAmxxCsHooks {
    fn get_user_money(&self, slot: u8) -> i32 {
        self.cache.get(&slot).map_or(0, |c| c.money)
    }
    fn set_user_money(&mut self, slot: u8, _eng: &mut EngineApi<'_>, amount: i32, flash: bool) {
        self.cache.entry(slot).or_default().money = amount.clamp(0, 16_000);
        self.ops
            .push(PendingAmxxCsOp::SetMoney(slot, amount, flash));
    }
    fn get_user_team(&self, slot: u8) -> i32 {
        self.cache.get(&slot).map_or(0, |c| c.team)
    }
    fn set_user_team(&mut self, slot: u8, _eng: &mut EngineApi<'_>, team: i32) {
        self.cache.entry(slot).or_default().team = team;
        self.ops.push(PendingAmxxCsOp::SetTeam(slot, team));
    }
    fn get_user_deaths(&self, slot: u8) -> i32 {
        self.cache.get(&slot).map_or(0, |c| c.deaths)
    }
    fn set_user_deaths(
        &mut self,
        slot: u8,
        _eng: &mut EngineApi<'_>,
        deaths: i32,
        scoreboard: bool,
    ) {
        self.cache.entry(slot).or_default().deaths = deaths;
        self.ops
            .push(PendingAmxxCsOp::SetDeaths(slot, deaths, scoreboard));
    }
    fn give_item(&mut self, slot: u8, _eng: &mut EngineApi<'_>, item: &str) -> bool {
        self.ops
            .push(PendingAmxxCsOp::GiveItem(slot, item.to_string()));
        true
    }
    fn strip_user_weapons(&mut self, slot: u8, _eng: &mut EngineApi<'_>) {
        self.ops.push(PendingAmxxCsOp::StripWeapons(slot));
    }
    fn get_user_armor(&self, slot: u8, _eng: &EngineApi<'_>) -> i32 {
        self.cache.get(&slot).map_or(0, |c| c.armor)
    }
    fn set_user_armor(&mut self, slot: u8, _eng: &mut EngineApi<'_>, armor: i32, armor_type: i32) {
        self.cache.entry(slot).or_default().armor = armor.clamp(0, 999);
        self.ops
            .push(PendingAmxxCsOp::SetArmor(slot, armor, armor_type));
    }
    fn set_user_health(&mut self, slot: u8, _eng: &mut EngineApi<'_>, hp: f32) -> bool {
        self.ops.push(PendingAmxxCsOp::SetHealth(slot, hp));
        true
    }
    fn set_pev_health(&mut self, slot: u8, _eng: &mut EngineApi<'_>, hp: f32) -> bool {
        self.ops.push(PendingAmxxCsOp::SetPevHealth(slot, hp));
        true
    }
    fn set_user_maxspeed(&mut self, slot: u8, _eng: &mut EngineApi<'_>, speed: f32) -> bool {
        self.ops.push(PendingAmxxCsOp::SetMaxSpeed(slot, speed));
        true
    }
    fn round_respawn(&mut self, slot: u8, _eng: &mut EngineApi<'_>) -> bool {
        self.ops.push(PendingAmxxCsOp::RoundRespawn(slot));
        true
    }
    fn get_active_weapon(&self, slot: u8) -> (i32, i32, i32) {
        self.cache.get(&slot).map_or((0, 0, 0), |c| {
            (c.active_weapon, c.active_clip, c.active_bpammo)
        })
    }
    fn get_weapon_clip(&self, slot: u8, _weapon_id: u8) -> i32 {
        self.cache.get(&slot).map_or(0, |c| c.active_clip)
    }
    fn set_weapon_clip(&mut self, slot: u8, weapon_id: u8, clip: i32) {
        self.cache.entry(slot).or_default().active_clip = clip.max(0);
        self.ops
            .push(PendingAmxxCsOp::SetWeaponClip(slot, weapon_id, clip));
    }
    fn get_user_bpammo(&self, slot: u8, _weapon_id: u8) -> i32 {
        self.cache.get(&slot).map_or(0, |c| c.active_bpammo)
    }
    fn set_user_bpammo(&mut self, slot: u8, _eng: &mut EngineApi<'_>, weapon_id: u8, amount: i32) {
        self.cache.entry(slot).or_default().active_bpammo = amount.clamp(0, 255);
        self.ops
            .push(PendingAmxxCsOp::SetUserBpammo(slot, weapon_id, amount));
    }
    fn get_user_defuse(&self, slot: u8) -> bool {
        self.cache.get(&slot).is_some_and(|c| c.has_defuse)
    }
    fn set_user_defuse(&mut self, slot: u8, _eng: &mut EngineApi<'_>, has: bool) {
        self.cache.entry(slot).or_default().has_defuse = has;
        self.ops.push(PendingAmxxCsOp::SetDefuse(slot, has));
    }
    fn get_user_nvg(&self, slot: u8) -> bool {
        self.cache.get(&slot).is_some_and(|c| c.has_nvg)
    }
    fn set_user_nvg(&mut self, slot: u8, _eng: &mut EngineApi<'_>, has: bool) {
        self.cache.entry(slot).or_default().has_nvg = has;
        self.ops.push(PendingAmxxCsOp::SetNvg(slot, has));
    }
    fn get_user_model(&self, slot: u8, eng: &EngineApi<'_>) -> String {
        if let Some(c) = self.cache.get(&slot)
            && !c.model.is_empty()
        {
            return c.model.clone();
        }
        eng.client_key(slot, "model").unwrap_or("").to_string()
    }
    fn set_user_model(&mut self, slot: u8, _eng: &mut EngineApi<'_>, model: &str) {
        self.cache.entry(slot).or_default().model = model.to_string();
        self.ops
            .push(PendingAmxxCsOp::SetModel(slot, model.to_string()));
    }
    fn reset_user_model(&mut self, slot: u8, _eng: &mut EngineApi<'_>) {
        self.cache.entry(slot).or_default().model.clear();
        self.ops.push(PendingAmxxCsOp::ResetModel(slot));
    }
    fn get_user_frags(&self, slot: u8, eng: &EngineApi<'_>) -> i32 {
        self.cache.get(&slot).map(|c| c.frags).unwrap_or_else(|| {
            eng.ent(eng.client_edict(slot))
                .map_or(0, |v| v.frags as i32)
        })
    }
    fn set_user_frags(&mut self, slot: u8, _eng: &mut EngineApi<'_>, frags: i32) {
        self.cache.entry(slot).or_default().frags = frags;
        self.ops.push(PendingAmxxCsOp::SetFrags(slot, frags));
    }
    fn set_user_footsteps(&mut self, slot: u8, _eng: &mut EngineApi<'_>, silent: bool) {
        self.ops.push(PendingAmxxCsOp::SetFootsteps(slot, silent));
    }
    fn slap_user(&mut self, slot: u8, _eng: &mut EngineApi<'_>, power: i32, rnd: bool) -> bool {
        self.ops.push(PendingAmxxCsOp::SlapUser(slot, power, rnd));
        true
    }
    fn reset_max_speed(&mut self, slot: u8, _eng: &mut EngineApi<'_>) -> bool {
        self.ops.push(PendingAmxxCsOp::ResetMaxSpeed(slot));
        true
    }
    fn send_hud_message(
        &mut self,
        slot: Option<u8>,
        eng: &mut EngineApi<'_>,
        style: &HudMessageStyle,
        text: &str,
    ) {
        if style.dhud {
            cs_hooks::send_dhud_message(
                eng,
                &DhudMessageSpec {
                    slot,
                    x: style.x,
                    y: style.y,
                    rgb: [style.r, style.g, style.b],
                    effect: style.effects,
                    fadein: style.fadein,
                    hold: style.holdtime,
                    fadeout: style.fadeout,
                    fxtime: style.fxtime,
                    text: text.to_string(),
                },
            );
        } else {
            let channel = if style.channel < 0 {
                1
            } else {
                (style.channel as u8).clamp(1, 4)
            };
            cs_hooks::send_hud_message(
                eng,
                &HudMessageSpec {
                    slot,
                    channel,
                    x: style.x,
                    y: style.y,
                    rgba1: [style.r, style.g, style.b, 255],
                    rgba2: [style.r, style.g, style.b, 255],
                    effect: style.effects,
                    fadein: style.fadein,
                    hold: style.holdtime,
                    fadeout: style.fadeout,
                    fxtime: style.fxtime,
                    text: text.to_string(),
                },
            );
        }
    }
}

#[derive(Default)]
struct AmxxInterceptBridge {
    amxx: Option<Arc<Mutex<AmxxRuntime>>>,
    pending_events: Vec<PendingAmxxEvent>,
    pending_cs_ops: Vec<PendingAmxxCsOp>,
    pending_post_hooks: Vec<PendingAmxxPostHook>,
    player_cache: BTreeMap<u8, AmxxPlayerCache>,
}

struct ServerHostUserMsgInterceptor {
    has_amxx: Arc<AtomicBool>,
    bridge: Arc<Mutex<AmxxInterceptBridge>>,
}

impl ServerHostUserMsgInterceptor {
    fn intercept(
        &mut self,
        eng: &mut EngineApi<'_>,
        dest: MsgDest,
        msg_name: &str,
        build_args: impl FnOnce() -> Vec<AmxxMsgArg>,
    ) -> UserMsgIntercept {
        if !self.has_amxx.load(Ordering::Acquire) {
            return UserMsgIntercept::Pass;
        }
        let Some(amxx_arc) = ({
            let bridge = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            bridge.amxx.clone()
        }) else {
            return UserMsgIntercept::Pass;
        };
        let Ok(mut amxx) = amxx_arc.try_lock() else {
            // Re-entrant send from inside an AMXX native (e.g. `ExecuteHamB(Ham_TakeDamage)`,
            // `user_kill`, `cs_user_spawn`, `give_item`): skip synchronous `register_message`
            // recursion, but still record the event so `register_event` fires immediately once
            // the outer AMXX callback unwinds.
            let msg_id = eng
                .usermsg_registry()
                .id_for_name(msg_name)
                .map_or(0, i32::from);
            let (msg_dest, ent_index, _) = msg_dest_to_amxx(dest);
            let mut bridge = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            if bridge.pending_events.len() < 128 {
                bridge.pending_events.push(PendingAmxxEvent {
                    msg_id,
                    msg_name: msg_name.to_string(),
                    msg_dest,
                    ent_index,
                    args: build_args(),
                });
            }
            return UserMsgIntercept::Pass;
        };
        let msg_id = eng
            .usermsg_registry()
            .id_for_name(msg_name)
            .map_or(0, i32::from);
        let has_msg = amxx.has_message_hook_or_block(msg_id);
        let has_ev = amxx.has_event_hook(msg_name);
        if !has_msg && !has_ev {
            return UserMsgIntercept::Pass;
        }
        let (msg_dest, ent_index, origin) = msg_dest_to_amxx(dest);
        let initial_args = build_args();
        if has_msg {
            let cache = {
                let bridge = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
                bridge.player_cache.clone()
            };
            let mut deferred = DeferredAmxxCsHooks {
                cache,
                ops: Vec::new(),
            };
            let (ret, modified, final_args) = amxx.dispatch_message_with_args(
                eng,
                &mut deferred,
                msg_id,
                msg_name,
                msg_dest,
                ent_index,
                origin,
                initial_args,
            );
            drop(amxx);
            let mut bridge = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            bridge.player_cache = deferred.cache;
            bridge.pending_cs_ops.extend(deferred.ops);
            if ret >= PLUGIN_HANDLED {
                return UserMsgIntercept::Block;
            }
            if has_ev {
                bridge.pending_events.push(PendingAmxxEvent {
                    msg_id,
                    msg_name: msg_name.to_string(),
                    msg_dest,
                    ent_index,
                    args: final_args.clone(),
                });
            }
            drop(bridge);
            if modified {
                UserMsgIntercept::ReplacePayload(args_to_wire_payload(&final_args))
            } else {
                UserMsgIntercept::Pass
            }
        } else {
            drop(amxx);
            let mut bridge = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            bridge.pending_events.push(PendingAmxxEvent {
                msg_id,
                msg_name: msg_name.to_string(),
                msg_dest,
                ent_index,
                args: initial_args,
            });
            UserMsgIntercept::Pass
        }
    }
}

impl UserMsgInterceptor for ServerHostUserMsgInterceptor {
    fn on_usermsg(
        &mut self,
        eng: &mut EngineApi<'_>,
        dest: MsgDest,
        msg: &CsUserMsg,
    ) -> UserMsgIntercept {
        if !self.has_amxx.load(Ordering::Acquire) {
            return UserMsgIntercept::Pass;
        }
        let (name, args) = cs_usermsg_to_args(msg);
        self.intercept(eng, dest, name, || args)
    }

    fn on_raw_usermsg(
        &mut self,
        eng: &mut EngineApi<'_>,
        dest: MsgDest,
        name: &str,
        payload: &[u8],
    ) -> UserMsgIntercept {
        if !self.has_amxx.load(Ordering::Acquire) {
            return UserMsgIntercept::Pass;
        }
        self.intercept(eng, dest, name, || raw_usermsg_to_args(name, payload))
    }
}

fn apply_pending_amxx_cs_ops(
    hooks: &mut dyn AmxxCsHooks,
    eng: &mut EngineApi<'_>,
    ops: Vec<PendingAmxxCsOp>,
) {
    for op in ops {
        match op {
            PendingAmxxCsOp::SetMoney(s, amt, flash) => hooks.set_user_money(s, eng, amt, flash),
            PendingAmxxCsOp::SetTeam(s, team) => hooks.set_user_team(s, eng, team),
            PendingAmxxCsOp::SetDeaths(s, d, sb) => hooks.set_user_deaths(s, eng, d, sb),
            PendingAmxxCsOp::GiveItem(s, item) => {
                let _ = hooks.give_item(s, eng, &item);
            }
            PendingAmxxCsOp::StripWeapons(s) => hooks.strip_user_weapons(s, eng),
            PendingAmxxCsOp::SetArmor(s, a, t) => hooks.set_user_armor(s, eng, a, t),
            PendingAmxxCsOp::SetHealth(s, hp) => {
                let _ = hooks.set_user_health(s, eng, hp);
            }
            PendingAmxxCsOp::SetPevHealth(s, hp) => {
                let _ = hooks.set_pev_health(s, eng, hp);
            }
            PendingAmxxCsOp::SetMaxSpeed(s, sp) => {
                let _ = hooks.set_user_maxspeed(s, eng, sp);
            }
            PendingAmxxCsOp::RoundRespawn(s) => {
                let _ = hooks.round_respawn(s, eng);
            }
            PendingAmxxCsOp::SetWeaponClip(s, wid, clip) => hooks.set_weapon_clip(s, wid, clip),
            PendingAmxxCsOp::SetUserBpammo(s, wid, amt) => hooks.set_user_bpammo(s, eng, wid, amt),
            PendingAmxxCsOp::SetDefuse(s, has) => hooks.set_user_defuse(s, eng, has),
            PendingAmxxCsOp::SetNvg(s, has) => hooks.set_user_nvg(s, eng, has),
            PendingAmxxCsOp::SetModel(s, m) => hooks.set_user_model(s, eng, &m),
            PendingAmxxCsOp::ResetModel(s) => hooks.reset_user_model(s, eng),
            PendingAmxxCsOp::SetFrags(s, f) => hooks.set_user_frags(s, eng, f),
            PendingAmxxCsOp::SetFootsteps(s, silent) => hooks.set_user_footsteps(s, eng, silent),
            PendingAmxxCsOp::SlapUser(s, pow, rnd) => {
                let _ = hooks.slap_user(s, eng, pow, rnd);
            }
            PendingAmxxCsOp::ResetMaxSpeed(s) => {
                let _ = hooks.reset_max_speed(s, eng);
            }
        }
    }
}

fn push_amxx_post_hook_core(core_arc: &Arc<Mutex<ServerModHostCore>>, hook: PendingAmxxPostHook) {
    let (has_amxx, bridge_arc) = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        (
            core.has_amxx.load(Ordering::Acquire),
            Arc::clone(&core.amxx_bridge),
        )
    };
    if !has_amxx {
        return;
    }
    let mut bridge = bridge_arc.lock().unwrap_or_else(|e| e.into_inner());
    if bridge.pending_post_hooks.len() < 64 {
        bridge.pending_post_hooks.push(hook);
    }
}

fn refresh_amxx_player_cache_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    game: Option<&GameState>,
    eng: &EngineApi<'_>,
) {
    let Some(g) = game else {
        return;
    };
    let (has_amxx, bridge_arc) = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        (
            core.has_amxx.load(Ordering::Acquire),
            Arc::clone(&core.amxx_bridge),
        )
    };
    if !has_amxx {
        return;
    }
    let mut cache = BTreeMap::new();
    for (idx, opt_p) in g.players.iter().enumerate() {
        let Some(p) = opt_p.as_ref() else {
            continue;
        };
        let slot = idx as u8;
        let wid = p.active_item().map_or(0, |w| w as i32);
        let clip = cs_hooks::get_weapon_clip(g, slot, 0).max(0);
        let bpammo = cs_hooks::get_user_bpammo(g, slot, 0).max(0);
        let model = p
            .custom_model
            .clone()
            .or_else(|| eng.client_key(slot, "model").map(str::to_string))
            .unwrap_or_default();
        cache.insert(
            slot,
            AmxxPlayerCache {
                money: p.money,
                team: i32::from(p.team.id()),
                deaths: p.deaths,
                armor: p.armor.round() as i32,
                active_weapon: wid,
                active_clip: clip,
                active_bpammo: bpammo,
                has_defuse: p.has_defuser,
                has_nvg: p.has_night_vision(),
                frags: p.frags,
                model,
            },
        );
    }
    let mut bridge = bridge_arc.lock().unwrap_or_else(|e| e.into_inner());
    bridge.player_cache = cache;
}

fn flush_amxx_post_call_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
) {
    let (has_amxx, bridge_arc) = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        (
            core.has_amxx.load(Ordering::Acquire),
            Arc::clone(&core.amxx_bridge),
        )
    };
    if !has_amxx {
        return;
    }
    for _ in 0..4 {
        let (ops, events, post_hooks) = {
            let mut bridge = bridge_arc.lock().unwrap_or_else(|e| e.into_inner());
            if bridge.pending_cs_ops.is_empty()
                && bridge.pending_events.is_empty()
                && bridge.pending_post_hooks.is_empty()
            {
                break;
            }
            (
                std::mem::take(&mut bridge.pending_cs_ops),
                std::mem::take(&mut bridge.pending_events),
                std::mem::take(&mut bridge.pending_post_hooks),
            )
        };
        if !ops.is_empty() {
            if let Some(g) = game.as_deref_mut() {
                let mut hooks = GameStateAmxxHooks(g);
                apply_pending_amxx_cs_ops(&mut hooks, eng, ops);
            } else {
                let mut hooks = NoCsHooks;
                apply_pending_amxx_cs_ops(&mut hooks, eng, ops);
            }
        }
        if !post_hooks.is_empty() {
            let _ = with_amxx_core(core_arc, game.as_deref_mut(), eng, |amxx, eng, hooks| {
                for hook in post_hooks {
                    match hook {
                        PendingAmxxPostHook::Spawn(ent, cls) => {
                            let _ = amxx.dispatch_ham_spawn(eng, hooks, ent, &cls, true);
                        }
                        PendingAmxxPostHook::CsRoundRespawn(ent) => {
                            let _ = amxx.dispatch_ham_cs_round_respawn(eng, hooks, ent, true);
                        }
                        PendingAmxxPostHook::CsPlayerResetMaxSpeed(ent) => {
                            let _ =
                                amxx.dispatch_ham_cs_player_reset_max_speed(eng, hooks, ent, true);
                        }
                        PendingAmxxPostHook::ItemDeploy(ent, cls) => {
                            let _ = amxx.dispatch_ham_item_deploy(eng, hooks, ent, &cls, true);
                        }
                        PendingAmxxPostHook::ItemHolster(ent, cls) => {
                            let _ = amxx.dispatch_ham_item_holster(eng, hooks, ent, &cls, true);
                        }
                        PendingAmxxPostHook::ItemAttachToPlayer(ent, cls, plr) => {
                            let _ = amxx.dispatch_ham_item_attach_to_player(
                                eng, hooks, ent, &cls, plr, true,
                            );
                        }
                        PendingAmxxPostHook::Killed {
                            victim,
                            killer,
                            killer_slot,
                            victim_slot,
                            weapon_id,
                            hitgroup,
                            team_kill,
                        } => {
                            let _ = amxx
                                .dispatch_ham_killed(eng, hooks, victim, "player", killer, 0, true);
                            amxx.dispatch_client_death(
                                eng,
                                hooks,
                                killer_slot,
                                victim_slot,
                                weapon_id,
                                hitgroup,
                                team_kill,
                            );
                        }
                    }
                }
            });
        }
        if !events.is_empty() {
            let _ = with_amxx_core(core_arc, game.as_deref_mut(), eng, |amxx, eng, hooks| {
                for ev in events {
                    amxx.dispatch_event_with_args(
                        eng,
                        hooks,
                        ev.msg_id,
                        &ev.msg_name,
                        ev.msg_dest,
                        ev.ent_index,
                        &ev.args,
                    );
                }
            });
        }
    }
    refresh_amxx_player_cache_core(core_arc, game.as_deref(), eng);
}

fn with_amxx_core<R>(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    f: impl FnOnce(&mut AmxxRuntime, &mut EngineApi<'_>, &mut dyn AmxxCsHooks) -> R,
) -> Option<R> {
    let amxx_arc = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        core.amxx.clone()
    }?;
    let res = {
        let Ok(mut amxx) = amxx_arc.try_lock() else {
            return None;
        };
        if let Some(g) = game.as_deref_mut() {
            let mut hooks = GameStateAmxxHooks(g);
            f(&mut amxx, eng, &mut hooks)
        } else {
            let mut hooks = NoCsHooks;
            f(&mut amxx, eng, &mut hooks)
        }
    };
    flush_rpc_side_effects_core(core_arc, game, eng);
    {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        core.persist_shared_services();
    }
    Some(res)
}

fn finalize_outcome_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mod_id: &str,
    now_secs: f64,
    elapsed_us: u64,
    mem_bytes: usize,
    outcome: &ModCallOutcome,
) -> Vec<(String, Vec<EngineOp>)> {
    let mut queued = Vec::new();
    let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(m) = core.mods.get_mut(mod_id) {
        m.total_fuel_used = m.total_fuel_used.saturating_add(outcome.fuel_used);
        m.profiler.record_call(elapsed_us);
        m.last_memory_bytes = mem_bytes;
    }
    for line in &outcome.wasi_logs {
        if core.wasi_logs.len() < 256 {
            core.wasi_logs.push((mod_id.to_string(), line.clone()));
        }
    }
    persist_storage_writes_core(&mut core, mod_id, &outcome.storage_writes);
    schedule_timers_core(&mut core, mod_id, now_secs, outcome);

    let side_effects = {
        let mut se = core
            .rpc_side_effects
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *se)
    };
    for (callee_id, callee_out) in side_effects {
        if let Some(m) = core.mods.get_mut(&callee_id) {
            m.total_fuel_used = m.total_fuel_used.saturating_add(callee_out.fuel_used);
        }
        for line in &callee_out.wasi_logs {
            if core.wasi_logs.len() < 256 {
                core.wasi_logs.push((callee_id.clone(), line.clone()));
            }
        }
        persist_storage_writes_core(&mut core, &callee_id, &callee_out.storage_writes);
        schedule_timers_core(&mut core, &callee_id, now_secs, &callee_out);
        if !callee_out.ops.is_empty() {
            queued.push((callee_id, callee_out.ops));
        }
    }
    core.persist_shared_services();
    queued
}

fn cache_snapshot_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    game: Option<&GameState>,
    eng: &EngineApi<'_>,
) {
    let services = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        core.services.clone()
    };
    let snap = capture_snapshot(game, eng, &services);
    let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
    core.latest_snapshot = snap;
}

fn dispatch_hook_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    hook: HookId,
    phase: HookPhase,
    event: &ActiveEvent,
) -> HookDispatchResult {
    let (depth_counter, subscribers, services) = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        let subs = core.hooks.subscribers(hook, phase);
        if subs.is_empty() {
            return HookDispatchResult::default();
        }
        (Arc::clone(&core.hook_depth), subs, core.services.clone())
    };

    let depth = depth_counter.fetch_add(1, Ordering::SeqCst);
    if depth >= MAX_HOOK_DEPTH {
        depth_counter.fetch_sub(1, Ordering::SeqCst);
        return HookDispatchResult::default();
    }

    let mut combined = HookDispatchResult::default();
    let snapshot = capture_snapshot(game.as_deref(), eng, &services);
    {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        core.latest_snapshot = snapshot.clone();
    }
    let now_secs = eng.time();

    for mod_id in subscribers {
        let target = {
            let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
            let seed = core.next_call_rng_seed();
            core.mods.get(&mod_id).and_then(|m| {
                if m.status != ModStatus::Active {
                    return None;
                }
                m.instance.clone().map(|inst| {
                    (
                        inst,
                        m.storage_cache.clone(),
                        m.package.manifest.fuel_per_frame,
                        seed,
                    )
                })
            })
        };
        let Some((inst_arc, storage_cache, fuel_budget, call_rng_seed)) = target else {
            continue;
        };

        let (call_res, elapsed_us, mem_bytes) = {
            let Ok(mut inst) = inst_arc.try_lock() else {
                continue;
            };
            let ctx = ModExecContext {
                snapshot: &snapshot,
                event,
                storage: &storage_cache,
                fuel_budget,
            };
            inst.set_rng_seed(call_rng_seed);
            let timer = PerfTimer::start();
            let res = catch_mod_call(|| inst.call_hook(hook, phase, &ctx));
            (res, timer.elapsed_us(), inst.memory_bytes())
        };

        let outcome = match call_res {
            Ok(o) => o,
            Err(err) => {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                record_and_fault_mod_core(
                    &mut core,
                    &mod_id,
                    InvocationTrigger::Hook { hook, phase },
                    event,
                    &snapshot,
                    &storage_cache,
                    fuel_budget,
                    call_rng_seed,
                    err.to_string(),
                );
                continue;
            }
        };

        let side_ops =
            finalize_outcome_core(core_arc, &mod_id, now_secs, elapsed_us, mem_bytes, &outcome);
        for (callee_id, ops) in side_ops {
            apply_ops_core(core_arc, game.as_deref_mut(), eng, &callee_id, ops);
        }
        apply_ops_core(core_arc, game.as_deref_mut(), eng, &mod_id, outcome.ops);

        if outcome.action == HookAction::Override {
            combined.action = HookAction::Override;
            if outcome.override_i32.is_some() {
                combined.override_i32 = outcome.override_i32;
            }
            if outcome.override_i32_2.is_some() {
                combined.override_i32_2 = outcome.override_i32_2;
            }
            if outcome.override_f32.is_some() {
                combined.override_f32 = outcome.override_f32;
            }
            if outcome.override_str.is_some() {
                combined.override_str = outcome.override_str;
            }
        } else if outcome.action == HookAction::Supercede {
            combined.action = HookAction::Supercede;
            if outcome.override_i32.is_some() {
                combined.override_i32 = outcome.override_i32;
            }
            if outcome.override_i32_2.is_some() {
                combined.override_i32_2 = outcome.override_i32_2;
            }
            if outcome.override_f32.is_some() {
                combined.override_f32 = outcome.override_f32;
            }
            if outcome.override_str.is_some() {
                combined.override_str = outcome.override_str;
            }
            break;
        } else if outcome.action == HookAction::Handled && combined.action == HookAction::Continue {
            combined.action = HookAction::Handled;
        }
    }

    depth_counter.fetch_sub(1, Ordering::SeqCst);
    combined
}

fn tick_timers_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
) {
    let now = eng.time();
    let (due, services) = {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        let mut due = Vec::new();
        let timers = std::mem::take(&mut core.timers);
        let mut keep = Vec::with_capacity(timers.len());
        for mut t in timers {
            let active = core
                .mods
                .get(&t.mod_id)
                .is_some_and(|m| m.status == ModStatus::Active);
            if t.due_secs <= now && active {
                due.push((t.mod_id.clone(), t.local_id, t.cb_id, t.arg));
                if let Some(interval) = t.interval_secs {
                    t.due_secs = now + interval;
                    keep.push(t);
                }
            } else {
                keep.push(t);
            }
        }
        core.timers = keep;
        (due, core.services.clone())
    };
    if due.is_empty() {
        return;
    }

    let snapshot = capture_snapshot(game.as_deref(), eng, &services);
    {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        core.latest_snapshot = snapshot.clone();
    }
    let ev = ActiveEvent::default();
    let mut cancelled_this_tick: BTreeSet<(String, u32)> = BTreeSet::new();
    for (mod_id, local_id, cb_id, arg) in due {
        if cancelled_this_tick.contains(&(mod_id.clone(), local_id)) {
            continue;
        }
        let target = {
            let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
            let seed = core.next_call_rng_seed();
            core.mods.get(&mod_id).and_then(|m| {
                if m.status != ModStatus::Active {
                    return None;
                }
                m.instance.clone().map(|inst| {
                    (
                        inst,
                        m.storage_cache.clone(),
                        m.package.manifest.fuel_per_frame,
                        seed,
                    )
                })
            })
        };
        let Some((inst_arc, storage_cache, fuel_budget, call_rng_seed)) = target else {
            continue;
        };
        let (res, elapsed_us, mem_bytes) = {
            let Ok(mut inst) = inst_arc.try_lock() else {
                continue;
            };
            let ctx = ModExecContext {
                snapshot: &snapshot,
                event: &ev,
                storage: &storage_cache,
                fuel_budget,
            };
            inst.set_rng_seed(call_rng_seed);
            let timer = PerfTimer::start();
            let r = catch_mod_call(|| inst.call_timer(cb_id, arg, &ctx));
            (r, timer.elapsed_us(), inst.memory_bytes())
        };
        let outcome = match res {
            Ok(o) => o,
            Err(err) => {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                record_and_fault_mod_core(
                    &mut core,
                    &mod_id,
                    InvocationTrigger::Timer { cb_id, arg },
                    &ev,
                    &snapshot,
                    &storage_cache,
                    fuel_budget,
                    call_rng_seed,
                    err.to_string(),
                );
                continue;
            }
        };
        for &cid in &outcome.cancel_timers {
            cancelled_this_tick.insert((mod_id.clone(), cid));
        }
        let side_ops =
            finalize_outcome_core(core_arc, &mod_id, now, elapsed_us, mem_bytes, &outcome);
        for (callee_id, ops) in side_ops {
            apply_ops_core(core_arc, game.as_deref_mut(), eng, &callee_id, ops);
        }
        apply_ops_core(core_arc, game.as_deref_mut(), eng, &mod_id, outcome.ops);
    }
}

fn poll_webhooks_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
) {
    let (results, services) = {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        let results = core.webhooks.poll_results();
        (results, core.services.clone())
    };
    if results.is_empty() {
        return;
    }

    let now = eng.time();
    let snapshot = capture_snapshot(game.as_deref(), eng, &services);
    {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        core.latest_snapshot = snapshot.clone();
    }
    for result in results {
        let target = {
            let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
            let seed = core.next_call_rng_seed();
            core.mods.get(&result.mod_id).and_then(|m| {
                if m.status != ModStatus::Active {
                    return None;
                }
                m.instance.clone().map(|inst| {
                    (
                        inst,
                        m.storage_cache.clone(),
                        m.package.manifest.fuel_per_frame,
                        seed,
                    )
                })
            })
        };
        let Some((inst_arc, storage_cache, fuel_budget, call_rng_seed)) = target else {
            continue;
        };
        let ev = ActiveEvent {
            i32_args: [
                i32::from(result.status_code),
                result.callback_id,
                0,
                0,
                0,
                0,
            ],
            str_args: [
                result.body.clone(),
                result.error.clone().unwrap_or_default(),
                String::new(),
            ],
            payload: result.body.as_bytes().to_vec(),
            ..Default::default()
        };
        let (res, elapsed_us, mem_bytes) = {
            let Ok(mut inst) = inst_arc.try_lock() else {
                continue;
            };
            let ctx = ModExecContext {
                snapshot: &snapshot,
                event: &ev,
                storage: &storage_cache,
                fuel_budget,
            };
            inst.set_rng_seed(call_rng_seed);
            let timer = PerfTimer::start();
            let r = catch_mod_call(|| {
                inst.call_webhook(result.callback_id, i32::from(result.status_code), &ctx)
            });
            (r, timer.elapsed_us(), inst.memory_bytes())
        };
        let outcome = match res {
            Ok(o) => o,
            Err(err) => {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                record_and_fault_mod_core(
                    &mut core,
                    &result.mod_id,
                    InvocationTrigger::Webhook {
                        cb_id: result.callback_id,
                        status_code: i32::from(result.status_code),
                    },
                    &ev,
                    &snapshot,
                    &storage_cache,
                    fuel_budget,
                    call_rng_seed,
                    err.to_string(),
                );
                continue;
            }
        };
        let side_ops = finalize_outcome_core(
            core_arc,
            &result.mod_id,
            now,
            elapsed_us,
            mem_bytes,
            &outcome,
        );
        for (callee_id, ops) in side_ops {
            apply_ops_core(core_arc, game.as_deref_mut(), eng, &callee_id, ops);
        }
        apply_ops_core(
            core_arc,
            game.as_deref_mut(),
            eng,
            &result.mod_id,
            outcome.ops,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn dispatch_menu_callback_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    owner_id: &str,
    cb_id: i32,
    slot: u8,
    menu_id: u32,
    item_index: i32,
    info: &str,
) {
    let (target, services) = {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        let seed = core.next_call_rng_seed();
        let t = core.mods.get(owner_id).and_then(|m| {
            if m.status != ModStatus::Active {
                return None;
            }
            m.instance.clone().map(|inst| {
                (
                    inst,
                    m.storage_cache.clone(),
                    m.package.manifest.fuel_per_frame,
                    seed,
                )
            })
        });
        (t, core.services.clone())
    };
    let Some((inst_arc, storage_cache, fuel_budget, call_rng_seed)) = target else {
        return;
    };
    let now = eng.time();
    let snapshot = capture_snapshot(game.as_deref(), eng, &services);
    {
        let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        core.latest_snapshot = snapshot.clone();
    }
    let ev = ActiveEvent {
        i32_args: [i32::from(slot), menu_id as i32, item_index, cb_id, 0, 0],
        str_args: [info.to_string(), String::new(), String::new()],
        ..Default::default()
    };
    let (res, elapsed_us, mem_bytes) = {
        let Ok(mut inst) = inst_arc.try_lock() else {
            return;
        };
        let ctx = ModExecContext {
            snapshot: &snapshot,
            event: &ev,
            storage: &storage_cache,
            fuel_budget,
        };
        inst.set_rng_seed(call_rng_seed);
        let timer = PerfTimer::start();
        let r = catch_mod_call(|| inst.call_menu(cb_id, slot, menu_id, item_index, &ctx));
        (r, timer.elapsed_us(), inst.memory_bytes())
    };
    let outcome = match res {
        Ok(o) => o,
        Err(err) => {
            let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
            record_and_fault_mod_core(
                &mut core,
                owner_id,
                InvocationTrigger::MenuSelect {
                    cb_id,
                    slot,
                    menu_id,
                    item_index,
                    info: info.to_string(),
                },
                &ev,
                &snapshot,
                &storage_cache,
                fuel_budget,
                call_rng_seed,
                err.to_string(),
            );
            return;
        }
    };
    let side_ops = finalize_outcome_core(core_arc, owner_id, now, elapsed_us, mem_bytes, &outcome);
    for (callee_id, ops) in side_ops {
        apply_ops_core(core_arc, game.as_deref_mut(), eng, &callee_id, ops);
    }
    apply_ops_core(core_arc, game, eng, owner_id, outcome.ops);
}

fn dispatch_rpc_event_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    event_name: &str,
    payload_json: &str,
    args: Vec<RpcValue>,
) {
    let (subs, services) = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        let mut svc = core.services.lock();
        svc.rpc.record_event(
            event_name.to_string(),
            payload_json.to_string(),
            args.clone(),
        );
        let subs = svc.rpc.subscribers(event_name);
        drop(svc);
        (subs, core.services.clone())
    };

    if !subs.is_empty() {
        let now = eng.time();
        let snapshot = capture_snapshot(game.as_deref(), eng, &services);
        {
            let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
            core.latest_snapshot = snapshot.clone();
        }
        let ev = ActiveEvent {
            str_args: [
                event_name.to_string(),
                payload_json.to_string(),
                String::new(),
            ],
            payload: payload_json.as_bytes().to_vec(),
            ..Default::default()
        };

        for sub in subs {
            if !matches!(
                sub.runtime,
                PluginRuntimeKind::Wasm | PluginRuntimeKind::Python
            ) {
                continue;
            }
            let target = {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                let seed = core.next_call_rng_seed();
                core.mods.get(&sub.owner_id).and_then(|m| {
                    if m.status != ModStatus::Active {
                        return None;
                    }
                    m.instance.clone().map(|inst| {
                        (
                            inst,
                            m.storage_cache.clone(),
                            m.package.manifest.fuel_per_frame,
                            seed,
                        )
                    })
                })
            };
            let Some((inst_arc, storage_cache, fuel_budget, call_rng_seed)) = target else {
                continue;
            };
            let (res, elapsed_us, mem_bytes) = {
                let Ok(mut inst) = inst_arc.try_lock() else {
                    continue;
                };
                let ctx = ModExecContext {
                    snapshot: &snapshot,
                    event: &ev,
                    storage: &storage_cache,
                    fuel_budget,
                };
                inst.set_rng_seed(call_rng_seed);
                let timer = PerfTimer::start();
                let r = catch_mod_call(|| inst.call_event(sub.callback_id, &ctx));
                (r, timer.elapsed_us(), inst.memory_bytes())
            };
            let outcome = match res {
                Ok(o) => o,
                Err(err) => {
                    let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                    record_and_fault_mod_core(
                        &mut core,
                        &sub.owner_id,
                        InvocationTrigger::RpcEvent {
                            cb_id: sub.callback_id,
                            event_name: event_name.to_string(),
                        },
                        &ev,
                        &snapshot,
                        &storage_cache,
                        fuel_budget,
                        call_rng_seed,
                        err.to_string(),
                    );
                    continue;
                }
            };
            let side_ops = finalize_outcome_core(
                core_arc,
                &sub.owner_id,
                now,
                elapsed_us,
                mem_bytes,
                &outcome,
            );
            for (callee_id, ops) in side_ops {
                apply_ops_core(core_arc, game.as_deref_mut(), eng, &callee_id, ops);
            }
            apply_ops_core(
                core_arc,
                game.as_deref_mut(),
                eng,
                &sub.owner_id,
                outcome.ops,
            );
        }
    }

    let _ = with_amxx_core(core_arc, game, eng, |amxx, eng, hooks| {
        amxx.dispatch_rpc_event(eng, hooks, event_name, &args);
    });
}

fn apply_ops_core(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    mod_id: &str,
    ops: Vec<EngineOp>,
) {
    for op in ops {
        match op {
            EngineOp::RegisterCommand { name } => {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(m) = core.mods.get_mut(mod_id) {
                    m.registered_commands.insert(name);
                }
            }
            EngineOp::CreateEntity { classname } => {
                let ev = ActiveEvent {
                    str_args: [classname.clone(), String::new(), String::new()],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngCreateEntity,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                let created = eng.create_entity(&classname);
                let ev_post = ActiveEvent {
                    i32_args: [created.map_or(-1, |id| i32::from(id.index)), 0, 0, 0, 0, 0],
                    str_args: [classname, String::new(), String::new()],
                    ..Default::default()
                };
                let _ = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngCreateEntity,
                    HookPhase::Post,
                    &ev_post,
                );
            }
            EngineOp::RemoveEntity { index } => {
                let ev = ActiveEvent {
                    i32_args: [i32::from(index), 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngRemoveEntity,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                if let Some(id) = resolve_edict(eng, index) {
                    eng.remove_entity(id);
                }
            }
            EngineOp::SetHealth { index, health } => {
                if let Some(id) = resolve_edict(eng, index)
                    && let Some(vars) = eng.ent_mut(id)
                {
                    vars.health = health;
                }
            }
            EngineOp::SetOrigin { index, origin } => {
                if let Some(id) = resolve_edict(eng, index)
                    && let Some(vars) = eng.ent_mut(id)
                {
                    vars.origin = Vec3::from_array(origin);
                }
            }
            EngineOp::SetVelocity { index, velocity } => {
                if let Some(id) = resolve_edict(eng, index)
                    && let Some(vars) = eng.ent_mut(id)
                {
                    vars.velocity = Vec3::from_array(velocity);
                }
            }
            EngineOp::SetFlags { index, flags } => {
                if let Some(id) = resolve_edict(eng, index)
                    && let Some(vars) = eng.ent_mut(id)
                {
                    vars.flags = flags;
                }
            }
            EngineOp::PrintClient { slot, text } => {
                let ev = ActiveEvent {
                    i32_args: [i32::from(slot), 0, 0, 0, 0, 0],
                    str_args: [text.clone(), String::new(), String::new()],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngClientPrint,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                eng.client_print(slot, &text);
            }
            EngineOp::PrintAll { text } => {
                eng.print_all(&text);
            }
            EngineOp::CenterPrint { slot, text } => {
                let ev = ActiveEvent {
                    i32_args: [slot.map_or(-1, i32::from), 0, 0, 0, 0, 0],
                    str_args: [text.clone(), String::new(), String::new()],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngCenterPrint,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                match slot {
                    Some(s) => eng.center_print(s, &text),
                    None => {
                        for s in 0..eng.max_clients() {
                            if eng.is_client_active(s) {
                                eng.center_print(s, &text);
                            }
                        }
                    }
                }
            }
            EngineOp::SayText { slot, text } => {
                let msg = CsUserMsg::SayText {
                    sender_id: 0,
                    text,
                    params: Vec::new(),
                };
                let dest = slot.map_or(MsgDest::All, MsgDest::One);
                let _ = eng.send_usermsg(dest, &msg);
            }
            EngineOp::ShowMenu {
                slot,
                keys,
                time_sec,
                text,
            } => {
                let msg = CsUserMsg::ShowMenu {
                    keys_bitmask: keys,
                    display_time: time_sec,
                    multipart: false,
                    text,
                };
                let _ = eng.send_usermsg(MsgDest::One(slot), &msg);
            }
            EngineOp::SendCustomUserMsg { slot, name, data } => {
                let ev = ActiveEvent {
                    i32_args: [slot.map_or(-1, i32::from), 0, 0, 0, 0, 0],
                    str_args: [name.clone(), String::new(), String::new()],
                    payload: data.clone(),
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngSendUserMsg,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                let dest = slot.map_or(MsgDest::All, MsgDest::One);
                let _ = eng.send_mod_usermsg(dest, &name, &data);
            }
            EngineOp::SetCvar { name, value } => {
                eng.set_cvar(&name, &value);
            }
            EngineOp::EmitSound {
                ent_index,
                channel,
                sample,
                volume,
            } => {
                let ev = ActiveEvent {
                    i32_args: [i32::from(ent_index), i32::from(channel), 0, 0, 0, 0],
                    f32_args: [volume, 0.0, 0.0, 0.0],
                    str_args: [sample.clone(), String::new(), String::new()],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngEmitSound,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                if let Some(id) = resolve_edict(eng, ent_index) {
                    let _ = eng.emit_sound(id, channel, &sample, volume, 0.8, 100);
                }
            }
            EngineOp::PrecacheSound { sample } => {
                let _ = eng.precache_sound(&sample);
            }
            EngineOp::Kick { slot, reason } => {
                let ev = ActiveEvent {
                    i32_args: [i32::from(slot), 0, 0, 0, 0, 0],
                    str_args: [reason.clone(), String::new(), String::new()],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngKick,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                eng.kick(slot, &reason);
            }
            EngineOp::ChangeLevel { map } => {
                let ev = ActiveEvent {
                    str_args: [map.clone(), String::new(), String::new()],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngChangeLevel,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action == HookAction::Supercede {
                    continue;
                }
                let _ = eng.change_level(&map);
            }
            EngineOp::ServerExec { line } => {
                execute_server_exec_line(core_arc, game.as_deref_mut(), eng, &line, 0);
            }
            EngineOp::ClientExec { .. } => {}

            // --- ABI v2 CS / Fun / Engine / CStrike Natives ---
            EngineOp::SetPlayerHealth { slot, health } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_health(g, eng, slot, health);
                } else {
                    let id = eng.client_edict(slot);
                    if let Some(v) = eng.ent_mut(id) {
                        v.health = health;
                    }
                }
            }
            EngineOp::SetPlayerMaxHealth { slot, max_health } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_max_health(g, slot, max_health);
                }
            }
            EngineOp::SetPlayerArmor { slot, armor, kind } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_armor(g, eng, slot, armor, kind);
                }
            }
            EngineOp::SetPlayerMoney {
                slot,
                amount,
                flash,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_money(g, eng, slot, amount, flash);
                }
            }
            EngineOp::AddPlayerMoney { slot, delta, flash } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::add_player_money(g, eng, slot, delta, flash);
                }
            }
            EngineOp::SetPlayerScore {
                slot,
                frags,
                deaths,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_score(g, eng, slot, frags, deaths);
                }
            }
            EngineOp::SetPlayerTeam {
                slot,
                team,
                model_class,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_team(g, eng, slot, team, model_class);
                }
            }
            EngineOp::RespawnPlayer { slot } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::respawn_player(g, eng, slot);
                }
            }
            EngineOp::SlapPlayer {
                slot,
                power,
                random_dir,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::slap_player(g, eng, slot, power, random_dir);
                }
            }
            EngineOp::SlayPlayer {
                slot,
                preserve_frags,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::slay_player(g, eng, slot, preserve_frags);
                }
            }
            EngineOp::DamagePlayer {
                victim,
                attacker,
                damage,
                bits,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::apply_damage(g, eng, victim, attacker, damage, bits);
                }
            }
            EngineOp::SetPlayerGodmode { slot, enabled } => {
                let _ = cs_hooks::set_player_godmode(eng, slot, enabled);
            }
            EngineOp::SetPlayerNoclip { slot, enabled } => {
                let _ = cs_hooks::set_player_noclip(eng, slot, enabled);
            }
            EngineOp::SetPlayerMaxspeed { slot, maxspeed } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_maxspeed(g, eng, slot, maxspeed);
                } else {
                    let id = eng.client_edict(slot);
                    if let Some(v) = eng.ent_mut(id) {
                        v.max_speed = maxspeed;
                    }
                }
            }
            EngineOp::SetPlayerGravity { slot, gravity } => {
                let _ = cs_hooks::set_player_gravity(eng, slot, gravity);
            }
            EngineOp::SetPlayerFootsteps { slot, silent } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_footsteps(g, slot, silent);
                }
            }
            EngineOp::SetPlayerRendering {
                slot,
                fx,
                rgb,
                mode,
                amount,
            } => {
                let _ = cs_hooks::set_player_rendering(eng, slot, fx, rgb, mode, amount);
            }
            EngineOp::SetPlayerModel { slot, model } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_player_model(g, eng, slot, &model);
                }
            }
            EngineOp::ResetPlayerModel { slot } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::reset_player_model(g, eng, slot);
                }
            }
            EngineOp::GiveItem { slot, item } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::give_item(g, eng, slot, &item);
                }
            }
            EngineOp::StripUserWeapons { slot } => {
                if let Some(g) = game.as_deref_mut() {
                    cs_hooks::strip_user_weapons(g, eng, slot);
                }
            }
            EngineOp::SetWeaponClip {
                slot,
                weapon_id,
                clip,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_weapon_clip(g, slot, weapon_id, clip);
                }
            }
            EngineOp::SetUserBpAmmo {
                slot,
                weapon_id,
                amount,
            } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_user_bpammo(g, eng, slot, weapon_id, amount);
                }
            }
            EngineOp::SetUserDefuser { slot, has } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_user_defuser(g, eng, slot, has);
                }
            }
            EngineOp::SetUserNvg { slot, has } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::set_user_nvg(g, eng, slot, has);
                }
            }
            EngineOp::DropSlot { slot, inv_slot } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::drop_slot(g, eng, slot, inv_slot);
                }
            }
            EngineOp::RegisterCustomWeapon(spec) => {
                if let Some(g) = game.as_deref_mut() {
                    cs_hooks::register_custom_weapon(g, Some(eng), spec);
                } else {
                    let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                    core.pending_custom_weapons.push(spec);
                }
            }
            EngineOp::GiveCustomWeapon { slot, id_name } => {
                if let Some(g) = game.as_deref_mut() {
                    let _ = cs_hooks::give_custom_weapon(g, eng, slot, &id_name);
                }
            }
            EngineOp::EmitVfx(vfx) => {
                cs_hooks::emit_vfx(eng, &vfx);
            }
            EngineOp::MenuDisplay(spec) => {
                let rendered = {
                    let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                    let mut svc = core.services.lock();
                    svc.menus
                        .display(spec.slot, spec.menu_id, spec.page, spec.time_sec)
                };
                if let Some(rendered) = rendered {
                    send_rendered_menu(eng, &rendered);
                }
            }
            EngineOp::HudMessage(spec) => {
                cs_hooks::send_hud_message(eng, &spec);
            }
            EngineOp::DhudMessage(spec) => {
                cs_hooks::send_dhud_message(eng, &spec);
            }
            EngineOp::ShowMotd(spec) => {
                cs_hooks::send_motd_window(eng, &spec);
            }
            EngineOp::ScreenFade(spec) => {
                cs_hooks::send_screen_fade(eng, &spec);
            }
            EngineOp::ScreenShake(spec) => {
                cs_hooks::send_screen_shake(eng, &spec);
            }
            EngineOp::BarTime(spec) => {
                if let Some(g) = game.as_deref_mut() {
                    cs_hooks::send_bar_time(g, eng, &spec);
                } else {
                    let _ = eng
                        .send_usermsg(MsgDest::One(spec.slot), &CsUserMsg::BarTime(spec.seconds));
                }
            }
            EngineOp::RpcEmitEvent(ev) => {
                dispatch_rpc_event_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    &ev.event_name,
                    &ev.payload_json,
                    ev.args,
                );
            }
            EngineOp::HttpPostJson(spec) => {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                let allowed = core
                    .mods
                    .get(mod_id)
                    .map(|m| m.package.manifest.http_hosts.clone())
                    .unwrap_or_default();
                if let Err(err) = core.webhooks.enqueue(mod_id, &allowed, spec) {
                    warn!(mod_id, %err, "rejected webhook request");
                }
            }
        }
    }
}

const MAX_SERVER_EXEC_DEPTH: u8 = 4;
const MAX_SERVER_EXEC_CFG_BYTES: usize = 256 * 1024;

fn clip_console_line(raw: &str) -> &str {
    let line = raw.split('\0').next().unwrap_or("");
    let mut end = line.len().min(cs_engine::MAX_CONSOLE_LINE);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

fn split_single_line_commands(raw_line: &str, cmds: &mut Vec<String>) {
    let line = clip_console_line(raw_line);
    let bytes = line.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_quotes = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            in_quotes = !in_quotes;
            i += 1;
            continue;
        }
        if !in_quotes {
            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    cmds.push(seg.to_string());
                }
                return;
            }
            if b == b';' {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    cmds.push(seg.to_string());
                }
                i += 1;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if start < line.len() {
        let seg = line[start..].trim();
        if !seg.is_empty() {
            cmds.push(seg.to_string());
        }
    }
}

/// Splits a GoldSrc `server_exec` command buffer into individual commands (`Cbuf_Execute` style):
/// - clips at the first NUL byte and at [`cs_engine::MAX_CONSOLE_LINE`] bytes on a char boundary;
/// - splits physical lines on `\n`/`\r` first so an unclosed `"` never swallows subsequent lines;
/// - splits on `;` outside `"..."` quotes while preserving `;` and `//` inside quotes verbatim;
/// - strips `//` comments outside quotes through the end of the current line.
pub fn split_server_exec_commands(line: &str) -> Vec<String> {
    let clipped = clip_console_line(line);
    let mut cmds = Vec::new();
    for phys_line in clipped.split(['\n', '\r']) {
        split_single_line_commands(phys_line, &mut cmds);
    }
    cmds
}

/// Splits a multi-line `.cfg`/`.rc` buffer loaded by `exec` (up to [`MAX_SERVER_EXEC_CFG_BYTES`])
/// line-by-line, clipping each individual command line to [`cs_engine::MAX_CONSOLE_LINE`] and
/// resetting quote state on every newline (matching `cs-engine/src/cfgexec.rs`).
pub fn split_server_exec_cfg(cfg_text: &str) -> Vec<String> {
    let text = cfg_text.split('\0').next().unwrap_or("");
    let mut end = text.len().min(MAX_SERVER_EXEC_CFG_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut cmds = Vec::new();
    for phys_line in text[..end].split(['\n', '\r']) {
        split_single_line_commands(phys_line, &mut cmds);
    }
    cmds
}

fn resolve_exec_cfg_name(raw: &str) -> Option<String> {
    let name = raw.trim();
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.contains("..")
        || name.contains(':')
        || name.contains('\0')
    {
        return None;
    }
    let normalized = name.replace('\\', "/");
    if normalized
        .split('/')
        .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    let lower = normalized.to_ascii_lowercase();
    if !(lower.ends_with(".cfg") || lower.ends_with(".rc")) {
        return None;
    }
    Some(normalized)
}

fn find_server_exec_client(eng: &EngineApi<'_>, query: &str) -> Option<u8> {
    let q = query.trim().trim_matches('"');
    if q.is_empty() {
        return None;
    }
    let max_clients = eng.max_clients();
    if let Some(rest) = q.strip_prefix('#') {
        let uid: i32 = rest.parse().ok()?;
        if let Some(slot) = (0..max_clients).find(|&s| {
            (eng.is_client_active(s) || !eng.client_auth_id(s).is_empty())
                && eng.client_userid(s) == uid
        }) {
            return Some(slot);
        }
        if uid >= 1 && uid <= i32::from(max_clients) {
            let slot = (uid - 1) as u8;
            if eng.is_client_active(slot) || !eng.client_auth_id(slot).is_empty() {
                return Some(slot);
            }
        }
        return None;
    }
    if let Ok(slot_1based) = q.parse::<u8>()
        && slot_1based >= 1
        && slot_1based <= max_clients
    {
        let slot = slot_1based - 1;
        if eng.is_client_active(slot) || !eng.client_auth_id(slot).is_empty() {
            return Some(slot);
        }
    }
    if let Some(slot) = (0..max_clients).find(|&s| {
        let auth = eng.client_auth_id(s);
        !auth.is_empty() && auth.eq_ignore_ascii_case(q)
    }) {
        return Some(slot);
    }
    let q_low = q.to_ascii_lowercase();
    if let Some(slot) = (0..max_clients).find(|&s| {
        eng.is_client_active(s)
            && eng
                .client_key(s, "name")
                .is_some_and(|n| n.eq_ignore_ascii_case(q))
    }) {
        return Some(slot);
    }
    let matches: Vec<u8> = (0..max_clients)
        .filter(|&s| {
            eng.is_client_active(s)
                && eng
                    .client_key(s, "name")
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&q_low))
        })
        .collect();
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

fn kick_client_with_hook(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    slot: u8,
    reason: &str,
) {
    let ev = ActiveEvent {
        i32_args: [i32::from(slot), 0, 0, 0, 0, 0],
        str_args: [reason.to_string(), String::new(), String::new()],
        ..Default::default()
    };
    let res = dispatch_hook_core(core_arc, game, eng, HookId::EngKick, HookPhase::Pre, &ev);
    if res.action != HookAction::Supercede {
        eng.kick(slot, reason);
    }
}

fn plant_armed_c4_at(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    origin: Vec3,
    timer_override: Option<f32>,
) {
    let Some(g) = game else {
        return;
    };
    // Remove any previously planted C4 entities before placing the new armed bomb.
    let old_c4s: Vec<EdictId> = eng
        .entity_ids()
        .into_iter()
        .filter(|&eid| {
            eng.private::<Box<dyn cs_game::GameEntity>>(eid)
                .is_some_and(|e| e.is_planted_c4())
        })
        .collect();
    for eid in old_c4s {
        eng.remove_entity(eid);
    }

    let Some(tmp_id) = eng.create_entity("weapon_c4") else {
        return;
    };
    let timer_secs = timer_override
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or_else(|| {
            let cv = eng.cvar_f32("mp_c4timer");
            if cv.is_finite() && cv >= 10.0 {
                cv
            } else {
                45.0
            }
        })
        .clamp(10.0, 90.0);
    if let Some(v) = eng.ent_mut(tmp_id) {
        v.origin = origin;
        v.targetname = "__csmod_plant_c4".to_string();
        v.speed = timer_secs;
    }
    let Some(mut ent) = cs_game::create_entity("weapon_c4") else {
        eng.remove_entity(tmp_id);
        return;
    };
    if !ent.spawn(eng, tmp_id, &[]) {
        eng.remove_entity(tmp_id);
        return;
    }

    // `WorldWeapon::use_` checks `g.players[0].is_some()`; temporarily borrow any connected player
    // slot if slot 0 is vacant so scripted planting still succeeds cleanly.
    let swapped_slot = if g.players[0].is_none() {
        let first_some = g.players.iter().position(Option::is_some);
        if let Some(s) = first_some {
            g.players.swap(0, s);
            Some(s)
        } else {
            None
        }
    } else {
        None
    };

    ent.use_(
        g,
        eng,
        tmp_id,
        None,
        None,
        cs_game::entity::UseType::Toggle,
        0.0,
    );

    if let Some(s) = swapped_slot {
        g.players.swap(0, s);
    }
    if eng.ent(tmp_id).is_some() {
        eng.remove_entity(tmp_id);
    }

    let planted_id = eng.entity_ids().into_iter().find(|&eid| {
        eng.private::<Box<dyn cs_game::GameEntity>>(eid)
            .is_some_and(|e| e.is_planted_live_c4())
    });
    if let Some(c4_id) = planted_id {
        let planted_origin = eng.ent(c4_id).map_or(origin, |v| v.origin);
        let _ = eng.send_usermsg(
            MsgDest::All,
            &CsUserMsg::BombDrop {
                origin: planted_origin,
                planted: true,
            },
        );
        let _ = eng.send_usermsg(
            MsgDest::All,
            &CsUserMsg::Scenario {
                active: true,
                sprite: "bombticking".to_string(),
                alpha: 255,
                flash: Some((140, 0)),
            },
        );
        let _ = eng.send_usermsg(
            MsgDest::All,
            &CsUserMsg::SendAudio {
                sender_id: 0,
                audio_code: "%!MRAD_BOMBPL".to_string(),
                pitch: 100,
            },
        );
        let _ = eng.send_usermsg(
            MsgDest::All,
            &CsUserMsg::TextMsg {
                dest: 4,
                message: "#Bomb_Planted".to_string(),
                params: Vec::new(),
            },
        );
        let ev = ActiveEvent {
            i32_args: [0, i32::from(c4_id.index), 0, 0, 0, 0],
            ..Default::default()
        };
        let _ = dispatch_hook_core(
            core_arc,
            Some(g),
            eng,
            HookId::BombPlanted,
            HookPhase::Post,
            &ev,
        );
    }
}

fn load_server_exec_cfg(core_arc: &Arc<Mutex<ServerModHostCore>>, rel: &str) -> Option<String> {
    let (configs_dir, mods_dir, from_storage) = {
        let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
        let from_storage = core.storage.load(&format!("cfg:{rel}"));
        (
            core.configs_dir.clone(),
            core.mods_dir.clone(),
            from_storage,
        )
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        let mut candidates = Vec::new();
        if let Some(ref cfg_dir) = configs_dir {
            candidates.push(cfg_dir.join(rel));
            candidates.push(cfg_dir.join("configs").join(rel));
        }
        if let Some(ref m_dir) = mods_dir {
            candidates.push(m_dir.join(rel));
            if let Some(parent) = m_dir.parent() {
                candidates.push(parent.join(rel));
            }
        }
        for path in candidates {
            if let Ok(meta) = std::fs::metadata(&path)
                && meta.is_file()
                && meta.len() <= MAX_SERVER_EXEC_CFG_BYTES as u64
                && let Ok(bytes) = std::fs::read(&path)
            {
                return Some(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (configs_dir, mods_dir);
    from_storage.filter(|s| s.len() <= MAX_SERVER_EXEC_CFG_BYTES)
}

fn execute_server_exec_line(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    line: &str,
    depth: u8,
) {
    if depth >= MAX_SERVER_EXEC_DEPTH {
        return;
    }
    for cmd_str in split_server_exec_commands(line) {
        execute_server_exec_single(core_arc, game.as_deref_mut(), eng, &cmd_str, depth);
    }
}

fn execute_server_exec_cfg(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    cfg_text: &str,
    depth: u8,
) {
    if depth >= MAX_SERVER_EXEC_DEPTH {
        return;
    }
    for cmd_str in split_server_exec_cfg(cfg_text) {
        execute_server_exec_single(core_arc, game.as_deref_mut(), eng, &cmd_str, depth);
    }
}

fn execute_server_exec_single(
    core_arc: &Arc<Mutex<ServerModHostCore>>,
    mut game: Option<&mut GameState>,
    eng: &mut EngineApi<'_>,
    cmd_str: &str,
    depth: u8,
) {
    let argv = cs_proto48::handshake::tokenize_goldsrc_line(cmd_str);
    let Some(first) = argv.first() else {
        return;
    };
    let verb = first.to_ascii_lowercase();
    match verb.as_str() {
        "changelevel" | "changelevel2" | "map" => {
            if let Some(map) = argv.get(1)
                && cs_engine::valid_map_name(map)
            {
                let ev = ActiveEvent {
                    str_args: [map.clone(), String::new(), String::new()],
                    ..Default::default()
                };
                let res = dispatch_hook_core(
                    core_arc,
                    game.as_deref_mut(),
                    eng,
                    HookId::EngChangeLevel,
                    HookPhase::Pre,
                    &ev,
                );
                if res.action != HookAction::Supercede {
                    let _ = eng.change_level(map);
                }
            }
        }
        "kick" => {
            if let Some(target) = argv.get(1)
                && let Some(slot) = find_server_exec_client(eng, target)
            {
                let reason = if argv.len() > 2 {
                    argv[2..].join(" ")
                } else {
                    "Kicked".to_string()
                };
                kick_client_with_hook(core_arc, game, eng, slot, &reason);
            }
        }
        "banid" => {
            let Some(minutes) = argv
                .get(1)
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|m| m.is_finite() && *m >= 0.0)
            else {
                return;
            };
            let Some(target) = argv.get(2) else {
                return;
            };
            let kick_after = argv.get(3).is_some_and(|s| s.eq_ignore_ascii_case("kick"));
            let (auth_id, direct_slot) = if target.starts_with('#') {
                let Some(slot) = find_server_exec_client(eng, target) else {
                    return;
                };
                (eng.client_auth_id(slot).to_string(), Some(slot))
            } else {
                let matched_slot = (0..eng.max_clients()).find(|&s| {
                    let a = eng.client_auth_id(s);
                    !a.is_empty() && a.eq_ignore_ascii_case(target)
                });
                (target.clone(), matched_slot)
            };
            if auth_id.is_empty() {
                return;
            }
            let added = {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                core.ban_list.add_id(minutes, &auth_id, eng.time()).is_ok()
            };
            if added && kick_after {
                let mut to_kick = Vec::new();
                for s in 0..eng.max_clients() {
                    let a = eng.client_auth_id(s);
                    if !a.is_empty() && a.eq_ignore_ascii_case(&auth_id) {
                        to_kick.push(s);
                    }
                }
                if let Some(ds) = direct_slot
                    && !to_kick.contains(&ds)
                {
                    to_kick.push(ds);
                }
                for slot in to_kick {
                    kick_client_with_hook(
                        core_arc,
                        game.as_deref_mut(),
                        eng,
                        slot,
                        "Kicked and banned",
                    );
                }
            }
        }
        "removeid" => {
            if let Some(auth_id) = argv.get(1) {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                let _ = core.ban_list.remove_id(auth_id);
            }
        }
        "addip" => {
            if let (Some(minutes), Some(pattern)) = (
                argv.get(1)
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|m| m.is_finite() && *m >= 0.0),
                argv.get(2),
            ) {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                let _ = core.ban_list.add_ip(minutes, pattern, eng.time());
            }
        }
        "removeip" => {
            if let Some(pattern) = argv.get(1) {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                let _ = core.ban_list.remove_ip(pattern);
            }
        }
        "exec" => {
            if let Some(raw_name) = argv.get(1)
                && let Some(rel) = resolve_exec_cfg_name(raw_name)
                && let Some(cfg_text) = load_server_exec_cfg(core_arc, &rel)
            {
                execute_server_exec_cfg(core_arc, game, eng, &cfg_text, depth + 1);
            }
        }
        "say" => {
            if argv.len() > 1 {
                let msg = CsUserMsg::SayText {
                    sender_id: 0,
                    text: format!("Console: {}\n", argv[1..].join(" ")),
                    params: Vec::new(),
                };
                let _ = eng.send_usermsg(MsgDest::All, &msg);
            }
        }
        "echo" => {
            eng.log_print(&argv[1..].join(" "));
        }
        "csmod_plant_c4" => {
            if let (Some(x), Some(y), Some(z)) = (
                argv.get(1).and_then(|s| s.parse::<f32>().ok()),
                argv.get(2).and_then(|s| s.parse::<f32>().ok()),
                argv.get(3).and_then(|s| s.parse::<f32>().ok()),
            ) && x.is_finite()
                && y.is_finite()
                && z.is_finite()
            {
                let timer_override = argv.get(4).and_then(|s| s.parse::<f32>().ok());
                plant_armed_c4_at(core_arc, game, eng, Vec3::new(x, y, z), timer_override);
            }
        }
        "mod_pause" => {
            if let Some(target) = argv.get(1) {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(m) = core.mods.get_mut(target)
                    && m.status == ModStatus::Active
                {
                    m.status = ModStatus::Paused;
                    core.sync_hook_mask();
                }
            }
        }
        "mod_unpause" => {
            if let Some(target) = argv.get(1) {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(m) = core.mods.get_mut(target)
                    && m.status == ModStatus::Paused
                {
                    m.status = ModStatus::Active;
                    core.sync_hook_mask();
                }
            }
        }
        "mod_unload" => {
            if let Some(target) = argv.get(1) {
                let mut core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                core.hooks.unregister_mod(target);
                core.sync_hook_mask();
                core.timers.retain(|t| t.mod_id != *target);
                core.load_order.retain(|id| id != target);
                #[cfg(not(target_arch = "wasm32"))]
                core.py_watch.remove(target);
                {
                    let mut svc = core.services.lock();
                    svc.menus.clear_owner(target);
                    svc.rpc.unregister_owner(target);
                }
                if let Some(m) = core.mods.get_mut(target) {
                    m.instance = None;
                    m.status = ModStatus::Unloaded;
                }
            }
        }
        _ => {
            if argv.len() >= 2 && eng.cvar_str(first).is_some() {
                eng.set_cvar(first, &argv[1]);
                return;
            }
            if let Some(Some(_)) =
                with_amxx_core(core_arc, game.as_deref_mut(), eng, |amxx, eng, hooks| {
                    amxx.dispatch_server_command(eng, hooks, &argv)
                })
            {
                return;
            }
            let ev = ActiveEvent {
                str_args: [
                    first.clone(),
                    argv.get(1).cloned().unwrap_or_default(),
                    argv.join(" "),
                ],
                ..Default::default()
            };
            let pre = dispatch_hook_core(
                core_arc,
                game.as_deref_mut(),
                eng,
                HookId::ServerCommand,
                HookPhase::Pre,
                &ev,
            );
            if pre.action != HookAction::Supercede && pre.action != HookAction::Handled {
                let _ = dispatch_hook_core(
                    core_arc,
                    game,
                    eng,
                    HookId::ServerCommand,
                    HookPhase::Post,
                    &ev,
                );
            }
        }
    }
}

#[derive(Debug)]
pub struct HookDispatchResult {
    pub action: HookAction,
    pub override_i32: Option<i32>,
    pub override_i32_2: Option<i32>,
    pub override_f32: Option<f32>,
    pub override_str: Option<String>,
}

impl Default for HookDispatchResult {
    fn default() -> Self {
        Self {
            action: HookAction::Continue,
            override_i32: None,
            override_i32_2: None,
            override_f32: None,
            override_str: None,
        }
    }
}

/// [`CsHookSink`] installed into [`CsGame`] by [`ModdedGame<CsGame>`] to dispatch every ReAPI
/// Pre/Post gameplay hook into [`ServerModHost`].
struct ServerModHostSink {
    core: Arc<Mutex<ServerModHostCore>>,
}

impl CsHookSink for ServerModHostSink {
    fn on_player_spawn(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut PlayerSpawnCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), 0, 0, 0, 0, 0],
            ..Default::default()
        };
        let wasm_act =
            dispatch_hook_core(&self.core, Some(g), eng, HookId::PlayerSpawn, phase, &ev).action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let ent = u16::from(ctx.slot) + 1;
        let amxx_res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_spawn(eng, hooks, ent, "player", post)
        });
        if amxx_res.is_none() && post {
            push_amxx_post_hook_core(
                &self.core,
                PendingAmxxPostHook::Spawn(ent, "player".to_string()),
            );
        }
        if !post && amxx_res.unwrap_or(0) >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_player_take_damage(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut PlayerTakeDamageCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.victim),
                ctx.attacker.map_or(-1, i32::from),
                i32::from(ctx.hitgroup),
                i32::from(ctx.weapon_id),
                ctx.damage_bits as i32,
                i32::from(ctx.team_attack),
            ],
            f32_args: [ctx.damage, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        let res = dispatch_hook_core(
            &self.core,
            Some(g),
            eng,
            HookId::PlayerTakeDamage,
            phase,
            &ev,
        );
        let mut overridden = false;
        if phase == HookPhase::Pre {
            if res.action == HookAction::Supercede {
                return HookAction::Supercede;
            }
            if res.action == HookAction::Override {
                overridden = true;
                if let Some(dmg) = res.override_f32 {
                    ctx.damage = dmg.max(0.0);
                }
                if let Some(hg) = res.override_i32 {
                    ctx.hitgroup = hg.clamp(0, 15) as u8;
                }
            }
        }
        let post = phase == HookPhase::Post;
        let victim_ent = u16::from(ctx.victim) + 1;
        let attacker_ent = ctx.attacker.map_or(0, |a| u16::from(a) + 1);
        let amxx_res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            let r = amxx.dispatch_ham_take_damage_mut(
                eng,
                hooks,
                victim_ent,
                "player",
                attacker_ent,
                attacker_ent,
                ctx.damage,
                ctx.damage_bits as i32,
                post,
            );
            if post {
                amxx.dispatch_client_damage(
                    eng,
                    hooks,
                    ctx.attacker,
                    ctx.victim,
                    ctx.damage.round() as i32,
                    i32::from(ctx.weapon_id),
                    i32::from(ctx.hitgroup),
                    ctx.team_attack,
                );
            }
            r
        });
        if !post && let Some((ham_ret, new_dmg, new_bits)) = amxx_res {
            if ham_ret >= HAM_SUPERCEDE {
                return HookAction::Supercede;
            }
            if let Some(d) = new_dmg {
                ctx.damage = d.max(0.0);
                overridden = true;
            }
            if let Some(b) = new_bits {
                ctx.damage_bits = b as u32;
                overridden = true;
            }
        }
        if overridden {
            HookAction::Override
        } else {
            res.action
        }
    }

    fn on_player_killed(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut PlayerKilledCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.victim),
                ctx.killer.map_or(-1, i32::from),
                i32::from(ctx.weapon_id),
                i32::from(ctx.hitgroup),
                i32::from(ctx.headshot),
                i32::from(ctx.team_kill),
            ],
            str_args: [ctx.weapon_name.clone(), String::new(), String::new()],
            ..Default::default()
        };
        let res = dispatch_hook_core(&self.core, Some(g), eng, HookId::PlayerKilled, phase, &ev);
        if phase == HookPhase::Pre && res.action == HookAction::Supercede {
            return HookAction::Supercede;
        }
        if phase == HookPhase::Post {
            let _ = dispatch_hook_core(&self.core, Some(g), eng, HookId::PlayerDeath, phase, &ev);
        }
        let post = phase == HookPhase::Post;
        let victim_ent = u16::from(ctx.victim) + 1;
        let killer_ent = ctx.killer.map_or(0, |k| u16::from(k) + 1);
        let amxx_res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            let r = amxx.dispatch_ham_killed(eng, hooks, victim_ent, "player", killer_ent, 0, post);
            if post {
                amxx.dispatch_client_death(
                    eng,
                    hooks,
                    ctx.killer,
                    ctx.victim,
                    i32::from(ctx.weapon_id),
                    i32::from(ctx.hitgroup),
                    ctx.team_kill,
                );
            }
            r
        });
        if amxx_res.is_none() && post {
            push_amxx_post_hook_core(
                &self.core,
                PendingAmxxPostHook::Killed {
                    victim: victim_ent,
                    killer: killer_ent,
                    killer_slot: ctx.killer,
                    victim_slot: ctx.victim,
                    weapon_id: i32::from(ctx.weapon_id),
                    hitgroup: i32::from(ctx.hitgroup),
                    team_kill: ctx.team_kill,
                },
            );
        }
        if !post && amxx_res.unwrap_or(0) >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        res.action
    }

    fn on_player_pre_think(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut PlayerPreThinkCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.slot),
                i32::from(ctx.buttons),
                i32::from(ctx.oldbuttons),
                0,
                0,
                0,
            ],
            ..Default::default()
        };
        let wasm_act =
            dispatch_hook_core(&self.core, Some(g), eng, HookId::PlayerPreThink, phase, &ev).action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let amxx_ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_client_pre_think(eng, hooks, ctx.slot, post)
        })
        .unwrap_or(0);
        if !post && amxx_ret >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_player_post_think(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut PlayerPostThinkCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), 0, 0, 0, 0, 0],
            ..Default::default()
        };
        let wasm_act = dispatch_hook_core(
            &self.core,
            Some(g),
            eng,
            HookId::PlayerPostThink,
            phase,
            &ev,
        )
        .action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let amxx_ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_client_post_think(eng, hooks, ctx.slot, post)
        })
        .unwrap_or(0);
        if !post && amxx_ret >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_player_jump(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut PlayerJumpCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), 0, 0, 0, 0, 0],
            ..Default::default()
        };
        let wasm_act =
            dispatch_hook_core(&self.core, Some(g), eng, HookId::PlayerJump, phase, &ev).action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let amxx_ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_player_jump(eng, hooks, u16::from(ctx.slot) + 1, post)
        })
        .unwrap_or(0);
        if !post && amxx_ret >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_players_should_collide(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        ctx: &mut PlayersShouldCollideCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.slot_a),
                i32::from(ctx.slot_b),
                i32::from(ctx.should_collide),
                0,
                0,
                0,
            ],
            ..Default::default()
        };
        let res = dispatch_hook_core(
            &self.core,
            Some(g),
            eng,
            HookId::PlayersShouldCollide,
            HookPhase::Pre,
            &ev,
        );
        if matches!(res.action, HookAction::Override | HookAction::Supercede) {
            if let Some(v) = res.override_i32 {
                ctx.should_collide = v != 0;
            } else if res.action == HookAction::Supercede {
                ctx.should_collide = false;
            }
        }
        res.action
    }

    fn on_can_buy_item(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut CanBuyItemCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.slot),
                i32::from(ctx.item_id),
                ctx.price,
                0,
                0,
                0,
            ],
            ..Default::default()
        };
        let res = dispatch_hook_core(&self.core, Some(g), eng, HookId::CanBuyItem, phase, &ev);
        if phase == HookPhase::Pre
            && res.action == HookAction::Override
            && let Some(new_price) = res.override_i32
        {
            ctx.price = new_price.max(0);
        }
        res.action
    }

    fn on_can_have_player_item(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut CanHavePlayerItemCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), i32::from(ctx.weapon_id), 0, 0, 0, 0],
            ..Default::default()
        };
        let wasm_act = dispatch_hook_core(
            &self.core,
            Some(g),
            eng,
            HookId::CanHavePlayerItem,
            phase,
            &ev,
        )
        .action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(ctx.weapon_id);
        let wpn_ent = encode_weapon_ent(ctx.slot, ctx.weapon_id) as u16;
        let player_ent = u16::from(ctx.slot) + 1;
        let amxx_res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_item_attach_to_player(eng, hooks, wpn_ent, cls, player_ent, post)
        });
        if amxx_res.is_none() && post {
            push_amxx_post_hook_core(
                &self.core,
                PendingAmxxPostHook::ItemAttachToPlayer(wpn_ent, cls.to_string(), player_ent),
            );
        }
        if !post && amxx_res.unwrap_or(0) >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_weapon_deploy(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut WeaponEventCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), i32::from(ctx.weapon_id), 0, 0, 0, 0],
            ..Default::default()
        };
        let wasm_act =
            dispatch_hook_core(&self.core, Some(g), eng, HookId::WeaponDeploy, phase, &ev).action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(ctx.weapon_id);
        let wpn_ent = encode_weapon_ent(ctx.slot, ctx.weapon_id) as u16;
        let amxx_res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_item_deploy(eng, hooks, wpn_ent, cls, post)
        });
        if amxx_res.is_none() && post {
            push_amxx_post_hook_core(
                &self.core,
                PendingAmxxPostHook::ItemDeploy(wpn_ent, cls.to_string()),
            );
        }
        if !post && amxx_res.unwrap_or(0) >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_weapon_primary_attack(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut WeaponEventCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), i32::from(ctx.weapon_id), 0, 0, 0, 0],
            ..Default::default()
        };
        let wasm_act = dispatch_hook_core(
            &self.core,
            Some(g),
            eng,
            HookId::WeaponPrimaryAttack,
            phase,
            &ev,
        )
        .action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(ctx.weapon_id);
        let wpn_ent = encode_weapon_ent(ctx.slot, ctx.weapon_id) as u16;
        let amxx_ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_weapon_primary_attack(eng, hooks, wpn_ent, cls, post)
        })
        .unwrap_or(0);
        if !post && amxx_ret >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_weapon_reload(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut WeaponEventCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), i32::from(ctx.weapon_id), 0, 0, 0, 0],
            ..Default::default()
        };
        let wasm_act =
            dispatch_hook_core(&self.core, Some(g), eng, HookId::WeaponReload, phase, &ev).action;
        if phase == HookPhase::Pre && wasm_act == HookAction::Supercede {
            return HookAction::Supercede;
        }
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(ctx.weapon_id);
        let wpn_ent = encode_weapon_ent(ctx.slot, ctx.weapon_id) as u16;
        let amxx_ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_weapon_reload(eng, hooks, wpn_ent, cls, post)
        })
        .unwrap_or(0);
        if !post && amxx_ret >= HAM_SUPERCEDE {
            return HookAction::Supercede;
        }
        wasm_act
    }

    fn on_player_say(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut PlayerSayCtx,
    ) -> HookAction {
        if phase == HookPhase::Pre {
            let handled_lang = {
                let mut core = self.core.lock().unwrap_or_else(|e| e.into_inner());
                let services = core.services.clone();
                let mut svc = services.lock();
                handle_lang_chat_command(
                    &mut svc.lang,
                    eng,
                    ctx.slot,
                    &ctx.message,
                    &mut *core.storage,
                )
            };
            if handled_lang {
                return HookAction::Supercede;
            }
        }
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), i32::from(ctx.team_only), 0, 0, 0, 0],
            str_args: [ctx.message.clone(), String::new(), String::new()],
            ..Default::default()
        };
        let res = dispatch_hook_core(&self.core, Some(g), eng, HookId::PlayerSay, phase, &ev);
        if phase == HookPhase::Pre
            && res.action == HookAction::Override
            && let Some(rewritten) = res.override_str
        {
            ctx.message = rewritten;
        }
        res.action
    }

    fn on_menu_select(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut MenuSelectCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.slot),
                ctx.menu_id as i32,
                ctx.item_index as i32,
                0,
                0,
                0,
            ],
            str_args: [ctx.info.clone(), String::new(), String::new()],
            ..Default::default()
        };
        dispatch_hook_core(&self.core, Some(g), eng, HookId::MenuSelect, phase, &ev).action
    }

    fn on_freeze_time_end(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
    ) -> HookAction {
        let ev = ActiveEvent::default();
        dispatch_hook_core(&self.core, Some(g), eng, HookId::FreezeTimeEnd, phase, &ev).action
    }

    fn on_round_start(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut RoundStartCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [ctx.round_num as i32, 0, 0, 0, 0, 0],
            ..Default::default()
        };
        dispatch_hook_core(&self.core, Some(g), eng, HookId::RoundStart, phase, &ev).action
    }

    fn on_round_end(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut RoundEndCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.winner),
                i32::from(ctx.reason),
                ctx.bonus,
                0,
                0,
                0,
            ],
            ..Default::default()
        };
        dispatch_hook_core(&self.core, Some(g), eng, HookId::RoundEnd, phase, &ev).action
    }

    fn on_bomb_planting(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut BombEventCtx,
    ) -> HookAction {
        dispatch_bomb_hook(&self.core, g, eng, HookId::BombPlanting, phase, ctx)
    }

    fn on_bomb_planted(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut BombEventCtx,
    ) -> HookAction {
        dispatch_bomb_hook(&self.core, g, eng, HookId::BombPlanted, phase, ctx)
    }

    fn on_bomb_defusing(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut BombEventCtx,
    ) -> HookAction {
        dispatch_bomb_hook(&self.core, g, eng, HookId::BombDefusing, phase, ctx)
    }

    fn on_bomb_defused(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut BombEventCtx,
    ) -> HookAction {
        dispatch_bomb_hook(&self.core, g, eng, HookId::BombDefused, phase, ctx)
    }

    fn on_bomb_exploded(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut BombEventCtx,
    ) -> HookAction {
        dispatch_bomb_hook(&self.core, g, eng, HookId::BombExploded, phase, ctx)
    }

    fn on_hostage_touched(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut HostageEventCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), i32::from(ctx.ent_index), 0, 0, 0, 0],
            ..Default::default()
        };
        dispatch_hook_core(&self.core, Some(g), eng, HookId::HostageTouched, phase, &ev).action
    }

    fn on_hostage_rescued(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut HostageEventCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(ctx.slot), i32::from(ctx.ent_index), 0, 0, 0, 0],
            ..Default::default()
        };
        dispatch_hook_core(&self.core, Some(g), eng, HookId::HostageRescued, phase, &ev).action
    }

    fn on_grenade_throw(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut GrenadeThrowCtx,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.slot),
                i32::from(ctx.weapon_id),
                i32::from(ctx.ent_index),
                0,
                0,
                0,
            ],
            ..Default::default()
        };
        let act =
            dispatch_hook_core(&self.core, Some(g), eng, HookId::GrenadeThrow, phase, &ev).action;
        if phase == HookPhase::Post {
            let _ = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
                amxx.dispatch_grenade_throw(eng, hooks, ctx.slot, ctx.ent_index, ctx.weapon_id);
            });
        }
        act
    }

    fn on_entity_touch(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        toucher: EdictId,
        other: EdictId,
    ) -> HookAction {
        let ev = ActiveEvent {
            i32_args: [i32::from(toucher.index), i32::from(other.index), 0, 0, 0, 0],
            ..Default::default()
        };
        dispatch_hook_core(&self.core, Some(g), eng, HookId::Touch, phase, &ev).action
    }

    fn on_player_trace_attack(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        victim_slot: u8,
        attacker: Option<u8>,
        damage: &mut f32,
        dir: Vec3,
        damage_bits: &mut u32,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let victim_ent = u16::from(victim_slot) + 1;
        let attacker_ent = attacker.map_or(0, |a| u16::from(a) + 1);
        let amxx_res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_trace_attack_mut(
                eng,
                hooks,
                victim_ent,
                "player",
                attacker_ent,
                *damage,
                dir,
                *damage_bits as i32,
                post,
            )
        });
        if !post && let Some((ham_ret, new_dmg, new_bits)) = amxx_res {
            if ham_ret >= HAM_SUPERCEDE {
                return HookAction::Supercede;
            }
            let mut overridden = false;
            if let Some(d) = new_dmg {
                *damage = d.max(0.0);
                overridden = true;
            }
            if let Some(b) = new_bits {
                *damage_bits = b as u32;
                overridden = true;
            }
            if overridden {
                return HookAction::Override;
            }
        }
        HookAction::Continue
    }

    fn on_player_round_respawn(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        slot: u8,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let ent = u16::from(slot) + 1;
        let res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_cs_round_respawn(eng, hooks, ent, post)
        });
        if res.is_none() && post {
            push_amxx_post_hook_core(&self.core, PendingAmxxPostHook::CsRoundRespawn(ent));
        }
        if !post && res.unwrap_or(0) >= HAM_SUPERCEDE {
            HookAction::Supercede
        } else {
            HookAction::Continue
        }
    }

    fn on_player_reset_max_speed(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        slot: u8,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let ent = u16::from(slot) + 1;
        let res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_cs_player_reset_max_speed(eng, hooks, ent, post)
        });
        if res.is_none() && post {
            push_amxx_post_hook_core(&self.core, PendingAmxxPostHook::CsPlayerResetMaxSpeed(ent));
        }
        if !post && res.unwrap_or(0) >= HAM_SUPERCEDE {
            HookAction::Supercede
        } else {
            HookAction::Continue
        }
    }

    fn on_player_duck(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        slot: u8,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_player_duck(eng, hooks, u16::from(slot) + 1, post)
        })
        .unwrap_or(0);
        if !post && ret >= HAM_SUPERCEDE {
            HookAction::Supercede
        } else {
            HookAction::Continue
        }
    }

    fn on_weapon_secondary_attack(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut WeaponEventCtx,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(ctx.weapon_id);
        let wpn_ent = encode_weapon_ent(ctx.slot, ctx.weapon_id) as u16;
        let ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_weapon_secondary_attack(eng, hooks, wpn_ent, cls, post)
        })
        .unwrap_or(0);
        if !post && ret >= HAM_SUPERCEDE {
            HookAction::Supercede
        } else {
            HookAction::Continue
        }
    }

    fn on_weapon_idle(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut WeaponEventCtx,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(ctx.weapon_id);
        let wpn_ent = encode_weapon_ent(ctx.slot, ctx.weapon_id) as u16;
        let ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_weapon_idle(eng, hooks, wpn_ent, cls, post)
        })
        .unwrap_or(0);
        if !post && ret >= HAM_SUPERCEDE {
            HookAction::Supercede
        } else {
            HookAction::Continue
        }
    }

    fn on_weapon_holster(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        ctx: &mut WeaponEventCtx,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(ctx.weapon_id);
        let wpn_ent = encode_weapon_ent(ctx.slot, ctx.weapon_id) as u16;
        let res = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_item_holster(eng, hooks, wpn_ent, cls, post)
        });
        if res.is_none() && post {
            push_amxx_post_hook_core(
                &self.core,
                PendingAmxxPostHook::ItemHolster(wpn_ent, cls.to_string()),
            );
        }
        if !post && res.unwrap_or(0) >= HAM_SUPERCEDE {
            HookAction::Supercede
        } else {
            HookAction::Continue
        }
    }

    fn on_weapon_send_anim(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        phase: HookPhase,
        slot: u8,
        weapon_id: u8,
        anim: i32,
        skiplocal: bool,
    ) -> HookAction {
        let post = phase == HookPhase::Post;
        let cls = weapon_id_to_classname(weapon_id);
        let wpn_ent = encode_weapon_ent(slot, weapon_id) as u16;
        let ret = with_amxx_core(&self.core, Some(g), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_weapon_send_anim(
                eng,
                hooks,
                wpn_ent,
                cls,
                anim,
                i32::from(skiplocal),
                post,
            )
        })
        .unwrap_or(0);
        if !post && ret >= HAM_SUPERCEDE {
            HookAction::Supercede
        } else {
            HookAction::Continue
        }
    }
}

fn dispatch_bomb_hook(
    core: &Arc<Mutex<ServerModHostCore>>,
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    hook: HookId,
    phase: HookPhase,
    ctx: &BombEventCtx,
) -> HookAction {
    let ev = ActiveEvent {
        i32_args: [
            ctx.slot.map_or(-1, i32::from),
            i32::from(ctx.has_kit),
            0,
            0,
            0,
            0,
        ],
        f32_args: [ctx.origin[0], ctx.origin[1], ctx.origin[2], 0.0],
        ..Default::default()
    };
    let act = dispatch_hook_core(core, Some(g), eng, hook, phase, &ev).action;
    if phase == HookPhase::Post {
        let _ = with_amxx_core(core, Some(g), eng, |amxx, eng, hooks| match hook {
            HookId::BombPlanting => {
                if let Some(s) = ctx.slot {
                    amxx.dispatch_bomb_planting(eng, hooks, s);
                }
            }
            HookId::BombPlanted => {
                if let Some(s) = ctx.slot {
                    amxx.dispatch_bomb_planted(eng, hooks, s);
                }
            }
            HookId::BombDefusing => {
                if let Some(s) = ctx.slot {
                    amxx.dispatch_bomb_defusing(eng, hooks, s);
                }
            }
            HookId::BombDefused => {
                if let Some(s) = ctx.slot {
                    amxx.dispatch_bomb_defused(eng, hooks, s);
                }
            }
            HookId::BombExploded => {
                amxx.dispatch_bomb_explode(eng, hooks, ctx.slot, None);
            }
            _ => {}
        });
    }
    act
}

/// [`GameDll`] wrapper weaving [`ServerModHost`] pre/post hookchains (and automatic
/// [`CsHookSink`] attachment when wrapping [`CsGame`]) around any inner game.
pub struct ModdedGame<G: GameDll + 'static> {
    pub inner: G,
    pub host: ServerModHost,
    hook_mask: Arc<AtomicU64>,
    was_client_command_claimed: bool,
    pending_catalog_slots: BTreeSet<u8>,
}

impl<G: GameDll + 'static> ModdedGame<G> {
    pub fn new(mut inner: G, host: ServerModHost) -> Self {
        if let Some(cs_game) = (&mut inner as &mut dyn Any).downcast_mut::<CsGame>() {
            cs_game.set_hook_sink(Box::new(ServerModHostSink {
                core: host.core_arc(),
            }));
        }
        let hook_mask = host.hook_mask_arc();
        Self {
            inner,
            host,
            hook_mask,
            was_client_command_claimed: false,
            pending_catalog_slots: BTreeSet::new(),
        }
    }

    #[inline]
    fn has_low_hook(&self, hook: HookId) -> bool {
        let bit = hook as u32;
        bit < 64 && (self.hook_mask.load(Ordering::Acquire) & (1u64 << bit)) != 0
    }

    fn cs_state_mut(&mut self) -> Option<&mut GameState> {
        (&mut self.inner as &mut dyn Any)
            .downcast_mut::<CsGame>()
            .map(CsGame::state_mut)
    }

    fn is_cs_game(&self) -> bool {
        (&self.inner as &dyn Any).is::<CsGame>()
    }

    /// Applies any deferred CS mutations from `register_message` hooks and dispatches queued
    /// AMXX `register_event` callbacks with full mutable game state access.
    pub fn flush_amxx_post_call(&mut self, eng: &mut EngineApi<'_>) {
        let core_arc = self.host.core_arc();
        flush_amxx_post_call_core(&core_arc, self.cs_state_mut(), eng);
    }

    fn send_client_catalog(&self, eng: &mut EngineApi<'_>, slot: u8) {
        if !eng.client_supports_mods(slot) {
            return;
        }
        let catalog = self.host.client_catalog();
        let total = u8::try_from(catalog.len()).unwrap_or(u8::MAX);
        for (idx, (entry, _)) in catalog.into_iter().take(usize::from(u8::MAX)).enumerate() {
            let pkt = ModManifestPacket {
                mod_index: idx as u8,
                total_mods: total,
                entry,
            };
            if let Some(payload) = pkt.encode() {
                let _ = eng.send_mod_usermsg(MsgDest::One(slot), USERMSG_MOD_MANIFEST, &payload);
            }
        }
    }

    fn flush_client_chunk_requests(&mut self, eng: &mut EngineApi<'_>) {
        let reqs = {
            let mut core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut core.pending_client_requests)
        };
        if reqs.is_empty() {
            return;
        }
        let catalog = self.host.client_catalog();
        for (slot, mod_index, offset) in reqs {
            if !eng.client_supports_mods(slot) {
                continue;
            }
            let Some((_, bundle)) = catalog.get(usize::from(mod_index)) else {
                continue;
            };
            let off = offset as usize;
            if off >= bundle.len() {
                continue;
            }
            let end = (off + cs_mod_api::MOD_CHUNK_MAX_DATA).min(bundle.len());
            let pkt = ModChunkPacket {
                mod_index,
                offset,
                data: bundle[off..end].to_vec(),
            };
            if let Some(payload) = pkt.encode() {
                let _ = eng.send_mod_usermsg(MsgDest::One(slot), USERMSG_MOD_CHUNK, &payload);
            }
        }
    }
}

impl<G: GameDll + 'static> GameDll for ModdedGame<G> {
    fn usermsgs(&self) -> UserMsgRegistry {
        let mut reg = self.inner.usermsgs();
        let _ = reg.register_next(-1, USERMSG_MOD_MANIFEST);
        let _ = reg.register_next(-1, USERMSG_MOD_CHUNK);
        let _ = reg.register_next(-1, USERMSG_MOD_EVENT);
        for name in self.host.declared_custom_usermsgs() {
            let _ = reg.register_next(-1, &name);
        }
        reg
    }

    fn server_activate(&mut self, eng: &mut EngineApi<'_>) {
        let core_arc = self.host.core_arc();
        if !eng.has_usermsg_interceptor() {
            let (has_amxx, bridge) = {
                let core = core_arc.lock().unwrap_or_else(|e| e.into_inner());
                (Arc::clone(&core.has_amxx), Arc::clone(&core.amxx_bridge))
            };
            eng.set_usermsg_interceptor(Some(Box::new(ServerHostUserMsgInterceptor {
                has_amxx,
                bridge,
            })));
        }
        let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.on_server_activate_precache(eng, hooks);
        });

        let ev = ActiveEvent {
            i32_args: [i32::from(eng.max_clients()), 0, 0, 0, 0, 0],
            str_args: [eng.map_name().to_string(), String::new(), String::new()],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ServerActivate,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.server_activate(eng);
        }

        // Flush queued custom weapons and precache mod VFX sprites + custom weapon assets while
        // the engine's precache tables are still open (vanilla servers never hit this path).
        if let Some(cs_game) = (&mut self.inner as &mut dyn Any).downcast_mut::<CsGame>() {
            let pending_weapons = {
                let mut core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
                std::mem::take(&mut core.pending_custom_weapons)
            };
            for spec in pending_weapons {
                cs_hooks::register_custom_weapon(cs_game.state_mut(), Some(eng), spec);
            }
            cs_game.precache_mod_resources(eng);
        }

        if let Some(unhandled) =
            with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                amxx.on_server_activate_init(eng, hooks);
                amxx.drain_pending_server_cmds(eng, hooks)
            })
        {
            for argv in unhandled {
                let _ = self.inner.server_command(eng, &argv);
            }
        }

        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ServerActivate,
            HookPhase::Post,
            &ev,
        );
        cache_snapshot_core(&core_arc, self.cs_state_mut().map(|g| &*g), eng);
        if !self.is_cs_game() {
            let _ = dispatch_hook_core(
                &core_arc,
                None,
                eng,
                HookId::RoundStart,
                HookPhase::Post,
                &ev,
            );
        }
        self.flush_amxx_post_call(eng);
    }

    fn server_deactivate(&mut self, eng: &mut EngineApi<'_>) {
        let ev = ActiveEvent::default();
        let core_arc = self.host.core_arc();
        let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.on_server_deactivate(eng, hooks);
        });
        {
            let bridge_arc = {
                let core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
                Arc::clone(&core.amxx_bridge)
            };
            let mut bridge = bridge_arc.lock().unwrap_or_else(|e| e.into_inner());
            bridge.pending_events.clear();
            bridge.pending_cs_ops.clear();
            bridge.pending_post_hooks.clear();
            bridge.player_cache.clear();
        }
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ServerDeactivate,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.server_deactivate(eng);
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ServerDeactivate,
            HookPhase::Post,
            &ev,
        );
        self.host.flush_persistent_services();
    }

    fn spawn_entity(
        &mut self,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        classname: &str,
        keys: &[(String, String)],
    ) -> bool {
        let core_arc = self.host.core_arc();
        let pfn_pre = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.dispatch_pfn_spawn(eng, hooks, id.index, false)
        })
        .unwrap_or(0);
        if pfn_pre >= HAM_SUPERCEDE {
            return false;
        }
        let amxx_pre = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_spawn(eng, hooks, id.index, classname, false)
        })
        .unwrap_or(0);
        if amxx_pre >= HAM_SUPERCEDE {
            return false;
        }
        let ev = ActiveEvent {
            i32_args: [i32::from(id.index), 0, 0, 0, 0, 0],
            str_args: [classname.to_string(), String::new(), String::new()],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::SpawnEntity,
            HookPhase::Pre,
            &ev,
        );
        let keep = if pre.action == HookAction::Supercede {
            pre.override_i32.is_some_and(|v| v != 0)
        } else {
            self.inner.spawn_entity(eng, id, classname, keys)
        };
        if keep {
            let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                let _ = amxx.dispatch_ham_spawn(eng, hooks, id.index, classname, true);
                let _ = amxx.dispatch_pfn_spawn(eng, hooks, id.index, true);
            });
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::SpawnEntity,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
        if pre.action == HookAction::Override
            && let Some(v) = pre.override_i32
        {
            return v != 0;
        }
        keep
    }

    fn client_connect(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> Result<(), String> {
        // Enforce server-exec ban list (`banid` / `addip`) before allowing entry.
        {
            let mut core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
            let now = eng.time();
            let auth_id = eng.client_auth_id(slot);
            if !auth_id.is_empty() && core.ban_list.is_id_banned(auth_id, now) {
                return Err(format!("STEAM UserID {auth_id} is banned"));
            }
            if let Some(addr) = eng.client_addr(slot)
                && core.ban_list.is_ip_banned(&addr, now)
            {
                return Err("You have been banned from this server.".to_string());
            }
        }
        // Authenticate admin entry early so invalid `_pw` with kick flag rejects cleanly.
        {
            let services = self.host.services();
            let mut svc = services.lock();
            sync_player_admin(&mut svc.admins, eng, slot)?;
        }
        let core_arc = self.host.core_arc();
        if let Some(Err(reason)) =
            with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                amxx.on_client_connect(eng, hooks, slot)
            })
        {
            return Err(reason);
        }
        let ev = ActiveEvent {
            i32_args: [i32::from(slot), 0, 0, 0, 0, 0],
            str_args: [
                eng.client_key(slot, "name").unwrap_or("").to_string(),
                String::new(),
                String::new(),
            ],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientConnect,
            HookPhase::Pre,
            &ev,
        );
        let res = if pre.action == HookAction::Supercede {
            Err("rejected by server mod".to_string())
        } else {
            self.inner.client_connect(eng, slot)
        };
        if res.is_ok() {
            let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                amxx.on_client_authorized(eng, hooks, slot);
            });
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientConnect,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
        res
    }

    fn client_put_in_server(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        {
            let core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
            let mut svc = core.services.lock();
            sync_player_lang_from_userinfo(&mut svc.lang, eng, slot, &*core.storage);
            let _ = sync_player_admin(&mut svc.admins, eng, slot);
        }
        let ev = ActiveEvent {
            i32_args: [i32::from(slot), i32::from(slot) + 1, 0, 0, 0, 0],
            ..Default::default()
        };
        let core_arc = self.host.core_arc();
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientPutInServer,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.client_put_in_server(eng, slot);
        }
        let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.on_client_put_in_server(eng, hooks, slot);
        });
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientPutInServer,
            HookPhase::Post,
            &ev,
        );
        if eng.client_supports_mods(slot) {
            self.pending_catalog_slots.insert(slot);
        }
        cache_snapshot_core(&core_arc, self.cs_state_mut().map(|g| &*g), eng);
        self.flush_amxx_post_call(eng);
    }

    fn client_disconnect(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        self.pending_catalog_slots.remove(&slot);
        let core_arc = self.host.core_arc();
        let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.on_client_disconnect(eng, hooks, slot);
        });
        {
            let services = self.host.services();
            let mut svc = services.lock();
            svc.menus.clear_slot(slot);
            svc.lang.clear_slot(slot);
            svc.admins.clear_slot(slot);
        }
        let ev = ActiveEvent {
            i32_args: [i32::from(slot), 0, 0, 0, 0, 0],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientDisconnect,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.client_disconnect(eng, slot);
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientDisconnect,
            HookPhase::Post,
            &ev,
        );
        cache_snapshot_core(&core_arc, self.cs_state_mut().map(|g| &*g), eng);
        self.flush_amxx_post_call(eng);
    }

    fn client_command(&mut self, eng: &mut EngineApi<'_>, slot: u8, argv: &[String]) {
        if let Some(first) = argv.first()
            && first == CMD_MOD_REQUEST
            && argv.len() >= 3
            && let (Ok(mod_idx), Ok(offset)) = (argv[1].parse::<u8>(), argv[2].parse::<u32>())
        {
            {
                let mut core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
                core.pending_client_requests.push((slot, mod_idx, offset));
            }
            self.flush_client_chunk_requests(eng);
            return;
        }

        let cmd = argv.first().cloned().unwrap_or_default();
        let arg1 = argv.get(1).cloned().unwrap_or_default();

        // Route `menuselect` through host `MenuManager` first so WASM & AMXX plugins share menu
        // ownership cleanly without stealing presses or leaking into vanilla CS 1.6 menus.
        if cmd.eq_ignore_ascii_case("menuselect")
            && let Ok(choice) = arg1.parse::<i32>()
        {
            let outcome = {
                let services = self.host.services();
                let mut svc = services.lock();
                svc.menus.handle_menuselect(slot, choice)
            };
            match outcome {
                MenuSelectOutcome::NotOwned => {}
                MenuSelectOutcome::PageTurned(rendered) => {
                    send_rendered_menu(eng, &rendered);
                    return;
                }
                MenuSelectOutcome::Ignored => return,
                MenuSelectOutcome::Selected {
                    owner_id,
                    owner_runtime,
                    owner_index,
                    menu_id,
                    callback_id,
                    callback_name,
                    item_index,
                    info,
                } => {
                    let core_arc = self.host.core_arc();
                    let ev = ActiveEvent {
                        i32_args: [i32::from(slot), menu_id as i32, item_index as i32, 0, 0, 0],
                        str_args: [info.clone(), owner_id.clone(), String::new()],
                        ..Default::default()
                    };
                    let pre = dispatch_hook_core(
                        &core_arc,
                        self.cs_state_mut(),
                        eng,
                        HookId::MenuSelect,
                        HookPhase::Pre,
                        &ev,
                    );
                    if pre.action != HookAction::Supercede {
                        match owner_runtime {
                            PluginRuntimeKind::Wasm | PluginRuntimeKind::Python => {
                                dispatch_menu_callback_core(
                                    &core_arc,
                                    self.cs_state_mut(),
                                    eng,
                                    &owner_id,
                                    callback_id,
                                    slot,
                                    menu_id,
                                    item_index as i32,
                                    &info,
                                );
                            }
                            PluginRuntimeKind::Amxx => {
                                let _ = with_amxx_core(
                                    &core_arc,
                                    self.cs_state_mut(),
                                    eng,
                                    |amxx, eng, hooks| {
                                        amxx.dispatch_amxx_menu_callback(
                                            eng,
                                            hooks,
                                            owner_index,
                                            &callback_name,
                                            slot,
                                            menu_id,
                                            item_index as i32,
                                        );
                                    },
                                );
                            }
                            _ => {}
                        }
                    }
                    let _ = dispatch_hook_core(
                        &core_arc,
                        self.cs_state_mut(),
                        eng,
                        HookId::MenuSelect,
                        HookPhase::Post,
                        &ev,
                    );
                    return;
                }
                MenuSelectOutcome::Exited {
                    owner_id,
                    owner_runtime,
                    owner_index,
                    menu_id,
                    callback_id,
                    callback_name,
                } => {
                    let core_arc = self.host.core_arc();
                    match owner_runtime {
                        PluginRuntimeKind::Wasm | PluginRuntimeKind::Python => {
                            dispatch_menu_callback_core(
                                &core_arc,
                                self.cs_state_mut(),
                                eng,
                                &owner_id,
                                callback_id,
                                slot,
                                menu_id,
                                MENU_EXIT,
                                "",
                            );
                        }
                        PluginRuntimeKind::Amxx => {
                            let _ = with_amxx_core(
                                &core_arc,
                                self.cs_state_mut(),
                                eng,
                                |amxx, eng, hooks| {
                                    amxx.dispatch_amxx_menu_callback(
                                        eng,
                                        hooks,
                                        owner_index,
                                        &callback_name,
                                        slot,
                                        menu_id,
                                        MENU_EXIT,
                                    );
                                },
                            );
                        }
                        _ => {}
                    }
                    return;
                }
            }
        }

        // Built-in `/lang <code>` chat command (works identically on both CsGame & WalkGame).
        if (cmd.eq_ignore_ascii_case("say") || cmd.eq_ignore_ascii_case("say_team"))
            && argv.len() >= 2
        {
            let msg_text = argv[1..].join(" ");
            let trimmed = msg_text.trim().trim_matches('"');
            let handled_lang = {
                let mut core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
                let services = core.services.clone();
                let mut svc = services.lock();
                handle_lang_chat_command(&mut svc.lang, eng, slot, trimmed, &mut *core.storage)
            };
            if handled_lang {
                return;
            }
        }

        let ev = ActiveEvent {
            i32_args: [i32::from(slot), argv.len() as i32, 0, 0, 0, 0],
            str_args: [cmd.clone(), arg1, argv.join(" ")],
            ..Default::default()
        };
        let core_arc = self.host.core_arc();
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientCommand,
            HookPhase::Pre,
            &ev,
        );
        self.was_client_command_claimed = {
            let core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
            core.mods
                .values()
                .any(|m| m.status == ModStatus::Active && m.registered_commands.contains(&cmd))
        };
        if pre.action != HookAction::Supercede && pre.action != HookAction::Handled {
            let amxx_handled =
                with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                    amxx.dispatch_client_command_after_menu(eng, hooks, slot, argv)
                })
                .unwrap_or(false);
            if !amxx_handled {
                self.inner.client_command(eng, slot, argv);
            }
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientCommand,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
    }

    fn client_userinfo_changed(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        {
            let core = self.host.core.lock().unwrap_or_else(|e| e.into_inner());
            let mut svc = core.services.lock();
            sync_player_lang_from_userinfo(&mut svc.lang, eng, slot, &*core.storage);
            let _ = sync_player_admin(&mut svc.admins, eng, slot);
        }
        let core_arc = self.host.core_arc();
        let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.on_client_userinfo_changed(eng, hooks, slot);
        });
        let ev = ActiveEvent {
            i32_args: [i32::from(slot), 0, 0, 0, 0, 0],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientUserinfoChanged,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.client_userinfo_changed(eng, slot);
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ClientUserinfoChanged,
            HookPhase::Post,
            &ev,
        );
        cache_snapshot_core(&core_arc, self.cs_state_mut().map(|g| &*g), eng);
        self.flush_amxx_post_call(eng);
    }

    fn run_usercmd(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        cmd: &GoldSrcUserCmd,
        random_seed: u32,
    ) {
        let ev = ActiveEvent {
            i32_args: [
                i32::from(slot),
                i32::from(cmd.buttons),
                i32::from(cmd.msec),
                0,
                0,
                0,
            ],
            ..Default::default()
        };
        let core_arc = self.host.core_arc();
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::RunUsercmd,
            HookPhase::Pre,
            &ev,
        );
        let non_cs = !self.is_cs_game();
        let mut amxx_superceded = false;
        if non_cs && pre.action != HookAction::Supercede {
            let ret = with_amxx_core(&core_arc, None, eng, |amxx, eng, hooks| {
                amxx.dispatch_client_pre_think(eng, hooks, slot, false)
            })
            .unwrap_or(0);
            if ret >= HAM_SUPERCEDE {
                amxx_superceded = true;
            }
        }
        if pre.action != HookAction::Supercede && !amxx_superceded {
            self.inner.run_usercmd(eng, slot, cmd, random_seed);
            if non_cs {
                let _ = with_amxx_core(&core_arc, None, eng, |amxx, eng, hooks| {
                    amxx.dispatch_client_pre_think(eng, hooks, slot, true)
                });
            }
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::RunUsercmd,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
    }

    fn post_usercmd(&mut self, eng: &mut EngineApi<'_>, slot: u8, cmd: &GoldSrcUserCmd) {
        let ev = ActiveEvent {
            i32_args: [i32::from(slot), i32::from(cmd.buttons), 0, 0, 0, 0],
            ..Default::default()
        };
        let core_arc = self.host.core_arc();
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::PostUsercmd,
            HookPhase::Pre,
            &ev,
        );
        let non_cs = !self.is_cs_game();
        let mut amxx_superceded = false;
        if non_cs && pre.action != HookAction::Supercede {
            let ret = with_amxx_core(&core_arc, None, eng, |amxx, eng, hooks| {
                amxx.dispatch_client_post_think(eng, hooks, slot, false)
            })
            .unwrap_or(0);
            if ret >= HAM_SUPERCEDE {
                amxx_superceded = true;
            }
        }
        if pre.action != HookAction::Supercede && !amxx_superceded {
            self.inner.post_usercmd(eng, slot, cmd);
            if non_cs {
                let _ = with_amxx_core(&core_arc, None, eng, |amxx, eng, hooks| {
                    amxx.dispatch_client_post_think(eng, hooks, slot, true)
                });
            }
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::PostUsercmd,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
    }

    fn start_frame(&mut self, eng: &mut EngineApi<'_>, frametime: f32) {
        if !self.pending_catalog_slots.is_empty() {
            let slots: Vec<u8> = self.pending_catalog_slots.iter().copied().collect();
            for slot in slots {
                if eng.is_client_active(slot) {
                    self.pending_catalog_slots.remove(&slot);
                    self.send_client_catalog(eng, slot);
                }
            }
        }
        let core_arc = self.host.core_arc();
        if eng.cvar_f32("sv_mod_autoreload") >= 1.0 {
            for (mod_id, res) in self.host.poll_autoreload(eng.time(), false) {
                if let Err(err) = res {
                    warn!(%mod_id, %err, "auto-reload of Python mod failed; keeping previous instance");
                }
            }
        }
        poll_webhooks_core(&core_arc, self.cs_state_mut(), eng);
        tick_timers_core(&core_arc, self.cs_state_mut(), eng);
        if let Some(unhandled) =
            with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                amxx.dispatch_server_frame(eng, hooks);
                amxx.tick_tasks(eng, hooks);
                amxx.drain_pending_server_cmds(eng, hooks)
            })
        {
            for argv in unhandled {
                let _ = self.inner.server_command(eng, &argv);
            }
        }
        self.flush_client_chunk_requests(eng);

        let ev = ActiveEvent {
            f32_args: [frametime, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::StartFrame,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.start_frame(eng, frametime);
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::StartFrame,
            HookPhase::Post,
            &ev,
        );
        self.host.flush_persistent_services();
        self.flush_amxx_post_call(eng);
    }

    fn think(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let ev = ActiveEvent {
            i32_args: [i32::from(id.index), 0, 0, 0, 0, 0],
            ..Default::default()
        };
        let core_arc = self.host.core_arc();
        let classname = eng.ent(id).map(|v| v.classname.clone()).unwrap_or_default();
        let amxx_pre = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            let r1 = amxx.dispatch_ham_think(eng, hooks, id.index, &classname, false);
            if r1 >= HAM_SUPERCEDE {
                return HAM_SUPERCEDE;
            }
            amxx.dispatch_engine_think(eng, hooks, id.index, &classname, false)
        })
        .unwrap_or(0);
        if amxx_pre >= HAM_SUPERCEDE {
            self.flush_amxx_post_call(eng);
            return;
        }
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::Think,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.think(eng, id);
            let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                let _ = amxx.dispatch_ham_think(eng, hooks, id.index, &classname, true);
                let _ = amxx.dispatch_engine_think(eng, hooks, id.index, &classname, true);
            });
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::Think,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
    }

    fn touch(&mut self, eng: &mut EngineApi<'_>, toucher: EdictId, other: EdictId) {
        let core_arc = self.host.core_arc();
        let classname = eng
            .ent(toucher)
            .map(|v| v.classname.clone())
            .unwrap_or_default();
        let other_cls = eng
            .ent(other)
            .map(|v| v.classname.clone())
            .unwrap_or_default();
        let amxx_pre = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            let r1 =
                amxx.dispatch_ham_touch(eng, hooks, toucher.index, &classname, other.index, false);
            if r1 >= HAM_SUPERCEDE {
                return HAM_SUPERCEDE;
            }
            amxx.dispatch_engine_touch(
                eng,
                hooks,
                toucher.index,
                &classname,
                other.index,
                &other_cls,
                false,
            )
        })
        .unwrap_or(0);
        if amxx_pre >= HAM_SUPERCEDE {
            self.flush_amxx_post_call(eng);
            return;
        }
        let ev = ActiveEvent {
            i32_args: [i32::from(toucher.index), i32::from(other.index), 0, 0, 0, 0],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::Touch,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.touch(eng, toucher, other);
            let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                let _ = amxx.dispatch_ham_touch(
                    eng,
                    hooks,
                    toucher.index,
                    &classname,
                    other.index,
                    true,
                );
                let _ = amxx.dispatch_engine_touch(
                    eng,
                    hooks,
                    toucher.index,
                    &classname,
                    other.index,
                    &other_cls,
                    true,
                );
            });
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::Touch,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
    }

    fn blocked(&mut self, eng: &mut EngineApi<'_>, pusher: EdictId, other: EdictId) {
        let ev = ActiveEvent {
            i32_args: [i32::from(pusher.index), i32::from(other.index), 0, 0, 0, 0],
            ..Default::default()
        };
        let core_arc = self.host.core_arc();
        let classname = eng
            .ent(pusher)
            .map(|v| v.classname.clone())
            .unwrap_or_default();
        let amxx_pre = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
            amxx.dispatch_ham_blocked(eng, hooks, pusher.index, &classname, other.index, false)
        })
        .unwrap_or(0);
        if amxx_pre >= HAM_SUPERCEDE {
            self.flush_amxx_post_call(eng);
            return;
        }
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::Blocked,
            HookPhase::Pre,
            &ev,
        );
        if pre.action != HookAction::Supercede {
            self.inner.blocked(eng, pusher, other);
            let _ = with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                amxx.dispatch_ham_blocked(eng, hooks, pusher.index, &classname, other.index, true)
            });
        }
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::Blocked,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
    }

    fn update_client_data(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> GoldSrcClientData {
        if !self.has_low_hook(HookId::UpdateClientData) {
            return self.inner.update_client_data(eng, slot);
        }
        let core_arc = self.host.core_arc();
        let send_weapons = i32::from(eng.client_lw(slot));
        let ev_pre = ActiveEvent {
            i32_args: [i32::from(slot), send_weapons, 0, 0, 0, 0],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::UpdateClientData,
            HookPhase::Pre,
            &ev_pre,
        );
        let mut cd = if pre.action == HookAction::Supercede {
            GoldSrcClientData::default()
        } else {
            self.inner.update_client_data(eng, slot)
        };
        if matches!(pre.action, HookAction::Override | HookAction::Supercede) {
            if let Some(fov) = pre.override_f32
                && fov.is_finite()
            {
                cd.fov = fov;
            }
            if let Some(vm) = pre.override_i32
                && vm >= 0
            {
                cd.viewmodel = vm;
            }
        }
        let ev_post = ActiveEvent {
            i32_args: [i32::from(slot), send_weapons, cd.viewmodel, 0, 0, 0],
            f32_args: [cd.fov, 0.0, 0.0, 0.0],
            ..Default::default()
        };
        let post = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::UpdateClientData,
            HookPhase::Post,
            &ev_post,
        );
        if matches!(post.action, HookAction::Override | HookAction::Supercede) {
            if let Some(fov) = post.override_f32
                && fov.is_finite()
            {
                cd.fov = fov;
            }
            if let Some(vm) = post.override_i32
                && vm >= 0
            {
                cd.viewmodel = vm;
            }
        }
        self.flush_amxx_post_call(eng);
        cd
    }

    fn get_weapon_data(
        &mut self,
        eng: &mut EngineApi<'_>,
        slot: u8,
        out: &mut [GoldSrcWeaponData; 64],
    ) -> bool {
        if !self.has_low_hook(HookId::GetWeaponData) {
            return self.inner.get_weapon_data(eng, slot, out);
        }
        let core_arc = self.host.core_arc();
        let send_weapons = i32::from(eng.client_lw(slot));
        let ev_pre = ActiveEvent {
            i32_args: [i32::from(slot), send_weapons, 0, 0, 0, 0],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::GetWeaponData,
            HookPhase::Pre,
            &ev_pre,
        );
        let mut sent = if pre.action == HookAction::Supercede {
            pre.override_i32.is_some_and(|v| v != 0)
        } else {
            let inner_sent = self.inner.get_weapon_data(eng, slot, out);
            if pre.action == HookAction::Override
                && let Some(v) = pre.override_i32
            {
                v != 0
            } else {
                inner_sent
            }
        };
        let ev_post = ActiveEvent {
            i32_args: [i32::from(slot), send_weapons, i32::from(sent), 0, 0, 0],
            ..Default::default()
        };
        let post = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::GetWeaponData,
            HookPhase::Post,
            &ev_post,
        );
        if matches!(post.action, HookAction::Override | HookAction::Supercede)
            && let Some(v) = post.override_i32
        {
            sent = v != 0;
        }
        self.flush_amxx_post_call(eng);
        sent
    }

    fn server_command(&mut self, eng: &mut EngineApi<'_>, argv: &[String]) -> Option<String> {
        let cmd = argv.first()?.as_str();
        match cmd {
            "mod_list" | "amx_plugins" => {
                return Some(self.host.list_plugins_table());
            }
            "mod_stats" => {
                return Some(self.host.format_resmon_table());
            }
            "mod_pause" => {
                let target = argv.get(1)?;
                return Some(if self.host.pause_mod(target) {
                    format!("paused `{target}`\n")
                } else {
                    format!("mod `{target}` is not active or not found\n")
                });
            }
            "mod_unpause" => {
                let target = argv.get(1)?;
                return Some(if self.host.unpause_mod(target) {
                    format!("unpaused `{target}`\n")
                } else {
                    format!("mod `{target}` is not paused or not found\n")
                });
            }
            "mod_unload" => {
                let target = argv.get(1)?;
                return Some(if self.host.unload_mod(target) {
                    format!("unloaded `{target}`\n")
                } else {
                    format!("mod `{target}` not found\n")
                });
            }
            "mod_reload" => {
                let target = argv.get(1)?;
                if target.eq_ignore_ascii_case("all") {
                    let results = self.host.reload_all_mods();
                    if results.is_empty() {
                        return Some("no mods loaded to reload\n".to_string());
                    }
                    let mut out = String::new();
                    for (id, res) in results {
                        match res {
                            Ok(()) => out.push_str(&format!("reloaded `{id}`\n")),
                            Err(e) => out.push_str(&format!("failed to reload `{id}`: {e}\n")),
                        }
                    }
                    return Some(out);
                }
                return Some(match self.host.reload_mod(target) {
                    Ok(()) => format!("reloaded `{target}`\n"),
                    Err(e) => format!("failed to reload `{target}`: {e}\n"),
                });
            }
            _ => {}
        }

        let core_arc = self.host.core_arc();
        if let Some(Some(reply)) =
            with_amxx_core(&core_arc, self.cs_state_mut(), eng, |amxx, eng, hooks| {
                amxx.dispatch_server_command(eng, hooks, argv)
            })
        {
            return Some(reply);
        }

        let ev = ActiveEvent {
            str_args: [
                cmd.to_string(),
                argv.get(1).cloned().unwrap_or_default(),
                argv.join(" "),
            ],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ServerCommand,
            HookPhase::Pre,
            &ev,
        );
        if pre.action == HookAction::Supercede || pre.action == HookAction::Handled {
            return Some(pre.override_str.unwrap_or_default());
        }
        let inner_res = self.inner.server_command(eng, argv);
        let _ = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::ServerCommand,
            HookPhase::Post,
            &ev,
        );
        self.flush_amxx_post_call(eng);
        inner_res
    }

    fn setup_visibility(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> Option<Vec3> {
        self.inner.setup_visibility(eng, slot)
    }

    fn add_to_full_pack(
        &mut self,
        eng: &mut EngineApi<'_>,
        ctx: &FullPackCtx<'_>,
        state: &mut GoldSrcEntityState,
    ) -> bool {
        if !self.has_low_hook(HookId::AddToFullPack) {
            return self.inner.add_to_full_pack(eng, ctx, state);
        }
        let core_arc = self.host.core_arc();
        let mut ev = ActiveEvent {
            i32_args: [
                i32::from(ctx.viewer),
                i32::from(ctx.ent),
                i32::from(ctx.hostflags),
                i32::from(ctx.in_pvs),
                i32::from(ctx.ent_id == ctx.viewer_id),
                0,
            ],
            ..Default::default()
        };
        let pre = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::AddToFullPack,
            HookPhase::Pre,
            &ev,
        );
        let mut include = if pre.action == HookAction::Supercede {
            pre.override_i32.is_some_and(|v| v != 0)
        } else {
            let inner_inc = self.inner.add_to_full_pack(eng, ctx, state);
            if pre.action == HookAction::Override
                && let Some(v) = pre.override_i32
            {
                v != 0
            } else {
                inner_inc
            }
        };
        ev.i32_args[5] = i32::from(include);
        let post = dispatch_hook_core(
            &core_arc,
            self.cs_state_mut(),
            eng,
            HookId::AddToFullPack,
            HookPhase::Post,
            &ev,
        );
        if matches!(post.action, HookAction::Override | HookAction::Supercede)
            && let Some(v) = post.override_i32
        {
            include = v != 0;
        }
        self.flush_amxx_post_call(eng);
        include
    }

    fn delta_encode(
        &mut self,
        encoder: &str,
        current_player: u8,
        from: &GoldSrcEntityState,
        to: &GoldSrcEntityState,
        marks: &mut DeltaMarks<'_>,
    ) {
        self.inner
            .delta_encode(encoder, current_player, from, to, marks);
    }

    fn has_delta_encoder(&self) -> bool {
        self.inner.has_delta_encoder()
    }

    fn manages_voice(&self) -> bool {
        self.inner.manages_voice()
    }
}

fn detect_display_language(pkg: &LoadedPackage) -> String {
    if is_python_manifest(&pkg.manifest) {
        return "Python".to_string();
    }
    if let Some(ref src) = pkg.source_path {
        let dir = if src.is_dir() {
            Some(src.as_path())
        } else {
            src.parent()
        };
        if let Some(d) = dir {
            if d.join("go.mod").is_file() || d.join("main.go").is_file() {
                return "Go/WASM".to_string();
            }
            if d.join("main.cpp").is_file() || d.join("CMakeLists.txt").is_file() {
                return "C++/WASM".to_string();
            }
            if d.join("Cargo.toml").is_file() {
                return "Rust/WASM".to_string();
            }
        }
    }
    if let Some(bytes) = pkg.server_wasm.as_deref()
        && bytes
            .windows(b"wasi_snapshot_preview1".len())
            .any(|w| w == b"wasi_snapshot_preview1")
    {
        return "Go/WASM".to_string();
    }
    "Rust/WASM".to_string()
}

fn capture_snapshot(
    game: Option<&GameState>,
    eng: &EngineApi<'_>,
    services: &SharedPlatformServices,
) -> EngineSnapshot {
    let mut entities = BTreeMap::new();
    for id in eng.entity_ids() {
        if let Some(vars) = eng.ent(id) {
            entities.insert(
                id.index,
                EntitySnap {
                    index: id.index,
                    classname: vars.classname.clone(),
                    origin: vars.origin.to_array(),
                    velocity: vars.velocity.to_array(),
                    health: vars.health,
                    flags: vars.flags,
                },
            );
        }
    }

    let svc = services.lock();
    let mut clients = Vec::new();
    for slot in 0..eng.max_clients() {
        let active = eng.is_client_active(slot);
        let name = eng.client_key(slot, "name").unwrap_or("").to_string();
        let has_player = game
            .and_then(|g| g.players.get(usize::from(slot)))
            .and_then(Option::as_ref)
            .is_some();
        if active || has_player || !name.is_empty() {
            let mut snap = ClientSnap {
                slot,
                active,
                supports_mods: eng.client_supports_mods(slot),
                name,
                steamid: eng.client_auth_id(slot).to_string(),
                ip: eng.client_ip_port(slot),
                ping: i32::from(eng.client_ping(slot)),
                loss: i32::from(eng.client_loss(slot)),
                aim_origin: cs_hooks::get_aim_origin(eng, slot).unwrap_or([0.0; 3]),
                admin_flags: svc.admins.player_flags(slot).bits(),
                lang: svc.lang.player_lang(Some(slot)).to_string(),
                ..ClientSnap::default()
            };
            if let Some(g) = game
                && let Some(p) = g.players.get(usize::from(slot)).and_then(Option::as_ref)
            {
                snap.health = p.health;
                snap.max_health = p.max_health;
                snap.armor = p.armor.round() as i32;
                snap.armor_kind = match p.kevlar {
                    ArmorType::None => 0,
                    ArmorType::Vest => 1,
                    ArmorType::VestHelm => 2,
                };
                snap.money = p.money;
                snap.frags = p.frags;
                snap.deaths = p.deaths;
                snap.team = match p.team {
                    Team::Unassigned => 0,
                    Team::Terrorist => 1,
                    Team::Ct => 2,
                    Team::Spectator => 3,
                };
                snap.alive = cs_hooks::is_player_alive(g, eng, slot);
                snap.active_weapon = p.active_item().map_or(0, |w| w as i32 as u8);
                snap.clip = cs_hooks::get_weapon_clip(g, slot, 0);
                snap.bpammo = cs_hooks::get_user_bpammo(g, slot, 0);
                for (wid, clip, bpammo) in cs_hooks::snapshot_player_weapons(g, slot) {
                    snap.weapon_clips.insert(wid, clip);
                    snap.weapon_bpammo.insert(wid, bpammo);
                }
                snap.has_defuser = p.has_defuser;
                snap.has_nvg = p.has_night_vision();
            } else if let Some(v) = eng.ent(eng.client_edict(slot)) {
                snap.health = v.health;
                snap.alive = v.deadflag == 0 && v.health > 0.0;
            }
            clients.push(snap);
        }
    }
    drop(svc);

    let mut cvars = BTreeMap::new();
    for (name, val) in eng.public_cvars() {
        cvars.insert(name.to_string(), val.to_string());
    }

    EngineSnapshot {
        time_secs: eng.time(),
        frametime: eng.frametime(),
        max_clients: eng.max_clients(),
        map_name: eng.map_name().to_string(),
        entities,
        clients,
        cvars,
        collision: eng.world_collision_arc(),
        client_health: 0,
        client_armor: 0,
        client_money: 0,
    }
}

fn resolve_edict(eng: &EngineApi<'_>, index: u16) -> Option<EdictId> {
    eng.entity_ids().into_iter().find(|id| id.index == index)
}

fn is_safe_storage_subkey(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'_' | b'-' | b'.'))
}

fn weapon_id_to_classname(weapon_id: u8) -> &'static str {
    match weapon_id {
        1 => "weapon_p228",
        3 => "weapon_scout",
        4 => "weapon_hegrenade",
        5 => "weapon_xm1014",
        6 => "weapon_c4",
        7 => "weapon_mac10",
        8 => "weapon_aug",
        9 => "weapon_smokegrenade",
        10 => "weapon_elite",
        11 => "weapon_fiveseven",
        12 => "weapon_ump45",
        13 => "weapon_sg550",
        14 => "weapon_galil",
        15 => "weapon_famas",
        16 => "weapon_usp",
        17 => "weapon_glock18",
        18 => "weapon_awp",
        19 => "weapon_mp5navy",
        20 => "weapon_m249",
        21 => "weapon_m3",
        22 => "weapon_m4a1",
        23 => "weapon_tmp",
        24 => "weapon_g3sg1",
        25 => "weapon_flashbang",
        26 => "weapon_deagle",
        27 => "weapon_sg552",
        28 => "weapon_ak47",
        29 => "weapon_knife",
        30 => "weapon_p90",
        _ => "weapon_knife",
    }
}

#[derive(Default)]
struct PluginsTomlConfig {
    mods_dir: Option<String>,
    amxx_dir: Option<String>,
    configs_dir: Option<String>,
    mod_entries: Vec<String>,
    native_enabled: Vec<String>,
    amxx_entries: Vec<String>,
}

fn resolve_rel(base: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base.join(p)
    }
}

fn parse_plugins_toml(src: &str) -> PluginsTomlConfig {
    let mut cfg = PluginsTomlConfig::default();
    let mut in_plugin_table = false;
    let mut cur_section = String::new();
    let mut cur_path: Option<String> = None;
    let mut cur_enabled = true;
    let mut cur_kind: Option<String> = None;

    let flush = |cfg: &mut PluginsTomlConfig,
                 path: &mut Option<String>,
                 enabled: &mut bool,
                 kind: &mut Option<String>| {
        if let Some(p) = path.take()
            && *enabled
        {
            let lower = p.to_ascii_lowercase();
            let is_amxx = kind
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case("amxx"))
                || lower.ends_with(".amxx")
                || lower.ends_with(".amx");
            if is_amxx {
                cfg.amxx_entries.push(p);
            } else {
                cfg.mod_entries.push(p);
            }
        }
        *enabled = true;
        *kind = None;
    };

    for raw_line in src.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[plugins]]" {
            flush(&mut cfg, &mut cur_path, &mut cur_enabled, &mut cur_kind);
            in_plugin_table = true;
            cur_section.clear();
            continue;
        }
        if line.starts_with('[') {
            flush(&mut cfg, &mut cur_path, &mut cur_enabled, &mut cur_kind);
            in_plugin_table = false;
            cur_section = line
                .trim_matches(|c| c == '[' || c == ']')
                .trim()
                .to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        let unquoted = val.trim_matches('"').trim_matches('\'').to_string();
        if in_plugin_table {
            match key {
                "path" => cur_path = Some(unquoted),
                "enabled" => cur_enabled = !val.eq_ignore_ascii_case("false"),
                "type" | "runtime" => cur_kind = Some(unquoted),
                _ => {}
            }
        } else if cur_section == "native" {
            if key == "enabled" {
                for item in parse_toml_string_array(val) {
                    cfg.native_enabled.push(item);
                }
            }
        } else if cur_section == "amxx.missing" || cur_section == "amxx.disabled" {
            // Informational sections only; never auto-loaded.
        } else {
            match key {
                "mods_dir" => cfg.mods_dir = Some(unquoted),
                "amxx_dir" => cfg.amxx_dir = Some(unquoted),
                "configs_dir" => cfg.configs_dir = Some(unquoted),
                "mods" | "python" => {
                    for item in parse_toml_string_array(val) {
                        cfg.mod_entries.push(item);
                    }
                }
                "amxx" => {
                    for item in parse_toml_string_array(val) {
                        cfg.amxx_entries.push(item);
                    }
                }
                _ => {}
            }
        }
    }
    flush(&mut cfg, &mut cur_path, &mut cur_enabled, &mut cur_kind);
    cfg
}

fn is_python_manifest(manifest: &cs_mod_api::ModManifest) -> bool {
    manifest
        .entry_server
        .as_deref()
        .is_some_and(|e| e.to_ascii_lowercase().ends_with(".py"))
}

#[cfg(not(target_arch = "wasm32"))]
fn resolve_python_watch_path(pkg: &LoadedPackage) -> Option<PathBuf> {
    let src = pkg.source_path.as_ref()?;
    if src.is_file()
        && src
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("py"))
    {
        return Some(src.clone());
    }
    if src.is_dir()
        && let Some(ref entry) = pkg.manifest.entry_server
    {
        let cand = src.join(entry);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

#[cfg(not(target_arch = "wasm32"))]
fn py_file_stamp(path: &Path) -> (Option<std::time::SystemTime>, u64) {
    match std::fs::metadata(path) {
        Ok(meta) => (meta.modified().ok(), meta.len()),
        Err(_) => (None, 0),
    }
}

fn parse_toml_string_array(val: &str) -> Vec<String> {
    let trimmed = val.trim().trim_start_matches('[').trim_end_matches(']');
    trimmed
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').trim())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}
