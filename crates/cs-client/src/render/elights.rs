//! Studio entity lights (`R_StudioEntityLight` / `R_StudioElight`, GAP-146).
//!
//! Retail picks at most three of the active `elights` per studio entity and adds each of them to
//! every vertex colour, in linear light, with an inverse-square falloff:
//!
//! ```text
//! strength_i  = min(1, radius_i^2 / |entity - light_i|^2)       (skipped when <= 0.004)
//! contrib_i   = colour_i * radius_i^2 / |v - light_i|^3 * max(0, -(v - light_i) . n)
//! out_c       = screen[ linear[(int)(in_c * 1023)] + sum_i contrib_i ] / 1023
//! ```
//!
//! `colour_i` is `lineargammatable[4 * byte]`; an elight attached to the entity follows the
//! entity origin or one of its attachments (`key = entity | attachment << 12`). The GPU does the
//! per-vertex part (`mdl.wgsl`); this module owns the selection and the CPU reference.

use cs_clientcore::tempents::DynamicLight;
use glam::Vec3;

/// `dword_104F0EA8[3]`: retail keeps three elights per entity.
pub const MAX_STUDIO_ELIGHTS: usize = 3;

/// One selected elight.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct StudioElight {
    pub origin: Vec3,
    /// `radius * radius`.
    pub radius2: f32,
    /// `lineargammatable[4 * byte]` per channel (`0..=1023`).
    pub color: [f32; 3],
}

/// `R_StudioEntityLight`: the (up to three) elights lighting a studio entity.
///
/// `attachments[i]` is the world position of attachment `i + 1` (`ent->attachment[i]`).
pub fn select_studio_elights(
    entity: u16,
    entity_origin: Vec3,
    attachments: &[Vec3; 4],
    elights: &[DynamicLight],
    now: f64,
    lineargammatable: &[u16; 1024],
) -> Vec<StudioElight> {
    let mut picked: Vec<(f32, StudioElight)> = Vec::with_capacity(MAX_STUDIO_ELIGHTS);
    // Retail never resets this threshold between lights (`v0` outside the loop).
    let mut threshold = 1_000_000.0f32;
    for l in elights {
        if l.die <= now || l.radius <= 0.0 {
            continue;
        }
        let mut origin = l.origin;
        if (l.key & 0x0FFF) == entity {
            let att = usize::from((l.key >> 12) & 0xF);
            origin = if att != 0 {
                attachments[(att - 1).min(3)]
            } else {
                entity_origin
            };
        }
        let radius2 = l.radius * l.radius;
        let d2 = (entity_origin - origin).length_squared();
        let strength = if d2 <= radius2 { 1.0 } else { radius2 / d2 };
        if strength <= 0.004 {
            continue;
        }
        let slot = if picked.len() >= MAX_STUDIO_ELIGHTS {
            let mut found = None;
            for (i, (s, _)) in picked.iter().enumerate() {
                if threshold > *s && strength > *s {
                    found = Some(i);
                    threshold = *s;
                }
            }
            found
        } else {
            Some(picked.len())
        };
        let Some(slot) = slot else { continue };
        let lin = |b: u8| f32::from(lineargammatable[(4 * usize::from(b)).min(1023)]);
        let el = StudioElight {
            origin,
            radius2,
            color: [lin(l.color[0]), lin(l.color[1]), lin(l.color[2])],
        };
        if slot < picked.len() {
            picked[slot] = (strength, el);
        } else {
            picked.push((strength, el));
        }
    }
    picked.into_iter().map(|(_, e)| e).collect()
}

/// `R_StudioElight` for one vertex (CPU reference of the `mdl.wgsl` vertex stage): `color` is the
/// lit vertex colour (`0..=1`), `pos` / `normal` are in world space (retail uses bone space; the
/// dot products are rotation invariant).
pub fn apply_studio_elights(
    color: Vec3,
    pos: Vec3,
    normal: Vec3,
    elights: &[StudioElight],
    lineargammatable: &[u16; 1024],
    screengammatable: &[u16; 1024],
) -> Vec3 {
    let mut accum = Vec3::ZERO;
    for l in elights {
        let v = pos - l.origin;
        let facing = -v.dot(normal);
        if facing <= 0.0 {
            continue;
        }
        let len2 = v.length_squared();
        let factor = if len2 <= 0.0 {
            1.0
        } else {
            l.radius2 / (len2.sqrt() * len2)
        };
        accum += Vec3::from(l.color) * (factor * facing);
    }
    if accum == Vec3::ZERO {
        return color;
    }
    let one = |c: f32, a: f32| -> f32 {
        let idx = ((c * 1023.0) as i32).clamp(0, 1023) as usize;
        let lin = f32::from(lineargammatable[idx]) + a;
        if (lin as i32) <= 1023 {
            f32::from(screengammatable[(lin as i32).max(0) as usize]) / 1023.0
        } else {
            1.0
        }
    };
    Vec3::new(
        one(color.x, accum.x),
        one(color.y, accum.y),
        one(color.z, accum.z),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_assets::gamma::{GammaTables, GoldSrcGammaConfig};

    fn light(key: u16, origin: Vec3, radius: f32, color: [u8; 3], die: f64) -> DynamicLight {
        DynamicLight {
            key,
            entity_light: true,
            origin,
            radius,
            color,
            die,
            decay: 0.0,
        }
    }

    fn tables() -> GammaTables {
        GammaTables::build(GoldSrcGammaConfig::default().validated())
    }

    #[test]
    fn gap_146_entity_follows_attachment_and_keeps_the_three_strongest() {
        let t = tables();
        let atts = [
            Vec3::new(10.0, 0.0, 0.0),
            Vec3::new(20.0, 0.0, 0.0),
            Vec3::ZERO,
            Vec3::ZERO,
        ];
        // key = entity 5 | attachment 2 << 12: the light moves to attachment 2.
        let l = light(
            5 | (2 << 12),
            Vec3::new(999.0, 0.0, 0.0),
            100.0,
            [255, 0, 0],
            10.0,
        );
        let sel = select_studio_elights(5, Vec3::ZERO, &atts, &[l], 1.0, &t.lineargammatable);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].origin, Vec3::new(20.0, 0.0, 0.0));
        assert_eq!(sel[0].radius2, 10_000.0);
        assert_eq!(sel[0].color[0], f32::from(t.lineargammatable[1020]));
        assert_eq!(sel[0].color[1], 0.0);
        // Attachment 0 follows the entity origin.
        let l = light(5, Vec3::new(999.0, 0.0, 0.0), 100.0, [255; 3], 10.0);
        let sel = select_studio_elights(
            5,
            Vec3::new(1.0, 2.0, 3.0),
            &atts,
            &[l],
            1.0,
            &t.lineargammatable,
        );
        assert_eq!(sel[0].origin, Vec3::new(1.0, 2.0, 3.0));
        // Expired, zero-radius and far (<= 0.004 strength) lights are dropped.
        let dead = light(0, Vec3::ZERO, 100.0, [255; 3], 0.5);
        let none = light(0, Vec3::ZERO, 0.0, [255; 3], 10.0);
        let far = light(0, Vec3::new(5000.0, 0.0, 0.0), 100.0, [255; 3], 10.0);
        assert!(
            select_studio_elights(
                9,
                Vec3::ZERO,
                &atts,
                &[dead, none, far],
                1.0,
                &t.lineargammatable
            )
            .is_empty()
        );
        // Four lights: the weakest (farthest) loses its slot.
        let lights: Vec<DynamicLight> = [50.0, 60.0, 70.0, 20.0]
            .iter()
            .map(|d| light(0, Vec3::new(*d, 0.0, 0.0), 40.0, [255; 3], 10.0))
            .collect();
        let sel = select_studio_elights(9, Vec3::ZERO, &atts, &lights, 1.0, &t.lineargammatable);
        assert_eq!(sel.len(), MAX_STUDIO_ELIGHTS);
        assert!(sel.iter().any(|e| e.origin.x == 20.0));
    }

    #[test]
    fn gap_146_elight_adds_in_linear_space_with_inverse_square_falloff_and_facing() {
        let t = tables();
        let el = StudioElight {
            origin: Vec3::new(0.0, 0.0, 100.0),
            radius2: 100.0 * 100.0,
            color: [1023.0, 0.0, 0.0],
        };
        let base = Vec3::splat(0.2);
        // A vertex straight under the light facing it: factor = r^2 / d^3 * d = 1 -> +1023 red.
        let lit = apply_studio_elights(
            base,
            Vec3::ZERO,
            Vec3::Z,
            &[el],
            &t.lineargammatable,
            &t.screengammatable,
        );
        assert_eq!(lit.x, 1.0, "full-strength elight saturates red");
        assert!(
            (lit.y - base.y).abs() < 0.01,
            "channels without light colour only round-trip the gamma tables"
        );
        // Facing away: unchanged.
        let away = apply_studio_elights(
            base,
            Vec3::ZERO,
            -Vec3::Z,
            &[el],
            &t.lineargammatable,
            &t.screengammatable,
        );
        assert_eq!(away, base);
        // Twice as far: a quarter of the contribution (in linear units).
        let near = apply_studio_elights(
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 50.0),
            Vec3::Z,
            &[StudioElight {
                color: [100.0; 3],
                ..el
            }],
            &t.lineargammatable,
            &t.screengammatable,
        );
        let far = apply_studio_elights(
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::Z,
            &[StudioElight {
                color: [100.0; 3],
                ..el
            }],
            &t.lineargammatable,
            &t.screengammatable,
        );
        // near: factor 10000 / 50^3 * 50 = 4 -> 400; far: 1 -> 100.
        let expect = |lin: f32| f32::from(t.screengammatable[lin as usize]) / 1023.0;
        assert!((near.x - expect(400.0)).abs() < 1e-6);
        assert!((far.x - expect(100.0)).abs() < 1e-6);
    }
}
