//! The scoreboard and the death notices: what a death does to the frags and deaths of the players
//! and what everyone is told about it. Ported from ReGameDLL_CS `multiplay_gamerules.cpp`
//! (`CHalfLifeMultiplay::PlayerKilled`, `DeathNotice`, `SendDeathMessage`, `IPointsForKill`,
//! `UpdateTeamScores`, `ClientDisconnected`) and `player.cpp` (`CBasePlayer::GetKillerWeaponName`,
//! `SetScoreAttrib`, `SetScoreboardAttributes`, `Killed`), read 2026-11-22, vanilla behaviour
//! (not `REGAMEDLL_FIXES`/`REGAMEDLL_ADD`).
//!
//! The messages and where they are sent:
//! - `DeathMsg` (killer, victim, headshot byte, weapon string) to everyone, reliable
//!   (`MSG_ALL`), from [`player_killed`].
//! - `ScoreInfo` (index, frags, deaths, class 0, team) of the victim, then of a killer that is a
//!   player, from [`player_killed`]. The victim's line is `MSG_BROADCAST` in vanilla (the
//!   unreliable queue of every active client; `REGAMEDLL_FIXES` makes it `MSG_ALL`), the killer's
//!   is `MSG_ALL` (reliable) always. On the wire the reliable messages of a frame (the
//!   `DeathMsg`, the killer's line, the `ScoreAttrib`) therefore precede the victim's line. The
//!   other `ScoreInfo` senders (spawn, join, team change, leaving) are in [`crate::messages`],
//!   [`crate::teams`] and [`crate::rules`].
//! - `ScoreAttrib` (index, flags) of a player to every player in the game
//!   (`SetScoreboardAttributes`, [`crate::messages::set_scoreboard_attributes`]): sent when a
//!   player dies (`Killed`, flag `SCORE_STATUS_DEAD`, after the observer setup) and when it leaves
//!   (`ClientDisconnected`, the leaving player counts as dead).
//! - `TeamScore` (team name, rounds won) is `UpdateTeamScores` of the round rules, `CT` then
//!   `TERRORIST`, to everyone ([`crate::rules`]); a joining player gets them in `InitHUD`
//!   (`TERRORIST` first) and `UpdateClientData` (`CT` first) ([`crate::messages`]).
//!
//! The frag rules of `PlayerKilled`: a player that killed itself (the victim is the killer, the
//! `kill` command, or its own grenade) loses a frag; a player killed by a teammate costs the killer
//! `IPointsForKill` (1) frags; by an enemy gives the killer 1; killed by the world (a killer that
//! is no player) changes nobody's frags. Money and the team kills of the same death are
//! [`money::killed_by`], called from here between the frags and the `ScoreInfo`, where the
//! original puts them.
//!
//! Deviations and what waits for later tasks:
//! - The weapon name of a killer that is its own inflictor is the active item's name
//!   (`m_pActiveItem->pszName()` without `weapon_`): the caller hands the attacker's active
//!   weapon id down (`player::active_weapon_id`), `world` for a player that holds none.
//!   `g_pevLastInflictor` (`GetLastInflictor()`, what `CBasePlayer::Killed` passes as the
//!   inflictor) is the inflictor of the `TakeDamage` that killed, passed as an argument; a
//!   suicide (`Kill`) has none.
//! - The `m_iNumKilledByUnanswered` revenge statistics, the assists and the kill rarity of
//!   `DeathNotice`/`SendDeathMessage` exist only in newer builds (`REGAMEDLL_ADD` writes the extra
//!   death message fields) and are not ported; the byte vanilla writes for the headshot is
//!   `KILLRARITY_HEADSHOT` (1), a boolean.
//! - `DeathNotice` calls `CheckWinConditions()` once more, inside `PlayerKilled`, which
//!   `CBasePlayer::Killed` runs before it sets `deadflag = DEAD_DYING` (`player.cpp`). It is not
//!   ported as a second call: the one at the end of `Killed` ([`crate::player`]) is the one
//!   ported (the original's extra call is marked as probably unnecessary by its own TODO).
//! - The `SVC_DIRECTOR` death event to `MSG_SPEC` (HLTV), the log lines (`UTIL_LogPrintf`),
//!   the hints (`#Hint_careful_around_teammates`, `#Hint_win_round_by_killing_enemy` are sent by
//!   [`crate::money::killed_by`]),
//!   the VIP kill reward and the decal timer are not ported.
//! - `SCORE_STATUS_BOMB` and `SCORE_STATUS_VIP` come with the bomb and the VIP (2E); the
//!   defuser kit flag is `BUILD_LATEST` only.

use cs_engine::consts::FL_CLIENT;
use cs_engine::{EdictId, EngineApi, MsgDest};
use cs_proto48::usermsg::CsUserMsg;

use crate::GameState;
use crate::messages;
use crate::money;
use crate::player::{HITGROUP_HEAD, player_slot};
use crate::weapons::{WeaponId, item_info};

/// `CHalfLifeMultiplay::IPointsForKill`: what a kill is worth, whoever the players are.
pub(crate) const fn points_for_kill() -> i32 {
    1
}

/// The weapon name of a death message (`CBasePlayer::GetKillerWeaponName`, `player.cpp`, read
/// 2026-11-22): the inflictor's classname without its `weapon_`, `monster_` or `func_` prefix. A
/// killer that is no client with no inflictor is the world (`VARS(eoNullEntity)`): `worldspawn`
/// (the original dereferences the null inflictor there; `REGAMEDLL_FIXES` says `world`). A client
/// killer that is its own inflictor names its active weapon (`attacker_weapon`, its
/// `pszName()`, a classname such as `weapon_ak47`), `world` when it holds none. A killer that is
/// a client with no inflictor (`kill`, `Killed(pev, GIB_NEVER)`) is `world`.
pub(crate) fn killer_weapon_name(
    eng: &EngineApi<'_>,
    inflictor: Option<EdictId>,
    attacker: Option<EdictId>,
    attacker_weapon: Option<WeaponId>,
) -> String {
    let killer_is_client = attacker
        .and_then(|a| eng.ent(a))
        .is_some_and(|v| v.flags & FL_CLIENT != 0);
    let world_class = eng
        .ent(eng.world())
        .map_or("worldspawn", |v| v.classname.as_str());
    let name = match inflictor {
        Some(i) if !(killer_is_client && Some(i) == attacker) => {
            eng.ent(i).map_or("world", |v| v.classname.as_str())
        }
        // "If the inflictor is the killer, then it must be their current weapon doing the damage."
        Some(_) => attacker_weapon
            .and_then(item_info)
            .map_or("world", |info| info.name),
        None if !killer_is_client => world_class,
        _ => "world",
    };
    ["weapon_", "monster_", "func_"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
        .to_string()
}

/// `ScoreInfo` to `dest`: the scoreboard line of the player of `slot`, as `PlayerKilled` sends it.
fn score_info(g: &GameState, eng: &mut EngineApi<'_>, dest: MsgDest, slot: usize) {
    let Some(p) = g.players.get(slot).and_then(Option::as_ref) else {
        return;
    };
    eng.send_usermsg(
        dest,
        &CsUserMsg::ScoreInfo {
            player_id: (slot + 1) as u8,
            frags: p.frags.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            deaths: p.deaths.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            class_id: 0,
            team_id: i16::from(p.team.id()),
        },
    );
}

/// `CHalfLifeMultiplay::PlayerKilled` with `DeathNotice` and `SendDeathMessage` for the player of
/// `slot` killed by `attacker` with `inflictor` (edicts; `None` for the world), in the original's
/// order: the death notice, the victim's death, the frags, the money and the team kills, the
/// scoreboard lines of the victim and of a killer that is a player.
pub(crate) fn player_killed(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    slot: u8,
    attacker: Option<EdictId>,
    inflictor: Option<EdictId>,
    attacker_weapon: Option<WeaponId>,
) {
    let index = usize::from(slot);
    let victim_edict = eng.client_edict(slot);
    // `DeathNotice` (`mp.dll` `0x10087350`) runs first (`0x100897a9`) using raw `pevKiller`:
    // non-client killers (including `func_vehicle`) send `killer_index = 0` with weapon `"vehicle"`.
    let raw_killer = attacker.and_then(|a| player_slot(g, eng, a));
    let weapon = killer_weapon_name(eng, inflictor, attacker, attacker_weapon);
    let Some(victim) = g.players[index].as_ref() else {
        return;
    };
    let headshot = victim.last_hit_group == HITGROUP_HEAD;
    let victim_team = victim.team;

    // DeathNotice -> SendDeathMessage: `(pKiller && pKiller->IsPlayer()) ? entindex : 0`.
    let killer_index = raw_killer.map_or(0, |k| k as u16 + 1);
    messages::death_msg(eng, killer_index, victim_edict.index, headshot, &weapon);

    // `CHalfLifeMultiplay::PlayerKilled` (`mp.dll` `0x10089820..0x1008983e`): after `DeathNotice`,
    // if `pKiller->Classify() == CLASS_VEHICLE (14)` and `m_pDriver != NULL`, attribute frags,
    // money (`+$300` / `-$3300`), and `ScoreInfo` to `m_pDriver`.
    let killer = raw_killer.or_else(|| {
        attacker
            .and_then(|a| crate::entity::entity_vehicle_driver(g, eng, a))
            .map(usize::from)
    });
    let killer_edict = killer
        .map(|k| eng.client_edict(k as u8))
        .or(attacker);

    // Retail `CHalfLifeMultiplay::PlayerKilled` (`mp.dll 0x10089841..0x10089857`): always fire
    // `"game_playerdie"` after `DeathNotice` and vehicle-driver resolution.
    crate::targets::fire_targets(
        g,
        eng,
        "game_playerdie",
        Some(victim_edict),
        Some(victim_edict),
        crate::entity::UseType::Toggle,
        0.0,
    );

    let friendly_fire = killer.is_some_and(|k| {
        k != index && g.players[k].as_ref().map(|p| p.team) == Some(victim_team)
    });
    eng.emit_stat_event(cs_engine::GameStatEvent::Kill {
        killer_slot: killer.map(|k| k as u8),
        victim_slot: slot,
        headshot,
        friendly_fire,
    });

    // PlayerKilled.
    if let Some(victim) = g.players[index].as_mut() {
        victim.deaths += 1;
        victim.not_killed = false;
        victim.escaped = false;
    }
    // `SET_VIEW(ENT(pVictim->pev), ENT(pVictim->pev))` (multiplay_gamerules.cpp:3947, read
    // 2026-11-22).
    eng.set_view(victim_edict, victim_edict);
    if let Some(k) = killer {
        if k == index {
            // Players lose a frag for killing themselves.
            if let Some(kp) = g.players[k].as_mut() {
                kp.frags -= 1;
            }
        } else {
            let teammate = g.players[k].as_ref().map(|p| p.team) == Some(victim_team);
            if let Some(kp) = g.players[k].as_mut() {
                kp.frags += if teammate {
                    -points_for_kill()
                } else {
                    points_for_kill()
                };
            }
        }
    }
    // The money and the team kills (`AddAccount`, `m_iTeamKills`, `mp_autokick`).
    money::killed_by(g, eng, slot, killer_edict);

    // Retail `CHalfLifeMultiplay::PlayerKilled` (`mp.dll 0x10089ad5..0x10089aee`): fire
    // `"game_playerkill"` on any non-suicide player kill (including team kills and vehicle-driver
    // kills), before `ScoreInfo`.
    if let Some(k) = killer
        && k != index
    {
        let k_edict = eng.client_edict(k as u8);
        crate::targets::fire_targets(
            g,
            eng,
            "game_playerkill",
            Some(k_edict),
            Some(k_edict),
            crate::entity::UseType::Toggle,
            0.0,
        );
    }

    // The scoreboard: the victim's line (`MSG_BROADCAST`, unreliable, in vanilla; `MSG_ALL` with
    // `REGAMEDLL_FIXES`), then the killer's if it is a player (`MSG_ALL`, reliable, always).
    score_info(g, eng, MsgDest::Broadcast, index);
    if let Some(k) = killer {
        score_info(g, eng, MsgDest::All, k);
    }
}
