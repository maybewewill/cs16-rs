//! C6 fix-round-2 regression tests for `mdl_renderer.rs` production pose evaluation:
//! - GAP-123: `eval_bones_into` / `eval_sequence_pose_into` bone controller slot indexing,
//!   deg->rad conversion without `rot_scale` attenuation, `STUDIO_RLOOP`, and mouth/linear offsets.
//! - GAP-126: `eval_bones_into` (`apply_prev = !has_gait || upper_body_mask[i]`) masks
//!   `prev_sequence` crossfade to upper-body bones only when gait is active.

use super::*;
use cs_assets::mdl::{
    MdlBoneController, MdlSequence, STUDIO_RLOOP, STUDIO_X, STUDIO_XR, STUDIO_YR, STUDIO_ZR,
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

fn empty_bone(name: &str, parent: i32, bonecontroller: [i32; 6], rot_scale: Vec3) -> MdlBone {
    MdlBone {
        name: name.to_string(),
        parent,
        bonecontroller,
        default_pos: Vec3::ZERO,
        default_rot: Vec3::ZERO,
        pos_scale: Vec3::ONE,
        rot_scale,
    }
}

fn static_seq(label: &str, poses: Vec<(Vec3, Vec3)>) -> MdlSequence {
    let bone_anims = poses
        .into_iter()
        .map(|(p, r)| MdlBoneAnim {
            frames: vec![[p.x, p.y, p.z, r.x, r.y, r.z]],
        })
        .collect();
    MdlSequence {
        label: label.to_string(),
        fps: 30.0,
        flags: STUDIO_LOOPING,
        num_frames: 1,
        num_blends: 1,
        blend_type: [0, 0],
        blend_start: [0.0, 0.0],
        blend_end: [0.0, 0.0],
        seqgroup: 0,
        anim_index: 0,
        events: Vec::new(),
        bone_anims,
        blends: Vec::new(),
    }
}

fn mat_diff(a: Mat4, b: Mat4) -> f32 {
    a.to_cols_array()
        .iter()
        .zip(b.to_cols_array().iter())
        .map(|(x, y)| (x - y).abs())
        .fold(0.0f32, f32::max)
}

#[test]
fn gap_123_mdl_renderer_eval_bones_into_controller_slots_and_deg_to_rad_no_rot_scale() {
    // 6 bones exercising `mdl_renderer::eval_bones_into` + `eval_sequence_pose_into`:
    // 0..4: 4 spine bones pointing to controller slots 0..4 (all sharing `ctrl.index == 0`),
    //       with tiny `rot_scale = 0.001` so any accidental `rot_scale` multiplication on
    //       controller `adj` collapses rotation to ~0.
    // 4: STUDIO_RLOOP controller on slot 4 (`ctrl.index == 1`).
    // 5: mouth (`ctrl.index == 4`) + linear X translation (`ctrl.index == 2`).
    let tiny_scale = Vec3::splat(0.001);
    let bones = vec![
        empty_bone("Bip01 Spine", -1, [-1, -1, -1, 0, -1, -1], tiny_scale),
        empty_bone("Bip01 Spine1", -1, [-1, -1, -1, 1, -1, -1], tiny_scale),
        empty_bone("Bip01 Spine2", -1, [-1, -1, -1, 2, -1, -1], tiny_scale),
        empty_bone("Bip01 Spine3", -1, [-1, -1, -1, 3, -1, -1], tiny_scale),
        empty_bone("Rotor", -1, [-1, -1, -1, -1, -1, 4], tiny_scale),
        empty_bone("MouthJaw", -1, [6, -1, -1, -1, 5, -1], tiny_scale),
    ];
    let bone_controllers = vec![
        MdlBoneController {
            bone: 0,
            kind: STUDIO_XR,
            start: -15.0,
            end: 15.0,
            rest: 0,
            index: 0,
        },
        MdlBoneController {
            bone: 1,
            kind: STUDIO_XR,
            start: -30.0,
            end: 30.0,
            rest: 0,
            index: 0,
        },
        MdlBoneController {
            bone: 2,
            kind: STUDIO_XR,
            start: -45.0,
            end: 45.0,
            rest: 0,
            index: 0,
        },
        MdlBoneController {
            bone: 3,
            kind: STUDIO_XR,
            start: -60.0,
            end: 60.0,
            rest: 0,
            index: 0,
        },
        MdlBoneController {
            bone: 4,
            kind: STUDIO_ZR | STUDIO_RLOOP,
            start: 0.0,
            end: 360.0,
            rest: 0,
            index: 1,
        },
        MdlBoneController {
            bone: 5,
            kind: STUDIO_YR,
            start: 0.0,
            end: 40.0,
            rest: 0,
            index: 4, // mouth
        },
        MdlBoneController {
            bone: 5,
            kind: STUDIO_X,
            start: -10.0,
            end: 10.0,
            rest: 0,
            index: 2,
        },
    ];
    let mdl = StudioModel {
        name: "gap123_renderer_test".into(),
        bones,
        controllers: bone_controllers,
        attachments: Vec::new(),
        hitboxes: Vec::new(),
        sequences: vec![static_seq("idle", vec![(Vec3::ZERO, Vec3::ZERO); 6])],
        seq_groups: Vec::new(),
        textures: Vec::new(),
        skin_families: Vec::new(),
        bodyparts: Vec::new(),
    };

    let params = BoneEvalParams {
        sequence: 0,
        frame: 0.0,
        loop_anim: true,
        blending: [127, 127],
        controller: [255, 64, 255, 127],
        mouth: 64,
        gait: None,
        prev_sequence: None,
    };
    let mask = compute_upper_body_mask(&mdl);
    let mut scratch = BoneEvalScratch::new();
    let count = eval_bones_into(&mdl, &mask, None, &params, None, &mut scratch);
    assert_eq!(count, 6);

    // Spine slots 0..4 must each rotate by their own slot's full radian angle (15, 30, 45, 60 deg),
    // proving slot indexing AND deg->rad conversion without `rot_scale` attenuation.
    for (slot, expected_deg) in [15.0f32, 30.0, 45.0, 60.0].into_iter().enumerate() {
        let expected = Mat4::from_rotation_translation(
            goldsrc_angle_quat(Vec3::new(expected_deg.to_radians(), 0.0, 0.0)),
            Vec3::ZERO,
        );
        let d = mat_diff(scratch.bones[slot], expected);
        assert!(
            d < 1e-4,
            "mdl_renderer bone {slot} expected {expected_deg} deg X rotation, max diff {d}"
        );
    }

    // Slot 4 RLOOP (`controller[1] = 64` -> `64 / 256 * 360 = 90 deg` around Z).
    let expected_rotor = Mat4::from_rotation_translation(
        goldsrc_angle_quat(Vec3::new(0.0, 0.0, 90.0f32.to_radians())),
        Vec3::ZERO,
    );
    assert!(
        mat_diff(scratch.bones[4], expected_rotor) < 1e-4,
        "mdl_renderer RLOOP rotor bone mismatch"
    );

    // Bone 5: mouth (`40 deg` around Y) + linear X translation (`+10.0`).
    let expected_mouth = Mat4::from_rotation_translation(
        goldsrc_angle_quat(Vec3::new(0.0, 40.0f32.to_radians(), 0.0)),
        Vec3::new(10.0, 0.0, 0.0),
    );
    assert!(
        mat_diff(scratch.bones[5], expected_mouth) < 1e-4,
        "mdl_renderer mouth + linear translation bone mismatch"
    );

    // Parity check against `StudioModel::evaluate_bones_full_ex`.
    let ref_bones = mdl.evaluate_bones_full_ex(&params, None);
    for i in 0..count {
        assert!(
            mat_diff(scratch.bones[i], ref_bones[i]) < 1e-4,
            "eval_bones_into diverged from evaluate_bones_full_ex at bone {i}"
        );
    }

    // Retail `urban.mdl` (mouth controller) & `hostage.mdl` (head controller[0]) on `eval_bones_into`.
    if let Some(vfs) = open_retail_vfs() {
        let data = vfs
            .read_bytes("models/player/urban/urban.mdl")
            .expect("retail urban.mdl");
        let urban = StudioModel::parse(&data).expect("parse urban.mdl");
        let urban_mask = compute_upper_body_mask(&urban);
        let jaw_idx = urban
            .bones
            .iter()
            .position(|b| b.bonecontroller.iter().any(|&c| c >= 0))
            .expect("urban.mdl mouth bonecontroller");
        let mut s_lo = BoneEvalScratch::new();
        let mut s_hi = BoneEvalScratch::new();
        eval_bones_into(
            &urban,
            &urban_mask,
            None,
            &BoneEvalParams {
                mouth: 0,
                ..BoneEvalParams::default()
            },
            None,
            &mut s_lo,
        );
        eval_bones_into(
            &urban,
            &urban_mask,
            None,
            &BoneEvalParams {
                mouth: 255,
                ..BoneEvalParams::default()
            },
            None,
            &mut s_hi,
        );
        let jaw_angle = Quat::from_mat4(&s_lo.bones[jaw_idx])
            .angle_between(Quat::from_mat4(&s_hi.bones[jaw_idx]))
            .to_degrees();
        assert!(
            jaw_angle > 10.0,
            "retail urban.mdl mouth controller must rotate >10 deg in eval_bones_into (got {jaw_angle:.2} deg)"
        );

        if let Ok(hdata) = vfs.read_bytes("models/hostage.mdl") {
            let hostage = StudioModel::parse(&hdata).expect("parse hostage.mdl");
            let h_mask = compute_upper_body_mask(&hostage);
            let head_idx = hostage
                .bones
                .iter()
                .position(|b| b.bonecontroller.iter().any(|&c| c >= 0))
                .expect("hostage.mdl head bonecontroller");
            eval_bones_into(
                &hostage,
                &h_mask,
                None,
                &BoneEvalParams {
                    controller: [0, 127, 127, 127],
                    ..BoneEvalParams::default()
                },
                None,
                &mut s_lo,
            );
            eval_bones_into(
                &hostage,
                &h_mask,
                None,
                &BoneEvalParams {
                    controller: [255, 127, 127, 127],
                    ..BoneEvalParams::default()
                },
                None,
                &mut s_hi,
            );
            let head_span = Quat::from_mat4(&s_lo.bones[head_idx])
                .angle_between(Quat::from_mat4(&s_hi.bones[head_idx]))
                .to_degrees();
            assert!(
                head_span > 40.0,
                "retail hostage.mdl head controller must rotate >40 deg in eval_bones_into (got {head_span:.2} deg)"
            );
        }
    }
}

#[test]
fn gap_126_mdl_renderer_eval_bones_into_prev_sequence_masked_to_upper_body_when_gait_active() {
    // Bone hierarchy matching CS 1.6 player skeleton split at `Bip01 Spine`:
    // 0: Bip01 Pelvis   (lower body -> upper_body_mask[0] == false)
    // 1: Bip01 L Thigh  (lower body -> upper_body_mask[1] == false)
    // 2: Bip01 Spine    (upper body -> upper_body_mask[2] == true)
    // 3: Bip01 R UpperArm (child of Spine -> upper_body_mask[3] == true)
    let bones = vec![
        empty_bone("Bip01 Pelvis", -1, [-1; 6], Vec3::ONE),
        empty_bone("Bip01 L Thigh", 0, [-1; 6], Vec3::ONE),
        empty_bone("Bip01 Spine", 0, [-1; 6], Vec3::ONE),
        empty_bone("Bip01 R UpperArm", 2, [-1; 6], Vec3::ONE),
    ];
    let seq_upper_cur = static_seq(
        "upper_cur",
        vec![
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::new(0.1, 0.0, 0.0)),
            (Vec3::ZERO, Vec3::new(0.0, 0.0, 0.0)),
            (Vec3::ZERO, Vec3::new(0.0, 0.0, 0.0)),
        ],
    );
    let seq_upper_prev = static_seq(
        "upper_prev",
        vec![
            (Vec3::ZERO, Vec3::ZERO),
            // Large leg rotation in prev_sequence that MUST NOT leak into gait legs!
            (Vec3::ZERO, Vec3::new(1.2, 0.0, 0.0)),
            // Large upper-body rotation that MUST crossfade when prev_sequence is active.
            (Vec3::ZERO, Vec3::new(0.0, 1.0, 0.0)),
            (Vec3::ZERO, Vec3::new(0.0, 0.0, 1.1)),
        ],
    );
    let seq_gait_run = static_seq(
        "gait_run",
        vec![
            (Vec3::new(0.0, 0.0, 2.0), Vec3::ZERO),
            (Vec3::ZERO, Vec3::new(-0.7, 0.0, 0.0)),
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::ZERO),
        ],
    );
    let mdl = StudioModel {
        name: "gap126_renderer_test".into(),
        bones,
        controllers: Vec::new(),
        attachments: Vec::new(),
        hitboxes: Vec::new(),
        sequences: vec![seq_upper_cur, seq_upper_prev, seq_gait_run],
        seq_groups: Vec::new(),
        textures: Vec::new(),
        skin_families: Vec::new(),
        bodyparts: Vec::new(),
    };

    let mask = compute_upper_body_mask(&mdl);
    assert!(!mask[0] && !mask[1], "pelvis and thigh must be lower body");
    assert!(mask[2] && mask[3], "spine and arm must be upper body");

    // 1. With gait active: `prev_sequence` MUST NOT touch leg bone (1), MUST crossfade spine (2) & arm (3).
    let p_gait_no_prev = BoneEvalParams {
        sequence: 0,
        gait: Some((2, 0.0)),
        prev_sequence: None,
        ..BoneEvalParams::default()
    };
    let p_gait_with_prev = BoneEvalParams {
        sequence: 0,
        gait: Some((2, 0.0)),
        prev_sequence: Some((1, 0.0, true, 0.8)),
        ..BoneEvalParams::default()
    };
    let mut s_no_prev = BoneEvalScratch::new();
    let mut s_with_prev = BoneEvalScratch::new();
    eval_bones_into(&mdl, &mask, Some(0), &p_gait_no_prev, None, &mut s_no_prev);
    eval_bones_into(
        &mdl,
        &mask,
        Some(0),
        &p_gait_with_prev,
        None,
        &mut s_with_prev,
    );

    assert!(
        mat_diff(s_no_prev.bones[1], s_with_prev.bones[1]) < 1e-5,
        "mdl_renderer eval_bones_into must NOT crossfade gait leg bone with prev_sequence"
    );
    assert!(
        mat_diff(s_no_prev.bones[2], s_with_prev.bones[2]) > 0.4,
        "mdl_renderer eval_bones_into must crossfade upper-body spine with prev_sequence"
    );
    assert!(
        mat_diff(s_no_prev.bones[3], s_with_prev.bones[3]) > 0.4,
        "mdl_renderer eval_bones_into must crossfade upper-body arm with prev_sequence"
    );

    // 2. Without gait (`has_gait == false`): `apply_prev = !has_gait || upper_body_mask[i]` is true
    //    for all bones, so leg bone (1) DOES crossfade toward `prev_sequence`.
    let p_nogait_no_prev = BoneEvalParams {
        sequence: 0,
        gait: None,
        prev_sequence: None,
        ..BoneEvalParams::default()
    };
    let p_nogait_with_prev = BoneEvalParams {
        sequence: 0,
        gait: None,
        prev_sequence: Some((1, 0.0, true, 0.8)),
        ..BoneEvalParams::default()
    };
    eval_bones_into(
        &mdl,
        &mask,
        Some(0),
        &p_nogait_no_prev,
        None,
        &mut s_no_prev,
    );
    eval_bones_into(
        &mdl,
        &mask,
        Some(0),
        &p_nogait_with_prev,
        None,
        &mut s_with_prev,
    );
    assert!(
        mat_diff(s_no_prev.bones[1], s_with_prev.bones[1]) > 0.4,
        "when gait is None, prev_sequence must crossfade lower-body bones too"
    );

    // 3. Retail `urban.mdl` verification on `eval_bones_into` if retail assets are discoverable.
    if let Some(vfs) = open_retail_vfs() {
        let data = vfs
            .read_bytes("models/player/urban/urban.mdl")
            .expect("retail urban.mdl");
        let urban = StudioModel::parse(&data).expect("parse urban.mdl");
        let urban_mask = compute_upper_body_mask(&urban);
        let pelvis = urban
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case("Bip01 Pelvis"));
        let run_seq = urban
            .sequences
            .iter()
            .position(|s| s.label.eq_ignore_ascii_case("run"))
            .expect("urban.mdl run sequence");
        let ref_aim = urban
            .sequences
            .iter()
            .position(|s| s.label.eq_ignore_ascii_case("ref_aim_ak47"))
            .unwrap_or(1);
        let ref_reload = urban
            .sequences
            .iter()
            .position(|s| s.label.eq_ignore_ascii_case("ref_reload_ak47"))
            .unwrap_or(2);
        let mut r_base = BoneEvalScratch::new();
        let mut r_blend = BoneEvalScratch::new();
        let n = eval_bones_into(
            &urban,
            &urban_mask,
            pelvis,
            &BoneEvalParams {
                sequence: ref_aim,
                frame: 2.0,
                gait: Some((run_seq, 5.0)),
                prev_sequence: None,
                ..BoneEvalParams::default()
            },
            None,
            &mut r_base,
        );
        eval_bones_into(
            &urban,
            &urban_mask,
            pelvis,
            &BoneEvalParams {
                sequence: ref_aim,
                frame: 2.0,
                gait: Some((run_seq, 5.0)),
                prev_sequence: Some((ref_reload, 10.0, false, 0.85)),
                ..BoneEvalParams::default()
            },
            None,
            &mut r_blend,
        );
        let mut max_lower_diff = 0.0f32;
        let mut max_upper_diff = 0.0f32;
        for i in 0..n {
            let d = mat_diff(r_base.bones[i], r_blend.bones[i]);
            if urban_mask[i] {
                max_upper_diff = max_upper_diff.max(d);
            } else {
                max_lower_diff = max_lower_diff.max(d);
            }
        }
        assert!(
            max_lower_diff < 1e-4,
            "retail urban.mdl gait legs must remain untouched by prev_sequence in eval_bones_into (max_lower_diff={max_lower_diff})"
        );
        assert!(
            max_upper_diff > 0.05,
            "retail urban.mdl upper body must crossfade with prev_sequence in eval_bones_into (max_upper_diff={max_upper_diff})"
        );
    }
}
