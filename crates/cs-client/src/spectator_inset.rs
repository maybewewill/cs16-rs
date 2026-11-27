//! Spectator picture-in-picture inset, ported from Build 10210 `client.dll`:
//!
//! * `spec_mode <Main Mode> [<Inset Mode>]` (`0x10058380`) -> `CHudSpectator::SetModes` (`0x10057ef0`)
//! * `spec_toggleinset` (`0x100586c0`)
//! * `CHudSpectator::CheckSettings` (`0x10054930`, the per-frame clamp of the `spec_pip` value)
//! * `V_CalcSpectatorRefdef` (`0x1006bdb0`, the main pass plus the optional second "inset" pass)
//!
//! Inset modes (the `spec_pip` value): 0 off, 1 chase (free), 2 in-eye, 3 map (free), 4 map (chase).
//! Retail only allows map insets over a 3D main view and 3D insets over a map main view, so the
//! 3D scene inset exists exclusively for main modes 5 and 6.

use glam::Vec3;

/// `OBS_MAP_FREE`: first main mode that is an overview map.
pub const OBS_MAP_FREE: i32 = 5;
/// Main spectator modes accepted by `SetModes` (`(unsigned)(mode - 1) > 5` is rejected).
pub const OBS_MODE_MIN: i32 = 1;
pub const OBS_MODE_MAX: i32 = 6;

/// `Invalid spectator mode.\n` console message of `SetModes`.
pub const INVALID_MODE_MSG: &str = "Invalid spectator mode.";
/// `usage:  spec_mode <Main Mode> [<Inset Mode>]\n`.
pub const SPEC_MODE_USAGE: &str = "usage:  spec_mode <Main Mode> [<Inset Mode>]";

/// Value of the `spec_pip` cvar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsetMode {
    Off,
    ChaseFree,
    InEye,
    MapFree,
    MapChase,
}

impl InsetMode {
    pub fn from_i32(v: i32) -> Option<Self> {
        Some(match v {
            0 => Self::Off,
            1 => Self::ChaseFree,
            2 => Self::InEye,
            3 => Self::MapFree,
            4 => Self::MapChase,
            _ => return None,
        })
    }

    /// True for the two insets that render a real 3D scene (the others draw the overview map).
    pub fn is_scene(self) -> bool {
        matches!(self, Self::ChaseFree | Self::InEye)
    }
}

/// C `atoi`: optional whitespace and sign, then decimal digits, anything else yields 0.
pub fn c_atoi(s: &str) -> i32 {
    let t = s.trim_start();
    let (neg, digits) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let mut v: i64 = 0;
    for b in digits.bytes() {
        if !b.is_ascii_digit() {
            break;
        }
        v = (v * 10 + i64::from(b - b'0')).min(i64::from(i32::MAX) + 1);
    }
    let v = if neg { -v } else { v };
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// What the `spec_mode` command asks of `SetModes`; `-1` means "keep the current value".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecModeRequest {
    /// Fewer arguments than a command needs: print the usage line.
    Usage,
    /// Call `SetModes(main, inset)`.
    Set { main: i32, inset: i32 },
    /// Three or more arguments are silently ignored by retail.
    Ignored,
}

/// Parses the arguments after `spec_mode` exactly like `0x10058380`. `current_pip` is the value of
/// `spec_pip`, used by the `spec_mode <x> -1` form that flips the inset between off and chase.
pub fn parse_spec_mode(args: &[&str], current_pip: i32) -> SpecModeRequest {
    match args.len() {
        0 => SpecModeRequest::Usage,
        1 => SpecModeRequest::Set {
            main: c_atoi(args[0]),
            inset: -1,
        },
        2 => {
            if c_atoi(args[1]) == -1 {
                // Retail ignores the first argument here and flips off <-> chase.
                SpecModeRequest::Set {
                    main: -1,
                    inset: i32::from(current_pip == 0),
                }
            } else {
                SpecModeRequest::Set {
                    main: c_atoi(args[0]),
                    inset: c_atoi(args[1]),
                }
            }
        }
        _ => SpecModeRequest::Ignored,
    }
}

/// Snapshot `SetModes` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpecState {
    /// Current main observer mode (`g_iUser1`).
    pub main_mode: i32,
    /// Current `spec_pip` value.
    pub pip: i32,
    /// `gHUD.m_iIntermission`: the inset is forced off.
    pub intermission: bool,
}

/// Result of `SetModes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetModesOutcome {
    /// New `spec_pip` value (written even when the main mode is rejected, like retail).
    pub pip: i32,
    /// `Some(mode)` when the main mode must change (sent to the server as `specmode N`);
    /// `None` when the main mode is unchanged or rejected.
    pub new_main: Option<i32>,
    /// `Invalid spectator mode.` was printed.
    pub invalid: bool,
}

/// `CHudSpectator::SetModes(main, inset)` (`0x10057ef0`).
pub fn set_modes(state: SpecState, main: i32, inset: i32) -> SetModesOutcome {
    let main = if main == -1 { state.main_mode } else { main };
    let mut pip = if inset == -1 { state.pip } else { inset };
    if state.intermission {
        pip = 0;
    }
    if !(OBS_MODE_MIN..=OBS_MODE_MAX).contains(&main) {
        return SetModesOutcome {
            pip,
            new_main: None,
            invalid: true,
        };
    }
    SetModesOutcome {
        pip,
        new_main: (main != state.main_mode).then_some(main),
        invalid: false,
    }
}

/// `spec_toggleinset` (`0x100586c0`): the `spec_pip` value that follows `pip`. A map main view
/// cycles 1 -> 2 -> 1 (never off), a 3D main view cycles 3 -> 4 -> 3.
pub fn toggle_inset(main_mode: i32, pip: i32) -> i32 {
    let next = pip.saturating_add(1);
    if main_mode >= OBS_MAP_FREE {
        if next > 2 { 1 } else { next }
    } else if next > 4 || next == 1 {
        3
    } else {
        next
    }
}

/// Everything `CheckSettings` looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckInput {
    pub main_mode: i32,
    pub pip: i32,
    pub intermission: bool,
    /// `g_iTeamNumber`: 1 = T, 2 = CT, otherwise spectator.
    pub team: i32,
}

/// Result of the per-frame `CheckSettings`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckOutput {
    pub pip: i32,
    /// `#Spec_No_PIP` is shown (a team player in in-eye mode cannot use the inset).
    pub no_pip_message: bool,
}

/// `CHudSpectator::CheckSettings` (`0x10054930`) restricted to the inset value.
pub fn check_settings(i: CheckInput) -> CheckOutput {
    let mut pip = i.pip;
    if i.main_mode < OBS_MAP_FREE {
        // A 3D main view can only carry a map inset.
        if pip == 1 || pip == 2 {
            pip = 3;
        }
    } else if pip >= 3 {
        // A map main view can only carry a 3D inset.
        pip = 1;
    }
    if i.intermission {
        pip = 0;
    }
    let mut no_pip_message = false;
    if (i.team == 1 || i.team == 2) && i.main_mode == 4 && pip != 0 {
        no_pip_message = true;
        pip = 0;
    }
    CheckOutput {
        pip,
        no_pip_message,
    }
}

/// Camera the inset pass uses (second switch of `V_CalcSpectatorRefdef`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsetCamera {
    /// `sub_1006C660`: chase camera behind the observed player.
    Chase,
    /// `sub_1006AB20`: through the observed player's eyes.
    InEye,
    /// `sub_1006D270`: free overview map (client-drawn, no world render).
    MapFree,
    /// `sub_1006D120`: chase overview map; `follow` is false in roaming (`target 0`).
    MapChase { follow: bool },
}

/// How the inset is drawn this frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InsetPlan {
    pub camera: InsetCamera,
    /// A second world render into the inset rect (retail `onlyClientDraw == 0`).
    pub renders_scene: bool,
}

/// Decides whether the second pass runs and with which camera. Retail requests it only when
/// `spec_pip != 0` and the observed target is not the local player (`0x1006c360`).
pub fn plan_inset(main_mode: i32, pip: i32, target: u16, local_player: u16) -> Option<InsetPlan> {
    if pip == 0 || target == local_player {
        return None;
    }
    let camera = match InsetMode::from_i32(pip)? {
        InsetMode::Off => return None,
        InsetMode::ChaseFree => InsetCamera::Chase,
        InsetMode::InEye => InsetCamera::InEye,
        InsetMode::MapFree => InsetCamera::MapFree,
        InsetMode::MapChase => InsetCamera::MapChase {
            follow: main_mode != 3,
        },
    };
    Some(InsetPlan {
        camera,
        renders_scene: matches!(camera, InsetCamera::Chase | InsetCamera::InEye),
    })
}

/// Observed player pose.
#[derive(Debug, Clone, Copy)]
pub struct TargetPose {
    pub origin: Vec3,
    pub angles: Vec3,
    /// Eye height above the origin (the observed player's `view_ofs.z`, 17 when unknown).
    pub view_ofs: Vec3,
}

/// In-eye camera (also the main in-eye mode): the observed player's eye and view angles.
pub fn in_eye_pose(
    origin: Vec3,
    angles: Vec3,
    view_ofs: Vec3,
    punch: Vec3,
    fallback_angles: Vec3,
) -> (Vec3, Vec3) {
    let ofs = if view_ofs.z > 0.0 && view_ofs.is_finite() {
        view_ofs
    } else {
        Vec3::new(0.0, 0.0, 17.0)
    };
    let eye = if origin.is_finite() {
        origin + ofs
    } else {
        origin
    };
    let ang = if angles.is_finite() {
        Vec3::new(
            (-angles.x * 3.0).clamp(-89.0, 89.0),
            angles.y.rem_euclid(360.0),
            0.0,
        ) + punch
    } else {
        fallback_angles + punch
    };
    (eye, ang)
}

/// Chase camera (main modes 1/2 and the chase inset): 100 units behind the observed player's eye,
/// 16 up, pulled in front of walls by `trace(from, to) -> Some(hit_end)`. `locked` takes the
/// target's view angles (mode 1), otherwise the spectator's own `view_angles` steer.
pub fn chase_pose(
    origin: Vec3,
    target_angles: Vec3,
    locked: bool,
    view_angles: Vec3,
    trace: impl FnOnce(Vec3, Vec3) -> Option<Vec3>,
) -> (Vec3, Vec3) {
    let target_eye = origin + Vec3::new(0.0, 0.0, 17.0);
    let angles = if locked && target_angles.is_finite() {
        Vec3::new(
            (-target_angles.x * 3.0).clamp(-89.0, 89.0),
            target_angles.y.rem_euclid(360.0),
            0.0,
        )
    } else {
        view_angles
    };
    let (fwd, _, _) = crate::render::scene::angle_vectors(angles);
    let desired = target_eye - fwd * 100.0 + Vec3::new(0.0, 0.0, 16.0);
    let eye = match trace(target_eye, desired) {
        Some(end) => end - (desired - target_eye).normalize_or_zero() * 4.0,
        None => desired,
    };
    (eye, angles)
}

/// Eye position and view angles of the inset's 3D camera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InsetPose {
    pub eye: Vec3,
    pub angles: Vec3,
}

/// Pose for a scene inset (`None` for the map insets, which draw the overview instead).
pub fn inset_pose(
    plan: InsetPlan,
    target: TargetPose,
    view_angles: Vec3,
    punch: Vec3,
    trace: impl FnOnce(Vec3, Vec3) -> Option<Vec3>,
) -> Option<InsetPose> {
    match plan.camera {
        InsetCamera::InEye => {
            let (eye, angles) = in_eye_pose(
                target.origin,
                target.angles,
                target.view_ofs,
                punch,
                view_angles,
            );
            Some(InsetPose { eye, angles })
        }
        InsetCamera::Chase => {
            let (eye, angles) = chase_pose(target.origin, target.angles, false, view_angles, trace);
            Some(InsetPose { eye, angles })
        }
        InsetCamera::MapFree | InsetCamera::MapChase { .. } => None,
    }
}

/// Pixel rect `[left, top, width, height]` of the inset on a `screen_w` x `screen_h` surface,
/// clamped to the screen. Retail's `InsetBox` takes the overview file's `inset` window (defaults
/// `4 4 240 180` in 640x480 units, scaled by `screen_w / 640 + 0.5`), see `OverviewSpec::inset_rect`.
pub fn inset_pixel_rect(
    spec: &cs_assets::vgui_scripts::OverviewSpec,
    screen_w: f32,
    screen_h: f32,
) -> [u32; 4] {
    let [l, t, w, h] = spec.inset_rect(screen_w);
    let l = l.clamp(0.0, (screen_w - 1.0).max(0.0));
    let t = t.clamp(0.0, (screen_h - 1.0).max(0.0));
    let w = w.clamp(1.0, (screen_w - l).max(1.0));
    let h = h.clamp(1.0, (screen_h - t).max(1.0));
    [l as u32, t as u32, w as u32, h as u32]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(main: i32, pip: i32) -> SpecState {
        SpecState {
            main_mode: main,
            pip,
            intermission: false,
        }
    }

    #[test]
    fn gap_177_spec_mode_parsing_follows_the_three_retail_branches() {
        assert_eq!(parse_spec_mode(&[], 0), SpecModeRequest::Usage);
        assert_eq!(
            parse_spec_mode(&["4"], 2),
            SpecModeRequest::Set { main: 4, inset: -1 }
        );
        assert_eq!(
            parse_spec_mode(&["5", "2"], 0),
            SpecModeRequest::Set { main: 5, inset: 2 }
        );
        // `spec_mode <x> -1` ignores the main mode and flips the inset off <-> chase.
        assert_eq!(
            parse_spec_mode(&["6", "-1"], 0),
            SpecModeRequest::Set { main: -1, inset: 1 }
        );
        assert_eq!(
            parse_spec_mode(&["6", "-1"], 3),
            SpecModeRequest::Set { main: -1, inset: 0 }
        );
        assert_eq!(
            parse_spec_mode(&["1", "2", "3"], 0),
            SpecModeRequest::Ignored
        );
        // atoi semantics: junk is 0, whitespace/sign accepted.
        assert_eq!(c_atoi("  -7x"), -7);
        assert_eq!(c_atoi("abc"), 0);
        assert_eq!(c_atoi("+3"), 3);
    }

    #[test]
    fn gap_177_set_modes_validates_main_keeps_minus_one_and_forces_intermission_off() {
        // -1 keeps both current values.
        let o = set_modes(st(5, 2), -1, -1);
        assert_eq!(o.pip, 2);
        assert_eq!(o.new_main, None);
        assert!(!o.invalid);
        // A different valid main mode is requested from the server.
        assert_eq!(set_modes(st(2, 0), 4, -1).new_main, Some(4));
        // Out of range: message, pip still stored (retail writes it first).
        for bad in [0, 7, 99, -5] {
            let o = set_modes(st(2, 0), bad, 1);
            assert!(o.invalid, "mode {bad}");
            assert_eq!(o.new_main, None);
            assert_eq!(o.pip, 1);
        }
        let o = set_modes(
            SpecState {
                intermission: true,
                ..st(5, 1)
            },
            -1,
            2,
        );
        assert_eq!(o.pip, 0);
    }

    #[test]
    fn gap_177_toggle_inset_cycles_like_retail() {
        // Map main view: 0 -> 1 -> 2 -> 1, never off.
        assert_eq!(toggle_inset(5, 0), 1);
        assert_eq!(toggle_inset(6, 1), 2);
        assert_eq!(toggle_inset(5, 2), 1);
        // 3D main view: 0 -> 3 -> 4 -> 3, the chase inset values 1/2 map to the map inset.
        assert_eq!(toggle_inset(2, 0), 3);
        assert_eq!(toggle_inset(2, 3), 4);
        assert_eq!(toggle_inset(2, 4), 3);
        assert_eq!(toggle_inset(4, 2), 3);
    }

    #[test]
    fn gap_177_check_settings_restricts_inset_kind_to_the_main_view() {
        let base = CheckInput {
            main_mode: 2,
            pip: 1,
            intermission: false,
            team: 0,
        };
        // 3D main + 3D inset -> map inset.
        assert_eq!(check_settings(base).pip, 3);
        assert_eq!(check_settings(CheckInput { pip: 2, ..base }).pip, 3);
        assert_eq!(check_settings(CheckInput { pip: 4, ..base }).pip, 4);
        // Map main + map inset -> chase inset; 3D insets stay.
        let map = CheckInput {
            main_mode: 5,
            ..base
        };
        assert_eq!(check_settings(CheckInput { pip: 3, ..map }).pip, 1);
        assert_eq!(check_settings(CheckInput { pip: 4, ..map }).pip, 1);
        assert_eq!(check_settings(CheckInput { pip: 2, ..map }).pip, 2);
        // Intermission turns it off.
        assert_eq!(
            check_settings(CheckInput {
                intermission: true,
                pip: 3,
                ..base
            })
            .pip,
            0
        );
        // A team player in in-eye mode gets #Spec_No_PIP and the inset is cleared.
        let r = check_settings(CheckInput {
            main_mode: 4,
            pip: 3,
            team: 2,
            ..base
        });
        assert_eq!((r.pip, r.no_pip_message), (0, true));
        // Hltv-style spectators (team 0/3) keep it.
        assert_eq!(
            check_settings(CheckInput {
                main_mode: 4,
                pip: 3,
                team: 3,
                ..base
            })
            .pip,
            3
        );
    }

    #[test]
    fn gap_177_camera_selection_per_inset_mode() {
        // Off, or watching yourself: no second pass.
        assert_eq!(plan_inset(5, 0, 3, 1), None);
        assert_eq!(plan_inset(5, 1, 1, 1), None);
        let chase = plan_inset(5, 1, 3, 1).unwrap();
        assert_eq!(chase.camera, InsetCamera::Chase);
        assert!(chase.renders_scene);
        let eye = plan_inset(6, 2, 3, 1).unwrap();
        assert_eq!(eye.camera, InsetCamera::InEye);
        assert!(eye.renders_scene);
        let free = plan_inset(2, 3, 3, 1).unwrap();
        assert_eq!(free.camera, InsetCamera::MapFree);
        assert!(!free.renders_scene);
        // Chase map follows the target except in roaming (main mode 3).
        assert_eq!(
            plan_inset(2, 4, 3, 1).unwrap().camera,
            InsetCamera::MapChase { follow: true }
        );
        assert_eq!(
            plan_inset(3, 4, 3, 1).unwrap().camera,
            InsetCamera::MapChase { follow: false }
        );
        assert_eq!(plan_inset(2, 9, 3, 1), None);
    }

    #[test]
    fn gap_177_scene_inset_pose_uses_target_eye_or_pulled_back_chase() {
        let target = TargetPose {
            origin: Vec3::new(100.0, 200.0, 0.0),
            angles: Vec3::new(10.0, 90.0, 0.0),
            view_ofs: Vec3::new(0.0, 0.0, 17.0),
        };
        let view = Vec3::new(0.0, 0.0, 0.0); // spectator looks along +X
        let in_eye = inset_pose(
            plan_inset(5, 2, 3, 1).unwrap(),
            target,
            view,
            Vec3::ZERO,
            |_, _| None,
        )
        .unwrap();
        assert_eq!(in_eye.eye, Vec3::new(100.0, 200.0, 17.0));
        // Pitch is scaled by -3 like the main in-eye mode, yaw taken from the target.
        assert_eq!(in_eye.angles, Vec3::new(-30.0, 90.0, 0.0));

        let chase = inset_pose(
            plan_inset(5, 1, 3, 1).unwrap(),
            target,
            view,
            Vec3::ZERO,
            |_, _| None,
        )
        .unwrap();
        // 100 behind (-X, since the spectator looks along +X) and 16 above the eye.
        assert!((chase.eye - Vec3::new(0.0, 200.0, 33.0)).length() < 1e-3);
        assert_eq!(chase.angles, view);

        // A wall hit pulls the camera in by 4 units.
        let walled = inset_pose(
            plan_inset(5, 1, 3, 1).unwrap(),
            target,
            view,
            Vec3::ZERO,
            |from, _| Some(from - Vec3::new(40.0, 0.0, 0.0)),
        )
        .unwrap();
        assert!((walled.eye.x - 64.0).abs() < 0.2, "{}", walled.eye.x);
        assert!(walled.eye.x > chase.eye.x);

        // Map insets have no 3D camera.
        assert!(
            inset_pose(
                plan_inset(2, 3, 3, 1).unwrap(),
                target,
                view,
                Vec3::ZERO,
                |_, _| None
            )
            .is_none()
        );
    }

    #[test]
    fn gap_177_inset_rect_comes_from_the_overview_inset_window_scaled_and_clamped() {
        let none = cs_assets::vgui_scripts::OverviewSpec::parse("global { ZOOM 1 }");
        // 1280 wide: k = 2.5 -> 4,4 and 600x450 (retail default 240x180 scaled).
        assert_eq!(inset_pixel_rect(&none, 1280.0, 720.0), [4, 4, 600, 450]);
        let big = cs_assets::vgui_scripts::OverviewSpec::parse("global { INSET 600 400 400 400 }");
        let r = inset_pixel_rect(&big, 640.0, 480.0);
        assert!(r[0] + r[2] <= 640 && r[1] + r[3] <= 480);
    }
}
