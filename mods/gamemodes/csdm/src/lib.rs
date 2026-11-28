//! Counter-Strike Deathmatch (`csdm`) server mod — Rust -> WASM (`side = "both"`).
//!
//! Features:
//! - Instant respawn (`1.5 s` timer) at spawn points with `2.0 s` `GlowShell` spawn protection
//! - Paginated `/guns` / `guns` weapon menu with `"Remember selection"` persisted per player
//! - Floor weapon cleanup on death and `csdm_hud` killstreak packets for the VGUI2 client HUD.

use std::sync::{Mutex, OnceLock};

use cs_mod_sdk::{
    ArmorKind, HookAction, HookId, HookPhase, HostBridge, MENU_EXIT, PaginatedMenu, Player,
    TeamKind, cs_mod_init,
};

cs_mod_sdk::cs16_wasm_host_bridge!();

const LANG_TOML: &str = include_str!("../lang.toml");
const CB_GUNS_MENU: i32 = 1;
const TIMER_RESPAWN: i32 = 10;
const TIMER_UNPROTECT: i32 = 11;
const TIMER_WELCOME: i32 = 12;
const TIMER_CLEANUP_WEAPONS: i32 = 13;

const PRIMARY_GUNS: [(&str, &str); 6] = [
    ("AK-47 Kalashnikov", "weapon_ak47"),
    ("M4A1 Carbine", "weapon_m4a1"),
    ("AWP Magnum Sniper", "weapon_awp"),
    ("FAMAS Clarion", "weapon_famas"),
    ("Galil Defender", "weapon_galil"),
    ("MP5 Navy", "weapon_mp5navy"),
];

#[derive(Default)]
struct CsdmState {
    protected_until_ms: [i64; 32],
    remembered_weapon: [Option<String>; 32],
    remember_enabled: [bool; 32],
    loaded_ident: [Option<String>; 32],
    streaks: [u8; 32],
}

static STATE: OnceLock<Mutex<CsdmState>> = OnceLock::new();

fn state() -> &'static Mutex<CsdmState> {
    STATE.get_or_init(|| Mutex::new(CsdmState::default()))
}

fn sanitize_ident(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect()
}

fn player_ident(host: &impl HostBridge, slot: u8) -> String {
    let p = Player::new(slot);
    let sid = sanitize_ident(&p.steamid(host));
    if !sid.is_empty() {
        return sid;
    }
    let name = sanitize_ident(&p.name(host));
    if !name.is_empty() {
        return format!("name_{name}");
    }
    format!("slot_{slot}")
}

fn pref_storage_key(ident: &str) -> String {
    format!("csdm_pref_{ident}")
}

fn hydrate_slot_pref(host: &impl HostBridge, slot: u8) -> (bool, Option<String>) {
    let ident = player_ident(host, slot);
    let idx = usize::from(slot);
    {
        let st = state().lock().unwrap_or_else(|e| e.into_inner());
        if st.loaded_ident[idx].as_deref() == Some(ident.as_str()) {
            return (st.remember_enabled[idx], st.remembered_weapon[idx].clone());
        }
    }
    let (remember, weapon) = match host.storage_get(&pref_storage_key(&ident)) {
        Some(raw) => {
            if let Some((flag, wep)) = raw.split_once(',') {
                let rem = flag.trim() == "1";
                let w = wep.trim();
                let wep_opt = if w.starts_with("weapon_") {
                    Some(w.to_string())
                } else {
                    None
                };
                (rem, wep_opt)
            } else if raw.starts_with("weapon_") {
                (false, Some(raw))
            } else {
                (false, None)
            }
        }
        None => (false, None),
    };
    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
    st.loaded_ident[idx] = Some(ident);
    st.remember_enabled[idx] = remember;
    st.remembered_weapon[idx] = weapon.clone();
    (remember, weapon)
}

fn persist_slot_pref(host: &mut impl HostBridge, slot: u8) {
    let ident = player_ident(host, slot);
    let idx = usize::from(slot);
    let (remember, weapon) = {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.loaded_ident[idx] = Some(ident.clone());
        (st.remember_enabled[idx], st.remembered_weapon[idx].clone())
    };
    let payload = format!("{},{}", u8::from(remember), weapon.as_deref().unwrap_or(""));
    host.storage_set(&pref_storage_key(&ident), &payload);
}

fn cleanup_weaponboxes(host: &mut impl HostBridge) {
    let start_idx = u16::from(host.player_max_clients()).saturating_add(1);
    let scan_end = (host.ent_count().max(0) as u16)
        .saturating_add(64)
        .clamp(start_idx, 512);
    for idx in start_idx..=scan_end {
        if let Some(cls) = host.ent_classname(idx)
            && cls.eq_ignore_ascii_case("weaponbox")
        {
            host.ent_remove(idx);
        }
    }
}

fn equip_loadout(host: &mut impl HostBridge, slot: u8, primary: &str) {
    let p = Player::new(slot);
    p.strip_weapons(host);
    p.give_item(host, "weapon_knife");
    p.give_item(host, primary);
    p.give_item(host, "weapon_deagle");
    p.set_armor(host, 100, ArmorKind::VestHelm);
    let label = primary
        .strip_prefix("weapon_")
        .unwrap_or(primary)
        .to_ascii_uppercase();
    p.say_tr(host, "CSDM_EQUIPPED", &[("weapon", &label)]);
}

fn open_guns_menu(host: &mut impl HostBridge, slot: u8) {
    let p = Player::new(slot);
    let title = format!("\\y{}\\w", p.tr(host, "CSDM_GUNS_TITLE", &[]));
    let rem_lbl = p.tr(host, "CSDM_REMEMBER", &[]);
    let remember = state()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remember_enabled[usize::from(slot)];
    let mut menu = PaginatedMenu::new(title, CB_GUNS_MENU).per_page(7);
    for (label, item) in PRIMARY_GUNS {
        menu = menu.item(label, item);
    }
    let rem_tag = if remember {
        "\\y[ON]\\w"
    } else {
        "\\d[OFF]\\w"
    };
    menu = menu.item(format!("{rem_lbl} \\R{rem_tag}"), "__toggle_remember__");
    menu.display_to(host, slot, 0, 20);
}

fn apply_spawn_protection(host: &mut impl HostBridge, slot: u8) {
    let now = host.time_ms();
    let p = Player::new(slot);
    {
        let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
        st.protected_until_ms[usize::from(slot)] = now + 2000;
    }
    let rgb = match p.team(host) {
        TeamKind::Terrorist => [255, 72, 72],
        _ => [96, 176, 255],
    };
    p.set_glow(host, rgb, 20);
    host.timer_after(2000, TIMER_UNPROTECT, i32::from(slot));
    let msg = p.tr(host, "CSDM_RESPAWN", &[]);
    p.center_print(host, &msg);
}

fn send_hud_state(host: &mut impl HostBridge, slot: u8, streak: u8, protected: bool) {
    let payload = [streak, u8::from(protected)];
    host.send_custom_usermsg(Some(slot), "csdm_hud", &payload);
}

#[cs_mod_init]
pub fn init_mod(host: &mut impl HostBridge) -> i32 {
    host.lang_load_toml(LANG_TOML);
    host.hook_register(HookId::ClientPutInServer, HookPhase::Post, 0);
    host.hook_register(HookId::ClientDisconnect, HookPhase::Post, 0);
    host.hook_register(HookId::PlayerSpawn, HookPhase::Post, 0);
    host.hook_register(HookId::PlayerTakeDamage, HookPhase::Pre, 0);
    host.hook_register(HookId::PlayerKilled, HookPhase::Post, 0);
    host.hook_register(HookId::PlayerSay, HookPhase::Pre, 0);
    host.hook_register(HookId::ClientCommand, HookPhase::Pre, 0);
    host.register_command("guns");
    host.register_command("dm_respawn");
    host.timer_repeat(5000, TIMER_CLEANUP_WEAPONS, 0);
    0
}

pub fn dispatch_hook(host: &mut impl HostBridge, hook: HookId, phase: HookPhase) -> HookAction {
    match (hook, phase) {
        (HookId::ClientPutInServer, HookPhase::Post) | (HookId::PlayerSpawn, HookPhase::Post) => {
            let slot = host.hook_arg_i32(0).clamp(0, 31) as u8;
            if hook == HookId::ClientPutInServer {
                {
                    let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
                    let i = usize::from(slot);
                    st.streaks[i] = 0;
                    st.loaded_ident[i] = None;
                }
                host.timer_after(30, TIMER_WELCOME, i32::from(slot));
            }
            let (remember, saved) = hydrate_slot_pref(host, slot);
            apply_spawn_protection(host, slot);
            let streak =
                state().lock().unwrap_or_else(|e| e.into_inner()).streaks[usize::from(slot)];
            send_hud_state(host, slot, streak, true);
            if remember && let Some(ref wep) = saved {
                equip_loadout(host, slot, wep);
            } else if hook == HookId::PlayerSpawn {
                open_guns_menu(host, slot);
            }
            if hook == HookId::PlayerSpawn {
                cleanup_weaponboxes(host);
            }
            HookAction::Continue
        }
        (HookId::ClientDisconnect, HookPhase::Post) => {
            let slot = host.hook_arg_i32(0).clamp(0, 31) as usize;
            let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
            st.protected_until_ms[slot] = 0;
            st.remembered_weapon[slot] = None;
            st.remember_enabled[slot] = false;
            st.loaded_ident[slot] = None;
            st.streaks[slot] = 0;
            HookAction::Continue
        }
        (HookId::PlayerTakeDamage, HookPhase::Pre) => {
            let victim = host.hook_arg_i32(0).clamp(0, 31) as usize;
            let now = host.time_ms();
            let until = state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .protected_until_ms[victim];
            if now < until {
                return HookAction::Supercede;
            }
            HookAction::Continue
        }
        (HookId::PlayerKilled, HookPhase::Post) => {
            let victim = host.hook_arg_i32(0).clamp(0, 31) as u8;
            let killer = host.hook_arg_i32(1);
            {
                let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
                st.streaks[usize::from(victim)] = 0;
                if killer >= 0 && killer != i32::from(victim) {
                    let ks = killer.clamp(0, 31) as u8;
                    st.streaks[usize::from(ks)] = st.streaks[usize::from(ks)].saturating_add(1);
                    let s_val = st.streaks[usize::from(ks)];
                    drop(st);
                    send_hud_state(host, ks, s_val, false);
                }
            }
            send_hud_state(host, victim, 0, false);
            cleanup_weaponboxes(host);
            host.timer_after(250, TIMER_CLEANUP_WEAPONS, 0);
            host.timer_after(1500, TIMER_RESPAWN, i32::from(victim));
            HookAction::Continue
        }
        (HookId::ClientCommand, HookPhase::Pre) => {
            let slot = host.hook_arg_i32(0).clamp(0, 31) as u8;
            let cmd = host
                .hook_arg_str(0)
                .unwrap_or_default()
                .to_ascii_lowercase();
            match cmd.as_str() {
                "guns" => {
                    let _ = hydrate_slot_pref(host, slot);
                    state()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remember_enabled[usize::from(slot)] = false;
                    persist_slot_pref(host, slot);
                    open_guns_menu(host, slot);
                    HookAction::Handled
                }
                "dm_respawn" => {
                    Player::new(slot).respawn(host);
                    apply_spawn_protection(host, slot);
                    HookAction::Handled
                }
                _ => HookAction::Continue,
            }
        }
        (HookId::PlayerSay, HookPhase::Pre) => {
            let slot = host.hook_arg_i32(0).clamp(0, 31) as u8;
            let msg = host.hook_arg_str(0).unwrap_or_default();
            let tok = msg.trim().split_whitespace().next().unwrap_or("");
            if tok.eq_ignore_ascii_case("guns") || tok.eq_ignore_ascii_case("/guns") {
                let _ = hydrate_slot_pref(host, slot);
                state()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remember_enabled[usize::from(slot)] = false;
                persist_slot_pref(host, slot);
                open_guns_menu(host, slot);
                return HookAction::Supercede;
            }
            HookAction::Continue
        }
        _ => HookAction::Continue,
    }
}

pub fn dispatch_timer(host: &mut impl HostBridge, cb_id: i32, arg: i32) -> HookAction {
    let slot = arg.clamp(0, 31) as u8;
    match cb_id {
        TIMER_RESPAWN => {
            if host.player_is_active(slot) {
                Player::new(slot).respawn(host);
            }
        }
        TIMER_UNPROTECT => {
            let streak = {
                let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
                st.protected_until_ms[usize::from(slot)] = 0;
                st.streaks[usize::from(slot)]
            };
            if host.player_is_active(slot) {
                Player::new(slot).clear_rendering(host);
                send_hud_state(host, slot, streak, false);
            }
        }
        TIMER_WELCOME => {
            if host.player_is_active(slot) {
                let p = Player::new(slot);
                let msg = p.tr(host, "CSDM_RESPAWN", &[]);
                p.center_print(host, &msg);
            }
        }
        TIMER_CLEANUP_WEAPONS => {
            cleanup_weaponboxes(host);
        }
        _ => {}
    }
    HookAction::Continue
}

pub fn dispatch_menu(
    host: &mut impl HostBridge,
    cb_id: i32,
    slot: u8,
    _menu_id: u32,
    item_index: i32,
) -> HookAction {
    if cb_id != CB_GUNS_MENU || item_index == MENU_EXIT {
        return HookAction::Handled;
    }
    let _ = hydrate_slot_pref(host, slot);
    let info = host.hook_arg_str(0).unwrap_or_default();
    let idx = usize::from(slot);
    if info == "__toggle_remember__" {
        {
            let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
            st.remember_enabled[idx] = !st.remember_enabled[idx];
        }
        persist_slot_pref(host, slot);
        open_guns_menu(host, slot);
        return HookAction::Handled;
    }
    if info.starts_with("weapon_") {
        {
            let mut st = state().lock().unwrap_or_else(|e| e.into_inner());
            st.remembered_weapon[idx] = Some(info.clone());
        }
        persist_slot_pref(host, slot);
        equip_loadout(host, slot, &info);
    }
    HookAction::Handled
}

cs_mod_sdk::cs16_wasm_exports! {
    init: init_mod,
    hook: dispatch_hook,
    timer: dispatch_timer,
    menu: dispatch_menu,
}
