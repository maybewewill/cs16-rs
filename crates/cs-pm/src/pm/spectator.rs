//! Observer movement: `PM_SpectatorMove` (ReGameDLL_CS `pm_shared.cpp`, read 2026-11-22).

use glam::Vec3;

use super::consts::OBS_ROAMING;
use super::math::{dot, length, vector_ma, vector_normalize, vector_scale};
use super::types::PmCtx;

/// `PM_SpectatorMove` (pm_shared.cpp 1829-1977, read 2026-11-22), vanilla branch.
///
/// `OBS_ROAMING` flies freely (extra friction `friction * 1.5`, a `double` product stored into a
/// `real_t`; acceleration capped by `spectatormaxspeed`); every other mode copies the origin and
/// angles of the physent whose `info == iuser2` and zeroes the velocity. The `CLIENT_DLL`
/// `iJumpSpectator` branch and the `REGAMEDLL_ADD`/`REGAMEDLL_FIXES` parts are not ported.
///
/// Quirks kept: `forward` and `right` are normalised in place in `pmove`; a command that cannot
/// add speed (`addspeed <= 0`) returns before the move, so the origin does not change that frame.
pub(crate) fn pm_spectator_move(c: &mut PmCtx<'_>) {
    if c.pm.iuser1 == OBS_ROAMING {
        let params = RoamParams {
            fmove: c.pm.cmd.forwardmove,
            smove: c.pm.cmd.sidemove,
            upmove: c.pm.cmd.upmove,
            frametime: c.pm.frametime,
            friction: c.pm.movevars.friction,
            stopspeed: c.pm.movevars.stopspeed,
            accelerate: c.pm.movevars.accelerate,
            spectatormaxspeed: c.pm.movevars.spectatormaxspeed,
        };
        spectator_roam(
            &mut c.pm.origin,
            &mut c.pm.velocity,
            &mut c.pm.forward,
            &mut c.pm.right,
            &params,
        );
    } else {
        // all other modes just track some kind of target, so spectator PVS = target PVS

        // no valid target ?
        if c.pm.iuser2 <= 0 {
            return;
        }

        // Find the client this player's targeting
        let Some((origin, angles)) = c.w.physent_by_info(c.pm.iuser2) else {
            return;
        };

        // use targets position as own origin for PVS
        c.pm.angles = angles;
        c.pm.origin = origin;

        // no velocity
        c.pm.velocity = Vec3::ZERO;
    }
}

/// The inputs of one roaming step (`pmove->cmd` moves, `frametime` and the movevars it reads).
#[derive(Debug, Clone, Copy)]
pub struct RoamParams {
    pub fmove: f32,
    pub smove: f32,
    pub upmove: f32,
    pub frametime: f32,
    pub friction: f32,
    pub stopspeed: f32,
    pub accelerate: f32,
    pub spectatormaxspeed: f32,
}

/// The `OBS_ROAMING` flight of `PM_SpectatorMove`: friction (`friction * 1.5`), acceleration
/// toward the wish direction capped by `spectatormaxspeed`, then the origin moves with no
/// collision. `forward` and `right` are normalised in place. A command that cannot add speed
/// returns before the move (the origin is unchanged that frame). The client's spectator
/// prediction (`cs-clientcore`) reaches this through `pm_spectator_move`; an HLTV demo's free
/// camera calls it directly.
pub fn spectator_roam(
    origin: &mut Vec3,
    velocity: &mut Vec3,
    forward: &mut Vec3,
    right: &mut Vec3,
    p: &RoamParams,
) {
    // Move around in normal spectator method
    let speed = length(*velocity);

    if speed >= 1.0 {
        let mut drop = 0.0f32;

        // extra friction
        let friction = (f64::from(p.friction) * 1.5) as f32;
        let control = if speed < p.stopspeed {
            p.stopspeed
        } else {
            speed
        };
        drop += friction * (control * p.frametime);

        // scale the velocity
        let mut newspeed = speed - drop;

        if newspeed < 0.0 {
            newspeed = 0.0;
        }
        newspeed /= speed;

        *velocity = vector_scale(*velocity, newspeed);
    } else {
        *velocity = Vec3::ZERO;
    }

    // accelerate
    let fmove = p.fmove;
    let smove = p.smove;

    let spectatormaxspeed = p.spectatormaxspeed;

    vector_normalize(&mut *forward);
    vector_normalize(&mut *right);

    let mut wishvel = Vec3::new(
        forward[0] * fmove + right[0] * smove,
        forward[1] * fmove + right[1] * smove,
        forward[2] * fmove + right[2] * smove,
    );

    wishvel[2] += p.upmove;

    let mut wishdir = wishvel;
    let mut wishspeed = vector_normalize(&mut wishdir);

    // clamp to server defined max speed (the source also rescales `wishvel`, which it never
    // reads again)
    if wishspeed > spectatormaxspeed {
        wishspeed = spectatormaxspeed;
    }

    let currentspeed = dot(*velocity, wishdir);

    let addspeed = wishspeed - currentspeed;

    if addspeed <= 0.0 {
        return;
    }

    let mut accelspeed = p.accelerate * p.frametime * wishspeed;
    if accelspeed > addspeed {
        accelspeed = addspeed;
    }

    *velocity = vector_ma(*velocity, accelspeed, wishdir);

    // move
    *origin = vector_ma(*origin, p.frametime, *velocity);
}
