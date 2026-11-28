//! Additional authentic CS 1.6 HUD modules driven by Protocol 48 user messages:
//! - Map overviews (`overviews/<map>.txt` + `overviews/<map>.bmp` green chromakey)
//! - Target status bar (`StatusText` / `StatusValue` + `hud_centerid`)
//! - Directional `Damage` chevrons + left-margin `dmg_*` hazard icons
//! - `WeaponList`-driven weapon buckets + `hud_fastswitch`
//! - `titles.txt` / `HudText` / `HudTextArgs` + `TE_TEXTMESSAGE` AMX HUD/DHUD FX (`0` fade, `1` flicker, `2` typewriter)

use std::collections::{BTreeMap, HashSet};

use cs_assets::scheme::{LocalizationTable, load_overview_image_rgba};
use cs_assets::vgui_scripts::{OverviewSpec, TitlesTable};
use cs_clientcore::HudState;
use cs_clientcore::hud::DamageState;
use egui::{Color32, Pos2, Rect, Stroke, TextureHandle, Vec2};
use glam::Vec3;

/// Damage bitflags (`const.h` / ReGameDLL `DMG_*`).
pub const DMG_CRUSH: u32 = 1 << 0;
pub const DMG_BURN: u32 = 1 << 3;
pub const DMG_FREEZE: u32 = 1 << 4;
pub const DMG_SHOCK: u32 = 1 << 8;
pub const DMG_DROWN: u32 = 1 << 14;
pub const DMG_NERVEGAS: u32 = 1 << 16;
pub const DMG_POISON: u32 = 1 << 17;
pub const DMG_RADIATION: u32 = 1 << 18;
pub const DMG_ACID: u32 = 1 << 20;
pub const DMG_SLOWBURN: u32 = 1 << 21;
pub const DMG_SLOWFREEZE: u32 = 1 << 22;

#[derive(Clone)]
pub struct OverviewMapTex {
    pub spec: OverviewSpec,
    pub texture: TextureHandle,
}

impl OverviewMapTex {
    pub fn load(ctx: &egui::Context, vfs: &cs_vfs::Vfs, map_name: &str) -> Option<Self> {
        let spec = OverviewSpec::load(vfs, map_name)?;
        if spec.image.is_empty() {
            return None;
        }
        let img = load_overview_image_rgba(vfs, &spec.image).ok()?;
        let col = egui::ColorImage::from_rgba_unmultiplied(
            [img.width as usize, img.height as usize],
            &img.rgba,
        );
        let texture = ctx.load_texture(
            format!("cs16_overview_{map_name}"),
            col,
            egui::TextureOptions::LINEAR,
        );
        Some(Self { spec, texture })
    }
}

/// The `PAUSED` picture of `gfx.wad` that the engine's `SCR_DrawPause` draws while the server is
/// paused (`cl.paused`, `svc_setpause`).
#[derive(Clone)]
pub struct PausedPlaque {
    pub texture: TextureHandle,
    pub size: [usize; 2],
}

impl PausedPlaque {
    /// Reads `gfx.wad` and uploads its `PAUSED` picture. `None` when the game files have none.
    pub fn load(ctx: &egui::Context, vfs: &cs_vfs::Vfs) -> Option<Self> {
        let wad = cs_assets::wad::WadArchive::parse(vfs.read_bytes("gfx.wad").ok()?).ok()?;
        let pic = wad.decode_pic("PAUSED").ok()??;
        let size = [pic.width as usize, pic.height as usize];
        let image = egui::ColorImage::from_rgba_unmultiplied(size, &pic.rgba);
        let texture = ctx.load_texture("cs16_paused", image, egui::TextureOptions::NEAREST);
        Some(Self { texture, size })
    }

    /// Where the picture goes on a screen of `screen`: the middle, 24 pixels above the
    /// vertical centre (`Draw_Pic((width - w) / 2, (height - 48 - h) / 2)`).
    pub fn rect(&self, screen: Rect) -> Rect {
        let (w, h) = (self.size[0] as f32, self.size[1] as f32);
        let min = Pos2::new(
            (screen.min.x + (screen.width() - w) * 0.5).floor(),
            (screen.min.y + (screen.height() - 48.0 - h) * 0.5).floor(),
        );
        Rect::from_min_size(min, Vec2::new(w, h))
    }

    /// `SCR_DrawPause`: draws the picture over `screen` through `painter`.
    pub fn paint(&self, painter: &egui::Painter, screen: Rect) {
        painter.image(
            self.texture.id(),
            self.rect(screen),
            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
            Color32::WHITE,
        );
    }
}

/// Format GoldSrc `StatusText` (e.g. `"1 %c1: %p2\n2 %h: %i3%%"` or `"1 : %p2\n2 : Health: %i1%%"`)
/// using `StatusValue` indices.
///
/// Returns `(color_kind, formatted_text)` where `color_kind` is:
/// - `1`: CT target (`[153, 204, 255]`)
/// - `2`: Terrorist target (`[255, 64, 64]`)
/// - `3`: Hostage (`[100, 230, 100]`)
/// - `4`: VIP target (`[255, 220, 60]`)
/// - `0`: fallback HUD amber
pub fn format_status_bar(
    state: &HudState,
    names: &BTreeMap<u8, String>,
    loc: Option<&LocalizationTable>,
) -> Option<(u8, String)> {
    let (_, raw_fmt) = state.status_text.iter().next()?;
    let resolved_fmt = if raw_fmt.contains('#')
        && let Some(l) = loc
    {
        l.resolve_inline(raw_fmt, None)
    } else {
        raw_fmt.clone()
    };
    let trimmed = resolved_fmt.trim();
    if trimmed.is_empty() {
        return None;
    }
    let resolve_lbl = |key: &'static str, fallback: &'static str| -> &str {
        match loc.map(|l| l.resolve(key)) {
            Some(s) if !s.is_empty() && !s.starts_with('#') => s,
            _ => fallback,
        }
    };
    let team_id = state.status_values.get(&1).copied().unwrap_or(0);
    // GoldSrc `CHudStatusBar::ParseStatusString` clears the target ID bar when
    // `StatusValue(1, 0)` (no player under crosshair) or `%pN` resolves to slot 0.
    if (trimmed.contains("%c") || trimmed.contains("%p")) && team_id <= 0 {
        return None;
    }
    let mut target_slot1: Option<u8> = None;
    let mut lines_out = Vec::new();
    for raw_line in trimmed.split(['\n', '\r']) {
        let mut line = raw_line.trim_start();
        // GoldSrc StatusText prefixes lines with `"1 "` / `"2 "` alignment/line indices.
        if let Some(first) = line.chars().next()
            && first.is_ascii_digit()
            && line.chars().nth(1).is_some_and(|c| c == ' ' || c == '\t')
        {
            line = line[2..].trim_start();
        }
        if line.is_empty() {
            continue;
        }
        let mut out = String::new();
        let chars: Vec<char> = line.chars().collect();
        let mut i = 0usize;
        let mut missing_target = false;
        while i < chars.len() {
            if chars[i] == '%' && i + 1 < chars.len() {
                let kind = chars[i + 1];
                if kind == '%' {
                    out.push('%');
                    i += 2;
                    continue;
                }
                let idx = chars
                    .get(i + 2)
                    .and_then(|c| c.to_digit(10))
                    .map(|d| d as u8);
                let val = idx.and_then(|n| state.status_values.get(&n).copied());
                match kind {
                    'p' => {
                        if let Some(slot1) = val.filter(|&v| v > 0) {
                            target_slot1 = u8::try_from(slot1).ok();
                            let slot0 = (slot1 - 1) as u8;
                            let name = names
                                .get(&slot0)
                                .cloned()
                                .unwrap_or_else(|| format!("Player #{slot1}"));
                            out.push_str(&name);
                        } else {
                            missing_target = true;
                        }
                        i += if idx.is_some() { 3 } else { 2 };
                        continue;
                    }
                    'c' => {
                        let lbl = match val.unwrap_or(team_id) {
                            1 => resolve_lbl("#Cstrike_Status_Friend", "Friend"),
                            2 => resolve_lbl("#Cstrike_Status_Enemy", "Enemy"),
                            3 => resolve_lbl("#Cstrike_Status_Hostage", "Hostage"),
                            _ => "",
                        };
                        out.push_str(lbl);
                        i += if idx.is_some() { 3 } else { 2 };
                        continue;
                    }
                    'i' => {
                        out.push_str(&val.unwrap_or(0).to_string());
                        i += if idx.is_some() { 3 } else { 2 };
                        continue;
                    }
                    'h' => {
                        out.push_str(resolve_lbl("#Cstrike_Status_Health", "Health"));
                        i += if idx.is_some() { 3 } else { 2 };
                        continue;
                    }
                    _ => {}
                }
            }
            out.push(chars[i]);
            i += 1;
        }
        if missing_target {
            return None;
        }
        let clean = out.trim();
        if !clean.is_empty() {
            lines_out.push(clean.to_string());
        }
    }
    let clean = lines_out.join("\n");
    if clean.is_empty() {
        return None;
    }
    // Color by target's actual team (`CT` blue, `TERRORIST` red, VIP yellow, Hostage green).
    let color_kind = if team_id == 3 {
        3
    } else if let Some(slot1) = target_slot1
        && let Some(player) = state.players.get(&slot1)
    {
        if (player.attrib & 4) != 0 {
            4
        } else if player.team.eq_ignore_ascii_case("CT") {
            1
        } else if player.team.eq_ignore_ascii_case("TERRORIST") {
            2
        } else {
            team_id.max(0) as u8
        }
    } else {
        team_id.max(0) as u8
    };
    Some((color_kind, clean))
}

/// Active directional damage intensities `[front, right, back, left]` in `0.0..=1.0`.
pub fn compute_damage_quadrants(
    history: &std::collections::VecDeque<(DamageState, f64)>,
    eye: Vec3,
    yaw_deg: f32,
    now: f64,
) -> [f32; 4] {
    let mut quads = [0.0f32; 4];
    let yaw = yaw_deg.to_radians();
    let fwd = Vec3::new(yaw.cos(), yaw.sin(), 0.0);
    let right = Vec3::new(yaw.sin(), -yaw.cos(), 0.0);
    for (dmg, started) in history {
        let age = (now - *started) as f32;
        if !(0.0..=1.5).contains(&age) {
            continue;
        }
        let fade = 1.0 - (age / 1.5);
        let dir = (dmg.origin - eye).with_z(0.0);
        if dir.length_squared() < 1.0 {
            continue;
        }
        let d = dir.normalize();
        let f_dot = d.dot(fwd);
        let r_dot = d.dot(right);
        if f_dot > 0.35 {
            quads[0] = quads[0].max(fade);
        }
        if r_dot > 0.35 {
            quads[1] = quads[1].max(fade);
        }
        if f_dot < -0.35 {
            quads[2] = quads[2].max(fade);
        }
        if r_dot < -0.35 {
            quads[3] = quads[3].max(fade);
        }
    }
    quads
}

/// `giDmgFlags` (`client.dll` `0x101063a4`, 12 dwords): the damage mask that selects each slot of
/// the `CHudHealth` hazard-icon array. Slot `i` is drawn with sprite index
/// `m_HUD_dmg_bio + i`, where `m_HUD_dmg_bio = GetSpriteIndex("dmg_bio") + 1`
/// (`0x1004fc6b`; draw loop `0x1004e070`, message handler `0x1004f6a0`).
pub const DMG_ICON_FLAGS: [u32; 12] = [
    DMG_POISON,                  // 0x00020000
    DMG_ACID,                    // 0x00100000
    DMG_FREEZE | DMG_SLOWFREEZE, // 0x00400010
    DMG_DROWN,                   // 0x00004000
    DMG_BURN | DMG_SLOWBURN,     // 0x00200008
    DMG_NERVEGAS,                // 0x00010000
    DMG_RADIATION,               // 0x00040000
    DMG_SHOCK,                   // 0x00000100
    0x4000_0000,                 // DMG_CALTROP
    0x0080_0000,                 // DMG_TRANQ
    0x0000_0200,                 // DMG_CONCUSS
    0x8000_0000,                 // DMG_HALLUC
];

/// Hazard slots (indices into [`DMG_ICON_FLAGS`]) whose mask intersects `bits`, in slot order.
pub fn damage_hazard_slots(bits: u32) -> Vec<usize> {
    DMG_ICON_FLAGS
        .iter()
        .enumerate()
        .filter(|&(_, &f)| bits & f != 0)
        .map(|(i, _)| i)
        .collect()
}

/// Sprite name retail draws for hazard `slot`: the entry `slot` places after `dmg_bio` in the
/// `hud.txt` rows of the active resolution (`ordered_names`, file order, as `GetSpriteIndex`
/// sees them). `dmg_bio` itself is never drawn, and a slot that runs past the end of the list
/// (retail reads out of range there) draws nothing.
pub fn damage_icon_sprite_name(ordered_names: &[String], slot: usize) -> Option<&str> {
    let base = ordered_names.iter().position(|n| n == "dmg_bio")? + 1;
    ordered_names.get(base + slot).map(String::as_str)
}

/// GoldSrc weapon selection bucket sound cues (`CHudAmmo` `wpn_*.wav`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeaponBucketSound {
    HudOn,
    MoveSelect,
    Select,
    DenySelect,
    /// `CHudAmmo::UserCmd_Close` (`cancelselect`) and `+attack2`: the selector is dismissed.
    HudOff,
}

impl WeaponBucketSound {
    pub fn vfs_path(self) -> &'static str {
        match self {
            Self::HudOn => "common/wpn_hudon.wav",
            Self::MoveSelect => "common/wpn_moveselect.wav",
            Self::Select => "common/wpn_select.wav",
            Self::DenySelect => "common/wpn_denyselect.wav",
            Self::HudOff => "common/wpn_hudoff.wav",
        }
    }
}

/// Weapon bucket selector state (`WeaponList` + `hud_fastswitch` 0/1/2 confirm).
#[derive(Debug, Clone, Default)]
pub struct WeaponBucketState {
    pub active_slot: Option<u8>,
    pub highlighted_weapon_id: Option<u8>,
    pub timer_sec: f32,
}

impl WeaponBucketState {
    pub fn on_slot_press(
        &mut self,
        hud: &HudState,
        owned: &HashSet<u8>,
        slot: u8,
        fastswitch: bool,
    ) -> Option<String> {
        let mode = if fastswitch { 1 } else { 0 };
        self.on_slot_press_mode(hud, owned, slot, mode).0
    }

    /// Authentic CS 1.6 `CHudAmmo::SlotInput`:
    /// - `hud_fastswitch 0`: always opens/cycles the top bucket bar (`active_slot = Some(slot)`)
    ///   and requires `MOUSE1` (`confirm_selection`) to equip.
    /// - `hud_fastswitch 1`: equips immediately WITHOUT opening the top bar when the slot has 1
    ///   weapon; opens/cycles the top bucket bar when the slot holds multiple weapons (e.g. grenades).
    /// - `hud_fastswitch >= 2`: always equips immediately WITHOUT opening the top bar.
    pub fn on_slot_press_mode(
        &mut self,
        hud: &HudState,
        owned: &HashSet<u8>,
        slot: u8,
        fastswitch_mode: i32,
    ) -> (Option<String>, Option<WeaponBucketSound>) {
        let mut slot_weapons: Vec<_> = hud
            .weapons
            .values()
            .filter(|w| w.slot + 1 == slot && owned.contains(&w.weapon_id))
            .collect();
        slot_weapons.sort_by_key(|w| w.position);
        if slot_weapons.is_empty() {
            return (None, Some(WeaponBucketSound::DenySelect));
        }
        let was_open = self.active_slot.is_some();
        let next_w = match self
            .highlighted_weapon_id
            .filter(|_| self.active_slot == Some(slot))
        {
            Some(cur_id) => {
                let pos = slot_weapons
                    .iter()
                    .position(|w| w.weapon_id == cur_id)
                    .map_or(0, |i| (i + 1) % slot_weapons.len());
                slot_weapons[pos]
            }
            None => {
                let cur_active = hud.current_weapon.map(|c| c.weapon_id);
                if let Some(cur_idx) =
                    cur_active.and_then(|id| slot_weapons.iter().position(|w| w.weapon_id == id))
                {
                    if slot_weapons.len() > 1 {
                        slot_weapons[(cur_idx + 1) % slot_weapons.len()]
                    } else {
                        slot_weapons[0]
                    }
                } else {
                    slot_weapons[0]
                }
            }
        };
        let immediate = fastswitch_mode >= 2 || (fastswitch_mode == 1 && slot_weapons.len() == 1);
        if immediate {
            self.active_slot = None;
            self.highlighted_weapon_id = Some(next_w.weapon_id);
            self.timer_sec = 0.0;
            (Some(next_w.name.clone()), Some(WeaponBucketSound::Select))
        } else {
            self.active_slot = Some(slot);
            self.highlighted_weapon_id = Some(next_w.weapon_id);
            self.timer_sec = 2.5;
            let snd = if was_open {
                WeaponBucketSound::MoveSelect
            } else {
                WeaponBucketSound::HudOn
            };
            (None, Some(snd))
        }
    }

    pub fn confirm_selection(&mut self, hud: &HudState) -> Option<String> {
        let id = self.highlighted_weapon_id?;
        self.active_slot = None;
        self.timer_sec = 0.0;
        hud.weapons.get(&id).map(|w| w.name.clone())
    }

    pub fn close(&mut self) {
        self.active_slot = None;
        self.timer_sec = 0.0;
    }

    /// `cancelselect` / `+attack2` while the selector is open: dismisses it and returns the
    /// `wpn_hudoff.wav` cue; `None` (nothing to cancel) when it was not open.
    pub fn cancel(&mut self) -> Option<WeaponBucketSound> {
        self.active_slot?;
        self.close();
        Some(WeaponBucketSound::HudOff)
    }

    pub fn step(&mut self, dt: f32) {
        self.timer_sec = (self.timer_sec - dt).max(0.0);
        if self.timer_sec <= 0.0 {
            self.active_slot = None;
        }
    }
}

/// Retail `CHudTextMessage` scan-out (effect `2`): character `i` (0-based) appears once
/// `(i + 1) * fadein` seconds have elapsed (client.dll scans one character per `fadein`, the
/// `0.01s` default), so the whole line is written after `fadein * len`.
fn typewriter_write_secs(len: usize, fadein: f32) -> f32 {
    fadein.max(0.0) * len as f32
}

/// Amount (`0..=1`) of `color2` mixed into scan-out character `index`: a freshly written
/// character is pure `color2` and settles to `color1` over `fxtime` seconds.
pub fn typewriter_char_blend(index: usize, fadein: f32, fxtime: f32, elapsed: f32) -> f32 {
    let delta = elapsed - (index as f32 + 1.0) * fadein.max(0.0);
    if delta < 0.0 || fxtime <= 0.0 || delta > fxtime {
        0.0
    } else {
        1.0 - delta / fxtime
    }
}

/// Evaluate AMX `TE_TEXTMESSAGE` / `HudText` effect (`0` fade, `1` flicker, `2` scan-out).
pub fn evaluate_dhud_text_fx(
    text: &str,
    effect: u8,
    fadein: f32,
    hold: f32,
    fadeout: f32,
    _fxtime: f32,
    elapsed: f32,
) -> Option<(String, f32, bool)> {
    if elapsed < 0.0 {
        return None;
    }
    if effect == 2 {
        let count = text.chars().count();
        let total_write = typewriter_write_secs(count, fadein);
        let total = total_write + hold + fadeout;
        if elapsed >= total {
            return None;
        }
        let shown = if elapsed < total_write {
            ((elapsed / fadein.max(f32::MIN_POSITIVE)).floor() as usize).min(count)
        } else {
            count
        };
        let alpha = if elapsed > total_write + hold && fadeout > 0.0 {
            1.0 - ((elapsed - total_write - hold) / fadeout).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let sliced: String = text.chars().take(shown).collect();
        return Some((sliced, alpha, elapsed < total_write));
    }
    let total = fadein + hold + fadeout;
    if elapsed >= total {
        return None;
    }
    let mut alpha = if elapsed < fadein && fadein > 0.0 {
        (elapsed / fadein).clamp(0.0, 1.0)
    } else if elapsed < fadein + hold {
        1.0
    } else if fadeout > 0.0 {
        1.0 - ((elapsed - fadein - hold) / fadeout).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if effect == 1 && ((elapsed * 16.0).sin() > 0.4) {
        alpha *= 0.45;
    }
    Some((text.to_string(), alpha, false))
}

/// Screen position of world `xy` on an overview image drawn into `rect`. `screen_aspect` is the
/// real screen width / height (retail `DrawOverviewLayer` places the image by the screen aspect,
/// not by the aspect of the rect it is shown in).
pub fn overview_marker_pos(
    rect: Rect,
    spec: &cs_assets::vgui_scripts::OverviewSpec,
    screen_aspect: f32,
    xy: [f32; 2],
) -> Pos2 {
    let uv = spec.world_to_overview_uv_aspect(xy, screen_aspect);
    Pos2::new(
        rect.left() + uv[0].clamp(0.02, 0.98) * rect.width(),
        rect.top() + uv[1].clamp(0.02, 0.98) * rect.height(),
    )
}

/// Render full-screen or spectator map overview (`overviews/<map>.txt` + `.bmp`) with player/bomb/hostage markers.
#[allow(clippy::too_many_arguments)]
pub fn draw_overview_map(
    painter: &egui::Painter,
    rect: Rect,
    screen_aspect: f32,
    ov: &OverviewMapTex,
    hud: &HudState,
    local_eye: Vec3,
    local_yaw_deg: f32,
    draw_cones: bool,
    draw_names: bool,
    names: &BTreeMap<u8, String>,
) {
    painter.rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(10, 14, 10, 210));
    painter.image(
        ov.texture.id(),
        rect,
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );

    let to_screen =
        |xy: [f32; 2]| -> Pos2 { overview_marker_pos(rect, &ov.spec, screen_aspect, xy) };

    for (&slot, &pos) in &hud.radar {
        let p = to_screen([pos.x, pos.y]);
        painter.circle_filled(p, 4.0, Color32::from_rgb(130, 220, 255));
        if draw_names && let Some(name) = names.get(&slot.saturating_sub(1)) {
            crate::ui::vgui2::fallback_text::paint(
                painter,
                painter.ctx(),
                egui::Align2::LEFT_CENTER,
                p + Vec2::new(6.0, -4.0),
                name,
                11.0,
                Color32::WHITE,
            );
        }
    }
    for (flag, pos) in hud.hostages.values() {
        let col = if *flag == 0 {
            Color32::from_rgb(255, 60, 60)
        } else {
            Color32::from_rgb(110, 175, 255)
        };
        painter.circle_filled(to_screen([pos.x, pos.y]), 4.0, col);
    }
    if let Some((pos, _)) = hud.bomb {
        painter.rect_filled(
            Rect::from_center_size(to_screen([pos.x, pos.y]), Vec2::splat(7.0)),
            0.0,
            Color32::from_rgb(255, 48, 32),
        );
    }

    let me = to_screen([local_eye.x, local_eye.y]);
    painter.circle_filled(me, 4.5, Color32::from_rgb(255, 210, 60));
    if draw_cones {
        let rad = local_yaw_deg.to_radians();
        let dir = Vec2::new(rad.cos(), -rad.sin()) * 26.0;
        painter.line_segment(
            [me, me + dir],
            Stroke::new(1.5, Color32::from_rgb(255, 220, 80)),
        );
    }
}

/// Format localized tutor/hint text from `HudText` / `HudTextArgs` using `titles.txt` + `LocalizationTable`.
pub fn format_hud_text_entry(
    raw: &str,
    args: &[String],
    titles: Option<&TitlesTable>,
    loc: Option<&LocalizationTable>,
) -> String {
    let base = titles
        .and_then(|t| t.get(raw))
        .map(|e| e.text.as_str())
        .unwrap_or(raw);
    crate::hudtext::format_message_with_titles(base, args, loc, titles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_264_scanout_uses_fadein_per_char_not_fxtime() {
        // fadein 0.01s per char, fxtime 0.25s trail: 5 chars are all out after 0.05s, not 1.25s.
        let (t, _, typing) =
            evaluate_dhud_text_fx("Hello", 2, 0.01, 1.0, 1.0, 0.25, 0.035).unwrap();
        assert_eq!(t, "Hel");
        assert!(typing);
        let (t, _, typing) = evaluate_dhud_text_fx("Hello", 2, 0.01, 1.0, 1.0, 0.25, 0.06).unwrap();
        assert_eq!(t, "Hello");
        assert!(!typing);
        // Held, then faded out, then expired at fadein*len + hold + fadeout.
        let (_, a, _) = evaluate_dhud_text_fx("Hello", 2, 0.01, 1.0, 1.0, 0.25, 1.55).unwrap();
        assert!((a - 0.5).abs() < 0.01);
        assert!(evaluate_dhud_text_fx("Hello", 2, 0.01, 1.0, 1.0, 0.25, 2.06).is_none());
    }

    #[test]
    fn gap_264_scanout_trail_blends_color2_to_color1_over_fxtime() {
        // Char 0 appears at t=0.01: pure color2, halfway through fxtime half, then color1.
        assert!((typewriter_char_blend(0, 0.01, 0.25, 0.01) - 1.0).abs() < 1e-5);
        assert!((typewriter_char_blend(0, 0.01, 0.25, 0.135) - 0.5).abs() < 1e-4);
        assert_eq!(typewriter_char_blend(0, 0.01, 0.25, 0.30), 0.0);
        // Not yet written -> no blend; later chars start later.
        assert_eq!(typewriter_char_blend(3, 0.01, 0.25, 0.02), 0.0);
        assert!((typewriter_char_blend(3, 0.01, 0.25, 0.04) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn gap_122_overview_markers_use_the_screen_aspect_not_the_rect_aspect() {
        // de_dust2 origin must land at the image centre on a 4:3 screen even when the overview is
        // drawn into a differently shaped (shrunken) rect.
        let spec = cs_assets::vgui_scripts::OverviewSpec::parse(
            "global { ZOOM 1.50 ORIGIN -223 1097 -192 ROTATED 0 }",
        );
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));
        let rect = screen.shrink2(Vec2::new(32.0, 72.0));
        let aspect = screen.width() / screen.height();
        let p = overview_marker_pos(rect, &spec, aspect, [-223.0, 1097.0]);
        assert!((p.x - rect.center().x).abs() < 0.5 && (p.y - rect.center().y).abs() < 0.5);
        // The wrong (rect) aspect would have moved it ~7% of the height off centre.
        let wrong =
            overview_marker_pos(rect, &spec, rect.width() / rect.height(), [-223.0, 1097.0]);
        assert!((wrong.y - rect.center().y).abs() > 10.0);
    }
    use crate::input::step_inventory_cycle_mode;
    use cs_clientcore::hud::{CurrentWeapon, WeaponInfo};

    fn sample_hud() -> (HudState, HashSet<u8>) {
        let mut hud = HudState::default();
        hud.weapons.insert(
            28,
            WeaponInfo {
                weapon_id: 28,
                name: "weapon_ak47".into(),
                slot: 0,
                position: 1,
                ammo1_type: 2,
                ammo1_max: 90,
                ammo2_type: 255,
                ammo2_max: 255,
                flags: 0,
            },
        );
        hud.weapons.insert(
            4,
            WeaponInfo {
                weapon_id: 4,
                name: "weapon_hegrenade".into(),
                slot: 3,
                position: 1,
                ammo1_type: 12,
                ammo1_max: 1,
                ammo2_type: 255,
                ammo2_max: 255,
                flags: 0,
            },
        );
        hud.weapons.insert(
            25,
            WeaponInfo {
                weapon_id: 25,
                name: "weapon_flashbang".into(),
                slot: 3,
                position: 2,
                ammo1_type: 11,
                ammo1_max: 2,
                ammo2_type: 255,
                ammo2_max: 255,
                flags: 0,
            },
        );
        hud.current_weapon = Some(CurrentWeapon {
            weapon_id: 28,
            clip: 30,
            is_active: true,
        });
        let owned = HashSet::from([28u8, 4, 25]);
        (hud, owned)
    }

    #[test]
    fn gap_185_cancel_closes_selector_with_hudoff_cue_and_noop_when_closed() {
        let (hud, owned) = sample_hud();
        let mut b = WeaponBucketState::default();
        assert_eq!(b.cancel(), None);
        b.on_slot_press_mode(&hud, &owned, 1, 0);
        assert_eq!(b.active_slot, Some(1));
        assert_eq!(b.cancel(), Some(WeaponBucketSound::HudOff));
        assert_eq!(b.active_slot, None);
        assert_eq!(
            WeaponBucketSound::HudOff.vfs_path(),
            "common/wpn_hudoff.wav"
        );
        // hud_fastswitch 2 equips every slot immediately, even multi-weapon ones.
        assert_eq!(
            b.on_slot_press_mode(&hud, &owned, 4, 2).1,
            Some(WeaponBucketSound::Select)
        );
        assert_eq!(b.active_slot, None);
    }

    #[test]
    fn weapon_buckets_respect_hud_fastswitch_0_1_2_and_play_wpn_sounds() {
        let (hud, owned) = sample_hud();
        let mut b = WeaponBucketState::default();

        // Empty slot 2 -> deny sound, bucket stays closed.
        assert_eq!(
            b.on_slot_press_mode(&hud, &owned, 2, 0),
            (None, Some(WeaponBucketSound::DenySelect))
        );
        assert!(b.active_slot.is_none());

        // hud_fastswitch 0: slot 1 opens bucket (HudOn) and waits for MOUSE1 confirm.
        assert_eq!(
            b.on_slot_press_mode(&hud, &owned, 1, 0),
            (None, Some(WeaponBucketSound::HudOn))
        );
        assert_eq!(b.active_slot, Some(1));
        assert_eq!(b.confirm_selection(&hud).as_deref(), Some("weapon_ak47"));
        assert!(b.active_slot.is_none());

        // hud_fastswitch 1: single-item slot 1 equips immediately WITHOUT opening bucket.
        assert_eq!(
            b.on_slot_press_mode(&hud, &owned, 1, 1),
            (Some("weapon_ak47".into()), Some(WeaponBucketSound::Select))
        );
        assert!(b.active_slot.is_none());

        // hud_fastswitch 1: multi-item slot 4 (HE + Flash) opens bucket and cycles with MoveSelect.
        assert_eq!(
            b.on_slot_press_mode(&hud, &owned, 4, 1),
            (None, Some(WeaponBucketSound::HudOn))
        );
        assert_eq!(b.active_slot, Some(4));
        assert_eq!(
            b.on_slot_press_mode(&hud, &owned, 4, 1),
            (None, Some(WeaponBucketSound::MoveSelect))
        );

        // hud_fastswitch 1: wheel (`invnext`) opens bucket; hud_fastswitch 2 equips immediately.
        b.close();
        assert_eq!(
            step_inventory_cycle_mode(&mut b, &hud, &owned, true, 1),
            (None, Some(WeaponBucketSound::HudOn))
        );
        assert!(b.active_slot.is_some());
        let (pick2, snd2) = step_inventory_cycle_mode(&mut b, &hud, &owned, true, 2);
        assert!(pick2.is_some());
        assert_eq!(snd2, Some(WeaponBucketSound::Select));
        assert!(b.active_slot.is_none());
    }

    #[test]
    fn gap_271_paused_plaque_sits_in_the_middle_24_pixels_above_the_centre() {
        let ctx = egui::Context::default();
        let image = egui::ColorImage::filled([64, 64], Color32::WHITE);
        let texture = ctx.load_texture("t", image, egui::TextureOptions::NEAREST);
        let plaque = PausedPlaque {
            texture,
            size: [64, 64],
        };
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1280.0, 720.0));
        // `Draw_Pic((vid.width - w) / 2, (vid.height - 48 - h) / 2)`.
        let r = plaque.rect(screen);
        assert_eq!((r.min.x, r.min.y), (608.0, 304.0));
        assert_eq!((r.width(), r.height()), (64.0, 64.0));
        // Not the middle of the screen: 24 above it.
        assert_eq!(r.center().y, screen.center().y - 24.0);
    }

    #[test]
    fn gap_271_the_installed_gfx_wad_has_the_64_by_64_paused_pic() {
        let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            assert!(
                std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
                "CS16_REQUIRE_RETAIL=1 but the installed game was not found"
            );
            eprintln!("SKIPPED: the installed game was not found (set CS16_GAMEDIR)");
            return;
        };
        let ctx = egui::Context::default();
        let plaque = PausedPlaque::load(&ctx, &vfs).expect("gfx.wad has PAUSED");
        assert_eq!(plaque.size, [64, 64]);
    }

    /// `client.dll` `0x101063a4` table, byte-for-byte.
    #[test]
    fn gap_186_dmg_flags_table_matches_client_dll() {
        assert_eq!(
            DMG_ICON_FLAGS,
            [
                0x0002_0000,
                0x0010_0000,
                0x0040_0010,
                0x0000_4000,
                0x0020_0008,
                0x0001_0000,
                0x0004_0000,
                0x0000_0100,
                0x4000_0000,
                0x0080_0000,
                0x0000_0200,
                0x8000_0000,
            ]
        );
        assert_eq!(damage_hazard_slots(DMG_SLOWBURN), vec![4]);
        assert_eq!(damage_hazard_slots(DMG_SLOWFREEZE), vec![2]);
        assert_eq!(damage_hazard_slots(DMG_POISON | DMG_SHOCK), vec![0, 7]);
        assert!(damage_hazard_slots(DMG_CRUSH).is_empty());
    }

    fn names_at(text: &str, res: u32) -> Vec<String> {
        cs_assets::scheme::parse_hud_txt(text)
            .into_iter()
            .filter(|e| e.resolution == res)
            .map(|e| e.name)
            .collect()
    }

    /// Synthetic hud.txt in the retail row order (`dmg_poison` listed before `dmg_bio` at 640,
    /// after it at 320): the icon is `base = index(dmg_bio) + 1`, `base + slot`.
    #[test]
    fn gap_186_icon_is_the_sprite_slot_after_dmg_bio_in_hud_txt_order() {
        let txt = "9
dmg_bio 320 320hud4 0 0 32 32
dmg_poison 320 320hud4 0 0 32 32
dmg_chem 320 320hud4 32 0 32 32
dmg_cold 320 320hud4 64 0 32 32
dmg_poison 640 640hud8 128 0 64 64
dmg_bio 640 640hud8 128 0 64 64
dmg_chem 640 640hud8 0 0 64 64
dmg_drown 640 640hud8 64 0 64 64
";
        let n320 = names_at(txt, 320);
        assert_eq!(damage_icon_sprite_name(&n320, 0), Some("dmg_poison"));
        assert_eq!(damage_icon_sprite_name(&n320, 1), Some("dmg_chem"));
        assert_eq!(damage_icon_sprite_name(&n320, 2), Some("dmg_cold"));
        assert_eq!(
            damage_icon_sprite_name(&n320, 3),
            None,
            "past the list: nothing drawn"
        );
        let n640 = names_at(txt, 640);
        // Retail quirk: the 640 rows list dmg_poison *before* dmg_bio, so slot 0 is dmg_chem.
        assert_eq!(damage_icon_sprite_name(&n640, 0), Some("dmg_chem"));
        assert_eq!(damage_icon_sprite_name(&n640, 1), Some("dmg_drown"));
        // dmg_bio itself is never selected.
        for slot in 0..12 {
            assert_ne!(damage_icon_sprite_name(&n640, slot), Some("dmg_bio"));
            assert_ne!(damage_icon_sprite_name(&n320, slot), Some("dmg_bio"));
        }
        assert_eq!(damage_icon_sprite_name(&[], 0), None);
    }

    #[test]
    fn gap_186_retail_hud_txt_order_drives_hazard_icons() {
        let Ok(vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            assert!(
                std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
                "CS16_REQUIRE_RETAIL=1 but the installed game was not found"
            );
            eprintln!("SKIPPED: the installed game was not found (set CS16_GAMEDIR)");
            return;
        };
        let txt = vfs.read_string_lossy("sprites/hud.txt").expect("hud.txt");
        let n320 = names_at(&txt, 320);
        let n640 = names_at(&txt, 640);
        let at = |n: &[String]| -> Vec<Option<String>> {
            (0..8)
                .map(|s| damage_icon_sprite_name(n, s).map(str::to_string))
                .collect()
        };
        let some = |v: &[&str]| -> Vec<Option<String>> {
            v.iter().map(|s| Some((*s).to_string())).collect()
        };
        assert_eq!(
            at(&n320),
            some(&[
                "dmg_poison",
                "dmg_chem",
                "dmg_cold",
                "dmg_drown",
                "dmg_heat",
                "dmg_gas",
                "dmg_rad",
                "dmg_shock"
            ])
        );
        assert_eq!(
            &at(&n640)[..7],
            &some(&[
                "dmg_chem",
                "dmg_drown",
                "dmg_gas",
                "dmg_cold",
                "dmg_heat",
                "dmg_rad",
                "dmg_shock"
            ])[..]
        );
    }

    #[test]
    fn gap_248_weapon_bucket_cancel_emits_wpn_hudoff_wav() {
        let (hud, owned) = sample_hud();
        let mut b = WeaponBucketState::default();
        assert_eq!(b.cancel(), None);
        let (_, snd_open) = b.on_slot_press_mode(&hud, &owned, 1, 0);
        assert_eq!(snd_open, Some(WeaponBucketSound::HudOn));
        assert_eq!(b.active_slot, Some(1));
        let snd_off = b.cancel().expect("open bucket cancel emits HudOff");
        assert_eq!(snd_off, WeaponBucketSound::HudOff);
        assert_eq!(snd_off.vfs_path(), "common/wpn_hudoff.wav");
        assert_eq!(b.active_slot, None);
        assert_eq!(b.cancel(), None);
    }
}
