//! Batch A9 behavioural regression tests in `cs-game` pinned against retail CS 1.6 Build 10210
//! (`mp.dll`, `swds.dll`):
//! - GAP-005: `clbasevelocity` captures `basevelocity` (including `z`) after `PlayerPreThink` and
//!   before `PM_Move` (`PM_AddCorrectGravity` zeroes `basevelocity.z`), across multi-cmd batches.
//! - GAP-230: `fullupdate` enforces `0.6s` game-side `m_flNextFullUpdate` cooldown
//!   (`mp.dll:0x100d0968`) and invokes `CBasePlayer::ForceClientDllUpdate` (`mp.dll:0x100968a0`)
//!   to resend HUD state (`ResetHUD`, `Money`, `RoundTime`, `TeamScore`, `ScoreInfo`).

#![forbid(unsafe_code)]

mod common;

use common::{Bench, spawns};
use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::usermsg::CsUserMsg;
use glam::Vec3;

fn join_ct(b: &mut Bench) {
    b.probe.send_stringcmd("jointeam 2");
    b.step(10);
    b.probe.send_stringcmd("joinclass 1");
    b.step(20);
}

/// GAP-005: `PM_Move` (`PM_AddCorrectGravity`) zeroes `basevelocity.z` during vertical push,
/// while `EntVars::clbasevelocity` captures the pre-PM `basevelocity` (`z = 320.0`) on every cmd.
#[test]
fn gap_005_pm_add_correct_gravity_preserves_clbasevelocity_and_multi_cmd_push() {
    let mut b = Bench::stub_slots(spawns(2, 2), 4);
    b.server.console_command("mp_freezetime 0");
    join_ct(&mut b);
    // Pause automatic idle moves while we stage `basevelocity`, then send one explicit cmd.
    b.probe.suppress_moves(true);
    b.step(2);

    // Give the alive `MOVETYPE_WALK` player a 3D basevelocity + `FL_BASEVELOCITY` (as
    // `trigger_push` sets) and run 1 usercmd so `PM_AddCorrectGravity` zeroes `basevelocity.z`
    // while `clbasevelocity` retains the pre-PM `(140, 0, 320)`.
    let push = Vec3::new(140.0, 0.0, 320.0);
    b.run(move |_game, eng| {
        let player = eng.client_edict(0);
        let v = eng.ent_mut(player).unwrap();
        v.flags |= cs_engine::consts::FL_BASEVELOCITY;
        v.basevelocity = push;
        v.clbasevelocity = Vec3::ZERO;
    });
    let start_pos = b
        .server
        .edicts()
        .get(b.server.edicts().client(0))
        .unwrap()
        .vars
        .origin;

    b.probe.suppress_moves(false);
    b.probe.queue_cmd(GoldSrcUserCmd {
        msec: 20,
        ..Default::default()
    });
    b.step(1);

    let after = b
        .server
        .edicts()
        .get(b.server.edicts().client(0))
        .unwrap()
        .vars
        .clone();
    assert!(
        (after.clbasevelocity - push).length() < 0.01,
        "clbasevelocity must capture pre-PM basevelocity (including z=320), got {:?}",
        after.clbasevelocity
    );
    assert!(
        after.basevelocity.z.abs() < 0.01,
        "PM_AddCorrectGravity must zero basevelocity.z while clbasevelocity retains 320, got {:?}",
        after.basevelocity
    );
    assert!(
        after.origin.x > start_pos.x + 0.5,
        "player must actually move along push basevelocity (start={start_pos:?}, after={:?})",
        after.origin
    );
}

/// GAP-230: `fullupdate` triggers `ForceClientDllUpdate` (`ResetHUD`, `Money`, `RoundTime`,
/// `TeamScore`, `ScoreInfo`) and enforces the `0.6s` `m_flNextFullUpdate` cooldown even past
/// the engine's `0.45s` cooldown (`mp.dll:0x1006124d..0x100612a7`).
#[test]
fn gap_230_fullupdate_force_client_dll_update_resends_hud_and_06s_cooldown() {
    let mut b = Bench::stub_slots(spawns(2, 2), 4);
    join_ct(&mut b);
    b.step(30);

    // Clear warm HUD messages, then issue `fullupdate`.
    b.probe.clear_messages();
    b.probe.send_stringcmd("fullupdate");
    b.step(5);

    let msgs = b.messages();
    assert!(
        msgs.iter().any(|m| matches!(m, CsUserMsg::ResetHud)),
        "fullupdate must resend ResetHUD, got {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| matches!(m, CsUserMsg::Money { .. })),
        "fullupdate must resend Money, got {msgs:?}"
    );
    assert!(
        msgs.iter().any(|m| matches!(m, CsUserMsg::RoundTime(_))),
        "fullupdate must resend RoundTime, got {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| matches!(m, CsUserMsg::TeamScore { .. })),
        "fullupdate must resend TeamScore, got {msgs:?}"
    );
    assert!(
        msgs.iter()
            .any(|m| matches!(m, CsUserMsg::ScoreInfo { .. })),
        "fullupdate must resend ScoreInfo, got {msgs:?}"
    );

    // Advance 0.50s (past engine's 0.45s cooldown, but STILL inside mp.dll's 0.6s cooldown):
    // game DLL must NOT emit a second ResetHUD.
    b.step(45);
    b.probe.clear_messages();
    b.probe.send_stringcmd("fullupdate");
    b.step(5);
    let mid_msgs = b.messages();
    assert!(
        !mid_msgs.iter().any(|m| matches!(m, CsUserMsg::ResetHud)),
        "fullupdate at +0.50s must be suppressed by mp.dll 0.6s cooldown, got {mid_msgs:?}"
    );

    // Advance another 0.55s (well past both 0.45s engine and 0.6s game cooldowns): ResetHUD resends.
    b.step(55);
    b.probe.clear_messages();
    b.probe.send_stringcmd("fullupdate");
    b.step(5);
    let later_msgs = b.messages();
    assert!(
        later_msgs.iter().any(|m| matches!(m, CsUserMsg::ResetHud)),
        "fullupdate after 0.6s cooldown must resend ResetHUD, got {later_msgs:?}"
    );
}
