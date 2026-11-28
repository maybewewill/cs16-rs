//! Sliding doors, rotating doors, momentary doors, and `func_water`
//! ported from ReGameDLL_CS (`doors.cpp` / `doors.h`).

use cs_engine::collision::CONTENTS_WATER;
use cs_engine::consts::{MOVETYPE_PUSH, SOLID_BBOX, SOLID_BSP, SOLID_NOT};
use cs_engine::{EdictId, EngineApi};
use glam::Vec3;

use crate::GameState;
use crate::entity::{
    DoorBlockSource, FCAP_ACROSS_TRANSITION, FCAP_IMPULSE_USE, GameEntity, UseType, use_entity,
    with_entity,
};
use crate::menus::atoi;
use crate::player::{ATTN_NORM, PITCH_NORM, dmg, player_slot};
use crate::targets::{is_master_triggered, use_targets};
use crate::world::{atof, brush_model_number, set_movedir};

const CHAN_STATIC: u8 = 6;

fn door_move_sound(index: i32) -> Option<&'static str> {
    match index {
        1 => Some("doors/doormove1.wav"),
        2 => Some("doors/doormove2.wav"),
        3 => Some("doors/doormove3.wav"),
        4 => Some("doors/doormove4.wav"),
        5 => Some("doors/doormove5.wav"),
        6 => Some("doors/doormove6.wav"),
        7 => Some("doors/doormove7.wav"),
        8 => Some("doors/doormove8.wav"),
        9 => Some("doors/doormove9.wav"),
        10 => Some("doors/doormove10.wav"),
        _ => None,
    }
}

fn door_stop_sound(index: i32) -> Option<&'static str> {
    match index {
        1 => Some("doors/doorstop1.wav"),
        2 => Some("doors/doorstop2.wav"),
        3 => Some("doors/doorstop3.wav"),
        4 => Some("doors/doorstop4.wav"),
        5 => Some("doors/doorstop5.wav"),
        6 => Some("doors/doorstop6.wav"),
        7 => Some("doors/doorstop7.wav"),
        8 => Some("doors/doorstop8.wav"),
        _ => None,
    }
}

fn resolve_door_sounds(
    eng: &mut EngineApi<'_>,
    keys: &[(String, String)],
) -> (Option<String>, Option<String>) {
    let move_snd = key_str(keys, "movesnd")
        .and_then(|v| door_move_sound(atoi(v)).map(str::to_string))
        .or_else(|| {
            key_str(keys, "noise1")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    let stop_snd = key_str(keys, "stopsnd")
        .and_then(|v| door_stop_sound(atoi(v)).map(str::to_string))
        .or_else(|| {
            key_str(keys, "noise2")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        });
    if let Some(ref s) = move_snd {
        let _ = eng.precache_sound(s);
    }
    if let Some(ref s) = stop_snd {
        let _ = eng.precache_sound(s);
    }
    (move_snd, stop_snd)
}

fn bounds_touch(a_min: Vec3, a_max: Vec3, b_min: Vec3, b_max: Vec3, pad: f32) -> bool {
    a_min.x - pad <= b_max.x
        && a_max.x + pad >= b_min.x
        && a_min.y - pad <= b_max.y
        && a_max.y + pad >= b_min.y
        && a_min.z - pad <= b_max.z
        && a_max.z + pad >= b_min.z
}

const SF_DOOR_START_OPEN: u32 = 1 << 0;
const SF_DOOR_ROTATE_BACKWARDS: u32 = 1 << 1;
const SF_DOOR_PASSABLE: u32 = 1 << 3;
const SF_DOOR_ROTATE_ONEWAY: u32 = 1 << 4;
const SF_DOOR_NO_AUTO_RETURN: u32 = 1 << 5;
const SF_DOOR_ROTATE_X_AXIS: u32 = 1 << 6;
const SF_DOOR_ROTATE_Y_AXIS: u32 = 1 << 7;
const SF_DOOR_USE_ONLY: u32 = 1 << 8;
/// `SF_DOOR_ACTUALLY_WATER` (`BIT(31)`, ReGameDLL `doors.h`): marks a water-contents door.
const SF_DOOR_ACTUALLY_WATER: u32 = 1 << 31;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DoorState {
    #[default]
    AtBottom,
    GoingUp,
    AtTop,
    GoingDown,
}

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn door_solid(eng: &EngineApi<'_>, id: EdictId, passable: bool) -> Option<u8> {
    let v = eng.ent(id)?;
    if brush_model_number(&v.model).is_some() {
        Some(if passable { SOLID_NOT } else { SOLID_BSP })
    } else if !eng.has_world_collision() || (v.maxs - v.mins).length_squared() > 0.0 {
        Some(if passable { SOLID_NOT } else { SOLID_BBOX })
    } else {
        None
    }
}

/// The "Block all door pieces with the same targetname here" loop of `CBaseDoor::Blocked`
/// (`mp.dll` `0x1006d880`): every other `func_door` / `func_door_rotating` sharing this door's
/// `targetname` whose `wait >= 0` is realigned when it moves exactly like this door, then this
/// door's moving sound is stopped (unless the silent bit 31 is set) and the partner is
/// reversed.
fn door_block_partners(
    g: &mut GameState,
    eng: &mut EngineApi<'_>,
    id: EdictId,
    move_sound: Option<&str>,
) {
    let Some(src) = eng.ent(id).map(|v| {
        (
            v.targetname.clone(),
            DoorBlockSource {
                origin: v.origin,
                angles: v.angles,
                velocity: v.velocity,
                avelocity: v.avelocity,
            },
            v.spawnflags,
        )
    }) else {
        return;
    };
    let (targetname, source, spawnflags) = src;
    if targetname.is_empty() {
        return;
    }
    let mut after = None;
    while let Some(partner) = crate::targets::find_by_targetname(eng, after, &targetname) {
        after = Some(partner);
        if partner == id {
            continue;
        }
        let is_door = eng
            .ent(partner)
            .is_some_and(|v| v.classname == "func_door" || v.classname == "func_door_rotating");
        if !is_door {
            continue;
        }
        let mut handled = false;
        with_entity(g, eng, partner, |entity, g, eng| {
            handled = entity.door_block_partner(g, eng, partner, &source);
        });
        if handled
            && spawnflags & SF_DOOR_ACTUALLY_WATER == 0
            && let Some(s) = move_sound
        {
            eng.stop_sound(id, CHAN_STATIC, s);
        }
    }
}

/// Sliding brush door (`func_door`) and non-solid water brush (`func_water`).
pub(crate) struct FuncDoor {
    class: &'static str,
    pos1: Vec3,
    pos2: Vec3,
    closed_absmin: Vec3,
    closed_absmax: Vec3,
    speed: f32,
    wait: f32,
    damage: f32,
    master: String,
    move_sound: Option<String>,
    stop_sound: Option<String>,
    use_only: bool,
    start_open: bool,
    is_water: bool,
    state: DoorState,
    /// `CBaseDoor::m_flBlockedTime`: `Blocked` reverses the door at most every 0.25 s.
    blocked_time: f32,
}

impl FuncDoor {
    pub(crate) fn new(class: &'static str) -> Self {
        Self {
            class,
            pos1: Vec3::ZERO,
            pos2: Vec3::ZERO,
            closed_absmin: Vec3::ZERO,
            closed_absmax: Vec3::ZERO,
            speed: 100.0,
            wait: 3.0,
            damage: 0.0,
            master: String::new(),
            move_sound: None,
            stop_sound: None,
            use_only: false,
            start_open: false,
            is_water: false,
            state: DoorState::AtBottom,
            blocked_time: 0.0,
        }
    }

    fn emit_move_sound(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(ref s) = self.move_sound {
            eng.emit_sound(id, CHAN_STATIC, s, 1.0, ATTN_NORM, PITCH_NORM);
        }
    }

    fn emit_stop_sound(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(ref s) = self.move_sound {
            eng.stop_sound(id, CHAN_STATIC, s);
        }
        if let Some(ref s) = self.stop_sound {
            eng.emit_sound(id, CHAN_STATIC, s, 1.0, ATTN_NORM, PITCH_NORM);
        }
    }

    fn trigger_touching_unnamed_partners(
        &self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        activator: Option<EdictId>,
        use_type: UseType,
    ) {
        if self.is_water {
            return;
        }
        if eng.ent(id).is_none_or(|v| !v.targetname.is_empty()) {
            return;
        }
        let (a_min, a_max) = (self.closed_absmin, self.closed_absmax);
        if (a_max - a_min).length_squared() <= 0.0 {
            return;
        }
        let mut partners = Vec::new();
        let mut cursor = None;
        while let Some(other) = eng.find_by_classname(cursor, "func_door") {
            cursor = Some(other);
            if other == id {
                continue;
            }
            let Some(ov) = eng.ent(other) else {
                continue;
            };
            if !ov.targetname.is_empty() || ov.spawnflags & SF_DOOR_ACTUALLY_WATER != 0 {
                continue;
            }
            if bounds_touch(a_min, a_max, ov.absmin, ov.absmax, 4.0) {
                partners.push(other);
            }
        }
        for partner in partners {
            use_entity(g, eng, partner, activator, Some(id), use_type, 0.0);
        }
    }

    fn go_up(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if matches!(self.state, DoorState::GoingUp | DoorState::AtTop) {
            return;
        }
        self.state = DoorState::GoingUp;
        self.emit_move_sound(eng, id);
        let dest = self.pos2;
        let speed = self.speed;
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        let delta = dest - v.origin;
        let dist = delta.length();
        if dist < 0.05 || speed <= 0.0 {
            v.origin = dest;
            v.velocity = Vec3::ZERO;
            v.nextthink = v.ltime + 0.01;
            return;
        }
        v.velocity = delta / dist * speed;
        v.nextthink = v.ltime + f64::from(dist / speed);
    }

    fn go_down(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if matches!(self.state, DoorState::GoingDown | DoorState::AtBottom) {
            return;
        }
        self.state = DoorState::GoingDown;
        self.emit_move_sound(eng, id);
        let dest = self.pos1;
        let speed = self.speed;
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        let delta = dest - v.origin;
        let dist = delta.length();
        if dist < 0.05 || speed <= 0.0 {
            v.origin = dest;
            v.velocity = Vec3::ZERO;
            v.nextthink = v.ltime + 0.01;
            return;
        }
        v.velocity = delta / dist * speed;
        v.nextthink = v.ltime + f64::from(dist / speed);
    }
}

impl GameEntity for FuncDoor {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn object_caps(&self) -> i32 {
        if self.use_only {
            FCAP_ACROSS_TRANSITION | FCAP_IMPULSE_USE
        } else {
            FCAP_ACROSS_TRANSITION
        }
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let skin = key_str(keys, "skin")
            .map(|s| atoi(s).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16);
        let speed = key_str(keys, "speed").map(atof).unwrap_or(100.0);
        let wait = key_str(keys, "wait").map(atof).unwrap_or(3.0);
        let lip = key_str(keys, "lip").map(atof).unwrap_or(8.0);
        let dmg = key_str(keys, "dmg").map(atof).unwrap_or(0.0);
        let wave_height = key_str(keys, "WaveHeight").map(atof);
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        self.speed = if speed > 0.0 { speed } else { 100.0 };
        self.wait = wait;
        self.damage = dmg;
        let (move_snd, stop_snd) = resolve_door_sounds(eng, keys);
        self.move_sound = move_snd;
        self.stop_sound = stop_snd;

        let passable_flag = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_DOOR_PASSABLE != 0);
        let Some(base_solid) = door_solid(eng, id, passable_flag) else {
            return false;
        };

        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if let Some(s) = skin {
            v.skin = s;
        } else if self.class == "func_water" && v.skin == 0 {
            v.skin = CONTENTS_WATER as i16;
        }
        if let Some(wh) = wave_height {
            v.scale = wh;
        }
        let special = v.skin != 0 || self.class == "func_water";
        self.is_water = special;
        self.use_only = v.spawnflags & SF_DOOR_USE_ONLY != 0;
        // `CBaseDoor::Spawn` runs `SetMovedir(pev)` before anything else so `angles` are cleared.
        set_movedir(v);
        if special {
            v.spawnflags |= SF_DOOR_ACTUALLY_WATER;
        }
        v.solid = if special { SOLID_NOT } else { base_solid };
        v.movetype = MOVETYPE_PUSH;
        v.velocity = Vec3::ZERO;

        let size = v.maxs - v.mins;
        let travel = (v.movedir.abs().dot(size) - lip).max(0.0);
        self.pos1 = v.origin;
        self.pos2 = self.pos1 + v.movedir * travel;
        self.start_open = v.spawnflags & SF_DOOR_START_OPEN != 0;
        if self.start_open {
            v.origin = self.pos2;
            self.pos2 = self.pos1;
            self.pos1 = v.origin;
        }
        self.state = DoorState::AtBottom;
        eng.link_entity(id, false);
        if let Some(v) = eng.ent(id) {
            self.closed_absmin = v.absmin;
            self.closed_absmax = v.absmax;
        }
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.is_water {
            return;
        }
        let Some(v) = eng.ent(id) else {
            return;
        };
        if v.spawnflags & SF_DOOR_USE_ONLY != 0 {
            return;
        }
        let touching_actor = player_slot(g, eng, other).is_some()
            || eng
                .private::<Box<dyn GameEntity>>(other)
                .is_some_and(|e| e.is_hostage());
        if !touching_actor {
            return;
        }
        if !is_master_triggered(g, eng, &self.master, Some(other)) {
            return;
        }
        if matches!(self.state, DoorState::AtBottom) {
            self.go_up(eng, id);
            self.trigger_touching_unnamed_partners(g, eng, id, Some(other), UseType::On);
            use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
        }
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
        if !is_master_triggered(g, eng, &self.master, activator) {
            return;
        }
        let prev = self.state;
        match use_type {
            UseType::On => self.go_up(eng, id),
            UseType::Off => self.go_down(eng, id),
            UseType::Toggle | UseType::Set => match self.state {
                DoorState::AtBottom | DoorState::GoingDown => self.go_up(eng, id),
                DoorState::AtTop | DoorState::GoingUp => self.go_down(eng, id),
            },
        }
        if self.state != prev {
            let partner_use = match self.state {
                DoorState::GoingUp => UseType::On,
                DoorState::GoingDown => UseType::Off,
                _ => use_type,
            };
            self.trigger_touching_unnamed_partners(g, eng, id, activator, partner_use);
        }
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match self.state {
            DoorState::GoingUp => {
                eng.set_origin(id, self.pos2);
                self.state = DoorState::AtTop;
                self.emit_stop_sound(eng, id);
                let auto_return = eng
                    .ent(id)
                    .is_some_and(|v| v.spawnflags & SF_DOOR_NO_AUTO_RETURN == 0)
                    && self.wait >= 0.0;
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.nextthink = if auto_return {
                        v.ltime + f64::from(self.wait)
                    } else {
                        0.0
                    };
                }
                use_targets(g, eng, id, None, UseType::Toggle, 0.0);
            }
            DoorState::AtTop => {
                self.go_down(eng, id);
            }
            DoorState::GoingDown => {
                eng.set_origin(id, self.pos1);
                self.state = DoorState::AtBottom;
                self.emit_stop_sound(eng, id);
                if let Some(v) = eng.ent_mut(id) {
                    v.velocity = Vec3::ZERO;
                    v.nextthink = 0.0;
                }
            }
            DoorState::AtBottom => {}
        }
    }

    fn blocked(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        // `CBaseDoor::Blocked` (`mp.dll` `0x1006d880`).
        if self.damage != 0.0 {
            crate::entity::take_damage_of(
                g,
                eng,
                other,
                Some(id),
                Some(id),
                self.damage,
                dmg::CRUSH,
            );
        }
        let now = eng.time() as f32;
        if now - self.blocked_time < 0.25 {
            return;
        }
        self.blocked_time = now;
        if self.wait >= 0.0 {
            if self.state == DoorState::GoingDown {
                self.go_up(eng, id);
            } else {
                self.go_down(eng, id);
            }
        }
        let move_sound = self.move_sound.clone();
        door_block_partners(g, eng, id, move_sound.as_deref());
    }

    fn door_block_partner(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        src: &DoorBlockSource,
    ) -> bool {
        if self.class != "func_door" || self.wait < 0.0 {
            return false;
        }
        if let Some(v) = eng.ent_mut(id)
            && v.velocity == src.velocity
            && v.avelocity == src.avelocity
        {
            // "set origin to realign normal doors"
            v.origin = src.origin;
            v.velocity = Vec3::ZERO;
        }
        if self.state == DoorState::GoingDown {
            self.go_up(eng, id);
        } else {
            self.go_down(eng, id);
        }
        true
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.state = DoorState::AtBottom;
        if let Some(ref s) = self.move_sound {
            eng.stop_sound(id, CHAN_STATIC, s);
        }
        let reset_pos = self.pos1;
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
        }
        eng.set_origin(id, reset_pos);
    }
}

/// Rotating brush door (`func_door_rotating`, `CRotDoor`).
pub(crate) struct FuncDoorRotating {
    angle1: Vec3,
    angle2: Vec3,
    open_angles: Vec3,
    axis: Vec3,
    distance: f32,
    speed: f32,
    wait: f32,
    damage: f32,
    master: String,
    move_sound: Option<String>,
    stop_sound: Option<String>,
    use_only: bool,
    oneway: bool,
    start_open: bool,
    state: DoorState,
    /// `CBaseDoor::m_flBlockedTime` (see [`FuncDoor`]).
    blocked_time: f32,
}

impl Default for FuncDoorRotating {
    fn default() -> Self {
        Self {
            angle1: Vec3::ZERO,
            angle2: Vec3::ZERO,
            open_angles: Vec3::ZERO,
            axis: Vec3::Y,
            distance: 90.0,
            speed: 100.0,
            wait: 3.0,
            damage: 0.0,
            master: String::new(),
            move_sound: None,
            stop_sound: None,
            use_only: false,
            oneway: false,
            start_open: false,
            state: DoorState::AtBottom,
            blocked_time: 0.0,
        }
    }
}

impl FuncDoorRotating {
    fn emit_move_sound(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(ref s) = self.move_sound {
            eng.emit_sound(id, CHAN_STATIC, s, 1.0, ATTN_NORM, PITCH_NORM);
        }
    }

    fn emit_stop_sound(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(ref s) = self.move_sound {
            eng.stop_sound(id, CHAN_STATIC, s);
        }
        if let Some(ref s) = self.stop_sound {
            eng.emit_sound(id, CHAN_STATIC, s, 1.0, ATTN_NORM, PITCH_NORM);
        }
    }

    /// Computes activator-away open angles via 2D `vec2LOS` cross product when two-way.
    fn pick_open_angles(&mut self, eng: &EngineApi<'_>, id: EdictId, activator: Option<EdictId>) {
        self.open_angles = self.angle2;
        if self.oneway || self.start_open || self.axis != Vec3::Y {
            return;
        }
        let (Some(act), Some(v)) = (activator.and_then(|a| eng.ent(a)), eng.ent(id)) else {
            return;
        };
        let center = (v.absmin + v.absmax) * 0.5;
        let door_xy = Vec3::new(center.x - v.origin.x, center.y - v.origin.y, 0.0);
        let los_xy = Vec3::new(act.origin.x - v.origin.x, act.origin.y - v.origin.y, 0.0);
        if door_xy.length_squared() < 1e-3 || los_xy.length_squared() < 1e-3 {
            return;
        }
        let cross = los_xy.x * door_xy.y - los_xy.y * door_xy.x;
        let sign = if cross >= 0.0 { 1.0 } else { -1.0 };
        self.open_angles = self.angle1 + self.axis * (self.distance.abs() * sign);
    }

    /// `if (m_toggle_state == TS_GOING_DOWN) DoorGoUp(); else DoorGoDown();` of
    /// `CBaseDoor::Blocked`, for the rotating door.
    fn reverse_for_block(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.state == DoorState::GoingDown {
            let dest = self.open_angles;
            self.move_angles(eng, id, dest, DoorState::GoingUp);
        } else {
            self.move_angles(eng, id, self.angle1, DoorState::GoingDown);
        }
    }

    fn move_angles(
        &mut self,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        dest: Vec3,
        target_state: DoorState,
    ) {
        self.state = target_state;
        self.emit_move_sound(eng, id);
        let speed = self.speed;
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        let delta = dest - v.angles;
        let dist = delta.length();
        if dist < 0.05 || speed <= 0.0 {
            v.angles = dest;
            v.avelocity = Vec3::ZERO;
            v.nextthink = v.ltime + 0.01;
            return;
        }
        v.avelocity = delta / dist * speed;
        v.nextthink = v.ltime + f64::from(dist / speed);
    }
}

impl GameEntity for FuncDoorRotating {
    fn classname(&self) -> &'static str {
        "func_door_rotating"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn object_caps(&self) -> i32 {
        if self.use_only {
            FCAP_ACROSS_TRANSITION | FCAP_IMPULSE_USE
        } else {
            FCAP_ACROSS_TRANSITION
        }
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let passable = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_DOOR_PASSABLE != 0);
        let Some(solid) = door_solid(eng, id, passable) else {
            return false;
        };
        let speed = key_str(keys, "speed").map(atof).unwrap_or(100.0);
        let wait = key_str(keys, "wait").map(atof).unwrap_or(3.0);
        let distance = key_str(keys, "distance").map(atof).unwrap_or(90.0);
        self.damage = key_str(keys, "dmg").map(atof).unwrap_or(0.0);
        self.master = key_str(keys, "master").unwrap_or("").to_string();
        self.speed = if speed > 0.0 { speed } else { 100.0 };
        self.wait = wait;
        self.distance = distance;
        let (move_snd, stop_snd) = resolve_door_sounds(eng, keys);
        self.move_sound = move_snd;
        self.stop_sound = stop_snd;

        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        // `CRotDoor` ignores `skin` (`SOLID_BSP` unless `SF_DOOR_PASSABLE`).
        v.solid = solid;
        v.movetype = MOVETYPE_PUSH;
        v.velocity = Vec3::ZERO;
        v.avelocity = Vec3::ZERO;
        self.use_only = v.spawnflags & SF_DOOR_USE_ONLY != 0;
        self.oneway = v.spawnflags & SF_DOOR_ROTATE_ONEWAY != 0;
        self.start_open = v.spawnflags & SF_DOOR_START_OPEN != 0;

        let dir = if v.spawnflags & SF_DOOR_ROTATE_BACKWARDS != 0 {
            -1.0
        } else {
            1.0
        };
        let axis = if v.spawnflags & SF_DOOR_ROTATE_X_AXIS != 0 {
            Vec3::Z // Roll in GoldSrc angle triplet (pitch, yaw, roll)
        } else if v.spawnflags & SF_DOOR_ROTATE_Y_AXIS != 0 {
            Vec3::X // Pitch
        } else {
            Vec3::Y // Yaw
        };
        self.axis = axis;
        self.angle1 = v.angles;
        self.angle2 = self.angle1 + axis * (distance * dir);
        if self.start_open {
            v.angles = self.angle2;
            self.angle2 = self.angle1;
            self.angle1 = v.angles;
        }
        self.open_angles = self.angle2;
        self.state = DoorState::AtBottom;
        eng.link_entity(id, false);
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.use_only {
            return;
        }
        let touching_actor = player_slot(g, eng, other).is_some()
            || eng
                .private::<Box<dyn GameEntity>>(other)
                .is_some_and(|e| e.is_hostage());
        if !touching_actor {
            return;
        }
        if !is_master_triggered(g, eng, &self.master, Some(other)) {
            return;
        }
        if matches!(self.state, DoorState::AtBottom) {
            self.pick_open_angles(eng, id, Some(other));
            let dest = self.open_angles;
            self.move_angles(eng, id, dest, DoorState::GoingUp);
            use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
        }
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
        if !is_master_triggered(g, eng, &self.master, activator) {
            return;
        }
        match use_type {
            UseType::On => {
                if matches!(self.state, DoorState::AtBottom) {
                    self.pick_open_angles(eng, id, activator);
                }
                let dest = self.open_angles;
                self.move_angles(eng, id, dest, DoorState::GoingUp);
            }
            UseType::Off => self.move_angles(eng, id, self.angle1, DoorState::GoingDown),
            UseType::Toggle | UseType::Set => match self.state {
                DoorState::AtBottom | DoorState::GoingDown => {
                    if matches!(self.state, DoorState::AtBottom) {
                        self.pick_open_angles(eng, id, activator);
                    }
                    let dest = self.open_angles;
                    self.move_angles(eng, id, dest, DoorState::GoingUp);
                }
                DoorState::AtTop | DoorState::GoingUp => {
                    self.move_angles(eng, id, self.angle1, DoorState::GoingDown);
                }
            },
        }
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match self.state {
            DoorState::GoingUp => {
                self.state = DoorState::AtTop;
                self.emit_stop_sound(eng, id);
                let auto_return = eng
                    .ent(id)
                    .is_some_and(|v| v.spawnflags & SF_DOOR_NO_AUTO_RETURN == 0)
                    && self.wait >= 0.0;
                let open = self.open_angles;
                if let Some(v) = eng.ent_mut(id) {
                    v.angles = open;
                    v.avelocity = Vec3::ZERO;
                    v.nextthink = if auto_return {
                        v.ltime + f64::from(self.wait)
                    } else {
                        0.0
                    };
                }
                eng.link_entity(id, false);
                use_targets(g, eng, id, None, UseType::Toggle, 0.0);
            }
            DoorState::AtTop => {
                self.move_angles(eng, id, self.angle1, DoorState::GoingDown);
            }
            DoorState::GoingDown => {
                self.state = DoorState::AtBottom;
                self.emit_stop_sound(eng, id);
                if let Some(v) = eng.ent_mut(id) {
                    v.angles = self.angle1;
                    v.avelocity = Vec3::ZERO;
                    v.nextthink = 0.0;
                }
                eng.link_entity(id, false);
            }
            DoorState::AtBottom => {}
        }
    }

    fn blocked(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        // `CBaseDoor::Blocked` (`mp.dll` `0x1006d880`), shared by `CRotDoor`.
        if self.damage != 0.0 {
            crate::entity::take_damage_of(
                g,
                eng,
                other,
                Some(id),
                Some(id),
                self.damage,
                dmg::CRUSH,
            );
        }
        let now = eng.time() as f32;
        if now - self.blocked_time < 0.25 {
            return;
        }
        self.blocked_time = now;
        if self.wait >= 0.0 {
            self.reverse_for_block(eng, id);
        }
        let move_sound = self.move_sound.clone();
        door_block_partners(g, eng, id, move_sound.as_deref());
    }

    fn door_block_partner(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        src: &DoorBlockSource,
    ) -> bool {
        if self.wait < 0.0 {
            return false;
        }
        if let Some(v) = eng.ent_mut(id)
            && v.velocity == src.velocity
            && v.avelocity == src.avelocity
        {
            // "set angles to realign rotating doors"
            v.angles = src.angles;
            v.avelocity = Vec3::ZERO;
        }
        self.reverse_for_block(eng, id);
        true
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.state = DoorState::AtBottom;
        self.open_angles = self.angle2;
        if let Some(ref s) = self.move_sound {
            eng.stop_sound(id, CHAN_STATIC, s);
        }
        if let Some(v) = eng.ent_mut(id) {
            v.angles = self.angle1;
            v.avelocity = Vec3::ZERO;
            v.nextthink = 0.0;
        }
        eng.link_entity(id, false);
    }
}

/// Momentary sliding door (`momentary_door`, `CMomentaryDoor`): moves proportionally to a
/// `UseType::Set` normalized value in `[0, 1]`.
pub(crate) struct MomentaryDoor {
    pos1: Vec3,
    pos2: Vec3,
    dest: Vec3,
    speed: f32,
}

impl Default for MomentaryDoor {
    fn default() -> Self {
        Self {
            pos1: Vec3::ZERO,
            pos2: Vec3::ZERO,
            dest: Vec3::ZERO,
            speed: 100.0,
        }
    }
}

impl GameEntity for MomentaryDoor {
    fn classname(&self) -> &'static str {
        "momentary_door"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = door_solid(eng, id, false) else {
            return false;
        };
        let speed = key_str(keys, "speed").map(atof).unwrap_or(100.0);
        let lip = key_str(keys, "lip").map(atof).unwrap_or(0.0);
        self.speed = if speed > 0.0 { speed } else { 100.0 };

        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        set_movedir(v);
        v.solid = solid;
        v.movetype = MOVETYPE_PUSH;
        let size = v.maxs - v.mins;
        let travel = (v.movedir.abs().dot(size) - lip).max(0.0);
        self.pos1 = v.origin;
        self.pos2 = self.pos1 + v.movedir * travel;
        self.dest = self.pos1;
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
        value: f32,
    ) {
        let frac = value.clamp(0.0, 1.0);
        self.dest = self.pos1.lerp(self.pos2, frac);
        let speed = self.speed;
        let dest = self.dest;
        if let Some(v) = eng.ent_mut(id) {
            let delta = dest - v.origin;
            let dist = delta.length();
            if dist < 0.05 || speed <= 0.0 {
                v.origin = dest;
                v.velocity = Vec3::ZERO;
                v.nextthink = 0.0;
            } else {
                v.velocity = delta / dist * speed;
                v.nextthink = v.ltime + f64::from(dist / speed);
            }
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        eng.set_origin(id, self.dest);
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.dest = self.pos1;
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
        }
        eng.set_origin(id, self.pos1);
    }
}
