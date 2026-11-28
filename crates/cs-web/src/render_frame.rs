//! Platform-agnostic 3D render-frame builder and FOV projection seam for `cs-web`.
//!
//! Shared verbatim between `wasm_entry::step_and_render` (on `wasm32-unknown-unknown`) and native
//! regression tests (`cargo test -p cs-web`) so viewmodel clock/lighting/bob/idle, `gl_fog`,
//! `wave_height`, `z_far`, and Hor+/Vert- FOV projections are exercised without duplicating any
//! formula math.

use std::collections::HashMap;

use cs_client::camera::Camera;
use cs_client::render::decal_renderer::DecalSpawn;
use cs_client::render::fog::FogSync;
use cs_client::render::fx_renderer::{FxBeam, FxPoint};
use cs_client::render::lighting::{GpuLightsUniform, TextureFilterMode};
use cs_client::render::mdl_renderer::{StudioInstance, viewmodel_transform_with_angles};
use cs_client::render::scene::SceneFrame;
use cs_client::render::{RenderSettings, SceneDynamicData};
use cs_client::view::FrameView;
use cs_client::view_effects::{calc_view_idle, calc_viewmodel_angles};
use cs_client::world_range::{
    MovevarsCvarSync, Z_NEAR, effective_brightness, effective_wave_height, effective_z_far,
};
use cs_clientcore::hud::CustomDecalInfo;
use cs_clientcore::tempents::DynamicLight;
use glam::{Mat4, Vec3};

use crate::state::WebClientState;

/// Owned viewmodel draw parameters produced by [`build_web_render_frame`].
#[derive(Debug, Clone)]
pub struct WebViewmodelPlan {
    pub path: String,
    pub transform: Mat4,
    pub sequence: i32,
    pub body: i32,
    pub animtime: f32,
    /// Session simulation clock (`sess_now`), never raw DOM `performance.now()`.
    pub now: f32,
    /// Dynamically sampled BSP world lightmap color at the camera (`sample_light_point`).
    pub light_rgb: Vec3,
    pub right_hand: bool,
}

/// World and viewmodel projection matrices plus extracted horizontal/vertical FOV degrees.
#[derive(Debug, Clone, Copy)]
pub struct WebFovProjection {
    pub aspect: f32,
    pub world_proj: Mat4,
    pub viewmodel_proj: Mat4,
    pub world_hfov_deg: f32,
    pub world_vfov_deg: f32,
    pub viewmodel_hfov_deg: f32,
    pub viewmodel_vfov_deg: f32,
}

/// Complete, GPU-independent 3D render-frame plan consumed by `wasm_entry::step_and_render`.
#[derive(Debug, Clone)]
pub struct WebRenderFramePlan {
    pub camera: Camera,
    pub sess_now: f32,
    pub default_fov: f32,
    pub fov_deg: f32,
    pub viewmodel_fov: f32,
    pub gl_widescreen_yfov: bool,
    pub aspect_mode: String,
    pub gamma: f32,
    pub texgamma: f32,
    pub lightgamma: f32,
    pub brightness: f32,
    pub gl_overbright: bool,
    pub direct: f32,
    pub gl_picmip: i32,
    pub gl_max_size: u32,
    pub gl_round_down: i32,
    pub texture_mode: TextureFilterMode,
    pub anisotropy: u16,
    pub msaa_samples: u32,
    pub software_mode: bool,
    pub r_vis: bool,
    pub r_decals: usize,
    pub wave_height: f32,
    pub z_far: f32,
    pub debug_mode: f32,
    pub render_time_sec: f32,
    pub fog: Option<([f32; 3], f32)>,
    pub vm_light_rgb: Vec3,
    pub viewmodel: Option<WebViewmodelPlan>,
    pub beams: Vec<FxBeam>,
    pub points: Vec<FxPoint>,
    pub decals: Vec<DecalSpawn>,
    pub custom_decals: HashMap<u8, CustomDecalInfo>,
    pub lightstyles: [f32; 64],
    pub lights: GpuLightsUniform,
    pub elights: Vec<DynamicLight>,
    pub scene: Option<SceneFrame>,
    pub movevars_sky: Option<(Vec3, Option<[f32; 3]>)>,
    pub local_spray_player: Option<u8>,
}

impl WebRenderFramePlan {
    /// Builds [`RenderSettings`] referencing this frame plan for `Renderer::render_frame`.
    pub fn render_settings(&self) -> RenderSettings<'_> {
        RenderSettings {
            gamma: self.gamma,
            texgamma: self.texgamma,
            lightgamma: self.lightgamma,
            brightness: self.brightness,
            gl_overbright: self.gl_overbright,
            direct: self.direct,
            gl_picmip: self.gl_picmip,
            gl_max_size: self.gl_max_size,
            gl_round_down: self.gl_round_down,
            fov_deg: self.fov_deg,
            viewmodel_fov: self.viewmodel_fov,
            gl_widescreen_yfov: self.gl_widescreen_yfov,
            aspect_mode: &self.aspect_mode,
            texture_mode: self.texture_mode,
            anisotropy: self.anisotropy,
            msaa_samples: self.msaa_samples,
            software_mode: self.software_mode,
            r_vis: self.r_vis,
            r_decals: self.r_decals,
            wave_height: self.wave_height,
            debug_mode: self.debug_mode,
            time_sec: self.render_time_sec,
            fog: self.fog,
        }
    }

    /// Borrows the viewmodel [`StudioInstance`] passed into [`SceneDynamicData`].
    pub fn viewmodel_studio_instance(&self) -> Option<StudioInstance<'_>> {
        self.viewmodel.as_ref().map(|vm| StudioInstance {
            model_path: vm.path.as_str(),
            transform: vm.transform,
            sequence: vm.sequence,
            frame: 0.0,
            animtime: vm.animtime,
            framerate: 1.0,
            now: vm.now,
            body: vm.body,
            light_rgb: vm.light_rgb,
            flip_winding: vm.right_hand,
            attached_model: None,
            ..StudioInstance::default()
        })
    }

    /// Borrows [`SceneDynamicData`] referencing this frame plan and `vfs`.
    pub fn scene_dynamic_data<'a>(
        &'a self,
        vfs: Option<&'a cs_vfs::Vfs>,
        inset: Option<cs_client::render::InsetRequest>,
    ) -> SceneDynamicData<'a> {
        SceneDynamicData {
            vfs,
            viewmodel: self.viewmodel_studio_instance(),
            beams: &self.beams,
            points: &self.points,
            decals: &self.decals,
            custom_decals: Some(&self.custom_decals),
            lightstyles: &self.lightstyles,
            lights: self.lights,
            elights: &self.elights,
            inset,
        }
    }

    /// Computes the exact world and viewmodel perspective projections and effective horizontal /
    /// vertical FOV angles (degrees) for `(viewport_w, viewport_h)`, matching `Renderer::render_frame`.
    pub fn compute_fov_projection(&self, viewport_w: f32, viewport_h: f32) -> WebFovProjection {
        let world_proj = self.camera.proj_matrix_ex_yfov(
            viewport_w,
            viewport_h,
            self.fov_deg,
            &self.aspect_mode,
            self.gl_widescreen_yfov,
            Z_NEAR,
            self.z_far,
        );
        let viewmodel_proj = self.camera.viewmodel_proj_matrix_yfov(
            viewport_w,
            viewport_h,
            self.viewmodel_fov,
            &self.aspect_mode,
            self.gl_widescreen_yfov,
        );
        let aspect = if self.aspect_mode.eq_ignore_ascii_case("4:3_stretch") {
            4.0 / 3.0
        } else if self.aspect_mode.eq_ignore_ascii_case("16:10") {
            16.0 / 10.0
        } else if viewport_w.is_finite() && viewport_h.is_finite() {
            (viewport_w.max(1.0) / viewport_h.max(1.0)).max(0.1)
        } else {
            4.0 / 3.0
        };
        let fov_from_scale =
            |s: f32| -> f32 { 2.0 * (1.0 / s.abs().max(1e-6)).atan().to_degrees() };
        WebFovProjection {
            aspect,
            world_proj,
            viewmodel_proj,
            world_hfov_deg: fov_from_scale(world_proj.x_axis.x),
            world_vfov_deg: fov_from_scale(world_proj.y_axis.y),
            viewmodel_hfov_deg: fov_from_scale(viewmodel_proj.x_axis.x),
            viewmodel_vfov_deg: fov_from_scale(viewmodel_proj.y_axis.y),
        }
    }
}

/// Builds the complete 3D render-frame plan for `cs-web` from live [`WebClientState`],
/// [`FrameView`], and cvar/movevars synchronizers.
pub fn build_web_render_frame(
    state: &mut WebClientState,
    view: Option<FrameView>,
    fog_sync: &mut FogSync,
    movevars_cvar_sync: &mut MovevarsCvarSync,
    time_sec: f32,
    map_wave_height: f32,
) -> WebRenderFramePlan {
    let mut cam = state.camera.clone();
    let default_fov = state.cvars.get_f32("default_fov").clamp(60.0, 120.0);
    let mut fov = default_fov;
    let sess_now = state.session_time() as f32;
    let mut viewmodel_raw: Option<(String, Mat4, i32, i32, f32, bool)> = None;
    let mut beams = Vec::new();
    let mut points = Vec::new();
    let mut decals = Vec::new();
    let mut custom_decals = HashMap::new();
    let mut lightstyles = [1.0f32; 64];
    let mut lights = GpuLightsUniform::default();
    let mut elights = Vec::new();
    let mut fog = None;
    let mut scene = None;

    if let Some(v) = view {
        let v_idlescale = state.cvars.get_f32("v_idlescale");
        let idle = calc_view_idle(
            time_sec,
            if v_idlescale.is_finite() {
                v_idlescale
            } else {
                0.0
            },
        );
        // Retail CS 1.6 keeps world camera Z steady (`cl_bob` applies strictly to viewmodel).
        if let Some(ang) = v.view_angles_override {
            cam.pitch_deg = ang.x.clamp(-89.0, 89.0);
            cam.yaw_deg = ang.y.rem_euclid(360.0);
            cam.roll_deg = ang.z.clamp(-90.0, 90.0);
        } else {
            cam.position += v.shake_origin;
            if state.third_cam.third_person {
                // `CL_CameraOffset`: behind the eye along the camera angles, looking along them.
                let (origin, angles) =
                    state
                        .third_cam
                        .view_from_eye([cam.position.x, cam.position.y, cam.position.z]);
                cam.position = Vec3::new(origin[0], origin[1], origin[2]);
                cam.pitch_deg = angles[0].clamp(-89.0, 89.0);
                cam.yaw_deg = angles[1].rem_euclid(360.0);
            }
            cam.pitch_deg = (cam.pitch_deg + v.punch.x + idle.pitch).clamp(-89.0, 89.0);
            cam.yaw_deg = (cam.yaw_deg + v.punch.y + idle.yaw).rem_euclid(360.0);
            let death_roll = if !v.alive && v.observer_mode == 0 && v.roll_deg.abs() < 1.0 {
                80.0
            } else {
                0.0
            };
            cam.roll_deg =
                (v.punch.z + v.roll_deg + death_roll + v.shake_roll + idle.roll).clamp(-90.0, 90.0);
        }
        fov = (v.fov + v.underwater_fov_delta).clamp(10.0, 120.0);
        if let Some(vm) = v.viewmodel {
            let b = if v.bob.is_finite() { v.bob } else { 0.0 };
            let fov_z = if (fov - 90.0).abs() < 0.5 || (fov - 110.0).abs() < 0.5 {
                1.0
            } else if (fov - 100.0).abs() < 0.5 {
                2.0
            } else if (fov - 80.0).abs() < 0.5 {
                0.5
            } else {
                0.0
            };
            let (view_fwd, _, _) = cs_client::render::scene::angle_vectors(Vec3::new(
                cam.pitch_deg,
                cam.yaw_deg,
                cam.roll_deg,
            ));
            let vm_eye = cam.position
                + Vec3::new(0.0, 0.0, b - 1.0 + fov_z)
                + view_fwd * (b * 0.4)
                + v.viewmodel_lag;
            let (vm_yaw, vm_pitch, vm_roll) =
                calc_viewmodel_angles(cam.yaw_deg, cam.pitch_deg, cam.roll_deg, b, idle);
            let xf = viewmodel_transform_with_angles(
                vm_eye,
                vm_yaw,
                vm_pitch,
                vm_roll,
                Vec3::ZERO,
                vm.right_hand,
            );
            viewmodel_raw = Some((
                vm.path,
                xf,
                vm.sequence,
                vm.body,
                vm.animtime,
                vm.right_hand,
            ));
        }
        beams = v.beams;
        points = v.points;
        decals = v.decals;
        custom_decals = v.custom_decals;
        lightstyles = v.lightstyles;
        lights = v.lights;
        elights = v.elights;
        fog = fog_sync.sync(&mut state.cvars, v.fog);
        scene = Some(v.scene);
    }

    let gamma = state.cvars.get_f32("gamma").clamp(1.8, 3.0);
    let texgamma = state.cvars.get_f32("texgamma").clamp(1.8, 3.0);
    let lightgamma = state.cvars.get_f32("lightgamma").clamp(1.8, 3.0);
    let brightness = effective_brightness(
        state.cvars.get_f32("brightness"),
        state.current_max_clients(),
    );
    let debug_mode =
        if state.cvars.get_bool("r_lightmap") || state.cvars.get_bool("r_lightmap_only") {
            1.0
        } else if state.cvars.get_bool("r_fullbright") {
            2.0
        } else {
            0.0
        };
    let base_vm_fov = state.cvars.get_f32("viewmodel_fov").clamp(50.0, 120.0);
    let viewmodel_fov = (base_vm_fov * (fov / default_fov.max(1.0))).clamp(10.0, 120.0);
    let movevars_world = state.movevars_world_range();
    movevars_cvar_sync.apply(&mut state.cvars, movevars_world);
    let wave_height = effective_wave_height(
        state.cvars.get_f32("gl_wateramp"),
        map_wave_height,
        movevars_world.is_some(),
    );
    let z_far = effective_z_far(movevars_world, state.cvars.get_f32("gl_zmax"));
    let movevars_sky = state.movevars_sky_lighting();
    let decal_limit = state
        .cvars
        .get_i32("mp_decals")
        .min(state.cvars.get_i32("r_decals"))
        .max(0) as usize;
    let aspect_mode = state.cvars.get_str("vid_aspect_mode").to_string();
    let render_time_sec =
        cs_client::render::scene::effective_render_time(scene.as_ref().map(|s| s.time), time_sec);
    let local_spray_player = state.local_slot().map(|s| s.saturating_add(1));
    let vm_light_rgb = state.sample_light_point(cam.position, &lightstyles);
    let viewmodel = viewmodel_raw.map(|(path, transform, sequence, body, animtime, right_hand)| {
        WebViewmodelPlan {
            path,
            transform,
            sequence,
            body,
            animtime,
            now: sess_now,
            light_rgb: vm_light_rgb,
            right_hand,
        }
    });

    WebRenderFramePlan {
        camera: cam,
        sess_now,
        default_fov,
        fov_deg: fov,
        viewmodel_fov,
        gl_widescreen_yfov: state.cvars.get_bool("gl_widescreen_yfov"),
        aspect_mode,
        gamma,
        texgamma,
        lightgamma,
        brightness,
        gl_overbright: state.cvars.get_bool("gl_overbright"),
        direct: state.cvars.get_f32("direct").clamp(0.75, 1.0),
        gl_picmip: state.cvars.get_i32("gl_picmip").clamp(0, 4),
        gl_max_size: state.cvars.get_i32("gl_max_size").clamp(64, 4096) as u32,
        gl_round_down: state.cvars.get_i32("gl_round_down").clamp(0, 3),
        texture_mode: TextureFilterMode::parse(state.cvars.get_str("gl_texturemode")),
        anisotropy: state.cvars.get_i32("gl_ansio").clamp(1, 16) as u16,
        msaa_samples: if state.cvars.get_i32("gl_msaa") >= 4 {
            4
        } else {
            1
        },
        software_mode: state.cvars.get_bool("r_software_mode"),
        r_vis: state.cvars.get_bool("r_vis"),
        r_decals: decal_limit,
        wave_height,
        z_far,
        debug_mode,
        render_time_sec,
        fog,
        vm_light_rgb,
        viewmodel,
        beams,
        points,
        decals,
        custom_decals,
        lightstyles,
        lights,
        elights,
        scene,
        movevars_sky,
        local_spray_player,
    }
}
