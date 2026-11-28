// Real-time GPU BVH Ray-Tracing & Edge-Stopping À-Trous Denoiser (`r_rtx 1/2`).
// Pure WGSL compatible with Vulkan, DX12, Metal, and WebGPU storage buffers.
//
// Pass 1 (`fs_rtx_trace`): Reconstructs world surface from depth + BVH primary lookup, traces
//   - Soft-penumbra sun & dynamic point-light shadow rays (`r_rtx_shadows`)
//   - R_TURBSIN wave-perturbed water & glossy tile/metal reflections (`r_rtx_reflections`)
//   - Short-range 1-bounce cosine hemisphere GI & contact AO (`r_rtx_gi`)
// Pass 2 (`fs_rtx_atrous`): Step-1 depth- & material-stopping 3x3 à-trous bilateral filter.
// Pass 3 (`fs_rtx_composite`): Step-2 depth- & material-stopping 3x3 à-trous filter + composite
//   with crisp original scene color (keeping skybox untouched & viewmodel/HUD separate).

const RTX_MAT_WATER: u32 = 1u;
const RTX_MAT_GLOSSY: u32 = 2u;
const RTX_MAT_ALPHATEST: u32 = 4u;
const RTX_MAT_NO_LIGHTMAP: u32 = 8u;
const RTX_MAT_EMISSIVE: u32 = 16u;

const FEAT_SHADOWS: u32 = 1u;
const FEAT_REFLECTIONS: u32 = 2u;
const FEAT_GI: u32 = 4u;

const Z_NEAR: f32 = 4.0;
// The far plane comes from `u.depth_range.y` (`movevars.zmax`).

// GoldSrc / Xash3D FWGS `TURBSCALE` and 256-entry `r_turbsin` for animated water ripples.
const TURBSCALE: f32 = 40.74366543;
const R_TURBSIN: array<f32, 256> = array<f32, 256>(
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
    -0.780360, -0.683850, -0.586920, -0.489643, -0.392069, -0.294259, -0.196270, -0.098165
);

struct BvhNode {
    aabb_min: vec3<f32>,
    left_or_first: u32,
    aabb_max: vec3<f32>,
    tri_count: u32,
};

struct RtxTri {
    v0: vec3<f32>,
    flags: u32,
    e1: vec3<f32>,
    albedo_packed: u32,
    e2: vec3<f32>,
    gloss: f32,
    normal: vec3<f32>,
    model_id: u32,
    lm0: vec2<f32>,
    lm_e1: vec2<f32>,
    lm_e2: vec2<f32>,
    extra: vec2<f32>,
};

struct RtxUniforms {
    inv_view_proj: mat4x4<f32>,
    camera_pos_time: vec4<f32>,
    sun_dir_intensity: vec4<f32>,
    sun_color_overbright: vec4<f32>,
    viewport: vec4<f32>,
    screen_frame: vec4<f32>,
    flags_counts: vec4<u32>,
    hidden_models: vec4<u32>,
    depth_range: vec4<f32>,
    point_pos_rad: array<vec4<f32>, 8>,
    point_col_str: array<vec4<f32>, 8>,
};

// Group 0: common to trace, à-trous, and composite passes
@group(0) @binding(0)
var<uniform> u: RtxUniforms;
@group(0) @binding(1)
var t_depth: texture_depth_2d;
@group(0) @binding(2)
var t_scene_color: texture_2d<f32>;

// Group 1: BVH acceleration structure & map shading resources (trace pass)
@group(1) @binding(0)
var<storage, read> bvh_nodes: array<BvhNode>;
@group(1) @binding(1)
var<storage, read> rtx_tris: array<RtxTri>;
@group(1) @binding(2)
var t_lightmap: texture_2d<f32>;
@group(1) @binding(3)
var t_sky: texture_2d_array<f32>;
@group(1) @binding(4)
var s_linear: sampler;

// Group 2: ping-pong raw/filtered RTX buffers (à-trous & composite passes)
@group(2) @binding(0)
var t_rt_shadow_gi: texture_2d<f32>;
@group(2) @binding(1)
var t_rt_refl: texture_2d<f32>;

struct TraceOut {
    @location(0) shadow_gi: vec4<f32>,
    @location(1) refl: vec4<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn r_turbsin_at(v: f32) -> f32 {
    let idx = u32(i32(v) & 255);
    return R_TURBSIN[idx];
}

// Interleaved Gradient Noise (spatial blue-noise-like pattern with zero temporal jitter on static frames).
fn ign(p: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2<f32>(0.06711056, 0.00583715))));
}

fn hash21(p: vec2<f32>) -> vec2<f32> {
    let h1 = ign(p);
    let h2 = ign(p + vec2<f32>(17.3, 31.7));
    return vec2<f32>(h1, h2);
}

fn linearize_depth(d: f32) -> f32 {
    return (Z_NEAR * u.depth_range.y) / max(u.depth_range.y - d * (u.depth_range.y - Z_NEAR), 1e-4);
}

fn unproject_world(pixel_center: vec2<f32>, depth: f32) -> vec3<f32> {
    let uv = (pixel_center - u.viewport.xy) / max(u.viewport.zw, vec2<f32>(1.0));
    let ndc = vec4<f32>(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, depth, 1.0);
    let h = u.inv_view_proj * ndc;
    return h.xyz / select(h.w, 1e-6, abs(h.w) < 1e-6);
}

fn safe_inv_dir(d: vec3<f32>) -> vec3<f32> {
    let sx = select(d.x, select(-1e-6, 1e-6, d.x >= 0.0), abs(d.x) < 1e-6);
    let sy = select(d.y, select(-1e-6, 1e-6, d.y >= 0.0), abs(d.y) < 1e-6);
    let sz = select(d.z, select(-1e-6, 1e-6, d.z >= 0.0), abs(d.z) < 1e-6);
    return vec3<f32>(1.0 / sx, 1.0 / sy, 1.0 / sz);
}

fn is_model_hidden(model_id: u32) -> bool {
    if model_id == 0u || model_id >= 128u {
        return false;
    }
    let word = model_id >> 5u;
    let bit = 1u << (model_id & 31u);
    if word == 0u {
        return (u.hidden_models.x & bit) != 0u;
    } else if word == 1u {
        return (u.hidden_models.y & bit) != 0u;
    } else if word == 2u {
        return (u.hidden_models.z & bit) != 0u;
    }
    return (u.hidden_models.w & bit) != 0u;
}

fn hit_aabb(
    ro: vec3<f32>,
    inv_d: vec3<f32>,
    bmin: vec3<f32>,
    bmax: vec3<f32>,
    t_min: f32,
    t_max: f32,
) -> f32 {
    let t0 = (bmin - ro) * inv_d;
    let t1 = (bmax - ro) * inv_d;
    let ts = min(t0, t1);
    let tb = max(t0, t1);
    let t_enter = max(max(ts.x, ts.y), max(ts.z, t_min));
    let t_exit = min(min(tb.x, tb.y), min(tb.z, t_max));
    return select(1e30, t_enter, t_exit >= t_enter);
}

struct RayHit {
    hit: bool,
    t: f32,
    u: f32,
    v: f32,
    tri_idx: u32,
};

fn intersect_tri(ro: vec3<f32>, rd: vec3<f32>, tri: RtxTri, t_min: f32, t_max: f32) -> vec3<f32> {
    let pvec = cross(rd, tri.e2);
    let det = dot(tri.e1, pvec);
    if abs(det) < 1e-7 {
        return vec3<f32>(-1.0, 0.0, 0.0);
    }
    let inv_det = 1.0 / det;
    let tvec = ro - tri.v0;
    let bu = dot(tvec, pvec) * inv_det;
    if bu < -1e-4 || bu > 1.0001 {
        return vec3<f32>(-1.0, 0.0, 0.0);
    }
    let qvec = cross(tvec, tri.e1);
    let bv = dot(rd, qvec) * inv_det;
    if bv < -1e-4 || bu + bv > 1.0001 {
        return vec3<f32>(-1.0, 0.0, 0.0);
    }
    let t = dot(tri.e2, qvec) * inv_det;
    if t < t_min || t > t_max {
        return vec3<f32>(-1.0, 0.0, 0.0);
    }
    return vec3<f32>(t, clamp(bu, 0.0, 1.0), clamp(bv, 0.0, 1.0));
}

// Closest-hit BVH traversal.
// `skip_mask`: any triangle with `(tri.flags & skip_mask) != 0u` is ignored.
fn trace_closest(ro: vec3<f32>, rd: vec3<f32>, t_min: f32, t_max_init: f32, skip_mask: u32) -> RayHit {
    var best = RayHit(false, t_max_init, 0.0, 0.0, 0u);
    let num_nodes = u.flags_counts.z;
    if num_nodes == 0u {
        return best;
    }
    let inv_d = safe_inv_dir(rd);
    if hit_aabb(ro, inv_d, bvh_nodes[0].aabb_min, bvh_nodes[0].aabb_max, t_min, best.t) >= 1e29 {
        return best;
    }

    var stack: array<u32, 32>;
    var sp: u32 = 1u;
    stack[0] = 0u;

    while sp > 0u {
        sp = sp - 1u;
        let node = bvh_nodes[stack[sp]];
        if node.tri_count > 0u {
            let first = node.left_or_first;
            let end_i = first + node.tri_count;
            for (var i = first; i < end_i; i = i + 1u) {
                let tri = rtx_tris[i];
                if (tri.flags & skip_mask) != 0u || is_model_hidden(tri.model_id) {
                    continue;
                }
                let res = intersect_tri(ro, rd, tri, t_min, best.t);
                if res.x > 0.0 {
                    best.hit = true;
                    best.t = res.x;
                    best.u = res.y;
                    best.v = res.z;
                    best.tri_idx = i;
                }
            }
        } else {
            let l_idx = node.left_or_first;
            let r_idx = l_idx + 1u;
            let dl = hit_aabb(ro, inv_d, bvh_nodes[l_idx].aabb_min, bvh_nodes[l_idx].aabb_max, t_min, best.t);
            let dr = hit_aabb(ro, inv_d, bvh_nodes[r_idx].aabb_min, bvh_nodes[r_idx].aabb_max, t_min, best.t);
            if dl < dr {
                if dr < 1e29 && sp < 32u {
                    stack[sp] = r_idx;
                    sp = sp + 1u;
                }
                if dl < 1e29 && sp < 32u {
                    stack[sp] = l_idx;
                    sp = sp + 1u;
                }
            } else {
                if dl < 1e29 && sp < 32u {
                    stack[sp] = l_idx;
                    sp = sp + 1u;
                }
                if dr < 1e29 && sp < 32u {
                    stack[sp] = r_idx;
                    sp = sp + 1u;
                }
            }
        }
    }
    return best;
}

// Shadow transmittance traversal (`1.0` = fully lit, `0.0` = occluded, partial for `{` fences/grates).
fn trace_shadow_vis(ro: vec3<f32>, rd: vec3<f32>, t_min: f32, t_max: f32) -> f32 {
    let num_nodes = u.flags_counts.z;
    if num_nodes == 0u {
        return 1.0;
    }
    let inv_d = safe_inv_dir(rd);
    if hit_aabb(ro, inv_d, bvh_nodes[0].aabb_min, bvh_nodes[0].aabb_max, t_min, t_max) >= 1e29 {
        return 1.0;
    }

    var vis = 1.0;
    var stack: array<u32, 32>;
    var sp: u32 = 1u;
    stack[0] = 0u;

    while sp > 0u {
        sp = sp - 1u;
        let node = bvh_nodes[stack[sp]];
        if node.tri_count > 0u {
            let first = node.left_or_first;
            let end_i = first + node.tri_count;
            for (var i = first; i < end_i; i = i + 1u) {
                let tri = rtx_tris[i];
                // Sunlight and dynamic light pass through water surfaces to illuminate canal beds.
                if (tri.flags & RTX_MAT_WATER) != 0u || is_model_hidden(tri.model_id) {
                    continue;
                }
                let res = intersect_tri(ro, rd, tri, t_min, t_max);
                if res.x > 0.0 {
                    if (tri.flags & RTX_MAT_ALPHATEST) != 0u {
                        vis = vis * (1.0 - clamp(tri.extra.x, 0.25, 0.75));
                        if vis < 0.05 {
                            return 0.0;
                        }
                    } else {
                        return 0.0;
                    }
                }
            }
        } else {
            let l_idx = node.left_or_first;
            let r_idx = l_idx + 1u;
            let dl = hit_aabb(ro, inv_d, bvh_nodes[l_idx].aabb_min, bvh_nodes[l_idx].aabb_max, t_min, t_max);
            let dr = hit_aabb(ro, inv_d, bvh_nodes[r_idx].aabb_min, bvh_nodes[r_idx].aabb_max, t_min, t_max);
            if dr < 1e29 && sp < 32u {
                stack[sp] = r_idx;
                sp = sp + 1u;
            }
            if dl < 1e29 && sp < 32u {
                stack[sp] = l_idx;
                sp = sp + 1u;
            }
        }
    }
    return vis;
}

// Sample the GoldSrc 6-face skybox (`[rt, bk, lf, ft, up, dn]`) matching `build_goldsrc_sky_cube`.
fn sample_skybox(dir_in: vec3<f32>) -> vec3<f32> {
    let d = normalize(dir_in);
    let ad = abs(d);
    var layer: i32 = 4;
    var uv = vec2<f32>(0.5, 0.5);
    if ad.x >= ad.y && ad.x >= ad.z {
        if d.x >= 0.0 {
            // 0: rt (+X)
            layer = 0;
            uv = vec2<f32>(0.5 * (1.0 - d.y / d.x), 0.5 * (1.0 - d.z / d.x));
        } else {
            // 2: lf (-X)
            layer = 2;
            uv = vec2<f32>(0.5 * (1.0 + d.y / (-d.x)), 0.5 * (1.0 - d.z / (-d.x)));
        }
    } else if ad.y >= ad.x && ad.y >= ad.z {
        if d.y >= 0.0 {
            // 1: bk (+Y)
            layer = 1;
            uv = vec2<f32>(0.5 * (1.0 + d.x / d.y), 0.5 * (1.0 - d.z / d.y));
        } else {
            // 3: ft (-Y)
            layer = 3;
            uv = vec2<f32>(0.5 * (1.0 - d.x / (-d.y)), 0.5 * (1.0 - d.z / (-d.y)));
        }
    } else {
        if d.z >= 0.0 {
            // 4: up (+Z)
            layer = 4;
            uv = vec2<f32>(0.5 * (1.0 - d.y / d.z), 0.5 * (1.0 + d.x / d.z));
        } else {
            // 5: dn (-Z)
            layer = 5;
            uv = vec2<f32>(0.5 * (1.0 - d.y / (-d.z)), 0.5 * (1.0 - d.x / (-d.z)));
        }
    }
    return textureSampleLevel(t_sky, s_linear, clamp(uv, vec2<f32>(0.002), vec2<f32>(0.998)), layer, 0.0).rgb;
}

fn shade_bvh_hit(hit: RayHit) -> vec3<f32> {
    let tri = rtx_tris[hit.tri_idx];
    let rgba = unpack4x8unorm(tri.albedo_packed);
    let albedo = rgba.rgb;
    let emissive = rgba.a;
    var lm = vec3<f32>(1.0);
    if (tri.flags & RTX_MAT_NO_LIGHTMAP) == 0u {
        let lm_uv = tri.lm0 + hit.u * tri.lm_e1 + hit.v * tri.lm_e2;
        lm = textureSampleLevel(t_lightmap, s_linear, lm_uv, 0.0).rgb * u.sun_color_overbright.w;
    }
    return clamp(albedo * lm + albedo * emissive * 1.15, vec3<f32>(0.0), vec3<f32>(1.5));
}

fn make_basis(n: vec3<f32>) -> mat3x3<f32> {
    let up = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(1.0, 0.0, 0.0), abs(n.z) > 0.92);
    let t = normalize(cross(up, n));
    let b = cross(n, t);
    return mat3x3<f32>(t, b, n);
}

fn reconstruct_depth_normal(pix: vec2<i32>, max_pix: vec2<i32>, p_center: vec3<f32>, view_dir: vec3<f32>) -> vec3<f32> {
    let pl_c = clamp(pix + vec2<i32>(-1, 0), vec2<i32>(0), max_pix);
    let pr_c = clamp(pix + vec2<i32>(1, 0), vec2<i32>(0), max_pix);
    let pu_c = clamp(pix + vec2<i32>(0, -1), vec2<i32>(0), max_pix);
    let pd_c = clamp(pix + vec2<i32>(0, 1), vec2<i32>(0), max_pix);

    let dl = textureLoad(t_depth, pl_c, 0);
    let dr = textureLoad(t_depth, pr_c, 0);
    let du = textureLoad(t_depth, pu_c, 0);
    let dd = textureLoad(t_depth, pd_c, 0);

    let pl = unproject_world(vec2<f32>(pl_c) + vec2<f32>(0.5), dl);
    let pr = unproject_world(vec2<f32>(pr_c) + vec2<f32>(0.5), dr);
    let pu = unproject_world(vec2<f32>(pu_c) + vec2<f32>(0.5), du);
    let pd = unproject_world(vec2<f32>(pd_c) + vec2<f32>(0.5), dd);

    let dx_l = p_center - pl;
    let dx_r = pr - p_center;
    let dx = select(dx_r, dx_l, dot(dx_l, dx_l) < dot(dx_r, dx_r));

    let dy_u = p_center - pu;
    let dy_d = pd - p_center;
    let dy = select(dy_d, dy_u, dot(dy_u, dy_u) < dot(dy_d, dy_d));

    let raw = cross(dy, dx);
    let len2 = dot(raw, raw);
    if len2 < 1e-8 {
        return -view_dir;
    }
    var n = raw * inverseSqrt(len2);
    if dot(n, view_dir) > 0.0 {
        n = -n;
    }
    return n;
}

@fragment
fn fs_rtx_trace(@builtin(position) frag_pos: vec4<f32>) -> TraceOut {
    let dim = vec2<i32>(textureDimensions(t_depth));
    let max_pix = max(dim - vec2<i32>(1, 1), vec2<i32>(0, 0));
    let pix = clamp(vec2<i32>(i32(floor(frag_pos.x)), i32(floor(frag_pos.y))), vec2<i32>(0), max_pix);

    // Outside active viewport (e.g. 4:3 pillarboxes) -> neutral passthrough.
    let vp_uv = (frag_pos.xy - u.viewport.xy) / max(u.viewport.zw, vec2<f32>(1.0));
    if vp_uv.x < 0.0 || vp_uv.x > 1.0 || vp_uv.y < 0.0 || vp_uv.y > 1.0 {
        return TraceOut(vec4<f32>(1.0, 1.0, 1.0, 0.0), vec4<f32>(0.0, 0.0, 0.0, 0.0));
    }

    let depth = textureLoad(t_depth, pix, 0);
    if depth >= 0.9998 {
        // Skybox pixel: pass through unchanged without denoiser bleed.
        return TraceOut(vec4<f32>(1.0, 1.0, 1.0, 0.0), vec4<f32>(0.0, 0.0, 0.0, 0.0));
    }

    let cam_pos = u.camera_pos_time.xyz;
    let time_sec = u.camera_pos_time.w;
    let world_from_depth = unproject_world(frag_pos.xy, depth);
    let to_surf = world_from_depth - cam_pos;
    let t_depth = length(to_surf);
    if t_depth < 0.5 || t_depth > u.depth_range.y {
        return TraceOut(vec4<f32>(1.0, 1.0, 1.0, 0.0), vec4<f32>(0.0, 0.0, 0.0, 0.0));
    }
    let view_dir = to_surf / t_depth;

    // 1. Primary BVH lookup:
    //    - Catches translucent `!water*` / `func_water` surfaces even though BSP transparent pass
    //      does not write depth (`t_water <= t_depth + 4.0`).
    //    - Recovers analytical BSP face normal & material flags (glossy tile/metal, emissive).
    //    - Falls back cleanly to depth-reconstructed position & normal for StudioModels/props.
    let feat = u.flags_counts.x;
    let primary_all = trace_closest(cam_pos, view_dir, 0.5, t_depth + 10.0, 0u);

    var pos = world_from_depth;
    var normal = vec3<f32>(0.0, 0.0, 1.0);
    var is_water = false;
    var is_glossy = false;
    var gloss = 0.0;
    var is_emissive = false;
    var surface_tag = 1.0;

    if primary_all.hit {
        let hit_tri = rtx_tris[primary_all.tri_idx];
        let hit_is_water = (hit_tri.flags & RTX_MAT_WATER) != 0u;
        if hit_is_water && primary_all.t <= t_depth + 6.0 {
            // Water surface sits in front of the rasterized canal bed depth!
            is_water = true;
            surface_tag = 2.0;
            pos = cam_pos + view_dir * primary_all.t;
            normal = hit_tri.normal;
            if dot(normal, view_dir) > 0.0 {
                normal = -normal;
            }
            gloss = hit_tri.gloss;
        } else if abs(primary_all.t - t_depth) <= 10.0 {
            pos = cam_pos + view_dir * primary_all.t;
            normal = hit_tri.normal;
            if dot(normal, view_dir) > 0.0 {
                normal = -normal;
            }
            is_glossy = (hit_tri.flags & RTX_MAT_GLOSSY) != 0u;
            is_emissive = (hit_tri.flags & RTX_MAT_EMISSIVE) != 0u;
            gloss = hit_tri.gloss;
        } else {
            // Dynamic StudioModel / entity closer than BSP wall -> use depth surface & normal.
            normal = reconstruct_depth_normal(pix, max_pix, world_from_depth, view_dir);
        }
    } else {
        normal = reconstruct_depth_normal(pix, max_pix, world_from_depth, view_dir);
    }

    let rng = hash21(frag_pos.xy + vec2<f32>(u.screen_frame.z * 5.17, u.screen_frame.z * 3.13));
    let bias_origin = pos + normal * 0.75;

    var light_mod = vec3<f32>(1.0);
    var refl_rgb = vec3<f32>(0.0);
    var refl_blend = 0.0;

    // 2. Ray-Traced Sun & Dynamic Point-Light Shadows (`r_rtx_shadows`)
    if (feat & FEAT_SHADOWS) != 0u && !is_emissive {
        let sun_dir = normalize(u.sun_dir_intensity.xyz);
        let sun_strength = u.sun_dir_intensity.w;
        let sun_tint = u.sun_color_overbright.rgb;
        let ndotl = max(dot(normal, sun_dir), 0.0);

        if ndotl > 0.03 && sun_strength > 0.01 {
            let sun_basis = make_basis(sun_dir);
            var sun_vis = 0.0;
            // 2 Golden-ratio rotated soft-penumbra shadow samples (~2.2 deg solar cone).
            for (var s = 0u; s < 2u; s = s + 1u) {
                let ang = 6.2831853 * fract(rng.x + f32(s) * 0.5 + 0.6180339 * rng.y);
                let rad = 0.038 * sqrt(fract(rng.y + f32(s) * 0.5));
                let jitter_dir = normalize(
                    sun_dir + (sun_basis[0] * cos(ang) + sun_basis[1] * sin(ang)) * rad
                );
                sun_vis = sun_vis + trace_shadow_vis(bias_origin, jitter_dir, 1.0, 12000.0);
            }
            sun_vis = sun_vis * 0.5;

            let facing = smoothstep(0.03, 0.35, ndotl);
            // Crisp real-time shadows on occluded outdoor surfaces + warm sunlight lift on lit surfaces.
            let shadow_factor = mix(0.62, 1.0, sun_vis);
            let direct_lift = sun_tint * (0.24 * ndotl * sun_vis * sun_strength);
            light_mod = light_mod * mix(vec3<f32>(1.0), vec3<f32>(shadow_factor) + direct_lift, facing);
        }

        // Ray-traced shadows for top active dynamic point lights (muzzleflashes, flashlight, lamps).
        let num_lights = min(u.flags_counts.y, 8u);
        for (var li = 0u; li < num_lights; li = li + 1u) {
            let l_pos = u.point_pos_rad[li].xyz;
            let l_rad = u.point_pos_rad[li].w;
            let to_l = l_pos - pos;
            let dist2 = dot(to_l, to_l);
            if dist2 < 4.0 || dist2 >= l_rad * l_rad {
                continue;
            }
            let dist = sqrt(dist2);
            let l_dir = to_l / dist;
            let l_ndotl = max(dot(normal, l_dir), 0.0);
            if l_ndotl <= 0.02 {
                continue;
            }
            let atten = clamp(1.0 - dist / max(l_rad, 1.0), 0.0, 1.0);
            let falloff = atten * atten * l_ndotl * u.point_col_str[li].w;
            if falloff < 0.015 {
                continue;
            }
            let l_vis = trace_shadow_vis(bias_origin, l_dir, 1.0, max(dist - 3.0, 1.0));
            light_mod = light_mod + u.point_col_str[li].rgb * (falloff * (l_vis * 0.45 - 0.08 * (1.0 - l_vis)));
        }
    }

    // 3. 1-Bounce Indirect Radiosity & Contact AO (`r_rtx_gi`)
    if (feat & FEAT_GI) != 0u && !is_water && !is_emissive {
        let n_basis = make_basis(normal);
        var ao_acc = 0.0;
        var bounce_acc = vec3<f32>(0.0);
        let gi_radius = 96.0;

        for (var gi_i = 0u; gi_i < 2u; gi_i = gi_i + 1u) {
            let u1 = fract(rng.x + f32(gi_i) * 0.5);
            let u2 = fract(rng.y + f32(gi_i) * 0.6180339);
            let phi = 6.2831853 * u1;
            let cos_t = sqrt(1.0 - u2);
            let sin_t = sqrt(u2);
            let local_dir = vec3<f32>(cos(phi) * sin_t, sin(phi) * sin_t, cos_t);
            let gi_dir = normalize(
                n_basis[0] * local_dir.x + n_basis[1] * local_dir.y + n_basis[2] * local_dir.z
            );
            let gi_hit = trace_closest(bias_origin, gi_dir, 1.0, gi_radius, RTX_MAT_WATER);
            if gi_hit.hit {
                let d_norm = clamp(gi_hit.t / gi_radius, 0.0, 1.0);
                ao_acc = ao_acc + smoothstep(0.04, 0.92, d_norm);
                let hit_rad = shade_bvh_hit(gi_hit);
                bounce_acc = bounce_acc + hit_rad * (1.0 - d_norm * 0.7);
            } else {
                ao_acc = ao_acc + 1.0;
                bounce_acc = bounce_acc + sample_skybox(gi_dir) * 0.22;
            }
        }
        let ao = mix(0.64, 1.0, ao_acc * 0.5);
        let bounce = bounce_acc * 0.5;
        light_mod = light_mod * ao + bounce * 0.20;
    }

    // 4. Ray-Traced Water & Glossy Reflections (`r_rtx_reflections`)
    if (feat & FEAT_REFLECTIONS) != 0u {
        if is_water {
            // Perturb water normal with animated GoldSrc `R_TURBSIN` wave ripples!
            let wp = pos.xy * 0.045;
            let rx = r_turbsin_at((wp.x * 32.0 + time_sec * 1.4) * TURBSCALE) * 0.020
                   + r_turbsin_at((wp.y * 48.0 - time_sec * 1.9) * TURBSCALE) * 0.014;
            let ry = r_turbsin_at((wp.y * 32.0 + time_sec * 1.6) * TURBSCALE) * 0.020
                   - r_turbsin_at((wp.x * 48.0 + time_sec * 1.2) * TURBSCALE) * 0.014;
            let n_rip = normalize(normal + vec3<f32>(rx, ry, 0.0));
            var r_dir = reflect(view_dir, n_rip);
            if dot(r_dir, normal) < 0.02 {
                r_dir = normalize(r_dir - normal * (dot(r_dir, normal) - 0.05));
            }
            let refl_hit = trace_closest(pos + normal * 1.25, r_dir, 1.0, 8192.0, RTX_MAT_WATER);
            if refl_hit.hit {
                refl_rgb = shade_bvh_hit(refl_hit);
            } else {
                refl_rgb = sample_skybox(r_dir);
            }
            // Water tint & physically grounded Schlick Fresnel (strong reflection at grazing angles).
            let cos_theta = clamp(dot(n_rip, -view_dir), 0.0, 1.0);
            refl_blend = clamp(0.24 + 0.64 * pow(1.0 - cos_theta, 3.5), 0.24, 0.86);
        } else if is_glossy && gloss > 0.05 {
            let n_basis = make_basis(normal);
            let rough = clamp(1.0 - gloss, 0.08, 0.75) * 0.14;
            let ang = 6.2831853 * rng.x;
            let rad = rough * sqrt(rng.y);
            let n_gloss = normalize(
                normal + (n_basis[0] * cos(ang) + n_basis[1] * sin(ang)) * rad
            );
            var r_dir = reflect(view_dir, n_gloss);
            if dot(r_dir, normal) > 0.02 {
                let refl_hit = trace_closest(bias_origin, r_dir, 1.0, 4096.0, RTX_MAT_WATER);
                if refl_hit.hit {
                    refl_rgb = shade_bvh_hit(refl_hit);
                } else {
                    refl_rgb = sample_skybox(r_dir);
                }
                let cos_theta = clamp(dot(normal, -view_dir), 0.0, 1.0);
                refl_blend = clamp(gloss * (0.14 + 0.34 * pow(1.0 - cos_theta, 4.0)), 0.0, 0.34);
            }
        }
    }

    light_mod = clamp(light_mod, vec3<f32>(0.25), vec3<f32>(2.0));
    refl_rgb = clamp(refl_rgb, vec3<f32>(0.0), vec3<f32>(2.0));
    return TraceOut(vec4<f32>(light_mod, surface_tag), vec4<f32>(refl_rgb, refl_blend));
}

fn atrous_filter_3x3(pix: vec2<i32>, max_pix: vec2<i32>, step_i: i32) -> TraceOut {
    let center_sg = textureLoad(t_rt_shadow_gi, pix, 0);
    let center_rf = textureLoad(t_rt_refl, pix, 0);
    if center_sg.a < 0.5 {
        return TraceOut(center_sg, center_rf);
    }

    let z_center = linearize_depth(textureLoad(t_depth, pix, 0));
    let z_sigma = max(z_center * 0.04, 3.0);

    // 3x3 binomial weights `[1/4, 1/2, 1/4]` outer product.
    let kw = array<f32, 3>(0.25, 0.5, 0.25);

    var acc_sg = vec3<f32>(0.0);
    var acc_rf = vec4<f32>(0.0);
    var acc_w = 0.0;

    for (var dy: i32 = -1; dy <= 1; dy = dy + 1) {
        for (var dx: i32 = -1; dx <= 1; dx = dx + 1) {
            let sc = clamp(pix + vec2<i32>(dx * step_i, dy * step_i), vec2<i32>(0), max_pix);
            let sg = textureLoad(t_rt_shadow_gi, sc, 0);
            if abs(sg.a - center_sg.a) > 0.25 {
                continue;
            }
            let z_s = linearize_depth(textureLoad(t_depth, sc, 0));
            let dz = abs(z_s - z_center) / z_sigma;
            let w = kw[dx + 1] * kw[dy + 1] * exp(-dz * dz * 1.5);
            let rf = textureLoad(t_rt_refl, sc, 0);
            acc_sg = acc_sg + sg.rgb * w;
            acc_rf = acc_rf + rf * w;
            acc_w = acc_w + w;
        }
    }

    let inv_w = 1.0 / max(acc_w, 1e-5);
    return TraceOut(
        vec4<f32>(acc_sg * inv_w, center_sg.a),
        acc_rf * inv_w,
    );
}

@fragment
fn fs_rtx_atrous(@builtin(position) frag_pos: vec4<f32>) -> TraceOut {
    let dim = vec2<i32>(textureDimensions(t_depth));
    let max_pix = max(dim - vec2<i32>(1, 1), vec2<i32>(0, 0));
    let pix = clamp(vec2<i32>(i32(floor(frag_pos.x)), i32(floor(frag_pos.y))), vec2<i32>(0), max_pix);
    return atrous_filter_3x3(pix, max_pix, 1);
}

@fragment
fn fs_rtx_composite(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dim = vec2<i32>(textureDimensions(t_depth));
    let max_pix = max(dim - vec2<i32>(1, 1), vec2<i32>(0, 0));
    let pix = clamp(vec2<i32>(i32(floor(frag_pos.x)), i32(floor(frag_pos.y))), vec2<i32>(0), max_pix);

    let base = textureLoad(t_scene_color, pix, 0);
    let filtered = atrous_filter_3x3(pix, max_pix, 2);
    if filtered.shadow_gi.a < 0.5 {
        return base;
    }

    let lit = base.rgb * filtered.shadow_gi.rgb;
    let refl_a = clamp(filtered.refl.a, 0.0, 0.86);
    var combined = mix(lit, filtered.refl.rgb, refl_a);
    // Soft highlight rolloff prevents harsh clipping when bright sun/muzzleflash meets reflection.
    let peak = max(combined.r, max(combined.g, combined.b));
    if peak > 1.0 {
        combined = combined * (1.0 / (1.0 + (peak - 1.0) * 0.55));
    }
    return vec4<f32>(clamp(combined, vec3<f32>(0.0), vec3<f32>(1.0)), base.a);
}
