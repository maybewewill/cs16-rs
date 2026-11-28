//! Batch A9 behavioural regression tests for GAP-285 in `cs-local`:
//! `cs_local::new_server_with` (used by both `cs-local` and `cs-server`) must attach `decals`,
//! `model_loader`, `file_provider`, `listen_server`, and `hpk_dir` BEFORE `activate_map()` runs,
//! so initial-map `infodecal` entities resolve valid decal indices (emitting `TE_BSPDECAL` into
//! signon `Init`) and multi-frame `env_sprite` entities resolve `model_frames > 1` on map 1.

#![forbid(unsafe_code)]

use cs_assets::bsp::Entity;
use cs_clientcore::tempents::RenderEffect;
use cs_engine::ServerMap;
use cs_local::{LocalGame, LocalOptions};
use cs_vfs::{Vfs, VfsConfig};

fn make_decals_wad(lump_names: &[&str]) -> Vec<u8> {
    // Minimal valid WAD3 header + directory table containing the named decal lumps.
    let dir_off = 12u32;
    let mut wad = Vec::with_capacity(12 + lump_names.len() * 32);
    wad.extend_from_slice(b"WAD3");
    wad.extend_from_slice(&(lump_names.len() as u32).to_le_bytes());
    wad.extend_from_slice(&dir_off.to_le_bytes());
    for name in lump_names {
        let mut dir = [0u8; 32];
        dir[0..4].copy_from_slice(&12u32.to_le_bytes());
        dir[12] = 0x43; // miptex
        let bytes = name.as_bytes();
        let n = bytes.len().min(15);
        dir[16..16 + n].copy_from_slice(&bytes[..n]);
        wad.extend_from_slice(&dir);
    }
    wad
}

fn make_idsp_sprite(num_frames: i32) -> Vec<u8> {
    // Minimal GoldSrc IDSP v2 sprite header (`PrecacheTables::load_studio` reads `numframes` at [28..32]).
    let mut spr = vec![0u8; 40];
    spr[0..4].copy_from_slice(b"IDSP");
    spr[4..8].copy_from_slice(&2i32.to_le_bytes());
    spr[28..32].copy_from_slice(&num_frames.to_le_bytes());
    spr
}

fn entity(pairs: &[(&str, &str)]) -> Entity {
    Entity {
        properties: pairs
            .iter()
            .map(|&(k, v)| (k.to_string(), v.to_string()))
            .collect(),
    }
}

#[test]
fn gap_285_initial_map_attaches_decals_and_model_loader_before_activate_map() {
    let vfs = Vfs::from_memory([
        (
            "decals.wad".to_string(),
            make_decals_wad(&["{crack1", "{shot1"]),
        ),
        ("sprites/test_anim.spr".to_string(), make_idsp_sprite(6)),
    ]);

    let map = ServerMap::stub_with_entities(
        "gap285_init",
        vec![
            entity(&[("classname", "info_player_start"), ("origin", "0 0 36")]),
            entity(&[
                ("classname", "info_player_deathmatch"),
                ("origin", "64 0 36"),
            ]),
            entity(&[
                ("classname", "infodecal"),
                ("texture", "{crack1"),
                ("origin", "16 16 8"),
            ]),
            entity(&[
                ("classname", "env_sprite"),
                ("model", "sprites/test_anim.spr"),
                ("framerate", "10"),
                ("spawnflags", "1"), // SF_SPRITE_STARTON
                ("origin", "32 0 64"),
            ]),
        ],
    );

    let mut game = LocalGame::start_with_map(map, Some(vfs), &LocalOptions::default())
        .expect("local server starts on synthetic map 1");
    assert_eq!(
        game.server().decal_index("{crack1"),
        0,
        "decals.wad must be loaded before activate_map"
    );

    // Advance frames on map 1 (NO `change_map`!) so signon Init & sprite thinks run.
    game.run_frames(50);

    // 1) Initial-map `infodecal` emitted `TE_BSPDECAL` into signon `Init` buffer on map 1.
    let effects = game.connection_mut().fx_mut().take_render_effects();
    let has_bsp_decal = effects.iter().any(|e| {
        matches!(
            e,
            RenderEffect::Decal {
                decal: 0,
                permanent: true,
                ..
            }
        )
    });
    assert!(
        has_bsp_decal,
        "initial-map infodecal must emit TE_BSPDECAL(decal=0, permanent=true) on map 1, got {effects:?}"
    );

    // 2) Initial-map multi-frame `env_sprite` resolved `model_frames == 6 > 1` and animated past frame 0.
    let sprite_frame = game
        .server()
        .edicts()
        .iter_live()
        .find(|(_, e)| e.vars.classname == "env_sprite")
        .map(|(_, e)| e.vars.frame)
        .expect("env_sprite edict must be live");
    assert!(
        sprite_frame > 0.0,
        "initial-map multi-frame env_sprite must animate past frame 0 (got frame={sprite_frame})"
    );
}

#[test]
fn gap_285_retail_de_aztec_initial_map_decals_and_sprites() {
    let vfs = match Vfs::discover(None, VfsConfig::default()) {
        Ok(v) => v,
        Err(_) => {
            if std::env::var("CS16_REQUIRE_RETAIL").ok().as_deref() == Some("1") {
                panic!("CS16_REQUIRE_RETAIL=1 set but retail CS 1.6 directory not found");
            }
            eprintln!("SKIPPED: no retail CS 1.6 directory (set CS16_GAMEDIR)");
            return;
        }
    };

    // Real retail `de_aztec` contains both `infodecal` (2) and `env_sprite` (72) entities.
    let mut game =
        LocalGame::start(&vfs, "de_aztec", &LocalOptions::default()).expect("start de_aztec");
    assert!(
        game.server().decal_index("{crack1") >= 0,
        "retail decals.wad must be attached on map 1"
    );
    game.run_frames(5);

    let effects = game.connection_mut().fx_mut().take_render_effects();
    let decal_count = effects
        .iter()
        .filter(|e| {
            matches!(
                e,
                RenderEffect::Decal {
                    permanent: true,
                    ..
                }
            )
        })
        .count();
    assert!(
        decal_count > 0,
        "retail de_aztec initial map must spawn and replicate >0 infodecal BSP decals on map 1"
    );
    let sprite_count = game
        .server()
        .edicts()
        .iter_live()
        .filter(|(_, e)| e.vars.classname == "env_sprite")
        .count();
    assert!(
        sprite_count > 0,
        "retail de_aztec initial map must have live env_sprite edicts on map 1"
    );
}
