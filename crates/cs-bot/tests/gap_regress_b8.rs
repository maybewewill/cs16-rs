//! Batch B8 / B8-fix behavioural regression tests for `cs-bot` audit gaps:
//! - GAP-093: ZBot ladder pathing (`LadderUp` mount + top dismount, `LadderDown` top mount + bottom dismount)
//! - GAP-097: ZBot hostage escort (gathers adjacent unfollowed hostages `< 360u`, capped at `<= 4` when `> 4` nearby)
//! - GAP-228: ZBot human radio order compliance (`FollowMe`, `CoverMe`, `HoldThisPosition`, `NeedBackup`, `SectorClear`, `ReportIn`),
//!   one-shot event deduplication, and `Affirmative` / `Negative` / `ReportingIn` replies.

use cs_assets::nav::{NAV_VERSION, NavArea, NavAttribute, NavDir, NavFile, NavLadder};
use cs_bot::combat::CombatInventory;
use cs_bot::nav_mesh::NavMesh;
use cs_bot::path::{PathAction, TraverseKind, find_path_simple};
use cs_bot::profile::{BotDifficulty, BotProfile, BotTeam, BotWeapon};
use cs_bot::tactics::{
    BotChatterMode, BotSettings, BotTacticalBrain, BotTacticalState, IncomingRadio, RadioMessage,
    SoundEvent, SoundKind, TacticalContext, TacticalHostage,
};
use glam::Vec3;

fn area_rect(id: u32, x0: f32, y0: f32, x1: f32, y1: f32, z: f32) -> NavArea {
    NavArea {
        id,
        attributes: NavAttribute::NONE,
        nw_corner: Vec3::new(x0, y0, z),
        se_corner: Vec3::new(x1, y1, z),
        ne_z: z,
        sw_z: z,
        connections: [Vec::new(), Vec::new(), Vec::new(), Vec::new()],
        hiding_spots: Vec::new(),
        approach_spots: Vec::new(),
        encounters: Vec::new(),
        place_id: 0,
        ladders_up: Vec::new(),
        ladders_down: Vec::new(),
    }
}

fn ladder_mesh() -> NavMesh {
    let mut a1 = area_rect(1, 0.0, 0.0, 100.0, 100.0, 0.0);
    a1.connections[NavDir::East.as_index()] = vec![2];
    let mut a2 = area_rect(2, 100.0, 0.0, 200.0, 100.0, 0.0);
    a2.connections[NavDir::West.as_index()] = vec![1];
    a2.ladders_up = vec![1];

    let mut a3 = area_rect(3, 200.0, 0.0, 300.0, 100.0, 160.0);
    a3.ladders_down = vec![1];

    let ladder = NavLadder {
        id: 1,
        top: Vec3::new(200.0, 50.0, 160.0),
        bottom: Vec3::new(190.0, 50.0, 0.0),
        width: 32.0,
        length: 160.0,
        dir: NavDir::West,
        top_forward_area_id: Some(3),
        top_left_area_id: None,
        top_right_area_id: None,
        top_behind_area_id: None,
        bottom_area_id: Some(2),
        is_dangling: false,
    };

    NavMesh::from_nav_file(NavFile {
        version: NAV_VERSION,
        bsp_size: 1,
        places: Vec::new(),
        areas: vec![a1, a2, a3],
        ladders: vec![ladder],
    })
}

fn base_ctx<'a>(
    profile: &'a BotProfile,
    settings: &'a BotSettings,
    team: BotTeam,
) -> TacticalContext<'a> {
    TacticalContext {
        self_id: 1,
        team,
        now: 20.0,
        round_elapsed: 20.0,
        dt: 0.01,
        pos: Vec3::new(0.0, 0.0, 0.0),
        eye: Vec3::new(0.0, 0.0, 64.0),
        vel: Vec3::ZERO,
        yaw_deg: 0.0,
        pitch_deg: 0.0,
        punch_angle_deg: Vec3::ZERO,
        fov_deg: 90,
        on_ground: true,
        is_crouching: false,
        health: 100.0,
        flash_alpha: 0.0,
        place_name: Some("BombsiteA"),
        inventory: CombatInventory {
            active_weapon: Some(BotWeapon::M4a1),
            primary: Some(BotWeapon::M4a1),
            secondary: Some(BotWeapon::Usp),
            primary_clip: 30,
            primary_reserve: 90,
            secondary_clip: 12,
            secondary_reserve: 100,
            has_knife: true,
            he_count: 0,
            flash_count: 0,
            smoke_count: 0,
            has_shield: false,
            shield_drawn: false,
        },
        profile,
        settings,
        enemy_candidates: &[],
        smokes: &[],
        sounds: &[],
        incoming_radio: &[],
        follow_leader_pos: None,
        follow_leader_dead: false,
        human_teammate_alive: true,
        human_near_objective: false,
        has_c4: false,
        has_defuser: false,
        in_bomb_zone: false,
        bomb_sites: &[],
        dropped_bomb_pos: None,
        planted_bomb_pos: None,
        bomb_time_remaining: None,
        active_defuser_id: None,
        defuse_remaining: None,
        hostages: &[],
        rescue_zones: &[],
        is_vip: false,
        vip_pos: None,
        vip_safety_zones: &[],
        cover_spots: &[],
        patrol_waypoints: &[],
        ground_pickups: &[],
        has_buyzones: true,
        can_buy: false,
        knife_only_arena: false,
        has_armor: true,
        has_helmet: true,
        rng_seed: 42,
    }
}

/// GAP-093: `TraverseKind::LadderUp` emits both a bottom mount `LadderTraverse { ascending: true }`
/// waypoint AND a top dismount `Walk` waypoint on the upper nav area.
#[test]
fn gap_093_ladder_up_pushes_mount_and_top_dismount_waypoints() {
    let mesh = ladder_mesh();
    let path = find_path_simple(
        &mesh,
        Vec3::new(20.0, 50.0, 0.0),
        Vec3::new(280.0, 50.0, 160.0),
    )
    .expect("upward ladder path must succeed");
    assert!(path.reached_goal);

    let mount_idx = path
        .waypoints
        .iter()
        .position(|w| {
            matches!(
                w.action,
                PathAction::LadderTraverse {
                    ladder_id: 1,
                    ascending: true,
                    ..
                }
            )
        })
        .expect("path must include ascending LadderTraverse mount waypoint");
    let mount = &path.waypoints[mount_idx];
    assert_eq!(mount.traverse, TraverseKind::LadderUp);
    assert!(
        mount.pos.z < 10.0,
        "ascending mount should be near ladder bottom, got {:?}",
        mount.pos
    );

    let dismount = path
        .waypoints
        .get(mount_idx + 1)
        .expect("LadderUp must push a top dismount waypoint immediately after mount");
    assert_eq!(dismount.action, PathAction::Walk);
    assert_eq!(dismount.traverse, TraverseKind::LadderUp);
    assert_eq!(dismount.area_id, 3);
    assert!(
        (dismount.pos.z - 160.0).abs() < 1.0,
        "top dismount waypoint must sit on the top ledge z=160, got {:?}",
        dismount.pos
    );
    assert!(
        dismount.pos.x >= 200.0 && dismount.pos.x <= 300.0,
        "top dismount waypoint must lie inside top area [200..300], got {:?}",
        dismount.pos
    );
}

/// GAP-093: `TraverseKind::LadderDown` symmetrically emits a top mount
/// `LadderTraverse { ascending: false }` waypoint AND a bottom dismount `Walk` waypoint.
#[test]
fn gap_093_ladder_down_pushes_top_mount_and_bottom_dismount_waypoints() {
    let mesh = ladder_mesh();
    let path = find_path_simple(
        &mesh,
        Vec3::new(280.0, 50.0, 160.0),
        Vec3::new(20.0, 50.0, 0.0),
    )
    .expect("downward ladder path must succeed");
    assert!(path.reached_goal);

    let mount_idx = path
        .waypoints
        .iter()
        .position(|w| {
            matches!(
                w.action,
                PathAction::LadderTraverse {
                    ladder_id: 1,
                    ascending: false,
                    ..
                }
            )
        })
        .expect("path must include descending LadderTraverse mount waypoint");
    let mount = &path.waypoints[mount_idx];
    assert_eq!(mount.traverse, TraverseKind::LadderDown);
    assert!(
        (mount.pos.z - 160.0).abs() < 1.0,
        "descending mount should be near ladder top z=160, got {:?}",
        mount.pos
    );

    let dismount = path
        .waypoints
        .get(mount_idx + 1)
        .expect("LadderDown must push a bottom dismount waypoint immediately after mount");
    assert_eq!(dismount.action, PathAction::Walk);
    assert_eq!(dismount.traverse, TraverseKind::LadderDown);
    assert_eq!(dismount.area_id, 2);
    assert!(
        dismount.pos.z.abs() < 1.0,
        "bottom dismount waypoint must sit on bottom area z=0, got {:?}",
        dismount.pos
    );
    assert!(
        dismount.pos.x >= 100.0 && dismount.pos.x <= 200.0,
        "bottom dismount waypoint must lie inside bottom area [100..200], got {:?}",
        dismount.pos
    );
}

/// GAP-097: CT tactical planner gathers adjacent unfollowed hostages (`< 360u`, up to 4)
/// instead of abandoning them, and escorts toward the rescue zone once gathered.
#[test]
fn gap_097_tactics_gathers_adjacent_unfollowed_hostages_before_escort() {
    let prof = BotProfile::fallback("Quinn", BotDifficulty::Hard);
    let settings = BotSettings::default();
    let mut brain = BotTacticalBrain::default();
    let rescue_zones = [Vec3::new(1000.0, 0.0, 0.0)];

    // Hostage 10 already follows bot 1; hostage 11 is 150u away (< 360u) and unfollowed.
    let h_gather = [
        TacticalHostage {
            id: 10,
            pos: Vec3::new(-30.0, 0.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 11,
            pos: Vec3::new(150.0, 0.0, 0.0),
            follower_id: None,
            rescued: false,
        },
    ];
    let mut ctx = base_ctx(&prof, &settings, BotTeam::CounterTerrorist);
    ctx.hostages = &h_gather;
    ctx.rescue_zones = &rescue_zones;

    let d1 = brain.step(&ctx);
    assert_eq!(d1.state, BotTacticalState::RescueHostage);
    assert_eq!(
        d1.move_goal,
        Some(h_gather[1].pos),
        "CT bot must detour to gather adjacent unfollowed hostage (< 360u) before marching off"
    );

    // Once bot is within 60u of the second hostage, it presses +use to recruit it.
    ctx.pos = Vec3::new(120.0, 0.0, 0.0);
    let d_use = brain.step(&ctx);
    assert!(
        d_use.use_key,
        "CT bot must press +use when within 60u of an unfollowed hostage"
    );

    // Once both hostages are following, bot escorts to the rescue zone.
    let h_both = [
        TacticalHostage {
            id: 10,
            pos: Vec3::new(90.0, 0.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 11,
            pos: Vec3::new(110.0, 0.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
    ];
    ctx.hostages = &h_both;
    let d2 = brain.step(&ctx);
    assert_eq!(d2.state, BotTacticalState::RescueHostage);
    assert_eq!(
        d2.move_goal,
        Some(rescue_zones[0]),
        "once nearby hostages are gathered, CT bot must escort to the rescue zone"
    );
}

/// GAP-097: CT tactical planner caps hostage gathering at `<= 4` even when `> 4` unfollowed
/// hostages are nearby (`< 360u` and even `< 60u`), escorting the 4 gathered hostages instead.
#[test]
fn gap_097_tactics_caps_hostage_gathering_at_four() {
    let prof = BotProfile::fallback("Quinn", BotDifficulty::Hard);
    let settings = BotSettings::default();
    let mut brain = BotTacticalBrain::default();
    let rescue_zones = [Vec3::new(1000.0, 0.0, 0.0)];

    // 1. With 3 hostages following and 2 unfollowed nearby (< 360u), bot MUST gather the 4th.
    let h_three_following = [
        TacticalHostage {
            id: 10,
            pos: Vec3::new(-20.0, -20.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 11,
            pos: Vec3::new(-20.0, 20.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 12,
            pos: Vec3::new(-40.0, 0.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 13,
            pos: Vec3::new(120.0, 0.0, 0.0),
            follower_id: None,
            rescued: false,
        },
        TacticalHostage {
            id: 14,
            pos: Vec3::new(160.0, 0.0, 0.0),
            follower_id: None,
            rescued: false,
        },
    ];
    let mut ctx = base_ctx(&prof, &settings, BotTeam::CounterTerrorist);
    ctx.hostages = &h_three_following;
    ctx.rescue_zones = &rescue_zones;

    let d_three = brain.step(&ctx);
    assert_eq!(d_three.state, BotTacticalState::RescueHostage);
    assert_eq!(
        d_three.move_goal,
        Some(h_three_following[3].pos),
        "with 3 hostages following (< 4), CT bot must still detour to gather the 4th nearby hostage"
    );

    // 2. With 4 hostages already following and a 5th unfollowed hostage right beside the bot
    //    (40u < 60u < 360u), bot MUST stop gathering and escort the 4 gathered hostages.
    let h_four_following = [
        TacticalHostage {
            id: 10,
            pos: Vec3::new(-20.0, -20.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 11,
            pos: Vec3::new(-20.0, 20.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 12,
            pos: Vec3::new(-40.0, -10.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 13,
            pos: Vec3::new(-40.0, 10.0, 0.0),
            follower_id: Some(1),
            rescued: false,
        },
        TacticalHostage {
            id: 14,
            pos: Vec3::new(40.0, 0.0, 0.0),
            follower_id: None,
            rescued: false,
        },
    ];
    ctx.now = 21.0;
    ctx.hostages = &h_four_following;
    let d_four = brain.step(&ctx);
    assert_eq!(d_four.state, BotTacticalState::RescueHostage);
    assert_eq!(
        d_four.move_goal,
        Some(rescue_zones[0]),
        "once 4 hostages are following, CT bot must cap gathering at 4 and escort to rescue zone"
    );
    assert!(
        !d_four.use_key,
        "at the 4-hostage gather cap, CT bot must NOT press +use on a 5th nearby hostage"
    );
}

/// GAP-228: Human radio orders (`FollowMe`, `HoldThisPosition`, `NeedBackup`, `SectorClear`,
/// `ReportIn`) wire cleanly to `follow_leader_id` / `HoldPosition` / `MoveTo` / noise clear,
/// deduplicate identical events one-shot, and emit `Affirmative` / `Negative` / `ReportingIn`.
#[test]
fn gap_228_tactics_human_radio_orders_dedup_and_replies() {
    let mut prof = BotProfile::fallback("Cooper", BotDifficulty::Hard);
    prof.teamwork = 0.9;
    let settings = BotSettings {
        bot_chatter: BotChatterMode::Normal,
        ..Default::default()
    };

    let mut brain = BotTacticalBrain::default();
    let human_pos = Vec3::new(200.0, 50.0, 0.0);

    // 1. FollowMe -> Follow state, follow_leader_id = Some(99), Affirmative reply.
    let follow_radio = [IncomingRadio {
        event_seq: 101,
        sender_id: 99,
        sender_team: BotTeam::CounterTerrorist,
        sender_pos: human_pos,
        sender_place: Some("Mid".to_string()),
        message: RadioMessage::FollowMe,
        time: 20.0,
        is_human: true,
    }];
    let mut ctx = base_ctx(&prof, &settings, BotTeam::CounterTerrorist);
    ctx.incoming_radio = &follow_radio;
    ctx.follow_leader_pos = Some(human_pos);
    let d_follow = brain.step(&ctx);
    assert_eq!(d_follow.state, BotTacticalState::Follow);
    assert_eq!(brain.follow_leader_id, Some(99));
    assert_eq!(
        d_follow.outgoing_radio.as_ref().map(|r| r.message),
        Some(RadioMessage::Affirmative),
        "FollowMe must reply Affirmative"
    );

    // 2. Re-delivering the exact same radio event_seq is deduplicated (no second reply).
    ctx.now = 20.1;
    let d_dedup = brain.step(&ctx);
    assert_eq!(d_dedup.state, BotTacticalState::Follow);
    assert!(
        d_dedup.outgoing_radio.is_none(),
        "duplicate radio event_seq must be deduplicated with zero spam replies"
    );

    // 3. ReportIn while actively following -> replies ReportingIn.
    let report_radio = [IncomingRadio {
        event_seq: 102,
        sender_id: 99,
        sender_team: BotTeam::CounterTerrorist,
        sender_pos: human_pos,
        sender_place: None,
        message: RadioMessage::ReportIn,
        time: 21.0,
        is_human: true,
    }];
    ctx.now = 21.0;
    ctx.incoming_radio = &report_radio;
    let d_report = brain.step(&ctx);
    assert_eq!(
        d_report.outgoing_radio.as_ref().map(|r| r.message),
        Some(RadioMessage::ReportingIn),
        "ReportIn while active must reply ReportingIn"
    );

    // 4. HoldThisPosition -> HoldPosition state, clears follow_leader_id, Affirmative reply.
    let hold_radio = [IncomingRadio {
        event_seq: 103,
        sender_id: 99,
        sender_team: BotTeam::CounterTerrorist,
        sender_pos: human_pos,
        sender_place: None,
        message: RadioMessage::HoldThisPosition,
        time: 22.0,
        is_human: true,
    }];
    ctx.now = 22.0;
    ctx.incoming_radio = &hold_radio;
    let d_hold = brain.step(&ctx);
    assert_eq!(d_hold.state, BotTacticalState::HoldPosition);
    assert_eq!(brain.follow_leader_id, None);
    assert_eq!(
        d_hold.outgoing_radio.as_ref().map(|r| r.message),
        Some(RadioMessage::Affirmative)
    );

    // 5. NeedBackup -> MoveTo toward sender_pos, Affirmative reply.
    let backup_pos = Vec3::new(450.0, -100.0, 0.0);
    let backup_radio = [IncomingRadio {
        event_seq: 104,
        sender_id: 99,
        sender_team: BotTeam::CounterTerrorist,
        sender_pos: backup_pos,
        sender_place: None,
        message: RadioMessage::NeedBackup,
        time: 23.0,
        is_human: true,
    }];
    ctx.now = 23.0;
    ctx.incoming_radio = &backup_radio;
    let d_backup = brain.step(&ctx);
    assert_eq!(d_backup.state, BotTacticalState::MoveTo);
    assert_eq!(d_backup.move_goal, Some(backup_pos));
    assert_eq!(
        d_backup.outgoing_radio.as_ref().map(|r| r.message),
        Some(RadioMessage::Affirmative)
    );

    // 6. SectorClear clears nearby noise investigation and transitions to Hunt.
    let mut noise_brain = BotTacticalBrain::default();
    let sound = [SoundEvent {
        source_id: Some(50),
        team: Some(BotTeam::Terrorist),
        pos: Vec3::new(220.0, 50.0, 0.0),
        kind: SoundKind::Footstep,
        radius: 750.0,
        time: 24.0,
    }];
    let mut ctx_sc = base_ctx(&prof, &settings, BotTeam::CounterTerrorist);
    ctx_sc.now = 24.0;
    ctx_sc.sounds = &sound;
    let d_inv = noise_brain.step(&ctx_sc);
    assert_eq!(d_inv.state, BotTacticalState::InvestigateNoise);
    let clear_radio = [IncomingRadio {
        event_seq: 105,
        sender_id: 99,
        sender_team: BotTeam::CounterTerrorist,
        sender_pos: Vec3::new(210.0, 50.0, 0.0),
        sender_place: None,
        message: RadioMessage::SectorClear,
        time: 24.2,
        is_human: true,
    }];
    ctx_sc.now = 24.2;
    ctx_sc.sounds = &[];
    ctx_sc.incoming_radio = &clear_radio;
    let d_clear = noise_brain.step(&ctx_sc);
    assert_ne!(
        d_clear.state,
        BotTacticalState::InvestigateNoise,
        "SectorClear near investigated noise must stop InvestigateNoise"
    );

    // 7. Negative reply when bot cannot comply (e.g. T carrying C4 receiving FollowMe).
    let mut c4_brain = BotTacticalBrain::default();
    let t_follow = [IncomingRadio {
        event_seq: 106,
        sender_id: 77,
        sender_team: BotTeam::Terrorist,
        sender_pos: human_pos,
        sender_place: None,
        message: RadioMessage::FollowMe,
        time: 25.0,
        is_human: true,
    }];
    let mut ctx_c4 = base_ctx(&prof, &settings, BotTeam::Terrorist);
    ctx_c4.now = 25.0;
    ctx_c4.has_c4 = true;
    ctx_c4.incoming_radio = &t_follow;
    let d_neg = c4_brain.step(&ctx_c4);
    assert_eq!(
        d_neg.outgoing_radio.as_ref().map(|r| r.message),
        Some(RadioMessage::Negative),
        "C4 carrier must decline FollowMe with Negative"
    );
    assert_eq!(c4_brain.follow_leader_id, None);

    // 8. CoverMe -> Follow state, follow_leader_id = Some(99), Affirmative reply.
    let mut cover_brain = BotTacticalBrain::default();
    let cover_radio = [IncomingRadio {
        event_seq: 107,
        sender_id: 99,
        sender_team: BotTeam::CounterTerrorist,
        sender_pos: human_pos,
        sender_place: None,
        message: RadioMessage::CoverMe,
        time: 26.0,
        is_human: true,
    }];
    let mut ctx_cov = base_ctx(&prof, &settings, BotTeam::CounterTerrorist);
    ctx_cov.now = 26.0;
    ctx_cov.incoming_radio = &cover_radio;
    ctx_cov.follow_leader_pos = Some(human_pos);
    let d_cov = cover_brain.step(&ctx_cov);
    assert_eq!(d_cov.state, BotTacticalState::Follow);
    assert_eq!(cover_brain.follow_leader_id, Some(99));
    assert_eq!(
        d_cov.outgoing_radio.as_ref().map(|r| r.message),
        Some(RadioMessage::Affirmative),
        "CoverMe must reply Affirmative"
    );
}
