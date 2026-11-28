//! Environment, sprite, beam, explosion, fog, weather, lighting, and sound entities
//! ported from ReGameDLL_CS (`effects.cpp`, `lights.cpp`, `sound.cpp`, `globals.cpp`).

use cs_engine::consts::{FL_CUSTOMENTITY, MOVETYPE_NONE, SOLID_NOT};
use cs_engine::{EdictId, EngineApi, MoveFilter, MsgDest};
use cs_proto48::messages::{SND_FL_CHANGE_PITCH, SND_FL_CHANGE_VOL, SND_FL_STOP, svc};
use cs_proto48::tempent::{self, BeamParams, explflag};
use glam::Vec3;

use crate::GameState;
use crate::entity::{GameEntity, UseType};
use crate::grenade::radius_damage;
use crate::menus::atoi;
use crate::messages;
use crate::player::{ATTN_NORM, EF_NODRAW, PITCH_NORM, dmg, player_slot};
use crate::targets::{find_by_targetname, use_targets};
use crate::world::atof;

const SF_SPRITE_STARTON: u32 = 1 << 0;
const SF_SPRITE_ONCE: u32 = 1 << 1;

const SF_BEAM_STARTON: u32 = 1 << 0;
const SF_BEAM_TOGGLE: u32 = 1 << 1;
const SF_BEAM_SPARKSTART: u32 = 1 << 4;
const SF_BEAM_SPARKEND: u32 = 1 << 5;

const SF_SPARK_TOGGLE: u32 = 1 << 5;
const SF_SPARK_STARTON: u32 = 1 << 6;

const SF_SHAKE_EVERYONE: u32 = 1 << 0;

const SF_FADE_IN: u32 = 1 << 0;
const SF_FADE_MODULATE: u32 = 1 << 1;
const SF_FADE_ONLYONE: u32 = 1 << 2;

const SF_EXPL_NODAMAGE: u32 = 1 << 0;
const SF_EXPL_REPEATABLE: u32 = 1 << 1;
const SF_EXPL_NOFIREBALL: u32 = 1 << 2;
const SF_EXPL_NOSMOKE: u32 = 1 << 3;
const SF_EXPL_NOSPARKS: u32 = 1 << 5;

const SF_RENDER_MASKFX: u32 = 1 << 0;
const SF_RENDER_MASKAMT: u32 = 1 << 1;
const SF_RENDER_MASKMODE: u32 = 1 << 2;
const SF_RENDER_MASKCOLOR: u32 = 1 << 3;

const SF_MESSAGE_ONCE: u32 = 1 << 0;
const SF_MESSAGE_ALL: u32 = 1 << 1;

const SF_BLOOD_STREAM: u32 = 1 << 1;

const SF_BUBBLES_STARTOFF: u32 = 1 << 0;

const SF_LIGHT_START_OFF: u32 = 1 << 0;

const SF_AMBIENT_START_SILENT: u32 = 1 << 4;
const SF_AMBIENT_NOT_LOOPING: u32 = 1 << 5;

const SF_SPEAKER_START_SILENT: u32 = 1 << 0;

const CHAN_STATIC: u8 = 6;
const CHAN_VOICE: u8 = 2;

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

pub(crate) fn parse_rgb(s: &str) -> [u8; 3] {
    let mut parts = s.split_whitespace().map(|p| atoi(p).clamp(0, 255) as u8);
    [
        parts.next().unwrap_or(255),
        parts.next().unwrap_or(255),
        parts.next().unwrap_or(255),
    ]
}

fn precache_nonempty_model(eng: &mut EngineApi<'_>, model: &str) {
    if !model.is_empty() {
        let _ = eng.precache_model(model);
    }
}

fn precache_nonempty_sound(eng: &mut EngineApi<'_>, sound: &str) {
    if !sound.is_empty() && !sound.starts_with('!') {
        let _ = eng.precache_sound(sound);
    }
}

/// Animated / toggleable map sprite (`env_sprite`, `CSprite`, `mp.dll` Spawn 0x10073540, Use
/// 0x10074d60).
#[derive(Default)]
pub(crate) struct EnvSprite {
    /// `m_maxFrame`: `MODEL_FRAMES - 1`.
    max_frame: f32,
    /// `m_lastTime`.
    last_time: f32,
    start_on: bool,
    /// Whether `AnimateThink` is the think function (`TurnOn` sets it, `TurnOff` stops it).
    animating: bool,
}

impl EnvSprite {
    /// `CSprite::TurnOn`: shown, and animated when it has a frame rate and frames (or is `ONCE`).
    fn turn_on(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        v.effects = 0;
        self.animating = false;
        if (v.framerate != 0.0 && self.max_frame > 1.0) || v.spawnflags & SF_SPRITE_ONCE != 0 {
            self.animating = true;
            v.nextthink = now;
            self.last_time = now as f32;
        }
        v.frame = 0.0;
    }

    /// `CSprite::TurnOff`.
    fn turn_off(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(v) = eng.ent_mut(id) {
            v.effects = EF_NODRAW;
            v.nextthink = 0.0;
        }
        self.animating = false;
    }
}

impl GameEntity for EnvSprite {
    fn classname(&self) -> &'static str {
        "env_sprite"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let model = key_str(keys, "model").unwrap_or("sprites/glow01.spr");
        precache_nonempty_model(eng, model);
        eng.set_model(id, model);
        let modelindex = eng.ent(id).map_or(0, |v| v.modelindex);
        self.max_frame = eng.model_frames(modelindex) as f32 - 1.0;
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        v.effects = 0;
        v.frame = 0.0;
        let (named, starton) = (
            !v.targetname.is_empty(),
            v.spawnflags & SF_SPRITE_STARTON != 0,
        );
        // Worldcraft only sets y rotation, copy to Z.
        if v.angles.y != 0.0 && v.angles.z == 0.0 {
            v.angles.z = v.angles.y;
            v.angles.y = 0.0;
        }
        self.start_on = !named || starton;
        if self.start_on {
            self.turn_on(eng, id);
        } else {
            self.turn_off(eng, id);
        }
        eng.link_entity(id, false);
        true
    }

    /// `CSprite::Use`: `ShouldToggle(useType, on)`, then `TurnOn` / `TurnOff`.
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
        let on = eng.ent(id).is_some_and(|v| v.effects != EF_NODRAW);
        let want = match use_type {
            UseType::On => true,
            UseType::Off => false,
            UseType::Toggle | UseType::Set => !on,
        };
        if want == on {
            return;
        }
        if want {
            self.turn_on(eng, id);
        } else {
            self.turn_off(eng, id);
        }
    }

    /// `CSprite::AnimateThink` and `Animate`.
    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.animating {
            return;
        }
        let now = eng.time();
        let delta = now as f32 - self.last_time;
        let max_frame = self.max_frame;
        let mut off = false;
        if let Some(v) = eng.ent_mut(id) {
            v.frame += v.framerate * delta;
            if v.frame > max_frame {
                if v.spawnflags & SF_SPRITE_ONCE != 0 {
                    off = true;
                } else if max_frame > 0.0 {
                    v.frame %= max_frame;
                }
            }
        }
        if off {
            self.turn_off(eng, id);
        }
        if self.animating
            && let Some(v) = eng.ent_mut(id)
        {
            v.nextthink = now + 0.1;
        }
        self.last_time = now as f32;
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.start_on {
            self.turn_on(eng, id);
        } else {
            self.turn_off(eng, id);
        }
    }
}

/// Static glowing sprite (`env_glow`, `CGlow`).
pub(crate) struct EnvGlow;

impl GameEntity for EnvGlow {
    fn classname(&self) -> &'static str {
        "env_glow"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let model = key_str(keys, "model").unwrap_or("sprites/glow01.spr");
        precache_nonempty_model(eng, model);
        eng.set_model(id, model);
        let scale = key_str(keys, "scale").map(atof).unwrap_or(1.0);
        let rendermode = atoi(key_str(keys, "rendermode").unwrap_or("3")).clamp(0, 255) as u8;
        let renderamt = atoi(key_str(keys, "renderamt").unwrap_or("255")).clamp(0, 255) as u8;
        let rendercolor = key_str(keys, "rendercolor").map_or([255, 255, 255], parse_rgb);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        v.scale = scale;
        v.rendermode = rendermode;
        v.renderamt = renderamt;
        v.rendercolor = rendercolor;
        eng.link_entity(id, false);
        true
    }
}

/// Bomb LED glow sprite entity (`env_bombglow`).
#[derive(Default)]
pub(crate) struct EnvBombGlow {
    active: bool,
}

impl GameEntity for EnvBombGlow {
    fn classname(&self) -> &'static str {
        "env_bombglow"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        precache_nonempty_model(eng, "sprites/ledglow.spr");
        eng.set_model(id, "sprites/ledglow.spr");
        self.active = true;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.scale = 0.35;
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
        _value: f32,
    ) {
        self.active = match use_type {
            UseType::On => true,
            UseType::Off => false,
            UseType::Toggle | UseType::Set => !self.active,
        };
        if let Some(v) = eng.ent_mut(id) {
            if self.active {
                v.effects &= !EF_NODRAW;
            } else {
                v.effects |= EF_NODRAW;
            }
        }
    }
}

/// Corpse queue ring slot (`bodyque`, `CBodyQue`).
pub(crate) struct BodyQue;

impl GameEntity for BodyQue {
    fn classname(&self) -> &'static str {
        "bodyque"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.effects |= EF_NODRAW;
        }
        true
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(v) = eng.ent_mut(id) {
            v.modelindex = 0;
            v.effects |= EF_NODRAW;
            v.solid = SOLID_NOT;
        }
    }
}

/// Beam / lightning / laser entity (`beam`, `env_beam`, `env_lightning`, `env_laser`).
pub(crate) struct BeamEntity {
    class: &'static str,
    texture: String,
    start_target: String,
    end_target: String,
    width: u8,
    noise: u8,
    color: [u8; 3],
    brightness: u8,
    life: f32,
    strike_time: f32,
    damage: f32,
    start_on: bool,
    active: bool,
    toggle: bool,
    /// `CLightning::ServerSide()` (`m_life == 0` and no `SF_BEAM_RING`) of `env_beam` /
    /// `env_lightning`: a beam entity the client draws itself (`FL_CUSTOMENTITY`), no strikes.
    server_side: bool,
    /// `m_speed` (`TextureScroll`) and `m_frameStart` (`framestart`).
    scroll: f32,
    frame_start: f32,
    /// What `BeamUpdateVars` made of the two ends: start and end entity of an entity beam,
    /// or the entity at the far end of an `BEAM_ENTPOINT` beam.
    start_ent: Option<EdictId>,
    end_ent: Option<EdictId>,
    dmg_time: f64,
}

/// `BEAM_POINTS`, `BEAM_ENTPOINT` and `BEAM_ENTS` (`const.h`).
const BEAM_POINTS: u8 = 0;
const BEAM_ENTPOINT: u8 = 1;
const BEAM_ENTS: u8 = 2;
const SF_BEAM_RING: u32 = 1 << 3;
/// `DMG_ENERGYBEAM`.
const DMG_ENERGYBEAM: u32 = 1 << 10;

impl BeamEntity {
    pub(crate) fn new(class: &'static str) -> Self {
        Self {
            class,
            texture: "sprites/laserbeam.spr".to_string(),
            start_target: String::new(),
            end_target: String::new(),
            width: 20,
            noise: 0,
            color: [255, 255, 255],
            brightness: 255,
            life: 0.0,
            strike_time: 1.0,
            damage: 0.0,
            start_on: false,
            active: false,
            toggle: false,
            server_side: false,
            scroll: 0.0,
            frame_start: 0.0,
            start_ent: None,
            end_ent: None,
            dmg_time: 0.0,
        }
    }

    /// `IsPointEntity` (`mp.dll` 0x10070980): no model, or an `info_target`, `info_landmark` or
    /// `path_corner`.
    fn is_point_entity(eng: &EngineApi<'_>, ent: Option<EdictId>) -> bool {
        let Some(v) = ent.and_then(|e| eng.ent(e)) else {
            // A missing end is the world, which has a model.
            return false;
        };
        v.modelindex == 0
            || matches!(
                v.classname.as_str(),
                "info_target" | "info_landmark" | "path_corner"
            )
    }

    /// `CLightning::BeamUpdateVars` (0x1006fe60), run by `Activate` for a server-side beam: the
    /// beam type and its two ends in `origin`, `angles`, `sequence` / `skin` and `owner` /
    /// `aiment`, the width, noise, frame and scroll in `scale`, `body`, `frame` and
    /// `animtime`, then `RelinkBeam`.
    fn beam_update_vars(&mut self, eng: &mut EngineApi<'_>, id: EdictId) {
        let mut start = find_by_targetname(eng, None, &self.start_target);
        let mut end = find_by_targetname(eng, None, &self.end_target);
        let start_point = Self::is_point_entity(eng, start);
        let end_point = Self::is_point_entity(eng, end);
        let texture_index = eng.model_index(&self.texture).unwrap_or(0);
        let mut beam_type = BEAM_ENTS;
        let mut points = false;
        if start_point {
            beam_type = if end_point {
                BEAM_POINTS
            } else {
                BEAM_ENTPOINT
            };
            points = true;
        } else if end_point {
            std::mem::swap(&mut start, &mut end);
            beam_type = BEAM_ENTPOINT;
            points = true;
        }
        let start_origin = start.and_then(|s| eng.ent(s)).map(|v| v.origin);
        let end_origin = end.and_then(|s| eng.ent(s)).map(|v| v.origin);
        self.start_ent = start;
        self.end_ent = end;
        let (width, noise, frame, scroll) = (
            f32::from(self.width),
            self.noise,
            self.frame_start,
            self.scroll,
        );
        let Some(v) = eng.ent_mut(id) else {
            return;
        };
        v.skin = 0;
        v.sequence = 0;
        v.flags |= FL_CUSTOMENTITY;
        v.modelindex = texture_index;
        v.model = self.texture.clone();
        v.rendermode = beam_type;
        if points {
            if let Some(o) = start_origin {
                v.origin = o;
            }
            if beam_type == BEAM_ENTPOINT {
                // `SetEndEntity`.
                v.skin = end.map_or(0, |e| (e.index & 0x0FFF) as i16);
                v.aiment = end;
            } else if let Some(o) = end_origin {
                // `SetEndPos`.
                v.angles = o;
            }
        } else {
            // `SetStartEntity` / `SetEndEntity`.
            v.sequence = start.map_or(0, |s| s.index & 0x0FFF);
            v.owner = start;
            v.skin = end.map_or(0, |e| (e.index & 0x0FFF) as i16);
            v.aiment = end;
        }
        v.scale = width;
        v.body = noise;
        v.frame = frame;
        v.animtime = scroll;
        let sf = v.spawnflags;
        if sf & 0x80 != 0 {
            v.rendermode = (v.rendermode & 0x0F) | 0x40; // BEAM_FSHADEIN
        } else if sf & 0x100 != 0 {
            v.rendermode = (v.rendermode & 0x0F) | 0x80; // BEAM_FSHADEOUT
        }
        self.relink_beam(eng, id);
    }

    /// `GetStartPos` / `GetEndPos` of the beam entity.
    fn beam_ends(&self, eng: &EngineApi<'_>, id: EdictId) -> Option<(Vec3, Vec3)> {
        let v = eng.ent(id)?;
        let kind = v.rendermode & 0x0F;
        let start = if kind == BEAM_ENTS {
            self.start_ent
                .and_then(|s| eng.ent(s))
                .map_or(v.origin, |s| s.origin)
        } else {
            v.origin
        };
        let end = if kind == BEAM_POINTS || kind == 3 {
            v.angles
        } else {
            self.end_ent
                .and_then(|s| eng.ent(s))
                .map_or(v.angles, |s| s.origin)
        };
        Some((start, end))
    }

    /// `CBeam::RelinkBeam`: the box around both ends, in the beam's own frame.
    fn relink_beam(&self, eng: &mut EngineApi<'_>, id: EdictId) {
        let Some((start, end)) = self.beam_ends(eng, id) else {
            return;
        };
        let Some(origin) = eng.ent(id).map(|v| v.origin) else {
            return;
        };
        eng.set_size(id, start.min(end) - origin, start.max(end) - origin);
        eng.set_origin(id, origin);
    }

    /// `CBeam::DoSparks`: `TE_SPARKS` at the ends the spawn flags ask for.
    fn do_sparks(&self, eng: &mut EngineApi<'_>, start: Vec3, end: Vec3, sf: u32) {
        if sf & SF_BEAM_SPARKSTART != 0 {
            eng.send_temp_entity(MsgDest::Pvs(start), &tempent::sparks(start));
        }
        if sf & SF_BEAM_SPARKEND != 0 {
            eng.send_temp_entity(MsgDest::Pvs(end), &tempent::sparks(end));
        }
    }

    /// A server-side beam damages while it is shown: unnamed, or switched on.
    fn active_or_unnamed(&self, eng: &EngineApi<'_>, id: EdictId) -> bool {
        self.active || eng.ent(id).is_some_and(|v| v.targetname.is_empty())
    }

    /// `CLightning::DamageThink` / `BeamDamage`: what the beam touches between its ends
    /// takes `dmg` per second.
    fn damage_think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + 0.1;
        }
        let Some((start, end)) = self.beam_ends(eng, id) else {
            return;
        };
        let tr = eng.trace_line(start, end, MoveFilter::Normal, None);
        if tr.trace.fraction != 1.0
            && let Some(hit) = tr.ent
        {
            let amount = self.damage * (now - self.dmg_time) as f32;
            crate::entity::take_damage_of(g, eng, hit, Some(id), Some(id), amount, DMG_ENERGYBEAM);
        }
        self.dmg_time = now;
    }

    fn fire_beam(&self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let Some((origin, angles, sf)) = eng.ent(id).map(|v| (v.origin, v.angles, v.spawnflags))
        else {
            return;
        };
        let start = if !self.start_target.is_empty() {
            find_by_targetname(eng, None, &self.start_target)
                .and_then(|e| eng.ent(e).map(|v| v.origin))
                .unwrap_or(origin)
        } else {
            origin
        };
        let target_end = if !self.end_target.is_empty() {
            find_by_targetname(eng, None, &self.end_target)
                .and_then(|e| eng.ent(e).map(|v| v.origin))
        } else {
            None
        };
        let (end, laser_hit) = if let Some(pos) = target_end {
            (pos, None)
        } else if self.class == "env_laser" {
            let (fwd, _, _) = cs_sim::pm::math::angle_vectors(angles);
            let dir = if fwd.length_squared() > 0.01 {
                fwd
            } else {
                Vec3::X
            };
            let tr = eng.trace_line(start, start + dir * 4096.0, MoveFilter::Normal, Some(id));
            (tr.trace.end_pos, tr.ent)
        } else {
            (start + Vec3::X * 256.0, None)
        };
        let sprite = eng.model_index(&self.texture).unwrap_or(0);
        let life_tenths = if self.life > 0.0 {
            (self.life * 10.0).clamp(1.0, 255.0) as u8
        } else {
            10
        };
        let params = BeamParams {
            sprite,
            start_frame: 0,
            frame_rate: 10,
            life: life_tenths,
            width: self.width,
            noise: self.noise,
            color: self.color,
            brightness: self.brightness,
            speed: 0,
        };
        let te = tempent::beam_points(start, end, &params);
        eng.send_temp_entity(MsgDest::Pvs(start), &te);
        if sf & SF_BEAM_SPARKSTART != 0 {
            eng.send_temp_entity(MsgDest::Pvs(start), &tempent::sparks(start));
        }
        if sf & SF_BEAM_SPARKEND != 0 {
            eng.send_temp_entity(MsgDest::Pvs(end), &tempent::sparks(end));
        }
        if self.damage > 0.0 {
            let hit =
                laser_hit.or_else(|| eng.trace_line(start, end, MoveFilter::Normal, Some(id)).ent);
            if let Some(hit) = hit {
                crate::entity::take_damage_of(
                    g,
                    eng,
                    hit,
                    Some(id),
                    Some(id),
                    self.damage,
                    dmg::GENERIC,
                );
            }
        }
    }
}

impl GameEntity for BeamEntity {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.texture = key_str(keys, "texture")
            .unwrap_or("sprites/laserbeam.spr")
            .to_string();
        precache_nonempty_model(eng, &self.texture);
        self.start_target = key_str(keys, "LightningStart").unwrap_or("").to_string();
        self.end_target = key_str(keys, "LightningEnd")
            .or_else(|| key_str(keys, "LaserTarget"))
            .unwrap_or("")
            .to_string();
        self.width =
            (atof(key_str(keys, "BoltWidth").unwrap_or("20")) * 1.0).clamp(1.0, 255.0) as u8;
        self.noise = atoi(key_str(keys, "NoiseAmplitude").unwrap_or("0")).clamp(0, 255) as u8;
        self.color = key_str(keys, "rendercolor").map_or([255, 255, 255], parse_rgb);
        self.brightness = atoi(key_str(keys, "renderamt").unwrap_or("255")).clamp(0, 255) as u8;
        self.life = key_str(keys, "life").map(atof).unwrap_or(0.0);
        self.strike_time = key_str(keys, "StrikeTime")
            .map(atof)
            .unwrap_or(1.0)
            .max(0.1);
        self.damage = key_str(keys, "damage").map(atof).unwrap_or(0.0);

        let now = eng.time();
        let lightning = matches!(self.class, "env_beam" | "env_lightning");
        self.scroll = key_str(keys, "TextureScroll").map(atof).unwrap_or(0.0);
        self.frame_start = key_str(keys, "framestart").map(atof).unwrap_or(0.0);
        if lightning && key_str(keys, "texture").is_none_or(str::is_empty) {
            // `if (FStringNull(m_iszSpriteName)) { SetThink(SUB_Remove); return; }`
            return false;
        }
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        let (sf, named) = (v.spawnflags, !v.targetname.is_empty());
        self.server_side = lightning && self.life == 0.0 && sf & SF_BEAM_RING == 0;
        if self.server_side {
            // `CLightning::Spawn`, server-side branch: no strikes. A beam with a name toggles
            // (`ToggleUse`), hidden at the start unless `SF_BEAM_STARTON`; one with `dmg`
            // thinks `DamageThink`. The entity itself is made in `Activate`.
            self.dmg_time = now;
            v.nextthink = if self.damage > 0.0 { now + 0.1 } else { 0.0 };
            if named {
                if sf & SF_BEAM_STARTON == 0 {
                    v.effects = EF_NODRAW;
                    self.active = false;
                    v.nextthink = 0.0;
                } else {
                    self.active = true;
                }
            }
            self.toggle = named;
            self.start_on = sf & SF_BEAM_STARTON != 0;
            return true;
        }
        self.toggle = sf & SF_BEAM_TOGGLE != 0;
        self.start_on = sf & SF_BEAM_STARTON != 0 || !named;
        self.active = self.start_on;
        if self.active {
            v.nextthink = now + 0.1;
        }
        true
    }

    /// `CLightning::Activate`: a server-side beam becomes its beam entity.
    fn activate(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.server_side {
            self.beam_update_vars(eng, id);
        }
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        _value: f32,
    ) {
        if self.server_side {
            // `CLightning::ToggleUse`: `ShouldToggle(useType, m_active)`, then hide or show the
            // beam entity, with its sparks and (for `dmg`) the damage think.
            let want = match use_type {
                UseType::On => true,
                UseType::Off => false,
                UseType::Toggle | UseType::Set => !self.active,
            };
            if want == self.active || !self.toggle {
                return;
            }
            self.active = want;
            let now = eng.time();
            if !want {
                if let Some(v) = eng.ent_mut(id) {
                    v.effects |= EF_NODRAW;
                    v.nextthink = 0.0;
                }
            } else {
                if let Some(v) = eng.ent_mut(id) {
                    v.effects &= !EF_NODRAW;
                }
                let sf = eng.ent(id).map_or(0, |v| v.spawnflags);
                if let Some((start, end)) = self.beam_ends(eng, id) {
                    self.do_sparks(eng, start, end, sf);
                }
                if self.damage > 0.0 {
                    if let Some(v) = eng.ent_mut(id) {
                        v.nextthink = now;
                    }
                    self.dmg_time = now;
                }
            }
            return;
        }
        if self.toggle || matches!(use_type, UseType::On | UseType::Off) {
            self.active = match use_type {
                UseType::On => true,
                UseType::Off => false,
                _ => !self.active,
            };
            if self.active {
                self.fire_beam(g, eng, id);
                let due = eng.time() + f64::from(self.strike_time);
                if let Some(v) = eng.ent_mut(id) {
                    v.nextthink = due;
                }
            } else {
                if let Some(v) = eng.ent_mut(id) {
                    v.nextthink = 0.0;
                }
                eng.send_temp_entity(MsgDest::All, &tempent::kill_beam(id.index));
            }
        } else {
            self.fire_beam(g, eng, id);
        }
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.server_side {
            if self.damage > 0.0 && self.active_or_unnamed(eng, id) {
                self.damage_think(g, eng, id);
            }
            return;
        }
        if !self.active {
            return;
        }
        self.fire_beam(g, eng, id);
        let due = eng.time() + f64::from(self.strike_time);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.server_side {
            return;
        }
        self.active = self.start_on;
        let due = if self.active { eng.time() + 0.1 } else { 0.0 };
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }
}

/// What `use` does to a `CEnvSpark` (`SetUse`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SparkUse {
    /// `SetUse(NULL)`: a spark that is not a toggle cannot be used.
    #[default]
    Nothing,
    /// `SparkStart`.
    Start,
    /// `SparkStop`.
    Stop,
}

/// Repeating or triggered electrical spark emitter (`env_spark`, `CEnvSpark`, `mp.dll` Spawn
/// 0x1005cab0, SparkThink 0x1005c660, SparkStart 0x1005c5d0, DoSpark 0x1005b550). A spark with
/// `SF_SPARK_TOGGLE` (32) is switched by use and runs from the start only with
/// `SF_SPARK_STARTON` (64); any other spark runs always.
#[derive(Default)]
pub(crate) struct EnvSpark {
    /// `m_flDelay` (`MaxDelay`; 1.5 when not above 0).
    delay: f32,
    use_mode: SparkUse,
    thinking: bool,
}

const SPARK_SOUNDS: [&str; 6] = [
    "buttons/spark1.wav",
    "buttons/spark2.wav",
    "buttons/spark3.wav",
    "buttons/spark4.wav",
    "buttons/spark5.wav",
    "buttons/spark6.wav",
];

impl EnvSpark {
    /// `DoSpark(pev, pev->origin)`: sparks in the middle of the box and one of six sounds at a
    /// volume of `RANDOM_FLOAT(0.25, 0.75) * 0.4`.
    fn do_spark(g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let Some(v) = eng.ent(id) else {
            return;
        };
        let at = v.origin + v.size * 0.5;
        eng.send_temp_entity(MsgDest::Pvs(at), &tempent::sparks(at));
        let volume = crate::bullets::random_float(g, 0.25, 0.75) * 0.4;
        let pick = (crate::bullets::random_float(g, 0.0, 1.0) * 6.0) as usize;
        if let Some(sound) = SPARK_SOUNDS.get(pick) {
            eng.emit_sound(id, CHAN_VOICE, sound, volume, ATTN_NORM, PITCH_NORM);
        }
    }

    /// `pev->nextthink = time + 0.1 + RANDOM_FLOAT(0, m_flDelay)`.
    fn schedule(&self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let due = eng.time() + f64::from(crate::bullets::random_float(g, 0.0, self.delay)) + 0.1;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }
}

impl GameEntity for EnvSpark {
    fn classname(&self) -> &'static str {
        "env_spark"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        for sound in SPARK_SOUNDS {
            precache_nonempty_sound(eng, sound);
        }
        self.delay = key_str(keys, "MaxDelay").map(atof).unwrap_or(0.0);
        if self.delay <= 0.0 {
            self.delay = 1.5;
        }
        let now = eng.time();
        let first = spawn_jitter(id, 1.5) + 0.1;
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        let toggle = v.spawnflags & SF_SPARK_TOGGLE != 0;
        let start_on = v.spawnflags & SF_SPARK_STARTON != 0;
        (self.thinking, self.use_mode) = match (toggle, start_on) {
            (true, true) => (true, SparkUse::Stop),
            (true, false) => (false, SparkUse::Start),
            (false, _) => (true, SparkUse::Nothing),
        };
        v.nextthink = now + first;
        true
    }

    /// `SparkStart` / `SparkStop`.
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
        match self.use_mode {
            SparkUse::Nothing => {}
            SparkUse::Start => {
                self.use_mode = SparkUse::Stop;
                self.thinking = true;
                self.schedule(g, eng, id);
            }
            SparkUse::Stop => {
                self.use_mode = SparkUse::Start;
                self.thinking = false;
            }
        }
    }

    /// `SparkThink`.
    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.thinking {
            return;
        }
        self.schedule(g, eng, id);
        Self::do_spark(g, eng, id);
    }
}

/// Screen shake trigger (`env_shake`, `CShake`).
#[derive(Default)]
pub(crate) struct EnvShake {
    amplitude: f32,
    radius: f32,
    duration: f32,
    frequency: f32,
}

impl GameEntity for EnvShake {
    fn classname(&self) -> &'static str {
        "env_shake"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.amplitude = key_str(keys, "amplitude").map(atof).unwrap_or(4.0);
        self.radius = key_str(keys, "radius").map(atof).unwrap_or(500.0);
        self.duration = key_str(keys, "duration").map(atof).unwrap_or(1.0);
        self.frequency = key_str(keys, "frequency").map(atof).unwrap_or(2.5);
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
        }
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
        let Some((origin, flags)) = eng.ent(id).map(|v| (v.origin, v.spawnflags)) else {
            return;
        };
        if flags & SF_SHAKE_EVERYONE != 0 {
            messages::screen_shake(
                eng,
                MsgDest::All,
                self.amplitude,
                self.duration,
                self.frequency,
            );
            return;
        }
        let max_sq = self.radius * self.radius;
        for (slot, p) in g.players.iter().enumerate() {
            if p.is_none() {
                continue;
            }
            let pe = eng.client_edict(slot as u8);
            if eng
                .ent(pe)
                .is_some_and(|v| (v.origin - origin).length_squared() <= max_sq)
            {
                messages::screen_shake(
                    eng,
                    MsgDest::One(slot as u8),
                    self.amplitude,
                    self.duration,
                    self.frequency,
                );
            }
        }
    }
}

/// Screen fade trigger (`env_fade`, `CFade`).
#[derive(Default)]
pub(crate) struct EnvFade {
    duration: f32,
    hold_time: f32,
    color: [u8; 4],
}

impl GameEntity for EnvFade {
    fn classname(&self) -> &'static str {
        "env_fade"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.duration = key_str(keys, "duration").map(atof).unwrap_or(2.0);
        self.hold_time = key_str(keys, "holdtime").map(atof).unwrap_or(0.0);
        let rgb = key_str(keys, "rendercolor").map_or([0, 0, 0], parse_rgb);
        let alpha = atoi(key_str(keys, "renderamt").unwrap_or("255")).clamp(0, 255) as u8;
        self.color = [rgb[0], rgb[1], rgb[2], alpha];
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
        }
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
        let sf = eng.ent(id).map_or(0, |v| v.spawnflags);
        let mut flags = 0_u16;
        if sf & SF_FADE_IN == 0 {
            flags |= 0x0001; // FFADE_OUT
        }
        if sf & SF_FADE_MODULATE != 0 {
            flags |= 0x0002;
        }
        let dest = if sf & SF_FADE_ONLYONE != 0
            && let Some(slot) = activator.and_then(|a| player_slot(g, eng, a))
        {
            MsgDest::One(slot as u8)
        } else {
            MsgDest::All
        };
        messages::screen_fade(eng, dest, self.duration, self.hold_time, flags, self.color);
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
    }
}

/// `SF_ENVEXPLOSION_NODECAL`.
const SF_EXPL_NODECAL: u32 = 1 << 4;

/// `DECAL_SCORCH1` / `DECAL_SCORCH2` (`decals.h`): numbers in the game's decal table.
const DECAL_SCORCH1: usize = 11;
const DECAL_SCORCH2: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ExplosionThink {
    #[default]
    None,
    /// `SUB_CallUseToggle` (`ExplosionCreate`).
    CallUse,
    /// `CEnvExplosion::Smoke`.
    Smoke,
}

/// Explosion effect + radius damage trigger (`env_explosion`, `CEnvExplosion`, `mp.dll`
/// Spawn 0x10075890, Use 0x10075b90, Smoke 0x100757e0).
#[derive(Default)]
pub(crate) struct EnvExplosion {
    /// `m_iMagnitude` (`atoi` of `iMagnitude`).
    magnitude: i32,
    /// `m_spriteScale`: `max(10, (magnitude - 50) * 0.6)` as a byte.
    sprite_scale: u8,
    next: ExplosionThink,
}

/// `ExplosionCreate(center, angles, owner, magnitude, doDamage = TRUE)`: an `env_explosion` of
/// `magnitude` owned by `owner` that goes off 0.1 s later (`SUB_CallUseToggle`).
pub(crate) fn explosion_create(
    eng: &mut EngineApi<'_>,
    center: Vec3,
    angles: Vec3,
    owner: EdictId,
    magnitude: f32,
) -> Option<EdictId> {
    let id = eng.create_entity("env_explosion")?;
    if let Some(v) = eng.ent_mut(id) {
        v.origin = center;
        v.angles = angles;
        v.owner = Some(owner);
    }
    let mut ent = EnvExplosion::default();
    let keys = [("iMagnitude".to_string(), format!("{magnitude:3}"))];
    if !ent.spawn(eng, id, &keys) {
        eng.remove_entity(id);
        return None;
    }
    ent.next = ExplosionThink::CallUse;
    let now = eng.time();
    if let Some(v) = eng.ent_mut(id) {
        v.nextthink = now + 0.1;
    }
    crate::entity::attach(eng, id, Box::new(ent));
    Some(id)
}

impl GameEntity for EnvExplosion {
    fn classname(&self) -> &'static str {
        "env_explosion"
    }

    /// `CEnvExplosion::KeyValue` + `Spawn`.
    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        precache_nonempty_model(eng, "sprites/zerogxplode.spr");
        precache_nonempty_model(eng, "sprites/steam1.spr");
        self.magnitude = key_str(keys, "iMagnitude").map(atoi).unwrap_or(0);
        self.sprite_scale = (10.0f32.max((self.magnitude - 50) as f32 * 0.6)) as u8;
        self.next = ExplosionThink::None;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.effects = EF_NODRAW;
            v.movetype = MOVETYPE_NONE;
        }
        true
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        match std::mem::take(&mut self.next) {
            ExplosionThink::None => {}
            ExplosionThink::CallUse => {
                self.use_(g, eng, id, None, None, UseType::Toggle, 0.0);
            }
            ExplosionThink::Smoke => {
                let Some((origin, sf)) = eng.ent(id).map(|v| (v.origin, v.spawnflags)) else {
                    return;
                };
                if sf & SF_EXPL_NOSMOKE == 0 {
                    let smoke = eng.model_index("sprites/steam1.spr").unwrap_or(0);
                    eng.send_temp_entity(
                        MsgDest::Pas(origin),
                        &tempent::smoke(origin, smoke, self.sprite_scale, 12),
                    );
                }
                if sf & SF_EXPL_REPEATABLE == 0 {
                    eng.remove_entity(id);
                }
            }
        }
    }

    /// `CEnvExplosion::Use`: the blast, credited to the explosion itself (`RadiusDamage(pev,
    /// pev, magnitude, CLASS_NONE, DMG_BLAST)`), then `Smoke` 0.3 s later.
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
        let Some((start, sf)) = eng.ent_mut(id).map(|v| {
            v.model.clear();
            v.solid = SOLID_NOT;
            (v.origin, v.spawnflags)
        }) else {
            return;
        };
        // Pull out of the wall a bit.
        let spot = start + Vec3::new(0.0, 0.0, 8.0);
        let tr = eng.trace_line(
            spot,
            spot + Vec3::new(0.0, 0.0, -40.0),
            MoveFilter::NoMonsters,
            Some(id),
        );
        let mut origin = start;
        if tr.trace.fraction != 1.0 {
            origin = tr.trace.end_pos + tr.trace.plane_normal * (self.magnitude - 24) as f32 * 0.6;
            if let Some(v) = eng.ent_mut(id) {
                v.origin = origin;
            }
        }
        // Scorch mark.
        if sf & SF_EXPL_NODECAL == 0 {
            let number = if crate::bullets::random_float(g, 0.0, 1.0) < 0.5 {
                DECAL_SCORCH1
            } else {
                DECAL_SCORCH2
            };
            crate::bullets::decal_trace(eng, &tr, number);
        }
        // The fireball: a `NOFIREBALL` explosion still sends the message, with scale 0.
        let sprite = eng.model_index("sprites/zerogxplode.spr").unwrap_or(0);
        let scale = if sf & SF_EXPL_NOFIREBALL != 0 {
            0
        } else {
            self.sprite_scale
        };
        eng.send_temp_entity(
            MsgDest::Pas(origin),
            &tempent::explosion(origin, sprite, scale, 15, explflag::NONE),
        );
        if sf & SF_EXPL_NODAMAGE == 0 && self.magnitude > 0 {
            let damage = self.magnitude as f32;
            radius_damage(
                g,
                eng,
                origin,
                Some(id),
                None,
                Some(id),
                damage,
                (f64::from(damage) * 2.5) as f32,
                dmg::BLAST,
            );
        }
        self.next = ExplosionThink::Smoke;
        let now = eng.time();
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + 0.3;
        }
        if sf & SF_EXPL_NOSPARKS == 0 {
            for _ in 0..g.random_range(0, 3) {
                crate::grenade::create_spark_shower(g, eng, origin, tr.trace.plane_normal);
            }
        }
    }

    fn restart(&mut self, _g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.next = ExplosionThink::None;
    }
}

/// Entity render property mutator (`env_render`, `CRenderFxManager`).
#[derive(Default)]
pub(crate) struct EnvRender {
    rendermode: u8,
    renderamt: u8,
    renderfx: u8,
    rendercolor: [u8; 3],
}

impl GameEntity for EnvRender {
    fn classname(&self) -> &'static str {
        "env_render"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.rendermode = atoi(key_str(keys, "rendermode").unwrap_or("0")).clamp(0, 255) as u8;
        self.renderamt = atoi(key_str(keys, "renderamt").unwrap_or("0")).clamp(0, 255) as u8;
        self.renderfx = atoi(key_str(keys, "renderfx").unwrap_or("0")).clamp(0, 255) as u8;
        self.rendercolor = key_str(keys, "rendercolor").map_or([0, 0, 0], parse_rgb);
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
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
        _use_type: UseType,
        _value: f32,
    ) {
        let Some((target, sf)) = eng.ent(id).map(|v| (v.target.clone(), v.spawnflags)) else {
            return;
        };
        if target.is_empty() {
            return;
        }
        let mut cursor = None;
        while let Some(tid) = find_by_targetname(eng, cursor, &target) {
            cursor = Some(tid);
            if let Some(tv) = eng.ent_mut(tid) {
                if sf & SF_RENDER_MASKFX == 0 {
                    tv.renderfx = self.renderfx;
                }
                if sf & SF_RENDER_MASKAMT == 0 {
                    tv.renderamt = self.renderamt;
                }
                if sf & SF_RENDER_MASKMODE == 0 {
                    tv.rendermode = self.rendermode;
                }
                if sf & SF_RENDER_MASKCOLOR == 0 {
                    tv.rendercolor = self.rendercolor;
                }
            }
        }
    }
}

/// HUD text + optional sound trigger (`env_message`, `CMessage`).
#[derive(Default)]
pub(crate) struct EnvMessage {
    message: String,
    sound: String,
    volume: f32,
    used: bool,
    /// The chapter title's message `CWorld::Precache` makes: its think is `SUB_CallUseToggle`.
    think_use: bool,
}

/// `CWorld::Precache`'s chapter title (mp.dll `0x100C2440`): `worldspawn` `chaptertitle` makes
/// an `env_message` with that text, `SF_MESSAGE_ONCE`, which uses itself 0.3 seconds later.
pub(crate) fn spawn_chapter_title(_g: &mut GameState, eng: &mut EngineApi<'_>, title: &str) {
    if title.is_empty() {
        return;
    }
    tracing::info!("Chapter title: {title}");
    let Some(id) = eng.create_entity("env_message") else {
        return;
    };
    let keys = vec![("message".to_string(), title.to_string())];
    let mut msg = EnvMessage {
        think_use: true,
        ..EnvMessage::default()
    };
    if !msg.spawn(eng, id, &keys) {
        eng.remove_entity(id);
        return;
    }
    let now = eng.time();
    if let Some(v) = eng.ent_mut(id) {
        v.spawnflags = SF_MESSAGE_ONCE;
        v.nextthink = now + 0.3;
    }
    crate::entity::attach(eng, id, Box::new(msg));
}

impl GameEntity for EnvMessage {
    fn classname(&self) -> &'static str {
        "env_message"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.message = key_str(keys, "message").unwrap_or("").to_string();
        self.sound = key_str(keys, "messagesound").unwrap_or("").to_string();
        self.volume = key_str(keys, "messagevolume").map(atof).unwrap_or(10.0) / 10.0;
        precache_nonempty_sound(eng, &self.sound);
        self.used = false;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
        }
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
        let sf = eng.ent(id).map_or(0, |v| v.spawnflags);
        if sf & SF_MESSAGE_ONCE != 0 && self.used {
            return;
        }
        self.used = true;
        if !self.message.is_empty() {
            let dest = if sf & SF_MESSAGE_ALL != 0 {
                MsgDest::All
            } else if let Some(slot) = activator.and_then(|a| player_slot(g, eng, a)) {
                MsgDest::One(slot as u8)
            } else {
                MsgDest::All
            };
            messages::hud_text(eng, dest, &self.message);
        }
        if !self.sound.is_empty() {
            eng.emit_sound(
                id,
                CHAN_VOICE,
                &self.sound,
                self.volume.clamp(0.0, 1.0),
                ATTN_NORM,
                PITCH_NORM,
            );
        }
        use_targets(g, eng, id, activator, UseType::Toggle, 0.0);
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.think_use {
            // `SUB_CallUseToggle`: `Use(this, this, USE_TOGGLE, 0)`.
            self.use_(g, eng, id, Some(id), Some(id), UseType::Toggle, 0.0);
        }
    }

    fn restart(&mut self, _g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.used = false;
    }
}

/// Triggered blood burst emitter (`env_blood`, `CEnvBlood`).
#[derive(Default)]
pub(crate) struct EnvBlood {
    color: u8,
    amount: u8,
}

impl GameEntity for EnvBlood {
    fn classname(&self) -> &'static str {
        "env_blood"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.color = match atoi(key_str(keys, "color").unwrap_or("0")) {
            1 => 195, // yellow blood
            _ => 247, // red blood
        };
        self.amount = atoi(key_str(keys, "amount").unwrap_or("100")).clamp(1, 255) as u8;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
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
        _use_type: UseType,
        _value: f32,
    ) {
        let Some((origin, sf)) = eng.ent(id).map(|v| (v.origin, v.spawnflags)) else {
            return;
        };
        let te = if sf & SF_BLOOD_STREAM != 0 {
            tempent::blood_stream(origin, Vec3::Z, self.color, self.amount)
        } else {
            let spray = eng.model_index("sprites/bloodspray.spr").unwrap_or(0);
            let drop = eng.model_index("sprites/blood.spr").unwrap_or(0);
            tempent::blood_sprite(origin, spray, drop, self.color, (self.amount / 16).max(3))
        };
        eng.send_temp_entity(MsgDest::Pvs(origin), &te);
    }
}

/// Bubble volume emitter (`env_bubbles`, `CBubbling`): `Spawn` 0x10072c30, `KeyValue`
/// 0x10070b20, `Use` 0x10074900, `FizzThink` 0x10070860, `Precache` 0x100719d0 of retail
/// `mp.dll`. The bubbles are not a temp entity of their own: the client's `TE_FIZZ` makes them
/// rise inside the brush model named by the entity index.
#[derive(Default)]
pub(crate) struct EnvBubbles {
    /// `m_state`.
    state: bool,
    /// `m_density` (`atoi`; the message carries its low byte).
    density: i32,
    /// `m_frequency` (`atoi`).
    frequency: i32,
    /// `m_bubbleModel`.
    bubble_model: u16,
}

impl EnvBubbles {
    /// `FizzThink`'s next think delay: half a second above a frequency of 19, otherwise
    /// `2.5 - 0.1 * frequency`.
    fn fizz_delay(&self) -> f64 {
        if self.frequency > 19 {
            0.5
        } else {
            2.5 - f64::from(self.frequency) * 0.1
        }
    }
}

impl GameEntity for EnvBubbles {
    fn classname(&self) -> &'static str {
        "env_bubbles"
    }

    /// `CBubbling::Spawn`: the brush model, not solid, drawn at `renderamt` 0 with
    /// `kRenderTransTexture` (the engine skips a fully transparent model), the current's speed
    /// in `rendercolor` (the original's HACKHACK), and the first fizz two seconds in.
    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        // `CBubbling::KeyValue`: `density` and `frequency` are `atoi`, `current` is `pev->speed`.
        self.density = atoi(key_str(keys, "density").unwrap_or("0"));
        self.frequency = atoi(key_str(keys, "frequency").unwrap_or("0"));
        if let Some(current) = key_str(keys, "current")
            && let Some(v) = eng.ent_mut(id)
        {
            v.speed = atoi(current) as f32;
        }
        precache_nonempty_model(eng, "sprites/bubble.spr");
        self.bubble_model = eng.model_index("sprites/bubble.spr").unwrap_or(0);
        let now = eng.time();
        let model = eng.ent(id).map(|v| v.model.clone()).unwrap_or_default();
        if !model.is_empty() {
            eng.set_model(id, &model);
        }
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.renderamt = 0;
        v.rendermode = 2;
        let speed = v.speed.abs() as i32;
        v.rendercolor = [(speed >> 8) as u8, speed as u8, u8::from(v.speed < 0.0)];
        if v.spawnflags & SF_BUBBLES_STARTOFF == 0 {
            v.nextthink = now + 2.0;
            self.state = true;
        } else {
            self.state = false;
        }
        true
    }

    /// `CBubbling::Use`: `ShouldToggle` against `m_state`, then a fizz in a tenth of a second
    /// when on (a `USE_ON` on a running one included), no think when off.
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
        let toggles = match use_type {
            UseType::On => !self.state,
            UseType::Off => self.state,
            _ => true,
        };
        if toggles {
            self.state = !self.state;
        }
        let due = if self.state { eng.time() + 0.1 } else { 0.0 };
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    /// `CBubbling::FizzThink`: `TE_FIZZ` (entity index, bubble sprite, density) to the PAS of
    /// the brush's middle (`VecBModelOrigin`), then the next one.
    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.state {
            return;
        }
        let Some((absmin, absmax)) = eng.ent(id).map(|v| (v.absmin, v.absmax)) else {
            return;
        };
        let origin = absmin + (absmax - absmin) * 0.5;
        let te = tempent::fizz(id.index, self.bubble_model, self.density as u8);
        eng.send_temp_entity(MsgDest::Pas(origin), &te);
        let due = eng.time() + self.fizz_delay();
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }
}

/// Particle funnel (`env_funnel`, `CEnvFunnel`).
#[derive(Default)]
pub(crate) struct EnvFunnel;

impl GameEntity for EnvFunnel {
    fn classname(&self) -> &'static str {
        "env_funnel"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        precache_nonempty_model(eng, "sprites/flare6.spr");
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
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
        _use_type: UseType,
        _value: f32,
    ) {
        if let Some(origin) = eng.ent(id).map(|v| v.origin) {
            let sprite = eng.model_index("sprites/flare6.spr").unwrap_or(0);
            eng.send_temp_entity(
                MsgDest::Pvs(origin),
                &tempent::sprite(origin, sprite, 10, 255),
            );
        }
    }
}

/// Map fog controller (`env_fog`, `CFog`).
#[derive(Default)]
pub(crate) struct EnvFog {
    color: [u8; 3],
    density: f32,
    enabled: bool,
}

impl GameEntity for EnvFog {
    fn classname(&self) -> &'static str {
        "env_fog"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.color = key_str(keys, "rendercolor").map_or([128, 128, 128], parse_rgb);
        self.density = key_str(keys, "density").map(atof).unwrap_or(0.001);
        self.enabled = true;
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.effects |= EF_NODRAW;
        }
        true
    }

    fn use_(
        &mut self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        _id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        _value: f32,
    ) {
        self.enabled = match use_type {
            UseType::On => true,
            UseType::Off => false,
            _ => !self.enabled,
        };
        let density = if self.enabled { self.density } else { 0.0 };
        g.map_fog = if self.enabled {
            Some((self.color, self.density))
        } else {
            None
        };
        messages::fog(eng, MsgDest::All, self.color, density);
    }

    fn restart(&mut self, g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.enabled = true;
        g.map_fog = Some((self.color, self.density));
    }
}

/// Map weather marker (`env_rain`, `func_rain`, `env_snow`, `func_snow`).
pub(crate) struct EnvWeather {
    class: &'static str,
}

impl EnvWeather {
    pub(crate) fn new(class: &'static str) -> Self {
        Self { class }
    }
}

impl GameEntity for EnvWeather {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.effects |= EF_NODRAW;
        }
        true
    }
}

/// Map light (`light`, `light_spot`, `CLight`): static unnamed lights free their edict cleanly
/// just like GoldSrc `CLight::Spawn` so large BSPs stay well within `MAX_EDICTS`; switchable
/// named lights update engine `lightstyle` entries.
pub(crate) struct Light {
    class: &'static str,
    style: u8,
    pattern: String,
    start_off: bool,
    on: bool,
}

impl Light {
    pub(crate) fn new(class: &'static str) -> Self {
        Self {
            class,
            style: 0,
            pattern: "m".to_string(),
            start_off: false,
            on: true,
        }
    }
}

impl GameEntity for Light {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        let targetname = key_str(keys, "targetname")
            .map(str::to_string)
            .or_else(|| eng.ent(id).map(|v| v.targetname.clone()))
            .unwrap_or_default();
        if targetname.is_empty() {
            // Un-targeted static lights are pre-baked into BSP lightmaps.
            return false;
        }
        self.style = atoi(key_str(keys, "style").unwrap_or("0")).clamp(0, 63) as u8;
        self.pattern = key_str(keys, "pattern")
            .filter(|p| !p.is_empty())
            .unwrap_or("m")
            .to_string();
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        v.effects |= EF_NODRAW;
        self.start_off = v.spawnflags & SF_LIGHT_START_OFF != 0;
        self.on = !self.start_off;
        if self.style >= 32 {
            eng.light_style(self.style, if self.on { &self.pattern } else { "a" });
        }
        true
    }

    fn use_(
        &mut self,
        _g: &mut GameState,
        eng: &mut EngineApi<'_>,
        _id: EdictId,
        _activator: Option<EdictId>,
        _caller: Option<EdictId>,
        use_type: UseType,
        _value: f32,
    ) {
        self.on = match use_type {
            UseType::On => true,
            UseType::Off => false,
            _ => !self.on,
        };
        if self.style >= 32 {
            eng.light_style(self.style, if self.on { &self.pattern } else { "a" });
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, _id: EdictId) {
        self.on = !self.start_off;
        if self.style >= 32 {
            eng.light_style(self.style, if self.on { &self.pattern } else { "a" });
        }
    }
}

/// Directional sun light (`light_environment`, `CEnvLight`, `mp.dll` `KeyValue` `0x100823f0` &
/// `Spawn` `0x10082930`): populates `sv_skycolor_*` (4th `_light` brightness scalar + qrad curve)
/// and `sv_skyvec_*` from `pitch`/`angles`. Unnamed entities remove themselves on `Spawn`
/// (`0x100829f2`); named (`targetname != ""`) switchable entities survive and toggle lightstyle
/// like `CLight` (`0x10082a0f..0x10082a62`, `Restart` `0x10082830`).
pub(crate) struct LightEnvironment {
    light: Light,
}

impl Default for LightEnvironment {
    fn default() -> Self {
        Self {
            light: Light::new("light_environment"),
        }
    }
}

/// `CEnvLight::KeyValue("_light")`: `sscanf("%d %d %d %d")`; one number is grey, four scale the
/// colour by `v / 255`; then "qrad direct, ambient, and gamma adjustments, as well as engine
/// scaling": `pow(c / 114, 0.6) * 264` truncated to an `int` (a value a short `sscanf` left
/// unread counts as 0).
pub(crate) fn light_environment_sky_color(raw: &str) -> [i32; 3] {
    let mut nums = [0i32; 4];
    let mut count = 0;
    for token in raw.split_whitespace().take(4) {
        let digits = token.strip_prefix(['-', '+']).unwrap_or(token);
        if digits.is_empty() || !digits.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
            break;
        }
        nums[count] = atoi(token);
        count += 1;
    }
    let [mut r, mut g, mut b, v] = nums;
    if count == 1 {
        g = r;
        b = r;
    } else if count == 4 {
        let scale = f64::from(v) / 255.0;
        r = (f64::from(r) * scale) as i32;
        g = (f64::from(g) * scale) as i32;
        b = (f64::from(b) * scale) as i32;
    }
    let adjust = |c: i32| ((f64::from(c) / 114.0).powf(0.6) * 264.0) as i32;
    [adjust(r), adjust(g), adjust(b)]
}

impl GameEntity for LightEnvironment {
    fn classname(&self) -> &'static str {
        "light_environment"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        if let Some(raw) = key_str(keys, "_light") {
            let rgb = light_environment_sky_color(raw);
            eng.set_cvar("sv_skycolor_r", &rgb[0].to_string());
            eng.set_cvar("sv_skycolor_g", &rgb[1].to_string());
            eng.set_cvar("sv_skycolor_b", &rgb[2].to_string());
        }
        let angles = eng.ent(id).map_or(Vec3::ZERO, |v| v.angles);
        let pitch = key_str(keys, "pitch").map(atof).unwrap_or(angles.x);
        let yaw = angles.y;
        // `CEnvLight::Spawn` (`0x10082930`): `pev->angles.x = -pitch; UTIL_MakeVectors(pev->angles);`
        let (fwd, _, _) = cs_sim::pm::math::angle_vectors(Vec3::new(-pitch, yaw, 0.0));
        eng.set_cvar("sv_skyvec_x", &fwd.x.to_string());
        eng.set_cvar("sv_skyvec_y", &fwd.y.to_string());
        eng.set_cvar("sv_skyvec_z", &fwd.z.to_string());
        // `0x100829e9`: unnamed `light_environment` removes itself; named ones stay switchable
        // via `CLight::Spawn` / `Use` / `Restart`.
        self.light.spawn(eng, id, keys)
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
        self.light
            .use_(g, eng, id, activator, caller, use_type, value);
    }

    fn restart(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.light.restart(g, eng, id);
    }
}

/// Soda can dispenser (`env_beverage`, `CEnvBeverage`, retail mp.dll `Spawn` 0x10072d40, `Use`
/// 0x10074980). The map's `health` is the number of cans (10 when 0), `skin` the can skin (6:
/// a random one of the first six). `frags` is the latch: a can is out until a player takes it.
#[derive(Default)]
pub(crate) struct EnvBeverage {
    initial_health: f32,
    dispensed: Vec<EdictId>,
}

impl GameEntity for EnvBeverage {
    fn classname(&self) -> &'static str {
        "env_beverage"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        // `Precache`.
        precache_nonempty_model(eng, "models/can.mdl");
        precache_nonempty_sound(eng, "weapons/g_bounce3.wav");
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        if let Some(health) = key_str(keys, "health") {
            v.health = atof(health);
        }
        if let Some(skin) = key_str(keys, "skin") {
            v.skin = atoi(skin).clamp(0, i32::from(i16::MAX)) as i16;
        }
        v.solid = SOLID_NOT;
        v.effects = EF_NODRAW;
        v.frags = 0.0;
        if v.health == 0.0 {
            v.health = 10.0;
        }
        self.initial_health = v.health;
        self.dispensed.clear();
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
        let Some((origin, angles, skin, frags, health)) = eng
            .ent(id)
            .map(|v| (v.origin, v.angles, v.skin, v.frags, v.health))
        else {
            return;
        };
        if frags != 0.0 || health <= 0.0 {
            return;
        }
        if let Some(can) =
            crate::hl_items::create_class_entity(eng, "item_sodacan", origin, angles, Some(id))
        {
            let can_skin = if skin == 6 {
                g.random_range(0, 5) as i16
            } else {
                skin
            };
            if let Some(cv) = eng.ent_mut(can) {
                cv.skin = can_skin;
            }
            self.dispensed.push(can);
        }
        if let Some(v) = eng.ent_mut(id) {
            v.frags = 1.0;
            v.health -= 1.0;
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if let Some(v) = eng.ent_mut(id) {
            v.health = self.initial_health;
            v.frags = 0.0;
        }
        for can in self.dispensed.drain(..) {
            eng.remove_entity(can);
        }
    }
}

/// Artillery strike trigger volume (`func_mortar_field`, `CFuncMortarField`, retail mp.dll
/// `KeyValue` 0x100847c0, `Spawn` 0x10084bd0, `FieldUse` 0x10084490). Used, it plays
/// `weapons/mortar.wav` and makes `m_iCount` `monster_mortar` shells, each at the ground under
/// a random point of the field (or under the activator, or where the two controllers point)
/// spread by `m_flSpread`; the shells explode 2.5 s and later after the use. It does not fire
/// its targets. (The danger sound the first shell raises for the monsters is not made: the
/// game has no sound list for monsters.)
#[derive(Default)]
pub(crate) struct FuncMortarField {
    x_controller: String,
    y_controller: String,
    spread: f32,
    count: i32,
    control: i32,
}

impl GameEntity for FuncMortarField {
    fn classname(&self) -> &'static str {
        "func_mortar_field"
    }

    fn is_delay(&self) -> bool {
        true
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.x_controller = key_str(keys, "m_iszXController").unwrap_or("").to_string();
        self.y_controller = key_str(keys, "m_iszYController").unwrap_or("").to_string();
        self.spread = key_str(keys, "m_flSpread").map_or(0.0, atof);
        self.count = key_str(keys, "m_iCount").map_or(0, atoi);
        self.control = key_str(keys, "m_fControl").map_or(0, atoi);
        // `Precache`.
        precache_nonempty_sound(eng, "weapons/mortar.wav");
        precache_nonempty_sound(eng, "weapons/mortarhit.wav");
        precache_nonempty_model(eng, "sprites/lgtning.spr");
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.effects |= EF_NODRAW;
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
        _use_type: UseType,
        _value: f32,
    ) {
        use crate::bullets::random_float;
        let Some((mins, maxs)) = eng.ent(id).map(|v| (v.mins, v.maxs)) else {
            return;
        };
        // The point over the field the strike starts from: a random spot in the box (the box
        // of a brush entity is in world coordinates), `maxs.z` high.
        let rand_x = random_float(g, mins.x, maxs.x);
        let rand_y = random_float(g, mins.y, maxs.y);
        let size = maxs - mins;
        let (mut start_x, mut start_y) = (rand_x, rand_y);
        match self.control {
            // The strike follows the activator.
            1 => {
                if let Some(origin) = activator.and_then(|a| eng.ent(a)).map(|v| v.origin) {
                    start_x = origin.x;
                    start_y = origin.y;
                }
            }
            // Two momentary controllers pick the spot: `ideal_yaw` is their 0..1 position.
            2 => {
                let ratio = |eng: &EngineApi<'_>, name: &str| {
                    find_by_targetname(eng, None, name)
                        .and_then(|c| eng.ent(c))
                        .map(|c| c.ideal_yaw)
                };
                if let Some(r) = ratio(eng, &self.x_controller) {
                    start_x = r * size.x + mins.x;
                }
                if let Some(r) = ratio(eng, &self.y_controller) {
                    start_y = r * size.y + mins.y;
                }
            }
            _ => {}
        }
        let pitch = g.random_range(95, 124) as u8;
        eng.emit_sound(id, 2, "weapons/mortar.wav", 1.0, 0.0, pitch);
        let mut delay = 2.5_f32;
        let mut first_shell = true;
        for _ in 0..self.count.max(0) {
            let sx = start_x + random_float(g, -self.spread, self.spread);
            let sy = start_y + random_float(g, -self.spread, self.spread);
            let from = Vec3::new(sx, sy, maxs.z);
            let tr = eng.trace_line(
                from,
                from - Vec3::new(0.0, 0.0, 4096.0),
                MoveFilter::NoMonsters,
                Some(id),
            );
            if let Some(shell) = crate::hl_items::create_class_entity(
                eng,
                "monster_mortar",
                tr.trace.end_pos,
                Vec3::ZERO,
                activator,
            ) {
                let due = eng.time() + f64::from(delay);
                if let Some(v) = eng.ent_mut(shell) {
                    v.nextthink = due;
                }
            }
            // The first shell warns of where it will land (`bits_SOUND_DANGER`, 400, 0.3 s).
            if first_shell {
                first_shell = false;
                let now = eng.time();
                insert_sound(g, now, BITS_SOUND_DANGER, tr.trace.end_pos, 400, 0.3);
            }
            delay += random_float(g, 0.2, 0.5);
        }
    }
}

/// Ambient map sound emitter (`ambient_generic`, `CAmbientGeneric`).
#[derive(Default)]
pub(crate) struct AmbientGeneric {
    sample: String,
    volume: f32,
    vol_start: f32,
    current_vol: f32,
    pitch: i32,
    target_pitch: i32,
    current_pitch: f32,
    fade_in: f32,
    fade_out: f32,
    spin_up: f32,
    spin_down: f32,
    attenuation: f32,
    start_active: bool,
    looping: bool,
    active: bool,
    ramping: bool,
}

impl AmbientGeneric {
    fn step_ramp(&self) -> bool {
        self.fade_in > 0.0 || self.fade_out > 0.0 || self.spin_up > 0.0 || self.spin_down > 0.0
    }
}

impl GameEntity for AmbientGeneric {
    fn classname(&self) -> &'static str {
        "ambient_generic"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.sample = key_str(keys, "message").unwrap_or("").to_string();
        precache_nonempty_sound(eng, &self.sample);
        self.volume = (key_str(keys, "health").map(atof).unwrap_or(10.0) / 10.0).clamp(0.0, 1.0);
        self.vol_start =
            (key_str(keys, "volstart").map(atof).unwrap_or(0.0) / 10.0).clamp(0.0, 1.0);
        self.pitch = atoi(key_str(keys, "pitchstart").unwrap_or("100")).clamp(1, 255);
        self.target_pitch =
            atoi(key_str(keys, "pitch").unwrap_or(&self.pitch.to_string())).clamp(1, 255);
        self.fade_in = key_str(keys, "fadein").map(atof).unwrap_or(0.0).max(0.0);
        self.fade_out = key_str(keys, "fadeout").map(atof).unwrap_or(0.0).max(0.0);
        self.spin_up = key_str(keys, "spinup").map(atof).unwrap_or(0.0).max(0.0);
        self.spin_down = key_str(keys, "spindown").map(atof).unwrap_or(0.0).max(0.0);
        let origin = eng.ent(id).map_or(Vec3::ZERO, |v| v.origin);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        let sf = v.spawnflags;
        // `CAmbientGeneric::Spawn` (mp.dll 0x100adda0): everywhere 0, small radius (2) 2.0
        // (`ATTN_IDLE`), medium (4) and the default 1.25 (`ATTN_STATIC`), large (8) 0.8.
        self.attenuation = if sf & 1 != 0 {
            0.0
        } else if sf & 2 != 0 {
            2.0
        } else if sf & 4 != 0 || sf & 8 == 0 {
            1.25
        } else {
            0.8
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        v.effects |= EF_NODRAW;
        self.looping = sf & SF_AMBIENT_NOT_LOOPING == 0;
        self.start_active = sf & SF_AMBIENT_START_SILENT == 0 && self.looping;
        self.active = self.start_active;
        self.current_vol = if self.active {
            self.volume
        } else {
            self.vol_start
        };
        self.current_pitch = if self.active {
            self.target_pitch as f32
        } else {
            self.pitch as f32
        };
        self.ramping = false;
        if self.active && !self.sample.is_empty() {
            eng.emit_ambient_sound(
                id,
                origin,
                &self.sample,
                self.volume,
                self.attenuation,
                cs_proto48::messages::SND_FL_SPAWNING as i32,
                self.target_pitch,
            );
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
        if self.sample.is_empty() {
            return;
        }
        let origin = eng.ent(id).map_or(Vec3::ZERO, |v| v.origin);
        if !self.looping {
            eng.emit_ambient_sound(
                id,
                origin,
                &self.sample,
                self.volume,
                self.attenuation,
                0,
                self.target_pitch,
            );
            return;
        }
        self.active = match use_type {
            UseType::On => true,
            UseType::Off => false,
            _ => !self.active,
        };
        if self.active && self.fade_in > 0.0 {
            self.current_vol = self.vol_start.max(0.05);
            self.current_pitch = self.pitch as f32;
            self.ramping = true;
            eng.emit_ambient_sound(
                id,
                origin,
                &self.sample,
                self.current_vol,
                self.attenuation,
                0,
                self.current_pitch.round() as i32,
            );
            let due = eng.time() + 0.1;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = due;
            }
        } else if !self.active && (self.fade_out > 0.0 || self.spin_down > 0.0) {
            if self.current_vol <= 0.0 {
                self.current_vol = self.volume;
            }
            self.ramping = true;
            let due = eng.time() + 0.1;
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = due;
            }
        } else {
            self.ramping = false;
            self.current_vol = if self.active { self.volume } else { 0.0 };
            self.current_pitch = if self.active {
                self.target_pitch as f32
            } else {
                self.pitch as f32
            };
            let flags = if self.active { 0 } else { SND_FL_STOP as i32 };
            let pitch = if self.active {
                self.target_pitch
            } else {
                self.pitch
            };
            eng.emit_ambient_sound(
                id,
                origin,
                &self.sample,
                self.volume,
                self.attenuation,
                flags,
                pitch,
            );
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.ramping || !self.step_ramp() || self.sample.is_empty() {
            self.ramping = false;
            return;
        }
        let origin = eng.ent(id).map_or(Vec3::ZERO, |v| v.origin);
        let dt = 0.1_f32;
        if self.active {
            let vol_rate = if self.fade_in > 0.0 {
                (self.fade_in / 100.0) * dt
            } else {
                self.volume
            };
            let pitch_rate = if self.spin_up > 0.0 {
                self.spin_up * dt
            } else {
                255.0
            };
            self.current_vol = (self.current_vol + vol_rate).min(self.volume);
            let target_p = self.target_pitch as f32;
            if self.current_pitch < target_p {
                self.current_pitch = (self.current_pitch + pitch_rate).min(target_p);
            } else {
                self.current_pitch = (self.current_pitch - pitch_rate).max(target_p);
            }
            eng.emit_ambient_sound(
                id,
                origin,
                &self.sample,
                self.current_vol,
                self.attenuation,
                (SND_FL_CHANGE_VOL | SND_FL_CHANGE_PITCH) as i32,
                self.current_pitch.round().clamp(1.0, 255.0) as i32,
            );
            if (self.current_vol - self.volume).abs() <= 0.001
                && (self.current_pitch - target_p).abs() <= 0.5
            {
                self.ramping = false;
                return;
            }
        } else {
            let vol_rate = if self.fade_out > 0.0 {
                (self.fade_out / 100.0) * dt
            } else {
                self.volume
            };
            let pitch_rate = if self.spin_down > 0.0 {
                self.spin_down * dt
            } else {
                0.0
            };
            self.current_vol = (self.current_vol - vol_rate).max(0.0);
            self.current_pitch = (self.current_pitch - pitch_rate).max(self.pitch as f32);
            if self.current_vol <= 0.001 {
                self.ramping = false;
                eng.emit_ambient_sound(
                    id,
                    origin,
                    &self.sample,
                    0.0,
                    self.attenuation,
                    SND_FL_STOP as i32,
                    self.pitch,
                );
                return;
            }
            eng.emit_ambient_sound(
                id,
                origin,
                &self.sample,
                self.current_vol,
                self.attenuation,
                (SND_FL_CHANGE_VOL | SND_FL_CHANGE_PITCH) as i32,
                self.current_pitch.round().clamp(1.0, 255.0) as i32,
            );
        }
        let due = eng.time() + f64::from(dt);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    fn restart(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        self.active = self.start_active;
        self.ramping = false;
        self.current_vol = if self.active {
            self.volume
        } else {
            self.vol_start
        };
        self.current_pitch = if self.active {
            self.target_pitch as f32
        } else {
            self.pitch as f32
        };
        if !self.sample.is_empty() {
            let origin = eng.ent(id).map_or(Vec3::ZERO, |v| v.origin);
            let flags = if self.active { 0 } else { SND_FL_STOP as i32 };
            let pitch = if self.active {
                self.target_pitch
            } else {
                self.pitch
            };
            eng.emit_ambient_sound(
                id,
                origin,
                &self.sample,
                self.volume,
                self.attenuation,
                flags,
                pitch,
            );
        }
    }
}

/// A stand-in for `RANDOM_FLOAT(0, max)` at spawn time, where the game has no generator at hand:
/// a fixed spread over the edict number (what matters is that neighbours do not think together).
pub(crate) fn spawn_jitter(id: EdictId, max: f32) -> f64 {
    let h = u32::from(id.index).wrapping_mul(2_654_435_761) >> 8;
    f64::from(max) * f64::from(h & 0xFFFF) / 65536.0
}

/// `PF_newcheckclient` (ReHLDS `pr_cmds.cpp`): the next client after edict `check` that is in
/// the game, alive and targetable (the same one again when there is no other).
fn new_check_client(g: &GameState, eng: &EngineApi<'_>, check: usize) -> usize {
    let max = usize::from(eng.max_clients());
    let check = check.clamp(1, max);
    let mut i = if check == max { 1 } else { check + 1 };
    loop {
        if i == max + 1 {
            i = 1;
        }
        if i == check {
            return i;
        }
        let slot = i - 1;
        let alive = g.players.get(slot).is_some_and(Option::is_some)
            && eng
                .ent(eng.client_edict(slot as u8))
                .is_some_and(|v| v.health > 0.0 && v.flags & cs_engine::consts::FL_NOTARGET == 0);
        if alive {
            return i;
        }
        i += 1;
    }
}

/// `FIND_CLIENT_IN_PVS(edict)` (`PF_FindClientInPvs`): every 0.1 s of server time the engine
/// moves on to the next client; that client is returned when it is alive and its eyes are in the
/// potentially visible set of `id`'s.
pub(crate) fn find_client_in_pvs(
    g: &mut GameState,
    eng: &EngineApi<'_>,
    id: EdictId,
) -> Option<usize> {
    let now = eng.time();
    if now - g.client_check.1 >= 0.1 {
        g.client_check.0 = new_check_client(g, eng, g.client_check.0);
        g.client_check.1 = now;
    }
    let slot = g.client_check.0.checked_sub(1)?;
    g.players.get(slot)?.as_ref()?;
    let client = eng.ent(eng.client_edict(slot as u8))?;
    if client.health <= 0.0 {
        return None;
    }
    let me = eng.ent(id)?;
    eng.point_in_pvs_of(me.origin + me.view_ofs, client.origin + client.view_ofs)
        .then_some(slot)
}

/// Per-player room sound zone (`env_sound`, `CEnvSound`, `mp.dll` Think 0x100aeac0,
/// `FEnvSoundInRange` 0x100ac370): in a `radius` with a clear line of sight the player's DSP
/// room type becomes `roomtype`; the nearest zone wins per player.
pub(crate) struct EnvSound {
    radius: f32,
    room_type: f32,
}

impl Default for EnvSound {
    fn default() -> Self {
        Self {
            radius: 0.0,
            room_type: 0.0,
        }
    }
}

impl EnvSound {
    /// `FEnvSoundInRange(pev, pevTarget, &range)`: the range when the line of sight from this
    /// zone to the target's eyes is free and no longer than the radius.
    fn in_range(&self, eng: &EngineApi<'_>, id: EdictId, target: EdictId) -> Option<f32> {
        let me = eng.ent(id)?;
        let spot1 = me.origin + me.view_ofs;
        let t = eng.ent(target)?;
        let spot2 = t.origin + t.view_ofs;
        let tr = eng.trace_line(spot1, spot2, MoveFilter::NoMonsters, None);
        // "check if line of sight crosses water boundary, or is blocked"
        if eng.line_crosses_open_and_water(spot1, spot2) || tr.trace.fraction != 1.0 {
            return None;
        }
        let range = (tr.trace.end_pos - spot1).length();
        (range <= self.radius).then_some(range)
    }
}

impl GameEntity for EnvSound {
    fn classname(&self) -> &'static str {
        "env_sound"
    }

    /// `CEnvSound::KeyValue` (`radius`, `roomtype`, both `atof`) and `Spawn`: the first think
    /// comes after `RANDOM_FLOAT(0, 0.5)`.
    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.radius = key_str(keys, "radius").map(atof).unwrap_or(0.0);
        self.room_type = key_str(keys, "roomtype").map(atof).unwrap_or(0.0);
        let now = eng.time();
        let delay = spawn_jitter(id, 0.5);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + delay;
        }
        true
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        let next = self.think_player(g, eng, id);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + next;
        }
    }
}

impl EnvSound {
    /// The body of `CEnvSound::Think`; returns the delay to the next think: 0.25 s while a
    /// client is near, 0.75 s when none is in the PVS or the current one left the range.
    fn think_player(&self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) -> f64 {
        // "no player in pvs of sound entity, slow it down"
        let Some(slot) = find_client_in_pvs(g, eng, id) else {
            return 0.75;
        };
        let player_ent = eng.client_edict(slot as u8);
        let (last, roomtype, range) = {
            let Some(p) = g.players[slot].as_ref() else {
                return 0.75;
            };
            (p.snd_last, p.snd_roomtype, p.snd_range)
        };
        // Is this the sound entity currently affecting the player?
        let last_is_valid = last.is_some_and(|l| eng.ent(l).is_some());
        if last_is_valid && last == Some(id) {
            if roomtype != 0.0 && range != 0.0 {
                // "we're looking at a valid sound entity affecting player, check to make sure
                // it's still valid"
                match self.in_range(eng, id, player_ent) {
                    Some(new_range) => {
                        if let Some(p) = g.players[slot].as_mut() {
                            p.snd_range = new_range;
                        }
                        return 0.25;
                    }
                    None => {
                        if let Some(p) = g.players[slot].as_mut() {
                            p.snd_range = 0.0;
                            p.snd_roomtype = 0.0;
                        }
                    }
                }
            }
            return 0.75;
        }
        // Not the current one: take over when it is closer, or nothing sets the room.
        if let Some(new_range) = self.in_range(eng, id, player_ent)
            && (range > new_range || range == 0.0)
        {
            if let Some(p) = g.players[slot].as_mut() {
                p.snd_last = Some(id);
                p.snd_roomtype = self.room_type;
                p.snd_range = new_range;
            }
            let [lo, hi] = (self.room_type as i32 as i16 as u16).to_le_bytes();
            eng.send(MsgDest::One(slot as u8), &[svc::ROOMTYPE, lo, hi]);
        }
        0.25
    }
}

/// Periodic announcement / intercom speaker (`speaker`, `CSpeaker`).
#[derive(Default)]
pub(crate) struct Speaker {
    message: String,
    volume: f32,
    start_active: bool,
    active: bool,
}

impl GameEntity for Speaker {
    fn classname(&self) -> &'static str {
        "speaker"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        self.message = key_str(keys, "message").unwrap_or("").to_string();
        precache_nonempty_sound(eng, &self.message);
        self.volume = (key_str(keys, "health").map(atof).unwrap_or(5.0) / 10.0).clamp(0.0, 1.0);
        let now = eng.time();
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        v.effects |= EF_NODRAW;
        self.start_active = v.spawnflags & SF_SPEAKER_START_SILENT == 0;
        self.active = self.start_active;
        if self.active && !self.message.is_empty() {
            v.nextthink = now + 5.0;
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
        let due = if self.active { eng.time() + 0.1 } else { 0.0 };
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if !self.active || self.message.is_empty() {
            return;
        }
        eng.emit_sound(id, CHAN_STATIC, &self.message, self.volume, 0.3, PITCH_NORM);
        let due = eng.time() + 15.0;
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = due;
        }
    }

    fn restart(&mut self, _g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        self.active = self.start_active;
    }
}

/// `bits_SOUND_DANGER` (`soundent.h`): something that will hurt is about to land there.
pub(crate) const BITS_SOUND_DANGER: i32 = 1 << 5;
/// `CSoundEnt::MAX_WORLD_SOUNDS`-sized pool of live sounds.
const MAX_WORLD_SOUNDS: usize = 64;

/// `CSoundEnt::InsertSound(iType, vecOrigin, iVolume, flDuration)`: a sound the world lists until
/// `duration` seconds have passed (a full pool drops it, as the original's empty free list does).
pub(crate) fn insert_sound(
    g: &mut GameState,
    now: f64,
    kind: i32,
    origin: Vec3,
    volume: i32,
    duration: f32,
) {
    if g.world_sounds.len() >= MAX_WORLD_SOUNDS {
        return;
    }
    g.world_sounds
        .push((origin, kind, now + f64::from(duration), volume));
}

/// World sound queue manager (`soundent`, `CSoundEnt`).
pub(crate) struct SoundEnt;

impl GameEntity for SoundEnt {
    fn classname(&self) -> &'static str {
        "soundent"
    }

    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, _keys: &[(String, String)]) -> bool {
        let now = eng.time();
        if let Some(v) = eng.ent_mut(id) {
            v.solid = SOLID_NOT;
            v.movetype = MOVETYPE_NONE;
            v.effects |= EF_NODRAW;
            v.nextthink = now + 0.3;
        }
        true
    }

    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        g.world_sounds.retain(|&(_, _, expiry, _)| expiry > now);
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + 0.3;
        }
    }

    fn restart(&mut self, g: &mut GameState, _eng: &mut EngineApi<'_>, _id: EdictId) {
        g.world_sounds.clear();
    }
}
