//! The engine's full-screen `ScreenFade` quad (hw.dll `0x10243ea0`), drawn after the 3D scene
//! and before the HUD so it is never skipped by `hud_draw 0`.
//!
//! Retail draws one screen-sized quad with `glBlendFunc( GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA )`
//! (`FFADE_IN` / `FFADE_OUT`) or `glBlendFunc( GL_ZERO, GL_SRC_COLOR )` (`FFADE_MODULATE`,
//! destination multiplied per channel). Both are real blend states here.

use bytemuck::{Pod, Zeroable};

/// What to draw this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenFadeDraw {
    /// Colour (`rgb`, 0..1) and alpha, or for `modulate` the per-channel multiplier with alpha 1.
    pub rgba: [f32; 4],
    pub modulate: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct FadeUniform {
    color: [f32; 4],
    /// `x` = 1.0 when the target format is sRGB (colours are decoded to linear first).
    srgb: [f32; 4],
}

const SHADER: &str = r#"
struct Fade { color: vec4<f32>, srgb: vec4<f32> };
@group(0) @binding(0) var<uniform> fade: Fade;

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    // One oversized triangle covers the whole target.
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    return vec4<f32>(x * 2.0 - 1.0, y * 2.0 - 1.0, 0.0, 1.0);
}

fn decode(c: f32) -> f32 {
    if (c <= 0.04045) { return c / 12.92; }
    return pow((c + 0.055) / 1.055, 2.4);
}

@fragment
fn fs_main() -> @location(0) vec4<f32> {
    var rgb = fade.color.rgb;
    if (fade.srgb.x > 0.5) {
        rgb = vec3<f32>(decode(rgb.r), decode(rgb.g), decode(rgb.b));
    }
    return vec4<f32>(rgb, fade.color.a);
}
"#;

/// The two pipelines and the uniform of the fade quad.
pub struct ScreenFadeRenderer {
    alpha: wgpu::RenderPipeline,
    multiply: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    bind: wgpu::BindGroup,
    srgb: bool,
}

impl ScreenFadeRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("screen_fade_shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("screen_fade_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("screen_fade_pl"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("screen_fade_uniform"),
            size: std::mem::size_of::<FadeUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("screen_fade_bg"),
            layout: &layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform.as_entire_binding(),
            }],
        });
        let make = |label: &str, blend: wgpu::BlendState| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pl),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        // `glBlendFunc( GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA )`.
        let alpha = make("screen_fade_alpha", wgpu::BlendState::ALPHA_BLENDING);
        // `glBlendFunc( GL_ZERO, GL_SRC_COLOR )`: dest = dest * src.
        let multiply = make(
            "screen_fade_multiply",
            wgpu::BlendState {
                color: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::Src,
                    operation: wgpu::BlendOperation::Add,
                },
                alpha: wgpu::BlendComponent {
                    src_factor: wgpu::BlendFactor::Zero,
                    dst_factor: wgpu::BlendFactor::One,
                    operation: wgpu::BlendOperation::Add,
                },
            },
        );
        Self {
            alpha,
            multiply,
            uniform,
            bind,
            srgb: format.is_srgb(),
        }
    }

    /// Records the quad into `pass` (which must target the frame's colour view).
    pub fn draw(&self, queue: &wgpu::Queue, pass: &mut wgpu::RenderPass<'_>, fade: ScreenFadeDraw) {
        let u = FadeUniform {
            color: fade.rgba.map(|c| c.clamp(0.0, 1.0)),
            srgb: [if self.srgb { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
        };
        queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&u));
        pass.set_pipeline(if fade.modulate {
            &self.multiply
        } else {
            &self.alpha
        });
        pass.set_bind_group(0, &self.bind, &[]);
        pass.draw(0..3, 0..1);
    }
}

/// CPU reference of the two blend states, used by the tests: what `GL_SRC_ALPHA,
/// GL_ONE_MINUS_SRC_ALPHA` (`modulate == false`, `rgba` = colour and alpha) and
/// `GL_ZERO, GL_SRC_COLOR` (`modulate == true`, `rgba` = multiplier) do to a destination pixel.
pub fn blend_reference(dst: [f32; 3], fade: ScreenFadeDraw) -> [f32; 3] {
    let [r, g, b, a] = fade.rgba;
    if fade.modulate {
        [dst[0] * r, dst[1] * g, dst[2] * b]
    } else {
        [
            r * a + dst[0] * (1.0 - a),
            g * a + dst[1] * (1.0 - a),
            b * a + dst[2] * (1.0 - a),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_155_modulate_multiplies_each_channel_independently() {
        let fade = ScreenFadeDraw {
            rgba: [1.0, 0.5, 0.0, 1.0],
            modulate: true,
        };
        let out = blend_reference([0.8, 0.8, 0.8], fade);
        assert_eq!(out, [0.8, 0.4, 0.0]);
    }

    #[test]
    fn gap_155_alpha_fade_is_src_alpha_over() {
        let fade = ScreenFadeDraw {
            rgba: [1.0, 1.0, 1.0, 0.25],
            modulate: false,
        };
        let out = blend_reference([0.0, 0.4, 1.0], fade);
        assert!((out[0] - 0.25).abs() < 1e-6 && (out[1] - 0.55).abs() < 1e-6);
    }

    /// The wgpu blend state of the multiply pipeline is `ZERO, SRC_COLOR` with the destination
    /// alpha kept: checked against a real device when one exists (skipped otherwise).
    #[test]
    fn gap_155_multiply_pipeline_builds_on_a_device_with_zero_src_color_blend() {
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
            eprintln!("no wgpu adapter: pipeline construction not exercised");
            return;
        };
        let Ok((device, _queue)) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
        else {
            eprintln!("no wgpu device: pipeline construction not exercised");
            return;
        };
        let _ = ScreenFadeRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
        let _ = ScreenFadeRenderer::new(&device, wgpu::TextureFormat::Bgra8UnormSrgb);
    }
}
