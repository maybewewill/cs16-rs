//! The voting commands of `ClientCommand_` (`client.cpp`) and the rules' map-vote tally, as the
//! retail `mp.dll` (build 10210) has them, read 2026-11-28 in IDA:
//!
//! - `ClientCommand_` `0x100610E0`: `listmaps` (`0x10061623`), `votemap` (`0x10061681`),
//!   `listplayers` (`0x10061ACE`) and `vote` (`0x10061330`);
//! - `ListPlayers` `0x100678D0`, `KickVote` `0x10067DA0`, `CountTeamPlayers` `0x10068E10`;
//! - `CHalfLifeMultiplay::DisplayMaps` `0x100877D0`, the map count `0x10087EC0` and
//!   `CountMapVotes` `0x10089EC0`.
//!
//! A map vote names a map by its 1-based place in the map cycle (`votemap 2`), a kick vote a
//! player by its `userid` as `listplayers` shows it (`vote 12`). Both wait for the player's
//! `m_flNextVoteTime` (3 seconds, `#Wait_3_Seconds`), need a team, and a map vote is refused for
//! the first 3 minutes of a map (`gpGlobals->time < 180`, `#Cannot_Vote_Map`).

use cs_engine::EngineApi;

use crate::GameState;
use crate::chat::{self, HUD_PRINTCONSOLE};
use crate::menus::atoi;
use crate::player::Team;

/// `m_iMapVotes` has 100 entries and `votemap` accepts 1 to 100.
pub(crate) const MAX_MAP_VOTES: usize = 100;
/// `HUD_PRINTCENTER`.
const HUD_PRINTCENTER: u8 = 4;
/// `gpGlobals->time` below which `votemap` says `#Cannot_Vote_Map` (`0x100D5B88`).
const MAP_VOTE_LOCK: f64 = 180.0;
/// The wait `vote` and `votemap` put on a player (`0x100D33D0`).
const VOTE_WAIT: f64 = 3.0;
/// The wait of `listmaps`, `votemap` and `listplayers` (`0x100CED38`).
const COMMAND_WAIT: f64 = 0.3;

/// Slots of the players the game's edict walk reaches (`UTIL_FindEntityByClassname "player"`).
fn connected(g: &GameState) -> impl Iterator<Item = usize> + '_ {
    g.players
        .iter()
        .enumerate()
        .filter_map(|(slot, p)| p.as_ref().map(|_| slot))
}

fn team_of(g: &GameState, slot: usize) -> Team {
    g.players[slot]
        .as_ref()
        .map_or(Team::Unassigned, |p| p.team)
}

/// `CountTeamPlayers`: the connected players on `team`.
fn count_team_players(g: &GameState, team: Team) -> i32 {
    connected(g).filter(|&s| team_of(g, s) == team).count() as i32
}

/// The players that have a team (`m_iTeam != 0`), the electorate of both votes.
fn count_with_team(g: &GameState) -> i32 {
    connected(g)
        .filter(|&s| team_of(g, s) != Team::Unassigned)
        .count() as i32
}

/// `listmaps`: `DisplayMaps(player, 0)` at most every 0.3 seconds.
pub(crate) fn listmaps_command(g: &mut GameState, eng: &mut EngineApi<'_>, slot: u8) {
    let now = eng.time();
    let Some(p) = g
        .players
        .get_mut(usize::from(slot))
        .and_then(Option::as_mut)
    else {
        return;
    };
    if now < p.next_listmaps {
        return;
    }
    p.next_listmaps = now + COMMAND_WAIT;
    display_maps(g, eng, Some(slot), 0);
}

/// `listplayers`: the `userid` and name of every connected player, at most every 0.3 seconds.
pub(crate) fn listplayers_command(g: &mut GameState, eng: &mut EngineApi<'_>, slot: u8) {
    let now = eng.time();
    let Some(p) = g
        .players
        .get_mut(usize::from(slot))
        .and_then(Option::as_mut)
    else {
        return;
    };
    if now < p.next_listplayers {
        return;
    }
    p.next_listplayers = now + COMMAND_WAIT;
    list_players(g, eng, slot);
}

/// `ListPlayers` (`0x100678D0`): a console line `"\n<userid> : <name>"` per player, then `"\n"`.
fn list_players(g: &GameState, eng: &mut EngineApi<'_>, slot: u8) {
    for s in connected(g) {
        let name = eng.client_key(s as u8, "name").unwrap_or("").to_string();
        let line = format!("\n{} : {}", eng.client_userid(s as u8), name);
        chat::client_print(eng, slot, HUD_PRINTCONSOLE, &line, &[]);
    }
    chat::client_print(eng, slot, HUD_PRINTCONSOLE, "\n", &[]);
}

/// `DisplayMaps(player, votemap)` (`0x100877D0`): with a `player`, a console line per map of the
/// cycle (`#Vote` for one vote, `#Votes` otherwise: place, name, votes). With a `votemap` place
/// (and no player) the map is voted in: the current map extends `mp_timelimit` by 30 minutes and
/// the votes start over, any other map is the next level.
fn display_maps(g: &mut GameState, eng: &mut EngineApi<'_>, to: Option<u8>, votemap: usize) {
    let maps: Vec<String> = g.map_cycle.items.iter().map(|m| m.map.clone()).collect();
    let mut chosen: Option<&str> = None;
    for (i, map) in maps.iter().enumerate() {
        let place = i + 1;
        if let Some(slot) = to {
            let votes = g.map_vote_counts.get(place).copied().unwrap_or(0);
            let msg = if votes == 1 { "#Vote" } else { "#Votes" };
            chat::client_print(
                eng,
                slot,
                HUD_PRINTCONSOLE,
                msg,
                &[&place.to_string(), map, &votes.to_string()],
            );
        }
        if place == votemap {
            chosen = Some(map);
        }
    }
    let Some(map) = chosen.filter(|_| votemap != 0) else {
        return;
    };
    if map != eng.map_name() {
        eng.change_level(map);
        return;
    }
    let limit = eng.cvar_f32("mp_timelimit");
    if limit != 0.0 {
        eng.set_cvar("mp_timelimit", &format!("{}", limit + 30.0));
        chat::client_print_all(eng, HUD_PRINTCENTER, "#Map_Vote_Extend", &[]);
    }
    for s in connected(g).collect::<Vec<_>>() {
        if team_of(g, s) != Team::Unassigned {
            g.map_votes[s] = 0;
        }
    }
    g.map_vote_counts = [0; MAX_MAP_VOTES + 1];
}

/// `CountMapVotes` (`0x10089EC0`): the votes for `map` are recounted among the players with a
/// team, `mp_mapvoteratio` is pulled into 0.35 to 1.0, and with `max(2, n * ratio + 0.5)`
/// votes the map is chosen; else the voter is shown the list and the votes needed.
fn count_map_votes(g: &mut GameState, eng: &mut EngineApi<'_>, slot: u8, map: usize) {
    let electorate = count_with_team(g);
    let votes = connected(g)
        .filter(|&s| team_of(g, s) != Team::Unassigned && g.map_votes[s] == map as i32)
        .count() as i32;
    g.map_vote_counts[map] = votes;
    let mut ratio = eng.cvar_f32("mp_mapvoteratio");
    if ratio > 1.0 {
        eng.set_cvar("mp_mapvoteratio", "1.0");
        ratio = 1.0;
    } else if ratio < 0.35 {
        eng.set_cvar("mp_mapvoteratio", "0.35");
        ratio = 0.35;
    }
    let needed = if electorate <= 2 {
        2
    } else {
        (electorate as f32 * ratio + 0.5) as i32
    };
    if votes >= needed {
        display_maps(g, eng, None, map);
    } else {
        display_maps(g, eng, Some(slot), 0);
        chat::client_print(
            eng,
            slot,
            HUD_PRINTCONSOLE,
            "#Game_required_votes",
            &[&needed.to_string()],
        );
    }
}

/// `votemap <place>` (`ClientCommand_`, `0x10061681`).
pub(crate) fn votemap_command(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    slot: u8,
    argv: &[String],
) {
    let now = eng.time();
    let i = usize::from(slot);
    let Some(p) = g.players.get_mut(i).and_then(Option::as_mut) else {
        return;
    };
    if p.next_votemap > now {
        return;
    }
    p.next_votemap = now + COMMAND_WAIT;
    if p.next_vote_time > now {
        chat::client_print(eng, slot, HUD_PRINTCONSOLE, "#Wait_3_Seconds", &[]);
        return;
    }
    p.next_vote_time = now + VOTE_WAIT;
    if p.team == Team::Unassigned {
        return;
    }
    if now < MAP_VOTE_LOCK {
        chat::client_print(eng, slot, HUD_PRINTCONSOLE, "#Cannot_Vote_Map", &[]);
        return;
    }
    // One argument of at most 5 characters, a place from 1 to 100 that the cycle has.
    let arg = argv.get(1).map_or("", String::as_str);
    let place = atoi(arg);
    let valid = argv.len() == 2
        && arg.len() <= 5
        && (1..=MAX_MAP_VOTES as i32).contains(&place)
        && place as usize <= g.map_cycle.items.len();
    if !valid {
        display_maps(g, eng, Some(slot), 0);
        chat::client_print(eng, slot, HUD_PRINTCONSOLE, "#Game_votemap_usage", &[]);
        return;
    }
    if count_with_team(g) < 2 {
        chat::client_print(
            eng,
            slot,
            HUD_PRINTCONSOLE,
            "#Cannot_Vote_Need_More_People",
            &[],
        );
        return;
    }
    // Moving a vote takes it off the map it was on.
    let old = g.map_votes[i];
    if old > 0 && (old as usize) <= MAX_MAP_VOTES {
        let count = &mut g.map_vote_counts[old as usize];
        *count = (*count - 1).max(0);
    }
    chat::client_print(
        eng,
        slot,
        HUD_PRINTCONSOLE,
        "#Game_voted_for_map",
        &[&place.to_string()],
    );
    g.map_votes[i] = place;
    count_map_votes(g, eng, slot, place as usize);
}

/// `vote <userid>` (`ClientCommand_`, `0x10061330`): a vote to kick a player of the own team.
pub(crate) fn vote_command(g: &mut GameState, eng: &mut EngineApi<'_>, slot: u8, argv: &[String]) {
    let now = eng.time();
    let i = usize::from(slot);
    let Some(p) = g.players.get_mut(i).and_then(Option::as_mut) else {
        return;
    };
    if p.next_vote_time > now {
        chat::client_print(eng, slot, HUD_PRINTCONSOLE, "#Wait_3_Seconds", &[]);
        return;
    }
    p.next_vote_time = now + VOTE_WAIT;
    let team = p.team;
    if team == Team::Unassigned {
        return;
    }
    let arg = argv.get(1).map_or("", String::as_str);
    let userid = atoi(arg);
    if argv.len() != 2 || arg.is_empty() || arg.len() > 6 || userid <= 0 {
        list_players(g, eng, slot);
        chat::client_print(eng, slot, HUD_PRINTCONSOLE, "#Game_vote_usage", &[]);
        return;
    }
    if count_team_players(g, team) < 3 {
        chat::client_print(
            eng,
            slot,
            HUD_PRINTCONSOLE,
            "#Cannot_Vote_With_Less_Than_Three",
            &[],
        );
        return;
    }
    let target = connected(g)
        .find(|&s| team_of(g, s) != Team::Unassigned && eng.client_userid(s as u8) == userid);
    let Some(target) = target else {
        list_players(g, eng, slot);
        chat::client_print(
            eng,
            slot,
            HUD_PRINTCONSOLE,
            "#Game_vote_player_not_found",
            &[&userid.to_string()],
        );
        return;
    };
    if team_of(g, target) != team {
        chat::client_print(
            eng,
            slot,
            HUD_PRINTCONSOLE,
            "#Game_vote_players_on_your_team",
            &[],
        );
        return;
    }
    if target == i {
        chat::client_print(eng, slot, HUD_PRINTCONSOLE, "#Game_vote_not_yourself", &[]);
        return;
    }
    chat::client_print(
        eng,
        slot,
        HUD_PRINTCONSOLE,
        "#Game_vote_cast",
        &[&userid.to_string()],
    );
    g.kick_votes[i] = userid;
    kick_vote(g, eng, i, target, userid);
}

/// `KickVote` (`0x10067DA0`): with `team * mp_kickpercent + 0.5` votes against the player the
/// server kicks it and the team's votes against it are forgotten.
fn kick_vote(g: &mut GameState, eng: &mut EngineApi<'_>, voter: usize, target: usize, userid: i32) {
    let team = team_of(g, voter);
    let team_players = count_team_players(g, team);
    if team_players < 3 {
        return;
    }
    let votes = connected(g)
        .filter(|&s| team_of(g, s) == team && g.kick_votes[s] == userid)
        .count() as i32;
    let mut ratio = eng.cvar_f32("mp_kickpercent");
    if ratio < 0.0 {
        eng.set_cvar("mp_kickpercent", "0");
        ratio = 0.0;
    } else if ratio > 1.0 {
        eng.set_cvar("mp_kickpercent", "1.0");
        ratio = 1.0;
    }
    if votes < (team_players as f32 * ratio + 0.5) as i32 {
        return;
    }
    let name = eng
        .client_key(target as u8, "name")
        .unwrap_or("")
        .to_string();
    chat::client_print_all(eng, HUD_PRINTCENTER, "#Game_kicked", &[&name]);
    // `kick # <userid>` at the server console.
    crate::player::kick_by_console(eng, target as u8);
    for s in connected(g).collect::<Vec<_>>() {
        if team_of(g, s) == team && g.kick_votes[s] == userid {
            g.kick_votes[s] = 0;
        }
    }
}
