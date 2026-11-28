//! Moving brush entities ported from ReGameDLL_CS (`plats.cpp` & `func_break.cpp` pushables):
//! `func_pushable`, `func_conveyor`, `func_plat`, `path_corner`, and `func_train`.

use cs_engine::consts::{
    EF_NODRAW, FL_CONVEYOR, FL_FLOAT, FL_ONGROUND, FL_ONTRAIN, MOVETYPE_NONE, MOVETYPE_PUSH,
    MOVETYPE_PUSHSTEP, SOLID_BBOX, SOLID_BSP, SOLID_NOT,
};
use cs_engine::{EdictId, EngineApi, MoveFilter, MsgDest};
use cs_proto48::tempent::{self, BeamParams, explflag};
use glam::Vec3;

use crate::GameState;
use crate::breakables::{
    BREAK_TRANS, material_break_flags, material_bust_sounds, material_hit_sounds,
};
use crate::entity::{
    FCAP_ACROSS_TRANSITION, FCAP_CONTINUOUS_USE, FCAP_DIRECTIONAL_USE, FCAP_IMPULSE_USE,
    GameEntity, UseType,
};
use crate::grenade::radius_damage;
use crate::menus::atoi;
use crate::messages;
use crate::player::{self, dmg, player_slot};
use crate::targets::{find_by_targetname, use_targets};
use crate::world::{atof, breakable_precache, brush_model_number, set_movedir};

const SF_PUSH_BREAKABLE: u32 = 1 << 7;
const SF_CONVEYOR_VISUAL: u32 = 1;
const SF_CONVEYOR_NOTSOLID: u32 = 2;
const SF_PLAT_TOGGLE: u32 = 1;
const SF_CORNER_WAITFORTRIG: u32 = 1;
const SF_CORNER_TELEPORT: u32 = 2;
const SF_CORNER_FIREONCE: u32 = 4;
/// `SF_TRAIN_PASSABLE`.
const SF_TRAIN_PASSABLE: u32 = 8;
/// `CHAN_STATIC` (the movement sound of a plat or train) and `CHAN_WEAPON` (its stop sound).
const CHAN_STATIC: u8 = 6;
const CHAN_WEAPON: u8 = 1;

/// `CBasePlatTrain::Precache` `m_bMoveSnd` table (`pev->noise`); 0 and anything past the table
/// is `common/null.wav`, which makes no sound.
fn plat_move_sound(code: i32) -> Option<&'static str> {
    Some(match code {
        1 => "plats/bigmove1.wav",
        2 => "plats/bigmove2.wav",
        3 => "plats/elevmove1.wav",
        4 => "plats/elevmove2.wav",
        5 => "plats/elevmove3.wav",
        6 => "plats/freightmove1.wav",
        7 => "plats/freightmove2.wav",
        8 => "plats/heavymove1.wav",
        9 => "plats/rackmove1.wav",
        10 => "plats/railmove1.wav",
        11 => "plats/squeekmove1.wav",
        12 => "plats/talkmove1.wav",
        13 => "plats/talkmove2.wav",
        _ => return None,
    })
}

/// `CBasePlatTrain::Precache` `m_bStopSnd` table (`pev->noise1`).
fn plat_stop_sound(code: i32) -> Option<&'static str> {
    Some(match code {
        1 => "plats/bigstop1.wav",
        2 => "plats/bigstop2.wav",
        3 => "plats/freightstop1.wav",
        4 => "plats/heavystop2.wav",
        5 => "plats/rackstop1.wav",
        6 => "plats/railstop1.wav",
        7 => "plats/squeekstop1.wav",
        8 => "plats/talkstop1.wav",
        _ => return None,
    })
}

/// The `movesnd` / `stopsnd` / `volume` keys of `CBasePlatTrain::KeyValue` and the sounds they
/// pick (`m_volume` defaults to 0.85 at `Spawn`).
#[derive(Default, Clone, Copy)]
struct PlatSounds {
    movement: Option<&'static str>,
    stop: Option<&'static str>,
    volume: f32,
}

impl PlatSounds {
    /// Reads the keys and precaches what they name (`CBasePlatTrain::Precache`).
    fn from_keys(eng: &mut EngineApi<'_>, keys: &[(String, String)]) -> Self {
        let volume = key_str(keys, "volume").map(atof).unwrap_or(0.0);
        let sounds = Self {
            movement: plat_move_sound(key_str(keys, "movesnd").map(atoi).unwrap_or(0)),
            stop: plat_stop_sound(key_str(keys, "stopsnd").map(atoi).unwrap_or(0)),
            volume: if volume == 0.0 { 0.85 } else { volume },
        };
        for s in [sounds.movement, sounds.stop].into_iter().flatten() {
            let _ = eng.precache_sound(s);
        }
        sounds
    }

    /// `EMIT_SOUND(ENT(pev), CHAN_STATIC, pev->noise, m_volume, ATTN_NORM)` when it starts to
    /// move.
    fn start_moving(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(s) = self.movement {
            eng.emit_sound(
                id,
                CHAN_STATIC,
                s,
                self.volume,
                player::ATTN_NORM,
                player::PITCH_NORM,
            );
        }
    }

    /// `STOP_SOUND(CHAN_STATIC, pev->noise)`.
    fn stop_moving(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(s) = self.movement {
            eng.stop_sound(id, CHAN_STATIC, s);
        }
    }

    /// `EMIT_SOUND(ENT(pev), CHAN_WEAPON, pev->noise1, m_volume, ATTN_NORM)` (a plat arriving).
    fn arrived(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(s) = self.stop {
            eng.emit_sound(
                id,
                CHAN_WEAPON,
                s,
                self.volume,
                player::ATTN_NORM,
                player::PITCH_NORM,
            );
        }
    }

    /// `EMIT_SOUND(ENT(pev), CHAN_VOICE, pev->noise1, m_volume, ATTN_NORM)` (a train stopping).
    fn train_stopped(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(s) = self.stop {
            eng.emit_sound(
                id,
                player::CHAN_VOICE,
                s,
                self.volume,
                player::ATTN_NORM,
                player::PITCH_NORM,
            );
        }
    }
}
const PUSHBOX_SOUNDS: [&str; 3] = [
    "debris/pushbox1.wav",
    "debris/pushbox2.wav",
    "debris/pushbox3.wav",
];

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn mover_solid_kind(eng: &EngineApi<'_>, id: EdictId) -> Option<u8> {
    let v = eng.ent(id)?;
    if brush_model_number(&v.model).is_some() {
        Some(SOLID_BSP)
    } else if !eng.has_world_collision() || (v.maxs - v.mins).length_squared() > 0.0 {
        Some(SOLID_BBOX)
    } else {
        None
    }
}

fn linear_move(eng: &mut EngineApi<'_>, id: EdictId, dest: Vec3, speed: f32) {
    let Some(v) = eng.ent_mut(id) else {
        return;
    };
    let delta = dest - v.origin;
    let dist = delta.length();
    if dist < 0.05 || speed <= 0.0 {
        v.velocity = Vec3::ZERO;
        v.nextthink = v.ltime + 0.01;
        return;
    }
    let duration = f64::from(dist / speed);
    v.velocity = delta / dist * speed;
    v.nextthink = v.ltime + duration;
}

/// Pushable brush crate (`func_pushable`, `CPushable`).
pub(crate) struct FuncPushable {
    spawn_origin: Vec3,
    spawn_health: f32,
    spawn_solid: u8,
    friction_factor: f32,
    max_push_speed: f32,
    breakable: bool,
    broken: bool,
    material: i32,
    gib_model: Option<String>,
    next_push_sound: f64,
}

impl Default for FuncPushable {
    fn default() -> Self {
        Self {
            spawn_origin: Vec3::ZERO,
            spawn_health: 100.0,
            spawn_solid: SOLID_BSP,
            friction_factor: 0.25,
            max_push_speed: 180.0,
            breakable: false,
            broken: false,
            material: 1,
            gib_model: None,
            next_push_sound: 0.0,
        }
    }
}

impl FuncPushable {
    fn play_push_sound(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        if now < self.next_push_sound {
            return;
        }
        self.next_push_sound = now + 0.5;
        let pick = g.random_range(0, (PUSHBOX_SOUNDS.len() - 1) as i32) as usize;
        eng.emit_sound(
            id,
            crate::weapons::core::CHAN_WEAPON,
            PUSHBOX_SOUNDS[pick],
            0.7,
            player::ATTN_NORM,
            player::PITCH_NORM,
        );
    }

    fn shatter(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
    ) {
        if self.broken {
            return;
        }
        self.broken = true;
        let Some((center, size, rendermode)) = eng
            .ent(id)
            .map(|v| ((v.absmin + v.absmax) * 0.5, v.size, v.rendermode))
        else {
            return;
        };
        let busts = material_bust_sounds(self.material);
        if !busts.is_empty() {
            let pick = g.random_range(0, (busts.len() - 1) as i32) as usize;
            let pitch = g.random_range(95, 110) as u8;
            eng.emit_sound(
                id,
                player::CHAN_VOICE,
                busts[pick],
                1.0,
                player::ATTN_NORM,
                pitch,
            );
        }
        if let Some(model) = self.gib_model.as_deref().and_then(|m| eng.model_index(m)) {
            let flags =
                material_break_flags(self.material) | if rendermode != 0 { BREAK_TRANS } else { 0 };
            let te = tempent::break_model(
                center,
                size.max(Vec3::splat(8.0)),
                Vec3::new(0.0, 0.0, 80.0),
                12,
                model,
                8,
                25,
                flags,
            );
            eng.send_temp_entity(MsgDest::Pvs(center), &te);
        }
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.effects |= EF_NODRAW;
            v.velocity = Vec3::ZERO;
        }
        eng.link_entity(id, false);
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
    }
}

impl GameEntity for FuncPushable {
    fn classname(&self) -> &'static str {
        "func_pushable"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn takes_damage(&self) -> bool {
        self.breakable && !self.broken
    }

    fn object_caps(&self) -> i32 {
        FCAP_ACROSS_TRANSITION | FCAP_CONTINUOUS_USE
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = mover_solid_kind(eng, id) else {
            return false;
        };
        for sample in PUSHBOX_SOUNDS {
            let _ = eng.precache_sound(sample);
        }
        let friction = key_str(keys, "friction")
            .map(atof)
            .unwrap_or(125.0)
            .clamp(0.0, 400.0);
        // Scale 0..400 friction key to 0.15..0.95 velocity multiplier.
        self.friction_factor = ((400.0 - friction) / 400.0).clamp(0.15, 0.95);
        let buoyancy = key_str(keys, "buoyancy").map(atof).unwrap_or(20.0);
        let breakable = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_PUSH_BREAKABLE != 0);
        self.breakable = breakable;
        self.broken = false;
        self.next_push_sound = 0.0;
        if breakable {
            let (mat, gib) = breakable_precache(eng, keys);
            self.material = mat;
            self.gib_model = gib;
        }
        let parsed_health = key_str(keys, "health").map(atof);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if let Some(h) = parsed_health
            && h > 0.0
        {
            v.health = h;
        } else if breakable && v.health <= 0.0 {
            v.health = 100.0;
        }
        self.spawn_origin = v.origin;
        self.spawn_health = v.health;
        self.spawn_solid = solid;
        v.movetype = MOVETYPE_PUSHSTEP;
        v.solid = solid;
        v.skin = buoyancy.clamp(0.0, 200.0) as i16;
        if buoyancy > 0.0 {
            v.flags |= FL_FLOAT;
        }
        v.friction = 1.0;
        eng.link_entity(id, false);
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.broken || player_slot(g, eng, other).is_none() {
            return;
        }
        let Some((other_vel, other_min_z, other_origin)) =
            eng.ent(other).map(|v| (v.velocity, v.absmin.z, v.origin))
        else {
            return;
        };
        let Some((self_vel, self_max_z, self_origin, self_mins, self_maxs)) = eng
            .ent(id)
            .map(|v| (v.velocity, v.absmax.z, v.origin, v.mins, v.maxs))
        else {
            return;
        };
        // Player standing on top rides cleanly instead of pushing it sideways.
        if other_min_z >= self_max_z - 2.0 {
            return;
        }
        let mut push = Vec3::new(other_vel.x, other_vel.y, 0.0);
        if push.length_squared() < 1.0 {
            let center = self_origin + (self_mins + self_maxs) * 0.5;
            let away = Vec3::new(center.x - other_origin.x, center.y - other_origin.y, 0.0);
            if away.length_squared() > 1e-4 {
                push = away.normalize() * 90.0;
            }
        }
        let speed = push.length().min(self.max_push_speed);
        if speed > 1.0 {
            let dir = push.normalize_or_zero();
            let scaled = dir * (speed * self.friction_factor);
            if let Some(v) = eng.ent_mut(id) {
                v.velocity.x = scaled.x;
                v.velocity.y = scaled.y;
                v.velocity.z = self_vel.z;
                v.flags &= !FL_ONGROUND;
            }
            self.play_push_sound(g, eng, id);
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
        if self.broken {
            return;
        }
        // Retail `mp.dll:0x100782b0..0x1007838e` (`CPushable::Use`): non-player (or null)
        // activator breaks a `SF_PUSH_BREAKABLE` pushable via `CBreakable::Use` unless it is
        // `matUnbreakableGlass` (`material == 7`).
        let Some(act) = activator.filter(|&a| player_slot(g, eng, a).is_some()) else {
            if self.breakable && self.material != 7 {
                self.shatter(g, eng, id, activator);
            }
            return;
        };
        let Some((act_org, act_vel, act_angles, act_btn)) = eng
            .ent(act)
            .map(|v| (v.origin, v.velocity, v.v_angle, v.button))
        else {
            return;
        };
        let box_center = eng
            .ent(id)
            .map_or(act_org, |v| v.origin + (v.mins + v.maxs) * 0.5);
        // `CPushable::Move`: holding `+use` drags the crate with the player (pulling it toward
        // the player when walking backward / away, or following player velocity).
        let horiz_vel = Vec3::new(act_vel.x, act_vel.y, 0.0);
        let scaled = if horiz_vel.length_squared() > 4.0 {
            let speed = horiz_vel.length().min(self.max_push_speed);
            horiz_vel.normalize_or_zero() * (speed * self.friction_factor)
        } else if act_btn & cs_sim::pm::consts::IN_BACK != 0 {
            let to_player = Vec3::new(act_org.x - box_center.x, act_org.y - box_center.y, 0.0)
                .normalize_or_zero();
            to_player * (120.0 * self.friction_factor)
        } else {
            let (forward, ..) = cs_sim::pm::math::angle_vectors(act_angles);
            let pull = Vec3::new(forward.x, forward.y, 0.0).normalize_or_zero();
            let dir = if pull.length_squared() > 0.01 {
                pull
            } else {
                Vec3::new(box_center.x - act_org.x, box_center.y - act_org.y, 0.0)
                    .normalize_or_zero()
            };
            dir * (120.0 * self.friction_factor)
        };
        if let Some(v) = eng.ent_mut(id) {
            v.velocity.x = scaled.x;
            v.velocity.y = scaled.y;
            v.flags &= !FL_ONGROUND;
        }
        if scaled.length_squared() > 1.0 {
            self.play_push_sound(g, eng, id);
        }
    }

    fn take_damage(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _inflictor: Option<EdictId>,
        attacker: Option<EdictId>,
        damage: f32,
        _bits: u32,
    ) -> bool {
        if !self.takes_damage() {
            return false;
        }
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.health -= damage;
        if v.health <= 0.0 {
            self.shatter(g, eng, id, attacker);
            return false;
        }
        let hits = material_hit_sounds(self.material);
        if !hits.is_empty() {
            let pick = g.random_range(0, (hits.len() - 1) as i32) as usize;
            let pitch = g.random_range(95, 110) as u8;
            eng.emit_sound(
                id,
                player::CHAN_VOICE,
                hits[pick],
                0.8,
                player::ATTN_NORM,
                pitch,
            );
        }
        true
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.broken = false;
        self.next_push_sound = 0.0;
        let (origin, health, solid) = (self.spawn_origin, self.spawn_health, self.spawn_solid);
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.health = health;
            v.solid = solid;
            v.effects &= !EF_NODRAW;
            v.flags &= !FL_ONGROUND;
        }
        eng.set_origin(id, origin);
    }
}

/// Moving conveyor belt (`func_conveyor`, `CFuncConveyor`).
pub(crate) struct FuncConveyor {
    speed: f32,
}

impl Default for FuncConveyor {
    fn default() -> Self {
        Self { speed: 100.0 }
    }
}

impl GameEntity for FuncConveyor {
    fn classname(&self) -> &'static str {
        "func_conveyor"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = mover_solid_kind(eng, id) else {
            return false;
        };
        let parsed_speed = key_str(keys, "speed").map(atof).unwrap_or(100.0);
        self.speed = if parsed_speed != 0.0 {
            parsed_speed
        } else {
            100.0
        };
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        set_movedir(v);
        v.movetype = MOVETYPE_PUSH;
        v.solid = if v.spawnflags & SF_CONVEYOR_NOTSOLID != 0 {
            SOLID_NOT
        } else {
            solid
        };
        v.speed = self.speed;
        // Retail `CFuncConveyor::Spawn`: the visual-only flag skips `FL_CONVEYOR` (no ground push).
        if v.spawnflags & SF_CONVEYOR_VISUAL == 0 {
            v.flags |= FL_CONVEYOR;
        }
        conveyor_update_speed(v, self.speed);
        eng.link_entity(id, false);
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
        if let Some(v) = eng.ent_mut(id) {
            v.speed = -v.speed;
            let speed = v.speed;
            conveyor_update_speed(v, speed);
        }
    }
}

/// `CFuncConveyor::UpdateSpeed`: the client scrolls `scroll*` textures from `rendercolor`
/// = (negative flag, `|speed| * 16` high byte, low byte).
fn conveyor_update_speed(v: &mut cs_engine::edict::EntVars, speed: f32) {
    let code = (speed.abs() * 16.0) as i32;
    v.rendercolor = [
        u8::from(speed < 0.0),
        ((code >> 8) & 0xFF) as u8,
        (code & 0xFF) as u8,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlatState {
    AtTop,
    AtBottom,
    GoingUp,
    GoingDown,
}

/// Vertical elevator platform (`func_plat`, `CFuncPlat`).
pub(crate) struct FuncPlat {
    pos1: Vec3,
    pos2: Vec3,
    speed: f32,
    wait: f32,
    state: PlatState,
    toggle_mode: bool,
    start_at_top: bool,
    use_disabled: bool,
    sounds: PlatSounds,
}

impl Default for FuncPlat {
    fn default() -> Self {
        Self {
            pos1: Vec3::ZERO,
            pos2: Vec3::ZERO,
            speed: 150.0,
            wait: 3.0,
            state: PlatState::AtBottom,
            toggle_mode: false,
            start_at_top: false,
            use_disabled: false,
            sounds: PlatSounds::default(),
        }
    }
}

impl FuncPlat {
    /// `CFuncPlat::GoUp`: the movement sound starts, the plat rises to the top position.
    fn go_up(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        self.sounds.start_moving(eng, id);
        self.state = PlatState::GoingUp;
        linear_move(eng, id, self.pos1, self.speed);
    }

    /// `CFuncPlat::GoDown`.
    fn go_down(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        self.sounds.start_moving(eng, id);
        self.state = PlatState::GoingDown;
        linear_move(eng, id, self.pos2, self.speed);
    }
}

impl GameEntity for FuncPlat {
    fn classname(&self) -> &'static str {
        "func_plat"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = mover_solid_kind(eng, id) else {
            return false;
        };
        let speed = key_str(keys, "speed").map(atof).unwrap_or(150.0);
        let lip = key_str(keys, "lip").map(atof).unwrap_or(8.0);
        let height_key = key_str(keys, "height").map(atof).unwrap_or(0.0);
        let wait = key_str(keys, "wait").map(atof).unwrap_or(3.0);
        self.speed = if speed > 0.0 { speed } else { 150.0 };
        self.wait = if wait > 0.0 { wait } else { 3.0 };
        self.sounds = PlatSounds::from_keys(eng, keys);

        let (origin, size, targetname, spawnflags) = {
            let Some(v) = eng.ent_mut(id) else {
                return false;
            };
            v.angles = Vec3::ZERO;
            v.movetype = MOVETYPE_PUSH;
            v.solid = solid;
            v.velocity = Vec3::ZERO;
            (v.origin, v.size, v.targetname.clone(), v.spawnflags)
        };
        let height = if height_key > 0.0 {
            height_key
        } else {
            (size.z - lip).max(8.0)
        };
        self.pos1 = origin;
        self.pos2 = origin - Vec3::new(0.0, 0.0, height);
        self.toggle_mode = (spawnflags & SF_PLAT_TOGGLE) != 0;
        self.start_at_top = !targetname.is_empty() && !self.toggle_mode;
        self.use_disabled = false;
        if self.start_at_top {
            self.state = PlatState::AtTop;
            eng.set_origin(id, self.pos1);
        } else {
            self.state = PlatState::AtBottom;
            eng.set_origin(id, self.pos2);
        }
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if player_slot(g, eng, other).is_none() || self.toggle_mode {
            return;
        }
        match self.state {
            PlatState::AtBottom => self.go_up(eng, id),
            PlatState::AtTop => {
                // `CPlatTrigger::Touch`: "delay going down".
                if let Some(v) = eng.ent_mut(id) {
                    v.nextthink = v.ltime + 1.0;
                }
            }
            _ => {}
        }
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
        // Retail `mp.dll:0x10091960..0x100919bc` (`CFuncPlat::PlatUse`):
        // - Toggle plats (`SF_PLAT_TOGGLE`): gate with `ShouldToggle(useType, state == AT_BOTTOM)`,
        //   then move only from `AT_TOP`/`AT_BOTTOM` (never reverse mid-flight).
        // - Named non-toggle plats (`start_at_top`): one-shot `SetUse(NULL)` from `AT_TOP` -> `GoDown`.
        // - Unnamed non-toggle plats (no separate `CPlatTrigger` child brush in cs-game): allow
        //   `AT_BOTTOM` -> `GoUp` while never reversing mid-flight.
        if self.toggle_mode {
            if !should_toggle(use_type, self.state == PlatState::AtBottom) {
                return;
            }
            match self.state {
                PlatState::AtBottom => self.go_up(eng, id),
                PlatState::AtTop => self.go_down(eng, id),
                PlatState::GoingUp | PlatState::GoingDown => {}
            }
        } else if self.start_at_top {
            if self.use_disabled {
                return;
            }
            self.use_disabled = true;
            if self.state == PlatState::AtTop {
                self.go_down(eng, id);
            }
        } else {
            match self.state {
                PlatState::AtBottom => self.go_up(eng, id),
                PlatState::AtTop => self.go_down(eng, id),
                PlatState::GoingUp | PlatState::GoingDown => {}
            }
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match self.state {
            PlatState::GoingUp => {
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.origin = self.pos1;
                }
                eng.set_origin(id, self.pos1);
                // `CFuncPlat::HitTop`: the movement sound stops, the stop sound plays.
                self.sounds.stop_moving(eng, id);
                self.sounds.arrived(eng, id);
                self.state = PlatState::AtTop;
                if !self.toggle_mode {
                    // "After a delay, the platform will automatically start going down again."
                    if let Some(v) = eng.ent_mut(id) {
                        v.nextthink = v.ltime + 3.0;
                    }
                }
            }
            PlatState::AtTop => {
                self.go_down(eng, id);
            }
            PlatState::GoingDown => {
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.origin = self.pos2;
                }
                eng.set_origin(id, self.pos2);
                // `CFuncPlat::HitBottom`.
                self.sounds.stop_moving(eng, id);
                self.sounds.arrived(eng, id);
                self.state = PlatState::AtBottom;
            }
            PlatState::AtBottom => {}
        }
    }

    fn blocked(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        // `CFuncPlat::Blocked` (`mp.dll` `0x1008ea50`): "Hurt the blocker a little", then
        // reverse.
        crate::entity::take_damage_of(g, eng, other, Some(id), Some(id), 1.0, dmg::CRUSH);
        match self.state {
            PlatState::GoingUp => self.go_down(eng, id),
            PlatState::GoingDown => self.go_up(eng, id),
            _ => {}
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.use_disabled = false;
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
        }
        if self.start_at_top {
            self.state = PlatState::AtTop;
            eng.set_origin(id, self.pos1);
        } else {
            self.state = PlatState::AtBottom;
            eng.set_origin(id, self.pos2);
        }
    }
}

/// Waypoint for `func_train` (`path_corner`, `CPathCorner`).
#[derive(Default)]
pub struct PathCorner {
    pub(crate) target: String,
    pub(crate) speed: f32,
    /// `m_flWait` (`GetDelay` of a corner): how long a train waits here, -1 for ever.
    pub(crate) wait: f32,
    /// `pev->message`: the targets a passing train fires.
    pub(crate) message: String,
}

impl GameEntity for PathCorner {
    fn classname(&self) -> &'static str {
        "path_corner"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.target = key_str(keys, "target").unwrap_or("").to_string();
        self.speed = key_str(keys, "speed").map(atof).unwrap_or(0.0);
        self.wait = key_str(keys, "wait").map(atof).unwrap_or(0.0);
        self.message = key_str(keys, "message").unwrap_or("").to_string();
        if let Some(v) = eng.ent_mut(id) {
            if v.target.is_empty() {
                v.target = self.target.clone();
            }
            v.speed = self.speed;
            v.movetype = MOVETYPE_NONE;
            v.solid = SOLID_NOT;
        }
        true
    }

    fn path_corner(&mut self) -> Option<&mut PathCorner> {
        Some(self)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrainState {
    /// Standing at a corner with nothing scheduled (waiting for a use, or at a dead end).
    Idle,
    /// Moving to the next corner (`SetMoveDone(Wait)`).
    Moving,
    /// Waiting at a corner for `m_flWait` (`SetThink(Next)`).
    Waiting,
}

/// `ShouldToggle(useType, currentState)`.
pub(crate) fn should_toggle(use_type: UseType, current: bool) -> bool {
    !(use_type != UseType::Toggle
        && use_type != UseType::Set
        && ((current && use_type == UseType::On) || (!current && use_type == UseType::Off)))
}

/// Track-following brush train (`func_train`, `CFuncTrain`; ReGameDLL `plats.cpp`, mp.dll).
pub(crate) struct FuncTrain {
    /// `pev->speed`: replaced by the speed of each corner the train leaves (when not 0).
    speed: f32,
    initial_speed: f32,
    /// `pev->target` as the map has it, and as it is now (the target of the next corner).
    initial_target: String,
    target: String,
    /// `m_pevCurrentTarget`: the corner the train is at or heading for.
    current: Option<EdictId>,
    /// `pev->enemy`: the last corner reached, to pop back to when a use stops the train.
    last: Option<EdictId>,
    /// `m_flWait`: the wait of the corner the train heads for.
    wait: f32,
    /// `SF_TRAIN_WAIT_RETRIGGER`.
    retrigger: bool,
    activated: bool,
    sounds: PlatSounds,
    spawn_origin: Vec3,
    state: TrainState,
    /// `pev->dmg` (`CFuncTrain::Spawn` defaults it to 2).
    damage: f32,
    /// `m_flActivateFinished`: `Blocked` hurts at most every 0.5 s.
    blocked_until: f64,
}

impl Default for FuncTrain {
    fn default() -> Self {
        Self {
            speed: 100.0,
            initial_speed: 100.0,
            initial_target: String::new(),
            target: String::new(),
            current: None,
            last: None,
            wait: 0.0,
            retrigger: false,
            activated: false,
            sounds: PlatSounds::default(),
            spawn_origin: Vec3::ZERO,
            state: TrainState::Idle,
            damage: 2.0,
            blocked_until: 0.0,
        }
    }
}

impl FuncTrain {
    /// `pTarg->pev->origin - (pev->mins + pev->maxs) * 0.5`: where the train's origin sits for
    /// its center to be on `corner`.
    fn corner_origin(eng: &EngineApi<'_>, train: EdictId, corner: EdictId) -> Option<Vec3> {
        let t = eng.ent(train)?;
        let c = eng.ent(corner)?;
        Some(c.origin - (t.mins + t.maxs) * 0.5)
    }

    /// `CFuncTrain::Activate`: the train jumps to its first corner; one without a name starts at
    /// once, a named one waits for a use.
    fn activate_train(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.activated {
            return;
        }
        self.activated = true;
        let Some(first) = find_by_targetname(eng, None, &self.initial_target) else {
            return;
        };
        self.target = eng.ent(first).map(|v| v.target.clone()).unwrap_or_default();
        self.current = Some(first);
        if let Some(pos) = Self::corner_origin(eng, id, first) {
            eng.set_origin(id, pos);
        }
        let unnamed = eng.ent(id).is_some_and(|v| v.targetname.is_empty());
        if unnamed {
            // "not triggered, so start immediately"
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = v.ltime + 0.1;
            }
            self.state = TrainState::Waiting;
        } else {
            self.retrigger = true;
        }
    }

    /// `CFuncTrain::Next`: head for the next corner (its speed is the one of the corner left),
    /// or stop for good at the end of the path.
    fn next(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let corner = if self.target.is_empty() {
            None
        } else {
            find_by_targetname(eng, None, &self.target)
        };
        let Some(corner) = corner else {
            self.sounds.stop_moving(eng, id);
            self.sounds.train_stopped(eng, id);
            self.state = TrainState::Idle;
            if let Some(v) = eng.ent_mut(id) {
                v.velocity = Vec3::ZERO;
                v.nextthink = 0.0;
            }
            return;
        };
        let (next_target, corner_wait, flags) = match eng.private_mut::<Box<dyn GameEntity>>(corner)
        {
            Some(e) => {
                let wait = e.path_corner().map_or(0.0, |c| c.wait);
                let (t, f) = eng
                    .ent(corner)
                    .map(|v| (v.target.clone(), v.spawnflags))
                    .unwrap_or_default();
                (t, wait, f)
            }
            None => return,
        };
        self.target = next_target;
        self.wait = corner_wait;
        if let Some(prev) = self.current
            && let Some(s) = eng.ent(prev).map(|v| v.speed)
            && s != 0.0
        {
            // "don't copy speed from target if it is 0 (uninitialized)"
            self.speed = s;
        }
        self.current = Some(corner);
        self.last = Some(corner);
        if flags & SF_CORNER_TELEPORT != 0 {
            if let Some(pos) = Self::corner_origin(eng, id, corner) {
                if let Some(v) = eng.ent_mut(id) {
                    v.effects |= player::EF_NOINTERP;
                }
                eng.set_origin(id, pos);
            }
            self.wait_at_corner(g, eng, id);
        } else if let Some(dest) = Self::corner_origin(eng, id, corner) {
            self.sounds.stop_moving(eng, id);
            self.sounds.start_moving(eng, id);
            if let Some(v) = eng.ent_mut(id) {
                v.effects &= !player::EF_NOINTERP;
            }
            self.state = TrainState::Moving;
            linear_move(eng, id, dest, self.speed);
        }
    }

    /// `CFuncTrain::Wait`: the corner's `message` fires, then the train waits for a use or the
    /// corner's wait before it goes on.
    fn wait_at_corner(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let mut corner_retrigger = false;
        if let Some(corner) = self.current {
            let flags = eng.ent(corner).map_or(0, |v| v.spawnflags);
            corner_retrigger = flags & SF_CORNER_WAITFORTRIG != 0;
            let message = eng
                .private_mut::<Box<dyn GameEntity>>(corner)
                .and_then(|e| e.path_corner().map(|c| c.message.clone()))
                .unwrap_or_default();
            if !message.is_empty() {
                crate::targets::fire_targets(
                    g,
                    eng,
                    &message,
                    Some(id),
                    Some(id),
                    UseType::Toggle,
                    0.0,
                );
                if flags & SF_CORNER_FIREONCE != 0
                    && let Some(c) = eng
                        .private_mut::<Box<dyn GameEntity>>(corner)
                        .and_then(|e| e.path_corner())
                {
                    c.message.clear();
                }
            }
        }
        if corner_retrigger || self.retrigger {
            self.retrigger = true;
            self.sounds.stop_moving(eng, id);
            self.sounds.train_stopped(eng, id);
            self.state = TrainState::Idle;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = 0.0;
            }
            return;
        }
        if self.wait != 0.0 {
            let wait = self.wait;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = v.ltime + f64::from(wait);
            }
            self.sounds.stop_moving(eng, id);
            self.sounds.train_stopped(eng, id);
            self.state = TrainState::Waiting;
        } else {
            self.next(g, eng, id);
        }
    }
}

impl GameEntity for FuncTrain {
    fn classname(&self) -> &'static str {
        "func_train"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = mover_solid_kind(eng, id) else {
            return false;
        };
        let parsed_speed = key_str(keys, "speed").map(atof).unwrap_or(0.0);
        self.speed = if parsed_speed != 0.0 {
            parsed_speed
        } else {
            100.0
        };
        self.initial_speed = self.speed;
        self.initial_target = key_str(keys, "target").unwrap_or("").to_string();
        self.target = self.initial_target.clone();
        self.sounds = PlatSounds::from_keys(eng, keys);
        let dmg_key = key_str(keys, "dmg").map(atof).unwrap_or(0.0);
        self.damage = if dmg_key == 0.0 { 2.0 } else { dmg_key };
        self.activated = false;
        self.retrigger = false;
        self.current = None;
        self.last = None;
        self.state = TrainState::Idle;
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        self.spawn_origin = v.origin;
        v.movetype = MOVETYPE_PUSH;
        v.solid = if v.spawnflags & SF_TRAIN_PASSABLE != 0 {
            SOLID_NOT
        } else {
            solid
        };
        v.velocity = Vec3::ZERO;
        // `Activate` normally comes with `ServerActivate`; an entity made later (no such
        // call) activates itself on its first think.
        if !self.initial_target.is_empty() && v.targetname.is_empty() {
            v.nextthink = v.ltime + 0.1;
        }
        eng.link_entity(id, false);
        true
    }

    fn activate(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.activate_train(eng, id);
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
        // Retail `mp.dll:0x10093690..0x10093743` (`CFuncTrain::Use`): ignores `useType` and
        // unconditionally toggles `SF_TRAIN_WAIT_RETRIGGER` (`self.retrigger`).
        if self.retrigger {
            // "Move toward my target"
            self.retrigger = false;
            self.next(g, eng, id);
        } else {
            self.retrigger = true;
            // "Pop back to last target if it's available"
            if let Some(last) = self.last
                && let Some(name) = eng.ent(last).map(|v| v.targetname.clone())
            {
                self.target = name;
            }
            self.state = TrainState::Idle;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = 0.0;
                v.velocity = Vec3::ZERO;
            }
            self.sounds.train_stopped(eng, id);
        }
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.activated {
            // An entity made after `ServerActivate`: activate, and an unnamed train sets off.
            self.activate_train(eng, id);
            if self.state == TrainState::Waiting {
                self.next(g, eng, id);
            }
            return;
        }
        match self.state {
            TrainState::Moving => {
                // `LinearMoveDone`: on the spot, then `Wait`.
                let dest = self.current.and_then(|c| Self::corner_origin(eng, id, c));
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.nextthink = 0.0;
                }
                if let Some(dest) = dest {
                    eng.set_origin(id, dest);
                }
                self.wait_at_corner(g, eng, id);
            }
            TrainState::Waiting => self.next(g, eng, id),
            TrainState::Idle => {}
        }
    }

    fn blocked(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        // `CFuncTrain::Blocked` (`mp.dll` `0x1008ecb0`): hurt the blocker by `pev->dmg`, at
        // most once every 0.5 s.
        let now = eng.time();
        if self.blocked_until > now {
            return;
        }
        self.blocked_until = now + 0.5;
        crate::entity::take_damage_of(g, eng, other, Some(id), Some(id), self.damage, dmg::CRUSH);
    }

    fn restart(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.activated = false;
        self.retrigger = false;
        self.current = None;
        self.last = None;
        self.speed = self.initial_speed;
        self.target = self.initial_target.clone();
        self.state = TrainState::Idle;
        let start = self.spawn_origin;
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
        }
        eng.set_origin(id, start);
        let _ = g;
        self.activate_train(eng, id);
    }
}

/// Rotating + vertical elevator platform (`func_platrot`, `CFuncPlatRot`).
pub(crate) struct FuncPlatRot {
    plat: FuncPlat,
    start_angles: Vec3,
    end_angles: Vec3,
}

impl Default for FuncPlatRot {
    fn default() -> Self {
        Self {
            plat: FuncPlat::default(),
            start_angles: Vec3::ZERO,
            end_angles: Vec3::ZERO,
        }
    }
}

impl FuncPlatRot {
    fn sync_rotation(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        let frac = eng.ent(id).map_or(0.0, |v| {
            let span = self.plat.pos1.z - self.plat.pos2.z;
            if span.abs() > 0.01 {
                ((v.origin.z - self.plat.pos2.z) / span).clamp(0.0, 1.0)
            } else {
                0.0
            }
        });
        let angles = self.start_angles.lerp(self.end_angles, frac);
        if let Some(v) = eng.ent_mut(id) {
            v.angles = angles;
        }
    }
}

impl GameEntity for FuncPlatRot {
    fn classname(&self) -> &'static str {
        "func_platrot"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let initial_angles = eng.ent(id).map_or(Vec3::ZERO, |v| v.angles);
        let rot = key_str(keys, "rotation").map(atof).unwrap_or(90.0);
        if !self.plat.spawn(eng, id, keys) {
            return false;
        }
        self.start_angles = initial_angles;
        self.end_angles = initial_angles + Vec3::new(0.0, rot, 0.0);
        self.sync_rotation(eng, id);
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        self.plat.touch(g, eng, id, other);
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        caller: Option<EdictId>,
        use_type: UseType,
        value: f32,
    ) {
        self.plat
            .use_(g, eng, id, activator, caller, use_type, value);
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.plat.think(g, eng, id);
        self.sync_rotation(eng, id);
    }

    fn blocked(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        // `CFuncPlatRot` inherits `CFuncPlat::Blocked`.
        self.plat.blocked(g, eng, id, other);
    }

    fn restart(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.plat.restart(g, eng, id);
        self.sync_rotation(eng, id);
    }
}

const SF_PATH_DISABLED: u32 = 1 << 0;
const SF_PATH_ALTREVERSE: u32 = 1 << 2;

/// Track node for `func_tracktrain` and `func_vehicle` (`path_track`, `CPathTrack`).
#[derive(Default)]
pub(crate) struct PathTrack {
    next_target: String,
    alt_path: String,
    use_alt: bool,
    disabled: bool,
    initial_disabled: bool,
}

impl GameEntity for PathTrack {
    fn classname(&self) -> &'static str {
        "path_track"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.next_target = key_str(keys, "target").unwrap_or("").to_string();
        self.alt_path = key_str(keys, "altpath").unwrap_or("").to_string();
        self.use_alt = false;
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        self.initial_disabled = v.spawnflags & SF_PATH_DISABLED != 0;
        self.disabled = self.initial_disabled;
        let _ = SF_PATH_ALTREVERSE;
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
        if !self.alt_path.is_empty() {
            self.use_alt = match use_type {
                UseType::On => true,
                UseType::Off => false,
                UseType::Toggle | UseType::Set => !self.use_alt,
            };
            let chosen = if self.use_alt {
                self.alt_path.clone()
            } else {
                self.next_target.clone()
            };
            if let Some(v) = eng.ent_mut(id) {
                v.target = chosen;
            }
        } else {
            self.disabled = !self.disabled;
            if let Some(v) = eng.ent_mut(id) {
                if self.disabled {
                    v.spawnflags |= SF_PATH_DISABLED;
                } else {
                    v.spawnflags &= !SF_PATH_DISABLED;
                }
            }
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.disabled = self.initial_disabled;
        self.use_alt = false;
        let next = self.next_target.clone();
        if let Some(v) = eng.ent_mut(id) {
            v.target = next;
            if self.disabled {
                v.spawnflags |= SF_PATH_DISABLED;
            } else {
                v.spawnflags &= !SF_PATH_DISABLED;
            }
        }
    }
}

const SF_TRACK_NOPITCH: u32 = 1 << 0;
/// `SF_TRACKTRAIN_NOCONTROL`: a player cannot take the controls (`OnControls` only).
const SF_TRACKTRAIN_NOCONTROL: u32 = 1 << 1;
/// `SF_TRACKTRAIN_FORWARDONLY`: `USE_SET` clamps speed to `[0, max_speed]`.
const SF_TRACK_FORWARD_ONLY: u32 = 1 << 2;
const SF_TRACK_PASSABLE: u32 = 1 << 3;
const SF_TRACK_FIXED_ORIENTATION: u32 = 1 << 4;
const GEAR_SPEEDS: [f32; 5] = [0.0, 0.25, 0.5, 0.75, 1.0];

/// Retail `CFuncVehicle::Precache` (`mp.dll` `0x100bc8f0..0x100bc98a`): `sounds 1..=6` map to
/// `vehicle1..4`, `vehicle6`, `vehicle7` (`vehicle5.wav` does not exist in retail Half-Life / CS).
const VEHICLE_SOUNDS: [&str; 6] = [
    "plats/vehicle1.wav",
    "plats/vehicle2.wav",
    "plats/vehicle3.wav",
    "plats/vehicle4.wav",
    "plats/vehicle6.wav",
    "plats/vehicle7.wav",
];

/// Resolves a `func_vehicle` `sounds` key (`CFuncVehicle::Spawn` `0x100bcbe3` defaults `0` to `3`,
/// `CFuncVehicle::Precache` `0x100bc918..0x100bc98a` maps `1..=5` to `vehicle1..4,6` and `6`/other
/// to `vehicle7`).
pub(crate) fn vehicle_sound_for_index(sounds: i32) -> &'static str {
    let s = if sounds == 0 { 3 } else { sounds };
    match s {
        1 => VEHICLE_SOUNDS[0],
        2 => VEHICLE_SOUNDS[1],
        3 => VEHICLE_SOUNDS[2],
        4 => VEHICLE_SOUNDS[3],
        5 => VEHICLE_SOUNDS[4],
        _ => VEHICLE_SOUNDS[5],
    }
}

/// Player-controllable `path_track` train (`func_tracktrain`, `CFuncTrackTrain`).
pub(crate) struct FuncTrackTrain {
    initial_target: String,
    current_target: String,
    max_speed: f32,
    start_speed: f32,
    speed: f32,
    height: f32,
    damage: f32,
    gear: u8,
    control_mins: Vec3,
    control_maxs: Vec3,
    initialized: bool,
    spawn_origin: Vec3,
    spawn_angles: Vec3,
}

impl Default for FuncTrackTrain {
    fn default() -> Self {
        Self {
            initial_target: String::new(),
            current_target: String::new(),
            max_speed: 200.0,
            start_speed: 0.0,
            speed: 0.0,
            height: 0.0,
            damage: 0.0,
            gear: 0,
            control_mins: Vec3::ZERO,
            control_maxs: Vec3::ZERO,
            initialized: false,
            spawn_origin: Vec3::ZERO,
            spawn_angles: Vec3::ZERO,
        }
    }
}

impl FuncTrackTrain {
    fn snap_to_initial_track(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        if self.initial_target.is_empty() {
            return;
        }
        let Some(node) = find_by_targetname(eng, None, &self.initial_target) else {
            return;
        };
        let Some((node_org, next)) = eng.ent(node).map(|v| (v.origin, v.target.clone())) else {
            return;
        };
        let pos = node_org + Vec3::new(0.0, 0.0, self.height);
        eng.set_origin(id, pos);
        if !next.is_empty() {
            self.current_target = next;
            if let Some(next_node) = find_by_targetname(eng, None, &self.current_target)
                && let Some(next_org) = eng.ent(next_node).map(|v| v.origin)
            {
                self.orient_along(eng, id, next_org - node_org);
            }
        }
    }

    fn orient_along(&self, eng: &mut EngineApi<'_>, id: EdictId, dir: Vec3) {
        if dir.length_squared() < 1e-4 {
            return;
        }
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        if v.spawnflags & SF_TRACK_FIXED_ORIENTATION != 0 {
            return;
        }
        let mut ang = crate::intro::vec_to_angles(dir.normalize());
        // `CFuncTrackTrain::Next`: "The train actually points west" (a model's front is -X).
        ang.y += 180.0;
        if ang.y >= 360.0 {
            ang.y -= 360.0;
        }
        if v.spawnflags & SF_TRACK_NOPITCH != 0 {
            ang.x = 0.0;
        }
        v.angles = ang;
    }

    fn step_along_track(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.initialized {
            self.snap_to_initial_track(eng, id);
        }
        if self.speed.abs() < 1.0 || self.current_target.is_empty() {
            if let Some(v) = eng.ent_mut(id) {
                v.velocity = Vec3::ZERO;
            }
            return;
        }
        let Some(node) = find_by_targetname(eng, None, &self.current_target) else {
            self.speed = 0.0;
            if let Some(v) = eng.ent_mut(id) {
                v.velocity = Vec3::ZERO;
                v.nextthink = 0.0;
            }
            return;
        };
        let Some((node_org, next, disabled)) = eng.ent(node).map(|v| {
            (
                v.origin,
                v.target.clone(),
                v.spawnflags & SF_PATH_DISABLED != 0,
            )
        }) else {
            return;
        };
        if disabled {
            self.speed = 0.0;
            self.gear = 1;
            if let Some(v) = eng.ent_mut(id) {
                v.velocity = Vec3::ZERO;
                v.nextthink = 0.0;
            }
            return;
        }
        let target_pos = node_org + Vec3::new(0.0, 0.0, self.height);
        let cur_org = eng.ent(id).map_or(Vec3::ZERO, |v| v.origin);
        let delta = target_pos - cur_org;
        let dist = delta.length();
        if dist < 12.0 {
            if next.is_empty() {
                // Dead-end stop.
                self.speed = 0.0;
                self.gear = 1;
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.nextthink = 0.0;
                }
                eng.set_origin(id, target_pos);
                return;
            }
            self.current_target = next;
        }
        let dir = if dist > 0.1 { delta / dist } else { Vec3::X };
        self.orient_along(eng, id, dir);
        let vel = dir * self.speed;
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = vel;
            v.nextthink = v.ltime + 0.05;
        }
    }
}

impl GameEntity for FuncTrackTrain {
    fn classname(&self) -> &'static str {
        "func_tracktrain"
    }

    /// `CFuncTrackTrain::ObjectCaps`: `(CBaseEntity::ObjectCaps() & ~FCAP_ACROSS_TRANSITION) |
    /// FCAP_DIRECTIONAL_USE`; no use key, the train is driven by its controls.
    fn object_caps(&self) -> i32 {
        FCAP_DIRECTIONAL_USE
    }

    /// Retail `mp.dll:0x10091510..0x1009162b` (`CFuncTrackTrain::OnControls`): returns `false`
    /// whenever `SF_TRACKTRAIN_NOCONTROL` is set; otherwise tests `tester`'s origin transformed
    /// into the train's local axes against `[control_mins, control_maxs]`.
    /// Note `mp.dll:0x100915d7` (`xorps xmm2, [0x100d3bd0]`): GoldSrc's `AngleVectors` yields
    /// `right = (0, -1, 0)` at zero angles, so local Y is **`-offset.dot(right)`**.
    fn on_controls(&self, eng: &EngineApi<'_>, id: EdictId, tester: EdictId) -> bool {
        let Some(train) = eng.ent(id) else {
            return false;
        };
        if train.spawnflags & SF_TRACKTRAIN_NOCONTROL != 0 {
            return false;
        }
        let Some(test) = eng.ent(tester) else {
            return false;
        };
        let offset = test.origin - train.origin;
        let (forward, right, up) = cs_sim::pm::math::angle_vectors(train.angles);
        let local = Vec3::new(offset.dot(forward), -offset.dot(right), offset.dot(up));
        let (cmins, cmaxs) = if self.control_mins == Vec3::ZERO && self.control_maxs == Vec3::ZERO {
            (train.mins, train.maxs)
        } else {
            (self.control_mins, self.control_maxs)
        };
        local.x >= cmins.x
            && local.x <= cmaxs.x
            && local.y >= cmins.y
            && local.y <= cmaxs.y
            && local.z >= cmins.z
            && local.z <= cmaxs.z
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(base_solid) = mover_solid_kind(eng, id) else {
            return false;
        };
        let speed = key_str(keys, "speed").map(atof).unwrap_or(200.0);
        let start_speed = key_str(keys, "startspeed").map(atof).unwrap_or(0.0);
        self.damage = key_str(keys, "dmg").map(atof).unwrap_or(0.0);
        self.height = key_str(keys, "height").map(atof).unwrap_or(0.0);
        self.max_speed = if speed > 0.0 { speed } else { 200.0 };
        self.start_speed = start_speed;
        self.speed = start_speed;
        self.gear = 0;
        self.initial_target = key_str(keys, "target").unwrap_or("").to_string();
        self.current_target = self.initial_target.clone();
        self.initialized = false;

        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        self.control_mins = v.mins;
        self.control_maxs = v.maxs;
        self.spawn_origin = v.origin;
        self.spawn_angles = v.angles;
        v.movetype = MOVETYPE_PUSH;
        v.solid = if v.spawnflags & SF_TRACK_PASSABLE != 0 {
            SOLID_NOT
        } else {
            base_solid
        };
        if !self.initial_target.is_empty() {
            // Defer initial path_track snap slightly so all map path_track entities have spawned.
            v.nextthink = v.ltime + 0.05;
        }
        eng.link_entity(id, false);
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
        value: f32,
    ) {
        if !self.initialized {
            self.snap_to_initial_track(eng, id);
        }
        // Retail `mp.dll:0x10093500..0x10093686` (`CFuncTrackTrain::Use`): never checks
        // `SF_TRACKTRAIN_NOCONTROL` and never branches on whether `activator` is a player.
        if use_type != UseType::Set {
            if !should_toggle(use_type, self.speed != 0.0) {
                return;
            }
            if self.speed == 0.0 {
                self.speed = self.max_speed;
                self.step_along_track(eng, id);
            } else {
                self.speed = 0.0;
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.avelocity = Vec3::ZERO;
                    v.nextthink = 0.0;
                }
            }
        } else {
            let max_i = (self.max_speed as i32).max(1);
            let cur_step = ((self.speed * 4.0) as i32 / max_i) as f32 * 0.25;
            let forward_only = eng
                .ent(id)
                .is_some_and(|v| v.spawnflags & SF_TRACK_FORWARD_ONLY != 0);
            let min_scale = if forward_only { 0.0 } else { -1.0 };
            let delta = (cur_step + 0.25 * value).clamp(min_scale, 1.0);
            self.speed = self.max_speed * delta;
            if self.speed.abs() < 1.0 {
                self.speed = 0.0;
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.avelocity = Vec3::ZERO;
                    v.nextthink = 0.0;
                }
            } else {
                self.step_along_track(eng, id);
            }
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.step_along_track(eng, id);
    }

    fn blocked(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.damage > 0.0
            && let Some(slot) = player_slot(g, eng, other)
        {
            player::take_damage(
                g,
                eng,
                slot as u8,
                Some(id),
                Some(id),
                self.damage,
                dmg::CRUSH,
            );
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.speed = self.start_speed;
        self.gear = 0;
        self.current_target = self.initial_target.clone();
        self.initialized = false;
        let (org, ang) = (self.spawn_origin, self.spawn_angles);
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.angles = ang;
            v.nextthink = if !self.initial_target.is_empty() {
                v.ltime + 0.05
            } else {
                0.0
            };
        }
        eng.set_origin(id, org);
    }
}

/// Control console brush linked to a `func_tracktrain` (`func_traincontrols`, `CFuncTrainControls`).
#[derive(Default)]
pub(crate) struct FuncTrainControls {
    target: String,
}

impl GameEntity for FuncTrainControls {
    fn classname(&self) -> &'static str {
        "func_traincontrols"
    }

    /// Retail `mp.dll:0x10001af0` (`CFuncTrainControls::ObjectCaps`): returns `0`.
    fn object_caps(&self) -> i32 {
        0
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.target = key_str(keys, "target").unwrap_or("").to_string();
        let has_coll = eng.has_world_collision();
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if brush_model_number(&v.model).is_none()
            && has_coll
            && (v.maxs - v.mins).length_squared() <= 0.0
        {
            return false;
        }
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        eng.link_entity(id, false);
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        value: f32,
    ) {
        if let Some(train) = find_by_targetname(eng, None, &self.target) {
            crate::entity::use_entity(g, eng, train, activator, Some(id), use_type, value);
        }
    }
}

/// CS 1.6 drivable brush vehicle (`func_vehicle`, `CFuncVehicle`, used on `cs_siege`, `de_jeepathon2k`).
pub(crate) struct FuncVehicle {
    initial_target: String,
    max_speed: f32,
    speed: f32,
    damage: f32,
    length: f32,
    width: f32,
    gear: u8,
    driver_slot: Option<u8>,
    engine_sound: Option<&'static str>,
    engine_playing: bool,
    spawn_origin: Vec3,
    spawn_angles: Vec3,
}

impl Default for FuncVehicle {
    fn default() -> Self {
        Self {
            initial_target: String::new(),
            max_speed: 165.0,
            speed: 0.0,
            damage: 0.0,
            length: 0.0,
            width: 0.0,
            gear: 0,
            driver_slot: None,
            engine_sound: None,
            engine_playing: false,
            spawn_origin: Vec3::ZERO,
            spawn_angles: Vec3::ZERO,
        }
    }
}

impl FuncVehicle {
    fn clear_driver(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        g.vehicle_drivers.remove(&id);
        if let Some(slot) = self.driver_slot.take() {
            messages::train(eng, slot, 0);
            let pid = eng.client_edict(slot);
            if let Some(pv) = eng.ent_mut(pid) {
                pv.flags &= !FL_ONTRAIN;
            }
        }
        self.stop_engine_sound(eng, id);
    }

    fn update_engine_sound(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let Some(sample) = self.engine_sound else {
            return;
        };
        if self.speed.abs() < 1.0 {
            self.stop_engine_sound(eng, id);
            return;
        }
        let frac = (self.speed.abs() / self.max_speed.max(1.0)).clamp(0.0, 1.0);
        let pitch = (85.0 + frac * 55.0).clamp(80.0, 160.0) as u8;
        eng.emit_sound(id, 6, sample, 0.85, player::ATTN_NORM, pitch);
        self.engine_playing = true;
    }

    fn stop_engine_sound(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.engine_playing {
            return;
        }
        self.engine_playing = false;
        if let Some(sample) = self.engine_sound
            && let Some(origin) = eng.ent(id).map(|v| v.origin)
        {
            eng.emit_ambient_sound(
                id,
                origin,
                sample,
                0.0,
                0.0,
                cs_proto48::messages::SND_FL_STOP as i32,
                i32::from(player::PITCH_NORM),
            );
        }
    }
}

impl GameEntity for FuncVehicle {
    fn classname(&self) -> &'static str {
        "func_vehicle"
    }

    fn classify(&self) -> i32 {
        crate::entity::CLASS_VEHICLE
    }

    fn vehicle_driver(&self) -> Option<u8> {
        self.driver_slot
    }

    fn object_caps(&self) -> i32 {
        FCAP_ACROSS_TRANSITION | FCAP_IMPULSE_USE
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = mover_solid_kind(eng, id) else {
            return false;
        };
        let speed = key_str(keys, "speed").map(atof).unwrap_or(165.0);
        self.max_speed = if speed > 0.0 { speed } else { 165.0 };
        self.damage = key_str(keys, "dmg").map(atof).unwrap_or(0.0);
        self.length = key_str(keys, "length").map(atof).unwrap_or(0.0);
        self.width = key_str(keys, "width").map(atof).unwrap_or(0.0);
        self.initial_target = key_str(keys, "target").unwrap_or("").to_string();
        let snd_idx = key_str(keys, "sounds").map(atoi).unwrap_or(0);
        let sample = vehicle_sound_for_index(snd_idx);
        self.engine_sound = Some(sample);
        let _ = eng.precache_sound(sample);
        let _ = eng.precache_sound("plats/vehicle_brake1.wav");
        let _ = eng.precache_sound("plats/vehicle_start1.wav");
        self.speed = 0.0;
        self.gear = 0;
        self.driver_slot = None;
        self.engine_playing = false;

        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        self.spawn_origin = v.origin;
        self.spawn_angles = v.angles;
        v.speed = 0.0;
        v.movetype = MOVETYPE_PUSH;
        v.solid = solid;
        eng.link_entity(id, false);
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        value: f32,
    ) {
        if use_type == UseType::Off {
            self.clear_driver(g, eng, id);
            self.speed = 0.0;
            self.gear = 0;
            if let Some(v) = eng.ent_mut(id) {
                v.velocity = Vec3::ZERO;
                v.avelocity = Vec3::ZERO;
                v.nextthink = 0.0;
            }
            return;
        }
        let Some(act) = activator else {
            return;
        };
        let Some(slot) = player_slot(g, eng, act) else {
            return;
        };
        let slot_u8 = slot as u8;
        if let Some(old_slot) = self.driver_slot
            && old_slot != slot_u8
        {
            self.clear_driver(g, eng, id);
        }
        self.driver_slot = Some(slot_u8);
        g.vehicle_drivers.insert(id, slot_u8);
        if let Some(pv) = eng.ent_mut(act) {
            pv.flags |= FL_ONTRAIN;
        }
        self.gear = if use_type == UseType::Set && (0.0..=5.0).contains(&value) {
            value as u8
        } else if self.gear >= 4 {
            1
        } else {
            (self.gear + 1).max(2)
        };
        let idx = usize::from(self.gear.saturating_sub(1)).min(4);
        self.speed = self.max_speed * GEAR_SPEEDS[idx];
        messages::train(eng, slot_u8, self.gear);

        let forward = eng
            .ent(id)
            .map_or(Vec3::X, |v| cs_sim::pm::math::angle_vectors(v.angles).0);
        let vel = forward * self.speed;
        if let Some(v) = eng.ent_mut(id) {
            v.speed = self.speed;
            v.velocity = vel;
            v.nextthink = v.ltime + 0.05;
        }
        self.update_engine_sound(eng, id);
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let mut turn_yaw = 0.0_f32;
        if let Some(slot) = self.driver_slot {
            let alive = g
                .players
                .get(usize::from(slot))
                .and_then(Option::as_ref)
                .is_some_and(|p| p.alive);
            if !alive {
                self.clear_driver(g, eng, id);
                self.speed = 0.0;
                self.gear = 0;
            } else if let Some(btn) = eng.ent(eng.client_edict(slot)).map(|v| v.button) {
                if btn & cs_sim::pm::consts::IN_FORWARD != 0 {
                    self.speed = (self.speed + self.max_speed * 0.15).min(self.max_speed);
                } else if btn & cs_sim::pm::consts::IN_BACK != 0 {
                    self.speed = (self.speed - self.max_speed * 0.15).max(-self.max_speed * 0.4);
                }
                let steer_sign = if self.speed < -1.0 { -1.0 } else { 1.0 };
                if btn & cs_sim::pm::consts::IN_MOVELEFT != 0 {
                    turn_yaw = 60.0 * steer_sign;
                } else if btn & cs_sim::pm::consts::IN_MOVERIGHT != 0 {
                    turn_yaw = -60.0 * steer_sign;
                }
            }
        }
        if self.speed.abs() < 1.0 && self.driver_slot.is_none() {
            if let Some(v) = eng.ent_mut(id) {
                v.speed = 0.0;
                v.velocity = Vec3::ZERO;
                v.avelocity = Vec3::ZERO;
                v.nextthink = 0.0;
            }
            self.stop_engine_sound(eng, id);
            return;
        }
        let forward = eng
            .ent(id)
            .map_or(Vec3::X, |v| cs_sim::pm::math::angle_vectors(v.angles).0);
        let vel = forward * self.speed;
        let avel = if self.speed.abs() >= 1.0 {
            Vec3::new(0.0, turn_yaw, 0.0)
        } else {
            Vec3::ZERO
        };
        if let Some(v) = eng.ent_mut(id) {
            v.speed = self.speed;
            v.velocity = vel;
            v.avelocity = avel;
            v.nextthink = v.ltime + 0.05;
        }
        self.update_engine_sound(eng, id);
    }

    /// `CFuncVehicle::Blocked` (`mp.dll` `0x100ba5f0..0x100ba8da`):
    /// 1. Standing riders (`FL_ONGROUND && groundentity == Some(id)`) inherit vehicle velocity
    ///    and return unharmed (`0x100ba607..0x100ba641`).
    /// 2. Otherwise knocks the blocker away (`dir * pev->dmg`, `velocity.z += 300.0`,
    ///    `0x100ba648..0x100ba733`, `+0x1e0 = pev->dmg`) and slows only `pev->velocity`
    ///    (`velocity *= 0.85`, `0x100ba73a..0x100ba76a`; `pev->speed` untouched).
    /// 3. Checks the oriented bounding box (`length * 0.5`, `width * 0.5`, `origin.z..origin.z + 2*|maxs.z-mins.z|`);
    ///    if outside (`0x100ba857..0x100ba8d2`), deals `150.0` `DMG_CRUSH` (`TakeDamage(pev, pev, 150.0, DMG_CRUSH)`).
    fn blocked(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        let Some((v_origin, v_vel, v_angles, v_mins, v_maxs)) = eng
            .ent(id)
            .map(|v| (v.origin, v.velocity, v.angles, v.mins, v.maxs))
        else {
            return;
        };
        let Some((o_origin, o_flags, o_ground)) =
            eng.ent(other).map(|o| (o.origin, o.flags, o.groundentity))
        else {
            return;
        };

        // 1. Standing on top of the vehicle: carry passenger without crushing.
        if (o_flags & cs_engine::consts::FL_ONGROUND != 0) && o_ground == Some(id) {
            if let Some(o) = eng.ent_mut(other) {
                o.velocity = v_vel;
            }
            return;
        }

        // 2. Collision knockback (`dir * pev->dmg + (0, 0, 300)`) & 0.85x `pev->velocity` slowdown.
        let diff = o_origin - v_origin;
        let len = diff.length();
        let dir = if len > 0.0 { diff / len } else { Vec3::ZERO };
        if let Some(o) = eng.ent_mut(other) {
            let mut push = dir * self.damage;
            push.z += 300.0;
            o.velocity = push;
        }
        if let Some(v) = eng.ent_mut(id) {
            v.velocity *= 0.85;
        }

        // 3. Oriented cabin box check (`0x100ba7a9..0x100ba8c2`).
        let (fwd, right, _) = cs_sim::pm::math::angle_vectors(v_angles);
        let half_len = self.length * 0.5;
        let half_wid = self.width * 0.5;
        let c1_x = v_origin.x + fwd.x * half_len - right.x * half_wid;
        let c2_x = v_origin.x - fwd.x * half_len + right.x * half_wid;
        let c1_y = v_origin.y + fwd.y * half_len - right.y * half_wid;
        let c2_y = v_origin.y - fwd.y * half_len + right.y * half_wid;
        let min_x = c1_x.min(c2_x);
        let max_x = c1_x.max(c2_x);
        let min_y = c1_y.min(c2_y);
        let max_y = c1_y.max(c2_y);
        let min_z = v_origin.z;
        let max_z = v_origin.z + 2.0 * (v_maxs.z - v_mins.z).abs();

        let outside = o_origin.x < min_x
            || o_origin.x > max_x
            || o_origin.y < min_y
            || o_origin.y > max_y
            || o_origin.z < min_z
            || o_origin.z > max_z;
        if outside {
            const VEHICLE_CRUSH_DAMAGE: f32 = 150.0;
            if let Some(slot) = player_slot(g, eng, other) {
                player::take_damage(
                    g,
                    eng,
                    slot as u8,
                    Some(id),
                    Some(id),
                    VEHICLE_CRUSH_DAMAGE,
                    dmg::CRUSH,
                );
            } else {
                crate::entity::with_entity(g, eng, other, |ent, g, eng| {
                    ent.take_damage(
                        g,
                        eng,
                        other,
                        Some(id),
                        Some(id),
                        VEHICLE_CRUSH_DAMAGE,
                        dmg::CRUSH,
                    );
                });
            }
        }
    }

    fn restart(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.clear_driver(g, eng, id);
        self.speed = 0.0;
        self.gear = 0;
        let (org, ang) = (self.spawn_origin, self.spawn_angles);
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.avelocity = Vec3::ZERO;
            v.angles = ang;
            v.nextthink = 0.0;
        }
        eng.set_origin(id, org);
    }
}

/// Steering/throttle wheel brush for a `func_vehicle` (`func_vehiclecontrols`, `CFuncVehicleControls`).
#[derive(Default)]
pub(crate) struct FuncVehicleControls {
    target: String,
}

impl GameEntity for FuncVehicleControls {
    fn classname(&self) -> &'static str {
        "func_vehiclecontrols"
    }

    fn object_caps(&self) -> i32 {
        FCAP_ACROSS_TRANSITION | FCAP_IMPULSE_USE
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.target = key_str(keys, "target").unwrap_or("").to_string();
        let has_coll = eng.has_world_collision();
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if brush_model_number(&v.model).is_none()
            && has_coll
            && (v.maxs - v.mins).length_squared() <= 0.0
        {
            return false;
        }
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        eng.link_entity(id, false);
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        value: f32,
    ) {
        if let Some(vehicle) = find_by_targetname(eng, None, &self.target) {
            crate::entity::use_entity(g, eng, vehicle, activator, Some(id), use_type, value);
        }
    }
}

/// Firing mode for mounted turret brush entities (`func_tank*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TankKind {
    Bullet,
    Laser,
    Mortar,
    Rocket,
}

/// Mounted brush turret (`func_tank`, `func_tanklaser`, `func_tankmortar`, `func_tankrocket`).
pub(crate) struct FuncTank {
    class: &'static str,
    kind: TankKind,
    fire_rate: f32,
    damage: f32,
    next_fire: f64,
    active: bool,
    start_on: bool,
    spawn_angles: Vec3,
    controller: Option<EdictId>,
}

impl FuncTank {
    pub(crate) fn new(class: &'static str, kind: TankKind) -> Self {
        Self {
            class,
            kind,
            fire_rate: 1.0,
            damage: 25.0,
            next_fire: 0.0,
            active: false,
            start_on: false,
            spawn_angles: Vec3::ZERO,
            controller: None,
        }
    }

    fn fire_once(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        attacker: Option<EdictId>,
    ) {
        let Some((origin, angles)) = eng.ent(id).map(|v| (v.origin, v.angles)) else {
            return;
        };
        let (fwd, _, _) = cs_sim::pm::math::angle_vectors(angles);
        let start = origin + fwd * 32.0;
        let end = start + fwd * 4096.0;
        let tr = eng.trace_line(start, end, MoveFilter::Normal, Some(id));
        match self.kind {
            TankKind::Bullet => {
                if let Some(hit) = tr.ent {
                    crate::entity::take_damage_of(
                        g,
                        eng,
                        hit,
                        Some(id),
                        attacker.or(Some(id)),
                        self.damage,
                        dmg::BULLET,
                    );
                }
                eng.send_temp_entity(
                    MsgDest::Pvs(tr.trace.end_pos),
                    &tempent::sparks(tr.trace.end_pos),
                );
            }
            TankKind::Laser => {
                let sprite = eng.model_index("sprites/laserbeam.spr").unwrap_or(0);
                let params = BeamParams {
                    sprite,
                    start_frame: 0,
                    frame_rate: 10,
                    life: 2,
                    width: 12,
                    noise: 0,
                    color: [255, 64, 32],
                    brightness: 255,
                    speed: 0,
                };
                eng.send_temp_entity(
                    MsgDest::Pvs(start),
                    &tempent::beam_points(start, tr.trace.end_pos, &params),
                );
                if let Some(hit) = tr.ent {
                    crate::entity::take_damage_of(
                        g,
                        eng,
                        hit,
                        Some(id),
                        attacker.or(Some(id)),
                        self.damage,
                        dmg::BURN,
                    );
                }
            }
            TankKind::Mortar | TankKind::Rocket => {
                let spr = eng.model_index("sprites/fexplo.spr").unwrap_or(0);
                let hit = tr.trace.end_pos;
                eng.send_temp_entity(
                    MsgDest::Pvs(hit),
                    &tempent::explosion(hit, spr, 25, 15, explflag::NONE),
                );
                radius_damage(
                    g,
                    eng,
                    hit,
                    Some(id),
                    None,
                    attacker.or(Some(id)),
                    self.damage.max(60.0),
                    180.0,
                    dmg::BLAST,
                );
            }
        }
        use_targets(g, eng, id, attacker, UseType::Toggle, 0.0);
    }
}

impl GameEntity for FuncTank {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn object_caps(&self) -> i32 {
        FCAP_ACROSS_TRANSITION | FCAP_IMPULSE_USE
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = mover_solid_kind(eng, id) else {
            return false;
        };
        if self.kind == TankKind::Laser {
            let _ = eng.precache_model("sprites/laserbeam.spr");
        }
        self.fire_rate = key_str(keys, "firerate").map(atof).unwrap_or(1.0).max(0.1);
        self.damage = key_str(keys, "bullet_damage")
            .or_else(|| key_str(keys, "iMagnitude"))
            .map(atof)
            .unwrap_or(match self.kind {
                TankKind::Bullet => 15.0,
                TankKind::Laser => 25.0,
                TankKind::Mortar | TankKind::Rocket => 80.0,
            });
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        self.spawn_angles = v.angles;
        self.start_on = v.spawnflags & 1 != 0;
        self.active = self.start_on;
        self.controller = None;
        self.next_fire = 0.0;
        v.solid = solid;
        v.movetype = MOVETYPE_PUSH;
        if self.active {
            v.nextthink = v.ltime + 0.1;
        }
        eng.link_entity(id, false);
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        _value: f32,
    ) {
        if let Some(act) = activator
            && player_slot(g, eng, act).is_some()
        {
            if use_type == UseType::Off || self.controller == Some(act) {
                self.controller = None;
                self.active = false;
                if let Some(v) = eng.ent_mut(id) {
                    v.nextthink = 0.0;
                }
                return;
            }
            self.controller = Some(act);
            self.active = true;
            if let Some(act_ang) = eng.ent(act).map(|v| v.v_angle)
                && let Some(v) = eng.ent_mut(id)
            {
                v.angles = act_ang;
            }
            self.fire_once(g, eng, id, Some(act));
            self.next_fire = eng.time() + f64::from(1.0 / self.fire_rate);
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = v.ltime + 0.1;
            }
            return;
        }
        self.active = match use_type {
            UseType::On => true,
            UseType::Off => false,
            _ => !self.active,
        };
        if self.active {
            self.fire_once(g, eng, id, activator);
            self.next_fire = eng.time() + f64::from(1.0 / self.fire_rate);
        }
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = if self.active { v.ltime + 0.1 } else { 0.0 };
        }
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.active {
            return;
        }
        if let Some(ctrl) = self.controller {
            let Some((ang, btn)) = eng.ent(ctrl).map(|v| (v.v_angle, v.button)) else {
                self.controller = None;
                self.active = false;
                return;
            };
            if let Some(v) = eng.ent_mut(id) {
                v.angles = ang;
            }
            if btn & cs_sim::pm::consts::IN_ATTACK != 0 && eng.time() >= self.next_fire {
                self.fire_once(g, eng, id, Some(ctrl));
                self.next_fire = eng.time() + f64::from(1.0 / self.fire_rate);
            }
        } else if eng.time() >= self.next_fire {
            self.fire_once(g, eng, id, None);
            self.next_fire = eng.time() + f64::from(1.0 / self.fire_rate);
        }
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = v.ltime + 0.1;
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.active = self.start_on;
        self.controller = None;
        self.next_fire = 0.0;
        let ang = self.spawn_angles;
        if let Some(v) = eng.ent_mut(id) {
            v.angles = ang;
            v.avelocity = Vec3::ZERO;
            v.nextthink = if self.active { v.ltime + 0.1 } else { 0.0 };
        }
    }
}

/// Control console brush linked to a `func_tank*` (`func_tankcontrols`).
#[derive(Default)]
pub(crate) struct FuncTankControls {
    target: String,
}

impl GameEntity for FuncTankControls {
    fn classname(&self) -> &'static str {
        "func_tankcontrols"
    }

    fn object_caps(&self) -> i32 {
        FCAP_ACROSS_TRANSITION | FCAP_IMPULSE_USE
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.target = key_str(keys, "target").unwrap_or("").to_string();
        let has_coll = eng.has_world_collision();
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if brush_model_number(&v.model).is_none()
            && has_coll
            && (v.maxs - v.mins).length_squared() <= 0.0
        {
            return false;
        }
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        eng.link_entity(id, false);
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        value: f32,
    ) {
        if let Some(tank) = find_by_targetname(eng, None, &self.target) {
            crate::entity::use_entity(g, eng, tank, activator, Some(id), use_type, value);
        }
    }
}

/// Track-switching vertical/rotating platform (`func_trackchange` & `func_trackautochange`).
pub(crate) struct FuncTrackChange {
    class: &'static str,
    auto_change: bool,
    plat: FuncPlatRot,
    top_track: String,
    bottom_track: String,
    train_name: String,
}

impl FuncTrackChange {
    pub(crate) fn new(class: &'static str, auto_change: bool) -> Self {
        Self {
            class,
            auto_change,
            plat: FuncPlatRot::default(),
            top_track: String::new(),
            bottom_track: String::new(),
            train_name: String::new(),
        }
    }

    fn toggle_tracks(&self, eng: &mut EngineApi<'_>, at_top: bool) {
        if let Some(top) = find_by_targetname(eng, None, &self.top_track)
            && let Some(v) = eng.ent_mut(top)
        {
            if at_top {
                v.spawnflags &= !SF_PATH_DISABLED;
            } else {
                v.spawnflags |= SF_PATH_DISABLED;
            }
        }
        if let Some(bot) = find_by_targetname(eng, None, &self.bottom_track)
            && let Some(v) = eng.ent_mut(bot)
        {
            if at_top {
                v.spawnflags |= SF_PATH_DISABLED;
            } else {
                v.spawnflags &= !SF_PATH_DISABLED;
            }
        }
    }
}

impl GameEntity for FuncTrackChange {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.top_track = key_str(keys, "top").unwrap_or("").to_string();
        self.bottom_track = key_str(keys, "bottom").unwrap_or("").to_string();
        self.train_name = key_str(keys, "train").unwrap_or("").to_string();
        if !self.plat.spawn(eng, id, keys) {
            return false;
        }
        self.toggle_tracks(eng, self.plat.plat.state == PlatState::AtTop);
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.auto_change
            && !self.train_name.is_empty()
            && eng
                .ent(other)
                .is_some_and(|v| v.targetname == self.train_name)
        {
            self.plat
                .use_(g, eng, id, Some(other), Some(other), UseType::Toggle, 0.0);
            return;
        }
        self.plat.touch(g, eng, id, other);
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        caller: Option<EdictId>,
        use_type: UseType,
        value: f32,
    ) {
        self.plat
            .use_(g, eng, id, activator, caller, use_type, value);
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.plat.think(g, eng, id);
        match self.plat.plat.state {
            PlatState::AtTop => self.toggle_tracks(eng, true),
            PlatState::AtBottom => self.toggle_tracks(eng, false),
            _ => {}
        }
    }

    fn restart(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.plat.restart(g, eng, id);
        self.toggle_tracks(eng, self.plat.plat.state == PlatState::AtTop);
    }
}
