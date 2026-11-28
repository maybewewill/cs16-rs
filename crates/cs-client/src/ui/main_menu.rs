//! Iconic CS 1.6 Main Menu (stitched `800_*_loading.tga` background + bottom-left menu items),
//! `New Game` VGUI2 dialog, and `Find Servers` VGUI2 dialog.

use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_res::TextAlignment;
use cs_assets::vgui_scripts::{GameMenuEntry, SettingsScript};
use cs_cvar::{CVarRegistry, EngineAction};
use cs_vfs::Vfs;
use egui::{Color32, CornerRadius, Pos2, Rect, Sense, TextureHandle, Vec2};

use crate::ui::options::render_scr_options_tracker;
use crate::ui::screens::{ServerBrowserRenderCtx, ServerBrowserUi};
use crate::ui::vgui_theme::VguiPalette;
use crate::ui::vgui2::{
    TrackerCtx, VguiRuntime, VguiTextDrawOpts, draw_tracker_button_rect,
    draw_tracker_check_button_rect, draw_tracker_close_button, draw_tracker_combo_box_rect,
    draw_tracker_radio_button_rect, draw_tracker_text_entry_rect, paint_tracker_bevel_rect,
    paint_tracker_label_rect,
};

/// Render context for [`MainMenuUi`].
pub struct MainMenuRenderCtx<'a> {
    pub vfs: Option<&'a Vfs>,
    pub loc: Option<&'a LocalizationTable>,
    pub available_maps: &'a [String],
    pub in_game: bool,
    pub bg_texture: Option<&'a TextureHandle>,
    pub steam_icon: Option<&'a TextureHandle>,
    pub palette: VguiPalette,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum NewGameTab {
    #[default]
    Server,
    Game,
    Bots,
}

const BOT_DIFFICULTIES: [(i32, &str); 4] = [(0, "Easy"), (1, "Normal"), (2, "Hard"), (3, "Expert")];

/// `bot_allow_*` weapon-class cvars of the bot page in retail control order
/// (`BotAllow{Pistols,Shotguns,SubmachineGuns,Rifles,MachineGuns,Grenades,Snipers,Shield}Check`),
/// with their `cstrike_english.txt` token and its text as fallback.
const BOT_WEAPON_CLASSES: [(&str, &str, &str); 8] = [
    ("bot_allow_pistols", "#CStrike_Bot_UsePistols", "Pistols"),
    ("bot_allow_shotguns", "#CStrike_Bot_UseShotguns", "Shotguns"),
    (
        "bot_allow_sub_machine_guns",
        "#CStrike_Bot_UseSub",
        "Submachine guns",
    ),
    ("bot_allow_rifles", "#CStrike_Bot_UseRifles", "Rifles"),
    (
        "bot_allow_machine_guns",
        "#CStrike_Bot_UseMachineGuns",
        "Machine guns",
    ),
    ("bot_allow_grenades", "#CStrike_Bot_UseGrenades", "Grenades"),
    (
        "bot_allow_snipers",
        "#CStrike_Bot_UseSniper",
        "Sniper Rifles",
    ),
    ("bot_allow_shield", "#CStrike_Bot_UseShield", "Shields"),
];

const BOT_JOIN_TEAMS: [(&str, &str); 3] = [
    ("any", "Any"),
    ("ct", "Counter-Terrorists"),
    ("t", "Terrorists"),
];

const BOT_CHATTER_MODES: [(&str, &str); 4] = [
    ("normal", "Normal"),
    ("minimal", "Minimal"),
    ("radio", "Radio"),
    ("off", "Off"),
];

/// Pick a real mounted classic `de_*` / `cs_*` map for `< Random Map >`, falling back to `de_dust2`.
pub fn pick_random_classic_map(available_maps: &[String], seed: u64) -> String {
    let classics: Vec<&String> = available_maps
        .iter()
        .filter(|m| {
            let l = m.to_ascii_lowercase();
            l.starts_with("de_") || l.starts_with("cs_")
        })
        .collect();
    if !classics.is_empty() {
        return classics[(seed as usize) % classics.len()].clone();
    }
    if !available_maps.is_empty() {
        return available_maps[(seed as usize) % available_maps.len()].clone();
    }
    "de_dust2".to_string()
}

pub struct MainMenuUi {
    pub visible: bool,
    pub new_game_open: bool,
    pub find_servers_open: bool,
    pub server_browser: ServerBrowserUi,
    new_game_tab: NewGameTab,
    new_game_drag_offset: Vec2,
    new_game_map_idx: usize,
    steam_networking: bool,
    new_game_was_open: bool,
    include_bots: bool,
    bot_quota_buf: String,
    bot_difficulty: i32,
    bot_join_team_idx: usize,
    bot_chatter_idx: usize,
    bot_join_after_player: bool,
    /// `bot_prefix` text entry (`CStrike_Bot_NamePrefix`).
    bot_prefix_buf: String,
    /// `bot_defer_to_human` (`Cstrike_Bot_Defer`).
    bot_defer_to_human: bool,
    /// `bot_allow_rogues` (`CStrike_Bot_GoRogue`).
    bot_allow_rogues: bool,
    /// `bot_allow_*` weapon-class checks, in [`BOT_WEAPON_CLASSES`] order.
    bot_allow_weapons: [bool; BOT_WEAPON_CLASSES.len()],
    random_map_counter: u64,
    pub selected_map: String,
    pub game_menu: Vec<GameMenuEntry>,
    pub settings_script: Option<SettingsScript>,
    pub loc: Option<LocalizationTable>,
    /// Retail `resource/game_menu.tga` (+ `_mouseover.tga`) bottom-left logo banner from VFS.
    game_menu_logo: Option<egui::TextureHandle>,
    game_menu_logo_hover: Option<egui::TextureHandle>,
    game_menu_logo_tried: bool,
    /// Clean-room fallback `cs16-rs` brand emblem rendered only when VFS lacks `game_menu.tga`.
    logo: Option<egui::TextureHandle>,
    logo_tried: bool,
    /// The armed (highlighted) menu row: the first row until the mouse arms another one.
    armed_item: usize,
}

impl Default for MainMenuUi {
    fn default() -> Self {
        Self {
            visible: true,
            new_game_open: false,
            find_servers_open: false,
            server_browser: ServerBrowserUi::default(),
            new_game_tab: NewGameTab::Server,
            new_game_drag_offset: Vec2::ZERO,
            new_game_map_idx: 0,
            steam_networking: true,
            new_game_was_open: false,
            include_bots: true,
            bot_quota_buf: "9".to_string(),
            bot_difficulty: 1,
            bot_join_team_idx: 0,
            bot_chatter_idx: 0,
            bot_join_after_player: true,
            bot_prefix_buf: String::new(),
            bot_defer_to_human: true,
            bot_allow_rogues: true,
            bot_allow_weapons: [true; BOT_WEAPON_CLASSES.len()],
            random_map_counter: 0,
            selected_map: "de_dust2".to_string(),
            game_menu: Vec::new(),
            settings_script: None,
            loc: None,
            game_menu_logo: None,
            game_menu_logo_hover: None,
            game_menu_logo_tried: false,
            logo: None,
            logo_tried: false,
            armed_item: 0,
        }
    }
}

pub struct MenuCommands {
    pub actions: Vec<EngineAction>,
    pub open_options: bool,
    pub open_player_list: bool,
    pub open_demo_player: bool,
    pub resume_game: bool,
}

impl MainMenuUi {
    /// Runs one `GameMenu.res` row command (see [`run_game_menu_command`]).
    #[cfg(test)]
    fn dispatch_game_menu_command(
        &mut self,
        command: &str,
        cvars: &mut CVarRegistry,
        out: &mut MenuCommands,
    ) {
        run_game_menu_command(
            &mut self.new_game_open,
            &mut self.find_servers_open,
            &mut self.server_browser,
            command,
            cvars,
            out,
        );
    }

    pub fn open_new_game_bots_tab(&mut self) {
        self.new_game_open = true;
        self.new_game_tab = NewGameTab::Bots;
    }

    pub fn load_resources(&mut self, vfs: &Vfs, lang: &str) {
        self.game_menu = GameMenuEntry::load(vfs);
        self.settings_script = SettingsScript::load(vfs, "settings.scr");
        self.loc = Some(LocalizationTable::load_language(vfs, lang));
        self.clear_texture_caches();
    }

    /// Clear cached `egui::TextureHandle`s (call when VFS changes or GPU renderer backend is rebuilt).
    pub fn clear_texture_caches(&mut self) {
        self.game_menu_logo = None;
        self.game_menu_logo_hover = None;
        self.game_menu_logo_tried = false;
        self.logo = None;
        self.logo_tried = false;
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        cvars: &mut CVarRegistry,
        m: &MainMenuRenderCtx<'_>,
    ) -> MenuCommands {
        let mut out = MenuCommands {
            actions: Vec::new(),
            open_options: false,
            open_player_list: false,
            open_demo_player: false,
            resume_game: false,
        };

        if !self.visible {
            return out;
        }

        if let Some(v) = m.vfs {
            runtime.load_res(v, "resource/CreateMultiplayerGameServerPage.res");
            runtime.load_res(v, "resource/CreateMultiplayerGameGameplayPage.res");
        }

        let palette = m.palette;
        let in_game = m.in_game;
        let available_maps = m.available_maps;

        // Ensure selected map exists in the list if possible
        if !available_maps.is_empty() && !available_maps.iter().any(|mp| mp == &self.selected_map) {
            if available_maps.iter().any(|mp| mp == "de_dust2") {
                self.selected_map = "de_dust2".to_string();
            } else {
                self.selected_map = available_maps[0].clone();
            }
        }

        let screen = ctx.content_rect();

        // 1. Background (full iconic CS 1.6 artwork when on main menu, subtle dim tint when paused over map)
        egui::Area::new(egui::Id::unique("cs16_menu_bg"))
            .order(egui::Order::Background)
            .fixed_pos(screen.min)
            .interactable(false)
            .show(ctx, |ui| {
                let painter = ui.painter();
                if !in_game {
                    if let Some(tex) = m.bg_texture {
                        // The 800x600 `BackgroundLayout.txt` composite is scaled uniformly by
                        // max(W/800, H/600) and cropped centred (measured against the original:
                        // 1280x720 and 1600x1080 crop top and bottom, 1280x1024 crops the sides).
                        // (`HD_BackgroundLayout.txt` composites use their own aspect.)
                        let tex_aspect = tex.aspect_ratio().max(0.1);
                        let win_aspect = screen.width() / screen.height().max(1.0);
                        let uv = if win_aspect > tex_aspect {
                            let v_span = tex_aspect / win_aspect;
                            let v_pad = (1.0 - v_span) * 0.5;
                            Rect::from_min_max(Pos2::new(0.0, v_pad), Pos2::new(1.0, 1.0 - v_pad))
                        } else {
                            let u_span = win_aspect / tex_aspect;
                            let u_pad = (1.0 - u_span) * 0.5;
                            Rect::from_min_max(Pos2::new(u_pad, 0.0), Pos2::new(1.0 - u_pad, 1.0))
                        };
                        painter.image(tex.id(), screen, uv, Color32::WHITE);
                    } else {
                        painter.rect_filled(screen, 0.0, Color32::from_rgb(28, 32, 24));
                    }
                } else {
                    painter.rect_filled(screen, 0.0, Color32::from_black_alpha(95));
                }
            });

        // 2. The game menu column (`resource/GameMenu.res`, `TrackerScheme` `MenuLarge`).
        // Layout reversed from GameUI.dll (`CBasePanel::ApplySchemeSettings`, `FUN_1003e590`)
        // and measured at 800x600..1600x1080: `s = max(1, height / 720)`, item pitch is
        // `MenuItemHeight` (48) * s, last baseline is 63 * s above bottom, logo 16 * s above
        // bottom, and `GameMenuInset` (115 * s) is scaled by 0.7 when `screen_w <= 1024`.
        let s_menu = (screen.height() / 720.0).max(1.0);
        let base_x: f32 = if screen.width() > 1024.0 {
            115.0
        } else {
            (115.0f32 * 0.7).round()
        };
        let menu_x = screen.min.x + base_x * s_menu;
        let item_pitch = 48.0 * s_menu;
        let loc_ref = m.loc.or(self.loc.as_ref());
        let source_entries = if self.game_menu.is_empty() {
            fallback_game_menu()
        } else {
            self.game_menu.clone()
        };
        let visible_entries: Vec<GameMenuEntry> = source_entries
            .iter()
            .filter(|e| game_menu_entry_visible(e, in_game))
            .cloned()
            .collect();
        let rows = visible_entries.len().max(1) as f32;
        let last_baseline = screen.max.y - 63.0 * s_menu;
        let menu_top = last_baseline - (rows - 1.0) * item_pitch - item_pitch * 0.75;

        // Retail `resource/game_menu.tga` (+ `game_menu_mouseover.tga` on hover) anchored below
        // the menu column (`16 * s_menu` above bottom), falling back to the clean-room `CS16-RS`
        // emblem + wordmark only when VFS lacks Steam assets (e.g. `--demo` mode).
        if !self.game_menu_logo_tried {
            self.game_menu_logo_tried = true;
            if let Some(vfs) = m.vfs {
                if let Ok(img) = cs_assets::scheme::load_image_rgba(vfs, "resource/game_menu.tga") {
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width as usize, img.height as usize],
                        &img.rgba,
                    );
                    self.game_menu_logo = Some(ctx.load_texture(
                        "cs16_game_menu_tga",
                        color_img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                if let Ok(img) =
                    cs_assets::scheme::load_image_rgba(vfs, "resource/game_menu_mouseover.tga")
                {
                    let color_img = egui::ColorImage::from_rgba_unmultiplied(
                        [img.width as usize, img.height as usize],
                        &img.rgba,
                    );
                    self.game_menu_logo_hover = Some(ctx.load_texture(
                        "cs16_game_menu_mouseover_tga",
                        color_img,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
        }
        if !in_game && let Some(retail_logo) = &self.game_menu_logo {
            let tex_sz = retail_logo.size_vec2();
            let draw_sz = Vec2::new((tex_sz.x * s_menu).round(), (tex_sz.y * s_menu).round());
            let min = Pos2::new(
                menu_x.round(),
                (screen.max.y - 16.0 * s_menu - draw_sz.y).round(),
            );
            let uv_full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
            egui::Area::new(egui::Id::unique("cs16_menu_logo"))
                .order(egui::Order::Middle)
                .fixed_pos(min)
                .show(ctx, |ui| {
                    let (rect, resp) = ui.allocate_exact_size(draw_sz, Sense::hover());
                    let active_tex = if resp.hovered() {
                        self.game_menu_logo_hover.as_ref().unwrap_or(retail_logo)
                    } else {
                        retail_logo
                    };
                    ui.painter()
                        .image(active_tex.id(), rect, uv_full, Color32::WHITE);
                });
        } else {
            if !self.logo_tried {
                self.logo_tried = true;
                self.logo =
                    crate::ui::vgui_assets::load_brand_logo_texture(ctx, "cs16_menu_brand_logo");
            }
            if !in_game && let Some(logo) = &self.logo {
                let icon_sz = (28.0 * s_menu).round();
                let min = Pos2::new(menu_x - 5.0 * s_menu, screen.max.y - (14.0 + 28.0) * s_menu);
                let icon_rect = Rect::from_min_size(min, Vec2::splat(icon_sz));
                let uv_full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
                let menu_gold = Color32::from_rgb(236, 227, 20);
                let shadow_col = Color32::from_black_alpha(165);

                const MENU_LOGO_FONT_FACTOR: f32 = 0.775;
                let mut tracker_fonts = runtime.tracker_scheme.fonts.clone();
                if let Some(variants) = tracker_fonts.fonts.get_mut("menularge") {
                    for v in variants.iter_mut() {
                        v.tall = (v.tall * MENU_LOGO_FONT_FACTOR * s_menu).round();
                    }
                }
                let word_pos = Pos2::new(
                    icon_rect.right() + (8.0 * s_menu).round(),
                    icon_rect.top() + (1.0 * s_menu).round(),
                );
                let word_rect =
                    Rect::from_min_size(word_pos, Vec2::new((220.0 * s_menu).round(), icon_sz));
                let shadow_off = Vec2::splat(s_menu.round().max(1.0));

                egui::Area::new(egui::Id::unique("cs16_menu_logo"))
                    .order(egui::Order::Middle)
                    .fixed_pos(min)
                    .interactable(false)
                    .show(ctx, |ui| {
                        let painter = ui.painter();
                        painter.image(
                            logo.id(),
                            icon_rect.translate(shadow_off),
                            uv_full,
                            shadow_col,
                        );
                        painter.image(logo.id(), icon_rect, uv_full, menu_gold);
                        let opts = VguiTextDrawOpts {
                            align: TextAlignment::West,
                            process_hotkey: false,
                            proportional_scale: false,
                        };
                        runtime.font_atlas.paint_text(
                            painter,
                            ctx,
                            m.vfs,
                            &tracker_fonts,
                            "tracker",
                            "MenuLarge",
                            480,
                            word_rect.translate(shadow_off),
                            "CS16-RS",
                            shadow_col,
                            opts,
                        );
                        runtime.font_atlas.paint_text(
                            painter,
                            ctx,
                            m.vfs,
                            &tracker_fonts,
                            "tracker",
                            "MenuLarge",
                            480,
                            word_rect,
                            "CS16-RS",
                            menu_gold,
                            opts,
                        );
                    });
            }
        }

        let mut clicked_cmd: Option<String> = None;
        egui::Area::new(egui::Id::unique("cs16_main_menu_items"))
            .order(egui::Order::Middle)
            .fixed_pos(Pos2::new(menu_x, menu_top))
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut armed = self.armed_item;
                for (row, entry) in visible_entries.iter().enumerate() {
                    let raw_label =
                        loc_ref.map_or(entry.label.as_str(), |l| l.resolve(&entry.label));
                    let label = raw_label.trim();
                    if label.is_empty() {
                        // A blank `GameMenu.res` entry is a spacer of one item height.
                        ui.allocate_exact_size(Vec2::new(10.0, item_pitch), Sense::hover());
                        continue;
                    }
                    let (clicked, hovered) = menu_item_vgui(
                        ui,
                        runtime,
                        m.vfs,
                        &format!("gm_{row}_{}", entry.command),
                        label,
                        s_menu,
                        item_pitch,
                        armed == row,
                    );
                    if hovered {
                        armed = row;
                    }
                    if clicked {
                        clicked_cmd = Some(entry.command.clone());
                    }
                }
                self.armed_item = armed;
            });
        if let Some(cmd) = clicked_cmd {
            run_game_menu_command(
                &mut self.new_game_open,
                &mut self.find_servers_open,
                &mut self.server_browser,
                &cmd,
                cvars,
                &mut out,
            );
        }

        // 3. `New Game` Steam 2003 VGUI2 modal window (`CreateMultiplayerGameDialog`, `FUN_1001e9b0`)
        if self.new_game_open {
            if !self.new_game_was_open {
                self.new_game_was_open = true;
                let quota = cvars.get_i32("bot_quota").clamp(0, 31);
                self.include_bots = quota > 0;
                self.bot_quota_buf = if quota > 0 {
                    quota.to_string()
                } else {
                    "9".to_string()
                };
                self.bot_difficulty = cvars.get_i32("bot_difficulty").clamp(0, 3);
                let cur_team = cvars.get_str("bot_join_team").to_ascii_lowercase();
                self.bot_join_team_idx = BOT_JOIN_TEAMS
                    .iter()
                    .position(|(v, _)| *v == cur_team)
                    .unwrap_or(0);
                let cur_chatter = cvars.get_str("bot_chatter").to_ascii_lowercase();
                self.bot_chatter_idx = BOT_CHATTER_MODES
                    .iter()
                    .position(|(v, _)| *v == cur_chatter)
                    .unwrap_or(0);
                self.bot_join_after_player = cvars
                    .get("bot_join_after_player")
                    .is_none_or(|v| v.as_bool());
                load_extra_bot_cvars(
                    cvars,
                    &mut self.bot_prefix_buf,
                    &mut self.bot_defer_to_human,
                    &mut self.bot_allow_rogues,
                    &mut self.bot_allow_weapons,
                );
            }
            if let Some(v) = cvars.get("sv_use_steam_networking") {
                self.steam_networking = v.as_bool();
            }
            let mut close_now = ctx.input(|i| i.key_pressed(egui::Key::Escape));
            let s = (screen.height() / 720.0).max(1.0);
            let screen_h = screen.height().round().max(480.0) as u32;
            let tc = TrackerCtx {
                ctx,
                vfs: m.vfs,
                palette,
                screen_h,
                scale: s,
            };

            let dlg_w = (448.0 * s).floor();
            let dlg_h = (460.0 * s).floor();
            let default_x = screen.left() + ((screen.width() - dlg_w) * 0.5).floor();
            let default_y = screen.top() + ((screen.height() - dlg_h) * 0.5).floor();
            let max_x = (screen.right() - dlg_w).max(screen.left());
            let max_y = (screen.bottom() - dlg_h).max(screen.top());
            let dlg_min = Pos2::new(
                (default_x + self.new_game_drag_offset.x)
                    .clamp(screen.left(), max_x)
                    .round(),
                (default_y + self.new_game_drag_offset.y)
                    .clamp(screen.top(), max_y)
                    .round(),
            );
            let dlg_rect = Rect::from_min_size(dlg_min, Vec2::new(dlg_w, dlg_h));

            let title = loc_or(loc_ref, "#GameUI_CreateServer", "Create Server");
            let server_tab_lbl = loc_or(loc_ref, "#GameUI_Server", "Server");
            let game_tab_lbl = loc_or(loc_ref, "#GameUI_Game", "Game");
            let bots_tab_lbl = loc_or(loc_ref, "#Cstrike_Bot_Options", "CPU Player Options");
            let start_lbl = loc_or(loc_ref, "#GameUI_Start", "Start");
            let cancel_lbl = loc_or(loc_ref, "#GameUI_Cancel", "Cancel");

            let mut bot_cvars_dirty = false;
            egui::Area::new(egui::Id::unique("cs16_vgui_new_game"))
                .order(egui::Order::Foreground)
                .fixed_pos(dlg_rect.min)
                .show(ctx, |ui| {
                    ui.allocate_exact_size(dlg_rect.size(), Sense::hover());
                    let p = ui.painter();
                    p.rect_filled(dlg_rect, CornerRadius::ZERO, tc.palette.control_bg);
                    paint_tracker_bevel_rect(p, dlg_rect, true, tc.palette);

                    let title_drag = Rect::from_min_size(
                        dlg_min,
                        Vec2::new((dlg_w - 28.0 * s).max(40.0), (29.0 * s).round()),
                    );
                    let drag_resp = ui.interact(
                        title_drag,
                        ui.make_persistent_id("ng_title_drag"),
                        Sense::drag(),
                    );
                    if drag_resp.dragged() {
                        self.new_game_drag_offset += drag_resp.drag_delta();
                    }
                    if let Some(icon) = m.steam_icon {
                        let isz = (16.0 * s).round();
                        let ir = Rect::from_min_size(
                            dlg_min + Vec2::new((7.0 * s).round(), (8.0 * s).round()),
                            Vec2::splat(isz),
                        );
                        ui.painter().image(
                            icon.id(),
                            ir,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    let title_rect = Rect::from_min_size(
                        dlg_min + Vec2::new((28.0 * s).round(), (4.0 * s).round()),
                        Vec2::new((240.0 * s).round(), (22.0 * s).round()),
                    );
                    paint_tracker_label_rect(
                        ui.painter(),
                        runtime,
                        &tc,
                        title_rect,
                        &title,
                        "DefaultBold",
                        TextAlignment::West,
                        tc.palette.bright_text,
                        false,
                        true,
                    );
                    let close_rect = Rect::from_min_size(
                        dlg_min + Vec2::new(((448.0 - 25.0) * s).round(), (8.0 * s).round()),
                        Vec2::splat((18.0 * s).round()),
                    );
                    if draw_tracker_close_button(ui, runtime, &tc, "ng_close", close_rect) {
                        close_now = true;
                    }

                    // PropertySheet (`(5, 55, 438, 368) * s`)
                    let sheet_rect = Rect::from_min_size(
                        dlg_min + Vec2::new((5.0 * s).round(), (55.0 * s).round()),
                        Vec2::new((438.0 * s).round(), (368.0 * s).round()),
                    );
                    ui.painter()
                        .rect_filled(sheet_rect, CornerRadius::ZERO, tc.palette.control_bg);
                    paint_tracker_bevel_rect(ui.painter(), sheet_rect, true, tc.palette);

                    let tabs = [
                        (NewGameTab::Server, server_tab_lbl),
                        (NewGameTab::Game, game_tab_lbl),
                        (NewGameTab::Bots, bots_tab_lbl),
                    ];
                    let mut tx = dlg_min.x + (5.0 * s).round();
                    let fonts = runtime.tracker_scheme.fonts.clone();
                    let tab_pad_w = (16.0 * s).round();
                    let min_tab_w = (64.0 * s).round();
                    let tab_gap = (1.0 * s).round().max(1.0);
                    for (tab_val, label) in &tabs {
                        let tw = runtime
                            .font_atlas
                            .measure_text_with_scale(
                                ctx, m.vfs, &fonts, "tracker", "Default", screen_h, label, s,
                            )
                            .x;
                        let tab_w = (tw + tab_pad_w).round().max(min_tab_w);
                        let active = self.new_game_tab == *tab_val;
                        let top_y = dlg_min.y
                            + if active {
                                (29.0 * s).round()
                            } else {
                                (31.0 * s).round()
                            };
                        let tab_rect = Rect::from_min_max(
                            Pos2::new(tx, top_y),
                            Pos2::new(tx + tab_w, sheet_rect.top()),
                        );
                        let tresp = ui.interact(
                            tab_rect,
                            ui.make_persistent_id(("ng_tab", label)),
                            Sense::click(),
                        );
                        runtime.track_interactive(&format!("ng_tab_{label}"), &tresp);

                        let tp = ui.painter();
                        tp.rect_filled(tab_rect, CornerRadius::ZERO, tc.palette.control_bg);
                        tp.rect_filled(
                            Rect::from_min_max(
                                tab_rect.min,
                                Pos2::new(tab_rect.right(), tab_rect.top() + 1.0),
                            ),
                            0.0,
                            tc.palette.border_bright,
                        );
                        tp.rect_filled(
                            Rect::from_min_max(
                                tab_rect.min,
                                Pos2::new(tab_rect.left() + 1.0, tab_rect.bottom()),
                            ),
                            0.0,
                            tc.palette.border_bright,
                        );
                        tp.rect_filled(
                            Rect::from_min_max(
                                Pos2::new(tab_rect.right() - 1.0, tab_rect.top()),
                                tab_rect.max,
                            ),
                            0.0,
                            tc.palette.border_dark,
                        );
                        if active {
                            tp.rect_filled(
                                Rect::from_min_max(
                                    Pos2::new(tab_rect.left() + 1.0, sheet_rect.top()),
                                    Pos2::new(tab_rect.right() - 1.0, sheet_rect.top() + 1.0),
                                ),
                                0.0,
                                tc.palette.control_bg,
                            );
                        }
                        let fg = if active {
                            tc.palette.bright_control_text
                        } else {
                            tc.palette.bright_text
                        };
                        let inset_x = (8.0 * s).round();
                        let lbl_rect = Rect::from_min_max(
                            Pos2::new(
                                tab_rect.left() + inset_x,
                                tab_rect.top() + (1.0 * s).round(),
                            ),
                            Pos2::new(tab_rect.right() - (2.0 * s).round(), tab_rect.bottom()),
                        );
                        paint_tracker_label_rect(
                            tp,
                            runtime,
                            &tc,
                            lbl_rect,
                            label,
                            "Default",
                            TextAlignment::West,
                            fg,
                            false,
                            true,
                        );
                        if tresp.clicked() {
                            self.new_game_tab = *tab_val;
                        }
                        tx += tab_w + tab_gap;
                    }

                    let page_origin = sheet_rect.min;
                    let page_sub = |x: f32, y: f32, w: f32, h: f32| -> Rect {
                        Rect::from_min_size(
                            page_origin + Vec2::new((x * s).round(), (y * s).round()),
                            Vec2::new((w * s).round(), (h * s).round()),
                        )
                    };

                    match self.new_game_tab {
                        NewGameTab::Server => {
                            let map_lbl = loc_or(loc_ref, "#Cstrike_Listen_MapName", "Map");
                            paint_tracker_label_rect(
                                ui.painter(),
                                runtime,
                                &tc,
                                page_sub(28.0, 28.0, 38.0, 24.0),
                                &map_lbl,
                                "Default",
                                TextAlignment::West,
                                tc.palette.base_text,
                                false,
                                true,
                            );

                            let mut combo_items = Vec::with_capacity(available_maps.len() + 1);
                            combo_items.push(loc_or(
                                loc_ref,
                                "#GameUI_RandomMap",
                                "< Random Map >",
                            ));
                            combo_items.extend(available_maps.iter().cloned());
                            if self.new_game_map_idx >= combo_items.len() {
                                self.new_game_map_idx = 0;
                            }
                            if draw_tracker_combo_box_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_map_combo",
                                page_sub(66.0, 28.0, 174.0, 24.0),
                                &combo_items,
                                &mut self.new_game_map_idx,
                                true,
                            ) && self.new_game_map_idx > 0
                                && let Some(mp) = available_maps.get(self.new_game_map_idx - 1)
                            {
                                self.selected_map = mp.clone();
                            }

                            // Retail `CreateMultiplayerGameServerPage.res` keeps its bot widgets
                            // (`EnableBotsCheck`, `BotQuotaCombo`, `SkillLevel*`, ...) at `visible 0`:
                            // they live on the Bots tab, so only the map row, divider and the
                            // Steam Networking check are shown here.
                            let div_r = page_sub(28.0, 70.0, 280.0, 2.0);
                            ui.painter().rect_filled(
                                Rect::from_min_size(div_r.min, Vec2::new(div_r.width(), 1.0)),
                                0.0,
                                tc.palette.border_dark,
                            );
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    Pos2::new(div_r.left(), div_r.top() + 1.0),
                                    Vec2::new(div_r.width(), 1.0),
                                ),
                                0.0,
                                tc.palette.border_bright,
                            );

                            let net_lbl = loc_or(
                                loc_ref,
                                "#Valve_Enable_SteamNetworking",
                                "Enable Steam Networking",
                            );
                            if draw_tracker_check_button_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_steam_net",
                                page_sub(21.0, 83.0, 320.0, 24.0),
                                &mut self.steam_networking,
                                &net_lbl,
                                true,
                            ) {
                                cvars.set(
                                    "sv_use_steam_networking",
                                    if self.steam_networking { "1" } else { "0" },
                                );
                            }
                        }
                        NewGameTab::Game => {
                            let list_r = page_sub(10.0, 10.0, 418.0, 346.0);
                            ui.painter().rect_filled(
                                list_r,
                                CornerRadius::ZERO,
                                tc.palette.window_bg,
                            );
                            paint_tracker_bevel_rect(ui.painter(), list_r, false, tc.palette);
                            let inner = list_r.shrink((6.0 * s).round());
                            ui.scope_builder(egui::UiBuilder::new().max_rect(inner), |ui| {
                                egui::ScrollArea::vertical()
                                    .max_height(inner.height())
                                    .show(ui, |ui| {
                                        if let Some(ref scr) = self.settings_script {
                                            render_scr_options_tracker(
                                                ui, runtime, &tc, cvars, scr, loc_ref,
                                            );
                                        } else {
                                            cvar_edit_row(
                                                ui,
                                                runtime,
                                                &tc,
                                                cvars,
                                                "hostname",
                                                "Server Name:",
                                            );
                                            cvar_edit_row(
                                                ui,
                                                runtime,
                                                &tc,
                                                cvars,
                                                "mp_startmoney",
                                                "Starting Money ($):",
                                            );
                                            cvar_edit_row(
                                                ui,
                                                runtime,
                                                &tc,
                                                cvars,
                                                "mp_freezetime",
                                                "Freeze Time (sec):",
                                            );
                                            cvar_edit_row(
                                                ui,
                                                runtime,
                                                &tc,
                                                cvars,
                                                "mp_roundtime",
                                                "Time per Round (min):",
                                            );
                                            cvar_edit_row(
                                                ui,
                                                runtime,
                                                &tc,
                                                cvars,
                                                "mp_buytime",
                                                "Buy Time (min):",
                                            );
                                            cvar_edit_row(
                                                ui,
                                                runtime,
                                                &tc,
                                                cvars,
                                                "mp_timelimit",
                                                "Time Limit (min):",
                                            );
                                            cvar_edit_row(
                                                ui,
                                                runtime,
                                                &tc,
                                                cvars,
                                                "mp_friendlyfire",
                                                "Friendly Fire (0/1):",
                                            );
                                        }
                                    });
                            });
                        }
                        NewGameTab::Bots => {
                            // Layout follows `CreateMultiplayerGameBotPage.res` (not shipped in the
                            // retail install) packed into the 438x368 sheet.
                            let inc_lbl = loc_or(
                                loc_ref,
                                "#Cstrike_Bot_IncludeBots",
                                "Include CPU players (Bots) in this game",
                            );
                            if draw_tracker_check_button_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_enable",
                                page_sub(21.0, 10.0, 360.0, 24.0),
                                &mut self.include_bots,
                                &inc_lbl,
                                true,
                            ) {
                                bot_cvars_dirty = true;
                            }

                            let enabled = self.include_bots;
                            let txt_col = if enabled {
                                tc.palette.base_text
                            } else {
                                tc.palette.dim_text
                            };

                            let qty_lbl = loc_or(
                                loc_ref,
                                "#Cstrike_Bot_NumberOfBots",
                                "Number of CPU players",
                            );
                            paint_tracker_label_rect(
                                ui.painter(),
                                runtime,
                                &tc,
                                page_sub(28.0, 36.0, 180.0, 24.0),
                                &qty_lbl,
                                "Default",
                                TextAlignment::West,
                                txt_col,
                                false,
                                true,
                            );
                            if draw_tracker_text_entry_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_quota",
                                page_sub(220.0, 36.0, 64.0, 24.0),
                                &mut self.bot_quota_buf,
                                false,
                                true,
                                enabled,
                            ) {
                                bot_cvars_dirty = true;
                            }

                            let diff_lbl = loc_or(loc_ref, "#Cstrike_Bot_Difficulty", "Difficulty");
                            paint_tracker_label_rect(
                                ui.painter(),
                                runtime,
                                &tc,
                                page_sub(28.0, 62.0, 160.0, 22.0),
                                &diff_lbl,
                                "DefaultBold",
                                TextAlignment::West,
                                if enabled {
                                    tc.palette.bright_control_text
                                } else {
                                    tc.palette.dim_text
                                },
                                false,
                                true,
                            );
                            for (idx, &(val, lbl)) in BOT_DIFFICULTIES.iter().enumerate() {
                                let token = format!("#Cstrike_Bot_Difficulty{val}");
                                let lbl = loc_or(loc_ref, &token, lbl);
                                if draw_tracker_radio_button_rect(
                                    ui,
                                    runtime,
                                    &tc,
                                    &format!("ng_bot_diff_{val}"),
                                    page_sub(21.0 + idx as f32 * 100.0, 86.0, 98.0, 22.0),
                                    self.bot_difficulty == val,
                                    &lbl,
                                    enabled,
                                ) {
                                    self.bot_difficulty = val;
                                    bot_cvars_dirty = true;
                                }
                            }

                            let div_r = page_sub(28.0, 114.0, 380.0, 2.0);
                            ui.painter().rect_filled(
                                Rect::from_min_size(div_r.min, Vec2::new(div_r.width(), 1.0)),
                                0.0,
                                tc.palette.border_dark,
                            );
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    Pos2::new(div_r.left(), div_r.top() + 1.0),
                                    Vec2::new(div_r.width(), 1.0),
                                ),
                                0.0,
                                tc.palette.border_bright,
                            );

                            paint_tracker_label_rect(
                                ui.painter(),
                                runtime,
                                &tc,
                                page_sub(28.0, 296.0, 170.0, 24.0),
                                &loc_or(loc_ref, "#CStrike_Bot_JoinTeam", "Bots Join Team"),
                                "Default",
                                TextAlignment::West,
                                txt_col,
                                false,
                                true,
                            );
                            let team_items: Vec<String> = BOT_JOIN_TEAMS
                                .iter()
                                .map(|(_, l)| (*l).to_string())
                                .collect();
                            if draw_tracker_combo_box_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_team",
                                page_sub(220.0, 296.0, 176.0, 24.0),
                                &team_items,
                                &mut self.bot_join_team_idx,
                                enabled,
                            ) {
                                bot_cvars_dirty = true;
                            }

                            let chatter_lbl =
                                loc_or(loc_ref, "#Cstrike_Bot_Chatter", "Bot Radio Chatter");
                            paint_tracker_label_rect(
                                ui.painter(),
                                runtime,
                                &tc,
                                page_sub(28.0, 320.0, 170.0, 24.0),
                                &chatter_lbl,
                                "Default",
                                TextAlignment::West,
                                txt_col,
                                false,
                                true,
                            );
                            let chatter_items: Vec<String> = BOT_CHATTER_MODES
                                .iter()
                                .map(|(_, l)| (*l).to_string())
                                .collect();
                            if draw_tracker_combo_box_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_chatter",
                                page_sub(220.0, 320.0, 176.0, 24.0),
                                &chatter_items,
                                &mut self.bot_chatter_idx,
                                enabled,
                            ) {
                                bot_cvars_dirty = true;
                            }

                            let prefix_lbl =
                                loc_or(loc_ref, "#CStrike_Bot_NamePrefix", "Bot Name Prefix");
                            paint_tracker_label_rect(
                                ui.painter(),
                                runtime,
                                &tc,
                                page_sub(28.0, 344.0, 170.0, 22.0),
                                &prefix_lbl,
                                "Default",
                                TextAlignment::West,
                                txt_col,
                                false,
                                true,
                            );
                            if draw_tracker_text_entry_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_prefix",
                                page_sub(220.0, 344.0, 176.0, 22.0),
                                &mut self.bot_prefix_buf,
                                false,
                                false,
                                enabled,
                            ) {
                                bot_cvars_dirty = true;
                            }

                            if draw_tracker_check_button_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_after_player",
                                page_sub(21.0, 250.0, 340.0, 22.0),
                                &mut self.bot_join_after_player,
                                &loc_or(
                                    loc_ref,
                                    "#CStrike_Bot_JoinAfterPlayer",
                                    "Bots join after a player joins",
                                ),
                                enabled,
                            ) {
                                bot_cvars_dirty = true;
                            }
                            let defer_lbl =
                                loc_or(loc_ref, "#Cstrike_Bot_Defer", "Bots defer goals to humans");
                            if draw_tracker_check_button_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_defer",
                                page_sub(21.0, 272.0, 340.0, 22.0),
                                &mut self.bot_defer_to_human,
                                &defer_lbl,
                                enabled,
                            ) {
                                bot_cvars_dirty = true;
                            }
                            let rogue_lbl =
                                loc_or(loc_ref, "#CStrike_Bot_GoRogue", "Bots can go rogue");
                            if draw_tracker_check_button_rect(
                                ui,
                                runtime,
                                &tc,
                                "ng_bot_rogues",
                                page_sub(21.0, 120.0, 340.0, 22.0),
                                &mut self.bot_allow_rogues,
                                &rogue_lbl,
                                enabled,
                            ) {
                                bot_cvars_dirty = true;
                            }

                            let allow_lbl =
                                loc_or(loc_ref, "#CStrike_Bot_AllowWeapon", "Bots can use");
                            paint_tracker_label_rect(
                                ui.painter(),
                                runtime,
                                &tc,
                                page_sub(28.0, 146.0, 200.0, 18.0),
                                &allow_lbl,
                                "DefaultBold",
                                TextAlignment::West,
                                txt_col,
                                false,
                                true,
                            );
                            for (idx, (cvar, token, fallback)) in
                                BOT_WEAPON_CLASSES.iter().enumerate()
                            {
                                let lbl = loc_or(loc_ref, token, fallback);
                                let col_x = if idx % 2 == 0 { 21.0 } else { 230.0 };
                                let row_y = 166.0 + (idx / 2) as f32 * 20.0;
                                if draw_tracker_check_button_rect(
                                    ui,
                                    runtime,
                                    &tc,
                                    &format!("ng_{cvar}"),
                                    page_sub(col_x, row_y, 200.0, 20.0),
                                    &mut self.bot_allow_weapons[idx],
                                    &lbl,
                                    enabled,
                                ) {
                                    bot_cvars_dirty = true;
                                }
                            }
                        }
                    }

                    // Bottom buttons: Start (`283, 427, 72, 24 * s`) & Cancel (`363, 427, 72, 24 * s`)
                    let start_r = Rect::from_min_size(
                        dlg_min + Vec2::new((283.0 * s).round(), (427.0 * s).round()),
                        Vec2::new((72.0 * s).round(), (24.0 * s).round()),
                    );
                    let cancel_r = Rect::from_min_size(
                        dlg_min + Vec2::new((363.0 * s).round(), (427.0 * s).round()),
                        Vec2::new((72.0 * s).round(), (24.0 * s).round()),
                    );
                    if draw_tracker_button_rect(
                        ui,
                        runtime,
                        &tc,
                        "ng_start_btn",
                        start_r,
                        &start_lbl,
                        TextAlignment::West,
                        true,
                        true,
                    )
                    .clicked()
                    {
                        bot_cvars_dirty = true;
                        let chosen = if self.new_game_map_idx == 0 {
                            self.random_map_counter = self.random_map_counter.wrapping_add(1);
                            let time_bits = ctx.input(|i| (i.time * 1000.0) as u64);
                            let seed = time_bits.wrapping_add(self.random_map_counter);
                            pick_random_classic_map(available_maps, seed)
                        } else {
                            available_maps
                                .get(self.new_game_map_idx - 1)
                                .cloned()
                                .unwrap_or_else(|| self.selected_map.clone())
                        };
                        self.selected_map = chosen.clone();
                        out.actions.push(EngineAction::LoadMap(chosen));
                        close_now = true;
                    }
                    if draw_tracker_button_rect(
                        ui,
                        runtime,
                        &tc,
                        "ng_cancel_btn",
                        cancel_r,
                        &cancel_lbl,
                        TextAlignment::West,
                        false,
                        true,
                    )
                    .clicked()
                    {
                        close_now = true;
                    }
                });
            if bot_cvars_dirty {
                self.sync_bot_cvars(cvars);
            }
            if close_now {
                self.new_game_open = false;
                self.new_game_was_open = false;
            }
        } else {
            self.new_game_was_open = false;
        }

        // 4. `Find Servers` full 6-tab VGUI2 Server Browser window (`DialogServerBrowser.res`)
        if self.find_servers_open {
            self.server_browser.open = true;
            let sb_ctx = ServerBrowserRenderCtx {
                vfs: m.vfs,
                loc: m.loc.or(self.loc.as_ref()),
                palette,
                steam_icon: m.steam_icon,
            };
            if let Some(addr) = self.server_browser.show(ctx, runtime, &sb_ctx) {
                out.actions.push(EngineAction::Connect(addr));
            }
            if !self.server_browser.open {
                self.find_servers_open = false;
            }
        } else {
            // The dialog is gone: a running A2S refresh must not keep querying in the background.
            self.server_browser.stop_refresh();
        }

        out
    }

    fn sync_bot_cvars(&self, cvars: &mut CVarRegistry) {
        let quota = if self.include_bots {
            self.bot_quota_buf
                .trim()
                .parse::<i32>()
                .unwrap_or(9)
                .clamp(1, 31)
        } else {
            0
        };
        set_or_register(cvars, "bot_quota", &quota.to_string());
        set_or_register(
            cvars,
            "bot_difficulty",
            &self.bot_difficulty.clamp(0, 3).to_string(),
        );
        let team = BOT_JOIN_TEAMS
            .get(self.bot_join_team_idx)
            .map_or("any", |(v, _)| *v);
        set_or_register(cvars, "bot_join_team", team);
        let chatter = BOT_CHATTER_MODES
            .get(self.bot_chatter_idx)
            .map_or("normal", |(v, _)| *v);
        set_or_register(cvars, "bot_chatter", chatter);
        set_or_register(
            cvars,
            "bot_join_after_player",
            if self.bot_join_after_player { "1" } else { "0" },
        );
        set_or_register(cvars, "bot_prefix", self.bot_prefix_buf.trim());
        let b = |v: bool| if v { "1" } else { "0" };
        set_or_register(cvars, "bot_defer_to_human", b(self.bot_defer_to_human));
        set_or_register(cvars, "bot_allow_rogues", b(self.bot_allow_rogues));
        for (on, (name, _, _)) in self.bot_allow_weapons.iter().zip(BOT_WEAPON_CLASSES) {
            set_or_register(cvars, name, b(*on));
        }
    }
}

/// Reads the bot-page controls that are plain cvar mirrors (`bot_prefix`, `bot_defer_to_human`,
/// `bot_allow_rogues`, the eight `bot_allow_*` weapon checks).
fn load_extra_bot_cvars(
    cvars: &CVarRegistry,
    prefix: &mut String,
    defer_to_human: &mut bool,
    allow_rogues: &mut bool,
    allow_weapons: &mut [bool; BOT_WEAPON_CLASSES.len()],
) {
    *prefix = cvars.get_str("bot_prefix").to_string();
    let flag = |name: &str| cvars.get(name).is_none_or(|v| v.as_bool());
    *defer_to_human = flag("bot_defer_to_human");
    *allow_rogues = flag("bot_allow_rogues");
    for (slot, (name, _, _)) in allow_weapons.iter_mut().zip(BOT_WEAPON_CLASSES) {
        *slot = flag(name);
    }
}

fn set_or_register(cvars: &mut CVarRegistry, name: &str, value: &str) {
    if !cvars.set(name, value) {
        cvars.register(name, value, cs_cvar::CVarFlags::ARCHIVE, "");
    }
}

/// Runs one `GameMenu.res` row command. `Quit` raises the GameUI `QuitConfirmation` box
/// (`EngineAction::QuitPrompt`, answered by OK/Cancel) instead of exiting outright.
fn run_game_menu_command(
    new_game_open: &mut bool,
    find_servers_open: &mut bool,
    server_browser: &mut ServerBrowserUi,
    command: &str,
    cvars: &mut CVarRegistry,
    out: &mut MenuCommands,
) {
    match command {
        "ResumeGame" => out.resume_game = true,
        "Disconnect" => out.actions.push(EngineAction::Disconnect),
        "OpenPlayerListDialog" => out.open_player_list = true,
        "OpenCreateMultiplayerGameDialog" => *new_game_open = true,
        "OpenServerBrowser" => {
            *find_servers_open = true;
            server_browser.open = true;
        }
        "OpenOptionsDialog" => out.open_options = true,
        "Quit" => out.actions.push(EngineAction::QuitPrompt),
        cmd => {
            if let Some(rest) = cmd.strip_prefix("engine ") {
                out.actions.extend(cvars.execute_script(rest));
            }
        }
    }
}

/// Retail `CGameMenu::UpdateMenuItemState`: `OnlyInGame` rows need a running game, `notmulti`
/// rows hide in a multiplayer game and `notsingle` rows (`Disconnect`, `PlayerList`) hide
/// outside one. A running CS game is always multiplayer, so `in_game` doubles as the flag.
pub fn game_menu_entry_visible(e: &GameMenuEntry, in_game: bool) -> bool {
    !(e.only_in_game && !in_game) && !(e.not_multi && in_game) && !(e.not_single && !in_game)
}

/// Text colour of a game-menu row: the pressed row uses `DepressedMenuColor`, a hovered/armed
/// row `ArmedMenuColor`, any other `MenuColor` (`Button::GetButtonFgColor`).
fn menu_item_text_color(
    pressed: bool,
    lit: bool,
    menu: Color32,
    armed: Color32,
    depressed: Color32,
) -> Color32 {
    if pressed {
        depressed
    } else if lit {
        armed
    } else {
        menu
    }
}

/// One game-menu row (`TrackerScheme`: `MenuLarge` text in `MenuColor`, the armed row in
/// `ArmedMenuColor` over an additive `MenuBlurLarge` glow in `BlurMenuColor`). The row is
/// `pitch` tall and the text baseline sits three quarters down it; fonts scale with `s`.
/// Returns `(clicked, hovered)`.
#[allow(clippy::too_many_arguments)]
fn menu_item_vgui(
    ui: &mut egui::Ui,
    runtime: &mut VguiRuntime,
    vfs: Option<&Vfs>,
    id_salt: &str,
    label: &str,
    s: f32,
    pitch: f32,
    armed: bool,
) -> (bool, bool) {
    let ctx = ui.ctx().clone();
    // `MenuLarge`/`MenuBlurLarge` drawn at `tall * MENU_FONT_FACTOR * s` pixels. The factor is
    // measured: the original's item widths are 0.775 of a `tall`-28 rasterization here
    // ("Find servers" 117 vs 149 px, "Options" 72 vs 94, "Quit" 40 vs 52 at 1280x800).
    const MENU_FONT_FACTOR: f32 = 0.775;
    let screen_h = 480;
    let scale_fonts = false;
    let mut tracker_fonts = runtime.tracker_scheme.fonts.clone();
    for name in ["menularge", "menublurlarge"] {
        if let Some(variants) = tracker_fonts.fonts.get_mut(name) {
            for v in variants.iter_mut() {
                v.tall = (v.tall * MENU_FONT_FACTOR * s).round();
            }
        }
    }
    let scheme_color = |runtime: &VguiRuntime, name: &str, fallback: [u8; 4]| {
        let c = runtime
            .tracker_scheme
            .resolve_color(name)
            .unwrap_or(fallback);
        Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3])
    };
    let menu_color = scheme_color(runtime, "MenuColor", [238, 174, 0, 255]);
    let armed_color = scheme_color(runtime, "ArmedMenuColor", [255, 186, 0, 255]);
    let blur_color = scheme_color(runtime, "BlurMenuColor", [255, 178, 67, 255]);
    let depressed_color = scheme_color(runtime, "DepressedMenuColor", [192, 186, 80, 255]);
    let measured = runtime.font_atlas.measure_text_scaled(
        &ctx,
        vfs,
        &tracker_fonts,
        "tracker",
        "MenuLarge",
        screen_h,
        label,
        scale_fonts,
    );
    let desired = Vec2::new(measured.x.max(40.0) + 4.0, pitch);
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    runtime.track_interactive(id_salt, &response);
    let hovered = response.hovered();
    let lit = armed || hovered;
    let pressed = response.is_pointer_button_down_on();
    // Text box: its bottom is the baseline (three quarters down the row) plus the descent.
    let baseline = rect.min.y + pitch * 0.75;
    let text_rect = Rect::from_min_max(
        Pos2::new(rect.min.x, baseline - measured.y),
        Pos2::new(rect.max.x, baseline + measured.y * 0.22),
    );
    let opts = VguiTextDrawOpts {
        align: TextAlignment::SouthWest,
        process_hotkey: false,
        proportional_scale: scale_fonts,
    };
    if lit {
        // Additive glow (`MenuBlurLarge`: blur 5, additive): a premultiplied colour with zero
        // alpha adds onto what is under it. Gaussian taps (sigma = radius / 2) whose weights sum
        // to 1.6, so the glyph cores saturate to the bright yellow the original shows on the
        // armed row (measured 255 255 28 over `ArmedMenuColor` text).
        let radius = (5.0 * s).round().max(1.0) as i32;
        let sigma = radius as f32 * 0.5;
        let mut taps = Vec::new();
        let mut total = 0.0f32;
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                let w = (-((dx * dx + dy * dy) as f32) / (2.0 * sigma * sigma)).exp();
                taps.push((dx, dy, w));
                total += w;
            }
        }
        for (dx, dy, w) in taps {
            let k = 1.6 * w / total;
            if k < 0.004 {
                continue;
            }
            let glow = Color32::from_rgba_premultiplied(
                (f32::from(blur_color.r()) * k).round() as u8,
                (f32::from(blur_color.g()) * k).round() as u8,
                (f32::from(blur_color.b()) * k).round() as u8,
                0,
            );
            runtime.font_atlas.paint_text(
                ui.painter(),
                &ctx,
                vfs,
                &tracker_fonts,
                "tracker",
                "MenuBlurLarge",
                screen_h,
                text_rect.translate(Vec2::new(dx as f32, dy as f32)),
                label,
                glow,
                opts,
            );
        }
    }
    runtime.font_atlas.paint_text(
        ui.painter(),
        &ctx,
        vfs,
        &tracker_fonts,
        "tracker",
        "MenuLarge",
        screen_h,
        text_rect,
        label,
        menu_item_text_color(pressed, lit, menu_color, armed_color, depressed_color),
        opts,
    );
    (response.clicked(), hovered)
}

/// The menu when `resource/GameMenu.res` is missing (stock entries, same order).
fn fallback_game_menu() -> Vec<GameMenuEntry> {
    let e = |label: &str, command: &str, only_in_game: bool| GameMenuEntry {
        label: label.to_string(),
        command: command.to_string(),
        only_in_game,
        not_single: false,
        not_multi: false,
    };
    vec![
        e("#GameUI_GameMenu_ResumeGame", "ResumeGame", true),
        e("#GameUI_GameMenu_Disconnect", "Disconnect", true),
        e("#GameUI_GameMenu_PlayerList", "OpenPlayerListDialog", true),
        e("", "", true),
        e(
            "#GameUI_GameMenu_NewGame",
            "OpenCreateMultiplayerGameDialog",
            false,
        ),
        e("#GameUI_GameMenu_FindServers", "OpenServerBrowser", false),
        e("#GameUI_GameMenu_Options", "OpenOptionsDialog", false),
        e("#GameUI_GameMenu_Quit", "Quit", false),
    ]
}

fn loc_or(loc: Option<&LocalizationTable>, token: &str, fallback: &str) -> String {
    if let Some(l) = loc {
        let res = l.resolve(token);
        if !res.is_empty() && !res.starts_with('#') {
            return res.to_string();
        }
    }
    fallback.to_string()
}

fn cvar_edit_row(
    ui: &mut egui::Ui,
    rt: &mut VguiRuntime,
    tc: &TrackerCtx<'_>,
    cvars: &mut CVarRegistry,
    key: &str,
    label: &str,
) {
    let row_h = (24.0 * tc.scale).round();
    let row_w = ui.available_width().max(260.0);
    let label_w = (row_w * 0.56).round().max(120.0);
    let ctrl_w = (row_w - label_w - (8.0 * tc.scale).round()).max(90.0);
    let (row_r, _) = ui.allocate_exact_size(Vec2::new(row_w, row_h), Sense::hover());
    let lbl_r = Rect::from_min_size(row_r.min, Vec2::new(label_w, row_h));
    let ed_r = Rect::from_min_size(
        Pos2::new(
            row_r.left() + label_w + (6.0 * tc.scale).round(),
            row_r.top() + 1.0,
        ),
        Vec2::new(ctrl_w, (row_h - 2.0).max(18.0)),
    );
    paint_tracker_label_rect(
        ui.painter(),
        rt,
        tc,
        lbl_r,
        label,
        "Default",
        TextAlignment::West,
        tc.palette.base_text,
        false,
        true,
    );
    let mut val = cvars.get_str(key).to_string();
    if draw_tracker_text_entry_rect(
        ui,
        rt,
        tc,
        &format!("ng_cvar_{key}"),
        ed_r,
        &mut val,
        false,
        false,
        true,
    ) {
        cvars.set(key, val);
    }
    ui.add_space(2.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETAIL_GAME_MENU: &str = r##"
    "GameMenu"
    {
        "1" { "label" "#GameUI_GameMenu_ResumeGame" "command" "ResumeGame" "OnlyInGame" "1" }
        "2" { "label" "#GameUI_GameMenu_Disconnect" "command" "Disconnect" "OnlyInGame" "1" "notsingle" "1" }
        "4" { "label" "#GameUI_GameMenu_PlayerList" "command" "OpenPlayerListDialog" "OnlyInGame" "1" "notsingle" "1" }
        "9" { "label" "#GameUI_GameMenu_NewGame" "command" "OpenCreateMultiplayerGameDialog" }
        "12" { "label" "#GameUI_GameMenu_Quit" "command" "Quit" }
    }
    "##;

    #[test]
    fn gap_166_quit_row_raises_the_confirmation_prompt_not_an_immediate_quit() {
        let mut ui = MainMenuUi::default();
        let mut cvars = CVarRegistry::new_with_defaults();
        let mut out = MenuCommands {
            actions: Vec::new(),
            open_options: false,
            open_player_list: false,
            open_demo_player: false,
            resume_game: false,
        };
        ui.dispatch_game_menu_command("Quit", &mut cvars, &mut out);
        assert_eq!(out.actions, vec![EngineAction::QuitPrompt]);
        ui.dispatch_game_menu_command("Disconnect", &mut cvars, &mut out);
        ui.dispatch_game_menu_command("OpenPlayerListDialog", &mut cvars, &mut out);
        assert_eq!(out.actions.last(), Some(&EngineAction::Disconnect));
        assert!(out.open_player_list);
    }

    #[test]
    fn gap_166_notsingle_rows_follow_the_in_game_state() {
        let entries = GameMenuEntry::parse(RETAIL_GAME_MENU);
        let cmds = |in_game: bool| -> Vec<&str> {
            entries
                .iter()
                .filter(|e| game_menu_entry_visible(e, in_game))
                .map(|e| e.command.as_str())
                .collect()
        };
        assert_eq!(
            cmds(true),
            [
                "ResumeGame",
                "Disconnect",
                "OpenPlayerListDialog",
                "OpenCreateMultiplayerGameDialog",
                "Quit"
            ]
        );
        assert_eq!(cmds(false), ["OpenCreateMultiplayerGameDialog", "Quit"]);
        // `notsingle` alone (without OnlyInGame) hides outside a multiplayer game, `notmulti`
        // hides inside one.
        let only_single = GameMenuEntry {
            label: String::new(),
            command: "x".into(),
            only_in_game: false,
            not_single: true,
            not_multi: false,
        };
        assert!(!game_menu_entry_visible(&only_single, false));
        assert!(game_menu_entry_visible(&only_single, true));
        let only_multi = GameMenuEntry {
            not_single: false,
            not_multi: true,
            ..only_single
        };
        assert!(game_menu_entry_visible(&only_multi, false));
        assert!(!game_menu_entry_visible(&only_multi, true));
    }

    #[test]
    fn gap_166_pressed_row_uses_depressed_menu_color() {
        let m = Color32::from_rgb(200, 200, 200);
        let a = Color32::from_rgb(255, 255, 255);
        let d = Color32::from_rgb(192, 186, 80);
        assert_eq!(menu_item_text_color(true, true, m, a, d), d);
        assert_eq!(menu_item_text_color(false, true, m, a, d), a);
        assert_eq!(menu_item_text_color(false, false, m, a, d), m);
    }

    #[test]
    fn random_map_picks_mounted_classic_maps_and_bots_tab_writes_cvars() {
        let maps = vec![
            "fy_pool_day".to_string(),
            "de_inferno".to_string(),
            "cs_office".to_string(),
            "de_dust2".to_string(),
            "aim_map".to_string(),
        ];
        let picked0 = pick_random_classic_map(&maps, 0);
        let picked1 = pick_random_classic_map(&maps, 1);
        let picked2 = pick_random_classic_map(&maps, 2);
        assert_eq!(picked0, "de_inferno");
        assert_eq!(picked1, "cs_office");
        assert_eq!(picked2, "de_dust2");
        assert_eq!(pick_random_classic_map(&[], 0), "de_dust2");

        let mut cvars = CVarRegistry::new_with_defaults();
        let mut ui = MainMenuUi {
            include_bots: true,
            bot_quota_buf: "11".into(),
            bot_difficulty: 3,    // Expert
            bot_join_team_idx: 1, // CT
            bot_chatter_idx: 2,   // Radio
            bot_join_after_player: false,
            ..Default::default()
        };
        ui.sync_bot_cvars(&mut cvars);

        assert_eq!(cvars.get_i32("bot_quota"), 11);
        assert_eq!(cvars.get_i32("bot_difficulty"), 3);
        assert_eq!(cvars.get_str("bot_join_team"), "ct");
        assert_eq!(cvars.get_str("bot_chatter"), "radio");
        assert!(!cvars.get_bool("bot_join_after_player"));

        ui.include_bots = false;
        ui.sync_bot_cvars(&mut cvars);
        assert_eq!(cvars.get_i32("bot_quota"), 0);
    }

    /// One headless frame of the New Game dialog (1280x720 so the UI scale is exactly 1).
    fn new_game_frame(
        ctx: &egui::Context,
        ui: &mut MainMenuUi,
        rt: &mut VguiRuntime,
        cvars: &mut CVarRegistry,
        events: Vec<egui::Event>,
    ) {
        let maps = vec!["de_dust2".to_string()];
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |egui_ui| {
            let _ = ui.show(
                egui_ui.ctx(),
                rt,
                cvars,
                &MainMenuRenderCtx {
                    vfs: None,
                    loc: None,
                    available_maps: &maps,
                    in_game: false,
                    bg_texture: None,
                    steam_icon: None,
                    palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
                },
            );
        });
        out.textures_delta.clear();
    }

    /// Clicks at `sheet`-relative `(x, y)` of the New Game page (dialog centred at 1280x720:
    /// origin `(416, 130)`, page sheet at `+(5, 55)`).
    fn click_page(
        ctx: &egui::Context,
        ui: &mut MainMenuUi,
        rt: &mut VguiRuntime,
        cvars: &mut CVarRegistry,
        x: f32,
        y: f32,
    ) {
        let pos = Pos2::new(416.0 + 5.0 + x, 130.0 + 55.0 + y);
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        new_game_frame(ctx, ui, rt, cvars, vec![egui::Event::PointerMoved(pos)]);
        new_game_frame(ctx, ui, rt, cvars, vec![button(true)]);
        new_game_frame(ctx, ui, rt, cvars, vec![button(false)]);
    }

    #[test]
    fn gap_167_server_tab_shows_no_hidden_bot_widgets() {
        // Retail `CreateMultiplayerGameServerPage.res` keeps EnableBotsCheck / BotQuotaCombo /
        // SkillLevel* at `visible 0`: clicking where they used to be must change nothing.
        let ctx = egui::Context::default();
        let mut ui = MainMenuUi {
            new_game_open: true,
            new_game_tab: NewGameTab::Server,
            ..MainMenuUi::default()
        };
        let mut rt = VguiRuntime::new();
        let mut cvars = CVarRegistry::new_with_defaults();
        // Retail `bot_quota` defaults to 0; these pages are exercised with bots enabled.
        cvars.set("bot_quota", "9");
        new_game_frame(&ctx, &mut ui, &mut rt, &mut cvars, Vec::new());
        let quota_before = cvars.get_i32("bot_quota");
        let diff_before = cvars.get_i32("bot_difficulty");
        for y in (84..240).step_by(8) {
            for x in [30.0, 130.0, 230.0, 330.0] {
                click_page(&ctx, &mut ui, &mut rt, &mut cvars, x, y as f32);
            }
        }
        assert!(ui.include_bots);
        assert_eq!(ui.new_game_tab, NewGameTab::Server);
        assert_eq!(cvars.get_i32("bot_quota"), quota_before);
        assert_eq!(cvars.get_i32("bot_difficulty"), diff_before);
    }

    #[test]
    fn gap_167_server_tab_steam_networking_check_sits_at_the_retail_position() {
        let ctx = egui::Context::default();
        let mut ui = MainMenuUi {
            new_game_open: true,
            new_game_tab: NewGameTab::Server,
            ..MainMenuUi::default()
        };
        let mut rt = VguiRuntime::new();
        let mut cvars = CVarRegistry::new_with_defaults();
        cvars.set("sv_use_steam_networking", "1");
        new_game_frame(&ctx, &mut ui, &mut rt, &mut cvars, Vec::new());
        // `EnableSteamNetworkingCheck` is at (21, 83) 320x24 in the retail page.
        click_page(&ctx, &mut ui, &mut rt, &mut cvars, 30.0, 95.0);
        assert_eq!(cvars.get_str("sv_use_steam_networking"), "0");
    }

    #[test]
    fn gap_167_bots_tab_weapon_and_rogue_checks_write_their_cvars() {
        let ctx = egui::Context::default();
        let mut ui = MainMenuUi {
            new_game_open: true,
            new_game_tab: NewGameTab::Bots,
            ..MainMenuUi::default()
        };
        let mut rt = VguiRuntime::new();
        let mut cvars = CVarRegistry::new_with_defaults();
        // Retail `bot_quota` defaults to 0; these pages are exercised with bots enabled.
        cvars.set("bot_quota", "9");
        cvars.set("bot_defer_to_human", "1");
        new_game_frame(&ctx, &mut ui, &mut rt, &mut cvars, Vec::new());
        assert!(ui.bot_allow_weapons.iter().all(|w| *w));
        // Sniper Rifles: weapon index 6 -> left column, 4th row (y 166 + 3 * 20).
        click_page(&ctx, &mut ui, &mut rt, &mut cvars, 30.0, 236.0);
        assert_eq!(cvars.get_str("bot_allow_snipers"), "0");
        assert_eq!(cvars.get_str("bot_allow_pistols"), "1");
        // Machine guns: index 4 -> left column, 3rd row.
        click_page(&ctx, &mut ui, &mut rt, &mut cvars, 30.0, 216.0);
        assert_eq!(cvars.get_str("bot_allow_machine_guns"), "0");
        // Bots can go rogue (21, 120); weapon checks follow; join-after (21, 250) and defer (21, 272) come after them.
        click_page(&ctx, &mut ui, &mut rt, &mut cvars, 30.0, 130.0);
        assert_eq!(cvars.get_str("bot_allow_rogues"), "0");
        click_page(&ctx, &mut ui, &mut rt, &mut cvars, 30.0, 282.0);
        assert_eq!(cvars.get_str("bot_defer_to_human"), "0");
        click_page(&ctx, &mut ui, &mut rt, &mut cvars, 30.0, 260.0);
        assert_eq!(cvars.get_str("bot_join_after_player"), "0");
    }

    #[test]
    fn gap_167_bot_page_state_round_trips_through_the_cvars() {
        let mut cvars = CVarRegistry::new_with_defaults();
        cvars.set("bot_prefix", "[BOT]");
        cvars.set("bot_defer_to_human", "0");
        cvars.set("bot_allow_rogues", "0");
        cvars.set("bot_allow_shotguns", "0");
        cvars.set("bot_allow_shield", "0");
        let mut ui = MainMenuUi::default();
        load_extra_bot_cvars(
            &cvars,
            &mut ui.bot_prefix_buf,
            &mut ui.bot_defer_to_human,
            &mut ui.bot_allow_rogues,
            &mut ui.bot_allow_weapons,
        );
        assert_eq!(ui.bot_prefix_buf, "[BOT]");
        assert!(!ui.bot_defer_to_human && !ui.bot_allow_rogues);
        assert_eq!(
            ui.bot_allow_weapons,
            [true, false, true, true, true, true, true, false]
        );
        ui.bot_prefix_buf = "  ZZ ".into();
        ui.bot_allow_weapons[0] = false;
        ui.sync_bot_cvars(&mut cvars);
        assert_eq!(cvars.get_str("bot_prefix"), "ZZ");
        assert_eq!(cvars.get_str("bot_allow_pistols"), "0");
        assert_eq!(cvars.get_str("bot_allow_shotguns"), "0");
        assert_eq!(cvars.get_str("bot_allow_rifles"), "1");
    }
}
