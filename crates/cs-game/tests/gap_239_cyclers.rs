//! GAP-239: the `cycler*` classes as retail `mp.dll` has them (`cycler.cpp`): `cycler`
//! (`CGenericCycler` 0x1007fc40; `TakeDamage` 0x1007fe30, `Think` 0x1007ff60, `Use`
//! 0x100802a0), `cycler_prdroid` (`CCyclerProbe` 0x1007fa90), `cycler_sprite` (`CCyclerSprite`
//! Spawn 0x1007fb10, Think 0x10080010, Use 0x100802e0, TakeDamage 0x1007fee0), `cycler_weapon`
//! (0x1007fca0) and `cycler_wreckage` (`CWreckage` Spawn 0x1007fd70, Think 0x100800e0).

mod common;

use common::{Bench, entity, stub_spawns};
use cs_engine::consts::{EF_NODRAW, FL_KILLME, MOVETYPE_NONE, SOLID_NOT, SOLID_SLIDEBOX};
use cs_engine::{EdictId, EngineApi, GameDll};
use cs_game::CsGame;
use cs_game::player::{Team, dmg};
use cs_game::weapons::WeaponId;
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::messages::SvcMessage;
use cs_proto48::tempent::te;
use cs_proto48::usermsg::CsUserMsg;
use glam::Vec3;

fn stub_bench(extra: Vec<cs_assets::bsp::Entity>) -> Bench {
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
    b.probe.clear_messages();
    b
}

fn find(eng: &EngineApi<'_>, class: &str) -> EdictId {
    eng.find_by_classname(None, class)
        .unwrap_or_else(|| panic!("no {class}"))
}

#[test]
fn gap_239_cycler_spawns_as_generic_cycler_and_steps_sequence_when_shot() {
    let mut b = stub_bench(vec![entity(&[
        ("classname", "cycler"),
        ("model", "models/player.mdl"),
        ("origin", "0 0 100"),
    ])]);
    b.run(|game, eng| {
        let id = find(eng, "cycler");
        let v = eng.ent(id).unwrap();
        assert_eq!(v.solid, SOLID_SLIDEBOX);
        assert_eq!(v.movetype, MOVETYPE_NONE);
        assert_eq!(v.health, 80000.0, "no cycler should die");
        assert_eq!(v.mins, Vec3::new(-16.0, -16.0, 0.0));
        assert_eq!(v.maxs, Vec3::new(16.0, 16.0, 72.0));
        assert_eq!(v.sequence, 0);
        assert_eq!(
            v.framerate, 1.0,
            "it animates from the start (sequence 0, frame 0)"
        );

        // Shot while animating: the next sequence, with no wrap at 8 (the old code's `% 8`).
        let p0 = eng.client_edict(0);
        for expected in 1..=9u16 {
            game.test_damage_entity(eng, id, Some(p0), 10.0, dmg::BULLET);
            assert_eq!(eng.ent(id).unwrap().sequence, expected);
        }

        // Use stops it: framerate 0; a hit then advances the frame by 0.1 s of animation and
        // leaves the sequence alone.
        game.test_use_entity(eng, id);
        assert_eq!(eng.ent(id).unwrap().framerate, 0.0);
        let seq = eng.ent(id).unwrap().sequence;
        let frame0 = eng.ent(id).unwrap().frame;
        game.test_damage_entity(eng, id, Some(p0), 10.0, dmg::BULLET);
        let v = eng.ent(id).unwrap();
        assert_eq!(v.sequence, seq);
        assert!(
            v.frame > frame0,
            "a hit on a stopped cycler steps the frame"
        );
        assert_eq!(v.framerate, 0.0);
        // Use again: it runs.
        game.test_use_entity(eng, id);
        assert_eq!(eng.ent(id).unwrap().framerate, 1.0);
    });
}

#[test]
fn gap_239_cycler_without_a_model_is_removed() {
    let mut b = stub_bench(vec![entity(&[("classname", "cycler")])]);
    b.run(|_, eng| {
        assert!(
            eng.find_by_classname(None, "cycler").is_none(),
            "\"cycler at ... missing modelname\" removes it"
        );
    });
}

#[test]
fn gap_239_cycler_prdroid_is_a_cycler_with_the_probe_model_lifted_16() {
    let mut b = stub_bench(vec![entity(&[
        ("classname", "cycler_prdroid"),
        ("origin", "0 0 100"),
    ])]);
    b.run(|_, eng| {
        // `pev->classname` becomes "cycler".
        let id = find(eng, "cycler");
        let v = eng.ent(id).unwrap();
        assert_eq!(v.origin, Vec3::new(0.0, 0.0, 116.0));
        assert_eq!(v.model, "models/prdroid.mdl");
        assert_eq!(v.mins, Vec3::splat(-16.0));
        assert_eq!(v.maxs, Vec3::splat(16.0));
        assert_eq!(v.health, 80000.0);
    });
}

#[test]
fn gap_239_cycler_sprite_is_not_a_cycler_use_toggles_animation_not_sequence() {
    let mut b = stub_bench(vec![entity(&[
        ("classname", "cycler_sprite"),
        ("model", "sprites/smoke.spr"),
        ("framerate", "10"),
    ])]);
    b.run(|game, eng| {
        let id = find(eng, "cycler_sprite");
        let v = eng.ent(id).unwrap();
        assert_eq!(v.solid, SOLID_SLIDEBOX);
        assert_eq!(v.sequence, 0);
        let p0 = eng.client_edict(0);
        for _ in 0..3 {
            game.test_use_entity(eng, id);
            game.test_damage_entity(eng, id, Some(p0), 5.0, dmg::BULLET);
        }
        // The old class bumped `sequence` (0..7) for a sprite; retail's `Use` toggles
        // `m_animate` and a hit steps the frame.
        assert_eq!(eng.ent(id).unwrap().sequence, 0);
    });
}

/// A real sprite (several frames): the frame advances in `Think` (0.1 s), stops when used, and
/// a hit steps it by one. The entity is made after the engine is given the game files, so that
/// `MODEL_FRAMES` knows the sprite.
#[test]
fn gap_239_cycler_sprite_think_advances_frames_with_retail_sprite() {
    let Some(vfs) = common::discover() else {
        if std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1") {
            panic!("CS16_REQUIRE_RETAIL=1 but no retail assets");
        }
        eprintln!("skipped: no retail assets");
        return;
    };
    let mut b = stub_bench(vec![entity(&[
        ("classname", "env_glow"),
        ("model", "sprites/fexplo.spr"),
    ])]);
    b.server
        .set_model_loader(std::sync::Arc::new(move |name| vfs.read_bytes(name).ok()));
    let id = b.run(|game, eng| {
        let id = eng.create_entity("cycler_sprite").expect("edict");
        eng.set_origin(id, Vec3::new(0.0, 0.0, 300.0));
        eng.ent_mut(id).unwrap().framerate = 10.0;
        assert!(game.spawn_entity(
            eng,
            id,
            "cycler_sprite",
            &[("model".to_string(), "sprites/fexplo.spr".to_string())]
        ));
        let frames = eng.model_frames(eng.ent(id).unwrap().modelindex);
        assert!(frames > 8, "fexplo.spr has many frames ({frames})");
        id
    });
    b.step(100);
    let (after, frames) = b.run(move |game, eng| {
        let v = eng.ent(id).unwrap();
        let frames = eng.model_frames(v.modelindex) as f32;
        let after = v.frame;
        game.test_use_entity(eng, id); // stops the animation
        (after, frames)
    });
    // ~1 s at framerate 10 (the 0.1 s thinks), wrapped by `fmod(frame, m_maxFrame)`.
    assert!(
        (7.0..=13.0).contains(&after),
        "frame {after} after a second at framerate 10"
    );
    assert!(after < frames - 1.0);
    b.step(100);
    let (held, hit) = b.run(move |game, eng| {
        let held = eng.ent(id).unwrap().frame;
        let p0 = eng.client_edict(0);
        game.test_damage_entity(eng, id, Some(p0), 1.0, dmg::BULLET);
        (held, eng.ent(id).unwrap().frame)
    });
    assert!(
        (hit - held - 1.0).abs() < 0.001,
        "stopped by use, then a hit steps the frame by 1: {held} -> {hit}"
    );
    assert!(
        (held - after).abs() < 1.0,
        "the frame stood still while stopped"
    );
}

#[test]
fn gap_239_cycler_weapon_is_a_solid_prop_of_the_mappers_model() {
    let mut b = stub_bench(vec![entity(&[
        ("classname", "cycler_weapon"),
        ("model", "models/w_9mmhandgun.mdl"),
        ("origin", "0 0 100"),
    ])]);
    b.run(|_, eng| {
        let id = find(eng, "cycler_weapon");
        let v = eng.ent(id).unwrap();
        assert_eq!(v.solid, SOLID_SLIDEBOX);
        assert_eq!(v.mins, Vec3::new(-16.0, -16.0, 0.0));
        assert_eq!(v.maxs, Vec3::new(16.0, 16.0, 16.0));
        assert_eq!(v.model, "models/w_9mmhandgun.mdl");
    });
}

#[test]
fn gap_239_cycler_wreckage_smokes_inside_its_box_then_removes_itself() {
    let mut b = stub_bench(vec![entity(&[
        ("classname", "cycler_wreckage"),
        ("model", "models/w_9mmhandgun.mdl"),
        ("origin", "0 0 100"),
        ("dmgtime", "6"),
    ])]);
    b.run(|_, eng| {
        let id = find(eng, "cycler_wreckage");
        let v = eng.ent(id).unwrap();
        assert_eq!(v.solid, SOLID_NOT);
        assert_eq!(v.movetype, MOVETYPE_NONE);
        assert_eq!(v.effects & EF_NODRAW, 0);
        assert!(v.nextthink > 0.0);
    });
    b.step(60);
    let smoke = b
        .probe
        .messages()
        .iter()
        .filter(|m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == te::SMOKE))
        .count();
    assert!(smoke > 0, "every 0.2 s a TE_SMOKE puff");
    // `dmgtime` is absolute server time (6): once past, `UTIL_Remove`.
    b.step(800);
    b.run(|_, eng| {
        assert!(
            eng.find_by_classname(None, "cycler_wreckage").is_none()
                || eng
                    .ent(eng.find_by_classname(None, "cycler_wreckage").unwrap())
                    .is_some_and(|v| v.flags & cs_engine::consts::FL_KILLME != 0),
            "removed after dmgtime"
        );
    });
}

// ---- cycler_weapon as a pickup (CBasePlayerItem::DefaultTouch 0x100beb50) ----

const IN_ATTACK: u16 = 1 << 0;
const IN_ATTACK2: u16 = 1 << 11;

fn weapon_bench(count: usize) -> Bench {
    let mut ents = vec![entity(&[
        ("classname", "test_use_counter"),
        ("targetname", "got"),
    ])];
    for i in 0..count {
        ents.push(entity(&[
            ("classname", "cycler_weapon"),
            ("model", "models/w_9mmhandgun.mdl"),
            ("origin", &format!("{} 0 100", i * 64)),
            ("target", "got"),
        ]));
    }
    stub_bench(ents)
}

fn uses(eng: &EngineApi<'_>) -> f32 {
    eng.ent(find(eng, "test_use_counter")).unwrap().health
}

fn anims(b: &Bench) -> Vec<u8> {
    b.probe
        .messages()
        .iter()
        .filter_map(|m| match m {
            SvcMessage::WeaponAnim { anim, .. } => Some(*anim),
            _ => None,
        })
        .collect()
}

fn press(b: &mut Bench, buttons: u16) {
    b.run(move |game, eng| {
        let id = eng.client_edict(0);
        let viewangles = eng.ent(id).unwrap().v_angle;
        eng.ent_mut(id).unwrap().button = i32::from(buttons);
        common::run_cmd(
            game,
            eng,
            0,
            &GoldSrcUserCmd {
                msec: 10,
                buttons,
                viewangles,
                ..Default::default()
            },
            0,
        );
        eng.ent_mut(id).unwrap().button = 0;
    });
    // The frame delivers what the game sent.
    b.step(3);
}

#[test]
fn gap_239_cycler_weapon_touch_gives_the_slot_one_item_sound_and_targets() {
    let mut b = weapon_bench(1);
    let gun_pickup = b
        .run(|_, eng| eng.sound_index("items/gunpickup2.wav"))
        .expect("items/gunpickup2.wav is precached");
    b.probe.clear_messages();
    b.run(|game, eng| {
        let cyc = find(eng, "cycler_weapon");
        let p0 = eng.client_edict(0);
        assert!(!game.carried_weapons(0).contains(&WeaponId::None));
        game.touch(eng, cyc, p0);
        assert!(
            game.carried_weapons(0).contains(&WeaponId::None),
            "AddPlayerItem put the WEAPON_NONE item in the list"
        );
        assert_eq!(uses(eng), 1.0, "SUB_UseTargets(pOther, USE_TOGGLE)");
        assert!(
            eng.find_by_classname(None, "cycler_weapon")
                .is_none_or(|e| eng.ent(e).is_none_or(|v| v.flags & FL_KILLME != 0)),
            "the prop went into the player's list"
        );
    });
    b.step(2);
    assert!(
        b.messages()
            .iter()
            .any(|m| matches!(m, CsUserMsg::WeapPickup(0))),
        "WeapPickup carries m_iId 0"
    );
    assert!(
        b.probe
            .messages()
            .iter()
            .any(|m| matches!(m, SvcMessage::Sound(s) if s.sound_index == gun_pickup)),
        "items/gunpickup2.wav"
    );
}

#[test]
fn gap_239_cycler_weapon_is_refused_while_the_player_holds_one() {
    let mut b = weapon_bench(2);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let first = find(eng, "cycler_weapon");
        game.touch(eng, first, p0);
        assert_eq!(uses(eng), 1.0);
        // `CanHavePlayerItem` -> `HasPlayerItem` matches by classname: no second one, and
        // `SUB_UseTargets` is inside the branch that was not taken.
        let second = find(eng, "cycler_weapon");
        game.touch(eng, second, p0);
        assert_eq!(uses(eng), 1.0, "no targets for a refused pickup");
        assert!(eng.find_by_classname(None, "cycler_weapon").is_some());
        assert_eq!(
            game.carried_weapons(0)
                .iter()
                .filter(|w| **w == WeaponId::None)
                .count(),
            1
        );
    });
}

#[test]
fn gap_239_cycler_weapon_is_not_taken_by_the_dead_or_a_vip() {
    let mut b = weapon_bench(1);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let cyc = find(eng, "cycler_weapon");
        game.state_mut().players[0].as_mut().unwrap().is_vip = true;
        game.touch(eng, cyc, p0);
        assert!(
            !game.carried_weapons(0).contains(&WeaponId::None),
            "the VIP's DefaultTouch only passes ids 1, 16, 17, 26, 29"
        );
        assert_eq!(uses(eng), 0.0);
        game.state_mut().players[0].as_mut().unwrap().is_vip = false;
        assert!(!game.damage_player(eng, 0, None, 500.0, dmg::BULLET));
        game.touch(eng, cyc, p0);
        assert!(!game.carried_weapons(0).contains(&WeaponId::None));
        assert_eq!(uses(eng), 0.0, "CanHavePlayerItem: deadflag");
    });
}

#[test]
fn gap_239_cycler_weapon_attacks_play_the_model_sequences() {
    let mut b = weapon_bench(1);
    b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let cyc = find(eng, "cycler_weapon");
        game.touch(eng, cyc, p0);
        let active = game.state().players[0].as_ref().unwrap().test_active_item();
        if active != Some(WeaponId::None) {
            assert!(game.select_weapon(eng, 0, WeaponId::None));
        }
        // `Deploy`: the mapper's model is the view model, animation 0.
        let v = eng.ent(p0).unwrap();
        assert_ne!(v.viewmodel, 0, "viewmodel = m_iszModel");
        assert_eq!(v.weaponanim, 0);
    });
    // `m_flNextAttack = 1.0` after the deploy.
    b.step(120);
    b.probe.clear_messages();
    press(&mut b, IN_ATTACK);
    assert_eq!(
        anims(&b),
        [0],
        "PrimaryAttack: SendWeaponAnim(pev->sequence)"
    );
    // `m_flNextPrimaryAttack = time + 0.3`: ten frames later it is still closed.
    b.step(10);
    press(&mut b, IN_ATTACK);
    assert_eq!(anims(&b), [0], "0.3 s between attacks");
    b.step(30);
    // `SecondaryAttack`: the sequence moves on by one, `% 8`.
    for expected in [1u8, 2, 3] {
        b.probe.clear_messages();
        press(&mut b, IN_ATTACK2);
        assert_eq!(anims(&b), [expected]);
        b.step(35);
    }
    b.probe.clear_messages();
    press(&mut b, IN_ATTACK);
    assert_eq!(
        anims(&b),
        [3],
        "the primary attack shows the chosen sequence"
    );
    b.step(35);
    for expected in [4u8, 5, 6, 7, 0, 1] {
        b.probe.clear_messages();
        press(&mut b, IN_ATTACK2);
        assert_eq!(anims(&b), [expected]);
        b.step(35);
    }
}

#[allow(dead_code)]
fn _unused(_: &mut CsGame) {}
