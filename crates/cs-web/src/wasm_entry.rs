//! `wasm32-unknown-unknown` browser entrypoint attaching `window.cs16Web` without `#[wasm_bindgen]`
//! proc-macros so the entire crate builds under `#![forbid(unsafe_code)]`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use cs_assets::bsp::BspMap;
use cs_assets::scheme::{SkyboxTextures, VguiColors, load_menu_background_hd};
use cs_client::render::{InsetRequest, Renderer};
use cs_client::ui::hud::HudSprites;
use cs_client::ui::vgui_assets::{ClientPalette, VguiAssetBank};
use cs_client::ui::vgui_theme::{VguiPalette, apply_vgui2_theme};
use cs_client::ui::vgui2::install_scheme_fonts_into_egui;
use cs_platform::{Clock, WebClock, WebLocalStorage};
use js_sys::{Array, Float32Array, Object, Reflect, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::future_to_promise;
use web_sys::HtmlCanvasElement;

use crate::render_frame::build_web_render_frame;
use crate::state::{MapSyncAction, WebAudioEvent, WebClientState, WebPerfTracker, WebUiRenderCtx};

type OnKeyClosure =
    Closure<dyn FnMut(String, bool, JsValue, JsValue, JsValue, JsValue, JsValue, JsValue) -> bool>;
type OnUiPointerButtonClosure = Closure<dyn FnMut(f64, f64, u32, bool, bool, bool, bool, bool)>;
type OnUiWheelClosure = Closure<dyn FnMut(f64, f64, u32, bool, bool, bool, bool)>;

struct WebRuntime {
    state: WebClientState,
    renderer: Option<Renderer>,
    egui_ctx: egui::Context,
    bg_texture: Option<egui::TextureHandle>,
    hud_sprites: Option<HudSprites>,
    vgui_bank: Option<VguiAssetBank>,
    vgui_palette: VguiPalette,
    clock: WebClock,
    last_ms: Option<f64>,
    perf: WebPerfTracker,
    cached_adapter: String,
    cached_backend: String,
    cached_rtx_supported: bool,
    cached_rtx_reason: Option<String>,
    fog_sync: cs_client::render::fog::FogSync,
    movevars_cvar_sync: cs_client::world_range::MovevarsCvarSync,
}

impl WebRuntime {
    fn new() -> Self {
        let egui_ctx = egui::Context::default();
        egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        egui_ctx.set_zoom_factor(1.0);
        egui_ctx.set_pixels_per_point(1.0);
        let vgui_palette = VguiPalette::from(VguiColors::default());
        apply_vgui2_theme(&egui_ctx, vgui_palette);
        let vgui_bank = Some(VguiAssetBank::load(&egui_ctx, None));
        Self {
            state: WebClientState::new(Box::new(WebLocalStorage)),
            renderer: None,
            egui_ctx,
            bg_texture: None,
            hud_sprites: None,
            vgui_bank,
            vgui_palette,
            clock: WebClock::new(),
            last_ms: None,
            perf: WebPerfTracker::new(),
            cached_adapter: "WebGPU/WebGL2".to_string(),
            cached_backend: "Web".to_string(),
            cached_rtx_supported: false,
            cached_rtx_reason: None,
            fog_sync: cs_client::render::fog::FogSync::default(),
            movevars_cvar_sync: Default::default(),
        }
    }
}

/// Probes whether browser WebGPU exposes a non-CPU hardware adapter WITHOUT touching `<canvas>`
/// (so falling back to `wgpu::Backends::GL` leaves the canvas untainted for WebGL2).
async fn probe_webgpu_hardware_adapter() -> bool {
    if !wgpu::util::is_browser_webgpu_supported().await {
        return false;
    }
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::BROWSER_WEBGPU;
    let probe_instance = wgpu::Instance::new(desc);
    match probe_instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        })
        .await
    {
        Ok(adapter) => adapter.get_info().device_type != wgpu::DeviceType::Cpu,
        Err(_) => false,
    }
}

fn refresh_ui_assets(g: &mut WebRuntime) {
    let vfs = g.state.vfs.clone();
    if let Some(ref v) = vfs {
        let colors = VguiColors::load(v);
        g.vgui_palette = VguiPalette::from(colors);
        apply_vgui2_theme(&g.egui_ctx, g.vgui_palette);
        install_scheme_fonts_into_egui(&g.egui_ctx, v, &g.state.vgui_rt.scheme_fonts);
        g.bg_texture =
            load_menu_background_hd(v, g.state.cvars.get_str("hd_background").trim() == "1")
                .ok()
                .map(|img| {
                    let color_image = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width as usize, img.height as usize],
                        &img.rgba,
                    );
                    g.egui_ctx.load_texture(
                        "cs16_menu_background",
                        color_image,
                        egui::TextureOptions::LINEAR,
                    )
                });
        g.hud_sprites = Some(HudSprites::load(&g.egui_ctx, v));
        g.vgui_bank = Some(VguiAssetBank::load(&g.egui_ctx, Some(v)));
        g.state.menu_ui.clear_texture_caches();
    }
}

/// Registers the `window.cs16Web` API for `web/app.js`.
pub fn install() {
    let Some(window) = web_sys::window() else {
        return;
    };
    let rt = Rc::new(RefCell::new(WebRuntime::new()));
    let api = Object::new();

    // init(canvas, forceWebGl2?) -> Promise<void>
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(JsValue, JsValue) -> JsValue> =
            Closure::new(move |canvas_val: JsValue, force_webgl2_val: JsValue| {
                let rt_inner = Rc::clone(&rt_c);
                let force_webgl2 = force_webgl2_val.as_bool().unwrap_or(false);
                let promise = future_to_promise(async move {
                    let canvas: HtmlCanvasElement = canvas_val
                        .dyn_into()
                        .map_err(|_| JsValue::from_str("expected HTMLCanvasElement"))?;
                    let width = canvas.width().max(1);
                    let height = canvas.height().max(1);

                    // Stage 1: probe WebGPU hardware support WITHOUT touching `<canvas>`.
                    // In `wgpu 30`, `Backends::BROWSER_WEBGPU | Backends::GL` selects WebGPU as
                    // soon as `navigator.gpu` exists and immediately calls `getContext("webgpu")`
                    // on `<canvas>`, permanently preventing WebGL2 fallback if WebGPU has no
                    // hardware adapter.
                    let use_webgpu = if force_webgl2 {
                        false
                    } else {
                        probe_webgpu_hardware_adapter().await
                    };

                    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                    desc.backends = if use_webgpu {
                        wgpu::Backends::BROWSER_WEBGPU
                    } else {
                        wgpu::Backends::GL
                    };
                    let instance = wgpu::Instance::new(desc);
                    let surface = instance
                        .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
                        .map_err(|e| JsValue::from_str(&format!("create_surface: {e}")))?;

                    let renderer = Renderer::new_from_surface(&instance, surface, width, height)
                        .await
                        .map_err(|e| JsValue::from_str(&e))?;
                    let mut g = rt_inner.borrow_mut();
                    g.cached_adapter = renderer.adapter_name.clone();
                    g.cached_backend = renderer.backend_name.clone();
                    g.cached_rtx_supported = renderer.rtx_supported();
                    g.cached_rtx_reason = renderer.rtx_unavailable_reason().map(str::to_string);
                    g.renderer = Some(renderer);
                    g.last_ms = None;
                    Ok(JsValue::UNDEFINED)
                });
                promise.into()
            });
        let _ = Reflect::set(&api, &JsValue::from_str("init"), &closure.into_js_value());
    }

    // rendererInfo() -> String
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> String> = Closure::new(move || {
            let g = rt_c.borrow();
            match &g.renderer {
                Some(r) => format!("{} ({})", r.backend_name, r.adapter_name),
                None => "uninitialized".to_string(),
            }
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("rendererInfo"),
            &closure.into_js_value(),
        );
    }

    // perfStats() -> { fps, frameMs, stepMs, uiMs, renderMs, localTicks, backend, adapter }
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> JsValue> = Closure::new(move || {
            let g = rt_c.borrow();
            let snap = g.perf.snapshot();
            let obj = Object::new();
            set_prop(
                &obj,
                "fps",
                JsValue::from_f64((snap.fps * 10.0).round() / 10.0),
            );
            set_prop(
                &obj,
                "frameMs",
                JsValue::from_f64((snap.frame_ms * 100.0).round() / 100.0),
            );
            set_prop(
                &obj,
                "stepMs",
                JsValue::from_f64((snap.step_ms * 100.0).round() / 100.0),
            );
            set_prop(
                &obj,
                "uiMs",
                JsValue::from_f64((snap.ui_ms * 100.0).round() / 100.0),
            );
            set_prop(
                &obj,
                "renderMs",
                JsValue::from_f64((snap.render_ms * 100.0).round() / 100.0),
            );
            set_prop(
                &obj,
                "localTicks",
                JsValue::from_f64(f64::from(snap.local_ticks)),
            );
            let backend = if g.renderer.is_some() {
                g.cached_backend.as_str()
            } else {
                "uninitialized"
            };
            let adapter = if g.renderer.is_some() {
                g.cached_adapter.as_str()
            } else {
                "none"
            };
            set_prop(&obj, "backend", JsValue::from_str(backend));
            set_prop(&obj, "adapter", JsValue::from_str(adapter));
            obj.into()
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("perfStats"),
            &closure.into_js_value(),
        );
    }

    // mountFile(path, bytes)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String, Uint8Array)> =
            Closure::new(move |path: String, bytes: Uint8Array| {
                rt_c.borrow_mut().state.mount_file(path, bytes.to_vec());
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("mountFile"),
            &closure.into_js_value(),
        );
    }

    // mountZip(bytes) -> number
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(Uint8Array) -> Result<u32, JsValue>> =
            Closure::new(move |bytes: Uint8Array| {
                let count = rt_c
                    .borrow_mut()
                    .state
                    .mount_zip(&bytes.to_vec())
                    .map_err(|e| JsValue::from_str(&e))?;
                Ok(count as u32)
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("mountZip"),
            &closure.into_js_value(),
        );
    }

    // finishMount()
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut()> = Closure::new(move || {
            let mut g = rt_c.borrow_mut();
            g.state.finish_mount();
            refresh_ui_assets(&mut g);
            g.last_ms = None;
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("finishMount"),
            &closure.into_js_value(),
        );
    }

    // mountInstantDemo() -> { files: number, bytes: number, map: string }
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> JsValue> = Closure::new(move || {
            let mut g = rt_c.borrow_mut();
            let (files, bytes) = g.state.mount_instant_demo();
            refresh_ui_assets(&mut g);
            g.last_ms = None;
            let res = Object::new();
            set_prop(&res, "files", JsValue::from_f64(files as f64));
            set_prop(&res, "bytes", JsValue::from_f64(bytes as f64));
            set_prop(
                &res,
                "map",
                JsValue::from_str(cs_assets::demo_pack::DEMO_MAP_NAME),
            );
            res.into()
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("mountInstantDemo"),
            &closure.into_js_value(),
        );
    }

    // startInstantDemo(bots) -> { ok: boolean, files: number, bytes: number, map: string, error?: string }
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(u32) -> JsValue> = Closure::new(move |bots: u32| {
            let mut g = rt_c.borrow_mut();
            let res = Object::new();
            match g.state.start_instant_demo(bots) {
                Ok((files, bytes)) => {
                    refresh_ui_assets(&mut g);
                    g.last_ms = None;
                    set_prop(&res, "ok", JsValue::from_bool(true));
                    set_prop(&res, "files", JsValue::from_f64(files as f64));
                    set_prop(&res, "bytes", JsValue::from_f64(bytes as f64));
                    set_prop(
                        &res,
                        "map",
                        JsValue::from_str(cs_assets::demo_pack::DEMO_MAP_NAME),
                    );
                }
                Err(err) => {
                    web_sys::console::error_1(&JsValue::from_str(&format!(
                        "startInstantDemo failed: {err}"
                    )));
                    set_prop(&res, "ok", JsValue::from_bool(false));
                    set_prop(&res, "error", JsValue::from_str(&err));
                }
            }
            res.into()
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("startInstantDemo"),
            &closure.into_js_value(),
        );
    }

    // listMaps() -> Array<String>
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> Array> = Closure::new(move || {
            let maps = rt_c.borrow().state.list_maps();
            let arr = Array::new();
            for m in maps {
                arr.push(&JsValue::from_str(&m));
            }
            arr
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("listMaps"),
            &closure.into_js_value(),
        );
    }

    // readFile(path) -> Uint8Array | undefined
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String) -> JsValue> =
            Closure::new(
                move |path: String| match rt_c.borrow().state.read_file(&path) {
                    Some(bytes) => Uint8Array::from(bytes.as_slice()).into(),
                    None => JsValue::UNDEFINED,
                },
            );
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("readFile"),
            &closure.into_js_value(),
        );
    }

    // startLocal(map, bots)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String, u32)> =
            Closure::new(move |map: String, bots: u32| {
                let mut g = rt_c.borrow_mut();
                if let Err(err) = g.state.start_local(&map, bots) {
                    web_sys::console::error_1(&JsValue::from_str(&format!(
                        "startLocal failed: {err}"
                    )));
                } else {
                    g.last_ms = None;
                }
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("startLocal"),
            &closure.into_js_value(),
        );
    }

    // startP2pHost(map, bots, maxPlayers) -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String, u32, u8) -> bool> =
            Closure::new(move |map: String, bots: u32, max_players: u8| {
                let mut g = rt_c.borrow_mut();
                match g.state.start_p2p_host(&map, bots, max_players) {
                    Ok(()) => {
                        g.last_ms = None;
                        true
                    }
                    Err(err) => {
                        web_sys::console::error_1(&JsValue::from_str(&format!(
                            "startP2pHost failed: {err}"
                        )));
                        false
                    }
                }
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("startP2pHost"),
            &closure.into_js_value(),
        );
    }

    // pushP2pPacket(peerId, Uint8Array) -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(u32, Uint8Array) -> bool> =
            Closure::new(move |peer_id: u32, bytes: Uint8Array| {
                rt_c.borrow_mut()
                    .state
                    .push_p2p_packet(peer_id, bytes.to_vec())
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("pushP2pPacket"),
            &closure.into_js_value(),
        );
    }

    // drainP2pPackets() -> Array<{ peerId: number, data: Uint8Array }>
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> Array> = Closure::new(move || {
            let pkts = rt_c.borrow_mut().state.drain_p2p_packets();
            let arr = Array::new();
            for (peer_id, bytes) in pkts {
                let item = Object::new();
                set_prop(&item, "peerId", JsValue::from_f64(f64::from(peer_id)));
                set_prop(&item, "data", Uint8Array::from(bytes.as_slice()).into());
                arr.push(&item);
            }
            arr
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("drainP2pPackets"),
            &closure.into_js_value(),
        );
    }

    // connectRemote()
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut()> = Closure::new(move || {
            let _ = rt_c.borrow_mut().state.connect_remote();
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("connectRemote"),
            &closure.into_js_value(),
        );
    }

    // disconnect()
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut()> = Closure::new(move || {
            rt_c.borrow_mut().state.disconnect();
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("disconnect"),
            &closure.into_js_value(),
        );
    }

    // pushNetPacket(Uint8Array)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(Uint8Array)> = Closure::new(move |bytes: Uint8Array| {
            rt_c.borrow_mut().state.push_net_packet(bytes.to_vec());
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("pushNetPacket"),
            &closure.into_js_value(),
        );
    }

    // takeNetPackets() -> Array<Uint8Array>
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> Array> = Closure::new(move || {
            let pkts = rt_c.borrow_mut().state.take_net_packets();
            let arr = Array::new();
            for p in pkts {
                arr.push(&Uint8Array::from(p.as_slice()));
            }
            arr
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("takeNetPackets"),
            &closure.into_js_value(),
        );
    }

    // takePendingConnect() -> string | undefined
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> JsValue> =
            Closure::new(
                move || match rt_c.borrow_mut().state.take_pending_remote_connect() {
                    Some(addr) => JsValue::from_str(&addr),
                    None => JsValue::UNDEFINED,
                },
            );
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("takePendingConnect"),
            &closure.into_js_value(),
        );
    }

    // takeAudioEvents() -> Array<Object>
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> Array> = Closure::new(move || {
            let evs = rt_c.borrow_mut().state.take_audio_events();
            let arr = Array::new();
            for ev in evs {
                arr.push(&audio_event_to_js(ev));
            }
            arr
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("takeAudioEvents"),
            &closure.into_js_value(),
        );
    }

    // unlockAudio()
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut()> = Closure::new(move || {
            rt_c.borrow_mut().state.unlock_audio();
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("unlockAudio"),
            &closure.into_js_value(),
        );
    }

    // pushVoiceMicPcm(samples: Float32Array, sampleRate: number)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(Float32Array, f64)> =
            Closure::new(move |samples: Float32Array, sample_rate: f64| {
                let pcm = samples.to_vec();
                let rate = sample_rate.round().clamp(8_000.0, 96_000.0) as u32;
                rt_c.borrow_mut().state.push_voice_mic_pcm(&pcm, rate);
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("pushVoiceMicPcm"),
            &closure.into_js_value(),
        );
    }

    // isVoiceRecording() -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> bool> =
            Closure::new(move || rt_c.borrow().state.wants_voice_capture());
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("isVoiceRecording"),
            &closure.into_js_value(),
        );
    }

    // wantsMouseCapture() -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> bool> =
            Closure::new(move || rt_c.borrow().state.wants_mouse_capture());
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("wantsMouseCapture"),
            &closure.into_js_value(),
        );
    }

    // anyModalOpen() -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> bool> =
            Closure::new(move || rt_c.borrow().state.any_modal_open());
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("anyModalOpen"),
            &closure.into_js_value(),
        );
    }

    // onPointerLockLost()
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut()> = Closure::new(move || {
            rt_c.borrow_mut().state.on_pointer_lock_lost();
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onPointerLockLost"),
            &closure.into_js_value(),
        );
    }

    // onBlur()
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut()> = Closure::new(move || {
            rt_c.borrow_mut().state.on_blur();
        });
        let _ = Reflect::set(&api, &JsValue::from_str("onBlur"), &closure.into_js_value());
    }

    // onKey(code, pressed, repeat?, key?, ctrl?, shift?, alt?, meta?) -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: OnKeyClosure = Closure::new(
            move |code: String,
                  pressed: bool,
                  repeat_v: JsValue,
                  key_v: JsValue,
                  ctrl_v: JsValue,
                  shift_v: JsValue,
                  alt_v: JsValue,
                  meta_v: JsValue| {
                let repeat = repeat_v.as_bool().unwrap_or(false);
                let key = key_v.as_string().unwrap_or_default();
                let ctrl = ctrl_v.as_bool().unwrap_or(false);
                let shift = shift_v.as_bool().unwrap_or(false);
                let alt = alt_v.as_bool().unwrap_or(false);
                let meta = meta_v.as_bool().unwrap_or(false);
                rt_c.borrow_mut()
                    .state
                    .on_key_event(&code, &key, pressed, repeat, ctrl, shift, alt, meta)
            },
        );
        let _ = Reflect::set(&api, &JsValue::from_str("onKey"), &closure.into_js_value());
    }

    // onMouseMove(dx, dy)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(f64, f64)> = Closure::new(move |dx: f64, dy: f64| {
            rt_c.borrow_mut()
                .state
                .on_mouse_move_event(dx as f32, dy as f32);
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onMouseMove"),
            &closure.into_js_value(),
        );
    }

    // onMouseButton(button, pressed)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(u32, bool)> =
            Closure::new(move |button: u32, pressed: bool| {
                rt_c.borrow_mut()
                    .state
                    .on_mouse_button_event(button, pressed);
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onMouseButton"),
            &closure.into_js_value(),
        );
    }

    // onMouseWheel(delta_y, delta_mode)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(f64, u32)> =
            Closure::new(move |delta_y: f64, delta_mode: u32| {
                rt_c.borrow_mut()
                    .state
                    .on_mouse_wheel_event(delta_y as f32, delta_mode);
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onMouseWheel"),
            &closure.into_js_value(),
        );
    }

    // onUiPointerMove(x, y)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(f64, f64)> = Closure::new(move |x: f64, y: f64| {
            rt_c.borrow_mut()
                .state
                .on_ui_pointer_move(x as f32, y as f32);
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onUiPointerMove"),
            &closure.into_js_value(),
        );
    }

    // onUiPointerButton(x, y, button, pressed, ctrl, shift, alt, meta)
    {
        let rt_c = Rc::clone(&rt);
        let closure: OnUiPointerButtonClosure = Closure::new(
            move |x: f64,
                  y: f64,
                  button: u32,
                  pressed: bool,
                  ctrl: bool,
                  shift: bool,
                  alt: bool,
                  meta: bool| {
                rt_c.borrow_mut().state.on_ui_pointer_button(
                    x as f32, y as f32, button, pressed, ctrl, shift, alt, meta,
                );
            },
        );
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onUiPointerButton"),
            &closure.into_js_value(),
        );
    }

    // onUiPointerGone()
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut()> = Closure::new(move || {
            rt_c.borrow_mut().state.on_ui_pointer_gone();
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onUiPointerGone"),
            &closure.into_js_value(),
        );
    }

    // onUiWheel(dx, dy, delta_mode, ctrl, shift, alt, meta)
    {
        let rt_c = Rc::clone(&rt);
        let closure: OnUiWheelClosure = Closure::new(
            move |dx: f64,
                  dy: f64,
                  delta_mode: u32,
                  ctrl: bool,
                  shift: bool,
                  alt: bool,
                  meta: bool| {
                rt_c.borrow_mut()
                    .state
                    .on_ui_wheel(dx as f32, dy as f32, delta_mode, ctrl, shift, alt, meta);
            },
        );
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onUiWheel"),
            &closure.into_js_value(),
        );
    }

    // onUiText(text)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String)> = Closure::new(move |text: String| {
            rt_c.borrow_mut().state.on_ui_text(&text);
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onUiText"),
            &closure.into_js_value(),
        );
    }

    // onUiPaste(text)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String)> = Closure::new(move |text: String| {
            rt_c.borrow_mut().state.on_ui_paste(&text);
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onUiPaste"),
            &closure.into_js_value(),
        );
    }

    // onGamepad(lx, ly, rx, ry, mask)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(f64, f64, f64, f64, u32)> =
            Closure::new(move |lx: f64, ly: f64, rx: f64, ry: f64, mask: u32| {
                rt_c.borrow_mut()
                    .state
                    .input
                    .on_gamepad(lx as f32, ly as f32, rx as f32, ry as f32, mask);
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onGamepad"),
            &closure.into_js_value(),
        );
    }

    // onTouch(lx, ly, dx, dy, mask)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(f64, f64, f64, f64, u32)> =
            Closure::new(move |lx: f64, ly: f64, dx: f64, dy: f64, mask: u32| {
                let mut g = rt_c.borrow_mut();
                let sens = g.state.cvars.get_f32("sensitivity").clamp(0.1, 20.0)
                    * g.state.mouse_sens_scale;
                let mut cam = g.state.camera.clone();
                g.state.input.on_touch(
                    &mut cam, lx as f32, ly as f32, dx as f32, dy as f32, mask, sens,
                );
                g.state.camera = cam;
            });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("onTouch"),
            &closure.into_js_value(),
        );
    }

    // resize(w, h)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(u32, u32)> = Closure::new(move |w: u32, h: u32| {
            if w == 0 || h == 0 {
                return;
            }
            if let Some(renderer) = &mut rt_c.borrow_mut().renderer {
                if renderer.config.width == w && renderer.config.height == h {
                    return;
                }
                renderer.resize(w, h);
            }
        });
        let _ = Reflect::set(&api, &JsValue::from_str("resize"), &closure.into_js_value());
    }

    // execConsole(line)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String)> = Closure::new(move |line: String| {
            rt_c.borrow_mut().state.exec_console(&line);
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("execConsole"),
            &closure.into_js_value(),
        );
    }

    // execCommand(cmd) & exec_command(cmd)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String)> = Closure::new(move |cmd: String| {
            rt_c.borrow_mut().state.exec_command(&cmd);
        });
        let js_fn = closure.into_js_value();
        let _ = Reflect::set(&api, &JsValue::from_str("execCommand"), &js_fn);
        let _ = Reflect::set(&api, &JsValue::from_str("exec_command"), &js_fn);
    }

    // reloadPythonPlugin(name, code) & reload_python_plugin(name, code) -> Result<String, JsValue>
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String, String) -> Result<String, JsValue>> =
            Closure::new(move |name: String, code: String| {
                let mut g = rt_c.borrow_mut();
                let t0 = g.clock.now();
                let res = g.state.reload_python_plugin_report(&name, &code);
                let elapsed_ms = ((g.clock.now() - t0) * 1000.0).max(0.0);
                match res {
                    Ok((mut report, queued)) => {
                        report.load_ms = elapsed_ms;
                        Ok(report.to_json(queued))
                    }
                    Err(err) => Err(JsValue::from_str(&err)),
                }
            });
        let js_fn = closure.into_js_value();
        let _ = Reflect::set(&api, &JsValue::from_str("reloadPythonPlugin"), &js_fn);
        let _ = Reflect::set(&api, &JsValue::from_str("reload_python_plugin"), &js_fn);
    }

    // unloadPythonPlugin(name) & unload_python_plugin(name) -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(String) -> bool> =
            Closure::new(move |name: String| rt_c.borrow_mut().state.unload_python_plugin(&name));
        let js_fn = closure.into_js_value();
        let _ = Reflect::set(&api, &JsValue::from_str("unloadPythonPlugin"), &js_fn);
        let _ = Reflect::set(&api, &JsValue::from_str("unload_python_plugin"), &js_fn);
    }

    // modResmonJson() & mod_resmon_json() -> String
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> String> =
            Closure::new(move || rt_c.borrow().state.mod_resmon_json());
        let js_fn = closure.into_js_value();
        let _ = Reflect::set(&api, &JsValue::from_str("modResmonJson"), &js_fn);
        let _ = Reflect::set(&api, &JsValue::from_str("mod_resmon_json"), &js_fn);
    }

    // drainModLogsJson() & drain_mod_logs_json() -> String
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> String> =
            Closure::new(move || rt_c.borrow_mut().state.drain_mod_logs_json());
        let js_fn = closure.into_js_value();
        let _ = Reflect::set(&api, &JsValue::from_str("drainModLogsJson"), &js_fn);
        let _ = Reflect::set(&api, &JsValue::from_str("drain_mod_logs_json"), &js_fn);
    }

    // isSessionActive() -> bool
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut() -> bool> =
            Closure::new(move || rt_c.borrow().state.is_session_active());
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("isSessionActive"),
            &closure.into_js_value(),
        );
    }

    // stepAndRender(now_ms)
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(f64)> = Closure::new(move |now_ms: f64| {
            step_and_render(&rt_c, now_ms);
        });
        let _ = Reflect::set(
            &api,
            &JsValue::from_str("stepAndRender"),
            &closure.into_js_value(),
        );
    }

    let _ = Reflect::set(&window, &JsValue::from_str("cs16Web"), &api);
}

fn step_and_render(rt_cell: &Rc<RefCell<WebRuntime>>, now_ms: f64) {
    let mut g = rt_cell.borrow_mut();
    let sample_ms = if now_ms.is_finite() && now_ms > 0.0 {
        now_ms
    } else {
        g.clock.now() * 1000.0
    };
    let raw_frame_ms = match g.last_ms {
        Some(prev) if sample_ms > prev => (sample_ms - prev).clamp(0.1, 5000.0),
        _ => 16.67,
    };
    let dt = (raw_frame_ms / 1000.0).clamp(0.0, 0.1);
    g.last_ms = Some(sample_ms);

    let t_step0 = g.clock.now();
    let out = g.state.step(dt);

    if g.state.hd_models_dirty {
        g.state.hd_models_dirty = false;
        if let Some(r) = &mut g.renderer {
            r.clear_model_caches();
        }
    }

    let mut loaded_new_map = false;
    match out.map_sync {
        MapSyncAction::None => {}
        MapSyncAction::Unload => {
            if let Some(r) = &mut g.renderer {
                r.unload_map();
                r.clear_model_caches();
            }
        }
        MapSyncAction::Load(map_name) => {
            loaded_new_map = true;
            g.state.mark_map_loaded(&map_name);
            let vfs_opt = g.state.vfs.clone();
            let cached_bsp = g.state.loaded_bsp().cloned();
            if let Some(vfs) = vfs_opt
                && let Some(bsp) =
                    cached_bsp.or_else(|| BspMap::load(&vfs, &map_name).ok().map(Arc::new))
            {
                let sky = SkyboxTextures::load(&vfs, &bsp.skyname);
                if g.hud_sprites.is_none() {
                    g.hud_sprites = Some(HudSprites::load(&g.egui_ctx, &vfs));
                }
                if let Some(r) = &mut g.renderer {
                    r.clear_model_caches();
                    r.load_map(&bsp, &sky);
                    r.set_detail_textures(&cs_assets::detail::load_detail_textures(
                        &vfs, &map_name,
                    ));
                    let _ = r.prewarm_default_combat_assets(&vfs);
                }
            }
        }
    }

    if let (Some(reg), Some(r)) = (out.new_registry, &mut g.renderer) {
        r.set_model_registry(reg);
    }

    let t_ui0 = g.clock.now();
    let step_ms = ((t_ui0 - t_step0) * 1000.0).max(0.0);

    let width = g.renderer.as_ref().map_or(1280, |r| r.config.width.max(1)) as f32;
    let height = g.renderer.as_ref().map_or(720, |r| r.config.height.max(1)) as f32;

    // Build `egui::RawInput` from DOM pointer/wheel/key/text bridge locked to `pixels_per_point = 1.0`.
    g.egui_ctx.set_zoom_factor(1.0);
    g.egui_ctx.set_pixels_per_point(1.0);
    let raw_input = g
        .state
        .take_egui_raw_input(width, height, sample_ms / 1000.0, dt as f32);
    let view_ref = out.view.as_ref();
    let mut inset_request: Option<InsetRequest> = None;
    let mut inset_tex: Option<egui::TextureId> = None;
    if let Some(plan) = view_ref.and_then(|v| g.state.plan_spectator_inset(v, width, height))
        && let Some(req) = plan.request
        && let Some(r) = g.renderer.as_mut()
        && let Some(tex) = r.ensure_inset_target(req.width, req.height)
    {
        inset_tex = Some(tex);
        inset_request = Some(req);
    }
    g.state.inset_texture_id = inset_tex;
    let client_pal = g.vgui_bank.as_ref().map_or_else(
        || ClientPalette::from(cs_assets::scheme::ClientVguiColors::default()),
        |b| b.client_palette,
    );
    let gi = &mut *g;
    let ui_ctx = WebUiRenderCtx {
        hud_sprites: gi.hud_sprites.as_ref(),
        bg_texture: gi.bg_texture.as_ref(),
        steam_icon: gi.vgui_bank.as_ref().and_then(|b| b.steam_icon.as_ref()),
        client_palette: client_pal,
        vgui_palette: gi.vgui_palette,
        view: view_ref,
        gpu_adapter: gi.cached_adapter.as_str(),
        gpu_backend: gi.cached_backend.as_str(),
        rtx_supported: gi.cached_rtx_supported,
        rtx_unavailable_reason: gi.cached_rtx_reason.as_deref(),
    };
    let full_output = gi.egui_ctx.run_ui(raw_input, |ui| {
        gi.state.draw_ui(ui.ctx(), &ui_ctx);
    });
    gi.state.inset_texture_id = None;
    let paint_jobs = g
        .egui_ctx
        .tessellate(full_output.shapes, full_output.pixels_per_point);

    let t_render0 = g.clock.now();
    let ui_ms = ((t_render0 - t_ui0) * 1000.0).max(0.0);

    let time_sec = (sample_ms / 1000.0) as f32;
    let map_wave = g.renderer.as_ref().map_or(0.0, Renderer::map_wave_height);
    let mut plan = {
        let WebRuntime {
            state,
            fog_sync,
            movevars_cvar_sync,
            ..
        } = &mut *g;
        build_web_render_frame(
            state,
            out.view,
            fog_sync,
            movevars_cvar_sync,
            time_sec,
            map_wave,
        )
    };
    let scene = plan.scene.take();
    let settings = plan.render_settings();

    {
        let WebRuntime {
            state, renderer, ..
        } = &mut *g;
        if let Some(r) = renderer
            && r.config.width > 0
            && r.config.height > 0
        {
            r.set_z_far(plan.z_far);
            r.set_detail_textures_enabled(
                state.cvars.get_bool("r_detailtextures")
                    && state.cvars.get_bool("r_detailtexturessupported"),
            );
            if let Some((sky_vec, sky_color)) = plan.movevars_sky {
                r.set_sky_lighting(sky_vec, sky_color);
            }
            r.set_glow_shell_freq(state.cvars.get_f32("r_glowshellfreq"));
            r.set_gl_alphamin(state.cvars.get_f32("gl_alphamin"));
            let _ = state.with_custom_sprays(|sprays| {
                if !sprays.is_empty() {
                    r.decals.sync_custom_spray_wads(sprays);
                }
            });
            r.sync_modern_graphics(&state.cvars);
            r.set_entity_scene(scene);
            r.set_screen_fade(
                cs_client::view_effects::evaluate_screen_fade(
                    state.screen_fade().as_ref(),
                    state.session_time(),
                )
                .map(|e| cs_client::render::screen_fade::ScreenFadeDraw {
                    rgba: e.rgba,
                    modulate: e.modulate,
                }),
            );
            let dynamic = plan.scene_dynamic_data(state.vfs.as_ref(), inset_request);
            r.decals.set_local_spray_player(plan.local_spray_player);
            if let Some(stats) = r.render_frame(
                &plan.camera,
                &settings,
                &dynamic,
                full_output.textures_delta,
                &paint_jobs,
                full_output.pixels_per_point,
                None,
            ) {
                state.last_render_stats = stats;
            }
        }
    }

    let t_end = g.clock.now();
    let render_ms = ((t_end - t_render0) * 1000.0).max(0.0);
    g.perf
        .record_frame(raw_frame_ms, step_ms, ui_ms, render_ms, out.local_ticks);
    if loaded_new_map {
        // Avoid feeding synchronous map-load wall time as a huge `dt` spike into the next frame.
        g.last_ms = None;
    }
}

fn set_prop(obj: &Object, key: &str, val: JsValue) {
    let _ = Reflect::set(obj, &JsValue::from_str(key), &val);
}

fn audio_event_to_js(ev: WebAudioEvent) -> JsValue {
    let obj = Object::new();
    match ev {
        WebAudioEvent::Play2d {
            path,
            volume,
            pitch,
            entity,
            channel,
            loop_start_sec,
            loop_end_sec,
            delay_sec,
        } => {
            set_prop(&obj, "kind", JsValue::from_str("play_2d"));
            set_prop(&obj, "path", JsValue::from_str(&path));
            set_prop(&obj, "volume", JsValue::from_f64(f64::from(volume)));
            set_prop(&obj, "pitch", JsValue::from_f64(f64::from(pitch)));
            set_prop(&obj, "entity", JsValue::from_f64(f64::from(entity)));
            set_prop(&obj, "channel", JsValue::from_f64(f64::from(channel)));
            set_prop(&obj, "delay_sec", JsValue::from_f64(f64::from(delay_sec)));
            if let Some(s) = loop_start_sec {
                set_prop(&obj, "loop_start_sec", JsValue::from_f64(s));
            }
            if let Some(e) = loop_end_sec {
                set_prop(&obj, "loop_end_sec", JsValue::from_f64(e));
            }
        }
        WebAudioEvent::Play3d {
            path,
            volume,
            pitch,
            attenuation,
            pos,
            listener,
            right,
            occluded,
            entity,
            channel,
            is_static,
            loop_start_sec,
            loop_end_sec,
            delay_sec,
        } => {
            set_prop(&obj, "kind", JsValue::from_str("play_3d"));
            set_prop(&obj, "path", JsValue::from_str(&path));
            set_prop(&obj, "volume", JsValue::from_f64(f64::from(volume)));
            set_prop(&obj, "pitch", JsValue::from_f64(f64::from(pitch)));
            set_prop(
                &obj,
                "attenuation",
                JsValue::from_f64(f64::from(attenuation)),
            );
            set_prop(&obj, "pos", vec3_arr(pos).into());
            set_prop(&obj, "listener", vec3_arr(listener).into());
            set_prop(&obj, "right", vec3_arr(right).into());
            set_prop(&obj, "occluded", JsValue::from_bool(occluded));
            set_prop(&obj, "entity", JsValue::from_f64(f64::from(entity)));
            set_prop(&obj, "channel", JsValue::from_f64(f64::from(channel)));
            set_prop(&obj, "is_static", JsValue::from_bool(is_static));
            set_prop(&obj, "delay_sec", JsValue::from_f64(f64::from(delay_sec)));
            if let Some(s) = loop_start_sec {
                set_prop(&obj, "loop_start_sec", JsValue::from_f64(s));
            }
            if let Some(e) = loop_end_sec {
                set_prop(&obj, "loop_end_sec", JsValue::from_f64(e));
            }
        }
        WebAudioEvent::UpdateChannel {
            entity,
            channel,
            volume,
            pitch,
            pos,
            pan,
            occluded,
        } => {
            set_prop(&obj, "kind", JsValue::from_str("update_channel"));
            set_prop(&obj, "entity", JsValue::from_f64(f64::from(entity)));
            set_prop(&obj, "channel", JsValue::from_f64(f64::from(channel)));
            if let Some(v) = volume {
                set_prop(&obj, "volume", JsValue::from_f64(f64::from(v)));
            }
            if let Some(p) = pitch {
                set_prop(&obj, "pitch", JsValue::from_f64(f64::from(p)));
            }
            if let Some(p) = pos {
                set_prop(&obj, "pos", vec3_arr(p).into());
            }
            if let Some(p) = pan {
                set_prop(&obj, "pan", JsValue::from_f64(f64::from(p)));
            }
            if let Some(occ) = occluded {
                set_prop(&obj, "occluded", JsValue::from_bool(occ));
            }
        }
        WebAudioEvent::StopChannel { entity, channel } => {
            set_prop(&obj, "kind", JsValue::from_str("stop_channel"));
            set_prop(&obj, "entity", JsValue::from_f64(f64::from(entity)));
            set_prop(&obj, "channel", JsValue::from_f64(f64::from(channel)));
        }
        WebAudioEvent::StopAll => {
            set_prop(&obj, "kind", JsValue::from_str("stop_all"));
        }
        WebAudioEvent::SetRoomType(rt) => {
            set_prop(&obj, "kind", JsValue::from_str("set_room_type"));
            set_prop(&obj, "room_type", JsValue::from_f64(f64::from(rt)));
        }
        WebAudioEvent::SetRoomIr {
            room_type,
            sample_rate,
            left,
            right,
        } => {
            set_prop(&obj, "kind", JsValue::from_str("set_room_ir"));
            set_prop(&obj, "room_type", JsValue::from_f64(f64::from(room_type)));
            set_prop(
                &obj,
                "sample_rate",
                JsValue::from_f64(f64::from(sample_rate)),
            );
            set_prop(&obj, "left", Float32Array::from(left.as_slice()).into());
            set_prop(&obj, "right", Float32Array::from(right.as_slice()).into());
        }
        WebAudioEvent::SetUnderwater(underwater) => {
            set_prop(&obj, "kind", JsValue::from_str("set_underwater"));
            set_prop(&obj, "underwater", JsValue::from_bool(underwater));
        }
        WebAudioEvent::SetFade { gain } => {
            set_prop(&obj, "kind", JsValue::from_str("set_fade"));
            set_prop(&obj, "gain", JsValue::from_f64(f64::from(gain)));
        }
        WebAudioEvent::PlayMusic {
            path,
            looping,
            volume,
        } => {
            set_prop(&obj, "kind", JsValue::from_str("play_music"));
            set_prop(&obj, "path", JsValue::from_str(&path));
            set_prop(&obj, "looping", JsValue::from_bool(looping));
            set_prop(&obj, "volume", JsValue::from_f64(f64::from(volume)));
        }
        WebAudioEvent::SetMusicVolume(vol) => {
            set_prop(&obj, "kind", JsValue::from_str("set_music_volume"));
            set_prop(&obj, "volume", JsValue::from_f64(f64::from(vol)));
        }
        WebAudioEvent::PauseMusic => {
            set_prop(&obj, "kind", JsValue::from_str("pause_music"));
        }
        WebAudioEvent::ResumeMusic => {
            set_prop(&obj, "kind", JsValue::from_str("resume_music"));
        }
        WebAudioEvent::StopMusic => {
            set_prop(&obj, "kind", JsValue::from_str("stop_music"));
        }
        WebAudioEvent::VoicePcm {
            speaker,
            sample_rate,
            samples,
            volume,
        } => {
            set_prop(&obj, "kind", JsValue::from_str("voice_pcm"));
            set_prop(&obj, "speaker", JsValue::from_f64(f64::from(speaker)));
            set_prop(
                &obj,
                "sample_rate",
                JsValue::from_f64(f64::from(sample_rate)),
            );
            set_prop(&obj, "volume", JsValue::from_f64(f64::from(volume)));
            let f32arr = Float32Array::from(samples.as_slice());
            set_prop(&obj, "samples", f32arr.into());
        }
        WebAudioEvent::SetVoiceCapture(active) => {
            set_prop(&obj, "kind", JsValue::from_str("set_voice_capture"));
            set_prop(&obj, "active", JsValue::from_bool(active));
        }
    }
    obj.into()
}

fn vec3_arr(v: [f32; 3]) -> Array {
    let arr = Array::new();
    arr.push(&JsValue::from_f64(f64::from(v[0])));
    arr.push(&JsValue::from_f64(f64::from(v[1])));
    arr.push(&JsValue::from_f64(f64::from(v[2])));
    arr
}
