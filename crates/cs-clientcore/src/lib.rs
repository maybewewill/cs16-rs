//! `cs-clientcore`: the platform-free core of a Protocol 48 client.
//!
//! This crate holds the connection (handshake, netchan, sign-on), client cvars and console
//! commands, the resource list with its precache tables, file consistency and downloads, entity
//! storage and interpolation, movement prediction, and client-side effects / HUD state. Nothing
//! here reads a clock, a file or a socket: time is an argument, packets go through
//! `cs_transport::PacketTransport` and game files through [`ResourceFiles`], so the crate
//! builds for `wasm32-unknown-unknown`.

pub mod commands;
pub mod connection;
pub mod cvars;
pub mod cz_hud;
pub mod demo;
pub mod entities;
pub mod events;
pub mod frames;
pub mod hud;
pub mod interp;
pub mod net_graph;
pub mod precache;
pub mod predict;
pub mod rcon;
pub mod resources;
pub mod sound;
pub mod camera;
pub mod tempents;
pub mod weapons_predict;

pub use commands::{
    CMD_FILTERABLE, CMD_PRIVILEGED, CMD_STUFFTEXT_OK, CommandRegistry, ConsoleCommand,
    stufftext_allowed,
};
pub use connection::{
    CONSISTENCY_REASON, ConnState, ConnStats, Connection, ConnectionConfig, ConsistencyPolicy,
    DatagramTap, MAX_CMDRATE, MESSAGE_LOG_CAPACITY, MIN_CMDRATE, NO_SERVERINFO_REASON,
    ViewAngleUpdate,
};
pub use cvars::{ClientCvars, Cvar};
pub use demo::{DemoPlayer, DemoPlaylist, DemoRecorder, TimeDemoReport};
pub use entities::{ClientEntity, EntityStore, ModelKind};
pub use events::{
    BulletImpactSpec, EventFx, EventQueue, FiredEvent, FxEnv, bullet_impact_spec,
    weapon_shot_attenuation,
};
pub use frames::{ClientClock, ClientFrames, DeltaRefusal, Frame, FrameOutcome, FrameRing};
pub use hud::{ClientEffects, CorpseRecord, HudState};
pub use interp::{EmitInputs, EmitResult, EntityKind, InterpSettings, VisibleEntity};
pub use net_graph::{
    IncomingTimingSample, NET_TIMINGS, NET_TIMINGS_MASK, NetGraphTelemetry, OutgoingTimingSample,
    PacketSampleStatus,
};
pub use precache::{PrecacheEntry, PrecacheTables};
pub use predict::{
    LocalState, PlayerPose, PredictInputs, PredictSettings, PredictedSound, Prediction,
    PredictionCheck, Predictor, WeaponState, split_usercmd,
};
pub use rcon::{RconClient, RconClientState};
pub use resources::{
    AllFilesPresent, HttpFetchResult, HttpFetcher, ResourceFiles, ResourceManager, res_type,
};
pub use sound::{SoundCommand, SoundQueue, SoundStart, VoiceEvent, VoiceQueue};
pub use tempents::{FxRandom, FxWorld, NoWorld, RenderEffect, TempEnt, TempEnts};
pub use weapons_predict::{PredictedViewAnim, PredictedWeaponEvent};
