//! GAP-124: the server poses a model from the animations of its external `IDSQ` sequence groups
//! (`hostage01.mdl` .. `hostage08.mdl`, `scientist01.mdl` ..), as `R_GetAnim` does, instead of
//! giving up and tracing the model as a box.
//!
//! The synthetic model keeps its only sequence in group 1. The animation (a quarter turn about
//! z) exists only in the group file, so a trace that sees the turned hitbox proves the group's
//! bytes were read; the main file has nothing at that offset.

mod common;

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use common::Harness;
use cs_assets::mdl::StudioPoseData;
use cs_engine::consts::SOLID_SLIDEBOX;
use cs_engine::{EdictId, EngineApi, MoveFilter};
use glam::Vec3;

fn run<T: 'static>(h: &mut Harness, f: impl FnOnce(&mut EngineApi<'_>) -> T + 'static) -> T {
    let out = Rc::new(RefCell::new(None));
    let sink = Rc::clone(&out);
    h.server
        .game_mut()
        .act(move |eng| *sink.borrow_mut() = Some(f(eng)));
    h.step(&mut [], 1);
    let result = out.borrow_mut().take();
    result.expect("the game ran the action")
}

fn put_i32(b: &mut [u8], at: usize, v: i32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
fn put_f32(b: &mut [u8], at: usize, v: f32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// Where the animation sits in the group file.
const GROUP_ANIM_INDEX: usize = 100;

/// A model with one bone, one thin box along x, and one sequence of group `seqgroup` whose
/// `mstudioseqgroup_t` names `group_path`.
fn main_file(seqgroup: i32, group_path: &str) -> Vec<u8> {
    let bone_off = 244;
    let box_off = bone_off + 112;
    let seq_off = box_off + 32;
    let sg_off = seq_off + 176;
    let mut b = vec![0u8; sg_off + 2 * 104];
    b[0..4].copy_from_slice(b"IDST");
    put_i32(&mut b, 4, 10);
    b[8..12].copy_from_slice(b"test");
    put_i32(&mut b, 140, 1);
    put_i32(&mut b, 144, bone_off as i32);
    put_i32(&mut b, 156, 1);
    put_i32(&mut b, 160, box_off as i32);
    put_i32(&mut b, 164, 1);
    put_i32(&mut b, 168, seq_off as i32);
    put_i32(&mut b, 172, 2);
    put_i32(&mut b, 176, sg_off as i32);
    for c in 0..6 {
        put_i32(&mut b, bone_off + 32, -1);
        put_i32(&mut b, bone_off + 40 + c * 4, -1);
        put_f32(&mut b, bone_off + 88 + c * 4, 0.001);
    }
    put_i32(&mut b, box_off, 0);
    put_i32(&mut b, box_off + 4, 2);
    for (c, (lo, hi)) in [(-20.0, 20.0), (-2.0, 2.0), (0.0, 70.0)]
        .into_iter()
        .enumerate()
    {
        put_f32(&mut b, box_off + 8 + c * 4, lo);
        put_f32(&mut b, box_off + 20 + c * 4, hi);
    }
    put_i32(&mut b, seq_off + 56, 1); // numframes
    put_i32(&mut b, seq_off + 120, 1); // numblends
    put_i32(&mut b, seq_off + 124, GROUP_ANIM_INDEX as i32);
    put_i32(&mut b, seq_off + 156, seqgroup);
    b[sg_off..sg_off + 7].copy_from_slice(b"default");
    let g1 = sg_off + 104;
    b[g1..g1 + 6].copy_from_slice(b"test01");
    b[g1 + 32..g1 + 32 + group_path.len()].copy_from_slice(group_path.as_bytes());
    b
}

/// The `IDSQ` file: bone 0 turns a quarter about z (1571 * 0.001 rad).
fn group_file(magic: &[u8; 4]) -> Vec<u8> {
    let mut b = vec![0u8; 120];
    b[0..4].copy_from_slice(magic);
    put_i32(&mut b, 4, 10);
    b[8..14].copy_from_slice(b"test01");
    let run = GROUP_ANIM_INDEX + 12;
    b[run] = 1;
    b[run + 1] = 1;
    b[run + 2..run + 4].copy_from_slice(&1571i16.to_le_bytes());
    let rel = (run - GROUP_ANIM_INDEX) as u16;
    b[GROUP_ANIM_INDEX + 10..GROUP_ANIM_INDEX + 12].copy_from_slice(&rel.to_le_bytes());
    b
}

fn harness(files: Vec<(&'static str, Vec<u8>)>) -> Harness {
    let mut h = Harness::new(2);
    h.server.set_model_loader(Arc::new(move |name| {
        // A host whose lookups are exact: keys are lower case with forward slashes.
        files
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, bytes)| bytes.clone())
    }));
    h
}

/// Fraction of a ray along y at height 30 through a studio entity at the origin.
fn along_y(h: &mut Harness) -> f32 {
    run(h, |eng| {
        let id: EdictId = eng.create_entity("test_studio").expect("free edict");
        assert!(eng.set_model(id, "models/test.mdl"));
        eng.ent_mut(id).unwrap().solid = SOLID_SLIDEBOX;
        eng.set_size(
            id,
            Vec3::new(-16.0, -16.0, 0.0),
            Vec3::new(16.0, 16.0, 72.0),
        );
        eng.set_origin(id, Vec3::ZERO);
        eng.trace_line(
            Vec3::new(0.0, -100.0, 30.0),
            Vec3::new(0.0, 100.0, 30.0),
            MoveFilter::Normal,
            None,
        )
        .trace
        .fraction
    })
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.001
}

/// Hit at y = -20 by the turned box (it is 2 deep when unturned and 20 when turned).
const TURNED: f32 = (80.0 - 0.03125) / 200.0;
/// The entity's own 16-unit box: the model traced as a box.
const AS_BOX: f32 = (84.0 - 0.03125) / 200.0;

#[test]
fn gap_124_a_sequence_in_an_external_group_is_posed_from_the_group_file() {
    // The model spells the path with a backslash and capitals, as old models do; the host's
    // lookup knows it in lower case only.
    let mut h = harness(vec![
        ("models/test.mdl", main_file(1, "Models\\TEST01.mdl")),
        ("models/test01.mdl", group_file(b"IDSQ")),
    ]);
    let fraction = along_y(&mut h);
    assert!(
        near(fraction, TURNED),
        "{fraction} should be the turned hitbox, {TURNED}"
    );
}

#[test]
fn gap_124_a_missing_or_wrong_group_file_leaves_the_model_traced_as_a_box() {
    let mut h = harness(vec![("models/test.mdl", main_file(1, "models/test01.mdl"))]);
    let fraction = along_y(&mut h);
    assert!(
        near(fraction, AS_BOX),
        "{fraction} should be the box, {AS_BOX}"
    );

    // A file that is not an IDSQ is refused, not read as animation data.
    let mut h = harness(vec![
        ("models/test.mdl", main_file(1, "models/test01.mdl")),
        ("models/test01.mdl", group_file(b"IDST")),
    ]);
    let fraction = along_y(&mut h);
    assert!(
        near(fraction, AS_BOX),
        "{fraction} should be the box, {AS_BOX}"
    );
}

#[test]
fn gap_124_pose_data_lists_only_the_groups_its_sequences_use() {
    let mut pose = StudioPoseData::parse(&main_file(1, "\\Models\\Test01.mdl")).unwrap();
    assert_eq!(
        pose.external_groups(),
        vec![(1, "Models/Test01.mdl".to_string())]
    );
    assert!(pose.pose_group(1).is_none(), "nothing attached yet");
    assert!(pose.pose_group(0).is_some());
    assert!(pose.attach_group(1, &group_file(b"IDSQ")).is_ok());
    assert!(pose.attach_group(1, &group_file(b"IDST")).is_err());
    assert!(pose.attach_group(0, &group_file(b"IDSQ")).is_err());
    assert!(pose.attach_group(7, &group_file(b"IDSQ")).is_err());
    let anim = pose
        .pose_group(1)
        .unwrap()
        .anim_entry(GROUP_ANIM_INDEX, 0)
        .unwrap();
    assert_eq!(anim.1[5], 12, "channel 5 points at the run");

    // A model whose sequences are all in the file needs no other file.
    let pose = StudioPoseData::parse(&main_file(0, "")).unwrap();
    assert!(pose.external_groups().is_empty());
}

/// The retail hostage and scientist models keep most sequences in `*NN.mdl` files; every group
/// they name must be found and accepted.
#[test]
fn gap_124_retail_hostage_groups_load() {
    let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
        assert!(
            std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
            "CS16_REQUIRE_RETAIL=1 but no retail game directory was found"
        );
        eprintln!("SKIPPED: retail game not found");
        return;
    };
    let Ok(bytes) = vfs.read_bytes("models/hostage.mdl") else {
        eprintln!("SKIPPED: no models/hostage.mdl");
        return;
    };
    let mut pose = StudioPoseData::parse(&bytes).expect("hostage.mdl parses");
    let groups = pose.external_groups();
    assert!(
        groups.len() >= 2,
        "hostage.mdl uses external groups: {groups:?}"
    );
    for (group, path) in groups {
        let file = vfs
            .read_bytes(&path)
            .unwrap_or_else(|e| panic!("group {group} file {path}: {e}"));
        pose.attach_group(group, &file)
            .unwrap_or_else(|e| panic!("group {group} file {path}: {e}"));
        assert!(pose.pose_group(group as i32).is_some());
    }
}

/// A trace against the retail hostage, posed by a sequence that lives in an external group:
/// with the group files its hitboxes answer (a hitgroup), without them the model is a box.
#[test]
fn gap_124_retail_hostage_sequence_in_a_group_traces_hitboxes() {
    let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
        assert!(
            std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
            "CS16_REQUIRE_RETAIL=1 but no retail game directory was found"
        );
        eprintln!("SKIPPED: retail game not found");
        return;
    };
    let Ok(bytes) = vfs.read_bytes("models/hostage.mdl") else {
        eprintln!("SKIPPED: no models/hostage.mdl");
        return;
    };
    let pose = StudioPoseData::parse(&bytes).expect("hostage.mdl parses");
    let sequence = pose
        .sequences
        .iter()
        .position(|s| s.seqgroup >= 1)
        .expect("a hostage sequence in an external group") as u16;
    assert!(!pose.hitboxes.is_empty());

    let sweep = |with_groups: bool| -> Vec<i32> {
        let vfs = vfs.clone();
        let mut h = Harness::new(2);
        h.server.set_model_loader(Arc::new(move |name| {
            if name == "models/test.mdl" {
                return vfs.read_bytes("models/hostage.mdl").ok();
            }
            if !with_groups && name.to_ascii_lowercase().starts_with("models/hostage0") {
                return None;
            }
            vfs.read_bytes(name).ok()
        }));
        run(&mut h, move |eng| {
            let id = eng.create_entity("test_studio").expect("free edict");
            assert!(eng.set_model(id, "models/test.mdl"));
            {
                let v = eng.ent_mut(id).unwrap();
                v.solid = SOLID_SLIDEBOX;
                v.sequence = sequence;
                v.frame = 0.0;
            }
            eng.set_size(
                id,
                Vec3::new(-16.0, -16.0, 0.0),
                Vec3::new(16.0, 16.0, 72.0),
            );
            eng.set_origin(id, Vec3::ZERO);
            (1..36)
                .map(|i| {
                    let z = i as f32 * 2.0;
                    eng.trace_line(
                        Vec3::new(-100.0, 0.0, z),
                        Vec3::new(100.0, 0.0, z),
                        MoveFilter::Normal,
                        None,
                    )
                    .trace
                    .hitgroup
                })
                .collect()
        })
    };
    let posed = sweep(true);
    assert!(
        posed.iter().any(|&g| g > 0),
        "the group's animation poses the hitboxes: hit groups {posed:?}"
    );
    let boxed = sweep(false);
    assert!(
        boxed.iter().all(|&g| g == 0),
        "without the group files the model is traced as a box: {boxed:?}"
    );
}
