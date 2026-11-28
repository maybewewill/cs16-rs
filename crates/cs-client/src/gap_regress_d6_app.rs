//! D6 behavioural regression tests for `app.rs` seams:
//! - GAP-185: weapon selector confirm on any `+attack` key, cancel on `+attack2`.
//! - GAP-158: sequential `snapshot` file names and `hud_takesshots`.

use super::gap_regress_d4_app::{new_headless_demo_app, spawn_on_team};
use super::*;

fn open_pistol_selector(app: &mut Cs16App) {
    app.cvars.set("hud_fastswitch", "0");
    app.select_slot(2);
    assert_eq!(
        app.weapon_buckets.active_slot,
        Some(2),
        "slot2 press must open the selector with hud_fastswitch 0"
    );
}

#[test]
fn gap_185_any_attack_key_confirms_and_attack2_cancels_the_weapon_selector() {
    let mut app = new_headless_demo_app(320, 240);
    spawn_on_team(&mut app, "jointeam 2");

    // Enter is bound to `+attack` by default: it confirms (does not fire).
    open_pistol_selector(&mut app);
    assert_eq!(app.cvars.bind_for_key("enter"), Some("+attack"));
    assert!(app.handle_bound_key("enter", true, None));
    assert_eq!(app.weapon_buckets.active_slot, None, "Enter confirmed the selection");
    assert!(
        !app.input_state.active_actions.contains("attack"),
        "the confirming press must not also fire"
    );
    app.handle_bound_key("enter", false, None);

    // mouse2 (+attack2) cancels instead of zooming/secondary attacking.
    open_pistol_selector(&mut app);
    assert!(app.handle_bound_key("mouse2", true, None));
    assert_eq!(app.weapon_buckets.active_slot, None, "+attack2 cancelled the selector");
    assert!(!app.input_state.active_actions.contains("attack2"));
    app.handle_bound_key("mouse2", false, None);

    // With no selector open, +attack2 behaves normally.
    assert!(app.handle_bound_key("mouse2", true, None));
    assert!(app.input_state.active_actions.contains("attack2"));
    app.handle_bound_key("mouse2", false, None);
}

#[test]
fn gap_187_pickup_history_life_follows_hud_drawhistory_time() {
    let mut app = new_headless_demo_app(320, 240);
    app.cvars.set("hud_drawhistory_time", "2");
    app.session.with_hud_mut(|h| {
        h.ammo_pickups.push_back((4, 30));
        h.item_pickups.push_back("item_kevlar".to_string());
    });
    app.collect_hud_feeds(100.0);
    assert_eq!(app.feeds.pickups.len(), 2, "{:?}", app.feeds.pickups);
    for e in &app.feeds.pickups {
        assert_eq!(e.end_time, 102.0, "cards live hud_drawhistory_time seconds");
    }
    // Default retail value is 5 seconds.
    app.cvars.set("hud_drawhistory_time", "5");
    app.session.with_hud_mut(|h| h.ammo_pickups.push_back((7, 10)));
    app.collect_hud_feeds(200.0);
    let fresh = app
        .feeds
        .pickups
        .iter()
        .find(|e| matches!(e.kind, PickupKind::Ammo { ammo_id: 7, .. }))
        .expect("new ammo card");
    assert_eq!(fresh.end_time, 205.0);
    // 0 hides new cards immediately.
    app.cvars.set("hud_drawhistory_time", "0");
    app.session.with_hud_mut(|h| h.ammo_pickups.push_back((9, 1)));
    app.collect_hud_feeds(300.0);
    assert!(
        !app.feeds
            .pickups
            .iter()
            .any(|e| matches!(e.kind, PickupKind::Ammo { ammo_id: 9, .. })),
        "0 seconds: the card is never shown"
    );
}
