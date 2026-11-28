//! Trigger brushes, relays, counters, autos, teleports, point markers, and `infodecal`
//! ported from ReGameDLL_CS (`triggers.cpp`, `effects.cpp`, `subs.cpp`).

use cs_engine::consts::{
    EF_NODRAW, FL_BASEVELOCITY, FL_CLIENT, FL_KILLME, FL_MONSTER, FL_ONGROUND, FL_SPECTATOR,
    MOVETYPE_FOLLOW, MOVETYPE_NOCLIP, MOVETYPE_NONE, MOVETYPE_PUSH, SOLID_BSP, SOLID_NOT,
    SOLID_TRIGGER,
};
use cs_engine::{EdictId, EngineApi, MsgDest};
use cs_proto48::tempent;
use glam::Vec3;

use crate::GameState;
use crate::entity::{GameEntity, UseType};
use crate::menus::atoi;
use crate::player::{self, player_slot};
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

/// `trigger_hurt` (`CTriggerHurt`) of retail `mp.dll`: `Spawn` 0x100b4f10, `KeyValue`
/// (`CBaseTrigger`) 0x100b3370, `HurtTouch` 0x100b2ea0, `ToggleUse` 0x100b54e0 and
/// `RadiationThink` 0x100b4300. The class has no `Restart`, so a new round does not reset it.
#[derive(Default)]
pub(crate) struct TriggerHurt {
    /// `m_bitsDamageInflict` (`damagetype`).
    bits: u32,
    /// `pev->dmg` (`damage`, or the `dmg` entvars key).
    damage: f32,
    /// `pev->dmgtime`: the end of the half second after a hurt.
    dmgtime: f32,
    /// `pev->pain_finished`: the time of the last hurt.
    pain_finished: f32,
    /// `pev->impulse`: the players (bit `entindex - 1`) hurt in the current half second.
    hurt_mask: u32,
    /// `pev->target` was cleared by `SF_TRIGGER_HURT_TARGETONCE`.
    target_spent: bool,
    /// The mapper gave a target (`pev->target`).
    has_target: bool,
    /// The mapper gave a `targetname`: only then has the trigger a `Use` (`ToggleUse`).
    usable: bool,
}

/// `IsPlayer()` of the entity `id`: a client that is not a spectator
/// (`CBasePlayer::IsPlayer` 0x1001f420 is `!(flags & FL_SPECTATOR)`).
fn is_player_not_spectator(g: &GameState, eng: &EngineApi<'_>, id: EdictId) -> bool {
    player_slot(g, eng, id).is_some() && eng.ent(id).is_some_and(|v| v.flags & FL_SPECTATOR == 0)
}

impl GameEntity for TriggerHurt {
    fn classname(&self) -> &'static str {
        "trigger_hurt"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        // `CBaseTrigger::KeyValue`: `damage` and `damagetype`; an unhandled `dmg` is written
        // into `pev->dmg` by the engine (the later of the two keys wins). No default.
        self.damage = 0.0;
        for (k, v) in keys {
            if k == "damage" || k == "dmg" {
                self.damage = atof(v);
            }
        }
        self.bits = key_str(keys, "damagetype").map_or(0, |v| atoi(v) as u32);
        self.dmgtime = 0.0;
        self.pain_finished = 0.0;
        self.hurt_mask = 0;
        self.target_spent = false;
        self.has_target = key_str(keys, "target").is_some_and(|t| !t.is_empty());
        self.usable = key_str(keys, "targetname").is_some_and(|t| !t.is_empty());
        if !spawn_brush_trigger(eng, id) {
            return false;
        }
        let now = eng.time() as f32;
        let delay = if self.bits & DMG_RADIATION != 0 {
            // `pev->nextthink = RANDOM_FLOAT(0, 0.5) + time` (no generator at spawn time).
            Some(f64::from(now) + crate::env::spawn_jitter(id, 0.5))
        } else {
            None
        };
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if let Some(due) = delay {
            v.nextthink = due;
        }
        if v.spawnflags & SF_TRIGGER_HURT_START_OFF != 0 {
            v.solid = SOLID_NOT;
        }
        eng.link_entity(id, false);
        true
    }

    /// `CBaseTrigger::ToggleUse`: whatever the use type, the trigger switches between
    /// `SOLID_TRIGGER` and `SOLID_NOT` (and every entity is touched again after it came back).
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
        if !self.usable {
            return;
        }
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        let was_off = v.solid == SOLID_NOT;
        v.solid = if was_off { SOLID_TRIGGER } else { SOLID_NOT };
        if was_off {
            eng.set_force_retouch(1.0);
        }
        eng.link_entity(id, false);
    }

    /// `CTriggerHurt::RadiationThink`: with the trigger's origin at the middle of its box and no
    /// view offset, the client the engine's PVS check offers this tenth of a second is measured
    /// box middle to box middle; a Geiger range above that distance drops to it. Thinks every
    /// quarter second, also while the trigger is switched off.
    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.bits & DMG_RADIATION == 0 {
            return;
        }
        let Some((origin, view_ofs, absmin, absmax)) = eng
            .ent(id)
            .map(|v| (v.origin, v.view_ofs, v.absmin, v.absmax))
        else {
            return;
        };
        let centre = (absmin + absmax) * 0.5;
        if let Some(v) = eng.ent_mut(id) {
            v.origin = centre;
            v.view_ofs = Vec3::ZERO;
        }
        let found = crate::env::find_client_in_pvs(g, eng, id);
        if let Some(v) = eng.ent_mut(id) {
            v.origin = origin;
            v.view_ofs = view_ofs;
        }
        if let Some(slot) = found
            && let Some(pos) = eng
                .ent(eng.client_edict(slot as u8))
                .map(|v| (v.absmin + v.absmax) * 0.5)
        {
            let range = (centre - pos).length();
            if let Some(p) = g.players.get_mut(slot).and_then(Option::as_mut)
                && p.geiger_range >= range
            {
                p.geiger_range = range;
            }
        }
        let due = f64::from(eng.time() as f32) + 0.25;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    /// `CBaseTrigger::HurtTouch`. Multiplayer branch: within the half second after a hurt only
    /// players not yet hurt in it are touched again (all in the very frame of the hurt); the
    /// damage is `dmg / 2`, a negative one heals. QUIRK kept: a toucher that takes no damage
    /// ends the touch before the target is fired, and `master` is not looked at.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        let slot = player_slot(g, eng, other);
        let takes_damage = match slot {
            Some(s) => g
                .players
                .get(s)
                .and_then(Option::as_ref)
                .is_some_and(|p| p.takes_damage),
            None => crate::entity::entity_takes_damage(eng, other),
        };
        if !takes_damage {
            return;
        }
        let Some(sf) = eng.ent(id).map(|v| v.spawnflags) else {
            return;
        };
        let is_player = is_player_not_spectator(g, eng, other);
        if (sf & SF_TRIGGER_HURT_CLIENTONLYTOUCH != 0 && !is_player)
            || (sf & SF_TRIGGER_HURT_NO_CLIENTS != 0 && is_player)
        {
            return;
        }
        let now = eng.time() as f32;
        let mask = if is_player {
            slot.map_or(0, |s| 1u32 << s)
        } else {
            0
        };
        if self.dmgtime <= now {
            self.hurt_mask = mask;
        } else if now != self.pain_finished {
            if !is_player || self.hurt_mask & mask != 0 {
                return;
            }
            self.hurt_mask |= mask;
        }
        let damage = self.damage * 0.5;
        if damage >= 0.0 {
            crate::entity::take_damage_of(g, eng, other, Some(id), Some(id), damage, self.bits);
        } else if let Some(s) = slot {
            player::take_health(g, eng, s as u8, -damage, self.bits);
        }
        // `CBaseEntity::TakeHealth` of a non-player heals up to its `max_health`, which a
        // damageable brush does not have: nothing.
        self.pain_finished = now;
        self.dmgtime = now + 0.5;
        if self.has_target
            && !self.target_spent
            && (sf & SF_TRIGGER_HURT_CLIENTONLYFIRE == 0 || is_player)
        {
            use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
            if sf & SF_TRIGGER_HURT_TARGETONCE != 0 {
                self.target_spent = true;
            }
        }
    }
}

/// `trigger_push` (`CTriggerPush`): accelerates touching entities along `movedir * speed`.
#[derive(Default)]
pub(crate) struct TriggerPush {
    speed: f32,
    active: bool,
}

impl GameEntity for TriggerPush {
    fn classname(&self) -> &'static str {
        "trigger_push"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        // `CTriggerPush::Spawn` (mp.dll `0x100B5070`): `speed` 0 becomes 100.
        self.speed = key_str(keys, "speed").map_or(0.0, atof);
        if self.speed == 0.0 {
            self.speed = 100.0;
        }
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

    /// `CBaseTrigger::ToggleUse` (mp.dll `0x100B54E0`): flips `solid` between `SOLID_NOT` and
    /// `SOLID_TRIGGER` whatever the use type, and raises `force_retouch` when it turns on.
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
        self.active = eng.ent(id).is_some_and(|v| v.solid == SOLID_NOT);
        if let Some(v) = eng.ent_mut(id) {
            v.solid = if self.active {
                SOLID_TRIGGER
            } else {
                SOLID_NOT
            };
        }
        if self.active {
            eng.set_force_retouch(1.0);
        }
        eng.link_entity(id, false);
    }

    /// `CTriggerPush::Touch` (mp.dll `0x100B5620`). There is no master, `SF_TRIGGER_NOCLIENTS`
    /// (bit 1 is `SF_TRIGGER_PUSH_START_OFF` here) or monster filter: anything whose movetype
    /// is not NONE/PUSH/NOCLIP/FOLLOW and whose solid is neither NOT nor BSP is pushed. With
    /// `SF_TRIGGER_PUSH_ONCE` the push is added to the velocity (clearing `FL_ONGROUND` when it
    /// points up) and the trigger goes away; otherwise `speed * movedir / frametime` (1 for a
    /// zero frame time) goes to the base velocity.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if !self.active {
            return;
        }
        let Some((movetype, solid)) = eng.ent(other).map(|v| (v.movetype, v.solid)) else {
            return;
        };
        if matches!(
            movetype,
            MOVETYPE_NONE | MOVETYPE_PUSH | MOVETYPE_NOCLIP | MOVETYPE_FOLLOW
        ) || solid == SOLID_NOT
            || solid == SOLID_BSP
        {
            return;
        }
        let Some((dir, sf)) = eng.ent(id).map(|v| (v.movedir, v.spawnflags)) else {
            return;
        };
        crate::kz::on_player_push(g, eng, other);
        if sf & SF_TRIGGER_PUSH_ONCE != 0 {
            if let Some(ov) = eng.ent_mut(other) {
                ov.velocity += dir * self.speed;
                if ov.velocity.z > 0.0 {
                    ov.flags &= !FL_ONGROUND;
                }
            }
            // `UTIL_Remove(this)` (mp.dll `0x100B8DA0`): the pad is gone for good.
            self.active = false;
            eng.remove_entity(id);
        } else {
            let frametime = if eng.frametime() == 0.0 {
                1.0
            } else {
                eng.frametime()
            };
            let mut push = dir * self.speed / frametime;
            if let Some(ov) = eng.ent_mut(other) {
                if ov.flags & FL_BASEVELOCITY != 0 {
                    push += ov.basevelocity;
                }
                ov.basevelocity = push;
                ov.flags |= FL_BASEVELOCITY;
            }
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

/// `trigger_counter` (`CTriggerCounter`, `mp.dll 0x100b4e70` / `CounterUse` `0x100b2690`):
/// decrements `count` on each `use_`, logging via `at_aiconsole` (never `center_print`), and
/// runs `ActivateMultiTrigger` (`0x100b1de0`, checking `master`) when reaching zero.
#[derive(Default)]
pub(crate) struct TriggerCounter {
    initial_count: i32,
    remaining: i32,
    master: String,
    remove_on_think: bool,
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
        // Retail `CTriggerCounter::Spawn` (`mp.dll 0x100b4e70`): `if (m_cTriggersLeft == 0) m_cTriggersLeft = 2;`.
        let raw = key_str(keys, "count").map_or(0, atoi);
        let count = if raw == 0 { 2 } else { raw };
        self.initial_count = count;
        self.remaining = count;
        self.remove_on_think = false;
        true
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.remove_on_think {
            eng.remove_entity(id);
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
        // Retail `CBaseTrigger::CounterUse` (`mp.dll 0x100b2690..0x100b27c8`):
        // decrement FIRST before master check; abort if `< 0`.
        self.remaining -= 1;
        if self.remaining < 0 {
            return;
        }
        let sf = eng.ent(id).map_or(0, |v| v.spawnflags);
        let tell = (sf & SF_COUNT_NOMESSAGE) == 0
            && activator.is_some_and(|a| player_slot(g, eng, a).is_some());
        if self.remaining != 0 {
            if tell {
                let msg = match self.remaining {
                    1 => "Only 1 more to go...",
                    2 => "Only 2 more to go...",
                    3 => "Only 3 more to go...",
                    _ => "There are more to go...",
                };
                tracing::debug!(target: "aiconsole", "{msg}");
            }
            return;
        }
        if tell {
            tracing::debug!(target: "aiconsole", "Sequence completed!");
        }
        // `ActivateMultiTrigger` (`mp.dll 0x100b1de0`): checks `nextthink` and `master` lock
        // only when the counter reaches zero, then fires targets and schedules `SUB_Remove` in 0.1 s.
        if eng.ent(id).is_some_and(|v| v.nextthink > eng.time()) {
            return;
        }
        if !is_master_triggered(g, eng, &self.master, activator) {
            return;
        }
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
        self.remove_on_think = true;
        let due = f64::from(eng.time() as f32 + 0.1);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    fn restart(&mut self, _g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.remaining = self.initial_count;
        self.remove_on_think = false;
    }
}

/// `trigger_changetarget` (`CChangeTarget`, `mp.dll 0x100b5f60..0x100b5fad`): rewrites `v.target`
/// on the first entity matching `target`.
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
        // Retail `CChangeTarget::Use` (`mp.dll 0x100b5f7d`): single `UTIL_FindEntityByString(NULL, ...)`,
        // mutating only the first matching entity.
        if let Some(e) = find_by_targetname(eng, None, &target)
            && let Some(ev) = eng.ent_mut(e)
        {
            if !self.initial_targets.iter().any(|(saved, _)| *saved == e) {
                self.initial_targets.push((e, ev.target.clone()));
            }
            ev.target.clone_from(&self.new_target);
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

/// `trigger_cdaudio` (`CTriggerCDAudio`, `mp.dll 0x100b5540`/`0x100b58e0`) and `target_cdaudio`
/// (`CTargetCDAudio`, `mp.dll 0x100b4d90`/`0x100b53e0`/`0x100b58b0`): plays a CD audio track via
/// `PlayCDTrack` (`mp.dll 0x100b41a0`, bounds `-1..=30`, client 1).
#[derive(Default)]
pub(crate) struct TriggerCdAudio {
    class: &'static str,
    track: i32,
    radius: f32,
    played: bool,
}

impl TriggerCdAudio {
    pub(crate) fn new(class: &'static str) -> Self {
        Self {
            class,
            track: -1,
            radius: 0.0,
            played: false,
        }
    }

    fn play(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.played {
            return;
        }
        self.played = true;
        // Retail `PlayCDTrack` (`mp.dll 0x100b41a0..0x100b423a`): targets `INDEXENT(1)` (slot 0),
        // enforces `-1..=30`, sends `"cd stop\n"` for `-1` or `"cd play %3d\n"` for `0..=30`.
        if g.players.first().is_some_and(Option::is_some) {
            if !(-1..=30).contains(&self.track) {
                tracing::warn!("TriggerCDAudio - Track {} out of range", self.track);
            } else if self.track == -1 {
                eng.stufftext(0, "cd stop\n");
            } else {
                eng.stufftext(0, &format!("cd play {:3}\n", self.track));
            }
        }
        eng.remove_entity(id);
    }
}

impl GameEntity for TriggerCdAudio {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.track = key_str(keys, "health").map_or(-1, atoi);
        self.radius = key_str(keys, "radius").map_or(0.0, atof);
        self.played = false;
        if self.class == "trigger_cdaudio" {
            spawn_brush_trigger(eng, id)
        } else {
            // Retail `CTargetCDAudio::Spawn` (`mp.dll 0x100b4d90..0x100b4dde`):
            // `SOLID_NOT`, `MOVETYPE_NONE`, and if `radius > 0` schedule `Think` in 1.0 s.
            let next = eng.time() + 1.0;
            if let Some(v) = eng.ent_mut(id) {
                v.solid = SOLID_NOT;
                v.movetype = MOVETYPE_NONE;
                v.scale = self.radius;
                if self.radius > 0.0 {
                    v.nextthink = next;
                }
            }
            true
        }
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.class != "target_cdaudio" || self.played {
            return;
        }
        // Retail `CTargetCDAudio::Think` (`mp.dll 0x100b53e0..0x100b54a8`): checks `INDEXENT(1)`
        // every 0.5 s and triggers when Euclidean distance `<= radius`.
        if eng.max_clients() == 0 {
            return;
        }
        let next = eng.time() + 0.5;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = next;
        }
        if g.players.first().is_none_or(Option::is_none) {
            return;
        }
        let p0 = eng.client_edict(0);
        let (Some(p_origin), Some(my_origin)) = (
            eng.ent(p0).map(|v| v.origin),
            eng.ent(id).map(|v| v.origin),
        ) else {
            return;
        };
        if (p_origin - my_origin).length() <= self.radius {
            self.play(g, eng, id);
        }
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.class == "trigger_cdaudio" && player_slot(g, eng, other).is_some() {
            self.play(g, eng, id);
        }
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        self.play(g, eng, id);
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
