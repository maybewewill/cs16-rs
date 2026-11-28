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
use cs_game::player::Team;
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
