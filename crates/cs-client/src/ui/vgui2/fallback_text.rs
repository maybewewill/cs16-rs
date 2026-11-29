//! VGUI2 hinted text for the places that have no [`VguiRuntime`](super::VguiRuntime) at hand
//! (HUD debug labels, mod prompts, scoreboard rows before the scheme fonts exist, ...).
//!
//! Retail never draws smooth anti-aliased text: every glyph comes from the GDI-matched, `NEAREST`
//! filtered [`VguiFontAtlas`] (skrifa Mono-hinted rasteriser). These helpers keep one per-thread
//! atlas with the default `Tahoma` scheme face (the `TrackerScheme.res` `Default` font family),
//! so a caller without a runtime still gets the same pixel-snapped glyphs instead of an egui
//! `FontId::proportional` galley.

use std::cell::RefCell;

use cs_assets::vgui_font::{SchemeFontSet, SchemeFontVariant};
use cs_assets::vgui_res::TextAlignment;
use egui::{Align2, Color32, Pos2, Rect, Vec2};

use cs_vfs::Vfs;

use super::font_atlas::VguiFontAtlas;

/// `SchemeFontSet::default()` has no entries, so the atlas resolves `Default` to the built-in
/// `Tahoma 14` variant and `tall_scale` picks the pixel height.
const BASE_TALL: f32 = 16.0;

/// The scheme font name of the fixed-width face (`Courier New`, GDI `Courier`).
const MONO_FONT: &str = "FallbackMono";

fn fallback_fonts() -> SchemeFontSet {
    let mut set = SchemeFontSet::default();
    set.fonts.insert(
        "default".to_string(),
        vec![SchemeFontVariant {
            name: "Tahoma".to_string(),
            tall: BASE_TALL,
            ..SchemeFontVariant::default()
        }],
    );
    set.fonts.insert(
        MONO_FONT.to_ascii_lowercase(),
        vec![SchemeFontVariant {
            name: "Courier New".to_string(),
            tall: BASE_TALL,
            ..SchemeFontVariant::default()
        }],
    );
    set
}

/// One text run [`paint_spec`] drew, recorded while capture is on so layout/colour can be asserted
/// without decoding glyph meshes (hinted text is a textured mesh, not an egui text shape).
#[derive(Debug, Clone, PartialEq)]
pub struct PaintedText {
    pub text: String,
    pub rect: Rect,
    pub color: Color32,
}

thread_local! {
    static PAINTED: RefCell<Vec<PaintedText>> = const { RefCell::new(Vec::new()) };
    static CAPTURE: std::cell::Cell<bool> = const { std::cell::Cell::new(cfg!(test)) };
}

/// Turns recording of painted text runs on or off for this thread (on by default in this
/// crate's own unit tests; integration tests call this).
pub fn set_capture(on: bool) {
    CAPTURE.with(|c| c.set(on));
    if !on {
        PAINTED.with(|p| p.borrow_mut().clear());
    }
}

/// Drains the text runs painted on this thread since the last call.
pub fn take_painted() -> Vec<PaintedText> {
    PAINTED.with(|p| std::mem::take(&mut *p.borrow_mut()))
}

type WeakTexMgr = std::sync::Weak<egui::mutex::RwLock<egui::epaint::TextureManager>>;

struct FallbackState {
    fonts: SchemeFontSet,
    vfs: Option<Vfs>,
    atlases: Vec<(WeakTexMgr, VguiFontAtlas)>,
}

thread_local! {
    static STATE: RefCell<FallbackState> = RefCell::new(FallbackState {
        fonts: fallback_fonts(),
        vfs: None,
        atlases: Vec::new(),
    });
}

fn with_atlas_for_ctx<R>(
    ctx: &egui::Context,
    f: impl FnOnce(&mut VguiFontAtlas, &SchemeFontSet, Option<&Vfs>) -> R,
) -> R {
    let tm = ctx.tex_manager();
    let ptr = std::sync::Arc::as_ptr(&tm);
    STATE.with(|s| {
        let state = &mut *s.borrow_mut();
        // Prune dropped contexts while holding `tm` alive so weak pointers never ABA-alias.
        state.atlases.retain(|(w, _)| w.strong_count() > 0);
        let idx = match state.atlases.iter().position(|(w, _)| w.as_ptr() == ptr) {
            Some(i) => i,
            None => {
                state
                    .atlases
                    .push((std::sync::Arc::downgrade(&tm), VguiFontAtlas::new()));
                state.atlases.len() - 1
            }
        };
        let (_, atlas) = &mut state.atlases[idx];
        f(atlas, &state.fonts, state.vfs.as_ref())
    })
}

/// The `tall_scale` for a face drawn at an em of `font.size` pixels. VGUI2 sizes fonts by their
/// GDI cell height (`tall` = ascent + descent, `Surface::GetFontTall`), whereas the old egui
/// sizes were em sizes; the cell height for a given em comes from the loaded face's own metrics
/// (Tahoma is 1.207 em, Courier New 1.133 em, ...), not a guessed constant.
fn tall_scale(
    atlas: &mut VguiFontAtlas,
    fonts: &SchemeFontSet,
    vfs: Option<&Vfs>,
    font: FontSpec,
) -> f32 {
    let cell = atlas
        .cell_height_for_ppem(vfs, fonts, "fallback", font.name(), 720, font.size)
        // No resolvable face: the Tahoma ratio keeps the last-resort layout plausible.
        .unwrap_or(font.size * 1.207);
    (cell / BASE_TALL).max(0.25)
}

/// Gives the fallback atlas the mounted game files and the scheme's custom font files, so the
/// scheme faces (`resource/*.ttf`, needed on wasm where no system fonts exist) resolve. Called
/// by [`VguiRuntime::load_scheme_fonts`](super::VguiRuntime::load_scheme_fonts).
pub fn configure(vfs: Option<&Vfs>, scheme: &SchemeFontSet) {
    STATE.with(|s| {
        let state = &mut *s.borrow_mut();
        state.vfs = vfs.cloned();
        state.fonts.custom_font_files = scheme.custom_font_files.clone();
        state.atlases.retain(|(w, _)| w.strong_count() > 0);
        for (_, atlas) in &mut state.atlases {
            atlas.clear();
        }
    });
}

/// Drops every cached glyph tier and texture (GPU backend / egui context rebuilds), see
/// [`VguiRuntime::invalidate_cache`](super::VguiRuntime::invalidate_cache).
pub fn clear() {
    STATE.with(|s| {
        s.borrow_mut().atlases.clear();
    });
}

/// A hinted face at a pixel size: the replacement for an egui `FontId`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FontSpec {
    pub size: f32,
    pub mono: bool,
}

impl FontSpec {
    /// The `TrackerScheme.res` `Default` family (Tahoma).
    pub fn proportional(size: f32) -> Self {
        Self { size, mono: false }
    }

    /// A fixed-width face (Courier New).
    pub fn monospace(size: f32) -> Self {
        Self { size, mono: true }
    }

    fn name(self) -> &'static str {
        if self.mono { MONO_FONT } else { "Default" }
    }
}

/// Pixel size of `text` drawn at `size_px` (cell height).
pub fn measure(ctx: &egui::Context, text: &str, size_px: f32) -> Vec2 {
    measure_spec(ctx, text, FontSpec::proportional(size_px))
}

/// [`measure`] for an explicit [`FontSpec`]. Multi-line text (`\n`) stacks its lines.
pub fn measure_spec(ctx: &egui::Context, text: &str, font: FontSpec) -> Vec2 {
    if text.is_empty() {
        return Vec2::ZERO;
    }
    let line_h = measure_line(ctx, "Ay", font).y;
    let mut width = 0.0f32;
    let mut lines = 0usize;
    for line in text.split('\n') {
        lines += 1;
        if !line.is_empty() {
            width = width.max(measure_line(ctx, line, font).x);
        }
    }
    Vec2::new(width, line_h * lines as f32)
}

/// One line (no `\n`) through the hinted atlas.
fn measure_line(ctx: &egui::Context, line: &str, font: FontSpec) -> Vec2 {
    let m = with_atlas_for_ctx(ctx, |atlas, fonts, vfs| {
        let scale = tall_scale(atlas, fonts, vfs, font);
        atlas.measure_text_with_scale(ctx, vfs, fonts, "fallback", font.name(), 720, line, scale)
    });
    if m.x > 0.5 && m.y > 0.5 {
        m
    } else {
        // No usable TrueType face on this machine: a coarse monospace estimate keeps layout sane.
        Vec2::new(
            line.chars().count() as f32 * font.size * 0.55,
            font.size * 1.2,
        )
    }
}

/// Top-left corner of a `size`-sized box anchored at `pos` by `anchor`.
fn anchored_min(anchor: Align2, pos: Pos2, size: Vec2) -> Pos2 {
    let x = match anchor.x() {
        egui::Align::LEFT => pos.x,
        egui::Align::Center => pos.x - size.x * 0.5,
        egui::Align::RIGHT => pos.x - size.x,
    };
    let y = match anchor.y() {
        egui::Align::TOP => pos.y,
        egui::Align::Center => pos.y - size.y * 0.5,
        egui::Align::BOTTOM => pos.y - size.y,
    };
    Pos2::new(x.round(), y.round())
}

/// Paints `text` hinted, anchored at `pos`. Returns the painted size.
pub fn paint(
    painter: &egui::Painter,
    ctx: &egui::Context,
    anchor: Align2,
    pos: Pos2,
    text: &str,
    size_px: f32,
    color: Color32,
) -> Vec2 {
    paint_spec(
        painter,
        ctx,
        anchor,
        pos,
        text,
        FontSpec::proportional(size_px),
        color,
    )
    .size()
}

/// [`paint`] for an explicit [`FontSpec`]; returns the painted rectangle.
pub fn paint_spec(
    painter: &egui::Painter,
    ctx: &egui::Context,
    anchor: Align2,
    pos: Pos2,
    text: &str,
    font: FontSpec,
    color: Color32,
) -> Rect {
    if text.is_empty() {
        return Rect::from_min_size(pos, Vec2::ZERO);
    }
    let size = measure_spec(ctx, text, font);
    let min = anchored_min(anchor, pos, size);
    let rect = Rect::from_min_size(min, size);
    if CAPTURE.with(std::cell::Cell::get) {
        PAINTED.with(|p| {
            p.borrow_mut().push(PaintedText {
                text: text.to_string(),
                rect,
                color,
            });
        });
    }
    let line_h = (size.y / text.split('\n').count() as f32).max(1.0);
    for (i, line) in text.split('\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let lw = measure_line(ctx, line, font).x;
        let x = match anchor.x() {
            egui::Align::LEFT => min.x,
            egui::Align::Center => min.x + ((size.x - lw) * 0.5).floor(),
            egui::Align::RIGHT => min.x + (size.x - lw),
        };
        let row = Rect::from_min_size(
            Pos2::new(x, min.y + line_h * i as f32),
            Vec2::new(lw, line_h),
        );
        with_atlas_for_ctx(ctx, |atlas, fonts, vfs| {
            let scale = tall_scale(atlas, fonts, vfs, font);
            atlas.paint_text_with_scale(
                painter,
                ctx,
                vfs,
                fonts,
                "fallback",
                font.name(),
                720,
                row,
                line,
                color,
                TextAlignment::NorthWest,
                false,
                scale,
            );
        });
    }
    rect
}

/// `painter.text(pos, anchor, text, FontId, color)` with hinted VGUI2 glyphs instead of an egui
/// galley.
pub trait HintedText {
    fn hinted_text(
        &self,
        pos: Pos2,
        anchor: Align2,
        text: impl ToString,
        font: FontSpec,
        color: Color32,
    ) -> Rect;
}

impl HintedText for egui::Painter {
    fn hinted_text(
        &self,
        pos: Pos2,
        anchor: Align2,
        text: impl ToString,
        font: FontSpec,
        color: Color32,
    ) -> Rect {
        paint_spec(
            self,
            self.ctx(),
            anchor,
            pos,
            &text.to_string(),
            font,
            color,
        )
    }
}

/// [`paint`] with the 1px black drop shadow retail HUD text carries.
pub fn paint_shadowed(
    painter: &egui::Painter,
    ctx: &egui::Context,
    anchor: Align2,
    pos: Pos2,
    text: &str,
    size_px: f32,
    color: Color32,
) -> Vec2 {
    let shadow_a = (u16::from(color.a()) * 190 / 255) as u8;
    paint(
        painter,
        ctx,
        anchor,
        pos + Vec2::new(1.0, 1.0),
        text,
        size_px,
        Color32::from_black_alpha(shadow_a),
    );
    paint(painter, ctx, anchor, pos, text, size_px, color)
}

/// A hinted-text label that lays out like `ui.label` (allocates its measured size).
pub fn label(ui: &mut egui::Ui, text: &str, size_px: f32, color: Color32) -> egui::Response {
    let size = measure(ui.ctx(), text, size_px);
    let (rect, resp) = ui.allocate_exact_size(size.max(Vec2::new(1.0, 1.0)), egui::Sense::hover());
    paint(
        ui.painter(),
        ui.ctx(),
        Align2::LEFT_TOP,
        rect.min,
        text,
        size_px,
        color,
    );
    resp
}

/// Colours of a [`button`].
#[derive(Debug, Clone, Copy)]
pub struct ButtonStyle {
    pub text: Color32,
    pub fill: Color32,
    pub fill_hover: Color32,
    pub border: Color32,
}

/// A square-cornered VGUI2 push button with a hinted caption (no egui galley).
pub fn button(
    ui: &mut egui::Ui,
    text: &str,
    size_px: f32,
    style: ButtonStyle,
    min_size: Vec2,
) -> egui::Response {
    let text_size = measure(ui.ctx(), text, size_px);
    let size = (text_size + Vec2::new(16.0, 8.0)).max(min_size);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    let fill = if resp.hovered() {
        style.fill_hover
    } else {
        style.fill
    };
    ui.painter().rect_filled(rect, 0.0, fill);
    ui.painter().rect_stroke(
        rect,
        0.0,
        egui::Stroke::new(1.0, style.border),
        egui::StrokeKind::Inside,
    );
    paint(
        ui.painter(),
        ui.ctx(),
        Align2::CENTER_CENTER,
        rect.center(),
        text,
        size_px,
        style.text,
    );
    resp
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Retail `hhea` metrics (unitsPerEm 2048) of the faces `TrackerScheme.res` names:
    /// `(family, ascent, descent)`.
    const RETAIL_FACES: [(&str, f32, f32); 2] =
        [("Tahoma", 2049.0, 423.0), ("Verdana", 2059.0, 430.0)];

    #[test]
    fn gap_162_em_to_cell_height_follows_the_face_metrics_not_a_constant() {
        let ctx = egui::Context::default();
        let mut atlas = VguiFontAtlas::new();
        let mut checked = 0;
        for (family, asc, desc) in RETAIL_FACES {
            let mut set = SchemeFontSet::default();
            set.fonts.insert(
                "face".into(),
                vec![SchemeFontVariant {
                    name: family.to_string(),
                    tall: BASE_TALL,
                    ..SchemeFontVariant::default()
                }],
            );
            // Retail scheme sizes (cell heights) of the Default/DefaultSmall/Title style fonts.
            for em in [9.0f32, 11.0, 12.0, 13.0, 14.0, 16.0, 20.0, 24.0] {
                let Some(cell) =
                    atlas.cell_height_for_ppem(None, &set, "fallback", "Face", 720, em)
                else {
                    continue;
                };
                // GDI cell = hinted round(ascent) + round(descent) at that ppem.
                let expect = (em * asc / 2048.0).round() + (em * desc / 2048.0).round();
                assert_eq!(cell, expect, "{family} em {em}");
                // And it is the metric ratio (about 1.2 em), never the old 1.15 guess.
                assert!(cell >= em * 1.15, "{family} em {em} cell {cell}");
                checked += 1;
            }
        }
        let _ = ctx;
        if checked == 0 {
            if cfg!(windows) {
                panic!("Tahoma/Verdana ship with Windows; the metric test must have run");
            }
            eprintln!("no Tahoma/Verdana on this machine; skipped");
        }
    }

    #[test]
    fn gap_162_fallback_text_is_atlas_hinted_not_egui_galley() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 200.0))),
            ..Default::default()
        };
        let mut sized = Vec2::ZERO;
        let mut out = ctx.run_ui(raw, |ui| {
            let painter = ui.painter().clone();
            sized = paint(
                &painter,
                ui.ctx(),
                Align2::LEFT_TOP,
                Pos2::new(10.0, 10.0),
                "Hello",
                13.0,
                Color32::WHITE,
            );
        });
        out.textures_delta.clear();
        assert!(sized.x > 10.0 && sized.y > 5.0);
        // Hinted atlas glyphs are textured meshes in a user texture; egui galleys draw from the
        // built-in font texture (TextureId::Managed(0)).
        let user_text = out.shapes.iter().any(|s| match &s.shape {
            egui::epaint::Shape::Mesh(m) => m.texture_id != egui::TextureId::Managed(0),
            _ => false,
        });
        let galley = out
            .shapes
            .iter()
            .any(|s| matches!(s.shape, egui::epaint::Shape::Text(_)));
        // A machine with none of the scheme faces installed degrades to the last-resort path.
        if user_text {
            assert!(!galley, "no egui text galley when the atlas font resolved");
        } else if cfg!(windows) {
            panic!("Tahoma ships with Windows; the hinted atlas must have produced glyph meshes");
        } else {
            eprintln!("no Tahoma-compatible face on this machine; skipped hinted-glyph assertion");
        }
    }

    #[test]
    fn interleaved_egui_contexts_keep_independent_atlas_textures() {
        clear();
        let ctx_a = egui::Context::default();
        let ctx_b = egui::Context::default();
        let raw = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 200.0))),
            ..Default::default()
        };

        let render_hinted = |ctx: &egui::Context, text: &str| {
            ctx.run_ui(raw(), |ui| {
                let painter = ui.painter().clone();
                paint_spec(
                    &painter,
                    ui.ctx(),
                    Align2::LEFT_TOP,
                    Pos2::new(10.0, 10.0),
                    text,
                    FontSpec::monospace(14.0),
                    Color32::WHITE,
                );
            })
        };

        let mut out_a = render_hinted(&ctx_a, "$ 16000");
        let mut out_b = render_hinted(&ctx_b, "$ 16000");

        let collect_user_tex_ids = |out: &egui::FullOutput| -> Vec<egui::TextureId> {
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::epaint::Shape::Mesh(m) if m.texture_id != egui::TextureId::Managed(0) => {
                        Some(m.texture_id)
                    }
                    _ => None,
                })
                .collect()
        };

        let ids_a = collect_user_tex_ids(&out_a);
        let ids_b = collect_user_tex_ids(&out_b);
        assert!(
            !ids_a.is_empty(),
            "first context must emit hinted glyph mesh"
        );
        assert!(
            !ids_b.is_empty(),
            "second context on same thread must also emit hinted glyph mesh"
        );
        for id in &ids_b {
            assert!(
                out_b.textures_delta.set.iter().any(|(tid, _)| tid == id),
                "second context must upload its own atlas texture {id:?} rather than reusing first context's stale handle"
            );
        }
        out_a.textures_delta.clear();
        out_b.textures_delta.clear();

        // Dropping `ctx_a` and opening `ctx_c` prunes the dead entry and isolates `ctx_c`.
        drop(ctx_a);
        let ctx_c = egui::Context::default();
        let mut out_c = render_hinted(&ctx_c, "+ 100");
        let ids_c = collect_user_tex_ids(&out_c);
        assert!(
            !ids_c.is_empty(),
            "third context must emit hinted glyph mesh"
        );
        for id in &ids_c {
            assert!(
                out_c.textures_delta.set.iter().any(|(tid, _)| tid == id),
                "third context must upload its own atlas texture {id:?}"
            );
        }
        out_c.textures_delta.clear();
        clear();
    }
}
