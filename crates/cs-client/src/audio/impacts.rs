//! Material bullet impact, ricochet, and weapon reload sounds (`pm_materials.h` + `cs16-client`).

use cs_clientcore::SoundStart;
use cs_clientcore::sound::chan;
use cs_clientcore::tempents::FxRandom;
use cs_pm::pm::consts::{
    CHAR_TEX_COMPUTER, CHAR_TEX_CONCRETE, CHAR_TEX_DIRT, CHAR_TEX_FLESH, CHAR_TEX_GLASS,
    CHAR_TEX_GRATE, CHAR_TEX_METAL, CHAR_TEX_SLOSH, CHAR_TEX_SNOW, CHAR_TEX_TILE, CHAR_TEX_VENT,
    CHAR_TEX_WOOD,
};
use glam::Vec3;

/// Returns `(sample_path_without_sound_prefix, volume, pitch)` matching GoldSrc surface material impacts.
pub fn material_impact_sound(tex_type: u8, rng_seed: u32) -> (&'static str, f32, u8) {
    let r = (rng_seed as usize) % 12;
    let pitch = 96 + ((rng_seed >> 4) % 9) as u8;
    match tex_type {
        CHAR_TEX_METAL | CHAR_TEX_VENT | CHAR_TEX_GRATE => {
            const SAMPLES: [&str; 6] = [
                "debris/metal1.wav",
                "debris/metal2.wav",
                "debris/metal3.wav",
                "debris/metal4.wav",
                "debris/metal5.wav",
                "debris/metal6.wav",
            ];
            (SAMPLES[r % SAMPLES.len()], 0.85, pitch)
        }
        CHAR_TEX_WOOD => {
            const SAMPLES: [&str; 4] = [
                "debris/wood1.wav",
                "debris/wood2.wav",
                "debris/wood3.wav",
                "debris/wood4.wav",
            ];
            (SAMPLES[r % SAMPLES.len()], 0.85, pitch)
        }
        CHAR_TEX_GLASS | CHAR_TEX_COMPUTER => {
            const SAMPLES: [&str; 4] = [
                "debris/glass1.wav",
                "debris/glass2.wav",
                "debris/glass3.wav",
                "debris/glass4.wav",
            ];
            (SAMPLES[r % SAMPLES.len()], 0.80, pitch)
        }
        CHAR_TEX_DIRT | CHAR_TEX_SNOW => {
            const SAMPLES: [&str; 4] = [
                "player/pl_dirt1.wav",
                "player/pl_dirt2.wav",
                "player/pl_dirt3.wav",
                "player/pl_dirt4.wav",
            ];
            (SAMPLES[r % SAMPLES.len()], 0.75, pitch)
        }
        CHAR_TEX_TILE => {
            const SAMPLES: [&str; 4] = [
                "player/pl_tile1.wav",
                "player/pl_tile2.wav",
                "player/pl_tile3.wav",
                "player/pl_tile4.wav",
            ];
            (SAMPLES[r % SAMPLES.len()], 0.75, pitch)
        }
        CHAR_TEX_SLOSH => {
            const SAMPLES: [&str; 4] = [
                "player/pl_slosh1.wav",
                "player/pl_slosh2.wav",
                "player/pl_slosh3.wav",
                "player/pl_slosh4.wav",
            ];
            (SAMPLES[r % SAMPLES.len()], 0.75, pitch)
        }
        CHAR_TEX_FLESH => {
            const SAMPLES: [&str; 2] = ["debris/bustflesh1.wav", "debris/bustflesh2.wav"];
            (SAMPLES[r % SAMPLES.len()], 0.80, pitch)
        }
        // `CHAR_TEX_CONCRETE` and default stone/brick surfaces.
        _ => {
            const SAMPLES: [&str; 7] = [
                "weapons/ric1.wav",
                "weapons/ric2.wav",
                "weapons/ric3.wav",
                "weapons/ric4.wav",
                "weapons/ric5.wav",
                "weapons/ric_conc-1.wav",
                "weapons/ric_conc-2.wav",
            ];
            (SAMPLES[r % SAMPLES.len()], 0.75, pitch)
        }
    }
}

/// Optional secondary ricochet whine on hard metal/concrete impacts (~1/4 chance).
pub fn ricochet_sound(tex_type: u8, rng_seed: u32) -> Option<(&'static str, f32, u8)> {
    if !(rng_seed >> 8).is_multiple_of(4) {
        return None;
    }
    let idx = (rng_seed as usize) >> 2;
    let pitch = 94 + ((rng_seed >> 12) % 13) as u8;
    match tex_type {
        CHAR_TEX_METAL | CHAR_TEX_VENT | CHAR_TEX_GRATE => {
            const SAMPLES: [&str; 2] = ["weapons/ric_metal-1.wav", "weapons/ric_metal-2.wav"];
            Some((SAMPLES[idx % SAMPLES.len()], 0.70, pitch))
        }
        CHAR_TEX_CONCRETE | CHAR_TEX_TILE => {
            const SAMPLES: [&str; 2] = ["weapons/ric_conc-1.wav", "weapons/ric_conc-2.wav"];
            Some((SAMPLES[idx % SAMPLES.len()], 0.65, pitch))
        }
        _ => None,
    }
}

/// `EV_HLDM_PlayTextureSound` (`client.dll`): the sound of a bullet hitting a surface of texture
/// type `tex_type` at `origin`, on `CHAN_STATIC` of the world entity. The sample is picked with
/// `RandomLong(0, n - 1)` from the type's list, the pitch is `RandomLong(0, 15) + 96`.
pub fn retail_texture_sound(tex_type: u8, origin: Vec3, rng: &mut FxRandom) -> SoundStart {
    // `(samples, volume)`; the attenuation is `0.8` for every list but flesh.
    let (samples, volume, attenuation): (&[&str], f32, f32) = match tex_type {
        b'D' => (
            &[
                "player/pl_dirt1.wav",
                "player/pl_dirt2.wav",
                "player/pl_dirt3.wav",
            ],
            0.9,
            0.8,
        ),
        b'F' => (
            &["weapons/bullet_hit1.wav", "weapons/bullet_hit2.wav"],
            1.0,
            1.0,
        ),
        b'G' => (&["player/pl_grate1.wav", "player/pl_grate4.wav"], 0.9, 0.8),
        b'M' => (&["player/pl_metal1.wav", "player/pl_metal2.wav"], 0.9, 0.8),
        b'N' => (
            &[
                "player/pl_snow1.wav",
                "player/pl_snow2.wav",
                "player/pl_snow3.wav",
                "player/pl_snow4.wav",
            ],
            0.7,
            0.8,
        ),
        b'P' | b'Y' => (
            &[
                "debris/glass1.wav",
                "debris/glass2.wav",
                "debris/glass3.wav",
            ],
            0.8,
            0.8,
        ),
        b'S' => (
            &[
                "player/pl_slosh1.wav",
                "player/pl_slosh3.wav",
                "player/pl_slosh2.wav",
                "player/pl_slosh4.wav",
            ],
            0.9,
            0.8,
        ),
        b'T' => (
            &[
                "player/pl_tile1.wav",
                "player/pl_tile3.wav",
                "player/pl_tile2.wav",
                "player/pl_tile4.wav",
            ],
            0.8,
            0.8,
        ),
        b'V' => (&["player/pl_duct1.wav", "player/pl_duct1.wav"], 0.5, 0.8),
        b'W' => (
            &["debris/wood1.wav", "debris/wood2.wav", "debris/wood3.wav"],
            0.9,
            0.8,
        ),
        // Concrete and every other type.
        _ => (&["player/pl_step1.wav", "player/pl_step2.wav"], 0.9, 0.8),
    };
    let pick = rng.long(0, samples.len() as i32 - 1).max(0) as usize;
    let pitch = (rng.long(0, 15) + 96) as u8;
    SoundStart::by_name(
        samples[pick.min(samples.len() - 1)],
        0,
        chan::STATIC,
        origin,
        volume,
        attenuation,
        pitch,
    )
}

/// The ricochet of `EV_HLDM_DecalGunshot` (`client.dll`): half of the impacts (`RandomLong(0,
/// 32767) < 16383`) whine. Metal and duct (`'M'`, `'V'`) pick `ric_metal-1/2` by the low bit of
/// the draw, everything else `draw % 6` of `ric1..5, ric_conc-1`; volume 1, attenuation 0.8.
pub fn retail_ricochet_sound(tex_type: u8, origin: Vec3, rng: &mut FxRandom) -> Option<SoundStart> {
    let draw = rng.long(0, 0x7FFF);
    if draw >= 0x3FFF {
        return None;
    }
    let sample = if matches!(tex_type, b'M' | b'V') {
        if draw & 1 != 0 {
            "weapons/ric_metal-1.wav"
        } else {
            "weapons/ric_metal-2.wav"
        }
    } else {
        match draw % 6 {
            0 => "weapons/ric1.wav",
            1 => "weapons/ric2.wav",
            2 => "weapons/ric3.wav",
            3 => "weapons/ric4.wav",
            4 => "weapons/ric5.wav",
            _ => "weapons/ric_conc-1.wav",
        }
    };
    Some(SoundStart::by_name(
        sample,
        0,
        chan::AUTO,
        origin,
        1.0,
        0.8,
        100,
    ))
}

/// Build `SoundStart` commands for a bullet impact point on `tex_type`.
pub fn build_impact_sounds(origin: Vec3, tex_type: u8, rng_seed: u32) -> Vec<SoundStart> {
    let mut out = Vec::with_capacity(2);
    let (sample, vol, pitch) = material_impact_sound(tex_type, rng_seed);
    out.push(SoundStart::by_name(
        sample,
        0,
        chan::AUTO,
        origin,
        vol,
        1.2,
        pitch,
    ));
    if let Some((ric, rvol, rpitch)) = ricochet_sound(tex_type, rng_seed) {
        out.push(SoundStart::by_name(
            ric,
            0,
            chan::AUTO,
            origin,
            rvol,
            1.0,
            rpitch,
        ));
    }
    out
}

/// Maps `ReloadSound` message `kind` byte (`1` rifle/pistol, `0` shotgun shell) to retail WAV path.
pub fn reload_sound_path(kind: u8) -> &'static str {
    if kind == 1 {
        "weapons/generic_reload.wav"
    } else {
        "weapons/generic_shot_reload.wav"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_117_texture_sounds_follow_the_retail_lists_channel_and_pitch() {
        let at = Vec3::new(1.0, 2.0, 3.0);
        let mut rng = FxRandom::new(77);
        for (tex, prefix, volume) in [
            (b'M', "player/pl_metal", 0.9),
            (b'G', "player/pl_grate", 0.9),
            (b'D', "player/pl_dirt", 0.9),
            (b'T', "player/pl_tile", 0.8),
            (b'W', "debris/wood", 0.9),
            (b'V', "player/pl_duct", 0.5),
            (b'Y', "debris/glass", 0.8),
            (b'N', "player/pl_snow", 0.7),
            (b'C', "player/pl_step", 0.9),
            (b'?', "player/pl_step", 0.9),
        ] {
            let mut seen = std::collections::BTreeSet::new();
            for _ in 0..60 {
                let s = retail_texture_sound(tex, at, &mut rng);
                let name = s.name.clone().expect("named sample");
                assert!(name.starts_with(prefix), "{} for {}", name, tex as char);
                assert_eq!((s.channel, s.entity), (chan::STATIC, 0));
                assert_eq!(s.origin, at);
                assert!((s.volume - volume).abs() < 1e-6, "{name}");
                assert!((s.attenuation - 0.8).abs() < 1e-6);
                assert!((96..=111).contains(&s.pitch), "pitch {}", s.pitch);
                seen.insert(name);
            }
            assert!(seen.len() >= 2 || tex == b'V', "{tex}: {seen:?}");
        }
    }

    #[test]
    fn gap_117_ricochet_whines_for_half_of_the_hits_with_metal_samples_on_metal() {
        let mut rng = FxRandom::new(9);
        let at = Vec3::ZERO;
        let (mut whines, total) = (0, 4000);
        let mut conc = std::collections::BTreeSet::new();
        for _ in 0..total {
            if let Some(s) = retail_ricochet_sound(b'M', at, &mut rng) {
                whines += 1;
                let n = s.name.unwrap();
                assert!(n == "weapons/ric_metal-1.wav" || n == "weapons/ric_metal-2.wav");
                assert_eq!((s.volume, s.attenuation, s.pitch), (1.0, 0.8, 100));
            }
            if let Some(s) = retail_ricochet_sound(b'C', at, &mut rng) {
                conc.insert(s.name.unwrap());
            }
        }
        let frac = f64::from(whines) / f64::from(total);
        assert!((frac - 0.5).abs() < 0.05, "whine fraction {frac}");
        // `draw % 6`: ric1..5 and ric_conc-1; `ric_conc-2` is unreachable in the original.
        assert_eq!(conc.len(), 6, "{conc:?}");
        assert!(!conc.contains("weapons/ric_conc-2.wav"));
    }

    #[test]
    fn maps_every_surface_material_and_reload_kind() {
        for mat in [
            CHAR_TEX_CONCRETE,
            CHAR_TEX_METAL,
            CHAR_TEX_VENT,
            CHAR_TEX_GRATE,
            CHAR_TEX_TILE,
            CHAR_TEX_WOOD,
            CHAR_TEX_COMPUTER,
            CHAR_TEX_GLASS,
            CHAR_TEX_DIRT,
            CHAR_TEX_SLOSH,
            CHAR_TEX_SNOW,
            CHAR_TEX_FLESH,
        ] {
            let (sample, vol, pitch) = material_impact_sound(mat, 1024);
            assert!(sample.ends_with(".wav"));
            assert!(vol > 0.0 && pitch >= 96);
        }
        assert_eq!(reload_sound_path(1), "weapons/generic_reload.wav");
        assert_eq!(reload_sound_path(0), "weapons/generic_shot_reload.wav");
    }
}
