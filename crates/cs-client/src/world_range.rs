//! Client-side mirror of the server's `movevars.zmax` / `movevars.wateramp` (Build 10210).
//!
//! Retail `hw.dll` parses `svc_newmovevars` and, whenever the received `zmax` / `wateramp`
//! differ from the client's `gl_zmax` / `gl_wateramp` cvars, writes the received values into
//! those cvars. The world projection's far plane is then `zmax` and the water wave amplitude is
//! `gl_wateramp`. The server fills `zmax` from `sv_zmax`, which `worldspawn` `MaxRange` sets, so
//! map-specific view distances and wave heights reach the renderer through this path.

use cs_cvar::CVarRegistry;

/// Retail `gl_zmax` default and the smallest far plane the projection accepts.
pub const DEFAULT_Z_FAR: f32 = 4096.0;
/// Near plane of the world projection (`glFrustum(.., 4.0, zmax)` in retail).
pub const Z_NEAR: f32 = 4.0;

/// Remembers the last movevars pair applied so a user edit of `gl_zmax` / `gl_wateramp` is only
/// overwritten when the server actually sends a different value (retail compares on parse).
#[derive(Debug, Default, Clone)]
pub struct MovevarsCvarSync {
    last: Option<(f32, f32)>,
}

impl MovevarsCvarSync {
    /// Applies `(zmax, wateramp)` from the active session's movevars (`None` while not connected).
    pub fn apply(&mut self, cvars: &mut CVarRegistry, movevars: Option<(f32, f32)>) {
        let Some((zmax, wave)) = movevars else {
            self.last = None;
            return;
        };
        if self.last == Some((zmax, wave)) {
            return;
        }
        self.last = Some((zmax, wave));
        if zmax.is_finite() && cvars.get_f32("gl_zmax") != zmax {
            cvars.set("gl_zmax", zmax.to_string());
        }
        if wave.is_finite() && cvars.get_f32("gl_wateramp") != wave {
            cvars.set("gl_wateramp", wave.to_string());
        }
    }
}

/// Far plane for the world projection from `gl_zmax`.
pub fn z_far_from_cvar(gl_zmax: f32) -> f32 {
    if gl_zmax.is_finite() && gl_zmax > Z_NEAR {
        gl_zmax
    } else {
        DEFAULT_Z_FAR
    }
}

/// Far plane for the frame. Retail's `R_SetupGL` frustum reads `movevars.zmax` directly (the
/// `gl_zmax` cvar is only a mirror written on `svc_newmovevars`), so the server value wins over a
/// console edit; without a server the cvar default applies.
pub fn effective_z_far(movevars: Option<(f32, f32)>, gl_zmax: f32) -> f32 {
    match movevars {
        Some((zmax, _)) if zmax.is_finite() && zmax > Z_NEAR => zmax,
        _ => z_far_from_cvar(gl_zmax),
    }
}

/// Water wave amplitude for the frame: `gl_wateramp` (kept in sync with `movevars.wateramp`).
/// Without a server (menu background map) the map's own `WaveHeight` can still raise it.
pub fn effective_wave_height(gl_wateramp: f32, map_wave: f32, have_movevars: bool) -> f32 {
    let wateramp = if gl_wateramp.is_finite() {
        gl_wateramp.max(0.0)
    } else {
        0.0
    };
    if have_movevars {
        wateramp
    } else {
        wateramp.max(map_wave.max(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cvars() -> CVarRegistry {
        CVarRegistry::new_with_defaults()
    }

    #[test]
    fn gap_142_gl_wateramp_defaults_to_retail_value() {
        let c = cvars();
        assert!((c.get_f32("gl_wateramp") - 0.3).abs() < 1e-6);
        assert_eq!(c.get_f32("gl_zmax"), 4096.0);
    }

    #[test]
    fn gap_142_movevars_wateramp_drives_wave_height() {
        let mut c = cvars();
        let mut sync = MovevarsCvarSync::default();
        sync.apply(&mut c, Some((4096.0, 2.5)));
        assert_eq!(c.get_f32("gl_wateramp"), 2.5);
        assert_eq!(
            effective_wave_height(c.get_f32("gl_wateramp"), 0.0, true),
            2.5
        );
        // A server that disables waves wins over the map's WaveHeight.
        sync.apply(&mut c, Some((4096.0, 0.0)));
        assert_eq!(
            effective_wave_height(c.get_f32("gl_wateramp"), 3.0, true),
            0.0
        );
        // No server: the map's own WaveHeight may still apply.
        assert_eq!(effective_wave_height(0.3, 3.0, false), 3.0);
        assert_eq!(effective_wave_height(f32::NAN, 0.0, false), 0.0);
    }

    #[test]
    fn gap_144_movevars_zmax_sets_far_plane_and_projection() {
        let mut c = cvars();
        let mut sync = MovevarsCvarSync::default();
        assert_eq!(z_far_from_cvar(c.get_f32("gl_zmax")), 4096.0);
        sync.apply(&mut c, Some((12000.0, 0.0)));
        let z_far = z_far_from_cvar(c.get_f32("gl_zmax"));
        assert_eq!(z_far, 12000.0);
        let cam = crate::camera::Camera::default();
        let p = cam.proj_matrix_ex_yfov(800.0, 600.0, 90.0, "widescreen", true, Z_NEAR, z_far);
        // A point exactly at the far plane maps to NDC depth 1; beyond it is clipped.
        let at_far = p.project_point3(glam::Vec3::new(0.0, 0.0, -z_far));
        assert!((at_far.z - 1.0).abs() < 1e-3, "{}", at_far.z);
        let short = cam.proj_matrix_ex_yfov(800.0, 600.0, 90.0, "widescreen", true, Z_NEAR, 4096.0);
        let beyond = short.project_point3(glam::Vec3::new(0.0, 0.0, -8000.0));
        assert!(beyond.z > 1.0);
    }

    #[test]
    fn gap_144_user_edit_survives_until_server_changes_movevars() {
        let mut c = cvars();
        let mut sync = MovevarsCvarSync::default();
        sync.apply(&mut c, Some((8192.0, 0.0)));
        c.set("gl_zmax", "2048");
        sync.apply(&mut c, Some((8192.0, 0.0)));
        assert_eq!(c.get_f32("gl_zmax"), 2048.0);
        sync.apply(&mut c, Some((9000.0, 0.0)));
        assert_eq!(c.get_f32("gl_zmax"), 9000.0);
        // The frustum follows the server's zmax even after a console edit of the mirror cvar.
        assert_eq!(
            effective_z_far(Some((9000.0, 0.0)), c.get_f32("gl_zmax")),
            9000.0
        );
        assert_eq!(effective_z_far(None, 2048.0), 2048.0);
        assert_eq!(effective_z_far(Some((f32::NAN, 0.0)), 2048.0), 2048.0);
        assert_eq!(z_far_from_cvar(f32::NAN), 4096.0);
        assert_eq!(z_far_from_cvar(1.0), 4096.0);
    }
}

/// The `brightness` cvar as the renderer sees it: hw.dll `V_CheckGamma` (`0x10231470`) rewrites
/// the cvar to `2.0` when it is above that with more than one client in the game
/// (`sub_101D2BF0() > 1`), and otherwise keeps it inside `0.0..=100.0`. A non finite value is 0.
pub fn effective_brightness(brightness: f32, max_clients: u8) -> f32 {
    if !brightness.is_finite() {
        return 0.0;
    }
    let mut value = brightness.clamp(0.0, 100.0);
    if max_clients > 1 {
        value = value.min(2.0);
    }
    value
}

#[cfg(test)]
mod brightness_tests {
    use super::effective_brightness;

    #[test]
    fn gap_160_brightness_is_capped_at_2_with_more_than_one_client_and_100_otherwise() {
        // Singleplayer, demo playback and a server with no slots known yet (`max_clients() == 0`).
        for solo in [0u8, 1] {
            assert_eq!(effective_brightness(2.5, solo), 2.5);
            assert_eq!(effective_brightness(250.0, solo), 100.0);
        }
        assert_eq!(effective_brightness(2.5, 2), 2.0);
        assert_eq!(effective_brightness(1.5, 32), 1.5);
        assert_eq!(effective_brightness(-1.0, 1), 0.0);
        assert_eq!(effective_brightness(f32::NAN, 1), 0.0);
    }
}
