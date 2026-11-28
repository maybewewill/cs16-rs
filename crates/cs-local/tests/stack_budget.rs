//! Regression guards ensuring `CsGame`, `Server`, and `LocalGame` stay heap-boxed and start
//! cleanly on a strict 1 MiB Windows-default thread stack in both `dev` and `--release` builds.

use std::mem::size_of;

use cs_assets::demo_pack::{DEMO_MAP_NAME, build_instant_demo_pack};
use cs_clientcore::ConnState;
use cs_engine::Server;
use cs_game::CsGame;
use cs_local::{LocalGame, LocalOptions};
use cs_mod_host::{ModdedGame, ServerModHost};
use cs_vfs::{Vfs, VfsConfig};

#[test]
fn server_and_game_types_stay_compact_on_stack() {
    assert!(
        size_of::<CsGame>() <= 128,
        "CsGame must stay heap-boxed (got {} bytes)",
        size_of::<CsGame>()
    );
    assert!(
        size_of::<ModdedGame<CsGame>>() <= 256,
        "ModdedGame<CsGame> must stay compact (got {} bytes)",
        size_of::<ModdedGame<CsGame>>()
    );
    assert!(
        size_of::<Server<CsGame>>() <= 8192,
        "Server<CsGame> must stay compact (got {} bytes)",
        size_of::<Server<CsGame>>()
    );
    assert!(
        size_of::<Server<ModdedGame<CsGame>>>() <= 8192,
        "Server<ModdedGame<CsGame>> must stay compact (got {} bytes)",
        size_of::<Server<ModdedGame<CsGame>>>()
    );
    assert!(
        size_of::<LocalGame>() <= 1024,
        "LocalGame must stay compact (got {} bytes)",
        size_of::<LocalGame>()
    );
}

#[test]
fn local_game_vanilla_and_modded_start_within_1mib_stack() {
    const ONE_MIB: usize = 1024 * 1024;
    let require_retail = std::env::var("CS16_REQUIRE_RETAIL").is_ok_and(|v| v == "1");

    // 1. Clean-room `dm_rusthouse` (vanilla + modded) on a strict 1 MiB stack.
    for enable_mods in [false, true] {
        let handle = std::thread::Builder::new()
            .name(format!("local-1mib-rusthouse-mods-{enable_mods}"))
            .stack_size(ONE_MIB)
            .spawn(move || {
                let pack = build_instant_demo_pack();
                let vfs = pack.to_vfs();
                let opts = LocalOptions {
                    bots: 9,
                    max_clients: 16,
                    text_menus: true,
                    enable_mods,
                    ..LocalOptions::default()
                };
                let mut local = LocalGame::start_boxed(&vfs, DEMO_MAP_NAME, &opts)
                    .expect("LocalGame::start_boxed(dm_rusthouse)");
                assert_eq!(local.connection().state(), &ConnState::InGame);
                local.run_frames(50);
                assert_eq!(local.connection().state(), &ConnState::InGame);
                assert_eq!(local.is_modded(), enable_mods);
                local.shutdown();
            })
            .expect("spawn 1 MiB thread");
        handle
            .join()
            .expect("1 MiB dm_rusthouse LocalGame thread must not overflow");
    }

    // 2. Retail `de_dust2` and `cs_office` (when Steam assets exist or `CS16_REQUIRE_RETAIL=1`).
    let vfs = match Vfs::discover(None, VfsConfig::default()) {
        Ok(v) => v,
        Err(err) => {
            assert!(
                !require_retail,
                "CS16_REQUIRE_RETAIL=1 but no retail install was found: {err}"
            );
            return;
        }
    };
    for map_name in ["de_dust2", "cs_office"] {
        let bsp = format!("maps/{map_name}.bsp");
        if !vfs.exists(&bsp) {
            assert!(
                !require_retail,
                "CS16_REQUIRE_RETAIL=1 but {bsp} is missing"
            );
            continue;
        }
        let thread_vfs = vfs.clone();
        let map_owned = map_name.to_string();
        let handle = std::thread::Builder::new()
            .name(format!("local-1mib-{map_name}"))
            .stack_size(ONE_MIB)
            .spawn(move || {
                let opts = LocalOptions {
                    bots: 9,
                    max_clients: 16,
                    text_menus: true,
                    ..LocalOptions::default()
                };
                let mut local = LocalGame::start_boxed(&thread_vfs, &map_owned, &opts)
                    .unwrap_or_else(|e| panic!("start_boxed({map_owned}) failed: {e}"));
                assert_eq!(local.connection().state(), &ConnState::InGame);
                local.run_frames(50);
                assert_eq!(local.connection().state(), &ConnState::InGame);
                local.shutdown();
            })
            .expect("spawn 1 MiB retail thread");
        handle
            .join()
            .unwrap_or_else(|_| panic!("1 MiB {map_name} LocalGame thread panicked"));
    }

    // Ensure `ServerModHost` remains lightweight on stack too.
    assert!(size_of::<ServerModHost>() <= 64);
}
