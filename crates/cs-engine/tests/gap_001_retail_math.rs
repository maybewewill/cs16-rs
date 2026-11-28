//! GAP-001: the hitboxes of the real player model against a direct, plain-arithmetic
//! re-implementation of the retail `mp.dll` bone setup (`Server_GetBlendingInterface`'s
//! `SV_StudioSetupBones` `0x10056910` with `0x10058530` (controllers), `0x10058960`
//! (rotations), `0x100587A0` (positions), `0x10058EA0` (the bones of one animation) and
//! `0x10058FC0` (the blend of two), and the engine's pre-step for a client). The oracle below
//! shares no code with the engine: it reads the animation bytes of the model through the
//! parsed tables and does everything in `f64`, frame 0 only (the one the gait sequence is read
//! at, and where the whole-frame fraction is 0).
//!
//! Needs the installed game (`CS16_REQUIRE_RETAIL=1` makes its absence a failure).

mod common;

use std::sync::Arc;

use common::Harness;
use cs_assets::mdl::StudioPoseData;
use cs_engine::consts::{FL_CLIENT, SOLID_SLIDEBOX};
use cs_engine::{EngineApi, PlayerStudioState};
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

const GIGN: &str = "models/player/gign/gign.mdl";

type Mat = [[f64; 4]; 3];

// ---- the oracle ------------------------------------------------------------------------------

fn angle_quaternion(a: [f64; 3]) -> [f64; 4] {
    let (sy, cy) = (a[2] * 0.5).sin_cos();
    let (sp, cp) = (a[1] * 0.5).sin_cos();
    let (sr, cr) = (a[0] * 0.5).sin_cos();
    [
        sr * cp * cy - cr * sp * sy,
        cr * sp * cy + sr * cp * sy,
        cr * cp * sy - sr * sp * cy,
        cr * cp * cy + sr * sp * sy,
    ]
}

fn quaternion_matrix(q: [f64; 4]) -> Mat {
    [
        [
            1.0 - 2.0 * q[1] * q[1] - 2.0 * q[2] * q[2],
            2.0 * q[0] * q[1] - 2.0 * q[3] * q[2],
            2.0 * q[0] * q[2] + 2.0 * q[3] * q[1],
            0.0,
        ],
        [
            2.0 * q[0] * q[1] + 2.0 * q[3] * q[2],
            1.0 - 2.0 * q[0] * q[0] - 2.0 * q[2] * q[2],
            2.0 * q[1] * q[2] - 2.0 * q[3] * q[0],
            0.0,
        ],
        [
            2.0 * q[0] * q[2] - 2.0 * q[3] * q[1],
            2.0 * q[1] * q[2] + 2.0 * q[3] * q[0],
            1.0 - 2.0 * q[0] * q[0] - 2.0 * q[1] * q[1],
            0.0,
        ],
    ]
}

/// Quake's `AngleMatrix`, angles `[pitch, yaw, roll]` in degrees.
fn angle_matrix(a: [f64; 3], origin: [f64; 3]) -> Mat {
    let (sp, cp) = a[0].to_radians().sin_cos();
    let (sy, cy) = a[1].to_radians().sin_cos();
    let (sr, cr) = a[2].to_radians().sin_cos();
    [
        [
            cp * cy,
            sr * sp * cy + cr * -sy,
            cr * sp * cy + -sr * -sy,
            origin[0],
        ],
        [
            cp * sy,
            sr * sp * sy + cr * cy,
            cr * sp * sy + -sr * cy,
            origin[1],
        ],
        [-sp, sr * cp, cr * cp, origin[2]],
    ]
}

fn concat(a: &Mat, b: &Mat) -> Mat {
    let mut o = [[0.0; 4]; 3];
    for r in 0..3 {
        for c in 0..3 {
            o[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
        o[r][3] = a[r][0] * b[0][3] + a[r][1] * b[1][3] + a[r][2] * b[2][3] + a[r][3];
    }
    o
}

fn slerp(p: [f64; 4], mut q: [f64; 4], t: f64) -> [f64; 4] {
    let (mut a, mut b) = (0.0, 0.0);
    for i in 0..4 {
        a += (p[i] - q[i]) * (p[i] - q[i]);
        b += (p[i] + q[i]) * (p[i] + q[i]);
    }
    if a > b {
        for v in &mut q {
            *v = -*v;
        }
    }
    let cosom = p[0] * q[0] + p[1] * q[1] + p[2] * q[2] + p[3] * q[3];
    let (sclp, sclq) = if 1.0 + cosom > 0.000001 {
        if 1.0 - cosom > 0.000001 {
            let omega = cosom.acos();
            let sinom = omega.sin();
            (((1.0 - t) * omega).sin() / sinom, (t * omega).sin() / sinom)
        } else {
            (1.0 - t, t)
        }
    } else {
        panic!("opposite quaternions: not met by the player model");
    };
    [
        sclp * p[0] + sclq * q[0],
        sclp * p[1] + sclq * q[1],
        sclp * p[2] + sclq * q[2],
        sclp * p[3] + sclq * q[3],
    ]
}

/// Controller adjustments `0x10058530`, every controller byte 127, mouth closed.
fn adjustments(m: &StudioPoseData) -> [f64; 8] {
    let mut adj = [0.0; 8];
    for (j, c) in m.controllers.iter().enumerate() {
        let byte = 127.0f64;
        let value = if c.index > 3 {
            f64::from(c.start)
        } else if c.kind & 0x8000 != 0 {
            byte * 1.40625 + f64::from(c.start)
        } else {
            let v = (byte / 255.0).clamp(0.0, 1.0);
            (1.0 - v) * f64::from(c.start) + v * f64::from(c.end)
        };
        match c.kind & 0x7FFF {
            1 | 2 | 4 => adj[j] = value,
            8 | 0x10 | 0x20 => adj[j] = value * std::f64::consts::PI / 180.0,
            _ => {}
        }
    }
    adj
}

/// The animated value of channel `chan` of `bone` at frame 0 (`0x10058960` and `0x100587A0`:
/// the value at frame 0, scaled, on top of the default, plus the controller).
fn channel(m: &StudioPoseData, base: usize, bone: usize, chan: usize, adj: &[f64; 8]) -> f64 {
    let b = &m.bones[bone];
    let (at, offsets) = m.anim_entry(base, bone).expect("animation entry");
    let mut v = f64::from(b.value[chan]);
    if offsets[chan] != 0 {
        let p = at + usize::from(offsets[chan]);
        let (valid, _total, _) = m.anim_value(p).expect("run header");
        // Frame 0: the first value of the run, or the last one of an empty one.
        let index = if valid > 0 { 1 } else { usize::from(valid) };
        let raw = m.anim_value(p + 2 * index).expect("run value").2;
        v += f64::from(raw) * f64::from(b.scale[chan]);
    }
    if b.bonecontroller[chan] != -1 {
        v += adj[b.bonecontroller[chan] as usize];
    }
    v
}

#[derive(Clone)]
struct Set {
    q: Vec<[f64; 4]>,
    pos: Vec<[f64; 3]>,
}

fn calc_set(m: &StudioPoseData, base: usize, adj: &[f64; 8]) -> Set {
    let n = m.bones.len();
    let mut set = Set {
        q: vec![[0.0; 4]; n],
        pos: vec![[0.0; 3]; n],
    };
    for b in 0..n {
        set.pos[b] = [
            channel(m, base, b, 0, adj),
            channel(m, base, b, 1, adj),
            channel(m, base, b, 2, adj),
        ];
        set.q[b] = angle_quaternion([
            channel(m, base, b, 3, adj),
            channel(m, base, b, 4, adj),
            channel(m, base, b, 5, adj),
        ]);
    }
    set
}

/// `0x10058FC0`: `a` blended towards `b` by `s` clamped to 0..=1.
fn blend(a: &mut Set, b: &Set, s: f64) {
    let s = if s >= 0.0 { s.min(1.0) } else { 0.0 };
    for i in 0..a.q.len() {
        a.q[i] = slerp(a.q[i], b.q[i], s);
        for c in 0..3 {
            a.pos[i][c] = a.pos[i][c] * (1.0 - s) + b.pos[i][c] * s;
        }
    }
}

/// `x` of the 3x3 grid (`0x10056910` lines for the four quadrants): the cell and the weight.
fn cell(v: f64) -> (usize, f64) {
    if v > 127.0 {
        (1, (v - 127.0 + v - 127.0) / 255.0)
    } else {
        (0, (v + v) / 255.0)
    }
}

struct Inputs {
    sequence: usize,
    blend: [f64; 2],
    gait_sequence: usize,
    gait_yaw: f64,
    pitch: f64,
    origin: [f64; 3],
}

/// The centre of every hitbox of the player in world space (the shield box 20 left out).
fn oracle(m: &StudioPoseData, i: &Inputs) -> Vec<[f64; 3]> {
    let adj = adjustments(m);
    let n = m.bones.len();
    let seq = &m.sequences[i.sequence];
    assert_eq!(seq.seqgroup, 0);
    assert_eq!(seq.numblends, 9, "the player sequences have nine blends");
    let stride = n * 12;

    // The nine blends: the four around the weights, along the columns then the rows.
    let (cx, wx) = cell(i.blend[0]);
    let (cy, wy) = cell(i.blend[1]);
    let first = cx + 3 * cy;
    let mut sets: Vec<Set> = [first, first + 1, first + 3, first + 4]
        .iter()
        .map(|k| calc_set(m, seq.animindex + k * stride, &adj))
        .collect();
    let (s1, s3) = (sets[1].clone(), sets[3].clone());
    blend(&mut sets[0], &s1, wx);
    blend(&mut sets[2], &s3, wx);
    let s2 = sets[2].clone();
    blend(&mut sets[0], &s2, wy);
    let mut pose = sets.swap_remove(0);

    // The lower body of the gait sequence (frame 0, its first blend).
    if i.sequence < 101 && i.sequence != 8 && i.sequence != 9 {
        let gait = &m.sequences[i.gait_sequence];
        let legs = calc_set(m, gait.animindex, &adj);
        let mut copy = true;
        for b in 0..n {
            let name = |k: usize| {
                let raw = m.bones[k].name;
                let end = raw.iter().position(|&c| c == 0).unwrap_or(32);
                String::from_utf8_lossy(&raw[..end]).into_owned()
            };
            if name(b) == "Bip01 Spine" {
                copy = false;
                continue;
            }
            let parent = m.bones[b].parent;
            if parent >= 0 && name(parent as usize) == "Bip01 Pelvis" {
                copy = true;
            }
            if copy {
                pose.q[b] = legs.q[b];
                pose.pos[b] = legs.pos[b];
            }
        }
    }

    // The engine's pre-step for a client (`R_StudioPlayerBlend`): the pitch goes into the
    // blend, what is left of it turns the whole model; the game gives the yaw.
    let (start, end) = (f64::from(seq.blendstart[0]), f64::from(seq.blendend[0]));
    let mut pitch = i.pitch;
    let b = (pitch * 3.0).trunc();
    if b < start {
        pitch -= start / 3.0;
    } else if b <= end {
        pitch = 0.0;
    } else {
        pitch -= end / 3.0;
    }
    let yaw = if i.gait_yaw < 0.0 {
        i.gait_yaw + 360.0
    } else {
        i.gait_yaw
    };
    let root = angle_matrix([-pitch, yaw, 0.0], i.origin);

    let mut world: Vec<Mat> = Vec::with_capacity(n);
    for b in 0..n {
        let mut local = quaternion_matrix(pose.q[b]);
        for c in 0..3 {
            local[c][3] = pose.pos[b][c];
        }
        let m = match m.bones[b].parent {
            p if p < 0 => concat(&root, &local),
            p => concat(&world[p as usize], &local),
        };
        world.push(m);
    }
    m.hitboxes
        .iter()
        .enumerate()
        .filter(|(k, _)| *k != 20)
        .map(|(_, h)| {
            let c = [
                f64::from(h.bbmin.x + h.bbmax.x) * 0.5,
                f64::from(h.bbmin.y + h.bbmax.y) * 0.5,
                f64::from(h.bbmin.z + h.bbmax.z) * 0.5,
            ];
            let w = &world[h.bone];
            std::array::from_fn(|r| w[r][0] * c[0] + w[r][1] * c[1] + w[r][2] * c[2] + w[r][3])
        })
        .collect()
}

// ---- the engine side -------------------------------------------------------------------------

fn retail() -> Option<(Vec<u8>, StudioPoseData)> {
    let found = Vfs::discover(None, VfsConfig::default())
        .ok()
        .and_then(|vfs| vfs.read_bytes(GIGN).ok());
    let Some(bytes) = found else {
        assert!(
            std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
            "CS16_REQUIRE_RETAIL=1 but the installed game was not found"
        );
        eprintln!("SKIPPED: the installed game was not found (set CS16_GAMEDIR)");
        return None;
    };
    let model = StudioPoseData::parse(&bytes).expect("the model parses");
    Some((bytes, model))
}

fn label(m: &StudioPoseData, wanted: &str) -> usize {
    m.sequences
        .iter()
        .position(|s| s.label.eq_ignore_ascii_case(wanted))
        .unwrap_or_else(|| panic!("the player model has no sequence {wanted}"))
}

/// What the engine poses for the player of these inputs: the centres of its hitboxes.
fn engine(h: &mut Harness, i: &Inputs) -> Vec<[f64; 3]> {
    let (sequence, gait, blend, yaw, pitch, origin) = (
        i.sequence as u16,
        i.gait_sequence as i32,
        i.blend,
        i.gait_yaw as f32,
        i.pitch as f32,
        i.origin,
    );
    let out = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = std::rc::Rc::clone(&out);
    h.server.game_mut().act(move |eng: &mut EngineApi<'_>| {
        let id = eng.create_entity("test_studio").expect("free edict");
        assert!(eng.set_model(id, "models/test.mdl"));
        {
            let v = eng.ent_mut(id).unwrap();
            v.solid = SOLID_SLIDEBOX;
            v.flags = FL_CLIENT;
            v.sequence = sequence;
            v.frame = 0.0;
            v.angles = Vec3::new(pitch, 0.0, 0.0);
            v.gamestate = 1;
            v.studio_state = PlayerStudioState {
                blend_x: blend[0] as f32,
                blend_y: blend[1] as f32,
                gait_sequence: gait,
                gait_yaw: yaw,
            };
        }
        eng.set_size(
            id,
            Vec3::new(-16.0, -16.0, -36.0),
            Vec3::new(16.0, 16.0, 36.0),
        );
        eng.set_origin(
            id,
            Vec3::new(origin[0] as f32, origin[1] as f32, origin[2] as f32),
        );
        let boxes = eng.studio_hitbox_boxes(id).expect("posed");
        *sink.borrow_mut() = boxes
            .iter()
            .map(|(_, c)| {
                let s: Vec3 = c.iter().copied().sum();
                let s = s / 8.0;
                [f64::from(s.x), f64::from(s.y), f64::from(s.z)]
            })
            .collect();
        eng.remove_entity(id);
    });
    h.step(&mut [], 1);
    out.take()
}

fn check(h: &mut Harness, m: &StudioPoseData, i: &Inputs, what: &str) {
    let want = oracle(m, i);
    let got = engine(h, i);
    assert_eq!(got.len(), want.len(), "{what}: hitbox count");
    for (k, (g, w)) in got.iter().zip(&want).enumerate() {
        for c in 0..3 {
            assert!(
                (g[c] - w[c]).abs() <= 0.01,
                "{what}: hitbox {k} axis {c}: engine {} retail math {} ({g:?} / {w:?})",
                g[c],
                w[c]
            );
        }
    }
}

/// What, sequence, blend x/y, gait sequence, gait yaw, view pitch.
type Case = (&'static str, usize, [f64; 2], usize, f64, f64);

#[test]
fn gap_001_player_hitboxes_equal_the_retail_math_to_a_hundredth() {
    let Some((bytes, m)) = retail() else {
        return;
    };
    let mut h = Harness::new(2);
    h.server
        .set_model_loader(Arc::new(move |_name| Some(bytes.clone())));
    let aim = label(&m, "ref_aim_knife");
    let crouch_aim = label(&m, "crouch_aim_knife");
    let (idle, run, crouch_idle) = (
        label(&m, "idle1"),
        label(&m, "run"),
        label(&m, "crouch_idle"),
    );
    let origin = [100.0, -40.0, 30.0];
    let cases: &[Case] = &[
        // (what, sequence, blend x/y, gait sequence, gait yaw, view pitch)
        ("pitch 0, legs idle", aim, [128.0, 127.0], idle, 0.0, 0.0),
        ("pitch +45", aim, [128.0, 0.0], idle, 0.0, 45.0),
        ("pitch -45", aim, [128.0, 255.0], idle, 0.0, -45.0),
        ("yaw blend left", aim, [10.0, 127.0], run, 0.0, 0.0),
        ("yaw blend right", aim, [250.0, 60.0], run, 0.0, 10.0),
        ("quadrant x>127 y>127", aim, [200.0, 200.0], run, 0.0, -20.0),
        ("quadrant x<127 y>127", aim, [60.0, 220.0], idle, 0.0, -30.0),
        ("gait yaw 37", aim, [128.0, 127.0], run, 37.0, 0.0),
        ("gait yaw -50", aim, [90.0, 170.0], run, -50.0, 15.0),
        (
            "gait yaw 170 and pitch",
            aim,
            [128.0, 30.0],
            idle,
            170.0,
            40.0,
        ),
        ("crouch", crouch_aim, [128.0, 127.0], crouch_idle, 0.0, 0.0),
        (
            "crouch, yawed, aiming down",
            crouch_aim,
            [180.0, 230.0],
            crouch_idle,
            65.0,
            -35.0,
        ),
    ];
    for &(what, sequence, blend, gait_sequence, gait_yaw, pitch) in cases {
        check(
            &mut h,
            &m,
            &Inputs {
                sequence,
                blend,
                gait_sequence,
                gait_yaw,
                pitch,
                origin,
            },
            what,
        );
    }
}

/// The gait sequence matters (the retail copies the legs from it) and so does the yaw: two
/// different values give different poses by more than the tolerance, so the test above can
/// tell them apart.
#[test]
fn gap_001_the_retail_math_tells_the_gait_and_the_yaw_apart() {
    let Some((_, m)) = retail() else {
        return;
    };
    let aim = label(&m, "ref_aim_knife");
    let base = Inputs {
        sequence: aim,
        blend: [128.0, 127.0],
        gait_sequence: label(&m, "idle1"),
        gait_yaw: 0.0,
        pitch: 0.0,
        origin: [0.0; 3],
    };
    let a = oracle(&m, &base);
    let spread = |b: &[[f64; 3]]| {
        a.iter()
            .zip(b)
            .map(|(p, q)| {
                ((p[0] - q[0]).powi(2) + (p[1] - q[1]).powi(2) + (p[2] - q[2]).powi(2)).sqrt()
            })
            .fold(0.0, f64::max)
    };
    let run = oracle(
        &m,
        &Inputs {
            gait_sequence: label(&m, "run"),
            ..base_clone(&base)
        },
    );
    let yawed = oracle(
        &m,
        &Inputs {
            gait_yaw: 30.0,
            ..base_clone(&base)
        },
    );
    assert!(
        spread(&run) > 0.5,
        "legs of another gait differ: {}",
        spread(&run)
    );
    assert!(
        spread(&yawed) > 5.0,
        "a turned model differs: {}",
        spread(&yawed)
    );
}

fn base_clone(i: &Inputs) -> Inputs {
    Inputs {
        sequence: i.sequence,
        blend: i.blend,
        gait_sequence: i.gait_sequence,
        gait_yaw: i.gait_yaw,
        pitch: i.pitch,
        origin: i.origin,
    }
}
