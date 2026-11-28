//! `CVoiceGameMgr` (`game_shared/voice_gamemgr.cpp`, retail `mp.dll` 10210: `ClientCommand`
//! `0x100BD810`, `Init` `0x100BDA90`, `UpdateMasks` `0x100BDBE0`, the helper's
//! `CanPlayerHearPlayer` `0x10085220`; read 2026-11-28): the `vban` / `VModEnable` client
//! commands, the `ReqState` request and the `VoiceMask` message that tells a client whom it can
//! hear and whom it has banned.

use cs_engine::{EngineApi, MsgDest};

use crate::GameState;
use crate::menus::atoi;
use crate::messages;
use crate::observer;

/// `VOICE_MAX_PLAYERS` (one dword of masks).
const MAX_PLAYERS: usize = 32;
/// `UPDATE_INTERVAL`: the masks are recomputed this often.
const UPDATE_INTERVAL: f64 = 0.3;

/// The voice manager's state (`g_PlayerBanMasks`, `g_PlayerModEnable`, `g_bWantModEnable`,
/// `g_SentGameRulesMasks`, `g_SentBanMasks`).
#[derive(Debug, Clone)]
pub struct VoiceMgr {
    last_update: f64,
    /// `g_PlayerBanMasks`: the senders each client has banned (`vban`).
    ban_masks: [u32; MAX_PLAYERS],
    /// `g_PlayerModEnable`: the client's `VModEnable` answer, one bit per slot.
    mod_enable: u32,
    /// `g_bWantModEnable`: the client has not yet answered `ReqState`, one bit per slot.
    want_mod_enable: u32,
    sent_rules: [u32; MAX_PLAYERS],
    sent_ban: [u32; MAX_PLAYERS],
}

impl Default for VoiceMgr {
    fn default() -> Self {
        Self {
            last_update: 0.0,
            ban_masks: [0; MAX_PLAYERS],
            mod_enable: 0,
            want_mod_enable: u32::MAX,
            sent_rules: [0; MAX_PLAYERS],
            sent_ban: [0; MAX_PLAYERS],
        }
    }
}

impl VoiceMgr {
    /// The senders `slot` banned.
    pub fn ban_mask(&self, slot: u8) -> u32 {
        self.ban_masks.get(usize::from(slot)).copied().unwrap_or(0)
    }

    /// Whether the client of `slot` answered `VModEnable 1`.
    pub fn mod_enabled(&self, slot: u8) -> bool {
        u32::from(slot) < 32 && self.mod_enable & (1 << slot) != 0
    }
}

/// `sscanf(arg, "%x", &mask)`: optional `0x`, then hex digits; a mask that does not parse stays 0.
fn scan_hex(arg: &str) -> u32 {
    let s = arg.trim_start();
    let s = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    let digits: String = s.chars().take_while(char::is_ascii_hexdigit).collect();
    u64::from_str_radix(&digits, 16).map_or(0, |v| v as u32)
}

/// `CVoiceGameMgr::ClientCommand`: `vban <mask>` and `VModEnable <0|1>`. `true` when the
/// command was one of them.
pub(crate) fn client_command(g: &mut GameState, slot: u8, argv: &[String]) -> bool {
    let Some(cmd) = argv.first() else {
        return false;
    };
    let index = usize::from(slot);
    if index >= MAX_PLAYERS {
        return false;
    }
    if cmd.eq_ignore_ascii_case("vban") && argv.len() >= 2 {
        // Only the first argument is a mask dword: "invalid index" for a further one.
        g.voice.ban_masks[index] = scan_hex(&argv[1]);
        return true;
    }
    if cmd.eq_ignore_ascii_case("VModEnable") && argv.len() >= 2 {
        if atoi(&argv[1]) != 0 {
            g.voice.mod_enable |= 1 << index;
        } else {
            g.voice.mod_enable &= !(1 << index);
        }
        g.voice.want_mod_enable &= !(1 << index);
        return true;
    }
    false
}

/// `CVoiceGameMgr::ClientConnected`: what is sent to the client and what it answered starts
/// over.
pub(crate) fn client_connected(g: &mut GameState, slot: u8) {
    let index = usize::from(slot);
    if index < MAX_PLAYERS {
        g.voice.want_mod_enable |= 1 << index;
        g.voice.sent_rules[index] = 0;
        g.voice.sent_ban[index] = 0;
    }
}

/// The helper's `CanPlayerHearPlayer(listener, talker)` of `CHalfLifeMultiplay`: a talker of the
/// listener's own team; a living listener hears only the living (a dead one, or an observer,
/// hears the whole team).
fn can_hear(g: &GameState, eng: &EngineApi<'_>, listener: u8, talker: u8) -> bool {
    let (Some(l), Some(t)) = (
        g.players
            .get(usize::from(listener))
            .and_then(Option::as_ref),
        g.players.get(usize::from(talker)).and_then(Option::as_ref),
    ) else {
        return false;
    };
    if l.team != t.team {
        return false;
    }
    if observer::mode_of(eng, listener) == observer::OBS_NONE && l.alive {
        return t.alive;
    }
    true
}

/// `CVoiceGameMgr::Update` / `UpdateMasks`: every 0.3 s each player is asked for its
/// `VModEnable` until it answers, and told its audible and banned masks whenever they change.
pub(crate) fn update(g: &mut GameState, eng: &mut EngineApi<'_>) {
    let now = eng.time();
    if now - g.voice.last_update < UPDATE_INTERVAL {
        return;
    }
    g.voice.last_update = now;
    let all_talk = eng.cvar_f32("sv_alltalk") != 0.0;
    for client in 0..g.players.len().min(MAX_PLAYERS) {
        if g.players[client].is_none() {
            continue;
        }
        let client_slot = client as u8;
        if g.voice.want_mod_enable & (1 << client) != 0 {
            messages::send_raw(eng, MsgDest::One(client_slot), "ReqState", &[]);
        }
        let mut rules = 0u32;
        if g.voice.mod_enable & (1 << client) != 0 {
            for other in 0..g.players.len().min(MAX_PLAYERS) {
                if g.players[other].is_some()
                    && (all_talk || can_hear(g, eng, client_slot, other as u8))
                {
                    rules |= 1 << other;
                }
            }
        }
        let ban = g.voice.ban_masks[client];
        if rules != g.voice.sent_rules[client] || ban != g.voice.sent_ban[client] {
            g.voice.sent_rules[client] = rules;
            g.voice.sent_ban[client] = ban;
            let mut payload = [0u8; 8];
            payload[..4].copy_from_slice(&rules.to_le_bytes());
            payload[4..].copy_from_slice(&ban.to_le_bytes());
            messages::send_raw(eng, MsgDest::One(client_slot), "VoiceMask", &payload);
        }
    }
}
