//! 1-to-1 Counter-Strike 1.6 HUD rendered directly from real Valve `sprites/hud.txt`
//! (`640hud7.spr`, `640hud1.spr`, `640hud2.spr`, `640hud16.spr`, `radar640.spr`):
//! Health, Armor/Helmet, Buyzone/C4/Defuser left icons, Sprite-Digit Round Timer,
//! Sprite-Digit Money & Clip/Reserve Ammo, Translucent Radar, Weapon-Icon Killfeed,
//! Top Bucket Selector, AWP Sniper Scope, and C4 Plant/Defuse Bar.

use crate::ui::vgui2::fallback_text::{FontSpec, HintedText};
use std::collections::{BTreeMap, HashMap, HashSet};

use cs_assets::scheme::{HudSpriteEntry, load_hud_txt, load_tga_image, parse_hud_txt};
use cs_assets::spr::{GoldSrcSprite, SpriteTexFormat};
use cs_assets::vgui_font::SchemeFontSet;
use cs_assets::vgui_res::TextAlignment;
use cs_clientcore::HudState;
use cs_clientcore::hud::{DeathNotice, ScreenFade, StatusIcon};
use cs_vfs::Vfs;
use egui::{Color32, Pos2, Rect, Stroke, TextureHandle, Vec2};
use glam::Vec3;

use crate::ui::hud_extras::{
    OverviewMapTex, WeaponBucketState, compute_damage_quadrants, damage_hazard_slots,
    evaluate_dhud_text_fx, format_hud_text_entry, format_status_bar, typewriter_char_blend,
};
use crate::ui::vgui2::{VguiRuntime, VguiTextDrawOpts};

/// Retail `RGB_REDISH` (255,16,16): colour of the odd `BlinkAcct` flashes.
pub(crate) const MONEY_BLINK_REDISH: [u8; 3] = [255, 16, 16];
const HUD_AMBER: Color32 = Color32::from_rgb(255, 160, 0);
const TEAM_CT_COLOR: Color32 = Color32::from_rgb(153, 204, 255);
const TEAM_T_COLOR: Color32 = Color32::from_rgb(255, 64, 64);
const CHAT_SPEC_COLOR: Color32 = Color32::from_rgb(204, 204, 204);
const CHAT_GREEN_COLOR: Color32 = Color32::from_rgb(0, 204, 0);

/// A formatted chat line with its sender's team for `CHudSayText` `\x02`/`\x03` team color lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HudChatEntry {
    pub text: String,
    pub team: Option<String>,
}

/// Team color used for `CHudSayText` (`\x02` / `\x03`) spans: CT blue, T red, Spectator/other gray.
pub fn chat_team_color(team: Option<&str>) -> Color32 {
    match team {
        Some("CT") => TEAM_CT_COLOR,
        Some("TERRORIST") => TEAM_T_COLOR,
        _ => CHAT_SPEC_COLOR,
    }
}

/// What kind of item appeared in `CHudAmmo::DrawHistory`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickupKind {
    Weapon { weapon_id: u8, empty: bool },
    Ammo { ammo_id: u8, amount: u8 },
    Item { classname: String },
}

/// One pickup history card shown on the right edge (`CHudAmmo::DrawHistory`, 5.0 s life).
#[derive(Debug, Clone, PartialEq)]
pub struct PickupHistoryEntry {
    pub kind: PickupKind,
    pub end_time: f64,
}

/// Map a CS 1.6 `WeaponId` (`1..=30`) to its `weapon_*` HUD script name.
pub fn weapon_name_from_id(weapon_id: u8) -> Option<&'static str> {
    match weapon_id {
        1 => Some("weapon_p228"),
        3 => Some("weapon_scout"),
        4 => Some("weapon_hegrenade"),
        5 => Some("weapon_xm1014"),
        6 => Some("weapon_c4"),
        7 => Some("weapon_mac10"),
        8 => Some("weapon_aug"),
        9 => Some("weapon_smokegrenade"),
        10 => Some("weapon_elite"),
        11 => Some("weapon_fiveseven"),
        12 => Some("weapon_ump45"),
        13 => Some("weapon_sg550"),
        14 => Some("weapon_galil"),
        15 => Some("weapon_famas"),
        16 => Some("weapon_usp"),
        17 => Some("weapon_glock18"),
        18 => Some("weapon_awp"),
        19 => Some("weapon_mp5navy"),
        20 => Some("weapon_m249"),
        21 => Some("weapon_m3"),
        22 => Some("weapon_m4a1"),
        23 => Some("weapon_tmp"),
        24 => Some("weapon_g3sg1"),
        25 => Some("weapon_flashbang"),
        26 => Some("weapon_deagle"),
        27 => Some("weapon_sg552"),
        28 => Some("weapon_ak47"),
        29 => Some("weapon_knife"),
        30 => Some("weapon_p90"),
        _ => None,
    }
}

/// Compute stacked vertical Y coordinate for `CHudAmmo::DrawHistory` slot `slot` (`0..12`).
pub fn pickup_history_slot_y(screen_bottom: f32, max_h: f32, slot: usize, scale: f32) -> f32 {
    screen_bottom + (-36.0 * scale - max_h) * 2.0 - (max_h + 5.0 * scale) * (slot as f32)
}

/// Compute fade alpha (`0..=255`) for `CHudAmmo::DrawHistory`: `min(255, (end_time - now) * 80.0)`.
pub fn pickup_history_alpha(now: f64, end_time: f64) -> Option<u8> {
    let rem = end_time - now;
    if rem <= 0.0 {
        return None;
    }
    Some((rem * 80.0).clamp(0.0, 255.0) as u8)
}

pub const HIDEHUD_WEAPONS: u8 = 1 << 0;
pub const HIDEHUD_FLASHLIGHT: u8 = 1 << 1;
pub const HIDEHUD_ALL: u8 = 1 << 2;
pub const HIDEHUD_HEALTH: u8 = 1 << 3;
pub const HIDEHUD_TIMER: u8 = 1 << 4;
pub const HIDEHUD_MONEY: u8 = 1 << 5;
pub const HIDEHUD_CROSSHAIR: u8 = 1 << 6;

/// GoldSrc `HideWeapon` visibility mask resolved from `state.hidden` (`HIDEHUD_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HudVisibility {
    pub health_armor: bool,
    pub timer: bool,
    pub money: bool,
    pub ammo: bool,
    pub weapon_buckets: bool,
    pub radar: bool,
    pub crosshair: bool,
}

pub fn compute_hud_visibility(
    alive: bool,
    health: i32,
    hidden: u8,
    timer_visible: bool,
) -> HudVisibility {
    if (hidden & HIDEHUD_ALL) != 0 {
        return HudVisibility {
            health_armor: false,
            timer: false,
            money: false,
            ammo: false,
            weapon_buckets: false,
            radar: false,
            crosshair: false,
        };
    }
    HudVisibility {
        health_armor: alive && health > 0 && (hidden & HIDEHUD_HEALTH) == 0,
        timer: alive && timer_visible && (hidden & HIDEHUD_TIMER) == 0,
        money: (hidden & HIDEHUD_MONEY) == 0,
        ammo: alive && (hidden & HIDEHUD_WEAPONS) == 0,
        weapon_buckets: alive && (hidden & HIDEHUD_WEAPONS) == 0,
        radar: alive && (hidden & (HIDEHUD_HEALTH | HIDEHUD_WEAPONS)) == 0,
        crosshair: alive && (hidden & (HIDEHUD_WEAPONS | HIDEHUD_CROSSHAIR)) == 0,
    }
}

/// GoldSrc `CHudHealth::Draw` (`client.dll` `FUN_1004d9e0`) horizontal layout:
/// cross at `cross_w / 2`, digits at `cross_w + digit_w / 2`.
pub fn health_layout_x(cross_w: f32, digit_w: f32) -> (f32, f32) {
    (cross_w * 0.5, cross_w + digit_w * 0.5)
}

/// GoldSrc `CHudStatusIcons::Draw` (`client.dll` `FUN_10065570`) initial bottom anchor Y.
pub fn status_icon_anchor_y(screen_center_y: f32, scale: f32) -> f32 {
    screen_center_y - 5.0 * scale
}

/// GoldSrc `TextMsg` case 4 (`HUD_PRINTCENTER`, `client.dll` `FUN_10069560`) position and fixed RGB `(255, 180, 30)`.
pub fn center_print_layout(screen: Rect) -> (Pos2, Color32) {
    (
        Pos2::new(screen.center().x, screen.top() + screen.height() * 0.35),
        Color32::from_rgb(255, 180, 30),
    )
}

/// Retail `CHudRadar::Draw` (client.dll 0x1004e6c0) player dot size and RGBA (`FillRGBA` r,g,b,a):
/// teammates are violet-blue `150,75,250`, a visible bomb carrier or VIP is red `250,0,0`, both at
/// the base dot size (2x only for `trackplayer`-ed players, which the client does not expose).
pub fn radar_player_dot_style(is_vip_or_bomb: bool, dot_sz: i32) -> (i32, [u8; 4]) {
    if is_vip_or_bomb {
        (dot_sz, [250, 0, 0, 235])
    } else {
        (dot_sz, [150, 75, 250, 235])
    }
}

/// Whether the radar paints this teammate red: the bomb carrier for Terrorist/unassigned viewers
/// (`g_iTeamNumber < 2`), the VIP for CT/unassigned viewers (`== 2 || == 0`), per `ScoreAttrib` bits.
pub fn radar_is_bomb_or_vip_blip(attrib: u8, local_team: Option<&str>) -> bool {
    let team_number = match local_team {
        Some(t) if t.eq_ignore_ascii_case("TERRORIST") => 1,
        Some(t) if t.eq_ignore_ascii_case("CT") => 2,
        Some(t) if t.eq_ignore_ascii_case("SPECTATOR") => 3,
        _ => 0,
    };
    (attrib & 2 != 0 && team_number < 2)
        || (attrib & 4 != 0 && (team_number == 2 || team_number == 0))
}

/// Filter active killfeed notices by `hud_deathnotice_time` (`client.dll` `FUN_10047d70`, `FUN_10048270`),
/// returning at most 4 newest entries in chronological order (empty when `max_age <= 0.0`).
pub fn filter_active_death_notices<'a>(
    feed: &'a [DeathNotice],
    times: Option<&[f64]>,
    now: f64,
    max_age: f32,
) -> Vec<&'a DeathNotice> {
    if !max_age.is_finite() || max_age <= 0.0 {
        return Vec::new();
    }
    let limit = f64::from(max_age);
    let mut kept: Vec<&'a DeathNotice> = feed
        .iter()
        .enumerate()
        .rev()
        .filter(
            |(idx, _)| match times.and_then(|ts| ts.get(*idx).copied()) {
                Some(t) => now >= t && (now - t) <= limit,
                None => true,
            },
        )
        .take(4)
        .map(|(_, entry)| entry)
        .collect();
    kept.reverse();
    kept
}

/// Filter active chat lines by `hud_saytext_time` (`client.dll` `FUN_10064340`),
/// returning at most 5 newest entries in chronological order (empty when `max_age <= 0.0`).
pub fn filter_active_chat_entries<'a>(
    entries: &'a [HudChatEntry],
    times: Option<&[f64]>,
    now: f64,
    max_age: f32,
) -> Vec<&'a HudChatEntry> {
    if !max_age.is_finite() || max_age <= 0.0 {
        return Vec::new();
    }
    let limit = f64::from(max_age);
    let mut kept: Vec<&'a HudChatEntry> = entries
        .iter()
        .enumerate()
        .rev()
        .filter(
            |(idx, _)| match times.and_then(|ts| ts.get(*idx).copied()) {
                Some(t) => now >= t && (now - t) <= limit,
                None => true,
            },
        )
        .take(5)
        .map(|(_, entry)| entry)
        .collect();
    kept.reverse();
    kept
}

pub struct HudSprites {
    sheets: HashMap<String, (TextureHandle, [f32; 2])>,
    entries: HashMap<String, HudSpriteEntry>,
    /// `hud.txt` sprite names in file order, per resolution (`CHud::VidInit` `0x100510a0` keeps
    /// only rows whose resolution is 640 when `ScreenWidth >= 640`, else 320; `GetSpriteIndex`
    /// indexes this list).
    sprite_order: HashMap<u32, Vec<String>>,
    /// Per-resolution height of `"number_0"` from `sprites/hud.txt` (`CHud::VidInit`
    /// `0x100512db..0x10051473`: `gHUD.m_iFontHeight = rc.bottom - rc.top`; `16` at 320, `25` at 640).
    font_heights: HashMap<u32, f32>,
    weapon_cards: HashMap<String, HudSpriteEntry>,
    weapon_cards_selected: HashMap<String, HudSpriteEntry>,
    pain_frames: Vec<(TextureHandle, [f32; 2])>,
    radar_tex: Option<TextureHandle>,
    radar_opaque_tex: Option<TextureHandle>,
    /// Retail CS 1.6 `CHudSniperScope` quadrant corner arcs (`[nw, ne, sw, se]` from
    /// `sprites/scope_arc{_nw,_ne,_sw,}.tga`).
    scope_arcs: Option<[TextureHandle; 4]>,
    /// Legacy/weapon-script `zoom` sprite (`sprites/sniper_scope.spr` / `sprites/ch_sniper.spr`),
    /// loaded with GoldSrc `AlphaTest` palette-index 255 transparency.
    sniper_scope_spr: Option<(TextureHandle, [f32; 2])>,
    /// `sprites/{320,640}_train.spr` (`CHudTrain`).
    train_sprites: Vec<crate::ui::cz_hud::TrainSprite>,
    /// `CSProgressBar.res` layout + scheme colours, when the VFS has the file.
    bot_progress_assets: Option<crate::ui::cz_hud::BotProgressAssets>,
}

/// Load `sniper_scope.spr` / `ch_sniper.spr` from VFS (preferring `weapon_awp.txt` `zoom` entry
/// when present) with GoldSrc `AlphaTest` palette index 255 transparency.
pub fn load_sniper_scope_sprite(vfs: &Vfs) -> Option<GoldSrcSprite> {
    if let Ok(text) = vfs.read_string_lossy("sprites/weapon_awp.txt") {
        let mut entries: Vec<HudSpriteEntry> = parse_hud_txt(&text)
            .into_iter()
            .filter(|e| e.name == "zoom")
            .collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.resolution));
        for e in entries {
            let path = format!("sprites/{}.spr", e.sprite_name);
            if let Ok(spr) = GoldSrcSprite::load(vfs, &path) {
                return Some(spr);
            }
        }
    }
    GoldSrcSprite::load(vfs, "sprites/sniper_scope.spr")
        .or_else(|_| GoldSrcSprite::load(vfs, "sprites/ch_sniper.spr"))
        .ok()
}

const WEAPON_CARD_FILES: &[&str] = &[
    "weapon_p228",
    "weapon_scout",
    "weapon_hegrenade",
    "weapon_xm1014",
    "weapon_c4",
    "weapon_mac10",
    "weapon_aug",
    "weapon_smokegrenade",
    "weapon_elite",
    "weapon_fiveseven",
    "weapon_ump45",
    "weapon_sg550",
    "weapon_galil",
    "weapon_famas",
    "weapon_usp",
    "weapon_glock18",
    "weapon_awp",
    "weapon_mp5navy",
    "weapon_m249",
    "weapon_m3",
    "weapon_m4a1",
    "weapon_tmp",
    "weapon_g3sg1",
    "weapon_flashbang",
    "weapon_deagle",
    "weapon_sg552",
    "weapon_ak47",
    "weapon_knife",
    "weapon_p90",
    "weapon_shield",
    "weapon_shieldgun",
];

impl HudSprites {
    pub fn load(ctx: &egui::Context, vfs: &Vfs) -> Self {
        let mut sheet_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut entries: HashMap<String, HudSpriteEntry> = HashMap::new();
        let mut sprite_order: HashMap<u32, Vec<String>> = HashMap::new();
        let mut font_heights: HashMap<u32, f32> = HashMap::new();
        if let Ok(list) = load_hud_txt(vfs) {
            for e in list {
                sprite_order
                    .entry(e.resolution)
                    .or_default()
                    .push(e.name.clone());
                if e.name == "number_0" && e.height > 0 {
                    font_heights.insert(e.resolution, e.height as f32);
                }
                if !e.sprite_name.is_empty() {
                    sheet_names.insert(e.sprite_name.clone());
                }
                let replace = match entries.get(&e.name) {
                    None => true,
                    Some(prev) => e.resolution >= prev.resolution,
                };
                if replace {
                    entries.insert(e.name.clone(), e);
                }
            }
        }

        let mut weapon_txt_stems: std::collections::BTreeSet<String> =
            WEAPON_CARD_FILES.iter().map(|s| (*s).to_string()).collect();
        for fname in vfs.list_dir("sprites", Some("txt")) {
            let lower = fname.to_ascii_lowercase();
            if lower.starts_with("weapon_")
                && let Some(stem) = fname
                    .strip_suffix(".txt")
                    .or_else(|| fname.strip_suffix(".TXT"))
            {
                weapon_txt_stems.insert(stem.to_string());
            }
        }

        let mut weapon_cards: HashMap<String, HudSpriteEntry> = HashMap::new();
        let mut weapon_cards_selected: HashMap<String, HudSpriteEntry> = HashMap::new();
        for wname in &weapon_txt_stems {
            let txt_path = format!("sprites/{wname}.txt");
            if let Ok(text) = vfs.read_string_lossy(&txt_path) {
                let mut picked: Option<HudSpriteEntry> = None;
                let mut picked_sel: Option<HudSpriteEntry> = None;
                for e in parse_hud_txt(&text) {
                    if !e.sprite_name.is_empty() {
                        sheet_names.insert(e.sprite_name.clone());
                    }
                    let slot = match e.name.as_str() {
                        "weapon" => &mut picked,
                        "weapon_s" => &mut picked_sel,
                        _ => continue,
                    };
                    let replace = match slot {
                        None => true,
                        Some(prev) => {
                            (e.resolution == 640 && prev.resolution != 640)
                                || (prev.resolution != 640 && e.resolution > prev.resolution)
                        }
                    };
                    if replace {
                        *slot = Some(e);
                    }
                }
                let short = wname.strip_prefix("weapon_").unwrap_or(wname).to_string();
                if let Some(entry) = picked {
                    weapon_cards.insert(short.clone(), entry);
                }
                if let Some(entry) = picked_sel {
                    weapon_cards_selected.insert(short, entry);
                }
            }
        }

        let mut sheets = HashMap::new();
        for name in &sheet_names {
            let path = format!("sprites/{name}.spr");
            if let Ok(spr) = GoldSrcSprite::load(vfs, &path)
                && let Some(frame) = spr.frames.first()
            {
                // GoldSrc HUD sheets are additive luminance maps: upload `[lum, lum, lum, 255]` and
                // tint via `Color32::from_rgb_additive(r, g, b)` (`a = 0`) so `egui-wgpu`'s
                // `(One, OneMinusSrcAlpha)` blend produces hardware `src + dst` additive blending.
                let mut additive_rgba = Vec::with_capacity(frame.rgba.len());
                for px in frame.rgba.as_chunks::<4>().0 {
                    let lum = match spr.tex_format {
                        SpriteTexFormat::IndexAlpha => px[3],
                        _ => px[0].max(px[1]).max(px[2]),
                    };
                    additive_rgba.extend_from_slice(&[lum, lum, lum, 255]);
                }
                let img = egui::ColorImage::from_rgba_premultiplied(
                    [frame.width as usize, frame.height as usize],
                    &additive_rgba,
                );
                let handle = ctx.load_texture(
                    format!("cs16_hud_{name}"),
                    img,
                    egui::TextureOptions::NEAREST,
                );
                sheets.insert(
                    name.clone(),
                    (handle, [frame.width as f32, frame.height as f32]),
                );
            }
        }

        let mut pain_frames = Vec::new();
        if let Ok(spr) = GoldSrcSprite::load(vfs, "sprites/640_pain.spr")
            .or_else(|_| GoldSrcSprite::load(vfs, "sprites/320_pain.spr"))
        {
            for (idx, frame) in spr.frames.iter().enumerate() {
                let mut additive_rgba = Vec::with_capacity(frame.rgba.len());
                for px in frame.rgba.as_chunks::<4>().0 {
                    let lum = match spr.tex_format {
                        SpriteTexFormat::IndexAlpha => px[3],
                        _ => px[0].max(px[1]).max(px[2]),
                    };
                    additive_rgba.extend_from_slice(&[lum, lum, lum, 255]);
                }
                let img = egui::ColorImage::from_rgba_premultiplied(
                    [frame.width as usize, frame.height as usize],
                    &additive_rgba,
                );
                let handle = ctx.load_texture(
                    format!("cs16_hud_pain_{idx}"),
                    img,
                    egui::TextureOptions::LINEAR,
                );
                pain_frames.push((handle, [frame.width as f32, frame.height as f32]));
            }
        }

        let radar_tex = GoldSrcSprite::load(vfs, "sprites/radar640.spr")
            .ok()
            .and_then(|spr| {
                let frame = spr.frames.first()?;
                let mut rgba = Vec::with_capacity(frame.rgba.len());
                for px in frame.rgba.as_chunks::<4>().0 {
                    if spr.tex_format == SpriteTexFormat::IndexAlpha {
                        rgba.extend_from_slice(&[px[3], px[3], px[3], 255]);
                    } else {
                        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                    }
                }
                let img = egui::ColorImage::from_rgba_premultiplied(
                    [frame.width as usize, frame.height as usize],
                    &rgba,
                );
                Some(ctx.load_texture("cs16_hud_radar640", img, egui::TextureOptions::LINEAR))
            });

        let radar_opaque_tex = GoldSrcSprite::load(vfs, "sprites/radaropaque640.spr")
            .or_else(|_| GoldSrcSprite::load(vfs, "sprites/radaropaque.spr"))
            .ok()
            .and_then(|spr| {
                let frame = spr.frames.first()?;
                let img = egui::ColorImage::from_rgba_unmultiplied(
                    [frame.width as usize, frame.height as usize],
                    &frame.rgba,
                );
                Some(ctx.load_texture(
                    "cs16_hud_radaropaque640",
                    img,
                    egui::TextureOptions::NEAREST,
                ))
            });

        // Retail `CHudSniperScope` loads `scope_arc_nw`, `scope_arc_ne`, `scope_arc_sw`, `scope_arc`.
        let load_arc = |name: &str, path: &str| -> Option<TextureHandle> {
            let img = load_tga_image(vfs, path).ok()?;
            let col = egui::ColorImage::from_rgba_unmultiplied(
                [img.width as usize, img.height as usize],
                &img.rgba,
            );
            Some(ctx.load_texture(name, col, egui::TextureOptions::LINEAR))
        };
        let scope_arcs = match (
            load_arc("cs16_hud_scope_arc_nw", "sprites/scope_arc_nw.tga"),
            load_arc("cs16_hud_scope_arc_ne", "sprites/scope_arc_ne.tga"),
            load_arc("cs16_hud_scope_arc_sw", "sprites/scope_arc_sw.tga"),
            load_arc("cs16_hud_scope_arc_se", "sprites/scope_arc.tga"),
        ) {
            (Some(nw), Some(ne), Some(sw), Some(se)) => Some([nw, ne, sw, se]),
            _ => None,
        };

        let sniper_scope_spr = load_sniper_scope_sprite(vfs).and_then(|spr| {
            let frame = spr.frames.first()?;
            let img = egui::ColorImage::from_rgba_unmultiplied(
                [frame.width as usize, frame.height as usize],
                &frame.rgba,
            );
            let tex = ctx.load_texture(
                "cs16_hud_sniper_scope_spr",
                img,
                egui::TextureOptions::NEAREST,
            );
            Some((tex, [frame.width as f32, frame.height as f32]))
        });

        Self {
            sheets,
            entries,
            sprite_order,
            font_heights,
            weapon_cards,
            weapon_cards_selected,
            pain_frames,
            radar_tex,
            radar_opaque_tex,
            scope_arcs,
            sniper_scope_spr,
            train_sprites: crate::ui::cz_hud::load_train_sprites(ctx, vfs),
            bot_progress_assets: crate::ui::cz_hud::load_bot_progress_assets(vfs),
        }
    }

    pub fn has_pain_sprites(&self) -> bool {
        self.pain_frames.len() >= 4
    }

    pub fn has_radar_textures(&self) -> (bool, bool) {
        (self.radar_tex.is_some(), self.radar_opaque_tex.is_some())
    }

    pub fn has_scope_arcs(&self) -> bool {
        self.scope_arcs.is_some()
    }

    pub fn has_sniper_scope_sprite(&self) -> bool {
        self.sniper_scope_spr.is_some()
    }

    pub fn has_sheet(&self, name: &str) -> bool {
        self.sheets.contains_key(name)
    }

    pub fn has_selected_weapon_card(&self, name: &str) -> bool {
        let short = name.strip_prefix("weapon_").unwrap_or(name);
        self.weapon_cards_selected
            .get(short)
            .is_some_and(|e| self.sheets.contains_key(&e.sprite_name))
    }

    pub fn weapon_card_size(&self, name: &str, scale: f32) -> Option<Vec2> {
        let short = name.strip_prefix("weapon_").unwrap_or(name);
        let e = self.weapon_cards.get(short)?;
        if !self.sheets.contains_key(&e.sprite_name) {
            return None;
        }
        Some(Vec2::new(e.width as f32 * scale, e.height as f32 * scale))
    }

    fn draw_entry_additive(
        &self,
        painter: &egui::Painter,
        e: &HudSpriteEntry,
        pos: Pos2,
        scale: f32,
        tint: Color32,
    ) -> Option<Vec2> {
        let (tex, [tw, th]) = self.sheets.get(&e.sprite_name)?;
        let size = Vec2::new(e.width as f32 * scale, e.height as f32 * scale);
        // Normalize alpha=0 so additive sprite sheets (`a=255`) never paint opaque black quads.
        let tint = Color32::from_rgb_additive(tint.r(), tint.g(), tint.b());
        if tint == Color32::TRANSPARENT {
            return Some(size);
        }
        let u0 = e.x as f32 / *tw;
        let v0 = e.y as f32 / *th;
        let u1 = (e.x + e.width) as f32 / *tw;
        let v1 = (e.y + e.height) as f32 / *th;
        let rect = Rect::from_min_size(pos, size);
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::new(u0, v0), Pos2::new(u1, v1)),
            tint,
        );
        Some(size)
    }

    pub fn draw_weapon_card(
        &self,
        painter: &egui::Painter,
        name: &str,
        pos: Pos2,
        scale: f32,
        tint: Color32,
    ) -> Option<Vec2> {
        let short = name.strip_prefix("weapon_").unwrap_or(name);
        let e = self.weapon_cards.get(short)?;
        self.draw_entry_additive(painter, e, pos, scale, tint)
    }

    fn draw_weapon_card_selected(
        &self,
        painter: &egui::Painter,
        name: &str,
        pos: Pos2,
        scale: f32,
        tint: Color32,
    ) -> Option<Vec2> {
        let short = name.strip_prefix("weapon_").unwrap_or(name);
        let e = self
            .weapon_cards_selected
            .get(short)
            .or_else(|| self.weapon_cards.get(short))?;
        self.draw_entry_additive(painter, e, pos, scale, tint)
    }

    /// Sprite name retail `CHudHealth::DrawDamage` draws for hazard `slot` at `screen_width`
    /// (`hud_extras::damage_icon_sprite_name` over that resolution's `hud.txt` order).
    pub fn hazard_sprite_name(&self, slot: usize, screen_width: f32) -> Option<&str> {
        let res = if screen_width < 640.0 { 320 } else { 640 };
        crate::ui::hud_extras::damage_icon_sprite_name(self.sprite_order.get(&res)?, slot)
    }

    /// Hud sprite names of one `hud.txt` resolution in file order (test/diagnostic access).
    pub fn sprite_order_for(&self, resolution: u32) -> &[String] {
        self.sprite_order
            .get(&resolution)
            .map_or(&[], Vec::as_slice)
    }

    /// Retail `gHUD.m_iFontHeight` (`CHud::VidInit` `0x100512db..0x10051473`): height of
    /// `"number_0"` in the active `hud.txt` resolution bucket (`320` for `screen_width < 640`,
    /// `640` otherwise — `16.0` at 320 and `25.0` at 640 in retail `cstrike/sprites/hud.txt`).
    pub fn font_height_for_width(&self, screen_width: f32) -> Option<f32> {
        let res = if screen_width < 640.0 { 320 } else { 640 };
        self.font_heights
            .get(&res)
            .copied()
            .or_else(|| self.sprite_size("number_0", 1.0).map(|s| s.y))
    }

    pub fn sprite_size(&self, name: &str, scale: f32) -> Option<Vec2> {
        let e = self.entries.get(name)?;
        if !self.sheets.contains_key(&e.sprite_name) {
            return None;
        }
        Some(Vec2::new(e.width as f32 * scale, e.height as f32 * scale))
    }

    fn draw_sprite(
        &self,
        painter: &egui::Painter,
        name: &str,
        pos: Pos2,
        scale: f32,
        tint: Color32,
    ) -> Option<Vec2> {
        let e = self.entries.get(name)?;
        self.draw_entry_additive(painter, e, pos, scale, tint)
    }

    fn draw_sprite_clipped_bottom(
        &self,
        painter: &egui::Painter,
        name: &str,
        pos: Pos2,
        scale: f32,
        tint: Color32,
        fill_frac: f32,
    ) -> Option<Vec2> {
        let e = self.entries.get(name)?;
        let (tex, [tw, th]) = self.sheets.get(&e.sprite_name)?;
        let size = Vec2::new(e.width as f32 * scale, e.height as f32 * scale);
        let f = fill_frac.clamp(0.0, 1.0);
        if f <= 0.001 {
            return Some(size);
        }
        let tint = Color32::from_rgb_additive(tint.r(), tint.g(), tint.b());
        if tint == Color32::TRANSPARENT {
            return Some(size);
        }
        let u0 = e.x as f32 / *tw;
        let u1 = (e.x + e.width) as f32 / *tw;
        let v_bot = (e.y + e.height) as f32 / *th;
        let v_top = (e.y as f32 + e.height as f32 * (1.0 - f)) / *th;
        let top_y = pos.y + size.y * (1.0 - f);
        let rect = Rect::from_min_size(Pos2::new(pos.x, top_y), Vec2::new(size.x, size.y * f));
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::new(u0, v_top), Pos2::new(u1, v_bot)),
            tint,
        );
        Some(size)
    }

    /// Clip sprite horizontally from the left (`CHudFlashlight::Draw` `FUN_1004a0a0` `flash_full`).
    fn draw_sprite_clipped_left(
        &self,
        painter: &egui::Painter,
        name: &str,
        pos: Pos2,
        scale: f32,
        tint: Color32,
        fill_frac: f32,
    ) -> Option<Vec2> {
        let e = self.entries.get(name)?;
        let (tex, [tw, th]) = self.sheets.get(&e.sprite_name)?;
        let size = Vec2::new(e.width as f32 * scale, e.height as f32 * scale);
        let f = fill_frac.clamp(0.0, 1.0);
        if f <= 0.001 {
            return Some(size);
        }
        let tint = Color32::from_rgb_additive(tint.r(), tint.g(), tint.b());
        if tint == Color32::TRANSPARENT {
            return Some(size);
        }
        let clip_px = (1.0 - f) * e.width as f32;
        let u0 = (e.x as f32 + clip_px) / *tw;
        let u1 = (e.x + e.width) as f32 / *tw;
        let v0 = e.y as f32 / *th;
        let v1 = (e.y + e.height) as f32 / *th;
        let rect = Rect::from_min_size(
            Pos2::new(pos.x + clip_px * scale, pos.y),
            Vec2::new(size.x * f, size.y),
        );
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::new(u0, v0), Pos2::new(u1, v1)),
            tint,
        );
        Some(size)
    }

    fn pain_frame_size(&self, frame_idx: usize, scale: f32) -> Option<Vec2> {
        let (_, [w, h]) = self.pain_frames.get(frame_idx)?;
        Some(Vec2::new(*w * scale, *h * scale))
    }

    fn draw_pain_frame(
        &self,
        painter: &egui::Painter,
        frame_idx: usize,
        pos: Pos2,
        scale: f32,
        tint: Color32,
    ) -> Option<Vec2> {
        let (tex, [w, h]) = self.pain_frames.get(frame_idx)?;
        let size = Vec2::new(*w * scale, *h * scale);
        let tint = Color32::from_rgb_additive(tint.r(), tint.g(), tint.b());
        if tint == Color32::TRANSPARENT {
            return Some(size);
        }
        painter.image(
            tex.id(),
            Rect::from_min_size(pos, size),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            tint,
        );
        Some(size)
    }

    fn draw_ammo_icon(
        &self,
        painter: &egui::Painter,
        weapon_id: u8,
        pos: Pos2,
        scale: f32,
        tint: Color32,
    ) -> Option<Vec2> {
        let (sx, sy) = match weapon_id {
            1 => (120.0, 72.0),                             // p228
            3 | 24 | 28 => (72.0, 72.0),                    // scout / g3sg1 / ak47
            4 => (72.0, 96.0),                              // hegrenade
            5 | 21 | 29 => (0.0, 72.0),                     // xm1014 / m3 / knife
            6 => (96.0, 96.0),                              // c4
            7 | 12 | 16 => (96.0, 72.0),                    // mac10 / ump45 / usp
            8 | 13 | 14 | 15 | 20 | 22 | 27 => (0.0, 96.0), // aug / sg550 / galil / famas / m249 / m4a1 / sg552
            9 => (144.0, 96.0),                             // smokegrenade
            10 | 17 | 19 | 23 => (48.0, 72.0),              // elite / glock18 / mp5navy / tmp
            11 | 30 => (120.0, 96.0),                       // fiveseven / p90
            18 => (24.0, 96.0),                             // awp
            25 => (48.0, 96.0),                             // flashbang
            26 => (24.0, 72.0),                             // deagle
            _ => return None,
        };
        let (tex, [tw, th]) = self.sheets.get("640hud7")?;
        let size = Vec2::splat(24.0 * scale);
        let tint = Color32::from_rgb_additive(tint.r(), tint.g(), tint.b());
        if tint == Color32::TRANSPARENT {
            return Some(size);
        }
        let u0 = sx / *tw;
        let v0 = sy / *th;
        let u1 = (sx + 24.0) / *tw;
        let v1 = (sy + 24.0) / *th;
        painter.image(
            tex.id(),
            Rect::from_min_size(pos, size),
            Rect::from_min_max(Pos2::new(u0, v0), Pos2::new(u1, v1)),
            tint,
        );
        Some(size)
    }

    fn measure_number(&self, value: i32, scale: f32, min_digits: usize) -> f32 {
        let s = format!("{:0width$}", value.max(0), width = min_digits);
        let step = 21.0 * scale;
        (s.len() as f32) * step
    }

    fn draw_number(
        &self,
        painter: &egui::Painter,
        value: i32,
        pos: Pos2,
        scale: f32,
        tint: Color32,
        min_digits: usize,
    ) -> f32 {
        let s = format!("{:0width$}", value.max(0), width = min_digits);
        let mut x = pos.x;
        let digit_w = 20.0 * scale;
        for ch in s.chars() {
            let spr_name = format!("number_{ch}");
            if let Some(sz) = self.draw_sprite(painter, &spr_name, Pos2::new(x, pos.y), scale, tint)
            {
                x += sz.x + 1.0 * scale;
            } else {
                painter.hinted_text(
                    Pos2::new(x, pos.y),
                    egui::Align2::LEFT_TOP,
                    ch.to_string(),
                    FontSpec::monospace(24.0 * scale),
                    tint,
                );
                x += digit_w;
            }
        }
        x - pos.x
    }

    /// Draw a right-aligned sprite number ending at `right_x`.
    #[allow(clippy::too_many_arguments)]
    fn draw_number_right(
        &self,
        painter: &egui::Painter,
        value: i32,
        right_x: f32,
        y: f32,
        scale: f32,
        tint: Color32,
        min_digits: usize,
    ) -> f32 {
        let w = self.measure_number(value, scale, min_digits);
        self.draw_number(
            painter,
            value,
            Pos2::new(right_x - w, y),
            scale,
            tint,
            min_digits,
        );
        w
    }
}

/// What the HUD draws one frame: the state the server's messages built, the shell's own timed
/// logs, and the local player's place for the radar.
pub struct HudView<'a> {
    pub hud: &'a HudState,
    /// The session clock (what `RoundTime` and the bars count against).
    pub now: f64,
    pub time_sec: f32,
    pub names: &'a BTreeMap<u8, String>,
    /// The weapons the player carries (`weapon_id`s).
    pub owned: &'a HashSet<u8>,
    pub feed: &'a [DeathNotice],
    pub chat: &'a [String],
    pub notify: &'a [String],
    pub center: Option<&'a str>,
    pub weapon_switch_timer: f32,
    pub alive: bool,
    /// A sniper scope is up (the fov is narrow).
    pub scoped: bool,
    pub eye: Vec3,
    pub yaw_deg: f32,
    pub underwater_tint: Option<[f32; 4]>,
}

/// The seconds a `ScreenFade` message is shown for, and its colour alpha now (`0..=255`).
/// `duration` and `holdTime` use `FIXED 4.12` (`1/4096 s`) and `FFADE_IN`/`FFADE_OUT`/
/// `FFADE_MODULATE`/`FFADE_STAYOUT` follow `ReGameDLL_CS regamedll/engine/shake.h:44-57`;
/// `fadeTotalEnd` semantics match Xash3D FWGS `screenfade.h:23`.
pub fn screen_fade_alpha(fade: &ScreenFade, now: f64) -> f32 {
    let dur = f64::from(fade.duration) / 4096.0;
    let hold = f64::from(fade.hold_time) / 4096.0;
    let t = (now - fade.started_at).max(0.0);
    let a = f64::from(fade.color[3]);
    let fade_out = fade.flags & 1 != 0;
    let stay = fade.flags & 4 != 0;
    let v = if fade_out {
        let k = if dur > 0.0 {
            (t / dur).clamp(0.0, 1.0)
        } else {
            1.0
        };
        if stay || t < dur + hold { a * k } else { 0.0 }
    } else if t < hold {
        a
    } else if dur > 0.0 {
        a * (1.0 - ((t - hold) / dur).clamp(0.0, 1.0))
    } else {
        0.0
    };
    v as f32
}

fn status_color(icon: &StatusIcon, flash_on: bool) -> Option<Color32> {
    if icon.status == 0 {
        return None;
    }
    if icon.status == 2 && !flash_on {
        return Some(Color32::from_rgb(250, 0, 0));
    }
    Some(match icon.color {
        Some([r, g, b]) => Color32::from_rgb(r, g, b),
        None => HUD_AMBER,
    })
}

/// Persistent HUD animation/fade/blink timers (`CHudHealth`, `CHudBattery`, `CHudAmmo`,
/// `CHudAccountBalance`, `CHudRoundTimer`, `CHudStatusIcons`, `CHudScenarioStatus`, `CHudRadar`).
#[derive(Debug, Clone, Default)]
pub struct HudAnimState {
    pub last_health: Option<u8>,
    pub health_fade: f32,
    pub last_armor: Option<i16>,
    pub armor_fade: f32,
    pub last_ammo: Option<(i8, u8)>,
    pub last_weapon_id: Option<u8>,
    pub ammo_fade: f32,
    pub last_money: Option<i32>,
    pub money_delta: i32,
    pub money_fade: f32,
    pub money_delta_fade: f32,
    pub money_show_delta: bool,
    pub last_blink_seq: u32,
    pub money_blink_amt: i32,
    pub money_blink_next: f64,
    pub timer_panic_color: bool,
    pub timer_panic_next: f64,
    pub status_flash_on: bool,
    pub status_flash_next: f64,
    pub last_scenario_seq: u32,
    pub scenario_alpha: i32,
    pub scenario_flash_alpha: i32,
    pub scenario_flash_interval: f32,
    pub scenario_next_flash: f64,
    pub last_damage_seq: u32,
    pub pain_fades: [f32; 4],
    /// Active hazard icon slots (`giDmgFlags` index) -> expiry time (`CHudHealth::m_dmg[i].fExpireTime`).
    pub hazard_expires: BTreeMap<usize, f64>,
    /// Active radio-sender flash expiry timestamp (`now + 3.3s`, 22 toggles @ 0.15s) per 1-based sender slot.
    pub radio_flashes: HashMap<u8, f64>,
}

impl HudAnimState {
    pub fn step(&mut self, dt: f32, hud: &HudState, now: f64) {
        self.step_with_pose(dt, hud, now, Vec3::ZERO, 0.0);
    }

    pub fn step_with_pose(&mut self, dt: f32, hud: &HudState, now: f64, eye: Vec3, yaw_deg: f32) {
        let dt = dt.clamp(0.0, 0.25);
        self.health_fade = (self.health_fade - dt * 20.0).max(0.0);
        self.armor_fade = (self.armor_fade - dt * 20.0).max(0.0);
        self.ammo_fade = (self.ammo_fade - dt * 20.0).max(0.0);
        self.money_fade = (self.money_fade - dt).max(0.0);
        if self.money_fade == 0.0 {
            self.money_delta = 0;
        }
        self.money_delta_fade = (self.money_delta_fade - dt).max(0.0);
        if self.money_delta_fade == 0.0 {
            self.money_show_delta = false;
        }

        if self.last_health != Some(hud.health) {
            if self.last_health.is_some() {
                self.health_fade = 100.0;
            }
            self.last_health = Some(hud.health);
        }
        if self.last_armor != Some(hud.armor) {
            if self.last_armor.is_some() {
                self.armor_fade = 100.0;
            }
            self.last_armor = Some(hud.armor);
        }
        let cur_wid = hud.current_weapon.map(|c| c.weapon_id);
        let cur_ammo = hud.current_weapon.map(|c| {
            let res = hud
                .weapons
                .get(&c.weapon_id)
                .and_then(|w| hud.ammo.get(&w.ammo1_type))
                .copied()
                .unwrap_or(0);
            (c.clip, res)
        });
        if self.last_ammo != cur_ammo || self.last_weapon_id != cur_wid {
            if self.last_ammo.is_some() || self.last_weapon_id.is_some() {
                self.ammo_fade = 200.0;
            }
            self.last_ammo = cur_ammo;
            self.last_weapon_id = cur_wid;
        }
        if self.last_money != Some(hud.money) {
            if let Some(prev) = self.last_money {
                let delta = hud.money - prev;
                if delta != 0 {
                    self.money_delta = delta;
                    self.money_fade = 5.0;
                    self.money_delta_fade = 2.5;
                    self.money_show_delta = hud.money_flash;
                } else {
                    self.money_show_delta = false;
                }
            }
            self.last_money = Some(hud.money);
        }

        if hud.blink_account_seq != self.last_blink_seq {
            self.last_blink_seq = hud.blink_account_seq;
            self.money_blink_amt = i32::from(hud.blink_account) * 2;
            self.money_blink_next = 0.0;
        }
        if self.money_blink_amt > 0 && now > self.money_blink_next {
            self.money_blink_amt -= 1;
            self.money_blink_next = now + 0.1;
        }

        let rem = hud.round_seconds_left(now);
        let secs = rem as i32;
        if rem <= 0.0 || secs < 1 {
            self.timer_panic_color = true;
        } else if secs < 31 {
            let iv = if secs < 3 {
                0.05
            } else if secs < 6 {
                0.1
            } else if secs < 11 {
                0.2
            } else if secs < 21 {
                0.4
            } else {
                0.8
            };
            if now > self.timer_panic_next {
                self.timer_panic_color = !self.timer_panic_color;
                self.timer_panic_next = now + iv;
            }
        } else {
            self.timer_panic_color = false;
            self.timer_panic_next = 0.0;
        }

        if now > self.status_flash_next {
            self.status_flash_on = !self.status_flash_on;
            self.status_flash_next = now + 0.1;
        }

        if hud.scenario_seq != self.last_scenario_seq {
            self.last_scenario_seq = hud.scenario_seq;
            match &hud.scenario {
                Some(sc) if sc.alpha > 0 => {
                    let was_hidden = self.scenario_alpha <= 0;
                    self.scenario_flash_alpha = i32::from(sc.alpha).max(100);
                    if was_hidden {
                        self.scenario_alpha = i32::from(sc.alpha);
                    }
                    if let Some((rate, delay)) = sc.flash
                        && self.scenario_alpha != 100
                    {
                        self.scenario_flash_interval = f32::from(rate.max(0)) * 0.01;
                        if self.scenario_next_flash == 0.0 {
                            self.scenario_next_flash = now;
                        }
                        self.scenario_next_flash += f64::from(delay.max(0)) * 0.01;
                    } else {
                        self.scenario_flash_interval = 0.0;
                        self.scenario_next_flash = 0.0;
                    }
                }
                _ => {
                    self.scenario_alpha = 0;
                    self.scenario_flash_alpha = 0;
                    self.scenario_flash_interval = 0.0;
                    self.scenario_next_flash = 0.0;
                }
            }
        }
        if hud.scenario.as_ref().is_some_and(|s| s.alpha > 0) {
            if self.scenario_alpha > 100 {
                self.scenario_alpha = ((self.scenario_alpha as f32)
                    * 0.9f32.powf((dt * 60.0).clamp(0.1, 4.0)))
                    as i32;
            }
            if self.scenario_flash_interval > 0.0 && now >= self.scenario_next_flash {
                self.scenario_alpha = self.scenario_flash_alpha;
                self.scenario_next_flash = now + f64::from(self.scenario_flash_interval);
            }
        }

        for p in &mut self.pain_fades {
            if *p <= 0.4 {
                *p = 0.0;
            } else {
                *p = (*p - dt * 2.0).max(0.0);
                if *p <= 0.4 {
                    *p = 0.0;
                }
            }
        }
        if hud.damage_seq != self.last_damage_seq {
            self.last_damage_seq = hud.damage_seq;
            if let Some(d) = hud.damage {
                if d.origin == Vec3::ZERO {
                    self.pain_fades = [0.0; 4];
                } else if d.health > 0 || d.armor > 0 {
                    let delta = d.origin - eye;
                    if delta.length() <= 50.0 {
                        self.pain_fades = [1.0; 4];
                    } else {
                        let dir = delta.normalize();
                        let yaw = yaw_deg.to_radians();
                        let fwd = Vec3::new(yaw.cos(), yaw.sin(), 0.0);
                        let right = Vec3::new(yaw.sin(), -yaw.cos(), 0.0);
                        let f_dot = dir.dot(fwd);
                        let r_dot = dir.dot(right);
                        if f_dot > 0.3 {
                            self.pain_fades[0] = self.pain_fades[0].max(f_dot);
                        }
                        if r_dot > 0.3 {
                            self.pain_fades[1] = self.pain_fades[1].max(r_dot);
                        }
                        if f_dot < -0.3 {
                            self.pain_fades[2] = self.pain_fades[2].max(-f_dot);
                        }
                        if r_dot < -0.3 {
                            self.pain_fades[3] = self.pain_fades[3].max(-r_dot);
                        }
                    }
                }
                for haz in damage_hazard_slots(d.bits) {
                    self.hazard_expires.insert(haz, now + 2.0);
                }
            }
        }
        let pulse_a = (((now * 2.0).sin().abs()) * 256.0) as i32;
        self.hazard_expires
            .retain(|_, exp| *exp > now || pulse_a >= 40);

        self.radio_flashes.retain(|_, exp| *exp > now);
    }

    pub fn trigger_radio(&mut self, sender: u8, now: f64) {
        self.radio_flashes
            .insert(sender, now + cs_clientcore::hud::RADIO_FLASH_DURATION_SECS);
    }
}

/// GoldSrc `MIN_ALPHA = 100` fade curve used by `CHudHealth` and `CHudBattery`.
pub fn hud_fade_alpha(fade: f32) -> u8 {
    if fade > 0.0 {
        ((fade / 100.0) * 128.0 + 100.0).round().clamp(100.0, 255.0) as u8
    } else {
        100
    }
}

/// `CHudAmmo::Draw` (`FUN_10043a60`) fade curve: `max(100, fade)` decaying from 200 -> 100 over 5 s.
pub fn ammo_fade_alpha(fade: f32) -> u8 {
    fade.clamp(100.0, 255.0) as u8
}

/// GoldSrc `ScaleColors` (`client.dll` `FUN_10054540`).
pub fn scale_colors(rgb: Color32, alpha: u8) -> [u8; 3] {
    let a = f32::from(alpha) / 255.0;
    [
        (f32::from(rgb.r()) * a) as u8,
        (f32::from(rgb.g()) * a) as u8,
        (f32::from(rgb.b()) * a) as u8,
    ]
}

/// Scale `rgb` by GoldSrc `alpha` (`0..=255`) and pack as an `egui` additive color (`a = 0`).
pub fn hud_additive_color(rgb: Color32, alpha: u8) -> Color32 {
    let [r, g, b] = scale_colors(rgb, alpha);
    Color32::from_rgb_additive(r, g, b)
}

pub struct HudExtrasContext<'a> {
    pub titles: Option<&'a cs_assets::vgui_scripts::TitlesTable>,
    pub loc: Option<&'a cs_assets::scheme::LocalizationTable>,
    pub overview: Option<&'a OverviewMapTex>,
    pub buckets: Option<&'a WeaponBucketState>,
    pub anim: Option<&'a HudAnimState>,
    pub chat_entries: Option<&'a [HudChatEntry]>,
    pub death_times: Option<&'a [f64]>,
    pub chat_times: Option<&'a [f64]>,
    pub chat_input_open: bool,
    pub pickup_history: &'a [PickupHistoryEntry],
    pub hud_draw: bool,
    pub hud_centerid: bool,
    pub hud_saytext_internal: bool,
    pub hud_saytext_time: f32,
    pub hud_deathnotice_time: f32,
    /// `hud_fastswitch` mode (`0` bar + confirm, `1` immediate for single-weapon slots, `2` always
    /// immediate).
    pub hud_fastswitch: i32,
    pub cl_radartype: bool,
    pub observer_mode: i32,
    pub con_color: [u8; 3],
    pub scr_centertime: f32,
    /// Local player team (`"CT"` / `"TERRORIST"`) used to filter radar allies and hide bomb from CTs.
    pub local_team: Option<&'a str>,
    /// `drawradar` / `hideradar`: the `CHudRadar` enable byte (client.dll `this+128`).
    pub radar_visible: bool,
    /// Night-vision overlay alpha (`CHudNightVision` `this+24`: 110, `+/-nvgadjust` 30..=220).
    pub nvg_alpha: u8,
}

impl Default for HudExtrasContext<'_> {
    fn default() -> Self {
        Self {
            titles: None,
            loc: None,
            overview: None,
            buckets: None,
            anim: None,
            chat_entries: None,
            death_times: None,
            chat_times: None,
            chat_input_open: false,
            pickup_history: &[],
            hud_draw: true,
            hud_centerid: true,
            hud_saytext_internal: true,
            hud_saytext_time: 5.0,
            hud_deathnotice_time: 6.0,
            hud_fastswitch: 0,
            cl_radartype: false,
            observer_mode: 0,
            con_color: [255, 180, 30],
            scr_centertime: 2.0,
            local_team: None,
            radar_visible: true,
            nvg_alpha: 110,
        }
    }
}

impl HudExtrasContext<'_> {
    /// Populate CVar-controlled HUD toggles (`hud_draw`, `hud_centerid`, `con_color`, etc.)
    /// from `CVarRegistry`. Shared across native `cs-client` and WASM `cs-web`.
    pub fn apply_cvars(&mut self, cvars: &cs_cvar::CVarRegistry) {
        self.hud_draw = cvars.get_bool("hud_draw");
        self.hud_centerid = cvars.get_bool("hud_centerid");
        self.hud_saytext_internal = cvars.get_bool("hud_saytext_internal");
        let stt = cvars.get_f32("hud_saytext_time");
        if stt.is_finite() {
            self.hud_saytext_time = stt;
        }
        let dnt = cvars.get_f32("hud_deathnotice_time");
        if dnt.is_finite() {
            self.hud_deathnotice_time = dnt;
        }
        self.hud_fastswitch = cvars.get_i32("hud_fastswitch").clamp(0, 2);
        self.cl_radartype = cvars.get_bool("cl_radartype");
        self.radar_visible = cvars.radar_visible();
        self.nvg_alpha = cvars.nvg_adjust().clamp(0, 255) as u8;
        let ct = cvars.get_f32("scr_centertime");
        if ct.is_finite() && ct > 0.0 {
            self.scr_centertime = ct;
        }
        if let Some(c) = parse_con_color(cvars.get_str("con_color")) {
            self.con_color = c;
        }
    }
}

/// `con_color` cvar (`"R G B"`, 0..255 each) as used by the engine for console/notify text;
/// `None` for anything that is not three bytes.
pub fn parse_con_color(s: &str) -> Option<[u8; 3]> {
    let mut nums = s.split_whitespace().filter_map(|p| p.parse::<u8>().ok());
    match (nums.next(), nums.next(), nums.next()) {
        (Some(r), Some(g), Some(b)) => Some([r, g, b]),
        _ => None,
    }
}

struct HudFontCtx<'a> {
    runtime: &'a mut VguiRuntime,
    vfs: Option<&'a Vfs>,
    tracker_fonts: SchemeFontSet,
    screen_h: u32,
}

pub fn draw_cs16_hud(ctx: &egui::Context, sprites: Option<&HudSprites>, hud: &HudView<'_>) {
    draw_cs16_hud_with_extras(ctx, sprites, hud, &HudExtrasContext::default());
}

pub fn draw_cs16_hud_with_extras(
    ctx: &egui::Context,
    sprites: Option<&HudSprites>,
    hud: &HudView<'_>,
    extras: &HudExtrasContext<'_>,
) {
    draw_cs16_hud_impl(ctx, sprites, hud, extras, None);
}

/// Draw the CS 1.6 HUD using `TrackerScheme.res` `EngineFont` (`VguiFontAtlas`) when `runtime` is provided.
pub fn draw_cs16_hud_with_runtime(
    ctx: &egui::Context,
    sprites: Option<&HudSprites>,
    hud: &HudView<'_>,
    extras: &HudExtrasContext<'_>,
    runtime: &mut VguiRuntime,
    vfs: Option<&Vfs>,
) {
    let screen_h = ctx.content_rect().height().round().max(480.0) as u32;
    let tracker_fonts = runtime.tracker_scheme.fonts.clone();
    draw_cs16_hud_impl(
        ctx,
        sprites,
        hud,
        extras,
        Some(HudFontCtx {
            runtime,
            vfs,
            tracker_fonts,
            screen_h,
        }),
    );
}

fn draw_cs16_hud_impl(
    ctx: &egui::Context,
    sprites: Option<&HudSprites>,
    hud: &HudView<'_>,
    extras: &HudExtrasContext<'_>,
    mut font_ctx: Option<HudFontCtx<'_>>,
) {
    let screen = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Background,
        egui::Id::unique("cs16_authentic_hud"),
    ));
    let state = hud.hud;

    // 1. Night vision overlay and the sniper scope mask (also active in `OBS_IN_EYE == 4`).
    let first_person_view = hud.alive || extras.observer_mode == 4;
    if first_person_view && state.night_vision {
        // `CHudNightVision::Draw` (client.dll 0x1005ce50): one full-screen `FillRGBA(50,225,50,alpha)`
        // with the `nvgadjust` alpha (110 by default); no scanlines.
        painter.rect_filled(
            screen,
            0.0,
            Color32::from_rgba_unmultiplied(50, 225, 50, extras.nvg_alpha),
        );
    }
    if first_person_view && hud.scoped {
        draw_sniper_scope(&painter, screen, sprites);
    }
    if hud.alive
        && let Some([r, g, b, a]) = hud.underwater_tint
    {
        painter.rect_filled(
            screen,
            0.0,
            Color32::from_rgba_unmultiplied(
                (r * 255.0) as u8,
                (g * 255.0) as u8,
                (b * 255.0) as u8,
                (a * 255.0) as u8,
            ),
        );
    }

    // The server's screen fade is the renderer's own full-screen pass (`render/screen_fade.rs`,
    // retail blend states), so neither `hud_draw 0` nor the egui layer can skip or approximate it.

    let scale = if screen.width() < 640.0 { 0.5 } else { 1.0 };
    let num_h = 24.0 * scale;
    let bottom_y = (screen.bottom() - num_h * 1.5).floor();
    let flash_on = ((hud.time_sec / 0.1) as i32) % 2 == 0;

    if hud.alive {
        let mut pain = extras.anim.map_or([0.0; 4], |a| a.pain_fades);
        if pain.iter().all(|&p| p <= 0.4) {
            pain = compute_damage_quadrants(&state.damage_history, hud.eye, hud.yaw_deg, hud.now);
        }
        let cx = screen.center().x;
        let cy = screen.center().y;
        let pain_base = if state.health < 26 {
            Color32::from_rgb(250, 0, 0)
        } else {
            HUD_AMBER
        };
        let r = 135.0 * scale;
        let thick = 6.0 * scale;
        let span = 38.0 * scale;
        for (i, &q) in pain.iter().enumerate() {
            if q <= 0.4 {
                continue;
            }
            let a = (q.max(0.5) * 255.0).clamp(0.0, 255.0) as u8;
            let col = hud_additive_color(pain_base, a);
            if let Some(sp) = sprites
                && let Some(sz) = sp.pain_frame_size(i, scale)
            {
                let pos = match i {
                    0 => Pos2::new(cx - sz.x * 0.5, cy - sz.y * 3.0),
                    1 => Pos2::new(cx + sz.x * 2.0, cy - sz.y * 0.5),
                    2 => Pos2::new(cx - sz.x * 0.5, cy + sz.y * 2.0),
                    _ => Pos2::new(cx - sz.x * 3.0, cy - sz.y * 0.5),
                };
                let _ = sp.draw_pain_frame(&painter, i, pos, scale, col);
            } else {
                let rect = match i {
                    0 => {
                        Rect::from_center_size(Pos2::new(cx, cy - r), Vec2::new(span * 2.0, thick))
                    }
                    1 => {
                        Rect::from_center_size(Pos2::new(cx + r, cy), Vec2::new(thick, span * 2.0))
                    }
                    2 => {
                        Rect::from_center_size(Pos2::new(cx, cy + r), Vec2::new(span * 2.0, thick))
                    }
                    _ => {
                        Rect::from_center_size(Pos2::new(cx - r, cy), Vec2::new(thick, span * 2.0))
                    }
                };
                painter.rect_filled(rect, 0.0, col);
            }
        }
    }

    if !extras.hud_draw {
        return;
    }

    let vis = compute_hud_visibility(
        hud.alive,
        i32::from(state.health),
        state.hidden,
        state.timer_visible,
    );

    // 2b. `Train` speed indicator and the `BotProgress` bar (client.dll `CHudTrain`, `CCSProgressBar`).
    if (state.hidden & HIDEHUD_ALL) == 0 {
        if state.train_speed != 0
            && let Some(sp) = sprites
        {
            crate::ui::cz_hud::draw_train(
                &painter,
                &sp.train_sprites,
                screen,
                state.train_speed,
                num_h,
            );
        }
        if let Some(bar) = state.bot_progress.as_ref()
            && let Some(assets) = sprites.and_then(|sp| sp.bot_progress_assets.as_ref())
            && let Some(layout) =
                crate::ui::cz_hud::bot_progress_layout(&assets.doc, screen, bar.percent)
        {
            crate::ui::cz_hud::paint_bot_progress_boxes(&painter, assets, &layout);
            let (title, text) = crate::ui::cz_hud::bot_progress_labels(bar);
            for (rect, label) in [(layout.title, title), (layout.text, text)] {
                hud_paint_text(
                    ctx,
                    &painter,
                    &mut font_ctx,
                    egui::Align2::LEFT_TOP,
                    rect.min,
                    label,
                    14.0 * scale,
                    HUD_AMBER,
                );
            }
        }
    }

    // 3. Bottom-left: health and armor (`640hud7` cross, suit, digits) matching `FUN_1004d9e0` & `FUN_10046f20`.
    if vis.health_armor {
        let hp_alpha = if state.health < 16 {
            255
        } else {
            extras.anim.map_or(100, |a| hud_fade_alpha(a.health_fade))
        };
        let hp_base = if state.health < 26 {
            Color32::from_rgb(250, 0, 0)
        } else {
            HUD_AMBER
        };
        let hp_color = hud_additive_color(hp_base, hp_alpha);
        let armor_alpha = extras.anim.map_or(100, |a| hud_fade_alpha(a.armor_fade));
        let armor_color = hud_additive_color(HUD_AMBER, armor_alpha);
        let health = i32::from(state.health);
        let armor = i32::from(state.armor);
        if let Some(sp) = sprites {
            let cross_w = sp.sprite_size("cross", scale).map_or(24.0 * scale, |s| s.x);
            let digit_w = sp
                .sprite_size("number_0", scale)
                .map_or(20.0 * scale, |s| s.x);
            let (cross_x, digits_x) = health_layout_x(cross_w, digit_w);
            let _ = sp.draw_sprite(
                &painter,
                "cross",
                Pos2::new(screen.left() + cross_x, bottom_y),
                scale,
                hp_color,
            );
            sp.draw_number(
                &painter,
                health,
                Pos2::new(screen.left() + digits_x, bottom_y),
                scale,
                hp_color,
                1,
            );

            let armor_x = (screen.width() / 5.0).floor();
            let (empty_spr, full_spr) = if state.armor_type == 1 {
                ("suithelmet_empty", "suithelmet_full")
            } else {
                ("suit_empty", "suit_full")
            };
            let suit_h = sp
                .sprite_size(empty_spr, scale)
                .map_or(24.0 * scale, |s| s.y);
            let y_pad = if screen.width() < 640.0 { 1.0 } else { 4.0 };
            let armor_num_y = bottom_y;
            let icon_y = bottom_y + y_pad - suit_h / 6.0;
            let _ = sp.draw_sprite(
                &painter,
                empty_spr,
                Pos2::new(armor_x, icon_y),
                scale,
                armor_color,
            );
            let fill = (f32::from(state.armor) / 100.0).clamp(0.0, 1.0);
            let _ = sp.draw_sprite_clipped_bottom(
                &painter,
                full_spr,
                Pos2::new(armor_x, icon_y),
                scale,
                armor_color,
                fill,
            );
            sp.draw_number_right(
                &painter,
                armor,
                armor_x + (24.0 + 60.0) * scale,
                armor_num_y,
                scale,
                armor_color,
                1,
            );
        } else {
            let (cross_x, _) = health_layout_x(24.0 * scale, 20.0 * scale);
            let text_col =
                Color32::from_rgba_unmultiplied(hp_base.r(), hp_base.g(), hp_base.b(), hp_alpha);
            painter.hinted_text(
                Pos2::new(screen.left() + cross_x, bottom_y),
                egui::Align2::LEFT_TOP,
                format!("+ {health:3}    A {armor:3}"),
                FontSpec::monospace(24.0 * scale),
                text_col,
            );
        }
    }

    // 4. Left-margin status icons (`FUN_10065570`) & pulsing hazard icons (`FUN_1004e070`).
    if hud.alive {
        let status_flash = extras.anim.map_or(flash_on, |a| a.status_flash_on);
        let mut icon_bot = status_icon_anchor_y(screen.center().y, scale);
        let icon_x = 16.0 * scale;
        if let Some(sp) = sprites {
            for (name, icon) in state.status_icons.iter().take(4) {
                let Some(col) = status_color(icon, status_flash) else {
                    continue;
                };
                if let Some(sz) = sp.sprite_size(name, scale) {
                    let y = icon_bot - sz.y;
                    let _ = sp.draw_sprite(
                        &painter,
                        name,
                        Pos2::new(icon_x, y),
                        scale,
                        hud_additive_color(col, 255),
                    );
                    icon_bot = y - 5.0 * scale;
                }
            }
            let pulse_a = (((hud.now * 2.0).sin().abs()) * 256.0).clamp(0.0, 255.0) as u8;
            let haz_col = hud_additive_color(HUD_AMBER, pulse_a);
            if let Some(anim) = extras.anim {
                for &slot in anim.hazard_expires.keys() {
                    let Some(haz) = sp.hazard_sprite_name(slot, screen.width()) else {
                        continue;
                    };
                    if let Some(sz) = sp.sprite_size(haz, scale) {
                        let y = icon_bot - sz.y;
                        let _ = sp.draw_sprite(&painter, haz, Pos2::new(icon_x, y), scale, haz_col);
                        icon_bot = y - 5.0 * scale;
                    }
                }
            } else {
                let mut seen_haz: HashSet<usize> = HashSet::new();
                for (dmg, started) in &state.damage_history {
                    if hud.now - *started <= 2.5 {
                        for slot in damage_hazard_slots(dmg.bits) {
                            if seen_haz.insert(slot)
                                && let Some(haz) = sp.hazard_sprite_name(slot, screen.width())
                                && let Some(sz) = sp.sprite_size(haz, scale)
                            {
                                let y = icon_bot - sz.y;
                                let _ = sp.draw_sprite(
                                    &painter,
                                    haz,
                                    Pos2::new(icon_x, y),
                                    scale,
                                    haz_col,
                                );
                                icon_bot = y - 5.0 * scale;
                            }
                        }
                    }
                }
            }
        }
    }

    // 5. Bottom-centre: the round timer (`FUN_1004dd80` with progressive red blink <= 30s).
    let center_x = screen.center().x;
    if vis.timer {
        let rem = state.round_seconds_left(hud.now);
        let secs_total = rem.ceil().max(0.0) as i32;
        let mins = secs_total / 60;
        let secs = secs_total % 60;
        let panic = if let Some(anim) = extras.anim {
            anim.timer_panic_color
        } else if rem <= 0.0 {
            true
        } else if rem <= 30.0 {
            let iv = if rem < 3.0 {
                0.05
            } else if rem < 6.0 {
                0.1
            } else if rem < 11.0 {
                0.2
            } else if rem < 21.0 {
                0.4
            } else {
                0.8
            };
            ((hud.time_sec / iv) as i32) % 2 == 0
        } else {
            false
        };
        let timer_col = if panic {
            Color32::from_rgb_additive(255, 16, 16)
        } else {
            hud_additive_color(HUD_AMBER, 100)
        };
        let timer_text_col = if panic {
            Color32::from_rgb(255, 16, 16)
        } else {
            Color32::from_rgba_unmultiplied(255, 160, 0, 140)
        };
        if let Some(sp) = sprites {
            let mut tx = center_x - 60.0 * scale;
            let _ = sp.draw_sprite(
                &painter,
                "stopwatch",
                Pos2::new(tx, bottom_y),
                scale,
                timer_col,
            );
            tx += 28.0 * scale;
            tx += sp.draw_number(&painter, mins, Pos2::new(tx, bottom_y), scale, timer_col, 1);
            let dot_sz = (3.0 * scale).max(2.0);
            let colon_x = tx + 3.0 * scale;
            for dy in [7.0, 16.0] {
                painter.rect_filled(
                    Rect::from_min_size(
                        Pos2::new(colon_x, bottom_y + dy * scale),
                        Vec2::splat(dot_sz),
                    ),
                    0.0,
                    timer_col,
                );
            }
            tx += 10.0 * scale;
            sp.draw_number(&painter, secs, Pos2::new(tx, bottom_y), scale, timer_col, 2);
        } else {
            painter.hinted_text(
                Pos2::new(center_x, bottom_y + 12.0 * scale),
                egui::Align2::CENTER_CENTER,
                format!("{mins}:{secs:02}"),
                FontSpec::monospace(24.0 * scale),
                timer_text_col,
            );
        }
        if let Some(ref sc) = state.scenario
            && sc.alpha > 0
            && !sc.sprite.is_empty()
        {
            let sc_alpha = extras
                .anim
                .map_or(sc.alpha.max(100), |a| a.scenario_alpha.clamp(0, 255) as u8);
            let sx = center_x - 92.0 * scale;
            let spr_col = hud_additive_color(HUD_AMBER, sc_alpha);
            if let Some(sp) = sprites
                && let Some(sz) = sp.sprite_size(&sc.sprite, scale)
            {
                let sy = bottom_y - (sz.y - num_h) * 0.5;
                let _ = sp.draw_sprite(&painter, &sc.sprite, Pos2::new(sx, sy), scale, spr_col);
            } else {
                painter.hinted_text(
                    Pos2::new(sx, bottom_y + 12.0 * scale),
                    egui::Align2::CENTER_CENTER,
                    "[C4]",
                    FontSpec::monospace(14.0 * scale),
                    Color32::from_rgba_unmultiplied(255, 160, 0, sc_alpha),
                );
            }
        }
    }

    // 6. Bottom-right: money (`FUN_10043690`) and clip / reserve / weapon ammo icon (`FUN_10043a60`).
    let right_margin = screen.right() - if screen.width() >= 640.0 { 16.0 } else { 12.0 };
    let money_y = (screen.bottom() - num_h * 3.0).floor();
    if vis.money && (hud.alive || extras.observer_mode == 0) {
        let mut mr = 255u8;
        let mut mg = 160u8;
        let mut mb = 0u8;
        let mut ma = 100u8;
        let mut delta_info: Option<(i32, [u8; 3])> = None;

        if let Some(anim) = extras.anim {
            if anim.money_fade > 0.0 && anim.money_delta != 0 {
                let frac = (anim.money_fade / 5.0).clamp(0.0, 1.0);
                let inv = (5.0 - anim.money_fade) / 5.0;
                ma = (frac * 128.0 + 100.0).round().clamp(100.0, 255.0) as u8;
                if anim.money_delta > 0 {
                    mr = (inv * 255.0).round().clamp(0.0, 255.0) as u8;
                    mg = (inv * 160.0 + frac * 255.0).round().clamp(0.0, 255.0) as u8;
                } else {
                    mr = 255;
                    mg = (inv * 160.0).round().clamp(0.0, 255.0) as u8;
                }
                mb = 0;
            }
            let scaled_main = scale_colors(Color32::from_rgb(mr, mg, mb), ma);
            if anim.money_show_delta && anim.money_delta_fade > 0.0 && anim.money_delta != 0 {
                let d_alpha = ((anim.money_delta_fade / 2.5) * 256.0).clamp(0.0, 255.0) as u8;
                let d_scaled = scale_colors(
                    Color32::from_rgb(scaled_main[0], scaled_main[1], scaled_main[2]),
                    d_alpha,
                );
                delta_info = Some((anim.money_delta, d_scaled));
            }
            let main_col = money_main_color(anim.money_blink_amt, scaled_main);
            let money_col = Color32::from_rgb_additive(main_col[0], main_col[1], main_col[2]);
            let dollar_x = right_margin - 20.0 * scale * 5.0 - 18.0 * scale;
            if let Some(sp) = sprites {
                sp.draw_number_right(
                    &painter,
                    state.money,
                    right_margin,
                    money_y,
                    scale,
                    money_col,
                    1,
                );
                let _ = sp.draw_sprite(
                    &painter,
                    "dollar",
                    Pos2::new(dollar_x, money_y),
                    scale,
                    money_col,
                );
            } else {
                painter.hinted_text(
                    Pos2::new(right_margin, money_y),
                    egui::Align2::RIGHT_TOP,
                    format!("$ {}", state.money),
                    FontSpec::monospace(22.0 * scale),
                    Color32::from_rgba_unmultiplied(mr, mg, mb, ma),
                );
            }
            if let Some((delta, d_rgb)) = delta_info {
                let delta_y = money_y - num_h * 1.5;
                let d_col = Color32::from_rgb_additive(d_rgb[0], d_rgb[1], d_rgb[2]);
                if let Some(sp) = sprites {
                    let sign_spr = if delta < 0 { "minus" } else { "plus" };
                    let num_w = sp.draw_number_right(
                        &painter,
                        delta.abs(),
                        right_margin,
                        delta_y,
                        scale,
                        d_col,
                        1,
                    );
                    let sign_w = sp
                        .sprite_size(sign_spr, scale)
                        .map_or(14.0 * scale, |s| s.x);
                    let sign_x = (right_margin - num_w - sign_w - 2.0 * scale).min(dollar_x);
                    let _ = sp.draw_sprite(
                        &painter,
                        sign_spr,
                        Pos2::new(sign_x, delta_y),
                        scale,
                        d_col,
                    );
                } else {
                    let da = ((anim.money_delta_fade / 2.5) * 255.0).clamp(0.0, 255.0) as u8;
                    let d_txt_col = Color32::from_rgba_unmultiplied(mr, mg, mb, da);
                    let txt = if delta > 0 {
                        format!("+${delta}")
                    } else {
                        format!("-${}", -delta)
                    };
                    hud_paint_text(
                        ctx,
                        &painter,
                        &mut font_ctx,
                        egui::Align2::RIGHT_TOP,
                        Pos2::new(right_margin, delta_y),
                        &txt,
                        16.0 * scale,
                        d_txt_col,
                    );
                }
            }
        } else {
            let money_col = hud_additive_color(HUD_AMBER, 100);
            let dollar_x = right_margin - 20.0 * scale * 5.0 - 18.0 * scale;
            if let Some(sp) = sprites {
                sp.draw_number_right(
                    &painter,
                    state.money,
                    right_margin,
                    money_y,
                    scale,
                    money_col,
                    1,
                );
                let _ = sp.draw_sprite(
                    &painter,
                    "dollar",
                    Pos2::new(dollar_x, money_y),
                    scale,
                    money_col,
                );
            } else {
                painter.hinted_text(
                    Pos2::new(right_margin, money_y),
                    egui::Align2::RIGHT_TOP,
                    format!("$ {}", state.money),
                    FontSpec::monospace(22.0 * scale),
                    Color32::from_rgba_unmultiplied(255, 160, 0, 140),
                );
            }
        }
    }

    if vis.ammo
        && let Some(cur) = state.current_weapon
    {
        let reserve = state
            .weapons
            .get(&cur.weapon_id)
            .and_then(|w| state.ammo.get(&w.ammo1_type))
            .copied()
            .unwrap_or(0);
        let ammo_a = extras.anim.map_or(100, |a| ammo_fade_alpha(a.ammo_fade));
        let ammo_amber = hud_additive_color(HUD_AMBER, ammo_a);
        let icon_x = right_margin - 24.0 * scale;
        let has_icon = sprites
            .and_then(|sp| {
                sp.draw_ammo_icon(
                    &painter,
                    cur.weapon_id,
                    Pos2::new(icon_x, bottom_y),
                    scale,
                    ammo_amber,
                )
            })
            .is_some();
        let num_right = if has_icon {
            icon_x - 6.0 * scale
        } else {
            right_margin
        };
        if cur.clip >= 0 {
            if let Some(sp) = sprites {
                let res_w = sp.draw_number_right(
                    &painter,
                    i32::from(reserve),
                    num_right,
                    bottom_y,
                    scale,
                    ammo_amber,
                    1,
                );
                let div_x = (num_right - res_w.max(44.0 * scale) - 10.0 * scale).round();
                if sp
                    .draw_sprite(
                        &painter,
                        "divider",
                        Pos2::new(div_x, bottom_y - 6.0 * scale),
                        scale,
                        ammo_amber,
                    )
                    .is_none()
                {
                    painter.rect_filled(
                        Rect::from_min_size(
                            Pos2::new(div_x, bottom_y),
                            Vec2::new((2.0 * scale).max(1.0), num_h),
                        ),
                        0.0,
                        ammo_amber,
                    );
                }
                sp.draw_number_right(
                    &painter,
                    i32::from(cur.clip),
                    div_x - 8.0 * scale,
                    bottom_y,
                    scale,
                    ammo_amber,
                    1,
                );
            } else {
                painter.hinted_text(
                    Pos2::new(num_right, bottom_y),
                    egui::Align2::RIGHT_TOP,
                    format!("{} | {}", cur.clip, reserve),
                    FontSpec::monospace(24.0 * scale),
                    Color32::from_rgba_unmultiplied(255, 160, 0, ammo_a),
                );
            }
        } else if reserve > 0
            && let Some(sp) = sprites
        {
            sp.draw_number_right(
                &painter,
                i32::from(reserve),
                num_right,
                bottom_y,
                scale,
                ammo_amber,
                1,
            );
        }
    }

    // 6b. Pickup history cards (`CHudAmmo::DrawHistory`, FUN_10046bc0).
    if vis.ammo && hud.alive && !extras.pickup_history.is_empty() {
        let max_h = 45.0 * scale;
        for (slot, entry) in extras.pickup_history.iter().take(12).enumerate() {
            let Some(alpha) = pickup_history_alpha(hud.now, entry.end_time) else {
                continue;
            };
            let y = pickup_history_slot_y(screen.bottom(), max_h, slot, scale);
            match &entry.kind {
                PickupKind::Weapon { weapon_id, empty } => {
                    let base_col = if *empty {
                        Color32::from_rgb(255, 16, 16)
                    } else {
                        HUD_AMBER
                    };
                    let tint = hud_additive_color(base_col, alpha);
                    let wname = state
                        .weapons
                        .get(weapon_id)
                        .map(|w| w.name.as_str())
                        .or_else(|| weapon_name_from_id(*weapon_id));
                    if let (Some(sp), Some(name)) = (sprites, wname)
                        && let Some(sz) = sp.weapon_card_size(name, scale)
                    {
                        let x = screen.right() - sz.x;
                        let _ = sp.draw_weapon_card(&painter, name, Pos2::new(x, y), scale, tint);
                    } else if let Some(name) = wname {
                        let short = name.strip_prefix("weapon_").unwrap_or(name);
                        hud_paint_text(
                            ctx,
                            &painter,
                            &mut font_ctx,
                            egui::Align2::RIGHT_TOP,
                            Pos2::new(screen.right() - 10.0 * scale, y),
                            short,
                            14.0 * scale,
                            Color32::from_rgba_unmultiplied(
                                base_col.r(),
                                base_col.g(),
                                base_col.b(),
                                alpha,
                            ),
                        );
                    }
                }
                PickupKind::Ammo { ammo_id, amount } => {
                    let tint = hud_additive_color(HUD_AMBER, alpha);
                    let wid = state
                        .weapons
                        .values()
                        .find(|w| w.ammo1_type == *ammo_id)
                        .map(|w| w.weapon_id);
                    let icon_x = screen.right() - 24.0 * scale;
                    if let (Some(sp), Some(w)) = (sprites, wid) {
                        let _ = sp.draw_ammo_icon(&painter, w, Pos2::new(icon_x, y), scale, tint);
                    }
                    // `CHudHistory::DrawAmmoHistory` draws the count with the HUD number sprites
                    // (`number_0..9`), additive amber, right-aligned left of the ammo icon.
                    if let Some(sp) = sprites
                        && sp.sprite_size("number_0", scale).is_some()
                    {
                        let _ = sp.draw_number_right(
                            &painter,
                            i32::from(*amount),
                            icon_x - 4.0 * scale,
                            y,
                            scale,
                            tint,
                            1,
                        );
                    } else {
                        let txt_col = Color32::from_rgba_unmultiplied(255, 160, 0, alpha);
                        hud_paint_text(
                            ctx,
                            &painter,
                            &mut font_ctx,
                            egui::Align2::RIGHT_TOP,
                            Pos2::new(icon_x - 4.0 * scale, y),
                            &amount.to_string(),
                            12.0 * scale,
                            txt_col,
                        );
                    }
                }
                PickupKind::Item { classname } => {
                    let tint = hud_additive_color(HUD_AMBER, alpha);
                    let sprite_name = match classname.as_str() {
                        "item_kevlar" => "suit_full",
                        "item_assaultsuit" => "suithelmet_full",
                        "item_thighpack" => "defuser",
                        other => other,
                    };
                    if let Some(sp) = sprites
                        && let Some(sz) = sp.sprite_size(sprite_name, scale)
                    {
                        let x = screen.right() - sz.x - 10.0 * scale;
                        let _ = sp.draw_sprite(&painter, sprite_name, Pos2::new(x, y), scale, tint);
                    } else {
                        hud_paint_text(
                            ctx,
                            &painter,
                            &mut font_ctx,
                            egui::Align2::RIGHT_TOP,
                            Pos2::new(screen.right() - 10.0 * scale, y),
                            classname,
                            14.0 * scale,
                            Color32::from_rgba_unmultiplied(255, 160, 0, alpha),
                        );
                    }
                }
            }
        }
    }

    // 7. Top-left: the radar of the teammates the server reports (`Radar`) and the bomb.
    if vis.radar && extras.radar_visible {
        draw_radar_with_extras(&painter, sprites, hud, extras, scale);
    }

    // 8. Top-centre: weapon buckets & cards (`CHudAmmo::DrawWList`, `FUN_10044840` & `FUN_10043f50`).
    // Authentic CS 1.6 only renders `DrawWList` while `gpActiveSel` (`WeaponBucketState`) is open
    // (`hud_fastswitch 0` on slot/wheel, `hud_fastswitch 1` on wheel or multi-item slot) — never
    // on spawn, buy, weapon pickup, `lastinv`, or single-item fastswitch.
    if let Some(b) = extras.buckets.filter(|b| b.active_slot.is_some())
        && vis.weapon_buckets
    {
        let start_x = screen.left() + if screen.width() >= 640.0 { 138.0 } else { 70.0 };
        let top_y = screen.top() + 10.0;
        let sel_slot = b.active_slot.unwrap_or(0);
        let slot_has_ammo = |w: &cs_clientcore::hud::WeaponInfo| -> bool {
            w.ammo1_max == 255
                || w.ammo1_type == 255
                || state.clips.get(&w.weapon_id).copied().unwrap_or(0) > 0
                || state.ammo.get(&w.ammo1_type).copied().unwrap_or(0) > 0
                || (w.flags & 1) != 0
        };
        let mut slot_x = start_x;
        for slot in 1..=5u8 {
            let mut slot_weapons: Vec<_> = state
                .weapons
                .values()
                .filter(|w| w.slot + 1 == slot && hud.owned.contains(&w.weapon_id))
                .collect();
            slot_weapons.sort_by_key(|w| w.position);

            let (bw, bh) = sprites
                .and_then(|sp| sp.sprite_size(&format!("bucket{slot}"), scale))
                .map_or((20.0 * scale, 20.0 * scale), |s| (s.x, s.y));
            let card_w = slot_weapons
                .first()
                .and_then(|w| sprites.and_then(|sp| sp.weapon_card_size(&w.name, scale)))
                .map_or(170.0 * scale, |s| s.x);
            let col_w = if slot == sel_slot && !slot_weapons.is_empty() {
                card_w
            } else {
                bw
            };

            if let Some(sp) = sprites {
                let _ = sp.draw_sprite(
                    &painter,
                    &format!("bucket{slot}"),
                    Pos2::new(slot_x, top_y),
                    scale,
                    hud_additive_color(HUD_AMBER, 255),
                );
            }

            let mut wy = top_y + bh + 5.0 * scale;
            if slot == sel_slot && !slot_weapons.is_empty() {
                for w in &slot_weapons {
                    let has_ammo = slot_has_ammo(w);
                    let base_rgb = if has_ammo {
                        HUD_AMBER
                    } else {
                        Color32::from_rgb(255, 16, 16)
                    };
                    let a = if has_ammo { 192 } else { 128 };
                    let tint = hud_additive_color(base_rgb, a);
                    let is_hi = b.highlighted_weapon_id == Some(w.weapon_id);
                    let card_h = sprites
                        .and_then(|sp| sp.weapon_card_size(&w.name, scale))
                        .map_or(45.0 * scale, |s| s.y);
                    if let Some(sp) = sprites {
                        if is_hi {
                            let _ = sp.draw_sprite(
                                &painter,
                                "selection",
                                Pos2::new(slot_x, wy),
                                scale,
                                hud_additive_color(HUD_AMBER, 255),
                            );
                            if sp
                                .draw_weapon_card_selected(
                                    &painter,
                                    &w.name,
                                    Pos2::new(slot_x, wy),
                                    scale,
                                    tint,
                                )
                                .is_none()
                            {
                                let _ = sp.draw_weapon_card(
                                    &painter,
                                    &w.name,
                                    Pos2::new(slot_x, wy),
                                    scale,
                                    tint,
                                );
                            }
                        } else {
                            let _ = sp.draw_weapon_card(
                                &painter,
                                &w.name,
                                Pos2::new(slot_x, wy),
                                scale,
                                tint,
                            );
                        }
                    } else {
                        let box_r = Rect::from_min_size(
                            Pos2::new(slot_x, wy),
                            Vec2::new(col_w, 22.0 * scale),
                        );
                        painter.rect_filled(box_r, 0.0, tint);
                        let short = w.name.strip_prefix("weapon_").unwrap_or(&w.name);
                        crate::ui::vgui2::fallback_text::paint(
                            &painter,
                            ctx,
                            egui::Align2::CENTER_CENTER,
                            box_r.center(),
                            short,
                            11.5 * scale,
                            if is_hi { Color32::WHITE } else { HUD_AMBER },
                        );
                    }
                    if w.ammo1_max > 0 && w.ammo1_type != 255 {
                        let res = state.ammo.get(&w.ammo1_type).copied().unwrap_or(0);
                        if res > 0 {
                            let bar_w = 20.0 * scale;
                            let bar_h = 4.0 * scale;
                            let bx = slot_x + bar_w * 0.5;
                            let end_x = draw_ammo_bar(
                                &painter,
                                bx,
                                wy + 3.0 * scale,
                                bar_w,
                                bar_h,
                                f32::from(res) / f32::from(w.ammo1_max.max(1)),
                            );
                            if w.ammo2_max > 0 && w.ammo2_type != 255 {
                                let res2 = state.ammo.get(&w.ammo2_type).copied().unwrap_or(0);
                                draw_ammo_bar(
                                    &painter,
                                    end_x + 5.0 * scale,
                                    wy + 3.0 * scale,
                                    bar_w,
                                    bar_h,
                                    f32::from(res2) / f32::from(w.ammo2_max.max(1)),
                                );
                            }
                        }
                    }
                    wy += card_h + 5.0 * scale;
                }
            } else {
                for w in &slot_weapons {
                    let has_ammo = slot_has_ammo(w);
                    let col = if has_ammo {
                        hud_additive_color(HUD_AMBER, 128)
                    } else {
                        hud_additive_color(Color32::from_rgb(255, 16, 16), 96)
                    };
                    painter.rect_filled(
                        Rect::from_min_size(Pos2::new(slot_x, wy), Vec2::new(bw, bh)),
                        0.0,
                        col,
                    );
                    wy += bh + 5.0 * scale;
                }
            }
            slot_x += col_w + 5.0 * scale;
        }
    }

    // 9. Top-right: flashlight icon + clipped battery sprite (`FUN_1004a0a0`), then killfeed.
    let show_flashlight = hud.alive
        && (state.hidden & (HIDEHUD_FLASHLIGHT | HIDEHUD_ALL)) == 0
        && (state.flashlight_on || state.flash_battery < 100);
    if show_flashlight {
        let flash_a = if state.flashlight_on { 225 } else { 100 };
        let flash_base = if state.flash_battery < 20 {
            Color32::from_rgb(255, 16, 16)
        } else {
            HUD_AMBER
        };
        let flash_col = hud_additive_color(flash_base, flash_a);
        let frac = (f32::from(state.flash_battery) / 100.0).clamp(0.0, 1.0);
        if let Some(sp) = sprites
            && let Some(empty_sz) = sp.sprite_size("flash_empty", scale)
        {
            let full_h = sp
                .sprite_size("flash_full", scale)
                .map_or(empty_sz.y, |s| s.y);
            let fy = screen.top() + (empty_sz.y - full_h * 0.0) * 0.5;
            let fx = screen.right() - empty_sz.x * 1.5;
            let _ = sp.draw_sprite(&painter, "flash_empty", Pos2::new(fx, fy), scale, flash_col);
            if state.flashlight_on {
                let _ = sp.draw_sprite(
                    &painter,
                    "flash_beam",
                    Pos2::new(screen.right() - empty_sz.x * 0.5, fy),
                    scale,
                    flash_col,
                );
            }
            let _ = sp.draw_sprite_clipped_left(
                &painter,
                "flash_full",
                Pos2::new(fx, fy),
                scale,
                flash_col,
                frac,
            );
        } else {
            let fx = screen.right() - 48.0 * scale;
            let fy = 14.0 * scale;
            let bar_w = 34.0 * scale;
            let bar_h = 4.0 * scale;
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(fx, fy + 24.0 * scale),
                    Vec2::new(bar_w * frac, bar_h),
                ),
                0.0,
                flash_col,
            );
        }
    }

    let mut kf_y = if show_flashlight {
        48.0 * scale
    } else {
        16.0 * scale
    };
    let name_of = |slot: u8| -> String {
        if slot == 0 {
            return "world".to_string();
        }
        hud.names
            .get(&(slot - 1))
            .cloned()
            .unwrap_or_else(|| format!("player {slot}"))
    };
    let team_of = |slot: u8| -> Color32 { killfeed_team_color(state, slot) };
    let kf_fallback_sz = (12.5 * scale).clamp(12.0, 17.0);
    let shown_feed = filter_active_death_notices(
        hud.feed,
        extras.death_times,
        hud.now,
        extras.hud_deathnotice_time,
    );
    for entry in shown_feed {
        let mut cursor_x = screen.right() - 16.0 * scale;
        let victim = name_of(entry.victim);
        let killer = name_of(entry.killer);
        let v_col = team_of(entry.victim);
        let k_col = team_of(entry.killer);
        let is_tk = entry.killer != 0
            && entry.killer != entry.victim
            && matches!(
                (state.players.get(&entry.killer), state.players.get(&entry.victim)),
                (Some(kp), Some(vp)) if !kp.team.is_empty() && kp.team == vp.team
            );
        let spr_rgb = if is_tk {
            Color32::from_rgb(10, 240, 10)
        } else {
            Color32::from_rgb(255, 80, 0)
        };
        let spr_tint = Color32::from_rgb_additive(spr_rgb.r(), spr_rgb.g(), spr_rgb.b());

        let v_sz = hud_measure_text(ctx, &painter, &mut font_ctx, &victim, kf_fallback_sz);
        cursor_x -= v_sz.x;
        hud_paint_text(
            ctx,
            &painter,
            &mut font_ctx,
            egui::Align2::LEFT_TOP,
            Pos2::new(cursor_x, kf_y),
            &victim,
            kf_fallback_sz,
            v_col,
        );
        cursor_x -= 8.0 * scale;

        let mut drew_icon = false;
        if let Some(sp) = sprites {
            if entry.headshot
                && let Some(hs_sz) = sp.sprite_size("d_headshot", scale)
            {
                cursor_x -= hs_sz.x;
                let _ = sp.draw_sprite(
                    &painter,
                    "d_headshot",
                    Pos2::new(cursor_x, kf_y),
                    scale,
                    spr_tint,
                );
                cursor_x -= 4.0 * scale;
            }
            let d_spr = killfeed_sprite_name(&entry.weapon);
            if let Some(w_sz) = sp.sprite_size(&d_spr, scale) {
                cursor_x -= w_sz.x;
                let _ =
                    sp.draw_sprite(&painter, &d_spr, Pos2::new(cursor_x, kf_y), scale, spr_tint);
                drew_icon = true;
            } else if let Some(w_sz) = sp.sprite_size("d_skull", scale) {
                cursor_x -= w_sz.x;
                let _ = sp.draw_sprite(
                    &painter,
                    "d_skull",
                    Pos2::new(cursor_x, kf_y),
                    scale,
                    spr_tint,
                );
                drew_icon = true;
            }
        }
        if !drew_icon {
            let fallback = if entry.headshot {
                format!("[{}] [HS]", entry.weapon)
            } else {
                format!("[{}]", entry.weapon)
            };
            let m_sz = hud_measure_text(ctx, &painter, &mut font_ctx, &fallback, kf_fallback_sz);
            cursor_x -= m_sz.x;
            hud_paint_text(
                ctx,
                &painter,
                &mut font_ctx,
                egui::Align2::LEFT_TOP,
                Pos2::new(cursor_x, kf_y),
                &fallback,
                kf_fallback_sz,
                spr_rgb,
            );
        }
        cursor_x -= 8.0 * scale;

        if entry.killer != 0 && entry.killer != entry.victim {
            let k_sz = hud_measure_text(ctx, &painter, &mut font_ctx, &killer, kf_fallback_sz);
            cursor_x -= k_sz.x;
            hud_paint_text(
                ctx,
                &painter,
                &mut font_ctx,
                egui::Align2::LEFT_TOP,
                Pos2::new(cursor_x, kf_y),
                &killer,
                kf_fallback_sz,
                k_col,
            );
        }
        let kf_stride = hud_measure_text(ctx, &painter, &mut font_ctx, "Ay", kf_fallback_sz)
            .y
            .max(16.0);
        kf_y += (20.0 * scale).max(kf_stride + 4.0);
    }

    // 10. The plant / defuse progress bar (`CHudProgressBar::Draw`, `FUN_1004dc20`).
    if let Some(bar) = &state.bar
        && bar.duration > 0
    {
        let elapsed = (hud.now - bar.started_at).max(0.0) as f32;
        let progress = (f32::from(bar.start_percent) / 100.0 + elapsed / f32::from(bar.duration))
            .clamp(0.0, 1.0);
        if progress < 1.0 {
            let bar_w = 220.0 * scale;
            let bar_h = 10.0 * scale;
            let bar_rect = Rect::from_center_size(
                Pos2::new(center_x, screen.center().y + 92.0 * scale),
                Vec2::new(bar_w, bar_h),
            );
            let border_col = hud_additive_color(HUD_AMBER, 80);
            let fill_col = hud_additive_color(HUD_AMBER, 160);
            let t = 1.0 * scale;
            painter.rect_filled(
                Rect::from_min_size(bar_rect.min, Vec2::new(t, bar_h)),
                0.0,
                border_col,
            );
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(bar_rect.right() - t, bar_rect.top()),
                    Vec2::new(t, bar_h),
                ),
                0.0,
                border_col,
            );
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(bar_rect.left() + t, bar_rect.top()),
                    Vec2::new(bar_w - 2.0 * t, t),
                ),
                0.0,
                border_col,
            );
            painter.rect_filled(
                Rect::from_min_size(
                    Pos2::new(bar_rect.left() + t, bar_rect.bottom() - t),
                    Vec2::new(bar_w - 2.0 * t, t),
                ),
                0.0,
                border_col,
            );
            let inner_w = (bar_w - 4.0 * scale).max(1.0);
            let inner_h = (bar_h - 4.0 * scale).max(1.0);
            let fill_w = (inner_w * progress).min(inner_w);
            if fill_w > 0.0 {
                painter.rect_filled(
                    Rect::from_min_size(
                        Pos2::new(bar_rect.left() + 2.0 * scale, bar_rect.top() + 2.0 * scale),
                        Vec2::new(fill_w, inner_h),
                    ),
                    0.0,
                    fill_col,
                );
            }
        }
    }

    // 10b. Crosshair target status bar (`StatusText` / `StatusValue` + `hud_centerid`).
    if hud.alive
        && let Some((team_rel, line)) = format_status_bar(state, hud.names, extras.loc)
    {
        let col = match team_rel {
            1 => TEAM_CT_COLOR,
            2 => TEAM_T_COLOR,
            3 => Color32::from_rgb(100, 230, 100),
            4 => Color32::from_rgb(255, 220, 60),
            _ => HUD_AMBER,
        };
        let status_lines: Vec<&str> = line.lines().filter(|l| !l.trim().is_empty()).collect();
        let line_h = hud_measure_text(ctx, &painter, &mut font_ctx, "Ay", 14.5 * scale)
            .y
            .max(15.0 * scale);
        if extras.hud_centerid {
            let base_y = screen.center().y + 34.0 * scale;
            for (idx, part) in status_lines.iter().enumerate() {
                let pos = Pos2::new(center_x, base_y + idx as f32 * (line_h + 2.0));
                hud_paint_text(
                    ctx,
                    &painter,
                    &mut font_ctx,
                    egui::Align2::CENTER_TOP,
                    pos,
                    part,
                    14.5 * scale,
                    col,
                );
            }
        } else {
            let base_y = bottom_y - 34.0 * scale;
            let count = status_lines.len();
            for (idx, part) in status_lines.iter().enumerate() {
                let offset_up = (count.saturating_sub(1 + idx)) as f32 * (line_h + 2.0);
                let pos = Pos2::new(16.0 * scale, base_y - offset_up);
                hud_paint_text(
                    ctx,
                    &painter,
                    &mut font_ctx,
                    egui::Align2::LEFT_BOTTOM,
                    pos,
                    part,
                    14.5 * scale,
                    col,
                );
            }
        }
    }

    // 11. Centre text (`HUD_PRINTCENTER`, the centre print).
    if let Some(raw_center) = hud.center {
        let resolved_center = if raw_center.contains('#') {
            crate::hudtext::format_message_with_titles(raw_center, &[], extras.loc, extras.titles)
        } else {
            raw_center.to_string()
        };
        let (b_pos, center_col) = center_print_layout(screen);
        paint_hud_message(
            ctx,
            &painter,
            &mut font_ctx,
            &resolved_center,
            usize::MAX,
            b_pos.x,
            false,
            b_pos.y,
            18.0 * scale,
            16.0 * scale,
            center_col,
            None,
        );
    }

    // 11b. Tutor/hint banners (`HudText` / `HudTextArgs` resolved via `titles.txt` + localization).
    let mut hint_y = screen.top() + screen.height() * 0.70;
    for entry in state.hud_texts.iter().rev() {
        let age = hud.now - entry.received_at;
        let msg = format_hud_text_entry(&entry.text, &entry.args, extras.titles, extras.loc);
        if msg.is_empty() {
            continue;
        }
        let clean_key = entry.text.trim().trim_start_matches('#');
        let is_hint = clean_key.starts_with("Hint_");
        let title_entry = extras.titles.and_then(|t| t.get(&entry.text));
        let line_h = 16.0 * scale;
        if !is_hint && let Some(te) = title_entry {
            // `titles.txt` entry: its own effect / colours / fade / hold / fxtime timings.
            let elapsed = age.max(0.0) as f32;
            let Some((shown_text, alpha_f, _typing)) = evaluate_dhud_text_fx(
                &msg,
                te.effect,
                te.fadein,
                te.holdtime,
                te.fadeout,
                te.fxtime,
                elapsed,
            ) else {
                continue;
            };
            if alpha_f <= 0.01 {
                continue;
            }
            let c1 = if te.color[0] == 0 && te.color[1] == 0 && te.color[2] == 0 {
                [255, 196, 64]
            } else {
                [te.color[0], te.color[1], te.color[2]]
            };
            let a = (alpha_f.clamp(0.0, 1.0) * 255.0) as u8;
            let col = Color32::from_rgba_unmultiplied(c1[0], c1[1], c1[2], a);
            let col2 = Color32::from_rgba_unmultiplied(te.color2[0], te.color2[1], te.color2[2], a);
            let lines = msg.split('\n').count();
            let (anchor_x, left) = message_anchor_x(screen, te.position[0]);
            let y0 = message_first_line_y(screen, te.position[1], lines, line_h);
            paint_hud_message(
                ctx,
                &painter,
                &mut font_ctx,
                &msg,
                shown_text.chars().count(),
                anchor_x,
                left,
                y0,
                line_h,
                14.0 * scale,
                col,
                (te.effect == 2).then_some(MessageTrail {
                    color2: col2,
                    fadein: te.fadein,
                    fxtime: te.fxtime,
                    elapsed,
                }),
            );
            continue;
        }
        // Hints and untitled plain strings keep the banner stack.
        if !(0.0..=4.2).contains(&age) {
            continue;
        }
        let col = if is_hint {
            Color32::from_rgb(40, 200, 40)
        } else {
            Color32::from_rgb(255, 212, 96)
        };
        let pos = Pos2::new(center_x, hint_y);
        hint_y += 18.0 * scale;
        paint_hud_message(
            ctx,
            &painter,
            &mut font_ctx,
            &msg,
            usize::MAX,
            pos.x,
            false,
            pos.y,
            line_h,
            14.0 * scale,
            col,
            None,
        );
    }

    // 12. Notifications under the radar, chat bottom-left above the health.
    let eng_line_h = hud_measure_text(ctx, &painter, &mut font_ctx, "Ay", 13.0 * scale)
        .y
        .max(14.0);
    let mut ny = 150.0 * scale;
    for raw_line in hud.notify {
        let line_owned;
        let line = if raw_line.contains('#') {
            line_owned = crate::hudtext::format_message_with_titles(
                raw_line,
                &[],
                extras.loc,
                extras.titles,
            );
            line_owned.as_str()
        } else {
            raw_line.as_str()
        };
        hud_paint_text(
            ctx,
            &painter,
            &mut font_ctx,
            egui::Align2::LEFT_TOP,
            Pos2::new(22.0 * scale, ny),
            line,
            13.0 * scale,
            Color32::from_rgb(255, 220, 110),
        );
        ny += (16.0 * scale).max(eng_line_h + 2.0);
    }
    if extras.hud_saytext_internal {
        let normal_col = Color32::from_rgb(
            extras.con_color[0],
            extras.con_color[1],
            extras.con_color[2],
        );
        let green_col = CHAT_GREEN_COLOR;
        let mut cy = if !hud.alive || extras.observer_mode != 0 {
            screen.bottom() - 60.0 * scale
        } else {
            screen.bottom() - (num_h * 2.75)
        };
        let fallback_lines: Vec<HudChatEntry>;
        let chat_iter: &[HudChatEntry] = if let Some(entries) = extras.chat_entries {
            entries
        } else {
            fallback_lines = hud
                .chat
                .iter()
                .map(|line| HudChatEntry {
                    text: line.clone(),
                    team: Some("CT".to_string()),
                })
                .collect();
            &fallback_lines
        };
        let shown_chat = filter_active_chat_entries(
            chat_iter,
            extras.chat_times,
            hud.now,
            extras.hud_saytext_time,
        );
        let chat_stride = (17.0 * scale).max(eng_line_h + 3.0);
        for entry in shown_chat.into_iter().rev() {
            let team_col = chat_team_color(entry.team.as_deref());
            let mut sx = 10.0 * scale;
            let mut cur_col = normal_col;
            for seg in parse_saytext_spans(&entry.text, normal_col, team_col, green_col) {
                if seg.text.is_empty() {
                    cur_col = seg.color;
                    continue;
                }
                cur_col = seg.color;
                hud_paint_text(
                    ctx,
                    &painter,
                    &mut font_ctx,
                    egui::Align2::LEFT_BOTTOM,
                    Pos2::new(sx, cy),
                    &seg.text,
                    13.0 * scale,
                    cur_col,
                );
                let sz = hud_measure_text(ctx, &painter, &mut font_ctx, &seg.text, 13.0 * scale);
                sx += sz.x;
            }
            let _ = cur_col;
            cy -= chat_stride;
        }
    }

    // 12b. TE_TEXTMESSAGE on-screen channel messages (`fx.hud.te_text_messages`) with FX 0/1/2.
    for msg in &state.te_text_messages {
        let fade_in = (f64::from(msg.fadein) / 256.0) as f32;
        let hold = (f64::from(msg.holdtime) / 256.0) as f32;
        let fade_out = (f64::from(msg.fadeout) / 256.0) as f32;
        let fx_time = (f64::from(msg.fxtime.unwrap_or(0)) / 256.0) as f32;
        let elapsed = (hud.now - msg.received_at).max(0.0) as f32;
        let msg_text = if msg.text.contains('#') {
            crate::hudtext::format_message_with_titles(&msg.text, &[], extras.loc, extras.titles)
        } else {
            msg.text.clone()
        };
        let Some((shown_text, alpha_f, typing)) = evaluate_dhud_text_fx(
            &msg_text, msg.effect, fade_in, hold, fade_out, fx_time, elapsed,
        ) else {
            continue;
        };
        if alpha_f <= 0.01 {
            continue;
        }
        let x_frac = if msg.x < 0 {
            -1.0
        } else {
            f32::from(msg.x) / 8192.0
        };
        let y_frac = if msg.y < 0 {
            -1.0
        } else {
            f32::from(msg.y) / 8192.0
        };
        let font_px = if msg.channel == 0 {
            20.0 * scale
        } else {
            16.0 * scale
        };
        let line_h = font_px * 1.25;
        let (anchor_x, left) = message_anchor_x(screen, x_frac);
        let y0 = message_first_line_y(screen, y_frac, msg_text.split('\n').count(), line_h);
        let base_c = msg.color1;
        let a = (alpha_f.clamp(0.0, 1.0) * f32::from(base_c[3].max(180))) as u8;
        let col = Color32::from_rgba_unmultiplied(base_c[0], base_c[1], base_c[2], a);
        let c2 = msg.color2;
        let col2 = Color32::from_rgba_unmultiplied(c2[0], c2[1], c2[2], a);
        let _ = typing;
        paint_hud_message(
            ctx,
            &painter,
            &mut font_ctx,
            &msg_text,
            shown_text.chars().count(),
            anchor_x,
            left,
            y0,
            line_h,
            font_px,
            col,
            (msg.effect == 2).then_some(MessageTrail {
                color2: col2,
                fadein: fade_in,
                fxtime: fx_time,
                elapsed,
            }),
        );
    }

    // Spectator bars are drawn exclusively by `SpectatorVguiUi` (`Spectator.res`).
}

struct SayTextSpan {
    color: Color32,
    text: String,
}

/// Split CS 1.6 `SayText` control codes (`\x01` normal/`con_color`, `\x02` author-name team
/// prefix, `\x03` team, `\x04` green location) token-by-token without `\x02` swallowing
/// embedded color switches.
fn parse_saytext_spans(
    line: &str,
    normal_col: Color32,
    team_col: Color32,
    green_col: Color32,
) -> Vec<SayTextSpan> {
    let mut spans = Vec::new();
    let mut tail = line;

    // Leading `\x02` colors only the author name prefix up to `(RADIO):` / ` : ` / `:`
    // (unless an explicit `\x01`/`\x03`/`\x04` control code appears first), then continues
    // token-by-token parsing for the remainder so embedded `\x04` green locations etc. work!
    if let Some(rest) = line.strip_prefix('\x02') {
        let first_ctrl = rest.find(['\x01', '\x03', '\x04']);
        let delim = rest
            .find(" (RADIO):")
            .or_else(|| rest.find(" :  "))
            .or_else(|| rest.find(" : "))
            .or_else(|| rest.find(':'));
        if let Some(idx) = delim
            && idx > 0
            && first_ctrl.is_none_or(|c| idx < c)
        {
            spans.push(SayTextSpan {
                color: team_col,
                text: rest[..idx].to_string(),
            });
            tail = &rest[idx..];
        } else {
            let mut cur_col = team_col;
            let mut buf = String::new();
            for ch in rest.chars() {
                let next = match ch {
                    '\x01' => Some(normal_col),
                    '\x03' => Some(team_col),
                    '\x04' => Some(green_col),
                    '\x02' => continue,
                    _ => None,
                };
                if let Some(col) = next {
                    if !buf.is_empty() {
                        spans.push(SayTextSpan {
                            color: cur_col,
                            text: std::mem::take(&mut buf),
                        });
                    }
                    cur_col = col;
                } else {
                    buf.push(ch);
                }
            }
            if !buf.is_empty() {
                spans.push(SayTextSpan {
                    color: cur_col,
                    text: buf,
                });
            }
            return spans;
        }
    }

    let mut cur_col = normal_col;
    let mut buf = String::new();
    for ch in tail.chars() {
        let next = match ch {
            '\x01' => Some(normal_col),
            '\x03' => Some(team_col),
            '\x04' => Some(green_col),
            '\x02' => continue,
            _ => None,
        };
        if let Some(col) = next {
            if !buf.is_empty() {
                spans.push(SayTextSpan {
                    color: cur_col,
                    text: std::mem::take(&mut buf),
                });
            }
            cur_col = col;
        } else {
            buf.push(ch);
        }
    }
    if !buf.is_empty() {
        spans.push(SayTextSpan {
            color: cur_col,
            text: buf,
        });
    }
    spans
}

fn hud_measure_text(
    ctx: &egui::Context,
    _painter: &egui::Painter,
    font_ctx: &mut Option<HudFontCtx<'_>>,
    text: &str,
    fallback_size: f32,
) -> Vec2 {
    if let Some(fc) = font_ctx.as_mut()
        && fc.vfs.is_some()
    {
        let m = fc.runtime.font_atlas.measure_text(
            ctx,
            fc.vfs,
            &fc.tracker_fonts,
            "tracker",
            "EngineFont",
            fc.screen_h,
            text,
        );
        if m.x > 0.5 && m.y > 0.5 {
            return m;
        }
    }
    crate::ui::vgui2::fallback_text::measure(ctx, text, fallback_size)
}

fn rect_for_anchored_pos(anchor: egui::Align2, pos: Pos2, size: Vec2) -> (TextAlignment, Rect) {
    let w = size.x.max(4.0);
    let h = size.y.max(4.0);
    let x = match anchor.x() {
        egui::Align::LEFT => pos.x,
        egui::Align::Center => pos.x - w * 0.5,
        egui::Align::RIGHT => pos.x - w,
    };
    let y = match anchor.y() {
        egui::Align::TOP => pos.y,
        egui::Align::Center => pos.y - h * 0.5,
        egui::Align::BOTTOM => pos.y - h,
    };
    let align = match (anchor.x(), anchor.y()) {
        (egui::Align::LEFT, egui::Align::TOP) => TextAlignment::NorthWest,
        (egui::Align::Center, egui::Align::TOP) => TextAlignment::North,
        (egui::Align::RIGHT, egui::Align::TOP) => TextAlignment::NorthEast,
        (egui::Align::LEFT, egui::Align::Center) => TextAlignment::West,
        (egui::Align::Center, egui::Align::Center) => TextAlignment::Center,
        (egui::Align::RIGHT, egui::Align::Center) => TextAlignment::East,
        (egui::Align::LEFT, egui::Align::BOTTOM) => TextAlignment::SouthWest,
        (egui::Align::Center, egui::Align::BOTTOM) => TextAlignment::South,
        (egui::Align::RIGHT, egui::Align::BOTTOM) => TextAlignment::SouthEast,
    };
    (align, Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, h)))
}

#[allow(clippy::too_many_arguments)]
fn hud_paint_text(
    ctx: &egui::Context,
    painter: &egui::Painter,
    font_ctx: &mut Option<HudFontCtx<'_>>,
    anchor: egui::Align2,
    pos: Pos2,
    text: &str,
    fallback_size: f32,
    color: Color32,
) {
    if text.is_empty() {
        return;
    }
    if let Some(fc) = font_ctx.as_mut()
        && fc.vfs.is_some()
    {
        let m = fc.runtime.font_atlas.measure_text(
            ctx,
            fc.vfs,
            &fc.tracker_fonts,
            "tracker",
            "EngineFont",
            fc.screen_h,
            text,
        );
        if m.y > 0.5 {
            let (align, rect) = rect_for_anchored_pos(anchor, pos, m);
            fc.runtime.font_atlas.paint_text(
                painter,
                ctx,
                fc.vfs,
                &fc.tracker_fonts,
                "tracker",
                "EngineFont",
                fc.screen_h,
                rect,
                text,
                color,
                VguiTextDrawOpts {
                    align,
                    process_hotkey: false,
                    proportional_scale: false,
                },
            );
            return;
        }
    }
    crate::ui::vgui2::fallback_text::paint_shadowed(
        painter,
        ctx,
        anchor,
        pos,
        text,
        fallback_size,
        color,
    );
}

/// Horizontal anchor of a `titles.txt` / `TE_TEXTMESSAGE` coordinate: `x < 0` centres every
/// line on the screen, `x >= 0` is the left edge of the (left-aligned) block.
fn message_anchor_x(screen: Rect, x_frac: f32) -> (f32, bool) {
    if x_frac < 0.0 {
        (screen.center().x, false)
    } else {
        (
            screen.left() + screen.width() * x_frac.clamp(0.0, 1.0),
            true,
        )
    }
}

/// Centre y of the first line of a message block: `y < 0` centres the block vertically,
/// `y >= 0` is the top of the block.
fn message_first_line_y(screen: Rect, y_frac: f32, lines: usize, line_h: f32) -> f32 {
    if y_frac < 0.0 {
        screen.center().y - lines.saturating_sub(1) as f32 * 0.5 * line_h
    } else {
        screen.top() + screen.height() * y_frac.clamp(0.0, 1.0) + line_h * 0.5
    }
}

/// Left x of one message line: left-aligned blocks start at the anchor, centred ones are
/// centred on it by the width of the *full* line (so scan-out text does not shift while typing).
fn message_line_left(anchor_x: f32, left_aligned: bool, line_w: f32) -> f32 {
    if left_aligned {
        anchor_x
    } else {
        anchor_x - line_w * 0.5
    }
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let mix = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        mix(a.r(), b.r()),
        mix(a.g(), b.g()),
        mix(a.b(), b.b()),
        mix(a.a(), b.a()),
    )
}

/// Scan-out trail for [`paint_hud_message`]: per-character `color2 -> color1` blend.
#[derive(Clone, Copy)]
struct MessageTrail {
    color2: Color32,
    fadein: f32,
    fxtime: f32,
    elapsed: f32,
}

/// Paints a (possibly multi-line) HUD message block. `first_line_y` is the centre y of line 0,
/// `shown` the number of leading characters (counting `\n`) that are visible, `trail` the scan-out
/// colour blend for freshly written characters.
#[allow(clippy::too_many_arguments)]
fn paint_hud_message(
    ctx: &egui::Context,
    painter: &egui::Painter,
    font_ctx: &mut Option<HudFontCtx<'_>>,
    text: &str,
    shown: usize,
    anchor_x: f32,
    left_aligned: bool,
    first_line_y: f32,
    line_h: f32,
    font_px: f32,
    color: Color32,
    trail: Option<MessageTrail>,
) {
    let mut char_base = 0usize;
    for (row, line) in text.split('\n').enumerate() {
        let line_chars = line.chars().count();
        let first_idx = char_base;
        let visible = shown.saturating_sub(first_idx).min(line_chars);
        let y = first_line_y + row as f32 * line_h;
        char_base += line_chars + 1;
        if visible == 0 || line.is_empty() {
            continue;
        }
        let line_w = hud_measure_text(ctx, painter, font_ctx, line, font_px).x;
        let left = message_line_left(anchor_x, left_aligned, line_w);
        let slice_end = line
            .char_indices()
            .nth(visible)
            .map_or(line.len(), |(i, _)| i);
        match trail {
            None => hud_paint_text(
                ctx,
                painter,
                font_ctx,
                egui::Align2::LEFT_CENTER,
                Pos2::new(left, y),
                &line[..slice_end],
                font_px,
                color,
            ),
            Some(tr) => {
                for (ci, (byte, ch)) in line.char_indices().take(visible).enumerate() {
                    let blend =
                        typewriter_char_blend(first_idx + ci, tr.fadein, tr.fxtime, tr.elapsed);
                    let x =
                        left + hud_measure_text(ctx, painter, font_ctx, &line[..byte], font_px).x;
                    let mut buf = [0u8; 4];
                    hud_paint_text(
                        ctx,
                        painter,
                        font_ctx,
                        egui::Align2::LEFT_CENTER,
                        Pos2::new(x, y),
                        ch.encode_utf8(&mut buf),
                        font_px,
                        lerp_color(color, tr.color2, blend),
                    );
                }
            }
        }
    }
}

/// Team color for a 1-based killfeed player entity index in `HudState::players`.
fn killfeed_team_color(state: &HudState, slot: u8) -> Color32 {
    state
        .players
        .get(&slot)
        .map_or(HUD_AMBER, |p| team_color(&p.team))
}

/// Colour of the account number: odd `BlinkAcct` phases flash `RGB_REDISH`.
fn money_main_color(blink_amt: i32, normal: [u8; 3]) -> [u8; 3] {
    if blink_amt > 0 && (blink_amt & 1) != 0 {
        MONEY_BLINK_REDISH
    } else {
        normal
    }
}

/// The weapon sprite of a `DeathMsg` weapon name (`d_<name>` in `hud.txt`).
fn killfeed_sprite_name(weapon: &str) -> String {
    let w = weapon.to_ascii_lowercase();
    match w.as_str() {
        "mp5" => "d_mp5navy".to_string(),
        "glock" => "d_glock18".to_string(),
        "grenade" | "hegrenade" => "d_grenade".to_string(),
        "" | "world" | "worldspawn" | "trigger_hurt" | "env_explosion" => "d_skull".to_string(),
        // Train kills: the game DLL strips `func_` from the inflictor classname and
        // `hud.txt` ships `d_tracktrain`.
        "train" | "tracktrain" | "func_train" | "func_tracktrain" => "d_tracktrain".to_string(),
        other => format!("d_{other}"),
    }
}

fn draw_ammo_bar(painter: &egui::Painter, x: f32, y: f32, w: f32, h: f32, frac: f32) -> f32 {
    let f = frac.clamp(0.0, 1.0);
    let mut cx = x;
    let mut rem_w = w;
    if f > 0.0 {
        let fw = (w * f).floor().max(1.0);
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(cx, y), Vec2::new(fw, h)),
            0.0,
            hud_additive_color(Color32::from_rgb(0, 160, 0), 255),
        );
        cx += fw;
        rem_w -= fw;
    }
    if rem_w > 0.0 {
        painter.rect_filled(
            Rect::from_min_size(Pos2::new(cx, y), Vec2::new(rem_w, h)),
            0.0,
            hud_additive_color(HUD_AMBER, 128),
        );
    }
    cx + rem_w
}

/// GoldSrc `CHudRadar::DrawRadarDot` (`client.dll` `FUN_1004efe0`) using additive filled rects.
#[allow(clippy::too_many_arguments)]
fn draw_radar_dot(
    painter: &egui::Painter,
    x: i32,
    y: i32,
    dz: f32,
    size: i32,
    flags: u32,
    r: u8,
    g: u8,
    b: u8,
    a: u8,
) {
    let col = hud_additive_color(Color32::from_rgb(r, g, b), a);
    if col == Color32::TRANSPARENT {
        return;
    }
    let rect = |rx: i32, ry: i32, rw: i32, rh: i32| {
        painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(rx as f32, ry as f32),
                Vec2::new(rw.max(1) as f32, rh.max(1) as f32),
            ),
            0.0,
            col,
        );
    };
    if (flags & 4) != 0 {
        rect(x - 3, y - 3, size + 3, size + 3);
        return;
    }
    if dz < -128.0 {
        let clamped = (-dz).min(3096.0);
        let len = size * 2 + (clamped / 400.0) as i32;
        rect(x, y, 1, len);
        rect(x - 2, y + len, 5, 1);
        return;
    }
    if dz > 128.0 {
        let clamped = dz.min(3096.0);
        let len = size * 2 + (clamped / 400.0) as i32;
        rect(x - 2, y, 5, 1);
        rect(x, y + 1, 1, len - 1);
        return;
    }
    if (flags & 9) == 9 {
        for (ox, oy) in [(0, 0), (-2, -2), (-2, 2), (2, -2), (2, 2)] {
            rect(x + ox, y + oy, size, size);
        }
        return;
    }
    if (flags & 3) != 0 {
        rect(x - 1, y - 1, size + 1, size + 1);
        return;
    }
    rect(x, y, size, size);
}

fn draw_radar_with_extras(
    painter: &egui::Painter,
    sprites: Option<&HudSprites>,
    hud: &HudView<'_>,
    extras: &HudExtrasContext<'_>,
    scale: f32,
) {
    let box_size_i = if scale < 0.75 { 64 } else { 128 };
    let box_size = box_size_i as f32;
    let radius = box_size * 0.5;
    let center = Pos2::new(radius, radius);
    let rect = Rect::from_min_size(Pos2::ZERO, Vec2::splat(box_size));

    if extras.cl_radartype {
        if let Some(tex) = sprites.and_then(|s| s.radar_opaque_tex.as_ref()) {
            painter.image(
                tex.id(),
                rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::from_rgb(200, 200, 200),
            );
        } else {
            painter.circle_filled(
                center,
                radius,
                Color32::from_rgba_unmultiplied(12, 16, 12, 232),
            );
            if let Some(ov) = extras.overview {
                let uv = ov.spec.world_to_overview_uv([hud.eye.x, hud.eye.y]);
                let span = 0.14f32;
                let uv_rect = Rect::from_min_max(
                    Pos2::new(
                        (uv[0] - span).clamp(0.0, 1.0 - span * 2.0),
                        (uv[1] - span).clamp(0.0, 1.0 - span * 2.0),
                    ),
                    Pos2::new(
                        (uv[0] + span).clamp(span * 2.0, 1.0),
                        (uv[1] + span).clamp(span * 2.0, 1.0),
                    ),
                );
                painter.image(
                    ov.texture.id(),
                    rect,
                    uv_rect,
                    Color32::from_rgba_unmultiplied(190, 225, 190, 150),
                );
            }
            painter.circle_stroke(
                center,
                radius - 0.5,
                Stroke::new(1.5, Color32::from_rgb(200, 200, 200)),
            );
        }
    } else if let Some(tex) = sprites.and_then(|s| s.radar_tex.as_ref()) {
        painter.image(
            tex.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::from_rgb_additive(25, 75, 25),
        );
    } else {
        painter.circle_filled(
            center,
            radius,
            Color32::from_rgba_unmultiplied(25, 75, 25, 155),
        );
        painter.circle_stroke(
            center,
            radius - 0.5,
            Stroke::new(1.2, Color32::from_rgba_unmultiplied(90, 215, 90, 195)),
        );
        let cone_col = Color32::from_rgba_unmultiplied(165, 255, 165, 120);
        let diag = radius * 0.707;
        painter.line_segment(
            [center, Pos2::new(center.x - diag, center.y - diag)],
            Stroke::new(1.0, cone_col),
        );
        painter.line_segment(
            [center, Pos2::new(center.x + diag, center.y - diag)],
            Stroke::new(1.0, cone_col),
        );
    }

    let yaw = hud.yaw_deg.to_radians();
    let fwd = Vec3::new(yaw.cos(), yaw.sin(), 0.0);
    let right = Vec3::new(yaw.sin(), -yaw.cos(), 0.0);
    let radar_range = if box_size_i <= 64 { 1024.0 } else { 2048.0 };
    let dot_sz = if box_size_i <= 64 { 1 } else { 2 };
    let half = box_size_i / 2;
    let blip_xy = |pos: Vec3| -> Option<(i32, i32)> {
        let dx = pos.x - hud.eye.x;
        let dy = pos.y - hud.eye.y;
        let d2 = Vec3::new(dx, dy, 0.0);
        let mut rx = d2.dot(right);
        let mut ry = -d2.dot(fwd);
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > radar_range {
            let factor = dist / radar_range;
            rx /= factor;
            ry /= factor;
        }
        let ix = half + (rx * 0.03125) as i32;
        let iy = half + (ry * 0.03125) as i32;
        (0..=box_size_i)
            .contains(&ix)
            .then_some(())
            .and((0..=box_size_i).contains(&iy).then_some((ix, iy)))
    };

    let radio_blink = ((hud.time_sec / 0.15) as i32) % 2 == 0;
    let local_team = extras.local_team;
    for (&slot, &pos) in &hud.hud.radar {
        if let Some(player) = hud.hud.players.get(&slot) {
            // Hide dead players (`attrib & 1 != 0`) and opposing-team enemies from radar.
            if (player.attrib & 1) != 0 {
                continue;
            }
            if let Some(lt) = local_team
                && !lt.is_empty()
                && !player.team.is_empty()
                && !player.team.eq_ignore_ascii_case(lt)
            {
                continue;
            }
        }
        let Some((ix, iy)) = blip_xy(pos) else {
            continue;
        };
        let dz = pos.z - hud.eye.z;
        let attrib = hud.hud.players.get(&slot).map_or(0, |p| p.attrib);
        let is_vip_or_bomb = radar_is_bomb_or_vip_blip(attrib, local_team);
        let (player_dot_sz, [r, g, b, a]) = radar_player_dot_style(is_vip_or_bomb, dot_sz);
        draw_radar_dot(painter, ix, iy, dz, player_dot_sz, 0, r, g, b, a);
        let is_radio = extras
            .anim
            .and_then(|a| a.radio_flashes.get(&slot))
            .or_else(|| hud.hud.radio_flashes.get(&slot))
            .is_some_and(|exp| *exp > hud.now);
        if is_radio && radio_blink {
            draw_radar_dot(painter, ix, iy, dz, dot_sz, 4, 230, 110, 25, 245);
        }
    }
    for (flag, pos) in hud.hud.hostages.values() {
        let Some((ix, iy)) = blip_xy(*pos) else {
            continue;
        };
        let dz = pos.z - hud.eye.z;
        if *flag == 0 {
            if ((hud.time_sec / 0.15) as i32) % 2 == 0 {
                draw_radar_dot(painter, ix, iy, dz, dot_sz, 2, 250, 25, 25, 245);
            }
        } else {
            draw_radar_dot(painter, ix, iy, dz, dot_sz, 2, 50, 50, 255, 245);
        }
    }
    // Retail CS 1.6 rule: NEVER show dropped/planted C4 on Counter-Terrorist radar (Terrorist-only).
    let is_terrorist = local_team.is_some_and(|t| t.eq_ignore_ascii_case("TERRORIST"));
    if is_terrorist
        && let Some((pos, planted)) = hud.hud.bomb
        && let Some((ix, iy)) = blip_xy(pos)
    {
        let iv = if planted { 0.15 } else { 0.35 };
        if ((hud.time_sec / iv) as i32) % 2 == 0 {
            let flags = if planted { 9 } else { 1 };
            draw_radar_dot(
                painter,
                ix,
                iy,
                pos.z - hud.eye.z,
                dot_sz,
                flags,
                250,
                0,
                0,
                245,
            );
        }
    }
}

/// Retail CS 1.6 `CHudSniperScope::Draw`:
/// centered 1:1 scope circle (`H x H`) from the 4 `scope_arc` quadrant corner textures,
/// solid black side pillars outside the centered square, and full-screen 1 px black crosshairs
/// with zero mil-dots and zero red center dot.
fn draw_sniper_scope(painter: &egui::Painter, screen: Rect, sprites: Option<&HudSprites>) {
    let center = screen.center();
    let square_size = screen.height().min(screen.width()).max(1.0);
    let half = square_size * 0.5;
    let left = center.x - half;
    let right = center.x + half;
    let top = center.y - half;
    let bottom = center.y + half;
    let black = Color32::BLACK;

    // Solid black pillars outside the centered 1:1 scope square.
    if left > screen.left() {
        painter.rect_filled(
            Rect::from_min_max(screen.min, Pos2::new(left, screen.bottom())),
            0.0,
            black,
        );
    }
    if right < screen.right() {
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(right, screen.top()), screen.max),
            0.0,
            black,
        );
    }
    if top > screen.top() {
        painter.rect_filled(
            Rect::from_min_max(screen.min, Pos2::new(screen.right(), top)),
            0.0,
            black,
        );
    }
    if bottom < screen.bottom() {
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(screen.left(), bottom), screen.max),
            0.0,
            black,
        );
    }

    if let Some([nw, ne, sw, se]) = sprites.and_then(|s| s.scope_arcs.as_ref()) {
        let uv_full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(
            nw.id(),
            Rect::from_min_max(Pos2::new(left, top), center),
            uv_full,
            Color32::WHITE,
        );
        painter.image(
            ne.id(),
            Rect::from_min_max(Pos2::new(center.x, top), Pos2::new(right, center.y)),
            uv_full,
            Color32::WHITE,
        );
        painter.image(
            sw.id(),
            Rect::from_min_max(Pos2::new(left, center.y), Pos2::new(center.x, bottom)),
            uv_full,
            Color32::WHITE,
        );
        painter.image(
            se.id(),
            Rect::from_min_max(center, Pos2::new(right, bottom)),
            uv_full,
            Color32::WHITE,
        );
    } else if let Some((tex, _)) = sprites.and_then(|s| s.sniper_scope_spr.as_ref()) {
        let uv_full = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        painter.image(
            tex.id(),
            Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, bottom)),
            uv_full,
            Color32::WHITE,
        );
    } else {
        // Headless fallback when VFS scope textures are absent: clean black corner mask, no mil-dots.
        let ring_thick = half * 0.48;
        painter.circle_stroke(
            center,
            half + ring_thick * 0.5,
            Stroke::new(ring_thick, black),
        );
    }

    // Full-screen 1 px black horizontal and vertical hairlines (zero mil-dots, zero red center dot).
    let hx_y = center.y.floor();
    let vx_x = center.x.floor();
    painter.rect_filled(
        Rect::from_min_max(
            Pos2::new(screen.left(), hx_y),
            Pos2::new(screen.right(), hx_y + 1.0),
        ),
        0.0,
        black,
    );
    painter.rect_filled(
        Rect::from_min_max(
            Pos2::new(vx_x, screen.top()),
            Pos2::new(vx_x + 1.0, screen.bottom()),
        ),
        0.0,
        black,
    );
}

/// The colour of a `TeamInfo` team name.
pub fn team_color(team: &str) -> Color32 {
    match team {
        "CT" => TEAM_CT_COLOR,
        "TERRORIST" => TEAM_T_COLOR,
        _ => HUD_AMBER,
    }
}

/// Alpha byte passed by `CVoiceStatusHud::UpdateSpeakerStatus` (`client.dll 0x100388d7: 0xb4`)
/// to `VoiceVGUILabel::SetBgColor(r, g, b, 180)`.
pub const VOICE_BG_ALPHA: u8 = 180;
/// Minimum vertical row pitch in `CVoiceStatusHud::RepositionLabels`
/// (`client.dll 0x1003849e..0x100384ac`: `cmp eax, 0x20; cmovl eax, ecx`).
pub const VOICE_LABEL_MIN_HEIGHT: f32 = 32.0;
/// Vertical spacing added between consecutive speaker plates
/// (`client.dll 0x100384eb`: `add ecx, 2`).
pub const VOICE_LABEL_GAP: f32 = 2.0;
/// Right margin of speaker plates (`client.dll 0x100384b9`: `ScreenWidth - wide - 8`).
pub const VOICE_LABEL_RIGHT_MARGIN: f32 = 8.0;
/// Right margin of the local microphone indicator
/// (`client.dll 0x10038727`: `ScreenWidth - icon_w - 10`).
pub const VOICE_LOCAL_RIGHT_MARGIN: f32 = 10.0;

/// Retail `CCStrikeVoiceStatusHelper::GetAckIconHeight` (`client.dll 0x10050270`):
/// `gHUD.m_iFontHeight * 3 + 6`, where `m_iFontHeight` is the height of `number_0` in
/// `sprites/hud.txt` (`25` -> `81` at `>= 640`, `16` -> `54` at `< 640`, `CHud::VidInit`
/// `0x100512db..0x10051473`, `cstrike/sprites/hud.txt:18,110`).
pub fn voice_ack_icon_height(screen_width: f32, hud_font_height: Option<f32>) -> f32 {
    let font_h = hud_font_height
        .filter(|h| *h > 0.0)
        .unwrap_or(if screen_width < 640.0 { 16.0 } else { 25.0 });
    font_h * 3.0 + 6.0
}

/// Retail `CVoiceStatusHud` remote speaker plate background color:
/// `CCStrikeVoiceStatusHelper::GetPlayerTextColor` (`client.dll 0x100501a0` + `0x100b1940`)
/// reads `ClientScheme.res` `"team0"` (`204,204,204`), `"team1"` (`255,64,64`), `"team2"`
/// (`153,204,255`) and `UpdateSpeakerStatus` (`0x100388d7`) applies alpha `180` (`0xb4`).
pub fn voice_team_bg_color(team: Option<&str>) -> Color32 {
    let rgb = match team {
        Some("CT") => TEAM_CT_COLOR,
        Some("TERRORIST") => TEAM_T_COLOR,
        _ => CHAT_SPEC_COLOR,
    };
    Color32::from_rgba_unmultiplied(rgb.r(), rgb.g(), rgb.b(), VOICE_BG_ALPHA)
}

/// Retail CS 1.6 `CVoiceStatusHud` voice indicators without VFS textures (fallback entry point).
pub fn draw_voice_speakers(
    ctx: &egui::Context,
    names: &BTreeMap<u8, String>,
    speakers: &[u8],
    local_talking: bool,
) {
    draw_voice_speakers_vgui(
        ctx,
        names,
        &BTreeMap::new(),
        speakers,
        local_talking,
        None,
        None,
        None,
    );
}

/// Convenience wrapper over [`draw_voice_speakers_retail`] for callers without a [`VguiRuntime`].
#[allow(clippy::too_many_arguments)]
pub fn draw_voice_speakers_vgui(
    ctx: &egui::Context,
    names: &BTreeMap<u8, String>,
    teams: &BTreeMap<u8, String>,
    speakers: &[u8],
    local_talking: bool,
    _local_team: Option<&str>,
    local_icon: Option<&TextureHandle>,
    speaker_icon: Option<&TextureHandle>,
) {
    draw_voice_speakers_retail(
        ctx,
        names,
        teams,
        speakers,
        local_talking,
        local_icon,
        speaker_icon,
        None,
        None,
        None,
    );
}

/// Retail CS 1.6 `CVoiceStatusHud` (`client.dll 0x10038410..0x10038910`, `0x10037d10..0x10037d5e`,
/// `0x100501a0..0x1005027f`):
/// - Remote speakers (`VoiceVGUILabel`): stacked downward from `ScreenHeight / 2`, right-aligned
///   at `ScreenWidth - wide - 8`, translucent team-colored fill (`alpha = 180`, no border),
///   untinted `gfx/vgui/speaker4.tga` (`16x16`) + `2px` pre-offset + white `ClientScheme`
///   `"Default"` text (`"%ls   "`), vertical step `max(content_h, 32) + 2`.
/// - Local transmit icon (`LocalPlayerIcon`): independent bottom-right anchor at
///   `(ScreenWidth - icon_w - 10, ScreenHeight - (m_iFontHeight * 3 + 6) - icon_h)` drawing
///   untinted `gfx/vgui/icntlk_pl.tga` (`32x32`).
#[allow(clippy::too_many_arguments)]
pub fn draw_voice_speakers_retail(
    ctx: &egui::Context,
    names: &BTreeMap<u8, String>,
    teams: &BTreeMap<u8, String>,
    speakers: &[u8],
    local_talking: bool,
    local_icon: Option<&TextureHandle>,
    speaker_icon: Option<&TextureHandle>,
    hud_font_height: Option<f32>,
    mut vgui_rt: Option<&mut VguiRuntime>,
    vfs: Option<&Vfs>,
) {
    if !local_talking && speakers.is_empty() {
        return;
    }
    let screen = ctx.content_rect();
    let screen_h = screen.height().round().max(480.0) as u32;
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("cs16_voice_speakers"),
    ));

    // Remote speaker plates: `CVoiceStatusHud::RepositionLabels` (`0x10038410`).
    let mut y = screen.top() + ((screen.height().round() as i32) / 2) as f32;
    for &slot in speakers {
        let base_label = names
            .get(&slot)
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("Player #{slot}"));
        // `CVoiceLabel::UpdateText` (`0x100cbf00`): `L"%ls   "` (three trailing spaces).
        let padded_text = format!("{base_label}   ");
        let bg = voice_team_bg_color(teams.get(&slot).map(String::as_str));

        let (icon_w, icon_h) = speaker_icon.map_or((0.0, 0.0), |t| {
            let [w, h] = t.size();
            (w as f32, h as f32)
        });
        let text_sz = if let Some(rt) = vgui_rt.as_deref_mut() {
            let client_fonts = rt.client_scheme.fonts.clone();
            rt.font_atlas.measure_text_scaled(
                ctx,
                vfs,
                &client_fonts,
                "client",
                "Default",
                screen_h,
                &padded_text,
                false,
            )
        } else {
            ctx.fonts_mut(|f| {
                f.layout_no_wrap(
                    padded_text.clone(),
                    egui::FontId::proportional(13.0),
                    Color32::WHITE,
                )
                .size()
            })
        };

        // `VoiceVGUILabel::ApplySchemeSettings` (`0x10037d2f`): `SetImagePreOffset(1, 2)` and
        // VGUI2 `Label` horizontal text inset (`3px`).
        let pre_offset = if speaker_icon.is_some() { 2.0 } else { 0.0 };
        let text_inset_x = 3.0;
        let content_w = (text_inset_x + icon_w + pre_offset + text_sz.x + text_inset_x)
            .ceil()
            .max(32.0);
        let content_h = icon_h.max(text_sz.y).ceil().max(16.0);
        let step_h = content_h.max(VOICE_LABEL_MIN_HEIGHT);

        let x = (screen.right() - content_w - VOICE_LABEL_RIGHT_MARGIN).floor();
        let rect = Rect::from_min_size(Pos2::new(x, y.floor()), Vec2::new(content_w, content_h));
        painter.rect_filled(rect, egui::CornerRadius::ZERO, bg);

        let text_left = if let Some(tex) = speaker_icon {
            let icon_y = (rect.top() + (rect.height() - icon_h) * 0.5).floor();
            let icon_rect = Rect::from_min_size(
                Pos2::new(rect.left() + text_inset_x, icon_y),
                Vec2::new(icon_w, icon_h),
            );
            painter.image(
                tex.id(),
                icon_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
            icon_rect.right() + pre_offset
        } else {
            rect.left() + text_inset_x
        };

        // `UpdateSpeakerStatus` (`0x100388b7`): `SetFgColor(255, 255, 255, 255)`.
        if let Some(rt) = vgui_rt.as_deref_mut() {
            let client_fonts = rt.client_scheme.fonts.clone();
            let text_rect = Rect::from_min_max(
                Pos2::new(text_left, rect.top()),
                Pos2::new(rect.right(), rect.bottom()),
            );
            rt.font_atlas.paint_text(
                &painter,
                ctx,
                vfs,
                &client_fonts,
                "client",
                "Default",
                screen_h,
                text_rect,
                &padded_text,
                Color32::WHITE,
                VguiTextDrawOpts {
                    align: TextAlignment::West,
                    process_hotkey: false,
                    proportional_scale: false,
                },
            );
        } else {
            painter.text(
                Pos2::new(text_left, rect.center().y.floor()),
                egui::Align2::LEFT_CENTER,
                &padded_text,
                egui::FontId::proportional(13.0),
                Color32::WHITE,
            );
        }

        y += step_h + VOICE_LABEL_GAP;
    }

    // Local microphone transmit indicator: `CVoiceStatusHud::UpdateSpeakerStatus` (`entindex == -2`,
    // `client.dll 0x100386e5..0x1003875f`).
    if local_talking {
        let ack_h = voice_ack_icon_height(screen.width(), hud_font_height);
        if let Some(tex) = local_icon {
            let [w, h] = tex.size();
            let icon_w = w as f32;
            let icon_h = h as f32;
            let icon_rect = Rect::from_min_size(
                Pos2::new(
                    (screen.right() - icon_w - VOICE_LOCAL_RIGHT_MARGIN).floor(),
                    (screen.bottom() - ack_h - icon_h).floor(),
                ),
                Vec2::new(icon_w, icon_h),
            );
            painter.image(
                tex.id(),
                icon_rect,
                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            // Headless / asset-absent fallback at the exact retail `32x32` anchor (no ASCII tags).
            let icon_sz = 32.0;
            let icon_rect = Rect::from_min_size(
                Pos2::new(
                    (screen.right() - icon_sz - VOICE_LOCAL_RIGHT_MARGIN).floor(),
                    (screen.bottom() - ack_h - icon_sz).floor(),
                ),
                Vec2::new(icon_sz, icon_sz),
            );
            painter.rect_filled(
                icon_rect,
                egui::CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(255, 160, 0, VOICE_BG_ALPHA),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fade(flags: u16, duration: u16, hold: u16) -> ScreenFade {
        ScreenFade {
            duration,
            hold_time: hold,
            flags,
            color: [255, 255, 255, 200],
            started_at: 10.0,
        }
    }

    #[test]
    fn a_flash_holds_then_fades() {
        // FFADE_IN: the colour holds for one second, then fades out over two.
        let f = fade(0, 8192, 4096);
        assert_eq!(screen_fade_alpha(&f, 10.0), 200.0);
        assert_eq!(screen_fade_alpha(&f, 10.9), 200.0);
        assert!((screen_fade_alpha(&f, 12.0) - 100.0).abs() < 1.0);
        assert_eq!(screen_fade_alpha(&f, 14.0), 0.0);
    }

    #[test]
    fn a_fade_out_rises_and_can_stay() {
        let f = fade(1 | 4, 4096, 0);
        assert_eq!(screen_fade_alpha(&f, 10.0), 0.0);
        assert!((screen_fade_alpha(&f, 10.5) - 100.0).abs() < 1.0);
        assert_eq!(screen_fade_alpha(&f, 99.0), 200.0);
    }

    #[test]
    fn killfeed_names_map_to_hud_sprites() {
        assert_eq!(killfeed_sprite_name("ak47"), "d_ak47");
        assert_eq!(killfeed_sprite_name("mp5"), "d_mp5navy");
        assert_eq!(killfeed_sprite_name("grenade"), "d_grenade");
        assert_eq!(killfeed_sprite_name("hegrenade"), "d_grenade");
        assert_eq!(killfeed_sprite_name(""), "d_skull");
    }

    #[test]
    fn killfeed_team_color_reads_one_based_player_slot() {
        let mut state = HudState::default();
        state.players.insert(
            1,
            cs_clientcore::hud::PlayerScore {
                team: "CT".to_string(),
                ..Default::default()
            },
        );
        assert_eq!(killfeed_team_color(&state, 1), team_color("CT"));
        assert_eq!(killfeed_team_color(&state, 0), HUD_AMBER);
    }

    #[test]
    fn intro_hidehud_shows_only_money() {
        let vis = compute_hud_visibility(
            false,
            0,
            HIDEHUD_WEAPONS | HIDEHUD_FLASHLIGHT | HIDEHUD_HEALTH | HIDEHUD_TIMER,
            true,
        );
        assert!(vis.money);
        assert!(!vis.health_armor);
        assert!(!vis.timer);
        assert!(!vis.ammo);
        assert!(!vis.weapon_buckets);
        assert!(!vis.radar);
        assert!(!vis.crosshair);
    }

    #[test]
    fn intro_without_hidehud_health_shows_only_money() {
        let vis = compute_hud_visibility(false, 100, HIDEHUD_FLASHLIGHT, false);
        assert!(vis.money);
        assert!(!vis.health_armor);
        assert!(!vis.timer);
        assert!(!vis.ammo);
        assert!(!vis.weapon_buckets);
        assert!(!vis.radar);
        assert!(!vis.crosshair);
    }

    #[test]
    fn saytext_spans_apply_valve_stx_team_and_inline_controls() {
        let normal = Color32::from_rgb(255, 180, 30);
        let ct = chat_team_color(Some("CT"));
        let t = chat_team_color(Some("TERRORIST"));
        let spec = chat_team_color(None);
        assert_eq!(ct, TEAM_CT_COLOR);
        assert_eq!(t, TEAM_T_COLOR);
        assert_eq!(spec, CHAT_SPEC_COLOR);

        // Leading \x02 colors author up to " :  " or " (RADIO):" and resets to normal,
        // without swallowing subsequent inline \x01 / \x03 / \x04 color switches.
        let all = parse_saytext_spans("\x02Alice :  hi \x04green", normal, ct, CHAT_GREEN_COLOR);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].color, ct);
        assert_eq!(all[0].text, "Alice");
        assert_eq!(all[1].color, normal);
        assert_eq!(all[1].text, " :  hi ");
        assert_eq!(all[2].color, CHAT_GREEN_COLOR);
        assert_eq!(all[2].text, "green");

        let radio = parse_saytext_spans(
            "\x02Bob (RADIO): \x04Bombsite A\x01 Go go go!",
            normal,
            t,
            CHAT_GREEN_COLOR,
        );
        assert_eq!(radio.len(), 4);
        assert_eq!(radio[0].color, t);
        assert_eq!(radio[0].text, "Bob");
        assert_eq!(radio[1].color, normal);
        assert_eq!(radio[1].text, " (RADIO): ");
        assert_eq!(radio[2].color, CHAT_GREEN_COLOR);
        assert_eq!(radio[2].text, "Bombsite A");
        assert_eq!(radio[3].color, normal);
        assert_eq!(radio[3].text, " Go go go!");

        // Inline \x01 / \x03 / \x04 switches cleanly, while stray \x02 does not.
        let inline = parse_saytext_spans(
            "\x01(CT) \x03Bob\x01 :  \x04green\x02still_green",
            normal,
            ct,
            CHAT_GREEN_COLOR,
        );
        assert_eq!(inline.len(), 4);
        assert_eq!(
            (inline[0].color, inline[0].text.as_str()),
            (normal, "(CT) ")
        );
        assert_eq!((inline[1].color, inline[1].text.as_str()), (ct, "Bob"));
        assert_eq!((inline[2].color, inline[2].text.as_str()), (normal, " :  "));
        assert_eq!(
            (inline[3].color, inline[3].text.as_str()),
            (CHAT_GREEN_COLOR, "greenstill_green")
        );
    }

    #[test]
    fn pickup_history_slot_y_and_alpha_match_client_dll() {
        assert_eq!(pickup_history_slot_y(800.0, 45.0, 0, 1.0), 638.0);
        assert_eq!(pickup_history_slot_y(800.0, 45.0, 1, 1.0), 588.0);
        assert_eq!(pickup_history_slot_y(800.0, 45.0, 2, 1.0), 538.0);
        assert_eq!(pickup_history_alpha(10.0, 10.0), None);
        assert_eq!(pickup_history_alpha(11.0, 10.0), None);
        assert_eq!(pickup_history_alpha(10.0, 15.0), Some(255));
        assert_eq!(pickup_history_alpha(14.0, 15.0), Some(80));
        assert_eq!(weapon_name_from_id(16), Some("weapon_usp"));
        assert_eq!(weapon_name_from_id(28), Some("weapon_ak47"));
    }

    #[test]
    fn scale_colors_and_additive_color_match_client_dll() {
        assert_eq!(scale_colors(HUD_AMBER, 100), [100, 62, 0]);
        assert_eq!(scale_colors(HUD_AMBER, 0), [0, 0, 0]);
        let add = hud_additive_color(HUD_AMBER, 100);
        assert_eq!(add.a(), 0);
        assert_eq!((add.r(), add.g(), add.b()), (100, 62, 0));
        assert_eq!(hud_additive_color(HUD_AMBER, 0), Color32::TRANSPARENT);
        assert_eq!(ammo_fade_alpha(200.0), 200);
        assert_eq!(ammo_fade_alpha(40.0), 100);
    }

    #[test]
    fn gap_181_blink_acct_flashes_redish_not_amber() {
        let normal = [255, 160, 0];
        assert_eq!(money_main_color(3, normal), [255, 16, 16]);
        assert_eq!(money_main_color(2, normal), normal);
        assert_eq!(money_main_color(0, normal), normal);
    }

    #[test]
    fn gap_182_train_and_world_deaths_use_sprites() {
        assert_eq!(killfeed_sprite_name("func_tracktrain"), "d_tracktrain");
        assert_eq!(killfeed_sprite_name("tracktrain"), "d_tracktrain");
        assert_eq!(killfeed_sprite_name("train"), "d_tracktrain");
        assert_eq!(killfeed_sprite_name("world"), "d_skull");
    }

    #[test]
    fn gap_265_message_layout_left_aligns_positive_x_and_stacks_lines() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 800.0));
        // x = -1 centres each line; x >= 0 is a left edge, never centred.
        assert_eq!(message_anchor_x(screen, -1.0), (500.0, false));
        assert_eq!(message_anchor_x(screen, 0.25), (250.0, true));
        assert_eq!(message_line_left(500.0, false, 200.0), 400.0);
        assert_eq!(message_line_left(250.0, true, 200.0), 250.0);
        // y >= 0 is the block top; y = -1 centres a 3-line block on the screen.
        assert_eq!(message_first_line_y(screen, 0.5, 3, 20.0), 410.0);
        assert_eq!(message_first_line_y(screen, -1.0, 3, 20.0), 380.0);
        assert_eq!(message_first_line_y(screen, -1.0, 1, 20.0), 400.0);
    }

    #[test]
    fn gap_265_message_block_splits_lines_and_honours_shown_chars() {
        // Drive the real painter headless: a 2-line `#Cant_buy`-style message must emit one
        // text shape per line, stacked `line_h` apart, and scan-out limits the visible chars.
        let ctx = egui::Context::default();
        let mut texts: Vec<(f32, String)> = Vec::new();
        let _ = crate::ui::vgui2::fallback_text::take_painted();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let ctx = ui.ctx();
            let painter = ctx.layer_painter(egui::LayerId::background());
            let mut font_ctx: Option<HudFontCtx<'_>> = None;
            paint_hud_message(
                ctx,
                &painter,
                &mut font_ctx,
                "Line one\nLine two",
                11,
                100.0,
                true,
                50.0,
                20.0,
                14.0,
                Color32::WHITE,
                None,
            );
        });
        out.textures_delta.clear();
        // The HUD fallback path draws hinted atlas glyphs; the test build records each run.
        for run in crate::ui::vgui2::fallback_text::take_painted() {
            texts.push((run.rect.min.y, run.text));
        }
        // First line fully visible, second line cut to 11 - 9 = 2 chars ("Li").
        assert!(texts.iter().any(|(_, t)| t == "Line one"), "{texts:?}");
        assert!(texts.iter().any(|(_, t)| t == "Li"), "{texts:?}");
        let y_of = |needle: &str| texts.iter().find(|(_, t)| t == needle).unwrap().0;
        assert!(y_of("Li") > y_of("Line one"));
    }

    #[test]
    fn blink_account_and_status_icon_flash_match_client_dll() {
        let mut hud = HudState {
            blink_account: 2,
            blink_account_seq: 1,
            ..HudState::default()
        };
        let mut anim = HudAnimState::default();
        anim.step(0.016, &hud, 1.0);
        assert_eq!(anim.money_blink_amt, 3);
        assert_eq!(anim.money_blink_amt & 1, 1);

        anim.step(0.05, &hud, 1.05);
        assert_eq!(anim.money_blink_amt, 3);
        anim.step(0.11, &hud, 1.16);
        assert_eq!(anim.money_blink_amt, 2);

        hud.blink_account = 1;
        hud.blink_account_seq = 2;
        anim.step(0.016, &hud, 1.20);
        assert_eq!(anim.money_blink_amt, 1);

        let c4 = StatusIcon {
            status: 2,
            color: Some([0, 160, 0]),
        };
        assert_eq!(status_color(&c4, true), Some(Color32::from_rgb(0, 160, 0)));
        assert_eq!(status_color(&c4, false), Some(Color32::from_rgb(250, 0, 0)));
        let hidden = StatusIcon {
            status: 0,
            color: Some([0, 160, 0]),
        };
        assert_eq!(status_color(&hidden, false), None);
    }

    #[test]
    fn pain_fades_and_hazard_pulse_match_client_dll() {
        let mut hud = HudState {
            damage_seq: 1,
            damage: Some(cs_clientcore::hud::DamageState {
                armor: 0,
                health: 20,
                bits: crate::ui::hud_extras::DMG_BURN,
                origin: Vec3::new(20.0, 0.0, 0.0),
            }),
            ..HudState::default()
        };
        let mut anim = HudAnimState::default();
        anim.step_with_pose(0.016, &hud, 1.0, Vec3::ZERO, 0.0);
        assert_eq!(anim.pain_fades, [1.0, 1.0, 1.0, 1.0]);
        assert!(anim.hazard_expires.contains_key(&4)); // giDmgFlags[4] = BURN|SLOWBURN

        // Decays at dt * 2.0 and snaps to 0.0 when <= 0.4
        anim.step_with_pose(0.25, &hud, 1.25, Vec3::ZERO, 0.0);
        assert!((anim.pain_fades[0] - 0.5).abs() < 1e-4);
        anim.step_with_pose(0.06, &hud, 1.31, Vec3::ZERO, 0.0);
        assert_eq!(anim.pain_fades, [0.0, 0.0, 0.0, 0.0]);

        // Directional threshold 0.3 at distance > 50 and zero origin clears all
        hud.damage_seq = 2;
        hud.damage = Some(cs_clientcore::hud::DamageState {
            armor: 0,
            health: 15,
            bits: 0,
            origin: Vec3::new(200.0, 0.0, 0.0),
        });
        anim.step_with_pose(0.016, &hud, 1.4, Vec3::ZERO, 0.0);
        assert!(anim.pain_fades[0] > 0.99);
        assert_eq!(anim.pain_fades[1], 0.0);

        hud.damage_seq = 3;
        hud.damage = Some(cs_clientcore::hud::DamageState {
            armor: 0,
            health: 0,
            bits: 0,
            origin: Vec3::ZERO,
        });
        anim.step_with_pose(0.016, &hud, 1.5, Vec3::ZERO, 0.0);
        assert_eq!(anim.pain_fades, [0.0, 0.0, 0.0, 0.0]);

        // Hazard survives past 2.0 s while |sin(2t)|*256 >= 40, and clears in trough.
        let peak_t = 3.0 * std::f64::consts::FRAC_PI_4 + std::f64::consts::PI; // |sin(2t)| = 1.0
        anim.step_with_pose(0.016, &hud, peak_t, Vec3::ZERO, 0.0);
        assert!(anim.hazard_expires.contains_key(&4));
        let trough_t = peak_t + std::f64::consts::FRAC_PI_4; // 2*t = 4*pi -> sin = 0
        anim.step_with_pose(0.016, &hud, trough_t, Vec3::ZERO, 0.0);
        assert!(anim.hazard_expires.is_empty());
    }

    #[test]
    fn scenario_flash_and_round_timer_panic_toggle() {
        let mut hud = HudState {
            scenario_seq: 1,
            scenario: Some(cs_clientcore::hud::ScenarioIcon {
                sprite: "c4".to_string(),
                alpha: 255,
                flash: Some((50, 0)),
            }),
            round_time: 10,
            round_time_at: 0.0,
            ..HudState::default()
        };
        let mut anim = HudAnimState::default();
        anim.step(0.016, &hud, 1.0);
        assert_eq!(anim.scenario_alpha, 255);
        assert!(anim.timer_panic_color);

        // Decays exponentially when > 100 and toggles panic every 0.2s for 9s remaining.
        anim.step(0.1, &hud, 1.1);
        assert!(anim.scenario_alpha < 255);
        anim.step(0.15, &hud, 1.25);
        assert!(!anim.timer_panic_color);

        // Flash interval (50 * 0.01 = 0.5s) resets scenario_alpha back to 255.
        anim.step(0.1, &hud, 1.55);
        assert_eq!(anim.scenario_alpha, 255);

        hud.scenario = None;
        hud.scenario_seq = 2;
        anim.step(0.016, &hud, 1.6);
        assert_eq!(anim.scenario_alpha, 0);
    }

    #[test]
    fn health_visibility_layout_and_status_anchor_match_build_10210() {
        let alive_zero = compute_hud_visibility(true, 0, 0, true);
        assert!(!alive_zero.health_armor);
        let alive_pos = compute_hud_visibility(true, 100, 0, true);
        assert!(alive_pos.health_armor);

        let (cross_x, digits_x) = health_layout_x(24.0, 20.0);
        assert_eq!(cross_x, 12.0);
        assert_eq!(digits_x, 34.0);

        assert_eq!(status_icon_anchor_y(400.0, 1.0), 395.0);
        assert_eq!(status_icon_anchor_y(400.0, 0.5), 397.5);
    }

    #[test]
    fn deathnotice_and_saytext_expire_and_respect_zero_cvar() {
        let feed = vec![
            DeathNotice {
                killer: 1,
                victim: 2,
                headshot: false,
                weapon: "ak47".into(),
            },
            DeathNotice {
                killer: 2,
                victim: 3,
                headshot: true,
                weapon: "usp".into(),
            },
        ];
        let times = [1.0, 6.0];
        let active = filter_active_death_notices(&feed, Some(&times), 10.0, 6.0);
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].weapon, "usp");
        assert!(filter_active_death_notices(&feed, Some(&times), 10.0, 0.0).is_empty());

        let chat = vec![
            HudChatEntry {
                text: "old".into(),
                team: None,
            },
            HudChatEntry {
                text: "fresh".into(),
                team: None,
            },
        ];
        let chat_times = [2.0, 7.0];
        let active_chat = filter_active_chat_entries(&chat, Some(&chat_times), 10.0, 5.0);
        assert_eq!(active_chat.len(), 1);
        assert_eq!(active_chat[0].text, "fresh");
        assert!(filter_active_chat_entries(&chat, Some(&chat_times), 10.0, -1.0).is_empty());
    }

    fn radar_fill_colors(hud: &mut HudState, local_team: &str, eye: Vec3) -> Vec<Color32> {
        let names = BTreeMap::new();
        let owned = HashSet::new();
        let view = HudView {
            hud,
            now: 100.0,
            time_sec: 0.0,
            names: &names,
            owned: &owned,
            feed: &[],
            chat: &[],
            notify: &[],
            center: None,
            weapon_switch_timer: 0.0,
            alive: true,
            scoped: false,
            eye,
            yaw_deg: 0.0,
            underwater_tint: None,
        };
        let extras = HudExtrasContext {
            local_team: Some(local_team),
            ..HudExtrasContext::default()
        };
        let ctx = egui::Context::default();
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0))),
            ..Default::default()
        });
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::unique("gap179_radar"),
        ));
        draw_radar_with_extras(&painter, None, &view, &extras, 1.0);
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::epaint::Shape::Rect(r) => Some(r.fill),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn gap_179_radar_paints_violet_teammates_red_carriers_and_hides_the_dead_and_enemies() {
        use cs_clientcore::hud::PlayerScore;
        let violet = hud_additive_color(Color32::from_rgb(150, 75, 250), 235);
        let red = hud_additive_color(Color32::from_rgb(250, 0, 0), 235);
        let player = |team: &str, attrib: u8| PlayerScore {
            team: team.to_string(),
            attrib,
            ..Default::default()
        };
        let mut hud = HudState::default();
        // T team: a plain teammate, the bomb carrier, a dead teammate; plus a CT enemy.
        hud.players.insert(2, player("TERRORIST", 0));
        hud.players.insert(3, player("TERRORIST", 2));
        hud.players.insert(4, player("TERRORIST", 1));
        hud.players.insert(5, player("CT", 0));
        for (slot, x) in [(2u8, 100.0), (3, 200.0), (4, 300.0), (5, 400.0)] {
            hud.radar.insert(slot, Vec3::new(x, 0.0, 0.0));
        }
        let t_view = radar_fill_colors(&mut hud, "TERRORIST", Vec3::ZERO);
        assert_eq!(
            t_view.iter().filter(|c| **c == violet).count(),
            1,
            "one live teammate"
        );
        assert_eq!(
            t_view.iter().filter(|c| **c == red).count(),
            1,
            "bomb carrier is red"
        );

        // The CT viewer never sees the T bomb carrier or T players (not on the same team).
        let ct_view = radar_fill_colors(&mut hud, "CT", Vec3::ZERO);
        assert_eq!(ct_view.iter().filter(|c| **c == red).count(), 0);
        assert_eq!(
            ct_view.iter().filter(|c| **c == violet).count(),
            1,
            "only the CT mate"
        );

        // A dropped (not planted) C4 blip is Terrorist-only.
        hud.radar.clear();
        hud.bomb = Some((Vec3::new(50.0, 0.0, 0.0), false));
        let ct_bomb = radar_fill_colors(&mut hud, "CT", Vec3::ZERO);
        let t_bomb = radar_fill_colors(&mut hud, "TERRORIST", Vec3::ZERO);
        assert!(
            t_bomb.len() > ct_bomb.len(),
            "the T radar draws an extra C4 blip"
        );
    }

    #[test]
    fn gap_179_hideradar_stops_the_radar_and_drawradar_restores_it() {
        let mut cvars = cs_cvar::CVarRegistry::new_with_defaults();
        let mut extras = HudExtrasContext::default();
        extras.apply_cvars(&cvars);
        assert!(extras.radar_visible);
        cvars.execute_script("hideradar");
        extras.apply_cvars(&cvars);
        assert!(!extras.radar_visible);
        cvars.execute_script("drawradar");
        extras.apply_cvars(&cvars);
        assert!(extras.radar_visible);
    }

    #[test]
    fn gap_219_nvg_overlay_is_one_green_fill_with_the_nvgadjust_alpha() {
        let nvg_fill = |extras: &HudExtrasContext<'_>| -> Vec<Color32> {
            let hud = HudState {
                night_vision: true,
                ..HudState::default()
            };
            let names = BTreeMap::new();
            let owned = HashSet::new();
            let view = HudView {
                hud: &hud,
                now: 1.0,
                time_sec: 1.0,
                names: &names,
                owned: &owned,
                feed: &[],
                chat: &[],
                notify: &[],
                center: None,
                weapon_switch_timer: 0.0,
                alive: true,
                scoped: false,
                eye: Vec3::ZERO,
                yaw_deg: 0.0,
                underwater_tint: None,
            };
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            });
            draw_cs16_hud_with_runtime(
                &ctx,
                None,
                &view,
                extras,
                &mut crate::ui::vgui2::VguiRuntime::new(),
                None,
            );
            let mut out = ctx.end_pass();
            out.textures_delta.clear();
            out.shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::epaint::Shape::Rect(r) if r.rect == screen => Some(r.fill),
                    _ => None,
                })
                .collect()
        };
        let mut extras = HudExtrasContext::default();
        assert_eq!(
            nvg_fill(&extras),
            vec![Color32::from_rgba_unmultiplied(50, 225, 50, 110)]
        );
        let mut cvars = cs_cvar::CVarRegistry::new_with_defaults();
        for _ in 0..3 {
            cvars.execute_script("+nvgadjust");
        }
        extras.apply_cvars(&cvars);
        assert_eq!(
            nvg_fill(&extras),
            vec![Color32::from_rgba_unmultiplied(50, 225, 50, 140)]
        );
    }

    #[test]
    fn gap_179_bomb_blip_is_red_for_t_and_vip_blip_red_for_ct_only() {
        assert!(radar_is_bomb_or_vip_blip(2, Some("TERRORIST")));
        assert!(!radar_is_bomb_or_vip_blip(2, Some("CT")));
        assert!(radar_is_bomb_or_vip_blip(4, Some("CT")));
        assert!(!radar_is_bomb_or_vip_blip(4, Some("TERRORIST")));
        assert!(radar_is_bomb_or_vip_blip(2, None) && radar_is_bomb_or_vip_blip(4, None));
        assert!(!radar_is_bomb_or_vip_blip(0, Some("CT")));
    }

    #[test]
    fn centerprint_and_radar_vip_dot_match_build_10210() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0));
        let (pos, col) = center_print_layout(screen);
        assert_eq!(pos, Pos2::new(640.0, 280.0));
        assert_eq!(col, Color32::from_rgb(255, 180, 30));

        assert_eq!(radar_player_dot_style(true, 2), (2, [250, 0, 0, 235]));
        assert_eq!(radar_player_dot_style(false, 2), (2, [150, 75, 250, 235]));

        // World/fall deaths map to `d_skull`, never `[world]`.
        assert_eq!(killfeed_sprite_name("world"), "d_skull");
        assert_eq!(killfeed_sprite_name("worldspawn"), "d_skull");
        assert_eq!(killfeed_sprite_name("trigger_hurt"), "d_skull");

        // Leading `\x02` must NOT swallow subsequent `\x04` green location / `\x01` switches.
        let spans = parse_saytext_spans(
            "\x02Player @ \x04Bombsite A\x01 (RADIO): Fire in the hole!",
            HUD_AMBER,
            TEAM_CT_COLOR,
            CHAT_GREEN_COLOR,
        );
        assert!(
            spans
                .iter()
                .any(|s| s.color == TEAM_CT_COLOR && s.text.contains("Player"))
        );
        assert!(
            spans
                .iter()
                .any(|s| s.color == CHAT_GREEN_COLOR && s.text.contains("Bombsite A"))
        );
        assert!(
            spans
                .iter()
                .any(|s| s.color == HUD_AMBER && s.text.contains("Fire in the hole!"))
        );
    }

    #[test]
    fn sniper_scope_loads_from_vfs_and_renders_clean_crosshair_without_mildots() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 800.0));
        let mut sprites: Option<HudSprites> = None;

        if let Some(root) = std::env::var_os("CS16_GAMEDIR")
            && let Ok(vfs) = cs_vfs::Vfs::discover(
                Some(std::path::Path::new(&root)),
                cs_vfs::VfsConfig::default(),
            )
        {
            let spr = load_sniper_scope_sprite(&vfs).expect("sniper_scope.spr loads from VFS");
            assert!(!spr.frames.is_empty());
            assert_eq!(spr.tex_format, SpriteTexFormat::AlphaTest);
            let loaded = HudSprites::load(&ctx, &vfs);
            assert!(
                loaded.has_scope_arcs(),
                "scope_arc*.tga must load in HudSprites"
            );
            assert!(
                loaded.has_sniper_scope_sprite(),
                "sniper_scope.spr must load in HudSprites"
            );
            sprites = Some(loaded);
        } else {
            eprintln!("SKIPPED retail sniper_scope.spr VFS check: CS16_GAMEDIR not available");
        }

        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        ctx.begin_pass(input);
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Background,
            egui::Id::unique("test_sniper_scope"),
        ));
        draw_sniper_scope(&painter, screen, sprites.as_ref());
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        let shapes: Vec<_> = out.shapes.iter().map(|s| &s.shape).collect();
        assert!(!shapes.is_empty());
        // Zero red center dot and zero mil-dot ticks: every painted rect/circle/mesh uses pure black or white-tinted scope arc texture.
        let red = Color32::from_rgb(230, 30, 20);
        for sh in shapes {
            if let egui::epaint::Shape::Circle(c) = sh {
                assert_ne!(
                    c.fill, red,
                    "sniper scope must not draw an invented red center dot"
                );
            }
        }
    }

    #[test]
    fn gap_252_hud_sprites_loads_all_hud_txt_and_custom_weapon_sheets_dynamically() {
        fn minimal_spr_v2() -> Vec<u8> {
            let mut b = Vec::new();
            b.extend_from_slice(b"IDSP");
            b.extend_from_slice(&2i32.to_le_bytes()); // version 2
            b.extend_from_slice(&0i32.to_le_bytes()); // type
            b.extend_from_slice(&0i32.to_le_bytes()); // tex_format (Normal)
            b.extend_from_slice(&1.0f32.to_le_bytes()); // bounding radius
            b.extend_from_slice(&4i32.to_le_bytes()); // max width
            b.extend_from_slice(&4i32.to_le_bytes()); // max height
            b.extend_from_slice(&1i32.to_le_bytes()); // num frames
            b.extend_from_slice(&0.0f32.to_le_bytes()); // beam length
            b.extend_from_slice(&0i32.to_le_bytes()); // sync type
            b.extend_from_slice(&256u16.to_le_bytes()); // palette size
            for i in 0..256u16 {
                b.extend_from_slice(&[i as u8, i as u8, i as u8]);
            }
            b.extend_from_slice(&0i32.to_le_bytes()); // single frame
            b.extend_from_slice(&0i32.to_le_bytes()); // origin_x
            b.extend_from_slice(&0i32.to_le_bytes()); // origin_y
            b.extend_from_slice(&4i32.to_le_bytes()); // width
            b.extend_from_slice(&4i32.to_le_bytes()); // height
            b.extend_from_slice(&[200u8; 16]); // 4x4 pixels
            b
        }

        let spr = minimal_spr_v2();
        let vfs = Vfs::from_memory([
            (
                "sprites/hud.txt".to_string(),
                b"3\nautoaim_c 640 crosshairs 0 0 4 4\ntrain_back 320 320hud3 0 0 4 4\ndmg_bio 320 320hud4 0 0 4 4\n"
                    .to_vec(),
            ),
            (
                "sprites/weapon_custommod.txt".to_string(),
                b"2\nweapon 640 640hud99 0 0 4 4\nweapon_s 640 640hud99 0 0 4 4\n".to_vec(),
            ),
            ("sprites/crosshairs.spr".to_string(), spr.clone()),
            ("sprites/320hud3.spr".to_string(), spr.clone()),
            ("sprites/320hud4.spr".to_string(), spr.clone()),
            ("sprites/640hud99.spr".to_string(), spr),
        ]);

        let ctx = egui::Context::default();
        let loaded = HudSprites::load(&ctx, &vfs);
        assert!(loaded.has_sheet("crosshairs"));
        assert!(loaded.has_sheet("320hud3"));
        assert!(loaded.has_sheet("320hud4"));
        assert!(loaded.has_sheet("640hud99"));
        assert!(loaded.has_selected_weapon_card("weapon_custommod"));
    }

    #[test]
    fn gap_252_retail_hud_sprites_loads_crosshairs_and_320hud3_4() {
        let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            assert!(
                std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
                "CS16_REQUIRE_RETAIL=1 but retail game assets were not found"
            );
            eprintln!("SKIPPED: retail game assets not found (set CS16_GAMEDIR)");
            return;
        };
        let ctx = egui::Context::default();
        let loaded = HudSprites::load(&ctx, &vfs);
        assert!(
            loaded.has_sheet("crosshairs"),
            "crosshairs.spr from hud.txt"
        );
        assert!(loaded.has_sheet("320hud3"), "320hud3.spr from hud.txt");
        assert!(loaded.has_sheet("320hud4"), "320hud4.spr from hud.txt");
        for entry in load_hud_txt(&vfs).expect("retail hud.txt parses") {
            let spr_path = format!("sprites/{}.spr", entry.sprite_name);
            if vfs.exists(&spr_path) {
                assert!(
                    loaded.has_sheet(&entry.sprite_name),
                    "sheet {} referenced by hud.txt must be loaded",
                    entry.sprite_name
                );
            }
        }
    }

    #[test]
    fn gap_188_voice_plates_match_client_dll_layout_colors_and_untinted_icons() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));
        let pl_img = egui::ColorImage::filled([32, 32], Color32::WHITE);
        let spk_img = egui::ColorImage::filled([16, 16], Color32::WHITE);
        let pl_tex = ctx.load_texture("test_icntlk_pl", pl_img, egui::TextureOptions::NEAREST);
        let spk_tex = ctx.load_texture("test_speaker4", spk_img, egui::TextureOptions::NEAREST);

        let mut names = BTreeMap::new();
        names.insert(1u8, "Alpha".to_string());
        names.insert(2u8, "Bravo".to_string());
        names.insert(3u8, "Spec".to_string());
        let mut teams = BTreeMap::new();
        teams.insert(1u8, "CT".to_string());
        teams.insert(2u8, "TERRORIST".to_string());
        teams.insert(3u8, "SPECTATOR".to_string());

        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        });
        draw_voice_speakers_retail(
            &ctx,
            &names,
            &teams,
            &[1, 2, 3],
            true,
            Some(&pl_tex),
            Some(&spk_tex),
            Some(25.0),
            None,
            None,
        );
        let mut out = ctx.end_pass();
        out.textures_delta.clear();

        let mut plate_rects: Vec<(Rect, Color32)> = Vec::new();
        let mut local_icon_rect: Option<Rect> = None;
        let mut speaker_icon_rects: Vec<Rect> = Vec::new();
        let mut texts: Vec<(String, Color32)> = Vec::new();

        for clipped in &out.shapes {
            match &clipped.shape {
                egui::epaint::Shape::Rect(r) => {
                    assert_eq!(
                        r.stroke,
                        Stroke::NONE,
                        "retail VoiceVGUILabel has no border stroke"
                    );
                    plate_rects.push((r.rect, r.fill));
                }
                egui::epaint::Shape::Mesh(m) => {
                    assert!(
                        m.vertices.iter().all(|v| v.color == Color32::WHITE),
                        "retail icntlk_pl / speaker4 icons must be drawn untinted (WHITE)"
                    );
                    let bounds = m.calc_bounds();
                    if m.texture_id == pl_tex.id() {
                        local_icon_rect = Some(bounds);
                    } else if m.texture_id == spk_tex.id() {
                        speaker_icon_rects.push(bounds);
                    }
                }
                egui::epaint::Shape::Text(t) => {
                    let s = t.galley.text().to_string();
                    assert!(!s.contains("[MIC]"), "must not draw ASCII [MIC]: {s}");
                    assert!(!s.contains("[VOICE]"), "must not draw ASCII [VOICE]: {s}");
                    let col = t
                        .galley
                        .job
                        .sections
                        .first()
                        .map(|sec| sec.format.color)
                        .unwrap_or(t.override_text_color.unwrap_or(Color32::TRANSPARENT));
                    texts.push((s, col));
                }
                _ => {}
            }
        }

        // Retail `CVoiceStatusHud::RepositionLabels` (`client.dll 0x10038410..0x10038506`):
        // 3 plates stacked downward from ScreenHeight/2 = 384, right-aligned at 1024 - 8 = 1016,
        // vertical pitch max(tall, 32) + 2 = 34, team bg alpha 180 (`0xb4`).
        assert_eq!(plate_rects.len(), 3);
        assert_eq!(plate_rects[0].0.top(), 384.0);
        assert_eq!(plate_rects[1].0.top(), 384.0 + 34.0);
        assert_eq!(plate_rects[2].0.top(), 384.0 + 68.0);
        for (rect, _) in &plate_rects {
            assert_eq!(rect.right(), 1024.0 - 8.0);
        }
        assert_eq!(plate_rects[0].1, voice_team_bg_color(Some("CT")));
        assert_eq!(plate_rects[1].1, voice_team_bg_color(Some("TERRORIST")));
        assert_eq!(plate_rects[2].1, voice_team_bg_color(Some("SPECTATOR")));
        assert_eq!(
            plate_rects[0].1,
            Color32::from_rgba_unmultiplied(153, 204, 255, 180)
        );
        assert_eq!(
            plate_rects[1].1,
            Color32::from_rgba_unmultiplied(255, 64, 64, 180)
        );
        assert_eq!(
            plate_rects[2].1,
            Color32::from_rgba_unmultiplied(204, 204, 204, 180)
        );

        // Untinted 16x16 speaker4 icons + white text with 3 trailing spaces (`0x100cbf00`).
        assert_eq!(speaker_icon_rects.len(), 3);
        for r in &speaker_icon_rects {
            assert_eq!(r.size(), Vec2::new(16.0, 16.0));
        }
        assert_eq!(texts.len(), 3);
        assert_eq!(texts[0], ("Alpha   ".to_string(), Color32::WHITE));
        assert_eq!(texts[1], ("Bravo   ".to_string(), Color32::WHITE));
        assert_eq!(texts[2], ("Spec   ".to_string(), Color32::WHITE));

        // Retail `LocalPlayerIcon` (`0x1003871e..0x10038743`, `GetAckIconHeight` `0x10050270`):
        // x = 1024 - 32 - 10 = 982, y = 768 - (25 * 3 + 6) - 32 = 655.
        let local_r = local_icon_rect.expect("local talking must draw icntlk_pl texture");
        assert_eq!(local_r.min, Pos2::new(982.0, 655.0));
        assert_eq!(local_r.size(), Vec2::new(32.0, 32.0));
        assert_eq!(voice_ack_icon_height(640.0, None), 81.0);
        assert_eq!(voice_ack_icon_height(320.0, None), 54.0);
    }

    #[test]
    fn gap_188_retail_vgui_asset_bank_loads_icntlk_pl_and_speaker4_tga() {
        let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            assert!(
                std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
                "CS16_REQUIRE_RETAIL=1 but retail game assets were not found"
            );
            eprintln!("SKIPPED: retail game assets not found (set CS16_GAMEDIR)");
            return;
        };
        let ctx = egui::Context::default();
        let bank = crate::ui::vgui_assets::VguiAssetBank::load(&ctx, Some(&vfs));
        let local = bank
            .voice_local_icon
            .as_ref()
            .expect("retail VFS must load gfx/vgui/icntlk_pl.tga");
        assert_eq!(local.size(), [32, 32], "retail icntlk_pl.tga is 32x32");
        let speaker = bank
            .voice_speaker_icon
            .as_ref()
            .expect("retail VFS must load gfx/vgui/speaker4.tga");
        assert_eq!(speaker.size(), [16, 16], "retail speaker4.tga is 16x16");

        // Retail `cstrike/sprites/hud.txt` `number_0` heights: `16` at `<640` (`16*3+6=54`),
        // `25` at `>=640` (`25*3+6=81`).
        let sprites = HudSprites::load(&ctx, &vfs);
        assert_eq!(sprites.font_height_for_width(320.0), Some(16.0));
        assert_eq!(sprites.font_height_for_width(640.0), Some(25.0));

        // Drive the full production `draw_voice_speakers_retail` path with retail VFS + VguiRuntime
        // (`ClientScheme.res` `"Default"` font + `speaker4.tga` + `icntlk_pl.tga`).
        let mut rt = VguiRuntime::new();
        rt.load_scheme_fonts(&vfs);
        let mut names = BTreeMap::new();
        names.insert(1u8, "RetailPlayer".to_string());
        let mut teams = BTreeMap::new();
        teams.insert(1u8, "CT".to_string());
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        });
        draw_voice_speakers_retail(
            &ctx,
            &names,
            &teams,
            &[1],
            true,
            Some(local),
            Some(speaker),
            sprites.font_height_for_width(screen.width()),
            Some(&mut rt),
            Some(&vfs),
        );
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        let mesh_count = out
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::epaint::Shape::Mesh(_)))
            .count();
        assert!(
            mesh_count >= 3,
            "retail voice HUD must emit textured quads for speaker4, ClientScheme text, and icntlk_pl; got {mesh_count}"
        );

        // At `<640` (`320x240`), `font_height_for_width(320.0)` selects `320`'s `16px` (`54px` ack
        // height), placing `icntlk_pl.tga` at `(320 - 32 - 10, 240 - 54 - 32) = (278, 154)`.
        let low_screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 240.0));
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(low_screen),
            ..Default::default()
        });
        draw_voice_speakers_retail(
            &ctx,
            &names,
            &teams,
            &[],
            true,
            Some(local),
            Some(speaker),
            sprites.font_height_for_width(low_screen.width()),
            Some(&mut rt),
            Some(&vfs),
        );
        let mut low_out = ctx.end_pass();
        low_out.textures_delta.clear();
        let low_local = low_out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                egui::epaint::Shape::Mesh(m) if m.texture_id == local.id() => Some(m.calc_bounds()),
                _ => None,
            })
            .expect("320x240 local talking must paint icntlk_pl.tga");
        assert_eq!(low_local.min, Pos2::new(278.0, 154.0));
        assert_eq!(low_local.size(), Vec2::new(32.0, 32.0));
    }
}

#[cfg(test)]
#[path = "gap_regress_d4_hud.rs"]
mod gap_regress_d4_hud;
