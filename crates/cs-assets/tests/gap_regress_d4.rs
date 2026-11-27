use cs_assets::scheme::{ClassResPanel, LocalizationTable};
use cs_assets::vgui_font::{
    RasterizeOptions, SchemeFontVariant, VguiTrueTypeFont, resolve_font_bytes,
};
use cs_vfs::{Vfs, VfsConfig};

fn open_retail_vfs() -> Option<Vfs> {
    if let Ok(vfs) = Vfs::discover(None, VfsConfig::default()) {
        return Some(vfs);
    }
    if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
        panic!(
            "CS16_REQUIRE_RETAIL=1 set but Half-Life/cstrike retail assets could not be discovered"
        );
    }
    eprintln!("skipping retail check: Half-Life/cstrike retail assets not discovered");
    None
}

#[test]
fn gap_161_skrifa_bytecode_hinted_mono_and_smooth_rasterization() {
    let vfs = open_retail_vfs();
    let variant = SchemeFontVariant {
        name: "Tahoma".to_string(),
        tall: 16.0,
        weight: 400,
        antialias: false,
        ..Default::default()
    };
    let Ok((bytes, _src)) = resolve_font_bytes(vfs.as_ref(), &variant, &[]) else {
        if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
            panic!("CS16_REQUIRE_RETAIL=1 set but Tahoma font could not be resolved");
        }
        eprintln!("skipping GAP-161 rasterizer check: Tahoma OS/VFS font unavailable");
        return;
    };

    let font = VguiTrueTypeFont::from_bytes(bytes).expect("parse Tahoma TTF");

    // 1. Non-AA mode uses skrifa bytecode-hinted Mono rasterization:
    //    binary 0/255 alpha only (no intermediate AA greys).
    let mono_opts = RasterizeOptions {
        tall: 16.0,
        antialias: false,
        ..Default::default()
    };
    let mono_a = font
        .rasterize_glyph_rgba('A', &mono_opts)
        .expect("rasterize mono 'A'");
    assert!(mono_a.width > 0 && mono_a.height > 0);
    assert!(
        mono_a
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 0 || px[3] == 255),
        "GAP-161: non-AA rasterize_glyph_rgba must output crisp binary 0/255 alpha"
    );
    assert_eq!(
        font.advance_i32_for_opts('A', &mono_opts),
        mono_a.advance_x,
        "GAP-161: advance_i32_for_opts must stay synced with rasterize_glyph_rgba"
    );

    // 2. Small non-AA thin stems must never drop out (unhinted ab_glyph threshold failed here).
    for tall in [11.0f32, 12.0, 13.0, 14.0, 16.0] {
        let opts = RasterizeOptions {
            tall,
            antialias: false,
            ..Default::default()
        };
        for ch in ['i', 'l', 'I', '1'] {
            let g = font
                .rasterize_glyph_rgba(ch, &opts)
                .unwrap_or_else(|| panic!("rasterize '{ch}' at {tall}px"));
            let lit = g
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] == 255)
                .count();
            assert!(
                lit >= 4,
                "GAP-161: thin stem '{ch}' at {tall}px non-AA dropped out ({lit} lit pixels)"
            );
            // Every row of 'I' and 'l' (continuous vertical stem) must have at least one lit pixel.
            if matches!(ch, 'I' | 'l') {
                for row in 0..g.height as usize {
                    let row_lit = (0..g.width as usize)
                        .any(|col| g.rgba[(row * g.width as usize + col) * 4 + 3] == 255);
                    assert!(
                        row_lit,
                        "GAP-161: '{ch}' at {tall}px non-AA has a broken stem gap on row {row}/{}",
                        g.height
                    );
                }
            }
        }
    }

    // 3. Smooth AA mode produces intermediate alpha coverage values (0 < a < 255).
    let smooth_opts = RasterizeOptions {
        tall: 16.0,
        antialias: true,
        ..Default::default()
    };
    let smooth_o = font
        .rasterize_glyph_rgba('O', &smooth_opts)
        .expect("rasterize smooth 'O'");
    assert!(smooth_o.width > 0 && smooth_o.height > 0);
    let has_intermediate_alpha = smooth_o
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .any(|px| px[3] > 0 && px[3] < 255);
    assert!(
        has_intermediate_alpha,
        "GAP-161: antialias=true must produce smooth intermediate alpha coverage"
    );
}

#[test]
fn gap_173_class_res_panel_preserves_class_name_and_infolabel() {
    let synthetic_urban_res = r##"
"classes/urban.res"
{
    "imageBG"
    {
        "ControlName"   "ImagePanel"
        "fieldName"     "imageBG"
        "xpos"          "0"
        "ypos"          "0"
        "wide"          "260"
        "tall"          "192"
    }
    "classimage"
    {
        "ControlName"   "ImagePanel"
        "fieldName"     "classimage"
        "xpos"          "2"
        "ypos"          "2"
        "wide"          "256"
        "tall"          "188"
        "image"         "gfx/vgui/urban"
    }
    "className"
    {
        "ControlName"   "Label"
        "fieldName"     "infolabel"
        "xpos"          "0"
        "ypos"          "204"
        "wide"          "260"
        "tall"          "24"
        "labelText"     "#Cstrike_Urban_Name"
        "brighttext"    "1"
    }
    "infolabel"
    {
        "ControlName"   "Label"
        "fieldName"     "infolabel"
        "xpos"          "0"
        "ypos"          "228"
        "wide"          "260"
        "tall"          "120"
        "labelText"     "#Cstrike_Urban_Label"
        "font"          "DefaultSmall"
    }
}
"##;
    let mut loc = LocalizationTable::default();
    loc.insert_text(
        r#"
"lang"
{
    "Tokens"
    {
        "Cstrike_Urban_Name"    "SEAL TEAM 6"
        "Cstrike_Urban_Label"   "ST-6 (to be known later as DEVGRU) was founded in 1980."
    }
}
"#,
    );

    let panel = ClassResPanel::parse(synthetic_urban_res, &loc);
    assert_eq!(
        panel.labels.len(),
        2,
        "GAP-173: ClassResPanel::parse must NOT deduplicate labels sharing (fieldName, xpos)"
    );
    assert_eq!(panel.labels[0].y, 204.0);
    assert_eq!(panel.labels[0].text, "SEAL TEAM 6");
    assert!(panel.labels[0].bright);
    assert_eq!(panel.labels[1].y, 228.0);
    assert_eq!(
        panel.labels[1].text,
        "ST-6 (to be known later as DEVGRU) was founded in 1980."
    );
    assert!(panel.labels[1].small_font);

    // Retail CT & T class preview panels via Vfs::discover.
    if let Some(vfs) = open_retail_vfs() {
        let retail_loc = LocalizationTable::load(&vfs);
        for class_name in [
            "urban", "gsg9", "sas", "gign", "terror", "leet", "arctic", "guerilla",
        ] {
            let retail_panel = ClassResPanel::load(&vfs, class_name, &retail_loc)
                .unwrap_or_else(|| panic!("GAP-173: retail classes/{class_name}.res missing"));
            assert!(
                retail_panel.labels.len() >= 2,
                "GAP-173: retail classes/{class_name}.res must preserve both className and infolabel (got {})",
                retail_panel.labels.len()
            );
            let distinct_y: std::collections::BTreeSet<i32> = retail_panel
                .labels
                .iter()
                .map(|l| l.y.round() as i32)
                .collect();
            assert!(
                distinct_y.len() >= 2,
                "GAP-173: retail classes/{class_name}.res labels must have distinct ypos values (got {distinct_y:?})"
            );
        }
    }
}
