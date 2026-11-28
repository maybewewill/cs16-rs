//! Real-time GPU BVH ray-tracing pipeline (`r_rtx 0/1/2`).
//!
//! Off by default (`r_rtx 0`) with zero map-load overhead (the flat SAH BVH and GPU skybox array
//! are built lazily on the first frame `r_rtx > 0`).
//!
//! Pure safe Rust (`#![forbid(unsafe_code)]`) + WGSL storage buffers, compatible with Vulkan,
//! Direct3D 12, Metal, and WebGPU adapters supporting storage buffers (`>= 16 MiB`), with graceful
//! automatic capability fallback on WebGL2 or low-limit adapters.

use bytemuck::{Pod, Zeroable};
use cs_assets::bsp::{
    BspMap, RenderMode, SURF_FLAG_ALPHATEST, SURF_FLAG_NO_LIGHTMAP, SURF_FLAG_WATER,
};
use cs_assets::materials::{MaterialTable, SurfaceMaterial};
use cs_assets::scheme::SkyboxTextures;
use cs_assets::wad::DecodedTexture;
use glam::{Mat4, Vec3};
use wgpu::util::DeviceExt;

use crate::render::lighting::GpuLightsUniform;

/// Minimum `max_storage_buffer_binding_size` required to enable GPU BVH ray tracing (16 MiB).
pub const MIN_RTX_STORAGE_BUFFER_BYTES: u64 = 16 * 1024 * 1024;
/// Minimum read-only storage buffers per shader stage required by `shaders/rtx.wgsl`.
pub const MIN_RTX_STORAGE_BUFFERS_PER_STAGE: u32 = 2;

pub const RTX_MAT_WATER: u32 = 1 << 0;
pub const RTX_MAT_GLOSSY: u32 = 1 << 1;
pub const RTX_MAT_ALPHATEST: u32 = 1 << 2;
pub const RTX_MAT_NO_LIGHTMAP: u32 = 1 << 3;
pub const RTX_MAT_EMISSIVE: u32 = 1 << 4;

const FEAT_SHADOWS: u32 = 1 << 0;
const FEAT_REFLECTIONS: u32 = 1 << 1;
const FEAT_GI: u32 = 1 << 2;

const SAH_BINS: usize = 8;
const MAX_LEAF_TRIS: usize = 4;
const SKY_ARRAY_SIZE: u32 = 128;

/// Live ray-tracing settings read from `r_rtx`, `r_rtx_shadows`, `r_rtx_reflections`, `r_rtx_gi`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtxConfig {
    /// `0` = Off (vanilla GoldSrc), `1` = Enabled (honors sub-toggles), `2` = Full (forces reflections).
    pub mode: i32,
    pub shadows: bool,
    pub reflections: bool,
    pub gi: bool,
}

impl Default for RtxConfig {
    fn default() -> Self {
        Self {
            mode: 0,
            shadows: true,
            reflections: true,
            gi: true,
        }
    }
}

impl RtxConfig {
    pub fn is_enabled(self) -> bool {
        self.mode > 0
    }

    pub fn feature_mask(self) -> u32 {
        if self.mode <= 0 {
            return 0;
        }
        let mut mask = 0u32;
        if self.shadows {
            mask |= FEAT_SHADOWS;
        }
        if self.mode >= 2 || self.reflections {
            mask |= FEAT_REFLECTIONS;
        }
        if self.gi {
            mask |= FEAT_GI;
        }
        mask
    }
}

/// Checks whether the active `wgpu::Device` / backend supports GPU BVH ray tracing.
/// Returns `(supported, optional_human_readable_reason)`.
pub fn check_rtx_capability(
    backend: wgpu::Backend,
    limits: &wgpu::Limits,
) -> (bool, Option<String>) {
    if backend == wgpu::Backend::Gl {
        return (
            false,
            Some("Ray Tracing requires Vulkan, DX12, Metal, or WebGPU (unavailable on OpenGL/WebGL2).".into()),
        );
    }
    if limits.max_storage_buffers_per_shader_stage < MIN_RTX_STORAGE_BUFFERS_PER_STAGE {
        return (
            false,
            Some(format!(
                "GPU reports {} storage buffers/stage (need >= {MIN_RTX_STORAGE_BUFFERS_PER_STAGE}).",
                limits.max_storage_buffers_per_shader_stage
            )),
        );
    }
    if limits.max_storage_buffer_binding_size < MIN_RTX_STORAGE_BUFFER_BYTES {
        let mib = limits.max_storage_buffer_binding_size as f64 / (1024.0 * 1024.0);
        return (
            false,
            Some(format!(
                "GPU storage buffer limit ({mib:.1} MiB) is below the 16 MiB RTX BVH minimum."
            )),
        );
    }
    (true, None)
}

/// Compact 32-byte flat BVH node uploaded to GPU storage buffers.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct BvhNode {
    pub aabb_min: [f32; 3],
    pub left_or_first: u32,
    pub aabb_max: [f32; 3],
    pub tri_count: u32,
}

/// Compact 96-byte BVH triangle carrying geometry, material flags, diffuse albedo, glossiness,
/// and exact barycentric lightmap UVs for shading reflections & indirect bounce.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct RtxTri {
    pub v0: [f32; 3],
    pub flags: u32,
    pub e1: [f32; 3],
    pub albedo_packed: u32,
    pub e2: [f32; 3],
    pub gloss: f32,
    pub normal: [f32; 3],
    pub model_id: u32,
    pub lm0: [f32; 2],
    pub lm_e1: [f32; 2],
    pub lm_e2: [f32; 2],
    pub extra: [f32; 2],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RtxUniforms {
    inv_view_proj: [[f32; 4]; 4],
    camera_pos_time: [f32; 4],
    sun_dir_intensity: [f32; 4],
    sun_color_overbright: [f32; 4],
    viewport: [f32; 4],
    screen_frame: [f32; 4],
    flags_counts: [u32; 4],
    hidden_models: [u32; 4],
    /// `x` = near plane, `y` = far plane (`movevars.zmax`) of the scene projection.
    depth_range: [f32; 4],
    point_pos_rad: [[f32; 4]; 8],
    point_col_str: [[f32; 4]; 8],
}

/// Static light fixture extracted from BSP `light` / `light_spot` entities.
#[derive(Clone, Copy, Debug)]
pub struct MapLightFixture {
    pub origin: Vec3,
    pub radius: f32,
    pub color: [f32; 3],
    pub strength: f32,
}

/// CPU-built flat SAH BVH and triangle buffer ready for GPU upload.
#[derive(Debug, Clone)]
pub struct BuiltRtxBvh {
    pub nodes: Vec<BvhNode>,
    pub tris: Vec<RtxTri>,
    pub max_depth: usize,
    pub water_tri_count: usize,
    pub glossy_tri_count: usize,
    pub map_lights: Vec<MapLightFixture>,
}

/// Per-frame parameters for [`RtxRenderer::execute`].
pub struct RtxFrameParams<'a> {
    pub inv_view_proj: Mat4,
    pub camera_pos: Vec3,
    pub time_sec: f32,
    pub sky_vec: Vec3,
    pub sky_color: Option<[f32; 3]>,
    pub gl_overbright: bool,
    pub viewport: (f32, f32, f32, f32),
    pub lights: &'a GpuLightsUniform,
    pub hidden_models: [u32; 4],
    pub config: RtxConfig,
    /// Far clip distance of the scene projection (`movevars.zmax` / `gl_zmax`).
    pub z_far: f32,
}

fn pack_rgba8(r: f32, g: f32, b: f32, a: f32) -> u32 {
    let rb = (r.clamp(0.0, 1.0) * 255.0).round() as u32;
    let gb = (g.clamp(0.0, 1.0) * 255.0).round() as u32;
    let bb = (b.clamp(0.0, 1.0) * 255.0).round() as u32;
    let ab = (a.clamp(0.0, 1.0) * 255.0).round() as u32;
    rb | (gb << 8) | (bb << 16) | (ab << 24)
}

fn average_texture_color_and_opacity(tex: &DecodedTexture) -> ([f32; 3], f32) {
    let total_px = (tex.width as usize).saturating_mul(tex.height as usize);
    if total_px == 0 || tex.rgba.len() < 4 {
        return ([0.6, 0.6, 0.6], 1.0);
    }
    // Sample up to ~256 evenly strided texels so BVH build stays ultra-fast even on 512x512 textures.
    let stride = (total_px / 256).max(1);
    let mut r_sum = 0.0f64;
    let mut g_sum = 0.0f64;
    let mut b_sum = 0.0f64;
    let mut opaque_count = 0usize;
    let mut sampled = 0usize;
    let mut idx = 0usize;
    while idx < total_px && idx * 4 + 3 < tex.rgba.len() {
        let base = idx * 4;
        let a = tex.rgba[base + 3];
        if a >= 128 {
            r_sum += f64::from(tex.rgba[base]);
            g_sum += f64::from(tex.rgba[base + 1]);
            b_sum += f64::from(tex.rgba[base + 2]);
            opaque_count += 1;
        }
        sampled += 1;
        idx += stride;
    }
    if sampled == 0 || opaque_count == 0 {
        return ([0.5, 0.5, 0.5], 0.25);
    }
    let inv = 1.0 / (opaque_count as f64 * 255.0);
    let rgb = [
        (r_sum * inv) as f32,
        (g_sum * inv) as f32,
        (b_sum * inv) as f32,
    ];
    let opacity = (opaque_count as f32 / sampled as f32).clamp(0.15, 1.0);
    (rgb, opacity)
}

fn classify_material(
    tex: &DecodedTexture,
    surf_flags: u32,
    avg_rgb: [f32; 3],
    materials: &MaterialTable,
) -> (u32, f32, f32) {
    let lower = tex.name.to_ascii_lowercase();
    let mut flags = 0u32;
    let mut gloss = 0.0f32;
    let mut emissive = 0.0f32;

    if (surf_flags & SURF_FLAG_ALPHATEST) != 0 || tex.alpha_test {
        flags |= RTX_MAT_ALPHATEST;
    }
    if (surf_flags & SURF_FLAG_NO_LIGHTMAP) != 0 {
        flags |= RTX_MAT_NO_LIGHTMAP;
    }
    let is_water = (surf_flags & SURF_FLAG_WATER) != 0
        || lower.starts_with('!')
        || lower.starts_with('*')
        || lower.contains("water");
    if is_water {
        flags |= RTX_MAT_WATER;
        gloss = 0.90;
        return (flags, gloss, 0.0);
    }

    let is_emissive = lower.starts_with('~')
        || lower.starts_with("+0~")
        || lower.contains("light")
        || lower.contains("lamp")
        || lower.contains("fluor")
        || ((surf_flags & SURF_FLAG_NO_LIGHTMAP) != 0
            && (avg_rgb[0] + avg_rgb[1] + avg_rgb[2]) > 2.1);
    if is_emissive {
        flags |= RTX_MAT_EMISSIVE;
        emissive = 0.85;
    }

    let mat = materials.lookup(&tex.name);
    match mat {
        SurfaceMaterial::Tile | SurfaceMaterial::Glass => {
            flags |= RTX_MAT_GLOSSY;
            gloss = 0.44;
        }
        SurfaceMaterial::Metal | SurfaceMaterial::Computer => {
            flags |= RTX_MAT_GLOSSY;
            gloss = 0.30;
        }
        SurfaceMaterial::Slosh => {
            flags |= RTX_MAT_WATER;
            gloss = 0.88;
        }
        _ => {
            if lower.contains("marble")
                || lower.contains("floor")
                || lower.contains("wet")
                || lower.contains("pool")
                || lower.contains("polish")
                || lower.contains("ceramic")
            {
                flags |= RTX_MAT_GLOSSY;
                gloss = 0.34;
            }
        }
    }

    (flags, gloss, emissive)
}

fn extract_map_lights(map: &BspMap) -> Vec<MapLightFixture> {
    let mut lights = Vec::new();
    for ent in &map.entities {
        let cls = ent.classname();
        if !cls.eq_ignore_ascii_case("light") && !cls.eq_ignore_ascii_case("light_spot") {
            continue;
        }
        let Some(origin) = ent.get_vec3("origin") else {
            continue;
        };
        let (color, brightness) = if let Some(raw) = ent.get("_light") {
            let vals: Vec<f32> = raw
                .split_whitespace()
                .filter_map(|s| s.parse::<f32>().ok())
                .collect();
            if vals.len() >= 4 {
                (
                    [
                        (vals[0] / 255.0).clamp(0.0, 1.0),
                        (vals[1] / 255.0).clamp(0.0, 1.0),
                        (vals[2] / 255.0).clamp(0.0, 1.0),
                    ],
                    vals[3].clamp(0.0, 1000.0),
                )
            } else if vals.len() >= 3 {
                (
                    [
                        (vals[0] / 255.0).clamp(0.0, 1.0),
                        (vals[1] / 255.0).clamp(0.0, 1.0),
                        (vals[2] / 255.0).clamp(0.0, 1.0),
                    ],
                    200.0,
                )
            } else {
                ([1.0, 0.94, 0.82], 200.0)
            }
        } else {
            ([1.0, 0.94, 0.82], 200.0)
        };
        if brightness < 60.0 {
            continue;
        }
        let radius = (brightness * 1.45).clamp(140.0, 520.0);
        let strength = (brightness / 260.0).clamp(0.35, 1.25);
        lights.push(MapLightFixture {
            origin,
            radius,
            color,
            strength,
        });
    }
    lights
}

/// Infers a plausible downward `sky_vec` (so `-sky_vec` points toward the sun) and sun tint
/// from the brightest upper-hemisphere texel of the 6-face GoldSrc skybox when a map omits
/// a `light_environment` entity.
pub fn infer_sun_from_skybox(sky: &SkyboxTextures) -> (Vec3, [f32; 3]) {
    let mut best_score = -1.0f32;
    let mut best_dir = Vec3::new(0.45, 0.35, 0.82).normalize();
    let mut best_col = [1.0f32, 0.94, 0.84];

    // Inspect `up` (face 4) and upper halves of `rt` (0), `bk` (1), `lf` (2), `ft` (3).
    for face_idx in [4usize, 0, 1, 2, 3] {
        let face = &sky.faces[face_idx];
        let w = face.width.max(1) as usize;
        let h = face.height.max(1) as usize;
        let max_y = if face_idx == 4 { h } else { (h / 2).max(1) };
        let step_x = (w / 16).max(1);
        let step_y = (max_y / 16).max(1);
        for y in (0..max_y).step_by(step_y) {
            let v = (y as f32 + 0.5) / h as f32;
            for x in (0..w).step_by(step_x) {
                let u = (x as f32 + 0.5) / w as f32;
                let off = (y * w + x) * 4;
                if off + 2 >= face.rgba.len() {
                    continue;
                }
                let r = f32::from(face.rgba[off]) / 255.0;
                let g = f32::from(face.rgba[off + 1]) / 255.0;
                let b = f32::from(face.rgba[off + 2]) / 255.0;
                let luma = 0.299 * r + 0.587 * g + 0.114 * b;
                if luma > best_score {
                    best_score = luma;
                    let s = 2.0 * u - 1.0;
                    let t = 2.0 * v - 1.0;
                    let dir = match face_idx {
                        0 => Vec3::new(1.0, -s, -t),
                        1 => Vec3::new(s, 1.0, -t),
                        2 => Vec3::new(-1.0, s, -t),
                        3 => Vec3::new(-s, -1.0, -t),
                        _ => Vec3::new(t, -s, 1.0),
                    }
                    .normalize_or(Vec3::Z);
                    best_dir = dir;
                    let max_c = r.max(g).max(b).max(0.25);
                    best_col = [
                        (r / max_c).clamp(0.55, 1.0),
                        (g / max_c).clamp(0.55, 1.0),
                        (b / max_c).clamp(0.55, 1.0),
                    ];
                }
            }
        }
    }

    // Clamp elevation so inferred sun rays always shine downward meaningfully (`z_sun >= 0.35`).
    let mut to_sun = best_dir;
    if to_sun.z < 0.35 {
        to_sun.z = 0.45;
        to_sun = to_sun.normalize();
    }
    (-to_sun, best_col)
}

#[derive(Clone, Copy)]
struct TriBounds {
    min: [f32; 3],
    max: [f32; 3],
    centroid: [f32; 3],
}

#[inline]
fn aabb_area(min: [f32; 3], max: [f32; 3]) -> f32 {
    let ex = (max[0] - min[0]).max(0.0);
    let ey = (max[1] - min[1]).max(0.0);
    let ez = (max[2] - min[2]).max(0.0);
    ex * ey + ey * ez + ez * ex
}

#[inline]
fn aabb_grow(min: &mut [f32; 3], max: &mut [f32; 3], o_min: [f32; 3], o_max: [f32; 3]) {
    if o_min[0] < min[0] {
        min[0] = o_min[0];
    }
    if o_min[1] < min[1] {
        min[1] = o_min[1];
    }
    if o_min[2] < min[2] {
        min[2] = o_min[2];
    }
    if o_max[0] > max[0] {
        max[0] = o_max[0];
    }
    if o_max[1] > max[1] {
        max[1] = o_max[1];
    }
    if o_max[2] > max[2] {
        max[2] = o_max[2];
    }
}

/// Builds a compact flat 8-bin SAH BVH over world BSP + brush submodel triangles.
pub fn build_sah_bvh(map: &BspMap, materials: &MaterialTable) -> BuiltRtxBvh {
    // Precompute texture average colors & material classifications once per texture.
    let tex_meta: Vec<([f32; 3], f32, u32, f32, f32)> = map
        .textures
        .iter()
        .map(|tex| {
            let (avg_rgb, opacity) = average_texture_color_and_opacity(tex);
            let (flags, gloss, emissive) = classify_material(tex, 0, avg_rgb, materials);
            (avg_rgb, opacity, flags, gloss, emissive)
        })
        .collect();

    let est_tris: usize = map
        .batches
        .iter()
        .filter(|b| b.render_mode != RenderMode::Additive)
        .map(|b| (b.index_count / 3) as usize)
        .sum();
    let mut raw_tris = Vec::with_capacity(est_tris);
    let mut tri_bounds = Vec::with_capacity(est_tris);
    let mut water_tri_count = 0usize;
    let mut glossy_tri_count = 0usize;

    for batch in &map.batches {
        if batch.render_mode == RenderMode::Additive {
            continue;
        }
        let Some(tex) = map.textures.get(batch.texture_index) else {
            continue;
        };
        let (avg_rgb, opacity, base_flags, base_gloss, base_emissive) =
            tex_meta[batch.texture_index];

        let first = batch.first_index as usize;
        let end = first
            .saturating_add(batch.index_count as usize)
            .min(map.render_indices.len());
        let mut idx = first;
        while idx + 2 < end {
            let i0 = map.render_indices[idx] as usize;
            let i1 = map.render_indices[idx + 1] as usize;
            let i2 = map.render_indices[idx + 2] as usize;
            idx += 3;

            let (Some(v0), Some(v1), Some(v2)) = (
                map.render_vertices.get(i0),
                map.render_vertices.get(i1),
                map.render_vertices.get(i2),
            ) else {
                continue;
            };

            let p0 = Vec3::from_array(v0.position);
            let p1 = Vec3::from_array(v1.position);
            let p2 = Vec3::from_array(v2.position);
            let e1 = p1 - p0;
            let e2 = p2 - p0;
            let cross_n = e1.cross(e2);
            if cross_n.length_squared() < 1e-6 {
                continue;
            }
            let normal = Vec3::from_array(v0.normal)
                .try_normalize()
                .unwrap_or_else(|| cross_n.normalize());

            let (mut flags, mut gloss, mut emissive) = (base_flags, base_gloss, base_emissive);
            if (v0.flags & SURF_FLAG_WATER) != 0 {
                flags |= RTX_MAT_WATER;
                gloss = 0.90;
                emissive = 0.0;
            }
            if (v0.flags & SURF_FLAG_ALPHATEST) != 0
                || batch.render_mode == RenderMode::AlphaTest
                || tex.alpha_test
            {
                flags |= RTX_MAT_ALPHATEST;
            }
            if (v0.flags & SURF_FLAG_NO_LIGHTMAP) != 0 {
                flags |= RTX_MAT_NO_LIGHTMAP;
            }
            // Skip non-water glass/translucent brush decals from occluding solid shadows unless alpha-tested.
            if batch.render_mode == RenderMode::Transparent
                && (flags & RTX_MAT_WATER) == 0
                && v0.alpha < 0.45
            {
                flags |= RTX_MAT_ALPHATEST;
            }

            if (flags & RTX_MAT_WATER) != 0 {
                water_tri_count += 1;
            } else if (flags & RTX_MAT_GLOSSY) != 0 {
                glossy_tri_count += 1;
            }

            let min = p0.min(p1).min(p2);
            let max = p0.max(p1).max(p2);
            let centroid = (min + max) * 0.5;

            raw_tris.push(RtxTri {
                v0: p0.to_array(),
                flags,
                e1: e1.to_array(),
                albedo_packed: pack_rgba8(avg_rgb[0], avg_rgb[1], avg_rgb[2], emissive),
                e2: e2.to_array(),
                gloss,
                normal: normal.to_array(),
                model_id: batch.model_index as u32,
                lm0: v0.lm_uv,
                lm_e1: [v1.lm_uv[0] - v0.lm_uv[0], v1.lm_uv[1] - v0.lm_uv[1]],
                lm_e2: [v2.lm_uv[0] - v0.lm_uv[0], v2.lm_uv[1] - v0.lm_uv[1]],
                extra: [opacity, 0.0],
            });
            tri_bounds.push(TriBounds {
                min: min.to_array(),
                max: max.to_array(),
                centroid: centroid.to_array(),
            });
        }
    }

    let map_lights = extract_map_lights(map);
    let tri_count = raw_tris.len();
    if tri_count == 0 {
        return BuiltRtxBvh {
            nodes: vec![BvhNode::zeroed()],
            tris: vec![RtxTri::zeroed()],
            max_depth: 0,
            water_tri_count: 0,
            glossy_tri_count: 0,
            map_lights,
        };
    }

    let mut indices: Vec<u32> = (0..tri_count as u32).collect();
    let mut nodes: Vec<BvhNode> = Vec::with_capacity(tri_count * 2);
    nodes.push(BvhNode::zeroed());

    let mut stack: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(64);
    stack.push((0, 0, tri_count, 1));
    let mut max_depth = 1usize;

    while let Some((node_idx, first, count, depth)) = stack.pop() {
        max_depth = max_depth.max(depth);
        let mut bmin = [f32::INFINITY; 3];
        let mut bmax = [f32::NEG_INFINITY; 3];
        let mut cmin = [f32::INFINITY; 3];
        let mut cmax = [f32::NEG_INFINITY; 3];
        for &ti in &indices[first..first + count] {
            let tb = &tri_bounds[ti as usize];
            aabb_grow(&mut bmin, &mut bmax, tb.min, tb.max);
            let cx = tb.centroid[0];
            let cy = tb.centroid[1];
            let cz = tb.centroid[2];
            if cx < cmin[0] {
                cmin[0] = cx;
            }
            if cy < cmin[1] {
                cmin[1] = cy;
            }
            if cz < cmin[2] {
                cmin[2] = cz;
            }
            if cx > cmax[0] {
                cmax[0] = cx;
            }
            if cy > cmax[1] {
                cmax[1] = cy;
            }
            if cz > cmax[2] {
                cmax[2] = cz;
            }
        }
        nodes[node_idx].aabb_min = bmin;
        nodes[node_idx].aabb_max = bmax;

        // Keep BVH depth safely inside WGSL's 32-entry traversal stack.
        if count <= MAX_LEAF_TRIS || depth >= 29 {
            nodes[node_idx].left_or_first = first as u32;
            nodes[node_idx].tri_count = count as u32;
            continue;
        }

        let mut best_axis = usize::MAX;
        let mut best_split = 0.0f32;

        if count <= 16 {
            // Fast midpoint split on longest centroid axis for tiny subtrees near leaves.
            let ex = cmax[0] - cmin[0];
            let ey = cmax[1] - cmin[1];
            let ez = cmax[2] - cmin[2];
            let (axis, ext) = if ex >= ey && ex >= ez {
                (0, ex)
            } else if ey >= ez {
                (1, ey)
            } else {
                (2, ez)
            };
            if ext >= 1e-4 {
                best_axis = axis;
                best_split = 0.5 * (cmin[axis] + cmax[axis]);
            }
        } else {
            let parent_area = aabb_area(bmin, bmax).max(1e-6);
            let mut best_cost = f32::INFINITY;

            for axis in 0..3 {
                let extent = cmax[axis] - cmin[axis];
                if extent < 1e-4 {
                    continue;
                }
                let mut bin_count = [0u32; SAH_BINS];
                let mut bin_min = [[f32::INFINITY; 3]; SAH_BINS];
                let mut bin_max = [[f32::NEG_INFINITY; 3]; SAH_BINS];
                let scale = (SAH_BINS as f32) / extent;

                for &ti in &indices[first..first + count] {
                    let tb = &tri_bounds[ti as usize];
                    let b = (((tb.centroid[axis] - cmin[axis]) * scale) as usize).min(SAH_BINS - 1);
                    bin_count[b] += 1;
                    aabb_grow(&mut bin_min[b], &mut bin_max[b], tb.min, tb.max);
                }

                let mut left_area = [0.0f32; SAH_BINS - 1];
                let mut left_count = [0u32; SAH_BINS - 1];
                let mut lmin = [f32::INFINITY; 3];
                let mut lmax = [f32::NEG_INFINITY; 3];
                let mut lsum = 0u32;
                for i in 0..(SAH_BINS - 1) {
                    lsum += bin_count[i];
                    left_count[i] = lsum;
                    if bin_count[i] > 0 {
                        aabb_grow(&mut lmin, &mut lmax, bin_min[i], bin_max[i]);
                    }
                    left_area[i] = if lsum > 0 { aabb_area(lmin, lmax) } else { 0.0 };
                }

                let mut rmin = [f32::INFINITY; 3];
                let mut rmax = [f32::NEG_INFINITY; 3];
                let mut rsum = 0u32;
                for i in (0..(SAH_BINS - 1)).rev() {
                    rsum += bin_count[i + 1];
                    if bin_count[i + 1] > 0 {
                        aabb_grow(&mut rmin, &mut rmax, bin_min[i + 1], bin_max[i + 1]);
                    }
                    if left_count[i] > 0 && rsum > 0 {
                        let rarea = aabb_area(rmin, rmax);
                        let cost = left_area[i] * (left_count[i] as f32) + rarea * (rsum as f32);
                        if cost < best_cost {
                            best_cost = cost;
                            best_axis = axis;
                            best_split = cmin[axis] + extent * ((i + 1) as f32 / SAH_BINS as f32);
                        }
                    }
                }
            }

            let _ = parent_area;
        }

        let mid = if best_axis != usize::MAX {
            let mut i = first;
            let mut j = first + count;
            while i < j {
                let ti = indices[i] as usize;
                if tri_bounds[ti].centroid[best_axis] < best_split {
                    i += 1;
                } else {
                    j -= 1;
                    indices.swap(i, j);
                }
            }
            if i == first || i == first + count {
                first + count / 2
            } else {
                i
            }
        } else {
            first + count / 2
        };

        let left_count = mid - first;
        let right_count = count - left_count;
        let left_idx = nodes.len();
        let right_idx = left_idx + 1;
        nodes.push(BvhNode::zeroed());
        nodes.push(BvhNode::zeroed());
        nodes[node_idx].left_or_first = left_idx as u32;
        nodes[node_idx].tri_count = 0;

        stack.push((right_idx, mid, right_count, depth + 1));
        stack.push((left_idx, first, left_count, depth + 1));
    }

    let ordered_tris: Vec<RtxTri> = indices.into_iter().map(|i| raw_tris[i as usize]).collect();
    BuiltRtxBvh {
        nodes,
        tris: ordered_tris,
        max_depth,
        water_tri_count,
        glossy_tri_count,
        map_lights,
    }
}

struct RtxSceneGpu {
    bvh_nodes_buf: wgpu::Buffer,
    rtx_tris_buf: wgpu::Buffer,
    node_count: u32,
    tri_count: u32,
    water_tri_count: usize,
    glossy_tri_count: usize,
    max_depth: usize,
    map_lights: Vec<MapLightFixture>,
    bvh_bg: wgpu::BindGroup,
}

struct RtxScreenTargets {
    width: u32,
    height: u32,
    scene_color_tex: wgpu::Texture,
    scene_color_view: wgpu::TextureView,
    scene_depth_tex: wgpu::Texture,
    scene_depth_view: wgpu::TextureView,
    shadow_gi_a_view: wgpu::TextureView,
    refl_a_view: wgpu::TextureView,
    shadow_gi_b_view: wgpu::TextureView,
    refl_b_view: wgpu::TextureView,
    common_bg: wgpu::BindGroup,
    denoise_a_bg: wgpu::BindGroup,
    denoise_b_bg: wgpu::BindGroup,
}

/// GPU BVH ray-tracing + edge-stopping à-trous denoiser subsystem.
pub struct RtxRenderer {
    supported: bool,
    unavailable_reason: Option<String>,
    color_format: wgpu::TextureFormat,
    common_bgl: Option<wgpu::BindGroupLayout>,
    bvh_bgl: Option<wgpu::BindGroupLayout>,
    denoise_bgl: Option<wgpu::BindGroupLayout>,
    empty_bg: Option<wgpu::BindGroup>,
    trace_pipeline: Option<wgpu::RenderPipeline>,
    atrous_pipeline: Option<wgpu::RenderPipeline>,
    composite_pipeline: Option<wgpu::RenderPipeline>,
    uniform_buf: Option<wgpu::Buffer>,
    linear_sampler: Option<wgpu::Sampler>,
    sky_view: Option<wgpu::TextureView>,
    fallback_lightmap_view: Option<wgpu::TextureView>,
    scene_gpu: Option<RtxSceneGpu>,
    targets: Option<RtxScreenTargets>,
    inferred_sky: Option<(Vec3, [f32; 3])>,
    pending_sky: Option<SkyboxTextures>,
    bvh_dirty: bool,
    last_build_ms: f32,
    frame_counter: u32,
}

impl RtxRenderer {
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        backend: wgpu::Backend,
        color_format: wgpu::TextureFormat,
    ) -> Self {
        let (supported, unavailable_reason) = check_rtx_capability(backend, &device.limits());
        if !supported {
            return Self {
                supported: false,
                unavailable_reason,
                color_format,
                common_bgl: None,
                bvh_bgl: None,
                denoise_bgl: None,
                empty_bg: None,
                trace_pipeline: None,
                atrous_pipeline: None,
                composite_pipeline: None,
                uniform_buf: None,
                linear_sampler: None,
                sky_view: None,
                fallback_lightmap_view: None,
                scene_gpu: None,
                targets: None,
                inferred_sky: None,
                pending_sky: None,
                bvh_dirty: false,
                last_build_ms: 0.0,
                frame_counter: 0,
            };
        }

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rtx.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/rtx.wgsl").into()),
        });

        let common_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rtx_common_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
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
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let bvh_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rtx_bvh_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 4,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let empty_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rtx_empty_bgl"),
            entries: &[],
        });
        let empty_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rtx_empty_bg"),
            layout: &empty_bgl,
            entries: &[],
        });

        let denoise_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rtx_denoise_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let trace_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rtx_trace_layout"),
            bind_group_layouts: &[Some(&common_bgl), Some(&bvh_bgl)],
            immediate_size: 0,
        });
        let denoise_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rtx_denoise_layout"),
            bind_group_layouts: &[Some(&common_bgl), Some(&empty_bgl), Some(&denoise_bgl)],
            immediate_size: 0,
        });

        let mrt_targets = [
            Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba16Float,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            }),
            Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba16Float,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            }),
        ];
        let trace_pipeline = build_rtx_pipeline(
            device,
            &trace_layout,
            &shader,
            "fs_rtx_trace",
            "rtx_trace_pipeline",
            &mrt_targets,
        );
        let atrous_pipeline = build_rtx_pipeline(
            device,
            &denoise_layout,
            &shader,
            "fs_rtx_atrous",
            "rtx_atrous_pipeline",
            &mrt_targets,
        );
        let composite_targets = [Some(wgpu::ColorTargetState {
            format: color_format,
            blend: None,
            write_mask: wgpu::ColorWrites::ALL,
        })];
        let composite_pipeline = build_rtx_pipeline(
            device,
            &denoise_layout,
            &shader,
            "fs_rtx_composite",
            "rtx_composite_pipeline",
            &composite_targets,
        );

        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rtx_uniform_buf"),
            contents: bytemuck::bytes_of(&RtxUniforms::zeroed()),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let linear_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("rtx_linear_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let fallback_lm = create_solid_rgba_view(device, queue, "rtx_fallback_lm", [255; 4]);
        let default_sky = create_default_sky_array_view(device, queue);

        Self {
            supported: true,
            unavailable_reason: None,
            color_format,
            common_bgl: Some(common_bgl),
            bvh_bgl: Some(bvh_bgl),
            denoise_bgl: Some(denoise_bgl),
            empty_bg: Some(empty_bg),
            trace_pipeline: Some(trace_pipeline),
            atrous_pipeline: Some(atrous_pipeline),
            composite_pipeline: Some(composite_pipeline),
            uniform_buf: Some(uniform_buf),
            linear_sampler: Some(linear_sampler),
            sky_view: Some(default_sky),
            fallback_lightmap_view: Some(fallback_lm),
            scene_gpu: None,
            targets: None,
            inferred_sky: None,
            pending_sky: None,
            bvh_dirty: false,
            last_build_ms: 0.0,
            frame_counter: 0,
        }
    }

    pub fn is_supported(&self) -> bool {
        self.supported
    }

    pub fn unavailable_reason(&self) -> Option<&str> {
        self.unavailable_reason.as_deref()
    }

    pub fn has_bvh(&self) -> bool {
        self.scene_gpu.is_some()
    }

    pub fn last_build_ms(&self) -> f32 {
        self.last_build_ms
    }

    pub fn bvh_stats(&self) -> Option<(u32, u32, usize, usize, usize)> {
        self.scene_gpu.as_ref().map(|g| {
            (
                g.node_count,
                g.tri_count,
                g.max_depth,
                g.water_tri_count,
                g.glossy_tri_count,
            )
        })
    }

    /// Marks the current map BVH dirty and stashes skybox textures for lazy upload when `r_rtx > 0`.
    /// Does zero heavy work so `r_rtx 0` map loads have zero overhead.
    pub fn on_map_loaded(&mut self, sky: &SkyboxTextures) {
        self.scene_gpu = None;
        self.inferred_sky = None;
        self.pending_sky = Some(sky.clone());
        self.bvh_dirty = true;
    }

    pub fn on_map_unloaded(&mut self) {
        self.scene_gpu = None;
        self.inferred_sky = None;
        self.pending_sky = None;
        self.bvh_dirty = false;
    }

    /// Releases screen-sized RT intermediate targets when `r_rtx 0` is active.
    pub fn release_screen_targets(&mut self) {
        self.targets = None;
    }

    /// Lazily builds the flat SAH BVH and uploads BVH + skybox buffers to the GPU.
    /// Returns `true` when GPU BVH resources are ready.
    pub fn ensure_scene_uploaded(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        map: &BspMap,
        lightmap_view: Option<&wgpu::TextureView>,
        materials: &MaterialTable,
    ) -> bool {
        if !self.supported {
            return false;
        }
        if !self.bvh_dirty && self.scene_gpu.is_some() {
            return true;
        }
        let (Some(bvh_bgl), Some(sampler), Some(fallback_lm)) = (
            self.bvh_bgl.as_ref(),
            self.linear_sampler.as_ref(),
            self.fallback_lightmap_view.as_ref(),
        ) else {
            return false;
        };

        if let Some(sky) = self.pending_sky.take() {
            self.inferred_sky = Some(infer_sun_from_skybox(&sky));
            self.sky_view = Some(upload_sky_array_texture(device, queue, &sky));
        }

        #[cfg(not(target_arch = "wasm32"))]
        let t0 = std::time::Instant::now();

        let built = build_sah_bvh(map, materials);

        #[cfg(not(target_arch = "wasm32"))]
        {
            self.last_build_ms = t0.elapsed().as_secs_f32() * 1000.0;
        }

        let bvh_nodes_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rtx_bvh_nodes_buf"),
            contents: bytemuck::cast_slice(&built.nodes),
            usage: wgpu::BufferUsages::STORAGE,
        });
        let rtx_tris_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("rtx_tris_buf"),
            contents: bytemuck::cast_slice(&built.tris),
            usage: wgpu::BufferUsages::STORAGE,
        });

        let lm_view = lightmap_view.unwrap_or(fallback_lm);
        let Some(sky_view) = self.sky_view.as_ref() else {
            return false;
        };

        let bvh_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rtx_bvh_bg"),
            layout: bvh_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: bvh_nodes_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: rtx_tris_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(lm_view),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(sky_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        });

        self.scene_gpu = Some(RtxSceneGpu {
            bvh_nodes_buf,
            rtx_tris_buf,
            node_count: built.nodes.len() as u32,
            tri_count: built.tris.len() as u32,
            water_tri_count: built.water_tri_count,
            glossy_tri_count: built.glossy_tri_count,
            max_depth: built.max_depth,
            map_lights: built.map_lights,
            bvh_bg,
        });
        self.bvh_dirty = false;
        true
    }

    /// Ensures the pre-RTX 3D scene color/depth targets and ping-pong denoiser buffers match `(w, h)`.
    pub fn ensure_screen_targets(&mut self, device: &wgpu::Device, width: u32, height: u32) {
        if !self.supported {
            return;
        }
        let w = width.max(1);
        let h = height.max(1);
        if self
            .targets
            .as_ref()
            .is_some_and(|t| t.width == w && t.height == h)
        {
            return;
        }
        let (Some(common_bgl), Some(denoise_bgl), Some(ubuf)) = (
            self.common_bgl.as_ref(),
            self.denoise_bgl.as_ref(),
            self.uniform_buf.as_ref(),
        ) else {
            return;
        };

        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let scene_color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rtx_scene_color"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let scene_color_view = scene_color_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let scene_depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("rtx_scene_depth"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let scene_depth_view = scene_depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let make_rt = |label: &str| {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba16Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            tex.create_view(&wgpu::TextureViewDescriptor::default())
        };
        let shadow_gi_a_view = make_rt("rtx_shadow_gi_a");
        let refl_a_view = make_rt("rtx_refl_a");
        let shadow_gi_b_view = make_rt("rtx_shadow_gi_b");
        let refl_b_view = make_rt("rtx_refl_b");

        let common_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rtx_common_bg"),
            layout: common_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&scene_depth_view),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(&scene_color_view),
                },
            ],
        });
        let denoise_a_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rtx_denoise_a_bg"),
            layout: denoise_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&shadow_gi_a_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&refl_a_view),
                },
            ],
        });
        let denoise_b_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rtx_denoise_b_bg"),
            layout: denoise_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&shadow_gi_b_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&refl_b_view),
                },
            ],
        });

        self.targets = Some(RtxScreenTargets {
            width: w,
            height: h,
            scene_color_tex,
            scene_color_view,
            scene_depth_tex,
            scene_depth_view,
            shadow_gi_a_view,
            refl_a_view,
            shadow_gi_b_view,
            refl_b_view,
            common_bg,
            denoise_a_bg,
            denoise_b_bg,
        });
    }

    /// Returns `(scene_color_view, scene_depth_view)` where the 3D world pass should render
    /// before [`Self::execute`] runs ray-tracing & denoising.
    pub fn scene_input_views(&self) -> Option<(&wgpu::TextureView, &wgpu::TextureView)> {
        self.targets
            .as_ref()
            .map(|t| (&t.scene_color_view, &t.scene_depth_view))
    }

    /// Returns the underlying color & depth textures (for inspection/tests).
    pub fn scene_input_textures(&self) -> Option<(&wgpu::Texture, &wgpu::Texture)> {
        self.targets
            .as_ref()
            .map(|t| (&t.scene_color_tex, &t.scene_depth_tex))
    }

    /// Executes the 3-pass RTX pipeline (`rtx_trace` -> `rtx_atrous` step 1 -> `rtx_composite`
    /// step 2) writing the final ray-traced 3D world into `dst_view`.
    pub fn execute(
        &mut self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        dst_view: &wgpu::TextureView,
        params: &RtxFrameParams<'_>,
    ) -> bool {
        let (
            Some(scene),
            Some(targets),
            Some(ubuf),
            Some(empty_bg),
            Some(trace_pipe),
            Some(atrous_pipe),
            Some(comp_pipe),
        ) = (
            self.scene_gpu.as_ref(),
            self.targets.as_ref(),
            self.uniform_buf.as_ref(),
            self.empty_bg.as_ref(),
            self.trace_pipeline.as_ref(),
            self.atrous_pipeline.as_ref(),
            self.composite_pipeline.as_ref(),
        )
        else {
            return false;
        };

        let _keep_buffers = (&scene.bvh_nodes_buf, &scene.rtx_tris_buf);

        // Select sun vector & color: map `light_environment` first, skybox inference fallback.
        let (eff_sky_vec, eff_sky_col) = if let Some(col) = params.sky_color {
            let max_c = col[0].max(col[1]).max(col[2]).max(1.0);
            (
                params.sky_vec,
                [
                    (col[0] / max_c).clamp(0.5, 1.0),
                    (col[1] / max_c).clamp(0.5, 1.0),
                    (col[2] / max_c).clamp(0.5, 1.0),
                ],
            )
        } else if let Some((sv, sc)) = self.inferred_sky {
            (sv, sc)
        } else {
            (params.sky_vec, [1.0, 0.94, 0.84])
        };

        // `sky_vec` points downward from sun; shadow rays march TOWARD `-sky_vec`.
        let mut sun_to = (-eff_sky_vec).normalize_or(Vec3::new(0.4, 0.3, 0.85).normalize());
        if sun_to.z < 0.15 {
            sun_to.z = 0.4;
            sun_to = sun_to.normalize();
        }

        // Pack up to 8 point lights: active dynamic lights first, then nearest static map lamps.
        let mut point_pos_rad = [[0.0f32; 4]; 8];
        let mut point_col_str = [[0.0f32; 4]; 8];
        let mut num_lights = 0usize;

        let nd = (params.lights.counts[0] as usize)
            .min(params.lights.dlight_pos_rad.len())
            .min(8);
        for i in 0..nd {
            let pr = params.lights.dlight_pos_rad[i];
            if pr[3] <= 1.0 {
                continue;
            }
            let c = params.lights.dlight_col[i];
            point_pos_rad[num_lights] = pr;
            point_col_str[num_lights] = [c[0], c[1], c[2], 1.15];
            num_lights += 1;
        }
        let ns = (params.lights.counts[1] as usize)
            .min(params.lights.spot_pos_rad.len())
            .min(8 - num_lights);
        for i in 0..ns {
            let pr = params.lights.spot_pos_rad[i];
            if pr[3] <= 1.0 {
                continue;
            }
            let c = params.lights.spot_col[i];
            point_pos_rad[num_lights] = pr;
            point_col_str[num_lights] = [c[0], c[1], c[2], 1.10];
            num_lights += 1;
        }
        if num_lights < 8 && !scene.map_lights.is_empty() {
            // Select nearest static map lamps to camera within 1024u without sorting the whole slice.
            let mut best: [(f32, usize); 8] = [(f32::INFINITY, usize::MAX); 8];
            let slots = 8 - num_lights;
            for (idx, ml) in scene.map_lights.iter().enumerate() {
                let d2 = (ml.origin - params.camera_pos).length_squared();
                if d2 > 1024.0 * 1024.0 {
                    continue;
                }
                let mut worst = 0usize;
                for s in 1..slots {
                    if best[s].0 > best[worst].0 {
                        worst = s;
                    }
                }
                if d2 < best[worst].0 {
                    best[worst] = (d2, idx);
                }
            }
            for &(_, idx) in best.iter().take(slots) {
                if idx == usize::MAX || num_lights >= 8 {
                    continue;
                }
                let ml = scene.map_lights[idx];
                point_pos_rad[num_lights] = [ml.origin.x, ml.origin.y, ml.origin.z, ml.radius];
                point_col_str[num_lights] = [ml.color[0], ml.color[1], ml.color[2], ml.strength];
                num_lights += 1;
            }
        }

        let uniforms = RtxUniforms {
            inv_view_proj: params.inv_view_proj.to_cols_array_2d(),
            camera_pos_time: [
                params.camera_pos.x,
                params.camera_pos.y,
                params.camera_pos.z,
                params.time_sec,
            ],
            sun_dir_intensity: [sun_to.x, sun_to.y, sun_to.z, 1.0],
            sun_color_overbright: [
                eff_sky_col[0],
                eff_sky_col[1],
                eff_sky_col[2],
                if params.gl_overbright { 2.0 } else { 1.0 },
            ],
            viewport: [
                params.viewport.0,
                params.viewport.1,
                params.viewport.2,
                params.viewport.3,
            ],
            screen_frame: [
                targets.width as f32,
                targets.height as f32,
                (self.frame_counter & 63) as f32,
                params.config.mode as f32,
            ],
            flags_counts: [
                params.config.feature_mask(),
                num_lights as u32,
                scene.node_count,
                scene.tri_count,
            ],
            hidden_models: params.hidden_models,
            depth_range: [4.0, params.z_far.max(5.0), 0.0, 0.0],
            point_pos_rad,
            point_col_str,
        };
        queue.write_buffer(ubuf, 0, bytemuck::bytes_of(&uniforms));
        self.frame_counter = self.frame_counter.wrapping_add(1);

        // Pass 1: Primary BVH lookup + shadow / reflection / 1-bounce GI rays -> (A_sg, A_rf)
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_rtx_trace_pass"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &targets.shadow_gi_a_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                    Some(wgpu::RenderPassColorAttachment {
                        view: &targets.refl_a_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                ],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(trace_pipe);
            pass.set_bind_group(0, &targets.common_bg, &[]);
            pass.set_bind_group(1, &scene.bvh_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        // Pass 2: Edge-stopping à-trous bilateral filter (step = 1): (A -> B)
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_rtx_atrous_pass"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &targets.shadow_gi_b_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                    Some(wgpu::RenderPassColorAttachment {
                        view: &targets.refl_b_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                ],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(atrous_pipe);
            pass.set_bind_group(0, &targets.common_bg, &[]);
            pass.set_bind_group(1, empty_bg, &[]);
            pass.set_bind_group(2, &targets.denoise_a_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        // Pass 3: Edge-stopping à-trous (step = 2) + crisp scene composite -> `dst_view`
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_rtx_composite_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: dst_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(comp_pipe);
            pass.set_bind_group(0, &targets.common_bg, &[]);
            pass.set_bind_group(1, empty_bg, &[]);
            pass.set_bind_group(2, &targets.denoise_b_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        true
    }
}

fn build_rtx_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    frag_entry: &str,
    label: &str,
    targets: &[Option<wgpu::ColorTargetState>],
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_fullscreen"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(frag_entry),
            compilation_options: Default::default(),
            targets,
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn create_solid_rgba_view(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    rgba: [u8; 4],
) -> wgpu::TextureView {
    let size = wgpu::Extent3d {
        width: 1,
        height: 1,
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
        &rgba,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        size,
    );
    tex.create_view(&wgpu::TextureViewDescriptor::default())
}

fn create_default_sky_array_view(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
    let size = wgpu::Extent3d {
        width: 2,
        height: 2,
        depth_or_array_layers: 6,
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rtx_default_sky_array"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let pixels: Vec<u8> = [148u8, 178, 212, 255].repeat(2 * 2 * 6);
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &pixels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8),
            rows_per_image: Some(2),
        },
        size,
    );
    tex.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}

fn resample_face_bilinear(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let sw = sw.max(1) as usize;
    let sh = sh.max(1) as usize;
    let dw = dw.max(1) as usize;
    let dh = dh.max(1) as usize;
    if sw == dw && sh == dh && src.len() >= dw * dh * 4 {
        return src[..dw * dh * 4].to_vec();
    }
    let mut out = vec![0u8; dw * dh * 4];
    for y in 0..dh {
        let sy = ((y as f32 + 0.5) * sh as f32 / dh as f32 - 0.5).clamp(0.0, (sh - 1) as f32);
        let y0 = sy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let fy = sy - y0 as f32;
        for x in 0..dw {
            let sx = ((x as f32 + 0.5) * sw as f32 / dw as f32 - 0.5).clamp(0.0, (sw - 1) as f32);
            let x0 = sx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let fx = sx - x0 as f32;
            let dst = (y * dw + x) * 4;
            let i00 = (y0 * sw + x0) * 4;
            let i10 = (y0 * sw + x1) * 4;
            let i01 = (y1 * sw + x0) * 4;
            let i11 = (y1 * sw + x1) * 4;
            if i11 + 3 >= src.len() {
                continue;
            }
            for c in 0..4 {
                let top = f32::from(src[i00 + c]) * (1.0 - fx) + f32::from(src[i10 + c]) * fx;
                let bot = f32::from(src[i01 + c]) * (1.0 - fx) + f32::from(src[i11 + c]) * fx;
                out[dst + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn upload_sky_array_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    sky: &SkyboxTextures,
) -> wgpu::TextureView {
    let dim = SKY_ARRAY_SIZE;
    let size = wgpu::Extent3d {
        width: dim,
        height: dim,
        depth_or_array_layers: 6,
    };
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("rtx_sky_array"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (layer, face) in sky.faces.iter().enumerate() {
        let pixels = resample_face_bilinear(&face.rgba, face.width, face.height, dim, dim);
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x: 0,
                    y: 0,
                    z: layer as u32,
                },
                aspect: wgpu::TextureAspect::All,
            },
            &pixels,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(4 * dim),
                rows_per_image: Some(dim),
            },
            wgpu::Extent3d {
                width: dim,
                height: dim,
                depth_or_array_layers: 1,
            },
        );
    }
    tex.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_struct_sizes_match_wgsl_layout() {
        assert_eq!(std::mem::size_of::<BvhNode>(), 32);
        assert_eq!(std::mem::size_of::<RtxTri>(), 96);
        assert_eq!(std::mem::size_of::<RtxUniforms>(), 432);
    }

    #[test]
    fn rtx_capability_rejects_webgl2_and_small_storage_limits() {
        let gl_limits = wgpu::Limits::downlevel_webgl2_defaults();
        let (ok_gl, reason_gl) = check_rtx_capability(wgpu::Backend::Gl, &gl_limits);
        assert!(!ok_gl);
        assert!(reason_gl.is_some());

        let tiny_limits = wgpu::Limits {
            max_storage_buffer_binding_size: 4 * 1024 * 1024,
            ..wgpu::Limits::default()
        };
        let (ok_tiny, reason_tiny) =
            check_rtx_capability(wgpu::Backend::BrowserWebGpu, &tiny_limits);
        assert!(!ok_tiny);
        assert!(reason_tiny.unwrap().contains("16 MiB"));

        let default_limits = wgpu::Limits::default();
        let (ok_vk, reason_vk) = check_rtx_capability(wgpu::Backend::Vulkan, &default_limits);
        assert!(ok_vk);
        assert!(reason_vk.is_none());
    }

    #[test]
    fn rtx_config_feature_mask_gates_subtoggles_behind_master_switch() {
        let off = RtxConfig::default();
        assert!(!off.is_enabled());
        assert_eq!(off.feature_mask(), 0);

        let shadows_ao = RtxConfig {
            mode: 1,
            shadows: true,
            reflections: false,
            gi: true,
        };
        assert_eq!(shadows_ao.feature_mask(), FEAT_SHADOWS | FEAT_GI);

        let full = RtxConfig {
            mode: 1,
            shadows: true,
            reflections: true,
            gi: true,
        };
        assert_eq!(
            full.feature_mask(),
            FEAT_SHADOWS | FEAT_REFLECTIONS | FEAT_GI
        );

        let mode2 = RtxConfig {
            mode: 2,
            shadows: true,
            reflections: false,
            gi: false,
        };
        assert_eq!(mode2.feature_mask(), FEAT_SHADOWS | FEAT_REFLECTIONS);
    }
}
