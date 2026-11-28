//! Client-side weapon prediction (`cl_lw 1`), matching ReGameDLL_CS / HL client weapon
//! state progression (`ItemPostFrame`, shared random spread, recoil punch, scope zoom,
//! silencer/burst toggles, reload, dryfire, and tactical shield draw/undraw).
//!
//! State transitions (`clip`, timers, `punchangle`, `fov`, `weapon_state`, `weaponanim`) run on
//! every prediction step (including replays so server ack reconciliation stays exact). Visual
//! and audio emissions (`PredictedWeaponEvent` and dryfire `PredictedSound`) are strictly gated
//! on `runfuncs && cl_lw` so prediction replays never double-fire effects.

use std::collections::BTreeMap;

use cs_proto48::delta::{GoldSrcUserCmd, GoldSrcWeaponData};
use cs_proto48::event::EventArgs;

use crate::predict::{LocalState, PredictedSound};

/// Button bitmasks (`in_buttons.h`).
pub const IN_ATTACK: u16 = 1 << 0;
pub const IN_ATTACK2: u16 = 1 << 11;
pub const IN_RELOAD: u16 = 1 << 13;

/// `iuser3` bitmasks (`cdll_dll.h` / `cs-pm::pm::consts`).
pub const PLAYER_CAN_SHOOT: i32 = 1 << 0;
pub const PLAYER_FREEZE_TIME_OVER: i32 = 1 << 1;
pub const PLAYER_IN_BOMB_ZONE: i32 = 1 << 2;
pub const PLAYER_HOLDING_SHIELD: i32 = 1 << 3;

/// `WPNSTATE_*` bits in `weapon_data_t.m_iWeaponState`.
pub const WPNSTATE_USP_SILENCED: i32 = 1 << 0;
pub const WPNSTATE_GLOCK18_BURST_MODE: i32 = 1 << 1;
pub const WPNSTATE_M4A1_SILENCED: i32 = 1 << 2;
pub const WPNSTATE_ELITE_LEFT: i32 = 1 << 3;
pub const WPNSTATE_FAMAS_BURST_MODE: i32 = 1 << 4;
pub const WPNSTATE_SHIELD_DRAWN: i32 = 1 << 5;

/// `DEFAULT_FOV` (`weapons.h`).
pub const DEFAULT_FOV: f32 = 90.0;
/// `SHIELD_MAX_SPEED` while shield is drawn.
pub const SHIELD_DRAWN_MAX_SPEED: f32 = 180.0;

/// Numeric `WeaponIdType` values matching ReGameDLL_CS `weapontype.h`.
pub mod weapon_id {
    pub const P228: i32 = 1;
    pub const SCOUT: i32 = 3;
    pub const HEGRENADE: i32 = 4;
    pub const XM1014: i32 = 5;
    pub const C4: i32 = 6;
    pub const MAC10: i32 = 7;
    pub const AUG: i32 = 8;
    pub const SMOKEGRENADE: i32 = 9;
    pub const ELITE: i32 = 10;
    pub const FIVESEVEN: i32 = 11;
    pub const UMP45: i32 = 12;
    pub const SG550: i32 = 13;
    pub const GALIL: i32 = 14;
    pub const FAMAS: i32 = 15;
    pub const USP: i32 = 16;
    pub const GLOCK18: i32 = 17;
    pub const AWP: i32 = 18;
    pub const MP5N: i32 = 19;
    pub const M249: i32 = 20;
    pub const M3: i32 = 21;
    pub const M4A1: i32 = 22;
    pub const TMP: i32 = 23;
    pub const G3SG1: i32 = 24;
    pub const FLASHBANG: i32 = 25;
    pub const DEAGLE: i32 = 26;
    pub const SG552: i32 = 27;
    pub const AK47: i32 = 28;
    pub const KNIFE: i32 = 29;
    pub const P90: i32 = 30;
}

/// A local weapon fire/swing event predicted by `cl_lw 1`, ready to queue via `EventQueue::push_local`.
#[derive(Debug, Clone, PartialEq)]
pub struct PredictedWeaponEvent {
    pub event_name: &'static str,
    pub args: EventArgs,
}

/// A locally predicted viewmodel animation (`EV_WeaponAnimation(seq, body)`), emitted strictly
/// on first-time prediction (`runfuncs && cl_lw`) so command replays never double-trigger or
/// stutter consecutive sequences (e.g. shotgun shell inserts or knife slashes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PredictedViewAnim {
    pub seq: i32,
    pub body: i32,
}

/// Cross-step accuracy/recoil bookkeeping per weapon predicted locally between server updates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PredictWeaponExtras {
    pub accuracy: f32,
    pub shots_fired: i32,
    pub direction: i32,
    pub last_fire: f32,
    pub has_fired: bool,
    pub time_since_fire: f32,
    pub delay_fire: bool,
    pub decrease_shots_timer: f32,
    pub burst_shots_fired: i32,
    pub burst_timer: f32,
    pub burst_spread: f32,
    pub play_empty_sound: bool,
    pub resume_zoom: bool,
    pub last_zoom: f32,
    /// Grenade pin has been pulled and release will throw once `m_fl_time_weapon_idle <= 0`.
    pub grenade_start_throw: bool,
    /// Player released `+attack` after pulling pin (or finished throw awaiting redraw).
    pub grenade_released: bool,
    /// C4 bomb arming sequence is in progress (`maxspeed = 1.0`).
    pub c4_arming: bool,
    /// Seconds elapsed since C4 arming began (plants at `3.0s`, plays `drop` at `2.25s`).
    pub c4_arm_elapsed: f32,
    /// Whether `C4_DROP` (`seq 2`) was already emitted at `0.75s` remaining.
    pub c4_drop_anim_sent: bool,
    /// Knife `m_iSwing` (`weapon_data_t.iuser1`): alternates the predicted slash sequence.
    pub swing: i32,
}

impl Default for PredictWeaponExtras {
    fn default() -> Self {
        Self {
            accuracy: 0.2,
            shots_fired: 0,
            direction: 0,
            last_fire: 0.0,
            has_fired: false,
            time_since_fire: 0.0,
            delay_fire: false,
            decrease_shots_timer: 0.0,
            burst_shots_fired: 0,
            burst_timer: 0.0,
            burst_spread: 0.0,
            play_empty_sound: true,
            resume_zoom: false,
            last_zoom: DEFAULT_FOV,
            grenade_start_throw: false,
            grenade_released: false,
            c4_arming: false,
            c4_arm_elapsed: 0.0,
            c4_drop_anim_sent: false,
            swing: 0,
        }
    }
}

impl PredictWeaponExtras {
    /// Initializes per-weapon deploy accuracy matching `CBasePlayerWeapon::Deploy` in `mp.dll` / `cs-game`.
    pub fn for_weapon(wid: i32) -> Self {
        let accuracy = weapon_spec(wid).map_or(0.2, |s| s.initial_accuracy());
        Self {
            accuracy,
            ..Self::default()
        }
    }

    /// Seeds the fields the server packs into `weapon_data_t` for the client's weapon code
    /// (ReGameDLL `GetWeaponData`): `m_fInZoom` carries `m_iShotsFired`, `m_fAimedDamage`
    /// `m_flLastFire`, `fuser2`/`fuser3` the grenade's `m_flStartThrow`/`m_flReleaseThrow` and
    /// `iuser1` the knife's `m_iSwing`. The zoom state itself is `clientdata.fov`, never these.
    pub fn reconcile_from_server(&mut self, server: &GoldSrcWeaponData) {
        self.shots_fired = server.m_f_in_zoom.max(0);
        self.last_fire = server.m_f_aimed_damage;
        // `m_flStartThrow` is the time the pin was pulled (0 when not pulled); the release
        // time is -1 until the pin is pulled, 0 while pending, and the release time after.
        // After the throw (`WeaponIdle`) the start is 0 again while the release stays set until
        // the redraw, which is the predicted "finished the throw, restart" branch.
        self.grenade_start_throw = server.fuser2 != 0.0;
        self.grenade_released = server.fuser3 > 0.0;
        self.swing = server.iuser1;
    }
}

/// Mirrors the extras back into the predicted `weapon_data_t` slot the way the server packs
/// them, so a re-read of the slot (and the next reconcile) sees consistent values. The zoom
/// state is never stored here.
fn sync_weapon_data_from_extras(state: &mut LocalState, extras: &BTreeMap<i32, PredictWeaponExtras>) {
    for (wid, ex) in extras {
        let Ok(id) = u8::try_from(*wid) else { continue };
        if let Some(w) = state.weapon.weapons.get_mut(&id) {
            w.m_f_in_zoom = ex.shots_fired;
            w.m_f_aimed_damage = ex.last_fire;
            w.iuser1 = ex.swing;
        }
    }
}

/// `seed_table[256]` from ReGameDLL_CS `util.cpp` (`UTIL_SharedRandomLong`/`Float`), verbatim.
const SEED_TABLE: [u32; 256] = [
    28985, 27138, 26457, 9451, 17764, 10909, 28790, 8716, 6361, 4853, 17798, 21977, 19643, 20662,
    10834, 20103, 27067, 28634, 18623, 25849, 8576, 26234, 23887, 18228, 32587, 4836, 3306, 1811,
    3035, 24559, 18399, 315, 26766, 907, 24102, 12370, 9674, 2972, 10472, 16492, 22683, 11529,
    27968, 30406, 13213, 2319, 23620, 16823, 10013, 23772, 21567, 1251, 19579, 20313, 18241, 30130,
    8402, 20807, 27354, 7169, 21211, 17293, 5410, 19223, 10255, 22480, 27388, 9946, 15628, 24389,
    17308, 2370, 9530, 31683, 25927, 23567, 11694, 26397, 32602, 15031, 18255, 17582, 1422, 28835,
    23607, 12597, 20602, 10138, 5212, 1252, 10074, 23166, 19823, 31667, 5902, 24630, 18948, 14330,
    14950, 8939, 23540, 21311, 22428, 22391, 3583, 29004, 30498, 18714, 4278, 2437, 22430, 3439,
    28313, 23161, 25396, 13471, 19324, 15287, 2563, 18901, 13103, 16867, 9714, 14322, 15197, 26889,
    19372, 26241, 31925, 14640, 11497, 8941, 10056, 6451, 28656, 10737, 13874, 17356, 8281, 25937,
    1661, 4850, 7448, 12744, 21826, 5477, 10167, 16705, 26897, 8839, 30947, 27978, 27283, 24685,
    32298, 3525, 12398, 28726, 9475, 10208, 617, 13467, 22287, 2376, 6097, 26312, 2974, 9114,
    21787, 28010, 4725, 15387, 3274, 10762, 31695, 17320, 18324, 12441, 16801, 27376, 22464, 7500,
    5666, 18144, 15314, 31914, 31627, 6495, 5226, 31203, 2331, 4668, 12650, 18275, 351, 7268,
    31319, 30119, 7600, 2905, 13826, 11343, 13053, 15583, 30055, 31093, 5067, 761, 9685, 11070,
    21369, 27155, 3663, 26542, 20169, 12161, 15411, 30401, 7580, 31784, 8985, 29367, 20989, 14203,
    29694, 21167, 10337, 1706, 28578, 887, 3373, 19477, 14382, 675, 7033, 15111, 26138, 12252,
    30996, 21409, 25678, 18555, 13256, 23316, 22407, 16727, 991, 9236, 5373, 29402, 6117, 15241,
    27715, 19291, 19888, 19847,
];

#[derive(Debug, Clone, Copy)]
struct URandom {
    seed: u32,
}

impl URandom {
    fn new(seed: u32) -> Self {
        Self {
            seed: SEED_TABLE[(seed & 0xFF) as usize],
        }
    }

    fn random(&mut self) -> u32 {
        self.seed = self.seed.wrapping_mul(69069);
        self.seed = self
            .seed
            .wrapping_add(SEED_TABLE[(self.seed & 0xFF) as usize].wrapping_add(1));
        self.seed & 0x0FFF_FFFF
    }
}

/// `UTIL_SharedRandomLong` matching ReGameDLL_CS `util.cpp` bit-for-bit.
pub fn shared_random_long(seed: u32, low: i32, high: i32) -> i32 {
    let range = (high.wrapping_sub(low).wrapping_add(1)) as u32;
    let mut r = URandom::new((high as u32).wrapping_add(low as u32).wrapping_add(seed));
    if range != 1 {
        if range == 0 {
            return low;
        }
        let rnum = r.random();
        let offset = rnum % range;
        return low.wrapping_add(offset as i32);
    }
    low
}

/// `UTIL_SharedRandomFloat` matching ReGameDLL_CS `util.cpp` bit-for-bit.
pub fn shared_random_float(seed: u32, low: f32, high: f32) -> f32 {
    let range = ((high - low) as i64) as u32;
    let mut r = URandom::new(
        seed.wrapping_add(low.to_bits())
            .wrapping_add(high.to_bits()),
    );
    r.random();
    r.random();
    if range != 0 {
        let tensixrand = r.random() & 0xFFFF;
        let offset = tensixrand as f32 / 65536.0_f32;
        return low + offset * range as f32;
    }
    low
}

/// Computes the exact 2D shot displacement `(x * spread, y * spread)` matching `FireBullets3`
/// when `shot == 1` (`UTIL_SharedRandomFloat` x4 with `seed..seed+3`).
pub fn fire_bullets3_spread_offset(spread: f32, random_seed: u32) -> (f32, f32) {
    let x = shared_random_float(random_seed, -0.5, 0.5)
        + shared_random_float(random_seed.wrapping_add(1), -0.5, 0.5);
    let y = shared_random_float(random_seed.wrapping_add(2), -0.5, 0.5)
        + shared_random_float(random_seed.wrapping_add(3), -0.5, 0.5);
    (x * spread, y * spread)
}

#[derive(Debug, Clone, Copy)]
struct KickParams {
    up_base: f32,
    lateral_base: f32,
    up_modifier: f32,
    lateral_modifier: f32,
    up_max: f32,
    lateral_max: f32,
    direction_change: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AccFormula {
    CubedInt,
    SquaredInt,
    Mp5SquaredF64,
}

#[derive(Debug, Clone, Copy)]
enum WeaponKind {
    Pistol {
        range_coeffs: [f64; 4],
        alt_range_coeffs: Option<[f64; 4]>,
        cycle_time: f32,
        burst_cycle_time: Option<f32>,
        deploy_accuracy: f32,
        acc_decay_base: f32,
        acc_decay_k: f32,
        acc_high: f32,
        acc_low: f32,
        silencer_bit: Option<i32>,
        burst_bit: Option<i32>,
    },
    Shotgun {
        reload_step_anim: i32,
        cycle_time: f32,
    },
    Automatic {
        accuracy_divisor: i32,
        acc_base: f32,
        acc_cap: f32,
        acc_formula: AccFormula,
        deploy_accuracy: f32,
        reload_accuracy: f32,
        kick_air_first: bool,
        cycle_time: f32,
        zoom_cycle_time: Option<f32>,
        silencer_bit: Option<i32>,
        burst_bit: Option<i32>,
        stand_k: f64,
        silenced_stand_k: Option<f64>,
        duck_k: f64,
        move_k: f64,
        air_k: f64,
        move_base: f64,
        air_base: f64,
        move_speed_thresh: f32,
        punch_scale: f32,
        kick_stand: KickParams,
        kick_duck: KickParams,
        kick_move: KickParams,
        kick_air: KickParams,
    },
    Sniper {
        cycle_time: f32,
        two_step_zoom_second: f32,
        zoom_max_speed: f32,
        deploy_accuracy: f32,
    },
    Knife,
    Grenade,
    C4,
}

#[derive(Debug, Clone, Copy)]
struct WeaponSpec {
    event_name: &'static str,
    max_clip: i32,
    reload_time: f32,
    reload_anim: i32,
    max_speed: f32,
    allows_shield: bool,
    is_pistol: bool,
    kind: WeaponKind,
}

impl WeaponSpec {
    fn initial_accuracy(self) -> f32 {
        match self.kind {
            WeaponKind::Pistol {
                deploy_accuracy, ..
            } => deploy_accuracy,
            WeaponKind::Automatic {
                deploy_accuracy, ..
            } => deploy_accuracy,
            WeaponKind::Sniper {
                deploy_accuracy, ..
            } => deploy_accuracy,
            _ => 0.2,
        }
    }

    fn reload_accuracy(self) -> f32 {
        match self.kind {
            WeaponKind::Pistol {
                deploy_accuracy, ..
            } => deploy_accuracy,
            WeaponKind::Automatic {
                reload_accuracy, ..
            } => reload_accuracy,
            _ => 0.2,
        }
    }
}

fn weapon_spec(id: i32) -> Option<WeaponSpec> {
    use weapon_id::*;
    Some(match id {
        P228 => WeaponSpec {
            event_name: "events/p228.sc",
            max_clip: 13,
            reload_time: 2.7,
            reload_anim: 5,
            max_speed: 250.0,
            allows_shield: true,
            is_pistol: true,
            kind: WeaponKind::Pistol {
                range_coeffs: [1.5, 0.255, 0.075, 0.15],
                alt_range_coeffs: None,
                cycle_time: 0.15,
                burst_cycle_time: None,
                deploy_accuracy: 0.9,
                acc_decay_base: 0.325,
                acc_decay_k: 0.3,
                acc_high: 0.9,
                acc_low: 0.6,
                silencer_bit: None,
                burst_bit: None,
            },
        },
        GLOCK18 => WeaponSpec {
            event_name: "events/glock18.sc",
            max_clip: 20,
            reload_time: 2.2,
            reload_anim: 7,
            max_speed: 250.0,
            allows_shield: true,
            is_pistol: true,
            kind: WeaponKind::Pistol {
                range_coeffs: [1.0, 0.165, 0.075, 0.1],
                alt_range_coeffs: Some([1.2, 0.185, 0.095, 0.3]),
                cycle_time: 0.15,
                burst_cycle_time: Some(0.5),
                deploy_accuracy: 0.9,
                acc_decay_base: 0.325,
                acc_decay_k: 0.275,
                acc_high: 0.9,
                acc_low: 0.6,
                silencer_bit: None,
                burst_bit: Some(WPNSTATE_GLOCK18_BURST_MODE),
            },
        },
        USP => WeaponSpec {
            event_name: "events/usp.sc",
            max_clip: 12,
            reload_time: 2.7,
            reload_anim: 5,
            max_speed: 250.0,
            allows_shield: true,
            is_pistol: true,
            kind: WeaponKind::Pistol {
                range_coeffs: [1.2, 0.225, 0.08, 0.1],
                alt_range_coeffs: Some([1.3, 0.25, 0.125, 0.15]),
                cycle_time: 0.15,
                burst_cycle_time: None,
                deploy_accuracy: 0.92,
                acc_decay_base: 0.3,
                acc_decay_k: 0.275,
                acc_high: 0.92,
                acc_low: 0.6,
                silencer_bit: Some(WPNSTATE_USP_SILENCED),
                burst_bit: None,
            },
        },
        DEAGLE => WeaponSpec {
            event_name: "events/deagle.sc",
            max_clip: 7,
            reload_time: 2.2,
            reload_anim: 4,
            max_speed: 250.0,
            allows_shield: true,
            is_pistol: true,
            kind: WeaponKind::Pistol {
                range_coeffs: [1.5, 0.25, 0.115, 0.13],
                alt_range_coeffs: None,
                cycle_time: 0.225,
                burst_cycle_time: None,
                deploy_accuracy: 0.9,
                acc_decay_base: 0.4,
                acc_decay_k: 0.35,
                acc_high: 0.9,
                acc_low: 0.55,
                silencer_bit: None,
                burst_bit: None,
            },
        },
        FIVESEVEN => WeaponSpec {
            event_name: "events/fiveseven.sc",
            max_clip: 20,
            reload_time: 2.7,
            reload_anim: 4,
            max_speed: 250.0,
            allows_shield: true,
            is_pistol: true,
            kind: WeaponKind::Pistol {
                range_coeffs: [1.5, 0.255, 0.075, 0.15],
                alt_range_coeffs: None,
                cycle_time: 0.15,
                burst_cycle_time: None,
                deploy_accuracy: 0.92,
                acc_decay_base: 0.275,
                acc_decay_k: 0.25,
                acc_high: 0.92,
                acc_low: 0.725,
                silencer_bit: None,
                burst_bit: None,
            },
        },
        ELITE => WeaponSpec {
            event_name: "events/elite_left.sc",
            max_clip: 30,
            reload_time: 4.5,
            reload_anim: 14,
            max_speed: 250.0,
            allows_shield: false,
            is_pistol: true,
            kind: WeaponKind::Pistol {
                range_coeffs: [1.3, 0.175, 0.08, 0.1],
                alt_range_coeffs: None,
                cycle_time: 0.075,
                burst_cycle_time: None,
                deploy_accuracy: 0.88,
                acc_decay_base: 0.325,
                acc_decay_k: 0.275,
                acc_high: 0.88,
                acc_low: 0.55,
                silencer_bit: None,
                burst_bit: None,
            },
        },
        M3 => WeaponSpec {
            event_name: "events/m3.sc",
            max_clip: 8,
            reload_time: 0.55,
            reload_anim: 3,
            max_speed: 230.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Shotgun {
                reload_step_anim: 5,
                cycle_time: 0.875,
            },
        },
        XM1014 => WeaponSpec {
            event_name: "events/xm1014.sc",
            max_clip: 7,
            reload_time: 0.55,
            reload_anim: 3,
            max_speed: 240.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Shotgun {
                reload_step_anim: 5,
                cycle_time: 0.25,
            },
        },
        MAC10 => WeaponSpec {
            event_name: "events/mac10.sc",
            max_clip: 30,
            reload_time: 3.15,
            reload_anim: 1,
            max_speed: 250.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 200,
                acc_base: 0.6,
                acc_cap: 1.65,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.15,
                reload_accuracy: 0.0,
                kick_air_first: true,
                cycle_time: 0.07,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.03,
                silenced_stand_k: None,
                duck_k: 0.03,
                move_k: 0.03,
                air_k: 0.375,
                move_base: 0.0,
                air_base: 0.0,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.775,
                    lateral_base: 0.425,
                    up_modifier: 0.2,
                    lateral_modifier: 0.03,
                    up_max: 3.0,
                    lateral_max: 2.75,
                    direction_change: 9,
                },
                kick_duck: KickParams {
                    up_base: 0.75,
                    lateral_base: 0.4,
                    up_modifier: 0.175,
                    lateral_modifier: 0.03,
                    up_max: 2.75,
                    lateral_max: 2.5,
                    direction_change: 10,
                },
                kick_move: KickParams {
                    up_base: 0.9,
                    lateral_base: 0.45,
                    up_modifier: 0.25,
                    lateral_modifier: 0.035,
                    up_max: 3.5,
                    lateral_max: 2.75,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 1.3,
                    lateral_base: 0.55,
                    up_modifier: 0.4,
                    lateral_modifier: 0.05,
                    up_max: 4.75,
                    lateral_max: 3.75,
                    direction_change: 5,
                },
            },
        },
        TMP => WeaponSpec {
            event_name: "events/tmp.sc",
            max_clip: 30,
            reload_time: 2.12,
            reload_anim: 1,
            max_speed: 250.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 200,
                acc_base: 0.55,
                acc_cap: 1.4,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.2,
                kick_air_first: true,
                cycle_time: 0.07,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.03,
                silenced_stand_k: None,
                duck_k: 0.03,
                move_k: 0.03,
                air_k: 0.25,
                move_base: 0.0,
                air_base: 0.0,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.725,
                    lateral_base: 0.375,
                    up_modifier: 0.15,
                    lateral_modifier: 0.025,
                    up_max: 2.75,
                    lateral_max: 2.25,
                    direction_change: 9,
                },
                kick_duck: KickParams {
                    up_base: 0.7,
                    lateral_base: 0.35,
                    up_modifier: 0.125,
                    lateral_modifier: 0.025,
                    up_max: 2.5,
                    lateral_max: 2.0,
                    direction_change: 10,
                },
                kick_move: KickParams {
                    up_base: 0.8,
                    lateral_base: 0.4,
                    up_modifier: 0.2,
                    lateral_modifier: 0.03,
                    up_max: 3.0,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 1.1,
                    lateral_base: 0.5,
                    up_modifier: 0.35,
                    lateral_modifier: 0.045,
                    up_max: 4.5,
                    lateral_max: 3.5,
                    direction_change: 6,
                },
            },
        },
        MP5N => WeaponSpec {
            event_name: "events/mp5n.sc",
            max_clip: 30,
            reload_time: 2.63,
            reload_anim: 1,
            max_speed: 250.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 220,
                acc_base: 0.45,
                acc_cap: 0.75,
                acc_formula: AccFormula::Mp5SquaredF64,
                deploy_accuracy: 0.0,
                reload_accuracy: 0.0,
                kick_air_first: true,
                cycle_time: 0.075,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.04,
                silenced_stand_k: None,
                duck_k: 0.04,
                move_k: 0.04,
                air_k: 0.2,
                move_base: 0.0,
                air_base: 0.0,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.25,
                    lateral_base: 0.175,
                    up_modifier: 0.125,
                    lateral_modifier: 0.02,
                    up_max: 2.25,
                    lateral_max: 1.25,
                    direction_change: 10,
                },
                kick_duck: KickParams {
                    up_base: 0.225,
                    lateral_base: 0.15,
                    up_modifier: 0.1,
                    lateral_modifier: 0.015,
                    up_max: 2.0,
                    lateral_max: 1.0,
                    direction_change: 10,
                },
                kick_move: KickParams {
                    up_base: 0.5,
                    lateral_base: 0.275,
                    up_modifier: 0.2,
                    lateral_modifier: 0.03,
                    up_max: 3.0,
                    lateral_max: 2.0,
                    direction_change: 10,
                },
                kick_air: KickParams {
                    up_base: 0.9,
                    lateral_base: 0.475,
                    up_modifier: 0.35,
                    lateral_modifier: 0.0425,
                    up_max: 5.0,
                    lateral_max: 3.0,
                    direction_change: 6,
                },
            },
        },
        UMP45 => WeaponSpec {
            event_name: "events/ump45.sc",
            max_clip: 25,
            reload_time: 3.5,
            reload_anim: 1,
            max_speed: 250.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 210,
                acc_base: 0.5,
                acc_cap: 1.0,
                acc_formula: AccFormula::SquaredInt,
                deploy_accuracy: 0.0,
                reload_accuracy: 0.0,
                kick_air_first: true,
                cycle_time: 0.1,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.04,
                silenced_stand_k: None,
                duck_k: 0.04,
                move_k: 0.04,
                air_k: 0.24,
                move_base: 0.0,
                air_base: 0.0,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.275,
                    lateral_base: 0.2,
                    up_modifier: 0.15,
                    lateral_modifier: 0.0225,
                    up_max: 2.5,
                    lateral_max: 1.5,
                    direction_change: 10,
                },
                kick_duck: KickParams {
                    up_base: 0.25,
                    lateral_base: 0.175,
                    up_modifier: 0.125,
                    lateral_modifier: 0.02,
                    up_max: 2.25,
                    lateral_max: 1.25,
                    direction_change: 10,
                },
                kick_move: KickParams {
                    up_base: 0.55,
                    lateral_base: 0.3,
                    up_modifier: 0.225,
                    lateral_modifier: 0.03,
                    up_max: 3.5,
                    lateral_max: 2.5,
                    direction_change: 10,
                },
                kick_air: KickParams {
                    up_base: 0.125,
                    lateral_base: 0.65,
                    up_modifier: 0.55,
                    lateral_modifier: 0.0475,
                    up_max: 5.5,
                    lateral_max: 4.0,
                    direction_change: 10,
                },
            },
        },
        P90 => WeaponSpec {
            event_name: "events/p90.sc",
            max_clip: 50,
            reload_time: 3.4,
            reload_anim: 1,
            max_speed: 245.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 175,
                acc_base: 0.45,
                acc_cap: 1.0,
                acc_formula: AccFormula::SquaredInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.2,
                kick_air_first: true,
                cycle_time: 0.066,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.045,
                silenced_stand_k: None,
                duck_k: 0.045,
                move_k: 0.115,
                air_k: 0.3,
                move_base: 0.0,
                air_base: 0.0,
                move_speed_thresh: 170.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.3,
                    lateral_base: 0.225,
                    up_modifier: 0.125,
                    lateral_modifier: 0.02,
                    up_max: 3.25,
                    lateral_max: 1.25,
                    direction_change: 8,
                },
                kick_duck: KickParams {
                    up_base: 0.275,
                    lateral_base: 0.2,
                    up_modifier: 0.125,
                    lateral_modifier: 0.02,
                    up_max: 3.0,
                    lateral_max: 1.0,
                    direction_change: 9,
                },
                kick_move: KickParams {
                    up_base: 0.45,
                    lateral_base: 0.3,
                    up_modifier: 0.2,
                    lateral_modifier: 0.0275,
                    up_max: 4.0,
                    lateral_max: 2.25,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 0.9,
                    lateral_base: 0.45,
                    up_modifier: 0.35,
                    lateral_modifier: 0.04,
                    up_max: 5.25,
                    lateral_max: 3.5,
                    direction_change: 4,
                },
            },
        },
        GALIL => WeaponSpec {
            event_name: "events/galil.sc",
            max_clip: 35,
            reload_time: 2.45,
            reload_anim: 1,
            max_speed: 240.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 200,
                acc_base: 0.35,
                acc_cap: 1.25,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.2,
                kick_air_first: false,
                cycle_time: 0.0875,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.0375,
                silenced_stand_k: None,
                duck_k: 0.0375,
                move_k: 0.07,
                air_k: 0.3,
                move_base: 0.04,
                air_base: 0.04,
                move_speed_thresh: 140.0,
                punch_scale: 10_000_000.0,
                kick_stand: KickParams {
                    up_base: 0.65,
                    lateral_base: 0.35,
                    up_modifier: 0.25,
                    lateral_modifier: 0.015,
                    up_max: 3.5,
                    lateral_max: 2.25,
                    direction_change: 7,
                },
                kick_duck: KickParams {
                    up_base: 0.6,
                    lateral_base: 0.3,
                    up_modifier: 0.2,
                    lateral_modifier: 0.0125,
                    up_max: 3.25,
                    lateral_max: 2.0,
                    direction_change: 7,
                },
                kick_move: KickParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.28,
                    lateral_modifier: 0.045,
                    up_max: 3.75,
                    lateral_max: 3.0,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 1.2,
                    lateral_base: 0.5,
                    up_modifier: 0.23,
                    lateral_modifier: 0.15,
                    up_max: 5.5,
                    lateral_max: 3.5,
                    direction_change: 6,
                },
            },
        },
        FAMAS => WeaponSpec {
            event_name: "events/famas.sc",
            max_clip: 25,
            reload_time: 3.3,
            reload_anim: 1,
            max_speed: 240.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 215,
                acc_base: 0.3,
                acc_cap: 1.0,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.0,
                kick_air_first: false,
                cycle_time: 0.0825,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: Some(WPNSTATE_FAMAS_BURST_MODE),
                stand_k: 0.02,
                silenced_stand_k: None,
                duck_k: 0.02,
                move_k: 0.07,
                air_k: 0.3,
                move_base: 0.03,
                air_base: 0.03,
                move_speed_thresh: 140.0,
                punch_scale: 10_000_000.0,
                kick_stand: KickParams {
                    up_base: 0.625,
                    lateral_base: 0.375,
                    up_modifier: 0.25,
                    lateral_modifier: 0.0125,
                    up_max: 3.5,
                    lateral_max: 2.25,
                    direction_change: 8,
                },
                kick_duck: KickParams {
                    up_base: 0.575,
                    lateral_base: 0.325,
                    up_modifier: 0.2,
                    lateral_modifier: 0.011,
                    up_max: 3.25,
                    lateral_max: 2.0,
                    direction_change: 8,
                },
                kick_move: KickParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.275,
                    lateral_modifier: 0.05,
                    up_max: 4.0,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 1.25,
                    lateral_base: 0.45,
                    up_modifier: 0.22,
                    lateral_modifier: 0.18,
                    up_max: 5.5,
                    lateral_max: 4.0,
                    direction_change: 5,
                },
            },
        },
        AK47 => WeaponSpec {
            event_name: "events/ak47.sc",
            max_clip: 30,
            reload_time: 2.45,
            reload_anim: 1,
            max_speed: 221.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 200,
                acc_base: 0.35,
                acc_cap: 1.25,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.2,
                kick_air_first: false,
                cycle_time: 0.0955,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.0275,
                silenced_stand_k: None,
                duck_k: 0.0275,
                move_k: 0.07,
                air_k: 0.4,
                move_base: 0.04,
                air_base: 0.04,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 1.0,
                    lateral_base: 0.375,
                    up_modifier: 0.175,
                    lateral_modifier: 0.0375,
                    up_max: 5.75,
                    lateral_max: 1.75,
                    direction_change: 8,
                },
                kick_duck: KickParams {
                    up_base: 0.9,
                    lateral_base: 0.35,
                    up_modifier: 0.15,
                    lateral_modifier: 0.025,
                    up_max: 5.5,
                    lateral_max: 1.5,
                    direction_change: 9,
                },
                kick_move: KickParams {
                    up_base: 1.5,
                    lateral_base: 0.45,
                    up_modifier: 0.225,
                    lateral_modifier: 0.05,
                    up_max: 6.5,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 2.0,
                    lateral_base: 1.0,
                    up_modifier: 0.5,
                    lateral_modifier: 0.35,
                    up_max: 9.0,
                    lateral_max: 6.0,
                    direction_change: 5,
                },
            },
        },
        M4A1 => WeaponSpec {
            event_name: "events/m4a1.sc",
            max_clip: 30,
            reload_time: 3.05,
            reload_anim: 4,
            max_speed: 230.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 220,
                acc_base: 0.3,
                acc_cap: 1.0,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.2,
                kick_air_first: false,
                cycle_time: 0.0875,
                zoom_cycle_time: None,
                silencer_bit: Some(WPNSTATE_M4A1_SILENCED),
                burst_bit: None,
                stand_k: 0.02,
                silenced_stand_k: Some(0.025),
                duck_k: 0.02,
                move_k: 0.07,
                air_k: 0.4,
                move_base: 0.035,
                air_base: 0.035,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.65,
                    lateral_base: 0.35,
                    up_modifier: 0.25,
                    lateral_modifier: 0.015,
                    up_max: 3.5,
                    lateral_max: 2.25,
                    direction_change: 7,
                },
                kick_duck: KickParams {
                    up_base: 0.6,
                    lateral_base: 0.3,
                    up_modifier: 0.2,
                    lateral_modifier: 0.0125,
                    up_max: 3.25,
                    lateral_max: 2.0,
                    direction_change: 7,
                },
                kick_move: KickParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.28,
                    lateral_modifier: 0.045,
                    up_max: 3.75,
                    lateral_max: 3.0,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 1.2,
                    lateral_base: 0.5,
                    up_modifier: 0.23,
                    lateral_modifier: 0.15,
                    up_max: 5.5,
                    lateral_max: 3.5,
                    direction_change: 6,
                },
            },
        },
        AUG => WeaponSpec {
            event_name: "events/aug.sc",
            max_clip: 30,
            reload_time: 3.3,
            reload_anim: 1,
            max_speed: 240.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 215,
                acc_base: 0.3,
                acc_cap: 1.0,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.0,
                kick_air_first: false,
                cycle_time: 0.0825,
                zoom_cycle_time: Some(0.135),
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.02,
                silenced_stand_k: None,
                duck_k: 0.02,
                move_k: 0.07,
                air_k: 0.4,
                move_base: 0.035,
                air_base: 0.035,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.625,
                    lateral_base: 0.375,
                    up_modifier: 0.25,
                    lateral_modifier: 0.0125,
                    up_max: 3.5,
                    lateral_max: 2.25,
                    direction_change: 8,
                },
                kick_duck: KickParams {
                    up_base: 0.575,
                    lateral_base: 0.325,
                    up_modifier: 0.2,
                    lateral_modifier: 0.011,
                    up_max: 3.25,
                    lateral_max: 2.0,
                    direction_change: 8,
                },
                kick_move: KickParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.275,
                    lateral_modifier: 0.05,
                    up_max: 4.0,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 1.25,
                    lateral_base: 0.45,
                    up_modifier: 0.22,
                    lateral_modifier: 0.18,
                    up_max: 5.5,
                    lateral_max: 4.0,
                    direction_change: 5,
                },
            },
        },
        SG552 => WeaponSpec {
            event_name: "events/sg552.sc",
            max_clip: 30,
            reload_time: 3.0,
            reload_anim: 1,
            max_speed: 235.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 220,
                acc_base: 0.3,
                acc_cap: 1.0,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.2,
                kick_air_first: false,
                cycle_time: 0.0825,
                zoom_cycle_time: Some(0.135),
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.02,
                silenced_stand_k: None,
                duck_k: 0.02,
                move_k: 0.075,
                air_k: 0.45,
                move_base: 0.035,
                air_base: 0.035,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.625,
                    lateral_base: 0.375,
                    up_modifier: 0.25,
                    lateral_modifier: 0.0125,
                    up_max: 4.0,
                    lateral_max: 2.25,
                    direction_change: 9,
                },
                kick_duck: KickParams {
                    up_base: 0.6,
                    lateral_base: 0.35,
                    up_modifier: 0.2,
                    lateral_modifier: 0.0125,
                    up_max: 3.7,
                    lateral_max: 2.0,
                    direction_change: 10,
                },
                kick_move: KickParams {
                    up_base: 1.0,
                    lateral_base: 0.45,
                    up_modifier: 0.28,
                    lateral_modifier: 0.04,
                    up_max: 4.25,
                    lateral_max: 2.5,
                    direction_change: 7,
                },
                kick_air: KickParams {
                    up_base: 1.25,
                    lateral_base: 0.45,
                    up_modifier: 0.22,
                    lateral_modifier: 0.18,
                    up_max: 6.0,
                    lateral_max: 4.0,
                    direction_change: 5,
                },
            },
        },
        M249 => WeaponSpec {
            event_name: "events/m249.sc",
            max_clip: 100,
            reload_time: 4.7,
            reload_anim: 3,
            max_speed: 220.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Automatic {
                accuracy_divisor: 175,
                acc_base: 0.4,
                acc_cap: 0.9,
                acc_formula: AccFormula::CubedInt,
                deploy_accuracy: 0.2,
                reload_accuracy: 0.2,
                kick_air_first: true,
                cycle_time: 0.1,
                zoom_cycle_time: None,
                silencer_bit: None,
                burst_bit: None,
                stand_k: 0.03,
                silenced_stand_k: None,
                duck_k: 0.03,
                move_k: 0.095,
                air_k: 0.5,
                move_base: 0.045,
                air_base: 0.045,
                move_speed_thresh: 140.0,
                punch_scale: 100.0,
                kick_stand: KickParams {
                    up_base: 0.8,
                    lateral_base: 0.35,
                    up_modifier: 0.3,
                    lateral_modifier: 0.03,
                    up_max: 3.75,
                    lateral_max: 3.0,
                    direction_change: 9,
                },
                kick_duck: KickParams {
                    up_base: 0.75,
                    lateral_base: 0.325,
                    up_modifier: 0.25,
                    lateral_modifier: 0.025,
                    up_max: 3.5,
                    lateral_max: 2.5,
                    direction_change: 9,
                },
                kick_move: KickParams {
                    up_base: 1.1,
                    lateral_base: 0.5,
                    up_modifier: 0.3,
                    lateral_modifier: 0.06,
                    up_max: 4.0,
                    lateral_max: 3.0,
                    direction_change: 8,
                },
                kick_air: KickParams {
                    up_base: 1.8,
                    lateral_base: 0.65,
                    up_modifier: 0.45,
                    lateral_modifier: 0.125,
                    up_max: 5.0,
                    lateral_max: 3.5,
                    direction_change: 8,
                },
            },
        },
        SCOUT => WeaponSpec {
            event_name: "events/scout.sc",
            max_clip: 10,
            reload_time: 2.0,
            reload_anim: 3,
            max_speed: 260.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Sniper {
                cycle_time: 1.25,
                two_step_zoom_second: 15.0,
                zoom_max_speed: 220.0,
                deploy_accuracy: 0.2,
            },
        },
        AWP => WeaponSpec {
            event_name: "events/awp.sc",
            max_clip: 10,
            reload_time: 2.5,
            reload_anim: 4,
            max_speed: 210.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Sniper {
                cycle_time: 1.45,
                two_step_zoom_second: 10.0,
                zoom_max_speed: 150.0,
                deploy_accuracy: 0.2,
            },
        },
        G3SG1 => WeaponSpec {
            event_name: "events/g3sg1.sc",
            max_clip: 20,
            reload_time: 3.5,
            reload_anim: 3,
            max_speed: 210.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Sniper {
                cycle_time: 0.25,
                two_step_zoom_second: 15.0,
                zoom_max_speed: 150.0,
                deploy_accuracy: 0.2,
            },
        },
        SG550 => WeaponSpec {
            event_name: "events/sg550.sc",
            max_clip: 30,
            reload_time: 3.35,
            reload_anim: 3,
            max_speed: 210.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::Sniper {
                cycle_time: 0.25,
                two_step_zoom_second: 15.0,
                zoom_max_speed: 150.0,
                deploy_accuracy: 0.0,
            },
        },
        KNIFE => WeaponSpec {
            event_name: "events/knife.sc",
            max_clip: -1,
            reload_time: 0.0,
            reload_anim: 0,
            max_speed: 250.0,
            allows_shield: true,
            is_pistol: false,
            kind: WeaponKind::Knife,
        },
        HEGRENADE | FLASHBANG | SMOKEGRENADE => WeaponSpec {
            event_name: "",
            max_clip: -1,
            reload_time: 0.0,
            reload_anim: 0,
            max_speed: 250.0,
            allows_shield: true,
            is_pistol: false,
            kind: WeaponKind::Grenade,
        },
        C4 => WeaponSpec {
            event_name: "",
            max_clip: -1,
            reload_time: 0.0,
            reload_anim: 0,
            max_speed: 250.0,
            allows_shield: false,
            is_pistol: false,
            kind: WeaponKind::C4,
        },
        _ => return None,
    })
}

/// Returns the GoldSrc viewmodel deploy sequence index (`*_DRAW`) for `wid`,
/// matching ReGameDLL_CS `wpn_shared/wpn_*.cpp` (read 2026-11-25).
pub fn deploy_anim_for_weapon(wid: i32, weapon_state: i32) -> i32 {
    deploy_anim_for_weapon_ex(wid, weapon_state, false)
}

/// Shield-aware GoldSrc viewmodel deploy sequence index (`*_DRAW` / `v_shield_*.mdl`).
pub fn deploy_anim_for_weapon_ex(wid: i32, weapon_state: i32, holding_shield: bool) -> i32 {
    use weapon_id::*;
    if holding_shield {
        match wid {
            P228 | GLOCK18 | USP | DEAGLE | FIVESEVEN => return 5,
            KNIFE | HEGRENADE | FLASHBANG | SMOKEGRENADE => return 3,
            _ => {}
        }
    }
    match wid {
        C4 => 1,
        MAC10 | TMP | MP5N | UMP45 | P90 | GALIL | FAMAS | AK47 | AUG | SG552 => 2,
        KNIFE | HEGRENADE | FLASHBANG | SMOKEGRENADE => 3,
        M249 | SCOUT | G3SG1 | SG550 => 4,
        DEAGLE | FIVESEVEN | AWP => 5,
        M4A1 => {
            if weapon_state & WPNSTATE_M4A1_SILENCED != 0 {
                5
            } else {
                12
            }
        }
        P228 | M3 | XM1014 => 6,
        USP => {
            if weapon_state & WPNSTATE_USP_SILENCED != 0 {
                6
            } else {
                14
            }
        }
        GLOCK18 => 8,
        ELITE => 15,
        _ => 0,
    }
}

/// Returns the authentic GoldSrc idle sequence index for `wid`, preserving M4A1/USP silencer
/// state (`0` vs `7`/`8`) and Tactical Shield drawn stance (`shield_idle`).
pub fn idle_anim_for_weapon(wid: i32, weapon_state: i32, holding_shield: bool) -> i32 {
    use weapon_id::*;
    if holding_shield {
        let drawn = weapon_state & WPNSTATE_SHIELD_DRAWN != 0;
        return match wid {
            P228 | GLOCK18 | USP | DEAGLE | FIVESEVEN if drawn => 6,
            KNIFE | HEGRENADE | FLASHBANG | SMOKEGRENADE if drawn => 4,
            _ => 0,
        };
    }
    match wid {
        M4A1 => {
            if weapon_state & WPNSTATE_M4A1_SILENCED != 0 {
                0
            } else {
                7
            }
        }
        USP => {
            if weapon_state & WPNSTATE_USP_SILENCED != 0 {
                0
            } else {
                8
            }
        }
        _ => 0,
    }
}

/// Returns the authentic GoldSrc reload sequence index for `wid`, preserving M4A1/USP silencer
/// state (`4`/`11`, `5`/`13`) and Tactical Shield pistol reload (`4`).
pub fn reload_anim_for_weapon(wid: i32, weapon_state: i32, holding_shield: bool) -> i32 {
    use weapon_id::*;
    if holding_shield && matches!(wid, P228 | GLOCK18 | USP | DEAGLE | FIVESEVEN) {
        return 4;
    }
    match wid {
        M4A1 => {
            if weapon_state & WPNSTATE_M4A1_SILENCED != 0 {
                4
            } else {
                11
            }
        }
        USP => {
            if weapon_state & WPNSTATE_USP_SILENCED != 0 {
                5
            } else {
                13
            }
        }
        _ => weapon_spec(wid).map_or(0, |s| s.reload_anim),
    }
}

/// Returns the ReGameDLL_CS deploy lock duration (`m_flNextAttack`): `1.45` for AWP,
/// `1.25` for Scout, and `0.75` for `CBasePlayerWeapon::DefaultDeploy`.
pub fn deploy_delay_for_weapon(wid: i32) -> f32 {
    match wid {
        weapon_id::AWP => 1.45,
        weapon_id::SCOUT => 1.25,
        _ => 0.75,
    }
}

/// Helper matching GoldSrc `EV_WeaponAnimation(seq, body)`: always updates predicted
/// `state.weapon.weaponanim` (so replays reconcile cleanly), and pushes a [`PredictedViewAnim`]
/// strictly when `emit_fx` (`runfuncs && cl_lw`) is true.
fn emit_view_anim(
    state: &mut LocalState,
    seq: i32,
    body: i32,
    emit_fx: bool,
    out_view_anims: &mut Vec<PredictedViewAnim>,
) {
    state.weapon.weaponanim = seq;
    if emit_fx {
        out_view_anims.push(PredictedViewAnim { seq, body });
    }
}

/// Applies ReGameDLL_CS `DefaultDeploy` + weapon-specific `Deploy` state on weapon switch:
/// immediately cancels zoom FOV, clears `resume_zoom` and pending reloads/bursts, updates
/// `weaponanim` to the new weapon's deploy sequence, sets `time_weapon_idle = 1.5` so
/// `WeaponIdle` never cuts off `draw` early, and enforces `m_flNextAttack`
/// (`0.75` default, `1.25` Scout, `1.45` AWP).
pub fn apply_weapon_deploy(
    state: &mut LocalState,
    extras: &mut BTreeMap<i32, PredictWeaponExtras>,
    new_wid: i32,
    reset_timers: bool,
) {
    let mut ignored = Vec::new();
    apply_weapon_deploy_ex(state, extras, new_wid, reset_timers, false, &mut ignored);
}

/// Variant of [`apply_weapon_deploy`] that also emits a [`PredictedViewAnim`] when `emit_fx` is true.
pub fn apply_weapon_deploy_ex(
    state: &mut LocalState,
    extras: &mut BTreeMap<i32, PredictWeaponExtras>,
    new_wid: i32,
    reset_timers: bool,
    emit_fx: bool,
    out_view_anims: &mut Vec<PredictedViewAnim>,
) {
    let Some(spec) = weapon_spec(new_wid) else {
        return;
    };
    state.weapon.weapon_id = new_wid;
    state.weapon.fov = DEFAULT_FOV;
    for ex in extras.values_mut() {
        ex.resume_zoom = false;
        ex.last_zoom = DEFAULT_FOV;
        ex.burst_shots_fired = 0;
        ex.burst_timer = 0.0;
        ex.grenade_start_throw = false;
        ex.grenade_released = false;
        ex.c4_arming = false;
        ex.c4_arm_elapsed = 0.0;
        ex.c4_drop_anim_sent = false;
    }
    extras.insert(new_wid, PredictWeaponExtras::for_weapon(new_wid));
    for w in state.weapon.weapons.values_mut() {
        w.m_f_in_reload = 0;
        w.m_f_in_special_reload = 0;
        w.m_i_weapon_state &= !WPNSTATE_SHIELD_DRAWN;
    }
    let Ok(wid_u8) = u8::try_from(new_wid) else {
        return;
    };
    let holding_shield = state.iuser[2] & PLAYER_HOLDING_SHIELD != 0;
    let w = state.weapon.weapons.entry(wid_u8).or_default();
    if w.m_i_id == 0 {
        w.m_i_id = new_wid;
    }
    if holding_shield && new_wid == weapon_id::USP {
        w.m_i_weapon_state &= !WPNSTATE_USP_SILENCED;
    }
    let weapon_state = w.m_i_weapon_state;
    let draw_seq = deploy_anim_for_weapon_ex(new_wid, weapon_state, holding_shield);
    // `CBasePlayerWeapon::DefaultDeploy`: keep `time_weapon_idle = 1.5` so `WeaponIdle` never
    // cuts off the draw sequence prematurely.
    w.m_fl_time_weapon_idle = 1.5;
    let deploy_delay = deploy_delay_for_weapon(new_wid);
    if reset_timers || state.weapon.next_attack <= 0.0 {
        state.weapon.next_attack = deploy_delay;
    }
    if matches!(new_wid, weapon_id::AWP | weapon_id::SCOUT)
        && (reset_timers || w.m_fl_next_primary_attack <= 0.0)
    {
        w.m_fl_next_primary_attack = deploy_delay;
        w.m_fl_next_secondary_attack = 1.0;
    }
    emit_view_anim(state, draw_seq, 0, emit_fx, out_view_anims);
    let freeze_locked = (state.iuser[2] & PLAYER_FREEZE_TIME_OVER != 0)
        || (state.maxspeed > 0.0 && state.maxspeed <= 1.5);
    if !freeze_locked {
        state.maxspeed = spec.max_speed;
    }
}

/// Runs one client-predicted weapon step (`cl_lw`) on `state` for `cmd` at `random_seed`.
/// Must run after `pm_move` and before `WeaponState::post_run_cmd(cmd.msec)` so timer checks
/// match ReGameDLL_CS `PlayerPostThink -> ItemPostFrame -> decay_timers`.
#[allow(clippy::too_many_arguments)]
pub fn predict_weapon_step(
    state: &mut LocalState,
    extras: &mut BTreeMap<i32, PredictWeaponExtras>,
    cmd: &GoldSrcUserCmd,
    old_buttons: u16,
    random_seed: u32,
    on_ground: bool,
    ducking: bool,
    runfuncs: bool,
    cl_lw: bool,
    out_events: &mut Vec<PredictedWeaponEvent>,
    out_sounds: &mut Vec<PredictedSound>,
) {
    let mut ignored = Vec::new();
    predict_weapon_step_ex(
        state,
        extras,
        cmd,
        old_buttons,
        random_seed,
        on_ground,
        ducking,
        runfuncs,
        cl_lw,
        out_events,
        out_sounds,
        &mut ignored,
    );
}

/// Full client-predicted weapon step (`cl_lw`) that also records predicted viewmodel animations
/// (`EV_WeaponAnimation`) into `out_view_anims` strictly on first-time prediction (`runfuncs && cl_lw`).
#[allow(clippy::too_many_arguments)]
pub fn predict_weapon_step_ex(
    state: &mut LocalState,
    extras: &mut BTreeMap<i32, PredictWeaponExtras>,
    cmd: &GoldSrcUserCmd,
    old_buttons: u16,
    random_seed: u32,
    on_ground: bool,
    ducking: bool,
    runfuncs: bool,
    cl_lw: bool,
    out_events: &mut Vec<PredictedWeaponEvent>,
    out_sounds: &mut Vec<PredictedSound>,
    out_view_anims: &mut Vec<PredictedViewAnim>,
) {
    predict_weapon_step_inner(
        state,
        extras,
        cmd,
        old_buttons,
        random_seed,
        on_ground,
        ducking,
        runfuncs,
        cl_lw,
        out_events,
        out_sounds,
        out_view_anims,
    );
    sync_weapon_data_from_extras(state, extras);
}

#[allow(clippy::too_many_arguments)]
fn predict_weapon_step_inner(
    state: &mut LocalState,
    extras: &mut BTreeMap<i32, PredictWeaponExtras>,
    cmd: &GoldSrcUserCmd,
    old_buttons: u16,
    random_seed: u32,
    on_ground: bool,
    ducking: bool,
    runfuncs: bool,
    cl_lw: bool,
    out_events: &mut Vec<PredictedWeaponEvent>,
    out_sounds: &mut Vec<PredictedSound>,
    out_view_anims: &mut Vec<PredictedViewAnim>,
) {
    let emit_fx = runfuncs && cl_lw;
    if cmd.weaponselect > 0 {
        let sel = i32::from(cmd.weaponselect);
        if sel != state.weapon.weapon_id && weapon_spec(sel).is_some() {
            apply_weapon_deploy_ex(state, extras, sel, true, emit_fx, out_view_anims);
        }
    } else if state.prev_weapon_id != 0 && state.prev_weapon_id != state.weapon.weapon_id {
        let cur = state.weapon.weapon_id;
        apply_weapon_deploy_ex(state, extras, cur, false, emit_fx, out_view_anims);
    }

    let wid = state.weapon.weapon_id;
    state.prev_weapon_id = wid;
    let Some(spec) = weapon_spec(wid) else {
        return;
    };
    let wid_u8 = match u8::try_from(wid) {
        Ok(v) => v,
        Err(_) => return,
    };

    let holding_shield = state.iuser[2] & PLAYER_HOLDING_SHIELD != 0;
    let in_bomb_zone = state.iuser[2] & PLAYER_IN_BOMB_ZONE != 0;
    let c4_arming = wid == weapon_id::C4 && extras.get(&wid).is_some_and(|e| e.c4_arming);
    // Valve CS 1.6 quirk (`cs-game/src/player.rs:3179`): PLAYER_FREEZE_TIME_OVER is SET during freeze time.
    // Do not treat C4 plant's intentional `maxspeed = 1.0` freeze as round freeze-time!
    let freeze_locked = (state.iuser[2] & PLAYER_FREEZE_TIME_OVER != 0)
        || (!c4_arming && state.maxspeed > 0.0 && state.maxspeed <= 1.5);
    let can_shoot = !freeze_locked
        && (state.iuser[2] & (PLAYER_CAN_SHOOT | PLAYER_FREEZE_TIME_OVER) == 0
            || state.iuser[2] & PLAYER_CAN_SHOOT != 0);
    let dt = f32::from(cmd.msec) / 1000.0;
    let pressed_attack = cmd.buttons & IN_ATTACK != 0;
    let pressed_attack2 = cmd.buttons & IN_ATTACK2 != 0;
    let pressed_reload = cmd.buttons & IN_RELOAD != 0;
    let attack_edge = pressed_attack && (old_buttons & IN_ATTACK == 0);
    let attack2_edge = pressed_attack2 && (old_buttons & IN_ATTACK2 == 0);

    let extra = extras
        .entry(wid)
        .or_insert_with(|| PredictWeaponExtras::for_weapon(wid));
    if extra.has_fired {
        extra.time_since_fire += dt;
    }
    if extra.shots_fired > 0 {
        extra.decrease_shots_timer = (extra.decrease_shots_timer - dt).max(-1.0);
    }
    if extra.c4_arming {
        extra.c4_arm_elapsed += dt;
        state.maxspeed = 1.0;
    }
    // Reserve ammo of the weapon in hand: `clientdata.vuser4.y` (`.x` is the ammo type).
    let reserve = state.vuser[3].y as i32;
    let w = state.weapon.weapons.entry(wid_u8).or_default();
    if w.m_i_id == 0 {
        w.m_i_id = wid;
    }

    // Resume sniper zoom after bolt/fire cooldown finishes.
    if extra.resume_zoom && state.weapon.next_attack <= 0.0 && w.m_fl_next_primary_attack <= 0.0 {
        state.weapon.fov = extra.last_zoom;
        if !freeze_locked && let WeaponKind::Sniper { zoom_max_speed, .. } = spec.kind {
            state.maxspeed = if extra.last_zoom < DEFAULT_FOV {
                zoom_max_speed
            } else {
                spec.max_speed
            };
        }
        extra.resume_zoom = false;
    }

    // FireRemaining (Glock18 / FAMAS 3-round burst shots 2 & 3).
    if extra.burst_shots_fired > 0 {
        extra.burst_timer -= dt;
        while extra.burst_shots_fired > 0 && extra.burst_timer <= 0.0 {
            if w.m_i_clip <= 0 {
                extra.burst_shots_fired = 0;
                extra.burst_timer = 0.0;
                break;
            }
            w.m_i_clip -= 1;
            let spread = if wid == weapon_id::GLOCK18 {
                0.05_f32
            } else {
                extra.burst_spread
            };
            let (dx, dy) = fire_bullets3_spread_offset(spread, random_seed);
            if emit_fx {
                let pre_punch = state.punchangle;
                let punch_scale = if wid == weapon_id::GLOCK18 {
                    100.0_f32
                } else {
                    10_000_000.0_f32
                };
                out_events.push(PredictedWeaponEvent {
                    event_name: spec.event_name,
                    args: EventArgs {
                        origin: state.origin,
                        angles: cmd.viewangles + pre_punch,
                        ducking: i32::from(ducking),
                        fparam1: dx,
                        fparam2: dy,
                        iparam1: (pre_punch.x * punch_scale) as i32,
                        iparam2: (pre_punch.y * punch_scale) as i32,
                        bparam1: i32::from(wid == weapon_id::GLOCK18 && w.m_i_clip == 0),
                        bparam2: 0,
                        ..Default::default()
                    },
                });
            }
            extra.burst_shots_fired += 1;
            if extra.burst_shots_fired >= 3 {
                extra.burst_shots_fired = 0;
                extra.burst_timer = 0.0;
            } else {
                extra.burst_timer += 0.1;
            }
        }
    }

    // Complete pending magazine reload when next_attack reaches <= 0.
    if w.m_f_in_reload != 0 && state.weapon.next_attack <= 0.0 && spec.max_clip > 0 {
        // `ItemPostFrame`: `j = min(iMaxClip - m_iClip, m_rgAmmo[primary])`.
        let j = (spec.max_clip - w.m_i_clip).min(reserve).max(0);
        w.m_i_clip += j;
        state.vuser[3].y = (state.vuser[3].y - j as f32).max(0.0);
        w.m_f_in_reload = 0;
        extra.accuracy = spec.reload_accuracy();
        extra.shots_fired = 0;
        extra.delay_fire = false;
    }

    // Shield bearer pressing IN_ATTACK2 cuts reload short (`player.cpp:7435`).
    if holding_shield && w.m_f_in_reload != 0 && pressed_attack2 {
        state.weapon.next_attack = 0.0;
        w.m_f_in_reload = 0;
    }

    if state.weapon.next_attack > 0.0 {
        return;
    }

    // Secondary attack (shield toggle, zoom, silencer, burst, knife stab).
    if pressed_attack2 && w.m_fl_next_secondary_attack <= 0.0 {
        if holding_shield
            && spec.allows_shield
            && !(matches!(spec.kind, WeaponKind::Grenade) && extra.grenade_start_throw)
        {
            let now_drawn = if w.m_i_weapon_state & WPNSTATE_SHIELD_DRAWN != 0 {
                w.m_i_weapon_state &= !WPNSTATE_SHIELD_DRAWN;
                if !freeze_locked {
                    state.maxspeed = spec.max_speed;
                }
                false
            } else {
                w.m_i_weapon_state |= WPNSTATE_SHIELD_DRAWN;
                if !freeze_locked {
                    state.maxspeed = SHIELD_DRAWN_MAX_SPEED;
                }
                true
            };
            // `v_shield_<pistol>.mdl`: 7=shield_up, 8=shield_down; knife/grenades: 5=up, 6=down.
            let seq = if spec.is_pistol {
                if now_drawn { 7 } else { 8 }
            } else if now_drawn {
                5
            } else {
                6
            };
            w.m_fl_next_primary_attack = 0.4;
            w.m_fl_next_secondary_attack = 0.4;
            w.m_fl_time_weapon_idle = 0.6;
            emit_view_anim(state, seq, 0, emit_fx, out_view_anims);
            return;
        }
        match spec.kind {
            WeaponKind::Sniper {
                two_step_zoom_second,
                zoom_max_speed,
                ..
            } => {
                if attack2_edge || w.m_fl_next_secondary_attack <= 0.0 {
                    let cur = state.weapon.fov;
                    let next_fov = if (cur - DEFAULT_FOV).abs() < 0.5 || cur <= 0.0 {
                        40.0
                    } else if (cur - 40.0).abs() < 0.5 {
                        two_step_zoom_second
                    } else {
                        DEFAULT_FOV
                    };
                    state.weapon.fov = next_fov;
                    if !freeze_locked {
                        state.maxspeed = if next_fov < DEFAULT_FOV {
                            zoom_max_speed
                        } else {
                            spec.max_speed
                        };
                    }
                    w.m_fl_next_secondary_attack = 0.3;
                    if emit_fx {
                        out_sounds.push(PredictedSound {
                            channel: 3,
                            sample: "weapons/zoom.wav".to_string(),
                            volume: 0.2,
                            attenuation: 2.4,
                            flags: 0,
                            pitch: 100,
                        });
                    }
                    return;
                }
            }
            WeaponKind::Automatic {
                zoom_cycle_time: Some(_),
                ..
            } => {
                let next_fov =
                    if (state.weapon.fov - DEFAULT_FOV).abs() < 0.5 || state.weapon.fov <= 0.0 {
                        55.0
                    } else {
                        DEFAULT_FOV
                    };
                state.weapon.fov = next_fov;
                // `CSG552::GetMaxSpeed`: 200 while scoped, 235 unscoped (`AUG` keeps 240).
                if !freeze_locked && wid == weapon_id::SG552 {
                    state.maxspeed = if next_fov < DEFAULT_FOV {
                        200.0
                    } else {
                        spec.max_speed
                    };
                }
                w.m_fl_next_secondary_attack = 0.3;
                return;
            }
            WeaponKind::Automatic {
                silencer_bit: Some(bit),
                ..
            }
            | WeaponKind::Pistol {
                silencer_bit: Some(bit),
                ..
            } => {
                w.m_i_weapon_state ^= bit;
                let now_silenced = w.m_i_weapon_state & bit != 0;
                let seq = match wid {
                    weapon_id::M4A1 => {
                        if now_silenced {
                            6
                        } else {
                            13
                        }
                    }
                    weapon_id::USP => {
                        if now_silenced {
                            7
                        } else {
                            15
                        }
                    }
                    _ => state.weapon.weaponanim,
                };
                let sil_delay = if wid == weapon_id::USP { 3.0 } else { 2.0 };
                w.m_fl_next_secondary_attack = sil_delay;
                w.m_fl_next_primary_attack = sil_delay;
                w.m_fl_time_weapon_idle = sil_delay;
                emit_view_anim(state, seq, 0, emit_fx, out_view_anims);
                return;
            }
            WeaponKind::Automatic {
                burst_bit: Some(bit),
                ..
            }
            | WeaponKind::Pistol {
                burst_bit: Some(bit),
                ..
            } => {
                w.m_i_weapon_state ^= bit;
                w.m_fl_next_secondary_attack = 0.3;
                return;
            }
            WeaponKind::Knife => {
                // `v_knife.mdl`: seq 5 = `stab_miss` (server overrides to 4 = `stab` on hit);
                // `CKnife::Stab` miss waits 1.0s on both primary and secondary timers.
                let stab_seq = 5;
                // `CKnife::Stab` leaves `m_flTimeWeaponIdle` alone (vanilla).
                w.m_fl_next_primary_attack = 1.0;
                w.m_fl_next_secondary_attack = 1.0;
                emit_view_anim(state, stab_seq, 0, emit_fx, out_view_anims);
                if emit_fx {
                    out_events.push(PredictedWeaponEvent {
                        event_name: spec.event_name,
                        args: EventArgs {
                            origin: state.origin,
                            angles: cmd.viewangles,
                            ducking: i32::from(ducking),
                            iparam1: stab_seq,
                            bparam1: 1,
                            ..Default::default()
                        },
                    });
                }
                return;
            }
            _ => {}
        }
    }

    let shield_drawn = w.m_i_weapon_state & WPNSTATE_SHIELD_DRAWN != 0;

    // `ItemPostFrame`: a `NOFIREUNDERWATER` weapon only clicks when fully submerged.
    if can_shoot
        && pressed_attack
        && !shield_drawn
        && w.m_fl_next_primary_attack <= 0.0
        && state.waterlevel == 3
        && no_fire_underwater(wid)
    {
        w.m_fl_next_primary_attack = 0.15;
        if emit_fx && extra.play_empty_sound {
            out_sounds.push(dryfire_sound(false));
            if matches!(spec.kind, WeaponKind::Shotgun { .. }) {
                // `CM3/CXM1014::PlayEmptySound` clear the flag after the click.
                extra.play_empty_sound = false;
            }
        }
        return;
    }

    // Primary attack.
    if can_shoot && pressed_attack && !shield_drawn && w.m_fl_next_primary_attack <= 0.0 {
        match spec.kind {
            WeaponKind::Grenade => {
                // `PrimaryAttack` pulls the pin (`seq 1 = pullpin`, 0.5s windup before release).
                if !extra.grenade_start_throw {
                    extra.grenade_start_throw = true;
                    extra.grenade_released = false;
                    w.m_fl_time_weapon_idle = 0.5;
                    emit_view_anim(state, 1, 0, emit_fx, out_view_anims);
                }
                return;
            }
            WeaponKind::C4 => {
                // `CC4::PrimaryAttack` (`wpn_c4.cpp`): requires bomb zone + on_ground, freezes
                // `maxspeed = 1.0`, plays `pressbutton (3)` at start and `drop (2)` at 0.75s left.
                if !extra.c4_arming {
                    if in_bomb_zone && on_ground {
                        extra.c4_arming = true;
                        extra.c4_arm_elapsed = 0.0;
                        extra.c4_drop_anim_sent = false;
                        state.maxspeed = 1.0;
                        w.m_fl_next_primary_attack = 0.3;
                        w.m_fl_time_weapon_idle = 10.0;
                        emit_view_anim(state, 3, 0, emit_fx, out_view_anims);
                    } else {
                        w.m_fl_next_primary_attack = 1.0;
                    }
                } else if in_bomb_zone && on_ground {
                    state.maxspeed = 1.0;
                    w.m_fl_next_primary_attack = 0.3;
                    w.m_fl_time_weapon_idle = 10.0;
                    if extra.c4_arm_elapsed >= 3.0 {
                        extra.c4_arming = false;
                        extra.c4_drop_anim_sent = false;
                        if !freeze_locked {
                            state.maxspeed = spec.max_speed;
                        }
                    } else if extra.c4_arm_elapsed >= 2.25 && !extra.c4_drop_anim_sent {
                        extra.c4_drop_anim_sent = true;
                        emit_view_anim(state, 2, 0, emit_fx, out_view_anims);
                    }
                } else {
                    extra.c4_arming = false;
                    let cancel_seq = if extra.c4_drop_anim_sent { 1 } else { 0 };
                    extra.c4_drop_anim_sent = false;
                    if !freeze_locked {
                        state.maxspeed = spec.max_speed;
                    }
                    w.m_fl_next_primary_attack = 1.5;
                    emit_view_anim(state, cancel_seq, 0, emit_fx, out_view_anims);
                }
                return;
            }
            WeaponKind::Knife => {
                // `v_knife.mdl`: alternates 6 (`midslash1`) / 7 (`midslash2`), miss 0.35s / 0.5s.
                // `v_shield_knife.mdl`: `KNIFE_SHIELD_ATTACKHIT (2)`, 1.0s / 1.2s (`knife.rs:270-272`).
                let (slash_seq, next_primary, next_secondary) = if holding_shield {
                    (2, 1.0, 1.2)
                } else {
                    let seq = if extra.swing % 2 == 0 { 6 } else { 7 };
                    (seq, 0.35, 0.5)
                };
                extra.swing = extra.swing.wrapping_add(1);
                w.m_fl_next_primary_attack = next_primary;
                w.m_fl_next_secondary_attack = next_secondary;
                w.m_fl_time_weapon_idle = 2.0;
                emit_view_anim(state, slash_seq, 0, emit_fx, out_view_anims);
                if emit_fx {
                    out_events.push(PredictedWeaponEvent {
                        event_name: spec.event_name,
                        args: EventArgs {
                            origin: state.origin,
                            angles: cmd.viewangles,
                            ducking: i32::from(ducking),
                            iparam1: slash_seq,
                            ..Default::default()
                        },
                    });
                }
                return;
            }
            WeaponKind::Shotgun {
                reload_step_anim,
                cycle_time,
            } => {
                if w.m_i_clip <= 0 {
                    // `shotguns.rs:empty_primary`: start special reload on empty `+attack`, play
                    // dryfire click once, and wait 1.0s before next empty primary attempt.
                    w.m_fl_next_primary_attack = 1.0;
                    if w.m_f_in_special_reload == 0 && reserve > 0 {
                        w.m_f_in_special_reload = 1;
                        state.weapon.next_attack = spec.reload_time;
                        w.m_fl_next_secondary_attack = spec.reload_time;
                        w.m_fl_time_weapon_idle = spec.reload_time;
                        emit_view_anim(state, reload_step_anim, 0, emit_fx, out_view_anims);
                    }
                    if emit_fx && attack_edge && extra.play_empty_sound {
                        out_sounds.push(dryfire_sound(false));
                        extra.play_empty_sound = false;
                    }
                    return;
                }
                // Immediately abort any in-progress shotgun shell reload and fire!
                w.m_f_in_special_reload = 0;
                w.m_i_clip -= 1;
                w.m_fl_next_primary_attack = cycle_time;
                w.m_fl_next_secondary_attack = cycle_time;
                w.m_fl_time_weapon_idle = if w.m_i_clip != 0 {
                    if wid == weapon_id::M3 { 2.5 } else { 2.25 }
                } else if wid == weapon_id::M3 {
                    0.875
                } else {
                    0.75
                };
                let pre_punch = state.punchangle;
                let (lo, hi) = if wid == weapon_id::M3 {
                    if on_ground { (4, 6) } else { (8, 11) }
                } else if on_ground {
                    (3, 5)
                } else {
                    (7, 10)
                };
                state.punchangle.x -=
                    shared_random_long(random_seed.wrapping_add(1), lo, hi) as f32;
                if emit_fx {
                    // Shotguns have `aim_div == 0.0` in `events.rs`, so pass full `2.0 * pre_punch`.
                    // What the server's own `PLAYBACK_EVENT_FULL` carries: the M3 nothing, the
                    // XM1014 `m_vVecAiming` (never set: zero), `7`, `0` and "clip empty".
                    let xm1014 = wid == weapon_id::XM1014;
                    out_events.push(PredictedWeaponEvent {
                        event_name: spec.event_name,
                        args: EventArgs {
                            origin: state.origin,
                            angles: cmd.viewangles + pre_punch * 2.0,
                            ducking: i32::from(ducking),
                            iparam1: if xm1014 { 7 } else { 0 },
                            bparam1: i32::from(xm1014 && w.m_i_clip == 0),
                            ..Default::default()
                        },
                    });
                }
                return;
            }
            WeaponKind::Pistol {
                range_coeffs,
                alt_range_coeffs,
                cycle_time,
                burst_cycle_time,
                acc_decay_base,
                acc_decay_k,
                acc_high,
                acc_low,
                silencer_bit,
                burst_bit,
                ..
            } => {
                let is_burst = burst_bit.is_some_and(|b| w.m_i_weapon_state & b != 0);
                let is_silenced = silencer_bit.is_some_and(|b| w.m_i_weapon_state & b != 0);
                if !(wid == weapon_id::GLOCK18 && is_burst) {
                    extra.shots_fired += 1;
                    if extra.shots_fired > 1 {
                        return;
                    }
                }
                let time_diff = extra.time_since_fire;
                if extra.has_fired {
                    extra.accuracy -= (acc_decay_base - time_diff) * acc_decay_k;
                    if extra.accuracy > acc_high {
                        extra.accuracy = acc_high;
                    } else if extra.accuracy < acc_low {
                        extra.accuracy = acc_low;
                    }
                }
                extra.has_fired = true;
                extra.time_since_fire = 0.0;
                if w.m_i_clip <= 0 {
                    w.m_fl_next_primary_attack = 0.2;
                    if emit_fx && attack_edge && extra.play_empty_sound {
                        out_sounds.push(dryfire_sound(true));
                    }
                    return;
                }
                let coeffs = if is_silenced || is_burst {
                    alt_range_coeffs.unwrap_or(range_coeffs)
                } else {
                    range_coeffs
                };
                let speed_2d = state.velocity.truncate().length();
                let k = if !on_ground {
                    coeffs[0]
                } else if speed_2d > 0.0 {
                    coeffs[1]
                } else if ducking {
                    coeffs[2]
                } else {
                    coeffs[3]
                };
                let spread = (k * f64::from(1.0_f32 - extra.accuracy)) as f32;
                let eff_cycle = if is_burst {
                    burst_cycle_time.unwrap_or(cycle_time)
                } else {
                    cycle_time
                };
                w.m_fl_next_primary_attack = eff_cycle;
                w.m_fl_next_secondary_attack = eff_cycle;
                w.m_i_clip -= 1;
                w.m_fl_time_weapon_idle = fire_idle_time(wid);

                let (dx, dy) = fire_bullets3_spread_offset(spread, random_seed);
                let mut event_name = spec.event_name;
                if wid == weapon_id::ELITE {
                    if w.m_i_weapon_state & WPNSTATE_ELITE_LEFT != 0 {
                        w.m_i_weapon_state &= !WPNSTATE_ELITE_LEFT;
                        event_name = "events/elite_left.sc";
                    } else {
                        w.m_i_weapon_state |= WPNSTATE_ELITE_LEFT;
                        event_name = "events/elite_right.sc";
                    }
                }
                let clip_empty = i32::from(w.m_i_clip == 0);
                let silenced = i32::from(is_silenced);
                let pre_punch = state.punchangle;
                if emit_fx {
                    let args = if wid == weapon_id::ELITE {
                        // Dual Elites have `aim_div == 0.0` in `events.rs`, so pass full `2.0 * pre_punch`.
                        EventArgs {
                            origin: state.origin,
                            angles: cmd.viewangles + pre_punch * 2.0,
                            ducking: i32::from(ducking),
                            fparam1: time_diff,
                            fparam2: dx,
                            iparam1: (dy * 100.0) as i32,
                            iparam2: w.m_i_clip,
                            bparam1: 0,
                            bparam2: 0,
                            ..Default::default()
                        }
                    } else {
                        // `events.rs` divides `iparam1/2` by `100.0` and adds to `angles`, so
                        // passing `cmd.viewangles + pre_punch` + `pre_punch * 100.0` matches
                        // server `FireBullets3` `v_angle + 2.0 * punchangle` 1:1 (including Glock18!).
                        EventArgs {
                            origin: state.origin,
                            angles: cmd.viewangles + pre_punch,
                            ducking: i32::from(ducking),
                            fparam1: dx,
                            fparam2: dy,
                            iparam1: (pre_punch.x * 100.0) as i32,
                            // `CUSP::USPFire` sends 0 here (the other pistols send punch.y).
                            iparam2: if wid == weapon_id::USP {
                                0
                            } else {
                                (pre_punch.y * 100.0) as i32
                            },
                            bparam1: clip_empty,
                            bparam2: silenced,
                            ..Default::default()
                        }
                    };
                    out_events.push(PredictedWeaponEvent { event_name, args });
                }
                if wid != weapon_id::GLOCK18 {
                    state.punchangle.x -= 2.0;
                } else if is_burst {
                    extra.burst_shots_fired = 1;
                    extra.burst_timer = 0.1;
                    extra.burst_spread = 0.05;
                }
                return;
            }
            WeaponKind::Automatic {
                accuracy_divisor,
                acc_base,
                acc_cap,
                acc_formula,
                kick_air_first,
                cycle_time,
                zoom_cycle_time,
                silencer_bit,
                burst_bit,
                stand_k,
                silenced_stand_k,
                duck_k,
                move_k,
                air_k,
                move_base,
                air_base,
                move_speed_thresh,
                punch_scale,
                kick_stand,
                kick_duck,
                kick_move,
                kick_air,
                ..
            } => {
                let is_silenced = silencer_bit.is_some_and(|b| w.m_i_weapon_state & b != 0);
                let is_burst = burst_bit.is_some_and(|b| w.m_i_weapon_state & b != 0);
                let active_stand_k = if is_silenced {
                    silenced_stand_k.unwrap_or(stand_k)
                } else {
                    stand_k
                };
                let active_duck_k = if is_silenced {
                    silenced_stand_k.unwrap_or(duck_k)
                } else {
                    duck_k
                };
                let speed_2d = state.velocity.truncate().length();
                let acc = f64::from(extra.accuracy);
                let mut spread = if !on_ground {
                    (air_base + air_k * acc) as f32
                } else if speed_2d > move_speed_thresh {
                    (move_base + move_k * acc) as f32
                } else if ducking {
                    (active_duck_k * acc) as f32
                } else {
                    (active_stand_k * acc) as f32
                };
                if wid == weapon_id::FAMAS && !is_burst {
                    spread += 0.01;
                }

                extra.delay_fire = true;
                extra.shots_fired += 1;
                extra.accuracy = match acc_formula {
                    AccFormula::CubedInt => {
                        let s = extra.shots_fired;
                        let cubed = s.wrapping_mul(s).wrapping_mul(s);
                        ((cubed / accuracy_divisor) as f32) + acc_base
                    }
                    AccFormula::SquaredInt => {
                        let s = extra.shots_fired;
                        let squared = s.wrapping_mul(s);
                        ((squared / accuracy_divisor) as f32) + acc_base
                    }
                    AccFormula::Mp5SquaredF64 => {
                        let s = extra.shots_fired;
                        let squared = s.wrapping_mul(s);
                        (f64::from(squared) / 220.1 + f64::from(acc_base)) as f32
                    }
                }
                .min(acc_cap);

                if w.m_i_clip <= 0 {
                    w.m_fl_next_primary_attack = 0.2;
                    if emit_fx && attack_edge && extra.play_empty_sound {
                        out_sounds.push(dryfire_sound(false));
                    }
                    return;
                }

                w.m_i_clip -= 1;
                let effective_cycle = if wid == weapon_id::FAMAS && is_burst {
                    0.55
                } else {
                    match zoom_cycle_time {
                        Some(zc) if state.weapon.fov < DEFAULT_FOV && state.weapon.fov > 0.0 => zc,
                        _ => cycle_time,
                    }
                };
                w.m_fl_next_primary_attack = effective_cycle;
                w.m_fl_next_secondary_attack = effective_cycle;
                w.m_fl_time_weapon_idle = fire_idle_time(wid);

                let (dx, dy) = fire_bullets3_spread_offset(spread, random_seed);
                let silenced = i32::from(is_silenced);
                let pre_punch = state.punchangle;
                if emit_fx {
                    out_events.push(PredictedWeaponEvent {
                        event_name: spec.event_name,
                        args: EventArgs {
                            origin: state.origin,
                            angles: cmd.viewangles + pre_punch,
                            ducking: i32::from(ducking),
                            fparam1: dx,
                            fparam2: dy,
                            iparam1: (pre_punch.x * punch_scale) as i32,
                            iparam2: (pre_punch.y * punch_scale) as i32,
                            bparam1: silenced,
                            bparam2: 0,
                            ..Default::default()
                        },
                    });
                }

                let params = if kick_air_first {
                    if !on_ground {
                        kick_air
                    } else if speed_2d > 0.0 {
                        kick_move
                    } else if ducking {
                        kick_duck
                    } else {
                        kick_stand
                    }
                } else if speed_2d > 0.0 {
                    kick_move
                } else if !on_ground {
                    kick_air
                } else if ducking {
                    kick_duck
                } else {
                    kick_stand
                };
                apply_kick_back(state, extra, params, random_seed);
                if wid == weapon_id::FAMAS && is_burst {
                    extra.burst_shots_fired = 1;
                    extra.burst_timer = 0.05;
                    extra.burst_spread = spread;
                }
                return;
            }
            WeaponKind::Sniper { cycle_time, .. } => {
                let zoomed = state.weapon.fov > 0.0 && (state.weapon.fov - DEFAULT_FOV).abs() > 0.5;
                if zoomed && (wid == weapon_id::SCOUT || wid == weapon_id::AWP) {
                    extra.resume_zoom = true;
                    extra.last_zoom = state.weapon.fov;
                    state.weapon.fov = DEFAULT_FOV;
                    // ReGameDLL `CAWP::AWPFire`/`CSCOUT::SCOUTFire` do NOT call `ResetMaxSpeed`
                    // while bolt-cycling with `resume_zoom` armed (maxspeed resets on reload/unzoom).
                }
                let speed_2d = state.velocity.truncate().length();
                let mut spread = match wid {
                    weapon_id::AWP => {
                        if !on_ground {
                            0.85
                        } else if speed_2d > 140.0 {
                            0.25
                        } else if speed_2d > 10.0 {
                            0.1
                        } else if ducking {
                            0.0
                        } else {
                            0.001
                        }
                    }
                    weapon_id::SCOUT => {
                        if !on_ground {
                            0.2
                        } else if speed_2d > 170.0 {
                            0.075
                        } else if ducking {
                            0.0
                        } else {
                            0.007
                        }
                    }
                    weapon_id::G3SG1 => {
                        if !on_ground {
                            0.45
                        } else if speed_2d > 0.0 {
                            0.15
                        } else if ducking {
                            0.035
                        } else {
                            0.055
                        }
                    }
                    _ => {
                        let one_minus = f64::from(1.0_f32 - extra.accuracy);
                        if !on_ground {
                            (0.45 * one_minus) as f32
                        } else if speed_2d > 0.0 {
                            0.15
                        } else if ducking {
                            (0.04 * one_minus) as f32
                        } else {
                            (0.05 * one_minus) as f32
                        }
                    }
                };
                if !zoomed {
                    match wid {
                        weapon_id::AWP => spread += 0.08,
                        weapon_id::SCOUT | weapon_id::G3SG1 | weapon_id::SG550 => spread += 0.025,
                        _ => {}
                    }
                }
                match wid {
                    weapon_id::G3SG1 => {
                        if extra.has_fired {
                            extra.accuracy = (extra.time_since_fire * 0.3 + 0.55).min(0.98);
                        } else {
                            extra.accuracy = 0.98;
                        }
                        extra.has_fired = true;
                        extra.time_since_fire = 0.0;
                        spread *= 1.0 - extra.accuracy;
                    }
                    weapon_id::SG550 => {
                        if extra.has_fired {
                            extra.accuracy = (extra.time_since_fire * 0.35 + 0.65).min(0.98);
                        }
                        extra.has_fired = true;
                        extra.time_since_fire = 0.0;
                    }
                    _ => {}
                }
                if w.m_i_clip <= 0 {
                    w.m_fl_next_primary_attack = 0.2;
                    if emit_fx && attack_edge && extra.play_empty_sound {
                        out_sounds.push(dryfire_sound(false));
                    }
                    return;
                }
                w.m_i_clip -= 1;
                w.m_fl_next_primary_attack = cycle_time;
                w.m_fl_next_secondary_attack = cycle_time;
                w.m_fl_time_weapon_idle = fire_idle_time(wid);

                let (dx, dy) = fire_bullets3_spread_offset(spread, random_seed);
                let (fp1, fp2) = if wid == weapon_id::SCOUT {
                    (dx * 1000.0, dy * 1000.0)
                } else {
                    (dx, dy)
                };
                let pre_punch = state.punchangle;
                if emit_fx {
                    out_events.push(PredictedWeaponEvent {
                        event_name: spec.event_name,
                        args: EventArgs {
                            origin: state.origin,
                            angles: cmd.viewangles + pre_punch,
                            ducking: i32::from(ducking),
                            fparam1: fp1,
                            fparam2: fp2,
                            iparam1: (pre_punch.x * 100.0) as i32,
                            iparam2: (pre_punch.y * 100.0) as i32,
                            bparam1: i32::from(wid == weapon_id::SG550),
                            ..Default::default()
                        },
                    });
                }
                match wid {
                    weapon_id::AWP | weapon_id::SCOUT => state.punchangle.x -= 2.0,
                    weapon_id::G3SG1 => {
                        state.punchangle.x -=
                            shared_random_float(random_seed.wrapping_add(4), 0.75, 1.75)
                                + state.punchangle.x * 0.25;
                        state.punchangle.y +=
                            shared_random_float(random_seed.wrapping_add(5), -0.75, 0.75);
                    }
                    _ => {
                        let r =
                            f64::from(shared_random_float(random_seed.wrapping_add(4), 0.75, 1.25));
                        state.punchangle.x = (f64::from(state.punchangle.x)
                            - (r + f64::from(state.punchangle.x) * 0.25))
                            as f32;
                        state.punchangle.y +=
                            shared_random_float(random_seed.wrapping_add(5), -0.75, 0.75);
                    }
                }
                return;
            }
        }
    } else if !pressed_attack {
        if extra.delay_fire {
            extra.delay_fire = false;
            if extra.shots_fired > 15 {
                extra.shots_fired = 15;
            }
            extra.decrease_shots_timer = 0.4;
        }
        if spec.is_pistol {
            extra.shots_fired = 0;
        } else if !matches!(spec.kind, WeaponKind::Knife)
            && extra.shots_fired > 0
            && extra.decrease_shots_timer <= 0.0
        {
            extra.decrease_shots_timer = 0.0225;
            extra.shots_fired -= 1;
        }
        extra.play_empty_sound = true;
    }

    // Reload (`IN_RELOAD`).
    // `ItemPostFrame` refuses to reload mid-burst, and `DefaultReload`/`DefaultShotgunReload` with
    // no reserve ammo (`clientdata.vuser4.y`): no fake reloads at 0 reserve.
    if pressed_reload
        && spec.max_clip > 0
        && w.m_i_clip < spec.max_clip
        && w.m_f_in_reload == 0
        && reserve > 0
        && extra.burst_shots_fired == 0
    {
        match spec.kind {
            WeaponKind::Shotgun {
                reload_step_anim, ..
            } => {
                if w.m_f_in_special_reload == 0 && w.m_fl_next_primary_attack <= 0.0 {
                    w.m_f_in_special_reload = 1;
                    state.weapon.next_attack = spec.reload_time;
                    w.m_fl_next_primary_attack = spec.reload_time;
                    w.m_fl_next_secondary_attack = spec.reload_time;
                    w.m_fl_time_weapon_idle = spec.reload_time;
                    emit_view_anim(state, reload_step_anim, 0, emit_fx, out_view_anims);
                    return;
                }
            }
            _ => {
                w.m_f_in_reload = 1;
                w.m_i_weapon_state &= !WPNSTATE_SHIELD_DRAWN;
                state.weapon.fov = DEFAULT_FOV;
                extra.resume_zoom = false;
                if !freeze_locked {
                    state.maxspeed = spec.max_speed;
                }
                state.weapon.next_attack = spec.reload_time;
                w.m_fl_time_weapon_idle = spec.reload_time + 0.5;
                let rel_seq = reload_anim_for_weapon(wid, w.m_i_weapon_state, holding_shield);
                emit_view_anim(state, rel_seq, 0, emit_fx, out_view_anims);
                return;
            }
        }
    }

    // Special `WeaponIdle` handlers (Shotgun shell-by-shell continuation, Grenade throw, C4 cancel/idle).
    match spec.kind {
        WeaponKind::Shotgun {
            reload_step_anim, ..
        } => {
            if w.m_fl_time_weapon_idle <= 0.0 {
                let insert_time = if wid == weapon_id::M3 { 0.45 } else { 0.30 };
                if w.m_i_clip == 0
                    && w.m_f_in_special_reload == 0
                    && w.m_fl_next_primary_attack <= 0.0
                    && reserve > 0
                {
                    w.m_f_in_special_reload = 1;
                    state.weapon.next_attack = spec.reload_time;
                    w.m_fl_next_primary_attack = spec.reload_time;
                    w.m_fl_next_secondary_attack = spec.reload_time;
                    w.m_fl_time_weapon_idle = spec.reload_time;
                    emit_view_anim(state, reload_step_anim, 0, emit_fx, out_view_anims);
                } else if w.m_f_in_special_reload == 1 {
                    if w.m_i_clip < spec.max_clip && reserve > 0 {
                        // Stage 1 -> 2: insert shell tracked in `m_fl_time_weapon_idle` (NOT
                        // `next_attack`!), so `+attack` mid-reload immediately aborts and fires.
                        w.m_f_in_special_reload = 2;
                        w.m_fl_time_weapon_idle = insert_time;
                        emit_view_anim(state, 3, 0, emit_fx, out_view_anims);
                        if emit_fx && wid == weapon_id::XM1014 {
                            // `DefaultShotgunReload`: `RANDOM_LONG(0, 1) ? sound1 : sound2` on
                            // `CHAN_ITEM`, volume 1, `ATTN_NORM`, pitch `85 + RANDOM_LONG(0, 31)`.
                            let sample = if shared_random_long(random_seed, 0, 1) != 0 {
                                "weapons/reload1.wav"
                            } else {
                                "weapons/reload3.wav"
                            };
                            out_sounds.push(PredictedSound {
                                channel: 3,
                                sample: sample.to_string(),
                                volume: 1.0,
                                attenuation: 0.8,
                                flags: 0,
                                pitch: 85 + shared_random_long(random_seed.wrapping_add(1), 0, 31),
                            });
                        }
                    } else {
                        w.m_f_in_special_reload = 0;
                        w.m_fl_time_weapon_idle = 1.5;
                        emit_view_anim(state, 4, 0, emit_fx, out_view_anims);
                    }
                } else if w.m_f_in_special_reload == 2 {
                    w.m_i_clip = (w.m_i_clip + 1).min(spec.max_clip);
                    state.vuser[3].y = (state.vuser[3].y - 1.0).max(0.0);
                    if w.m_i_clip < spec.max_clip {
                        w.m_f_in_special_reload = 1;
                    } else {
                        w.m_f_in_special_reload = 0;
                        w.m_fl_time_weapon_idle = 1.5;
                        emit_view_anim(state, 4, 0, emit_fx, out_view_anims);
                    }
                } else {
                    w.m_fl_time_weapon_idle = 20.0;
                    emit_view_anim(state, 0, 0, emit_fx, out_view_anims);
                }
            }
            return;
        }
        WeaponKind::Grenade => {
            if !pressed_attack && extra.grenade_start_throw {
                extra.grenade_released = true;
            }
            if w.m_fl_time_weapon_idle <= 0.0 {
                if extra.grenade_start_throw && extra.grenade_released {
                    extra.grenade_start_throw = false;
                    w.m_fl_next_primary_attack = 0.5;
                    w.m_fl_time_weapon_idle = 0.75;
                    emit_view_anim(state, 2, 0, emit_fx, out_view_anims);
                } else if extra.grenade_released {
                    extra.grenade_released = false;
                    w.m_fl_time_weapon_idle = 10.0;
                    emit_view_anim(state, 3, 0, emit_fx, out_view_anims);
                } else if !extra.grenade_start_throw {
                    let idle_seq = idle_anim_for_weapon(wid, w.m_i_weapon_state, holding_shield);
                    w.m_fl_time_weapon_idle = if holding_shield { 20.0 } else { 10.0 };
                    emit_view_anim(state, idle_seq, 0, emit_fx, out_view_anims);
                }
            }
            return;
        }
        WeaponKind::C4 => {
            if !pressed_attack && extra.c4_arming {
                extra.c4_arming = false;
                let cancel_seq = if extra.c4_drop_anim_sent { 1 } else { 0 };
                extra.c4_drop_anim_sent = false;
                if !freeze_locked {
                    state.maxspeed = spec.max_speed;
                }
                w.m_fl_next_primary_attack = 1.0;
                emit_view_anim(state, cancel_seq, 0, emit_fx, out_view_anims);
                return;
            }
            if !extra.c4_arming && w.m_fl_time_weapon_idle <= 0.0 {
                w.m_fl_time_weapon_idle = 20.0;
                emit_view_anim(state, 0, 0, emit_fx, out_view_anims);
            }
            return;
        }
        WeaponKind::Knife => {
            if w.m_fl_time_weapon_idle <= 0.0 {
                if holding_shield && shield_drawn {
                    return;
                }
                w.m_fl_time_weapon_idle = 20.0;
                emit_view_anim(state, 0, 0, emit_fx, out_view_anims);
            }
            return;
        }
        _ => {}
    }

    // `WeaponIdle` across all remaining weapons (every retail `v_*.mdl` idle sequence has
    // `flags == 0` non-looping one-shot triggered when `m_fl_time_weapon_idle <= 0`).
    if w.m_f_in_reload == 0 && w.m_f_in_special_reload == 0 && w.m_fl_time_weapon_idle <= 0.0 {
        let idle_seq = if wid == weapon_id::ELITE && w.m_i_clip == 1 {
            1 // `ELITE_IDLE_LEFTEMPTY`
        } else {
            idle_anim_for_weapon(wid, w.m_i_weapon_state, holding_shield)
        };
        w.m_fl_time_weapon_idle = if wid == weapon_id::USP { 60.0 } else { 20.0 };
        emit_view_anim(state, idle_seq, 0, emit_fx, out_view_anims);
    }
}

/// `m_flTimeWeaponIdle` a shot leaves (the last assignment of each `wpn_*.cpp` fire function).
fn fire_idle_time(wid: i32) -> f32 {
    match wid {
        weapon_id::GALIL => 1.28,
        weapon_id::FAMAS => 1.1,
        weapon_id::AK47 | weapon_id::AUG => 1.9,
        weapon_id::M4A1 => 1.5,
        weapon_id::M249 => 1.6,
        weapon_id::GLOCK18 => 2.5,
        weapon_id::DEAGLE | weapon_id::AWP | weapon_id::G3SG1 | weapon_id::SG550 => 1.8,
        _ => 2.0,
    }
}

/// Weapons carrying `ITEM_FLAG_NOFIREUNDERWATER` (`weapons/info.rs`): they only click when the
/// player is fully submerged.
fn no_fire_underwater(wid: i32) -> bool {
    matches!(
        wid,
        weapon_id::GALIL | weapon_id::FAMAS | weapon_id::M3 | weapon_id::XM1014
    )
}

fn apply_kick_back(
    state: &mut LocalState,
    extra: &mut PredictWeaponExtras,
    p: KickParams,
    random_seed: u32,
) {
    let shots = extra.shots_fired as f32;
    let (kick_up, kick_lateral) = if extra.shots_fired == 1 {
        (p.up_base, p.lateral_base)
    } else {
        (
            shots * p.up_modifier + p.up_base,
            shots * p.lateral_modifier + p.lateral_base,
        )
    };
    state.punchangle.x -= kick_up;
    if state.punchangle.x < -p.up_max {
        state.punchangle.x = -p.up_max;
    }
    if extra.direction == 1 {
        state.punchangle.y += kick_lateral;
        if state.punchangle.y > p.lateral_max {
            state.punchangle.y = p.lateral_max;
        }
    } else {
        state.punchangle.y -= kick_lateral;
        if state.punchangle.y < -p.lateral_max {
            state.punchangle.y = -p.lateral_max;
        }
    }
    if shared_random_long(random_seed, 0, p.direction_change) == 0 {
        extra.direction = i32::from(extra.direction == 0);
    }
}

fn dryfire_sound(is_pistol: bool) -> PredictedSound {
    PredictedSound {
        // `EMIT_SOUND(.., CHAN_WEAPON, "weapons/dryfire_*.wav", 0.8, ATTN_NORM)`.
        channel: 1,
        sample: if is_pistol {
            "weapons/dryfire_pistol.wav".to_string()
        } else {
            "weapons/dryfire_rifle.wav".to_string()
        },
        volume: 0.8,
        attenuation: 0.8,
        flags: 0,
        pitch: 100,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_proto48::delta::GoldSrcWeaponData;

    fn step_cmd(
        state: &mut LocalState,
        extras: &mut BTreeMap<i32, PredictWeaponExtras>,
        buttons: u16,
        old_buttons: u16,
        msec: u8,
        seed: u32,
    ) -> (Vec<PredictedWeaponEvent>, Vec<PredictedSound>) {
        let cmd = GoldSrcUserCmd {
            msec,
            buttons,
            ..Default::default()
        };
        let mut events = Vec::new();
        let mut sounds = Vec::new();
        predict_weapon_step(
            state,
            extras,
            &cmd,
            old_buttons,
            seed,
            true,
            false,
            true,
            true,
            &mut events,
            &mut sounds,
        );
        state.weapon.post_run_cmd(msec);
        (events, sounds)
    }

    fn init_weapon_state(
        wid: i32,
        clip: i32,
        holding_shield: bool,
    ) -> (LocalState, BTreeMap<i32, PredictWeaponExtras>) {
        let mut state = LocalState::default();
        if holding_shield {
            state.iuser[2] = PLAYER_CAN_SHOOT | PLAYER_HOLDING_SHIELD;
        } else {
            state.iuser[2] = PLAYER_CAN_SHOOT;
        }
        // `clientdata.vuser4`: (ammo type, reserve rounds) as the server sends them.
        state.vuser[3] = glam::Vec3::new(1.0, 90.0, 0.0);
        let mut extras = BTreeMap::new();
        state.weapon.weapons.insert(
            wid as u8,
            GoldSrcWeaponData {
                m_i_id: wid,
                m_i_clip: clip,
                ..Default::default()
            },
        );
        apply_weapon_deploy(&mut state, &mut extras, wid, true);
        state.weapon.next_attack = 0.0;
        if let Some(w) = state.weapon.weapons.get_mut(&(wid as u8)) {
            w.m_fl_next_primary_attack = 0.0;
            w.m_fl_next_secondary_attack = 0.0;
            w.m_fl_time_weapon_idle = 0.0;
        }
        (state, extras)
    }

    fn gap_114_fire_once(
        wid: i32,
        clip: i32,
        setup: impl FnOnce(&mut LocalState),
    ) -> (LocalState, Vec<PredictedWeaponEvent>, Vec<PredictedSound>) {
        let (mut state, mut extras) = init_weapon_state(wid, clip, false);
        setup(&mut state);
        let (ev, snd) = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 10, 7);
        (state, ev, snd)
    }

    #[test]
    fn gap_114_underwater_nofireunderwater_weapons_only_click() {
        for wid in [
            weapon_id::FAMAS,
            weapon_id::GALIL,
            weapon_id::M3,
            weapon_id::XM1014,
        ] {
            let (state, ev, snd) = gap_114_fire_once(wid, 10, |s| s.waterlevel = 3);
            let w = &state.weapon.weapons[&(wid as u8)];
            assert!(ev.is_empty(), "wid {wid} must not fire fully submerged");
            assert_eq!(w.m_i_clip, 10, "wid {wid} keeps its round");
            assert!(w.m_fl_next_primary_attack > 0.1, "wid {wid} waits 0.15s");
            assert_eq!(snd.len(), 1, "wid {wid} clicks");
            assert!(snd[0].sample.contains("dryfire"));
            assert_eq!(snd[0].channel, 1, "dryfire plays on CHAN_WEAPON");

            let (state, ev, _) = gap_114_fire_once(wid, 10, |s| s.waterlevel = 2);
            assert_eq!(ev.len(), 1, "wid {wid} fires when only waist deep");
            assert_eq!(state.weapon.weapons[&(wid as u8)].m_i_clip, 9);
        }
        // The AK-47 carries no such flag: it fires under water.
        let (_, ev, _) = gap_114_fire_once(weapon_id::AK47, 30, |s| s.waterlevel = 3);
        assert_eq!(ev.len(), 1);
    }

    #[test]
    fn gap_114_reload_needs_reserve_ammo_and_takes_only_what_is_there() {
        // No reserve: +reload does nothing (no fake reload, no animation).
        let (mut state, mut extras) = init_weapon_state(weapon_id::AK47, 10, false);
        state.vuser[3].y = 0.0;
        let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 10, 1);
        assert_eq!(state.weapon.weapons[&28].m_f_in_reload, 0);
        assert!(state.weapon.next_attack <= 0.0, "no reload timer armed");

        // 5 rounds in reserve: the magazine tops up by 5 and the reserve is spent.
        let (mut state, mut extras) = init_weapon_state(weapon_id::AK47, 10, false);
        state.vuser[3].y = 5.0;
        let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 10, 1);
        assert_eq!(state.weapon.weapons[&28].m_f_in_reload, 1);
        for i in 0..400 {
            let _ = step_cmd(&mut state, &mut extras, 0, 0, 10, 2 + i);
        }
        assert_eq!(state.weapon.weapons[&28].m_i_clip, 15);
        assert_eq!(state.vuser[3].y, 0.0);
    }

    #[test]
    fn gap_114_shotgun_reload_needs_reserve_and_spends_it_per_shell() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::M3, 5, false);
        state.vuser[3].y = 0.0;
        let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 10, 1);
        assert_eq!(state.weapon.weapons[&21].m_f_in_special_reload, 0);

        let (mut state, mut extras) = init_weapon_state(weapon_id::M3, 5, false);
        state.vuser[3].y = 2.0;
        let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 10, 1);
        for i in 0..600 {
            let _ = step_cmd(&mut state, &mut extras, 0, 0, 10, 2 + i);
        }
        assert_eq!(
            state.weapon.weapons[&21].m_i_clip, 7,
            "only 2 shells were available"
        );
        assert_eq!(state.vuser[3].y, 0.0);
        assert_eq!(state.weapon.weapons[&21].m_f_in_special_reload, 0);
    }

    #[test]
    fn gap_114_empty_shotgun_attack_does_not_start_reload_without_reserve() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::XM1014, 0, false);
        state.vuser[3].y = 0.0;
        let _ = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 10, 1);
        assert_eq!(state.weapon.weapons[&5].m_f_in_special_reload, 0);
        let (mut state, mut extras) = init_weapon_state(weapon_id::XM1014, 0, false);
        let _ = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 10, 1);
        assert_eq!(state.weapon.weapons[&5].m_f_in_special_reload, 1);
    }

    #[test]
    fn gap_114_burst_in_flight_blocks_reload() {
        for wid in [weapon_id::FAMAS, weapon_id::GLOCK18] {
            let bit = if wid == weapon_id::FAMAS {
                WPNSTATE_FAMAS_BURST_MODE
            } else {
                WPNSTATE_GLOCK18_BURST_MODE
            };
            let (mut state, mut extras) = init_weapon_state(wid, 10, false);
            state
                .weapon
                .weapons
                .get_mut(&(wid as u8))
                .unwrap()
                .m_i_weapon_state |= bit;
            let (ev, _) = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 10, 1);
            assert_eq!(ev.len(), 1, "wid {wid} first burst shot");
            assert!(extras[&wid].burst_shots_fired > 0);
            let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 10, 2);
            assert_eq!(
                state.weapon.weapons[&(wid as u8)].m_f_in_reload,
                0,
                "wid {wid} cannot reload mid-burst"
            );
        }
    }

    #[test]
    fn gap_114_each_weapon_leaves_its_own_fire_idle_time() {
        let table = [
            (weapon_id::AK47, 1.9),
            (weapon_id::M4A1, 1.5),
            (weapon_id::GALIL, 1.28),
            (weapon_id::FAMAS, 1.1),
            (weapon_id::AUG, 1.9),
            (weapon_id::SG552, 2.0),
            (weapon_id::M249, 1.6),
            (weapon_id::MP5N, 2.0),
            (weapon_id::DEAGLE, 1.8),
            (weapon_id::GLOCK18, 2.5),
            (weapon_id::USP, 2.0),
            (weapon_id::P228, 2.0),
            (weapon_id::AWP, 1.8),
            (weapon_id::SCOUT, 2.0),
            (weapon_id::G3SG1, 1.8),
            (weapon_id::SG550, 1.8),
        ];
        for (wid, want) in table {
            let (state, ev, _) = gap_114_fire_once(wid, 20, |_| {});
            assert!(!ev.is_empty(), "wid {wid} must fire");
            let idle = state.weapon.weapons[&(wid as u8)].m_fl_time_weapon_idle;
            assert!(
                (idle - (want - 0.01)).abs() < 1e-3,
                "wid {wid}: idle {idle}, want {want} less one 10 ms command"
            );
        }
    }

    #[test]
    fn gap_114_knife_stab_leaves_idle_timer_alone() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::KNIFE, -1, false);
        let _ = step_cmd(&mut state, &mut extras, IN_ATTACK2, 0, 10, 1);
        let w = &state.weapon.weapons[&29];
        assert!(w.m_fl_next_primary_attack > 0.9, "stab miss waits 1.0 s");
        assert!(
            w.m_fl_time_weapon_idle <= 0.0,
            "Stab does not set the idle time"
        );
    }

    #[test]
    fn gap_114_usp_and_shotgun_event_args_match_the_server() {
        let (_, ev, _) = gap_114_fire_once(weapon_id::USP, 12, |s| {
            s.punchangle = glam::Vec3::new(1.0, 2.0, 0.0);
        });
        assert_eq!(ev[0].args.iparam1, 100);
        assert_eq!(ev[0].args.iparam2, 0, "USPFire sends 0, not punch.y * 100");
        let (_, ev, _) = gap_114_fire_once(weapon_id::XM1014, 1, |_| {});
        let a = &ev[0].args;
        assert_eq!((a.iparam1, a.iparam2, a.bparam1), (7, 0, 1));
        assert_eq!((a.fparam1, a.fparam2), (0.0, 0.0));
        let (_, ev, _) = gap_114_fire_once(weapon_id::M3, 5, |_| {});
        let a = &ev[0].args;
        assert_eq!((a.iparam1, a.iparam2, a.bparam1, a.fparam1), (0, 0, 0, 0.0));
    }

    #[test]
    fn gap_114_xm1014_shell_insert_plays_the_item_channel_reload_sound() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::XM1014, 3, false);
        let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 10, 1);
        let mut found = None;
        for i in 0..200 {
            let (_, snd) = step_cmd(&mut state, &mut extras, 0, 0, 10, 100 + i);
            if let Some(s) = snd
                .into_iter()
                .find(|s| s.sample.starts_with("weapons/reload"))
            {
                found = Some(s);
                break;
            }
        }
        let s = found.expect("XM1014 shell insert sound");
        assert_eq!(s.channel, 3, "CHAN_ITEM");
        assert_eq!(s.volume, 1.0);
        assert!((85..=116).contains(&s.pitch), "pitch {}", s.pitch);
    }

    #[test]
    fn gap_114_releasing_the_trigger_keeps_the_accuracy() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::AK47, 30, false);
        for i in 0..80 {
            let _ = step_cmd(&mut state, &mut extras, IN_ATTACK, IN_ATTACK, 10, i);
        }
        let fired = extras[&weapon_id::AK47].accuracy;
        assert!(fired > 0.2, "sustained fire spoils accuracy ({fired})");
        let _ = step_cmd(&mut state, &mut extras, 0, IN_ATTACK, 10, 99);
        assert_eq!(extras[&weapon_id::AK47].accuracy, fired);
    }

    #[test]
    fn m4a1_and_usp_silencer_sequences_persist_across_attach_shoot_reload_and_idle() {
        for (
            wid,
            draw_unsil,
            draw_sil,
            attach,
            detach,
            idle_unsil,
            idle_sil,
            rel_unsil,
            rel_sil,
            wait_steps,
        ) in [
            (weapon_id::M4A1, 12, 5, 6, 13, 7, 0, 11, 4, 25),
            (weapon_id::USP, 14, 6, 7, 15, 8, 0, 13, 5, 35),
        ] {
            let (mut state, mut extras) = init_weapon_state(wid, 10, false);
            assert_eq!(
                state.weapon.weaponanim, draw_unsil,
                "unsilenced deploy for wid {wid}"
            );

            // Unsilenced idle stays on unsilenced idle sequence (7 / 8), NEVER 0!
            let _ = step_cmd(&mut state, &mut extras, 0, 0, 100, 1);
            assert_eq!(
                state.weapon.weaponanim, idle_unsil,
                "unsilenced idle for wid {wid}"
            );

            // MOUSE2 attaches silencer (6 / 7).
            let _ = step_cmd(&mut state, &mut extras, IN_ATTACK2, 0, 100, 2);
            assert_eq!(
                state.weapon.weaponanim, attach,
                "attach_silencer for wid {wid}"
            );

            // Advance past attach duration -> WeaponIdle transitions to silenced idle (0).
            for s in 0..wait_steps {
                let _ = step_cmd(&mut state, &mut extras, 0, 0, 100, 10 + s);
            }
            assert_eq!(
                state.weapon.weaponanim, idle_sil,
                "silenced idle after attach for wid {wid}"
            );

            // Firing while silenced passes silenced bit (`bparam1` for M4A1, `bparam2` for USP).
            let (ev_sil, _) = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 100, 50);
            assert_eq!(ev_sil.len(), 1);
            let sil_flag = if wid == weapon_id::M4A1 {
                ev_sil[0].args.bparam1
            } else {
                ev_sil[0].args.bparam2
            };
            assert_eq!(
                sil_flag, 1,
                "silenced fire must set silencer flag for wid {wid}"
            );

            // Reload while silenced uses silenced reload (4 / 5).
            let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 100, 51);
            assert_eq!(
                state.weapon.weaponanim, rel_sil,
                "silenced reload for wid {wid}"
            );

            // Re-deploy while silenced uses silenced draw (5 / 6).
            apply_weapon_deploy(&mut state, &mut extras, wid, true);
            assert_eq!(
                state.weapon.weaponanim, draw_sil,
                "silenced re-deploy for wid {wid}"
            );
            state.weapon.next_attack = 0.0;
            if let Some(w) = state.weapon.weapons.get_mut(&(wid as u8)) {
                w.m_fl_next_primary_attack = 0.0;
                w.m_fl_next_secondary_attack = 0.0;
                w.m_fl_time_weapon_idle = 0.0;
            }

            // MOUSE2 detaches silencer (13 / 15).
            let _ = step_cmd(&mut state, &mut extras, IN_ATTACK2, 0, 100, 60);
            assert_eq!(
                state.weapon.weaponanim, detach,
                "detach_silencer for wid {wid}"
            );

            // Advance past detach duration -> WeaponIdle transitions back to unsilenced idle (7 / 8).
            for s in 0..wait_steps {
                let _ = step_cmd(&mut state, &mut extras, 0, 0, 100, 70 + s);
            }
            assert_eq!(
                state.weapon.weaponanim, idle_unsil,
                "unsilenced idle after detach for wid {wid}"
            );

            // Reload while unsilenced uses unsilenced reload (11 / 13).
            if let Some(w) = state.weapon.weapons.get_mut(&(wid as u8)) {
                w.m_i_clip = 5;
            }
            let _ = step_cmd(&mut state, &mut extras, IN_RELOAD, 0, 100, 120);
            assert_eq!(
                state.weapon.weaponanim, rel_unsil,
                "unsilenced reload for wid {wid}"
            );
        }
    }

    #[test]
    fn knife_shotgun_and_shield_special_sequences() {
        // Knife: midslash1 (6) -> midslash2 (7) and stab_miss (5).
        let (mut state, mut extras) = init_weapon_state(weapon_id::KNIFE, 0, false);
        assert_eq!(state.weapon.weaponanim, 3);
        let (ev1, _) = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 100, 1);
        assert_eq!(state.weapon.weaponanim, 6);
        assert_eq!(ev1[0].args.iparam1, 6);
        for s in 0..5 {
            let _ = step_cmd(&mut state, &mut extras, 0, 0, 100, 10 + s);
        }
        let (ev2, _) = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 100, 20);
        assert_eq!(state.weapon.weaponanim, 7);
        assert_eq!(ev2[0].args.iparam1, 7);
        for s in 0..6 {
            let _ = step_cmd(&mut state, &mut extras, 0, 0, 100, 30 + s);
        }
        let (ev3, _) = step_cmd(&mut state, &mut extras, IN_ATTACK2, 0, 100, 40);
        assert_eq!(state.weapon.weaponanim, 5);
        assert_eq!(ev3[0].args.iparam1, 5);

        // M3 & XM1014: shell-by-shell reload 5 (start_reload) -> 3 (insert) -> 4 (after_reload).
        for (wid, max_clip) in [(weapon_id::M3, 8), (weapon_id::XM1014, 7)] {
            let (mut s, mut ex) = init_weapon_state(wid, max_clip - 1, false);
            let _ = step_cmd(&mut s, &mut ex, IN_RELOAD, 0, 100, 1);
            assert_eq!(s.weapon.weaponanim, 5, "start_reload for wid {wid}");
            let mut saw_insert = false;
            let mut saw_after = false;
            for step in 0..25 {
                let _ = step_cmd(&mut s, &mut ex, 0, 0, 100, 10 + step);
                if s.weapon.weaponanim == 3 {
                    saw_insert = true;
                }
                if s.weapon.weaponanim == 4 {
                    saw_after = true;
                    break;
                }
            }
            assert!(
                saw_insert && saw_after,
                "shotgun {wid} reload must traverse 5->3->4"
            );
            assert_eq!(s.weapon.weapons[&(wid as u8)].m_i_clip, max_clip);
        }

        // Tactical Shield with Deagle: deploy=5, up=7, shield_idle=6, down=8, reload=4.
        let (mut s, mut ex) = init_weapon_state(weapon_id::DEAGLE, 4, true);
        assert_eq!(s.weapon.weaponanim, 5);
        let _ = step_cmd(&mut s, &mut ex, IN_ATTACK2, 0, 100, 1);
        assert_eq!(s.weapon.weaponanim, 7);
        for step in 0..8 {
            let _ = step_cmd(&mut s, &mut ex, 0, 0, 100, 10 + step);
        }
        assert_eq!(s.weapon.weaponanim, 6);
        let _ = step_cmd(&mut s, &mut ex, IN_ATTACK2, 0, 100, 30);
        assert_eq!(s.weapon.weaponanim, 8);
        let _ = step_cmd(&mut s, &mut ex, IN_RELOAD, 0, 100, 31);
        assert_eq!(s.weapon.weaponanim, 4);
    }

    fn gap112_server_slot(wid: i32) -> GoldSrcWeaponData {
        GoldSrcWeaponData {
            m_i_id: wid,
            m_f_in_zoom: 7,
            m_f_aimed_damage: 12.5,
            fuser2: 3.0,
            fuser3: 4.0,
            iuser1: 5,
            ..Default::default()
        }
    }

    #[test]
    fn gap_112_reconcile_seeds_extras_from_the_packed_weapon_data() {
        let mut ex = PredictWeaponExtras::for_weapon(weapon_id::AWP);
        ex.reconcile_from_server(&gap112_server_slot(weapon_id::AWP));
        assert_eq!(ex.shots_fired, 7);
        assert_eq!(ex.last_fire, 12.5);
        assert!(ex.grenade_start_throw && ex.grenade_released);
        assert_eq!(ex.swing, 5);
        // Pin pulled but not released (`m_flReleaseThrow == 0`), then not pulled at all.
        let mut pending = gap112_server_slot(weapon_id::HEGRENADE);
        pending.fuser3 = 0.0;
        ex.reconcile_from_server(&pending);
        assert!(ex.grenade_start_throw && !ex.grenade_released);
        let mut idle = gap112_server_slot(weapon_id::HEGRENADE);
        idle.fuser2 = 0.0;
        idle.fuser3 = -1.0;
        ex.reconcile_from_server(&idle);
        assert!(!ex.grenade_start_throw && !ex.grenade_released);
        // Thrown: start cleared, release time kept until the redraw.
        let mut thrown = gap112_server_slot(weapon_id::HEGRENADE);
        thrown.fuser2 = 0.0;
        thrown.fuser3 = 9.0;
        ex.reconcile_from_server(&thrown);
        assert!(!ex.grenade_start_throw && ex.grenade_released);
    }

    #[test]
    fn gap_112_zoom_toggle_never_overwrites_the_packed_shots_fired() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::AWP, 10, false);
        let server = gap112_server_slot(weapon_id::AWP);
        extras
            .get_mut(&weapon_id::AWP)
            .unwrap()
            .reconcile_from_server(&server);
        state.weapon.weapons.insert(weapon_id::AWP as u8, server);
        let w = state.weapon.weapons.get_mut(&(weapon_id::AWP as u8)).unwrap();
        w.m_fl_next_primary_attack = 0.0;
        w.m_fl_next_secondary_attack = 0.0;
        w.m_fl_time_weapon_idle = 0.0;
        let before = state.weapon.fov;
        let _ = step_cmd(&mut state, &mut extras, IN_ATTACK2, 0, 10, 3);
        assert!(state.weapon.fov < before, "the scope zoomed in");
        let w = &state.weapon.weapons[&(weapon_id::AWP as u8)];
        assert_eq!(w.m_f_in_zoom, 7, "m_iShotsFired survives the zoom toggle");
        assert_eq!(extras[&weapon_id::AWP].shots_fired, 7);
        assert_eq!(w.m_f_aimed_damage, 12.5);
        // Zooming further and back out still leaves the shot count alone.
        for i in 0..40 {
            let _ = step_cmd(&mut state, &mut extras, 0, 0, 10, 10 + i);
        }
        let _ = step_cmd(&mut state, &mut extras, IN_ATTACK2, 0, 10, 60);
        let _ = step_cmd(&mut state, &mut extras, 0, IN_ATTACK2, 10, 61);
        let w = &state.weapon.weapons[&(weapon_id::AWP as u8)];
        // The count may decay with time (`m_iShotsFired`), but it is the count that is
        // packed, never the zoom flag (which is `clientdata.fov`).
        assert_eq!(w.m_f_in_zoom, extras[&weapon_id::AWP].shots_fired);
        assert_ne!(
            state.weapon.fov, 40.0,
            "the second toggle left the first zoom step"
        );
    }

    #[test]
    fn gap_112_deploy_does_not_write_the_zoom_flag_into_other_weapons() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::AK47, 30, false);
        let mut ak = gap112_server_slot(weapon_id::AK47);
        ak.m_f_in_zoom = 9;
        state.weapon.weapons.insert(weapon_id::AK47 as u8, ak);
        apply_weapon_deploy(&mut state, &mut extras, weapon_id::M4A1, true);
        assert_eq!(
            state.weapon.weapons[&(weapon_id::AK47 as u8)].m_f_in_zoom,
            9,
            "switching weapons must not zero another weapon's packed shots-fired"
        );
    }

    #[test]
    fn gap_112_knife_swing_comes_from_the_server_and_is_written_back() {
        let (mut state, mut extras) = init_weapon_state(weapon_id::KNIFE, -1, false);
        let mut knife = gap112_server_slot(weapon_id::KNIFE);
        knife.iuser1 = 1;
        knife.m_f_in_zoom = 3;
        extras
            .get_mut(&weapon_id::KNIFE)
            .unwrap()
            .reconcile_from_server(&knife);
        state.weapon.weapons.insert(weapon_id::KNIFE as u8, knife);
        let (events, _) = step_cmd(&mut state, &mut extras, IN_ATTACK, 0, 10, 1);
        assert_eq!(events.len(), 1);
        // Swing 1 plays `midslash2` (7); the counter moves on and is packed into iuser1.
        assert_eq!(state.weapon.weaponanim, 7);
        let w = &state.weapon.weapons[&(weapon_id::KNIFE as u8)];
        assert_eq!(w.iuser1, 2);
        assert_eq!(w.m_f_in_zoom, 3, "shots fired are untouched by a knife swing");
    }
}
