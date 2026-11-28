//! Pure-Rust AMX Mod X (`.amxx`) container loader, Pawn 3.2 bytecode VM, and Counter-Strike
//! 1.6 plugin runtime.
//!
//! Zero `unsafe` (`#![forbid(unsafe_code)]`) and compatible with `wasm32-unknown-unknown`.
//! Ported from AMX Mod X GPL-3 sources (`amxxfile.h`, `amxx_loader.cpp`, `amx.h`, `amx.cpp`,
//! `CPlugin.cpp`).

pub mod amxxfile;
pub mod containers;
pub mod fakemeta;
pub mod messages;
pub mod natives;
pub mod natives_modules;
pub mod runtime;
pub mod vm;

pub use amxxfile::AmxError;
pub use fakemeta::{FMRES_HANDLED, FMRES_IGNORED, FMRES_OVERRIDE, FMRES_SUPERCEDE};
pub use messages::{
    ARG_ANGLE, ARG_BYTE, ARG_CHAR, ARG_COORD, ARG_ENTITY, ARG_LONG, ARG_SHORT, ARG_STRING,
    AmxxMsgArg, BLOCK_NOT, BLOCK_ONCE, BLOCK_SET, MSG_ALL, MSG_BROADCAST, MSG_INIT, MSG_ONE,
    MSG_ONE_UNRELIABLE, MSG_PAS, MSG_PAS_R, MSG_PVS, MSG_PVS_R, MSG_SPEC, PendingAmxxEvent,
};
pub use natives::{
    AmxxCsHooks, AmxxExternalRpc, CMD_CID_BASE, CsxPlayerStats, HAM_HANDLED, HAM_IGNORED,
    HAM_LAST_ENTRY, HAM_OVERRIDE, HAM_SUPERCEDE, HamFunction, HudMessageStyle, MENU_EXIT,
    NoCsHooks, PLUGIN_CONTINUE, PLUGIN_HANDLED, reapi_member,
};
pub use natives_modules::{WEAPON_ENT_BASE, decode_weapon_ent, encode_weapon_ent};
pub use runtime::{AmxxGame, AmxxPlugin, AmxxPluginResmon, AmxxRuntime, PluginStatus};
pub use vm::PawnVm;
