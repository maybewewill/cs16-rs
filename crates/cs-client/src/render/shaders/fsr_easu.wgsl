// Clean-room WGSL port of AMD FidelityFX Super Resolution 1.0 — Pass 1: EASU
// (Edge-Adaptive Spatial Upsampling, MIT algorithm reference).
// Reconstructs anti-aliased diagonal edges from a 12-tap neighborhood with
// min/max central-quadrant anti-ringing clamping.

struct EasuUniforms {
    // xy = input (scaled) resolution, zw = output (native) resolution
    in_out_size: vec4<f32>,
    // xy = 1.0 / input resolution, zw = 1.0 / output resolution
    inv_in_out_size: vec4<f32>,
};

@group(0) @binding(0)
var<uniform> u: EasuUniforms;
@group(0) @binding(1)
var t_input: texture_2d<f32>;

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

fn accumulate_dir_len(
    dir: ptr<function, vec2<f32>>,
    len_acc: ptr<function, f32>,
    w: f32,
    l_top: f32,
    l_left: f32,
    l_center: f32,
    l_right: f32,
    l_bottom: f32,
) {
    let dx = l_right - l_left;
    let dc_x = max(abs(l_right - l_center), abs(l_center - l_left));
    var lx = clamp(abs(dx) / max(dc_x, 1e-5), 0.0, 1.0);
    lx = lx * lx;

    let dy = l_bottom - l_top;
    let dc_y = max(abs(l_bottom - l_center), abs(l_center - l_top));
    var ly = clamp(abs(dy) / max(dc_y, 1e-5), 0.0, 1.0);
    ly = ly * ly;

    *dir = *dir + vec2<f32>(dx, dy) * w;
    *len_acc = *len_acc + (lx + ly) * 0.5 * w;
}

fn easu_tap(
    acc_rgb: ptr<function, vec3<f32>>,
    acc_w: ptr<function, f32>,
    off: vec2<f32>,
    dir: vec2<f32>,
    aniso_len: vec2<f32>,
    lob: f32,
    clp: f32,
    tap_rgb: vec3<f32>,
) {
    // Rotate offset into local edge-aligned coordinate frame.
    var v = vec2<f32>(
        off.x * dir.x + off.y * dir.y,
        off.y * dir.x - off.x * dir.y,
    );
    v = v * aniso_len;
    let d2 = min(dot(v, v), clp);

    // Polynomial Lanczos2 approximation with negative lobe `lob`.
    var wb = (2.0 / 5.0) * d2 - 1.0;
    var wa = lob * d2 - 1.0;
    wb = wb * wb;
    wa = wa * wa;
    wb = (25.0 / 16.0) * wb - (25.0 / 16.0 - 1.0);
    let w = wb * wa;

    *acc_rgb = *acc_rgb + tap_rgb * w;
    *acc_w = *acc_w + w;
}

@fragment
fn fs_easu(@builtin(position) frag_pos: vec4<f32>) -> @location(0) vec4<f32> {
    let in_size = u.in_out_size.xy;
    let max_coord = vec2<i32>(i32(max(in_size.x, 1.0)) - 1, i32(max(in_size.y, 1.0)) - 1);

    // Map output pixel center to input texel space.
    let pp = frag_pos.xy * (in_size * u.inv_in_out_size.zw) - vec2<f32>(0.5, 0.5);
    let fp = floor(pp);
    let f = pp - fp;
    let base = vec2<i32>(i32(fp.x), i32(fp.y));

    // 12-tap cross neighborhood around central quad (f, g, j, k):
    //       b   c
    //    e  f   g  h
    //    i  j   k  l
    //       n   o
    let b = load_rgb(base + vec2<i32>(0, -1), max_coord);
    let c = load_rgb(base + vec2<i32>(1, -1), max_coord);
    let e = load_rgb(base + vec2<i32>(-1, 0), max_coord);
    let tf = load_rgb(base + vec2<i32>(0, 0), max_coord);
    let g = load_rgb(base + vec2<i32>(1, 0), max_coord);
    let h = load_rgb(base + vec2<i32>(2, 0), max_coord);
    let i_tap = load_rgb(base + vec2<i32>(-1, 1), max_coord);
    let j = load_rgb(base + vec2<i32>(0, 1), max_coord);
    let k = load_rgb(base + vec2<i32>(1, 1), max_coord);
    let l = load_rgb(base + vec2<i32>(2, 1), max_coord);
    let n = load_rgb(base + vec2<i32>(0, 2), max_coord);
    let o = load_rgb(base + vec2<i32>(1, 2), max_coord);

    let lb = luma_fsr(b);
    let lc = luma_fsr(c);
    let le = luma_fsr(e);
    let lf = luma_fsr(tf);
    let lg = luma_fsr(g);
    let lh = luma_fsr(h);
    let li = luma_fsr(i_tap);
    let lj = luma_fsr(j);
    let lk = luma_fsr(k);
    let ll = luma_fsr(l);
    let ln = luma_fsr(n);
    let lo = luma_fsr(o);

    // Bilinearly combine edge gradient direction & feature length across the 4 central pixels.
    var dir = vec2<f32>(0.0, 0.0);
    var len_acc = 0.0;
    accumulate_dir_len(&dir, &len_acc, (1.0 - f.x) * (1.0 - f.y), lb, le, lf, lg, lj);
    accumulate_dir_len(&dir, &len_acc, f.x * (1.0 - f.y), lc, lf, lg, lh, lk);
    accumulate_dir_len(&dir, &len_acc, (1.0 - f.x) * f.y, lf, li, lj, lk, ln);
    accumulate_dir_len(&dir, &len_acc, f.x * f.y, lg, lj, lk, ll, lo);

    let dir2 = dot(dir, dir);
    let dir_z = dir2 < 1e-6;
    if dir_z {
        dir = vec2<f32>(1.0, 0.0);
    } else {
        dir = dir * inverseSqrt(dir2);
    }

    let len = clamp(len_acc, 0.0, 1.0);
    let len2 = len * len;
    let stretch = (dir.x * dir.x + dir.y * dir.y) / max(max(abs(dir.x), abs(dir.y)), 1e-5);
    let aniso_len = vec2<f32>(
        1.0 + (stretch - 1.0) * len2,
        1.0 - 0.5 * len2,
    );
    let lob = 0.5 + ((0.25 - 0.04) - 0.5) * len;
    let clp = 1.0 / max(lob, 0.05);

    // Evaluate 12-tap anisotropic Lanczos2 filter.
    var acc_rgb = vec3<f32>(0.0, 0.0, 0.0);
    var acc_w = 0.0;
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(0.0, -1.0) - f, dir, aniso_len, lob, clp, b);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(1.0, -1.0) - f, dir, aniso_len, lob, clp, c);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(-1.0, 0.0) - f, dir, aniso_len, lob, clp, e);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(0.0, 0.0) - f, dir, aniso_len, lob, clp, tf);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(1.0, 0.0) - f, dir, aniso_len, lob, clp, g);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(2.0, 0.0) - f, dir, aniso_len, lob, clp, h);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(-1.0, 1.0) - f, dir, aniso_len, lob, clp, i_tap);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(0.0, 1.0) - f, dir, aniso_len, lob, clp, j);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(1.0, 1.0) - f, dir, aniso_len, lob, clp, k);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(2.0, 1.0) - f, dir, aniso_len, lob, clp, l);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(0.0, 2.0) - f, dir, aniso_len, lob, clp, n);
    easu_tap(&acc_rgb, &acc_w, vec2<f32>(1.0, 2.0) - f, dir, aniso_len, lob, clp, o);

    // Anti-ringing clamp against the 4 central bilinear taps.
    let min4 = min(min(tf, g), min(j, k));
    let max4 = max(max(tf, g), max(j, k));
    let rgb = clamp(acc_rgb / max(acc_w, 1e-5), min4, max4);
    return vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}
