//! Renderer-facing scene API: entities keyed by precache model index, independent of any game's own
//! state. Everything in this file is pure (no GPU), so the scene build is testable
//! headless.
//!
//! The client core hands the shell a list of [`RenderEntity`] (one per visible edict or tempent)
//! plus the precache model name list. [`ModelRegistry`] maps a `modelindex` to what has to be drawn
//! (`*N` brush submodel of the world BSP, `.mdl` studio model, `.spr` sprite), and
//! [`build_draw_lists`] turns the entity list into sorted draw lists for the three renderers.
//!
//! Behaviour sources (GPL-3-or-later, Xash3D FWGS, read 2026-11-23, files in
//! `scratchpad\p3src\xash_r`): `ref/gl/gl_rmain.c` (`R_AddEntity`, `R_DrawEntitiesOnList`,
//! `R_RotateForEntity`, `CL_FxBlend`), `ref/gl/gl_rsurf.c` (`R_SetRenderMode`,
//! `R_DrawBrushModel`), `ref/gl/gl_sprite.c` (`R_DrawSpriteModel`, `R_SpriteGlowBlend`).
//! The Valve HLSDK is read-for-behaviour only and nothing is ported from it.

use std::collections::HashMap;

use cs_assets::spr::SpriteType;
use cs_pm::collision::{Hull, WorldCollision};
use glam::{Mat4, Vec3, Vec4};

/// `EF_NODRAW` effect bit (`ReHLDS rehlds/common/const.h:138`).
pub const EF_NODRAW: u32 = 128;

/// GoldSrc `SOLID_*` types (`ReHLDS rehlds/common/const.h`).
pub const SOLID_NOT: i32 = 0;
pub const SOLID_TRIGGER: i32 = 1;
pub const SOLID_BBOX: i32 = 2;
pub const SOLID_SLIDEBOX: i32 = 3;
/// `SOLID_BSP` solid type (`ReHLDS rehlds/common/const.h`): opaque brush submodel collider.
pub const SOLID_BSP: i32 = 4;

/// `kRenderFx*` values (`const.h` of the Xash3D FWGS common headers, lines 698-720, read
/// 2026-11-23).
pub const RENDERFX_NONE: u8 = 0;
pub const RENDERFX_PULSE_SLOW: u8 = 1;
pub const RENDERFX_PULSE_FAST: u8 = 2;
pub const RENDERFX_PULSE_SLOW_WIDE: u8 = 3;
pub const RENDERFX_PULSE_FAST_WIDE: u8 = 4;
#[allow(dead_code)]
pub const RENDERFX_FADE_SLOW: u8 = 5;
#[allow(dead_code)]
pub const RENDERFX_FADE_FAST: u8 = 6;
#[allow(dead_code)]
pub const RENDERFX_SOLID_SLOW: u8 = 7;
#[allow(dead_code)]
pub const RENDERFX_SOLID_FAST: u8 = 8;
pub const RENDERFX_STROBE_SLOW: u8 = 9;
pub const RENDERFX_STROBE_FAST: u8 = 10;
pub const RENDERFX_STROBE_FASTER: u8 = 11;
pub const RENDERFX_FLICKER_SLOW: u8 = 12;
pub const RENDERFX_FLICKER_FAST: u8 = 13;
pub const RENDERFX_NO_DISSIPATION: u8 = 14;
pub const RENDERFX_DISTORT: u8 = 15;
pub const RENDERFX_HOLOGRAM: u8 = 16;
pub const RENDERFX_DEAD_PLAYER: u8 = 17;
pub const RENDERFX_EXPLODE: u8 = 18;
pub const RENDERFX_GLOW_SHELL: u8 = 19;
pub const RENDERFX_CLAMP_MIN_SCALE: u8 = 20;
pub const RENDERFX_LIGHT_MULTIPLIER: u8 = 21;

/// GoldSrc `kRender*` entity render modes (`entity_state_t::rendermode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntRenderMode {
    Normal = 0,
    TransColor = 1,
    TransTexture = 2,
    Glow = 3,
    TransAlpha = 4,
    TransAdd = 5,
}

impl EntRenderMode {
    /// Unknown values behave like `kRenderNormal`'s fall-through in the engine's `default:` arms;
    /// here they map to `Normal`.
    pub fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::TransColor,
            2 => Self::TransTexture,
            3 => Self::Glow,
            4 => Self::TransAlpha,
            5 => Self::TransAdd,
            _ => Self::Normal,
        }
    }

    /// `R_ModelOpaque`: only `kRenderNormal` (`ref/gl/gl_local.h:76`, read 2026-11-23).
    pub fn is_opaque(self) -> bool {
        self == Self::Normal
    }
}

/// `R_OpaqueEntity` (`ref/gl/gl_rmain.c:63-77`): solid pass only for `kRenderNormal` with a
/// renderfx of none, dead player, light multiplier or explode.
pub fn is_opaque_entity(mode: EntRenderMode, renderfx: u8) -> bool {
    mode.is_opaque()
        && matches!(
            renderfx,
            RENDERFX_NONE | RENDERFX_DEAD_PLAYER | RENDERFX_LIGHT_MULTIPLIER | RENDERFX_EXPLODE
        )
}

/// `R_RankForRenderMode` (`ref/gl/gl_rmain.c:30-42`): tie-break of the translucent sort.
pub fn render_mode_rank(mode: EntRenderMode) -> u8 {
    match mode {
        EntRenderMode::TransTexture => 1,
        EntRenderMode::TransAdd => 2,
        EntRenderMode::Glow => 3,
        _ => 0,
    }
}

/// Handle of a model in the [`ModelRegistry`]: the precache index (`modelindex`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModelHandle(pub u16);

/// What a precached model name denotes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelKind {
    /// The world BSP (`maps/<name>.bsp`, precache index 1): drawn by the world pass, not as an entity.
    World,
    /// `*N` brush submodel of the world BSP.
    Brush(u32),
    /// `.mdl` studio model.
    Studio,
    /// `.spr` sprite.
    Sprite,
    /// Anything else (empty name, unknown extension).
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelEntry {
    pub name: String,
    pub kind: ModelKind,
    /// `(mins + maxs) / 2` of the model, used by the translucent sort (`R_TransEntityCompare`).
    /// Zero until [`ModelRegistry::set_brush_bounds`] fills brush submodels; studio models and
    /// sprites stay at zero (assumption: their bounds are centred on the origin).
    pub center: Vec3,
}

/// Parse a `*N` brush submodel name (`"*12"` -> `Some(12)`).
pub fn parse_brush_index(name: &str) -> Option<u32> {
    let digits = name.strip_prefix('*')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Classify a precache model name.
pub fn classify_model(name: &str) -> ModelKind {
    if let Some(n) = parse_brush_index(name) {
        return ModelKind::Brush(n);
    }
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".mdl") {
        ModelKind::Studio
    } else if lower.ends_with(".spr") {
        ModelKind::Sprite
    } else if lower.ends_with(".bsp") {
        ModelKind::World
    } else {
        ModelKind::Unknown
    }
}

/// Model table keyed by precache index (index 0 is always empty, as in the engine).
#[derive(Debug, Clone, Default)]
pub struct ModelRegistry {
    entries: Vec<Option<ModelEntry>>,
}

impl ModelRegistry {
    /// Build from the precache list where element `i` is the model with `modelindex == i`
    /// (element 0 is the empty slot). Empty names stay unregistered.
    pub fn from_precache<S: AsRef<str>>(names: &[S]) -> Self {
        // modelindex is a u16 on our side; ignore anything past it.
        let entries = names
            .iter()
            .take(usize::from(u16::MAX) + 1)
            .enumerate()
            .map(|(i, n)| {
                let name = n.as_ref();
                if i == 0 || name.is_empty() {
                    None
                } else {
                    Some(ModelEntry {
                        name: name.to_string(),
                        kind: classify_model(name),
                        center: Vec3::ZERO,
                    })
                }
            })
            .collect();
        Self { entries }
    }

    /// Fill the sort centres of `*N` entries from the world BSP's submodel bounds
    /// (`bounds[n] = (mins, maxs)` of submodel `n`).
    pub fn set_brush_bounds(&mut self, bounds: &[(Vec3, Vec3)]) {
        for e in self.entries.iter_mut().flatten() {
            if let ModelKind::Brush(n) = e.kind
                && let Some((mins, maxs)) = bounds.get(n as usize)
            {
                e.center = (*mins + *maxs) * 0.5;
            }
        }
    }

    #[allow(dead_code)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Resolve a wire `modelindex` to a handle; `None` for 0, negative, or an index past the table.
    pub fn resolve(&self, modelindex: i32) -> Option<ModelHandle> {
        let idx = u16::try_from(modelindex).ok()?;
        self.entries
            .get(idx as usize)
            .and_then(|e| e.as_ref())
            .map(|_| ModelHandle(idx))
    }

    pub fn get(&self, handle: ModelHandle) -> Option<&ModelEntry> {
        self.entries.get(handle.0 as usize).and_then(|e| e.as_ref())
    }

    #[allow(dead_code)]
    pub fn iter(&self) -> impl Iterator<Item = (ModelHandle, &ModelEntry)> {
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.as_ref().map(|e| (ModelHandle(i as u16), e)))
    }
}

/// One renderable entity, resolved from entity state by the client core.
#[derive(Debug, Clone)]
pub struct RenderEntity {
    /// Entity number (used to de-sync the renderfx pulses, as the engine does with the index).
    pub index: u16,
    pub model: ModelHandle,
    pub origin: Vec3,
    /// GoldSrc angles, degrees: (pitch, yaw, roll).
    pub angles: Vec3,
    pub frame: f32,
    pub sequence: i32,
    pub animtime: f32,
    pub framerate: f32,
    pub skin: i32,
    pub body: i32,
    pub effects: u32,
    /// `cl_entity_t::player`: the entity is a player model, whose studio pitch is zeroed
    /// (`ref/gl/gl_studio.c:543`).
    pub player: bool,
    pub rendermode: EntRenderMode,
    pub renderamt: u8,
    pub rendercolor: [u8; 3],
    pub renderfx: u8,
    /// `entity_state_t::scale`; 0 means 1.
    pub scale: f32,
    /// `entity_state_t::solid` (e.g. `SOLID_SLIDEBOX = 3`, `SOLID_BSP = 4`).
    pub solid: i32,
    /// `entity_state_t::mins`: entity-local bounding box minimum.
    pub mins: Vec3,
    /// `entity_state_t::maxs`: entity-local bounding box maximum.
    pub maxs: Vec3,
    /// `entity_state_player_t::usehull` (0 standing `±(16,16,36)`, 1 ducking `±(16,16,18)`).
    pub usehull: u8,
    /// A studio model merged onto this one's bones (`EF_BONEMERGE`: the weapon a player holds).
    pub attached: Option<ModelHandle>,
    pub controllers: [u8; 4],
    pub mouth: u8,
    pub blending: [u8; 2],
    pub gait: Option<(i32, f32)>,
    pub prev_sequence: Option<(i32, f32, f32)>,
    /// Optional previous-sequence blending bytes (`e.latched.prevseqblending`) used during
    /// upper-body sequence crossfade transitions.
    pub prev_seq_blending: Option<[u8; 2]>,
    pub scroll_speed: f32,
    /// Team-colored X-Ray silhouette RGB (`spec_xray 1`, strict spectator/demo gate enforced by
    /// `ViewBuilder`). `None` suppresses the second occluded pass.
    pub xray_color: Option<[f32; 3]>,
    /// Optional studio attachment anchor `(source_entity, attachment_index)` for muzzleflash
    /// sprites (`source_entity == 0` = local viewmodel, `> 0` = 3rd-person player entity index).
    pub attachment_anchor: Option<(u16, u8)>,
}

impl RenderEntity {
    /// An opaque, unrotated entity with the given model; the other fields are neutral.
    pub fn new(index: u16, model: ModelHandle, origin: Vec3) -> Self {
        Self {
            index,
            model,
            origin,
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 0,
            animtime: 0.0,
            framerate: 1.0,
            skin: 0,
            body: 0,
            effects: 0,
            player: false,
            rendermode: EntRenderMode::Normal,
            renderamt: 255,
            rendercolor: [0, 0, 0],
            renderfx: 0,
            scale: 0.0,
            solid: 0,
            mins: Vec3::ZERO,
            maxs: Vec3::ZERO,
            usehull: 0,
            attached: None,
            controllers: [127, 127, 127, 127],
            mouth: 0,
            blending: [0, 0],
            gait: None,
            prev_sequence: None,
            prev_seq_blending: None,
            scroll_speed: 0.0,
            xray_color: None,
            attachment_anchor: None,
        }
    }
}

/// Camera basis used by the scene build (GoldSrc axes: x forward, y left, z up; `right` points right).
#[derive(Debug, Clone, Copy)]
pub struct ViewBasis {
    pub origin: Vec3,
    pub forward: Vec3,
    pub right: Vec3,
    pub up: Vec3,
}

impl ViewBasis {
    pub fn from_angles(origin: Vec3, angles: Vec3) -> Self {
        let (forward, right, up) = angle_vectors(angles);
        Self {
            origin,
            forward,
            right,
            up,
        }
    }
}

/// A classic ground blob shadow projected beneath a live player or hostage (`cl_shadows 1`,
/// `GL_StudioDrawShadow` / `R_StudioRenderShadow` from Xash3D `ref/gl/gl_studio.c`, read 2026-11-25).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StudioShadow {
    /// World position on the floor plane, offset `+0.15 u` along `normal`.
    pub origin: Vec3,
    /// World-space surface normal of the receiving floor plane.
    pub normal: Vec3,
    /// Outer radius of the feathered octagonal disc in world units.
    pub radius: f32,
    /// Center opacity (`0.5 * height_attenuation`).
    pub alpha: f32,
    /// The `ShadowIdx` sprite model the retail quad is drawn with; `None` for the feathered disc.
    pub sprite: Option<ModelHandle>,
    /// The four corners of the retail quad (client.dll `0x10067440`).
    pub quad: [Vec3; 4],
}

/// Entities of one frame plus the data the render-mode math needs.
#[derive(Debug, Clone)]
pub struct SceneFrame {
    /// Client time in seconds (renderfx pulses, studio frame advance).
    pub time: f32,
    pub view: ViewBasis,
    pub entities: Vec<RenderEntity>,
    /// Ground blob shadows for visible live players and hostages (`cl_shadows 1`).
    pub shadows: Vec<StudioShadow>,
}

/// `AngleVectors` with GoldSrc conventions: angles are (pitch, yaw, roll) in degrees, positive
/// pitch looks down.
pub fn angle_vectors(angles: Vec3) -> (Vec3, Vec3, Vec3) {
    let (sp, cp) = angles.x.to_radians().sin_cos();
    let (sy, cy) = angles.y.to_radians().sin_cos();
    let (sr, cr) = angles.z.to_radians().sin_cos();
    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    let right = Vec3::new(-sr * sp * cy + cr * sy, -sr * sp * sy - cr * cy, -sr * cp);
    let up = Vec3::new(cr * sp * cy + sr * sy, cr * sp * sy - sr * cy, cr * cp);
    (forward, right, up)
}

/// Entity-to-world matrix: columns `forward`, `-right`, `up`, translation `origin`, optionally
/// scaled. Port of `Matrix3x4_CreateFromEntity` as used by `R_RotateForEntity`
/// (`ref/gl/gl_rmain.c`, read 2026-11-23).
pub fn entity_matrix(origin: Vec3, angles: Vec3, scale: f32) -> Mat4 {
    let (forward, right, up) = angle_vectors(angles);
    Mat4::from_cols(
        (forward * scale).extend(0.0),
        (-right * scale).extend(0.0),
        (up * scale).extend(0.0),
        Vec4::new(origin.x, origin.y, origin.z, 1.0),
    )
}

/// Transform of a brush submodel entity: `R_DrawBrushModel` uses `R_RotateForEntity` when the
/// angles are non-zero and a pure translation otherwise, and `R_RotateForEntity` never scales
/// brush models (`ref/gl/gl_rsurf.c`, `gl_rmain.c`, read 2026-11-23).
pub fn brush_matrix(origin: Vec3, angles: Vec3) -> Mat4 {
    if angles == Vec3::ZERO {
        Mat4::from_translation(origin)
    } else {
        entity_matrix(origin, angles, 1.0)
    }
}

/// Transform of a studio model entity.
///
/// `R_StudioSetupModel`'s matrix (`ref/gl/gl_studio.c:535-545`, read 2026-11-23): the pitch is
/// negated ("stupid quake bug") and zeroed for players ("don't rotate clients, only aim").
/// The engine builds this matrix with scale 1; `scale` here is the entity scale applied to the
/// whole transform (assumption: the studio vertex path scales the same way).
pub fn studio_matrix(origin: Vec3, angles: Vec3, scale: f32, player: bool) -> Mat4 {
    let s = if scale > 0.0 { scale } else { 1.0 };
    let pitch = if player { 0.0 } else { -angles.x };
    entity_matrix(origin, Vec3::new(pitch, angles.y, angles.z), s)
}

/// Tracks stateful fade-in/fade-out `renderfx` ramps (`FadeSlow`, `FadeFast`, `SolidSlow`, `SolidFast`).
#[derive(Debug, Clone, Default)]
pub struct FxFadeTracker {
    entries: HashMap<u16, (u8, f32, f32)>, // entity -> (last_fx, start_time, base_amt)
}

impl FxFadeTracker {
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn eval_fade(&mut self, entity: u16, fx: u8, base_amt: i32, time: f32) -> i32 {
        let is_fade = matches!(
            fx,
            RENDERFX_FADE_SLOW | RENDERFX_FADE_FAST | RENDERFX_SOLID_SLOW | RENDERFX_SOLID_FAST
        );
        if !is_fade {
            self.entries.remove(&entity);
            return base_amt;
        }
        let entry = self
            .entries
            .entry(entity)
            .or_insert((fx, time, base_amt as f32));
        if entry.0 != fx {
            *entry = (fx, time, base_amt as f32);
        }
        let elapsed = (time - entry.1).max(0.0);
        match fx {
            RENDERFX_FADE_SLOW => (entry.2 - elapsed * 25.0).clamp(0.0, 255.0) as i32,
            RENDERFX_FADE_FAST => (entry.2 - elapsed * 100.0).clamp(0.0, 255.0) as i32,
            RENDERFX_SOLID_SLOW => (entry.2 + elapsed * 25.0).clamp(0.0, 255.0) as i32,
            RENDERFX_SOLID_FAST => (entry.2 + elapsed * 100.0).clamp(0.0, 255.0) as i32,
            _ => base_amt,
        }
    }
}

/// `RANDOM_LONG( -32, 31 )` of `CL_FxBlend`'s distort and hologram cases, made a pure function
/// of the entity and the frame time (the engine draws from its global generator).
fn fx_jitter(index: u16, time: f32) -> i32 {
    let mut x = (u64::from(index) << 32) ^ u64::from(time.to_bits()) ^ 0x9E37_79B9_7F4A_7C15;
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^= x >> 33;
    (x % 64) as i32 - 32
}

/// The clock the world and sprite animations run on: the scene's `cl.time` (it stands still
/// while a demo is paused), and the wall clock only when there is no scene (the menu).
pub fn effective_render_time(scene_time: Option<f32>, wall_clock: f32) -> f32 {
    scene_time
        .filter(|t| t.is_finite() && *t > 0.0)
        .unwrap_or(wall_clock)
}

/// Port of hw.dll `CL_FxBlend` (`0x101ad510`), returning 0..=255 blend with optional fade
/// tracking. `time` is `cl.time`. Like the original every result is clamped to `0..=255`;
/// `kRenderFxNoDissipation` (14), `kRenderFxExplode` (18) and the other values the switch does
/// not list fall to the default case and keep the entity's own `renderamt`.
pub fn fx_blend_tracked(
    e: &RenderEntity,
    time: f32,
    view: &ViewBasis,
    tracker: Option<&mut FxFadeTracker>,
) -> i32 {
    let amt = i32::from(e.renderamt);
    let offset = f32::from(e.index) * 363.0;
    let t = f64::from(time);
    let off = f64::from(offset);
    let pulse = |scale: f64, speed: f64| {
        ((f64::from(amt) + scale * (t * speed + off).sin()) as i32).clamp(0, 255)
    };
    let gate = |v: f64| if (v as i32) < 0 { 0 } else { amt };
    match e.renderfx {
        RENDERFX_PULSE_SLOW_WIDE => pulse(64.0, 2.0),
        RENDERFX_PULSE_FAST_WIDE => pulse(64.0, 8.0),
        RENDERFX_PULSE_SLOW => pulse(16.0, 2.0),
        RENDERFX_PULSE_FAST => pulse(16.0, 8.0),
        RENDERFX_FADE_SLOW | RENDERFX_FADE_FAST | RENDERFX_SOLID_SLOW | RENDERFX_SOLID_FAST => {
            if let Some(tr) = tracker {
                tr.eval_fade(e.index, e.renderfx, amt, time)
            } else {
                amt
            }
        }
        RENDERFX_STROBE_SLOW => gate(20.0 * (t * 4.0 + off).sin()),
        RENDERFX_STROBE_FAST => gate(20.0 * (t * 16.0 + off).sin()),
        RENDERFX_STROBE_FASTER => gate(20.0 * (t * 36.0 + off).sin()),
        RENDERFX_FLICKER_SLOW => gate(20.0 * ((t * 2.0).sin() + (t * 17.0 + off).sin())),
        RENDERFX_FLICKER_FAST => gate(20.0 * ((t * 16.0).sin() + (t * 23.0 + off).sin())),
        RENDERFX_DISTORT | RENDERFX_HOLOGRAM => {
            let dist = if e.renderfx == RENDERFX_DISTORT {
                1.0
            } else {
                (e.origin - view.origin).dot(view.forward)
            };
            if dist <= 0.0 {
                0
            } else {
                // `RANDOM_LONG( -32, 31 )` is added to 180, or to the distance fade past 100.
                let base = if dist <= 100.0 {
                    180
                } else {
                    ((1.0 - (dist - 100.0) * 0.0025) * 180.0) as i32
                };
                (base + fx_jitter(e.index, time)).clamp(0, 255)
            }
        }
        _ => amt,
    }
}

/// Port of `CL_FxBlend` (`ref/gl/gl_rmain.c`), stateless snapshot variant.
pub fn fx_blend(e: &RenderEntity, time: f32, view: &ViewBasis) -> i32 {
    fx_blend_tracked(e, time, view, None)
}

/// What hw.dll's glow-sprite block (`R_DrawTransEntitiesOnList`, `0x101fa870`) makes of the
/// view distance of a `kRenderGlow` sprite.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlowBlend {
    /// Multiplies the blend: `min(1, max(0.05, 19000 / dist^2))`, or `renderamt / 255` for
    /// `kRenderFxNoDissipation` (14).
    pub brightness: f32,
    /// The sprite's scale, which the engine overwrites with `dist * 0.005` (the server's scale
    /// is ignored, a close glow shrinks below 200 units); `None` for `kRenderFxNoDissipation`,
    /// which keeps the entity's own scale.
    pub scale: Option<f32>,
}

/// The distance part of the glow block. `renderamt` is the entity's blend (`0..=1`). There is
/// no minimum scale in the original: `kRenderFxClampMinScale` is not looked at.
pub fn glow_blend(dist: f32, renderfx: u8, renderamt: f32) -> GlowBlend {
    if renderfx == RENDERFX_NO_DISSIPATION {
        return GlowBlend {
            brightness: renderamt,
            scale: None,
        };
    }
    const GLARE_FALLOFF: f32 = 19000.0;
    let mut brightness = GLARE_FALLOFF / (dist * dist);
    if brightness.is_nan() {
        brightness = 1.0;
    }
    GlowBlend {
        brightness: brightness.clamp(0.05, 1.0),
        scale: Some(dist * 0.005),
    }
}

/// Opaque `SOLID_BSP` brush submodel entity used as an occluder for `R_SpriteGlowBlend`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrushCollider {
    pub submodel: u32,
    pub origin: Vec3,
    pub angles: Vec3,
}

/// Collect active opaque `SOLID_BSP` brush entities (`func_wall`, closed `func_door`,
/// intact `func_breakable` with `kRenderNormal`) for glow occlusion traces.
pub fn collect_opaque_brush_colliders(
    entities: &[RenderEntity],
    registry: &ModelRegistry,
) -> Vec<BrushCollider> {
    collect_brush_colliders_filtered(entities, registry, true)
}

/// Collect all active `SOLID_BSP` brush entities (including translucent `func_breakable` glass)
/// for shadow and bullet impact traces.
pub fn collect_solid_brush_colliders(
    entities: &[RenderEntity],
    registry: &ModelRegistry,
) -> Vec<BrushCollider> {
    collect_brush_colliders_filtered(entities, registry, false)
}

fn collect_brush_colliders_filtered(
    entities: &[RenderEntity],
    registry: &ModelRegistry,
    opaque_only: bool,
) -> Vec<BrushCollider> {
    entities
        .iter()
        .filter(|e| {
            (e.effects & EF_NODRAW) == 0
                && e.solid == SOLID_BSP
                && (!opaque_only || is_opaque_entity(e.rendermode, e.renderfx))
        })
        .filter_map(|e| {
            let entry = registry.get(e.model)?;
            match entry.kind {
                ModelKind::Brush(submodel) => Some(BrushCollider {
                    submodel,
                    origin: e.origin,
                    angles: e.angles,
                }),
                _ => None,
            }
        })
        .collect()
}

/// Transform a world-space point into a brush submodel entity's local space
/// (exact inverse of [`brush_matrix`]).
pub fn world_to_brush_local(point: Vec3, ent_origin: Vec3, ent_angles: Vec3) -> Vec3 {
    let p = point - ent_origin;
    if ent_angles == Vec3::ZERO {
        p
    } else {
        let (forward, right, up) = angle_vectors(ent_angles);
        Vec3::new(forward.dot(p), -right.dot(p), up.dot(p))
    }
}

/// Transform an entity-local surface normal back into world space.
pub fn local_normal_to_world(local_normal: Vec3, ent_angles: Vec3) -> Vec3 {
    if ent_angles == Vec3::ZERO {
        local_normal
    } else {
        let (forward, right, up) = angle_vectors(ent_angles);
        (forward * local_normal.x - right * local_normal.y + up * local_normal.z)
            .normalize_or_zero()
    }
}

/// Trace `start -> end` against one [`BrushCollider`] using `Hull::Point`, returning the
/// hit result with `plane_normal` rotated back into world space.
pub fn trace_brush_collider(
    world: &WorldCollision,
    c: &BrushCollider,
    start: Vec3,
    end: Vec3,
) -> cs_pm::collision::TraceResult {
    let start_l = world_to_brush_local(start, c.origin, c.angles);
    let end_l = world_to_brush_local(end, c.origin, c.angles);
    let mut tr = world.trace_model(c.submodel as usize, Vec3::ZERO, start_l, end_l, Hull::Point);
    if tr.fraction < 1.0 {
        tr.plane_normal = local_normal_to_world(tr.plane_normal, c.angles);
        tr.end_pos = start.lerp(end, tr.fraction);
    }
    tr
}

/// Port of `R_SpriteGlowBlend` visibility trace (`ref/gl/gl_sprite.c:228-231`, read 2026-11-25):
/// traces `Hull::Point` from `eye` to `origin` against world BSP (`model 0`) and opaque
/// `SOLID_BSP` brush entities (`colliders`). Returns `true` when occluded, ignoring hits within
/// `8.0` units of `origin` (`(1.0 - fraction) * dist <= 8.0`) so glows attached to surfaces do
/// not self-occlude.
pub fn trace_glow_occlusion(
    world: &WorldCollision,
    colliders: &[BrushCollider],
    eye: Vec3,
    origin: Vec3,
) -> bool {
    let world_tr = world.trace_world(eye, origin, Hull::Point);
    if world_tr.all_solid || world_tr.start_solid {
        return true;
    }
    let mut min_fraction = world_tr.fraction;
    for c in colliders {
        let tr = trace_brush_collider(world, c, eye, origin);
        if tr.all_solid || tr.start_solid {
            return true;
        }
        if tr.fraction < min_fraction {
            min_fraction = tr.fraction;
        }
    }
    let dist = (origin - eye).length();
    (1.0 - min_fraction) * dist > 8.0
}

/// An axis-aligned box a glow's line of sight is blocked by when `r_traceglow` is on: a studio
/// model's physent (players and the other solid studio entities).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlowStudioBox {
    pub mins: Vec3,
    pub maxs: Vec3,
}

/// Retail `player_mins` (`hw.dll:0x1031bdb8`) indexed by `usehull` (0 stand, 1 duck, 2 point, 3 large).
const PLAYER_HULL_MINS: [Vec3; 4] = [
    Vec3::new(-16.0, -16.0, -36.0),
    Vec3::new(-16.0, -16.0, -18.0),
    Vec3::ZERO,
    Vec3::new(-32.0, -32.0, -32.0),
];

/// Retail `player_maxs` (`hw.dll:0x1031bde8`) indexed by `usehull` (0 stand, 1 duck, 2 point, 3 large).
const PLAYER_HULL_MAXS: [Vec3; 4] = [
    Vec3::new(16.0, 16.0, 36.0),
    Vec3::new(16.0, 16.0, 18.0),
    Vec3::ZERO,
    Vec3::new(32.0, 32.0, 32.0),
];

/// Resolve local `(mins, maxs)` for a solid studio entity matching `CL_SetSolidPlayers`
/// (`hw.dll:0x101a050c..0x101a0564`) and `CL_SetSolidEntities` (`hw.dll:0x101a02ee..0x101a0375`).
fn glow_studio_entity_bounds(e: &RenderEntity) -> Option<(Vec3, Vec3)> {
    // Retail `CL_SetSolidEntities` (`hw.dll:0x101a02ee..0x101a0375`) rejects dummy `z: 0..1`
    // bounds and zero-size hulls.
    let has_explicit_bounds = !(e.mins.z == 0.0 && e.maxs.z == 1.0)
        && (e.maxs - e.mins).length_squared() > 0.0
        && e.maxs.cmpge(e.mins).all();
    if e.player {
        if e.usehull > 0 {
            let hull = usize::from(e.usehull).min(PLAYER_HULL_MINS.len() - 1);
            let mins = PLAYER_HULL_MINS[hull];
            let maxs = PLAYER_HULL_MAXS[hull];
            return ((maxs - mins).length_squared() > 0.0).then_some((mins, maxs));
        }
        if has_explicit_bounds {
            return Some((e.mins, e.maxs));
        }
        return Some((PLAYER_HULL_MINS[0], PLAYER_HULL_MAXS[0]));
    }
    has_explicit_bounds.then_some((e.mins, e.maxs))
}

/// The studio physents of a scene for `r_traceglow 1` (`hw.dll:_PM_TraceLine` `0x101e2e7e..0x101e3056`
/// with `flags = 4` `PM_GLASS_IGNORE`, `CL_SetSolidEntities` `0x101a0254`, `CL_SetSolidPlayers`
/// `0x101a0450`): all opaque solid studio entities (players, hostages, solid studio props),
/// skipping non-solid (`SOLID_NOT` / `SOLID_TRIGGER`), dead players (`RENDERFX_DEAD_PLAYER`),
/// translucent entities (`PM_GLASS_IGNORE`), and any hull containing `eye` (the local viewer).
pub fn collect_glow_studio_boxes(
    entities: &[RenderEntity],
    registry: &ModelRegistry,
    eye: Vec3,
) -> Vec<GlowStudioBox> {
    entities
        .iter()
        .filter(|e| {
            (e.effects & EF_NODRAW) == 0
                && e.rendermode == EntRenderMode::Normal
                && e.renderfx != RENDERFX_DEAD_PLAYER
                && matches!(e.solid, SOLID_BBOX | SOLID_SLIDEBOX)
                && registry
                    .get(e.model)
                    .is_some_and(|m| m.kind == ModelKind::Studio)
        })
        .filter_map(|e| {
            let (mins, maxs) = glow_studio_entity_bounds(e)?;
            let b = GlowStudioBox {
                mins: e.origin + mins,
                maxs: e.origin + maxs,
            };
            (!(eye.cmpge(b.mins).all() && eye.cmple(b.maxs).all())).then_some(b)
        })
        .collect()
}

/// The first fraction of the segment `from -> to` inside the box (slab test), if any.
fn segment_box_fraction(from: Vec3, to: Vec3, b: &GlowStudioBox) -> Option<f32> {
    let d = to - from;
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for axis in 0..3 {
        let (s, dir, lo, hi) = (from[axis], d[axis], b.mins[axis], b.maxs[axis]);
        if dir.abs() < 1e-9 {
            if s < lo || s > hi {
                return None;
            }
        } else {
            let (mut near, mut far) = ((lo - s) / dir, (hi - s) / dir);
            if near > far {
                std::mem::swap(&mut near, &mut far);
            }
            t0 = t0.max(near);
            t1 = t1.min(far);
            if t0 > t1 {
                return None;
            }
        }
    }
    Some(t0)
}

/// [`trace_glow_occlusion`] plus the studio boxes `r_traceglow 1` adds.
pub fn trace_glow_occlusion_with_studio(
    world: &WorldCollision,
    colliders: &[BrushCollider],
    studio: &[GlowStudioBox],
    eye: Vec3,
    origin: Vec3,
) -> bool {
    if trace_glow_occlusion(world, colliders, eye, origin) {
        return true;
    }
    let dist = (origin - eye).length();
    studio.iter().any(|b| {
        segment_box_fraction(eye, origin, b).is_some_and(|fraction| (1.0 - fraction) * dist > 8.0)
    })
}

/// Trace downward (`origin + (0,0,2)` -> `origin - (0,0,256)`) against world BSP and solid
/// `SOLID_BSP` brush submodels to project a classic GoldSrc studio blob shadow onto the floor
/// (`GL_StudioDrawShadow` / `R_StudioRenderShadow` in Xash3D `ref/gl/gl_studio.c`, read 2026-11-25).
pub fn trace_studio_shadow(
    world: &WorldCollision,
    colliders: &[BrushCollider],
    origin: Vec3,
    radius: f32,
) -> Option<StudioShadow> {
    const SHADOW_TRACE_DIST: f32 = 256.0;
    const SHADOW_NORMAL_OFFSET: f32 = 0.15;
    let start = origin + Vec3::new(0.0, 0.0, 2.0);
    let end = origin - Vec3::new(0.0, 0.0, SHADOW_TRACE_DIST);

    let mut best_fraction = 1.0f32;
    let mut best_normal = Vec3::Z;

    let world_tr = world.trace_world(start, end, Hull::Point);
    if !world_tr.start_solid && !world_tr.all_solid && world_tr.fraction < best_fraction {
        best_fraction = world_tr.fraction;
        best_normal = world_tr.plane_normal;
    }
    for c in colliders {
        let tr = trace_brush_collider(world, c, start, end);
        if !tr.start_solid && !tr.all_solid && tr.fraction < best_fraction {
            best_fraction = tr.fraction;
            best_normal = tr.plane_normal;
        }
    }
    if best_fraction >= 1.0 || best_normal.z <= 0.1 {
        return None;
    }
    let hit_pos = start.lerp(end, best_fraction);
    let height = (origin.z - hit_pos.z).max(0.0);
    let height_attenuation = (1.0 - height / SHADOW_TRACE_DIST).clamp(0.0, 1.0);
    let alpha = 0.5 * height_attenuation;
    if alpha <= 0.01 {
        return None;
    }
    let normal = best_normal.normalize_or_zero();
    Some(StudioShadow {
        sprite: None,
        quad: [Vec3::ZERO; 4],
        origin: hit_pos + normal * SHADOW_NORMAL_OFFSET,
        normal,
        radius: radius.max(1.0),
        alpha,
    })
}

/// client.dll `sub_10067440`, the ground shadow of a player (`scale` 20) or a hostage (12): a
/// world-only trace 150 units straight down (`PM_WORLD_ONLY | PM_STUDIO_BOX`), taken only when
/// the floor is flat enough (`normal.z > 0.7`); the quad is centred 1 unit above the hit and its
/// half size is `(1 - fraction) * scale`, so it shrinks as the player leaves the ground. Drawn
/// with the `ShadowIdx` sprite `sprite`.
pub fn trace_retail_shadow(
    world: &WorldCollision,
    origin: Vec3,
    scale: f32,
    sprite: ModelHandle,
) -> Option<StudioShadow> {
    let end = origin - Vec3::new(0.0, 0.0, 150.0);
    let tr = world.trace_world(origin, end, Hull::Point);
    if tr.start_solid || tr.all_solid || tr.fraction >= 1.0 {
        return None;
    }
    let n = tr.plane_normal.normalize_or(Vec3::Z);
    if n.z <= 0.7 {
        return None;
    }
    let size = (1.0 - tr.fraction) * scale;
    let hit = origin.lerp(end, tr.fraction) + Vec3::new(0.0, 0.0, 1.0);
    let flat = n.z * size;
    let quad = [
        hit + Vec3::new(-flat, flat, size * (n.x - n.y)),
        hit + Vec3::new(flat, flat, size * (-n.x - n.y)),
        hit + Vec3::new(flat, -flat, size * (-n.x + n.y)),
        hit + Vec3::new(-flat, -flat, size * (n.x + n.y)),
    ];
    Some(StudioShadow {
        origin: hit,
        normal: n,
        radius: size,
        alpha: 1.0,
        sprite: Some(sprite),
        quad,
    })
}

/// The glow block with its line-of-sight result: an occluded glow gets brightness 0 and keeps
/// its scale.
pub fn glow_blend_visible(dist: f32, renderfx: u8, renderamt: f32, occluded: bool) -> GlowBlend {
    let glow = glow_blend(dist, renderfx, renderamt);
    if occluded {
        return GlowBlend {
            brightness: 0.0,
            ..glow
        };
    }
    glow
}

/// World-space axes of a sprite quad.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpriteAxes {
    pub origin: Vec3,
    pub right: Vec3,
    pub up: Vec3,
}

/// Port of the orientation switch of `R_DrawSpriteModel` (`ref/gl/gl_sprite.c`, read
/// 2026-11-23). Returns `None` when the sprite is invisible (a parallel-upright sprite seen from
/// within one degree of straight up or down).
pub fn sprite_axes(
    sprite_type: SpriteType,
    origin: Vec3,
    angles: Vec3,
    view: &ViewBasis,
) -> Option<SpriteAxes> {
    // Automatically roll parallel sprites when the entity has a roll angle.
    let sprite_type = if angles.z != 0.0 && sprite_type == SpriteType::Parallel {
        SpriteType::ParallelOriented
    } else {
        sprite_type
    };
    match sprite_type {
        SpriteType::Oriented => {
            let (forward, right, up) = angle_vectors(angles);
            // 0.01 back along forward "to avoid z-fighting".
            Some(SpriteAxes {
                origin: origin - forward * 0.01,
                right,
                up,
            })
        }
        SpriteType::FacingUpright => {
            let right = Vec3::new(origin.y - view.origin.y, -(origin.x - view.origin.x), 0.0)
                .normalize_or_zero();
            Some(SpriteAxes {
                origin,
                right,
                up: Vec3::Z,
            })
        }
        SpriteType::ParallelUpright => {
            let dot = view.forward.z;
            // cos(1 degree) = 0.999848
            if !(-0.999_848..=0.999_848).contains(&dot) {
                return None;
            }
            let right = Vec3::new(view.forward.y, -view.forward.x, 0.0).normalize_or_zero();
            Some(SpriteAxes {
                origin,
                right,
                up: Vec3::Z,
            })
        }
        SpriteType::ParallelOriented => {
            let (sr, cr) = angles.z.to_radians().sin_cos();
            Some(SpriteAxes {
                origin,
                right: view.right * cr + view.up * sr,
                up: view.right * -sr + view.up * cr,
            })
        }
        SpriteType::Parallel => Some(SpriteAxes {
            origin,
            right: view.right,
            up: view.up,
        }),
    }
}

/// The four corners of a sprite frame quad, in the engine's `R_DrawSpriteQuad` order
/// (bottom-left, top-left, top-right, bottom-right) with their texture coordinates.
///
/// `left`/`right`/`up`/`down` are the frame extents relative to the sprite origin: the on-disk
/// frame origin gives `left = origin_x`, `up = origin_y`, `right = left + width`,
/// `down = up - height`.
pub fn sprite_quad(
    axes: &SpriteAxes,
    left: f32,
    right: f32,
    up: f32,
    down: f32,
    scale: f32,
) -> [(Vec3, [f32; 2]); 4] {
    let p = |u: f32, r: f32| axes.origin + axes.up * (u * scale) + axes.right * (r * scale);
    [
        (p(down, left), [0.0, 1.0]),
        (p(up, left), [0.0, 0.0]),
        (p(up, right), [1.0, 0.0]),
        (p(down, right), [1.0, 1.0]),
    ]
}

/// A `*N` brush entity ready to draw.
#[derive(Debug, Clone)]
pub struct BrushDraw {
    pub submodel: u32,
    pub matrix: Mat4,
    pub mode: EntRenderMode,
    /// 0..=1 blend (`CL_FxBlend / 255` for non-opaque modes, 1 for opaque ones).
    pub blend: f32,
    /// Raw `renderamt / 255`: `kRenderTransColor` uses it instead of the fx blend
    /// (`gl_rsurf.c:1773`).
    pub amt: f32,
    pub color: [f32; 3],
    /// In the solid pass (`R_OpaqueEntity`) rather than the sorted translucent one.
    pub solid: bool,
    /// Translucent sort key (`R_TransEntityCompare`).
    pub distance_sq: f32,
    pub rank: u8,
    pub frame: f32,
    pub scroll_speed: f32,
}

/// A studio model entity ready to draw.
#[derive(Debug, Clone)]
pub struct StudioDraw {
    pub entity_index: u16,
    pub model: ModelHandle,
    pub origin: Vec3,
    pub matrix: Mat4,
    pub sequence: i32,
    pub frame: f32,
    pub animtime: f32,
    pub framerate: f32,
    pub body: i32,
    pub skin: i32,
    pub controllers: [u8; 4],
    pub mouth: u8,
    pub blending: [u8; 2],
    pub gait: Option<(i32, f32)>,
    pub prev_sequence: Option<(i32, f32, f32)>,
    pub prev_seq_blending: Option<[u8; 2]>,
    pub mode: EntRenderMode,
    pub renderfx: u8,
    pub rendercolor: [f32; 3],
    pub renderamt: f32,
    pub blend: f32,
    pub solid: bool,
    pub distance_sq: f32,
    pub rank: u8,
    pub attached: Option<ModelHandle>,
    pub xray_color: Option<[f32; 3]>,
}

/// A sprite entity ready to draw.
#[derive(Debug, Clone)]
pub struct SpriteDraw {
    pub model: ModelHandle,
    pub origin: Vec3,
    pub angles: Vec3,
    pub frame: f32,
    pub scale: f32,
    pub mode: EntRenderMode,
    pub blend: f32,
    pub renderfx: u8,
    pub color: [f32; 3],
    pub distance_sq: f32,
    pub rank: u8,
    pub attachment_anchor: Option<(u16, u8)>,
    /// Explicit corners (a ground shadow): the sprite is stretched over them instead of being
    /// oriented by its type.
    pub quad: Option<[Vec3; 4]>,
}

/// Draw lists of one frame. `solid_*` are in submission order; translucent and sprite lists are
/// sorted far to near.
#[derive(Debug, Clone, Default)]
pub struct DrawLists {
    pub solid_brush: Vec<BrushDraw>,
    pub trans_brush: Vec<BrushDraw>,
    pub studio: Vec<StudioDraw>,
    pub sprites: Vec<SpriteDraw>,
}

impl DrawLists {
    pub fn solid_studio(&self) -> impl Iterator<Item = &StudioDraw> {
        self.studio.iter().filter(|s| s.solid)
    }

    pub fn trans_studio(&self) -> impl Iterator<Item = &StudioDraw> {
        self.studio.iter().filter(|s| !s.solid)
    }
}

/// `rendercolor` as 0..1; the engine ignores an all-zero color ("a stupid Valve Hammer Editor
/// bug", `R_DrawSpriteModel`) and uses white.
pub fn render_color(c: [u8; 3]) -> [f32; 3] {
    if c == [0, 0, 0] {
        [1.0; 3]
    } else {
        [
            f32::from(c[0]) / 255.0,
            f32::from(c[1]) / 255.0,
            f32::from(c[2]) / 255.0,
        ]
    }
}

/// Split the frame's entities into draw lists (`R_AddEntity` + `R_DrawEntitiesOnList`), updating
/// stateful per-entity fade ramps when a [`FxFadeTracker`] is provided.
pub fn build_draw_lists_tracked(
    scene: &SceneFrame,
    registry: &ModelRegistry,
    mut tracker: Option<&mut FxFadeTracker>,
) -> DrawLists {
    let mut lists = DrawLists::default();
    for e in &scene.entities {
        if e.effects & EF_NODRAW != 0 {
            continue;
        }
        let Some(entry) = registry.get(e.model) else {
            continue;
        };
        let (blend, amt) = if e.rendermode.is_opaque() {
            (1.0, 1.0)
        } else {
            let b = fx_blend_tracked(e, scene.time, &scene.view, tracker.as_deref_mut());
            if b <= 0 {
                continue;
            }
            (
                b.clamp(0, 255) as f32 / 255.0,
                f32::from(e.renderamt) / 255.0,
            )
        };
        let solid = is_opaque_entity(e.rendermode, e.renderfx);
        let rank = render_mode_rank(e.rendermode);
        let distance_sq = if matches!(entry.kind, ModelKind::Brush(_))
            && e.rendermode == EntRenderMode::TransAlpha
        {
            1_000_000_000.0
        } else {
            (scene.view.origin - (e.origin + entry.center)).length_squared()
        };
        match entry.kind {
            ModelKind::Brush(n) => {
                let draw = BrushDraw {
                    submodel: n,
                    matrix: brush_matrix(e.origin, e.angles),
                    mode: e.rendermode,
                    blend,
                    amt,
                    color: render_color(e.rendercolor),
                    solid,
                    distance_sq,
                    rank,
                    frame: e.frame,
                    scroll_speed: e.scroll_speed,
                };
                if solid {
                    lists.solid_brush.push(draw);
                } else {
                    lists.trans_brush.push(draw);
                }
            }
            ModelKind::Studio => lists.studio.push(StudioDraw {
                entity_index: e.index,
                model: e.model,
                origin: e.origin,
                matrix: studio_matrix(e.origin, e.angles, e.scale, e.player),
                sequence: e.sequence,
                frame: e.frame,
                animtime: e.animtime,
                framerate: e.framerate,
                body: e.body,
                skin: e.skin,
                controllers: e.controllers,
                mouth: e.mouth,
                blending: e.blending,
                gait: e.gait,
                prev_sequence: e.prev_sequence,
                prev_seq_blending: e.prev_seq_blending,
                mode: e.rendermode,
                renderfx: e.renderfx,
                rendercolor: render_color(e.rendercolor),
                renderamt: amt,
                blend,
                solid,
                distance_sq,
                rank,
                attached: e.attached,
                xray_color: e.xray_color,
            }),
            ModelKind::Sprite => lists.sprites.push(SpriteDraw {
                model: e.model,
                origin: e.origin,
                angles: e.angles,
                frame: e.frame,
                scale: if e.scale > 0.0 { e.scale } else { 1.0 },
                mode: e.rendermode,
                blend,
                renderfx: e.renderfx,
                color: render_color(e.rendercolor),
                distance_sq,
                rank,
                attachment_anchor: e.attachment_anchor,
                quad: None,
            }),
            ModelKind::World | ModelKind::Unknown => {}
        }
    }
    for shadow in &scene.shadows {
        let Some(model) = shadow.sprite else {
            continue;
        };
        lists.sprites.push(SpriteDraw {
            model,
            origin: shadow.origin,
            angles: Vec3::ZERO,
            frame: 0.0,
            scale: 1.0,
            mode: EntRenderMode::TransAlpha,
            blend: 1.0,
            renderfx: RENDERFX_NONE,
            // `hw.dll:0x101f3ff0` (`engine_studio_api + 0xb4`): `gTriApi.RenderMode(4)` +
            // `gTriApi.Color4f(0.0, 0.0, 0.0, 1.0)` (`0x1031c2d4..0x1031c2e0`). Retail
            // `shadow_circle.spr` is `IndexAlpha` with white `pal[255]`, so black vertex color
            // modulates the sprite into a dark shadow instead of a white circle.
            color: [0.0; 3],
            distance_sq: (scene.view.origin - shadow.origin).length_squared(),
            rank: render_mode_rank(EntRenderMode::TransAlpha),
            attachment_anchor: None,
            quad: Some(shadow.quad),
        });
    }
    lists.trans_brush.sort_by(|a, b| {
        b.distance_sq
            .total_cmp(&a.distance_sq)
            .then(a.rank.cmp(&b.rank))
    });
    lists.studio.sort_by(|a, b| {
        b.solid
            .cmp(&a.solid)
            .then_with(|| b.distance_sq.total_cmp(&a.distance_sq))
            .then(a.rank.cmp(&b.rank))
    });
    lists.sprites.sort_by(|a, b| {
        b.distance_sq
            .total_cmp(&a.distance_sq)
            .then(a.rank.cmp(&b.rank))
    });
    lists
}

/// Stateless wrapper around [`build_draw_lists_tracked`].
pub fn build_draw_lists(scene: &SceneFrame, registry: &ModelRegistry) -> DrawLists {
    build_draw_lists_tracked(scene, registry, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> ModelRegistry {
        ModelRegistry::from_precache(&[
            "",
            "maps/de_dust2.bsp",
            "*1",
            "*12",
            "models/w_ak47.mdl",
            "sprites/smokepuff.spr",
            "weird.txt",
            "",
            "*x",
        ])
    }

    fn view() -> ViewBasis {
        ViewBasis::from_angles(Vec3::ZERO, Vec3::ZERO)
    }

    fn approx(a: Vec3, b: Vec3) -> bool {
        (a - b).abs().max_element() < 1e-4
    }

    #[test]
    fn brush_index_parsing() {
        assert_eq!(parse_brush_index("*1"), Some(1));
        assert_eq!(parse_brush_index("*123"), Some(123));
        assert_eq!(parse_brush_index("*"), None);
        assert_eq!(parse_brush_index("*x"), None);
        assert_eq!(parse_brush_index("*-1"), None);
        assert_eq!(parse_brush_index("1"), None);
        assert_eq!(parse_brush_index("models/*1.mdl"), None);
    }

    #[test]
    fn precache_list_maps_to_kinds() {
        let r = registry();
        let kind = |i: i32| r.resolve(i).and_then(|h| r.get(h)).map(|e| e.kind);
        assert_eq!(kind(0), None);
        assert_eq!(kind(1), Some(ModelKind::World));
        assert_eq!(kind(2), Some(ModelKind::Brush(1)));
        assert_eq!(kind(3), Some(ModelKind::Brush(12)));
        assert_eq!(kind(4), Some(ModelKind::Studio));
        assert_eq!(kind(5), Some(ModelKind::Sprite));
        assert_eq!(kind(6), Some(ModelKind::Unknown));
        assert_eq!(kind(7), None, "empty name is not registered");
        assert_eq!(kind(8), Some(ModelKind::Unknown), "bad *N is not a brush");
        assert_eq!(kind(9), None, "past the table");
        assert_eq!(kind(-1), None);
        assert_eq!(kind(70000), None);
        assert_eq!(classify_model("Models/W_AK47.MDL"), ModelKind::Studio);
    }

    #[test]
    fn angle_vectors_axes() {
        let (f, r, u) = angle_vectors(Vec3::new(0.0, 90.0, 0.0));
        assert!(approx(f, Vec3::Y));
        assert!(approx(r, Vec3::X));
        assert!(approx(u, Vec3::Z));
        let (f, _, u) = angle_vectors(Vec3::new(90.0, 0.0, 0.0));
        assert!(approx(f, -Vec3::Z), "positive pitch looks down");
        assert!(approx(u, Vec3::X));
    }

    #[test]
    fn brush_transform_translation_and_yaw() {
        let m = brush_matrix(Vec3::new(10.0, 20.0, 30.0), Vec3::ZERO);
        assert!(approx(
            m.transform_point3(Vec3::new(1.0, 2.0, 3.0)),
            Vec3::new(11.0, 22.0, 33.0)
        ));
        // yaw 90: model +X maps to world +Y, model +Y to world -X.
        let m = brush_matrix(Vec3::new(100.0, 0.0, 0.0), Vec3::new(0.0, 90.0, 0.0));
        assert!(approx(
            m.transform_point3(Vec3::X),
            Vec3::new(100.0, 1.0, 0.0)
        ));
        assert!(approx(
            m.transform_point3(Vec3::Y),
            Vec3::new(99.0, 0.0, 0.0)
        ));
        // Rotation keeps lengths and handedness.
        assert!((m.determinant() - 1.0).abs() < 1e-4);
    }

    #[test]
    fn studio_matrix_scale_and_pitch_sign() {
        let m = studio_matrix(Vec3::ZERO, Vec3::ZERO, 2.0, false);
        assert!(approx(
            m.transform_vector3(Vec3::X),
            Vec3::new(2.0, 0.0, 0.0)
        ));
        let m0 = studio_matrix(Vec3::ZERO, Vec3::ZERO, 0.0, false);
        assert!(
            approx(m0.transform_vector3(Vec3::X), Vec3::X),
            "scale 0 means 1"
        );
        let m = studio_matrix(Vec3::ZERO, Vec3::new(30.0, 0.0, 0.0), 1.0, false);
        assert!(
            m.transform_vector3(Vec3::X).z > 0.0,
            "negated pitch lifts the nose"
        );
        // gl_studio.c:543: players only aim, the model is not pitched.
        let m = studio_matrix(Vec3::ZERO, Vec3::new(30.0, 0.0, 0.0), 1.0, true);
        assert!(approx(m.transform_vector3(Vec3::X), Vec3::X));
    }

    #[test]
    fn fx_blend_pulse_constants_per_id() {
        // const.h:699-703 and gl_rmain.c:1228-1237: Wide = 0x40, plain = 0x10; Slow = x2, Fast = x8.
        let r = registry();
        let mut e = RenderEntity::new(1, r.resolve(5).unwrap(), Vec3::ZERO);
        e.renderamt = 100;
        let t = 1.5f64;
        let off = 363.0f64;
        for (id, swing, speed) in [
            (RENDERFX_PULSE_SLOW, 16.0, 2.0),
            (RENDERFX_PULSE_FAST, 16.0, 8.0),
            (RENDERFX_PULSE_SLOW_WIDE, 64.0, 2.0),
            (RENDERFX_PULSE_FAST_WIDE, 64.0, 8.0),
        ] {
            e.renderfx = id;
            let want = (100.0 + swing * (t * speed + off).sin()) as i32;
            assert_eq!(fx_blend(&e, t as f32, &view()), want, "renderfx {id}");
        }
        e.renderfx = RENDERFX_NONE;
        assert_eq!(fx_blend(&e, 3.0, &view()), 100);
    }

    #[test]
    fn fx_blend_distort_and_hologram() {
        let r = registry();
        let mut e = RenderEntity::new(1, r.resolve(5).unwrap(), Vec3::new(300.0, 0.0, 0.0));
        e.renderamt = 100;
        // const.h:714-715: 15 = Distort (no distance fade), 16 = Hologram (distance fade).
        // hw.dll `0x101ad510`: `RANDOM_LONG( -32, 31 )` is added to the 180 / distance fade.
        let near = |v: i32, base: i32| (v - base).abs() <= 32;
        e.renderfx = RENDERFX_DISTORT;
        assert!(near(fx_blend(&e, 0.0, &view()), 180));
        e.renderfx = RENDERFX_HOLOGRAM;
        assert!(near(fx_blend(&e, 0.0, &view()), 90));
        e.origin = Vec3::new(50.0, 0.0, 0.0);
        assert!(near(fx_blend(&e, 0.0, &view()), 180));
        e.origin = Vec3::new(-10.0, 0.0, 0.0);
        assert_eq!(fx_blend(&e, 0.0, &view()), 0);
        e.renderfx = RENDERFX_DISTORT;
        assert!(
            near(fx_blend(&e, 0.0, &view()), 180),
            "distort ignores the view side"
        );
        // The jitter really varies from frame to frame and covers both signs.
        let (mut lo, mut hi) = (i32::MAX, i32::MIN);
        for step in 0..400 {
            let v = fx_blend(&e, step as f32 * 0.016, &view());
            lo = lo.min(v);
            hi = hi.max(v);
        }
        assert!(lo < 160 && hi > 200 && lo >= 148 && hi <= 211, "{lo}..{hi}");
    }

    /// A world that is solid below the plane through the origin with the given normal.
    fn plane_floor(normal: Vec3, plane_type: i32) -> WorldCollision {
        use cs_assets::bsp::{BspMap, BspModel, Leaf, LightmapAtlas, Node, Plane};
        use cs_pm::collision::{CONTENTS_EMPTY, CONTENTS_SOLID};
        let leaf = |contents| Leaf {
            contents,
            vis_offset: -1,
            mins: [-4096; 3],
            maxs: [4096; 3],
            first_mark_surface: 0,
            num_mark_surfaces: 0,
            ambient_levels: [0; 4],
        };
        WorldCollision::from_bsp(&BspMap {
            name: "floor".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![Plane {
                normal,
                dist: 0.0,
                plane_type,
            }],
            vertices_raw: Vec::new(),
            visibility: Vec::new(),
            nodes: vec![Node {
                plane: 0,
                // In front of the plane: empty (leaf 1); behind it: solid (leaf 0).
                children: [-2, -1],
                mins: [-4096; 3],
                maxs: [4096; 3],
                first_face: 0,
                num_faces: 0,
            }],
            texinfos: Vec::new(),
            faces: Vec::new(),
            lighting: Vec::new(),
            clipnodes: Vec::new(),
            leafs: vec![leaf(CONTENTS_SOLID), leaf(CONTENTS_EMPTY)],
            mark_surfaces: Vec::new(),
            edges: Vec::new(),
            surf_edges: Vec::new(),
            models: vec![BspModel {
                mins: Vec3::splat(-4096.0),
                maxs: Vec3::splat(4096.0),
                origin: Vec3::ZERO,
                head_nodes: [0, -1, -1, -1],
                vis_leafs: 2,
                first_face: 0,
                num_faces: 0,
            }],
            textures: Vec::new(),
            lightmap_atlas: LightmapAtlas {
                width: 0,
                height: 0,
                rgba: Vec::new(),
                packed_faces: 0,
            },
            render_vertices: Vec::new(),
            render_indices: Vec::new(),
            batches: Vec::new(),
        })
    }

    #[test]
    fn gap_150_retail_shadow_is_a_sprite_quad_that_shrinks_with_height() {
        // client.dll `0x10067440`: 150 units down, `(1 - fraction) * scale` half size, centred a
        // unit above the floor.
        let world = plane_floor(Vec3::Z, 2);
        let sprite = ModelHandle(7);
        let sh = trace_retail_shadow(&world, Vec3::new(10.0, 20.0, 60.0), 20.0, sprite)
            .expect("the floor is 60 units below");
        assert_eq!(sh.sprite, Some(sprite));
        let size = (1.0 - 60.0 / 150.0) * 20.0;
        assert!((sh.radius - size).abs() < 0.05, "{}", sh.radius);
        let centre = Vec3::new(10.0, 20.0, 1.0);
        let want = [
            centre + Vec3::new(-size, size, 0.0),
            centre + Vec3::new(size, size, 0.0),
            centre + Vec3::new(size, -size, 0.0),
            centre + Vec3::new(-size, -size, 0.0),
        ];
        for (got, want) in sh.quad.iter().zip(want) {
            assert!((*got - want).length() < 0.1, "{got:?} vs {want:?}");
        }
        // Higher up the quad is smaller; out of the 150 unit reach it is gone.
        let high = trace_retail_shadow(&world, Vec3::new(0.0, 0.0, 120.0), 20.0, sprite).unwrap();
        assert!(high.radius < sh.radius);
        assert!(trace_retail_shadow(&world, Vec3::new(0.0, 0.0, 200.0), 20.0, sprite).is_none());
        // A hostage quad is 12 over the 20 of a player.
        let hostage =
            trace_retail_shadow(&world, Vec3::new(10.0, 20.0, 60.0), 12.0, sprite).unwrap();
        assert!((hostage.radius / sh.radius - 0.6).abs() < 1e-3);
    }

    #[test]
    fn gap_150_retail_shadow_needs_a_flat_floor_and_follows_a_gentle_slope() {
        let sprite = ModelHandle(7);
        // normal.z 0.8 > 0.7 draws, and the corners tilt with the plane.
        let n = Vec3::new(0.0, 0.6, 0.8).normalize();
        let gentle = plane_floor(n, 5);
        let sh = trace_retail_shadow(&gentle, Vec3::new(0.0, 0.0, 50.0), 20.0, sprite)
            .expect("a gentle slope still takes a shadow");
        let zs: Vec<f32> = sh.quad.iter().map(|c| c.z).collect();
        assert!(
            zs.iter().any(|z| (z - sh.origin.z).abs() > 1.0),
            "tilted: {zs:?}"
        );
        // Steeper than that (normal.z <= 0.7) takes none.
        let steep = plane_floor(Vec3::new(0.0, 0.8, 0.6).normalize(), 5);
        assert!(trace_retail_shadow(&steep, Vec3::new(0.0, 0.0, 50.0), 20.0, sprite).is_none());
    }

    #[test]
    fn gap_150_shadow_sprites_reach_the_sprite_draw_list_with_their_corners() {
        let r = registry();
        let sprite = r.resolve(3).unwrap();
        let quad = [
            Vec3::new(-1.0, 1.0, 1.0),
            Vec3::new(1.0, 1.0, 1.0),
            Vec3::new(1.0, -1.0, 1.0),
            Vec3::new(-1.0, -1.0, 1.0),
        ];
        let scene = SceneFrame {
            time: 0.0,
            view: view(),
            entities: Vec::new(),
            shadows: vec![StudioShadow {
                origin: Vec3::new(0.0, 0.0, 1.0),
                normal: Vec3::Z,
                radius: 1.0,
                alpha: 1.0,
                sprite: Some(sprite),
                quad,
            }],
        };
        let lists = build_draw_lists(&scene, &r);
        assert_eq!(lists.sprites.len(), 1);
        assert_eq!(lists.sprites[0].quad, Some(quad));
        assert_eq!(lists.sprites[0].mode, EntRenderMode::TransAlpha);
        assert_eq!(lists.sprites[0].model, sprite);
        assert_eq!(
            lists.sprites[0].color, [0.0; 3],
            "hw.dll:0x101f3ff0 calls Color4f(0,0,0,1) so IndexAlpha shadow_circle.spr draws black"
        );
        assert_eq!(lists.sprites[0].blend, 1.0);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gap_150_retail_shadow_circle_index_alpha_tints_black_not_white() {
        let vfs = match cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) {
            Ok(v) => v,
            Err(err) => {
                if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
                    panic!("CS16_REQUIRE_RETAIL=1 set but retail assets missing: {err}");
                }
                eprintln!("skipping retail shadow_circle.spr check (assets absent: {err})");
                return;
            }
        };
        let spr = cs_assets::spr::GoldSrcSprite::load(&vfs, "sprites/shadow_circle.spr")
            .expect("retail cstrike/sprites/shadow_circle.spr must decode");
        assert_eq!(
            spr.tex_format,
            cs_assets::spr::SpriteTexFormat::IndexAlpha,
            "retail shadow_circle.spr is IndexAlpha (texFormat=2)"
        );
        let frame = &spr.frames[0];
        let cx = (frame.width / 2) as usize;
        let cy = (frame.height / 2) as usize;
        let c_off = (cy * frame.width as usize + cx) * 4;
        let center_rgba = &frame.rgba[c_off..c_off + 4];
        // IndexAlpha decodes pal[255] = [255,255,255] into RGB and pixel index into A.
        assert_eq!(&center_rgba[..3], &[255, 255, 255]);
        assert!(
            center_rgba[3] > 64,
            "center texel must carry non-zero shadow alpha, got {}",
            center_rgba[3]
        );
        assert_eq!(frame.rgba[3], 0, "corner texel must be transparent");

        // Trace a real shadow and build draw lists: shader multiplies tex.rgb * draw.color.
        let r = ModelRegistry::from_precache(&["", "maps/test.bsp", "sprites/shadow_circle.spr"]);
        let sprite = r.resolve(2).unwrap();
        let world = plane_floor(Vec3::Z, 2);
        let sh = trace_retail_shadow(&world, Vec3::new(0.0, 0.0, 36.0), 20.0, sprite)
            .expect("floor shadow");
        let lists = build_draw_lists(
            &SceneFrame {
                time: 0.0,
                view: view(),
                entities: Vec::new(),
                shadows: vec![sh],
            },
            &r,
        );
        let draw = &lists.sprites[0];
        assert_eq!(draw.color, [0.0; 3]);
        assert_eq!(draw.blend, 1.0);
        // Fragment shader (`sprite.wgsl:58,74`): rgb = tex.rgb * color, a = tex.a * blend.
        let shaded_rgb = [
            (f32::from(center_rgba[0]) / 255.0) * draw.color[0],
            (f32::from(center_rgba[1]) / 255.0) * draw.color[1],
            (f32::from(center_rgba[2]) / 255.0) * draw.color[2],
        ];
        let shaded_a = (f32::from(center_rgba[3]) / 255.0) * draw.blend;
        assert_eq!(
            shaded_rgb,
            [0.0, 0.0, 0.0],
            "shadow center must shade black"
        );
        assert!(
            shaded_a > 0.3 && shaded_a < 0.6,
            "unexpected alpha {shaded_a}"
        );
    }

    #[test]
    fn gap_151_r_traceglow_adds_players_to_the_line_of_sight() {
        let reg = ModelRegistry::from_precache(&[
            "",
            "maps/t.bsp",
            "*1",
            "models/player.mdl",
            "models/scientist.mdl",
            "models/prop_crate.mdl",
            "sprites/glow01.spr",
        ]);
        let player_h = reg.resolve(3).unwrap();
        let hostage_h = reg.resolve(4).unwrap();
        let prop_h = reg.resolve(5).unwrap();
        let world = plane_floor(Vec3::Z, 2);
        let eye = Vec3::new(0.0, 0.0, 100.0);
        let glow = Vec3::new(200.0, 0.0, 100.0);
        // Open air: nothing is in the way.
        assert!(!trace_glow_occlusion(&world, &[], eye, glow));

        let mut player = RenderEntity::new(5, player_h, Vec3::new(100.0, 0.0, 100.0));
        player.player = true;
        player.solid = SOLID_SLIDEBOX;
        let boxes = collect_glow_studio_boxes(std::slice::from_ref(&player), &reg, eye);
        assert_eq!(boxes.len(), 1);
        // With `r_traceglow 1` the solid player hull hides the glow behind it, not one beside it.
        assert!(trace_glow_occlusion_with_studio(
            &world,
            &[],
            &boxes,
            eye,
            glow
        ));
        let aside = Vec3::new(200.0, 80.0, 100.0);
        assert!(!trace_glow_occlusion_with_studio(
            &world,
            &[],
            &boxes,
            eye,
            aside
        ));
        // Without the boxes (`r_traceglow 0`) the player never blocks.
        assert!(!trace_glow_occlusion_with_studio(
            &world,
            &[],
            &[],
            eye,
            glow
        ));
        // A glow right at the near face counts as unobstructed (the 8 unit slack).
        let near_face = Vec3::new(86.0, 0.0, 100.0);
        assert!(!trace_glow_occlusion_with_studio(
            &world,
            &[],
            &boxes,
            eye,
            near_face
        ));
        // The viewer's own box is never an occluder.
        let mut own = player.clone();
        own.origin = eye;
        assert!(collect_glow_studio_boxes(&[own], &reg, eye).is_empty());

        // Dead (`RENDERFX_DEAD_PLAYER`) and non-solid (`SOLID_NOT`) players never occlude.
        let mut dead = player.clone();
        dead.renderfx = RENDERFX_DEAD_PLAYER;
        assert!(collect_glow_studio_boxes(&[dead], &reg, eye).is_empty());
        let mut non_solid = player.clone();
        non_solid.solid = SOLID_NOT;
        assert!(collect_glow_studio_boxes(&[non_solid], &reg, eye).is_empty());

        // Ducking player (`usehull = 1`, ±18 Z) blocks at z+10 but NOT above z+18 (z+25).
        let mut ducking = player.clone();
        ducking.usehull = 1;
        ducking.mins = Vec3::new(-16.0, -16.0, -18.0);
        ducking.maxs = Vec3::new(16.0, 16.0, 18.0);
        let duck_boxes = collect_glow_studio_boxes(&[ducking], &reg, eye);
        assert_eq!(duck_boxes.len(), 1);
        assert!(trace_glow_occlusion_with_studio(
            &world,
            &[],
            &duck_boxes,
            Vec3::new(0.0, 0.0, 110.0),
            Vec3::new(200.0, 0.0, 110.0),
        ));
        assert!(!trace_glow_occlusion_with_studio(
            &world,
            &[],
            &duck_boxes,
            Vec3::new(0.0, 0.0, 125.0),
            Vec3::new(200.0, 0.0, 125.0),
        ));

        // Non-player solid studio entities (hostage `SOLID_SLIDEBOX`, prop `SOLID_BBOX`) occlude
        // with their real `mins`/`maxs`; triggers, non-solid, and glass studio entities do not.
        let mut hostage = RenderEntity::new(20, hostage_h, Vec3::new(100.0, 0.0, 64.0));
        hostage.solid = SOLID_SLIDEBOX;
        hostage.mins = Vec3::new(-16.0, -16.0, 0.0);
        hostage.maxs = Vec3::new(16.0, 16.0, 72.0);
        let mut prop = RenderEntity::new(21, prop_h, Vec3::new(100.0, 40.0, 100.0));
        prop.solid = SOLID_BBOX;
        prop.mins = Vec3::new(-12.0, -12.0, -12.0);
        prop.maxs = Vec3::new(12.0, 12.0, 12.0);
        let mut trigger_prop = prop.clone();
        trigger_prop.solid = SOLID_TRIGGER;
        let mut glass_prop = prop.clone();
        glass_prop.rendermode = EntRenderMode::TransTexture;
        let studio_boxes =
            collect_glow_studio_boxes(&[hostage, prop, trigger_prop, glass_prop], &reg, eye);
        assert_eq!(studio_boxes.len(), 2, "only opaque solid hostage + prop");
        assert!(trace_glow_occlusion_with_studio(
            &world,
            &[],
            &studio_boxes,
            eye,
            glow,
        ));
        assert!(trace_glow_occlusion_with_studio(
            &world,
            &[],
            &studio_boxes,
            Vec3::new(0.0, 40.0, 100.0),
            Vec3::new(200.0, 40.0, 100.0),
        ));
    }

    #[test]
    fn gap_140_render_time_is_cl_time_with_the_wall_clock_only_as_a_fallback() {
        assert_eq!(effective_render_time(Some(12.5), 99.0), 12.5);
        assert_eq!(effective_render_time(None, 99.0), 99.0);
        assert_eq!(effective_render_time(Some(0.0), 99.0), 99.0);
        assert_eq!(effective_render_time(Some(f32::NAN), 99.0), 99.0);
        // A paused demo keeps `cl.time` still, so the pulse stands still as well.
        let r = registry();
        let mut e = RenderEntity::new(1, r.resolve(5).unwrap(), Vec3::ZERO);
        e.renderamt = 100;
        e.renderfx = RENDERFX_PULSE_SLOW_WIDE;
        assert_eq!(fx_blend(&e, 4.0, &view()), fx_blend(&e, 4.0, &view()));
        // Explode and NoDissipation have no case in `CL_FxBlend`: they keep `renderamt`.
        for fx in [
            RENDERFX_EXPLODE,
            RENDERFX_NO_DISSIPATION,
            RENDERFX_GLOW_SHELL,
        ] {
            e.renderfx = fx;
            assert_eq!(fx_blend(&e, 4.0, &view()), 100, "renderfx {fx}");
        }
        // The results are clamped to 0..=255 like the original.
        e.renderfx = RENDERFX_PULSE_FAST_WIDE;
        e.renderamt = 250;
        for step in 0..200 {
            let v = fx_blend(&e, step as f32 * 0.013, &view());
            assert!((0..=255).contains(&v));
        }
    }

    #[test]
    fn opaque_entity_rules() {
        use EntRenderMode::*;
        assert!(is_opaque_entity(Normal, RENDERFX_NONE));
        assert!(is_opaque_entity(Normal, RENDERFX_DEAD_PLAYER));
        assert!(is_opaque_entity(Normal, RENDERFX_EXPLODE));
        assert!(is_opaque_entity(Normal, RENDERFX_LIGHT_MULTIPLIER));
        assert!(!is_opaque_entity(Normal, RENDERFX_PULSE_SLOW));
        assert!(!is_opaque_entity(Normal, RENDERFX_HOLOGRAM));
        assert!(
            !is_opaque_entity(TransAlpha, RENDERFX_NONE),
            "gl_local.h:76"
        );
        assert!(!is_opaque_entity(TransAdd, RENDERFX_NONE));
    }

    #[test]
    fn precache_list_is_capped_at_u16() {
        let names: Vec<String> = (0..70_000).map(|i| format!("models/m{i}.mdl")).collect();
        let r = ModelRegistry::from_precache(&names);
        assert_eq!(r.len(), 65_536);
        assert!(r.resolve(65_535).is_some());
        assert!(r.resolve(65_536).is_none());
    }

    #[test]
    fn glow_falloff() {
        // hw.dll `0x101fa870`: brightness `min(1, max(0.05, 19000 / dist^2))`, and the scale is
        // overwritten with `dist * 0.005` (below 200 units the glow shrinks, as in retail).
        let g = glow_blend(100.0, 0, 1.0);
        assert_eq!(g.brightness, 1.0);
        assert!((g.scale.unwrap() - 0.5).abs() < 1e-6);
        assert_eq!(glow_blend(10_000.0, 0, 1.0).brightness, 0.05);
        let g = glow_blend(200.0, 0, 1.0);
        assert!((g.brightness - 0.475).abs() < 1e-6);
        assert!((g.scale.unwrap() - 1.0).abs() < 1e-6);
        // `kRenderFxNoDissipation` (14): the blend is `renderamt / 255` and the scale stays.
        let g = glow_blend(500.0, RENDERFX_NO_DISSIPATION, 0.4);
        assert_eq!((g.brightness, g.scale), (0.4, None));
    }

    #[test]
    fn sprite_parallel_uses_view_axes() {
        let v = ViewBasis::from_angles(Vec3::ZERO, Vec3::new(0.0, 90.0, 0.0));
        let a = sprite_axes(
            SpriteType::Parallel,
            Vec3::new(5.0, 5.0, 5.0),
            Vec3::ZERO,
            &v,
        )
        .unwrap();
        assert!(approx(a.right, v.right) && approx(a.up, v.up));
        // A roll angle turns a parallel sprite into a rolled one.
        let a = sprite_axes(
            SpriteType::Parallel,
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 90.0),
            &v,
        )
        .unwrap();
        assert!(approx(a.right, v.up));
        assert!(approx(a.up, -v.right));
    }

    #[test]
    fn sprite_facing_upright_turns_to_the_viewer() {
        let v = view();
        let a = sprite_axes(
            SpriteType::FacingUpright,
            Vec3::new(100.0, 0.0, 10.0),
            Vec3::ZERO,
            &v,
        )
        .unwrap();
        assert!(approx(a.up, Vec3::Z));
        assert!(approx(a.right, Vec3::new(0.0, -1.0, 0.0)));
        assert!(a.right.dot(a.up).abs() < 1e-6);
        // Directly above the viewer: degenerate, no NaN.
        let a = sprite_axes(
            SpriteType::FacingUpright,
            Vec3::new(0.0, 0.0, 50.0),
            Vec3::ZERO,
            &v,
        )
        .unwrap();
        assert_eq!(a.right, Vec3::ZERO);
    }

    #[test]
    fn sprite_parallel_upright_hides_looking_straight_up() {
        let flat = view();
        let a = sprite_axes(SpriteType::ParallelUpright, Vec3::ZERO, Vec3::ZERO, &flat).unwrap();
        assert!(approx(a.right, Vec3::new(0.0, -1.0, 0.0)));
        assert!(approx(a.up, Vec3::Z));
        let down = ViewBasis::from_angles(Vec3::ZERO, Vec3::new(89.5, 0.0, 0.0));
        assert!(sprite_axes(SpriteType::ParallelUpright, Vec3::ZERO, Vec3::ZERO, &down).is_none());
        let tilted = ViewBasis::from_angles(Vec3::ZERO, Vec3::new(60.0, 0.0, 0.0));
        assert!(
            sprite_axes(SpriteType::ParallelUpright, Vec3::ZERO, Vec3::ZERO, &tilted).is_some()
        );
    }

    #[test]
    fn sprite_oriented_uses_entity_angles_and_backs_off() {
        let a = sprite_axes(
            SpriteType::Oriented,
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(0.0, 90.0, 0.0),
            &view(),
        )
        .unwrap();
        assert!(approx(a.right, Vec3::X));
        assert!(approx(a.up, Vec3::Z));
        assert!(approx(a.origin, Vec3::new(10.0, -0.01, 0.0)));
    }

    #[test]
    fn sprite_quad_corner_order_and_scale() {
        let axes = SpriteAxes {
            origin: Vec3::new(0.0, 0.0, 100.0),
            right: Vec3::X,
            up: Vec3::Z,
        };
        // 16x8 frame centred: left -8, right 8, up 4, down -4.
        let q = sprite_quad(&axes, -8.0, 8.0, 4.0, -4.0, 2.0);
        assert!(approx(q[0].0, Vec3::new(-16.0, 0.0, 92.0)));
        assert!(approx(q[1].0, Vec3::new(-16.0, 0.0, 108.0)));
        assert!(approx(q[2].0, Vec3::new(16.0, 0.0, 108.0)));
        assert!(approx(q[3].0, Vec3::new(16.0, 0.0, 92.0)));
        assert_eq!(q[0].1, [0.0, 1.0]);
        assert_eq!(q[2].1, [1.0, 0.0]);
    }

    #[test]
    fn headless_scene_build_sorts_and_filters() {
        let r = registry();
        let h = |i| r.resolve(i).unwrap();
        let mut door = RenderEntity::new(1, h(2), Vec3::new(10.0, 0.0, 0.0));
        door.angles = Vec3::new(0.0, 90.0, 0.0);
        let mut glass_far = RenderEntity::new(2, h(3), Vec3::new(500.0, 0.0, 0.0));
        glass_far.rendermode = EntRenderMode::TransTexture;
        glass_far.renderamt = 128;
        let mut glass_near = glass_far.clone();
        glass_near.index = 3;
        glass_near.origin = Vec3::new(100.0, 0.0, 0.0);
        let mut hidden = glass_far.clone();
        hidden.index = 4;
        hidden.renderamt = 0;
        let mut nodraw = door.clone();
        nodraw.index = 5;
        nodraw.effects = EF_NODRAW;
        let gun = RenderEntity::new(6, h(4), Vec3::new(1.0, 2.0, 3.0));
        let mut puff_far = RenderEntity::new(7, h(5), Vec3::new(400.0, 0.0, 0.0));
        puff_far.rendermode = EntRenderMode::TransAdd;
        puff_far.renderamt = 200;
        let mut puff_near = puff_far.clone();
        puff_near.index = 8;
        puff_near.origin = Vec3::new(50.0, 0.0, 0.0);
        puff_near.scale = 0.5;
        let mut alpha_grate = RenderEntity::new(12, h(2), Vec3::new(1.0, 0.0, 0.0));
        alpha_grate.rendermode = EntRenderMode::TransAlpha;
        alpha_grate.renderamt = 255;
        let mut pulsing = RenderEntity::new(13, h(4), Vec3::new(2.0, 0.0, 0.0));
        pulsing.renderfx = RENDERFX_PULSE_SLOW;
        let world = RenderEntity::new(9, h(1), Vec3::ZERO);
        let unknown = RenderEntity::new(10, h(6), Vec3::ZERO);
        let missing = RenderEntity::new(11, ModelHandle(40), Vec3::ZERO);

        let scene = SceneFrame {
            time: 1.0,
            view: view(),
            entities: vec![
                glass_far,
                door,
                glass_near,
                hidden,
                nodraw,
                gun,
                puff_far,
                puff_near,
                world,
                unknown,
                missing,
                alpha_grate,
                pulsing,
            ],
            shadows: Vec::new(),
        };
        let l = build_draw_lists(&scene, &r);
        assert_eq!(l.solid_brush.len(), 1);
        assert_eq!(l.solid_brush[0].submodel, 1);
        assert_eq!(l.solid_brush[0].blend, 1.0);
        assert_eq!(l.trans_brush.len(), 3, "renderamt 0 and nodraw are dropped");
        // TransAlpha brushes sort at 1e9: first among the translucent ones (gl_rmain.c:96-104).
        assert_eq!(l.trans_brush[0].mode, EntRenderMode::TransAlpha);
        assert!(!l.trans_brush[0].solid);
        assert_eq!(l.trans_brush[0].distance_sq, 1_000_000_000.0);
        assert!(l.trans_brush[1].distance_sq > l.trans_brush[2].distance_sq);
        assert_eq!(l.trans_brush[1].submodel, 12);
        assert!((l.trans_brush[1].blend - 128.0 / 255.0).abs() < 1e-6);
        assert!((l.trans_brush[1].amt - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(
            l.studio.len(),
            2,
            "a Normal entity with a pulse fx is still drawn"
        );
        assert_eq!(l.sprites.len(), 2);
        assert!(l.sprites[0].distance_sq > l.sprites[1].distance_sq);
        assert_eq!(l.sprites[0].scale, 1.0, "scale 0 means 1");
        assert_eq!(l.sprites[1].scale, 0.5);
        assert_eq!(
            l.sprites[0].color, [1.0; 3],
            "all-zero rendercolor is white"
        );
        assert!(l.solid_brush[0].solid);
        // The door's yaw rotated its matrix.
        assert!(approx(
            l.solid_brush[0].matrix.transform_vector3(Vec3::X),
            Vec3::Y
        ));
    }

    #[test]
    fn translucent_sort_uses_the_model_centre() {
        let mut r = registry();
        // *1 is centred 1000 units along +X, *12 sits on the origin.
        let mut bounds = vec![(Vec3::ZERO, Vec3::ZERO); 13];
        bounds[1] = (
            Vec3::new(900.0, -10.0, -10.0),
            Vec3::new(1100.0, 10.0, 10.0),
        );
        r.set_brush_bounds(&bounds);
        let h = |i| r.resolve(i).unwrap();
        let mut a = RenderEntity::new(1, h(2), Vec3::ZERO); // centre at x=1000
        a.rendermode = EntRenderMode::TransTexture;
        a.renderamt = 100;
        let mut b = RenderEntity::new(2, h(3), Vec3::new(500.0, 0.0, 0.0)); // centre at x=500
        b.rendermode = EntRenderMode::TransTexture;
        b.renderamt = 100;
        let scene = SceneFrame {
            time: 0.0,
            view: view(),
            entities: vec![b, a],
            shadows: Vec::new(),
        };
        let l = build_draw_lists(&scene, &r);
        assert_eq!(l.trans_brush[0].submodel, 1, "far centre first");
        assert_eq!(l.trans_brush[0].distance_sq, 1_000_000.0);
    }

    #[test]
    fn glow_occlusion_blocks_behind_world_and_solid_bsp_and_keeps_surface_epsilon() {
        use cs_assets::bsp::{BspMap, BspModel, Leaf, LightmapAtlas, Node, Plane};
        use cs_pm::collision::{CONTENTS_EMPTY, CONTENTS_SOLID};

        // Model 0 (world): solid at x >= 100. Model 1 (*1): solid at x >= 0 (local).
        let bsp = BspMap {
            name: "glow_test".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![
                Plane {
                    normal: Vec3::X,
                    dist: 100.0,
                    plane_type: 0,
                },
                Plane {
                    normal: Vec3::X,
                    dist: 0.0,
                    plane_type: 0,
                },
            ],
            vertices_raw: Vec::new(),
            visibility: Vec::new(),
            nodes: vec![
                Node {
                    plane: 0,
                    children: [-1, -2],
                    mins: [-512; 3],
                    maxs: [512; 3],
                    first_face: 0,
                    num_faces: 0,
                },
                Node {
                    plane: 1,
                    children: [-1, -2],
                    mins: [-64; 3],
                    maxs: [64; 3],
                    first_face: 0,
                    num_faces: 0,
                },
            ],
            texinfos: Vec::new(),
            faces: Vec::new(),
            lighting: Vec::new(),
            clipnodes: Vec::new(),
            leafs: vec![
                Leaf {
                    contents: CONTENTS_SOLID,
                    vis_offset: -1,
                    mins: [-512; 3],
                    maxs: [512; 3],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
                Leaf {
                    contents: CONTENTS_EMPTY,
                    vis_offset: -1,
                    mins: [-512; 3],
                    maxs: [512; 3],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
            ],
            mark_surfaces: Vec::new(),
            edges: Vec::new(),
            surf_edges: Vec::new(),
            models: vec![
                BspModel {
                    mins: Vec3::splat(-512.0),
                    maxs: Vec3::splat(512.0),
                    origin: Vec3::ZERO,
                    head_nodes: [0, -1, -1, -1],
                    vis_leafs: 2,
                    first_face: 0,
                    num_faces: 0,
                },
                BspModel {
                    mins: Vec3::splat(-64.0),
                    maxs: Vec3::splat(64.0),
                    origin: Vec3::ZERO,
                    head_nodes: [1, -1, -1, -1],
                    vis_leafs: 2,
                    first_face: 0,
                    num_faces: 0,
                },
            ],
            textures: Vec::new(),
            lightmap_atlas: LightmapAtlas {
                width: 0,
                height: 0,
                rgba: Vec::new(),
                packed_faces: 0,
            },
            render_vertices: Vec::new(),
            render_indices: Vec::new(),
            batches: Vec::new(),
        };
        let world = WorldCollision::from_bsp(&bsp);
        let eye = Vec3::ZERO;

        // Unoccluded glow in open space (x = 50) renders with GLARE_FALLOFF brightness.
        let unoccluded_pos = Vec3::new(50.0, 0.0, 0.0);
        let occ_open = trace_glow_occlusion(&world, &[], eye, unoccluded_pos);
        assert!(!occ_open);
        let bright_open =
            glow_blend_visible((unoccluded_pos - eye).length(), 0, 1.0, occ_open).brightness;
        assert_eq!(bright_open, glow_blend(50.0, 0, 1.0).brightness);

        // Surface-attached glow 3 units inside world wall (x = 103) stays visible (<= 8u epsilon).
        assert!(!trace_glow_occlusion(
            &world,
            &[],
            eye,
            Vec3::new(103.0, 0.0, 0.0)
        ));

        // Glow deep behind world BSP wall (x = 150) is occluded -> 0 alpha.
        let occluded_pos = Vec3::new(150.0, 0.0, 0.0);
        let occ_wall = trace_glow_occlusion(&world, &[], eye, occluded_pos);
        assert!(occ_wall);
        assert_eq!(
            glow_blend_visible((occluded_pos - eye).length(), 0, 1.0, occ_wall).brightness,
            0.0
        );

        // Opaque SOLID_BSP brush entity at x = 40 blocks glow at x = 80; glass (TransTexture) does not.
        let reg = ModelRegistry::from_precache(&["", "maps/t.bsp", "*1"]);
        let brush_h = reg.resolve(2).unwrap();
        let mut wall_ent = RenderEntity::new(10, brush_h, Vec3::new(40.0, 0.0, 0.0));
        wall_ent.solid = SOLID_BSP;
        let mut glass_ent = wall_ent.clone();
        glass_ent.rendermode = EntRenderMode::TransTexture;

        let glass_colliders = collect_opaque_brush_colliders(&[glass_ent], &reg);
        assert!(glass_colliders.is_empty());
        assert!(!trace_glow_occlusion(
            &world,
            &glass_colliders,
            eye,
            Vec3::new(80.0, 0.0, 0.0)
        ));

        let wall_colliders = collect_opaque_brush_colliders(&[wall_ent], &reg);
        assert_eq!(wall_colliders.len(), 1);
        assert!(trace_glow_occlusion(
            &world,
            &wall_colliders,
            eye,
            Vec3::new(80.0, 0.0, 0.0)
        ));
    }
}
