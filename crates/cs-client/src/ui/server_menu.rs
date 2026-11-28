//! The menus the server asks for with `ShowMenu`: the team and class choice, the buy menus,
//! the radio menus. The client draws the text and answers with `menuselect <n>`; nothing about
//! teams or items is known here.

use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_res::TextAlignment;
use cs_assets::vgui_scripts::TitlesTable;
use cs_vfs::Vfs;
use egui::{Color32, Pos2, Rect, Vec2};

use crate::ui::vgui2::{VguiRuntime, VguiTextDrawOpts};

fn resolve_inline_with_titles(
    text: &str,
    loc: Option<&LocalizationTable>,
    titles: Option<&TitlesTable>,
) -> String {
    let mut cur = text.to_string();
    for _ in 0..2 {
        if !cur.contains('#') {
            break;
        }
        let next = if let Some(l) = loc {
            l.resolve_inline(&cur, titles)
        } else if let Some(t) = titles {
            LocalizationTable::default().resolve_inline(&cur, Some(t))
        } else {
            break;
        };
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

/// Retail `CHudMenu` keeps at most 511 characters of the menu text (`strncpy(.., 0x200)` with a
/// forced terminator at the last byte).
const MENU_TEXT_MAX: usize = 511;
/// One drawn segment is at most 79 characters (`char Destination[80]`).
const MENU_SEGMENT_MAX: usize = 79;
/// Retail left margin of the menu text.
const MENU_LEFT_X: i32 = 20;
/// Smallest line height retail uses (`max(iCharHeight, 12)`).
const MENU_MIN_LINE_H: i32 = 12;

/// The lines of a menu text: `#Token` lines looked up, the colour escapes (`\w` white, `\y`
/// yellow, `\r` red, `\d` grey, `\R` right-align) removed.
pub fn menu_lines(raw: &str, loc: Option<&LocalizationTable>) -> Vec<String> {
    menu_lines_with_titles(raw, loc, None)
}

/// Resolves `#Token` lines via both `LocalizationTable` and `TitlesTable`.
pub fn menu_lines_with_titles(
    raw: &str,
    loc: Option<&LocalizationTable>,
    titles: Option<&TitlesTable>,
) -> Vec<String> {
    menu_styled_lines_with_titles(raw, loc, titles)
        .into_iter()
        .map(|line| {
            let mut out: String = line.spans.iter().map(|(_, t)| t.as_str()).collect();
            out.extend(line.right_spans.iter().map(|(_, t)| t.as_str()));
            out
        })
        .collect()
}

/// The key `1..=9`, `0` (as 10) a menu line answers with, if the mask enables it.
pub fn menu_key_enabled(keys: u16, digit: u8) -> bool {
    let bit = if digit == 0 { 9 } else { digit - 1 };
    keys & (1 << bit) != 0
}

/// Parsed GoldSrc/AMX text menu span colour (the exact `CHudMenu::Draw` RGB values of client.dll
/// Build 10210).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuSpanColor {
    White,
    Yellow,
    Red,
    Grey,
}

impl MenuSpanColor {
    pub fn to_color32(self) -> Color32 {
        match self {
            Self::White => Color32::from_rgb(255, 255, 255),
            Self::Yellow => Color32::from_rgb(255, 210, 64),
            Self::Red => Color32::from_rgb(210, 24, 0),
            Self::Grey => Color32::from_rgb(100, 100, 100),
        }
    }
}

/// One styled line of a GoldSrc/AMX Mod X menu: left colour spans plus the `\R` right-aligned
/// spans (each carrying the colour that was active where it was written).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StyledMenuLine {
    pub spans: Vec<(MenuSpanColor, String)>,
    /// All right-aligned text of the line joined (`None` when the line has no `\R`).
    pub right: Option<String>,
    pub right_spans: Vec<(MenuSpanColor, String)>,
}

impl StyledMenuLine {
    fn empty() -> Self {
        Self {
            spans: Vec::new(),
            right: None,
            right_spans: Vec::new(),
        }
    }
}

/// Parse `ShowMenu` text preserving `\w` white, `\y` yellow, `\r` red, `\d` grey, and `\R` right-align.
pub fn menu_styled_lines(raw: &str, loc: Option<&LocalizationTable>) -> Vec<StyledMenuLine> {
    menu_styled_lines_with_titles(raw, loc, None)
}

/// Parse `ShowMenu` text the way client.dll's `CHudMenu::Draw` does: the colour starts white and
/// persists across lines; `\w \y \r \d` set it; `\R` switches the rest of the line to right
/// aligned drawing; any other escape drops the backslash and the character after it; a segment
/// keeps at most 79 characters and the whole text at most 511. Lines are split on `\n` exactly
/// (a trailing newline yields a trailing empty line, which counts for vertical centring).
pub fn menu_styled_lines_with_titles(
    raw: &str,
    loc: Option<&LocalizationTable>,
    titles: Option<&TitlesTable>,
) -> Vec<StyledMenuLine> {
    let resolved = resolve_inline_with_titles(raw, loc, titles);
    let text: Vec<char> = resolved
        .split('\n')
        .map(|l| resolve_inline_with_titles(l, loc, titles))
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .take(MENU_TEXT_MAX)
        .collect();
    let mut color = MenuSpanColor::White;
    let mut lines = Vec::new();
    let mut line = StyledMenuLine::empty();
    let mut right_mode = false;
    let mut i = 0;
    while i < text.len() {
        let c = text[i];
        if c == '\n' {
            lines.push(std::mem::replace(&mut line, StyledMenuLine::empty()));
            right_mode = false;
            i += 1;
            continue;
        }
        if c == '\\' {
            match text.get(i + 1) {
                None => break,
                Some('w') => color = MenuSpanColor::White,
                Some('y') => color = MenuSpanColor::Yellow,
                Some('r') => color = MenuSpanColor::Red,
                Some('d') => color = MenuSpanColor::Grey,
                Some('R') => {
                    right_mode = true;
                    line.right.get_or_insert_with(String::new);
                }
                Some(_) => {}
            }
            i += 2;
            continue;
        }
        let start = i;
        while i < text.len() && text[i] != '\n' && text[i] != '\\' {
            i += 1;
        }
        let seg: String = text[start..i].iter().take(MENU_SEGMENT_MAX).collect();
        if right_mode {
            line.right.get_or_insert_with(String::new).push_str(&seg);
            line.right_spans.push((color, seg));
        } else {
            line.spans.push((color, seg));
        }
    }
    lines.push(line);
    lines
}

/// One positioned text run of the retail menu layout.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuRun {
    pub text: String,
    /// Left edge for left runs; right edge for right-aligned runs.
    pub x: f32,
    pub y: f32,
    pub color: MenuSpanColor,
    pub right: bool,
}

/// `CHudMenu::Draw` layout: lines start at x=20, line height `max(char_h, 12)` (+2 between lines),
/// the block is centred as `H/2 - h*(newlines/2 + 3) - h/3`, and `\R` text is right-aligned to the
/// screen centre (`ScreenWidth/2`), later right spans stacking leftwards.
pub fn retail_menu_layout(
    lines: &[StyledMenuLine],
    screen_w: i32,
    screen_h: i32,
    char_h: i32,
    mut measure: impl FnMut(&str) -> f32,
) -> Vec<MenuRun> {
    let h = char_h.max(MENU_MIN_LINE_H);
    let newlines = lines.len().saturating_sub(1) as i32;
    let mut y = screen_h / 2 - h * (newlines / 2 + 3) - h / 3;
    let mut runs = Vec::new();
    for line in lines {
        let mut x = MENU_LEFT_X as f32;
        for (color, text) in &line.spans {
            runs.push(MenuRun {
                text: text.clone(),
                x,
                y: y as f32,
                color: *color,
                right: false,
            });
            x += measure(text);
        }
        let mut rx = (screen_w / 2) as f32;
        for (color, text) in &line.right_spans {
            runs.push(MenuRun {
                text: text.clone(),
                x: rx,
                y: y as f32,
                color: *color,
                right: true,
            });
            rx -= measure(text);
        }
        y += h + 2;
    }
    runs
}

/// Draws `ShowMenu` text exactly like retail `CHudMenu`: bare coloured text, no box, in the
/// engine console font (`TrackerScheme.res` `EngineFont`, Mono-hinted `VguiFontAtlas`).
pub fn draw_styled_text_menu_vgui(
    ctx: &egui::Context,
    runtime: &mut VguiRuntime,
    vfs: Option<&Vfs>,
    lines: &[StyledMenuLine],
    _scale: f32,
) {
    let screen = ctx.content_rect();
    let screen_h = screen.height().round().max(480.0) as u32;
    let tracker_fonts = runtime.tracker_scheme.fonts.clone();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("cs16_server_menu_styled"),
    ));
    let atlas = &mut runtime.font_atlas;
    let char_h = atlas
        .measure_text(
            ctx,
            vfs,
            &tracker_fonts,
            "tracker",
            "EngineFont",
            screen_h,
            "Ay",
        )
        .y
        .round() as i32;
    let runs = retail_menu_layout(
        lines,
        screen.width().round() as i32,
        screen.height().round() as i32,
        char_h,
        |t| {
            atlas
                .measure_text(
                    ctx,
                    vfs,
                    &tracker_fonts,
                    "tracker",
                    "EngineFont",
                    screen_h,
                    t,
                )
                .x
        },
    );
    let line_h = char_h.max(MENU_MIN_LINE_H) as f32;
    for run in runs {
        let w = atlas
            .measure_text(
                ctx,
                vfs,
                &tracker_fonts,
                "tracker",
                "EngineFont",
                screen_h,
                &run.text,
            )
            .x
            .max(1.0);
        let left = if run.right { run.x - w } else { run.x };
        atlas.paint_text(
            &painter,
            ctx,
            vfs,
            &tracker_fonts,
            "tracker",
            "EngineFont",
            screen_h,
            Rect::from_min_size(Pos2::new(left, run.y), Vec2::new(w, line_h)),
            &run.text,
            run.color.to_color32(),
            VguiTextDrawOpts {
                align: TextAlignment::NorthWest,
                process_hotkey: false,
                proportional_scale: false,
            },
        );
    }
}

/// Plain-text menu fallback (a `VGUIMenu` the server sent while `_vgui_menus 0`): the same retail
/// `CHudMenu` look as [`draw_styled_text_menu_vgui`] (white text, no box).
pub fn draw_text_menu_vgui(
    ctx: &egui::Context,
    runtime: &mut VguiRuntime,
    vfs: Option<&Vfs>,
    lines: &[String],
    scale: f32,
) {
    let styled: Vec<StyledMenuLine> = lines
        .iter()
        .map(|l| StyledMenuLine {
            spans: vec![(MenuSpanColor::White, l.clone())],
            right: None,
            right_spans: Vec::new(),
        })
        .collect();
    draw_styled_text_menu_vgui(ctx, runtime, vfs, &styled, scale);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_escapes_and_lines() {
        let lines = menu_lines("\\yBuy\n\n\\w1. \\rAK-47\\R$2500", None);
        assert_eq!(lines, ["Buy", "", "1. AK-47$2500"]);
    }

    #[test]
    fn the_key_mask_selects_digits() {
        let keys = 0b10_0000_0011;
        assert!(menu_key_enabled(keys, 1));
        assert!(menu_key_enabled(keys, 2));
        assert!(!menu_key_enabled(keys, 3));
        assert!(menu_key_enabled(keys, 0));
    }

    #[test]
    fn resolves_team_select_spect_tokens() {
        let mut loc = LocalizationTable::default();
        loc.insert_text(
            "\"Tokens\"\n{\n\"Cstrike_TitlesTXT_Team_Select_Spect\" \"Select a team\\n1. Terrorist Force\\n2. Counter-Terrorist Force\"\n}",
        );
        let styled = menu_styled_lines_with_titles("\\y#Team_Select_Spect", Some(&loc), None);
        assert_eq!(styled[0].spans[0].1, "Select a team");
        assert_eq!(styled[1].spans[0].1, "1. Terrorist Force");

        let nested_titles =
            TitlesTable::parse("Game_Commencing\n{\n#Cstrike_TitlesTXT_Game_Commencing\n}\n");
        loc.insert_text(
            "\"Tokens\"\n{\n\"Cstrike_TitlesTXT_Game_Commencing\" \"Game Commencing!\"\n}",
        );
        let lines = menu_lines_with_titles("#Game_Commencing", Some(&loc), Some(&nested_titles));
        assert_eq!(lines, ["Game Commencing!"]);
    }

    #[test]
    fn gap_175_parse_matches_retail_colour_state_machine() {
        // Colour starts white and persists into the next line; `\R` right text keeps the colour
        // active where it was written; unknown escapes swallow the backslash and the next char.
        let l = menu_styled_lines("plain\n\\dgrey\\R\\y$100\nnext \\xhi", None);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].spans, [(MenuSpanColor::White, "plain".to_string())]);
        assert_eq!(l[1].spans, [(MenuSpanColor::Grey, "grey".to_string())]);
        assert_eq!(
            l[1].right_spans,
            [(MenuSpanColor::Yellow, "$100".to_string())]
        );
        // colour persists to the following line (retail never resets it mid-draw)
        assert_eq!(
            l[2].spans,
            [
                (MenuSpanColor::Yellow, "next ".to_string()),
                (MenuSpanColor::Yellow, "hi".to_string())
            ]
        );
    }

    #[test]
    fn gap_175_disabled_row_price_is_grey_not_forced_yellow() {
        let l = menu_styled_lines("\\d3. Item\\R$500", None);
        assert_eq!(
            l[0].right_spans,
            [(MenuSpanColor::Grey, "$500".to_string())]
        );
        assert_eq!(
            MenuSpanColor::Grey.to_color32(),
            Color32::from_rgb(100, 100, 100)
        );
        assert_eq!(
            MenuSpanColor::Red.to_color32(),
            Color32::from_rgb(210, 24, 0)
        );
        assert_eq!(
            MenuSpanColor::Yellow.to_color32(),
            Color32::from_rgb(255, 210, 64)
        );
    }

    #[test]
    fn gap_175_layout_matches_chudmenu_draw() {
        // 3 newlines -> h = max(15,12) = 15; y0 = 600/2 - 15*(3/2+3) - 15/3 = 300 - 60 - 5.
        let l = menu_styled_lines("a\\wb\nc\\R$5\\y!\n\nd", None);
        let runs = retail_menu_layout(&l, 800, 600, 15, |t| t.chars().count() as f32 * 7.0);
        assert_eq!(runs[0].x, 20.0);
        assert_eq!(runs[0].y, 235.0);
        assert_eq!(runs[1].x, 20.0 + 7.0); // second span continues after the first
        // line 2: right runs stack leftwards from ScreenWidth/2, one row (h + 2) lower.
        let right: Vec<_> = runs.iter().filter(|r| r.right).collect();
        assert_eq!(right[0].text, "$5");
        assert_eq!(right[0].x, 400.0);
        assert_eq!(right[0].y, 235.0 + 17.0);
        assert_eq!(right[1].text, "!");
        assert_eq!(right[1].x, 400.0 - 14.0);
        // the empty line still consumes a row: "d" is two rows below line 2.
        let d = runs.iter().find(|r| r.text == "d").unwrap();
        assert_eq!(d.y, 235.0 + 17.0 * 3.0);
        // tiny fonts are floored at 12px lines
        let small = retail_menu_layout(&l, 800, 600, 8, |_| 1.0);
        assert_eq!(small[0].y, (300 - 12 * 4 - 4) as f32);
    }

    #[test]
    fn gap_175_segments_and_text_are_truncated_like_retail() {
        let long = "x".repeat(200);
        let l = menu_styled_lines(&long, None);
        assert_eq!(l[0].spans[0].1.chars().count(), 79);
        let big = format!("{}\n", "y".repeat(60)).repeat(20);
        let total: usize = menu_styled_lines(&big, None)
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|(_, t)| t.chars().count())
                    .sum::<usize>()
                    + 1
            })
            .sum();
        assert!(
            total <= 512 + 1,
            "menu text is capped at 511 chars: {total}"
        );
    }
}
