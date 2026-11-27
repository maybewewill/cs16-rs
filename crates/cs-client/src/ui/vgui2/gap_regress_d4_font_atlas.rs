use super::*;
use cs_assets::scheme::VguiScheme;
use cs_assets::vgui_font::{SchemeFontSet, SchemeFontVariant};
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
fn gap_161_tracker_non_yres_exact_tall_and_no_082_shrinkage() {
    let tahoma_16 = SchemeFontVariant {
        name: "Tahoma".to_string(),
        tall: 16.0,
        weight: 400,
        yres_min: None,
        yres_max: None,
        ..Default::default()
    };

    // 1. Non-yres TrackerScheme 16px Tahoma must stay at exact 16px at 1080p and 1440p
    //    (must NOT be blown up to 36px at 1080p or 48px at 1440p).
    assert_eq!(
        VguiFontAtlas::effective_tall("tracker", "Default", &tahoma_16, 1080, true),
        16.0,
        "GAP-161: TrackerScheme non-yres Default must stay 16px at 1080p"
    );
    assert_eq!(
        VguiFontAtlas::effective_tall("tracker", "Default", &tahoma_16, 1440, true),
        16.0,
        "GAP-161: TrackerScheme non-yres Default must stay 16px at 1440p"
    );
    assert_eq!(
        VguiFontAtlas::effective_tall("tracker", "DefaultBold", &tahoma_16, 1080, true),
        16.0,
        "GAP-161: TrackerScheme non-yres DefaultBold must stay 16px at 1080p"
    );

    // ClientScheme Title without yres still scales proportionally with screen_h / 480.
    assert_eq!(
        VguiFontAtlas::effective_tall("client", "Title", &tahoma_16, 1080, true),
        36.0,
        "GAP-161: ClientScheme Title must still scale proportionally at 1080p"
    );

    // 2. resolved_tall_for_scale must NOT apply 0.82x shrinkage.
    let mut set = SchemeFontSet::default();
    set.fonts
        .insert("default".to_string(), vec![tahoma_16.clone()]);
    assert_eq!(
        VguiFontAtlas::resolved_tall_for_scale(&set, "Default", 720, 1.0),
        16.0,
        "GAP-161: resolved_tall_for_scale at 1.0x must return 16.0 (no 0.82x shrinkage)"
    );
    assert_eq!(
        VguiFontAtlas::resolved_tall_for_scale(&set, "Default", 1080, 1.5),
        24.0,
        "GAP-161: resolved_tall_for_scale at 1.5x must return 24.0 (no 0.82x shrinkage)"
    );

    // 3. Retail TrackerScheme.res check: non-yres Default measured at 1080p stays ~16px tall,
    //    never blown up to 36px.
    if let Some(vfs) = open_retail_vfs() {
        let tracker = VguiScheme::load_tracker(&vfs);
        let variant = tracker
            .fonts
            .resolve("Default", 1080)
            .expect("retail TrackerScheme.res must define Default");
        let eff = VguiFontAtlas::effective_tall("tracker", "Default", variant, 1080, true);
        assert_eq!(
            eff, variant.tall,
            "GAP-161: retail TrackerScheme Default effective_tall at 1080p must equal variant.tall"
        );
        assert!(
            eff <= 20.0,
            "GAP-161: retail TrackerScheme Default at 1080p must not blow up to ~36px (got {eff})"
        );

        let ctx = egui::Context::default();
        let mut atlas = VguiFontAtlas::new();
        let sz_1080 = atlas.measure_text(
            &ctx,
            Some(&vfs),
            &tracker.fonts,
            "tracker",
            "Default",
            1080,
            "Options",
        );
        if sz_1080.y > 0.0 {
            assert!(
                sz_1080.y <= 22.0,
                "GAP-161: measured TrackerScheme Default line height at 1080p must stay ~16px, got {}",
                sz_1080.y
            );
        }
    }
}
