//! AMX Mod X user-message (`messages.inc` / `message_const.inc`) and event (`register_event` /
//! `read_data`) argument codecs, flag/condition matchers, and active message/event state.
//!
//! Clean-room GPL-3.0-or-later implementation referencing AMX Mod X `message_const.inc`,
//! `messages.inc`, `messages.cpp`, and `CEvent.cpp` (read 2026-11-28).

use cs_engine::MsgDest;
use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::usermsg::{CsUserMsg, decode_cs_usermsg, encode_cs_usermsg};
use glam::Vec3;

/// Message destination constants (`message_const.inc`).
pub const MSG_BROADCAST: i32 = 0;
pub const MSG_ONE: i32 = 1;
pub const MSG_ALL: i32 = 2;
pub const MSG_INIT: i32 = 3;
pub const MSG_PVS: i32 = 4;
pub const MSG_PAS: i32 = 5;
pub const MSG_PVS_R: i32 = 6;
pub const MSG_PAS_R: i32 = 7;
pub const MSG_ONE_UNRELIABLE: i32 = 8;
pub const MSG_SPEC: i32 = 9;

/// Message argument type constants (`message_const.inc`).
pub const ARG_BYTE: i32 = 1;
pub const ARG_CHAR: i32 = 2;
pub const ARG_SHORT: i32 = 3;
pub const ARG_LONG: i32 = 4;
pub const ARG_ANGLE: i32 = 5;
pub const ARG_COORD: i32 = 6;
pub const ARG_STRING: i32 = 7;
pub const ARG_ENTITY: i32 = 8;

/// `set_msg_block` / `get_msg_block` flags (`message_const.inc`).
pub const BLOCK_NOT: i32 = 0;
pub const BLOCK_ONCE: i32 = 1;
pub const BLOCK_SET: i32 = 2;

/// One typed GoldSrc `UserMsg` argument exposed to AMXX `register_message` (`get_msg_arg_*`,
/// `set_msg_arg_*`) and `register_event` (`read_data`).
#[derive(Debug, Clone, PartialEq)]
pub enum AmxxMsgArg {
    Byte(u8),
    Char(i8),
    Short(i16),
    Long(i32),
    Angle(f32),
    Coord(f32),
    Str(String),
    Entity(i32),
}

impl AmxxMsgArg {
    pub fn arg_type(&self) -> i32 {
        match self {
            Self::Byte(_) => ARG_BYTE,
            Self::Char(_) => ARG_CHAR,
            Self::Short(_) => ARG_SHORT,
            Self::Long(_) => ARG_LONG,
            Self::Angle(_) => ARG_ANGLE,
            Self::Coord(_) => ARG_COORD,
            Self::Str(_) => ARG_STRING,
            Self::Entity(_) => ARG_ENTITY,
        }
    }

    pub fn as_int(&self) -> i32 {
        match self {
            Self::Byte(v) => i32::from(*v),
            Self::Char(v) => i32::from(*v),
            Self::Short(v) => i32::from(*v),
            Self::Long(v) => *v,
            Self::Angle(v) | Self::Coord(v) => *v as i32,
            Self::Str(s) => s.trim().parse::<i32>().unwrap_or(0),
            Self::Entity(v) => *v,
        }
    }

    pub fn as_float(&self) -> f32 {
        match self {
            Self::Byte(v) => f32::from(*v),
            Self::Char(v) => f32::from(*v),
            Self::Short(v) => f32::from(*v),
            Self::Long(v) => *v as f32,
            Self::Angle(v) | Self::Coord(v) => *v,
            Self::Str(s) => s.trim().parse::<f32>().unwrap_or(0.0),
            Self::Entity(v) => *v as f32,
        }
    }

    pub fn as_str(&self) -> String {
        match self {
            Self::Str(s) => s.clone(),
            Self::Angle(v) | Self::Coord(v) => format!("{v}"),
            other => other.as_int().to_string(),
        }
    }

    pub fn from_int(arg_type: i32, value: i32) -> Self {
        match arg_type {
            ARG_BYTE => Self::Byte(value as u8),
            ARG_CHAR => Self::Char(value as i8),
            ARG_SHORT => Self::Short(value as i16),
            ARG_ENTITY => Self::Entity(value),
            ARG_ANGLE => Self::Angle(value as f32),
            ARG_COORD => Self::Coord(value as f32),
            ARG_STRING => Self::Str(value.to_string()),
            _ => Self::Long(value),
        }
    }

    pub fn from_float(arg_type: i32, value: f32) -> Self {
        match arg_type {
            ARG_ANGLE => Self::Angle(value),
            ARG_COORD => Self::Coord(value),
            ARG_BYTE => Self::Byte(value as u8),
            ARG_CHAR => Self::Char(value as i8),
            ARG_SHORT => Self::Short(value as i16),
            ARG_LONG => Self::Long(value as i32),
            ARG_ENTITY => Self::Entity(value as i32),
            _ => Self::Coord(value),
        }
    }

    pub fn write_to(&self, w: &mut MsgWriter) {
        match self {
            Self::Byte(v) => w.write_u8(*v),
            Self::Char(v) => w.write_i8(*v),
            Self::Short(v) => w.write_i16(*v),
            Self::Long(v) => w.write_i32(*v),
            Self::Angle(v) => w.write_angle(*v),
            Self::Coord(v) => w.write_coord(*v),
            Self::Str(s) => w.write_str(s),
            Self::Entity(v) => w.write_i16(*v as i16),
        }
    }
}

/// Active `register_message` hook context during synchronous message dispatch.
#[derive(Debug, Clone)]
pub struct ActiveMessageCtx {
    pub msg_id: i32,
    pub msg_name: String,
    pub msg_dest: i32,
    pub ent_index: i32,
    pub origin: Vec3,
    pub args: Vec<AmxxMsgArg>,
    pub modified: bool,
}

/// Active `register_event` callback context during event dispatch (`read_data`).
#[derive(Debug, Clone)]
pub struct ActiveEventCtx {
    pub msg_id: i32,
    pub msg_name: String,
    pub args: Vec<AmxxMsgArg>,
}

/// Captured post-send user message queued for `register_event` dispatch once the host holds
/// mutable `GameState`.
#[derive(Debug, Clone)]
pub struct PendingAmxxEvent {
    pub msg_id: i32,
    pub msg_name: String,
    pub msg_dest: i32,
    pub ent_index: i32,
    pub args: Vec<AmxxMsgArg>,
}

/// In-flight `message_begin` / `emessage_begin` builder.
#[derive(Debug, Clone)]
pub(crate) struct MessageBuilder {
    pub dest: i32,
    pub msg_id: i32,
    pub origin: Vec3,
    pub player_id: i32,
    pub hooked: bool,
    pub args: Vec<AmxxMsgArg>,
}

/// Converts a `cs_engine::MsgDest` to AMXX `(MSG_*, ent_index, origin)`.
pub fn msg_dest_to_amxx(dest: MsgDest) -> (i32, i32, Vec3) {
    match dest {
        MsgDest::One(slot) => (MSG_ONE, i32::from(slot) + 1, Vec3::ZERO),
        MsgDest::OneUnreliable(slot) => (MSG_ONE_UNRELIABLE, i32::from(slot) + 1, Vec3::ZERO),
        MsgDest::All => (MSG_ALL, 0, Vec3::ZERO),
        MsgDest::Broadcast => (MSG_BROADCAST, 0, Vec3::ZERO),
        MsgDest::Pvs(origin) => (MSG_PVS, 0, origin),
        MsgDest::Pas(origin) => (MSG_PAS, 0, origin),
        MsgDest::Init => (MSG_INIT, 0, Vec3::ZERO),
    }
}

/// Converts AMXX `(MSG_*, origin, player_id)` back to `cs_engine::MsgDest`.
pub fn amxx_dest_to_msg_dest(
    dest: i32,
    origin: Vec3,
    player_id: i32,
    max_clients: u8,
) -> Option<MsgDest> {
    match dest {
        MSG_BROADCAST | MSG_SPEC => Some(MsgDest::Broadcast),
        MSG_ALL => Some(MsgDest::All),
        MSG_INIT => Some(MsgDest::Init),
        MSG_PVS | MSG_PVS_R => Some(MsgDest::Pvs(origin)),
        MSG_PAS | MSG_PAS_R => Some(MsgDest::Pas(origin)),
        MSG_ONE => {
            if player_id >= 1 && player_id <= i32::from(max_clients) {
                Some(MsgDest::One((player_id - 1) as u8))
            } else {
                None
            }
        }
        MSG_ONE_UNRELIABLE => {
            if player_id >= 1 && player_id <= i32::from(max_clients) {
                Some(MsgDest::OneUnreliable((player_id - 1) as u8))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Serializes typed [`AmxxMsgArg`] values into raw GoldSrc user-message wire bytes.
pub fn args_to_wire_payload(args: &[AmxxMsgArg]) -> Vec<u8> {
    let mut w = MsgWriter::with_capacity(64);
    for arg in args {
        arg.write_to(&mut w);
    }
    w.into_bytes()
}

/// Converts a raw user message `(name, payload)` into typed [`AmxxMsgArg`] values by decoding
/// known CS 1.6 messages via [`decode_cs_usermsg`].
pub fn raw_usermsg_to_args(name: &str, payload: &[u8]) -> Vec<AmxxMsgArg> {
    if let Ok(decoded) = decode_cs_usermsg(name, payload) {
        return cs_usermsg_to_args(&decoded).1;
    }
    payload.iter().copied().map(AmxxMsgArg::Byte).collect()
}

/// Unpacks any [`CsUserMsg`] into its registered wire name and ordered AMXX typed arguments.
pub fn cs_usermsg_to_args(msg: &CsUserMsg) -> (&str, Vec<AmxxMsgArg>) {
    use AmxxMsgArg as A;
    match msg {
        CsUserMsg::CurWeapon {
            is_active,
            weapon_id,
            clip_ammo,
        } => (
            "CurWeapon",
            vec![
                A::Byte(u8::from(*is_active)),
                A::Byte(*weapon_id),
                A::Char(*clip_ammo),
            ],
        ),
        CsUserMsg::Health(hp) => ("Health", vec![A::Byte(*hp)]),
        CsUserMsg::Battery(ap) => ("Battery", vec![A::Short(*ap)]),
        CsUserMsg::ArmorType(t) => ("ArmorType", vec![A::Byte(*t)]),
        CsUserMsg::Damage {
            armor_damage,
            health_damage,
            damage_bits,
            origin,
        } => (
            "Damage",
            vec![
                A::Byte(*armor_damage),
                A::Byte(*health_damage),
                A::Long(*damage_bits as i32),
                A::Coord(origin.x),
                A::Coord(origin.y),
                A::Coord(origin.z),
            ],
        ),
        CsUserMsg::Money { amount, flash } => {
            ("Money", vec![A::Long(*amount), A::Byte(u8::from(*flash))])
        }
        CsUserMsg::RoundTime(secs) => ("RoundTime", vec![A::Short(*secs as i16)]),
        CsUserMsg::BlinkAcct(times) => ("BlinkAcct", vec![A::Byte(*times)]),
        CsUserMsg::AmmoX { ammo_id, amount } => {
            ("AmmoX", vec![A::Byte(*ammo_id), A::Byte(*amount)])
        }
        CsUserMsg::SetFov(fov) => ("SetFOV", vec![A::Byte(*fov)]),
        CsUserMsg::DeathMsg {
            killer_id,
            victim_id,
            headshot,
            weapon,
        } => (
            "DeathMsg",
            vec![
                A::Byte(*killer_id),
                A::Byte(*victim_id),
                A::Byte(u8::from(*headshot)),
                A::Str(weapon.clone()),
            ],
        ),
        CsUserMsg::ScoreInfo {
            player_id,
            frags,
            deaths,
            class_id,
            team_id,
        } => (
            "ScoreInfo",
            vec![
                A::Byte(*player_id),
                A::Short(*frags),
                A::Short(*deaths),
                A::Short(*class_id),
                A::Short(*team_id),
            ],
        ),
        CsUserMsg::ScoreAttrib { player_id, flags } => {
            ("ScoreAttrib", vec![A::Byte(*player_id), A::Byte(*flags)])
        }
        CsUserMsg::TeamInfo {
            player_id,
            team_name,
        } => (
            "TeamInfo",
            vec![A::Byte(*player_id), A::Str(team_name.clone())],
        ),
        CsUserMsg::TeamScore { team_name, score } => (
            "TeamScore",
            vec![A::Str(team_name.clone()), A::Short(*score)],
        ),
        CsUserMsg::SayText {
            sender_id,
            text,
            params,
        } => {
            let mut args = Vec::with_capacity(2 + params.len());
            args.push(A::Byte(*sender_id));
            args.push(A::Str(text.clone()));
            for p in params {
                args.push(A::Str(p.clone()));
            }
            ("SayText", args)
        }
        CsUserMsg::TextMsg {
            dest,
            message,
            params,
        } => {
            let mut args = Vec::with_capacity(2 + params.len());
            args.push(A::Byte(*dest));
            args.push(A::Str(message.clone()));
            for p in params {
                args.push(A::Str(p.clone()));
            }
            ("TextMsg", args)
        }
        CsUserMsg::StatusIcon {
            status,
            sprite_name,
            color,
        } => {
            let mut args = vec![A::Byte(*status), A::Str(sprite_name.clone())];
            if *status != 0
                && let Some([r, g, b]) = color
            {
                args.push(A::Byte(*r));
                args.push(A::Byte(*g));
                args.push(A::Byte(*b));
            }
            ("StatusIcon", args)
        }
        CsUserMsg::VguiMenu {
            menu_id,
            keys_bitmask,
            time,
            multipart,
            name,
        } => {
            let mut args = vec![
                A::Byte(*menu_id),
                A::Short(*keys_bitmask as i16),
                A::Char(*time),
                A::Byte(u8::from(*multipart)),
            ];
            if !name.is_empty() {
                args.push(A::Str(name.clone()));
            }
            ("VGUIMenu", args)
        }
        CsUserMsg::ShowMenu {
            keys_bitmask,
            display_time,
            multipart,
            text,
        } => (
            "ShowMenu",
            vec![
                A::Short(*keys_bitmask as i16),
                A::Char(*display_time),
                A::Byte(u8::from(*multipart)),
                A::Str(text.clone()),
            ],
        ),
        CsUserMsg::ScreenFade {
            duration,
            hold_time,
            flags,
            color,
        } => (
            "ScreenFade",
            vec![
                A::Short(*duration as i16),
                A::Short(*hold_time as i16),
                A::Short(*flags as i16),
                A::Byte(color[0]),
                A::Byte(color[1]),
                A::Byte(color[2]),
                A::Byte(color[3]),
            ],
        ),
        CsUserMsg::ScreenShake {
            amplitude,
            duration,
            frequency,
        } => (
            "ScreenShake",
            vec![
                A::Short(*amplitude as i16),
                A::Short(*duration as i16),
                A::Short(*frequency as i16),
            ],
        ),
        CsUserMsg::NvgToggle(on) => ("NVGToggle", vec![A::Byte(u8::from(*on))]),
        CsUserMsg::StatusText { line, text } => {
            ("StatusText", vec![A::Byte(*line), A::Str(text.clone())])
        }
        CsUserMsg::StatusValue { index, value } => {
            ("StatusValue", vec![A::Byte(*index), A::Short(*value)])
        }
        CsUserMsg::Radar { player_id, origin } => (
            "Radar",
            vec![
                A::Byte(*player_id),
                A::Coord(origin.x),
                A::Coord(origin.y),
                A::Coord(origin.z),
            ],
        ),
        CsUserMsg::BombDrop { origin, planted } => (
            "BombDrop",
            vec![
                A::Coord(origin.x),
                A::Coord(origin.y),
                A::Coord(origin.z),
                A::Byte(u8::from(*planted)),
            ],
        ),
        CsUserMsg::BombPickup => ("BombPickup", Vec::new()),
        CsUserMsg::HostagePos {
            flag,
            hostage_id,
            origin,
        } => (
            "HostagePos",
            vec![
                A::Byte(*flag),
                A::Byte(*hostage_id),
                A::Coord(origin.x),
                A::Coord(origin.y),
                A::Coord(origin.z),
            ],
        ),
        CsUserMsg::HostageK(id) => ("HostageK", vec![A::Byte(*id)]),
        CsUserMsg::BarTime(secs) => ("BarTime", vec![A::Short(*secs as i16)]),
        CsUserMsg::BarTime2 {
            duration,
            start_percent,
        } => (
            "BarTime2",
            vec![A::Short(*duration as i16), A::Short(*start_percent as i16)],
        ),
        CsUserMsg::Scenario {
            active,
            sprite,
            alpha,
            flash,
        } => {
            let mut args = vec![A::Byte(u8::from(*active))];
            if *active {
                args.push(A::Str(sprite.clone()));
                args.push(A::Byte(*alpha));
                if *alpha != 0
                    && let Some((rate, delay)) = flash
                {
                    args.push(A::Short(*rate));
                    args.push(A::Short(*delay));
                }
            }
            ("Scenario", args)
        }
        CsUserMsg::SendAudio {
            sender_id,
            audio_code,
            pitch,
        } => (
            "SendAudio",
            vec![
                A::Byte(*sender_id),
                A::Str(audio_code.clone()),
                A::Short(*pitch),
            ],
        ),
        CsUserMsg::ServerName(s) => ("ServerName", vec![A::Str(s.clone())]),
        CsUserMsg::Motd { finished, text } => (
            "MOTD",
            vec![A::Byte(u8::from(*finished)), A::Str(text.clone())],
        ),
        CsUserMsg::HideWeapon(flags) => ("HideWeapon", vec![A::Byte(*flags)]),
        CsUserMsg::ItemStatus(flags) => ("ItemStatus", vec![A::Byte(*flags)]),
        CsUserMsg::ItemPickup(name) => ("ItemPickup", vec![A::Str(name.clone())]),
        CsUserMsg::ResetHud => ("ResetHUD", Vec::new()),
        CsUserMsg::InitHud => ("InitHUD", Vec::new()),
        CsUserMsg::BuyClose => ("BuyClose", Vec::new()),
        CsUserMsg::ShowTimer => ("ShowTimer", Vec::new()),
        CsUserMsg::WeaponList {
            name,
            ammo1_type,
            ammo1_max,
            ammo2_type,
            ammo2_max,
            slot,
            position,
            weapon_id,
            flags,
        } => (
            "WeaponList",
            vec![
                A::Str(name.clone()),
                A::Byte(*ammo1_type),
                A::Byte(*ammo1_max),
                A::Byte(*ammo2_type),
                A::Byte(*ammo2_max),
                A::Byte(*slot),
                A::Byte(*position),
                A::Byte(*weapon_id),
                A::Byte(*flags),
            ],
        ),
        CsUserMsg::AmmoPickup { ammo_id, amount } => {
            ("AmmoPickup", vec![A::Byte(*ammo_id), A::Byte(*amount)])
        }
        CsUserMsg::WeapPickup(id) => ("WeapPickup", vec![A::Byte(*id)]),
        CsUserMsg::ReloadSound { volume, kind } => {
            ("ReloadSound", vec![A::Byte(*volume), A::Byte(*kind)])
        }
        CsUserMsg::Crosshair(v) => ("Crosshair", vec![A::Byte(*v)]),
        CsUserMsg::Location { player, location } => {
            ("Location", vec![A::Byte(*player), A::Str(location.clone())])
        }
        CsUserMsg::Hltv { client, flags } => ("HLTV", vec![A::Byte(*client), A::Byte(*flags)]),
        CsUserMsg::HudText { text, style } => {
            ("HudText", vec![A::Str(text.clone()), A::Byte(*style)])
        }
        CsUserMsg::HudTextPro { text, style } => {
            ("HudTextPro", vec![A::Str(text.clone()), A::Byte(*style)])
        }
        CsUserMsg::Flashlight { on, battery } => (
            "Flashlight",
            vec![A::Byte(u8::from(*on)), A::Byte(*battery)],
        ),
        CsUserMsg::FlashBat(b) => ("FlashBat", vec![A::Byte(*b)]),
        CsUserMsg::Geiger(r) => ("Geiger", vec![A::Byte(*r)]),
        CsUserMsg::Train(p) => ("Train", vec![A::Byte(*p)]),
        CsUserMsg::ReceiveW(w) => ("ReceiveW", vec![A::Byte(*w)]),
        CsUserMsg::AllowSpec(a) => ("AllowSpec", vec![A::Byte(u8::from(*a))]),
        CsUserMsg::SpecHealth(hp) => ("SpecHealth", vec![A::Byte(*hp)]),
        CsUserMsg::SpecHealth2 { health, target } => {
            ("SpecHealth2", vec![A::Byte(*health), A::Byte(*target)])
        }
        CsUserMsg::ViewMode => ("ViewMode", Vec::new()),
        CsUserMsg::GameTitle(v) => ("GameTitle", vec![A::Byte(*v)]),
        CsUserMsg::GameMode(v) => ("GameMode", vec![A::Byte(*v)]),
        CsUserMsg::Spectator {
            client,
            is_spectator,
        } => (
            "Spectator",
            vec![A::Byte(*client), A::Byte(u8::from(*is_spectator))],
        ),
        CsUserMsg::ForceCam {
            forcecam,
            forcechasecam,
            fadetoblack,
        } => (
            "ForceCam",
            vec![
                A::Byte(*forcecam),
                A::Byte(*forcechasecam),
                A::Byte(*fadetoblack),
            ],
        ),
        CsUserMsg::ADStop => ("ADStop", Vec::new()),
        CsUserMsg::ShadowIdx(idx) => ("ShadowIdx", vec![A::Long(*idx)]),
        CsUserMsg::TaskTime {
            time,
            active,
            fade_time,
        } => (
            "TaskTime",
            vec![A::Short(*time), A::Byte(*active), A::Byte(*fade_time)],
        ),
        CsUserMsg::BotVoice { active, player } => (
            "BotVoice",
            vec![A::Byte(u8::from(*active)), A::Byte(*player)],
        ),
        CsUserMsg::HealthInfo { player_id, health } => {
            ("HealthInfo", vec![A::Byte(*player_id), A::Long(*health)])
        }
        CsUserMsg::Account { player_id, amount } => {
            ("Account", vec![A::Byte(*player_id), A::Long(*amount)])
        }
        CsUserMsg::ReqState => ("ReqState", Vec::new()),
        other => {
            let (name, bytes) = encode_cs_usermsg(other);
            (name, bytes.into_iter().map(A::Byte).collect())
        }
    }
}

/// Evaluates AMXX `register_event` flags (`a` global, `b` single client, `d` dead, `e` alive) and
/// condition filters (`"1=1"`, `"2>0"`, `"1!0"`, `"4&ak47"`, etc.).
pub fn event_matches(
    flags: &str,
    conditions: &[String],
    msg_dest: i32,
    is_alive: Option<bool>,
    args: &[AmxxMsgArg],
) -> bool {
    let want_global = flags.contains('a');
    let want_single = flags.contains('b');
    let is_single = matches!(msg_dest, MSG_ONE | MSG_ONE_UNRELIABLE);
    if want_global || want_single {
        if is_single && !want_single {
            return false;
        }
        if !is_single && !want_global {
            return false;
        }
    }
    let want_dead = flags.contains('d');
    let want_alive = flags.contains('e');
    if (want_dead || want_alive)
        && let Some(alive) = is_alive
    {
        if alive && !want_alive {
            return false;
        }
        if !alive && !want_dead {
            return false;
        }
    }
    for cond in conditions {
        if cond.is_empty() {
            continue;
        }
        if !eval_event_condition(cond, args) {
            return false;
        }
    }
    true
}

fn eval_event_condition(cond: &str, args: &[AmxxMsgArg]) -> bool {
    let bytes = cond.as_bytes();
    let mut split = 0usize;
    while split < bytes.len() && bytes[split].is_ascii_digit() {
        split += 1;
    }
    if split == 0 || split >= bytes.len() {
        return true;
    }
    let Ok(arg_num) = cond[..split].parse::<usize>() else {
        return true;
    };
    if arg_num == 0 || arg_num > args.len() {
        return false;
    }
    let op = bytes[split] as char;
    let rhs = &cond[split + 1..];
    let arg = &args[arg_num - 1];
    match arg {
        AmxxMsgArg::Str(s) => match op {
            '=' => s == rhs,
            '!' => s != rhs,
            '&' => s.contains(rhs),
            _ => true,
        },
        AmxxMsgArg::Angle(f) | AmxxMsgArg::Coord(f) => {
            let Ok(v) = rhs.parse::<f32>() else {
                return false;
            };
            match op {
                '=' => (*f - v).abs() <= f32::EPSILON,
                '!' => (*f - v).abs() > f32::EPSILON,
                '>' => *f > v,
                '<' => *f < v,
                _ => true,
            }
        }
        _ => {
            let lhs = arg.as_int();
            let Ok(v) = rhs.parse::<i32>() else {
                return false;
            };
            match op {
                '=' => lhs == v,
                '!' => lhs != v,
                '>' => lhs > v,
                '<' => lhs < v,
                '&' => (lhs & v) != 0,
                _ => true,
            }
        }
    }
}
