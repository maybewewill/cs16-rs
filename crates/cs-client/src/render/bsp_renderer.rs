//! GoldSrc BSP v30 GPU renderer supporting dynamic lightmaps & lightstyles, PVS leaf culling,
//! animated/toggleable/scrolling textures, water ripples, distance fog, dynamic lights/flashlight,
//! MSAA, software-mode dithering, and live `gl_texturemode` + `gl_ansio` switching.

use bytemuck::{Pod, Zeroable};
use cs_assets::bsp::{
    BspDlight, BspMap, FaceDlightInfo, Leaf, LightmapAtlas, Node, Plane, RenderBatch, RenderMode,
    TextureAnimTable, WorldFaceSpan,
};
use cs_assets::gamma::{GammaTables, GoldSrcGammaConfig};
use cs_assets::wad::DecodedTexture;
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::render::lighting::{
    GpuLightsUniform, TextureFilterMode, TextureUploadConfig, create_sampler,
    upload_rgba_texture_mipmapped_with_config,
};
use crate::render::scene::{BrushDraw, EntRenderMode};

/// GoldSrc / Xash3D FWGS `TURBSCALE` (`ref/gl/gl_rsurf.c`, GPL-3.0-or-later, read 2026-11-25).
pub const TURBSCALE: f32 = 256.0 / std::f32::consts::TAU;

/// 256-entry `r_turbsin` table (`4.0 * sin(i * 2*pi / 256)`), ported from Xash3D FWGS
/// `engine/warpsin.h` (GPL-3.0-or-later, read 2026-11-25).
#[rustfmt::skip]
#[allow(clippy::excessive_precision)]
pub const R_TURBSIN: [f32; 256] = [
    0.000000, 0.098165, 0.196270, 0.294259, 0.392069, 0.489643, 0.586920, 0.683850,
    0.780360, 0.876405, 0.971920, 1.066850, 1.161140, 1.254725, 1.347560, 1.439580,
    1.530735, 1.620965, 1.710220, 1.798445, 1.885585, 1.971595, 2.056410, 2.139990,
    2.222280, 2.303235, 2.382795, 2.460925, 2.537575, 2.612690, 2.686235, 2.758160,
    2.828425, 2.896990, 2.963805, 3.028835, 3.092040, 3.153385, 3.212830, 3.270340,
    3.325880, 3.379415, 3.430915, 3.480350, 3.527685, 3.572895, 3.615955, 3.656840,
    3.695520, 3.731970, 3.766175, 3.798115, 3.827760, 3.855105, 3.880125, 3.902810,
    3.923140, 3.941110, 3.956705, 3.969920, 3.980740, 3.989160, 3.995180, 3.998795,
    4.000000, 3.998795, 3.995180, 3.989160, 3.980740, 3.969920, 3.956705, 3.941110,
    3.923140, 3.902810, 3.880125, 3.855105, 3.827760, 3.798115, 3.766175, 3.731970,
    3.695520, 3.656840, 3.615955, 3.572895, 3.527685, 3.480350, 3.430915, 3.379415,
    3.325880, 3.270340, 3.212830, 3.153385, 3.092040, 3.028835, 2.963805, 2.896990,
    2.828425, 2.758160, 2.686235, 2.612690, 2.537575, 2.460925, 2.382795, 2.303235,
    2.222280, 2.139990, 2.056410, 1.971595, 1.885585, 1.798445, 1.710220, 1.620965,
    1.530735, 1.439580, 1.347560, 1.254725, 1.161140, 1.066850, 0.971920, 0.876405,
    0.780360, 0.683850, 0.586920, 0.489643, 0.392069, 0.294259, 0.196270, 0.098165,
    0.000000, -0.098165, -0.196270, -0.294259, -0.392069, -0.489643, -0.586920, -0.683850,
    -0.780360, -0.876405, -0.971920, -1.066850, -1.161140, -1.254725, -1.347560, -1.439580,
    -1.530735, -1.620965, -1.710220, -1.798445, -1.885585, -1.971595, -2.056410, -2.139990,
    -2.222280, -2.303235, -2.382795, -2.460925, -2.537575, -2.612690, -2.686235, -2.758160,
    -2.828425, -2.896990, -2.963805, -3.028835, -3.092040, -3.153385, -3.212830, -3.270340,
    -3.325880, -3.379415, -3.430915, -3.480350, -3.527685, -3.572895, -3.615955, -3.656840,
    -3.695520, -3.731970, -3.766175, -3.798115, -3.827760, -3.855105, -3.880125, -3.902810,
    -3.923140, -3.941110, -3.956705, -3.969920, -3.980740, -3.989160, -3.995180, -3.998795,
    -4.000000, -3.998795, -3.995180, -3.989160, -3.980740, -3.969920, -3.956705, -3.941110,
    -3.923140, -3.902810, -3.880125, -3.855105, -3.827760, -3.798115, -3.766175, -3.731970,
    -3.695520, -3.656840, -3.615955, -3.572895, -3.527685, -3.480350, -3.430915, -3.379415,
    -3.325880, -3.270340, -3.212830, -3.153385, -3.092040, -3.028835, -2.963805, -2.896990,
    -2.828425, -2.758160, -2.686235, -2.612690, -2.537575, -2.460925, -2.382795, -2.303235,
    -2.222280, -2.139990, -2.056410, -1.971595, -1.885585, -1.798445, -1.710220, -1.620965,
    -1.530735, -1.439580, -1.347560, -1.254725, -1.161140, -1.066850, -0.971920, -0.876405,
    -0.780360, -0.683850, -0.586920, -0.489643, -0.392069, -0.294259, -0.196270, -0.098165,
];

/// Sample [`R_TURBSIN`] with C `(int)(v) & 255` two's-complement wrap semantics.
#[inline]
pub fn turbsin_sample(index_expr: f32) -> f32 {
    let idx = (index_expr as i32 & 255) as usize;
    R_TURBSIN[idx]
}

/// CPU twin of `EmitWaterPolys` (`ref/gl/gl_rsurf.c`, read 2026-11-25) vertex Z wave offset.
/// Negates `wave_height` when the water vertex is at or above `camera_z` (underwater view).
pub fn water_wave_offset(
    local_pos: [f32; 3],
    time_sec: f32,
    wave_height: f32,
    camera_z: f32,
) -> f32 {
    if wave_height == 0.0 {
        return 0.0;
    }
    let wh = if local_pos[2] >= camera_z {
        -wave_height
    } else {
        wave_height
    };
    let nv1 = turbsin_sample(time_sec * 160.0 + local_pos[1] + local_pos[0]) + 8.0;
    let nv2 =
        (turbsin_sample(local_pos[0] * 5.0 + time_sec * 171.0 - local_pos[1]) + 8.0) * 0.8 + nv1;
    nv2 * wh
}

/// CPU twin of `EmitWaterPolys` (`ref/gl/gl_rsurf.c`, read 2026-11-25) UV warp.
pub fn water_warp_uv(uv: [f32; 2], tex_size: [f32; 2], time_sec: f32) -> [f32; 2] {
    let os = uv[0] * tex_size[0];
    let ot = uv[1] * tex_size[1];
    let s = os + turbsin_sample((ot * 0.125 + time_sec) * TURBSCALE);
    let t = ot + turbsin_sample((os * 0.125 + time_sec) * TURBSCALE);
    [s / tex_size[0].max(1.0), t / tex_size[1].max(1.0)]
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GpuBspVertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    lm_uv: [f32; 2],
    alpha: f32,
    flags: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BspUniforms {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    fog_color_density: [f32; 4],
    gamma_params: [f32; 4], // gamma, texgamma, brightness, software_mode
    misc_params: [f32; 4],  // time_sec, debug_mode, wave_height, _pad
}

/// Parameters passed to [`BspRenderer::draw`] for world and brush entity shading.
#[derive(Debug, Clone, Copy)]
pub struct BspDrawParams {
    pub view_proj: Mat4,
    pub camera_pos: Vec3,
    pub gamma: f32,
    pub texgamma: f32,
    pub lightgamma: f32,
    pub brightness: f32,
    pub gl_overbright: bool,
    pub gl_picmip: i32,
    pub gl_max_size: u32,
    pub gl_round_down: i32,
    pub software_mode: bool,
    pub time_sec: f32,
    pub debug_mode: f32,
    pub wave_height: f32,
    pub fog: Option<([f32; 3], f32)>,
    pub r_vis: bool,
    pub lights: GpuLightsUniform,
}

/// Per-entity uniforms of a brush submodel draw (bind group 2, dynamic offset). Slot 0 is the
/// identity transform used by the world pass.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct EntityUniforms {
    model: [[f32; 4]; 4],
    /// rgb = rendercolor, a = blend (0..1).
    color: [f32; 4],
    /// x = shader mode, y = UV U-scroll offset.
    params: [f32; 4],
}

const ENT_MODE_WORLD: f32 = 0.0;
const ENT_MODE_TRANS_COLOR: f32 = 1.0;
const ENT_MODE_ADD: f32 = 2.0;
const ENT_MODE_TRANS_ALPHA: f32 = 3.0;
const ENT_MODE_BLEND: f32 = 4.0;
/// `kRenderGlow` brush: blended like `kRenderTransTexture` but never fogged.
const ENT_MODE_GLOW: f32 = 5.0;
/// `EntityUniforms::params.w` bit: draw without the baked lightmap (full bright).
const ENT_FLAG_UNLIT: f32 = 1.0;
/// `EntityUniforms::params.w` bit: no fog on this entity.
const ENT_FLAG_NO_FOG: f32 = 2.0;

/// One brush entity after `prepare_entities`, ready for `draw_entities`.
pub struct PreparedBrushEntity {
    slot: u32,
    submodel: usize,
    mode: EntRenderMode,
    solid: bool,
    frame: f32,
}

impl PreparedBrushEntity {
    pub fn is_opaque(&self) -> bool {
        self.solid
    }
}

pub(crate) fn group_batches_by_model(batches: &[RenderBatch]) -> Vec<Vec<usize>> {
    let max = batches.iter().map(|b| b.model_index).max().unwrap_or(0);
    let mut groups = vec![Vec::new(); max + 1];
    for (i, b) in batches.iter().enumerate() {
        groups[b.model_index].push(i);
    }
    groups
}

fn entity_shader_params(
    mode: EntRenderMode,
    blend: f32,
    amt: f32,
    color: [f32; 3],
) -> ([f32; 4], f32) {
    match mode {
        EntRenderMode::Normal => ([1.0; 4], ENT_MODE_WORLD),
        EntRenderMode::TransColor => ([color[0], color[1], color[2], amt], ENT_MODE_TRANS_COLOR),
        EntRenderMode::TransAdd => ([1.0, 1.0, 1.0, blend], ENT_MODE_ADD),
        EntRenderMode::TransAlpha => ([1.0; 4], ENT_MODE_TRANS_ALPHA),
        EntRenderMode::TransTexture => ([1.0, 1.0, 1.0, blend], ENT_MODE_BLEND),
        EntRenderMode::Glow => ([1.0, 1.0, 1.0, blend], ENT_MODE_GLOW),
    }
}

/// `EntityUniforms::params.w` of a brush entity: retail `R_DrawSequentialPoly`
/// (`hw.dll:0x1024a3f0..0x1024aa30`) draws only `kRenderNormal` and `kRenderTransAlpha` with the
/// baked lightmap (leaving `kRenderTransColor`, `kRenderTransTexture`, `kRenderGlow`, and
/// `kRenderTransAdd` unlit), and `R_DrawTEntitiesOnList` (`hw.dll:0x101fa957..0x101fa986`) fogs
/// every brush mode except `kRenderGlow` (3) and `kRenderTransAdd` (5).
fn entity_render_flags(mode: EntRenderMode) -> f32 {
    use crate::render::fog::{FogApplication, FogDrawClass, fog_application};
    let mut flags = 0.0;
    if matches!(
        mode,
        EntRenderMode::TransColor
            | EntRenderMode::TransAdd
            | EntRenderMode::TransTexture
            | EntRenderMode::Glow
    ) {
        flags += ENT_FLAG_UNLIT;
    }
    if fog_application(FogDrawClass::BrushEntity(mode)) == FogApplication::None {
        flags += ENT_FLAG_NO_FOG;
    }
    flags
}

fn create_entity_buffer(
    device: &wgpu::Device,
    bgl: &wgpu::BindGroupLayout,
    slots: usize,
    stride: u64,
) -> (wgpu::Buffer, wgpu::BindGroup) {
    let identity = EntityUniforms {
        model: Mat4::IDENTITY.to_cols_array_2d(),
        color: [1.0; 4],
        params: [ENT_MODE_WORLD, 0.0, 0.0, 0.0],
    };
    let mut init = vec![0u8; slots * stride as usize];
    let raw = bytemuck::bytes_of(&identity);
    init[..raw.len()].copy_from_slice(raw);
    let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
        label: Some("bsp_entity_ubuf"),
        contents: &init,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
    });
    let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("bsp_entity_bg"),
        layout: bgl,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buf,
                offset: 0,
                size: wgpu::BufferSize::new(std::mem::size_of::<EntityUniforms>() as u64),
            }),
        }],
    });
    (buf, bg)
}

pub struct BspRenderStats {
    pub draw_calls: usize,
    pub triangles: usize,
}

/// Which half of the world geometry a draw call covers. Opaque world surfaces draw before the
/// opaque studio models; the translucent ones (water, additive/blended brush faces) draw after
/// them so a model wading in water is seen through the surface instead of being painted over it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorldPassKind {
    Opaque,
    Translucent,
}

/// The pass a world batch of `mode` belongs to.
pub fn world_pass_of(mode: RenderMode) -> WorldPassKind {
    match mode {
        RenderMode::Normal | RenderMode::AlphaTest => WorldPassKind::Opaque,
        RenderMode::Transparent | RenderMode::Additive => WorldPassKind::Translucent,
    }
}

/// `(mode, texture, first_index, index_count)` of the PVS-culled world batches that belong to
/// `kind`, in their original (opaque rank, then texture) order.
pub(crate) fn select_pvs_batches(
    pvs: &[(RenderMode, usize, u32, u32)],
    kind: WorldPassKind,
) -> Vec<(RenderMode, usize, u32, u32)> {
    pvs.iter()
        .copied()
        .filter(|b| world_pass_of(b.0) == kind)
        .collect()
}

/// Indices into `batches` of the non-PVS world draw of `kind`: model 0 always, brush submodels
/// only while the baked-in fallback is active (`skip_submodels == false`) and not hidden.
pub(crate) fn select_world_batches(
    batches: &[RenderBatch],
    skip_submodels: bool,
    hidden_models: &[usize],
    kind: WorldPassKind,
) -> Vec<usize> {
    batches
        .iter()
        .enumerate()
        .filter(|(_, b)| {
            world_pass_of(b.render_mode) == kind
                && (b.model_index == 0
                    || !(skip_submodels || hidden_models.contains(&b.model_index)))
        })
        .map(|(i, _)| i)
        .collect()
}

/// Metrics captured on each dynamic lightmap upload pass (for zero-hitch frame pacing assertions).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LightmapUploadMetrics {
    pub dirty_faces: usize,
    pub uploaded_rects: usize,
    pub uploaded_bytes: u64,
}

struct BspPvsData {
    head_node: i32,
    planes: Vec<Plane>,
    nodes: Vec<Node>,
    leafs: Vec<Leaf>,
    visibility: Vec<u8>,
    mark_surfaces: Vec<u16>,
    vis_leafs: usize,
}

impl BspPvsData {
    fn from_map(map: &BspMap) -> Self {
        let head_node = map.models.first().map_or(0, |m| m.head_nodes[0]);
        let vis_leafs = map
            .models
            .first()
            .map_or(0, |m| m.vis_leafs.max(0) as usize)
            .min(map.leafs.len().saturating_sub(1));
        Self {
            head_node,
            planes: map.planes.clone(),
            nodes: map.nodes.clone(),
            leafs: map.leafs.clone(),
            visibility: map.visibility.clone(),
            mark_surfaces: map.mark_surfaces.clone(),
            vis_leafs,
        }
    }

    fn find_leaf(&self, point: Vec3) -> usize {
        if self.nodes.is_empty() || self.leafs.is_empty() {
            return 0;
        }
        let mut node_idx = self.head_node;
        let mut guard = self.nodes.len() + self.leafs.len();
        while node_idx >= 0 {
            if guard == 0 {
                return 0;
            }
            guard -= 1;
            let Some(node) = self.nodes.get(node_idx as usize) else {
                return 0;
            };
            let Some(plane) = self.planes.get(node.plane as usize) else {
                return 0;
            };
            let d = plane.normal.dot(point) - plane.dist;
            node_idx = if d >= 0.0 {
                i32::from(node.children[0])
            } else {
                i32::from(node.children[1])
            };
        }
        ((-node_idx - 1) as usize).min(self.leafs.len().saturating_sub(1))
    }

    fn visible_faces_into(
        &self,
        cam_leaf: usize,
        face_count: usize,
        pvs: &mut Vec<bool>,
        mask: &mut Vec<bool>,
    ) -> bool {
        if cam_leaf == 0 || self.visibility.is_empty() || self.vis_leafs == 0 {
            return false;
        }
        let Some(leaf) = self.leafs.get(cam_leaf) else {
            return false;
        };
        if leaf.vis_offset < 0 {
            return false;
        }
        pvs.clear();
        pvs.resize(self.vis_leafs, false);
        let mut in_idx = leaf.vis_offset as usize;
        let mut out_leaf = 0usize;
        while out_leaf < self.vis_leafs && in_idx < self.visibility.len() {
            let byte = self.visibility[in_idx];
            in_idx += 1;
            if byte == 0 {
                let Some(&run) = self.visibility.get(in_idx) else {
                    break;
                };
                in_idx += 1;
                out_leaf += usize::from(run) * 8;
            } else {
                for bit in 0..8 {
                    if out_leaf + bit < self.vis_leafs && (byte & (1 << bit)) != 0 {
                        pvs[out_leaf + bit] = true;
                    }
                }
                out_leaf += 8;
            }
        }
        mask.clear();
        mask.resize(face_count, false);
        for (v, &vis) in pvs.iter().enumerate() {
            if !vis {
                continue;
            }
            let Some(l) = self.leafs.get(v + 1) else {
                continue;
            };
            let first = usize::from(l.first_mark_surface);
            let end = first
                .saturating_add(usize::from(l.num_mark_surfaces))
                .min(self.mark_surfaces.len());
            for &fi in &self.mark_surfaces[first..end] {
                if let Some(slot) = mask.get_mut(usize::from(fi)) {
                    *slot = true;
                }
            }
        }
        true
    }
}

struct UploadedMap {
    vertex_buf: wgpu::Buffer,
    index_buf: wgpu::Buffer,
    batches: Vec<RenderBatch>,
    global_bg: wgpu::BindGroup,
    lightmap_tex: wgpu::Texture,
    lightmap_atlas: LightmapAtlas,
    dlight_infos: Vec<FaceDlightInfo>,
    prev_dlight_faces: Vec<bool>,
    lighting: Vec<u8>,
    last_style_values: [f32; 64],
    cached_gamma: GoldSrcGammaConfig,
    cached_gamma_tables: GammaTables,
    cached_tex_cfg: TextureUploadConfig,
    cached_overbright: bool,
    textures_raw: Vec<DecodedTexture>,
    tex_anim: TextureAnimTable,
    tex_views: Vec<wgpu::TextureView>,
    tex_bgs: Vec<wgpu::BindGroup>,
    /// Detail-texture bind group per map texture (`<map>_detail.txt`), `None` = no detail.
    detail_bgs: Vec<Option<wgpu::BindGroup>>,
    model_batches: Vec<Vec<usize>>,
    submodel_wave_heights: Vec<f32>,
    pvs_data: BspPvsData,
    world_vbuf: wgpu::Buffer,
    world_raw_indices: Vec<u32>,
    world_spans: Vec<Option<WorldFaceSpan>>,
    pvs_ibuf: wgpu::Buffer,
    pvs_ibuf_cap: usize,
    pvs_cached_leaf: usize,
    pvs_batches: Vec<(RenderMode, usize, u32, u32)>,
    sky_vbuf: wgpu::Buffer,
    sky_ibuf: wgpu::Buffer,
    sky_index_count: u32,
    pvs_scratch_pvs: Vec<bool>,
    pvs_scratch_mask: Vec<bool>,
    pvs_scratch_grouped: Vec<(u8, usize, RenderMode, u32, u32)>,
    pvs_scratch_indices: Vec<u32>,
}

pub struct BspRenderer {
    shader: wgpu::ShaderModule,
    layout: wgpu::PipelineLayout,
    opaque_pipeline: wgpu::RenderPipeline,
    alphatest_pipeline: wgpu::RenderPipeline,
    transparent_pipeline: wgpu::RenderPipeline,
    additive_pipeline: wgpu::RenderPipeline,
    add_one_pipeline: wgpu::RenderPipeline,
    sky_mask_pipeline: wgpu::RenderPipeline,
    detail_pipeline: wgpu::RenderPipeline,
    detail_layout: wgpu::PipelineLayout,
    detail_bgl: wgpu::BindGroupLayout,
    detail_sampler: wgpu::Sampler,
    detail_enabled: bool,
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
    ent_bgl: wgpu::BindGroupLayout,
    ent_buf: wgpu::Buffer,
    ent_cap: usize,
    ent_stride: u64,
    ent_bg: wgpu::BindGroup,
    ent_scratch_bytes: Vec<u8>,
    skip_submodels: bool,
    global_bgl: wgpu::BindGroupLayout,
    tex_bgl: wgpu::BindGroupLayout,
    uniform_buf: wgpu::Buffer,
    lights_buf: wgpu::Buffer,
    lightmap_sampler: wgpu::Sampler,
    active_sampler: wgpu::Sampler,
    filter_mode: TextureFilterMode,
    anisotropy: u16,
    uploaded: Option<UploadedMap>,
    lightmap_upload_scratch: Vec<u8>,
    last_lightmap_metrics: LightmapUploadMetrics,
    frame_upload_bytes: u64,
    /// `gl_alphamin`: alpha-test threshold of `kRenderTransAlpha` brush entities.
    alpha_min: f32,
}

impl BspRenderer {
    pub fn new(device: &wgpu::Device, color_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bsp.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/bsp.wgsl").into()),
        });

        let global_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bsp_global_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(
                            std::mem::size_of::<GpuLightsUniform>() as u64,
                        ),
                    },
                    count: None,
                },
            ],
        });

        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bsp_tex_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let ent_raw_size = std::mem::size_of::<EntityUniforms>() as u64;
        let align = device.limits().min_uniform_buffer_offset_alignment as u64;
        let ent_stride = ent_raw_size.div_ceil(align) * align;
        let ent_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bsp_entity_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(ent_raw_size),
                },
                count: None,
            }],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bsp_pipeline_layout"),
            bind_group_layouts: &[Some(&global_bgl), Some(&tex_bgl), Some(&ent_bgl)],
            immediate_size: 0,
        });

        // Detail pass: group 1 additionally carries the `hscale`/`vscale` uniform.
        let detail_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bsp_detail_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(16),
                    },
                    count: None,
                },
            ],
        });
        let detail_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bsp_detail_pipeline_layout"),
            bind_group_layouts: &[Some(&global_bgl), Some(&detail_bgl), Some(&ent_bgl)],
            immediate_size: 0,
        });
        let detail_sampler = create_sampler(
            device,
            "bsp_detail_sampler",
            TextureFilterMode::LinearMipmapLinear,
            1,
            false,
        );

        let msaa_samples = 1;
        let (
            opaque_pipeline,
            alphatest_pipeline,
            transparent_pipeline,
            additive_pipeline,
            add_one_pipeline,
        ) = build_all_pipelines(device, &layout, &shader, color_format, msaa_samples);
        let sky_mask_pipeline =
            build_sky_mask_pipeline(device, &layout, &shader, color_format, msaa_samples);
        let detail_pipeline =
            build_detail_pipeline(device, &detail_layout, &shader, color_format, msaa_samples);

        let ent_cap = 64;
        let (ent_buf, ent_bg) = create_entity_buffer(device, &ent_bgl, ent_cap, ent_stride);

        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bsp_uniform_buf"),
            contents: bytemuck::bytes_of(&BspUniforms {
                view_proj: Mat4::IDENTITY.to_cols_array_2d(),
                camera_pos: [0.0; 4],
                fog_color_density: [0.0; 4],
                gamma_params: [2.5, 2.0, 1.0, 0.0],
                misc_params: [0.0; 4],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let lights_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bsp_lights_buf"),
            contents: bytemuck::bytes_of(&GpuLightsUniform::default()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        let lightmap_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bsp_lightmap_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let filter_mode = TextureFilterMode::LinearMipmapLinear;
        let anisotropy = 1;
        let active_sampler =
            create_sampler(device, "bsp_tex_sampler", filter_mode, anisotropy, false);

        Self {
            shader,
            layout,
            opaque_pipeline,
            alphatest_pipeline,
            transparent_pipeline,
            additive_pipeline,
            add_one_pipeline,
            sky_mask_pipeline,
            detail_pipeline,
            detail_layout,
            detail_bgl,
            detail_sampler,
            detail_enabled: false,
            color_format,
            msaa_samples,
            ent_bgl,
            ent_buf,
            ent_cap,
            ent_stride,
            ent_bg,
            ent_scratch_bytes: Vec::new(),
            skip_submodels: false,
            global_bgl,
            tex_bgl,
            uniform_buf,
            lights_buf,
            lightmap_sampler,
            active_sampler,
            filter_mode,
            anisotropy,
            uploaded: None,
            lightmap_upload_scratch: Vec::new(),
            last_lightmap_metrics: LightmapUploadMetrics::default(),
            frame_upload_bytes: 0,
            alpha_min: 0.25,
        }
    }

    pub fn last_lightmap_metrics(&self) -> LightmapUploadMetrics {
        self.last_lightmap_metrics
    }

    pub(crate) fn take_upload_bytes(&mut self) -> u64 {
        std::mem::take(&mut self.frame_upload_bytes)
    }

    pub(crate) fn draw_upload_bytes(&self) -> u64 {
        if self.uploaded.is_some() {
            (std::mem::size_of::<BspUniforms>() + std::mem::size_of::<GpuLightsUniform>()) as u64
        } else {
            0
        }
    }

    pub fn lights_buffer(&self) -> &wgpu::Buffer {
        &self.lights_buf
    }

    /// `gl_alphamin` (default `0.25`).
    pub fn set_alpha_min(&mut self, alpha_min: f32) {
        self.alpha_min = if alpha_min.is_finite() {
            alpha_min.clamp(0.0, 1.0)
        } else {
            0.25
        };
    }

    pub fn rebuild_pipelines(&mut self, device: &wgpu::Device, msaa_samples: u32) {
        let samples = if msaa_samples >= 4 { 4 } else { 1 };
        if self.msaa_samples == samples {
            return;
        }
        self.msaa_samples = samples;
        let (o, a, t, add, add_one) = build_all_pipelines(
            device,
            &self.layout,
            &self.shader,
            self.color_format,
            samples,
        );
        self.opaque_pipeline = o;
        self.alphatest_pipeline = a;
        self.transparent_pipeline = t;
        self.additive_pipeline = add;
        self.add_one_pipeline = add_one;
        self.sky_mask_pipeline = build_sky_mask_pipeline(
            device,
            &self.layout,
            &self.shader,
            self.color_format,
            samples,
        );
        self.detail_pipeline = build_detail_pipeline(
            device,
            &self.detail_layout,
            &self.shader,
            self.color_format,
            msaa_samples,
        );
    }

    /// `r_detailtextures`: draw the detail pass over textures that have a detail mapping.
    pub fn set_detail_enabled(&mut self, enabled: bool) {
        self.detail_enabled = enabled;
    }

    /// Number of map textures that currently have a detail texture bound.
    pub fn detail_texture_count(&self) -> usize {
        self.uploaded
            .as_ref()
            .map_or(0, |m| m.detail_bgs.iter().flatten().count())
    }

    /// Binds the detail textures of `<map>_detail.txt` to the uploaded map's textures (matched
    /// by texture name, case-insensitively). Replaces any previously bound set.
    pub fn set_detail_textures(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        details: &[cs_assets::detail::DetailTexture],
    ) {
        let Some(map) = &mut self.uploaded else {
            return;
        };
        let tables = map.cached_gamma_tables.clone();
        let mut bgs: Vec<Option<wgpu::BindGroup>> = Vec::with_capacity(map.textures_raw.len());
        for tex in &map.textures_raw {
            let found = details
                .iter()
                .find(|d| d.mapping.texture.eq_ignore_ascii_case(&tex.name));
            bgs.push(found.map(|d| {
                let view = upload_rgba_texture_mipmapped_with_config(
                    device,
                    queue,
                    &d.mapping.detail,
                    d.image.width.max(1),
                    d.image.height.max(1),
                    &d.image.rgba,
                    Some(&tables),
                    TextureUploadConfig::default(),
                );
                let scale = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("bsp_detail_scale"),
                    contents: bytemuck::bytes_of(&[
                        d.mapping.hscale,
                        d.mapping.vscale,
                        0.0f32,
                        0.0,
                    ]),
                    usage: wgpu::BufferUsages::UNIFORM,
                });
                device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(&d.mapping.detail),
                    layout: &self.detail_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.detail_sampler),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: scale.as_entire_binding(),
                        },
                    ],
                })
            }));
        }
        map.detail_bgs = bgs;
    }

    pub fn set_texture_filter(
        &mut self,
        device: &wgpu::Device,
        mode: TextureFilterMode,
        anisotropy: u16,
    ) {
        let aniso = anisotropy.clamp(1, 16);
        if self.filter_mode == mode && self.anisotropy == aniso {
            return;
        }
        self.filter_mode = mode;
        self.anisotropy = aniso;
        self.active_sampler = create_sampler(device, "bsp_tex_sampler", mode, aniso, false);
        if let Some(map) = &mut self.uploaded {
            map.tex_bgs = map
                .tex_views
                .iter()
                .enumerate()
                .map(|(i, view)| {
                    device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some(&format!("bsp_tex_bg_{i}")),
                        layout: &self.tex_bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Sampler(&self.active_sampler),
                            },
                        ],
                    })
                })
                .collect();
        }
    }

    pub fn clear_map(&mut self) {
        self.uploaded = None;
    }

    pub fn has_map(&self) -> bool {
        self.uploaded.is_some()
    }

    /// Creates a read-only texture view of the live BSP lightmap atlas (used by `RtxRenderer`
    /// so reflections and 1-bounce GI automatically reflect active lightstyles and dlights).
    pub fn lightmap_texture_view(&self) -> Option<wgpu::TextureView> {
        self.uploaded.as_ref().map(|u| {
            u.lightmap_tex
                .create_view(&wgpu::TextureViewDescriptor::default())
        })
    }

    pub fn upload_map(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, map: &BspMap) {
        let gpu_verts: Vec<GpuBspVertex> = map
            .render_vertices
            .iter()
            .map(|v| GpuBspVertex {
                position: v.position,
                normal: v.normal,
                uv: v.uv,
                lm_uv: v.lm_uv,
                alpha: v.alpha,
                flags: v.flags,
            })
            .collect();

        let vertex_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bsp_vertex_buf"),
            contents: bytemuck::cast_slice(&gpu_verts),
            usage: wgpu::BufferUsages::VERTEX,
        });

        let index_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bsp_index_buf"),
            contents: bytemuck::cast_slice(&map.render_indices),
            usage: wgpu::BufferUsages::INDEX,
        });

        let lm = &map.lightmap_atlas;
        let (lightmap_tex, lm_view) = create_rgba_texture(
            device,
            queue,
            "bsp_lightmap_atlas",
            lm.width,
            lm.height,
            &lm.rgba,
        );

        let global_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bsp_global_bg"),
            layout: &self.global_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&lm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::Sampler(&self.lightmap_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: self.lights_buf.as_entire_binding(),
                },
            ],
        });

        let default_gamma = GoldSrcGammaConfig::default().validated();
        let default_tables = GammaTables::build(default_gamma);
        let default_tex_cfg = TextureUploadConfig::default();

        let mut tex_views = Vec::with_capacity(map.textures.len());
        let mut tex_bgs = Vec::with_capacity(map.textures.len());
        for tex in &map.textures {
            let tex_cfg = TextureUploadConfig {
                alpha_weighted_mips: tex.alpha_test,
                ..default_tex_cfg
            };
            let view = upload_rgba_texture_mipmapped_with_config(
                device,
                queue,
                &tex.name,
                tex.width.max(1),
                tex.height.max(1),
                &tex.rgba,
                Some(&default_tables),
                tex_cfg,
            );
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(&tex.name),
                layout: &self.tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.active_sampler),
                    },
                ],
            });
            tex_views.push(view);
            tex_bgs.push(bg);
        }

        let (wv, world_raw_indices, world_spans) = map.build_world_face_meshes();
        let gpu_wv: Vec<GpuBspVertex> = wv
            .iter()
            .map(|v| GpuBspVertex {
                position: v.position,
                normal: v.normal,
                uv: v.uv,
                lm_uv: v.lm_uv,
                alpha: v.alpha,
                flags: v.flags,
            })
            .collect();
        let fallback_vert = GpuBspVertex::zeroed();
        let world_vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bsp_world_pvs_vbuf"),
            contents: if gpu_wv.is_empty() {
                bytemuck::bytes_of(&fallback_vert)
            } else {
                bytemuck::cast_slice(&gpu_wv)
            },
            usage: wgpu::BufferUsages::VERTEX,
        });
        let pvs_ibuf_cap = world_raw_indices.len().max(64);
        let pvs_ibuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bsp_pvs_ibuf"),
            size: (pvs_ibuf_cap * std::mem::size_of::<u32>()) as u64,
            usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mut submodel_wave_heights = vec![0.0f32; map.models.len()];
        for ent in &map.entities {
            if !ent.classname().eq_ignore_ascii_case("func_water") {
                continue;
            }
            let Some(sub) = ent
                .get("model")
                .and_then(|s| s.strip_prefix('*'))
                .and_then(|s| s.parse::<usize>().ok())
            else {
                continue;
            };
            let wh = ent
                .get_f32("WaveHeight")
                .or_else(|| ent.get_f32("waveheight"))
                .unwrap_or(0.0);
            if let Some(slot) = submodel_wave_heights.get_mut(sub)
                && wh.is_finite()
                && wh > 0.0
            {
                *slot = wh;
            }
        }

        let (sky_verts, sky_indices) = map.build_sky_face_mesh();
        let gpu_sky: Vec<GpuBspVertex> = sky_verts
            .iter()
            .map(|v| GpuBspVertex {
                position: v.position,
                normal: v.normal,
                uv: v.uv,
                lm_uv: v.lm_uv,
                alpha: v.alpha,
                flags: v.flags,
            })
            .collect();
        let sky_index_count = sky_indices.len() as u32;
        let sky_vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bsp_sky_mask_vbuf"),
            contents: if gpu_sky.is_empty() {
                bytemuck::bytes_of(&fallback_vert)
            } else {
                bytemuck::cast_slice(&gpu_sky)
            },
            usage: wgpu::BufferUsages::VERTEX,
        });
        let sky_ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("bsp_sky_mask_ibuf"),
            contents: if sky_indices.is_empty() {
                bytemuck::bytes_of(&0u32)
            } else {
                bytemuck::cast_slice(&sky_indices)
            },
            usage: wgpu::BufferUsages::INDEX,
        });

        let dlight_infos = map.build_face_dlight_infos();
        self.uploaded = Some(UploadedMap {
            vertex_buf,
            index_buf,
            batches: map.batches.clone(),
            global_bg,
            lightmap_tex,
            lightmap_atlas: lm.clone(),
            dlight_infos,
            prev_dlight_faces: Vec::new(),
            lighting: map.lighting.clone(),
            last_style_values: [1.0; 64],
            cached_gamma: default_gamma,
            cached_gamma_tables: default_tables,
            cached_tex_cfg: default_tex_cfg,
            cached_overbright: false,
            textures_raw: map.textures.clone(),
            tex_anim: map.build_texture_anim_table(),
            tex_views,
            tex_bgs,
            detail_bgs: Vec::new(),
            model_batches: group_batches_by_model(&map.batches),
            submodel_wave_heights,
            pvs_data: BspPvsData::from_map(map),
            world_vbuf,
            world_raw_indices,
            world_spans,
            pvs_ibuf,
            pvs_ibuf_cap,
            pvs_cached_leaf: usize::MAX,
            pvs_batches: Vec::new(),
            sky_vbuf,
            sky_ibuf,
            sky_index_count,
            pvs_scratch_pvs: Vec::new(),
            pvs_scratch_mask: Vec::new(),
            pvs_scratch_grouped: Vec::new(),
            pvs_scratch_indices: Vec::new(),
        });
    }

    pub fn update_lightstyles(&mut self, queue: &wgpu::Queue, style_values: &[f32; 64]) {
        let Some(map) = &mut self.uploaded else {
            return;
        };
        let dirty = map.lightmap_atlas.rebuild_with_dlights(
            &map.lighting,
            &map.dlight_infos,
            style_values,
            &map.last_style_values,
            &[],
            &mut map.prev_dlight_faces,
            &map.cached_gamma_tables,
            map.cached_overbright,
            false,
        );
        if dirty.is_empty() {
            return;
        }
        map.last_style_values = *style_values;
        let (uploaded_rects, uploaded_bytes) = upload_dirty_lightmap_rects(
            queue,
            &map.lightmap_tex,
            &map.lightmap_atlas,
            &dirty,
            &mut self.lightmap_upload_scratch,
        );
        self.frame_upload_bytes += uploaded_bytes;
        self.last_lightmap_metrics = LightmapUploadMetrics {
            dirty_faces: dirty.len(),
            uploaded_rects,
            uploaded_bytes,
        };
    }

    /// Synchronize texture `texgammatable` + POT mipmaps, `R_BuildLightMap` gamma LUTs,
    /// `gl_overbright`, animated lightstyles, and CPU `R_AddDynamicLights`.
    #[allow(clippy::too_many_arguments)]
    pub fn sync_gamma_and_lighting(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        style_values: &[f32; 64],
        gamma_cfg: GoldSrcGammaConfig,
        gl_overbright: bool,
        tex_cfg: TextureUploadConfig,
        dlights: &[BspDlight],
    ) {
        let Some(map) = &mut self.uploaded else {
            return;
        };
        let gamma_cfg = gamma_cfg.validated();
        let gamma_changed = map.cached_gamma != gamma_cfg;
        if gamma_changed {
            map.cached_gamma_tables = GammaTables::build(gamma_cfg);
            map.cached_gamma = gamma_cfg;
        }
        let tex_changed = gamma_changed || map.cached_tex_cfg != tex_cfg;
        let overbright_changed = map.cached_overbright != gl_overbright;

        if tex_changed {
            map.tex_views.clear();
            map.tex_bgs.clear();
            for tex in &map.textures_raw {
                let per_tex_cfg = TextureUploadConfig {
                    alpha_weighted_mips: tex.alpha_test,
                    ..tex_cfg
                };
                let view = upload_rgba_texture_mipmapped_with_config(
                    device,
                    queue,
                    &tex.name,
                    tex.width.max(1),
                    tex.height.max(1),
                    &tex.rgba,
                    Some(&map.cached_gamma_tables),
                    per_tex_cfg,
                );
                let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(&tex.name),
                    layout: &self.tex_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.active_sampler),
                        },
                    ],
                });
                map.tex_views.push(view);
                map.tex_bgs.push(bg);
            }
            map.cached_tex_cfg = tex_cfg;
        }

        let force_all = gamma_changed || overbright_changed;
        let dirty = map.lightmap_atlas.rebuild_with_dlights(
            &map.lighting,
            &map.dlight_infos,
            style_values,
            &map.last_style_values,
            dlights,
            &mut map.prev_dlight_faces,
            &map.cached_gamma_tables,
            gl_overbright,
            force_all,
        );
        map.last_style_values = *style_values;
        map.cached_overbright = gl_overbright;
        if !dirty.is_empty() {
            let (uploaded_rects, uploaded_bytes) = upload_dirty_lightmap_rects(
                queue,
                &map.lightmap_tex,
                &map.lightmap_atlas,
                &dirty,
                &mut self.lightmap_upload_scratch,
            );
            self.last_lightmap_metrics = LightmapUploadMetrics {
                dirty_faces: dirty.len(),
                uploaded_rects,
                uploaded_bytes,
            };
            self.frame_upload_bytes += uploaded_bytes;
        } else {
            self.last_lightmap_metrics = LightmapUploadMetrics::default();
        }
    }

    pub fn set_skip_submodels(&mut self, skip: bool) {
        self.skip_submodels = skip;
    }

    pub fn prepare_entities(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draws: &[&BrushDraw],
        time_sec: f32,
    ) -> Vec<PreparedBrushEntity> {
        let mut prepared = Vec::with_capacity(draws.len());
        self.prepare_entities_iter(
            device,
            queue,
            draws.iter().copied(),
            draws.len(),
            time_sec,
            |e| {
                prepared.push(e);
            },
        );
        prepared
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_entities_split_into(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        solid_draws: &[BrushDraw],
        trans_draws: &[BrushDraw],
        time_sec: f32,
        out_solid: &mut Vec<PreparedBrushEntity>,
        out_trans: &mut Vec<PreparedBrushEntity>,
    ) {
        out_solid.clear();
        out_trans.clear();
        let total = solid_draws.len() + trans_draws.len();
        self.prepare_entities_iter(
            device,
            queue,
            solid_draws.iter().chain(trans_draws.iter()),
            total,
            time_sec,
            |e| {
                if e.is_opaque() {
                    out_solid.push(e);
                } else {
                    out_trans.push(e);
                }
            },
        );
    }

    fn prepare_entities_iter<'a>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        draws: impl Iterator<Item = &'a BrushDraw>,
        count_hint: usize,
        time_sec: f32,
        mut emit: impl FnMut(PreparedBrushEntity),
    ) {
        let Some(map) = &self.uploaded else {
            return;
        };
        let needed = count_hint + 1;
        if needed > self.ent_cap {
            self.ent_cap = needed.next_power_of_two();
            let (buf, bg) =
                create_entity_buffer(device, &self.ent_bgl, self.ent_cap, self.ent_stride);
            self.ent_buf = buf;
            self.ent_bg = bg;
        }
        let stride = self.ent_stride as usize;
        self.ent_scratch_bytes.clear();
        self.ent_scratch_bytes.resize(count_hint * stride, 0);
        let mut written_slots = 0usize;
        for (i, d) in draws.enumerate() {
            let submodel = d.submodel as usize;
            if map
                .model_batches
                .get(submodel)
                .is_none_or(|b| b.is_empty() || submodel == 0)
            {
                continue;
            }
            let (color, mode) = entity_shader_params(d.mode, d.blend, d.amt, d.color);
            let scroll = d.scroll_speed * time_sec;
            let wave_h = map
                .submodel_wave_heights
                .get(submodel)
                .copied()
                .unwrap_or(0.0);
            let u = EntityUniforms {
                model: d.matrix.to_cols_array_2d(),
                color,
                params: [mode, scroll, wave_h, entity_render_flags(d.mode)],
            };
            let off = i * stride;
            if off + stride > self.ent_scratch_bytes.len() {
                self.ent_scratch_bytes.resize(off + stride, 0);
            }
            let raw = bytemuck::bytes_of(&u);
            self.ent_scratch_bytes[off..off + raw.len()].copy_from_slice(raw);
            written_slots = written_slots.max(i + 1);
            emit(PreparedBrushEntity {
                slot: i as u32 + 1,
                submodel,
                mode: d.mode,
                solid: d.solid,
                frame: d.frame,
            });
        }
        let upload_len = written_slots * stride;
        if upload_len > 0 {
            queue.write_buffer(
                &self.ent_buf,
                self.ent_stride,
                &self.ent_scratch_bytes[..upload_len],
            );
            self.frame_upload_bytes += upload_len as u64;
        }
    }

    pub fn draw_entities<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        prepared: &[PreparedBrushEntity],
        time_sec: f32,
    ) {
        let _ = self.draw_entities_counted(pass, prepared, time_sec);
    }

    pub(crate) fn draw_entities_counted<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        prepared: &[PreparedBrushEntity],
        time_sec: f32,
    ) -> usize {
        let Some(map) = &self.uploaded else {
            return 0;
        };
        let mut draw_calls = 0usize;
        pass.set_bind_group(0, &map.global_bg, &[]);
        pass.set_vertex_buffer(0, map.vertex_buf.slice(..));
        pass.set_index_buffer(map.index_buf.slice(..), wgpu::IndexFormat::Uint32);
        for p in prepared {
            let Some(batch_ids) = map.model_batches.get(p.submodel) else {
                continue;
            };
            pass.set_bind_group(2, &self.ent_bg, &[p.slot * self.ent_stride as u32]);
            for &bi in batch_ids {
                let batch = &map.batches[bi];
                let pipe = match p.mode {
                    EntRenderMode::Normal => match batch.render_mode {
                        RenderMode::Normal => &self.opaque_pipeline,
                        RenderMode::AlphaTest => &self.alphatest_pipeline,
                        RenderMode::Transparent => &self.transparent_pipeline,
                        RenderMode::Additive => &self.additive_pipeline,
                    },
                    EntRenderMode::TransAlpha => &self.alphatest_pipeline,
                    EntRenderMode::TransAdd => &self.add_one_pipeline,
                    EntRenderMode::TransColor
                    | EntRenderMode::TransTexture
                    | EntRenderMode::Glow => &self.transparent_pipeline,
                };
                pass.set_pipeline(pipe);
                let resolved_tex = map.tex_anim.resolve(batch.texture_index, time_sec, p.frame);
                if let Some(bg) = map.tex_bgs.get(resolved_tex) {
                    pass.set_bind_group(1, bg, &[]);
                    pass.draw_indexed(
                        batch.first_index..batch.first_index + batch.index_count,
                        0,
                        0..1,
                    );
                    draw_calls += 1;
                }
            }
        }
        draw_calls
    }

    pub fn prepare_world_pvs(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        camera_pos: Vec3,
        r_vis: bool,
    ) {
        let Some(map) = &mut self.uploaded else {
            return;
        };
        if !r_vis || map.world_raw_indices.is_empty() {
            return;
        }
        let leaf = map.pvs_data.find_leaf(camera_pos);
        if leaf == map.pvs_cached_leaf {
            return;
        }
        map.pvs_cached_leaf = leaf;
        map.pvs_batches.clear();

        if !map.pvs_data.visible_faces_into(
            leaf,
            map.world_spans.len(),
            &mut map.pvs_scratch_pvs,
            &mut map.pvs_scratch_mask,
        ) {
            return;
        }
        map.pvs_scratch_grouped.clear();
        for (fi, span_opt) in map.world_spans.iter().enumerate() {
            if !map.pvs_scratch_mask.get(fi).copied().unwrap_or(false) {
                continue;
            }
            let Some(span) = span_opt else {
                continue;
            };
            let rank = match span.render_mode {
                RenderMode::Normal => 0,
                RenderMode::AlphaTest => 1,
                RenderMode::Transparent => 2,
                RenderMode::Additive => 3,
            };
            map.pvs_scratch_grouped.push((
                rank,
                span.texture_index,
                span.render_mode,
                span.first_index,
                span.index_count,
            ));
        }
        map.pvs_scratch_grouped.sort_unstable_by_key(|g| (g.0, g.1));

        map.pvs_scratch_indices.clear();
        for &(_, tex_idx, mode, first_index, index_count) in &map.pvs_scratch_grouped {
            let start = first_index as usize;
            let end = start + index_count as usize;
            let dst_first = map.pvs_scratch_indices.len() as u32;
            map.pvs_scratch_indices
                .extend_from_slice(&map.world_raw_indices[start..end]);
            if let Some(last) = map.pvs_batches.last_mut()
                && last.0 == mode
                && last.1 == tex_idx
                && last.2 + last.3 == dst_first
            {
                last.3 += index_count;
            } else {
                map.pvs_batches
                    .push((mode, tex_idx, dst_first, index_count));
            }
        }
        if map.pvs_scratch_indices.len() > map.pvs_ibuf_cap {
            map.pvs_ibuf_cap = map.pvs_scratch_indices.len().next_power_of_two();
            map.pvs_ibuf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bsp_pvs_ibuf"),
                size: (map.pvs_ibuf_cap * std::mem::size_of::<u32>()) as u64,
                usage: wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !map.pvs_scratch_indices.is_empty() {
            queue.write_buffer(
                &map.pvs_ibuf,
                0,
                bytemuck::cast_slice(&map.pvs_scratch_indices),
            );
            self.frame_upload_bytes +=
                (map.pvs_scratch_indices.len() * std::mem::size_of::<u32>()) as u64;
        }
    }

    /// Writes the per-frame uniform buffers (view/fog/gamma terms and the packed lights).
    fn write_frame_uniforms(&self, queue: &wgpu::Queue, params: &BspDrawParams) {
        let (fog_rgb, fog_density) = params.fog.unwrap_or(([0.0, 0.0, 0.0], 0.0));
        let uniforms = BspUniforms {
            view_proj: params.view_proj.to_cols_array_2d(),
            camera_pos: [
                params.camera_pos.x,
                params.camera_pos.y,
                params.camera_pos.z,
                1.0,
            ],
            fog_color_density: [fog_rgb[0], fog_rgb[1], fog_rgb[2], fog_density],
            gamma_params: [
                if params.gl_overbright { 1.0 } else { 0.0 },
                params.texgamma,
                params.brightness,
                if params.software_mode { 1.0 } else { 0.0 },
            ],
            misc_params: [
                params.time_sec,
                params.debug_mode,
                params.wave_height,
                self.alpha_min,
            ],
        };
        queue.write_buffer(&self.uniform_buf, 0, bytemuck::bytes_of(&uniforms));
        queue.write_buffer(&self.lights_buf, 0, bytemuck::bytes_of(&params.lights));
    }

    /// Whole world in one go (opaque, then translucent). The scene renderer calls the two halves
    /// separately so opaque studio models land between them; this is for single-pass callers.
    pub fn draw<'a>(
        &'a self,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'a>,
        params: &BspDrawParams,
        hidden_models: &[usize],
    ) -> BspRenderStats {
        let opaque = self.draw_world(queue, pass, params, hidden_models, WorldPassKind::Opaque);
        let translucent = self.draw_world(
            queue,
            pass,
            params,
            hidden_models,
            WorldPassKind::Translucent,
        );
        BspRenderStats {
            draw_calls: opaque.draw_calls + translucent.draw_calls,
            triangles: opaque.triangles + translucent.triangles,
        }
    }

    /// Depth-only draw of the world's `sky` faces (CONTENTS_SKY brush faces). Issued before the
    /// world so geometry the PVS keeps visible behind a sky roof fails the depth test and the
    /// skybox drawn first stays visible there (GAP-136). Writes no colour.
    pub fn draw_sky_mask<'a>(
        &'a self,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'a>,
        params: &BspDrawParams,
    ) -> BspRenderStats {
        let none = BspRenderStats {
            draw_calls: 0,
            triangles: 0,
        };
        let Some(map) = &self.uploaded else {
            return none;
        };
        let Some(tex_bg) = map.tex_bgs.first() else {
            return none;
        };
        if map.sky_index_count == 0 {
            return none;
        }
        self.write_frame_uniforms(queue, params);
        pass.set_pipeline(&self.sky_mask_pipeline);
        pass.set_bind_group(0, &map.global_bg, &[]);
        pass.set_bind_group(1, tex_bg, &[]);
        pass.set_bind_group(2, &self.ent_bg, &[0]);
        pass.set_vertex_buffer(0, map.sky_vbuf.slice(..));
        pass.set_index_buffer(map.sky_ibuf.slice(..), wgpu::IndexFormat::Uint32);
        pass.draw_indexed(0..map.sky_index_count, 0, 0..1);
        BspRenderStats {
            draw_calls: 1,
            triangles: (map.sky_index_count / 3) as usize,
        }
    }

    /// Draws the opaque or the translucent half of the world geometry (the opaque half is
    /// followed by the detail-texture pass when `r_detailtextures` is on).
    pub fn draw_world<'a>(
        &'a self,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'a>,
        params: &BspDrawParams,
        hidden_models: &[usize],
        kind: WorldPassKind,
    ) -> BspRenderStats {
        let mut stats = self.draw_world_base(queue, pass, params, hidden_models, kind);
        if kind == WorldPassKind::Opaque {
            stats.draw_calls += self.draw_detail_pass(pass, params, hidden_models);
        }
        stats
    }

    fn draw_world_base<'a>(
        &'a self,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'a>,
        params: &BspDrawParams,
        hidden_models: &[usize],
        kind: WorldPassKind,
    ) -> BspRenderStats {
        let Some(map) = &self.uploaded else {
            return BspRenderStats {
                draw_calls: 0,
                triangles: 0,
            };
        };

        self.write_frame_uniforms(queue, params);

        pass.set_bind_group(0, &map.global_bg, &[]);
        pass.set_bind_group(2, &self.ent_bg, &[0]);

        if params.r_vis && !map.pvs_batches.is_empty() && self.skip_submodels {
            pass.set_vertex_buffer(0, map.world_vbuf.slice(..));
            pass.set_index_buffer(map.pvs_ibuf.slice(..), wgpu::IndexFormat::Uint32);
            let mut last_mode: Option<RenderMode> = None;
            let mut calls = 0usize;
            let mut indices = 0usize;
            for (mode, tex_idx, first, count) in select_pvs_batches(&map.pvs_batches, kind) {
                if last_mode != Some(mode) {
                    pass.set_pipeline(self.pipeline_for(mode));
                    last_mode = Some(mode);
                }
                let resolved_tex = map.tex_anim.resolve(tex_idx, params.time_sec, 0.0);
                if let Some(bg) = map.tex_bgs.get(resolved_tex) {
                    pass.set_bind_group(1, bg, &[]);
                    pass.draw_indexed(first..first + count, 0, 0..1);
                    calls += 1;
                    indices += count as usize;
                }
            }
            return BspRenderStats {
                draw_calls: calls,
                triangles: indices / 3,
            };
        }

        pass.set_vertex_buffer(0, map.vertex_buf.slice(..));
        pass.set_index_buffer(map.index_buf.slice(..), wgpu::IndexFormat::Uint32);

        let mut last_mode: Option<RenderMode> = None;
        let mut calls = 0usize;
        let mut indices = 0usize;
        for bi in select_world_batches(&map.batches, self.skip_submodels, hidden_models, kind) {
            let batch = &map.batches[bi];
            if last_mode != Some(batch.render_mode) {
                pass.set_pipeline(self.pipeline_for(batch.render_mode));
                last_mode = Some(batch.render_mode);
            }
            let resolved_tex = map
                .tex_anim
                .resolve(batch.texture_index, params.time_sec, 0.0);
            if let Some(bg) = map.tex_bgs.get(resolved_tex) {
                pass.set_bind_group(1, bg, &[]);
                pass.draw_indexed(
                    batch.first_index..batch.first_index + batch.index_count,
                    0,
                    0..1,
                );
                calls += 1;
                indices += batch.index_count as usize;
            }
        }

        BspRenderStats {
            draw_calls: calls,
            triangles: indices / 3,
        }
    }

    /// Retail detail-texture pass: re-draws the opaque batches whose texture has a detail
    /// mapping with the detail image modulating (2x) the already lit surface. Returns the
    /// number of draw calls issued.
    fn draw_detail_pass<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        params: &BspDrawParams,
        hidden_models: &[usize],
    ) -> usize {
        let Some(map) = &self.uploaded else {
            return 0;
        };
        if !self.detail_enabled || map.detail_bgs.iter().all(Option::is_none) {
            return 0;
        }
        pass.set_pipeline(&self.detail_pipeline);
        pass.set_bind_group(0, &map.global_bg, &[]);
        pass.set_bind_group(2, &self.ent_bg, &[0]);
        let mut calls = 0usize;
        if params.r_vis && !map.pvs_batches.is_empty() && self.skip_submodels {
            pass.set_vertex_buffer(0, map.world_vbuf.slice(..));
            pass.set_index_buffer(map.pvs_ibuf.slice(..), wgpu::IndexFormat::Uint32);
            for &(mode, tex_idx, first, count) in &map.pvs_batches {
                if mode != RenderMode::Normal {
                    continue;
                }
                let resolved = map.tex_anim.resolve(tex_idx, params.time_sec, 0.0);
                if let Some(Some(bg)) = map.detail_bgs.get(resolved) {
                    pass.set_bind_group(1, bg, &[]);
                    pass.draw_indexed(first..first + count, 0, 0..1);
                    calls += 1;
                }
            }
            return calls;
        }
        pass.set_vertex_buffer(0, map.vertex_buf.slice(..));
        pass.set_index_buffer(map.index_buf.slice(..), wgpu::IndexFormat::Uint32);
        for batch in &map.batches {
            if batch.render_mode != RenderMode::Normal
                || (batch.model_index != 0
                    && (self.skip_submodels || hidden_models.contains(&batch.model_index)))
            {
                continue;
            }
            let resolved = map
                .tex_anim
                .resolve(batch.texture_index, params.time_sec, 0.0);
            if let Some(Some(bg)) = map.detail_bgs.get(resolved) {
                pass.set_bind_group(1, bg, &[]);
                pass.draw_indexed(
                    batch.first_index..batch.first_index + batch.index_count,
                    0,
                    0..1,
                );
                calls += 1;
            }
        }
        calls
    }

    fn pipeline_for(&self, mode: RenderMode) -> &wgpu::RenderPipeline {
        match mode {
            RenderMode::Normal => &self.opaque_pipeline,
            RenderMode::AlphaTest => &self.alphatest_pipeline,
            RenderMode::Transparent => &self.transparent_pipeline,
            RenderMode::Additive => &self.additive_pipeline,
        }
    }
}

fn build_all_pipelines(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
) -> (
    wgpu::RenderPipeline,
    wgpu::RenderPipeline,
    wgpu::RenderPipeline,
    wgpu::RenderPipeline,
    wgpu::RenderPipeline,
) {
    let opaque_pipeline = build_pipeline(
        device,
        layout,
        shader,
        color_format,
        msaa_samples,
        "bsp_opaque",
        Some(wgpu::Face::Back),
        None,
        true,
    );
    let alphatest_pipeline = build_pipeline(
        device,
        layout,
        shader,
        color_format,
        msaa_samples,
        "bsp_alphatest",
        None,
        None,
        true,
    );
    let transparent_pipeline = build_pipeline(
        device,
        layout,
        shader,
        color_format,
        msaa_samples,
        "bsp_transparent",
        None,
        Some(wgpu::BlendState::ALPHA_BLENDING),
        false,
    );
    let additive_pipeline = build_pipeline(
        device,
        layout,
        shader,
        color_format,
        msaa_samples,
        "bsp_additive",
        None,
        Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::SrcAlpha,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::OVER,
        }),
        false,
    );
    let add_one_pipeline = build_pipeline(
        device,
        layout,
        shader,
        color_format,
        msaa_samples,
        "bsp_add_one",
        None,
        Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent::OVER,
        }),
        false,
    );
    (
        opaque_pipeline,
        alphatest_pipeline,
        transparent_pipeline,
        additive_pipeline,
        add_one_pipeline,
    )
}

/// Depth-only pipeline for the world's sky faces: no colour output, writes depth so everything
/// the PVS keeps visible behind a sky roof is rejected (GAP-136). Two-sided: the roof can be
/// seen from either side of its brush.
fn build_sky_mask_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("bsp_sky_mask"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuBspVertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x3,
                    1 => Float32x3,
                    2 => Float32x2,
                    3 => Float32x2,
                    4 => Float32,
                    5 => Uint32,
                ],
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_depth_only"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: color_format,
                blend: None,
                write_mask: wgpu::ColorWrites::empty(),
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: msaa_samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview_mask: None,
        cache: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn build_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
    label: &str,
    cull_mode: Option<wgpu::Face>,
    blend: Option<wgpu::BlendState>,
    depth_write: bool,
) -> wgpu::RenderPipeline {
    build_pipeline_ex(
        device,
        layout,
        shader,
        color_format,
        msaa_samples,
        label,
        cull_mode,
        blend,
        depth_write,
        "fs_main",
        wgpu::CompareFunction::Less,
    )
}

/// Detail pass pipeline: `GL_DST_COLOR, GL_SRC_COLOR` blend, `LEQUAL` depth, no depth write.
fn build_detail_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
) -> wgpu::RenderPipeline {
    build_pipeline_ex(
        device,
        layout,
        shader,
        color_format,
        msaa_samples,
        "bsp_detail",
        Some(wgpu::Face::Back),
        Some(wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Dst,
                dst_factor: wgpu::BlendFactor::Src,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::Zero,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        }),
        false,
        "fs_detail",
        wgpu::CompareFunction::LessEqual,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_pipeline_ex(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
    label: &str,
    cull_mode: Option<wgpu::Face>,
    blend: Option<wgpu::BlendState>,
    depth_write: bool,
    fragment_entry: &str,
    depth_compare: wgpu::CompareFunction,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<GpuBspVertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x3,
                    1 => Float32x3,
                    2 => Float32x2,
                    3 => Float32x2,
                    4 => Float32,
                    5 => Uint32,
                ],
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(fragment_entry),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: color_format,
                blend,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth32Float,
            depth_write_enabled: Some(depth_write),
            depth_compare: Some(depth_compare),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: msaa_samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview_mask: None,
        cache: None,
    })
}

/// Coalesce horizontally adjacent dirty lightmap rectangles on the same atlas shelf without
/// inflating uploaded pixels, keeping GPU staging traffic tight (`< 8 KiB` per gunshot).
pub fn coalesce_dirty_lightmap_rects(dirty: &[(u32, u32, u32, u32)]) -> Vec<(u32, u32, u32, u32)> {
    let mut rects: Vec<(u32, u32, u32, u32)> = dirty
        .iter()
        .copied()
        .filter(|&(_, _, w, h)| w > 0 && h > 0)
        .collect();
    if rects.len() <= 1 {
        return rects;
    }
    rects.sort_unstable_by_key(|&(x, y, _, _)| (y, x));
    let mut merged: Vec<(u32, u32, u32, u32)> = Vec::with_capacity(rects.len());
    for r in rects {
        if let Some(last) = merged.last_mut()
            && last.1 == r.1
            && last.3 == r.3
            && r.0 <= last.0.saturating_add(last.2).saturating_add(2)
        {
            let right = last.0.saturating_add(last.2).max(r.0.saturating_add(r.2));
            last.2 = right - last.0;
        } else {
            merged.push(r);
        }
    }
    merged
}

/// Pack a dirty `(x, y, w, h)` region from `atlas` into a tight contiguous RGBA slice
/// (`w * h * 4` bytes, `bytes_per_row = 4 * w`) reusing `scratch`.
pub fn pack_dirty_lightmap_rect(
    atlas: &LightmapAtlas,
    rect: (u32, u32, u32, u32),
    scratch: &mut Vec<u8>,
) -> Option<(u32, u32, u32, u32)> {
    let (x, y, w, h) = rect;
    let aw = atlas.width;
    let ah = atlas.height;
    if w == 0 || h == 0 || x >= aw || y >= ah {
        return None;
    }
    let cw = w.min(aw - x);
    let ch = h.min(ah - y);
    let row_bytes = (cw as usize) * 4;
    let total_bytes = row_bytes * (ch as usize);
    let last_row_end = ((((y + ch - 1) * aw + x) * 4) as usize) + row_bytes;
    if last_row_end > atlas.rgba.len() {
        return None;
    }
    scratch.clear();
    scratch.reserve(total_bytes);
    for row in 0..ch {
        let src_start = (((y + row) * aw + x) * 4) as usize;
        scratch.extend_from_slice(&atlas.rgba[src_start..src_start + row_bytes]);
    }
    Some((x, y, cw, ch))
}

fn upload_dirty_lightmap_rects(
    queue: &wgpu::Queue,
    lightmap_tex: &wgpu::Texture,
    atlas: &LightmapAtlas,
    dirty: &[(u32, u32, u32, u32)],
    scratch: &mut Vec<u8>,
) -> (usize, u64) {
    let coalesced = coalesce_dirty_lightmap_rects(dirty);
    let mut uploaded_rects = 0usize;
    let mut uploaded_bytes = 0u64;
    for rect in coalesced {
        let Some((x, y, w, h)) = pack_dirty_lightmap_rect(atlas, rect, scratch) else {
            continue;
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: lightmap_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            scratch,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * w),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        uploaded_rects += 1;
        uploaded_bytes += scratch.len() as u64;
    }
    (uploaded_rects, uploaded_bytes)
}

fn create_rgba_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> (wgpu::Texture, wgpu::TextureView) {
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4 * width),
            rows_per_image: Some(height),
        },
        size,
    );
    let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
    (tex, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(model_index: usize) -> RenderBatch {
        RenderBatch {
            texture_index: 0,
            render_mode: RenderMode::Normal,
            model_index,
            first_index: 0,
            index_count: 3,
        }
    }

    fn batch_mode(model_index: usize, mode: RenderMode, first: u32) -> RenderBatch {
        RenderBatch {
            render_mode: mode,
            first_index: first,
            ..batch(model_index)
        }
    }

    #[test]
    fn gap_136_world_batches_split_into_opaque_then_translucent_halves() {
        let batches = vec![
            batch_mode(0, RenderMode::Normal, 0),
            batch_mode(0, RenderMode::Transparent, 3), // water
            batch_mode(0, RenderMode::AlphaTest, 6),
            batch_mode(0, RenderMode::Additive, 9),
            batch_mode(2, RenderMode::Normal, 12), // brush submodel
            batch_mode(3, RenderMode::Transparent, 15),
        ];
        // Entity-driven frame (`skip_submodels`): submodels belong to `draw_entities`.
        let opaque = select_world_batches(&batches, true, &[], WorldPassKind::Opaque);
        let translucent = select_world_batches(&batches, true, &[], WorldPassKind::Translucent);
        assert_eq!(opaque, vec![0, 2]);
        assert_eq!(translucent, vec![1, 3]);
        // Together they cover every model-0 batch exactly once.
        let mut all: Vec<usize> = opaque.iter().chain(&translucent).copied().collect();
        all.sort_unstable();
        assert_eq!(all, vec![0, 1, 2, 3]);
        // Baked-in fallback (no entity scene): visible submodels join, hidden ones do not.
        let opaque = select_world_batches(&batches, false, &[3], WorldPassKind::Opaque);
        let translucent = select_world_batches(&batches, false, &[3], WorldPassKind::Translucent);
        assert_eq!(opaque, vec![0, 2, 4]);
        assert_eq!(translucent, vec![1, 3]);
    }

    #[test]
    fn gap_136_pvs_batches_keep_order_inside_each_half() {
        let pvs = vec![
            (RenderMode::Normal, 4, 0, 6),
            (RenderMode::AlphaTest, 5, 6, 6),
            (RenderMode::Transparent, 7, 12, 3),
            (RenderMode::Additive, 8, 15, 3),
        ];
        let opaque = select_pvs_batches(&pvs, WorldPassKind::Opaque);
        let translucent = select_pvs_batches(&pvs, WorldPassKind::Translucent);
        assert_eq!(opaque, pvs[..2].to_vec());
        assert_eq!(translucent, pvs[2..].to_vec());
        assert_eq!(world_pass_of(RenderMode::AlphaTest), WorldPassKind::Opaque);
        assert_eq!(
            world_pass_of(RenderMode::Additive),
            WorldPassKind::Translucent
        );
    }

    #[test]
    fn batches_group_by_model_index() {
        let batches = vec![batch(0), batch(2), batch(0), batch(1), batch(2)];
        assert_eq!(
            group_batches_by_model(&batches),
            vec![vec![0, 2], vec![3], vec![1, 4]]
        );
        assert_eq!(group_batches_by_model(&[]), vec![Vec::<usize>::new()]);
    }

    #[test]
    fn entity_shader_params_follow_r_set_render_mode() {
        let (_, m) = entity_shader_params(EntRenderMode::Normal, 0.2, 0.2, [0.5; 3]);
        assert_eq!(m, ENT_MODE_WORLD);

        let (c, m) = entity_shader_params(EntRenderMode::TransColor, 0.9, 0.25, [0.2, 0.4, 0.6]);
        assert_eq!(m, ENT_MODE_TRANS_COLOR);
        assert_eq!(c, [0.2, 0.4, 0.6, 0.25]);

        let (c, m) = entity_shader_params(EntRenderMode::TransAdd, 0.6, 0.1, [1.0; 3]);
        assert_eq!(m, ENT_MODE_ADD);
        assert_eq!(c[3], 0.6);

        let (_, m) = entity_shader_params(EntRenderMode::TransAlpha, 0.5, 0.5, [1.0; 3]);
        assert_eq!(m, ENT_MODE_TRANS_ALPHA);

        for (mode, expected) in [
            (EntRenderMode::TransTexture, ENT_MODE_BLEND),
            (EntRenderMode::Glow, ENT_MODE_GLOW),
        ] {
            let (c, m) = entity_shader_params(mode, 0.4, 0.8, [1.0; 3]);
            assert_eq!(m, expected);
            assert_eq!(c[3], 0.4);
        }
    }

    #[test]
    fn r_turbsin_water_warp_matches_xash_warpsin() {
        assert_eq!(R_TURBSIN[0], 0.0);
        assert_eq!(R_TURBSIN[64], 4.0);
        assert_eq!(R_TURBSIN[192], -4.0);
        assert!(R_TURBSIN.iter().all(|&v| (-4.0..=4.0).contains(&v)));
        // Negative index wraps identically to C `(int)(v) & 255`.
        assert_eq!(turbsin_sample(-1.0), R_TURBSIN[255]);
        assert_eq!(turbsin_sample(-64.9), R_TURBSIN[192]);

        let uv = water_warp_uv([0.5, 0.25], [64.0, 64.0], 1.25);
        assert!((uv[0] - 0.5).abs() <= 4.0 / 64.0 + 1e-6);
        assert!((uv[1] - 0.25).abs() <= 4.0 / 64.0 + 1e-6);
        assert_ne!(uv, [0.5, 0.25]);

        let above = water_wave_offset([10.0, 20.0, 0.0], 0.5, 2.0, 64.0);
        let below = water_wave_offset([10.0, 20.0, 0.0], 0.5, 2.0, -64.0);
        assert!((above + below).abs() < 1e-5 && above > 0.0);
    }

    #[test]
    fn dirty_lightmap_rect_packing_is_tight_and_coalesces_adjacent_rects() {
        let atlas_w = 1024u32;
        let atlas_h = 1024u32;
        let mut rgba = vec![0u8; (atlas_w * atlas_h * 4) as usize];
        // Paint unique markers in two adjacent rects (10, 20, 8, 6) and (18, 20, 10, 6) plus a separate rect.
        for y in 20..26 {
            for x in 10..28 {
                let off = ((y * atlas_w + x) * 4) as usize;
                rgba[off] = (x & 0xFF) as u8;
                rgba[off + 1] = (y & 0xFF) as u8;
                rgba[off + 2] = 0xAA;
                rgba[off + 3] = 0xFF;
            }
        }
        let atlas = cs_assets::bsp::LightmapAtlas {
            width: atlas_w,
            height: atlas_h,
            rgba,
            packed_faces: 3,
        };
        let coalesced =
            coalesce_dirty_lightmap_rects(&[(18, 20, 10, 6), (10, 20, 8, 6), (100, 40, 12, 12)]);
        assert_eq!(coalesced, vec![(10, 20, 18, 6), (100, 40, 12, 12)]);

        let mut scratch = Vec::new();
        let mut total_bytes = 0usize;
        for &(x, y, w, h) in &coalesced {
            pack_dirty_lightmap_rect(&atlas, (x, y, w, h), &mut scratch);
            assert_eq!(scratch.len(), (w * h * 4) as usize);
            total_bytes += scratch.len();
            if x == 10 && y == 20 {
                // Verify exact pixel at local (5, 3) -> atlas (15, 23).
                let idx = ((3 * w + 5) * 4) as usize;
                assert_eq!(&scratch[idx..idx + 4], &[15, 23, 0xAA, 0xFF]);
            }
        }
        assert!(
            total_bytes < 2048,
            "expected tight upload, got {total_bytes} B"
        );
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn steam_de_dust2_dlight_gpu_upload_under_8kib() {
        let root = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
        if !root.join("cstrike").is_dir() {
            return;
        }
        let Ok(vfs) = cs_vfs::Vfs::discover(Some(root), cs_vfs::VfsConfig::default()) else {
            return;
        };
        let Ok(map) = BspMap::load(&vfs, "de_dust2") else {
            return;
        };
        let _gpu = crate::render::headless_gpu_test_lock();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            }))
        else {
            return;
        };
        let Ok((device, queue)) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        else {
            return;
        };

        let mut bsp = BspRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        bsp.upload_map(&device, &queue, &map);
        let styles = [1.0f32; 64];
        let gamma = GoldSrcGammaConfig::default();
        let tex_cfg = TextureUploadConfig::default();
        // Prime steady state first so initial gamma/style sync is complete.
        bsp.sync_gamma_and_lighting(&device, &queue, &styles, gamma, false, tex_cfg, &[]);

        let spawn = map
            .entities
            .iter()
            .find(|e| e.get("classname") == Some("info_player_start"))
            .and_then(|e| e.get_vec3("origin"))
            .unwrap_or(Vec3::ZERO);
        let shot = BspDlight {
            origin: spawn + Vec3::new(0.0, 0.0, 32.0),
            radius: 180.0,
            minlight: 0.0,
            color: [255, 196, 96],
        };
        bsp.sync_gamma_and_lighting(
            &device,
            &queue,
            &styles,
            gamma,
            false,
            tex_cfg,
            std::slice::from_ref(&shot),
        );
        let m = bsp.last_lightmap_metrics();
        assert!(
            m.dirty_faces > 0 && m.dirty_faces < 15,
            "de_dust2 180u shot dirty_faces must be < 15, got {}",
            m.dirty_faces
        );
        assert!(
            m.uploaded_bytes > 0 && m.uploaded_bytes < 8192,
            "de_dust2 180u shot GPU lightmap upload must be < 8 KiB, got {} bytes",
            m.uploaded_bytes
        );
    }
}

#[cfg(test)]
mod gap_137_tests {
    use super::*;

    #[test]
    fn gap_137_translucent_brush_modes_render_unlit_and_additive_glow_skip_fog() {
        for mode in [
            EntRenderMode::TransColor,
            EntRenderMode::TransAdd,
            EntRenderMode::TransTexture,
            EntRenderMode::Glow,
        ] {
            assert_eq!(
                entity_render_flags(mode) as u32 & 1,
                1,
                "{mode:?} is drawn without the baked lightmap"
            );
        }
        for mode in [EntRenderMode::Normal, EntRenderMode::TransAlpha] {
            assert_eq!(
                entity_render_flags(mode) as u32 & 1,
                0,
                "{mode:?} stays lit"
            );
        }
        // Retail `R_DrawTEntitiesOnList` (`hw.dll:0x101fa957..0x101fa986`) turns `GL_FOG` off
        // only for `kRenderGlow` (3) and `kRenderTransAdd` (5); `kRenderTransColor` (1) IS fogged.
        assert_eq!(entity_render_flags(EntRenderMode::TransAdd) as u32 & 2, 2);
        assert_eq!(entity_render_flags(EntRenderMode::Glow) as u32 & 2, 2);
        assert_eq!(entity_render_flags(EntRenderMode::Normal) as u32 & 2, 0);
        assert_eq!(entity_render_flags(EntRenderMode::TransColor) as u32 & 2, 0);
        assert_eq!(
            entity_render_flags(EntRenderMode::TransTexture) as u32 & 2,
            0
        );
        assert_eq!(entity_render_flags(EntRenderMode::TransAlpha) as u32 & 2, 0);

        // `bsp.wgsl` must return the fogged `final_rgb` for `kRenderTransColor` (`ent_mode == 1`),
        // never the raw unfogged `ent.color.rgb`.
        let src = include_str!("shaders/bsp.wgsl");
        assert!(
            !src.contains("return vec4<f32>(ent.color.rgb, ent.color.a)"),
            "kRenderTransColor must not bypass GL_FOG"
        );
        assert!(
            src.contains("return vec4<f32>(final_rgb, ent.color.a)"),
            "kRenderTransColor must return fogged final_rgb"
        );
    }

    #[test]
    fn gap_137_transalpha_uses_gl_alphamin_not_the_half_cutout() {
        let src = include_str!("shaders/bsp.wgsl");
        // The `{` 0.5 discard is skipped for TransAlpha (ent_mode 3), which tests `gl_alphamin`
        // (misc_params.w, default 0.25) and writes opaque pixels (blending is off in retail).
        assert!(src.contains("albedo.a <= u.misc_params.w"));
        assert!(src.contains("} else if (in.flags & FLAG_ALPHATEST) != 0u && albedo.a < 0.5"));
        assert_eq!(
            entity_shader_params(EntRenderMode::TransAlpha, 0.5, 0.5, [1.0; 3]).1,
            ENT_MODE_TRANS_ALPHA
        );
        let cv = cs_cvar::CVarRegistry::new_with_defaults();
        assert_eq!(cv.get_f32("gl_alphamin"), 0.25);
    }

    #[test]
    fn gap_137_masked_fence_mips_keep_edges_without_black_bleed() {
        use crate::render::lighting::build_mip_level_alpha_weighted;
        // 2x2 block: one opaque white texel, three transparent black ones.
        let src = [
            255, 255, 255, 255, 0, 0, 0, 0, //
            0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let (w, h, mip) = build_mip_level_alpha_weighted(&src, 2, 2);
        assert_eq!((w, h), (1, 1));
        assert_eq!(&mip[..3], &[255, 255, 255], "opaque colour is not darkened");
        assert_eq!(mip[3], 63, "alpha is the plain average");
    }
}
