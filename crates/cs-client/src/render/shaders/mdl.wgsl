struct MdlUniforms {
    view_proj: mat4x4<f32>,
    camera_pos: vec4<f32>,          // xyz = world camera position
    cam_right: vec4<f32>,           // xyz = camera right basis (for chrome)
    cam_up: vec4<f32>,              // xyz = camera up basis (for chrome)
    fog_color_density: vec4<f32>,   // rgb = fog color, w = fog density
    gamma_params: vec4<f32>,        // x = gamma, y = texgamma, z = brightness, w = software_mode
    light_color: vec4<f32>,         // rgb = normalized entity lightcolor, a = alpha_test_flag
    render_color: vec4<f32>,        // rgb = entity rendercolor, a = entity blend/alpha
    flags_params: vec4<f32>,        // x = ent_mode (0=Normal,1=TransColor,2=TransAdd,3=TransAlpha,4=Blend,5=GlowShell,6=XRay), y = tex_flags, z = shell_offset, w = light_mul
    studio_light_vec: vec4<f32>,    // xyz = plightvec (normalized), w = ambientlight
    studio_light_params: vec4<f32>, // x = shadelight, yzw = glow-shell chrome origin (world)
    elight_pos: array<vec4<f32>, 3>, // xyz = entity light origin (world), w = radius^2
    elight_col: array<vec4<f32>, 3>, // xyz = linear colour 0..1023, w = slot used
};

// Packed GoldSrc gamma tables, 1024 entries each (2 x u16 per u32 -> 128 vec4<u32> = 2,048 bytes):
// rows 0..128 lightgammatable, 128..256 lineargammatable, 256..384 screengammatable.
struct LightGammaUniform {
    entries: array<vec4<u32>, 384>,
};

// Up to 128 posed 3x4 affine bone matrices (row-major: 3 vec4<f32> per bone = 384 vec4<f32> = 6,144 bytes).
// Strictly <= 16,384 bytes WebGL2 downlevel uniform buffer limit.
struct MdlBonesUniform {
    rows: array<vec4<f32>, 384>,
};

@group(0) @binding(0)
var<uniform> u: MdlUniforms;
@group(0) @binding(1)
var<uniform> light_gamma: LightGammaUniform;

@group(1) @binding(0)
var t_diffuse: texture_2d<f32>;
@group(1) @binding(1)
var s_diffuse: sampler;

@group(2) @binding(0)
var<uniform> bones: MdlBonesUniform;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) pos_bone: u32,
    @location(4) norm_bone: u32,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) world_pos: vec3<f32>,
    @location(3) color: vec3<f32>,
};

const TEX_FLAG_FLATSHADE: u32 = 1u;
const TEX_FLAG_CHROME: u32 = 2u;
const TEX_FLAG_FULLBRIGHT: u32 = 4u;
const TEX_FLAG_ADDITIVE: u32 = 32u;
const TEX_FLAG_MASKED: u32 = 64u;
const SHADE_LAMBERT: f32 = 1.4953241;

fn normalize_or_zero(v: vec3<f32>) -> vec3<f32> {
    let len_sq = dot(v, v);
    if len_sq > 1e-12 {
        return v * inverseSqrt(len_sq);
    }
    return vec3<f32>(0.0);
}

fn skin_point(bone_idx: u32, p: vec3<f32>) -> vec3<f32> {
    let base = min(bone_idx, 127u) * 3u;
    let p4 = vec4<f32>(p, 1.0);
    return vec3<f32>(
        dot(bones.rows[base], p4),
        dot(bones.rows[base + 1u], p4),
        dot(bones.rows[base + 2u], p4),
    );
}

fn skin_vector(bone_idx: u32, v: vec3<f32>) -> vec3<f32> {
    let base = min(bone_idx, 127u) * 3u;
    return vec3<f32>(
        dot(bones.rows[base].xyz, v),
        dot(bones.rows[base + 1u].xyz, v),
        dot(bones.rows[base + 2u].xyz, v),
    );
}

fn bone_origin(bone_idx: u32) -> vec3<f32> {
    let base = min(bone_idx, 127u) * 3u;
    return vec3<f32>(
        bones.rows[base].w,
        bones.rows[base + 1u].w,
        bones.rows[base + 2u].w,
    );
}

fn lookup_light_gamma(b_10bit: u32) -> f32 {
    return lookup_gamma_table(b_10bit, 0u);
}

// `table` = 0 light, 128 linear, 256 screen (row offset).
fn lookup_gamma_table(b_10bit: u32, table: u32) -> f32 {
    let idx = min(b_10bit, 1023u);
    let v = light_gamma.entries[table + (idx >> 3u)];
    let comp = (idx >> 1u) & 3u;
    var packed: u32 = v.x;
    if comp == 1u {
        packed = v.y;
    } else if comp == 2u {
        packed = v.z;
    } else if comp == 3u {
        packed = v.w;
    }
    let val = select(packed & 0xFFFFu, packed >> 16u, (idx & 1u) != 0u);
    return f32(val) / 1023.0;
}

fn r_studio_lighting(tex_flags: u32, normal: vec3<f32>) -> f32 {
    if (tex_flags & TEX_FLAG_FULLBRIGHT) != 0u {
        return 1.0;
    }
    let ambientlight = u.studio_light_vec.w;
    let shadelight = u.studio_light_params.x;
    let plightvec = u.studio_light_vec.xyz;
    var illum: f32;
    if (tex_flags & TEX_FLAG_FLATSHADE) != 0u {
        illum = ambientlight + shadelight * 0.8;
    } else {
        var lum = ambientlight + shadelight;
        let lightcos = min(dot(normal, plightvec), 1.0);
        let adj = (lightcos + (SHADE_LAMBERT - 1.0)) / SHADE_LAMBERT;
        if adj > 0.0 {
            lum = lum - shadelight * adj;
        }
        illum = max(lum, 0.0);
    }
    let clamped = clamp(illum, 0.0, 255.0);
    return lookup_light_gamma(u32(clamped * 4.0));
}

// `R_StudioElight`: adds up to three entity lights per vertex in linear light (inverse-square,
// facing-weighted) and returns to screen space through the gamma tables.
fn apply_elights(color: vec3<f32>, pos: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    var accum = vec3<f32>(0.0);
    for (var i = 0; i < 3; i = i + 1) {
        let col = u.elight_col[i];
        if col.w < 0.5 {
            continue;
        }
        let v = pos - u.elight_pos[i].xyz;
        let facing = -dot(v, n);
        if facing <= 0.0 {
            continue;
        }
        let len2 = dot(v, v);
        var factor = 1.0;
        if len2 > 0.0 {
            factor = u.elight_pos[i].w / (sqrt(len2) * len2);
        }
        accum = accum + col.xyz * (factor * facing);
    }
    if accum.x == 0.0 && accum.y == 0.0 && accum.z == 0.0 {
        return color;
    }
    var out = vec3<f32>(0.0);
    for (var c = 0; c < 3; c = c + 1) {
        let idx = u32(clamp(i32(color[c] * 1023.0), 0, 1023));
        let lin = lookup_gamma_table(idx, 128u) * 1023.0 + accum[c];
        if i32(lin) <= 1023 {
            out[c] = lookup_gamma_table(u32(max(i32(lin), 0)), 256u);
        } else {
            out[c] = 1.0;
        }
    }
    return out;
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    let skinned_pos = skin_point(in.pos_bone, in.position);
    let n = normalize_or_zero(skin_vector(in.norm_bone, in.normal));
    let wp = skinned_pos + n * u.flags_params.z;
    out.clip_pos = u.view_proj * vec4<f32>(wp, 1.0);
    out.normal = n;
    let tex_flags = u32(u.flags_params.y + 0.5);
    let lv = r_studio_lighting(tex_flags, n);
    out.color = u.light_color.rgb * lv;
    let is_shell = i32(u.flags_params.x + 0.5) == 5;
    // `sub_101F4B60` runs the elight routine on chrome and plain meshes alike; only the glow
    // shell (its own chrome pass at constant colour) skips it.
    if !is_shell {
        out.color = apply_elights(out.color, wp, n);
    }
    if (tex_flags & TEX_FLAG_CHROME) != 0u || is_shell {
        // GoldSrc `R_StudioChrome`: build per-bone spherical reflection basis around
        // `(camera_pos - bone_origin)` so chrome highlights shift per bone. A glow shell
        // (`kRenderFxGlowShell`) forces the chrome mapping and replaces the viewer with a far
        // chrome origin that circles the model at `r_glowshellfreq`.
        let b_org = bone_origin(in.norm_bone);
        let chrome_from = select(u.camera_pos.xyz, u.studio_light_params.yzw, is_shell);
        let to_cam = normalize_or_zero(chrome_from - b_org);
        var chrome_up = normalize_or_zero(cross(to_cam, u.cam_right.xyz));
        if dot(chrome_up, chrome_up) < 1e-6 {
            chrome_up = u.cam_up.xyz;
        }
        var chrome_right = normalize_or_zero(cross(chrome_up, to_cam));
        if dot(chrome_right, chrome_right) < 1e-6 {
            chrome_right = u.cam_right.xyz;
        }
        let cu = dot(n, chrome_right) * 0.5 + 0.5;
        let cv = -dot(n, chrome_up) * 0.5 + 0.5;
        out.uv = vec2<f32>(cu, cv);
    } else {
        out.uv = in.uv;
    }
    out.world_pos = wp;
    return out;
}

fn bayer4x4(p: vec2<f32>) -> f32 {
    let x = i32(floor(p.x)) & 3;
    let y = i32(floor(p.y)) & 3;
    let m = array<f32, 16>(
        0.0,  8.0,  2.0, 10.0,
        12.0, 4.0, 14.0,  6.0,
        3.0, 11.0,  1.0,  9.0,
        15.0, 7.0, 13.0,  5.0,
    );
    return m[y * 4 + x] / 16.0;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let ent_mode = i32(u.flags_params.x + 0.5);
    let tex_flags = u32(u.flags_params.y + 0.5);

    if ent_mode == 6 {
        let view_dir = normalize_or_zero(u.camera_pos.xyz - in.world_pos);
        let rim = pow(clamp(1.0 - abs(dot(normalize_or_zero(in.normal), view_dir)), 0.0, 1.0), 1.35);
        let xray_rgb = u.render_color.rgb * (0.45 + 0.85 * rim);
        let xray_alpha = clamp(u.render_color.a * (0.40 + 0.60 * rim), 0.0, 1.0);
        return vec4<f32>(xray_rgb, xray_alpha);
    }

    let albedo = textureSample(t_diffuse, s_diffuse, in.uv);
    // Retail enables `GL_ALPHA_TEST` (`GL_GREATER 0.5`) only for `STUDIO_NF_MASKED` meshes; no render
    // mode adds a cutout of its own on studio models.
    if u.light_color.a > 0.5 && albedo.a < 0.5 {
        discard;
    }

    let total_light = in.color;
    var lit = albedo.rgb * total_light;
    var alpha = albedo.a * u.render_color.a;
    if ent_mode == 5 {
        // `kRenderFxGlowShell`: the scrolling `shellchrome.spr` tinted by `rendercolor`, blended
        // additively at full alpha (retail `glColor4ub(r, g, b, 255)`, `glBlendFunc(GL_ONE, GL_ONE)`).
        lit = albedo.rgb * u.render_color.rgb;
        alpha = u.render_color.a;
    } else if ent_mode == 2 {
        // `kRenderTransAdd`: every light value is the render amount, so the result is texture *
        // amt blended additively; `render_color.a` carries amt.
        lit = albedo.rgb;
        alpha = u.render_color.a;
    } else if (tex_flags & TEX_FLAG_ADDITIVE) != 0u {
        // `STUDIO_NF_ADDITIVE` mesh of an opaque model: lit texture, `glBlendFunc(GL_ONE, GL_ONE)`.
        alpha = u.render_color.a;
    } else if ent_mode == 1 {
        // `kRenderTransColor`: `GL_ALPHA` texture environment, so the texture contributes only its
        // alpha; the colour is the render colour lit by the studio light, blended by amt * alpha.
        lit = u.render_color.rgb * total_light;
    }

    var final_rgb = clamp(lit, vec3<f32>(0.0), vec3<f32>(1.0));

    if u.gamma_params.w > 0.5 {
        let d = bayer4x4(in.clip_pos.xy);
        let steps = vec3<f32>(31.0, 63.0, 31.0);
        final_rgb = clamp(floor(final_rgb * steps + vec3<f32>(d)) / steps, vec3<f32>(0.0), vec3<f32>(1.0));
    }

    // Whether this draw is fogged is decided on the CPU (`render::fog`): density 0 = off
    // (`R_DrawTEntitiesOnList` `0x101fa8b8` disables fog on all translucent studio entities),
    // positive density = active map `GL_EXP2` fog colour (`R_DrawEntitiesOnList`).
    if u.fog_color_density.w > 0.0 {
        let cam_dist = length(in.world_pos - u.camera_pos.xyz);
        let fd = cam_dist * u.fog_color_density.w;
        let f = exp(-(fd * fd));
        final_rgb = mix(u.fog_color_density.rgb, final_rgb, clamp(f, 0.0, 1.0));
    }

    return vec4<f32>(final_rgb, alpha);
}
