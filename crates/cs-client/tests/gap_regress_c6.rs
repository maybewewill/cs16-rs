use std::collections::BTreeMap;
use std::sync::Arc;

use cs_assets::bsp::{BspMap, BspModel, Leaf, LightmapAtlas, Node, Plane, TexInfo};
use cs_assets::demo_pack::build_instant_demo_pack;
use cs_assets::mdl::StudioModel;
use cs_assets::scheme::{RgbaImageData, SkyboxTextures};
use cs_client::audio::{
    AudioEngine, MusicCommand, MusicController, decode_wav, encode_test_wav_pcm16,
    reload_sound_path,
};
use cs_client::camera::Camera;
use cs_client::render::particles::{ParticleSystem, clip_outdoor_weather_column};
use cs_client::render::scene::{EntRenderMode, RENDERFX_DEAD_PLAYER};
use cs_client::render::skybox::goldsrc_sky_face_quads;
use cs_client::view::{ViewBuilder, ViewInputs, resolve_corpse_model_path};
use cs_client::view_effects::{
    BobParams, BobState, StairSmoothState, ViewIdleAngles, calc_viewmodel_angles,
};
use cs_clientcore::events::{EventFx, FiredEvent, ViewAnim, WeaponFireFx};
use cs_clientcore::interp::EmitResult;
use cs_clientcore::predict::Prediction;
use cs_clientcore::{ClientEffects, PrecacheEntry, PrecacheTables};
use cs_cvar::CVarRegistry;
use cs_pm::collision::{
    CONTENTS_EMPTY, CONTENTS_SKY, CONTENTS_SOLID, CONTENTS_WATER, Hull, WorldCollision,
};
use cs_proto48::delta::GoldSrcClientData;
use cs_proto48::event::EventArgs;
use cs_proto48::messages::SvcMessage;
use cs_proto48::usermsg::{CsUserMsg, decode_cs_usermsg, encode_cs_usermsg};
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

const WEAPON_SUIT_BIT: u32 = 1 << 31;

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

fn view_inputs(now: f64) -> ViewInputs {
    ViewInputs {
        now,
        frametime: 0.016,
        cl_viewmodel_lag: 0.0,
        ..Default::default()
    }
}

#[test]
fn gap_130_client_reload_sound_path_matches_retail_polarity_and_wavs() {
    assert_eq!(reload_sound_path(1), "weapons/generic_reload.wav");
    assert_eq!(reload_sound_path(0), "weapons/generic_shot_reload.wav");

    // Exercise `AudioEngine::play_reload_sound` offline with distinct WAVs for rifle vs shotgun.
    let rifle_wav = encode_test_wav_pcm16(11025, 1, &[12000i16; 256], None, None);
    let shot_wav = encode_test_wav_pcm16(11025, 1, &[-12000i16; 256], None, None);
    let mut mem = std::collections::HashMap::new();
    mem.insert("sound/weapons/generic_reload.wav".to_string(), rifle_wav);
    mem.insert(
        "sound/weapons/generic_shot_reload.wav".to_string(),
        shot_wav,
    );
    let vfs = Vfs::from_memory(mem);

    let (mut engine, mut mixer) = AudioEngine::new_offline();
    engine.play_reload_sound(Some(&vfs), 255, 1);
    assert_eq!(mixer.drain_commands(), 1);
    let mut buf = [0.0f32; 64];
    mixer.mix_samples(&mut buf);
    assert!(buf[0] > 0.0, "kind=1 must play generic_reload.wav");

    let (mut engine2, mut mixer2) = AudioEngine::new_offline();
    engine2.play_reload_sound(Some(&vfs), 255, 0);
    assert_eq!(mixer2.drain_commands(), 1);
    let mut buf2 = [0.0f32; 64];
    mixer2.mix_samples(&mut buf2);
    assert!(buf2[0] < 0.0, "kind=0 must play generic_shot_reload.wav");

    if let Some(retail) = open_retail_vfs() {
        for kind in [0u8, 1u8] {
            let rel = format!("sound/{}", reload_sound_path(kind));
            let bytes = retail
                .read_bytes(&rel)
                .unwrap_or_else(|e| panic!("missing retail {rel}: {e}"));
            let wav = decode_wav(&bytes).unwrap_or_else(|e| panic!("decode {rel}: {e}"));
            assert!(!wav.samples.is_empty(), "{rel} must decode non-empty PCM");
        }
    }
}

#[test]
fn gap_216_bob_state_accumulates_grounded_only_and_freezes_airborne() {
    let mut bob = BobState::default();
    let params = BobParams::default();
    let vel = Vec3::new(250.0, 0.0, 0.0);

    let b1 = bob.calc(0.10, vel, true, &params);
    assert!(b1 > 0.0);
    assert!((bob.bobtime() - 0.10).abs() < 1e-6);

    // Airborne: `bobtime` must NOT advance and `last_bob` stays frozen (no phase snap).
    let b_air1 = bob.calc(0.25, vel, false, &params);
    let b_air2 = bob.calc(0.50, vel, false, &params);
    assert_eq!(b_air1, b1);
    assert_eq!(b_air2, b1);
    assert!(
        (bob.bobtime() - 0.10).abs() < 1e-6,
        "airborne frames must not advance bobtime: {}",
        bob.bobtime()
    );

    // Zero/negative dt paused frame also freezes bob.
    assert_eq!(bob.calc(0.0, vel, true, &params), b1);

    // Landing continues from the frozen `bobtime` (0.10 + 0.05 = 0.15) with no wall-clock snap.
    let _b_land = bob.calc(0.05, vel, true, &params);
    assert!((bob.bobtime() - 0.15).abs() < 1e-6);
}

#[test]
fn gap_216_view_builder_keeps_bob_off_camera_eye_tracks_simorg_stairs_and_lag_defaults_zero() {
    // 1. `cl_viewmodel_lag` defaults to `"0"`.
    let cvars = CVarRegistry::new_with_defaults();
    assert_eq!(cvars.get_str("cl_viewmodel_lag"), "0");

    // 2. `ViewBuilder::build_parts` places bob in `FrameView.bob` without adding it to
    // `FrameView.eye` (no world-camera double-bob cancellation).
    let mut builder = ViewBuilder::new();
    let precache = PrecacheTables::default();
    let mut fx = ClientEffects::default();
    let userinfos = BTreeMap::new();
    let cd = GoldSrcClientData {
        health: 100.0,
        weapons: WEAPON_SUIT_BIT,
        origin: Vec3::new(0.0, 0.0, 36.0),
        view_ofs: Vec3::new(0.0, 0.0, 12.0),
        ..Default::default()
    };
    let mut pred = Prediction {
        predicted: true,
        simorg: Vec3::new(0.0, 0.0, 36.0),
        viewheight: Vec3::new(0.0, 0.0, 12.0),
        simvel: Vec3::new(250.0, 0.0, 0.0),
        onground: 0,
        ..Default::default()
    };
    let (v1, _) = builder.build_parts(
        &precache,
        &mut fx,
        &userinfos,
        Some(cd.clone()),
        Some(0),
        Some(&pred),
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &view_inputs(1.0),
    );
    assert!(v1.bob > 0.0);
    assert!((v1.eye.z - (36.0 + 12.0 + 0.03125)).abs() < 1e-4);

    // Viewmodel angles receive bob counter-offset cleanly.
    let (vm_yaw, vm_pitch, vm_roll) =
        calc_viewmodel_angles(90.0, 0.0, 0.0, v1.bob, ViewIdleAngles::default());
    assert!(vm_yaw < 90.0 && vm_pitch < 0.0 && vm_roll < 0.0);

    // 3. `StairSmoothState` tracks foot `simorg.z`, NOT `eye.z`:
    // Unduck on flat ground (`viewheight.z` 12 -> 28, `simorg.z` unchanged at 36.0) must NOT smooth!
    pred.viewheight.z = 28.0;
    let (v_unduck, _) = builder.build_parts(
        &precache,
        &mut fx,
        &userinfos,
        Some(cd.clone()),
        Some(0),
        Some(&pred),
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &view_inputs(1.016),
    );
    assert!(
        (v_unduck.eye.z - (36.0 + 28.0 + 0.03125)).abs() < 1e-4,
        "flat unduck must snap straight to standing eye, got {}",
        v_unduck.eye.z
    );

    // Stepping up a 12u stair (`simorg.z` 36 -> 48 while grounded) MUST smooth upward.
    pred.simorg.z = 48.0;
    let (v_stair, _) = builder.build_parts(
        &precache,
        &mut fx,
        &userinfos,
        Some(cd),
        Some(0),
        Some(&pred),
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &view_inputs(1.032),
    );
    assert!(
        v_stair.eye.z < (48.0 + 28.0 + 0.03125) - 4.0,
        "stair step <= 18u must smooth upward from 36, got {}",
        v_stair.eye.z
    );

    // Direct `StairSmoothState` unit verification: >18u step or airborne resets immediately.
    let mut stair = StairSmoothState::default();
    assert_eq!(stair.offset_ex(0.0, true, false, 0.016), 0.0);
    assert!(stair.offset_ex(12.0, true, false, 0.016) < 0.0);
    assert_eq!(stair.offset_ex(32.0, true, false, 0.016), 0.0);
    assert_eq!(stair.offset_ex(42.0, false, false, 0.016), 0.0);
}

#[test]
fn gap_217_cl_lw_retriggers_consecutive_identical_seqs_and_ignores_server_echo() {
    let pack = build_instant_demo_pack();
    let vfs = pack.to_vfs();
    let mut builder = ViewBuilder::new();
    builder.set_world_context(None, Some(vfs));

    let mut precache = PrecacheTables::default();
    precache.models.insert(
        10,
        PrecacheEntry {
            name: "models/v_m3.mdl".into(),
            download_size: 0,
            flags: 0,
        },
    );
    precache.models.insert(
        11,
        PrecacheEntry {
            name: "models/v_ak47.mdl".into(),
            download_size: 0,
            flags: 0,
        },
    );

    let mut fx = ClientEffects::default();
    let cd = GoldSrcClientData {
        health: 100.0,
        weapons: WEAPON_SUIT_BIT,
        fov: 90.0,
        viewmodel: 10,
        weaponanim: 0,
        ..Default::default()
    };
    let _ = builder.build_parts(
        &precache,
        &mut fx,
        &BTreeMap::new(),
        Some(cd.clone()),
        Some(0),
        None,
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &view_inputs(1.0),
    );

    // Consecutive identical predicted sequences (e.g., M3 shell insert 3 -> 3 -> 3) must restart
    // `animtime` from frame 0 every time under `cl_lw = true`.
    for (idx, t) in [1.50, 1.95, 2.40].into_iter().enumerate() {
        let mut inp = view_inputs(t);
        inp.cl_lw = true;
        inp.predicted_view_anims = vec![(3, 0)];
        let (fv, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd.clone()),
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &inp,
        );
        let vm = fv.viewmodel.expect("viewmodel");
        assert_eq!(vm.sequence, 3);
        assert!(
            (vm.animtime - t as f32).abs() < 1e-4,
            "insert #{idx} must restart animtime to {t}, got {}",
            vm.animtime
        );
    }

    // Delayed server `cd.weaponanim` + `svc_weaponanim` echo under `cl_lw` must NOT fight prediction.
    let mut cd_echo = cd.clone();
    cd_echo.weaponanim = 2;
    fx.hud.server_weapon_anim = Some(ViewAnim {
        sequence: 2,
        body: 0,
    });
    let (fv_echo, _) = builder.build_parts(
        &precache,
        &mut fx,
        &BTreeMap::new(),
        Some(cd_echo),
        Some(0),
        None,
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &view_inputs(2.50),
    );
    let vm_echo = fv_echo.viewmodel.expect("viewmodel");
    assert_eq!(vm_echo.sequence, 3);
    assert!((vm_echo.animtime - 2.40).abs() < 1e-4);

    // Consecutive `FiredEvent` shots (1 -> 1) restart cleanly.
    for t in [3.0, 3.8] {
        let shot = vec![FiredEvent {
            index: 1,
            name: Some("events/m3.sc".into()),
            flags: 0,
            args: EventArgs::default(),
            velocity: Vec3::ZERO,
            fx: EventFx::Weapon(WeaponFireFx {
                weapon: "m3",
                entity: 1,
                local: true,
                view_anim: Some(ViewAnim {
                    sequence: 1,
                    body: 0,
                }),
                muzzle_flash: true,
                shell: None,
                sound: None,
                bullets: None,
            }),
        }];
        let (fv_shot, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd.clone()),
            Some(0),
            None,
            EmitResult::default(),
            shot,
            Vec3::ZERO,
            &view_inputs(t),
        );
        let vm = fv_shot.viewmodel.expect("viewmodel");
        assert_eq!(vm.sequence, 1);
        assert!((vm.animtime - t as f32).abs() < 1e-4);
    }

    // Retail verification: confirm retail `v_*.mdl` `idle` sequences have `flags == 0` (non-looping)
    // and `v_m3.mdl` seq 3 fires frame-0 event 5004 (`m3_insertshell.wav`) on consecutive `3 -> 3`.
    if let Some(retail) = open_retail_vfs() {
        let v_m3 = StudioModel::load(&retail, "models/v_m3.mdl").expect("load retail v_m3.mdl");
        assert_eq!(
            v_m3.sequences[0].flags & 1,
            0,
            "retail v_m3.mdl idle must be non-looping (flags == 0)"
        );
        let mut rb = ViewBuilder::new();
        rb.set_world_context(None, Some(retail));
        let _ = rb.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd.clone()),
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &view_inputs(1.0),
        );
        for t in [1.5, 2.0] {
            let mut inp = view_inputs(t);
            inp.predicted_view_anims = vec![(3, 0)];
            let (fv, _) = rb.build_parts(
                &precache,
                &mut fx,
                &BTreeMap::new(),
                Some(cd.clone()),
                Some(0),
                None,
                EmitResult::default(),
                Vec::new(),
                Vec3::ZERO,
                &inp,
            );
            assert_eq!(
                fv.anim_sounds,
                vec!["weapons/m3_insertshell.wav".to_string()],
                "retail v_m3.mdl seq 3 at {t} must fire frame-0 5004 sound"
            );
        }
    }
}

#[test]
fn gap_218_cl_corpse_spawns_posed_studio_entity_and_fades_after_corpsestay() {
    // 1. Direct class-model path resolution assertions (`urban` -> `models/player/urban/urban.mdl`).
    assert_eq!(
        resolve_corpse_model_path("urban").as_deref(),
        Some("models/player/urban/urban.mdl")
    );
    assert_eq!(
        resolve_corpse_model_path("leet").as_deref(),
        Some("models/player/leet/leet.mdl")
    );
    assert_eq!(
        resolve_corpse_model_path("models/player/gign/gign.mdl").as_deref(),
        Some("models/player/gign/gign.mdl")
    );
    assert_eq!(resolve_corpse_model_path(""), None);

    let pack = build_instant_demo_pack();
    let vfs = pack.to_vfs();
    let mut builder = ViewBuilder::new();
    builder.set_world_context(None, Some(vfs));
    let precache = PrecacheTables::default();
    let mut fx = ClientEffects::default();

    // 2. Encode and decode two real `ClCorpse` UserMsgs:
    //    - `urban` with `time_diff = -150` (-1.5s anim offset -> already 1.5s into death sequence)
    //    - `leet` with `time_diff = 0` (0.0s anim offset -> starts at frame 0)
    let wire_urban = CsUserMsg::ClCorpse {
        model: "urban".to_string(),
        origin: [100 * 128, -50 * 128, 24 * 128],
        angles: Vec3::new(0.0, 90.0, 0.0),
        time_diff: -150,
        sequence: 10,
        body: 2,
        team: 2,
        player_id: 3,
    };
    let (name, bytes) = encode_cs_usermsg(&wire_urban);
    assert_eq!(name, "ClCorpse");
    let decoded = decode_cs_usermsg("ClCorpse", &bytes).expect("decode ClCorpse urban");
    fx.hud.handle(
        &SvcMessage::UserMsg {
            id: 122,
            name: "ClCorpse".into(),
            decoded,
        },
        10.0,
    );

    let wire_leet = CsUserMsg::ClCorpse {
        model: "leet".to_string(),
        origin: [200 * 128, 30 * 128, 24 * 128],
        angles: Vec3::new(0.0, 180.0, 0.0),
        time_diff: 0,
        sequence: 11,
        body: 1,
        team: 1,
        player_id: 4,
    };
    let (_, bytes_leet) = encode_cs_usermsg(&wire_leet);
    let decoded_leet = decode_cs_usermsg("ClCorpse", &bytes_leet).expect("decode ClCorpse leet");
    fx.hud.handle(
        &SvcMessage::UserMsg {
            id: 122,
            name: "ClCorpse".into(),
            decoded: decoded_leet,
        },
        10.0,
    );

    // Verify `time_diff` decoded into `CorpseRecord.delay` (centiseconds -> seconds).
    assert!((fx.hud.corpses[0].delay - (-1.5)).abs() < 1e-4);
    assert!((fx.hud.corpses[1].delay - 0.0).abs() < 1e-4);

    let mut inp = view_inputs(10.0);
    inp.corpsestay = 5.0;
    let (fv0, _) = builder.build_parts(
        &precache,
        &mut fx,
        &BTreeMap::new(),
        None,
        Some(0),
        None,
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &inp,
    );
    let corpse0 = fv0
        .scene
        .entities
        .iter()
        .find(|e| e.renderfx == RENDERFX_DEAD_PLAYER && e.sequence == 10)
        .expect("ClCorpse urban must spawn a posed StudioModel entity");
    let corpse_leet = fv0
        .scene
        .entities
        .iter()
        .find(|e| e.renderfx == RENDERFX_DEAD_PLAYER && e.sequence == 11)
        .expect("ClCorpse leet must spawn a posed StudioModel entity");

    // Assert exact resolved player class model paths on the spawned RenderEntities.
    assert_eq!(
        builder.models().get(corpse0.model).map(|m| m.name.as_str()),
        Some("models/player/urban/urban.mdl"),
        "urban ClCorpse must resolve to models/player/urban/urban.mdl"
    );
    assert_eq!(
        builder
            .models()
            .get(corpse_leet.model)
            .map(|m| m.name.as_str()),
        Some("models/player/leet/leet.mdl"),
        "leet ClCorpse must resolve to models/player/leet/leet.mdl"
    );

    // Assert `time_diff = -150` advances death animation by 1.5s relative to `time_diff = 0`
    // (`elapsed = (age - delay).max(0)`, `animtime = entity_time - elapsed`).
    assert!(
        ((corpse_leet.animtime - corpse0.animtime) - 1.5).abs() < 1e-3,
        "time_diff=-150 must shift animtime back by 1.5s vs time_diff=0 (urban={}, leet={})",
        corpse0.animtime,
        corpse_leet.animtime
    );

    assert!((corpse0.origin - Vec3::new(100.0, -50.0, 24.0)).length() < 0.25);
    assert_eq!(corpse0.angles, Vec3::new(0.0, 90.0, 0.0));
    assert_eq!(corpse0.sequence, 10);
    assert_eq!(corpse0.body, 2);
    assert_eq!(corpse0.rendermode, EntRenderMode::Normal);
    assert_eq!(corpse0.renderamt, 255);

    // At t = 16.0 (age 6.0s = 1.0s into 2.0s fade after 5.0s corpsestay): translucent fade.
    inp.now = 16.0;
    let (fv_fade, _) = builder.build_parts(
        &precache,
        &mut fx,
        &BTreeMap::new(),
        None,
        Some(0),
        None,
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &inp,
    );
    let corpse_fade = fv_fade
        .scene
        .entities
        .iter()
        .find(|e| e.sequence == 10 && e.body == 2)
        .expect("fading corpse still rendered");
    assert_eq!(corpse_fade.rendermode, EntRenderMode::TransTexture);
    assert!((i16::from(corpse_fade.renderamt) - 128).abs() <= 2);

    // After stay + fade: removed from scene.
    inp.now = 17.5;
    let (fv_gone, _) = builder.build_parts(
        &precache,
        &mut fx,
        &BTreeMap::new(),
        None,
        Some(0),
        None,
        EmitResult::default(),
        Vec::new(),
        Vec3::ZERO,
        &inp,
    );
    assert!(
        fv_gone.scene.entities.iter().all(|e| e.sequence != 10),
        "expired corpse must be removed"
    );
}

#[test]
fn gap_220_menu_music_plays_gamestartup_ignores_bgmvolume_and_stops_on_map_join() {
    let mut mc = MusicController::new();
    // `bgmvolume 0` (`bgm_enabled = false`) must NOT mute MP3 menu music (`MP3Volume` governs it).
    mc.set_params(0.65, false, 2.0);
    mc.sync_menu_music(true, Some("media/gamestartup.mp3"));
    let cmds = mc.step(0.01);
    assert!(matches!(
        cmds.first(),
        Some(MusicCommand::Play { path, looping: true, volume })
            if path == "media/gamestartup.mp3" && (*volume - 0.65).abs() < 0.01
    ));

    // `bgmvolume 0` DOES mute legacy `CdTrack` playback.
    let mut cd_mc = MusicController::new();
    cd_mc.set_params(0.65, false, 2.0);
    cd_mc.handle_svc_cdtrack(2, 1);
    assert_eq!(cd_mc.effective_volume(), 0.0);

    // Leaving menu (map start) stops `gamestartup.mp3` immediately.
    mc.sync_menu_music(false, Some("media/gamestartup.mp3"));
    let stop_cmds = mc.step(0.01);
    assert!(stop_cmds.contains(&MusicCommand::Stop));
    assert!(mc.current_path().is_none());
    // End-to-end `AudioEngine::sync_menu_music` state assertions live in
    // `crates/cs-client/src/audio/gap_regress_c6_audio.rs`.
}

#[test]
fn gap_223_scoped_aug_sg552_viewmodel_stays_visible_and_camera_narrows_viewmodel_fov() {
    let pack = build_instant_demo_pack();
    let vfs = pack.to_vfs();
    let mut builder = ViewBuilder::new();
    builder.set_world_context(None, Some(vfs));
    let mut precache = PrecacheTables::default();
    precache.models.insert(
        10,
        PrecacheEntry {
            name: "models/v_aug.mdl".into(),
            download_size: 0,
            flags: 0,
        },
    );
    let mut fx = ClientEffects::default();

    // Unzoomed (`fov = 90`) vs AUG/SG552 zoomed (`fov = 55`) vs Sniper (`fov = 40`).
    for (fov, expect_vm) in [(90.0, true), (55.0, true), (40.0, false)] {
        let cd = GoldSrcClientData {
            health: 100.0,
            weapons: WEAPON_SUIT_BIT,
            fov,
            viewmodel: 10,
            ..Default::default()
        };
        let (fv, _) = builder.build_parts(
            &precache,
            &mut fx,
            &BTreeMap::new(),
            Some(cd),
            Some(0),
            None,
            EmitResult::default(),
            Vec::new(),
            Vec3::ZERO,
            &view_inputs(1.0),
        );
        assert!((fv.fov - fov).abs() < 1e-4);
        assert_eq!(fv.viewmodel.is_some(), expect_vm, "fov={fov}");
    }

    // Camera viewmodel projection matrix narrows proportionally when `viewmodel_fov` scales by `55/90`.
    let cam = Camera::default();
    let base_vm_fov = 90.0f32;
    let zoomed_vm_fov = base_vm_fov * (55.0 / 90.0);
    let p_unzoomed = cam.viewmodel_proj_matrix_yfov(1280.0, 720.0, base_vm_fov, "widescreen", true);
    let p_zoomed = cam.viewmodel_proj_matrix_yfov(1280.0, 720.0, zoomed_vm_fov, "widescreen", true);
    let expected_ratio = (45.0f32.to_radians().tan()) / (27.5f32.to_radians().tan());
    let actual_ratio = p_zoomed.x_axis.x / p_unzoomed.x_axis.x;
    assert!(
        (actual_ratio - expected_ratio).abs() < 1e-4,
        "zoomed viewmodel_fov must narrow projection by tan(45)/tan(27.5)={expected_ratio}, got {actual_ratio}"
    );
    assert!(
        (p_zoomed.y_axis.y / p_unzoomed.y_axis.y - expected_ratio).abs() < 1e-4,
        "vertical viewmodel projection must narrow identically"
    );
}

#[test]
fn gap_224_skybox_up_and_dn_quad_seams_align_with_goldsrc_orientation() {
    let quads = goldsrc_sky_face_quads();
    let edge_verts = |q: [[f32; 3]; 4], e: usize| [q[e], q[(e + 1) % 4]];

    // Every edge of `up` (4) and `dn` (5) must share an exact 3D edge with one of the 4 side
    // faces (`rt=0, bk=1, lf=2, ft=3`), AND its UVs must align seamlessly across the shared edge!
    let sample_edge = |img: &[u8], w: usize, h: usize, edge: usize, t: f32| -> [f32; 3] {
        let max_x = (w - 1) as f32;
        let max_y = (h - 1) as f32;
        let (u, v) = match edge {
            0 => (t, 0.0),
            1 => (1.0, t),
            2 => (1.0 - t, 1.0),
            _ => (0.0, 1.0 - t),
        };
        let px = (u * max_x).round() as usize;
        let py = (v * max_y).round() as usize;
        let off = (py * w + px) * 4;
        [
            f32::from(img[off]),
            f32::from(img[off + 1]),
            f32::from(img[off + 2]),
        ]
    };

    let seam_mse = |faces: &[RgbaImageData; 6], q: &[[[f32; 3]; 4]; 6], cap_idx: usize| -> f64 {
        let cap = &faces[cap_idx];
        let mut sum = 0.0f64;
        let mut n = 0usize;
        for (side_idx, side) in faces.iter().enumerate().take(4) {
            for ce in 0..4 {
                let [ca, cb] = edge_verts(q[cap_idx], ce);
                for se in 0..4 {
                    let [sa, sb] = edge_verts(q[side_idx], se);
                    let same = ca == sa && cb == sb;
                    let rev = ca == sb && cb == sa;
                    if !same && !rev {
                        continue;
                    }
                    for k in 0..16 {
                        let t = k as f32 / 15.0;
                        let ts = if same { t } else { 1.0 - t };
                        let c0 =
                            sample_edge(&cap.rgba, cap.width as usize, cap.height as usize, ce, t);
                        let c1 = sample_edge(
                            &side.rgba,
                            side.width as usize,
                            side.height as usize,
                            se,
                            ts,
                        );
                        for ch in 0..3 {
                            let d = f64::from(c0[ch] - c1[ch]);
                            sum += d * d;
                        }
                        n += 3;
                    }
                }
            }
        }
        assert!(n > 0, "cap {cap_idx} must match 4 side edges");
        sum / (n as f64)
    };

    // Synthetic continuous 3D skybox cube: project each pixel's 3D direction onto RGB so any
    // 90° UV rotation error creates massive seam MSE while GoldSrc orientation gives ~0 MSE.
    let w = 16usize;
    let h = 16usize;
    let faces: [RgbaImageData; 6] = std::array::from_fn(|fi| {
        let q = quads[fi];
        let mut rgba = vec![0u8; w * h * 4];
        for py in 0..h {
            let v = py as f32 / (h - 1) as f32;
            for px in 0..w {
                let u = px as f32 / (w - 1) as f32;
                let top = Vec3::from(q[0]).lerp(Vec3::from(q[1]), u);
                let bot = Vec3::from(q[3]).lerp(Vec3::from(q[2]), u);
                let p = top.lerp(bot, v).normalize();
                let off = (py * w + px) * 4;
                rgba[off] = ((p.x * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[off + 1] = ((p.y * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[off + 2] = ((p.z * 0.5 + 0.5) * 255.0).round() as u8;
                rgba[off + 3] = 255;
            }
        }
        RgbaImageData {
            width: w as u32,
            height: h as u32,
            rgba,
        }
    });

    let mut unrotated = quads;
    let s = 100.0f32;
    unrotated[4] = [[-s, -s, s], [s, -s, s], [s, s, s], [-s, s, s]];
    unrotated[5] = [[-s, s, -s], [s, s, -s], [s, -s, -s], [-s, -s, -s]];
    assert!(seam_mse(&faces, &quads, 4) < 1e-6);
    assert!(seam_mse(&faces, &quads, 5) < 1e-6);
    assert!(seam_mse(&faces, &unrotated, 4) > 1000.0);
    assert!(seam_mse(&faces, &unrotated, 5) > 1000.0);

    // Retail verification on `desert` (`de_dust2`) and `office` (`cs_office`).
    if let Some(retail) = open_retail_vfs() {
        for (name, max_up, max_dn) in [("office", 25.0, 25.0), ("desert", 30.0, 150.0)] {
            let sky = SkyboxTextures::load(&retail, name);
            let up_mse = seam_mse(&sky.faces, &quads, 4);
            let dn_mse = seam_mse(&sky.faces, &quads, 5);
            let bad_up = seam_mse(&sky.faces, &unrotated, 4);
            let bad_dn = seam_mse(&sky.faces, &unrotated, 5);
            assert!(
                up_mse < max_up && up_mse < bad_up * 0.25,
                "retail {name} up seam MSE={up_mse:.2} (unrotated={bad_up:.2})"
            );
            assert!(
                dn_mse < max_dn && dn_mse < bad_dn * 0.25,
                "retail {name} dn seam MSE={dn_mse:.2} (unrotated={bad_dn:.2})"
            );
        }
    }
}

fn make_weather_test_bsp() -> BspMap {
    // Leafs:
    // 0 (-1): CONTENTS_SOLID
    // 1 (-2): CONTENTS_EMPTY
    // 2 (-3): CONTENTS_SKY
    // 3 (-4): CONTENTS_WATER
    //
    // Planes:
    // 0: x = 0   (+X -> outdoor >=0, indoor <0)
    // 1: z = 256 (+Z -> sky >=256)
    // 2: z = 0   (+Z -> empty/water >=0, solid floor <0)
    // 3: y = 0   (+Y -> water pool >=0, dry floor <0)
    // 4: z = 32  (+Z -> empty >=32, water <32)
    // 5: z = 128 (+Z -> solid roof >=128, empty room <128)
    BspMap {
        name: "weather_test".into(),
        skyname: "desert".into(),
        entities: Vec::new(),
        spawns: Vec::new(),
        hostage_spawns: Vec::new(),
        brush_entities: Vec::new(),
        planes: vec![
            Plane {
                normal: Vec3::X,
                dist: 0.0,
                plane_type: 0,
            },
            Plane {
                normal: Vec3::Z,
                dist: 256.0,
                plane_type: 2,
            },
            Plane {
                normal: Vec3::Z,
                dist: 0.0,
                plane_type: 2,
            },
            Plane {
                normal: Vec3::Y,
                dist: 0.0,
                plane_type: 1,
            },
            Plane {
                normal: Vec3::Z,
                dist: 32.0,
                plane_type: 2,
            },
            Plane {
                normal: Vec3::Z,
                dist: 128.0,
                plane_type: 2,
            },
        ],
        vertices_raw: Vec::new(),
        visibility: Vec::new(),
        nodes: vec![
            Node {
                plane: 0,
                children: [1, 4],
                mins: [-1024; 3],
                maxs: [1024; 3],
                first_face: 0,
                num_faces: 0,
            },
            Node {
                plane: 1,
                children: [-3, 2],
                mins: [0, -1024, -64],
                maxs: [1024, 1024, 1024],
                first_face: 0,
                num_faces: 0,
            },
            Node {
                plane: 2,
                children: [3, -1],
                mins: [0, -1024, -64],
                maxs: [1024, 1024, 256],
                first_face: 0,
                num_faces: 0,
            },
            Node {
                plane: 3,
                children: [5, -2],
                mins: [0, -1024, 0],
                maxs: [1024, 1024, 256],
                first_face: 0,
                num_faces: 0,
            },
            Node {
                plane: 5,
                children: [-1, 6],
                mins: [-1024, -1024, -64],
                maxs: [0, 1024, 1024],
                first_face: 0,
                num_faces: 0,
            },
            Node {
                plane: 4,
                children: [-2, -4],
                mins: [0, 0, 0],
                maxs: [1024, 1024, 256],
                first_face: 0,
                num_faces: 0,
            },
            Node {
                plane: 2,
                children: [-2, -1],
                mins: [-1024, -1024, -64],
                maxs: [0, 1024, 128],
                first_face: 0,
                num_faces: 0,
            },
        ],
        texinfos: vec![TexInfo {
            s_vec: Vec3::X,
            s_shift: 0.0,
            t_vec: Vec3::Y,
            t_shift: 0.0,
            miptex: 0,
            flags: 0,
        }],
        faces: Vec::new(),
        lighting: Vec::new(),
        clipnodes: Vec::new(),
        leafs: vec![
            Leaf {
                contents: CONTENTS_SOLID,
                vis_offset: -1,
                mins: [-1024; 3],
                maxs: [1024; 3],
                first_mark_surface: 0,
                num_mark_surfaces: 0,
                ambient_levels: [0; 4],
            },
            Leaf {
                contents: CONTENTS_EMPTY,
                vis_offset: -1,
                mins: [-1024; 3],
                maxs: [1024; 3],
                first_mark_surface: 0,
                num_mark_surfaces: 0,
                ambient_levels: [0; 4],
            },
            Leaf {
                contents: CONTENTS_SKY,
                vis_offset: -1,
                mins: [-1024; 3],
                maxs: [1024; 3],
                first_mark_surface: 0,
                num_mark_surfaces: 0,
                ambient_levels: [0; 4],
            },
            Leaf {
                contents: CONTENTS_WATER,
                vis_offset: -1,
                mins: [-1024; 3],
                maxs: [1024; 3],
                first_mark_surface: 0,
                num_mark_surfaces: 0,
                ambient_levels: [0; 4],
            },
        ],
        mark_surfaces: Vec::new(),
        edges: Vec::new(),
        surf_edges: Vec::new(),
        models: vec![BspModel {
            mins: Vec3::splat(-1024.0),
            maxs: Vec3::splat(1024.0),
            origin: Vec3::ZERO,
            head_nodes: [0, 0, 0, 0],
            vis_leafs: 4,
            first_face: 0,
            num_faces: 0,
        }],
        textures: Vec::new(),
        lightmap_atlas: LightmapAtlas {
            width: 0,
            height: 0,
            rgba: Vec::new(),
            packed_faces: 0,
        },
        render_vertices: Vec::new(),
        render_indices: Vec::new(),
        batches: Vec::new(),
    }
}

#[test]
fn gap_227_outdoor_weather_clips_indoor_roofs_and_emits_wsplash3_on_ground_and_water() {
    let bsp = make_weather_test_bsp();
    let coll = Arc::new(WorldCollision::from_bsp(&bsp));

    // 1. Indoor column under solid ceiling (`x = -200`) MUST be rejected (`None`).
    assert!(
        clip_outdoor_weather_column(&coll, -200.0, -100.0, 36.0, 120.0).is_none(),
        "indoor column under solid ceiling must be clipped out"
    );

    // 2. Outdoor dry ground (`x = 200, y = -200`) -> `kill_z ~= 0.0` (BSP DIST_EPSILON 1/32), `hits_water == false`.
    let dry = clip_outdoor_weather_column(&coll, 200.0, -200.0, 36.0, 220.0)
        .expect("outdoor dry column under CONTENTS_SKY must be accepted");
    assert!((dry.1 - 0.0).abs() < 0.05 && !dry.2, "dry={dry:?}");

    // 3. Outdoor water pool (`x = 200, y = 200`) -> `kill_z == 32.0`, `hits_water == true`.
    let water = clip_outdoor_weather_column(&coll, 200.0, 200.0, 48.0, 220.0)
        .expect("outdoor water column under CONTENTS_SKY must be accepted");
    assert!((water.1 - 32.0).abs() < 1.0 && water.2, "water={water:?}");

    // 4. `step_weather_world` across modes 1 (rain), 2 (snow), 3 (heavy rain):
    // Indoor camera deep inside (`x = -600`, out of +-384 outdoor reach) spawns ZERO particles;
    // outdoor camera spawns drops that hit `kill_z` and emit `wsplash3` splashes.
    for mode in [1u8, 2u8, 3u8] {
        let mut ps = ParticleSystem::new();
        for step in 0..10 {
            ps.step_weather_world(
                f64::from(step) * 0.05,
                0.05,
                mode,
                2,
                Vec3::new(-600.0, 0.0, 36.0),
                Some(&coll),
            );
        }
        assert_eq!(
            ps.weather_particle_count(),
            0,
            "mode {mode} must spawn 0 indoor particles when camera is deep under roof"
        );

        // 4a. Outdoor WATER pool (`x = 500, y = 500` keeps +-384 inside x > 0, y > 0 water).
        ps.clear();
        let mut water_splashes = Vec::new();
        for step in 0..25 {
            let now = f64::from(step) * 0.05;
            ps.step_weather_world(
                now,
                0.05,
                mode,
                2,
                Vec3::new(500.0, 500.0, 48.0),
                Some(&coll),
            );
            ps.step(now + 0.05, 0.05);
            water_splashes.extend(ps.drain_weather_splashes());
        }
        assert!(
            ps.weather_particle_count() > 0,
            "mode {mode} outdoor water drops"
        );
        if mode != 2 {
            assert!(
                !water_splashes.is_empty(),
                "mode {mode} rain over water must emit splash events"
            );
            assert!(
                water_splashes.iter().all(|s| s.on_water),
                "mode {mode} rain over water pool must set on_water=true, got {water_splashes:?}"
            );
        }

        // 4b. Outdoor DRY ground (`x = 500, y = -500` keeps +-384 inside x > 0, y < 0 dry ground).
        ps.clear();
        let mut ground_splashes = Vec::new();
        for step in 0..25 {
            let now = f64::from(step) * 0.05;
            ps.step_weather_world(
                now,
                0.05,
                mode,
                2,
                Vec3::new(500.0, -500.0, 48.0),
                Some(&coll),
            );
            ps.step(now + 0.05, 0.05);
            ground_splashes.extend(ps.drain_weather_splashes());
        }
        assert!(
            ps.weather_particle_count() > 0,
            "mode {mode} outdoor dry drops"
        );
        if mode != 2 {
            assert!(
                !ground_splashes.is_empty(),
                "mode {mode} rain over dry ground must emit splash events"
            );
            assert!(
                ground_splashes.iter().all(|s| !s.on_water),
                "mode {mode} rain over dry ground must set on_water=false, got {ground_splashes:?}"
            );
        }
    }

    // 5. `ViewBuilder::build_parts` wires `fx.hud.weather = 1` -> `sprites/wsplash3.spr` entities
    //    with distinct scales for water (`0.22`) vs dry ground (`0.12`).
    for (label, cam_pos, expected_scale) in [
        ("water", Vec3::new(500.0, 500.0, 48.0), 0.22f32),
        ("dry ground", Vec3::new(500.0, -500.0, 48.0), 0.12f32),
    ] {
        let mut builder = ViewBuilder::new();
        builder.set_world_context(Some(Arc::clone(&coll)), None);
        let precache = PrecacheTables::default();
        let mut fx = ClientEffects::default();
        fx.hud.weather = 1;
        let cd = GoldSrcClientData {
            health: 100.0,
            weapons: WEAPON_SUIT_BIT,
            origin: cam_pos,
            view_ofs: Vec3::new(0.0, 0.0, 17.0),
            ..Default::default()
        };
        let mut seen_scales = Vec::new();
        for step in 0..30 {
            let mut inp = view_inputs(f64::from(step) * 0.04);
            inp.frametime = 0.04;
            inp.cl_weather = true;
            inp.cl_weather_density = 2;
            let (fv, _) = builder.build_parts(
                &precache,
                &mut fx,
                &BTreeMap::new(),
                Some(cd.clone()),
                Some(0),
                None,
                EmitResult::default(),
                Vec::new(),
                Vec3::ZERO,
                &inp,
            );
            for e in &fv.scene.entities {
                if builder
                    .models()
                    .get(e.model)
                    .is_some_and(|m| m.name == "sprites/wsplash3.spr")
                {
                    seen_scales.push(e.scale);
                }
            }
            if !seen_scales.is_empty() {
                break;
            }
        }
        assert!(
            !seen_scales.is_empty(),
            "ViewBuilder must emit sprites/wsplash3.spr entities on {label}"
        );
        assert!(
            seen_scales
                .iter()
                .all(|&sc| (sc - expected_scale).abs() < 1e-3),
            "{label} wsplash3 scale must be {expected_scale}, got {seen_scales:?}"
        );
    }

    // 6. Retail `de_aztec` / `cs_office` verification if installed.
    if let Some(retail) = open_retail_vfs() {
        let mut loaded_maps = 0usize;
        for map_name in ["cs_office", "de_aztec"] {
            let Ok(map) = BspMap::load(&retail, map_name) else {
                continue;
            };
            loaded_maps += 1;
            let rcoll = WorldCollision::from_bsp(&map);
            let mut indoor = None;
            let mut outdoor = None;
            for ent in &map.entities {
                let Some(org) = ent.get_vec3("origin") else {
                    continue;
                };
                let probe = org + Vec3::new(0.0, 0.0, 16.0);
                if rcoll.point_contents(probe, Hull::Point) != CONTENTS_EMPTY {
                    continue;
                }
                let up = rcoll.trace_world(probe, probe + Vec3::new(0.0, 0.0, 4096.0), Hull::Point);
                if up.all_solid || up.start_solid {
                    continue;
                }
                let sky = up.hit_sky
                    || rcoll.point_contents(up.end_pos + Vec3::new(0.0, 0.0, 2.0), Hull::Point)
                        == CONTENTS_SKY
                    || rcoll
                        .trace_texture(0, probe, up.end_pos + Vec3::new(0.0, 0.0, 4.0))
                        .is_some_and(|t| t.eq_ignore_ascii_case("sky"));
                if sky {
                    outdoor.get_or_insert(org);
                } else {
                    indoor.get_or_insert(org);
                }
            }
            let ind = indoor.unwrap_or_else(|| {
                panic!("{map_name} must contain at least one indoor entity under non-sky ceiling")
            });
            assert!(
                clip_outdoor_weather_column(&rcoll, ind.x, ind.y, ind.z, ind.z + 160.0).is_none(),
                "{map_name} indoor entity {ind:?} must reject weather"
            );
            let out = outdoor.unwrap_or_else(|| {
                panic!("{map_name} must contain at least one outdoor entity under CONTENTS_SKY")
            });
            let mut ps = ParticleSystem::new();
            for step in 0..10 {
                ps.step_weather_world(f64::from(step) * 0.05, 0.05, 1, 2, out, Some(&rcoll));
            }
            assert!(
                ps.weather_particle_count() > 0,
                "{map_name} outdoor entity {out:?} must spawn rain"
            );
        }
        assert!(
            loaded_maps > 0,
            "retail VFS discovered but neither cs_office nor de_aztec loaded"
        );
    }
}
