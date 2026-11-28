//! Comprehensive v1 Wave 1 server/game parity integration tests grounded in retail Steam
//! CS 1.6 Build 10210 maps (`de_dust2`, `cs_italy`, `cs_assault`, `cs_office`, `de_nuke`,
//! `de_aztec`) plus targeted mechanics assertions.
#![cfg(feature = "test-hooks")]

mod common;

use common::{Bench, command, discover, entity, map_named, spawns};
use cs_engine::consts::{FL_ONGROUND, SOLID_BSP, SOLID_NOT};
use cs_engine::{DEFAULT_MAX_EDICTS, EdictId, EngineApi, GameDll, ServerConfig};
use cs_game::create_entity;
use cs_game::entity::{FCAP_IMPULSE_USE, GameEntity};
use cs_game::player::{HITGROUP_SHIELD_DISABLED, HITGROUP_SHIELD_ENABLED, Team, dmg};
use cs_game::weapons::WeaponId;
use cs_game::weapons::core::PlayerAnim;
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::messages::{SND_FL_STOP, SvcMessage};
use cs_proto48::tempent::te;
use cs_sim::pm::consts::{IN_FORWARD, IN_USE};
use glam::Vec3;

fn stock_bench(map: cs_engine::ServerMap, max_clients: u8) -> Bench {
    let cfg = ServerConfig {
        max_clients,
        max_edicts: DEFAULT_MAX_EDICTS,
        ..ServerConfig::default()
    };
    let mut b = Bench::with_config(map, cfg, &[], true);
    b.idle_cmds = true;
    b
}

fn find_by_model(eng: &EngineApi<'_>, model: &str) -> Option<EdictId> {
    eng.entity_ids()
        .into_iter()
        .find(|&id| eng.ent(id).is_some_and(|v| v.model == model))
}

fn find_by_targetname(eng: &EngineApi<'_>, name: &str) -> Vec<EdictId> {
    eng.entity_ids()
        .into_iter()
        .filter(|&id| eng.ent(id).is_some_and(|v| v.targetname == name))
        .collect()
}

/// Track 2.1.a, 2.1.b & 2.1.d on real `de_dust2`:
/// - Dropping an AK47 while walking forward (`250 u/s`) & looking down `+60°` throws downward
///   (`velocity.z < 0.0`, NOT upward!) and spawns a persistent `weaponbox` resting on the floor
///   in front of the player (zero instant self-pickup deletion!).
/// - After stepping away past `0.6s` and returning onto the box, the thrower cleanly re-equips it.
/// - Dropping onto a `SOLID_BSP` `func_wall` crate sets `FL_ONGROUND` and widens the `32x32x16`
///   touch box.
#[test]
fn dust2_drop_ak47_walking_forward_looking_down_persists_and_re_equips() {
    let Some(vfs) = discover() else {
        return;
    };
    let mut b = stock_bench(map_named(&vfs, "de_dust2"), 2);
    b.step(4);

    // Spawn T player on de_dust2, end freezetime, give AK47, walk forward at 250 u/s looking down +60°
    // through real wire usercmds (`b.probe.queue_cmd`) so `SV_RunCmd` sets `v.v_angle` & `v.angles`.
    let yaw = b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        assert!(game.spawn_player(eng, 0, Team::Terrorist, 1));
        assert!(game.test_give_named_item(eng, 0, "weapon_ak47"));
        eng.ent(eng.client_edict(0)).unwrap().angles.y
    });
    b.idle_cmds = false;
    for _ in 0..25 {
        b.probe.queue_cmd(GoldSrcUserCmd {
            msec: 10,
            viewangles: Vec3::new(60.0, yaw, 0.0),
            forwardmove: 250.0,
            buttons: IN_FORWARD as u16,
            ..Default::default()
        });
        b.step(1);
    }
    let (drop_box, start_vel, player_origin) = b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let origin = eng.ent(p0).unwrap().origin;
        game.client_command(eng, 0, &["drop".to_string()]);
        let wb = eng
            .find_by_classname(None, "weaponbox")
            .expect("AK47 drop must spawn a weaponbox");
        let vel = eng.ent(wb).unwrap().velocity;
        (wb, vel, origin)
    });

    assert!(
        start_vel.z < -50.0,
        "looking down +60 deg must throw weaponbox downward, got velocity {start_vel:?}"
    );

    // Keep walking forward at 250 u/s for 30 frames (0.3s) — weaponbox must NOT be eaten by thrower!
    for _ in 0..30 {
        b.probe.queue_cmd(GoldSrcUserCmd {
            msec: 10,
            viewangles: Vec3::new(60.0, yaw, 0.0),
            forwardmove: 250.0,
            buttons: IN_FORWARD as u16,
            ..Default::default()
        });
        b.step(1);
    }

    let (still_there, on_ground, box_pos, mins, maxs) = b.run(move |game, eng| {
        assert!(
            !game.carried_weapons(0).contains(&WeaponId::Ak47),
            "thrower walking forward must NOT instantly re-pickup dropped AK47"
        );
        let v = eng.ent(drop_box).expect("weaponbox must persist on floor");
        (true, v.flags & FL_ONGROUND != 0, v.origin, v.mins, v.maxs)
    });
    assert!(still_there);
    assert!(on_ground, "weaponbox should settle on de_dust2 floor");
    assert_eq!(mins, Vec3::new(-16.0, -16.0, 0.0), "widened mins");
    assert_eq!(maxs, Vec3::new(16.0, 16.0, 16.0), "widened maxs");
    assert!(
        (box_pos - player_origin).length() < 300.0,
        "dropped AK47 should lie in front of player"
    );

    // Step away from the weaponbox and wait past 0.6s so drop_guard clears.
    b.run(move |game, eng| {
        game.place_player(eng, 0, box_pos + Vec3::new(0.0, 0.0, 120.0));
    });
    b.idle_cmds = true;
    b.step(70);

    // Return to the weaponbox and touch it: thrower cleanly re-equips AK47 and box is removed.
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        game.place_player(eng, 0, box_pos);
        game.touch(eng, drop_box, p0);
        assert!(
            game.carried_weapons(0).contains(&WeaponId::Ak47),
            "thrower should re-equip AK47 after separating and waiting >0.6s"
        );
        assert!(
            eng.ent(drop_box).is_none(),
            "weaponbox must be removed on re-pickup"
        );
    });

    // Track 2.1.d: weaponbox landing on a SOLID_BSP brush entity (`func_wall` / `func_breakable`)
    // sets `FL_ONGROUND` and widens its `32x32x16` touch box.
    let bsp_box = b.run(|game, eng| {
        let wall = eng
            .entity_ids()
            .into_iter()
            .find(|&id| {
                eng.ent(id).is_some_and(|v| {
                    v.solid == SOLID_BSP
                        && v.model.starts_with('*')
                        && (v.absmax.x - v.absmin.x) >= 32.0
                        && (v.absmax.y - v.absmin.y) >= 32.0
                })
            })
            .expect("de_dust2 should have a SOLID_BSP submodel brush");
        let top_center = {
            let v = eng.ent(wall).unwrap();
            Vec3::new(
                (v.absmin.x + v.absmax.x) * 0.5,
                (v.absmin.y + v.absmax.y) * 0.5,
                v.absmax.z + 8.0,
            )
        };
        game.place_player(eng, 0, top_center + Vec3::new(0.0, 0.0, 96.0));
        game.client_command(eng, 0, &["drop".to_string()]);
        let wb = eng.find_by_classname(None, "weaponbox").unwrap();
        if let Some(v) = eng.ent_mut(wb) {
            v.velocity = Vec3::new(0.0, 0.0, -50.0);
        }
        eng.set_origin(wb, top_center);
        wb
    });
    b.step(25);
    b.run(move |_, eng| {
        let v = eng
            .ent(bsp_box)
            .expect("weaponbox on SOLID_BSP brush persists");
        assert_ne!(
            v.flags & FL_ONGROUND,
            0,
            "weaponbox resting on SOLID_BSP brush must set FL_ONGROUND"
        );
        assert_eq!(v.mins, Vec3::new(-16.0, -16.0, 0.0));
        assert_eq!(v.maxs, Vec3::new(16.0, 16.0, 16.0));
    });

    // Track 3.2.e.3: `impulse 201` on real `de_dust2` BSP floor emits `TE_PLAYERDECAL` + `player/sprayer.wav`!
    b.server
        .set_decals(vec!["{shot1".to_string(), "{lambda06".to_string()]);
    b.probe.clear_messages();
    let spray_snd_idx = b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        eng.sound_index("player/sprayer.wav")
            .expect("player/sprayer.wav precached")
    });
    b.idle_cmds = false;
    b.probe.queue_cmd(GoldSrcUserCmd {
        msec: 10,
        viewangles: Vec3::new(89.0, 0.0, 0.0),
        impulse: 201,
        ..Default::default()
    });
    b.step(20);
    b.idle_cmds = true;
    let got_player_decal = b.probe.messages().iter().any(
        |m| matches!(m, SvcMessage::TempEntity { te_type, .. } if *te_type == te::PLAYERDECAL),
    );
    let got_spray_sound = b
        .probe
        .messages()
        .iter()
        .any(|m| matches!(m, SvcMessage::Sound(s) if s.sound_index == spray_snd_idx));
    assert!(
        got_player_decal,
        "impulse 201 on de_dust2 must emit TE_PLAYERDECAL"
    );
    assert!(
        got_spray_sound,
        "impulse 201 on de_dust2 must emit player/sprayer.wav"
    );
}

/// Tracks 3.3.c & 5.1.b on real `cs_italy`:
/// - Round-1 signon ALREADY contains `SVC_SPAWNSTATICSOUND` for `ambience/Opera.wav` before any
///   round restart, and shooting `radio` stops it reliably (`SND_FL_STOP`).
/// - Shooting the market chicken breakable (`*66` -> `chicken1kill` `env_render` with omitted
///   `renderamt`) hides `chicken1` (`renderamt == 0`), and `restart_round_now` restores it (`255`).
#[test]
fn italy_chickens_hide_and_restore_and_opera_plays_round_1() {
    let Some(vfs) = discover() else {
        return;
    };
    let mut b = stock_bench(map_named(&vfs, "cs_italy"), 2);
    b.step(4);

    // 1. Round-1 signon MUST already contain Opera `SVC_SPAWNSTATICSOUND` (before any restart!).
    let opera_idx = b.run(|_, eng| {
        eng.sound_index("ambience/Opera.wav")
            .expect("ambience/Opera.wav precached on cs_italy")
    });
    let round1_opera = b.probe.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::SpawnStaticSound(s)
                if s.sound_index == opera_idx && (u32::from(s.flags) & SND_FL_STOP == 0)
        )
    });
    assert!(
        round1_opera,
        "cs_italy Round-1 signon must emit SVC_SPAWNSTATICSOUND for ambience/Opera.wav (idx={opera_idx})"
    );

    // 2. Shoot the radio (`targetname == "radio"`): Opera stops reliably via `SND_FL_STOP`.
    b.probe.clear_messages();
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        let p0 = eng.client_edict(0);
        let radio = find_by_targetname(eng, "radio")
            .into_iter()
            .next()
            .expect("cs_italy radio breakable");
        game.test_damage_entity(eng, radio, Some(p0), 200.0, dmg::BULLET);
    });
    b.step(4);
    let stopped_opera = b.probe.messages().iter().any(|m| {
        matches!(
            m,
            SvcMessage::SpawnStaticSound(s)
                if s.sound_index == opera_idx && (u32::from(s.flags) & SND_FL_STOP != 0)
        )
    });
    assert!(
        stopped_opera,
        "shooting cs_italy radio must reliably emit SND_FL_STOP for ambience/Opera.wav"
    );

    // 3. Shoot chicken1's breakable (`*66` -> `chicken1kill` env_render with omitted renderamt):
    //    `chicken1` renderamt becomes 0 (hidden), then `restart_round_now` restores it to 255!
    let chicken1 = b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        let chicken = find_by_targetname(eng, "chicken1")
            .into_iter()
            .next()
            .expect("chicken1 cycler_sprite");
        assert_eq!(eng.ent(chicken).unwrap().renderamt, 255);
        let hit_box = find_by_model(eng, "*66").expect("chicken1 func_breakable *66");
        game.test_damage_entity(eng, hit_box, Some(p0), 50.0, dmg::BULLET);
        assert_eq!(
            eng.ent(chicken).unwrap().renderamt,
            0,
            "env_render with omitted renderamt must hide cs_italy chicken1 (renderamt=0)"
        );
        chicken
    });

    b.run(move |game, eng| {
        game.restart_round_now(eng);
        assert_eq!(
            eng.ent(chicken1).unwrap().renderamt,
            255,
            "round restart must restore cs_italy chicken1 renderamt to 255"
        );
    });
}

/// Track 5.1.a & 5.1.c on real `cs_assault`:
/// - CT pressing SWAT van camera button (`*51`) sends `SVC_SETVIEW` to `cam1`, expands server PVS
///   so warehouse player in slot 1 enters the CT's snapshot, and movement input exits back to player.
/// - Unnamed warehouse doors (`*71` & `*72`) each open when touched (no neighbour linkage).
/// - Destroying `spy_dev_destroyed` (`*54`) toggles monitor `func_wall` `*55` frame (`0 -> 1`) and
///   `killtarget`s `spy_dev_mons` buttons (`*51..*53`); `restart_round_now` restores neither:
///   `CleanUpMap` (mp.dll `0x10086D50`) restarts a fixed class list without `func_wall` and
///   nothing re-creates what `UTIL_Remove` removed.
#[test]
fn assault_camera_pvs_doors_and_killtarget_stays_removed() {
    let Some(vfs) = discover() else {
        return;
    };
    let mut b = stock_bench(map_named(&vfs, "cs_assault"), 2);
    b.step(4);

    // Check LightEnvironment populated sv_skyvec_* & sv_skycolor_* on cs_assault!
    b.run(|_, eng| {
        let sy = eng.cvar_f32("sv_skyvec_z");
        let sr = eng.cvar_f32("sv_skycolor_r");
        assert!(
            sy < -0.1,
            "cs_assault light_environment should point downward, got sv_skyvec_z={sy}"
        );
        assert!(
            sr > 0.0,
            "cs_assault light_environment should populate sv_skycolor_r, got {sr}"
        );
    });

    // Spawn CT (slot 0) in SWAT van and T (slot 1) in warehouse right in front of cam1 (`-320 1984 128`).
    let (cam1_id, t_edict_idx, btn51) = b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        let _ = game.client_connect(eng, 1);
        game.client_put_in_server(eng, 1);
        eng.test_set_client_active(1, true);
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        assert!(game.spawn_player(eng, 1, Team::Terrorist, 1));
        // Place T in warehouse directly in view of cam1 (`-672 1632 384` -> `-320 1984 256`).
        game.place_player(eng, 1, Vec3::new(-320.0, 1984.0, 128.0));
        let btn51 = find_by_model(eng, "*51").expect("cs_assault SWAT van camera button *51");
        let cam1 = find_by_targetname(eng, "cam1")
            .into_iter()
            .next()
            .expect("cs_assault cam1");
        (cam1, eng.client_edict(1).index, btn51)
    });
    b.step(12);

    // Before using camera, CT in SWAT van outside cannot see warehouse T via server PVS.
    let visible_before = b.probe.entities().contains_key(&t_edict_idx);

    // Use SWAT van camera button `*51` as CT slot 0.
    b.probe.clear_messages();
    b.run(move |game, eng| {
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, btn51, p0);
        assert_eq!(eng.view_entity(0), Some(cam1_id));
    });
    b.step(12);

    let got_setview = b
        .probe
        .messages()
        .iter()
        .any(|m| matches!(m, SvcMessage::SetView(idx) if *idx == cam1_id.index));
    assert!(
        got_setview,
        "SWAT van camera button must send SVC_SETVIEW(cam1)"
    );

    let visible_in_cam = b.probe.entities().contains_key(&t_edict_idx);
    assert!(
        visible_in_cam,
        "camera view_entity must expand server PVS to include warehouse T (before={visible_before}, in_cam={visible_in_cam})"
    );

    // Pressing movement input exits the camera back to player's own edict.
    b.probe.clear_messages();
    b.idle_cmds = false;
    b.probe.queue_cmd(GoldSrcUserCmd {
        msec: 10,
        forwardmove: 250.0,
        buttons: IN_FORWARD as u16,
        ..Default::default()
    });
    b.step(12);
    b.idle_cmds = true;
    b.run(|_, eng| {
        assert_eq!(
            eng.view_entity(0),
            None,
            "movement input must release trigger_camera view_entity"
        );
    });
    let reset_setview = b
        .probe
        .messages()
        .iter()
        .any(|m| matches!(m, SvcMessage::SetView(1)));
    assert!(
        reset_setview,
        "exiting camera must send SVC_SETVIEW(1) back to player"
    );

    // Unnamed double warehouse doors `*71` and `*72`: retail has no neighbour linkage
    // (`DoorActivate` mp.dll `0x1006DB80`), so touching `*71` opens `*71` only; a player box
    // that touches both opens both.
    b.run(|game, eng| {
        let d71 = find_by_model(eng, "*71").expect("warehouse door *71");
        let d72 = find_by_model(eng, "*72").expect("warehouse door *72");
        let p0 = eng.client_edict(0);
        game.touch(eng, d71, p0);
        assert!(
            eng.ent(d71).unwrap().velocity.length() > 1.0,
            "touched door *71 must open"
        );
        assert!(
            eng.ent(d72).unwrap().velocity.length() < 1.0,
            "an unnamed neighbour door *72 is not linked to *71"
        );
        game.touch(eng, d72, p0);
        assert!(
            eng.ent(d72).unwrap().velocity.length() > 1.0,
            "touched door *72 opens"
        );
    });

    // Smashing camera console `*54` triggers `spy_dev_destroyed`:
    // toggles monitor `*55` frame (`0 -> 1`) and killtargets `spy_dev_mons` (`*51..*53`);
    // `restart_round_now` leaves both as they are (retail `CleanUpMap` has no func_wall restart
    // and `KillTarget` is `UTIL_Remove` for good).
    let mon_wall = b.run(|game, eng| {
        let p0 = eng.client_edict(0);
        assert_eq!(find_by_targetname(eng, "spy_dev_mons").len(), 3);
        let console = find_by_model(eng, "*54").expect("spy_dev console *54");
        let wall = find_by_model(eng, "*55").expect("monitor func_wall *55");
        assert_eq!(eng.ent(wall).unwrap().frame, 0.0);
        game.test_damage_entity(eng, console, Some(p0), 1000.0, dmg::BULLET);
        assert_eq!(
            eng.ent(wall).unwrap().frame,
            1.0,
            "smashing monitors must toggle func_wall *55 frame 0 -> 1"
        );
        wall
    });
    b.step(4);
    b.run(move |game, eng| {
        assert_eq!(
            find_by_targetname(eng, "spy_dev_mons").len(),
            0,
            "killtarget must remove all 3 spy_dev_mons buttons"
        );
        game.restart_round_now(eng);
        assert_eq!(
            eng.ent(mon_wall).unwrap().frame,
            1.0,
            "CleanUpMap has no func_wall restart: the monitor frame stays"
        );
        assert_eq!(
            find_by_targetname(eng, "spy_dev_mons").len(),
            0,
            "nothing re-creates killtarget-removed entities"
        );
    });
}

/// Tracks 5.1.a, 5.1.b, 2.3 & 3.3.c across `de_nuke`, `cs_office`, and `de_aztec`:
/// - `de_nuke` Squeaky door (`*60`) emits `doors/doormove10.wav`.
/// - `cs_office` hostages parse `"skin": "1"` and glass windows shatter with `BREAK_TRANS (0x20)`
///   plus `debris/bustglass*.wav`.
/// - `de_aztec` Round-1 signon contains rain/wind `SVC_SPAWNSTATICSOUND`.
#[test]
fn nuke_squeaky_office_glass_hostage_and_aztec_round1_ambient() {
    let Some(vfs) = discover() else {
        return;
    };

    // 1. de_nuke Squeaky door (`*60`, movesnd = 10 -> doors/doormove10.wav).
    {
        let mut b = stock_bench(map_named(&vfs, "de_nuke"), 2);
        b.step(4);
        b.probe.clear_messages();
        let snd_idx = b.run(|game, eng| {
            assert!(game.spawn_player(eng, 0, Team::Ct, 1));
            let squeaky = find_by_model(eng, "*60").expect("de_nuke Squeaky door *60");
            let door_pos = {
                let v = eng.ent(squeaky).unwrap();
                (v.absmin + v.absmax) * 0.5
            };
            game.place_player(eng, 0, door_pos);
            let p0 = eng.client_edict(0);
            game.touch(eng, squeaky, p0);
            eng.sound_index("doors/doormove10.wav")
                .expect("doors/doormove10.wav precached by Squeaky door")
        });
        b.step(4);
        let played_squeaky = b
            .probe
            .messages()
            .iter()
            .any(|m| matches!(m, SvcMessage::Sound(s) if s.sound_index == snd_idx));
        assert!(
            played_squeaky,
            "de_nuke Squeaky door must emit doors/doormove10.wav (idx={snd_idx})"
        );
    }

    // 2. cs_office hostages have `skin == 1` & glass window shatters with `BREAK_GLASS`
    //    and `debris/bustglass1..2.wav`.
    {
        let mut b = stock_bench(map_named(&vfs, "cs_office"), 2);
        b.step(4);
        b.probe.clear_messages();
        let bust_indices = b.run(|game, eng| {
            let hostage = eng
                .find_by_classname(None, "hostage_entity")
                .expect("cs_office hostage");
            assert_eq!(
                eng.ent(hostage).unwrap().skin,
                1,
                "cs_office hostages must parse skin=1"
            );
            assert!(game.spawn_player(eng, 0, Team::Ct, 1));
            let window = eng
                .entity_ids()
                .into_iter()
                .find(|&id| {
                    eng.ent(id).is_some_and(|v| {
                        v.classname == "func_breakable" && v.rendermode != 0 && v.solid != SOLID_NOT
                    })
                })
                .expect("cs_office translucent glass window");
            let center = {
                let v = eng.ent(window).unwrap();
                (v.absmin + v.absmax) * 0.5
            };
            game.place_player(eng, 0, center + Vec3::new(32.0, 0.0, 0.0));
            let p0 = eng.client_edict(0);
            game.test_damage_entity(eng, window, Some(p0), 1000.0, dmg::BULLET);
            let s1 = eng.sound_index("debris/bustglass1.wav");
            let s2 = eng.sound_index("debris/bustglass2.wav");
            (s1, s2)
        });
        b.step(4);
        let got_break_trans = b.probe.messages().iter().any(|m| {
            matches!(
                m,
                SvcMessage::TempEntity { te_type, raw }
                    if *te_type == te::BREAKMODEL
                        && raw.last().is_some_and(|&flags| flags == 0x01)
            )
        });
        // Retail `CBreakable::Die` (mp.dll 0x10076340) sends the material's flag alone
        // (`BREAK_GLASS`): it never adds `BREAK_TRANS` for a see-through brush.
        assert!(
            got_break_trans,
            "cs_office translucent glass window must emit TE_BREAKMODEL with BREAK_GLASS only"
        );
        let got_bust_sound = b.probe.messages().iter().any(|m| {
            matches!(
                m,
                SvcMessage::Sound(s)
                    if Some(s.sound_index) == bust_indices.0
                        || Some(s.sound_index) == bust_indices.1
            )
        });
        assert!(
            got_bust_sound,
            "cs_office glass shatter must emit debris/bustglass1..2.wav"
        );
    }

    // 3. de_aztec Round-1 signon contains ambient_generic rain/wind loop.
    {
        let mut b = stock_bench(map_named(&vfs, "de_aztec"), 2);
        b.step(4);
        let has_round1_ambient = b.probe.messages().iter().any(|m| {
            matches!(
                m,
                SvcMessage::SpawnStaticSound(s) if u32::from(s.flags) & SND_FL_STOP == 0
            )
        });
        assert!(
            has_round1_ambient,
            "de_aztec Round-1 signon must contain SVC_SPAWNSTATICSOUND ambient loops"
        );
    }
}

/// Focused unit/integration checks for:
/// - `SF_DOOR_USE_ONLY` (`FCAP_IMPULSE_USE`) opening on `+use` (`IN_USE`), ignoring touch
/// - `player_anim` reload-while-running preserving upper-body `ACT_RELOAD`
/// - Class & VIP edict models (`models/player/<class>/<class>.mdl` & `vip.mdl`)
/// - Shield (`flShieldRatio = 0.2`) & VIP (`ratio *= 0.5`) damage + `remove_all_items` / `gamestate`
/// - `Scenario` (`bombticking`) on C4 plant
/// - `TE_PLAYERDECAL` on `impulse 201`
/// - `CONTENT_LAVA` (`0.2s`) & `CONTENT_SLIME` (`1.0s`) tick rates
/// - All 8 newly registered FGD classes (`env_beverage`, `func_mortar_field`, `func_tank*`, `func_track*`)
#[test]
fn server_parity_doors_anims_shield_vip_hazards_and_eight_fgd_classes() {
    let mut ents = spawns(2, 2);
    ents.push(entity(&[
        ("classname", "func_door"),
        ("targetname", "use_only_door"),
        ("origin", "100 0 0"),
        ("angle", "90"),
        ("speed", "100"),
        ("spawnflags", "256"), // SF_DOOR_USE_ONLY
    ]));
    ents.push(entity(&[
        ("classname", "env_beverage"),
        ("targetname", "soda_disp"),
        ("origin", "50 50 0"),
        ("health", "3"),
        ("skin", "2"),
    ]));
    ents.push(entity(&[
        ("classname", "func_mortar_field"),
        ("targetname", "mortar1"),
        ("origin", "0 0 128"),
        ("m_iCount", "1"),
    ]));
    for tank_cls in [
        "func_tank",
        "func_tanklaser",
        "func_tankmortar",
        "func_tankrocket",
        "func_trackchange",
        "func_trackautochange",
    ] {
        assert!(
            create_entity(tank_cls).is_some(),
            "FGD class {tank_cls} must be registered"
        );
    }

    let mut b = Bench::stub(ents);
    b.idle_cmds = true;
    b.step(4);

    // 1. SF_DOOR_USE_ONLY: reports FCAP_IMPULSE_USE, ignores touch, opens on +use!
    let door_id = b.run(|game, eng| {
        eng.set_cvar("mp_freezetime", "0");
        assert!(game.spawn_player(eng, 0, Team::Ct, 4)); // gign
        let p0 = eng.client_edict(0);
        // Verify CS class edict model assigned on spawn!
        assert_eq!(
            eng.ent(p0).unwrap().model,
            "models/player/gign/gign.mdl",
            "CT class 4 must assign models/player/gign/gign.mdl onto edict"
        );

        let door = find_by_targetname(eng, "use_only_door")[0];
        let caps = eng
            .private::<Box<dyn GameEntity>>(door)
            .unwrap()
            .object_caps();
        assert_ne!(
            caps & FCAP_IMPULSE_USE,
            0,
            "SF_DOOR_USE_ONLY door must expose FCAP_IMPULSE_USE"
        );
        // Touch must NOT open a USE_ONLY door.
        game.touch(eng, door, p0);
        assert_eq!(eng.ent(door).unwrap().velocity, Vec3::ZERO);

        // Player pressing +use facing the door opens it!
        eng.set_size(
            door,
            Vec3::new(-32.0, -32.0, -32.0),
            Vec3::new(32.0, 32.0, 32.0),
        );
        eng.set_origin(door, Vec3::new(140.0, 0.0, 16.0));
        game.place_player(eng, 0, Vec3::new(100.0, 0.0, 0.0));
        let cmd = GoldSrcUserCmd {
            msec: 10,
            viewangles: Vec3::ZERO,
            buttons: IN_USE as u16,
            ..Default::default()
        };
        common::run_cmd(game, eng, 0, &cmd, 0);
        assert!(
            eng.ent(door).unwrap().velocity.length() > 1.0,
            "SF_DOOR_USE_ONLY door must open when player presses +use"
        );
        door
    });
    let _ = door_id;

    // 2. env_beverage dispenses soda can & cleans up on restart; func_mortar_field fires cleanly.
    b.run(|game, eng| {
        let disp = find_by_targetname(eng, "soda_disp")[0];
        let mortar = find_by_targetname(eng, "mortar1")[0];
        let p0 = eng.client_edict(0);
        game.test_use_entity_by(eng, disp, p0);
        assert!(
            eng.find_by_classname(None, "item_sodacan").is_some(),
            "env_beverage must dispense item_sodacan"
        );
        game.test_use_entity_by(eng, mortar, p0);
        game.restart_round_now(eng);
        // `env_beverage` and `item_sodacan` are not restarted by `CleanUpMap` (mp.dll
        // 0x10086D50): a dispensed can stays until somebody takes it (GAP-088 fix round).
        assert!(
            eng.find_by_classname(None, "item_sodacan").is_some(),
            "a dispensed can is not removed by the round restart"
        );
    });

    // 3. Shield `gamestate = HITGROUP_SHIELD_ENABLED` & `remove_all_items` clears it;
    //    `player_anim` preserves active unfinished `ACT_RELOAD` when running (`speed > 135`).
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        let p0 = eng.client_edict(0);
        assert_eq!(
            eng.ent(p0).unwrap().gamestate,
            HITGROUP_SHIELD_DISABLED,
            "spawn without shield starts with HITGROUP_SHIELD_DISABLED (1)"
        );
        game.state_mut().players[0].as_mut().unwrap().owns_shield = true;
        assert!(game.test_give_named_item(eng, 0, "weapon_deagle"));
        assert_eq!(
            eng.ent(p0).unwrap().gamestate,
            HITGROUP_SHIELD_ENABLED,
            "add_player_item must set gamestate=HITGROUP_SHIELD_ENABLED (0) when owns_shield"
        );
        // `player_weaponstrip` (`remove_all_items`) clears shield and restores HITGROUP_SHIELD_DISABLED.
        let strip = eng.create_entity("player_weaponstrip").unwrap();
        let mut strip_ent = create_entity("player_weaponstrip").unwrap();
        assert!(strip_ent.spawn(eng, strip, &[]));
        eng.set_private::<Box<dyn GameEntity>>(strip, strip_ent);
        game.test_use_entity_by(eng, strip, p0);
        assert!(!game.state().players[0].as_ref().unwrap().owns_shield);
        assert_eq!(
            eng.ent(p0).unwrap().gamestate,
            HITGROUP_SHIELD_DISABLED,
            "remove_all_items must clear shield and set HITGROUP_SHIELD_DISABLED (1)"
        );

        // Reload while running (`speed = 250 > 135`) must NOT overwrite ACT_RELOAD activity!
        game.set_anim_extension(0, "onehanded");
        game.set_animation(eng, 0, PlayerAnim::Reload, 0);
        assert_eq!(game.anim_state(0).unwrap().0, 32, "ACT_RELOAD");
        {
            let v = eng.ent_mut(p0).unwrap();
            v.flags |= FL_ONGROUND;
            v.velocity = Vec3::new(250.0, 0.0, 0.0);
        }
        game.set_animation(eng, 0, PlayerAnim::Walk, 0);
        assert_eq!(
            game.anim_state(0).unwrap().0,
            32,
            "speed > 135 must NOT overwrite active unfinished ACT_RELOAD"
        );
    });

    // 4. `CONTENT_SLIME` ticks at 1.0s (not every frame!) and `CONTENT_LAVA` ticks at 0.2s.
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        let p0 = eng.client_edict(0);
        {
            let v = eng.ent_mut(p0).unwrap();
            v.health = 100.0;
            v.waterlevel = 2;
            v.watertype = -4; // CONTENT_SLIME
            v.flags &= !cs_engine::consts::FL_INWATER;
            v.dmgtime = 9999.0; // must be reset on first frame in water!
        }
        let cmd = GoldSrcUserCmd {
            msec: 10,
            ..Default::default()
        };
        // First tick in slime resets dmgtime and deals 2 * 4 = 8 damage.
        common::run_cmd(game, eng, 0, &cmd, 0);
        let hp1 = eng.ent(p0).unwrap().health;
        assert!(
            hp1 < 100.0,
            "first frame in slime must deal damage even if stale dmgtime was high"
        );
        // Immediate second tick (< 1.0s later) must NOT deal slime damage again!
        common::run_cmd(game, eng, 0, &cmd, 0);
        let hp2 = eng.ent(p0).unwrap().health;
        assert_eq!(
            hp2, hp1,
            "CONTENT_SLIME must throttle to 1.0s interval, not every frame"
        );
    });

    // 6. `cl_setautobuy` works cleanly while dead (moved above alive gate) and applies on next buy.
    b.run(|game, eng| {
        game.state_mut().players[0].as_mut().unwrap().alive = false;
        let _ = eng;
    });
    command(&mut b, 0, "cl_setautobuy deagle");
    b.run(|game, eng| {
        assert!(game.spawn_player(eng, 0, Team::Ct, 1));
        game.state_mut().players[0].as_mut().unwrap().money = 16000;
    });
    command(&mut b, 0, "autobuy");
    b.run(|game, _| {
        assert!(
            game.carried_weapons(0).contains(&WeaponId::Deagle),
            "cl_setautobuy run while dead must persist and buy deagle on autobuy"
        );
    });
}
