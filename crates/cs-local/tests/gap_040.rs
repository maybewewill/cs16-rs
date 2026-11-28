//! GAP-040: `cs_local::load_decal_names` loads `decals.wad` through `Vfs` layers (no `std::fs::read`
//! bypass), preserving `valve/decals.wad` + `cstrike/decals.wad` on in-memory/WASM and disk VFS.

use std::collections::HashMap;

use cs_local::load_decal_names;
use cs_vfs::{Vfs, VfsConfig};

/// Builds a minimal valid WAD3 archive containing dummy lumps with the given names.
fn make_wad3(lump_names: &[&str]) -> Vec<u8> {
    let payload = [0u8; 16];
    let header_len = 12usize;
    let data_len = lump_names.len() * payload.len();
    let dir_off = header_len + data_len;
    let mut out = Vec::with_capacity(dir_off + lump_names.len() * 32);
    out.extend_from_slice(b"WAD3");
    out.extend_from_slice(&(lump_names.len() as u32).to_le_bytes());
    out.extend_from_slice(&(dir_off as u32).to_le_bytes());
    for _ in lump_names {
        out.extend_from_slice(&payload);
    }
    for (i, name) in lump_names.iter().enumerate() {
        let mut entry = [0u8; 32];
        let pos = (header_len + i * payload.len()) as u32;
        entry[0..4].copy_from_slice(&pos.to_le_bytes());
        entry[4..8].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        entry[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        entry[12] = 0x43;
        let bytes = name.as_bytes();
        let n = bytes.len().min(15);
        entry[16..16 + n].copy_from_slice(&bytes[..n]);
        out.extend_from_slice(&entry);
    }
    out
}

#[test]
fn gap_040_load_decal_names_uses_vfs_layers_without_disk_fs() {
    let valve_wad = make_wad3(&["{shot1", "{blood1", "{scorch1"]);
    let cstrike_wad = make_wad3(&["{cs_logo", "{shot1"]);

    // Layered in-memory VFS (same representation used on WASM/browser).
    let mut layered = HashMap::new();
    layered.insert("valve/decals.wad".to_string(), valve_wad.clone());
    layered.insert("cstrike/decals.wad".to_string(), cstrike_wad.clone());
    let vfs = Vfs::from_layered_memory(layered, VfsConfig::default());

    let names = load_decal_names(&vfs);
    assert!(
        names.iter().any(|n| n.eq_ignore_ascii_case("{shot1")),
        "missing valve {{shot1: {names:?}"
    );
    assert!(
        names.iter().any(|n| n.eq_ignore_ascii_case("{blood1")),
        "missing valve {{blood1: {names:?}"
    );
    assert!(
        names.iter().any(|n| n.eq_ignore_ascii_case("{scorch1")),
        "missing valve {{scorch1: {names:?}"
    );
    assert!(
        names.iter().any(|n| n.eq_ignore_ascii_case("{cs_logo")),
        "missing cstrike {{cs_logo: {names:?}"
    );
    // Deduped case-insensitively across layers (4 unique decals).
    assert_eq!(names.len(), 4, "unexpected decal count: {names:?}");

    // Flat in-memory VFS with explicit `valve/decals.wad` + `cstrike/decals.wad` keys.
    let mut flat = HashMap::new();
    flat.insert("valve/decals.wad".to_string(), valve_wad);
    flat.insert("cstrike/decals.wad".to_string(), cstrike_wad);
    let flat_vfs = Vfs::from_memory(flat);
    let flat_names = load_decal_names(&flat_vfs);
    assert_eq!(flat_names, names);
}

#[test]
fn gap_040_retail_decals_wad_loads_valve_and_cstrike_via_vfs() {
    let vfs = match Vfs::discover(None, VfsConfig::default()) {
        Ok(v) => v,
        Err(err) => {
            if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
                panic!("CS16_REQUIRE_RETAIL=1 set but retail VFS unavailable: {err}");
            }
            eprintln!("skipping gap_040_retail_decals_wad_loads_valve_and_cstrike_via_vfs: {err}");
            return;
        }
    };
    let names = load_decal_names(&vfs);
    for required in [
        "{shot1", "{shot2", "{shot3", "{shot4", "{shot5", "{blood1", "{blood2", "{blood3",
        "{blood4", "{blood5", "{blood6", "{scorch1", "{scorch2", "{scorch3",
    ] {
        assert!(
            names.iter().any(|n| n.eq_ignore_ascii_case(required)),
            "retail VFS decals missing {required} (loaded {} decals)",
            names.len()
        );
    }
}
