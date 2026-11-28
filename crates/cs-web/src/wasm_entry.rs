//! `wasm32-unknown-unknown` browser entrypoint attaching `window.cs16Web` without `#[wasm_bindgen]`
//! proc-macros so the entire crate builds under `#![forbid(unsafe_code)]`.

use std::cell::RefCell;
use std::rc::Rc;

use cs_assets::bsp::BspMap;
use cs_assets::scheme::{SkyboxTextures, VguiColors, load_menu_background_hd};
use cs_client::render::lighting::{GpuLightsUniform, TextureFilterMode};
use cs_client::render::mdl_renderer::{StudioInstance, viewmodel_transform_with_angles};
use cs_client::render::{InsetRequest, RenderSettings, Renderer, SceneDynamicData};
use cs_client::ui::hud::HudSprites;
use cs_client::ui::vgui_assets::{ClientPalette, VguiAssetBank};
use cs_client::ui::vgui_theme::{VguiPalette, apply_vgui2_theme};
use cs_client::ui::vgui2::install_scheme_fonts_into_egui;
use cs_client::view_effects::{calc_view_idle, calc_viewmodel_angles};
use cs_platform::{Clock, WebClock, WebLocalStorage};
use glam::Vec3;
use js_sys::{Array, Float32Array, Object, Reflect, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::future_to_promise;
use web_sys::HtmlCanvasElement;

use crate::state::{MapSyncAction, WebAudioEvent, WebClientState, WebUiRenderCtx};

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
            fog_sync: cs_client::render::fog::FogSync::default(),
            movevars_cvar_sync: Default::default(),
        }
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

    // init(canvas) -> Promise<void>
    {
        let rt_c = Rc::clone(&rt);
        let closure: Closure<dyn FnMut(JsValue) -> JsValue> =
            Closure::new(move |canvas_val: JsValue| {
                let rt_inner = Rc::clone(&rt_c);
                let promise = future_to_promise(async move {
                    let canvas: HtmlCanvasElement = canvas_val
                        .dyn_into()
                        .map_err(|_| JsValue::from_str("expected HTMLCanvasElement"))?;
                    let width = canvas.width().max(1);
                    let height = canvas.height().max(1);

                    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                    desc.backends = wgpu::Backends::BROWSER_WEBGPU | wgpu::Backends::GL;
                    let instance = wgpu::Instance::new(desc);
                    let surface = instance
                        .create_surface(wgpu::SurfaceTarget::Canvas(canvas))
                        .map_err(|e| JsValue::from_str(&format!("create_surface: {e}")))?;

                    let renderer = Renderer::new_from_surface(&instance, surface, width, height)
                        .await
                        .map_err(|e| JsValue::from_str(&e))?;
                    rt_inner.borrow_mut().renderer = Some(renderer);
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
                if let Err(err) = rt_c.borrow_mut().state.start_local(&map, bots) {
                    web_sys::console::error_1(&JsValue::from_str(&format!(
                        "startLocal failed: {err}"
                    )));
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
                match rt_c
                    .borrow_mut()
                    .state
                    .start_p2p_host(&map, bots, max_players)
                {
                    Ok(()) => true,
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
                .egui_bridge
                .push_pointer_move(x as f32, y as f32);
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
                rt_c.borrow_mut().state.egui_bridge.push_pointer_button(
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
            rt_c.borrow_mut().state.egui_bridge.push_pointer_gone();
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
                    .egui_bridge
                    .push_wheel(dx as f32, dy as f32, delta_mode, ctrl, shift, alt, meta);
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
            rt_c.borrow_mut().state.egui_bridge.push_text(&text);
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
            rt_c.borrow_mut().state.egui_bridge.push_paste(&text);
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
            if let Some(renderer) = &mut rt_c.borrow_mut().renderer {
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
    let dt = match g.last_ms {
        Some(prev) => ((sample_ms - prev) / 1000.0).clamp(0.0, 0.1),
        None => 0.016,
    };
    g.last_ms = Some(sample_ms);

    let out = g.state.step(dt);

    if g.state.hd_models_dirty {
        g.state.hd_models_dirty = false;
        if let Some(r) = &mut g.renderer {
            r.clear_model_caches();
        }
    }

    match out.map_sync {
        MapSyncAction::None => {}
        MapSyncAction::Unload => {
            if let Some(r) = &mut g.renderer {
                r.unload_map();
                r.clear_model_caches();
            }
        }
        MapSyncAction::Load(map_name) => {
            g.state.mark_map_loaded(&map_name);
            let vfs_opt = g.state.vfs.clone();
            if let Some(vfs) = vfs_opt
                && let Ok(bsp) = BspMap::load(&vfs, &map_name)
            {
                let sky = SkyboxTextures::load(&vfs, &bsp.skyname);
                let sprites = HudSprites::load(&g.egui_ctx, &vfs);
                g.hud_sprites = Some(sprites);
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

    let width = g.renderer.as_ref().map_or(1280, |r| r.config.width.max(1)) as f32;
    let height = g.renderer.as_ref().map_or(720, |r| r.config.height.max(1)) as f32;
    let gpu_adapter = g
        .renderer
        .as_ref()
        .map_or_else(|| "WebGPU/WebGL2".to_string(), |r| r.adapter_name.clone());
    let gpu_backend = g
        .renderer
        .as_ref()
        .map_or_else(|| "Web".to_string(), |r| r.backend_name.clone());
    let rtx_supported = g.renderer.as_ref().is_some_and(Renderer::rtx_supported);
    let rtx_unavailable_reason = g
        .renderer
        .as_ref()
        .and_then(|r| r.rtx_unavailable_reason().map(str::to_string));

    // Build `egui::RawInput` from DOM pointer/wheel/key/text bridge locked to `pixels_per_point = 1.0`.
    g.egui_ctx.set_zoom_factor(1.0);
    g.egui_ctx.set_pixels_per_point(1.0);
    let raw_input =
        g.state
            .egui_bridge
            .take_raw_input(width, height, sample_ms / 1000.0, dt as f32);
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
        gpu_adapter: &gpu_adapter,
        gpu_backend: &gpu_backend,
        rtx_supported,
        rtx_unavailable_reason: rtx_unavailable_reason.as_deref(),
    };
    let full_output = gi.egui_ctx.run_ui(raw_input, |ui| {
        gi.state.draw_ui(ui.ctx(), &ui_ctx);
    });
    gi.state.inset_texture_id = None;
    let paint_jobs = g
        .egui_ctx
        .tessellate(full_output.shapes, full_output.pixels_per_point);

    let mut cam = g.state.camera.clone();
    let default_fov = g.state.cvars.get_f32("default_fov").clamp(60.0, 120.0);
    let mut fov = default_fov;
    let time_sec = (sample_ms / 1000.0) as f32;
    let sess_now = g.state.session_time() as f32;
    let mut viewmodel_inst: Option<(String, glam::Mat4, i32, i32, f32, bool)> = None;
    let mut beams = Vec::new();
    let mut points = Vec::new();
    let mut decals = Vec::new();
    let mut custom_decals = std::collections::HashMap::new();
    let mut lightstyles = [1.0f32; 64];
    let mut lights = GpuLightsUniform::default();
    let mut elights = Vec::new();
    let mut fog = None;
    let mut scene = None;

    if let Some(v) = out.view {
        let v_idlescale = g.state.cvars.get_f32("v_idlescale");
        let idle = calc_view_idle(
            time_sec,
            if v_idlescale.is_finite() {
                v_idlescale
            } else {
                0.0
            },
        );
        // Retail CS 1.6 keeps world camera Z steady (`cl_bob` applies strictly to viewmodel).
        if let Some(ang) = v.view_angles_override {
            cam.pitch_deg = ang.x.clamp(-89.0, 89.0);
            cam.yaw_deg = ang.y.rem_euclid(360.0);
            cam.roll_deg = ang.z.clamp(-90.0, 90.0);
        } else {
            cam.position += v.shake_origin;
            if g.state.third_cam.third_person {
                // `CL_CameraOffset`: behind the eye along the camera angles, looking along them.
                let (origin, angles) = g.state.third_cam.view_from_eye([
                    cam.position.x,
                    cam.position.y,
                    cam.position.z,
                ]);
                cam.position = glam::Vec3::new(origin[0], origin[1], origin[2]);
                cam.pitch_deg = angles[0].clamp(-89.0, 89.0);
                cam.yaw_deg = angles[1].rem_euclid(360.0);
            }
            cam.pitch_deg = (cam.pitch_deg + v.punch.x + idle.pitch).clamp(-89.0, 89.0);
            cam.yaw_deg = (cam.yaw_deg + v.punch.y + idle.yaw).rem_euclid(360.0);
            let death_roll = if !v.alive && v.observer_mode == 0 && v.roll_deg.abs() < 1.0 {
                80.0
            } else {
                0.0
            };
            cam.roll_deg =
                (v.punch.z + v.roll_deg + death_roll + v.shake_roll + idle.roll).clamp(-90.0, 90.0);
        }
        fov = (v.fov + v.underwater_fov_delta).clamp(10.0, 120.0);
        if let Some(vm) = v.viewmodel {
            let b = if v.bob.is_finite() { v.bob } else { 0.0 };
            let fov_z = if (fov - 90.0).abs() < 0.5 || (fov - 110.0).abs() < 0.5 {
                1.0
            } else if (fov - 100.0).abs() < 0.5 {
                2.0
            } else if (fov - 80.0).abs() < 0.5 {
                0.5
            } else {
                0.0
            };
            let (view_fwd, _, _) = cs_client::render::scene::angle_vectors(Vec3::new(
                cam.pitch_deg,
                cam.yaw_deg,
                cam.roll_deg,
            ));
            let vm_eye = cam.position
                + Vec3::new(0.0, 0.0, b - 1.0 + fov_z)
                + view_fwd * (b * 0.4)
                + v.viewmodel_lag;
            let (vm_yaw, vm_pitch, vm_roll) =
                calc_viewmodel_angles(cam.yaw_deg, cam.pitch_deg, cam.roll_deg, b, idle);
            let xf = viewmodel_transform_with_angles(
                vm_eye,
                vm_yaw,
                vm_pitch,
                vm_roll,
                Vec3::ZERO,
                vm.right_hand,
            );
            viewmodel_inst = Some((
                vm.path,
                xf,
                vm.sequence,
                vm.body,
                vm.animtime,
                vm.right_hand,
            ));
        }
        beams = v.beams;
        points = v.points;
        decals = v.decals;
        custom_decals = v.custom_decals;
        lightstyles = v.lightstyles;
        lights = v.lights;
        elights = v.elights;
        let WebRuntime {
            state, fog_sync, ..
        } = &mut *g;
        fog = fog_sync.sync(&mut state.cvars, v.fog);
        scene = Some(v.scene);
    }

    let gamma = g.state.cvars.get_f32("gamma").clamp(1.8, 3.0);
    let texgamma = g.state.cvars.get_f32("texgamma").clamp(1.8, 3.0);
    let lightgamma = g.state.cvars.get_f32("lightgamma").clamp(1.8, 3.0);
    let brightness = cs_client::world_range::effective_brightness(
        g.state.cvars.get_f32("brightness"),
        g.state.current_max_clients(),
    );
    let debug_mode =
        if g.state.cvars.get_bool("r_lightmap") || g.state.cvars.get_bool("r_lightmap_only") {
            1.0
        } else if g.state.cvars.get_bool("r_fullbright") {
            2.0
        } else {
            0.0
        };
    let base_vm_fov = g.state.cvars.get_f32("viewmodel_fov").clamp(50.0, 120.0);
    let viewmodel_fov = (base_vm_fov * (fov / default_fov.max(1.0))).clamp(10.0, 120.0);
    let movevars_world = g.state.movevars_world_range();
    {
        let WebRuntime {
            state,
            movevars_cvar_sync,
            ..
        } = &mut *g;
        movevars_cvar_sync.apply(&mut state.cvars, movevars_world);
    }
    let map_wave = g.renderer.as_ref().map_or(0.0, Renderer::map_wave_height);
    let wave_height = cs_client::world_range::effective_wave_height(
        g.state.cvars.get_f32("gl_wateramp"),
        map_wave,
        movevars_world.is_some(),
    );
    let z_far =
        cs_client::world_range::effective_z_far(movevars_world, g.state.cvars.get_f32("gl_zmax"));
    if let Some(r) = g.renderer.as_mut() {
        r.set_z_far(z_far);
    }
    let movevars_sky = g.state.movevars_sky_lighting();
    let decal_limit = g
        .state
        .cvars
        .get_i32("mp_decals")
        .min(g.state.cvars.get_i32("r_decals"))
        .max(0) as usize;
    let aspect_mode = g.state.cvars.get_str("vid_aspect_mode").to_string();
    let settings = RenderSettings {
        gamma,
        texgamma,
        lightgamma,
        brightness,
        gl_overbright: g.state.cvars.get_bool("gl_overbright"),
        direct: g.state.cvars.get_f32("direct").clamp(0.75, 1.0),
        gl_picmip: g.state.cvars.get_i32("gl_picmip").clamp(0, 4),
        gl_max_size: g.state.cvars.get_i32("gl_max_size").clamp(64, 4096) as u32,
        gl_round_down: g.state.cvars.get_i32("gl_round_down").clamp(0, 3),
        fov_deg: fov,
        viewmodel_fov,
        gl_widescreen_yfov: g.state.cvars.get_bool("gl_widescreen_yfov"),
        aspect_mode: &aspect_mode,
        texture_mode: TextureFilterMode::parse(g.state.cvars.get_str("gl_texturemode")),
        anisotropy: g.state.cvars.get_i32("gl_ansio").clamp(1, 16) as u16,
        msaa_samples: if g.state.cvars.get_i32("gl_msaa") >= 4 {
            4
        } else {
            1
        },
        software_mode: g.state.cvars.get_bool("r_software_mode"),
        r_vis: g.state.cvars.get_bool("r_vis"),
        r_decals: decal_limit,
        wave_height,
        debug_mode,
        time_sec: cs_client::render::scene::effective_render_time(
            scene.as_ref().map(|s| s.time),
            time_sec,
        ),
        fog,
    };

    let local_spray_player = g.state.local_slot().map(|s| s.saturating_add(1));
    let vm_light_rgb = g.state.sample_light_point(cam.position, &lightstyles);
    let WebRuntime {
        state, renderer, ..
    } = &mut *g;
    if let Some(r) = renderer {
        r.set_detail_textures_enabled(
            state.cvars.get_bool("r_detailtextures")
                && state.cvars.get_bool("r_detailtexturessupported"),
        );
        if let Some((sky_vec, sky_color)) = movevars_sky {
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
        let vm_ref = viewmodel_inst
            .as_ref()
            .map(
                |(path, xf, seq, body, animtime, right_hand)| StudioInstance {
                    model_path: path.as_str(),
                    transform: *xf,
                    sequence: *seq,
                    frame: 0.0,
                    animtime: *animtime,
                    framerate: 1.0,
                    now: sess_now,
                    body: *body,
                    light_rgb: vm_light_rgb,
                    flip_winding: *right_hand,
                    attached_model: None,
                    ..StudioInstance::default()
                },
            );
        let dynamic = SceneDynamicData {
            vfs: state.vfs.as_ref(),
            viewmodel: vm_ref,
            beams: &beams,
            points: &points,
            decals: &decals,
            custom_decals: Some(&custom_decals),
            lightstyles: &lightstyles,
            lights,
            elights: &elights,
            inset: inset_request,
        };
        r.decals.set_local_spray_player(local_spray_player);
        if let Some(stats) = r.render_frame(
            &cam,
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
