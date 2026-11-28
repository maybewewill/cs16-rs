//! GAP-091: the `env_*`, trigger and item classes the audit listed, against retail `mp.dll`:
//! `CEnvRender` (default `renderamt` 0), `CEnvSpark` (0x1005cab0 / 0x1005c660 / 0x1005c5d0),
//! `CGibShooter` / `CEnvShooter` (0x10072e10 / 0x10072710 / 0x10070400), `CLightning` as a
//! server-side beam (0x10073300, `BeamUpdateVars` 0x1006fe60), `CAmbientGeneric::Spawn`
//! (0x100adda0), `CBaseTrigger::ActivateMultiTrigger` (0x100b1de0), `CDecal`, `CEnvLight`.
//! `item_generic` and a `sequencename` key do not exist in retail `mp.dll`.

mod common;

use common::{Bench, entity, stub_spawns};
use cs_engine::consts::{EF_NODRAW, FL_CUSTOMENTITY};
use cs_engine::{EdictId, EngineApi, GameDll};
use cs_game::player::{Team, dmg};
use cs_proto48::messages::SvcMessage;
use cs_proto48::tempent::te;
use cs_proto48::usermsg::CsUserMsg;
use glam::Vec3;

fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn bench(extra: Vec<cs_assets::bsp::Entity>) -> Bench {
    let mut map = stub_spawns();
    map.extend(extra);
    let mut b = Bench::with_userinfo(
        cs_engine::ServerMap::stub_with_entities("test", map),
        1,
        &[],
    );
    b.idle_cmds = true;
    b.step(4);
    b.run(|game, eng| {
        eng.set_cvar("sv_gravity", "0");
        eng.set_cvar("mp_freezetime", "0");
        game.restart_round_now(eng);
        assert!(game.spawn_player(eng, 0, Team::Ct, 0));
    });
    b.step(2);
    b
}

fn temp_ents(b: &Bench, kind: u8) -> usize {
    b.probe
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == kind))
        .count()
}

fn retail_vfs() -> Option<cs_vfs::Vfs> {
    let vfs = common::discover();
    if vfs.is_none() {
        if std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1") {
            panic!("CS16_REQUIRE_RETAIL=1 but no retail assets");
        }
        eprintln!("skipped: no retail assets");
    }
    vfs
}

#[test]
fn gap_091_env_render_without_renderamt_hides_its_target() {
    let mut b = bench(vec![
        entity(&[
            ("classname", "env_glow"),
            ("targetname", "victim"),
            ("renderamt", "255"),
            ("rendermode", "4"),
        ]),
        entity(&[
            ("classname", "env_render"),
            ("targetname", "hide"),
            ("target", "victim"),
        ]),
    ]);
    b.run(|game, eng| {
        let victim = cs_game::targets::find_by_targetname(eng, None, "victim").unwrap();
        assert_eq!(eng.ent(victim).unwrap().renderamt, 255);
        let hide = cs_game::targets::find_by_targetname(eng, None, "hide").unwrap();
        game.test_use_entity(eng, hide);
        assert_eq!(
            eng.ent(victim).unwrap().renderamt,
            0,
            "an omitted renderamt is 0, not 255 (cs_italy's chickens)"
        );
    });
}

#[test]
fn gap_091_item_generic_and_sequencename_do_not_exist_in_retail() {
    let mut b = bench(vec![
        entity(&[
            ("classname", "item_generic"),
            ("model", "models/w_9mmhandgun.mdl"),
            ("sequencename", "idle"),
        ]),
        entity(&[
            ("classname", "cycler"),
            ("model", "models/w_9mmhandgun.mdl"),
            ("sequencename", "idle"),
        ]),
    ]);
    b.run(|_, eng| {
        assert!(
            eng.find_by_classname(None, "item_generic").is_none(),
            "retail mp.dll has no item_generic export: the engine frees the entity"
        );
        let cycler = eng.find_by_classname(None, "cycler").unwrap();
        assert_eq!(
            eng.ent(cycler).unwrap().sequence,
            0,
            "sequencename is not a key"
        );
    });
}

#[test]
fn gap_091_env_spark_non_toggle_always_sparks_and_cannot_be_used() {
    let mut b = bench(vec![entity(&[
        ("classname", "env_spark"),
        ("targetname", "always"),
        ("MaxDelay", "0.3"),
        ("origin", "0 0 200"),
    ])]);
    b.probe.clear_messages();
    b.step(300);
    assert!(
        temp_ents(&b, te::SPARKS) >= 3,
        "a plain spark thinks forever"
    );
    b.run(|game, eng| {
        let always = cs_game::targets::find_by_targetname(eng, None, "always").unwrap();
        game.test_use_entity(eng, always);
    });
    b.step(10);
    b.probe.clear_messages();
    b.step(300);
    assert!(
        temp_ents(&b, te::SPARKS) >= 3,
        "Use does nothing to a spark without SF_SPARK_TOGGLE (SetUse(NULL))"
    );
}

#[test]
fn gap_091_env_spark_toggle_start_on_stops_and_starts_by_use() {
    // SF_SPARK_TOGGLE (32) + SF_SPARK_STARTON (64).
    let mut b = bench(vec![entity(&[
        ("classname", "env_spark"),
        ("targetname", "toggle"),
        ("MaxDelay", "0.3"),
        ("spawnflags", "96"),
        ("origin", "0 0 200"),
    ])]);
    b.probe.clear_messages();
    b.step(300);
    assert!(temp_ents(&b, te::SPARKS) >= 3, "START_ON toggle runs");
    b.run(|game, eng| {
        let t = cs_game::targets::find_by_targetname(eng, None, "toggle").unwrap();
        game.test_use_entity(eng, t);
    });
    b.step(40);
    b.probe.clear_messages();
    b.step(300);
    assert_eq!(temp_ents(&b, te::SPARKS), 0, "SparkStop");
    b.run(|game, eng| {
        let t = cs_game::targets::find_by_targetname(eng, None, "toggle").unwrap();
        game.test_use_entity(eng, t);
    });
    b.step(300);
    assert!(temp_ents(&b, te::SPARKS) >= 3, "SparkStart");
}

#[test]
fn gap_091_env_spark_toggle_without_start_on_waits_for_use() {
    let mut b = bench(vec![entity(&[
        ("classname", "env_spark"),
        ("targetname", "idle"),
        ("MaxDelay", "0.3"),
        ("spawnflags", "32"),
        ("origin", "0 0 200"),
    ])]);
    b.probe.clear_messages();
    b.step(300);
    assert_eq!(
        temp_ents(&b, te::SPARKS),
        0,
        "no START_ON: silent until used"
    );
    b.run(|game, eng| {
        let t = cs_game::targets::find_by_targetname(eng, None, "idle").unwrap();
        game.test_use_entity(eng, t);
    });
    b.step(300);
    assert!(temp_ents(&b, te::SPARKS) >= 3);
}

#[test]
fn gap_091_env_shooter_throws_gib_entities_along_its_angles() {
    let shooter = |name: &str, origin: &str, angles: &str| {
        entity(&[
            ("classname", "env_shooter"),
            ("targetname", name),
            ("origin", origin),
            ("angles", angles),
            ("shootmodel", "models/w_9mmhandgun.mdl"),
            ("m_iGibs", "3"),
            ("m_flVelocity", "100"),
            ("m_flVariance", "0"),
            ("m_flGibLife", "10"),
            ("delay", "0.1"),
            ("shootsounds", "1"),
        ])
    };
    let mut b = bench(vec![
        shooter("east", "0 0 400", "0 0 0"),
        shooter("north", "0 500 400", "0 90 0"),
    ]);
    let gibs = |eng: &EngineApi<'_>| {
        let mut out = Vec::new();
        let mut cursor = None;
        while let Some(id) = eng.find_by_classname(cursor, "gib") {
            cursor = Some(id);
            out.push(id);
        }
        out
    };
    b.run(move |game, eng| {
        let east = cs_game::targets::find_by_targetname(eng, None, "east").unwrap();
        game.test_use_entity(eng, east);
        assert!(gibs(eng).is_empty(), "nothing before the first think");
    });
    b.step(2);
    b.run(move |game, eng| {
        let first = gibs(eng);
        assert_eq!(first.len(), 1, "one gib per think");
        let v = eng.ent(first[0]).unwrap();
        assert!(
            v.velocity.x > 90.0 && v.velocity.y.abs() < 10.0,
            "along +X: {:?}",
            v.velocity
        );
        assert_eq!(v.movetype, cs_engine::consts::MOVETYPE_BOUNCE);
        assert_eq!(v.solid, cs_engine::consts::SOLID_SLIDEBOX);
        assert_eq!(v.model, "models/w_9mmhandgun.mdl");
        assert!(v.avelocity.x >= 100.0 && v.avelocity.x <= 200.0);
        let north = cs_game::targets::find_by_targetname(eng, None, "north").unwrap();
        game.test_use_entity(eng, north);
    });
    b.step(2);
    b.run(move |_, eng| {
        let northward = gibs(eng)
            .iter()
            .filter(|&&g| {
                eng.ent(g)
                    .is_some_and(|v| v.velocity.y > 90.0 && v.velocity.x.abs() < 10.0)
            })
            .count();
        assert!(
            northward >= 1,
            "the shooter angled 90 degrees throws along +Y"
        );
    });
    // m_iGibs = 3 each, then SUB_Remove (not repeatable): six gibs, both shooters gone.
    b.step(80);
    b.run(move |_, eng| {
        assert_eq!(gibs(eng).len(), 6, "three gibs from each shooter");
        assert!(
            eng.find_by_classname(None, "env_shooter").is_none(),
            "a shooter without SF_GIBSHOOTER_REPEATABLE removes itself when it is out of gibs"
        );
    });
}

#[test]
fn gap_091_server_side_env_beam_is_a_beam_entity_with_both_ends_and_no_strikes() {
    let mut b = bench(vec![
        entity(&[
            ("classname", "info_target"),
            ("targetname", "b_start"),
            ("origin", "0 0 300"),
        ]),
        entity(&[
            ("classname", "info_target"),
            ("targetname", "b_end"),
            ("origin", "200 100 300"),
        ]),
        entity(&[
            ("classname", "env_beam"),
            ("targetname", "wire"),
            ("texture", "sprites/laserbeam.spr"),
            ("LightningStart", "b_start"),
            ("LightningEnd", "b_end"),
            ("BoltWidth", "5"),
            ("NoiseAmplitude", "3"),
            ("TextureScroll", "20"),
            ("rendercolor", "10 20 30"),
            ("renderamt", "100"),
            ("origin", "0 0 0"),
        ]),
    ]);
    b.probe.clear_messages();
    b.step(300);
    assert_eq!(
        temp_ents(&b, te::BEAMPOINTS),
        0,
        "a server-side beam spams no TE_BEAMPOINTS"
    );
    b.run(|game, eng| {
        let id = cs_game::targets::find_by_targetname(eng, None, "wire").unwrap();
        let v = eng.ent(id).unwrap();
        assert_ne!(v.flags & FL_CUSTOMENTITY, 0);
        assert_ne!(v.modelindex, 0);
        assert_eq!(v.origin, Vec3::new(0.0, 0.0, 300.0), "SetStartPos");
        assert_eq!(
            v.angles,
            Vec3::new(200.0, 100.0, 300.0),
            "SetEndPos goes in angles"
        );
        assert_eq!(v.rendermode & 0x0F, 0, "BEAM_POINTS");
        assert_eq!(v.scale, 5.0);
        assert_eq!(v.body, 3);
        assert_eq!(v.animtime, 20.0);
        assert_eq!(
            v.rendercolor,
            [10, 20, 30],
            "the map's own colour, not a default"
        );
        assert_eq!(v.renderamt, 100);
        // The box is the ends' (RelinkBeam).
        assert!(v.absmax.x >= 200.0 && v.absmax.y >= 100.0);
        // Named, no START_ON: hidden until used, then shown (ToggleUse).
        assert_ne!(v.effects & EF_NODRAW, 0);
        game.test_use_entity(eng, id);
        assert_eq!(eng.ent(id).unwrap().effects & EF_NODRAW, 0);
        game.test_use_entity(eng, id);
        assert_ne!(eng.ent(id).unwrap().effects & EF_NODRAW, 0);
    });
}

#[test]
fn gap_091_env_beam_without_texture_is_removed() {
    let mut b = bench(vec![entity(&[
        ("classname", "env_beam"),
        ("LightningStart", "a"),
        ("LightningEnd", "b"),
    ])]);
    b.run(|_, eng| assert!(eng.find_by_classname(None, "env_beam").is_none()));
}

#[test]
fn gap_091_ambient_generic_attenuation_follows_the_radius_flags() {
    let amb = |sf: &str, name: &str| {
        entity(&[
            ("classname", "ambient_generic"),
            ("message", name),
            ("spawnflags", sf),
            ("health", "10"),
            ("origin", "0 0 300"),
        ])
    };
    let mut b = bench(vec![
        amb("0", "ambience/a_default.wav"),
        amb("1", "ambience/b_everywhere.wav"),
        amb("2", "ambience/c_small.wav"),
        amb("4", "ambience/d_medium.wav"),
        amb("8", "ambience/e_large.wav"),
    ]);
    let want = [
        ("ambience/a_default.wav", 80u8), // 1.25 * 64
        ("ambience/b_everywhere.wav", 0), // ATTN_NONE
        ("ambience/c_small.wav", 128),    // 2.0 (ATTN_IDLE)
        ("ambience/d_medium.wav", 80),    // 1.25 (ATTN_STATIC)
        ("ambience/e_large.wav", 51),     // 0.8 (ATTN_NORM)
    ];
    let indices: Vec<(u16, u8)> = b.run(move |_, eng| {
        want.iter()
            .map(|(name, att)| (eng.sound_index(name).expect("precached"), *att))
            .collect()
    });
    let statics: Vec<(u16, u8)> = b
        .probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::SpawnStaticSound(s) => Some((s.sound_index, s.attenuation)),
            _ => None,
        })
        .collect();
    for (index, att) in indices {
        let got = statics
            .iter()
            .find(|(i, _)| *i == index)
            .unwrap_or_else(|| panic!("static sound {index} reached the client: {statics:?}"));
        assert_eq!(got.1, att, "attenuation byte of sound {index}");
    }
}

#[test]
fn gap_091_trigger_multiple_plays_its_noise_and_shows_its_message() {
    let mut b = bench(vec![]);
    let trigger = b.run(|game, eng| {
        let id = eng.create_entity("trigger_multiple").expect("edict");
        eng.set_origin(id, Vec3::new(0.0, 0.0, 100.0));
        eng.set_size(id, Vec3::splat(-64.0), Vec3::splat(64.0));
        assert!(game.spawn_entity(
            eng,
            id,
            "trigger_multiple",
            &kv(&[
                ("noise", "buttons/bell1.wav"),
                ("message", "HELLO_PLAYER"),
                ("wait", "1")
            ])
        ));
        id
    });
    b.probe.clear_messages();
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        game.touch(eng, trigger, p0);
    });
    b.step(3);
    let texts: Vec<String> = b
        .probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::UserMsg {
                decoded: CsUserMsg::HudText { text, .. },
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        texts,
        vec!["HELLO_PLAYER".to_string()],
        "UTIL_ShowMessage to the player"
    );
    let sounds = b
        .probe
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::Sound(_)))
        .count();
    assert!(sounds >= 1, "the noise is played from the trigger");
}

#[test]
fn gap_091_light_environment_sky_colour_uses_the_qrad_gamma_curve() {
    // `pow(c / 114, 0.6) * 264`: 114 is 264, 228 is 400, 0 is 0; four numbers scale by v/255.
    let b = bench(vec![entity(&[
        ("classname", "light_environment"),
        ("_light", "228 114 0 255"),
        ("pitch", "-60"),
    ])]);
    let mut b = b;
    b.run(|_, eng| {
        assert_eq!(eng.cvar_f32("sv_skycolor_r"), 400.0);
        assert_eq!(eng.cvar_f32("sv_skycolor_g"), 264.0);
        assert_eq!(eng.cvar_f32("sv_skycolor_b"), 0.0);
    });
    let mut one = bench(vec![entity(&[
        ("classname", "light_environment"),
        ("_light", "114"),
    ])]);
    one.run(|_, eng| {
        assert_eq!(
            eng.cvar_f32("sv_skycolor_r"),
            264.0,
            "a single number is grey"
        );
        assert_eq!(eng.cvar_f32("sv_skycolor_g"), 264.0);
        assert_eq!(eng.cvar_f32("sv_skycolor_b"), 264.0);
    });
    let mut scaled = bench(vec![entity(&[
        ("classname", "light_environment"),
        ("_light", "228 228 228 127"),
    ])]);
    scaled.run(|_, eng| {
        // 228 * 127 / 255 = 113.5 -> 113 (truncated); pow(113/114, 0.6) * 264 = 262.6 -> 262.
        assert_eq!(eng.cvar_f32("sv_skycolor_r"), 262.0);
    });
}

#[test]
fn gap_091_env_sprite_animates_by_time_not_by_frame_with_a_retail_sprite() {
    let Some(vfs) = retail_vfs() else {
        return;
    };
    let mut b = bench(vec![entity(&[
        ("classname", "env_glow"),
        ("model", "sprites/fexplo.spr"),
    ])]);
    b.server
        .set_model_loader(std::sync::Arc::new(move |name| vfs.read_bytes(name).ok()));
    let sprite = b.run(|game, eng| {
        let id = eng.create_entity("env_sprite").expect("edict");
        eng.set_origin(id, Vec3::new(0.0, 0.0, 500.0));
        eng.ent_mut(id).unwrap().framerate = 10.0;
        assert!(game.spawn_entity(
            eng,
            id,
            "env_sprite",
            &kv(&[("model", "sprites/fexplo.spr")])
        ));
        let frames = eng.model_frames(eng.ent(id).unwrap().modelindex);
        assert!(frames > 8, "fexplo.spr has many frames ({frames})");
        id
    });
    b.step(100);
    let f = b.run(move |_, eng| eng.ent(sprite).unwrap().frame);
    // framerate 10 for ~1 s: about 10 frames in (the old code advanced a step every server
    // frame).
    assert!(
        (7.0..=13.0).contains(&f),
        "frame {f} after one second at framerate 10"
    );
}

fn with_decals(extra: Vec<cs_assets::bsp::Entity>) -> Bench {
    let mut b = bench(extra);
    b.server
        .set_decals(vec!["{shot1".to_string(), "{scorch1".to_string()]);
    b.probe.clear_messages();
    b
}

fn spawn_decal(b: &mut Bench, texture: &'static str, named: bool) -> EdictId {
    b.run(move |game, eng| {
        let id = eng.create_entity("infodecal").expect("edict");
        eng.set_origin(id, Vec3::new(0.0, 0.0, 300.0));
        let mut keys = vec![("texture", texture)];
        if named {
            keys.push(("targetname", "paint"));
            eng.ent_mut(id).unwrap().targetname = "paint".to_string();
        }
        assert!(game.spawn_entity(eng, id, "infodecal", &kv(&keys)));
        id
    })
}

fn decal_messages(b: &Bench) -> Vec<Vec<u8>> {
    b.probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::TempEntity { te_type, raw } if *te_type == te::BSPDECAL => {
                Some(raw.clone())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn gap_091_info_decal_named_broadcasts_on_use_then_goes() {
    let mut b = with_decals(vec![]);
    let id = spawn_decal(&mut b, "{scorch1", true);
    b.step(30);
    assert!(
        decal_messages(&b).is_empty(),
        "a named decal waits for its trigger"
    );
    b.run(move |game, eng| game.test_use_entity(eng, id));
    b.step(3);
    let msgs = decal_messages(&b);
    assert_eq!(msgs.len(), 1, "TriggerDecal: one TE_BSPDECAL");
    // coords x3 (2 bytes each), then the decal index (1 = {scorch1) and entity 0 (the world).
    assert_eq!(&msgs[0][6..8], &[1, 0], "decal index");
    assert_eq!(&msgs[0][8..10], &[0, 0], "the world");
    b.step(20);
    b.run(|_, eng| {
        assert!(
            eng.find_by_classname(None, "infodecal").is_none(),
            "SUB_Remove 0.1 s after the broadcast"
        );
    });
}

#[test]
fn gap_091_info_decal_unnamed_sprays_itself_once_then_goes() {
    let mut b = with_decals(vec![]);
    let _ = spawn_decal(&mut b, "{shot1", false);
    b.step(30);
    assert_eq!(
        decal_messages(&b).len(),
        1,
        "StaticDecal at the first think"
    );
    b.run(|_, eng| assert!(eng.find_by_classname(None, "infodecal").is_none()));
}

#[test]
fn gap_091_info_decal_with_an_unknown_decal_is_removed() {
    let mut b = with_decals(vec![]);
    let _ = spawn_decal(&mut b, "{nonexistent", false);
    b.step(30);
    assert!(decal_messages(&b).is_empty());
    b.run(|_, eng| assert!(eng.find_by_classname(None, "infodecal").is_none()));
}

// ---- env_bubbles (CBubbling 0x10072c30 / 0x10074900 / 0x10070860) ----

fn fizz_messages(b: &Bench) -> Vec<Vec<u8>> {
    b.probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::TempEntity { te_type, raw } if *te_type == te::FIZZ => Some(raw.clone()),
            _ => None,
        })
        .collect()
}

/// A bench with one `env_bubbles` spawned just now (so its first think is two seconds away).
fn bubbles(keys: &[(&str, &str)]) -> Bench {
    let mut b = bench(vec![]);
    let mut all = vec![("classname", "env_bubbles"), ("origin", "0 0 200")];
    all.extend_from_slice(keys);
    let keys = kv(&all);
    b.run(move |game, eng| {
        game.test_spawn_entity(eng, "env_bubbles", &keys)
            .expect("env_bubbles spawns");
    });
    b.probe.clear_messages();
    b
}

/// Frames (10 ms) from now until `n` more TE_FIZZ messages have arrived, at most `limit`.
fn frames_until_fizz(b: &mut Bench, n: usize, limit: usize) -> Option<usize> {
    for frame in 1..=limit {
        b.step(1);
        if fizz_messages(b).len() >= n {
            return Some(frame);
        }
    }
    None
}

#[test]
fn gap_091_env_bubbles_sends_te_fizz_with_entity_index_model_and_density() {
    let mut b = bubbles(&[("density", "7"), ("frequency", "10")]);
    let (ent_index, model) = b.run(|_, eng| {
        let id = eng.find_by_classname(None, "env_bubbles").unwrap();
        (id.index, eng.model_index("sprites/bubble.spr").unwrap_or(0))
    });
    // The first fizz is two seconds after the spawn (`pev->nextthink = time + 2.0`).
    assert!(
        frames_until_fizz(&mut b, 1, 150).is_none(),
        "nothing in the first 1.5 s"
    );
    let at = frames_until_fizz(&mut b, 1, 100).expect("the first fizz");
    assert!(
        at <= 60,
        "within two seconds of the spawn (took {at} more frames)"
    );
    let msgs = fizz_messages(&b);
    assert_eq!(msgs[0].len(), 5, "short entity, short model, byte density");
    assert_eq!(u16::from_le_bytes([msgs[0][0], msgs[0][1]]), ent_index);
    assert_eq!(u16::from_le_bytes([msgs[0][2], msgs[0][3]]), model);
    assert_eq!(msgs[0][4], 7, "m_density");
}

#[test]
fn gap_091_env_bubbles_next_think_follows_the_frequency() {
    // frequency 10: 2.5 - 0.1 * 10 = 1.5 s. A frequency above 19 fizzes every half second.
    for (frequency, seconds) in [("10", 1.5f64), ("25", 0.5), ("0", 2.5)] {
        let mut b = bubbles(&[("density", "3"), ("frequency", frequency)]);
        frames_until_fizz(&mut b, 1, 300).expect("the first fizz");
        let first = b.run(|_, eng| eng.time());
        let at = frames_until_fizz(&mut b, 2, 400).expect("the second fizz");
        let gap = at as f64 * 0.01;
        assert!(
            (gap - seconds).abs() <= 0.06,
            "frequency {frequency}: {gap} s between fizzes at {first}, retail {seconds} s"
        );
    }
}

#[test]
fn gap_091_env_bubbles_defaults_are_atoi_zero_and_spawnflag_starts_it_off() {
    // No keys: `m_density` and `m_frequency` stay 0 (not the old 2 and 2.0).
    let mut b = bubbles(&[]);
    frames_until_fizz(&mut b, 1, 300).expect("the first fizz");
    assert_eq!(fizz_messages(&b)[0][4], 0, "m_density has no default");
    // SF_BUBBLES_STARTOFF: no think until used.
    let mut b = bubbles(&[("targetname", "bub"), ("spawnflags", "1"), ("density", "4")]);
    b.step(500);
    assert!(fizz_messages(&b).is_empty());
    b.run(|game, eng| {
        let id = eng.find_by_classname(None, "env_bubbles").unwrap();
        game.test_use_entity(eng, id);
        // `USE_TOGGLE` with state 0: on, first fizz a tenth of a second later.
        let v = eng.ent(id).unwrap();
        assert!((v.nextthink - eng.time() - 0.1).abs() < 1e-6);
    });
    frames_until_fizz(&mut b, 1, 30).expect("fizz 0.1 s after the use");
    // Toggled off again: no think at all.
    b.run(|game, eng| {
        let id = eng.find_by_classname(None, "env_bubbles").unwrap();
        game.test_use_entity(eng, id);
        assert_eq!(eng.ent(id).unwrap().nextthink, 0.0);
    });
    b.probe.clear_messages();
    b.step(600);
    assert!(fizz_messages(&b).is_empty());
}

#[test]
fn gap_091_env_bubbles_is_a_transparent_not_solid_brush_with_no_restart() {
    let mut b = bubbles(&[("current", "-300"), ("density", "4"), ("frequency", "30")]);
    b.run(|game, eng| {
        let id = eng.find_by_classname(None, "env_bubbles").unwrap();
        let v = eng.ent(id).unwrap();
        assert_eq!(v.solid, cs_engine::consts::SOLID_NOT);
        assert_eq!(v.rendermode, 2, "kRenderTransTexture");
        assert_eq!(v.renderamt, 0);
        assert_eq!(
            v.effects & EF_NODRAW,
            0,
            "retail hides it by renderamt, not EF_NODRAW"
        );
        // The current's speed in rendercolor: 300 >> 8, 300 & 255, negative.
        assert_eq!(v.rendercolor, [1, 44, 1]);
        assert_eq!(v.speed, -300.0);
        // CBubbling has no Restart: a round restart leaves its state alone.
        game.test_use_entity(eng, id);
        game.restart_round_now(eng);
        let id = eng.find_by_classname(None, "env_bubbles").unwrap();
        assert_eq!(eng.ent(id).unwrap().nextthink, 0.0, "still switched off");
    });
}

// ---- trigger_hurt (CTriggerHurt 0x100b4f10, HurtTouch 0x100b2ea0, RadiationThink 0x100b4300) ----

fn hurt_bench(keys: &[(&str, &str)], extra: Vec<cs_assets::bsp::Entity>) -> Bench {
    let mut all = vec![("classname", "trigger_hurt"), ("origin", "0 0 -4000")];
    all.extend_from_slice(keys);
    let mut ents = vec![entity(&all)];
    ents.extend(extra);
    let mut b = bench(ents);
    b.run(|_, eng| {
        let id = eng.find_by_classname(None, "trigger_hurt").unwrap();
        eng.set_size(id, Vec3::splat(-32.0), Vec3::splat(32.0));
        let org = eng.ent(id).unwrap().origin;
        eng.set_origin(id, org);
    });
    b
}

fn counter() -> cs_assets::bsp::Entity {
    entity(&[("classname", "test_use_counter"), ("targetname", "hit")])
}

fn health(game: &cs_game::CsGame) -> f32 {
    game.state().players[0].as_ref().unwrap().health
}

fn hits(eng: &EngineApi<'_>) -> f32 {
    eng.ent(eng.find_by_classname(None, "test_use_counter").unwrap())
        .unwrap()
        .health
}

#[test]
fn gap_091_trigger_hurt_reads_the_damage_key_and_has_no_default() {
    let mut b = hurt_bench(&[("damage", "30")], vec![]);
    b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        let before = health(game);
        game.touch(eng, hurt, eng.client_edict(0));
        assert_eq!(health(game), before - 15.0, "dmg / 2 per touch");
    });
    let mut b = hurt_bench(&[], vec![]);
    b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        let before = health(game);
        game.touch(eng, hurt, eng.client_edict(0));
        assert_eq!(health(game), before, "pev->dmg is 0 without a damage key");
    });
}

#[test]
fn gap_091_trigger_hurt_hurts_again_only_after_half_a_second() {
    let mut b = hurt_bench(&[("damage", "20")], vec![]);
    let hurt = b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        let p0 = eng.client_edict(0);
        let before = health(game);
        game.touch(eng, hurt, p0);
        assert_eq!(health(game), before - 10.0);
        // The very frame of the hurt (`time == pev->pain_finished`): touched entities all pass.
        game.touch(eng, hurt, p0);
        assert_eq!(health(game), before - 20.0, "same frame: no mask test");
        hurt
    });
    // 0.2 s later the window (`dmgtime = time + 0.5`) is open and the player is in its mask.
    b.step(20);
    let before = b.run(move |game, eng| {
        let before = health(game);
        game.touch(eng, hurt, eng.client_edict(0));
        assert_eq!(health(game), before, "already hurt in this half second");
        before
    });
    // Past `dmgtime` the mask is cleared and the player is hurt again.
    b.step(40);
    b.run(move |game, eng| {
        game.touch(eng, hurt, eng.client_edict(0));
        assert_eq!(health(game), before - 10.0);
    });
}

#[test]
fn gap_091_trigger_hurt_fires_its_target_only_when_something_took_damage() {
    let mut b = hurt_bench(
        &[("damage", "10"), ("target", "hit"), ("spawnflags", "1")],
        vec![counter()],
    );
    b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        let p0 = eng.client_edict(0);
        game.touch(eng, hurt, p0);
        assert_eq!(hits(eng), 1.0, "SUB_UseTargets after the hurt");
    });
    b.step(80);
    b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        game.touch(eng, hurt, eng.client_edict(0));
        assert_eq!(
            hits(eng),
            1.0,
            "SF_TRIGGER_HURT_TARGETONCE clears pev->target"
        );
    });
    // A dead player has `takedamage` 0: HurtTouch returns before the target is fired.
    let mut b = hurt_bench(&[("damage", "10"), ("target", "hit")], vec![counter()]);
    b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        assert!(!game.damage_player(eng, 0, None, 500.0, dmg::BULLET));
        game.touch(eng, hurt, eng.client_edict(0));
        assert_eq!(hits(eng), 0.0);
    });
}

#[test]
fn gap_091_trigger_hurt_ignores_master_and_use_toggles_whatever_the_type() {
    let mut b = hurt_bench(
        &[
            ("damage", "20"),
            ("master", "never"),
            ("targetname", "pain"),
        ],
        vec![entity(&[
            ("classname", "multisource"),
            ("targetname", "never"),
        ])],
    );
    b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        let before = health(game);
        game.touch(eng, hurt, eng.client_edict(0));
        assert_eq!(
            health(game),
            before - 10.0,
            "HurtTouch never looks at master"
        );
        // `ToggleUse` ignores the use type: even USE_ON switches a live trigger off.
        game.test_use_entity_typed(eng, hurt, cs_game::entity::UseType::On);
        assert_eq!(eng.ent(hurt).unwrap().solid, cs_engine::consts::SOLID_NOT);
        game.test_use_entity_typed(eng, hurt, cs_game::entity::UseType::Off);
        assert_eq!(
            eng.ent(hurt).unwrap().solid,
            cs_engine::consts::SOLID_TRIGGER
        );
    });
    // Without a targetname the trigger has no Use at all.
    let mut b = hurt_bench(&[("damage", "20")], vec![]);
    b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        game.test_use_entity(eng, hurt);
        assert_eq!(
            eng.ent(hurt).unwrap().solid,
            cs_engine::consts::SOLID_TRIGGER
        );
    });
}

#[test]
fn gap_091_trigger_hurt_radiation_drives_the_geiger_counter_by_box_distance() {
    // damagetype 1 << 18 = DMG_RADIATION.
    let mut b = hurt_bench(&[("damage", "0"), ("damagetype", "262144")], vec![]);
    let expected = b.run(|game, eng| {
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        let p0 = eng.client_edict(0);
        let pos = eng.ent(p0).unwrap().origin;
        eng.set_origin(hurt, pos + Vec3::new(400.0, 0.0, 0.0));
        game.test_set_suit(0, true);
        let t = eng.ent(hurt).unwrap();
        let p = eng.ent(p0).unwrap();
        let centre = |v: &cs_engine::EntVars| (v.absmin + v.absmax) * 0.5;
        let range = (centre(t) - centre(p)).length();
        assert!((300.0..1000.0).contains(&range));
        (range / 4.0) as u8
    });
    b.probe.clear_messages();
    b.step(600);
    let told: Vec<u8> = b
        .messages()
        .iter()
        .filter_map(|m| match m {
            CsUserMsg::Geiger(range) => Some(*range),
            _ => None,
        })
        .collect();
    assert!(
        told.contains(&expected),
        "Geiger {expected} (range / 4) expected among {told:?}"
    );
    // A trigger that is not radioactive leaves the counter at its 1000 (a byte of 250).
    let mut quiet = hurt_bench(&[("damage", "0")], vec![]);
    quiet.run(|game, _| game.test_set_suit(0, true));
    quiet.probe.clear_messages();
    quiet.step(600);
    assert!(
        quiet
            .messages()
            .iter()
            .all(|m| !matches!(m, CsUserMsg::Geiger(range) if *range != 250))
    );
}

#[test]
fn gap_091_trigger_hurt_radiation_touch_does_not_zero_the_geiger_range() {
    // HurtTouch of retail has no Geiger code (the old port set the range to 0 on touch).
    let mut b = hurt_bench(&[("damage", "0"), ("damagetype", "262144")], vec![]);
    b.run(|game, eng| {
        game.test_set_suit(0, true);
        let hurt = eng.find_by_classname(None, "trigger_hurt").unwrap();
        game.touch(eng, hurt, eng.client_edict(0));
    });
    b.probe.clear_messages();
    b.step(400);
    assert!(
        b.messages()
            .iter()
            .all(|m| !matches!(m, CsUserMsg::Geiger(0))),
        "no Geiger 0 from a touch"
    );
}

// ---- infodecal on a brush entity (CDecal::TriggerDecal) ----

#[test]
fn gap_091_info_decal_on_a_brush_entity_names_the_entity_and_its_model() {
    let Some(vfs) = retail_vfs() else {
        return;
    };
    let mut found = false;
    for name in vfs.list_maps().into_iter().take(12) {
        let map = common::map_named(&vfs, &name);
        let mut b = Bench::on(map);
        b.server
            .set_decals(vec!["{shot1".to_string(), "{scorch1".to_string()]);
        b.step(4);
        // A solid brush entity whose middle is inside its own hull: the trace of `TriggerDecal`
        // (`origin -+ 5`, `ignore_monsters`) then hits that entity and not the world.
        let hit = b.run(|_, eng| {
            for class in ["func_wall", "func_breakable"] {
                let mut cursor = None;
                while let Some(id) = eng.find_by_classname(cursor, class) {
                    cursor = Some(id);
                    let Some(v) = eng.ent(id) else { continue };
                    if !v.model.starts_with('*') || v.solid != cs_engine::consts::SOLID_BSP {
                        continue;
                    }
                    let centre = (v.absmin + v.absmax) * 0.5;
                    let tr = eng.trace_line(
                        centre - Vec3::splat(5.0),
                        centre + Vec3::splat(5.0),
                        cs_engine::MoveFilter::NoMonsters,
                        None,
                    );
                    if tr.ent == Some(id) {
                        return Some((id.index, v.modelindex, centre));
                    }
                }
            }
            None
        });
        let Some((index, modelindex, centre)) = hit else {
            continue;
        };
        b.probe.clear_messages();
        let origin = format!("{} {} {}", centre.x, centre.y, centre.z);
        let keys = kv(&[
            ("classname", "infodecal"),
            ("texture", "{scorch1"),
            ("targetname", "paint"),
            ("origin", &origin),
        ]);
        b.run(move |game, eng| {
            let id = game
                .test_spawn_entity(eng, "infodecal", &keys)
                .expect("infodecal");
            game.test_use_entity(eng, id);
        });
        b.step(3);
        let msgs = decal_messages(&b);
        assert_eq!(msgs.len(), 1, "one TE_BSPDECAL on {name}");
        assert_eq!(&msgs[0][6..8], &[1, 0], "decal index of {{scorch1");
        assert_eq!(
            u16::from_le_bytes([msgs[0][8], msgs[0][9]]),
            index,
            "the brush entity hit"
        );
        assert_eq!(
            u16::from_le_bytes([msgs[0][10], msgs[0][11]]),
            modelindex,
            "and its model index follows"
        );
        assert_eq!(msgs[0].len(), 12);
        found = true;
        break;
    }
    if !found {
        if std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1") {
            panic!("CS16_REQUIRE_RETAIL=1 but no retail map has a func_wall/func_breakable to hit");
        }
        eprintln!("skipped: no retail map with a hittable brush entity");
    }
}
