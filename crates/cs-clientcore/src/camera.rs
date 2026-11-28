//! The client's third-person camera (`CAM_Think`, `thirdperson` / `firstperson`, `+camin` ...).
//!
//! Ported from client.dll build 10210 (`CAM_Think` at `0x10059cd0`, `CAM_ToThirdPerson` at
//! `0x10059b00`, `MoveToward` at `0x10059be0`), which is the Half-Life SDK `in_camera.cpp` with
//! two quirks kept as the binary has them: the distance is `150` every frame unless `+camin`
//! (`149`) / `+camout` (`151`) or `+camdistance` mouse movement change it, and
//! `cam_idealdist` is rewritten to `150` each frame.
//!
//! `thirdperson` is refused when the server has more than one client slot
//! (`GetMaxClients() > 1`), so the camera only ever runs in single-player style games.

/// `CAM_Think` constants: degrees per frame a key turns the camera, `MoveToward` speed.
pub const CAM_ANGLE_DELTA: f32 = 2.5;
/// Camera distance every frame without a distance key (`0x100c31d8`).
pub const CAM_DEFAULT_DIST: f32 = 150.0;
/// `+camin` distance (`0x100d0930`).
pub const CAM_IN_DIST: f32 = 149.0;
/// `+camout` distance (`0x100d0934`).
pub const CAM_OUT_DIST: f32 = 151.0;
/// Distance `CAM_ToThirdPerson` starts at (`0x41f00000`).
pub const CAM_START_DIST: f32 = 30.0;

/// The camera cvars `CAM_Think` reads (registered at `0x10059790`+; defaults in `cs-cvar`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CamCvars {
    /// `cam_command`: `1` to third person, `2` to first person.
    pub command: i32,
    pub snapto: bool,
    pub ideal_yaw: f32,
    pub ideal_pitch: f32,
    pub max_pitch: f32,
    pub min_pitch: f32,
    pub max_yaw: f32,
    pub min_yaw: f32,
    pub max_dist: f32,
    pub min_dist: f32,
}

impl Default for CamCvars {
    fn default() -> Self {
        Self {
            command: 0,
            snapto: false,
            ideal_yaw: 90.0,
            ideal_pitch: 0.0,
            max_pitch: 90.0,
            min_pitch: 0.0,
            max_yaw: 135.0,
            min_yaw: -135.0,
            max_dist: 200.0,
            min_dist: 30.0,
        }
    }
}

/// What the input layer tells the camera each frame.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CamInput {
    pub pitch_up: bool,
    pub pitch_down: bool,
    pub yaw_left: bool,
    pub yaw_right: bool,
    pub cam_in: bool,
    pub cam_out: bool,
    /// `+cammousemove`.
    pub mouse_move: bool,
    /// `+camdistance`.
    pub distance_move: bool,
    /// The cursor position this frame and the centre of the window.
    pub mouse: (i32, i32),
    pub center: (i32, i32),
}

/// The cvars `CAM_Think` writes back and the state of the frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CamOutput {
    pub command: i32,
    pub ideal_pitch: f32,
    pub ideal_yaw: f32,
    pub ideal_dist: f32,
    /// The cursor must be put back at the window centre (`SetCursorPos`).
    pub recenter_cursor: bool,
}

/// `cam_thirdperson` and `cam_ofs`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CameraState {
    pub third_person: bool,
    /// `cam_ofs`: pitch, yaw, distance behind the player.
    pub ofs: [f32; 3],
}

/// `MoveToward( cur, goal, speed )` of the SDK camera: closes a quarter of the angular gap per
/// call (the way round that is shorter), snapping within one degree.
pub fn move_toward(mut cur: f32, goal: f32) -> f32 {
    if cur != goal {
        if (cur - goal).abs() > 180.0 {
            if cur < goal {
                cur += 360.0;
            } else {
                cur -= 360.0;
            }
        }
        let c = f64::from(cur);
        let g = f64::from(goal);
        if cur < goal {
            cur = if c < g - 1.0 {
                (c + (g - c) * 0.25) as f32
            } else {
                goal
            };
        } else {
            cur = if c > g + 1.0 {
                (c - (c - g) * 0.25) as f32
            } else {
                goal
            };
        }
    }
    if cur < 0.0 {
        cur += 360.0;
    }
    cur
}

impl CameraState {
    /// `CAM_ToThirdPerson`: refused with more than one client slot; otherwise the offset
    /// starts at the view angles and [`CAM_START_DIST`]. Returns whether `cam_command` is
    /// cleared (the original leaves it set when it refuses).
    fn enter_third_person(&mut self, max_clients: u32, view_angles: [f32; 3]) -> bool {
        if max_clients > 1 {
            return false;
        }
        if !self.third_person {
            self.ofs = [view_angles[0], view_angles[1], CAM_START_DIST];
            self.third_person = true;
        }
        true
    }

    /// One `CAM_Think`.
    pub fn think(
        &mut self,
        cv: &CamCvars,
        input: &CamInput,
        max_clients: u32,
        view_angles: [f32; 3],
    ) -> CamOutput {
        let mut command = cv.command;
        match command {
            1 => {
                if self.enter_third_person(max_clients, view_angles) {
                    command = 0;
                }
            }
            2 => {
                self.third_person = false;
                command = 0;
            }
            _ => {}
        }
        let mut out = CamOutput {
            command,
            ideal_pitch: cv.ideal_pitch,
            ideal_yaw: cv.ideal_yaw,
            ideal_dist: CAM_DEFAULT_DIST,
            recenter_cursor: false,
        };
        if !self.third_person {
            return out;
        }
        let mut pitch = cv.ideal_pitch;
        let mut yaw = cv.ideal_yaw;
        let mut dist = CAM_DEFAULT_DIST;
        let (cx, cy) = input.center;
        let (mx, my) = input.mouse;
        // `(a - b) / 2 * 0.5` of the original: integer halving, then half again.
        let step = |d: i32| f64::from(d / 2) * 0.5;
        if input.mouse_move && !input.distance_move {
            if mx > cx {
                if cv.max_yaw > yaw {
                    yaw = (step(mx - cx) + f64::from(yaw)) as f32;
                }
                if yaw > cv.max_yaw {
                    yaw = cv.max_yaw;
                }
            } else if mx < cx {
                if yaw > cv.min_yaw {
                    yaw = (f64::from(yaw) - step(cx - mx)) as f32;
                }
                if cv.min_yaw > yaw {
                    yaw = cv.min_yaw;
                }
            }
            if my > cy {
                if cv.max_pitch > pitch {
                    pitch = (step(my - cy) + f64::from(pitch)) as f32;
                }
                if pitch > cv.max_pitch {
                    pitch = cv.max_pitch;
                }
            } else if my < cy {
                if pitch > cv.min_pitch {
                    pitch = (f64::from(pitch) - step(cy - my)) as f32;
                }
                if cv.min_pitch > pitch {
                    pitch = cv.min_pitch;
                }
            }
            out.recenter_cursor = true;
        }
        let base_pitch = pitch;
        if input.pitch_up {
            pitch = (f64::from(base_pitch) + f64::from(CAM_ANGLE_DELTA)) as f32;
        } else if input.pitch_down {
            pitch = (f64::from(base_pitch) - f64::from(CAM_ANGLE_DELTA)) as f32;
        }
        if input.yaw_left {
            yaw = (f64::from(yaw) - f64::from(CAM_ANGLE_DELTA)) as f32;
        } else if input.yaw_right {
            yaw = (f64::from(yaw) + f64::from(CAM_ANGLE_DELTA)) as f32;
        }
        if input.cam_in {
            dist = CAM_IN_DIST;
        } else if input.cam_out {
            dist = CAM_OUT_DIST;
        }
        if input.distance_move {
            if my > cy {
                if cv.max_dist > dist {
                    dist += ((my - cy) / 2) as f32;
                }
                dist = cv.max_dist.min(dist);
            } else if my < cy {
                if dist > cv.min_dist {
                    dist -= ((cy - my) / 2) as f32;
                }
                dist = cv.min_dist.max(dist);
            }
            out.recenter_cursor = true;
        }
        out.ideal_pitch = pitch;
        out.ideal_yaw = yaw;
        // The binary writes 150 back into `cam_idealdist` every frame.
        out.ideal_dist = CAM_DEFAULT_DIST;

        if cv.snapto {
            self.ofs[1] = view_angles[1] + yaw;
            self.ofs[0] = view_angles[0] + pitch;
        } else {
            if self.ofs[1] - view_angles[1] != yaw {
                self.ofs[1] = move_toward(self.ofs[1], yaw + view_angles[1]);
            }
            if self.ofs[0] - view_angles[0] != pitch {
                self.ofs[0] = move_toward(self.ofs[0], pitch + view_angles[0]);
            }
        }
        self.ofs[2] = dist;
        out
    }

    /// `CAM_Think` driven by the console registry: reads the camera cvars, runs [`think`]
    /// (`held` says whether a `+cam*` action is down) and writes `cam_command`,
    /// `cam_idealpitch`, `cam_idealyaw` and `cam_idealdist` back like the binary does. The
    /// cursor is captured while playing, so the mouse modes see no offset.
    ///
    /// [`think`]: Self::think
    pub fn think_with_registry(
        &mut self,
        reg: &mut cs_cvar::CVarRegistry,
        held: impl Fn(&str) -> bool,
        max_clients: u32,
        view_angles: [f32; 3],
    ) {
        let d = CamCvars::default();
        let f = |reg: &cs_cvar::CVarRegistry, name: &str, def: f32| {
            if reg.get(name).is_some() {
                reg.get_f32(name)
            } else {
                def
            }
        };
        let cv = CamCvars {
            command: reg.get_f32("cam_command") as i32,
            snapto: reg.get_f32("cam_snapto") != 0.0,
            ideal_yaw: f(reg, "cam_idealyaw", d.ideal_yaw),
            ideal_pitch: f(reg, "cam_idealpitch", d.ideal_pitch),
            max_pitch: f(reg, "c_maxpitch", d.max_pitch),
            min_pitch: f(reg, "c_minpitch", d.min_pitch),
            max_yaw: f(reg, "c_maxyaw", d.max_yaw),
            min_yaw: f(reg, "c_minyaw", d.min_yaw),
            max_dist: f(reg, "c_maxdistance", d.max_dist),
            min_dist: f(reg, "c_mindistance", d.min_dist),
        };
        let input = CamInput {
            pitch_up: held("campitchup"),
            pitch_down: held("campitchdown"),
            yaw_left: held("camyawleft"),
            yaw_right: held("camyawright"),
            cam_in: held("camin"),
            cam_out: held("camout"),
            mouse_move: held("cammousemove"),
            distance_move: held("camdistance"),
            ..CamInput::default()
        };
        let out = self.think(&cv, &input, max_clients, view_angles);
        if self.third_person || cv.command != 0 {
            reg.set("cam_command", out.command.to_string());
            reg.set("cam_idealpitch", out.ideal_pitch.to_string());
            reg.set("cam_idealyaw", out.ideal_yaw.to_string());
            reg.set("cam_idealdist", out.ideal_dist.to_string());
        }
    }

    /// The view origin and angles `V_CalcNormalRefdef` derives from the camera: the eye moved
    /// `ofs[2]` units backwards along the camera angles, looking along them.
    pub fn view_from_eye(&self, eye: [f32; 3]) -> ([f32; 3], [f32; 3]) {
        let (sp, cp) = self.ofs[0].to_radians().sin_cos();
        let (sy, cy) = self.ofs[1].to_radians().sin_cos();
        let forward = [cp * cy, cp * sy, -sp];
        let d = self.ofs[2];
        (
            [
                eye[0] - forward[0] * d,
                eye[1] - forward[1] * d,
                eye[2] - forward[2] * d,
            ],
            [self.ofs[0], self.ofs[1], 0.0],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cv(command: i32) -> CamCvars {
        CamCvars {
            command,
            ..CamCvars::default()
        }
    }

    #[test]
    fn gap_156_thirdperson_is_refused_with_more_than_one_client_slot() {
        let mut cam = CameraState::default();
        let out = cam.think(&cv(1), &CamInput::default(), 16, [10.0, 20.0, 0.0]);
        assert!(!cam.third_person);
        // The original leaves `cam_command` set when it refuses.
        assert_eq!(out.command, 1);
    }

    #[test]
    fn gap_156_thirdperson_starts_at_the_view_angles_and_firstperson_leaves() {
        let mut cam = CameraState::default();
        let out = cam.think(&cv(1), &CamInput::default(), 1, [10.0, 20.0, 0.0]);
        assert!(cam.third_person);
        assert_eq!(out.command, 0);
        // First frame: ofs started at the view angles and moves toward `ideal + viewangles`
        // (yaw 90 by default), distance reset to 150 (not the 30 it started with).
        assert_eq!(cam.ofs[2], CAM_DEFAULT_DIST);
        assert!(cam.ofs[1] > 20.0 && cam.ofs[1] < 110.0, "{:?}", cam.ofs);
        let out = cam.think(&cv(2), &CamInput::default(), 1, [10.0, 20.0, 0.0]);
        assert!(!cam.third_person);
        assert_eq!(out.command, 0);
    }

    #[test]
    fn gap_156_move_toward_closes_a_quarter_of_the_gap_the_short_way() {
        assert_eq!(move_toward(0.0, 40.0), 10.0);
        assert_eq!(move_toward(10.0, 10.5), 10.5);
        // 350 -> 10 goes up through 360, not down.
        let v = move_toward(350.0, 10.0);
        assert!((v - 355.0).abs() < 1e-4, "{v}");
        // A negative result wraps into 0..360.
        let v = move_toward(-5.0, -5.0);
        assert!((v - 355.0).abs() < 1e-4, "{v}");
        let mut a = 0.0;
        for _ in 0..60 {
            a = move_toward(a, 90.0);
        }
        assert_eq!(a, 90.0);
    }

    #[test]
    fn gap_156_keys_turn_the_ideal_angles_and_change_the_distance() {
        let mut cam = CameraState {
            third_person: true,
            ofs: [0.0, 90.0, 150.0],
        };
        let input = CamInput {
            pitch_up: true,
            yaw_left: true,
            cam_in: true,
            ..CamInput::default()
        };
        let out = cam.think(&cv(0), &input, 1, [0.0; 3]);
        assert_eq!(out.ideal_pitch, 2.5);
        assert_eq!(out.ideal_yaw, 87.5);
        assert_eq!(cam.ofs[2], CAM_IN_DIST);
        // `cam_idealdist` is forced back to 150 every frame.
        assert_eq!(out.ideal_dist, CAM_DEFAULT_DIST);
        let out = cam.think(
            &cv(0),
            &CamInput {
                cam_out: true,
                pitch_down: true,
                yaw_right: true,
                ..CamInput::default()
            },
            1,
            [0.0; 3],
        );
        assert_eq!(cam.ofs[2], CAM_OUT_DIST);
        assert_eq!(out.ideal_pitch, -2.5);
        assert_eq!(out.ideal_yaw, 92.5);
    }

    #[test]
    fn gap_156_mouse_move_turns_by_half_the_half_offset_and_clamps() {
        let mut cam = CameraState {
            third_person: true,
            ofs: [0.0, 90.0, 150.0],
        };
        let input = CamInput {
            mouse_move: true,
            mouse: (400 + 40, 300 + 20),
            center: (400, 300),
            ..CamInput::default()
        };
        let out = cam.think(&cv(0), &input, 1, [0.0; 3]);
        // yaw 90 + (40/2)*0.5 = 100; pitch 0 + (20/2)*0.5 = 5.
        assert_eq!(out.ideal_yaw, 100.0);
        assert_eq!(out.ideal_pitch, 5.0);
        assert!(out.recenter_cursor);
        // A huge move clamps at c_maxyaw / c_maxpitch.
        let far = CamInput {
            mouse: (400 + 4000, 300 + 4000),
            ..input
        };
        let out = cam.think(&cv(0), &far, 1, [0.0; 3]);
        assert_eq!(out.ideal_yaw, 135.0);
        assert_eq!(out.ideal_pitch, 90.0);
        // Left / up clamp at the minimums.
        let low = CamInput {
            mouse: (0, 0),
            ..input
        };
        let out = cam.think(&cv(0), &low, 1, [0.0; 3]);
        assert_eq!(out.ideal_yaw, 90.0 - 100.0);
        assert_eq!(out.ideal_pitch, 0.0);
    }

    #[test]
    fn gap_156_distance_mouse_moves_the_camera_within_the_cvar_limits() {
        let mut cam = CameraState {
            third_person: true,
            ofs: [0.0, 90.0, 150.0],
        };
        let base = CamInput {
            distance_move: true,
            mouse_move: true,
            center: (400, 300),
            ..CamInput::default()
        };
        cam.think(
            &cv(0),
            &CamInput {
                mouse: (400, 300 + 40),
                ..base
            },
            1,
            [0.0; 3],
        );
        assert_eq!(cam.ofs[2], 170.0);
        cam.think(
            &cv(0),
            &CamInput {
                mouse: (400, 300 + 4000),
                ..base
            },
            1,
            [0.0; 3],
        );
        assert_eq!(cam.ofs[2], 200.0);
        cam.think(
            &cv(0),
            &CamInput {
                mouse: (400, 0),
                ..base
            },
            1,
            [0.0; 3],
        );
        assert_eq!(cam.ofs[2], 30.0);
    }

    #[test]
    fn gap_156_snapto_follows_the_view_angles_exactly_and_view_is_behind_the_eye() {
        let mut cam = CameraState {
            third_person: true,
            ofs: [0.0, 0.0, 150.0],
        };
        let snap = CamCvars {
            snapto: true,
            ideal_yaw: 0.0,
            ..CamCvars::default()
        };
        cam.think(&snap, &CamInput::default(), 1, [10.0, 45.0, 0.0]);
        assert_eq!(cam.ofs[0], 10.0);
        assert_eq!(cam.ofs[1], 45.0);
        let (origin, angles) = cam.view_from_eye([100.0, 0.0, 50.0]);
        assert_eq!(angles, [10.0, 45.0, 0.0]);
        // Behind the eye: opposite the look direction.
        let fwd = [
            10f32.to_radians().cos() * 45f32.to_radians().cos(),
            10f32.to_radians().cos() * 45f32.to_radians().sin(),
            -10f32.to_radians().sin(),
        ];
        for i in 0..3 {
            let eye = [100.0, 0.0, 50.0][i];
            assert!((origin[i] - (eye - fwd[i] * 150.0)).abs() < 1e-3);
        }
    }
}
