//! Beam geometry (GAP-152): the segment strip a retail beam is drawn as.
//!
//! Retail beams (`CL_DrawBeam*`, `ET_BEAM` entities and `TE_BEAM*` temp entities) draw a textured
//! ribbon: `U` runs across the width (`0..1`), `V` advances `length * 0.01` along the beam (never
//! less than half a texture) and is scrolled by `time * speed`. A non-zero noise amplitude splits
//! the beam into divisions displaced by fractal noise scaled with `amplitude * length`, fixed at
//! both ends.

use cs_clientcore::interp::VisibleEntity;
use glam::Vec3;

use crate::render::fx_renderer::{FxBeam, FxTex};

/// `kRenderFx` style beam type decoded from `entity.rendermode & 0x0F`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeamType {
    Points,
    EntPoint,
    Ents,
    Hose,
}

impl BeamType {
    pub fn from_rendermode(rendermode: u8) -> Self {
        match rendermode & 0x0F {
            0 => Self::Points,
            1 => Self::EntPoint,
            2 => Self::Ents,
            _ => Self::Hose,
        }
    }
}

/// `BEAM_FSINE` (`rendermode & 0xF0`): sine instead of fractal displacement.
pub const BEAM_FSINE: u8 = 0x10;
/// `BEAM_FSHADEIN`.
pub const BEAM_FSHADEIN: u8 = 0x20;
/// `BEAM_FSHADEOUT`.
pub const BEAM_FSHADEOUT: u8 = 0x40;

/// Entity number and attachment of a beam endpoint field (`sub_101EA7B0`, hw.dll): the entity is
/// the low 12 bits, the attachment `1..=15` the next four (`0` = the entity origin itself).
pub fn decode_beam_attachment(raw: u16) -> (u16, u8) {
    (raw & 0x0FFF, (raw >> 12) as u8)
}

/// [`decode_beam_attachment`] of a signed field (`entity.skin` is an `int`): retail takes the
/// attachment of a negative value from `-raw >> 12`.
pub fn decode_signed_beam_attachment(raw: i32) -> (u16, u8) {
    let att = if raw < 0 { (-raw) >> 12 } else { raw >> 12 };
    ((raw & 0x0FFF) as u16, (att & 0xF) as u8)
}

/// Where an endpoint `(entity, attachment)` is: an attachment `1..=4` of a posed model
/// (`attach`), or for attachment `0` the entity origin, except for the local player whose
/// attachment `0` is the view origin (`dword_11282B68`, `sub_101EA7B0`).
pub fn beam_endpoint(
    positions: &[Option<Vec3>],
    local_entity: Option<u16>,
    view_origin: Vec3,
    entity: u16,
    attachment: u8,
    attach: &mut dyn FnMut(u16, u8) -> Option<Vec3>,
) -> Option<Vec3> {
    let origin = positions.get(usize::from(entity)).copied().flatten();
    if attachment == 0 {
        if Some(entity) == local_entity {
            return Some(view_origin);
        }
        return origin;
    }
    attach(entity, attachment).or(origin)
}

/// Maximum number of divisions a beam is split into.
pub const MAX_BEAM_DIVISIONS: usize = 64;

/// One displaced piece of a beam: a quad from `start` to `end` with `V` running `v0 -> v1`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeamPiece {
    pub start: Vec3,
    pub end: Vec3,
    pub v0: f32,
    pub v1: f32,
    /// `1.0`, or the `FSHADEIN` / `FSHADEOUT` fade at the piece start.
    pub fade0: f32,
    pub fade1: f32,
}

/// How a beam is displaced and mapped.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BeamGeomSpec {
    pub start: Vec3,
    pub end: Vec3,
    /// Noise amplitude as a fraction of the beam length (`TE` noise byte `* 0.01`).
    pub amplitude: f32,
    /// `V` offset: `fract(time * speed)`.
    pub scroll: f32,
    /// `rendermode & 0xF0`.
    pub flags: u8,
    /// Changes the noise pattern (per beam, per frame bucket).
    pub seed: u32,
}

/// Deterministic xorshift in `[-1, 1]`.
fn rand_signed(state: &mut u32) -> f32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    (x as f32 / u32::MAX as f32) * 2.0 - 1.0
}

/// Midpoint-displacement noise over `n + 1` samples with both ends zero (`FracNoise`).
fn frac_noise(n: usize, state: &mut u32) -> Vec<f32> {
    let mut v = vec![0.0f32; n + 1];
    let mut step = n.next_power_of_two().max(2);
    let mut range = 1.0f32;
    while step >= 2 {
        let half = step / 2;
        let mut i = 0;
        while i + step <= n + step {
            let mid = i + half;
            if mid < n {
                let hi = (i + step).min(n);
                let avg = (v[i] + v[hi]) * 0.5;
                v[mid] = avg + rand_signed(state) * range;
            }
            i += step;
        }
        range *= 0.5;
        step = half;
    }
    v[0] = 0.0;
    v[n] = 0.0;
    v
}

/// Number of divisions for a beam of `length` units with the given amplitude.
pub fn beam_divisions(length: f32, amplitude: f32) -> usize {
    if amplitude <= 0.0 {
        1
    } else {
        ((length / 12.0).ceil() as usize).clamp(2, MAX_BEAM_DIVISIONS)
    }
}

/// `V` span of the whole beam: `length * 0.01`, at least half a texture.
pub fn beam_v_span(length: f32) -> f32 {
    (length * 0.01).max(0.5)
}

/// The pieces of a beam in draw order.
pub fn build_beam_pieces(spec: &BeamGeomSpec) -> Vec<BeamPiece> {
    let delta = spec.end - spec.start;
    let length = delta.length();
    let divs = beam_divisions(length, spec.amplitude);
    let v_span = beam_v_span(length);
    let dir = delta.normalize_or_zero();
    let mut state = spec.seed.wrapping_mul(2_654_435_761).max(1);
    // Two perpendicular axes for the displacement.
    let up_hint = if dir.z.abs() > 0.99 { Vec3::X } else { Vec3::Z };
    let perp_a = dir.cross(up_hint).normalize_or_zero();
    let perp_b = dir.cross(perp_a).normalize_or_zero();
    let noise_a = frac_noise(divs, &mut state);
    let noise_b = frac_noise(divs, &mut state);
    let scale = spec.amplitude * length;

    let point = |i: usize| -> Vec3 {
        let frac = i as f32 / divs as f32;
        let base = spec.start + delta * frac;
        if spec.amplitude <= 0.0 || i == 0 || i == divs {
            return base;
        }
        if spec.flags & BEAM_FSINE != 0 {
            base + perp_a
                * ((frac * std::f32::consts::TAU * (length / 64.0).max(1.0)).sin() * scale)
        } else {
            base + (perp_a * noise_a[i] + perp_b * noise_b[i]) * scale
        }
    };
    let fade = |frac: f32| -> f32 {
        let mut f = 1.0;
        if spec.flags & BEAM_FSHADEIN != 0 {
            f *= frac;
        }
        if spec.flags & BEAM_FSHADEOUT != 0 {
            f *= 1.0 - frac;
        }
        f
    };

    (0..divs)
        .map(|i| {
            let f0 = i as f32 / divs as f32;
            let f1 = (i + 1) as f32 / divs as f32;
            BeamPiece {
                start: point(i),
                end: point(i + 1),
                v0: spec.scroll + v_span * f0,
                v1: spec.scroll + v_span * f1,
                fade0: fade(f0),
                fade1: fade(f1),
            }
        })
        .collect()
}

/// Start and end point of an `ET_BEAM` entity (`CBeam::GetStartPos` / `GetEndPos`):
/// - `BEAM_POINTS` / `BEAM_HOSE`: `origin` -> `angles`.
/// - `BEAM_ENTPOINT`: `origin` -> the end entity (`skin`).
/// - `BEAM_ENTS`: the start entity (`sequence`) -> the end entity (`skin`).
///
/// `point(entity, attachment)` resolves an endpoint ([`beam_endpoint`]); an entity that is not
/// visible falls back to the beam's own `origin` / `angles`.
pub fn entity_beam_endpoints(
    e: &VisibleEntity,
    point: &mut dyn FnMut(u16, u8) -> Option<Vec3>,
) -> (Vec3, Vec3) {
    let (start_ent, start_att) = decode_signed_beam_attachment(i32::from(e.state.sequence));
    let (end_ent, end_att) = decode_signed_beam_attachment(i32::from(e.state.skin));
    let own_end = e.state.angles;
    match BeamType::from_rendermode(e.rendermode) {
        BeamType::Points | BeamType::Hose => (e.origin, own_end),
        BeamType::EntPoint => (e.origin, point(end_ent, end_att).unwrap_or(own_end)),
        BeamType::Ents => (
            point(start_ent, start_att).unwrap_or(e.origin),
            point(end_ent, end_att).unwrap_or(own_end),
        ),
    }
}

/// The textured ribbon pieces of an `ET_BEAM` entity: width `scale`, noise `body / 100` of the
/// length, scroll `animtime * 0.1` texture repeats per second, colour `rendercolor`, brightness
/// `renderamt`, sprite `modelindex`, frame `frame`; always additive.
pub fn entity_beam_fx(
    e: &VisibleEntity,
    point: &mut dyn FnMut(u16, u8) -> Option<Vec3>,
    time: f64,
    out: &mut Vec<FxBeam>,
) {
    let (start, end) = entity_beam_endpoints(e, point);
    let brightness = f32::from(e.renderamt) / 255.0;
    if brightness <= 0.0 || e.state.scale <= 0.0 {
        return;
    }
    let c = e.rendercolor;
    let color = [
        f32::from(c[0]) / 255.0,
        f32::from(c[1]) / 255.0,
        f32::from(c[2]) / 255.0,
        brightness,
    ];
    let scroll = (time as f32 * e.state.animtime * 0.1).fract();
    let tex = if e.modelindex == 0 {
        FxTex::White
    } else {
        FxTex::Model(e.modelindex)
    };
    let pieces = build_beam_pieces(&BeamGeomSpec {
        start,
        end,
        amplitude: f32::from(e.state.body) * 0.01,
        scroll,
        flags: e.rendermode & 0xF0,
        seed: u32::from(e.number).wrapping_add((time * 30.0) as u32),
    });
    for p in pieces {
        let mut c = color;
        c[3] *= (p.fade0 + p.fade1) * 0.5;
        out.push(FxBeam {
            start: p.start,
            end: p.end,
            width: e.state.scale,
            color: c,
            additive: true,
            tex,
            frame: e.frame,
            v0: p.v0,
            v1: p.v1,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(amplitude: f32) -> BeamGeomSpec {
        BeamGeomSpec {
            start: Vec3::ZERO,
            end: Vec3::new(240.0, 0.0, 0.0),
            amplitude,
            scroll: 0.25,
            flags: 0,
            seed: 7,
        }
    }

    #[test]
    fn gap_152_straight_beam_is_one_piece_with_retail_v_span() {
        let pieces = build_beam_pieces(&spec(0.0));
        assert_eq!(pieces.len(), 1);
        // length 240 * 0.01 = 2.4 texture repeats, scrolled by 0.25.
        assert!((pieces[0].v0 - 0.25).abs() < 1e-6);
        assert!((pieces[0].v1 - 2.65).abs() < 1e-5);
        // Short beams still span half a texture.
        let mut short = spec(0.0);
        short.end = Vec3::new(10.0, 0.0, 0.0);
        let p = build_beam_pieces(&short);
        assert!((p[0].v1 - p[0].v0 - 0.5).abs() < 1e-6);
    }

    #[test]
    fn gap_152_noise_displaces_the_middle_but_pins_both_endpoints() {
        let pieces = build_beam_pieces(&spec(0.2));
        assert!(pieces.len() >= 2);
        assert_eq!(pieces[0].start, Vec3::ZERO);
        assert_eq!(pieces.last().unwrap().end, Vec3::new(240.0, 0.0, 0.0));
        let max_off = pieces
            .iter()
            .map(|p| p.end.y.abs().max(p.end.z.abs()))
            .fold(0.0f32, f32::max);
        assert!(max_off > 1.0, "noise displaces interior points: {max_off}");
        assert!(
            max_off <= 0.2 * 240.0 * 2.0,
            "displacement is bounded by amplitude * length"
        );
        // Pieces are contiguous.
        for w in pieces.windows(2) {
            assert_eq!(w[0].end, w[1].start);
            assert!((w[0].v1 - w[1].v0).abs() < 1e-6);
        }
    }

    #[test]
    fn gap_152_noise_changes_with_the_seed() {
        let a = build_beam_pieces(&spec(0.2));
        let mut s = spec(0.2);
        s.seed = 8;
        let b = build_beam_pieces(&s);
        assert_ne!(a[1].start, b[1].start);
    }

    #[test]
    fn gap_152_entity_attachment_and_type_decoding() {
        // Entity 0x123 with attachment 3: `(attachment << 12) | entity`.
        assert_eq!(decode_beam_attachment((3 << 12) | 0x123), (0x123, 3));
        assert_eq!(BeamType::from_rendermode(0x12), BeamType::Ents);
        assert_eq!(BeamType::from_rendermode(0x01), BeamType::EntPoint);
    }

    #[test]
    fn gap_152_shadein_and_shadeout_fade_along_the_beam() {
        let mut s = spec(0.0);
        s.flags = BEAM_FSHADEIN;
        let p = build_beam_pieces(&s);
        assert_eq!(p[0].fade0, 0.0);
        assert_eq!(p[0].fade1, 1.0);
        s.flags = BEAM_FSHADEOUT;
        let p = build_beam_pieces(&s);
        assert_eq!(p[0].fade0, 1.0);
        assert_eq!(p[0].fade1, 0.0);
    }

    fn beam_entity(rendermode: u8, sequence: u16, skin: i16) -> VisibleEntity {
        use cs_clientcore::entities::ModelKind;
        use cs_clientcore::interp::EntityKind;
        use cs_proto48::delta::GoldSrcEntityState;
        VisibleEntity {
            number: 5,
            kind: EntityKind::Beam,
            model: ModelKind::Sprite,
            modelindex: 9,
            origin: Vec3::new(1.0, 2.0, 3.0),
            angles: Vec3::ZERO,
            frame: 0.0,
            sequence: 0,
            rendermode,
            renderamt: 200,
            renderfx: 0,
            rendercolor: [255, 128, 0],
            local_player: false,
            studio_lerp: false,
            latched: Default::default(),
            state: GoldSrcEntityState {
                angles: Vec3::new(10.0, 20.0, 30.0),
                sequence,
                skin,
                scale: 6.0,
                body: 0,
                animtime: 10.0,
                ..Default::default()
            },
        }
    }

    /// A resolver over a flat origin table, attachment `n` of entity `e` at `(e, n, 7)` when
    /// `with_att`, the local player (entity 9) at view origin `(0, 0, 64)`.
    fn resolver(pos: Vec<Option<Vec3>>, with_att: bool) -> impl FnMut(u16, u8) -> Option<Vec3> {
        move |ent, att| {
            let mut attach =
                |e: u16, a: u8| with_att.then(|| Vec3::new(f32::from(e), f32::from(a), 7.0));
            beam_endpoint(
                &pos,
                Some(9),
                Vec3::new(0.0, 0.0, 64.0),
                ent,
                att,
                &mut attach,
            )
        }
    }

    fn positions() -> Vec<Option<Vec3>> {
        let mut pos = vec![None; 16];
        pos[3] = Some(Vec3::new(100.0, 0.0, 0.0));
        pos[4] = Some(Vec3::new(0.0, 100.0, 0.0));
        pos[9] = Some(Vec3::new(5.0, 5.0, 0.0));
        pos
    }

    #[test]
    fn gap_152_et_beam_endpoints_follow_the_beam_type_and_entity_fields() {
        let mut p = resolver(positions(), false);
        // BEAM_POINTS: origin -> angles.
        let e = beam_entity(0, 0, 0);
        assert_eq!(
            entity_beam_endpoints(&e, &mut p),
            (Vec3::new(1.0, 2.0, 3.0), Vec3::new(10.0, 20.0, 30.0))
        );
        // BEAM_ENTPOINT: origin -> end entity (skin); the attachment bits are decoded.
        let e = beam_entity(1, 0, ((2 << 12) | 4) as i16);
        assert_eq!(
            entity_beam_endpoints(&e, &mut p),
            (Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.0, 100.0, 0.0))
        );
        // BEAM_ENTS: start entity (sequence) -> end entity (skin).
        let e = beam_entity(2, 3, 4);
        assert_eq!(
            entity_beam_endpoints(&e, &mut p),
            (Vec3::new(100.0, 0.0, 0.0), Vec3::new(0.0, 100.0, 0.0))
        );
        // A missing entity falls back to the beam's own fields.
        let e = beam_entity(2, 11, 4);
        assert_eq!(
            entity_beam_endpoints(&e, &mut p).0,
            Vec3::new(1.0, 2.0, 3.0)
        );
    }

    #[test]
    fn gap_152_et_beam_endpoint_uses_the_entity_attachment_point() {
        let mut p = resolver(positions(), true);
        // BEAM_ENTS from entity 3 attachment 2 to entity 4 attachment 1.
        let e = beam_entity(2, (2 << 12) | 3, ((1 << 12) | 4) as i16);
        let (s, en) = entity_beam_endpoints(&e, &mut p);
        assert_eq!(s, Vec3::new(3.0, 2.0, 7.0));
        assert_eq!(en, Vec3::new(4.0, 1.0, 7.0));
        // A model without that attachment falls back to the entity origin.
        let mut p = resolver(positions(), false);
        assert_eq!(
            entity_beam_endpoints(&e, &mut p).0,
            Vec3::new(100.0, 0.0, 0.0)
        );
        // Attachment 0 never asks the model.
        let mut p = resolver(positions(), true);
        let e = beam_entity(2, 3, 4);
        assert_eq!(
            entity_beam_endpoints(&e, &mut p).0,
            Vec3::new(100.0, 0.0, 0.0)
        );
    }

    #[test]
    fn gap_152_attachment_zero_of_the_local_player_is_the_view_origin() {
        let pos = positions();
        let mut none = |_: u16, _: u8| None;
        // Entity 9 is the local player: attachment 0 = view origin, other entities = origin.
        let v = Vec3::new(0.0, 0.0, 64.0);
        assert_eq!(beam_endpoint(&pos, Some(9), v, 9, 0, &mut none), Some(v));
        assert_eq!(
            beam_endpoint(&pos, Some(9), v, 3, 0, &mut none),
            Some(Vec3::new(100.0, 0.0, 0.0))
        );
        // An attachment of the local player is its posed attachment, not the view origin.
        let mut att = |_: u16, _: u8| Some(Vec3::splat(1.0));
        assert_eq!(
            beam_endpoint(&pos, Some(9), v, 9, 1, &mut att),
            Some(Vec3::splat(1.0))
        );
    }

    #[test]
    fn gap_152_signed_decode_matches_the_retail_quirk_for_negative_fields() {
        assert_eq!(decode_signed_beam_attachment((3 << 12) | 5), (5, 3));
        // -raw >> 12 for negatives (sub_101EA7B0).
        let raw = -((2 << 12) | 7);
        assert_eq!(decode_signed_beam_attachment(raw).1, 2);
        // Raw u16 TE fields: high bits are the attachment, never an entity index.
        assert_eq!(decode_beam_attachment(0x2005), (5, 2));
    }

    #[test]
    fn gap_152_et_beam_is_textured_with_modelindex_scroll_and_additive() {
        let e = beam_entity(0, 0, 0);
        let mut out = Vec::new();
        entity_beam_fx(&e, &mut resolver(Vec::new(), false), 2.0, &mut out);
        assert_eq!(out.len(), 1);
        let b = out[0];
        assert_eq!(b.tex, FxTex::Model(9));
        assert!(b.additive);
        assert_eq!(b.width, 6.0);
        // animtime 10 * 0.1 = 1 repeat per second: t = 2.25 s scrolls by 0.25.
        out.clear();
        entity_beam_fx(&e, &mut resolver(Vec::new(), false), 2.25, &mut out);
        assert!((out[0].v0 - 0.25).abs() < 1e-4);
        assert!((out[0].color[3] - 200.0 / 255.0).abs() < 1e-6);
        // Invisible beams emit nothing.
        let mut dark = beam_entity(0, 0, 0);
        dark.renderamt = 0;
        out.clear();
        entity_beam_fx(&dark, &mut resolver(Vec::new(), false), 1.0, &mut out);
        assert!(out.is_empty());
    }
}
