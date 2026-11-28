//! Movement prediction: the commands the server has not answered yet are run again, on top of
//! the newest server frame, through the same `pm_shared` code the server runs ([`cs_pm::pm`]).
//!
//! Ported from Xash3D FWGS (GPL-3.0-or-later; read 2026-11-23) `engine/client/dll_int/cl_pmove.c`:
//! `CL_PredictMovement` (the replay loop and the final blend), `CL_RunUsercmd` (a command longer
//! than 50 ms is run as two halves), `CL_SetupPMove` and `CL_FinishPMove` (the mapping between the
//! frame's player state and `playermove_t`), `CL_CheckPredictionError`, `CL_PlayerTeleported`,
//! `CL_SetUpPlayerPrediction`, `CL_SetSolidPlayers`, `CL_AddLinksToPmove`,
//! `CL_CopyEntityToPhysEnt` (the physents of the frame) and `CL_SetSolidEntities`. The movement is
//! `cs-pm`; the world it walks in is the BSP ([`cs_pm::collision::WorldCollision`], given by the
//! shell) plus the entities of the newest frame, so doors, platforms and other players are
//! solid for the prediction as they are for the server.
//!
//! What differs from Xash3D, on purpose (each is also named where it happens):
//! - Commands are numbered by the netchan packet they travel in (the server acknowledges a
//!   packet, and a packet carries up to 16 commands; Xash3D sends one command per packet). A
//!   command not sent yet belongs to the next packet. The error check compares the server's
//!   origin with the predicted origin after the last command of the acknowledged packet.
//! - Loss: the predictor assumes every command of an acknowledged packet ran. When a client
//!   packet is lost the server replays only `min(dropped, 2)` backups (and repeats its last
//!   command beyond that), and the client cannot tell a lost packet from a lost server frame
//!   (both show as an acknowledgement that skips). The original client has the same blind
//!   spot: the error check flags it once (bounded by the commands of the lost packet) and the
//!   next frame, which the prediction restarts from, is exact again. Accepted transient,
//!   tested by `prediction_recovers_from_loss`.
//! - `TxferPredictionData`: what the prediction carries across a server frame (`oldbuttons`,
//!   `flFallVelocity`, `iStepLeft`, `fuser2`, `flDuckTime`, `bInDuck`, and `weapon_extras`).
//!   `fuser2` keeps exact float stamina across `DT_FLOAT(14, 1.0)` wire truncation while
//!   respecting genuine server resets (`|cd - carried| > 1.5`).
//!   `maxspeed`, `deadflag`, and weapon state follow the server's `clientdata`.
//! - Weapon prediction is bookkeeping (plan, Global Constraints): the clip, animation and
//!   timers come from `weapon_data`/`clientdata`, time passes through the timers by each
//!   command's `msec` ([`WeaponState::post_run_cmd`]); no `ItemPostFrame` runs on the client.
//! - `SV_Active()` of the original ("a local server does not smooth the correction") is
//!   [`InterpSettings::remote_is_local`](crate::interp::InterpSettings).
//! - `cl.intermission`, `cls.spectator` and the demo paths are not modelled: no intermission is
//!   tracked ([`PredictInputs::intermission`] is the caller's), and a spectator is not predicted.
//!
//! The behaviour of the weapon post-run bookkeeping comes from the survey of the client DLL's
//! data flow (read-only; the Valve-headed `cs_weapons.cpp` is not copied).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use cs_pm::collision::{NO_COLLISION, WorldCollision, in_world};
use cs_pm::physent::{
    self, CONTENTS_LADDER, MAX_MOVEENTS, MAX_PHYSENTS, PM_PLAYER_MAXS, PM_PLAYER_MINS, PhysEnt,
    PhysEntView, PhysModel, PmPhysEnts, PmTraceResult, world_physent,
};
use cs_pm::pm::consts::{
    CONTENTS_EMPTY, FL_BASEVELOCITY, FL_DUCKING, FL_FROZEN, FL_ONGROUND, MOVETYPE_WALK,
};
use cs_pm::pm::{MoveVars, PlayerMove, PmCmd, PmShared, PmTrace, PmWorld, pm_init, pm_move};
use cs_proto48::delta::{GoldSrcEntityState, GoldSrcUserCmd, GoldSrcWeaponData};
use cs_proto48::messages::MoveVarsMsg;
use glam::Vec3;

use crate::cvars::ClientCvars;
use crate::entities::{EntityStore, GAME_FPS, ModelKind};
use crate::frames::{ClientFrames, Frame, UPDATE_BACKUP, UPDATE_MASK};
use crate::interp::compute_player_origin;
use crate::precache::PrecacheTables;
use crate::weapons_predict::{
    PLAYER_HOLDING_SHIELD, PredictWeaponExtras, PredictedViewAnim, PredictedWeaponEvent,
    predict_weapon_step_ex,
};

/// `MAX_PREDICTION_ERROR`: a larger error is a teleport (or a pause): nothing is smoothed.
pub const MAX_PREDICTION_ERROR: f32 = 64.0;
/// `MIN_CORRECTION_DISTANCE`: a smaller error is not worth a correction.
pub const MIN_CORRECTION_DISTANCE: f32 = 0.25;
/// A command longer than this is run as two halves (`CL_RunUsercmd`).
pub const MAX_USERCMD_MSEC: u8 = 50;
/// Commands the predictor keeps while the server does not answer; the oldest go first.
pub const MAX_PENDING_CMDS: usize = 512;
/// Sounds waiting for the shell; the oldest go first.
pub const MAX_PENDING_SOUNDS: usize = 256;
/// Prediction errors [`Predictor::checks`] keeps.
pub const CHECK_LOG_CAPACITY: usize = 512;

const SOLID_NOT: u8 = 0;
const SOLID_TRIGGER: u8 = 1;
const SOLID_BBOX: u8 = 2;
const SOLID_SLIDEBOX: u8 = 3;
const SOLID_BSP: u8 = 4;

/// `CL_RunUsercmd`'s split: a command over [`MAX_USERCMD_MSEC`] becomes two of half the `msec`
/// (integer division), the second without `impulse` and `weaponselect`; each half is split the
/// same way. The server's `SV_RunCmd` splits alike (`cs_engine::usercmd::split_usercmd`), so the
/// two simulate the same time.
pub fn split_usercmd(cmd: &GoldSrcUserCmd) -> Vec<GoldSrcUserCmd> {
    fn push(cmd: GoldSrcUserCmd, out: &mut Vec<GoldSrcUserCmd>) {
        if cmd.msec <= MAX_USERCMD_MSEC {
            out.push(cmd);
            return;
        }
        let mut half = cmd;
        half.msec /= 2;
        push(half.clone(), out);
        half.impulse = 0;
        half.weaponselect = 0;
        push(half, out);
    }
    let mut out = Vec::new();
    push(cmd.clone(), &mut out);
    out
}

/// The movevars the movement reads, field by field (the sky is not the movement's).
pub fn movevars_from_msg(m: &MoveVarsMsg) -> MoveVars {
    MoveVars {
        gravity: m.gravity,
        stopspeed: m.stopspeed,
        maxspeed: m.maxspeed,
        spectatormaxspeed: m.spectatormaxspeed,
        accelerate: m.accelerate,
        airaccelerate: m.airaccelerate,
        wateraccelerate: m.wateraccelerate,
        friction: m.friction,
        edgefriction: m.edgefriction,
        waterfriction: m.waterfriction,
        entgravity: m.entgravity,
        bounce: m.bounce,
        stepsize: m.stepsize,
        maxvelocity: m.maxvelocity,
        zmax: m.zmax,
        wave_height: m.wave_height,
        footsteps: m.footsteps,
        rollangle: m.rollangle,
        rollspeed: m.rollspeed,
    }
}

/// `cl_nopred`, `cl_nosmooth`, `cl_smoothtime` and `cl_solid_players`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PredictSettings {
    pub nopred: bool,
    pub nosmooth: bool,
    pub smoothtime: f32,
    /// `cl_solid_players`: the other players are solid for the prediction.
    pub solid_players: bool,
}

impl Default for PredictSettings {
    fn default() -> Self {
        Self {
            nopred: false,
            nosmooth: false,
            smoothtime: 0.1,
            solid_players: true,
        }
    }
}

impl PredictSettings {
    pub fn from_cvars(cvars: &ClientCvars) -> Self {
        Self {
            nopred: cvars.float("cl_nopred") != 0.0,
            nosmooth: cvars.float("cl_nosmooth") != 0.0,
            smoothtime: cvars.float("cl_smoothtime"),
            solid_players: cvars.float("cl_solid_players") != 0.0,
        }
    }
}

/// Where another player is drawn this frame (`CL_SetUpPlayerPrediction`): the prediction
/// collides with it there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerPose {
    pub number: u16,
    pub origin: Vec3,
    pub angles: Vec3,
}

/// `CL_SetUpPlayerPrediction` for every player of `frames` but the local one: the interpolated
/// origin and angles (`CL_ComputePlayerOrigin`), taken from the entity's current state.
pub fn player_poses(frames: &mut ClientFrames) -> Vec<PlayerPose> {
    let ClientFrames {
        ring,
        clock,
        entities,
        settings,
        parsecount,
        ..
    } = frames;
    let Some(frame) = ring.get(*parsecount).filter(|f| f.valid) else {
        return Vec::new();
    };
    let local = entities.local_entity_number();
    let max_clients = entities.max_clients;
    let mut poses = Vec::new();
    for fe in &frame.entities {
        let number = fe.state.number;
        if number == local || number == 0 || number > u16::from(max_clients) {
            continue;
        }
        if fe.state.modelindex == 0 {
            continue;
        }
        let Some(ent) = entities.ents.get_mut(&number) else {
            continue;
        };
        ent.origin = ent.curstate.origin;
        ent.angles = ent.curstate.angles;
        compute_player_origin(ent, clock.time, settings);
        poses.push(PlayerPose {
            number,
            origin: ent.origin,
            angles: ent.angles,
        });
    }
    poses
}

/// The weapon bookkeeping of the prediction: what the server's `clientdata` and `weapon_data`
/// say, with time passing through the timers. See the module doc: no client-side
/// `ItemPostFrame`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeaponState {
    /// `clientdata.m_flNextAttack`: the player cannot attack until it is 0.
    pub next_attack: f32,
    /// `clientdata.m_iId`: the weapon in hand.
    pub weapon_id: i32,
    pub viewmodel: i32,
    /// `clientdata.weaponanim`.
    pub weaponanim: i32,
    pub fov: f32,
    /// `weapon_data_t` by weapon index.
    pub weapons: BTreeMap<u8, GoldSrcWeaponData>,
}

/// `m_flPumpTime` when no pump is pending (`-9999.0`).
pub const PUMP_TIME_IDLE: f32 = -9999.0;

impl WeaponState {
    /// The timers one command lets run out, exactly as `HUD_PostRunCmd`'s weapon think
    /// (client.dll `0x10013d10`, the loop over the weapon slots near its end) does: every timer
    /// is lowered by `msec / 1000` and then raised to its floor when it fell below it (a timer
    /// already under the floor therefore jumps up to it): `m_flNextPrimaryAttack` -1.0,
    /// `m_flNextSecondaryAttack`, `m_flTimeWeaponIdle`, `m_flNextReload`, `m_flPumpTime` and the
    /// player's `m_flNextAttack` -0.001, `m_fNextAimBonus` -1.0. `m_flPumpTime` keeps the
    /// sentinel `-9999.0` (no pump pending) untouched.
    pub fn post_run_cmd(&mut self, msec: u8) {
        let dt = f64::from(msec) / 1000.0;
        let lower = |v: &mut f32, floor: f32| {
            *v = ((f64::from(*v) - dt) as f32).max(floor);
        };
        lower(&mut self.next_attack, -0.001);
        for w in self.weapons.values_mut() {
            lower(&mut w.m_fl_next_primary_attack, -1.0);
            lower(&mut w.m_fl_next_secondary_attack, -0.001);
            lower(&mut w.m_fl_time_weapon_idle, -0.001);
            lower(&mut w.m_fl_next_reload, -0.001);
            if w.m_fl_pump_time != PUMP_TIME_IDLE {
                lower(&mut w.m_fl_pump_time, -0.001);
            }
            lower(&mut w.m_f_next_aim_bonus, -1.0);
        }
    }

    /// Whether the weapon in hand may attack now: the player's timer and the weapon's primary
    /// timer have run out.
    pub fn can_attack(&self) -> bool {
        self.next_attack <= 0.0
            && u8::try_from(self.weapon_id)
                .ok()
                .and_then(|id| self.weapons.get(&id))
                .is_none_or(|w| w.m_fl_next_primary_attack <= 0.0)
    }
}

/// `local_state_t`: the part of the player the movement reads and writes between commands
/// (`entity_state_t` of the player plus `clientdata_t`) and the weapon bookkeeping.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalState {
    pub origin: Vec3,
    pub velocity: Vec3,
    /// `playerstate.angles` / `pmove->angles`: the view angles the command gave, with the roll
    /// the movement adds.
    pub angles: Vec3,
    pub basevelocity: Vec3,
    pub movedir: Vec3,
    pub view_ofs: Vec3,
    pub punchangle: Vec3,
    pub flags: i32,
    pub movetype: i32,
    pub onground: i32,
    pub usehull: i32,
    pub waterlevel: i32,
    pub watertype: i32,
    pub effects: i32,
    pub friction: f32,
    pub gravity: f32,
    /// Not sent by the server; kept from the prediction (`TxferPredictionData`).
    pub oldbuttons: i32,
    pub fl_fall_velocity: f32,
    pub i_step_left: i32,
    /// `clientdata`'s `flDuckTime`, `flSwimTime` and `waterjumptime` are `int`: the movement's
    /// float is truncated each time it is stored (`CL_FinishPMove`).
    pub fl_duck_time: i32,
    pub fl_swim_time: i32,
    pub waterjumptime: i32,
    pub b_in_duck: bool,
    pub fl_time_step_sound: i32,
    pub maxspeed: f32,
    pub deadflag: i32,
    pub health: f32,
    pub iuser: [i32; 4],
    pub fuser: [f32; 4],
    pub vuser: [Vec3; 4],
    pub prev_weapon_id: i32,
    pub weapon: WeaponState,
    pub weapon_extras: BTreeMap<i32, PredictWeaponExtras>,
}

impl Default for LocalState {
    fn default() -> Self {
        Self {
            origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            angles: Vec3::ZERO,
            basevelocity: Vec3::ZERO,
            movedir: Vec3::ZERO,
            view_ofs: Vec3::new(0.0, 0.0, 17.0),
            punchangle: Vec3::ZERO,
            flags: 0,
            movetype: MOVETYPE_WALK,
            onground: -1,
            usehull: 0,
            waterlevel: 0,
            watertype: CONTENTS_EMPTY,
            effects: 0,
            friction: 1.0,
            gravity: 1.0,
            oldbuttons: 0,
            fl_fall_velocity: 0.0,
            i_step_left: 0,
            fl_duck_time: 0,
            fl_swim_time: 0,
            waterjumptime: 0,
            b_in_duck: false,
            fl_time_step_sound: 0,
            maxspeed: 0.0,
            deadflag: 0,
            health: 100.0,
            iuser: [0; 4],
            fuser: [0.0; 4],
            vuser: [Vec3::ZERO; 4],
            prev_weapon_id: 0,
            weapon: WeaponState::default(),
            weapon_extras: BTreeMap::new(),
        }
    }
}

/// What the prediction keeps of its own result across a server frame (`HUD_TxferPredictionData`).
#[derive(Debug, Clone, Default)]
pub struct Carried {
    pub oldbuttons: i32,
    pub fl_fall_velocity: f32,
    pub i_step_left: i32,
    /// Predicted `flTimeStepSound` at the acknowledged packet (`None` when the ack had no
    /// matching prediction entry so server `clientdata.fl_time_step_sound` is authoritative).
    pub fl_time_step_sound: Option<i32>,
    pub fuser2: f32,
    pub fl_duck_time: i32,
    pub b_in_duck: bool,
    pub prev_weapon_id: i32,
    pub weapon_extras: BTreeMap<i32, PredictWeaponExtras>,
    /// `pmove->movedir`: the server never sends it, and `HUD_TxferPredictionData`
    /// (client.dll `0x100498a0`) does not copy it either, so it lives on in the client's
    /// persistent `playermove_t` from one command to the next. A water jump
    /// (`PM_CheckWaterJump` sets it, `waterjumptime` keeps the jump going) reads it back.
    pub movedir: Vec3,
}

impl LocalState {
    /// The player as the server's frame says: `clientdata` (origin, velocity, timers, ...) and
    /// the local player's entity state (`usehull`, `friction`, `gravity`, `movetype`, ...),
    /// with what the prediction carries (`TxferPredictionData`). `None` without `clientdata`.
    /// A frame that does not hold the local player's entity state gets sensible defaults, as
    /// Xash3D's workaround for a server that "refuses to send our local player in delta".
    pub fn from_frame(frame: &Frame, local: u16, carried: Option<&Carried>) -> Option<Self> {
        let cd = frame.clientdata.as_ref()?;
        let ps: Option<&GoldSrcEntityState> = frame.entity(local).map(|e| &e.state);
        let flags = cd.flags as i32;
        let (fuser2, fl_duck_time, b_in_duck, fl_time_step_sound, prev_weapon_id) = match carried {
            Some(c) => {
                // `clientdata.fuser2` is wire-quantized to integer steps (`DT_FLOAT(14, 1.0)`).
                // Keep our predicted float stamina when the server agrees within wire rounding.
                let fuser2 = if (cd.fuser2 - c.fuser2).abs() <= 1.5 {
                    c.fuser2
                } else {
                    cd.fuser2
                };
                let (fl_duck_time, b_in_duck) = if (cd.fl_duck_time - c.fl_duck_time).abs() <= 1
                    && (cd.b_in_duck != 0) == c.b_in_duck
                {
                    (c.fl_duck_time, c.b_in_duck)
                } else {
                    (cd.fl_duck_time, cd.b_in_duck != 0)
                };
                // Preserve `flTimeStepSound` phase across small tick/quantization jitter or
                // servers that omit `flTimeStepSound` (`0` while grounded and unfrozen), while
                // honoring genuine server resets (> 16 ms divergence, e.g. spawn/landing/unduck).
                let fl_time_step_sound = match c.fl_time_step_sound {
                    Some(carried_step) => {
                        let omitted_on_ground = (flags & FL_ONGROUND != 0)
                            && (flags & FL_FROZEN == 0)
                            && cd.fl_time_step_sound == 0
                            && carried_step > 0;
                        if omitted_on_ground || (cd.fl_time_step_sound - carried_step).abs() <= 16 {
                            carried_step
                        } else {
                            cd.fl_time_step_sound
                        }
                    }
                    None => cd.fl_time_step_sound,
                };
                let prev_weapon_id = if c.prev_weapon_id != 0 {
                    c.prev_weapon_id
                } else {
                    cd.m_i_id
                };
                (
                    fuser2,
                    fl_duck_time,
                    b_in_duck,
                    fl_time_step_sound,
                    prev_weapon_id,
                )
            }
            None => (
                cd.fuser2,
                cd.fl_duck_time,
                cd.b_in_duck != 0,
                cd.fl_time_step_sound,
                cd.m_i_id,
            ),
        };
        let carried = carried.cloned().unwrap_or_default();
        // Reconcile the extras the server packs into `weapon_data_t` (shots fired, last fire,
        // grenade pin/release, knife swing) so the replay starts from the acknowledged state.
        let mut weapon_extras = carried.weapon_extras;
        for server in frame.weapon_data.values() {
            if server.m_i_id != 0 {
                weapon_extras
                    .entry(server.m_i_id)
                    .or_insert_with(|| PredictWeaponExtras::for_weapon(server.m_i_id))
                    .reconcile_from_server(server);
            }
        }
        Some(Self {
            origin: cd.origin,
            velocity: cd.velocity,
            angles: ps.map_or(Vec3::ZERO, |p| p.angles),
            basevelocity: ps.map_or(Vec3::ZERO, |p| p.basevelocity),
            movedir: carried.movedir,
            view_ofs: cd.view_ofs,
            punchangle: cd.punchangle,
            flags,
            movetype: ps.map_or(MOVETYPE_WALK, |p| i32::from(p.movetype)),
            // The server does not send it; the movement finds the ground again before it
            // reads it (`PM_CategorizePosition`). The world is the likeliest ground.
            onground: if flags & FL_ONGROUND != 0 { 0 } else { -1 },
            usehull: ps.map_or(i32::from(flags & FL_DUCKING != 0), |p| i32::from(p.usehull)),
            waterlevel: cd.waterlevel,
            watertype: CONTENTS_EMPTY,
            effects: ps.map_or(0, |p| p.effects as i32),
            friction: ps.map_or(1.0, |p| p.friction),
            gravity: ps.map_or(1.0, |p| p.gravity),
            oldbuttons: carried.oldbuttons,
            fl_fall_velocity: carried.fl_fall_velocity,
            i_step_left: carried.i_step_left,
            fl_duck_time,
            fl_swim_time: cd.fl_swim_time,
            waterjumptime: cd.waterjumptime,
            b_in_duck,
            fl_time_step_sound,
            maxspeed: cd.maxspeed,
            deadflag: cd.deadflag,
            health: cd.health,
            iuser: [cd.iuser1, cd.iuser2, cd.iuser3, cd.iuser4],
            fuser: [cd.fuser1, fuser2, cd.fuser3, 0.0],
            vuser: [Vec3::ZERO, cd.vuser2, cd.vuser3, cd.vuser4],
            prev_weapon_id,
            weapon: WeaponState {
                next_attack: cd.m_fl_next_attack,
                weapon_id: cd.m_i_id,
                viewmodel: cd.viewmodel,
                weaponanim: cd.weaponanim,
                fov: cd.fov,
                weapons: frame.weapon_data.clone(),
            },
            weapon_extras,
        })
    }

    fn carried(&self) -> Carried {
        Carried {
            oldbuttons: self.oldbuttons,
            fl_fall_velocity: self.fl_fall_velocity,
            i_step_left: self.i_step_left,
            fl_time_step_sound: Some(self.fl_time_step_sound),
            fuser2: self.fuser[1],
            fl_duck_time: self.fl_duck_time,
            b_in_duck: self.b_in_duck,
            prev_weapon_id: self.prev_weapon_id,
            weapon_extras: self.weapon_extras.clone(),
            movedir: self.movedir,
        }
    }
}

/// A sound the movement asked for (`PM_PlaySound`): footsteps, water, jumps. Played by the
/// shell, only for a command the prediction runs for the first time.
#[derive(Debug, Clone, PartialEq)]
pub struct PredictedSound {
    pub channel: i32,
    pub sample: String,
    pub volume: f32,
    pub attenuation: f32,
    pub flags: i32,
    pub pitch: i32,
}

/// One check of the prediction against the server (`CL_CheckPredictionError`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PredictionCheck {
    /// The packet the server acknowledged.
    pub ack: u32,
    /// The distance between the server's origin and the one predicted for that packet.
    pub error: f32,
    /// The Euclidean distance between server velocity and predicted velocity at `ack`.
    pub velocity_error: f32,
    /// The error was larger than [`MAX_PREDICTION_ERROR`]: a teleport, nothing is smoothed.
    pub teleport: bool,
}

/// What the prediction left for the view and the renderer (`cl.simorg` and friends).
#[derive(Debug, Clone, PartialEq)]
pub struct Prediction {
    /// The values come from the prediction; otherwise they are the server's.
    pub predicted: bool,
    /// `cl.simorg`: where the local player is.
    pub simorg: Vec3,
    pub simvel: Vec3,
    pub punchangle: Vec3,
    /// `cl.viewheight`: `view_ofs`.
    pub viewheight: Vec3,
    pub onground: i32,
    /// The entity number of the ground (`cl.local.lastground`); -1 in the air.
    pub lastground: i32,
    /// The ground moves in the plane (`cl.local.moving`): the player rides it.
    pub moving: bool,
    pub usehull: i32,
    pub waterlevel: i32,
    pub watertype: i32,
    pub flags: i32,
    pub effects: i32,
    pub angles: Vec3,
    pub viewmodel: i32,
    /// `cl.local.prediction_error`: the server's origin minus the predicted one at the last
    /// check (0 after a teleport).
    pub prediction_error: Vec3,
    /// The player moved further in one command than `maxvelocity` allows in a frame
    /// (`CL_PlayerTeleported`): the view takes the new place at once.
    pub teleported: bool,
    /// The weapon bookkeeping after the last predicted command.
    pub weapon: WeaponState,
    /// Whether the local player holds a tactical shield (`PLAYER_HOLDING_SHIELD` in `iuser3`).
    pub holding_shield: bool,
}

impl Default for Prediction {
    fn default() -> Self {
        Self {
            predicted: false,
            simorg: Vec3::ZERO,
            simvel: Vec3::ZERO,
            punchangle: Vec3::ZERO,
            viewheight: Vec3::ZERO,
            onground: -1,
            lastground: -1,
            moving: false,
            usehull: 0,
            waterlevel: 0,
            watertype: -1,
            flags: 0,
            effects: 0,
            angles: Vec3::ZERO,
            viewmodel: 0,
            prediction_error: Vec3::ZERO,
            teleported: false,
            weapon: WeaponState::default(),
            holding_shield: false,
        }
    }
}

impl Prediction {
    /// The entity the local player rides, for `EmitInputs::standing_on`
    /// (`cl.local.moving && cl.local.onground`).
    pub fn standing_on(&self) -> Option<u16> {
        if self.moving && self.onground > 0 {
            u16::try_from(self.lastground).ok()
        } else {
            None
        }
    }
}

/// A command the prediction knows: from [`Predictor::push_cmd`] until the server acknowledged
/// the packet it went out in.
#[derive(Debug, Clone)]
struct PendingCmd {
    cmd: GoldSrcUserCmd,
    /// Strictly monotonic local command ID (`1, 2, 3, ...`) guarding one-shot sound emission.
    cmd_seq: u64,
    /// When the command was made (`senttime`).
    created_at: f64,
    /// The netchan sequence of the packet it went out in; `None` until it is sent.
    sequence: Option<u32>,
    /// Shared RNG seed (`select_cmds_with_seeds`), initialized on send.
    random_seed: u32,
    /// `processedfuncs`: the command has run once, so its sounds and weapon events were played.
    processed: bool,
}

/// What the caller hands the predictor each frame.
pub struct PredictInputs<'a> {
    pub now: f64,
    /// `cls.netchan.incoming_acknowledged`.
    pub incoming_acknowledged: u32,
    /// `cls.netchan.outgoing_sequence`.
    pub outgoing_sequence: u32,
    /// The newest frame, when it is usable (`cl.validsequence`, `frame->valid`).
    pub frame: Option<&'a Frame>,
    /// The local player's slot (`cl.playernum`).
    pub playernum: u8,
    pub max_clients: u8,
    pub precache: &'a PrecacheTables,
    pub movevars: MoveVars,
    /// `clgame.movevars.maxvelocity`.
    pub max_velocity: f32,
    pub poses: &'a [PlayerPose],
    /// The entity store, to see whether the ground the player stands on moves.
    pub entities: Option<&'a EntityStore>,
    /// The server runs in this process (`SV_Active()`): a wrong prediction is not smoothed.
    pub remote_is_local: bool,
    /// `cl.intermission`.
    pub intermission: bool,
}

/// The movement prediction of the local player.
pub struct Predictor {
    settings: PredictSettings,
    world: Option<Arc<WorldCollision>>,
    pm_shared: PmShared,
    now: f64,
    last_update: f64,
    cmds: VecDeque<PendingCmd>,
    /// The local state after the last command of packet `s`, by `s & UPDATE_MASK` (the sequence is
    /// kept to tell a stale slot).
    predicted: Vec<Option<(u32, LocalState)>>,
    /// `cl.local.predicted_origins`: `(sequence, origin)` by `sequence & UPDATE_MASK`.
    predicted_origins: Vec<Option<(u32, Vec3)>>,
    carried: Option<Carried>,
    /// The sequence of the frame the last update was based on.
    last_frame: u32,
    /// When the last command the server acknowledged was made.
    last_acked_time: f64,
    out: Prediction,
    /// `cls.correction_time` and active decaying prediction error offset (GoldSrc offset decay:
    /// `simorg -= smooth_error * (correction_time / smooth)` so ongoing movement is never damped).
    correction_time: f32,
    smooth_error: Vec3,
    rng: u32,
    sounds: Vec<PredictedSound>,
    weapon_events: Vec<PredictedWeaponEvent>,
    view_anims: Vec<PredictedViewAnim>,
    /// Next monotonic local command sequence number assigned in [`push_cmd`](Self::push_cmd).
    next_cmd_seq: u64,
    /// Highest `cmd_seq` already simulated once (`runfuncs = true`); replays never re-emit.
    last_processed_cmd_seq: u64,
    /// Highest `cmd_seq` that emitted a predicted footstep sound (`cmd_seq > last_step_emitted_seq`).
    last_step_emitted_seq: u64,
    /// Mirrors `cl_lw` (`1` by default): when true, weapon prediction emits local events/sounds.
    pub cl_lw: bool,
    checks: VecDeque<PredictionCheck>,
    /// Test hook: every command the movement ran, in order (split halves apart), as `(msec,
    /// impulse)`; empty unless [`record_steps`](Self::record_steps) is on.
    steps: Vec<(u8, u8)>,
    record_steps: bool,
    /// `cl.paused`: the server told the client it is paused (`svc_setpause`); the prediction
    /// stands still (see [`set_paused`](Self::set_paused)).
    paused: bool,
}

impl Default for Predictor {
    fn default() -> Self {
        Self::new()
    }
}

impl Predictor {
    pub fn new() -> Self {
        Self {
            settings: PredictSettings::default(),
            world: None,
            pm_shared: pm_init(None),
            now: 0.0,
            last_update: 0.0,
            cmds: VecDeque::new(),
            predicted: vec![None; UPDATE_BACKUP],
            predicted_origins: vec![None; UPDATE_BACKUP],
            carried: None,
            last_frame: 0,
            last_acked_time: 0.0,
            out: Prediction::default(),
            correction_time: 0.0,
            smooth_error: Vec3::ZERO,
            rng: 0x2545_f491,
            sounds: Vec::new(),
            weapon_events: Vec::new(),
            view_anims: Vec::new(),
            next_cmd_seq: 1,
            last_processed_cmd_seq: 0,
            last_step_emitted_seq: 0,
            cl_lw: true,
            checks: VecDeque::new(),
            steps: Vec::new(),
            record_steps: false,
            paused: false,
        }
    }

    /// Forgets everything that belongs to the map, the world's collision included: the shell
    /// gives the new map's with [`set_world`](Self::set_world), and until it does the player is
    /// not predicted (a prediction in empty space would be wrong). The settings and the
    /// materials stay.
    pub fn reset(&mut self) {
        let settings = self.settings;
        let cl_lw = self.cl_lw;
        let pm_shared = std::mem::replace(&mut self.pm_shared, pm_init(None));
        let record = self.record_steps;
        *self = Self::new();
        self.settings = settings;
        self.cl_lw = cl_lw;
        self.pm_shared = pm_shared;
        self.record_steps = record;
    }

    /// The map's collision (the BSP's hulls): the world the prediction walks in. Without it the
    /// player is not predicted (the server's state is shown).
    pub fn set_world(&mut self, world: Option<Arc<WorldCollision>>) {
        self.world = world;
    }

    /// Whether the map's collision is known, so the player is predicted.
    pub fn has_world(&self) -> bool {
        self.world.is_some()
    }

    /// `sound/materials.txt`: the texture table the footsteps read (`PM_Init`).
    pub fn set_materials(&mut self, materials_txt: &[u8]) {
        self.pm_shared = pm_init(Some(materials_txt));
    }

    pub fn apply_cvars(&mut self, cvars: &ClientCvars) {
        self.settings = PredictSettings::from_cvars(cvars);
        self.cl_lw = cvars.float("cl_lw") != 0.0;
    }

    pub fn settings(&self) -> PredictSettings {
        self.settings
    }

    pub fn set_settings(&mut self, settings: PredictSettings) {
        self.settings = settings;
    }

    /// The client's clock of the frame (`host.realtime`), the time a command made now gets.
    pub fn set_now(&mut self, now: f64) {
        self.now = now;
    }

    /// A command the input layer made; the prediction runs it at once, before it is sent.
    pub fn push_cmd(&mut self, cmd: GoldSrcUserCmd) {
        if self.cmds.len() >= MAX_PENDING_CMDS {
            self.cmds.pop_front();
        }
        let cmd_seq = self.next_cmd_seq;
        self.next_cmd_seq = self.next_cmd_seq.saturating_add(1);
        self.cmds.push_back(PendingCmd {
            cmd,
            cmd_seq,
            created_at: self.now,
            sequence: None,
            random_seed: 0,
            processed: false,
        });
    }

    /// `take` queued commands went out in the packet `sequence`; when the packet carried none
    /// the connection sent `placeholder` (the last command again, `msec` 0), which the server
    /// runs as a command of its own.
    pub fn packet_sent(&mut self, sequence: u32, take: usize, placeholder: Option<GoldSrcUserCmd>) {
        let count = self
            .cmds
            .iter()
            .filter(|c| c.sequence.is_none())
            .take(take)
            .count();
        for (idx, c) in self
            .cmds
            .iter_mut()
            .filter(|c| c.sequence.is_none())
            .take(take)
            .enumerate()
        {
            c.sequence = Some(sequence);
            c.random_seed = sequence.wrapping_sub((count - 1 - idx) as u32);
        }
        if let Some(cmd) = placeholder {
            if self.cmds.len() >= MAX_PENDING_CMDS {
                self.cmds.pop_front();
            }
            let cmd_seq = self.next_cmd_seq;
            self.next_cmd_seq = self.next_cmd_seq.saturating_add(1);
            self.cmds.push_back(PendingCmd {
                cmd,
                cmd_seq,
                created_at: self.now,
                sequence: Some(sequence),
                random_seed: sequence,
                processed: false,
            });
        }
    }

    /// Highest local command sequence that emitted a predicted footstep sound.
    pub fn last_step_emitted_seq(&self) -> u64 {
        self.last_step_emitted_seq
    }

    /// What the last update computed.
    pub fn prediction(&self) -> &Prediction {
        &self.out
    }

    /// The commands the server has not acknowledged (sent or not).
    pub fn unacked(&self) -> usize {
        self.cmds.len()
    }

    /// The checks against the server, oldest first (the last [`CHECK_LOG_CAPACITY`]).
    pub fn checks(&self) -> &VecDeque<PredictionCheck> {
        &self.checks
    }

    /// The sounds of the commands run for the first time since the last call.
    pub fn take_sounds(&mut self) -> Vec<PredictedSound> {
        std::mem::take(&mut self.sounds)
    }

    /// Local weapon events emitted for `runfuncs && cl_lw` steps since the last call.
    pub fn take_weapon_events(&mut self) -> Vec<PredictedWeaponEvent> {
        std::mem::take(&mut self.weapon_events)
    }

    /// Predicted viewmodel animations (`EV_WeaponAnimation`) emitted on first-time prediction
    /// (`runfuncs && cl_lw`) since the last drain.
    pub fn drain_view_anims(&mut self) -> Vec<PredictedViewAnim> {
        std::mem::take(&mut self.view_anims)
    }

    /// Alias for [`drain_view_anims`](Self::drain_view_anims).
    pub fn take_view_anims(&mut self) -> Vec<PredictedViewAnim> {
        self.drain_view_anims()
    }

    /// Pending predicted viewmodel animations (`EV_WeaponAnimation`) awaiting consumption.
    pub fn predicted_view_anims(&self) -> &[PredictedViewAnim] {
        &self.view_anims
    }

    /// Predicted `m_iWeaponState` bits of the active weapon (`WPNSTATE_*`).
    pub fn predicted_weapon_state(&self) -> i32 {
        u8::try_from(self.out.weapon.weapon_id)
            .ok()
            .and_then(|id| self.out.weapon.weapons.get(&id))
            .map_or(0, |w| w.m_i_weapon_state)
    }

    /// Whether the predicted local state is carrying a tactical shield (`PLAYER_HOLDING_SHIELD`).
    pub fn predicted_holding_shield(&self) -> bool {
        self.out.holding_shield
    }

    /// Predicted active weapon FOV (`clientdata.fov`).
    pub fn predicted_fov(&self) -> f32 {
        self.out.weapon.fov
    }

    /// Predicted clip count of the active weapon.
    pub fn predicted_clip(&self) -> i32 {
        u8::try_from(self.out.weapon.weapon_id)
            .ok()
            .and_then(|id| self.out.weapon.weapons.get(&id))
            .map_or(0, |w| w.m_i_clip)
    }

    /// The origin predicted after the last command of packet `sequence`, while the ring holds it.
    pub fn predicted_origin(&self, sequence: u32) -> Option<Vec3> {
        match self.predicted_origins[(sequence & UPDATE_MASK) as usize] {
            Some((s, o)) if s == sequence => Some(o),
            _ => None,
        }
    }

    /// The velocity predicted after the last command of packet `sequence`, while the ring holds it.
    pub fn predicted_velocity(&self, sequence: u32) -> Option<Vec3> {
        match &self.predicted[(sequence & UPDATE_MASK) as usize] {
            Some((s, st)) if *s == sequence => Some(st.velocity),
            _ => None,
        }
    }

    /// Test hook: keeps the `(msec, impulse)` of every step the movement runs.
    #[doc(hidden)]
    pub fn record_steps(&mut self, on: bool) {
        self.record_steps = on;
        self.steps.clear();
    }

    /// The steps recorded since [`record_steps`](Self::record_steps) or the last call.
    #[doc(hidden)]
    pub fn take_steps(&mut self) -> Vec<(u8, u8)> {
        std::mem::take(&mut self.steps)
    }

    /// `cl.paused` (`svc_setpause`): while set, [`update`](Self::update) still checks each new
    /// frame against the earlier prediction but replays nothing, so the predicted player,
    /// view and weapon freeze where the pause caught them. Clearing it resumes from the next
    /// update.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// Whether the prediction is frozen by a pause.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    fn is_predicted(&self, intermission: bool) -> bool {
        !self.settings.nopred && !intermission
    }

    /// One frame: checks the server's newest frame against the earlier prediction, then replays
    /// the unacknowledged commands on it (`CL_CheckPredictionError`, `CL_PredictMovement`).
    pub fn update(&mut self, inp: &PredictInputs<'_>) {
        let raw_dt = inp.now - self.last_update;
        let frametime = if raw_dt.is_finite() {
            raw_dt.clamp(0.0, 0.25) as f32
        } else {
            0.0
        };
        self.last_update = inp.now;
        self.now = inp.now;
        let Some(frame) = inp.frame else {
            self.out.predicted = false;
            return;
        };
        if frame.sequence != self.last_frame {
            self.on_new_frame(inp, frame);
            self.last_frame = frame.sequence;
        }
        self.predict(inp, frame, frametime);
    }

    /// A newer frame arrived: the error check of the old prediction against it, what survives
    /// (`TxferPredictionData`), and the commands it acknowledged are done with.
    fn on_new_frame(&mut self, inp: &PredictInputs<'_>, frame: &Frame) {
        let ack = inp.incoming_acknowledged;
        let predicted_state = match &self.predicted[(ack & UPDATE_MASK) as usize] {
            Some((s, st)) if *s == ack => Some(st.clone()),
            _ => None,
        };
        if let (Some(cd), true) = (
            frame.clientdata.as_ref(),
            self.is_predicted(inp.intermission),
        ) {
            self.check_prediction_error(ack, cd.origin, cd.velocity, inp.remote_is_local);
        }
        // `HUD_TxferPredictionData`: what the server never sends is kept from the prediction.
        // If `ack` is not in the prediction ring (e.g. packet loss or initial frames), retain
        // `i_step_left` and non-wire state while deferring `fl_time_step_sound` to the server.
        if let Some(st) = predicted_state.as_ref() {
            self.carried = Some(st.carried());
        } else if let Some(carried) = self.carried.as_mut() {
            carried.fl_time_step_sound = None;
        }

        while let Some(front) = self.cmds.front() {
            match front.sequence {
                Some(s) if s <= ack => {
                    self.last_acked_time = front.created_at;
                    self.cmds.pop_front();
                }
                _ => break,
            }
        }
    }

    /// `CL_CheckPredictionError`.
    fn check_prediction_error(
        &mut self,
        ack: u32,
        server_origin: Vec3,
        server_velocity: Vec3,
        remote_is_local: bool,
    ) {
        let Some(predicted) = self.predicted_origin(ack) else {
            return;
        };
        let velocity_error = self
            .predicted_velocity(ack)
            .map_or(0.0, |v| (server_velocity - v).length());
        let delta = server_origin - predicted;
        let dist = delta.length();
        let teleport = dist > MAX_PREDICTION_ERROR;
        if teleport {
            // A teleport or something, or a paused game.
            self.out.prediction_error = Vec3::ZERO;
            self.smooth_error = Vec3::ZERO;
            self.correction_time = 0.0;
        } else {
            self.predicted_origins[(ack & UPDATE_MASK) as usize] = Some((ack, server_origin));
            self.out.prediction_error = delta;
            // GoldSrc checks for single player; Xash3D for a local server.
            if dist > MIN_CORRECTION_DISTANCE && !remote_is_local {
                let smooth =
                    if !self.settings.smoothtime.is_finite() || self.settings.smoothtime <= 0.0 {
                        0.1
                    } else {
                        self.settings.smoothtime.min(10.0)
                    };
                // Fold any still-decaying offset so consecutive corrections stay continuous.
                let remaining = if self.correction_time > 0.0 {
                    self.smooth_error * (self.correction_time / smooth).clamp(0.0, 1.0)
                } else {
                    Vec3::ZERO
                };
                self.smooth_error = remaining + delta;
                self.correction_time = smooth;
            }
        }
        if self.checks.len() >= CHECK_LOG_CAPACITY {
            self.checks.pop_front();
        }
        self.checks.push_back(PredictionCheck {
            ack,
            error: dist,
            velocity_error,
            teleport,
        });
    }

    /// `CL_PredictMovement(repredicting = false)`.
    fn predict(&mut self, inp: &PredictInputs<'_>, frame: &Frame, frametime: f32) {
        // A paused game stands still: the server runs no command, so there is nothing to
        // replay, and the prediction keeps the state it last had (`cl.paused`).
        if self.paused {
            return;
        }
        let ack = inp.incoming_acknowledged;
        // "net hasn't delivered packets in a long time"
        if inp.outgoing_sequence.wrapping_sub(ack) >= UPDATE_MASK || inp.intermission {
            return;
        }
        let local = u16::from(inp.playernum) + 1;
        let Some(base) = LocalState::from_frame(frame, local, self.carried.as_ref()) else {
            self.out.predicted = false;
            return;
        };

        if !self.is_predicted(inp.intermission) || self.world.is_none() {
            // The server's word: `CL_PredictMovement` copies the frame's clientdata.
            self.set_from_server(&base);
            return;
        }

        let world = self.world.clone();
        let coll: &WorldCollision = world.as_deref().unwrap_or(&NO_COLLISION);
        let physents = build_physents(
            inp,
            frame,
            coll,
            world.is_some(),
            self.settings.solid_players,
            base.origin,
            self.out.lastground,
        );
        let ctx = RunCtx {
            coll,
            physents: &physents,
            player_index: i32::from(inp.playernum),
            multiplayer: inp.max_clients > 1,
            movevars: inp.movevars,
        };

        let mut time = frame.time;
        let mut from = base.clone();
        let mut prev = base.clone();
        let mut prev_time = self.last_acked_time;
        let mut to_time = self.last_acked_time;
        let mut ran = false;
        let mut lastground = self.out.lastground;
        for i in 0..self.cmds.len() {
            let (cmd, cmd_seq, runfuncs, random_seed, created_at) = {
                let c = &self.cmds[i];
                let is_new = !c.processed && c.cmd_seq > self.last_processed_cmd_seq;
                (
                    c.cmd.clone(),
                    c.cmd_seq,
                    is_new,
                    c.random_seed,
                    c.created_at,
                )
            };
            let to = self.run_usercmd(
                &ctx,
                &from,
                &cmd,
                cmd_seq,
                runfuncs,
                random_seed,
                &mut time,
                &mut lastground,
            );
            if let Some(seq) = self.cmds[i].sequence {
                let slot = (seq & UPDATE_MASK) as usize;
                self.predicted_origins[slot] = Some((seq, to.origin));
                self.predicted[slot] = Some((seq, to.clone()));
            }
            self.cmds[i].processed = true;
            if cmd_seq > self.last_processed_cmd_seq {
                self.last_processed_cmd_seq = cmd_seq;
            }
            prev = std::mem::replace(&mut from, to);
            prev_time = to_time;
            to_time = created_at;
            ran = true;
        }
        let to = from;
        if !ran {
            // Nothing is in flight: the server's state stands.
            self.set_from_server(&base);
            return;
        }
        self.out.lastground = lastground;
        self.finish(inp, &prev, &to, prev_time, to_time, frametime);
    }

    /// `cl.simorg` and the rest from the server's frame.
    fn set_from_server(&mut self, s: &LocalState) {
        self.out.predicted = false;
        self.out.simorg = s.origin;
        self.out.simvel = s.velocity;
        self.out.punchangle = s.punchangle;
        self.out.viewheight = s.view_ofs;
        self.out.usehull = s.usehull;
        self.out.waterlevel = s.waterlevel;
        self.out.watertype = s.watertype;
        self.out.flags = s.flags;
        self.out.effects = s.effects;
        self.out.angles = s.angles;
        self.out.onground = if s.flags & FL_ONGROUND != 0 {
            s.onground
        } else {
            -1
        };
        self.out.moving = false;
        self.out.teleported = false;
        self.out.viewmodel = s.weapon.viewmodel;
        self.out.weapon = s.weapon.clone();
        self.out.holding_shield = s.iuser[2] & PLAYER_HOLDING_SHIELD != 0;
        self.smooth_error = Vec3::ZERO;
        self.correction_time = 0.0;
    }

    /// The end of `CL_PredictMovement`: a blend between the last two states by the time since
    /// the last-but-one command was made, the ground, and the smoothing of a correction.
    fn finish(
        &mut self,
        inp: &PredictInputs<'_>,
        from: &LocalState,
        to: &LocalState,
        from_time: f64,
        to_time: f64,
        frametime: f32,
    ) {
        let f = if to_time != from_time {
            ((inp.now - from_time) / (to_time - from_time)).clamp(0.0, 1.0) as f32
        } else {
            1.0
        };
        let teleported = player_teleported(from, to, inp.max_velocity);
        self.out.predicted = true;
        self.out.teleported = teleported;
        if teleported {
            self.out.simvel = to.velocity;
            self.out.simorg = to.origin;
            self.out.punchangle = to.punchangle;
            self.out.viewheight = to.view_ofs;
        } else {
            self.out.simorg = from.origin.lerp(to.origin, f);
            self.out.simvel = from.velocity.lerp(to.velocity, f);
            self.out.punchangle = from.punchangle.lerp(to.punchangle, f);
            self.out.viewheight = if from.usehull == to.usehull {
                from.view_ofs.lerp(to.view_ofs, f)
            } else {
                to.view_ofs
            };
        }
        self.out.waterlevel = to.waterlevel;
        self.out.watertype = to.watertype;
        self.out.flags = to.flags;
        self.out.effects = to.effects;
        self.out.angles = to.angles;
        self.out.usehull = to.usehull;
        self.out.viewmodel = to.weapon.viewmodel;
        self.out.weapon = to.weapon.clone();
        self.out.holding_shield = to.iuser[2] & PLAYER_HOLDING_SHIELD != 0;

        if to.flags & FL_ONGROUND != 0 {
            self.out.onground = self.out.lastground;
            self.out.moving = false;
            let ground = u16::try_from(self.out.lastground)
                .ok()
                .and_then(|n| inp.entities.and_then(|e| e.get(n)));
            if let Some(ent) = ground {
                let delta = ent.curstate.origin - ent.prevstate.origin;
                let dx = delta.x;
                let dy = delta.y;
                if (dx * dx + dy * dy).sqrt() > 0.0 {
                    self.correction_time = 0.0;
                    self.smooth_error = Vec3::ZERO;
                    self.out.moving = true;
                } else if delta.z != 0.0 && self.out.lastground <= i32::from(inp.max_clients) {
                    self.correction_time = 0.0;
                    self.smooth_error = Vec3::ZERO;
                }
            }
        } else {
            self.out.onground = -1;
            self.out.moving = false;
        }

        if self.correction_time > 0.0
            && !self.settings.nosmooth
            && self.settings.smoothtime.is_finite()
            && self.settings.smoothtime != 0.0
        {
            // Only decay the timer once per frame.
            self.correction_time -= if frametime.is_finite() {
                frametime.max(0.0)
            } else {
                0.0
            };
            // Make sure smoothtime is positive and bounded.
            let smooth = if !self.settings.smoothtime.is_finite() || self.settings.smoothtime <= 0.0
            {
                0.1
            } else {
                self.settings.smoothtime.min(10.0)
            };
            self.correction_time = self.correction_time.clamp(0.0, smooth);
            // GoldSrc offset decay: subtract `smooth_error * (correction_time / smooth)` so the
            // visual correction blends linearly to zero while keeping local movement 100% crisp.
            let decay = self.correction_time / smooth;
            self.out.simorg -= self.smooth_error * decay;
            if self.correction_time == 0.0 {
                self.smooth_error = Vec3::ZERO;
            }
        }
    }

    /// `CL_RunUsercmd`: one command from `from`; a long one is run as halves.
    #[allow(clippy::too_many_arguments)]
    fn run_usercmd(
        &mut self,
        ctx: &RunCtx<'_>,
        from: &LocalState,
        cmd: &GoldSrcUserCmd,
        cmd_seq: u64,
        runfuncs: bool,
        random_seed: u32,
        time: &mut f64,
        lastground: &mut i32,
    ) -> LocalState {
        let mut state = from.clone();
        for (idx, step) in split_usercmd(cmd).into_iter().enumerate() {
            state = self.run_step(
                ctx,
                &state,
                &step,
                cmd_seq,
                runfuncs && idx == 0,
                random_seed,
                time,
                lastground,
            );
        }
        state
    }

    /// One command of at most 50 ms: setup, `PM_Move`, finish, client weapon prediction (`cl_lw`),
    /// timer decay, and advancing time.
    #[allow(clippy::too_many_arguments)]
    fn run_step(
        &mut self,
        ctx: &RunCtx<'_>,
        from: &LocalState,
        cmd: &GoldSrcUserCmd,
        cmd_seq: u64,
        runfuncs: bool,
        random_seed: u32,
        time: &mut f64,
        lastground: &mut i32,
    ) -> LocalState {
        if self.record_steps {
            self.steps.push((cmd.msec, cmd.impulse));
        }
        let old_buttons = from.oldbuttons as u16;
        let mut to = from.clone();
        let mut pm = setup_pmove(ctx, from, cmd, runfuncs, *time);
        // Mirror `SV_CheckMovingGround`: fold/clear transient `basevelocity` when `FL_BASEVELOCITY` is unset.
        if pm.flags & FL_BASEVELOCITY == 0 {
            pm.velocity += pm.basevelocity * (pm.frametime * 0.5 + 1.0);
            pm.basevelocity = Vec3::ZERO;
        }
        pm.flags &= !FL_BASEVELOCITY;
        {
            let mut world = ClientPmWorld {
                coll: ctx.coll,
                physents: ctx.physents,
                rng: &mut self.rng,
                now: self.now,
                cmd_seq,
                runfuncs,
                last_step_emitted_seq: &mut self.last_step_emitted_seq,
                sounds: &mut self.sounds,
            };
            pm_move(&mut pm, &mut self.pm_shared, &mut world, false);
        }
        finish_pmove(&pm, &mut to);
        *lastground = match usize::try_from(pm.onground) {
            Ok(i) if i > 0 && i < ctx.physents.num_physents() => ctx
                .physents
                .physent(pm.onground)
                .map_or(pm.onground, |p| p.info),
            _ => pm.onground,
        };
        if to.deadflag == 0 && to.health > 0.0 && to.iuser[0] == 0 {
            let on_ground = to.flags & FL_ONGROUND != 0;
            let ducking = to.flags & FL_DUCKING != 0;
            let mut weapon_extras = std::mem::take(&mut to.weapon_extras);
            predict_weapon_step_ex(
                &mut to,
                &mut weapon_extras,
                cmd,
                old_buttons,
                random_seed,
                on_ground,
                ducking,
                runfuncs,
                self.cl_lw,
                &mut self.weapon_events,
                &mut self.sounds,
                &mut self.view_anims,
            );
            to.weapon_extras = weapon_extras;
        }
        // `pfnPostRunCmd`: decay timers after `ItemPostFrame`.
        to.weapon.post_run_cmd(cmd.msec);
        *time += f64::from(cmd.msec) / 1000.0;
        to
    }
}

/// What a replay shares between its commands.
struct RunCtx<'a> {
    coll: &'a WorldCollision,
    physents: &'a PmPhysEnts,
    player_index: i32,
    multiplayer: bool,
    movevars: MoveVars,
}

/// `CL_PlayerTeleported`: the command moved the player further than `maxvelocity` allows in a
/// frame. Both lengths are `int` in the source (truncated).
fn player_teleported(from: &LocalState, to: &LocalState, max_velocity: f32) -> bool {
    let delta = to.origin - from.origin;
    let maxlen = (max_velocity * (1.0 / GAME_FPS)) as i32;
    let len = delta.length() as i32;
    len > maxlen
}

/// `CL_SetupPMove`: the movement's state from the player's.
fn setup_pmove(
    ctx: &RunCtx<'_>,
    from: &LocalState,
    cmd: &GoldSrcUserCmd,
    runfuncs: bool,
    time: f64,
) -> PlayerMove {
    PlayerMove {
        player_index: ctx.player_index,
        multiplayer: ctx.multiplayer,
        runfuncs,
        // `pmove->time = time * 1000.0f` (a float).
        time: (time * 1000.0) as f32,
        frametime: (f64::from(cmd.msec) * 0.001) as f32,
        origin: from.origin,
        angles: from.angles,
        oldangles: from.angles,
        velocity: from.velocity,
        basevelocity: from.basevelocity,
        view_ofs: from.view_ofs,
        movedir: from.movedir,
        fl_duck_time: from.fl_duck_time as f32,
        b_in_duck: from.b_in_duck,
        usehull: from.usehull,
        fl_time_step_sound: from.fl_time_step_sound,
        i_step_left: from.i_step_left,
        fl_fall_velocity: from.fl_fall_velocity,
        fl_swim_time: from.fl_swim_time as f32,
        punchangle: from.punchangle,
        effects: from.effects,
        flags: from.flags,
        gravity: from.gravity,
        friction: from.friction,
        oldbuttons: from.oldbuttons,
        waterjumptime: from.waterjumptime as f32,
        dead: from.health <= 0.0,
        deadflag: from.deadflag,
        spectator: 0,
        movetype: from.movetype,
        onground: from.onground,
        waterlevel: from.waterlevel,
        watertype: from.watertype,
        oldwaterlevel: from.waterlevel,
        maxspeed: ctx.movevars.maxspeed,
        clientmaxspeed: from.maxspeed,
        iuser1: from.iuser[0],
        iuser2: from.iuser[1],
        iuser3: from.iuser[2],
        iuser4: from.iuser[3],
        fuser1: from.fuser[0],
        fuser2: from.fuser[1],
        fuser3: from.fuser[2],
        fuser4: from.fuser[3],
        vuser1: from.vuser[0],
        vuser2: from.vuser[1],
        vuser3: from.vuser[2],
        vuser4: from.vuser[3],
        cmd: PmCmd {
            msec: cmd.msec,
            viewangles: cmd.viewangles,
            forwardmove: cmd.forwardmove,
            sidemove: cmd.sidemove,
            upmove: cmd.upmove,
            buttons: cmd.buttons,
            impulse: cmd.impulse,
        },
        movevars: ctx.movevars,
        server: false,
        ..PlayerMove::default()
    }
}

/// `CL_FinishPMove`. Quirks kept: `flDuckTime`, `flSwimTime` and `waterjumptime` are stored as
/// `int` (truncated); `oldbuttons` is the command's buttons.
fn finish_pmove(pm: &PlayerMove, to: &mut LocalState) {
    to.flags = pm.flags;
    to.b_in_duck = pm.b_in_duck;
    to.fl_time_step_sound = pm.fl_time_step_sound;
    to.fl_duck_time = pm.fl_duck_time as i32;
    to.fl_swim_time = pm.fl_swim_time as i32;
    to.waterjumptime = pm.waterjumptime as i32;
    to.watertype = pm.watertype;
    to.waterlevel = pm.waterlevel;
    to.maxspeed = pm.clientmaxspeed;
    to.deadflag = pm.deadflag;
    to.velocity = pm.velocity;
    to.view_ofs = pm.view_ofs;
    to.origin = pm.origin;
    to.angles = pm.angles;
    to.basevelocity = pm.basevelocity;
    to.movedir = pm.movedir;
    to.punchangle = pm.punchangle;
    to.oldbuttons = i32::from(pm.cmd.buttons);
    to.friction = pm.friction;
    to.movetype = pm.movetype;
    to.onground = pm.onground;
    to.effects = pm.effects;
    to.usehull = pm.usehull;
    to.i_step_left = pm.i_step_left;
    to.fl_fall_velocity = pm.fl_fall_velocity;
    to.iuser = [pm.iuser1, pm.iuser2, pm.iuser3, pm.iuser4];
    to.fuser = [pm.fuser1, pm.fuser2, pm.fuser3, pm.fuser4];
    to.vuser = [pm.vuser1, pm.vuser2, pm.vuser3, pm.vuser4];
}

/// `CL_SetSolidEntities`, `CL_AddLinksToPmove` and `CL_SetSolidPlayers`: the world, then the
/// solid entities of the frame (`physents`), then the other players where they are drawn (or at
/// their authoritative frame origin while stacked on top for boost/runboost stability), and
/// `visents` for `PM_TraceLine`.
pub fn build_physents(
    inp: &PredictInputs<'_>,
    frame: &Frame,
    coll: &WorldCollision,
    has_world: bool,
    solid_players: bool,
    base_origin: Vec3,
    lastground: i32,
) -> PmPhysEnts {
    const EF_NODRAW: i32 = 1 << 7;
    let mut out = PmPhysEnts::default();
    out.push_physent(world_physent(has_world.then_some(coll)));
    out.push_visent(world_physent(has_world.then_some(coll)));
    let local = u16::from(inp.playernum) + 1;
    let max_clients = u16::from(inp.max_clients);

    for fe in &frame.entities {
        let state = &fe.state;
        let number = state.number;
        // Players are added below, at their drawn/boost positions.
        if (1..=max_clients).contains(&number) {
            continue;
        }
        if state.modelindex == 0 {
            continue;
        }
        let Some(name) = inp.precache.model(state.modelindex) else {
            continue;
        };
        let Some(kind) = ModelKind::from_name(name) else {
            continue;
        };
        // An entity the local player owns (its own shots) is not in its way.
        if state.owner != 0 && state.owner == local {
            continue;
        }
        let skin = i32::from(state.skin);
        let brush = match (
            kind,
            name.strip_prefix('*').and_then(|n| n.parse::<usize>().ok()),
        ) {
            (ModelKind::Brush, Some(m)) => Some(m),
            (ModelKind::Brush, None) if state.modelindex == 1 => Some(0),
            _ => None,
        };
        let model = match brush {
            Some(m) if has_world && m < coll.model_count() => PhysModel::Brush(m),
            Some(_) | None if matches!(state.solid, SOLID_BSP | SOLID_NOT) => PhysModel::Other,
            _ => PhysModel::None,
        };
        let (mins, maxs) = match state.solid {
            SOLID_BSP | SOLID_NOT => (Vec3::ZERO, Vec3::ZERO),
            _ => (state.mins, state.maxs),
        };
        let (model_mins, model_maxs) = match model {
            PhysModel::Brush(m) => coll.model_bounds(m).unwrap_or((Vec3::ZERO, Vec3::ZERO)),
            _ => (Vec3::ZERO, Vec3::ZERO),
        };
        let pe = PhysEnt {
            view: PhysEntView {
                info: i32::from(number),
                player: 0,
                origin: state.origin,
                angles: state.angles,
                mins,
                maxs,
                solid: i32::from(state.solid),
                skin,
                rendermode: i32::from(state.rendermode),
                movetype: i32::from(state.movetype),
                is_brush_model: matches!(model, PhysModel::Brush(_)),
                model_mins,
                model_maxs,
            },
            model,
        };

        // Visible entities (including non-solid props/models) populate `visents` for `PM_TraceLine`.
        if (state.effects & (EF_NODRAW as u32)) == 0
            && out.num_visents() + usize::from(inp.max_clients) < MAX_PHYSENTS
            && !(state.mins.z == 0.0 && state.maxs.z == 1.0)
        {
            out.push_visent(pe.clone());
        }

        if state.solid == SOLID_TRIGGER || (state.solid == SOLID_NOT && skin >= CONTENTS_EMPTY) {
            continue;
        }
        if !matches!(
            state.solid,
            SOLID_BSP | SOLID_BBOX | SOLID_SLIDEBOX | SOLID_NOT
        ) {
            continue;
        }
        // A dead body.
        if state.mins.z == 0.0 && state.maxs.z == 1.0 {
            continue;
        }
        // Can't collide with a zeroed hull.
        if state.mins == Vec3::ZERO && state.maxs == Vec3::ZERO {
            continue;
        }
        // A brush model the map does not have has no hull: nothing to collide with.
        if kind == ModelKind::Brush && model == PhysModel::Other {
            continue;
        }
        if state.solid == SOLID_NOT && skin == CONTENTS_LADDER {
            if out.num_moveents() < MAX_MOVEENTS {
                out.push_moveent(pe);
            }
        } else if out.num_physents() + usize::from(inp.max_clients) < MAX_PHYSENTS {
            // Slots are reserved for all the clients.
            out.push_physent(pe);
        }
    }

    for pose in inp.poses {
        let Some(fe) = frame.entity(pose.number) else {
            continue;
        };
        let state = &fe.state;
        if state.modelindex == 0 || state.solid == SOLID_NOT {
            // Not present, or a dead body.
            continue;
        }
        let hull = usize::from(state.usehull).min(PM_PLAYER_MINS.len() - 1);
        let (mins, maxs) =
            if state.solid == SOLID_BBOX && state.mins != Vec3::ZERO && state.maxs != Vec3::ZERO {
                (state.mins, state.maxs)
            } else {
                (PM_PLAYER_MINS[hull], PM_PLAYER_MAXS[hull])
            };
        // When standing on or jumping onto a live player's head (boost/runboost), collide
        // against the server's latest `state.origin` so `ex_interp` lag does not drop the
        // boosted player off a moving teammate.
        let stacked_on_player = lastground == i32::from(pose.number)
            || (base_origin.z >= state.origin.z + 36.0
                && (base_origin.x - state.origin.x).abs() <= 34.0
                && (base_origin.y - state.origin.y).abs() <= 34.0);
        let player_origin = if stacked_on_player {
            state.origin
        } else {
            pose.origin
        };
        let pe = PhysEnt {
            view: PhysEntView {
                info: i32::from(pose.number),
                player: i32::from(pose.number),
                origin: player_origin,
                angles: pose.angles,
                mins,
                maxs,
                solid: i32::from(state.solid),
                skin: i32::from(state.skin),
                rendermode: i32::from(state.rendermode),
                movetype: i32::from(state.movetype),
                is_brush_model: false,
                model_mins: Vec3::ZERO,
                model_maxs: Vec3::ZERO,
            },
            model: PhysModel::None,
        };
        if (state.effects & (EF_NODRAW as u32)) == 0 && out.num_visents() < MAX_PHYSENTS {
            out.push_visent(pe.clone());
        }
        if solid_players && out.num_physents() < MAX_PHYSENTS {
            out.push_physent(pe);
        }
    }
    out
}

/// The world as the movement sees it: the physents of the frame and the callbacks.
struct ClientPmWorld<'a> {
    coll: &'a WorldCollision,
    physents: &'a PmPhysEnts,
    rng: &'a mut u32,
    now: f64,
    cmd_seq: u64,
    runfuncs: bool,
    last_step_emitted_seq: &'a mut u64,
    sounds: &'a mut Vec<PredictedSound>,
}

fn to_pm_trace(t: PmTraceResult) -> PmTrace {
    PmTrace {
        allsolid: t.allsolid,
        startsolid: t.startsolid,
        inopen: t.inopen,
        inwater: t.inwater,
        fraction: t.fraction,
        endpos: t.endpos,
        plane_normal: t.plane_normal,
        plane_dist: t.plane_dist,
        ent: t.ent,
        deltavelocity: Vec3::ZERO,
        hitgroup: t.hitgroup,
    }
}

/// A xorshift step: the client's own stream of `RandomLong` (the server's and the client's
/// streams are independent in the original too: only the variant of a footstep sound).
fn random_in(state: &mut u32, low: i32, high: i32) -> i32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    if high <= low {
        return low;
    }
    let span = (i64::from(high) - i64::from(low) + 1) as u64;
    (i64::from(low) + i64::from(x) % span as i64) as i32
}

impl PmWorld for ClientPmWorld<'_> {
    fn player_trace(
        &mut self,
        start: Vec3,
        end: Vec3,
        usehull: i32,
        trace_flags: i32,
        ignore_pe: i32,
    ) -> PmTrace {
        if !in_world(start) || !in_world(end) {
            return to_pm_trace(PmTraceResult::miss(if in_world(end) {
                end
            } else {
                Vec3::ZERO
            }));
        }
        to_pm_trace(physent::player_trace(
            self.coll,
            self.physents.physents_slice(),
            start,
            end,
            usehull,
            trace_flags,
            ignore_pe,
        ))
    }

    fn test_player_position(&mut self, pm_origin: Vec3, pos: Vec3, usehull: i32) -> (i32, PmTrace) {
        if !in_world(pm_origin) || !in_world(pos) {
            return (-1, to_pm_trace(PmTraceResult::miss(Vec3::ZERO)));
        }
        let (ent, trace) = physent::test_player_position(
            self.coll,
            self.physents.physents_slice(),
            pm_origin,
            pos,
            usehull,
        );
        (ent, to_pm_trace(trace))
    }

    fn point_contents(&mut self, p: Vec3) -> (i32, i32) {
        if !in_world(p) {
            return (CONTENTS_EMPTY, CONTENTS_EMPTY);
        }
        physent::point_contents(self.coll, self.physents.physents_slice(), p)
    }

    fn num_moveents(&self) -> usize {
        self.physents.num_moveents()
    }

    fn ladder_contains(&mut self, moveent: usize, origin: Vec3, usehull: i32) -> bool {
        if !in_world(origin) {
            return false;
        }
        self.physents
            .moveent_at(moveent)
            .is_some_and(|m| physent::ladder_contains(self.coll, m, origin, usehull))
    }

    fn moveent_bounds(&self, moveent: usize) -> (Vec3, Vec3) {
        self.physents
            .moveent(moveent)
            .map_or((Vec3::ZERO, Vec3::ZERO), |m| (m.model_mins, m.model_maxs))
    }

    fn trace_model(&mut self, moveent: usize, start: Vec3, end: Vec3) -> (f32, Vec3) {
        if !in_world(start) || !in_world(end) {
            return (1.0, Vec3::ZERO);
        }
        match self.physents.moveent_at(moveent) {
            Some(pe) => physent::trace_model(self.coll, pe, start, end),
            None => (1.0, Vec3::ZERO),
        }
    }

    /// `PM_CL_TraceTexture` (Xash3D FWGS `engine/client/cl_pmove.c`, read 2026-11-25): traces
    /// the surface under `start..end` on physent `ground` (world or brush submodel).
    fn trace_texture(&mut self, ground: i32, start: Vec3, end: Vec3) -> Option<String> {
        if !in_world(start) || !in_world(end) {
            return None;
        }
        physent::trace_texture(
            self.coll,
            self.physents.physents_slice(),
            ground,
            start,
            end,
        )
    }

    fn play_sound(
        &mut self,
        channel: i32,
        sample: &str,
        volume: f32,
        attenuation: f32,
        flags: i32,
        pitch: i32,
    ) {
        // `PM_PlaySound` plays through the world even when `runfuncs` is off in places (the
        // water code); a replayed command must not play it again, and footsteps only emit once
        // for strictly newer commands (`cmd_seq > last_step_emitted_seq`).
        if self.runfuncs {
            if crate::sound::is_player_footstep_sound(sample) {
                if self.cmd_seq <= *self.last_step_emitted_seq {
                    return;
                }
                *self.last_step_emitted_seq = self.cmd_seq;
            }
            if self.sounds.len() >= MAX_PENDING_SOUNDS {
                self.sounds.remove(0);
            }
            self.sounds.push(PredictedSound {
                channel,
                sample: sample.to_string(),
                volume,
                attenuation,
                flags,
                pitch,
            });
        }
    }

    fn random_long(&mut self, low: i32, high: i32) -> i32 {
        random_in(self.rng, low, high)
    }

    fn sys_float_time(&mut self) -> f64 {
        self.now
    }

    fn physent_by_info(&self, info: i32) -> Option<(Vec3, Vec3)> {
        (0..self.physents.num_physents())
            .filter_map(|i| self.physents.physent(i as i32))
            .find(|pe| pe.info == info)
            .map(|pe| (pe.origin, pe.angles))
    }

    fn physent_is_player(&self, ent: i32) -> bool {
        self.physents.physent(ent).is_some_and(|pe| pe.player != 0)
    }

    fn physent_has_model(&self, ent: i32) -> bool {
        self.physents
            .physent(ent)
            .is_some_and(|pe| pe.is_brush_model)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(msec: u8) -> GoldSrcUserCmd {
        GoldSrcUserCmd {
            msec,
            impulse: 7,
            weaponselect: 3,
            ..GoldSrcUserCmd::default()
        }
    }

    #[test]
    fn a_short_command_is_not_split() {
        let steps = split_usercmd(&cmd(50));
        assert_eq!(steps.len(), 1);
        assert_eq!((steps[0].msec, steps[0].impulse), (50, 7));
    }

    #[test]
    fn a_long_command_is_halved_and_only_the_first_half_keeps_the_impulse() {
        let steps = split_usercmd(&cmd(100));
        let got: Vec<_> = steps
            .iter()
            .map(|c| (c.msec, c.impulse, c.weaponselect))
            .collect();
        assert_eq!(got, vec![(50, 7, 3), (50, 0, 0)]);
        // 255 is halved three times, an odd millisecond is lost at every level.
        let steps = split_usercmd(&cmd(255));
        assert!(steps.iter().all(|c| c.msec == 31));
        assert_eq!(steps.len(), 8);
        assert_eq!(steps.iter().filter(|c| c.impulse != 0).count(), 1);
    }

    #[test]
    fn gap_111_pump_time_decays_like_the_other_timers_and_keeps_its_idle_sentinel() {
        // HUD_PostRunCmd's weapon think (client.dll `0x10013d10`): `m_flPumpTime` is lowered by
        // `msec / 1000` and floored at -0.001, except `-9999.0` which is left alone.
        let mut w = WeaponState::default();
        w.weapons.insert(
            25,
            GoldSrcWeaponData {
                m_fl_pump_time: 0.025,
                ..GoldSrcWeaponData::default()
            },
        );
        w.weapons.insert(
            21,
            GoldSrcWeaponData {
                m_fl_pump_time: PUMP_TIME_IDLE,
                ..GoldSrcWeaponData::default()
            },
        );
        w.post_run_cmd(10);
        assert!((w.weapons[&25].m_fl_pump_time - 0.015).abs() < 1e-6);
        w.post_run_cmd(10);
        w.post_run_cmd(10);
        w.post_run_cmd(10);
        assert_eq!(w.weapons[&25].m_fl_pump_time, -0.001, "floored, not negative drift");
        assert_eq!(w.weapons[&21].m_fl_pump_time, PUMP_TIME_IDLE);
        // A timer already below its floor is raised to it (the original clamps after the
        // subtraction without testing the old value).
        w.weapons.get_mut(&25).unwrap().m_fl_time_weapon_idle = -5.0;
        w.post_run_cmd(10);
        assert_eq!(w.weapons[&25].m_fl_time_weapon_idle, -0.001);
    }

    #[test]
    fn gap_233_movedir_survives_a_server_frame_through_the_carried_state() {
        // `HUD_TxferPredictionData` (client.dll `0x100498a0`) never touches `movedir`: the
        // persistent client `playermove_t` keeps it for the water jump that follows.
        let frame = Frame {
            sequence: 1,
            valid: true,
            clientdata: Some(cs_proto48::delta::GoldSrcClientData {
                waterjumptime: 2000,
                ..cs_proto48::delta::GoldSrcClientData::default()
            }),
            ..Frame::default()
        };
        let mut state = LocalState::from_frame(&frame, 1, None).expect("clientdata present");
        assert_eq!(state.movedir, Vec3::ZERO, "nothing carried yet");
        state.movedir = Vec3::new(0.6, -0.8, 0.0);
        let carried = state.carried();
        let next = LocalState::from_frame(&frame, 1, Some(&carried)).unwrap();
        assert_eq!(next.movedir, Vec3::new(0.6, -0.8, 0.0));
        assert_eq!(next.waterjumptime, 2000);
    }

    #[test]
    fn weapon_timers_run_down_to_their_floors() {
        let mut w = WeaponState {
            next_attack: 0.015,
            weapon_id: 7,
            ..WeaponState::default()
        };
        w.weapons.insert(
            7,
            GoldSrcWeaponData {
                m_fl_next_primary_attack: 0.5,
                m_fl_next_secondary_attack: 0.004,
                m_fl_time_weapon_idle: -0.0005,
                m_fl_next_reload: 0.0,
                m_f_next_aim_bonus: -0.99,
                ..GoldSrcWeaponData::default()
            },
        );
        w.post_run_cmd(10);
        assert!((w.next_attack - 0.005).abs() < 1e-6);
        assert!(!w.can_attack());
        w.post_run_cmd(10);
        w.post_run_cmd(10);
        // Floors: -0.001 for the player's timer.
        assert_eq!(w.next_attack, -0.001);
        let d = &w.weapons[&7];
        assert!((d.m_fl_next_primary_attack - 0.47).abs() < 1e-5);
        assert_eq!(d.m_fl_next_secondary_attack, -0.001);
        assert_eq!(d.m_fl_time_weapon_idle, -0.001);
        assert_eq!(d.m_f_next_aim_bonus, -1.0);
    }

    #[test]
    fn the_teleport_test_uses_whole_units() {
        let from = LocalState::default();
        let at = |x: f32| LocalState {
            origin: Vec3::new(x, 0.0, 0.0),
            ..LocalState::default()
        };
        // maxvelocity 2000 at 20 fps: 100 units.
        assert!(!player_teleported(&from, &at(100.9), 2000.0));
        assert!(player_teleported(&from, &at(101.0), 2000.0));
    }

    #[test]
    fn random_stays_in_range() {
        let mut s = 1;
        for _ in 0..1000 {
            let v = random_in(&mut s, 2, 5);
            assert!((2..=5).contains(&v));
        }
    }

    #[test]
    fn finish_uses_to_state_when_timestamps_match_and_survives_non_finite_smooth() {
        let mut p = Predictor::new();
        p.smooth_error = Vec3::new(10.0, 0.0, 0.0);
        p.correction_time = 0.05;
        p.settings.smoothtime = f32::INFINITY;
        let from = LocalState {
            origin: Vec3::new(10.0, 0.0, 0.0),
            ..LocalState::default()
        };
        let to = LocalState {
            origin: Vec3::new(20.0, 0.0, 0.0),
            ..LocalState::default()
        };
        let precache = PrecacheTables::default();
        let inp = PredictInputs {
            now: 5.0,
            incoming_acknowledged: 1,
            outgoing_sequence: 2,
            frame: None,
            playernum: 0,
            max_clients: 16,
            precache: &precache,
            movevars: MoveVars::default(),
            max_velocity: 2000.0,
            poses: &[],
            entities: None,
            remote_is_local: false,
            intermission: false,
        };
        p.finish(&inp, &from, &to, 5.0, 5.0, f32::NAN);
        assert_eq!(p.prediction().simorg, Vec3::new(20.0, 0.0, 0.0));
        assert!(p.prediction().simorg.is_finite());
    }

    #[test]
    fn movedir_persists_through_setup_and_finish_pmove() {
        let physents = PmPhysEnts::default();
        let ctx = RunCtx {
            coll: &NO_COLLISION,
            physents: &physents,
            player_index: 0,
            multiplayer: true,
            movevars: MoveVars::default(),
        };
        let from = LocalState {
            movedir: Vec3::new(0.25, -0.5, 0.75),
            ..LocalState::default()
        };
        let cmd = GoldSrcUserCmd::default();
        let mut pm = setup_pmove(&ctx, &from, &cmd, true, 1.0);
        assert_eq!(pm.movedir, Vec3::new(0.25, -0.5, 0.75));
        pm.movedir = Vec3::new(-1.0, 2.0, 3.0);
        let mut to = LocalState::default();
        finish_pmove(&pm, &mut to);
        assert_eq!(to.movedir, Vec3::new(-1.0, 2.0, 3.0));
    }

    #[test]
    fn basevelocity_folds_once_and_does_not_accumulate_when_flag_unset() {
        let mut pred = Predictor::new();
        let physents = PmPhysEnts::default();
        let ctx = RunCtx {
            coll: &NO_COLLISION,
            physents: &physents,
            player_index: 0,
            multiplayer: true,
            movevars: MoveVars::default(),
        };
        let from = LocalState {
            basevelocity: Vec3::new(100.0, 0.0, 0.0),
            movetype: MOVETYPE_WALK,
            gravity: 1.0,
            friction: 1.0,
            maxspeed: 250.0,
            ..LocalState::default()
        };
        let cmd = GoldSrcUserCmd {
            msec: 10,
            ..GoldSrcUserCmd::default()
        };
        let mut time = 1.0;
        let mut lastground = -1;
        let to1 = pred.run_step(&ctx, &from, &cmd, 1, true, 1, &mut time, &mut lastground);
        assert_eq!(to1.basevelocity, Vec3::ZERO);
        assert_eq!(to1.flags & FL_BASEVELOCITY, 0);
        assert!(
            to1.velocity.x >= 95.0,
            "first step folds basevelocity: {}",
            to1.velocity.x
        );

        let to2 = pred.run_step(&ctx, &to1, &cmd, 2, true, 2, &mut time, &mut lastground);
        assert!(
            to2.velocity.x < 120.0,
            "second step must not re-add basevelocity: {}",
            to2.velocity.x
        );
    }

    #[test]
    fn client_pm_world_trace_texture_world_and_rotated_submodel() {
        use cs_assets::bsp::{BspMap, BspModel, Face, Leaf, LightmapAtlas, Node, Plane, TexInfo};
        use cs_assets::wad::DecodedTexture;

        let bsp = BspMap {
            name: "tex_unit".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![
                Plane {
                    normal: Vec3::Z,
                    dist: 0.0,
                    plane_type: 2,
                },
                Plane {
                    normal: Vec3::X,
                    dist: 16.0,
                    plane_type: 0,
                },
            ],
            vertices_raw: vec![
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(64.0, 0.0, 0.0),
                Vec3::new(64.0, 64.0, 0.0),
                Vec3::new(0.0, 64.0, 0.0),
                Vec3::new(16.0, -32.0, 0.0),
                Vec3::new(16.0, 32.0, 0.0),
                Vec3::new(16.0, 32.0, 64.0),
                Vec3::new(16.0, -32.0, 64.0),
            ],
            visibility: Vec::new(),
            nodes: vec![
                Node {
                    plane: 0,
                    children: [-1, -1],
                    mins: [0; 3],
                    maxs: [0; 3],
                    first_face: 0,
                    num_faces: 1,
                },
                Node {
                    plane: 1,
                    children: [-1, -1],
                    mins: [0; 3],
                    maxs: [0; 3],
                    first_face: 1,
                    num_faces: 1,
                },
            ],
            texinfos: vec![
                TexInfo {
                    s_vec: Vec3::X,
                    s_shift: 0.0,
                    t_vec: Vec3::Y,
                    t_shift: 0.0,
                    miptex: 0,
                    flags: 0,
                },
                TexInfo {
                    s_vec: Vec3::Y,
                    s_shift: 0.0,
                    t_vec: Vec3::Z,
                    t_shift: 0.0,
                    miptex: 1,
                    flags: 0,
                },
            ],
            faces: vec![
                Face {
                    plane: 0,
                    plane_side: 0,
                    first_edge: 0,
                    num_edges: 4,
                    texinfo: 0,
                    styles: [0; 4],
                    lightmap_offset: -1,
                },
                Face {
                    plane: 1,
                    plane_side: 0,
                    first_edge: 4,
                    num_edges: 4,
                    texinfo: 1,
                    styles: [0; 4],
                    lightmap_offset: -1,
                },
            ],
            lighting: Vec::new(),
            clipnodes: Vec::new(),
            leafs: vec![Leaf {
                contents: CONTENTS_EMPTY,
                vis_offset: -1,
                mins: [0; 3],
                maxs: [0; 3],
                first_mark_surface: 0,
                num_mark_surfaces: 0,
                ambient_levels: [0; 4],
            }],
            mark_surfaces: Vec::new(),
            edges: vec![
                [0, 1],
                [1, 2],
                [2, 3],
                [3, 0],
                [4, 5],
                [5, 6],
                [6, 7],
                [7, 4],
            ],
            surf_edges: vec![0, 1, 2, 3, 4, 5, 6, 7],
            models: vec![
                BspModel {
                    mins: Vec3::splat(-64.0),
                    maxs: Vec3::splat(64.0),
                    origin: Vec3::ZERO,
                    head_nodes: [0, -1, -1, -1],
                    vis_leafs: 0,
                    first_face: 0,
                    num_faces: 1,
                },
                BspModel {
                    mins: Vec3::new(-16.0, -32.0, 0.0),
                    maxs: Vec3::new(16.0, 32.0, 64.0),
                    origin: Vec3::ZERO,
                    head_nodes: [1, -1, -1, -1],
                    vis_leafs: 0,
                    first_face: 1,
                    num_faces: 1,
                },
            ],
            textures: vec![
                DecodedTexture {
                    name: "{snow_01".to_string(),
                    width: 16,
                    height: 16,
                    rgba: Vec::new(),
                    alpha_test: false,
                },
                DecodedTexture {
                    name: "duct_door".to_string(),
                    width: 16,
                    height: 16,
                    rgba: Vec::new(),
                    alpha_test: false,
                },
            ],
            lightmap_atlas: LightmapAtlas {
                width: 0,
                height: 0,
                rgba: Vec::new(),
                packed_faces: 0,
            },
            render_vertices: Vec::new(),
            render_indices: Vec::new(),
            batches: Vec::new(),
        };

        let coll = WorldCollision::from_bsp(&bsp);
        let mut physents = PmPhysEnts::default();
        physents.push_physent(world_physent(Some(&coll)));
        physents.push_physent(PhysEnt {
            view: PhysEntView {
                info: 10,
                player: 0,
                origin: Vec3::new(200.0, 0.0, 0.0),
                angles: Vec3::new(0.0, 90.0, 0.0),
                mins: Vec3::ZERO,
                maxs: Vec3::ZERO,
                solid: i32::from(SOLID_BSP),
                skin: 0,
                rendermode: 0,
                movetype: 7,
                is_brush_model: true,
                model_mins: Vec3::ZERO,
                model_maxs: Vec3::ZERO,
            },
            model: PhysModel::Brush(1),
        });
        let mut rng = 1u32;
        let mut last_step_seq = 0u64;
        let mut sounds = Vec::new();
        let mut pm_world = ClientPmWorld {
            coll: &coll,
            physents: &physents,
            rng: &mut rng,
            now: 0.0,
            cmd_seq: 1,
            runfuncs: true,
            last_step_emitted_seq: &mut last_step_seq,
            sounds: &mut sounds,
        };

        assert_eq!(
            pm_world
                .trace_texture(0, Vec3::new(16.0, 16.0, 10.0), Vec3::new(16.0, 16.0, -10.0))
                .as_deref(),
            Some("{snow_01")
        );
        assert_eq!(
            pm_world
                .trace_texture(1, Vec3::new(200.0, 32.0, 32.0), Vec3::new(200.0, 0.0, 32.0))
                .as_deref(),
            Some("duct_door")
        );
        assert_eq!(
            pm_world.trace_texture(0, Vec3::new(200.0, 0.0, 10.0), Vec3::new(200.0, 0.0, -10.0)),
            None
        );
    }

    fn flat_floor_world() -> Arc<WorldCollision> {
        use cs_assets::bsp::{BspMap, BspModel, ClipNode, Leaf, LightmapAtlas, Node, Plane};
        use cs_pm::pm::consts::CONTENTS_SOLID;

        let bsp = BspMap {
            name: "flat_floor".into(),
            skyname: String::new(),
            entities: Vec::new(),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![
                // Hull 0 point floor at z = 0
                Plane {
                    normal: Vec3::Z,
                    dist: 0.0,
                    plane_type: 2,
                },
                // Hull 1 standing player floor (mins.z = -36 -> origin.z = 36)
                Plane {
                    normal: Vec3::Z,
                    dist: 36.0,
                    plane_type: 2,
                },
                // Hull 3 ducking player floor (mins.z = -18 -> origin.z = 18)
                Plane {
                    normal: Vec3::Z,
                    dist: 18.0,
                    plane_type: 2,
                },
            ],
            vertices_raw: Vec::new(),
            visibility: Vec::new(),
            nodes: vec![Node {
                plane: 0,
                children: [-1, -2],
                mins: [-4096; 3],
                maxs: [4096; 3],
                first_face: 0,
                num_faces: 0,
            }],
            texinfos: Vec::new(),
            faces: Vec::new(),
            lighting: Vec::new(),
            clipnodes: vec![
                ClipNode {
                    plane: 1,
                    children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
                },
                ClipNode {
                    plane: 2,
                    children: [CONTENTS_EMPTY as i16, CONTENTS_SOLID as i16],
                },
            ],
            leafs: vec![
                Leaf {
                    contents: CONTENTS_EMPTY,
                    vis_offset: -1,
                    mins: [0; 3],
                    maxs: [0; 3],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
                Leaf {
                    contents: CONTENTS_SOLID,
                    vis_offset: -1,
                    mins: [0; 3],
                    maxs: [0; 3],
                    first_mark_surface: 0,
                    num_mark_surfaces: 0,
                    ambient_levels: [0; 4],
                },
            ],
            mark_surfaces: Vec::new(),
            edges: Vec::new(),
            surf_edges: Vec::new(),
            models: vec![BspModel {
                mins: Vec3::new(-4096.0, -4096.0, -64.0),
                maxs: Vec3::new(4096.0, 4096.0, 512.0),
                origin: Vec3::ZERO,
                head_nodes: [0, 0, -1, 1],
                vis_leafs: 1,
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
        };
        Arc::new(WorldCollision::from_bsp(&bsp))
    }

    #[test]
    fn footstep_prediction_240fps_50ms_rtt_300ms_rhythm_zero_echo_and_silent_walk() {
        use crate::frames::FrameEntity;
        use cs_pm::pm::consts::{IN_DUCK, IN_FORWARD};
        use cs_proto48::delta::GoldSrcClientData;

        let world = flat_floor_world();
        let precache = PrecacheTables::default();
        let mv = MoveVars {
            footsteps: true,
            accelerate: 5.0,
            friction: 4.0,
            stopspeed: 75.0,
            maxspeed: 320.0,
            ..MoveVars::default()
        };

        // Simulates 3.0s at 240 FPS (720 frames) with 50 ms RTT (12 frames ack lag) + extra
        // render-only replay calls inside the RTT window. `server_step_mode`:
        // 0 = exact server flTimeStepSound, 1 = +/-6ms tick jitter, 2 = server omits timer (0).
        let simulate = |buttons: i32, forwardmove: f32, server_step_mode: u8| {
            let mut pred = Predictor::new();
            pred.set_world(Some(Arc::clone(&world)));

            // Authoritative server-side movement state running the same commands 50ms behind.
            let mut srv_state = LocalState {
                origin: Vec3::new(0.0, 0.0, 36.03125),
                velocity: Vec3::ZERO,
                view_ofs: Vec3::new(0.0, 0.0, 17.0),
                flags: FL_ONGROUND,
                movetype: MOVETYPE_WALK,
                onground: 0,
                usehull: 0,
                friction: 1.0,
                gravity: 1.0,
                maxspeed: 250.0,
                health: 100.0,
                ..LocalState::default()
            };
            let mut srv_pm_shared = pm_init(None);
            let mut srv_physents = PmPhysEnts::default();
            srv_physents.push_physent(world_physent(Some(&world)));

            let make_frame =
                |seq: u32, time: f64, st: &LocalState, step_override: Option<i32>| Frame {
                    sequence: seq,
                    valid: true,
                    time,
                    received_time: time,
                    entities: vec![FrameEntity {
                        state: GoldSrcEntityState {
                            number: 1,
                            modelindex: 1,
                            movetype: st.movetype as u8,
                            solid: 3,
                            usehull: st.usehull as u8,
                            friction: st.friction,
                            gravity: st.gravity,
                            origin: st.origin,
                            mins: Vec3::new(-16.0, -16.0, -36.0),
                            maxs: Vec3::new(16.0, 16.0, 36.0),
                            ..GoldSrcEntityState::default()
                        },
                        is_new: false,
                    }],
                    clientdata: Some(cs_proto48::delta::GoldSrcClientData {
                        origin: st.origin,
                        velocity: st.velocity,
                        view_ofs: st.view_ofs,
                        flags: st.flags as u32,
                        maxspeed: st.maxspeed,
                        health: st.health,
                        b_in_duck: i32::from(st.b_in_duck),
                        fl_duck_time: st.fl_duck_time,
                        fl_time_step_sound: step_override.unwrap_or(st.fl_time_step_sound),
                        ..cs_proto48::delta::GoldSrcClientData::default()
                    }),
                    weapon_data: Default::default(),
                };

            let fps = 240.0f64;
            let dt = 1.0 / fps;
            let rtt_frames: usize = 12; // 12 / 240s = 50.0 ms RTT
            let total_frames: usize = 720; // 3.0 seconds

            let mut in_flight: VecDeque<(u32, f64, GoldSrcUserCmd)> = VecDeque::new();
            let mut current_frame = make_frame(1, 0.0, &srv_state, None);
            let mut frame_seq = 1u32;
            let mut ack_seq = 0u32;
            let mut msec_rem = 0.0f64;
            let mut step_events: Vec<(f64, String)> = Vec::new();
            let mut replay_extra_steps = 0usize;
            let mut last_seq_seen = 0u64;
            let mut srv_rng = 7u32;
            let mut srv_last_step = 0u64;
            let mut srv_sounds = Vec::new();

            for f in 1..=total_frames {
                let now = (f as f64) * dt;
                msec_rem += dt * 1000.0;
                let msec = msec_rem.floor() as u8;
                msec_rem -= f64::from(msec);

                let usercmd = GoldSrcUserCmd {
                    msec,
                    buttons: buttons as u16,
                    forwardmove,
                    ..GoldSrcUserCmd::default()
                };
                let pkt_seq = f as u32;
                pred.set_now(now);
                pred.push_cmd(usercmd.clone());
                pred.packet_sent(pkt_seq, 1, None);
                in_flight.push_back((pkt_seq, now, usercmd));

                // Deliver delayed server frame after 50 ms RTT.
                if in_flight.len() > rtt_frames {
                    let (acked, ack_time, srv_cmd) = in_flight.pop_front().unwrap();
                    let ctx = RunCtx {
                        coll: &world,
                        physents: &srv_physents,
                        player_index: 0,
                        multiplayer: true,
                        movevars: mv,
                    };
                    let mut pm = setup_pmove(&ctx, &srv_state, &srv_cmd, true, ack_time);
                    {
                        let mut sw = ClientPmWorld {
                            coll: &world,
                            physents: &srv_physents,
                            rng: &mut srv_rng,
                            now: ack_time,
                            cmd_seq: u64::from(acked),
                            runfuncs: true,
                            last_step_emitted_seq: &mut srv_last_step,
                            sounds: &mut srv_sounds,
                        };
                        pm_move(&mut pm, &mut srv_pm_shared, &mut sw, true);
                    }
                    finish_pmove(&pm, &mut srv_state);
                    ack_seq = acked;
                    frame_seq += 1;
                    let step_override = match server_step_mode {
                        1 => Some(
                            (srv_state.fl_time_step_sound + if f % 2 == 0 { 6 } else { -6 }).max(0),
                        ),
                        2 => Some(0),
                        _ => None,
                    };
                    current_frame = make_frame(frame_seq, ack_time, &srv_state, step_override);
                }

                let inp = PredictInputs {
                    now,
                    incoming_acknowledged: ack_seq,
                    outgoing_sequence: pkt_seq + 1,
                    frame: Some(&current_frame),
                    playernum: 0,
                    max_clients: 10,
                    precache: &precache,
                    movevars: mv,
                    max_velocity: 2000.0,
                    poses: &[],
                    entities: None,
                    remote_is_local: false,
                    intermission: false,
                };
                pred.update(&inp);
                for s in pred.take_sounds() {
                    if crate::sound::is_player_footstep_sound(&s.sample) {
                        assert!(
                            pred.last_step_emitted_seq() > last_seq_seen,
                            "step emitted without advancing cmd_seq"
                        );
                        last_seq_seen = pred.last_step_emitted_seq();
                        step_events.push((now, s.sample));
                    }
                }

                // Extra render-only replay call inside the RTT window (no new usercmd): must emit 0 steps.
                pred.update(&inp);
                replay_extra_steps += pred
                    .take_sounds()
                    .into_iter()
                    .filter(|s| crate::sound::is_player_footstep_sound(&s.sample))
                    .count();
            }

            (step_events, replay_extra_steps, pred.prediction().simorg)
        };

        // 1. Running at 250 u/s for 3.0s at 240 FPS + 50 ms RTT across exact, jittered, and omitted timer modes.
        for mode in [0u8, 1, 2] {
            let (steps, replay_dups, final_org) = simulate(IN_FORWARD, 250.0, mode);
            assert_eq!(
                replay_dups, 0,
                "mode {mode}: replay must emit 0 duplicate/echo steps"
            );
            assert!(
                final_org.x > 650.0,
                "mode {mode}: runner should cover ~720u in 3s, got {}",
                final_org.x
            );
            assert!(
                (8..=10).contains(&steps.len()),
                "mode {mode}: expected ~9 footsteps in 3.0s at 300ms cadence, got {} ({steps:?})",
                steps.len()
            );

            // Check exact ~300 ms rhythm and strict alternating left ({2,4}) / right ({1,3}) feet.
            let mut prev_is_left: Option<bool> = None;
            for pair in steps.windows(2) {
                let dt_ms = (pair[1].0 - pair[0].0) * 1000.0;
                assert!(
                    (290.0..=315.0).contains(&dt_ms),
                    "mode {mode}: expected ~300ms step interval, got {dt_ms:.2}ms between {:?} and {:?}",
                    pair[0],
                    pair[1]
                );
            }
            for (_, sample) in &steps {
                let is_left = sample.ends_with("2.wav") || sample.ends_with("4.wav");
                let is_right = sample.ends_with("1.wav") || sample.ends_with("3.wav");
                assert!(is_left ^ is_right, "unexpected step sample {sample}");
                if let Some(prev) = prev_is_left {
                    assert_ne!(
                        is_left, prev,
                        "mode {mode}: footsteps must strictly alternate left/right ({steps:?})"
                    );
                }
                prev_is_left = Some(is_left);
            }
        }

        // 2. +speed walking (250 * 0.52 = 130 u/s <= 150 u/s): 0 footsteps over 3.0s.
        let (walk_steps, walk_dups, walk_org) = simulate(IN_FORWARD, 130.0, 0);
        assert!(
            walk_org.x > 300.0,
            "walker must actually move forward: {}",
            walk_org.x
        );
        assert_eq!(
            walk_steps.len(),
            0,
            "+speed walking <= 150 u/s must be silent: {walk_steps:?}"
        );
        assert_eq!(walk_dups, 0);

        // 3. Crouch-walking (+duck + +forward -> ~46 u/s steady-state <= 150 u/s): 0 footsteps over 3.0s.
        let (duck_steps, duck_dups, duck_org) = simulate(IN_FORWARD | IN_DUCK, 250.0, 0);
        assert!(
            duck_org.x > 100.0,
            "crouch-walker must actually move forward: {}",
            duck_org.x
        );
        assert_eq!(
            duck_steps.len(),
            0,
            "crouch-walking must be silent: {duck_steps:?}"
        );
        assert_eq!(duck_dups, 0);
    }
}
