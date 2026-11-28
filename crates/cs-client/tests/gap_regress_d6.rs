//! D6 behavioural regression tests (retail-asset gated: skipped, with a note, when the Steam
//! install is not discoverable; `CS16_REQUIRE_RETAIL=1` turns a missing install into a panic).

use std::collections::{BTreeMap, HashSet};

use cs_client::ui::hud::{
    HudExtrasContext, HudSprites, HudView, PickupHistoryEntry, PickupKind,
    draw_cs16_hud_with_extras,
};
use cs_clientcore::hud::HudState;
use cs_cvar::CVarRegistry;
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

fn open_retail_vfs() -> Option<Vfs> {
    if let Ok(vfs) = Vfs::discover(None, VfsConfig::default()) {
        return Some(vfs);
    }
    if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
        panic!("CS16_REQUIRE_RETAIL=1 set but Half-Life/cstrike retail assets were not found");
    }
    eprintln!("skipping retail check: Half-Life/cstrike retail assets not discovered");
    None
}

/// Shapes emitted by the HUD for `pickups` (after a warm-up pass so textures are loaded).
fn hud_shape_count(vfs: &Vfs, pickups: &[PickupHistoryEntry]) -> usize {
    let hud = HudState::default();
    let names = BTreeMap::new();
    let owned = HashSet::new();
    let ctx = egui::Context::default();
    let sprites = HudSprites::load(&ctx, vfs);
    let mut shapes = 0usize;
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::Vec2::new(1024.0, 768.0),
            )),
            ..Default::default()
        };
        ctx.begin_pass(input);
        let view = HudView {
            hud: &hud,
            now: 10.0,
            time_sec: 10.0,
            names: &names,
            owned: &owned,
            feed: &[],
            chat: &[],
            notify: &[],
            center: None,
            weapon_switch_timer: 0.0,
            alive: true,
            scoped: false,
            eye: Vec3::ZERO,
            yaw_deg: 0.0,
            underwater_tint: None,
        };
        let extras = HudExtrasContext {
            pickup_history: pickups,
            ..Default::default()
        };
        draw_cs16_hud_with_extras(&ctx, Some(&sprites), &view, &extras);
        let mut out = ctx.end_pass();
        shapes = out.shapes.len();
        out.textures_delta.clear();
    }
    shapes
}

fn ammo_entry(amount: u8) -> PickupHistoryEntry {
    PickupHistoryEntry {
        kind: PickupKind::Ammo { ammo_id: 4, amount },
        end_time: 14.0,
    }
}

#[test]
fn gap_187_ammo_pickup_count_is_drawn_with_hud_number_sprites() {
    let Some(vfs) = open_retail_vfs() else {
        return;
    };
    let none = hud_shape_count(&vfs, &[]);
    let one_digit = hud_shape_count(&vfs, &[ammo_entry(7)]);
    let three_digits = hud_shape_count(&vfs, &[ammo_entry(120)]);
    // Sprite digits are one image quad each: three digits add exactly two more shapes than one
    // digit (a text fallback would add the same single text shape for both).
    assert!(one_digit > none, "ammo card must draw something");
    assert_eq!(
        three_digits,
        one_digit + 2,
        "ammo count must be drawn as per-digit HUD number sprites"
    );
}

#[test]
fn gap_187_hud_drawhistory_time_is_a_registered_retail_cvar() {
    let cvars = CVarRegistry::new_with_defaults();
    assert_eq!(cvars.get_f32("hud_drawhistory_time"), 5.0);
}
