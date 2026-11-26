//! GoldSrc right-handed Z-up camera with exact CS 1.6 mouse sensitivity math (`m_yaw = 0.022`).

use glam::{Mat4, Vec3};

#[derive(Debug, Clone)]
pub struct Camera {
    pub position: Vec3,
    /// Horizontal look angle in degrees (0 = +X, 90 = +Y, CCW around +Z).
    pub yaw_deg: f32,
    /// Vertical look angle in degrees (-89 = up, +89 = down, matching GoldSrc pitch).
    pub pitch_deg: f32,
    /// Roll of the view (the punch angle's roll), degrees.
    pub roll_deg: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            position: Vec3::new(0.0, 0.0, 64.0),
            yaw_deg: 0.0,
            pitch_deg: 0.0,
            roll_deg: 0.0,
        }
    }
}

impl Camera {
    pub fn forward(&self) -> Vec3 {
        let yaw = self.yaw_deg.to_radians();
        let pitch = self.pitch_deg.to_radians();
        Vec3::new(
            yaw.cos() * pitch.cos(),
            yaw.sin() * pitch.cos(),
            -pitch.sin(),
        )
        .normalize()
    }

    /// The up vector of the view: world up turned about the view direction by the roll.
    fn view_up(&self) -> Vec3 {
        if !self.roll_deg.is_finite() || self.roll_deg == 0.0 {
            return Vec3::Z;
        }
        let fwd = self.forward();
        if !fwd.is_finite() || fwd.length_squared() < 1e-6 {
            return Vec3::Z;
        }
        glam::Quat::from_axis_angle(fwd.normalize(), self.roll_deg.to_radians()) * Vec3::Z
    }

    pub fn right(&self) -> Vec3 {
        let yaw = self.yaw_deg.to_radians();
        // Right vector in horizontal XY plane for right-handed Z-up
        Vec3::new(yaw.sin(), -yaw.cos(), 0.0).normalize()
    }

    /// Apply raw mouse delta using exact GoldSrc `sensitivity * m_yaw / m_pitch` degrees per count.
    pub fn apply_mouse_delta(
        &mut self,
        dx: f32,
        dy: f32,
        sensitivity: f32,
        m_yaw: f32,
        m_pitch: f32,
    ) {
        self.apply_mouse_delta_clamped(dx, dy, sensitivity, m_yaw, m_pitch, 89.0, 89.0);
    }

    /// Apply raw mouse delta with configurable `cl_pitchup` and `cl_pitchdown` limits.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_mouse_delta_clamped(
        &mut self,
        dx: f32,
        dy: f32,
        sensitivity: f32,
        m_yaw: f32,
        m_pitch: f32,
        pitch_up: f32,
        pitch_down: f32,
    ) {
        if !(dx.is_finite()
            && dy.is_finite()
            && sensitivity.is_finite()
            && m_yaw.is_finite()
            && m_pitch.is_finite())
        {
            return;
        }
        let max_up = if pitch_up.is_finite() {
            pitch_up.clamp(1.0, 89.9)
        } else {
            89.0
        };
        let max_dn = if pitch_down.is_finite() {
            pitch_down.clamp(1.0, 89.9)
        } else {
            89.0
        };
        let yaw = if self.yaw_deg.is_finite() {
            self.yaw_deg
        } else {
            0.0
        };
        let pitch = if self.pitch_deg.is_finite() {
            self.pitch_deg
        } else {
            0.0
        };
        self.yaw_deg = (yaw - dx * sensitivity * m_yaw).rem_euclid(360.0);
        self.pitch_deg = (pitch + dy * sensitivity * m_pitch).clamp(-max_up, max_dn);
    }

    pub fn view_matrix(&self) -> Mat4 {
        look_to_rh(self.position, self.forward(), self.view_up())
    }

    /// Rotation-only view matrix for skybox rendering (centered on camera).
    pub fn sky_view_matrix(&self) -> Mat4 {
        look_to_rh(Vec3::ZERO, self.forward(), self.view_up())
    }

    /// Projection matrix honoring `gl_widescreen_yfov`:
    /// - `gl_widescreen_yfov = true` (Build 10210 Hor+ default): anchors vertical FOV to the
    ///   4:3 vertical FOV corresponding to `fov_deg` (~73.74 deg at 90 deg), expanding horizontal
    ///   FOV on widescreen viewports (~106.26 deg at 16:9).
    /// - `gl_widescreen_yfov = false` (classic GoldSrc Vert-): keeps horizontal FOV fixed at
    ///   `fov_deg` across all aspect ratios, narrowing vertical FOV on widescreen viewports.
    #[allow(clippy::too_many_arguments)]
    pub fn proj_matrix_ex_yfov(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        fov_deg: f32,
        aspect_mode: &str,
        gl_widescreen_yfov: bool,
        z_near: f32,
        z_far: f32,
    ) -> Mat4 {
        let safe_fov = if fov_deg.is_finite() { fov_deg } else { 90.0 };
        let fov_clamped = safe_fov.clamp(10.0, 120.0);
        let aspect = if aspect_mode.eq_ignore_ascii_case("4:3_stretch") {
            4.0 / 3.0
        } else if aspect_mode.eq_ignore_ascii_case("16:10") {
            16.0 / 10.0
        } else if viewport_w.is_finite() && viewport_h.is_finite() {
            (viewport_w.max(1.0) / viewport_h.max(1.0)).max(0.1)
        } else {
            4.0 / 3.0
        };
        let vfov = calc_vertical_fov_rad(fov_clamped, aspect, gl_widescreen_yfov);
        perspective_rh_zo(vfov, aspect, z_near.max(0.5), z_far.max(z_near + 1.0))
    }

    /// Hor+ projection matrix anchored to the 4:3 vertical FOV corresponding to `fov_deg`
    /// (`gl_widescreen_yfov = true` Build 10210 default).
    pub fn proj_matrix_ex(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        fov_deg: f32,
        aspect_mode: &str,
        z_near: f32,
        z_far: f32,
    ) -> Mat4 {
        self.proj_matrix_ex_yfov(
            viewport_w,
            viewport_h,
            fov_deg,
            aspect_mode,
            true,
            z_near,
            z_far,
        )
    }

    /// Compute wgpu-compatible right-handed perspective matrix (`z in [0, 1]`) with configurable
    /// `gl_widescreen_yfov` (`true` = Build 10210 Hor+, `false` = classic GoldSrc Vert-).
    pub fn proj_matrix_yfov(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        fov_deg: f32,
        aspect_mode: &str,
        gl_widescreen_yfov: bool,
    ) -> Mat4 {
        self.proj_matrix_ex_yfov(
            viewport_w,
            viewport_h,
            fov_deg,
            aspect_mode,
            gl_widescreen_yfov,
            4.0,
            16384.0,
        )
    }

    /// Compute wgpu-compatible right-handed perspective matrix (`z in [0, 1]`)
    /// using GoldSrc Hor+ FOV (`gl_widescreen_yfov = true`).
    pub fn proj_matrix(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        fov_deg: f32,
        aspect_mode: &str,
    ) -> Mat4 {
        self.proj_matrix_yfov(viewport_w, viewport_h, fov_deg, aspect_mode, true)
    }

    /// Projection matrix with `z_near = 1.0`, configurable `viewmodel_fov`, and
    /// `gl_widescreen_yfov` for first-person weapons.
    pub fn viewmodel_proj_matrix_yfov(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        viewmodel_fov: f32,
        aspect_mode: &str,
        gl_widescreen_yfov: bool,
    ) -> Mat4 {
        self.proj_matrix_ex_yfov(
            viewport_w,
            viewport_h,
            viewmodel_fov,
            aspect_mode,
            gl_widescreen_yfov,
            1.0,
            256.0,
        )
    }

    /// Projection matrix with `z_near = 1.0` and configurable `viewmodel_fov` for first-person weapons.
    pub fn viewmodel_proj_matrix_fov(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        viewmodel_fov: f32,
        aspect_mode: &str,
    ) -> Mat4 {
        self.viewmodel_proj_matrix_yfov(viewport_w, viewport_h, viewmodel_fov, aspect_mode, true)
    }

    /// Projection matrix with `z_near = 1.0` for first-person weapon viewmodels.
    pub fn viewmodel_proj_matrix(
        &self,
        viewport_w: f32,
        viewport_h: f32,
        aspect_mode: &str,
    ) -> Mat4 {
        self.viewmodel_proj_matrix_fov(viewport_w, viewport_h, 90.0, aspect_mode)
    }
}

/// Computes vertical FOV in radians from horizontal `fov_deg` and viewport `aspect`:
/// - `gl_widescreen_yfov = true` (Hor+): preserves 4:3 vertical FOV (`tan(hfov/2) * 3/4`).
/// - `gl_widescreen_yfov = false` (Vert-): preserves horizontal FOV (`tan(hfov/2) / aspect`).
pub fn calc_vertical_fov_rad(fov_deg: f32, aspect: f32, gl_widescreen_yfov: bool) -> f32 {
    let half_tan = (fov_deg.clamp(10.0, 120.0).to_radians() * 0.5).tan();
    let denom = if gl_widescreen_yfov {
        4.0 / 3.0
    } else {
        aspect.max(0.1)
    };
    2.0 * (half_tan / denom).atan()
}

/// Right-handed look-to view matrix mapping `dir` to `-Z` and `up` to `+Y` in view space.
fn look_to_rh(eye: Vec3, dir: Vec3, up: Vec3) -> Mat4 {
    let f = dir.normalize();
    let s = f.cross(up).normalize();
    let u = s.cross(f);
    Mat4::from_cols(
        glam::Vec4::new(s.x, u.x, -f.x, 0.0),
        glam::Vec4::new(s.y, u.y, -f.y, 0.0),
        glam::Vec4::new(s.z, u.z, -f.z, 0.0),
        glam::Vec4::new(-s.dot(eye), -u.dot(eye), f.dot(eye), 1.0),
    )
}

/// Right-handed perspective projection mapping depth to `[0, 1]` for `wgpu`.
fn perspective_rh_zo(fov_y_radians: f32, aspect_ratio: f32, z_near: f32, z_far: f32) -> Mat4 {
    let f = 1.0 / (0.5 * fov_y_radians).tan();
    let r = z_far / (z_near - z_far);
    Mat4::from_cols(
        glam::Vec4::new(f / aspect_ratio, 0.0, 0.0, 0.0),
        glam::Vec4::new(0.0, f, 0.0, 0.0),
        glam::Vec4::new(0.0, 0.0, r, -1.0),
        glam::Vec4::new(0.0, 0.0, r * z_near, 0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_projects_point_in_front_into_wgpu_ndc() {
        let cam = Camera::default();
        let vp = cam.proj_matrix(1280.0, 800.0, 90.0, "widescreen") * cam.view_matrix();
        let target = cam.position + cam.forward() * 100.0;
        let clip = vp * target.extend(1.0);
        let ndc = clip.truncate() / clip.w;
        assert!(ndc.x.abs() < 1e-4);
        assert!(ndc.y.abs() < 1e-4);
        assert!(ndc.z > 0.0 && ndc.z < 1.0);
    }

    #[test]
    fn roll_sign_and_non_finite_guards_hold() {
        let mut cam = Camera {
            roll_deg: 90.0,
            ..Camera::default()
        };
        let up = cam.view_up();
        assert!((up - Vec3::new(0.0, -1.0, 0.0)).length() < 1e-5, "{up:?}");

        cam.apply_mouse_delta(f32::NAN, 10.0, 3.0, 0.022, 0.022);
        assert!(cam.yaw_deg.is_finite() && cam.pitch_deg.is_finite());

        cam.roll_deg = f32::NAN;
        assert_eq!(cam.view_up(), Vec3::Z);
        let vm = cam.view_matrix();
        let pm = cam.proj_matrix(f32::NAN, 800.0, f32::NAN, "widescreen");
        assert!(vm.is_finite() && pm.is_finite());
    }

    #[test]
    fn gl_widescreen_yfov_switches_between_hor_plus_and_vert_minus() {
        let cam = Camera::default();
        let p_43_hor = cam.proj_matrix_yfov(800.0, 600.0, 90.0, "widescreen", true);
        let p_43_vert = cam.proj_matrix_yfov(800.0, 600.0, 90.0, "widescreen", false);
        // At 4:3, Hor+ and Vert- produce identical projection matrices (~73.74 deg vfov, 90 deg hfov).
        assert!((p_43_hor.x_axis.x - p_43_vert.x_axis.x).abs() < 1e-5);
        assert!((p_43_hor.y_axis.y - p_43_vert.y_axis.y).abs() < 1e-5);

        let p_169_hor = cam.proj_matrix_yfov(1920.0, 1080.0, 90.0, "widescreen", true);
        let p_169_vert = cam.proj_matrix_yfov(1920.0, 1080.0, 90.0, "widescreen", false);

        // Hor+ (`gl_widescreen_yfov 1`): vertical focal length (`y_axis.y`) stays identical to 4:3,
        // while horizontal focal length (`x_axis.x`) shrinks (~106.26 deg hfov).
        assert!(
            (p_169_hor.y_axis.y - p_43_hor.y_axis.y).abs() < 1e-5,
            "Hor+ must preserve 4:3 vertical FOV"
        );
        let hfov_hor = 2.0 * (1.0 / p_169_hor.x_axis.x).atan().to_degrees();
        assert!(
            (hfov_hor - 106.2602).abs() < 0.05,
            "expected ~106.26 deg Hor+ hfov at 16:9, got {hfov_hor}"
        );

        // Vert- (`gl_widescreen_yfov 0`): horizontal focal length (`x_axis.x`) stays locked to 90 deg,
        // while vertical FOV narrows to ~58.72 deg at 16:9.
        let hfov_vert = 2.0 * (1.0 / p_169_vert.x_axis.x).atan().to_degrees();
        let vfov_vert = 2.0 * (1.0 / p_169_vert.y_axis.y).atan().to_degrees();
        assert!(
            (hfov_vert - 90.0).abs() < 0.05,
            "expected 90 deg Vert- hfov at 16:9, got {hfov_vert}"
        );
        assert!(
            (vfov_vert - 58.7155).abs() < 0.05,
            "expected ~58.72 deg Vert- vfov at 16:9, got {vfov_vert}"
        );
        assert!(
            p_169_vert.y_axis.y > p_169_hor.y_axis.y,
            "Vert- must crop vertical FOV relative to Hor+ on 16:9"
        );

        // Viewmodel projection honors gl_widescreen_yfov identically.
        let vm_hor = cam.viewmodel_proj_matrix_yfov(1920.0, 1080.0, 90.0, "widescreen", true);
        let vm_vert = cam.viewmodel_proj_matrix_yfov(1920.0, 1080.0, 90.0, "widescreen", false);
        assert!((vm_hor.x_axis.x - p_169_hor.x_axis.x).abs() < 1e-5);
        assert!((vm_vert.x_axis.x - p_169_vert.x_axis.x).abs() < 1e-5);
    }
}
