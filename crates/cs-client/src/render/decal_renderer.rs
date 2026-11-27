//! GoldSrc decal projection renderer: loads `decals.wad` and custom player sprays
//! (`tempdecal.wad` / `pldecal.wad`), clips polygons cleanly onto BSP world/brush faces via
//! Sutherland-Hodgman clipping, and maintains a configurable `r_decals` ring buffer.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use cs_assets::bsp::{BspMap, CachedDecalFace, DecalFacePoly, DecalSpatialIndex};
use cs_assets::gamma::{GammaTables, GoldSrcGammaConfig};
use cs_assets::wad::WadArchive;
use cs_clientcore::hud::CustomDecalInfo;
use cs_vfs::Vfs;
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::render::lighting::{
    TextureFilterMode, TextureUploadConfig, create_sampler,
    upload_rgba_texture_mipmapped_with_config,
};
use crate::render::scene::{
    EF_NODRAW, ModelKind, ModelRegistry, RenderEntity, brush_matrix, is_opaque_entity,
    world_to_brush_local,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct DecalGpuVertex {
    pub position: [f32; 3],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DecalUniforms {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    fog_color_density: [f32; 4],
    gamma_params: [f32; 4],
}

/// First decal of the local `tempdecal.wad` / `pldecal.wad`, but only for the local player.
fn local_spray_fallback(
    player: u8,
    local: Option<u8>,
    tempdecal: Option<&WadArchive>,
    pldecal: Option<&WadArchive>,
) -> Option<cs_assets::wad::DecodedTexture> {
    if local != Some(player) {
        return None;
    }
    [tempdecal, pldecal].into_iter().flatten().find_map(|wad| {
        let first = *wad.entry_names().first()?;
        wad.decode_decal(first).ok().flatten()
    })
}

#[derive(Debug, Clone)]
pub struct DecalSpawn {
    pub origin: Vec3,
    pub decal_name: String,
    pub half_size: f32,
    pub permanent: bool,
    pub player_spray: Option<u8>,
    /// Target entity index (`0` = static world BSP, `> 0` = brush submodel entity).
    pub entity_index: u16,
    /// Optional precache model index (from `TE_BSPDECAL` or predicted brush hit); `0` falls back
    /// to the active entity's `model` in `ModelRegistry`.
    pub model_index: u16,
}

/// Active brush submodel transform & visibility extracted from the current frame's scene entities.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BrushEntityTransform {
    pub submodel: usize,
    pub origin: Vec3,
    pub angles: Vec3,
    pub matrix: Mat4,
    pub translucent: bool,
}

/// Populate `out` with active, solid, visible `*N` brush entities (`EF_NODRAW` and `SOLID_NOT`
/// entities excluded), reusing its allocation across frames.
fn fill_brush_entity_lookup(
    entities: &[RenderEntity],
    registry: &ModelRegistry,
    out: &mut HashMap<u16, BrushEntityTransform>,
) {
    out.clear();
    for e in entities {
        if (e.effects & EF_NODRAW) != 0 || e.solid == 0 {
            continue;
        }
        let Some(entry) = registry.get(e.model) else {
            continue;
        };
        if let ModelKind::Brush(sub) = entry.kind {
            out.insert(
                e.index,
                BrushEntityTransform {
                    submodel: sub as usize,
                    origin: e.origin,
                    angles: e.angles,
                    matrix: brush_matrix(e.origin, e.angles),
                    translucent: !is_opaque_entity(e.rendermode, e.renderfx),
                },
            );
        }
    }
}

/// Build an entity-index lookup of active, solid, visible `*N` brush entities (`EF_NODRAW` and
/// `SOLID_NOT` entities are excluded so decals on broken `func_breakable`s or hidden brushes are
/// skipped/evicted).
pub fn build_brush_entity_lookup(
    entities: &[RenderEntity],
    registry: &ModelRegistry,
) -> HashMap<u16, BrushEntityTransform> {
    let mut out = HashMap::new();
    fill_brush_entity_lookup(entities, registry, &mut out);
    out
}

/// Extract BSP face polygons for a single `*N` submodel in **entity-local space** (no world/entity
/// offset added) intersecting a local-space sphere.
pub fn query_submodel_faces_in_sphere(
    map: &BspMap,
    submodel: usize,
    local_center: Vec3,
    radius: f32,
) -> Vec<DecalFacePoly> {
    let mut out = Vec::new();
    let Some(model) = map.models.get(submodel) else {
        return out;
    };
    let min = model.mins - Vec3::splat(radius);
    let max = model.maxs + Vec3::splat(radius);
    if local_center.x < min.x
        || local_center.x > max.x
        || local_center.y < min.y
        || local_center.y > max.y
        || local_center.z < min.z
        || local_center.z > max.z
    {
        return out;
    }
    let first = model.first_face.max(0) as usize;
    let count = model.num_faces.max(0) as usize;
    let end = first.saturating_add(count).min(map.faces.len());
    for face_index in first..end {
        let face = &map.faces[face_index];
        let Some(texinfo) = map.texinfos.get(face.texinfo as usize) else {
            continue;
        };
        if let Some(tex) = usize::try_from(texinfo.miptex)
            .ok()
            .and_then(|i| map.textures.get(i))
        {
            let lower = tex.name.to_ascii_lowercase();
            if lower == "sky"
                || lower.starts_with("aaatrigger")
                || lower.starts_with("clip")
                || lower.starts_with("hint")
                || lower.starts_with("skip")
                || lower.starts_with("origin")
                || lower.starts_with('!')
                || lower.starts_with("water")
            {
                continue;
            }
        }
        let Some(plane) = map.planes.get(face.plane as usize) else {
            continue;
        };
        let normal = if face.plane_side != 0 {
            -plane.normal
        } else {
            plane.normal
        };
        let plane_dist = if face.plane_side != 0 {
            -plane.dist
        } else {
            plane.dist
        };
        if (normal.dot(local_center) - plane_dist).abs() > radius {
            continue;
        }
        let num_edges = face.num_edges as usize;
        if num_edges < 3 || face.first_edge < 0 {
            continue;
        }
        let fe = face.first_edge as usize;
        if fe.saturating_add(num_edges) > map.surf_edges.len() {
            continue;
        }
        let mut poly = Vec::with_capacity(num_edges);
        let mut valid = true;
        for &se in &map.surf_edges[fe..fe + num_edges] {
            let v_idx = if se >= 0 {
                map.edges.get(se as usize).map(|e| e[0] as usize)
            } else {
                map.edges.get((-se) as usize).map(|e| e[1] as usize)
            };
            if let Some(pos) = v_idx.and_then(|idx| map.vertices_raw.get(idx).copied()) {
                poly.push(pos);
            } else {
                valid = false;
                break;
            }
        }
        if !valid || poly.len() < 3 {
            continue;
        }
        let mut fmin = Vec3::splat(f32::INFINITY);
        let mut fmax = Vec3::splat(f32::NEG_INFINITY);
        for &v in &poly {
            fmin = fmin.min(v);
            fmax = fmax.max(v);
        }
        if local_center.x < fmin.x - radius
            || local_center.x > fmax.x + radius
            || local_center.y < fmin.y - radius
            || local_center.y > fmax.y + radius
            || local_center.z < fmin.z - radius
            || local_center.z > fmax.z + radius
        {
            continue;
        }
        out.push(DecalFacePoly {
            face_index,
            model_index: submodel,
            normal,
            plane_dist,
            verts: poly,
        });
    }
    out
}

fn push_transformed_decal_vertices(
    local_verts: &[DecalGpuVertex],
    matrix: Mat4,
    out: &mut Vec<DecalGpuVertex>,
) {
    if matrix == Mat4::IDENTITY {
        out.extend_from_slice(local_verts);
        return;
    }
    out.reserve(local_verts.len());
    for v in local_verts {
        out.push(DecalGpuVertex {
            position: matrix
                .transform_point3(Vec3::from_array(v.position))
                .to_array(),
            uv: v.uv,
            color: v.color,
        });
    }
}

/// Transform entity-local decal vertices into world space using `matrix` (`brush_matrix`).
pub fn transform_decal_vertices(
    local_verts: &[DecalGpuVertex],
    matrix: Mat4,
) -> Vec<DecalGpuVertex> {
    let mut out = Vec::with_capacity(local_verts.len());
    push_transformed_decal_vertices(local_verts, matrix, &mut out);
    out
}

/// Clip a `(pos, uv)` polygon to the half-space `(p - plane_origin).dot(plane_normal) >= 0`.
pub fn clip_polygon_to_plane(
    poly: &[(Vec3, [f32; 2])],
    plane_origin: Vec3,
    plane_normal: Vec3,
) -> Vec<(Vec3, [f32; 2])> {
    if poly.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(poly.len() + 2);
    let mut prev = poly[poly.len() - 1];
    let mut prev_dist = (prev.0 - plane_origin).dot(plane_normal);

    for &curr in poly {
        let curr_dist = (curr.0 - plane_origin).dot(plane_normal);
        if curr_dist >= 0.0 {
            if prev_dist < 0.0 {
                let denom = (prev_dist - curr_dist).abs().max(1e-6);
                let t = (-prev_dist / denom).clamp(0.0, 1.0);
                let p = prev.0.lerp(curr.0, t);
                let uv = [
                    prev.1[0] + (curr.1[0] - prev.1[0]) * t,
                    prev.1[1] + (curr.1[1] - prev.1[1]) * t,
                ];
                out.push((p, uv));
            }
            out.push(curr);
        } else if prev_dist >= 0.0 {
            let denom = (prev_dist - curr_dist).abs().max(1e-6);
            let t = (prev_dist / denom).clamp(0.0, 1.0);
            let p = prev.0.lerp(curr.0, t);
            let uv = [
                prev.1[0] + (curr.1[0] - prev.1[0]) * t,
                prev.1[1] + (curr.1[1] - prev.1[1]) * t,
            ];
            out.push((p, uv));
        }
        prev = curr;
        prev_dist = curr_dist;
    }
    out
}

/// Preallocated GPU vertex budget (`4096` decals x `16` verts = `65,536` vertices) so
/// `device.create_buffer` never triggers mid-combat.
pub const MAX_PREALLOC_DECALS: usize = 4096;
pub const PREALLOC_DECAL_VERTICES: usize = MAX_PREALLOC_DECALS * 16;

/// Project a rectangular decal (`[-half_w, +half_w]` x `[-half_h, +half_h]`) at `origin` onto a
/// single face polygon, appending triangulated vertices shifted slightly along `face_normal`.
#[allow(clippy::too_many_arguments)]
fn project_decal_onto_single_face(
    verts: &[Vec3],
    face_normal: Vec3,
    origin: Vec3,
    half_w: f32,
    half_h: f32,
    normal_offset: f32,
    tint: [f32; 4],
    tris: &mut Vec<DecalGpuVertex>,
) {
    if verts.len() < 3 {
        return;
    }
    let hw = half_w.max(1.0);
    let hh = half_h.max(1.0);
    let max_half = hw.max(hh);
    let plane_dist = (origin - verts[0]).dot(face_normal).abs();
    if plane_dist > max_half * 1.25 {
        return;
    }
    let ref_up = if face_normal.z.abs() < 0.99 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let right = face_normal.cross(ref_up).normalize_or_zero();
    let up = right.cross(face_normal).normalize_or_zero();
    if right.length_squared() < 1e-4 || up.length_squared() < 1e-4 {
        return;
    }

    let inv_w = 1.0 / (2.0 * hw);
    let inv_h = 1.0 / (2.0 * hh);
    let mut poly: Vec<(Vec3, [f32; 2])> = verts
        .iter()
        .map(|&p| {
            let d = p - origin;
            let u = 0.5 + d.dot(right) * inv_w;
            let v = 0.5 - d.dot(up) * inv_h;
            (p, [u, v])
        })
        .collect();

    poly = clip_polygon_to_plane(&poly, origin - right * hw, right);
    poly = clip_polygon_to_plane(&poly, origin + right * hw, -right);
    poly = clip_polygon_to_plane(&poly, origin - up * hh, up);
    poly = clip_polygon_to_plane(&poly, origin + up * hh, -up);
    if poly.len() < 3 {
        return;
    }

    let offset_vec = face_normal * normal_offset;
    for i in 1..(poly.len() - 1) {
        for &(pos, uv) in &[poly[0], poly[i], poly[i + 1]] {
            tris.push(DecalGpuVertex {
                position: (pos + offset_vec).to_array(),
                uv,
                color: tint,
            });
        }
    }
}

/// Project a rectangular decal (`half_w`, `half_h`) at `origin` onto candidate BSP faces.
pub fn project_decal_onto_faces_rect(
    faces: &[DecalFacePoly],
    origin: Vec3,
    half_w: f32,
    half_h: f32,
    normal_offset: f32,
    tint: [f32; 4],
) -> Vec<DecalGpuVertex> {
    let mut tris = Vec::new();
    for face in faces {
        project_decal_onto_single_face(
            &face.verts,
            face.normal,
            origin,
            half_w,
            half_h,
            normal_offset,
            tint,
            &mut tris,
        );
    }
    tris
}

/// Project a square decal at `origin` with extent `[-half_size, +half_size]` onto candidate BSP
/// faces, returning triangulated vertices shifted slightly along each face normal to prevent z-fighting.
pub fn project_decal_onto_faces(
    faces: &[DecalFacePoly],
    origin: Vec3,
    half_size: f32,
    normal_offset: f32,
    tint: [f32; 4],
) -> Vec<DecalGpuVertex> {
    project_decal_onto_faces_rect(faces, origin, half_size, half_size, normal_offset, tint)
}

/// Compute GoldSrc decal world half-extents `(half_w, half_h)` from WAD3 miptex pixel dimensions
/// (`width * 0.5, height * 0.5`), matching `R_DecalNode` 1:1 texel-to-world-unit scale (`{scorch1`
/// `96x96` -> `(48, 48)`, `{shot1..5` `16x16` -> `(8, 8)`, `{blood1..6` `48x48` -> `(24, 24)`).
#[inline]
pub fn decal_world_half_extents(width: u32, height: u32) -> (f32, f32) {
    (
        (width as f32 * 0.5).max(2.0),
        (height as f32 * 0.5).max(2.0),
    )
}

struct CachedDecalTex {
    view: wgpu::TextureView,
    bg: wgpu::BindGroup,
    tint: [f32; 4],
    width: u32,
    height: u32,
    from_wad: bool,
}

struct PlacedDecal {
    tex_id: u32,
    permanent: bool,
    spray_player: Option<u8>,
    entity_index: u16,
    local_verts: Vec<DecalGpuVertex>,
    last_matrix: Mat4,
    translucent: bool,
}

pub struct DecalRenderer {
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    pipeline: wgpu::RenderPipeline,
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    filter_mode: TextureFilterMode,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    vertex_buf: wgpu::Buffer,
    vertex_cap: usize,
    vbuf_realloc_count: usize,
    decals_wad: Option<Option<WadArchive>>,
    tempdecal_wad: Option<Option<WadArchive>>,
    pldecal_wad: Option<Option<WadArchive>>,
    player_spray_wads: HashMap<u8, WadArchive>,
    /// Client index (`1..=32`) of the local player, whose sprays may come from the local WADs.
    local_spray_player: Option<u8>,
    md5_spray_wads: HashMap<[u8; 16], WadArchive>,
    cached_decal_index: Option<Arc<DecalSpatialIndex>>,
    textures: Vec<CachedDecalTex>,
    tex_name_to_id: HashMap<String, u32>,
    placed: VecDeque<PlacedDecal>,
    world_batches: Vec<(u32, u32, u32)>,
    solid_entity_batches: Vec<(u32, u32, u32)>,
    trans_entity_batches: Vec<(u32, u32, u32)>,
    scratch_verts: Vec<DecalGpuVertex>,
    scratch_brush_lookup: HashMap<u16, BrushEntityTransform>,
    dirty_vbuf: bool,
    cached_gamma: GoldSrcGammaConfig,
    cached_gamma_tables: GammaTables,
    cached_tex_cfg: TextureUploadConfig,
    frame_upload_bytes: u64,
}

fn create_decal_pipeline(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    color_format: wgpu::TextureFormat,
    sample_count: u32,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("decal_pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: std::mem::size_of::<DecalGpuVertex>() as wgpu::BufferAddress,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![
                    0 => Float32x3,
                    1 => Float32x2,
                    2 => Float32x4,
                ],
            })],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: color_format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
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
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState {
                constant: -2,
                slope_scale: -2.0,
                clamp: 0.0,
            },
        }),
        multisample: wgpu::MultisampleState {
            count: sample_count.max(1),
            ..Default::default()
        },
        multiview_mask: None,
        cache: None,
    })
}

fn procedural_decal_rgba(name: &str) -> (u32, u32, Vec<u8>) {
    let lower = name.to_ascii_lowercase();
    let size = 32u32;
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    let is_blood = lower.contains("blood");
    let is_scorch = lower.contains("scorch") || lower.contains("smscorch");
    let is_spray = lower.contains("spray") || lower.contains("lambda");
    for y in 0..size {
        for x in 0..size {
            let nx = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let ny = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let r = (nx * nx + ny * ny).sqrt();
            let falloff = (1.0 - r).clamp(0.0, 1.0);
            let a = (falloff * falloff * 235.0) as u8;
            if is_blood {
                rgba.extend_from_slice(&[125, 14, 14, a]);
            } else if is_scorch {
                rgba.extend_from_slice(&[24, 22, 20, a]);
            } else if is_spray {
                rgba.extend_from_slice(&[230, 140, 24, a]);
            } else {
                rgba.extend_from_slice(&[22, 22, 24, a]);
            }
        }
    }
    (size, size, rgba)
}

impl DecalRenderer {
    pub fn new(device: &wgpu::Device, color_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("decal.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/decal.wgsl").into()),
        });
        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("decal_uniform_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("decal_tex_bgl"),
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
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("decal_pipeline_layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&tex_bgl)],
            immediate_size: 0,
        });
        let msaa_samples = 1;
        let pipeline = create_decal_pipeline(
            device,
            &shader,
            &pipeline_layout,
            color_format,
            msaa_samples,
        );

        let filter_mode = TextureFilterMode::LinearMipmapLinear;
        let sampler = create_sampler(device, "decal_sampler", filter_mode, 1, true);
        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("decal_uniform_buf"),
            contents: bytemuck::bytes_of(&DecalUniforms {
                view_proj: Mat4::IDENTITY.to_cols_array_2d(),
                camera_pos: [0.0, 0.0, 0.0, 1.0],
                fog_color_density: [0.0, 0.0, 0.0, 0.0],
                gamma_params: [2.5, 2.0, 1.0, 0.0],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("decal_uniform_bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });

        let vertex_cap = PREALLOC_DECAL_VERTICES;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("decal_vbuf"),
            size: (vertex_cap * std::mem::size_of::<DecalGpuVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let cached_gamma = GoldSrcGammaConfig::default().validated();
        let cached_gamma_tables = GammaTables::build(cached_gamma);

        Self {
            color_format,
            msaa_samples,
            shader,
            pipeline_layout,
            pipeline,
            tex_bgl,
            sampler,
            filter_mode,
            uniform_buf,
            uniform_bg,
            vertex_buf,
            vertex_cap,
            vbuf_realloc_count: 0,
            decals_wad: None,
            tempdecal_wad: None,
            pldecal_wad: None,
            player_spray_wads: HashMap::new(),
            local_spray_player: None,
            md5_spray_wads: HashMap::new(),
            cached_decal_index: None,
            textures: Vec::new(),
            tex_name_to_id: HashMap::new(),
            placed: VecDeque::new(),
            world_batches: Vec::new(),
            solid_entity_batches: Vec::new(),
            trans_entity_batches: Vec::new(),
            scratch_verts: Vec::with_capacity(PREALLOC_DECAL_VERTICES),
            scratch_brush_lookup: HashMap::new(),
            dirty_vbuf: false,
            cached_gamma,
            cached_gamma_tables,
            cached_tex_cfg: TextureUploadConfig::default(),
            frame_upload_bytes: 0,
        }
    }

    /// Bind the precomputed [`DecalSpatialIndex`] for the active BSP map so decal spawns run
    /// directly against cached faces with zero locking or per-query polygon allocations.
    pub fn set_map(&mut self, map: &BspMap) {
        self.cached_decal_index = Some(map.decal_spatial_index());
    }

    pub fn clear_map(&mut self) {
        self.cached_decal_index = None;
    }

    /// Number of times the decal GPU vertex buffer had to grow after initial preallocation.
    pub fn vertex_buffer_realloc_count(&self) -> usize {
        self.vbuf_realloc_count
    }

    /// Current preallocated GPU vertex capacity of `vertex_buf` (`65,536` by default = `4096` decals).
    pub fn vertex_buffer_capacity(&self) -> usize {
        self.vertex_cap
    }

    /// Number of decal textures currently cached on the GPU.
    pub fn cached_texture_count(&self) -> usize {
        self.textures.len()
    }

    /// Sets the local player's client index (`1..=32`) for `TE_PLAYERDECAL` sprays.
    pub fn set_local_spray_player(&mut self, player: Option<u8>) {
        if self.local_spray_player != player {
            self.local_spray_player = player;
            self.tex_name_to_id.retain(|k, _| !k.starts_with("spray:"));
        }
    }

    /// Register or replace a per-player custom `tempdecal.wad` spray archive (`TE_PLAYERDECAL`).
    pub fn register_player_spray_wad(&mut self, player: u8, wad_bytes: &[u8]) -> bool {
        let Ok(wad) = WadArchive::parse(wad_bytes.to_vec()) else {
            return false;
        };
        self.player_spray_wads.insert(player, wad);
        let prefix = format!("spray:{player}:");
        self.tex_name_to_id.retain(|k, _| !k.starts_with(&prefix));
        true
    }

    /// Sync in-memory `!MD5` custom spray WADs received from `svc_customization` / `cs-clientcore`.
    pub fn sync_custom_spray_wads(&mut self, sprays: &BTreeMap<[u8; 16], Vec<u8>>) {
        for (md5, bytes) in sprays {
            if !self.md5_spray_wads.contains_key(md5)
                && let Ok(wad) = WadArchive::parse(bytes.clone())
            {
                self.md5_spray_wads.insert(*md5, wad);
            }
        }
    }

    /// Pre-upload named decals from `decals.wad` at map load so first-shot bullet holes, scorches,
    /// and blood splatters never stall on WAD parsing or GPU texture creation.
    pub fn prewarm_decals(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        decal_names: &[&str],
    ) -> usize {
        let empty = HashMap::new();
        let mut loaded = 0usize;
        for &name in decal_names {
            if !name.is_empty() {
                let _ = self.ensure_decal_texture(device, queue, vfs, name, None, &empty);
                loaded += 1;
            }
        }
        loaded
    }

    pub(crate) fn take_upload_bytes(&mut self) -> u64 {
        std::mem::take(&mut self.frame_upload_bytes)
    }

    pub fn sync_gamma(&mut self, gamma_cfg: GoldSrcGammaConfig, tex_cfg: TextureUploadConfig) {
        let gamma_cfg = gamma_cfg.validated();
        let gamma_changed = self.cached_gamma != gamma_cfg;
        if gamma_changed {
            self.cached_gamma = gamma_cfg;
            self.cached_gamma_tables = GammaTables::build(gamma_cfg);
        }
        if gamma_changed || self.cached_tex_cfg != tex_cfg {
            self.textures.clear();
            self.tex_name_to_id.clear();
            self.placed.clear();
            self.world_batches.clear();
            self.solid_entity_batches.clear();
            self.trans_entity_batches.clear();
            self.dirty_vbuf = true;
            self.cached_tex_cfg = tex_cfg;
        }
    }

    pub fn clear(&mut self) {
        self.placed.clear();
        self.world_batches.clear();
        self.solid_entity_batches.clear();
        self.trans_entity_batches.clear();
        self.dirty_vbuf = true;
    }

    pub fn rebuild_pipelines(&mut self, device: &wgpu::Device, msaa_samples: u32) {
        let samples = msaa_samples.max(1);
        if self.msaa_samples == samples {
            return;
        }
        self.msaa_samples = samples;
        self.pipeline = create_decal_pipeline(
            device,
            &self.shader,
            &self.pipeline_layout,
            self.color_format,
            samples,
        );
    }

    pub fn set_texture_filter(&mut self, device: &wgpu::Device, mode: TextureFilterMode) {
        if self.filter_mode == mode {
            return;
        }
        self.filter_mode = mode;
        self.sampler = create_sampler(device, "decal_sampler", mode, 1, true);
        for (idx, tex) in self.textures.iter_mut().enumerate() {
            tex.bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(&format!("decal_tex_bg_{idx}")),
                layout: &self.tex_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&tex.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
        }
    }

    fn load_wad(slot: &mut Option<Option<WadArchive>>, vfs: &Vfs, name: &str) {
        if slot.is_none() {
            let parsed = vfs
                .read_bytes(name)
                .ok()
                .and_then(|bytes| WadArchive::parse(bytes).ok());
            *slot = Some(parsed);
        }
    }

    fn ensure_decal_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        name: &str,
        spray_player: Option<u8>,
        custom_sprays: &HashMap<u8, CustomDecalInfo>,
    ) -> (u32, [f32; 4], u32, u32, bool) {
        if spray_player.is_none()
            && let Some(&id) = self.tex_name_to_id.get(name)
        {
            let t = &self.textures[id as usize];
            return (id, t.tint, t.width, t.height, t.from_wad);
        }
        let key = if let Some(p) = spray_player {
            format!("spray:{p}:{}", name.to_ascii_lowercase())
        } else {
            name.to_ascii_lowercase()
        };
        if let Some(&id) = self.tex_name_to_id.get(&key) {
            if spray_player.is_none() && name != key {
                self.tex_name_to_id.insert(name.to_string(), id);
            }
            let t = &self.textures[id as usize];
            return (id, t.tint, t.width, t.height, t.from_wad);
        }

        Self::load_wad(&mut self.decals_wad, vfs, "decals.wad");
        Self::load_wad(&mut self.tempdecal_wad, vfs, "tempdecal.wad");
        Self::load_wad(&mut self.pldecal_wad, vfs, "pldecal.wad");

        let mut decoded = None;
        if let Some(p) = spray_player {
            // 1. Per-player registered `tempdecal.wad` spray (`TE_PLAYERDECAL`).
            if let Some(wad) = self.player_spray_wads.get(&p)
                && let Some(&first) = wad.entry_names().first()
                && let Ok(Some(d)) = wad.decode_decal(first)
            {
                decoded = Some(d);
            }
            // 2. Per-player `svc_customization` MD5 spray WAD (in-memory or VFS filename).
            if decoded.is_none()
                && let Some(info) = custom_sprays.get(&p)
            {
                if let Some(md5) = info.md5
                    && let Some(wad) = self.md5_spray_wads.get(&md5)
                    && let Some(&first) = wad.entry_names().first()
                    && let Ok(Some(d)) = wad.decode_decal(first)
                {
                    decoded = Some(d);
                }
                if decoded.is_none()
                    && !info.filename.is_empty()
                    && let Ok(bytes) = vfs.read_bytes(&info.filename)
                    && let Ok(wad) = WadArchive::parse(bytes)
                    && let Some(&first) = wad.entry_names().first()
                    && let Ok(Some(d)) = wad.decode_decal(first)
                {
                    decoded = Some(d);
                }
            }
            // 3. The local player's own `tempdecal.wad` / `pldecal.wad`, only for the local
            //    player: a remote player's spray waits for its `svc_customization`.
            if decoded.is_none() {
                decoded = local_spray_fallback(
                    p,
                    self.local_spray_player,
                    self.tempdecal_wad.as_ref().and_then(Option::as_ref),
                    self.pldecal_wad.as_ref().and_then(Option::as_ref),
                );
            }
        }
        if decoded.is_none()
            && let Some(Some(wad)) = &self.decals_wad
        {
            if let Ok(Some(d)) = wad.decode_decal(name) {
                decoded = Some(d);
            } else {
                let candidate = format!("{{{name}");
                if let Ok(Some(d)) = wad.decode_decal(&candidate) {
                    decoded = Some(d);
                }
            }
        }

        let from_wad = decoded.is_some();
        let (w, h, rgba) = match decoded {
            Some(d) => (d.width.max(1), d.height.max(1), d.rgba),
            None => procedural_decal_rgba(name),
        };
        let view = upload_rgba_texture_mipmapped_with_config(
            device,
            queue,
            &key,
            w,
            h,
            &rgba,
            Some(&self.cached_gamma_tables),
            TextureUploadConfig {
                alpha_weighted_mips: true,
                ..self.cached_tex_cfg
            },
        );
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some(&key),
            layout: &self.tex_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        });
        let tint = [1.0, 1.0, 1.0, 1.0];
        let id = self.textures.len() as u32;
        self.textures.push(CachedDecalTex {
            view,
            bg,
            tint,
            width: w,
            height: h,
            from_wad,
        });
        if spray_player.is_none() && name != key {
            self.tex_name_to_id.insert(name.to_string(), id);
        }
        self.tex_name_to_id.insert(key, id);
        (id, tint, w, h, from_wad)
    }

    fn compute_surface_tint(
        &self,
        map: &BspMap,
        origin: Vec3,
        face_index: Option<usize>,
        face_normal: Vec3,
        base_tint: [f32; 4],
        lightstyles: &[f32; 64],
    ) -> [f32; 4] {
        let sampled = face_index
            .and_then(|fi| map.sample_face_lightmap_styled(fi, origin, lightstyles))
            .unwrap_or_else(|| {
                map.sample_light_point_styled(origin + face_normal * 2.0, lightstyles)
            });
        // Map linear BSP lightmap value through GoldSrc `lightgammatable` so decals match the
        // exact surface brightness of walls/floors in dark tunnels and sunlit courtyards.
        let map_chan = |c: f32| -> f32 {
            let b10 = (c.clamp(0.0, 1.0) * 1023.0).round() as u32;
            self.cached_gamma_tables
                .light_to_tex_gamma_unit(b10)
                .clamp(0.08, 1.0)
        };
        [
            base_tint[0] * map_chan(sampled.x),
            base_tint[1] * map_chan(sampled.y),
            base_tint[2] * map_chan(sampled.z),
            base_tint[3],
        ]
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_decals(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        map: Option<&BspMap>,
        spawns: &[DecalSpawn],
        r_decals: usize,
        custom_sprays: &HashMap<u8, CustomDecalInfo>,
    ) {
        self.spawn_decals_with_scene(
            device,
            queue,
            vfs,
            map,
            spawns,
            r_decals,
            custom_sprays,
            None,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_decals_with_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        map: Option<&BspMap>,
        spawns: &[DecalSpawn],
        r_decals: usize,
        custom_sprays: &HashMap<u8, CustomDecalInfo>,
        scene_entities: Option<&[RenderEntity]>,
        registry: Option<&ModelRegistry>,
    ) {
        const DEFAULT_STYLES: [f32; 64] = [1.0; 64];
        self.spawn_decals_with_scene_lit(
            device,
            queue,
            vfs,
            map,
            spawns,
            r_decals,
            custom_sprays,
            scene_entities,
            registry,
            &DEFAULT_STYLES,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn spawn_decals_with_scene_lit(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        map: Option<&BspMap>,
        spawns: &[DecalSpawn],
        r_decals: usize,
        custom_sprays: &HashMap<u8, CustomDecalInfo>,
        scene_entities: Option<&[RenderEntity]>,
        registry: Option<&ModelRegistry>,
        lightstyles: &[f32; 64],
    ) {
        let Some(map) = map else {
            return;
        };
        let decal_index = self
            .cached_decal_index
            .clone()
            .unwrap_or_else(|| map.decal_spatial_index());
        let has_brush_spawns = spawns.iter().any(|s| s.entity_index > 0);
        let has_brush_lookup =
            if has_brush_spawns && let (Some(ents), Some(reg)) = (scene_entities, registry) {
                fill_brush_entity_lookup(ents, reg, &mut self.scratch_brush_lookup);
                true
            } else {
                false
            };
        let max_transient = r_decals.min(MAX_PREALLOC_DECALS);
        for s in spawns {
            let (tex_id, base_tint, tex_w, tex_h, from_wad) = self.ensure_decal_texture(
                device,
                queue,
                vfs,
                &s.decal_name,
                s.player_spray,
                custom_sprays,
            );
            let (half_w, half_h) = if from_wad {
                decal_world_half_extents(tex_w, tex_h)
            } else {
                let hs = s.half_size.max(2.0);
                (hs, hs)
            };
            let query_radius = half_w.max(half_h) * 1.5;
            let (local_verts, last_matrix, translucent) = if s.entity_index > 0 {
                if !has_brush_lookup {
                    continue;
                }
                let Some(ent_tf) = self.scratch_brush_lookup.get(&s.entity_index).copied() else {
                    continue;
                };
                let submodel = if s.model_index > 0 {
                    registry
                        .and_then(|r| r.resolve(i32::from(s.model_index)))
                        .and_then(|h| registry.and_then(|r| r.get(h)))
                        .and_then(|e| match e.kind {
                            ModelKind::Brush(sub) => Some(sub as usize),
                            _ => None,
                        })
                        .unwrap_or(ent_tf.submodel)
                } else {
                    ent_tf.submodel
                };
                let local_origin = world_to_brush_local(s.origin, ent_tf.origin, ent_tf.angles);
                let faces =
                    query_submodel_faces_in_sphere(map, submodel, local_origin, query_radius);
                let mut verts = Vec::new();
                for face in &faces {
                    let tint = self.compute_surface_tint(
                        map,
                        s.origin,
                        Some(face.face_index),
                        face.normal,
                        base_tint,
                        lightstyles,
                    );
                    project_decal_onto_single_face(
                        &face.verts,
                        face.normal,
                        local_origin,
                        half_w,
                        half_h,
                        0.35,
                        tint,
                        &mut verts,
                    );
                }
                (verts, ent_tf.matrix, ent_tf.translucent)
            } else {
                let mut verts = Vec::new();
                decal_index.visit_faces_in_sphere(
                    s.origin,
                    query_radius,
                    true,
                    |face: &CachedDecalFace| {
                        let tint = self.compute_surface_tint(
                            map,
                            s.origin,
                            Some(face.face_index),
                            face.normal,
                            base_tint,
                            lightstyles,
                        );
                        project_decal_onto_single_face(
                            &face.verts,
                            face.normal,
                            s.origin,
                            half_w,
                            half_h,
                            0.35,
                            tint,
                            &mut verts,
                        );
                    },
                );
                (verts, Mat4::IDENTITY, false)
            };
            if local_verts.is_empty() {
                continue;
            }
            if let Some(player) = s.player_spray {
                self.placed.retain(|d| d.spray_player != Some(player));
            }
            self.placed.push_back(PlacedDecal {
                tex_id,
                permanent: s.permanent,
                spray_player: s.player_spray,
                entity_index: s.entity_index,
                local_verts,
                last_matrix,
                translucent,
            });
            self.dirty_vbuf = true;
        }

        // Enforce r_decals limit on transient (non-permanent) decals.
        let mut transient_count = self.placed.iter().filter(|d| !d.permanent).count();
        while transient_count > max_transient {
            if let Some(pos) = self.placed.iter().position(|d| !d.permanent) {
                self.placed.remove(pos);
                transient_count -= 1;
                self.dirty_vbuf = true;
            } else {
                break;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view_proj: Mat4,
        camera_pos: Vec3,
        gamma: f32,
        texgamma: f32,
        brightness: f32,
        software_mode: bool,
        fog: Option<([f32; 3], f32)>,
    ) {
        self.prepare_with_scene(
            device,
            queue,
            view_proj,
            camera_pos,
            gamma,
            texgamma,
            brightness,
            software_mode,
            fog,
            None,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare_with_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        view_proj: Mat4,
        camera_pos: Vec3,
        gamma: f32,
        texgamma: f32,
        brightness: f32,
        software_mode: bool,
        fog: Option<([f32; 3], f32)>,
        scene_entities: Option<&[RenderEntity]>,
        registry: Option<&ModelRegistry>,
    ) {
        let (fog_rgb, fog_density) = fog.unwrap_or(([0.0, 0.0, 0.0], 0.0));
        queue.write_buffer(
            &self.uniform_buf,
            0,
            bytemuck::bytes_of(&DecalUniforms {
                view_proj: view_proj.to_cols_array_2d(),
                camera_pos: [camera_pos.x, camera_pos.y, camera_pos.z, 1.0],
                fog_color_density: [fog_rgb[0], fog_rgb[1], fog_rgb[2], fog_density],
                gamma_params: [
                    gamma,
                    texgamma,
                    brightness,
                    if software_mode { 1.0 } else { 0.0 },
                ],
            }),
        );
        self.frame_upload_bytes += std::mem::size_of::<DecalUniforms>() as u64;

        if self.placed.iter().any(|d| d.entity_index > 0)
            && let (Some(ents), Some(reg)) = (scene_entities, registry)
        {
            fill_brush_entity_lookup(ents, reg, &mut self.scratch_brush_lookup);
            let before = self.placed.len();
            let lookup = &self.scratch_brush_lookup;
            self.placed
                .retain(|d| d.entity_index == 0 || lookup.contains_key(&d.entity_index));
            if self.placed.len() != before {
                self.dirty_vbuf = true;
            }
            for d in &mut self.placed {
                if d.entity_index > 0
                    && let Some(tf) = lookup.get(&d.entity_index)
                    && (d.last_matrix != tf.matrix || d.translucent != tf.translucent)
                {
                    d.last_matrix = tf.matrix;
                    d.translucent = tf.translucent;
                    self.dirty_vbuf = true;
                }
            }
        }

        if !self.dirty_vbuf {
            return;
        }
        self.dirty_vbuf = false;
        self.world_batches.clear();
        self.solid_entity_batches.clear();
        self.trans_entity_batches.clear();
        self.scratch_verts.clear();
        let push_batch =
            |batches: &mut Vec<(u32, u32, u32)>, tex_id: u32, first: u32, count: u32| {
                if let Some(last) = batches.last_mut()
                    && last.0 == tex_id
                    && last.1 + last.2 == first
                {
                    last.2 += count;
                } else {
                    batches.push((tex_id, first, count));
                }
            };
        for d in &self.placed {
            let first = self.scratch_verts.len() as u32;
            if d.entity_index == 0 {
                self.scratch_verts.extend_from_slice(&d.local_verts);
                push_batch(
                    &mut self.world_batches,
                    d.tex_id,
                    first,
                    d.local_verts.len() as u32,
                );
            } else {
                push_transformed_decal_vertices(
                    &d.local_verts,
                    d.last_matrix,
                    &mut self.scratch_verts,
                );
                let count = (self.scratch_verts.len() as u32) - first;
                if d.translucent {
                    push_batch(&mut self.trans_entity_batches, d.tex_id, first, count);
                } else {
                    push_batch(&mut self.solid_entity_batches, d.tex_id, first, count);
                }
            }
        }
        if self.scratch_verts.len() > self.vertex_cap {
            self.vertex_cap = self.scratch_verts.len().next_power_of_two();
            self.vbuf_realloc_count += 1;
            self.vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("decal_vbuf"),
                size: (self.vertex_cap * std::mem::size_of::<DecalGpuVertex>()) as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
        }
        if !self.scratch_verts.is_empty() {
            queue.write_buffer(
                &self.vertex_buf,
                0,
                bytemuck::cast_slice(&self.scratch_verts),
            );
            self.frame_upload_bytes +=
                (self.scratch_verts.len() * std::mem::size_of::<DecalGpuVertex>()) as u64;
        }
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let _ = self.draw_batch_list(pass, &self.world_batches);
        let _ = self.draw_batch_list(pass, &self.solid_entity_batches);
        let _ = self.draw_batch_list(pass, &self.trans_entity_batches);
    }

    pub fn draw_world<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let _ = self.draw_world_counted(pass);
    }

    pub fn draw_solid_entities<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let _ = self.draw_solid_entities_counted(pass);
    }

    pub fn draw_trans_entities<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let _ = self.draw_trans_entities_counted(pass);
    }

    pub(crate) fn draw_world_counted<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) -> usize {
        self.draw_batch_list(pass, &self.world_batches)
    }

    pub(crate) fn draw_solid_entities_counted<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
    ) -> usize {
        self.draw_batch_list(pass, &self.solid_entity_batches)
    }

    pub(crate) fn draw_trans_entities_counted<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
    ) -> usize {
        self.draw_batch_list(pass, &self.trans_entity_batches)
    }

    fn draw_batch_list<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        batches: &[(u32, u32, u32)],
    ) -> usize {
        if batches.is_empty() {
            return 0;
        }
        let mut draw_calls = 0usize;
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.uniform_bg, &[]);
        pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
        for &(tex_id, first, count) in batches {
            if let Some(tex) = self.textures.get(tex_id as usize) {
                pass.set_bind_group(1, &tex.bg, &[]);
                pass.draw(first..(first + count), 0..1);
                draw_calls += 1;
            }
        }
        draw_calls
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gap_153_spray_wad(name: &[u8; 6]) -> cs_assets::wad::WadArchive {
        let (width, height) = (16u32, 16u32);
        let mip0 = (width * height) as usize;
        let mip1 = ((width / 2) * (height / 2)) as usize;
        let mip2 = ((width / 4) * (height / 4)) as usize;
        let mip3 = ((width / 8) * (height / 8)) as usize;
        let mut miptex = vec![0u8; 40 + mip0 + mip1 + mip2 + mip3 + 2 + 256 * 3];
        miptex[0..6].copy_from_slice(name);
        miptex[16..20].copy_from_slice(&width.to_le_bytes());
        miptex[20..24].copy_from_slice(&height.to_le_bytes());
        let off0 = 40u32;
        let off3 = off0 + (mip0 + mip1 + mip2) as u32;
        miptex[24..28].copy_from_slice(&off0.to_le_bytes());
        miptex[36..40].copy_from_slice(&off3.to_le_bytes());
        let pal_hdr = off3 as usize + mip3;
        miptex[pal_hdr..pal_hdr + 2].copy_from_slice(&256u16.to_le_bytes());
        let last = pal_hdr + 2 + 255 * 3;
        miptex[last..last + 3].copy_from_slice(&[0, 0, 255]);
        let dir_off = 12 + miptex.len();
        let mut wad = Vec::new();
        wad.extend_from_slice(b"WAD3");
        wad.extend_from_slice(&1u32.to_le_bytes());
        wad.extend_from_slice(&(dir_off as u32).to_le_bytes());
        wad.extend_from_slice(&miptex);
        let mut dir = [0u8; 32];
        dir[0..4].copy_from_slice(&12u32.to_le_bytes());
        dir[4..8].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
        dir[8..12].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
        dir[12] = cs_assets::wad::DECAL_MIPTEX_TYPE;
        dir[16..22].copy_from_slice(name);
        wad.extend_from_slice(&dir);
        WadArchive::parse(wad).expect("synthetic spray wad")
    }

    #[test]
    fn gap_153_local_wad_spray_never_clobbers_remote_players() {
        let temp = gap_153_spray_wad(b"{mine ");
        let pl = gap_153_spray_wad(b"{pl00 ");
        // The local player (client 3) uses its own WAD, tempdecal first then pldecal.
        let mine = local_spray_fallback(3, Some(3), Some(&temp), Some(&pl)).expect("local spray");
        assert_eq!((mine.width, mine.height), (16, 16));
        assert!(local_spray_fallback(3, Some(3), None, Some(&pl)).is_some());
        // A remote player with no customization yet gets nothing from the local files.
        assert!(local_spray_fallback(5, Some(3), Some(&temp), Some(&pl)).is_none());
        assert!(local_spray_fallback(5, None, Some(&temp), Some(&pl)).is_none());
    }

    #[test]
    fn polygon_clip_bounds_uvs_to_unit_square() {
        let face = DecalFacePoly {
            face_index: 0,
            model_index: 0,
            normal: Vec3::Z,
            plane_dist: 0.0,
            verts: vec![
                Vec3::new(-100.0, -100.0, 0.0),
                Vec3::new(100.0, -100.0, 0.0),
                Vec3::new(100.0, 100.0, 0.0),
                Vec3::new(-100.0, 100.0, 0.0),
            ],
        };
        let tris = project_decal_onto_faces(&[face], Vec3::ZERO, 16.0, 0.5, [1.0; 4]);
        assert_eq!(tris.len(), 6);
        for v in &tris {
            assert!((v.position[2] - 0.5).abs() < 1e-4);
            assert!(v.uv[0] >= -1e-4 && v.uv[0] <= 1.0 + 1e-4);
            assert!(v.uv[1] >= -1e-4 && v.uv[1] <= 1.0 + 1e-4);
        }
    }

    #[test]
    fn decal_world_half_extents_match_half_miptex_size() {
        assert_eq!(decal_world_half_extents(16, 16), (8.0, 8.0));
        assert_eq!(decal_world_half_extents(96, 96), (48.0, 48.0));
        assert_eq!(decal_world_half_extents(64, 32), (32.0, 16.0));
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn steam_de_dust2_prealloc_4096_decals_zero_reallocs_and_player_sprays() {
        let root = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
        if !root.join("cstrike").is_dir() {
            return;
        }
        let Ok(vfs) = Vfs::discover(Some(root), cs_vfs::VfsConfig::default()) else {
            return;
        };
        let Ok(map) = BspMap::load(&vfs, "de_dust2") else {
            return;
        };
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

        let mut dr = DecalRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        assert_eq!(dr.vertex_buffer_capacity(), PREALLOC_DECAL_VERTICES);
        assert_eq!(dr.vertex_buffer_realloc_count(), 0);

        dr.set_map(&map);
        let prewarmed = dr.prewarm_decals(
            &device,
            &queue,
            &vfs,
            &[
                "{shot1", "{shot2", "{shot3", "{shot4", "{shot5", "{scorch1", "{blood1",
            ],
        );
        assert_eq!(prewarmed, 7);
        assert!(dr.cached_texture_count() >= 7);

        let spawn = map
            .entities
            .iter()
            .find(|e| e.get("classname") == Some("info_player_start"))
            .and_then(|e| e.get_vec3("origin"))
            .unwrap_or(Vec3::ZERO);
        let floor_pt = spawn - Vec3::new(0.0, 0.0, 34.0);
        let decals: Vec<DecalSpawn> = (0..120)
            .map(|i| DecalSpawn {
                origin: floor_pt + Vec3::new(((i % 10) as f32) * 4.0, ((i / 10) as f32) * 4.0, 0.0),
                decal_name: format!("{{shot{}", (i % 5) + 1),
                half_size: 8.0,
                permanent: false,
                player_spray: None,
                entity_index: 0,
                model_index: 0,
            })
            .collect();
        let empty = HashMap::new();
        dr.spawn_decals(&device, &queue, &vfs, Some(&map), &decals, 4096, &empty);
        assert!(dr.placed.len() >= 100);

        // Per-player TE_PLAYERDECAL sprays replace only the same player's previous spray.
        let sprays = [
            DecalSpawn {
                origin: floor_pt,
                decal_name: "{lambda06".into(),
                half_size: 24.0,
                permanent: false,
                player_spray: Some(1),
                entity_index: 0,
                model_index: 0,
            },
            DecalSpawn {
                origin: floor_pt + Vec3::new(16.0, 0.0, 0.0),
                decal_name: "{lambda06".into(),
                half_size: 24.0,
                permanent: false,
                player_spray: Some(2),
                entity_index: 0,
                model_index: 0,
            },
            DecalSpawn {
                origin: floor_pt + Vec3::new(32.0, 0.0, 0.0),
                decal_name: "{lambda06".into(),
                half_size: 24.0,
                permanent: false,
                player_spray: Some(1),
                entity_index: 0,
                model_index: 0,
            },
        ];
        dr.spawn_decals(&device, &queue, &vfs, Some(&map), &sprays, 4096, &empty);
        assert_eq!(
            dr.placed
                .iter()
                .filter(|d| d.spray_player == Some(1))
                .count(),
            1
        );
        assert_eq!(
            dr.placed
                .iter()
                .filter(|d| d.spray_player == Some(2))
                .count(),
            1
        );

        dr.prepare(
            &device,
            &queue,
            Mat4::IDENTITY,
            spawn,
            2.5,
            2.0,
            0.0,
            false,
            None,
        );
        assert_eq!(
            dr.vertex_buffer_realloc_count(),
            0,
            "combat decals must never trigger GPU vertex buffer reallocation"
        );
    }
}
