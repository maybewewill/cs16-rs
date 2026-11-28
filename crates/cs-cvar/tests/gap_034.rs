//! Batch A9 behavioural regression tests in `cs-cvar` pinned against retail CS 1.6 Build 10210
//! (`hw.dll`, `cstrike/config.cfg`):
//! - GAP-034: local `setinfo` persistence (`_vgui_menus`, `_ah`, `_pw`), `serialize_config`
//!   writing `setinfo "<k>" "<v>"` without duplicating `_vgui_menus`, `differences`, `reset <cvar>`
//!   (while preserving bare `reset` forwarding for KZ), and retail `PRIVILEGED` / `FILTERABLE`
//!   stufftext flags (`hw.dll:0x101bda50..0x101bdb0a`, `0x102ba850`).
//! - GAP-008: retail `sv_maxupdaterate` default `"30.0"` (`swds.dll:0x10312b7c`, `hw.dll:0x1031cbac`).

#![forbid(unsafe_code)]

use cs_cvar::{CVarFlags, CVarRegistry, EngineAction};

#[test]
fn gap_034_setinfo_local_persistence_serialize_config_differences_reset_and_privileged_flags() {
    let mut cvars = CVarRegistry::new_with_defaults();

    // GAP-008 retail default sanity check.
    assert_eq!(cvars.get_str("sv_maxupdaterate"), "30.0");

    // 1) Retail defaults `_vgui_menus` and `_ah` are seeded in `setinfo` and serialized once.
    assert_eq!(cvars.get_setinfo("_vgui_menus"), Some("1"));
    assert_eq!(cvars.get_setinfo("_ah"), Some("1"));
    let cfg_default = cvars.serialize_config();
    assert_eq!(
        cfg_default.matches("setinfo \"_vgui_menus\"").count(),
        1,
        "_vgui_menus must appear exactly once in serialize_config: {cfg_default}"
    );
    assert!(
        cfg_default.contains("setinfo \"_ah\" \"1\"\n"),
        "_ah must be serialized in config.cfg"
    );

    // 2) `setinfo <key> <value>` persists locally, marks dirty userinfo, forwards when online,
    //    and serializes into config.cfg; invalid argc prints retail usage string.
    cvars.set_forward_unknown(true);
    let _ = cvars.take_dirty_userinfo();
    let actions = cvars.execute_console_line("setinfo _pw hunter2");
    assert_eq!(cvars.get_setinfo("_pw"), Some("hunter2"));
    assert!(
        cvars
            .userinfo_vars()
            .any(|(k, v)| k == "_pw" && v == "hunter2")
    );
    assert!(
        cvars
            .take_dirty_userinfo()
            .iter()
            .any(|(k, v)| k == "_pw" && v == "hunter2")
    );
    assert!(
        actions.iter().any(|a| matches!(
            a,
            EngineAction::Forward(args) if args.first().map(String::as_str) == Some("setinfo")
                && args.get(1).map(String::as_str) == Some("_pw")
                && args.get(2).map(String::as_str) == Some("hunter2")
        )),
        "expected forwarded setinfo action, got {actions:?}"
    );
    assert!(
        cvars
            .serialize_config()
            .contains("setinfo \"_pw\" \"hunter2\"\n")
    );

    // Usage check on 1 arg (`hw.dll:0x102be02c`).
    let _ = cvars.execute_console_line("setinfo only_key");
    assert!(
        cvars
            .log_lines()
            .iter()
            .any(|l| l.text.contains("usage: setinfo [ <key> <value> ]"))
    );

    // 0 args prints current setinfo table.
    let _ = cvars.execute_console_line("setinfo");
    assert!(cvars.log_lines().iter().any(|l| l.text.contains("_pw")));

    // 2b) Registered USERINFO CVars (`name`, `_vgui_menus`) stay out of `self.setinfo` so direct
    //     CVar updates never go stale and `serialize_config()` mirrors retail `hw.dll:0x101d3f7c`
    //     `Info_WriteVars` (skipping registered CVars).
    let _ = cvars.execute_console_line("setinfo name Bob");
    assert_eq!(cvars.get_setinfo("name"), Some("Bob"));
    assert!(
        !cvars.setinfo().contains_key("name"),
        "registered USERINFO cvar `name` must not be duplicated into setinfo map"
    );
    let _ = cvars.execute_console_line("name Alice");
    assert_eq!(cvars.get_str("name"), "Alice");
    assert_eq!(
        cvars.get_setinfo("name"),
        Some("Alice"),
        "get_setinfo(name) must reflect updated CVar value, not stale Bob"
    );
    let cfg_alice = cvars.serialize_config();
    assert!(
        cfg_alice.contains("name \"Alice\"\n"),
        "serialize_config must write `name \"Alice\"`: {cfg_alice}"
    );
    assert!(
        !cfg_alice.contains("setinfo \"name\""),
        "serialize_config must never write stale `setinfo \"name\"`: {cfg_alice}"
    );

    // Clearing `_vgui_menus` or `_pw` via empty value must NOT re-insert an empty setinfo entry.
    let _ = cvars.execute_console_line("setinfo _vgui_menus \"\"");
    assert!(!cvars.setinfo().contains_key("_vgui_menus"));
    assert_eq!(cvars.get_setinfo("_vgui_menus"), None);
    let cfg_cleared = cvars.serialize_config();
    assert!(
        !cfg_cleared.contains("setinfo \"_vgui_menus\""),
        "cleared `_vgui_menus` must not serialize empty setinfo line: {cfg_cleared}"
    );
    let _ = cvars.execute_console_line("setinfo _vgui_menus 1");
    assert_eq!(cvars.get_setinfo("_vgui_menus"), Some("1"));
    assert_eq!(
        cvars
            .serialize_config()
            .matches("setinfo \"_vgui_menus\" \"1\"\n")
            .count(),
        1
    );

    let _ = cvars.execute_console_line("setinfo _pw \"\"");
    assert_eq!(cvars.get_setinfo("_pw"), None);
    assert!(!cvars.serialize_config().contains("setinfo \"_pw\""));

    // 3) `differences` lists only modified cvars, and `reset <cvar>` restores its default.
    cvars.set("sv_gravity", "500");
    let before_diff = cvars.log_lines().len();
    let _ = cvars.execute_console_line("differences");
    let diff_lines: Vec<String> = cvars
        .log_lines()
        .iter()
        .skip(before_diff)
        .map(|l| l.text.clone())
        .collect();
    assert!(
        diff_lines
            .iter()
            .any(|l| l.contains("sv_gravity") && l.contains("500") && l.contains("800")),
        "differences must report modified sv_gravity: {diff_lines:?}"
    );
    assert!(
        !diff_lines.iter().any(|l| l.contains("mp_friendlyfire")),
        "differences must not report unchanged cvars: {diff_lines:?}"
    );

    let _ = cvars.execute_console_line("reset sv_gravity");
    assert_eq!(cvars.get_str("sv_gravity"), "800");

    // Bare `reset` must still forward to server (KZ `/reset` compatibility).
    let bare_actions = cvars.execute_console_line("reset");
    assert!(
        bare_actions
            .iter()
            .any(|a| matches!(a, EngineAction::Forward(args) if args.as_slice() == ["reset"])),
        "bare `reset` must forward to server, got {bare_actions:?}"
    );

    // 4) Retail `PRIVILEGED` (`0x400`) & `FILTERABLE` (`0x800`) flags (`hw.dll:0x101bda50`).
    for priv_name in [
        "cl_filterstuffcmd",
        "rcon_address",
        "rcon_password",
        "rcon_port",
        "sv_logsecret",
    ] {
        let c = cvars
            .get(priv_name)
            .unwrap_or_else(|| panic!("missing privileged cvar {priv_name}"));
        assert!(
            c.flags.contains(CVarFlags::PRIVILEGED),
            "{priv_name} must carry CVarFlags::PRIVILEGED"
        );
        assert!(cvars.is_privileged_for_stufftext(priv_name));
    }

    for filt_name in [
        "rate",
        "fps_max",
        "developer",
        "volume",
        "mp3volume",
        "voice_enable",
        "sys_ticrate",
        "ex_interp",
        "speak_enabled",
    ] {
        let c = cvars
            .get(filt_name)
            .unwrap_or_else(|| panic!("missing filterable cvar {filt_name}"));
        assert!(
            c.flags.contains(CVarFlags::FILTERABLE),
            "{filt_name} must carry CVarFlags::FILTERABLE"
        );
    }

    // With `cl_filterstuffcmd 0`, `PRIVILEGED` is still blocked, `FILTERABLE` & `cl_*` are allowed.
    cvars.set("cl_filterstuffcmd", "0");
    let err = cvars
        .set_from_stufftext("rcon_password", "pwned")
        .expect_err("rcon_password must be rejected from stufftext");
    assert!(
        err.contains("rcon_password is a privileged variable"),
        "expected retail error string, got {err:?}"
    );
    assert_eq!(cvars.set_from_stufftext("fps_max", "99"), Ok(true));
    assert_eq!(cvars.get_str("fps_max"), "99");

    // With `cl_filterstuffcmd 1`, `FILTERABLE` and `cl_`/`gl_`/`m_`/`r_`/`hud_` prefixes are blocked.
    cvars.set("cl_filterstuffcmd", "1");
    assert!(cvars.set_from_stufftext("fps_max", "20").is_err());
    assert_eq!(cvars.get_str("fps_max"), "99");
    assert!(cvars.is_privileged_for_stufftext("cl_updaterate"));
    assert!(cvars.is_privileged_for_stufftext("gl_polyoffset"));
    assert!(cvars.is_privileged_for_stufftext("m_pitch"));
    assert!(cvars.is_privileged_for_stufftext("r_drawviewmodel"));
    assert!(cvars.is_privileged_for_stufftext("hud_fastswitch"));
}
