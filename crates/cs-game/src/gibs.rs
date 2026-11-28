//! `CGib` (the `gib` entity the shooters throw) and `CGibShooter` / `CEnvShooter`
//! (`gibshooter`, `env_shooter`, `env_debris`), read from retail `mp.dll`: `CGib::Spawn`
//! 0x1006c0c0, `WaitTillLand` 0x1006d440, `BounceGibTouch` 0x10069180, `SUB_StartFadeOut`
//! 0x1006c040, `SUB_FadeOut` 0x1006bfc0, `CEnvShooter::CreateGib` 0x10070400, `ShootThink`
//! 0x10072710, `CGibShooter::Spawn` 0x10072e10, `Use` 0x10074b90, `KeyValue` 0x10070c40.

use cs_engine::consts::{FL_ONGROUND, MOVETYPE_BOUNCE, MOVETYPE_NONE, SOLID_NOT, SOLID_SLIDEBOX};
use cs_engine::{EdictId, EngineApi, MoveFilter};
use glam::Vec3;

use crate::GameState;
use crate::bullets::random_float;
use crate::entity::{GameEntity, UseType, attach};
use crate::menus::atoi;
use crate::player::{EF_NODRAW, PITCH_NORM};
use crate::world::{atof, set_movedir};

/// `matNone`.
const MAT_NONE: i32 = 9;
/// `BLOOD_COLOR_RED` is 247; `DONT_BLEED` is -1.
const BLOOD_COLOR_RED: i32 = 247;
const DONT_BLEED: i32 = -1;
const CHAN_BODY: u8 = 4;
/// `kRenderTransTexture`.
const RENDER_TRANS_TEXTURE: u8 = 2;
/// `SF_GIBSHOOTER_REPEATABLE`.
const SF_GIBSHOOTER_REPEATABLE: u32 = 1 << 0;

fn key_str<'a>(keys: &'a [(String, String)], name: &str) -> Option<&'a str> {
    keys.iter()
        .rev()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// The think function a gib has (`SetThink`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GibThink {
    WaitTillLand,
    StartFadeOut,
    FadeOut,
    Remove,
}

/// `CGib`: a bouncing chunk that lands, waits `m_lifeTime`, fades out and goes.
pub(crate) struct Gib {
    think: GibThink,
    /// `m_bloodColor`.
    blood_color: i32,
    /// `m_cBloodDecals`.
    blood_decals: i32,
    /// `m_material`.
    material: i32,
    /// `m_lifeTime`.
    life_time: f32,
}

/// `CBaseEntity::IsInWorld`: the origin within 4096 of the centre, no speed of 2000 or more.
fn is_in_world(eng: &EngineApi<'_>, id: EdictId) -> bool {
    eng.ent(id).is_some_and(|v| {
        v.origin.abs().max_element() < 4096.0 && v.velocity.abs().max_element() < 2000.0
    })
}

impl GameEntity for Gib {
    fn classname(&self) -> &'static str {
        "gib"
    }

    /// `CGib::WaitTillLand`, `SUB_StartFadeOut`, `SUB_FadeOut` and `SUB_Remove`, by the
    /// current think.
    fn think(&mut self, _g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        let now = eng.time();
        match self.think {
            GibThink::WaitTillLand => {
                if !is_in_world(eng, id) {
                    eng.remove_entity(id);
                    return;
                }
                let at_rest = eng.ent(id).is_some_and(|v| v.velocity == Vec3::ZERO);
                if at_rest {
                    // A bleeding gib also makes a `bits_SOUND_MEAT` sound for the monsters
                    // here (this game has no sound list for them).
                    self.think = GibThink::StartFadeOut;
                    let life = f64::from(self.life_time);
                    if let Some(v) = eng.ent_mut(id) {
                        v.nextthink = now + life;
                    }
                } else if let Some(v) = eng.ent_mut(id) {
                    v.nextthink = now + 0.5;
                }
            }
            GibThink::StartFadeOut => {
                if let Some(v) = eng.ent_mut(id) {
                    if v.rendermode == 0 {
                        v.renderamt = 255;
                        v.rendermode = RENDER_TRANS_TEXTURE;
                    }
                    v.solid = SOLID_NOT;
                    v.avelocity = Vec3::ZERO;
                    v.nextthink = now + 0.1;
                }
                self.think = GibThink::FadeOut;
            }
            GibThink::FadeOut => {
                let amt = eng.ent(id).map_or(0, |v| v.renderamt);
                if let Some(v) = eng.ent_mut(id) {
                    if amt <= 7 {
                        v.renderamt = 0;
                        v.nextthink = now + 0.2;
                        self.think = GibThink::Remove;
                    } else {
                        v.renderamt = amt - 7;
                        v.nextthink = now + 0.1;
                    }
                }
            }
            GibThink::Remove => eng.remove_entity(id),
        }
    }

    /// `CGib::BounceGibTouch`.
    fn touch(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId, _other: EdictId) {
        let Some(v) = eng.ent(id) else {
            return;
        };
        if v.flags & FL_ONGROUND != 0 {
            if let Some(v) = eng.ent_mut(id) {
                v.velocity *= 0.9;
                v.angles.x = 0.0;
                v.angles.z = 0.0;
                v.avelocity.x = 0.0;
                v.avelocity.z = 0.0;
            }
            return;
        }
        let (origin, zvel) = (v.origin, v.velocity.z);
        if self.blood_decals > 0 && self.blood_color != DONT_BLEED {
            let start = origin + Vec3::new(0.0, 0.0, 8.0);
            let tr = eng.trace_line(
                start,
                start + Vec3::new(0.0, 0.0, -24.0),
                MoveFilter::NoMonsters,
                None,
            );
            crate::bullets::blood_decal_trace(g, eng, &tr);
            self.blood_decals -= 1;
        }
        if self.material != MAT_NONE && g.random_range(0, 2) == 0 {
            // `CBreakable::MaterialSoundRandom(edict(), m_material, volume)`.
            let volume = (zvel.abs() / 450.0).min(1.0) * 0.8;
            let sounds = crate::breakables::material_hit_sounds(self.material);
            if !sounds.is_empty() {
                let pick = g.random_range(0, sounds.len() as i32 - 1) as usize;
                eng.emit_sound(id, CHAN_BODY, sounds[pick], volume, 1.0, PITCH_NORM);
            }
        }
    }
}

/// `CGib::Spawn(model)`: the gib entity, not thrown yet.
fn spawn_gib(eng: &mut EngineApi<'_>, model: &str) -> Option<(EdictId, Gib)> {
    let id = eng.create_entity("gib")?;
    let now = eng.time();
    if let Some(v) = eng.ent_mut(id) {
        v.movetype = MOVETYPE_BOUNCE;
        v.friction = 0.55; // "deading the bounce a bit"
        v.renderamt = 255;
        v.rendermode = 0;
        v.renderfx = 0;
        v.solid = SOLID_SLIDEBOX;
        v.classname = "gib".to_string();
    }
    eng.set_model(id, model);
    eng.set_size(id, Vec3::ZERO, Vec3::ZERO);
    if let Some(v) = eng.ent_mut(id) {
        v.nextthink = now + 4.0;
    }
    Some((
        id,
        Gib {
            think: GibThink::WaitTillLand,
            blood_color: 0,
            blood_decals: 5,
            material: MAT_NONE,
            life_time: 25.0,
        },
    ))
}

/// `gibshooter` (`CGibShooter`, human gibs) and `env_shooter` / `env_debris` (`CEnvShooter`,
/// the mapper's model): throws `m_iGibs` gibs, one per `delay`, when used.
pub(crate) struct GibShooter {
    class: &'static str,
    /// `m_iGibs`: what is left to throw; `m_iGibCapacity` is what a repeating shooter starts
    /// over with.
    gibs: i32,
    capacity: i32,
    /// `m_iGibMaterial` (`shootsounds`).
    material: i32,
    /// `m_iGibModelIndex`.
    model_index: u16,
    velocity: f32,
    variance: f32,
    life: f32,
    delay: f32,
    /// `pev->model`: the `shootmodel` of an `env_shooter`.
    model: String,
    thinking: bool,
    removing: bool,
    /// `gpGlobals->v_forward`, `v_right`, `v_up` as `SetMovedir`'s `UTIL_MakeVectors` left them
    /// (the globals are shared; the shooter's own are taken when it spawns).
    basis: [Vec3; 3],
}

impl GibShooter {
    pub(crate) fn new(class: &'static str) -> Self {
        Self {
            class,
            gibs: 0,
            capacity: 0,
            material: MAT_NONE,
            model_index: 0,
            velocity: 0.0,
            variance: 0.0,
            life: 0.0,
            delay: 0.0,
            model: String::new(),
            thinking: false,
            removing: false,
            basis: [Vec3::X, -Vec3::Y, Vec3::Z],
        }
    }

    fn is_env_shooter(&self) -> bool {
        self.class != "gibshooter"
    }

    /// `CreateGib` of the class: `CGibShooter::CreateGib` (human gibs, red blood, none when
    /// `violence_hgibs` is 0) or `CEnvShooter::CreateGib` (the mapper's model, nothing bleeds,
    /// render fields, scale and skin of the shooter).
    fn create_gib(
        &self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        id: EdictId,
        origin: Vec3,
        dir: Vec3,
    ) -> Option<EdictId> {
        let body = eng.ent(id).map_or(0, |v| i32::from(v.body));
        if !self.is_env_shooter() {
            if !crate::bullets::show_gibs(eng, true) {
                return None;
            }
            let (gib_id, mut gib) = spawn_gib(eng, "models/hgibs.mdl")?;
            gib.blood_color = BLOOD_COLOR_RED;
            let pick = if body > 1 {
                g.random_range(1, body - 1)
            } else {
                1
            };
            if let Some(v) = eng.ent_mut(gib_id) {
                v.body = pick.clamp(0, 255) as u8;
            }
            self.throw(g, eng, gib_id, &mut gib, origin, dir);
            attach(eng, gib_id, Box::new(gib));
            return Some(gib_id);
        }
        let (gib_id, mut gib) = spawn_gib(eng, &self.model)?;
        let pick = if body > 1 {
            g.random_range(0, body - 1)
        } else {
            0
        };
        let src = eng.ent(id)?;
        let (rendermode, renderamt, rendercolor, renderfx, scale, skin) = (
            src.rendermode,
            src.renderamt,
            src.rendercolor,
            src.renderfx,
            src.scale,
            src.skin,
        );
        if let Some(v) = eng.ent_mut(gib_id) {
            v.body = pick.clamp(0, 255) as u8;
            v.rendermode = rendermode;
            v.renderamt = renderamt;
            v.rendercolor = rendercolor;
            v.renderfx = renderfx;
            v.scale = scale;
            v.skin = skin;
        }
        gib.blood_color = DONT_BLEED;
        gib.material = self.material;
        self.throw(g, eng, gib_id, &mut gib, origin, dir);
        attach(eng, gib_id, Box::new(gib));
        Some(gib_id)
    }

    /// The rest of `ShootThink` for the new gib: where it starts, how fast and spinning it
    /// goes, and `m_lifeTime` (`m_flGibLife` +/- 5 %; a gib whose first think comes later than
    /// that is made to think when its life is up, with `m_lifeTime` 0).
    fn throw(
        &self,
        g: &mut GameState,
        eng: &mut EngineApi<'_>,
        gib_id: EdictId,
        gib: &mut Gib,
        origin: Vec3,
        dir: Vec3,
    ) {
        let now = eng.time();
        let avelocity = Vec3::new(
            random_float(g, 100.0, 200.0),
            random_float(g, 100.0, 300.0),
            0.0,
        );
        let life_time = random_float(g, 0.95, 1.05) * self.life;
        gib.life_time = life_time;
        let think_in = eng.ent(gib_id).map_or(0.0, |v| (v.nextthink - now) as f32);
        if let Some(v) = eng.ent_mut(gib_id) {
            v.velocity = dir * self.velocity;
            v.avelocity = avelocity;
            if think_in > life_time {
                v.nextthink = now + f64::from(life_time);
                gib.life_time = 0.0;
            }
        }
        eng.set_origin(gib_id, origin);
    }
}

impl GameEntity for GibShooter {
    fn classname(&self) -> &'static str {
        self.class
    }

    fn is_delay(&self) -> bool {
        true
    }

    /// `CGibShooter::KeyValue` / `CEnvShooter::KeyValue`.
    fn spawn(&mut self, eng: &mut EngineApi<'_>, id: EdictId, keys: &[(String, String)]) -> bool {
        if let Some(v) = key_str(keys, "m_iGibs") {
            self.gibs = atoi(v);
            self.capacity = self.gibs;
        }
        self.velocity = key_str(keys, "m_flVelocity").map(atof).unwrap_or(0.0);
        self.variance = key_str(keys, "m_flVariance").map(atof).unwrap_or(0.0);
        self.life = key_str(keys, "m_flGibLife").map(atof).unwrap_or(0.0);
        self.delay = key_str(keys, "delay").map(atof).unwrap_or(0.0);
        if self.is_env_shooter() {
            if let Some(model) = key_str(keys, "shootmodel") {
                self.model = model.to_string();
            }
            // `shootsounds` + 1: 0 glass, 1 wood, 2 metal, 3 flesh, 4 rocks; anything else none.
            self.material = match key_str(keys, "shootsounds").map(|v| atoi(v) + 1) {
                Some(1) => 0,
                Some(2) => 1,
                Some(3) => 2,
                Some(4) => 3,
                Some(5) => 8,
                Some(_) => MAT_NONE,
                None => self.material,
            };
        }
        // `Precache`.
        let model = if self.is_env_shooter() {
            self.model.clone()
        } else if eng.cvar_f32("sv_language") == 1.0 {
            // `CGibShooter::Precache` (mp.dll `0x10071A70`): German gibs, under a name that
            // `CWorld::Precache` (`germangibs.mdl`) does not use and no install has.
            "models/germanygibs.mdl".to_string()
        } else {
            "models/hgibs.mdl".to_string()
        };
        self.model_index = if model.is_empty() {
            0
        } else {
            eng.precache_model(&model).unwrap_or(0)
        };
        if self.is_env_shooter() {
            for sound in crate::breakables::material_hit_sounds(self.material) {
                let _ = eng.precache_sound(sound);
            }
        }
        // `Spawn`.
        if self.delay == 0.0 {
            self.delay = 0.1;
        }
        if self.life == 0.0 {
            self.life = 25.0;
        }
        let frames = eng.model_frames(self.model_index);
        let Some(v) = eng.ent_mut(id) else {
            return false;
        };
        v.solid = SOLID_NOT;
        v.movetype = MOVETYPE_NONE;
        v.effects = EF_NODRAW;
        let angles = v.angles;
        set_movedir(v);
        if angles.y != -1.0 && angles.y != -2.0 {
            let (fwd, right, up) = cs_sim::pm::math::angle_vectors(angles);
            self.basis = [fwd, right, up];
        }
        v.body = frames.min(255) as u8;
        if self.is_env_shooter() {
            v.model = self.model.clone();
        }
        true
    }

    /// `CGibShooter::Use`: start shooting, now (whatever the use type).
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
        self.thinking = true;
        self.removing = false;
        let now = eng.time();
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now;
        }
    }

    /// `CGibShooter::ShootThink`.
    fn think(&mut self, g: &mut GameState, eng: &mut EngineApi<'_>, id: EdictId) {
        if self.removing {
            eng.remove_entity(id);
            return;
        }
        if !self.thinking {
            return;
        }
        let now = eng.time();
        let Some((origin, movedir, spawnflags)) =
            eng.ent(id).map(|v| (v.origin, v.movedir, v.spawnflags))
        else {
            return;
        };
        if let Some(v) = eng.ent_mut(id) {
            v.nextthink = now + f64::from(self.delay);
        }
        let [forward, right, up] = self.basis;
        let mut dir = movedir;
        dir += right * random_float(g, -1.0, 1.0) * self.variance;
        dir += forward * random_float(g, -1.0, 1.0) * self.variance;
        dir += up * random_float(g, -1.0, 1.0) * self.variance;
        let len = dir.length();
        dir = if len == 0.0 { Vec3::ZERO } else { dir / len };
        let _ = self.create_gib(g, eng, id, origin, dir);
        self.gibs -= 1;
        if self.gibs <= 0 {
            if spawnflags & SF_GIBSHOOTER_REPEATABLE != 0 {
                self.gibs = self.capacity;
                self.thinking = false;
            } else {
                self.removing = true;
            }
            if let Some(v) = eng.ent_mut(id) {
                v.nextthink = now;
            }
        }
    }
}
