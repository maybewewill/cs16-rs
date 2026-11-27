mod common;

use common::{Bench, spawns};
use cs_game::player::Team;
use cs_game::weapons::core::WeaponCtx;
use cs_game::weapons::{WeaponBehavior, WeaponId, new_weapon};
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::usermsg::{CsUserMsg, encode_cs_usermsg};
use glam::Vec3;

const IN_ATTACK: u16 = 1 << 0;
const IN_RELOAD: u16 = 1 << 13;

#[derive(Clone)]
struct ReloadTestGun(WeaponId);

impl WeaponBehavior for ReloadTestGun {
    fn id(&self) -> WeaponId {
        self.0
    }
    fn deploy(&mut self, w: &mut WeaponCtx<'_, '_>) -> bool {
        w.default_deploy(
            &*self,
            "models/v_usp.mdl",
            "models/p_usp.mdl",
            0,
            "onehanded",
            true,
        )
    }
    fn primary_attack(&mut self, _w: &mut WeaponCtx<'_, '_>) {}
    fn reload(&mut self, w: &mut WeaponCtx<'_, '_>) {
        let max = w.max_clip();
        w.default_reload(max, 0, 1.5);
    }
    fn weapon_idle(&mut self, _w: &mut WeaponCtx<'_, '_>) {}
}

#[test]
fn gap_119_eject_brass_late_emits_25byte_9coord_brass_for_awp_scout_and_m3() {
    for (wid, expected_sound_type) in [
        (WeaponId::Awp, 1u8),   // TE_BOUNCE_SHELL
        (WeaponId::Scout, 1u8), // TE_BOUNCE_SHELL
        (WeaponId::M3, 2u8),    // TE_BOUNCE_SHOTSHELL
    ] {
        let mut b = Bench::stub(spawns(4, 4));
        b.idle_cmds = true;
        b.probe.clear_messages();
        b.run(move |game, eng| {
            eng.set_cvar("sv_gravity", "0");
            assert!(game.spawn_player(eng, 0, Team::Ct, 0));
            game.end_freeze_period(eng);
            let id = eng.client_edict(0);
            eng.set_origin(id, Vec3::new(100.0, 200.0, 50.0));
            eng.ent_mut(id).unwrap().v_angle = Vec3::new(0.0, 90.0, 0.0);
            eng.ent_mut(id).unwrap().angles = Vec3::new(0.0, 90.0, 0.0);

            let gun = new_weapon(wid).expect("weapon");
            assert!(game.give_weapon(eng, 0, gun, 5, 30));
            assert!(game.select_weapon(eng, 0, wid));
            game.set_next_attack(0, 0.0);
            let w = game.weapon_mut(0, wid).unwrap();
            w.next_primary_attack = -1.0;

            eng.ent_mut(id).unwrap().button = i32::from(IN_ATTACK);
            common::run_cmd(
                game,
                eng,
                0,
                &GoldSrcUserCmd {
                    msec: 10,
                    buttons: IN_ATTACK,
                    viewangles: Vec3::new(0.0, 90.0, 0.0),
                    ..Default::default()
                },
                7,
            );
            eng.ent_mut(id).unwrap().button = 0;
        });

        // Advance > 0.6s so `m_flEjectBrass` fires (`Awp` 0.55s, `Scout` 0.56s, `M3` 0.45s).
        b.step(70);

        let brass_msgs: Vec<_> = b
            .messages()
            .into_iter()
            .filter(|m| matches!(m, CsUserMsg::Brass { .. }))
            .collect();
        assert_eq!(
            brass_msgs.len(),
            1,
            "{wid:?} must emit exactly 1 late Brass message, got {brass_msgs:?}"
        );
        let msg = &brass_msgs[0];
        let CsUserMsg::Brass {
            origin,
            left,
            velocity,
            sound_type,
            life,
            player_id,
            ..
        } = msg
        else {
            unreachable!();
        };
        assert_eq!(*sound_type, expected_sound_type, "{wid:?} sound_type");
        assert_eq!(*life, 25, "{wid:?} shell life must be 25 (2.5s)");
        assert_eq!(*player_id, 1, "{wid:?} shooter entity index");
        assert!(
            left.length() > 1.0,
            "{wid:?} must carry non-zero left offset vector (got {left:?})"
        );
        assert!(
            velocity.z > 50.0,
            "{wid:?} must carry upward shell velocity (got {velocity:?})"
        );
        assert!(
            (origin.z - 50.0).abs() < 40.0,
            "{wid:?} origin must reflect player position (got {origin:?})"
        );
        let (wire_name, wire_bytes) = encode_cs_usermsg(msg);
        assert_eq!(wire_name, "Brass");
        assert_eq!(
            wire_bytes.len(),
            25,
            "{wid:?} Build 10210 Brass wire payload must be 25 bytes (9 coords)"
        );
    }
}

#[test]
fn gap_130_server_reload_sound_polarity_rifle_1_and_shotgun_0() {
    for (wid, expected_kind) in [
        (WeaponId::Ak47, 1u8),
        (WeaponId::Usp, 1u8),
        (WeaponId::M3, 0u8),
        (WeaponId::Xm1014, 0u8),
    ] {
        let mut b = Bench::stub_without_moves(spawns(4, 4));
        b.enter_second_client();
        b.probe.clear_messages();
        let distance = b.run(move |game, eng| {
            eng.set_cvar("sv_gravity", "0");
            assert!(game.spawn_player(eng, 0, Team::Ct, 0));
            assert!(game.spawn_player(eng, 1, Team::Terrorist, 0));
            game.end_freeze_period(eng);

            let (listener, reloader) = (eng.client_edict(0), eng.client_edict(1));
            eng.set_origin(listener, Vec3::new(0.0, 0.0, 100.0));
            eng.set_origin(reloader, Vec3::new(128.0, 0.0, 100.0));
            let d =
                (eng.ent(listener).unwrap().origin - eng.ent(reloader).unwrap().origin).length();

            assert!(game.give_weapon(eng, 1, Box::new(ReloadTestGun(wid)), 3, 24));
            assert!(game.select_weapon(eng, 1, wid));
            game.set_next_attack(1, 0.0);
            let w = game.weapon_mut(1, wid).unwrap();
            w.next_primary_attack = -1.0;
            w.time_weapon_idle = 0.0;

            eng.ent_mut(reloader).unwrap().button = i32::from(IN_RELOAD);
            common::run_cmd(
                game,
                eng,
                1,
                &GoldSrcUserCmd {
                    msec: 10,
                    buttons: IN_RELOAD,
                    ..Default::default()
                },
                0,
            );
            d
        });
        b.step(3);

        let reloads: Vec<(u8, u8)> = b
            .messages()
            .into_iter()
            .filter_map(|m| match m {
                CsUserMsg::ReloadSound { volume, kind } => Some((volume, kind)),
                _ => None,
            })
            .collect();
        let expected_vol = ((1.0 - (distance / 512.0)) * 255.0) as i32 as u8;
        assert_eq!(
            reloads,
            vec![(expected_vol, expected_kind)],
            "{wid:?} ReloadSound polarity mismatch: expected kind={expected_kind}"
        );
    }
}
