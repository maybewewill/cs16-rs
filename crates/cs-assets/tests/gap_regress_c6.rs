use cs_assets::mdl::{
    BoneEvalParams, MdlBone, MdlBoneAnim, MdlBoneController, MdlSequence, STUDIO_RLOOP, STUDIO_X,
    STUDIO_XR, STUDIO_YR, STUDIO_ZR, StudioModel,
};
use cs_vfs::{Vfs, VfsConfig};
use glam::{Mat4, Vec3};

const STUDIO_LOOPING: i32 = 0x0001;

fn open_retail_vfs() -> Option<Vfs> {
    let root = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
    if root.join("cstrike").is_dir()
        && let Ok(vfs) = Vfs::discover(Some(root), VfsConfig::default())
    {
        return Some(vfs);
    }
    if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
        panic!(
            "CS16_REQUIRE_RETAIL=1 set but retail assets absent at {}",
            root.display()
        );
    }
    eprintln!(
        "skipping retail check: Half-Life/cstrike absent at {}",
        root.display()
    );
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

#[test]
fn gap_123_controllers_index_by_slot_deg_to_rad_no_rot_scale_and_rloop() {
    // 6 bones:
    // 0..4: 4 spine bones whose rotational controllers point to slots 0..4,
    //       all sharing `ctrl.index == 0` (exact CS 1.6 player spine pattern),
    //       with tiny `rot_scale = 0.001` (must NOT attenuate controller radians).
    // 4: RLOOP rotational bone on slot 4 (`ctrl.index == 1`).
    // 5: mouth + linear translation bone (`ctrl.index == 4` and `ctrl.index == 2`).
    let tiny_scale = Vec3::splat(0.001);
    let bones = vec![
        empty_bone("Bip01 Spine", -1, [-1, -1, -1, 0, -1, -1], tiny_scale),
        empty_bone("Bip01 Spine1", -1, [-1, -1, -1, 1, -1, -1], tiny_scale),
        empty_bone("Bip01 Spine2", -1, [-1, -1, -1, 2, -1, -1], tiny_scale),
        empty_bone("Bip01 Spine3", -1, [-1, -1, -1, 3, -1, -1], tiny_scale),
        empty_bone("Rotor", -1, [-1, -1, -1, -1, -1, 4], tiny_scale),
        empty_bone("Jaw", -1, [5, -1, -1, -1, 6, -1], tiny_scale),
    ];
    let spine_ctrl = |index: i32| MdlBoneController {
        bone: 0,
        kind: STUDIO_XR,
        start: -22.5,
        end: 22.5,
        rest: 0,
        index,
    };
    let controllers = vec![
        spine_ctrl(0), // slot 0 -> index 0
        spine_ctrl(0), // slot 1 -> index 0
        spine_ctrl(0), // slot 2 -> index 0
        spine_ctrl(0), // slot 3 -> index 0
        MdlBoneController {
            bone: 4,
            kind: STUDIO_ZR | STUDIO_RLOOP,
            start: 10.0,
            end: 370.0,
            rest: 0,
            index: 1,
        },
        MdlBoneController {
            bone: 5,
            kind: STUDIO_X,
            start: -4.0,
            end: 4.0,
            rest: 0,
            index: 2,
        },
        MdlBoneController {
            bone: 5,
            kind: STUDIO_YR,
            start: 0.0,
            end: 64.0,
            rest: 0,
            index: 4, // mouth
        },
    ];
    let mdl = StudioModel {
        name: "synth_ctrl.mdl".into(),
        bones,
        controllers,
        attachments: Vec::new(),
        hitboxes: Vec::new(),
        sequences: vec![static_seq("idle", vec![(Vec3::ZERO, Vec3::ZERO); 6])],
        seq_groups: Vec::new(),
        textures: Vec::new(),
        skin_families: Vec::new(),
        bodyparts: Vec::new(),
    };

    // Check `compute_controller_adj` directly.
    // controller[0] = 255 -> +22.5 deg -> radians
    // controller[1] = 64  -> STUDIO_RLOOP: 64 * (360/256) + 10 = 90 + 10 = 100 deg -> radians
    // controller[2] = 255 -> STUDIO_X linear: +4.0 units (NOT converted to radians)
    // mouth = 32          -> 0 + (32/64)*64 = 32 deg -> radians
    let adj = mdl.compute_controller_adj(&[255, 64, 255, 0], 32);
    for (slot, &val) in adj.iter().take(4).enumerate() {
        assert!(
            (val - 22.5f32.to_radians()).abs() < 1e-5,
            "spine controller slot {slot} must be populated and in radians, got {val}"
        );
    }
    let expected_rloop = (64.0f32 * (360.0 / 256.0) + 10.0).to_radians();
    assert!(
        (adj[4] - expected_rloop).abs() < 1e-5,
        "STUDIO_RLOOP slot 4 expected {expected_rloop}, got {}",
        adj[4]
    );
    assert!(
        (adj[5] - 4.0).abs() < 1e-5,
        "linear STUDIO_X slot 5 expected 4.0, got {}",
        adj[5]
    );
    assert!(
        (adj[6] - 32.0f32.to_radians()).abs() < 1e-5,
        "mouth slot 6 expected 32 deg in rad, got {}",
        adj[6]
    );

    // Verify `evaluate_bones_full_ex` applies all 4 spine slots directly in radians (NOT * rot_scale).
    let mats = mdl.evaluate_bones_full_ex(
        &BoneEvalParams {
            controller: [255, 64, 255, 0],
            mouth: 32,
            ..BoneEvalParams::default()
        },
        None,
    );
    let expected_mat_0 = Mat4::from_rotation_x(22.5f32.to_radians());
    for (i, mat) in mats.iter().take(4).enumerate() {
        assert!(
            (*mat - expected_mat_0).abs_diff_eq(Mat4::ZERO, 1e-4),
            "spine bone {i} must rotate by full 22.5 deg (not disabled or scaled by 0.001): {mat:?}"
        );
    }
    let expected_rotor = Mat4::from_rotation_z(expected_rloop);
    assert!(
        (mats[4] - expected_rotor).abs_diff_eq(Mat4::ZERO, 1e-4),
        "STUDIO_RLOOP rotor bone mismatch: {:?}",
        mats[4]
    );
    assert!(
        (mats[5].w_axis.x - 4.0).abs() < 1e-4,
        "linear STUDIO_X translation mismatch: {:?}",
        mats[5].w_axis
    );
    let jaw_pitch = mats[5].y_axis.z.abs();
    assert!(
        jaw_pitch < 1e-4 && (mats[5].x_axis.z - (-32.0f32.to_radians().sin())).abs() < 1e-4,
        "mouth controller pitch mismatch: {:?}",
        mats[5]
    );
}

#[test]
fn gap_123_retail_models_mouth_and_head_bone_controllers_rotate_full_radians() {
    let Some(vfs) = open_retail_vfs() else {
        return;
    };
    let urban = StudioModel::load(&vfs, "models/player/urban/urban.mdl").expect("load urban.mdl");
    let jaw_idx = urban
        .bones
        .iter()
        .position(|b| b.bonecontroller.iter().any(|&c| c >= 0))
        .expect("urban.mdl mouth bonecontroller");
    let closed = urban.evaluate_bones_full_ex(
        &BoneEvalParams {
            mouth: 0,
            ..BoneEvalParams::default()
        },
        None,
    );
    let open = urban.evaluate_bones_full_ex(
        &BoneEvalParams {
            mouth: 255,
            ..BoneEvalParams::default()
        },
        None,
    );
    let jaw_angle = glam::Quat::from_mat4(&closed[jaw_idx])
        .angle_between(glam::Quat::from_mat4(&open[jaw_idx]))
        .to_degrees();
    assert!(
        jaw_angle > 10.0,
        "urban.mdl mouth controller must rotate full angle in radians (got {jaw_angle:.2} deg)"
    );

    if let Ok(hostage) = StudioModel::load(&vfs, "models/hostage.mdl") {
        let head_idx = hostage
            .bones
            .iter()
            .position(|b| b.bonecontroller.iter().any(|&c| c >= 0))
            .expect("hostage.mdl head bonecontroller");
        let c0 = hostage.evaluate_bones_full_ex(
            &BoneEvalParams {
                controller: [0, 127, 127, 127],
                ..BoneEvalParams::default()
            },
            None,
        );
        let c255 = hostage.evaluate_bones_full_ex(
            &BoneEvalParams {
                controller: [255, 127, 127, 127],
                ..BoneEvalParams::default()
            },
            None,
        );
        let head_span = glam::Quat::from_mat4(&c0[head_idx])
            .angle_between(glam::Quat::from_mat4(&c255[head_idx]))
            .to_degrees();
        assert!(
            head_span > 40.0,
            "hostage.mdl head controller must rotate >40 deg (got {head_span:.2} deg)"
        );
    }
}

#[test]
fn gap_126_prev_sequence_crossfade_skips_gait_legs_while_blending_upper_body() {
    // 0: Bip01 (root)
    // 1: Bip01 Pelvis (parent 0)
    // 2: Bip01 L Thigh (parent 1)
    // 3: Bip01 L Calf (parent 2)
    // 4: Bip01 Spine (parent 1) -> upper body starts here
    // 5: Bip01 R Hand (parent 4) -> upper body child
    let bone = |name: &str, parent: i32, pos: Vec3| MdlBone {
        name: name.to_string(),
        parent,
        bonecontroller: [-1; 6],
        default_pos: pos,
        default_rot: Vec3::ZERO,
        pos_scale: Vec3::ONE,
        rot_scale: Vec3::ONE,
    };
    let bones = vec![
        bone("Bip01", -1, Vec3::ZERO),
        bone("Bip01 Pelvis", 0, Vec3::new(0.0, 0.0, 36.0)),
        bone("Bip01 L Thigh", 1, Vec3::new(0.0, 4.0, -2.0)),
        bone("Bip01 L Calf", 2, Vec3::new(0.0, 0.0, -16.0)),
        bone("Bip01 Spine", 1, Vec3::new(0.0, 0.0, 8.0)),
        bone("Bip01 R Hand", 4, Vec3::new(10.0, -5.0, 4.0)),
    ];

    // Seq 0 (active upper): Spine rotated +30 deg yaw, R Hand +20 deg pitch.
    let seq_active = static_seq(
        "ref_aim_ak47",
        vec![
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::new(0.0, 0.0, 30.0f32.to_radians())),
            (Vec3::ZERO, Vec3::new(0.0, 20.0f32.to_radians(), 0.0)),
        ],
    );
    // Seq 1 (gait run): Thigh +45 deg pitch, Calf +60 deg pitch, Pelvis -4u Z stride bob.
    let seq_gait = static_seq(
        "run",
        vec![
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::new(0.0, 0.0, -4.0), Vec3::ZERO),
            (Vec3::ZERO, Vec3::new(0.0, 45.0f32.to_radians(), 0.0)),
            (Vec3::ZERO, Vec3::new(0.0, 60.0f32.to_radians(), 0.0)),
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::ZERO),
        ],
    );
    // Seq 2 (prev standing/shoot): Thigh/Calf at 0 (standing), Spine -30 deg yaw, R Hand -40 deg pitch.
    let seq_prev = static_seq(
        "ref_shoot_ak47",
        vec![
            (Vec3::ZERO, Vec3::ZERO),
            (Vec3::ZERO, Vec3::new(0.0, 0.0, 0.4)),
            (Vec3::ZERO, Vec3::new(0.0, -35.0f32.to_radians(), 0.0)),
            (Vec3::ZERO, Vec3::new(0.0, -45.0f32.to_radians(), 0.0)),
            (Vec3::ZERO, Vec3::new(0.0, 0.0, -30.0f32.to_radians())),
            (Vec3::ZERO, Vec3::new(0.0, -40.0f32.to_radians(), 0.0)),
        ],
    );

    let mdl = StudioModel {
        name: "synth_gait_crossfade.mdl".into(),
        bones,
        controllers: Vec::new(),
        attachments: Vec::new(),
        hitboxes: Vec::new(),
        sequences: vec![seq_active, seq_gait, seq_prev],
        seq_groups: Vec::new(),
        textures: Vec::new(),
        skin_families: Vec::new(),
        bodyparts: Vec::new(),
    };

    let gait_no_prev = mdl.evaluate_bones_full_ex(
        &BoneEvalParams {
            sequence: 0,
            gait: Some((1, 0.0)),
            ..BoneEvalParams::default()
        },
        None,
    );
    let gait_with_prev = mdl.evaluate_bones_full_ex(
        &BoneEvalParams {
            sequence: 0,
            gait: Some((1, 0.0)),
            prev_sequence: Some((2, 0.0, false, 0.5)),
            ..BoneEvalParams::default()
        },
        None,
    );

    // Lower-body gait legs (Bip01, Pelvis, L Thigh, L Calf) must NOT be blended toward prev_sequence.
    for (idx, name) in [
        (0, "Bip01"),
        (1, "Bip01 Pelvis"),
        (2, "Bip01 L Thigh"),
        (3, "Bip01 L Calf"),
    ] {
        assert!(
            (gait_no_prev[idx] - gait_with_prev[idx]).abs_diff_eq(Mat4::ZERO, 1e-5),
            "{name} must not blend toward prev_sequence when gait is active"
        );
    }
    // Upper-body (Bip01 Spine, Bip01 R Hand) MUST crossfade toward prev_sequence.
    for (idx, name) in [(4, "Bip01 Spine"), (5, "Bip01 R Hand")] {
        assert!(
            !(gait_no_prev[idx] - gait_with_prev[idx]).abs_diff_eq(Mat4::ZERO, 1e-3),
            "{name} must crossfade toward prev_sequence"
        );
    }

    // Without gait (e.g., non-player / full-body anim), prev_sequence DOES blend all bones.
    let nogait_no_prev = mdl.evaluate_bones_full_ex(
        &BoneEvalParams {
            sequence: 0,
            gait: None,
            ..BoneEvalParams::default()
        },
        None,
    );
    let nogait_with_prev = mdl.evaluate_bones_full_ex(
        &BoneEvalParams {
            sequence: 0,
            gait: None,
            prev_sequence: Some((2, 0.0, false, 0.5)),
            ..BoneEvalParams::default()
        },
        None,
    );
    assert!(
        !(nogait_no_prev[2] - nogait_with_prev[2]).abs_diff_eq(Mat4::ZERO, 1e-3),
        "without gait, prev_sequence crossfade must still blend legs"
    );
}

#[test]
fn gap_126_retail_urban_prev_sequence_preserves_running_legs() {
    let Some(vfs) = open_retail_vfs() else {
        return;
    };
    let urban = StudioModel::load(&vfs, "models/player/urban/urban.mdl").expect("load urban.mdl");
    let run = urban
        .sequences
        .iter()
        .position(|s| s.label == "run")
        .unwrap();
    let aim = urban
        .sequences
        .iter()
        .position(|s| s.label == "ref_aim_ak47")
        .unwrap();
    let shoot = urban
        .sequences
        .iter()
        .position(|s| s.label == "ref_shoot_ak47")
        .unwrap();

    let no_prev = urban.evaluate_bones_full_ex(
        &BoneEvalParams {
            sequence: aim,
            blending: [200, 127],
            gait: Some((run, 8.0)),
            ..BoneEvalParams::default()
        },
        None,
    );
    let with_prev = urban.evaluate_bones_full_ex(
        &BoneEvalParams {
            sequence: aim,
            blending: [200, 127],
            gait: Some((run, 8.0)),
            prev_sequence: Some((shoot, 2.0, false, 0.6)),
            ..BoneEvalParams::default()
        },
        None,
    );
    for leg in [
        "Bip01 L Thigh",
        "Bip01 L Calf",
        "Bip01 L Foot",
        "Bip01 R Thigh",
        "Bip01 R Calf",
        "Bip01 R Foot",
    ] {
        let idx = urban
            .bones
            .iter()
            .position(|b| b.name.eq_ignore_ascii_case(leg))
            .unwrap_or_else(|| panic!("missing {leg}"));
        assert!(
            (no_prev[idx] - with_prev[idx]).abs_diff_eq(Mat4::ZERO, 1e-5),
            "urban {leg} must not blend toward prev_sequence during gait"
        );
    }
}
