use cs_client::ui::main_menu::{MainMenuRenderCtx, MainMenuUi};
use cs_client::ui::vgui_assets::{VguiAssetBank, load_brand_logo_texture};
use cs_client::ui::vgui_theme::VguiPalette;
use cs_client::ui::vgui2::VguiRuntime;
use cs_cvar::CVarRegistry;
use cs_vfs::{Vfs, VfsConfig};
use egui::{Pos2, Rect, Vec2};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

fn open_retail_vfs() -> Option<Vfs> {
    if let Ok(vfs) = Vfs::discover(None, VfsConfig::default()) {
        return Some(vfs);
    }
    if std::env::var("CS16_REQUIRE_RETAIL").as_deref() == Ok("1") {
        panic!(
            "CS16_REQUIRE_RETAIL=1 set but Half-Life/cstrike retail assets could not be discovered"
        );
    }
    eprintln!("skipping retail check: Half-Life/cstrike retail assets not discovered");
    None
}

/// Build a valid uncompressed 32-bit BGRA TGA image of `(width, height)`.
fn make_tga_rgba(width: u16, height: u16, rgba: [u8; 4]) -> Vec<u8> {
    let mut data = Vec::with_capacity(18 + usize::from(width) * usize::from(height) * 4);
    data.extend_from_slice(&[
        0, // id length
        0, // color map type
        2, // uncompressed true-color
        0, 0, 0, 0, 0, // color map spec
        0, 0, 0, 0, // x/y origin
    ]);
    data.extend_from_slice(&width.to_le_bytes());
    data.extend_from_slice(&height.to_le_bytes());
    data.push(32); // 32 bpp
    data.push(0x28); // top-left origin + 8-bit alpha
    for _ in 0..(usize::from(width) * usize::from(height)) {
        data.extend_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
    }
    data
}

struct TempModRoot {
    root: PathBuf,
}

impl TempModRoot {
    fn new(tag: &str) -> Self {
        let id = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("cs16_gap_d4_{tag}_{}_{}", std::process::id(), id));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("cstrike")).expect("create temp cstrike dir");
        Self { root }
    }

    fn write_cstrike_file(&self, rel: &str, bytes: &[u8]) {
        let full = self.root.join("cstrike").join(rel);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("create parent dirs");
        }
        std::fs::write(&full, bytes).expect("write temp VFS file");
    }

    fn open_vfs(&self) -> Vfs {
        Vfs::open(&self.root, VfsConfig::default()).expect("open temp VFS")
    }
}

impl Drop for TempModRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn gap_164_retail_tga_assets_override_brand_logo_fallback() {
    let ctx = egui::Context::default();
    let fallback_sz = load_brand_logo_texture(&ctx, "ref_brand")
        .expect("embedded logo-ui.png must decode")
        .size();

    // 1. VguiAssetBank::load prioritizes `resource/icon_steam.tga` over `platform/resource/icon_steam.tga`
    //    and over embedded `logo-ui.png`.
    let tmp_primary = TempModRoot::new("steam_icon_primary");
    tmp_primary.write_cstrike_file(
        "resource/icon_steam.tga",
        &make_tga_rgba(17, 19, [10, 200, 30, 255]),
    );
    tmp_primary.write_cstrike_file(
        "platform/resource/icon_steam.tga",
        &make_tga_rgba(19, 21, [200, 10, 30, 255]),
    );
    let vfs_primary = tmp_primary.open_vfs();
    let bank_primary = VguiAssetBank::load(&ctx, Some(&vfs_primary));
    let icon_primary = bank_primary
        .steam_icon
        .as_ref()
        .expect("steam_icon must load from resource/icon_steam.tga");
    assert_eq!(icon_primary.name(), "vgui_icon_steam");
    assert_eq!(
        icon_primary.size(),
        [17, 19],
        "GAP-164: resource/icon_steam.tga must take priority over platform/ and logo-ui.png"
    );

    let tmp_platform = TempModRoot::new("steam_icon_platform");
    tmp_platform.write_cstrike_file(
        "platform/resource/icon_steam.tga",
        &make_tga_rgba(19, 21, [200, 10, 30, 255]),
    );
    let vfs_platform = tmp_platform.open_vfs();
    let bank_platform = VguiAssetBank::load(&ctx, Some(&vfs_platform));
    let icon_platform = bank_platform
        .steam_icon
        .as_ref()
        .expect("steam_icon must load from platform/resource/icon_steam.tga");
    assert_eq!(icon_platform.name(), "vgui_icon_steam");
    assert_eq!(
        icon_platform.size(),
        [19, 21],
        "GAP-164: platform/resource/icon_steam.tga must take priority over logo-ui.png"
    );

    let bank_fallback = VguiAssetBank::load(&ctx, None);
    let icon_fallback = bank_fallback
        .steam_icon
        .as_ref()
        .expect("no-VFS fallback must load logo-ui.png");
    assert_eq!(icon_fallback.name(), "vgui_cs16rs_icon");
    assert_eq!(icon_fallback.size(), fallback_sz);

    // 2. MainMenuUi::show loads `resource/game_menu.tga` from VFS and skips `logo-ui.png` fallback.
    let tmp_menu = TempModRoot::new("game_menu_tga");
    tmp_menu.write_cstrike_file(
        "resource/game_menu.tga",
        &make_tga_rgba(131, 29, [255, 200, 0, 255]),
    );
    let vfs_menu = tmp_menu.open_vfs();
    let menu_ctx = egui::Context::default();
    let mut menu_ui = MainMenuUi::default();
    let mut vgui_rt = VguiRuntime::new();
    let mut cvars = CVarRegistry::new_with_defaults();
    let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
    menu_ctx.begin_pass(egui::RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    });
    menu_ui.show(
        &menu_ctx,
        &mut vgui_rt,
        &mut cvars,
        &MainMenuRenderCtx {
            vfs: Some(&vfs_menu),
            loc: None,
            available_maps: &[],
            in_game: false,
            bg_texture: None,
            steam_icon: None,
            palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
        },
    );
    let mut out_menu = menu_ctx.end_pass();
    let uploaded_sizes: Vec<[usize; 2]> = out_menu
        .textures_delta
        .set
        .values()
        .flat_map(|deltas| deltas.iter().map(|d| d.image.size()))
        .collect();
    out_menu.textures_delta.clear();
    assert!(
        uploaded_sizes.contains(&[131, 29]),
        "GAP-164: MainMenuUi must upload retail resource/game_menu.tga (131x29), uploaded={uploaded_sizes:?}"
    );
    assert!(
        !uploaded_sizes.contains(&fallback_sz),
        "GAP-164: MainMenuUi must NOT upload fallback logo-ui.png when resource/game_menu.tga exists"
    );

    // 3. VguiRuntime::paint_background_panel loads `gfx/vgui/CS_logo.tga` from VFS first,
    //    and falls back to `logo-ui.png` only when absent.
    let tmp_panel = TempModRoot::new("cs_logo_tga");
    tmp_panel.write_cstrike_file(
        "gfx/vgui/CS_logo.tga",
        &make_tga_rgba(43, 41, [255, 174, 0, 255]),
    );
    let vfs_panel = tmp_panel.open_vfs();
    let panel_ctx = egui::Context::default();
    let mut panel_rt = VguiRuntime::new();
    panel_ctx.begin_pass(egui::RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    });
    let painter = panel_ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::unique("gap164_panel_vfs"),
    ));
    panel_rt.paint_background_panel(&panel_ctx, &painter, screen, Some(&vfs_panel), "TEST");
    let mut out_panel = panel_ctx.end_pass();
    let panel_sizes: Vec<[usize; 2]> = out_panel
        .textures_delta
        .set
        .values()
        .flat_map(|deltas| deltas.iter().map(|d| d.image.size()))
        .collect();
    out_panel.textures_delta.clear();
    assert!(
        panel_sizes.contains(&[43, 41]),
        "GAP-164: VguiRuntime must load gfx/vgui/CS_logo.tga (43x41), uploaded={panel_sizes:?}"
    );
    assert!(
        !panel_sizes.contains(&fallback_sz),
        "GAP-164: VguiRuntime must NOT upload fallback logo-ui.png when gfx/vgui/CS_logo.tga exists"
    );

    // No-VFS fallback uploads the brand logo.
    let panel_ctx_fb = egui::Context::default();
    let mut panel_rt_fb = VguiRuntime::new();
    panel_ctx_fb.begin_pass(egui::RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    });
    let painter_fb = panel_ctx_fb.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::unique("gap164_panel_fb"),
    ));
    panel_rt_fb.paint_background_panel(&panel_ctx_fb, &painter_fb, screen, None, "TEST");
    let mut out_panel_fb = panel_ctx_fb.end_pass();
    let fb_sizes: Vec<[usize; 2]> = out_panel_fb
        .textures_delta
        .set
        .values()
        .flat_map(|deltas| deltas.iter().map(|d| d.image.size()))
        .collect();
    out_panel_fb.textures_delta.clear();
    assert!(
        fb_sizes.contains(&fallback_sz),
        "GAP-164: VguiRuntime must fall back to brand logo when VFS is absent"
    );

    // 4. Retail VFS check via Vfs::discover(None).
    if let Some(retail_vfs) = open_retail_vfs() {
        let retail_ctx = egui::Context::default();
        let bank = VguiAssetBank::load(&retail_ctx, Some(&retail_vfs));
        if cs_assets::scheme::load_image_rgba(&retail_vfs, "resource/icon_steam.tga").is_ok()
            || cs_assets::scheme::load_image_rgba(&retail_vfs, "platform/resource/icon_steam.tga")
                .is_ok()
        {
            assert_eq!(
                bank.steam_icon.as_ref().map(|h| h.name()),
                Some("vgui_icon_steam".to_string()),
                "GAP-164: retail VFS must use retail icon_steam.tga, not fallback"
            );
        }
        if let Ok(cs_logo) = cs_assets::scheme::load_image_rgba(&retail_vfs, "gfx/vgui/CS_logo.tga")
        {
            let mut rt = VguiRuntime::new();
            let tex = rt
                .ensure_texture(&retail_ctx, Some(&retail_vfs), "gfx/vgui/CS_logo")
                .expect("retail gfx/vgui/CS_logo.tga must load");
            assert_eq!(
                tex.size(),
                [cs_logo.width as usize, cs_logo.height as usize]
            );
        }
    }
}
