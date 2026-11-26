//! Pure-WGSL AMD FidelityFX Super Resolution 1.0 (EASU + RCAS) spatial upscaler.
//!
//! Off by default (`r_fsr 0`). When enabled (`r_fsr 1`), renders the 3D scene to an internal
//! scaled offscreen render target (`0.77x` / `0.67x` / `0.59x` / `0.50x`, clamped `>= 320x240`),
//! then runs two fullscreen passes:
//! 1. **EASU** (`shaders/fsr_easu.wgsl`): 12-tap edge-adaptive spatial upsampling to native size.
//! 2. **RCAS** (`shaders/fsr_rcas.wgsl`): 5-tap contrast-adaptive sharpening directly into the
//!    native swapchain target, followed by 2D HUD & VGUI2 rendering at crisp `1.0x` resolution.
//!
//! Clean-room safe-Rust / WGSL port (`#![forbid(unsafe_code)]`), compatible with Vulkan, DX12,
//! Metal, WebGPU, and WebGL2 downlevel adapters.

use bytemuck::{Pod, Zeroable};
use wgpu::util::DeviceExt;

/// Minimum internal render width when native display is at least `320px` wide.
pub const FSR_MIN_WIDTH: u32 = 320;
/// Minimum internal render height when native display is at least `240px` tall.
pub const FSR_MIN_HEIGHT: u32 = 240;

/// AMD FidelityFX Super Resolution 1.0 quality presets (`r_fsr_quality 0..=3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FsrQuality {
    #[default]
    UltraQuality = 0,
    Quality = 1,
    Balanced = 2,
    Performance = 3,
}

impl FsrQuality {
    /// Parses `r_fsr_quality` (`0` = Ultra Quality, `1` = Quality, `2` = Balanced, `3` = Performance).
    pub fn from_cvar(val: i32) -> Self {
        match val {
            1 => Self::Quality,
            2 => Self::Balanced,
            3 => Self::Performance,
            _ => Self::UltraQuality,
        }
    }

    /// Returns the per-axis internal 3D render scale factor.
    pub fn scale_factor(self) -> f32 {
        match self {
            Self::UltraQuality => 0.77,
            Self::Quality => 0.67,
            Self::Balanced => 0.59,
            Self::Performance => 0.50,
        }
    }

    /// Integer CVar representation (`0..=3`).
    pub fn as_i32(self) -> i32 {
        self as i32
    }
}

/// Live FSR 1.0 runtime settings read from `r_fsr`, `r_fsr_quality`, and `r_fsr_sharpness`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FsrConfig {
    pub enabled: bool,
    pub quality: FsrQuality,
    /// RCAS sharpening attenuation (`0.0` = maximum crispness .. `2.0` = softest; default `0.2`).
    pub sharpness: f32,
}

impl Default for FsrConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            quality: FsrQuality::UltraQuality,
            sharpness: 0.2,
        }
    }
}

impl FsrConfig {
    /// Computes the FSR 1.0 RCAS sharpening scale `exp2(-clamp(sharpness, 0.0, 2.0))`.
    pub fn rcas_sharpness_scale(self) -> f32 {
        let s = if self.sharpness.is_finite() {
            self.sharpness.clamp(0.0, 2.0)
        } else {
            0.2
        };
        (-s).exp2()
    }
}

/// Computes the internal scaled 3D render resolution `(width, height)` for FSR 1.0,
/// clamped to at least `320x240` (or native dimensions if smaller than `320x240`).
pub fn fsr_internal_dimensions(native_w: u32, native_h: u32, quality: FsrQuality) -> (u32, u32) {
    let nw = native_w.max(1);
    let nh = native_h.max(1);
    let scale = quality.scale_factor();
    let min_w = FSR_MIN_WIDTH.min(nw);
    let min_h = FSR_MIN_HEIGHT.min(nh);
    let sw = ((nw as f32) * scale).round() as u32;
    let sh = ((nh as f32) * scale).round() as u32;
    (sw.clamp(min_w, nw), sh.clamp(min_h, nh))
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct EasuUniforms {
    in_out_size: [f32; 4],
    inv_in_out_size: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct RcasUniforms {
    params: [f32; 4],
}

struct FsrTargets {
    scaled_w: u32,
    scaled_h: u32,
    native_w: u32,
    native_h: u32,
    msaa_samples: u32,
    scene_color_tex: wgpu::Texture,
    scene_color_view: wgpu::TextureView,
    scene_msaa_color_view: Option<wgpu::TextureView>,
    scene_depth_tex: wgpu::Texture,
    scene_depth_view: wgpu::TextureView,
    easu_tex: wgpu::Texture,
    easu_view: wgpu::TextureView,
    easu_bg: wgpu::BindGroup,
    rcas_bg: wgpu::BindGroup,
}

/// GPU pipelines and lazily allocated offscreen targets for FSR 1.0 (EASU + RCAS).
pub struct FsrRenderer {
    color_format: wgpu::TextureFormat,
    bgl: wgpu::BindGroupLayout,
    easu_pipeline: wgpu::RenderPipeline,
    rcas_pipeline: wgpu::RenderPipeline,
    easu_ubuf: wgpu::Buffer,
    rcas_ubuf: wgpu::Buffer,
    targets: Option<FsrTargets>,
}

impl FsrRenderer {
    pub fn new(device: &wgpu::Device, color_format: wgpu::TextureFormat) -> Self {
        let easu_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fsr_easu.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/fsr_easu.wgsl").into()),
        });
        let rcas_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("fsr_rcas.wgsl"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shaders/fsr_rcas.wgsl").into()),
        });

        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("fsr_pass_bgl"),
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
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("fsr_pipeline_layout"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });

        let easu_pipeline = build_fsr_pipeline(
            device,
            &layout,
            &easu_shader,
            "fs_easu",
            "fsr_easu_pipeline",
            color_format,
        );
        let rcas_pipeline = build_fsr_pipeline(
            device,
            &layout,
            &rcas_shader,
            "fs_rcas",
            "fsr_rcas_pipeline",
            color_format,
        );

        let easu_ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("fsr_easu_ubuf"),
            contents: bytemuck::bytes_of(&EasuUniforms {
                in_out_size: [1.0; 4],
                inv_in_out_size: [1.0; 4],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });
        let rcas_ubuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("fsr_rcas_ubuf"),
            contents: bytemuck::bytes_of(&RcasUniforms {
                params: [0.87, 1.0, 1.0, 0.0],
            }),
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        });

        Self {
            color_format,
            bgl,
            easu_pipeline,
            rcas_pipeline,
            easu_ubuf,
            rcas_ubuf,
            targets: None,
        }
    }

    /// Releases offscreen FSR targets when `r_fsr 0` is active to keep VRAM usage zero.
    pub fn release_targets(&mut self) {
        self.targets = None;
    }

    /// Ensures scaled 3D scene targets and intermediate native EASU target match `(native_w, native_h)`,
    /// `quality`, and `msaa_samples`. Returns the active scaled `(width, height)`.
    pub fn ensure_targets(
        &mut self,
        device: &wgpu::Device,
        native_w: u32,
        native_h: u32,
        quality: FsrQuality,
        msaa_samples: u32,
    ) -> (u32, u32) {
        let nw = native_w.max(1);
        let nh = native_h.max(1);
        let (sw, sh) = fsr_internal_dimensions(nw, nh, quality);
        let samples = if msaa_samples >= 4 { 4 } else { 1 };

        let up_to_date = self.targets.as_ref().is_some_and(|t| {
            t.scaled_w == sw
                && t.scaled_h == sh
                && t.native_w == nw
                && t.native_h == nh
                && t.msaa_samples == samples
        });
        if up_to_date {
            return (sw, sh);
        }

        let scene_color_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fsr_scene_color"),
            size: wgpu::Extent3d {
                width: sw,
                height: sh,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let scene_color_view = scene_color_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let scene_msaa_color_view = if samples > 1 {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("fsr_scene_msaa_color"),
                size: wgpu::Extent3d {
                    width: sw,
                    height: sh,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format: self.color_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            Some(tex.create_view(&wgpu::TextureViewDescriptor::default()))
        } else {
            None
        };

        let depth_usage = if samples == 1 {
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING
        } else {
            wgpu::TextureUsages::RENDER_ATTACHMENT
        };
        let scene_depth_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fsr_scene_depth"),
            size: wgpu::Extent3d {
                width: sw,
                height: sh,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: depth_usage,
            view_formats: &[],
        });
        let scene_depth_view = scene_depth_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let easu_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fsr_easu_intermediate"),
            size: wgpu::Extent3d {
                width: nw,
                height: nh,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let easu_view = easu_tex.create_view(&wgpu::TextureViewDescriptor::default());

        let easu_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fsr_easu_bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.easu_ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&scene_color_view),
                },
            ],
        });
        let rcas_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fsr_rcas_bg"),
            layout: &self.bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: self.rcas_ubuf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&easu_view),
                },
            ],
        });

        self.targets = Some(FsrTargets {
            scaled_w: sw,
            scaled_h: sh,
            native_w: nw,
            native_h: nh,
            msaa_samples: samples,
            scene_color_tex,
            scene_color_view,
            scene_msaa_color_view,
            scene_depth_tex,
            scene_depth_view,
            easu_tex,
            easu_view,
            easu_bg,
            rcas_bg,
        });
        (sw, sh)
    }

    /// Returns active scaled render dimensions if FSR targets are allocated.
    pub fn scaled_dimensions(&self) -> Option<(u32, u32)> {
        self.targets.as_ref().map(|t| (t.scaled_w, t.scaled_h))
    }

    /// Returns `(scene_color_view, optional_msaa_view, scene_depth_view)` for the 3D scene pass.
    pub fn scene_views(
        &self,
    ) -> Option<(
        &wgpu::TextureView,
        Option<&wgpu::TextureView>,
        &wgpu::TextureView,
    )> {
        self.targets.as_ref().map(|t| {
            (
                &t.scene_color_view,
                t.scene_msaa_color_view.as_ref(),
                &t.scene_depth_view,
            )
        })
    }

    /// Returns the underlying scaled color and depth textures (for RTX integration).
    pub fn scene_textures(&self) -> Option<(&wgpu::Texture, &wgpu::Texture)> {
        self.targets
            .as_ref()
            .map(|t| (&t.scene_color_tex, &t.scene_depth_tex))
    }

    /// Returns the native-resolution intermediate EASU texture (for diagnostics/inspection).
    pub fn easu_texture(&self) -> Option<&wgpu::Texture> {
        self.targets.as_ref().map(|t| &t.easu_tex)
    }

    /// Executes Pass 1 (EASU: scaled 3D scene -> native intermediate) and Pass 2 (RCAS: native
    /// intermediate -> `dst_view`) using the supplied `config`.
    pub fn execute_upscale(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        dst_view: &wgpu::TextureView,
        config: FsrConfig,
    ) {
        let Some(t) = self.targets.as_ref() else {
            return;
        };
        let sw = t.scaled_w as f32;
        let sh = t.scaled_h as f32;
        let nw = t.native_w as f32;
        let nh = t.native_h as f32;

        let easu_u = EasuUniforms {
            in_out_size: [sw, sh, nw, nh],
            inv_in_out_size: [1.0 / sw, 1.0 / sh, 1.0 / nw, 1.0 / nh],
        };
        queue.write_buffer(&self.easu_ubuf, 0, bytemuck::bytes_of(&easu_u));

        let rcas_u = RcasUniforms {
            params: [config.rcas_sharpness_scale(), nw, nh, 0.0],
        };
        queue.write_buffer(&self.rcas_ubuf, 0, bytemuck::bytes_of(&rcas_u));

        // Pass 1: EASU (12-tap edge-adaptive spatial upsampling)
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_fsr_easu_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &t.easu_view,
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
            pass.set_pipeline(&self.easu_pipeline);
            pass.set_bind_group(0, &t.easu_bg, &[]);
            pass.draw(0..3, 0..1);
        }

        // Pass 2: RCAS (5-tap robust contrast-adaptive sharpening directly to native target)
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("cs16_fsr_rcas_pass"),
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
            pass.set_pipeline(&self.rcas_pipeline);
            pass.set_bind_group(0, &t.rcas_bg, &[]);
            pass.draw(0..3, 0..1);
        }
    }
}

fn build_fsr_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    frag_entry: &str,
    label: &str,
    color_format: wgpu::TextureFormat,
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
            targets: &[Some(wgpu::ColorTargetState {
                format: color_format,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsr_internal_dimensions_match_presets_and_clamp() {
        assert_eq!(
            fsr_internal_dimensions(1280, 720, FsrQuality::UltraQuality),
            (986, 554)
        );
        assert_eq!(
            fsr_internal_dimensions(1280, 720, FsrQuality::Quality),
            (858, 482)
        );
        assert_eq!(
            fsr_internal_dimensions(1280, 720, FsrQuality::Balanced),
            (755, 425)
        );
        assert_eq!(
            fsr_internal_dimensions(1280, 720, FsrQuality::Performance),
            (640, 360)
        );
        // Clamp >= 320x240 when native is >= 320x240
        assert_eq!(
            fsr_internal_dimensions(500, 400, FsrQuality::Performance),
            (320, 240)
        );
        // Never upscale above native if native itself is tiny (e.g. headless unit test)
        assert_eq!(
            fsr_internal_dimensions(128, 128, FsrQuality::Performance),
            (128, 128)
        );
    }

    #[test]
    fn fsr_rcas_sharpness_curve_and_cvar_mapping() {
        assert_eq!(FsrQuality::from_cvar(0), FsrQuality::UltraQuality);
        assert_eq!(FsrQuality::from_cvar(1), FsrQuality::Quality);
        assert_eq!(FsrQuality::from_cvar(2), FsrQuality::Balanced);
        assert_eq!(FsrQuality::from_cvar(3), FsrQuality::Performance);
        assert_eq!(FsrQuality::from_cvar(99), FsrQuality::UltraQuality);

        let max_sharp = FsrConfig {
            enabled: true,
            quality: FsrQuality::Quality,
            sharpness: 0.0,
        };
        assert!((max_sharp.rcas_sharpness_scale() - 1.0).abs() < 1e-6);

        let default_sharp = FsrConfig::default();
        assert!((default_sharp.rcas_sharpness_scale() - (-0.2f32).exp2()).abs() < 1e-5);

        let softest = FsrConfig {
            enabled: true,
            quality: FsrQuality::Quality,
            sharpness: 2.0,
        };
        assert!((softest.rcas_sharpness_scale() - 0.25).abs() < 1e-6);
    }
}
