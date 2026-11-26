// Clean-room WGSL port of AMD FidelityFX Super Resolution 1.0 — Pass 2: RCAS
// (Robust Contrast-Adaptive Sharpening, MIT algorithm reference).
// 5-tap cross neighborhood sharpening with zero clipping halos and noise dampening.

struct RcasUniforms {
    // x = sharpness_scale = exp2(-clamp(r_fsr_sharpness, 0.0, 2.0))
    // yz = output width, height
    // w = unused
    params: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: RcasUniforms;
@group(0) @binding(1)
var t_input: texture_2d<f32>;

const RCAS_LIMIT: f32 = 0.1875; // 0.25 - 1/16

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vid << 1u) & 2u) * 2.0 - 1.0;
    let y = 1.0 - f32(vid & 2u) * 2.0;
    return vec4<f32>(x, y, 0.0, 1.0);
}

fn load_rgb(coord: vec2<i32>, max_coord: vec2<i32>) -> vec3<f32> {
    let c = clamp(coord, vec2<i32>(0, 0), max_coord);
    return textureLoad(t_input, c, 0).rgb;
}

fn luma_fsr(c: vec3<f32>) -> f32 {
    return 0.5 * c.r + c.g + 0.5 * c.b;
}

@fragment
fn fs_rcas(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dim = vec2<i32>(textureDimensions(t_input));
    let max_coord = max(dim - vec2<i32>(1, 1), vec2<i32>(0, 0));
    let p = vec2<i32>(i32(floor(frag_pos.x)), i32(floor(frag_pos.y)));

    // 5-tap cross neighborhood:
    //      b
    //    d e f
    //      h
    let b = load_rgb(p + vec2<i32>(0, -1), max_coord);
    let d = load_rgb(p + vec2<i32>(-1, 0), max_coord);
    let e = load_rgb(p, max_coord);
    let f = load_rgb(p + vec2<i32>(1, 0), max_coord);
    let h = load_rgb(p + vec2<i32>(0, 1), max_coord);

    let b_l = luma_fsr(b);
    let d_l = luma_fsr(d);
    let e_l = luma_fsr(e);
    let f_l = luma_fsr(f);
    let h_l = luma_fsr(h);

    // Subtle single-pixel noise dampening (keeps high-frequency textures crisp without sparkle).
    let l_max = max(max(b_l, d_l), max(e_l, max(f_l, h_l)));
    let l_min = min(min(b_l, d_l), min(e_l, min(f_l, h_l)));
    var nz = 0.25 * (b_l + d_l + f_l + h_l) - e_l;
    nz = clamp(abs(nz) / max(l_max - l_min, 1e-5), 0.0, 1.0);
    let denoise_scale = 1.0 - 0.35 * nz;

    // Min/max of the 4 cardinal neighbors.
    let mn4 = min(min(b, d), min(f, h));
    let mx4 = max(max(b, d), max(f, h));

    // Solve largest negative sharpening weight `w` that guarantees `[0, 1]` bounds.
    let hit_min = min(mn4, e) / max(4.0 * mx4, vec3<f32>(1e-5));
    let hit_max = (vec3<f32>(1.0) - max(mx4, e)) / min(4.0 * mn4 - vec3<f32>(4.0), vec3<f32>(-1e-5));
    let lobe_rgb = max(-hit_min, hit_max);
    let sharpness = clamp(u.params.x, 0.0, 1.0);
    let lobe = max(-RCAS_LIMIT, min(max(lobe_rgb.r, max(lobe_rgb.g, lobe_rgb.b)), 0.0));
    let w = lobe * sharpness * denoise_scale;

    let rcp_l = 1.0 / (4.0 * w + 1.0);
    let sharpened = (w * (b + d + f + h) + e) * rcp_l;
    return vec4<f32>(clamp(sharpened, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
