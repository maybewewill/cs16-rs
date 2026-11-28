//! Behavioral regression tests for:
//! - GAP-205: Python `HookId::{UPDATE_CLIENT_DATA, GET_WEAPON_DATA, ADD_TO_FULL_PACK}`,
//!   `build_hook_event` attribute mapping, `HookAction.SUPERCEDE`, and `ModdedGame` dispatch.
//! - GAP-208: `.py` fault dump replay via `replay_fault_dump_from_path` & `ReplayTarget::Python`,
//!   plus per-call deterministic Python RNG seeding & reproduction.
//! - GAP-209: Live `mods/community/vip_system.py` `vip.is_vip` RPC receiving the real cached
//!   `EngineSnapshot` (instead of empty `EngineSnapshot::default()`).

use std::collections::BTreeMap;

use cs_cvar::CVarRegistry;
use cs_engine::{Server, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_mod_api::{AdminFlags, HookAction, HookId, HookPhase};
use cs_mod_host::crash_dump::{
    DEFAULT_RNG_SEED, ReplayOutcome, ReplayTarget, replay_fault_dump, replay_fault_dump_from_path,
};
use cs_mod_host::natives::{ActiveEvent, ClientSnap, EngineSnapshot};
use cs_mod_host::runtime::{ModExecContext, ModInstance};
use cs_mod_host::{ModdedGame, ServerModHost};
use cs_mod_py::{PyModInstance, PyModRuntime, attach_python_runtime, default_python_permissions};
use cs_proto48::delta::DeltaRegistry;
use cs_transport::LoopbackHub;

#[test]
fn gap_205_python_hook_id_constants_and_event_fields() {
    let py_src = r#"
from cs16 import mod, HookId, HookPhase, HookAction

@mod.info(
    id="gap205_py",
    name="GAP-205 Hook Probe",
    version="1.0.0",
    permissions=["entities", "cvars", "storage"],
)
def _meta():
    pass

assert HookId.UPDATE_CLIENT_DATA == 15
assert HookId.GET_WEAPON_DATA == 16
assert HookId.ADD_TO_FULL_PACK == 18

@mod.hook(HookId.UPDATE_CLIENT_DATA, phase="pre")
def on_ucd_pre(ev):
    mod.storage.set("ucd_pre", f"{ev.slot}:{ev.player.name}:{int(ev.send_weapons)}")
    return HookAction.CONTINUE

@mod.hook(HookId.UPDATE_CLIENT_DATA, phase="post")
def on_ucd_post(ev):
    mod.storage.set("ucd_post", f"{ev.slot}:{ev.viewmodel}:{int(ev.fov)}")
    return HookAction.CONTINUE

@mod.hook("get_weapon_data", phase="pre")
def on_gwd_pre(ev):
    mod.storage.set("gwd_pre", f"{ev.slot}:{int(ev.send_weapons)}")
    if ev.slot == 1:
        return HookAction.SUPERCEDE
    return HookAction.CONTINUE

@mod.hook("get_weapon_data", phase="post")
def on_gwd_post(ev):
    mod.storage.set("gwd_post", f"{ev.slot}:{int(ev.has_data)}")
    return HookAction.CONTINUE

@mod.hook(HookId.ADD_TO_FULL_PACK, phase="pre")
def on_atfp_pre(ev):
    mod.storage.set(
        "atfp_pre",
        f"{ev.viewer}:{ev.ent_index}:{ev.hostflags}:{int(ev.in_pvs)}:{int(ev.is_self)}:{int(ev.send_weapons)}",
    )
    if ev.viewer == 0 and ev.ent_index == 2:
        return HookAction.SUPERCEDE
    return HookAction.CONTINUE

@mod.hook("add_to_full_pack", phase="post")
def on_atfp_post(ev):
    mod.storage.set("atfp_post", f"{ev.viewer}:{ev.ent_index}:{int(ev.included)}")
    return HookAction.CONTINUE
"#;

    let mut inst = PyModInstance::from_source(
        "gap205_py",
        "gap205_py.py",
        py_src,
        default_python_permissions(),
        1024 * 1024,
    )
    .expect("compile gap205_py");

    let snap = EngineSnapshot {
        max_clients: 4,
        map_name: "de_dust2".to_string(),
        clients: vec![
            ClientSnap {
                slot: 0,
                active: true,
                name: "Alice".to_string(),
                ..Default::default()
            },
            ClientSnap {
                slot: 1,
                active: true,
                name: "Bob".to_string(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let storage = BTreeMap::new();
    let empty_ev = ActiveEvent::default();
    let init_ctx = ModExecContext {
        snapshot: &snap,
        event: &empty_ev,
        storage: &storage,
        fuel_budget: 500_000,
    };
    let init_out = inst.call_init(&init_ctx).expect("call_init");

    // Verify all 6 Pre/Post hooks registered on the exact ABI v2 HookIds.
    let registered: Vec<(HookId, HookPhase)> = init_out
        .hooks_registered
        .iter()
        .map(|h| (h.hook, h.phase))
        .collect();
    for expected in [
        (HookId::UpdateClientData, HookPhase::Pre),
        (HookId::UpdateClientData, HookPhase::Post),
        (HookId::GetWeaponData, HookPhase::Pre),
        (HookId::GetWeaponData, HookPhase::Post),
        (HookId::AddToFullPack, HookPhase::Pre),
        (HookId::AddToFullPack, HookPhase::Post),
    ] {
        assert!(
            registered.contains(&expected),
            "missing hook registration {expected:?} in {registered:?}"
        );
    }

    let run = |inst: &mut PyModInstance, hook: HookId, phase: HookPhase, ev: &ActiveEvent| {
        let ctx = ModExecContext {
            snapshot: &snap,
            event: ev,
            storage: &storage,
            fuel_budget: 500_000,
        };
        inst.call_hook(hook, phase, &ctx).expect("call_hook")
    };

    // 1. UpdateClientData Pre & Post
    let ucd_pre_ev = ActiveEvent {
        i32_args: [0, 1, 0, 0, 0, 0],
        ..Default::default()
    };
    let out = run(
        &mut inst,
        HookId::UpdateClientData,
        HookPhase::Pre,
        &ucd_pre_ev,
    );
    assert_eq!(out.action, HookAction::Continue);
    assert!(
        out.storage_writes
            .contains(&("ucd_pre".to_string(), Some("0:Alice:1".to_string())))
    );

    let ucd_post_ev = ActiveEvent {
        i32_args: [0, 1, 7, 0, 0, 0],
        f32_args: [90.0, 0.0, 0.0, 0.0],
        ..Default::default()
    };
    let out = run(
        &mut inst,
        HookId::UpdateClientData,
        HookPhase::Post,
        &ucd_post_ev,
    );
    assert!(
        out.storage_writes
            .contains(&("ucd_post".to_string(), Some("0:7:90".to_string())))
    );

    // 2. GetWeaponData Pre (SUPERCEDE on slot 1) & Post
    let gwd_pre_ev = ActiveEvent {
        i32_args: [1, 0, 0, 0, 0, 0],
        ..Default::default()
    };
    let out = run(
        &mut inst,
        HookId::GetWeaponData,
        HookPhase::Pre,
        &gwd_pre_ev,
    );
    assert_eq!(out.action, HookAction::Supercede);
    assert!(
        out.storage_writes
            .contains(&("gwd_pre".to_string(), Some("1:0".to_string())))
    );

    let gwd_post_ev = ActiveEvent {
        i32_args: [0, 1, 1, 0, 0, 0],
        ..Default::default()
    };
    let out = run(
        &mut inst,
        HookId::GetWeaponData,
        HookPhase::Post,
        &gwd_post_ev,
    );
    assert!(
        out.storage_writes
            .contains(&("gwd_post".to_string(), Some("0:1".to_string())))
    );

    // 3. AddToFullPack Pre (SUPERCEDE for viewer=0 ent=2) & Post
    let atfp_pre_ev = ActiveEvent {
        i32_args: [0, 2, 1, 1, 0, 0],
        ..Default::default()
    };
    let out = run(
        &mut inst,
        HookId::AddToFullPack,
        HookPhase::Pre,
        &atfp_pre_ev,
    );
    assert_eq!(out.action, HookAction::Supercede);
    assert!(
        out.storage_writes
            .contains(&("atfp_pre".to_string(), Some("0:2:1:1:0:1".to_string())))
    );

    let atfp_post_ev = ActiveEvent {
        i32_args: [0, 1, 1, 1, 1, 1],
        ..Default::default()
    };
    let out = run(
        &mut inst,
        HookId::AddToFullPack,
        HookPhase::Post,
        &atfp_post_ev,
    );
    assert_eq!(out.action, HookAction::Continue);
    assert!(
        out.storage_writes
            .contains(&("atfp_post".to_string(), Some("0:1:1".to_string())))
    );
}

#[test]
fn gap_208_python_fault_dump_path_replay_and_deterministic_rng_seed() {
    let py_src = r#"
import random
from cs16 import mod, HookId

@mod.info(
    id="gap208_py_rng",
    name="GAP-208 Py RNG Fault",
    version="1.0.0",
    permissions=["storage"],
)
def _meta():
    pass

call_n = 0

@mod.hook(HookId.START_FRAME, phase="pre")
def on_frame(ev):
    global call_n
    call_n += 1
    roll = random.randint(1, 1000000)
    mod.storage.set("last_roll", str(roll))
    if call_n >= 2 or mod.storage.get("force_fault", "0") == "1":
        raise RuntimeError(f"rng_roll={roll}")
"#;

    let tmp_dir = std::env::temp_dir().join(format!("cs16_gap208_py_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let script_path = tmp_dir.join("gap208_py_rng.py");
    std::fs::write(&script_path, py_src).unwrap();

    let mut host = ServerModHost::new();
    attach_python_runtime(&mut host);
    host.load_python_file(&script_path).expect("load py file");

    let mut server = Server::new(
        ServerConfig::default(),
        ServerMap::stub("de_dust2"),
        ModdedGame::new(CsGame::new(), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    let mut hub = LoopbackHub::new();

    // Frame 1 succeeds with its own per-call RNG seed; Frame 2 faults with a distinct per-call
    // RNG seed recorded in ModFaultDump.
    server.frame(&mut hub, 0.01);
    server.frame(&mut hub, 0.02);

    let mut dump = server
        .game()
        .host
        .latest_fault()
        .expect("fault dump recorded for .py plugin");
    assert_eq!(dump.mod_id, "gap208_py_rng");
    assert_ne!(dump.rng_seed, 0, "rng_seed must never be 0");
    assert_ne!(
        dump.rng_seed, DEFAULT_RNG_SEED,
        "per-call rng_seed must vary from static default"
    );
    let live_roll = dump
        .error
        .split("rng_roll=")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .expect("rng_roll in live error")
        .to_string();

    // Trigger fault on the very first call during fresh single-call replay so we directly compare
    // the random roll generated from `dump.rng_seed`.
    dump.storage_cache
        .insert("force_fault".to_string(), "1".to_string());

    // 1. Library path replay (`replay_fault_dump_from_path`) on `.py` file — both with explicit
    //    `mod_override` AND via `dump.source_path` (`None`)!
    let dump_path = tmp_dir.join("fault.json");
    std::fs::write(&dump_path, dump.to_json()).unwrap();
    let _rt = PyModRuntime::new();
    let path_report =
        replay_fault_dump_from_path(&dump_path, Some(&script_path)).expect("replay .py from path");
    let auto_path_report =
        replay_fault_dump_from_path(&dump_path, None).expect("replay .py from dump.source_path");
    assert_eq!(auto_path_report.outcome, path_report.outcome);
    let ReplayOutcome::Fault(ref replay_err) = path_report.outcome else {
        panic!(
            "expected fault replay outcome, got {:?}",
            path_report.outcome
        );
    };
    assert!(
        replay_err.contains(&format!("rng_roll={live_roll}")),
        "replay roll must match original live roll! live=`{}` replay=`{}`",
        dump.error,
        replay_err
    );

    // 2. `ReplayTarget::Python(source)` produces identical result for same seed and different
    //    result when `dump.rng_seed` changes.
    let same_seed_report = replay_fault_dump(&dump, ReplayTarget::Python(py_src));
    assert_eq!(same_seed_report.outcome, path_report.outcome);

    let mut alt_dump = dump.clone();
    alt_dump.rng_seed ^= 0x1234_5678_9ABC_DEF0;
    let diff_seed_report = replay_fault_dump(&alt_dump, ReplayTarget::Python(py_src));
    let ReplayOutcome::Fault(ref alt_err) = diff_seed_report.outcome else {
        panic!("expected fault with alternate seed");
    };
    assert_ne!(
        alt_err, replay_err,
        "different rng_seed must produce different deterministic Python random output"
    );

    // 3. Verify ModInstance::set_rng_seed / rng_seed roundtrip on PyModInstance.
    let mut inst = PyModInstance::from_source(
        "gap208_check",
        "check.py",
        py_src,
        default_python_permissions(),
        1024 * 1024,
    )
    .unwrap();
    inst.set_rng_seed(0xCAFE_BABE_1234_5678);
    assert_eq!(inst.rng_seed(), 0xCAFE_BABE_1234_5678);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn gap_209_vip_system_py_rpc_is_vip_receives_live_snapshot() {
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let vip_py_path = manifest_dir
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("mods")
        .join("community")
        .join("vip_system.py");
    assert!(
        vip_py_path.is_file(),
        "expected mods/community/vip_system.py at {}",
        vip_py_path.display()
    );

    let caller_py = r#"
from cs16 import mod, HookId, HookAction

@mod.info(
    id="vip_rpc_caller",
    name="VIP RPC Caller",
    version="1.0.0",
    permissions=["rpc", "storage", "entities"],
)
def _meta():
    pass

@mod.hook(HookId.START_FRAME, phase="post")
def on_frame(ev):
    r0 = mod.call_fn("vip.is_vip", 0)
    r1 = mod.call_fn("vip.is_vip", 1)
    mod.leaderboard.upsert("vip_check", "slot0", float(r0), str(r0))
    mod.leaderboard.upsert("vip_check", "slot1", float(r1), str(r1))
    return HookAction.CONTINUE
"#;

    let mut host = ServerModHost::new();
    attach_python_runtime(&mut host);
    host.load_python_file(&vip_py_path)
        .expect("load real mods/community/vip_system.py");
    host.load_python_source("vip_rpc_caller", "vip_rpc_caller.py", caller_py, None)
        .expect("load caller");

    struct TwoClientGame;
    impl cs_engine::GameDll for TwoClientGame {
        fn usermsgs(&self) -> cs_proto48::usermsg::UserMsgRegistry {
            cs_proto48::usermsg::UserMsgRegistry::default()
        }
        fn server_activate(&mut self, eng: &mut cs_engine::EngineApi<'_>) {
            let s0 = eng.create_fake_client("VipPlayer");
            let s1 = eng.create_fake_client("RegularPlayer");
            assert_eq!((s0, s1), (Some(0), Some(1)));
        }
        fn server_deactivate(&mut self, _eng: &mut cs_engine::EngineApi<'_>) {}
        fn spawn_entity(
            &mut self,
            _eng: &mut cs_engine::EngineApi<'_>,
            _id: cs_engine::EdictId,
            _classname: &str,
            _keys: &[(String, String)],
        ) -> bool {
            true
        }
        fn client_connect(
            &mut self,
            _eng: &mut cs_engine::EngineApi<'_>,
            _slot: u8,
        ) -> Result<(), String> {
            Ok(())
        }
        fn client_put_in_server(&mut self, _eng: &mut cs_engine::EngineApi<'_>, _slot: u8) {}
        fn client_disconnect(&mut self, _eng: &mut cs_engine::EngineApi<'_>, _slot: u8) {}
        fn client_command(
            &mut self,
            _eng: &mut cs_engine::EngineApi<'_>,
            _slot: u8,
            _argv: &[String],
        ) {
        }
        fn client_userinfo_changed(&mut self, _eng: &mut cs_engine::EngineApi<'_>, _slot: u8) {}
        fn run_usercmd(
            &mut self,
            _eng: &mut cs_engine::EngineApi<'_>,
            _slot: u8,
            _cmd: &cs_proto48::delta::GoldSrcUserCmd,
            _random_seed: u32,
        ) {
        }
        fn start_frame(&mut self, _eng: &mut cs_engine::EngineApi<'_>, _frametime: f32) {}
        fn update_client_data(
            &mut self,
            _eng: &mut cs_engine::EngineApi<'_>,
            _slot: u8,
        ) -> cs_proto48::delta::GoldSrcClientData {
            cs_proto48::delta::GoldSrcClientData::default()
        }
    }

    let services = host.services();
    let cvars = CVarRegistry::new_with_defaults();

    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        ModdedGame::new(TwoClientGame, host),
        DeltaRegistry::cs16_default(),
        cvars,
    );
    let mut hub = LoopbackHub::new();

    // Grant AMXX flag 't' (VIP) to slot 0 only, leaving slot 1 as a regular user.
    {
        let mut svc = services.lock();
        svc.admins.set_slot_flags(0, AdminFlags::parse_str("t"));
        svc.admins.set_slot_flags(1, AdminFlags::parse_str("z"));
    }

    server.frame(&mut hub, 0.05);

    let svc = services.lock();
    let (e0, _) = svc
        .leaderboards
        .rank("vip_check", "slot0")
        .expect("slot0 RPC result recorded");
    let (e1, _) = svc
        .leaderboards
        .rank("vip_check", "slot1")
        .expect("slot1 RPC result recorded");
    assert_eq!(
        e0.payload_json, "1",
        "vip.is_vip(0) MUST return 1 using cached live EngineSnapshot"
    );
    assert_eq!(
        e1.payload_json, "0",
        "vip.is_vip(1) MUST return 0 for non-VIP player"
    );
}
