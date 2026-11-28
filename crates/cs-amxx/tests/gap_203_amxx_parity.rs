//! GAP-203 behavioural tests for `cs-amxx`:
//! - `cellarray` (`ArrayCreate`..`ArrayDestroy`) and `celltrie` (`TrieCreate`..`TrieDestroy`)
//! - Authentic `hamsandwich` canonical `Ham_*` ID table + safe unknown-ID fallback without
//!   aborting `plugin_init()`
//! - Real non-zero `cid` for `register_clcmd`/`register_concmd`/`register_srvcmd`, `cmd_access`,
//!   `set_user_flags`/`remove_user_flags`/`get_user_flags`, `read_argc`/`read_argv`/`read_args`,
//!   and chat command dispatch (`say /vip`)
//! - `fakemeta` (`engfunc`, `dllfunc`, `register_forward`/`unregister_forward`, `get_tr2`)
//! - Classic menus (`register_menuid`/`register_menucmd`/`show_menu`) + `fun` & `engine` natives.

use std::cell::RefCell;
use std::rc::Rc;

use cs_amxx::amxxfile::build_test_amxx_plugin;
use cs_amxx::fakemeta::{FMRES_IGNORED, dll_func, eng_func, fm_forward, tr_const};
use cs_amxx::natives::{
    CMD_CID_BASE, HAM_IGNORED, HamFunction, NoCsHooks, PLUGIN_CONTINUE, PLUGIN_HANDLED, ev_const,
    pev_const,
};
use cs_amxx::vm::op::*;
use cs_amxx::{AmxxGame, AmxxRuntime, encode_weapon_ent};
use cs_cvar::CVarRegistry;
use cs_engine::{EdictId, EngineApi, FullPackCtx, GameDll, Server, ServerConfig, ServerMap};
use cs_proto48::delta::{DeltaRegistry, GoldSrcClientData, GoldSrcEntityState, GoldSrcUserCmd};
use cs_proto48::usermsg::UserMsgRegistry;
use cs_transport::{PacketTransport, PeerAddr, TransportError};

struct DataBuilder {
    bytes: Vec<u8>,
}

impl DataBuilder {
    fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    fn align4(&mut self) {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
    }

    fn add_str(&mut self, s: &str) -> u32 {
        self.align4();
        let addr = self.bytes.len() as u32;
        for &b in s.as_bytes() {
            self.bytes.extend_from_slice(&i32::from(b).to_le_bytes());
        }
        self.bytes.extend_from_slice(&0i32.to_le_bytes());
        addr
    }

    fn add_cell(&mut self, val: i32) -> u32 {
        self.align4();
        let addr = self.bytes.len() as u32;
        self.bytes.extend_from_slice(&val.to_le_bytes());
        addr
    }

    fn add_vec3(&mut self, v: [f32; 3]) -> u32 {
        self.align4();
        let addr = self.bytes.len() as u32;
        for f in v {
            self.bytes
                .extend_from_slice(&(f.to_bits() as i32).to_le_bytes());
        }
        addr
    }

    fn alloc_cells(&mut self, count: usize) -> u32 {
        self.align4();
        let addr = self.bytes.len() as u32;
        self.bytes.resize(self.bytes.len() + count * 4, 0);
        addr
    }
}

#[derive(Clone, Copy)]
#[allow(dead_code)]
enum Arg {
    Const(i32),
    Param(u32),
    Pri,
    Mem(u32),
}

struct CodeBuilder {
    cells: Vec<u32>,
    publics: Vec<(String, u32)>,
    natives: Vec<String>,
}

#[allow(dead_code)]
impl CodeBuilder {
    fn new(natives: &[&str]) -> Self {
        Self {
            cells: vec![OP_HALT, 0],
            publics: Vec::new(),
            natives: natives.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    fn native_idx(&self, name: &str) -> u32 {
        self.natives
            .iter()
            .position(|n| n == name)
            .unwrap_or_else(|| panic!("undeclared native {name}")) as u32
    }

    fn begin_public(&mut self, name: &str) {
        let off = (self.cells.len() * 4) as u32;
        self.publics.push((name.to_string(), off));
        self.cells.push(OP_PROC);
    }

    fn call_native(&mut self, name: &str, args: &[Arg]) {
        let idx = self.native_idx(name);
        for &arg in args.iter().rev() {
            match arg {
                Arg::Const(v) => {
                    self.cells.push(OP_PUSH_C);
                    self.cells.push(v as u32);
                }
                Arg::Param(p) => {
                    self.cells.push(OP_LOAD_S_PRI);
                    self.cells.push(12 + p * 4);
                    self.cells.push(OP_PUSH_PRI);
                }
                Arg::Pri => {
                    self.cells.push(OP_PUSH_PRI);
                }
                Arg::Mem(addr) => {
                    self.cells.push(OP_LOAD_PRI);
                    self.cells.push(addr);
                    self.cells.push(OP_PUSH_PRI);
                }
            }
        }
        let param_bytes = (args.len() * 4) as u32;
        self.cells.push(OP_PUSH_C);
        self.cells.push(param_bytes);
        self.cells.push(OP_SYSREQ_C);
        self.cells.push(idx);
        self.cells.push(OP_STACK);
        self.cells.push(param_bytes + 4);
    }

    fn store_pri(&mut self, addr: u32) {
        self.cells.push(OP_STOR_PRI);
        self.cells.push(addr);
    }

    fn load_pri(&mut self, addr: u32) {
        self.cells.push(OP_LOAD_PRI);
        self.cells.push(addr);
    }

    fn add_const(&mut self, val: i32) {
        self.cells.push(OP_ADD_C);
        self.cells.push(val as u32);
    }

    fn ret_pri(&mut self) {
        self.cells.push(OP_RETN);
    }

    fn ret_const(&mut self, val: i32) {
        self.cells.push(OP_CONST_PRI);
        self.cells.push(val as u32);
        self.cells.push(OP_RETN);
    }

    fn build(&self, data: &DataBuilder) -> Vec<u8> {
        let pub_refs: Vec<(&str, u32)> =
            self.publics.iter().map(|(n, o)| (n.as_str(), *o)).collect();
        let nat_refs: Vec<&str> = self.natives.iter().map(String::as_str).collect();
        build_test_amxx_plugin(&pub_refs, &nat_refs, &[], &self.cells, &data.bytes, 4096, 0)
    }
}

struct NullTransport;
impl PacketTransport for NullTransport {
    fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
        None
    }
    fn send(&mut self, _to: PeerAddr, _data: &[u8]) -> Result<(), TransportError> {
        Ok(())
    }
}

struct StubInner;

impl GameDll for StubInner {
    fn usermsgs(&self) -> UserMsgRegistry {
        UserMsgRegistry::default()
    }
    fn server_activate(&mut self, _eng: &mut EngineApi<'_>) {}
    fn server_deactivate(&mut self, _eng: &mut EngineApi<'_>) {}
    fn spawn_entity(
        &mut self,
        _eng: &mut EngineApi<'_>,
        _id: EdictId,
        _classname: &str,
        _keys: &[(String, String)],
    ) -> bool {
        true
    }
    fn client_connect(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) -> Result<(), String> {
        Ok(())
    }
    fn client_put_in_server(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) {}
    fn client_disconnect(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) {}
    fn client_command(&mut self, _eng: &mut EngineApi<'_>, _slot: u8, _argv: &[String]) {}
    fn client_userinfo_changed(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) {}
    fn run_usercmd(
        &mut self,
        _eng: &mut EngineApi<'_>,
        _slot: u8,
        _cmd: &GoldSrcUserCmd,
        _random_seed: u32,
    ) {
    }
    fn post_usercmd(&mut self, _eng: &mut EngineApi<'_>, _slot: u8, _cmd: &GoldSrcUserCmd) {}
    fn start_frame(&mut self, _eng: &mut EngineApi<'_>, _frametime: f32) {}
    fn think(&mut self, _eng: &mut EngineApi<'_>, _id: EdictId) {}
    fn touch(&mut self, _eng: &mut EngineApi<'_>, _toucher: EdictId, _other: EdictId) {}
    fn blocked(&mut self, _eng: &mut EngineApi<'_>, _pusher: EdictId, _other: EdictId) {}
    fn update_client_data(&mut self, _eng: &mut EngineApi<'_>, _slot: u8) -> GoldSrcClientData {
        GoldSrcClientData::default()
    }
    fn server_command(&mut self, _eng: &mut EngineApi<'_>, _argv: &[String]) -> Option<String> {
        None
    }
    fn add_to_full_pack(
        &mut self,
        _eng: &mut EngineApi<'_>,
        _ctx: &FullPackCtx<'_>,
        _state: &mut GoldSrcEntityState,
    ) -> bool {
        true
    }
}

impl cs_amxx::AmxxCsHooks for StubInner {
    fn get_user_money(&self, _slot: u8) -> i32 {
        0
    }
    fn set_user_money(&mut self, slot: u8, eng: &mut EngineApi<'_>, amount: i32, flash: bool) {
        NoCsHooks.set_user_money(slot, eng, amount, flash);
    }
    fn get_user_team(&self, _slot: u8) -> i32 {
        0
    }
    fn set_user_team(&mut self, _slot: u8, _eng: &mut EngineApi<'_>, _team: i32) {}
    fn get_user_deaths(&self, _slot: u8) -> i32 {
        0
    }
    fn set_user_deaths(
        &mut self,
        _slot: u8,
        _eng: &mut EngineApi<'_>,
        _deaths: i32,
        _scoreboard: bool,
    ) {
    }
    fn give_item(&mut self, _slot: u8, _eng: &mut EngineApi<'_>, _item: &str) -> bool {
        false
    }
    fn strip_user_weapons(&mut self, _slot: u8, _eng: &mut EngineApi<'_>) {}
    fn get_user_armor(&self, _slot: u8, _eng: &EngineApi<'_>) -> i32 {
        0
    }
    fn set_user_armor(
        &mut self,
        _slot: u8,
        _eng: &mut EngineApi<'_>,
        _armor: i32,
        _armor_type: i32,
    ) {
    }
}

type FrameAction = Box<dyn FnOnce(&mut AmxxGame<StubInner>, &mut EngineApi<'_>)>;

struct StubDriver {
    game: AmxxGame<StubInner>,
    pending: Rc<RefCell<Option<FrameAction>>>,
}

impl GameDll for StubDriver {
    fn usermsgs(&self) -> UserMsgRegistry {
        self.game.usermsgs()
    }
    fn server_activate(&mut self, eng: &mut EngineApi<'_>) {
        self.game.server_activate(eng);
    }
    fn server_deactivate(&mut self, eng: &mut EngineApi<'_>) {
        self.game.server_deactivate(eng);
    }
    fn spawn_entity(
        &mut self,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        classname: &str,
        keys: &[(String, String)],
    ) -> bool {
        self.game.spawn_entity(eng, id, classname, keys)
    }
    fn client_connect(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> Result<(), String> {
        self.game.client_connect(eng, slot)
    }
    fn client_put_in_server(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        self.game.client_put_in_server(eng, slot);
    }
    fn client_disconnect(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        self.game.client_disconnect(eng, slot);
    }
    fn client_command(&mut self, eng: &mut EngineApi<'_>, slot: u8, argv: &[String]) {
        self.game.client_command(eng, slot, argv);
    }
    fn client_userinfo_changed(&mut self, eng: &mut EngineApi<'_>, slot: u8) {
        self.game.client_userinfo_changed(eng, slot);
    }
    fn run_usercmd(&mut self, eng: &mut EngineApi<'_>, slot: u8, cmd: &GoldSrcUserCmd, seed: u32) {
        self.game.run_usercmd(eng, slot, cmd, seed);
    }
    fn post_usercmd(&mut self, eng: &mut EngineApi<'_>, slot: u8, cmd: &GoldSrcUserCmd) {
        self.game.post_usercmd(eng, slot, cmd);
    }
    fn start_frame(&mut self, eng: &mut EngineApi<'_>, frametime: f32) {
        self.game.start_frame(eng, frametime);
        if let Some(f) = self.pending.borrow_mut().take() {
            f(&mut self.game, eng);
        }
    }
    fn think(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        self.game.think(eng, id);
    }
    fn touch(&mut self, eng: &mut EngineApi<'_>, toucher: EdictId, other: EdictId) {
        self.game.touch(eng, toucher, other);
    }
    fn blocked(&mut self, eng: &mut EngineApi<'_>, pusher: EdictId, other: EdictId) {
        self.game.blocked(eng, pusher, other);
    }
    fn update_client_data(&mut self, eng: &mut EngineApi<'_>, slot: u8) -> GoldSrcClientData {
        self.game.update_client_data(eng, slot)
    }
    fn server_command(&mut self, eng: &mut EngineApi<'_>, argv: &[String]) -> Option<String> {
        self.game.server_command(eng, argv)
    }
    fn add_to_full_pack(
        &mut self,
        eng: &mut EngineApi<'_>,
        ctx: &FullPackCtx<'_>,
        state: &mut GoldSrcEntityState,
    ) -> bool {
        self.game.add_to_full_pack(eng, ctx, state)
    }
}

struct StubHarness {
    srv: Server<StubDriver>,
    pending: Rc<RefCell<Option<FrameAction>>>,
    now: f64,
}

impl StubHarness {
    fn new(plugin_bytes: Vec<u8>) -> Self {
        let mut rt = AmxxRuntime::new();
        rt.load_plugin("gap203.amxx", &plugin_bytes)
            .expect("load plugin");
        let pending = Rc::new(RefCell::new(None));
        let driver = StubDriver {
            game: AmxxGame::with_runtime(StubInner, rt),
            pending: Rc::clone(&pending),
        };
        let srv = Server::new(
            ServerConfig {
                max_clients: 8,
                ..ServerConfig::default()
            },
            ServerMap::stub("de_dust2"),
            driver,
            DeltaRegistry::cs16_default(),
            CVarRegistry::new_with_defaults(),
        );
        Self {
            srv,
            pending,
            now: 0.0,
        }
    }

    fn run(&mut self, f: impl FnOnce(&mut AmxxGame<StubInner>, &mut EngineApi<'_>) + 'static) {
        *self.pending.borrow_mut() = Some(Box::new(f));
        let mut net = NullTransport;
        self.now += 0.05;
        self.srv.frame(&mut net, self.now);
    }

    fn tick(&mut self) {
        let mut net = NullTransport;
        self.now += 0.05;
        self.srv.frame(&mut net, self.now);
    }

    fn prints(&self) -> &[String] {
        self.srv.game().game.runtime().state.server_prints()
    }
}

#[test]
fn gap_203_cellarray_and_celltrie_handles_roundtrip() {
    let mut data = DataBuilder::new();
    let s_alpha = data.add_str("alpha");
    let s_beta = data.add_str("beta");
    let s_k1 = data.add_str("kills");
    let s_k2 = data.add_str("tag");
    let s_val = data.add_str("VIP");
    let s_fmt = data.add_str("ARR:%d:%d:%s:TRIE:%d:%s:%d:%d");
    let g_arr = data.add_cell(0);
    let g_arr_str = data.add_cell(0);
    let g_trie = data.add_cell(0);
    let g_sz = data.add_cell(0);
    let g_c0 = data.add_cell(0);
    let g_tcell = data.add_cell(0);
    let g_exists_before = data.add_cell(0);
    let g_exists_after = data.add_cell(0);
    let buf_arr = data.alloc_cells(32);
    let buf_trie = data.alloc_cells(32);

    let mut code = CodeBuilder::new(&[
        "ArrayCreate",
        "ArrayPushCell",
        "ArraySetCell",
        "ArrayGetCell",
        "ArrayPushString",
        "ArrayGetString",
        "ArrayDeleteItem",
        "ArraySize",
        "ArrayClear",
        "ArrayDestroy",
        "TrieCreate",
        "TrieSetCell",
        "TrieGetCell",
        "TrieSetString",
        "TrieGetString",
        "TrieKeyExists",
        "TrieDeleteKey",
        "TrieClear",
        "TrieDestroy",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    // Cell array: push 10, 20, 30 -> set idx 1 = 99 -> delete idx 0 -> size=2, item[0]=99
    code.call_native("ArrayCreate", &[Arg::Const(1), Arg::Const(4)]);
    code.store_pri(g_arr);
    code.call_native("ArrayPushCell", &[Arg::Mem(g_arr), Arg::Const(10)]);
    code.call_native("ArrayPushCell", &[Arg::Mem(g_arr), Arg::Const(20)]);
    code.call_native("ArrayPushCell", &[Arg::Mem(g_arr), Arg::Const(30)]);
    code.call_native(
        "ArraySetCell",
        &[Arg::Mem(g_arr), Arg::Const(1), Arg::Const(99)],
    );
    code.call_native("ArrayDeleteItem", &[Arg::Mem(g_arr), Arg::Const(0)]);
    code.call_native("ArraySize", &[Arg::Mem(g_arr)]);
    code.store_pri(g_sz);
    code.call_native("ArrayGetCell", &[Arg::Mem(g_arr), Arg::Const(0)]);
    code.store_pri(g_c0);
    code.call_native("ArrayClear", &[Arg::Mem(g_arr)]);
    code.call_native("ArrayDestroy", &[Arg::Const(g_arr as i32)]);

    // String array: push "alpha", "beta", read idx 1 -> "beta"
    code.call_native("ArrayCreate", &[Arg::Const(32), Arg::Const(2)]);
    code.store_pri(g_arr_str);
    code.call_native(
        "ArrayPushString",
        &[Arg::Mem(g_arr_str), Arg::Const(s_alpha as i32)],
    );
    code.call_native(
        "ArrayPushString",
        &[Arg::Mem(g_arr_str), Arg::Const(s_beta as i32)],
    );
    code.call_native(
        "ArrayGetString",
        &[
            Arg::Mem(g_arr_str),
            Arg::Const(1),
            Arg::Const(buf_arr as i32),
            Arg::Const(31),
        ],
    );
    code.call_native("ArrayDestroy", &[Arg::Const(g_arr_str as i32)]);

    // Trie: set "kills"=42, "tag"="VIP", check exists, delete "kills", check exists again
    code.call_native("TrieCreate", &[]);
    code.store_pri(g_trie);
    code.call_native(
        "TrieSetCell",
        &[Arg::Mem(g_trie), Arg::Const(s_k1 as i32), Arg::Const(42)],
    );
    code.call_native(
        "TrieSetString",
        &[
            Arg::Mem(g_trie),
            Arg::Const(s_k2 as i32),
            Arg::Const(s_val as i32),
        ],
    );
    code.call_native(
        "TrieGetCell",
        &[
            Arg::Mem(g_trie),
            Arg::Const(s_k1 as i32),
            Arg::Const(g_tcell as i32),
        ],
    );
    code.call_native(
        "TrieGetString",
        &[
            Arg::Mem(g_trie),
            Arg::Const(s_k2 as i32),
            Arg::Const(buf_trie as i32),
            Arg::Const(31),
        ],
    );
    code.call_native(
        "TrieKeyExists",
        &[Arg::Mem(g_trie), Arg::Const(s_k1 as i32)],
    );
    code.store_pri(g_exists_before);
    code.call_native(
        "TrieDeleteKey",
        &[Arg::Mem(g_trie), Arg::Const(s_k1 as i32)],
    );
    code.call_native(
        "TrieKeyExists",
        &[Arg::Mem(g_trie), Arg::Const(s_k1 as i32)],
    );
    code.store_pri(g_exists_after);
    code.call_native("TrieClear", &[Arg::Mem(g_trie)]);
    code.call_native("TrieDestroy", &[Arg::Const(g_trie as i32)]);

    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt as i32),
            Arg::Const(g_sz as i32),
            Arg::Const(g_c0 as i32),
            Arg::Const(buf_arr as i32),
            Arg::Const(g_tcell as i32),
            Arg::Const(buf_trie as i32),
            Arg::Const(g_exists_before as i32),
            Arg::Const(g_exists_after as i32),
        ],
    );
    code.ret_const(0);

    let h = StubHarness::new(code.build(&data));
    let prints = h.prints();
    assert!(
        prints.iter().any(|p| p == "ARR:2:99:beta:TRIE:42:VIP:1:0"),
        "expected cellarray + celltrie roundtrip output, prints={prints:?}"
    );
}

#[test]
fn gap_203_ham_canonical_ids_and_unknown_id_fallback() {
    // Pin official AMX Mod X `ham_const.inc` ID ordering.
    assert_eq!(HamFunction::Spawn as i32, 0);
    assert_eq!(HamFunction::Precache as i32, 1);
    assert_eq!(HamFunction::ObjectCaps as i32, 3);
    assert_eq!(HamFunction::Activate as i32, 4);
    assert_eq!(HamFunction::TraceAttack as i32, 8);
    assert_eq!(HamFunction::TakeDamage as i32, 9);
    assert_eq!(HamFunction::TakeHealth as i32, 10);
    assert_eq!(HamFunction::Killed as i32, 11);
    assert_eq!(HamFunction::BloodColor as i32, 12);
    assert_eq!(HamFunction::Think as i32, 41);
    assert_eq!(HamFunction::Touch as i32, 42);
    assert_eq!(HamFunction::Use as i32, 43);
    assert_eq!(HamFunction::Blocked as i32, 44);
    assert_eq!(HamFunction::PlayerJump as i32, 55);
    assert_eq!(HamFunction::PlayerDuck as i32, 56);
    assert_eq!(HamFunction::PlayerPreThink as i32, 57);
    assert_eq!(HamFunction::PlayerPostThink as i32, 58);
    assert_eq!(HamFunction::ItemDeploy as i32, 66);
    assert_eq!(HamFunction::ItemHolster as i32, 68);
    assert_eq!(HamFunction::ItemAttachToPlayer as i32, 74);
    assert_eq!(HamFunction::WeaponPrimaryAttack as i32, 87);
    assert_eq!(HamFunction::WeaponSecondaryAttack as i32, 88);
    assert_eq!(HamFunction::WeaponReload as i32, 89);
    assert_eq!(HamFunction::WeaponWeaponIdle as i32, 90);
    assert_eq!(HamFunction::CsRoundRespawn as i32, 98);
    assert_eq!(HamFunction::CsWeaponSendWeaponAnim as i32, 186);
    assert_eq!(HamFunction::CsPlayerResetMaxSpeed as i32, 187);

    // Build plugin that registers supported AND valid-range unmapped Ham IDs (`150`, `350`)
    // plus DisableHamForward/EnableHamForward — `plugin_init()` must NOT abort!
    let mut data = DataBuilder::new();
    let s_player = data.add_str("player");
    let s_ak = data.add_str("weapon_ak47");
    let s_cb = data.add_str("on_ham");
    let s_fmt = data.add_str("HAM_INIT:%d:%d:%d:%d");
    let g_h1 = data.add_cell(0);
    let g_h2 = data.add_cell(0);
    let g_h_unk1 = data.add_cell(0);
    let g_h_unk2 = data.add_cell(0);

    let mut code = CodeBuilder::new(&[
        "RegisterHam",
        "DisableHamForward",
        "EnableHamForward",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(98), // Ham_CS_RoundRespawn
            Arg::Const(s_player as i32),
            Arg::Const(s_cb as i32),
            Arg::Const(1),
        ],
    );
    code.store_pri(g_h1);
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(66), // Ham_Item_Deploy
            Arg::Const(s_ak as i32),
            Arg::Const(s_cb as i32),
            Arg::Const(0),
        ],
    );
    code.store_pri(g_h2);
    // Valid-range unmapped Ham IDs (e.g. TFC/DoD/NS virtuals in 0..HAM_LAST_ENTRY):
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(150),
            Arg::Const(s_player as i32),
            Arg::Const(s_cb as i32),
            Arg::Const(0),
        ],
    );
    code.store_pri(g_h_unk1);
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(350),
            Arg::Const(s_player as i32),
            Arg::Const(s_cb as i32),
            Arg::Const(1),
        ],
    );
    code.store_pri(g_h_unk2);
    code.call_native("DisableHamForward", &[Arg::Mem(g_h1)]);
    code.call_native("EnableHamForward", &[Arg::Mem(g_h1)]);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt as i32),
            Arg::Const(g_h1 as i32),
            Arg::Const(g_h2 as i32),
            Arg::Const(g_h_unk1 as i32),
            Arg::Const(g_h_unk2 as i32),
        ],
    );
    code.ret_const(0);

    code.begin_public("on_ham");
    code.ret_const(HAM_IGNORED);

    let h = StubHarness::new(code.build(&data));
    let prints = h.prints();
    assert!(
        prints.iter().any(|p| p == "HAM_INIT:1:2:3:4"),
        "expected all RegisterHam calls including valid unmapped IDs to return handles without aborting plugin_init, prints={prints:?}"
    );
}

#[test]
fn gap_203_cmd_access_real_cid_chat_cmds_and_user_flags() {
    const ADMIN_KICK: i32 = 1 << 2; // flag 'c'
    let mut data = DataBuilder::new();
    let s_kick = data.add_str("amx_kick");
    let s_cb_kick = data.add_str("cb_kick");
    let s_kick_info = data.add_str("<target>");
    let s_vip = data.add_str("say /vip");
    let s_cb_vip = data.add_str("cb_vip");
    let s_grant = data.add_str("grant_kick");
    let s_cb_grant = data.add_str("cb_grant");
    let s_revoke = data.add_str("revoke_kick");
    let s_cb_revoke = data.add_str("cb_revoke");
    let s_srv = data.add_str("srv_ping");
    let s_cb_srv = data.add_str("cb_srv");
    let s_fmt_kick = data.add_str("KICK:id=%d:lvl=%d:cid=%d:ok=%d:argc=%d:arg1=%s:args=%s:cmd=%s");
    let s_fmt_vip = data.add_str("VIP:id=%d:cid=%d:args=%s");
    let s_fmt_srv = data.add_str("SRV:id=%d:cid=%d:n_all=%d:n_srv=%d:n_cl=%d");
    let s_fmt_enum = data.add_str("ENUM:%d:%s");
    let s_fmt_flags = data.add_str("FLAGS:%d");

    let g_id = data.add_cell(0);
    let g_lvl = data.add_cell(0);
    let g_cid = data.add_cell(0);
    let g_ok = data.add_cell(0);
    let g_argc = data.add_cell(0);
    let g_con_flags = data.add_cell(0);
    let g_cur_flags = data.add_cell(0);
    let g_n_all = data.add_cell(0);
    let g_n_srv = data.add_cell(0);
    let g_n_cl = data.add_cell(0);
    let g_enum_i = data.add_cell(0);
    let buf_arg1 = data.alloc_cells(32);
    let buf_args = data.alloc_cells(64);
    let buf_cmd = data.alloc_cells(32);
    let buf_info = data.alloc_cells(32);

    let mut code = CodeBuilder::new(&[
        "register_concmd",
        "register_clcmd",
        "register_srvcmd",
        "cmd_access",
        "get_concmd",
        "get_concmdsnum",
        "read_argc",
        "read_argv",
        "read_args",
        "set_user_flags",
        "remove_user_flags",
        "get_user_flags",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    code.call_native(
        "register_concmd",
        &[
            Arg::Const(s_kick as i32),
            Arg::Const(s_cb_kick as i32),
            Arg::Const(ADMIN_KICK),
            Arg::Const(s_kick_info as i32),
        ],
    );
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_vip as i32), Arg::Const(s_cb_vip as i32)],
    );
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_grant as i32), Arg::Const(s_cb_grant as i32)],
    );
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_revoke as i32), Arg::Const(s_cb_revoke as i32)],
    );
    code.call_native(
        "register_srvcmd",
        &[Arg::Const(s_srv as i32), Arg::Const(s_cb_srv as i32)],
    );
    code.ret_const(0);

    // cb_kick(id, level, cid)
    code.begin_public("cb_kick");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(16);
    code.store_pri(g_lvl);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(20);
    code.store_pri(g_cid);
    code.call_native(
        "cmd_access",
        &[Arg::Param(0), Arg::Param(1), Arg::Param(2), Arg::Const(2)],
    );
    code.store_pri(g_ok);
    code.call_native("read_argc", &[]);
    code.store_pri(g_argc);
    code.call_native(
        "read_argv",
        &[Arg::Const(1), Arg::Const(buf_arg1 as i32), Arg::Const(31)],
    );
    code.call_native("read_args", &[Arg::Const(buf_args as i32), Arg::Const(63)]);
    code.call_native(
        "get_concmd",
        &[
            Arg::Param(2),
            Arg::Const(buf_cmd as i32),
            Arg::Const(31),
            Arg::Const(g_con_flags as i32),
            Arg::Const(buf_info as i32),
            Arg::Const(31),
            Arg::Const(-1),
        ],
    );
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_kick as i32),
            Arg::Const(g_id as i32),
            Arg::Const(g_lvl as i32),
            Arg::Const(g_cid as i32),
            Arg::Const(g_ok as i32),
            Arg::Const(g_argc as i32),
            Arg::Const(buf_arg1 as i32),
            Arg::Const(buf_args as i32),
            Arg::Const(buf_cmd as i32),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    // cb_vip(id, level, cid)
    code.begin_public("cb_vip");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(20);
    code.store_pri(g_cid);
    code.call_native("read_args", &[Arg::Const(buf_args as i32), Arg::Const(63)]);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_vip as i32),
            Arg::Const(g_id as i32),
            Arg::Const(g_cid as i32),
            Arg::Const(buf_args as i32),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    // cb_grant(id)
    code.begin_public("cb_grant");
    code.call_native(
        "set_user_flags",
        &[Arg::Param(0), Arg::Const(ADMIN_KICK), Arg::Const(0)],
    );
    code.call_native("get_user_flags", &[Arg::Param(0), Arg::Const(0)]);
    code.store_pri(g_cur_flags);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_flags as i32),
            Arg::Const(g_cur_flags as i32),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    // cb_revoke(id)
    code.begin_public("cb_revoke");
    code.call_native(
        "remove_user_flags",
        &[Arg::Param(0), Arg::Const(ADMIN_KICK), Arg::Const(0)],
    );
    code.call_native("get_user_flags", &[Arg::Param(0), Arg::Const(0)]);
    code.store_pri(g_cur_flags);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_flags as i32),
            Arg::Const(g_cur_flags as i32),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    // cb_srv(id, level, cid) — also verifies 0-based `get_concmd(0..N)` enumeration has zero cid collision
    code.begin_public("cb_srv");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(20);
    code.store_pri(g_cid);
    code.call_native("get_concmdsnum", &[Arg::Const(-1), Arg::Const(-1)]);
    code.store_pri(g_n_all);
    code.call_native("get_concmdsnum", &[Arg::Const(-1), Arg::Const(0)]);
    code.store_pri(g_n_srv);
    code.call_native("get_concmdsnum", &[Arg::Const(-1), Arg::Const(1)]);
    code.store_pri(g_n_cl);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_srv as i32),
            Arg::Const(g_id as i32),
            Arg::Const(g_cid as i32),
            Arg::Const(g_n_all as i32),
            Arg::Const(g_n_srv as i32),
            Arg::Const(g_n_cl as i32),
        ],
    );
    for idx in 0..5i32 {
        code.cells.push(OP_CONST_PRI);
        code.cells.push(idx as u32);
        code.store_pri(g_enum_i);
        code.call_native(
            "get_concmd",
            &[
                Arg::Const(idx),
                Arg::Const(buf_cmd as i32),
                Arg::Const(31),
                Arg::Const(g_con_flags as i32),
                Arg::Const(buf_info as i32),
                Arg::Const(31),
                Arg::Const(-1),
                Arg::Const(-1),
            ],
        );
        code.call_native(
            "server_print",
            &[
                Arg::Const(s_fmt_enum as i32),
                Arg::Const(g_enum_i as i32),
                Arg::Const(buf_cmd as i32),
            ],
        );
    }
    code.ret_const(PLUGIN_HANDLED);

    let mut h = StubHarness::new(code.build(&data));
    h.run(|game, eng| {
        let slot = eng.create_fake_client("AdminTester").expect("bot");
        game.client_put_in_server(eng, slot);
        // 1. Non-admin calls `amx_kick bob` -> real cid (CMD_CID_BASE), cmd_access returns 0!
        game.client_command(eng, slot, &["amx_kick".into(), "bob".into()]);
        // 2. Grant ADMIN_KICK via set_user_flags
        game.client_command(eng, slot, &["grant_kick".into()]);
        // 3. Admin calls `amx_kick` without enough args -> cmd_access returns 0 (usage check)
        game.client_command(eng, slot, &["amx_kick".into()]);
        // 4. Admin calls `amx_kick bob` -> cmd_access returns 1!
        game.client_command(eng, slot, &["amx_kick".into(), "bob".into()]);
        // 5. Revoke ADMIN_KICK -> denied again
        game.client_command(eng, slot, &["revoke_kick".into()]);
        game.client_command(eng, slot, &["amx_kick".into(), "bob".into()]);
        // 6. Chat command `say /vip gold` -> cb_vip fires with real cid = CMD_CID_BASE + 1
        game.client_command(eng, slot, &["say".into(), "/vip gold".into()]);
        // 7. Server command `srv_ping` -> cb_srv fires with id=0, cid=CMD_CID_BASE + 4
        let _ = game.server_command(eng, &["srv_ping".into()]);
    });

    let cid_kick = CMD_CID_BASE;
    let cid_vip = CMD_CID_BASE + 1;
    let cid_srv = CMD_CID_BASE + 4;
    let prints = h.prints();
    assert!(
        prints.iter().any(|p| {
            p == &format!(
                "KICK:id=1:lvl=4:cid={cid_kick}:ok=0:argc=2:arg1=bob:args=bob:cmd=amx_kick"
            )
        }),
        "non-admin must be denied with real cid={cid_kick}, prints={prints:?}"
    );
    assert!(
        prints
            .iter()
            .any(|p| p == "FLAGS:4" || p == "FLAGS:33554436"),
        "set_user_flags should set ADMIN_KICK bit (4), prints={prints:?}"
    );
    assert!(
        prints.iter().any(|p| {
            p == &format!("KICK:id=1:lvl=4:cid={cid_kick}:ok=0:argc=1:arg1=:args=:cmd=amx_kick")
        }),
        "insufficient args should fail cmd_access min_args check, prints={prints:?}"
    );
    assert!(
        prints.iter().any(|p| {
            p == &format!(
                "KICK:id=1:lvl=4:cid={cid_kick}:ok=1:argc=2:arg1=bob:args=bob:cmd=amx_kick"
            )
        }),
        "admin with ADMIN_KICK + args must pass cmd_access, prints={prints:?}"
    );
    assert!(
        prints
            .iter()
            .any(|p| p == "FLAGS:0" || p == "FLAGS:33554432"),
        "remove_user_flags should clear ADMIN_KICK bit, prints={prints:?}"
    );
    assert!(
        prints
            .iter()
            .any(|p| p == &format!("VIP:id=1:cid={cid_vip}:args=/vip gold")),
        "chat command `say /vip` should fire with real cid={cid_vip}, prints={prints:?}"
    );
    assert!(
        prints
            .iter()
            .any(|p| p == &format!("SRV:id=0:cid={cid_srv}:n_all=5:n_srv=2:n_cl=4")),
        "srvcmd should fire with id=0, cid={cid_srv}, and filtered concmd counts (5/2/4), prints={prints:?}"
    );
    let mut enumerated: Vec<String> = prints
        .iter()
        .filter_map(|p| p.strip_prefix("ENUM:"))
        .map(|rest| rest.split_once(':').unwrap().1.to_string())
        .collect();
    enumerated.sort();
    assert_eq!(
        enumerated,
        vec![
            "amx_kick",
            "grant_kick",
            "revoke_kick",
            "say /vip",
            "srv_ping"
        ],
        "0-based get_concmd(0..N) loop must return all 5 registered commands without duplicates or skips, prints={prints:?}"
    );
}

#[test]
fn gap_203_fakemeta_engfunc_dllfunc_and_register_forward() {
    let mut data = DataBuilder::new();
    let s_cls = data.add_str("info_target");
    let s_field_cls = data.add_str("classname");
    let s_on_frame = data.add_str("on_fm_frame");
    let s_fmt = data.add_str("FM:ent=%d:found=%d:sphere=%d:frac=%d:frames=%d");
    let v_origin = data.add_vec3([100.0, 200.0, 32.0]);
    let v_mins = data.add_vec3([-16.0, -16.0, -16.0]);
    let v_maxs = data.add_vec3([16.0, 16.0, 16.0]);
    let v_end = data.add_vec3([300.0, 200.0, 32.0]);

    let g_str_idx = data.add_cell(0);
    let g_ent = data.add_cell(0);
    let g_found = data.add_cell(0);
    let g_sphere = data.add_cell(0);
    let g_frac = data.add_cell(0);
    let g_fwd = data.add_cell(0);
    let g_frames = data.add_cell(0);

    let mut code = CodeBuilder::new(&[
        "engfunc",
        "dllfunc",
        "get_tr2",
        "register_forward",
        "unregister_forward",
        "floatround",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    code.call_native(
        "engfunc",
        &[Arg::Const(eng_func::ALLOC_STRING), Arg::Const(s_cls as i32)],
    );
    code.store_pri(g_str_idx);
    code.call_native(
        "engfunc",
        &[
            Arg::Const(eng_func::CREATE_NAMED_ENTITY),
            Arg::Mem(g_str_idx),
        ],
    );
    code.store_pri(g_ent);
    code.call_native(
        "engfunc",
        &[
            Arg::Const(eng_func::SET_ORIGIN),
            Arg::Mem(g_ent),
            Arg::Const(v_origin as i32),
        ],
    );
    code.call_native(
        "engfunc",
        &[
            Arg::Const(eng_func::SET_SIZE),
            Arg::Mem(g_ent),
            Arg::Const(v_mins as i32),
            Arg::Const(v_maxs as i32),
        ],
    );
    code.call_native("dllfunc", &[Arg::Const(dll_func::THINK), Arg::Mem(g_ent)]);
    code.call_native(
        "engfunc",
        &[
            Arg::Const(eng_func::FIND_ENTITY_BY_STRING),
            Arg::Const(-1),
            Arg::Const(s_field_cls as i32),
            Arg::Const(s_cls as i32),
        ],
    );
    code.store_pri(g_found);
    code.call_native(
        "engfunc",
        &[
            Arg::Const(eng_func::FIND_ENTITY_IN_SPHERE),
            Arg::Const(-1),
            Arg::Const(v_origin as i32),
            Arg::Const(64.0f32.to_bits() as i32),
        ],
    );
    code.store_pri(g_sphere);
    code.call_native(
        "engfunc",
        &[
            Arg::Const(eng_func::TRACE_LINE),
            Arg::Const(v_origin as i32),
            Arg::Const(v_end as i32),
            Arg::Const(0),
            Arg::Mem(g_ent),
            Arg::Const(0),
        ],
    );
    code.call_native(
        "get_tr2",
        &[
            Arg::Const(0),
            Arg::Const(tr_const::TR_FL_FRACTION),
            Arg::Const(g_frac as i32),
        ],
    );
    code.call_native("floatround", &[Arg::Mem(g_frac), Arg::Const(0)]);
    code.store_pri(g_frac);
    code.call_native(
        "engfunc",
        &[Arg::Const(eng_func::REMOVE_ENTITY), Arg::Mem(g_ent)],
    );
    code.call_native(
        "register_forward",
        &[
            Arg::Const(fm_forward::FM_START_FRAME),
            Arg::Const(s_on_frame as i32),
            Arg::Const(0),
        ],
    );
    code.store_pri(g_fwd);
    code.ret_const(0);

    code.begin_public("on_fm_frame");
    code.load_pri(g_frames);
    code.add_const(1);
    code.store_pri(g_frames);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt as i32),
            Arg::Const(g_ent as i32),
            Arg::Const(g_found as i32),
            Arg::Const(g_sphere as i32),
            Arg::Const(g_frac as i32),
            Arg::Const(g_frames as i32),
        ],
    );
    code.call_native(
        "unregister_forward",
        &[
            Arg::Const(fm_forward::FM_START_FRAME),
            Arg::Mem(g_fwd),
            Arg::Const(0),
        ],
    );
    code.ret_const(FMRES_IGNORED);

    let mut h = StubHarness::new(code.build(&data));
    // Frame 1 fires FM_StartFrame and unregisters it; frame 2 must NOT fire again.
    h.tick();
    h.tick();

    let prints = h.prints();
    let fm_prints: Vec<&String> = prints.iter().filter(|p| p.starts_with("FM:")).collect();
    assert_eq!(
        fm_prints.len(),
        1,
        "unregister_forward should stop FM_StartFrame after 1st frame, prints={prints:?}"
    );
    let line = fm_prints[0];
    // Entity index > 0, found == ent, sphere == ent, trace fraction == 1, frames == 1
    assert!(
        line.ends_with(":frac=1:frames=1")
            && !line.contains("ent=0")
            && !line.contains("found=0")
            && !line.contains("sphere=0"),
        "unexpected fakemeta output: {line}"
    );
}

#[test]
fn gap_203_classic_menus_and_fun_engine_natives() {
    let mut data = DataBuilder::new();
    let s_menu_title = data.add_str("ClassicMenu");
    let s_menu_body = data.add_str("ClassicMenu\n1. Enable\n2. Disable");
    let s_cb_menu = data.add_str("on_classic_key");
    let s_cmd = data.add_str("open_classic");
    let s_cb_cmd = data.add_str("cmd_open_classic");
    let s_info_target = data.add_str("info_target");
    let s_fmt = data.add_str("CLASSIC:id=%d:key=%d:god=%d:noclip=%d:foot=%d:orig=%d,%d,%d:fx=%d");
    let s_fmt_ev = data.add_str("EV_EDICT:own=%d:aim=%d:gnd=%d:wpn_own=%d:wpn_aim=%d:thk=%d,%d,%d");

    let g_id = data.add_cell(0);
    let g_key = data.add_cell(0);
    let g_god = data.add_cell(0);
    let g_noclip = data.add_cell(0);
    let g_foot = data.add_cell(0);
    let g_fx = data.add_cell(0);
    let g_ev_own = data.add_cell(0);
    let g_ev_aim = data.add_cell(0);
    let g_ev_gnd = data.add_cell(0);
    let g_wpn_own = data.add_cell(0);
    let g_wpn_aim = data.add_cell(0);
    let g_thk1 = data.add_cell(0);
    let g_thk2 = data.add_cell(0);
    let g_thk3 = data.add_cell(0);
    let g_orig_in = data.alloc_cells(3);
    let g_orig_out = data.alloc_cells(3);

    let mut code = CodeBuilder::new(&[
        "register_menuid",
        "register_menucmd",
        "register_clcmd",
        "show_menu",
        "set_user_godmode",
        "get_user_godmode",
        "set_user_noclip",
        "get_user_noclip",
        "set_user_footsteps",
        "get_user_footsteps",
        "set_user_rendering",
        "entity_get_int",
        "entity_set_edict",
        "entity_get_edict",
        "register_think",
        "unregister_think",
        "set_user_origin",
        "get_user_origin",
        "pev",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    code.call_native("register_menuid", &[Arg::Const(s_menu_title as i32)]);
    code.call_native(
        "register_menucmd",
        &[Arg::Pri, Arg::Const(0b11), Arg::Const(s_cb_menu as i32)],
    );
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_cmd as i32), Arg::Const(s_cb_cmd as i32)],
    );
    code.ret_const(0);

    code.begin_public("cmd_open_classic");
    code.call_native(
        "show_menu",
        &[
            Arg::Param(0),
            Arg::Const(0b11),
            Arg::Const(s_menu_body as i32),
            Arg::Const(-1),
            Arg::Const(s_menu_title as i32),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    // on_classic_key(id, key)
    code.begin_public("on_classic_key");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(16);
    code.store_pri(g_key);
    code.call_native("set_user_godmode", &[Arg::Param(0), Arg::Const(1)]);
    code.call_native("get_user_godmode", &[Arg::Param(0)]);
    code.store_pri(g_god);
    code.call_native("set_user_noclip", &[Arg::Param(0), Arg::Const(1)]);
    code.call_native("get_user_noclip", &[Arg::Param(0)]);
    code.store_pri(g_noclip);
    code.call_native("set_user_footsteps", &[Arg::Param(0), Arg::Const(1)]);
    code.call_native("get_user_footsteps", &[Arg::Param(0)]);
    code.store_pri(g_foot);
    // kRenderFxGlowShell = 19, RGB=(255,0,0), kRenderNormal=0, amt=16
    code.call_native(
        "set_user_rendering",
        &[
            Arg::Param(0),
            Arg::Const(19),
            Arg::Const(255),
            Arg::Const(0),
            Arg::Const(0),
            Arg::Const(0),
            Arg::Const(16),
        ],
    );
    code.call_native(
        "entity_get_int",
        &[Arg::Param(0), Arg::Const(ev_const::EV_INT_RENDERFX)],
    );
    code.store_pri(g_fx);
    // Populate origin = [10, 20, 30] in g_orig_in
    code.cells.push(OP_CONST_PRI);
    code.cells.push(10);
    code.store_pri(g_orig_in);
    code.cells.push(OP_CONST_PRI);
    code.cells.push(20);
    code.store_pri(g_orig_in + 4);
    code.cells.push(OP_CONST_PRI);
    code.cells.push(30);
    code.store_pri(g_orig_in + 8);
    code.call_native(
        "set_user_origin",
        &[Arg::Param(0), Arg::Const(g_orig_in as i32)],
    );
    code.call_native(
        "get_user_origin",
        &[Arg::Param(0), Arg::Const(g_orig_out as i32), Arg::Const(0)],
    );
    // Also exercise pev(id, pev_renderfx)
    code.call_native("pev", &[Arg::Param(0), Arg::Const(pev_const::PEV_RENDERFX)]);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt as i32),
            Arg::Const(g_id as i32),
            Arg::Const(g_key as i32),
            Arg::Const(g_god as i32),
            Arg::Const(g_noclip as i32),
            Arg::Const(g_foot as i32),
            Arg::Const(g_orig_out as i32),
            Arg::Const((g_orig_out + 4) as i32),
            Arg::Const((g_orig_out + 8) as i32),
            Arg::Const(g_fx as i32),
        ],
    );
    // Also verify canonical EV_ENT_* indices (EV_ENT_OWNER=4, EV_ENT_AIMENT=3, EV_ENT_GROUNDENTITY=5)
    // and monotonic register_think handle allocation after unregister_think.
    code.call_native(
        "entity_set_edict",
        &[
            Arg::Param(0),
            Arg::Const(ev_const::EV_ENT_OWNER),
            Arg::Param(0),
        ],
    );
    code.call_native(
        "entity_get_edict",
        &[Arg::Param(0), Arg::Const(ev_const::EV_ENT_OWNER)],
    );
    code.store_pri(g_ev_own);
    code.call_native(
        "entity_get_edict",
        &[Arg::Param(0), Arg::Const(ev_const::EV_ENT_AIMENT)],
    );
    code.store_pri(g_ev_aim);
    code.call_native(
        "entity_get_edict",
        &[Arg::Param(0), Arg::Const(ev_const::EV_ENT_GROUNDENTITY)],
    );
    code.store_pri(g_ev_gnd);
    let wpn_ak = encode_weapon_ent(0, 28);
    code.call_native(
        "entity_get_edict",
        &[Arg::Const(wpn_ak), Arg::Const(ev_const::EV_ENT_OWNER)],
    );
    code.store_pri(g_wpn_own);
    code.call_native(
        "entity_get_edict",
        &[Arg::Const(wpn_ak), Arg::Const(ev_const::EV_ENT_AIMENT)],
    );
    code.store_pri(g_wpn_aim);
    code.call_native(
        "register_think",
        &[
            Arg::Const(s_info_target as i32),
            Arg::Const(s_cb_menu as i32),
        ],
    );
    code.store_pri(g_thk1);
    code.call_native(
        "register_think",
        &[
            Arg::Const(s_info_target as i32),
            Arg::Const(s_cb_menu as i32),
        ],
    );
    code.store_pri(g_thk2);
    code.call_native("unregister_think", &[Arg::Mem(g_thk1)]);
    code.call_native(
        "register_think",
        &[
            Arg::Const(s_info_target as i32),
            Arg::Const(s_cb_menu as i32),
        ],
    );
    code.store_pri(g_thk3);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_ev as i32),
            Arg::Const(g_ev_own as i32),
            Arg::Const(g_ev_aim as i32),
            Arg::Const(g_ev_gnd as i32),
            Arg::Const(g_wpn_own as i32),
            Arg::Const(g_wpn_aim as i32),
            Arg::Const(g_thk1 as i32),
            Arg::Const(g_thk2 as i32),
            Arg::Const(g_thk3 as i32),
        ],
    );
    code.ret_const(PLUGIN_CONTINUE);

    let mut h = StubHarness::new(code.build(&data));
    h.run(|game, eng| {
        let slot = eng.create_fake_client("MenuTester").expect("bot");
        game.client_put_in_server(eng, slot);
        game.client_command(eng, slot, &["open_classic".into()]);
        game.client_command(eng, slot, &["menuselect".into(), "1".into()]);
    });

    let prints = h.prints();
    assert!(
        prints
            .iter()
            .any(|p| p == "CLASSIC:id=1:key=0:god=1:noclip=1:foot=1:orig=10,20,30:fx=19"),
        "expected classic menu + fun/engine natives output, prints={prints:?}"
    );
    assert!(
        prints
            .iter()
            .any(|p| p == "EV_EDICT:own=1:aim=0:gnd=0:wpn_own=1:wpn_aim=0:thk=1,2,3"),
        "expected canonical EV_ENT_OWNER(4) and monotonic register_think handles (1,2,3), prints={prints:?}"
    );
}
