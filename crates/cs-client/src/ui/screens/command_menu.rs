//! CS 1.6 `commandmenu.txt` (`+commandmenu` / `H`) cascading `ClientScheme.res` command menu.

use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_res::TextAlignment;
use cs_assets::vgui_scripts::{CommandMenuAction, CommandMenuItem, CommandMenuTree};
use cs_cvar::CVarRegistry;
use cs_vfs::Vfs;
use egui::{Color32, Key, Pos2, Rect, Sense, Stroke, Vec2};

use crate::ui::vgui2::VguiTextDrawOpts;
use crate::ui::vgui2::runtime::{VguiRuntime, scheme_color_or};

#[derive(Default)]
pub struct CommandMenuUi {
    pub open: bool,
    pub tree: CommandMenuTree,
    submenu_path: Vec<usize>,
    pub pending_briefing: bool,
}

impl CommandMenuUi {
    pub fn load_from_vfs(&mut self, vfs: &Vfs) {
        if let Some(tree) = CommandMenuTree::load(vfs, "commandmenu.txt") {
            self.tree = tree;
        }
    }

    pub fn set_open(&mut self, open: bool) {
        self.open = open;
        if !open {
            self.submenu_path.clear();
        }
    }

    pub fn take_pending_briefing(&mut self) -> bool {
        std::mem::take(&mut self.pending_briefing)
    }

    pub fn visible_items<'a>(&'a self, map_name: &str) -> Vec<(usize, &'a CommandMenuItem)> {
        self.visible_at_depth(&[], map_name)
    }

    fn visible_at_depth<'a>(
        &'a self,
        path: &[usize],
        map_name: &str,
    ) -> Vec<(usize, &'a CommandMenuItem)> {
        let mut slice: &[CommandMenuItem] = &self.tree.items;
        for &idx in path {
            let Some(item) = slice.get(idx) else {
                break;
            };
            match &item.action {
                CommandMenuAction::Submenu(children) => slice = children,
                CommandMenuAction::Command(_) => break,
            }
        }
        let clean_map = map_name.strip_suffix(".bsp").unwrap_or(map_name);
        slice
            .iter()
            .enumerate()
            .filter(|(_, it)| {
                it.map_filter
                    .as_ref()
                    .is_none_or(|m| m.eq_ignore_ascii_case(clean_map))
            })
            .collect()
    }

    /// Evaluate the current ON/OFF state of a `TOGGLE` command-menu item against `cvars`
    /// (falling back to the item's `toggle_default` when the CVar is absent).
    pub fn resolve_toggle_state(
        item: &CommandMenuItem,
        cvars: Option<&CVarRegistry>,
    ) -> Option<bool> {
        let default_on = item.toggle_default?;
        if let CommandMenuAction::Command(cmd) = &item.action
            && let Some(cvar_name) = cmd.split_whitespace().next()
            && let Some(reg) = cvars
            && reg.get(cvar_name).is_some()
        {
            return Some(reg.get_f32(cvar_name) != 0.0);
        }
        Some(default_on)
    }

    fn resolved_command(
        item: &CommandMenuItem,
        cmd: &str,
        cvars: Option<&CVarRegistry>,
    ) -> String {
        if let Some(is_on) = Self::resolve_toggle_state(item, cvars) {
            let trimmed = cmd.trim();
            if !trimmed.is_empty() && trimmed.split_whitespace().count() == 1 {
                return format!("{trimmed} {}", i32::from(!is_on));
            }
        }
        cmd.to_string()
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        vfs: Option<&Vfs>,
        loc: Option<&LocalizationTable>,
        map_name: &str,
    ) -> Option<String> {
        self.show_with_cvars(ctx, runtime, vfs, loc, map_name, None)
    }

    pub fn show_with_cvars(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        vfs: Option<&Vfs>,
        loc: Option<&LocalizationTable>,
        map_name: &str,
        cvars: Option<&CVarRegistry>,
    ) -> Option<String> {
        if !self.open {
            return None;
        }
        let screen = ctx.content_rect();
        let screen_h = screen.height().round().max(480.0) as u32;
        let sy = (screen.height() / 480.0).max(0.5);
        // `CCommandMenu::Show` (`100b2ed0`): background `WindowBG` / `0xc8000000`, `x = 0`,
        // `y = max(0, (sh - mh) / 2)`, row height `22 * sy`.
        let bg_col = scheme_color_or(
            &runtime.client_scheme,
            "WindowBG",
            Color32::from_rgba_unmultiplied(0, 0, 0, 200),
        );
        let bg_col = Color32::from_rgba_unmultiplied(bg_col.r(), bg_col.g(), bg_col.b(), 200);
        let border_col = Color32::from_rgba_unmultiplied(188, 112, 0, 120);
        let amber = scheme_color_or(
            &runtime.client_scheme,
            "ControlText",
            Color32::from_rgb(255, 176, 0),
        );
        let hover_bg = Color32::from_rgba_unmultiplied(188, 112, 0, 48);

        let mut out_cmd: Option<String> = None;
        let mut update_depth: Option<(usize, usize)> = None;
        let mut close_now = ctx.input(|i| i.key_pressed(Key::Num0));

        // Keyboard 1..9 activates the active (deepest open) column item.
        let digit = ctx.input(|i| {
            [
                (Key::Num1, b'1'),
                (Key::Num2, b'2'),
                (Key::Num3, b'3'),
                (Key::Num4, b'4'),
                (Key::Num5, b'5'),
                (Key::Num6, b'6'),
                (Key::Num7, b'7'),
                (Key::Num8, b'8'),
                (Key::Num9, b'9'),
            ]
            .into_iter()
            .find_map(|(k, d)| i.key_pressed(k).then_some(char::from(d)))
        });
        if let Some(d_ch) = digit {
            let active_items = self.visible_at_depth(&self.submenu_path, map_name);
            if let Some((idx, it)) = active_items
                .into_iter()
                .find(|(_, it)| it.key.starts_with(d_ch))
            {
                match &it.action {
                    CommandMenuAction::Submenu(_) => {
                        let depth = self.submenu_path.len();
                        update_depth = Some((depth, idx));
                    }
                    CommandMenuAction::Command(cmd) => {
                        if cmd == "!MAPBRIEFING" {
                            self.pending_briefing = true;
                        } else {
                            out_cmd = Some(Self::resolved_command(it, cmd, cvars));
                        }
                        close_now = true;
                    }
                }
            }
        }

        let depth_count = self.submenu_path.len() + 1;
        let row_h = (22.0 * sy).round();
        let pad_left = (8.0 * sy).round();
        let pad_right = (24.0 * sy).round();
        let min_col_w = (110.0 * sy).round();
        let client_fonts = runtime.client_scheme.fonts.clone();
        let mut col_x = screen.left();
        let mut base_y: Option<f32> = None;

        for depth in 0..depth_count {
            let prefix = &self.submenu_path[..depth];
            let items: Vec<(usize, CommandMenuItem)> = self
                .visible_at_depth(prefix, map_name)
                .into_iter()
                .map(|(i, it)| (i, it.clone()))
                .collect();
            if items.is_empty() {
                break;
            }
            let mut max_txt_w = 0.0f32;
            let labels: Vec<String> = items
                .iter()
                .map(|(_, item)| {
                    let resolved = loc.map_or(item.label.as_str(), |l| l.resolve(&item.label));
                    let clean = if resolved.starts_with('#') {
                        item.label.trim_start_matches('#').to_string()
                    } else {
                        resolved.to_string()
                    };
                    let w = runtime
                        .font_atlas
                        .measure_text_scaled(
                            ctx,
                            vfs,
                            &client_fonts,
                            "client",
                            "DefaultSmall",
                            screen_h,
                            &clean,
                            false,
                        )
                        .x;
                    max_txt_w = max_txt_w.max(w);
                    clean
                })
                .collect();

            let col_w = (max_txt_w + pad_left + pad_right).round().max(min_col_w);
            let col_h = (items.len() as f32 * row_h + 2.0).round();
            let col_y = match base_y {
                None => screen.top() + ((screen.height() - col_h) * 0.5).max(0.0).round(),
                Some(y) => y.clamp(screen.top(), (screen.bottom() - col_h).max(screen.top())),
            };
            let panel_rect = Rect::from_min_size(Pos2::new(col_x, col_y), Vec2::new(col_w, col_h));
            let selected_sub = self.submenu_path.get(depth).copied();

            egui::Area::new(egui::Id::unique(("cs16_command_menu_col", depth)))
                .order(egui::Order::Foreground)
                .fixed_pos(panel_rect.min)
                .show(ctx, |ui| {
                    ui.allocate_exact_size(panel_rect.size(), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(panel_rect, 0.0, bg_col);
                    p.rect_stroke(panel_rect, 0.0, Stroke::new(1.0, border_col), egui::StrokeKind::Inside);

                    for (row_idx, ((orig_idx, item), label)) in
                        items.iter().zip(labels.iter()).enumerate()
                    {
                        let ry = panel_rect.top() + 1.0 + row_idx as f32 * row_h;
                        let row_r = Rect::from_min_size(
                            Pos2::new(panel_rect.left() + 1.0, ry),
                            Vec2::new((col_w - 2.0).max(8.0), row_h),
                        );
                        let resp = ui.interact(
                            row_r,
                            ui.make_persistent_id(("cmdm", depth, row_idx)),
                            Sense::click(),
                        );
                        runtime.track_interactive(&format!("cmdm_{depth}_{row_idx}"), &resp);
                        let is_sel = selected_sub == Some(*orig_idx);
                        if resp.hovered() || is_sel {
                            ui.painter().rect_filled(row_r, 0.0, hover_bg);
                        }
                        let txt_r = Rect::from_min_max(
                            Pos2::new(row_r.left() + pad_left, row_r.top()),
                            Pos2::new(row_r.right() - (16.0 * sy).round(), row_r.bottom()),
                        );
                        runtime.font_atlas.paint_text(
                            ui.painter(),
                            ctx,
                            vfs,
                            &client_fonts,
                            "client",
                            "DefaultSmall",
                            screen_h,
                            txt_r,
                            label,
                            amber,
                            VguiTextDrawOpts {
                                align: TextAlignment::West,
                                process_hotkey: false,
                                proportional_scale: false,
                            },
                        );

                        match &item.action {
                            CommandMenuAction::Submenu(_) => {
                                let arrow_r = Rect::from_min_max(
                                    Pos2::new(row_r.right() - (16.0 * sy).round(), row_r.top()),
                                    row_r.max,
                                );
                                if !crate::ui::vgui2::controls::paint_marlett_symbol_in_rect(
                                    ui.painter(),
                                    ctx,
                                    runtime,
                                    vfs,
                                    screen_h,
                                    sy,
                                    arrow_r,
                                    cs_assets::vgui_font::MarlettGlyph::ARROW_RIGHT,
                                    amber,
                                ) {
                                    let ax = row_r.right() - (8.0 * sy).round();
                                    let ay = row_r.center().y;
                                    let aw = (3.5 * sy).round().max(3.0);
                                    let ah = (3.5 * sy).round().max(3.0);
                                    ui.painter().add(egui::Shape::convex_polygon(
                                        vec![
                                            Pos2::new(ax - aw, ay - ah),
                                            Pos2::new(ax + aw * 0.4, ay),
                                            Pos2::new(ax - aw, ay + ah),
                                        ],
                                        amber,
                                        Stroke::NONE,
                                    ));
                                }
                                if resp.hovered() || resp.clicked() {
                                    update_depth = Some((depth, *orig_idx));
                                    base_y = Some(row_r.top());
                                }
                            }
                            CommandMenuAction::Command(cmd) => {
                                if let Some(is_on) = Self::resolve_toggle_state(item, cvars) {
                                    let box_sz = (10.0 * sy).round().max(8.0);
                                    let bx = row_r.right() - (14.0 * sy).round();
                                    let by = (row_r.center().y - box_sz * 0.5).round();
                                    let box_r = Rect::from_min_size(
                                        Pos2::new(bx, by),
                                        Vec2::new(box_sz, box_sz),
                                    );
                                    ui.painter().rect_stroke(
                                        box_r,
                                        0.0,
                                        Stroke::new(1.0, amber),
                                        egui::StrokeKind::Inside,
                                    );
                                    if is_on
                                        && !crate::ui::vgui2::controls::paint_marlett_symbol_in_rect(
                                            ui.painter(),
                                            ctx,
                                            runtime,
                                            vfs,
                                            screen_h,
                                            sy,
                                            box_r,
                                            cs_assets::vgui_font::MarlettGlyph::CHECK_ALT,
                                            amber,
                                        )
                                    {
                                        ui.painter().rect_filled(box_r.shrink(2.0), 0.0, amber);
                                    }
                                }
                                if resp.clicked() {
                                    if cmd == "!MAPBRIEFING" {
                                        self.pending_briefing = true;
                                    } else {
                                        out_cmd = Some(Self::resolved_command(item, cmd, cvars));
                                    }
                                    close_now = true;
                                }
                            }
                        }
                    }
                });

            col_x = panel_rect.right();
            if base_y.is_none() {
                base_y = Some(panel_rect.top());
            }
        }

        if let Some((depth, idx)) = update_depth {
            self.submenu_path.truncate(depth);
            self.submenu_path.push(idx);
        }
        if close_now {
            self.set_open(false);
        }
        out_cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::screens::motd::{MotdRenderCtx, MotdVguiUi};

    #[test]
    fn gap_178_command_menu_toggle_state_reflects_cvar_and_motd_space_closes() {
        let mut cvars = CVarRegistry::new_with_defaults();
        cvars.set("cl_righthand", "1");

        let mut ui = CommandMenuUi {
            tree: CommandMenuTree::parse(
                r#"
            TOGGLE 1 "1" "Right Hand" "cl_righthand"
            TOGGLE 0 "2" "Custom Toggle" "nonexistent_cvar"
            "#,
            ),
            ..Default::default()
        };
        ui.set_open(true);
        assert_eq!(
            CommandMenuUi::resolve_toggle_state(&ui.tree.items[0], Some(&cvars)),
            Some(true)
        );
        cvars.set("cl_righthand", "0");
        assert_eq!(
            CommandMenuUi::resolve_toggle_state(&ui.tree.items[0], Some(&cvars)),
            Some(false)
        );

        let ctx = egui::Context::default();
        let mut rt = VguiRuntime::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));

        // Pressing key 1 toggles `cl_righthand` from 0 -> "cl_righthand 1".
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: Key::Num1,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        });
        let exec = ui.show_with_cvars(&ctx, &mut rt, None, None, "de_dust2", Some(&cvars));
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        assert_eq!(exec.as_deref(), Some("cl_righthand 1"));

        // MOTD closes on Space key press.
        let mut motd = MotdVguiUi::default();
        motd.open = true;
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: Key::Space,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        });
        let motd_ctx = MotdRenderCtx {
            vfs: None,
            loc: None,
            hostname: "Server",
            raw_motd: "Welcome",
        };
        let closed = motd.show(&ctx, &mut rt, &motd_ctx);
        let mut out2 = ctx.end_pass();
        out2.textures_delta.clear();
        assert!(closed, "MOTD must dismiss when Space is pressed");
        assert!(!motd.open);
    }
}
