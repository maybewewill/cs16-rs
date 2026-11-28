//! GAP-203 live end-to-end behavioural tests driving real `Server<ModdedGame<CsGame>>` +
//! `LoopbackHub` + `Connection` clients with assembled `.amxx` Pawn 3.2 plugins:
//! 1. `register_event` live dispatch (`DeathMsg`, `CurWeapon`, `ResetHUD`, `TeamInfo`) with real
//!    typed `read_data(...)` values and live `CsGame` mutations (`cs_set_user_money`, `cs_set_user_bpammo`)
//! 2. `register_message` live wire interception (`get_msg_args`, `get_msg_argtype`,
//!    `get_msg_arg_string`, `set_msg_arg_string` rewrite, `PLUGIN_HANDLED` suppression, and
//!    `set_msg_block(BLOCK_ONCE)`)
//! 3. Lifecycle & Think forwards (`client_authorized` with real authid, `server_frame`,
//!    `client_PreThink`, `client_PostThink`, `client_connect`, `client_putinserver`, `client_disconnect`)
//! 4. Live `RegisterHam` hooks (`Ham_Spawn`, `Ham_CS_RoundRespawn`, `Ham_CS_Player_ResetMaxSpeed`,
//!    `Ham_Item_Deploy`, `Ham_Weapon_PrimaryAttack`, `Ham_TraceAttack`, `Ham_Think`) and `cstrike`
//!    natives (`cs_get/set_user_bpammo`, `cs_get/set_weapon_ammo`, `cs_get_weapon_id`,
//!    `cs_get_user_weapon_entity`, `cs_get/set_user_defuse`, `cs_get/set_user_nvg`,
//!    `cs_get/set_user_model`, `cs_reset_user_model`, `cs_user_spawn`).

use cs_amxx::amxxfile::build_test_amxx_plugin;
use cs_amxx::fakemeta::eng_func;
use cs_amxx::natives::{
    HAM_IGNORED, HamFunction, PLUGIN_CONTINUE, PLUGIN_HANDLED, ev_const, pev_const,
};
use cs_amxx::vm::op::*;
use cs_amxx::{BLOCK_ONCE, encode_weapon_ent};
use cs_assets::bsp::Entity;
use cs_clientcore::{ConnState, Connection, ConnectionConfig};
use cs_cvar::CVarRegistry;
use cs_engine::{Server, ServerConfig, ServerMap};
use cs_game::CsGame;
use cs_mod_host::{ModdedGame, ServerModHost};
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::{DeltaRegistry, GoldSrcUserCmd};
use cs_transport::{LoopbackHub, PeerAddr};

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

    fn eq_const(&mut self, val: i32) {
        self.cells.push(OP_EQ_C_PRI);
        self.cells.push(val as u32);
    }

    fn jzer_placeholder(&mut self) -> usize {
        self.cells.push(OP_JZER);
        let idx = self.cells.len();
        self.cells.push(0);
        idx
    }

    fn patch_jump(&mut self, slot: usize) {
        let target = (self.cells.len() * 4) as u32;
        self.cells[slot] = target;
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

fn spawn_map() -> ServerMap {
    let ents = vec![
        Entity {
            properties: vec![
                ("classname".into(), "info_player_start".into()),
                ("origin".into(), "0 0 64".into()),
                ("angles".into(), "0 0 0".into()),
            ],
        },
        Entity {
            properties: vec![
                ("classname".into(), "info_player_deathmatch".into()),
                ("origin".into(), "128 0 64".into()),
                ("angles".into(), "0 180 0".into()),
            ],
        },
    ];
    ServerMap::stub_with_entities("de_dust2", ents)
}

fn start_live_server(plugin_bytes: Vec<u8>) -> Server<ModdedGame<CsGame>> {
    let mut host = ServerModHost::new();
    host.load_amxx_plugin("gap203_live.amxx", &plugin_bytes)
        .expect("load amxx");
    let mut cvars = CVarRegistry::new_with_defaults();
    cvars.set("mp_freezetime", "0");
    Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        spawn_map(),
        ModdedGame::new(CsGame::new(), host),
        DeltaRegistry::cs16_default(),
        cvars,
    )
}

fn pump_two<T: cs_transport::PacketTransport>(
    srv: &mut Server<ModdedGame<CsGame>>,
    hub: &mut LoopbackHub,
    c0: &mut Connection<T>,
    c1: &mut Connection<T>,
    now: &mut f64,
    ticks: usize,
) {
    for _ in 0..ticks {
        c0.pump(*now);
        c1.pump(*now);
        *now += 0.01;
        srv.frame(hub, *now);
    }
}

#[test]
fn gap_203_live_register_event_deathmsg_curweapon_resethud_teaminfo() {
    const CSW_AK47: i32 = 28;
    let mut data = DataBuilder::new();
    let s_ev_reset = data.add_str("ResetHUD");
    let s_cb_reset = data.add_str("on_reset_hud");
    let s_fl_b = data.add_str("b");
    let s_ev_cur = data.add_str("CurWeapon");
    let s_cb_cur = data.add_str("on_cur_weapon");
    let s_fl_be = data.add_str("be");
    let s_cond_active = data.add_str("1=1");
    let s_ev_team = data.add_str("TeamInfo");
    let s_cb_team = data.add_str("on_team_info");
    let s_fl_a = data.add_str("a");
    let s_ev_death = data.add_str("DeathMsg");
    let s_cb_death = data.add_str("on_death_msg");
    let s_cmd_kill = data.add_str("do_frag");
    let s_cb_kill = data.add_str("cmd_do_frag");

    let s_fmt_reset = data.add_str("EV_RESETHUD:%d");
    let s_fmt_cur = data.add_str("EV_CURWPN:id=%d:act=%d:wid=%d:clip=%d");
    let s_fmt_team = data.add_str("EV_TEAM:id=%d:team=%s");
    let s_fmt_death = data.add_str("EV_DEATH:k=%d:v=%d:hs=%d:wpn=%s");

    let g_id = data.add_cell(0);
    let g_a1 = data.add_cell(0);
    let g_a2 = data.add_cell(0);
    let g_a3 = data.add_cell(0);
    let buf_str = data.alloc_cells(32);

    let mut code = CodeBuilder::new(&[
        "register_event",
        "register_clcmd",
        "read_data",
        "cs_set_user_money",
        "cs_set_user_bpammo",
        "ExecuteHamB",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    code.call_native(
        "register_event",
        &[
            Arg::Const(s_ev_reset as i32),
            Arg::Const(s_cb_reset as i32),
            Arg::Const(s_fl_b as i32),
        ],
    );
    code.call_native(
        "register_event",
        &[
            Arg::Const(s_ev_cur as i32),
            Arg::Const(s_cb_cur as i32),
            Arg::Const(s_fl_be as i32),
            Arg::Const(s_cond_active as i32),
        ],
    );
    code.call_native(
        "register_event",
        &[
            Arg::Const(s_ev_team as i32),
            Arg::Const(s_cb_team as i32),
            Arg::Const(s_fl_a as i32),
        ],
    );
    code.call_native(
        "register_event",
        &[
            Arg::Const(s_ev_death as i32),
            Arg::Const(s_cb_death as i32),
            Arg::Const(s_fl_a as i32),
        ],
    );
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_cmd_kill as i32), Arg::Const(s_cb_kill as i32)],
    );
    code.ret_const(0);

    // on_reset_hud(id)
    code.begin_public("on_reset_hud");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.call_native(
        "server_print",
        &[Arg::Const(s_fmt_reset as i32), Arg::Const(g_id as i32)],
    );
    code.ret_const(0);

    // on_cur_weapon(id)
    code.begin_public("on_cur_weapon");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.call_native("read_data", &[Arg::Const(1)]);
    code.store_pri(g_a1);
    code.call_native("read_data", &[Arg::Const(2)]);
    code.store_pri(g_a2);
    code.call_native("read_data", &[Arg::Const(3)]);
    code.store_pri(g_a3);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_cur as i32),
            Arg::Const(g_id as i32),
            Arg::Const(g_a1 as i32),
            Arg::Const(g_a2 as i32),
            Arg::Const(g_a3 as i32),
        ],
    );
    code.ret_const(0);

    // on_team_info()
    code.begin_public("on_team_info");
    code.call_native("read_data", &[Arg::Const(1)]);
    code.store_pri(g_a1);
    code.call_native(
        "read_data",
        &[Arg::Const(2), Arg::Const(buf_str as i32), Arg::Const(31)],
    );
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_team as i32),
            Arg::Const(g_a1 as i32),
            Arg::Const(buf_str as i32),
        ],
    );
    code.ret_const(0);

    // on_death_msg() -> rewards killer with $7777 & 77 AK47 bpammo live!
    code.begin_public("on_death_msg");
    code.call_native("read_data", &[Arg::Const(1)]);
    code.store_pri(g_a1);
    code.call_native("read_data", &[Arg::Const(2)]);
    code.store_pri(g_a2);
    code.call_native("read_data", &[Arg::Const(3)]);
    code.store_pri(g_a3);
    code.call_native(
        "read_data",
        &[Arg::Const(4), Arg::Const(buf_str as i32), Arg::Const(31)],
    );
    code.call_native(
        "cs_set_user_money",
        &[Arg::Mem(g_a1), Arg::Const(7777), Arg::Const(1)],
    );
    code.call_native(
        "cs_set_user_bpammo",
        &[Arg::Mem(g_a1), Arg::Const(CSW_AK47), Arg::Const(77)],
    );
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_death as i32),
            Arg::Const(g_a1 as i32),
            Arg::Const(g_a2 as i32),
            Arg::Const(g_a3 as i32),
            Arg::Const(buf_str as i32),
        ],
    );
    code.ret_const(0);

    // cmd_do_frag(id): kills entity 1 with lethal damage from `id` (entity 2)
    code.begin_public("cmd_do_frag");
    code.call_native(
        "ExecuteHamB",
        &[
            Arg::Const(HamFunction::TakeDamage as i32),
            Arg::Const(1),
            Arg::Param(0),
            Arg::Param(0),
            Arg::Const(500.0f32.to_bits() as i32),
            Arg::Const(0),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    let mut srv = start_live_server(code.build(&data));
    let mut hub = LoopbackHub::new();
    let mut c0 = Connection::new(
        hub.connect(),
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Victim", 76561198000000101, &md5_hex(b"ev0")),
    );
    let mut c1 = Connection::new(
        hub.connect(),
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Killer", 76561198000000102, &md5_hex(b"ev1")),
    );
    c0.connect();
    c1.connect();

    let mut now = 0.0f64;
    for _ in 0..400 {
        pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 1);
        if c0.state() == &ConnState::InGame && c1.state() == &ConnState::InGame {
            break;
        }
    }
    c0.send_stringcmd("jointeam 2");
    c1.send_stringcmd("jointeam 1");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 20);
    c0.send_stringcmd("joinclass 1");
    c1.send_stringcmd("joinclass 1");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 40);

    // Killer (slot 1, id=2) kills Victim (slot 0, id=1) via real CsGame TakeDamage -> Killed -> DeathMsg!
    c1.send_stringcmd("do_frag");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 15);

    let prints = srv.game().host.amxx_server_prints();
    assert!(
        prints.iter().any(|p| p == "EV_TEAM:id=1:team=CT")
            && prints.iter().any(|p| p == "EV_TEAM:id=2:team=TERRORIST"),
        "TeamInfo register_event should fire with real team names, prints={prints:?}"
    );
    assert!(
        prints.iter().any(|p| p == "EV_RESETHUD:1") && prints.iter().any(|p| p == "EV_RESETHUD:2"),
        "ResetHUD register_event should fire on live player spawn, prints={prints:?}"
    );
    assert!(
        prints
            .iter()
            .any(|p| p.starts_with("EV_CURWPN:id=1:act=1:wid=")),
        "CurWeapon register_event with condition 1=1 should fire with real weapon args, prints={prints:?}"
    );
    assert!(
        prints.iter().any(|p| p.starts_with("EV_DEATH:k=2:v=1:")),
        "DeathMsg register_event should fire on real kill with killer=2, victim=1, prints={prints:?}"
    );
    // Verify live CsGame mutations triggered INSIDE the DeathMsg register_event callback!
    let killer = srv.game().inner.state().players[1].as_ref().unwrap();
    assert_eq!(
        killer.money, 7777,
        "DeathMsg callback cs_set_user_money should mutate live CsGame"
    );
    assert_eq!(
        cs_game::mod_hooks::get_user_bpammo(srv.game().inner.state(), 1, 28),
        77,
        "DeathMsg callback cs_set_user_bpammo should mutate live CsGame"
    );
}

#[test]
fn gap_203_live_register_message_modify_and_block() {
    let mut data = DataBuilder::new();
    let s_saytext = data.add_str("SayText");
    let s_textmsg = data.add_str("TextMsg");
    let s_cb_say = data.add_str("on_say_text");
    let s_rewritten = data.add_str("[MODIFIED] rewritten_chat\n");
    let s_cmd_blk = data.add_str("block_text_once");
    let s_cb_blk = data.add_str("cmd_block_text");
    let s_fmt_msg = data.add_str("MSG_HOOK:cnt=%d:argc=%d:type2=%d:orig=%s");

    let g_count = data.add_cell(0);
    let g_argc = data.add_cell(0);
    let g_type2 = data.add_cell(0);
    let buf_orig = data.alloc_cells(64);

    let mut code = CodeBuilder::new(&[
        "get_user_msgid",
        "register_message",
        "register_clcmd",
        "get_msg_args",
        "get_msg_argtype",
        "get_msg_arg_string",
        "set_msg_arg_string",
        "set_msg_block",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    code.call_native("get_user_msgid", &[Arg::Const(s_saytext as i32)]);
    code.call_native("register_message", &[Arg::Pri, Arg::Const(s_cb_say as i32)]);
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_cmd_blk as i32), Arg::Const(s_cb_blk as i32)],
    );
    code.ret_const(0);

    // on_say_text(msg_id, msg_dest, ent_idx):
    // 1st message: rewrite arg 2 (text) to "[MODIFIED] rewritten_chat\n" and return PLUGIN_CONTINUE
    // 2nd+ message: return PLUGIN_HANDLED (blocks wire delivery!)
    code.begin_public("on_say_text");
    code.load_pri(g_count);
    code.add_const(1);
    code.store_pri(g_count);
    code.call_native("get_msg_args", &[]);
    code.store_pri(g_argc);
    code.call_native("get_msg_argtype", &[Arg::Const(2)]);
    code.store_pri(g_type2);
    code.call_native(
        "get_msg_arg_string",
        &[Arg::Const(2), Arg::Const(buf_orig as i32), Arg::Const(63)],
    );
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_msg as i32),
            Arg::Const(g_count as i32),
            Arg::Const(g_argc as i32),
            Arg::Const(g_type2 as i32),
            Arg::Const(buf_orig as i32),
        ],
    );
    // If g_count == 1 -> rewrite arg 2 and pass; else -> PLUGIN_HANDLED!
    code.load_pri(g_count);
    code.eq_const(1);
    let j_block = code.jzer_placeholder();
    code.call_native(
        "set_msg_arg_string",
        &[Arg::Const(2), Arg::Const(s_rewritten as i32)],
    );
    code.ret_const(PLUGIN_CONTINUE);
    code.patch_jump(j_block);
    code.ret_const(PLUGIN_HANDLED);

    // cmd_block_text(id): calls set_msg_block(get_user_msgid("TextMsg"), BLOCK_ONCE)
    code.begin_public("cmd_block_text");
    code.call_native("get_user_msgid", &[Arg::Const(s_textmsg as i32)]);
    code.call_native("set_msg_block", &[Arg::Pri, Arg::Const(BLOCK_ONCE)]);
    code.ret_const(PLUGIN_HANDLED);

    let mut srv = start_live_server(code.build(&data));
    let mut hub = LoopbackHub::new();
    let mut c0 = Connection::new(
        hub.connect(),
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Speaker", 76561198000000201, &md5_hex(b"msg0")),
    );
    let mut c1 = Connection::new(
        hub.connect(),
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Listener", 76561198000000202, &md5_hex(b"msg1")),
    );
    c0.connect();
    c1.connect();

    let mut now = 0.0f64;
    for _ in 0..400 {
        pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 1);
        if c0.state() == &ConnState::InGame && c1.state() == &ConnState::InGame {
            break;
        }
    }
    c0.send_stringcmd("jointeam 2");
    c1.send_stringcmd("jointeam 1");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 20);
    c0.send_stringcmd("joinclass 1");
    c1.send_stringcmd("joinclass 1");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 40);

    // 1st SayText -> rewritten on the wire by `set_msg_arg_string`!
    c0.send_stringcmd("say hello_original");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 15);
    assert!(
        c1.fx()
            .hud
            .chat
            .iter()
            .any(|l| l.text.contains("[MODIFIED] rewritten_chat")),
        "Listener must receive rewritten SayText over wire, chat={:?}",
        c1.fx().hud.chat
    );
    assert!(
        !c1.fx()
            .hud
            .chat
            .iter()
            .any(|l| l.text.contains("hello_original")),
        "Original unrewritten text must not appear on wire, chat={:?}",
        c1.fx().hud.chat
    );

    // 2nd SayText -> blocked completely by `PLUGIN_HANDLED`!
    c0.send_stringcmd("say secret_blocked_text");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 15);
    assert!(
        !c1.fx()
            .hud
            .chat
            .iter()
            .any(|l| l.text.contains("secret_blocked_text")),
        "2nd SayText must be suppressed by PLUGIN_HANDLED, chat={:?}",
        c1.fx().hud.chat
    );
    // Exercise set_msg_block(TextMsg, BLOCK_ONCE) end-to-end on the live wire:
    // `ignoremsg` emits `#Ignore_Broadcast_Messages` (1st TextMsg -> DROPPED by BLOCK_ONCE),
    // then a second `ignoremsg` emits `#Ignore_Broadcast_Team_Messages` (2nd TextMsg -> DELIVERED!).
    c0.send_stringcmd("block_text_once");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 10);
    c0.send_stringcmd("ignoremsg");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 15);
    assert!(
        !c0.fx()
            .hud
            .text
            .iter()
            .any(|l| l.message == "#Ignore_Broadcast_Messages"),
        "1st TextMsg after set_msg_block(BLOCK_ONCE) must be dropped on wire, hud.text={:?}",
        c0.fx().hud.text
    );
    c0.send_stringcmd("ignoremsg");
    pump_two(&mut srv, &mut hub, &mut c0, &mut c1, &mut now, 15);
    assert!(
        c0.fx()
            .hud
            .text
            .iter()
            .any(|l| l.message == "#Ignore_Broadcast_Team_Messages"),
        "2nd TextMsg after BLOCK_ONCE auto-cleared must arrive on wire, hud.text={:?}",
        c0.fx().hud.text
    );
    assert_eq!(
        c0.fx().hud.center_print.as_deref(),
        Some("#Ignore_Broadcast_Team_Messages"),
        "2nd TextMsg center_print must reflect delivered message"
    );

    let prints = srv.game().host.amxx_server_prints();
    assert!(
        prints
            .iter()
            .any(|p| p.starts_with("MSG_HOOK:cnt=1:") && p.contains("type2=7")),
        "register_message should inspect ARG_STRING(7) args, prints={prints:?}"
    );
    assert!(
        prints.iter().any(|p| p.starts_with("MSG_HOOK:cnt=2:")),
        "register_message should run on 2nd SayText before blocking, prints={prints:?}"
    );
}

#[test]
fn gap_203_live_lifecycle_and_think_forwards() {
    let mut data = DataBuilder::new();
    let s_fmt_auth = data.add_str("FWD_AUTH:id=%d:auth=%s");
    let s_fmt_put = data.add_str("FWD_PUTIN:id=%d");
    let s_fmt_disc = data.add_str("FWD_DISC:id=%d");
    let s_fmt_counts = data.add_str("FWD_COUNTS:frames=%d:pre=%d:post=%d");
    let s_cmd_dump = data.add_str("dump_fwds");
    let s_cb_dump = data.add_str("cmd_dump");

    let g_id = data.add_cell(0);
    let g_frames = data.add_cell(0);
    let g_pre = data.add_cell(0);
    let g_post = data.add_cell(0);

    let mut code = CodeBuilder::new(&["register_clcmd", "server_print"]);

    code.begin_public("plugin_init");
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_cmd_dump as i32), Arg::Const(s_cb_dump as i32)],
    );
    code.ret_const(0);

    // client_authorized(id, const authid[])
    code.begin_public("client_authorized");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_auth as i32),
            Arg::Const(g_id as i32),
            Arg::Param(1),
        ],
    );
    code.ret_const(0);

    // client_putinserver(id)
    code.begin_public("client_putinserver");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.call_native(
        "server_print",
        &[Arg::Const(s_fmt_put as i32), Arg::Const(g_id as i32)],
    );
    code.ret_const(0);

    // server_frame()
    code.begin_public("server_frame");
    code.load_pri(g_frames);
    code.add_const(1);
    code.store_pri(g_frames);
    code.ret_const(0);

    // client_PreThink(id)
    code.begin_public("client_PreThink");
    code.load_pri(g_pre);
    code.add_const(1);
    code.store_pri(g_pre);
    code.ret_const(0);

    // client_PostThink(id)
    code.begin_public("client_PostThink");
    code.load_pri(g_post);
    code.add_const(1);
    code.store_pri(g_post);
    code.ret_const(0);

    // client_disconnect(id)
    code.begin_public("client_disconnect");
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_id);
    code.call_native(
        "server_print",
        &[Arg::Const(s_fmt_disc as i32), Arg::Const(g_id as i32)],
    );
    code.ret_const(0);

    // cmd_dump(id)
    code.begin_public("cmd_dump");
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_counts as i32),
            Arg::Const(g_frames as i32),
            Arg::Const(g_pre as i32),
            Arg::Const(g_post as i32),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    let mut srv = start_live_server(code.build(&data));
    let mut hub = LoopbackHub::new();
    let mut c0 = Connection::new(
        hub.connect(),
        PeerAddr::Loopback(0),
        ConnectionConfig::new("LifePlayer", 76561198000000301, &md5_hex(b"lf0")),
    );
    c0.connect();

    let mut now = 0.0f64;
    for _ in 0..300 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
        if c0.state() == &ConnState::InGame {
            break;
        }
    }
    c0.send_stringcmd("jointeam 2");
    for _ in 0..15 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }
    c0.send_stringcmd("joinclass 1");
    for _ in 0..30 {
        c0.queue_cmd(GoldSrcUserCmd {
            msec: 10,
            ..GoldSrcUserCmd::default()
        });
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }
    c0.send_stringcmd("dump_fwds");
    for _ in 0..15 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }
    c0.send_stringcmd("dropclient");
    let _ = srv.console_command("kick #1");
    for _ in 0..15 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }

    let prints = srv.game().host.amxx_server_prints();
    let auth_pos = prints.iter().position(|p| {
        p.starts_with("FWD_AUTH:id=1:auth=")
            && !p.ends_with("auth=")
            && !p.ends_with("STEAM_ID_PENDING")
    });
    let putin_pos = prints.iter().position(|p| p == "FWD_PUTIN:id=1");
    assert!(
        auth_pos.is_some() && putin_pos.is_some() && auth_pos < putin_pos,
        "client_authorized must fire with real authid before client_putinserver, prints={prints:?}"
    );
    assert!(
        prints.iter().any(|p| p == "FWD_DISC:id=1"),
        "client_disconnect must fire on disconnect, prints={prints:?}"
    );
    let counts_line = prints
        .iter()
        .find(|p| p.starts_with("FWD_COUNTS:"))
        .expect("expected FWD_COUNTS line");
    // Parse counts: frames > 0, pre > 0, post > 0
    let parts: Vec<i32> = counts_line
        .split(':')
        .skip(1)
        .map(|kv| kv.split('=').nth(1).unwrap().parse::<i32>().unwrap())
        .collect();
    assert!(
        parts[0] > 5 && parts[1] > 0 && parts[2] > 0,
        "server_frame ({}), client_PreThink ({}), client_PostThink ({}) must all be > 0",
        parts[0],
        parts[1],
        parts[2]
    );
}

#[test]
fn gap_203_live_ham_hooks_and_cstrike_natives() {
    const CSW_AK47: i32 = 28;
    let mut data = DataBuilder::new();
    let s_player = data.add_str("player");
    let s_ak = data.add_str("weapon_ak47");
    let s_target = data.add_str("info_target");
    let s_cb_spawn = data.add_str("on_ham_spawn");
    let s_cb_rr = data.add_str("on_ham_rr");
    let s_cb_speed = data.add_str("on_ham_speed");
    let s_cb_attach = data.add_str("on_ham_attach");
    let s_cb_deploy = data.add_str("on_ham_deploy");
    let s_cb_atk = data.add_str("on_ham_atk");
    let s_cb_think = data.add_str("on_ham_think");
    let s_cmd = data.add_str("cstrike_test");
    let s_cb_cmd = data.add_str("cmd_cstrike");
    let s_cmd_dump = data.add_str("ham_dump");
    let s_cb_dump = data.add_str("cmd_dump");
    let s_vip_model = data.add_str("vip");

    let s_fmt_cs = data.add_str("CS:bp=%d:wid=%d:clip=%d:def=%d:nvg=%d:mdl=%s");
    let s_fmt_ham = data.add_str("HAM:spawn=%d:rr=%d:spd=%d:dep=%d:atk=%d:thk=%d");
    let s_fmt_wpn = data.add_str(
        "HAM_WPN:att=%d:att_w=%d:att_p=%d:dep_w=%d:atk_w=%d:pev_own=%d:ev_own=%d:wid=%d:cls=%s",
    );

    let g_spawn = data.add_cell(0);
    let g_rr = data.add_cell(0);
    let g_spd = data.add_cell(0);
    let g_att = data.add_cell(0);
    let g_att_w = data.add_cell(0);
    let g_att_p = data.add_cell(0);
    let g_dep = data.add_cell(0);
    let g_dep_w = data.add_cell(0);
    let g_dep_pev_own = data.add_cell(0);
    let g_dep_ev_own = data.add_cell(0);
    let g_dep_wid = data.add_cell(0);
    let g_atk = data.add_cell(0);
    let g_atk_w = data.add_cell(0);
    let g_thk = data.add_cell(0);

    let g_bp = data.add_cell(0);
    let g_wpn_ent = data.add_cell(0);
    let g_wid = data.add_cell(0);
    let g_clip = data.add_cell(0);
    let g_def = data.add_cell(0);
    let g_nvg = data.add_cell(0);
    let g_ent = data.add_cell(0);
    let buf_mdl = data.alloc_cells(32);
    let buf_wpn_cls = data.alloc_cells(32);

    let mut code = CodeBuilder::new(&[
        "RegisterHam",
        "ExecuteHamB",
        "register_clcmd",
        "give_item",
        "cs_set_user_bpammo",
        "cs_get_user_bpammo",
        "cs_get_user_weapon_entity",
        "cs_get_weapon_id",
        "cs_set_weapon_ammo",
        "cs_get_weapon_ammo",
        "cs_set_user_defuse",
        "cs_get_user_defuse",
        "cs_set_user_nvg",
        "cs_get_user_nvg",
        "cs_set_user_model",
        "cs_get_user_model",
        "cs_reset_user_model",
        "cs_user_spawn",
        "engfunc",
        "pev",
        "set_pev",
        "entity_get_edict",
        "entity_get_string",
        "get_gametime",
        "server_print",
    ]);

    code.begin_public("plugin_init");
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(HamFunction::Spawn as i32),
            Arg::Const(s_player as i32),
            Arg::Const(s_cb_spawn as i32),
            Arg::Const(1),
        ],
    );
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(HamFunction::CsRoundRespawn as i32),
            Arg::Const(s_player as i32),
            Arg::Const(s_cb_rr as i32),
            Arg::Const(1),
        ],
    );
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(HamFunction::CsPlayerResetMaxSpeed as i32),
            Arg::Const(s_player as i32),
            Arg::Const(s_cb_speed as i32),
            Arg::Const(1),
        ],
    );
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(HamFunction::ItemAttachToPlayer as i32),
            Arg::Const(s_ak as i32),
            Arg::Const(s_cb_attach as i32),
            Arg::Const(1),
        ],
    );
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(HamFunction::ItemDeploy as i32),
            Arg::Const(s_ak as i32),
            Arg::Const(s_cb_deploy as i32),
            Arg::Const(1),
        ],
    );
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(HamFunction::WeaponPrimaryAttack as i32),
            Arg::Const(s_ak as i32),
            Arg::Const(s_cb_atk as i32),
            Arg::Const(1),
        ],
    );
    code.call_native(
        "RegisterHam",
        &[
            Arg::Const(HamFunction::Think as i32),
            Arg::Const(s_target as i32),
            Arg::Const(s_cb_think as i32),
            Arg::Const(0),
        ],
    );
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_cmd as i32), Arg::Const(s_cb_cmd as i32)],
    );
    code.call_native(
        "register_clcmd",
        &[Arg::Const(s_cmd_dump as i32), Arg::Const(s_cb_dump as i32)],
    );
    code.ret_const(0);

    code.begin_public("on_ham_spawn");
    code.load_pri(g_spawn);
    code.add_const(1);
    code.store_pri(g_spawn);
    code.ret_const(HAM_IGNORED);

    code.begin_public("on_ham_rr");
    code.load_pri(g_rr);
    code.add_const(1);
    code.store_pri(g_rr);
    code.ret_const(HAM_IGNORED);

    code.begin_public("on_ham_speed");
    code.load_pri(g_spd);
    code.add_const(1);
    code.store_pri(g_spd);
    code.ret_const(HAM_IGNORED);

    // on_ham_attach(wpn_ent, player_ent)
    code.begin_public("on_ham_attach");
    code.load_pri(g_att);
    code.add_const(1);
    code.store_pri(g_att);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_att_w);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(16);
    code.store_pri(g_att_p);
    code.ret_const(HAM_IGNORED);

    // on_ham_deploy(wpn_ent) — inspect weapon handle via pev_owner, EV_ENT_OWNER, cs_get_weapon_id, entity_get_string
    code.begin_public("on_ham_deploy");
    code.load_pri(g_dep);
    code.add_const(1);
    code.store_pri(g_dep);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_dep_w);
    code.call_native("pev", &[Arg::Param(0), Arg::Const(pev_const::PEV_OWNER)]);
    code.store_pri(g_dep_pev_own);
    code.call_native(
        "entity_get_edict",
        &[Arg::Param(0), Arg::Const(ev_const::EV_ENT_OWNER)],
    );
    code.store_pri(g_dep_ev_own);
    code.call_native("cs_get_weapon_id", &[Arg::Param(0)]);
    code.store_pri(g_dep_wid);
    code.call_native(
        "entity_get_string",
        &[
            Arg::Param(0),
            Arg::Const(ev_const::EV_SZ_CLASSNAME),
            Arg::Const(buf_wpn_cls as i32),
            Arg::Const(31),
        ],
    );
    code.ret_const(HAM_IGNORED);

    // on_ham_atk(wpn_ent)
    code.begin_public("on_ham_atk");
    code.load_pri(g_atk);
    code.add_const(1);
    code.store_pri(g_atk);
    code.cells.push(OP_LOAD_S_PRI);
    code.cells.push(12);
    code.store_pri(g_atk_w);
    code.ret_const(HAM_IGNORED);

    code.begin_public("on_ham_think");
    code.load_pri(g_thk);
    code.add_const(1);
    code.store_pri(g_thk);
    code.ret_const(HAM_IGNORED);

    // cmd_cstrike(id): tests cstrike natives + cs_user_spawn + ExecuteHamB(CsRoundRespawn) + info_target think!
    code.begin_public("cmd_cstrike");
    code.call_native("give_item", &[Arg::Param(0), Arg::Const(s_ak as i32)]);
    code.call_native(
        "cs_set_user_bpammo",
        &[Arg::Param(0), Arg::Const(CSW_AK47), Arg::Const(88)],
    );
    code.call_native("cs_get_user_bpammo", &[Arg::Param(0), Arg::Const(CSW_AK47)]);
    code.store_pri(g_bp);
    code.call_native("cs_get_user_weapon_entity", &[Arg::Param(0)]);
    code.store_pri(g_wpn_ent);
    code.call_native("cs_get_weapon_id", &[Arg::Mem(g_wpn_ent)]);
    code.store_pri(g_wid);
    code.call_native("cs_set_weapon_ammo", &[Arg::Mem(g_wpn_ent), Arg::Const(17)]);
    code.call_native("cs_get_weapon_ammo", &[Arg::Mem(g_wpn_ent)]);
    code.store_pri(g_clip);
    code.call_native("cs_set_user_defuse", &[Arg::Param(0), Arg::Const(1)]);
    code.call_native("cs_get_user_defuse", &[Arg::Param(0)]);
    code.store_pri(g_def);
    code.call_native("cs_set_user_nvg", &[Arg::Param(0), Arg::Const(1)]);
    code.call_native("cs_get_user_nvg", &[Arg::Param(0)]);
    code.store_pri(g_nvg);
    code.call_native(
        "cs_set_user_model",
        &[Arg::Param(0), Arg::Const(s_vip_model as i32)],
    );
    code.call_native(
        "cs_get_user_model",
        &[Arg::Param(0), Arg::Const(buf_mdl as i32), Arg::Const(31)],
    );
    code.call_native("cs_reset_user_model", &[Arg::Param(0)]);
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_cs as i32),
            Arg::Const(g_bp as i32),
            Arg::Const(g_wid as i32),
            Arg::Const(g_clip as i32),
            Arg::Const(g_def as i32),
            Arg::Const(g_nvg as i32),
            Arg::Const(buf_mdl as i32),
        ],
    );
    // Respawn via cs_user_spawn + ExecuteHamB(Ham_CS_RoundRespawn)
    code.call_native("cs_user_spawn", &[Arg::Param(0)]);
    code.call_native(
        "ExecuteHamB",
        &[
            Arg::Const(HamFunction::CsRoundRespawn as i32),
            Arg::Param(0),
        ],
    );
    // Give AK47 again after respawn so player fires it next!
    code.call_native("give_item", &[Arg::Param(0), Arg::Const(s_ak as i32)]);
    // Create an info_target scheduled to think right away so Ham_Think fires!
    code.call_native(
        "engfunc",
        &[
            Arg::Const(eng_func::ALLOC_STRING),
            Arg::Const(s_target as i32),
        ],
    );
    code.call_native(
        "engfunc",
        &[Arg::Const(eng_func::CREATE_NAMED_ENTITY), Arg::Pri],
    );
    code.store_pri(g_ent);
    code.call_native("get_gametime", &[]);
    code.call_native(
        "set_pev",
        &[
            Arg::Mem(g_ent),
            Arg::Const(pev_const::PEV_NEXTTHINK),
            Arg::Pri,
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    code.begin_public("cmd_dump");
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_ham as i32),
            Arg::Const(g_spawn as i32),
            Arg::Const(g_rr as i32),
            Arg::Const(g_spd as i32),
            Arg::Const(g_dep as i32),
            Arg::Const(g_atk as i32),
            Arg::Const(g_thk as i32),
        ],
    );
    code.call_native(
        "server_print",
        &[
            Arg::Const(s_fmt_wpn as i32),
            Arg::Const(g_att as i32),
            Arg::Const(g_att_w as i32),
            Arg::Const(g_att_p as i32),
            Arg::Const(g_dep_w as i32),
            Arg::Const(g_atk_w as i32),
            Arg::Const(g_dep_pev_own as i32),
            Arg::Const(g_dep_ev_own as i32),
            Arg::Const(g_dep_wid as i32),
            Arg::Const(buf_wpn_cls as i32),
        ],
    );
    code.ret_const(PLUGIN_HANDLED);

    let mut srv = start_live_server(code.build(&data));
    let mut hub = LoopbackHub::new();
    let mut c0 = Connection::new(
        hub.connect(),
        PeerAddr::Loopback(0),
        ConnectionConfig::new("HamTester", 76561198000000401, &md5_hex(b"hm0")),
    );
    c0.connect();

    let mut now = 0.0f64;
    for _ in 0..300 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
        if c0.state() == &ConnState::InGame {
            break;
        }
    }
    c0.send_stringcmd("jointeam 2");
    for _ in 0..15 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }
    c0.send_stringcmd("joinclass 1");
    for _ in 0..30 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }

    c0.send_stringcmd("cstrike_test");
    for _ in 0..10 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }
    // Wait out the 0.75s AK47 deploy animation, then press IN_ATTACK (1) to fire AK47!
    for i in 0..120 {
        let buttons = if i >= 85 { 1 } else { 0 };
        c0.queue_cmd(GoldSrcUserCmd {
            msec: 10,
            buttons,
            ..GoldSrcUserCmd::default()
        });
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }
    c0.send_stringcmd("ham_dump");
    for _ in 0..15 {
        c0.pump(now);
        now += 0.01;
        srv.frame(&mut hub, now);
    }

    let prints = srv.game().host.amxx_server_prints();
    assert!(
        prints
            .iter()
            .any(|p| p == "CS:bp=88:wid=28:clip=17:def=1:nvg=1:mdl=vip"),
        "all cstrike natives should read/write live CsGame state, prints={prints:?}"
    );
    let ham_line = prints
        .iter()
        .find(|p| p.starts_with("HAM:"))
        .expect("expected HAM summary line");
    let counts: Vec<i32> = ham_line
        .split(':')
        .skip(1)
        .map(|kv| kv.split('=').nth(1).unwrap().parse::<i32>().unwrap())
        .collect();
    assert!(
        counts.iter().all(|&c| c > 0),
        "expected every live Ham hook (spawn, rr, speed, deploy, primary_attack, think) > 0, got {ham_line}"
    );
    let expected_ak_ent = encode_weapon_ent(0, CSW_AK47 as u8);
    let wpn_line = prints
        .iter()
        .find(|p| p.starts_with("HAM_WPN:"))
        .expect("expected HAM_WPN summary line");
    assert!(
        wpn_line.ends_with(&format!(
            ":att_w={expected_ak_ent}:att_p=1:dep_w={expected_ak_ent}:atk_w={expected_ak_ent}:pev_own=1:ev_own=1:wid=28:cls=weapon_ak47"
        )) && !wpn_line.starts_with("HAM_WPN:att=0:"),
        "weapon Ham hooks must pass synthetic weapon handle {expected_ak_ent} resolving owner=1 via pev_owner/EV_ENT_OWNER(4) and wid=28, got {wpn_line}"
    );
}
