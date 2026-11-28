//! GAP-111: an observer in `OBS_ROAMING` is predicted by `PM_SpectatorMove`, not walked.

mod predict_support;

use std::sync::Arc;

use cs_assets::bsp::Entity;
use cs_clientcore::frames::FrameEntity;
use cs_clientcore::{Frame, PlayerPose, PrecacheTables, PredictInputs, Predictor};
use cs_pm::collision::WorldCollision;
use cs_pm::pm::MoveVars;
use cs_proto48::delta::{GoldSrcClientData, GoldSrcEntityState};
use glam::Vec3;
use predict_support::*;

fn world() -> Arc<WorldCollision> {
    Arc::new(WorldCollision::from_bsp(&synthetic_bsp(
        Vec::<Entity>::new(),
    )))
}

fn frame(origin: Vec3, iuser1: i32, movetype: u8) -> Frame {
    Frame {
        sequence: 1,
        valid: true,
        time: 10.0,
        received_time: 10.0,
        entities: vec![FrameEntity {
            state: GoldSrcEntityState {
                number: 1,
                modelindex: 3,
                movetype,
                solid: 3,
                friction: 1.0,
                gravity: 1.0,
                mins: Vec3::new(-16.0, -16.0, -36.0),
                maxs: Vec3::new(16.0, 16.0, 36.0),
                ..GoldSrcEntityState::default()
            },
            is_new: false,
        }],
        clientdata: Some(GoldSrcClientData {
            origin,
            view_ofs: Vec3::new(0.0, 0.0, 17.0),
            maxspeed: 250.0,
            health: 100.0,
            flags: 1 << 9,
            iuser1,
            ..GoldSrcClientData::default()
        }),
        weapon_data: Default::default(),
    }
}

fn run(iuser1: i32, movetype: u8, pitch_cmd: f32) -> Vec3 {
    let mut precache = PrecacheTables::default();
    precache.add(&[]);
    let spawn = Vec3::new(0.0, 0.0, 400.0);
    let f = frame(spawn, iuser1, movetype);
    let mut p = Predictor::new();
    p.set_world(Some(world()));
    for seq in 1..=20u32 {
        p.set_now(f64::from(seq) * 0.01);
        let mut cmd = walk(10, IN_FORWARD, 250.0, 0.0, 0.0);
        cmd.viewangles = Vec3::new(pitch_cmd, 0.0, 0.0);
        p.push_cmd(cmd);
        p.packet_sent(seq, 1, None);
    }
    let poses: [PlayerPose; 0] = [];
    p.update(&PredictInputs {
        now: 0.2,
        incoming_acknowledged: 0,
        outgoing_sequence: 21,
        frame: Some(&f),
        playernum: 0,
        max_clients: 4,
        precache: &precache,
        movevars: MoveVars::default(),
        max_velocity: 2000.0,
        poses: &poses,
        entities: None,
        remote_is_local: false,
        intermission: false,
    });
    p.predicted_origin(20).expect("predicted")
}

#[test]
fn gap_111_obs_roaming_flies_along_the_view_with_no_gravity() {
    // Pitched down 45 degrees and holding forward: a roaming observer flies down and ahead.
    let roam = run(3, 8, 45.0);
    assert!(roam.x > 10.0, "moved ahead: {roam:?}");
    assert!(roam.z < 400.0 - 5.0, "followed the pitch down: {roam:?}");
    // The same commands with gravity applied (`iuser1 == 0`, `MOVETYPE_WALK`) fall straight
    // instead: the walking player does not follow the pitch at all.
    let walker = run(0, 3, 45.0);
    assert!(walker.z < 400.0, "gravity pulls the walker: {walker:?}");
    assert!(
        (roam.x - walker.x).abs() > 1.0 || (roam.z - walker.z).abs() > 1.0,
        "the roam is a different movement: {roam:?} vs {walker:?}"
    );
}

#[test]
fn gap_111_other_observer_modes_stay_on_the_target() {
    // `OBS_IN_EYE` (4): `PM_SpectatorMove` only copies the origin, the commands do not move it.
    let eye = run(4, 8, 0.0);
    assert!((eye - Vec3::new(0.0, 0.0, 400.0)).length() < 1.0, "{eye:?}");
}
