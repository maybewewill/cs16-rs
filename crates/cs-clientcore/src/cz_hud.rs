//! Client-side state for the `Train` speed HUD, the `BotProgress` bar and the `Tutor*` messages.
//!
//! Every behaviour here was read from the retail Build 10210 `cstrike/cl_dlls/client.dll`
//! (disassembly, not source): `CHudTrain` (draw at `0x10069a70`, message handler `0x10069b60`,
//! `VidInit` `0x10069b50`), the `BotProgress` handler (`0x10051650`), the `Tutor*` raw-message
//! handlers (`0x100ad200`/`0x100ad130`/`0x100ad170`/`0x100ad100`) and the viewport methods they
//! call (`0x100ab590`/`0x100ab570`/`0x100aa5e0`). Where the retail code is gated or is a no-op that
//! is mirrored rather than "improved".
//!
//! Wire formats (all read with the engine's `READ_*` helpers, little endian):
//!
//! * `Train`: `byte pos`.
//! * `BotProgress`: `byte state`; state `0` = `byte percent, string text` (shows the bar first when
//!   it is hidden, then sets the text label and progress), state `1` = `string title` (shows the bar), state `2`
//!   = hide. Any other state is ignored.
//! * `TutorText`: `string key, byte n, n * string arg, short a, short b, short c`.
//! * `TutorLine`: `short a, short b`.
//! * `TutorState`: `string key`.
//! * `TutorClose`: no payload.

/// Colour `CHudTrain::Draw` sets on the sprite (`SPR_Set(h, 255, 160, 0)`, `RGB_YELLOWISH`).
pub const TRAIN_COLOR: [u8; 3] = [255, 160, 0];

/// Resolution tier of `sprites/%d_train.spr` (`0x1006a930`: `640` when the screen is at least 640
/// pixels wide, else `320`).
pub fn train_sprite_resolution(screen_width: u32) -> u32 {
    if screen_width >= 640 { 640 } else { 320 }
}

/// Path of the train sprite for a screen width (`sprites/%d_train.spr`).
pub fn train_sprite_path(screen_width: u32) -> String {
    format!(
        "sprites/{}_train.spr",
        train_sprite_resolution(screen_width)
    )
}

/// Frame of the train sprite for the `Train` message's byte (`pos - 1`), or `None` when the
/// indicator is off (`pos == 0`).
pub fn train_frame(pos: u8) -> Option<usize> {
    pos.checked_sub(1).map(usize::from)
}

/// Top-left of the train sprite (`CHudTrain::Draw`): `x = width / 3 + sprite_width / 4` and
/// `y = height - font_height - sprite_height`, all in integer pixels.
pub fn train_position(
    screen_width: i32,
    screen_height: i32,
    sprite_width: i32,
    sprite_height: i32,
    font_height: i32,
) -> (i32, i32) {
    (
        sprite_width / 4 + screen_width / 3,
        screen_height - font_height - sprite_height,
    )
}

/// The `BotProgress` bar (`CCSProgressBar`) as the server last drove it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotProgress {
    /// `TitleLabel` text: set when the bar is shown (`0x10030d10`), not by later progress updates.
    pub title: String,
    /// `TextLabel` text: empty when shown, then the string of every state-`0` message (`0x10030fe0`).
    pub text: String,
    /// Progress value as sent (the bar's total is [`BOT_PROGRESS_MAX`]).
    pub percent: u8,
}

/// Maximum the retail handler passes when it shows the bar (`vtable+16(title, 100, 0, 0)`).
pub const BOT_PROGRESS_MAX: u8 = 100;

/// A cursor over a raw user-message payload with the engine's `READ_*` semantics: an exhausted
/// buffer reads `-1` for numbers and an empty string.
struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn byte(&mut self) -> i32 {
        match self.data.get(self.pos) {
            Some(&b) => {
                self.pos += 1;
                i32::from(b)
            }
            None => -1,
        }
    }

    fn short(&mut self) -> i32 {
        if self.pos + 2 > self.data.len() {
            self.pos = self.data.len();
            return -1;
        }
        let v = i16::from_le_bytes([self.data[self.pos], self.data[self.pos + 1]]);
        self.pos += 2;
        i32::from(v)
    }

    /// `READ_STRING`: bytes up to the NUL (or the end of the buffer), one char per byte.
    fn string(&mut self) -> String {
        let mut out = String::new();
        while let Some(&b) = self.data.get(self.pos) {
            self.pos += 1;
            if b == 0 {
                break;
            }
            out.push(char::from(b));
        }
        out
    }
}

/// What the `BotProgress` handler asks the bar to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotProgressAction {
    /// The bar is shown (title, maximum `100`) and, for state `0`, its progress set.
    Shown,
    Hidden,
    /// Unknown state byte: the retail handler does nothing.
    Ignored,
}

/// Apply one `BotProgress` payload to the bar slot, exactly as `0x10051650` does.
pub fn apply_bot_progress(bar: &mut Option<BotProgress>, payload: &[u8]) -> BotProgressAction {
    let mut r = Reader::new(payload);
    match (r.byte() & 0xFF) as u8 {
        0 => {
            let percent = (r.byte() & 0xFF) as u8;
            let string = r.string();
            // `vtable+12` (is it showing?) false -> `Show(title, 100)` first (title label = the
            // string, text label cleared), then `SetProgress(string, percent)` (text label = the
            // string again, value = percent).
            let title = bar.take().map_or_else(|| string.clone(), |b| b.title);
            *bar = Some(BotProgress {
                title,
                text: string,
                percent,
            });
            BotProgressAction::Shown
        }
        1 => {
            let title = r.string();
            *bar = Some(BotProgress {
                title,
                text: String::new(),
                percent: 0,
            });
            BotProgressAction::Shown
        }
        2 => {
            *bar = None;
            BotProgressAction::Hidden
        }
        _ => BotProgressAction::Ignored,
    }
}

/// A `TutorText` message after the argument substitution `0x100ad200` performs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TutorMessage {
    /// Template key as sent (a localization token such as `#Tutor_...`).
    pub key: String,
    /// The `%s1..%sN` arguments in wire order (bytes widened to chars, as retail does).
    pub args: Vec<String>,
    /// First short: stored as the window manager's current message id (`this[4]`).
    pub first: i16,
    /// Second short (passed to the message box as its last parameter).
    pub second: i16,
    /// Third short (passed to the message box as its middle parameter).
    pub third: i16,
}

/// The tutor window manager's state (`TeamFortressViewport` + `CTutorMessageBox` slot).
///
/// Retail gates `TutorText`/`TutorLine`/`TutorClose` on a viewport byte (`+76`) that the cstrike
/// `client.dll` zeroes at construction and never sets (no store of a non-zero value exists in the
/// binary), so a stock cstrike client consumes the messages and shows nothing. [`TutorHud::enabled`]
/// is that byte; it stays `false` unless an embedder explicitly turns the tutor window on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TutorHud {
    /// Viewport `+76`.
    pub enabled: bool,
    /// The message box currently shown.
    pub message: Option<TutorMessage>,
    /// `TutorLine`'s second short (`this[6]`), the entity the tutor line points at.
    pub line_target: i16,
    /// The box has been asked to close (`byte +12` of the manager).
    pub closing: bool,
}

impl TutorHud {
    /// `TutorText`.
    pub fn text(&mut self, payload: &[u8]) {
        let mut r = Reader::new(payload);
        let key = r.string();
        let n = r.byte();
        let mut args = Vec::new();
        for _ in 0..n.max(0) {
            args.push(r.string());
        }
        let first = r.short() as i16;
        let second = r.short() as i16;
        let third = r.short() as i16;
        if !self.enabled {
            return;
        }
        // `0x100b3310`: replaces the previous box, stores the first short, un-closes.
        self.message = Some(TutorMessage {
            key,
            args,
            first,
            second,
            third,
        });
        self.closing = false;
    }

    /// `TutorLine`: `this[5] = 0; this[6] = second short`.
    pub fn line(&mut self, payload: &[u8]) {
        let mut r = Reader::new(payload);
        let _first = r.short();
        let second = r.short() as i16;
        if self.enabled {
            self.line_target = second;
        }
    }

    /// `TutorState`: the string is localized and handed to a viewport method that is an empty
    /// function in this build, so nothing changes.
    pub fn state(&mut self, payload: &[u8]) {
        let mut r = Reader::new(payload);
        let _ = r.string();
    }

    /// `TutorClose`: close the box once (`closing` is set and the box told to close).
    pub fn close(&mut self, _payload: &[u8]) {
        if self.enabled && self.message.is_some() && !self.closing {
            self.closing = true;
        }
    }
}

/// Replace `%s1..%sN` with `args` and `%n0..%n31` with player names, as `0x100ad200` and
/// `0x100b3310` do to a localized template. Unknown tokens are left alone.
pub fn expand_tutor_text(
    template: &str,
    args: &[String],
    name_of: impl Fn(u8) -> Option<String>,
) -> String {
    let mut text = template.to_string();
    for (i, arg) in args.iter().enumerate() {
        let token = format!("%s{}", i + 1);
        match text.find(&token) {
            Some(at) => text.replace_range(at..at + token.len(), arg),
            None => break,
        }
    }
    // Retail walks the ids downwards from 31 so `%n3` never eats part of `%n31`.
    for id in (0..=31u8).rev() {
        let token = format!("%n{id}");
        if let (Some(at), Some(name)) = (text.find(&token), name_of(id)) {
            text.replace_range(at..at + token.len(), &name);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_190_train_sprite_follows_retail_resolution_frame_and_layout() {
        assert_eq!(train_sprite_path(639), "sprites/320_train.spr");
        assert_eq!(train_sprite_path(640), "sprites/640_train.spr");
        assert_eq!(train_sprite_path(2560), "sprites/640_train.spr");
        assert_eq!(train_frame(0), None);
        assert_eq!(train_frame(1), Some(0));
        assert_eq!(train_frame(5), Some(4));
        // 1280x720, 72x72 sprite, 24 px number font: x = 1280/3 + 72/4, y = 720 - 24 - 72.
        assert_eq!(train_position(1280, 720, 72, 72, 24), (426 + 18, 624));
    }

    #[test]
    fn gap_190_bot_progress_state_machine_matches_retail_handler() {
        let mut bar = None;
        // state 0 on a hidden bar: shows it (title = string, 100 total), then sets text + value.
        let mut p = vec![0u8, 37];
        p.extend_from_slice(b"Loading ");
        assert_eq!(apply_bot_progress(&mut bar, &p), BotProgressAction::Shown);
        assert_eq!(
            bar,
            Some(BotProgress {
                title: "Loading".into(),
                text: "Loading".into(),
                percent: 37
            })
        );
        // a later state-0 message only moves the text label and the value, never the title.
        let mut p = vec![0u8, 80];
        p.extend_from_slice(b"Bots 3/4 ");
        apply_bot_progress(&mut bar, &p);
        let b = bar.as_ref().unwrap();
        assert_eq!(
            (b.title.as_str(), b.text.as_str(), b.percent),
            ("Loading", "Bots 3/4", 80)
        );
        // state 1 re-shows with a new title, empty text and zero progress.
        let mut p = vec![1u8];
        p.extend_from_slice(b"Next ");
        apply_bot_progress(&mut bar, &p);
        assert_eq!(
            bar,
            Some(BotProgress {
                title: "Next".into(),
                text: String::new(),
                percent: 0
            })
        );
        // an unknown state changes nothing; state 2 hides.
        assert_eq!(
            apply_bot_progress(&mut bar, &[9]),
            BotProgressAction::Ignored
        );
        assert!(bar.is_some());
        assert_eq!(
            apply_bot_progress(&mut bar, &[2]),
            BotProgressAction::Hidden
        );
        assert_eq!(bar, None);
    }

    #[test]
    fn gap_190_tutor_messages_are_consumed_and_gated_like_retail_cstrike() {
        let mut text = Vec::new();
        text.extend_from_slice(b"#Tutor_Hint\0");
        text.push(2);
        text.extend_from_slice(b"alpha\0beta\0");
        for v in [7i16, -2, 3] {
            text.extend_from_slice(&v.to_le_bytes());
        }
        let mut hud = TutorHud::default();
        hud.text(&text);
        hud.line(&[1, 0, 9, 0]);
        hud.close(&[]);
        // The cstrike client never raises the viewport flag: nothing is shown.
        assert_eq!(hud, TutorHud::default());

        hud.enabled = true;
        hud.text(&text);
        let msg = hud.message.clone().expect("enabled tutor shows the text");
        assert_eq!(msg.key, "#Tutor_Hint");
        assert_eq!(msg.args, vec!["alpha".to_string(), "beta".to_string()]);
        assert_eq!((msg.first, msg.second, msg.third), (7, -2, 3));
        hud.line(&[1, 0, 9, 0]);
        assert_eq!(hud.line_target, 9);
        hud.state(b"#Tutor_State\0");
        assert_eq!(hud.message.as_ref(), Some(&msg), "TutorState is a no-op");
        hud.close(&[]);
        assert!(hud.closing);
        // A new text replaces the box and clears the closing flag.
        hud.text(&text);
        assert!(!hud.closing);
    }

    #[test]
    fn gap_190_tutor_text_expands_args_and_player_names() {
        let args = vec!["12".to_string(), "x".to_string()];
        let out = expand_tutor_text("%s1 sec, %n3 and %n31 / %s2", &args, |id| match id {
            3 => Some("Bob".into()),
            31 => Some("Eve".into()),
            _ => None,
        });
        assert_eq!(out, "12 sec, Bob and Eve / x");
        // A template without %s2 stops consuming arguments (retail `break`).
        assert_eq!(expand_tutor_text("%s1 only", &args, |_| None), "12 only");
    }

    fn raw(name: &str, payload: &[u8]) -> cs_proto48::messages::SvcMessage {
        cs_proto48::messages::SvcMessage::UserMsg {
            id: 150,
            name: name.to_string(),
            decoded: cs_proto48::usermsg::CsUserMsg::Unknown {
                name: name.to_string(),
                payload: payload.to_vec(),
            },
        }
    }

    #[test]
    fn gap_190_hud_state_routes_messages_and_resethud_keeps_train() {
        use crate::hud::HudState;
        let mut h = HudState::default();
        h.handle(&raw("Train", &[3]), 1.0);
        assert_eq!(h.train_speed, 3);
        h.handle(
            &cs_proto48::messages::SvcMessage::UserMsg {
                id: 70,
                name: "ResetHUD".into(),
                decoded: cs_proto48::usermsg::CsUserMsg::ResetHud,
            },
            2.0,
        );
        assert_eq!(h.train_speed, 3, "retail ResetHUD leaves the train gear");
        h.handle(&raw("Train", &[0]), 3.0);
        assert_eq!(h.train_speed, 0);

        h.handle(&raw("BotProgress", &[1, b'B', b'o', b't', 0]), 4.0);
        assert_eq!(h.bot_progress.as_ref().unwrap().title, "Bot");
        h.handle(&raw("BotProgress", &[2]), 5.0);
        assert!(h.bot_progress.is_none());
        let before = h.unknown_total;
        for name in ["TutorText", "TutorLine", "TutorState", "TutorClose"] {
            h.handle(&raw(name, &[0, 0, 0, 0, 0]), 6.0);
        }
        assert_eq!(
            h.unknown_total, before,
            "handled messages are not 'unknown'"
        );
        assert!(h.tutor.message.is_none());
    }

    #[test]
    fn gap_190_curweapon_state_byte_decodes_through_the_wire_and_never_selects_an_autoaim_sprite() {
        // Retail `CurWeapon` (client.dll 0x100462a0) reads `state, id, clip`; only `state > 1`
        // (with fov < 90) would pick the `zoom_autoaim` crosshair sprite, and the CS server only
        // ever sends 0 or 1. There is no `autoaim_c` lookup at all (no such literal in client.dll),
        // so the stock crosshair path must be unaffected by the state byte: the decoded message
        // keeps the weapon id and clip, treats every non-zero state as "active", and the HUD
        // never grows any crosshair-sprite state from it.
        use crate::hud::HudState;
        use cs_proto48::messages::SvcMessage;
        use cs_proto48::usermsg::decode_cs_usermsg;
        let mut h = HudState::default();
        for (state, expect_active) in [(0u8, false), (1, true), (2, true), (255, true)] {
            let msg = decode_cs_usermsg("CurWeapon", &[state, 28, 30]).expect("CurWeapon decodes");
            h.handle(
                &SvcMessage::UserMsg {
                    id: 71,
                    name: "CurWeapon".into(),
                    decoded: msg,
                },
                1.0,
            );
            if expect_active {
                let cur = h.current_weapon.expect("active weapon recorded");
                assert_eq!(
                    (cur.weapon_id, cur.clip, cur.is_active),
                    (28, 30, true),
                    "state byte {state}"
                );
            } else {
                // An inactive CurWeapon only updates the clip table, never the active weapon.
                assert!(h.current_weapon.is_none(), "state byte {state}");
                assert_eq!(h.clips.get(&28), Some(&30));
            }
        }
        // Truncated payloads are rejected rather than half-applied.
        assert!(decode_cs_usermsg("CurWeapon", &[2, 28]).is_err());
    }
}
