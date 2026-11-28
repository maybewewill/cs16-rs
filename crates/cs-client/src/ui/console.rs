//! Authentic Counter-Strike 1.6 VGUI2 Developer Console (`~`).

use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_font::MarlettGlyph;
use cs_assets::vgui_res::TextAlignment;
use cs_cvar::{CVarRegistry, CompletionEntry, EngineAction, LogLevel};
use cs_vfs::Vfs;
use egui::{
    Color32, CornerRadius, FontId, Key, Pos2, Rect, ScrollArea, Sense, Stroke, TextEdit,
    TextureHandle, Vec2,
};

use crate::ui::vgui_theme::{VguiPalette, paint_vgui_bevel};
use crate::ui::vgui2::VguiRuntime;

const MAX_POPUP_ROWS: usize = 10;

/// Render context for [`ConsoleUi`].
pub struct ConsoleRenderCtx<'a> {
    pub vfs: Option<&'a Vfs>,
    pub loc: Option<&'a LocalizationTable>,
    pub available_maps: &'a [String],
    pub palette: VguiPalette,
    pub steam_icon: Option<&'a TextureHandle>,
}

/// Default Steam 2003 `CConsoleDialog` bounds `(40, 40, 560, 400) * max(1.0, H / 720.0)`.
/// Measured across 800x600 `(40,40) 560x400`, 1280x720 `(40,40) 560x400`,
/// 1280x800 `(44,44) 622x444`, and 1280x1024 `(57,57) 796x569`.
pub fn console_default_rect(screen: Rect) -> Rect {
    let s = (screen.height() / 720.0).max(1.0);
    Rect::from_min_size(
        Pos2::new(
            screen.left() + (40.0 * s).round(),
            screen.top() + (40.0 * s).round(),
        ),
        Vec2::new((560.0 * s).round(), (400.0 * s).round()),
    )
}

/// Thumb `(top, length)` of a VGUI2 `ScrollBar` slider inside the track between its two arrow
/// buttons: length is `visible / total` of the track (never below `min_len`), position follows
/// `offset / (total - visible)`. `None` when everything fits (nothing to scroll).
pub(crate) fn scrollbar_thumb(
    track_top: f32,
    track_len: f32,
    view_h: f32,
    content_h: f32,
    offset: f32,
    min_len: f32,
) -> Option<(f32, f32)> {
    if !(content_h > view_h && view_h > 0.0 && track_len > 0.0) {
        return None;
    }
    let len = (track_len * view_h / content_h)
        .max(min_len.min(track_len))
        .min(track_len);
    let range = content_h - view_h;
    let frac = (offset / range).clamp(0.0, 1.0);
    Some((track_top + (track_len - len) * frac, len))
}

/// Scroll offset after dragging the thumb by `dy` pixels (inverse of [`scrollbar_thumb`]).
pub(crate) fn scrollbar_drag_to_offset(
    offset: f32,
    dy: f32,
    track_len: f32,
    thumb_len: f32,
    view_h: f32,
    content_h: f32,
) -> f32 {
    let travel = track_len - thumb_len;
    let range = (content_h - view_h).max(0.0);
    if travel <= 0.0 || range <= 0.0 {
        return offset.clamp(0.0, range);
    }
    (offset + dy * range / travel).clamp(0.0, range)
}

#[derive(Default)]
pub struct ConsoleUi {
    pub open: bool,
    input: String,
    history_cursor: Option<usize>,
    request_focus: bool,
    scroll_to_bottom: bool,
    last_log_len: usize,
    drag_offset: Vec2,
    size_delta: Vec2,
    scroll_y: f32,
    /// Content/viewport heights of the log `ScrollArea` from the previous frame (drives the
    /// proportional scrollbar thumb).
    sb_content_h: f32,
    sb_view_h: f32,
    /// Original query prefix preserved while cycling `Tab` / `Shift+Tab` through popup items.
    tab_prefix: Option<String>,
    /// Currently highlighted row inside the `m_pCompletionList` popup.
    popup_selected: Option<usize>,
    /// Input value for which the user explicitly dismissed the popup via `Esc` or mouse click.
    popup_dismissed_for: String,
    /// Tracks whether the live suggestion popup was open on the most recent frame.
    popup_was_open: bool,
    /// Previous frame's input string to detect manual typing edits.
    last_input: String,
    /// Move `TextEdit` caret to end on next pass (after Tab/click/history fill).
    move_cursor_to_end: bool,
}

impl ConsoleUi {
    pub fn toggle(&mut self) {
        self.open = !self.open;
        if self.open {
            self.request_focus = true;
            self.scroll_to_bottom = true;
        } else {
            self.reset_popup_state();
        }
    }

    pub fn open(&mut self) {
        self.open = true;
        self.request_focus = true;
        self.scroll_to_bottom = true;
    }

    /// Open the console with a pre-filled prefix and live `m_pCompletionList` highlight
    /// (used by `--ui console:autocomplete` headless visual-parity captures).
    pub fn seed_autocomplete_preview(&mut self, prefix: &str, selected: Option<usize>) {
        self.open = true;
        self.input = prefix.to_string();
        self.last_input = prefix.to_string();
        self.tab_prefix = Some(prefix.to_string());
        self.popup_selected = selected;
        self.popup_dismissed_for.clear();
        self.request_focus = true;
        self.scroll_to_bottom = true;
        self.move_cursor_to_end = true;
    }

    /// Dismiss the live autocomplete popup without closing the console (`Esc` first-press behavior).
    /// Returns `true` if a popup was open and consumed the `Esc` key.
    pub fn dismiss_popup(&mut self) -> bool {
        if self.open && self.popup_was_open {
            self.popup_dismissed_for = self.input.clone();
            self.tab_prefix = None;
            self.popup_selected = None;
            self.popup_was_open = false;
            return true;
        }
        false
    }

    fn reset_popup_state(&mut self) {
        self.tab_prefix = None;
        self.popup_selected = None;
        self.popup_dismissed_for.clear();
        self.popup_was_open = false;
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        cvars: &mut CVarRegistry,
        c: &ConsoleRenderCtx<'_>,
    ) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }

        if cvars.log_lines().len() != self.last_log_len {
            self.last_log_len = cvars.log_lines().len();
            self.scroll_to_bottom = true;
        }

        let screen = ctx.content_rect();
        let screen_h = screen.height().round().max(480.0) as u32;
        let s = (screen.height() / 720.0).max(1.0);
        let base_rect = console_default_rect(screen);
        let w = (base_rect.width() + self.size_delta.x)
            .clamp(360.0 * s, (screen.width() - 16.0).max(360.0));
        let h = (base_rect.height() + self.size_delta.y)
            .clamp(220.0 * s, (screen.height() - 16.0).max(220.0));
        let min_x = (base_rect.left() + self.drag_offset.x)
            .clamp(screen.left(), (screen.right() - w).max(screen.left()));
        let min_y = (base_rect.top() + self.drag_offset.y)
            .clamp(screen.top(), (screen.bottom() - h).max(screen.top()));
        let win_rect = Rect::from_min_size(Pos2::new(min_x, min_y), Vec2::new(w, h));

        let palette = c.palette;
        let available_maps = c.available_maps;
        let title = c
            .loc
            .map(|l| l.resolve("#GameUI_Console"))
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .unwrap_or("Console")
            .to_string();
        let tracker_fonts = runtime.tracker_scheme.fonts.clone();
        let mut close_clicked = false;

        egui::Area::new(egui::Id::unique("cs16_vgui_console"))
            .order(egui::Order::Foreground)
            .fixed_pos(win_rect.min)
            .show(ctx, |ui| {
                ui.set_min_size(win_rect.size());
                let painter = ui.painter();

                painter.rect_filled(win_rect, 0.0, palette.control_bg);
                paint_vgui_bevel(painter, win_rect, true, palette);

                // Titlebar strip (0..35*s): Steam icon, "Console" (DefaultBold), [X] close button.
                let title_h = (35.0 * s).round();
                let icon_sz = (16.0 * s).round();
                let icon_rect = Rect::from_min_size(
                    Pos2::new(
                        win_rect.left() + (8.0 * s).round(),
                        win_rect.top() + (8.0 * s).round(),
                    ),
                    Vec2::splat(icon_sz),
                );
                if let Some(icon) = c.steam_icon {
                    painter.image(
                        icon.id(),
                        icon_rect,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }

                let title_rect = Rect::from_min_size(
                    Pos2::new(
                        win_rect.left() + (28.0 * s).round(),
                        win_rect.top() + (8.0 * s).round(),
                    ),
                    Vec2::new((w - 64.0 * s).max(80.0), (18.0 * s).round()),
                );
                runtime.font_atlas.paint_text_with_scale(
                    painter,
                    ctx,
                    c.vfs,
                    &tracker_fonts,
                    "tracker",
                    "DefaultBold",
                    screen_h,
                    title_rect,
                    &title,
                    palette.bright_text,
                    TextAlignment::West,
                    false,
                    s,
                );

                let close_sz = (18.0 * s).round();
                let close_rect = Rect::from_min_size(
                    Pos2::new(
                        win_rect.right() - (25.0 * s).round(),
                        win_rect.top() + (8.0 * s).round(),
                    ),
                    Vec2::splat(close_sz),
                );
                let drag_rect = Rect::from_min_max(
                    win_rect.min,
                    Pos2::new(close_rect.left() - 4.0, win_rect.top() + title_h),
                );
                let drag_resp = ui.interact(
                    drag_rect,
                    ui.make_persistent_id("cs16_con_drag"),
                    Sense::drag(),
                );
                if drag_resp.dragged() {
                    self.drag_offset += drag_resp.drag_delta();
                }

                let close_resp = ui.interact(
                    close_rect,
                    ui.make_persistent_id("cs16_con_close"),
                    Sense::click(),
                );
                runtime.track_interactive("cs16_vgui_console_close", &close_resp);
                let close_down = close_resp.is_pointer_button_down_on();
                let close_bg = if close_down {
                    palette.window_bg
                } else if close_resp.hovered() {
                    palette.control_dark_bg
                } else {
                    palette.control_bg
                };
                ui.painter().rect_filled(close_rect, 0.0, close_bg);
                paint_vgui_bevel(ui.painter(), close_rect, !close_down, palette);
                let x_col = if close_resp.hovered() {
                    palette.bright_text
                } else {
                    palette.base_text
                };
                let mut marlett_buf = [0u8; 4];
                let marlett_ch = MarlettGlyph::CLOSE.encode_utf8(&mut marlett_buf);
                let marlett_ok = c.vfs.is_some_and(|v| v.exists("resource/marlett.ttf"))
                    && tracker_fonts.resolve("Marlett", screen_h).is_some()
                    && runtime
                        .font_atlas
                        .paint_text_with_scale(
                            ui.painter(),
                            ctx,
                            c.vfs,
                            &tracker_fonts,
                            "tracker",
                            "Marlett",
                            screen_h,
                            close_rect,
                            marlett_ch,
                            x_col,
                            TextAlignment::Center,
                            false,
                            s,
                        )
                        .x
                        > 0.0;
                if !marlett_ok {
                    let cc = close_rect.center();
                    let x_half = (3.5 * s).round().max(3.0);
                    let xs = Stroke::new((1.5 * s).clamp(1.2, 2.5), x_col);
                    ui.painter().line_segment(
                        [
                            cc + Vec2::new(-x_half, -x_half),
                            cc + Vec2::new(x_half, x_half),
                        ],
                        xs,
                    );
                    ui.painter().line_segment(
                        [
                            cc + Vec2::new(x_half, -x_half),
                            cc + Vec2::new(-x_half, x_half),
                        ],
                        xs,
                    );
                }
                if close_resp.clicked() {
                    close_clicked = true;
                }

                // Recessed log viewport + right VGUI2 scrollbar (`7*s .. w - 7*s`, `35*s .. h - 38*s`)
                let margin_x = (7.0 * s).round();
                let bot_area_h = (38.0 * s).round();
                let log_rect = Rect::from_min_max(
                    Pos2::new(win_rect.left() + margin_x, win_rect.top() + title_h),
                    Pos2::new(win_rect.right() - margin_x, win_rect.bottom() - bot_area_h),
                );
                ui.painter().rect_filled(log_rect, 0.0, palette.window_bg);
                paint_vgui_bevel(ui.painter(), log_rect, false, palette);

                let sb_w = (18.0 * s).round().max(14.0);
                let sb_rect = Rect::from_min_max(
                    Pos2::new(log_rect.right() - sb_w - 1.0, log_rect.top() + 1.0),
                    Pos2::new(log_rect.right() - 1.0, log_rect.bottom() - 1.0),
                );
                ui.painter()
                    .rect_filled(sb_rect, 0.0, Color32::from_rgb(88, 102, 78));
                let up_btn = Rect::from_min_size(sb_rect.min, Vec2::splat(sb_w));
                let dn_btn = Rect::from_min_size(
                    Pos2::new(sb_rect.left(), sb_rect.bottom() - sb_w),
                    Vec2::splat(sb_w),
                );
                if draw_tracker_sb_arrow(ui, runtime, c.vfs, screen_h, s, up_btn, palette, true) {
                    self.scroll_y = (self.scroll_y - 32.0 * s).max(0.0);
                    self.scroll_to_bottom = false;
                }
                if draw_tracker_sb_arrow(ui, runtime, c.vfs, screen_h, s, dn_btn, palette, false) {
                    self.scroll_y += 32.0 * s;
                    self.scroll_to_bottom = false;
                }

                // Proportional thumb between the arrow buttons: drag it, or click the track to
                // page (wheel scrolling is handled by the `ScrollArea` below).
                let track_top = up_btn.bottom();
                let track_len = (dn_btn.top() - up_btn.bottom()).max(0.0);
                let eff_offset = if self.scroll_to_bottom {
                    (self.sb_content_h - self.sb_view_h).max(0.0)
                } else {
                    self.scroll_y
                };
                if let Some((thumb_top, thumb_len)) = scrollbar_thumb(
                    track_top,
                    track_len,
                    self.sb_view_h,
                    self.sb_content_h,
                    eff_offset,
                    sb_w,
                ) {
                    let track_rect = Rect::from_min_size(
                        Pos2::new(sb_rect.left(), track_top),
                        Vec2::new(sb_w, track_len),
                    );
                    let track_resp = ui.interact(
                        track_rect,
                        ui.make_persistent_id("cs16_con_sb_track"),
                        Sense::click(),
                    );
                    let thumb_rect = Rect::from_min_size(
                        Pos2::new(sb_rect.left(), thumb_top),
                        Vec2::new(sb_w, thumb_len),
                    );
                    let thumb_resp = ui.interact(
                        thumb_rect,
                        ui.make_persistent_id("cs16_con_sb_thumb"),
                        Sense::click_and_drag(),
                    );
                    let held = thumb_resp.dragged();
                    ui.painter().rect_filled(
                        thumb_rect,
                        0.0,
                        if held {
                            palette.window_bg
                        } else if thumb_resp.hovered() {
                            palette.control_dark_bg
                        } else {
                            palette.control_bg
                        },
                    );
                    paint_vgui_bevel(ui.painter(), thumb_rect, !held, palette);
                    if thumb_resp.dragged() {
                        self.scroll_y = scrollbar_drag_to_offset(
                            eff_offset,
                            thumb_resp.drag_delta().y,
                            track_len,
                            thumb_len,
                            self.sb_view_h,
                            self.sb_content_h,
                        );
                        self.scroll_to_bottom = false;
                    } else if track_resp.clicked()
                        && !thumb_resp.clicked()
                        && let Some(pos) = track_resp.interact_pointer_pos()
                    {
                        let dir = if pos.y < thumb_top { -1.0 } else { 1.0 };
                        let max = (self.sb_content_h - self.sb_view_h).max(0.0);
                        self.scroll_y = (eff_offset + dir * self.sb_view_h).clamp(0.0, max);
                        self.scroll_to_bottom = false;
                    }
                }

                let inner_log = Rect::from_min_max(
                    Pos2::new(
                        log_rect.left() + (6.0 * s).round(),
                        log_rect.top() + (4.0 * s).round(),
                    ),
                    Pos2::new(
                        sb_rect.left() - (4.0 * s).round(),
                        log_rect.bottom() - (4.0 * s).round(),
                    ),
                );
                let line_h = runtime
                    .font_atlas
                    .measure_text_with_scale(
                        ctx,
                        c.vfs,
                        &tracker_fonts,
                        "tracker",
                        "Default",
                        screen_h,
                        "Ay",
                        s,
                    )
                    .y
                    .max((13.0 * s).round());
                let scroll_out =
                    ui.scope_builder(egui::UiBuilder::new().max_rect(inner_log), |ui| {
                        let mut sa = ScrollArea::vertical()
                            .id_salt("cs16_console_scroll")
                            .max_height(inner_log.height())
                            .auto_shrink([false, false])
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::AlwaysHidden,
                            );
                        sa = if self.scroll_to_bottom {
                            sa.stick_to_bottom(true)
                        } else {
                            sa.vertical_scroll_offset(self.scroll_y)
                        };
                        sa.show(ui, |ui| {
                            let lines = cvars.log_lines();
                            let total_h = (lines.len() as f32 * line_h).max(inner_log.height());
                            let (alloc, _) = ui.allocate_exact_size(
                                Vec2::new(inner_log.width(), total_h),
                                Sense::hover(),
                            );
                            let clipped = ui.painter().with_clip_rect(inner_log);
                            for (idx, line) in lines.iter().enumerate() {
                                let y = (alloc.top() + idx as f32 * line_h).round();
                                if y + line_h < inner_log.top() || y > inner_log.bottom() {
                                    continue;
                                }
                                let color = match line.level {
                                    LogLevel::Info => palette.base_text,
                                    LogLevel::Command => palette.bright_text,
                                    LogLevel::Warning => Color32::from_rgb(235, 190, 95),
                                    LogLevel::Error => Color32::from_rgb(235, 105, 95),
                                };
                                let lr = Rect::from_min_size(
                                    Pos2::new(alloc.left(), y),
                                    Vec2::new(inner_log.width(), line_h + 2.0),
                                );
                                runtime.font_atlas.paint_text_with_scale(
                                    &clipped,
                                    ctx,
                                    c.vfs,
                                    &tracker_fonts,
                                    "tracker",
                                    "Default",
                                    screen_h,
                                    lr,
                                    &line.text,
                                    color,
                                    TextAlignment::NorthWest,
                                    false,
                                    s,
                                );
                            }
                        })
                    });
                self.scroll_y = scroll_out.inner.state.clamped_offset().y;
                self.sb_content_h = scroll_out.inner.content_size.y;
                self.sb_view_h = scroll_out.inner.inner_rect.height();
                self.scroll_to_bottom = false;

                // Bottom TextEntry (`7*s .. w - 85*s`, `h - 30*s .. h - 8*s`) + Submit button
                let ctrl_top = win_rect.bottom() - (30.0 * s).round();
                let ctrl_h = (22.0 * s).round();
                let submit_w = (71.0 * s).round();
                let submit_rect = Rect::from_min_size(
                    Pos2::new(win_rect.right() - margin_x - submit_w, ctrl_top),
                    Vec2::new(submit_w, ctrl_h),
                );
                let entry_rect = Rect::from_min_max(
                    Pos2::new(win_rect.left() + margin_x, ctrl_top),
                    Pos2::new(submit_rect.left() - (7.0 * s).round(), ctrl_top + ctrl_h),
                );

                ui.painter().rect_filled(entry_rect, 0.0, palette.window_bg);
                paint_vgui_bevel(ui.painter(), entry_rect, false, palette);

                let inner_entry =
                    entry_rect.shrink2(Vec2::new((5.0 * s).round(), (2.0 * s).round()));
                let input_id = ui.make_persistent_id("cs16_console_input");
                let mut cursor_char_idx: Option<usize> = None;
                let mut sel_char_range: Option<(usize, usize)> = None;
                let edit_out = ui
                    .scope_builder(egui::UiBuilder::new().max_rect(inner_entry), |ui| {
                        // Hide egui's smooth-antialiased TextEdit glyphs/caret and paint crisp
                        // TrueType-hinted `TrackerScheme` `Default` glyphs + caret over it.
                        ui.visuals_mut().text_cursor.stroke.width = 0.0;
                        ui.visuals_mut().selection.bg_fill = Color32::TRANSPARENT;
                        let edit = TextEdit::singleline(&mut self.input)
                            .id(input_id)
                            .frame(egui::Frame::NONE)
                            .font(FontId::proportional((12.0 * s).round()))
                            .text_color(Color32::TRANSPARENT)
                            .desired_width(inner_entry.width())
                            .lock_focus(true);
                        edit.show(ui)
                    })
                    .inner;
                let edit_resp = edit_out.response;
                if let Some(cr) = edit_out.cursor_range {
                    let a = usize::from(cr.primary.index);
                    let b = usize::from(cr.secondary.index);
                    cursor_char_idx = Some(a);
                    if a != b {
                        sel_char_range = Some((a.min(b), a.max(b)));
                    }
                }

                if self.request_focus {
                    edit_resp.request_focus();
                    self.request_focus = false;
                }

                // Strip accidental ` or ~ typed while opening/closing the console
                if self.input.contains('`')
                    || self.input.contains('~')
                    || self.input.contains('ё')
                    || self.input.contains('Ё')
                {
                    self.input.retain(|ch| !matches!(ch, '`' | '~' | 'ё' | 'Ё'));
                }

                // Manual text change clears any active Tab-cycle prefix / Esc dismissal.
                if self.input != self.last_input {
                    self.tab_prefix = None;
                    self.popup_selected = None;
                    self.popup_dismissed_for.clear();
                }

                // Compute live `m_pCompletionList` entries for current input (or active Tab prefix).
                let popup_query = self
                    .tab_prefix
                    .as_deref()
                    .unwrap_or(self.input.as_str())
                    .to_string();
                let completion_entries: Vec<CompletionEntry> =
                    if popup_query.trim().is_empty() || self.popup_dismissed_for == self.input {
                        Vec::new()
                    } else {
                        cvars.completion_entries(&popup_query, available_maps)
                    };
                let mut popup_open = !completion_entries.is_empty();
                if let Some(sel) = self.popup_selected
                    && sel >= completion_entries.len()
                {
                    self.popup_selected = None;
                }

                // Handle Esc, Tab/Shift+Tab, and Up/Down when input is focused.
                if edit_resp.has_focus() {
                    let (tab_pressed, shift_held, up_pressed, down_pressed, esc_pressed) = ui
                        .input(|i| {
                            (
                                i.key_pressed(Key::Tab),
                                i.modifiers.shift,
                                i.key_pressed(Key::ArrowUp),
                                i.key_pressed(Key::ArrowDown),
                                i.key_pressed(Key::Escape),
                            )
                        });

                    if esc_pressed && popup_open {
                        self.popup_dismissed_for = self.input.clone();
                        self.tab_prefix = None;
                        self.popup_selected = None;
                        popup_open = false;
                    } else if tab_pressed {
                        let base_query = self
                            .tab_prefix
                            .clone()
                            .unwrap_or_else(|| self.input.clone());
                        let tab_entries = cvars.completion_entries(&base_query, available_maps);
                        if !tab_entries.is_empty() {
                            let len = tab_entries.len();
                            let next_idx = match (self.popup_selected, shift_held) {
                                (None, false) => 0,
                                (None, true) => len - 1,
                                (Some(cur), false) => (cur + 1) % len,
                                (Some(cur), true) => (cur + len - 1) % len,
                            };
                            let entry = &tab_entries[next_idx];
                            self.input = if len == 1 && !entry.fill.ends_with(' ') {
                                format!("{} ", entry.fill)
                            } else {
                                entry.fill.clone()
                            };
                            self.tab_prefix = if len > 1 { Some(base_query) } else { None };
                            self.popup_selected = if len > 1 { Some(next_idx) } else { None };
                            self.popup_dismissed_for.clear();
                            self.move_cursor_to_end = true;
                            popup_open = len > 1;
                        }
                    }

                    if down_pressed {
                        if popup_open && !completion_entries.is_empty() {
                            let len = completion_entries.len();
                            self.popup_selected = Some(match self.popup_selected {
                                None => 0,
                                Some(cur) => (cur + 1) % len,
                            });
                            self.move_cursor_to_end = true;
                        } else {
                            let len = cvars.history().len();
                            if let Some(idx) = self.history_cursor {
                                if idx + 1 < len {
                                    self.history_cursor = Some(idx + 1);
                                    if let Some(h) = cvars.history().get(idx + 1) {
                                        self.input = h.clone();
                                        self.move_cursor_to_end = true;
                                    }
                                } else {
                                    self.history_cursor = None;
                                    self.input.clear();
                                }
                            }
                        }
                    }

                    if up_pressed {
                        if popup_open && !completion_entries.is_empty() {
                            let len = completion_entries.len();
                            self.popup_selected = Some(match self.popup_selected {
                                None => len - 1,
                                Some(cur) => (cur + len - 1) % len,
                            });
                            self.move_cursor_to_end = true;
                        } else {
                            let len = cvars.history().len();
                            if len > 0 {
                                let next_idx = match self.history_cursor {
                                    None => len - 1,
                                    Some(0) => 0,
                                    Some(idx) => idx - 1,
                                };
                                self.history_cursor = Some(next_idx);
                                if let Some(h) = cvars.history().get(next_idx) {
                                    self.input = h.clone();
                                    self.move_cursor_to_end = true;
                                }
                            }
                        }
                    }
                }

                // Paint crisp `TrackerScheme` `Default` text, selection, and blinking caret inside `entry_rect`.
                let entry_text_rect = entry_rect.shrink2(Vec2::new((5.0 * s).round(), 0.0));
                let input_chars = self.input.chars().count();
                let measure_prefix = |rt: &mut VguiRuntime, n: usize| -> f32 {
                    let prefix: String = self.input.chars().take(n.min(input_chars)).collect();
                    rt.font_atlas
                        .measure_text_with_scale(
                            ctx,
                            c.vfs,
                            &tracker_fonts,
                            "tracker",
                            "Default",
                            screen_h,
                            &prefix,
                            s,
                        )
                        .x
                };
                if edit_resp.has_focus()
                    && let Some((s0, s1)) = sel_char_range
                {
                    let x0 = (entry_text_rect.left() + measure_prefix(runtime, s0)).round();
                    let x1 = (entry_text_rect.left() + measure_prefix(runtime, s1)).round();
                    let sel_r = Rect::from_min_max(
                        Pos2::new(
                            x0.max(entry_text_rect.left()),
                            (entry_rect.top() + 3.0).round(),
                        ),
                        Pos2::new(
                            x1.min(entry_text_rect.right()),
                            (entry_rect.bottom() - 3.0).round(),
                        ),
                    );
                    if sel_r.width() > 0.0 {
                        ui.painter()
                            .rect_filled(sel_r, CornerRadius::ZERO, palette.selection_bg);
                    }
                }
                runtime.font_atlas.paint_text_with_scale(
                    ui.painter(),
                    ctx,
                    c.vfs,
                    &tracker_fonts,
                    "tracker",
                    "Default",
                    screen_h,
                    entry_text_rect,
                    &self.input,
                    palette.base_text,
                    TextAlignment::West,
                    false,
                    s,
                );
                if edit_resp.has_focus() {
                    let blink_on = ((ctx.input(|i| i.time) * 2.0) as u64).is_multiple_of(2);
                    if blink_on {
                        let ci = if self.move_cursor_to_end {
                            input_chars
                        } else {
                            cursor_char_idx.unwrap_or(input_chars)
                        };
                        let cx = (entry_text_rect.left() + measure_prefix(runtime, ci))
                            .clamp(entry_text_rect.left(), entry_text_rect.right() - 1.0)
                            .round();
                        ui.painter().rect_filled(
                            Rect::from_min_max(
                                Pos2::new(cx, (entry_rect.top() + 4.0).round()),
                                Pos2::new(cx + 1.0, (entry_rect.bottom() - 4.0).round()),
                            ),
                            CornerRadius::ZERO,
                            palette.bright_text,
                        );
                    }
                }

                let enter_pressed =
                    edit_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                let submit_resp = ui.interact(
                    submit_rect,
                    ui.make_persistent_id("console_submit_btn"),
                    Sense::click(),
                );
                runtime.track_interactive("console_submit_btn", &submit_resp);
                let sub_down = submit_resp.is_pointer_button_down_on();
                let sub_bg = if sub_down {
                    palette.window_bg
                } else if submit_resp.hovered() {
                    palette.control_dark_bg
                } else {
                    palette.control_bg
                };
                ui.painter().rect_filled(submit_rect, 0.0, sub_bg);
                paint_vgui_bevel(ui.painter(), submit_rect, !sub_down, palette);
                runtime.font_atlas.paint_text_with_scale(
                    ui.painter(),
                    ctx,
                    c.vfs,
                    &tracker_fonts,
                    "tracker",
                    "Default",
                    screen_h,
                    submit_rect.shrink2(Vec2::new((6.0 * s).round(), 0.0)),
                    "Submit",
                    if submit_resp.hovered() {
                        palette.bright_control_text
                    } else {
                        palette.base_text
                    },
                    TextAlignment::West,
                    false,
                    s,
                );

                if enter_pressed || submit_resp.clicked() {
                    let cmd = if popup_open
                        && self.tab_prefix.is_none()
                        && let Some(sel_idx) = self.popup_selected
                        && let Some(entry) = completion_entries.get(sel_idx)
                    {
                        self.input.clear();
                        entry.fill.clone()
                    } else {
                        std::mem::take(&mut self.input)
                    };
                    self.history_cursor = None;
                    self.reset_popup_state();
                    popup_open = false;
                    actions.extend(cvars.execute_console_line(&cmd));
                    self.scroll_to_bottom = true;
                    edit_resp.request_focus();
                }

                // Authentic VGUI2 `m_pCompletionList` live suggestion popup anchored to `entry_rect`.
                if popup_open && !completion_entries.is_empty() {
                    let row_h = (18.0 * s).round().max(16.0);
                    let visible_count = completion_entries.len().min(MAX_POPUP_ROWS);
                    let window_start = match self.popup_selected {
                        Some(sel) if sel >= MAX_POPUP_ROWS => {
                            (sel + 1 - MAX_POPUP_ROWS).min(completion_entries.len() - visible_count)
                        }
                        _ => 0,
                    };
                    let popup_h = (visible_count as f32 * row_h + 4.0).round();
                    let popup_w = entry_rect.width().max((260.0 * s).round());
                    let below_y = entry_rect.bottom() + 1.0;
                    let popup_y = if below_y + popup_h <= screen.bottom() - 4.0 {
                        below_y
                    } else {
                        (entry_rect.top() - popup_h - 1.0).max(screen.top() + 4.0)
                    };
                    let popup_pos = Pos2::new(entry_rect.left().round(), popup_y.round());
                    let mut clicked_fill: Option<String> = None;

                    egui::Area::new(egui::Id::unique("cs16_vgui_console_completion"))
                        .order(egui::Order::Tooltip)
                        .fixed_pos(popup_pos)
                        .show(ctx, |ui| {
                            let (popup_rect, _) =
                                ui.allocate_exact_size(Vec2::new(popup_w, popup_h), Sense::hover());
                            let p = ui.painter();
                            p.rect_filled(popup_rect, CornerRadius::ZERO, palette.control_bg);
                            paint_vgui_bevel(p, popup_rect, true, palette);
                            let inner_clip = p.with_clip_rect(popup_rect.shrink(2.0));

                            for vis_i in 0..visible_count {
                                let entry_idx = window_start + vis_i;
                                let entry = &completion_entries[entry_idx];
                                let ry = popup_rect.top() + 2.0 + vis_i as f32 * row_h;
                                let row_r = Rect::from_min_size(
                                    Pos2::new(popup_rect.left() + 2.0, ry),
                                    Vec2::new((popup_w - 4.0).max(16.0), row_h),
                                );
                                let row_resp = ui.interact(
                                    row_r,
                                    ui.make_persistent_id(("cs16_con_comp", entry_idx)),
                                    Sense::click(),
                                );
                                let is_sel = self.popup_selected == Some(entry_idx);
                                let is_hi = is_sel || row_resp.hovered();
                                if is_hi {
                                    inner_clip.rect_filled(
                                        row_r,
                                        CornerRadius::ZERO,
                                        palette.selection_bg,
                                    );
                                }
                                let fg = if is_hi {
                                    palette.bright_text
                                } else if entry.is_cvar {
                                    palette.bright_control_text
                                } else {
                                    palette.base_text
                                };
                                runtime.font_atlas.paint_text_with_scale(
                                    &inner_clip,
                                    ctx,
                                    c.vfs,
                                    &tracker_fonts,
                                    "tracker",
                                    "Default",
                                    screen_h,
                                    row_r.shrink2(Vec2::new((5.0 * s).round(), 0.0)),
                                    &entry.display,
                                    fg,
                                    TextAlignment::West,
                                    false,
                                    s,
                                );
                                if row_resp.clicked() {
                                    clicked_fill = Some(entry.fill.clone());
                                }
                            }
                        });

                    if let Some(fill) = clicked_fill {
                        self.input = if fill.ends_with(' ') {
                            fill
                        } else {
                            format!("{fill} ")
                        };
                        self.tab_prefix = None;
                        self.popup_selected = None;
                        self.popup_dismissed_for = self.input.clone();
                        self.move_cursor_to_end = true;
                        edit_resp.request_focus();
                        popup_open = false;
                    }
                }

                if self.move_cursor_to_end {
                    self.move_cursor_to_end = false;
                    let end = self.input.chars().count();
                    if let Some(mut state) = egui::TextEdit::load_state(ctx, input_id) {
                        state
                            .cursor
                            .set_char_range(Some(egui::text::CCursorRange::one(
                                egui::text::CCursor::new(end),
                            )));
                        state.store(ctx, input_id);
                    }
                }

                self.popup_was_open = popup_open;
                self.last_input = self.input.clone();

                // Bottom-right 3x3 dotted resize grip (`w - 9*s, h - 9*s`)
                let grip_sz = (12.0 * s).round();
                let grip_rect = Rect::from_min_size(
                    Pos2::new(win_rect.right() - grip_sz, win_rect.bottom() - grip_sz),
                    Vec2::splat(grip_sz),
                );
                let grip_resp = ui.interact(
                    grip_rect,
                    ui.make_persistent_id("cs16_con_resize"),
                    Sense::drag(),
                );
                if grip_resp.dragged() {
                    self.size_delta += grip_resp.drag_delta();
                }
                let gx0 = win_rect.right() - (9.0 * s).round();
                let gy0 = win_rect.bottom() - (9.0 * s).round();
                let step = (3.0 * s).round().max(2.0);
                for r in 0..3 {
                    for c_i in (2 - r)..3 {
                        let px = gx0 + c_i as f32 * step;
                        let py = gy0 + r as f32 * step;
                        ui.painter().rect_filled(
                            Rect::from_min_size(Pos2::new(px, py), Vec2::splat(1.0)),
                            0.0,
                            palette.border_bright,
                        );
                    }
                }
            });

        if close_clicked {
            self.open = false;
        }
        actions
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_tracker_sb_arrow(
    ui: &mut egui::Ui,
    runtime: &mut VguiRuntime,
    vfs: Option<&Vfs>,
    screen_h: u32,
    scale: f32,
    rect: Rect,
    palette: VguiPalette,
    up: bool,
) -> bool {
    let resp = ui.interact(
        rect,
        ui.make_persistent_id(if up {
            "cs16_con_sb_up"
        } else {
            "cs16_con_sb_dn"
        }),
        Sense::click(),
    );
    let down = resp.is_pointer_button_down_on();
    ui.painter().rect_filled(
        rect,
        0.0,
        if down {
            palette.window_bg
        } else if resp.hovered() {
            palette.control_dark_bg
        } else {
            palette.control_bg
        },
    );
    paint_vgui_bevel(ui.painter(), rect, !down, palette);
    let glyph = if up {
        MarlettGlyph::ARROW_UP
    } else {
        MarlettGlyph::ARROW_DOWN
    };
    if !crate::ui::vgui2::controls::paint_marlett_symbol_in_rect(
        ui.painter(),
        ui.ctx(),
        runtime,
        vfs,
        screen_h,
        scale,
        rect,
        glyph,
        palette.bright_text,
    ) {
        let hw = (rect.width() * 0.22).round().max(3.0);
        let hh = (rect.height() * 0.14).round().max(2.0);
        let cx = rect.center().x.round();
        let cy = rect.center().y.round();
        let pts = if up {
            vec![
                Pos2::new(cx, cy - hh),
                Pos2::new(cx - hw, cy + hh),
                Pos2::new(cx + hw, cy + hh),
            ]
        } else {
            vec![
                Pos2::new(cx - hw, cy - hh),
                Pos2::new(cx + hw, cy - hh),
                Pos2::new(cx, cy + hh),
            ]
        };
        ui.painter().add(egui::Shape::convex_polygon(
            pts,
            palette.bright_text,
            Stroke::NONE,
        ));
    }
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_168_scrollbar_thumb_is_proportional_and_tracks_the_offset() {
        // Nothing to scroll -> no thumb.
        assert_eq!(scrollbar_thumb(10.0, 200.0, 100.0, 100.0, 0.0, 18.0), None);
        // Half of the log visible -> half-length thumb at the top / bottom / middle.
        let (top, len) = scrollbar_thumb(10.0, 200.0, 100.0, 200.0, 0.0, 18.0).unwrap();
        assert_eq!((top, len), (10.0, 100.0));
        let (top, _) = scrollbar_thumb(10.0, 200.0, 100.0, 200.0, 100.0, 18.0).unwrap();
        assert_eq!(top, 110.0);
        let (top, _) = scrollbar_thumb(10.0, 200.0, 100.0, 200.0, 50.0, 18.0).unwrap();
        assert_eq!(top, 60.0);
        // Huge scrollback: thumb never shrinks below the minimum, stays inside the track.
        let (top, len) = scrollbar_thumb(10.0, 200.0, 100.0, 100_000.0, 99_900.0, 18.0).unwrap();
        assert_eq!(len, 18.0);
        assert!((top + len - 210.0).abs() < 1e-3);
        // Offsets past the end clamp.
        let (top, len) = scrollbar_thumb(10.0, 200.0, 100.0, 200.0, 9_999.0, 18.0).unwrap();
        assert_eq!(top + len, 210.0);
    }

    #[test]
    fn gap_168_dragging_the_thumb_moves_the_log_by_the_inverse_ratio() {
        // 200px track, 100px thumb, 400px of log in a 100px view: 300px range over 100px travel.
        let off = scrollbar_drag_to_offset(0.0, 10.0, 200.0, 100.0, 100.0, 400.0);
        assert!((off - 30.0).abs() < 1e-4);
        // Drag past either end clamps to the valid range.
        assert_eq!(
            scrollbar_drag_to_offset(290.0, 500.0, 200.0, 100.0, 100.0, 400.0),
            300.0
        );
        assert_eq!(
            scrollbar_drag_to_offset(5.0, -500.0, 200.0, 100.0, 100.0, 400.0),
            0.0
        );
        // Thumb drag then re-projection lands on the same offset.
        let off = scrollbar_drag_to_offset(120.0, 25.0, 200.0, 100.0, 100.0, 400.0);
        let (top, len) = scrollbar_thumb(0.0, 200.0, 100.0, 400.0, off, 18.0).unwrap();
        assert!((top - (200.0 - len) * off / 300.0).abs() < 1e-3);
    }
}
