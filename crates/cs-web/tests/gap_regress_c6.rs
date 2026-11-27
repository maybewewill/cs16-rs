//! C6 fix-round-2 regression test for GAP-223 on the `cs-web` native-compilable seam.
//!
//! `cs-web/src/wasm_entry.rs` is `#[cfg(target_arch = "wasm32")]`-gated in `crates/cs-web/src/lib.rs`,
//! so the closest native-compilable `cs-web` seam is `WebClientState` (`crates/cs-web/src/state.rs`),
//! which drives the browser session, cvars (`default_fov`, `viewmodel_fov`), `FrameView` (`fov == 55.0`
//! with visible viewmodel for AUG/SG552 zoom), and `Camera::viewmodel_proj_matrix_yfov` consumed by
//! `wasm_entry.rs:1050-1051`.

use cs_assets::demo_pack::{DEMO_MAP_NAME, build_instant_demo_pack};
use cs_client::camera::Camera;
use cs_web::state::{SessionMode, WebClientState};

fn new_demo_web_state() -> WebClientState {
    let mut st = WebClientState::default();
    st.cvars.set("bot_quota", "0");
    st.cvars.set("mp_freezetime", "0");
    st.cvars.set("mp_startmoney", "16000");
    st.cvars.set("mp_buy_anywhere", "1");
    let pack = build_instant_demo_pack();
    st.set_vfs(pack.to_vfs());
    st.start_local(DEMO_MAP_NAME, 0)
        .expect("WebClientState start_local demo map");
    st.mark_map_loaded(DEMO_MAP_NAME);
    if let SessionMode::Local { game, .. } = &mut st.session {
        let _ = game.console("mp_freezetime 0");
        let _ = game.console("mp_buy_anywhere 1");
        let _ = game.console("mp_startmoney 16000");
    }
    st
}

fn step_web_until_view(
    st: &mut WebClientState,
    frames: usize,
) -> Option<cs_client::view::FrameView> {
    let mut last = None;
    for _ in 0..frames {
        if let Some(fv) = st.step(0.016).view {
            last = Some(fv);
        }
    }
    last
}

#[test]
fn gap_223_cs_web_aug_and_sg552_55_deg_zoom_preserves_viewmodel_and_scales_fov_inputs() {
    for (team, weapon_cmd) in [("2", "aug"), ("1", "sg552")] {
        let mut st = new_demo_web_state();
        step_web_until_view(&mut st, 20);
        st.exec_console(&format!("jointeam {team}"));
        step_web_until_view(&mut st, 10);
        st.exec_console("joinclass 1");
        step_web_until_view(&mut st, 25);

        st.exec_console(weapon_cmd);
        let fv_unzoomed = step_web_until_view(&mut st, 25)
            .unwrap_or_else(|| panic!("{weapon_cmd}: expected unzoomed FrameView"));
        let default_fov = st.cvars.get_f32("default_fov").clamp(60.0, 120.0);
        assert!(
            (fv_unzoomed.fov - default_fov).abs() < 0.5,
            "{weapon_cmd}: expected unzoomed fov == default_fov ({default_fov}), got {}",
            fv_unzoomed.fov
        );
        assert!(
            fv_unzoomed.viewmodel.is_some(),
            "{weapon_cmd}: viewmodel must be visible unzoomed"
        );

        // Secondary attack engages AUG/SG552 55-degree optical zoom.
        st.exec_console("+attack2");
        let mut fv_zoomed = None;
        for _ in 0..30 {
            if let Some(fv) = st.step(0.016).view
                && (fv.fov - 55.0).abs() < 0.5
            {
                fv_zoomed = Some(fv);
                break;
            }
        }
        st.exec_console("-attack2");
        let fv_zoomed = fv_zoomed.unwrap_or_else(|| {
            panic!("{weapon_cmd}: cs-web WebClientState must reach 55-degree zoom FOV")
        });
        assert!(
            (fv_zoomed.fov - 55.0).abs() < 0.5,
            "{weapon_cmd}: expected 55-degree zoom FOV, got {}",
            fv_zoomed.fov
        );
        assert!(
            fv_zoomed.viewmodel.is_some(),
            "{weapon_cmd}: 55-degree zoom must keep viewmodel visible (unlike <=40 deg sniper scope)"
        );

        // Verify `WebClientState` zoom sensitivity scaling tracks `55 / default_fov`.
        let zoom_ratio = st.cvars.get_f32("zoom_sensitivity_ratio");
        let expected_sens = (fv_zoomed.fov / default_fov) * zoom_ratio;
        assert!(
            (st.mouse_sens_scale - expected_sens).abs() < 1e-3,
            "{weapon_cmd}: cs-web mouse_sens_scale expected {expected_sens}, got {}",
            st.mouse_sens_scale
        );

        // Verify the `wasm_entry.rs:1050-1051` cvar inputs (`viewmodel_fov`, `default_fov`, `fv.fov`)
        // drive `Camera::viewmodel_proj_matrix_yfov` with narrowed projection when zoomed.
        let base_vm_fov = st.cvars.get_f32("viewmodel_fov").clamp(50.0, 120.0);
        let unzoomed_vm_fov = (base_vm_fov * (fv_unzoomed.fov / default_fov)).clamp(10.0, 120.0);
        let zoomed_vm_fov = (base_vm_fov * (fv_zoomed.fov / default_fov)).clamp(10.0, 120.0);
        assert!(
            zoomed_vm_fov < unzoomed_vm_fov - 20.0,
            "{weapon_cmd}: zoomed viewmodel_fov ({zoomed_vm_fov}) must narrow substantially vs unzoomed ({unzoomed_vm_fov})"
        );
        let cam = Camera::default();
        let p_unzoomed =
            cam.viewmodel_proj_matrix_yfov(1920.0, 1080.0, unzoomed_vm_fov, "native", false);
        let p_zoomed =
            cam.viewmodel_proj_matrix_yfov(1920.0, 1080.0, zoomed_vm_fov, "native", false);
        assert!(
            p_zoomed.y_axis.y > p_unzoomed.y_axis.y * 1.4,
            "{weapon_cmd}: zoomed viewmodel projection must enlarge viewmodel silhouette"
        );
    }
}
