//! VGUI2 modal dialogs:
//! - `LoadingDialog` (`Resource/LoadingDialog.res` + `VACBannedConnRefusedDialog.res`)
//! - `PlayerListDialog` (`Resource/PlayerListDialog.res`, Mute Voice -> `vban <mask>`)
//! - `DemoPlayerDialog` (`Resource/DemoPlayerDialog.res` / `DemoPlayerFileDialog.res`)
//! - `ServerPasswordUi` (`Servers/DialogServerPassword.res`)
//! - `DisconnectErrorDialog`

use std::collections::BTreeMap;

use cs_assets::scheme::LocalizationTable;
use cs_assets::vgui_res::TextAlignment;
use cs_vfs::Vfs;
use egui::{Color32, CornerRadius, Key, Pos2, Rect, Sense, TextureHandle, Vec2};

use crate::ui::vgui_assets::{TrackerWindowCfg, show_tracker_window, show_tracker_window_ordered};
use crate::ui::vgui_theme::{VguiPalette, paint_vgui_bevel};
use crate::ui::vgui2::controls::{
    ListColumn, VguiListPanelState, draw_tracker_text_entry_rect, draw_vgui_progress_bar,
};
use crate::ui::vgui2::{
    TrackerButtonCfg, TrackerCtx, VguiRuntime, draw_tracker_button_rect, draw_tracker_close_button,
    draw_tracker_list_panel_rect, paint_tracker_bevel_rect, paint_tracker_label_rect,
};

fn dialog_tracker_ctx<'a>(ctx: &'a egui::Context, d: &'a DialogRenderCtx<'a>) -> TrackerCtx<'a> {
    let screen = ctx.content_rect();
    TrackerCtx {
        ctx,
        vfs: d.vfs,
        palette: d.palette,
        screen_h: screen.height().round().max(480.0) as u32,
        scale: (screen.height() / 720.0).max(1.0),
    }
}

/// Render context for modal `TrackerScheme.res` GameUI dialogs.
pub struct DialogRenderCtx<'a> {
    pub vfs: Option<&'a Vfs>,
    pub loc: Option<&'a LocalizationTable>,
    pub palette: VguiPalette,
    pub steam_icon: Option<&'a TextureHandle>,
}

/// Connecting/map-loading progress bar + secondary download bar + Cancel button.
#[derive(Debug, Clone, Default)]
pub struct LoadingDialogUi {
    pub visible: bool,
    pub status_text: String,
    pub progress: f32,
    pub secondary_progress: Option<(String, f32)>,
    pub vac_secure: bool,
}

impl LoadingDialogUi {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        d: &DialogRenderCtx<'_>,
    ) -> bool {
        if !self.visible {
            return false;
        }
        let res_path = if self.secondary_progress.is_some() {
            "resource/LoadingDialogDualProgress.res"
        } else {
            "resource/LoadingDialog.res"
        };
        if let Some(v) = d.vfs {
            runtime.load_res(v, res_path);
        }
        let default_sz = if self.secondary_progress.is_some() {
            [380.0, 176.0]
        } else {
            [380.0, 128.0]
        };
        let win_sz = runtime.doc_window_size(res_path, default_sz);
        let cancel_lbl = runtime
            .doc_label(res_path, "CancelButton", d.loc)
            .unwrap_or_else(|| "Cancel".to_string());
        let mut cancel_clicked = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut open = self.visible;
        let title = if self.vac_secure {
            "Connecting (VAC Secure)..."
        } else {
            "Loading..."
        };
        let status = d
            .loc
            .map_or(self.status_text.as_str(), |l| l.resolve(&self.status_text))
            .to_string();

        show_tracker_window(
            ctx,
            runtime,
            &mut open,
            &TrackerWindowCfg {
                id: "cs16_vgui_loading",
                title,
                default_pos: Pos2::new(260.0, 220.0),
                default_size: Vec2::new(win_sz[0].max(360.0), win_sz[1].max(118.0)),
                min_size: Vec2::new(340.0, 112.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                let (st_r, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width().max(260.0), 18.0),
                    Sense::hover(),
                );
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    st_r,
                    &status,
                    "Default",
                    TextAlignment::West,
                    d.palette.base_text,
                    false,
                    true,
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let (bar_rect, _) =
                        ui.allocate_exact_size(Vec2::new(260.0, 22.0), egui::Sense::hover());
                    draw_vgui_progress_bar(ui.painter(), bar_rect, self.progress, d.palette);
                    if rt
                        .draw_tracker_button(
                            ui,
                            d.vfs,
                            d.palette,
                            &TrackerButtonCfg {
                                id: "dlg_loading_cancel",
                                label: &cancel_lbl,
                                min_size: Vec2::new(72.0, 22.0),
                                default_btn: false,
                                enabled: true,
                            },
                        )
                        .clicked()
                    {
                        cancel_clicked = true;
                    }
                });
                if let Some((ref label, frac)) = self.secondary_progress {
                    ui.add_space(4.0);
                    let (sub_r, _) = ui.allocate_exact_size(
                        Vec2::new(ui.available_width().max(260.0), 16.0),
                        Sense::hover(),
                    );
                    paint_tracker_label_rect(
                        ui.painter(),
                        rt,
                        &tc,
                        sub_r,
                        label,
                        "DefaultSmall",
                        TextAlignment::West,
                        d.palette.dim_text,
                        false,
                        true,
                    );
                    let (b2, _) =
                        ui.allocate_exact_size(Vec2::new(260.0, 16.0), egui::Sense::hover());
                    draw_vgui_progress_bar(ui.painter(), b2, frac, d.palette);
                }
            },
        );
        if !open || cancel_clicked {
            self.visible = false;
            return true;
        }
        false
    }
}

/// Player list mute dialog (`PlayerListDialog.res` / `CPlayerListDialog`, `FUN_1003a8d0`).
/// `voice_ban.dt` file version (`CVoiceBanMgr`, `BANMGR_FILEVERSION`).
const VOICE_BAN_FILE_VERSION: u32 = 1;

/// Stable 16-byte identity of a player for the voice ban list (`CVoiceBanMgr` keys bans by the
/// 16-byte player id, not by slot). 128 bits of two seeded FNV-1a passes over the identity
/// string (`*sid` userinfo, else the player name).
pub fn player_voice_id(identity: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    for (half, seed) in [0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15].into_iter().enumerate() {
        let mut h = seed;
        for b in identity.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        out[half * 8..half * 8 + 8].copy_from_slice(&h.to_le_bytes());
    }
    out
}

/// Serialize a ban list in the retail `voice_ban.dt` layout: `u32` version then 16-byte ids.
pub fn encode_voice_ban_file(ids: &std::collections::BTreeSet<[u8; 16]>) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + ids.len() * 16);
    out.extend_from_slice(&VOICE_BAN_FILE_VERSION.to_le_bytes());
    for id in ids {
        out.extend_from_slice(id);
    }
    out
}

/// Parse a retail `voice_ban.dt`; a wrong version or a short file yields an empty list.
pub fn decode_voice_ban_file(bytes: &[u8]) -> std::collections::BTreeSet<[u8; 16]> {
    let mut ids = std::collections::BTreeSet::new();
    let Some((ver, rest)) = bytes.split_first_chunk::<4>() else {
        return ids;
    };
    if u32::from_le_bytes(*ver) != VOICE_BAN_FILE_VERSION {
        return ids;
    }
    for chunk in rest.as_chunks::<16>().0 {
        ids.insert(*chunk);
    }
    ids
}

#[derive(Debug, Clone)]
pub struct PlayerListDialogUi {
    pub open: bool,
    /// Slot bitmask (bit = 0-based slot) of the players muted right now, derived from
    /// [`Self::muted_ids`] and the current slot -> identity mapping.
    pub muted_mask: u32,
    /// Muted players by identity (survives disconnects, reconnects with another slot and map
    /// changes; persisted as `voice_ban.dt`).
    pub muted_ids: std::collections::BTreeSet<[u8; 16]>,
    /// `*sid` userinfo per slot (identity source; the player name is the fallback).
    pub identities: BTreeMap<u8, String>,
    pub list: VguiListPanelState,
    slot_order: Vec<u8>,
    names_snapshot: BTreeMap<u8, String>,
    drag_offset: Vec2,
}

impl Default for PlayerListDialogUi {
    fn default() -> Self {
        Self {
            open: false,
            muted_mask: 0,
            muted_ids: Default::default(),
            identities: BTreeMap::new(),
            list: VguiListPanelState {
                columns: vec![
                    ListColumn {
                        name: "Player Name".into(),
                        width: 240,
                    },
                    ListColumn {
                        name: "Properties".into(),
                        width: 150,
                    },
                ],
                ..Default::default()
            },
            slot_order: Vec::new(),
            names_snapshot: BTreeMap::new(),
            drag_offset: Vec2::ZERO,
        }
    }
}

impl PlayerListDialogUi {
    fn id_for_slot(&self, slot: u8, names: &BTreeMap<u8, String>) -> Option<[u8; 16]> {
        let ident = self
            .identities
            .get(&slot)
            .filter(|s| !s.is_empty())
            .or_else(|| names.get(&slot))?;
        Some(player_voice_id(ident))
    }

    /// Recompute [`Self::muted_mask`] from the identity ban list for the players now in the game.
    /// Returns `true` when the mask changed (the server `vban` must be re-sent).
    pub fn refresh_mask(&mut self, names: &BTreeMap<u8, String>, local_slot: Option<u8>) -> bool {
        let mut mask = 0u32;
        for &slot in names.keys() {
            if slot < 32
                && Some(slot) != local_slot
                && self
                    .id_for_slot(slot, names)
                    .is_some_and(|id| self.muted_ids.contains(&id))
            {
                mask |= 1u32 << slot;
            }
        }
        let changed = mask != self.muted_mask;
        self.muted_mask = mask;
        changed
    }

    pub fn sync_players(&mut self, names: &BTreeMap<u8, String>, local_slot: Option<u8>) {
        self.refresh_mask(names, local_slot);
        self.names_snapshot = names.clone();
        self.slot_order.clear();
        self.list.rows.clear();
        for (&slot, name) in names {
            if Some(slot) == local_slot {
                continue;
            }
            let muted = (slot < 32) && (self.muted_mask & (1u32 << slot)) != 0;
            self.slot_order.push(slot);
            self.list.rows.push(vec![
                name.clone(),
                if muted {
                    "Muted".into()
                } else {
                    "Active".into()
                },
            ]);
        }
    }

    pub fn toggle_mute_selected(&mut self) -> Option<String> {
        let row = self.list.selected_row?;
        let &slot = self.slot_order.get(row)?;
        if slot < 32 {
            let id = self.id_for_slot(slot, &self.names_snapshot)?;
            if !self.muted_ids.remove(&id) {
                self.muted_ids.insert(id);
            }
            self.muted_mask ^= 1u32 << slot;
            Some(self.vban_command())
        } else {
            None
        }
    }

    pub fn vban_command(&self) -> String {
        format!("vban {:x}", self.muted_mask)
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        names: &BTreeMap<u8, String>,
        local_slot: Option<u8>,
        d: &DialogRenderCtx<'_>,
    ) -> Option<String> {
        if !self.open {
            return None;
        }
        if let Some(v) = d.vfs {
            runtime.load_res(v, "resource/PlayerListDialog.res");
        }
        self.sync_players(names, local_slot);

        let loc_or = |tok: &str, fb: &str| -> String {
            if let Some(l) = d.loc {
                let r = l.resolve(tok);
                if !r.is_empty() && !r.starts_with('#') {
                    return r.to_string();
                }
            }
            fb.to_string()
        };

        let screen = ctx.content_rect();
        let s = (screen.height() / 720.0).max(1.0);
        let screen_h = screen.height().round().max(480.0) as u32;
        let tc = TrackerCtx {
            ctx,
            vfs: d.vfs,
            palette: d.palette,
            screen_h,
            scale: s,
        };

        let dlg_w = (467.0 * s).round();
        let dlg_h = (388.0 * s).round();
        let default_x = screen.left() + ((screen.width() - dlg_w) * 0.5).floor();
        let default_y = screen.top() + ((screen.height() - dlg_h) * 0.5).floor();
        let max_x = (screen.right() - dlg_w).max(screen.left());
        let max_y = (screen.bottom() - dlg_h).max(screen.top());
        let dlg_min = Pos2::new(
            (default_x + self.drag_offset.x)
                .clamp(screen.left(), max_x)
                .round(),
            (default_y + self.drag_offset.y)
                .clamp(screen.top(), max_y)
                .round(),
        );
        let dlg_rect = Rect::from_min_size(dlg_min, Vec2::new(dlg_w, dlg_h));

        let mut close_now = ctx.input(|i| i.key_pressed(Key::Escape));
        let mut out_vban = None;
        let title = loc_or("#GameUI_CurrentPlayers", "Current Players");
        let col_name = loc_or("#GameUI_PlayerName", "Player Name");
        let col_props = loc_or("#GameUI_Properties", "Properties");
        let empty_lbl = loc_or(
            "#GameUI_NoOtherPlayersInGame",
            "There are no other players in the game.",
        );
        let mute_lbl = loc_or("#GameUI_MuteIngameVoice", "Mute in-game voice");
        let close_lbl = loc_or("#GameUI_Close", "Close");

        egui::Area::new(egui::Id::unique("cs16_vgui_playerlist"))
            .order(egui::Order::Foreground)
            .fixed_pos(dlg_rect.min)
            .show(ctx, |ui| {
                ui.allocate_exact_size(dlg_rect.size(), Sense::hover());
                let p = ui.painter();
                p.rect_filled(dlg_rect, CornerRadius::ZERO, tc.palette.control_bg);
                paint_tracker_bevel_rect(p, dlg_rect, true, tc.palette);

                let title_drag = Rect::from_min_size(
                    dlg_min,
                    Vec2::new((dlg_w - 28.0 * s).max(40.0), (29.0 * s).round()),
                );
                let drag_resp = ui.interact(
                    title_drag,
                    ui.make_persistent_id("plist_title_drag"),
                    Sense::drag(),
                );
                if drag_resp.dragged() {
                    self.drag_offset += drag_resp.drag_delta();
                }
                if let Some(icon) = d.steam_icon {
                    let isz = (16.0 * s).round();
                    let ir = Rect::from_min_size(
                        dlg_min + Vec2::new((7.0 * s).round(), (8.0 * s).round()),
                        Vec2::splat(isz),
                    );
                    ui.painter().image(
                        icon.id(),
                        ir,
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                paint_tracker_label_rect(
                    ui.painter(),
                    runtime,
                    &tc,
                    Rect::from_min_size(
                        dlg_min + Vec2::new((28.0 * s).round(), (4.0 * s).round()),
                        Vec2::new((260.0 * s).round(), (22.0 * s).round()),
                    ),
                    &title,
                    "DefaultBold",
                    TextAlignment::West,
                    tc.palette.bright_text,
                    false,
                    true,
                );
                let close_r = Rect::from_min_size(
                    dlg_min + Vec2::new(((467.0 - 25.0) * s).round(), (8.0 * s).round()),
                    Vec2::splat((18.0 * s).round()),
                );
                if draw_tracker_close_button(ui, runtime, &tc, "plist_close", close_r) {
                    close_now = true;
                }

                let list_r = Rect::from_min_size(
                    dlg_min + Vec2::new((28.0 * s).round(), (38.0 * s).round()),
                    Vec2::new((410.0 * s).round(), (279.0 * s).round()),
                );
                let cols = [(col_name.as_str(), 240.0), (col_props.as_str(), 150.0)];
                let _ = draw_tracker_list_panel_rect(
                    ui,
                    runtime,
                    &tc,
                    "cs16_playerlist",
                    list_r,
                    &cols,
                    &self.list.rows,
                    &mut self.list.selected_row,
                );
                if self.list.rows.is_empty() {
                    let empty_r = Rect::from_min_size(
                        list_r.min + Vec2::new((10.0 * s).round(), (28.0 * s).round()),
                        Vec2::new((list_r.width() - 36.0 * s).max(40.0), (22.0 * s).round()),
                    );
                    paint_tracker_label_rect(
                        ui.painter(),
                        runtime,
                        &tc,
                        empty_r,
                        &empty_lbl,
                        "Default",
                        TextAlignment::West,
                        tc.palette.dim_text,
                        false,
                        true,
                    );
                }

                let mute_r = Rect::from_min_size(
                    dlg_min + Vec2::new((173.0 * s).round(), (326.0 * s).round()),
                    Vec2::new((144.0 * s).round(), (24.0 * s).round()),
                );
                if draw_tracker_button_rect(
                    ui,
                    runtime,
                    &tc,
                    "dlg_plist_mute",
                    mute_r,
                    &mute_lbl,
                    TextAlignment::West,
                    true,
                    self.list.selected_row.is_some(),
                )
                .clicked()
                {
                    out_vban = self.toggle_mute_selected();
                }

                let close_btn_r = Rect::from_min_size(
                    dlg_min + Vec2::new((352.0 * s).round(), (352.0 * s).round()),
                    Vec2::new((86.0 * s).round(), (24.0 * s).round()),
                );
                if draw_tracker_button_rect(
                    ui,
                    runtime,
                    &tc,
                    "dlg_plist_close",
                    close_btn_r,
                    &close_lbl,
                    TextAlignment::West,
                    false,
                    true,
                )
                .clicked()
                {
                    close_now = true;
                }
            });
        if close_now {
            self.open = false;
        }
        out_vban
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DemoTransportState {
    #[default]
    Stopped,
    Playing,
    Paused,
}

/// Actions emitted by [`DemoPlayerUi`] when the user operates the demo transport panel.
#[derive(Debug, Clone, PartialEq)]
pub enum DemoUiAction {
    Load(String),
    TogglePause,
    Stop,
    StepBack,
    StepForward,
    SetSpeed(f32),
    Seek(f64),
    JumpStart,
    JumpEnd,
}

/// VGUI2 Demo Player dialog (`DemoPlayerDialog.res` / `DemoPlayerFileDialog.res`).
#[derive(Debug, Clone)]
pub struct DemoPlayerUi {
    pub open: bool,
    pub selected_demo: String,
    pub state: DemoTransportState,
    pub speed: f32,
    pub tick: u32,
    pub total_ticks: u32,
    pub available_demos: Vec<String>,
    pub current_secs: f64,
    pub duration_secs: f64,
}

impl Default for DemoPlayerUi {
    fn default() -> Self {
        Self {
            open: false,
            selected_demo: String::new(),
            state: DemoTransportState::Stopped,
            speed: 1.0,
            tick: 0,
            total_ticks: 1000,
            available_demos: Vec::new(),
            current_secs: 0.0,
            duration_secs: 0.0,
        }
    }
}

impl DemoPlayerUi {
    pub fn load_demo(&mut self, path: &str) {
        self.selected_demo = path.to_string();
        self.tick = 0;
        self.state = DemoTransportState::Playing;
    }

    pub fn step_command(&mut self, action: &str) {
        match action {
            "start" => self.tick = 0,
            "slower" => self.speed = (self.speed * 0.5).max(0.25),
            "faster" => self.speed = (self.speed * 2.0).min(8.0),
            "stepb" => self.tick = self.tick.saturating_sub(50),
            "stepf" => self.tick = (self.tick + 50).min(self.total_ticks),
            "pause" => self.state = DemoTransportState::Paused,
            "play" => self.state = DemoTransportState::Playing,
            "end" => {
                self.tick = self.total_ticks;
                self.state = DemoTransportState::Paused;
            }
            "stop" => {
                self.tick = 0;
                self.state = DemoTransportState::Stopped;
            }
            _ => {}
        }
    }

    /// Retail `DemoPlayerDialog.res` `TimeLabel` string (`MM:SS / MM:SS`).
    pub fn formatted_time_label(&self) -> String {
        let (cur_s, dur_s) = if self.duration_secs > 0.0 {
            (self.current_secs.max(0.0), self.duration_secs.max(0.0))
        } else {
            // Fallback when duration_secs isn't populated yet: assume 100 Hz demo ticks.
            (f64::from(self.tick) / 100.0, f64::from(self.total_ticks) / 100.0)
        };
        let cur = cur_s.floor() as u64;
        let dur = dur_s.floor() as u64;
        format!(
            "{:02}:{:02} / {:02}:{:02}",
            cur / 60,
            cur % 60,
            dur / 60,
            dur % 60
        )
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        d: &DialogRenderCtx<'_>,
    ) -> Vec<DemoUiAction> {
        let mut actions = Vec::new();
        if !self.open {
            return actions;
        }
        if let Some(v) = d.vfs {
            runtime.load_res(v, "resource/DemoPlayerDialog.res");
            runtime.load_res(v, "resource/DemoPlayerFileDialog.res");
        }
        let win_sz = runtime.doc_window_size("resource/DemoPlayerDialog.res", [380.0, 150.0]);
        let mut still_open = self.open;
        show_tracker_window(
            ctx,
            runtime,
            &mut still_open,
            &TrackerWindowCfg {
                id: "cs16_vgui_demoplayer",
                title: "Demo Player",
                default_pos: Pos2::new(200.0, 340.0),
                default_size: Vec2::new(win_sz[0].max(360.0), win_sz[1].max(145.0)),
                min_size: Vec2::new(340.0, 140.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                ui.horizontal(|ui| {
                    let (lbl_r, _) = ui.allocate_exact_size(Vec2::new(42.0, 22.0), Sense::hover());
                    paint_tracker_label_rect(
                        ui.painter(),
                        rt,
                        &tc,
                        lbl_r,
                        "Demo:",
                        "Default",
                        TextAlignment::West,
                        d.palette.base_text,
                        false,
                        true,
                    );
                    let (ed_r, _) = ui.allocate_exact_size(Vec2::new(220.0, 22.0), Sense::hover());
                    draw_tracker_text_entry_rect(
                        ui,
                        rt,
                        &tc,
                        "dlg_demo_path",
                        ed_r,
                        &mut self.selected_demo,
                        false,
                        false,
                        true,
                    );
                    if rt
                        .draw_tracker_button(
                            ui,
                            d.vfs,
                            d.palette,
                            &TrackerButtonCfg {
                                id: "dlg_demo_load",
                                label: "Load",
                                min_size: Vec2::new(58.0, 22.0),
                                default_btn: true,
                                enabled: true,
                            },
                        )
                        .clicked()
                        && !self.selected_demo.trim().is_empty()
                    {
                        let name = self.selected_demo.trim().to_string();
                        self.load_demo(&name);
                        actions.push(DemoUiAction::Load(name));
                    }
                });
                let prev_tick = self.tick;
                if ui
                    .add(
                        egui::Slider::new(&mut self.tick, 0..=self.total_ticks.max(1))
                            .show_value(false),
                    )
                    .changed()
                    && self.tick != prev_tick
                    && self.duration_secs > 0.0
                {
                    let ratio = f64::from(self.tick) / f64::from(self.total_ticks.max(1));
                    actions.push(DemoUiAction::Seek(ratio * self.duration_secs));
                }
                ui.horizontal(|ui| {
                    for (lbl, act, icon_path) in [
                        ("|<", "start", "resource/icon_start.tga"),
                        ("<<", "slower", "resource/icon_slower.tga"),
                        ("<", "stepb", "resource/icon_stepb.tga"),
                        ("||", "pause", "resource/icon_pause.tga"),
                        (">", "play", "resource/icon_play.tga"),
                        (">", "stepf", "resource/icon_stepf.tga"),
                        (">>", "faster", "resource/icon_faster.tga"),
                        (">|", "end", "resource/icon_end.tga"),
                        ("[]", "stop", "resource/icon_stop.tga"),
                    ] {
                        let tex = rt.ensure_texture(ctx, d.vfs, icon_path);
                        let (btn_r, resp) =
                            ui.allocate_exact_size(Vec2::new(24.0, 22.0), Sense::click());
                        rt.track_interactive(&format!("demo_{act}"), &resp);
                        let down = resp.is_pointer_button_down_on();
                        let bg = if down {
                            d.palette.window_bg
                        } else if resp.hovered() {
                            d.palette.control_dark_bg
                        } else {
                            d.palette.control_bg
                        };
                        ui.painter().rect_filled(btn_r, CornerRadius::ZERO, bg);
                        paint_vgui_bevel(ui.painter(), btn_r, !down, d.palette);
                        if let Some(t) = tex {
                            ui.painter().image(
                                t.id(),
                                btn_r.shrink(3.0),
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        } else {
                            paint_tracker_label_rect(
                                ui.painter(),
                                rt,
                                &tc,
                                btn_r,
                                lbl,
                                "DefaultSmall",
                                TextAlignment::Center,
                                d.palette.base_text,
                                false,
                                true,
                            );
                        }
                        if resp.clicked() {
                            self.step_command(act);
                            match act {
                                "start" => actions.push(DemoUiAction::JumpStart),
                                "end" => actions.push(DemoUiAction::JumpEnd),
                                "slower" | "faster" => {
                                    actions.push(DemoUiAction::SetSpeed(self.speed));
                                }
                                "stepb" => actions.push(DemoUiAction::StepBack),
                                "stepf" => actions.push(DemoUiAction::StepForward),
                                "pause" | "play" => actions.push(DemoUiAction::TogglePause),
                                "stop" => actions.push(DemoUiAction::Stop),
                                _ => {}
                            }
                        }
                    }
                    let time_str = self.formatted_time_label();
                    let (time_r, _) =
                        ui.allocate_exact_size(Vec2::new(92.0, 22.0), Sense::hover());
                    paint_tracker_label_rect(
                        ui.painter(),
                        rt,
                        &tc,
                        time_r,
                        &time_str,
                        "Default",
                        TextAlignment::West,
                        d.palette.base_text,
                        false,
                        true,
                    );
                    let (spd_r, _) = ui.allocate_exact_size(Vec2::new(48.0, 22.0), Sense::hover());
                    paint_tracker_label_rect(
                        ui.painter(),
                        rt,
                        &tc,
                        spd_r,
                        &format!("{:.2}x", self.speed),
                        "Default",
                        TextAlignment::West,
                        d.palette.base_text,
                        false,
                        true,
                    );
                });
            },
        );
        if !still_open {
            self.open = false;
        }
        actions
    }
}

/// `DialogServerPassword.res` prompt.
#[derive(Debug, Clone, Default)]
pub struct ServerPasswordUi {
    pub open: bool,
    pub target_addr: String,
    pub password: String,
}

const SERVER_PASSWORD_RES: &str = "servers/DialogServerPassword.res";

/// A control's `(x, y, w, h)` in the frame's pixel space from a loaded `.res` (absolute coords).
fn res_abs_rect(runtime: &VguiRuntime, field: &str, fallback: [f32; 4]) -> [f32; 4] {
    use cs_assets::vgui_res::VguiCoord;
    let Some(spec) = runtime.doc(SERVER_PASSWORD_RES).and_then(|d| d.find(field)) else {
        return fallback;
    };
    let abs = |c: VguiCoord, fb: f32| if let VguiCoord::Abs(v) = c { v } else { fb };
    [
        abs(spec.xpos, fallback[0]),
        abs(spec.ypos, fallback[1]),
        abs(spec.wide, fallback[2]),
        abs(spec.tall, fallback[3]),
    ]
}

impl ServerPasswordUi {
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        d: &DialogRenderCtx<'_>,
    ) -> Option<(String, String)> {
        if !self.open {
            return None;
        }
        if let Some(v) = d.vfs {
            runtime.load_res(v, SERVER_PASSWORD_RES);
        }
        let lbl = |rt: &VguiRuntime, field: &str, token: &str, fb: &str| -> String {
            rt.doc_label(SERVER_PASSWORD_RES, field, d.loc)
                .or_else(|| {
                    d.loc
                        .map(|l| l.resolve(token).to_string())
                        .filter(|t| !t.is_empty() && !t.starts_with('#'))
                })
                .unwrap_or_else(|| fb.to_string())
        };
        let title = d
            .loc
            .map(|l| {
                l.resolve("#ServerBrowser_ServerRequiresPasswordTitle")
                    .to_string()
            })
            .filter(|t| !t.is_empty() && !t.starts_with('#'))
            .unwrap_or_else(|| "Server Requires Password".to_string());
        let frame = runtime.doc_window_size(SERVER_PASSWORD_RES, [290.0, 176.0]);
        let mut open = self.open;
        let mut submit = None;
        let mut close_now = false;
        let enter_pressed = ctx.input(|i| i.key_pressed(Key::Enter));
        let esc_pressed = ctx.input(|i| i.key_pressed(Key::Escape));

        show_tracker_window_ordered(
            ctx,
            runtime,
            &mut open,
            &TrackerWindowCfg {
                id: "cs16_vgui_server_password",
                title: &title,
                default_pos: Pos2::new(260.0, 210.0),
                default_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                min_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            // Above the `Foreground` Server Browser it was opened from.
            egui::Order::Tooltip,
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                // `.res` coordinates are relative to the frame; the window content starts one
                // 8px frame margin inside it.
                let origin = ui.min_rect().min - Vec2::splat(8.0);
                let place = |rt: &VguiRuntime, field: &str, fb: [f32; 4]| -> Rect {
                    let r = res_abs_rect(rt, field, fb);
                    Rect::from_min_size(
                        Pos2::new(origin.x + r[0], origin.y + r[1]),
                        Vec2::new(r[2], r[3]),
                    )
                };
                let game_r = place(rt, "GameLabel", [20.0, 42.0, 252.0, 24.0]);
                let info_r = place(rt, "InfoLabel", [20.0, 68.0, 252.0, 24.0]);
                let pwl_r = place(rt, "PasswordLabel", [20.0, 95.0, 66.0, 24.0]);
                let ed_r = place(rt, "PasswordEntry", [86.0, 96.0, 186.0, 24.0]);
                let con_r = place(rt, "ConnectButton", [116.0, 136.0, 74.0, 24.0]);
                let can_r = place(rt, "CancelButton", [198.0, 136.0, 74.0, 24.0]);
                ui.allocate_rect(
                    Rect::from_min_size(origin, Vec2::new(frame[0], frame[1])),
                    Sense::hover(),
                );
                // `GameLabel` is `dulltext`: the server being joined.
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    game_r,
                    &self.target_addr,
                    "Default",
                    TextAlignment::NorthWest,
                    d.palette.dim_text,
                    false,
                    true,
                );
                let info_txt = lbl(
                    rt,
                    "InfoLabel",
                    "#ServerBrowser_PasswordRequired",
                    "This server requires a password to join.",
                );
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    info_r,
                    &info_txt,
                    "Default",
                    TextAlignment::NorthWest,
                    d.palette.base_text,
                    false,
                    true,
                );
                let pw_txt = lbl(
                    rt,
                    "PasswordLabel",
                    "#ServerBrowser_PasswordLabel",
                    "Password",
                );
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    pwl_r,
                    &pw_txt,
                    "Default",
                    TextAlignment::East,
                    d.palette.base_text,
                    false,
                    true,
                );
                draw_tracker_text_entry_rect(
                    ui,
                    rt,
                    &tc,
                    "dlg_server_password",
                    ed_r,
                    &mut self.password,
                    true,
                    false,
                    true,
                );
                let con_txt = lbl(rt, "ConnectButton", "#ServerBrowser_Connect", "Connect");
                if draw_tracker_button_rect(
                    ui,
                    rt,
                    &tc,
                    "dlg_pw_connect",
                    con_r,
                    &con_txt,
                    TextAlignment::West,
                    true,
                    true,
                )
                .clicked()
                    || enter_pressed
                {
                    submit = Some((self.target_addr.clone(), self.password.clone()));
                    close_now = true;
                }
                let can_txt = lbl(rt, "CancelButton", "#ServerBrowser_Cancel", "Cancel");
                if draw_tracker_button_rect(
                    ui,
                    rt,
                    &tc,
                    "dlg_pw_cancel",
                    can_r,
                    &can_txt,
                    TextAlignment::West,
                    false,
                    true,
                )
                .clicked()
                {
                    close_now = true;
                }
            },
        );
        if !open || close_now || esc_pressed {
            self.open = false;
        }
        submit
    }
}

/// Modal disconnect / VAC / connection error box.
#[derive(Debug, Clone, Default)]
pub struct DisconnectErrorDialog {
    pub open: bool,
    pub title: String,
    pub message: String,
}

impl DisconnectErrorDialog {
    pub fn trigger(&mut self, title: impl Into<String>, message: impl Into<String>) {
        self.title = title.into();
        self.message = message.into();
        self.open = true;
    }

    pub fn show(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        d: &DialogRenderCtx<'_>,
    ) {
        if !self.open {
            return;
        }
        if let Some(v) = d.vfs {
            runtime.load_res(v, "resource/LoadingDialogError.res");
        }
        let mut still_open = self.open;
        let mut close = ctx.input(|i| i.key_pressed(Key::Enter) || i.key_pressed(Key::Escape));
        show_tracker_window(
            ctx,
            runtime,
            &mut still_open,
            &TrackerWindowCfg {
                id: "cs16_vgui_disconnect_err",
                title: if self.title.is_empty() {
                    "Disconnected"
                } else {
                    &self.title
                },
                default_pos: Pos2::new(250.0, 210.0),
                default_size: Vec2::new(370.0, 145.0),
                min_size: Vec2::new(300.0, 120.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                let (msg_r, _) = ui.allocate_exact_size(Vec2::new(340.0, 48.0), Sense::hover());
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    msg_r,
                    &self.message,
                    "Default",
                    TextAlignment::NorthWest,
                    d.palette.bright_control_text,
                    true,
                    true,
                );
                ui.add_space(10.0);
                if rt
                    .draw_tracker_button(
                        ui,
                        d.vfs,
                        d.palette,
                        &TrackerButtonCfg {
                            id: "dlg_err_ok",
                            label: "OK",
                            min_size: Vec2::new(72.0, 24.0),
                            default_btn: true,
                            enabled: true,
                        },
                    )
                    .clicked()
                {
                    close = true;
                }
            },
        );
        if !still_open || close {
            self.open = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(pairs: &[(u8, &str)]) -> BTreeMap<u8, String> {
        pairs.iter().map(|(s, n)| (*s, n.to_string())).collect()
    }

    #[test]
    fn gap_281_mute_follows_the_player_identity_across_slot_changes() {
        let mut dlg = PlayerListDialogUi::default();
        let mut ids = BTreeMap::new();
        ids.insert(3u8, "STEAM_0:1:777".to_string());
        ids.insert(5u8, "STEAM_0:0:42".to_string());
        dlg.identities = ids;
        let n = names(&[(0, "Me"), (3, "Loud"), (5, "Quiet")]);
        dlg.sync_players(&n, Some(0));
        dlg.list.selected_row = Some(0); // slot 3
        assert_eq!(dlg.toggle_mute_selected().as_deref(), Some("vban 8"));
        assert_eq!(dlg.muted_mask, 1 << 3);

        // Loud disconnects, then rejoins on slot 7 after a map change: still muted.
        let n2 = names(&[(0, "Me"), (5, "Quiet")]);
        dlg.identities.remove(&3);
        assert!(dlg.refresh_mask(&n2, Some(0)));
        assert_eq!(dlg.muted_mask, 0, "nobody muted while the player is gone");
        dlg.identities.insert(7, "STEAM_0:1:777".to_string());
        let n3 = names(&[(0, "Me"), (5, "Quiet"), (7, "loud-renamed")]);
        assert!(dlg.refresh_mask(&n3, Some(0)));
        assert_eq!(dlg.muted_mask, 1 << 7);
        // Another player taking the old slot 3 is NOT muted.
        dlg.identities.insert(3, "STEAM_0:1:9999".to_string());
        let n4 = names(&[(0, "Me"), (3, "Stranger"), (7, "x")]);
        dlg.refresh_mask(&n4, Some(0));
        assert_eq!(dlg.muted_mask, 1 << 7);
        // Unmuting by identity.
        dlg.sync_players(&n4, Some(0));
        dlg.list.selected_row = dlg.slot_order.iter().position(|&s| s == 7);
        assert_eq!(dlg.toggle_mute_selected().as_deref(), Some("vban 0"));
        assert!(dlg.muted_ids.is_empty());
    }

    #[test]
    fn gap_281_voice_ban_file_round_trips_in_the_retail_layout() {
        let mut ids = std::collections::BTreeSet::new();
        ids.insert(player_voice_id("STEAM_0:1:777"));
        ids.insert(player_voice_id("Loud"));
        let bytes = encode_voice_ban_file(&ids);
        assert_eq!(&bytes[..4], &1u32.to_le_bytes());
        assert_eq!(bytes.len(), 4 + 2 * 16);
        assert_eq!(decode_voice_ban_file(&bytes), ids);
        // Wrong version / truncated trailing id / empty input never panic and never half-load.
        let mut bad = bytes.clone();
        bad[0] = 9;
        assert!(decode_voice_ban_file(&bad).is_empty());
        assert_eq!(decode_voice_ban_file(&bytes[..bytes.len() - 3]).len(), 1);
        assert!(decode_voice_ban_file(&[]).is_empty());
        assert_ne!(player_voice_id("a"), player_voice_id("b"));
    }

    #[test]
    fn gap_171_loading_dual_progress_escape_cancels_and_demo_time_label_formats_mm_ss() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));
        let mut rt = VguiRuntime::default();
        let vfs = cs_vfs::Vfs::from_memory([(
            "resource/LoadingDialogDualProgress.res".to_string(),
            br#""Resource/LoadingDialogDualProgress.res"
{
    "LoadingDialog" { "ControlName" "Frame" "wide" "380" "tall" "176" }
    "CancelButton" { "ControlName" "Button" "labelText" "Abort Download" }
}"#
            .to_vec(),
        )]);
        let d = DialogRenderCtx {
            vfs: Some(&vfs),
            loc: None,
            palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
            steam_icon: None,
        };

        let mut loading = LoadingDialogUi {
            visible: true,
            status_text: "Downloading...".into(),
            progress: 0.5,
            secondary_progress: Some(("maps/de_dust2.bsp".into(), 0.25)),
            vac_secure: false,
        };
        ctx.begin_pass(egui::RawInput {
            screen_rect: Some(screen),
            events: vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }],
            ..Default::default()
        });
        let cancelled = loading.show(&ctx, &mut rt, &d);
        let mut out = ctx.end_pass();
        out.textures_delta.clear();
        assert!(cancelled, "Escape must cancel LoadingDialogUi");
        assert!(!loading.visible);
        assert_eq!(
            rt.doc_window_size("resource/LoadingDialogDualProgress.res", [0.0, 0.0]),
            [380.0, 176.0]
        );

        let demo = DemoPlayerUi {
            open: true,
            current_secs: 75.4,
            duration_secs: 185.0,
            ..Default::default()
        };
        assert_eq!(demo.formatted_time_label(), "01:15 / 03:05");

        let demo_ticks = DemoPlayerUi {
            open: true,
            tick: 6500,
            total_ticks: 12000,
            current_secs: 0.0,
            duration_secs: 0.0,
            ..Default::default()
        };
        assert_eq!(demo_ticks.formatted_time_label(), "01:05 / 02:00");
    }
}
