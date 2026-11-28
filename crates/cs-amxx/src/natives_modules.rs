//! Classic AMX Mod X module natives (`amxmodx`, `messages`, `cstrike`, `fun`, `engine`,
//! `fakemeta` helpers) extending [`AmxxNativeDispatch`].
//!
//! Clean-room GPL-3.0-or-later implementation referencing AMX Mod X `amxmodx.inc`, `amxmisc.inc`,
//! `messages.inc`, `cstrike.inc`, `fun.inc`, `engine.inc`, and `fakemeta.inc` (read 2026-11-28).

use cs_engine::consts::{FL_GODMODE, MOVETYPE_NOCLIP, MOVETYPE_WALK};
use cs_engine::{MoveFilter, MsgDest};
use cs_proto48::usermsg::CsUserMsg;
use glam::Vec3;

use crate::fakemeta::{
    dll_func, execute_dll_func, find_entity_by_field, find_entity_in_sphere, store_ent_trace,
};
use crate::messages::{
    ARG_ANGLE, ARG_BYTE, ARG_CHAR, ARG_COORD, ARG_ENTITY, ARG_LONG, ARG_SHORT, ARG_STRING,
    AmxxMsgArg, BLOCK_NOT, MessageBuilder,
};
use crate::natives::{
    AmxxNativeDispatch, CMD_CID_BASE, CS_ARMOR_KEVLAR, CS_ARMOR_NONE, ClassicMenuCmd,
    ClassicMenuId, EngineThinkHook, EngineTouchHook, HudMessageStyle, ev_const, format_amxx_float,
    parse_cvar_f32, read_amx_vec3, write_amx_vec3,
};
use crate::vm::{AmxError, PawnVm};

/// Base entity index used for synthetic player-held weapon entity handles (`cs_get_user_weapon_entity`
/// and `cs_find_ent_by_owner`) since `cs-game` stores held weapons inside `Player::items`.
pub const WEAPON_ENT_BASE: i32 = 10_000;

/// Encodes `(slot, weapon_id)` into a synthetic weapon entity index (`>= WEAPON_ENT_BASE`).
pub fn encode_weapon_ent(slot: u8, weapon_id: u8) -> i32 {
    WEAPON_ENT_BASE + i32::from(slot) * 32 + i32::from(weapon_id & 0x1F)
}

/// Decodes a synthetic weapon entity index into `(slot, weapon_id)`.
pub fn decode_weapon_ent(ent_idx: i32) -> Option<(u8, u8)> {
    if !(WEAPON_ENT_BASE..WEAPON_ENT_BASE + 32 * 32).contains(&ent_idx) {
        return None;
    }
    let rel = ent_idx - WEAPON_ENT_BASE;
    let slot = (rel / 32) as u8;
    let wid = (rel % 32) as u8;
    if wid == 0 { None } else { Some((slot, wid)) }
}

/// Maps a CS 1.6 `CSW_*` weapon ID (`1..=30`) to its `weapon_*` classname.
pub fn csw_to_weapon_name(csw: i32) -> Option<&'static str> {
    match csw {
        1 => Some("weapon_p228"),
        3 => Some("weapon_scout"),
        4 => Some("weapon_hegrenade"),
        5 => Some("weapon_xm1014"),
        6 => Some("weapon_c4"),
        7 => Some("weapon_mac10"),
        8 => Some("weapon_aug"),
        9 => Some("weapon_smokegrenade"),
        10 => Some("weapon_elite"),
        11 => Some("weapon_fiveseven"),
        12 => Some("weapon_ump45"),
        13 => Some("weapon_sg550"),
        14 => Some("weapon_galil"),
        15 => Some("weapon_famas"),
        16 => Some("weapon_usp"),
        17 => Some("weapon_glock18"),
        18 => Some("weapon_awp"),
        19 => Some("weapon_mp5navy"),
        20 => Some("weapon_m249"),
        21 => Some("weapon_m3"),
        22 => Some("weapon_m4a1"),
        23 => Some("weapon_tmp"),
        24 => Some("weapon_g3sg1"),
        25 => Some("weapon_flashbang"),
        26 => Some("weapon_deagle"),
        27 => Some("weapon_sg552"),
        28 => Some("weapon_ak47"),
        29 => Some("weapon_knife"),
        30 => Some("weapon_p90"),
        _ => None,
    }
}

/// Maps a `weapon_*` classname (or short weapon name like `"ak47"`) to its CS 1.6 `CSW_*` ID.
pub fn weapon_name_to_csw(name: &str) -> i32 {
    let trimmed = name.trim().strip_prefix("weapon_").unwrap_or(name.trim());
    match trimmed.to_ascii_lowercase().as_str() {
        "p228" => 1,
        "scout" => 3,
        "hegrenade" => 4,
        "xm1014" => 5,
        "c4" => 6,
        "mac10" => 7,
        "aug" => 8,
        "smokegrenade" => 9,
        "elite" => 10,
        "fiveseven" => 11,
        "ump45" => 12,
        "sg550" => 13,
        "galil" => 14,
        "famas" => 15,
        "usp" => 16,
        "glock18" => 17,
        "awp" => 18,
        "mp5navy" => 19,
        "m249" => 20,
        "m3" => 21,
        "m4a1" => 22,
        "tmp" => 23,
        "g3sg1" => 24,
        "flashbang" => 25,
        "deagle" => 26,
        "sg552" => 27,
        "ak47" => 28,
        "knife" => 29,
        "p90" => 30,
        _ => 0,
    }
}

/// Parses an AMXX admin flag string (`"abcdefghijklmnopqrstuz"`) into a bitmask.
pub fn parse_amxx_flags(s: &str) -> i32 {
    let mut mask = 0u32;
    for b in s.bytes() {
        let lower = b.to_ascii_lowercase();
        if lower.is_ascii_lowercase() {
            let bit = u32::from(lower - b'a');
            if bit < 32 {
                mask |= 1u32 << bit;
            }
        }
    }
    mask as i32
}

/// Formats an AMXX admin flag bitmask back into flag characters (`"abc..."`).
pub fn format_amxx_flags(flags: i32) -> String {
    let bits = flags as u32;
    let mut out = String::new();
    for i in 0..26u32 {
        if (bits & (1u32 << i)) != 0 {
            out.push((b'a' + i as u8) as char);
        }
    }
    out
}

/// Classic `amxconst.inc` admin flag constants.
pub const ADMIN_ALL: i32 = 0;
pub const ADMIN_USER: i32 = 1 << 25;
pub const ADMIN_ADMIN: i32 = 1 << 24;

impl AmxxNativeDispatch<'_, '_> {
    /// Resolves a weapon entity index (`player 1..=max_clients`, synthetic `WEAPON_ENT_BASE+...`,
    /// or a world `weapon_*` edict with `owner`) into `(player_slot, weapon_id_or_0)`.
    pub(crate) fn resolve_weapon_target(&self, ent_idx: i32) -> Option<(u8, u8)> {
        if let Some((slot, wid)) = decode_weapon_ent(ent_idx) {
            if usize::from(slot) < usize::from(self.eng.max_clients()) {
                return Some((slot, wid));
            }
            return None;
        }
        if let Some(slot) = self.valid_slot(ent_idx) {
            return Some((slot, 0));
        }
        if let Some(eid) = self.resolve_edict(ent_idx)
            && let Some(vars) = self.eng.ent(eid)
        {
            let wid = weapon_name_to_csw(&vars.classname) as u8;
            if let Some(owner) = vars.owner
                && let Some(slot) = self.valid_slot(i32::from(owner.index))
            {
                return Some((slot, wid));
            }
        }
        None
    }

    /// Attempts to dispatch a GAP-203 extended native (`amxmodx`, `messages`, `cstrike`, `fun`,
    /// `engine`, `fakemeta`, `cellarray`, `celltrie`). Returns `None` if unhandled.
    pub(crate) fn try_call_extended_native(
        &mut self,
        vm: &mut PawnVm,
        native_name: &str,
        params_addr: i32,
    ) -> Option<Result<i32, AmxError>> {
        if let Some(res) = self
            .state
            .containers
            .try_call_native(vm, native_name, params_addr)
        {
            return Some(res);
        }

        match native_name {
            // --- Admin flags & command access (`amxmodx.inc` / `amxmisc.inc`) ---
            "set_user_flags" => Some(self.native_set_user_flags(vm, params_addr)),
            "remove_user_flags" => Some(self.native_remove_user_flags(vm, params_addr)),
            "read_flags" => Some((|| {
                let s = vm.param_string(params_addr, 1)?;
                Ok(parse_amxx_flags(&s))
            })()),
            "get_flags" => Some((|| {
                let flags = vm.param(params_addr, 1)?;
                let out_addr = vm.param(params_addr, 2)?;
                let max_len = vm.param(params_addr, 3)?.max(0) as usize;
                let s = format_amxx_flags(flags);
                let written = vm.set_amx_string(out_addr, &s, max_len)?;
                Ok(written as i32)
            })()),
            "is_dedicated_server" => Some(Ok(1)),
            "get_concmd" => Some(self.native_get_concmd(vm, params_addr)),
            "get_concmdsnum" => Some(self.native_get_concmdsnum(vm, params_addr)),
            "cmd_access" => Some(self.native_cmd_access(vm, params_addr)),
            "read_argv_int" => Some((|| {
                let idx = vm.param(params_addr, 1)?;
                let arg = usize::try_from(idx)
                    .ok()
                    .and_then(|i| self.state.current_argv.get(i))
                    .map_or("", String::as_str);
                Ok(crate::natives::parse_cvar_i32(arg))
            })()),
            "read_argv_float" => Some((|| {
                let idx = vm.param(params_addr, 1)?;
                let arg = usize::try_from(idx)
                    .ok()
                    .and_then(|i| self.state.current_argv.get(i))
                    .map_or("", String::as_str);
                Ok(parse_cvar_f32(arg).to_bits() as i32)
            })()),

            // --- Event & Message inspection / mutation / sending (`amxmodx.inc` / `messages.inc`) ---
            "read_data" => Some(self.native_read_data(vm, params_addr)),
            "read_datanum" => Some(Ok(self
                .state
                .active_event
                .as_ref()
                .map_or(0, |e| e.args.len() as i32))),
            "read_datatype" => Some(Ok(self.state.active_event.as_ref().map_or(0, |e| e.msg_id))),
            "get_msg_args" => Some(Ok(self
                .state
                .active_message
                .as_ref()
                .map_or(0, |m| m.args.len() as i32))),
            "get_msg_argtype" => Some((|| {
                let argn = vm.param(params_addr, 1)?;
                let Ok(idx) = usize::try_from(argn - 1) else {
                    return Ok(0);
                };
                Ok(self
                    .state
                    .active_message
                    .as_ref()
                    .and_then(|m| m.args.get(idx))
                    .map_or(0, AmxxMsgArg::arg_type))
            })()),
            "get_msg_arg_int" => Some((|| {
                let argn = vm.param(params_addr, 1)?;
                let Ok(idx) = usize::try_from(argn - 1) else {
                    return Ok(0);
                };
                Ok(self
                    .state
                    .active_message
                    .as_ref()
                    .and_then(|m| m.args.get(idx))
                    .map_or(0, AmxxMsgArg::as_int))
            })()),
            "get_msg_arg_float" => Some((|| {
                let argn = vm.param(params_addr, 1)?;
                let Ok(idx) = usize::try_from(argn - 1) else {
                    return Ok(0);
                };
                let f = self
                    .state
                    .active_message
                    .as_ref()
                    .and_then(|m| m.args.get(idx))
                    .map_or(0.0, AmxxMsgArg::as_float);
                Ok(f.to_bits() as i32)
            })()),
            "get_msg_arg_string" => Some((|| {
                let argn = vm.param(params_addr, 1)?;
                let out_addr = vm.param(params_addr, 2)?;
                let max_len = vm.param(params_addr, 3)?.max(0) as usize;
                let Ok(idx) = usize::try_from(argn - 1) else {
                    return Ok(0);
                };
                let s = self
                    .state
                    .active_message
                    .as_ref()
                    .and_then(|m| m.args.get(idx))
                    .map_or_else(String::new, AmxxMsgArg::as_str);
                let written = vm.set_amx_string(out_addr, &s, max_len)?;
                Ok(written as i32)
            })()),
            "set_msg_arg_int" => Some((|| {
                let argn = vm.param(params_addr, 1)?;
                let argtype = vm.param(params_addr, 2)?;
                let val = vm.param(params_addr, 3)?;
                let Ok(idx) = usize::try_from(argn - 1) else {
                    return Ok(0);
                };
                if let Some(msg) = &mut self.state.active_message
                    && idx < msg.args.len()
                {
                    msg.args[idx] = AmxxMsgArg::from_int(argtype, val);
                    msg.modified = true;
                    return Ok(1);
                }
                Ok(0)
            })()),
            "set_msg_arg_float" => Some((|| {
                let argn = vm.param(params_addr, 1)?;
                let argtype = vm.param(params_addr, 2)?;
                let val = vm.param_f32(params_addr, 3)?;
                let Ok(idx) = usize::try_from(argn - 1) else {
                    return Ok(0);
                };
                if let Some(msg) = &mut self.state.active_message
                    && idx < msg.args.len()
                {
                    msg.args[idx] = AmxxMsgArg::from_float(argtype, val);
                    msg.modified = true;
                    return Ok(1);
                }
                Ok(0)
            })()),
            "set_msg_arg_string" => Some((|| {
                let argn = vm.param(params_addr, 1)?;
                let text = vm.param_string(params_addr, 2)?;
                let Ok(idx) = usize::try_from(argn - 1) else {
                    return Ok(0);
                };
                if let Some(msg) = &mut self.state.active_message
                    && idx < msg.args.len()
                {
                    msg.args[idx] = AmxxMsgArg::Str(text);
                    msg.modified = true;
                    return Ok(1);
                }
                Ok(0)
            })()),
            "get_msg_block" => Some((|| {
                let msgid = vm.param(params_addr, 1)?;
                Ok(self
                    .state
                    .msg_blocks
                    .get(&msgid)
                    .copied()
                    .unwrap_or(BLOCK_NOT))
            })()),
            "set_msg_block" => Some((|| {
                let msgid = vm.param(params_addr, 1)?;
                let flag = vm.param(params_addr, 2)?;
                if flag == BLOCK_NOT {
                    self.state.msg_blocks.remove(&msgid);
                } else {
                    self.state.msg_blocks.insert(msgid, flag);
                }
                Ok(1)
            })()),
            "get_msg_origin" => Some((|| {
                let out_addr = vm.param(params_addr, 1)?;
                let origin = self
                    .state
                    .active_message
                    .as_ref()
                    .map_or(Vec3::ZERO, |m| m.origin);
                write_amx_vec3(vm, out_addr, origin)?;
                Ok(1)
            })()),
            "unregister_message" => Some((|| {
                let msgid = vm.param(params_addr, 1)?;
                let handle = vm.param(params_addr, 2)?;
                let before = self.state.messages.len();
                self.state
                    .messages
                    .retain(|m| !(m.msg_id == msgid && m.handle == handle));
                Ok(i32::from(self.state.messages.len() < before))
            })()),
            "message_begin" | "emessage_begin" => Some(self.native_message_begin(
                vm,
                params_addr,
                false,
                native_name == "emessage_begin",
            )),
            "message_begin_f" | "emessage_begin_f" => Some(self.native_message_begin(
                vm,
                params_addr,
                true,
                native_name == "emessage_begin_f",
            )),
            "message_end" | "emessage_end" => Some(Ok(self.flush_message_builder())),
            "write_byte" | "ewrite_byte" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_BYTE))
            }
            "write_char" | "ewrite_char" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_CHAR))
            }
            "write_short" | "ewrite_short" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_SHORT))
            }
            "write_long" | "ewrite_long" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_LONG))
            }
            "write_entity" | "ewrite_entity" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_ENTITY))
            }
            "write_angle" | "ewrite_angle" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_ANGLE))
            }
            "write_angle_f" | "ewrite_angle_f" => Some((|| {
                let v = vm.param_f32(params_addr, 1)?;
                if let Some(b) = &mut self.state.msg_builder {
                    b.args.push(AmxxMsgArg::Angle(v));
                }
                Ok(1)
            })()),
            "write_coord" | "ewrite_coord" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_COORD))
            }
            "write_coord_f" | "ewrite_coord_f" => Some((|| {
                let v = vm.param_f32(params_addr, 1)?;
                if let Some(b) = &mut self.state.msg_builder {
                    b.args.push(AmxxMsgArg::Coord(v));
                }
                Ok(1)
            })()),
            "write_string" | "ewrite_string" => {
                Some(self.native_write_msg_arg(vm, params_addr, ARG_STRING))
            }

            // --- Classic AMXX menus (`show_menu`, `register_menuid`, `register_menucmd`) ---
            "register_menuid" => Some(self.native_register_menuid(vm, params_addr)),
            "register_menucmd" => Some(self.native_register_menucmd(vm, params_addr)),
            "show_menu" => Some(self.native_show_menu(vm, params_addr)),
            "get_user_menu" => Some(self.native_get_user_menu(vm, params_addr)),

            // --- HUD / DHUD messages ---
            "set_hudmessage" => Some(self.native_set_hudmessage(vm, params_addr, false)),
            "show_hudmessage" => Some(self.native_show_hudmessage(vm, params_addr, false)),
            "set_dhudmessage" => Some(self.native_set_hudmessage(vm, params_addr, true)),
            "show_dhudmessage" => Some(self.native_show_hudmessage(vm, params_addr, true)),

            // --- Core player / server / misc `amxmodx.inc` natives ---
            "get_user_userid" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self.valid_slot(id).map_or(0, |s| self.eng.client_userid(s)))
            })()),
            "get_user_frags" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| self.hooks.get_user_frags(s, self.eng)))
            })()),
            "get_user_deaths" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| self.hooks.get_user_deaths(s)))
            })()),
            "get_user_ping" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let ping_addr = vm.param(params_addr, 2)?;
                let loss_addr = vm.param(params_addr, 3)?;
                let (ping, loss) = self.valid_slot(id).map_or((0, 0), |s| {
                    (
                        i32::from(self.eng.client_ping(s)),
                        i32::from(self.eng.client_loss(s)),
                    )
                });
                vm.write_cell(ping_addr, ping)?;
                vm.write_cell(loss_addr, loss)?;
                Ok(1)
            })()),
            "get_playersnum" => Some({
                let mut count = 0i32;
                for slot in 0..self.eng.max_clients() {
                    if self.eng.is_client_active(slot)
                        || self.state.connected_slots[usize::from(slot)]
                    {
                        count += 1;
                    }
                }
                Ok(count)
            }),
            "get_mapname" => Some((|| {
                let out_addr = vm.param(params_addr, 1)?;
                let max_len = vm.param(params_addr, 2)?.max(0) as usize;
                let map = self.eng.map_name().to_string();
                let written = vm.set_amx_string(out_addr, &map, max_len)?;
                Ok(written as i32)
            })()),
            "get_weaponname" => Some((|| {
                let wid = vm.param(params_addr, 1)?;
                let out_addr = vm.param(params_addr, 2)?;
                let max_len = vm.param(params_addr, 3)?.max(0) as usize;
                let name = csw_to_weapon_name(wid).unwrap_or("");
                let written = vm.set_amx_string(out_addr, name, max_len)?;
                Ok(written as i32)
            })()),
            "get_weaponid" => Some((|| {
                let name = vm.param_string(params_addr, 1)?;
                Ok(weapon_name_to_csw(&name))
            })()),
            "client_cmd" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let cmd = {
                    let svc = self.state.services.lock();
                    vm.format_amx_string_with_lang(
                        params_addr,
                        2,
                        3,
                        self.valid_slot(id),
                        Some(&svc.lang),
                    )?
                };
                let with_nl = if cmd.ends_with('\n') {
                    cmd
                } else {
                    format!("{cmd}\n")
                };
                if id == 0 {
                    for slot in 0..self.eng.max_clients() {
                        if self.eng.is_client_active(slot)
                            || self.state.connected_slots[usize::from(slot)]
                        {
                            self.eng.stufftext(slot, &with_nl);
                        }
                    }
                    Ok(1)
                } else if let Some(slot) = self.connected_slot(id) {
                    self.eng.stufftext(slot, &with_nl);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "user_kill" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let id = vm.param(params_addr, 1)?;
                let preserve_frags = argc >= 2 && vm.param(params_addr, 2)? != 0;
                if let Some(slot) = self.valid_slot(id) {
                    let prev_frags = self.hooks.get_user_frags(slot, self.eng);
                    let ok = self.hooks.set_user_health(slot, self.eng, 0.0);
                    if preserve_frags {
                        self.hooks.set_user_frags(slot, self.eng, prev_frags);
                    }
                    Ok(i32::from(ok))
                } else {
                    Ok(0)
                }
            })()),
            "user_slap" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let id = vm.param(params_addr, 1)?;
                let power = vm.param(params_addr, 2)?;
                let rnd = argc < 3 || vm.param(params_addr, 3)? != 0;
                if let Some(slot) = self.valid_slot(id) {
                    Ok(i32::from(self.hooks.slap_user(slot, self.eng, power, rnd)))
                } else {
                    Ok(0)
                }
            })()),
            "random_num" => Some((|| {
                let a = vm.param(params_addr, 1)?;
                let b = vm.param(params_addr, 2)?;
                let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
                let span = (i64::from(hi) - i64::from(lo) + 1).max(1) as u64;
                let r = self.state.next_rng_u64() % span;
                Ok((i64::from(lo) + r as i64) as i32)
            })()),
            "random_float" => Some((|| {
                let a = vm.param_f32(params_addr, 1)?;
                let b = vm.param_f32(params_addr, 2)?;
                let unit = (self.state.next_rng_u64() as f64) / (u64::MAX as f64);
                let val = (f64::from(a) + (f64::from(b) - f64::from(a)) * unit) as f32;
                Ok(val.to_bits() as i32)
            })()),
            "get_user_index" => Some((|| {
                let name = vm.param_string(params_addr, 1)?;
                for slot in 0..self.eng.max_clients() {
                    if let Some(n) = self.eng.client_key(slot, "name")
                        && n == name
                    {
                        return Ok(i32::from(slot) + 1);
                    }
                }
                Ok(0)
            })()),
            "find_player" => Some(self.native_find_player(vm, params_addr)),
            "get_timeleft" => Some(Ok(self.hooks.get_timeleft(self.eng))),
            "get_systime" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let offset = if argc >= 1 {
                    vm.param(params_addr, 1)?
                } else {
                    0
                };
                Ok((self.eng.time().round() as i32).saturating_add(offset))
            })()),
            "server_exec" => Some(Ok(1)),
            "get_user_attacker" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let argc = vm.param_count(params_addr)?;
                if let Some(slot) = self.valid_slot(id) {
                    let (att, wpn, hit) = self.state.last_attackers[usize::from(slot)];
                    if argc >= 2 {
                        let _ = vm.write_cell(vm.param(params_addr, 2)?, wpn);
                    }
                    if argc >= 3 {
                        let _ = vm.write_cell(vm.param(params_addr, 3)?, hit);
                    }
                    Ok(att)
                } else {
                    Ok(0)
                }
            })()),

            // --- String & Math helpers (`string.inc` / `float.inc` / `core.inc`) ---
            "remove_quotes" => Some((|| {
                let addr = vm.param(params_addr, 1)?;
                let s = vm.get_amx_string(addr)?;
                let trimmed = s.strip_prefix('"').unwrap_or(&s);
                let trimmed = trimmed.strip_suffix('"').unwrap_or(trimmed);
                let written = vm.set_amx_string(addr, trimmed, s.len())?;
                Ok(written as i32)
            })()),
            "trim" => Some((|| {
                let addr = vm.param(params_addr, 1)?;
                let s = vm.get_amx_string(addr)?;
                let trimmed = s.trim();
                let written = vm.set_amx_string(addr, trimmed, s.len())?;
                Ok(written as i32)
            })()),
            "strtolower" => Some((|| {
                let addr = vm.param(params_addr, 1)?;
                let s = vm.get_amx_string(addr)?;
                let lower = s.to_ascii_lowercase();
                let written = vm.set_amx_string(addr, &lower, s.len())?;
                Ok(written as i32)
            })()),
            "strtoupper" => Some((|| {
                let addr = vm.param(params_addr, 1)?;
                let s = vm.get_amx_string(addr)?;
                let upper = s.to_ascii_uppercase();
                let written = vm.set_amx_string(addr, &upper, s.len())?;
                Ok(written as i32)
            })()),
            "replace" | "replace_all" => Some((|| {
                let addr = vm.param(params_addr, 1)?;
                let max_len = vm.param(params_addr, 2)?.max(0) as usize;
                let what = vm.param_string(params_addr, 3)?;
                let with = vm.param_string(params_addr, 4)?;
                let s = vm.get_amx_string(addr)?;
                if what.is_empty() {
                    return Ok(0);
                }
                if native_name == "replace" {
                    if s.contains(&what) {
                        let replaced = s.replacen(&what, &with, 1);
                        vm.set_amx_string(addr, &replaced, max_len)?;
                        Ok(1)
                    } else {
                        Ok(0)
                    }
                } else {
                    let count = s.matches(&what).count() as i32;
                    if count > 0 {
                        let replaced = s.replace(&what, &with);
                        vm.set_amx_string(addr, &replaced, max_len)?;
                    }
                    Ok(count)
                }
            })()),
            "add" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let dest_addr = vm.param(params_addr, 1)?;
                let max_len = vm.param(params_addr, 2)?.max(0) as usize;
                let src = vm.param_string(params_addr, 3)?;
                let limit = if argc >= 4 {
                    vm.param(params_addr, 4)?.max(0) as usize
                } else {
                    0
                };
                let mut cur = vm.get_amx_string(dest_addr)?;
                if limit > 0 {
                    cur.extend(src.chars().take(limit));
                } else {
                    cur.push_str(&src);
                }
                let written = vm.set_amx_string(dest_addr, &cur, max_len)?;
                Ok(written as i32)
            })()),
            "parse" => Some(self.native_parse(vm, params_addr)),
            "strbreak" | "argbreak" => Some(self.native_strbreak(vm, params_addr)),
            "str_to_float" => Some((|| {
                let s = vm.param_string(params_addr, 1)?;
                Ok(parse_cvar_f32(&s).to_bits() as i32)
            })()),
            "float_to_str" => Some((|| {
                let f = vm.param_f32(params_addr, 1)?;
                let out_addr = vm.param(params_addr, 2)?;
                let max_len = vm.param(params_addr, 3)?.max(0) as usize;
                let s = format_amxx_float(f);
                let written = vm.set_amx_string(out_addr, &s, max_len)?;
                Ok(written as i32)
            })()),
            "is_str_num" => Some((|| {
                let s = vm.param_string(params_addr, 1)?;
                let ok = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                Ok(i32::from(ok))
            })()),
            "clamp" => Some((|| {
                let v = vm.param(params_addr, 1)?;
                let lo = vm.param(params_addr, 2)?;
                let hi = vm.param(params_addr, 3)?;
                Ok(v.clamp(lo, hi))
            })()),
            "min" => Some((|| {
                Ok(vm.param(params_addr, 1)?.min(vm.param(params_addr, 2)?))
            })()),
            "max" => Some((|| {
                Ok(vm.param(params_addr, 1)?.max(vm.param(params_addr, 2)?))
            })()),
            "abs" => Some((|| Ok(vm.param(params_addr, 1)?.saturating_abs()))()),
            "floatabs" => Some((|| Ok(vm.param_f32(params_addr, 1)?.abs().to_bits() as i32))()),
            "floatsqroot" => Some((|| {
                Ok(vm.param_f32(params_addr, 1)?.max(0.0).sqrt().to_bits() as i32)
            })()),
            "floatpower" => Some((|| {
                Ok(vm
                    .param_f32(params_addr, 1)?
                    .powf(vm.param_f32(params_addr, 2)?)
                    .to_bits() as i32)
            })()),
            "floatmin" => Some((|| {
                Ok(vm
                    .param_f32(params_addr, 1)?
                    .min(vm.param_f32(params_addr, 2)?)
                    .to_bits() as i32)
            })()),
            "floatmax" => Some((|| {
                Ok(vm
                    .param_f32(params_addr, 1)?
                    .max(vm.param_f32(params_addr, 2)?)
                    .to_bits() as i32)
            })()),
            "floatclamp" => Some((|| {
                Ok(vm
                    .param_f32(params_addr, 1)?
                    .clamp(vm.param_f32(params_addr, 2)?, vm.param_f32(params_addr, 3)?)
                    .to_bits() as i32)
            })()),

            // --- Module: cstrike (expanded) ---
            "cs_get_user_bpammo" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let wid = vm.param(params_addr, 2)?;
                let Some(slot) = self.valid_slot(id) else {
                    return Ok(0);
                };
                Ok(self.hooks.get_user_bpammo(slot, wid.clamp(0, 255) as u8))
            })()),
            "cs_set_user_bpammo" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let wid = vm.param(params_addr, 2)?;
                let amount = vm.param(params_addr, 3)?;
                let Some(slot) = self.valid_slot(id) else {
                    return Ok(0);
                };
                self.hooks
                    .set_user_bpammo(slot, self.eng, wid.clamp(0, 255) as u8, amount);
                Ok(1)
            })()),
            "cs_get_weapon_ammo" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let Some((slot, wid)) = self.resolve_weapon_target(ent) else {
                    return Ok(0);
                };
                Ok(self.hooks.get_weapon_clip(slot, wid))
            })()),
            "cs_set_weapon_ammo" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let new_ammo = vm.param(params_addr, 2)?;
                let Some((slot, wid)) = self.resolve_weapon_target(ent) else {
                    return Ok(0);
                };
                self.hooks.set_weapon_clip(slot, wid, new_ammo);
                Ok(1)
            })()),
            "cs_get_weapon_id" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                if let Some((slot, wid)) = self.resolve_weapon_target(ent) {
                    if wid != 0 {
                        return Ok(i32::from(wid));
                    }
                    return Ok(self.hooks.get_active_weapon(slot).0);
                }
                if let Some(eid) = self.resolve_edict(ent)
                    && let Some(vars) = self.eng.ent(eid)
                {
                    return Ok(weapon_name_to_csw(&vars.classname));
                }
                Ok(0)
            })()),
            "cs_get_user_weapon_entity" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let Some(slot) = self.valid_slot(id) else {
                    return Ok(0);
                };
                let (wid, _, _) = self.hooks.get_active_weapon(slot);
                if wid > 0 {
                    Ok(encode_weapon_ent(slot, wid as u8))
                } else {
                    Ok(0)
                }
            })()),
            "cs_get_user_weapon" => Some(self.native_get_user_weapon(vm, params_addr)),
            "cs_get_user_defuse" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| i32::from(self.hooks.get_user_defuse(s))))
            })()),
            "cs_set_user_defuse" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let id = vm.param(params_addr, 1)?;
                let has = argc < 2 || vm.param(params_addr, 2)? != 0;
                if let Some(slot) = self.valid_slot(id) {
                    self.hooks.set_user_defuse(slot, self.eng, has);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "cs_get_user_nvg" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| i32::from(self.hooks.get_user_nvg(s))))
            })()),
            "cs_set_user_nvg" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let id = vm.param(params_addr, 1)?;
                let has = argc < 2 || vm.param(params_addr, 2)? != 0;
                if let Some(slot) = self.valid_slot(id) {
                    self.hooks.set_user_nvg(slot, self.eng, has);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "cs_get_user_model" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let out_addr = vm.param(params_addr, 2)?;
                let max_len = vm.param(params_addr, 3)?.max(0) as usize;
                let model = self
                    .valid_slot(id)
                    .map_or_else(String::new, |s| self.hooks.get_user_model(s, self.eng));
                let written = vm.set_amx_string(out_addr, &model, max_len)?;
                Ok(written as i32)
            })()),
            "cs_set_user_model" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let model = vm.param_string(params_addr, 2)?;
                if let Some(slot) = self.valid_slot(id) {
                    self.hooks.set_user_model(slot, self.eng, &model);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "cs_reset_user_model" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                if let Some(slot) = self.valid_slot(id) {
                    self.hooks.reset_user_model(slot, self.eng);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "cs_user_spawn" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                if let Some(slot) = self.valid_slot(id) {
                    Ok(i32::from(self.hooks.round_respawn(slot, self.eng)))
                } else {
                    Ok(0)
                }
            })()),
            "cs_get_user_buyzone" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| i32::from(self.hooks.get_user_buyzone(s))))
            })()),
            "cs_get_user_hasprim" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| i32::from(self.hooks.get_user_hasprim(s))))
            })()),
            "cs_get_user_vip" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| i32::from(self.hooks.get_user_vip(s))))
            })()),
            "cs_get_user_shield" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| i32::from(self.hooks.get_user_shield(s))))
            })()),
            "cs_get_user_plant" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self
                    .valid_slot(id)
                    .map_or(0, |s| i32::from(self.hooks.get_user_plant(s))))
            })()),
            "cs_get_weapon_silen" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let Some((slot, wid)) = self.resolve_weapon_target(ent) else {
                    return Ok(0);
                };
                Ok(i32::from(self.hooks.get_weapon_silen(slot, wid)))
            })()),
            "cs_set_weapon_silen" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let ent = vm.param(params_addr, 1)?;
                let sil = argc < 2 || vm.param(params_addr, 2)? != 0;
                let Some((slot, wid)) = self.resolve_weapon_target(ent) else {
                    return Ok(0);
                };
                self.hooks.set_weapon_silen(slot, wid, sil);
                Ok(1)
            })()),
            "cs_get_weapon_burst" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let Some((slot, wid)) = self.resolve_weapon_target(ent) else {
                    return Ok(0);
                };
                Ok(i32::from(self.hooks.get_weapon_burst(slot, wid)))
            })()),
            "cs_set_weapon_burst" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let ent = vm.param(params_addr, 1)?;
                let burst = argc < 2 || vm.param(params_addr, 2)? != 0;
                let Some((slot, wid)) = self.resolve_weapon_target(ent) else {
                    return Ok(0);
                };
                self.hooks.set_weapon_burst(slot, wid, burst);
                Ok(1)
            })()),
            "cs_create_entity" | "create_entity" => Some((|| {
                let cls = vm.param_string(params_addr, 1)?;
                Ok(self
                    .eng
                    .create_entity(&cls)
                    .map_or(0, |id| i32::from(id.index)))
            })()),
            "cs_set_ent_class" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let cls = vm.param_string(params_addr, 2)?;
                if let Some(eid) = self.resolve_edict(ent)
                    && let Some(vars) = self.eng.ent_mut(eid)
                {
                    vars.classname = cls;
                    return Ok(1);
                }
                Ok(0)
            })()),
            "cs_find_ent_by_class" | "find_ent_by_class" => Some((|| {
                let start = vm.param(params_addr, 1)?;
                let cls = vm.param_string(params_addr, 2)?;
                Ok(find_entity_by_field(self.eng, start, "classname", &cls))
            })()),
            "cs_find_ent_by_owner" | "find_ent_by_owner" => {
                Some(self.native_find_ent_by_owner(vm, params_addr))
            }

            // --- Module: fun (expanded) ---
            "set_user_armor" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let armor = vm.param(params_addr, 2)?;
                if let Some(slot) = self.valid_slot(id) {
                    let armor_type = if armor <= 0 {
                        CS_ARMOR_NONE
                    } else {
                        self.state.armor_types[usize::from(slot)].max(CS_ARMOR_KEVLAR)
                    };
                    self.state.armor_types[usize::from(slot)] = armor_type;
                    self.hooks.set_user_armor(slot, self.eng, armor, armor_type);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "get_user_godmode" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let god = self
                    .slot_edict(id)
                    .and_then(|e| self.eng.ent(e))
                    .is_some_and(|v| (v.flags & FL_GODMODE) != 0);
                Ok(i32::from(god))
            })()),
            "set_user_rendering" | "set_ent_rendering" => {
                Some(self.native_set_rendering(vm, params_addr))
            }
            "get_user_rendering" => Some(self.native_get_rendering(vm, params_addr)),
            "set_user_origin" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let vec_addr = vm.param(params_addr, 2)?;
                let x = vm.read_cell(vec_addr)? as f32;
                let y = vm.read_cell(vec_addr + 4)? as f32;
                let z = vm.read_cell(vec_addr + 8)? as f32;
                let Some(eid) = self.slot_edict(id) else {
                    return Ok(0);
                };
                self.eng.set_origin(eid, Vec3::new(x, y, z));
                Ok(1)
            })()),
            "get_user_gravity" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let g = self
                    .slot_edict(id)
                    .and_then(|e| self.eng.ent(e))
                    .map_or(1.0, |v| if v.gravity == 0.0 { 1.0 } else { v.gravity });
                Ok(g.to_bits() as i32)
            })()),
            "get_user_maxspeed" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let s = self
                    .slot_edict(id)
                    .and_then(|e| self.eng.ent(e))
                    .map_or(250.0, |v| v.max_speed);
                Ok(s.to_bits() as i32)
            })()),
            "set_user_noclip" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let id = vm.param(params_addr, 1)?;
                let noclip = argc >= 2 && vm.param(params_addr, 2)? != 0;
                if let Some(eid) = self.slot_edict(id)
                    && let Some(vars) = self.eng.ent_mut(eid)
                {
                    vars.movetype = if noclip {
                        MOVETYPE_NOCLIP
                    } else {
                        MOVETYPE_WALK
                    };
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "get_user_noclip" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let nc = self
                    .slot_edict(id)
                    .and_then(|e| self.eng.ent(e))
                    .is_some_and(|v| v.movetype == MOVETYPE_NOCLIP);
                Ok(i32::from(nc))
            })()),
            "set_user_footsteps" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let id = vm.param(params_addr, 1)?;
                let silent = argc < 2 || vm.param(params_addr, 2)? != 0;
                if let Some(slot) = self.valid_slot(id) {
                    self.state.silent_footsteps[usize::from(slot)] = silent;
                    self.hooks.set_user_footsteps(slot, self.eng, silent);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "get_user_footsteps" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(self.valid_slot(id).map_or(0, |s| {
                    i32::from(self.state.silent_footsteps[usize::from(s)])
                }))
            })()),
            "set_user_frags" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                let frags = vm.param(params_addr, 2)?;
                if let Some(slot) = self.valid_slot(id) {
                    self.hooks.set_user_frags(slot, self.eng, frags);
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "spawn" => Some((|| {
                let id = vm.param(params_addr, 1)?;
                Ok(execute_dll_func(
                    dll_func::SPAWN,
                    id,
                    0,
                    self.eng,
                    self.hooks,
                ))
            })()),

            // --- Module: engine (expanded) ---
            "remove_entity" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                if let Some(eid) = self.resolve_edict(ent)
                    && eid.index > u16::from(self.eng.max_clients())
                {
                    self.eng.remove_entity(eid);
                    return Ok(1);
                }
                Ok(0)
            })()),
            "entity_count" => Some(Ok(self.eng.entity_ids().len() as i32)),
            "is_valid_ent" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                if decode_weapon_ent(ent).is_some() {
                    return Ok(1);
                }
                let valid = ent > 0
                    && self
                        .resolve_edict(ent)
                        .and_then(|e| self.eng.ent(e))
                        .is_some();
                Ok(i32::from(valid))
            })()),
            "find_ent_by_target" => Some((|| {
                let start = vm.param(params_addr, 1)?;
                let target = vm.param_string(params_addr, 2)?;
                Ok(find_entity_by_field(self.eng, start, "target", &target))
            })()),
            "find_ent_by_tname" => Some((|| {
                let start = vm.param(params_addr, 1)?;
                let tname = vm.param_string(params_addr, 2)?;
                Ok(find_entity_by_field(self.eng, start, "targetname", &tname))
            })()),
            "find_ent_by_model" => Some((|| {
                let start = vm.param(params_addr, 1)?;
                let cls = vm.param_string(params_addr, 2)?;
                let model = vm.param_string(params_addr, 3)?;
                let min_idx = if start < 0 {
                    0u16
                } else {
                    (start as u16).saturating_add(1)
                };
                let mut ids = self.eng.entity_ids();
                ids.sort_by_key(|id| id.index);
                for id in ids {
                    if id.index < min_idx {
                        continue;
                    }
                    if let Some(v) = self.eng.ent(id)
                        && (cls.is_empty() || v.classname == cls)
                        && v.model == model
                    {
                        return Ok(i32::from(id.index));
                    }
                }
                Ok(0)
            })()),
            "find_ent_in_sphere" => Some((|| {
                let start = vm.param(params_addr, 1)?;
                let origin = read_amx_vec3(vm, vm.param(params_addr, 2)?)?;
                let radius = vm.param_f32(params_addr, 3)?;
                Ok(find_entity_in_sphere(self.eng, start, origin, radius))
            })()),
            "find_sphere_class" => Some(self.native_find_sphere_class(vm, params_addr)),
            "entity_set_origin" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let origin = read_amx_vec3(vm, vm.param(params_addr, 2)?)?;
                let Some(eid) = self.resolve_edict(ent) else {
                    return Ok(0);
                };
                self.eng.set_origin(eid, origin);
                Ok(1)
            })()),
            "entity_set_model" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let model = vm.param_string(params_addr, 2)?;
                let Some(eid) = self.resolve_edict(ent) else {
                    return Ok(0);
                };
                if !self.eng.set_model(eid, &model)
                    && let Some(v) = self.eng.ent_mut(eid)
                {
                    v.model = model;
                }
                Ok(1)
            })()),
            "entity_set_size" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let mins = read_amx_vec3(vm, vm.param(params_addr, 2)?)?;
                let maxs = read_amx_vec3(vm, vm.param(params_addr, 3)?)?;
                let Some(eid) = self.resolve_edict(ent) else {
                    return Ok(0);
                };
                self.eng.set_size(eid, mins, maxs);
                Ok(1)
            })()),
            "entity_get_edict" | "entity_get_edict2" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let key = vm.param(params_addr, 2)?;
                if let Some((slot, _)) = decode_weapon_ent(ent)
                    && key == ev_const::EV_ENT_OWNER
                {
                    return Ok(i32::from(slot) + 1);
                }
                let Some(eid) = self.resolve_edict(ent) else {
                    return Ok(if native_name == "entity_get_edict2" {
                        -1
                    } else {
                        0
                    });
                };
                let Some(v) = self.eng.ent(eid) else {
                    return Ok(if native_name == "entity_get_edict2" {
                        -1
                    } else {
                        0
                    });
                };
                let target = match key {
                    ev_const::EV_ENT_ENEMY => v.enemy,
                    ev_const::EV_ENT_AIMENT => v.aiment,
                    ev_const::EV_ENT_OWNER => v.owner,
                    ev_const::EV_ENT_GROUNDENTITY => v.groundentity,
                    _ => None,
                };
                Ok(target.map_or(
                    if native_name == "entity_get_edict2" {
                        -1
                    } else {
                        0
                    },
                    |e| i32::from(e.index),
                ))
            })()),
            "entity_set_edict" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let key = vm.param(params_addr, 2)?;
                let target_idx = vm.param(params_addr, 3)?;
                let target = if target_idx > 0 {
                    self.resolve_edict(target_idx)
                } else {
                    None
                };
                let Some(eid) = self.resolve_edict(ent) else {
                    return Ok(0);
                };
                let Some(v) = self.eng.ent_mut(eid) else {
                    return Ok(0);
                };
                match key {
                    ev_const::EV_ENT_ENEMY => v.enemy = target,
                    ev_const::EV_ENT_AIMENT => v.aiment = target,
                    ev_const::EV_ENT_OWNER => v.owner = target,
                    ev_const::EV_ENT_GROUNDENTITY => v.groundentity = target,
                    _ => return Ok(0),
                }
                Ok(1)
            })()),
            "entity_get_byte" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let key = vm.param(params_addr, 2)?;
                let Some(eid) = self.resolve_edict(ent) else {
                    return Ok(0);
                };
                let Some(v) = self.eng.ent(eid) else {
                    return Ok(0);
                };
                let idx = usize::try_from(key).unwrap_or(99);
                if idx < v.controller.len() {
                    Ok(i32::from(v.controller[idx]))
                } else if (4..6).contains(&idx) {
                    Ok(i32::from(v.blending[idx - 4]))
                } else {
                    Ok(0)
                }
            })()),
            "entity_set_byte" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                let key = vm.param(params_addr, 2)?;
                let val = vm.param(params_addr, 3)?.clamp(0, 255) as u8;
                let Some(eid) = self.resolve_edict(ent) else {
                    return Ok(0);
                };
                let Some(v) = self.eng.ent_mut(eid) else {
                    return Ok(0);
                };
                let idx = usize::try_from(key).unwrap_or(99);
                if idx < v.controller.len() {
                    v.controller[idx] = val;
                    Ok(1)
                } else if (4..6).contains(&idx) {
                    v.blending[idx - 4] = val;
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "entity_range" => Some((|| {
                let a = vm.param(params_addr, 1)?;
                let b = vm.param(params_addr, 2)?;
                let (Some(ea), Some(eb)) = (self.resolve_edict(a), self.resolve_edict(b)) else {
                    return Ok(0);
                };
                let (Some(va), Some(vb)) = (self.eng.ent(ea), self.eng.ent(eb)) else {
                    return Ok(0);
                };
                Ok(va.origin.distance(vb.origin).to_bits() as i32)
            })()),
            "is_visible" => Some((|| {
                let a = vm.param(params_addr, 1)?;
                let b = vm.param(params_addr, 2)?;
                let (Some(ea), Some(eb)) = (self.resolve_edict(a), self.resolve_edict(b)) else {
                    return Ok(0);
                };
                let (Some(va), Some(vb)) = (self.eng.ent(ea), self.eng.ent(eb)) else {
                    return Ok(0);
                };
                Ok(i32::from(self.eng.can_see(
                    va.origin + va.view_ofs,
                    vb.absmin,
                    vb.absmax,
                )))
            })()),
            "trace_line" => Some((|| {
                let ignore = vm.param(params_addr, 1)?;
                let start = read_amx_vec3(vm, vm.param(params_addr, 2)?)?;
                let end = read_amx_vec3(vm, vm.param(params_addr, 3)?)?;
                let out_addr = vm.param(params_addr, 4)?;
                let pass = if ignore > 0 {
                    self.resolve_edict(ignore)
                } else {
                    None
                };
                let res = self.eng.trace_line(start, end, MoveFilter::Normal, pass);
                store_ent_trace(&mut self.state.fakemeta.global_tr, &res);
                write_amx_vec3(vm, out_addr, res.trace.end_pos)?;
                Ok(res.ent.map_or(0, |e| i32::from(e.index)))
            })()),
            "trace_normal" => Some((|| {
                let ignore = vm.param(params_addr, 1)?;
                let start = read_amx_vec3(vm, vm.param(params_addr, 2)?)?;
                let end = read_amx_vec3(vm, vm.param(params_addr, 3)?)?;
                let out_addr = vm.param(params_addr, 4)?;
                let pass = if ignore > 0 {
                    self.resolve_edict(ignore)
                } else {
                    None
                };
                let res = self.eng.trace_line(start, end, MoveFilter::Normal, pass);
                store_ent_trace(&mut self.state.fakemeta.global_tr, &res);
                write_amx_vec3(vm, out_addr, res.trace.plane_normal)?;
                Ok(i32::from(res.trace.fraction < 1.0))
            })()),
            "traceresult" => Some(self.native_get_tr(vm, params_addr, false)),
            "point_contents" => Some((|| {
                let p = read_amx_vec3(vm, vm.param(params_addr, 1)?)?;
                Ok(self
                    .eng
                    .point_contents(p, cs_engine::collision::Hull::Point))
            })()),
            "drop_to_floor" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                if let Some(eid) = self.resolve_edict(ent) {
                    Ok(self.eng.drop_to_floor(eid))
                } else {
                    Ok(0)
                }
            })()),
            "halflife_time" => Some(Ok((self.eng.time() as f32).to_bits() as i32)),
            "get_decal_index" => Some((|| {
                let name = vm.param_string(params_addr, 1)?;
                Ok(self.eng.decal_index(&name))
            })()),
            "set_lights" => Some((|| {
                let pattern = vm.param_string(params_addr, 1)?;
                self.eng.light_style(0, &pattern);
                Ok(1)
            })()),
            "attach_view" => Some((|| {
                let client = vm.param(params_addr, 1)?;
                let target = vm.param(params_addr, 2)?;
                if let (Some(ce), Some(te)) =
                    (self.resolve_edict(client), self.resolve_edict(target))
                {
                    self.eng.set_view(ce, te);
                    return Ok(1);
                }
                Ok(0)
            })()),
            "DispatchSpawn" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                Ok(execute_dll_func(
                    dll_func::SPAWN,
                    ent,
                    0,
                    self.eng,
                    self.hooks,
                ))
            })()),
            "call_think" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                Ok(execute_dll_func(
                    dll_func::THINK,
                    ent,
                    0,
                    self.eng,
                    self.hooks,
                ))
            })()),
            "fake_touch" => Some((|| {
                let touched = vm.param(params_addr, 1)?;
                let toucher = vm.param(params_addr, 2)?;
                Ok(execute_dll_func(
                    dll_func::TOUCH,
                    touched,
                    toucher,
                    self.eng,
                    self.hooks,
                ))
            })()),
            "force_use" => Some((|| {
                let used = vm.param(params_addr, 1)?;
                let user = vm.param(params_addr, 2)?;
                Ok(execute_dll_func(
                    dll_func::USE,
                    used,
                    user,
                    self.eng,
                    self.hooks,
                ))
            })()),
            "register_think" => Some((|| {
                let classname = vm.param_string(params_addr, 1)?;
                let callback = vm.param_string(params_addr, 2)?;
                if self.state.next_think_hook_id <= 0 {
                    self.state.next_think_hook_id = 1;
                }
                let handle = self.state.next_think_hook_id;
                self.state.next_think_hook_id =
                    self.state.next_think_hook_id.wrapping_add(1).max(1);
                self.state.engine_thinks.push(EngineThinkHook {
                    handle,
                    plugin_idx: self.plugin_idx,
                    classname,
                    callback,
                });
                Ok(handle)
            })()),
            "unregister_think" => Some((|| {
                let handle = vm.param(params_addr, 1)?;
                let before = self.state.engine_thinks.len();
                self.state.engine_thinks.retain(|h| h.handle != handle);
                Ok(i32::from(self.state.engine_thinks.len() < before))
            })()),
            "register_touch" => Some((|| {
                let touched = vm.param_string(params_addr, 1)?;
                let toucher = vm.param_string(params_addr, 2)?;
                let callback = vm.param_string(params_addr, 3)?;
                if self.state.next_touch_hook_id <= 0 {
                    self.state.next_touch_hook_id = 1;
                }
                let handle = self.state.next_touch_hook_id;
                self.state.next_touch_hook_id =
                    self.state.next_touch_hook_id.wrapping_add(1).max(1);
                self.state.engine_touches.push(EngineTouchHook {
                    handle,
                    plugin_idx: self.plugin_idx,
                    touched,
                    toucher,
                    callback,
                });
                Ok(handle)
            })()),
            "unregister_touch" => Some((|| {
                let handle = vm.param(params_addr, 1)?;
                let before = self.state.engine_touches.len();
                self.state.engine_touches.retain(|h| h.handle != handle);
                Ok(i32::from(self.state.engine_touches.len() < before))
            })()),

            // --- Module: fakemeta (expanded) ---
            "engfunc" => Some(self.native_engfunc(vm, params_addr)),
            "dllfunc" => Some(self.native_dllfunc(vm, params_addr)),
            "register_forward" => Some(self.native_register_forward(vm, params_addr)),
            "unregister_forward" => Some(self.native_unregister_forward(vm, params_addr)),
            "forward_return" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                if argc >= 2 {
                    self.state.fakemeta.forward_return_val = Some(vm.param(params_addr, 2)?);
                }
                Ok(1)
            })()),
            "get_orig_retval" => Some(Ok(self.state.fakemeta.orig_retval)),
            "create_tr2" => Some(Ok(self.state.fakemeta.create_tr2())),
            "free_tr2" => Some((|| {
                let h = vm.param(params_addr, 1)?;
                self.state.fakemeta.traces.remove(&h);
                Ok(1)
            })()),
            "get_tr" => Some(self.native_get_tr(vm, params_addr, false)),
            "set_tr" => Some(self.native_set_tr(vm, params_addr, false)),
            "get_tr2" => Some(self.native_get_tr(vm, params_addr, true)),
            "set_tr2" => Some(self.native_set_tr(vm, params_addr, true)),
            "pev_valid" => Some((|| {
                let ent = vm.param(params_addr, 1)?;
                if decode_weapon_ent(ent).is_some() {
                    return Ok(2);
                }
                if ent <= 0 {
                    return Ok(0);
                }
                Ok(
                    if self
                        .resolve_edict(ent)
                        .and_then(|e| self.eng.ent(e))
                        .is_some()
                    {
                        2
                    } else {
                        0
                    },
                )
            })()),

            // --- Module: hamsandwich (expanded) ---
            "RegisterHamFromEntity" => Some(self.native_register_ham_from_entity(vm, params_addr)),
            "DisableHamForward" => Some((|| {
                let handle = vm.param(params_addr, 1)?;
                if let Some(h) = self.state.ham_hooks.iter_mut().find(|h| h.handle == handle) {
                    h.enabled = false;
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "EnableHamForward" => Some((|| {
                let handle = vm.param(params_addr, 1)?;
                if let Some(h) = self.state.ham_hooks.iter_mut().find(|h| h.handle == handle) {
                    h.enabled = true;
                    Ok(1)
                } else {
                    Ok(0)
                }
            })()),
            "IsHamValid" => Some((|| {
                let func_id = vm.param(params_addr, 1)?;
                Ok(i32::from(
                    (0..crate::natives::HAM_LAST_ENTRY).contains(&func_id),
                ))
            })()),
            "SetHamReturnInteger" | "SetHamReturnEntity" | "SetHamReturnFloat" => Some((|| {
                let val = vm.param(params_addr, 1)?;
                self.state.ham_return_override = Some(val);
                Ok(1)
            })(
            )),
            "GetHamReturnInteger" | "GetHamReturnEntity" | "GetHamReturnFloat" => Some((|| {
                let argc = vm.param_count(params_addr)?;
                let val = self.state.ham_return_override.unwrap_or(0);
                if argc >= 1 {
                    let out_addr = vm.param(params_addr, 1)?;
                    vm.write_cell(out_addr, val)?;
                }
                Ok(1)
            })(
            )),
            "SetHamParamString" => Some((|| {
                let which = vm.param(params_addr, 1)?;
                let s = vm.param_string(params_addr, 2)?;
                self.state.ham_string_overrides.insert(which, s);
                Ok(1)
            })()),
            "SetHamParamVector" => Some((|| {
                let which = vm.param(params_addr, 1)?;
                let v = read_amx_vec3(vm, vm.param(params_addr, 2)?)?;
                self.state.ham_vec_overrides.insert(which, v);
                Ok(1)
            })()),

            _ => None,
        }
    }

    // --- Helper implementations ---

    fn native_set_user_flags(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let id = vm.param(params_addr, 1)?;
        let flags = if argc >= 2 {
            vm.param(params_addr, 2)?
        } else {
            -1
        };
        if let Some(slot) = self.valid_slot(id) {
            self.state.add_user_flags(slot, flags);
            Ok(1)
        } else {
            Ok(0)
        }
    }

    fn native_remove_user_flags(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let id = vm.param(params_addr, 1)?;
        let flags = if argc >= 2 {
            vm.param(params_addr, 2)?
        } else {
            -1
        };
        if let Some(slot) = self.valid_slot(id) {
            self.state.remove_user_flags(slot, flags);
            Ok(1)
        } else {
            Ok(0)
        }
    }

    fn matching_commands(&self, flag: i32, who: i32) -> Vec<&crate::natives::RegisteredCommand> {
        let mut out = Vec::new();
        let include_cl = who != 0;
        let include_con = true;
        let include_srv = who <= 0;
        let matches_flag = |c: &crate::natives::RegisteredCommand| {
            flag == -1 || c.flags == -1 || (flag == 0 && c.flags == 0) || (c.flags & flag) != 0
        };
        if include_cl {
            out.extend(self.state.clcmds.iter().filter(|c| matches_flag(c)));
        }
        if include_con {
            out.extend(self.state.concmds.iter().filter(|c| matches_flag(c)));
        }
        if include_srv {
            out.extend(self.state.srvcmds.iter().filter(|c| matches_flag(c)));
        }
        out
    }

    fn native_get_concmd(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let index = vm.param(params_addr, 1)?;
        let cmd_addr = vm.param(params_addr, 2)?;
        let len1 = vm.param(params_addr, 3)?.max(0) as usize;
        let flags_addr = vm.param(params_addr, 4)?;
        let info_addr = vm.param(params_addr, 5)?;
        let len2 = vm.param(params_addr, 6)?.max(0) as usize;
        let flag = if argc >= 7 {
            vm.param(params_addr, 7)?
        } else {
            -1
        };
        let who = if argc >= 8 {
            vm.param(params_addr, 8)?
        } else {
            -1
        };

        let entry = if index >= CMD_CID_BASE {
            self.state.all_commands().find(|c| c.cid == index)
        } else if index >= 0 {
            self.matching_commands(flag, who)
                .into_iter()
                .nth(index as usize)
        } else {
            None
        };
        let Some(entry) = entry else {
            return Ok(0);
        };
        vm.set_amx_string(cmd_addr, &entry.command, len1)?;
        vm.write_cell(flags_addr, entry.flags)?;
        vm.set_amx_string(info_addr, &entry.info, len2)?;
        if argc >= 9 {
            let ml_addr = vm.param(params_addr, 9)?;
            let _ = vm.write_cell(ml_addr, i32::from(entry.info_ml));
        }
        Ok(1)
    }

    fn native_get_concmdsnum(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let flag = if argc >= 1 {
            vm.param(params_addr, 1)?
        } else {
            -1
        };
        let who = if argc >= 2 {
            vm.param(params_addr, 2)?
        } else {
            -1
        };
        Ok(self.matching_commands(flag, who).len() as i32)
    }

    fn native_cmd_access(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let id = vm.param(params_addr, 1)?;
        let level = vm.param(params_addr, 2)?;
        let cid = vm.param(params_addr, 3)?;
        let min_args = vm.param(params_addr, 4)?;
        let silent = argc >= 5 && vm.param(params_addr, 5)? != 0;

        let has_access = if id == 0 {
            true
        } else if let Some(slot) = self.valid_slot(id) {
            let user_flags = self.state.effective_user_flags(slot);
            if level == ADMIN_ALL {
                true
            } else if level == ADMIN_ADMIN {
                user_flags > 0 && (user_flags & ADMIN_USER) == 0
            } else {
                (user_flags & level) != 0
            }
        } else {
            false
        };

        if !has_access {
            if !silent && let Some(slot) = self.connected_slot(id) {
                self.eng
                    .client_print(slot, "You have no access to that command\n");
            }
            return Ok(0);
        }

        if (self.state.current_argv.len() as i32) < min_args {
            let usage = self
                .state
                .all_commands()
                .find(|c| c.cid == cid)
                .map(|entry| format!("Usage:  {} {}\n", entry.command, entry.info));
            if let Some(usage) = usage {
                if id == 0 {
                    self.state.server_prints.push(usage.trim_end().to_string());
                } else if let Some(slot) = self.connected_slot(id) {
                    self.eng.client_print(slot, &usage);
                }
            }
            return Ok(0);
        }

        Ok(1)
    }

    fn native_read_data(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let value_idx = vm.param(params_addr, 1)?;
        let Some(ev) = &self.state.active_event else {
            return Ok(0);
        };
        if value_idx == 0 {
            return Ok(ev.msg_id);
        }
        let Ok(idx) = usize::try_from(value_idx - 1) else {
            return Ok(0);
        };
        let Some(arg) = ev.args.get(idx) else {
            return Ok(0);
        };
        if argc == 1 {
            return Ok(arg.as_int());
        }
        if argc == 2 {
            let out_addr = vm.param(params_addr, 2)?;
            let val = match arg {
                AmxxMsgArg::Angle(f) | AmxxMsgArg::Coord(f) => f.to_bits() as i32,
                _ => arg.as_float().to_bits() as i32,
            };
            vm.write_cell(out_addr, val)?;
            return Ok(arg.as_int());
        }
        let out_addr = vm.param(params_addr, 2)?;
        let max_len = vm.param(params_addr, 3)?.max(0) as usize;
        let s = arg.as_str();
        let written = vm.set_amx_string(out_addr, &s, max_len)?;
        Ok(written as i32)
    }

    fn native_message_begin(
        &mut self,
        vm: &PawnVm,
        params_addr: i32,
        float_origin: bool,
        hooked: bool,
    ) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let dest = vm.param(params_addr, 1)?;
        let msg_id = vm.param(params_addr, 2)?;
        let origin = if argc >= 3 {
            let addr = vm.param(params_addr, 3)?;
            if addr > 0 {
                if float_origin {
                    read_amx_vec3(vm, addr).unwrap_or(Vec3::ZERO)
                } else {
                    let x = vm.read_cell(addr).unwrap_or(0) as f32;
                    let y = vm.read_cell(addr + 4).unwrap_or(0) as f32;
                    let z = vm.read_cell(addr + 8).unwrap_or(0) as f32;
                    Vec3::new(x, y, z)
                }
            } else {
                Vec3::ZERO
            }
        } else {
            Vec3::ZERO
        };
        let player_id = if argc >= 4 {
            vm.param(params_addr, 4)?
        } else {
            0
        };
        self.state.msg_builder = Some(MessageBuilder {
            dest,
            msg_id,
            origin,
            player_id,
            hooked,
            args: Vec::new(),
        });
        Ok(1)
    }

    fn native_write_msg_arg(
        &mut self,
        vm: &PawnVm,
        params_addr: i32,
        arg_type: i32,
    ) -> Result<i32, AmxError> {
        let arg = if arg_type == ARG_STRING {
            AmxxMsgArg::Str(vm.param_string(params_addr, 1)?)
        } else {
            AmxxMsgArg::from_int(arg_type, vm.param(params_addr, 1)?)
        };
        if let Some(b) = &mut self.state.msg_builder {
            b.args.push(arg);
        }
        Ok(1)
    }

    fn native_register_menuid(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let title = vm.param_string(params_addr, 1)?;
        let outside = argc >= 2 && vm.param(params_addr, 2)? != 0;
        if let Some(existing) = self
            .state
            .classic_menu_ids
            .iter()
            .find(|m| m.title == title && (outside || m.plugin_idx == self.plugin_idx))
        {
            return Ok(existing.id);
        }
        let id = (self.state.classic_menu_ids.len() + 1) as i32;
        self.state.classic_menu_ids.push(ClassicMenuId {
            id,
            plugin_idx: self.plugin_idx,
            title,
            outside,
        });
        Ok(id)
    }

    fn native_register_menucmd(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let menu_id = vm.param(params_addr, 1)?;
        let keys = vm.param(params_addr, 2)?;
        let callback = vm.param_string(params_addr, 3)?;
        self.state.classic_menu_cmds.push(ClassicMenuCmd {
            plugin_idx: self.plugin_idx,
            menu_id,
            keys,
            callback,
        });
        Ok(self.state.classic_menu_cmds.len() as i32)
    }

    fn native_show_menu(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let index = vm.param(params_addr, 1)?;
        let keys = vm.param(params_addr, 2)?;
        let text = vm.param_string(params_addr, 3)?;
        let time = if argc >= 4 {
            vm.param(params_addr, 4)?.clamp(-1, 127) as i8
        } else {
            -1
        };
        let title = if argc >= 5 {
            vm.param_string(params_addr, 5)?
        } else {
            String::new()
        };

        let matched_id = self
            .state
            .classic_menu_ids
            .iter()
            .find(|m| {
                (!title.is_empty() && m.title == title)
                    || (!m.title.is_empty() && text.contains(&m.title))
            })
            .map_or(0, |m| m.id);

        let send_to = |eng: &mut cs_engine::EngineApi<'_>, slot: u8, text: &str| {
            let _ = eng.send_usermsg(
                MsgDest::One(slot),
                &CsUserMsg::ShowMenu {
                    keys_bitmask: keys as u16,
                    display_time: time,
                    multipart: false,
                    text: text.to_string(),
                },
            );
        };

        if index == 0 {
            for slot in 0..self.eng.max_clients() {
                if self.eng.is_client_active(slot) || self.state.connected_slots[usize::from(slot)]
                {
                    self.state.active_classic_menus[usize::from(slot)] = Some((matched_id, keys));
                    send_to(self.eng, slot, &text);
                }
            }
            Ok(1)
        } else if let Some(slot) = self.connected_slot(index) {
            self.state.active_classic_menus[usize::from(slot)] = Some((matched_id, keys));
            send_to(self.eng, slot, &text);
            Ok(1)
        } else {
            Ok(0)
        }
    }

    fn native_get_user_menu(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let id = vm.param(params_addr, 1)?;
        let menu_addr = vm.param(params_addr, 2)?;
        let keys_addr = vm.param(params_addr, 3)?;
        let Some(slot) = self.valid_slot(id) else {
            return Ok(0);
        };
        if let Some((mid, keys)) = self.state.active_classic_menus[usize::from(slot)] {
            vm.write_cell(menu_addr, mid)?;
            vm.write_cell(keys_addr, keys)?;
            return Ok(1);
        }
        vm.write_cell(menu_addr, 0)?;
        vm.write_cell(keys_addr, 0)?;
        Ok(0)
    }

    fn native_set_hudmessage(
        &mut self,
        vm: &PawnVm,
        params_addr: i32,
        dhud: bool,
    ) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let r = if argc >= 1 {
            vm.param(params_addr, 1)?
        } else {
            200
        }
        .clamp(0, 255) as u8;
        let g = if argc >= 2 {
            vm.param(params_addr, 2)?
        } else {
            100
        }
        .clamp(0, 255) as u8;
        let b = if argc >= 3 {
            vm.param(params_addr, 3)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let x = if argc >= 4 {
            vm.param_f32(params_addr, 4)?
        } else {
            -1.0
        };
        let y = if argc >= 5 {
            vm.param_f32(params_addr, 5)?
        } else {
            0.35
        };
        let effects = if argc >= 6 {
            vm.param(params_addr, 6)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let fxtime = if argc >= 7 {
            vm.param_f32(params_addr, 7)?
        } else {
            6.0
        };
        let holdtime = if argc >= 8 {
            vm.param_f32(params_addr, 8)?
        } else {
            12.0
        };
        let fadein = if argc >= 9 {
            vm.param_f32(params_addr, 9)?
        } else {
            0.1
        };
        let fadeout = if argc >= 10 {
            vm.param_f32(params_addr, 10)?
        } else {
            0.2
        };
        let channel = if !dhud && argc >= 11 {
            vm.param(params_addr, 11)?.clamp(-1, 4) as i8
        } else {
            -1
        };
        let style = HudMessageStyle {
            r,
            g,
            b,
            x,
            y,
            effects,
            fxtime,
            holdtime,
            fadein,
            fadeout,
            channel,
            dhud,
        };
        if dhud {
            self.state.dhud_style = style;
        } else {
            self.state.hud_style = style;
        }
        Ok(1)
    }

    fn native_show_hudmessage(
        &mut self,
        vm: &PawnVm,
        params_addr: i32,
        dhud: bool,
    ) -> Result<i32, AmxError> {
        let target = vm.param(params_addr, 1)?;
        let style = if dhud {
            self.state.dhud_style
        } else {
            self.state.hud_style
        };
        if target == 0 {
            let max_clients = self.eng.max_clients();
            let mut per_slot = Vec::new();
            {
                let svc = self.state.services.lock();
                for slot in 0..max_clients {
                    if self.eng.is_client_active(slot)
                        || self.state.connected_slots[usize::from(slot)]
                    {
                        let text = vm.format_amx_string_with_lang(
                            params_addr,
                            2,
                            3,
                            Some(slot),
                            Some(&svc.lang),
                        )?;
                        per_slot.push((slot, text));
                    }
                }
            }
            for (slot, text) in per_slot {
                self.hooks
                    .send_hud_message(Some(slot), self.eng, &style, &text);
            }
            Ok(1)
        } else if let Some(slot) = self.connected_slot(target) {
            let text = {
                let svc = self.state.services.lock();
                vm.format_amx_string_with_lang(params_addr, 2, 3, Some(slot), Some(&svc.lang))?
            };
            self.hooks
                .send_hud_message(Some(slot), self.eng, &style, &text);
            Ok(text.len() as i32)
        } else {
            Ok(0)
        }
    }

    fn native_set_rendering(&mut self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let ent = vm.param(params_addr, 1)?;
        let fx = if argc >= 2 {
            vm.param(params_addr, 2)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let r = if argc >= 3 {
            vm.param(params_addr, 3)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let g = if argc >= 4 {
            vm.param(params_addr, 4)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let b = if argc >= 5 {
            vm.param(params_addr, 5)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let mode = if argc >= 6 {
            vm.param(params_addr, 6)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let amount = if argc >= 7 {
            vm.param(params_addr, 7)?
        } else {
            0
        }
        .clamp(0, 255) as u8;
        let Some(eid) = self.resolve_edict(ent) else {
            return Ok(0);
        };
        let Some(vars) = self.eng.ent_mut(eid) else {
            return Ok(0);
        };
        vars.renderfx = fx;
        vars.rendercolor = [r, g, b];
        vars.rendermode = mode;
        vars.renderamt = amount;
        Ok(1)
    }

    fn native_get_rendering(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let ent = vm.param(params_addr, 1)?;
        let Some(eid) = self.resolve_edict(ent) else {
            return Ok(0);
        };
        let Some(v) = self.eng.ent(eid) else {
            return Ok(0);
        };
        if argc >= 2 {
            vm.write_cell(vm.param(params_addr, 2)?, i32::from(v.renderfx))?;
        }
        if argc >= 3 {
            vm.write_cell(vm.param(params_addr, 3)?, i32::from(v.rendercolor[0]))?;
        }
        if argc >= 4 {
            vm.write_cell(vm.param(params_addr, 4)?, i32::from(v.rendercolor[1]))?;
        }
        if argc >= 5 {
            vm.write_cell(vm.param(params_addr, 5)?, i32::from(v.rendercolor[2]))?;
        }
        if argc >= 6 {
            vm.write_cell(vm.param(params_addr, 6)?, i32::from(v.rendermode))?;
        }
        if argc >= 7 {
            vm.write_cell(vm.param(params_addr, 7)?, i32::from(v.renderamt))?;
        }
        Ok(1)
    }

    fn native_find_ent_by_owner(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let start = vm.param(params_addr, 1)?;
        let cls = vm.param_string(params_addr, 2)?;
        let owner = vm.param(params_addr, 3)?;

        // Check player-held weapon inventory first when searching for `weapon_*` owned by a player.
        if let Some(slot) = self.valid_slot(owner) {
            let wid = weapon_name_to_csw(&cls);
            if wid > 0 {
                let synth = encode_weapon_ent(slot, wid as u8);
                if synth > start && self.hooks.get_weapon_clip(slot, wid as u8) >= 0 {
                    return Ok(synth);
                }
            }
        }

        let min_idx = if start < 0 {
            0u16
        } else {
            (start as u16).saturating_add(1)
        };
        let mut ids = self.eng.entity_ids();
        ids.sort_by_key(|id| id.index);
        for id in ids {
            if id.index < min_idx {
                continue;
            }
            if let Some(v) = self.eng.ent(id)
                && (cls.is_empty() || v.classname == cls)
                && v.owner.is_some_and(|o| i32::from(o.index) == owner)
            {
                return Ok(i32::from(id.index));
            }
        }
        Ok(0)
    }

    fn native_find_sphere_class(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let around = vm.param(params_addr, 1)?;
        let cls = vm.param_string(params_addr, 2)?;
        let radius = vm.param_f32(params_addr, 3)?.max(0.0);
        let list_addr = vm.param(params_addr, 4)?;
        let max_ents = vm.param(params_addr, 5)?.max(0) as usize;
        let origin = if around > 0 {
            self.resolve_edict(around)
                .and_then(|e| self.eng.ent(e))
                .map_or(Vec3::ZERO, |v| v.origin)
        } else if argc >= 6 {
            read_amx_vec3(vm, vm.param(params_addr, 6)?)?
        } else {
            Vec3::ZERO
        };

        let mut ids = self.eng.entities_in_sphere(origin, radius);
        ids.sort_by_key(|id| id.index);
        let mut written = 0usize;
        for id in ids {
            if written >= max_ents {
                break;
            }
            if let Some(v) = self.eng.ent(id)
                && (cls.is_empty() || v.classname == cls)
            {
                vm.write_cell(list_addr + (written as i32) * 4, i32::from(id.index))?;
                written += 1;
            }
        }
        Ok(written as i32)
    }

    fn native_find_player(&self, vm: &PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let flags = vm.param_string(params_addr, 1)?;
        let by_name = flags.contains('a');
        let by_partial = flags.contains('b');
        let by_auth = flags.contains('c');
        let by_ip = flags.contains('d');
        let by_userid = flags.contains('k');
        let skip_dead = flags.contains('h');
        let skip_alive = flags.contains('i');
        let case_insensitive = flags.contains('l');

        let needle_str = if argc >= 2 && !by_userid {
            vm.param_string(params_addr, 2)?
        } else {
            String::new()
        };
        let needle_int = if argc >= 2 && by_userid {
            vm.param(params_addr, 2)?
        } else {
            0
        };

        for slot in 0..self.eng.max_clients() {
            if !(self.eng.is_client_active(slot) || self.state.connected_slots[usize::from(slot)]) {
                continue;
            }
            let alive = self
                .eng
                .ent(self.eng.client_edict(slot))
                .is_some_and(|v| v.deadflag == 0 && v.health > 0.0);
            if skip_dead && !alive {
                continue;
            }
            if skip_alive && alive {
                continue;
            }
            let matched = if by_userid {
                self.eng.client_userid(slot) == needle_int
            } else if by_auth {
                self.eng.client_auth_id(slot) == needle_str
            } else if by_ip {
                self.eng.client_ip(slot) == needle_str
                    || self.eng.client_ip_port(slot) == needle_str
            } else if by_name {
                let n = self.eng.client_key(slot, "name").unwrap_or("");
                if case_insensitive {
                    n.eq_ignore_ascii_case(&needle_str)
                } else {
                    n == needle_str
                }
            } else if by_partial {
                let n = self.eng.client_key(slot, "name").unwrap_or("");
                if case_insensitive {
                    n.to_ascii_lowercase()
                        .contains(&needle_str.to_ascii_lowercase())
                } else {
                    n.contains(&needle_str)
                }
            } else {
                true
            };
            if matched {
                return Ok(i32::from(slot) + 1);
            }
        }
        Ok(0)
    }

    fn native_parse(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let text = vm.param_string(params_addr, 1)?;
        let mut tokens = Vec::new();
        let mut chars = text.chars().peekable();
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                chars.next();
                continue;
            }
            if ch == '"' {
                chars.next();
                let mut tok = String::new();
                for c in chars.by_ref() {
                    if c == '"' {
                        break;
                    }
                    tok.push(c);
                }
                tokens.push(tok);
            } else {
                let mut tok = String::new();
                while let Some(&c) = chars.peek() {
                    if c.is_whitespace() {
                        break;
                    }
                    tok.push(c);
                    chars.next();
                }
                tokens.push(tok);
            }
        }
        let mut count = 0i32;
        let mut param = 2usize;
        let mut tok_idx = 0usize;
        while param < argc && tok_idx < tokens.len() {
            let out_addr = vm.param(params_addr, param)?;
            let max_len = vm.param(params_addr, param + 1)?.max(0) as usize;
            vm.set_amx_string(out_addr, &tokens[tok_idx], max_len)?;
            count += 1;
            param += 2;
            tok_idx += 1;
        }
        Ok(count)
    }

    fn native_strbreak(&self, vm: &mut PawnVm, params_addr: i32) -> Result<i32, AmxError> {
        let text = vm.param_string(params_addr, 1)?;
        let left_addr = vm.param(params_addr, 2)?;
        let left_len = vm.param(params_addr, 3)?.max(0) as usize;
        let right_addr = vm.param(params_addr, 4)?;
        let right_len = vm.param(params_addr, 5)?.max(0) as usize;

        let trimmed = text.trim_start();
        if trimmed.is_empty() {
            vm.set_amx_string(left_addr, "", left_len)?;
            vm.set_amx_string(right_addr, "", right_len)?;
            return Ok(-1);
        }
        let (left, right) = if let Some(after_quote) = trimmed.strip_prefix('"') {
            if let Some(end) = after_quote.find('"') {
                (&after_quote[..end], after_quote[end + 1..].trim_start())
            } else {
                (after_quote, "")
            }
        } else if let Some(sp) = trimmed.find(char::is_whitespace) {
            (&trimmed[..sp], trimmed[sp..].trim_start())
        } else {
            (trimmed, "")
        };
        vm.set_amx_string(left_addr, left, left_len)?;
        vm.set_amx_string(right_addr, right, right_len)?;
        Ok(0)
    }

    fn native_register_ham_from_entity(
        &mut self,
        vm: &mut PawnVm,
        params_addr: i32,
    ) -> Result<i32, AmxError> {
        let argc = vm.param_count(params_addr)?;
        let func_id = vm.param(params_addr, 1)?;
        let ent_idx = vm.param(params_addr, 2)?;
        let callback = vm.param_string(params_addr, 3)?;
        let post = argc >= 4 && vm.param(params_addr, 4)? != 0;
        let classname = self
            .resolve_edict(ent_idx)
            .and_then(|e| self.eng.ent(e))
            .map(|v| v.classname.clone())
            .unwrap_or_else(|| "player".to_string());
        Ok(self.register_ham_hook_inner(func_id, classname, callback, post))
    }
}
