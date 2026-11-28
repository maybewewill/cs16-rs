use super::*;
use crate::ui::hud_extras::format_status_bar;
use crate::ui::vgui2::VguiRuntime;
use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_font::SchemeFontVariant;
use cs_clientcore::hud::{DeathNotice, HudState, PlayerScore};
use cs_vfs::{Vfs, VfsConfig};
use egui::{Color32, Pos2, Rect, Shape, Vec2};
use std::collections::{BTreeMap, HashSet};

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

fn collect_shape_rects_and_colors(
    shapes: &[egui::epaint::ClippedShape],
) -> Vec<(Rect, Option<Color32>, Option<String>)> {
    let mut out = Vec::new();
    // HUD text is hinted atlas glyph meshes (not egui text shapes); the painter records each run.
    for run in crate::ui::vgui2::fallback_text::take_painted() {
        out.push((run.rect, Some(run.color), Some(run.text)));
    }
    for clipped in shapes {
        match &clipped.shape {
            Shape::Text(t) => {
                let text = t.galley.text().to_string();
                let col = t
                    .galley
                    .job
                    .sections
                    .first()
                    .map(|s| s.format.color)
                    .or(Some(t.fallback_color));
                out.push((t.visual_bounding_rect(), col, Some(text)));
            }
            Shape::Mesh(m) => {
                let col = m.vertices.first().map(|v| v.color);
                out.push((m.calc_bounds(), col, None));
            }
            Shape::Vec(v) => {
                for sub in v {
                    match sub {
                        Shape::Text(t) => {
                            let text = t.galley.text().to_string();
                            let col = t
                                .galley
                                .job
                                .sections
                                .first()
                                .map(|s| s.format.color)
                                .or(Some(t.fallback_color));
                            out.push((t.visual_bounding_rect(), col, Some(text)));
                        }
                        Shape::Mesh(m) => {
                            let col = m.vertices.first().map(|v| v.color);
                            out.push((m.calc_bounds(), col, None));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out
}

#[test]
fn gap_180_target_id_team_colors_health_label_and_multiline_centerid() {
    let mut names = BTreeMap::new();
    names.insert(0u8, "AlphaT".to_string()); // slot 1
    names.insert(1u8, "BravoCT".to_string()); // slot 2
    names.insert(2u8, "VipCT".to_string()); // slot 3

    let mut base_state = HudState::default();
    base_state
        .status_text
        .insert(0, "1 %c1 %p2\n2 %h3: %i3%".to_string());
    base_state.players.insert(
        1,
        PlayerScore {
            team: "TERRORIST".to_string(),
            ..Default::default()
        },
    );
    base_state.players.insert(
        2,
        PlayerScore {
            team: "CT".to_string(),
            ..Default::default()
        },
    );
    base_state.players.insert(
        3,
        PlayerScore {
            team: "CT".to_string(),
            attrib: 4, // VIP bit
            ..Default::default()
        },
    );

    // 1. Terrorist aiming at a Terrorist Friend: StatusValue(1) = 1 (Friend), target slot = 1 (TERRORIST).
    //    Must return color_kind = 2 (Terrorist red), NOT 1 (CT blue)!
    //    Must use "Health" (not "HP") and preserve 2-line "\n" split.
    let mut t_friend = base_state.clone();
    t_friend.status_values.insert(1, 1); // Friend
    t_friend.status_values.insert(2, 1); // slot 1 = AlphaT (TERRORIST)
    t_friend.status_values.insert(3, 87);
    let (ck, text) = format_status_bar(&t_friend, &names, None)
        .expect("GAP-180: T friend status bar must format");
    assert_eq!(
        ck, 2,
        "GAP-180: Terrorist friend (StatusValue 1=Friend, team=TERRORIST) must use T color (2), not CT (1)"
    );
    assert!(
        text.contains("Friend AlphaT"),
        "GAP-180: expected 'Friend AlphaT', got {text:?}"
    );
    assert!(
        text.contains("Health: 87%") && !text.contains("HP"),
        "GAP-180: %h must resolve to 'Health' (not 'HP'), got {text:?}"
    );
    assert_eq!(
        text.lines().count(),
        2,
        "GAP-180: 2-line StatusText must preserve newline (not flatten), got {text:?}"
    );

    // 2. Terrorist aiming at a CT Enemy: StatusValue(1) = 2 (Enemy), target slot = 2 (CT).
    //    Must return color_kind = 1 (CT blue), NOT 2 (Terrorist red)!
    let mut t_enemy = base_state.clone();
    t_enemy.status_values.insert(1, 2); // Enemy
    t_enemy.status_values.insert(2, 2); // slot 2 = BravoCT (CT)
    t_enemy.status_values.insert(3, 100);
    let (ck_enemy, text_enemy) = format_status_bar(&t_enemy, &names, None)
        .expect("GAP-180: T aiming at CT enemy must format");
    assert_eq!(
        ck_enemy, 1,
        "GAP-180: CT enemy (StatusValue 1=Enemy, team=CT) must use CT color (1), not T (2)"
    );
    assert!(
        text_enemy.contains("Enemy BravoCT"),
        "GAP-180: expected 'Enemy BravoCT', got {text_enemy:?}"
    );

    // 3. Hostage (StatusValue 1 = 3) -> color_kind 3; VIP (attrib & 4) -> color_kind 4.
    let mut hostage_state = HudState::default();
    hostage_state
        .status_text
        .insert(0, "1 %c1\n2 %h2: %i2%".to_string());
    hostage_state.status_values.insert(1, 3);
    hostage_state.status_values.insert(2, 100);
    let (ck_h, text_h) = format_status_bar(&hostage_state, &names, None)
        .expect("GAP-180: hostage status bar must format");
    assert_eq!(ck_h, 3, "GAP-180: hostage must use color_kind 3");
    assert!(text_h.contains("Hostage") && text_h.contains("Health: 100%"));

    let mut vip_state = base_state.clone();
    vip_state.status_values.insert(1, 1);
    vip_state.status_values.insert(2, 3); // VipCT
    vip_state.status_values.insert(3, 100);
    let (ck_vip, _) =
        format_status_bar(&vip_state, &names, None).expect("GAP-180: VIP status bar must format");
    assert_eq!(ck_vip, 4, "GAP-180: VIP must use color_kind 4");

    // 4. LocalizationTable `#Cstrike_Status_Health` override.
    let mut loc = LocalizationTable::default();
    loc.insert_text(
        r#"
"lang"
{
    "Tokens"
    {
        "Cstrike_Status_Health" "Health"
        "Cstrike_Status_Friend" "Friend"
    }
}
"#,
    );
    let (_, loc_text) = format_status_bar(&t_friend, &names, Some(&loc)).unwrap();
    assert!(loc_text.contains("Health: 87%"));

    // 5. Real `draw_cs16_hud_with_extras` renders 2 separate lines at distinct Y coordinates
    //    for `hud_centerid = true` (centered below crosshair) and uses TEAM_T_COLOR for T friend.
    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
    let ctx = egui::Context::default();
    let _ = crate::ui::vgui2::fallback_text::take_painted();
    ctx.begin_pass(egui::RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    });
    let owned = HashSet::new();
    let hud_view = HudView {
        hud: &t_friend,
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
        eye: glam::Vec3::ZERO,
        yaw_deg: 0.0,
        underwater_tint: None,
    };
    let extras = HudExtrasContext {
        hud_centerid: true,
        hud_draw: true,
        ..HudExtrasContext::default()
    };
    draw_cs16_hud_with_extras(&ctx, None, &hud_view, &extras);
    let mut out = ctx.end_pass();
    out.textures_delta.clear();
    let painted = collect_shape_rects_and_colors(&out.shapes);
    let line1 = painted
        .iter()
        .find(|(_, col, txt)| txt.as_deref() == Some("Friend AlphaT") && *col == Some(TEAM_T_COLOR))
        .expect("GAP-180: line 1 'Friend AlphaT' must be painted in TEAM_T_COLOR");
    let line2 = painted
        .iter()
        .find(|(_, col, txt)| txt.as_deref() == Some("Health: 87%") && *col == Some(TEAM_T_COLOR))
        .expect("GAP-180: line 2 'Health: 87%' must be painted in TEAM_T_COLOR");
    assert!(
        line2.0.min.y > line1.0.min.y + 8.0,
        "GAP-180: hud_centerid=1 must stack 2 lines vertically (line1={:?}, line2={:?})",
        line1.0,
        line2.0
    );
    assert!(
        (line1.0.center().x - screen.center().x).abs() < 20.0,
        "GAP-180: hud_centerid=1 line 1 must be horizontally centered (rect={:?})",
        line1.0
    );
}

#[test]
fn gap_183_saytext_leading_x02_preserves_x01_x03_x04_green_tags() {
    let normal = Color32::from_rgb(255, 180, 30);
    let team = TEAM_CT_COLOR;
    let green = CHAT_GREEN_COLOR;

    // 1. Leading \x02 with \x04 green location tag and \x01 normal radio body.
    let radio = parse_saytext_spans(
        "\x02Alice \x04@ Bombsite A\x01 (RADIO): Fire in the hole!",
        normal,
        team,
        green,
    );
    assert_eq!(
        radio.len(),
        3,
        "GAP-183: leading \\x02 must not swallow \\x04/\\x01 tags"
    );
    assert_eq!(radio[0].text, "Alice ");
    assert_eq!(radio[0].color, team);
    assert_eq!(radio[1].text, "@ Bombsite A");
    assert_eq!(radio[1].color, green);
    assert_eq!(radio[2].text, " (RADIO): Fire in the hole!");
    assert_eq!(radio[2].color, normal);

    // 2. Leading \x02 + author delimiter (" :  ") + embedded \x04 green + \x03 team + \x01 normal.
    let chat = parse_saytext_spans(
        "\x02Bob :  \x01push \x04Bombsite B \x03now\x01!",
        normal,
        team,
        green,
    );
    assert!(
        chat.iter().any(|s| s.text == "Bob" && s.color == team),
        "GAP-183: author 'Bob' must get team color"
    );
    assert!(
        chat.iter()
            .any(|s| s.text == "Bombsite B " && s.color == green),
        "GAP-183: '\\x04Bombsite B ' must get green color"
    );
    assert!(
        chat.iter().any(|s| s.text == "now" && s.color == team),
        "GAP-183: '\\x03now' must get team color"
    );
    assert!(
        chat.iter().any(|s| s.text == "!" && s.color == normal),
        "GAP-183: '\\x01!' must restore normal color"
    );

    // 3. Leading \x02 with no colon delimiter still processes \x01, \x04, \x03 token-by-token.
    let no_delim = parse_saytext_spans("\x02Team\x01Msg\x04Loc\x03End", normal, team, green);
    assert_eq!(no_delim.len(), 4);
    assert_eq!(
        (no_delim[0].text.as_str(), no_delim[0].color),
        ("Team", team)
    );
    assert_eq!(
        (no_delim[1].text.as_str(), no_delim[1].color),
        ("Msg", normal)
    );
    assert_eq!(
        (no_delim[2].text.as_str(), no_delim[2].color),
        ("Loc", green)
    );
    assert_eq!(
        (no_delim[3].text.as_str(), no_delim[3].color),
        ("End", team)
    );
}

#[test]
fn gap_184_hud_chat_notify_killfeed_stride_no_overlap_at_1080p_1440p() {
    let vfs = open_retail_vfs();
    let mut runtime = VguiRuntime::new();
    if let Some(ref v) = vfs {
        runtime.load_scheme_fonts(v);
    } else {
        // Synthetic 24px EngineFont at >=1024p to exercise the EngineFont stride path even without retail.
        runtime.tracker_scheme.fonts.fonts.insert(
            "enginefont".to_string(),
            vec![SchemeFontVariant {
                name: "Tahoma".to_string(),
                tall: 24.0,
                weight: 600,
                ..Default::default()
            }],
        );
    }

    let mut names = BTreeMap::new();
    names.insert(0u8, "KillerA".to_string());
    names.insert(1u8, "VictimB".to_string());

    let mut state = HudState::default();
    state.players.insert(
        1,
        PlayerScore {
            team: "CT".to_string(),
            ..Default::default()
        },
    );
    state.players.insert(
        2,
        PlayerScore {
            team: "TERRORIST".to_string(),
            ..Default::default()
        },
    );

    let feed = vec![
        DeathNotice {
            killer: 1,
            victim: 2,
            headshot: false,
            weapon: "ak47".to_string(),
        },
        DeathNotice {
            killer: 1,
            victim: 2,
            headshot: true,
            weapon: "m4a1".to_string(),
        },
        DeathNotice {
            killer: 1,
            victim: 2,
            headshot: false,
            weapon: "awp".to_string(),
        },
    ];
    let notify = vec![
        "NotifyLineOne".to_string(),
        "NotifyLineTwo".to_string(),
        "NotifyLineThree".to_string(),
    ];
    let chat_entries = vec![
        HudChatEntry {
            text: "ChatLineOne".to_string(),
            team: Some("CT".to_string()),
        },
        HudChatEntry {
            text: "ChatLineTwo".to_string(),
            team: Some("TERRORIST".to_string()),
        },
        HudChatEntry {
            text: "ChatLineThree".to_string(),
            team: Some("CT".to_string()),
        },
    ];
    let death_times = [9.5, 9.6, 9.7];
    let chat_times = [9.5, 9.6, 9.7];
    let owned = HashSet::new();

    for (w, h) in [(1920.0f32, 1080.0f32), (2560.0f32, 1440.0f32)] {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(w, h));
        let ctx = egui::Context::default();
        let _ = crate::ui::vgui2::fallback_text::take_painted();
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        });
        let hud_view = HudView {
            hud: &state,
            now: 10.0,
            time_sec: 10.0,
            names: &names,
            owned: &owned,
            feed: &feed,
            chat: &[],
            notify: &notify,
            center: None,
            weapon_switch_timer: 0.0,
            alive: true,
            scoped: false,
            eye: glam::Vec3::ZERO,
            yaw_deg: 0.0,
            underwater_tint: None,
        };
        let extras = HudExtrasContext {
            hud_draw: true,
            hud_saytext_internal: true,
            chat_entries: Some(&chat_entries),
            death_times: Some(&death_times),
            chat_times: Some(&chat_times),
            ..HudExtrasContext::default()
        };
        draw_cs16_hud_with_runtime(&ctx, None, &hud_view, &extras, &mut runtime, vfs.as_ref());
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        let shapes = collect_shape_rects_and_colors(&out.shapes);

        // Group text/mesh rects by vertical bands for:
        // - Killfeed (top-right: x > w * 0.5, y < h * 0.35)
        // - Notify (top-left: x < w * 0.4, 100 <= y < h * 0.45)
        // - Chat (bottom-left: x < w * 0.4, y > h * 0.55)
        let cluster_rows = |rects: Vec<Rect>| -> Vec<(f32, f32)> {
            let mut sorted = rects;
            sorted.sort_by(|a, b| a.min.y.total_cmp(&b.min.y));
            let mut rows: Vec<(f32, f32)> = Vec::new();
            for r in sorted {
                if r.height() < 4.0 || r.width() < 4.0 {
                    continue;
                }
                if let Some(last) = rows.last_mut()
                    && (r.min.y - last.0).abs() < 6.0
                {
                    last.0 = last.0.min(r.min.y);
                    last.1 = last.1.max(r.max.y);
                    continue;
                }
                rows.push((r.min.y, r.max.y));
            }
            rows
        };

        let kf_rows = cluster_rows(
            shapes
                .iter()
                .filter(|(r, _, _)| r.min.x > w * 0.5 && r.min.y < h * 0.35)
                .map(|(r, _, _)| *r)
                .collect(),
        );
        assert!(
            kf_rows.len() >= 3,
            "GAP-184 ({w}x{h}): expected 3 killfeed rows, got {kf_rows:?}"
        );
        for pair in kf_rows.windows(2) {
            assert!(
                pair[1].0 >= pair[0].1 - 0.5,
                "GAP-184 ({w}x{h}): killfeed rows overlap: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }

        let notify_rows = cluster_rows(
            shapes
                .iter()
                .filter(|(r, _, _)| r.min.x < w * 0.4 && r.min.y >= 100.0 && r.max.y < h * 0.45)
                .map(|(r, _, _)| *r)
                .collect(),
        );
        assert!(
            notify_rows.len() >= 3,
            "GAP-184 ({w}x{h}): expected 3 notify rows, got {notify_rows:?}"
        );
        for pair in notify_rows.windows(2) {
            assert!(
                pair[1].0 >= pair[0].1 - 0.5,
                "GAP-184 ({w}x{h}): notify rows overlap: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }

        let chat_rows = cluster_rows(
            shapes
                .iter()
                .filter(|(r, _, _)| r.min.x < w * 0.4 && r.min.y > h * 0.55 && r.max.y < h - 40.0)
                .map(|(r, _, _)| *r)
                .collect(),
        );
        assert!(
            chat_rows.len() >= 3,
            "GAP-184 ({w}x{h}): expected 3 chat rows, got {chat_rows:?}"
        );
        for pair in chat_rows.windows(2) {
            assert!(
                pair[1].0 >= pair[0].1 - 0.5,
                "GAP-184 ({w}x{h}): chat rows overlap: {:?} vs {:?}",
                pair[0],
                pair[1]
            );
        }
    }
}
