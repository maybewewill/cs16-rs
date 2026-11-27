//! GAP-136 / GAP-139 on a real (headless) GPU: a synthetic map is rendered through
//! `render_offscreen_pixels`, the same sky / sky-depth-mask / opaque / translucent order the
//! scene pass uses, and the pixels are inspected.
//!
//! * GAP-136: a wall that sits behind a `sky` roof must not bleed through it; the skybox shows.
//! * GAP-139: the flashlight (`impulse 100`) cone in `GpuLightsUniform` lights the world, only
//!   inside the cone.
//!
//! Skipped (with a note) when the machine has no GPU adapter unless `CS16_REQUIRE_RETAIL=1`.

use cs_assets::bsp::{
    BspMap, BspModel, BspVertex, Face, LightmapAtlas, Plane, RenderBatch, RenderMode,
    SURF_FLAG_NO_LIGHTMAP, TexInfo,
};
use cs_assets::scheme::{RgbaImageData, SkyboxTextures};
use cs_assets::wad::DecodedTexture;
use cs_client::camera::Camera;
use cs_client::render::bsp_renderer::BspDrawParams;
use cs_client::render::lighting::{DLightPool, GpuLightsUniform, SpotLight};
use cs_client::render::render_offscreen_pixels;
use glam::Vec3;

const W: u32 = 64;
const H: u32 = 64;

fn headless() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("gap136-test-device"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .ok()
}

fn require() -> bool {
    std::env::var_os("CS16_REQUIRE_RETAIL").is_some_and(|v| v == "1")
}

fn solid(name: &str, rgb: [u8; 3]) -> DecodedTexture {
    let mut rgba = Vec::new();
    for _ in 0..16 * 16 {
        rgba.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
    }
    DecodedTexture {
        name: name.to_string(),
        width: 16,
        height: 16,
        rgba,
        alpha_test: false,
    }
}

fn sky_textures() -> SkyboxTextures {
    let face = || RgbaImageData {
        width: 4,
        height: 4,
        rgba: [0u8, 255, 0, 255].repeat(16),
    };
    SkyboxTextures {
        skyname: "test".into(),
        faces: std::array::from_fn(|_| face()),
    }
}

/// A grey wall quad at x = 200 (spans y/z +-400, facing the camera at the origin) and, when
/// `sky` is set, a `sky` quad at x = 100 (+-60) between the camera and the wall. The wall is
/// registered both-wound so back-face culling cannot hide it.
fn fixture(sky: bool, wall_rgb: [u8; 3]) -> BspMap {
    let sky_quad = [
        Vec3::new(100.0, -60.0, -60.0),
        Vec3::new(100.0, 60.0, -60.0),
        Vec3::new(100.0, 60.0, 60.0),
        Vec3::new(100.0, -60.0, 60.0),
    ];
    let v = |p: Vec3| BspVertex {
        position: p.to_array(),
        normal: [-1.0, 0.0, 0.0],
        uv: [0.0, 0.0],
        lm_uv: [0.0, 0.0],
        alpha: 1.0,
        flags: SURF_FLAG_NO_LIGHTMAP,
    };
    let wall = [
        Vec3::new(200.0, -400.0, -400.0),
        Vec3::new(200.0, 400.0, -400.0),
        Vec3::new(200.0, 400.0, 400.0),
        Vec3::new(200.0, -400.0, 400.0),
    ];
    let texinfo = |miptex| TexInfo {
        s_vec: Vec3::X,
        s_shift: 0.0,
        t_vec: Vec3::Y,
        t_shift: 0.0,
        miptex,
        flags: 0,
    };
    BspMap {
        name: "gap136".into(),
        skyname: "test".into(),
        entities: Vec::new(),
        spawns: Vec::new(),
        hostage_spawns: Vec::new(),
        brush_entities: Vec::new(),
        planes: vec![Plane {
            normal: Vec3::new(-1.0, 0.0, 0.0),
            dist: -100.0,
            plane_type: 0,
        }],
        vertices_raw: sky_quad.to_vec(),
        visibility: Vec::new(),
        nodes: Vec::new(),
        texinfos: vec![texinfo(0), texinfo(1)],
        faces: vec![Face {
            plane: 0,
            plane_side: 0,
            first_edge: 0,
            num_edges: 4,
            texinfo: 1,
            styles: [255; 4],
            lightmap_offset: -1,
        }],
        lighting: Vec::new(),
        clipnodes: Vec::new(),
        leafs: Vec::new(),
        mark_surfaces: Vec::new(),
        edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]],
        surf_edges: vec![0, 1, 2, 3],
        models: vec![BspModel {
            mins: Vec3::splat(-400.0),
            maxs: Vec3::splat(400.0),
            origin: Vec3::ZERO,
            head_nodes: [0; 4],
            vis_leafs: 0,
            first_face: 0,
            num_faces: i32::from(sky),
        }],
        textures: vec![solid("wall", wall_rgb), solid("sky", [0, 0, 255])],
        lightmap_atlas: LightmapAtlas {
            width: 4,
            height: 4,
            rgba: vec![255; 4 * 4 * 4],
            packed_faces: 0,
        },
        render_vertices: wall.iter().map(|&p| v(p)).collect(),
        render_indices: vec![0, 1, 2, 0, 2, 3, 0, 2, 1, 0, 3, 2],
        batches: vec![RenderBatch {
            texture_index: 0,
            render_mode: RenderMode::Normal,
            model_index: 0,
            first_index: 0,
            index_count: 12,
        }],
    }
}

fn params(cam: &Camera, lights: GpuLightsUniform) -> BspDrawParams {
    BspDrawParams {
        view_proj: cam.proj_matrix(W as f32, H as f32, 90.0, "widescreen") * cam.view_matrix(),
        camera_pos: cam.position,
        gamma: 2.5,
        texgamma: 2.0,
        lightgamma: 2.5,
        brightness: 0.0,
        gl_overbright: false,
        gl_picmip: 0,
        gl_max_size: 512,
        gl_round_down: 3,
        software_mode: false,
        time_sec: 0.0,
        debug_mode: 0.0,
        wave_height: 0.0,
        fog: None,
        r_vis: false,
        lights,
    }
}

fn pixel(px: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

fn render(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    map: &BspMap,
    lights: GpuLightsUniform,
) -> Vec<u8> {
    let cam = Camera {
        position: Vec3::ZERO,
        yaw_deg: 0.0,
        pitch_deg: 0.0,
        roll_deg: 0.0,
    };
    let (_, px) = render_offscreen_pixels(
        device,
        queue,
        map,
        &sky_textures(),
        &cam,
        W,
        H,
        &params(&cam, lights),
    );
    assert_eq!(px.len(), (W * H * 4) as usize, "readback returned no frame");
    px
}

#[test]
fn gap_136_sky_roof_occludes_pvs_geometry_behind_it() {
    let Some((device, queue)) = headless() else {
        assert!(!require(), "CS16_REQUIRE_RETAIL=1 but no GPU adapter");
        eprintln!("SKIPPED gap_136 GPU test: no adapter");
        return;
    };
    // Control: without a sky face the red wall is what the camera sees.
    let open = render(
        &device,
        &queue,
        &fixture(false, [255, 0, 0]),
        Default::default(),
    );
    let [r, g, b, _] = pixel(&open, W / 2, H / 2);
    assert!(
        r > 200 && g < 60 && b < 60,
        "control should show the wall: {r},{g},{b}"
    );

    // With a sky roof between camera and wall, the wall fails the depth test and the green
    // skybox is visible through the roof.
    let roofed = render(
        &device,
        &queue,
        &fixture(true, [255, 0, 0]),
        Default::default(),
    );
    let [r, g, b, _] = pixel(&roofed, W / 2, H / 2);
    assert!(
        g > 200 && r < 60 && b < 60,
        "geometry behind the sky roof bled through: {r},{g},{b}"
    );
    // Outside the roof's angular extent (a corner pixel sees past the 60-unit roof) the wall is
    // still there.
    let [r, g, _, _] = pixel(&roofed, 1, 1);
    assert!(
        r > 200 && g < 60,
        "wall beside the roof must stay visible: {r},{g}"
    );
}

#[test]
fn gap_139_flashlight_cone_in_lights_uniform_lights_the_world() {
    let Some((device, queue)) = headless() else {
        assert!(!require(), "CS16_REQUIRE_RETAIL=1 but no GPU adapter");
        eprintln!("SKIPPED gap_139 GPU test: no adapter");
        return;
    };
    let map = fixture(false, [90, 90, 90]);
    let dark = render(&device, &queue, &map, Default::default());

    let pool = DLightPool::default();
    let lit_uniform = pool.pack_uniform(
        Vec3::ZERO,
        &[SpotLight {
            origin: Vec3::ZERO,
            dir: Vec3::X,
            // As `compute_flashlight_spot_for_entity` builds it: the beam length is the trace
            // distance to the wall, so the lit wall sits exactly at `radius`.
            radius: 200.0,
            cos_half_angle: 12.0f32.to_radians().cos(),
            color: [0.95, 0.93, 0.85],
        }],
    );
    assert_eq!(lit_uniform.counts[1], 1);
    let lit = render(&device, &queue, &map, lit_uniform);

    let luma = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    let centre_dark = luma(pixel(&dark, W / 2, H / 2));
    let centre_lit = luma(pixel(&lit, W / 2, H / 2));
    assert!(
        centre_lit > centre_dark + centre_dark / 8,
        "cone centre must be brighter: {centre_dark} -> {centre_lit}"
    );
    // A beam that stops short of the wall (blocked at 100 units) does not light it.
    let short = pool.pack_uniform(
        Vec3::ZERO,
        &[SpotLight {
            origin: Vec3::ZERO,
            dir: Vec3::X,
            radius: 100.0,
            cos_half_angle: 12.0f32.to_radians().cos(),
            color: [0.95, 0.93, 0.85],
        }],
    );
    let blocked = render(&device, &queue, &map, short);
    assert_eq!(
        luma(pixel(&blocked, W / 2, H / 2)),
        centre_dark,
        "light must not pass the point where the beam was blocked"
    );
    // The far corner is ~45 degrees off the axis, well outside a 12 degree half-angle cone.
    let corner_dark = luma(pixel(&dark, 2, 2));
    let corner_lit = luma(pixel(&lit, 2, 2));
    assert_eq!(corner_dark, corner_lit, "light leaked outside the cone");
}
