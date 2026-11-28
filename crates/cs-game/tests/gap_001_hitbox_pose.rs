//! GAP-001: the hitboxes of a real player model, posed by the engine from what the game's player
//! keeps (`m_flYaw`, `m_flPitch`, `m_iGaitsequence`, `m_flGaityaw`: the retail `mp.dll`'s
//! `Server_GetBlendingInterface`), against the independent pose of the renderer's own
//! implementation of the client's studio code (`StudioModel::evaluate_bones_full`, the 3x3 aim
//! grid and the `Bip01 Spine` split). The game under test is the real one: the pitch goes in as
//! the angles of the player, `PostThink`'s `StudioProcessGait` turns it into the blends.
//!
//! Needs the installed game; without it the tests return (and `CS16_REQUIRE_RETAIL=1` makes that
//! a failure).

mod common;

use std::sync::Arc;

use common::{Bench, discover, join, spawns};
use cs_assets::mdl::{BoneEvalParams, StudioModel};
use cs_engine::{EngineApi, GameDll};
use cs_game::CsGame;
use cs_proto48::delta::GoldSrcUserCmd;
use cs_vfs::Vfs;
use glam::Vec3;

const FL_DUCKING: u32 = 1 << 14;

/// The installed game, or `None` (a panic when `CS16_REQUIRE_RETAIL=1`).
fn retail() -> Option<Arc<Vfs>> {
    let found = discover().map(Arc::new);
    if found.is_none() {
        assert!(
            std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
            "CS16_REQUIRE_RETAIL=1 but the installed game was not found"
        );
        eprintln!("SKIPPED: the installed game was not found (set CS16_GAMEDIR)");
    }
    found
}

fn arena(vfs: &Arc<Vfs>) -> Bench {
    let map = cs_engine::ServerMap::stub_with_entities("test", spawns(4, 4));
    let mut b = Bench::with_userinfo(map, 2, &[]);
    let loader = Arc::clone(vfs);
    b.server
        .set_model_loader(Arc::new(move |name| loader.read_bytes(name).ok()));
    join(&mut b, 0, 2, 5);
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        game.end_freeze_period(eng);
    });
    b.step(3);
    b
}

/// The centre of every hitbox of the player in slot 0, in the model's frame (the player at the
/// origin and not turned), by the engine, after the game ran one command of the player with
/// view pitch `pitch` (ducking or not), plus what the game's pose state held.
struct Posed {
    centres: Vec<(i32, Vec3)>,
    sequence: usize,
    gait: usize,
    blending: [u8; 2],
    model: String,
    /// `gamestate` 1: no shield, so no shield hitbox in the engine's pose.
    no_shield: bool,
}

fn pose(b: &mut Bench, pitch: f32, ducking: bool) -> Posed {
    b.run(move |game, eng| {
        let id = eng.client_edict(0);
        {
            let v = eng.ent_mut(id).unwrap();
            if ducking {
                v.flags |= FL_DUCKING;
            } else {
                v.flags &= !FL_DUCKING;
            }
            v.angles = Vec3::new(pitch, 0.0, 0.0);
        }
        // The animation of the stance, then the end of the command (`PostThink`'s gait).
        game.set_animation(eng, 0, cs_game::weapons::core::PlayerAnim::Idle, 0);
        let v = eng.ent_mut(id).unwrap();
        v.angles = Vec3::new(pitch, 0.0, 0.0);
        game.post_usercmd(
            eng,
            0,
            &GoldSrcUserCmd {
                msec: 10,
                ..Default::default()
            },
        );
        let v = eng.ent(id).unwrap().clone();
        let origin = v.origin;
        let boxes = eng.studio_hitbox_boxes(id).expect("the player is posed");
        let centres = boxes
            .iter()
            .map(|(group, c)| {
                let sum: Vec3 = c.iter().copied().sum();
                (*group, sum / 8.0 - origin)
            })
            .collect();
        Posed {
            centres,
            sequence: usize::from(v.sequence),
            gait: usize::from(v.gaitsequence),
            blending: v.blending,
            model: v.model.clone(),
            no_shield: v.gamestate == 1,
        }
    })
}

/// The same hitbox centres by the renderer's pose of the client's code.
fn oracle(vfs: &Vfs, p: &Posed) -> Vec<(i32, Vec3)> {
    let model = StudioModel::load(vfs, &p.model).expect("the player model loads");
    let bones = model.evaluate_bones_full(&BoneEvalParams {
        sequence: p.sequence,
        frame: 0.0,
        blending: p.blending,
        gait: Some((p.gait, 0.0)),
        ..Default::default()
    });
    model
        .hitboxes
        .iter()
        .enumerate()
        .filter(|(i, _)| !(p.no_shield && *i == 20))
        .map(|(_, hb)| {
            let centre = (hb.bbmin + hb.bbmax) * 0.5;
            (hb.group, bones[hb.bone].transform_point3(centre))
        })
        .collect()
}

fn head(centres: &[(i32, Vec3)]) -> Vec3 {
    centres
        .iter()
        .find(|(g, _)| *g == 1)
        .expect("a head hitbox")
        .1
}

fn print(label: &str, p: &Posed, o: &[(i32, Vec3)]) {
    eprintln!(
        "{label}: seq {} gait {} blending {:?}: engine head {:?} oracle head {:?}",
        p.sequence,
        p.gait,
        p.blending,
        head(&p.centres),
        head(o)
    );
}

#[test]
fn gap_001_player_hitboxes_follow_pitch_and_crouch_like_the_clients_pose() {
    let Some(vfs) = retail() else {
        return;
    };
    let mut b = arena(&vfs);
    let mut heads = Vec::new();
    let mut feet = Vec::new();
    for (label, pitch, ducking) in [
        ("pitch 0", 0.0, false),
        ("pitch +45", 45.0, false),
        ("pitch -45", -45.0, false),
        ("crouch", 0.0, true),
    ] {
        let p = pose(&mut b, pitch, ducking);
        let o = oracle(&vfs, &p);
        print(label, &p, &o);
        assert_eq!(p.centres.len(), o.len(), "{label}: hitbox count");
        // The engine turns the whole model by what is left of the pitch and by the gait yaw
        // (`SV_StudioPlayerTracePose`, the game's `m_flGaityaw`), which the client's pose does
        // not: so the poses are compared by what a turn and a shift of the whole model leave
        // alone, the distances between the hitbox centres.
        let mut worst = 0.0f32;
        for i in 0..o.len() {
            assert_eq!(p.centres[i].0, o[i].0);
            for j in (i + 1)..o.len() {
                let engine = (p.centres[i].1 - p.centres[j].1).length();
                let client = (o[i].1 - o[j].1).length();
                worst = worst.max((engine - client).abs());
            }
        }
        eprintln!("{label}: worst distance error {worst}");
        assert!(
            worst < 3.0,
            "{label}: the engine pose and the client pose differ by {worst}"
        );
        heads.push(head(&p.centres));
        feet.push(p.centres.iter().map(|(_, c)| c.z).fold(f32::MAX, f32::min));
    }
    // Looking up and looking down pose the upper body differently, and the crouching pose has
    // the feet of the shorter hull, about 18 units higher.
    let d = |a: Vec3, b: Vec3| (a - b).length();
    assert!(d(heads[1], heads[2]) > 1.0, "up and down differ: {heads:?}");
    assert!(
        (14.0..=22.0).contains(&(feet[3] - feet[0])),
        "feet {} standing, {} crouching",
        feet[0],
        feet[3]
    );
}

#[test]
fn gap_001_the_games_player_state_is_what_the_engine_poses_with() {
    let Some(vfs) = retail() else {
        return;
    };
    let mut b = arena(&vfs);
    let (state, blending, gait) = b.run(|game, eng| {
        let id = eng.client_edict(0);
        let v = eng.ent_mut(id).unwrap();
        v.angles = Vec3::new(45.0, 0.0, 0.0);
        game.post_usercmd(
            eng,
            0,
            &GoldSrcUserCmd {
                msec: 10,
                ..Default::default()
            },
        );
        let v = eng.ent(id).unwrap();
        (v.studio_state, v.blending, v.gaitsequence)
    });
    // `m_flYaw` and `m_flPitch` are `blending[0]` and `blending[1]` before their truncation;
    // `m_iGaitsequence` is the gait the command ended with.
    assert!(
        (state.blend_x - f32::from(blending[0])).abs() < 1.0,
        "{state:?} {blending:?}"
    );
    assert_eq!(state.blend_y, f32::from(blending[1]));
    assert_eq!(state.gait_sequence, i32::from(gait));
}

#[allow(dead_code)]
fn _unused(_: &CsGame, _: &mut EngineApi<'_>) {}
