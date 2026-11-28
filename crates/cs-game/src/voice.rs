//! The voice manager of the game, `CVoiceGameMgr` (`game_shared/voice_gamemgr.cpp`) with the
//! Counter-Strike rules of `CVoiceGameMgrHelper::CanPlayerHearPlayer`, as the retail `mp.dll`
//! (build 10210) has them: `Init` `0x100BDA90`, `ClientConnected` `0x100BD9E0`, `ClientCommand`
//! `0x100BD810`, `Update` `0x100BDBB0`, `UpdateMasks` `0x100BDBE0` and the helper's
//! `CanPlayerHearPlayer` `0x10085220`, read 2026-11-28 in IDA.
//!
//! The engine relays a client's voice only to the clients whose listening bit the game set with
//! `pfnVoice_SetClientListening` (`SV_ParseVoiceData`); this module is where the game decides:
//!
//! - `sv_alltalk` (any value but 0): everybody hears everybody;
//! - otherwise a player hears the players of its own team only. A player that is not an
//!   observer (`pev->iuser1` 0) and alive hears the living only; one that is dead and not an
//!   observer hears the dead and the living; an observer (`iuser1` not 0) hears the whole team;
//! - the listener's own `vban` mask removes the players it muted;
//! - a client hears nobody until it told the game its `voice_modenable` with `VModEnable 1`,
//!   which the game asks for with `ReqState` until it is answered.
//!
//! The masks are worked out every 0.3 seconds of server time (`Update`, at the start of the
//! rules' `Think`) and sent to the client that changed as `VoiceMask` (what it can hear and what
//! it banned). There is no `sv_spectalk` here: the retail `mp.dll` has no such cvar (its
//! strings hold `sv_alltalk` and nothing else of the kind).

use cs_engine::{EngineApi, MsgDest};

use crate::GameState;
use crate::messages;
use crate::player::MAX_PLAYERS;

/// `CVoiceGameMgr::Update`'s interval: the masks are worked out once the frame times add up to
/// this many seconds.
const UPDATE_INTERVAL: f64 = 0.3;

/// The voice manager's state: the engine arrays of `g_PlayerModEnable`, `g_BanMasks` and
/// the like are per slot, one bit each.
#[derive(Debug, Clone)]
pub(crate) struct VoiceMgr {
    /// `m_UpdateInterval`.
    update_interval: f64,
    /// `g_bWantModEnable`: the game still wants the client's `VModEnable` answer.
    want_mod_enable: u32,
    /// `g_PlayerModEnable`: the client said `VModEnable 1`.
    mod_enable: u32,
    /// `m_BanMasks`: the players each client muted with `vban`.
    ban_masks: [u32; MAX_PLAYERS],
    /// `m_ClientGameRulesMask` and `m_ClientBanMask`: what each client was last told.
    client_rules_masks: [u32; MAX_PLAYERS],
    client_ban_masks: [u32; MAX_PLAYERS],
}

impl Default for VoiceMgr {
    fn default() -> Self {
        Self {
            update_interval: 0.0,
            want_mod_enable: 0,
            mod_enable: 0,
            ban_masks: [0; MAX_PLAYERS],
            client_rules_masks: [0; MAX_PLAYERS],
            client_ban_masks: [0; MAX_PLAYERS],
        }
    }
}

/// `CVoiceGameMgr::ClientConnected`: the game asks the new client for its `VModEnable` and
/// forgets what it last told the slot. (Neither the ban mask nor the mod-enable bit of the
/// slot's earlier player is cleared, as in the original.)
pub(crate) fn client_connected(g: &mut GameState, slot: u8) {
    let i = usize::from(slot);
    if i >= MAX_PLAYERS {
        return;
    }
    g.voice.want_mod_enable |= 1 << i;
    g.voice.client_rules_masks[i] = 0;
    g.voice.client_ban_masks[i] = 0;
}

/// `CVoiceGameMgr::ClientCommand`: `vban <hexmask>` and `VModEnable <0|1>` of a client. `true`
/// when the command is the voice manager's (even one it refuses), so the game goes no further.
pub(crate) fn client_command(
    g: &mut GameState,
    eng: &EngineApi<'_>,
    slot: u8,
    argv: &[String],
) -> bool {
    let Some(cmd) = argv.first() else {
        return false;
    };
    let is_vban = cmd.eq_ignore_ascii_case("vban");
    let is_mod_enable = cmd.eq_ignore_ascii_case("VModEnable");
    if !(is_vban || is_mod_enable) || argv.len() < 2 {
        return false;
    }
    let i = usize::from(slot);
    if i >= MAX_PLAYERS || slot >= eng.max_clients() {
        // "cmd %s from invalid client".
        return true;
    }
    if is_vban {
        // `sscanf(CMD_ARGV(i), "%x", &mask)` for every argument; only the first is a valid
        // index of the one-dword mask, the others are reported and dropped.
        g.voice.ban_masks[i] = parse_hex_prefix(&argv[1]);
        return true;
    }
    let enabled = atoi(&argv[1]) != 0;
    if enabled {
        g.voice.mod_enable |= 1 << i;
    } else {
        g.voice.mod_enable &= !(1 << i);
    }
    g.voice.want_mod_enable &= !(1 << i);
    true
}

/// C's `%x` on the start of `text`: leading white space, an optional `0x`, the hex digits;
/// 0 when there are none. Overflow wraps (`sscanf` into an `unsigned`).
fn parse_hex_prefix(text: &str) -> u32 {
    let t = text.trim_start();
    let t = t
        .strip_prefix("0x")
        .or_else(|| t.strip_prefix("0X"))
        .unwrap_or(t);
    t.chars()
        .map_while(|c| c.to_digit(16))
        .fold(0u32, |n, d| n.wrapping_mul(16).wrapping_add(d))
}

/// C's `atoi`: the leading integer of `text`, 0 when there is none.
fn atoi(text: &str) -> i32 {
    let t = text.trim_start();
    let (neg, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let n = digits
        .chars()
        .map_while(|c| c.to_digit(10))
        .fold(0i32, |n, d| n.wrapping_mul(10).wrapping_add(d as i32));
    if neg { n.wrapping_neg() } else { n }
}

/// `CVoiceGameMgr::Update`, from the start of the rules' `Think`.
pub(crate) fn update(g: &mut GameState, eng: &mut EngineApi<'_>, frametime: f32) {
    g.voice.update_interval += f64::from(frametime);
    if g.voice.update_interval >= UPDATE_INTERVAL {
        update_masks(g, eng);
    }
}

/// `CVoiceGameMgr::UpdateMasks`.
fn update_masks(g: &mut GameState, eng: &mut EngineApi<'_>) {
    g.voice.update_interval = 0.0;
    let all_talk = eng.cvar_f32("sv_alltalk") != 0.0;
    let players = usize::from(eng.max_clients()).min(MAX_PLAYERS);
    for listener in 0..players {
        if g.players[listener].is_none() {
            continue;
        }
        let bit = 1u32 << listener;
        let slot = listener as u8;
        // The client's `VModEnable` is asked for until it answers.
        if g.voice.want_mod_enable & bit != 0 {
            messages::send_raw(eng, MsgDest::One(slot), "ReqState", &[]);
        }
        // Who it can hear by the rules of the game.
        let mut rules_mask = 0u32;
        if g.voice.mod_enable & bit != 0 {
            for talker in 0..players {
                if g.players[talker].is_some()
                    && (all_talk || can_player_hear_player(g, eng, listener, talker))
                {
                    rules_mask |= 1 << talker;
                }
            }
        }
        // The client is told when either mask changed.
        let ban_mask = g.voice.ban_masks[listener];
        if rules_mask != g.voice.client_rules_masks[listener]
            || ban_mask != g.voice.client_ban_masks[listener]
        {
            g.voice.client_rules_masks[listener] = rules_mask;
            g.voice.client_ban_masks[listener] = ban_mask;
            let mut payload = [0u8; 8];
            payload[..4].copy_from_slice(&rules_mask.to_le_bytes());
            payload[4..].copy_from_slice(&ban_mask.to_le_bytes());
            messages::send_raw(eng, MsgDest::One(slot), "VoiceMask", &payload);
        }
        // And the engine is told who the client listens to.
        for talker in 0..players {
            let hears = rules_mask & (1 << talker) != 0 && ban_mask & (1 << talker) == 0;
            eng.voice_set_client_listening(slot, talker as u8, hears);
        }
    }
}

/// `CVoiceGameMgrHelper::CanPlayerHearPlayer` of Counter-Strike (`mp.dll` `0x10085220`).
pub(crate) fn can_player_hear_player(
    g: &GameState,
    eng: &EngineApi<'_>,
    listener: usize,
    talker: usize,
) -> bool {
    let (Some(l), Some(t)) = (g.players[listener].as_ref(), g.players[talker].as_ref()) else {
        return false;
    };
    if l.team != t.team {
        return false;
    }
    let alive = |slot: usize| {
        eng.ent(eng.client_edict(slot as u8))
            .is_some_and(|v| v.deadflag == 0 && v.health > 0.0)
    };
    let observer = eng
        .ent(eng.client_edict(listener as u8))
        .is_some_and(|v| v.iuser1 != 0);
    if !observer {
        let (l_alive, t_alive) = (alive(listener), alive(talker));
        if l_alive {
            // The living hear the living only.
            return t_alive;
        }
        if !t_alive {
            // The dead hear the dead (and, falling through, the living).
            return true;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_002_hex_and_int_parsing_follow_scanf_and_atoi() {
        assert_eq!(parse_hex_prefix("10"), 0x10);
        assert_eq!(parse_hex_prefix("0xFF"), 0xFF);
        assert_eq!(parse_hex_prefix(" 8z"), 8);
        assert_eq!(parse_hex_prefix("zz"), 0);
        assert_eq!(parse_hex_prefix("100000001"), 1);
        assert_eq!(atoi("1"), 1);
        assert_eq!(atoi(" -2x"), -2);
        assert_eq!(atoi("x"), 0);
    }
}
