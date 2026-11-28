//! [`cs_amxx::AmxxCsHooks`] implementation for [`CsGame`] and [`GameStateAmxxHooks`].
//!
//! Clean-room GPL-3.0-or-later implementation referencing AMX Mod X (`cstrike`, `fun`,
//! `hamsandwich`, `reapi`, read 2026-11-26) and ReGameDLL_CS (`player.cpp`, `weapons.cpp`).

use cs_amxx::natives::{
    AmxxCsHooks, CS_ARMOR_KEVLAR, CS_ARMOR_NONE, CS_ARMOR_VESTHELM, HamFunction, HudMessageStyle,
    reapi_member,
};
use cs_engine::EngineApi;
use cs_mod_api::{ArmorKind, DhudMessageSpec, HudMessageSpec, TeamKind};

use crate::mod_hooks;
use crate::player::ArmorType;
use crate::weapons::{
    WPNSTATE_FAMAS_BURST_MODE, WPNSTATE_GLOCK18_BURST_MODE, WPNSTATE_M4A1_SILENCED,
    WPNSTATE_USP_SILENCED, WeaponId,
};
use crate::{CsGame, GameState};

/// Lightweight [`AmxxCsHooks`] adapter over `&mut GameState` so unified `ModdedGame<CsGame>`
/// can invoke `.amxx` hooks synchronously inside [`CsHookSink`](crate::mod_hooks::CsHookSink).
pub struct GameStateAmxxHooks<'a>(pub &'a mut GameState);

impl AmxxCsHooks for GameStateAmxxHooks<'_> {
    fn get_user_money(&self, slot: u8) -> i32 {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| p.money)
    }

    fn set_user_money(&mut self, slot: u8, eng: &mut EngineApi<'_>, amount: i32, flash: bool) {
        // AMXX `cs_set_user_money`: the account, and `Money` to the player's HUD.
        let _ = mod_hooks::set_player_money(self.0, eng, slot, amount, flash);
    }

    fn get_user_team(&self, slot: u8) -> i32 {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| i32::from(p.team.id()))
    }

    fn set_user_team(&mut self, slot: u8, eng: &mut EngineApi<'_>, team: i32) {
        let Some(p) = self
            .0
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        else {
            return;
        };
        p.team = match team {
            1 => crate::player::Team::Terrorist,
            2 => crate::player::Team::Ct,
            3 => crate::player::Team::Spectator,
            _ => crate::player::Team::Unassigned,
        };
        // AMXX `cs_set_user_team`: `TeamInfo` to everyone (and the scoreboard attributes).
        crate::teams::team_change_update(self.0, eng, slot);
    }

    fn get_user_deaths(&self, slot: u8) -> i32 {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| p.deaths)
    }

    fn set_user_deaths(
        &mut self,
        slot: u8,
        eng: &mut EngineApi<'_>,
        deaths: i32,
        scoreboard: bool,
    ) {
        let Some(p) = self
            .0
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        else {
            return;
        };
        p.deaths = deaths;
        // AMXX `cs_set_user_deaths`: `ScoreInfo` of the player to everyone unless told not to.
        if scoreboard {
            let index = eng.client_edict(slot).index;
            if let Some(p) = self.0.players[usize::from(slot)].as_ref() {
                crate::messages::score_info(eng, index, p);
            }
        }
    }

    fn give_item(&mut self, slot: u8, eng: &mut EngineApi<'_>, item: &str) -> bool {
        mod_hooks::give_item(self.0, eng, slot, item)
    }

    fn strip_user_weapons(&mut self, slot: u8, eng: &mut EngineApi<'_>) {
        mod_hooks::strip_user_weapons(self.0, eng, slot);
    }

    fn get_user_armor(&self, slot: u8, _eng: &EngineApi<'_>) -> i32 {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| p.armor.round() as i32)
    }

    fn set_user_armor(&mut self, slot: u8, eng: &mut EngineApi<'_>, armor: i32, armor_type: i32) {
        let kind = match armor_type {
            CS_ARMOR_KEVLAR => ArmorKind::Kevlar,
            CS_ARMOR_VESTHELM => ArmorKind::VestHelm,
            CS_ARMOR_NONE => ArmorKind::None,
            _ => ArmorKind::None,
        };
        let _ = mod_hooks::set_player_armor(self.0, eng, slot, armor, kind);
    }

    fn set_user_health(&mut self, slot: u8, eng: &mut EngineApi<'_>, hp: f32) -> bool {
        // AMXX `set_user_health` (fun): 0 HP or less is a `ClientKill` of the player (it never
        // writes the health); the call itself succeeds for any connected player.
        if hp <= 0.0 {
            let _ = crate::player::game_client_kill(self.0, eng, slot);
            return self
                .0
                .players
                .get(usize::from(slot))
                .is_some_and(Option::is_some);
        }
        mod_hooks::set_player_health(self.0, eng, slot, hp)
    }

    fn set_pev_health(&mut self, slot: u8, eng: &mut EngineApi<'_>, hp: f32) -> bool {
        // `set_pev(pev_health)` (fakemeta) only writes the field, whatever the value.
        mod_hooks::set_player_health_field(self.0, eng, slot, hp)
    }

    fn set_user_maxspeed(&mut self, slot: u8, eng: &mut EngineApi<'_>, speed: f32) -> bool {
        mod_hooks::set_player_maxspeed(self.0, eng, slot, speed)
    }

    fn round_respawn(&mut self, slot: u8, eng: &mut EngineApi<'_>) -> bool {
        mod_hooks::respawn_player(self.0, eng, slot)
    }

    fn add_account(&mut self, slot: u8, eng: &mut EngineApi<'_>, delta: i32, flash: bool) {
        let _ = mod_hooks::add_player_money(self.0, eng, slot, delta, flash);
    }

    fn remove_all_items(&mut self, slot: u8, eng: &mut EngineApi<'_>, remove_suit: bool) {
        self.0.custom_weapons.clear_player(slot);
        crate::inventory::remove_all_items(self.0, eng, slot, remove_suit);
    }

    fn get_active_weapon(&self, slot: u8) -> (i32, i32, i32) {
        let Some(p) = self
            .0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return (0, 0, 0);
        };
        let wid = p.active_item().map_or(0, |w| w as i32);
        let clip = mod_hooks::get_weapon_clip(self.0, slot, 0).max(0);
        let bpammo = mod_hooks::get_user_bpammo(self.0, slot, 0).max(0);
        (wid, clip, bpammo)
    }

    fn get_weapon_clip(&self, slot: u8, weapon_id: u8) -> i32 {
        mod_hooks::get_weapon_clip(self.0, slot, weapon_id)
    }

    fn set_weapon_clip(&mut self, slot: u8, weapon_id: u8, clip: i32) {
        let _ = mod_hooks::set_weapon_clip(self.0, slot, weapon_id, clip);
    }

    fn get_user_bpammo(&self, slot: u8, weapon_id: u8) -> i32 {
        mod_hooks::get_user_bpammo(self.0, slot, weapon_id)
    }

    fn set_user_bpammo(&mut self, slot: u8, eng: &mut EngineApi<'_>, weapon_id: u8, amount: i32) {
        let _ = mod_hooks::set_user_bpammo(self.0, eng, slot, weapon_id, amount);
    }

    fn get_member(&self, ent_index: u16, eng: &EngineApi<'_>, member: i32) -> i32 {
        if ent_index == 0 || ent_index > u16::from(eng.max_clients()) {
            return 0;
        }
        let slot = (ent_index - 1) as u8;
        let Some(p) = self
            .0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return 0;
        };
        match member {
            reapi_member::M_I_ACCOUNT => p.money,
            reapi_member::M_I_KEVLAR => match p.kevlar {
                ArmorType::None => CS_ARMOR_NONE,
                ArmorType::Vest => CS_ARMOR_KEVLAR,
                ArmorType::VestHelm => CS_ARMOR_VESTHELM,
            },
            reapi_member::M_B_HAS_DEFUSER => i32::from(p.has_defuser),
            reapi_member::M_B_HAS_NIGHTVISION => i32::from(p.has_night_vision()),
            reapi_member::M_I_TEAM => i32::from(p.team.id()),
            reapi_member::M_I_DEATHS => p.deaths,
            reapi_member::M_I_CLIP => mod_hooks::get_weapon_clip(self.0, slot, 0).max(0),
            reapi_member::M_I_FRAGS => p.frags,
            reapi_member::M_FL_MAXSPEED => eng
                .ent(eng.client_edict(slot))
                .map_or(250.0f32, |v| v.max_speed)
                .to_bits() as i32,
            reapi_member::M_B_HAS_C4 => i32::from(p.has_c4),
            _ => 0,
        }
    }

    fn set_member(
        &mut self,
        ent_index: u16,
        eng: &mut EngineApi<'_>,
        member: i32,
        val: i32,
    ) -> bool {
        if ent_index == 0 || ent_index > u16::from(eng.max_clients()) {
            return false;
        }
        let slot = (ent_index - 1) as u8;
        match member {
            reapi_member::M_I_ACCOUNT => mod_hooks::set_player_money(self.0, eng, slot, val, true),
            reapi_member::M_I_KEVLAR => {
                let armor = self.get_user_armor(slot, eng);
                self.set_user_armor(slot, eng, armor, val);
                true
            }
            reapi_member::M_B_HAS_DEFUSER => {
                mod_hooks::set_user_defuser(self.0, eng, slot, val != 0)
            }
            reapi_member::M_B_HAS_NIGHTVISION => {
                mod_hooks::set_user_nvg(self.0, eng, slot, val != 0)
            }
            reapi_member::M_I_TEAM => {
                mod_hooks::set_player_team(self.0, eng, slot, TeamKind::from_i32(val), None)
            }
            reapi_member::M_I_DEATHS => {
                let frags = self
                    .0
                    .players
                    .get(usize::from(slot))
                    .and_then(Option::as_ref)
                    .map_or(0, |p| p.frags);
                mod_hooks::set_player_score(self.0, eng, slot, frags, val)
            }
            reapi_member::M_I_CLIP => mod_hooks::set_weapon_clip(self.0, slot, 0, val),
            reapi_member::M_I_FRAGS => {
                let deaths = self
                    .0
                    .players
                    .get(usize::from(slot))
                    .and_then(Option::as_ref)
                    .map_or(0, |p| p.deaths);
                mod_hooks::set_player_score(self.0, eng, slot, val, deaths)
            }
            reapi_member::M_FL_MAXSPEED => {
                let speed = f32::from_bits(val as u32);
                mod_hooks::set_player_maxspeed(self.0, eng, slot, speed)
            }
            _ => false,
        }
    }

    fn execute_ham(
        &mut self,
        func: HamFunction,
        ent_index: u16,
        eng: &mut EngineApi<'_>,
        args: &[i32],
    ) -> i32 {
        if func == HamFunction::Use {
            let activator = args.first().copied().unwrap_or(0).max(0) as u16;
            return i32::from(self.use_entity(ent_index, activator, eng));
        }
        if ent_index == 0 || ent_index > u16::from(eng.max_clients()) {
            return match func {
                HamFunction::IsPlayer => 0,
                HamFunction::IsAlive => eng
                    .entity_ids()
                    .into_iter()
                    .find(|id| id.index == ent_index)
                    .and_then(|id| eng.ent(id))
                    .map_or(0, |v| i32::from(v.deadflag == 0 && v.health > 0.0)),
                _ => 0,
            };
        }
        let slot = (ent_index - 1) as u8;
        match func {
            HamFunction::Spawn => i32::from(mod_hooks::respawn_player(self.0, eng, slot)),
            HamFunction::CsRoundRespawn => {
                crate::rules::round_respawn(self.0, eng, slot);
                1
            }
            HamFunction::CsPlayerResetMaxSpeed => i32::from(self.reset_max_speed(slot, eng)),
            HamFunction::TakeHealth => {
                let amount = args
                    .first()
                    .copied()
                    .map(|b| f32::from_bits(b as u32))
                    .unwrap_or(0.0);
                if amount <= 0.0 || !amount.is_finite() {
                    return 0;
                }
                let Some((cur, max_hp)) = self
                    .0
                    .players
                    .get(usize::from(slot))
                    .and_then(Option::as_ref)
                    .map(|p| (p.health, p.max_health))
                else {
                    return 0;
                };
                if cur >= max_hp {
                    return 0;
                }
                let next = (cur + amount).min(max_hp);
                i32::from(mod_hooks::set_player_health(self.0, eng, slot, next))
            }
            HamFunction::TakeDamage => {
                let attacker_idx = args.get(1).copied().unwrap_or(0);
                let attacker = if attacker_idx >= 1 && attacker_idx <= i32::from(eng.max_clients())
                {
                    Some((attacker_idx - 1) as u8)
                } else {
                    None
                };
                let dmg = args
                    .get(2)
                    .copied()
                    .map(|b| f32::from_bits(b as u32))
                    .unwrap_or(0.0);
                let bits = args.get(3).copied().unwrap_or(0) as u32;
                i32::from(mod_hooks::apply_damage(
                    self.0, eng, slot, attacker, dmg, bits,
                ))
            }
            HamFunction::Killed => i32::from(mod_hooks::slay_player(self.0, eng, slot, false)),
            HamFunction::IsAlive => i32::from(mod_hooks::is_player_alive(self.0, eng, slot)),
            HamFunction::IsPlayer => 1,
            HamFunction::TeamId => self.get_user_team(slot),
            _ => 0,
        }
    }

    fn get_user_defuse(&self, slot: u8) -> bool {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.has_defuser)
    }

    fn set_user_defuse(&mut self, slot: u8, eng: &mut EngineApi<'_>, has: bool) {
        let _ = mod_hooks::set_user_defuser(self.0, eng, slot, has);
    }

    fn get_user_nvg(&self, slot: u8) -> bool {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.has_night_vision())
    }

    fn set_user_nvg(&mut self, slot: u8, eng: &mut EngineApi<'_>, has: bool) {
        let _ = mod_hooks::set_user_nvg(self.0, eng, slot, has);
    }

    fn get_user_model(&self, slot: u8, eng: &EngineApi<'_>) -> String {
        if let Some(custom) = self
            .0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .and_then(|p| p.custom_model.as_deref())
        {
            return custom.to_string();
        }
        eng.client_key(slot, "model").unwrap_or("").to_string()
    }

    fn set_user_model(&mut self, slot: u8, eng: &mut EngineApi<'_>, model: &str) {
        let _ = mod_hooks::set_player_model(self.0, eng, slot, model);
    }

    fn reset_user_model(&mut self, slot: u8, eng: &mut EngineApi<'_>) {
        let _ = mod_hooks::reset_player_model(self.0, eng, slot);
    }

    fn get_user_buyzone(&self, slot: u8) -> bool {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.signals.state() & crate::buy::SIGNAL_BUY != 0)
    }

    fn get_user_hasprim(&self, slot: u8) -> bool {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| !p.items[crate::inventory::PRIMARY_WEAPON_SLOT].is_empty())
    }

    fn get_user_vip(&self, slot: u8) -> bool {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.is_vip)
    }

    fn get_user_shield(&self, slot: u8) -> bool {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.owns_shield)
    }

    fn get_user_plant(&self, slot: u8) -> bool {
        self.0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.has_c4 && (p.signals.state() & crate::buy::SIGNAL_BOMB != 0))
    }

    fn get_weapon_silen(&self, slot: u8, weapon_id: u8) -> bool {
        let Some(p) = self
            .0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return false;
        };
        let wid = if weapon_id == 0 {
            let Some(active) = p.active_item else {
                return false;
            };
            active
        } else {
            let Some(w) = WeaponId::from_i32(i32::from(weapon_id)) else {
                return false;
            };
            w
        };
        let Some((s, i)) = p.find_item(wid) else {
            return false;
        };
        let state = p.items[s][i].weapon.weapon_state;
        match wid {
            WeaponId::Usp => state & WPNSTATE_USP_SILENCED != 0,
            WeaponId::M4a1 => state & WPNSTATE_M4A1_SILENCED != 0,
            _ => false,
        }
    }

    fn set_weapon_silen(&mut self, slot: u8, weapon_id: u8, silen: bool) {
        let Some(p) = self
            .0
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        else {
            return;
        };
        let wid = if weapon_id == 0 {
            let Some(active) = p.active_item else {
                return;
            };
            active
        } else {
            let Some(w) = WeaponId::from_i32(i32::from(weapon_id)) else {
                return;
            };
            w
        };
        let Some((s, i)) = p.find_item(wid) else {
            return;
        };
        let bit = match wid {
            WeaponId::Usp => WPNSTATE_USP_SILENCED,
            WeaponId::M4a1 => WPNSTATE_M4A1_SILENCED,
            _ => return,
        };
        let wpn = &mut p.items[s][i].weapon;
        if silen {
            wpn.weapon_state |= bit;
        } else {
            wpn.weapon_state &= !bit;
        }
        wpn.secondary_silencer_on = silen;
    }

    fn get_weapon_burst(&self, slot: u8, weapon_id: u8) -> bool {
        let Some(p) = self
            .0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return false;
        };
        let wid = if weapon_id == 0 {
            let Some(active) = p.active_item else {
                return false;
            };
            active
        } else {
            let Some(w) = WeaponId::from_i32(i32::from(weapon_id)) else {
                return false;
            };
            w
        };
        let Some((s, i)) = p.find_item(wid) else {
            return false;
        };
        let state = p.items[s][i].weapon.weapon_state;
        match wid {
            WeaponId::Glock18 => state & WPNSTATE_GLOCK18_BURST_MODE != 0,
            WeaponId::Famas => state & WPNSTATE_FAMAS_BURST_MODE != 0,
            _ => false,
        }
    }

    fn set_weapon_burst(&mut self, slot: u8, weapon_id: u8, burst: bool) {
        let Some(p) = self
            .0
            .players
            .get_mut(usize::from(slot))
            .and_then(Option::as_mut)
        else {
            return;
        };
        let wid = if weapon_id == 0 {
            let Some(active) = p.active_item else {
                return;
            };
            active
        } else {
            let Some(w) = WeaponId::from_i32(i32::from(weapon_id)) else {
                return;
            };
            w
        };
        let Some((s, i)) = p.find_item(wid) else {
            return;
        };
        let bit = match wid {
            WeaponId::Glock18 => WPNSTATE_GLOCK18_BURST_MODE,
            WeaponId::Famas => WPNSTATE_FAMAS_BURST_MODE,
            _ => return,
        };
        let wpn = &mut p.items[s][i].weapon;
        if burst {
            wpn.weapon_state |= bit;
        } else {
            wpn.weapon_state &= !bit;
        }
    }

    fn get_user_frags(&self, slot: u8, eng: &EngineApi<'_>) -> i32 {
        if let Some(p) = self
            .0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        {
            return p.frags;
        }
        eng.ent(eng.client_edict(slot))
            .map_or(0, |v| v.frags as i32)
    }

    fn set_user_frags(&mut self, slot: u8, eng: &mut EngineApi<'_>, frags: i32) {
        let deaths = self
            .0
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| p.deaths);
        if !mod_hooks::set_player_score(self.0, eng, slot, frags, deaths)
            && let Some(v) = eng.ent_mut(eng.client_edict(slot))
        {
            v.frags = frags as f32;
        } else if let Some(v) = eng.ent_mut(eng.client_edict(slot)) {
            v.frags = frags as f32;
        }
    }

    fn set_user_footsteps(&mut self, slot: u8, _eng: &mut EngineApi<'_>, silent: bool) {
        let _ = mod_hooks::set_player_footsteps(self.0, slot, silent);
    }

    fn slap_user(&mut self, slot: u8, eng: &mut EngineApi<'_>, power: i32, rnd: bool) -> bool {
        mod_hooks::slap_player(self.0, eng, slot, power, rnd)
    }

    fn reset_max_speed(&mut self, slot: u8, eng: &mut EngineApi<'_>) -> bool {
        if self
            .0
            .players
            .get(usize::from(slot))
            .is_none_or(Option::is_none)
        {
            return false;
        }
        crate::player::reset_max_speed_hooked(self.0, eng, slot);
        true
    }

    fn use_entity(&mut self, used: u16, activator: u16, eng: &mut EngineApi<'_>) -> bool {
        let Some(used_id) = eng.entity_ids().into_iter().find(|id| id.index == used) else {
            return false;
        };
        let act_id = (activator > 0)
            .then(|| {
                eng.entity_ids()
                    .into_iter()
                    .find(|id| id.index == activator)
            })
            .flatten();
        crate::entity::use_entity(
            self.0,
            eng,
            used_id,
            act_id,
            act_id,
            crate::entity::UseType::Toggle,
            0.0,
        );
        true
    }

    fn get_timeleft(&self, eng: &EngineApi<'_>) -> i32 {
        self.0.rules.time_left(eng)
    }

    fn send_hud_message(
        &mut self,
        slot: Option<u8>,
        eng: &mut EngineApi<'_>,
        style: &HudMessageStyle,
        text: &str,
    ) {
        if style.dhud {
            mod_hooks::send_dhud_message(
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
            mod_hooks::send_hud_message(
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

impl AmxxCsHooks for CsGame {
    fn get_user_money(&self, slot: u8) -> i32 {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| p.money)
    }

    fn set_user_money(&mut self, slot: u8, eng: &mut EngineApi<'_>, amount: i32, flash: bool) {
        GameStateAmxxHooks(&mut self.state).set_user_money(slot, eng, amount, flash);
    }

    fn get_user_team(&self, slot: u8) -> i32 {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| i32::from(p.team.id()))
    }

    fn set_user_team(&mut self, slot: u8, eng: &mut EngineApi<'_>, team: i32) {
        GameStateAmxxHooks(&mut self.state).set_user_team(slot, eng, team);
    }

    fn get_user_deaths(&self, slot: u8) -> i32 {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| p.deaths)
    }

    fn set_user_deaths(
        &mut self,
        slot: u8,
        eng: &mut EngineApi<'_>,
        deaths: i32,
        scoreboard: bool,
    ) {
        GameStateAmxxHooks(&mut self.state).set_user_deaths(slot, eng, deaths, scoreboard);
    }

    fn give_item(&mut self, slot: u8, eng: &mut EngineApi<'_>, item: &str) -> bool {
        GameStateAmxxHooks(&mut self.state).give_item(slot, eng, item)
    }

    fn strip_user_weapons(&mut self, slot: u8, eng: &mut EngineApi<'_>) {
        GameStateAmxxHooks(&mut self.state).strip_user_weapons(slot, eng);
    }

    fn get_user_armor(&self, slot: u8, _eng: &EngineApi<'_>) -> i32 {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .map_or(0, |p| p.armor.round() as i32)
    }

    fn set_user_armor(&mut self, slot: u8, eng: &mut EngineApi<'_>, armor: i32, armor_type: i32) {
        GameStateAmxxHooks(&mut self.state).set_user_armor(slot, eng, armor, armor_type);
    }

    fn set_user_health(&mut self, slot: u8, eng: &mut EngineApi<'_>, hp: f32) -> bool {
        GameStateAmxxHooks(&mut self.state).set_user_health(slot, eng, hp)
    }

    fn set_pev_health(&mut self, slot: u8, eng: &mut EngineApi<'_>, hp: f32) -> bool {
        GameStateAmxxHooks(&mut self.state).set_pev_health(slot, eng, hp)
    }

    fn set_user_maxspeed(&mut self, slot: u8, eng: &mut EngineApi<'_>, speed: f32) -> bool {
        GameStateAmxxHooks(&mut self.state).set_user_maxspeed(slot, eng, speed)
    }

    fn round_respawn(&mut self, slot: u8, eng: &mut EngineApi<'_>) -> bool {
        GameStateAmxxHooks(&mut self.state).round_respawn(slot, eng)
    }

    fn add_account(&mut self, slot: u8, eng: &mut EngineApi<'_>, delta: i32, flash: bool) {
        GameStateAmxxHooks(&mut self.state).add_account(slot, eng, delta, flash);
    }

    fn remove_all_items(&mut self, slot: u8, eng: &mut EngineApi<'_>, remove_suit: bool) {
        GameStateAmxxHooks(&mut self.state).remove_all_items(slot, eng, remove_suit);
    }

    fn get_active_weapon(&self, slot: u8) -> (i32, i32, i32) {
        let Some(p) = self
            .state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return (0, 0, 0);
        };
        let wid = p.active_item().map_or(0, |w| w as i32);
        let clip = mod_hooks::get_weapon_clip(&self.state, slot, 0).max(0);
        let bpammo = mod_hooks::get_user_bpammo(&self.state, slot, 0).max(0);
        (wid, clip, bpammo)
    }

    fn get_weapon_clip(&self, slot: u8, weapon_id: u8) -> i32 {
        mod_hooks::get_weapon_clip(&self.state, slot, weapon_id)
    }

    fn set_weapon_clip(&mut self, slot: u8, weapon_id: u8, clip: i32) {
        GameStateAmxxHooks(&mut self.state).set_weapon_clip(slot, weapon_id, clip);
    }

    fn get_user_bpammo(&self, slot: u8, weapon_id: u8) -> i32 {
        mod_hooks::get_user_bpammo(&self.state, slot, weapon_id)
    }

    fn set_user_bpammo(&mut self, slot: u8, eng: &mut EngineApi<'_>, weapon_id: u8, amount: i32) {
        GameStateAmxxHooks(&mut self.state).set_user_bpammo(slot, eng, weapon_id, amount);
    }

    fn get_member(&self, ent_index: u16, eng: &EngineApi<'_>, member: i32) -> i32 {
        if ent_index == 0 || ent_index > u16::from(eng.max_clients()) {
            return 0;
        }
        let slot = (ent_index - 1) as u8;
        let Some(p) = self
            .state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return 0;
        };
        match member {
            reapi_member::M_I_ACCOUNT => p.money,
            reapi_member::M_I_KEVLAR => match p.kevlar {
                ArmorType::None => CS_ARMOR_NONE,
                ArmorType::Vest => CS_ARMOR_KEVLAR,
                ArmorType::VestHelm => CS_ARMOR_VESTHELM,
            },
            reapi_member::M_B_HAS_DEFUSER => i32::from(p.has_defuser),
            reapi_member::M_B_HAS_NIGHTVISION => i32::from(p.has_night_vision()),
            reapi_member::M_I_TEAM => i32::from(p.team.id()),
            reapi_member::M_I_DEATHS => p.deaths,
            reapi_member::M_I_CLIP => mod_hooks::get_weapon_clip(&self.state, slot, 0).max(0),
            reapi_member::M_I_FRAGS => p.frags,
            reapi_member::M_FL_MAXSPEED => eng
                .ent(eng.client_edict(slot))
                .map_or(250.0f32, |v| v.max_speed)
                .to_bits() as i32,
            reapi_member::M_B_HAS_C4 => i32::from(p.has_c4),
            _ => 0,
        }
    }

    fn set_member(
        &mut self,
        ent_index: u16,
        eng: &mut EngineApi<'_>,
        member: i32,
        val: i32,
    ) -> bool {
        GameStateAmxxHooks(&mut self.state).set_member(ent_index, eng, member, val)
    }

    fn execute_ham(
        &mut self,
        func: HamFunction,
        ent_index: u16,
        eng: &mut EngineApi<'_>,
        args: &[i32],
    ) -> i32 {
        GameStateAmxxHooks(&mut self.state).execute_ham(func, ent_index, eng, args)
    }

    fn get_user_defuse(&self, slot: u8) -> bool {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.has_defuser)
    }

    fn set_user_defuse(&mut self, slot: u8, eng: &mut EngineApi<'_>, has: bool) {
        GameStateAmxxHooks(&mut self.state).set_user_defuse(slot, eng, has);
    }

    fn get_user_nvg(&self, slot: u8) -> bool {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.has_night_vision())
    }

    fn set_user_nvg(&mut self, slot: u8, eng: &mut EngineApi<'_>, has: bool) {
        GameStateAmxxHooks(&mut self.state).set_user_nvg(slot, eng, has);
    }

    fn get_user_model(&self, slot: u8, eng: &EngineApi<'_>) -> String {
        if let Some(custom) = self
            .state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .and_then(|p| p.custom_model.as_deref())
        {
            return custom.to_string();
        }
        eng.client_key(slot, "model").unwrap_or("").to_string()
    }

    fn set_user_model(&mut self, slot: u8, eng: &mut EngineApi<'_>, model: &str) {
        GameStateAmxxHooks(&mut self.state).set_user_model(slot, eng, model);
    }

    fn reset_user_model(&mut self, slot: u8, eng: &mut EngineApi<'_>) {
        GameStateAmxxHooks(&mut self.state).reset_user_model(slot, eng);
    }

    fn get_user_buyzone(&self, slot: u8) -> bool {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.signals.state() & crate::buy::SIGNAL_BUY != 0)
    }

    fn get_user_hasprim(&self, slot: u8) -> bool {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| !p.items[crate::inventory::PRIMARY_WEAPON_SLOT].is_empty())
    }

    fn get_user_vip(&self, slot: u8) -> bool {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.is_vip)
    }

    fn get_user_shield(&self, slot: u8) -> bool {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.owns_shield)
    }

    fn get_user_plant(&self, slot: u8) -> bool {
        self.state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| p.has_c4 && (p.signals.state() & crate::buy::SIGNAL_BOMB != 0))
    }

    fn get_weapon_silen(&self, slot: u8, weapon_id: u8) -> bool {
        let Some(p) = self
            .state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return false;
        };
        let wid = if weapon_id == 0 {
            let Some(active) = p.active_item else {
                return false;
            };
            active
        } else {
            let Some(w) = WeaponId::from_i32(i32::from(weapon_id)) else {
                return false;
            };
            w
        };
        let Some((s, i)) = p.find_item(wid) else {
            return false;
        };
        let state = p.items[s][i].weapon.weapon_state;
        match wid {
            WeaponId::Usp => state & WPNSTATE_USP_SILENCED != 0,
            WeaponId::M4a1 => state & WPNSTATE_M4A1_SILENCED != 0,
            _ => false,
        }
    }

    fn set_weapon_silen(&mut self, slot: u8, weapon_id: u8, silen: bool) {
        GameStateAmxxHooks(&mut self.state).set_weapon_silen(slot, weapon_id, silen);
    }

    fn get_weapon_burst(&self, slot: u8, weapon_id: u8) -> bool {
        let Some(p) = self
            .state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        else {
            return false;
        };
        let wid = if weapon_id == 0 {
            let Some(active) = p.active_item else {
                return false;
            };
            active
        } else {
            let Some(w) = WeaponId::from_i32(i32::from(weapon_id)) else {
                return false;
            };
            w
        };
        let Some((s, i)) = p.find_item(wid) else {
            return false;
        };
        let state = p.items[s][i].weapon.weapon_state;
        match wid {
            WeaponId::Glock18 => state & WPNSTATE_GLOCK18_BURST_MODE != 0,
            WeaponId::Famas => state & WPNSTATE_FAMAS_BURST_MODE != 0,
            _ => false,
        }
    }

    fn set_weapon_burst(&mut self, slot: u8, weapon_id: u8, burst: bool) {
        GameStateAmxxHooks(&mut self.state).set_weapon_burst(slot, weapon_id, burst);
    }

    fn get_user_frags(&self, slot: u8, eng: &EngineApi<'_>) -> i32 {
        if let Some(p) = self
            .state
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
        {
            return p.frags;
        }
        eng.ent(eng.client_edict(slot))
            .map_or(0, |v| v.frags as i32)
    }

    fn set_user_frags(&mut self, slot: u8, eng: &mut EngineApi<'_>, frags: i32) {
        GameStateAmxxHooks(&mut self.state).set_user_frags(slot, eng, frags);
    }

    fn set_user_footsteps(&mut self, slot: u8, eng: &mut EngineApi<'_>, silent: bool) {
        GameStateAmxxHooks(&mut self.state).set_user_footsteps(slot, eng, silent);
    }

    fn slap_user(&mut self, slot: u8, eng: &mut EngineApi<'_>, power: i32, rnd: bool) -> bool {
        GameStateAmxxHooks(&mut self.state).slap_user(slot, eng, power, rnd)
    }

    fn reset_max_speed(&mut self, slot: u8, eng: &mut EngineApi<'_>) -> bool {
        GameStateAmxxHooks(&mut self.state).reset_max_speed(slot, eng)
    }

    fn use_entity(&mut self, used: u16, activator: u16, eng: &mut EngineApi<'_>) -> bool {
        GameStateAmxxHooks(&mut self.state).use_entity(used, activator, eng)
    }

    fn get_timeleft(&self, eng: &EngineApi<'_>) -> i32 {
        self.state.rules.time_left(eng)
    }

    fn send_hud_message(
        &mut self,
        slot: Option<u8>,
        eng: &mut EngineApi<'_>,
        style: &HudMessageStyle,
        text: &str,
    ) {
        GameStateAmxxHooks(&mut self.state).send_hud_message(slot, eng, style, text);
    }
}
