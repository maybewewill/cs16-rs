//! Drawing for the `Train` speed indicator and the `BotProgress` bar, from retail Build 10210
//! `client.dll` (`CHudTrain::Draw` `0x10069a70`; `CCSProgressBar` constructor `0x100302d0`,
//! layout `0x10030d80`). The state and the wire decoding are `cs_clientcore::cz_hud`.

use cs_assets::scheme::VguiScheme;
use cs_assets::spr::{GoldSrcSprite, SpriteTexFormat};
use cs_assets::vgui_res::{VguiControlSpec, VguiResDocument};
use cs_clientcore::cz_hud::{
    BOT_PROGRESS_MAX, BotProgress, TRAIN_COLOR, train_frame, train_position, train_sprite_path,
    train_sprite_resolution,
};
use cs_vfs::Vfs;
use egui::{Color32, Pos2, Rect, Stroke, StrokeKind, TextureHandle, Vec2};

/// `resource/UI/CSProgressBar.res`, the layout `CCSProgressBar` loads.
pub const BOT_PROGRESS_RES: &str = "resource/UI/CSProgressBar.res";

/// One resolution tier of the train sprite: its frames as additive luminance textures.
pub struct TrainSprite {
    pub resolution: u32,
    pub frames: Vec<(TextureHandle, [f32; 2])>,
}

/// Load `sprites/320_train.spr` and `sprites/640_train.spr` (what `sprites/%d_train.spr` selects).
pub fn load_train_sprites(ctx: &egui::Context, vfs: &Vfs) -> Vec<TrainSprite> {
    let mut out = Vec::new();
    for resolution in [320u32, 640] {
        let path = train_sprite_path(resolution);
        let Ok(spr) = GoldSrcSprite::load(vfs, &path) else {
            continue;
        };
        let mut frames = Vec::with_capacity(spr.frames.len());
        for (idx, frame) in spr.frames.iter().enumerate() {
            // HUD sprites are additive luminance maps (see `HudSprites::load`).
            let mut rgba = Vec::with_capacity(frame.rgba.len());
            for px in frame.rgba.as_chunks::<4>().0 {
                let lum = match spr.tex_format {
                    SpriteTexFormat::IndexAlpha => px[3],
                    _ => px[0].max(px[1]).max(px[2]),
                };
                rgba.extend_from_slice(&[lum, lum, lum, 255]);
            }
            let img = egui::ColorImage::from_rgba_premultiplied(
                [frame.width as usize, frame.height as usize],
                &rgba,
            );
            let handle = ctx.load_texture(
                format!("cs16_hud_train_{resolution}_{idx}"),
                img,
                egui::TextureOptions::NEAREST,
            );
            frames.push((handle, [frame.width as f32, frame.height as f32]));
        }
        out.push(TrainSprite { resolution, frames });
    }
    out
}

/// Where and which frame `CHudTrain::Draw` paints: `None` when the indicator is off or the sprite
/// has no such frame. Sizes are the sprite's pixel size; `font_height` is the HUD number height.
pub fn train_draw_plan(
    screen: Rect,
    train_pos: u8,
    sprite_size: Vec2,
    frame_count: usize,
    font_height: f32,
) -> Option<(usize, Pos2)> {
    let frame = train_frame(train_pos)?;
    if frame >= frame_count {
        return None;
    }
    let (x, y) = train_position(
        screen.width() as i32,
        screen.height() as i32,
        sprite_size.x as i32,
        sprite_size.y as i32,
        font_height as i32,
    );
    Some((
        frame,
        Pos2::new(screen.left() + x as f32, screen.top() + y as f32),
    ))
}

/// Draw the train indicator (`SPR_DrawAdditive`, colour `255 160 0`).
pub fn draw_train(
    painter: &egui::Painter,
    sprites: &[TrainSprite],
    screen: Rect,
    train_pos: u8,
    font_height: f32,
) {
    let res = train_sprite_resolution(screen.width() as u32);
    let Some(set) = sprites.iter().find(|s| s.resolution == res) else {
        return;
    };
    let Some(first) = set.frames.first() else {
        return;
    };
    let size = Vec2::new(first.1[0], first.1[1]);
    let Some((frame, pos)) =
        train_draw_plan(screen, train_pos, size, set.frames.len(), font_height)
    else {
        return;
    };
    let (tex, [w, h]) = &set.frames[frame];
    let [r, g, b] = TRAIN_COLOR;
    painter.image(
        tex.id(),
        Rect::from_min_size(pos, Vec2::new(*w, *h)),
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::from_rgb_additive(r, g, b),
    );
}

/// The `.res` layout and scheme colours of the bot progress bar.
pub struct BotProgressAssets {
    pub doc: VguiResDocument,
    pub selection_bg: Color32,
    pub border_bright: Color32,
    pub border_dark: Color32,
}

/// Load the bar's layout and colours. `None` when `CSProgressBar.res` is not in the VFS: the
/// layout lives only in that file, so there is nothing to draw without it.
pub fn load_bot_progress_assets(vfs: &Vfs) -> Option<BotProgressAssets> {
    let doc = VguiResDocument::load_from_vfs(vfs, BOT_PROGRESS_RES)?;
    let scheme = VguiScheme::load_client(vfs);
    let color = |name: &str, fallback: [u8; 4]| {
        let c = scheme.colors.get(name).copied().unwrap_or(fallback);
        Color32::from_rgba_unmultiplied(c[0], c[1], c[2], c[3])
    };
    Some(BotProgressAssets {
        doc,
        selection_bg: color("SelectionBG", [255, 176, 0, 100]),
        border_bright: color("BorderBright", [188, 112, 0, 128]),
        border_dark: color("BorderDark", [188, 112, 0, 128]),
    })
}

/// Resolved rectangles of the bar, in screen pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct BotProgressLayout {
    pub panel: Rect,
    pub title: Rect,
    pub text: Rect,
    pub border: Rect,
    /// The filled part of `ProgressBar` (`value * sizer_width / total`).
    pub bar: Rect,
}

fn child_rect(panel: Rect, spec: &VguiControlSpec) -> Rect {
    let x = spec.xpos.resolve_pos(0.0, panel.width(), 1.0);
    let y = spec.ypos.resolve_pos(0.0, panel.height(), 1.0);
    let w = spec.wide.resolve_size(x, panel.width(), 1.0);
    let h = spec.tall.resolve_size(y, panel.height(), 1.0);
    Rect::from_min_size(panel.min + Vec2::new(x, y), Vec2::new(w, h))
}

/// Lay the bar out: the panel is centred on the screen (`0x10030d80` re-centres it whenever it is
/// off-centre), the children sit at their `.res` positions and `ProgressBar` is
/// `value * ProgressBarSizer.wide / 100` pixels wide (integer maths, as retail).
pub fn bot_progress_layout(
    doc: &VguiResDocument,
    screen: Rect,
    percent: u8,
) -> Option<BotProgressLayout> {
    let root = doc.find("CSProgressBar").or_else(|| doc.controls.first())?;
    let size = Vec2::new(
        root.wide.resolve_size(0.0, screen.width(), 1.0),
        root.tall.resolve_size(0.0, screen.height(), 1.0),
    );
    let origin = Pos2::new(
        screen.center().x - (size.x as i32 / 2) as f32,
        screen.center().y - (size.y as i32 / 2) as f32,
    );
    let panel = Rect::from_min_size(origin, size);
    let title = child_rect(panel, doc.find("TitleLabel")?);
    let text = child_rect(panel, doc.find("TextLabel")?);
    let border = child_rect(panel, doc.find("ProgressBarBorder")?);
    let sizer = child_rect(panel, doc.find("ProgressBarSizer")?);
    let bar_full = child_rect(panel, doc.find("ProgressBar")?);
    let fill_w = (i32::from(percent) * sizer.width() as i32 / i32::from(BOT_PROGRESS_MAX)) as f32;
    let bar = Rect::from_min_size(bar_full.min, Vec2::new(fill_w, bar_full.height()));
    Some(BotProgressLayout {
        panel,
        title,
        text,
        border,
        bar,
    })
}

/// Paint the bar's boxes (`ProgressBarBorder` with the depressed border, `ProgressBar` filled with
/// `SelectionBG` and the raised border). The labels are drawn by the caller with the HUD font.
pub fn paint_bot_progress_boxes(
    painter: &egui::Painter,
    assets: &BotProgressAssets,
    layout: &BotProgressLayout,
) {
    painter.rect_stroke(
        layout.border,
        0.0,
        Stroke::new(1.0, assets.border_dark),
        StrokeKind::Inside,
    );
    if layout.bar.width() > 0.0 {
        painter.rect_filled(layout.bar, 0.0, assets.selection_bg);
        painter.rect_stroke(
            layout.bar,
            0.0,
            Stroke::new(1.0, assets.border_bright),
            StrokeKind::Inside,
        );
    }
}

/// What the bar shows for the state (`title`, `text`).
pub fn bot_progress_labels(bar: &BotProgress) -> (&str, &str) {
    (&bar.title, &bar.text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
"Resource/UI/CSProgressBar.res"
{
	"CSProgressBar"
	{
		"ControlName"	"Frame"
		"fieldName"	"CSProgressBar"
		"xpos"	"0"
		"ypos"	"0"
		"wide"	"300"
		"tall"	"100"
	}
	"TitleLabel"
	{
		"ControlName"	"Label"
		"fieldName"	"TitleLabel"
		"xpos"	"10"
		"ypos"	"8"
		"wide"	"280"
		"tall"	"20"
	}
	"TextLabel"
	{
		"ControlName"	"Label"
		"fieldName"	"TextLabel"
		"xpos"	"10"
		"ypos"	"30"
		"wide"	"280"
		"tall"	"20"
	}
	"ProgressBarBorder"
	{
		"ControlName"	"Panel"
		"fieldName"	"ProgressBarBorder"
		"xpos"	"9"
		"ypos"	"59"
		"wide"	"282"
		"tall"	"22"
	}
	"ProgressBar"
	{
		"ControlName"	"Panel"
		"fieldName"	"ProgressBar"
		"xpos"	"10"
		"ypos"	"60"
		"wide"	"0"
		"tall"	"20"
	}
	"ProgressBarSizer"
	{
		"ControlName"	"Panel"
		"fieldName"	"ProgressBarSizer"
		"xpos"	"10"
		"ypos"	"60"
		"wide"	"280"
		"tall"	"20"
	}
}
"#;

    #[test]
    fn gap_190_train_indicator_plan_matches_retail_geometry() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
        let size = Vec2::new(72.0, 72.0);
        assert_eq!(train_draw_plan(screen, 0, size, 5, 24.0), None);
        let (frame, pos) = train_draw_plan(screen, 4, size, 5, 24.0).unwrap();
        assert_eq!(frame, 3);
        assert_eq!(pos, Pos2::new(426.0 + 18.0, 720.0 - 24.0 - 72.0));
        // A gear beyond the sprite's frames draws nothing rather than a wrong frame.
        assert_eq!(train_draw_plan(screen, 9, size, 5, 24.0), None);
    }

    #[test]
    fn gap_190_bot_progress_layout_is_centred_and_scales_fill_by_sizer() {
        let doc = VguiResDocument::parse(BOT_PROGRESS_RES, FIXTURE);
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));
        let l = bot_progress_layout(&doc, screen, 50).expect("layout from fixture");
        assert_eq!(l.panel.min, Pos2::new(512.0 - 150.0, 384.0 - 50.0));
        assert_eq!(l.panel.size(), Vec2::new(300.0, 100.0));
        assert_eq!(l.title.min, l.panel.min + Vec2::new(10.0, 8.0));
        assert_eq!(l.border.size(), Vec2::new(282.0, 22.0));
        // 50 * 280 / 100 = 140 px of fill.
        assert_eq!(l.bar.width(), 140.0);
        assert_eq!(l.bar.min, l.panel.min + Vec2::new(10.0, 60.0));
        assert_eq!(
            bot_progress_layout(&doc, screen, 0).unwrap().bar.width(),
            0.0
        );
        assert_eq!(
            bot_progress_layout(&doc, screen, 100).unwrap().bar.width(),
            280.0
        );
        // Without the file there is no layout to draw from.
        let empty = VguiResDocument::default();
        assert!(bot_progress_layout(&empty, screen, 50).is_none());
    }

    #[test]
    fn gap_190_bot_progress_labels_follow_state() {
        let bar = BotProgress {
            title: "Bots".into(),
            text: "3/4".into(),
            percent: 75,
        };
        assert_eq!(bot_progress_labels(&bar), ("Bots", "3/4"));
    }

    #[test]
    fn gap_190_draw_train_paints_one_additive_gear_frame_at_the_retail_position() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        });
        let frames: Vec<_> = (0..5)
            .map(|i| {
                let img = egui::ColorImage::filled([72, 72], Color32::WHITE);
                (
                    ctx.load_texture(format!("t{i}"), img, egui::TextureOptions::NEAREST),
                    [72.0, 72.0],
                )
            })
            .collect();
        let ids: Vec<_> = frames.iter().map(|f| f.0.id()).collect();
        let sprites = vec![TrainSprite {
            resolution: 640,
            frames,
        }];
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::unique("gap190_train"),
        ));
        draw_train(&painter, &sprites, screen, 0, 24.0);
        draw_train(&painter, &sprites, screen, 3, 24.0);
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        let meshes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Mesh(m) => Some(m.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(meshes.len(), 1, "gear 0 draws nothing, gear 3 one sprite");
        assert_eq!(
            meshes[0].texture_id, ids[2],
            "gear 3 draws frame index 2 (pos - 1)"
        );
        let r = meshes[0].vertices.iter().fold(Rect::NOTHING, |r, v| {
            r.union(Rect::from_min_max(v.pos, v.pos))
        });
        assert_eq!(r.min, Pos2::new(426.0 + 18.0, 720.0 - 24.0 - 72.0));
    }

    /// Retail check: the real `sprites/%d_train.spr` files carry the five gear frames and the
    /// draw plan places them. Skipped unless a retail install is configured; `CS16_REQUIRE_RETAIL=1`
    /// makes a missing install a failure.
    #[test]
    fn gap_190_retail_train_sprites_have_five_frames() {
        let require = std::env::var_os("CS16_REQUIRE_RETAIL").is_some_and(|v| v == "1");
        // `CS16_GAMEDIR` wins; otherwise fall back to Steam-library discovery so a machine with a
        // retail install is still checked. No install found: skip, or fail only when required.
        let explicit = std::env::var_os("CS16_GAMEDIR").map(std::path::PathBuf::from);
        let vfs = match Vfs::discover(explicit.as_deref(), cs_vfs::VfsConfig::default()) {
            Ok(vfs) if GoldSrcSprite::load(&vfs, &train_sprite_path(320)).is_ok() => vfs,
            other => {
                assert!(
                    !require,
                    "CS16_REQUIRE_RETAIL=1 but no retail install with train sprites found: {:?}",
                    other.err()
                );
                eprintln!("SKIPPED retail train sprite check: no retail install found");
                return;
            }
        };
        for res in [320u32, 640] {
            let spr = GoldSrcSprite::load(&vfs, &train_sprite_path(res)).expect("train sprite");
            assert_eq!(spr.frames.len(), 5, "{res}_train.spr gear frames");
        }
        let ctx = egui::Context::default();
        let sprites = load_train_sprites(&ctx, &vfs);
        assert_eq!(sprites.len(), 2);
    }
}
