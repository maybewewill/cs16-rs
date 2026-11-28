//! Retail fog policy (GAP-143).
//!
//! Retail Build 10210 uses one global `GL_EXP2` fog (`hw.dll` fog-on routine: mode `GL_EXP2`,
//! density from `FogParams`, colour from `Fog`). The translucent-entity loop switches `GL_FOG`
//! off for every entity and switches it back on only for brush models whose render mode is not
//! `kRenderGlow` / `kRenderTransAdd`; sprites, the client's transparent triangles (beams, tracers,
//! particles) and the sky box draw with fog off (the client passes `FogParams(density, 0)`, so the
//! sky is not fogged either). Additive meshes of an otherwise opaque studio model keep fog on and
//! are attenuated towards black so they never become a glowing grey box.
//!
//! The decision is made on the CPU and encoded into the per-draw fog uniform, so the shaders only
//! ever evaluate `mix(fog_colour, rgb, exp(-(d * density)^2))`:
//! `None` -> density 0, `Mix` -> the map fog, `Attenuate` -> fog colour black (`rgb *= f`).

use crate::render::scene::EntRenderMode;

/// What a draw class does with the frame fog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FogApplication {
    /// Fog disabled for this draw.
    None,
    /// `GL_EXP2` blend towards the fog colour.
    Mix,
    /// Additive content inside fog: scale the colour by the fog factor (black fog colour).
    Attenuate,
}

/// The draw classes the retail loop distinguishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FogDrawClass {
    /// World surfaces.
    World,
    /// A brush entity with its networked render mode.
    BrushEntity(EntRenderMode),
    /// A studio model with its networked render mode; `additive_mesh` is `STUDIO_NF_ADDITIVE`.
    Studio {
        mode: EntRenderMode,
        additive_mesh: bool,
    },
    /// `R_DrawSpriteModel`.
    Sprite,
    /// Client transparent triangles: beams, tracers, particles, glows.
    Fx,
    /// The sky box.
    Sky,
}

/// Fog policy of a draw class.
pub fn fog_application(class: FogDrawClass) -> FogApplication {
    match class {
        FogDrawClass::World => FogApplication::Mix,
        FogDrawClass::BrushEntity(EntRenderMode::Glow | EntRenderMode::TransAdd) => {
            FogApplication::None
        }
        FogDrawClass::BrushEntity(_) => FogApplication::Mix,
        FogDrawClass::Studio {
            mode: EntRenderMode::Normal,
            additive_mesh,
        } => {
            if additive_mesh {
                FogApplication::Attenuate
            } else {
                FogApplication::Mix
            }
        }
        FogDrawClass::Studio { .. } => FogApplication::None,
        FogDrawClass::Sprite | FogDrawClass::Fx | FogDrawClass::Sky => FogApplication::None,
    }
}

/// `[r, g, b, density]` for a draw's fog uniform.
pub fn fog_uniform(fog: Option<([f32; 3], f32)>, app: FogApplication) -> [f32; 4] {
    match (fog, app) {
        (Some((rgb, density)), FogApplication::Mix) if density > 0.0 => {
            [rgb[0], rgb[1], rgb[2], density]
        }
        (Some((_, density)), FogApplication::Attenuate) if density > 0.0 => {
            [0.0, 0.0, 0.0, density]
        }
        _ => [0.0, 0.0, 0.0, 0.0],
    }
}

/// `(rgb 0..1, density)` read back from the `cl_fog_*` cvars (`HUD_DrawTransparentTriangles`
/// reads them every frame; colours are `0..255`). `None` when fog is off.
pub fn fog_from_cvar_values(
    density: f32,
    r: f32,
    g: f32,
    b: f32,
    gl_fog: bool,
) -> Option<([f32; 3], f32)> {
    if !gl_fog || density.is_nan() || density <= 0.0 {
        return None;
    }
    Some((
        [
            (r / 255.0).clamp(0.0, 1.0),
            (g / 255.0).clamp(0.0, 1.0),
            (b / 255.0).clamp(0.0, 1.0),
        ],
        density,
    ))
}

/// The `cl_fog_density`, `cl_fog_r`, `cl_fog_g`, `cl_fog_b` values the `Fog` user message writes
/// (all zero when the map has no fog).
pub fn fog_message_cvar_values(fog: Option<([f32; 3], f32)>) -> [(&'static str, String); 4] {
    let (rgb, density) = fog.unwrap_or(([0.0; 3], 0.0));
    let c = |v: f32| format!("{}", (v * 255.0).round());
    [
        ("cl_fog_density", format!("{density}")),
        ("cl_fog_r", c(rgb[0])),
        ("cl_fog_g", c(rgb[1])),
        ("cl_fog_b", c(rgb[2])),
    ]
}

/// Remembers the last Fog message written into the cvars.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FogSync {
    last_msg: Option<Option<([f32; 3], f32)>>,
}

impl FogSync {
    /// Writes the Fog message into the `cl_fog_*` cvars when it changed (a new level without fog
    /// zeroes them), then returns the fog the renderer uses, read back from the cvars.
    pub fn sync(
        &mut self,
        cvars: &mut cs_cvar::CVarRegistry,
        msg_fog: Option<([f32; 3], f32)>,
    ) -> Option<([f32; 3], f32)> {
        if self.last_msg != Some(msg_fog) {
            for (name, value) in fog_message_cvar_values(msg_fog) {
                cvars.set(name, value);
            }
            self.last_msg = Some(msg_fog);
        }
        fog_from_cvar_values(
            cvars.get_f32("cl_fog_density"),
            cvars.get_f32("cl_fog_r"),
            cvars.get_f32("cl_fog_g"),
            cvars.get_f32("cl_fog_b"),
            cvars.get_bool("gl_fog"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOG: Option<([f32; 3], f32)> = Some(([0.5, 0.4, 0.3], 0.002));

    #[test]
    fn gap_143_additive_brush_sprite_fx_sky_are_not_fogged_but_world_is() {
        for mode in [EntRenderMode::Glow, EntRenderMode::TransAdd] {
            assert_eq!(
                fog_application(FogDrawClass::BrushEntity(mode)),
                FogApplication::None
            );
        }
        for mode in [
            EntRenderMode::Normal,
            EntRenderMode::TransColor,
            EntRenderMode::TransTexture,
            EntRenderMode::TransAlpha,
        ] {
            assert_eq!(
                fog_application(FogDrawClass::BrushEntity(mode)),
                FogApplication::Mix
            );
        }
        assert_eq!(fog_application(FogDrawClass::World), FogApplication::Mix);
        for class in [FogDrawClass::Sprite, FogDrawClass::Fx, FogDrawClass::Sky] {
            assert_eq!(fog_uniform(FOG, fog_application(class))[3], 0.0);
        }
    }

    #[test]
    fn gap_143_additive_studio_mesh_attenuates_towards_black_not_fog_colour() {
        let app = fog_application(FogDrawClass::Studio {
            mode: EntRenderMode::Normal,
            additive_mesh: true,
        });
        assert_eq!(app, FogApplication::Attenuate);
        assert_eq!(fog_uniform(FOG, app), [0.0, 0.0, 0.0, 0.002]);
        let mix = fog_uniform(
            FOG,
            fog_application(FogDrawClass::Studio {
                mode: EntRenderMode::Normal,
                additive_mesh: false,
            }),
        );
        assert_eq!(mix, [0.5, 0.4, 0.3, 0.002]);
        assert_eq!(
            fog_application(FogDrawClass::Studio {
                mode: EntRenderMode::TransAdd,
                additive_mesh: true
            }),
            FogApplication::None
        );
    }

    #[test]
    fn gap_143_cl_fog_cvars_drive_the_fog_and_gl_fog_gates_it() {
        let mut cv = cs_cvar::CVarRegistry::new_with_defaults();
        let mut sync = FogSync::default();
        // No Fog message: no fog.
        assert_eq!(sync.sync(&mut cv, None), None);
        // The Fog message (colour 0..1 in the view, 0..255 in the cvars).
        let fog = sync.sync(&mut cv, FOG).expect("fog on");
        assert_eq!(cv.get_f32("cl_fog_r"), 128.0);
        assert!((fog.0[0] - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(fog.1, 0.002);
        // The user overrides the density from the console: the renderer follows the cvar.
        cv.set("cl_fog_density", "0.01");
        let fog = sync.sync(&mut cv, FOG).expect("override kept");
        assert_eq!(fog.1, 0.01);
        // gl_fog 0 disables it; a new level (no fog message) zeroes the cvars.
        cv.set("gl_fog", "0");
        assert_eq!(sync.sync(&mut cv, FOG), None);
        cv.set("gl_fog", "1");
        assert_eq!(sync.sync(&mut cv, None), None);
        assert_eq!(cv.get_f32("cl_fog_density"), 0.0);
    }
}
