//! The `cycler*` map classes of retail `mp.dll` (`cycler.cpp`): `cycler` (`CGenericCycler`),
//! `cycler_prdroid` (`CCyclerProbe`), `cycler_sprite` (`CCyclerSprite`), `cycler_weapon`
//! (`CWeaponCycler`) and `cycler_wreckage` (`CWreckage`).
//!
//! Every function here was read from the retail binary (Build 10210): `CGenericCycler`
//! `Spawn` 0x1007fc40 (via `GenericCyclerSpawn` 0x1007f500), `CCyclerProbe::Spawn` 0x1007fa90,
//! `CCycler::TakeDamage` 0x1007fe30, `Think` 0x1007ff60, `Use` 0x100802a0; `CCyclerSprite`
//! `Spawn` 0x1007fb10, `Restart` 0x1007f770, `Think` 0x10080010, `Use` 0x100802e0,
//! `TakeDamage` 0x1007fee0; `CWreckage` `Spawn` 0x1007fd70, `Precache` 0x1007f700, `Think`
//! 0x100800e0; `CWeaponCycler` `Spawn` 0x1007fca0.

use cs_engine::consts::{MOVETYPE_NONE, SOLID_NOT, SOLID_SLIDEBOX};
use cs_engine::{EdictId, EngineApi, MsgDest};
use cs_proto48::tempent;
use glam::Vec3;

use crate::GameState;
use crate::entity::{FCAP_ACROSS_TRANSITION, FCAP_IMPULSE_USE, GameEntity, UseType, util_remove};
use crate::inventory;
use crate::player::{ATTN_NORM, CHAN_ITEM, PITCH_NORM, player_slot};
use crate::player_anim::{STUDIO_LOOPING, get_sequence_flags, get_sequence_info};
use crate::weapons::core::WeaponCtx;
use crate::weapons::{Weapon, WeaponBehavior, WeaponId, WeaponSlotItem};

/// `FCAP_DONT_SAVE`.
const FCAP_DONT_SAVE: i32 = i32::MIN;

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// `UTIL_AngleMod`: `a` wrapped to `[0, 360)` in steps of 360/65536.
fn anglemod(a: f32) -> f32 {
    (360.0 / 65536.0) * ((((a * (65536.0 / 360.0)) as i32) & 65535) as f32)
}

/// `CBaseAnimating`'s `m_flFrameRate`, `m_fSequenceLoops` and `m_fSequenceFinished`, with
/// `ResetSequenceInfo` and `StudioFrameAdvance`.
#[derive(Default)]
struct StudioAnim {
    frame_rate: f32,
    loops: bool,
    finished: bool,
}

impl StudioAnim {
    /// `CBaseAnimating::ResetSequenceInfo`: the rate and looping of the current sequence; the
    /// animation restarts now at framerate 1.
    fn reset_sequence_info(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let Some((modelindex, sequence)) = eng.ent(id).map(|v| (v.modelindex, v.sequence)) else {
            return;
        };
        let model = eng.studio_model(modelindex);
        if let Some((rate, _speed)) = get_sequence_info(model.as_deref(), i32::from(sequence)) {
            self.frame_rate = rate;
        }
        self.loops =
            (get_sequence_flags(model.as_deref(), i32::from(sequence)) & STUDIO_LOOPING) != 0;
        self.finished = false;
        let now = eng.time() as f32;
        if let Some(v) = eng.ent_mut(id) {
            v.animtime = now;
            v.framerate = 1.0;
        }
    }

    /// `CBaseAnimating::StudioFrameAdvance(flInterval)`: an interval of 0 means the time since
    /// the last advance.
    fn frame_advance(&mut self, eng: &mut EngineApi<'_>, id: EdictId, interval: f32) {
        let now = eng.time() as f32;
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        let mut interval = interval;
        if interval == 0.0 {
            interval = now - v.animtime;
            if interval <= 0.001 {
                v.animtime = now;
                return;
            }
        }
        if v.animtime == 0.0 {
            interval = 0.0;
        }
        v.frame += interval * self.frame_rate * v.framerate;
        v.animtime = now;
        if v.frame < 0.0 || f64::from(v.frame) >= 256.0 {
            if self.loops {
                let frame = f64::from(v.frame);
                v.frame = (frame - f64::from((frame / 256.0) as i32) * 256.0) as f32;
            } else {
                v.frame = if v.frame < 0.0 { 0.0 } else { 255.0 };
            }
            self.finished = true;
        }
    }
}

/// `cycler` and `cycler_prdroid`: a model that cycles through its sequences when shot.
pub(crate) struct Cycler {
    probe: bool,
    animate: bool,
    anim: StudioAnim,
}

impl Cycler {
    pub(crate) fn new(probe: bool) -> Self {
        Self {
            probe,
            animate: false,
            anim: StudioAnim::default(),
        }
    }
}

impl GameEntity for Cycler {
    fn classname(&self) -> &'static str {
        "cycler"
    }

    fn object_caps(&self) -> i32 {
        FCAP_ACROSS_TRANSITION | FCAP_IMPULSE_USE
    }

    fn takes_damage(&self) -> bool {
        true
    }

    /// `GenericCyclerSpawn(model, mins, maxs)`.
    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let (model, mins, maxs) = if self.probe {
            // `CCyclerProbe::Spawn`: `pev->origin.z += 16`.
            if let Some(origin) = eng.ent(id).map(|v| v.origin) {
                eng.set_origin(id, origin + Vec3::new(0.0, 0.0, 16.0));
            }
            (
                "models/prdroid.mdl".to_string(),
                Vec3::new(-16.0, -16.0, -16.0),
                Vec3::new(16.0, 16.0, 16.0),
            )
        } else {
            (
                key_str(keys, "model").unwrap_or("").to_string(),
                Vec3::new(-16.0, -16.0, 0.0),
                Vec3::new(16.0, 16.0, 72.0),
            )
        };
        if model.is_empty() {
            // "cycler at %.0f %.0f %0.f missing modelname": `REMOVE_ENTITY`.
            return false;
        }
        if let Some(v) = eng.ent_mut(id) {
            v.classname = "cycler".to_string();
        }
        let _ = eng.precache_model(&model);
        eng.set_model(id, &model);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_SLIDEBOX;
        v.movetype = MOVETYPE_NONE;
        v.health = 80000.0; // "no cycler should die"
        v.effects = 0;
        // `pev->yaw_speed = 5; pev->ideal_yaw = pev->angles.y; ChangeYaw(360)`.
        v.ideal_yaw = v.angles.y;
        let current = anglemod(v.angles.y);
        if current != v.ideal_yaw {
            let mut step = v.ideal_yaw - current;
            if v.ideal_yaw > current {
                if step >= 180.0 {
                    step -= 360.0;
                }
            } else if step <= -180.0 {
                step += 360.0;
            }
            v.angles.y = anglemod(current + step.clamp(-180.0, 180.0));
        }
        v.nextthink += 1.0;
        self.anim.frame_rate = 75.0;
        self.anim.reset_sequence_info(eng, id);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if v.sequence != 0 || v.frame != 0.0 {
            self.animate = false;
            v.framerate = 0.0;
        } else {
            self.animate = true;
        }
        eng.set_size(id, mins, maxs);
        eng.link_entity(id, false);
        true
    }

    /// `CCycler::Think`.
    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + 0.1;
        }
        if self.animate {
            self.anim.frame_advance(eng, id, 0.0);
        }
        if self.anim.finished && !self.anim.loops {
            let animate = self.animate;
            if let Some(v) = eng.ent_mut(id) {
                v.animtime = now as f32;
                v.framerate = 1.0;
                v.frame = 0.0;
                if !animate {
                    v.framerate = 0.0;
                }
            }
            self.anim.finished = false;
        }
    }

    /// `CCycler::Use`: start or stop the animation.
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
        self.animate = !self.animate;
        if let Some(v) = eng.ent_mut(id) {
            v.framerate = if self.animate { 1.0 } else { 0.0 };
        }
    }

    /// `CCycler::TakeDamage`: shooting a running cycler steps to its next sequence (back to 0
    /// past the last); shooting a stopped one steps its frame by 0.1 s.
    fn take_damage(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _inflictor: Option<EdictId>,
        _attacker: Option<EdictId>,
        _damage: f32,
        _bits: u32,
    ) -> bool {
        if self.animate {
            if let Some(v) = eng.ent_mut(id) {
                v.sequence = v.sequence.wrapping_add(1);
            }
            self.anim.reset_sequence_info(eng, id);
            if self.anim.frame_rate == 0.0 {
                if let Some(v) = eng.ent_mut(id) {
                    v.sequence = 0;
                }
                self.anim.reset_sequence_info(eng, id);
            }
            if let Some(v) = eng.ent_mut(id) {
                v.frame = 0.0;
            }
        } else {
            if let Some(v) = eng.ent_mut(id) {
                v.framerate = 1.0;
            }
            self.anim.frame_advance(eng, id, 0.1);
            if let Some(v) = eng.ent_mut(id) {
                v.framerate = 0.0;
            }
        }
        false
    }
}

/// `cycler_sprite`: a sprite that animates, can be toggled by use, and steps a frame per hit.
pub(crate) struct CyclerSprite {
    animate: bool,
    last_time: f32,
    max_frame: f32,
    renderfx: u8,
    rendermode: u8,
    renderamt: u8,
    rendercolor: [u8; 3],
}

impl Default for CyclerSprite {
    fn default() -> Self {
        Self {
            animate: true,
            last_time: 0.0,
            max_frame: 0.0,
            renderfx: 0,
            rendermode: 0,
            renderamt: 0,
            rendercolor: [0; 3],
        }
    }
}

impl CyclerSprite {
    fn should_animate(&self) -> bool {
        self.animate && self.max_frame > 1.0
    }

    /// `CCyclerSprite::Animate(frames)`.
    fn animate_frames(&self, eng: &mut EngineApi<'_>, id: EdictId, frames: f32) {
        let max_frame = self.max_frame;
        if let Some(v) = eng.ent_mut(id) {
            v.frame += frames;
            if max_frame > 0.0 {
                v.frame %= max_frame;
            }
        }
    }
}

impl GameEntity for CyclerSprite {
    fn classname(&self) -> &'static str {
        "cycler_sprite"
    }

    fn object_caps(&self) -> i32 {
        FCAP_ACROSS_TRANSITION | FCAP_DONT_SAVE | FCAP_IMPULSE_USE
    }

    fn takes_damage(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let model = key_str(keys, "model").unwrap_or("");
        if model.is_empty() {
            return false;
        }
        let now = eng.time();
        let _ = eng.precache_model(model);
        eng.set_model(id, model);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_SLIDEBOX;
        v.movetype = MOVETYPE_NONE;
        v.effects = 0;
        v.frame = 0.0;
        v.nextthink = now + 0.1;
        self.animate = true;
        self.last_time = now as f32;
        let modelindex = v.modelindex;
        self.renderfx = v.renderfx;
        self.rendermode = v.rendermode;
        self.renderamt = v.renderamt;
        self.rendercolor = v.rendercolor;
        self.max_frame = eng.model_frames(modelindex) as f32 - 1.0;
        eng.link_entity(id, false);
        true
    }

    /// `CCyclerSprite::Restart`: back to the spawn state, render fields as they were at spawn.
    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        let (renderfx, rendermode, renderamt, rendercolor) = (
            self.renderfx,
            self.rendermode,
            self.renderamt,
            self.rendercolor,
        );
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_SLIDEBOX;
            v.movetype = MOVETYPE_NONE;
            v.effects = 0;
            v.frame = 0.0;
            v.nextthink = now + 0.1;
            v.renderfx = renderfx;
            v.rendermode = rendermode;
            v.renderamt = renderamt;
            v.rendercolor = rendercolor;
        }
        self.animate = true;
        self.last_time = now as f32;
    }

    /// `CCyclerSprite::Think`.
    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        if self.should_animate() {
            let framerate = eng.ent(id).map_or(0.0, |v| v.framerate);
            self.animate_frames(eng, id, framerate * (now as f32 - self.last_time));
        }
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + 0.1;
        }
        self.last_time = now as f32;
    }

    /// `CCyclerSprite::Use`: toggles the animation.
    fn use_(
        &mut self,
        _g: &mut GameState,
        _eng: &mut EngineApi<'_>,
        _id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        _use_type: UseType,
        _value: f32,
    ) {
        self.animate = !self.animate;
    }

    /// `CCyclerSprite::TakeDamage`: a hit steps the frame by one.
    fn take_damage(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _inflictor: Option<EdictId>,
        _attacker: Option<EdictId>,
        _damage: f32,
        _bits: u32,
    ) -> bool {
        if self.max_frame > 1.0 {
            self.animate_frames(eng, id, 1.0);
        }
        true
    }
}

/// `cycler_weapon` (`CWeaponCycler`, retail `mp.dll`): `Spawn` 0x1007fca0 makes a solid prop of
/// the mapper's model and sets `CBasePlayerItem::DefaultTouch` (0x100beb50). Its item id is 0
/// (`WEAPON_NONE`, no `ItemInfo`, so no ammo and an empty `pszAmmo1`), its slot 1 (`iItemSlot`),
/// and a living non-VIP player who touches it and has no `cycler_weapon` yet takes it
/// (`CanHavePlayerItem` 0x1007b030, `AddPlayerItem`), hears `items/gunpickup2.wav` and fires the
/// targets. The carried item is a [`CyclerWeaponItem`]. (A carried weapon has no edict of its own
/// in this port, so the prop is removed where retail hides it with `EF_NODRAW` and
/// `MOVETYPE_FOLLOW`.)
#[derive(Default)]
pub(crate) struct WeaponCycler;

impl GameEntity for WeaponCycler {
    fn classname(&self) -> &'static str {
        "cycler_weapon"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let model = key_str(keys, "model").unwrap_or("");
        if model.is_empty() {
            return false;
        }
        let _ = eng.precache_model(model);
        eng.set_model(id, model);
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_SLIDEBOX;
            v.movetype = MOVETYPE_NONE;
        }
        if let Some(origin) = eng.ent(id).map(|v| v.origin) {
            eng.set_origin(id, origin);
        }
        eng.set_size(
            id,
            Vec3::new(-16.0, -16.0, 0.0),
            Vec3::new(16.0, 16.0, 16.0),
        );
        eng.link_entity(id, false);
        true
    }

    /// `CBasePlayerItem::DefaultTouch` of a `WEAPON_NONE` item: a player that is not a spectator
    /// (`IsPlayer`); a VIP only takes the ids 1, 16, 17, 26 and 29, so never this one; then
    /// `CanHavePlayerItem`; when `AddPlayerItem` takes it the sound plays; `SUB_UseTargets`
    /// follows whenever the rules let the player have it.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        let Some(slot) = player_slot(g, eng, other).map(|s| s as u8) else {
            return;
        };
        if eng
            .ent(other)
            .is_none_or(|v| v.flags & cs_engine::consts::FL_SPECTATOR != 0)
        {
            return;
        }
        let (model_index, sequence) = match eng.ent(id) {
            Some(v) => (v.modelindex, v.sequence),
            None => return,
        };
        let allowed = g
            .players
            .get(usize::from(slot))
            .and_then(Option::as_ref)
            .is_some_and(|p| {
                !p.is_vip
                    && !inventory::bot_refuses_weapon(g, slot, WeaponId::None)
                    && inventory::can_have_player_item(eng, p, slot, WeaponId::None)
            });
        if !allowed {
            return;
        }
        let item = WeaponSlotItem::new(Box::new(CyclerWeaponItem {
            model_index,
            sequence,
        }));
        match inventory::try_add_player_item(g, eng, slot, item) {
            inventory::AddResult::Added => {
                eng.emit_sound(
                    other,
                    CHAN_ITEM,
                    "items/gunpickup2.wav",
                    1.0,
                    ATTN_NORM,
                    PITCH_NORM,
                );
                // `m_pfnThink = NULL`, and the entity follows the player invisibly.
                crate::targets::use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
                eng.remove_entity(id);
            }
            inventory::AddResult::Taken | inventory::AddResult::Refused(_) => {
                crate::targets::use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
            }
        }
    }
}

/// The carried `cycler_weapon` (`CWeaponCycler` as an item): `Deploy` 0x1007f4b0, `Holster`
/// 0x10008a40, `PrimaryAttack` 0x1007f730 and `SecondaryAttack` 0x1007f9d0. It shows the
/// mapper's model as the view model and steps through that model's sequences; nothing else about
/// it is a weapon (no ammo, no clip, an item the client does not predict).
#[derive(Clone)]
pub(crate) struct CyclerWeaponItem {
    /// `m_iModel` (and `m_iszModel` by name): the model of the map entity.
    model_index: u16,
    /// `pev->sequence` of the item entity.
    sequence: u16,
}

impl WeaponBehavior for CyclerWeaponItem {
    fn id(&self) -> WeaponId {
        WeaponId::None
    }

    /// `CWeaponCycler::Deploy`: `viewmodel = m_iszModel`, the player may not attack for a
    /// second, animation 0, an empty clip.
    fn deploy(&mut self, w: &mut WeaponCtx<'_, '_>) -> bool {
        let id = w.edict();
        let model_index = self.model_index;
        if let Some(v) = w.eng.ent_mut(id) {
            v.viewmodel = model_index;
        }
        w.player_mut().next_attack = 1.0;
        w.send_weapon_anim(0, false);
        w.weapon.clip = 0;
        true
    }

    /// `CWeaponCycler::Holster`: `m_flNextAttack = 0.5` and nothing else (the models stay).
    fn holster(&mut self, w: &mut WeaponCtx<'_, '_>) {
        w.player_mut().next_attack = 0.5;
    }

    /// `CWeaponCycler::PrimaryAttack`: plays the current sequence again.
    fn primary_attack(&mut self, w: &mut WeaponCtx<'_, '_>) {
        w.send_weapon_anim(i32::from(self.sequence), false);
        w.weapon.next_primary_attack = w.now() + 0.3;
    }

    /// `CWeaponCycler::SecondaryAttack`: the next sequence of the model (`% 8`), back to 0 when
    /// the model says that sequence has a frame rate of 0 (it does not exist or never moves).
    fn secondary_attack(&mut self, w: &mut WeaponCtx<'_, '_>) {
        self.sequence = (self.sequence + 1) % 8;
        let model = w.eng.studio_model(self.model_index);
        let rate = get_sequence_info(model.as_deref(), i32::from(self.sequence)).map(|(r, _)| r);
        if rate == Some(0.0) {
            self.sequence = 0;
        }
        w.send_weapon_anim(i32::from(self.sequence), false);
        w.weapon.next_secondary_attack = w.now() + 0.3;
    }

    /// `CBasePlayerItem::GetMaxSpeed`.
    fn max_speed(&self, _w: &Weapon) -> f32 {
        260.0
    }

    /// `UseDecrement` is the base class's FALSE: the timers are absolute times.
    fn use_decrement(&self) -> bool {
        false
    }

    /// The `IN_ATTACK2` button always reaches `SecondaryAttack`.
    fn has_secondary_attack(&self, _w: &Weapon) -> bool {
        true
    }
}

/// `cycler_wreckage` (`CWreckage`): a burning wreck that puffs smoke inside its box, for
/// `dmgtime` seconds when that is set, then removes itself.
#[derive(Default)]
pub(crate) struct Wreckage {
    start_time: i32,
    anim: StudioAnim,
}

impl GameEntity for Wreckage {
    fn classname(&self) -> &'static str {
        "cycler_wreckage"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let now = eng.time();
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.effects = 0;
            v.frame = 0.0;
            v.nextthink = now + 0.1;
        }
        if let Some(model) = key_str(keys, "model").filter(|m| !m.is_empty()) {
            let _ = eng.precache_model(model);
            eng.set_model(id, model);
        }
        self.start_time = now as i32;
        eng.link_entity(id, false);
        true
    }

    /// `CWreckage::Think`.
    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.anim.frame_advance(eng, id, 0.0);
        let now = eng.time() as f32;
        let Some((dmgtime, absmin, absmax)) = eng.ent(id).map(|v| (v.dmgtime, v.absmin, v.absmax))
        else {
            return;
        };
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = f64::from(now) + 0.2;
        }
        if dmgtime != 0.0 {
            if now > dmgtime {
                util_remove(eng, id);
                return;
            }
            let roll = crate::bullets::random_float(g, 0.0, dmgtime - self.start_time as f32);
            if roll > dmgtime - now {
                return;
            }
        }
        let at = Vec3::new(
            crate::bullets::random_float(g, absmin.x, absmax.x),
            crate::bullets::random_float(g, absmin.y, absmax.y),
            crate::bullets::random_float(g, absmin.z, absmax.z),
        );
        let smoke = eng.model_index("sprites/steam1.spr").unwrap_or(0);
        let scale = (g.random_range(0, 49) + 50) as u8;
        let framerate = (g.random_range(0, 3) + 8) as u8;
        eng.send_temp_entity(
            MsgDest::Pvs(at),
            &tempent::smoke(at, smoke, scale, framerate),
        );
    }
}
