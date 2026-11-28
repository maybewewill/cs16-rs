//! Regression tests for desktop stack footprint and primary-first `wgpu` GPU backend selection
//! (ensuring Vulkan / DX12 / Metal are selected before any OpenGL fallback on desktop GPUs).

use std::mem::size_of;

use cs_client::render::{BackendPreference, Renderer, headless_gpu_test_lock};

#[test]
fn desktop_core_structs_stay_within_stack_budget() {
    assert!(
        size_of::<cs_game::CsGame>() <= 128,
        "CsGame={} bytes",
        size_of::<cs_game::CsGame>()
    );
    assert!(
        size_of::<cs_engine::Server<cs_game::CsGame>>() <= 8192,
        "Server<CsGame>={} bytes",
        size_of::<cs_engine::Server<cs_game::CsGame>>()
    );
    assert!(
        size_of::<cs_engine::Server<cs_mod_host::ModdedGame<cs_game::CsGame>>>() <= 8192,
        "Server<ModdedGame<CsGame>>={} bytes",
        size_of::<cs_engine::Server<cs_mod_host::ModdedGame<cs_game::CsGame>>>()
    );
    assert!(
        size_of::<cs_local::LocalGame>() <= 1024,
        "LocalGame={} bytes",
        size_of::<cs_local::LocalGame>()
    );
}

#[test]
fn auto_backend_preference_isolates_primary_from_gl_fallback() {
    assert_eq!(BackendPreference::parse("auto"), BackendPreference::Auto);
    assert_eq!(BackendPreference::parse(""), BackendPreference::Auto);
    assert_eq!(
        BackendPreference::parse("VULKAN"),
        BackendPreference::Vulkan
    );
    assert_eq!(BackendPreference::parse("vk"), BackendPreference::Vulkan);
    assert_eq!(BackendPreference::parse("dx12"), BackendPreference::Dx12);
    assert_eq!(BackendPreference::parse("d3d12"), BackendPreference::Dx12);
    assert_eq!(BackendPreference::parse("metal"), BackendPreference::Metal);
    assert_eq!(BackendPreference::parse("gl"), BackendPreference::Gl);
    assert_eq!(BackendPreference::parse("opengl"), BackendPreference::Gl);

    let auto = BackendPreference::Auto.attempt_order();
    assert!(auto.len() >= 2);
    assert_eq!(auto[0], wgpu::Backends::PRIMARY);
    assert!(
        !auto[0].contains(wgpu::Backends::GL),
        "first Auto attempt must NEVER mix Backends::GL with Backends::PRIMARY"
    );
    assert_eq!(
        *auto.last().unwrap(),
        wgpu::Backends::GL,
        "GL must be strictly a separate last-resort fallback"
    );
    for &mask in &auto[..auto.len() - 1] {
        assert!(
            !mask.contains(wgpu::Backends::GL),
            "non-fallback attempt {mask:?} must not include GL"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_renderer_prefers_primary_backend_over_gl() {
    let _gpu = headless_gpu_test_lock();
    let mut primary_desc = wgpu::InstanceDescriptor::new_without_display_handle();
    primary_desc.backends = wgpu::Backends::PRIMARY;
    let primary_instance = wgpu::Instance::new(primary_desc);
    let has_primary = pollster::block_on(primary_instance.request_adapter(
        &wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        },
    ))
    .is_ok();

    let renderer = match Renderer::new_headless_boxed(128, 128) {
        Ok(r) => r,
        Err(err) => {
            assert!(
                !has_primary,
                "PRIMARY adapter exists but Renderer::new_headless_boxed failed: {err}"
            );
            return;
        }
    };
    eprintln!(
        "headless adapter={} backend={}",
        renderer.adapter_name, renderer.backend_name
    );
    if has_primary {
        assert_ne!(
            renderer.backend_name, "Gl",
            "headless auto selection must pick Vulkan/Dx12/Metal when PRIMARY is available, got Gl ({})",
            renderer.adapter_name
        );
        assert!(
            matches!(renderer.backend_name.as_str(), "Vulkan" | "Dx12" | "Metal"),
            "unexpected primary backend: {}",
            renderer.backend_name
        );
    }
}

#[cfg(target_os = "windows")]
#[test]
fn real_window_surface_auto_selects_vulkan_or_dx12_not_gl() {
    use std::sync::Arc;

    use winit::application::ApplicationHandler;
    use winit::dpi::PhysicalSize;
    use winit::event::WindowEvent;
    use winit::event_loop::{ActiveEventLoop, EventLoop};
    use winit::platform::windows::EventLoopBuilderExtWindows;
    use winit::window::{Window, WindowId};

    let _gpu = headless_gpu_test_lock();

    struct ProbeApp {
        result: Option<Result<(String, String), String>>,
    }

    impl ApplicationHandler for ProbeApp {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            if self.result.is_some() {
                event_loop.exit();
                return;
            }
            let attrs = Window::default_attributes()
                .with_title("cs16-rs gpu backend probe")
                .with_visible(false)
                .with_inner_size(PhysicalSize::new(320, 240));
            let window = match event_loop.create_window(attrs) {
                Ok(w) => Arc::new(w),
                Err(e) => {
                    self.result = Some(Err(format!("create_window failed: {e}")));
                    event_loop.exit();
                    return;
                }
            };
            self.result = Some(
                Renderer::new_for_window(window, "auto")
                    .map(|r| (r.adapter_name.clone(), r.backend_name.clone())),
            );
            event_loop.exit();
        }

        fn window_event(
            &mut self,
            _event_loop: &ActiveEventLoop,
            _window_id: WindowId,
            _event: WindowEvent,
        ) {
        }
    }

    let event_loop = EventLoop::builder()
        .with_any_thread(true)
        .build()
        .expect("create windows event loop");
    let mut app = ProbeApp { result: None };
    event_loop.run_app(&mut app).expect("run probe event loop");

    let (adapter, backend) = app
        .result
        .expect("resumed must run")
        .expect("Renderer::new_for_window(auto) must succeed on Windows");
    eprintln!("windowed adapter={adapter} backend={backend}");
    assert_ne!(
        backend, "Gl",
        "windowed auto backend must NOT fall back to Gl on a Vulkan/DX12 Windows GPU (adapter={adapter})"
    );
    assert!(
        matches!(backend.as_str(), "Vulkan" | "Dx12"),
        "expected Vulkan or Dx12 on Windows, got {backend} ({adapter})"
    );
}
