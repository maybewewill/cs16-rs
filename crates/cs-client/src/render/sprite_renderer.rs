//! GoldSrc sprite (`.spr`) renderer across all 5 orientation types and all render modes, with
//! `WorldCollision` line-of-sight occlusion for `kRenderGlow`, run-length draw-call batching
//! (45-50 smoke puffs in 1 draw call), `GL_EXP2` fog, `gamma`/`texgamma`/`r_software_mode`,
//! `TextureFilterMode`, and MSAA (`1 | 4`).

use std::collections::HashMap;

use bytemuck::{Pod, Zeroable};
use cs_assets::spr::{GoldSrcSprite, SpriteType};
use cs_vfs::Vfs;
use glam::Mat4;
use tracing::warn;
use wgpu::util::DeviceExt;

use crate::render::lighting::{TextureFilterMode, create_sampler, upload_rgba_texture_mipmapped};
use crate::render::scene::{
    EntRenderMode, ModelRegistry, SpriteAxes, SpriteDraw, ViewBasis, glow_blend, sprite_axes,
    sprite_quad,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SpriteVertex {
    position: [f32; 3],
    uv: [f32; 2],
    color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct SpriteUniforms {
    view_proj: [[f32; 4]; 4],
    camera_pos: [f32; 4],
    fog_color_density: [f32; 4],
    gamma_params: [f32; 4],
}

/// Shared camera, fog, and gamma parameters for [`SpriteRenderer::prepare`].
#[derive(Debug, Clone, Copy)]
pub struct SpritePassParams {
    pub view_proj: Mat4,
    pub gamma: f32,
    pub texgamma: f32,
    pub brightness: f32,
    pub software_mode: bool,
    pub fog: Option<([f32; 3], f32)>,
    /// Client time in seconds; selects the sub-frame of `SPR_GROUP` frames.
    pub time_sec: f32,
}

/// How a sprite quad is blended (`R_DrawSpriteModel`'s render-mode switch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpriteBlend {
    Opaque,
    Alpha,
    AlphaNoDepthWrite,
    Add,
    Glow,
}

pub fn sprite_blend_for(mode: EntRenderMode) -> SpriteBlend {
    match mode {
        EntRenderMode::Normal => SpriteBlend::Opaque,
        EntRenderMode::TransColor | EntRenderMode::TransTexture => SpriteBlend::Alpha,
        EntRenderMode::TransAlpha => SpriteBlend::AlphaNoDepthWrite,
        EntRenderMode::TransAdd => SpriteBlend::Add,
        EntRenderMode::Glow => SpriteBlend::Glow,
    }
}

pub fn clamp_frame(frame: f32, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    let f = frame as i64;
    Some(f.clamp(0, count as i64 - 1) as usize)
}

pub fn frame_extents(
    origin_x: i32,
    origin_y: i32,
    width: u32,
    height: u32,
) -> (f32, f32, f32, f32) {
    let left = origin_x as f32;
    let up = origin_y as f32;
    (left, left + width as f32, up, up - height as f32)
}

/// Texture coordinates for an explicit world-space quad (ground shadows), matching retail
/// `hw.dll:0x101f4087..0x101f4102` (`TRI_QUADS`: `(0,0), (0,1), (1,1), (1,0)`).
pub(crate) fn explicit_quad_vertices(corners: [glam::Vec3; 4]) -> [(glam::Vec3, [f32; 2]); 4] {
    [
        (corners[0], [0.0, 0.0]),
        (corners[1], [0.0, 1.0]),
        (corners[2], [1.0, 1.0]),
        (corners[3], [1.0, 0.0]),
    ]
}

struct GpuFrame {
    left: f32,
    right: f32,
    up: f32,
    down: f32,
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
}

struct GpuSprite {
    sprite_type: SpriteType,
    frames: Vec<GpuFrame>,
    /// Top-level frames; `SpriteDraw::frame` indexes these (a group is one entry).
    entries: Vec<cs_assets::spr::SpriteEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PreparedSpriteBatch {
    sprite_idx: u32,
    frame: u32,
    first_vertex: u32,
    vertex_count: u32,
    blend: SpriteBlend,
}

fn push_sprite_batch(
    batches: &mut Vec<PreparedSpriteBatch>,
    sprite_idx: u32,
    frame: u32,
    first_vertex: u32,
    vertex_count: u32,
    blend: SpriteBlend,
) {
    if let Some(last) = batches.last_mut()
        && last.blend == blend
        && last.sprite_idx == sprite_idx
        && last.frame == frame
        && last.first_vertex + last.vertex_count == first_vertex
    {
        last.vertex_count += vertex_count;
    } else {
        batches.push(PreparedSpriteBatch {
            sprite_idx,
            frame,
            first_vertex,
            vertex_count,
            blend,
        });
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct PreparedSprites {
    batch_count: usize,
    sprite_count: usize,
}

impl PreparedSprites {
    /// Number of coalesced GPU draw calls in this prepared sprite pass.
    pub fn batch_count(&self) -> usize {
        self.batch_count
    }

    /// Number of sprite quads emitted across all batches in this pass.
    pub fn sprite_count(&self) -> usize {
        self.sprite_count
    }
}

pub struct SpriteRenderer {
    color_format: wgpu::TextureFormat,
    msaa_samples: u32,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    pipelines: [wgpu::RenderPipeline; 5],
    tex_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    filter_mode: TextureFilterMode,
    uniform_buf: wgpu::Buffer,
    uniform_bg: wgpu::BindGroup,
    vertex_buf: wgpu::Buffer,
    vertex_cap: usize,
    sprites: Vec<Option<GpuSprite>>,
    exact_path_to_id: HashMap<String, u32>,
    lower_path_to_id: HashMap<String, u32>,
    scratch_verts: Vec<SpriteVertex>,
    prepared_batches: Vec<PreparedSpriteBatch>,
    frame_upload_bytes: u64,
}

fn pipeline_slot(b: SpriteBlend) -> usize {
    match b {
        SpriteBlend::Opaque => 0,
        SpriteBlend::Alpha => 1,
        SpriteBlend::AlphaNoDepthWrite => 2,
        SpriteBlend::Add => 3,
        SpriteBlend::Glow => 4,
    }
}

fn create_sprite_pipelines(
    device: &wgpu::Device,
    shader: &wgpu::ShaderModule,
    layout: &wgpu::PipelineLayout,
    color_format: wgpu::TextureFormat,
    sample_count: u32,
) -> [wgpu::RenderPipeline; 5] {
    let alpha_blend = Some(wgpu::BlendState::ALPHA_BLENDING);
    let add_blend = Some(wgpu::BlendState {
        color: wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::SrcAlpha,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Add,
        },
        alpha: wgpu::BlendComponent::OVER,
    });
    let make = |label: &str,
                blend: Option<wgpu::BlendState>,
                depth_write: bool,
                depth_compare: wgpu::CompareFunction| {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<SpriteVertex>() as wgpu::BufferAddress,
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
                    blend,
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
                depth_write_enabled: Some(depth_write),
                depth_compare: Some(depth_compare),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: sample_count.max(1),
                ..Default::default()
            },
            multiview_mask: None,
            cache: None,
        })
    };
    use wgpu::CompareFunction::{Always, LessEqual};
    [
        make("sprite_opaque", None, true, LessEqual),
        // GoldSrc `kRenderTransTexture` / `kRenderTransColor` sprites (bloodspray, blood drops,
        // smokepuff) blend without writing depth so overlapping puffs never cut opaque squares.
        make("sprite_alpha", alpha_blend, false, LessEqual),
        make("sprite_alpha_nodepth", alpha_blend, false, LessEqual),
        make("sprite_add", add_blend, false, LessEqual),
        make("sprite_glow", add_blend, false, Always),
    ]
}

impl SpriteRenderer {
    pub fn new(device: &wgpu::Device, color_format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sprite.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/sprite.wgsl").into()),
        });
        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sprite_uniform_bgl"),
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
            label: Some("sprite_tex_bgl"),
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
            label: Some("sprite_pipeline_layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&tex_bgl)],
            immediate_size: 0,
        });

        let msaa_samples = 1;
        let pipelines = create_sprite_pipelines(
            device,
            &shader,
            &pipeline_layout,
            color_format,
            msaa_samples,
        );

        let uniform_buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("sprite_uniform_buf"),
            contents: bytemuck::bytes_of(&SpriteUniforms {
                view_proj: Mat4::IDENTITY.to_cols_array_2d(),
                camera_pos: [0.0, 0.0, 0.0, 1.0],
                fog_color_density: [0.0, 0.0, 0.0, 0.0],
                gamma_params: [2.5, 2.0, 1.0, 0.0],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let uniform_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sprite_uniform_bg"),
            layout: &uniform_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });
        let filter_mode = TextureFilterMode::LinearMipmapLinear;
        let sampler = create_sampler(device, "sprite_sampler", filter_mode, 1, true);
        let vertex_cap = 6 * 256;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("sprite_dynamic_vbuf"),
            size: (vertex_cap * std::mem::size_of::<SpriteVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            color_format,
            msaa_samples,
            shader,
            pipeline_layout,
            pipelines,
            tex_bgl,
            sampler,
            filter_mode,
            uniform_buf,
            uniform_bg,
            vertex_buf,
            vertex_cap,
            sprites: Vec::new(),
            exact_path_to_id: HashMap::new(),
            lower_path_to_id: HashMap::new(),
            scratch_verts: Vec::new(),
            prepared_batches: Vec::new(),
            frame_upload_bytes: 0,
        }
    }

    pub(crate) fn take_upload_bytes(&mut self) -> u64 {
        std::mem::take(&mut self.frame_upload_bytes)
    }

    pub fn rebuild_pipelines(&mut self, device: &wgpu::Device, msaa_samples: u32) {
        let samples = msaa_samples.max(1);
        if self.msaa_samples == samples {
            return;
        }
        self.msaa_samples = samples;
        self.pipelines = create_sprite_pipelines(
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
        self.sampler = create_sampler(device, "sprite_sampler", mode, 1, true);
        for (idx, spr) in self.sprites.iter_mut().flatten().enumerate() {
            for (fi, f) in spr.frames.iter_mut().enumerate() {
                f.bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some(&format!("sprite_bg_{idx}_{fi}")),
                    layout: &self.tex_bgl,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 0,
                            resource: wgpu::BindingResource::TextureView(&f.view),
                        },
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::Sampler(&self.sampler),
                        },
                    ],
                });
            }
        }
    }

    pub fn clear_cache(&mut self) {
        self.sprites.clear();
        self.exact_path_to_id.clear();
        self.lower_path_to_id.clear();
        self.prepared_batches.clear();
    }

    /// Number of sprites currently uploaded in GPU cache.
    pub fn cached_sprite_count(&self) -> usize {
        self.sprites.iter().filter(|s| s.is_some()).count()
    }

    /// Pre-upload `.spr` sprite textures into GPU caches at map load so combat effects never stall.
    pub fn prewarm_sprites(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        spr_paths: &[&str],
    ) -> usize {
        let mut loaded = 0usize;
        for &path in spr_paths {
            if !path.is_empty() && self.ensure_loaded(device, queue, vfs, path).is_some() {
                loaded += 1;
            }
        }
        loaded
    }

    fn ensure_loaded(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        rel_path: &str,
    ) -> Option<u32> {
        if let Some(&id) = self.exact_path_to_id.get(rel_path) {
            return self
                .sprites
                .get(id as usize)
                .and_then(|o| o.as_ref())
                .map(|_| id);
        }

        let lower = rel_path.to_ascii_lowercase();
        if let Some(&id) = self.lower_path_to_id.get(&lower) {
            self.exact_path_to_id.insert(rel_path.to_string(), id);
            return self
                .sprites
                .get(id as usize)
                .and_then(|o| o.as_ref())
                .map(|_| id);
        }

        let loaded = match GoldSrcSprite::load(vfs, &lower) {
            Ok(spr) if !spr.frames.is_empty() => {
                let frames = spr
                    .frames
                    .iter()
                    .map(|f| {
                        let view = upload_rgba_texture_mipmapped(
                            device,
                            queue,
                            &lower,
                            f.width.max(1),
                            f.height.max(1),
                            &f.rgba,
                        );
                        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                            label: Some(&lower),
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
                        let (left, right, up, down) =
                            frame_extents(f.origin_x, f.origin_y, f.width, f.height);
                        GpuFrame {
                            left,
                            right,
                            up,
                            down,
                            view,
                            bind_group,
                        }
                    })
                    .collect();
                Some(GpuSprite {
                    sprite_type: spr.sprite_type,
                    frames,
                    entries: spr.entries.clone(),
                })
            }
            Ok(_) => {
                warn!(sprite = %lower, "Sprite has no frames");
                None
            }
            Err(err) => {
                warn!(sprite = %lower, %err, "Could not load sprite");
                None
            }
        };
        let is_some = loaded.is_some();
        let id = self.sprites.len() as u32;
        self.sprites.push(loaded);
        self.lower_path_to_id.insert(lower, id);
        self.exact_path_to_id.insert(rel_path.to_string(), id);
        is_some.then_some(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        draws: &[SpriteDraw],
        paths: &[Option<&str>],
        view: &ViewBasis,
        params: &SpritePassParams,
    ) -> PreparedSprites {
        self.prepare_iter(
            device,
            queue,
            vfs,
            draws.iter().zip(paths.iter().copied()),
            view,
            params,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_from_registry(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        draws: &[SpriteDraw],
        models: &ModelRegistry,
        view: &ViewBasis,
        params: &SpritePassParams,
    ) -> PreparedSprites {
        self.prepare_iter(
            device,
            queue,
            vfs,
            draws
                .iter()
                .map(|d| (d, models.get(d.model).map(|e| e.name.as_str()))),
            view,
            params,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn prepare_iter<'a>(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        vfs: &Vfs,
        items: impl Iterator<Item = (&'a SpriteDraw, Option<&'a str>)>,
        view: &ViewBasis,
        params: &SpritePassParams,
    ) -> PreparedSprites {
        self.scratch_verts.clear();
        self.prepared_batches.clear();
        let mut sprite_count = 0usize;

        for (d, path) in items {
            let Some(path) = path else { continue };
            let Some(sprite_idx) = self.ensure_loaded(device, queue, vfs, path) else {
                continue;
            };
            let Some(Some(spr)) = self.sprites.get(sprite_idx as usize) else {
                continue;
            };
            let Some(entry_idx) = clamp_frame(d.frame, spr.entries.len()) else {
                continue;
            };
            let Some(frame_idx) =
                cs_assets::spr::entry_frame_index(&spr.entries, entry_idx, params.time_sec)
            else {
                continue;
            };
            let frame = &spr.frames[frame_idx];
            let axes = if d.quad.is_some() {
                SpriteAxes {
                    origin: d.origin,
                    right: glam::Vec3::X,
                    up: glam::Vec3::Z,
                }
            } else {
                let Some(axes) = sprite_axes(spr.sprite_type, d.origin, d.angles, view) else {
                    continue;
                };
                axes
            };
            let mut scale = d.scale;
            let mut alpha = d.blend;
            if d.mode == EntRenderMode::Glow {
                // The line-of-sight trace ran once already, when the scene was built
                // (`ViewBuilder::apply_glow_occlusion`): occluded glows never get here.
                let glow = glow_blend((d.origin - view.origin).length(), d.renderfx, d.blend);
                alpha *= glow.brightness;
                if let Some(glow_scale) = glow.scale {
                    // `R_DrawSpriteModel` (hw.dll `0x10242cb0`) takes `scale <= 0` as 1.
                    scale = if glow_scale > 0.0 { glow_scale } else { 1.0 };
                }
                if alpha <= 0.01 {
                    continue;
                }
            }
            let color = [d.color[0], d.color[1], d.color[2], alpha];
            let quad = match d.quad {
                // Explicit ground shadow quad (`hw.dll:0x101f4087..0x101f4102`).
                Some(c) => explicit_quad_vertices(c),
                None => sprite_quad(&axes, frame.left, frame.right, frame.up, frame.down, scale),
            };
            let first_vertex = self.scratch_verts.len() as u32;
            for i in [0usize, 1, 2, 0, 2, 3] {
                self.scratch_verts.push(SpriteVertex {
                    position: quad[i].0.to_array(),
                    uv: quad[i].1,
                    color,
                });
            }
            push_sprite_batch(
                &mut self.prepared_batches,
                sprite_idx,
                frame_idx as u32,
                first_vertex,
                6,
                sprite_blend_for(d.mode),
            );
            sprite_count += 1;
        }

        if self.scratch_verts.len() > self.vertex_cap {
            self.vertex_cap = self.scratch_verts.len().next_power_of_two();
            self.vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("sprite_dynamic_vbuf"),
                size: (self.vertex_cap * std::mem::size_of::<SpriteVertex>()) as u64,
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
                (self.scratch_verts.len() * std::mem::size_of::<SpriteVertex>()) as u64;
        }
        queue.write_buffer(
            &self.uniform_buf,
            0,
            bytemuck::bytes_of(&SpriteUniforms {
                view_proj: params.view_proj.to_cols_array_2d(),
                camera_pos: [view.origin.x, view.origin.y, view.origin.z, 1.0],
                fog_color_density: sprite_fog_uniform(params.fog),
                gamma_params: [
                    params.gamma,
                    params.texgamma,
                    params.brightness,
                    if params.software_mode { 1.0 } else { 0.0 },
                ],
            }),
        );
        self.frame_upload_bytes += std::mem::size_of::<SpriteUniforms>() as u64;
        PreparedSprites {
            batch_count: self.prepared_batches.len(),
            sprite_count,
        }
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>, prepared: &PreparedSprites) {
        let _ = self.draw_counted(pass, prepared);
    }

    pub(crate) fn draw_counted<'a>(
        &'a self,
        pass: &mut wgpu::RenderPass<'a>,
        prepared: &PreparedSprites,
    ) -> usize {
        if prepared.batch_count == 0 || self.prepared_batches.is_empty() {
            return 0;
        }
        let mut draw_calls = 0usize;
        let mut last_blend: Option<SpriteBlend> = None;
        let mut last_tex: Option<(u32, u32)> = None;
        pass.set_bind_group(0, &self.uniform_bg, &[]);
        pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
        for b in &self.prepared_batches {
            let Some(Some(spr)) = self.sprites.get(b.sprite_idx as usize) else {
                continue;
            };
            let Some(frame) = spr.frames.get(b.frame as usize) else {
                continue;
            };
            if last_blend != Some(b.blend) {
                pass.set_pipeline(&self.pipelines[pipeline_slot(b.blend)]);
                last_blend = Some(b.blend);
            }
            let tex_key = (b.sprite_idx, b.frame);
            if last_tex != Some(tex_key) {
                pass.set_bind_group(1, &frame.bind_group, &[]);
                last_tex = Some(tex_key);
            }
            pass.draw(b.first_vertex..b.first_vertex + b.vertex_count, 0..1);
            draw_calls += 1;
        }
        draw_calls
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::scene::ModelHandle;
    use glam::Vec3;

    #[test]
    fn blend_per_render_mode() {
        assert_eq!(sprite_blend_for(EntRenderMode::Normal), SpriteBlend::Opaque);
        assert_eq!(
            sprite_blend_for(EntRenderMode::TransAlpha),
            SpriteBlend::AlphaNoDepthWrite
        );
        assert_eq!(
            sprite_blend_for(EntRenderMode::TransColor),
            SpriteBlend::Alpha
        );
        assert_eq!(
            sprite_blend_for(EntRenderMode::TransTexture),
            SpriteBlend::Alpha
        );
        assert_eq!(sprite_blend_for(EntRenderMode::TransAdd), SpriteBlend::Add);
        assert_eq!(sprite_blend_for(EntRenderMode::Glow), SpriteBlend::Glow);
    }

    #[test]
    fn frame_index_clamps() {
        assert_eq!(clamp_frame(0.0, 0), None);
        assert_eq!(clamp_frame(2.9, 5), Some(2));
        assert_eq!(clamp_frame(-3.0, 5), Some(0));
        assert_eq!(clamp_frame(99.0, 5), Some(4));
        assert_eq!(clamp_frame(f32::NAN, 5), Some(0));
    }

    #[test]
    fn frame_extents_from_disk_origin() {
        assert_eq!(frame_extents(-8, 4, 16, 8), (-8.0, 8.0, 4.0, -4.0));
    }

    #[test]
    fn coalesces_consecutive_smoke_puffs_into_one_batch_and_preserves_order() {
        let mut batches = Vec::new();
        for i in 0..50u32 {
            push_sprite_batch(&mut batches, 0, 0, i * 6, 6, SpriteBlend::AlphaNoDepthWrite);
        }
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].first_vertex, 0);
        assert_eq!(batches[0].vertex_count, 300);

        // Interleaving a different blend/sprite splits cleanly without reordering.
        batches.clear();
        push_sprite_batch(&mut batches, 0, 0, 0, 6, SpriteBlend::AlphaNoDepthWrite);
        push_sprite_batch(&mut batches, 0, 0, 6, 6, SpriteBlend::AlphaNoDepthWrite);
        push_sprite_batch(&mut batches, 1, 0, 12, 6, SpriteBlend::Add);
        push_sprite_batch(&mut batches, 0, 0, 18, 6, SpriteBlend::AlphaNoDepthWrite);
        assert_eq!(batches.len(), 3);
        assert_eq!(batches[0].vertex_count, 12);
        assert_eq!(batches[1].vertex_count, 6);
        assert_eq!(batches[2].vertex_count, 6);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn smoke_cloud_45_puffs_draws_in_one_draw_call_if_installed() {
        let Ok(gamedir) = std::env::var("CS16_GAMEDIR") else {
            return;
        };
        let Ok(vfs) = Vfs::open(std::path::Path::new(&gamedir), cs_vfs::VfsConfig::default())
        else {
            return;
        };
        if !vfs.exists("sprites/gas_puff_01.spr") {
            return;
        }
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
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("sprite-batch-test"),
                required_features: wgpu::Features::empty(),
                required_limits:
                    wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
                ..Default::default()
            }))
        else {
            return;
        };

        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer = SpriteRenderer::new(&device, format);
        let draws: Vec<SpriteDraw> = (0..45)
            .map(|i| SpriteDraw {
                model: ModelHandle(1),
                origin: Vec3::new(150.0 + (i as f32) * 2.0, ((i % 7) as f32 - 3.0) * 12.0, 0.0),
                angles: Vec3::ZERO,
                frame: 0.0,
                scale: 2.9,
                mode: EntRenderMode::TransAlpha,
                blend: 1.0,
                renderfx: 0,
                color: [0.5, 0.5, 0.5],
                distance_sq: 10_000.0 - (i as f32),
                rank: 0,
                attachment_anchor: None,
                quad: None,
            })
            .collect();
        let paths: Vec<Option<&str>> = vec![Some("sprites/gas_puff_01.spr"); 45];
        let view = ViewBasis::from_angles(Vec3::ZERO, Vec3::ZERO);
        let params = SpritePassParams {
            view_proj: Mat4::IDENTITY,
            gamma: 2.5,
            texgamma: 2.0,
            brightness: 0.0,
            software_mode: false,
            fog: None,
            time_sec: 0.0,
        };
        let prep = renderer.prepare(
            &device,
            &queue,
            &vfs,
            &draws,
            &paths,
            &view,
            &params,
        );
        assert_eq!(prep.sprite_count(), 45);
        assert_eq!(
            prep.batch_count(),
            1,
            "45 gas_puff_01.spr puffs must coalesce into 1 batch"
        );

        let color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("spr_test_color"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("spr_test_depth"),
            size: wgpu::Extent3d {
                width: 64,
                height: 64,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let calls = {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("spr_test_pass"),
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
            renderer.draw_counted(&mut pass, &prep)
        };
        assert_eq!(calls, 1, "45 smoke puffs must render in 1 GPU draw call");
        queue.submit(Some(enc.finish()));
    }
}

/// Retail draws sprites with `GL_FOG` off (GAP-143), so the fog density is always zero.
fn sprite_fog_uniform(fog: Option<([f32; 3], f32)>) -> [f32; 4] {
    crate::render::fog::fog_uniform(
        fog,
        crate::render::fog::fog_application(crate::render::fog::FogDrawClass::Sprite),
    )
}

#[cfg(test)]
mod gap_143_tests {
    use super::*;

    #[test]
    fn gap_143_sprite_uniform_has_no_fog_so_additive_sprites_cannot_grey_box() {
        assert_eq!(sprite_fog_uniform(Some(([0.6, 0.6, 0.6], 0.004))), [0.0; 4]);
    }

    /// A synthetic `.spr`: single frame (index 0), a 3-image group with intervals 0.1 / 0.3 / 0.6
    /// (indices 1..=3), then a single frame (index 4). Three top-level frames in total.
    #[cfg(not(target_arch = "wasm32"))]
    fn grouped_spr_bytes() -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(b"IDSP");
        for v in [2i32, 2, 0, 0, 1, 1, 3, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        d.extend_from_slice(&5u16.to_le_bytes());
        for c in 0..5u8 {
            d.extend_from_slice(&[c * 40, c * 40, c * 40]);
        }
        let frame = |d: &mut Vec<u8>, color: u8| {
            for v in [0i32, 0, 1, 1] {
                d.extend_from_slice(&v.to_le_bytes());
            }
            d.push(color);
        };
        d.extend_from_slice(&0i32.to_le_bytes());
        frame(&mut d, 0);
        d.extend_from_slice(&1i32.to_le_bytes());
        d.extend_from_slice(&3i32.to_le_bytes());
        for t in [0.1f32, 0.3, 0.6] {
            d.extend_from_slice(&t.to_le_bytes());
        }
        frame(&mut d, 1);
        frame(&mut d, 2);
        frame(&mut d, 3);
        d.extend_from_slice(&0i32.to_le_bytes());
        frame(&mut d, 4);
        d
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn gap_251_spr_group_frames_are_selected_by_time_and_entry_index() {
        use crate::render::scene::ModelHandle;
        use glam::Vec3;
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
            eprintln!("no wgpu adapter: skipping the renderer half of gap_251");
            return;
        };
        let Ok((device, queue)) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("gap251"),
                required_features: wgpu::Features::empty(),
                required_limits:
                    wgpu::Limits::downlevel_webgl2_defaults().using_resolution(adapter.limits()),
                ..Default::default()
            }))
        else {
            return;
        };
        let vfs = Vfs::from_memory([("sprites/grp.spr".to_string(), grouped_spr_bytes())]);
        let mut renderer = SpriteRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        let view = ViewBasis::from_angles(Vec3::ZERO, Vec3::ZERO);
        let draw = |frame: f32| SpriteDraw {
            model: ModelHandle(1),
            origin: Vec3::new(100.0, 0.0, 0.0),
            angles: Vec3::ZERO,
            frame,
            scale: 1.0,
            mode: EntRenderMode::Normal,
            blend: 1.0,
            renderfx: 0,
            color: [1.0, 1.0, 1.0],
            distance_sq: 1.0,
            rank: 0,
            attachment_anchor: None,
            quad: None,
        };
        let mut shown = |frame: f32, time: f32| {
            let params = SpritePassParams {
                view_proj: Mat4::IDENTITY,
                gamma: 2.5,
                texgamma: 2.0,
                brightness: 0.0,
                software_mode: false,
                fog: None,
                time_sec: time,
            };
            let paths = [Some("sprites/grp.spr")];
            let prep = renderer.prepare(
                &device,
                &queue,
                &vfs,
                &[draw(frame)],
                &paths,
                &view,
                &params,
            );
            assert_eq!(prep.sprite_count(), 1);
            renderer.prepared_batches[0].frame
        };
        assert_eq!(shown(0.0, 3.0), 0, "plain first frame");
        assert_eq!(shown(2.0, 0.0), 4, "ent.frame 2 is the frame after the group");
        assert_eq!(shown(1.0, 0.05), 1);
        assert_eq!(shown(1.0, 0.2), 2);
        assert_eq!(shown(1.0, 0.45), 3);
        assert_eq!(shown(1.0, 0.65), 1, "the group wraps at its full interval");
    }

    #[test]
    fn gap_150_shadow_quad_uvs_match_retail_triapi_and_tint_black() {
        use crate::render::scene::{ModelHandle, ModelRegistry, SceneFrame, StudioShadow, build_draw_lists};
        use glam::Vec3;

        let corners = [
            Vec3::new(-10.0, 10.0, 1.0),
            Vec3::new(10.0, 10.0, 1.0),
            Vec3::new(10.0, -10.0, 1.0),
            Vec3::new(-10.0, -10.0, 1.0),
        ];
        // Retail `hw.dll:0x101f4087..0x101f4102` emits UVs (0,0), (0,1), (1,1), (1,0).
        let q = explicit_quad_vertices(corners);
        assert_eq!(
            [q[0].1, q[1].1, q[2].1, q[3].1],
            [[0.0, 0.0], [0.0, 1.0], [1.0, 1.0], [1.0, 0.0]]
        );

        #[cfg(not(target_arch = "wasm32"))]
        {
            let vfs = match Vfs::discover(None, cs_vfs::VfsConfig::default()) {
                Ok(v) => v,
                Err(err) => {
                    if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
                        panic!("CS16_REQUIRE_RETAIL=1 set but retail assets missing: {err}");
                    }
                    eprintln!("skipping retail shadow_circle.spr prepare check: {err}");
                    return;
                }
            };
            let _gpu = crate::render::headless_gpu_test_lock();
            let instance =
                wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
            let Ok(adapter) =
                pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                }))
            else {
                eprintln!("no wgpu adapter: skipping GPU vertex check in gap_150");
                return;
            };
            let Ok((device, queue)) =
                pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                    label: Some("gap150"),
                    required_features: wgpu::Features::empty(),
                    required_limits: wgpu::Limits::downlevel_webgl2_defaults()
                        .using_resolution(adapter.limits()),
                    ..Default::default()
                }))
            else {
                return;
            };

            let reg = ModelRegistry::from_precache(&[
                "",
                "maps/test.bsp",
                "sprites/shadow_circle.spr",
            ]);
            let sprite_h = reg.resolve(2).unwrap_or(ModelHandle(2));
            let view = ViewBasis::from_angles(Vec3::new(0.0, 0.0, 64.0), Vec3::ZERO);
            let lists = build_draw_lists(
                &SceneFrame {
                    time: 0.0,
                    view,
                    entities: Vec::new(),
                    shadows: vec![StudioShadow {
                        origin: Vec3::new(0.0, 0.0, 1.0),
                        normal: Vec3::Z,
                        radius: 10.0,
                        alpha: 1.0,
                        sprite: Some(sprite_h),
                        quad: corners,
                    }],
                },
                &reg,
            );
            assert_eq!(lists.sprites.len(), 1);
            assert_eq!(lists.sprites[0].color, [0.0; 3]);

            let mut renderer = SpriteRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
            let params = SpritePassParams {
                view_proj: Mat4::IDENTITY,
                gamma: 2.5,
                texgamma: 2.0,
                brightness: 0.0,
                software_mode: false,
                fog: None,
                time_sec: 0.0,
            };
            let prep = renderer.prepare_from_registry(
                &device,
                &queue,
                &vfs,
                &lists.sprites,
                &reg,
                &view,
                &params,
            );
            assert_eq!(prep.sprite_count(), 1);
            assert_eq!(renderer.prepared_batches.len(), 1);
            assert_eq!(
                renderer.prepared_batches[0].blend,
                SpriteBlend::AlphaNoDepthWrite
            );
            assert_eq!(renderer.scratch_verts.len(), 6);
            let expected_uvs = [
                [0.0, 0.0],
                [0.0, 1.0],
                [1.0, 1.0],
                [0.0, 0.0],
                [1.0, 1.0],
                [1.0, 0.0],
            ];
            for (v, want_uv) in renderer.scratch_verts.iter().zip(expected_uvs) {
                assert_eq!(v.color, [0.0, 0.0, 0.0, 1.0], "shadow vertex must be black");
                assert_eq!(v.uv, want_uv, "shadow quad UV must match hw.dll:0x101f4087");
            }

            // Render the shadow quad over a white-cleared 16x16 surface through `sprite.wgsl`
            // and verify the center pixel darkens (black shadow) rather than staying white.
            let ndc_quad = [
                Vec3::new(-1.0, 1.0, 0.5),
                Vec3::new(-1.0, -1.0, 0.5),
                Vec3::new(1.0, -1.0, 0.5),
                Vec3::new(1.0, 1.0, 0.5),
            ];
            let ndc_lists = build_draw_lists(
                &SceneFrame {
                    time: 0.0,
                    view,
                    entities: Vec::new(),
                    shadows: vec![StudioShadow {
                        origin: Vec3::new(0.0, 0.0, 0.5),
                        normal: Vec3::Z,
                        radius: 1.0,
                        alpha: 1.0,
                        sprite: Some(sprite_h),
                        quad: ndc_quad,
                    }],
                },
                &reg,
            );
            let ndc_prep = renderer.prepare_from_registry(
                &device,
                &queue,
                &vfs,
                &ndc_lists.sprites,
                &reg,
                &view,
                &params,
            );
            let size = wgpu::Extent3d {
                width: 16,
                height: 16,
                depth_or_array_layers: 1,
            };
            let color_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gap150_color"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let depth_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gap150_depth"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gap150_readback"),
                size: 256 * 16,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            let cview = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let dview = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gap150_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &cview,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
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
                renderer.draw(&mut pass, &ndc_prep);
            }
            enc.copy_texture_to_buffer(
                color_tex.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(256),
                        rows_per_image: Some(16),
                    },
                },
                size,
            );
            queue.submit(Some(enc.finish()));
            let slice = readback.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            let _ = device.poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            rx.recv().unwrap().unwrap();
            let mapped = slice.get_mapped_range().expect("map shadow readback");
            let corner = &mapped[0..4];
            let center_off = 8 * 256 + 8 * 4;
            let center = &mapped[center_off..center_off + 4];
            assert_eq!(&corner[..3], &[255, 255, 255], "corner stays white (transparent)");
            assert!(
                center[0] < 180 && center[1] < 180 && center[2] < 180,
                "retail shadow_circle.spr must darken white floor, got center RGB={:?}",
                &center[..3]
            );
            drop(mapped);
            readback.unmap();
        }
    }
}
