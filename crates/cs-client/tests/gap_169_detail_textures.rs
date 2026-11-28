//! GAP-169: retail `r_detailtextures` pass (`<map>_detail.txt`) in the BSP renderer.

use cs_assets::bsp::BspMap;
use cs_assets::detail::{DetailMapping, DetailTexture};
use cs_assets::gamma::GoldSrcGammaConfig;
use cs_assets::scheme::RgbaImageData;
use cs_client::camera::Camera;
use cs_client::render::bsp_renderer::{BspDrawParams, BspRenderer};
use cs_client::render::lighting::{GpuLightsUniform, TextureUploadConfig};
use cs_vfs::Vfs;
use glam::Vec3;

const W: u32 = 256;
const H: u32 = 192;

fn retail_map() -> Option<BspMap> {
    // `CS16_GAMEDIR` wins; without it the normal Steam discovery looks for an install. No install
    // means skip (the test needs retail assets), unless `CS16_REQUIRE_RETAIL=1` demands them.
    let vfs = match std::env::var("CS16_GAMEDIR") {
        Ok(d) if !d.is_empty() => {
            Vfs::open(std::path::Path::new(&d), cs_vfs::VfsConfig::default()).ok()
        }
        _ => Vfs::discover(None, cs_vfs::VfsConfig::default()).ok(),
    };
    let map = vfs.and_then(|vfs| BspMap::load(&vfs, "de_dust2").ok());
    if map.is_none() {
        if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
            panic!("CS16_REQUIRE_RETAIL=1 but no retail install with de_dust2 was found");
        }
        eprintln!("SKIPPED gap_169 detail pass: retail de_dust2 not available");
    }
    map
}

fn gpu() -> Option<(wgpu::Device, wgpu::Queue)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: None,
        force_fallback_adapter: false,
        apply_limit_buckets: false,
    }))
    .ok()?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
}

fn solid_detail(name: &str, value: u8, w: u32, h: u32) -> DetailTexture {
    DetailTexture {
        mapping: DetailMapping {
            texture: name.to_string(),
            detail: "detail/test".into(),
            hscale: 1.0,
            vscale: 1.0,
        },
        image: RgbaImageData {
            width: w,
            height: h,
            rgba: [value, value, value, 255].repeat((w * h) as usize),
        },
    }
}

/// Renders the world once and returns (sum of RGB, draw calls).
fn render_sum(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    bsp: &BspRenderer,
    cam: &Camera,
) -> (u64, usize) {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let size = wgpu::Extent3d {
        width: W,
        height: H,
        depth_or_array_layers: 1,
    };
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gap169_color"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gap169_depth"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Depth32Float,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let cview = color.create_view(&wgpu::TextureViewDescriptor::default());
    let dview = depth.create_view(&wgpu::TextureViewDescriptor::default());
    let params = BspDrawParams {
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
        time_sec: 1.0,
        debug_mode: 0.0,
        wave_height: 0.0,
        fog: None,
        r_vis: true,
        lights: GpuLightsUniform::default(),
    };
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    let calls = {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("gap169_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &cview,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &dview,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            ..Default::default()
        });
        bsp.draw(queue, &mut pass, &params, &[]).draw_calls
    };
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gap169_readback"),
        size: u64::from(W * 4 * H),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    enc.copy_texture_to_buffer(
        color.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(W * 4),
                rows_per_image: Some(H),
            },
        },
        size,
    );
    queue.submit(Some(enc.finish()));
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let data = slice.get_mapped_range().expect("map");
    let sum = data
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| u64::from(p[0]) + u64::from(p[1]) + u64::from(p[2]))
        .sum();
    (sum, calls)
}

#[test]
fn gap_169_detail_pass_modulates_lit_surfaces_with_dst_color_src_color_blend() {
    let Some(map) = retail_map() else {
        return;
    };
    let Some((device, queue)) = gpu() else {
        eprintln!("SKIPPED gap_169 detail pass: no GPU adapter");
        return;
    };
    let mut bsp = BspRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
    bsp.upload_map(&device, &queue, &map);
    bsp.sync_gamma_and_lighting(
        &device,
        &queue,
        &[1.0; 64],
        GoldSrcGammaConfig::default(),
        false,
        TextureUploadConfig::default(),
        &[],
    );
    let spawn = map
        .entities
        .iter()
        .find_map(|e| {
            matches!(
                e.classname(),
                "info_player_start" | "info_player_deathmatch"
            )
            .then(|| e.get_vec3("origin"))
            .flatten()
        })
        .unwrap_or(Vec3::new(0.0, 0.0, 64.0));
    let cam = Camera {
        position: spawn + Vec3::new(0.0, 0.0, 17.0),
        ..Camera::default()
    };
    bsp.prepare_world_pvs(&device, &queue, cam.position, true);

    let (base_sum, base_calls) = render_sum(&device, &queue, &bsp, &cam);
    assert!(base_sum > 0 && base_calls > 0);

    // Detail textures bound but `r_detailtextures` off: identical output, no extra draws.
    let all = |v: u8| -> Vec<DetailTexture> {
        map.textures
            .iter()
            .map(|t| solid_detail(&t.name, v, 4, 4))
            .collect()
    };
    bsp.set_detail_textures(&device, &queue, &all(0));
    assert!(bsp.detail_texture_count() > 0);
    let (off_sum, off_calls) = render_sum(&device, &queue, &bsp, &cam);
    assert_eq!((off_sum, off_calls), (base_sum, base_calls));

    // Black detail: result = 2 * dst * 0 -> every covered opaque surface goes black.
    bsp.set_detail_enabled(true);
    let (dark_sum, dark_calls) = render_sum(&device, &queue, &bsp, &cam);
    assert!(dark_calls > base_calls, "detail pass must add draw calls");
    assert!(
        dark_sum * 4 < base_sum,
        "black detail must darken the scene: base {base_sum} dark {dark_sum}"
    );

    // White detail: result = 2 * dst (clamped) -> brighter than the base.
    bsp.set_detail_textures(&device, &queue, &all(255));
    let (bright_sum, _) = render_sum(&device, &queue, &bsp, &cam);
    assert!(
        bright_sum > base_sum + base_sum / 4,
        "white detail must brighten: base {base_sum} bright {bright_sum}"
    );

    // Only textures with a mapping get the pass.
    bsp.set_detail_textures(&device, &queue, &[]);
    assert_eq!(bsp.detail_texture_count(), 0);
    let (none_sum, none_calls) = render_sum(&device, &queue, &bsp, &cam);
    assert_eq!((none_sum, none_calls), (base_sum, base_calls));
}
