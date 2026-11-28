mod common;

use std::collections::BTreeMap;

use common::Harness;
use cs_engine::{ServerFileProvider, ServerMap};

struct Files(BTreeMap<String, Vec<u8>>);

impl ServerFileProvider for Files {
    fn read_file(&self, rel_path: &str) -> Option<Vec<u8>> {
        self.0.get(&rel_path.to_ascii_lowercase()).cloned()
    }
}

fn files(entries: &[(&str, &str)]) -> Box<Files> {
    Box::new(Files(
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.as_bytes().to_vec()))
            .collect(),
    ))
}

#[test]
fn gap_036_exec_runs_commands_comments_quotes_and_nested_files() {
    let mut h = Harness::new(4);
    h.server.set_file_provider(files(&[
        (
            "server.cfg",
            "// dedicated\nsv_maxspeed 123 // trailing comment\nhostname \"a;b // c\"\nexec extra.cfg\n",
        ),
        ("extra.cfg", "mp_timelimit 7; mp_c4timer 31\n"),
        ("loop.cfg", "exec loop.cfg\n"),
    ]));
    let out = h.server.exec_startup_config(false);
    assert!(out.is_empty(), "{out}");
    assert_eq!(h.server.cvar_str("sv_maxspeed"), "123");
    assert_eq!(h.server.cvar_str("hostname"), "a;b // c");
    assert_eq!(h.server.cvar_str("mp_timelimit"), "7");
    assert_eq!(h.server.cvar_str("mp_c4timer"), "31");

    // The console command, refusals and recursion.
    let outcome = h.server.console_command("exec missing.cfg");
    assert!(
        format!("{outcome:?}").contains("couldn't exec missing.cfg"),
        "{outcome:?}"
    );
    let outcome = h.server.console_command("exec ../server.cfg");
    assert!(
        format!("{outcome:?}").contains("invalid path"),
        "{outcome:?}"
    );
    let outcome = h.server.console_command("exec banned.txt");
    assert!(
        format!("{outcome:?}").contains("not a .cfg or .rc file"),
        "{outcome:?}"
    );
    let outcome = h.server.console_command("exec loop.cfg");
    assert!(format!("{outcome:?}").contains("nested"), "{outcome:?}");
}

#[test]
fn gap_036_map_change_runs_mapchangecfgfile_and_load_unload_configs() {
    let mut h = Harness::new(4);
    h.server.set_file_provider(files(&[
        ("mapchange.cfg", "mp_freezetime 4\n"),
        ("maps/second_load.cfg", "mp_buytime 2.5\n"),
        ("maps/test_unload.cfg", "mp_startmoney 9000\n"),
        ("listen.cfg", "sv_gravity 321\n"),
    ]));
    h.server.set_cvar("mapchangecfgfile", "mapchange.cfg");
    h.server.set_cvar("lservercfgfile", "listen.cfg");
    h.server.change_map(ServerMap::stub("second"));
    assert_eq!(h.server.cvar_str("mp_freezetime"), "4");
    assert_eq!(h.server.cvar_str("mp_buytime"), "2.5");
    // The old map's unload config ran as it was left.
    assert_eq!(h.server.cvar_str("mp_startmoney"), "9000");
    // A dedicated server does not run the listen config.
    assert_ne!(h.server.cvar_str("sv_gravity"), "321");

    h.server.set_listen_server(true);
    h.server.change_map(ServerMap::stub("third"));
    assert_eq!(h.server.cvar_str("sv_gravity"), "321");
}

#[test]
fn gap_036_a_changelevel_inside_a_config_is_queued_for_the_caller() {
    let mut h = Harness::new(4);
    h.server
        .set_file_provider(files(&[("server.cfg", "changelevel de_dust2\n")]));
    h.server.exec_startup_config(false);
    assert_eq!(
        h.server.take_pending_change_level().as_deref(),
        Some("de_dust2")
    );
}
