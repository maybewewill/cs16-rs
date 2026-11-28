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
    TrackerCtx, VguiRuntime, draw_tracker_button_rect, draw_tracker_close_button,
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
        let primary_res = match (self.secondary_progress.is_some(), self.vac_secure) {
            (true, true) => "resource/LoadingDialogDualProgressVAC.res",
            (true, false) => "resource/LoadingDialogDualProgress.res",
            (false, true) => "resource/LoadingDialogVAC.res",
            (false, false) => "resource/LoadingDialog.res",
        };
        let fallback_res = if self.secondary_progress.is_some() {
            "resource/LoadingDialogDualProgress.res"
        } else {
            "resource/LoadingDialog.res"
        };
        if let Some(v) = d.vfs {
            runtime.load_res(v, primary_res);
            if primary_res != fallback_res {
                runtime.load_res(v, fallback_res);
            }
        }
        let res_path = if runtime.doc(primary_res).is_some() {
            primary_res
        } else {
            fallback_res
        };
        let default_sz = match (self.secondary_progress.is_some(), self.vac_secure) {
            (true, true) => [380.0, 256.0],
            (true, false) => [380.0, 176.0],
            (false, true) => [380.0, 215.0],
            (false, false) => [380.0, 112.0],
        };
        let frame = runtime.doc_window_size(res_path, default_sz);
        let cancel_lbl = runtime
            .doc_label(res_path, "CancelButton", d.loc)
            .unwrap_or_else(|| "Cancel".to_string());
        // `CLoadingDialog::OnKeyCodeTyped` (`GameUI.dll` `0x1002da90`): `KEY_ESCAPE` (70) runs
        // `OnCommand("Cancel")`, i.e. exactly what the Cancel button does.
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
                default_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                min_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                // `.res` coordinates are relative to the frame; content starts one 8px margin in.
                let origin = ui.min_rect().min - Vec2::splat(8.0);
                let dual = self.secondary_progress.is_some();
                let place = |rt: &VguiRuntime, field: &str, fb: [f32; 4]| -> Rect {
                    let r = res_abs_rect(rt, res_path, field, fb);
                    Rect::from_min_size(
                        Pos2::new(origin.x + r[0], origin.y + r[1]),
                        Vec2::new(r[2], r[3]),
                    )
                };
                let (fb_info, fb_bar, fb_cancel) = if dual {
                    (
                        [20.0, 34.0, 340.0, 24.0],
                        [20.0, 58.0, 260.0, 24.0],
                        [288.0, 132.0, 72.0, 24.0],
                    )
                } else {
                    (
                        [20.0, 34.0, 340.0, 24.0],
                        [20.0, 64.0, 260.0, 24.0],
                        [288.0, 64.0, 72.0, 24.0],
                    )
                };
                let info_r = place(rt, "InfoLabel", fb_info);
                let bar_r = place(rt, "Progress", fb_bar);
                let cancel_r = place(rt, "CancelButton", fb_cancel);
                ui.allocate_rect(
                    Rect::from_min_size(origin, Vec2::new(frame[0], frame[1])),
                    Sense::hover(),
                );
                // `InfoLabel` is `dulltext`; its `.res` text is replaced by the status line.
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    info_r,
                    &status,
                    "Default",
                    TextAlignment::West,
                    d.palette.dim_text,
                    false,
                    true,
                );
                draw_vgui_progress_bar(ui.painter(), bar_r, self.progress, d.palette);
                if draw_tracker_button_rect(
                    ui,
                    rt,
                    &tc,
                    "dlg_loading_cancel",
                    cancel_r,
                    &cancel_lbl,
                    TextAlignment::West,
                    false,
                    true,
                )
                .clicked()
                {
                    cancel_clicked = true;
                }
                if let Some((ref label, frac)) = self.secondary_progress {
                    let sub_r = place(rt, "SecondaryProgressLabel", [20.0, 90.0, 340.0, 24.0]);
                    let bar2_r = place(rt, "Progress2", [20.0, 132.0, 260.0, 24.0]);
                    paint_tracker_label_rect(
                        ui.painter(),
                        rt,
                        &tc,
                        sub_r,
                        label,
                        "Default",
                        TextAlignment::West,
                        d.palette.dim_text,
                        false,
                        true,
                    );
                    draw_vgui_progress_bar(ui.painter(), bar2_r, frac, d.palette);
                }
                // `LoadingDialogVAC.res` / `LoadingDialogDualProgressVAC.res` (`GameUI.dll`
                // `0x1002de06`, `0x1002ded8`): render `Divider1`, `VACImage` (`resource/icon_vac`),
                // and `VACInfoLabel` (`#VAC_ConnectingToSecureServer`).
                if self.vac_secure {
                    let (fb_div, fb_img, fb_vac_lbl) = if dual {
                        (
                            [20.0, 168.0, 340.0, 2.0],
                            [30.0, 190.0, 64.0, 64.0],
                            [90.0, 180.0, 260.0, 60.0],
                        )
                    } else {
                        (
                            [20.0, 104.0, 340.0, 2.0],
                            [30.0, 130.0, 64.0, 64.0],
                            [90.0, 120.0, 260.0, 74.0],
                        )
                    };
                    let div_r = place(rt, "Divider1", fb_div);
                    ui.painter()
                        .rect_filled(div_r, CornerRadius::ZERO, d.palette.control_dark_bg);
                    paint_vgui_bevel(ui.painter(), div_r, false, d.palette);

                    let vac_img_r = place(rt, "VACImage", fb_img);
                    let raw_img = rt
                        .doc(res_path)
                        .and_then(|doc| doc.find("VACImage"))
                        .map(|s| s.image.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "resource/icon_vac".to_string());
                    let img_lower = raw_img.to_ascii_lowercase();
                    let vac_img_path = if img_lower.ends_with(".tga")
                        || img_lower.ends_with(".bmp")
                        || img_lower.ends_with(".png")
                    {
                        raw_img
                    } else {
                        format!("{raw_img}.tga")
                    };
                    if let Some(tex) = rt.ensure_texture(ctx, d.vfs, &vac_img_path) {
                        ui.painter().image(
                            tex.id(),
                            vac_img_r,
                            Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }

                    let vac_lbl_r = place(rt, "VACInfoLabel", fb_vac_lbl);
                    let vac_text = rt
                        .doc_label(res_path, "VACInfoLabel", d.loc)
                        .or_else(|| {
                            d.loc
                                .map(|l| l.resolve("#VAC_ConnectingToSecureServer").to_string())
                                .filter(|s| !s.is_empty() && !s.starts_with('#'))
                        })
                        .unwrap_or_else(|| {
                            "Note: This server is VAC-secured.\n\nCheating will result in a permanent ban."
                                .to_string()
                        });
                    paint_tracker_label_rect(
                        ui.painter(),
                        rt,
                        &tc,
                        vac_lbl_r,
                        &vac_text,
                        "Default",
                        TextAlignment::West,
                        d.palette.base_text,
                        true,
                        true,
                    );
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
    for (half, seed) in [0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15]
        .into_iter()
        .enumerate()
    {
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
            runtime.load_res(v, PLAYER_LIST_RES);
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

        let frame_base = runtime.doc_window_size(PLAYER_LIST_RES, [467.0, 388.0]);
        let dlg_w = (frame_base[0] * s).round();
        let dlg_h = (frame_base[1] * s).round();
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
        let mute_lbl = runtime
            .doc_label(PLAYER_LIST_RES, "MuteButton", d.loc)
            .unwrap_or_else(|| loc_or("#GameUI_MuteIngameVoice", "Mute in-game voice"));
        let close_lbl = runtime
            .doc_label(PLAYER_LIST_RES, "Button1", d.loc)
            .unwrap_or_else(|| loc_or("#GameUI_Close", "Close"));

        let list_base = res_abs_rect(
            runtime,
            PLAYER_LIST_RES,
            "PlayerList",
            [28.0, 38.0, 410.0, 279.0],
        );
        let mute_base = res_abs_rect(
            runtime,
            PLAYER_LIST_RES,
            "MuteButton",
            [173.0, 326.0, 144.0, 24.0],
        );
        let close_base = res_abs_rect(
            runtime,
            PLAYER_LIST_RES,
            "Button1",
            [352.0, 352.0, 86.0, 24.0],
        );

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
                    dlg_min + Vec2::new(((frame_base[0] - 25.0) * s).round(), (8.0 * s).round()),
                    Vec2::splat((18.0 * s).round()),
                );
                if draw_tracker_close_button(ui, runtime, &tc, "plist_close", close_r) {
                    close_now = true;
                }

                let list_r = Rect::from_min_size(
                    dlg_min + Vec2::new((list_base[0] * s).round(), (list_base[1] * s).round()),
                    Vec2::new((list_base[2] * s).round(), (list_base[3] * s).round()),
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
                    dlg_min + Vec2::new((mute_base[0] * s).round(), (mute_base[1] * s).round()),
                    Vec2::new((mute_base[2] * s).round(), (mute_base[3] * s).round()),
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
                    dlg_min + Vec2::new((close_base[0] * s).round(), (close_base[1] * s).round()),
                    Vec2::new((close_base[2] * s).round(), (close_base[3] * s).round()),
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
    /// Modal `DemoPlayerFileDialog.res` child window (`GameUI.dll` `0x100270da`).
    pub file_dialog_open: bool,
    pub file_dialog_selected: Option<usize>,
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
            file_dialog_open: false,
            file_dialog_selected: None,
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
            "faster" => self.speed = (self.speed * 2.0).min(4.0),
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

    /// Current demo time in seconds (`CDemoPlayerDialog` reads the module clock; before the
    /// duration is known the 100 Hz tick counter stands in).
    fn current_time_secs(&self) -> f64 {
        if self.duration_secs > 0.0 {
            self.current_secs.max(0.0)
        } else {
            f64::from(self.tick) / 100.0
        }
    }

    /// Retail `TimeLabel` text: `#Valve_ViewDemoStatus` (`"%s1  %s2  %s3"`) filled with the
    /// `MM:SS:CC` clock, the speed (`#Valve_x_*`) and the transport state (`#Valve_Playing`,
    /// `#Valve_Paused`, `#Valve_Stopped`); see `GameUI.dll` `0x10026b50`.
    pub fn formatted_time_label(&self, loc: Option<&LocalizationTable>) -> String {
        let tr = |token: &str, fallback: &str| -> String {
            loc.map(|l| l.resolve(token))
                .filter(|t| !t.is_empty() && !t.starts_with('#'))
                .map_or_else(|| fallback.to_string(), str::to_string)
        };
        let state = match self.state {
            DemoTransportState::Playing => tr("#Valve_Playing", "Playing"),
            DemoTransportState::Paused => tr("#Valve_Paused", "Paused"),
            DemoTransportState::Stopped => tr("#Valve_Stopped", "Stopped"),
        };
        // `speed` is compared exactly against 0.25 / 0.5 / 2.0 / 4.0; anything else is `x1`.
        let speed = if self.speed == 0.25 {
            tr("#Valve_x_1_4", "x1/4")
        } else if self.speed == 0.5 {
            tr("#Valve_x_1_2", "x1/2")
        } else if self.speed == 2.0 {
            tr("#Valve_x_2", "x2")
        } else if self.speed == 4.0 {
            tr("#Valve_x_4", "x4")
        } else {
            tr("#Valve_x_1", "x1")
        };
        tr("#Valve_ViewDemoStatus", "%s1  %s2  %s3")
            .replace("%s1", &demo_clock_string(self.current_time_secs()))
            .replace("%s2", &speed)
            .replace("%s3", &state)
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
            runtime.load_res(v, DEMO_PLAYER_RES);
            runtime.load_res(v, "resource/DemoPlayerFileDialog.res");
        }
        // `CDemoPlayerDialog` ctor (`GameUI.dll` `0x100259c3..0x100259f8`): `464x96` (`0x1d0 x 0x60`)
        // normally (`464x128` only when `IsMasterMode()` is active).
        let frame = [464.0_f32, 96.0];
        let mut still_open = self.open;
        show_tracker_window(
            ctx,
            runtime,
            &mut still_open,
            &TrackerWindowCfg {
                id: "cs16_vgui_demoplayer",
                title: "Demo Player",
                default_pos: Pos2::new(200.0, 340.0),
                default_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                min_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                let origin = ui.min_rect().min - Vec2::splat(8.0);
                let place = |rt: &VguiRuntime, field: &str, fb: [f32; 4]| -> Rect {
                    let r = res_abs_rect(rt, DEMO_PLAYER_RES, field, fb);
                    Rect::from_min_size(
                        Pos2::new(origin.x + r[0], origin.y + r[1]),
                        Vec2::new(r[2], r[3]),
                    )
                };
                ui.allocate_rect(
                    Rect::from_min_size(origin, Vec2::new(frame[0], frame[1])),
                    Sense::hover(),
                );
                // `TimeSlider`: the port keeps tick resolution so seeking stays exact.
                let slider_r = place(rt, "TimeSlider", [4.0, 32.0, 456.0, 32.0]);
                let prev_tick = self.tick;
                let mut slider_ui = ui.new_child(egui::UiBuilder::new().max_rect(slider_r));
                slider_ui.spacing_mut().slider_width = slider_r.width() - 8.0;
                if slider_ui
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
                for (field, lbl, act, icon_path, fb) in [
                    (
                        "StartButton",
                        "|<",
                        "start",
                        "resource/icon_start.tga",
                        [56.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "SlowerButton",
                        "<<",
                        "slower",
                        "resource/icon_slower.tga",
                        [84.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "StepBButton",
                        "<",
                        "stepb",
                        "resource/icon_stepb.tga",
                        [112.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "PauseButton",
                        "||",
                        "pause",
                        "resource/icon_pause.tga",
                        [140.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "PlayButton",
                        ">",
                        "play",
                        "resource/icon_play.tga",
                        [168.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "StepFButton",
                        ">",
                        "stepf",
                        "resource/icon_stepf.tga",
                        [196.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "FasterButton",
                        ">>",
                        "faster",
                        "resource/icon_faster.tga",
                        [224.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "EndButton",
                        ">|",
                        "end",
                        "resource/icon_end.tga",
                        [252.0, 64.0, 24.0, 24.0],
                    ),
                    (
                        "StopButton",
                        "[]",
                        "stop",
                        "resource/icon_stop.tga",
                        [426.0, 64.0, 24.0, 24.0],
                    ),
                ] {
                    let btn_r = place(rt, field, fb);
                    let tex = rt.ensure_texture(ctx, d.vfs, icon_path);
                    let resp = ui.interact(
                        btn_r,
                        ui.make_persistent_id(("cs16_demo_btn", act)),
                        Sense::click(),
                    );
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
                // `TimeLabel` (284,64,142x24, west-aligned, not dull).
                let time_r = place(rt, "TimeLabel", [284.0, 64.0, 142.0, 24.0]);
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    time_r,
                    &self.formatted_time_label(d.loc),
                    "Default",
                    TextAlignment::West,
                    d.palette.base_text,
                    false,
                    true,
                );
                // `LoadButton` (12,64,24x24): uses `resource/icon_load.tga` when available and
                // unconditionally opens `DemoPlayerFileDialog.res` (`GameUI.dll` `0x100270da`).
                let load_r = place(rt, "LoadButton", [12.0, 64.0, 24.0, 24.0]);
                let load_tex = rt.ensure_texture(ctx, d.vfs, "resource/icon_load.tga");
                let load_clicked = if let Some(t) = load_tex {
                    let resp = ui.interact(
                        load_r,
                        ui.make_persistent_id("dlg_demo_load"),
                        Sense::click(),
                    );
                    rt.track_interactive("demo_load", &resp);
                    let down = resp.is_pointer_button_down_on();
                    let bg = if down {
                        d.palette.window_bg
                    } else if resp.hovered() {
                        d.palette.control_dark_bg
                    } else {
                        d.palette.control_bg
                    };
                    ui.painter().rect_filled(load_r, CornerRadius::ZERO, bg);
                    paint_vgui_bevel(ui.painter(), load_r, !down, d.palette);
                    ui.painter().image(
                        t.id(),
                        load_r.shrink(3.0),
                        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                    resp.clicked()
                } else {
                    draw_tracker_button_rect(
                        ui,
                        rt,
                        &tc,
                        "dlg_demo_load",
                        load_r,
                        "...",
                        TextAlignment::Center,
                        true,
                        true,
                    )
                    .clicked()
                };
                if load_clicked {
                    self.file_dialog_open = true;
                    if self.available_demos.is_empty()
                        && let Some(v) = d.vfs
                    {
                        self.available_demos = v.list_dir("", Some("dem"));
                    }
                }
            },
        );
        if self.file_dialog_open {
            self.show_file_dialog(ctx, runtime, d, &mut actions);
        }
        if !still_open {
            self.open = false;
            self.file_dialog_open = false;
        }
        actions
    }

    fn show_file_dialog(
        &mut self,
        ctx: &egui::Context,
        runtime: &mut VguiRuntime,
        d: &DialogRenderCtx<'_>,
        actions: &mut Vec<DemoUiAction>,
    ) {
        if self.available_demos.is_empty()
            && let Some(v) = d.vfs
        {
            self.available_demos = v.list_dir("", Some("dem"));
        }
        let loc_or = |tok: &str, fb: &str| -> String {
            d.loc
                .map(|l| l.resolve(tok))
                .filter(|r| !r.is_empty() && !r.starts_with('#'))
                .map_or_else(|| fb.to_string(), str::to_string)
        };
        let title = loc_or("#GameUI_LoadDemo", "Choose Demo File");
        let load_lbl = runtime
            .doc_label(DEMO_PLAYER_FILE_RES, "LoadButton", d.loc)
            .unwrap_or_else(|| loc_or("#GameUI_Load", "Load"));
        let cancel_lbl = runtime
            .doc_label(DEMO_PLAYER_FILE_RES, "CancelButton", d.loc)
            .unwrap_or_else(|| loc_or("#GameUI_Cancel", "Cancel"));
        let col_demo = loc_or("#GameUI_DemoFile", "Demo File");
        // `CDemoPlayerFileDialog` ctor (`GameUI.dll` `0x10027001`): 278 (`0x116`) wide, 380 tall.
        let frame = [278.0_f32, 380.0];
        let mut still_open = self.file_dialog_open;
        let mut close_now = ctx.input(|i| i.key_pressed(Key::Escape));
        let rows: Vec<Vec<String>> = self
            .available_demos
            .iter()
            .map(|name| vec![name.clone()])
            .collect();
        show_tracker_window(
            ctx,
            runtime,
            &mut still_open,
            &TrackerWindowCfg {
                id: "cs16_vgui_demo_file_dialog",
                title: &title,
                default_pos: Pos2::new(260.0, 140.0),
                default_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                min_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                let origin = ui.min_rect().min - Vec2::splat(8.0);
                let place = |rt: &VguiRuntime, field: &str, fb: [f32; 4]| -> Rect {
                    let r = res_abs_rect(rt, DEMO_PLAYER_FILE_RES, field, fb);
                    Rect::from_min_size(
                        Pos2::new(origin.x + r[0], origin.y + r[1]),
                        Vec2::new(r[2], r[3]),
                    )
                };
                ui.allocate_rect(
                    Rect::from_min_size(origin, Vec2::new(frame[0], frame[1])),
                    Sense::hover(),
                );
                let list_r = place(rt, "DemoList", [10.0, 32.0, 258.0, 306.0]);
                let load_r = place(rt, "LoadButton", [136.0, 346.0, 64.0, 24.0]);
                let cancel_r = place(rt, "CancelButton", [204.0, 346.0, 64.0, 24.0]);
                let cols = [(col_demo.as_str(), (list_r.width() - 20.0).max(80.0))];
                let dbl = draw_tracker_list_panel_rect(
                    ui,
                    rt,
                    &tc,
                    "cs16_demo_file_list",
                    list_r,
                    &cols,
                    &rows,
                    &mut self.file_dialog_selected,
                );
                let picked_idx = dbl.or_else(|| {
                    if draw_tracker_button_rect(
                        ui,
                        rt,
                        &tc,
                        "dlg_demo_file_load",
                        load_r,
                        &load_lbl,
                        TextAlignment::West,
                        true,
                        self.file_dialog_selected.is_some(),
                    )
                    .clicked()
                    {
                        self.file_dialog_selected
                    } else {
                        None
                    }
                });
                if let Some(idx) = picked_idx
                    && let Some(name) = self.available_demos.get(idx).cloned()
                {
                    self.load_demo(&name);
                    actions.push(DemoUiAction::Load(name));
                    close_now = true;
                }
                if draw_tracker_button_rect(
                    ui,
                    rt,
                    &tc,
                    "dlg_demo_file_cancel",
                    cancel_r,
                    &cancel_lbl,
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
        if !still_open || close_now {
            self.file_dialog_open = false;
        }
    }
}

const PLAYER_LIST_RES: &str = "resource/PlayerListDialog.res";
const DEMO_PLAYER_RES: &str = "resource/DemoPlayerDialog.res";
const DEMO_PLAYER_FILE_RES: &str = "resource/DemoPlayerFileDialog.res";
const LOADING_ERROR_RES: &str = "resource/LoadingDialogError.res";

/// `"%02u:%02u:%02u"` clock of `GameUI.dll` `0x10026e75`: `(int)t / 60`, `(int)t % 60`, and
/// `(int)(t * 100) % 100` (hundredths), i.e. `MM:SS:CC`.
pub fn demo_clock_string(secs: f64) -> String {
    let whole = secs.max(0.0) as i64;
    let hundredths = (secs.max(0.0) * 100.0) as i64 % 100;
    format!("{:02}:{:02}:{:02}", whole / 60, whole % 60, hundredths)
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
fn res_abs_rect(
    runtime: &VguiRuntime,
    doc_path: &str,
    field: &str,
    fallback: [f32; 4],
) -> [f32; 4] {
    use cs_assets::vgui_res::VguiCoord;
    let Some(spec) = runtime.doc(doc_path).and_then(|d| d.find(field)) else {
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
                    let r = res_abs_rect(rt, SERVER_PASSWORD_RES, field, fb);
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

    /// `CLoadingDialog::SetupControlSettingsForErrorDisplay` (`GameUI.dll` `0x1002e085`):
    /// overrides `LoadingDialogError.res`'s `CancelButton` `"#GameUI_Cancel"` to `"#GameUI_Close"`.
    pub fn close_button_label(loc: Option<&LocalizationTable>) -> String {
        loc.map(|l| l.resolve("#GameUI_Close"))
            .filter(|s| !s.is_empty() && !s.starts_with('#'))
            .map_or_else(|| "Close".to_string(), str::to_string)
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
            runtime.load_res(v, LOADING_ERROR_RES);
        }
        let frame = runtime.doc_window_size(LOADING_ERROR_RES, [380.0, 136.0]);
        let close_lbl = Self::close_button_label(d.loc);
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
                default_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                min_size: Vec2::new(frame[0] - 16.0, frame[1] - 16.0),
                resizable: false,
                palette: d.palette,
                steam_icon: d.steam_icon,
                vfs: d.vfs,
            },
            |ui, rt| {
                let tc = dialog_tracker_ctx(ctx, d);
                let origin = ui.min_rect().min - Vec2::splat(8.0);
                let place = |rt: &VguiRuntime, field: &str, fb: [f32; 4]| -> Rect {
                    let r = res_abs_rect(rt, LOADING_ERROR_RES, field, fb);
                    Rect::from_min_size(
                        Pos2::new(origin.x + r[0], origin.y + r[1]),
                        Vec2::new(r[2], r[3]),
                    )
                };
                ui.allocate_rect(
                    Rect::from_min_size(origin, Vec2::new(frame[0], frame[1])),
                    Sense::hover(),
                );
                let msg_r = place(rt, "InfoLabel", [20.0, 32.0, 340.0, 62.0]);
                let btn_r = place(rt, "CancelButton", [288.0, 98.0, 72.0, 24.0]);
                paint_tracker_label_rect(
                    ui.painter(),
                    rt,
                    &tc,
                    msg_r,
                    &self.message,
                    "Default",
                    TextAlignment::NorthWest,
                    d.palette.dim_text,
                    true,
                    true,
                );
                if draw_tracker_button_rect(
                    ui,
                    rt,
                    &tc,
                    "dlg_err_ok",
                    btn_r,
                    &close_lbl,
                    TextAlignment::West,
                    false,
                    true,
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

    fn collect_rects(shape: &egui::Shape, out: &mut Vec<Rect>) {
        match shape {
            egui::Shape::Rect(r) => out.push(r.rect),
            egui::Shape::Vec(v) => v.iter().for_each(|s| collect_rects(s, out)),
            _ => {}
        }
    }

    fn run_loading(
        loading: &mut LoadingDialogUi,
        rt: &mut VguiRuntime,
        escape: bool,
    ) -> (bool, Vec<Rect>) {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 768.0));
        let d = DialogRenderCtx {
            vfs: None,
            loc: None,
            palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
            steam_icon: None,
        };
        let events = if escape {
            vec![egui::Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]
        } else {
            Vec::new()
        };
        // A new egui Window only sizes itself on its first pass; paint on the second.
        let mut cancelled = false;
        let mut out = egui::FullOutput::default();
        for pass in 0..2 {
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(screen),
                events: if pass == 1 {
                    events.clone()
                } else {
                    Vec::new()
                },
                ..Default::default()
            });
            cancelled = loading.show(&ctx, rt, &d);
            out = ctx.end_pass();
            out.textures_delta.clear();
            if cancelled {
                break;
            }
        }
        let mut rects = Vec::new();
        for cs in &out.shapes {
            collect_rects(&cs.shape, &mut rects);
        }
        (cancelled, rects)
    }

    const DUAL_RES: &str = r#""Resource/LoadingDialogDualProgress.res"
{
    "LoadingDialog" { "ControlName" "Frame" "xpos" "0" "ypos" "0" "wide" "400" "tall" "200" }
    "progress" { "ControlName" "ProgressBar" "fieldName" "Progress" "xpos" "20" "ypos" "58" "wide" "260" "tall" "24" }
    "Progress2" { "ControlName" "ProgressBar" "fieldName" "Progress2" "xpos" "50" "ypos" "110" "wide" "200" "tall" "30" }
    "CancelButton" { "ControlName" "Button" "fieldName" "CancelButton" "xpos" "288" "ypos" "132" "wide" "72" "tall" "24" "labelText" "Abort" }
}"#;

    /// `CLoadingDialog::OnKeyCodeTyped` (`GameUI.dll` `0x1002da90`): `KEY_ESCAPE` runs
    /// `OnCommand("Cancel")` -- the same path as the Cancel button.
    #[test]
    fn gap_171_escape_cancels_the_loading_dialog() {
        let mut rt = VguiRuntime::default();
        let mut loading = LoadingDialogUi {
            visible: true,
            status_text: "Downloading...".into(),
            progress: 0.5,
            ..Default::default()
        };
        let (cancelled, _) = run_loading(&mut loading, &mut rt, false);
        assert!(!cancelled);
        assert!(loading.visible);
        let (cancelled, _) = run_loading(&mut loading, &mut rt, true);
        assert!(cancelled, "Escape must cancel LoadingDialogUi");
        assert!(!loading.visible);
    }

    /// The dual-progress layout comes from `LoadingDialogDualProgress.res`: moving a control in
    /// the `.res` moves the painted bar by exactly that delta.
    #[test]
    fn gap_171_dual_progress_res_drives_bar_geometry() {
        let mut rt = VguiRuntime::default();
        rt.insert_res("resource/LoadingDialogDualProgress.res", DUAL_RES);
        let mut loading = LoadingDialogUi {
            visible: true,
            status_text: "Downloading...".into(),
            progress: 0.5,
            secondary_progress: Some(("maps/de_dust2.bsp".into(), 0.25)),
            vac_secure: false,
        };
        let (_, rects) = run_loading(&mut loading, &mut rt, false);
        let bar1 = rects
            .iter()
            .find(|r| (r.width(), r.height()) == (260.0, 24.0))
            .expect("Progress bar painted at the .res size");
        let bar2 = rects
            .iter()
            .find(|r| (r.width(), r.height()) == (200.0, 30.0))
            .expect("Progress2 bar painted at the .res size");
        assert_eq!(bar2.min.x - bar1.min.x, 50.0 - 20.0);
        assert_eq!(bar2.min.y - bar1.min.y, 110.0 - 58.0);
        let cancel = rects
            .iter()
            .find(|r| (r.width(), r.height()) == (72.0, 24.0))
            .expect("Cancel button painted at the .res size");
        assert_eq!(cancel.min.x - bar1.min.x, 288.0 - 20.0);
        assert_eq!(cancel.min.y - bar1.min.y, 132.0 - 58.0);

        // Same dialog, different .res coordinates -> different geometry.
        let moved = DUAL_RES.replace("\"ypos\" \"110\"", "\"ypos\" \"150\"");
        rt.insert_res("resource/LoadingDialogDualProgress.res", &moved);
        let (_, rects) = run_loading(&mut loading, &mut rt, false);
        let bar1 = rects
            .iter()
            .find(|r| (r.width(), r.height()) == (260.0, 24.0))
            .unwrap();
        let bar2 = rects
            .iter()
            .find(|r| (r.width(), r.height()) == (200.0, 30.0))
            .unwrap();
        assert_eq!(bar2.min.y - bar1.min.y, 150.0 - 58.0);
    }

    /// `GameUI.dll` `0x10026e75`: `sprintf("%02u:%02u:%02u", t/60, t%60, (t*100)%100)`,
    /// placed in `#Valve_ViewDemoStatus` with the speed and state strings.
    #[test]
    fn gap_171_demo_time_label_is_mm_ss_cc_status_line() {
        assert_eq!(demo_clock_string(0.0), "00:00:00");
        assert_eq!(demo_clock_string(75.4), "01:15:40");
        assert_eq!(demo_clock_string(3725.25), "62:05:25");
        assert_eq!(demo_clock_string(-3.0), "00:00:00");

        let mut demo = DemoPlayerUi {
            open: true,
            current_secs: 75.4,
            duration_secs: 185.0,
            state: DemoTransportState::Playing,
            ..Default::default()
        };
        assert_eq!(demo.formatted_time_label(None), "01:15:40  x1  Playing");
        demo.speed = 0.25;
        demo.state = DemoTransportState::Paused;
        assert_eq!(demo.formatted_time_label(None), "01:15:40  x1/4  Paused");
        demo.speed = 4.0;
        demo.state = DemoTransportState::Stopped;
        assert_eq!(demo.formatted_time_label(None), "01:15:40  x4  Stopped");
        // Retail only knows x1/4, x1/2, x1, x2, x4: "faster" tops out at x4.
        demo.speed = 2.0;
        demo.step_command("faster");
        demo.step_command("faster");
        assert_eq!(demo.speed, 4.0);

        // Duration unknown: the 100 Hz tick counter stands in for the clock.
        let ticks = DemoPlayerUi {
            tick: 6500,
            ..Default::default()
        };
        assert_eq!(ticks.formatted_time_label(None), "01:05:00  x1  Stopped");

        // Localization table drives #Valve_ViewDemoStatus / speed / state tokens.
        let mut loc = LocalizationTable::default();
        loc.insert_text(
            "\"lang\"\n{\n\"Tokens\"\n{\n\"Valve_ViewDemoStatus\" \"%s1 | %s2 | %s3\"\n\"Valve_Playing\" \"RUN\"\n\"Valve_x_2\" \"2X\"\n}\n}\n",
        );
        demo.speed = 2.0;
        demo.state = DemoTransportState::Playing;
        assert_eq!(demo.formatted_time_label(Some(&loc)), "01:15:40 | 2X | RUN");
    }

    #[test]
    fn gap_171_player_list_error_and_demo_file_dialogs_follow_res_geometry() {
        let d = DialogRenderCtx {
            vfs: None,
            loc: None,
            palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
            steam_icon: None,
        };
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 720.0));

        // 1. PlayerListDialog.res moves MuteButton and Button1 by exact .res deltas.
        let plist_res = r#""Resource/PlayerListDialog.res"
{
    "PlayerListDialog" { "ControlName" "CPlayerListDialog" "wide" "480" "tall" "400" }
    "PlayerList" { "ControlName" "ListPanel" "fieldName" "PlayerList" "xpos" "28" "ypos" "38" "wide" "410" "tall" "279" }
    "MuteButton" { "ControlName" "Button" "fieldName" "MuteButton" "xpos" "160" "ypos" "330" "wide" "150" "tall" "24" "labelText" "Mute" }
    "Button1" { "ControlName" "Button" "fieldName" "Button1" "xpos" "350" "ypos" "360" "wide" "90" "tall" "24" "labelText" "Close" }
}"#;
        let run_plist = |res: &str| -> Vec<Rect> {
            let ctx = egui::Context::default();
            let mut rt = VguiRuntime::default();
            rt.insert_res(PLAYER_LIST_RES, res);
            let mut dlg = PlayerListDialogUi {
                open: true,
                ..Default::default()
            };
            let n = names(&[(0, "Me"), (1, "Alice")]);
            let mut out = egui::FullOutput::default();
            for _pass in 0..2 {
                ctx.begin_pass(egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                });
                let _ = dlg.show(&ctx, &mut rt, &n, Some(0), &d);
                out = ctx.end_pass();
                out.textures_delta.clear();
            }
            let mut rects = Vec::new();
            for cs in &out.shapes {
                collect_rects(&cs.shape, &mut rects);
            }
            rects
        };
        let r1 = run_plist(plist_res);
        let mute1 = r1
            .iter()
            .find(|r| (r.width(), r.height()) == (150.0, 24.0))
            .expect("PlayerList MuteButton painted at .res size");
        let close1 = r1
            .iter()
            .find(|r| (r.width(), r.height()) == (90.0, 24.0))
            .expect("PlayerList Button1 painted at .res size");
        assert_eq!(close1.min.x - mute1.min.x, 350.0 - 160.0);
        assert_eq!(close1.min.y - mute1.min.y, 360.0 - 330.0);

        let moved_plist = plist_res.replace("\"ypos\" \"360\"", "\"ypos\" \"372\"");
        let r2 = run_plist(&moved_plist);
        let mute2 = r2
            .iter()
            .find(|r| (r.width(), r.height()) == (150.0, 24.0))
            .unwrap();
        let close2 = r2
            .iter()
            .find(|r| (r.width(), r.height()) == (90.0, 24.0))
            .unwrap();
        assert_eq!(close2.min.y - mute2.min.y, 372.0 - 330.0);

        // 2. LoadingDialogError.res drives DisconnectErrorDialog CancelButton size and position,
        //    and `SetupControlSettingsForErrorDisplay` (`GameUI.dll 0x1002e085`) overrides retail
        //    `"#GameUI_Cancel"` to `"#GameUI_Close"` ("Close").
        let err_res = r##""Resource/LoadingDialogError.res"
{
    "LoadingDialog" { "ControlName" "Frame" "wide" "380" "tall" "136" }
    "InfoLabel" { "ControlName" "Label" "fieldName" "InfoLabel" "xpos" "20" "ypos" "32" "wide" "340" "tall" "62" }
    "CancelButton" { "ControlName" "Button" "fieldName" "CancelButton" "xpos" "280" "ypos" "96" "wide" "76" "tall" "26" "labelText" "#GameUI_Cancel" }
}"##;
        let mut err_loc = LocalizationTable::default();
        err_loc.insert_text(
            "\"lang\"\n{\n\"Tokens\"\n{\n\"GameUI_Cancel\" \"Cancel\"\n\"GameUI_Close\" \"Close\"\n}\n}\n",
        );
        let d_err = DialogRenderCtx {
            vfs: None,
            loc: Some(&err_loc),
            palette: d.palette,
            steam_icon: None,
        };
        let collect_texts = |shapes: &[egui::epaint::ClippedShape]| -> Vec<String> {
            fn walk(s: &egui::Shape, out: &mut Vec<String>) {
                match s {
                    egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
                    egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, out)),
                    _ => {}
                }
            }
            let mut out = Vec::new();
            for cs in shapes {
                walk(&cs.shape, &mut out);
            }
            out
        };
        let run_err = |res: &str, escape: bool| -> (bool, Vec<Rect>, Vec<String>) {
            let ctx = egui::Context::default();
            let mut rt = VguiRuntime::default();
            // Force missing font so `VguiFontAtlas` emits inspectable `Shape::Text` with exact strings.
            rt.tracker_scheme.fonts.fonts.insert(
                "default".into(),
                vec![cs_assets::vgui_font::SchemeFontVariant {
                    name: "NonExistentTestFont".into(),
                    tall: 14.0,
                    ..Default::default()
                }],
            );
            rt.insert_res(LOADING_ERROR_RES, res);
            let mut dlg = DisconnectErrorDialog::default();
            dlg.trigger("Error", "Server disconnected");
            let ev = if escape {
                vec![egui::Event::Key {
                    key: Key::Escape,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }]
            } else {
                Vec::new()
            };
            let mut out = egui::FullOutput::default();
            for pass in 0..2 {
                ctx.begin_pass(egui::RawInput {
                    screen_rect: Some(screen),
                    events: if pass == 1 { ev.clone() } else { Vec::new() },
                    ..Default::default()
                });
                dlg.show(&ctx, &mut rt, &d_err);
                out = ctx.end_pass();
                out.textures_delta.clear();
            }
            let mut rects = Vec::new();
            for cs in &out.shapes {
                collect_rects(&cs.shape, &mut rects);
            }
            let texts = collect_texts(&out.shapes);
            (dlg.open, rects, texts)
        };
        let (still_open, er, err_texts) = run_err(err_res, false);
        assert!(still_open);
        assert!(
            er.iter().any(|r| (r.width(), r.height()) == (76.0, 26.0)),
            "DisconnectErrorDialog CancelButton must follow LoadingDialogError.res dimensions"
        );
        assert!(
            err_texts.iter().any(|t| t == "Close"),
            "DisconnectErrorDialog must override retail #GameUI_Cancel to #GameUI_Close ('Close'); got {err_texts:?}"
        );
        assert!(
            !err_texts.iter().any(|t| t == "Cancel"),
            "DisconnectErrorDialog must not display raw 'Cancel'; got {err_texts:?}"
        );
        let (after_esc, _, _) = run_err(err_res, true);
        assert!(!after_esc, "Escape must dismiss DisconnectErrorDialog");

        // 3. DemoPlayerFileDialog.res drives DemoList/LoadButton/CancelButton geometry + Escape closes.
        let file_res = r#""Resource/DemoPlayerFileDialog"
{
    "DemoList" { "ControlName" "ListPanel" "fieldName" "DemoList" "xpos" "10" "ypos" "32" "wide" "258" "tall" "306" }
    "LoadButton" { "ControlName" "Button" "fieldName" "LoadButton" "xpos" "130" "ypos" "344" "wide" "66" "tall" "24" "labelText" "Load" }
    "CancelButton" { "ControlName" "Button" "fieldName" "CancelButton" "xpos" "204" "ypos" "344" "wide" "62" "tall" "24" "labelText" "Cancel" }
}"#;
        let ctx = egui::Context::default();
        let mut rt = VguiRuntime::default();
        rt.insert_res(DEMO_PLAYER_FILE_RES, file_res);
        let mut demo = DemoPlayerUi {
            open: true,
            file_dialog_open: true,
            available_demos: vec!["match.dem".into()],
            ..Default::default()
        };
        let mut out = egui::FullOutput::default();
        for _ in 0..2 {
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            });
            let _ = demo.show(&ctx, &mut rt, &d);
            out = ctx.end_pass();
            out.textures_delta.clear();
        }
        let mut frects = Vec::new();
        for cs in &out.shapes {
            collect_rects(&cs.shape, &mut frects);
        }
        let load_b = frects
            .iter()
            .find(|r| (r.width(), r.height()) == (66.0, 24.0))
            .expect("DemoPlayerFileDialog LoadButton painted at .res size");
        let cancel_b = frects
            .iter()
            .find(|r| (r.width(), r.height()) == (62.0, 24.0))
            .expect("DemoPlayerFileDialog CancelButton painted at .res size");
        assert_eq!(cancel_b.min.x - load_b.min.x, 204.0 - 130.0);

        // Escape closes DemoPlayerFileDialog without closing the main DemoPlayer window.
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
        let _ = demo.show(&ctx, &mut rt, &d);
        let mut out2 = ctx.end_pass();
        out2.textures_delta.clear();
        assert!(
            !demo.file_dialog_open,
            "Escape must close DemoPlayerFileDialog"
        );
        assert!(demo.open);
    }

    /// Minimal uncompressed 4x4 32bpp TGA for headless `.res` `ImagePanel` tests.
    fn tiny_tga_4x4() -> Vec<u8> {
        let mut tga = vec![0u8; 18 + 4 * 4 * 4];
        tga[2] = 2; // uncompressed true-color
        tga[12] = 4; // width = 4
        tga[14] = 4; // height = 4
        tga[16] = 32; // bpp = 32
        tga[17] = 0x28; // top-left origin + 8 alpha bits
        for px in tga[18..].as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
        }
        tga
    }

    #[test]
    fn gap_171_vac_loading_dialog_renders_divider_vac_image_and_info_label() {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 720.0));
        let vac_res = r##""Resource/LoadingDialog.res"
{
    "LoadingDialog" { "ControlName" "Frame" "wide" "380" "tall" "215" }
    "InfoLabel" { "ControlName" "Label" "fieldName" "InfoLabel" "xpos" "20" "ypos" "34" "wide" "340" "tall" "24" }
    "progress" { "ControlName" "ProgressBar" "fieldName" "Progress" "xpos" "20" "ypos" "64" "wide" "260" "tall" "24" }
    "CancelButton" { "ControlName" "Button" "fieldName" "CancelButton" "xpos" "288" "ypos" "64" "wide" "72" "tall" "24" "labelText" "Cancel" }
    "Divider1" { "ControlName" "Divider" "fieldName" "Divider1" "xpos" "20" "ypos" "104" "wide" "340" "tall" "2" "visible" "1" }
    "VACInfoLabel" { "ControlName" "Label" "fieldName" "VACInfoLabel" "xpos" "90" "ypos" "120" "wide" "260" "tall" "74" "visible" "1" "labelText" "#VAC_ConnectingToSecureServer" }
    "VACImage" { "ControlName" "ImagePanel" "fieldName" "VACImage" "xpos" "30" "ypos" "130" "wide" "64" "tall" "64" "visible" "1" "image" "resource/icon_vac" }
}"##;
        let vfs_mem = Vfs::from_memory([("resource/icon_vac.tga".to_string(), tiny_tga_4x4())]);
        let mut loc = LocalizationTable::default();
        loc.insert_text(
            "\"lang\"\n{\n\"Tokens\"\n{\n\"VAC_ConnectingToSecureServer\" \"VAC-secured server.\"\n}\n}\n",
        );

        let run_vac = |res_src: &str, vfs: &Vfs, dual: bool, missing_font: bool| {
            let ctx = egui::Context::default();
            let mut rt = VguiRuntime::default();
            if missing_font {
                rt.tracker_scheme.fonts.fonts.insert(
                    "default".into(),
                    vec![cs_assets::vgui_font::SchemeFontVariant {
                        name: "NonExistentTestFont".into(),
                        tall: 14.0,
                        ..Default::default()
                    }],
                );
            }
            if !res_src.is_empty() {
                let key = if dual {
                    "resource/LoadingDialogDualProgressVAC.res"
                } else {
                    "resource/LoadingDialogVAC.res"
                };
                rt.insert_res(key, res_src);
            }
            let d = DialogRenderCtx {
                vfs: Some(vfs),
                loc: Some(&loc),
                palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
                steam_icon: None,
            };
            let mut loading = LoadingDialogUi {
                visible: true,
                status_text: "Connecting...".into(),
                progress: 0.4,
                secondary_progress: dual.then(|| ("maps/de_dust2.bsp".into(), 0.25)),
                vac_secure: true,
            };
            let mut out = egui::FullOutput::default();
            for _ in 0..2 {
                ctx.begin_pass(egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                });
                let _ = loading.show(&ctx, &mut rt, &d);
                out = ctx.end_pass();
                out.textures_delta.clear();
            }
            let mut rects = Vec::new();
            let mut meshes = Vec::new();
            let mut texts = Vec::new();
            fn walk(
                s: &egui::Shape,
                rects: &mut Vec<Rect>,
                meshes: &mut Vec<Rect>,
                texts: &mut Vec<String>,
            ) {
                match s {
                    egui::Shape::Rect(r) => rects.push(r.rect),
                    egui::Shape::Mesh(m) => meshes.push(m.calc_bounds()),
                    egui::Shape::Text(t) => texts.push(t.galley.text().to_string()),
                    egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, rects, meshes, texts)),
                    _ => {}
                }
            }
            for cs in &out.shapes {
                walk(&cs.shape, &mut rects, &mut meshes, &mut texts);
            }
            (rects, meshes, texts)
        };

        let (rects1, meshes1, texts1) = run_vac(vac_res, &vfs_mem, false, true);
        let div1 = rects1
            .iter()
            .find(|r| (r.width(), r.height()) == (340.0, 2.0))
            .expect("LoadingDialogVAC must paint Divider1 (340x2)");
        let img1 = meshes1
            .iter()
            .find(|r| (r.width(), r.height()) == (64.0, 64.0))
            .expect("LoadingDialogVAC must paint VACImage (64x64)");
        assert_eq!(img1.min.x - div1.min.x, 30.0 - 20.0);
        assert_eq!(img1.min.y - div1.min.y, 130.0 - 104.0);
        assert!(
            texts1.iter().any(|t| t.contains("VAC-secured")),
            "LoadingDialogVAC must paint VACInfoLabel; got {texts1:?}"
        );

        // Moving VACImage in the .res moves the painted texture quad by the exact delta.
        let moved_vac = vac_res.replace("\"ypos\" \"130\"", "\"ypos\" \"142\"");
        let (rects2, meshes2, _) = run_vac(&moved_vac, &vfs_mem, false, true);
        let div2 = rects2
            .iter()
            .find(|r| (r.width(), r.height()) == (340.0, 2.0))
            .unwrap();
        let img2 = meshes2
            .iter()
            .find(|r| (r.width(), r.height()) == (64.0, 64.0))
            .unwrap();
        assert_eq!(img2.min.y - div2.min.y, 142.0 - 104.0);

        // Retail VFS verification: both LoadingDialogVAC.res and LoadingDialogDualProgressVAC.res
        // load real valve/resource/icon_vac.tga and paint Divider1 + VACImage.
        let Ok(retail_vfs) = cs_vfs::Vfs::discover(None, cs_vfs::VfsConfig::default()) else {
            assert!(
                std::env::var("CS16_REQUIRE_RETAIL").as_deref() != Ok("1"),
                "CS16_REQUIRE_RETAIL=1 but retail game assets were not found"
            );
            eprintln!("SKIPPED: retail game assets not found (set CS16_GAMEDIR)");
            return;
        };
        for dual in [false, true] {
            let (r_rects, r_meshes, _) = run_vac("", &retail_vfs, dual, false);
            assert!(
                r_rects
                    .iter()
                    .any(|r| (r.width(), r.height()) == (340.0, 2.0)),
                "retail VAC loading dialog (dual={dual}) must paint Divider1"
            );
            assert!(
                r_meshes
                    .iter()
                    .any(|r| (r.width(), r.height()) == (64.0, 64.0)),
                "retail VAC loading dialog (dual={dual}) must paint valve/resource/icon_vac.tga"
            );
        }
    }

    #[test]
    fn gap_171_demo_player_dialog_uses_464x96_res_geometry_and_load_button_always_opens_file_dialog()
     {
        let screen = Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 720.0));
        let demo_res = r#""DemoPlayer/DemoMainPanel.res"
{
    "TimeSlider" { "ControlName" "Slider" "fieldName" "TimeSlider" "xpos" "4" "ypos" "32" "wide" "456" "tall" "32" }
    "LoadButton" { "ControlName" "Button" "fieldName" "LoadButton" "xpos" "12" "ypos" "64" "wide" "26" "tall" "24" }
    "PlayButton" { "ControlName" "Button" "fieldName" "PlayButton" "xpos" "168" "ypos" "64" "wide" "28" "tall" "24" }
    "TimeLabel" { "ControlName" "Label" "fieldName" "TimeLabel" "xpos" "284" "ypos" "64" "wide" "142" "tall" "24" }
    "StopButton" { "ControlName" "Button" "fieldName" "StopButton" "xpos" "426" "ypos" "64" "wide" "24" "tall" "24" }
}"#;
        let d = DialogRenderCtx {
            vfs: None,
            loc: None,
            palette: VguiPalette::from(cs_assets::scheme::VguiColors::default()),
            steam_icon: None,
        };
        let run_demo = |res: &str| -> (Vec<Rect>, Vec<(String, Pos2)>) {
            let ctx = egui::Context::default();
            let mut rt = VguiRuntime::default();
            rt.tracker_scheme.fonts.fonts.insert(
                "default".into(),
                vec![cs_assets::vgui_font::SchemeFontVariant {
                    name: "NonExistentTestFont".into(),
                    tall: 14.0,
                    ..Default::default()
                }],
            );
            rt.insert_res(DEMO_PLAYER_RES, res);
            let mut demo = DemoPlayerUi {
                open: true,
                state: DemoTransportState::Playing,
                speed: 1.0,
                current_secs: 75.4,
                duration_secs: 120.0,
                ..Default::default()
            };
            let mut out = egui::FullOutput::default();
            for _ in 0..2 {
                ctx.begin_pass(egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                });
                let _ = demo.show(&ctx, &mut rt, &d);
                out = ctx.end_pass();
                out.textures_delta.clear();
            }
            let mut rects = Vec::new();
            let mut texts = Vec::new();
            fn walk(s: &egui::Shape, rects: &mut Vec<Rect>, texts: &mut Vec<(String, Pos2)>) {
                match s {
                    egui::Shape::Rect(r) => rects.push(r.rect),
                    egui::Shape::Text(t) => texts.push((t.galley.text().to_string(), t.pos)),
                    egui::Shape::Vec(v) => v.iter().for_each(|x| walk(x, rects, texts)),
                    _ => {}
                }
            }
            for cs in &out.shapes {
                walk(&cs.shape, &mut rects, &mut texts);
            }
            (rects, texts)
        };

        let (rects1, texts1) = run_demo(demo_res);
        // Retail normal-mode DemoPlayerDialog is 464x96 with NO non-retail 440x24 text entry.
        assert!(
            !rects1
                .iter()
                .any(|r| (r.width(), r.height()) == (440.0, 24.0)),
            "DemoPlayerDialog must not render a non-retail 440x24 path text entry"
        );
        let load1 = rects1
            .iter()
            .find(|r| (r.width(), r.height()) == (26.0, 24.0))
            .expect("LoadButton painted at .res size (26x24)");
        let play1 = rects1
            .iter()
            .find(|r| (r.width(), r.height()) == (28.0, 24.0))
            .expect("PlayButton painted at .res size (28x24)");
        assert_eq!(play1.min.x - load1.min.x, 168.0 - 12.0);
        let time1 = texts1
            .iter()
            .find(|(t, _)| t == "01:15:40  x1  Playing")
            .expect("DemoPlayerDialog TimeLabel must paint MM:SS:CC status line");

        // Moving PlayButton and TimeLabel in DemoPlayerDialog.res shifts them by exact delta.
        let moved_res = demo_res
            .replace("\"xpos\" \"168\"", "\"xpos\" \"180\"")
            .replace("\"xpos\" \"284\"", "\"xpos\" \"296\"");
        let (rects2, texts2) = run_demo(&moved_res);
        let load2 = rects2
            .iter()
            .find(|r| (r.width(), r.height()) == (26.0, 24.0))
            .unwrap();
        let play2 = rects2
            .iter()
            .find(|r| (r.width(), r.height()) == (28.0, 24.0))
            .unwrap();
        let time2 = texts2
            .iter()
            .find(|(t, _)| t == "01:15:40  x1  Playing")
            .unwrap();
        assert_eq!(play2.min.x - load2.min.x, 180.0 - 12.0);
        assert_eq!(time2.1.x - load2.min.x - (time1.1.x - load1.min.x), 12.0);

        // Clicking LoadButton MUST open DemoPlayerFileDialog even when a demo is already loaded.
        let ctx = egui::Context::default();
        let mut rt = VguiRuntime::default();
        rt.insert_res(DEMO_PLAYER_RES, demo_res);
        let mut demo = DemoPlayerUi {
            open: true,
            available_demos: vec!["match.dem".into(), "other.dem".into()],
            ..Default::default()
        };
        demo.load_demo("match.dem");
        assert!(!demo.selected_demo.is_empty());
        assert!(!demo.file_dialog_open);

        let mut load_center = Pos2::ZERO;
        for _ in 0..2 {
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            });
            let _ = demo.show(&ctx, &mut rt, &d);
            let mut out = ctx.end_pass();
            out.textures_delta.clear();
            let mut rects = Vec::new();
            for cs in &out.shapes {
                collect_rects(&cs.shape, &mut rects);
            }
            if let Some(r) = rects
                .iter()
                .find(|r| (r.width(), r.height()) == (26.0, 24.0))
            {
                load_center = r.center();
            }
        }
        assert_ne!(load_center, Pos2::ZERO);

        // Press and release primary mouse button over LoadButton.
        for pressed in [true, false] {
            ctx.begin_pass(egui::RawInput {
                screen_rect: Some(screen),
                events: vec![
                    egui::Event::PointerMoved(load_center),
                    egui::Event::PointerButton {
                        pos: load_center,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            });
            let _ = demo.show(&ctx, &mut rt, &d);
            let mut out = ctx.end_pass();
            out.textures_delta.clear();
        }
        assert!(
            demo.file_dialog_open,
            "clicking LoadButton must open DemoPlayerFileDialog even when selected_demo is non-empty"
        );
    }
}
