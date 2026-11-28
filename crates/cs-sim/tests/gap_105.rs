//! GAP-105: the legacy `cs-sim` paths (`--walk-game`, benchmarks) follow `cs-game` and the retail
//! mp.dll: smoke, HE, penetration, knife, burst and silencer, frags, jump stamina and hitboxes.

use cs_assets::bsp::BspMap;
use cs_assets::materials::{MaterialTable, SurfaceMaterial};
use cs_sim::grenades::{
    ActiveGrenade, GRENADE_FUSE, GrenadeEvent, GrenadeKind, SMOKE_LIFETIME, SMOKE_RADIUS,
    SmokeCloud, segment_blocked_by_smoke, step_grenades,
};
use cs_sim::pmove::{
    MoveInputCmd, MoveParams, MoveWorld, PM_JUMP_HEIGHT, PlayerMoveState, stamina_ratio,
    step_player_move,
};
use cs_sim::rules::{he_damage_at, kill_score};
use cs_sim::trace::{
    BspCollision, CONTENTS_EMPTY, HitGroup, Hull, TraceResult, raycast_player_hitboxes,
};
use cs_sim::weapons::{
    BulletState, FAMAS_BURST_FIRST_DAMAGE, WeaponId, penetration_effect, shot_damage_and_range,
};
use cs_vfs::{Vfs, VfsConfig};
use glam::Vec3;

/// The retail game, or `None` (with a note) where it is not installed; `CS16_REQUIRE_RETAIL=1`
/// makes that a failure.
fn retail() -> Option<Vfs> {
    match Vfs::discover(None, VfsConfig::default()) {
        Ok(vfs) => Some(vfs),
        Err(_) => {
            assert!(
                std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
                "retail assets required but absent"
            );
            eprintln!("gap_105: retail assets absent, skipping");
            None
        }
    }
}

// ------------------------------------------------------------------------------------ smoke

fn cloud(x: f32, y: f32, z: f32) -> SmokeCloud {
    SmokeCloud {
        position: Vec3::new(x, y, z),
        radius: SMOKE_RADIUS,
        remaining: SMOKE_LIFETIME,
    }
}

/// mp.dll `0x10031B90`: the ray is blocked by the summed chord length (above 80.5), not by any
/// touch of the sphere; the sphere is on the detonation origin.
#[test]
fn gap_105_smoke_blocks_by_summed_chord_length() {
    let a = Vec3::new(0.0, 0.0, 64.0);
    let b = Vec3::new(600.0, 0.0, 64.0);
    // A graze (chord 76.5) does not block, a deep pass does, two grazes add up.
    assert!(!segment_blocked_by_smoke(a, b, &[cloud(250.0, 87.0, 0.0)]));
    assert!(segment_blocked_by_smoke(a, b, &[cloud(250.0, 60.0, 0.0)]));
    assert!(!segment_blocked_by_smoke(a, b, &[cloud(150.0, 87.0, 0.0)]));
    assert!(segment_blocked_by_smoke(
        a,
        b,
        &[cloud(150.0, 87.0, 0.0), cloud(450.0, -87.0, 0.0)]
    ));
    // The old 135 radius, `+32` height cloud of the legacy sim blocked this one; the retail
    // sphere (115 around the detonation origin, 64 units under the ray) does too.
    assert!(segment_blocked_by_smoke(a, b, &[cloud(300.0, 0.0, 4.0)]));
}

/// `SG_TumbleThink` (cs-game): a smoke grenade whose fuse is spent in the air does not go off;
/// it does once it lies on the ground, and the cloud is on its origin with radius 115.
#[test]
fn gap_105_smoke_goes_off_only_on_the_ground_and_the_cloud_is_on_its_origin() {
    let Some(vfs) = retail() else { return };
    let map = BspMap::load(&vfs, "de_dust2").expect("de_dust2");
    let collision = BspCollision::from_map(&map, MaterialTable::load(&vfs));
    let spawn = map.spawns[0].position;
    let mut grenades = vec![ActiveGrenade {
        id: 1,
        owner_id: 0,
        kind: GrenadeKind::Smoke,
        position: spawn + Vec3::new(0.0, 0.0, 60.0),
        velocity: Vec3::ZERO,
        fuse_remaining: 0.3,
        on_ground: false,
    }];
    let mut smokes = Vec::new();
    let mut detonated_at = None;
    let mut airborne_at_fuse_end = false;
    let dt = 0.01;
    for step in 0..600 {
        let events = step_grenades(&mut grenades, &mut smokes, &collision, 800.0, dt);
        if step == 40 {
            // 0.4 s: the 0.3 s fuse is spent, the grenade is still falling.
            airborne_at_fuse_end = !grenades.is_empty() && smokes.is_empty();
        }
        for e in events {
            if let GrenadeEvent::Detonate {
                kind: GrenadeKind::Smoke,
                pos,
                ..
            } = e
            {
                detonated_at = Some(pos);
            }
        }
        if detonated_at.is_some() {
            break;
        }
    }
    assert!(airborne_at_fuse_end, "no smoke from a grenade in the air");
    let pos = detonated_at.expect("it goes off once it lies on the floor");
    assert!(
        pos.z < spawn.z,
        "on the floor, not where it was thrown from: {pos:?}"
    );
    assert_eq!(smokes.len(), 1);
    assert_eq!(
        smokes[0].position, pos,
        "the cloud is on the grenade's origin"
    );
    assert_eq!(smokes[0].radius, 115.0);
    assert!(
        (smokes[0].remaining - 25.1).abs() < 0.01,
        "21.1 s of entity plus 4 s"
    );
    assert_eq!(GRENADE_FUSE, 1.5);
}

// ------------------------------------------------------------------------------------ HE

/// `RadiusDamage` (cs-game `grenade.rs`): `100 - distance / 3.5` from one unit above the
/// grenade, no line-of-sight reduction, nothing beyond 350.
#[test]
fn gap_105_he_damage_follows_the_radius_formula_through_walls() {
    let origin = Vec3::new(10.0, 20.0, 30.0);
    // 1 unit under the source: 100 - 1 / 3.5.
    assert!((he_damage_at(origin, origin) - (100.0 - 1.0 / 3.5)).abs() < 1e-3);
    let at_175 = origin + Vec3::new(175.0, 0.0, 1.0);
    assert!((he_damage_at(origin, at_175) - 50.0).abs() < 1e-3);
    assert_eq!(
        he_damage_at(origin, origin + Vec3::new(351.0, 0.0, 1.0)),
        0.0
    );
    // The old 360 radius and 98 base are gone: 339 units out still hurts, by 100 - 339 / 3.5.
    assert!(
        (he_damage_at(origin, origin + Vec3::new(339.0, 0.0, 1.0)) - (100.0 - 339.0 / 3.5)).abs()
            < 1e-3
    );
}

// ------------------------------------------------------------------------------- penetration

/// `FireBullets3`: the AK-47 (power 39, distance 5000, two passes) through concrete (power
/// factor 0.25, no damage modifier of its own): the power is 9, the bullet goes on 9 units past
/// the wall with half the range left and half the damage.
#[test]
fn gap_105_bullet_state_follows_fire_bullets3() {
    let profile = WeaponId::Ak47.bullet_profile().unwrap();
    assert_eq!(
        (profile.penetration, profile.power, profile.pen_distance),
        (2, 39, 5000.0)
    );
    let mut b = BulletState::new(profile, 36.0, 0.98);
    b.apply_material(SurfaceMaterial::Concrete);
    assert_eq!(b.power, 9);
    let pass = b.hit(0.1, true);
    // 36 * 0.98 ^ (819.2 / 500) = 34.8 -> 34.
    assert_eq!(pass.damage, 34);
    assert_eq!(pass.advance, 9.0);
    assert_eq!(b.penetration, 1);
    assert!((b.distance - (8192.0 - 819.2) * 0.5).abs() < 0.1);
    assert_eq!(b.damage, 17, "half the damage goes on");
    // The next hit is the last pass: power 42, modifier 0.75, range left x 0.75.
    let last = b.hit(0.2, true);
    assert_eq!(b.penetration, 0);
    assert_eq!(last.advance, 42.0);
    assert_eq!(b.damage_modifier, 0.75);
}

/// A hit on a player (not a brush) always continues with power 42 and the modifier 0.75, and a
/// hit beyond the bullet type's penetration distance ends the shot.
#[test]
fn gap_105_player_hits_and_far_hits_follow_fire_bullets3() {
    let mut b = BulletState::new(WeaponId::Usp.bullet_profile().unwrap(), 34.0, 0.79);
    let pass = b.hit(0.05, false);
    assert_eq!(pass.advance, 42.0);
    assert_eq!(b.damage_modifier, 0.75);
    // The USP's 45acp bullet reaches 500 units: a 600 unit hit uses the shot up.
    let mut far = BulletState::new(WeaponId::Usp.bullet_profile().unwrap(), 34.0, 0.79);
    far.penetration = 3;
    far.hit(600.0 / 4096.0, true);
    assert_eq!(far.penetration, 0);
}

/// The texture table of `FireBullets3`, as cs-game's `penetration_material`.
#[test]
fn gap_105_penetration_materials_match_the_game() {
    assert_eq!(
        penetration_effect(SurfaceMaterial::Metal),
        (Some(0.15), Some(0.2))
    );
    assert_eq!(
        penetration_effect(SurfaceMaterial::Concrete),
        (Some(0.25), None)
    );
    assert_eq!(
        penetration_effect(SurfaceMaterial::Grate),
        (Some(0.5), Some(0.4))
    );
    assert_eq!(
        penetration_effect(SurfaceMaterial::Vent),
        (Some(0.5), Some(0.45))
    );
    assert_eq!(
        penetration_effect(SurfaceMaterial::Tile),
        (Some(0.65), Some(0.3))
    );
    assert_eq!(
        penetration_effect(SurfaceMaterial::Computer),
        (Some(0.4), Some(0.45))
    );
    assert_eq!(penetration_effect(SurfaceMaterial::Wood), (None, Some(0.6)));
    assert_eq!(penetration_effect(SurfaceMaterial::Dirt), (None, None));
}

// --------------------------------------------------------------------------- weapons

/// The silencer and the burst: USP 34/30, M4A1 32/33 with a falloff of 0.97/0.95, Famas 30 and
/// 34 for the first shot of a burst only.
#[test]
fn gap_105_silencer_and_burst_change_the_shot() {
    assert_eq!(
        shot_damage_and_range(WeaponId::Usp, false, false, true).0,
        34.0
    );
    assert_eq!(
        shot_damage_and_range(WeaponId::Usp, true, false, true).0,
        30.0
    );
    assert_eq!(
        shot_damage_and_range(WeaponId::M4a1, false, false, true),
        (32.0, 0.97)
    );
    assert_eq!(
        shot_damage_and_range(WeaponId::M4a1, true, false, true),
        (33.0, 0.95)
    );
    assert_eq!(
        shot_damage_and_range(WeaponId::Famas, false, false, true).0,
        30.0
    );
    assert_eq!(
        shot_damage_and_range(WeaponId::Famas, false, true, true).0,
        FAMAS_BURST_FIRST_DAMAGE
    );
    assert_eq!(
        shot_damage_and_range(WeaponId::Famas, false, true, false).0,
        30.0
    );
}

/// The table values the audit found different from the game.
#[test]
fn gap_105_weapon_table_values() {
    assert_eq!(WeaponId::FiveSeven.spec().damage, 20.0);
    assert_eq!(WeaponId::Xm1014.spec().damage, 20.0);
    assert_eq!(WeaponId::Knife.spec().damage, 15.0);
    // `iPenetration` of the game's calls: 1 for pistols but the Deagle, 2 for rifles, 3 for the
    // Scout, AWP and G3SG1.
    let pen = |w: WeaponId| w.bullet_profile().unwrap().penetration;
    assert_eq!(pen(WeaponId::Glock18), 1);
    assert_eq!(pen(WeaponId::Deagle), 2);
    assert_eq!(pen(WeaponId::Mac10), 1);
    assert_eq!(pen(WeaponId::Ak47), 2);
    assert_eq!(pen(WeaponId::Awp), 3);
    assert_eq!(pen(WeaponId::Sg550), 2);
    assert!(WeaponId::Knife.bullet_profile().is_none());
}

// ----------------------------------------------------------------------------- frags

/// `PlayerKilled`: a suicide (a player's own grenade, a planter in its own blast) costs a frag
/// and gives no money, a teammate costs a frag and 3300, an enemy gives a frag and 300.
#[test]
fn gap_105_kills_score_like_player_killed() {
    assert_eq!(kill_score(true, true), (-1, 0));
    assert_eq!(kill_score(true, false), (-1, 0));
    assert_eq!(kill_score(false, true), (-1, -3300));
    assert_eq!(kill_score(false, false), (1, 300));
}

// ---------------------------------------------------------------------------- hitboxes

/// The legs are two hit groups (`HITGROUP_LEFTLEG` on the left, `RIGHTLEG` on the right), where
/// the legacy sim only emitted the left one.
#[test]
fn gap_105_right_leg_hitbox_is_emitted() {
    let origin = Vec3::new(100.0, 0.0, 36.0);
    for crouched in [false, true] {
        let z = if crouched { 36.0 - 14.0 } else { 36.0 - 20.0 };
        let left = raycast_player_hitboxes(
            Vec3::new(0.0, 5.0, z),
            Vec3::new(200.0, 5.0, z),
            origin,
            0.0,
            crouched,
        );
        let right = raycast_player_hitboxes(
            Vec3::new(0.0, -5.0, z),
            Vec3::new(200.0, -5.0, z),
            origin,
            0.0,
            crouched,
        );
        assert_eq!(
            left.map(|h| h.2),
            Some(HitGroup::LeftLeg),
            "crouched {crouched}"
        );
        assert_eq!(
            right.map(|h| h.2),
            Some(HitGroup::RightLeg),
            "crouched {crouched}"
        );
    }
}

// ------------------------------------------------------------------------------ stamina

/// A flat floor at z = 0 for the player hulls.
struct Floor;

impl MoveWorld for Floor {
    fn trace_hull(&self, start: Vec3, end: Vec3, hull: Hull) -> TraceResult {
        let low = match hull {
            Hull::Standing => 36.0,
            Hull::Crouched => 18.0,
            Hull::Large => 32.0,
            Hull::Point => 0.0,
        };
        let mut tr = TraceResult::clear(end);
        if end.z < low {
            let span = start.z - end.z;
            let fraction = if span > 0.0 {
                ((start.z - low) / span).clamp(0.0, 1.0)
            } else {
                0.0
            };
            tr.fraction = fraction;
            tr.end_pos = start + (end - start) * fraction;
            tr.plane_normal = Vec3::Z;
            tr.hit_solid = true;
        }
        tr
    }

    fn is_on_ladder(&self, _pos: Vec3, _hull: Hull) -> bool {
        false
    }

    fn point_contents(&self, _point: Vec3, _hull: Hull) -> i32 {
        CONTENTS_EMPTY
    }
}

/// `PM_Jump` and `PM_ReduceTimers` (cs-pm): a jump gives `268.328` and sets `fuser2` to
/// 1315.789429; the stamina runs down 1 per millisecond; a jump while it lasts is lowered by
/// `(100 - fuser2 * 0.001 * 19) * 0.01`.
#[test]
fn gap_105_jump_stamina_lowers_the_next_jump_and_runs_down() {
    assert!((stamina_ratio(1000.0) - 0.81).abs() < 1e-6);
    let params = MoveParams::default();
    let dt = 0.01;
    let mut state = PlayerMoveState::at_spawn(Vec3::new(0.0, 0.0, 36.0));
    state.on_ground = true;
    let idle = MoveInputCmd::default();
    let jump = MoveInputCmd {
        jump: true,
        ..MoveInputCmd::default()
    };
    // Settle on the floor.
    for _ in 0..5 {
        step_player_move(&mut state, &idle, 250.0, &params, &Floor, dt);
    }
    assert!(state.on_ground && state.fuser2 == 0.0);
    let ev = step_player_move(&mut state, &jump, 250.0, &params, &Floor, dt);
    assert!(ev.jumped);
    // What the frame's own gravity takes off the impulse.
    let first = state.velocity.z;
    let lost = PM_JUMP_HEIGHT - first;
    assert!(lost > 0.0 && lost < 20.0, "rested jump: {first}");
    assert!((state.fuser2 - 1_315.789_4).abs() < 1.0);
    // Land, 0.55 s of the 1.3 s of stamina have run when the player is back on the floor.
    let mut frames = 0;
    while !state.on_ground && frames < 200 {
        step_player_move(&mut state, &idle, 250.0, &params, &Floor, dt);
        frames += 1;
    }
    assert!(state.on_ground);
    let left = state.fuser2;
    assert!(left > 100.0 && left < 1315.0, "stamina left {left}");
    // The next jump is lowered by the ratio of what is left.
    let before = state.fuser2 - 10.0;
    let ev = step_player_move(&mut state, &jump, 250.0, &params, &Floor, dt);
    assert!(ev.jumped);
    let second = state.velocity.z + lost;
    let expected = PM_JUMP_HEIGHT * stamina_ratio(before);
    assert!(
        (second - expected).abs() < 0.5,
        "tired jump {second}, expected {expected}"
    );
    assert!(second < first + lost - 5.0);
}

// ------------------------------------------------------------------- match level (dust2)

use cs_assets::bsp::SpawnTeam;
use cs_sim::grenades::ActiveGrenade as Grenade;
use cs_sim::pmove::snap_spawn_to_floor;
use cs_sim::rules::{MatchConfig, MatchWorld, PlantedC4, PlayerInput, RoundPhase, TICK_DT};

/// A live match on de_dust2 with one player per entry of `teams` on a clear patch of the CT
/// spawn, at the same height, facing +x, `gap` units apart along x.
fn live_match(
    vfs: &Vfs,
    friendly_fire: bool,
    teams: &[SpawnTeam],
    gap: f32,
) -> (MatchWorld, Vec<u32>) {
    let map = BspMap::load(vfs, "de_dust2").expect("de_dust2");
    let mats = MaterialTable::load(vfs);
    let collision = BspCollision::from_map(&map, mats.clone());
    let mut world = MatchWorld::new(
        &map,
        mats,
        MatchConfig {
            freeze_time_sec: 0.0,
            friendly_fire,
            ..MatchConfig::default()
        },
    );
    let ids: Vec<u32> = teams
        .iter()
        .enumerate()
        .map(|(i, t)| world.add_player(format!("p{i}"), *t, false))
        .collect();
    world.start_new_round();
    assert_eq!(world.phase, RoundPhase::Live);
    let spawn = map
        .spawns
        .iter()
        .find(|s| s.team == SpawnTeam::CounterTerrorist)
        .expect("CT spawn");
    let base = snap_spawn_to_floor(spawn.position, &collision);
    for (i, id) in ids.iter().enumerate() {
        let p = world.player_mut(*id).unwrap();
        p.mv.origin = base + Vec3::new(gap * i as f32, 0.0, 0.0);
        p.mv.velocity = Vec3::ZERO;
        p.yaw_deg = 0.0;
        p.pitch_deg = 0.0;
        p.attack_cooldown = 0.0;
        p.reload_timer = 0.0;
        p.draw_timer = 0.0;
    }
    (world, ids)
}

fn step_one(world: &mut MatchWorld, ids: &[u32], who: u32, attack: bool, attack2: bool) {
    // A human's command carries its view angles: keep each player facing where it faces.
    let inputs: Vec<(u32, PlayerInput)> = ids
        .iter()
        .map(|&id| {
            let (yaw, pitch) = world
                .player(id)
                .map_or((0.0, 0.0), |p| (p.yaw_deg, p.pitch_deg));
            (
                id,
                PlayerInput {
                    move_cmd: MoveInputCmd {
                        yaw_deg: yaw,
                        pitch_deg: pitch,
                        ..MoveInputCmd::default()
                    },
                    attack: id == who && attack,
                    attack2: id == who && attack2,
                    ..PlayerInput::default()
                },
            )
        })
        .collect();
    world.step(&inputs, TICK_DT);
}

/// A match of a CT and two Ts (the second T keeps the round going when the first dies, so no
/// round-end money is paid) at `gap` units, the CT holding the knife.
fn knife_match(vfs: &Vfs, gap: f32) -> (MatchWorld, Vec<u32>) {
    let (mut w, ids) = live_match(
        vfs,
        false,
        &[
            SpawnTeam::CounterTerrorist,
            SpawnTeam::Terrorist,
            SpawnTeam::Terrorist,
        ],
        gap,
    );
    assert!(w.player_mut(ids[0]).unwrap().select_weapon(WeaponId::Knife));
    w.player_mut(ids[0]).unwrap().draw_timer = 0.0;
    (w, ids)
}

/// The knife in a match: a swing does 15 and reaches 48 units, a stab does 65 and reaches 32,
/// tripled when the stabber stands behind its victim (flat dot above 0.8); a miss waits less.
#[test]
fn gap_105_knife_in_a_match_follows_cs_game() {
    let Some(vfs) = retail() else { return };
    // Swing at 40 units: 15 damage; at 60 units: out of reach.
    let (mut w, ids) = knife_match(&vfs, 40.0);
    step_one(&mut w, &ids, ids[0], true, false);
    assert_eq!(
        w.player(ids[1]).unwrap().health,
        100 - 15,
        "a swing does 15"
    );
    let (mut w, ids) = knife_match(&vfs, 60.0);
    step_one(&mut w, &ids, ids[0], true, false);
    assert_eq!(
        w.player(ids[1]).unwrap().health,
        100,
        "a swing reaches 48 units, not 60"
    );
    let cooldown = w.player(ids[0]).unwrap().attack_cooldown;
    assert!(
        cooldown > 0.30 && cooldown < 0.36,
        "a miss waits 0.35 s: {cooldown}"
    );
    // Stab at 50 (the victim's hitbox starts about 8 units nearer): out of its 32 units.
    let (mut w, ids) = knife_match(&vfs, 50.0);
    step_one(&mut w, &ids, ids[0], false, true);
    assert_eq!(
        w.player(ids[1]).unwrap().health,
        100,
        "a stab reaches 32 units, not 50"
    );
    // Stab at 25 from behind: 65 x 3 kills, the stabber is paid.
    let (mut w, ids) = knife_match(&vfs, 25.0);
    let money = w.player(ids[0]).unwrap().money;
    step_one(&mut w, &ids, ids[0], false, true);
    assert!(
        !w.player(ids[1]).unwrap().alive,
        "a stab in the back does 195"
    );
    assert_eq!(w.player(ids[0]).unwrap().frags, 1);
    assert_eq!(w.player(ids[0]).unwrap().money, money + 300);
    // Face to face the same stab does 65 only.
    let (mut w, ids) = knife_match(&vfs, 25.0);
    w.player_mut(ids[1]).unwrap().yaw_deg = 180.0;
    step_one(&mut w, &ids, ids[0], false, true);
    assert_eq!(w.player(ids[1]).unwrap().health, 100 - 65);
}

fn live_he(w: &mut MatchWorld, owner: u32, at: Vec3) {
    w.grenades.push(Grenade {
        id: 900,
        owner_id: owner,
        kind: GrenadeKind::He,
        position: at,
        velocity: Vec3::ZERO,
        fuse_remaining: 0.0,
        on_ground: true,
    });
}

/// An HE grenade in a match: with friendly fire off it hurts the thrower and the enemy but not
/// the thrower's teammate; killing the enemy pays 300, the thrower killing itself loses a frag
/// and gets no money.
#[test]
fn gap_105_he_in_a_match_spares_teammates_and_scores_like_player_killed() {
    let Some(vfs) = retail() else { return };
    // A fourth player (a T that survives) keeps the round going, so no round-end money is paid.
    let (mut w, ids) = live_match(
        &vfs,
        false,
        &[
            SpawnTeam::CounterTerrorist,
            SpawnTeam::CounterTerrorist,
            SpawnTeam::Terrorist,
            SpawnTeam::Terrorist,
        ],
        20.0,
    );
    let (owner, mate, enemy) = (ids[0], ids[1], ids[2]);
    let at = w.player(mate).unwrap().mv.origin;
    w.player_mut(enemy).unwrap().health = 1;
    live_he(&mut w, owner, at);
    let money = w.player(owner).unwrap().money;
    step_one(&mut w, &ids, owner, false, false);
    assert_eq!(
        w.player(mate).unwrap().health,
        100,
        "a teammate is spared without friendly fire"
    );
    assert!(
        w.player(owner).unwrap().health < 100,
        "the thrower is hurt by its own grenade"
    );
    assert!(!w.player(enemy).unwrap().alive);
    assert_eq!(w.player(owner).unwrap().frags, 1);
    assert_eq!(w.player(owner).unwrap().money, money + 300);
    // Its own grenade kills the thrower: -1 frag, no money.
    let (mut w, ids) = live_match(
        &vfs,
        false,
        &[
            SpawnTeam::CounterTerrorist,
            SpawnTeam::Terrorist,
            SpawnTeam::CounterTerrorist,
        ],
        300.0,
    );
    let owner = ids[0];
    w.player_mut(owner).unwrap().health = 1;
    let at = w.player(owner).unwrap().mv.origin;
    live_he(&mut w, owner, at);
    let money = w.player(owner).unwrap().money;
    step_one(&mut w, &ids, owner, false, false);
    assert!(!w.player(owner).unwrap().alive);
    assert_eq!(w.player(owner).unwrap().frags, -1);
    assert_eq!(w.player(owner).unwrap().money, money);
}

/// The planted C4: its blast is the planter's. The T planter and the CT next to it both die
/// (1 health each): with the planter known the CT pays it 300 (and the planter's own death costs
/// a frag, the CT's a frag: net 0); with no planter left the blast is the world's and pays
/// nothing. The round ends either way (terrorists win), which pays both runs alike.
#[test]
fn gap_105_c4_blast_blames_the_planter() {
    let Some(vfs) = retail() else { return };
    let mut results = Vec::new();
    for planter_exists in [true, false] {
        let (mut w, ids) = live_match(
            &vfs,
            false,
            &[SpawnTeam::Terrorist, SpawnTeam::CounterTerrorist],
            40.0,
        );
        let (t, ct) = (ids[0], ids[1]);
        let pos = w.player(t).unwrap().mv.origin;
        w.player_mut(t).unwrap().health = 1;
        w.player_mut(ct).unwrap().health = 1;
        w.planted_c4 = Some(PlantedC4 {
            position: pos,
            timer: 0.005,
            beep_accum: 0.0,
            defuser_id: None,
            planter_id: planter_exists.then_some(t),
        });
        w.phase = RoundPhase::BombPlanted;
        step_one(&mut w, &ids, t, false, false);
        assert!(!w.player(ct).unwrap().alive && !w.player(t).unwrap().alive);
        results.push((w.player(t).unwrap().frags, w.player(t).unwrap().money));
    }
    let (with_planter, without) = (results[0], results[1]);
    // Planter known: +1 (the enemy) -1 (itself) = 0 frags and 300 more than the world's blast.
    assert_eq!(with_planter.0, 0);
    assert_eq!(without.0, 0, "the world's blast changes no frags");
    assert_eq!(
        with_planter.1,
        without.1 + 300,
        "only the planter is paid for the enemy it killed"
    );
}

/// A bullet through a thin wall (6 units) reaches the player behind it with a fraction of its
/// damage (`FireBullets3` on de_dust2: the second pass starts 39 units - the AK-47's power, dirt
/// does not lower it - past the entry, beyond the wall, and hits the player with the damage
/// halved by the pass); and the shot cannot reach a player in front of a wall from behind it.
#[test]
fn gap_105_a_bullet_goes_through_a_thin_wall_and_loses_half_its_damage() {
    use cs_sim::weapons::WeaponInstance;
    let Some(vfs) = retail() else { return };
    // Shooter's eye (standing on the floor), direction, wall distance and thickness: measured on
    // de_dust2 along the horizontal line.
    let eye = Vec3::new(448.0, 2464.0, -74.96875);
    let dir = Vec3::new(0.38268343, -0.9238795, 0.0);
    let (wall_dist, thickness) = (167.2_f32, 6.0_f32);
    let mut lost_through = 0;
    let mut lost_open = 0;
    for behind_wall in [true, false] {
        let (mut w, ids) = live_match(
            &vfs,
            false,
            &[
                SpawnTeam::CounterTerrorist,
                SpawnTeam::Terrorist,
                SpawnTeam::Terrorist,
            ],
            0.0,
        );
        let (shooter, victim) = (ids[0], ids[1]);
        let yaw = dir.y.atan2(dir.x).to_degrees();
        {
            let p = w.player_mut(shooter).unwrap();
            p.mv.origin = eye - Vec3::new(0.0, 0.0, 17.0);
            p.yaw_deg = yaw;
            p.weapons.push(WeaponInstance::new(WeaponId::Ak47));
            assert!(p.select_weapon(WeaponId::Ak47));
            p.draw_timer = 0.0;
        }
        // Behind the wall, or the same distance away in front of it (a clear shot).
        let distance = if behind_wall {
            wall_dist + thickness + 60.0
        } else {
            60.0
        };
        {
            let v = w.player_mut(victim).unwrap();
            v.mv.origin = eye - Vec3::new(0.0, 0.0, 17.0) + dir * distance;
            v.yaw_deg = yaw + 180.0;
        }
        // The third player stays out of the line and the round alive.
        w.player_mut(ids[2]).unwrap().mv.origin = eye - Vec3::new(0.0, 0.0, 17.0) - dir * 200.0;
        // Let everybody settle on the floor (a shot from the air is very inaccurate).
        for _ in 0..30 {
            step_one(&mut w, &ids, u32::MAX, false, false);
        }
        // The probe measured the wall along this height: put both back on it, standing.
        for id in [shooter, victim] {
            let p = w.player_mut(id).unwrap();
            p.mv.origin.z = eye.z - 17.0;
            p.mv.velocity = Vec3::ZERO;
            p.mv.on_ground = true;
        }
        // The victim a little higher: the shot (eye height) meets the middle of its chest, so
        // both shots hit the same hit group whatever the spread.
        w.player_mut(victim).unwrap().mv.origin.z += 8.0;
        let clip_before = w.player(shooter).unwrap().weapons.last().unwrap().clip;
        step_one(&mut w, &ids, shooter, true, false);
        assert_eq!(
            w.player(shooter).unwrap().weapons.last().unwrap().clip,
            clip_before - 1,
            "the AK-47 fired"
        );
        let lost = 100 - w.player(victim).unwrap().health;
        if behind_wall {
            lost_through = lost;
        } else {
            lost_open = lost;
        }
    }
    // The clear shot does the AK-47's 36 (x4 on the head); through the wall the pass halves it
    // and the range falloff takes a little more.
    assert!(lost_open >= 30, "a clear AK shot does {lost_open}");
    assert!(lost_through > 0, "a bullet goes through a 6 unit wall");
    assert!(
        lost_through * 2 <= lost_open + 2 && lost_through * 3 >= lost_open,
        "through the wall {lost_through}, in the open {lost_open}: about half"
    );
}
