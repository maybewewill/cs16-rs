//! Structured GoldSrc VGUI2 HTML subset parser & renderer (`MOTD.res` / `TeamMenu.res` `HTML`).
//! Handles `<body>`, `<h1>..<h6>`, `<p>`, `<br>`, `<b>`/`<strong>`, `<i>`, `<font color/size>`,
//! `<center>`, `<ul>`/`<li>`, `<hr>`, `<a href>`, HTML entities, `<style>` CSS (`body`, `a`,
//! `a:hover`), 3- and 6-digit hex colors, and drops `<script>`.

use cs_assets::vgui_res::TextAlignment;
use cs_vfs::Vfs;
use egui::{Color32, CursorIcon, Sense, Stroke, Vec2};

use crate::ui::vgui2::runtime::{VguiRuntime, VguiSchemeKind};

#[derive(Debug, Clone, PartialEq)]
pub struct HtmlSpan {
    pub text: String,
    pub color: Option<[u8; 4]>,
    pub bold: bool,
    pub italic: bool,
    pub size: f32,
    pub link: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HtmlBlock {
    Heading {
        level: u8,
        spans: Vec<HtmlSpan>,
        centered: bool,
    },
    Paragraph {
        spans: Vec<HtmlSpan>,
        centered: bool,
    },
    BulletItem(Vec<HtmlSpan>),
    HorizontalRule,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HtmlDoc {
    pub bg_color: Option<[u8; 4]>,
    pub text_color: [u8; 4],
    pub link_color: [u8; 4],
    pub link_hover_color: [u8; 4],
    pub link_underline: bool,
    pub link_hover_underline: bool,
    pub body_font_size: f32,
    pub line_height: Option<f32>,
    pub margin: f32,
    pub blocks: Vec<HtmlBlock>,
}

impl Default for HtmlDoc {
    fn default() -> Self {
        Self {
            bg_color: None,
            text_color: [255, 176, 0, 255],
            link_color: [255, 255, 255, 255],
            link_hover_color: [238, 238, 238, 255],
            link_underline: true,
            link_hover_underline: false,
            body_font_size: 14.0,
            line_height: None,
            margin: 8.0,
            blocks: Vec::new(),
        }
    }
}

pub fn parse_html_doc(html: &str) -> HtmlDoc {
    let mut doc = HtmlDoc::default();
    let mut current_spans: Vec<HtmlSpan> = Vec::new();
    let mut color_stack: Vec<[u8; 4]> = Vec::new();
    let mut size_stack: Vec<f32> = vec![doc.body_font_size];
    let mut bold_depth = 0u32;
    let mut italic_depth = 0u32;
    let mut center_depth = 0u32;
    let mut active_link: Option<String> = None;
    let mut heading_level: Option<u8> = None;
    let mut in_li = false;
    let mut pre_depth = 0u32;
    // Drop the single newline that directly follows `<pre>` (HTML rule).
    let mut pre_skip_nl = false;
    // One `(pushed colour, pushed size)` entry per open `<font>` so a close tag only pops what
    // its own open tag pushed (`<font size=..>` / `<font color=..>` / bare `<font>`).
    let mut font_stack: Vec<(bool, bool)> = Vec::new();
    // Plain-text MOTD (no markup at all): newlines are line breaks, spaces are preserved.
    let plain_text = !contains_markup(html);
    let mut skip_depth = 0u32;
    let mut in_style = false;
    let mut style_buf = String::new();

    let flush = |blocks: &mut Vec<HtmlBlock>,
                 spans: &mut Vec<HtmlSpan>,
                 heading: Option<u8>,
                 li: bool,
                 centered: bool| {
        if spans.is_empty() {
            return;
        }
        let taken = std::mem::take(spans);
        if let Some(level) = heading {
            blocks.push(HtmlBlock::Heading {
                level,
                spans: taken,
                centered,
            });
        } else if li {
            blocks.push(HtmlBlock::BulletItem(taken));
        } else {
            blocks.push(HtmlBlock::Paragraph {
                spans: taken,
                centered,
            });
        }
    };

    let mut chars = html.chars().peekable();
    let mut text_buf = String::new();
    while let Some(c) = chars.next() {
        if c == '<' {
            if in_style {
                style_buf.push_str(&text_buf);
            } else if skip_depth == 0 && !text_buf.is_empty() {
                let mk = |text: String| HtmlSpan {
                    text,
                    color: color_stack.last().copied(),
                    bold: bold_depth > 0 || heading_level.is_some(),
                    italic: italic_depth > 0,
                    size: *size_stack.last().unwrap_or(&doc.body_font_size),
                    link: active_link.clone(),
                };
                emit_text(
                    &text_buf,
                    pre_depth > 0 || plain_text,
                    &mut pre_skip_nl,
                    &mut doc.blocks,
                    &mut current_spans,
                    &mk,
                    (heading_level, in_li, center_depth > 0),
                );
            }
            text_buf.clear();

            let mut tag = String::new();
            for tc in chars.by_ref() {
                if tc == '>' {
                    break;
                }
                tag.push(tc);
            }
            let trimmed = tag.trim();
            if trimmed.starts_with('!') || trimmed.starts_with('?') {
                continue;
            }
            let is_close = trimmed.starts_with('/');
            let body = trimmed.trim_start_matches('/').trim();
            let mut parts = body.splitn(2, char::is_whitespace);
            let name = parts.next().unwrap_or("").to_ascii_lowercase();
            let attrs = parts.next().unwrap_or("");

            if name == "style" {
                if is_close {
                    in_style = false;
                    apply_css_rules(&style_buf, &mut doc);
                    size_stack[0] = doc.body_font_size;
                    style_buf.clear();
                } else {
                    in_style = true;
                }
                continue;
            }
            if in_style {
                continue;
            }
            if matches!(name.as_str(), "script" | "title" | "head" | "meta") {
                if name == "meta" {
                    continue;
                }
                if is_close {
                    skip_depth = skip_depth.saturating_sub(1);
                } else {
                    skip_depth += 1;
                }
                continue;
            }
            if skip_depth > 0 {
                continue;
            }

            match (name.as_str(), is_close) {
                ("body", false) => {
                    if let Some(bg) =
                        extract_attr(attrs, "bgcolor").and_then(|v| parse_hex_color(&v))
                    {
                        doc.bg_color = Some(bg);
                    }
                    if let Some(fg) = extract_attr(attrs, "text").and_then(|v| parse_hex_color(&v))
                    {
                        doc.text_color = fg;
                    }
                    if let Some(lc) = extract_attr(attrs, "link").and_then(|v| parse_hex_color(&v))
                    {
                        doc.link_color = lc;
                    }
                }
                ("br", _) => {
                    if current_spans.is_empty() {
                        doc.blocks.push(HtmlBlock::Paragraph {
                            spans: Vec::new(),
                            centered: center_depth > 0,
                        });
                    } else {
                        flush(
                            &mut doc.blocks,
                            &mut current_spans,
                            heading_level,
                            in_li,
                            center_depth > 0,
                        );
                    }
                }
                ("hr", false) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    doc.blocks.push(HtmlBlock::HorizontalRule);
                }
                ("p" | "div" | "tr", true) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                }
                ("p" | "div", false) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                }
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    let lvl = name[1..].parse::<u8>().unwrap_or(1);
                    heading_level = Some(lvl);
                    size_stack.push(match lvl {
                        1 => 22.0,
                        2 => 18.0,
                        3 => 16.0,
                        _ => 14.5,
                    });
                }
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", true) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    heading_level = None;
                    if size_stack.len() > 1 {
                        size_stack.pop();
                    }
                }
                ("li", false) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    in_li = true;
                }
                ("li", true) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    in_li = false;
                }
                ("pre", false) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    pre_depth += 1;
                    pre_skip_nl = true;
                }
                ("pre", true) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    pre_depth = pre_depth.saturating_sub(1);
                    pre_skip_nl = false;
                }
                ("b" | "strong", false) => bold_depth += 1,
                ("b" | "strong", true) => bold_depth = bold_depth.saturating_sub(1),
                ("i" | "em", false) => italic_depth += 1,
                ("i" | "em", true) => italic_depth = italic_depth.saturating_sub(1),
                ("center", false) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    center_depth += 1;
                }
                ("center", true) => {
                    flush(
                        &mut doc.blocks,
                        &mut current_spans,
                        heading_level,
                        in_li,
                        center_depth > 0,
                    );
                    center_depth = center_depth.saturating_sub(1);
                }
                ("font", false) => {
                    let mut pushed_color = false;
                    let mut pushed_size = false;
                    if let Some(c) = extract_attr(attrs, "color").and_then(|v| parse_hex_color(&v))
                    {
                        color_stack.push(c);
                        pushed_color = true;
                    }
                    if let Some(sz) =
                        extract_attr(attrs, "size").and_then(|v| v.parse::<f32>().ok())
                    {
                        let px = if sz <= 7.0 { 10.0 + sz * 2.0 } else { sz };
                        size_stack.push(px.clamp(10.0, 28.0));
                        pushed_size = true;
                    }
                    font_stack.push((pushed_color, pushed_size));
                }
                ("font", true) => {
                    // An unmatched `</font>` pops nothing.
                    if let Some((pushed_color, pushed_size)) = font_stack.pop() {
                        if pushed_color {
                            color_stack.pop();
                        }
                        if pushed_size && size_stack.len() > 1 {
                            size_stack.pop();
                        }
                    }
                }
                ("a", false) => active_link = extract_attr(attrs, "href"),
                ("a", true) => active_link = None,
                _ => {}
            }
        } else {
            text_buf.push(c);
        }
    }
    if !in_style && skip_depth == 0 && !text_buf.is_empty() {
        let mk = |text: String| HtmlSpan {
            text,
            color: color_stack.last().copied(),
            bold: bold_depth > 0 || heading_level.is_some(),
            italic: italic_depth > 0,
            size: *size_stack.last().unwrap_or(&doc.body_font_size),
            link: active_link.clone(),
        };
        emit_text(
            &text_buf,
            pre_depth > 0 || plain_text,
            &mut pre_skip_nl,
            &mut doc.blocks,
            &mut current_spans,
            &mk,
            (heading_level, in_li, center_depth > 0),
        );
    }
    flush(
        &mut doc.blocks,
        &mut current_spans,
        heading_level,
        in_li,
        center_depth > 0,
    );
    doc
}

/// Split `text` into wrap tokens `(word, trailing_space_count, word_width)`.
///
/// Each token is one unbreakable word plus the spaces after it; the flow layout wraps between
/// tokens, so a multi-word span reflows instead of being clipped at the right edge. A single
/// word wider than `max_w` is hard-broken into chunks that fit.
fn wrap_tokens(
    text: &str,
    max_w: f32,
    measure: &mut dyn FnMut(&str) -> f32,
) -> Vec<(String, usize, f32)> {
    let mut out = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let word_end = rest.find(' ').unwrap_or(rest.len());
        let (word, after) = rest.split_at(word_end);
        let spaces = after.len() - after.trim_start_matches(' ').len();
        rest = &after[spaces..];
        if word.is_empty() {
            out.push((String::new(), spaces, 0.0));
            continue;
        }
        let mut remaining = word;
        loop {
            let w = measure(remaining);
            if w <= max_w || remaining.chars().count() <= 1 {
                out.push((remaining.to_string(), spaces, w));
                break;
            }
            // Longest prefix that fits (binary search over char boundaries).
            let idx: Vec<usize> = remaining.char_indices().map(|(i, _)| i).collect();
            let (mut lo, mut hi) = (1usize, idx.len() - 1);
            while lo < hi {
                let mid = (lo + hi).div_ceil(2);
                if measure(&remaining[..idx[mid]]) <= max_w {
                    lo = mid;
                } else {
                    hi = mid - 1;
                }
            }
            let cut = idx[lo];
            let head = &remaining[..cut];
            out.push((head.to_string(), 0, measure(head)));
            remaining = &remaining[cut..];
            if remaining.is_empty() {
                break;
            }
        }
    }
    out
}

/// Whether `html` contains any tag/comment/doctype (`<` followed by a letter, `/`, `!` or `?`).
fn contains_markup(html: &str) -> bool {
    let b = html.as_bytes();
    b.windows(2)
        .any(|w| w[0] == b'<' && (w[1].is_ascii_alphabetic() || matches!(w[1], b'/' | b'!' | b'?')))
}

/// Append a text run to the current paragraph.
///
/// Normal flow collapses whitespace to single spaces but keeps one boundary space so inline
/// runs (`Hello <b>world</b>`) stay separated. `<pre>` and plain-text MOTDs keep spaces and
/// turn every newline into a line break (an empty line becomes an empty paragraph).
fn emit_text(
    raw: &str,
    preformatted: bool,
    pre_skip_nl: &mut bool,
    blocks: &mut Vec<HtmlBlock>,
    spans: &mut Vec<HtmlSpan>,
    mk: &dyn Fn(String) -> HtmlSpan,
    (heading, li, centered): (Option<u8>, bool, bool),
) {
    let decoded = decode_entities(raw);
    if !preformatted {
        let starts_ws = decoded.starts_with(char::is_whitespace);
        let mut clean = collapse_ws(&decoded);
        if clean.is_empty() {
            // A whitespace-only run between two inline spans is one separating space.
            if !decoded.is_empty() && spans.last().is_some_and(|l| !l.text.ends_with(' ')) {
                spans.push(mk(" ".to_string()));
            }
            return;
        }
        if starts_ws && spans.last().is_some_and(|l| !l.text.ends_with(' ')) {
            clean.insert(0, ' ');
        }
        if decoded.ends_with(char::is_whitespace) {
            clean.push(' ');
        }
        spans.push(mk(clean));
        return;
    }
    let text = decoded
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\t', "    ");
    let text = if std::mem::take(pre_skip_nl) {
        text.strip_prefix('\n').unwrap_or(&text).to_string()
    } else {
        text
    };
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        if !line.is_empty() {
            spans.push(mk(line.to_string()));
        }
        if lines.peek().is_some() {
            if spans.is_empty() {
                blocks.push(HtmlBlock::Paragraph {
                    spans: Vec::new(),
                    centered,
                });
            } else {
                let taken = std::mem::take(spans);
                blocks.push(match heading {
                    Some(level) => HtmlBlock::Heading {
                        level,
                        spans: taken,
                        centered,
                    },
                    None if li => HtmlBlock::BulletItem(taken),
                    None => HtmlBlock::Paragraph {
                        spans: taken,
                        centered,
                    },
                });
            }
        }
    }
}

/// Paint a parsed `HtmlDoc` using `VguiRuntime`'s GDI-calibrated scheme font atlas and return
/// any clicked `<a href="...">` URL.
pub fn paint_html_doc_vgui(
    ui: &mut egui::Ui,
    doc: &HtmlDoc,
    runtime: &mut VguiRuntime,
    vfs: Option<&Vfs>,
    scheme_kind: VguiSchemeKind,
    screen_h: u32,
) -> Option<String> {
    let default_col = rgba_to_color32(doc.text_color);
    let link_col = rgba_to_color32(doc.link_color);
    let hover_col = rgba_to_color32(doc.link_hover_color);
    let mut clicked_url = None;
    let ctx = ui.ctx().clone();
    let scheme_fonts = runtime.scheme_fonts(scheme_kind).clone();
    let scheme_tag = scheme_kind.tag();
    let prev_item_spacing = ui.spacing().item_spacing;
    ui.spacing_mut().item_spacing = Vec2::ZERO;

    for (b_idx, block) in doc.blocks.iter().enumerate() {
        // A bullet item is a paragraph that starts with a `U+2022` span drawn by the same
        // hinted scheme font as its text.
        let bullet_spans: Vec<HtmlSpan>;
        let (spans, centered): (&[HtmlSpan], bool) = match block {
            HtmlBlock::HorizontalRule => {
                ui.separator();
                continue;
            }
            HtmlBlock::Heading {
                spans, centered, ..
            }
            | HtmlBlock::Paragraph { spans, centered } => (spans.as_slice(), *centered),
            HtmlBlock::BulletItem(spans) => {
                bullet_spans = std::iter::once(HtmlSpan {
                    text: "\u{2022} ".to_string(),
                    color: None,
                    bold: false,
                    italic: false,
                    size: spans.first().map_or(doc.body_font_size, |sp| sp.size),
                    link: None,
                })
                .chain(spans.iter().cloned())
                .collect();
                (bullet_spans.as_slice(), false)
            }
        };
        {
            {
                if spans.is_empty() {
                    ui.add_space(doc.line_height.unwrap_or(14.0));
                    continue;
                }
                let layout = if centered {
                    egui::Layout::left_to_right(egui::Align::Center)
                } else {
                    egui::Layout::left_to_right(egui::Align::Min)
                };
                ui.with_layout(layout.with_main_wrap(true), |ui| {
                    ui.spacing_mut().item_spacing = Vec2::ZERO;
                    let wrap_w = ui.max_rect().width().max(8.0);
                    for (s_idx, sp) in spans.iter().enumerate() {
                        let font_name = if sp.size >= 18.0 {
                            "Title"
                        } else if sp.size < 13.0 {
                            "DefaultSmall"
                        } else {
                            "Default"
                        };
                        let base_tall = scheme_fonts
                            .resolve(font_name, screen_h)
                            .or_else(|| scheme_fonts.resolve("Default", screen_h))
                            .map_or(16.0, |v| v.tall.max(8.0));
                        let tall_scale = (sp.size / (base_tall * 0.82)).clamp(0.6, 3.0);
                        let mut measure_v = |text: &str| {
                            runtime.font_atlas.measure_text_with_scale(
                                &ctx,
                                vfs,
                                &scheme_fonts,
                                scheme_tag,
                                font_name,
                                screen_h,
                                text,
                                tall_scale,
                            )
                        };
                        // Width of one space (`"a a"` minus `"aa"`): measuring a trailing space
                        // directly is unreliable for a hinted glyph atlas.
                        let space_w = (measure_v("a a").x - measure_v("aa").x).max(2.0);
                        let glyph_h = measure_v("Ag").y;
                        let tokens = wrap_tokens(&sp.text, wrap_w, &mut |t| measure_v(t).x);
                        for (t_idx, (word, spaces, word_w)) in tokens.iter().enumerate() {
                            let row_h = doc
                                .line_height
                                .unwrap_or_else(|| (sp.size * 1.25).round())
                                .max(glyph_h);
                            let sz = Vec2::new((word_w + *spaces as f32 * space_w).max(1.0), row_h);
                            let (rect, resp) = ui.allocate_exact_size(
                                sz,
                                if sp.link.is_some() {
                                    Sense::click()
                                } else {
                                    Sense::hover()
                                },
                            );
                            let word_rect = egui::Rect::from_min_size(
                                rect.min,
                                Vec2::new(*word_w, rect.height()),
                            );
                            if let Some(ref url) = sp.link {
                                let id = format!("html_link_{b_idx}_{s_idx}_{t_idx}");
                                runtime.track_interactive(&id, &resp);
                                if resp.hovered() {
                                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                }
                                if resp.clicked() {
                                    clicked_url = Some(url.clone());
                                }
                                let col = if resp.hovered() { hover_col } else { link_col };
                                if !word.is_empty() {
                                    runtime.font_atlas.paint_text_with_scale(
                                        ui.painter(),
                                        &ctx,
                                        vfs,
                                        &scheme_fonts,
                                        scheme_tag,
                                        font_name,
                                        screen_h,
                                        word_rect,
                                        word,
                                        col,
                                        TextAlignment::West,
                                        false,
                                        tall_scale,
                                    );
                                }
                                let draw_ul = if resp.hovered() {
                                    doc.link_hover_underline
                                } else {
                                    doc.link_underline
                                };
                                if draw_ul && !word.is_empty() {
                                    let y = (rect.center().y + row_h * 0.34)
                                        .round()
                                        .min(rect.bottom() - 1.0);
                                    ui.painter().line_segment(
                                        [
                                            egui::Pos2::new(word_rect.left(), y),
                                            egui::Pos2::new(word_rect.right(), y),
                                        ],
                                        Stroke::new(1.0, col),
                                    );
                                }
                            } else if !word.is_empty() {
                                let col = sp.color.map_or(default_col, rgba_to_color32);
                                runtime.font_atlas.paint_text_with_scale(
                                    ui.painter(),
                                    &ctx,
                                    vfs,
                                    &scheme_fonts,
                                    scheme_tag,
                                    font_name,
                                    screen_h,
                                    word_rect,
                                    word,
                                    col,
                                    TextAlignment::West,
                                    false,
                                    tall_scale,
                                );
                            }
                        }
                    }
                });
            }
        }
    }
    ui.spacing_mut().item_spacing = prev_item_spacing;
    clicked_url
}

fn apply_css_rules(css: &str, doc: &mut HtmlDoc) {
    for block in css.split('}') {
        let Some((sel_raw, decls)) = block.split_once('{') else {
            continue;
        };
        let sel = sel_raw.trim().to_ascii_lowercase();
        for decl in decls.split(';') {
            let Some((prop_raw, val_raw)) = decl.split_once(':') else {
                continue;
            };
            let prop = prop_raw.trim().to_ascii_lowercase();
            let val = val_raw.trim();
            match sel.as_str() {
                "body" => match prop.as_str() {
                    "background" | "background-color" => {
                        if let Some(c) = val.split_whitespace().find_map(parse_hex_color) {
                            doc.bg_color = Some(c);
                        }
                    }
                    "color" => {
                        if let Some(c) = parse_hex_color(val) {
                            doc.text_color = c;
                        }
                    }
                    "font" | "font-size" => {
                        for tok in val.split_whitespace() {
                            if let Some((sz_tok, lh_tok)) = tok.split_once('/') {
                                if let Some(px) = sz_tok
                                    .strip_suffix("px")
                                    .and_then(|v| v.parse::<f32>().ok())
                                {
                                    doc.body_font_size = px.clamp(10.0, 28.0);
                                }
                                if let Some(lh) = lh_tok
                                    .strip_suffix("px")
                                    .and_then(|v| v.parse::<f32>().ok())
                                {
                                    doc.line_height = Some(lh.clamp(10.0, 40.0));
                                }
                                break;
                            }
                            if let Some(px) =
                                tok.strip_suffix("px").and_then(|v| v.parse::<f32>().ok())
                            {
                                doc.body_font_size = px.clamp(10.0, 28.0);
                                break;
                            }
                        }
                    }
                    "line-height" => {
                        if let Ok(lh) = val.trim_end_matches("px").trim().parse::<f32>() {
                            doc.line_height = Some(lh.clamp(10.0, 40.0));
                        }
                    }
                    "margin" => {
                        if let Ok(m) = val.trim_end_matches("px").trim().parse::<f32>() {
                            doc.margin = m.clamp(0.0, 32.0);
                        }
                    }
                    _ => {}
                },
                "a" => match prop.as_str() {
                    "color" => {
                        if let Some(c) = parse_hex_color(val) {
                            doc.link_color = c;
                        }
                    }
                    "text-decoration" => {
                        doc.link_underline = !val.eq_ignore_ascii_case("none");
                    }
                    _ => {}
                },
                "a:hover" => match prop.as_str() {
                    "color" => {
                        if let Some(c) = parse_hex_color(val) {
                            doc.link_hover_color = c;
                        }
                    }
                    "text-decoration" => {
                        doc.link_hover_underline = !val.eq_ignore_ascii_case("none");
                    }
                    _ => {}
                },
                _ => {}
            }
        }
    }
}

fn rgba_to_color32(c: [u8; 4]) -> Color32 {
    Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3])
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = true;
    for c in s.chars() {
        if c.is_whitespace() {
            if !prev_ws {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            out.push(c);
            prev_ws = false;
        }
    }
    out.trim_end().to_string()
}

fn decode_entities(s: &str) -> String {
    s.replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn extract_attr(attrs: &str, key: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let needle = format!("{key}=");
    let idx = lower.find(&needle)?;
    let rest = attrs[idx + needle.len()..].trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        Some(stripped.split('"').next().unwrap_or("").to_string())
    } else if let Some(stripped) = rest.strip_prefix('\'') {
        Some(stripped.split('\'').next().unwrap_or("").to_string())
    } else {
        Some(rest.split_whitespace().next().unwrap_or("").to_string())
    }
}

fn parse_hex_color(raw: &str) -> Option<[u8; 4]> {
    let clean = raw.trim().trim_start_matches('#');
    match clean.to_ascii_lowercase().as_str() {
        "white" => return Some([255, 255, 255, 255]),
        "black" => return Some([0, 0, 0, 255]),
        "red" => return Some([255, 64, 64, 255]),
        "green" => return Some([80, 220, 80, 255]),
        "blue" => return Some([100, 160, 255, 255]),
        "yellow" | "gold" => return Some([255, 200, 50, 255]),
        "orange" => return Some([255, 160, 0, 255]),
        _ => {}
    }
    if clean.len() == 3
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..1], 16),
            u8::from_str_radix(&clean[1..2], 16),
            u8::from_str_radix(&clean[2..3], 16),
        )
    {
        return Some([r * 17, g * 17, b * 17, 255]);
    }
    if clean.len() == 6
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&clean[0..2], 16),
            u8::from_str_radix(&clean[2..4], 16),
            u8::from_str_radix(&clean[4..6], 16),
        )
    {
        return Some([r, g, b, 255]);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_retail_motd_css_and_clickable_link() {
        let retail_motd = r#"<!DOCTYPE HTML>
<html><head><title>Cstrike MOTD</title>
<style type="text/css">
body { background: #000; margin: 8px; color: #FFB000; font: normal 16px/20px Verdana, Tahoma, sans-serif; }
a { color: #FFF; text-decoration: underline; }
a:hover { color: #EEE; text-decoration: none; }
</style></head><body>
You are playing Counter-Strike v1.6<br>
Visit the official CS web site @<br>
www.counter-strike.net<br>
<a href="http://www.counter-strike.net">Visit Counter-Strike.net</a>
</body></html>"#;
        let doc = parse_html_doc(retail_motd);
        assert_eq!(doc.bg_color, Some([0, 0, 0, 255]));
        assert_eq!(doc.text_color, [255, 176, 0, 255]);
        assert_eq!(doc.link_color, [255, 255, 255, 255]);
        assert_eq!(doc.link_hover_color, [238, 238, 238, 255]);
        assert!(doc.link_underline);
        assert!(!doc.link_hover_underline);
        assert_eq!(doc.blocks.len(), 4);
        match &doc.blocks[3] {
            HtmlBlock::Paragraph { spans, .. } => {
                assert_eq!(spans[0].text, "Visit Counter-Strike.net");
                assert_eq!(
                    spans[0].link.as_deref(),
                    Some("http://www.counter-strike.net")
                );
            }
            other => panic!("expected link paragraph, got {other:?}"),
        }
    }

    /// Runs `draw` in one egui pass and returns `(has_egui_text_galley, hinted_mesh_count)`.
    fn paint_pass(mut draw: impl FnMut(&mut egui::Ui)) -> (bool, usize) {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(640.0, 480.0),
            )),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| draw(ui));
        let galley = out.shapes.iter().any(|s| match &s.shape {
            egui::epaint::Shape::Text(t) => {
                t.override_text_color != Some(egui::Color32::TRANSPARENT)
                    && t.galley
                        .job
                        .sections
                        .iter()
                        .any(|sec| sec.format.color.a() > 0)
            }
            _ => false,
        });
        out.textures_delta.clear();
        let hinted = out
            .shapes
            .iter()
            .filter(|s| match &s.shape {
                egui::epaint::Shape::Mesh(m) => m.texture_id != egui::TextureId::Managed(0),
                _ => false,
            })
            .count();
        (galley, hinted)
    }

    fn block_lines(doc: &HtmlDoc) -> Vec<String> {
        doc.blocks
            .iter()
            .map(|b| match b {
                HtmlBlock::Paragraph { spans, .. }
                | HtmlBlock::Heading { spans, .. }
                | HtmlBlock::BulletItem(spans) => {
                    spans.iter().map(|s| s.text.as_str()).collect::<String>()
                }
                HtmlBlock::HorizontalRule => "<hr>".to_string(),
            })
            .collect()
    }

    #[test]
    fn gap_282_pre_keeps_newlines_indentation_and_blank_lines() {
        let doc =
            parse_html_doc("<pre>\nRules:\n  1. No camping\n\n  2. Be nice\n</pre><p>after</p>");
        assert_eq!(
            block_lines(&doc),
            vec!["Rules:", "  1. No camping", "", "  2. Be nice", "after"],
            "{:?}",
            doc.blocks
        );
    }

    #[test]
    fn gap_282_plain_text_motd_does_not_collapse_newlines() {
        let doc = parse_html_doc("Welcome to the server\r\nRule 1:  no cheating\r\n\r\nHave fun");
        assert_eq!(
            block_lines(&doc),
            vec![
                "Welcome to the server",
                "Rule 1:  no cheating",
                "",
                "Have fun"
            ]
        );
    }

    #[test]
    fn gap_282_inline_markup_keeps_word_separation() {
        let doc = parse_html_doc("<p>Hello <b>big</b> world <i>!</i></p>");
        assert_eq!(block_lines(&doc), vec!["Hello big world !"]);
    }

    #[test]
    fn gap_282_font_close_tag_pops_only_what_its_open_tag_pushed() {
        // `<font size>` pushes only a size; its close must NOT pop the outer red colour.
        let doc = parse_html_doc(
            "<font color=\"#f00\">red <font size=\"5\">big red</font> still red</font> plain",
        );
        let HtmlBlock::Paragraph { spans, .. } = &doc.blocks[0] else {
            panic!("{:?}", doc.blocks);
        };
        let by_text = |t: &str| spans.iter().find(|s| s.text.contains(t)).unwrap();
        assert_eq!(by_text("red ").color, Some([255, 0, 0, 255]));
        assert_eq!(by_text("big red").color, Some([255, 0, 0, 255]));
        assert_eq!(by_text("big red").size, 20.0);
        assert_eq!(by_text("still red").color, Some([255, 0, 0, 255]));
        assert_eq!(
            by_text("still red").size,
            14.0,
            "size restored after inner </font>"
        );
        assert_eq!(
            by_text("plain").color,
            None,
            "colour restored after outer </font>"
        );
        // A color-only font must not pop the body size stack, and a stray </font> is harmless.
        let doc = parse_html_doc("<font color=\"#0f0\">g</font></font> after");
        let HtmlBlock::Paragraph { spans, .. } = &doc.blocks[0] else {
            panic!()
        };
        assert!(spans.iter().all(|s| s.size == 14.0), "{spans:?}");
        assert_eq!(spans.last().unwrap().color, None);
    }

    #[test]
    fn gap_282_wrap_tokens_reflow_words_and_break_overlong_words() {
        // 10px per char.
        let mut m = |t: &str| t.chars().count() as f32 * 10.0;
        let t = wrap_tokens("aa bb  cc", 1000.0, &mut m);
        assert_eq!(
            t,
            vec![
                ("aa".to_string(), 1, 20.0),
                ("bb".to_string(), 2, 20.0),
                ("cc".to_string(), 0, 20.0)
            ]
        );
        let long = wrap_tokens("abcdefghij", 40.0, &mut m);
        assert!(
            long.len() >= 3 && long.iter().all(|(w, _, wd)| *wd <= 40.0 && !w.is_empty()),
            "{long:?}"
        );
        assert_eq!(
            long.iter().map(|(w, _, _)| w.as_str()).collect::<String>(),
            "abcdefghij"
        );
    }

    fn painted_height_and_width(doc: &HtmlDoc, width: f32) -> (f32, f32, Option<String>) {
        let ctx = egui::Context::default();
        let mut rt = VguiRuntime::new();
        let mut used = egui::Rect::NOTHING;
        let mut clicked = None;
        let mut frame =
            |events: Vec<egui::Event>, used: &mut egui::Rect, clicked: &mut Option<String>| {
                let raw = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::Vec2::new(640.0, 480.0),
                    )),
                    events,
                    ..Default::default()
                };
                let mut out = ctx.run_ui(raw, |ui| {
                    ui.scope_builder(
                        egui::UiBuilder::new().max_rect(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::Vec2::new(width, 480.0),
                        )),
                        |ui| {
                            let r = paint_html_doc_vgui(
                                ui,
                                doc,
                                &mut rt,
                                None,
                                VguiSchemeKind::Client,
                                480,
                            );
                            *used = ui.min_rect();
                            if r.is_some() {
                                *clicked = r;
                            }
                        },
                    );
                });
                out.textures_delta.clear();
            };
        frame(vec![], &mut used, &mut clicked);
        // Click on the very first word (link).
        let p = egui::Pos2::new(3.0, 3.0);
        frame(vec![egui::Event::PointerMoved(p)], &mut used, &mut clicked);
        frame(
            vec![egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }],
            &mut used,
            &mut clicked,
        );
        frame(
            vec![egui::Event::PointerButton {
                pos: p,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
            &mut used,
            &mut clicked,
        );
        (used.width(), used.height(), clicked)
    }

    #[test]
    fn gap_282_long_multiword_span_wraps_inside_the_panel_width() {
        let words = "the quick brown fox jumps over the lazy dog ".repeat(6);
        let doc = parse_html_doc(&format!("<p>{words}</p>"));
        let (w, h, _) = painted_height_and_width(&doc, 220.0);
        assert!(w <= 221.0, "wrapped text must stay inside 220px, used {w}");
        let (_, h_wide, _) = painted_height_and_width(&doc, 4000.0);
        assert!(
            h > h_wide * 2.0,
            "narrow panel must use several rows: {h} vs {h_wide}"
        );
    }

    #[test]
    fn gap_282_clicking_any_word_of_a_link_reports_its_href() {
        let doc = parse_html_doc(
            "<a href=\"http://example.com/rules\">Read the full server rules here</a>",
        );
        let (_, _, clicked) = painted_height_and_width(&doc, 640.0);
        assert_eq!(clicked.as_deref(), Some("http://example.com/rules"));
    }

    #[test]
    fn gap_162_html_bullets_and_paragraphs_use_hinted_scheme_fonts_only() {
        let doc = parse_html_doc("<ul><li>First rule</li><li>Second rule</li></ul><p>Body</p>");
        assert!(
            doc.blocks
                .iter()
                .any(|b| matches!(b, HtmlBlock::BulletItem(_)))
        );
        let mut rt = VguiRuntime::new();
        let (galley, hinted) = paint_pass(|ui| {
            paint_html_doc_vgui(ui, &doc, &mut rt, None, VguiSchemeKind::Tracker, 480);
        });
        assert!(!galley, "BulletItem used to paint an egui RichText galley");
        if cfg!(windows) {
            assert!(hinted > 0, "hinted atlas glyph meshes expected on Windows");
        }
    }
}
