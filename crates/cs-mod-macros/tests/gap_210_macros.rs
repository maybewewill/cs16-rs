use cs_mod_macros::cs_mod_cmd;

#[cs_mod_cmd("amx_kick", "amx_ban")]
fn handle_admin_cmd() -> i32 {
    1
}

#[test]
fn gap_210_cs_mod_cmd_matches_first_whitespace_token_with_arguments() {
    assert!(handle_admin_cmd_matches_cmd("amx_kick"));
    assert!(handle_admin_cmd_matches_cmd("amx_kick bob"));
    assert!(handle_admin_cmd_matches_cmd(
        "  AMX_KICK   \"bob smith\" griefing  "
    ));
    assert!(handle_admin_cmd_matches_cmd("amx_ban\t#1\t0\tcheating"));

    // Must not false-match commands that merely share a prefix or empty input.
    assert!(!handle_admin_cmd_matches_cmd(""));
    assert!(!handle_admin_cmd_matches_cmd("   "));
    assert!(!handle_admin_cmd_matches_cmd("amx_kickban bob"));
    assert!(!handle_admin_cmd_matches_cmd("amx_slay bob"));
    assert_eq!(handle_admin_cmd(), 1);
}
