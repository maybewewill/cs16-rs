use cs_cvar::{CVarRegistry, EngineAction};

#[test]
fn gap_226_adjust_crosshair_command_parses_and_completes() {
    let mut reg = CVarRegistry::new_with_defaults();

    // 1. Bare `adjust_crosshair` emits EngineAction::AdjustCrosshair(None) to cycle presets.
    let actions = reg.execute_console_line("adjust_crosshair");
    assert_eq!(
        actions,
        vec![EngineAction::AdjustCrosshair(None)],
        "GAP-226: bare `adjust_crosshair` must emit AdjustCrosshair(None)"
    );

    // 2. Indexed `adjust_crosshair 0..=4` emits EngineAction::AdjustCrosshair(Some(idx)).
    for idx in 0u8..=4 {
        let cmd = format!("adjust_crosshair {idx}");
        let actions = reg.execute_console_line(&cmd);
        assert_eq!(
            actions,
            vec![EngineAction::AdjustCrosshair(Some(idx))],
            "GAP-226: `{cmd}` must emit AdjustCrosshair(Some({idx}))"
        );
    }

    // 3. Command is registered in console autocomplete.
    let (best, candidates) = reg.complete("adjust_cross", &[]);
    assert!(
        best.as_deref() == Some("adjust_crosshair")
            || candidates.iter().any(|m| m == "adjust_crosshair"),
        "GAP-226: `adjust_crosshair` must appear in command completions (best={best:?}, candidates={candidates:?})"
    );
}
