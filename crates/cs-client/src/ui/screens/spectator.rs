//! `.res`-driven CS 1.6 Spectator letterbox & bottom control bar
//! (`Resource/UI/Spectator.res`, `BottomSpectator.res`, `spectatormenu.txt`, `ClientScheme.res`).

use crate::ui::vgui2::fallback_text::{FontSpec, HintedText};
use std::collections::BTreeMap;

use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_res::TextAlignment;
use cs_assets::vgui_scripts::{CommandMenuAction, CommandMenuItem, CommandMenuTree, TitlesTable};
use cs_clientcore::hud::HudState;
use cs_cvar::{CVarRegistry, EngineAction};
use cs_vfs::Vfs;
use egui::{Color32, Pos2, Rect, Stroke, Vec2};

use crate::ui::hud::HudSprites;
use crate::ui::vgui2::controls::draw_vgui_image_panel;
use crate::ui::vgui2::font_atlas::VguiTextDrawOpts;
use crate::ui::vgui2::runtime::{VguiRuntime, scheme_color_or};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpectatorMode {
    None = 0,
    ChaseLocked = 1,
    #[default]
    ChaseFree = 2,
    FreeLook = 3,
    FirstPerson = 4,
    MapOverviewFree = 5,
    MapOverviewChase = 6,
}

impl SpectatorMode {
    pub const ALL: [(Self, &'static str); 6] = [
        (Self::ChaseLocked, "Locked Chase Cam"),
        (Self::ChaseFree, "Free Chase Cam"),
        (Self::FreeLook, "Free Look"),
        (Self::FirstPerson, "First Person"),
        (Self::MapOverviewFree, "Free Overview Map"),
        (Self::MapOverviewChase, "Chase Overview Map"),
    ];

    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::ChaseLocked,
            2 => Self::ChaseFree,
            3 => Self::FreeLook,
            4 => Self::FirstPerson,
            5 => Self::MapOverviewFree,
            6 => Self::MapOverviewChase,
            _ => Self::ChaseFree,
        }
    }

    pub fn label(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(m, _)| *m == self)
            .map_or("Free Chase Cam", |(_, l)| *l)
    }

    /// `titles.txt` token of the camera mode (`OBS_*`, retail `CHudSpectator` /
    /// `CSpectatorGUI` mode text), localized through `cstrike_english.txt`.
    pub fn obs_token(self) -> &'static str {
        match self {
            Self::None => "#OBS_NONE",
            Self::ChaseLocked => "#OBS_CHASE_LOCKED",
            Self::ChaseFree => "#OBS_CHASE_FREE",
            Self::FreeLook => "#OBS_ROAMING",
            Self::FirstPerson => "#OBS_IN_EYE",
            Self::MapOverviewFree => "#OBS_MAP_FREE",
            Self::MapOverviewChase => "#OBS_MAP_CHASE",
        }
    }
}

/// Resolve a `#Token` through the localization table and `titles.txt`, falling back to `fallback`.
fn spec_loc(
    loc: Option<&LocalizationTable>,
    titles: Option<&TitlesTable>,
    token: &str,
    fallback: &str,
) -> String {
    if let Some(l) = loc {
        let r = l.resolve_with_titles(token, titles);
        if !r.is_empty() && !r.starts_with('#') {
            return r.to_string();
        }
    }
    if let Some(t) = titles
        && let Some(entry) = token.strip_prefix('#').and_then(|k| t.get(k))
        && !entry.text.is_empty()
        && !entry.text.starts_with('#')
    {
        return entry.text.clone();
    }
    fallback.to_string()
}

/// Camera-mode entries of retail `spectcammenu.txt`, in file order: `(label token, mode)` for
/// every `spec_mode N` command (the view combo of the bottom bar).
pub fn cam_menu_modes(tree: &CommandMenuTree) -> Vec<(String, SpectatorMode)> {
    flatten_spec_items(&tree.items)
        .into_iter()
        .filter_map(|it| {
            let mut parts = it.command.split_whitespace();
            if !parts.next()?.eq_ignore_ascii_case("spec_mode") {
                return None;
            }
            let n: i32 = parts.next()?.parse().ok()?;
            (1..=6)
                .contains(&n)
                .then(|| (it.label, SpectatorMode::from_i32(n)))
        })
        .collect()
}

/// `extrainfo` text of the top bar (client.dll `CSpectatorGUI::Update`, 0x100b0da0): the localized
/// `#Spec_Map` string (`"Map: %s1"` in `valve_english.txt`) constructed with the map name.
pub fn spectator_map_label(
    loc: Option<&LocalizationTable>,
    titles: Option<&TitlesTable>,
    map_name: &str,
) -> String {
    if map_name.is_empty() {
        return String::new();
    }
    let fmt = spec_loc(loc, titles, "#Spec_Map", "");
    let fmt = if fmt.contains("%s1") {
        fmt
    } else {
        "Map: %s1".to_string()
    };
    fmt.replace("%s1", map_name)
}

/// Text of the bottom-bar `playerlabel` while the menu is hidden: the observed player's name
/// (client.dll sets it from the player name when the target changes), empty without a target.
pub fn spectator_bottom_label(target: Option<&str>) -> String {
    target.unwrap_or_default().to_string()
}

/// One player card in the HLTV-style CT/T spectator sidebar (`spec_hud_bars 1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecSidebarPlayer {
    pub player_id: u8,
    pub slot_key: u8,
    pub name: String,
    pub team: String,
    pub alive: bool,
    pub health: i32,
    pub money: Option<i32>,
    pub armor: Option<i16>,
    pub has_helmet: bool,
    pub has_defuser: bool,
    pub has_c4: bool,
    pub is_vip: bool,
    pub weapon: Option<String>,
    pub frags: i16,
    pub deaths: i16,
    pub observed: bool,
}

/// Build CT and Terrorist sidebar player entries from `HudState` and entity weapon models.
pub fn collect_spec_sidebar_players(
    hud: &HudState,
    names: &BTreeMap<u8, String>,
    player_weapons: &BTreeMap<u8, String>,
    observed_target: u8,
) -> Vec<SpecSidebarPlayer> {
    let mut ct = Vec::new();
    let mut t = Vec::new();
    for (&player_id, score) in &hud.players {
        let team = if score.team.eq_ignore_ascii_case("CT") {
            "CT"
        } else if score.team.eq_ignore_ascii_case("TERRORIST") {
            "TERRORIST"
        } else if !score.team.is_empty() {
            continue;
        } else if score.team_id == 2 {
            "CT"
        } else if score.team_id == 1 {
            "TERRORIST"
        } else {
            continue;
        };
        let slot0 = player_id.saturating_sub(1);
        let name = names
            .get(&slot0)
            .cloned()
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| format!("Player {player_id}"));
        let alive = (score.attrib & 1) == 0;
        let has_c4 = (score.attrib & 2) != 0;
        let is_vip = (score.attrib & 4) != 0;
        let observed = observed_target != 0 && observed_target == player_id;
        let health = if !alive {
            0
        } else if let Some(&hp) = hud.player_health.get(&player_id) {
            hp.max(0)
        } else if observed && let Some((hp, _)) = hud.spec_health {
            i32::from(hp)
        } else {
            100
        };
        let money = hud.player_money.get(&player_id).copied();
        let (armor, has_helmet, has_defuser) = if observed {
            (
                (hud.armor > 0).then_some(hud.armor),
                hud.armor > 0 && hud.armor_type >= 1,
                (hud.item_status & 2) != 0,
            )
        } else {
            (None, false, false)
        };
        let weapon = player_weapons.get(&player_id).cloned();
        let entry = SpecSidebarPlayer {
            player_id,
            slot_key: 0,
            name,
            team: team.to_string(),
            alive,
            health,
            money,
            armor,
            has_helmet,
            has_defuser,
            has_c4,
            is_vip,
            weapon,
            frags: score.frags,
            deaths: score.deaths,
            observed,
        };
        if team == "CT" {
            ct.push(entry);
        } else {
            t.push(entry);
        }
    }
    let assign_keys = |list: &mut [SpecSidebarPlayer], start: usize| {
        for (idx, item) in list.iter_mut().enumerate() {
            let num = start + idx + 1;
            item.slot_key = if num == 10 { 0 } else { (num % 10) as u8 };
        }
    };
    let ct_len = ct.len();
    assign_keys(&mut ct, 0);
    assign_keys(&mut t, ct_len);
    ct.extend(t);
    ct
}

#[derive(Default)]
pub struct SpectatorRenderCtx<'a> {
    pub vfs: Option<&'a Vfs>,
    pub loc: Option<&'a LocalizationTable>,
    pub titles: Option<&'a TitlesTable>,
    /// Current map (`Map: <name>` extra-info label at the top right).
    pub map_name: &'a str,
    pub ct_score: i16,
    pub t_score: i16,
    pub round_timer_secs: u32,
    pub players: &'a [(u8, String)],
    pub spec_health: Option<(u8, u8)>,
    pub sidebar_players: &'a [SpecSidebarPlayer],
    pub hud_sprites: Option<&'a HudSprites>,
    /// Skip the top/bottom letterbox bars (e.g. POV `.dem` playback with `spec_hud_bars 1`).
    pub suppress_letterbox: bool,
}

pub struct SpectatorVguiUi {
    pub menu_visible: bool,
    pub mode: SpectatorMode,
    pub target_index: usize,
    pub settings_popup: bool,
    pub player_popup: bool,
    pub view_popup: bool,
    spec_menu_tree: Option<CommandMenuTree>,
    /// Retail `spectcammenu.txt` (view combo entries).
    cam_menu_tree: Option<CommandMenuTree>,
}

impl Default for SpectatorVguiUi {
    fn default() -> Self {
        Self {
            menu_visible: false,
            mode: SpectatorMode::ChaseFree,
            target_index: 0,
            settings_popup: false,
            player_popup: false,
            view_popup: false,
            spec_menu_tree: None,
            cam_menu_tree: None,
        }
    }
}

impl SpectatorVguiUi {
    pub fn load_assets(&mut self, vfs: &Vfs) {
        self.spec_menu_tree = CommandMenuTree::load(vfs, "spectatormenu.txt");
        self.cam_menu_tree = CommandMenuTree::load(vfs, "spectcammenu.txt");
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        cvars: &mut CVarRegistry,
        s: &SpectatorRenderCtx<'_>,
    ) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if let Some(v) = s.vfs {
            runtime.load_res(v, "resource/UI/Spectator.res");
            runtime.load_res(v, "resource/UI/BottomSpectator.res");
        }

        let screen = ctx.content_rect();
        let screen_h = screen.height().round().max(480.0) as u32;
        let sy = (screen.height() / 480.0).max(0.5);

        // `CSpectatorGUI` (`FUN_100aff00`): topbar / bottombar height = `GetProportionalScaledValue(64)`
        // (`107 px` at 1280x800, `80 px` at 800x600), translucent black fill, no orange edge lines.
        let bar_h = (64.0 * sy).round();
        let top_rect = Rect::from_min_size(screen.min, Vec2::new(screen.width(), bar_h));
        let bot_rect = Rect::from_min_size(
            Pos2::new(screen.left(), screen.bottom() - bar_h),
            Vec2::new(screen.width(), bar_h),
        );

        if cvars.get_bool("spec_hud_bars") && !s.sidebar_players.is_empty() {
            let side_top = if s.suppress_letterbox {
                screen.top() + (72.0 * sy).round()
            } else {
                top_rect.bottom() + (10.0 * sy).round()
            };
            let side_bottom = if s.suppress_letterbox {
                screen.bottom() - (72.0 * sy).round()
            } else {
                bot_rect.top() - (10.0 * sy).round()
            };
            draw_spec_hud_bars(
                ctx,
                screen,
                side_top,
                side_bottom,
                sy,
                s.sidebar_players,
                s.hud_sprites,
                &mut actions,
            );
        }

        if s.suppress_letterbox {
            return actions;
        }

        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Middle,
            egui::Id::unique("cs16_spectator_letterbox"),
        ));
        let border_col = scheme_color_or(
            &runtime.client_scheme,
            "BorderBright",
            Color32::from_rgba_unmultiplied(188, 112, 0, 160),
        );
        let amber = scheme_color_or(
            &runtime.client_scheme,
            "ControlText",
            Color32::from_rgb(255, 176, 0),
        );

        painter.rect_filled(top_rect, 0.0, Color32::from_black_alpha(205));
        painter.rect_filled(bot_rect, 0.0, Color32::from_black_alpha(205));

        let client_fonts = runtime.client_scheme.fonts.clone();
        let loc_lbl = |token: &str, fb: &str| -> String { spec_loc(s.loc, s.titles, token, fb) };

        // `Spectator.res` right-anchored proportional coords (`rN = screen.right - N * sy`).
        let top_r = |r_off: f32, y: f32, w: f32, h: f32| -> Rect {
            Rect::from_min_size(
                Pos2::new(
                    (screen.right() - r_off * sy).round(),
                    (screen.top() + y * sy).round(),
                ),
                Vec2::new((w * sy).round().max(1.0), (h * sy).round().max(1.0)),
            )
        };
        let ct_lbl_rect = top_r(233.0, 12.0, 150.0, 14.0);
        let ct_val_rect = top_r(80.0, 12.0, 16.0, 14.0);
        let t_lbl_rect = top_r(233.0, 24.0, 150.0, 14.0);
        let t_val_rect = top_r(80.0, 24.0, 16.0, 14.0);
        let div_rect = top_r(64.0, 12.0, 1.0, 30.0);
        let timer_img_rect = top_r(56.0, 26.0, 12.0, 12.0);
        let timer_lbl_rect = top_r(42.0, 24.0, 40.0, 14.0);

        let ct_text = loc_lbl("#Cstrike_Spec_CT_Score", "Counter-Terrorists :");
        let t_text = loc_lbl("#Cstrike_Spec_Ter_Score", "Terrorists :");
        let timer_text = format!("{}:{:02}", s.round_timer_secs / 60, s.round_timer_secs % 60);
        for (rect, txt, align) in [
            (ct_lbl_rect, ct_text.as_str(), TextAlignment::East),
            (t_lbl_rect, t_text.as_str(), TextAlignment::East),
            (timer_lbl_rect, timer_text.as_str(), TextAlignment::West),
        ] {
            runtime.font_atlas.paint_text(
                &painter,
                ctx,
                s.vfs,
                &client_fonts,
                "client",
                "DefaultSmall",
                screen_h,
                rect,
                txt,
                amber,
                VguiTextDrawOpts {
                    align,
                    process_hotkey: false,
                    proportional_scale: false,
                },
            );
        }
        for (rect, val) in [(ct_val_rect, s.ct_score), (t_val_rect, s.t_score)] {
            runtime.font_atlas.paint_text(
                &painter,
                ctx,
                s.vfs,
                &client_fonts,
                "client",
                "DefaultSmall",
                screen_h,
                Rect::from_min_size(rect.min, Vec2::new(rect.width().max(24.0), rect.height())),
                &val.to_string(),
                amber,
                VguiTextDrawOpts {
                    align: TextAlignment::West,
                    process_hotkey: false,
                    proportional_scale: false,
                },
            );
        }
        painter.rect_filled(
            Rect::from_min_size(div_rect.min, Vec2::new(1.0, div_rect.height())),
            0.0,
            border_col,
        );
        if let Some(tex) = runtime.ensure_texture(ctx, s.vfs, "gfx/vgui/timer") {
            draw_vgui_image_panel(&painter, timer_img_rect, Some(&tex), amber);
        }

        // `extrainfo` (top right): `Map: <name>`, right-aligned to the 12-unit margin.
        let map_text = spectator_map_label(s.loc, s.titles, s.map_name);
        if !map_text.is_empty() {
            // `Spectator.res` `extrainfo`: `r56, 12, 44 x 15`, west aligned.
            let rect = top_r(56.0, 12.0, 44.0, 15.0);
            runtime.font_atlas.paint_text(
                &painter,
                ctx,
                s.vfs,
                &client_fonts,
                "client",
                "DefaultSmall",
                screen_h,
                rect,
                &map_text,
                amber,
                VguiTextDrawOpts {
                    align: TextAlignment::West,
                    process_hotkey: false,
                    proportional_scale: false,
                },
            );
        }

        if !self.menu_visible {
            // `bottombarblank`: the bar stays empty except for the `playerlabel` (`c-175`, 350 x 26)
            // holding the observed player's name.
            let target = (!s.players.is_empty()).then(|| {
                let idx = self.target_index.min(s.players.len() - 1);
                s.players[idx].1.as_str()
            });
            let label = spectator_bottom_label(target);
            if !label.is_empty() {
                let bar_painter = ctx.layer_painter(egui::LayerId::new(
                    egui::Order::Middle,
                    egui::Id::unique("cs16_spectator_bottom_text"),
                ));
                let lbl_rect = Rect::from_min_size(
                    Pos2::new(
                        (bot_rect.center().x - 175.0 * sy).round(),
                        bot_rect.top() + (12.0 * sy).round(),
                    ),
                    Vec2::new((350.0 * sy).round(), (26.0 * sy).round()),
                );
                runtime.font_atlas.paint_text(
                    &bar_painter,
                    ctx,
                    s.vfs,
                    &client_fonts,
                    "client",
                    "DefaultSmall",
                    screen_h,
                    lbl_rect,
                    &label,
                    amber,
                    VguiTextDrawOpts {
                        align: TextAlignment::Center,
                        process_hotkey: false,
                        proportional_scale: false,
                    },
                );
            }
            let toggle_hit = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Middle,
                egui::Id::unique("cs16_spec_bot_hit"),
            ));
            let _ = toggle_hit;
            egui::Area::new(egui::Id::unique("cs16_spectator_bottom_toggle"))
                .order(egui::Order::Middle)
                .fixed_pos(bot_rect.min)
                .show(ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(bot_rect.size(), egui::Sense::click());
                    if resp.clicked() {
                        self.menu_visible = true;
                    }
                });
            return actions;
        }

        let sx = (screen.width() / 640.0).max(0.5);
        let bottom_doc = runtime.doc("resource/UI/BottomSpectator.res").cloned();
        let bot_rect_of = |field: &str, fb: Rect| -> Rect {
            if let Some(ref doc) = bottom_doc
                && let Some(spec) = doc.find(field)
            {
                let x = spec
                    .xpos
                    .resolve_pos(bot_rect.left(), bot_rect.width(), sx.min(sy));
                let y = bot_rect.top()
                    + match spec.ypos {
                        cs_assets::vgui_res::VguiCoord::Abs(v) => v * sy,
                        other => other.resolve_pos(0.0, bot_rect.height(), sy),
                    };
                let w = spec
                    .wide
                    .resolve_size(x - bot_rect.left(), bot_rect.width(), sx);
                let h = spec.tall.resolve_size(0.0, bot_rect.height(), sy);
                return Rect::from_min_size(Pos2::new(x, y), Vec2::new(w.max(18.0), h.max(18.0)));
            }
            fb
        };

        let r_settings = bot_rect_of(
            "settingscombo",
            Rect::from_min_size(
                Pos2::new(bot_rect.left() + 8.0, bot_rect.top() + 20.0),
                Vec2::new(135.0, 22.0),
            ),
        );
        let r_prev = bot_rect_of(
            "playerprev",
            Rect::from_min_size(
                Pos2::new(bot_rect.center().x - 175.0, bot_rect.top() + 20.0),
                Vec2::new(22.0, 22.0),
            ),
        );
        let r_player = bot_rect_of(
            "playercombo",
            Rect::from_min_size(
                Pos2::new(bot_rect.center().x - 150.0, bot_rect.top() + 20.0),
                Vec2::new(300.0, 22.0),
            ),
        );
        let r_next = bot_rect_of(
            "playernext",
            Rect::from_min_size(
                Pos2::new(bot_rect.center().x + 155.0, bot_rect.top() + 20.0),
                Vec2::new(22.0, 22.0),
            ),
        );
        let r_view = bot_rect_of(
            "viewcombo",
            Rect::from_min_size(
                Pos2::new(bot_rect.right() - 144.0, bot_rect.top() + 20.0),
                Vec2::new(135.0, 22.0),
            ),
        );

        let view_label = loc_lbl(self.mode.obs_token(), self.mode.label());
        let target_label = if s.players.is_empty() {
            "Spectating".to_string()
        } else {
            let idx = self.target_index.min(s.players.len() - 1);
            let (slot, name) = &s.players[idx];
            if let Some((hp, tgt)) = s.spec_health
                && (tgt == 0 || tgt == *slot)
            {
                format!("{name} ({hp})")
            } else {
                name.clone()
            }
        };

        egui::Area::new(egui::Id::unique("cs16_spectator_bottom_controls"))
            .order(egui::Order::Foreground)
            .fixed_pos(bot_rect.min)
            .show(ctx, |ui| {
                ui.set_min_size(bot_rect.size());
                let opt_label = loc_lbl("#Valve_Settings", "Options");
                if runtime
                    .draw_client_button(
                        ui,
                        ctx,
                        s.vfs,
                        "spec_settings_btn",
                        r_settings,
                        &opt_label,
                        false,
                        true,
                        self.settings_popup,
                        "DefaultSmall",
                        TextAlignment::Center,
                        screen_h,
                    )
                    .clicked()
                {
                    self.settings_popup = !self.settings_popup;
                    self.player_popup = false;
                    self.view_popup = false;
                }
                if runtime
                    .draw_client_button(
                        ui,
                        ctx,
                        s.vfs,
                        "spec_prev_btn",
                        r_prev,
                        "<",
                        false,
                        !s.players.is_empty(),
                        false,
                        "DefaultSmall",
                        TextAlignment::Center,
                        screen_h,
                    )
                    .clicked()
                    && !s.players.is_empty()
                {
                    self.target_index = (self.target_index + s.players.len() - 1) % s.players.len();
                    actions.push(EngineAction::Forward(vec!["spec_prev".into()]));
                }
                if runtime
                    .draw_client_button(
                        ui,
                        ctx,
                        s.vfs,
                        "spec_player_btn",
                        r_player,
                        &target_label,
                        false,
                        !s.players.is_empty(),
                        self.player_popup,
                        "DefaultSmall",
                        TextAlignment::Center,
                        screen_h,
                    )
                    .clicked()
                    && !s.players.is_empty()
                {
                    self.player_popup = !self.player_popup;
                    self.settings_popup = false;
                    self.view_popup = false;
                }
                if runtime
                    .draw_client_button(
                        ui,
                        ctx,
                        s.vfs,
                        "spec_next_btn",
                        r_next,
                        ">",
                        false,
                        !s.players.is_empty(),
                        false,
                        "DefaultSmall",
                        TextAlignment::Center,
                        screen_h,
                    )
                    .clicked()
                    && !s.players.is_empty()
                {
                    self.target_index = (self.target_index + 1) % s.players.len();
                    actions.push(EngineAction::Forward(vec!["spec_next".into()]));
                }
                if runtime
                    .draw_client_button(
                        ui,
                        ctx,
                        s.vfs,
                        "spec_view_btn",
                        r_view,
                        &view_label,
                        false,
                        true,
                        self.view_popup,
                        "DefaultSmall",
                        TextAlignment::Center,
                        screen_h,
                    )
                    .clicked()
                {
                    self.view_popup = !self.view_popup;
                    self.settings_popup = false;
                    self.player_popup = false;
                }
            });

        if self.settings_popup {
            let popup_pos = Pos2::new(r_settings.left(), bot_rect.top() - 180.0);
            egui::Area::new(egui::Id::unique("cs16_spec_settings_popup"))
                .order(egui::Order::Foreground)
                .fixed_pos(popup_pos)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(0, 0, 0, 227))
                        .stroke(Stroke::new(1.0, border_col))
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            if let Some(ref tree) = self.spec_menu_tree {
                                let entries = flatten_spec_items(&tree.items);
                                for (idx, item) in entries.iter().enumerate() {
                                    let lbl = loc_lbl(&item.label, &item.label);
                                    let checked = item.is_toggle && cvars.get_bool(&item.command);
                                    let show_lbl = if checked { format!("[x] {lbl}") } else { lbl };
                                    let (rr, _) = ui.allocate_exact_size(
                                        Vec2::new(190.0, 20.0),
                                        egui::Sense::hover(),
                                    );
                                    if runtime
                                        .draw_client_button(
                                            ui,
                                            ctx,
                                            s.vfs,
                                            &format!("spec_opt_{idx}"),
                                            rr,
                                            &show_lbl,
                                            false,
                                            true,
                                            checked,
                                            "DefaultSmall",
                                            TextAlignment::West,
                                            screen_h,
                                        )
                                        .clicked()
                                    {
                                        if item.command == "spec_menu 0" {
                                            self.settings_popup = false;
                                        } else if item.is_toggle {
                                            let next = !cvars.get_bool(&item.command);
                                            cvars.set(&item.command, if next { "1" } else { "0" });
                                        } else {
                                            actions.extend(cvars.execute_script(&item.command));
                                        }
                                    }
                                }
                            } else {
                                for (idx, (cvar, lbl)) in [
                                    ("spec_autodirector", "Auto Director"),
                                    ("spec_drawnames", "Player Names"),
                                    ("spec_drawcone", "Overview View Cones"),
                                    ("spec_drawstatus", "Status Bar"),
                                    ("cl_observercrosshair", "Observer Crosshair"),
                                ]
                                .iter()
                                .enumerate()
                                {
                                    let on = cvars.get_bool(cvar);
                                    let (rr, _) = ui.allocate_exact_size(
                                        Vec2::new(190.0, 20.0),
                                        egui::Sense::hover(),
                                    );
                                    if runtime
                                        .draw_client_button(
                                            ui,
                                            ctx,
                                            s.vfs,
                                            &format!("spec_fb_{idx}"),
                                            rr,
                                            &format!("{} {lbl}", if on { "[x]" } else { "[ ]" }),
                                            false,
                                            true,
                                            on,
                                            "DefaultSmall",
                                            TextAlignment::West,
                                            screen_h,
                                        )
                                        .clicked()
                                    {
                                        cvars.set(cvar, if on { "0" } else { "1" });
                                    }
                                }
                            }
                        });
                });
        }

        if self.view_popup {
            let popup_pos = Pos2::new(r_view.left(), bot_rect.top() - 148.0);
            egui::Area::new(egui::Id::unique("cs16_spec_view_popup"))
                .order(egui::Order::Foreground)
                .fixed_pos(popup_pos)
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(0, 0, 0, 227))
                        .stroke(Stroke::new(1.0, border_col))
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            let entries: Vec<(String, SpectatorMode)> = match &self.cam_menu_tree {
                                Some(tree) if !cam_menu_modes(tree).is_empty() => {
                                    cam_menu_modes(tree)
                                        .into_iter()
                                        .map(|(tok, m)| (loc_lbl(&tok, m.label()), m))
                                        .collect()
                                }
                                _ => SpectatorMode::ALL
                                    .iter()
                                    .map(|(m, l)| (loc_lbl(m.obs_token(), l), *m))
                                    .collect(),
                            };
                            for (label, m) in entries.iter().map(|(l, m)| (l.as_str(), *m)) {
                                let (rr, _) = ui.allocate_exact_size(
                                    Vec2::new(r_view.width().max(145.0), 20.0),
                                    egui::Sense::hover(),
                                );
                                if runtime
                                    .draw_client_button(
                                        ui,
                                        ctx,
                                        s.vfs,
                                        &format!("spec_mode_{}", m as i32),
                                        rr,
                                        label,
                                        false,
                                        true,
                                        self.mode == m,
                                        "DefaultSmall",
                                        TextAlignment::West,
                                        screen_h,
                                    )
                                    .clicked()
                                {
                                    self.mode = m;
                                    self.view_popup = false;
                                    actions
                                        .push(EngineAction::SpecMode(vec![(m as i32).to_string()]));
                                }
                            }
                        });
                });
        }

        if self.player_popup && !s.players.is_empty() {
            let h_pop = (s.players.len().min(12) as f32 * 22.0 + 10.0).max(32.0);
            egui::Area::new(egui::Id::unique("cs16_spec_player_popup"))
                .order(egui::Order::Foreground)
                .fixed_pos(Pos2::new(r_player.left(), bot_rect.top() - h_pop))
                .show(ctx, |ui| {
                    egui::Frame::NONE
                        .fill(Color32::from_rgba_unmultiplied(0, 0, 0, 227))
                        .stroke(Stroke::new(1.0, border_col))
                        .inner_margin(egui::Margin::same(4))
                        .show(ui, |ui| {
                            for (i, (_, name)) in s.players.iter().enumerate() {
                                let (rr, _) = ui.allocate_exact_size(
                                    Vec2::new(r_player.width().max(200.0), 20.0),
                                    egui::Sense::hover(),
                                );
                                if runtime
                                    .draw_client_button(
                                        ui,
                                        ctx,
                                        s.vfs,
                                        &format!("spec_pl_{i}"),
                                        rr,
                                        name,
                                        false,
                                        true,
                                        self.target_index == i,
                                        "DefaultSmall",
                                        TextAlignment::West,
                                        screen_h,
                                    )
                                    .clicked()
                                {
                                    self.target_index = i;
                                    self.player_popup = false;
                                }
                            }
                        });
                });
        }

        actions
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_spec_hud_bars(
    ctx: &egui::Context,
    screen: Rect,
    top_y: f32,
    bottom_y: f32,
    sy: f32,
    players: &[SpecSidebarPlayer],
    sprites: Option<&HudSprites>,
    actions: &mut Vec<EngineAction>,
) {
    let ct: Vec<&SpecSidebarPlayer> = players.iter().filter(|p| p.team == "CT").collect();
    let t: Vec<&SpecSidebarPlayer> = players.iter().filter(|p| p.team == "TERRORIST").collect();
    let max_cards = ((bottom_y - top_y) / (38.0 * sy)).floor().max(1.0) as usize;
    let card_w = (192.0 * sy).round().clamp(150.0, 260.0);
    let card_h = (34.0 * sy).round().clamp(28.0, 46.0);
    let gap = (4.0 * sy).round().max(2.0);
    let margin_x = (8.0 * sy).round().max(4.0);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::unique("cs16_spec_hud_bars"),
    ));
    let font_sm = FontSpec::proportional((11.0 * sy).clamp(10.0, 15.0));
    let font_xs = FontSpec::monospace((10.0 * sy).clamp(9.0, 13.0));

    let mut draw_team_column = |list: &[&SpecSidebarPlayer], left_x: f32, is_ct: bool| {
        // Authentic CS 1.6 `ClientScheme.res` team colors (`team2` CT, `team1` T) and translucent dark HUD panels.
        let accent = if is_ct {
            Color32::from_rgb(153, 204, 255)
        } else {
            Color32::from_rgb(255, 64, 64)
        };
        let fill_alive = Color32::from_rgba_unmultiplied(0, 0, 0, 168);
        let fill_dead = Color32::from_rgba_unmultiplied(0, 0, 0, 118);
        let hud_amber = Color32::from_rgb(255, 160, 0);
        let con_amber = Color32::from_rgb(255, 180, 30);

        for (i, p) in list.iter().take(max_cards).enumerate() {
            let y = (top_y + (i as f32) * (card_h + gap)).floor();
            let rect = Rect::from_min_size(Pos2::new(left_x.floor(), y), Vec2::new(card_w, card_h));
            let bg = if p.alive { fill_alive } else { fill_dead };
            painter.rect_filled(rect, 0.0, bg);

            // Crisp 2px team accent strip along the outer screen edge (`0px` corners).
            let strip_x = if is_ct {
                rect.left()
            } else {
                rect.right() - 2.0
            };
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(strip_x, rect.top()),
                    Vec2::new(2.0, rect.height()),
                ),
                0.0,
                if p.alive {
                    accent
                } else {
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 80)
                },
            );

            // Proportional HP fill bar across bottom of alive card (`0px` sharp GoldSrc bar).
            if p.alive {
                let hp_frac = (p.health as f32 / 100.0).clamp(0.0, 1.0);
                let hp_h = (3.0 * sy).round().max(2.0);
                let hp_w = (rect.width() - 2.0).max(0.0) * hp_frac;
                let hp_x = if is_ct {
                    rect.left() + 2.0
                } else {
                    rect.left()
                };
                let hp_rect = Rect::from_min_size(
                    Pos2::new(hp_x, rect.bottom() - hp_h),
                    Vec2::new(hp_w, hp_h),
                );
                let hp_col = if p.health > 50 {
                    accent
                } else if p.health > 20 {
                    hud_amber
                } else {
                    Color32::from_rgb(255, 64, 64)
                };
                painter.rect_filled(hp_rect, 0.0, hp_col);
            }

            let border = if p.observed {
                Stroke::new(1.0, hud_amber)
            } else if p.alive {
                Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 145),
                )
            } else {
                Stroke::new(1.0, Color32::from_rgba_unmultiplied(110, 110, 110, 95))
            };
            painter.rect_stroke(rect, 0.0, border, egui::StrokeKind::Inside);

            let text_col = if p.alive {
                Color32::from_rgb(240, 240, 240)
            } else {
                Color32::from_rgb(138, 138, 138)
            };
            let hdr_name: String = p.name.chars().take(15).collect();
            let top_txt = format!("[{}] {}", p.slot_key, hdr_name);
            let name_x = rect.left() + if is_ct { 6.0 } else { 5.0 };
            painter.hinted_text(
                Pos2::new(name_x, rect.top() + 3.0),
                egui::Align2::LEFT_TOP,
                top_txt,
                font_sm,
                text_col,
            );
            let kd_txt = format!("{} / {}", p.frags, p.deaths);
            painter.hinted_text(
                Pos2::new(
                    rect.right() - if is_ct { 5.0 } else { 6.0 },
                    rect.top() + 3.0,
                ),
                egui::Align2::RIGHT_TOP,
                kd_txt,
                font_xs,
                Color32::from_rgb(204, 204, 204),
            );

            // Row 2: HP, $money, armor/helmet/defuser/C4 badges, primary weapon silhouette.
            let row2_y = rect.top() + (16.0 * sy).round();
            let hp_txt = if p.alive {
                format!("{} HP", p.health)
            } else {
                "DEAD".to_string()
            };
            painter.hinted_text(
                Pos2::new(name_x, row2_y),
                egui::Align2::LEFT_TOP,
                hp_txt,
                font_xs,
                if p.alive {
                    accent
                } else {
                    Color32::from_rgb(128, 128, 128)
                },
            );

            let mut badge_x = rect.left() + (52.0 * sy).round();
            if let Some(money) = p.money {
                painter.hinted_text(
                    Pos2::new(badge_x, row2_y),
                    egui::Align2::LEFT_TOP,
                    format!("${money}"),
                    font_xs,
                    hud_amber,
                );
                badge_x += (44.0 * sy).round();
            }

            let mut badges = Vec::new();
            if p.armor.is_some_and(|a| a > 0) {
                badges.push(if p.has_helmet { "A+H" } else { "A" });
            }
            if p.has_defuser {
                badges.push("DEF");
            }
            if p.has_c4 {
                badges.push("C4");
            }
            if p.is_vip {
                badges.push("VIP");
            }
            if !badges.is_empty() {
                let bstr = badges.join(" ");
                painter.hinted_text(
                    Pos2::new(badge_x, row2_y),
                    egui::Align2::LEFT_TOP,
                    bstr,
                    font_xs,
                    con_amber,
                );
            }

            if let Some(wpn) = &p.weapon {
                let mut drew_spr = false;
                if let Some(sp) = sprites {
                    let icon_scale = (0.28 * sy).clamp(0.22, 0.42);
                    let pos = Pos2::new(rect.right() - (46.0 * sy).round(), row2_y - 2.0);
                    if sp
                        .draw_weapon_card(&painter, wpn, pos, icon_scale, text_col)
                        .is_some()
                    {
                        drew_spr = true;
                    }
                }
                if !drew_spr {
                    painter.hinted_text(
                        Pos2::new(rect.right() - 5.0, row2_y),
                        egui::Align2::RIGHT_TOP,
                        wpn.to_ascii_uppercase(),
                        font_xs,
                        text_col,
                    );
                }
            }

            egui::Area::new(egui::Id::unique(("cs16_spec_card", p.player_id)))
                .order(egui::Order::Middle)
                .fixed_pos(rect.min)
                .show(ctx, |ui| {
                    let (_, resp) = ui.allocate_exact_size(rect.size(), egui::Sense::click());
                    if resp.clicked() {
                        actions.push(EngineAction::Forward(vec!["follow".into(), p.name.clone()]));
                    }
                });
        }
    };

    draw_team_column(&ct, screen.left() + margin_x, true);
    draw_team_column(&t, screen.right() - card_w - margin_x, false);
}

struct FlatSpecItem {
    label: String,
    command: String,
    is_toggle: bool,
}

fn flatten_spec_items(items: &[CommandMenuItem]) -> Vec<FlatSpecItem> {
    let mut out = Vec::new();
    for it in items {
        match &it.action {
            CommandMenuAction::Command(cmd) => {
                out.push(FlatSpecItem {
                    label: it.label.clone(),
                    command: cmd.clone(),
                    is_toggle: it.toggle_default.is_some(),
                });
            }
            CommandMenuAction::Submenu(sub) => {
                out.extend(flatten_spec_items(sub));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPECTCAMMENU: &str = r##"
"6" "#Spec_Mode6"	"spec_mode 6"
"5" "#Spec_Mode5"	"spec_mode 5"
"4" "#Spec_Mode4"	"spec_mode 4"
"3" "#Spec_Mode3"	"spec_mode 3"
"2" "#Spec_Mode2"	"spec_mode 2"
"1" "#Spec_Mode1"	"spec_mode 1"
"##;

    fn loc_from(text: &str) -> LocalizationTable {
        let mut l = LocalizationTable::default();
        l.insert_text(text);
        l
    }

    #[test]
    fn gap_177_view_combo_entries_come_from_spectcammenu_in_file_order() {
        let tree = CommandMenuTree::parse(SPECTCAMMENU);
        let modes = cam_menu_modes(&tree);
        assert_eq!(
            modes,
            vec![
                ("#Spec_Mode6".to_string(), SpectatorMode::MapOverviewChase),
                ("#Spec_Mode5".to_string(), SpectatorMode::MapOverviewFree),
                ("#Spec_Mode4".to_string(), SpectatorMode::FirstPerson),
                ("#Spec_Mode3".to_string(), SpectatorMode::FreeLook),
                ("#Spec_Mode2".to_string(), SpectatorMode::ChaseFree),
                ("#Spec_Mode1".to_string(), SpectatorMode::ChaseLocked),
            ]
        );
        // The settings menu (`spectatormenu.txt`) has no `spec_mode N` entry that is a camera mode.
        let settings = CommandMenuTree::parse(
            r##""6" "#Valve_Close" "spec_menu 0"
"3" "#Valve_PIP" "spec_mode -1 -1""##,
        );
        assert!(cam_menu_modes(&settings).is_empty());
    }

    #[test]
    fn gap_177_labels_are_localized_not_hardcoded_english() {
        let loc = loc_from(
            "\"lang\"
{
\"Tokens\"
{
\"Cstrike_TitlesTXT_OBS_MAP_CHASE\"	\"Chase Overview\"
 \"Cstrike_TitlesTXT_Spec_Map\"	\"Map\"
 \"Cstrike_TitlesTXT_Spec_Duck\"	\"Press DUCK for Spectator Menu\"
 \"Cstrike_TitlesTXT_Spec_Mode2\"	\"Free Chase Cam\"
}
}
",
        );
        assert_eq!(
            spec_loc(
                Some(&loc),
                None,
                SpectatorMode::MapOverviewChase.obs_token(),
                "x"
            ),
            "Chase Overview"
        );
        // Unknown token falls back to the English label.
        assert_eq!(
            spec_loc(Some(&loc), None, "#OBS_ROAMING", "Free Look"),
            "Free Look"
        );
        assert_eq!(
            spec_loc(Some(&loc), None, "#Spec_Mode2", "?"),
            "Free Chase Cam"
        );
        assert_eq!(SpectatorMode::FirstPerson.obs_token(), "#OBS_IN_EYE");
        assert_eq!(SpectatorMode::FreeLook.obs_token(), "#OBS_ROAMING");
    }

    #[test]
    fn gap_177_extrainfo_constructs_spec_map_with_the_map_name_and_bar_shows_the_player_name() {
        let valve = loc_from(
            "\"lang\"
{
\"Tokens\"
{
\"Spec_Map\"	\"Map: %s1\"
}
}
",
        );
        assert_eq!(
            spectator_map_label(Some(&valve), None, "de_dust2"),
            "Map: de_dust2"
        );
        assert_eq!(spectator_map_label(Some(&valve), None, ""), "");
        // Only the cstrike titles variant ("Map", no %s1) loaded: use the stock format.
        let titles_only = loc_from(
            "\"lang\"
{
\"Tokens\"
{
\"Cstrike_TitlesTXT_Spec_Map\"	\"Map\"
}
}
",
        );
        assert_eq!(
            spectator_map_label(Some(&titles_only), None, "cs_italy"),
            "Map: cs_italy"
        );
        assert_eq!(spectator_map_label(None, None, "de_aztec"), "Map: de_aztec");
        assert_eq!(spectator_bottom_label(Some("Alice")), "Alice");
        assert_eq!(spectator_bottom_label(None), "");
    }
}
