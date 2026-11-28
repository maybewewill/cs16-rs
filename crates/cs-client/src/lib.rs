//! Reusable `cs-client` rendering, camera, input, view, and VGUI2/HUD library modules
//! shared by both the native desktop client and `cs-web` (`wasm32-unknown-unknown`).

pub mod audio;
pub mod camera;
#[cfg(not(target_arch = "wasm32"))]
pub mod http_dl;
pub mod hudtext;
pub mod input;
pub mod render;
pub mod resource_files;
pub mod spectator_inset;
pub mod ui;
pub mod view;
pub mod view_effects;
pub mod world_range;
