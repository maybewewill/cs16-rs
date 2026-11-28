//! Shared `nvault` key-value store and $O(\log N)$ sorted [`LeaderboardStore`] with
//! [`ConfigStorage`] JSON persistence helpers.

use cs_platform::ConfigStorage;

pub use cs_mod_api::LeaderboardEntry;
pub use cs_mod_api::services::{LeaderboardStore, NVaultEntry, NVaultStore};

/// [`ConfigStorage`] key storing the persisted JSON snapshot of shared [`NVaultStore`] vaults.
pub const NVAULT_STORAGE_KEY: &str = "services:nvault:v1";
/// [`ConfigStorage`] key storing the persisted JSON snapshot of shared [`LeaderboardStore`] tables.
pub const LEADERBOARD_STORAGE_KEY: &str = "services:leaderboards:v1";

/// Serializes and saves the entire [`NVaultStore`] into `storage` as UTF-8 JSON.
pub fn save_nvault_store(
    storage: &mut dyn ConfigStorage,
    store: &NVaultStore,
) -> Result<(), String> {
    storage.save(NVAULT_STORAGE_KEY, &store.to_json())
}

/// Hydrates `store` from persisted JSON in `storage`, if present.
pub fn load_nvault_store(
    storage: &dyn ConfigStorage,
    store: &mut NVaultStore,
) -> Result<usize, String> {
    match storage.load(NVAULT_STORAGE_KEY) {
        Some(raw) => store.load_json(&raw),
        None => Ok(0),
    }
}

/// Serializes and saves the entire [`LeaderboardStore`] into `storage` as UTF-8 JSON.
pub fn save_leaderboard_store(
    storage: &mut dyn ConfigStorage,
    store: &LeaderboardStore,
) -> Result<(), String> {
    storage.save(LEADERBOARD_STORAGE_KEY, &store.to_json())
}

/// Hydrates `store` from persisted JSON in `storage`, if present.
pub fn load_leaderboard_store(
    storage: &dyn ConfigStorage,
    store: &mut LeaderboardStore,
) -> Result<usize, String> {
    match storage.load(LEADERBOARD_STORAGE_KEY) {
        Some(raw) => store.load_json(&raw),
        None => Ok(0),
    }
}

/// Persists one entry of `vault` into `storage` under `nvault:<vault>:<key>`.
pub fn save_nvault_entry(
    storage: &mut dyn ConfigStorage,
    vault: &str,
    key: &str,
    value: &str,
    timestamp: i64,
) {
    let full_key = format!("nvault:{vault}:{key}");
    let encoded = format!("{timestamp}\t{value}");
    let _ = storage.save(&full_key, &encoded);
}

/// Removes one persisted `nvault` entry from `storage`.
pub fn remove_nvault_entry(storage: &mut dyn ConfigStorage, vault: &str, key: &str) {
    let full_key = format!("nvault:{vault}:{key}");
    let _ = storage.remove(&full_key);
}
