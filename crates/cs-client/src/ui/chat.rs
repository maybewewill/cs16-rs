//! The say prompt (`messagemode`, `Y`/`U`): a line of text that goes to the server as `say`.

use cs_assets::vgui_res::TextAlignment;
use cs_vfs::Vfs;
use egui::{Color32, Event, Key, Pos2, Rect, Vec2};

use crate::ui::vgui2::VguiRuntime;

#[derive(Default)]
pub struct ChatInputUi {
    pub open: bool,
    pub team_only: bool,
    buffer: String,
    request_focus: bool,
}

impl ChatInputUi {
    pub fn open_chat(&mut self, team_only: bool) {
        self.open = true;
        self.team_only = team_only;
        self.buffer.clear();
        self.request_focus = true;
    }

    /// Retail chat line limit: hw.dll `Key_Message` (0x102241D0) copies at most `0x77 - len`
    /// bytes into the 120-byte line buffer, so the text is at most 119 bytes.
    pub const MAX_CHAT_BYTES: usize = 119;

    /// Command name the engine keeps in its prompt variable (`unk_1031B980`, reset to `say`
    /// by `Key_Message` Enter/Escape and set by `messagemode`/`messagemode2`). The engine draws
    /// it itself, lower-case, followed by a separate `:` (hw.dll `Con_DrawNotify` 0x101BBA50).
    pub fn prompt(&self) -> &'static str {
        if self.team_only { "say_team" } else { "say" }
    }

    /// The pieces `Con_DrawNotify` draws left to right: `(text, gap_before_px)` = command name,
    /// `:` 3 px later, the typed line 3 px after that (its tail when it is wider than a tenth of
    /// the screen width in characters), then the blinking cursor glyph.
    pub fn draw_segments(&self, screen_w: f32, cursor_on: bool) -> Vec<(String, f32)> {
        let max_chars = ((screen_w / 10.0) as usize).max(1);
        let chars: Vec<char> = self.buffer.chars().collect();
        let shown: String = if chars.len() > max_chars {
            chars[chars.len() - max_chars..].iter().collect()
        } else {
            self.buffer.clone()
        };
        let mut out = vec![
            (self.prompt().to_string(), 0.0),
            (":".to_string(), 3.0),
            (shown, 3.0),
        ];
        if cursor_on {
            out.push(("_".to_string(), 1.0));
        }
        out
    }

    /// Current typed text.
    pub fn text(&self) -> &str {
        &self.buffer
    }

    fn push_limited(&mut self, text: &str) {
        for ch in text.chars() {
            if ch.is_control() {
                continue;
            }
            if self.buffer.len() + ch.len_utf8() > Self::MAX_CHAT_BYTES {
                break;
            }
            self.buffer.push(ch);
        }
    }

    /// Feed typed text, `Ctrl+V` paste, Backspace, Enter and Escape. Returns the submitted
    /// `(team_only, text)` on Enter.
    pub fn apply_events(&mut self, events: &[Event]) -> Option<(bool, String)> {
        let mut submitted = None;
        for ev in events {
            if !self.open {
                break;
            }
            match ev {
                Event::Text(t) => self.push_limited(t),
                // egui-winit turns `Ctrl+V` into `Event::Paste`; a pasted multi-line clipboard
                // contributes its first line only (the chat line cannot contain a newline).
                Event::Paste(t) => {
                    let first = t.split(['\r', '\n']).next().unwrap_or("");
                    self.push_limited(first);
                }
                Event::Key {
                    key: Key::Backspace,
                    pressed: true,
                    ..
                } => {
                    self.buffer.pop();
                }
                Event::Key {
                    key: Key::Enter,
                    pressed: true,
                    ..
                } => {
                    let text = self.buffer.trim().to_string();
                    if !text.is_empty() {
                        submitted = Some((self.team_only, text));
                    }
                    self.buffer.clear();
                    self.open = false;
                }
                Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                } => {
                    self.buffer.clear();
                    self.open = false;
                }
                _ => {}
            }
        }
        submitted
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        vfs: Option<&Vfs>,
        con_color: [u8; 3],
    ) -> Option<(bool, String)> {
        if !self.open {
            return None;
        }
        let mut submitted = None;
        let screen = ctx.content_rect();
        let screen_h = screen.height().round().max(480.0) as u32;
        let prompt_col = Color32::from_rgb(con_color[0], con_color[1], con_color[2]);

        // Swallow initial hotkey press (`y`/`u`) on the frame messagemode opened.
        if self.request_focus {
            self.request_focus = false;
        } else {
            let events = ctx.input(|i| i.events.clone());
            submitted = self.apply_events(&events);
        }

        if !self.open {
            return submitted;
        }

        // Authentic CS 1.6 `messagemode` HUD overlay at top-left `(8, 4)` with NO box/frame.
        // `(int)(con_cursorspeed * time) & 1` picks cursor glyph 10 or 11 (4 = retail default).
        let cursor_on = ((ctx.input(|i| i.time) * 4.0) as i64) & 1 == 1;
        let segments = self.draw_segments(screen.width(), cursor_on);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::unique("cs16_chat_input"),
        ));
        let tracker_fonts = runtime.tracker_scheme.fonts.clone();
        let pos = Pos2::new(screen.left() + 8.0, screen.top() + 4.0);
        let rect = Rect::from_min_size(pos, Vec2::new((screen.width() - 16.0).max(200.0), 20.0));
        let mut x_off = 0.0f32;
        for (text, gap) in &segments {
            x_off += gap;
            let seg_rect = rect.translate(Vec2::new(x_off, 0.0));
            for (r, col) in [
                (
                    seg_rect.translate(Vec2::new(1.0, 1.0)),
                    Color32::from_rgba_unmultiplied(0, 0, 0, 220),
                ),
                (seg_rect, prompt_col),
            ] {
                runtime.font_atlas.paint_text_with_scale(
                    &painter,
                    ctx,
                    vfs,
                    &tracker_fonts,
                    "tracker",
                    "EngineFont",
                    screen_h,
                    r,
                    text,
                    col,
                    TextAlignment::NorthWest,
                    false,
                    1.0,
                );
            }
            x_off += runtime
                .font_atlas
                .measure_text_with_scale(
                    ctx,
                    vfs,
                    &tracker_fonts,
                    "tracker",
                    "EngineFont",
                    screen_h,
                    text,
                    1.0,
                )
                .x;
        }
        submitted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(k: Key) -> Event {
        Event::Key {
            key: k,
            physical_key: Some(k),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }
    }

    fn opened(team: bool) -> ChatInputUi {
        let mut c = ChatInputUi::default();
        c.open_chat(team);
        c.request_focus = false;
        c
    }

    #[test]
    fn gap_189_prompt_text_matches_retail_say_prompt() {
        // hw.dll `Con_DrawNotify`: the lower-case command name, then a separate ":".
        assert_eq!(opened(false).prompt(), "say");
        assert_eq!(opened(true).prompt(), "say_team");
        let mut c = opened(false);
        c.apply_events(&[Event::Text("hi".to_string())]);
        assert_eq!(
            c.draw_segments(1280.0, true),
            vec![
                ("say".to_string(), 0.0),
                (":".to_string(), 3.0),
                ("hi".to_string(), 3.0),
                ("_".to_string(), 1.0)
            ]
        );
        assert_eq!(c.draw_segments(1280.0, false).len(), 3);
        // Longer than width/10 characters: only the tail is drawn.
        let mut c = opened(false);
        c.apply_events(&[Event::Text("abcdefghij".repeat(3))]);
        assert_eq!(c.draw_segments(100.0, false)[2].0, "abcdefghij");
    }

    #[test]
    fn gap_189_line_is_capped_at_119_bytes_like_key_message() {
        let mut c = opened(false);
        c.apply_events(&[Event::Text("a".repeat(200))]);
        assert_eq!(c.text().len(), 119);
        // Multi-byte characters never split and never exceed the byte cap.
        let mut c = opened(false);
        c.apply_events(&[Event::Text("a".repeat(118)), Event::Text("é".to_string())]);
        assert_eq!(
            c.text().len(),
            118,
            "2-byte char does not fit in the last byte"
        );
        c.apply_events(&[Event::Text("b".to_string())]);
        assert_eq!(c.text().len(), 119);
    }

    #[test]
    fn gap_189_ctrl_v_paste_inserts_first_line_and_respects_cap() {
        let mut c = opened(false);
        c.apply_events(&[
            Event::Text("gg ".to_string()),
            Event::Paste("wp\r\nsecond line".to_string()),
        ]);
        assert_eq!(c.text(), "gg wp");
        let mut c = opened(true);
        c.apply_events(&[Event::Paste("x".repeat(500))]);
        assert_eq!(c.text().len(), 119);
        let sent = c.apply_events(&[key(Key::Enter)]);
        assert_eq!(sent, Some((true, "x".repeat(119))));
        assert!(!c.open);
    }

    #[test]
    fn gap_189_backspace_enter_and_escape_still_work() {
        let mut c = opened(false);
        c.apply_events(&[Event::Text("hello".to_string()), key(Key::Backspace)]);
        assert_eq!(c.text(), "hell");
        assert_eq!(
            c.apply_events(&[key(Key::Enter)]),
            Some((false, "hell".to_string()))
        );
        let mut c = opened(false);
        c.apply_events(&[Event::Text("x".to_string()), key(Key::Escape)]);
        assert!(!c.open && c.text().is_empty());
    }
}
