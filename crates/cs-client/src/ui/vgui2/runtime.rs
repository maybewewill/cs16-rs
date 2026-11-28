//! Declarative VGUI2 `.res` runtime: caches VFS `.res` documents (supporting custom server/mod
//! overrides and reload), resolves dual schemes (`TrackerScheme.res` + `ClientScheme.res`),
//! renders crisp GDI-calibrated scheme fonts (`VguiFontAtlas` + `marlett.ttf`), paints
//! `BackgroundPanel.res`, borders, controls, and emits UI hover/click/release sounds.

use std::collections::{HashMap, HashSet};

use cs_assets::scheme::{LocalizationTable, VguiScheme, load_image_rgba};
use cs_assets::vgui_font::{SchemeFontSet, load_marlett_font};
use cs_assets::vgui_res::{
    ControlKind, TextAlignment, VguiControlSpec, VguiCoordMode, VguiResDocument,
    resolve_control_rect, resolve_control_rect_mode,
};
use cs_vfs::Vfs;
use egui::{
    Color32, CornerRadius, FontFamily, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, Vec2,
    epaint::text::{FontInsert, FontPriority, InsertFontFamily},
};

use crate::ui::vgui_theme::{VguiPalette, paint_vgui_bevel};
use crate::ui::vgui2::controls::{
    TrackerCtx, VguiComboState, VguiControlState, VguiListPanelState, VguiPropertySheetState,
    VguiRichTextState, VguiSliderState, draw_tracker_check_button_rect,
    draw_tracker_combo_box_rect, draw_tracker_list_panel_rect, draw_tracker_rich_text_rect,
    draw_tracker_slider_rect, draw_tracker_text_entry_rect, draw_vgui_image_panel, draw_vgui_panel,
    draw_vgui_progress_bar, draw_vgui_property_sheet,
};
use crate::ui::vgui2::font_atlas::{VguiFontAtlas, VguiTextDrawOpts};
use crate::ui::vgui2::html::{paint_html_doc_vgui, parse_html_doc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VguiSchemeKind {
    Tracker,
    Client,
}

impl VguiSchemeKind {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Tracker => "tracker",
            Self::Client => "client",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VguiUiSound {
    Rollover,
    Click,
    Release,
}

impl VguiUiSound {
    pub fn vfs_path(self) -> &'static str {
        match self {
            Self::Rollover => "UI/buttonrollover.wav",
            Self::Click => "UI/buttonclick.wav",
            Self::Release => "UI/buttonclickrelease.wav",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum VguiEvent {
    Command { field: String, command: String },
    ListDoubleClicked { field: String, row: usize },
    TabChanged { field: String, tab: usize },
    ValueChanged { field: String },
}

#[derive(Debug, Clone)]
pub struct VguiLayoutNode {
    pub field_name: String,
    pub control_name: String,
    pub kind: ControlKind,
    pub rect: [f32; 4],
    pub visible: bool,
    pub enabled: bool,
    pub label: String,
    pub command: String,
    pub font: String,
    pub align: TextAlignment,
    pub default_button: bool,
    pub tab_position: i32,
    pub cost: Option<u32>,
    /// `as_restrict` (client.dll `0x10026bd0`): button disabled on `as_*` maps.
    pub as_restrict: bool,
    /// `de_useonly` (client.dll `0x10026bd0`): button disabled on every non-`de_*` map.
    pub de_useonly: bool,
}

/// Install Valve's `resource/marlett.ttf` (if available in VFS) into `egui` as `"marlett"` font family.
pub fn install_marlett_into_egui(ctx: &egui::Context, vfs: &Vfs) -> bool {
    let Some(tt) = load_marlett_font(vfs) else {
        return false;
    };
    ctx.add_font(FontInsert::new(
        "marlett",
        egui::FontData::from_owned(tt.raw_bytes().to_vec()),
        vec![InsertFontFamily {
            family: FontFamily::Name("marlett".into()),
            priority: FontPriority::Highest,
        }],
    ));
    true
}

/// Install `marlett.ttf` plus any custom `.ttf` files declared in `TrackerScheme.res` (`CustomFontFiles`).
pub fn install_scheme_fonts_into_egui(
    ctx: &egui::Context,
    vfs: &Vfs,
    scheme_fonts: &SchemeFontSet,
) -> usize {
    let mut installed = usize::from(install_marlett_into_egui(ctx, vfs));
    for raw_path in &scheme_fonts.custom_font_files {
        let norm = raw_path.replace('\\', "/");
        if norm.to_ascii_lowercase().ends_with("marlett.ttf") {
            continue;
        }
        let bytes = vfs
            .read_bytes(&norm)
            .or_else(|_| vfs.read_bytes(&format!("resource/{norm}")));
        let Ok(data) = bytes else {
            continue;
        };
        if ab_glyph::FontArc::try_from_vec(data.clone()).is_err() {
            continue;
        }
        let font_id = format!("vgui_ttf_{installed}");
        ctx.add_font(FontInsert::new(
            &font_id,
            egui::FontData::from_owned(data),
            vec![InsertFontFamily {
                family: FontFamily::Proportional,
                priority: FontPriority::Highest,
            }],
        ));
        installed += 1;
    }
    installed
}

pub fn resolve_vgui_text_color(spec: &VguiControlSpec, palette: VguiPalette) -> Color32 {
    if !spec.enabled {
        palette.dim_text
    } else if spec.bright_text {
        palette.bright_control_text
    } else if spec.dull_text {
        palette.dim_text
    } else {
        palette.base_text
    }
}

pub fn scheme_color_or(scheme: &VguiScheme, key: &str, fallback: Color32) -> Color32 {
    scheme.resolve_color(key).map_or(fallback, |[r, g, b, a]| {
        Color32::from_rgba_unmultiplied(r, g, b, a)
    })
}

pub fn resolve_client_text_color(spec: &VguiControlSpec, scheme: &VguiScheme) -> Color32 {
    if !spec.enabled {
        scheme_color_or(scheme, "DisabledText1", Color32::from_rgb(80, 48, 0))
    } else if spec.bright_text {
        scheme_color_or(scheme, "BrightControlText", Color32::from_rgb(255, 176, 0))
    } else if spec.dull_text {
        scheme_color_or(
            scheme,
            "LabelDimText",
            Color32::from_rgba_unmultiplied(255, 176, 0, 164),
        )
    } else {
        scheme_color_or(scheme, "ControlText", Color32::from_rgb(255, 176, 0))
    }
}

/// Paint a named `Borders` spec (`ButtonBorder`, `InsetBorder`, `RaisedBorder`, etc.) from `VguiScheme`.
pub fn paint_vgui_border(
    painter: &egui::Painter,
    rect: Rect,
    border_name: &str,
    scheme: &VguiScheme,
) {
    let Some(spec) = scheme.resolve_border(border_name) else {
        return;
    };
    let r = rect.shrink2(Vec2::ZERO);
    for (idx, line) in spec.top.iter().enumerate() {
        let Some([cr, cg, cb, ca]) = scheme.resolve_color(&line.color) else {
            continue;
        };
        let col = Color32::from_rgba_unmultiplied(cr, cg, cb, ca);
        let y = r.top() + idx as f32;
        let x0 = r.left() + line.offset[0] as f32;
        let x1 = r.right() - line.offset[1] as f32;
        if x1 > x0 {
            painter.line_segment([Pos2::new(x0, y), Pos2::new(x1, y)], Stroke::new(1.0, col));
        }
    }
    for (idx, line) in spec.bottom.iter().enumerate() {
        let Some([cr, cg, cb, ca]) = scheme.resolve_color(&line.color) else {
            continue;
        };
        let col = Color32::from_rgba_unmultiplied(cr, cg, cb, ca);
        let y = r.bottom() - idx as f32;
        let x0 = r.left() + line.offset[0] as f32;
        let x1 = r.right() - line.offset[1] as f32;
        if x1 > x0 {
            painter.line_segment([Pos2::new(x0, y), Pos2::new(x1, y)], Stroke::new(1.0, col));
        }
    }
    for (idx, line) in spec.left.iter().enumerate() {
        let Some([cr, cg, cb, ca]) = scheme.resolve_color(&line.color) else {
            continue;
        };
        let col = Color32::from_rgba_unmultiplied(cr, cg, cb, ca);
        let x = r.left() + idx as f32;
        let y0 = r.top() + line.offset[0] as f32;
        let y1 = r.bottom() - line.offset[1] as f32;
        if y1 > y0 {
            painter.line_segment([Pos2::new(x, y0), Pos2::new(x, y1)], Stroke::new(1.0, col));
        }
    }
    for (idx, line) in spec.right.iter().enumerate() {
        let Some([cr, cg, cb, ca]) = scheme.resolve_color(&line.color) else {
            continue;
        };
        let col = Color32::from_rgba_unmultiplied(cr, cg, cb, ca);
        let x = r.right() - idx as f32;
        let y0 = r.top() + line.offset[0] as f32;
        let y1 = r.bottom() - line.offset[1] as f32;
        if y1 > y0 {
            painter.line_segment([Pos2::new(x, y0), Pos2::new(x, y1)], Stroke::new(1.0, col));
        }
    }
}

/// Block background pointer/scroll interaction behind modal VGUI2 dialogs.
pub fn modal_backdrop(ctx: &egui::Context, id_salt: &str) {
    let screen = ctx.content_rect();
    egui::Area::new(egui::Id::unique(id_salt))
        .order(egui::Order::Middle)
        .fixed_pos(screen.min)
        .interactable(true)
        .show(ctx, |ui| {
            let _ = ui.allocate_rect(screen, Sense::click_and_drag());
        });
}

#[derive(Debug, Clone, Copy)]
pub struct TrackerButtonCfg<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub min_size: Vec2,
    pub default_btn: bool,
    pub enabled: bool,
}

/// VGUI2 declarative `.res` layout interpreter + dual-scheme font/asset/sound runtime.
pub struct VguiRuntime {
    docs: HashMap<String, VguiResDocument>,
    missing_docs: HashSet<String>,
    pub scheme_fonts: SchemeFontSet,
    pub tracker_scheme: VguiScheme,
    pub client_scheme: VguiScheme,
    pub font_atlas: VguiFontAtlas,
    pub states: HashMap<String, VguiControlState>,
    textures: HashMap<String, TextureHandle>,
    missing_textures: HashSet<String>,
    brand_panel_logo: Option<Option<TextureHandle>>,
    events: Vec<VguiEvent>,
    ui_sounds: Vec<VguiUiSound>,
    hovered_control: Option<String>,
    pressed_control: Option<String>,
    pub focused_control: Option<String>,
}

impl Default for VguiRuntime {
    fn default() -> Self {
        Self::new()
    }
}

/// Centered 4:3 (`640x480`) proportional canvas used by retail CS 1.6 `ClientScheme` UIs
/// (`BackgroundPanel.res`, `MOTD.res`, `TeamMenu.res`, `ClassMenu_*.res`, `Buy*.res`).
/// Measured across 800x600 (`0,0,800x600`), 1280x720 (`160,0,960x720`), 1280x800 (`107,0,1067x800`),
/// and 1280x1024 (`0,32,1280x960`).
pub fn client_ui_viewport(screen: Rect) -> Rect {
    let sx = screen.width() / 640.0;
    let sy = screen.height() / 480.0;
    let s = sx.min(sy).max(0.5);
    let w = (640.0 * s).round();
    let h = (480.0 * s).round();
    let x = screen.left() + ((screen.width() - w) * 0.5).floor();
    let y = screen.top() + ((screen.height() - h) * 0.5).floor();
    Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h))
}

impl VguiRuntime {
    pub fn new() -> Self {
        Self {
            docs: HashMap::new(),
            missing_docs: HashSet::new(),
            scheme_fonts: SchemeFontSet::default(),
            tracker_scheme: VguiScheme::default(),
            client_scheme: VguiScheme::default(),
            font_atlas: VguiFontAtlas::new(),
            states: HashMap::new(),
            textures: HashMap::new(),
            missing_textures: HashSet::new(),
            brand_panel_logo: None,
            events: Vec::new(),
            ui_sounds: Vec::new(),
            hovered_control: None,
            pressed_control: None,
            focused_control: None,
        }
    }

    pub fn load_scheme_fonts(&mut self, vfs: &Vfs) {
        self.tracker_scheme = VguiScheme::load_tracker(vfs);
        self.client_scheme = VguiScheme::load_client(vfs);
        self.scheme_fonts = self.tracker_scheme.fonts.clone();
        self.font_atlas.clear();
        super::fallback_text::configure(Some(vfs), &self.scheme_fonts);
    }

    pub fn scheme(&self, kind: VguiSchemeKind) -> &VguiScheme {
        match kind {
            VguiSchemeKind::Tracker => &self.tracker_scheme,
            VguiSchemeKind::Client => &self.client_scheme,
        }
    }

    pub fn scheme_fonts(&self, kind: VguiSchemeKind) -> &SchemeFontSet {
        &self.scheme(kind).fonts
    }

    pub fn push_ui_sound(&mut self, sound: VguiUiSound) {
        self.ui_sounds.push(sound);
    }

    pub fn take_ui_sounds(&mut self) -> Vec<VguiUiSound> {
        std::mem::take(&mut self.ui_sounds)
    }

    /// Track hover/press/release edges on an interactive control to emit authentic VGUI2 sounds.
    pub fn track_interactive(&mut self, control_id: &str, resp: &egui::Response) {
        if resp.hovered() {
            if self.hovered_control.as_deref() != Some(control_id) {
                self.hovered_control = Some(control_id.to_string());
                self.ui_sounds.push(VguiUiSound::Rollover);
            }
        } else if self.hovered_control.as_deref() == Some(control_id) {
            self.hovered_control = None;
        }
        if resp.is_pointer_button_down_on() {
            if self.pressed_control.as_deref() != Some(control_id) {
                self.pressed_control = Some(control_id.to_string());
                self.ui_sounds.push(VguiUiSound::Click);
            }
        } else if self.pressed_control.as_deref() == Some(control_id) {
            self.pressed_control = None;
            if resp.hovered() || resp.clicked() {
                self.ui_sounds.push(VguiUiSound::Release);
            }
        } else if resp.clicked() {
            self.ui_sounds.push(VguiUiSound::Click);
        }
    }

    /// Clear cached `.res` layouts (e.g. after mounting server/mod resource packs or GPU backend rebuild).
    pub fn invalidate_cache(&mut self) {
        self.docs.clear();
        self.missing_docs.clear();
        self.textures.clear();
        self.missing_textures.clear();
        self.brand_panel_logo = None;
        self.font_atlas.clear();
        super::fallback_text::clear();
    }

    /// Load or fetch cached `.res` document from VFS (automatically picks up custom server `.res` layers).
    pub fn load_res(&mut self, vfs: &Vfs, path: &str) -> Option<&VguiResDocument> {
        let key = path.replace('\\', "/").to_ascii_lowercase();
        if !self.docs.contains_key(&key) {
            if self.missing_docs.contains(&key) {
                return None;
            }
            let Some(doc) = VguiResDocument::load_from_vfs(vfs, &key) else {
                self.missing_docs.insert(key);
                return None;
            };
            self.docs.insert(key.clone(), doc);
        }
        self.docs.get(&key)
    }

    pub fn insert_res(&mut self, path: &str, text: &str) {
        let key = path.replace('\\', "/").to_ascii_lowercase();
        self.missing_docs.remove(&key);
        let doc = VguiResDocument::parse(&key, text);
        self.docs.insert(key, doc);
    }

    pub fn doc(&self, doc_path: &str) -> Option<&VguiResDocument> {
        let key = doc_path.replace('\\', "/").to_ascii_lowercase();
        self.docs.get(&key)
    }

    /// Infer preferred window dimensions `[width, height]` from the root `Frame`/`Panel` or control extents in `.res`.
    pub fn doc_window_size(&self, doc_path: &str, fallback: [f32; 2]) -> [f32; 2] {
        let Some(doc) = self.doc(doc_path) else {
            return fallback;
        };
        if let Some(root) = doc
            .controls
            .iter()
            .find(|c| matches!(c.kind, ControlKind::Frame))
        {
            let w = match root.wide {
                cs_assets::vgui_res::VguiCoord::Abs(v) if v >= 180.0 => v,
                _ => fallback[0],
            };
            let h = match root.tall {
                cs_assets::vgui_res::VguiCoord::Abs(v) if v >= 96.0 => v,
                _ => fallback[1],
            };
            return [w.clamp(220.0, 960.0), h.clamp(96.0, 720.0)];
        }
        let mut max_w = 0.0f32;
        let mut max_h = 0.0f32;
        for c in &doc.controls {
            let r = resolve_control_rect(c, [0.0, 0.0, fallback[0], fallback[1]], 640.0, 480.0);
            max_w = max_w.max(r[0] + r[2]);
            max_h = max_h.max(r[1] + r[3]);
        }
        if max_w >= 180.0 && max_h >= 96.0 {
            [
                max_w.max(fallback[0] * 0.75).clamp(220.0, 960.0),
                max_h.max(fallback[1] * 0.75).clamp(96.0, 720.0),
            ]
        } else {
            fallback
        }
    }

    /// Look up a named control's resolved rectangle inside `viewport` from a loaded `.res` document.
    pub fn doc_control_rect(
        &self,
        doc_path: &str,
        field: &str,
        viewport: [f32; 4],
    ) -> Option<[f32; 4]> {
        let nodes =
            self.compute_layout_mode(doc_path, viewport, VguiCoordMode::Proportional640, None);
        nodes
            .into_iter()
            .find(|n| n.field_name.eq_ignore_ascii_case(field))
            .map(|n| n.rect)
    }

    /// Resolve a named control's localized label from a loaded `.res` document.
    pub fn doc_label(
        &self,
        doc_path: &str,
        field: &str,
        loc: Option<&LocalizationTable>,
    ) -> Option<String> {
        let spec = self.doc(doc_path)?.find(field)?;
        if spec.label_text.is_empty() {
            return None;
        }
        let resolved = loc.map_or(spec.label_text.as_str(), |l| l.resolve(&spec.label_text));
        (!resolved.starts_with('#') && !resolved.is_empty()).then(|| resolved.to_string())
    }

    pub fn set_state(&mut self, field: &str, state: VguiControlState) {
        self.states.insert(field.to_ascii_lowercase(), state);
    }

    pub fn get_state(&self, field: &str) -> Option<&VguiControlState> {
        self.states.get(&field.to_ascii_lowercase())
    }

    pub fn get_state_mut(&mut self, field: &str) -> Option<&mut VguiControlState> {
        self.states.get_mut(&field.to_ascii_lowercase())
    }

    pub fn take_events(&mut self) -> Vec<VguiEvent> {
        std::mem::take(&mut self.events)
    }

    /// Deterministic headless event API for automated tests & keyboard shortcuts.
    pub fn trigger_button(&mut self, doc_path: &str, field: &str) -> Option<String> {
        let key = doc_path.replace('\\', "/").to_ascii_lowercase();
        let doc = self.docs.get(&key)?;
        let spec = doc.find(field)?;
        if !spec.visible || !spec.enabled {
            return None;
        }
        let cmd = spec.command.clone();
        self.ui_sounds.push(VguiUiSound::Click);
        self.events.push(VguiEvent::Command {
            field: spec.field_name.clone(),
            command: cmd.clone(),
        });
        Some(cmd)
    }

    pub fn sort_list(&mut self, field: &str, col: usize) -> bool {
        let Some(VguiControlState::List(list)) = self.get_state_mut(field) else {
            return false;
        };
        list.sort_by(col);
        true
    }

    pub fn select_tab(&mut self, field: &str, tab: usize) -> bool {
        let Some(VguiControlState::PropertySheet(ps)) = self.get_state_mut(field) else {
            return false;
        };
        if tab < ps.tabs.len() {
            ps.active_tab = tab;
            self.events.push(VguiEvent::TabChanged {
                field: field.to_string(),
                tab,
            });
            true
        } else {
            false
        }
    }

    pub fn set_text_entry(&mut self, field: &str, text: String) {
        self.set_state(field, VguiControlState::Text(text));
        self.events.push(VguiEvent::ValueChanged {
            field: field.to_string(),
        });
    }

    pub fn toggle_check(&mut self, field: &str) -> bool {
        let next = match self.get_state(field) {
            Some(VguiControlState::Check(cur)) => !cur,
            _ => true,
        };
        self.set_state(field, VguiControlState::Check(next));
        self.ui_sounds.push(VguiUiSound::Click);
        self.events.push(VguiEvent::ValueChanged {
            field: field.to_string(),
        });
        next
    }

    pub fn set_slider(&mut self, field: &str, value: f32) {
        let key = field.to_ascii_lowercase();
        match self.states.get_mut(&key) {
            Some(VguiControlState::Slider(s)) => {
                s.value = value.clamp(s.min, s.max);
            }
            _ => {
                self.states.insert(
                    key,
                    VguiControlState::Slider(VguiSliderState {
                        value,
                        min: 0.0,
                        max: 1.0,
                    }),
                );
            }
        }
        self.events.push(VguiEvent::ValueChanged {
            field: field.to_string(),
        });
    }

    pub fn select_combo(&mut self, field: &str, idx: usize) -> bool {
        let Some(VguiControlState::Combo(cb)) = self.get_state_mut(field) else {
            return false;
        };
        if idx < cb.items.len() {
            cb.selected = idx;
            self.ui_sounds.push(VguiUiSound::Click);
            self.events.push(VguiEvent::ValueChanged {
                field: field.to_string(),
            });
            true
        } else {
            false
        }
    }

    pub fn ensure_texture(
        &mut self,
        ctx: &egui::Context,
        vfs: Option<&Vfs>,
        rel_path: &str,
    ) -> Option<TextureHandle> {
        let norm = rel_path.replace('\\', "/");
        if norm.is_empty() {
            return None;
        }
        if let Some(tex) = self.textures.get(&norm) {
            return Some(tex.clone());
        }
        let vfs = vfs?;
        if self.missing_textures.contains(&norm) {
            return None;
        }
        let Ok(img) = load_image_rgba(vfs, &norm)
            .or_else(|_| load_image_rgba(vfs, &format!("{norm}.tga")))
            .or_else(|_| load_image_rgba(vfs, &format!("{norm}.bmp")))
            .or_else(|_| load_image_rgba(vfs, &format!("{norm}.png")))
        else {
            self.missing_textures.insert(norm);
            return None;
        };
        let col = egui::ColorImage::from_rgba_unmultiplied(
            [img.width as usize, img.height as usize],
            &img.rgba,
        );
        let filter = ui_texture_options(img.width as usize, img.height as usize);
        let tex = ctx.load_texture(format!("vgui_{norm}"), col, filter);
        self.textures.insert(norm, tex.clone());
        Some(tex)
    }

    /// Compute flattened resolved layout nodes for a `.res` file inside `viewport` (`640x480` base).
    pub fn compute_layout(
        &self,
        doc_path: &str,
        viewport: [f32; 4],
        loc: Option<&LocalizationTable>,
    ) -> Vec<VguiLayoutNode> {
        self.compute_layout_mode(doc_path, viewport, VguiCoordMode::Proportional640, loc)
    }

    /// Compute flattened layout nodes using explicit `VguiCoordMode` and `root_frame_index()` nesting.
    pub fn compute_layout_mode(
        &self,
        doc_path: &str,
        viewport: [f32; 4],
        mode: VguiCoordMode,
        loc: Option<&LocalizationTable>,
    ) -> Vec<VguiLayoutNode> {
        let key = doc_path.replace('\\', "/").to_ascii_lowercase();
        let Some(doc) = self.docs.get(&key) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let push_node = |c: &VguiControlSpec, rect: [f32; 4], out: &mut Vec<VguiLayoutNode>| {
            let label = match loc {
                Some(l) if c.label_text.contains('#') => l.resolve_inline(&c.label_text, None),
                _ => c.label_text.clone(),
            };
            out.push(VguiLayoutNode {
                field_name: c.field_name.clone(),
                control_name: c.control_name.clone(),
                kind: c.kind,
                rect,
                visible: c.visible,
                enabled: c.enabled,
                label,
                command: c.command.clone(),
                font: c.font.clone(),
                align: c.text_alignment,
                default_button: c.default_button,
                tab_position: c.tab_position,
                cost: c.cost,
                as_restrict: c.as_restrict,
                de_useonly: c.de_useonly,
            });
        };
        let walk_children = |children: &[VguiControlSpec],
                             parent: [f32; 4],
                             orig_parent: [f32; 2],
                             out: &mut Vec<VguiLayoutNode>| {
            fn walk(
                controls: &[VguiControlSpec],
                parent: [f32; 4],
                mode: VguiCoordMode,
                orig_parent: [f32; 2],
                loc: Option<&LocalizationTable>,
                out: &mut Vec<VguiLayoutNode>,
            ) {
                for c in controls {
                    let rect = resolve_control_rect_mode(c, parent, mode, orig_parent);
                    let label = match loc {
                        Some(l) if c.label_text.contains('#') => {
                            l.resolve_inline(&c.label_text, None)
                        }
                        _ => c.label_text.clone(),
                    };
                    out.push(VguiLayoutNode {
                        field_name: c.field_name.clone(),
                        control_name: c.control_name.clone(),
                        kind: c.kind,
                        rect,
                        visible: c.visible,
                        enabled: c.enabled,
                        label,
                        command: c.command.clone(),
                        font: c.font.clone(),
                        align: c.text_alignment,
                        default_button: c.default_button,
                        tab_position: c.tab_position,
                        cost: c.cost,
                        as_restrict: c.as_restrict,
                        de_useonly: c.de_useonly,
                    });
                    walk(
                        &c.children,
                        rect,
                        mode,
                        [c.wide.raw_or(orig_parent[0]), c.tall.raw_or(orig_parent[1])],
                        loc,
                        out,
                    );
                }
            }
            walk(children, parent, mode, orig_parent, loc, out);
        };

        if let Some(root_idx) = doc.root_frame_index() {
            let root = &doc.controls[root_idx];
            let orig = [root.wide.raw_or(640.0), root.tall.raw_or(480.0)];
            let root_rect = resolve_control_rect_mode(root, viewport, mode, [640.0, 480.0]);
            push_node(root, root_rect, &mut out);
            walk_children(&root.children, root_rect, orig, &mut out);
            for (idx, c) in doc.controls.iter().enumerate() {
                if idx == root_idx {
                    continue;
                }
                let rect = resolve_control_rect_mode(c, root_rect, mode, orig);
                push_node(c, rect, &mut out);
                walk_children(
                    &c.children,
                    rect,
                    [c.wide.raw_or(orig[0]), c.tall.raw_or(orig[1])],
                    &mut out,
                );
            }
        } else {
            walk_children(&doc.controls, viewport, [640.0, 480.0], &mut out);
        }
        out
    }

    /// Paint the shared black-and-amber CS 1.6 `Resource/UI/BackgroundPanel.res` backdrop inside
    /// the centered 4:3 [`client_ui_viewport`], returning that viewport rect so `MOTD.res`,
    /// `Teammenu.res`, `Classmenu_*.res`, and `Buy*.res` resolve against it identically to retail.
    pub fn paint_background_panel(
        &mut self,
        ctx: &egui::Context,
        painter: &egui::Painter,
        screen: Rect,
        vfs: Option<&Vfs>,
        caption: &str,
    ) -> Rect {
        if let Some(v) = vfs {
            self.load_res(v, "resource/UI/BackgroundPanel.res");
        }
        let client_vp = client_ui_viewport(screen);
        let vp = [
            client_vp.left(),
            client_vp.top(),
            client_vp.width(),
            client_vp.height(),
        ];
        let s = (client_vp.height() / 480.0).max(0.5);
        let fallback_panel = Rect::from_min_max(
            Pos2::new(client_vp.left() + 20.0 * s, client_vp.top() + 20.0 * s),
            Pos2::new(client_vp.left() + 620.0 * s, client_vp.top() + 460.0 * s),
        );
        let panel_rect = if self.doc("resource/UI/BackgroundPanel.res").is_some() {
            let tl = self
                .doc_control_rect("resource/UI/BackgroundPanel.res", "TopLeftPanel", vp)
                .map_or(fallback_panel.min, |r| Pos2::new(r[0], r[1]));
            let br = self
                .doc_control_rect("resource/UI/BackgroundPanel.res", "BottomRightPanel", vp)
                .map_or(fallback_panel.max, |r| Pos2::new(r[0] + r[2], r[1] + r[3]));
            Rect::from_min_max(tl, br)
        } else {
            fallback_panel
        };

        let bg_fill = scheme_color_or(
            &self.client_scheme,
            "ViewportBG",
            Color32::from_rgba_unmultiplied(0, 0, 0, 200),
        );
        let title_col = scheme_color_or(
            &self.client_scheme,
            "TitleText",
            Color32::from_rgb(255, 174, 0),
        );
        let icon_col = scheme_color_or(
            &self.client_scheme,
            "TitleIcon",
            Color32::from_rgb(255, 174, 0),
        );

        let corner = (10.0 * s).round() as u8;
        // Original BackgroundPanel has ViewportBG rounded fill with NO outer orange stroke.
        painter.rect_filled(panel_rect, CornerRadius::same(corner), bg_fill);

        // `GapPanel` hairline (`y = 72*s`, 1px warm light-grey/amber hairline measured at 170,153,143).
        let gap_y = self
            .doc_control_rect("resource/UI/BackgroundPanel.res", "GapPanel", vp)
            .map_or(client_vp.top() + 72.0 * s, |r| r[1])
            .round();
        let hairline_col = Color32::from_rgba_unmultiplied(210, 195, 185, 160);
        painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(panel_rect.left(), gap_y),
                Vec2::new(panel_rect.width(), 1.0),
            ),
            0.0,
            hairline_col,
        );

        let icon_rect = self
            .doc_control_rect("resource/UI/BackgroundPanel.res", "ExclamationPanel", vp)
            .map_or_else(
                || {
                    Rect::from_min_size(
                        Pos2::new(panel_rect.left() + 6.0 * s, panel_rect.top() + 6.0 * s),
                        Vec2::splat(40.0 * s),
                    )
                },
                |r| {
                    let sz = r[3].max(20.0);
                    Rect::from_min_size(Pos2::new(r[0], r[1]), Vec2::splat(sz))
                },
            );
        let img_path = self
            .doc("resource/UI/BackgroundPanel.res")
            .and_then(|d| d.find("ExclamationPanel"))
            .map(|c| c.image.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "gfx/vgui/CS_logo".to_string());
        let is_cs_brand_logo = matches!(
            img_path.to_ascii_lowercase().as_str(),
            "gfx/vgui/cs_logo" | "gfx/vgui/cs_logo.tga"
        );
        // Load retail `gfx/vgui/CS_logo.tga` from VFS first; only fall back to the clean-room
        // brand emblem when VFS lacks Steam assets (e.g. `--demo` mode).
        let panel_logo = self.ensure_texture(ctx, vfs, &img_path).or_else(|| {
            if is_cs_brand_logo {
                self.brand_panel_logo
                    .get_or_insert_with(|| {
                        crate::ui::vgui_assets::load_brand_logo_texture(
                            ctx,
                            "vgui_cs16rs_panel_logo",
                        )
                    })
                    .clone()
            } else {
                None
            }
        });
        if let Some(tex) = panel_logo {
            draw_vgui_image_panel(painter, icon_rect, Some(&tex), icon_col);
        }

        if !caption.is_empty() {
            let cap_rect = self
                .doc_control_rect("resource/UI/BackgroundPanel.res", "CaptionLabel", vp)
                .map_or_else(
                    || {
                        Rect::from_min_size(
                            Pos2::new(client_vp.left() + 70.0 * s, client_vp.top() + 22.0 * s),
                            Vec2::new(450.0 * s, 48.0 * s),
                        )
                    },
                    |r| Rect::from_min_size(Pos2::new(r[0], r[1]), Vec2::new(r[2], r[3])),
                );
            let screen_h = screen.height().round().max(480.0) as u32;
            self.font_atlas.paint_text_with_scale(
                painter,
                ctx,
                vfs,
                &self.client_scheme.fonts,
                "client",
                "Title",
                screen_h,
                cap_rect,
                caption,
                title_col,
                TextAlignment::West,
                false,
                s,
            );
        }

        client_vp
    }

    /// Render a `ClientScheme.res` translucent dark & amber button matching original Steam CS 1.6.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_client_button(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        vfs: Option<&Vfs>,
        id_salt: &str,
        rect: Rect,
        label: &str,
        default_button: bool,
        enabled: bool,
        selected: bool,
        font_name: &str,
        align: TextAlignment,
        screen_h: u32,
    ) -> egui::Response {
        self.draw_client_button_styled(
            ui,
            ctx,
            vfs,
            id_salt,
            rect,
            label,
            default_button,
            enabled,
            selected,
            false,
            font_name,
            align,
            screen_h,
        )
    }

    /// Render a `ClientScheme.res` translucent dark & amber button, with optional red
    /// unaffordable tint (`money < cost`) matching retail `CCSBuyMenu`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_client_button_styled(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
        vfs: Option<&Vfs>,
        id_salt: &str,
        rect: Rect,
        label: &str,
        _default_button: bool,
        enabled: bool,
        selected: bool,
        unaffordable: bool,
        font_name: &str,
        align: TextAlignment,
        screen_h: u32,
    ) -> egui::Response {
        let id = ui.make_persistent_id(id_salt);
        let interactive = enabled && !unaffordable;
        let sense = if interactive {
            Sense::click()
        } else {
            Sense::hover()
        };
        let resp = ui.interact(rect, id, sense);
        if interactive {
            self.track_interactive(id_salt, &resp);
        }

        let scheme = &self.client_scheme;
        let bg = if unaffordable {
            if resp.hovered() {
                Color32::from_rgba_unmultiplied(110, 18, 18, 128)
            } else {
                Color32::from_rgba_unmultiplied(64, 10, 10, 96)
            }
        } else if !enabled {
            scheme_color_or(
                scheme,
                "ButtonBG",
                Color32::from_rgba_unmultiplied(0, 0, 0, 64),
            )
        } else if resp.is_pointer_button_down_on() || resp.hovered() || selected {
            scheme_color_or(
                scheme,
                "SelectionBG",
                Color32::from_rgba_unmultiplied(255, 176, 0, 100),
            )
        } else {
            scheme_color_or(
                scheme,
                "ButtonBG",
                Color32::from_rgba_unmultiplied(0, 0, 0, 64),
            )
        };
        let border_col = if unaffordable {
            Color32::from_rgba_unmultiplied(180, 42, 42, 150)
        } else if !enabled {
            Color32::from_rgba_unmultiplied(80, 48, 0, 110)
        } else if resp.hovered() || selected {
            scheme_color_or(
                scheme,
                "BorderBuyPreset",
                Color32::from_rgba_unmultiplied(255, 176, 0, 220),
            )
        } else {
            scheme_color_or(
                scheme,
                "BorderBright",
                Color32::from_rgba_unmultiplied(188, 112, 0, 128),
            )
        };
        let fg = if unaffordable {
            Color32::from_rgb(205, 52, 52)
        } else if !enabled {
            scheme_color_or(scheme, "DisabledText1", Color32::from_rgb(80, 48, 0))
        } else if resp.hovered() || selected {
            scheme_color_or(scheme, "BrightControlText", Color32::from_rgb(255, 200, 40))
        } else {
            scheme_color_or(scheme, "ControlText", Color32::from_rgb(255, 176, 0))
        };

        let r = Rect::from_min_max(
            Pos2::new(rect.left().round(), rect.top().round()),
            Pos2::new(rect.right().round(), rect.bottom().round()),
        );
        let painter = ui.painter();
        painter.rect_filled(r, 0.0, bg);
        painter.rect_filled(
            Rect::from_min_max(r.min, Pos2::new(r.right(), r.top() + 1.0)),
            0.0,
            border_col,
        );
        painter.rect_filled(
            Rect::from_min_max(r.min, Pos2::new(r.left() + 1.0, r.bottom())),
            0.0,
            border_col,
        );
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(r.left(), r.bottom() - 1.0), r.max),
            0.0,
            border_col,
        );
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(r.right() - 1.0, r.top()), r.max),
            0.0,
            border_col,
        );

        let text_rect = client_button_text_rect(r, align);
        let (clean_label, _) = crate::ui::vgui2::font_atlas::strip_vgui_hotkey(label);
        let client_fonts = self.client_scheme.fonts.clone();
        let measured_w = self
            .font_atlas
            .measure_text_with_scale(
                ctx,
                vfs,
                &client_fonts,
                "client",
                font_name,
                screen_h,
                &clean_label,
                1.0,
            )
            .x;
        // Preserve 1.0 scale when the caption fits (all standard CS 1.6 English buy buttons),
        // and shrink cleanly only when long translations or narrow viewports would clip.
        let fit_scale = if measured_w > text_rect.width() && measured_w > 1.0 {
            (text_rect.width() / measured_w).clamp(0.75, 1.0)
        } else {
            1.0
        };
        self.font_atlas.paint_text_with_scale(
            painter,
            ctx,
            vfs,
            &client_fonts,
            "client",
            font_name,
            screen_h,
            text_rect,
            &clean_label,
            fg,
            align,
            false,
            fit_scale,
        );
        resp
    }

    /// Render a `TrackerScheme.res` Steam 2003 beveled button with `Default` scheme font and UI sounds.
    pub fn draw_tracker_button(
        &mut self,
        ui: &mut egui::Ui,
        vfs: Option<&Vfs>,
        palette: VguiPalette,
        cfg: &TrackerButtonCfg<'_>,
    ) -> egui::Response {
        let ctx = ui.ctx().clone();
        let screen_h = ctx.content_rect().height().round().max(480.0) as u32;
        let tracker_fonts = self.tracker_scheme.fonts.clone();
        let (clean, _) = crate::ui::vgui2::font_atlas::strip_vgui_hotkey(cfg.label);
        let text_w = self
            .font_atlas
            .measure_text(
                &ctx,
                vfs,
                &tracker_fonts,
                "tracker",
                "Default",
                screen_h,
                &clean,
            )
            .x;
        let desired = Vec2::new(cfg.min_size.x.max(text_w + 18.0), cfg.min_size.y.max(22.0));
        let (rect, resp) = ui.allocate_exact_size(
            desired,
            if cfg.enabled {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        if cfg.enabled {
            self.track_interactive(cfg.id, &resp);
        }
        let down = cfg.enabled && resp.is_pointer_button_down_on();
        let bg = if !cfg.enabled {
            palette.control_bg
        } else if down {
            palette.window_bg
        } else if resp.hovered() {
            palette.control_dark_bg
        } else {
            palette.control_bg
        };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::ZERO, bg);
        paint_vgui_bevel(p, rect, !down, palette);
        if cfg.default_btn {
            p.rect_stroke(
                rect.shrink(2.0),
                CornerRadius::ZERO,
                Stroke::new(1.0, Color32::BLACK),
                StrokeKind::Inside,
            );
        }
        let fg = if !cfg.enabled {
            palette.dim_text
        } else if resp.hovered() || down {
            palette.bright_control_text
        } else {
            palette.base_text
        };
        self.font_atlas.paint_text(
            p,
            &ctx,
            vfs,
            &tracker_fonts,
            "tracker",
            "Default",
            screen_h,
            rect.shrink2(Vec2::new(6.0, 0.0)),
            cfg.label,
            fg,
            VguiTextDrawOpts {
                align: TextAlignment::Center,
                process_hotkey: true,
                proportional_scale: false,
            },
        );
        resp
    }

    /// Render a `TrackerScheme.res` tab strip button with golden active text and rollover/click sounds.
    pub fn draw_tracker_tab(
        &mut self,
        ui: &mut egui::Ui,
        vfs: Option<&Vfs>,
        palette: VguiPalette,
        id: &str,
        label: &str,
        selected: bool,
    ) -> bool {
        let ctx = ui.ctx().clone();
        let screen_h = ctx.content_rect().height().round().max(480.0) as u32;
        let tracker_fonts = self.tracker_scheme.fonts.clone();
        let text_w = self
            .font_atlas
            .measure_text(
                &ctx,
                vfs,
                &tracker_fonts,
                "tracker",
                "Default",
                screen_h,
                label,
            )
            .x;
        let (rect, resp) =
            ui.allocate_exact_size(Vec2::new((text_w + 18.0).max(58.0), 22.0), Sense::click());
        self.track_interactive(id, &resp);
        let fill = if selected {
            palette.control_bg
        } else if resp.hovered() {
            palette.control_dark_bg
        } else {
            palette.window_bg
        };
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::ZERO, fill);
        let top_col = if selected {
            palette.border_bright
        } else {
            palette.border_dark
        };
        let side_col = if selected {
            palette.border_dark
        } else {
            palette.border_bright
        };
        p.line_segment(
            [rect.left_top(), rect.right_top()],
            Stroke::new(1.0, top_col),
        );
        p.line_segment(
            [rect.left_top(), rect.left_bottom()],
            Stroke::new(1.0, top_col),
        );
        p.line_segment(
            [rect.right_top(), rect.right_bottom()],
            Stroke::new(1.0, side_col),
        );
        if !selected {
            p.line_segment(
                [rect.left_bottom(), rect.right_bottom()],
                Stroke::new(1.0, palette.border_bright),
            );
        }
        let fg = if selected || resp.hovered() {
            palette.bright_control_text
        } else {
            palette.base_text
        };
        self.font_atlas.paint_text(
            p,
            &ctx,
            vfs,
            &tracker_fonts,
            "tracker",
            "Default",
            screen_h,
            rect.shrink2(Vec2::new(6.0, 0.0)),
            label,
            fg,
            VguiTextDrawOpts {
                align: TextAlignment::Center,
                process_hotkey: true,
                proportional_scale: false,
            },
        );
        resp.clicked()
    }

    /// Paint a `.res` document's visible controls directly into `ui` and return emitted commands.
    pub fn paint_res_controls(
        &mut self,
        ui: &mut egui::Ui,
        doc_path: &str,
        origin_rect: Rect,
        loc: Option<&LocalizationTable>,
        vfs: Option<&Vfs>,
        palette: VguiPalette,
    ) -> Vec<VguiEvent> {
        let viewport = [
            origin_rect.left(),
            origin_rect.top(),
            origin_rect.width(),
            origin_rect.height(),
        ];
        let nodes =
            self.compute_layout_mode(doc_path, viewport, VguiCoordMode::Proportional640, loc);
        let key = doc_path.replace('\\', "/").to_ascii_lowercase();
        let specs = self.docs.get(&key).cloned();
        let screen_h = ui.ctx().content_rect().height().round().max(480.0) as u32;
        let ctx = ui.ctx().clone();
        let tc = TrackerCtx {
            ctx: &ctx,
            vfs,
            palette,
            screen_h,
            scale: 1.0,
        };
        let mut out = Vec::new();
        for n in &nodes {
            if !n.visible {
                continue;
            }
            let rect = Rect::from_min_size(
                Pos2::new(n.rect[0], n.rect[1]),
                Vec2::new(n.rect[2], n.rect[3]),
            );
            let spec = specs.as_ref().and_then(|d| d.find(&n.field_name));
            match n.kind {
                ControlKind::Panel => {
                    draw_vgui_panel(ui.painter(), rect, palette.control_bg, palette, false);
                }
                ControlKind::Frame => {
                    draw_vgui_panel(ui.painter(), rect, palette.window_bg, palette, true);
                }
                ControlKind::Divider => {
                    ui.painter().rect_filled(rect, 0.0, palette.border_dark);
                }
                ControlKind::Label => {
                    let fg =
                        spec.map_or(palette.base_text, |s| resolve_vgui_text_color(s, palette));
                    let font_name = if n.font.is_empty() {
                        "Default"
                    } else {
                        n.font.as_str()
                    };
                    self.font_atlas.paint_text(
                        ui.painter(),
                        &ctx,
                        vfs,
                        &self.tracker_scheme.fonts,
                        "tracker",
                        font_name,
                        screen_h,
                        rect,
                        &n.label,
                        fg,
                        VguiTextDrawOpts {
                            align: n.align,
                            process_hotkey: false,
                            proportional_scale: true,
                        },
                    );
                }
                ControlKind::Button | ControlKind::MouseOverPanelButton => {
                    let def = n.default_button;
                    let font_name = if n.font.is_empty() {
                        "Default"
                    } else {
                        n.font.as_str()
                    };
                    let id =
                        ui.make_persistent_id(("vgui_res_btn", &n.field_name, rect.left() as i32));
                    let resp = ui.interact(
                        rect,
                        id,
                        if n.enabled {
                            Sense::click()
                        } else {
                            Sense::hover()
                        },
                    );
                    if n.enabled {
                        self.track_interactive(&n.field_name, &resp);
                    }
                    let bg = if !n.enabled {
                        palette.control_bg
                    } else if resp.is_pointer_button_down_on() {
                        palette.control_dark_bg
                    } else if resp.hovered() {
                        palette.selection_bg
                    } else {
                        palette.control_bg
                    };
                    draw_vgui_panel(
                        ui.painter(),
                        rect,
                        bg,
                        palette,
                        resp.is_pointer_button_down_on(),
                    );
                    if def {
                        ui.painter().rect_stroke(
                            rect.shrink(1.0),
                            0.0,
                            Stroke::new(1.0, Color32::BLACK),
                            StrokeKind::Inside,
                        );
                    }
                    let fg = if n.enabled {
                        palette.bright_control_text
                    } else {
                        palette.dim_text
                    };
                    self.font_atlas.paint_text(
                        ui.painter(),
                        &ctx,
                        vfs,
                        &self.tracker_scheme.fonts,
                        "tracker",
                        font_name,
                        screen_h,
                        rect.shrink2(Vec2::new(6.0, 2.0)),
                        &n.label,
                        fg,
                        VguiTextDrawOpts {
                            align: TextAlignment::Center,
                            process_hotkey: true,
                            proportional_scale: true,
                        },
                    );
                    if resp.clicked() {
                        out.push(VguiEvent::Command {
                            field: n.field_name.clone(),
                            command: n.command.clone(),
                        });
                    }
                }
                ControlKind::ImagePanel => {
                    let tex = spec
                        .filter(|s| !s.image.is_empty())
                        .and_then(|s| self.ensure_texture(&ctx, vfs, &s.image));
                    draw_vgui_image_panel(ui.painter(), rect, tex.as_ref(), Color32::WHITE);
                }
                ControlKind::ProgressBar => {
                    let frac = match self.get_state(&n.field_name) {
                        Some(VguiControlState::Progress(f)) => *f,
                        _ => 0.0,
                    };
                    draw_vgui_progress_bar(ui.painter(), rect, frac, palette);
                }
                ControlKind::CheckButton => {
                    let key = n.field_name.to_ascii_lowercase();
                    let mut checked = match self.states.get(&key) {
                        Some(VguiControlState::Check(b)) => *b,
                        _ => false,
                    };
                    let toggled = draw_tracker_check_button_rect(
                        ui,
                        self,
                        &tc,
                        &format!("vgui_chk_{key}"),
                        rect,
                        &mut checked,
                        &n.label,
                        n.enabled,
                    );
                    if toggled {
                        self.states.insert(key, VguiControlState::Check(checked));
                        self.ui_sounds.push(VguiUiSound::Click);
                        out.push(VguiEvent::ValueChanged {
                            field: n.field_name.clone(),
                        });
                    }
                }
                ControlKind::Slider => {
                    let key = n.field_name.to_ascii_lowercase();
                    let mut st = match self.states.get(&key) {
                        Some(VguiControlState::Slider(s)) => s.clone(),
                        _ => VguiSliderState {
                            value: 0.5,
                            min: 0.0,
                            max: 1.0,
                        },
                    };
                    let (smin, smax) = (st.min, st.max);
                    let changed = draw_tracker_slider_rect(
                        ui,
                        self,
                        &tc,
                        &format!("vgui_sld_{key}"),
                        rect,
                        &mut st.value,
                        smin,
                        smax,
                        &n.label,
                        "",
                    );
                    if changed {
                        self.states.insert(key, VguiControlState::Slider(st));
                        out.push(VguiEvent::ValueChanged {
                            field: n.field_name.clone(),
                        });
                    }
                }
                ControlKind::ComboBox => {
                    let key = n.field_name.to_ascii_lowercase();
                    let mut st = match self.states.get(&key) {
                        Some(VguiControlState::Combo(c)) => c.clone(),
                        _ => VguiComboState::default(),
                    };
                    let items = st.items.clone();
                    let changed = draw_tracker_combo_box_rect(
                        ui,
                        self,
                        &tc,
                        &format!("vgui_cmb_{key}"),
                        rect,
                        &items,
                        &mut st.selected,
                        n.enabled,
                    );
                    if changed {
                        self.states.insert(key, VguiControlState::Combo(st));
                        self.ui_sounds.push(VguiUiSound::Click);
                        out.push(VguiEvent::ValueChanged {
                            field: n.field_name.clone(),
                        });
                    }
                }
                ControlKind::TextEntry => {
                    let key = n.field_name.to_ascii_lowercase();
                    let mut txt = match self.states.get(&key) {
                        Some(VguiControlState::Text(s)) => s.clone(),
                        _ => String::new(),
                    };
                    let changed = draw_tracker_text_entry_rect(
                        ui,
                        self,
                        &tc,
                        &format!("vgui_txt_{key}"),
                        rect,
                        &mut txt,
                        false,
                        false,
                        n.enabled,
                    );
                    if changed {
                        self.states.insert(key, VguiControlState::Text(txt));
                        out.push(VguiEvent::ValueChanged {
                            field: n.field_name.clone(),
                        });
                    }
                }
                ControlKind::ListPanel => {
                    let key = n.field_name.to_ascii_lowercase();
                    let mut list = match self.states.get(&key) {
                        Some(VguiControlState::List(l)) => l.clone(),
                        _ => default_list_state(&[("Item", 120)]),
                    };
                    let cols: Vec<(String, f32)> = list
                        .columns
                        .iter()
                        .map(|c| (c.name.clone(), c.width as f32))
                        .collect();
                    let col_refs: Vec<(&str, f32)> =
                        cols.iter().map(|(n, w)| (n.as_str(), *w)).collect();
                    let dbl = draw_tracker_list_panel_rect(
                        ui,
                        self,
                        &tc,
                        &format!("vgui_lst_{key}"),
                        rect,
                        &col_refs,
                        &list.rows,
                        &mut list.selected_row,
                    );
                    self.states.insert(key, VguiControlState::List(list));
                    if let Some(row) = dbl {
                        self.ui_sounds.push(VguiUiSound::Click);
                        out.push(VguiEvent::ListDoubleClicked {
                            field: n.field_name.clone(),
                            row,
                        });
                    }
                }
                ControlKind::RichText => {
                    let key = n.field_name.to_ascii_lowercase();
                    let rt = match self.states.get(&key) {
                        Some(VguiControlState::RichText(r)) => r.clone(),
                        _ => VguiRichTextState::default(),
                    };
                    draw_tracker_rich_text_rect(ui, self, &tc, rect, &rt);
                }
                ControlKind::PropertySheet => {
                    let key = n.field_name.to_ascii_lowercase();
                    let mut sheet = match self.states.get(&key) {
                        Some(VguiControlState::PropertySheet(s)) => s.clone(),
                        _ => default_sheet_state(&["Page 1"]),
                    };
                    let prev_tab = sheet.active_tab;
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        draw_vgui_property_sheet(ui, &mut sheet, palette, |_, _| {});
                    });
                    let tab_changed = sheet.active_tab != prev_tab;
                    let new_tab = sheet.active_tab;
                    self.states
                        .insert(key, VguiControlState::PropertySheet(sheet));
                    if tab_changed {
                        self.ui_sounds.push(VguiUiSound::Click);
                        out.push(VguiEvent::TabChanged {
                            field: n.field_name.clone(),
                            tab: new_tab,
                        });
                    }
                }
                ControlKind::Html => {
                    let key = n.field_name.to_ascii_lowercase();
                    let raw = match self.states.get(&key) {
                        Some(VguiControlState::Text(s)) => s.clone(),
                        _ => n.label.clone(),
                    };
                    let doc = parse_html_doc(&raw);
                    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                        paint_html_doc_vgui(ui, &doc, self, vfs, VguiSchemeKind::Tracker, screen_h);
                    });
                }
                ControlKind::Menu | ControlKind::Unknown => {}
            }
        }
        out
    }
}

pub fn default_list_state(cols: &[(&str, u32)]) -> VguiListPanelState {
    VguiListPanelState {
        columns: cols
            .iter()
            .map(|(n, w)| super::controls::ListColumn {
                name: (*n).to_string(),
                width: *w,
            })
            .collect(),
        rows: Vec::new(),
        sort_col: 0,
        sort_dir: None,
        selected_row: None,
    }
}

pub fn default_combo_state(items: &[&str], selected: usize) -> VguiComboState {
    VguiComboState {
        items: items.iter().map(|s| (*s).to_string()).collect(),
        selected,
    }
}

pub fn default_sheet_state(tabs: &[&str]) -> VguiPropertySheetState {
    VguiPropertySheetState {
        tabs: tabs.iter().map(|s| (*s).to_string()).collect(),
        active_tab: 0,
    }
}

pub fn default_rich_text() -> VguiRichTextState {
    VguiRichTextState::default()
}

/// Compute padded text rect inside a `ClientScheme.res` button so `West`-aligned labels
/// like `"6 PRIMARY AMMO"` and `"7 SECONDARY AMMO"` keep crisp left inset without right-side clipping.
pub fn client_button_text_rect(rect: Rect, align: TextAlignment) -> Rect {
    let (left_pad, right_pad) = match align {
        TextAlignment::West | TextAlignment::NorthWest | TextAlignment::SouthWest => (4.0, 2.0),
        TextAlignment::East | TextAlignment::NorthEast | TextAlignment::SouthEast => (2.0, 4.0),
        TextAlignment::Center | TextAlignment::North | TextAlignment::South => (3.0, 3.0),
    };
    Rect::from_min_max(
        Pos2::new((rect.left() + left_pad).min(rect.right()), rect.top()),
        Pos2::new(
            (rect.right() - right_pad).max(rect.left() + left_pad),
            rect.bottom(),
        ),
    )
}

/// Retail VGUI draws `<=64px` UI art (icons, check boxes, arrows) texel-exact; larger artwork
/// (backgrounds, logos) is bilinear filtered.
fn ui_texture_options(width: usize, height: usize) -> egui::TextureOptions {
    if width <= 64 && height <= 64 {
        egui::TextureOptions::NEAREST
    } else {
        egui::TextureOptions::LINEAR
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn gap_165_small_ui_icons_use_nearest_and_large_art_linear() {
        use super::ui_texture_options;
        assert_eq!(ui_texture_options(16, 16), egui::TextureOptions::NEAREST);
        assert_eq!(ui_texture_options(64, 64), egui::TextureOptions::NEAREST);
        assert_eq!(ui_texture_options(65, 32), egui::TextureOptions::LINEAR);
        assert_eq!(ui_texture_options(32, 128), egui::TextureOptions::LINEAR);
    }

    use super::*;

    #[test]
    fn gap_162_res_runtime_controls_paint_without_egui_text() {
        fn ctl(kind: &str, name: &str, y: i32, extra: &str) -> String {
            format!(
                "\"{name}\"\n{{\n\"ControlName\" \"{kind}\"\n\"fieldName\" \"{name}\"\n\"xpos\" \"10\"\n\"ypos\" \"{y}\"\n\"wide\" \"240\"\n\"tall\" \"22\"\n\"visible\" \"1\"\n\"enabled\" \"1\"\n{extra}}}\n"
            )
        }
        let mut res = String::from("\"t.res\"\n{\n");
        res.push_str(&ctl(
            "CheckButton",
            "Chk",
            10,
            "\"labelText\" \"Checked\"\n",
        ));
        res.push_str(&ctl("Slider", "Sld", 40, "\"labelText\" \"Volume\"\n"));
        res.push_str(&ctl("ComboBox", "Cmb", 70, ""));
        res.push_str(&ctl("TextEntry", "Txt", 100, ""));
        res.push_str(&ctl("ListPanel", "Lst", 130, ""));
        res.push_str(&ctl("RichText", "Rch", 160, ""));
        res.push_str(&ctl(
            "HTML",
            "Htm",
            190,
            "\"labelText\" \"<ul><li>one</li></ul>\"\n",
        ));
        res.push_str("}\n");

        let mut rt = VguiRuntime::new();
        rt.insert_res("t.res", &res);
        rt.set_state(
            "Cmb",
            VguiControlState::Combo(default_combo_state(&["Alpha", "Beta"], 1)),
        );
        let mut rich = default_rich_text();
        rich.lines
            .push(("console line".to_string(), [255, 255, 255, 255]));
        rt.set_state("Rch", VguiControlState::RichText(rich));
        let mut list = default_list_state(&[("Name", 120)]);
        list.rows.push(vec!["row one".to_string()]);
        rt.set_state("Lst", VguiControlState::List(list));

        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 480.0))),
            ..Default::default()
        };
        let mut drawn = 0usize;
        let mut out = ctx.run_ui(raw, |ui| {
            let origin = Rect::from_min_size(Pos2::ZERO, Vec2::new(640.0, 480.0));
            let palette = VguiPalette::from(cs_assets::scheme::VguiColors::default());
            rt.paint_res_controls(ui, "t.res", origin, None, None, palette);
            drawn = ui.ctx().input(|_| 1);
        });
        out.textures_delta.clear();
        assert_eq!(drawn, 1);
        assert!(!out.shapes.is_empty());
        // egui `TextEdit` keeps an invisible (transparent) galley for caret/hit testing; any
        // *visible* egui text is the smooth-font leak.
        let galleys = out
            .shapes
            .iter()
            .filter(|s| match &s.shape {
                egui::epaint::Shape::Text(t) => {
                    t.override_text_color != Some(Color32::TRANSPARENT)
                        && t.galley
                            .job
                            .sections
                            .iter()
                            .any(|sec| sec.format.color.a() > 0)
                }
                _ => false,
            })
            .count();
        assert_eq!(
            galleys, 0,
            "CheckButton/Slider/ComboBox/TextEntry/ListPanel/RichText/HTML must not use egui text"
        );
    }
}
