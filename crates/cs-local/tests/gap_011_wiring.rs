//! GAP-011 & GAP-015 production wiring: `cs_local::new_server_with_cvars` (used by both
//! `cs-local` and `cs-server`) automatically wires `hpk_dir` and `custom.hpk` from the disk VFS,
//! enabling startup HPAK loading, `HPAK_CheckSize`, `hpkextract`, and `cvarlist log`/`cmdlist log`.
#![forbid(unsafe_code)]

use cs_assets::hpak::{HpakArchive, HpakResource};
use cs_engine::{ConsoleOutcome, ServerConfig, ServerMap, res_type};
use cs_game::CsGame;
use cs_local::new_server_with_cvars;
use cs_proto48::crypto::{md5_digest, md5_digest_hex};
use cs_vfs::{Vfs, VfsConfig};

fn make_spray_wad(seed: u8) -> Vec<u8> {
    let (width, height) = (32u32, 32u32);
    let mip0 = (width * height) as usize;
    let mip1 = ((width / 2) * (height / 2)) as usize;
    let mip2 = ((width / 4) * (height / 4)) as usize;
    let mip3 = ((width / 8) * (height / 8)) as usize;
    let miptex_len = 40 + mip0 + mip1 + mip2 + mip3 + 2 + 256 * 3;
    let mut miptex = vec![0u8; miptex_len];
    miptex[0..6].copy_from_slice(b"{logo\0");
    miptex[16..20].copy_from_slice(&width.to_le_bytes());
    miptex[20..24].copy_from_slice(&height.to_le_bytes());
    let off0 = 40u32;
    let off1 = off0 + mip0 as u32;
    let off2 = off1 + mip1 as u32;
    let off3 = off2 + mip2 as u32;
    miptex[24..28].copy_from_slice(&off0.to_le_bytes());
    miptex[28..32].copy_from_slice(&off1.to_le_bytes());
    miptex[32..36].copy_from_slice(&off2.to_le_bytes());
    miptex[36..40].copy_from_slice(&off3.to_le_bytes());
    miptex[off0 as usize] = seed;
    let pal_hdr = off3 as usize + mip3;
    miptex[pal_hdr..pal_hdr + 2].copy_from_slice(&256u16.to_le_bytes());
    let last_rgb = pal_hdr + 2 + 255 * 3;
    miptex[last_rgb..last_rgb + 3].copy_from_slice(&[0, 0, 255]);

    let dir_off = 12 + miptex.len();
    let mut wad = Vec::with_capacity(dir_off + 32);
    wad.extend_from_slice(b"WAD3");
    wad.extend_from_slice(&1u32.to_le_bytes());
    wad.extend_from_slice(&(dir_off as u32).to_le_bytes());
    wad.extend_from_slice(&miptex);
    let mut dir = [0u8; 32];
    dir[0..4].copy_from_slice(&12u32.to_le_bytes());
    dir[4..8].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[8..12].copy_from_slice(&(miptex.len() as u32).to_le_bytes());
    dir[12] = 0x43;
    dir[16..22].copy_from_slice(b"{logo\0");
    wad.extend_from_slice(&dir);
    wad
}

#[test]
fn gap_011_and_015_new_server_wires_custom_hpk_and_gamedir_from_vfs() {
    let unique = format!(
        "cs16_gap011_vfs_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let root = std::env::temp_dir().join(unique);
    let _ = std::fs::remove_dir_all(&root);
    let cstrike = root.join("cstrike");
    let valve = root.join("valve");
    std::fs::create_dir_all(&cstrike).unwrap();
    std::fs::create_dir_all(&valve).unwrap();

    // Pre-populate `<root>/cstrike/custom.hpk` with a valid spray WAD.
    let wad = make_spray_wad(7);
    let md5 = md5_digest(&wad);
    let mut archive = HpakArchive::default();
    archive
        .insert(
            HpakResource {
                filename: format!("!MD5{}", md5_digest_hex(&md5)),
                res_type: res_type::DECAL,
                index: 0,
                download_size: wad.len() as u32,
                flags: 4,
                md5,
                reserved: [0u8; 32],
            },
            wad.clone(),
        )
        .unwrap();
    let hpk_path = cstrike.join("custom.hpk");
    std::fs::write(&hpk_path, archive.to_bytes().unwrap()).unwrap();

    let vfs = Vfs::open(&root, VfsConfig::default()).expect("open temp Vfs");
    let mut server = new_server_with_cvars(
        ServerConfig::default(),
        ServerMap::stub("de_dust2"),
        CsGame::new(),
        &vfs,
        &[],
    );

    // 1) Startup loaded custom.hpk automatically.
    assert_eq!(server.customization_store().spray_count(), 1);
    assert_eq!(
        server.customization_store().get_spray(&md5),
        Some(wad.as_slice())
    );

    // 2) `hpkextract custom.hpk 0` extracts to `<root>/cstrike/hpklmps/lmp0000.wad`.
    let ConsoleOutcome::Output(ext) = server.console_command("hpkextract custom.hpk 0") else {
        panic!("expected console output");
    };
    assert!(ext.contains("Extracting 1:"), "{ext}");
    assert_eq!(
        std::fs::read(cstrike.join("hpklmps/lmp0000.wad")).unwrap(),
        wad
    );

    // 3) `cvarlist log` & `cmdlist log` write directly to `<root>/cstrike/`.
    let ConsoleOutcome::Output(cv_out) = server.console_command("cvarlist log sv_grav") else {
        panic!("expected console output");
    };
    assert!(
        cv_out.contains("cvarlist logged to cvarlist00.txt"),
        "{cv_out}"
    );
    assert!(
        std::fs::read_to_string(cstrike.join("cvarlist00.txt"))
            .unwrap()
            .contains("sv_gravity")
    );
    let _ = server.console_command("cmdlist log hpk");
    assert!(
        std::fs::read_to_string(cstrike.join("cmdlist.txt"))
            .unwrap()
            .contains("hpkextract")
    );

    // 4) Passing `+hpk_maxsize 0.0001` via initial_cvars deletes oversized custom.hpk at startup.
    let server2 = new_server_with_cvars(
        ServerConfig::default(),
        ServerMap::stub("de_dust2"),
        CsGame::new(),
        &vfs,
        &[("hpk_maxsize".into(), "0.0001".into())],
    );
    assert_eq!(server2.customization_store().spray_count(), 0);
    assert!(!hpk_path.exists());

    let _ = std::fs::remove_dir_all(&root);
}
