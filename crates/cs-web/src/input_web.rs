//! Browser input mapping (`KeyboardEvent.code`, Pointer Lock mouse deltas, DOM pointer/key/text
//! events for `egui::RawInput`, Web Gamepad API, and touch controls) into CS 1.6 actions and
//! [`GoldSrcUserCmd`] packets.

use std::collections::HashSet;

use cs_client::camera::Camera;
pub use cs_client::input::{
    CmdClock, CmdParams, Held, KeyboardLookParams, MoveSpeeds, accumulate_wheel_notches,
    build_usercmd, code_to_goldsrc, code_to_goldsrc as physical_key_to_goldsrc,
};
use cs_cvar::{CVarRegistry, EngineAction};
use cs_proto48::delta::GoldSrcUserCmd;
use glam::Vec3;

const GAMEPAD_DEADZONE: f32 = 0.15;

/// Touch/gamepad unified button bitmask (matches `web/input.js`).
pub mod pad_bit {
    pub const FIRE: u32 = 1 << 0;
    pub const ALTFIRE: u32 = 1 << 1;
    pub const DUCK: u32 = 1 << 2;
    pub const RELOAD: u32 = 1 << 3;
    pub const USE: u32 = 1 << 4;
    pub const JUMP: u32 = 1 << 5;
}

/// Maps a DOM `KeyboardEvent.code` to the corresponding `egui::Key` (layout-independent).
pub fn dom_code_to_egui_key(code: &str) -> Option<egui::Key> {
    use egui::Key;
    Some(match code {
        "ArrowDown" => Key::ArrowDown,
        "ArrowLeft" => Key::ArrowLeft,
        "ArrowRight" => Key::ArrowRight,
        "ArrowUp" => Key::ArrowUp,
        "Escape" => Key::Escape,
        "Tab" => Key::Tab,
        "Backspace" => Key::Backspace,
        "Enter" | "NumpadEnter" => Key::Enter,
        "Space" => Key::Space,
        "Insert" => Key::Insert,
        "Delete" => Key::Delete,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Comma" => Key::Comma,
        "Period" => Key::Period,
        "Minus" | "NumpadSubtract" => Key::Minus,
        "Equal" => Key::Equals,
        "NumpadAdd" => Key::Plus,
        "Semicolon" => Key::Semicolon,
        "Quote" => Key::Quote,
        "Backquote" => Key::Backtick,
        "BracketLeft" => Key::OpenBracket,
        "BracketRight" => Key::CloseBracket,
        "Backslash" => Key::Backslash,
        "Slash" | "NumpadDivide" => Key::Slash,
        "Digit0" | "Numpad0" => Key::Num0,
        "Digit1" | "Numpad1" => Key::Num1,
        "Digit2" | "Numpad2" => Key::Num2,
        "Digit3" | "Numpad3" => Key::Num3,
        "Digit4" | "Numpad4" => Key::Num4,
        "Digit5" | "Numpad5" => Key::Num5,
        "Digit6" | "Numpad6" => Key::Num6,
        "Digit7" | "Numpad7" => Key::Num7,
        "Digit8" | "Numpad8" => Key::Num8,
        "Digit9" | "Numpad9" => Key::Num9,
        "KeyA" => Key::A,
        "KeyB" => Key::B,
        "KeyC" => Key::C,
        "KeyD" => Key::D,
        "KeyE" => Key::E,
        "KeyF" => Key::F,
        "KeyG" => Key::G,
        "KeyH" => Key::H,
        "KeyI" => Key::I,
        "KeyJ" => Key::J,
        "KeyK" => Key::K,
        "KeyL" => Key::L,
        "KeyM" => Key::M,
        "KeyN" => Key::N,
        "KeyO" => Key::O,
        "KeyP" => Key::P,
        "KeyQ" => Key::Q,
        "KeyR" => Key::R,
        "KeyS" => Key::S,
        "KeyT" => Key::T,
        "KeyU" => Key::U,
        "KeyV" => Key::V,
        "KeyW" => Key::W,
        "KeyX" => Key::X,
        "KeyY" => Key::Y,
        "KeyZ" => Key::Z,
        "F1" => Key::F1,
        "F2" => Key::F2,
        "F3" => Key::F3,
        "F4" => Key::F4,
        "F5" => Key::F5,
        "F6" => Key::F6,
        "F7" => Key::F7,
        "F8" => Key::F8,
        "F9" => Key::F9,
        "F10" => Key::F10,
        "F11" => Key::F11,
        "F12" => Key::F12,
        _ => return None,
    })
}

/// Maps a DOM `MouseEvent.button` (`0..=4`) to `egui::PointerButton`.
pub fn dom_mouse_button_to_egui(button: u32) -> Option<egui::PointerButton> {
    Some(match button {
        0 => egui::PointerButton::Primary,
        1 => egui::PointerButton::Middle,
        2 => egui::PointerButton::Secondary,
        3 => egui::PointerButton::Extra1,
        4 => egui::PointerButton::Extra2,
        _ => return None,
    })
}

/// Constructs `egui::Modifiers` from DOM boolean modifier flags.
pub fn dom_modifiers_to_egui(ctrl: bool, shift: bool, alt: bool, meta: bool) -> egui::Modifiers {
    egui::Modifiers {
        alt,
        ctrl,
        shift,
        mac_cmd: meta,
        command: ctrl || meta,
    }
}

/// Returns the digit `0..=9` for physical `"Digit0".."Digit9"` or `"Numpad0".."Numpad9"` codes.
pub fn dom_code_digit(code: &str) -> Option<u8> {
    Some(match code {
        "Digit0" | "Numpad0" => 0,
        "Digit1" | "Numpad1" => 1,
        "Digit2" | "Numpad2" => 2,
        "Digit3" | "Numpad3" => 3,
        "Digit4" | "Numpad4" => 4,
        "Digit5" | "Numpad5" => 5,
        "Digit6" | "Numpad6" => 6,
        "Digit7" | "Numpad7" => 7,
        "Digit8" | "Numpad8" => 8,
        "Digit9" | "Numpad9" => 9,
        _ => return None,
    })
}

/// Accumulates DOM pointer, wheel, keyboard, and text events into per-frame [`egui::RawInput`]
/// locked to `pixels_per_point = 1.0` physical-pixel sharpness matching Desktop `cs-client`.
#[derive(Debug, Clone, Default)]
pub struct WebEguiBridge {
    pub events: Vec<egui::Event>,
    pub modifiers: egui::Modifiers,
    pub pointer_pos: egui::Pos2,
}

impl WebEguiBridge {
    fn set_modifiers(&mut self, next: egui::Modifiers) {
        if next != self.modifiers {
            self.modifiers = next;
            self.events.push(egui::Event::ModifiersChanged(next));
        }
    }

    pub fn push_pointer_move(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let pos = egui::Pos2::new(x, y);
        self.pointer_pos = pos;
        self.events.push(egui::Event::PointerMoved(pos));
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_pointer_button(
        &mut self,
        x: f32,
        y: f32,
        button: u32,
        pressed: bool,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) {
        self.set_modifiers(dom_modifiers_to_egui(ctrl, shift, alt, meta));
        if x.is_finite() && y.is_finite() {
            self.pointer_pos = egui::Pos2::new(x, y);
            self.events
                .push(egui::Event::PointerMoved(self.pointer_pos));
        }
        if let Some(btn) = dom_mouse_button_to_egui(button) {
            self.events.push(egui::Event::PointerButton {
                pos: self.pointer_pos,
                button: btn,
                pressed,
                modifiers: self.modifiers,
            });
        }
    }

    pub fn push_pointer_gone(&mut self) {
        self.events.push(egui::Event::PointerGone);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_wheel(
        &mut self,
        dx: f32,
        dy: f32,
        delta_mode: u32,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) {
        self.set_modifiers(dom_modifiers_to_egui(ctrl, shift, alt, meta));
        let safe_dx = if dx.is_finite() { dx } else { 0.0 };
        let safe_dy = if dy.is_finite() { dy } else { 0.0 };
        // DOM WheelEvent deltaY > 0 scrolls down; egui positive delta.y scrolls up.
        let unit = match delta_mode {
            1 => egui::MouseWheelUnit::Line,
            2 => egui::MouseWheelUnit::Page,
            _ => egui::MouseWheelUnit::Point,
        };
        self.events.push(egui::Event::MouseWheel {
            unit,
            delta: egui::Vec2::new(-safe_dx, -safe_dy),
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Unknown,
            modifiers: self.modifiers,
        });
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push_key(
        &mut self,
        code: &str,
        key: &str,
        pressed: bool,
        repeat: bool,
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    ) {
        self.set_modifiers(dom_modifiers_to_egui(ctrl, shift, alt, meta));
        let physical_key = dom_code_to_egui_key(code);
        let logical_key = physical_key.or_else(|| egui::Key::from_name(key));

        if pressed && self.modifiers.command && !alt {
            match code {
                "KeyC" => {
                    self.events.push(egui::Event::Copy);
                    return;
                }
                "KeyX" => {
                    self.events.push(egui::Event::Cut);
                    return;
                }
                _ => {}
            }
        }

        if let Some(egui_key) = logical_key {
            self.events.push(egui::Event::Key {
                key: egui_key,
                physical_key,
                pressed,
                repeat,
                modifiers: self.modifiers,
            });
        }

        if pressed && !ctrl && !alt && !meta && code != "Backquote" && is_printable_dom_key(key) {
            self.events.push(egui::Event::Text(key.to_string()));
        }
    }

    pub fn push_text(&mut self, text: &str) {
        if !text.is_empty() {
            self.events.push(egui::Event::Text(text.to_string()));
        }
    }

    pub fn push_paste(&mut self, text: &str) {
        if !text.is_empty() {
            self.events.push(egui::Event::Paste(text.to_string()));
        }
    }

    pub fn clear_modifiers(&mut self) {
        self.set_modifiers(egui::Modifiers::NONE);
    }

    /// Drains queued DOM events into an `egui::RawInput` locked at `pixels_per_point = 1.0`.
    pub fn take_raw_input(
        &mut self,
        width: f32,
        height: f32,
        time_secs: f64,
        dt: f32,
    ) -> egui::RawInput {
        let mut raw_input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(width.max(1.0), height.max(1.0)),
            )),
            time: Some(time_secs),
            predicted_dt: if dt.is_finite() && dt > 0.0 {
                dt
            } else {
                1.0 / 60.0
            },
            events: std::mem::take(&mut self.events),
            ..Default::default()
        };
        raw_input.viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(1.0),
                ..Default::default()
            },
        );
        raw_input
    }
}

fn is_printable_dom_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    chars.next().is_none() && !first.is_control()
}

/// GoldSrc `IN_MouseMove` custom acceleration & zoom sensitivity (`client.dll` `0x10036130..10036270`).
#[allow(clippy::too_many_arguments)]
pub fn compute_mouse_move_params(
    fx: f32,
    fy: f32,
    base_sens: f32,
    zoom_sens_scale: f32,
    m_customaccel: i32,
    accel_scale: f32,
    accel_max: f32,
    accel_exp: f32,
    m_yaw: f32,
    m_pitch: f32,
) -> (f32, f32, f32) {
    let mut sens = if base_sens.is_finite() {
        base_sens.max(0.0)
    } else {
        0.0
    };
    if (1..=3).contains(&m_customaccel) {
        // Mode 2 weights magnitude by `m_yaw`/`m_pitch` WITHOUT modifying returned `(fx, fy)`,
        // avoiding double-multiplication since `camera.apply_mouse_delta_clamped` applies
        // `m_yaw`/`m_pitch` once.
        let (mx, my) = if m_customaccel == 2 {
            (fx * m_yaw.abs(), fy * m_pitch.abs())
        } else {
            (fx, fy)
        };
        let mag = (mx * mx + my * my).sqrt();
        let exp = (accel_exp - 1.0).max(0.0);
        let accel = if mag > 0.0 && mag.is_finite() {
            let raw = mag.powf(exp) * accel_scale;
            if raw.is_finite() { raw } else { 0.0 }
        } else {
            0.0
        };
        sens += accel;
        if accel_max > 1e-4 && accel_max.is_finite() {
            sens = sens.min(accel_max);
        }
    }
    let zoom = if zoom_sens_scale.is_finite() {
        zoom_sens_scale
    } else {
        1.0
    };
    (fx, fy, sens * zoom)
}

/// Action state collected from DOM keyboard/mouse/gamepad/touch events between frames.
#[derive(Debug, Clone)]
pub struct WebInputState {
    pub actions: HashSet<String>,
    /// Same-frame `+action` impulse latch (`kbutton_t` down-impulse bit) so wheel-scroll
    /// `+jump`/`-jump` or `+duck`/`-duck` within one frame sets the button bit on the next cmd.
    pub impulse_actions: HashSet<String>,
    pub mouse1: bool,
    pub mouse2: bool,
    /// Accumulated horizontal mouse-strafe sidemove (`+strafe` or `lookstrafe 1`) consumed by the next usercmd.
    pub strafe_sidemove: f32,
    pub pending_impulse: u8,
    pub wheel_line_accum: f32,
    pub wheel_pixel_accum: f32,
    pub gamepad_axes: [f32; 4],
    pub gamepad_mask: u32,
    pub touch_axes: [f32; 2],
    pub touch_mask: u32,
    pub pending_commands: Vec<String>,
    pub clock: CmdClock,
}

impl Default for WebInputState {
    fn default() -> Self {
        Self::new()
    }
}

impl WebInputState {
    pub fn new() -> Self {
        Self {
            actions: HashSet::new(),
            impulse_actions: HashSet::new(),
            mouse1: false,
            mouse2: false,
            strafe_sidemove: 0.0,
            pending_impulse: 0,
            wheel_line_accum: 0.0,
            wheel_pixel_accum: 0.0,
            gamepad_axes: [0.0; 4],
            gamepad_mask: 0,
            touch_axes: [0.0; 2],
            touch_mask: 0,
            pending_commands: Vec::new(),
            clock: CmdClock::default(),
        }
    }

    pub fn clear_held(&mut self) {
        self.actions.clear();
        self.impulse_actions.clear();
        self.mouse1 = false;
        self.mouse2 = false;
        self.strafe_sidemove = 0.0;
        self.wheel_line_accum = 0.0;
        self.wheel_pixel_accum = 0.0;
        self.gamepad_axes = [0.0; 4];
        self.gamepad_mask = 0;
        self.touch_axes = [0.0; 2];
        self.touch_mask = 0;
    }

    /// Maps a DOM `KeyboardEvent.code` through default `CVarRegistry` key bindings.
    /// Live browser sessions route through [`Self::on_key_bound`] against the active `CVarRegistry`.
    pub fn on_key(&mut self, code: &str, pressed: bool) {
        let mut defaults = CVarRegistry::new_with_defaults();
        let actions = self.on_key_bound(code, pressed, &mut defaults);
        self.apply_engine_actions(actions);
    }

    /// Maps a physical DOM `KeyboardEvent.code` (`"KeyG"`, `"KeyB"`, `"F1"`, `"Backquote"`, etc. —
    /// layout-independent across `QWERTY` & Russian `ЙЦУКЕН`) via [`code_to_goldsrc`] into
    /// [`CVarRegistry::handle_key_bind`].
    pub fn on_key_bound(
        &mut self,
        code: &str,
        pressed: bool,
        cvars: &mut CVarRegistry,
    ) -> Vec<EngineAction> {
        let Some(key_name) = code_to_goldsrc(code) else {
            return Vec::new();
        };
        cvars.handle_key_bind(key_name, pressed)
    }

    /// Maps a DOM `MouseEvent.button` (`0`=Left, `1`=Middle, `2`=Right, `3`=Back, `4`=Forward)
    /// to the GoldSrc bind key name (`mouse1..mouse5`).
    pub fn mouse_button_to_goldsrc(button: u32) -> Option<&'static str> {
        match button {
            0 => Some("mouse1"),
            1 => Some("mouse3"),
            2 => Some("mouse2"),
            3 => Some("mouse4"),
            4 => Some("mouse5"),
            _ => None,
        }
    }

    pub fn on_mouse_button(&mut self, button: u32, pressed: bool) {
        match button {
            0 => {
                if pressed {
                    self.impulse_actions.insert("attack".to_string());
                }
                self.mouse1 = pressed;
            }
            2 => {
                if pressed {
                    self.impulse_actions.insert("attack2".to_string());
                }
                self.mouse2 = pressed;
            }
            _ => {}
        }
    }

    /// Routes DOM `MouseEvent.button` (`mouse1..mouse5`) through [`CVarRegistry`] key bindings.
    pub fn on_mouse_button_bound(
        &mut self,
        button: u32,
        pressed: bool,
        cvars: &mut CVarRegistry,
    ) -> Vec<EngineAction> {
        let Some(key_name) = Self::mouse_button_to_goldsrc(button) else {
            return Vec::new();
        };
        let actions = cvars.handle_key_bind(key_name, pressed);
        self.apply_engine_actions(actions.clone());
        actions
    }

    /// Routes DOM `WheelEvent` (`delta_y`, `delta_mode`: `0` = pixels at 120 px/notch, `1` = lines)
    /// through `mwheelup`/`mwheeldown` bindings with GoldSrc press+release impulse semantics.
    pub fn on_mouse_wheel(
        &mut self,
        delta_y: f32,
        delta_mode: u32,
        cvars: &mut CVarRegistry,
    ) -> Vec<EngineAction> {
        // DOM WheelEvent deltaY < 0 means scrolling up (`mwheelup`), > 0 means scrolling down.
        let up_delta = -delta_y;
        let notches = match delta_mode {
            1 => accumulate_wheel_notches(&mut self.wheel_line_accum, up_delta, true),
            _ => accumulate_wheel_notches(&mut self.wheel_pixel_accum, up_delta, false),
        };
        let count = notches.unsigned_abs().min(16);
        let key_name = if notches >= 0 {
            "mwheelup"
        } else {
            "mwheeldown"
        };
        let mut all_actions = Vec::new();
        for _ in 0..count {
            let press = cvars.handle_key_bind(key_name, true);
            self.apply_engine_actions(press.clone());
            all_actions.extend(press);
            let release = cvars.handle_key_bind(key_name, false);
            self.apply_engine_actions(release.clone());
            all_actions.extend(release);
        }
        all_actions
    }

    pub fn apply_action_input(&mut self, name: impl Into<String>, pressed: bool) {
        let name = name.into();
        if pressed {
            self.impulse_actions.insert(name.clone());
            self.actions.insert(name);
        } else {
            self.actions.remove(&name);
        }
    }

    pub fn apply_engine_actions(&mut self, actions: Vec<EngineAction>) {
        for action in actions {
            match action {
                EngineAction::ActionInput { name, pressed } => {
                    self.apply_action_input(name, pressed);
                }
                EngineAction::InvNext => self.pending_commands.push("invnext".to_string()),
                EngineAction::InvPrev => self.pending_commands.push("invprev".to_string()),
                EngineAction::LastInv => self.pending_commands.push("lastinv".to_string()),
                EngineAction::DropWeapon => self.pending_commands.push("drop".to_string()),
                EngineAction::SelectSlot(s) => self.pending_commands.push(format!("slot{s}")),
                EngineAction::Impulse(n) => self.pending_impulse = n,
                EngineAction::OpenBuyMenu => self.pending_commands.push("buy".to_string()),
                EngineAction::OpenBuyEquipMenu => {
                    self.pending_commands.push("buyequip".to_string());
                }
                EngineAction::BuyItem(item) => self.pending_commands.push(item),
                EngineAction::ChooseTeam => self.pending_commands.push("chooseteam".to_string()),
                EngineAction::ToggleNightVision => {
                    self.pending_commands.push("nightvision".to_string());
                }
                EngineAction::OpenRadio(g) => self.pending_commands.push(format!("radio{g}")),
                EngineAction::Forward(tokens) if !tokens.is_empty() => {
                    self.pending_commands.push(tokens.join(" "));
                }
                _ => {}
            }
        }
    }

    pub fn on_mouse_move(&self, camera: &mut Camera, dx: f32, dy: f32, sensitivity: f32) {
        camera.apply_mouse_delta(dx, dy, sensitivity, 0.022, 0.022);
    }

    pub fn on_mouse_move_scaled(
        &self,
        camera: &mut Camera,
        dx: f32,
        dy: f32,
        sensitivity: f32,
        m_yaw: f32,
        m_pitch: f32,
    ) {
        camera.apply_mouse_delta(dx, dy, sensitivity, m_yaw, m_pitch);
    }

    pub fn on_gamepad(&mut self, lx: f32, ly: f32, rx: f32, ry: f32, mask: u32) {
        self.gamepad_axes = [
            apply_deadzone(lx),
            apply_deadzone(ly),
            apply_deadzone(rx),
            apply_deadzone(ry),
        ];
        self.gamepad_mask = mask;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_touch(
        &mut self,
        camera: &mut Camera,
        lx: f32,
        ly: f32,
        dx: f32,
        dy: f32,
        mask: u32,
        sensitivity: f32,
    ) {
        self.touch_axes = [lx.clamp(-1.0, 1.0), ly.clamp(-1.0, 1.0)];
        self.touch_mask = mask;
        if dx != 0.0 || dy != 0.0 {
            camera.apply_mouse_delta(dx, dy, sensitivity, 0.022, 0.022);
        }
    }

    /// Applies keyboard turn/pitch binds (`+left`, `+right`, `+lookup`, `+lookdown`, `+klook`).
    pub fn apply_keyboard_angles(&self, camera: &mut Camera, p: &KeyboardLookParams) {
        if !p.dt.is_finite() || p.dt <= 0.0 {
            return;
        }
        let speed_mul = if self.actions.contains("speed") {
            if p.anglespeedkey.is_finite() {
                p.anglespeedkey
            } else {
                0.67
            }
        } else {
            1.0
        };
        let yaw_dir =
            f32::from(self.actions.contains("left")) - f32::from(self.actions.contains("right"));
        if yaw_dir != 0.0 && p.yawspeed.is_finite() {
            let yaw = if camera.yaw_deg.is_finite() {
                camera.yaw_deg
            } else {
                0.0
            };
            camera.yaw_deg = (yaw + yaw_dir * p.yawspeed * speed_mul * p.dt).rem_euclid(360.0);
        }
        let mut pitch_dir = f32::from(self.actions.contains("lookdown"))
            - f32::from(self.actions.contains("lookup"));
        if self.actions.contains("klook") {
            pitch_dir += f32::from(self.actions.contains("back"))
                - f32::from(self.actions.contains("forward"));
        }
        if pitch_dir != 0.0 && p.pitchspeed.is_finite() {
            let max_up = if p.pitch_up.is_finite() {
                p.pitch_up.clamp(1.0, 89.9)
            } else {
                89.0
            };
            let max_dn = if p.pitch_down.is_finite() {
                p.pitch_down.clamp(1.0, 89.9)
            } else {
                89.0
            };
            let pitch = if camera.pitch_deg.is_finite() {
                camera.pitch_deg
            } else {
                0.0
            };
            camera.pitch_deg =
                (pitch + pitch_dir * p.pitchspeed * speed_mul * p.dt).clamp(-max_up, max_dn);
        }
    }

    /// Applies queued analog gamepad right-stick look and generates the frame's [`GoldSrcUserCmd`].
    pub fn build_usercmd(
        &mut self,
        camera: &mut Camera,
        dt_secs: f64,
        interp: f32,
        speeds: &MoveSpeeds,
        yaw_speed_deg: f32,
    ) -> GoldSrcUserCmd {
        let dt_f32 = (dt_secs as f32).clamp(0.0, 0.1);
        if self.gamepad_axes[2] != 0.0 || self.gamepad_axes[3] != 0.0 {
            camera.yaw_deg =
                (camera.yaw_deg - self.gamepad_axes[2] * yaw_speed_deg * dt_f32).rem_euclid(360.0);
            camera.pitch_deg = (camera.pitch_deg
                + self.gamepad_axes[3] * yaw_speed_deg * 0.75 * dt_f32)
                .clamp(-89.0, 89.0);
        }

        let mask = self.gamepad_mask | self.touch_mask;
        let mut combined_actions = self.actions.clone();
        if mask & pad_bit::DUCK != 0 {
            combined_actions.insert("duck".to_string());
        }
        if mask & pad_bit::RELOAD != 0 {
            combined_actions.insert("reload".to_string());
        }
        if mask & pad_bit::USE != 0 {
            combined_actions.insert("use".to_string());
        }
        if mask & pad_bit::JUMP != 0 {
            combined_actions.insert("jump".to_string());
        }

        let held = Held {
            actions: Some(&combined_actions),
            impulse_actions: Some(&self.impulse_actions),
            mouse1: self.mouse1 || (mask & pad_bit::FIRE != 0),
            mouse2: self.mouse2 || (mask & pad_bit::ALTFIRE != 0),
        };
        let params = CmdParams {
            msec: self.clock.msec(dt_secs),
            lerp_msec: self.clock.lerp_msec(interp, dt_f32),
            impulse: std::mem::take(&mut self.pending_impulse),
        };
        let angles = Vec3::new(camera.pitch_deg, camera.yaw_deg, 0.0);
        let mut cmd = build_usercmd(&held, angles, params, speeds);
        let strafe_delta = std::mem::take(&mut self.strafe_sidemove);
        if strafe_delta.is_finite() {
            cmd.sidemove += strafe_delta;
        }
        self.impulse_actions.clear();

        // Apply analog stick movement when digital keys did not already saturate an axis.
        let analog_side = (self.gamepad_axes[0] + self.touch_axes[0]).clamp(-1.0, 1.0);
        let analog_fwd = (-self.gamepad_axes[1] - self.touch_axes[1]).clamp(-1.0, 1.0);
        if cmd.forwardmove == 0.0 && analog_fwd != 0.0 {
            let max_fwd = if analog_fwd >= 0.0 {
                speeds.forward
            } else {
                speeds.back
            };
            cmd.forwardmove = analog_fwd * max_fwd;
        }
        if cmd.sidemove == 0.0 && analog_side != 0.0 {
            cmd.sidemove = analog_side * speeds.side;
        }
        cmd
    }
}

fn apply_deadzone(v: f32) -> f32 {
    if !v.is_finite() || v.abs() < GAMEPAD_DEADZONE {
        return 0.0;
    }
    let sign = v.signum();
    let norm = ((v.abs() - GAMEPAD_DEADZONE) / (1.0 - GAMEPAD_DEADZONE)).clamp(0.0, 1.0);
    sign * norm
}

#[cfg(test)]
mod tests {
    use cs_client::input::button;

    use super::*;

    #[test]
    fn keyboard_and_mouse_produce_usercmd() {
        let mut input = WebInputState::new();
        let mut cam = Camera::default();
        input.on_key("KeyW", true);
        input.on_key("Space", true);
        input.on_mouse_button(0, true);
        input.on_mouse_move(&mut cam, 100.0, 0.0, 2.5);
        assert!(cam.yaw_deg > 300.0);

        let cmd = input.build_usercmd(&mut cam, 0.01, 0.1, &MoveSpeeds::default(), 180.0);
        assert_eq!(cmd.msec, 10);
        assert_eq!(cmd.forwardmove, 400.0);
        assert_ne!(cmd.buttons & button::FORWARD, 0);
        assert_ne!(cmd.buttons & button::JUMP, 0);
        assert_ne!(cmd.buttons & button::ATTACK, 0);
    }

    #[test]
    fn gamepad_deadzone_and_buttons_map_to_usercmd() {
        let mut input = WebInputState::new();
        let mut cam = Camera::default();
        input.on_gamepad(0.08, -0.8, 0.0, 0.0, pad_bit::FIRE | pad_bit::JUMP);
        let cmd = input.build_usercmd(&mut cam, 0.02, 0.1, &MoveSpeeds::default(), 180.0);
        assert_eq!(cmd.sidemove, 0.0, "axis inside deadzone stays 0");
        assert!(
            cmd.forwardmove > 250.0,
            "pushed forward stick drives forwardmove"
        );
        assert_ne!(cmd.buttons & button::ATTACK, 0);
        assert_ne!(cmd.buttons & button::JUMP, 0);
    }

    #[test]
    fn touch_controls_drive_movement_and_buttons() {
        let mut input = WebInputState::new();
        let mut cam = Camera::default();
        input.on_touch(&mut cam, 0.75, -0.5, 10.0, -4.0, pad_bit::RELOAD, 2.0);
        let cmd = input.build_usercmd(&mut cam, 0.016, 0.1, &MoveSpeeds::default(), 180.0);
        assert_eq!(cmd.sidemove, 300.0);
        assert_eq!(cmd.forwardmove, 200.0);
        assert_ne!(cmd.buttons & button::RELOAD, 0);
    }

    #[test]
    fn wheel_bhop_impulse_latches_for_one_frame_and_defaults_cycle_inv() {
        let mut cvars = CVarRegistry::new_with_defaults();
        let mut input = WebInputState::new();
        let mut cam = Camera::default();

        // Default mwheelup -> invprev, mwheeldown -> invnext (DOM deltaY < 0 is wheel up).
        let _ = input.on_mouse_wheel(-120.0, 0, &mut cvars);
        let _ = input.on_mouse_wheel(120.0, 0, &mut cvars);
        assert_eq!(input.pending_commands, vec!["invprev", "invnext"]);
        input.pending_commands.clear();

        // Bind mwheelup -> +jump and fire one wheel-up notch (line mode deltaY = -1.0).
        cvars.bind("mwheelup", "+jump");
        let _ = input.on_mouse_wheel(-1.0, 1, &mut cvars);
        assert!(!input.actions.contains("jump"), "key-up already ran");

        let frame_n = input.build_usercmd(&mut cam, 0.01, 0.1, &MoveSpeeds::default(), 180.0);
        assert_ne!(frame_n.buttons & button::JUMP, 0, "frame N must latch JUMP");

        let frame_n1 = input.build_usercmd(&mut cam, 0.01, 0.1, &MoveSpeeds::default(), 180.0);
        assert_eq!(
            frame_n1.buttons & button::JUMP,
            0,
            "frame N+1 must clear JUMP"
        );

        // Second notch produces distinct 1 -> 0 -> 1 edge.
        let _ = input.on_mouse_wheel(-60.0, 0, &mut cvars);
        let mid = input.build_usercmd(&mut cam, 0.01, 0.1, &MoveSpeeds::default(), 180.0);
        assert_eq!(mid.buttons & button::JUMP, 0);
        let _ = input.on_mouse_wheel(-60.0, 0, &mut cvars);
        let frame_n2 = input.build_usercmd(&mut cam, 0.01, 0.1, &MoveSpeeds::default(), 180.0);
        assert_ne!(frame_n2.buttons & button::JUMP, 0);
    }

    #[test]
    fn mouse4_bound_to_voicerecord_toggles_active_action() {
        let mut cvars = CVarRegistry::new_with_defaults();
        cvars.bind("mouse4", "+voicerecord");
        let mut input = WebInputState::new();

        // DOM button 3 is Browser Back (mouse4).
        let _ = input.on_mouse_button_bound(3, true, &mut cvars);
        assert!(input.actions.contains("voicerecord"));
        let _ = input.on_mouse_button_bound(3, false, &mut cvars);
        assert!(!input.actions.contains("voicerecord"));
    }
}
