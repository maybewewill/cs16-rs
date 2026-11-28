use cs_cvar::{CVarFlags, CVarRegistry};

#[test]
fn gap_033_retail_build_10210_default_values() {
    let reg = CVarRegistry::new_with_defaults();
    // Values from retail `cstrike/config.cfg`, `hw.dll`, `client.dll`, `mp.dll` (Build 10210).
    for (name, want) in [
        ("rate", "30000"),
        ("cl_dlmax", "512"),
        ("cl_crosshair_size", "0"),
        ("cl_logocolor", "orange"),
        ("cl_filterstuffcmd", "0"),
        ("hud_fastswitch", "0"),
        ("mp3volume", "0.8"),
        ("voice_scale", "1"),
        ("bot_quota", "0"),
        ("bot_difficulty", "0"),
        ("bot_defer_to_human", "0"),
        ("mp_roundtime", "5"),
        ("mp_freezetime", "6"),
        ("hud_takesshots", "0"),
        ("hud_drawhistory_time", "5"),
        ("hd_background", "0"),
    ] {
        assert_eq!(reg.get_str(name), want, "GAP-033: default of `{name}`");
    }
}

#[test]
fn gap_033_server_cvars_are_not_archived_like_retail() {
    let mut reg = CVarRegistry::new_with_defaults();
    // Retail `mp.dll` registers every `mp_*`/`bot_*` cvar as FCVAR_SERVER only and the engine
    // `hostname` has no flags: none of them are written to `config.cfg`.
    let offenders: Vec<&str> = reg
        .vars()
        .values()
        .filter(|c| {
            // `mp_decals` is a client-side cvar retail archives (`config.cfg: mp_decals "300"`).
            (c.name == "hostname" || c.name.starts_with("mp_") || c.name.starts_with("bot_"))
                && c.name != "mp_decals"
                && c.flags.contains(CVarFlags::ARCHIVE)
        })
        .map(|c| c.name.as_str())
        .collect();
    assert!(offenders.is_empty(), "GAP-033: ARCHIVE on {offenders:?}");
    reg.set("hostname", "My Server");
    reg.set("mp_roundtime", "3");
    reg.set("bot_quota", "4");
    let cfg = reg.serialize_config();
    for n in ["hostname", "mp_roundtime", "bot_quota"] {
        assert!(
            !cfg.lines().any(|l| l.starts_with(&format!("{n} "))),
            "GAP-033: `{n}` leaked into serialized config.cfg"
        );
    }
    // Client cvars retail archives still are.
    assert!(cfg.contains("rate \"30000\""));
    assert!(cfg.contains("cl_dlmax \"512\""));
}

#[test]
fn gap_138_gamma_and_brightness_defaults_match_hw_dll_registration() {
    // hw.dll registers `gamma "2.2"` / `brightness "0.0"`; `cstrike/config.cfg` (2.5 / 1.0) is a
    // user's saved config, not a default.
    let reg = CVarRegistry::new_with_defaults();
    assert!((reg.get_f32("gamma") - 2.2).abs() < 1e-6, "GAP-138 gamma");
    assert_eq!(reg.get_f32("brightness"), 0.0, "GAP-138 brightness");
}
