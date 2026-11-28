//! CS 1.6 grenade physics (HE, Flashbang, Smoke) bouncing against BSP geometry.

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::trace::{BspCollision, Hull};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GrenadeKind {
    He,
    Flashbang,
    Smoke,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveGrenade {
    pub id: u32,
    pub owner_id: u32,
    pub kind: GrenadeKind,
    pub position: Vec3,
    pub velocity: Vec3,
    pub fuse_remaining: f32,
    /// `FL_ONGROUND`: the grenade lies on a floor (its last bounce was on one, nothing since).
    #[serde(default)]
    pub on_ground: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmokeCloud {
    pub position: Vec3,
    pub radius: f32,
    pub remaining: f32,
}

/// The fuse of every grenade (`ShootTimed(.., 1.5)`).
pub const GRENADE_FUSE: f32 = 1.5;
/// The smoke sphere bots see through (mp.dll `0x100D6A60` holds `115.0^2`).
pub const SMOKE_RADIUS: f32 = 115.0;
/// The ray length (`0.7 * 115`, mp.dll `0x100D6A58` = 80.5) of smoke past which bots do not see.
pub const SMOKE_MAX_BLOCKED_LENGTH: f32 = 80.5;
/// How long a smoke blocks sight: the grenade entity lives 0.1 + 21 seconds from `SG_Detonate`
/// (`SG_Smoke` thinks every second for 21 puffs, then removes it) and the bots' record of it
/// stays 4 more (`ActiveGrenade::OnEntityGone`, mp.dll `0x100315C0`).
pub const SMOKE_LIFETIME: f32 = 0.1 + 21.0 + 4.0;

#[derive(Debug, Clone)]
pub enum GrenadeEvent {
    Bounce {
        pos: Vec3,
        kind: GrenadeKind,
    },
    Detonate {
        owner_id: u32,
        kind: GrenadeKind,
        pos: Vec3,
    },
}

pub fn step_grenades(
    grenades: &mut Vec<ActiveGrenade>,
    smokes: &mut Vec<SmokeCloud>,
    collision: &BspCollision,
    gravity: f32,
    dt: f32,
) -> Vec<GrenadeEvent> {
    let mut events = Vec::new();

    for cloud in smokes.iter_mut() {
        cloud.remaining -= dt;
    }
    smokes.retain(|c| c.remaining > 0.0);

    let mut i = 0;
    while i < grenades.len() {
        let g = &mut grenades[i];
        g.fuse_remaining -= dt;

        // Gravity (classic CS 1.6 grenade gravity ~0.55x player gravity)
        g.velocity.z -= gravity * 0.55 * dt;
        let next = g.position + g.velocity * dt;
        let tr = collision.trace_hull(g.position, next, Hull::Point);

        if tr.fraction < 1.0 && !tr.all_solid {
            g.position = tr.end_pos + tr.plane_normal * 2.0;
            let vn = g.velocity.dot(tr.plane_normal);
            let restitution = if tr.plane_normal.z > 0.7 { 0.38 } else { 0.48 };
            g.velocity -= tr.plane_normal * ((1.0 + restitution) * vn);
            g.on_ground = tr.plane_normal.z > 0.7;
            if tr.plane_normal.z > 0.7 {
                // Ground friction when rolling
                g.velocity.x *= 0.75;
                g.velocity.y *= 0.75;
                if g.velocity.length_squared() < 25.0 {
                    g.velocity = Vec3::ZERO;
                }
            }
            if vn.abs() > 45.0 {
                events.push(GrenadeEvent::Bounce {
                    pos: g.position,
                    kind: g.kind,
                });
            }
        } else {
            g.position = next;
            g.on_ground = false;
        }

        // `SG_TumbleThink`: a smoke grenade goes off when its fuse is spent and it lies on the
        // ground, never in the air.
        let detonate = match g.kind {
            GrenadeKind::Smoke => g.fuse_remaining <= 0.0 && g.on_ground,
            GrenadeKind::He | GrenadeKind::Flashbang => g.fuse_remaining <= 0.0,
        };

        if detonate {
            let popped = grenades.swap_remove(i);
            if popped.kind == GrenadeKind::Smoke {
                // The cloud is on `m_vSmokeDetonate`, the grenade's origin.
                smokes.push(SmokeCloud {
                    position: popped.position,
                    radius: SMOKE_RADIUS,
                    remaining: SMOKE_LIFETIME,
                });
            }
            events.push(GrenadeEvent::Detonate {
                owner_id: popped.owner_id,
                kind: popped.kind,
                pos: popped.position,
            });
        } else {
            i += 1;
        }
    }

    events
}

/// `CBotManager::IsLineBlockedBySmoke` (mp.dll `0x10031B90`, read 2026-11-28): the lengths of
/// the parts of the segment `a -> b` inside each smoke sphere add up, and the line is blocked
/// when the sum is above [`SMOKE_MAX_BLOCKED_LENGTH`]. The branches on where `a` and `b` lie
/// (outside, inside) are the original's, quirks included (see `cs_bot::tactics`).
pub fn segment_blocked_by_smoke(a: Vec3, b: Vec3, smokes: &[SmokeCloud]) -> bool {
    let delta = b - a;
    let length = delta.length();
    let dir = if length > 0.0 {
        delta / length
    } else {
        Vec3::Z
    };
    let mut total = 0.0_f32;
    for s in smokes {
        let r_sq = s.radius * s.radius;
        let to_center = s.position - a;
        let proj = to_center.dot(dir);
        let closest = if proj >= 0.0 {
            if proj >= length { b } else { a + dir * proj }
        } else {
            a
        };
        let d_sq = closest.distance_squared(s.position);
        if d_sq >= r_sq {
            continue;
        }
        let b_in = b.distance_squared(s.position) < r_sq;
        let a_in = to_center.length_squared() < r_sq;
        let half = (r_sq - d_sq).sqrt();
        if !a_in {
            if !b_in {
                total += half + half;
            } else if (b - s.position).dot(dir) <= 0.0 {
                total += half - closest.distance(b);
            } else {
                total += closest.distance(b) + half;
            }
        } else if b_in {
            total += length;
        } else if proj <= 0.0 {
            total += half - closest.distance(a);
        } else {
            total += closest.distance(a) + half;
        }
    }
    total > SMOKE_MAX_BLOCKED_LENGTH
}
