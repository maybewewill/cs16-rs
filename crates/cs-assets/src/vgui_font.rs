//! TrueType bytecode-hinted font rasterizer (`skrifa` + `ab_glyph`), Marlett symbol font loader
//! (`resource/marlett.ttf`), and `TrackerScheme.res` / `ClientScheme.res` `Fonts` block resolver
//! (`yres` resolution tiers).

use std::collections::HashMap;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use cs_vfs::Vfs;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, Engine, HintingInstance, HintingOptions, OutlinePen, Target};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};

/// Classic GoldSrc `marlett.ttf` window/checkbox/arrow symbol codepoints.
pub struct MarlettGlyph;

impl MarlettGlyph {
    pub const MINIMIZE: char = '0';
    pub const MAXIMIZE: char = '1';
    pub const RESTORE: char = '2';
    pub const ARROW_LEFT: char = '3';
    pub const ARROW_RIGHT: char = '4';
    pub const ARROW_UP: char = '5';
    pub const ARROW_DOWN: char = '6';
    pub const CHECK: char = 'a';
    pub const CHECK_ALT: char = 'b';
    pub const BULLET: char = 'h';
    pub const CLOSE: char = 'r';
    pub const SMALL_ARROW_DOWN: char = 'u';
    pub const SMALL_ARROW_UP: char = 't';
}

#[derive(Debug, Clone, PartialEq)]
pub struct SchemeFontVariant {
    pub name: String,
    pub tall: f32,
    pub weight: u32,
    pub yres_min: Option<u32>,
    pub yres_max: Option<u32>,
    pub range: Option<(u32, u32)>,
    pub blur: u32,
    pub dropshadow: bool,
    pub outline: bool,
    pub antialias: bool,
    pub additive: bool,
    pub symbol: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub scanlines: u32,
}

impl Default for SchemeFontVariant {
    fn default() -> Self {
        Self {
            name: "Tahoma".to_string(),
            tall: 14.0,
            weight: 400,
            yres_min: None,
            yres_max: None,
            range: None,
            blur: 0,
            dropshadow: false,
            outline: false,
            antialias: false,
            additive: false,
            symbol: false,
            italic: false,
            underline: false,
            strikeout: false,
            scanlines: 0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SchemeFontSet {
    pub custom_font_files: Vec<String>,
    pub fonts: HashMap<String, Vec<SchemeFontVariant>>,
}

impl SchemeFontSet {
    pub fn load(vfs: &Vfs, path: &str) -> Self {
        let Ok(text) = vfs.read_string_lossy(path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Self {
        let mut set = Self::default();
        let tokens = tokenize_font_kv(text);
        let mut i = 0usize;
        while i < tokens.len() {
            if tokens[i].eq_ignore_ascii_case("CustomFontFiles")
                && tokens.get(i + 1).map(String::as_str) == Some("{")
            {
                i += 2;
                while i < tokens.len() && tokens[i] != "}" {
                    if i + 1 < tokens.len() && tokens[i + 1] != "}" && tokens[i + 1] != "{" {
                        set.custom_font_files.push(tokens[i + 1].replace('\\', "/"));
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                i += 1;
                continue;
            }
            if tokens[i].eq_ignore_ascii_case("Fonts")
                && tokens.get(i + 1).map(String::as_str) == Some("{")
            {
                i += 2;
                while i < tokens.len() && tokens[i] != "}" {
                    let font_name = tokens[i].to_ascii_lowercase();
                    i += 1;
                    if tokens.get(i).map(String::as_str) == Some("{") {
                        i += 1;
                        let mut variants = Vec::new();
                        while i < tokens.len() && tokens[i] != "}" {
                            let _tier_name = &tokens[i];
                            i += 1;
                            if tokens.get(i).map(String::as_str) == Some("{") {
                                i += 1;
                                let mut v = SchemeFontVariant::default();
                                while i < tokens.len() && tokens[i] != "}" {
                                    let k = tokens[i].to_ascii_lowercase();
                                    i += 1;
                                    if i < tokens.len() && tokens[i] != "}" && tokens[i] != "{" {
                                        let val = &tokens[i];
                                        match k.as_str() {
                                            "name" => v.name = val.clone(),
                                            "tall" => {
                                                if let Ok(t) = val.parse::<f32>() {
                                                    v.tall = t.max(6.0);
                                                }
                                            }
                                            "weight" => v.weight = val.parse().unwrap_or(400),
                                            "yres" => {
                                                let mut nums = val
                                                    .split_whitespace()
                                                    .filter_map(|n| n.parse::<u32>().ok());
                                                v.yres_min = nums.next();
                                                v.yres_max = nums.next();
                                            }
                                            "range" => {
                                                let mut nums =
                                                    val.split_whitespace().filter_map(|n| {
                                                        if let Some(hex) = n
                                                            .strip_prefix("0x")
                                                            .or_else(|| n.strip_prefix("0X"))
                                                        {
                                                            u32::from_str_radix(hex, 16).ok()
                                                        } else {
                                                            n.parse::<u32>().ok()
                                                        }
                                                    });
                                                if let (Some(a), Some(b)) =
                                                    (nums.next(), nums.next())
                                                {
                                                    v.range = Some((a, b));
                                                }
                                            }
                                            "blur" => v.blur = val.parse().unwrap_or(0),
                                            "scanlines" => v.scanlines = val.parse().unwrap_or(0),
                                            "dropshadow" => v.dropshadow = val == "1",
                                            "outline" => v.outline = val == "1",
                                            "antialias" => v.antialias = val == "1",
                                            "additive" => v.additive = val == "1",
                                            "symbol" => v.symbol = val == "1",
                                            "italic" => v.italic = val == "1",
                                            "underline" => v.underline = val == "1",
                                            "strikeout" => v.strikeout = val == "1",
                                            _ => {}
                                        }
                                        i += 1;
                                    }
                                }
                                if i < tokens.len() && tokens[i] == "}" {
                                    i += 1;
                                }
                                variants.push(v);
                            }
                        }
                        if i < tokens.len() && tokens[i] == "}" {
                            i += 1;
                        }
                        set.fonts.insert(font_name, variants);
                    }
                }
                i += 1;
                continue;
            }
            i += 1;
        }
        set
    }

    /// Resolve a scheme font name (`"Default"`, `"EngineFont"`, `"Title"`, `"Marlett"`, etc.)
    /// matching the vertical resolution tier `screen_h`.
    pub fn resolve(&self, font_name: &str, screen_h: u32) -> Option<&SchemeFontVariant> {
        let variants = self.fonts.get(&font_name.trim().to_ascii_lowercase())?;
        if let Some(exact) = variants.iter().find(|v| match (v.yres_min, v.yres_max) {
            (Some(lo), Some(hi)) => screen_h >= lo && screen_h <= hi,
            (Some(lo), None) => screen_h >= lo,
            (None, Some(hi)) => screen_h <= hi,
            (None, None) => false,
        }) {
            return Some(exact);
        }
        variants
            .iter()
            .find(|v| v.yres_min.is_none() && v.yres_max.is_none())
            .or_else(|| variants.first())
    }
}

#[derive(Debug, Clone)]
pub struct FontLineMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub line_height: f32,
}

#[derive(Debug, Clone)]
pub struct RasterizedGlyph {
    pub ch: char,
    pub width: u32,
    pub height: u32,
    pub offset_x: f32,
    pub offset_y: f32,
    pub advance_x: f32,
    pub alpha: Vec<u8>,
}

/// Options mirroring Valve Windows GDI / `vgui2.dll` (`FUN_1001a9b0`, `FUN_1001aea0`, `FUN_1000daf0`) font flags.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RasterizeOptions {
    pub tall: f32,
    pub antialias: bool,
    pub outline: bool,
    pub dropshadow: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub blur: u32,
    pub scanlines: u32,
    pub additive: bool,
    /// Windows GDI `FW_BOLD` (`>= 700`) emboldens synthetically when no separate bold weight is used
    /// (`vgui2.dll:FUN_1000daf0` / GDI `CreateFont`).
    pub synthetic_bold: bool,
}

impl Default for RasterizeOptions {
    fn default() -> Self {
        Self {
            tall: 14.0,
            antialias: false,
            outline: false,
            dropshadow: false,
            underline: false,
            strikeout: false,
            blur: 0,
            scanlines: 0,
            additive: false,
            synthetic_bold: false,
        }
    }
}

impl From<&SchemeFontVariant> for RasterizeOptions {
    fn from(v: &SchemeFontVariant) -> Self {
        Self {
            tall: v.tall,
            antialias: v.antialias,
            outline: v.outline,
            dropshadow: v.dropshadow,
            underline: v.underline,
            strikeout: v.strikeout,
            blur: v.blur,
            scanlines: v.scanlines,
            additive: v.additive,
            // Aligned with `vgui2.dll` / Windows GDI `FW_BOLD` threshold (`>= 700`).
            synthetic_bold: v.weight >= 700,
        }
    }
}

/// RGBA8 rasterized glyph bitmap with baked outline / dropshadow and integer GDI advance.
#[derive(Debug, Clone)]
pub struct RasterizedGlyphRgba {
    pub ch: char,
    pub width: u32,
    pub height: u32,
    pub offset_x: i32,
    pub offset_y: i32,
    pub advance_x: i32,
    /// White ink RGB (`255,255,255`), black (`0,0,0`) outline/dropshadow pixels, and coverage alpha.
    pub rgba: Vec<u8>,
}

/// Loaded font source metadata for diagnostics (zero silent fallbacks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemeFontLoadEntry {
    pub scheme_font: String,
    pub family: String,
    pub weight: u32,
    pub source: String,
}

/// Explicit missing font entry reported when a scheme font file could not be resolved on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingSchemeFont {
    pub scheme_font: String,
    pub family: String,
    pub weight: u32,
    pub reason: String,
}

#[derive(Debug, Clone, Default)]
pub struct SchemeFontLoadReport {
    pub loaded: Vec<SchemeFontLoadEntry>,
    pub missing: Vec<MissingSchemeFont>,
}

/// Measured TrueType vertical and average-advance metrics (`head`/`hhea`/`OS/2`) of the exact
/// retail CS 1.6 Windows scheme fonts (`TrackerScheme.res` / `ClientScheme.res`), used to
/// calibrate Linux and `wasm32` fallback faces when the exact Windows TTF is absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetailFontMetrics {
    pub units_per_em: u16,
    pub ascent: i16,
    pub descent: i16,
    pub avg_char_width: i16,
}

/// Real TrueType metrics measured directly from retail Windows `tahoma.ttf`, `verdana.ttf`,
/// `trebuc.ttf`, `cour.ttf`, and `arial.ttf` (regular and bold faces). Returns `None` for
/// unknown or non-retail family names.
pub fn retail_font_metrics(family: &str, bold: bool) -> Option<RetailFontMetrics> {
    let lower = family.trim().to_ascii_lowercase();
    let is_bold = bold || lower.contains("bold");
    match lower.as_str() {
        "tahoma" => Some(RetailFontMetrics {
            units_per_em: 2048,
            ascent: 2049,
            descent: -423,
            avg_char_width: if is_bold { 1036 } else { 910 },
        }),
        "verdana" | "verdana bold" => Some(RetailFontMetrics {
            units_per_em: 2048,
            ascent: 2059,
            descent: -430,
            avg_char_width: if is_bold { 1163 } else { 1041 },
        }),
        "trebuchet ms" => Some(RetailFontMetrics {
            units_per_em: 2048,
            ascent: 1923,
            descent: -455,
            avg_char_width: if is_bold { 970 } else { 929 },
        }),
        "courier" | "courier new" => Some(RetailFontMetrics {
            units_per_em: 2048,
            ascent: 1705,
            descent: -615,
            avg_char_width: 1229,
        }),
        "arial" => Some(RetailFontMetrics {
            units_per_em: 2048,
            ascent: 1854,
            descent: -434,
            avg_char_width: if is_bold { 980 } else { 904 },
        }),
        _ => None,
    }
}

/// Pure-safe-Rust TrueType/OpenType font rasterizer with TrueType bytecode hinting (`skrifa`).
#[derive(Clone)]
pub struct VguiTrueTypeFont {
    font: FontArc,
    raw: Vec<u8>,
    native_bold: bool,
    target_metrics: Option<RetailFontMetrics>,
}

impl VguiTrueTypeFont {
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, String> {
        let font =
            FontArc::try_from_vec(bytes.clone()).map_err(|e| format!("invalid font: {e}"))?;
        let native_bold = FontRef::new(&bytes)
            .ok()
            .and_then(|f| f.os2().ok())
            .is_some_and(|os2| os2.us_weight_class() >= 600);
        Ok(Self {
            font,
            raw: bytes,
            native_bold,
            target_metrics: None,
        })
    }

    /// Calibrate a Linux/`wasm32` metric-fallback face against the target retail Windows family's
    /// real TrueType metrics (`ascent`, `descent`, `unitsPerEm`). Exact Windows faces leave this
    /// `None` so their native bytecode hinting is untouched.
    pub fn with_target_metrics(mut self, target: RetailFontMetrics) -> Self {
        self.target_metrics = Some(target);
        self
    }

    pub fn target_metrics(&self) -> Option<RetailFontMetrics> {
        self.target_metrics
    }

    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw
    }

    /// Returns `true` when the loaded TTF face itself is natively bold (`OS/2 usWeightClass >= 600`),
    /// so `synthetic_bold` must not double-embolden it.
    pub fn is_native_bold(&self) -> bool {
        self.native_bold
    }

    /// Calibrate `PxScale` so `(ascent - descent)` matches Windows GDI `CreateFont(tall)` cell height.
    fn gdi_px_scale(&self, tall: f32) -> f32 {
        let target = tall.max(6.0);
        if let Some(tm) = self.target_metrics {
            let cell_ratio = (f32::from(tm.ascent) - f32::from(tm.descent))
                / f32::from(tm.units_per_em).max(1.0);
            return (target / cell_ratio.max(0.5)).clamp(target * 0.72, target * 1.35);
        }
        let unscaled = self.font.as_scaled(PxScale::from(target));
        let cell = (unscaled.ascent() - unscaled.descent()).max(1.0);
        (target * (target / cell)).clamp(target * 0.72, target * 1.35)
    }

    /// The GDI cell height (`tmHeight`, what `Surface::GetFontTall` reports) of this face rendered
    /// at an em of `ppem` pixels: hinted `round(ascent) + round(|descent|)` — i.e. how many
    /// scheme-`tall` pixels a given em size occupies for this particular family.
    pub fn cell_height_at_ppem(&self, ppem: f32) -> f32 {
        if let Some(tm) = self.target_metrics {
            let k = ppem.max(1.0) / f32::from(tm.units_per_em).max(1.0);
            return (f32::from(tm.ascent) * k).round() - (f32::from(tm.descent) * k).round();
        }
        // `PxScale` in ab_glyph is the *cell* height, so scale the unscaled hhea metrics by the
        // em size explicitly: `px = font_units * ppem / unitsPerEm`.
        let upem = self.font.units_per_em().unwrap_or(2048.0).max(1.0);
        let k = ppem.max(1.0) / upem;
        (self.font.ascent_unscaled() * k).round() - (self.font.descent_unscaled() * k).round()
    }

    /// Effective synthetic bold embolden width (`0` when the loaded face is already natively bold).
    fn effective_embolden(&self, opts: &RasterizeOptions) -> i32 {
        i32::from(opts.synthetic_bold && !self.native_bold)
    }

    pub fn metrics(&self, px_height: f32) -> FontLineMetrics {
        if let Some(tm) = self.target_metrics {
            let total = (f32::from(tm.ascent) - f32::from(tm.descent)).max(1.0);
            let ascent = (px_height * f32::from(tm.ascent) / total).round();
            let descent = (px_height * f32::from(tm.descent) / total).round();
            return FontLineMetrics {
                ascent,
                descent,
                line_gap: 0.0,
                line_height: (ascent - descent).max(px_height.round()),
            };
        }
        let scale = self.gdi_px_scale(px_height);
        let scaled = self.font.as_scaled(PxScale::from(scale));
        let ascent = scaled.ascent().round();
        let descent = scaled.descent().round();
        let line_gap = scaled.line_gap().round();
        FontLineMetrics {
            ascent,
            descent,
            line_gap,
            line_height: (ascent - descent).max(px_height.round()),
        }
    }

    pub fn measure_text(&self, text: &str, px_height: f32) -> (f32, f32) {
        let opts = RasterizeOptions {
            tall: px_height,
            ..Default::default()
        };
        let mut width = 0i32;
        let mut prev = None;
        for ch in text.chars() {
            if let Some(p) = prev {
                width += self.kern_i32(p, ch, px_height);
            }
            width += self.advance_i32_for_opts(ch, &opts);
            prev = Some(ch);
        }
        let m = self.metrics(px_height);
        (width as f32, m.line_height.max(px_height))
    }

    pub fn kern_i32(&self, prev: char, curr: char, px_height: f32) -> i32 {
        let px = self.gdi_px_scale(px_height);
        let scaled = self.font.as_scaled(PxScale::from(px));
        scaled
            .kern(self.font.glyph_id(prev), self.font.glyph_id(curr))
            .round() as i32
    }

    pub fn advance_i32(&self, ch: char, px_height: f32) -> i32 {
        let opts = RasterizeOptions {
            tall: px_height,
            ..Default::default()
        };
        self.advance_i32_for_opts(ch, &opts)
    }

    /// Integer horizontal advance matching [`rasterize_glyph_rgba`](Self::rasterize_glyph_rgba)
    /// (including TrueType hinted advance width and effective `synthetic_bold` `+1`).
    pub fn advance_i32_for_opts(&self, ch: char, opts: &RasterizeOptions) -> i32 {
        let px = self.gdi_px_scale(opts.tall);
        let embolden = self.effective_embolden(opts);
        if let Some(adv) = self.skrifa_hinted_advance(ch, px, opts.antialias) {
            return adv + embolden;
        }
        let scaled = self.font.as_scaled(PxScale::from(px));
        scaled.h_advance(self.font.glyph_id(ch)).round() as i32 + embolden
    }

    fn skrifa_hinted_advance(&self, ch: char, px: f32, antialias: bool) -> Option<i32> {
        let font_ref = FontRef::new(&self.raw).ok()?;
        let gid = map_skrifa_glyph(&font_ref, ch)?;
        let ppem = if antialias { px } else { px.round().max(6.0) };
        let size = Size::new(ppem);
        let outlines = font_ref.outline_glyphs();
        if let Some(outline) = outlines.get(gid) {
            let target = if antialias {
                Target::default()
            } else {
                Target::Mono
            };
            let hint_opts = HintingOptions {
                engine: Engine::AutoFallback,
                target,
            };
            if let Ok(hinter) =
                HintingInstance::new(&outlines, size, LocationRef::default(), hint_opts)
            {
                let mut null_pen = skrifa::outline::pen::NullPen;
                if let Ok(adj) = outline.draw(DrawSettings::hinted(&hinter, false), &mut null_pen)
                    && let Some(adv) = adj.advance_width
                {
                    return Some(adv.round() as i32);
                }
            }
        }
        font_ref
            .glyph_metrics(size, LocationRef::default())
            .advance_width(gid)
            .map(|a| a.round() as i32)
    }

    fn rasterize_skrifa_hinted(
        &self,
        ch: char,
        px: f32,
        baseline_i: i32,
        antialias: bool,
    ) -> Option<SkrifaGlyphBitmap> {
        let font_ref = FontRef::new(&self.raw).ok()?;
        let gid = map_skrifa_glyph(&font_ref, ch)?;
        let ppem = if antialias { px } else { px.round().max(6.0) };
        let size = Size::new(ppem);
        let outlines = font_ref.outline_glyphs();
        let fallback_adv = font_ref
            .glyph_metrics(size, LocationRef::default())
            .advance_width(gid)
            .map(|a| a.round() as i32);

        let Some(outline) = outlines.get(gid) else {
            return Some(SkrifaGlyphBitmap {
                bx0: 0,
                by0: baseline_i,
                width: 0,
                height: 0,
                advance_x: fallback_adv?,
                alpha: Vec::new(),
            });
        };

        let target = if antialias {
            Target::default()
        } else {
            Target::Mono
        };
        let hint_opts = HintingOptions {
            engine: Engine::AutoFallback,
            target,
        };
        let hinter = HintingInstance::new(&outlines, size, LocationRef::default(), hint_opts).ok();
        let settings = match &hinter {
            Some(h) => DrawSettings::hinted(h, false),
            None => DrawSettings::unhinted(size, LocationRef::default()),
        };

        let mut pen = FlattenPen::new(baseline_i as f32);
        let adjusted = outline.draw(settings, &mut pen).ok()?;
        pen.finish();

        let advance_x = adjusted
            .advance_width
            .map(|a| a.round() as i32)
            .or(fallback_adv)?;

        if pen.edges.is_empty() {
            return Some(SkrifaGlyphBitmap {
                bx0: 0,
                by0: baseline_i,
                width: 0,
                height: 0,
                advance_x,
                alpha: Vec::new(),
            });
        }

        let bx0 = pen.min_x.floor() as i32;
        let by0 = pen.min_y.floor() as i32;
        let bx1 = pen.max_x.ceil() as i32;
        let by1 = pen.max_y.ceil() as i32;
        let width = (bx1 - bx0).max(0);
        let height = (by1 - by0).max(0);
        if width == 0 || height == 0 {
            return Some(SkrifaGlyphBitmap {
                bx0: 0,
                by0: baseline_i,
                width: 0,
                height: 0,
                advance_x,
                alpha: Vec::new(),
            });
        }

        let alpha = if antialias {
            rasterize_edges_smooth(&pen.edges, bx0, by0, width, height)
        } else {
            rasterize_edges_mono(&pen.edges, bx0, by0, width, height)
        };

        Some(SkrifaGlyphBitmap {
            bx0,
            by0,
            width,
            height,
            advance_x,
            alpha,
        })
    }

    pub fn rasterize_glyph(&self, ch: char, px_height: f32) -> Option<RasterizedGlyph> {
        let px = self.gdi_px_scale(px_height);
        let scaled = self.font.as_scaled(PxScale::from(px));
        let gid = self.font.glyph_id(ch);
        let advance_x = scaled.h_advance(gid).round();
        let glyph = gid.with_scale_and_position(
            PxScale::from(px),
            ab_glyph::point(0.0, scaled.ascent().round()),
        );
        let outlined = self.font.outline_glyph(glyph)?;
        let bounds = outlined.px_bounds();
        let width = bounds.width().ceil().max(0.0) as u32;
        let height = bounds.height().ceil().max(0.0) as u32;
        let mut alpha = vec![0u8; (width * height) as usize];
        outlined.draw(|x, y, cov| {
            let idx = (y as usize) * (width as usize) + (x as usize);
            if let Some(dst) = alpha.get_mut(idx) {
                *dst = (cov.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        });
        Some(RasterizedGlyph {
            ch,
            width,
            height,
            offset_x: bounds.min.x,
            offset_y: bounds.min.y,
            advance_x,
            alpha,
        })
    }

    /// Rasterize a glyph using TrueType bytecode hinting (`skrifa`) + Valve Windows GDI &
    /// `vgui2.dll` rules:
    /// - TrueType `Target::Mono` bytecode hinting + 1-bit scanline rasterizer when `!opts.antialias`
    /// - TrueType `Target::Smooth` bytecode hinting + analytical AA when `opts.antialias`
    /// - 1px black outline when `opts.outline`
    /// - `(+1, +1)` black drop shadow when `opts.dropshadow`
    /// - `underline` & `strikeout` horizontal strokes (`vgui2.dll:FUN_1000daf0`)
    /// - Gaussian `blur` pass when `opts.blur > 1` (`vgui2.dll:FUN_1001a9b0`, `sigma = blur * 0.683`)
    /// - `scanlines` darkening when `opts.scanlines > 1` (`vgui2.dll:FUN_1001aea0`)
    pub fn rasterize_glyph_rgba(
        &self,
        ch: char,
        opts: &RasterizeOptions,
    ) -> Option<RasterizedGlyphRgba> {
        let px = self.gdi_px_scale(opts.tall);
        let scaled = self.font.as_scaled(PxScale::from(px));
        let baseline = scaled.ascent().round();
        let baseline_i = baseline as i32;
        let ascent_i = scaled.ascent().round() as i32;
        let descent_i = scaled.descent().round() as i32;
        let embolden = self.effective_embolden(opts);

        let skrifa_bmp = self.rasterize_skrifa_hinted(ch, px, baseline_i, opts.antialias);
        let fallback_outlined = if skrifa_bmp.is_none() {
            let gid = self.font.glyph_id(ch);
            let glyph =
                gid.with_scale_and_position(PxScale::from(px), ab_glyph::point(0.0, baseline));
            self.font.outline_glyph(glyph)
        } else {
            None
        };

        let advance_x = match &skrifa_bmp {
            Some(bmp) => bmp.advance_x + embolden,
            None => scaled.h_advance(self.font.glyph_id(ch)).round() as i32 + embolden,
        };

        let (bx0, by0, orig_gw, orig_gh) = match (&skrifa_bmp, &fallback_outlined) {
            (Some(bmp), _) if bmp.width > 0 && bmp.height > 0 => {
                (bmp.bx0, bmp.by0, bmp.width + embolden, bmp.height)
            }
            (Some(_), _) => (0, baseline_i, 0, 0),
            (None, Some(o)) => {
                let bounds = o.px_bounds();
                let w = bounds.width().ceil().max(0.0) as i32 + embolden;
                let h = bounds.height().ceil().max(0.0) as i32;
                (
                    bounds.min.x.round() as i32,
                    bounds.min.y.round() as i32,
                    w,
                    h,
                )
            }
            (None, None) => (0, baseline_i, 0, 0),
        };
        let has_strokes = (opts.underline || opts.strikeout) && advance_x > 0;
        if (orig_gw == 0 || orig_gh == 0) && !has_strokes {
            return Some(RasterizedGlyphRgba {
                ch,
                width: 0,
                height: 0,
                offset_x: 0,
                offset_y: 0,
                advance_x,
                rgba: Vec::new(),
            });
        }

        let stroke_h = ((opts.tall / 14.0).floor() as i32).max(1);
        let ul_y = baseline_i + ((-descent_i) / 2).max(1);
        let so_y = baseline_i - (ascent_i / 3).max(1);
        let stroke_x1 = advance_x.max(bx0 + orig_gw);

        let mut gx0 = if orig_gw > 0 && orig_gh > 0 { bx0 } else { 0 };
        let mut gy0 = if orig_gw > 0 && orig_gh > 0 {
            by0
        } else {
            ul_y.min(so_y)
        };
        let mut gx1 = if orig_gw > 0 && orig_gh > 0 {
            bx0 + orig_gw
        } else {
            stroke_x1
        };
        let mut gy1 = if orig_gw > 0 && orig_gh > 0 {
            by0 + orig_gh
        } else {
            gy0
        };

        if opts.underline && stroke_x1 > 0 {
            gx0 = gx0.min(0);
            gx1 = gx1.max(stroke_x1);
            gy0 = gy0.min(ul_y);
            gy1 = gy1.max(ul_y + stroke_h);
        }
        if opts.strikeout && stroke_x1 > 0 {
            gx0 = gx0.min(0);
            gx1 = gx1.max(stroke_x1);
            gy0 = gy0.min(so_y);
            gy1 = gy1.max(so_y + stroke_h);
        }

        let gw = (gx1 - gx0).max(0);
        let gh = (gy1 - gy0).max(0);
        let mut raw_alpha = vec![0u8; (gw * gh) as usize];
        if orig_gw > 0 && orig_gh > 0 {
            let ox_off = (bx0 - gx0) as usize;
            let oy_off = (by0 - gy0) as usize;
            if let Some(bmp) = skrifa_bmp {
                let sw = bmp.width as usize;
                let sh = bmp.height as usize;
                for y in 0..sh {
                    for x in 0..sw {
                        let a = bmp.alpha[y * sw + x];
                        if a > 0 {
                            let idx = (oy_off + y) * (gw as usize) + (ox_off + x);
                            if let Some(dst) = raw_alpha.get_mut(idx) {
                                *dst = a;
                            }
                        }
                    }
                }
            } else if let Some(o) = fallback_outlined {
                o.draw(|x, y, cov| {
                    let dx = ox_off + x as usize;
                    let dy = oy_off + y as usize;
                    let idx = dy * (gw as usize) + dx;
                    if let Some(dst) = raw_alpha.get_mut(idx) {
                        *dst = if opts.antialias {
                            (cov.clamp(0.0, 1.0) * 255.0).round() as u8
                        } else if cov >= 0.48 {
                            255
                        } else {
                            0
                        };
                    }
                });
            }
            if embolden > 0 {
                // Smear one pixel to the right, right to left so the source is the unsmeared row.
                for y in 0..gh as usize {
                    for x in (1..gw as usize).rev() {
                        let i = y * gw as usize + x;
                        raw_alpha[i] = raw_alpha[i].max(raw_alpha[i - 1]);
                    }
                }
            }
        }

        if opts.underline {
            paint_horizontal_stroke(
                &mut raw_alpha,
                gw,
                gh,
                gx0,
                gy0,
                0,
                stroke_x1,
                ul_y,
                stroke_h,
            );
        }
        if opts.strikeout {
            paint_horizontal_stroke(
                &mut raw_alpha,
                gw,
                gh,
                gx0,
                gy0,
                0,
                stroke_x1,
                so_y,
                stroke_h,
            );
        }

        let pad_l = i32::from(opts.outline);
        let pad_t = i32::from(opts.outline);
        let pad_r = i32::from(opts.outline) + i32::from(opts.dropshadow && !opts.outline);
        let pad_b = i32::from(opts.outline) + i32::from(opts.dropshadow && !opts.outline);
        let mut out_w = (gw + pad_l + pad_r) as u32;
        let mut out_h = (gh + pad_t + pad_b) as u32;
        let mut rgba = vec![0u8; (out_w * out_h * 4) as usize];

        let put_shadow = |rgba: &mut [u8], sx: i32, sy: i32, a: u8| {
            if a == 0 || sx < 0 || sy < 0 || sx >= out_w as i32 || sy >= out_h as i32 {
                return;
            }
            let idx = ((sy as u32 * out_w + sx as u32) * 4) as usize;
            if a > rgba[idx + 3] {
                rgba[idx] = 0;
                rgba[idx + 1] = 0;
                rgba[idx + 2] = 0;
                rgba[idx + 3] = a;
            }
        };

        if opts.outline {
            for gy in 0..gh {
                for gx in 0..gw {
                    let a = raw_alpha[(gy * gw + gx) as usize];
                    if a == 0 {
                        continue;
                    }
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            if dx != 0 || dy != 0 {
                                put_shadow(&mut rgba, gx + pad_l + dx, gy + pad_t + dy, a);
                            }
                        }
                    }
                }
            }
        } else if opts.dropshadow {
            for gy in 0..gh {
                for gx in 0..gw {
                    let a = raw_alpha[(gy * gw + gx) as usize];
                    if a > 0 {
                        let sa = ((u16::from(a) * 210) / 255) as u8;
                        put_shadow(&mut rgba, gx + pad_l + 1, gy + pad_t + 1, sa);
                    }
                }
            }
        }

        for gy in 0..gh {
            for gx in 0..gw {
                let fg_a = raw_alpha[(gy * gw + gx) as usize];
                if fg_a == 0 {
                    continue;
                }
                let ox = gx + pad_l;
                let oy = gy + pad_t;
                let idx = ((oy as u32 * out_w + ox as u32) * 4) as usize;
                let prev_a = rgba[idx + 3];
                let out_a = fg_a.max(prev_a);
                // White foreground composited over black outline/shadow => gray = fg_a over 0, straight = fg_a*255/out_a
                let rgb = if out_a > 0 {
                    ((u16::from(fg_a) * 255) / u16::from(out_a)).min(255) as u8
                } else {
                    255
                };
                rgba[idx] = rgb;
                rgba[idx + 1] = rgb;
                rgba[idx + 2] = rgb;
                rgba[idx + 3] = out_a;
            }
        }

        let mut offset_x = gx0 - pad_l;
        let mut offset_y = (gy0 - baseline_i) - pad_t;
        if opts.blur > 1 {
            (rgba, out_w, out_h) = apply_gaussian_blur(&rgba, out_w, out_h, opts.blur);
            offset_x -= opts.blur as i32;
            offset_y -= opts.blur as i32;
        }
        if opts.scanlines > 1 {
            apply_scanlines(&mut rgba, out_w, out_h, offset_y, opts.scanlines);
        }

        Some(RasterizedGlyphRgba {
            ch,
            width: out_w,
            height: out_h,
            offset_x,
            offset_y,
            advance_x,
            rgba,
        })
    }
}

struct SkrifaGlyphBitmap {
    bx0: i32,
    by0: i32,
    width: i32,
    height: i32,
    advance_x: i32,
    alpha: Vec<u8>,
}

fn map_skrifa_glyph(font: &FontRef<'_>, ch: char) -> Option<GlyphId> {
    let charmap = font.charmap();
    charmap.map(ch).or_else(|| {
        let cp = u32::from(ch);
        (cp < 0x100).then(|| charmap.map(0xF000 + cp)).flatten()
    })
}

/// Flattens `skrifa` hinted Y-up quadratic/cubic contours into Y-down line segments.
struct FlattenPen {
    baseline: f32,
    edges: Vec<(f32, f32, f32, f32)>,
    cur: (f32, f32),
    start: (f32, f32),
    has_open: bool,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
}

impl FlattenPen {
    fn new(baseline: f32) -> Self {
        Self {
            baseline,
            edges: Vec::new(),
            cur: (0.0, 0.0),
            start: (0.0, 0.0),
            has_open: false,
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
        }
    }

    fn push_edge(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if (x0 - x1).abs() < 1e-6 && (y0 - y1).abs() < 1e-6 {
            return;
        }
        self.min_x = self.min_x.min(x0).min(x1);
        self.max_x = self.max_x.max(x0).max(x1);
        self.min_y = self.min_y.min(y0).min(y1);
        self.max_y = self.max_y.max(y0).max(y1);
        self.edges.push((x0, y0, x1, y1));
    }

    fn finish(&mut self) {
        if self.has_open {
            let (cx, cy) = self.cur;
            let (sx, sy) = self.start;
            self.push_edge(cx, cy, sx, sy);
            self.cur = self.start;
            self.has_open = false;
        }
    }

    fn flatten_quad(&mut self, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), depth: u8) {
        let mx = 0.5 * (p0.0 + p2.0);
        let my = 0.5 * (p0.1 + p2.1);
        let dx = p1.0 - mx;
        let dy = p1.1 - my;
        if depth >= 7 || (dx * dx + dy * dy) <= 0.01 {
            self.push_edge(p0.0, p0.1, p2.0, p2.1);
            return;
        }
        let p01 = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
        let p12 = (0.5 * (p1.0 + p2.0), 0.5 * (p1.1 + p2.1));
        let mid = (0.5 * (p01.0 + p12.0), 0.5 * (p01.1 + p12.1));
        self.flatten_quad(p0, p01, mid, depth + 1);
        self.flatten_quad(mid, p12, p2, depth + 1);
    }

    fn flatten_cubic(
        &mut self,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        p3: (f32, f32),
        depth: u8,
    ) {
        let d1x = p1.0 - (2.0 * p0.0 + p3.0) / 3.0;
        let d1y = p1.1 - (2.0 * p0.1 + p3.1) / 3.0;
        let d2x = p2.0 - (p0.0 + 2.0 * p3.0) / 3.0;
        let d2y = p2.1 - (p0.1 + 2.0 * p3.1) / 3.0;
        let err = (d1x * d1x + d1y * d1y).max(d2x * d2x + d2y * d2y);
        if depth >= 7 || err <= 0.01 {
            self.push_edge(p0.0, p0.1, p3.0, p3.1);
            return;
        }
        let p01 = (0.5 * (p0.0 + p1.0), 0.5 * (p0.1 + p1.1));
        let p12 = (0.5 * (p1.0 + p2.0), 0.5 * (p1.1 + p2.1));
        let p23 = (0.5 * (p2.0 + p3.0), 0.5 * (p2.1 + p3.1));
        let p012 = (0.5 * (p01.0 + p12.0), 0.5 * (p01.1 + p12.1));
        let p123 = (0.5 * (p12.0 + p23.0), 0.5 * (p12.1 + p23.1));
        let mid = (0.5 * (p012.0 + p123.0), 0.5 * (p012.1 + p123.1));
        self.flatten_cubic(p0, p01, p012, mid, depth + 1);
        self.flatten_cubic(mid, p123, p23, p3, depth + 1);
    }
}

impl OutlinePen for FlattenPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.finish();
        let pt = (x, self.baseline - y);
        self.start = pt;
        self.cur = pt;
        self.has_open = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let pt = (x, self.baseline - y);
        let prev = self.cur;
        self.push_edge(prev.0, prev.1, pt.0, pt.1);
        self.cur = pt;
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let p0 = self.cur;
        let p1 = (cx0, self.baseline - cy0);
        let p2 = (x, self.baseline - y);
        self.flatten_quad(p0, p1, p2, 0);
        self.cur = p2;
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let p0 = self.cur;
        let p1 = (cx0, self.baseline - cy0);
        let p2 = (cx1, self.baseline - cy1);
        let p3 = (x, self.baseline - y);
        self.flatten_cubic(p0, p1, p2, p3, 0);
        self.cur = p3;
    }

    fn close(&mut self) {
        self.finish();
    }
}

/// 1-bit monochrome scanline rasterizer with TrueType non-zero winding + horizontal/vertical
/// dropout control (matching Win32 GDI `NONANTIALIASED_QUALITY` / `FT_LOAD_TARGET_MONO`).
fn rasterize_edges_mono(
    edges: &[(f32, f32, f32, f32)],
    bx0: i32,
    by0: i32,
    width: i32,
    height: i32,
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut alpha = vec![0u8; w * h];
    let mut crossings: Vec<(f32, i32)> = Vec::new();

    // Horizontal scanlines at pixel centers `sy = by0 + y + 0.5`.
    for y in 0..height {
        let sy = (by0 + y) as f32 + 0.5;
        crossings.clear();
        for &(x0, y0, x1, y1) in edges {
            if y0 <= sy && y1 > sy {
                let t = (sy - y0) / (y1 - y0);
                crossings.push((x0 + t * (x1 - x0), 1));
            } else if y1 <= sy && y0 > sy {
                let t = (sy - y1) / (y0 - y1);
                crossings.push((x1 + t * (x0 - x1), -1));
            }
        }
        if crossings.is_empty() {
            continue;
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut winding = 0i32;
        let mut span_start = 0.0f32;
        for &(cx, dir) in &crossings {
            let prev = winding;
            winding += dir;
            if prev == 0 && winding != 0 {
                span_start = cx;
            } else if prev != 0 && winding == 0 {
                let x_start = span_start;
                let x_end = cx;
                let px_first = (x_start - 0.5).ceil() as i32;
                let px_last = (x_end - 0.5).floor() as i32;
                if px_first <= px_last {
                    let c0 = (px_first - bx0).max(0);
                    let c1 = (px_last - bx0).min(width - 1);
                    for px in c0..=c1 {
                        alpha[(y as usize) * w + (px as usize)] = 255;
                    }
                } else if (x_end - x_start) > 0.05 {
                    // Horizontal dropout control: thin vertical stem between two pixel centers.
                    let mid_px = ((x_start + x_end) * 0.5).floor() as i32 - bx0;
                    if mid_px >= 0 && mid_px < width {
                        alpha[(y as usize) * w + (mid_px as usize)] = 255;
                    }
                }
            }
        }
    }

    // Vertical dropout control pass along pixel-center columns `sx = bx0 + x + 0.5`.
    for x in 0..width {
        let sx = (bx0 + x) as f32 + 0.5;
        crossings.clear();
        for &(x0, y0, x1, y1) in edges {
            if x0 <= sx && x1 > sx {
                let t = (sx - x0) / (x1 - x0);
                crossings.push((y0 + t * (y1 - y0), 1));
            } else if x1 <= sx && x0 > sx {
                let t = (sx - x1) / (x0 - x1);
                crossings.push((y1 + t * (y0 - y1), -1));
            }
        }
        if crossings.is_empty() {
            continue;
        }
        crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

        let mut winding = 0i32;
        let mut span_start = 0.0f32;
        for &(cy, dir) in &crossings {
            let prev = winding;
            winding += dir;
            if prev == 0 && winding != 0 {
                span_start = cy;
            } else if prev != 0 && winding == 0 {
                let y_start = span_start;
                let y_end = cy;
                let py_first = (y_start - 0.5).ceil() as i32;
                let py_last = (y_end - 0.5).floor() as i32;
                if py_first > py_last && (y_end - y_start) > 0.05 {
                    let mid_py = ((y_start + y_end) * 0.5).floor() as i32 - by0;
                    if mid_py >= 0 && mid_py < height {
                        alpha[(mid_py as usize) * w + (x as usize)] = 255;
                    }
                }
            }
        }
    }

    alpha
}

/// Smooth anti-aliased scanline rasterizer (4x vertical sub-scanlines + exact horizontal overlap).
fn rasterize_edges_smooth(
    edges: &[(f32, f32, f32, f32)],
    bx0: i32,
    by0: i32,
    width: i32,
    height: i32,
) -> Vec<u8> {
    const SUB_Y: usize = 4;
    let w = width as usize;
    let h = height as usize;
    let mut cov = vec![0.0f32; w * h];
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    let weight = 1.0 / (SUB_Y as f32);

    for y in 0..height {
        let row_base = (y as usize) * w;
        for sub in 0..SUB_Y {
            let sy = (by0 + y) as f32 + (sub as f32 + 0.5) * weight;
            crossings.clear();
            for &(x0, y0, x1, y1) in edges {
                if y0 <= sy && y1 > sy {
                    let t = (sy - y0) / (y1 - y0);
                    crossings.push((x0 + t * (x1 - x0), 1));
                } else if y1 <= sy && y0 > sy {
                    let t = (sy - y1) / (y0 - y1);
                    crossings.push((x1 + t * (x0 - x1), -1));
                }
            }
            if crossings.is_empty() {
                continue;
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

            let mut winding = 0i32;
            let mut span_start = 0.0f32;
            for &(cx, dir) in &crossings {
                let prev = winding;
                winding += dir;
                if prev == 0 && winding != 0 {
                    span_start = cx;
                } else if prev != 0 && winding == 0 {
                    let x0 = span_start;
                    let x1 = cx;
                    if x1 <= x0 {
                        continue;
                    }
                    let px_first = (x0.floor() as i32 - bx0).max(0);
                    let px_last = (x1.ceil() as i32 - 1 - bx0).min(width - 1);
                    for px in px_first..=px_last {
                        let cell_l = (bx0 + px) as f32;
                        let cell_r = cell_l + 1.0;
                        let overlap = (x1.min(cell_r) - x0.max(cell_l)).clamp(0.0, 1.0);
                        cov[row_base + (px as usize)] += overlap * weight;
                    }
                }
            }
        }
    }

    cov.into_iter()
        .map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8)
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn paint_horizontal_stroke(
    alpha: &mut [u8],
    gw: i32,
    gh: i32,
    gx0: i32,
    gy0: i32,
    x0: i32,
    x1: i32,
    y0: i32,
    h: i32,
) {
    for sy in y0..(y0 + h) {
        let by = sy - gy0;
        if by < 0 || by >= gh {
            continue;
        }
        for sx in x0..x1 {
            let bx = sx - gx0;
            if bx < 0 || bx >= gw {
                continue;
            }
            alpha[(by * gw + bx) as usize] = 255;
        }
    }
}

/// Post-rasterization Gaussian blur (`vgui2.dll:FUN_1001a9b0`, `blur > 1`, `sigma = blur * 0.683`).
pub fn apply_gaussian_blur(rgba: &[u8], width: u32, height: u32, blur: u32) -> (Vec<u8>, u32, u32) {
    if blur <= 1 || width == 0 || height == 0 {
        return (rgba.to_vec(), width, height);
    }
    let r = blur as i32;
    let sigma = blur as f32 * 0.683;
    let two_sigma_sq = 2.0 * sigma * sigma;
    let mut kernel = Vec::with_capacity((2 * r + 1) as usize);
    let mut sum = 0.0f32;
    for d in -r..=r {
        let w = (-((d * d) as f32) / two_sigma_sq).exp();
        kernel.push(w);
        sum += w;
    }
    for w in &mut kernel {
        *w /= sum;
    }

    let out_w = width + blur * 2;
    let out_h = height + blur * 2;
    let len = (out_w * out_h) as usize;
    let mut premul = vec![[0.0f32; 4]; len];
    for y in 0..height {
        for x in 0..width {
            let sidx = ((y * width + x) * 4) as usize;
            let a = f32::from(rgba[sidx + 3]) / 255.0;
            let didx = ((y + blur) * out_w + (x + blur)) as usize;
            premul[didx] = [
                f32::from(rgba[sidx]) * a,
                f32::from(rgba[sidx + 1]) * a,
                f32::from(rgba[sidx + 2]) * a,
                f32::from(rgba[sidx + 3]),
            ];
        }
    }

    let mut horiz = vec![[0.0f32; 4]; len];
    for y in 0..out_h as i32 {
        for x in 0..out_w as i32 {
            let mut acc = [0.0f32; 4];
            for (k_idx, &w) in kernel.iter().enumerate() {
                let sx = x + (k_idx as i32 - r);
                if sx >= 0 && sx < out_w as i32 {
                    let px = premul[(y as u32 * out_w + sx as u32) as usize];
                    acc[0] += px[0] * w;
                    acc[1] += px[1] * w;
                    acc[2] += px[2] * w;
                    acc[3] += px[3] * w;
                }
            }
            horiz[(y as u32 * out_w + x as u32) as usize] = acc;
        }
    }

    let mut out = vec![0u8; len * 4];
    for y in 0..out_h as i32 {
        for x in 0..out_w as i32 {
            let mut acc = [0.0f32; 4];
            for (k_idx, &w) in kernel.iter().enumerate() {
                let sy = y + (k_idx as i32 - r);
                if sy >= 0 && sy < out_h as i32 {
                    let px = horiz[(sy as u32 * out_w + x as u32) as usize];
                    acc[0] += px[0] * w;
                    acc[1] += px[1] * w;
                    acc[2] += px[2] * w;
                    acc[3] += px[3] * w;
                }
            }
            let didx = ((y as u32 * out_w + x as u32) * 4) as usize;
            let a = acc[3].round().clamp(0.0, 255.0) as u8;
            if acc[3] > 0.001 && a > 0 {
                let inv_a = 255.0 / acc[3];
                out[didx] = (acc[0] * inv_a).round().clamp(0.0, 255.0) as u8;
                out[didx + 1] = (acc[1] * inv_a).round().clamp(0.0, 255.0) as u8;
                out[didx + 2] = (acc[2] * inv_a).round().clamp(0.0, 255.0) as u8;
                out[didx + 3] = a;
            }
        }
    }
    (out, out_w, out_h)
}

/// Post-rasterization scanline darkening (`vgui2.dll:FUN_1001aea0`, `scanlines > 1`).
pub fn apply_scanlines(rgba: &mut [u8], width: u32, height: u32, offset_y: i32, scanlines: u32) {
    if scanlines <= 1 || width == 0 || height == 0 {
        return;
    }
    let period = scanlines as i32;
    for y in 0..height {
        if (offset_y + y as i32).rem_euclid(period) != 0 {
            let row_start = (y * width * 4) as usize;
            for x in 0..width as usize {
                let idx = row_start + x * 4;
                if rgba[idx + 3] > 0 {
                    rgba[idx] = ((u16::from(rgba[idx]) * 179 + 127) / 255) as u8;
                    rgba[idx + 1] = ((u16::from(rgba[idx + 1]) * 179 + 127) / 255) as u8;
                    rgba[idx + 2] = ((u16::from(rgba[idx + 2]) * 179 + 127) / 255) as u8;
                }
            }
        }
    }
}

/// Exact Windows/retail TrueType filenames for the real CS 1.6 scheme families declared in
/// retail `TrackerScheme.res` and `ClientScheme.res` (zero invented aliases).
pub fn exact_font_filenames(family: &str, bold: bool, italic: bool) -> &'static [&'static str] {
    let lower = family.trim().to_ascii_lowercase();
    match lower.as_str() {
        "tahoma" => {
            if bold {
                &["tahomabd.ttf", "tahoma.ttf"]
            } else {
                &["tahoma.ttf"]
            }
        }
        "verdana" | "verdana bold" => {
            if bold && italic {
                &["verdanaz.ttf", "verdanab.ttf"]
            } else if bold {
                &["verdanab.ttf"]
            } else if italic {
                &["verdanai.ttf"]
            } else {
                &["verdana.ttf"]
            }
        }
        "trebuchet ms" => {
            if bold && italic {
                &["trebucbi.ttf", "trebucbd.ttf"]
            } else if bold {
                &["trebucbd.ttf"]
            } else if italic {
                &["trebucit.ttf"]
            } else {
                &["trebuc.ttf"]
            }
        }
        "courier" | "courier new" => {
            if bold && italic {
                &["courbi.ttf", "courbd.ttf"]
            } else if bold {
                &["courbd.ttf"]
            } else if italic {
                &["couri.ttf"]
            } else {
                &["cour.ttf"]
            }
        }
        "arial" => {
            if bold && italic {
                &["arialbi.ttf", "arialbd.ttf"]
            } else if bold {
                &["arialbd.ttf"]
            } else if italic {
                &["ariali.ttf"]
            } else {
                &["arial.ttf"]
            }
        }
        "marlett" => &["marlett.ttf"],
        _ => &[],
    }
}

/// Returns `true` when `source` loaded one of the exact Windows/retail TTF files for `family`
/// rather than a Linux/`wasm32` metric-fallback face.
pub fn is_exact_font_source(family: &str, bold: bool, italic: bool, source: &str) -> bool {
    let file = source
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(source)
        .to_ascii_lowercase();
    exact_font_filenames(family, bold, italic)
        .iter()
        .any(|c| c.eq_ignore_ascii_case(&file))
}

/// Ordered exact + Linux/free metric-compatible TrueType font filenames for the real retail CS 1.6
/// VGUI2 scheme families (`Tahoma`, `Verdana`, `Trebuchet MS`, `Courier`/`Courier New`, `Arial`,
/// `Marlett`).
pub fn metric_fallback_candidates(family: &str, bold: bool, italic: bool) -> &'static [&'static str] {
    let lower = family.trim().to_ascii_lowercase();
    match lower.as_str() {
        "tahoma" => {
            if bold {
                &[
                    "tahomabd.ttf",
                    "tahoma.ttf",
                    "DejaVuSans-Bold.ttf",
                    "LiberationSans-Bold.ttf",
                ]
            } else {
                &[
                    "tahoma.ttf",
                    "DejaVuSans.ttf",
                    "LiberationSans-Regular.ttf",
                ]
            }
        }
        "verdana" | "verdana bold" => {
            if bold && italic {
                &[
                    "verdanaz.ttf",
                    "verdanab.ttf",
                    "DejaVuSans-BoldOblique.ttf",
                    "LiberationSans-BoldItalic.ttf",
                ]
            } else if bold {
                &[
                    "verdanab.ttf",
                    "DejaVuSans-Bold.ttf",
                    "LiberationSans-Bold.ttf",
                ]
            } else if italic {
                &[
                    "verdanai.ttf",
                    "DejaVuSans-Oblique.ttf",
                    "LiberationSans-Italic.ttf",
                ]
            } else {
                &[
                    "verdana.ttf",
                    "DejaVuSans.ttf",
                    "LiberationSans-Regular.ttf",
                ]
            }
        }
        "trebuchet ms" => {
            if bold && italic {
                &[
                    "trebucbi.ttf",
                    "trebucbd.ttf",
                    "LiberationSans-BoldItalic.ttf",
                    "DejaVuSans-BoldOblique.ttf",
                ]
            } else if bold {
                &[
                    "trebucbd.ttf",
                    "LiberationSans-Bold.ttf",
                    "DejaVuSans-Bold.ttf",
                ]
            } else if italic {
                &[
                    "trebucit.ttf",
                    "LiberationSans-Italic.ttf",
                    "DejaVuSans-Oblique.ttf",
                ]
            } else {
                &[
                    "trebuc.ttf",
                    "LiberationSans-Regular.ttf",
                    "DejaVuSans.ttf",
                ]
            }
        }
        "courier" | "courier new" => {
            if bold && italic {
                &[
                    "courbi.ttf",
                    "courbd.ttf",
                    "LiberationMono-BoldItalic.ttf",
                    "Cousine-BoldItalic.ttf",
                    "DejaVuSansMono-BoldOblique.ttf",
                ]
            } else if bold {
                &[
                    "courbd.ttf",
                    "LiberationMono-Bold.ttf",
                    "Cousine-Bold.ttf",
                    "DejaVuSansMono-Bold.ttf",
                ]
            } else if italic {
                &[
                    "couri.ttf",
                    "LiberationMono-Italic.ttf",
                    "Cousine-Italic.ttf",
                    "DejaVuSansMono-Oblique.ttf",
                ]
            } else {
                &[
                    "cour.ttf",
                    "LiberationMono-Regular.ttf",
                    "Cousine-Regular.ttf",
                    "DejaVuSansMono.ttf",
                ]
            }
        }
        "arial" => {
            if bold && italic {
                &[
                    "arialbi.ttf",
                    "arialbd.ttf",
                    "LiberationSans-BoldItalic.ttf",
                    "Arimo-BoldItalic.ttf",
                    "DejaVuSans-BoldOblique.ttf",
                ]
            } else if bold {
                &[
                    "arialbd.ttf",
                    "LiberationSans-Bold.ttf",
                    "Arimo-Bold.ttf",
                    "DejaVuSans-Bold.ttf",
                ]
            } else if italic {
                &[
                    "ariali.ttf",
                    "LiberationSans-Italic.ttf",
                    "Arimo-Italic.ttf",
                    "DejaVuSans-Oblique.ttf",
                ]
            } else {
                &[
                    "arial.ttf",
                    "LiberationSans-Regular.ttf",
                    "Arimo-Regular.ttf",
                    "DejaVuSans.ttf",
                ]
            }
        }
        "marlett" => &["marlett.ttf"],
        _ => &[],
    }
}

/// Resolve the TrueType font bytes named by a `SchemeFontVariant`, preferring exact VFS/OS fonts
/// and falling back to Linux/free metric-compatible fonts (Wine Tahoma, Liberation, Arimo/Cousine,
/// DejaVu) or VFS-bundled fallback fonts on `wasm32`.
pub fn resolve_font_bytes(
    vfs: Option<&Vfs>,
    variant: &SchemeFontVariant,
    custom_font_files: &[String],
) -> Result<(Vec<u8>, String), String> {
    let lower = variant.name.trim().to_ascii_lowercase();
    let italic = variant.italic || lower.contains("italic");
    let bold = variant.weight >= 600 || lower.contains("bold");

    if (lower == "marlett" || variant.symbol)
        && let Some(v) = vfs
        && let Ok(bytes) = v.read_bytes("resource/marlett.ttf")
    {
        return Ok((bytes, "vfs:resource/marlett.ttf".to_string()));
    }

    if let Some(v) = vfs {
        for raw in custom_font_files {
            let norm = raw.replace('\\', "/");
            if let Ok(bytes) = v
                .read_bytes(&norm)
                .or_else(|_| v.read_bytes(&format!("resource/{norm}")))
            {
                let stem = norm
                    .rsplit('/')
                    .next()
                    .unwrap_or(&norm)
                    .to_ascii_lowercase();
                if stem.contains(&lower.replace(' ', "")) {
                    return Ok((bytes, format!("vfs:{norm}")));
                }
            }
        }
    }

    let candidates = metric_fallback_candidates(&lower, bold, italic);

    // Check VFS `resource/` and `fonts/` (enables metric-compatible bundled fonts on wasm32/Linux).
    if let Some(v) = vfs {
        for file in candidates {
            for prefix in ["resource", "fonts"] {
                let rel = format!("{prefix}/{file}");
                if let Ok(bytes) = v.read_bytes(&rel) {
                    return Ok((bytes, format!("vfs:{rel}")));
                }
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    {
        let dirs = [
            r"C:\Windows\Fonts",
            "/usr/share/wine/fonts",
            "/usr/share/fonts/truetype",
            "/usr/share/fonts/truetype/msttcorefonts",
            "/usr/share/fonts/truetype/liberation",
            "/usr/share/fonts/truetype/liberation2",
            "/usr/share/fonts/truetype/croscore",
            "/usr/share/fonts/truetype/dejavu",
            "/usr/share/fonts/TTF",
            "/usr/share/fonts/liberation",
            "/usr/share/fonts/dejavu",
            "/System/Library/Fonts/Supplemental",
            "/Library/Fonts",
        ];
        for file in candidates {
            for dir in dirs {
                let path = std::path::Path::new(dir).join(file);
                if let Ok(bytes) = std::fs::read(&path) {
                    return Ok((bytes, path.display().to_string()));
                }
            }
        }
    }

    Err(format!(
        "no exact font file found for family '{}' (weight={}, italic={})",
        variant.name, variant.weight, italic
    ))
}

/// Load Valve's `resource/marlett.ttf` symbol font from VFS (`TrackerScheme.res` "Marlett").
pub fn load_marlett_font(vfs: &Vfs) -> Option<VguiTrueTypeFont> {
    let bytes = vfs.read_bytes("resource/marlett.ttf").ok()?;
    VguiTrueTypeFont::from_bytes(bytes).ok()
}

fn tokenize_font_kv(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '/' {
            chars.next();
            if chars.peek() == Some(&'/') {
                for ch in chars.by_ref() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            out.push("/".to_string());
            continue;
        }
        if c == '{' || c == '}' {
            out.push(c.to_string());
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut s = String::new();
            for ch in chars.by_ref() {
                if ch == '"' {
                    break;
                }
                s.push(ch);
            }
            out.push(s);
            continue;
        }
        let mut bare = String::new();
        while let Some(&nc) = chars.peek() {
            if nc.is_whitespace() || nc == '{' || nc == '}' || nc == '"' {
                break;
            }
            bare.push(nc);
            chars.next();
        }
        if !bare.is_empty() {
            out.push(bare);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_yres_font_tiers() {
        let scheme = r#"
        Scheme {
            Fonts {
                "EngineFont" {
                    "1" { "name" "Verdana" "tall" "13" "yres" "480 599" "dropshadow" "1" }
                    "2" { "name" "Verdana" "tall" "15" "yres" "600 767" "dropshadow" "1" }
                    "3" { "name" "Verdana" "tall" "16" "yres" "768 1023" "dropshadow" "1" }
                }
                "Default" {
                    "1" { "name" "Tahoma" "tall" "16" "weight" "500" }
                }
            }
        }"#;
        let parsed = SchemeFontSet::parse(scheme);
        assert_eq!(parsed.resolve("EngineFont", 480).unwrap().tall, 13.0);
        assert_eq!(parsed.resolve("EngineFont", 720).unwrap().tall, 15.0);
        assert_eq!(parsed.resolve("EngineFont", 768).unwrap().tall, 16.0);
        let def = parsed.resolve("Default", 1080).unwrap();
        assert_eq!(def.name, "Tahoma");
        assert_eq!(def.weight, 500);
        assert!(!def.antialias, "Valve scheme omits antialias -> false");
    }

    #[test]
    fn gdi_rasterizer_enforces_crisp_non_aa_and_outline_shadow() {
        let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            eprintln!("SKIPPED gdi_rasterizer test: CS16_GAMEDIR / Half-Life not found");
            return;
        };
        let scheme_font = SchemeFontVariant {
            name: "Tahoma".to_string(),
            tall: 16.0,
            weight: 400,
            antialias: false,
            ..Default::default()
        };
        let Ok((bytes, _src)) = resolve_font_bytes(Some(&vfs), &scheme_font, &[]) else {
            eprintln!("SKIPPED gdi_rasterizer test: Tahoma OS font unavailable");
            return;
        };
        let font = VguiTrueTypeFont::from_bytes(bytes).expect("parse Tahoma");
        let crisp = font
            .rasterize_glyph_rgba(
                'A',
                &RasterizeOptions {
                    tall: 16.0,
                    antialias: false,
                    ..Default::default()
                },
            )
            .expect("rasterize crisp");
        assert!(crisp.width > 0 && crisp.height > 0);
        assert!(
            crisp
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px[3] == 0 || px[3] == 255),
            "antialias=false must produce binary 0/255 alpha coverage"
        );

        let outlined = font
            .rasterize_glyph_rgba(
                'A',
                &RasterizeOptions {
                    tall: 16.0,
                    antialias: false,
                    outline: true,
                    ..Default::default()
                },
            )
            .expect("rasterize outlined");
        assert!(outlined.width >= crisp.width + 2);
        assert!(
            outlined
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|px| px[3] == 255 && px[0] == 0 && px[1] == 0 && px[2] == 0),
            "outline must bake opaque black border pixels"
        );

        let missing = SchemeFontVariant {
            name: "NonExistentValveTestFont_XYZ".to_string(),
            ..Default::default()
        };
        assert!(resolve_font_bytes(Some(&vfs), &missing, &[]).is_err());
    }

    #[test]
    fn scheme_parses_blur_scanlines_underline_strikeout_and_bold_threshold() {
        let scheme = r#"
        Scheme {
            Fonts {
                "EffectFont" {
                    "1" {
                        "name" "Tahoma"
                        "tall" "16"
                        "weight" "700"
                        "blur" "4"
                        "scanlines" "2"
                        "underline" "1"
                        "strikeout" "1"
                    }
                }
                "MediumFont" {
                    "1" { "name" "Tahoma" "tall" "16" "weight" "600" "blur" "1" }
                }
            }
        }"#;
        let parsed = SchemeFontSet::parse(scheme);
        let eff = parsed.resolve("EffectFont", 720).unwrap();
        assert_eq!(eff.blur, 4);
        assert_eq!(eff.scanlines, 2);
        assert!(eff.underline);
        assert!(eff.strikeout);
        let eff_opts = RasterizeOptions::from(eff);
        assert!(
            eff_opts.synthetic_bold,
            "weight >= 700 must set synthetic_bold"
        );
        assert_eq!(eff_opts.blur, 4);
        assert_eq!(eff_opts.scanlines, 2);
        assert!(eff_opts.underline);
        assert!(eff_opts.strikeout);

        let med = parsed.resolve("MediumFont", 720).unwrap();
        assert!(
            !RasterizeOptions::from(med).synthetic_bold,
            "weight < 700 must not embolden"
        );
    }

    #[test]
    fn gaussian_blur_expands_and_softens_only_when_blur_gt_1() {
        let px = vec![255, 255, 255, 255];
        let (noop, nw, nh) = apply_gaussian_blur(&px, 1, 1, 1);
        assert_eq!((nw, nh), (1, 1));
        assert_eq!(noop, px, "blur <= 1 must be a no-op");

        let (blurred, bw, bh) = apply_gaussian_blur(&px, 1, 1, 3);
        assert_eq!((bw, bh), (7, 7));
        let center = ((3 * bw + 3) * 4) as usize;
        let edge = ((3 * bw + 1) * 4) as usize;
        assert!(blurred[center + 3] > blurred[edge + 3]);
        assert!(blurred[edge + 3] > 0 && blurred[edge + 3] < 255);
        assert_eq!(
            blurred[edge], 255,
            "white ink RGB must remain white after blur"
        );
    }

    #[test]
    fn scanlines_darken_non_zero_modulus_rows() {
        let mut rgba = vec![255u8; 2 * 4 * 4];
        apply_scanlines(&mut rgba, 2, 4, 0, 2);
        assert_eq!(&rgba[0..4], &[255, 255, 255, 255]);
        assert!(
            rgba[8] < 200 && rgba[11] == 255,
            "odd row RGB darkened, alpha preserved"
        );
        assert_eq!(&rgba[16..20], &[255, 255, 255, 255]);
        assert!(rgba[24] < 200);
    }

    #[test]
    fn rasterize_underline_strikeout_and_blur_on_font() {
        let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            eprintln!("SKIPPED font stroke/blur test: CS16_GAMEDIR / Half-Life not found");
            return;
        };
        let bytes = vfs.read_bytes("resource/marlett.ttf").expect("marlett.ttf");
        let font = VguiTrueTypeFont::from_bytes(bytes).expect("parse marlett");
        let space_ul = font
            .rasterize_glyph_rgba(
                ' ',
                &RasterizeOptions {
                    tall: 16.0,
                    underline: true,
                    strikeout: true,
                    ..Default::default()
                },
            )
            .expect("space with underline+strikeout");
        assert!(space_ul.width > 0 && space_ul.height > 1);
        let non_empty_rows = (0..space_ul.height)
            .filter(|&y| {
                (0..space_ul.width)
                    .any(|x| space_ul.rgba[((y * space_ul.width + x) * 4 + 3) as usize] == 255)
            })
            .count();
        assert!(
            non_empty_rows >= 2,
            "expected both underline and strikeout rows"
        );

        let plain = font
            .rasterize_glyph_rgba(
                'a',
                &RasterizeOptions {
                    tall: 16.0,
                    ..Default::default()
                },
            )
            .expect("plain glyph");
        let blurred = font
            .rasterize_glyph_rgba(
                'a',
                &RasterizeOptions {
                    tall: 16.0,
                    blur: 3,
                    ..Default::default()
                },
            )
            .expect("blurred glyph");
        assert_eq!(blurred.width, plain.width + 6);
        assert_eq!(blurred.height, plain.height + 6);
    }

    #[test]
    fn small_non_aa_thin_stems_never_drop_out() {
        let variant = SchemeFontVariant {
            name: "Tahoma".to_string(),
            tall: 11.0,
            ..Default::default()
        };
        let Ok((bytes, _)) = resolve_font_bytes(None, &variant, &[]) else {
            return;
        };
        let font = VguiTrueTypeFont::from_bytes(bytes).expect("parse Tahoma");
        for tall in [10.0f32, 11.0, 12.0, 13.0] {
            for ch in ['i', 'l', 'I', '1'] {
                let g = font
                    .rasterize_glyph_rgba(
                        ch,
                        &RasterizeOptions {
                            tall,
                            antialias: false,
                            ..Default::default()
                        },
                    )
                    .expect("thin stem glyph");
                let lit_pixels = g
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|px| px[3] > 0)
                    .count();
                assert!(
                    lit_pixels >= 4,
                    "glyph '{ch}' at {tall}px non-AA dropped out ({lit_pixels} lit pixels)"
                );
            }
        }
    }

    #[test]
    fn native_bold_ttf_does_not_double_embolden_and_advance_stays_synced() {
        let variant = SchemeFontVariant {
            name: "Tahoma".to_string(),
            tall: 16.0,
            weight: 700,
            ..Default::default()
        };
        let Ok((bytes, _)) = resolve_font_bytes(None, &variant, &[]) else {
            return;
        };
        let font = VguiTrueTypeFont::from_bytes(bytes).expect("parse Tahoma Bold");
        let opts = RasterizeOptions::from(&variant);
        assert!(opts.synthetic_bold);
        let g = font.rasterize_glyph_rgba('H', &opts).expect("rasterize H");
        assert_eq!(
            font.advance_i32_for_opts('H', &opts),
            g.advance_x,
            "advance_i32_for_opts must stay 100% synced with rasterize_glyph_rgba"
        );
        if font.is_native_bold() {
            let mut no_syn = opts;
            no_syn.synthetic_bold = false;
            let g_plain = font
                .rasterize_glyph_rgba('H', &no_syn)
                .expect("plain bold H");
            assert_eq!(
                g.width, g_plain.width,
                "native bold TTF must not be double-emboldened by synthetic_bold"
            );
            assert_eq!(g.advance_x, g_plain.advance_x);
        }
    }

    #[test]
    fn gap_129_metric_fallback_rejects_invented_aliases_and_calibrates_real_ttf() {
        // Real retail CS 1.6 scheme families resolve to exact Windows TTFs + real Linux fallbacks.
        let arial = metric_fallback_candidates("Arial", false, false);
        assert_eq!(arial[0], "arial.ttf");
        assert!(arial.contains(&"LiberationSans-Regular.ttf"));
        assert!(arial.contains(&"Arimo-Regular.ttf"));

        let courier = metric_fallback_candidates("Courier New", true, false);
        assert_eq!(courier[0], "courbd.ttf");
        assert!(courier.contains(&"LiberationMono-Bold.ttf"));
        assert!(courier.contains(&"Cousine-Bold.ttf"));

        let tahoma = metric_fallback_candidates("Tahoma", false, false);
        assert_eq!(tahoma[0], "tahoma.ttf");
        assert!(tahoma.contains(&"DejaVuSans.ttf"));
        assert!(tahoma.contains(&"LiberationSans-Regular.ttf"));

        // Zero invented font aliases (neither exists in retail TrackerScheme.res/ClientScheme.res).
        for invented in [
            "Microsoft Sans Serif",
            "Lucida Console",
            "NonExistentValveTestFont_XYZ",
        ] {
            assert!(
                metric_fallback_candidates(invented, false, false).is_empty(),
                "invented alias {invented:?} must not resolve"
            );
            assert!(
                retail_font_metrics(invented, false).is_none(),
                "invented alias {invented:?} must have no retail metrics"
            );
        }

        // Exact vs fallback source detection.
        assert!(is_exact_font_source("Tahoma", false, false, r"C:\Windows\Fonts\tahoma.ttf"));
        assert!(!is_exact_font_source(
            "Tahoma",
            false,
            false,
            "vfs:resource/LiberationSans-Regular.ttf"
        ));

        // Real TrueType font placed as a VFS Linux fallback resolves, parses, and calibrates to
        // real Windows retail Tahoma metrics (upm=2048, ascent=2049, descent=-423).
        let real_ttf_bytes: Option<Vec<u8>> = resolve_font_bytes(
            None,
            &SchemeFontVariant {
                name: "Arial".to_string(),
                tall: 16.0,
                ..Default::default()
            },
            &[],
        )
        .ok()
        .map(|(b, _)| b)
        .or_else(|| {
            cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default())
                .ok()
                .and_then(|v| v.read_bytes("resource/marlett.ttf").ok())
        });
        let Some(ttf_bytes) = real_ttf_bytes else {
            assert!(
                std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
                "CS16_REQUIRE_RETAIL=1 but no TrueType font file was available"
            );
            eprintln!("SKIPPED: no local TTF available for real fallback parse");
            return;
        };
        let vfs = Vfs::from_memory([(
            "resource/LiberationSans-Regular.ttf".to_string(),
            ttf_bytes,
        )]);
        let variant = SchemeFontVariant {
            name: "Tahoma".to_string(),
            tall: 16.0,
            weight: 400,
            ..Default::default()
        };
        let (bytes, src) =
            resolve_font_bytes(Some(&vfs), &variant, &[]).expect("VFS metric fallback resolves");
        assert_eq!(src, "vfs:resource/LiberationSans-Regular.ttf");
        assert!(!is_exact_font_source("Tahoma", false, false, &src));
        let tm = retail_font_metrics("Tahoma", false).expect("Tahoma retail metrics");
        assert_eq!((tm.units_per_em, tm.ascent, tm.descent), (2048, 2049, -423));
        let font = VguiTrueTypeFont::from_bytes(bytes)
            .expect("fallback TTF parses cleanly")
            .with_target_metrics(tm);
        let m = font.metrics(16.0);
        assert_eq!(m.ascent, 13.0);
        assert_eq!(m.descent, -3.0);
        assert_eq!(m.line_height, 16.0);
    }
}
