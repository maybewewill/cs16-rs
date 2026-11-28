//! Top-level wgpu renderer coordinating BSP world, Skybox, the entities of the scene API (brush
//! models, studio models, sprites), flat 3D FX (beams, glows), the depth-cleared first-person
//! view model, and the VGUI2/HUD overlay.

pub mod beam_geom;
pub mod bsp_renderer;
pub mod decal_renderer;
pub mod elights;
pub mod fog;
pub mod fsr;
pub mod fx_renderer;
pub mod gamma;
pub mod lighting;
pub mod mdl_renderer;
pub mod particles;
pub mod rtx;
pub mod scene;
pub mod screen_fade;
pub mod skybox;
pub mod sprite_renderer;

/// Process-wide serializer for headless wgpu/Vulkan/DX12 device creation and teardown in tests.
/// Windows Vulkan/DX12 ICD drivers can fault (`0xc0000005`) when multiple test threads concurrently
/// create and destroy independent `wgpu::Instance`/`wgpu::Device` handles in the same process.
#[doc(hidden)]
pub fn headless_gpu_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

use std::collections::HashMap;
use std::path::Path;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

use cs_assets::bsp::{BspDlight, BspMap};
use cs_assets::gamma::GoldSrcGammaConfig;
use cs_assets::materials::MaterialTable;
use cs_assets::scheme::SkyboxTextures;
use cs_clientcore::hud::CustomDecalInfo;
use cs_clientcore::tempents::DynamicLight;
use cs_cvar::CVarRegistry;
use cs_pm::collision::WorldCollision;
use cs_vfs::Vfs;
use egui_wgpu::ScreenDescriptor;
use glam::Vec3;
use tracing::info;
#[cfg(not(target_arch = "wasm32"))]
use winit::window::Window;

use crate::camera::Camera;
use crate::render::bsp_renderer::{
    BspDrawParams, BspRenderStats, BspRenderer, PreparedBrushEntity, WorldPassKind,
};
use crate::render::decal_renderer::{DecalRenderer, DecalSpawn};
use crate::render::fsr::{FsrConfig, FsrQuality, FsrRenderer};
use crate::render::fx_renderer::{FxBeam, FxDrawParams, FxPoint, FxRenderer};
use crate::render::lighting::{GpuLightsUniform, TextureFilterMode, TextureUploadConfig};
use crate::render::mdl_renderer::{DEFAULT_SKY_VEC, MdlPassParams, MdlRenderer, StudioInstance};
use crate::render::rtx::{RtxConfig, RtxFrameParams, RtxRenderer};
use crate::render::scene::{
    DrawLists, FxFadeTracker, ModelKind, ModelRegistry, SceneFrame, StudioDraw,
    build_draw_lists_tracked,
};
use crate::render::skybox::SkyboxRenderer;
use crate::render::sprite_renderer::{SpritePassParams, SpriteRenderer};

/// Alias for [`Renderer`] matching the `SceneRenderer::prewarm_assets` API surface.
pub type SceneRenderer = Renderer;

/// Summary counts returned by [`Renderer::prewarm_assets`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PrewarmReport {
    pub models_loaded: usize,
    pub sprites_loaded: usize,
    pub decals_loaded: usize,
}

/// Standard GoldSrc `decals.wad` impact/blood/scorch decals pre-warmed at map load.
pub const DEFAULT_PREWARM_DECALS: &[&str] = &[
    "{shot1",
    "{shot2",
    "{shot3",
    "{shot4",
    "{shot5",
    "{bigshot1",
    "{bigshot2",
    "{bigshot3",
    "{bigshot4",
    "{bigshot5",
    "{bproof1",
    "{scorch1",
    "{scorch2",
    "{scorch3",
    "{blood1",
    "{blood2",
    "{blood3",
    "{blood4",
    "{blood5",
    "{blood6",
    "{break1",
    "{break2",
    "{break3",
];

/// Standard combat sprites pre-warmed at map load so first-shot flashes/blood/smoke never stall.
pub const DEFAULT_PREWARM_SPRITES: &[&str] = &[
    "sprites/muzzleflash1.spr",
    "sprites/muzzleflash2.spr",
    "sprites/muzzleflash3.spr",
    "sprites/muzzleflash4.spr",
    "sprites/wall_puff1.spr",
    "sprites/wall_puff2.spr",
    "sprites/wall_puff3.spr",
    "sprites/wall_puff4.spr",
    "sprites/black_smoke1.spr",
    "sprites/black_smoke2.spr",
    "sprites/black_smoke3.spr",
    "sprites/black_smoke4.spr",
    "sprites/gas_puff_01.spr",
    "sprites/smokepuff.spr",
    "sprites/blood.spr",
    "sprites/bloodspray.spr",
    "sprites/fexplo.spr",
    "sprites/eexplo.spr",
    "sprites/wsplash3.spr",
    "sprites/steam1.spr",
    "sprites/zerogxplode.spr",
];

/// Common player, shell-casing, gib, and grenade models pre-warmed at map load.
pub const DEFAULT_PREWARM_MDLS: &[&str] = &[
    "models/player/urban/urban.mdl",
    "models/player/gsg9/gsg9.mdl",
    "models/player/sas/sas.mdl",
    "models/player/gign/gign.mdl",
    "models/player/terror/terror.mdl",
    "models/player/leet/leet.mdl",
    "models/player/arctic/arctic.mdl",
    "models/player/guerilla/guerilla.mdl",
    "models/pshell.mdl",
    "models/rshell.mdl",
    "models/rshell_big.mdl",
    "models/shotgunshell.mdl",
    "models/hgibs.mdl",
    "models/glassgibs.mdl",
    "models/woodgibs.mdl",
    "models/metalplategibs.mdl",
    "models/w_hegrenade.mdl",
    "models/w_flashbang.mdl",
    "models/w_smokegrenade.mdl",
    "models/w_c4.mdl",
];

fn extract_map_wave_height(map: &BspMap) -> f32 {
    for ent in &map.entities {
        let is_world = ent
            .get("classname")
            .is_some_and(|c| c.eq_ignore_ascii_case("worldspawn"));
        if !is_world {
            continue;
        }
        for (k, v) in &ent.properties {
            if k.eq_ignore_ascii_case("waveheight")
                && let Ok(h) = v.trim().parse::<f32>()
                && h.is_finite()
                && h > 0.0
            {
                return h;
            }
        }
    }
    0.0
}

fn extract_map_sky_lighting(map: &BspMap) -> (Vec3, Option<[f32; 3]>) {
    for ent in &map.entities {
        let is_sun = ent
            .get("classname")
            .is_some_and(|c| c.eq_ignore_ascii_case("light_environment"));
        if !is_sun {
            continue;
        }
        let mut pitch_deg: f32 = 0.0;
        let mut yaw_deg: f32 = 0.0;
        let mut explicit_pitch: Option<f32> = None;
        let mut color: Option<[f32; 3]> = None;

        for (k, v) in &ent.properties {
            if k.eq_ignore_ascii_case("angles") {
                let mut it = v.split_whitespace().filter_map(|s| s.parse::<f32>().ok());
                if let Some(p) = it.next() {
                    pitch_deg = p;
                }
                if let Some(y) = it.next() {
                    yaw_deg = y;
                }
            } else if k.eq_ignore_ascii_case("angle") {
                if let Ok(y) = v.trim().parse::<f32>() {
                    yaw_deg = y;
                }
            } else if k.eq_ignore_ascii_case("pitch") {
                if let Ok(p) = v.trim().parse::<f32>() {
                    explicit_pitch = Some(p);
                }
            } else if k.eq_ignore_ascii_case("_light") {
                let vals: Vec<f32> = v
                    .split_whitespace()
                    .filter_map(|s| s.parse::<f32>().ok())
                    .collect();
                if vals.len() >= 3 {
                    color = Some([
                        vals[0].clamp(0.0, 255.0),
                        vals[1].clamp(0.0, 255.0),
                        vals[2].clamp(0.0, 255.0),
                    ]);
                }
            }
        }

        // In Hammer `light_environment`, explicit `pitch` uses negative = downward (e.g. -60),
        // whereas GoldSrc `angles` pitch uses positive = downward (`AngleVectors` forward.z = -sin(p)).
        let goldsrc_pitch = explicit_pitch.map(|p| -p).unwrap_or(pitch_deg);
        let (sp, cp) = goldsrc_pitch.to_radians().sin_cos();
        let (sy, cy) = yaw_deg.to_radians().sin_cos();
        let dir = Vec3::new(cp * cy, cp * sy, -sp).normalize_or(DEFAULT_SKY_VEC);
        return (dir, color);
    }
    (DEFAULT_SKY_VEC, None)
}

pub struct RenderSettings<'a> {
    pub gamma: f32,
    pub texgamma: f32,
    pub lightgamma: f32,
    pub brightness: f32,
    pub gl_overbright: bool,
    pub direct: f32,
    pub gl_picmip: i32,
    pub gl_max_size: u32,
    pub gl_round_down: i32,
    pub fov_deg: f32,
    pub viewmodel_fov: f32,
    /// `gl_widescreen_yfov`: `true` = Hor+ (`4:3` vertical FOV preserved, Build 10210 default),
    /// `false` = classic Vert- (horizontal FOV fixed).
    pub gl_widescreen_yfov: bool,
    pub aspect_mode: &'a str,
    pub texture_mode: TextureFilterMode,
    pub anisotropy: u16,
    pub msaa_samples: u32,
    pub software_mode: bool,
    pub r_vis: bool,
    pub r_decals: usize,
    pub wave_height: f32,
    pub debug_mode: f32,
    pub time_sec: f32,
    pub fog: Option<([f32; 3], f32)>,
}

impl Default for RenderSettings<'static> {
    fn default() -> Self {
        Self {
            gamma: 2.5,
            texgamma: 2.0,
            lightgamma: 2.5,
            brightness: 0.0,
            gl_overbright: false,
            direct: 0.9,
            gl_picmip: 0,
            gl_max_size: 512,
            gl_round_down: 3,
            fov_deg: 90.0,
            viewmodel_fov: 90.0,
            gl_widescreen_yfov: true,
            aspect_mode: "widescreen",
            texture_mode: TextureFilterMode::LinearMipmapLinear,
            anisotropy: 1,
            msaa_samples: 1,
            software_mode: false,
            r_vis: true,
            r_decals: 1024,
            wave_height: 0.0,
            debug_mode: 0.0,
            time_sec: 0.0,
            fog: None,
        }
    }
}

/// One step of the main 3D scene pass, in the order [`SCENE_PASS_ORDER`] runs them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScenePass {
    /// Skybox cube: paints the whole background before anything else.
    Skybox,
    /// Depth-only `sky` faces: geometry behind a sky roof fails the depth test (GAP-136).
    SkyDepthMask,
    /// World surfaces that are opaque / alpha-tested.
    WorldOpaque,
    WorldDecals,
    SolidBrushEntities,
    /// Planar shadows and the opaque studio models.
    OpaqueStudio,
    /// World water / additive / blended surfaces: after the opaque models and the sky so a
    /// wading player is seen through the surface rather than painted over by it (GAP-136).
    WorldTranslucent,
    Fx,
    TransBrushEntities,
    TransStudio,
    Sprites,
    XrayStudio,
}

/// Draw order of the main 3D scene pass.
pub const SCENE_PASS_ORDER: [ScenePass; 12] = [
    ScenePass::Skybox,
    ScenePass::SkyDepthMask,
    ScenePass::WorldOpaque,
    ScenePass::WorldDecals,
    ScenePass::SolidBrushEntities,
    ScenePass::OpaqueStudio,
    ScenePass::WorldTranslucent,
    ScenePass::Fx,
    ScenePass::TransBrushEntities,
    ScenePass::TransStudio,
    ScenePass::Sprites,
    ScenePass::XrayStudio,
];

const MAX_BSP_DLIGHTS: usize = 32;

fn lights_to_bsp_dlights(lights: &GpuLightsUniform) -> ([BspDlight; MAX_BSP_DLIGHTS], usize) {
    let mut buf: [BspDlight; MAX_BSP_DLIGHTS] = std::array::from_fn(|_| BspDlight {
        origin: Vec3::ZERO,
        radius: 0.0,
        minlight: 0.0,
        color: [0, 0, 0],
    });
    let nd = (lights.counts[0] as usize)
        .min(lights.dlight_pos_rad.len())
        .min(MAX_BSP_DLIGHTS);
    for (i, slot) in buf.iter_mut().take(nd).enumerate() {
        let pr = lights.dlight_pos_rad[i];
        let c = lights.dlight_col[i];
        *slot = BspDlight {
            origin: Vec3::new(pr[0], pr[1], pr[2]),
            radius: pr[3],
            minlight: 0.0,
            color: [
                (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (c[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            ],
        };
    }
    (buf, nd)
}

/// A second world render into a picture-in-picture target (the retail spectator inset,
/// `V_CalcSpectatorRefdef` second pass): the 3D scene seen from `camera` at `width` x `height`.
#[derive(Debug, Clone)]
pub struct InsetRequest {
    pub camera: Camera,
    pub width: u32,
    pub height: u32,
}

/// Offscreen colour/depth(/MSAA) targets of the inset pass. The colour texture is registered with
/// egui so the HUD paints the finished inset (frame included) like any other image.
struct InsetTargets {
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    msaa_view: Option<wgpu::TextureView>,
    size: (u32, u32),
    samples: u32,
    egui_id: egui::TextureId,
}

/// What the shell hands the renderer next to the entity scene.
pub struct SceneDynamicData<'a> {
    pub vfs: Option<&'a Vfs>,
    /// The first-person view model, drawn in its own depth-cleared pass.
    pub viewmodel: Option<StudioInstance<'a>>,
    pub beams: &'a [FxBeam],
    pub points: &'a [FxPoint],
    pub decals: &'a [DecalSpawn],
    pub custom_decals: Option<&'a HashMap<u8, CustomDecalInfo>>,
    pub lightstyles: &'a [f32; 64],
    pub lights: GpuLightsUniform,
    pub elights: &'a [DynamicLight],
    /// Spectator inset: rendered into the inset target (see [`Renderer::ensure_inset_target`])
    /// before the main frame.
    pub inset: Option<InsetRequest>,
}

const DEFAULT_LIGHTSTYLES_EVAL: [f32; 64] = [1.0; 64];

impl<'a> Default for SceneDynamicData<'a> {
    fn default() -> Self {
        Self {
            vfs: None,
            viewmodel: None,
            beams: &[],
            points: &[],
            decals: &[],
            custom_decals: None,
            lightstyles: &DEFAULT_LIGHTSTYLES_EVAL,
            lights: GpuLightsUniform::default(),
            elights: &[],
            inset: None,
        }
    }
}

/// Lightweight per-frame GPU draw-call and CPU->GPU upload counters captured by
/// [`Renderer::render_frame`] (used by telemetry and `cargo xtask bench --gpu`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderFrameStats {
    pub draw_calls: usize,
    pub triangles: usize,
    pub bytes_uploaded: u64,
    pub bsp_draw_calls: usize,
    pub mdl_draw_calls: usize,
    pub sprite_draw_calls: usize,
    pub decal_draw_calls: usize,
    pub fx_draw_calls: usize,
    pub sky_draw_calls: usize,
}

pub struct Renderer {
    pub surface: Option<wgpu::Surface<'static>>,
    offscreen_tex: Option<wgpu::Texture>,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// Render configuration: `format` is the format every pipeline renders in (never sRGB).
    pub config: wgpu::SurfaceConfiguration,
    /// Format the surface itself is configured with (differs from `config.format` only on
    /// sRGB-only surfaces, see [`choose_surface_formats`]).
    surface_format: wgpu::TextureFormat,
    /// sRGB-only surface: frames render into `present_tex` and are copied (raw bytes) to it.
    present_via_copy: bool,
    present_tex: Option<wgpu::Texture>,
    supported_present_modes: Vec<wgpu::PresentMode>,
    depth_view: wgpu::TextureView,
    msaa_samples: u32,
    msaa_color_view: Option<wgpu::TextureView>,
    pub bsp: BspRenderer,
    pub skybox: SkyboxRenderer,
    pub decals: DecalRenderer,
    pub mdl_view: MdlRenderer,
    /// Studio entities of the scene API.
    mdl_scene: MdlRenderer,
    sprites: SpriteRenderer,
    /// Precache model table of the scene API.
    models: ModelRegistry,
    /// Entities of the scene API for the next frame; `None` draws the world alone.
    entity_scene: Option<SceneFrame>,
    fx_fade_tracker: FxFadeTracker,
    loaded_map: Option<BspMap>,
    world_collision: Option<WorldCollision>,
    map_wave_height: f32,
    /// World projection far plane (`gl_zmax` / `movevars.zmax`).
    z_far: f32,
    sky_vec: Vec3,
    sky_color: Option<[f32; 3]>,
    /// `r_glowshellfreq`.
    glow_shell_freq: f32,
    pub fx: FxRenderer,
    /// The engine `ScreenFade` quad (wgpu blend states), drawn before the HUD pass.
    screen_fade: screen_fade::ScreenFadeRenderer,
    pending_fade: Option<screen_fade::ScreenFadeDraw>,
    pub fsr: FsrRenderer,
    pub rtx: RtxRenderer,
    fsr_config: FsrConfig,
    rtx_config: RtxConfig,
    material_table: Option<MaterialTable>,
    last_render_dimensions: (u32, u32),
    pub egui_renderer: egui_wgpu::Renderer,
    pub adapter_name: String,
    pub backend_name: String,
    scratch_solid_brushes: Vec<PreparedBrushEntity>,
    scratch_trans_brushes: Vec<PreparedBrushEntity>,
    last_frame_stats: RenderFrameStats,
    inset: Option<InsetTargets>,
    last_frame_stats_inset: RenderFrameStats,
    last_inset_stats: Option<RenderFrameStats>,
    inset_frames: u64,
}

/// Selects WebGL2 downlevel limits on GL backends so browser WebGL2 fallback stays within caps.
pub fn required_limits_for_adapter(adapter: &wgpu::Adapter) -> wgpu::Limits {
    if adapter.get_info().backend == wgpu::Backend::Gl {
        wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits())
    } else {
        wgpu::Limits::default().using_resolution(adapter.limits())
    }
}

/// Selects the swapchain [`wgpu::PresentMode`] for `gl_vsync`:
/// - `gl_vsync 0`: prefers `Immediate` -> `Mailbox` -> `Fifo` (sub-ms classic scanout)
/// - `gl_vsync 1`: `Fifo`
pub fn select_present_mode(supported: &[wgpu::PresentMode], vsync: bool) -> wgpu::PresentMode {
    if vsync {
        wgpu::PresentMode::Fifo
    } else if supported.contains(&wgpu::PresentMode::Immediate) {
        wgpu::PresentMode::Immediate
    } else if supported.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else {
        wgpu::PresentMode::Fifo
    }
}

/// Selects `SurfaceConfiguration::desired_maximum_frame_latency` for `gl_lowlatency`:
/// `1` when enabled (`gl_lowlatency 1`), `2` when disabled (`gl_lowlatency 0`).
pub fn desired_frame_latency(low_latency: bool) -> u32 {
    if low_latency { 1 } else { 2 }
}

/// Parsed `r_refdll` backend preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendPreference {
    Auto,
    Vulkan,
    Dx12,
    Metal,
    Gl,
}

impl BackendPreference {
    /// Maps `r_refdll` (`auto`, `vulkan`, `dx12`, `metal`, `gl`) into a typed preference.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "vulkan" | "vk" => Self::Vulkan,
            "dx12" | "d3d12" | "direct3d12" => Self::Dx12,
            "metal" => Self::Metal,
            "gl" | "opengl" | "gles" => Self::Gl,
            _ => Self::Auto,
        }
    }

    /// Ordered backend masks to probe, each in its own isolated `wgpu::Instance`.
    ///
    /// `Auto` always tries `wgpu::Backends::PRIMARY` (Vulkan / DX12 / Metal, **without GL**) first
    /// and only constructs a separate `wgpu::Backends::GL` instance if every primary backend fails.
    pub fn attempt_order(self) -> &'static [wgpu::Backends] {
        match self {
            Self::Auto => {
                #[cfg(target_os = "windows")]
                {
                    &[
                        wgpu::Backends::PRIMARY,
                        wgpu::Backends::DX12,
                        wgpu::Backends::GL,
                    ]
                }
                #[cfg(not(target_os = "windows"))]
                {
                    &[wgpu::Backends::PRIMARY, wgpu::Backends::GL]
                }
            }
            Self::Vulkan => &[wgpu::Backends::VULKAN],
            Self::Dx12 => &[wgpu::Backends::DX12],
            Self::Metal => &[wgpu::Backends::METAL],
            Self::Gl => &[wgpu::Backends::GL],
        }
    }
}

impl Renderer {
    /// Initializes a desktop window renderer respecting `r_refdll` (`auto`, `vulkan`, `dx12`,
    /// `metal`, `gl`), passing the window display handle into `wgpu::InstanceDescriptor` and
    /// keeping `Backends::PRIMARY` strictly isolated from `Backends::GL` in `auto` mode.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    pub fn new_for_window(window: Arc<Window>, backend_cvar: &str) -> Result<Box<Self>, String> {
        let pref = BackendPreference::parse(backend_cvar);
        let size = window.inner_size();
        let width = size.width.max(1);
        let height = size.height.max(1);
        let mut last_err = String::from("no GPU backend attempted");
        for &backends in pref.attempt_order() {
            let mut desc =
                wgpu::InstanceDescriptor::new_with_display_handle(Box::new(Arc::clone(&window)));
            desc.backends = backends;
            let instance = wgpu::Instance::new(desc);
            let surface = match instance.create_surface(Arc::clone(&window)) {
                Ok(s) => s,
                Err(err) => {
                    last_err = format!("create wgpu surface ({backends:?}): {err}");
                    tracing::debug!(
                        ?backends,
                        %err,
                        "wgpu surface creation failed; trying next backend"
                    );
                    continue;
                }
            };
            match pollster::block_on(Self::new_from_surface_boxed(
                &instance, surface, width, height,
            )) {
                Ok(renderer) => return Ok(renderer),
                Err(err) => {
                    last_err = format!("initialize wgpu renderer ({backends:?}): {err}");
                    tracing::debug!(
                        ?backends,
                        %err,
                        "wgpu renderer initialization failed; trying next backend"
                    );
                }
            }
        }
        Err(last_err)
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    pub fn new(window: Arc<Window>) -> Self {
        *Self::new_for_window(window, "auto").expect("initialize native wgpu renderer")
    }

    /// Initializes the renderer asynchronously from any pre-created `wgpu::Surface` (desktop or canvas).
    pub async fn new_from_surface(
        instance: &wgpu::Instance,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<Self, String> {
        Self::new_from_surface_boxed(instance, surface, width, height)
            .await
            .map(|r| *r)
    }

    /// Heap-allocated variant of [`Self::new_from_surface`].
    pub async fn new_from_surface_boxed(
        instance: &wgpu::Instance,
        surface: wgpu::Surface<'static>,
        width: u32,
        height: u32,
    ) -> Result<Box<Self>, String> {
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|e| format!("find compatible GPU adapter: {e}"))?;

        let adapter_info = adapter.get_info();
        let backend_name = format!("{:?}", adapter_info.backend);
        info!(
            gpu = %adapter_info.name,
            backend = %backend_name,
            "Initialized wgpu adapter"
        );

        let limits = required_limits_for_adapter(&adapter);
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("cs16-device"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                ..Default::default()
            })
            .await
            .map_err(|e| format!("create wgpu device: {e}"))?;

        let caps = surface.get_capabilities(&adapter);
        let (surface_format, format) = choose_surface_formats(&caps.formats)?;
        let present_via_copy = surface_format != format;
        if present_via_copy && !caps.usages.contains(wgpu::TextureUsages::COPY_DST) {
            return Err(
                "the surface only offers sRGB formats and cannot be copied into".to_string(),
            );
        }

        let supported_present_modes = caps.present_modes;
        let present_mode = select_present_mode(&supported_present_modes, false);

        let surface_usage = if caps.usages.contains(wgpu::TextureUsages::COPY_DST) {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };

        let mut config = wgpu::SurfaceConfiguration {
            usage: surface_usage,
            format: surface_format,
            color_space: wgpu::SurfaceColorSpace::Auto,
            width: width.max(1),
            height: height.max(1),
            present_mode,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: desired_frame_latency(true),
        };
        surface.configure(&device, &config);
        // Every pipeline renders in the linear-named format; an sRGB-only surface is fed by a
        // raw copy from `present_tex` so the already gamma-encoded bytes are shown unchanged.
        config.format = format;

        let mut renderer = Self::finish_init(
            Some(surface),
            None,
            device,
            queue,
            config,
            supported_present_modes,
            adapter_info.name,
            backend_name,
            adapter_info.backend,
        )?;
        renderer.surface_format = surface_format;
        renderer.present_via_copy = present_via_copy;
        Ok(renderer)
    }

    /// The configuration the surface itself is (re)configured with.
    fn surface_configuration(&self) -> wgpu::SurfaceConfiguration {
        let mut cfg = self.config.clone();
        cfg.format = self.surface_format;
        cfg
    }

    /// Initializes a windowless offscreen wgpu renderer for `--headless` captures and tests.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    pub fn new_headless(width: u32, height: u32) -> Result<Self, String> {
        Self::new_headless_boxed(width, height).map(|r| *r)
    }

    /// Heap-allocated variant of [`Self::new_headless`], probing `Backends::PRIMARY` first and
    /// falling back to a separate `Backends::GL` instance only if every primary backend fails.
    #[cfg(not(target_arch = "wasm32"))]
    #[inline(never)]
    pub fn new_headless_boxed(width: u32, height: u32) -> Result<Box<Self>, String> {
        let mut last_err = String::from("no headless GPU backend attempted");
        for &backends in BackendPreference::Auto.attempt_order() {
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.backends = backends;
            let instance = wgpu::Instance::new(desc);
            let adapter =
                match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                })) {
                    Ok(a) => a,
                    Err(err) => {
                        last_err = format!("find headless GPU adapter ({backends:?}): {err}");
                        continue;
                    }
                };

            let adapter_info = adapter.get_info();
            let backend_name = format!("{:?}", adapter_info.backend);
            info!(
                gpu = %adapter_info.name,
                backend = %backend_name,
                "Initialized headless wgpu adapter"
            );

            let limits = required_limits_for_adapter(&adapter);
            let (device, queue) =
                match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("cs16-headless-device"),
                    required_features: wgpu::Features::empty(),
                    required_limits: limits,
                    ..Default::default()
                })) {
                    Ok(dq) => dq,
                    Err(err) => {
                        last_err = format!("create headless wgpu device ({backends:?}): {err}");
                        continue;
                    }
                };

            let format = wgpu::TextureFormat::Rgba8Unorm;
            let w = width.max(1);
            let h = height.max(1);
            let config = wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                format,
                color_space: wgpu::SurfaceColorSpace::Auto,
                width: w,
                height: h,
                present_mode: wgpu::PresentMode::Fifo,
                alpha_mode: wgpu::CompositeAlphaMode::Opaque,
                view_formats: vec![],
                desired_maximum_frame_latency: 1,
            };
            let offscreen = create_offscreen_color(&device, format, w, h);

            return Self::finish_init(
                None,
                Some(offscreen),
                device,
                queue,
                config,
                vec![wgpu::PresentMode::Fifo],
                adapter_info.name,
                backend_name,
                adapter_info.backend,
            );
        }
        Err(last_err)
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn finish_init(
        surface: Option<wgpu::Surface<'static>>,
        offscreen_tex: Option<wgpu::Texture>,
        device: wgpu::Device,
        queue: wgpu::Queue,
        config: wgpu::SurfaceConfiguration,
        supported_present_modes: Vec<wgpu::PresentMode>,
        adapter_name: String,
        backend_name: String,
        backend: wgpu::Backend,
    ) -> Result<Box<Self>, String> {
        let format = config.format;
        let config_format = config.format;
        let screen_fade = screen_fade::ScreenFadeRenderer::new(&device, format);
        let msaa_samples = 1;
        let depth_view = create_depth_view(&device, config.width, config.height, msaa_samples);
        let bsp = BspRenderer::new(&device, format);
        let skybox = SkyboxRenderer::new(&device, format);
        let decals = DecalRenderer::new(&device, format);
        let mdl_view = MdlRenderer::new(&device, format);
        let mdl_scene = MdlRenderer::new(&device, format);
        let sprites = SpriteRenderer::new(&device, format);
        let fx = FxRenderer::new(&device, &queue, format);
        let fsr = FsrRenderer::new(&device, format);
        let rtx = RtxRenderer::new(&device, &queue, backend, format);
        let egui_renderer = egui_wgpu::Renderer::new(
            &device,
            format,
            egui_wgpu::RendererOptions {
                depth_stencil_format: None,
                msaa_samples: 1,
                ..Default::default()
            },
        );
        let init_dims = (config.width, config.height);

        Ok(Box::new(Self {
            surface,
            offscreen_tex,
            device,
            queue,
            config,
            supported_present_modes,
            depth_view,
            msaa_samples,
            msaa_color_view: None,
            bsp,
            skybox,
            decals,
            mdl_view,
            mdl_scene,
            sprites,
            models: ModelRegistry::default(),
            entity_scene: None,
            fx_fade_tracker: FxFadeTracker::default(),
            surface_format: config_format,
            present_via_copy: false,
            present_tex: None,
            loaded_map: None,
            world_collision: None,
            map_wave_height: 0.0,
            z_far: crate::world_range::DEFAULT_Z_FAR,
            sky_vec: DEFAULT_SKY_VEC,
            sky_color: None,
            glow_shell_freq: 2.2,
            fx,
            screen_fade,
            pending_fade: None,
            fsr,
            rtx,
            fsr_config: FsrConfig::default(),
            rtx_config: RtxConfig::default(),
            material_table: None,
            last_render_dimensions: init_dims,
            egui_renderer,
            adapter_name,
            backend_name,
            scratch_solid_brushes: Vec::new(),
            scratch_trans_brushes: Vec::new(),
            last_frame_stats: RenderFrameStats::default(),
            inset: None,
            last_frame_stats_inset: RenderFrameStats::default(),
            last_inset_stats: None,
            inset_frames: 0,
        }))
    }

    /// Counters of the inset pass of the most recent [`Renderer::render_frame`] (`None` when that
    /// frame had no inset).
    pub fn last_inset_stats(&self) -> Option<RenderFrameStats> {
        self.last_inset_stats
    }

    /// Number of inset passes rendered since the renderer was created.
    pub fn inset_frames_rendered(&self) -> u64 {
        self.inset_frames
    }

    /// Makes sure the inset target is `width` x `height` pixels and returns the egui texture the HUD
    /// paints it with. Call before building the UI of a frame whose scene carries an
    /// [`InsetRequest`] of the same size; the id stays valid until the size changes.
    pub fn ensure_inset_target(&mut self, width: u32, height: u32) -> Option<egui::TextureId> {
        let size = (width.max(1), height.max(1));
        let samples = self.msaa_samples;
        if let Some(t) = &mut self.inset
            && t.size == size
        {
            if t.samples != samples {
                t.depth_view = create_depth_view(&self.device, size.0, size.1, samples);
                t.msaa_view = (samples > 1).then(|| {
                    create_msaa_color_view(
                        &self.device,
                        self.config.format,
                        size.0,
                        size.1,
                        samples,
                    )
                });
                t.samples = samples;
            }
            return Some(t.egui_id);
        }
        let color = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("cs16_spectator_inset_color"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.config.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let egui_id = match self.inset.take() {
            Some(old) => {
                self.egui_renderer.update_egui_texture_from_wgpu_texture(
                    &self.device,
                    &color_view,
                    wgpu::FilterMode::Linear,
                    old.egui_id,
                );
                old.egui_id
            }
            None => self.egui_renderer.register_native_texture(
                &self.device,
                &color_view,
                wgpu::FilterMode::Linear,
            ),
        };
        self.inset = Some(InsetTargets {
            color,
            color_view,
            depth_view: create_depth_view(&self.device, size.0, size.1, samples),
            msaa_view: (samples > 1).then(|| {
                create_msaa_color_view(&self.device, self.config.format, size.0, size.1, samples)
            }),
            size,
            samples,
            egui_id,
        });
        Some(egui_id)
    }

    /// Returns the draw-call and CPU->GPU upload counters captured during the most recent
    /// completed [`Renderer::render_frame`] call.
    pub fn last_frame_stats(&self) -> RenderFrameStats {
        self.last_frame_stats
    }

    fn ensure_msaa_targets(&mut self, samples: u32) {
        let target_samples = if samples >= 4 { 4 } else { 1 };
        if self.msaa_samples == target_samples
            && (target_samples == 1 || self.msaa_color_view.is_some())
        {
            return;
        }
        self.msaa_samples = target_samples;
        self.depth_view = create_depth_view(
            &self.device,
            self.config.width,
            self.config.height,
            target_samples,
        );
        self.msaa_color_view = if target_samples > 1 {
            Some(create_msaa_color_view(
                &self.device,
                self.config.format,
                self.config.width,
                self.config.height,
                target_samples,
            ))
        } else {
            None
        };
        self.bsp.rebuild_pipelines(&self.device, target_samples);
        self.skybox.rebuild_pipelines(&self.device, target_samples);
        self.decals.rebuild_pipelines(&self.device, target_samples);
        self.mdl_view
            .rebuild_pipelines(&self.device, target_samples);
        self.mdl_scene
            .rebuild_pipelines(&self.device, target_samples);
        self.sprites.rebuild_pipelines(&self.device, target_samples);
        self.fx.rebuild_pipelines(&self.device, target_samples);
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        if let Some(surface) = &self.surface {
            surface.configure(&self.device, &self.surface_configuration());
        } else {
            self.offscreen_tex = Some(create_offscreen_color(
                &self.device,
                self.config.format,
                width,
                height,
            ));
        }
        self.depth_view = create_depth_view(&self.device, width, height, self.msaa_samples);
        if self.msaa_samples > 1 {
            self.msaa_color_view = Some(create_msaa_color_view(
                &self.device,
                self.config.format,
                width,
                height,
                self.msaa_samples,
            ));
        }
    }

    /// Dynamically reconfigures the swapchain whenever `gl_vsync` or `gl_lowlatency` changes
    /// `PresentMode` or `desired_maximum_frame_latency`. Returns `true` when updated.
    pub fn sync_swapchain_latency(&mut self, vsync: bool, low_latency: bool) -> bool {
        let target_mode = select_present_mode(&self.supported_present_modes, vsync);
        let target_latency = desired_frame_latency(low_latency);
        if self.config.present_mode == target_mode
            && self.config.desired_maximum_frame_latency == target_latency
        {
            return false;
        }
        self.config.present_mode = target_mode;
        self.config.desired_maximum_frame_latency = target_latency;
        if let Some(surface) = &self.surface {
            surface.configure(&self.device, &self.surface_configuration());
            info!(
                present_mode = ?target_mode,
                desired_maximum_frame_latency = target_latency,
                gl_vsync = u8::from(vsync),
                gl_lowlatency = u8::from(low_latency),
                "Reconfigured swapchain latency controls"
            );
        }
        true
    }

    /// Binds the map's `<map>_detail.txt` detail textures (retail `r_detailtextures`).
    pub fn set_detail_textures(&mut self, details: &[cs_assets::detail::DetailTexture]) {
        self.bsp
            .set_detail_textures(&self.device, &self.queue, details);
    }

    /// `r_detailtextures` (gated by `r_detailtexturessupported` in the Options menu).
    pub fn set_detail_textures_enabled(&mut self, enabled: bool) {
        self.bsp.set_detail_enabled(enabled);
    }

    pub fn load_map(&mut self, map: &BspMap, sky: &SkyboxTextures) {
        self.bsp.upload_map(&self.device, &self.queue, map);
        self.skybox.upload_skybox(&self.device, &self.queue, sky);
        self.decals.clear();
        self.decals.set_map(map);
        self.fx_fade_tracker.clear();
        self.map_wave_height = extract_map_wave_height(map);
        let (sky_vec, sky_color) = extract_map_sky_lighting(map);
        self.sky_vec = sky_vec;
        self.sky_color = sky_color;
        self.loaded_map = Some(map.clone());
        self.world_collision = Some(WorldCollision::from_bsp(map));
        self.rtx.on_map_loaded(sky);
    }

    pub fn unload_map(&mut self) {
        self.bsp.clear_map();
        self.decals.clear();
        self.decals.clear_map();
        self.fx_fade_tracker.clear();
        self.map_wave_height = 0.0;
        self.sky_vec = DEFAULT_SKY_VEC;
        self.sky_color = None;
        self.loaded_map = None;
        self.world_collision = None;
        self.rtx.on_map_unloaded();
    }

    /// Configures AMD FidelityFX Super Resolution 1.0 (`r_fsr`, `r_fsr_quality`, `r_fsr_sharpness`).
    pub fn set_fsr_config(&mut self, config: FsrConfig) {
        self.fsr_config = config;
        if !config.enabled {
            self.fsr.release_targets();
        }
    }

    pub fn fsr_config(&self) -> FsrConfig {
        self.fsr_config
    }

    /// Configures real-time GPU BVH ray tracing (`r_rtx`, `r_rtx_shadows`, `r_rtx_reflections`, `r_rtx_gi`).
    pub fn set_rtx_config(&mut self, config: RtxConfig) {
        self.rtx_config = config;
        if !config.is_enabled() {
            self.rtx.release_screen_targets();
        }
    }

    pub fn rtx_config(&self) -> RtxConfig {
        self.rtx_config
    }

    /// Synchronizes both FSR 1.0 and RTX BVH settings directly from `CVarRegistry`.
    pub fn sync_modern_graphics(&mut self, cvars: &CVarRegistry) {
        let fsr_sharp = cvars.get_f32("r_fsr_sharpness");
        self.set_fsr_config(FsrConfig {
            enabled: cvars.get_bool("r_fsr"),
            quality: FsrQuality::from_cvar(cvars.get_i32("r_fsr_quality")),
            sharpness: if fsr_sharp.is_finite() {
                fsr_sharp.clamp(0.0, 2.0)
            } else {
                0.2
            },
        });
        self.set_rtx_config(RtxConfig {
            mode: cvars.get_i32("r_rtx").clamp(0, 2),
            shadows: cvars.get_bool("r_rtx_shadows"),
            reflections: cvars.get_bool("r_rtx_reflections"),
            gi: cvars.get_bool("r_rtx_gi"),
        });
    }

    /// Returns whether the active GPU adapter supports real-time BVH ray tracing (`r_rtx`).
    pub fn rtx_supported(&self) -> bool {
        self.rtx.is_supported()
    }

    /// Human-readable reason when [`Self::rtx_supported`] is `false` (for `Options -> Video` tooltip).
    pub fn rtx_unavailable_reason(&self) -> Option<&str> {
        self.rtx.unavailable_reason()
    }

    /// Actual internal 3D scene resolution rendered during the most recent frame
    /// (equals scaled FSR resolution when `r_fsr 1`, or native display size when `r_fsr 0`).
    pub fn last_render_dimensions(&self) -> (u32, u32) {
        self.last_render_dimensions
    }

    /// Duration (in milliseconds) of the most recent SAH BVH build.
    pub fn last_rtx_bvh_build_ms(&self) -> f32 {
        self.rtx.last_build_ms()
    }

    /// `(node_count, tri_count, max_depth, water_tri_count, glossy_tri_count)` of the uploaded BVH.
    pub fn rtx_bvh_stats(&self) -> Option<(u32, u32, usize, usize, usize)> {
        self.rtx.bvh_stats()
    }

    /// Lazily builds and uploads the RTX SAH BVH for the currently loaded map (also runs
    /// automatically on the first rendered frame with `r_rtx > 0`).
    pub fn ensure_rtx_bvh_built(&mut self, vfs: Option<&Vfs>) -> bool {
        if !self.rtx.is_supported() {
            return false;
        }
        let Some(ref map) = self.loaded_map else {
            return false;
        };
        if self.material_table.is_none()
            && let Some(v) = vfs
        {
            self.material_table = Some(MaterialTable::load(v));
        }
        let default_mats = MaterialTable::default();
        let mats = self.material_table.as_ref().unwrap_or(&default_mats);
        let lm_view = self.bsp.lightmap_texture_view();
        self.rtx
            .ensure_scene_uploaded(&self.device, &self.queue, map, lm_view.as_ref(), mats)
    }

    /// Reads back the headless offscreen color target as tightly packed RGBA8 pixels
    /// `(width, height, rgba_bytes)` for GPU parity & visual-diff verification tests.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn readback_offscreen_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        let tex = self.offscreen_tex.as_ref()?;
        self.readback_texture_rgba(tex, self.config.width.max(1), self.config.height.max(1))
    }

    /// RGBA readback of the spectator inset target (`None` before the first inset pass).
    pub fn readback_inset_rgba(&self) -> Option<(u32, u32, Vec<u8>)> {
        let t = self.inset.as_ref()?;
        self.readback_texture_rgba(&t.color, t.size.0, t.size.1)
    }

    fn readback_texture_rgba(
        &self,
        tex: &wgpu::Texture,
        w: u32,
        h: u32,
    ) -> Option<(u32, u32, Vec<u8>)> {
        let unpadded_bpr = w * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cs16_readback_staging"),
            size: (padded_bpr as u64) * (h as u64),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("cs16_readback_encoder"),
            });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(Some(enc.finish()));
        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().ok()?.ok()?;
        let mapped = slice.get_mapped_range().ok()?;
        let is_bgra = matches!(
            self.config.format,
            wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
        );
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let row_start = (y * padded_bpr) as usize;
            let row = &mapped[row_start..row_start + (w * 4) as usize];
            for px in row.as_chunks::<4>().0 {
                if is_bgra {
                    rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
                } else {
                    rgba.extend_from_slice(px);
                }
            }
        }
        drop(mapped);
        staging.unmap();
        Some((w, h, rgba))
    }

    /// Override map-level `WaveHeight` (e.g. from `worldspawn` or server `sv_wateramp`).
    pub fn set_wave_height(&mut self, wave_height: f32) {
        self.map_wave_height = if wave_height.is_finite() {
            wave_height.max(0.0)
        } else {
            0.0
        };
    }

    /// Sets the world projection far plane (retail `movevars.zmax`, mirrored in `gl_zmax`).
    pub fn set_z_far(&mut self, z_far: f32) {
        self.z_far = crate::world_range::z_far_from_cvar(z_far);
    }

    /// Current world projection far plane.
    pub fn z_far(&self) -> f32 {
        self.z_far
    }

    /// Map-level `WaveHeight` parsed from `worldspawn` (or overridden via [`Self::set_wave_height`]).
    pub fn map_wave_height(&self) -> f32 {
        self.map_wave_height
    }

    /// Compute a scenic camera overlooking the largest water surface in the currently loaded BSP
    /// (used by `--ui aztec:water` headless visual-parity captures).
    pub fn first_water_camera_view(&self) -> Option<Camera> {
        let map = self.loaded_map.as_ref()?;
        let mut best_center = None;
        let mut best_area = 0.0f32;
        for batch in &map.batches {
            let first = batch.first_index as usize;
            let end = first
                .saturating_add(batch.index_count as usize)
                .min(map.render_indices.len());
            let mut idx = first;
            while idx + 2 < end {
                let v0 = map.render_vertices[map.render_indices[idx] as usize];
                let v1 = map.render_vertices[map.render_indices[idx + 1] as usize];
                let v2 = map.render_vertices[map.render_indices[idx + 2] as usize];
                idx += 3;
                if (v0.flags & cs_assets::bsp::SURF_FLAG_WATER) == 0 {
                    continue;
                }
                let p0 = Vec3::from_array(v0.position);
                let p1 = Vec3::from_array(v1.position);
                let p2 = Vec3::from_array(v2.position);
                let area = (p1 - p0).cross(p2 - p0).length() * 0.5;
                if area > best_area {
                    best_area = area;
                    best_center = Some((p0 + p1 + p2) / 3.0);
                }
            }
        }
        let wc = best_center?;
        let cam_pos = wc + Vec3::new(-140.0, -90.0, 95.0);
        let dir = (wc - cam_pos).normalize();
        Some(Camera {
            position: cam_pos,
            yaw_deg: dir.y.atan2(dir.x).to_degrees(),
            pitch_deg: (-dir.z).asin().to_degrees().clamp(-60.0, 60.0),
            roll_deg: 0.0,
        })
    }

    /// Set sun lighting vector (`sv_skyvec`) and optional sun color (`sv_skycolor_r/g/b`, normalized 0..1)
    /// used by [`MdlRenderer`] when shading studio models.
    pub fn set_sky_lighting(&mut self, sky_vec: Vec3, sky_color: Option<[f32; 3]>) {
        self.sky_vec = sky_vec.normalize_or(DEFAULT_SKY_VEC);
        self.sky_color = sky_color;
    }

    /// `gl_alphamin`: alpha-test threshold of `kRenderTransAlpha` brush entities.
    pub fn set_gl_alphamin(&mut self, alpha_min: f32) {
        self.bsp.set_alpha_min(alpha_min);
    }

    /// `r_glowshellfreq`: how fast the glow-shell chrome origin circles the model.
    pub fn set_glow_shell_freq(&mut self, freq: f32) {
        self.glow_shell_freq = if freq.is_finite() { freq } else { 2.2 };
    }

    /// Current `(sky_vec, sky_color)` sun lighting configuration.
    pub fn sky_lighting(&self) -> (Vec3, Option<[f32; 3]>) {
        (self.sky_vec, self.sky_color)
    }

    /// Pre-upload `.mdl`, `.spr`, and `decals.wad` assets into GPU buffers/textures at map load so
    /// first-shot combat never stalls on disk I/O or buffer creation.
    pub fn prewarm_assets(
        &mut self,
        vfs: &Vfs,
        mdl_paths: &[&str],
        spr_paths: &[&str],
        decal_names: &[&str],
    ) -> PrewarmReport {
        let mut models_loaded = 0usize;
        for &path in mdl_paths {
            let is_vm = path
                .rsplit('/')
                .next()
                .is_some_and(|f| f.to_ascii_lowercase().starts_with("v_"));
            let loaded = if is_vm {
                self.mdl_view
                    .prewarm_models(&self.device, &self.queue, vfs, &[path])
            } else {
                self.mdl_scene
                    .prewarm_models(&self.device, &self.queue, vfs, &[path])
            };
            models_loaded += loaded;
        }
        let sprites_loaded =
            self.sprites
                .prewarm_sprites(&self.device, &self.queue, vfs, spr_paths);
        let decals_loaded = self
            .decals
            .prewarm_decals(&self.device, &self.queue, vfs, decal_names);
        PrewarmReport {
            models_loaded,
            sprites_loaded,
            decals_loaded,
        }
    }

    /// Sync gamma & texture-upload config before pre-warming assets at map load so uploaded
    /// textures match active video settings without re-uploading on the first rendered frame.
    pub fn prewarm_assets_with_config(
        &mut self,
        vfs: &Vfs,
        mdl_paths: &[&str],
        spr_paths: &[&str],
        decal_names: &[&str],
        gamma_cfg: GoldSrcGammaConfig,
        tex_cfg: TextureUploadConfig,
    ) -> PrewarmReport {
        self.mdl_view
            .sync_gamma_and_tex_cfg(&self.device, &self.queue, gamma_cfg, tex_cfg);
        self.mdl_scene
            .sync_gamma_and_tex_cfg(&self.device, &self.queue, gamma_cfg, tex_cfg);
        self.decals.sync_gamma(gamma_cfg, tex_cfg);
        self.prewarm_assets(vfs, mdl_paths, spr_paths, decal_names)
    }

    /// Convenience helper pre-warming the standard CS 1.6 combat models, sprites, and `decals.wad`
    /// decals (`{shot1..5`, `{bigshot1..5`, `{bproof1`, `{scorch1..3`, `{blood1..6`, `{break1..3`).
    pub fn prewarm_default_combat_assets(&mut self, vfs: &Vfs) -> PrewarmReport {
        self.prewarm_assets(
            vfs,
            DEFAULT_PREWARM_MDLS,
            DEFAULT_PREWARM_SPRITES,
            DEFAULT_PREWARM_DECALS,
        )
    }

    /// Evaluate the 4 world-space attachment points (`mstudioattachment_t`) of a cached viewmodel
    /// instance (e.g. for exact `5001`/`5011`/`5021`/`5031` muzzleflash placement).
    pub fn query_viewmodel_attachments(&self, inst: &StudioInstance<'_>) -> Option<[Vec3; 4]> {
        self.mdl_view.query_instance_attachments(inst)
    }

    /// Evaluate the 4 world-space attachment points (`mstudioattachment_t`) of a cached world/3rd-person
    /// studio model instance.
    pub fn query_scene_attachments(&self, inst: &StudioInstance<'_>) -> Option<[Vec3; 4]> {
        self.mdl_scene.query_instance_attachments(inst)
    }

    pub fn clear_model_caches(&mut self) {
        self.mdl_view.clear_cache();
        self.mdl_scene.clear_cache();
        self.sprites.clear_cache();
    }

    /// Install the precache model table (`modelindex` -> `*N` / `.mdl` / `.spr`) used to resolve
    /// scene entities. Call on every new map / precache list.
    pub fn set_model_registry(&mut self, models: ModelRegistry) {
        self.models = models;
    }

    /// Provide the entities of the next frame through the scene API. While a scene is set the
    /// world pass skips the BSP submodels (they are drawn as entities with their transform).
    /// `None` draws the world alone.
    /// The `ScreenFade` to draw this frame (`None` for none): a full-screen quad with the
    /// retail blend states, drawn after the 3D scene and before the HUD, so `hud_draw 0` cannot
    /// skip it.
    pub fn set_screen_fade(&mut self, fade: Option<screen_fade::ScreenFadeDraw>) {
        self.pending_fade = fade;
    }

    pub fn set_entity_scene(&mut self, scene: Option<SceneFrame>) {
        self.entity_scene = scene;
    }

    /// Reclaims the previously installed [`SceneFrame`] after rendering so callers reusing
    /// [`FrameView`](crate::view::FrameView) buffers preserve its `Vec` capacities across frames.
    pub fn take_entity_scene(&mut self) -> Option<SceneFrame> {
        self.entity_scene.take()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_frame(
        &mut self,
        camera: &Camera,
        settings: &RenderSettings<'_>,
        scene: &SceneDynamicData<'_>,
        egui_textures: egui::TexturesDelta,
        egui_jobs: &[egui::ClippedPrimitive],
        pixels_per_point: f32,
        screenshot_path: Option<&Path>,
    ) -> Option<BspRenderStats> {
        self.last_inset_stats = None;
        if let Some(req) = &scene.inset
            && self.ensure_inset_target(req.width, req.height).is_some()
        {
            // The inset is a complete world render of its own (own encoder and submit) so that
            // the per-frame GPU uniforms written for its camera cannot leak into the main view.
            let inset_scene = SceneDynamicData {
                vfs: scene.vfs,
                viewmodel: None,
                beams: scene.beams,
                points: scene.points,
                decals: &[],
                custom_decals: scene.custom_decals,
                lightstyles: scene.lightstyles,
                lights: scene.lights,
                elights: scene.elights,
                inset: None,
            };
            if self
                .render_frame_impl(
                    &req.camera,
                    settings,
                    &inset_scene,
                    egui::TexturesDelta::default(),
                    &[],
                    pixels_per_point,
                    None,
                    true,
                )
                .is_some()
            {
                self.inset_frames += 1;
                self.last_inset_stats = Some(self.last_frame_stats_inset);
            }
        }
        self.render_frame_impl(
            camera,
            settings,
            scene,
            egui_textures,
            egui_jobs,
            pixels_per_point,
            screenshot_path,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render_frame_impl(
        &mut self,
        camera: &Camera,
        settings: &RenderSettings<'_>,
        scene: &SceneDynamicData<'_>,
        mut egui_textures: egui::TexturesDelta,
        egui_jobs: &[egui::ClippedPrimitive],
        pixels_per_point: f32,
        screenshot_path: Option<&Path>,
        inset_pass: bool,
    ) -> Option<BspRenderStats> {
        for (id, deltas) in egui_textures.set.drain() {
            for delta in &deltas {
                self.egui_renderer
                    .update_texture(&self.device, &self.queue, id, delta);
            }
        }
        let textures_to_free: Vec<_> = egui_textures.free.drain().collect();

        let output = if inset_pass {
            None
        } else if let Some(surface) = &self.surface {
            match surface.get_current_texture() {
                wgpu::CurrentSurfaceTexture::Success(tex)
                | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => Some(tex),
                wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                    surface.configure(&self.device, &self.surface_configuration());
                    for id in &textures_to_free {
                        self.egui_renderer.free_texture(id);
                    }
                    return None;
                }
                wgpu::CurrentSurfaceTexture::Timeout
                | wgpu::CurrentSurfaceTexture::Occluded
                | wgpu::CurrentSurfaceTexture::Validation => {
                    for id in &textures_to_free {
                        self.egui_renderer.free_texture(id);
                    }
                    return None;
                }
            }
        } else {
            None
        };

        let capture_tex = if self.present_via_copy && output.is_some() {
            // sRGB-only surface: render into a persistent linear-format texture, copied below.
            let (w, h) = (self.config.width.max(1), self.config.height.max(1));
            let stale = self
                .present_tex
                .as_ref()
                .is_none_or(|t| t.width() != w || t.height() != h);
            if stale {
                self.present_tex = Some(create_offscreen_color(
                    &self.device,
                    self.config.format,
                    w,
                    h,
                ));
            }
            self.present_tex.clone()
        } else if cfg!(not(target_arch = "wasm32")) && output.is_some() {
            screenshot_path.map(|_| {
                create_offscreen_color(
                    &self.device,
                    self.config.format,
                    self.config.width.max(1),
                    self.config.height.max(1),
                )
            })
        } else {
            None
        };

        let view = if inset_pass {
            self.inset.as_ref()?.color_view.clone()
        } else if let Some(ref tex) = capture_tex {
            tex.create_view(&wgpu::TextureViewDescriptor::default())
        } else if let Some(ref out) = output {
            out.texture
                .create_view(&wgpu::TextureViewDescriptor::default())
        } else if let Some(ref off) = self.offscreen_tex {
            off.create_view(&wgpu::TextureViewDescriptor::default())
        } else {
            for id in &textures_to_free {
                self.egui_renderer.free_texture(id);
            }
            return None;
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("cs16_frame_encoder"),
            });

        let screen_desc = ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point,
        };
        let extra_cmds = if inset_pass {
            Vec::new()
        } else {
            self.egui_renderer.update_buffers(
                &self.device,
                &self.queue,
                &mut encoder,
                egui_jobs,
                &screen_desc,
            )
        };

        let use_fsr = !inset_pass && self.fsr_config.enabled;
        let want_rtx =
            self.rtx_config.is_enabled() && self.rtx.is_supported() && self.bsp.has_map();
        let use_rtx = if inset_pass {
            false
        } else if want_rtx {
            self.ensure_rtx_bvh_built(scene.vfs)
        } else {
            self.rtx.release_screen_targets();
            false
        };

        // When `r_rtx` is active, resolve 3D world to single-sampled color+depth for BVH depth reads;
        // when `r_rtx == 0`, honor `gl_msaa` identically to vanilla GoldSrc.
        // The inset must not flip the sample count the main pass (maybe `r_rtx`, single sampled) uses.
        let effective_msaa = if use_rtx || (inset_pass && want_rtx) {
            1
        } else {
            settings.msaa_samples
        };
        self.ensure_msaa_targets(effective_msaa);
        if inset_pass {
            let (iw, ih) = self.inset.as_ref().map_or((1, 1), |t| t.size);
            self.ensure_inset_target(iw, ih);
        }

        let (render_w, render_h) = if inset_pass {
            self.inset.as_ref().map_or((1, 1), |t| t.size)
        } else if use_fsr {
            self.fsr.ensure_targets(
                &self.device,
                self.config.width,
                self.config.height,
                self.fsr_config.quality,
                effective_msaa,
            )
        } else {
            self.fsr.release_targets();
            (self.config.width.max(1), self.config.height.max(1))
        };
        if !inset_pass {
            self.last_render_dimensions = (render_w, render_h);
        }

        if use_rtx {
            self.rtx
                .ensure_screen_targets(&self.device, render_w, render_h);
        }

        let (vx, vy, vw, vh) = if inset_pass {
            (0.0, 0.0, render_w as f32, render_h as f32)
        } else {
            compute_viewport(render_w as f32, render_h as f32, settings.aspect_mode)
        };

        // Reset per-frame upload counters before preparing this frame.
        let _ = self.bsp.take_upload_bytes();
        let _ = self.decals.take_upload_bytes();
        let _ = self.mdl_view.take_upload_bytes();
        let _ = self.mdl_scene.take_upload_bytes();
        let _ = self.sprites.take_upload_bytes();
        let _ = self.fx.take_upload_bytes();

        let mut prepared_viewmodel = None;
        self.scratch_solid_brushes.clear();
        self.scratch_trans_brushes.clear();
        let mut prepared_scene_studio = None;
        let mut prepared_sprites = None;

        let fade_tracker = if inset_pass {
            None
        } else {
            Some(&mut self.fx_fade_tracker)
        };
        let mut draw_lists: Option<DrawLists> = self
            .entity_scene
            .as_ref()
            .map(|frame| build_draw_lists_tracked(frame, &self.models, fade_tracker));
        self.bsp.set_skip_submodels(draw_lists.is_some());

        let filter_mode = settings.texture_mode;
        let aniso = settings.anisotropy.clamp(1, 16);
        self.bsp
            .set_texture_filter(&self.device, filter_mode, aniso);
        self.skybox.set_texture_filter(&self.device, filter_mode);
        self.decals.set_texture_filter(&self.device, filter_mode);
        self.mdl_view
            .set_texture_filter(&self.device, filter_mode, aniso);
        self.mdl_scene
            .set_texture_filter(&self.device, filter_mode, aniso);
        self.sprites.set_texture_filter(&self.device, filter_mode);

        let cam_fwd = camera.forward();
        let cam_right = camera.right();
        let cam_up = cam_right.cross(cam_fwd).normalize_or_zero();
        let default_sprays = HashMap::new();
        let custom_sprays = scene.custom_decals.unwrap_or(&default_sprays);

        let gamma_cfg = GoldSrcGammaConfig {
            gamma: settings.gamma,
            brightness: settings.brightness,
            texgamma: settings.texgamma,
            lightgamma: settings.lightgamma,
        }
        .validated();
        let tex_cfg = TextureUploadConfig {
            gl_round_down: settings.gl_round_down,
            gl_picmip: settings.gl_picmip,
            gl_max_size: settings.gl_max_size,
            apply_texgamma: true,
            alpha_weighted_mips: false,
        };
        let (bsp_dlight_buf, bsp_dlight_count) = lights_to_bsp_dlights(&scene.lights);
        let bsp_dlights = &bsp_dlight_buf[..bsp_dlight_count];

        let sample_light_at = |pos: Vec3| -> Vec3 {
            let mut rgb = self
                .loaded_map
                .as_ref()
                .map(|m| m.sample_light_point_styled(pos, scene.lightstyles))
                .unwrap_or(Vec3::ONE);
            for l in scene.elights {
                let r = l.radius.max(1.0);
                let dist = (l.origin - pos).length();
                if dist < r {
                    let atten = 1.0 - dist / r;
                    rgb += Vec3::new(
                        f32::from(l.color[0]) / 255.0,
                        f32::from(l.color[1]) / 255.0,
                        f32::from(l.color[2]) / 255.0,
                    ) * atten;
                }
            }
            rgb.clamp(Vec3::ZERO, Vec3::ONE)
        };

        if self.bsp.has_map() {
            self.bsp.sync_gamma_and_lighting(
                &self.device,
                &self.queue,
                scene.lightstyles,
                gamma_cfg,
                settings.gl_overbright,
                tex_cfg,
                bsp_dlights,
            );
            self.bsp
                .prepare_world_pvs(&self.device, &self.queue, camera.position, settings.r_vis);
            let proj = camera.proj_matrix_ex_yfov(
                vw,
                vh,
                settings.fov_deg,
                settings.aspect_mode,
                settings.gl_widescreen_yfov,
                crate::world_range::Z_NEAR,
                self.z_far,
            );
            let view_mat = camera.view_matrix();
            let view_proj = proj * view_mat;

            self.decals.sync_gamma(gamma_cfg, tex_cfg);
            let scene_entities = self.entity_scene.as_ref().map(|s| s.entities.as_slice());
            if let Some(vfs) = scene.vfs
                && !scene.decals.is_empty()
            {
                self.decals.spawn_decals_with_scene_lit(
                    &self.device,
                    &self.queue,
                    vfs,
                    self.loaded_map.as_ref(),
                    scene.decals,
                    settings.r_decals,
                    custom_sprays,
                    scene_entities,
                    Some(&self.models),
                    scene.lightstyles,
                );
            }
            self.decals.prepare_with_scene(
                &self.device,
                &self.queue,
                view_proj,
                camera.position,
                settings.gamma,
                settings.texgamma,
                settings.brightness,
                settings.software_mode,
                settings.fog,
                scene_entities,
                Some(&self.models),
            );

            let mut vm_muzzle_atts: Option<[Vec3; 4]> = None;
            if let (Some(vfs), Some(vm)) = (scene.vfs, scene.viewmodel.as_ref()) {
                let vm_proj = camera.viewmodel_proj_matrix_yfov(
                    vw,
                    vh,
                    settings.viewmodel_fov,
                    settings.aspect_mode,
                    settings.gl_widescreen_yfov,
                );
                let vm_vp = vm_proj * view_mat;
                let vm_inst = StudioInstance {
                    model_path: vm.model_path,
                    transform: vm.transform,
                    sequence: vm.sequence,
                    frame: vm.frame,
                    animtime: vm.animtime,
                    framerate: vm.framerate,
                    now: vm.now,
                    body: vm.body,
                    skin: vm.skin,
                    controllers: vm.controllers,
                    mouth: vm.mouth,
                    blending: vm.blending,
                    gait: vm.gait,
                    prev_sequence: vm.prev_sequence,
                    prev_seq_blending: vm.prev_seq_blending,
                    light_rgb: sample_light_at(camera.position),
                    rendermode: vm.rendermode,
                    renderfx: vm.renderfx,
                    rendercolor: vm.rendercolor,
                    renderamt: vm.renderamt,
                    blend: vm.blend,
                    flip_winding: vm.flip_winding,
                    attached_model: vm.attached_model,
                    xray_color: None,
                    entity_index: 0,
                };
                let vm_params = MdlPassParams {
                    view_proj: vm_vp,
                    camera_pos: camera.position,
                    cam_right,
                    cam_up,
                    gamma: settings.gamma,
                    texgamma: settings.texgamma,
                    lightgamma: settings.lightgamma,
                    brightness: settings.brightness,
                    direct: settings.direct,
                    gl_picmip: settings.gl_picmip,
                    gl_max_size: settings.gl_max_size,
                    gl_round_down: settings.gl_round_down,
                    software_mode: settings.software_mode,
                    fog: settings.fog,
                    lights: scene.lights,
                    // GoldSrc `R_StudioSetupLighting` minimum viewmodel ambient floor (`ambientlight >= 24`)
                    // so first-person guns stay legible in dark tunnels without flat fullbright shading.
                    min_ambient_light: 24.0,
                    sky_vec: self.sky_vec,
                    sky_color: self.sky_color,
                    glow_shell_freq: self.glow_shell_freq,
                };
                self.mdl_view.set_elights(scene.elights);
                prepared_viewmodel = Some(self.mdl_view.prepare_studio(
                    &self.device,
                    &self.queue,
                    vfs,
                    std::slice::from_ref(&vm_inst),
                    &vm_params,
                ));
                vm_muzzle_atts = self.query_viewmodel_attachments(&vm_inst);
            }

            if let (Some(lists), Some(_)) = (&draw_lists, &self.entity_scene) {
                self.bsp.prepare_entities_split_into(
                    &self.device,
                    &self.queue,
                    &lists.solid_brush,
                    &lists.trans_brush,
                    settings.time_sec,
                    &mut self.scratch_solid_brushes,
                    &mut self.scratch_trans_brushes,
                );
            }

            if let (Some(lists), Some(frame), Some(vfs)) =
                (&mut draw_lists, &self.entity_scene, scene.vfs)
            {
                let to_instance = |d: &StudioDraw| -> Option<(u16, StudioInstance<'_>)> {
                    let entry = self.models.get(d.model)?;
                    (entry.kind == ModelKind::Studio).then(|| {
                        (
                            d.entity_index,
                            StudioInstance {
                                model_path: entry.name.as_str(),
                                transform: d.matrix,
                                sequence: d.sequence,
                                frame: d.frame,
                                animtime: d.animtime,
                                framerate: d.framerate,
                                now: frame.time,
                                body: d.body,
                                skin: d.skin,
                                controllers: d.controllers,
                                mouth: d.mouth,
                                blending: d.blending,
                                gait: d.gait,
                                prev_sequence: d.prev_sequence,
                                prev_seq_blending: d.prev_seq_blending,
                                light_rgb: sample_light_at(d.origin),
                                rendermode: d.mode,
                                renderfx: d.renderfx,
                                rendercolor: d.rendercolor,
                                renderamt: d.renderamt,
                                blend: d.blend,
                                flip_winding: false,
                                attached_model: d
                                    .attached
                                    .and_then(|h| self.models.get(h))
                                    .map(|e| e.name.as_str()),
                                xray_color: d.xray_color,
                                entity_index: d.entity_index,
                            },
                        )
                    })
                };
                let mut studio_entity_ids: Vec<u16> = Vec::with_capacity(lists.studio.len());
                let mut studio: Vec<StudioInstance<'_>> = Vec::with_capacity(lists.studio.len());
                for d in &lists.studio {
                    if let Some((eid, inst)) = to_instance(d) {
                        studio_entity_ids.push(eid);
                        studio.push(inst);
                    }
                }
                let scene_params = MdlPassParams {
                    view_proj,
                    camera_pos: camera.position,
                    cam_right,
                    cam_up,
                    gamma: settings.gamma,
                    texgamma: settings.texgamma,
                    lightgamma: settings.lightgamma,
                    brightness: settings.brightness,
                    direct: settings.direct,
                    gl_picmip: settings.gl_picmip,
                    gl_max_size: settings.gl_max_size,
                    gl_round_down: settings.gl_round_down,
                    software_mode: settings.software_mode,
                    fog: settings.fog,
                    lights: scene.lights,
                    min_ambient_light: 0.0,
                    sky_vec: self.sky_vec,
                    sky_color: self.sky_color,
                    glow_shell_freq: self.glow_shell_freq,
                };
                if !studio.is_empty() {
                    self.mdl_scene.set_elights(scene.elights);
                    prepared_scene_studio = Some(self.mdl_scene.prepare_studio(
                        &self.device,
                        &self.queue,
                        vfs,
                        &studio,
                        &scene_params,
                    ));
                }
                self.mdl_scene.prepare_shadows(
                    &self.device,
                    &self.queue,
                    &frame.shadows,
                    &scene_params,
                );

                // Snap muzzleflash sprites (`5001..5031` viewmodel & 3P `EF_MUZZLEFLASH`) to
                // exact posed studio attachment barrel tips via `query_*_attachments`.
                for spr in &mut lists.sprites {
                    let Some((src_ent, att_idx)) = spr.attachment_anchor else {
                        continue;
                    };
                    let idx = usize::from(att_idx).min(3);
                    let pos = if src_ent == 0 {
                        vm_muzzle_atts.map(|atts| atts[idx])
                    } else {
                        studio_entity_ids
                            .iter()
                            .position(|&eid| eid == src_ent)
                            .and_then(|pos| studio.get(pos))
                            .and_then(|inst| self.mdl_scene.query_instance_attachments(inst))
                            .map(|atts| atts[idx])
                    };
                    if let Some(p) = pos
                        && p.is_finite()
                    {
                        spr.origin = p;
                    }
                }

                if !lists.sprites.is_empty() {
                    let spr_params = SpritePassParams {
                        view_proj,
                        gamma: settings.gamma,
                        texgamma: settings.texgamma,
                        brightness: settings.brightness,
                        software_mode: settings.software_mode,
                        fog: settings.fog,
                        time_sec: settings.time_sec,
                    };
                    prepared_sprites = Some(self.sprites.prepare_from_registry(
                        &self.device,
                        &self.queue,
                        vfs,
                        &lists.sprites,
                        &self.models,
                        &frame.view,
                        &spr_params,
                    ));
                }
            }

            let fx_params = FxDrawParams {
                view_proj,
                cam_pos: camera.position,
                cam_right,
                cam_up,
                gamma: settings.gamma,
                brightness: settings.brightness,
                software_mode: settings.software_mode,
                fog: settings.fog,
            };
            self.fx.prepare(
                &self.device,
                &self.queue,
                scene.vfs,
                &self.models,
                &fx_params,
                scene.beams,
                scene.points,
            );
        }

        // 2. Main 3D world pass: BSP + Decals + Solid MDLs + Skybox + FX + Translucent Brushes/MDLs/Sprites
        let mut stats = BspRenderStats {
            draw_calls: 0,
            triangles: 0,
        };
        let mut frame_stats = RenderFrameStats::default();
        let mut sky_upload_bytes = 0u64;
        let world_proj = camera.proj_matrix_ex_yfov(
            vw,
            vh,
            settings.fov_deg,
            settings.aspect_mode,
            settings.gl_widescreen_yfov,
            crate::world_range::Z_NEAR,
            self.z_far,
        );
        let world_view_proj = world_proj * camera.view_matrix();
        let world_sky_view_proj = world_proj * camera.sky_view_matrix();

        {
            let (world_color_view, world_resolve, world_depth_view) = if inset_pass
                && let Some(t) = &self.inset
            {
                match &t.msaa_view {
                    Some(msaa) => (msaa, Some(&view), &t.depth_view),
                    None => (&view, None, &t.depth_view),
                }
            } else if use_rtx && let Some((rtx_col, rtx_dep)) = self.rtx.scene_input_views() {
                (rtx_col, None, rtx_dep)
            } else if use_fsr && let Some((fsr_col, fsr_msaa, fsr_dep)) = self.fsr.scene_views() {
                match fsr_msaa {
                    Some(msaa) => (msaa, Some(fsr_col), fsr_dep),
                    None => (fsr_col, None, fsr_dep),
                }
            } else {
                match &self.msaa_color_view {
                    Some(msaa) => (msaa, Some(&view), &self.depth_view),
                    None => (&view, None, &self.depth_view),
                }
            };

            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_3d_world_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: world_color_view,
                    depth_slice: None,
                    resolve_target: world_resolve,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.05,
                            g: 0.06,
                            b: 0.05,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: world_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });

            if self.bsp.has_map() {
                pass.set_viewport(vx, vy, vw, vh, 0.0, 1.0);
                pass.set_scissor_rect(vx as u32, vy as u32, vw as u32, vh as u32);

                let bsp_params = BspDrawParams {
                    view_proj: world_view_proj,
                    camera_pos: camera.position,
                    gamma: settings.gamma,
                    texgamma: settings.texgamma,
                    lightgamma: settings.lightgamma,
                    brightness: settings.brightness,
                    gl_overbright: settings.gl_overbright,
                    gl_picmip: settings.gl_picmip,
                    gl_max_size: settings.gl_max_size,
                    gl_round_down: settings.gl_round_down,
                    software_mode: settings.software_mode,
                    time_sec: settings.time_sec,
                    debug_mode: settings.debug_mode,
                    // `settings.wave_height` is final: the caller already folded in `gl_wateramp`
                    // (kept in step with `movevars.wateramp`) and, offline, the map's `WaveHeight`.
                    wave_height: settings.wave_height,
                    fog: settings.fog,
                    r_vis: settings.r_vis,
                    lights: scene.lights,
                };
                for step in SCENE_PASS_ORDER {
                    match step {
                        ScenePass::Skybox => {
                            let (sky_calls, sky_bytes) = self.skybox.draw_counted(
                                &self.queue,
                                &mut pass,
                                world_sky_view_proj,
                                settings.gamma,
                                settings.texgamma,
                                settings.brightness,
                                settings.software_mode,
                                settings.fog,
                            );
                            frame_stats.sky_draw_calls += sky_calls;
                            sky_upload_bytes += sky_bytes;
                        }
                        ScenePass::SkyDepthMask => {
                            let s = self.bsp.draw_sky_mask(&self.queue, &mut pass, &bsp_params);
                            stats.draw_calls += s.draw_calls;
                            frame_stats.bsp_draw_calls += s.draw_calls;
                        }
                        ScenePass::WorldOpaque => {
                            let s = self.bsp.draw_world(
                                &self.queue,
                                &mut pass,
                                &bsp_params,
                                &[],
                                WorldPassKind::Opaque,
                            );
                            stats.draw_calls += s.draw_calls;
                            stats.triangles += s.triangles;
                            frame_stats.bsp_draw_calls += s.draw_calls;
                            frame_stats.triangles += s.triangles;
                        }
                        ScenePass::WorldDecals => {
                            frame_stats.decal_draw_calls +=
                                self.decals.draw_world_counted(&mut pass);
                        }
                        ScenePass::SolidBrushEntities => {
                            frame_stats.bsp_draw_calls += self.bsp.draw_entities_counted(
                                &mut pass,
                                &self.scratch_solid_brushes,
                                settings.time_sec,
                            );
                            frame_stats.decal_draw_calls +=
                                self.decals.draw_solid_entities_counted(&mut pass);
                        }
                        ScenePass::OpaqueStudio => {
                            frame_stats.mdl_draw_calls +=
                                self.mdl_scene.draw_shadows_counted(&mut pass);
                            if let Some(ref studio) = prepared_scene_studio {
                                frame_stats.mdl_draw_calls +=
                                    self.mdl_scene.draw_opaque_counted(&mut pass, studio);
                            }
                        }
                        ScenePass::WorldTranslucent => {
                            let s = self.bsp.draw_world(
                                &self.queue,
                                &mut pass,
                                &bsp_params,
                                &[],
                                WorldPassKind::Translucent,
                            );
                            stats.draw_calls += s.draw_calls;
                            stats.triangles += s.triangles;
                            frame_stats.bsp_draw_calls += s.draw_calls;
                            frame_stats.triangles += s.triangles;
                        }
                        ScenePass::Fx => {
                            frame_stats.fx_draw_calls += self.fx.draw_counted(&mut pass);
                        }
                        ScenePass::TransBrushEntities => {
                            frame_stats.bsp_draw_calls += self.bsp.draw_entities_counted(
                                &mut pass,
                                &self.scratch_trans_brushes,
                                settings.time_sec,
                            );
                            frame_stats.decal_draw_calls +=
                                self.decals.draw_trans_entities_counted(&mut pass);
                        }
                        ScenePass::TransStudio => {
                            if let Some(ref studio) = prepared_scene_studio {
                                frame_stats.mdl_draw_calls +=
                                    self.mdl_scene.draw_translucent_counted(&mut pass, studio);
                            }
                        }
                        ScenePass::Sprites => {
                            if let Some(ref spr) = prepared_sprites {
                                frame_stats.sprite_draw_calls +=
                                    self.sprites.draw_counted(&mut pass, spr);
                            }
                        }
                        ScenePass::XrayStudio => {
                            if let Some(ref studio) = prepared_scene_studio {
                                frame_stats.mdl_draw_calls +=
                                    self.mdl_scene.draw_xray_counted(&mut pass, studio);
                            }
                        }
                    }
                }
            }
        }

        // 2b. Optional real-time GPU BVH ray-tracing & edge-stopping à-trous denoising pass (`r_rtx > 0`).
        // Runs BEFORE Viewmodel & HUD so world depth is intact and viewmodel/HUD remain 100% crisp.
        if use_rtx {
            let mut hidden_models = [0u32; 4];
            if let (Some(lists), Some(map)) = (&draw_lists, &self.loaded_map) {
                let mut visible_mask = [0u32; 4];
                for d in lists.solid_brush.iter().chain(lists.trans_brush.iter()) {
                    let mid = d.submodel as usize;
                    if mid > 0 && mid < 128 {
                        visible_mask[mid >> 5] |= 1u32 << (mid & 31);
                    }
                }
                for batch in &map.batches {
                    let mid = batch.model_index;
                    if mid > 0 && mid < 128 {
                        let word = mid >> 5;
                        let bit = 1u32 << (mid & 31);
                        if (visible_mask[word] & bit) == 0 {
                            hidden_models[word] |= bit;
                        }
                    }
                }
            }
            let rtx_dst_view = if use_fsr && let Some((fsr_col, _, _)) = self.fsr.scene_views() {
                fsr_col
            } else {
                &view
            };
            let rtx_params = RtxFrameParams {
                inv_view_proj: world_view_proj.inverse(),
                camera_pos: camera.position,
                time_sec: settings.time_sec,
                sky_vec: self.sky_vec,
                sky_color: self.sky_color,
                gl_overbright: settings.gl_overbright,
                viewport: (vx, vy, vw, vh),
                lights: &scene.lights,
                hidden_models,
                config: self.rtx_config,
                z_far: self.z_far,
            };
            self.rtx
                .execute(&self.queue, &mut encoder, rtx_dst_view, &rtx_params);
        }

        // 3. Dedicated depth-cleared Viewmodel pass (weapons never clip through walls!)
        if let Some(ref vm_pass_data) = prepared_viewmodel {
            let (vm_color_view, vm_resolve, vm_depth_view) =
                if use_fsr && let Some((fsr_col, fsr_msaa, fsr_dep)) = self.fsr.scene_views() {
                    match fsr_msaa {
                        Some(msaa) => (msaa, Some(fsr_col), fsr_dep),
                        None => (fsr_col, None, fsr_dep),
                    }
                } else {
                    match &self.msaa_color_view {
                        Some(msaa) => (msaa, Some(&view), &self.depth_view),
                        None => (&view, None, &self.depth_view),
                    }
                };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_viewmodel_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: vm_color_view,
                    depth_slice: None,
                    resolve_target: vm_resolve,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: vm_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            // Exact GoldSrc `glDepthRange(0.0, 0.3)` so first-person weapons never clip into walls.
            pass.set_viewport(vx, vy, vw, vh, 0.0, 0.3);
            pass.set_scissor_rect(vx as u32, vy as u32, vw as u32, vh as u32);
            frame_stats.mdl_draw_calls += self.mdl_view.draw_counted(&mut pass, vm_pass_data);
        }

        // 3b. Optional AMD FidelityFX Super Resolution 1.0 (EASU + RCAS) upscale pass (`r_fsr 1`).
        // Upscales the scaled 3D scene directly onto the native swapchain target BEFORE the 2D HUD/VGUI2 pass
        // so all HUD sprites and hinted `skrifa` fonts remain razor-sharp at native `1.0x`.
        if use_fsr {
            self.fsr
                .execute_upscale(&self.queue, &mut encoder, &view, self.fsr_config);
        }

        frame_stats.draw_calls = frame_stats.bsp_draw_calls
            + frame_stats.mdl_draw_calls
            + frame_stats.sprite_draw_calls
            + frame_stats.decal_draw_calls
            + frame_stats.fx_draw_calls
            + frame_stats.sky_draw_calls;
        frame_stats.bytes_uploaded = self.bsp.take_upload_bytes()
            + self.bsp.draw_upload_bytes()
            + self.decals.take_upload_bytes()
            + self.mdl_view.take_upload_bytes()
            + self.mdl_scene.take_upload_bytes()
            + self.sprites.take_upload_bytes()
            + self.fx.take_upload_bytes()
            + sky_upload_bytes;
        if inset_pass {
            self.last_frame_stats_inset = frame_stats;
        } else {
            self.last_frame_stats = frame_stats;
        }

        // 3c. The engine's ScreenFade quad (after the world, before the HUD).
        if !inset_pass && let Some(fade) = self.pending_fade {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_screen_fade_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            self.screen_fade.draw(&self.queue, &mut pass, fade);
        }

        // 4. VGUI2 / HUD / Console pass (egui)
        if !inset_pass {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_egui_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            let mut pass_static = pass.forget_lifetime();
            self.egui_renderer
                .render(&mut pass_static, egui_jobs, &screen_desc);
        }

        // sRGB-only surface: copy the finished frame's raw bytes into the surface texture.
        if self.present_via_copy
            && let (Some(tex), Some(out)) = (capture_tex.as_ref(), output.as_ref())
        {
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &out.texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: self.config.width.max(1),
                    height: self.config.height.max(1),
                    depth_or_array_layers: 1,
                },
            );
        }

        // Optional GPU readback for `screenshot` / `--screenshot` (native only)
        #[cfg(not(target_arch = "wasm32"))]
        let readback_src = capture_tex.as_ref().or(self.offscreen_tex.as_ref());
        #[cfg(not(target_arch = "wasm32"))]
        let staging = if let (Some(tex), Some(_)) = (readback_src, screenshot_path) {
            let w = self.config.width.max(1);
            let h = self.config.height.max(1);
            if let Some(ref out) = output
                && !self.present_via_copy
                && self.config.usage.contains(wgpu::TextureUsages::COPY_DST)
            {
                encoder.copy_texture_to_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::TexelCopyTextureInfo {
                        texture: &out.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                );
            }
            let unpadded_bpr = w * 4;
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let padded_bpr = unpadded_bpr.div_ceil(align) * align;
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("cs16_screenshot_staging"),
                size: (padded_bpr as u64) * (h as u64),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                wgpu::TexelCopyTextureInfo {
                    texture: tex,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyBufferInfo {
                    buffer: &buf,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_bpr),
                        rows_per_image: Some(h),
                    },
                },
                wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
            );
            Some((buf, w, h, padded_bpr))
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        let _ = capture_tex;

        self.queue.submit(
            extra_cmds
                .into_iter()
                .chain(std::iter::once(encoder.finish())),
        );

        #[cfg(not(target_arch = "wasm32"))]
        if let (Some((buf, w, h, padded_bpr)), Some(out_path)) = (staging, screenshot_path) {
            let slice = buf.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
            if let Ok(Ok(())) = rx.recv()
                && let Ok(mapped) = slice.get_mapped_range()
            {
                let is_bgra = matches!(
                    self.config.format,
                    wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Bgra8UnormSrgb
                );
                let mut rgba = Vec::with_capacity((w * h * 4) as usize);
                for y in 0..h {
                    let row_start = (y * padded_bpr) as usize;
                    let row = &mapped[row_start..row_start + (w * 4) as usize];
                    for px in row.as_chunks::<4>().0 {
                        if is_bgra {
                            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
                        } else {
                            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                        }
                    }
                }
                drop(mapped);
                buf.unmap();
                if let Some(parent) = out_path.parent()
                    && !parent.as_os_str().is_empty()
                {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(err) = image::save_buffer(out_path, &rgba, w, h, image::ColorType::Rgba8)
                {
                    tracing::error!(path = %out_path.display(), %err, "Failed to save screenshot PNG");
                } else {
                    info!(path = %out_path.display(), width = w, height = h, "Saved GPU screenshot");
                }
            }
        }

        if let Some(out) = output {
            self.queue.present(out);
        }

        for id in &textures_to_free {
            self.egui_renderer.free_texture(id);
        }

        Some(stats)
    }
}

/// Picks `(surface_format, render_format)` from what the surface offers.
///
/// Every pipeline applies GoldSrc's own gamma and so renders into a non-sRGB format. A surface
/// that offers one uses it for both. An sRGB-only surface (some WebGL2 / GLES canvases) is
/// configured with its sRGB format while the frame is rendered in the matching linear-named format
/// and copied across byte for byte, so the displayed colours are the ones the shaders wrote.
pub fn choose_surface_formats(
    formats: &[wgpu::TextureFormat],
) -> Result<(wgpu::TextureFormat, wgpu::TextureFormat), String> {
    if let Some(f) = formats.iter().copied().find(|f| !f.is_srgb()) {
        return Ok((f, f));
    }
    formats
        .iter()
        .copied()
        .find_map(|srgb| {
            let linear = srgb.remove_srgb_suffix();
            (linear != srgb).then_some((srgb, linear))
        })
        .ok_or_else(|| "surface reported no supported texture formats".to_string())
}

fn create_offscreen_color(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("cs16_offscreen_color"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn compute_viewport(win_w: f32, win_h: f32, aspect_mode: &str) -> (f32, f32, f32, f32) {
    if aspect_mode.eq_ignore_ascii_case("4:3_bars") {
        let target_w = (win_h * (4.0 / 3.0)).min(win_w);
        let target_h = (target_w * (3.0 / 4.0)).min(win_h);
        let x = ((win_w - target_w) * 0.5).floor();
        let y = ((win_h - target_h) * 0.5).floor();
        (x, y, target_w.max(1.0), target_h.max(1.0))
    } else {
        (0.0, 0.0, win_w.max(1.0), win_h.max(1.0))
    }
}

fn create_depth_view(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    samples: u32,
) -> wgpu::TextureView {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("cs16_depth_buffer"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: samples.max(1),
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    tex.create_view(&wgpu::TextureViewDescriptor::default())
}

fn create_msaa_color_view(
    device: &wgpu::Device,
    format: wgpu::TextureFormat,
    width: u32,
    height: u32,
    samples: u32,
) -> wgpu::TextureView {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("cs16_msaa_color"),
        size: wgpu::Extent3d {
            width: width.max(1),
            height: height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: samples.max(1),
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    tex.create_view(&wgpu::TextureViewDescriptor::default())
}

/// Offscreen headless render of a [`BspMap`] + optional decals/FX for automated visual tests.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub fn render_offscreen_rgba(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    map: &BspMap,
    sky: &SkyboxTextures,
    camera: &Camera,
    width: u32,
    height: u32,
    params: &BspDrawParams,
) -> BspRenderStats {
    render_offscreen_pixels(device, queue, map, sky, camera, width, height, params).0
}

/// [`render_offscreen_rgba`] that also reads the finished frame back: tightly packed RGBA8,
/// `width * height * 4` bytes, top row first.
#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::too_many_arguments)]
pub fn render_offscreen_pixels(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    map: &BspMap,
    sky: &SkyboxTextures,
    camera: &Camera,
    width: u32,
    height: u32,
    params: &BspDrawParams,
) -> (BspRenderStats, Vec<u8>) {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let w = width.max(1);
    let h = height.max(1);
    let color_tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("offscreen_color"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_view = create_depth_view(device, w, h, 1);

    let mut bsp = BspRenderer::new(device, format);
    bsp.upload_map(device, queue, map);
    let (bsp_dlight_buf, bsp_dlight_count) = lights_to_bsp_dlights(&params.lights);
    bsp.sync_gamma_and_lighting(
        device,
        queue,
        &[1.0; 64],
        GoldSrcGammaConfig {
            gamma: params.gamma,
            brightness: params.brightness,
            texgamma: params.texgamma,
            lightgamma: params.lightgamma,
        },
        params.gl_overbright,
        TextureUploadConfig {
            gl_round_down: params.gl_round_down,
            gl_picmip: params.gl_picmip,
            gl_max_size: params.gl_max_size,
            apply_texgamma: true,
            alpha_weighted_mips: false,
        },
        &bsp_dlight_buf[..bsp_dlight_count],
    );
    bsp.prepare_world_pvs(device, queue, camera.position, params.r_vis);
    let mut skybox = SkyboxRenderer::new(device, format);
    skybox.upload_skybox(device, queue, sky);

    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("offscreen_encoder"),
    });
    let stats = {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("offscreen_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &color_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        // Same order as the main scene pass: sky, sky depth mask, opaque then translucent world.
        skybox.draw(
            queue,
            &mut pass,
            camera.proj_matrix(w as f32, h as f32, 90.0, "widescreen") * camera.sky_view_matrix(),
            params.gamma,
            params.texgamma,
            params.brightness,
            params.software_mode,
            params.fog,
        );
        bsp.draw_sky_mask(queue, &mut pass, params);
        bsp.draw(queue, &mut pass, params, &[])
    };
    let unpadded_bpr = w * 4;
    let padded_bpr = unpadded_bpr.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("offscreen_readback"),
        size: u64::from(padded_bpr) * u64::from(h),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &color_tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded_bpr),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    if let Ok(Ok(())) = rx.recv()
        && let Ok(mapped) = slice.get_mapped_range()
    {
        for y in 0..h {
            let start = (y * padded_bpr) as usize;
            rgba.extend_from_slice(&mapped[start..start + unpadded_bpr as usize]);
        }
    }
    (stats, rgba)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// GAP-136: the scene pass runs [`SCENE_PASS_ORDER`] verbatim, so these are the real
    /// draw-order guarantees.
    #[test]
    fn gap_136_scene_pass_order_sky_first_translucent_world_after_opaque_models() {
        let at = |p: ScenePass| {
            SCENE_PASS_ORDER
                .iter()
                .position(|&x| x == p)
                .unwrap_or_else(|| panic!("{p:?} missing from the scene pass order"))
        };
        // Every pass runs exactly once.
        for p in SCENE_PASS_ORDER {
            assert_eq!(SCENE_PASS_ORDER.iter().filter(|&&x| x == p).count(), 1);
        }
        // Sky paints first, the sky depth mask follows it and precedes every world surface.
        assert_eq!(at(ScenePass::Skybox), 0);
        assert_eq!(at(ScenePass::SkyDepthMask), 1);
        assert!(at(ScenePass::SkyDepthMask) < at(ScenePass::WorldOpaque));
        // Translucent world surfaces (water/additive) come after the opaque studio models,
        // the opaque brush entities and the sky, and before translucent entities/sprites.
        assert!(at(ScenePass::OpaqueStudio) < at(ScenePass::WorldTranslucent));
        assert!(at(ScenePass::SolidBrushEntities) < at(ScenePass::WorldTranslucent));
        assert!(at(ScenePass::WorldOpaque) < at(ScenePass::WorldTranslucent));
        assert!(at(ScenePass::WorldTranslucent) < at(ScenePass::TransStudio));
        assert!(at(ScenePass::WorldTranslucent) < at(ScenePass::Sprites));
    }

    /// GAP-139: point dlights (gunshots, the flashlight's trace-end light keyed 1) reach
    /// the world through the CPU lightmap path (`R_AddDynamicLights`); `bsp.wgsl` adds only the
    /// flashlight cone on top, so a dlight is never applied twice. This drives the real chain:
    /// `DLightPool` -> `pack_uniform` -> `lights_to_bsp_dlights` -> `rebuild_with_dlights`.
    #[test]
    fn gap_139_pool_dlights_brighten_lightmap_texels_through_the_uniform() {
        use crate::render::lighting::DLightPool;
        use cs_assets::bsp::{BspModel, Face, LIGHTMAP_ATLAS_SIZE, LightmapAtlas, Plane, TexInfo};
        use cs_assets::gamma::GammaTables;
        use cs_clientcore::tempents::DynamicLight;

        let quad = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(64.0, 0.0, 0.0),
            Vec3::new(64.0, 64.0, 0.0),
            Vec3::new(0.0, 64.0, 0.0),
        ];
        let map = BspMap {
            name: "dlight".into(),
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
            vertices_raw: quad.to_vec(),
            visibility: Vec::new(),
            nodes: Vec::new(),
            texinfos: vec![TexInfo {
                s_vec: Vec3::X,
                s_shift: 0.0,
                t_vec: Vec3::Y,
                t_shift: 0.0,
                miptex: 0,
                flags: 0,
            }],
            faces: vec![Face {
                plane: 0,
                plane_side: 0,
                first_edge: 0,
                num_edges: 4,
                texinfo: 0,
                styles: [0, 255, 255, 255],
                lightmap_offset: 0,
            }],
            // 5x5 luxels of dim light, one style page.
            lighting: vec![30; 5 * 5 * 3],
            clipnodes: Vec::new(),
            leafs: Vec::new(),
            mark_surfaces: Vec::new(),
            edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]],
            surf_edges: vec![0, 1, 2, 3],
            models: vec![BspModel {
                mins: Vec3::ZERO,
                maxs: Vec3::new(64.0, 64.0, 1.0),
                origin: Vec3::ZERO,
                head_nodes: [0; 4],
                vis_leafs: 0,
                first_face: 0,
                num_faces: 1,
            }],
            textures: vec![cs_assets::wad::DecodedTexture {
                name: "wall".into(),
                width: 16,
                height: 16,
                rgba: vec![255; 16 * 16 * 4],
                alpha_test: false,
            }],
            lightmap_atlas: LightmapAtlas {
                width: 1,
                height: 1,
                rgba: vec![0; 4],
                packed_faces: 0,
            },
            render_vertices: Vec::new(),
            render_indices: Vec::new(),
            batches: Vec::new(),
        };
        let infos = map.build_face_dlight_infos();
        assert_eq!(infos.len(), 1, "the wall face has a lightmap rect");
        let rect = infos[0].rect;
        let mut atlas = LightmapAtlas {
            width: LIGHTMAP_ATLAS_SIZE,
            height: LIGHTMAP_ATLAS_SIZE,
            rgba: vec![0; (LIGHTMAP_ATLAS_SIZE * LIGHTMAP_ATLAS_SIZE * 4) as usize],
            packed_faces: 0,
        };
        let tables = GammaTables::default();
        let styles = [1.0f32; 64];
        let texel = |a: &LightmapAtlas| {
            let (x, y) = (
                rect.atlas_x + rect.width / 2,
                rect.atlas_y + rect.height / 2,
            );
            let i = ((y * a.width + x) * 4) as usize;
            u32::from(a.rgba[i]) + u32::from(a.rgba[i + 1]) + u32::from(a.rgba[i + 2])
        };
        let mut prev = Vec::new();
        atlas.rebuild_with_dlights(
            &map.lighting,
            &infos,
            &styles,
            &styles,
            &[],
            &mut prev,
            &tables,
            false,
            true,
        );
        let base = texel(&atlas);
        assert!(base > 0, "baseline lightmap was written");

        // A bounce light keyed 3000 + entity 5, 40 units above the wall centre, through the
        // exact uniform the renderer receives.
        let mut pool = DLightPool::default();
        pool.add_light(DynamicLight {
            key: 1,
            entity_light: false,
            origin: Vec3::new(32.0, 32.0, 40.0),
            radius: 128.0,
            color: [255, 255, 255],
            die: 10.0,
            decay: 0.0,
        });
        let uniform = pool.pack_uniform(Vec3::new(0.0, 0.0, 100.0));
        let (dl_buf, dl_count) = lights_to_bsp_dlights(&uniform);
        assert_eq!(dl_count, 1);
        assert_eq!(dl_buf[0].origin, Vec3::new(32.0, 32.0, 40.0));
        let dirty = atlas.rebuild_with_dlights(
            &map.lighting,
            &infos,
            &styles,
            &styles,
            &dl_buf[..dl_count],
            &mut prev,
            &tables,
            false,
            false,
        );
        assert!(
            !dirty.is_empty(),
            "the dlight dirties the face's lightmap rect"
        );
        assert!(
            texel(&atlas) > base,
            "dlight must brighten the lit texel: {base} -> {}",
            texel(&atlas)
        );
        // Out of range: the same wall stays at its baseline once the light is gone.
        atlas.rebuild_with_dlights(
            &map.lighting,
            &infos,
            &styles,
            &styles,
            &[],
            &mut prev,
            &tables,
            false,
            false,
        );
        assert_eq!(texel(&atlas), base, "light removal restores the lightmap");
    }

    #[test]
    fn webgl2_limits_fit_lightmap_atlas() {
        let gl_limits = wgpu::Limits::downlevel_webgl2_defaults();
        assert!(
            gl_limits.max_texture_dimension_2d >= cs_assets::bsp::LIGHTMAP_ATLAS_SIZE,
            "WebGL2 texture dimension {} smaller than lightmap atlas {}",
            gl_limits.max_texture_dimension_2d,
            cs_assets::bsp::LIGHTMAP_ATLAS_SIZE
        );
    }

    #[test]
    fn swapchain_latency_selects_present_mode_and_frame_latency() {
        use wgpu::PresentMode;

        // `gl_vsync 0` prefers Immediate -> Mailbox -> Fifo.
        assert_eq!(
            select_present_mode(
                &[
                    PresentMode::Fifo,
                    PresentMode::Mailbox,
                    PresentMode::Immediate
                ],
                false
            ),
            PresentMode::Immediate
        );
        assert_eq!(
            select_present_mode(&[PresentMode::Fifo, PresentMode::Mailbox], false),
            PresentMode::Mailbox
        );
        assert_eq!(
            select_present_mode(&[PresentMode::Fifo], false),
            PresentMode::Fifo
        );
        assert_eq!(select_present_mode(&[], false), PresentMode::Fifo);

        // `gl_vsync 1` always selects Fifo.
        assert_eq!(
            select_present_mode(
                &[
                    PresentMode::Immediate,
                    PresentMode::Mailbox,
                    PresentMode::Fifo
                ],
                true
            ),
            PresentMode::Fifo
        );

        // `gl_lowlatency 1` -> 1 frame max latency; `gl_lowlatency 0` -> 2.
        assert_eq!(desired_frame_latency(true), 1);
        assert_eq!(desired_frame_latency(false), 2);
    }

    /// Headless device for pipeline/shader validation; `None` when the machine has no adapter.
    /// The GPU test below is a no-op in that case (it returns without assertions, like the other
    /// environment-dependent tests), so a green run does not prove the WGSL compiles.
    #[cfg(not(target_arch = "wasm32"))]
    fn headless_device() -> Option<(wgpu::Device, wgpu::Queue)> {
        for &backends in BackendPreference::Auto.attempt_order() {
            let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
            desc.backends = backends;
            let instance = wgpu::Instance::new(desc);
            let Ok(adapter) =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                }))
            else {
                continue;
            };
            let limits = required_limits_for_adapter(&adapter);
            if let Ok(dq) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("cs16-test-device"),
                required_features: wgpu::Features::empty(),
                required_limits: limits,
                ..Default::default()
            })) {
                return Some(dq);
            }
        }
        None
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn scene_renderers_build_on_a_headless_device() {
        let _gpu = headless_gpu_test_lock();
        let Some((device, queue)) = headless_device() else {
            return;
        };
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut bsp = BspRenderer::new(&device, format);
        let _sprites = SpriteRenderer::new(&device, format);
        let _mdl = MdlRenderer::new(&device, format);
        // No map uploaded: entity preparation is a no-op, not a panic.
        let draws: Vec<&crate::render::scene::BrushDraw> = Vec::new();
        assert!(
            bsp.prepare_entities(&device, &queue, &draws, 0.0)
                .is_empty()
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn steam_map_sky_lighting_wave_height_and_scene_prewarm() {
        let root = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
        if !root.join("cstrike").is_dir() {
            return;
        }
        let Ok(vfs) = Vfs::discover(Some(root), cs_vfs::VfsConfig::default()) else {
            return;
        };
        if let Ok(dust2) = BspMap::load(&vfs, "de_dust2") {
            let (sky_vec, sky_col) = extract_map_sky_lighting(&dust2);
            assert!(
                sky_vec.z < -0.5,
                "de_dust2 light_environment sun ray must point downward: {sky_vec:?}"
            );
            assert!(sky_col.is_some(), "de_dust2 should extract _light color");
        }
        let _gpu = headless_gpu_test_lock();
        if let Ok(mut renderer) = SceneRenderer::new_headless(128, 128) {
            let report = renderer.prewarm_assets(
                &vfs,
                &["models/player/urban/urban.mdl", "models/v_ak47.mdl"],
                &["sprites/muzzleflash1.spr", "sprites/wsplash3.spr"],
                DEFAULT_PREWARM_DECALS,
            );
            assert_eq!(report.models_loaded, 2);
            assert_eq!(report.sprites_loaded, 2);
            assert_eq!(report.decals_loaded, DEFAULT_PREWARM_DECALS.len());
            assert_eq!(renderer.mdl_view.cached_model_count(), 1);
            assert_eq!(renderer.mdl_scene.cached_model_count(), 1);
            assert_eq!(renderer.sprites.cached_sprite_count(), 2);
            assert!(renderer.decals.cached_texture_count() >= DEFAULT_PREWARM_DECALS.len());
        }
    }

    #[test]
    fn gap_251_srgb_only_surface_renders_linear_and_presents_by_copy() {
        use wgpu::TextureFormat as F;
        // A normal surface keeps working exactly as before (first non-sRGB format wins).
        assert_eq!(
            choose_surface_formats(&[F::Bgra8UnormSrgb, F::Bgra8Unorm]),
            Ok((F::Bgra8Unorm, F::Bgra8Unorm))
        );
        // An sRGB-only canvas no longer fails: configured sRGB, rendered in the linear twin.
        assert_eq!(
            choose_surface_formats(&[F::Rgba8UnormSrgb]),
            Ok((F::Rgba8UnormSrgb, F::Rgba8Unorm))
        );
        assert_eq!(
            choose_surface_formats(&[F::Bgra8UnormSrgb, F::Rgba8UnormSrgb]),
            Ok((F::Bgra8UnormSrgb, F::Bgra8Unorm))
        );
        // Nothing to choose from is an error.
        assert!(choose_surface_formats(&[]).is_err());
    }
}
