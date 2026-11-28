//! Breakables and utility brush entities ported from ReGameDLL_CS
//! (`func_break.cpp`, `bmodels.cpp`, `triggers.cpp`):
//! `func_breakable`, `func_wall_toggle`, `func_friction`, `func_rotating`,
//! `func_pendulum`, `func_grencatch`, `func_weaponcheck`, and `func_guntarget`.

use cs_engine::consts::{
    FL_CLIENT, FL_ONGROUND, FL_WORLDBRUSH, MOVETYPE_NONE, MOVETYPE_PUSH, SOLID_BBOX, SOLID_BSP,
    SOLID_NOT, SOLID_TRIGGER,
};
use cs_engine::{EdictId, EngineApi, MsgDest};
use cs_proto48::tempent;
use glam::Vec3;

use crate::GameState;
use crate::entity::{GameEntity, UseType};

use crate::menus::atoi;
use crate::player::{self, EF_NODRAW, dmg, player_slot};
use crate::targets::{find_by_targetname, use_targets};
use crate::weapons::item_info;
use crate::world::{atof, breakable_precache, brush_model_number};

const SF_BREAK_TRIGGER_ONLY: u32 = 1 << 0;
const SF_BREAK_TOUCH: u32 = 1 << 1;
const SF_BREAK_PRESSURE: u32 = 1 << 2;

const SF_WALL_START_OFF: u32 = 1 << 0;

const SF_ROTATING_START_ON: u32 = 1 << 0;
const SF_ROTATING_BACKWARDS: u32 = 1 << 1;
const SF_ROTATING_Z_AXIS: u32 = 1 << 2;
const SF_ROTATING_X_AXIS: u32 = 1 << 3;
const SF_ROTATING_HURT: u32 = 1 << 4;
const SF_ROTATING_NOTSOLID: u32 = 1 << 6;

const SF_PENDULUM_START_ON: u32 = 1 << 0;
const SF_PENDULUM_PASSABLE: u32 = 1 << 3;
const SF_PENDULUM_AUTO_RETURN: u32 = 1 << 4;
const SF_PENDULUM_Z_AXIS: u32 = 1 << 6;
const SF_PENDULUM_X_AXIS: u32 = 1 << 7;

const SF_GUNTARGET_START_ON: u32 = 1 << 0;

const MAT_GLASS: i32 = 0;
const MAT_WOOD: i32 = 1;
const MAT_METAL: i32 = 2;
const MAT_FLESH: i32 = 3;
const MAT_CINDER_BLOCK: i32 = 4;
const MAT_CEILING_TILE: i32 = 5;
const MAT_COMPUTER: i32 = 6;
const MAT_UNBREAKABLE_GLASS: i32 = 7;
const MAT_ROCKS: i32 = 8;

/// `BREAK_*` flags for `TE_BREAKMODEL` (`common/const.h`).
const BREAK_GLASS: u8 = 0x01;
const BREAK_METAL: u8 = 0x02;
const BREAK_FLESH: u8 = 0x04;
const BREAK_WOOD: u8 = 0x08;
pub(crate) const BREAK_TRANS: u8 = 0x20;
const BREAK_CONCRETE: u8 = 0x40;

pub(crate) fn material_break_flags(material: i32) -> u8 {
    match material {
        MAT_GLASS => BREAK_GLASS,
        MAT_WOOD => BREAK_WOOD,
        MAT_METAL | MAT_COMPUTER => BREAK_METAL,
        MAT_FLESH => BREAK_FLESH,
        MAT_CINDER_BLOCK | MAT_ROCKS => BREAK_CONCRETE,
        _ => 0,
    }
}

pub(crate) fn material_hit_sounds(material: i32) -> &'static [&'static str] {
    match material {
        MAT_GLASS | MAT_COMPUTER | MAT_UNBREAKABLE_GLASS => &[
            "debris/glass1.wav",
            "debris/glass2.wav",
            "debris/glass3.wav",
        ],
        MAT_WOOD => &["debris/wood1.wav", "debris/wood2.wav", "debris/wood3.wav"],
        MAT_METAL => &[
            "debris/metal1.wav",
            "debris/metal2.wav",
            "debris/metal3.wav",
        ],
        MAT_FLESH => &[
            "debris/flesh1.wav",
            "debris/flesh2.wav",
            "debris/flesh3.wav",
            "debris/flesh5.wav",
            "debris/flesh6.wav",
            "debris/flesh7.wav",
        ],
        MAT_CINDER_BLOCK | MAT_ROCKS => &[
            "debris/concrete1.wav",
            "debris/concrete2.wav",
            "debris/concrete3.wav",
        ],
        _ => &[],
    }
}

pub(crate) fn material_bust_sounds(material: i32) -> &'static [&'static str] {
    match material {
        MAT_GLASS => &["debris/bustglass1.wav", "debris/bustglass2.wav"],
        MAT_WOOD => &["debris/bustcrate1.wav", "debris/bustcrate2.wav"],
        MAT_METAL | MAT_COMPUTER => &["debris/bustmetal1.wav", "debris/bustmetal2.wav"],
        MAT_FLESH => &["debris/bustflesh1.wav", "debris/bustflesh2.wav"],
        MAT_CINDER_BLOCK | MAT_ROCKS => &["debris/bustconcrete1.wav", "debris/bustconcrete2.wav"],
        MAT_CEILING_TILE => &["debris/bustceiling.wav"],
        _ => &[],
    }
}

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn brush_solid_or_bbox(eng: &EngineApi<'_>, id: EdictId, not_solid: bool) -> Option<u8> {
    let v = eng.ent(id)?;
    if brush_model_number(&v.model).is_some() {
        Some(if not_solid { SOLID_NOT } else { SOLID_BSP })
    } else if !eng.has_world_collision() || (v.maxs - v.mins).length_squared() > 0.0 {
        Some(if not_solid { SOLID_NOT } else { SOLID_BBOX })
    } else {
        None
    }
}

/// `pSpawnObjects` (`func_break.cpp`): what the `spawnobject` key (1..=31) names. The classes
/// retail mp.dll does not export (the Half-Life weapons) create nothing, as `Create` does when
/// the engine knows no such class.
const SPAWN_OBJECTS: [&str; 31] = [
    "item_battery",
    "item_healthkit",
    "weapon_9mmhandgun",
    "ammo_9mmclip",
    "weapon_9mmAR",
    "ammo_9mmAR",
    "ammo_ARgrenades",
    "weapon_shotgun",
    "ammo_buckshot",
    "weapon_crossbow",
    "ammo_crossbow",
    "weapon_357",
    "ammo_357",
    "weapon_rpg",
    "ammo_rpgclip",
    "ammo_gaussclip",
    "weapon_handgrenade",
    "weapon_tripmine",
    "weapon_satchel",
    "weapon_snark",
    "weapon_hornetgun",
    "weapon_usp",
    "weapon_glock18",
    "weapon_awp",
    "weapon_mp5n",
    "weapon_m249",
    "weapon_m3",
    "weapon_m4a1",
    "weapon_tmp",
    "weapon_g3sg1",
    "weapon_flashbang",
];

const SF_BREAK_CROWBAR: u32 = 1 << 8;

/// `CBaseEntity::Create(classname, origin, angles, owner)`: makes and spawns the entity of a
/// class the game knows; `None` for one it does not (and for one that refuses to spawn).
pub(crate) fn create_object(
    eng: &mut EngineApi<'_>,
    classname: &str,
    origin: Vec3,
    angles: Vec3,
    owner: Option<EdictId>,
) -> Option<EdictId> {
    let mut entity = crate::entity::create_entity(classname)?;
    let id = eng.create_entity(classname)?;
    if let Some(v) = eng.ent_mut(id) {
        v.origin = origin;
        v.angles = angles;
        v.owner = owner;
    }
    if entity.spawn(eng, id, &[]) {
        crate::entity::attach(eng, id, entity);
        Some(id)
    } else {
        eng.remove_entity(id);
        None
    }
}

/// Breakable map brush (`func_breakable`, `CBreakable`). Hidden on break and restored on
/// round restart so subsequent rounds rebuild broken glass/vents/crates cleanly.
pub(crate) struct FuncBreakable {
    material: i32,
    spawn_health: f32,
    spawn_solid: u8,
    spawn_takedamage: bool,
    gib_model: String,
    /// `pev->impulse` (`explodemagnitude`).
    explode_magnitude: f32,
    /// `m_Explosion == expDirected`.
    explosion_directed: bool,
    /// `m_iszSpawnObject`: the class made when it breaks.
    spawn_object: Option<&'static str>,
    /// `m_angle`: the yaw the map gave (the entity's own yaw is zeroed).
    angle_yaw: f32,
    /// `m_flDelay`.
    delay: f32,
    /// `g_vecAttackDir` as of the last hit.
    attack_dir: Vec3,
    /// `BreakTouch` is the entity's touch (`SetTouch(NULL)` clears it).
    touch_armed: bool,
    /// A pressure plate was stepped on: `Die` runs at the next think.
    die_pending: bool,
    broken: bool,
}

impl Default for FuncBreakable {
    fn default() -> Self {
        Self {
            material: MAT_GLASS,
            spawn_health: 1.0,
            spawn_solid: SOLID_BSP,
            spawn_takedamage: true,
            gib_model: String::new(),
            explode_magnitude: 0.0,
            explosion_directed: false,
            spawn_object: None,
            angle_yaw: 0.0,
            delay: 0.0,
            attack_dir: Vec3::ZERO,
            touch_armed: true,
            die_pending: false,
            broken: false,
        }
    }
}

impl FuncBreakable {
    /// `IsBreakable`.
    fn is_breakable(&self) -> bool {
        self.material != MAT_UNBREAKABLE_GLASS
    }

    /// `pev->takedamage = DAMAGE_NO; pev->deadflag = DEAD_DEAD; pev->effects = EF_NODRAW;`
    /// followed by `Die`, as `Use`, `BreakTouch` (grenades) and `TakeDamage` all do.
    fn kill(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, dir: Vec3) {
        if self.broken {
            return;
        }
        self.broken = true;
        self.attack_dir = dir;
        if let Some(v) = eng.ent_mut(id) {
            v.deadflag = 2;
            v.effects = EF_NODRAW;
        }
        self.die(g, eng, id);
    }

    /// `UTIL_MakeVectors(pev->angles)` with the yaw restored to `m_angle`; the forward vector
    /// becomes `g_vecAttackDir`.
    fn forward_dir(&self, eng: &EngineApi<'_>, id: EdictId) -> Vec3 {
        let pitch = eng.ent(id).map_or(0.0, |v| v.angles.x);
        let roll = eng.ent(id).map_or(0.0, |v| v.angles.z);
        cs_sim::pm::math::angle_vectors(Vec3::new(pitch, self.angle_yaw, roll)).0
    }

    /// `CBreakable::DamageSound`.
    fn damage_sound(&self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let pitch = if g.random_range(0, 2) != 0 {
            100
        } else {
            (g.random_range(0, 34) + 95) as u8
        };
        let vol = crate::bullets::random_float(g, 0.75, 1.0);
        let mat = self.material;
        // A computer is metal half the time (the generator is drawn only for it).
        let metal = mat == MAT_METAL || (mat == MAT_COMPUTER && g.random_range(0, 1) != 0);
        let sounds: &[&str] = if metal {
            &["debris/metal1.wav", "debris/metal3.wav"]
        } else {
            material_hit_sounds(mat)
        };
        if sounds.is_empty() {
            return;
        }
        let pick = g.random_range(0, (sounds.len() - 1) as i32) as usize;
        eng.emit_sound(
            id,
            player::CHAN_VOICE,
            sounds[pick],
            vol,
            player::ATTN_NORM,
            pitch,
        );
    }

    /// `CBreakable::Die`.
    fn die(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let r = g.random_range(0, 29);
        let pitch = if (3..=7).contains(&r) {
            100
        } else {
            (r + 95) as u8
        };
        let health = eng.ent(id).map_or(0.0, |v| v.health);
        let vol = (crate::bullets::random_float(g, 0.85, 1.0) + health.abs() / 100.0).min(1.0);
        let busts = material_bust_sounds(self.material);
        if !busts.is_empty() {
            let pick = if busts.len() > 1 {
                g.random_range(0, 1) as usize
            } else {
                0
            };
            eng.emit_sound(
                id,
                player::CHAN_VOICE,
                busts[pick],
                vol,
                player::ATTN_NORM,
                pitch,
            );
        }
        let break_flags = material_break_flags(self.material);
        let velocity = if self.explosion_directed {
            self.attack_dir * 200.0
        } else {
            Vec3::ZERO
        };
        let Some((center, size, absmin, absmax, angles, spot)) = eng.ent(id).map(|v| {
            (
                (v.absmin + v.absmax) * 0.5,
                v.size,
                v.absmin,
                v.absmax,
                v.angles,
                // `vecSpot = pev->origin + (pev->mins + pev->maxs) * 0.5`.
                v.origin + (v.mins + v.maxs) * 0.5,
            )
        }) else {
            return;
        };
        let gib_idx = eng.model_index(&self.gib_model).unwrap_or(0);
        let te = tempent::break_model(spot, size, velocity, 10, gib_idx, 0, 25, break_flags);
        eng.send_temp_entity(MsgDest::Pvs(spot), &te);

        // Whatever stood on it falls (`UTIL_EntitiesInBox(..., FL_ONGROUND)`).
        let mut top = absmax;
        top.z += 8.0;
        for other in eng.entities_in_box(absmin, top) {
            if other == id {
                continue;
            }
            if let Some(v) = eng.ent_mut(other)
                && v.flags & FL_ONGROUND != 0
            {
                v.flags &= !FL_ONGROUND;
                v.groundentity = None;
            }
        }

        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
        }
        eng.link_entity(id, false);

        use_targets(g, eng, id, None, UseType::Toggle, 0.0);

        if let Some(class) = self.spawn_object {
            // `VecBModelOrigin(pev)`: the middle of the brush's box.
            create_object(eng, class, center, angles, Some(id));
        }
        if self.explode_magnitude > 0.0 {
            crate::env::explosion_create(eng, center, angles, id, self.explode_magnitude);
        }
    }
}

impl GameEntity for FuncBreakable {
    fn classname(&self) -> &'static str {
        "func_breakable"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn takes_damage(&self) -> bool {
        !self.broken && self.spawn_takedamage
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let (material, gib_model) = breakable_precache(eng, keys);
        self.material = material;
        self.gib_model = gib_model.unwrap_or_default();
        // `KeyValue`: `explodemagnitude` is `atoi`, `explosion` is `directed` or anything else
        // (random), `spawnobject` indexes `pSpawnObjects` (1..=31).
        self.explode_magnitude = key_str(keys, "explodemagnitude")
            .map(|v| atoi(v) as f32)
            .unwrap_or(0.0);
        self.explosion_directed =
            key_str(keys, "explosion").is_some_and(|v| v.eq_ignore_ascii_case("directed"));
        self.spawn_object = key_str(keys, "spawnobject")
            .map(atoi)
            .filter(|n| (1..=31).contains(n))
            .map(|n| SPAWN_OBJECTS[(n - 1) as usize]);
        self.delay = key_str(keys, "delay").map(atof).unwrap_or(0.0);
        if let Some(class) = self.spawn_object {
            // `UTIL_PrecacheOther`: make it once so its models and sounds are loaded.
            if let Some(tmp) = create_object(eng, class, Vec3::ZERO, Vec3::ZERO, None) {
                eng.remove_entity(tmp);
            }
        }

        let Some(solid) = brush_solid_or_bbox(eng, id, false) else {
            return false;
        };
        self.spawn_solid = solid;

        let parsed_health = key_str(keys, "health").map(atof);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        let trigger_only = v.spawnflags & SF_BREAK_TRIGGER_ONLY != 0;
        self.spawn_takedamage = !trigger_only && material != MAT_UNBREAKABLE_GLASS;

        if let Some(h) = parsed_health {
            v.health = h;
        }
        if v.health <= 0.0 && self.spawn_takedamage {
            v.health = 1.0;
        }
        self.spawn_health = v.health;
        v.solid = solid;
        v.movetype = MOVETYPE_PUSH;
        v.velocity = Vec3::ZERO;
        v.effects &= !EF_NODRAW;
        // `m_angle = pev->angles.y; pev->angles.y = 0`.
        self.angle_yaw = v.angles.y;
        v.angles.y = 0.0;
        // Unbreakable see-through glass is a world brush so it blocks every traceline.
        if material == MAT_UNBREAKABLE_GLASS && v.rendermode != 0 {
            v.flags |= FL_WORLDBRUSH;
        }
        self.touch_armed = !trigger_only;
        self.die_pending = false;
        self.broken = false;
        eng.link_entity(id, false);
        true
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
        if !self.is_breakable() {
            return;
        }
        let dir = self.forward_dir(eng, id);
        self.kill(g, eng, id, dir);
    }

    /// `CBreakable::BreakTouch`.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.broken || !self.touch_armed {
            return;
        }
        let is_player = player_slot(g, eng, other).is_some();
        if !(is_player && self.is_breakable()) {
            // A see-through breakable is shattered by a grenade that touches it.
            let grenade = eng.ent(other).is_some_and(|o| o.classname == "grenade");
            let translucent = eng.ent(id).is_some_and(|v| v.rendermode != 0);
            if !(translucent && grenade) {
                return;
            }
            let dir = self.forward_dir(eng, id);
            self.kill(g, eng, id, dir);
        }
        let Some((flags, self_max_z, health)) =
            eng.ent(id).map(|v| (v.spawnflags, v.absmax.z, v.health))
        else {
            return;
        };
        let Some((speed, other_min_z)) = eng.ent(other).map(|o| (o.velocity.length(), o.absmin.z))
        else {
            return;
        };
        if flags & SF_BREAK_TOUCH != 0 {
            // Can be broken when run into.
            let damage = speed * 0.01;
            if damage >= health {
                self.touch_armed = false;
                self.take_damage(g, eng, id, Some(other), Some(other), damage, dmg::CRUSH);
                // A little damage to whoever broke glass or a computer.
                crate::entity::take_damage_of(
                    g,
                    eng,
                    other,
                    Some(id),
                    Some(id),
                    damage * 0.25,
                    dmg::SLASH,
                );
            }
        }
        if flags & SF_BREAK_PRESSURE != 0 && other_min_z >= self_max_z - 2.0 {
            // Can be broken when stood upon: it creaks, then goes at the next think.
            self.damage_sound(g, eng, id);
            self.touch_armed = false;
            self.die_pending = true;
            if self.delay == 0.0 {
                self.delay = 0.1;
            }
            let delay = f64::from(self.delay);
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = v.ltime + delay;
            }
        }
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.die_pending {
            self.die_pending = false;
            let dir = self.attack_dir;
            self.kill(g, eng, id, dir);
        }
    }

    /// `CBreakable::TakeDamage`.
    fn take_damage(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        inflictor: Option<EdictId>,
        attacker: Option<EdictId>,
        damage: f32,
        bits: u32,
    ) -> bool {
        if !self.takes_damage() {
            return false;
        }
        // `vecTemp`: from the middle of the brush to the inflictor.
        let center = eng.ent(id).map_or(Vec3::ZERO, |v| v.absmin + v.size * 0.5);
        let source = inflictor.or(attacker);
        let source_origin = source.and_then(|s| eng.ent(s)).map_or(center, |v| v.origin);
        let vec_temp = source_origin - center;
        let mut damage = damage;
        // A crowbar-breakable goes to a club blow from a player at once.
        if attacker == inflictor
            && attacker
                .and_then(|a| eng.ent(a))
                .is_some_and(|a| a.flags & FL_CLIENT != 0)
            && eng
                .ent(id)
                .is_some_and(|v| v.spawnflags & SF_BREAK_CROWBAR != 0)
            && bits & dmg::CLUB != 0
        {
            damage = eng.ent(id).map_or(damage, |v| v.health);
        }
        if !self.is_breakable() {
            return false;
        }
        if bits & dmg::CLUB != 0 {
            damage *= 2.0;
        }
        if bits & dmg::POISON != 0 {
            damage *= 0.1;
        }
        let len = vec_temp.length();
        let dir = if len == 0.0 {
            Vec3::Z
        } else {
            vec_temp * (1.0 / len)
        };
        self.attack_dir = dir;
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.health -= damage;
        if v.health <= 0.0 {
            self.kill(g, eng, id, dir);
            return false;
        }
        self.damage_sound(g, eng, id);
        true
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.broken = false;
        self.die_pending = false;
        let (health, solid) = (self.spawn_health, self.spawn_solid);
        if let Some(v) = eng.ent_mut(id) {
            v.health = health;
            v.solid = solid;
            v.deadflag = 0;
            v.effects &= !EF_NODRAW;
            v.angles.y = 0.0;
            v.nextthink = 0.0;
        }
        let trigger_only = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_BREAK_TRIGGER_ONLY != 0);
        self.touch_armed = !trigger_only;
        eng.link_entity(id, false);
    }
}

/// Toggleable solid wall (`func_wall_toggle`, `CFuncWallToggle`).
pub(crate) struct FuncWallToggle {
    start_off: bool,
    on: bool,
    base_solid: u8,
}

impl Default for FuncWallToggle {
    fn default() -> Self {
        Self {
            start_off: false,
            on: true,
            base_solid: SOLID_BSP,
        }
    }
}

impl FuncWallToggle {
    fn apply_state(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        let on = self.on;
        let base_solid = self.base_solid;
        if let Some(v) = eng.ent_mut(id) {
            if on {
                v.solid = base_solid;
                v.effects &= !EF_NODRAW;
            } else {
                v.solid = SOLID_NOT;
                v.effects |= EF_NODRAW;
            }
        }
        eng.link_entity(id, false);
    }
}

impl GameEntity for FuncWallToggle {
    fn classname(&self) -> &'static str {
        "func_wall_toggle"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        let Some(solid) = brush_solid_or_bbox(eng, id, false) else {
            return false;
        };
        self.base_solid = solid;
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.movetype = MOVETYPE_PUSH;
        v.angles = Vec3::ZERO;
        v.flags |= FL_WORLDBRUSH;
        self.start_off = v.spawnflags & SF_WALL_START_OFF != 0;
        self.on = !self.start_off;
        self.apply_state(eng, id);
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
        self.on = match use_type {
            UseType::On => true,
            UseType::Off => false,
            UseType::Toggle | UseType::Set => !self.on,
        };
        self.apply_state(eng, id);
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.on = !self.start_off;
        self.apply_state(eng, id);
    }
}

/// Low/high friction floor trigger brush (`func_friction`, `CFrictionModifier`).
pub(crate) struct FuncFriction {
    friction_fraction: f32,
}

impl Default for FuncFriction {
    fn default() -> Self {
        Self {
            friction_fraction: 0.15,
        }
    }
}

impl GameEntity for FuncFriction {
    fn classname(&self) -> &'static str {
        "func_friction"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let modifier = key_str(keys, "modifier").map(atof).unwrap_or(15.0);
        self.friction_fraction = (modifier / 100.0).clamp(0.0, 2.0);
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
        v.solid = SOLID_TRIGGER;
        v.movetype = MOVETYPE_NONE;
        v.effects |= EF_NODRAW;
        v.friction = self.friction_fraction;
        eng.link_entity(id, false);
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, _id: EdictId, other: EdictId) {
        if player_slot(g, eng, other).is_some()
            && let Some(v) = eng.ent_mut(other)
        {
            v.friction = self.friction_fraction;
        }
    }
}

/// Continuously rotating brush (`func_rotating`, `CFuncRotating`).
pub(crate) struct FuncRotating {
    speed: f32,
    current_speed: f32,
    fan_friction: f32,
    damage: f32,
    axis: Vec3,
    start_on: bool,
    active: bool,
    hurt_on_touch: bool,
    spawn_angles: Vec3,
    rotor_sound: Option<String>,
    volume: f32,
    next_touch_hurt: f64,
}

impl Default for FuncRotating {
    fn default() -> Self {
        Self {
            speed: 100.0,
            current_speed: 0.0,
            fan_friction: 0.0,
            damage: 0.0,
            axis: Vec3::Y,
            start_on: false,
            active: false,
            hurt_on_touch: false,
            spawn_angles: Vec3::ZERO,
            rotor_sound: None,
            volume: 1.0,
            next_touch_hurt: 0.0,
        }
    }
}

impl FuncRotating {
    fn emit_rotor_sound(&self, eng: &mut EngineApi<'_>, id: EdictId, stop: bool) {
        let Some(sample) = self.rotor_sound.as_deref() else {
            return;
        };
        let Some(origin) = eng.ent(id).map(|v| v.origin) else {
            return;
        };
        if stop {
            eng.emit_ambient_sound(
                id,
                origin,
                sample,
                0.0,
                0.0,
                cs_proto48::messages::SND_FL_STOP as i32,
                i32::from(player::PITCH_NORM),
            );
            return;
        }
        let frac = if self.speed.abs() > 0.01 {
            (self.current_speed.abs() / self.speed.abs()).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let pitch = (50.0 + frac * 50.0).clamp(50.0, 100.0) as u8;
        eng.emit_sound(id, 6, sample, self.volume, player::ATTN_NORM, pitch);
    }
}

impl GameEntity for FuncRotating {
    fn classname(&self) -> &'static str {
        "func_rotating"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let not_solid = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_ROTATING_NOTSOLID != 0);
        let Some(solid) = brush_solid_or_bbox(eng, id, not_solid) else {
            return false;
        };
        self.speed = key_str(keys, "speed").map(atof).unwrap_or(100.0);
        self.damage = key_str(keys, "dmg").map(atof).unwrap_or(0.0);
        self.fan_friction =
            (key_str(keys, "fanfriction").map(atof).unwrap_or(0.0) / 100.0).clamp(0.0, 1.0);
        // `CFuncRotating::KeyValue` compares `Volume` case-sensitively.
        self.volume = (keys
            .iter()
            .rev()
            .find(|(k, _)| k == "Volume")
            .map_or(10.0, |(_, v)| atof(v))
            / 10.0)
            .clamp(0.0, 1.0);
        self.rotor_sound = key_str(keys, "message")
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| match atoi(key_str(keys, "sounds").unwrap_or("0")) {
                1 => Some("fans/fan1.wav".to_string()),
                2 => Some("fans/fan2.wav".to_string()),
                3 => Some("fans/fan3.wav".to_string()),
                4 => Some("fans/fan4.wav".to_string()),
                5 => Some("fans/fan5.wav".to_string()),
                _ => None,
            });
        if let Some(sample) = &self.rotor_sound {
            let _ = eng.precache_sound(sample);
        }
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        let sign = if v.spawnflags & SF_ROTATING_BACKWARDS != 0 {
            -1.0
        } else {
            1.0
        };
        self.axis = if v.spawnflags & SF_ROTATING_X_AXIS != 0 {
            Vec3::Z
        } else if v.spawnflags & SF_ROTATING_Z_AXIS != 0 {
            Vec3::X
        } else {
            Vec3::Y
        } * sign;
        // `spawnorigin` (after the last `origin` key) moves the brush when it is not `0 0 0`.
        let last_origin = keys.iter().rposition(|(k, _)| k == "origin");
        if let Some((at, (_, value))) = keys
            .iter()
            .enumerate()
            .rev()
            .find(|(_, (k, _))| k == "spawnorigin")
            && last_origin.is_none_or(|o| at > o)
        {
            let mut it = value.split_whitespace().map(atof);
            let o = Vec3::new(
                it.next().unwrap_or(0.0),
                it.next().unwrap_or(0.0),
                it.next().unwrap_or(0.0),
            );
            if o != Vec3::ZERO {
                v.origin = o;
            }
        }
        self.spawn_angles = v.angles;
        self.start_on = v.spawnflags & SF_ROTATING_START_ON != 0;
        self.hurt_on_touch = v.spawnflags & SF_ROTATING_HURT != 0;
        self.active = self.start_on;
        self.next_touch_hurt = 0.0;
        v.solid = solid;
        v.movetype = MOVETYPE_PUSH;
        if self.active {
            if self.fan_friction > 0.0 {
                self.current_speed = self.speed * 0.1;
                v.avelocity = self.axis * self.current_speed;
                v.nextthink = v.ltime + 0.1;
            } else {
                self.current_speed = self.speed;
                v.avelocity = self.axis * self.speed;
            }
        } else {
            self.current_speed = 0.0;
            v.avelocity = Vec3::ZERO;
        }
        eng.link_entity(id, false);
        if self.active {
            self.emit_rotor_sound(eng, id, false);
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
            UseType::Toggle | UseType::Set => !self.active,
        };
        if self.fan_friction > 0.0 {
            if self.active && self.current_speed == 0.0 {
                self.current_speed = self.speed * 0.1;
                self.emit_rotor_sound(eng, id, false);
            }
            let avel = self.axis * self.current_speed;
            if let Some(v) = eng.ent_mut(id) {
                v.avelocity = avel;
                v.nextthink = v.ltime + 0.1;
            }
        } else {
            self.current_speed = if self.active { self.speed } else { 0.0 };
            let avel = self.axis * self.current_speed;
            if let Some(v) = eng.ent_mut(id) {
                v.avelocity = avel;
                v.nextthink = 0.0;
            }
            self.emit_rotor_sound(eng, id, !self.active);
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let target = if self.active { self.speed } else { 0.0 };
        let step = (self.speed.abs() * (1.0 - self.fan_friction).max(0.05) * 0.2).max(5.0);
        if self.current_speed < target {
            self.current_speed = (self.current_speed + step).min(target);
        } else if self.current_speed > target {
            self.current_speed = (self.current_speed - step).max(target);
        }
        let avel = self.axis * self.current_speed;
        let done = (self.current_speed - target).abs() < 0.5;
        if done {
            self.current_speed = target;
        }
        if let Some(v) = eng.ent_mut(id) {
            v.avelocity = avel;
            v.nextthink = if done { 0.0 } else { v.ltime + 0.1 };
        }
        if done && !self.active {
            self.emit_rotor_sound(eng, id, true);
        } else if self.current_speed.abs() > 0.0 {
            self.emit_rotor_sound(eng, id, false);
        }
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if !self.hurt_on_touch || self.current_speed.abs() < 1.0 {
            return;
        }
        let now = eng.time();
        if now < self.next_touch_hurt {
            return;
        }
        if let Some(slot) = player_slot(g, eng, other) {
            let scale = (self.current_speed.abs() / self.speed.abs().max(1.0)).clamp(0.1, 1.0);
            let dmg_amt = self.damage.max(2.0) * scale;
            player::take_damage(g, eng, slot as u8, Some(id), Some(id), dmg_amt, dmg::CRUSH);
            self.next_touch_hurt = now + 0.25;
        }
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
        self.active = self.start_on;
        self.next_touch_hurt = 0.0;
        self.current_speed = if self.active { self.speed } else { 0.0 };
        let avel = self.axis * self.current_speed;
        let angles = self.spawn_angles;
        if let Some(v) = eng.ent_mut(id) {
            v.angles = angles;
            v.avelocity = avel;
            v.nextthink = 0.0;
        }
        self.emit_rotor_sound(eng, id, !self.active);
    }
}

/// Which `m_pfnThink` a pendulum has (`SUB_CallUseToggle`, `Swing`, `Stop`, or none).
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendulumThink {
    None,
    UseToggle,
    Swing,
    Stop,
}

/// Swinging pendulum brush (`func_pendulum`, `CPendulum`, mp.dll `Spawn` 0x1005a1d0,
/// `PendulumUse` 0x10059690, `Swing` 0x1005a6e0, `Stop` 0x1005a690, `Touch` 0x1005a8b0,
/// `Blocked` 0x100591a0).
///
/// The brush swings under a constant acceleration `speed^2 / (2 |distance|)` towards the
/// centre `start + distance / 2` (on the axis picked by the spawn flags) and its angular speed
/// is capped at `speed`. `CPendulum::RopeTouch` (`SF_PENDULUM_SWING`) is set with `SetTouch`, but
/// the class also overrides the virtual `Touch` (the damage touch), so the function pointer is
/// never reached: nothing here implements it.
pub(crate) struct FuncPendulum {
    /// `m_accel`.
    accel: f32,
    /// `m_distance`.
    distance: f32,
    /// `m_time`: when the swing last stepped (or was blocked).
    time: f64,
    /// `m_damp`.
    damp: f32,
    /// `m_maxSpeed`.
    max_speed: f32,
    /// `m_dampSpeed`.
    damp_speed: f32,
    /// `m_center`.
    center: Vec3,
    /// `m_start`.
    start: Vec3,
    think: PendulumThink,
    /// `SetUse(PendulumUse)` happened (a pendulum with no `distance` has no use function).
    armed: bool,
}

impl Default for FuncPendulum {
    fn default() -> Self {
        Self {
            accel: 0.0,
            distance: 0.0,
            time: 0.0,
            damp: 0.0,
            max_speed: 0.0,
            damp_speed: 0.0,
            center: Vec3::ZERO,
            start: Vec3::ZERO,
            think: PendulumThink::None,
            armed: false,
        }
    }
}

/// `CBaseToggle::AxisDir`: the swing axis picked by the spawn flags (`SF_DOOR_ROTATE_Z` 64,
/// `SF_DOOR_ROTATE_X` 128, otherwise Y).
fn pendulum_axis_dir(spawnflags: u32) -> Vec3 {
    if spawnflags & SF_PENDULUM_Z_AXIS != 0 {
        Vec3::Z
    } else if spawnflags & SF_PENDULUM_X_AXIS != 0 {
        Vec3::X
    } else {
        Vec3::Y
    }
}

/// `CBaseToggle::AxisDelta`: `a - b` on the axis of the spawn flags.
fn pendulum_axis_delta(spawnflags: u32, a: Vec3, b: Vec3) -> f32 {
    if spawnflags & SF_PENDULUM_Z_AXIS != 0 {
        a.z - b.z
    } else if spawnflags & SF_PENDULUM_X_AXIS != 0 {
        a.x - b.x
    } else {
        a.y - b.y
    }
}

impl FuncPendulum {
    /// `CPendulum::PendulumUse`: the use type is ignored, the use toggles the swing.
    fn pendulum_use(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        if v.speed == 0.0 {
            // Start: swing from the current angles.
            v.nextthink = v.ltime + 0.1;
            self.time = now;
            self.think = PendulumThink::Swing;
            self.damp_speed = self.max_speed;
        } else if v.spawnflags & SF_PENDULUM_AUTO_RETURN != 0 {
            // Return to the start angles at full speed, then `Stop`.
            let delta = pendulum_axis_delta(v.spawnflags, v.angles, self.start);
            v.avelocity = v.movedir * self.max_speed;
            v.nextthink = v.ltime + f64::from(delta / self.max_speed);
            self.think = PendulumThink::Stop;
        } else {
            v.speed = 0.0;
            self.think = PendulumThink::None;
            v.avelocity = Vec3::ZERO;
        }
    }

    /// `CPendulum::Stop`.
    fn stop(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let start = self.start;
        if let Some(v) = eng.ent_mut(id) {
            v.angles = start;
            v.speed = 0.0;
            v.avelocity = Vec3::ZERO;
        }
        self.think = PendulumThink::None;
    }

    /// `CPendulum::Swing`.
    fn swing(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        let dt = (now - self.time) as f32;
        self.time = now;
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        let delta = pendulum_axis_delta(v.spawnflags, v.angles, self.center);
        if delta > 0.0 && self.accel > 0.0 {
            v.speed -= self.accel * dt;
        } else {
            v.speed += dt * self.accel;
        }
        if v.speed > self.max_speed {
            v.speed = self.max_speed;
        } else if -self.max_speed > v.speed {
            v.speed = -self.max_speed;
        }
        v.avelocity = v.movedir * v.speed;
        v.nextthink = v.ltime + 0.1;
        if self.damp != 0.0 {
            self.damp_speed -= self.damp * self.damp_speed * dt;
            if self.damp_speed < 30.0 {
                v.angles = self.center;
                v.speed = 0.0;
                v.avelocity = Vec3::ZERO;
                self.think = PendulumThink::None;
            } else if v.speed > self.damp_speed {
                v.speed = self.damp_speed;
            } else if -self.damp_speed > v.speed {
                v.speed = -self.damp_speed;
            }
        }
    }
}

impl GameEntity for FuncPendulum {
    fn classname(&self) -> &'static str {
        "func_pendulum"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let passable = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_PENDULUM_PASSABLE != 0);
        let Some(solid) = brush_solid_or_bbox(eng, id, passable) else {
            return false;
        };
        // `CPendulum::KeyValue`.
        self.distance = key_str(keys, "distance").map_or(0.0, atof);
        self.damp = key_str(keys, "damp").map_or(0.0, |d| atof(d) * 0.001);
        let now = eng.time();
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.movedir = pendulum_axis_dir(v.spawnflags);
        v.solid = solid;
        v.movetype = MOVETYPE_PUSH;
        self.think = PendulumThink::None;
        self.armed = false;
        if self.distance != 0.0 {
            if v.speed == 0.0 {
                v.speed = 100.0;
            }
            self.accel = (v.speed * v.speed) / (2.0 * self.distance.abs());
            self.max_speed = v.speed;
            self.start = v.angles;
            self.center = v.angles + v.movedir * (self.distance * 0.5);
            if v.spawnflags & SF_PENDULUM_START_ON != 0 {
                self.think = PendulumThink::UseToggle;
                v.nextthink = now + 0.1;
            }
            v.speed = 0.0;
            self.armed = true;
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
        _use_type: UseType,
        _value: f32,
    ) {
        if self.armed {
            self.pendulum_use(eng, id);
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match self.think {
            PendulumThink::None => {}
            PendulumThink::UseToggle => self.pendulum_use(eng, id),
            PendulumThink::Swing => self.swing(eng, id),
            PendulumThink::Stop => self.stop(eng, id),
        }
    }

    /// `CPendulum::Touch`: hurts and flings whatever the swinging brush runs into, by
    /// `dmg * speed * 0.01`.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        let Some((dmg_value, speed, center)) = eng
            .ent(id)
            .map(|v| (v.dmg, v.speed, v.absmin + v.size * 0.5))
        else {
            return;
        };
        if dmg_value <= 0.0 {
            return;
        }
        let takes_damage =
            player_slot(g, eng, other).is_some() || crate::entity::entity_takes_damage(eng, other);
        if !takes_damage {
            return;
        }
        let damage = (dmg_value * speed * 0.01).abs();
        crate::entity::take_damage_of(g, eng, other, Some(id), Some(id), damage, dmg::CRUSH);
        if let Some(o) = eng.ent_mut(other) {
            let away = o.origin - center;
            let len = away.length();
            o.velocity = if len == 0.0 {
                Vec3::new(0.0, 0.0, damage)
            } else {
                away / len * damage
            };
        }
    }

    /// `CPendulum::Blocked`.
    fn blocked(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        _id: EdictId,
        _other: EdictId,
    ) {
        self.time = eng.time();
    }
}

/// Grenade-catching trigger zone (`func_grencatch`, `CFuncGrenCatch`).
#[derive(Default)]
pub(crate) struct FuncGrenCatch {
    grenade_type: String,
    trigger_on_grenade: String,
    caught: bool,
}

impl GameEntity for FuncGrenCatch {
    fn classname(&self) -> &'static str {
        "func_grencatch"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.grenade_type = key_str(keys, "grenadetype")
            .unwrap_or("smoke")
            .to_ascii_lowercase();
        self.trigger_on_grenade = key_str(keys, "triggerongrenade").unwrap_or("").to_string();
        self.caught = false;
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
        v.solid = SOLID_TRIGGER;
        v.movetype = MOVETYPE_NONE;
        v.effects |= EF_NODRAW;
        eng.link_entity(id, false);
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if self.caught {
            return;
        }
        let Some((class, model)) = eng
            .ent(other)
            .map(|v| (v.classname.clone(), v.model.to_ascii_lowercase()))
        else {
            return;
        };
        if class != "grenade" {
            return;
        }
        let matches_type = match self.grenade_type.as_str() {
            "smoke" | "smokegrenade" => model.contains("smokegrenade"),
            "flash" | "flashbang" => model.contains("flashbang"),
            "he" | "hegrenade" => model.contains("hegrenade"),
            _ => true,
        };
        if !matches_type {
            return;
        }
        self.caught = true;
        if !self.trigger_on_grenade.is_empty() {
            let target = self.trigger_on_grenade.clone();
            crate::targets::fire_targets(
                g,
                eng,
                &target,
                Some(other),
                Some(id),
                UseType::Toggle,
                0.0,
            );
        } else {
            use_targets(g, eng, id, Some(other), UseType::Toggle, 0.0);
        }
    }

    fn restart(&mut self, _g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.caught = false;
    }
}

/// Player inventory checking trigger (`func_weaponcheck`, `CFuncWeaponCheck`).
#[derive(Default)]
pub(crate) struct FuncWeaponCheck {
    items: Vec<String>,
    required_count: usize,
    any_items: bool,
    alt_target: String,
}

impl GameEntity for FuncWeaponCheck {
    fn classname(&self) -> &'static str {
        "func_weaponcheck"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.items.clear();
        for i in 1..=16 {
            if let Some(val) = key_str(keys, &format!("item{i}"))
                && !val.trim().is_empty()
            {
                self.items.push(val.trim().to_string());
            }
        }
        self.required_count =
            atoi(key_str(keys, "trigger_items_count").unwrap_or("0")).max(0) as usize;
        self.any_items = atoi(key_str(keys, "any_items").unwrap_or("0")) != 0;
        self.alt_target = key_str(keys, "netname").unwrap_or("").to_string();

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
        v.solid = SOLID_TRIGGER;
        v.movetype = MOVETYPE_NONE;
        v.effects |= EF_NODRAW;
        eng.link_entity(id, false);
        true
    }

    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, other: EdictId) {
        if player_slot(g, eng, other).is_some() {
            self.use_(g, eng, id, Some(other), Some(other), UseType::Toggle, 0.0);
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
        let Some(act) = activator else {
            return;
        };
        let Some(slot) = player_slot(g, eng, act) else {
            return;
        };
        let Some(p) = g.players[slot].as_ref() else {
            return;
        };
        let matched = self
            .items
            .iter()
            .filter(|name| {
                if name.eq_ignore_ascii_case("item_kevlar")
                    || name.eq_ignore_ascii_case("item_assaultsuit")
                {
                    return p.armor > 0.0;
                }
                if name.eq_ignore_ascii_case("item_thighpack") {
                    return p.has_defuser;
                }
                p.items.iter().flatten().any(|slot_item| {
                    item_info(slot_item.weapon.id)
                        .is_some_and(|info| info.name.eq_ignore_ascii_case(name))
                })
            })
            .count();

        let pass = if self.items.is_empty() {
            true
        } else if self.any_items {
            matched >= 1
        } else if self.required_count > 0 {
            matched >= self.required_count
        } else {
            matched >= self.items.len()
        };

        if pass {
            use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
        } else if !self.alt_target.is_empty() {
            crate::targets::fire_targets(
                g,
                eng,
                &self.alt_target,
                activator,
                Some(id),
                UseType::Toggle,
                0.0,
            );
        }
    }
}

/// Moving shooting-range target (`func_guntarget`, `CGunTarget`).
pub(crate) struct FuncGunTarget {
    speed: f32,
    spawn_health: f32,
    spawn_origin: Vec3,
    initial_target: String,
    current_target: String,
    message_target: String,
    active: bool,
    disabled: bool,
    dest: Vec3,
}

impl Default for FuncGunTarget {
    fn default() -> Self {
        Self {
            speed: 100.0,
            spawn_health: 50.0,
            spawn_origin: Vec3::ZERO,
            initial_target: String::new(),
            current_target: String::new(),
            message_target: String::new(),
            active: false,
            disabled: false,
            dest: Vec3::ZERO,
        }
    }
}

impl FuncGunTarget {
    fn move_to_next(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.active || self.current_target.is_empty() {
            if let Some(v) = eng.ent_mut(id) {
                v.velocity = Vec3::ZERO;
            }
            return;
        }
        let Some(corner) = find_by_targetname(eng, None, &self.current_target) else {
            return;
        };
        let Some((c_org, next)) = eng.ent(corner).map(|v| (v.origin, v.target.clone())) else {
            return;
        };
        let offset = eng.ent(id).map_or(Vec3::ZERO, |v| (v.mins + v.maxs) * 0.5);
        self.dest = c_org - offset;
        self.current_target = next;
        let dest = self.dest;
        let speed = self.speed;
        if let Some(v) = eng.ent_mut(id) {
            let delta = dest - v.origin;
            let dist = delta.length();
            if dist < 0.05 || speed <= 0.0 {
                v.origin = dest;
                v.velocity = Vec3::ZERO;
                v.nextthink = v.ltime + 0.05;
            } else {
                v.velocity = delta / dist * speed;
                v.nextthink = v.ltime + f64::from(dist / speed);
            }
        }
    }
}

impl GameEntity for FuncGunTarget {
    fn classname(&self) -> &'static str {
        "func_guntarget"
    }

    fn takes_damage(&self) -> bool {
        !self.disabled
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let Some(solid) = brush_solid_or_bbox(eng, id, false) else {
            return false;
        };
        let speed = key_str(keys, "speed").map(atof).unwrap_or(100.0);
        let health = key_str(keys, "health").map(atof).unwrap_or(50.0);
        self.speed = if speed > 0.0 { speed } else { 100.0 };
        self.spawn_health = if health > 0.0 { health } else { 50.0 };
        self.initial_target = key_str(keys, "target").unwrap_or("").to_string();
        self.current_target = self.initial_target.clone();
        self.message_target = key_str(keys, "message").unwrap_or("").to_string();

        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        self.spawn_origin = v.origin;
        v.solid = solid;
        v.movetype = MOVETYPE_PUSH;
        v.health = self.spawn_health;
        self.disabled = false;
        self.active = v.spawnflags & SF_GUNTARGET_START_ON != 0;
        eng.link_entity(id, false);
        if self.active {
            self.move_to_next(eng, id);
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
            UseType::Toggle | UseType::Set => !self.active,
        };
        if self.active {
            self.disabled = false;
            let h = self.spawn_health;
            if let Some(v) = eng.ent_mut(id) {
                v.health = h;
            }
            self.move_to_next(eng, id);
        } else if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.active {
            return;
        }
        eng.set_origin(id, self.dest);
        self.move_to_next(eng, id);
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
        if self.disabled {
            return false;
        }
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.health -= damage;
        if v.health <= 0.0 {
            v.health = 0.0;
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
            self.active = false;
            self.disabled = true;
            if !self.message_target.is_empty() {
                let target = self.message_target.clone();
                crate::targets::fire_targets(
                    g,
                    eng,
                    &target,
                    attacker,
                    Some(id),
                    UseType::Toggle,
                    0.0,
                );
            }
            return false;
        }
        true
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.current_target = self.initial_target.clone();
        self.disabled = false;
        self.active = eng
            .ent(id)
            .is_some_and(|v| v.spawnflags & SF_GUNTARGET_START_ON != 0);
        let (origin, health) = (self.spawn_origin, self.spawn_health);
        if let Some(v) = eng.ent_mut(id) {
            v.velocity = Vec3::ZERO;
            v.nextthink = 0.0;
            v.health = health;
        }
        eng.set_origin(id, origin);
        if self.active {
            self.move_to_next(eng, id);
        }
    }
}
