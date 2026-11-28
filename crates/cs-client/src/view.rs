//! The frame the shell draws, built from a [`Connection`] without a window or a GPU: the entity
//! scene (every entity by `modelindex`, then the temp entities), the camera, the view model and
//! the flat effects. The renderer and the HUD take the result; the headless tests read it.
//!
//! One code for every world: nothing here knows whether the server is on this machine.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use cs_assets::bsp::BspMap;
use cs_assets::materials::{MaterialTable, SurfaceMaterial};
use cs_assets::mdl::{MdlSeqEvent, StudioModel, studio_sequence_linear_movements};
use cs_assets::spr::GoldSrcSprite;
use cs_clientcore::cvars::ClientCvars;
use cs_clientcore::entities::ef;
use cs_clientcore::events::{BulletType, EventFx, FiredEvent, ViewAnim};
use cs_clientcore::hud::{CorpseRecord, CustomDecalInfo, evaluate_lightstyles};
use cs_clientcore::tempents::{
    DynamicLight, FxRandom, FxTrace, FxWorld, ModelRef, RenderEffect, RenderMode, TempEnt, ftent,
    goldsrc_palette_rgb,
};
use cs_clientcore::{
    ClientEffects, Connection, DemoPlayer, EmitInputs, EntityKind, ModelKind as CoreModelKind,
    PrecacheTables, Prediction, SoundStart, VisibleEntity,
};
use cs_pm::collision::{CONTENTS_EMPTY, CONTENTS_SOLID, Hull, WorldCollision};
use cs_pm::pm::consts::{
    CHAR_TEX_COMPUTER, CHAR_TEX_CONCRETE, CHAR_TEX_DIRT, CHAR_TEX_FLESH, CHAR_TEX_GRATE,
    CHAR_TEX_METAL, CHAR_TEX_SLOSH, CHAR_TEX_SNOW, CHAR_TEX_TILE, CHAR_TEX_VENT, CHAR_TEX_WOOD,
};
use cs_proto48::tempent::TempEffect;
use cs_transport::PacketTransport;
use cs_vfs::Vfs;
use glam::Vec3;

use crate::render::decal_renderer::{DecalSpawn, query_submodel_faces_in_sphere};
use crate::render::fx_renderer::{FxBeam, FxPoint};
use crate::render::lighting::{
    DLightPool, GpuLightsUniform, brightlight_dlight, entity_dimlight_dlight,
    local_flashlight_dlight,
};
use crate::render::mdl_renderer::{STUDIO_LOOPING, studio_frame, viewmodel_transform_with_angles};
use crate::render::particles::{BeamSystem, ParticleSystem};
use crate::render::scene::{
    BrushCollider, EF_NODRAW, EntRenderMode, ModelHandle, ModelKind, ModelRegistry,
    RENDERFX_DEAD_PLAYER, RenderEntity, SOLID_BSP, SceneFrame, ViewBasis,
    collect_glow_studio_boxes, collect_opaque_brush_colliders, trace_brush_collider,
    trace_glow_occlusion_with_studio, trace_retail_shadow, world_to_brush_local,
};
use crate::view_effects::{
    BobParams, BobState, StairSmoothState, ViewModelLagState, calc_roll, calc_screen_shake,
    underwater_tint_and_fov,
};

/// The first model index the shell hands to models the client loads by itself (shells, the
/// effect sprites); the server's table ends well below (`MAX_MODELS` is 512).
pub const CLIENT_MODEL_BASE: u16 = 1024;

/// Default flat `entity_positions` capacity matching GoldSrc's edict table ceiling.
pub const DEFAULT_MAX_EDICTS: usize = 1024;

/// ReHLDS / GoldSrc edict table formula (`900 + 15 * (max_clients - 1)`), floored at
/// [`DEFAULT_MAX_EDICTS`] and capped at `2048`.
#[inline]
fn goldsrc_max_edicts(max_clients: u8) -> usize {
    let clients = usize::from(max_clients.max(1));
    (900 + 15 * (clients - 1)).clamp(DEFAULT_MAX_EDICTS, 2048)
}

/// Beams and glows kept at once.
const MAX_ACTIVE_FX: usize = 256;
/// Retail CS 1.6 additive muzzleflash sprites (`sprites/muzzleflash1..4.spr`).
const MUZZLEFLASH_SPRITES: [&str; 4] = [
    "sprites/muzzleflash1.spr",
    "sprites/muzzleflash2.spr",
    "sprites/muzzleflash3.spr",
    "sprites/muzzleflash4.spr",
];
/// Duration of a spawned muzzleflash sprite in seconds.
const MUZZLEFLASH_LIFE_SECS: f64 = 0.045;
/// Raindrop impact ring sprite emitted from sky-clipped outdoor `cl_weather` splashes.
const WEATHER_SPLASH_SPRITE: &str = "sprites/wsplash3.spr";
/// Duration of a spawned raindrop splash ring sprite in seconds.
const WEATHER_SPLASH_LIFE_SECS: f64 = 0.25;
/// Cap on simultaneously active weather splash sprites.
const MAX_WEATHER_SPLASHES: usize = 32;
const WALL_PUFF_SPRITES: [&str; 4] = [
    "sprites/wall_puff1.spr",
    "sprites/wall_puff2.spr",
    "sprites/wall_puff3.spr",
    "sprites/wall_puff4.spr",
];
/// Frames in each `wall_puff*.spr`, and the rate the smoke plays them at.
const WALL_PUFF_FRAMES: f64 = 30.0;
const WALL_PUFF_FPS: f64 = 35.0;
const WALL_PUFF_STEP: f64 = 1.0 / 60.0;
const MAX_WALL_PUFFS: usize = 64;
/// Smooth alpha fade-out window (seconds) after `cl_corpsestay` expires.
const CORPSE_FADE_SECS: f64 = 2.0;

/// The world the temp entities collide with and the names they animate by: the map's hull
/// collision, and the model names of the precache table (kept current by the shell).
pub struct MapFxWorld {
    collision: Option<Arc<WorldCollision>>,
    vfs: Option<Vfs>,
    names: Rc<RefCell<BTreeMap<u16, String>>>,
    frames: RefCell<HashMap<String, u32>>,
}

impl MapFxWorld {
    pub fn new(
        collision: Option<Arc<WorldCollision>>,
        vfs: Option<Vfs>,
        names: Rc<RefCell<BTreeMap<u16, String>>>,
    ) -> Self {
        Self {
            collision,
            vfs,
            names,
            frames: RefCell::new(HashMap::new()),
        }
    }

    fn path_of(&self, model: &ModelRef) -> Option<String> {
        match model {
            ModelRef::None => None,
            ModelRef::Precached(i) => self.names.borrow().get(i).cloned(),
            ModelRef::Client(path) => Some((*path).to_string()),
        }
    }
}

impl FxWorld for MapFxWorld {
    fn frame_count(&self, model: &ModelRef) -> u32 {
        let Some(path) = self.path_of(model) else {
            return 1;
        };
        if !path.to_ascii_lowercase().ends_with(".spr") {
            return 1;
        }
        if let Some(n) = self.frames.borrow().get(&path) {
            return *n;
        }
        let count = self
            .vfs
            .as_ref()
            .and_then(|vfs| GoldSrcSprite::load(vfs, &path).ok())
            .map_or(1, |s| s.entries.len().max(1) as u32);
        self.frames.borrow_mut().insert(path, count);
        count
    }

    fn trace_line(&self, from: Vec3, to: Vec3) -> Option<FxTrace> {
        let tr = self.collision.as_ref()?.trace_world(from, to, Hull::Point);
        (tr.fraction < 1.0).then_some(FxTrace {
            fraction: tr.fraction,
            end: tr.end_pos,
            normal: tr.plane_normal,
        })
    }

    fn point_solid(&self, point: Vec3) -> bool {
        self.collision
            .as_ref()
            .is_some_and(|c| c.point_contents(point, Hull::Point) == CONTENTS_SOLID)
    }
}

/// Whether the first-person weapon model is drawn mirrored (retail client.dll
/// `StudioDrawModel` + `StudioSetupBones` for the viewmodel, `cstrike`): the knife inverts the
/// `cl_righthand` setting for the draw (its `v_knife.mdl` is authored the other way round), and
/// a model drawn while holding a shield is never mirrored. Only the model is mirrored (a Y flip of
/// the bone matrices); the idle/bob/view angles are the same for both hands (`V_CalcGunAngle` and
/// `V_AddIdle` never read `cl_righthand`).
pub fn viewmodel_is_mirrored(
    cl_righthand: bool,
    holding_knife: bool,
    holding_shield: bool,
) -> bool {
    let effective = if holding_knife {
        !cl_righthand
    } else {
        cl_righthand
    };
    effective && !holding_shield
}

/// What the shell knows that the connection does not.
#[derive(Debug, Clone)]
pub struct ViewInputs {
    /// The session clock, the one the connection was pumped with.
    pub now: f64,
    /// Real seconds since the last frame.
    pub frametime: f64,
    /// `cl_righthand`.
    pub right_hand: bool,
    /// `r_drawviewmodel`.
    pub draw_viewmodel: bool,
    /// `r_traceglow`: glow sprites are occluded by studio models as well.
    pub trace_glow: bool,
    /// `CL_IsThirdPerson`: the camera is behind the player, who is drawn (with the `p_` weapon).
    pub third_person: bool,
    /// The fov when the server does not send one.
    pub default_fov: f32,
    pub viewmodel_fov: f32,
    pub cl_bob: f32,
    pub cl_bobcycle: f32,
    pub cl_bobup: f32,
    pub cl_rollangle: f32,
    pub cl_rollspeed: f32,
    pub cl_viewmodel_lag: f32,
    pub cl_weather: bool,
    /// `cl_weather` density tier (`1..=3`, default `1`). Ignored when `cl_weather == false`.
    pub cl_weather_density: u8,
    pub sv_cheats: bool,
    pub sv_showimpacts: i32,
    pub sv_showhitboxes: bool,
    /// Spectator / demo X-Ray (`spec_xray`), strictly gated in `ViewBuilder`.
    pub spec_xray: bool,
    /// `spec_pip`: spectator picture-in-picture inset mode (0 off .. 4 map chase).
    pub spec_pip: i32,
    /// Server `cl.time` (`conn.frames().clock.time as f32`) for remote entity `studio_frame`
    /// and sequence crossfade timing (`None` falls back to `conn.frames().clock.time` or `now as f32`).
    pub cl_time: Option<f32>,
    /// Active `svc_setview` camera entity (`None` or local player entity uses 1st-person eye).
    pub view_entity: Option<u16>,
    /// Locally predicted `EV_WeaponAnimation(seq, body)` events emitted on first-time client
    /// weapon prediction (`cl_lw 1`), restarting even consecutive identical sequences.
    pub predicted_view_anims: Vec<(i32, i32)>,
    /// Client-side weapon prediction (`cl_lw`, default `true`).
    pub cl_lw: bool,
    /// `cl_corpsestay`: seconds dead `ClCorpse` bodies remain before fading out (default `600.0`).
    pub corpsestay: f32,
    /// The retail `tracer*` cvars (`TE_TRACER`).
    pub tracer: crate::render::particles::TracerParams,
}

impl Default for ViewInputs {
    fn default() -> Self {
        Self {
            now: 0.0,
            frametime: 0.016,
            right_hand: true,
            draw_viewmodel: true,
            trace_glow: false,
            third_person: false,
            default_fov: 90.0,
            viewmodel_fov: 90.0,
            cl_bob: 0.01,
            cl_bobcycle: 0.8,
            cl_bobup: 0.5,
            cl_rollangle: 2.0,
            cl_rollspeed: 200.0,
            cl_viewmodel_lag: 1.0,
            cl_weather: true,
            cl_weather_density: 1,
            sv_cheats: false,
            sv_showimpacts: 0,
            sv_showhitboxes: false,
            spec_xray: false,
            spec_pip: 0,
            cl_time: None,
            view_entity: None,
            predicted_view_anims: Vec::new(),
            cl_lw: true,
            corpsestay: 600.0,
            tracer: crate::render::particles::TracerParams::default(),
        }
    }
}

/// The first-person weapon.
#[derive(Debug, Clone, PartialEq)]
pub struct ViewmodelView {
    pub path: String,
    pub sequence: i32,
    pub body: i32,
    /// Client time the sequence started.
    pub animtime: f32,
    /// Mirrors the viewmodel for right-handed display (`cl_righthand`); CS 1.6 `v_*.mdl`
    /// models are authored left-handed.
    pub right_hand: bool,
}

/// Retail conveyor encoding (`CFuncConveyor::UpdateSpeed`, read by the engine's `SURF_CONVEYOR`
/// path): `rendercolor` = (negate flag, speed*16 high byte, speed*16 low byte). Returns the signed
/// belt speed in texels per second (positive scrolls the texture toward -S).
pub(crate) fn conveyor_scroll_speed(rendercolor: [u8; 3]) -> f32 {
    let code = (u32::from(rendercolor[1]) << 8) | u32::from(rendercolor[2]);
    let speed = code as f32 / 16.0;
    if rendercolor[0] != 0 { -speed } else { speed }
}

/// Counts of what a frame holds, for the net graph and the tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ViewStats {
    pub entities: usize,
    pub brush: usize,
    pub studio: usize,
    pub sprites: usize,
    pub tempents: usize,
    pub beams: usize,
}

/// Everything a frame draws, apart from the HUD.
#[derive(Debug, Clone)]
pub struct FrameView {
    pub scene: SceneFrame,
    pub eye: Vec3,
    pub punch: Vec3,
    pub fov: f32,
    pub bob: f32,
    pub roll_deg: f32,
    /// `pfnApplyShake`: added to the view origin.
    pub shake_origin: Vec3,
    /// `pfnApplyShake`: added to the view roll (degrees).
    pub shake_roll: f32,
    pub viewmodel_lag: Vec3,
    pub underwater_tint: Option<[f32; 4]>,
    pub underwater_fov_delta: f32,
    pub viewmodel: Option<ViewmodelView>,
    pub beams: Vec<FxBeam>,
    pub points: Vec<FxPoint>,
    pub lights: GpuLightsUniform,
    pub elights: Vec<DynamicLight>,
    pub decals: Vec<DecalSpawn>,
    pub lightstyles: [f32; 64],
    pub fog: Option<([f32; 3], f32)>,
    pub anim_sounds: Vec<String>,
    pub listener_right: Vec3,
    pub waterlevel: u8,
    /// Flat `entity_index -> Option<Vec3>` position table sized to `max_edicts` (`O(1)` lookup, zero hashing).
    pub entity_positions: Vec<Option<Vec3>>,
    pub impact_sounds: Vec<SoundStart>,
    pub radio_audio: Vec<(u8, String, u8)>,
    pub reload_sounds: Vec<(u8, u8)>,
    pub custom_decals: HashMap<u8, CustomDecalInfo>,
    pub alive: bool,
    pub observer_mode: i32,
    /// Observed target entity index (`cd.iuser2`), 0 when roaming or alive.
    pub observed_target: u8,
    /// Camera of the spectator picture-in-picture 3D inset (main overview modes 5/6 with
    /// `spec_pip` 1 or 2 and a remote observed target), `None` otherwise.
    pub inset_pose: Option<crate::spectator_inset::InsetPose>,
    /// Whether this frame was built from `DemoPlayer` (`.dem` playback).
    pub is_demo: bool,
    /// Active weapon short names per 1-based player entity index (`p_*.mdl` -> e.g. `"ak47"`).
    pub player_weapons: BTreeMap<u8, String>,
    /// Override camera angles `(pitch, yaw, roll)` when `svc_setview` points to a non-local
    /// camera entity (`trigger_camera` on `cs_assault` / `cs_militia`).
    pub view_angles_override: Option<Vec3>,
    /// Latched `prevseqblending` pairs `(entity_index, prevseqblending)` for entities currently
    /// crossfading from `latched.prevsequence`.
    pub prev_seq_blendings: Vec<(u16, [u8; 2])>,
    pub stats: ViewStats,
}

fn empty_scene_frame() -> SceneFrame {
    SceneFrame {
        time: 0.0,
        view: ViewBasis::from_angles(Vec3::ZERO, Vec3::ZERO),
        entities: Vec::new(),
        shadows: Vec::new(),
    }
}

impl Default for FrameView {
    fn default() -> Self {
        Self {
            scene: empty_scene_frame(),
            eye: Vec3::ZERO,
            punch: Vec3::ZERO,
            fov: 90.0,
            bob: 0.0,
            roll_deg: 0.0,
            shake_origin: Vec3::ZERO,
            shake_roll: 0.0,
            viewmodel_lag: Vec3::ZERO,
            underwater_tint: None,
            underwater_fov_delta: 0.0,
            viewmodel: None,
            beams: Vec::new(),
            points: Vec::new(),
            lights: GpuLightsUniform::default(),
            elights: Vec::new(),
            decals: Vec::new(),
            lightstyles: [1.0; 64],
            fog: None,
            anim_sounds: Vec::new(),
            listener_right: Vec3::Y,
            waterlevel: 0,
            entity_positions: Vec::new(),
            impact_sounds: Vec::new(),
            radio_audio: Vec::new(),
            reload_sounds: Vec::new(),
            custom_decals: HashMap::new(),
            alive: false,
            observer_mode: 0,
            observed_target: 0,
            inset_pose: None,
            is_demo: false,
            player_weapons: BTreeMap::new(),
            view_angles_override: None,
            prev_seq_blendings: Vec::new(),
            stats: ViewStats::default(),
        }
    }
}

impl FrameView {
    /// `O(1)` lookup of an entity's world position for this frame (zero hashing).
    #[inline]
    pub fn entity_position(&self, entity: u16) -> Option<Vec3> {
        self.entity_positions
            .get(usize::from(entity))
            .copied()
            .flatten()
    }

    /// Moves `self.scene` out for submission to [`Renderer::set_entity_scene`](crate::render::Renderer::set_entity_scene)
    /// without allocating a replacement buffer. Pair with [`Self::restore_scene`] after rendering
    /// so `entities` / `shadows` `Vec` capacities persist across frames.
    pub fn take_scene(&mut self) -> SceneFrame {
        std::mem::replace(&mut self.scene, empty_scene_frame())
    }

    /// Reinstalls a previously taken [`SceneFrame`] so its `Vec` capacities are reused next frame.
    pub fn restore_scene(&mut self, scene: SceneFrame) {
        self.scene = scene;
    }

    /// Clears per-frame vectors while preserving heap allocations for zero-alloc reuse.
    fn clear_for_reuse(&mut self) {
        self.scene.entities.clear();
        self.scene.shadows.clear();
        self.beams.clear();
        self.points.clear();
        self.elights.clear();
        self.decals.clear();
        self.anim_sounds.clear();
        self.entity_positions.fill(None);
        self.impact_sounds.clear();
        self.radio_audio.clear();
        self.reload_sounds.clear();
        self.view_angles_override = None;
        self.inset_pose = None;
        self.prev_seq_blendings.clear();
        self.stats = ViewStats::default();
    }
}

/// What a beam endpoint lookup needs of the frame.
struct BeamPointCtx<'a> {
    positions: &'a [Option<Vec3>],
    scene_entities: &'a [RenderEntity],
    local: Option<u16>,
    eye: Vec3,
    entity_time: f32,
}

#[derive(Debug, Clone)]
struct ActiveGlow {
    die: f64,
    origin: Vec3,
    size: f32,
    color: [f32; 4],
}

#[derive(Debug, Clone, Copy)]
struct ViewAnimState {
    sequence: i32,
    body: i32,
    started: f32,
    generation: u64,
}

#[derive(Debug, Clone)]
struct ActiveCorpse {
    model_path: String,
    origin: Vec3,
    angles: Vec3,
    sequence: i32,
    body: i32,
    player_id: u8,
    spawn_time: f64,
    anim_offset_sec: f32,
}

/// A brush entity bullets can hit this frame.
#[derive(Debug, Clone, Copy)]
struct BulletBrushTarget {
    entity: u16,
    model: u16,
    /// `rendermode == kRenderNormal`: an opaque brush takes `{shot1..5`, any other `{bproof1`.
    plain: bool,
    /// `physent_t::classnumber` (`entity_state_t::playerclass`, 1 marks a decalable breakable).
    /// The retail `cstrike/delta.lst` does not put `playerclass` on the wire, so the client
    /// always sees 0 and the `{break%i` decal is unreachable with real servers.
    classnumber: u8,
    collider: BrushCollider,
}

/// What a bullet trace hit: the world, or the brush entity `brush` indexes in the frame's targets.
#[derive(Debug, Clone, Copy)]
struct BulletTrace {
    fraction: f32,
    pos: Vec3,
    normal: Vec3,
    start_solid: bool,
    all_solid: bool,
    entity: u16,
    model: u16,
    plain: bool,
    classnumber: u8,
    brush: Option<usize>,
}

/// The smoke colour and size `EV_HLDM_FireBullets` keeps between the pellets of one call.
#[derive(Debug, Clone, Copy)]
struct ImpactStyle {
    rgb: [u8; 3],
    scale: f32,
}

/// A `wall_puff` smoke sprite (`EV_HLDM_CreateSmoke` type 2).
#[derive(Debug, Clone, Copy)]
struct ActiveWallPuff {
    sprite: &'static str,
    origin: Vec3,
    vel: Vec3,
    born: f64,
    die: f64,
    scale: f32,
    rgb: [u8; 3],
}

/// The wind the wall puffs share (`client.dll` statics): the build-up of each axis and its sign.
#[derive(Debug, Clone, Copy, Default)]
struct WallPuffWind {
    acc: [f32; 2],
    dir: [u8; 2],
}

#[derive(Debug, Clone, Copy)]
struct ActiveWeatherSplash {
    origin: Vec3,
    born: f64,
    die: f64,
    scale: f32,
}

#[derive(Debug, Clone, Copy)]
struct ActiveMuzzleFlash {
    source_entity: u16,
    attachment: u8,
    sprite_path: &'static str,
    origin: Vec3,
    roll_deg: f32,
    scale: f32,
    frame: f32,
    die: f64,
}

struct CachedSeqMeta {
    fps: f32,
    num_frames: usize,
    num_blends: usize,
    looping: bool,
    linearmovement: Vec3,
    events: Vec<MdlSeqEvent>,
}

/// Parses GoldSrc `5001`/`5011`/`5021`/`5031` muzzleflash event `options` (e.g. `"22"`, `"31"`,
/// `"11"`) into `(sprite_path, scale)`: tens digit * `0.1` (`>= 0.1`) for scale, units digit
/// selects `sprites/muzzleflash1..4.spr`.
pub fn parse_muzzleflash_options(options: &str) -> (&'static str, f32) {
    let raw: i32 = options.trim().parse().unwrap_or(11);
    let tens = (raw / 10).max(1);
    let scale = (tens as f32) * 0.1;
    let sprite = match raw % 10 {
        2 => MUZZLEFLASH_SPRITES[1],
        3 => MUZZLEFLASH_SPRITES[2],
        4 => MUZZLEFLASH_SPRITES[3],
        _ => MUZZLEFLASH_SPRITES[0],
    };
    (sprite, scale)
}

/// Converts GoldSrc wire `latched.prevframe` (`0.0..255.0` byte scale) into the sequence's
/// actual frame index `(prevframe / 256.0) * (prev_num_frames - 1)`.
pub fn prev_sequence_frame_index(prevframe: f32, prev_num_frames: usize) -> f32 {
    if !prevframe.is_finite() || prev_num_frames <= 1 {
        return 0.0;
    }
    (prevframe.clamp(0.0, 255.0) / 256.0) * (prev_num_frames.saturating_sub(1) as f32)
}

/// Resolves a `ClCorpse` player model name (`"urban"`, `"leet"`, or full `"models/...mdl"`)
/// into a normalized VFS studio model path.
pub fn resolve_corpse_model_path(model: &str) -> Option<String> {
    let trimmed = model.trim().replace('\\', "/");
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".mdl") {
        if lower.starts_with("models/") {
            Some(lower)
        } else {
            Some(format!("models/{lower}"))
        }
    } else if lower
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Some(format!("models/player/{lower}/{lower}.mdl"))
    } else {
        None
    }
}

fn third_person_muzzle_sprite(pmodel_name: Option<&str>) -> &'static str {
    let Some(name) = pmodel_name else {
        return MUZZLEFLASH_SPRITES[0];
    };
    let lower = name.to_ascii_lowercase();
    let is_rifle = [
        "p_ak47", "p_m4a1", "p_aug", "p_sg552", "p_famas", "p_galil", "p_m249", "p_sg550",
        "p_g3sg1", "p_p90",
    ]
    .iter()
    .any(|k| lower.contains(k));
    if is_rifle {
        MUZZLEFLASH_SPRITES[1]
    } else {
        MUZZLEFLASH_SPRITES[0]
    }
}

/// Client-side 3rd-person player gait state matching `CGameStudioModelRenderer`
/// (`StudioEstimateGait` / `StudioProcessGait` / `StudioPlayerBlend`).
#[derive(Debug, Clone, Copy)]
pub struct PlayerGaitState {
    pub gait_frame: f32,
    pub gait_yaw: f32,
    pub gait_movement: f32,
    pub prev_gait_origin: Vec3,
    pub yaw_modifier: f32,
    pub last_gait_seq: i32,
    /// `cl_gaitestimation`: estimate movement from origin deltas (`true`) or take it from the
    /// entity velocity (`false`).
    pub estimate_from_origin: bool,
    /// `curstate.velocity` for the `cl_gaitestimation 0` path.
    pub entity_velocity: Vec3,
}

impl PlayerGaitState {
    pub fn new(origin: Vec3, yaw: f32, gait_frame: f32, gait_seq: i32) -> Self {
        Self {
            gait_frame,
            gait_yaw: yaw,
            gait_movement: 0.0,
            prev_gait_origin: origin,
            yaw_modifier: 0.05,
            last_gait_seq: gait_seq,
            estimate_from_origin: true,
            entity_velocity: Vec3::ZERO,
        }
    }
}

#[inline]
fn wrap_angle_180(mut a: f32) -> f32 {
    a %= 360.0;
    if a > 180.0 {
        a -= 360.0;
    } else if a < -180.0 {
        a += 360.0;
    }
    a
}

/// Port of `CGameStudioModelRenderer::StudioPlayerBlend` (`GameStudioModelRenderer.cpp`):
/// maps packed player pitch (`angles.x = -v_angle.x / 3`, range `±15°`) into `[0..=255]`
/// (`0` = looking up, `127` = level, `255` = looking down for CS 1.6 3x3 aim rows).
pub fn studio_player_blend(pitch_packed: f32) -> u8 {
    let range = (pitch_packed * 3.0).trunc();
    let v = if range <= -45.0 {
        255
    } else if range >= 45.0 {
        0
    } else {
        ((45.0 - range) * (255.0 / 90.0)) as i32
    };
    v.clamp(0, 255) as u8
}

/// Port of `CGameStudioModelRenderer::StudioEstimateGait`: estimates horizontal movement distance
/// and leg heading `gait_yaw` from frame-to-frame origin deltas.
pub fn studio_estimate_gait(st: &mut PlayerGaitState, origin: Vec3, angles_y: f32, dt: f32) {
    let dt = dt.clamp(0.0, 1.0);
    if dt <= 0.0 {
        st.gait_movement = 0.0;
        return;
    }
    let mut est_vel;
    if st.estimate_from_origin {
        est_vel = origin - st.prev_gait_origin;
        st.prev_gait_origin = origin;
        est_vel.z = 0.0;
        st.gait_movement = est_vel.length();
        if st.gait_movement / dt < 5.0 {
            st.gait_movement = 0.0;
            est_vel.x = 0.0;
            est_vel.y = 0.0;
        }
    } else {
        // HLSDK `StudioEstimateGait`, `cl_gaitestimation 0`: `curstate.velocity * dt`.
        est_vel = st.entity_velocity;
        st.prev_gait_origin = origin;
        est_vel.z = 0.0;
        st.gait_movement = est_vel.length() * dt;
    }
    if est_vel.x == 0.0 && est_vel.y == 0.0 {
        let mut yaw_diff = wrap_angle_180(angles_y - st.gait_yaw);
        let yaw = yaw_diff;
        if (-5.0..=5.0).contains(&yaw) {
            st.yaw_modifier = 0.05;
        } else if !(-90.0..=90.0).contains(&yaw) {
            st.yaw_modifier = 3.5;
        }
        if dt < 0.25 {
            yaw_diff *= dt * st.yaw_modifier;
        } else {
            yaw_diff *= dt;
        }
        if yaw_diff.abs() < 0.05 {
            yaw_diff = 0.0;
        }
        st.gait_yaw = wrap_angle_180(st.gait_yaw + yaw_diff);
        st.gait_movement = 0.0;
    } else {
        st.gait_yaw = est_vel.y.atan2(est_vel.x).to_degrees().clamp(-180.0, 180.0);
    }
}

/// Default `urban.mdl` / CS 1.6 gait sequence metadata `(fps, num_frames, looping, linearmovement.x)`
/// used when VFS is absent in synthetic tests.
fn default_player_gait_seq(gait_seq: i32) -> (f32, usize, bool, f32) {
    match gait_seq {
        1 => (15.0, 61, true, 0.0),      // idle1
        2 => (10.0, 31, true, 0.0),      // crouch_idle
        3 => (30.0, 33, true, 64.0),     // walk
        4 => (60.0, 37, true, 150.0),    // run
        5 => (30.0, 31, true, 75.0),     // crouchrun
        6 | 7 => (30.0, 61, false, 0.0), // jump / longjump
        8 => (30.0, 51, true, 0.0),      // swim
        9 => (24.0, 61, true, 0.0),      // treadwater
        _ => (30.0, 32, true, 0.0),
    }
}

/// Port of `CGameStudioModelRenderer::StudioProcessGait`: computes leg heading `gait_yaw`,
/// 9-way `[yaw_blend, pitch_blend]`, spine yaw controllers, and velocity-locked `gait_frame`.
///
/// When `upper_num_blends == 9` (all retail CS 1.6 3x3 aim-grid player models), torso yaw+pitch
/// is driven via `blending[0..1]` and `controllers` stays neutral `[127; 4]` to prevent 2x torso
/// over-rotation; 1/2-blend HL1 `player.mdl` uses `controllers` spine twist.
#[allow(clippy::too_many_arguments)]
pub fn studio_process_gait_for_blends(
    st: &mut PlayerGaitState,
    origin: Vec3,
    angles: Vec3,
    gait_seq: i32,
    framerate: f32,
    dt: f32,
    seq_meta: Option<(f32, usize, bool, f32)>,
    upper_num_blends: usize,
) -> (f32, [u8; 2], [u8; 4], f32) {
    let dt = dt.clamp(0.0, 1.0);
    studio_estimate_gait(st, origin, angles.y, dt);

    let (fps, num_frames, looping, linear_x) =
        seq_meta.unwrap_or_else(|| default_player_gait_seq(gait_seq));

    if st.last_gait_seq != gait_seq {
        if !looping {
            st.gait_frame = 0.0;
        }
        st.last_gait_seq = gait_seq;
    }

    let mut yaw = wrap_angle_180(angles.y - st.gait_yaw);
    if st.gait_movement != 0.0 {
        if yaw > 120.0 {
            st.gait_yaw = wrap_angle_180(st.gait_yaw - 180.0);
            st.gait_movement = -st.gait_movement;
            yaw -= 180.0;
        } else if yaw < -120.0 {
            st.gait_yaw = wrap_angle_180(st.gait_yaw + 180.0);
            st.gait_movement = -st.gait_movement;
            yaw += 180.0;
        }
    }

    let yaw_norm = ((yaw / 90.0) * 128.0 + 127.0).clamp(0.0, 255.0);
    let blend_yaw = (255.0 - yaw_norm).clamp(0.0, 255.0) as u8;
    let blend_pitch = studio_player_blend(angles.x);
    let controllers = if upper_num_blends == 9 {
        [127, 127, 127, 127]
    } else {
        let spine_ctrl = yaw_norm as u8;
        [spine_ctrl, spine_ctrl, spine_ctrl, spine_ctrl]
    };

    let nf = num_frames.max(1);
    if linear_x > 0.0 {
        st.gait_frame += (st.gait_movement / linear_x) * (nf as f32);
    } else {
        st.gait_frame += framerate.max(0.0) * fps * dt;
    }

    if nf <= 1 {
        st.gait_frame = 0.0;
    } else if looping {
        let span = (nf - 1) as f32;
        st.gait_frame = st.gait_frame.rem_euclid(span);
    } else {
        st.gait_frame = st.gait_frame.clamp(0.0, (nf - 1) as f32);
    }

    (
        st.gait_yaw,
        [blend_yaw, blend_pitch],
        controllers,
        st.gait_frame,
    )
}

/// Port of `CGameStudioModelRenderer::StudioProcessGait` (1/2-blend HL1 default controller mode).
pub fn studio_process_gait(
    st: &mut PlayerGaitState,
    origin: Vec3,
    angles: Vec3,
    gait_seq: i32,
    framerate: f32,
    dt: f32,
    seq_meta: Option<(f32, usize, bool, f32)>,
) -> (f32, [u8; 2], [u8; 4], f32) {
    studio_process_gait_for_blends(st, origin, angles, gait_seq, framerate, dt, seq_meta, 1)
}

/// Normalizes `.mdl` `5004` sound event paths (`\weapons\ak47_clipout.wav` or
/// `sound/weapons/ak47_clipout.wav` -> `weapons/ak47_clipout.wav`).
pub fn normalize_mdl_event_sound(raw: &str) -> String {
    let replaced = raw.trim().replace('\\', "/");
    let stripped = replaced.trim_start_matches('/');
    if stripped.len() >= 6 && stripped[..6].eq_ignore_ascii_case("sound/") {
        stripped[6..].to_string()
    } else {
        stripped.to_string()
    }
}

/// Builds frames. Keeps what outlives one: the model registry, running beams, particles, dlights,
/// decals, player gait animation state, and the viewmodel animation + lag state.
pub struct ViewBuilder {
    models: ModelRegistry,
    models_key: u64,
    client_models: Vec<String>,
    brush_bounds: Vec<(Vec3, Vec3)>,
    names: Rc<RefCell<BTreeMap<u16, String>>>,
    glows: Vec<ActiveGlow>,
    dlights: DLightPool,
    particles: ParticleSystem,
    beam_sys: BeamSystem,
    pending_decals: Vec<DecalSpawn>,
    lag_state: ViewModelLagState,
    stair_smooth: StairSmoothState,
    bob_state: BobState,
    player_gaits: HashMap<u16, PlayerGaitState>,
    vm_seq_cache: HashMap<String, Vec<CachedSeqMeta>>,
    hitbox_models: HashMap<String, Option<Arc<StudioModel>>>,
    palette: Option<[u8; 768]>,
    last_vm_frame: f32,
    last_vm_seq: i32,
    last_vm_path: String,
    last_vm_animtime: f32,
    last_vm_gen: u64,
    vm_anim_gen: u64,
    last_vm_anim_path: String,
    vfs: Option<Vfs>,
    collision: Option<Arc<WorldCollision>>,
    bsp: Option<Arc<BspMap>>,
    materials: MaterialTable,
    anim: Option<ViewAnimState>,
    last_weaponanim: i32,
    last_viewmodel: i32,
    last_foot_origin: Option<Vec3>,
    corpses: Vec<ActiveCorpse>,
    last_hud_corpse_len: usize,
    muzzle_flashes: Vec<ActiveMuzzleFlash>,
    weather_splashes: Vec<ActiveWeatherSplash>,
    wall_puffs: Vec<ActiveWallPuff>,
    puff_wind: WallPuffWind,
    puff_rng: FxRandom,
    puff_clock: f64,
    puff_step_acc: f64,
    // Persistent scratch buffers reused across frames (zero steady-state heap allocations).
    /// `(origin, quad scale)`: 20 for a player, 12 for a hostage.
    shadow_origins_scratch: Vec<(Vec3, f32)>,
    player_model_handles: [Option<ModelHandle>; 32],
    player_model_extra: Vec<(u8, ModelHandle)>,
    player_model_path_buf: String,
    vm_path_scratch: String,
    vm_key_scratch: String,
    pmodel_short_cache: HashMap<ModelHandle, Option<String>>,
    /// `cl_gaitestimation`, refreshed each frame from the console variables.
    gait_estimation: bool,
    /// `cl_entity_t.mouth.mouthopen` per entity number (audio-thread lip sync), see
    /// [`ViewBuilder::set_entity_mouths`].
    entity_mouths: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct ViewCvarSnapshot {
    cl_minmodels: bool,
    cl_min_ct: i32,
    cl_min_t: i32,
    cl_shadows: bool,
    spec_xray: bool,
}

impl Default for ViewCvarSnapshot {
    fn default() -> Self {
        Self {
            cl_minmodels: false,
            cl_min_ct: 2,
            cl_min_t: 1,
            cl_shadows: true,
            spec_xray: false,
        }
    }
}

impl ViewCvarSnapshot {
    fn from_cvars(cvars: Option<&ClientCvars>) -> Self {
        match cvars {
            Some(c) => Self {
                cl_minmodels: c.float("cl_minmodels") != 0.0,
                cl_min_ct: c.float("cl_min_ct") as i32,
                cl_min_t: c.float("cl_min_t") as i32,
                cl_shadows: c.float("cl_shadows") != 0.0,
                spec_xray: c.float("spec_xray") != 0.0,
            },
            None => Self::default(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ClientDataSnapshot {
    origin: Vec3,
    view_ofs: Vec3,
    velocity: Vec3,
    punchangle: Vec3,
    fov: f32,
    weaponanim: i32,
    viewmodel: i32,
    alive: bool,
    dead: bool,
    observer_mode: i32,
    observed_target: u8,
    /// `PLAYER_HOLDING_SHIELD` in `iuser3`.
    holding_shield: bool,
}

impl ClientDataSnapshot {
    fn from_cd(cd: &cs_proto48::delta::GoldSrcClientData) -> Self {
        Self {
            origin: cd.origin,
            view_ofs: cd.view_ofs,
            velocity: cd.velocity,
            punchangle: cd.punchangle,
            fov: cd.fov,
            weaponanim: cd.weaponanim,
            viewmodel: cd.viewmodel,
            alive: is_client_alive(cd),
            dead: cd.deadflag != 0 || cd.health <= 0.0,
            observer_mode: cd.iuser1,
            observed_target: u8::try_from(cd.iuser2.max(0)).unwrap_or(0),
            holding_shield: (cd.iuser3 & cs_clientcore::weapons_predict::PLAYER_HOLDING_SHIELD)
                != 0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PredictionSnapshot {
    predicted: bool,
    simorg: Vec3,
    viewheight: Vec3,
    simvel: Vec3,
    punchangle: Vec3,
    onground: i32,
    watertype: i32,
    waterlevel: i32,
    effects: i32,
    weapon_fov: f32,
    weapon_anim: i32,
    weapon_viewmodel: i32,
    weapon_id: i32,
    holding_shield: bool,
    standing_on: Option<u16>,
}

impl PredictionSnapshot {
    fn from_prediction(p: &Prediction) -> Self {
        Self {
            predicted: p.predicted,
            simorg: p.simorg,
            viewheight: p.viewheight,
            simvel: p.simvel,
            punchangle: p.punchangle,
            onground: p.onground,
            watertype: p.watertype,
            waterlevel: p.waterlevel,
            effects: p.effects,
            weapon_fov: p.weapon.fov,
            weapon_anim: p.weapon.weaponanim,
            weapon_viewmodel: p.weapon.viewmodel,
            weapon_id: p.weapon.weapon_id,
            holding_shield: p.holding_shield,
            standing_on: p.standing_on(),
        }
    }
}

/// Zero-alloc lookup for `\key\value` pairs in a GoldSrc info string (`InfoString::parse` parity).
fn info_value<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    let trimmed = raw.strip_prefix('\\').unwrap_or(raw);
    let mut parts = trimmed.split('\\');
    while let Some(k) = parts.next() {
        if k.is_empty() {
            break;
        }
        let v = parts.next().unwrap_or("");
        if k.eq_ignore_ascii_case(key) {
            return Some(v);
        }
    }
    None
}

fn register_client_model_slot(client_models: &mut Vec<String>, path: &str) -> Option<usize> {
    if let Some(slot) = client_models.iter().position(|p| p == path) {
        return Some(slot);
    }
    if client_models.len() >= 256 {
        return None;
    }
    client_models.push(path.to_string());
    Some(client_models.len() - 1)
}

fn resolve_eye_and_vm(
    cd: Option<ClientDataSnapshot>,
    prediction: Option<PredictionSnapshot>,
) -> (Vec3, Vec3, f32, bool, i32, i32, i32) {
    match cd {
        Some(cd) => {
            let alive = cd.alive;
            let observer_mode = cd.observer_mode;
            let (pred_eye, pred_punch, pred_fov, pred_anim, pred_vm) = match prediction {
                Some(p) if p.predicted && alive && observer_mode == 0 => (
                    p.simorg + p.viewheight,
                    p.punchangle,
                    if p.weapon_fov > 0.0 {
                        p.weapon_fov
                    } else {
                        cd.fov
                    },
                    p.weapon_anim,
                    if p.weapon_viewmodel > 0 {
                        p.weapon_viewmodel
                    } else {
                        cd.viewmodel
                    },
                ),
                Some(p) if p.predicted => (
                    p.simorg + p.viewheight,
                    p.punchangle,
                    cd.fov,
                    cd.weaponanim,
                    cd.viewmodel,
                ),
                _ => (
                    cd.origin + cd.view_ofs,
                    cd.punchangle,
                    cd.fov,
                    cd.weaponanim,
                    cd.viewmodel,
                ),
            };
            (
                pred_eye,
                pred_punch,
                pred_fov,
                alive,
                observer_mode,
                pred_anim,
                pred_vm,
            )
        }
        None => (Vec3::ZERO, Vec3::ZERO, 0.0, false, 0, 0, 0),
    }
}

fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

impl Default for ViewBuilder {
    fn default() -> Self {
        Self::new()
    }
}

const FL_SPECTATOR: u32 = 1 << 12;
const WEAPON_SUIT_BIT: u32 = 1 << 31;

#[derive(Debug, Clone, PartialEq, Eq)]
enum SpecXrayPolicy {
    Disabled,
    AllTeams,
    TeamOnly(String),
}

impl SpecXrayPolicy {
    fn allows(&self, team: &str, team_id: i16) -> bool {
        let norm = normalize_player_team(team, team_id);
        match self {
            Self::Disabled => false,
            Self::AllTeams => matches!(norm, Some("CT" | "TERRORIST")),
            Self::TeamOnly(own) => norm.is_some_and(|t| t == own),
        }
    }
}

/// The hit callback of the wall-puff smoke (`client.dll` `sub_10002DC0`): with `d` the unit
/// velocity and `n` the plane normal, the new velocity is `(d x n) x n` times
/// `min(speed, 2000) * 1.5`, the surface-tangent part of the old direction reversed.
fn wall_puff_hit_velocity(vel: Vec3, normal: Vec3) -> Vec3 {
    let speed = vel.length();
    let dir = if speed == 0.0 {
        Vec3::ZERO
    } else {
        vel / speed
    };
    dir.cross(normal).cross(normal) * (speed.min(2000.0) * 1.5)
}

fn normalize_player_team(team: &str, team_id: i16) -> Option<&'static str> {
    if team.eq_ignore_ascii_case("CT") {
        Some("CT")
    } else if team.eq_ignore_ascii_case("TERRORIST") {
        Some("TERRORIST")
    } else if team.eq_ignore_ascii_case("SPECTATOR") {
        Some("SPECTATOR")
    } else if !team.is_empty() {
        None
    } else {
        match team_id {
            1 => Some("TERRORIST"),
            2 => Some("CT"),
            3 => Some("SPECTATOR"),
            _ => None,
        }
    }
}

fn evaluate_spec_xray_policy(
    enabled: bool,
    is_demo: bool,
    alive: bool,
    observer_mode: i32,
    local_number: Option<u16>,
    fx: &ClientEffects,
) -> SpecXrayPolicy {
    if !enabled {
        return SpecXrayPolicy::Disabled;
    }
    if is_demo {
        return SpecXrayPolicy::AllTeams;
    }
    // Strict anti-cheat gate: NEVER render X-Ray while local player is alive or not observing.
    if alive || observer_mode == 0 {
        return SpecXrayPolicy::Disabled;
    }
    let Some(local_id) = local_number.and_then(|n| u8::try_from(n).ok()) else {
        return SpecXrayPolicy::Disabled;
    };
    let local_team = fx
        .hud
        .players
        .get(&local_id)
        .and_then(|s| normalize_player_team(&s.team, s.team_id));
    match local_team {
        Some("SPECTATOR") => SpecXrayPolicy::AllTeams,
        Some(team @ ("CT" | "TERRORIST")) => {
            let (forcecam, forcechasecam, fadetoblack) = fx.hud.force_cam.unwrap_or((0, 0, 0));
            if fadetoblack != 0 {
                SpecXrayPolicy::Disabled
            } else if forcecam != 0 || forcechasecam != 0 {
                SpecXrayPolicy::TeamOnly(team.to_string())
            } else {
                SpecXrayPolicy::AllTeams
            }
        }
        _ => SpecXrayPolicy::Disabled,
    }
}

fn weapon_short_from_pmodel(path: &str) -> Option<String> {
    let lower = path.to_ascii_lowercase();
    let file = lower.rsplit('/').next()?;
    let stem = file.strip_prefix("p_")?.strip_suffix(".mdl")?;
    let mapped = match stem {
        "mp5" => "mp5navy",
        other => other,
    };
    Some(mapped.to_string())
}

/// Resolve the forced player studio model path when `cl_minmodels != 0` from `TeamInfo` /
/// `ScoreAttrib` VIP bit and `cl_min_ct` / `cl_min_t` indices (`client.dll` `0x10105f08` table).
pub fn resolve_minmodel_path(
    team: &str,
    team_id: i16,
    attrib: u8,
    cl_min_ct: i32,
    cl_min_t: i32,
) -> Option<&'static str> {
    const SCORE_STATUS_VIP: u8 = 4;
    let is_t = team.eq_ignore_ascii_case("TERRORIST") || (team.is_empty() && team_id == 1);
    let is_ct = team.eq_ignore_ascii_case("CT") || (team.is_empty() && team_id == 2);
    if is_t {
        Some(match cl_min_t {
            5 => "models/player/guerilla/guerilla.mdl",
            6 => "models/player/arctic/arctic.mdl",
            8 => "models/player/terror/terror.mdl",
            11 => "models/player/militia/militia.mdl",
            _ => "models/player/leet/leet.mdl",
        })
    } else if is_ct {
        if (attrib & SCORE_STATUS_VIP) != 0 {
            return Some("models/player/vip/vip.mdl");
        }
        Some(match cl_min_ct {
            3 => "models/player/vip/vip.mdl",
            4 => "models/player/gsg9/gsg9.mdl",
            7 => "models/player/sas/sas.mdl",
            9 => "models/player/urban/urban.mdl",
            10 => "models/player/spetsnaz/spetsnaz.mdl",
            _ => "models/player/gign/gign.mdl",
        })
    } else {
        None
    }
}

/// GoldSrc `UpdateClientData` leaves `cd.deadflag == 0` and `cd.health == 100.0` while a
/// joining player sits on the intro camera, marking them with `FL_SPECTATOR` (`1 << 12`)
/// and omitting the HEV suit bit (`1 << WEAPON_SUIT`, bit 31). Observers set `cd.iuser1 != 0`.
pub(crate) fn is_client_alive(cd: &cs_proto48::delta::GoldSrcClientData) -> bool {
    cd.deadflag == 0
        && cd.health > 0.0
        && (cd.flags & FL_SPECTATOR) == 0
        && cd.iuser1 == 0
        && (cd.weapons & WEAPON_SUIT_BIT) != 0
}

impl ViewBuilder {
    /// World trace used to pull spectator chase cameras in front of walls: `Some(end)` on a hit.
    fn chase_trace(&self, from: Vec3, to: Vec3) -> Option<Vec3> {
        let coll = self.collision.as_ref()?;
        let tr = coll.trace_world(from, to, Hull::Point);
        (tr.fraction < 1.0 && !tr.start_solid && !tr.all_solid).then_some(tr.end_pos)
    }

    pub fn new() -> Self {
        Self {
            models: ModelRegistry::default(),
            models_key: 0,
            client_models: Vec::new(),
            brush_bounds: Vec::new(),
            names: Rc::new(RefCell::new(BTreeMap::new())),
            glows: Vec::new(),
            dlights: DLightPool::default(),
            particles: ParticleSystem::new(),
            beam_sys: BeamSystem::new(),
            pending_decals: Vec::new(),
            lag_state: ViewModelLagState::default(),
            stair_smooth: StairSmoothState::default(),
            bob_state: BobState::default(),
            player_gaits: HashMap::new(),
            vm_seq_cache: HashMap::new(),
            hitbox_models: HashMap::new(),
            palette: None,
            last_vm_frame: 0.0,
            last_vm_seq: -1,
            last_vm_path: String::new(),
            last_vm_animtime: -1.0,
            last_vm_gen: 0,
            vm_anim_gen: 0,
            last_vm_anim_path: String::new(),
            vfs: None,
            collision: None,
            bsp: None,
            materials: MaterialTable::default(),
            anim: None,
            last_weaponanim: -1,
            last_viewmodel: -1,
            last_foot_origin: None,
            corpses: Vec::new(),
            last_hud_corpse_len: 0,
            muzzle_flashes: Vec::new(),
            weather_splashes: Vec::new(),
            wall_puffs: Vec::new(),
            puff_wind: WallPuffWind::default(),
            puff_rng: FxRandom::new(0x57A1_1B0F),
            puff_clock: 0.0,
            puff_step_acc: 0.0,
            shadow_origins_scratch: Vec::new(),
            player_model_handles: [None; 32],
            player_model_extra: Vec::new(),
            player_model_path_buf: String::new(),
            vm_path_scratch: String::new(),
            vm_key_scratch: String::new(),
            pmodel_short_cache: HashMap::new(),
            gait_estimation: true,
            entity_mouths: Vec::new(),
        }
    }

    /// Provide world collision and VFS so client view building can trace flashlights, load
    /// `gfx/palette.lmp`, and read studio animation events.
    pub fn set_world_context(&mut self, collision: Option<Arc<WorldCollision>>, vfs: Option<Vfs>) {
        self.collision = collision;
        self.materials = vfs.as_ref().map(MaterialTable::load).unwrap_or_default();
        self.palette = vfs
            .as_ref()
            .and_then(|v| v.read_bytes("gfx/palette.lmp").ok())
            .and_then(|bytes| bytes.get(..768).and_then(|s| <[u8; 768]>::try_from(s).ok()));
        self.vfs = vfs;
        self.vm_seq_cache.clear();
        self.hitbox_models.clear();
    }

    fn resolve_palette_color(&self, index: u8) -> [u8; 3] {
        if let Some(pal) = &self.palette {
            let base = usize::from(index) * 3;
            [pal[base], pal[base + 1], pal[base + 2]]
        } else {
            goldsrc_palette_rgb(index)
        }
    }

    pub fn set_map_bsp(&mut self, bsp: Option<Arc<BspMap>>) {
        self.bsp = bsp;
    }

    /// The shared model names a [`MapFxWorld`] reads.
    pub fn names(&self) -> Rc<RefCell<BTreeMap<u16, String>>> {
        Rc::clone(&self.names)
    }

    /// Current resolved model registry.
    pub fn models(&self) -> &ModelRegistry {
        &self.models
    }

    /// Drops per-map scene state on map change (`changelevel`).
    pub fn reset_map(&mut self) {
        self.glows.clear();
        self.dlights.clear();
        self.particles.clear();
        self.beam_sys.clear();
        self.pending_decals.clear();
        self.bsp = None;
        self.lag_state.reset();
        self.stair_smooth.reset();
        self.bob_state.reset();
        self.player_gaits.clear();
        self.hitbox_models.clear();
        self.client_models.clear();
        self.anim = None;
        self.last_weaponanim = -1;
        self.last_viewmodel = -1;
        self.last_vm_frame = 0.0;
        self.last_vm_seq = -1;
        self.last_vm_path.clear();
        self.last_vm_animtime = -1.0;
        self.last_vm_gen = 0;
        self.vm_anim_gen = 0;
        self.last_vm_anim_path.clear();
        self.last_foot_origin = None;
        self.corpses.clear();
        self.last_hud_corpse_len = 0;
        self.muzzle_flashes.clear();
        self.weather_splashes.clear();
        self.wall_puffs.clear();
        self.models_key = 0;
        self.pmodel_short_cache.clear();
    }

    /// The submodel bounds of the loaded map, for the translucent sort centres.
    pub fn set_map_bounds(&mut self, collision: Option<&WorldCollision>) {
        self.brush_bounds = collision.map_or_else(Vec::new, |c| {
            (0..c.model_count())
                .filter_map(|m| c.model_bounds(m))
                .collect()
        });
        self.models_key = 0;
    }

    fn ensure_registry(&mut self, precache: &cs_clientcore::PrecacheTables) -> bool {
        let mut h = DefaultHasher::new();
        precache.models.len().hash(&mut h);
        for (i, e) in &precache.models {
            i.hash(&mut h);
            e.name.hash(&mut h);
        }
        self.client_models.hash(&mut h);
        self.brush_bounds.len().hash(&mut h);
        let key = h.finish();
        if key == self.models_key && !self.models.is_empty() {
            return false;
        }
        self.models_key = key;
        let mut names: Vec<String> = vec![String::new(); usize::from(CLIENT_MODEL_BASE)];
        for (&i, e) in &precache.models {
            if usize::from(i) < names.len() {
                names[usize::from(i)] = e.name.clone();
            }
        }
        names.extend(self.client_models.iter().cloned());
        let mut registry = ModelRegistry::from_precache(&names);
        registry.set_brush_bounds(&self.brush_bounds);
        self.models = registry;
        self.pmodel_short_cache.clear();
        *self.names.borrow_mut() = precache
            .models
            .iter()
            .map(|(i, e)| (*i, e.name.clone()))
            .collect();
        true
    }

    /// The handle of a model a temp entity names; models the client loads itself get a slot
    /// past the server's table (the registry is rebuilt on the next frame).
    fn handle_of(&mut self, model: &ModelRef) -> Option<ModelHandle> {
        match model {
            ModelRef::None => None,
            ModelRef::Precached(i) => self.models.resolve(i32::from(*i)),
            ModelRef::Client(path) => self.client_handle(path),
        }
    }

    /// The handle of a model file the client loads by itself (a player's model by the userinfo
    /// `model`, the shells): a slot past the server's table. `None` the first time; the
    /// registry is rebuilt at the start of the next frame.
    fn client_handle(&mut self, path: &str) -> Option<ModelHandle> {
        let slot = register_client_model_slot(&mut self.client_models, path)?;
        self.models
            .resolve(i32::from(CLIENT_MODEL_BASE) + slot as i32)
    }

    fn player_model_handle(&self, slot: u8) -> Option<ModelHandle> {
        let idx = usize::from(slot);
        if idx < self.player_model_handles.len() {
            self.player_model_handles[idx]
        } else {
            self.player_model_extra
                .iter()
                .find(|&&(s, _)| s == slot)
                .map(|&(_, h)| h)
        }
    }

    /// Resolves per-player studio models from userinfo `model`, `cl_minmodels`, `ClCorpse`
    /// models, and client muzzleflash sprites into the model registry with zero steady-state allocs.
    fn resolve_player_model_handles(
        &mut self,
        userinfos: &BTreeMap<u8, String>,
        players: &BTreeMap<u8, cs_clientcore::hud::PlayerScore>,
        corpses: &[CorpseRecord],
        cvars: ViewCvarSnapshot,
        precache: &PrecacheTables,
    ) -> bool {
        let mut registry_changed = self.ensure_registry(precache);
        let prev_client_models = self.client_models.len();

        // Pass 1: register client muzzleflash/splash sprites, userinfo/minmodel players, and ClCorpse models.
        for sprite in MUZZLEFLASH_SPRITES {
            let _ = register_client_model_slot(&mut self.client_models, sprite);
        }
        let _ = register_client_model_slot(&mut self.client_models, WEATHER_SPLASH_SPRITE);
        for sprite in WALL_PUFF_SPRITES {
            let _ = register_client_model_slot(&mut self.client_models, sprite);
        }
        for raw in userinfos.values() {
            if let Some(m) = info_value(raw, "model")
                && !m.is_empty()
                && m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                self.player_model_path_buf.clear();
                self.player_model_path_buf.push_str("models/player/");
                self.player_model_path_buf.push_str(m);
                self.player_model_path_buf.push('/');
                self.player_model_path_buf.push_str(m);
                self.player_model_path_buf.push_str(".mdl");
                let _ = register_client_model_slot(
                    &mut self.client_models,
                    &self.player_model_path_buf,
                );
            }
        }
        for corpse in corpses {
            if let Some(path) = resolve_corpse_model_path(&corpse.model) {
                let _ = register_client_model_slot(&mut self.client_models, &path);
            }
        }
        if cvars.cl_minmodels {
            for score in players.values() {
                if let Some(path) = resolve_minmodel_path(
                    &score.team,
                    score.team_id,
                    score.attrib,
                    cvars.cl_min_ct,
                    cvars.cl_min_t,
                ) {
                    let _ = register_client_model_slot(&mut self.client_models, path);
                }
            }
        }
        if self.client_models.len() != prev_client_models && self.ensure_registry(precache) {
            registry_changed = true;
        }

        // Pass 2: resolve slot -> ModelHandle into fixed inline array (0 allocs).
        self.player_model_handles = [None; 32];
        self.player_model_extra.clear();
        for (&slot, raw) in userinfos {
            if let Some(m) = info_value(raw, "model")
                && !m.is_empty()
                && m.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                self.player_model_path_buf.clear();
                self.player_model_path_buf.push_str("models/player/");
                self.player_model_path_buf.push_str(m);
                self.player_model_path_buf.push('/');
                self.player_model_path_buf.push_str(m);
                self.player_model_path_buf.push_str(".mdl");
                if let Some(cm_slot) = self
                    .client_models
                    .iter()
                    .position(|p| p == &self.player_model_path_buf)
                    && let Some(h) = self
                        .models
                        .resolve(i32::from(CLIENT_MODEL_BASE) + cm_slot as i32)
                {
                    let idx = usize::from(slot);
                    if idx < self.player_model_handles.len() {
                        self.player_model_handles[idx] = Some(h);
                    } else {
                        self.player_model_extra.push((slot, h));
                    }
                }
            }
        }
        if cvars.cl_minmodels {
            for (&player_id, score) in players {
                if let Some(slot0) = player_id.checked_sub(1)
                    && let Some(path) = resolve_minmodel_path(
                        &score.team,
                        score.team_id,
                        score.attrib,
                        cvars.cl_min_ct,
                        cvars.cl_min_t,
                    )
                    && let Some(cm_slot) = self.client_models.iter().position(|p| p == path)
                    && let Some(h) = self
                        .models
                        .resolve(i32::from(CLIENT_MODEL_BASE) + cm_slot as i32)
                {
                    let idx = usize::from(slot0);
                    if idx < self.player_model_handles.len() {
                        self.player_model_handles[idx] = Some(h);
                    } else if let Some(entry) = self
                        .player_model_extra
                        .iter_mut()
                        .find(|(s, _)| *s == slot0)
                    {
                        entry.1 = h;
                    } else {
                        self.player_model_extra.push((slot0, h));
                    }
                }
            }
        }
        registry_changed
    }

    fn capture_vm_path(&mut self, precache: &PrecacheTables, viewmodel_index: i32) {
        self.vm_path_scratch.clear();
        if let Ok(idx) = u16::try_from(viewmodel_index)
            && let Some(path) = precache.model(idx)
        {
            self.vm_path_scratch.push_str(path);
        }
    }

    /// Takes the frame of connection `conn` at session time `inputs.now`, reusing `out`'s
    /// internal `Vec` buffers across frames (`0` steady-state heap allocations per frame).
    ///
    /// Returns the registry too when it changed, so the renderer can install it.
    pub fn build_into<T: PacketTransport>(
        &mut self,
        out: &mut FrameView,
        conn: &mut Connection<T>,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> Option<ModelRegistry> {
        let now = inputs.now;
        conn.frames_mut().advance(inputs.frametime.clamp(0.0, 0.25));
        let (weapon_state, holding_shield) = {
            let p = conn.predictor().prediction();
            let ws = p
                .weapon
                .weapons
                .get(&(p.weapon.weapon_id.clamp(0, 255) as u8))
                .map_or(0, |w| w.m_i_weapon_state);
            let shield = p.holding_shield
                || conn.client_data().is_some_and(|cd| {
                    (cd.iuser3 & cs_clientcore::weapons_predict::PLAYER_HOLDING_SHIELD) != 0
                });
            (ws, shield)
        };
        let (max_smokepuffs, fastsprites, cvar_snap) = {
            let cv = conn.cvars();
            (
                cv.float("max_smokepuffs").max(0.0) as usize,
                cv.float("fastsprites").clamp(0.0, 2.0) as u8,
                ViewCvarSnapshot::from_cvars(Some(cv)),
            )
        };
        conn.fx_mut().set_smoke_cvars(max_smokepuffs, fastsprites);
        conn.set_fx_local(weapon_state, holding_shield, inputs.right_hand);
        let fired = conn.update_effects(now);
        let cd_snap = conn.client_data().map(ClientDataSnapshot::from_cd);
        let slot = conn.player_slot();
        let pred_snap = PredictionSnapshot::from_prediction(conn.predictor().prediction());
        let max_edicts = goldsrc_max_edicts(conn.server_info().map_or(32, |info| info.max_clients));
        let (_, _, _, _, _, _, viewmodel_index) = resolve_eye_and_vm(cd_snap, Some(pred_snap));

        let mut registry_changed = self.resolve_player_model_handles(
            conn.userinfos(),
            &conn.fx().hud.players,
            &conn.fx().hud.corpses,
            cvar_snap,
            conn.precache(),
        );
        self.capture_vm_path(conn.precache(), viewmodel_index);

        let conn_cl_time =
            (conn.frames().clock.time > 0.0).then_some(conn.frames().clock.time as f32);
        let emitted = conn.frames_mut().emit(&EmitInputs {
            simorg: pred_snap
                .predicted
                .then_some(pred_snap.simorg)
                .or_else(|| cd_snap.map(|c| c.origin)),
            standing_on: pred_snap.standing_on,
        });
        let added_tempent_model = self.build_parts_into_inner(
            out,
            conn.fx_mut(),
            cd_snap,
            slot,
            Some(pred_snap),
            &emitted,
            &fired,
            view_angles,
            inputs,
            cvar_snap,
            false,
            max_edicts,
            conn_cl_time,
        );
        if added_tempent_model && self.ensure_registry(conn.precache()) {
            registry_changed = true;
        }
        registry_changed.then(|| self.models.clone())
    }

    /// Takes the frame of connection `conn` at session time `inputs.now`: advances the client
    /// clock, fires the due events, steps the temp entities, interpolates the entities.
    ///
    /// Returns the registry too when it changed, so the renderer can install it.
    pub fn build<T: PacketTransport>(
        &mut self,
        conn: &mut Connection<T>,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> (FrameView, Option<ModelRegistry>) {
        let mut out = FrameView::default();
        let reg = self.build_into(&mut out, conn, view_angles, inputs);
        (out, reg)
    }

    /// Builds a [`FrameView`] from a [`DemoPlayer`] session frame into `out` for buffer reuse.
    pub fn build_demo_into(
        &mut self,
        out: &mut FrameView,
        player: &mut DemoPlayer,
        fired: Vec<FiredEvent>,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> Option<ModelRegistry> {
        // `dem_forcehltv`: the demo plays as an HLTV demo, so the view is a spectator camera
        // over the recorded entities and there is no local player.
        let hltv_cd = player.hltv_client_data();
        let cd_snap = hltv_cd
            .as_ref()
            .or_else(|| player.client_data())
            .map(ClientDataSnapshot::from_cd);
        let slot = if hltv_cd.is_some() {
            None
        } else {
            player.server_info().map(|i| i.player_slot)
        };
        let max_edicts =
            goldsrc_max_edicts(player.server_info().map_or(32, |info| info.max_clients));
        let (_, _, _, _, _, _, viewmodel_index) = resolve_eye_and_vm(cd_snap, None);
        let cvar_snap = ViewCvarSnapshot::default();
        let mut registry_changed = self.resolve_player_model_handles(
            player.userinfos(),
            &player.hud().players,
            &player.hud().corpses,
            cvar_snap,
            player.precache(),
        );
        self.capture_vm_path(player.precache(), viewmodel_index);
        let demo_cl_time =
            (player.frames_mut().clock.time > 0.0).then_some(player.frames_mut().clock.time as f32);
        let emitted = player.frames_mut().emit(&EmitInputs {
            simorg: cd_snap.map(|c| c.origin),
            standing_on: None,
        });
        let added_tempent_model = self.build_parts_into_inner(
            out,
            player.fx_mut(),
            cd_snap,
            slot,
            None,
            &emitted,
            &fired,
            view_angles,
            inputs,
            cvar_snap,
            true,
            max_edicts,
            demo_cl_time,
        );
        if added_tempent_model && self.ensure_registry(player.precache()) {
            registry_changed = true;
        }
        registry_changed.then(|| self.models.clone())
    }

    /// Builds a [`FrameView`] from a [`DemoPlayer`] session frame.
    pub fn build_demo(
        &mut self,
        player: &mut DemoPlayer,
        fired: Vec<FiredEvent>,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> (FrameView, Option<ModelRegistry>) {
        let mut out = FrameView::default();
        let reg = self.build_demo_into(&mut out, player, fired, view_angles, inputs);
        (out, reg)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_parts(
        &mut self,
        precache: &PrecacheTables,
        fx: &mut ClientEffects,
        userinfos: &BTreeMap<u8, String>,
        cd: Option<cs_proto48::delta::GoldSrcClientData>,
        slot: Option<u8>,
        prediction: Option<&Prediction>,
        emitted: cs_clientcore::interp::EmitResult,
        fired: Vec<FiredEvent>,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> (FrameView, Option<ModelRegistry>) {
        let mut out = FrameView::default();
        let reg = self.build_parts_with_is_demo_into(
            &mut out,
            precache,
            fx,
            userinfos,
            cd,
            slot,
            prediction,
            emitted,
            fired,
            view_angles,
            inputs,
            None,
            false,
        );
        (out, reg)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_parts_into(
        &mut self,
        out: &mut FrameView,
        precache: &PrecacheTables,
        fx: &mut ClientEffects,
        userinfos: &BTreeMap<u8, String>,
        cd: Option<cs_proto48::delta::GoldSrcClientData>,
        slot: Option<u8>,
        prediction: Option<&Prediction>,
        emitted: cs_clientcore::interp::EmitResult,
        fired: Vec<FiredEvent>,
        view_angles: Vec3,
        inputs: &ViewInputs,
    ) -> Option<ModelRegistry> {
        self.build_parts_with_is_demo_into(
            out,
            precache,
            fx,
            userinfos,
            cd,
            slot,
            prediction,
            emitted,
            fired,
            view_angles,
            inputs,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_parts_with_cvars(
        &mut self,
        precache: &PrecacheTables,
        fx: &mut ClientEffects,
        userinfos: &BTreeMap<u8, String>,
        cd: Option<cs_proto48::delta::GoldSrcClientData>,
        slot: Option<u8>,
        prediction: Option<&Prediction>,
        emitted: cs_clientcore::interp::EmitResult,
        fired: Vec<FiredEvent>,
        view_angles: Vec3,
        inputs: &ViewInputs,
        cvars: Option<&ClientCvars>,
    ) -> (FrameView, Option<ModelRegistry>) {
        let mut out = FrameView::default();
        let reg = self.build_parts_with_is_demo_into(
            &mut out,
            precache,
            fx,
            userinfos,
            cd,
            slot,
            prediction,
            emitted,
            fired,
            view_angles,
            inputs,
            cvars,
            false,
        );
        (out, reg)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_parts_with_is_demo(
        &mut self,
        precache: &PrecacheTables,
        fx: &mut ClientEffects,
        userinfos: &BTreeMap<u8, String>,
        cd: Option<cs_proto48::delta::GoldSrcClientData>,
        slot: Option<u8>,
        prediction: Option<&Prediction>,
        emitted: cs_clientcore::interp::EmitResult,
        fired: Vec<FiredEvent>,
        view_angles: Vec3,
        inputs: &ViewInputs,
        cvars: Option<&ClientCvars>,
        is_demo: bool,
    ) -> (FrameView, Option<ModelRegistry>) {
        let mut out = FrameView::default();
        let reg = self.build_parts_with_is_demo_into(
            &mut out,
            precache,
            fx,
            userinfos,
            cd,
            slot,
            prediction,
            emitted,
            fired,
            view_angles,
            inputs,
            cvars,
            is_demo,
        );
        (out, reg)
    }

    /// Stores the audio thread's per-entity `mouthopen` (`CHAN_VOICE` sounds and network voice),
    /// indexed by entity number, for the studio mouth bone controller.
    pub fn set_entity_mouths(&mut self, mouths: Vec<u8>) {
        self.entity_mouths = mouths;
    }

    /// `mouthopen` of entity `number`, `0` (closed) when nothing is speaking through it.
    fn entity_mouth(&self, number: u16) -> u8 {
        self.entity_mouths
            .get(usize::from(number))
            .copied()
            .unwrap_or(0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build_parts_with_is_demo_into(
        &mut self,
        out: &mut FrameView,
        precache: &PrecacheTables,
        fx: &mut ClientEffects,
        userinfos: &BTreeMap<u8, String>,
        cd: Option<cs_proto48::delta::GoldSrcClientData>,
        slot: Option<u8>,
        prediction: Option<&Prediction>,
        emitted: cs_clientcore::interp::EmitResult,
        fired: Vec<FiredEvent>,
        view_angles: Vec3,
        inputs: &ViewInputs,
        cvars: Option<&ClientCvars>,
        is_demo: bool,
    ) -> Option<ModelRegistry> {
        let cd_snap = cd.as_ref().map(ClientDataSnapshot::from_cd);
        let pred_snap = prediction.map(PredictionSnapshot::from_prediction);
        let cvar_snap = ViewCvarSnapshot::from_cvars(cvars);
        self.gait_estimation = cvars.is_none_or(|c| c.float("cl_gaitestimation") != 0.0);
        let (_, _, _, _, _, _, viewmodel_index) = resolve_eye_and_vm(cd_snap, pred_snap);
        let mut registry_changed = self.resolve_player_model_handles(
            userinfos,
            &fx.hud.players,
            &fx.hud.corpses,
            cvar_snap,
            precache,
        );
        self.capture_vm_path(precache, viewmodel_index);
        let added_tempent_model = self.build_parts_into_inner(
            out,
            fx,
            cd_snap,
            slot,
            pred_snap,
            &emitted,
            &fired,
            view_angles,
            inputs,
            cvar_snap,
            is_demo,
            DEFAULT_MAX_EDICTS,
            None,
        );
        if added_tempent_model && self.ensure_registry(precache) {
            registry_changed = true;
        }
        registry_changed.then(|| self.models.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn build_parts_into_inner(
        &mut self,
        out: &mut FrameView,
        fx: &mut ClientEffects,
        cd: Option<ClientDataSnapshot>,
        slot: Option<u8>,
        prediction: Option<PredictionSnapshot>,
        emitted: &cs_clientcore::interp::EmitResult,
        fired: &[FiredEvent],
        view_angles: Vec3,
        inputs: &ViewInputs,
        cvars: ViewCvarSnapshot,
        is_demo: bool,
        max_edicts: usize,
        conn_cl_time: Option<f32>,
    ) -> bool {
        out.clear_for_reuse();
        let now = inputs.now;
        let local_number = slot.map(|s| u16::from(s) + 1);
        let (mut eye, mut punch, mut fov, alive, observer_mode, weaponanim, viewmodel_index) =
            resolve_eye_and_vm(cd, prediction);
        if !eye.is_finite() {
            eye = Vec3::ZERO;
        }
        let dt_view = inputs.frametime.clamp(0.0, 0.25) as f32;
        let foot_origin = match prediction {
            Some(p) if p.predicted => p.simorg,
            _ => cd.map_or(eye, |c| c.origin),
        };
        let teleported = self
            .last_foot_origin
            .is_some_and(|prev| (foot_origin - prev).truncate().length_squared() > 128.0 * 128.0);
        self.last_foot_origin = Some(foot_origin);

        let non_local_view_ent = inputs
            .view_entity
            .filter(|&id| id != 0 && Some(id) != local_number);
        let view_camera_ent = non_local_view_ent
            .and_then(|cam_id| emitted.entities.iter().find(|e| e.number == cam_id));
        let using_view_entity = non_local_view_ent.is_some();

        let observed_target = cd.map_or(0, |c| c.observed_target);
        let obs_target_ent = (observed_target > 0)
            .then(|| {
                let target_id = u16::from(observed_target);
                emitted.entities.iter().find(|e| e.number == target_id)
            })
            .flatten();
        let obs_in_eye = !alive && observer_mode == 4 && observed_target > 0 && !using_view_entity;
        let obs_chase = !alive
            && matches!(observer_mode, 1 | 2)
            && observed_target > 0
            && Some(u16::from(observed_target)) != local_number
            && !using_view_entity;

        if !punch.is_finite() {
            punch = Vec3::ZERO;
        }
        let active_view_angles = if let Some(cam_e) = view_camera_ent {
            if cam_e.origin.is_finite() {
                eye = cam_e.origin;
            }
            punch = Vec3::ZERO;
            let cam_angles = if cam_e.angles.is_finite() {
                cam_e.angles
            } else {
                view_angles
            };
            out.view_angles_override = Some(cam_angles);
            cam_angles
        } else if obs_in_eye && let Some(target_e) = obs_target_ent {
            let target_view_ofs = cd.map_or(Vec3::new(0.0, 0.0, 17.0), |c| c.view_ofs);
            let (target_eye, target_ang) = crate::spectator_inset::in_eye_pose(
                target_e.origin,
                target_e.angles,
                target_view_ofs,
                punch,
                view_angles,
            );
            if target_e.origin.is_finite() {
                eye = target_eye;
            }
            out.view_angles_override = Some(target_ang);
            target_ang
        } else if obs_chase && let Some(target_e) = obs_target_ent {
            let (chase_eye, chase_ang) = crate::spectator_inset::chase_pose(
                target_e.origin,
                target_e.angles,
                observer_mode == 1,
                view_angles,
                |from, to| self.chase_trace(from, to),
            );
            if observer_mode == 1 && target_e.angles.is_finite() {
                out.view_angles_override = Some(chase_ang);
            }
            eye = chase_eye;
            chase_ang
        } else {
            let on_ground_pred =
                prediction.is_some_and(|p| p.predicted && p.onground >= 0 && alive);
            eye.z +=
                self.stair_smooth
                    .offset_ex(foot_origin.z, on_ground_pred, teleported, dt_view);
            // `client.dll` `0x1006b21b` (`V_CalcRefdef`): +1/32 unit vieworg nudge prevents BSP plane flicker.
            eye += Vec3::splat(0.03125);
            view_angles + punch
        };

        // Spectator inset (`V_CalcSpectatorRefdef` second pass): a 3D scene inset exists only over
        // the overview main modes; the map insets over 3D modes are drawn by the HUD.
        out.inset_pose = None;
        if !alive && matches!(observer_mode, 5 | 6) && observed_target > 0 {
            let pip = crate::spectator_inset::check_settings(crate::spectator_inset::CheckInput {
                main_mode: observer_mode,
                pip: inputs.spec_pip,
                intermission: false,
                team: 0,
            })
            .pip;
            if let Some(plan) = crate::spectator_inset::plan_inset(
                observer_mode,
                pip,
                u16::from(observed_target),
                local_number.unwrap_or(0),
            ) && let Some(target_e) = obs_target_ent
            {
                let view_ofs = cd.map_or(Vec3::new(0.0, 0.0, 17.0), |c| c.view_ofs);
                out.inset_pose = crate::spectator_inset::inset_pose(
                    plan,
                    crate::spectator_inset::TargetPose {
                        origin: target_e.origin,
                        angles: target_e.angles,
                        view_ofs,
                    },
                    view_angles,
                    punch,
                    |from, to| self.chase_trace(from, to),
                );
            }
        }

        let fallback_fov = if inputs.default_fov.is_finite() {
            inputs.default_fov.clamp(10.0, 120.0)
        } else {
            90.0
        };
        if !fov.is_finite() || !(10.0..=120.0).contains(&fov) {
            fov = fallback_fov;
        }

        let local_time = now as f32;
        let entity_time = inputs
            .cl_time
            .filter(|t| t.is_finite())
            .or_else(|| conn_cl_time.filter(|t| t.is_finite() && *t > 0.0))
            .unwrap_or(local_time);
        out.scene.time = entity_time;
        out.scene.view = ViewBasis::from_angles(eye, active_view_angles);

        let dt = inputs.frametime.clamp(0.0, 0.25) as f32;
        self.dlights.step(now, dt);
        self.particles.step(now, dt);

        // Local player `EF_DIMLIGHT` (flashlight, `impulse 100`) / `EF_BRIGHTLIGHT` (hw.dll):
        // plain point dlights, applied to the world through the lightmap path.
        let pred_effects = prediction.map_or(0, |p| p.effects);
        if alive && (fx.hud.flashlight_on || (pred_effects as u32 & ef::DIMLIGHT) != 0) {
            let (fwd, _, _) = crate::render::scene::angle_vectors(view_angles);
            self.dlights.add_light(local_flashlight_dlight(
                eye,
                fwd,
                self.collision.as_deref(),
                now,
            ));
        }
        if alive && (pred_effects as u32 & ef::BRIGHTLIGHT) != 0 {
            self.dlights.add_light(brightlight_dlight(
                local_number.unwrap_or(0),
                eye - Vec3::new(0.0, 0.0, 17.0),
                now,
            ));
        }
        // `CHudNightVision` 3D green illumination around the camera eye when NVG is active.
        if fx.hud.night_vision && (alive || obs_in_eye) {
            self.dlights.add_light(DynamicLight {
                key: 9998,
                entity_light: false,
                origin: eye,
                radius: 750.0,
                color: [60, 255, 80],
                die: now + 0.05,
                decay: 0.0,
            });
        }

        self.shadow_origins_scratch.clear();
        let xray_enabled = inputs.spec_xray || cvars.spec_xray;
        let xray_policy = evaluate_spec_xray_policy(
            xray_enabled,
            is_demo,
            alive,
            observer_mode,
            local_number,
            fx,
        );

        // Ensure flat entity position table covers `max_edicts` and every active entity index (`O(1)`).
        let max_ent = emitted
            .entities
            .iter()
            .map(|e| usize::from(e.number) + 1)
            .max()
            .unwrap_or(0);
        let target_edicts = max_ent.max(max_edicts);
        if out.entity_positions.len() < target_edicts {
            out.entity_positions.resize(target_edicts, None);
        }

        // Entity loop: build RenderEntities + collect entity EF_* lights & flat world positions.
        let mut seen_weapon_players: u32 = 0;
        for e in &emitted.entities {
            out.entity_positions[usize::from(e.number)] = Some(e.origin);
            if e.kind == EntityKind::Player
                && let Some(pid) = u8::try_from(e.number)
                    .ok()
                    .filter(|&n| (1..=32).contains(&n))
                && e.state.weaponmodel != 0
                && let Some(h) = self.models.resolve(i32::from(e.state.weaponmodel))
            {
                let models = &self.models;
                let short = self.pmodel_short_cache.entry(h).or_insert_with(|| {
                    models
                        .get(h)
                        .and_then(|m| weapon_short_from_pmodel(&m.name))
                });
                if let Some(wname) = short.as_deref() {
                    seen_weapon_players |= 1u32 << (pid - 1);
                    if let Some(existing) = out.player_weapons.get_mut(&pid) {
                        if existing != wname {
                            existing.clear();
                            existing.push_str(wname);
                        }
                    } else {
                        out.player_weapons.insert(pid, wname.to_string());
                    }
                }
            }
            if e.kind == EntityKind::Beam {
                // Drawn after the loop, once every entity position is known (`ET_BEAM` endpoints).
                continue;
            }
            if using_view_entity {
                if Some(e.number) == non_local_view_ent {
                    continue;
                }
            } else if own_entity_hidden(
                inputs.third_person,
                e.local_player || Some(e.number) == local_number,
                obs_in_eye && e.number == u16::from(observed_target),
            ) {
                continue;
            }
            let eff = e.state.effects;
            if (eff & ef::BRIGHTLIGHT) != 0 {
                self.dlights
                    .add_light(brightlight_dlight(e.number, e.origin, now));
            }
            if (eff & ef::DIMLIGHT) != 0 {
                // Retail `rand() & 31`: any per-frame jitter will do.
                let jitter = ((now * 1000.0) as u64)
                    .wrapping_mul(2_654_435_761)
                    .wrapping_add(u64::from(e.number))
                    .wrapping_mul(40_503)
                    >> 7;
                self.dlights.add_light(entity_dimlight_dlight(
                    e.number,
                    e.origin,
                    (jitter & 31) as u8,
                    now,
                ));
            }
            if (eff & ef::MUZZLEFLASH) != 0 {
                let (fwd, _, _) = crate::render::scene::angle_vectors(e.angles);
                self.dlights.add_light(DynamicLight {
                    key: e.number.wrapping_add(1024),
                    entity_light: false,
                    origin: e.origin + Vec3::new(0.0, 0.0, 20.0) + fwd * 24.0,
                    radius: 200.0,
                    color: [255, 190, 90],
                    die: now + 0.06,
                    decay: 1500.0,
                });
            }
            if (eff & ef::LIGHT) != 0 {
                self.dlights.add_light(DynamicLight {
                    key: e.number.wrapping_add(2048),
                    entity_light: false,
                    origin: e.origin,
                    radius: 200.0,
                    color: [180, 180, 160],
                    die: now + 0.05,
                    decay: 0.0,
                });
            }
            if (eff & ef::BRIGHTFIELD) != 0 {
                self.particles.spawn_effect(
                    now,
                    &cs_clientcore::tempents::ParticleEffect::Flicker { position: e.origin },
                );
            }
            if let Some(mut r) = self.render_entity(e, dt, entity_time, &mut out.prev_seq_blendings)
            {
                if (eff & ef::MUZZLEFLASH) != 0 {
                    let muzzle_pos =
                        self.resolve_third_person_muzzle_pos(&r, e.angles, entity_time);
                    let pmodel_name = r
                        .attached
                        .and_then(|h| self.models.get(h))
                        .map(|entry| entry.name.as_str());
                    let sprite_path = third_person_muzzle_sprite(pmodel_name);
                    self.upsert_muzzle_flash(ActiveMuzzleFlash {
                        source_entity: e.number,
                        attachment: 0,
                        sprite_path,
                        origin: muzzle_pos,
                        roll_deg: (((now * 997.0) as u32).wrapping_add(u32::from(e.number) * 53)
                            % 360) as f32,
                        scale: 0.25,
                        frame: 0.0,
                        die: now + MUZZLEFLASH_LIFE_SECS,
                    });
                }
                match e.model {
                    CoreModelKind::Brush => out.stats.brush += 1,
                    CoreModelKind::Studio => {
                        out.stats.studio += 1;
                        if cvars.cl_shadows
                            && fx.hud.shadow_index > 0
                            && is_shadow_eligible(e, &r, &self.models, &fx.hud.players)
                        {
                            // `client.dll:0x1004d2e3..0x1004d348`: players trace down from the
                            // posed `"Bip01 Pelvis"` bone transform (falling back to entity
                            // origin when no VFS/MDL is loaded); hostages (`0x10066f7e`) use
                            // entity origin directly.
                            let shadow_origin = if r.player {
                                self.player_pelvis_world_origin(&r, entity_time)
                                    .unwrap_or(e.origin)
                            } else {
                                e.origin
                            };
                            self.shadow_origins_scratch
                                .push((shadow_origin, if r.player { 20.0 } else { 12.0 }));
                        }
                        if r.player
                            && r.renderfx != RENDERFX_DEAD_PLAYER
                            && (r.effects & EF_NODRAW) == 0
                            && let Some(pid) = u8::try_from(e.number).ok()
                            && let Some(score) = fx.hud.players.get(&pid)
                            && (score.attrib & 1) == 0
                            && xray_policy.allows(&score.team, score.team_id)
                        {
                            r.xray_color = match normalize_player_team(&score.team, score.team_id) {
                                Some("CT") => Some([0.25, 0.55, 1.0]),
                                Some("TERRORIST") => Some([1.0, 0.35, 0.20]),
                                _ => None,
                            };
                        }
                    }
                    CoreModelKind::Sprite => out.stats.sprites += 1,
                }
                out.scene.entities.push(r);
            }
        }
        if seen_weapon_players == 0 {
            out.player_weapons.clear();
        } else {
            out.player_weapons.retain(|&pid, _| {
                (1..=32).contains(&pid) && (seen_weapon_players & (1u32 << (pid - 1))) != 0
            });
        }
        out.stats.entities = out.scene.entities.len();

        // Client-side `ClCorpse` 3D dead bodies posed through death sequence and faded after `cl_corpsestay`.
        let prev_client_models = self.client_models.len();
        self.sync_and_emit_corpses(fx, out, now, entity_time, inputs.corpsestay);

        // Temp entities: shells, sprites, gibs (zero TempEnt cloning!).
        let anim_clock_offset = entity_time - local_time;
        for t in fx.tempents.render_list() {
            if let Some(r) =
                self.render_tempent(t, out.scene.entities.len() as u16, anim_clock_offset)
            {
                out.stats.tempents += 1;
                out.scene.entities.push(r);
            }
        }
        let mut added_tempent_client_model = self.client_models.len() != prev_client_models;
        // client.dll `0x10067440`: the ground shadow is the `ShadowIdx` sprite on a quad; with
        // no `ShadowIdx` yet (or `cl_shadows 0`) nothing is drawn.
        if cvars.cl_shadows
            && !self.shadow_origins_scratch.is_empty()
            && let Some(world) = self.collision.as_deref()
            && let Some(sprite) = self.models.resolve(fx.hud.shadow_index)
        {
            for &(origin, scale) in &self.shadow_origins_scratch {
                if let Some(sh) = trace_retail_shadow(world, origin, scale, sprite) {
                    out.scene.shadows.push(sh);
                }
            }
        }
        self.apply_glow_occlusion(&mut out.scene, inputs.trace_glow);

        // Effects that are not entries of the pool (O(1) flat position lookup).
        let positions = &out.entity_positions;
        self.beam_sys.set_tracer_params(inputs.tracer);
        for effect in fx.tempents.take_effects() {
            match effect {
                RenderEffect::TextMessage(msg) => fx.hud.push_te_text_message(msg, now),
                RenderEffect::Beam { time, effect } => {
                    let ctx = BeamPointCtx {
                        positions,
                        scene_entities: &out.scene.entities,
                        local: local_number,
                        eye,
                        entity_time,
                    };
                    self.spawn_beam_effect(&ctx, time.max(now - 0.1), &effect);
                }
                other => self.take_effect(other, now),
            }
        }
        fx.hud.prune_te_text_messages(now);
        let weather = if inputs.cl_weather { fx.hud.weather } else { 0 };
        let weather_density = inputs.cl_weather_density.clamp(1, 3);
        self.particles.step_weather_world(
            now,
            dt,
            weather,
            weather_density,
            eye,
            self.collision.as_deref(),
        );
        for splash in self.particles.drain_weather_splashes() {
            if self.weather_splashes.len() >= MAX_WEATHER_SPLASHES {
                self.weather_splashes.remove(0);
            }
            self.weather_splashes.push(ActiveWeatherSplash {
                origin: splash.origin + Vec3::new(0.0, 0.0, 1.5),
                born: now,
                die: now + WEATHER_SPLASH_LIFE_SECS,
                scale: if splash.on_water { 0.22 } else { 0.12 },
            });
        }
        {
            let ctx = BeamPointCtx {
                positions: &out.entity_positions,
                scene_entities: &out.scene.entities,
                local: local_number,
                eye,
                entity_time,
            };
            let mut sys = std::mem::take(&mut self.beam_sys);
            sys.step(now, &mut |e, a| self.beam_point(&ctx, e, a));
            self.beam_sys = sys;
        }
        self.emit_weather_splashes(out, now, entity_time);
        self.emit_wall_puffs(out, now, entity_time);
        self.glows.retain(|g| g.die > now);
        let overflow = self.glows.len().saturating_sub(MAX_ACTIVE_FX);
        self.glows.drain(..overflow);

        let prev_vm_anim = self.anim;
        let show_client_impacts = inputs.sv_cheats && matches!(inputs.sv_showimpacts, 1 | 2);
        self.collect_bullet_impacts_into(
            fired,
            &out.scene.entities,
            now,
            show_client_impacts,
            &mut out.impact_sounds,
        );
        self.update_view_anim(
            fx,
            fired,
            weaponanim,
            viewmodel_index,
            local_time,
            inputs,
            is_demo,
        );
        self.populate_viewmodel_into(
            &mut out.viewmodel,
            (alive || obs_in_eye) && !using_view_entity,
            fov,
            viewmodel_index,
            inputs,
            viewmodel_is_mirrored(
                inputs.right_hand,
                prediction.is_some_and(|p| {
                    p.weapon_id == cs_clientcore::weapons_predict::weapon_id::KNIFE
                }),
                prediction.is_some_and(|p| p.holding_shield)
                    || cd.is_some_and(|c| c.holding_shield),
            ),
        );
        if let Some(ref vm) = out.viewmodel {
            self.sample_viewmodel_events_into(
                vm,
                prev_vm_anim,
                local_time,
                now,
                eye,
                view_angles + punch,
                &mut out.anim_sounds,
            );
        }
        let prev_mf_models = self.client_models.len();
        self.emit_muzzle_flashes(out, now);
        if self.client_models.len() != prev_mf_models {
            added_tempent_client_model = true;
        }

        let mut entity_beams = Vec::new();
        for e in emitted
            .entities
            .iter()
            .filter(|e| e.kind == EntityKind::Beam)
        {
            let ctx = BeamPointCtx {
                positions: &out.entity_positions,
                scene_entities: &out.scene.entities,
                local: local_number,
                eye,
                entity_time,
            };
            crate::render::beam_geom::entity_beam_fx(
                e,
                &mut |ent, att| self.beam_point(&ctx, ent, att),
                inputs.now,
                &mut entity_beams,
            );
        }
        out.beams.append(&mut entity_beams);
        self.beam_sys.emit_fx(now, &mut out.beams);
        out.points.extend(self.glows.iter().map(|g| {
            let fade = ((g.die - now) / 0.25).clamp(0.0, 1.0) as f32;
            FxPoint {
                origin: g.origin,
                size: g.size,
                color: [g.color[0], g.color[1], g.color[2], g.color[3] * fade],
                additive: true,
            }
        }));
        self.particles.emit_fx(now, &mut out.beams, &mut out.points);
        if inputs.sv_cheats && inputs.sv_showhitboxes {
            self.emit_client_hitboxes(&out.scene.entities, &mut out.beams, entity_time);
        }
        out.stats.beams = out.beams.len();

        let simvel = prediction
            .map(|p| p.simvel)
            .or_else(|| cd.map(|c| c.velocity))
            .unwrap_or(Vec3::ZERO);
        let onground = prediction.is_none_or(|p| p.onground >= 0);
        let watertype = prediction.map_or(0, |p| p.watertype);
        let waterlevel = prediction.map_or(0, |p| p.waterlevel.max(0) as u8);

        let bob = if using_view_entity {
            0.0
        } else {
            self.bob_state.calc(
                dt,
                simvel,
                onground,
                &BobParams {
                    cl_bob: inputs.cl_bob,
                    cl_bobcycle: inputs.cl_bobcycle,
                    cl_bobup: inputs.cl_bobup,
                },
            )
        };
        // Classic GoldSrc DeathCam tilt (`viewangles[ROLL] = 80`): while dying (`health <= 0`
        // before `StartObserver` resets `health = 1` & `view_ofs = 0`), `observer::killed` sets
        // `iuser1 = OBS_CHASE_FREE` and `iuser2 = local_entity` with `view_ofs.z = -8`.
        let in_death_cam = !alive
            && cd.is_some_and(|d| {
                d.dead
                    && (d.observer_mode == 0
                        || d.view_ofs.z < 0.0
                        || local_number.is_some_and(|me| u16::from(d.observed_target) == me))
            });
        let roll_deg = if using_view_entity {
            0.0
        } else if in_death_cam {
            80.0
        } else {
            calc_roll(
                view_angles.y,
                simvel,
                inputs.cl_rollangle,
                inputs.cl_rollspeed,
            )
        };
        let (shake_origin, shake_roll) = calc_screen_shake(&fx.hud.screen_shake);
        let viewmodel_lag = if using_view_entity {
            Vec3::ZERO
        } else {
            self.lag_state
                .update(out.scene.view.forward, dt, inputs.cl_viewmodel_lag)
        };
        let (underwater_tint, underwater_fov_delta) =
            underwater_tint_and_fov(watertype, waterlevel, local_time);

        out.eye = eye;
        out.punch = punch;
        out.fov = fov;
        out.bob = bob;
        out.roll_deg = roll_deg;
        out.shake_origin = shake_origin;
        out.shake_roll = shake_roll;
        out.viewmodel_lag = viewmodel_lag;
        out.underwater_tint = underwater_tint;
        out.underwater_fov_delta = underwater_fov_delta;
        out.lights = self.dlights.pack_uniform(eye);
        out.elights.extend_from_slice(&self.dlights.elights);
        out.decals.append(&mut self.pending_decals);
        out.lightstyles = evaluate_lightstyles(&fx.hud.lightstyles, local_time);
        out.fog = fx.hud.fog.map(|f| {
            (
                [
                    f32::from(f.color[0]) / 255.0,
                    f32::from(f.color[1]) / 255.0,
                    f32::from(f.color[2]) / 255.0,
                ],
                f.density,
            )
        });
        out.listener_right = out.scene.view.right;
        out.waterlevel = waterlevel;
        out.radio_audio.extend(
            fx.hud
                .audio
                .drain(..)
                .map(|(sender, code, pitch)| (sender, code, pitch.clamp(0, 255) as u8)),
        );
        out.reload_sounds.extend(fx.hud.reload_sounds.drain(..));
        out.custom_decals.clear();
        if !fx.hud.custom_decals.is_empty() {
            out.custom_decals
                .extend(fx.hud.custom_decals.iter().map(|(&k, v)| (k, v.clone())));
        }
        out.alive = alive;
        out.observer_mode = observer_mode;
        out.observed_target = observed_target;
        out.is_demo = is_demo;

        added_tempent_client_model
    }

    #[cfg(test)]
    fn collect_bullet_impacts(
        &mut self,
        fired: &[FiredEvent],
        scene_entities: &[RenderEntity],
        now: f64,
        show_client_impacts: bool,
    ) -> Vec<SoundStart> {
        let mut out = Vec::new();
        self.collect_bullet_impacts_into(fired, scene_entities, now, show_client_impacts, &mut out);
        out
    }

    fn collect_bullet_impacts_into(
        &mut self,
        fired: &[FiredEvent],
        scene_entities: &[RenderEntity],
        now: f64,
        show_client_impacts: bool,
        sounds: &mut Vec<SoundStart>,
    ) {
        let Some(coll) = self.collision.clone() else {
            return;
        };
        if !fired
            .iter()
            .any(|ev| matches!(&ev.fx, EventFx::Weapon(w) if w.bullets.is_some()))
        {
            return;
        }
        let targets: Vec<BulletBrushTarget> = scene_entities
            .iter()
            .filter(|e| (e.effects & EF_NODRAW) == 0 && e.solid == SOLID_BSP)
            .filter_map(|e| {
                let entry = self.models.get(e.model)?;
                match entry.kind {
                    ModelKind::Brush(submodel) => Some(BulletBrushTarget {
                        entity: e.index,
                        model: e.model.0,
                        plain: e.rendermode == EntRenderMode::Normal,
                        classnumber: 0,
                        collider: BrushCollider {
                            submodel,
                            origin: e.origin,
                            angles: e.angles,
                        },
                    }),
                    _ => None,
                }
            })
            .collect();
        for ev in fired {
            let EventFx::Weapon(w) = &ev.fx else {
                continue;
            };
            let Some(ref fire) = w.bullets else {
                continue;
            };
            self.fire_bullets_retail(&coll, &targets, fire, now, show_client_impacts, sounds);
        }
    }

    /// Traces the world and the brush entities of the frame from `start` to `end`.
    fn trace_bullet(
        coll: &WorldCollision,
        targets: &[BulletBrushTarget],
        start: Vec3,
        end: Vec3,
    ) -> BulletTrace {
        let world = coll.trace_world(start, end, Hull::Point);
        let mut best = BulletTrace {
            fraction: if world.all_solid { 0.0 } else { world.fraction },
            pos: world.end_pos,
            normal: world.plane_normal,
            start_solid: world.start_solid,
            all_solid: world.all_solid,
            entity: 0,
            model: 0,
            plain: true,
            classnumber: 0,
            brush: None,
        };
        for (i, t) in targets.iter().enumerate() {
            let tr = trace_brush_collider(coll, &t.collider, start, end);
            let fraction = if tr.all_solid { 0.0 } else { tr.fraction };
            if fraction < best.fraction {
                best = BulletTrace {
                    fraction,
                    pos: tr.end_pos,
                    normal: tr.plane_normal,
                    start_solid: tr.start_solid,
                    all_solid: tr.all_solid,
                    entity: t.entity,
                    model: t.model,
                    plain: t.plain,
                    classnumber: t.classnumber,
                    brush: Some(i),
                };
            }
        }
        best
    }

    /// `EV_HLDM_FireBullets` of `client.dll`, world and brush entities only (players are the
    /// server's): every pellet is traced; each hit plays the texture sound and the
    /// `EV_HLDM_DecalGunshot` effects, then the bullet is carried `power` units into the wall
    /// (the power falls with the material) and, when the wall is thin enough to leave it, the
    /// exit surface gets its decal, sparks and smoke too. `penetration` counts the surfaces the
    /// bullet may still go through; a shot further than the ammunition's distance stops at the
    /// first one.
    fn fire_bullets_retail(
        &mut self,
        coll: &WorldCollision,
        targets: &[BulletBrushTarget],
        fire: &cs_clientcore::events::BulletFire,
        now: f64,
        show_client_impacts: bool,
        sounds: &mut Vec<SoundStart>,
    ) {
        if fire.penetration == 0 || !fire.origin.is_finite() || !fire.distance.is_finite() {
            return;
        }
        let mut rng = FxRandom::new(u64::from(fire.random_seed) ^ 0x5DEE_CE66_D000_0000);
        let (table_power, pen_distance) = fire.bullet.client_penetration();
        // These live across the pellets of one call, as the locals of the original do.
        let mut power = table_power;
        let mut style = ImpactStyle {
            rgb: [40, 40, 40],
            scale: 0.4,
        };
        for _ in 0..fire.shots.min(32) {
            let dir = if matches!(fire.bullet, BulletType::Buckshot) {
                // A circular gaussian: the sum of two draws per axis, rejected outside the unit disc.
                let (x, y) = loop {
                    let x = rng.float(-0.5, 0.5) + rng.float(-0.5, 0.5);
                    let y = rng.float(-0.5, 0.5) + rng.float(-0.5, 0.5);
                    if x * x + y * y <= 1.0 {
                        break (x, y);
                    }
                };
                fire.forward + fire.right * (x * fire.spread[0]) + fire.up * (y * fire.spread[1])
            } else {
                fire.forward + fire.right * fire.spread[0] + fire.up * fire.spread[1]
            };
            let mut distance = fire.distance;
            let mut src = fire.origin;
            let mut end = src + dir * distance;
            let mut penetration = fire.penetration;
            let mut sparks = false;
            for _pass in 0..16 {
                let tr = Self::trace_bullet(coll, targets, src, end);
                let travelled = tr.fraction * distance;
                if travelled <= 0.0 || tr.fraction >= 1.0 {
                    break;
                }
                penetration = if travelled <= pen_distance {
                    penetration - 1
                } else {
                    0
                };
                // `sub_100029F0` (`EV_HLDM_CheckTexture`): a hit on an entity has texture type 0
                // (flesh for a player), only the world is looked up. Buckshot (type 4) never
                // calls it at all: no texture sound, and the previous (initially zero) type.
                let buckshot = matches!(fire.bullet, BulletType::Buckshot);
                let tex = if buckshot || tr.brush.is_some() {
                    0
                } else {
                    self.surface_char_at(tr.pos, tr.normal, None)
                };
                if !buckshot {
                    sounds.push(crate::audio::retail_texture_sound(tex, tr.pos, &mut rng));
                }
                let factor = match tex {
                    b'C' => {
                        style.rgb = [65, 65, 65];
                        sparks = true;
                        0.25
                    }
                    b'G' | b'V' => {
                        sparks = true;
                        0.5
                    }
                    b'M' => {
                        sparks = true;
                        0.15
                    }
                    b'P' => {
                        sparks = true;
                        0.4
                    }
                    b'T' => {
                        sparks = true;
                        0.65
                    }
                    b'W' => {
                        style.rgb = [75, 42, 15];
                        style.scale = 0.5;
                        sparks = false;
                        1.0
                    }
                    _ => 1.0,
                };
                power = (f64::from(power) * factor) as i32;
                self.decal_gunshot(
                    &tr,
                    tex,
                    style,
                    sparks,
                    now,
                    show_client_impacts,
                    &mut rng,
                    sounds,
                );
                if penetration <= 0 {
                    break;
                }
                distance = (distance - travelled) * 0.5;
                src = tr.pos + dir * power as f32;
                end = src + dir * distance;
                // Walk the wall one unit at a time for the point where it ends: a unit that
                // starts inside it and finishes in the open is the exit surface.
                for i in 1..power.max(1) {
                    let probe_start = tr.pos + dir * i as f32;
                    let probe_end = probe_start + dir;
                    let probe = Self::trace_bullet(coll, targets, probe_start, probe_end);
                    if probe.start_solid
                        && !probe.all_solid
                        && coll.point_contents(probe_end, Hull::Point) == CONTENTS_EMPTY
                    {
                        let exit = Self::trace_bullet(coll, targets, probe_end, probe_start);
                        self.decal_gunshot(
                            &exit,
                            tex,
                            style,
                            sparks,
                            now,
                            show_client_impacts,
                            &mut rng,
                            sounds,
                        );
                        break;
                    }
                }
            }
        }
    }

    /// `EV_HLDM_DecalGunshot` (`client.dll`) on a brush surface: bullet-impact particles, the
    /// ricochet whine, the decal (`{bproof1` on a translucent brush, else `{shot1..5`), the
    /// metal-spark streak splash and the wall-puff smoke.
    #[allow(clippy::too_many_arguments)]
    fn decal_gunshot(
        &mut self,
        hit: &BulletTrace,
        tex: u8,
        style: ImpactStyle,
        sparks: bool,
        now: f64,
        show_client_impacts: bool,
        rng: &mut FxRandom,
        sounds: &mut Vec<SoundStart>,
    ) {
        // `sub_10001DA0`: a breakable (`classnumber == 1`) takes `{break1..3`, a translucent
        // brush `{bproof1`, anything else `{shot1..5`.
        let decal_name = if hit.classnumber == 1 {
            format!("{{break{}", rng.long(0, 2) + 1)
        } else if hit.plain {
            format!("{{shot{}", rng.long(0, 4) + 1)
        } else {
            "{bproof1".to_string()
        };
        self.particles.spawn_effect(
            now,
            &cs_clientcore::tempents::ParticleEffect::BulletImpact { position: hit.pos },
        );
        if let Some(s) = crate::audio::retail_ricochet_sound(tex, hit.pos, rng) {
            sounds.push(s);
        }
        if show_client_impacts {
            let half = Vec3::splat(2.0);
            self.particles.spawn_effect(
                now,
                &cs_clientcore::tempents::ParticleEffect::Box {
                    min: hit.pos - half,
                    max: hit.pos + half,
                    life: 4.0,
                    color: [60, 140, 255],
                },
            );
        }
        if self.pending_decals.len() < 128 {
            self.pending_decals.push(DecalSpawn {
                origin: hit.pos,
                decal_name,
                half_size: 4.0,
                permanent: false,
                player_spray: None,
                entity_index: hit.entity,
                model_index: hit.model,
            });
        }
        if sparks {
            let direction = Vec3::new(
                rng.float(4.0, 10.0) * hit.normal.x,
                rng.float(4.0, 10.0) * hit.normal.y,
                rng.float(4.0, 10.0) * hit.normal.z,
            );
            let speed = rng.float(4.0, 10.0);
            let count = rng.long(15, 30);
            self.particles.spawn_effect(
                now,
                &cs_clientcore::tempents::ParticleEffect::StreakSplash {
                    start: hit.pos,
                    direction,
                    color: 4,
                    count: count as u16,
                    speed: speed as u16,
                    random_velocity: 75,
                },
            );
        }
        self.spawn_wall_puff(hit.pos + hit.normal * 5.0, hit.normal, 25, style, now, rng);
    }

    /// `EV_HLDM_CreateSmoke` with smoke type 2: one of `wall_puff1..4.spr` drifting off the
    /// surface, additive at render amount 150, played at 35 fps.
    fn spawn_wall_puff(
        &mut self,
        origin: Vec3,
        dir: Vec3,
        speed: i32,
        style: ImpactStyle,
        now: f64,
        rng: &mut FxRandom,
    ) {
        let sprite = WALL_PUFF_SPRITES[rng.long(0, 3) as usize];
        let scale = rng.float(0.0, style.scale * 0.5) + style.scale;
        let speed = speed + rng.long(0, 5);
        if self.wall_puffs.len() >= MAX_WALL_PUFFS {
            self.wall_puffs.remove(0);
        }
        self.wall_puffs.push(ActiveWallPuff {
            sprite,
            origin,
            vel: dir * speed as f32,
            born: now,
            die: now + WALL_PUFF_FRAMES / WALL_PUFF_FPS,
            scale,
            rgb: style.rgb,
        });
    }

    /// Moves the wall puffs one `1/60 s` step at a time the way the smoke's update callback
    /// (`wind` variant) does: after frame 7 the drift slows (`0.97` per step) and rises, after
    /// frame 6 the shared wind (a random-walk per axis, direction flips on a `1/11` draw once
    /// it has built up past 3) pushes it sideways.
    fn step_wall_puffs(&mut self, now: f64) {
        let dt = (now - self.puff_clock).clamp(0.0, 0.25);
        self.puff_clock = now;
        self.puff_step_acc += dt;
        while self.puff_step_acc >= WALL_PUFF_STEP {
            self.puff_step_acc -= WALL_PUFF_STEP;
            let step = WALL_PUFF_STEP as f32;
            let coll = self.collision.clone();
            for p in &mut self.wall_puffs {
                let to = p.origin + p.vel * step;
                // `FTENT_COLLIDEWORLD`: a puff that runs into the world stops there and its
                // hit callback (`sub_10002DC0`) throws it back along the surface.
                match coll
                    .as_ref()
                    .map(|c| c.trace_world(p.origin, to, Hull::Point))
                {
                    Some(tr) if tr.fraction < 1.0 && !tr.start_solid => {
                        p.origin = tr.end_pos;
                        p.vel = wall_puff_hit_velocity(p.vel, tr.plane_normal);
                    }
                    _ => p.origin = to,
                }
                let frame = ((now - p.born).max(0.0) * WALL_PUFF_FPS) as f32;
                if frame > 7.0 {
                    p.vel.x *= 0.97;
                    p.vel.y *= 0.97;
                    p.vel.z = (p.vel.z * 0.97 + 0.7).min(70.0);
                }
                if frame > 6.0 {
                    let wind = &mut self.puff_wind;
                    for axis in 0..2 {
                        wind.acc[axis] = (wind.acc[axis] + 0.075).min(5.0);
                        let push = wind.acc[axis];
                        let v = if axis == 0 {
                            &mut p.vel.x
                        } else {
                            &mut p.vel.y
                        };
                        match wind.dir[axis] {
                            1 => *v += push,
                            0 => *v -= push,
                            _ => {}
                        }
                    }
                    // The y axis flips first, then x (the order of the original).
                    for axis in [1usize, 0] {
                        if self.puff_rng.long(0, 10) == 0 && self.puff_wind.acc[axis] > 3.0 {
                            self.puff_wind.acc[axis] = 0.0;
                            self.puff_wind.dir[axis] = 1 - self.puff_wind.dir[axis];
                        }
                    }
                }
            }
        }
        self.wall_puffs.retain(|p| p.die > now);
    }

    fn emit_wall_puffs(&mut self, out: &mut FrameView, now: f64, entity_time: f32) {
        self.step_wall_puffs(now);
        if self.wall_puffs.is_empty() {
            return;
        }
        for i in 0..self.wall_puffs.len() {
            let p = self.wall_puffs[i];
            let Some(handle) = self.client_handle(p.sprite) else {
                continue;
            };
            let mut r = RenderEntity::new(6300u16.wrapping_add(i as u16), handle, p.origin);
            r.frame = (((now - p.born).max(0.0) * WALL_PUFF_FPS) as f32)
                .min(WALL_PUFF_FRAMES as f32 - 1.0);
            r.animtime = entity_time;
            r.framerate = WALL_PUFF_FPS as f32;
            r.scale = p.scale;
            r.rendermode = EntRenderMode::TransAdd;
            r.renderamt = 150;
            r.rendercolor = p.rgb;
            out.scene.entities.push(r);
            out.stats.sprites += 1;
        }
    }

    fn emit_client_hitboxes(
        &mut self,
        entities: &[RenderEntity],
        beams: &mut Vec<FxBeam>,
        now_sec: f32,
    ) {
        let Some(ref vfs) = self.vfs else {
            return;
        };
        for ent in entities {
            if (ent.effects & EF_NODRAW) != 0 || !ent.player {
                continue;
            }
            let Some(entry) = self.models.get(ent.model) else {
                continue;
            };
            if entry.kind != ModelKind::Studio {
                continue;
            }
            let key = entry.name.to_ascii_lowercase();
            let mdl = self
                .hitbox_models
                .entry(key)
                .or_insert_with(|| StudioModel::load(vfs, &entry.name).ok().map(Arc::new))
                .clone();
            let Some(mdl) = mdl else {
                continue;
            };
            if mdl.hitboxes.is_empty() || mdl.sequences.is_empty() {
                continue;
            }
            let seq_idx = (ent.sequence.max(0) as usize).min(mdl.sequences.len() - 1);
            let seq = &mdl.sequences[seq_idx];
            let frame = studio_frame(
                ent.frame,
                ent.animtime,
                ent.framerate,
                now_sec,
                seq.fps,
                seq.num_frames,
                seq.flags & STUDIO_LOOPING != 0,
            );
            let bones = mdl.evaluate_bones_full(&cs_assets::mdl::BoneEvalParams {
                sequence: seq_idx,
                frame,
                loop_anim: seq.flags & STUDIO_LOOPING != 0,
                blending: ent.blending,
                controller: ent.controllers,
                mouth: ent.mouth,
                prev_sequence: None,
                gait: ent
                    .gait
                    .map(|(gs, gf)| ((gs.max(0) as usize).min(mdl.sequences.len() - 1), gf)),
            });
            let ent_mat =
                crate::render::scene::studio_matrix(ent.origin, ent.angles, ent.scale, ent.player);
            const EDGES: [(usize, usize); 12] = [
                (0, 1),
                (1, 2),
                (2, 3),
                (3, 0),
                (4, 5),
                (5, 6),
                (6, 7),
                (7, 4),
                (0, 4),
                (1, 5),
                (2, 6),
                (3, 7),
            ];
            for hb in &mdl.hitboxes {
                let Some(bm) = bones.get(hb.bone) else {
                    continue;
                };
                let m = ent_mat * *bm;
                let lo = hb.bbmin;
                let hi = hb.bbmax;
                let corners = [
                    m.transform_point3(Vec3::new(lo[0], lo[1], lo[2])),
                    m.transform_point3(Vec3::new(hi[0], lo[1], lo[2])),
                    m.transform_point3(Vec3::new(hi[0], hi[1], lo[2])),
                    m.transform_point3(Vec3::new(lo[0], hi[1], lo[2])),
                    m.transform_point3(Vec3::new(lo[0], lo[1], hi[2])),
                    m.transform_point3(Vec3::new(hi[0], lo[1], hi[2])),
                    m.transform_point3(Vec3::new(hi[0], hi[1], hi[2])),
                    m.transform_point3(Vec3::new(lo[0], hi[1], hi[2])),
                ];
                let color = match hb.group {
                    1 => [1.0, 0.2, 0.2, 0.95],
                    2 | 3 => [1.0, 0.55, 0.15, 0.95],
                    4 | 5 => [1.0, 0.95, 0.2, 0.95],
                    6 | 7 => [0.25, 0.9, 0.35, 0.95],
                    _ => [0.85, 0.85, 0.85, 0.9],
                };
                for (a, b) in EDGES {
                    beams.push(FxBeam::flat(corners[a], corners[b], 0.9, color, true));
                }
            }
        }
    }

    fn surface_char_at(&self, pos: Vec3, normal: Vec3, brush: Option<&BrushCollider>) -> u8 {
        let Some(ref bsp) = self.bsp else {
            return CHAR_TEX_CONCRETE;
        };
        let (faces, cmp_normal) = if let Some(b) = brush {
            let local_pos = world_to_brush_local(pos, b.origin, b.angles);
            let local_norm = world_to_brush_local(normal, Vec3::ZERO, b.angles);
            (
                query_submodel_faces_in_sphere(bsp, b.submodel as usize, local_pos, 16.0),
                local_norm,
            )
        } else {
            (bsp.query_faces_in_sphere(pos, 16.0), normal)
        };
        let best = faces.iter().max_by(|a, b| {
            a.normal
                .dot(cmp_normal)
                .partial_cmp(&b.normal.dot(cmp_normal))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let Some(poly) = best else {
            return CHAR_TEX_CONCRETE;
        };
        let Some(face) = bsp.faces.get(poly.face_index) else {
            return CHAR_TEX_CONCRETE;
        };
        let Some(ti) = bsp.texinfos.get(usize::from(face.texinfo)) else {
            return CHAR_TEX_CONCRETE;
        };
        let Some(tex) = usize::try_from(ti.miptex)
            .ok()
            .and_then(|i| bsp.textures.get(i))
        else {
            return CHAR_TEX_CONCRETE;
        };
        surface_material_to_char(self.materials.lookup(&tex.name))
    }

    fn ensure_seq_cache_entry(&mut self, lower_path: &str) {
        if self.vm_seq_cache.contains_key(lower_path) {
            return;
        }
        let meta = self
            .vfs
            .as_ref()
            .and_then(|vfs| vfs.read_bytes(lower_path).ok())
            .and_then(|bytes| {
                let linear = studio_sequence_linear_movements(&bytes);
                let m = StudioModel::parse(&bytes).ok()?;
                Some(
                    m.sequences
                        .into_iter()
                        .enumerate()
                        .map(|(i, s)| CachedSeqMeta {
                            fps: s.fps,
                            num_frames: s.num_frames,
                            num_blends: s.num_blends.max(1),
                            looping: (s.flags & STUDIO_LOOPING) != 0,
                            linearmovement: linear.get(i).copied().unwrap_or(Vec3::ZERO),
                            events: s.events,
                        })
                        .collect(),
                )
            })
            .unwrap_or_default();
        self.vm_seq_cache.insert(lower_path.to_string(), meta);
    }

    fn load_studio_model_cached(&mut self, model_path: &str) -> Option<Arc<StudioModel>> {
        let vfs = self.vfs.as_ref()?;
        let key = model_path.to_ascii_lowercase();
        self.hitbox_models
            .entry(key)
            .or_insert_with(|| StudioModel::load(vfs, model_path).ok().map(Arc::new))
            .clone()
    }

    fn resolve_viewmodel_muzzle_pos(
        &mut self,
        vm: &ViewmodelView,
        cur_frame: f32,
        looping: bool,
        eye: Vec3,
        view_plus_punch: Vec3,
        attachment: usize,
    ) -> Vec3 {
        if let Some(mdl) = self.load_studio_model_cached(&vm.path)
            && !mdl.sequences.is_empty()
            && !mdl.attachments.is_empty()
        {
            let seq_idx = (vm.sequence.max(0) as usize).min(mdl.sequences.len() - 1);
            let bones = mdl.evaluate_bones_full(&cs_assets::mdl::BoneEvalParams {
                sequence: seq_idx,
                frame: cur_frame,
                loop_anim: looping,
                ..Default::default()
            });
            let vm_xf = viewmodel_transform_with_angles(
                eye,
                view_plus_punch.y,
                view_plus_punch.x,
                view_plus_punch.z,
                Vec3::ZERO,
                vm.right_hand,
            );
            let atts = mdl.evaluate_attachments(vm_xf, &bones);
            let pos = atts[attachment.min(3)];
            if pos.is_finite() {
                return pos;
            }
        }
        let (fwd, right, up) = crate::render::scene::angle_vectors(view_plus_punch);
        let side = if vm.right_hand { 1.0 } else { -1.0 };
        let att_side = if attachment == 1 { -side } else { side };
        eye + fwd * 24.0 + right * (6.0 * att_side) - up * 4.0
    }

    /// World position of attachment `attachment` (`0..4`) of a posed studio entity
    /// (`ent->attachment[]`), `None` when its model has no such attachment.
    fn entity_attachment_world(
        &mut self,
        r: &RenderEntity,
        attachment: usize,
        entity_time: f32,
    ) -> Option<Vec3> {
        self.vfs.as_ref()?;
        let path = self.models.get(r.model).map(|e| e.name.clone())?;
        let mdl = self.load_studio_model_cached(&path)?;
        if mdl.sequences.is_empty() || attachment >= mdl.attachments.len().min(4) {
            return None;
        }
        let seq_idx = (r.sequence.max(0) as usize).min(mdl.sequences.len() - 1);
        let seq = &mdl.sequences[seq_idx];
        let frame = studio_frame(
            r.frame,
            r.animtime,
            r.framerate,
            entity_time,
            seq.fps,
            seq.num_frames,
            (seq.flags & STUDIO_LOOPING) != 0,
        );
        let bones = mdl.evaluate_bones_full(&cs_assets::mdl::BoneEvalParams {
            sequence: seq_idx,
            frame,
            loop_anim: (seq.flags & STUDIO_LOOPING) != 0,
            blending: r.blending,
            controller: r.controllers,
            mouth: r.mouth,
            prev_sequence: None,
            gait: None,
        });
        let ent_mat = crate::render::scene::studio_matrix(r.origin, r.angles, r.scale, r.player);
        let pos = mdl.evaluate_attachments(ent_mat, &bones)[attachment];
        pos.is_finite().then_some(pos)
    }

    /// World-space origin of `"Bip01 Pelvis"` for a posed player model, matching retail
    /// `client.dll:0x1004d2e3..0x1004d348` (`bonetransform[pelvis][0..2][3]`).
    /// Returns `None` when no VFS/MDL is available or the model has no `"Bip01 Pelvis"` bone.
    fn player_pelvis_world_origin(&mut self, r: &RenderEntity, entity_time: f32) -> Option<Vec3> {
        self.vfs.as_ref()?;
        let path = self.models.get(r.model).map(|e| e.name.clone())?;
        let mdl = self.load_studio_model_cached(&path)?;
        let pelvis = mdl.pelvis_bone_index()?;
        if mdl.sequences.is_empty() {
            return None;
        }
        let seq_idx = (r.sequence.max(0) as usize).min(mdl.sequences.len() - 1);
        let seq = &mdl.sequences[seq_idx];
        let frame = studio_frame(
            r.frame,
            r.animtime,
            r.framerate,
            entity_time,
            seq.fps,
            seq.num_frames,
            (seq.flags & STUDIO_LOOPING) != 0,
        );
        let prev_sequence = r.prev_sequence.map(|(ps, pf, w)| {
            let pi = (ps.max(0) as usize).min(mdl.sequences.len() - 1);
            let p_loop = (mdl.sequences[pi].flags & STUDIO_LOOPING) != 0;
            (pi, pf, p_loop, w)
        });
        let gait = r
            .gait
            .map(|(gs, gf)| ((gs.max(0) as usize).min(mdl.sequences.len() - 1), gf));
        let bones = mdl.evaluate_bones_full_ex(
            &cs_assets::mdl::BoneEvalParams {
                sequence: seq_idx,
                frame,
                loop_anim: (seq.flags & STUDIO_LOOPING) != 0,
                blending: r.blending,
                controller: r.controllers,
                mouth: r.mouth,
                prev_sequence,
                gait,
            },
            r.prev_seq_blending,
        );
        let bm = *bones.get(pelvis)?;
        let ent_mat = crate::render::scene::studio_matrix(r.origin, r.angles, r.scale, r.player);
        let pos = (ent_mat * bm).w_axis.truncate();
        pos.is_finite().then_some(pos)
    }

    fn resolve_third_person_muzzle_pos(
        &mut self,
        r: &RenderEntity,
        raw_angles: Vec3,
        entity_time: f32,
    ) -> Vec3 {
        if self.vfs.is_some()
            && let Some(parent_path) = self.models.get(r.model).map(|e| e.name.clone())
            && let Some(parent_mdl) = self.load_studio_model_cached(&parent_path)
            && !parent_mdl.sequences.is_empty()
        {
            let seq_idx = (r.sequence.max(0) as usize).min(parent_mdl.sequences.len() - 1);
            let seq = &parent_mdl.sequences[seq_idx];
            let frame = studio_frame(
                r.frame,
                r.animtime,
                r.framerate,
                entity_time,
                seq.fps,
                seq.num_frames,
                (seq.flags & STUDIO_LOOPING) != 0,
            );
            let parent_bones = parent_mdl.evaluate_bones_full(&cs_assets::mdl::BoneEvalParams {
                sequence: seq_idx,
                frame,
                loop_anim: (seq.flags & STUDIO_LOOPING) != 0,
                blending: r.blending,
                controller: r.controllers,
                mouth: r.mouth,
                prev_sequence: None,
                gait: r
                    .gait
                    .map(|(gs, gf)| ((gs.max(0) as usize).min(parent_mdl.sequences.len() - 1), gf)),
            });
            let ent_mat =
                crate::render::scene::studio_matrix(r.origin, r.angles, r.scale, r.player);
            if let Some(att_path) = r
                .attached
                .and_then(|h| self.models.get(h))
                .map(|e| e.name.clone())
                && let Some(p_mdl) = self.load_studio_model_cached(&att_path)
                && !p_mdl.attachments.is_empty()
            {
                let merged_bones = p_mdl.evaluate_bones_merged(&parent_mdl, &parent_bones);
                let pos = p_mdl.evaluate_attachments(ent_mat, &merged_bones)[0];
                if pos.is_finite() {
                    return pos;
                }
            }
            if !parent_mdl.attachments.is_empty() {
                let pos = parent_mdl.evaluate_attachments(ent_mat, &parent_bones)[0];
                if pos.is_finite() {
                    return pos;
                }
            }
        }
        let (fwd, _, _) = crate::render::scene::angle_vectors(raw_angles);
        r.origin + Vec3::new(0.0, 0.0, 20.0) + fwd * 24.0
    }

    fn upsert_muzzle_flash(&mut self, flash: ActiveMuzzleFlash) {
        if let Some(existing) = self
            .muzzle_flashes
            .iter_mut()
            .find(|m| m.source_entity == flash.source_entity && m.attachment == flash.attachment)
        {
            *existing = flash;
        } else if self.muzzle_flashes.len() < 64 {
            self.muzzle_flashes.push(flash);
        }
    }

    fn emit_muzzle_flashes(&mut self, out: &mut FrameView, now: f64) {
        self.muzzle_flashes.retain(|m| m.die > now);
        for i in 0..self.muzzle_flashes.len() {
            let mf = self.muzzle_flashes[i];
            let Some(handle) = self.client_handle(mf.sprite_path) else {
                continue;
            };
            let mut r = RenderEntity::new(6000u16.wrapping_add(i as u16), handle, mf.origin);
            r.angles = Vec3::new(0.0, 0.0, mf.roll_deg);
            r.frame = mf.frame;
            r.scale = mf.scale;
            r.rendermode = EntRenderMode::TransAdd;
            r.renderamt = 255;
            r.rendercolor = [255, 255, 255];
            r.attachment_anchor = Some((mf.source_entity, mf.attachment));
            out.scene.entities.push(r);
            out.stats.sprites += 1;
        }
    }

    fn emit_weather_splashes(&mut self, out: &mut FrameView, now: f64, entity_time: f32) {
        self.weather_splashes.retain(|s| s.die > now);
        if self.weather_splashes.is_empty() {
            return;
        }
        let Some(handle) = self.client_handle(WEATHER_SPLASH_SPRITE) else {
            return;
        };
        for (i, &sp) in self.weather_splashes.iter().enumerate() {
            let frac = ((sp.die - now) / WEATHER_SPLASH_LIFE_SECS).clamp(0.0, 1.0) as f32;
            let mut r = RenderEntity::new(6100u16.wrapping_add(i as u16), handle, sp.origin);
            r.frame = ((now - sp.born).max(0.0) as f32 * 18.0).min(4.0);
            r.animtime = entity_time;
            r.framerate = 18.0;
            r.scale = sp.scale;
            r.rendermode = EntRenderMode::TransAdd;
            r.renderamt = (frac * 200.0).round() as u8;
            r.rendercolor = [220, 235, 255];
            out.scene.entities.push(r);
            out.stats.sprites += 1;
        }
    }

    fn sync_and_emit_corpses(
        &mut self,
        fx: &ClientEffects,
        out: &mut FrameView,
        now: f64,
        entity_time: f32,
        corpsestay: f32,
    ) {
        let hud_corpses = &fx.hud.corpses;
        if hud_corpses.is_empty() {
            self.corpses.clear();
            self.last_hud_corpse_len = 0;
            return;
        }
        let hud_len = hud_corpses.len();
        let needs_resync = hud_len < self.last_hud_corpse_len
            || (hud_len == self.last_hud_corpse_len
                && hud_corpses
                    .last()
                    .zip(self.corpses.last())
                    .is_some_and(|(rec, existing)| {
                        (existing.origin - rec.origin).length_squared() > 1e-4
                            || existing.sequence != i32::from(rec.sequence)
                            || existing.body != i32::from(rec.body)
                            || existing.player_id != rec.player_id
                    }));
        if needs_resync {
            let prev = std::mem::take(&mut self.corpses);
            for rec in hud_corpses {
                if let Some(model_path) = resolve_corpse_model_path(&rec.model) {
                    let seq_i32 = i32::from(rec.sequence);
                    let body_i32 = i32::from(rec.body);
                    let spawn_time = if rec.spawn_time > 0.0 && rec.spawn_time.is_finite() {
                        rec.spawn_time
                    } else {
                        prev.iter()
                            .find(|c| {
                                c.model_path == model_path
                                    && (c.origin - rec.origin).length_squared() <= 1e-4
                                    && c.sequence == seq_i32
                                    && c.body == body_i32
                                    && c.player_id == rec.player_id
                            })
                            .map_or(now, |c| c.spawn_time)
                    };
                    self.corpses.push(ActiveCorpse {
                        model_path,
                        // `CorpseRecord.origin` is already scaled `/ 128.0` in `cs-clientcore`.
                        origin: rec.origin,
                        angles: rec.angles,
                        sequence: seq_i32,
                        body: body_i32,
                        player_id: rec.player_id,
                        spawn_time,
                        anim_offset_sec: rec.delay,
                    });
                }
            }
        } else if hud_len > self.last_hud_corpse_len {
            for rec in &hud_corpses[self.last_hud_corpse_len..] {
                if let Some(model_path) = resolve_corpse_model_path(&rec.model) {
                    let spawn_time = if rec.spawn_time > 0.0 && rec.spawn_time.is_finite() {
                        rec.spawn_time
                    } else {
                        now
                    };
                    self.corpses.push(ActiveCorpse {
                        model_path,
                        // `CorpseRecord.origin` is already scaled `/ 128.0` in `cs-clientcore`.
                        origin: rec.origin,
                        angles: rec.angles,
                        sequence: i32::from(rec.sequence),
                        body: i32::from(rec.body),
                        player_id: rec.player_id,
                        spawn_time,
                        anim_offset_sec: rec.delay,
                    });
                }
            }
        }
        self.last_hud_corpse_len = hud_len;

        let stay = if corpsestay.is_finite() {
            corpsestay.max(0.0)
        } else {
            600.0
        };
        if stay <= 0.0 {
            return;
        }
        for i in 0..self.corpses.len() {
            let age = (now - self.corpses[i].spawn_time).max(0.0);
            if age >= f64::from(stay) + CORPSE_FADE_SECS {
                continue;
            }
            let model_path = self.corpses[i].model_path.clone();
            let Some(handle) = self.client_handle(&model_path) else {
                continue;
            };
            let corpse = &self.corpses[i];
            let elapsed = (age as f32 - corpse.anim_offset_sec).max(0.0);
            let mut r = RenderEntity::new(5000u16.wrapping_add(i as u16), handle, corpse.origin);
            r.angles = corpse.angles;
            r.sequence = corpse.sequence;
            r.body = corpse.body;
            r.frame = 0.0;
            r.framerate = 1.0;
            r.animtime = entity_time - elapsed;
            r.player = true;
            r.blending = [127, 127];
            r.controllers = [127; 4];
            r.gait = None;
            if age < f64::from(stay) {
                r.rendermode = EntRenderMode::Normal;
                r.renderamt = 255;
                r.renderfx = RENDERFX_DEAD_PLAYER;
            } else {
                let frac = (1.0 - (age - f64::from(stay)) / CORPSE_FADE_SECS).clamp(0.0, 1.0);
                let amt = (frac * 255.0).round() as u8;
                if amt == 0 {
                    continue;
                }
                r.rendermode = EntRenderMode::TransTexture;
                r.renderamt = amt;
                r.renderfx = 0;
            }
            out.scene.entities.push(r);
            out.stats.studio += 1;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sample_viewmodel_events_into(
        &mut self,
        vm: &ViewmodelView,
        prev_anim: Option<ViewAnimState>,
        now_sec: f32,
        now: f64,
        eye: Vec3,
        view_plus_punch: Vec3,
        out_anim_sounds: &mut Vec<String>,
    ) {
        self.vm_key_scratch.clear();
        self.vm_key_scratch
            .extend(vm.path.chars().map(|c| c.to_ascii_lowercase()));
        if !self.vm_seq_cache.contains_key(&self.vm_key_scratch) {
            let key = self.vm_key_scratch.clone();
            self.ensure_seq_cache_entry(&key);
        }
        let seq_idx = vm.sequence.max(0) as usize;
        let Some((fps, num_frames, looping)) = self
            .vm_seq_cache
            .get(&self.vm_key_scratch)
            .and_then(|v| v.get(seq_idx))
            .map(|m| (m.fps, m.num_frames, m.looping))
        else {
            return;
        };
        let span = num_frames.saturating_sub(1) as f32;
        let elapsed_frames = ((now_sec - vm.animtime).max(0.0)) * fps;
        // For non-looping sequences, reach the exact terminal frame `num_frames - 1` (unlike
        // `studio_frame`'s `span - 0.001` pose clamp) so end-frame 5004 events such as
        // `v_tmp.mdl` draw (`f16/17`) and `v_xm1014.mdl` start_reload (`f20/21`) always fire.
        let cur_frame = if num_frames <= 1 {
            0.0
        } else if looping {
            elapsed_frames.rem_euclid(span)
        } else {
            elapsed_frames.min(span)
        };
        let cur_gen = self.anim.map_or(0, |a| a.generation);
        let switched_anim = self.last_vm_path != self.vm_key_scratch
            || self.last_vm_seq != vm.sequence
            || (self.last_vm_animtime - vm.animtime).abs() > 1e-4
            || self.last_vm_gen != cur_gen
            || prev_anim.is_none_or(|a| {
                a.sequence != vm.sequence
                    || (a.started - vm.animtime).abs() > 1e-4
                    || a.generation != cur_gen
            });
        let prev_frame = if switched_anim {
            -0.01
        } else {
            self.last_vm_frame
        };
        if self.last_vm_path != self.vm_key_scratch {
            self.last_vm_path.clear();
            self.last_vm_path.push_str(&self.vm_key_scratch);
        }
        self.last_vm_seq = vm.sequence;
        self.last_vm_animtime = vm.animtime;
        self.last_vm_gen = cur_gen;
        self.last_vm_frame = cur_frame;

        let suppress_silenced_flash = (self.vm_key_scratch.ends_with("v_m4a1.mdl")
            && (1..=3).contains(&vm.sequence))
            || (self.vm_key_scratch.ends_with("v_usp.mdl") && (1..=4).contains(&vm.sequence));
        let wrapped = looping && !switched_anim && cur_frame < prev_frame;

        let mut muzzle_events: Vec<(usize, &'static str, f32)> = Vec::new();
        if let Some(seq_meta) = self
            .vm_seq_cache
            .get(&self.vm_key_scratch)
            .and_then(|v| v.get(seq_idx))
        {
            for ev in &seq_meta.events {
                let f = ev.frame as f32;
                let crossed = if wrapped {
                    (f > prev_frame && f <= span) || (f >= 0.0 && f <= cur_frame)
                } else {
                    cur_frame > prev_frame && f > prev_frame && f <= cur_frame
                };
                if crossed {
                    match ev.event {
                        5001 | 5011 | 5021 | 5031 if !suppress_silenced_flash => {
                            let (fwd, _, _) = crate::render::scene::angle_vectors(view_plus_punch);
                            self.dlights.add_light(DynamicLight {
                                key: 9999,
                                entity_light: false,
                                origin: eye + fwd * 26.0,
                                radius: 180.0,
                                color: [255, 195, 95],
                                die: now + 0.05,
                                decay: 1800.0,
                            });
                            let attachment = ((ev.event / 10) % 10).clamp(0, 3) as usize;
                            let (sprite_path, scale) = parse_muzzleflash_options(&ev.options);
                            muzzle_events.push((attachment, sprite_path, scale));
                        }
                        5004 if !ev.options.is_empty() => {
                            let normalized = normalize_mdl_event_sound(&ev.options);
                            if !normalized.is_empty() {
                                out_anim_sounds.push(normalized);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        for (attachment, sprite_path, scale) in muzzle_events {
            let muzzle_pos = self.resolve_viewmodel_muzzle_pos(
                vm,
                cur_frame,
                looping,
                eye,
                view_plus_punch,
                attachment,
            );
            self.upsert_muzzle_flash(ActiveMuzzleFlash {
                source_entity: 0,
                attachment: attachment as u8,
                sprite_path,
                origin: muzzle_pos,
                roll_deg: (((now * 997.0) as u32).wrapping_add(attachment as u32 * 97) % 360)
                    as f32,
                scale,
                frame: 0.0,
                die: now + MUZZLEFLASH_LIFE_SECS,
            });
        }
    }

    /// `R_AddEntity`'s input for one entity of the frame.
    fn render_entity(
        &mut self,
        e: &VisibleEntity,
        dt: f32,
        entity_time: f32,
        out_prev_seq_blendings: &mut Vec<(u16, [u8; 2])>,
    ) -> Option<RenderEntity> {
        let player_model = (e.kind == EntityKind::Player)
            .then(|| e.number.checked_sub(1))
            .flatten()
            .and_then(|slot| u8::try_from(slot).ok())
            .and_then(|slot| self.player_model_handle(slot));
        let model = match player_model {
            Some(h) => h,
            None => self.models.resolve(i32::from(e.modelindex))?,
        };
        let s = &e.state;
        let mut r = RenderEntity::new(e.number, model, e.origin);
        r.angles = e.angles;
        r.frame = e.frame;
        r.sequence = i32::from(e.sequence);
        r.animtime = s.animtime;
        r.framerate = s.framerate;
        r.skin = i32::from(s.skin);
        r.body = i32::from(s.body);
        r.effects = s.effects;
        r.player = e.kind == EntityKind::Player;
        r.rendermode = EntRenderMode::from_raw(e.rendermode);
        r.renderamt = e.renderamt;
        r.rendercolor = e.rendercolor;
        r.renderfx = e.renderfx;
        r.scale = s.scale;
        r.solid = i32::from(s.solid);
        r.mins = s.mins;
        r.maxs = s.maxs;
        r.usehull = s.usehull;
        r.controllers = s.controller;
        r.mouth = self.entity_mouth(e.number);
        r.blending = s.blending;
        r.scroll_speed = conveyor_scroll_speed(e.rendercolor);

        let lower_model = self
            .models
            .get(model)
            .map(|entry| entry.name.to_ascii_lowercase());
        if let Some(ref lower) = lower_model
            && !self.vm_seq_cache.contains_key(lower)
            && self.vfs.is_some()
        {
            self.ensure_seq_cache_entry(lower);
        }

        // Sequence crossfade (0.1s ramp from latched.prevsequence) in server `cl_time` domain.
        let seq_elapsed = (entity_time - e.latched.sequencetime).max(0.0);
        if i32::from(e.latched.prevsequence) != r.sequence
            && e.latched.sequencetime > 0.0
            && seq_elapsed < 0.1
        {
            let prev_seq = i32::from(e.latched.prevsequence);
            let prev_num_frames = lower_model
                .as_deref()
                .and_then(|lower| self.vm_seq_cache.get(lower))
                .and_then(|v| v.get(prev_seq.max(0) as usize))
                .map(|m| m.num_frames)
                .unwrap_or_else(|| {
                    if r.player {
                        default_player_gait_seq(prev_seq).1
                    } else {
                        32
                    }
                });
            let prev_frame_idx = prev_sequence_frame_index(e.latched.prevframe, prev_num_frames);
            r.prev_sequence = Some((
                prev_seq,
                prev_frame_idx,
                (1.0 - seq_elapsed / 0.1).clamp(0.0, 1.0),
            ));
            r.prev_seq_blending = Some(e.latched.prevseqblending);
            out_prev_seq_blendings.push((e.number, e.latched.prevseqblending));
        }

        // Player lower-body gait, leg heading, 9-blend neutral controllers, and aim pitch blending
        // (`GameStudioModelRenderer.cpp` `StudioEstimateGait` / `StudioProcessGait` / `StudioPlayerBlend`).
        if r.player && r.renderfx != RENDERFX_DEAD_PLAYER {
            let upper_num_blends = lower_model
                .as_deref()
                .and_then(|lower| self.vm_seq_cache.get(lower))
                .and_then(|v| v.get(r.sequence.max(0) as usize))
                .map(|m| m.num_blends)
                .unwrap_or_else(|| {
                    if lower_model
                        .as_deref()
                        .is_some_and(|m| m.contains("models/player/"))
                    {
                        9
                    } else {
                        1
                    }
                });
            if s.gaitsequence > 0 {
                let gait_seq = i32::from(s.gaitsequence);
                let seq_meta = lower_model
                    .as_deref()
                    .and_then(|lower| self.vm_seq_cache.get(lower))
                    .and_then(|v| v.get(gait_seq as usize))
                    .map(|m| (m.fps, m.num_frames, m.looping, m.linearmovement.x));
                let gait_state = self.player_gaits.entry(e.number).or_insert_with(|| {
                    PlayerGaitState::new(e.origin, e.angles.y, e.latched.gaitframe, gait_seq)
                });
                gait_state.estimate_from_origin = self.gait_estimation;
                // `entity_state_t` carries no velocity on the wire: `curstate.velocity` is zero.
                gait_state.entity_velocity = Vec3::ZERO;
                let (gait_yaw, blending, controllers, gait_frame) = studio_process_gait_for_blends(
                    gait_state,
                    e.origin,
                    e.angles,
                    gait_seq,
                    s.framerate,
                    dt,
                    seq_meta,
                    upper_num_blends,
                );
                r.angles.y = gait_yaw;
                r.blending = blending;
                r.controllers = controllers;
                r.gait = Some((gait_seq, gait_frame));
            } else {
                // `gaitsequence == 0`: center horizontal aim blend so 9-blend models don't twist left.
                r.blending[0] = 127;
                if upper_num_blends == 9 {
                    r.blending[1] = studio_player_blend(e.angles.x);
                    r.controllers = [127; 4];
                }
            }
        }

        if r.player && s.weaponmodel != 0 {
            r.attached = self.models.resolve(i32::from(s.weaponmodel));
        }
        Some(r)
    }

    fn render_tempent(
        &mut self,
        t: &TempEnt,
        index: u16,
        anim_clock_offset: f32,
    ) -> Option<RenderEntity> {
        if t.has(ftent::NOMODEL) {
            return None;
        }
        let model = self.handle_of(&t.model)?;
        let mut r = RenderEntity::new(index.wrapping_add(4096), model, t.origin);
        r.angles = t.angles;
        r.frame = t.frame;
        r.animtime = t.born as f32 + anim_clock_offset;
        r.framerate = t.framerate;
        r.body = t.body as i32;
        r.rendermode = EntRenderMode::from_raw(match t.render_mode {
            RenderMode::Normal => 0,
            RenderMode::TransColor => 1,
            RenderMode::TransTexture => 2,
            RenderMode::Glow => 3,
            RenderMode::TransAlpha => 4,
            RenderMode::TransAdd => 5,
        });
        r.renderamt = t.render_amt.clamp(0.0, 255.0) as u8;
        r.rendercolor = match t.palette_color {
            Some(idx) => self.resolve_palette_color(idx),
            None => t.render_color,
        };
        r.renderfx = t.render_fx;
        r.scale = t.scale;
        Some(r)
    }

    /// Suppress `EntRenderMode::Glow` entities and `TE_GLOWSPRITE` tempents occluded by world BSP
    /// or opaque `SOLID_BSP` brush entities (`R_SpriteGlowBlend`, `ref/gl/gl_sprite.c:220-242`,
    /// read 2026-11-25).
    fn apply_glow_occlusion(&self, scene: &mut SceneFrame, trace_glow: bool) {
        let Some(world) = self.collision.as_deref() else {
            return;
        };
        if !scene
            .entities
            .iter()
            .any(|e| e.rendermode == EntRenderMode::Glow && (e.effects & EF_NODRAW) == 0)
        {
            return;
        }
        let colliders = collect_opaque_brush_colliders(&scene.entities, &self.models);
        let eye = scene.view.origin;
        // `r_traceglow 1` (hw.dll `0x101fa870` traces with flags 4 instead of 5): studio
        // models block the line of sight too.
        let studio = if trace_glow {
            collect_glow_studio_boxes(&scene.entities, &self.models, eye)
        } else {
            Vec::new()
        };
        for e in &mut scene.entities {
            if e.rendermode == EntRenderMode::Glow
                && (e.effects & EF_NODRAW) == 0
                && trace_glow_occlusion_with_studio(world, &colliders, &studio, eye, e.origin)
            {
                e.renderamt = 0;
                e.effects |= EF_NODRAW;
            }
        }
    }

    /// Where a beam endpoint `(entity, attachment)` is (`sub_101EA7B0`): attachment `1..=4` of the
    /// entity's posed model, attachment `0` its origin, or the view origin for the local player.
    fn beam_point(&mut self, ctx: &BeamPointCtx<'_>, entity: u16, attachment: u8) -> Option<Vec3> {
        let entity_time = ctx.entity_time;
        let scene_entities = ctx.scene_entities;
        crate::render::beam_geom::beam_endpoint(
            ctx.positions,
            ctx.local,
            ctx.eye,
            entity,
            attachment,
            &mut |ent, att| {
                let r = scene_entities.iter().find(|r| r.index == ent)?;
                self.entity_attachment_world(r, usize::from(att - 1), entity_time)
            },
        )
    }

    /// Hands a `TE_BEAM*` / `TE_TRACER` to `BeamSystem`, the single owner of beams and tracers
    /// (GAP-152 removed the second, untextured copy that drew every `TE_BEAMPOINTS` /
    /// `TE_TRACER` twice).
    fn spawn_beam_effect(&mut self, ctx: &BeamPointCtx<'_>, time: f64, effect: &TempEffect) {
        let mut sys = std::mem::take(&mut self.beam_sys);
        sys.spawn_from_temp_effect(time, effect, &mut |e, a| self.beam_point(ctx, e, a));
        self.beam_sys = sys;
    }

    fn take_effect(&mut self, effect: RenderEffect, now: f64) {
        match effect {
            // Handled by `spawn_beam_effect` (it needs the entity table).
            RenderEffect::Beam { .. } => {}
            RenderEffect::Light(l) => {
                let origin = l.origin;
                let radius = l.radius;
                let color = l.color;
                let die = l.die.max(now);
                self.dlights.add_light(l);
                self.glows.push(ActiveGlow {
                    die,
                    origin,
                    size: (radius * 0.08).clamp(2.0, 24.0),
                    color: [
                        f32::from(color[0]) / 255.0,
                        f32::from(color[1]) / 255.0,
                        f32::from(color[2]) / 255.0,
                        0.35,
                    ],
                });
            }
            RenderEffect::Decal {
                position,
                decal,
                decal_name,
                entity,
                model,
                permanent,
            } => {
                if self.pending_decals.len() < 128 {
                    self.pending_decals.push(DecalSpawn {
                        origin: position,
                        decal_name: decal_name
                            .unwrap_or_else(|| format!("{{shot{}", (decal % 5) + 1)),
                        half_size: 16.0,
                        permanent,
                        player_spray: None,
                        entity_index: entity,
                        model_index: model,
                    });
                }
            }
            RenderEffect::PlayerDecal {
                player,
                position,
                entity,
                ..
            } => {
                if self.pending_decals.len() < 128 {
                    self.pending_decals.push(DecalSpawn {
                        origin: position,
                        decal_name: "spray".to_string(),
                        half_size: 24.0,
                        permanent: true,
                        player_spray: Some(player),
                        entity_index: entity,
                        model_index: 0,
                    });
                }
            }
            RenderEffect::Particles(pe) => {
                self.particles.spawn_effect(now, &pe);
                if let cs_clientcore::tempents::ParticleEffect::Gunshot { position, .. } = pe {
                    self.glows.push(ActiveGlow {
                        die: now + 0.12,
                        origin: position,
                        size: 1.5,
                        color: [1.0, 0.85, 0.4, 0.8],
                    });
                }
            }
            RenderEffect::TextMessage(_) => {}
        }
    }

    fn start_view_anim(&mut self, sequence: i32, body: i32, time: f32) {
        self.vm_anim_gen = self.vm_anim_gen.wrapping_add(1);
        self.anim = Some(ViewAnimState {
            sequence,
            body,
            started: time,
            generation: self.vm_anim_gen,
        });
        self.last_weaponanim = sequence;
    }

    /// The view model's animation state machine (`cl_lw 1` predicted events vs `cl_lw 0` / demo
    /// server `svc_weaponanim` + `cd.weaponanim`).
    ///
    /// When `cl_lw` is active (non-demo), animations are driven strictly by weapon `viewmodel`
    /// path/index swaps, `inputs.predicted_view_anims` (`EV_WeaponAnimation`), and local
    /// `FiredEvent`s so consecutive identical sequences (`M3`/`XM1014` shell insert `3 -> 3 -> 3`,
    /// consecutive knife `slash` `6 -> 6`, rapid fire `shoot -> shoot`, one-shot `idle` `0 -> 0`)
    /// always restart cleanly from frame `0` without delayed server echo stutter.
    #[allow(clippy::too_many_arguments)]
    fn update_view_anim(
        &mut self,
        fx: &mut ClientEffects,
        fired: &[FiredEvent],
        weaponanim: i32,
        viewmodel: i32,
        time: f32,
        inputs: &ViewInputs,
        is_demo: bool,
    ) {
        let vm_path_changed =
            !self.vm_path_scratch.is_empty() && self.vm_path_scratch != self.last_vm_anim_path;
        if viewmodel != self.last_viewmodel || vm_path_changed {
            self.last_viewmodel = viewmodel;
            self.last_vm_anim_path.clear();
            self.last_vm_anim_path.push_str(&self.vm_path_scratch);
            self.start_view_anim(weaponanim, 0, time);
        } else if (!inputs.cl_lw || is_demo) && weaponanim != self.last_weaponanim {
            let body = self.anim.map_or(0, |a| a.body);
            self.start_view_anim(weaponanim, body, time);
        }

        let server_anim = fx.hud.server_weapon_anim.take();
        if (!inputs.cl_lw || is_demo)
            && let Some(ViewAnim { sequence, body }) = server_anim
        {
            // Avoid restarting a deploy/weapon animation when the server ack arrives for the
            // same sequence that viewmodel switching already started (< 0.25s so XM1014 0.30s /
            // M3 0.45s consecutive shell-insert anims still restart cleanly).
            let already_started = self.anim.is_some_and(|a| {
                a.sequence == sequence
                    && a.body == body
                    && (time - a.started) >= 0.0
                    && (time - a.started) < 0.25
            });
            if !already_started {
                self.start_view_anim(sequence, body, time);
            }
        }

        if inputs.cl_lw && !is_demo {
            for &(sequence, body) in &inputs.predicted_view_anims {
                self.start_view_anim(sequence, body, time);
            }
        }

        for ev in fired {
            let anim = match &ev.fx {
                EventFx::Weapon(w) if w.local => w.view_anim,
                EventFx::Knife {
                    local: true,
                    view_anim,
                    ..
                } => *view_anim,
                _ => None,
            };
            if let Some(ViewAnim { sequence, body }) = anim {
                self.start_view_anim(sequence, body, time);
            }
        }
    }

    fn populate_viewmodel_into(
        &self,
        out: &mut Option<ViewmodelView>,
        alive: bool,
        fov: f32,
        viewmodel_index: i32,
        inputs: &ViewInputs,
        mirrored: bool,
    ) {
        // Hide the viewmodel at sniper scope zoom tiers (<= 40 deg), keeping AUG/SG552 (55 deg).
        if !alive
            || !inputs.draw_viewmodel
            || inputs.third_person
            || viewmodel_index <= 0
            || fov <= 40.0
            || self.vm_path_scratch.is_empty()
        {
            *out = None;
            return;
        }
        let anim = self.anim.unwrap_or(ViewAnimState {
            sequence: 0,
            body: 0,
            started: 0.0,
            generation: 0,
        });
        if let Some(existing) = out.as_mut() {
            if existing.path != self.vm_path_scratch {
                existing.path.clear();
                existing.path.push_str(&self.vm_path_scratch);
            }
            existing.sequence = anim.sequence;
            existing.body = anim.body;
            existing.animtime = anim.started;
            existing.right_hand = mirrored;
        } else {
            *out = Some(ViewmodelView {
                path: self.vm_path_scratch.clone(),
                sequence: anim.sequence,
                body: anim.body,
                animtime: anim.started,
                right_hand: mirrored,
            });
        }
    }
}

fn is_shadow_eligible(
    e: &VisibleEntity,
    r: &RenderEntity,
    models: &ModelRegistry,
    players: &BTreeMap<u8, cs_clientcore::hud::PlayerScore>,
) -> bool {
    if (r.effects & EF_NODRAW) != 0 || r.rendermode == EntRenderMode::TransAdd {
        return false;
    }
    if r.player {
        if r.renderfx == RENDERFX_DEAD_PLAYER {
            return false;
        }
        let dead = u8::try_from(e.number)
            .ok()
            .and_then(|id| players.get(&id))
            .is_some_and(|p| (p.attrib & 1) != 0);
        return !dead;
    }
    let Some(entry) = models.get(r.model) else {
        return false;
    };
    if entry.kind != ModelKind::Studio {
        return false;
    }
    let is_hostage = contains_ascii_ignore_case(&entry.name, "scientist")
        || contains_ascii_ignore_case(&entry.name, "hostage");
    // Dead hostages switch to MOVETYPE_TOSS (6) + SOLID_NOT (0); live ones stay SOLID_SLIDEBOX (3).
    is_hostage && !(e.state.solid == 0 && e.state.movetype != 0)
}

/// The engine draws the local player's own model only while `CL_IsThirdPerson` (client.dll
/// `0x1005a390`) is true; the observed player of `OBS_IN_EYE` is never drawn.
fn own_entity_hidden(third_person: bool, is_local: bool, observed_in_eye: bool) -> bool {
    (!third_person && is_local) || observed_in_eye
}

fn surface_material_to_char(mat: SurfaceMaterial) -> u8 {
    match mat {
        SurfaceMaterial::Metal => CHAR_TEX_METAL,
        SurfaceMaterial::Dirt | SurfaceMaterial::Grass => CHAR_TEX_DIRT,
        SurfaceMaterial::Vent => CHAR_TEX_VENT,
        SurfaceMaterial::Grate => CHAR_TEX_GRATE,
        SurfaceMaterial::Tile => CHAR_TEX_TILE,
        SurfaceMaterial::Slosh => CHAR_TEX_SLOSH,
        SurfaceMaterial::Wood => CHAR_TEX_WOOD,
        SurfaceMaterial::Computer => CHAR_TEX_COMPUTER,
        SurfaceMaterial::Glass => b'Y',
        SurfaceMaterial::Snow => CHAR_TEX_SNOW,
        SurfaceMaterial::Flesh => CHAR_TEX_FLESH,
        SurfaceMaterial::Concrete => CHAR_TEX_CONCRETE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_proto48::tempent::TempEffect;

    use std::cell::Cell;
    use std::collections::VecDeque;

    use cs_clientcore::{ConnState, ConnectionConfig};
    use cs_proto48::crypto::md5_hex;
    use cs_transport::{PeerAddr, TransportError};

    fn gap121_demo_bytes() -> Vec<u8> {
        use cs_proto48::bitbuf::MsgWriter;
        use cs_proto48::demo::DemoNetMsgInfo;
        use cs_proto48::messages::{ServerInfoMsg, write_svc_print, write_svc_serverinfo};
        let mut rec = cs_clientcore::DemoRecorder::new("de_dust2", "cstrike", 1, 48);
        let mut sw = MsgWriter::new();
        write_svc_serverinfo(
            &mut sw,
            &ServerInfoMsg {
                protocol: 48,
                spawn_count: 1,
                map_crc: 1,
                client_dll_md5: [0; 16],
                max_clients: 16,
                player_slot: 0,
                is_deathmatch: true,
                game_dir: "cstrike".into(),
                hostname: "t".into(),
                map_path: "maps/de_dust2.bsp".into(),
                map_cycle: String::new(),
                vac_secure: false,
            },
        );
        rec.record_svc_packet(1.0, true, sw.as_slice(), DemoNetMsgInfo::default(), [1; 7]);
        rec.mark_signon_complete(1.05);
        let mut pw = MsgWriter::new();
        write_svc_print(
            &mut pw, "x
",
        );
        rec.record_svc_packet(2.0, false, pw.as_slice(), DemoNetMsgInfo::default(), [2; 7]);
        rec.finish().unwrap()
    }

    #[test]
    fn gap_156_third_person_draws_the_local_player_model() {
        assert!(own_entity_hidden(false, true, false));
        assert!(!own_entity_hidden(true, true, false));
        assert!(!own_entity_hidden(false, false, false));
        assert!(own_entity_hidden(true, false, true));
    }

    #[test]
    fn gap_121_forcehltv_view_is_a_spectator_with_no_local_player() {
        let inputs = ViewInputs {
            now: 1.0,
            frametime: 0.01,
            default_fov: 90.0,
            ..ViewInputs::default()
        };
        let bytes = gap121_demo_bytes();
        // Without forcehltv the recorded player's own view is built (not a spectator).
        let mut player = cs_clientcore::DemoPlayer::from_bytes(&bytes).unwrap();
        let mut vb = ViewBuilder::new();
        let (plain, _) = vb.build_demo(&mut player, Vec::new(), Vec3::ZERO, &inputs);
        assert_eq!(plain.observer_mode, 0);
        // With it the view is a spectator camera: chase free, not alive, no viewmodel.
        let mut player = cs_clientcore::DemoPlayer::from_bytes(&bytes).unwrap();
        player.set_force_hltv(true);
        let mut vb = ViewBuilder::new();
        let (hltv, _) = vb.build_demo(&mut player, Vec::new(), Vec3::ZERO, &inputs);
        assert_eq!(hltv.observer_mode, 2);
        assert!(hltv.viewmodel.is_none(), "a spectator has no viewmodel");
        // `specmode 4` switches to in-eye through the demo's own command handler.
        assert!(player.hltv_command("specmode 4"));
        let (eye, _) = vb.build_demo(&mut player, Vec::new(), Vec3::ZERO, &inputs);
        assert_eq!(eye.observer_mode, 4);
    }

    /// A server that is a capture: each datagram arrives when the clock reaches its time.
    struct Replay {
        records: VecDeque<(f64, Vec<u8>)>,
        clock: Rc<Cell<f64>>,
    }

    impl PacketTransport for Replay {
        fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
            let due = self
                .records
                .front()
                .is_some_and(|(t, _)| *t <= self.clock.get());
            due.then(|| self.records.pop_front())
                .flatten()
                .map(|(_, data)| (PeerAddr::Loopback(0), data))
        }

        fn send(&mut self, _: PeerAddr, _: &[u8]) -> Result<(), TransportError> {
            Ok(())
        }
    }

    fn inputs(now: f64) -> ViewInputs {
        ViewInputs {
            now,
            frametime: 0.01,
            right_hand: true,
            draw_viewmodel: true,
            default_fov: 90.0,
            ..ViewInputs::default()
        }
    }

    /// The scene of a golden capture of the stock server builds without a window or a GPU: the
    /// players and props resolve by `modelindex`, the frames are finite, and the camera is
    /// where the server put the player.
    #[test]
    fn a_golden_replay_builds_scenes_without_a_gpu() {
        let Some(dir) = std::env::var_os("CS16_GOLDEN_DIR") else {
            return;
        };
        let mut replayed = 0;
        for file in ["hlds_join.cs48cap", "hlds_office_join.cs48cap"] {
            let Ok(bytes) = std::fs::read(std::path::Path::new(&dir).join(file)) else {
                continue;
            };
            replayed += 1;
            let records: VecDeque<(f64, Vec<u8>)> = cs_probe::read_capture(&bytes)
                .expect("capture")
                .into_iter()
                .filter(|r| r.dir == cs_probe::Direction::Received)
                .map(|r| (r.time, r.data))
                .collect();
            let last = records.back().map_or(0.0, |r| r.0);
            let clock = Rc::new(Cell::new(0.0));
            let transport = Replay {
                records,
                clock: Rc::clone(&clock),
            };
            let cfg = ConnectionConfig::new("replay", 76_561_197_960_265_730, &md5_hex(b"replay"));
            let mut conn = Connection::new(transport, PeerAddr::Loopback(0), cfg);
            conn.connect();

            let mut builder = ViewBuilder::new();
            let mut best = ViewStats::default();
            let mut frames = 0usize;
            let mut now = 0.0;
            while now < last + 0.5 {
                now += 0.01;
                clock.set(now);
                conn.pump(now);
                if conn.state() != &ConnState::InGame {
                    continue;
                }
                let (view, _) = builder.build(&mut conn, Vec3::ZERO, &inputs(now));
                frames += 1;
                assert!(view.eye.is_finite(), "{file}: eye {:?}", view.eye);
                for e in &view.scene.entities {
                    assert!(
                        e.origin.is_finite() && e.angles.is_finite(),
                        "{file}: {e:?}"
                    );
                    assert!(builder.models.get(e.model).is_some(), "{file}: {e:?}");
                }
                if view.stats.entities > best.entities {
                    best = view.stats;
                }
            }
            eprintln!(
                "{file}: {frames} frames, busiest {best:?}, state {:?}",
                conn.state()
            );
            assert!(
                frames > 0,
                "{file}: never got in the game: {:?}",
                conn.state()
            );
            assert!(best.entities > 0, "{file}: nothing was ever in the scene");
            // The local player is not drawn in first person, so a capture of one player has no
            // studio entity; its brush models (doors, plats) resolve by `modelindex`.
            assert!(
                best.brush > 0,
                "{file}: no brush model resolved by modelindex"
            );
            assert!(!builder.models.is_empty());
        }
        assert!(replayed > 0 || std::env::var_os("CS16_GOLDEN_DIR").is_none());
    }

    #[test]
    fn client_models_get_slots_past_the_server_table() {
        let mut b = ViewBuilder::new();
        let mut precache = cs_clientcore::PrecacheTables::default();
        precache.add(&[cs_proto48::messages::ResourceEntry {
            res_type: cs_clientcore::res_type::MODEL,
            filename: "sprites/smokepuff.spr".to_string(),
            index: 5,
            download_size: 0,
            flags: 0,
            md5: None,
            reserved: None,
        }]);
        assert!(b.ensure_registry(&precache));
        let h = b
            .handle_of(&ModelRef::Precached(5))
            .expect("a precached model");
        assert_eq!(h, ModelHandle(5));
        assert_eq!(b.handle_of(&ModelRef::None), None);
        // A client model needs the registry rebuilt once, then resolves.
        assert_eq!(b.handle_of(&ModelRef::Client("models/shell.mdl")), None);
        assert!(b.ensure_registry(&precache));
        let h = b
            .handle_of(&ModelRef::Client("models/shell.mdl"))
            .expect("a client model");
        assert_eq!(h, ModelHandle(CLIENT_MODEL_BASE));
        assert_eq!(
            b.models.get(h).map(|e| e.name.as_str()),
            Some("models/shell.mdl")
        );
        // Unchanged: no rebuild.
        assert!(!b.ensure_registry(&precache));
    }

    #[test]
    fn intro_camera_client_data_is_not_alive() {
        let cd = cs_proto48::delta::GoldSrcClientData {
            deadflag: 0,
            health: 100.0,
            flags: (1 << 3) | FL_SPECTATOR,
            weapons: 0,
            iuser1: 0,
            ..Default::default()
        };
        assert!(!is_client_alive(&cd));
    }

    #[test]
    fn spawned_player_client_data_is_alive() {
        let cd = cs_proto48::delta::GoldSrcClientData {
            deadflag: 0,
            health: 100.0,
            flags: 1 << 3,
            weapons: WEAPON_SUIT_BIT,
            iuser1: 0,
            ..Default::default()
        };
        assert!(is_client_alive(&cd));
    }

    #[test]
    fn observer_client_data_is_not_alive() {
        let cd = cs_proto48::delta::GoldSrcClientData {
            deadflag: 0,
            health: 100.0,
            flags: 1 << 3,
            weapons: WEAPON_SUIT_BIT,
            iuser1: 4,
            ..Default::default()
        };
        assert!(!is_client_alive(&cd));
    }

    #[test]
    fn single_bullet_impact_uses_exact_spread_without_timestamp_jitter() {
        use cs_assets::bsp::{BspMap, BspModel, Leaf, LightmapAtlas, Node, Plane};
        use cs_clientcore::events::{BulletFire, BulletType, WeaponFireFx};
        use cs_clientcore::{EventFx, FiredEvent};
        use cs_pm::collision::{CONTENTS_EMPTY, CONTENTS_SOLID};

        let bsp = BspMap {
            name: "wall".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![Plane {
                normal: Vec3::X,
                dist: 128.0,
                plane_type: 0,
            }],
            vertices_raw: Vec::new(),
            visibility: Vec::new(),
            nodes: vec![Node {
                plane: 0,
                children: [-1, -2],
                mins: [-512, -512, -512],
                maxs: [512, 512, 512],
                first_face: 0,
                num_faces: 0,
            }],
            texinfos: Vec::new(),
            faces: Vec::new(),
            lighting: Vec::new(),
            clipnodes: Vec::new(),
            leafs: vec![
                Leaf {
                    contents: CONTENTS_SOLID,
                    vis_offset: -1,
                    mins: [-512, -512, -512],
                    maxs: [512, 512, 512],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
                Leaf {
                    contents: CONTENTS_EMPTY,
                    vis_offset: -1,
                    mins: [-512, -512, -512],
                    maxs: [512, 512, 512],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
            ],
            mark_surfaces: Vec::new(),
            edges: Vec::new(),
            surf_edges: Vec::new(),
            models: vec![BspModel {
                mins: Vec3::splat(-512.0),
                maxs: Vec3::splat(512.0),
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
        };

        let mut builder = ViewBuilder::new();
        builder.set_world_context(Some(Arc::new(WorldCollision::from_bsp(&bsp))), None);
        let fired = [FiredEvent {
            index: 1,
            name: Some("events/ak47.sc".into()),
            flags: 0,
            args: cs_proto48::event::EventArgs::default(),
            velocity: Vec3::ZERO,
            fx: EventFx::Weapon(WeaponFireFx {
                weapon: "ak47",
                entity: 1,
                local: true,
                view_anim: None,
                muzzle_flash: false,
                shell: None,
                sound: None,
                bullets: Some(BulletFire {
                    entity: 1,
                    origin: Vec3::ZERO,
                    forward: Vec3::X,
                    right: Vec3::Y,
                    up: Vec3::Z,
                    shots: 1,
                    spread: [0.05, -0.025],
                    distance: 512.0,
                    bullet: BulletType::Mm762,
                    penetration: 2,
                    random_seed: 1,
                }),
            }),
        }];

        let _ = builder.collect_bullet_impacts(&fired, &[], 1.234, false);
        assert_eq!(builder.pending_decals.len(), 1);
        let p1 = builder.pending_decals[0].origin;
        assert!((p1.x - 128.0).abs() < 0.1, "x={}", p1.x);
        assert!((p1.y - 6.4).abs() < 0.2, "y={}", p1.y);
        assert!((p1.z + 3.2).abs() < 0.2, "z={}", p1.z);

        builder.pending_decals.clear();
        let _ = builder.collect_bullet_impacts(&fired, &[], 99.876, false);
        let p2 = builder.pending_decals[0].origin;
        assert!(
            (p1 - p2).length() < 1e-5,
            "single shot impact must be deterministic"
        );
    }

    /// A BSP with one wall slab spanning `x in [near, far]` (solid) in an otherwise empty world.
    fn slab_bsp(near: f32, far: f32) -> cs_assets::bsp::BspMap {
        slabs_bsp(&[(near, far)])
    }

    /// Like [`slab_bsp`] with several slabs, `[(near, far)]` in increasing `x`.
    fn slabs_bsp(slabs: &[(f32, f32)]) -> cs_assets::bsp::BspMap {
        use cs_assets::bsp::{BspMap, BspModel, Leaf, LightmapAtlas, Node, Plane};
        use cs_pm::collision::{CONTENTS_EMPTY, CONTENTS_SOLID};
        let big = 16384i16;
        let leaf = |contents| Leaf {
            contents,
            vis_offset: -1,
            mins: [-big; 3],
            maxs: [big; 3],
            first_mark_surface: 0,
            num_mark_surfaces: 0,
            ambient_levels: [0; 4],
        };
        BspMap {
            name: "slab".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: slabs
                .iter()
                .flat_map(|&(near, far)| [near, far])
                .map(|dist| Plane {
                    normal: Vec3::X,
                    dist,
                    plane_type: 0,
                })
                .collect(),
            vertices_raw: Vec::new(),
            visibility: Vec::new(),
            // Node `2k` is the near face of slab `k` (behind it: empty), node `2k + 1` its far
            // face (behind it: solid, in front: the next slab or empty).
            nodes: (0..slabs.len() * 2)
                .map(|i| {
                    let children = if i % 2 == 0 {
                        [i as i16 + 1, -2]
                    } else if i + 1 < slabs.len() * 2 {
                        [i as i16 + 1, -1]
                    } else {
                        [-2, -1]
                    };
                    Node {
                        plane: i as u32,
                        children,
                        mins: [-big; 3],
                        maxs: [big; 3],
                        first_face: 0,
                        num_faces: 0,
                    }
                })
                .collect(),
            texinfos: Vec::new(),
            faces: Vec::new(),
            lighting: Vec::new(),
            clipnodes: Vec::new(),
            leafs: vec![leaf(CONTENTS_SOLID), leaf(CONTENTS_EMPTY)],
            mark_surfaces: Vec::new(),
            edges: Vec::new(),
            surf_edges: Vec::new(),
            models: vec![BspModel {
                mins: Vec3::splat(-16384.0),
                maxs: Vec3::splat(16384.0),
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
        }
    }

    fn bullet_event(
        bullet: BulletType,
        shots: u32,
        spread: [f32; 2],
        distance: f32,
        penetration: i32,
        random_seed: u32,
    ) -> cs_clientcore::FiredEvent {
        use cs_clientcore::events::{BulletFire, WeaponFireFx};
        use cs_clientcore::{EventFx, FiredEvent};
        FiredEvent {
            index: 1,
            name: Some("events/ak47.sc".into()),
            flags: 0,
            args: cs_proto48::event::EventArgs::default(),
            velocity: Vec3::ZERO,
            fx: EventFx::Weapon(WeaponFireFx {
                weapon: "ak47",
                entity: 1,
                local: true,
                view_anim: None,
                muzzle_flash: false,
                shell: None,
                sound: None,
                bullets: Some(BulletFire {
                    entity: 1,
                    origin: Vec3::ZERO,
                    forward: Vec3::X,
                    right: Vec3::Y,
                    up: Vec3::Z,
                    shots,
                    spread,
                    distance,
                    bullet,
                    penetration,
                    random_seed,
                }),
            }),
        }
    }

    #[test]
    fn gap_139_flashlight_is_a_point_dlight_at_the_trace_end_like_retail() {
        use crate::render::lighting::{
            DLightPool, brightlight_dlight, entity_dimlight_dlight, local_flashlight_dlight,
        };
        // Wall 300 units ahead: dlight at the wall, key 1, radius 80, grey (500/300 -> 1)^2 = 255.
        let coll = WorldCollision::from_bsp(&slab_bsp(300.0, 400.0));
        let eye = Vec3::new(0.0, 0.0, 64.0);
        let near = local_flashlight_dlight(eye, Vec3::X, Some(&coll), 10.0);
        assert_eq!((near.key, near.radius), (1, 80.0));
        assert!((near.origin.x - 300.0).abs() < 2.0, "{:?}", near.origin);
        assert_eq!(near.color, [255; 3]);
        assert!((near.die - 10.2).abs() < 1e-9);
        // Open air: end of the 2000-unit trace, grey = (500/2000)^2 * 255 = 15.
        let far = local_flashlight_dlight(eye, Vec3::X, None, 10.0);
        assert!((far.origin.x - 2000.0).abs() < 1e-3);
        assert_eq!(far.color, [15; 3]);
        // Brightlight and other entities' dimlight.
        let b = brightlight_dlight(7, Vec3::new(1.0, 2.0, 3.0), 1.0);
        assert_eq!((b.radius, b.color, b.origin.z), (500.0, [250; 3], 19.0));
        let d = entity_dimlight_dlight(9, Vec3::ZERO, 31, 1.0);
        assert_eq!((d.key, d.radius, d.color), (9, 231.0, [100; 3]));
        assert!((d.die - 1.001).abs() < 1e-9);
        // The same key updates in place; the uniform carries them as point lights only.
        let mut pool = DLightPool::default();
        pool.add_light(near);
        pool.add_light(local_flashlight_dlight(eye, Vec3::X, Some(&coll), 10.1));
        pool.add_light(d);
        assert_eq!(pool.dlights.len(), 2);
        let u = pool.pack_uniform(Vec3::ZERO);
        assert_eq!((u.counts[0], u.counts[1]), (2, 0));
    }

    fn slab_builder(near: f32, far: f32) -> ViewBuilder {
        let mut builder = ViewBuilder::new();
        builder.set_world_context(
            Some(Arc::new(WorldCollision::from_bsp(&slab_bsp(near, far)))),
            None,
        );
        builder
    }

    #[test]
    fn gap_117_wallbang_through_a_thin_wall_marks_the_exit_surface_too() {
        // 8 units of concrete: the AK-47's 78 power * 0.25 carries the bullet 19 units, so it
        // leaves the wall and the exit face gets its own decal, sparks and smoke.
        let mut builder = slab_builder(128.0, 136.0);
        let fired = [bullet_event(BulletType::Mm762, 1, [0.0, 0.0], 4096.0, 2, 7)];
        let sounds = builder.collect_bullet_impacts(&fired, &[], 1.0, false);
        let xs: Vec<f32> = builder.pending_decals.iter().map(|d| d.origin.x).collect();
        assert_eq!(xs.len(), 2, "entry and exit decals: {xs:?}");
        // Traces stop 1/32 unit short of the surface.
        assert!((xs[0] - 128.0).abs() < 0.1, "entry {xs:?}");
        assert!((xs[1] - 136.0).abs() <= 1.1, "exit {xs:?}");
        for d in &builder.pending_decals {
            assert!(d.decal_name.starts_with("{shot"), "{}", d.decal_name);
            assert!(!d.permanent);
        }
        assert_eq!(builder.wall_puffs.len(), 2, "one smoke puff per impact");
        let entry_puff = builder.wall_puffs[0];
        assert!(WALL_PUFF_SPRITES.contains(&entry_puff.sprite));
        assert!(
            (entry_puff.origin.x - 123.0).abs() < 0.1,
            "puff starts 5 units off the surface: {}",
            entry_puff.origin.x
        );
        assert!(
            entry_puff.vel.x < -24.0 && entry_puff.vel.x > -31.0,
            "{:?}",
            entry_puff.vel
        );
        assert_eq!(entry_puff.rgb, [65, 65, 65], "concrete smoke colour");
        // One texture sound at the entry (`EV_HLDM_CheckTexture`); the exit has none.
        let tex = sounds
            .iter()
            .filter(|s| format!("{s:?}").contains("player/pl_step"))
            .count();
        assert_eq!(tex, 1, "{sounds:?}");
    }

    #[test]
    fn gap_117_thick_wall_and_zero_penetration_stop_at_the_first_surface() {
        let mut builder = slab_builder(128.0, 228.0);
        let fired = [bullet_event(BulletType::Mm762, 1, [0.0, 0.0], 4096.0, 2, 7)];
        let _ = builder.collect_bullet_impacts(&fired, &[], 1.0, false);
        assert_eq!(builder.pending_decals.len(), 1, "19 units cannot cross 100");
        assert_eq!(builder.wall_puffs.len(), 1);

        let mut builder = slab_builder(128.0, 136.0);
        let fired = [bullet_event(BulletType::Mm762, 1, [0.0, 0.0], 4096.0, 0, 7)];
        let sounds = builder.collect_bullet_impacts(&fired, &[], 1.0, false);
        assert!(builder.pending_decals.is_empty() && sounds.is_empty());
    }

    #[test]
    fn gap_117_bullet_stuck_in_a_thick_wall_carries_on_to_the_next_wall() {
        // `client.dll` only stops a pass whose trace has fraction 0 (all solid). After 19 units
        // the bullet sits inside the 100-unit slab; the next trace leaves it and meets the
        // second wall, which gets its decal (penetration 2 allows the second pass).
        let mut builder = ViewBuilder::new();
        let bsp = slabs_bsp(&[(128.0, 228.0), (600.0, 608.0)]);
        builder.set_world_context(Some(Arc::new(WorldCollision::from_bsp(&bsp))), None);
        let fired = [bullet_event(BulletType::Mm762, 1, [0.0, 0.0], 4096.0, 2, 7)];
        let _ = builder.collect_bullet_impacts(&fired, &[], 1.0, false);
        let xs: Vec<f32> = builder.pending_decals.iter().map(|d| d.origin.x).collect();
        assert_eq!(xs.len(), 2, "{xs:?}");
        assert!((xs[0] - 128.0).abs() < 0.1, "{xs:?}");
        assert!(
            (xs[1] - 600.0).abs() < 0.1,
            "second wall front face: {xs:?}"
        );
    }

    #[test]
    fn gap_117_shot_beyond_the_ammunition_distance_does_not_penetrate() {
        // 9mm goes through walls only within 800 units of the gun.
        let mut near = slab_builder(500.0, 508.0);
        let fired = [bullet_event(BulletType::Nine, 1, [0.0, 0.0], 4096.0, 2, 3)];
        let _ = near.collect_bullet_impacts(&fired, &[], 1.0, false);
        assert_eq!(near.pending_decals.len(), 2, "wall at 500: entry + exit");
        let mut far = slab_builder(1200.0, 1208.0);
        let _ = far.collect_bullet_impacts(&fired, &[], 1.0, false);
        assert_eq!(
            far.pending_decals.len(),
            1,
            "wall at 1200 is past 800: entry only"
        );
    }

    #[test]
    fn gap_117_shotgun_pellets_follow_the_event_seed_and_not_the_clock() {
        let hits = |seed: u32, now: f64| {
            let mut b = slab_builder(256.0, 4096.0);
            let fired = [bullet_event(
                BulletType::Buckshot,
                8,
                [0.2, 0.2],
                2048.0,
                1,
                seed,
            )];
            let _ = b.collect_bullet_impacts(&fired, &[], now, false);
            b.pending_decals
                .iter()
                .map(|d| (d.origin.y, d.origin.z))
                .collect::<Vec<_>>()
        };
        let a = hits(42, 1.0);
        assert_eq!(a.len(), 8);
        // `EV_HLDM_FireBullets` never looks up a texture for buckshot: no texture sound.
        let mut b = slab_builder(256.0, 4096.0);
        let fired = [bullet_event(
            BulletType::Buckshot,
            8,
            [0.2, 0.2],
            2048.0,
            1,
            42,
        )];
        let sounds = b.collect_bullet_impacts(&fired, &[], 1.0, false);
        assert!(
            !sounds
                .iter()
                .any(|s| format!("{s:?}").contains("player/pl_step")),
            "{sounds:?}"
        );
        assert_eq!(
            a,
            hits(42, 123.456),
            "the wall clock must not move the pellets"
        );
        assert_ne!(a, hits(43, 1.0), "another event seed gives another pattern");
        // The sum of two draws per axis is within +-1 and the pair inside the unit disc.
        let bound = 256.0 * 0.2 * 1.0001;
        assert!(a.iter().all(|&(y, z)| y.abs() <= bound && z.abs() <= bound));
        assert!(a.iter().any(|&(y, z)| y != 0.0 || z != 0.0));
    }

    #[test]
    fn gap_117_wall_puffs_reach_the_scene_as_additive_sprites() {
        let mut builder = slab_builder(128.0, 228.0);
        for sprite in WALL_PUFF_SPRITES {
            let _ = register_client_model_slot(&mut builder.client_models, sprite);
        }
        builder.ensure_registry(&PrecacheTables::default());
        let fired = [bullet_event(BulletType::Mm762, 1, [0.0, 0.0], 4096.0, 1, 5)];
        let _ = builder.collect_bullet_impacts(&fired, &[], 10.0, false);
        let mut out = FrameView::default();
        builder.emit_wall_puffs(&mut out, 10.1, 10.1);
        assert_eq!(out.scene.entities.len(), 1);
        let r = &out.scene.entities[0];
        assert_eq!(r.rendermode, EntRenderMode::TransAdd);
        assert_eq!(r.renderamt, 150);
        assert_eq!(r.rendercolor, [65, 65, 65]);
        assert!((r.frame - 3.5).abs() < 1e-3, "0.1 s at 35 fps: {}", r.frame);
        assert!(r.scale >= 0.4 && r.scale <= 0.6, "{}", r.scale);
        assert_eq!(out.stats.sprites, 1);
        // Gone once the 30 frames have played.
        let mut out = FrameView::default();
        builder.emit_wall_puffs(&mut out, 11.0, 11.0);
        assert!(out.scene.entities.is_empty());
    }

    #[test]
    fn gap_117_wall_puff_hit_callback_reverses_the_tangent_and_scales_by_one_and_a_half() {
        // Sliding along +x+z into a floor (n = +z): the tangent (+x, 30 of speed 50) comes back as -x at 1.5x.
        let v = wall_puff_hit_velocity(Vec3::new(30.0, 0.0, -40.0), Vec3::Z);
        assert!((v - Vec3::new(-45.0, 0.0, 0.0)).length() < 1e-3, "{v:?}");
        // Straight into the wall: no tangent, no motion left.
        let v = wall_puff_hit_velocity(Vec3::new(0.0, 0.0, -40.0), Vec3::Z);
        assert!(v.length() < 1e-3, "{v:?}");
        // Speed is capped at 2000 before the 1.5.
        let v = wall_puff_hit_velocity(Vec3::new(9000.0, 0.0, -1.0), Vec3::Z);
        assert!((v.length() - 3000.0).abs() < 1.0, "{v:?}");
        assert_eq!(wall_puff_hit_velocity(Vec3::ZERO, Vec3::Z), Vec3::ZERO);
    }

    #[test]
    fn gap_117_puff_running_into_the_world_is_thrown_back_by_the_callback() {
        let mut builder = slab_builder(100.0, 4096.0);
        builder.wall_puffs.push(ActiveWallPuff {
            sprite: WALL_PUFF_SPRITES[0],
            origin: Vec3::new(99.0, 0.0, 0.0),
            vel: Vec3::new(120.0, 60.0, 0.0),
            born: 5.0,
            die: 6.0,
            scale: 0.4,
            rgb: [40; 3],
        });
        builder.puff_clock = 5.0;
        builder.step_wall_puffs(5.0 + WALL_PUFF_STEP * 1.01);
        let p = builder.wall_puffs[0];
        assert!(
            p.origin.x < 100.0 + 1e-3,
            "stopped at the wall: {:?}",
            p.origin
        );
        // Tangent (+y) reversed and scaled: (d x n) x n with n = -x.
        assert!(p.vel.y < -80.0 && p.vel.x.abs() < 1e-2, "{:?}", p.vel);
    }

    #[test]
    fn gap_117_breakable_brush_takes_a_break_decal_before_bproof() {
        let mut builder = slab_builder(128.0, 4096.0);
        let mut rng = FxRandom::new(3);
        let mut sounds = Vec::new();
        let hit = |plain, classnumber| BulletTrace {
            fraction: 0.5,
            pos: Vec3::new(128.0, 0.0, 0.0),
            normal: Vec3::NEG_X,
            start_solid: false,
            all_solid: false,
            entity: 4,
            model: 1,
            plain,
            classnumber,
            brush: None,
        };
        let style = ImpactStyle {
            rgb: [40; 3],
            scale: 0.4,
        };
        for h in [hit(false, 1), hit(true, 0), hit(false, 0)] {
            builder.decal_gunshot(&h, 0, style, false, 1.0, false, &mut rng, &mut sounds);
        }
        let names: Vec<_> = builder
            .pending_decals
            .iter()
            .map(|d| d.decal_name.clone())
            .collect();
        assert!(
            ["{break1", "{break2", "{break3"].contains(&names[0].as_str()),
            "{names:?}"
        );
        assert!(names[1].starts_with("{shot"), "{names:?}");
        assert_eq!(names[2], "{bproof1");
    }

    #[test]
    fn gap_117_wall_puffs_drift_play_35fps_and_die_after_thirty_frames() {
        let mut builder = slab_builder(128.0, 228.0);
        let fired = [bullet_event(BulletType::Mm762, 1, [0.0, 0.0], 4096.0, 1, 5)];
        let _ = builder.collect_bullet_impacts(&fired, &[], 10.0, false);
        let p0 = builder.wall_puffs[0];
        assert!((p0.die - p0.born - 30.0 / 35.0).abs() < 1e-9);
        builder.step_wall_puffs(10.0);
        builder.step_wall_puffs(10.4);
        let p1 = builder.wall_puffs[0];
        assert!(
            p1.origin.x < p0.origin.x - 8.0,
            "drifts off the wall: {:?}",
            p1.origin
        );
        builder.step_wall_puffs(10.9);
        assert!(builder.wall_puffs.is_empty(), "30 frames at 35 fps is over");
    }

    #[test]
    fn build_parts_nudges_vieworg_by_one_32nd_and_freezes_airborne_bob() {
        let mut builder = ViewBuilder::new();
        let precache = cs_clientcore::PrecacheTables::default();
        let mut fx = ClientEffects::default();
        let userinfos = BTreeMap::new();
        let mut pred = Prediction {
            predicted: true,
            simorg: Vec3::new(10.0, 20.0, 30.0),
            viewheight: Vec3::new(0.0, 0.0, 17.0),
            simvel: Vec3::new(250.0, 0.0, 0.0),
            onground: 0,
            ..Default::default()
        };

        let cd = cs_proto48::delta::GoldSrcClientData {
            origin: Vec3::new(10.0, 20.0, 30.0),
            view_ofs: Vec3::new(0.0, 0.0, 17.0),
            ..Default::default()
        };
        let emitted = cs_clientcore::interp::EmitResult::default();
        let (v_ground, _) = builder.build_parts(
            &precache,
            &mut fx,
            &userinfos,
            Some(cd.clone()),
            Some(0),
            Some(&pred),
            emitted,
            Vec::new(),
            Vec3::ZERO,
            &inputs(0.2),
        );
        assert_eq!(v_ground.eye, Vec3::new(10.03125, 20.03125, 47.03125));
        assert!(v_ground.bob > 0.0);

        pred.onground = -1;
        let emitted_air = cs_clientcore::interp::EmitResult::default();
        let (v_air, _) = builder.build_parts(
            &precache,
            &mut fx,
            &userinfos,
            Some(cd),
            Some(0),
            Some(&pred),
            emitted_air,
            Vec::new(),
            Vec3::ZERO,
            &inputs(0.4),
        );
        assert_eq!(v_air.bob, v_ground.bob);
    }

    #[test]
    fn occluded_glow_entity_and_te_glowsprite_are_suppressed_while_unoccluded_remains() {
        use cs_assets::bsp::{BspMap, BspModel, Leaf, LightmapAtlas, Node, Plane};
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::interp::{EmitResult, VisibleEntity};
        use cs_clientcore::sound::SoundQueue;
        use cs_clientcore::tempents::FxRandom;
        use cs_pm::collision::{CONTENTS_EMPTY, CONTENTS_SOLID};
        use cs_proto48::delta::GoldSrcEntityState;

        let bsp = BspMap {
            name: "glow_view".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![
                Plane {
                    normal: Vec3::X,
                    dist: 128.0,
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

        let mut builder = ViewBuilder::new();
        let coll = Arc::new(WorldCollision::from_bsp(&bsp));
        builder.set_world_context(Some(coll.clone()), None);
        let mut precache = PrecacheTables::default();
        for (idx, name) in [
            (1u16, "maps/glow_view.bsp"),
            (2, "*1"),
            (3, "sprites/glow01.spr"),
            (4, "sprites/ledglow.spr"),
        ] {
            precache.models.insert(
                idx,
                PrecacheEntry {
                    name: name.to_string(),
                    download_size: 0,
                    flags: 0,
                },
            );
        }
        let fx_world = MapFxWorld::new(Some(coll), None, Rc::new(RefCell::new(BTreeMap::new())));
        let mut rng = FxRandom::new(1);
        let mut sounds = SoundQueue::default();
        let mut fx = ClientEffects::default();
        // TE_GLOWSPRITE #1 unoccluded in open air (x=50), #2 occluded behind world wall (x=200),
        // #3 occluded behind SOLID_BSP func_wall at y=60 (x=80 is in front of world wall x=128).
        for pos in [
            Vec3::new(50.0, 0.0, 0.0),
            Vec3::new(200.0, 0.0, 0.0),
            Vec3::new(80.0, 60.0, 0.0),
        ] {
            fx.tempents.spawn_effect(
                &TempEffect::GlowSprite {
                    position: pos,
                    model: 4,
                    life: 10,
                    scale: 10,
                    brightness: 255,
                },
                1.0,
                &precache,
                &fx_world,
                &mut rng,
                &mut sounds,
            );
        }

        let make_vis = |number, model, modelindex, origin, rendermode, solid| VisibleEntity {
            number,
            kind: EntityKind::Normal,
            model,
            modelindex,
            origin,
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 0,
            rendermode,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState {
                solid,
                ..Default::default()
            },
        };
        let emitted = EmitResult {
            entities: vec![
                // Opaque SOLID_BSP crate (*1) placed at (60, 60, 0) blocking (80, 60, 0) from (0, 0, 0).
                make_vis(
                    10,
                    CoreModelKind::Brush,
                    2,
                    Vec3::new(60.0, 60.0, 0.0),
                    0,
                    4,
                ),
                // Unoccluded env_glow at (40, -40, 0).
                make_vis(
                    11,
                    CoreModelKind::Sprite,
                    3,
                    Vec3::new(40.0, -40.0, 0.0),
                    3,
                    0,
                ),
                // Occluded env_glow behind world BSP at (180, -40, 0).
                make_vis(
                    12,
                    CoreModelKind::Sprite,
                    3,
                    Vec3::new(180.0, -40.0, 0.0),
                    3,
                    0,
                ),
            ],
            ..Default::default()
        };

        let (frame_view, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            None,
            None,
            None,
            emitted,
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.05),
        );
        let draw_lists = crate::render::scene::build_draw_lists(&frame_view.scene, &builder.models);
        assert_eq!(
            draw_lists.sprites.len(),
            2,
            "expected only the unoccluded env_glow and unoccluded TE_GLOWSPRITE, got {:?}",
            draw_lists
                .sprites
                .iter()
                .map(|s| s.origin)
                .collect::<Vec<_>>()
        );
        let origins: Vec<Vec3> = draw_lists.sprites.iter().map(|s| s.origin).collect();
        assert!(origins.contains(&Vec3::new(40.0, -40.0, 0.0)));
        assert!(origins.contains(&Vec3::new(50.0, 0.0, 0.0)));
    }

    /// GAP-145 (retail client.dll `StudioDrawModel`/`StudioSetupBones`): the viewmodel mirror is
    /// `cl_righthand`, inverted for the knife, and absent while holding a shield; the idle/bob
    /// angles do not depend on the hand (`calc_viewmodel_angles` takes no handedness).
    #[test]
    fn gap_145_viewmodel_mirror_follows_righthand_knife_inversion_and_shield() {
        use cs_clientcore::interp::EmitResult;
        use cs_clientcore::weapons_predict::weapon_id;
        use cs_clientcore::{PrecacheEntry, Prediction, WeaponState};
        use cs_proto48::delta::GoldSrcClientData;

        let truth = [
            // (righthand, knife, shield) -> mirrored
            ((true, false, false), true),
            ((false, false, false), false),
            ((true, true, false), false),
            ((false, true, false), true),
            ((true, false, true), false),
            ((true, true, true), false),
        ];
        for ((rh, knife, shield), want) in truth {
            assert_eq!(
                viewmodel_is_mirrored(rh, knife, shield),
                want,
                "{rh} {knife} {shield}"
            );
        }

        let mut precache = PrecacheTables::default();
        for (idx, name) in [(10u16, "models/v_ak47.mdl"), (11u16, "models/v_knife.mdl")] {
            precache.models.insert(
                idx,
                PrecacheEntry {
                    name: name.to_string(),
                    download_size: 0,
                    flags: 0,
                },
            );
        }
        let frame = |right_hand: bool, vm: i32, id: i32, shield: bool| {
            let mut builder = ViewBuilder::new();
            let mut fx = ClientEffects::default();
            let cd = GoldSrcClientData {
                health: 100.0,
                weapons: 1 << 31,
                fov: 90.0,
                viewmodel: vm,
                ..Default::default()
            };
            let pred = Prediction {
                predicted: true,
                viewmodel: vm,
                holding_shield: shield,
                weapon: WeaponState {
                    fov: 90.0,
                    viewmodel: vm,
                    weapon_id: id,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut ins = inputs(1.0);
            ins.right_hand = right_hand;
            let (fv, _) = builder.build_parts(
                &precache,
                &mut fx,
                &BTreeMap::new(),
                Some(cd),
                Some(0),
                Some(&pred),
                EmitResult::default(),
                Vec::new(),
                Vec3::ZERO,
                &ins,
            );
            fv.viewmodel.expect("viewmodel visible").right_hand
        };
        let ak = weapon_id::AK47;
        assert!(
            frame(true, 10, ak, false),
            "ak47 + cl_righthand 1 is mirrored"
        );
        assert!(
            !frame(false, 10, ak, false),
            "cl_righthand 0 leaves the model as authored"
        );
        assert!(
            !frame(true, 11, weapon_id::KNIFE, false),
            "knife inverts cl_righthand"
        );
        assert!(frame(false, 11, weapon_id::KNIFE, false));
        assert!(
            !frame(true, 10, ak, true),
            "a held shield is never mirrored"
        );
    }

    #[test]
    fn quick_switch_resets_view_anim_and_plays_5004_once_without_ack_double_play() {
        use cs_clientcore::events::ViewAnim;
        use cs_clientcore::interp::EmitResult;
        use cs_clientcore::{PrecacheEntry, Prediction, WeaponState};
        use cs_proto48::delta::GoldSrcClientData;

        let mut builder = ViewBuilder::new();
        if let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) {
            builder.set_world_context(None, Some(vfs));
        }
        let mut precache = PrecacheTables::default();
        for (idx, name) in [
            (10u16, "models/v_awp.mdl"),
            (11u16, "models/v_knife.mdl"),
            (12u16, "models/v_deagle.mdl"),
        ] {
            precache.models.insert(
                idx,
                PrecacheEntry {
                    name: name.to_string(),
                    download_size: 0,
                    flags: 0,
                },
            );
        }

        let mut fx = ClientEffects::default();
        let make_cd = |fov: f32, vm: i32, anim: i32| GoldSrcClientData {
            health: 100.0,
            weapons: 1 << 31,
            fov,
            viewmodel: vm,
            weaponanim: anim,
            ..Default::default()
        };
        let make_pred = |fov: f32, vm: i32, anim: i32| Prediction {
            predicted: true,
            viewmodel: vm,
            weapon: WeaponState {
                fov,
                viewmodel: vm,
                weaponanim: anim,
                ..Default::default()
            },
            ..Default::default()
        };

        // Frame 1: AWP zoomed (fov = 40) -> viewmodel is hidden while scoped, server cd still stale at 40.
        let cd_zoomed = make_cd(40.0, 10, 0);
        let pred_zoomed = make_pred(40.0, 10, 0);
        let (fv1, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd_zoomed.clone()),
            Some(0),
            Some(&pred_zoomed),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.0),
        );
        assert!(fv1.viewmodel.is_none());

        // Frame 2: Predicted quick-switch AWP -> Knife while cd is still stale (fov=40, vm=10):
        // Prediction immediately cancels FOV to 90 and switches ViewAnim to Knife deploy (seq=3, animtime=1.02).
        let pred_knife = make_pred(90.0, 11, 3);
        let (fv2, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd_zoomed),
            Some(0),
            Some(&pred_knife),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.02),
        );
        assert_eq!(fv2.fov, 90.0);
        let vm2 = fv2
            .viewmodel
            .expect("knife viewmodel visible immediately on unzoom");
        assert_eq!(vm2.path, "models/v_knife.mdl");
        assert_eq!(vm2.sequence, 3);
        assert!((vm2.animtime - 1.02).abs() < 1e-4);

        // Frame 3: Server ack arrives 30ms later with svc_weaponanim(3, 0) & updated cd:
        // Must NOT restart animtime!
        fx.hud.server_weapon_anim = Some(ViewAnim {
            sequence: 3,
            body: 0,
        });
        let cd_knife = make_cd(90.0, 11, 3);
        let (fv3, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd_knife),
            Some(0),
            Some(&pred_knife),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.05),
        );
        let vm3 = fv3.viewmodel.expect("knife viewmodel");
        assert!(
            (vm3.animtime - 1.02).abs() < 1e-4,
            "server ack must not reset deploy animtime: {}",
            vm3.animtime
        );

        // Frame 4: Quick-switch Knife -> AWP: resets ViewAnim to AWP deploy (seq=5, animtime=1.10).
        let pred_awp = make_pred(90.0, 10, 5);
        let (fv4, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(make_cd(90.0, 10, 5)),
            Some(0),
            Some(&pred_awp),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.10),
        );
        let vm4 = fv4.viewmodel.expect("awp viewmodel");
        assert_eq!(vm4.path, "models/v_awp.mdl");
        assert_eq!(vm4.sequence, 5);
        assert!((vm4.animtime - 1.10).abs() < 1e-4);

        // Frame 5-7: Switch to Deagle (seq 5 draw has MDL 5004 event "weapons/de_deploy.wav" at frame 1):
        // plays 5004 once as the deploy sequence passes frame 1, and server svc_weaponanim ack must NOT replay it.
        let pred_deagle = make_pred(90.0, 12, 5);
        let cd_deagle = make_cd(90.0, 12, 5);
        let _ = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd_deagle.clone()),
            Some(0),
            Some(&pred_deagle),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.20),
        );
        let (fv6, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd_deagle.clone()),
            Some(0),
            Some(&pred_deagle),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.25),
        );
        if builder.vfs.is_some() {
            assert_eq!(fv6.anim_sounds, vec!["weapons/de_deploy.wav".to_string()]);
        }
        fx.hud.server_weapon_anim = Some(ViewAnim {
            sequence: 5,
            body: 0,
        });
        let (fv7, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd_deagle),
            Some(0),
            Some(&pred_deagle),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.28),
        );
        let vm7 = fv7.viewmodel.expect("deagle viewmodel");
        assert!(
            (vm7.animtime - 1.20).abs() < 1e-4,
            "server ack must not reset deagle deploy animtime: {}",
            vm7.animtime
        );
        if builder.vfs.is_some() {
            assert!(
                fv7.anim_sounds.is_empty(),
                "5004 must not double-play on server ack"
            );
        }
    }

    #[test]
    fn build_into_reuses_frame_view_buffers_and_flat_entity_positions() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::interp::{EmitResult, VisibleEntity};
        use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState};

        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        precache.models.insert(
            1,
            PrecacheEntry {
                name: "maps/de_dust2.bsp".into(),
                download_size: 0,
                flags: 0,
            },
        );
        precache.models.insert(
            2,
            PrecacheEntry {
                name: "models/player.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        precache.models.insert(
            3,
            PrecacheEntry {
                name: "models/v_ak47.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        precache.models.insert(
            4,
            PrecacheEntry {
                name: "models/p_ak47.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );

        let mut userinfos = BTreeMap::new();
        userinfos.insert(1, r"\name\Bot1\model\urban\".to_string());
        userinfos.insert(2, r"\name\Bot2\model\leet\".to_string());

        let cd = GoldSrcClientData {
            health: 100.0,
            weapons: WEAPON_SUIT_BIT,
            fov: 90.0,
            viewmodel: 3,
            weaponanim: 0,
            ..Default::default()
        };
        let make_emitted = |t: f32| EmitResult {
            entities: (2u16..=17)
                .map(|num| VisibleEntity {
                    number: num,
                    kind: EntityKind::Player,
                    model: CoreModelKind::Studio,
                    modelindex: 2,
                    origin: Vec3::new(num as f32 * 10.0 + t, 20.0, 0.0),
                    angles: Vec3::ZERO,
                    frame: t,
                    sequence: 4,
                    rendermode: 0,
                    renderamt: 255,
                    renderfx: 0,
                    rendercolor: [255, 255, 255],
                    local_player: false,
                    studio_lerp: true,
                    latched: Default::default(),
                    state: GoldSrcEntityState {
                        weaponmodel: 4,
                        ..Default::default()
                    },
                })
                .collect(),
            ..Default::default()
        };

        let mut fx = ClientEffects::default();
        let mut frame_view = FrameView::default();

        // Warm-up frame allocates initial capacities.
        let _ = builder.build_parts_into(
            &mut frame_view,
            &precache,
            &mut fx,
            &userinfos,
            Some(cd.clone()),
            Some(0),
            None,
            make_emitted(0.0),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.0),
        );
        assert!(frame_view.entity_positions.len() >= DEFAULT_MAX_EDICTS);
        assert_eq!(
            frame_view.entity_position(2),
            Some(Vec3::new(20.0, 20.0, 0.0))
        );
        assert_eq!(
            frame_view.entity_position(17),
            Some(Vec3::new(170.0, 20.0, 0.0))
        );
        assert_eq!(frame_view.entity_position(999), None);
        assert_eq!(
            frame_view.player_weapons.get(&2).map(String::as_str),
            Some("ak47")
        );

        let ent_ptr = frame_view.scene.entities.as_ptr();
        let ent_cap = frame_view.scene.entities.capacity();
        let pos_ptr = frame_view.entity_positions.as_ptr();
        let vm_path_ptr = frame_view
            .viewmodel
            .as_ref()
            .expect("viewmodel present")
            .path
            .as_ptr();

        // Steady-state frames reuse exact heap buffers (zero reallocations).
        for step in 1..=10 {
            let t = step as f32;
            // Simulate app.rs take_scene / restore_scene round-trip across render_frame.
            let taken = frame_view.take_scene();
            frame_view.restore_scene(taken);
            let _ = builder.build_parts_into(
                &mut frame_view,
                &precache,
                &mut fx,
                &userinfos,
                Some(cd.clone()),
                Some(0),
                None,
                make_emitted(t),
                Vec::new(),
                Vec3::ZERO,
                &inputs(1.0 + f64::from(step) * 0.01),
            );
            assert_eq!(frame_view.scene.entities.as_ptr(), ent_ptr);
            assert_eq!(frame_view.scene.entities.capacity(), ent_cap);
            assert_eq!(frame_view.entity_positions.as_ptr(), pos_ptr);
            assert_eq!(
                frame_view.viewmodel.as_ref().unwrap().path.as_ptr(),
                vm_path_ptr
            );
            assert_eq!(
                frame_view.entity_position(2),
                Some(Vec3::new(20.0 + t, 20.0, 0.0))
            );
        }

        // Entity #17 removed on next frame: flat table clears stale slot to None.
        let _ = builder.build_parts_into(
            &mut frame_view,
            &precache,
            &mut fx,
            &userinfos,
            Some(cd),
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(2.0),
        );
        assert_eq!(frame_view.entity_position(2), None);
        assert_eq!(frame_view.entity_position(17), None);
        assert!(frame_view.player_weapons.is_empty());
    }

    #[test]
    fn blood_sprite_resolves_crimson_rendercolor_with_fallback_and_steam_palette() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::interp::EmitResult;
        use cs_clientcore::sound::SoundQueue;
        use cs_clientcore::tempents::FxRandom;
        use cs_proto48::tempent::TempEffect;

        let mut precache = PrecacheTables::default();
        for (idx, name) in [
            (10u16, "sprites/bloodspray.spr"),
            (11u16, "sprites/blood.spr"),
        ] {
            precache.models.insert(
                idx,
                PrecacheEntry {
                    name: name.to_string(),
                    download_size: 0,
                    flags: 0,
                },
            );
        }

        let run_case = |vfs: Option<Vfs>| {
            let mut builder = ViewBuilder::new();
            builder.set_world_context(None, vfs);
            let mut fx = ClientEffects::default();
            let fx_world = MapFxWorld::new(None, None, Rc::new(RefCell::new(BTreeMap::new())));
            let mut rng = FxRandom::new(7);
            let mut sounds = SoundQueue::default();
            fx.tempents.spawn_effect(
                &TempEffect::BloodSprite {
                    position: Vec3::new(16.0, 0.0, 32.0),
                    spray: 10,
                    drop: 11,
                    color: 247,
                    scale: 10,
                },
                1.0,
                &precache,
                &fx_world,
                &mut rng,
                &mut sounds,
            );
            let (fv, _) = builder.build_parts(
                &precache,
                &mut fx,
                &BTreeMap::new(),
                None,
                None,
                None,
                EmitResult::default(),
                Vec::new(),
                Vec3::ZERO,
                &inputs(1.01),
            );
            assert!(fv.stats.tempents > 0, "expected blood tempents in scene");
            for ent in &fv.scene.entities {
                assert!(
                    ent.rendercolor[0] > 100 && ent.rendercolor[1] < 30 && ent.rendercolor[2] < 30,
                    "blood sprite rendercolor must be crimson, got {:?}",
                    ent.rendercolor
                );
            }
        };

        // 1. Without VFS (uses clean-room GoldSrc fallback palette table).
        run_case(None);

        // 2. With real Steam `valve/gfx/palette.lmp` when installed.
        #[cfg(not(target_arch = "wasm32"))]
        {
            let steam = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
            if steam.join("valve/gfx/palette.lmp").is_file()
                && let Ok(vfs) = Vfs::discover(Some(steam), cs_vfs::VfsConfig::default())
            {
                run_case(Some(vfs));
            }
        }
    }

    #[test]
    fn looping_5004_event_fires_once_per_cycle_on_wraparound() {
        use cs_assets::mdl::MdlSeqEvent;

        let mut builder = ViewBuilder::new();
        builder.vm_seq_cache.insert(
            "models/v_loop_test.mdl".to_string(),
            vec![CachedSeqMeta {
                fps: 15.0,
                num_frames: 16, // span = 15 frames = 1.0s per loop
                num_blends: 1,
                looping: true,
                linearmovement: Vec3::ZERO,
                events: vec![
                    MdlSeqEvent {
                        frame: 0,
                        event: 5004,
                        ev_type: 0,
                        options: r"sound\weapons\loop_start.wav".to_string(),
                    },
                    MdlSeqEvent {
                        frame: 14,
                        event: 5004,
                        ev_type: 0,
                        options: "weapons/loop_end.wav".to_string(),
                    },
                ],
            }],
        );
        let vm = ViewmodelView {
            path: "models/v_loop_test.mdl".to_string(),
            sequence: 0,
            body: 0,
            animtime: 1.0,
            right_hand: true,
        };
        let prev = Some(ViewAnimState {
            sequence: 0,
            body: 0,
            started: 1.0,
            generation: 0,
        });
        let mut fired = Vec::new();
        // Step through 2.2 seconds in 0.1s increments (two wraparounds at t=2.0 and t=3.0).
        for step in 0..=22 {
            let t = 1.0 + step as f32 * 0.1;
            let mut sounds = Vec::new();
            builder.sample_viewmodel_events_into(
                &vm,
                prev,
                t,
                f64::from(t),
                Vec3::ZERO,
                Vec3::ZERO,
                &mut sounds,
            );
            fired.extend(sounds);
        }
        let starts = fired
            .iter()
            .filter(|s| s.as_str() == "weapons/loop_start.wav")
            .count();
        let ends = fired
            .iter()
            .filter(|s| s.as_str() == "weapons/loop_end.wav")
            .count();
        assert_eq!(
            starts, 3,
            "expected start event at t=1.0, 2.0, 3.0; got {fired:?}"
        );
        assert_eq!(
            ends, 2,
            "expected end event once per completed cycle; got {fired:?}"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn steam_viewmodel_5004_events_cover_reload_silencer_frame0_and_terminal_frame() {
        let steam = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
        if !steam.join("cstrike").is_dir() {
            return;
        }
        let Ok(vfs) = Vfs::discover(Some(steam), cs_vfs::VfsConfig::default()) else {
            return;
        };
        let mut builder = ViewBuilder::new();
        builder.set_world_context(None, Some(vfs));

        let collect_seq = |builder: &mut ViewBuilder, path: &str, seq: i32, duration: f32| {
            let vm = ViewmodelView {
                path: path.to_string(),
                sequence: seq,
                body: 0,
                animtime: 10.0,
                right_hand: true,
            };
            let prev = Some(ViewAnimState {
                sequence: seq,
                body: 0,
                started: 10.0,
                generation: 0,
            });
            let mut all = Vec::new();
            let steps = (duration / 0.05).ceil() as i32;
            for i in 0..=steps {
                let t = 10.0 + i as f32 * 0.05;
                let mut frame_sounds = Vec::new();
                builder.sample_viewmodel_events_into(
                    &vm,
                    prev,
                    t,
                    f64::from(t),
                    Vec3::ZERO,
                    Vec3::ZERO,
                    &mut frame_sounds,
                );
                all.extend(frame_sounds);
            }
            all
        };

        let ak_reload = collect_seq(&mut builder, "models/v_ak47.mdl", 1, 2.6);
        assert!(
            ak_reload.iter().any(|s| s == "weapons/ak47_clipout.wav"),
            "{ak_reload:?}"
        );
        assert!(
            ak_reload.iter().any(|s| s == "weapons/ak47_clipin.wav"),
            "{ak_reload:?}"
        );

        let ak_draw = collect_seq(&mut builder, "models/v_ak47.mdl", 2, 1.2);
        assert!(
            ak_draw.iter().any(|s| s == "weapons/ak47_boltpull.wav"),
            "{ak_draw:?}"
        );

        let m4_attach = collect_seq(&mut builder, "models/v_m4a1.mdl", 6, 2.1);
        assert!(
            m4_attach
                .iter()
                .any(|s| s == "weapons/m4a1_silencer_on.wav"),
            "{m4_attach:?}"
        );

        let m4_detach = collect_seq(&mut builder, "models/v_m4a1.mdl", 13, 2.1);
        assert!(
            m4_detach
                .iter()
                .any(|s| s == "weapons/m4a1_silencer_off.wav"),
            "{m4_detach:?}"
        );

        // Frame-0 event on `v_m3.mdl` insert (seq 3).
        let m3_insert = collect_seq(&mut builder, "models/v_m3.mdl", 3, 0.6);
        assert!(
            m3_insert.iter().any(|s| s == "weapons/m3_insertshell.wav"),
            "{m3_insert:?}"
        );

        // Terminal-frame `f16/17` event on `v_tmp.mdl` draw (seq 2).
        let tmp_draw = collect_seq(&mut builder, "models/v_tmp.mdl", 2, 1.0);
        assert!(
            tmp_draw.iter().any(|s| s.ends_with(".wav")),
            "terminal-frame 5004 event on v_tmp.mdl draw must fire: {tmp_draw:?}"
        );
    }

    #[test]
    fn studio_process_gait_drives_velocity_locked_legs_aim_pitch_and_skips_dead_players() {
        use cs_clientcore::interp::VisibleEntity;
        use cs_proto48::delta::GoldSrcEntityState;

        assert_eq!(studio_player_blend(15.0), 0);
        assert_eq!(studio_player_blend(0.0), 127);
        assert_eq!(studio_player_blend(-15.0), 255);

        let mut gait = PlayerGaitState::new(Vec3::ZERO, 0.0, 0.0, 4);
        // Run forward along +X at 250 u/s for 0.1s -> 25 units -> advances gait_frame by (25/150)*37.
        let (yaw_fwd, blend_fwd, ctrl_fwd, f_fwd) = studio_process_gait(
            &mut gait,
            Vec3::new(25.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 0.0),
            4,
            1.0,
            0.1,
            Some((60.0, 37, true, 150.0)),
        );
        assert!(yaw_fwd.abs() < 1e-2);
        assert_eq!(blend_fwd[1], 127);
        assert!((f_fwd - (25.0 / 150.0) * 37.0).abs() < 0.05);
        assert!((i16::from(ctrl_fwd[0]) - 127).abs() <= 1);

        // Run backward along -X while still looking +X -> legs flip 180 deg and gait_frame backs up.
        let (yaw_back, _, _, f_back) = studio_process_gait(
            &mut gait,
            Vec3::new(15.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 0.0),
            4,
            1.0,
            0.1,
            Some((60.0, 37, true, 150.0)),
        );
        assert!(
            yaw_back.abs() < 1e-2,
            "backward run flips leg heading back to forward yaw: {yaw_back}"
        );
        assert!(
            f_back < f_fwd,
            "backward run reverses gait_frame ({f_back} < {f_fwd})"
        );

        // Dead player (`RENDERFX_DEAD_PLAYER`) must NOT run gait (preserves death pose).
        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        precache.models.insert(
            2,
            cs_clientcore::PrecacheEntry {
                name: "models/player.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        builder.ensure_registry(&precache);
        let dead = VisibleEntity {
            number: 3,
            kind: EntityKind::Player,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::new(50.0, 0.0, 0.0),
            angles: Vec3::new(0.0, 45.0, 0.0),
            frame: 0.0,
            sequence: 101,
            rendermode: 0,
            renderamt: 255,
            renderfx: RENDERFX_DEAD_PLAYER,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: true,
            latched: Default::default(),
            state: GoldSrcEntityState {
                gaitsequence: 4,
                framerate: 1.0,
                ..Default::default()
            },
        };
        let mut prev_blends = Vec::new();
        let rendered = builder
            .render_entity(&dead, 0.016, 1.0, &mut prev_blends)
            .expect("dead render entity");
        assert!(
            rendered.gait.is_none(),
            "dead player must not receive gait blending"
        );
    }

    #[test]
    fn stair_smooth_tracks_simorg_not_eye_so_flat_unduck_never_smooths() {
        use cs_clientcore::interp::EmitResult;
        use cs_proto48::delta::GoldSrcClientData;

        let mut builder = ViewBuilder::new();
        let precache = PrecacheTables::default();
        let mut fx = ClientEffects::default();
        let userinfos = BTreeMap::new();
        let cd = GoldSrcClientData {
            health: 100.0,
            weapons: WEAPON_SUIT_BIT,
            origin: Vec3::new(0.0, 0.0, 36.0),
            view_ofs: Vec3::new(0.0, 0.0, 12.0),
            ..Default::default()
        };
        let pred_duck = Prediction {
            predicted: true,
            simorg: Vec3::new(0.0, 0.0, 36.0),
            viewheight: Vec3::new(0.0, 0.0, 12.0),
            onground: 0,
            ..Default::default()
        };
        let (v1, _) = builder.build_parts(
            &precache,
            &mut fx,
            &userinfos,
            Some(cd.clone()),
            Some(0),
            Some(&pred_duck),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.0),
        );
        assert!(
            (v1.eye.z - (48.0 + 0.03125)).abs() < 1e-4,
            "duck eye={}",
            v1.eye.z
        );

        // Unduck on flat ground: view_ofs jumps 12 -> 28 while simorg.z stays at 36.0.
        // Eye MUST jump straight to 64.03125 with zero stair smoothing lag!
        let pred_stand = Prediction {
            predicted: true,
            simorg: Vec3::new(0.0, 0.0, 36.0),
            viewheight: Vec3::new(0.0, 0.0, 28.0),
            onground: 0,
            ..Default::default()
        };
        let (v2, _) = builder.build_parts(
            &precache,
            &mut fx,
            &userinfos,
            Some(cd),
            Some(0),
            Some(&pred_stand),
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.01),
        );
        assert!(
            (v2.eye.z - (64.0 + 0.03125)).abs() < 1e-4,
            "flat unduck must NOT stair-smooth: got eye.z={}",
            v2.eye.z
        );
    }

    #[test]
    fn remote_cl_time_drives_entity_anim_clock_prevframe_and_prevseqblending() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::entities::Latched;
        use cs_clientcore::interp::{EmitResult, VisibleEntity};
        use cs_proto48::delta::GoldSrcEntityState;

        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        precache.models.insert(
            2,
            PrecacheEntry {
                name: "models/player/urban/urban.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        // Populate sequence metadata: seq 0 has 41 frames (span 40), seq 5 has 9 blends.
        builder.vm_seq_cache.insert(
            "models/player/urban/urban.mdl".to_string(),
            (0..=10)
                .map(|i| CachedSeqMeta {
                    fps: 30.0,
                    num_frames: if i == 2 { 41 } else { 31 },
                    num_blends: if i == 5 { 9 } else { 1 },
                    looping: i == 4,
                    linearmovement: Vec3::new(if i == 4 { 150.0 } else { 0.0 }, 0.0, 0.0),
                    events: Vec::new(),
                })
                .collect(),
        );

        let remote = VisibleEntity {
            number: 4,
            kind: EntityKind::Player,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::new(120.0, 0.0, 0.0),
            angles: Vec3::new(0.0, 45.0, 0.0),
            frame: 0.0,
            sequence: 5,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: true,
            latched: Latched {
                prevsequence: 2,
                prevframe: 128.0, // wire byte midpoint -> (128/256) * 40 = 20.0
                sequencetime: 500.0,
                prevseqblending: [42, 180],
                ..Default::default()
            },
            state: GoldSrcEntityState {
                animtime: 500.0,
                framerate: 1.0,
                gaitsequence: 4,
                ..Default::default()
            },
        };

        // Local inputs.now is 2.0s while server cl_time is 500.04s (0.04s into 0.1s crossfade).
        let mut inp = inputs(2.0);
        inp.cl_time = Some(500.04);
        let mut fx = ClientEffects::default();
        let (fv, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            None,
            Some(0),
            None,
            EmitResult {
                entities: vec![remote],
                ..Default::default()
            },
            Vec::new(),
            Vec3::ZERO,
            &inp,
        );

        // Scene clock uses server cl_time (500.04), NOT local inputs.now (2.0)!
        assert!((fv.scene.time - 500.04).abs() < 1e-4);
        let ent = fv
            .scene
            .entities
            .iter()
            .find(|e| e.index == 4)
            .expect("remote player");
        let (prev_seq, prev_frame, weight) = ent.prev_sequence.expect("active 0.1s crossfade");
        assert_eq!(prev_seq, 2);
        assert!(
            (prev_frame - 20.0).abs() < 1e-4,
            "wire prevframe 128/256 * (41-1) must equal 20.0, got {prev_frame}"
        );
        assert!(
            (weight - 0.6).abs() < 1e-3,
            "seq_elapsed=0.04 must give crossfade weight 0.6, got {weight}"
        );
        assert_eq!(fv.prev_seq_blendings, vec![(4, [42, 180])]);

        // Studio frame advances accurately against cl_time (not frozen by inputs.now < animtime).
        let f = studio_frame(
            ent.frame,
            ent.animtime,
            ent.framerate,
            fv.scene.time,
            30.0,
            31,
            false,
        );
        assert!(
            (f - 1.2).abs() < 1e-3,
            "expected 0.04s * 30fps = 1.2 frame, got {f}"
        );

        // 9-blend player model keeps bone controllers neutral [127; 4] even with torso yaw twist!
        assert_eq!(ent.controllers, [127, 127, 127, 127]);
    }

    #[test]
    fn gap_149_entity_animation_follows_cl_time_when_paused_or_scaled_not_the_wall_clock() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::entities::Latched;
        use cs_clientcore::interp::{EmitResult, VisibleEntity};
        use cs_proto48::delta::GoldSrcEntityState;

        // (scene clock, crossfade weight, studio frame) for a remote player built with the given
        // local wall clock (`inputs.now`) and server `cl_time`.
        let sample = |wall_now: f64, cl_time: f32| -> (f32, f32, f32) {
            let mut builder = ViewBuilder::new();
            let mut precache = PrecacheTables::default();
            precache.models.insert(
                2,
                PrecacheEntry {
                    name: "models/player/urban/urban.mdl".into(),
                    download_size: 0,
                    flags: 0,
                },
            );
            builder.vm_seq_cache.insert(
                "models/player/urban/urban.mdl".to_string(),
                (0..=10)
                    .map(|i| CachedSeqMeta {
                        fps: 30.0,
                        num_frames: if i == 2 { 41 } else { 31 },
                        num_blends: 1,
                        looping: false,
                        linearmovement: Vec3::ZERO,
                        events: Vec::new(),
                    })
                    .collect(),
            );
            let remote = VisibleEntity {
                number: 4,
                kind: EntityKind::Player,
                model: CoreModelKind::Studio,
                modelindex: 2,
                origin: Vec3::new(120.0, 0.0, 0.0),
                angles: Vec3::ZERO,
                frame: 0.0,
                sequence: 5,
                rendermode: 0,
                renderamt: 255,
                renderfx: 0,
                rendercolor: [255, 255, 255],
                local_player: false,
                studio_lerp: true,
                latched: Latched {
                    prevsequence: 2,
                    prevframe: 128.0,
                    sequencetime: 500.0,
                    ..Default::default()
                },
                state: GoldSrcEntityState {
                    animtime: 500.0,
                    framerate: 1.0,
                    gaitsequence: 0,
                    ..Default::default()
                },
            };
            let mut inp = inputs(wall_now);
            inp.cl_time = Some(cl_time);
            let mut fx = ClientEffects::default();
            let (fv, _) = builder.build_parts(
                &precache,
                &mut fx,
                &BTreeMap::new(),
                None,
                Some(0),
                None,
                EmitResult {
                    entities: vec![remote],
                    ..Default::default()
                },
                Vec::new(),
                Vec3::ZERO,
                &inp,
            );
            let ent = fv
                .scene
                .entities
                .iter()
                .find(|e| e.index == 4)
                .expect("remote player");
            let weight = ent.prev_sequence.map_or(0.0, |(_, _, w)| w);
            let frame = studio_frame(
                ent.frame,
                ent.animtime,
                ent.framerate,
                fv.scene.time,
                30.0,
                31,
                false,
            );
            (fv.scene.time, weight, frame)
        };

        // Paused game: cl_time frozen while the wall clock runs on -> nothing moves.
        let a = sample(2.0, 500.04);
        let b = sample(40_000.0, 500.04);
        assert!(
            (a.0 - 500.04).abs() < 1e-4 && a.0 == b.0,
            "scene clock is cl_time: {a:?} {b:?}"
        );
        assert_eq!(
            (a.1, a.2),
            (b.1, b.2),
            "wall clock must not move the animation"
        );

        // Half-speed game: 0.04 s of cl_time passes while 0.08 s of wall time does.
        let t0 = sample(2.0, 500.0);
        let slow = sample(2.08, 500.04);
        let fast = sample(2.08, 500.08);
        assert!(
            (slow.2 - t0.2 - 1.2).abs() < 1e-3,
            "0.04 s cl_time = 1.2 frames: {t0:?} {slow:?}"
        );
        assert!(
            (fast.2 - slow.2 - 1.2).abs() < 1e-3,
            "frames follow cl_time deltas: {slow:?} {fast:?}"
        );
        assert!(
            slow.1 < t0.1 && fast.1 < slow.1,
            "crossfade weight falls with cl_time: {t0:?} {slow:?} {fast:?}"
        );
    }

    #[test]
    fn nine_blend_keeps_neutral_controllers_and_zero_gait_centers_yaw_blend() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::interp::VisibleEntity;
        use cs_proto48::delta::GoldSrcEntityState;

        // Directly compare 9-blend vs 1-blend under 45 deg yaw divergence between move and aim.
        let mut st_9 = PlayerGaitState::new(Vec3::ZERO, 0.0, 0.0, 4);
        let (_, blend_9, ctrl_9, _) = studio_process_gait_for_blends(
            &mut st_9,
            Vec3::new(20.0, 0.0, 0.0),
            Vec3::new(0.0, 45.0, 0.0),
            4,
            1.0,
            0.1,
            Some((60.0, 37, true, 150.0)),
            9,
        );
        assert_eq!(
            ctrl_9,
            [127, 127, 127, 127],
            "9-blend must keep controllers neutral"
        );
        assert!(
            blend_9[0] < 100,
            "9-blend yaw must drive blending[0]: {blend_9:?}"
        );

        let mut st_1 = PlayerGaitState::new(Vec3::ZERO, 0.0, 0.0, 4);
        let (_, _, ctrl_1, _) = studio_process_gait_for_blends(
            &mut st_1,
            Vec3::new(20.0, 0.0, 0.0),
            Vec3::new(0.0, 45.0, 0.0),
            4,
            1.0,
            0.1,
            Some((60.0, 37, true, 150.0)),
            1,
        );
        assert!(
            ctrl_1[0] > 160,
            "1-blend HL1 model should twist spine controllers: {ctrl_1:?}"
        );

        // When gaitsequence == 0 on a 9-blend player model, blending[0] centers at 127 & controllers stay neutral.
        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        precache.models.insert(
            2,
            PrecacheEntry {
                name: "models/player/leet/leet.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        builder.ensure_registry(&precache);
        let ent = VisibleEntity {
            number: 5,
            kind: EntityKind::Player,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::ZERO,
            angles: Vec3::new(-15.0, 90.0, 0.0),
            frame: 0.0,
            sequence: 10,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: true,
            latched: Default::default(),
            state: GoldSrcEntityState {
                gaitsequence: 0,
                blending: [0, 0],
                controller: [200, 200, 200, 200],
                ..Default::default()
            },
        };
        let mut prev_blends = Vec::new();
        let r = builder
            .render_entity(&ent, 0.016, 1.0, &mut prev_blends)
            .expect("player");
        assert_eq!(
            r.blending[0], 127,
            "gaitsequence==0 must center blending[0]"
        );
        assert_eq!(
            r.blending[1], 255,
            "pitch -15 packed maps to blend_pitch 255"
        );
        assert_eq!(r.controllers, [127, 127, 127, 127]);
    }

    #[test]
    fn gap_148_render_entity_carries_the_audio_driven_mouth_of_its_entity() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::interp::VisibleEntity;
        use cs_proto48::delta::GoldSrcEntityState;

        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        precache.models.insert(
            2,
            PrecacheEntry {
                name: "models/player/leet/leet.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        builder.ensure_registry(&precache);
        let mk = |number: u16| VisibleEntity {
            number,
            kind: EntityKind::Player,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::ZERO,
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 0,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: true,
            latched: Default::default(),
            state: GoldSrcEntityState::default(),
        };
        let mut mouths = vec![0u8; 64];
        mouths[5] = 77;
        builder.set_entity_mouths(mouths);
        let mut prev = Vec::new();
        let speaking = builder
            .render_entity(&mk(5), 0.016, 1.0, &mut prev)
            .expect("p5");
        let silent = builder
            .render_entity(&mk(6), 0.016, 1.0, &mut prev)
            .expect("p6");
        let beyond = builder
            .render_entity(&mk(500), 0.016, 1.0, &mut prev)
            .expect("p500");
        assert_eq!(speaking.mouth, 77);
        assert_eq!(silent.mouth, 0);
        assert_eq!(
            beyond.mouth, 0,
            "entities past the table are closed, not a panic"
        );
    }

    /// GAP-154 (`INVALID`): retail has no client `V_CalcDamage`. `v_dmg_pitch/roll/time` and
    /// `v_kick*` do not exist in `hw.dll` / `client.dll`; the damage kick is the server's
    /// `punchangle`, which reaches the camera verbatim through client data. Taking damage (lower
    /// health) must therefore change nothing on the client by itself.
    #[test]
    fn gap_154_damage_view_kick_is_only_the_server_punchangle() {
        use cs_clientcore::interp::EmitResult;
        use cs_proto48::delta::GoldSrcClientData;

        let cvars = ClientCvars::new();
        for name in [
            "v_dmg_pitch",
            "v_dmg_roll",
            "v_dmg_time",
            "v_kickpitch",
            "v_kickroll",
            "v_kicktime",
        ] {
            assert!(cvars.find(name).is_none(), "retail has no `{name}` cvar");
        }

        let frame_with = |health: f32, punch: Vec3| {
            let mut builder = ViewBuilder::new();
            let precache = PrecacheTables::default();
            let mut fx = ClientEffects::default();
            let cd = GoldSrcClientData {
                health,
                fov: 90.0,
                view_ofs: Vec3::new(0.0, 0.0, 17.0),
                punchangle: punch,
                ..Default::default()
            };
            builder
                .build_parts(
                    &precache,
                    &mut fx,
                    &BTreeMap::new(),
                    Some(cd),
                    Some(0),
                    None,
                    EmitResult::default(),
                    Vec::new(),
                    Vec3::new(10.0, 20.0, 0.0),
                    &inputs(1.0),
                )
                .0
        };
        let kick = Vec3::new(-4.0, 0.0, 3.5);
        let healthy = frame_with(100.0, Vec3::ZERO);
        let hurt_no_punch = frame_with(20.0, Vec3::ZERO);
        let hurt_punched = frame_with(20.0, kick);
        // Health alone adds no client-side kick (no `V_CalcDamage`)...
        assert_eq!(healthy.punch, hurt_no_punch.punch);
        assert_eq!(healthy.roll_deg, hurt_no_punch.roll_deg);
        assert_eq!(healthy.scene.view.forward, hurt_no_punch.scene.view.forward);
        // ...while the server `punchangle` is applied as sent.
        assert_eq!(hurt_punched.punch, kick);
        assert_ne!(
            hurt_punched.scene.view.forward,
            hurt_no_punch.scene.view.forward
        );
    }

    /// Retail ground truth for GAP-154: the strings are absent from the retail binaries (with a
    /// positive control that does exist in each). Found through the crate's Steam discovery
    /// (`Vfs::discover`: `CS16_GAMEDIR`, then Steam libraries); the DLLs are only read. Skips
    /// without a retail install; `CS16_REQUIRE_RETAIL=1` makes that a failure.
    #[test]
    fn gap_154_retail_binaries_have_no_v_dmg_or_v_kick_strings() {
        let require = std::env::var_os("CS16_REQUIRE_RETAIL").is_some_and(|v| v == "1");
        let Ok(vfs) = Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            assert!(
                !require,
                "CS16_REQUIRE_RETAIL=1 but no retail install was found"
            );
            eprintln!("SKIPPED gap_154 retail binary check: no Half-Life install found");
            return;
        };
        let hl = vfs.root().to_path_buf();
        let mut checked = 0;
        for (rel, control) in [
            ("hw.dll", &b"cl_updaterate"[..]),
            ("swds.dll", &b"sv_maxspeed"[..]),
            ("cstrike/cl_dlls/client.dll", &b"v_ipitch_level"[..]),
            ("cstrike/dlls/mp.dll", &b"mp_freezetime"[..]),
        ] {
            let path = hl.join(rel);
            let Ok(bytes) = std::fs::read(&path) else {
                assert!(!require, "CS16_REQUIRE_RETAIL=1 but {path:?} is missing");
                continue;
            };
            checked += 1;
            let has = |needle: &[u8]| bytes.windows(needle.len()).any(|w| w == needle);
            assert!(
                has(control),
                "positive control {control:?} missing in {path:?}"
            );
            for needle in [&b"v_dmg_pitch"[..], b"v_dmg_roll", b"v_dmg_time", b"v_kick"] {
                assert!(!has(needle), "{path:?} unexpectedly contains {needle:?}");
            }
        }
        if checked == 0 {
            eprintln!("SKIPPED gap_154 retail binary check: no DLLs under {hl:?}");
        }
    }

    #[test]
    fn cl_lw_retriggers_consecutive_identical_sequences_and_ignores_server_echo() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::events::{ViewAnim, WeaponFireFx};
        use cs_clientcore::interp::EmitResult;
        use cs_proto48::delta::GoldSrcClientData;

        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        precache.models.insert(
            10,
            PrecacheEntry {
                name: "models/v_m3.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        // Non-looping idle (seq 0) + shell insert (seq 3) with frame-0 5004 sound + shoot1 (seq 1).
        builder.vm_seq_cache.insert(
            "models/v_m3.mdl".to_string(),
            vec![
                CachedSeqMeta {
                    fps: 15.0,
                    num_frames: 11, // non-looping idle (flags == 0x0)
                    num_blends: 1,
                    looping: false,
                    linearmovement: Vec3::ZERO,
                    events: Vec::new(),
                },
                CachedSeqMeta {
                    fps: 30.0,
                    num_frames: 20,
                    num_blends: 1,
                    looping: false,
                    linearmovement: Vec3::ZERO,
                    events: vec![MdlSeqEvent {
                        frame: 0,
                        event: 5001,
                        ev_type: 0,
                        options: "21".to_string(),
                    }],
                },
                CachedSeqMeta {
                    fps: 30.0,
                    num_frames: 15,
                    num_blends: 1,
                    looping: false,
                    linearmovement: Vec3::ZERO,
                    events: Vec::new(),
                },
                CachedSeqMeta {
                    fps: 30.0,
                    num_frames: 15,
                    num_blends: 1,
                    looping: false,
                    linearmovement: Vec3::ZERO,
                    events: vec![MdlSeqEvent {
                        frame: 0,
                        event: 5004,
                        ev_type: 0,
                        options: "weapons/m3_insertshell.wav".to_string(),
                    }],
                },
            ],
        );

        let mut fx = ClientEffects::default();
        let cd = GoldSrcClientData {
            health: 100.0,
            weapons: WEAPON_SUIT_BIT,
            fov: 90.0,
            viewmodel: 10,
            weaponanim: 0,
            ..Default::default()
        };

        // Initial frame initializes weapon viewmodel.
        let _ = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd.clone()),
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.0),
        );

        // Consecutive M3 shell inserts 3 -> 3 -> 3 under cl_lw: each restarts animtime & fires frame-0 5004!
        for (idx, t) in [1.50, 1.95, 2.40].into_iter().enumerate() {
            let mut inp = inputs(t);
            inp.cl_lw = true;
            inp.predicted_view_anims = vec![(3, 0)];
            let (fv, _) = builder.build_parts(
                &precache,
                &mut fx,
                &BTreeMap::new(),
                Some(cd.clone()),
                Some(0),
                None,
                EmitResult::default(),
                Vec::new(),
                Vec3::ZERO,
                &inp,
            );
            let vm = fv.viewmodel.expect("m3 vm");
            assert_eq!(vm.sequence, 3);
            assert!(
                (vm.animtime - t as f32).abs() < 1e-4,
                "insert #{idx} must restart from frame 0 at {t}, got {}",
                vm.animtime
            );
            assert_eq!(
                fv.anim_sounds,
                vec!["weapons/m3_insertshell.wav".to_string()],
                "insert #{idx} must fire frame-0 5004 sound"
            );
        }

        // Delayed server cd.weaponanim & svc_weaponanim echo under cl_lw must be ignored (no stutter!).
        let mut cd_echo = cd.clone();
        cd_echo.weaponanim = 2;
        fx.hud.server_weapon_anim = Some(ViewAnim {
            sequence: 2,
            body: 0,
        });
        let (fv_echo, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd_echo),
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(2.50),
        );
        let vm_echo = fv_echo.viewmodel.expect("vm");
        assert_eq!(
            vm_echo.sequence, 3,
            "delayed server echo must not override cl_lw anim"
        );
        assert!((vm_echo.animtime - 2.40).abs() < 1e-4);

        // Rapid fire shoot1 -> shoot1 via local FiredEvent restarts cleanly & syncs last_weaponanim!
        let make_shot = || {
            vec![FiredEvent {
                index: 1,
                name: Some("events/m3.sc".into()),
                flags: 0,
                args: cs_proto48::event::EventArgs::default(),
                velocity: Vec3::ZERO,
                fx: EventFx::Weapon(WeaponFireFx {
                    weapon: "m3",
                    entity: 1,
                    local: true,
                    view_anim: Some(ViewAnim {
                        sequence: 1,
                        body: 0,
                    }),
                    muzzle_flash: true,
                    shell: None,
                    sound: None,
                    bullets: None,
                }),
            }]
        };
        let (fv_s1, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd.clone()),
            Some(0),
            None,
            EmitResult::default(),
            make_shot(),
            Vec3::ZERO,
            &inputs(3.0),
        );
        assert_eq!(fv_s1.viewmodel.as_ref().unwrap().sequence, 1);
        assert!((fv_s1.viewmodel.as_ref().unwrap().animtime - 3.0).abs() < 1e-4);
        assert_eq!(
            builder.last_weaponanim, 1,
            "FiredEvent must sync last_weaponanim"
        );

        let (fv_s2, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd),
            Some(0),
            None,
            EmitResult::default(),
            make_shot(),
            Vec3::ZERO,
            &inputs(3.8),
        );
        assert_eq!(fv_s2.viewmodel.as_ref().unwrap().sequence, 1);
        assert!((fv_s2.viewmodel.as_ref().unwrap().animtime - 3.8).abs() < 1e-4);
    }

    #[test]
    fn cl_corpse_spawns_scaled_studio_entity_and_fades_after_corpsestay() {
        use cs_clientcore::interp::EmitResult;

        let mut builder = ViewBuilder::new();
        let precache = PrecacheTables::default();
        let mut fx = ClientEffects::default();
        fx.hud.corpses.push(CorpseRecord {
            model: "urban".to_string(),
            origin: Vec3::new(100.0, -50.0, 24.0),
            angles: Vec3::new(0.0, 90.0, 0.0),
            delay: -2.0, // died 2.0s ago
            sequence: 101,
            body: 2,
            team: 2,
            player_id: 3,
            spawn_time: 10.0,
        });

        // At t=10.0s (age 0.0s < corpsestay 5.0s): opaque StudioModel at origin / 128.
        let mut inp = inputs(10.0);
        inp.corpsestay = 5.0;
        let (fv0, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            None,
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inp,
        );
        let corpse0 = fv0
            .scene
            .entities
            .iter()
            .find(|e| e.sequence == 101)
            .expect("ClCorpse studio entity must spawn on frame 0");
        assert!((corpse0.origin - Vec3::new(100.0, -50.0, 24.0)).length() < 1e-3);
        assert_eq!(corpse0.angles, Vec3::new(0.0, 90.0, 0.0));
        assert_eq!(corpse0.body, 2);
        assert_eq!(corpse0.rendermode, EntRenderMode::Normal);
        assert_eq!(corpse0.renderfx, RENDERFX_DEAD_PLAYER);
        assert_eq!(corpse0.renderamt, 255);
        let model_name = builder.models.get(corpse0.model).map(|m| m.name.as_str());
        assert_eq!(model_name, Some("models/player/urban/urban.mdl"));
        assert!((fv0.scene.time - corpse0.animtime - 2.0).abs() < 1e-3);

        // At t=16.0s (age 6.0s -> halfway through 2.0s fade after 5.0s stay): translucent fade!
        inp.now = 16.0;
        let (fv_fade, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            None,
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inp,
        );
        let corpse_fade = fv_fade
            .scene
            .entities
            .iter()
            .find(|e| e.sequence == 101)
            .expect("fading corpse still visible");
        assert_eq!(corpse_fade.rendermode, EntRenderMode::TransTexture);
        assert!((i16::from(corpse_fade.renderamt) - 128).abs() <= 2);

        // At t=17.5s (age 7.5s > stay + fade): fully removed!
        inp.now = 17.5;
        let (fv_gone, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            None,
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inp,
        );
        assert!(
            fv_gone.scene.entities.iter().all(|e| e.sequence != 101),
            "expired corpse must be removed after fade"
        );
    }

    #[test]
    fn muzzleflash_sprites_spawn_for_vm_and_3p_and_suppress_silenced_m4_usp() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::interp::{EmitResult, VisibleEntity};
        use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState};

        assert_eq!(
            parse_muzzleflash_options("22"),
            ("sprites/muzzleflash2.spr", 0.2)
        );
        assert_eq!(
            parse_muzzleflash_options("31"),
            ("sprites/muzzleflash1.spr", 0.3)
        );
        assert_eq!(
            parse_muzzleflash_options("14"),
            ("sprites/muzzleflash4.spr", 0.1)
        );

        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        for (idx, name) in [
            (2u16, "models/player/urban/urban.mdl"),
            (3, "models/p_ak47.mdl"),
            (10, "models/v_m4a1.mdl"),
        ] {
            precache.models.insert(
                idx,
                PrecacheEntry {
                    name: name.to_string(),
                    download_size: 0,
                    flags: 0,
                },
            );
        }
        builder.vm_seq_cache.insert(
            "models/v_m4a1.mdl".to_string(),
            (0..=10)
                .map(|s| CachedSeqMeta {
                    fps: 30.0,
                    num_frames: 20,
                    num_blends: 1,
                    looping: false,
                    linearmovement: Vec3::ZERO,
                    events: if s == 1 {
                        vec![MdlSeqEvent {
                            frame: 0,
                            event: 5001,
                            ev_type: 0,
                            options: "11".to_string(),
                        }]
                    } else if s == 8 {
                        vec![MdlSeqEvent {
                            frame: 0,
                            event: 5021,
                            ev_type: 0,
                            options: "22".to_string(),
                        }]
                    } else {
                        Vec::new()
                    },
                })
                .collect(),
        );

        let mut fx = ClientEffects::default();
        let cd = GoldSrcClientData {
            health: 100.0,
            weapons: WEAPON_SUIT_BIT,
            fov: 90.0,
            viewmodel: 10,
            weaponanim: 1, // silenced shoot1
            ..Default::default()
        };

        // 1. Silenced M4A1 shoot (seq 1): MUST suppress muzzleflash sprite!
        let (fv_sil, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd.clone()),
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.0),
        );
        assert_eq!(
            fv_sil.stats.sprites, 0,
            "silenced M4A1 must not spawn muzzleflash"
        );

        // 2. Unsilenced M4A1 shoot (seq 8, event 5021, options "22") + 3rd-person EF_MUZZLEFLASH:
        let remote_shooter = VisibleEntity {
            number: 2,
            kind: EntityKind::Player,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::new(200.0, 0.0, 0.0),
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 10,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: true,
            latched: Default::default(),
            state: GoldSrcEntityState {
                effects: ef::MUZZLEFLASH,
                weaponmodel: 3,
                ..Default::default()
            },
        };
        let mut inp_unsil = inputs(2.0);
        inp_unsil.predicted_view_anims = vec![(8, 0)];
        let (fv_unsil, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd),
            Some(0),
            None,
            EmitResult {
                entities: vec![remote_shooter],
                ..Default::default()
            },
            Vec::new(),
            Vec3::ZERO,
            &inp_unsil,
        );
        let add_sprites: Vec<_> = fv_unsil
            .scene
            .entities
            .iter()
            .filter(|e| {
                e.rendermode == EntRenderMode::TransAdd
                    && builder
                        .models
                        .get(e.model)
                        .is_some_and(|m| m.name.contains("muzzleflash"))
            })
            .collect();
        assert_eq!(
            add_sprites.len(),
            2,
            "expected 1st-person + 3rd-person additive muzzleflash sprites, got {}",
            add_sprites.len()
        );
        assert!(
            add_sprites.iter().all(|s| {
                builder
                    .models
                    .get(s.model)
                    .is_some_and(|m| m.name == "sprites/muzzleflash2.spr")
            }),
            "both M4A1 unsilenced and 3p AK47 must use muzzleflash2.spr"
        );
    }

    #[test]
    fn setview_switches_camera_to_trigger_camera_and_hides_viewmodel() {
        use cs_clientcore::PrecacheEntry;
        use cs_clientcore::interp::{EmitResult, VisibleEntity};
        use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState};

        let mut builder = ViewBuilder::new();
        let mut precache = PrecacheTables::default();
        precache.models.insert(
            2,
            PrecacheEntry {
                name: "models/player.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        precache.models.insert(
            10,
            PrecacheEntry {
                name: "models/v_ak47.mdl".into(),
                download_size: 0,
                flags: 0,
            },
        );
        let mut fx = ClientEffects::default();
        let cd = GoldSrcClientData {
            health: 100.0,
            weapons: WEAPON_SUIT_BIT,
            origin: Vec3::new(0.0, 0.0, 0.0),
            view_ofs: Vec3::new(0.0, 0.0, 17.0),
            fov: 90.0,
            viewmodel: 10,
            weaponanim: 0,
            ..Default::default()
        };
        let camera_ent = VisibleEntity {
            number: 42,
            kind: EntityKind::Normal,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::new(500.0, -300.0, 180.0),
            angles: Vec3::new(25.0, 135.0, 0.0),
            frame: 0.0,
            sequence: 0,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState::default(),
        };

        // Normal 1st-person view: viewmodel visible, eye at player origin + view_ofs.
        let (fv_normal, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd.clone()),
            Some(0),
            None,
            EmitResult {
                entities: vec![camera_ent.clone()],
                ..Default::default()
            },
            Vec::new(),
            Vec3::new(0.0, 10.0, 0.0),
            &inputs(1.0),
        );
        assert!(fv_normal.viewmodel.is_some());
        assert!(fv_normal.view_angles_override.is_none());

        // SetView(42) -> switches eye & angles to trigger_camera entity and hides viewmodel!
        let mut inp_cam = inputs(1.05);
        inp_cam.view_entity = Some(42);
        let (fv_cam, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd),
            Some(0),
            None,
            EmitResult {
                entities: vec![camera_ent],
                ..Default::default()
            },
            Vec::new(),
            Vec3::new(0.0, 10.0, 0.0),
            &inp_cam,
        );
        assert_eq!(fv_cam.eye, Vec3::new(500.0, -300.0, 180.0));
        assert_eq!(
            fv_cam.view_angles_override,
            Some(Vec3::new(25.0, 135.0, 0.0))
        );
        assert!(
            fv_cam.viewmodel.is_none(),
            "first-person viewmodel must be hidden during SetView camera"
        );
        assert!(
            fv_cam.scene.entities.iter().all(|e| e.index != 42),
            "camera entity itself must not render inside the lens"
        );
    }

    #[test]
    fn gap_177_scene_inset_pose_exists_only_over_overview_main_modes_with_a_remote_target() {
        use cs_clientcore::interp::{EmitResult, VisibleEntity};
        use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState};

        let target = VisibleEntity {
            number: 3,
            kind: EntityKind::Normal,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::new(500.0, 100.0, 0.0),
            angles: Vec3::new(10.0, 90.0, 0.0),
            frame: 0.0,
            sequence: 0,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState::default(),
        };
        let frame = |main_mode: i32, observed: i32, pip: i32| {
            let cd = GoldSrcClientData {
                health: 100.0,
                weapons: WEAPON_SUIT_BIT,
                view_ofs: Vec3::new(0.0, 0.0, 17.0),
                fov: 90.0,
                iuser1: main_mode,
                iuser2: observed,
                ..Default::default()
            };
            let mut inp = inputs(1.0);
            inp.spec_pip = pip;
            let mut builder = ViewBuilder::new();
            let (fv, _) = builder.build_parts(
                &PrecacheTables::default(),
                &mut ClientEffects::default(),
                &BTreeMap::new(),
                Some(cd),
                Some(0),
                None,
                EmitResult {
                    entities: vec![target.clone()],
                    ..Default::default()
                },
                Vec::new(),
                Vec3::ZERO,
                &inp,
            );
            fv.inset_pose
        };
        // Overview main + in-eye inset: the camera sits at the observed player's eye.
        let eye = frame(5, 3, 2).expect("in-eye inset camera");
        assert_eq!(eye.eye, Vec3::new(500.0, 100.0, 17.0));
        assert_eq!(eye.angles.y, 90.0);
        // Overview main + chase inset: 100 units behind the player's eye along the spectator view.
        let chase = frame(6, 3, 1).expect("chase inset camera");
        assert!(
            (chase.eye - Vec3::new(400.0, 100.0, 33.0)).length() < 1e-3,
            "{:?}",
            chase.eye
        );
        // No inset requested, the local player as target, a 3D main view or roaming: no scene.
        assert!(frame(5, 3, 0).is_none());
        // A map inset value over an overview main view is clamped to the chase inset (CheckSettings).
        assert_eq!(frame(5, 3, 3), Some(chase));
        assert_eq!(frame(5, 3, 4), Some(chase));
        assert!(frame(5, 1, 2).is_none(), "observing yourself has no inset");
        assert!(
            frame(2, 3, 2).is_none(),
            "a 3D main view only carries a map inset"
        );
        assert!(frame(5, 0, 2).is_none(), "roaming has no target");
    }

    fn gap150_151_flat_floor_collision() -> Arc<WorldCollision> {
        use cs_assets::bsp::{BspMap, BspModel, Leaf, LightmapAtlas, Node, Plane};
        use cs_pm::collision::{CONTENTS_EMPTY, CONTENTS_SOLID};
        let bsp = BspMap {
            name: "gap150_151_floor".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![Plane {
                normal: Vec3::Z,
                dist: 0.0,
                plane_type: 2,
            }],
            vertices_raw: Vec::new(),
            visibility: Vec::new(),
            nodes: vec![Node {
                plane: 0,
                children: [-2, -1],
                mins: [-2048; 3],
                maxs: [2048; 3],
                first_face: 0,
                num_faces: 0,
            }],
            texinfos: Vec::new(),
            faces: Vec::new(),
            lighting: Vec::new(),
            clipnodes: Vec::new(),
            leafs: vec![
                Leaf {
                    contents: CONTENTS_SOLID,
                    vis_offset: -1,
                    mins: [-2048; 3],
                    maxs: [2048; 3],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
                Leaf {
                    contents: CONTENTS_EMPTY,
                    vis_offset: -1,
                    mins: [-2048; 3],
                    maxs: [2048; 3],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
            ],
            mark_surfaces: Vec::new(),
            edges: Vec::new(),
            surf_edges: Vec::new(),
            models: vec![BspModel {
                mins: Vec3::splat(-2048.0),
                maxs: Vec3::splat(2048.0),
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
        };
        Arc::new(WorldCollision::from_bsp(&bsp))
    }

    #[test]
    fn gap_151_view_builder_trace_glow_handles_solid_studio_dead_and_ducking_hulls() {
        use cs_clientcore::interp::EmitResult;
        use cs_clientcore::{ModelKind as CoreModelKind, PrecacheEntry};
        use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState};

        let mut precache = PrecacheTables::default();
        for (idx, name) in [
            (1u16, "maps/gap151_test.bsp"),
            (2, "models/player.mdl"),
            (3, "models/scientist.mdl"),
            (4, "models/prop_crate.mdl"),
            (5, "sprites/glow01.spr"),
        ] {
            precache.models.insert(
                idx,
                PrecacheEntry {
                    name: name.to_string(),
                    download_size: 0,
                    flags: 0,
                },
            );
        }

        let cd = GoldSrcClientData {
            origin: Vec3::new(0.0, 0.0, 83.0),
            view_ofs: Vec3::new(0.0, 0.0, 17.0), // eye = (0, 0, 100)
            health: 100.0,
            fov: 90.0,
            ..Default::default()
        };

        let glow_ent = |number: u16, origin: Vec3| VisibleEntity {
            number,
            kind: EntityKind::Normal,
            model: CoreModelKind::Sprite,
            modelindex: 5,
            origin,
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 0,
            rendermode: 3, // kRenderGlow
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState {
                rendermode: 3,
                renderamt: 255,
                ..Default::default()
            },
        };

        let run_case = |occluder: VisibleEntity, glow_pos: Vec3, trace_glow: bool| -> bool {
            let mut builder = ViewBuilder::new();
            builder.set_world_context(Some(gap150_151_flat_floor_collision()), None);
            let mut fx = ClientEffects::default();
            let mut inp = inputs(1.0);
            inp.trace_glow = trace_glow;
            let (frame, _) = builder.build_parts(
                &precache,
                &mut fx,
                &BTreeMap::new(),
                Some(cd.clone()),
                Some(0),
                None,
                EmitResult {
                    entities: vec![occluder, glow_ent(50, glow_pos)],
                    ..Default::default()
                },
                Vec::new(),
                Vec3::ZERO,
                &inp,
            );
            let g = frame
                .scene
                .entities
                .iter()
                .find(|e| e.index == 50)
                .expect("glow entity present in scene");
            g.renderamt == 0 && (g.effects & EF_NODRAW) != 0
        };

        // 1. Non-player solid studio entity (hostage: SOLID_SLIDEBOX, z in [0, 72]) at (100,0,64)
        //    blocks glow at (200,0,100) when trace_glow=true, and NOT when trace_glow=false.
        let hostage = VisibleEntity {
            number: 20,
            kind: EntityKind::Normal,
            model: CoreModelKind::Studio,
            modelindex: 3,
            origin: Vec3::new(100.0, 0.0, 64.0),
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 0,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState {
                solid: 3,
                mins: Vec3::new(-16.0, -16.0, 0.0),
                maxs: Vec3::new(16.0, 16.0, 72.0),
                ..Default::default()
            },
        };
        assert!(
            !run_case(hostage.clone(), Vec3::new(200.0, 0.0, 100.0), false),
            "r_traceglow 0 must not occlude on studio hostage"
        );
        assert!(
            run_case(hostage.clone(), Vec3::new(200.0, 0.0, 100.0), true),
            "r_traceglow 1 must occlude on solid studio hostage"
        );
        // Non-solid hostage (dead: solid = 0) never occludes.
        let mut dead_hostage = hostage.clone();
        dead_hostage.state.solid = 0;
        assert!(
            !run_case(dead_hostage, Vec3::new(200.0, 0.0, 100.0), true),
            "non-solid studio entity must not occlude"
        );

        // Solid studio prop (SOLID_BBOX = 2) occludes; trigger (SOLID_TRIGGER = 1) does not.
        let mut prop = hostage.clone();
        prop.modelindex = 4;
        prop.origin = Vec3::new(100.0, 0.0, 100.0);
        prop.state.solid = 2;
        prop.state.mins = Vec3::new(-10.0, -10.0, -10.0);
        prop.state.maxs = Vec3::new(10.0, 10.0, 10.0);
        assert!(
            run_case(prop.clone(), Vec3::new(200.0, 0.0, 100.0), true),
            "SOLID_BBOX studio prop must occlude"
        );
        prop.state.solid = 1;
        assert!(
            !run_case(prop, Vec3::new(200.0, 0.0, 100.0), true),
            "SOLID_TRIGGER studio prop must not occlude"
        );

        // 2. Dead player (RENDERFX_DEAD_PLAYER) and non-solid player (solid = 0) never occlude.
        let base_player = VisibleEntity {
            number: 2,
            kind: EntityKind::Player,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: Vec3::new(100.0, 0.0, 100.0),
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 0,
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState {
                solid: 3,
                usehull: 0,
                mins: Vec3::new(-16.0, -16.0, -36.0),
                maxs: Vec3::new(16.0, 16.0, 36.0),
                ..Default::default()
            },
        };
        let mut dead_player = base_player.clone();
        dead_player.renderfx = RENDERFX_DEAD_PLAYER;
        dead_player.state.renderfx = RENDERFX_DEAD_PLAYER;
        assert!(
            !run_case(dead_player, Vec3::new(200.0, 0.0, 100.0), true),
            "RENDERFX_DEAD_PLAYER must not occlude glows"
        );
        let mut nonsolid_player = base_player.clone();
        nonsolid_player.state.solid = 0;
        assert!(
            !run_case(nonsolid_player, Vec3::new(200.0, 0.0, 100.0), true),
            "SOLID_NOT player must not occlude glows"
        );

        // 3. Ducking player hull (±18 Z): ray from eye (0,0,100) to (200,0,150) passes x=100 at
        //    z=125 (origin.z + 25 > origin.z + 18) -> NOT occluded when ducking, OCCLUDED standing.
        let mut ducking_player = base_player.clone();
        ducking_player.state.usehull = 1;
        ducking_player.state.mins = Vec3::new(-16.0, -16.0, -18.0);
        ducking_player.state.maxs = Vec3::new(16.0, 16.0, 18.0);
        assert!(
            run_case(ducking_player.clone(), Vec3::new(200.0, 0.0, 100.0), true),
            "ducking player still occludes ray at origin.z"
        );
        assert!(
            !run_case(ducking_player, Vec3::new(200.0, 0.0, 150.0), true),
            "ducking player must NOT occlude ray passing above z + 18 (z + 25)"
        );
        assert!(
            run_case(base_player, Vec3::new(200.0, 0.0, 150.0), true),
            "standing player (±36 Z) DOES occlude ray at z + 25"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gap_150_view_builder_player_shadow_uses_pelvis_bone_origin_and_tints_black() {
        use crate::render::scene::{ModelHandle, build_draw_lists};
        use cs_clientcore::hud::PlayerScore;
        use cs_clientcore::interp::EmitResult;
        use cs_clientcore::{ModelKind as CoreModelKind, PrecacheEntry};
        use cs_proto48::delta::GoldSrcEntityState;

        let vfs = match Vfs::discover(None, cs_vfs::VfsConfig::default()) {
            Ok(v) => v,
            Err(err) => {
                if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
                    panic!("CS16_REQUIRE_RETAIL=1 set but retail assets missing: {err}");
                }
                eprintln!("skipping retail pelvis shadow check (assets absent: {err})");
                return;
            }
        };
        let urban = cs_assets::mdl::StudioModel::load(&vfs, "models/player/urban/urban.mdl")
            .expect("retail models/player/urban/urban.mdl must load");
        let pelvis_idx = urban
            .pelvis_bone_index()
            .expect("urban.mdl must have Bip01 Pelvis bone");

        let mut precache = PrecacheTables::default();
        for (idx, name) in [
            (1u16, "maps/gap150_pelvis.bsp"),
            (2, "models/player/urban/urban.mdl"),
            (3, "sprites/shadow_circle.spr"),
        ] {
            precache.models.insert(
                idx,
                PrecacheEntry {
                    name: name.to_string(),
                    download_size: 0,
                    flags: 0,
                },
            );
        }

        let coll = gap150_151_flat_floor_collision();
        let mut builder = ViewBuilder::new();
        builder.set_world_context(Some(Arc::clone(&coll)), Some(vfs));

        let mut fx = ClientEffects::default();
        fx.hud.shadow_index = 3;
        fx.hud.players.insert(
            2,
            PlayerScore {
                team: "CT".into(),
                attrib: 0,
                ..Default::default()
            },
        );
        let player_origin = Vec3::new(100.0, 50.0, 36.0);
        let player = VisibleEntity {
            number: 2,
            kind: EntityKind::Player,
            model: CoreModelKind::Studio,
            modelindex: 2,
            origin: player_origin,
            angles: Vec3::new(0.0, 45.0, 0.0),
            frame: 0.0,
            sequence: 1, // idle1
            rendermode: 0,
            renderamt: 255,
            renderfx: 0,
            rendercolor: [255, 255, 255],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState {
                solid: 3,
                movetype: 3,
                framerate: 1.0,
                blending: [127, 127],
                controller: [127; 4],
                ..Default::default()
            },
        };
        let cvars = cs_clientcore::cvars::ClientCvars::new();
        let (frame, _) = builder.build_parts_with_cvars(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            None,
            Some(0),
            None,
            EmitResult {
                entities: vec![player],
                ..Default::default()
            },
            Vec::new(),
            Vec3::ZERO,
            &inputs(1.0),
            Some(&cvars),
        );
        assert_eq!(frame.scene.shadows.len(), 1);
        let sh = frame.scene.shadows[0];
        assert_eq!(sh.sprite, Some(ModelHandle(3)));

        // Compute the expected world-space Bip01 Pelvis origin for the same rendered entity.
        let r = &frame.scene.entities[0];
        let seq = &urban.sequences[r.sequence as usize];
        let f = studio_frame(
            r.frame,
            r.animtime,
            r.framerate,
            frame.scene.time,
            seq.fps,
            seq.num_frames,
            (seq.flags & STUDIO_LOOPING) != 0,
        );
        let bones = urban.evaluate_bones_full(&cs_assets::mdl::BoneEvalParams {
            sequence: r.sequence as usize,
            frame: f,
            loop_anim: (seq.flags & STUDIO_LOOPING) != 0,
            blending: r.blending,
            controller: r.controllers,
            mouth: r.mouth,
            prev_sequence: None,
            gait: None,
        });
        let ent_mat = crate::render::scene::studio_matrix(r.origin, r.angles, r.scale, r.player);
        let pelvis_world = (ent_mat * bones[pelvis_idx]).w_axis.truncate();
        let expected = trace_retail_shadow(&coll, pelvis_world, 20.0, ModelHandle(3))
            .expect("pelvis shadow trace");
        let from_ent_origin = trace_retail_shadow(&coll, player_origin, 20.0, ModelHandle(3))
            .expect("entity origin shadow trace");
        assert!(
            (sh.origin - from_ent_origin.origin).length() > 0.5
                || (sh.radius - from_ent_origin.radius).abs() > 0.1,
            "pelvis trace ({:?}, r={}) must differ from raw entity origin ({:?}, r={}); pelvis_world={pelvis_world:?}",
            sh.origin,
            sh.radius,
            from_ent_origin.origin,
            from_ent_origin.radius,
        );
        assert!(
            (sh.origin - expected.origin).length() < 1e-3,
            "shadow origin {:?} must match Bip01 Pelvis trace {:?}",
            sh.origin,
            expected.origin
        );
        assert!(
            (sh.radius - expected.radius).abs() < 1e-3,
            "shadow radius {} must match Bip01 Pelvis trace {}",
            sh.radius,
            expected.radius
        );

        let lists = build_draw_lists(&frame.scene, builder.models());
        assert_eq!(lists.sprites.len(), 1);
        assert_eq!(lists.sprites[0].color, [0.0; 3]);
        assert_eq!(lists.sprites[0].blend, 1.0);
        assert_eq!(lists.sprites[0].mode, EntRenderMode::TransAlpha);
    }
}

#[cfg(test)]
mod gap_141_conveyor_tests {
    use super::{PlayerGaitState, conveyor_scroll_speed, studio_estimate_gait};
    use glam::Vec3;

    #[test]
    fn gap_109_gait_estimation_cvar_switches_between_origin_delta_and_velocity() {
        let mut on = PlayerGaitState::new(Vec3::ZERO, 0.0, 0.0, 1);
        studio_estimate_gait(&mut on, Vec3::new(10.0, 0.0, 0.0), 0.0, 0.05);
        assert!(on.gait_movement > 9.0, "origin delta drives movement");

        let mut off = PlayerGaitState::new(Vec3::ZERO, 0.0, 0.0, 1);
        off.estimate_from_origin = false;
        studio_estimate_gait(&mut off, Vec3::new(10.0, 0.0, 0.0), 0.0, 0.05);
        assert_eq!(
            off.gait_movement, 0.0,
            "cl_gaitestimation 0 ignores origin deltas"
        );
        off.entity_velocity = Vec3::new(200.0, 0.0, 50.0);
        studio_estimate_gait(&mut off, Vec3::new(20.0, 0.0, 0.0), 0.0, 0.05);
        assert!((off.gait_movement - 10.0).abs() < 1e-4);
    }

    #[test]
    fn gap_149_cl_gaitestimation_defaults_on_and_switches_the_gait_source() {
        // Retail `hw.dll` registers `cl_gaitestimation` "1" (no flags).
        assert_eq!(
            cs_cvar::CVarRegistry::new_with_defaults().get_f32("cl_gaitestimation"),
            1.0
        );
        let mut client = cs_clientcore::ClientCvars::new();
        assert_eq!(client.float("cl_gaitestimation"), 1.0);
        client.set("cl_gaitestimation", "0");
        assert_eq!(client.float("cl_gaitestimation"), 0.0);

        // The flag the view builder derives from it picks origin deltas or server velocity.
        let step = |estimate: bool| {
            let mut gait = PlayerGaitState::new(Vec3::ZERO, 0.0, 0.0, 1);
            gait.estimate_from_origin = estimate;
            gait.entity_velocity = Vec3::new(0.0, 100.0, 0.0);
            studio_estimate_gait(&mut gait, Vec3::new(8.0, 0.0, 0.0), 0.0, 0.05);
            gait.gait_movement
        };
        assert!(step(true) > 7.0, "origin delta: {}", step(true));
        assert!(
            (step(false) - 5.0).abs() < 1e-3,
            "velocity * dt: {}",
            step(false)
        );
    }

    #[test]
    fn gap_141_conveyor_rendercolor_decodes_signed_speed() {
        assert_eq!(conveyor_scroll_speed([0, 0x07, 0x80]), 120.0);
        assert_eq!(conveyor_scroll_speed([1, 0x07, 0x80]), -120.0);
        assert_eq!(conveyor_scroll_speed([0, 0, 0]), 0.0);
        assert_eq!(conveyor_scroll_speed([0, 0, 8]), 0.5);
    }
}

#[cfg(test)]
mod gap_152_view_tests {
    use super::*;
    use crate::render::fx_renderer::FxTex;
    use cs_proto48::tempent::{BeamParams, TempEffect};

    fn beam_params() -> BeamParams {
        BeamParams {
            sprite: 7,
            start_frame: 0,
            frame_rate: 0,
            life: 10,
            width: 20,
            noise: 0,
            color: [255, 128, 0],
            brightness: 200,
            speed: 10,
        }
    }

    #[test]
    fn gap_152_te_beampoints_and_te_tracer_are_emitted_once_and_textured() {
        let mut vb = ViewBuilder::new();
        let ctx = BeamPointCtx {
            positions: &[],
            scene_entities: &[],
            local: None,
            eye: Vec3::ZERO,
            entity_time: 1.0,
        };
        vb.spawn_beam_effect(
            &ctx,
            1.0,
            &TempEffect::BeamPoints {
                start: Vec3::ZERO,
                end: Vec3::new(200.0, 0.0, 0.0),
                beam: beam_params(),
            },
        );
        let mut out = Vec::new();
        vb.beam_sys.emit_fx(1.0, &mut out);
        // One straight beam: one ribbon, textured with the message's sprite, additive, 2 units
        // wide (`width 20` tenths), no second untextured copy.
        assert_eq!(out.len(), 1, "TE_BEAMPOINTS must be drawn exactly once");
        assert_eq!(out[0].tex, FxTex::Model(7));
        assert!(out[0].additive);
        assert!((out[0].width - 2.0).abs() < 1e-6);
        assert!((out[0].color[3] - 200.0 / 255.0).abs() < 1e-6);

        vb.beam_sys.clear();
        vb.spawn_beam_effect(
            &ctx,
            1.0,
            &TempEffect::Tracer {
                start: Vec3::ZERO,
                end: Vec3::new(1000.0, 0.0, 0.0),
            },
        );
        out.clear();
        vb.beam_sys.emit_fx(1.0, &mut out);
        assert_eq!(out.len(), 1, "TE_TRACER must be drawn exactly once");
        assert_eq!(out[0].tex, FxTex::Dot);
    }
}
