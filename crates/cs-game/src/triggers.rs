//! Trigger brushes, relays, counters, autos, teleports, point markers, and `infodecal`
//! ported from ReGameDLL_CS (`triggers.cpp`, `effects.cpp`, `subs.cpp`).

use cs_engine::consts::{
    EF_NODRAW, FL_BASEVELOCITY, FL_CLIENT, FL_KILLME, FL_MONSTER, FL_ONGROUND, MOVETYPE_NONE,
    SOLID_NOT, SOLID_TRIGGER,
};
use cs_engine::{EdictId, EngineApi, MsgDest};
use cs_proto48::tempent;
use glam::Vec3;

use crate::GameState;
use crate::entity::{GameEntity, UseType};
use crate::menus::atoi;
use crate::player::{self, dmg, player_slot};
use crate::targets::{find_by_targetname, is_master_triggered, use_targets};
use crate::world::{atof, brush_model_number, set_movedir};

const CHAN_VOICE: u8 = 2;

const SF_TRIGGER_ALLOWMONSTERS: u32 = 1 << 0;
const SF_TRIGGER_NOCLIENTS: u32 = 1 << 1;
const SF_TRIGGER_PUSHABLES: u32 = 1 << 2;

const SF_TRIGGER_HURT_TARGETONCE: u32 = 1 << 0;
const SF_TRIGGER_HURT_START_OFF: u32 = 1 << 1;
const SF_TRIGGER_HURT_NO_CLIENTS: u32 = 1 << 3;
const SF_TRIGGER_HURT_CLIENTONLYFIRE: u32 = 1 << 4;
const SF_TRIGGER_HURT_CLIENTONLYTOUCH: u32 = 1 << 5;
const DMG_RADIATION: u32 = 1 << 18;

const SF_TRIGGER_PUSH_ONCE: u32 = 1 << 0;
const SF_TRIGGER_PUSH_START_OFF: u32 = 1 << 1;

const SF_RELAY_FIREONCE: u32 = 1 << 0;
const SF_COUNT_NOMESSAGE: u32 = 1 << 0;
const SF_AUTO_FIREONCE: u32 = 1 << 0;

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn spawn_brush_trigger(eng: &mut EngineApi<'_>, id: EdictId) -> bool {
    let showtriggers = eng.cvar_f32("showtriggers") != 0.0;
    let has_coll = eng.has_world_collision();
    let Some(v) = eng.ent_mut(id) else {
        return false;
    };
    if brush_model_number(&v.model).is_none()
        && (v.maxs - v.mins).length_squared() == 0.0
        && has_coll
    {
        return false;
    }
    v.solid = SOLID_TRIGGER;
    v.movetype = MOVETYPE_NONE;
    if !showtriggers {
        v.effects |= EF_NODRAW;
    }
    eng.link_entity(id, false);
    true
}

fn can_touch_trigger(
    g: &GameState,
    eng: &EngineApi<'_>,
    trigger_id: EdictId,
    other: EdictId,
) -> bool {
    let Some(tv) = eng.ent(trigger_id) else {
        return false;
    };
    let Some(ov) = eng.ent(other) else {
        return false;
    };
    if ov.flags & FL_KILLME != 0 {
        return false;
    }
    let sf = tv.spawnflags;
    let is_player = player_slot(g, eng, other).is_some();
    if is_player {
        return sf & SF_TRIGGER_NOCLIENTS == 0;
    }
    if ov.classname == "func_pushable" {
        return sf & SF_TRIGGER_PUSHABLES != 0;
    }
    sf & SF_TRIGGER_ALLOWMONSTERS != 0
}

/// Base `trigger` brush placeholder (`CBaseTrigger`).
#[derive(Default)]
pub(crate) struct TriggerBase {
    master: String,
}

impl GameEntity for TriggerBase {
    fn classname(&self) -> &'static str {
        "trigger"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        spawn_brush_trigger(eng, id)
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if can_touch_trigger(g, eng, id, other)
            && is_master_triggered(g, eng, &self.master, Some(other))
        {
            use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
        }
    }
}

/// `trigger_multiple` (`CTriggerMultiple`): fires targets repeatedly with configurable `wait` cooldown.
#[derive(Default)]
pub(crate) struct TriggerMultiple {
    master: String,
    wait: f32,
    locked_until: f64,
    /// `pev->noise` (key `noise`): played from the trigger when it fires.
    noise: String,
    /// `pev->message`: shown to the player that fired it (`UTIL_ShowMessage`).
    message: String,
}

impl GameEntity for TriggerMultiple {
    fn classname(&self) -> &'static str {
        "trigger_multiple"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        self.wait = key_str(keys, "wait").map_or(0.2, atof);
        self.locked_until = 0.0;
        self.noise = key_str(keys, "noise").unwrap_or("").to_string();
        self.message = key_str(keys, "message").unwrap_or("").to_string();
        spawn_brush_trigger(eng, id)
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        self.activate(g, eng, id, Some(other));
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        self.activate(g, eng, id, activator);
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.locked_until = 0.0;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_TRIGGER;
            v.nextthink = 0.0;
        }
        eng.link_entity(id, false);
    }
}

impl TriggerMultiple {
    fn activate(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
    ) {
        if let Some(other) = activator
            && !can_touch_trigger(g, eng, id, other)
        {
            return;
        }
        let now = eng.time();
        if now < self.locked_until {
            return;
        }
        if !is_master_triggered(g, eng, &self.master, activator) {
            return;
        }
        if self.wait >= 0.0 {
            self.locked_until = now + f64::from(self.wait.max(0.05));
        } else {
            if let Some(v) = eng.ent_mut(id) {
                v.solid = SOLID_NOT;
            }
            eng.link_entity(id, false);
        }
        // `ActivateMultiTrigger` (mp.dll 0x100b1de0): the sound, the targets, then the message
        // for a player.
        if !self.noise.is_empty() {
            eng.emit_sound(
                id,
                CHAN_VOICE,
                &self.noise,
                1.0,
                crate::player::ATTN_NORM,
                crate::player::PITCH_NORM,
            );
        }
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
        if !self.message.is_empty()
            && let Some(slot) = activator.and_then(|a| player_slot(g, eng, a))
            && !eng.is_fake_client(slot as u8)
        {
            crate::messages::hud_text(eng, MsgDest::One(slot as u8), &self.message);
        }
    }
}

/// `trigger_once` (`CTriggerOnce`): fires targets once and disables until round restart.
#[derive(Default)]
pub(crate) struct TriggerOnce {
    master: String,
    fired: bool,
}

impl GameEntity for TriggerOnce {
    fn classname(&self) -> &'static str {
        "trigger_once"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        self.fired = false;
        spawn_brush_trigger(eng, id)
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if can_touch_trigger(g, eng, id, other) {
            self.fire_once(g, eng, id, Some(other));
        }
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        self.fire_once(g, eng, id, activator);
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.fired = false;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_TRIGGER;
        }
        eng.link_entity(id, false);
    }
}

impl TriggerOnce {
    fn fire_once(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
    ) {
        if self.fired || !is_master_triggered(g, eng, &self.master, activator) {
            return;
        }
        self.fired = true;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
        }
        eng.link_entity(id, false);
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
    }
}

/// `trigger_hurt` (`CTriggerHurt`): hurts touching entities (`dmg`, toggleable, reset on restart).
#[derive(Default)]
pub(crate) struct TriggerHurt {
    master: String,
    damage: f32,
    bits: u32,
    next_hurt: f64,
    active: bool,
    fired_target: bool,
}

impl GameEntity for TriggerHurt {
    fn classname(&self) -> &'static str {
        "trigger_hurt"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        self.damage = key_str(keys, "dmg").map_or(10.0, atof);
        self.bits = key_str(keys, "damagetype").map_or(dmg::GENERIC, |v| atoi(v) as u32);
        self.next_hurt = 0.0;
        self.fired_target = false;
        if !spawn_brush_trigger(eng, id) {
            return false;
        }
        let start_off = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_TRIGGER_HURT_START_OFF != 0);
        self.active = !start_off;
        if start_off {
            if let Some(v) = eng.ent_mut(id) {
                v.solid = SOLID_NOT;
            }
            eng.link_entity(id, false);
        } else if self.bits & DMG_RADIATION != 0 {
            let due = eng.time() + 0.25;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = due;
            }
        }
        true
    }

    fn use_(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        _value: f32,
    ) {
        self.active = match use_type {
            UseType::On => true,
            UseType::Off => false,
            _ => !self.active,
        };
        let due = if self.active && self.bits & DMG_RADIATION != 0 {
            eng.time() + 0.25
        } else {
            0.0
        };
        if let Some(v) = eng.ent_mut(id) {
            v.solid = if self.active {
                SOLID_TRIGGER
            } else {
                SOLID_NOT
            };
            v.nextthink = due;
        }
        eng.link_entity(id, false);
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.active || self.bits & DMG_RADIATION == 0 {
            return;
        }
        let Some((absmin, absmax)) = eng.ent(id).map(|v| (v.absmin, v.absmax)) else {
            return;
        };
        for slot in 0..g.players.len() {
            if !g.players[slot].as_ref().is_some_and(|p| p.alive) {
                continue;
            }
            let pid = eng.client_edict(slot as u8);
            let Some(pos) = eng.ent(pid).map(|v| v.origin + (v.mins + v.maxs) * 0.5) else {
                continue;
            };
            let closest = pos.clamp(absmin, absmax);
            let dist = (pos - closest).length();
            if dist < 1000.0
                && let Some(p) = g.players[slot].as_mut()
            {
                p.geiger_range = p.geiger_range.min(dist);
            }
        }
        let due = eng.time() + 0.25;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if !self.active {
            return;
        }
        if self.bits & DMG_RADIATION != 0
            && let Some(slot) = player_slot(g, eng, other)
            && let Some(p) = g.players.get_mut(slot).and_then(Option::as_mut)
        {
            p.geiger_range = 0.0;
        }
        let now = eng.time();
        if now < self.next_hurt {
            return;
        }
        let sf = eng.ent(id).map_or(0, |v| v.spawnflags);
        let is_player = player_slot(g, eng, other).is_some();
        if (sf & SF_TRIGGER_HURT_NO_CLIENTS != 0 && is_player)
            || (sf & SF_TRIGGER_HURT_CLIENTONLYTOUCH != 0 && !is_player)
        {
            return;
        }
        if !is_master_triggered(g, eng, &self.master, Some(other)) {
            return;
        }
        let half_damage = self.damage * 0.5;
        if let Some(slot) = player_slot(g, eng, other) {
            player::take_damage(
                g,
                eng,
                slot as u8,
                Some(id),
                Some(id),
                half_damage,
                self.bits,
            );
        } else {
            crate::entity::take_damage_of(
                g,
                eng,
                other,
                Some(id),
                Some(id),
                half_damage,
                self.bits,
            );
        }
        self.next_hurt = now + 0.5;
        if (sf & SF_TRIGGER_HURT_CLIENTONLYFIRE == 0 || is_player)
            && !(sf & SF_TRIGGER_HURT_TARGETONCE != 0 && self.fired_target)
        {
            self.fired_target = true;
            use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.next_hurt = 0.0;
        self.fired_target = false;
        let start_off = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_TRIGGER_HURT_START_OFF != 0);
        self.active = !start_off;
        let due = if self.active && self.bits & DMG_RADIATION != 0 {
            eng.time() + 0.25
        } else {
            0.0
        };
        if let Some(v) = eng.ent_mut(id) {
            v.solid = if self.active {
                SOLID_TRIGGER
            } else {
                SOLID_NOT
            };
            v.nextthink = due;
        }
        eng.link_entity(id, false);
    }
}

/// `trigger_push` (`CTriggerPush`): accelerates touching entities along `movedir * speed`.
#[derive(Default)]
pub(crate) struct TriggerPush {
    master: String,
    speed: f32,
    active: bool,
}

impl GameEntity for TriggerPush {
    fn classname(&self) -> &'static str {
        "trigger_push"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        self.speed = key_str(keys, "speed").map_or(100.0, atof);
        if !spawn_brush_trigger(eng, id) {
            return false;
        }
        let start_off = if let Some(v) = eng.ent_mut(id) {
            set_movedir(v);
            v.spawnflags & SF_TRIGGER_PUSH_START_OFF != 0
        } else {
            false
        };
        self.active = !start_off;
        if start_off {
            if let Some(v) = eng.ent_mut(id) {
                v.solid = SOLID_NOT;
            }
            eng.link_entity(id, false);
        }
        true
    }

    fn use_(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        _value: f32,
    ) {
        self.active = match use_type {
            UseType::On => true,
            UseType::Off => false,
            _ => !self.active,
        };
        if let Some(v) = eng.ent_mut(id) {
            v.solid = if self.active {
                SOLID_TRIGGER
            } else {
                SOLID_NOT
            };
        }
        eng.link_entity(id, false);
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if !self.active || !can_touch_trigger(g, eng, id, other) {
            return;
        }
        if !is_master_triggered(g, eng, &self.master, Some(other)) {
            return;
        }
        let Some((dir, sf)) = eng.ent(id).map(|v| (v.movedir, v.spawnflags)) else {
            return;
        };
        let push = dir * self.speed;
        crate::kz::on_player_push(g, eng, other);
        if sf & SF_TRIGGER_PUSH_ONCE != 0 {
            if let Some(ov) = eng.ent_mut(other) {
                ov.velocity += push;
            }
            self.active = false;
            if let Some(v) = eng.ent_mut(id) {
                v.solid = SOLID_NOT;
            }
            eng.link_entity(id, false);
        } else if let Some(ov) = eng.ent_mut(other) {
            if ov.flags & FL_BASEVELOCITY != 0 {
                ov.basevelocity += push;
            } else {
                ov.basevelocity = push;
            }
            ov.flags |= FL_BASEVELOCITY;
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let start_off = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_TRIGGER_PUSH_START_OFF != 0);
        self.active = !start_off;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = if self.active {
                SOLID_TRIGGER
            } else {
                SOLID_NOT
            };
        }
        eng.link_entity(id, false);
    }
}

/// `trigger_teleport` (`CTriggerTeleport`): teleports touching entities to `target` (`info_teleport_destination`).
#[derive(Default)]
pub(crate) struct TriggerTeleport {
    master: String,
}

impl GameEntity for TriggerTeleport {
    fn classname(&self) -> &'static str {
        "trigger_teleport"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        spawn_brush_trigger(eng, id)
    }

    /// `CBaseTrigger::TeleportTouch` (retail mp.dll `0x100b5285`): only clients and monsters,
    /// the master, the trigger's `ALLOWMONSTERS`/`NOCLIENTS` flags, then the toucher is put at
    /// the destination with `origin.z - mins.z + 1` for a player (feet on the floor, standing or
    /// ducking), `FL_ONGROUND` cleared, the destination's angles (`v_angle` too for a player),
    /// `fixangle` 1 and no velocity.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        let Some(tv_flags) = eng.ent(id).map(|v| v.spawnflags) else {
            return;
        };
        let Some(other_flags) = eng.ent(other).map(|v| v.flags) else {
            return;
        };
        if other_flags & (FL_CLIENT | FL_MONSTER) == 0 {
            return;
        }
        if !is_master_triggered(g, eng, &self.master, Some(other)) {
            return;
        }
        let is_player = player_slot(g, eng, other).is_some();
        if tv_flags & SF_TRIGGER_ALLOWMONSTERS == 0 && other_flags & FL_MONSTER != 0 {
            return;
        }
        if tv_flags & SF_TRIGGER_NOCLIENTS != 0 && is_player {
            return;
        }
        let target = eng.ent(id).map(|v| v.target.clone()).unwrap_or_default();
        let Some(dest) = find_by_targetname(eng, None, &target) else {
            return;
        };
        let Some((dest_origin, dest_angles)) = eng.ent(dest).map(|v| (v.origin, v.angles)) else {
            return;
        };
        let mut spot = dest_origin;
        if is_player && let Some(ov) = eng.ent(other) {
            // Origin adjustment: feet (not the origin) go to the destination.
            spot.z -= ov.mins.z;
        }
        spot.z += 1.0;
        let keep_vel = eng.cvar_f32("sv_kz_keep_teleport_vel") != 0.0;
        crate::kz::on_player_teleport(g, eng, other);
        if let Some(ov) = eng.ent_mut(other) {
            ov.flags &= !FL_ONGROUND;
        }
        eng.set_origin(other, spot);
        if let Some(ov) = eng.ent_mut(other) {
            if !keep_vel {
                ov.velocity = Vec3::ZERO;
                ov.basevelocity = Vec3::ZERO;
            }
            ov.angles = dest_angles;
            if is_player {
                ov.v_angle = dest_angles;
            }
            ov.fixangle = 1;
        }
    }
}

/// `trigger_gravity` (`CTriggerGravity`): applies configured `gravity` multiplier to touching players.
#[derive(Default)]
pub(crate) struct TriggerGravity {
    master: String,
    gravity: f32,
}

impl GameEntity for TriggerGravity {
    fn classname(&self) -> &'static str {
        "trigger_gravity"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        self.gravity = key_str(keys, "gravity").map_or(1.0, atof);
        spawn_brush_trigger(eng, id)
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if !can_touch_trigger(g, eng, id, other)
            || !is_master_triggered(g, eng, &self.master, Some(other))
        {
            return;
        }
        if let Some(ov) = eng.ent_mut(other) {
            ov.gravity = self.gravity;
        }
    }
}

/// `trigger_relay` (`CTriggerRelay`): translates incoming `use_` into a configured `UseType`.
#[derive(Default)]
pub(crate) struct TriggerRelay {
    trigger_type: UseType,
    fired: bool,
}

impl GameEntity for TriggerRelay {
    fn classname(&self) -> &'static str {
        "trigger_relay"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, _eng: &mut EngineApi<'_>, _id: EdictId, keys: &[(String, String)]) -> bool {
        self.trigger_type = match key_str(keys, "triggerstate").map_or(0, atoi) {
            1 => UseType::On,
            2 => UseType::Toggle,
            _ => UseType::Off,
        };
        self.fired = false;
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        if self.fired {
            return;
        }
        if eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_RELAY_FIREONCE != 0)
        {
            self.fired = true;
        }
        use_targets(g, eng, id, activator, self.trigger_type, 0.0);
    }

    fn restart(&mut self, _g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.fired = false;
    }
}

/// `trigger_counter` (`CTriggerCounter`): decrements `count` on each `use_`, firing `target` at zero.
#[derive(Default)]
pub(crate) struct TriggerCounter {
    initial_count: i32,
    remaining: i32,
    master: String,
}

impl GameEntity for TriggerCounter {
    fn classname(&self) -> &'static str {
        "trigger_counter"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, _eng: &mut EngineApi<'_>, _id: EdictId, keys: &[(String, String)]) -> bool {
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        let count = key_str(keys, "count").map_or(2, atoi).max(1);
        self.initial_count = count;
        self.remaining = count;
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        if self.remaining <= 0 || !is_master_triggered(g, eng, &self.master, activator) {
            return;
        }
        self.remaining -= 1;
        let sf = eng.ent(id).map_or(0, |v| v.spawnflags);
        if self.remaining > 0 {
            if sf & SF_COUNT_NOMESSAGE == 0
                && let Some(slot) = activator.and_then(|a| player_slot(g, eng, a))
            {
                eng.center_print(slot as u8, &format!("{} more to go...", self.remaining));
            }
            return;
        }
        if sf & SF_COUNT_NOMESSAGE == 0
            && let Some(slot) = activator.and_then(|a| player_slot(g, eng, a))
        {
            eng.center_print(slot as u8, "Sequence completed!");
        }
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
    }

    fn restart(&mut self, _g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.remaining = self.initial_count;
    }
}

/// `trigger_changetarget` (`CTriggerChangeTarget`): rewrites `v.target` on entities matching `target`.
#[derive(Default)]
pub(crate) struct TriggerChangeTarget {
    new_target: String,
    initial_targets: Vec<(EdictId, String)>,
}

impl GameEntity for TriggerChangeTarget {
    fn classname(&self) -> &'static str {
        "trigger_changetarget"
    }

    fn spawn(&mut self, _eng: &mut EngineApi<'_>, _id: EdictId, keys: &[(String, String)]) -> bool {
        self.new_target = key_str(keys, "m_iszNewTarget").unwrap_or("").to_string();
        self.initial_targets.clear();
        true
    }

    fn use_(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        let Some(target) = eng.ent(id).map(|v| v.target.clone()) else {
            return;
        };
        let mut after = None;
        while let Some(e) = find_by_targetname(eng, after, &target) {
            after = Some(e);
            if let Some(ev) = eng.ent_mut(e) {
                if !self.initial_targets.iter().any(|(saved, _)| *saved == e) {
                    self.initial_targets.push((e, ev.target.clone()));
                }
                ev.target.clone_from(&self.new_target);
            }
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, _id: EdictId) {
        for (e, old_target) in self.initial_targets.drain(..) {
            if let Some(ev) = eng.ent_mut(e) {
                ev.target = old_target;
            }
        }
    }
}

/// `trigger_auto` (`CAutoTrigger`): fires automatically right after map load/round restart.
#[derive(Default)]
pub(crate) struct TriggerAuto {
    globalstate: String,
    trigger_type: UseType,
    fired: bool,
}

impl GameEntity for TriggerAuto {
    fn classname(&self) -> &'static str {
        "trigger_auto"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.globalstate = key_str(keys, "globalstate").unwrap_or("").to_string();
        self.trigger_type = match key_str(keys, "triggerstate").map_or(2, atoi) {
            0 => UseType::Off,
            1 => UseType::On,
            _ => UseType::Toggle,
        };
        self.fired = false;
        let due = eng.time() + 0.1;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
        true
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.fired {
            return;
        }
        if !self.globalstate.is_empty()
            && g.global_states.get(&self.globalstate).copied().unwrap_or(0) != 1
        {
            let due = eng.time() + 0.1;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = due;
            }
            return;
        }
        if eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_AUTO_FIREONCE != 0)
        {
            self.fired = true;
        }
        use_targets(g, eng, id, None, self.trigger_type, 0.0);
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_AUTO_FIREONCE == 0)
        {
            self.fired = false;
            let due = eng.time() + 0.1;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = due;
            }
        }
    }
}

/// `trigger_cdaudio` (`CTriggerCDAudio`) and `target_cdaudio` (`CTargetCDAudio`): plays a CD audio track.
#[derive(Default)]
pub(crate) struct TriggerCdAudio {
    class: &'static str,
    track: i32,
    played: bool,
}

impl TriggerCdAudio {
    pub(crate) fn new(class: &'static str) -> Self {
        Self {
            class,
            track: -1,
            played: false,
        }
    }

    fn play(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
    ) {
        if self.played {
            return;
        }
        self.played = true;
        let cmd = if self.track < 0 {
            "cd stop\n".to_string()
        } else {
            format!("cd play {}\n", self.track)
        };
        if let Some(slot) = activator.and_then(|a| player_slot(g, eng, a)) {
            eng.stufftext(slot as u8, &cmd);
        } else {
            for slot in 0..eng.max_clients() {
                if g.players[usize::from(slot)].is_some() {
                    eng.stufftext(slot, &cmd);
                }
            }
        }
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
        }
    }
}

impl GameEntity for TriggerCdAudio {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.track = key_str(keys, "health").map_or(-1, atoi);
        self.played = false;
        if self.class == "trigger_cdaudio" {
            spawn_brush_trigger(eng, id)
        } else {
            true
        }
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.class == "trigger_cdaudio" && player_slot(g, eng, other).is_some() {
            self.play(g, eng, id, Some(other));
        }
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        self.play(g, eng, id, activator);
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.played = false;
        if self.class == "trigger_cdaudio"
            && let Some(v) = eng.ent_mut(id)
        {
            v.solid = SOLID_TRIGGER;
        }
    }
}

/// `info_teleport_destination` (`CPointEntity`): destination marker for `trigger_teleport`.
pub(crate) struct InfoTeleportDestination;
impl GameEntity for InfoTeleportDestination {
    fn classname(&self) -> &'static str {
        "info_teleport_destination"
    }
}

/// `info_intermission` (`CInfoIntermission`): intermission camera spot.
pub(crate) struct InfoIntermission;
impl GameEntity for InfoIntermission {
    fn classname(&self) -> &'static str {
        "info_intermission"
    }
}

/// `info_null` (`CNullEntity`): removes itself immediately at spawn time (baked compile helper).
pub(crate) struct InfoNull;
impl GameEntity for InfoNull {
    fn classname(&self) -> &'static str {
        "info_null"
    }
    fn spawn(
        &mut self,
        _eng: &mut EngineApi<'_>,
        _id: EdictId,
        _keys: &[(String, String)],
    ) -> bool {
        false
    }
}

/// `SF_DECAL_NOTINDEATHMATCH` (`CDecal`): the decal is not made in a multiplayer game.
const SF_DECAL_NOTINDEATHMATCH: u32 = 2048;

/// `infodecal` (`CDecal`, `mp.dll`): a decal on the world or on the brush entity at its origin.
/// Without a `targetname` it sprays itself on at its first think (`StaticDecal`, into the sign-on
/// data) and goes; with one, `Use` sends it to everyone (`TriggerDecal`, `TE_BSPDECAL`) and it
/// goes 0.1 s later.
#[derive(Default)]
pub(crate) struct InfoDecal {
    /// `pev->skin`: the decal's index.
    decal: u16,
    named: bool,
    removing: bool,
}

impl InfoDecal {
    /// The `TE_BSPDECAL` for the brush at `pev->origin`: `UTIL_TraceLine(origin - 5, origin + 5,
    /// ignore_monsters)` names the entity it hit (0 for the world) and, for an entity, its model.
    fn bsp_decal(&self, eng: &EngineApi<'_>, id: EdictId) -> Option<tempent::TempEntity> {
        let origin = eng.ent(id)?.origin;
        let tr = eng.trace_line(
            origin - Vec3::splat(5.0),
            origin + Vec3::splat(5.0),
            cs_engine::MoveFilter::NoMonsters,
            Some(id),
        );
        let (entity, model) = match tr.ent {
            Some(hit) if hit.index != 0 => {
                (hit.index, eng.ent(hit).map(|v| v.modelindex))
            }
            _ => (0, None),
        };
        Some(tempent::bsp_decal(origin, self.decal, entity, model))
    }
}

impl GameEntity for InfoDecal {
    fn classname(&self) -> &'static str {
        "infodecal"
    }

    /// `CDecal::KeyValue` (`texture` is a decal name) and `Spawn`. Retail frees the entity
    /// at once for a decal it cannot find (`pev->skin < 0`) and for `SF_DECAL_NOTINDEATHMATCH`;
    /// here that happens at its first think, so the edict numbers of the entities after it do
    /// not move (the decal table the server knows is not retail's complete one).
    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let index = eng.decal_index(key_str(keys, "texture").unwrap_or(""));
        let flags = eng.ent(id).map_or(0, |v| v.spawnflags);
        let now = eng.time();
        self.removing = index < 0 || flags & SF_DECAL_NOTINDEATHMATCH != 0;
        self.decal = index.max(0) as u16;
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.skin = index.clamp(-1, i32::from(i16::MAX)) as i16;
        self.named = !v.targetname.is_empty();
        if self.removing || !self.named {
            v.nextthink = now;
        }
        true
    }

    /// `CDecal::StaticDecal` and `SUB_Remove`.
    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.removing
            && !self.named
            && let Some(te) = self.bsp_decal(eng, id)
        {
            eng.send_temp_entity(MsgDest::Init, &te);
        }
        eng.remove_entity(id);
    }

    /// `CDecal::TriggerDecal`.
    fn use_(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        if self.removing {
            return;
        }
        if let Some(te) = self.bsp_decal(eng, id) {
            eng.send_temp_entity(MsgDest::Broadcast, &te);
        }
        self.removing = true;
        let due = eng.time() + 0.1;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }
}

/// `trigger_autosave` and `trigger_endsection` (`CTriggerSave`, `CTriggerEndSection`): single
/// player triggers that remove themselves on spawn when the game rules are multiplayer (retail
/// mp.dll 0x100b5110 and 0x100b4ea0 `REMOVE_ENTITY`; CS is always multiplayer).
pub(crate) struct RemovedInMultiplayer(pub(crate) &'static str);

impl GameEntity for RemovedInMultiplayer {
    fn classname(&self) -> &'static str {
        self.0
    }

    fn spawn(&mut self, _eng: &mut EngineApi<'_>, _id: EdictId, _keys: &[(String, String)]) -> bool {
        false
    }
}

/// `trigger_transition` (`CTriggerVolume` as retail mp.dll 0x100b5170 spawns it): not solid, not
/// moving, and it drops its model once the model has set its size. It does nothing else.
pub(crate) struct TriggerTransition;

impl GameEntity for TriggerTransition {
    fn classname(&self) -> &'static str {
        "trigger_transition"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        let Some(model) = eng.ent_mut(id).map(|v| {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.model.clone()
        }) else {
            return false;
        };
        if !model.is_empty() {
            eng.set_model(id, &model);
        }
        if let Some(v) = eng.ent_mut(id) {
            v.model.clear();
            v.modelindex = 0;
        }
        true
    }
}

/// `trigger_changelevel` (`CChangeLevel`, retail mp.dll 0x100b4ae0): an ordinary trigger whose
/// touch by a player (and use, when it has a targetname) calls `ChangeLevelNow`, which returns at
/// once under multiplayer rules (`IsMultiplayer`), so in this game it changes nothing.
#[derive(Default)]
pub(crate) struct TriggerChangeLevel {
    map_name: String,
    landmark: String,
}

impl GameEntity for TriggerChangeLevel {
    fn classname(&self) -> &'static str {
        "trigger_changelevel"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.map_name = key_str(keys, "map").unwrap_or("").to_string();
        self.landmark = key_str(keys, "landmark").unwrap_or("").to_string();
        spawn_brush_trigger(eng, id)
    }
}

/// `trigger_monsterjump` (`CTriggerMonsterJump`, retail mp.dll 0x100b4fb0): a trigger that only
/// monsters touch; with a targetname it starts off and `Use` toggles it.
#[derive(Default)]
pub(crate) struct TriggerMonsterJump;

impl GameEntity for TriggerMonsterJump {
    fn classname(&self) -> &'static str {
        "trigger_monsterjump"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        if let Some(v) = eng.ent_mut(id) {
            set_movedir(v);
        }
        if !spawn_brush_trigger(eng, id) {
            return false;
        }
        let named = eng.ent_mut(id).is_some_and(|v| {
            v.nextthink = 0.0;
            v.speed = 200.0;
            !v.targetname.is_empty()
        });
        if named {
            if let Some(v) = eng.ent_mut(id) {
                v.solid = SOLID_NOT;
            }
            eng.link_entity(id, false);
        }
        true
    }

    /// `CBaseTrigger::ToggleUse` (only a trigger with a targetname has it).
    fn use_(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        if v.targetname.is_empty() {
            return;
        }
        v.solid = if v.solid == SOLID_NOT {
            SOLID_TRIGGER
        } else {
            SOLID_NOT
        };
        eng.link_entity(id, false);
    }
}
