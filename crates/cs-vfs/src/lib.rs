//! Virtual File System (VFS) mirroring GoldSrc search-path semantics.
//!
//! Layers are mounted from highest priority to lowest:
//! `cstrike_downloads` -> `cstrike_hd` (optional) -> `cstrike` -> `valve` -> `platform`.
//! All lookups are normalized to forward slashes and matched case-insensitively.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use thiserror::Error;
use tracing::{debug, info};

#[derive(Debug, Error)]
pub enum VfsError {
    #[error("could not locate Half-Life / Counter-Strike 1.6 directory; pass --gamedir <path> or set CS16_GAMEDIR")]
    GameDirNotFound,
    #[error("game directory does not exist or lacks cstrike/valve folders: {0}")]
    InvalidGameDir(PathBuf),
    #[error("asset not found in VFS: {0}")]
    NotFound(String),
    #[error("I/O error reading {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone)]
pub struct VfsConfig {
    pub enable_hd_models: bool,
    pub enable_downloads: bool,
}

impl Default for VfsConfig {
    fn default() -> Self {
        Self {
            enable_hd_models: false,
            enable_downloads: true,
        }
    }
}

/// Lazy asset backend for non-disk environments (e.g. browser DirectoryHandle / IndexedDB / OPFS).
pub trait VfsBackend: Send + Sync + std::fmt::Debug {
    /// Returns normalized lowercase relative paths available from this backend.
    fn list_paths(&self) -> Vec<String>;
    fn contains(&self, normalized_path: &str) -> bool;
    fn read_bytes(&self, normalized_path: &str) -> Result<Vec<u8>, VfsError>;
}

#[derive(Debug, Default)]
struct CacheInner {
    entries: HashMap<String, Vec<u8>>,
    order: VecDeque<String>,
    total_bytes: usize,
}

/// Caching wrapper around a [`VfsBackend`] for lazy reads within a byte budget.
#[derive(Debug)]
pub struct CachingBackend<B> {
    inner: B,
    max_bytes: usize,
    cache: RwLock<CacheInner>,
}

impl<B: VfsBackend> CachingBackend<B> {
    pub fn new(inner: B, max_bytes: usize) -> Self {
        Self {
            inner,
            max_bytes,
            cache: RwLock::new(CacheInner::default()),
        }
    }

    pub fn inner(&self) -> &B {
        &self.inner
    }

    pub fn cache_len(&self) -> usize {
        self.cache.read().map_or(0, |c| c.entries.len())
    }

    pub fn cached_bytes(&self) -> usize {
        self.cache.read().map_or(0, |c| c.total_bytes)
    }
}

impl<B: VfsBackend> VfsBackend for CachingBackend<B> {
    fn list_paths(&self) -> Vec<String> {
        self.inner.list_paths()
    }

    fn contains(&self, normalized_path: &str) -> bool {
        if let Ok(guard) = self.cache.read()
            && guard.entries.contains_key(normalized_path)
        {
            return true;
        }
        self.inner.contains(normalized_path)
    }

    fn read_bytes(&self, normalized_path: &str) -> Result<Vec<u8>, VfsError> {
        if let Ok(guard) = self.cache.read()
            && let Some(bytes) = guard.entries.get(normalized_path)
        {
            return Ok(bytes.clone());
        }
        let bytes = self.inner.read_bytes(normalized_path)?;
        if bytes.len() <= self.max_bytes
            && let Ok(mut guard) = self.cache.write()
            && !guard.entries.contains_key(normalized_path)
        {
            while guard.total_bytes + bytes.len() > self.max_bytes
                && let Some(evict) = guard.order.pop_front()
            {
                if let Some(old) = guard.entries.remove(&evict) {
                    guard.total_bytes = guard.total_bytes.saturating_sub(old.len());
                }
            }
            guard.total_bytes += bytes.len();
            guard.order.push_back(normalized_path.to_string());
            guard
                .entries
                .insert(normalized_path.to_string(), bytes.clone());
        }
        Ok(bytes)
    }
}

/// Where the bytes of an indexed file come from.
#[derive(Debug, Clone)]
enum Source {
    /// Winning real filesystem path.
    Disk(PathBuf),
    /// File contents held in memory.
    Memory(Vec<u8>),
    /// Deferred read via custom backend.
    Backend(Arc<dyn VfsBackend>),
}

/// Case-insensitive multi-layer VFS over an installed Half-Life / CS 1.6 folder,
/// a backend ([`Vfs::from_backend`]), or in-memory files ([`Vfs::from_memory`],
/// [`Vfs::from_layered_memory`]).
#[derive(Debug, Clone)]
pub struct Vfs {
    root: PathBuf,
    config: VfsConfig,
    /// Mounted subdirectories from highest to lowest priority.
    layers: Vec<PathBuf>,
    /// Normalized lowercase relative path -> winning (highest-priority) file source.
    index: HashMap<String, Source>,
    /// Lower-priority sources shadowed by `index` (stored lowest-to-highest priority) so
    /// [`Vfs::read_all_layers`] can layer `valve/` + `cstrike/` text tables identically on native
    /// and `wasm32`.
    shadowed: HashMap<String, Vec<Source>>,
    /// Mod asset overlay layers above base GoldSrc directories (highest priority last).
    mod_overlays: Vec<(String, HashMap<String, Source>)>,
    /// Optional backend for lazy lookups outside static `index` enumeration.
    backend: Option<Arc<dyn VfsBackend>>,
    /// True when files were supplied in memory or via backend; never re-walks disk.
    in_memory: bool,
    /// Files stored while the game runs ([`Vfs::store_download`]). Shared by every clone of
    /// this `Vfs`, so what the network code stores is what the renderer and the audio loader
    /// read, and kept across [`Vfs::rebuild_index`].
    downloads: Arc<RwLock<DownloadLayer>>,
    /// Retail `addons_folder` (`_setaddons_folder 1`): mount `<gamedir>_addon` directories.
    addons_folder: bool,
    /// Active game directory (`-game <mod>` / `_setgamedir`), `cstrike` by default.
    game: String,
}

/// Most bytes of downloaded files a [`Vfs`] without a disk root keeps in memory.
pub const MAX_MEMORY_DOWNLOAD_BYTES: usize = 256 * 1024 * 1024;
/// Most bytes [`Vfs::store_download`] writes to disk through one `Vfs` (and its clones): a
/// server cannot fill the disk with repeated maximum-size files.
pub const MAX_DISK_DOWNLOAD_BYTES: usize = 2 * 1024 * 1024 * 1024;
/// Largest single downloaded file [`Vfs::store_download`] keeps (`MAX_NETCHAN_DECOMPRESSED_SIZE`).
pub const MAX_DOWNLOAD_FILE_BYTES: usize = 64 * 1024 * 1024;
/// Directory (under the game root) downloads are written to, `%s/%s_downloads` in `hw.dll`.
pub const DOWNLOAD_DIR: &str = "cstrike_downloads";

/// Where a stored download's bytes are.
#[derive(Debug, Clone)]
enum DownloadEntry {
    /// A file written under `<root>/cstrike_downloads`.
    Disk(PathBuf),
    /// Held in memory (a `Vfs` with no disk root, such as the browser's).
    Memory(Arc<[u8]>),
}

#[derive(Debug, Default)]
struct DownloadLayer {
    files: HashMap<String, DownloadEntry>,
    memory_bytes: usize,
    disk_bytes: usize,
}

impl Vfs {
    /// Mount a specific Half-Life root directory (containing `valve/` and `cstrike/`).
    pub fn open(root: impl AsRef<Path>, config: VfsConfig) -> Result<Self, VfsError> {
        let root = root.as_ref().to_path_buf();
        let has_cstrike = root.join("cstrike").is_dir();
        let has_valve = root.join("valve").is_dir();
        if !root.is_dir() || (!has_cstrike && !has_valve) {
            return Err(VfsError::InvalidGameDir(root));
        }

        let mut vfs = Self {
            root,
            config,
            layers: Vec::new(),
            index: HashMap::new(),
            shadowed: HashMap::new(),
            mod_overlays: Vec::new(),
            backend: None,
            in_memory: false,
            downloads: Arc::default(),
            addons_folder: false,
            game: "cstrike".to_string(),
        };
        vfs.rebuild_index();
        Ok(vfs)
    }

    /// Build a VFS over in-memory files. Paths are normalized with [`Vfs::normalize`];
    /// a later entry with the same normalized path replaces an earlier one.
    /// The instance has no disk root or layers, and [`Vfs::resolve`] returns `None` for its files.
    pub fn from_memory(files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        let index = files
            .into_iter()
            .map(|(path, bytes)| (Self::normalize(&path), Source::Memory(bytes)))
            .collect();
        Self {
            root: PathBuf::new(),
            config: VfsConfig::default(),
            layers: Vec::new(),
            index,
            shadowed: HashMap::new(),
            mod_overlays: Vec::new(),
            backend: None,
            in_memory: true,
            downloads: Arc::default(),
            addons_folder: false,
            game: "cstrike".to_string(),
        }
    }

    /// Build a multi-layer VFS from relative paths exported by browser folder pickers or drag-and-drop
    /// (`Half-Life/cstrike/...`, `valve/...`, `cstrike_hd/...`, `cstrike_downloads/...`, `mods/<id>/...`),
    /// enforcing GoldSrc layer priority regardless of iteration order.
    pub fn from_layered_memory(
        entries: impl IntoIterator<Item = (String, Vec<u8>)>,
        config: VfsConfig,
    ) -> Self {
        let mut by_path: HashMap<String, Vec<(u8, Vec<u8>)>> = HashMap::new();
        for (raw_path, bytes) in entries {
            let Some((rank, rel)) = split_goldsrc_layer(&raw_path, &config) else {
                continue;
            };
            let list = by_path.entry(rel).or_default();
            if let Some(slot) = list.iter_mut().find(|(r, _)| *r == rank) {
                slot.1 = bytes;
            } else {
                list.push((rank, bytes));
            }
        }
        let mut index = HashMap::with_capacity(by_path.len());
        let mut shadowed = HashMap::new();
        for (path, mut list) in by_path {
            list.sort_by_key(|(rank, _)| *rank);
            if let Some((_, top)) = list.pop() {
                index.insert(path.clone(), Source::Memory(top));
                if !list.is_empty() {
                    shadowed.insert(
                        path,
                        list.into_iter().map(|(_, b)| Source::Memory(b)).collect(),
                    );
                }
            }
        }
        Self {
            root: PathBuf::new(),
            config,
            layers: Vec::new(),
            index,
            shadowed,
            mod_overlays: Vec::new(),
            backend: None,
            in_memory: true,
            downloads: Arc::default(),
            addons_folder: false,
            game: "cstrike".to_string(),
        }
    }

    /// Build a VFS backed by a custom lazy [`VfsBackend`] (for browser/OPFS/IndexedDB storage).
    pub fn from_backend(backend: Arc<dyn VfsBackend>) -> Self {
        let index = backend
            .list_paths()
            .into_iter()
            .map(|p| (Self::normalize(&p), Source::Backend(Arc::clone(&backend))))
            .collect();
        Self {
            root: PathBuf::new(),
            config: VfsConfig::default(),
            layers: Vec::new(),
            index,
            shadowed: HashMap::new(),
            mod_overlays: Vec::new(),
            backend: Some(backend),
            in_memory: true,
            downloads: Arc::default(),
            addons_folder: false,
            game: "cstrike".to_string(),
        }
    }

    /// Auto-discover Half-Life / CS 1.6 directory from explicit arg, `CS16_GAMEDIR`,
    /// Steam's `libraryfolders.vdf`, or common install locations.
    pub fn discover(explicit: Option<&Path>, config: VfsConfig) -> Result<Self, VfsError> {
        if let Some(dir) = explicit {
            return Self::open(dir, config);
        }

        if let Ok(env_dir) = std::env::var("CS16_GAMEDIR") {
            let path = PathBuf::from(env_dir);
            if let Ok(vfs) = Self::open(&path, config.clone()) {
                return Ok(vfs);
            }
        }

        for candidate in candidate_game_dirs() {
            if let Ok(vfs) = Self::open(&candidate, config.clone()) {
                info!(path = %candidate.display(), "Discovered Half-Life / CS 1.6 assets");
                return Ok(vfs);
            }
        }

        Err(VfsError::GameDirNotFound)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn config(&self) -> &VfsConfig {
        &self.config
    }

    pub fn layers(&self) -> &[PathBuf] {
        &self.layers
    }

    pub fn file_count(&self) -> usize {
        self.index.len()
    }

    /// Toggle HD models layer (`cstrike_hd`) and re-index immediately.
    pub fn set_hd_models(&mut self, enabled: bool) {
        if self.config.enable_hd_models != enabled {
            self.config.enable_hd_models = enabled;
            self.rebuild_index();
        }
    }

    /// Whether the `<gamedir>_addon` directories are mounted.
    pub fn addons_folder(&self) -> bool {
        self.addons_folder
    }

    /// Retail `_setaddons_folder`: mount (or unmount) `cstrike_addon` / `valve_addon` and
    /// re-index. As in hw.dll the addon directories sit above their game directory, so
    /// their files override the stock ones.
    pub fn set_addons_folder(&mut self, enabled: bool) {
        if self.addons_folder != enabled {
            self.addons_folder = enabled;
            self.rebuild_index();
        }
    }

    /// The active game directory name (`cstrike` unless `-game` / `_setgamedir` changed it).
    pub fn game_dir(&self) -> &str {
        &self.game
    }

    /// Retail `-game <mod>` / `_setgamedir <mod>`: make `<root>/<name>` the game directory
    /// (`<name>_downloads`, `<name>_addon`, `<name>_hd`, `<name>`, then `valve`, `platform`) and
    /// re-index. `name` must be a plain directory name that exists under the root.
    pub fn set_game_dir(&mut self, name: &str) -> Result<(), VfsError> {
        let name = name.trim();
        let plain = !name.is_empty()
            && name.len() <= 64
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !plain || !self.root.join(name).is_dir() {
            return Err(VfsError::InvalidGameDir(self.root.join(name)));
        }
        if self.game != name {
            self.game = name.to_string();
            self.rebuild_index();
        }
        Ok(())
    }

    /// Re-scan the disk layers. Does nothing for an in-memory VFS.
    pub fn rebuild_index(&mut self) {
        if self.in_memory {
            return;
        }
        self.layers.clear();
        self.index.clear();
        self.shadowed.clear();

        let game = self.game.clone();
        let mut layer_names: Vec<String> = Vec::new();
        if self.config.enable_downloads {
            layer_names.push(format!("{game}_downloads"));
        }
        // hw.dll search-path order: `<game>_addon` comes before `<game>_hd` and `<game>`, so
        // addon content overrides stock files; `valve_addon` sits above `valve`.
        if self.addons_folder {
            layer_names.push(format!("{game}_addon"));
        }
        if self.config.enable_hd_models {
            layer_names.push(format!("{game}_hd"));
        }
        layer_names.push(game.clone());
        if self.addons_folder && game != "valve" {
            layer_names.push("valve_addon".to_string());
        }
        if game != "valve" {
            layer_names.push("valve".to_string());
        }
        layer_names.push("platform".to_string());

        for name in layer_names {
            let dir = self.root.join(name);
            if dir.is_dir() {
                self.layers.push(dir);
            }
        }

        // Index from lowest priority to highest so higher priority layers overwrite lower ones,
        // preserving shadowed lower-priority sources for layered text files (`read_all_layers`).
        for layer in self.layers.iter().rev() {
            walk_layer_inner(layer, layer, &mut self.index, Some(&mut self.shadowed));
        }

        // Layer any on-disk `<root>/mods/<id>` asset packs above base GoldSrc layers.
        let mods_root = self.root.join("mods");
        if mods_root.is_dir()
            && let Ok(entries) = fs::read_dir(&mods_root)
        {
            let mut mod_dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            mod_dirs.sort();
            for dir in mod_dirs {
                let assets_sub = dir.join("assets");
                let scan_root = if assets_sub.is_dir() {
                    &assets_sub
                } else {
                    &dir
                };
                walk_layer_inner(scan_root, scan_root, &mut self.index, Some(&mut self.shadowed));
            }
        }

        debug!(
            root = %self.root.display(),
            layers = self.layers.len(),
            files = self.index.len(),
            "Indexed GoldSrc VFS"
        );
    }

    /// Normalize a GoldSrc asset path (forward slashes, stripped leading `./` or `/`, lowercase).
    pub fn normalize(rel_path: &str) -> String {
        let mut s = rel_path.trim().replace('\\', "/");
        while let Some(stripped) = s.strip_prefix("./") {
            s = stripped.to_string();
        }
        while let Some(stripped) = s.strip_prefix('/') {
            s = stripped.to_string();
        }
        s.to_ascii_lowercase()
    }

    /// Validates a mod identifier (`[a-z0-9_-]`) for VFS overlay mounting.
    pub fn is_valid_mod_id(mod_id: &str) -> bool {
        !mod_id.is_empty()
            && mod_id
                .bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    }

    fn is_safe_overlay_path(rel_path: &str) -> bool {
        let norm = Self::normalize(rel_path);
        !norm.is_empty()
            && !norm.contains('\0')
            && !norm.split('/').any(|seg| seg.is_empty() || seg == "." || seg == "..")
    }

    fn lookup_source(&self, normalized_key: &str) -> Option<&Source> {
        for (_, overlay) in self.mod_overlays.iter().rev() {
            if let Some(src) = overlay.get(normalized_key) {
                return Some(src);
            }
        }
        self.index.get(normalized_key)
    }

    /// Mounts a disk directory as an asset overlay for `mod_id` above `cstrike` layers.
    pub fn mount_mod_dir(&mut self, mod_id: &str, dir: &Path) -> Result<usize, VfsError> {
        if !Self::is_valid_mod_id(mod_id) || !dir.is_dir() {
            return Err(VfsError::InvalidGameDir(dir.to_path_buf()));
        }
        let mut map = HashMap::new();
        walk_layer(dir, dir, &mut map);
        let count = map.len();
        self.unmount_mod_assets(mod_id);
        self.mod_overlays.push((mod_id.to_string(), map));
        Ok(count)
    }

    /// Mounts in-memory asset bytes for `mod_id` above `cstrike` layers (for downloaded mods).
    pub fn mount_mod_assets(
        &mut self,
        mod_id: &str,
        files: impl IntoIterator<Item = (String, Vec<u8>)>,
    ) -> Result<usize, VfsError> {
        if !Self::is_valid_mod_id(mod_id) {
            return Err(VfsError::InvalidGameDir(PathBuf::from(mod_id)));
        }
        let mut map = HashMap::new();
        for (raw_path, bytes) in files {
            if !Self::is_safe_overlay_path(&raw_path) {
                return Err(VfsError::NotFound(raw_path));
            }
            let key = Self::normalize(&raw_path);
            map.insert(key, Source::Memory(bytes));
        }
        let count = map.len();
        self.unmount_mod_assets(mod_id);
        self.mod_overlays.push((mod_id.to_string(), map));
        Ok(count)
    }

    /// Removes any mounted asset overlay for `mod_id`.
    pub fn unmount_mod_assets(&mut self, mod_id: &str) -> bool {
        let before = self.mod_overlays.len();
        self.mod_overlays.retain(|(id, _)| id != mod_id);
        self.mod_overlays.len() != before
    }

    /// Mounts in-memory fallback assets strictly BELOW all existing VFS layers (`cstrike`,
    /// `valve`, `platform`, mods, or backend). Existing files are never shadowed.
    /// Returns the number of newly added fallback entries.
    pub fn mount_fallback_assets(
        &mut self,
        files: impl IntoIterator<Item = (String, Vec<u8>)>,
    ) -> usize {
        let mut added = 0usize;
        for (raw_path, bytes) in files {
            let key = match split_goldsrc_layer(&raw_path, &self.config) {
                Some((_, rel)) => rel,
                None => continue,
            };
            if self.index.contains_key(&key)
                || self.backend.as_ref().is_some_and(|b| b.contains(&key))
            {
                continue;
            }
            self.index.insert(key, Source::Memory(bytes));
            added += 1;
        }
        added
    }

    /// Keeps a file the server sent (`dlfile` or HTTP FastDL) where every holder of this `Vfs`
    /// or a clone of it can read it. Returns `false`, storing nothing, when
    ///
    /// - the name is not a plain relative path (no `..`, drive letters, streams, Windows 8.3
    ///   `~` short names or reserved device names);
    /// - the file exists already in any layer, a backend or an earlier download: a download
    ///   fills a gap and never replaces or shadows a game file;
    /// - it is empty or above [`MAX_DOWNLOAD_FILE_BYTES`];
    /// - the disk write failed, or this `Vfs` already stored [`MAX_DISK_DOWNLOAD_BYTES`] on disk
    ///   (or, without a disk root, [`MAX_MEMORY_DOWNLOAD_BYTES`] in memory).
    ///
    /// With a game root the file is written to `<root>/cstrike_downloads/<path>` (created, never
    /// truncated) and survives the session; every game layer on disk is asked as well, so the
    /// operating system's own case and short-name rules cannot be used to reach a file the index
    /// does not know. Otherwise (the browser's in-memory `Vfs`) it is held in memory.
    pub fn store_download(&self, rel_path: &str, data: &[u8]) -> bool {
        let key = Self::normalize(rel_path);
        if data.is_empty()
            || data.len() > MAX_DOWNLOAD_FILE_BYTES
            || !Self::is_safe_download_path(&key)
            || self.exists(&key)
        {
            return false;
        }
        let Ok(mut layer) = self.downloads.write() else {
            return false;
        };
        if layer.files.contains_key(&key) {
            return false;
        }
        let entry = if self.in_memory || !self.config.enable_downloads || !self.root.is_dir() {
            if layer.memory_bytes.saturating_add(data.len()) > MAX_MEMORY_DOWNLOAD_BYTES {
                return false;
            }
            layer.memory_bytes += data.len();
            DownloadEntry::Memory(Arc::from(data))
        } else {
            if layer.disk_bytes.saturating_add(data.len()) > MAX_DISK_DOWNLOAD_BYTES {
                return false;
            }
            match write_download_file(&self.root, &self.game, &key, data) {
                Some(path) => {
                    layer.disk_bytes += data.len();
                    DownloadEntry::Disk(path)
                }
                None => return false,
            }
        };
        debug!(path = %key, bytes = data.len(), "stored download");
        layer.files.insert(key, entry);
        true
    }

    /// Whether `key` (already [`normalize`](Self::normalize)d) is a name a download may take.
    fn is_safe_download_path(key: &str) -> bool {
        if key.is_empty() || key.len() > 260 || key.contains('\0') {
            return false;
        }
        key.split('/').all(|seg| {
            let stem = seg.split('.').next().unwrap_or("");
            let reserved = matches!(stem, "con" | "prn" | "aux" | "nul" | "conin$" | "conout$")
                || ((stem.starts_with("com") || stem.starts_with("lpt"))
                    && stem.len() == 4
                    && stem.as_bytes()[3].is_ascii_digit());
            !seg.is_empty()
                && seg != "."
                && seg != ".."
                && !reserved
                && !seg.ends_with('.')
                && !seg.ends_with(' ')
                && !seg
                    .chars()
                    .any(|c| c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|' | '~'))
        })
    }

    fn download_entry(&self, key: &str) -> Option<DownloadEntry> {
        self.downloads.read().ok()?.files.get(key).cloned()
    }

    /// Real filesystem path of a disk-backed file; `None` if absent or held in memory/backend.
    pub fn resolve(&self, rel_path: &str) -> Option<&Path> {
        match self.lookup_source(&Self::normalize(rel_path))? {
            Source::Disk(path) => Some(path),
            Source::Memory(_) | Source::Backend(_) => None,
        }
    }

    pub fn exists(&self, rel_path: &str) -> bool {
        let key = Self::normalize(rel_path);
        self.lookup_source(&key).is_some()
            || self.backend.as_ref().is_some_and(|b| b.contains(&key))
            || self.download_entry(&key).is_some()
    }

    pub fn read_bytes(&self, rel_path: &str) -> Result<Vec<u8>, VfsError> {
        let key = Self::normalize(rel_path);
        match self.lookup_source(&key) {
            None => {
                if let Some(backend) = &self.backend
                    && backend.contains(&key)
                {
                    return backend.read_bytes(&key);
                }
                match self.download_entry(&key) {
                    Some(DownloadEntry::Memory(bytes)) => Ok(bytes.to_vec()),
                    Some(DownloadEntry::Disk(real_path)) => {
                        fs::read(&real_path).map_err(|source| VfsError::Io {
                            path: real_path,
                            source,
                        })
                    }
                    None => Err(VfsError::NotFound(rel_path.to_string())),
                }
            }
            Some(Source::Memory(bytes)) => Ok(bytes.clone()),
            Some(Source::Disk(real_path)) => fs::read(real_path).map_err(|source| VfsError::Io {
                path: real_path.clone(),
                source,
            }),
            Some(Source::Backend(backend)) => backend.read_bytes(&key),
        }
    }

    pub fn read_string_lossy(&self, rel_path: &str) -> Result<String, VfsError> {
        let bytes = self.read_bytes(rel_path)?;
        Ok(decode_text_bytes(&bytes))
    }

    /// Reads every copy of `rel_path` across all mounted layers in **lowest-to-highest** priority
    /// order (e.g. `platform` -> `valve` -> `cstrike` -> `cstrike_hd` -> `cstrike_downloads` ->
    /// mod overlays). Works identically on disk-backed VFS and `wasm32` / in-memory layered VFS.
    pub fn read_all_layers(&self, rel_path: &str) -> Vec<Vec<u8>> {
        let key = Self::normalize(rel_path);
        let read_src = |src: &Source| -> Option<Vec<u8>> {
            match src {
                Source::Memory(bytes) => Some(bytes.clone()),
                Source::Disk(real_path) => fs::read(real_path).ok(),
                Source::Backend(backend) => backend.read_bytes(&key).ok(),
            }
        };
        let mut out = Vec::new();
        if let Some(lower) = self.shadowed.get(&key) {
            for src in lower {
                if let Some(bytes) = read_src(src) {
                    out.push(bytes);
                }
            }
        }
        if let Some(src) = self.index.get(&key) {
            if let Some(bytes) = read_src(src) {
                out.push(bytes);
            }
        } else if let Some(backend) = &self.backend
            && backend.contains(&key)
            && let Ok(bytes) = backend.read_bytes(&key)
        {
            out.push(bytes);
        }
        for (_, overlay) in &self.mod_overlays {
            if let Some(src) = overlay.get(&key)
                && let Some(bytes) = read_src(src)
            {
                out.push(bytes);
            }
        }
        if out.is_empty()
            && let Some(dl) = self.download_entry(&key)
        {
            match dl {
                DownloadEntry::Memory(bytes) => out.push(bytes.to_vec()),
                DownloadEntry::Disk(real_path) => {
                    if let Ok(bytes) = fs::read(real_path) {
                        out.push(bytes);
                    }
                }
            }
        }
        out
    }

    /// List unique file stems or normalized relative paths directly inside `dir` with extension `ext`
    /// (without leading dot, case-insensitive). Returns sorted filenames (e.g. `"de_dust2.bsp"`).
    pub fn list_dir(&self, dir: &str, ext: Option<&str>) -> Vec<String> {
        let prefix = Self::normalize(dir);
        let prefix_slash = if prefix.is_empty() {
            String::new()
        } else {
            format!("{}/", prefix.trim_end_matches('/'))
        };
        let ext_lower = ext.map(|e| format!(".{}", e.trim_start_matches('.').to_ascii_lowercase()));

        let mut results = BTreeSet::new();
        let downloaded: Vec<String> = self
            .downloads
            .read()
            .map(|layer| layer.files.keys().cloned().collect())
            .unwrap_or_default();
        for key in self
            .index
            .keys()
            .chain(self.mod_overlays.iter().flat_map(|(_, m)| m.keys()))
            .chain(downloaded.iter())
        {
            let Some(rest) = key.strip_prefix(&prefix_slash) else {
                continue;
            };
            if rest.contains('/') {
                continue;
            }
            if let Some(ref suffix) = ext_lower
                && !rest.ends_with(suffix)
            {
                continue;
            }
            results.insert(rest.to_string());
        }
        results.into_iter().collect()
    }

    /// Return sorted map names (without `.bsp` extension) from `maps/`.
    pub fn list_maps(&self) -> Vec<String> {
        self.list_dir("maps", Some("bsp"))
            .into_iter()
            .filter_map(|name| name.strip_suffix(".bsp").map(str::to_string))
            .collect()
    }
}

/// Writes a download to `<root>/cstrike_downloads/<key>`. `None` when the same name exists in a
/// game directory on disk (asked of the operating system, which resolves case and short names
/// the index cannot), when the path would leave the downloads directory, or on an I/O error.
fn write_download_file(root: &Path, game: &str, key: &str, data: &[u8]) -> Option<PathBuf> {
    use std::io::Write;

    let downloads = format!("{game}_downloads");
    let hd = format!("{game}_hd");
    for layer in [downloads.as_str(), hd.as_str(), game, "valve", "platform"] {
        if root.join(layer).join(key).exists() {
            return None;
        }
    }
    let base = root.join(&downloads);
    let target = base.join(key);
    let parent = target.parent()?;
    fs::create_dir_all(parent).ok()?;
    let inside = fs::canonicalize(parent)
        .ok()?
        .starts_with(fs::canonicalize(&base).ok()?);
    if !inside {
        return None;
    }
    // `create_new` refuses an existing file (and a symbolic link in its place).
    let written = {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target)
            .ok()?;
        file.write_all(data).and_then(|()| file.flush())
    };
    if written.is_err() {
        let _ = fs::remove_file(&target);
        return None;
    }
    Some(target)
}

fn split_goldsrc_layer(raw_path: &str, config: &VfsConfig) -> Option<(u8, String)> {
    let norm = Vfs::normalize(raw_path);
    if norm.is_empty() {
        return None;
    }
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    for (idx, &seg) in parts.iter().enumerate() {
        let rank = match seg {
            "demo" | "demo_fallback" => Some((0u8, idx + 1)),
            "platform" => Some((1u8, idx + 1)),
            "valve" => Some((2u8, idx + 1)),
            "cstrike" => Some((3u8, idx + 1)),
            "cstrike_hd" => config.enable_hd_models.then_some((4u8, idx + 1)),
            "cstrike_downloads" => config.enable_downloads.then_some((5u8, idx + 1)),
            "mods" if idx + 2 < parts.len() => Some((6u8, idx + 2)),
            _ => None,
        };
        if let Some((r, rest_start)) = rank {
            if rest_start >= parts.len() {
                return None;
            }
            return Some((r, parts[rest_start..].join("/")));
        }
    }
    Some((3, parts.join("/")))
}

fn walk_layer(base: &Path, current: &Path, index: &mut HashMap<String, Source>) {
    walk_layer_inner(base, current, index, None);
}

fn walk_layer_inner(
    base: &Path,
    current: &Path,
    index: &mut HashMap<String, Source>,
    mut shadowed: Option<&mut HashMap<String, Vec<Source>>>,
) {
    let Ok(entries) = fs::read_dir(current) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            walk_layer_inner(base, &path, index, shadowed.as_deref_mut());
        } else if ft.is_file()
            && let Ok(rel) = path.strip_prefix(base)
        {
            let rel_str = rel.to_string_lossy();
            let key = Vfs::normalize(&rel_str);
            if let Some(prev) = index.insert(key.clone(), Source::Disk(path))
                && let Some(shadow_map) = shadowed.as_deref_mut()
            {
                shadow_map.entry(key).or_default().push(prev);
            }
        }
    }
}

fn candidate_game_dirs() -> Vec<PathBuf> {
    candidate_game_dirs_with(&cs_platform::xdg::PlatformEnv::from_host(), &|p| {
        fs::read_to_string(p).ok()
    })
}

/// Returns candidate Half-Life / CS 1.6 install directories using XDG, Flatpak Steam, SteamOS/Deck
/// microSD, macOS Application Support, and Windows Steam library discovery.
pub fn candidate_game_dirs_with(
    env: &cs_platform::xdg::PlatformEnv,
    read_vdf: &dyn Fn(&Path) -> Option<String>,
) -> Vec<PathBuf> {
    let mut dirs = cs_platform::xdg::candidate_steam_half_life_dirs_with(env, read_vdf);
    if let Some(data_dir) = cs_platform::xdg::data_dir_with(env, "cs16-rs") {
        let candidate = data_dir.join("Half-Life");
        if !dirs.contains(&candidate) {
            dirs.push(candidate);
        }
    }
    dirs
}

/// Returns the user configuration directory (`$XDG_CONFIG_HOME/cs16-rs` on Linux).
pub fn xdg_config_dir() -> Option<PathBuf> {
    cs_platform::xdg::config_dir("cs16-rs")
}

/// Returns the user data directory (`$XDG_DATA_HOME/cs16-rs` on Linux).
pub fn xdg_data_dir() -> Option<PathBuf> {
    cs_platform::xdg::data_dir("cs16-rs")
}

/// Resolves candidate paths for a user config file (such as `config.cfg`), checking the XDG/OS
/// config directory first and then the user data directory.
pub fn candidate_user_config_paths(filename: &str) -> Vec<PathBuf> {
    candidate_user_config_paths_with(&cs_platform::xdg::PlatformEnv::from_host(), filename)
}

/// Deterministic [`candidate_user_config_paths`] using an explicit [`cs_platform::xdg::PlatformEnv`].
pub fn candidate_user_config_paths_with(
    env: &cs_platform::xdg::PlatformEnv,
    filename: &str,
) -> Vec<PathBuf> {
    if filename.is_empty()
        || filename.contains(['/', '\\', '\0'])
        || filename.contains("..")
    {
        return Vec::new();
    }
    let mut paths = Vec::new();
    if let Some(cfg) = cs_platform::xdg::config_dir_with(env, "cs16-rs") {
        paths.push(cfg.join(filename));
    }
    if let Some(data) = cs_platform::xdg::data_dir_with(env, "cs16-rs") {
        let p = data.join(filename);
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths
}

/// Extract quoted `"path"` values from Steam's `libraryfolders.vdf`.
pub fn parse_steam_library_paths(vdf: &str) -> Vec<PathBuf> {
    cs_platform::xdg::parse_library_folders_vdf(vdf)
}

/// Decode Valve/GoldSrc text files supporting UTF-16LE BOM (`FF FE`), UTF-16BE BOM (`FE FF`),
/// UTF-8 BOM (`EF BB BF`), and plain UTF-8 / ANSI fallback.
pub fn decode_text_bytes(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.len() >= 2 && bytes[0] == 0xFE && bytes[1] == 0xFF {
        let u16s: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes(*c))
            .collect();
        String::from_utf16_lossy(&u16s)
    } else if bytes.len() >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF {
        String::from_utf8_lossy(&bytes[3..]).into_owned()
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_goldsrc_paths() {
        assert_eq!(Vfs::normalize(r"\Maps\DE_DUST2.BSP"), "maps/de_dust2.bsp");
        assert_eq!(
            Vfs::normalize("./resource/TrackerScheme.res"),
            "resource/trackerscheme.res"
        );
    }

    #[test]
    fn parses_steam_library_vdf() {
        let sample = r#"
        "libraryfolders"
        {
            "0"
            {
                "path"      "C:\\Program Files (x86)\\Steam"
            }
            "1"
            {
                "path"      "D:\\SteamLibrary"
            }
        }
        "#;
        let libs = parse_steam_library_paths(sample);
        assert_eq!(libs.len(), 2);
        assert_eq!(libs[0], PathBuf::from(r"C:\Program Files (x86)\Steam"));
        assert_eq!(libs[1], PathBuf::from(r"D:\SteamLibrary"));
    }

    #[test]
    fn memory_vfs_reads_lists_and_is_case_insensitive() {
        let vfs = Vfs::from_memory([("Maps/De_Dust2.bsp".to_string(), b"x".to_vec())]);
        assert!(vfs.exists("maps/de_dust2.bsp"));
        assert_eq!(vfs.read_bytes("MAPS/de_dust2.BSP").unwrap(), b"x");
        assert_eq!(vfs.list_maps(), vec!["de_dust2"]);
        assert_eq!(vfs.file_count(), 1);
        assert!(vfs.resolve("maps/de_dust2.bsp").is_none());
    }

    #[test]
    fn discovers_local_cs16_if_installed() {
        let Ok(vfs) = Vfs::discover(None, VfsConfig::default()) else {
            return; // Soft-skip in CI environments without local Half-Life assets
        };
        assert!(vfs.file_count() > 100);
        assert!(vfs.exists("resource/TrackerScheme.res"));
        assert!(vfs.exists("sprites/hud.txt"));
        assert!(vfs.exists("maps/de_dust2.bsp"));
        let maps = vfs.list_maps();
        assert!(maps.iter().any(|m| m == "de_dust2"));
    }

    #[derive(Debug)]
    struct CountingBackend {
        files: HashMap<String, Vec<u8>>,
        reads: std::sync::atomic::AtomicUsize,
    }

    impl VfsBackend for CountingBackend {
        fn list_paths(&self) -> Vec<String> {
            self.files.keys().cloned().collect()
        }

        fn contains(&self, normalized_path: &str) -> bool {
            self.files.contains_key(normalized_path)
        }

        fn read_bytes(&self, normalized_path: &str) -> Result<Vec<u8>, VfsError> {
            self.reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.files
                .get(normalized_path)
                .cloned()
                .ok_or_else(|| VfsError::NotFound(normalized_path.to_string()))
        }
    }

    #[test]
    fn layered_memory_vfs_resolves_goldsrc_layer_priority() {
        // Deliberately insert higher-priority cstrike before valve to verify priority beats order.
        let entries = [
            (
                "Half-Life/cstrike/sprites/hud.txt".to_string(),
                b"cs-hud".to_vec(),
            ),
            ("Half-Life/valve/sprites/hud.txt".to_string(), b"valve-hud".to_vec()),
            ("Half-Life/valve/gfx/palette.lmp".to_string(), b"pal".to_vec()),
            (
                "Half-Life/cstrike_hd/models/v_ak47.mdl".to_string(),
                b"hd-ak".to_vec(),
            ),
            (
                "Half-Life/cstrike/models/v_ak47.mdl".to_string(),
                b"sd-ak".to_vec(),
            ),
        ];
        let vfs_sd = Vfs::from_layered_memory(entries.clone(), VfsConfig::default());
        assert_eq!(vfs_sd.read_bytes("sprites/hud.txt").unwrap(), b"cs-hud");
        assert_eq!(vfs_sd.read_bytes("gfx/palette.lmp").unwrap(), b"pal");
        assert_eq!(vfs_sd.read_bytes("models/v_ak47.mdl").unwrap(), b"sd-ak");

        let vfs_hd = Vfs::from_layered_memory(
            entries,
            VfsConfig {
                enable_hd_models: true,
                enable_downloads: true,
            },
        );
        assert_eq!(vfs_hd.read_bytes("models/v_ak47.mdl").unwrap(), b"hd-ak");
    }

    #[test]
    fn custom_backend_and_caching_backend_read_lazily_and_cache() {
        let mut files = HashMap::new();
        files.insert("maps/de_dust2.bsp".to_string(), vec![1u8; 8]);
        files.insert("sound/test.wav".to_string(), vec![2u8; 8]);
        let backend = CachingBackend::new(
            CountingBackend {
                files,
                reads: std::sync::atomic::AtomicUsize::new(0),
            },
            10,
        );
        let arc = Arc::new(backend);
        let vfs = Vfs::from_backend(arc.clone());
        assert_eq!(vfs.list_maps(), vec!["de_dust2"]);
        assert_eq!(vfs.read_bytes("MAPS/DE_DUST2.BSP").unwrap().len(), 8);
        assert_eq!(vfs.read_bytes("maps/de_dust2.bsp").unwrap().len(), 8);
        assert_eq!(
            arc.inner().reads.load(std::sync::atomic::Ordering::Relaxed),
            1
        );
        // Second 8-byte entry exceeds the 10-byte cache budget, evicting the first entry.
        assert_eq!(vfs.read_bytes("sound/test.wav").unwrap().len(), 8);
        assert_eq!(arc.cache_len(), 1);
        assert_eq!(arc.cached_bytes(), 8);
    }

    #[test]
    fn gap_158_set_game_dir_switches_the_mounted_game_layers() {
        let root = std::env::temp_dir().join(format!("cs16_vfs_game_{}", std::process::id()));
        for d in ["cstrike", "czero", "valve"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("cstrike/only_cs.txt"), b"cs").unwrap();
        fs::write(root.join("czero/only_cz.txt"), b"cz").unwrap();
        fs::write(root.join("valve/shared.txt"), b"valve").unwrap();
        let mut vfs = Vfs::open(&root, VfsConfig::default()).unwrap();
        assert_eq!(vfs.game_dir(), "cstrike");
        assert!(vfs.exists("only_cs.txt") && !vfs.exists("only_cz.txt"));
        vfs.set_game_dir("czero").unwrap();
        assert_eq!(vfs.game_dir(), "czero");
        assert!(vfs.exists("only_cz.txt") && !vfs.exists("only_cs.txt"));
        assert!(vfs.exists("shared.txt"), "valve stays below the game dir");
        // Names that are not plain existing directories are refused and change nothing.
        for bad in ["", "../x", "nope", "cz/ero"] {
            assert!(vfs.set_game_dir(bad).is_err(), "{bad:?}");
        }
        assert_eq!(vfs.game_dir(), "czero");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn mod_asset_overlay_overrides_cstrike_and_unmounts_cleanly() {
        let mut vfs = Vfs::from_layered_memory(
            [
                ("Half-Life/cstrike/sprites/hud.txt".to_string(), b"base-hud".to_vec()),
            ],
            VfsConfig::default(),
        );
        assert_eq!(vfs.read_bytes("sprites/hud.txt").unwrap(), b"base-hud");

        let count = vfs
            .mount_mod_assets(
                "custom_hud",
                [
                    ("sprites/hud.txt".to_string(), b"mod-hud".to_vec()),
                    ("sprites/mod_badge.txt".to_string(), b"badge".to_vec()),
                ],
            )
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(vfs.read_bytes("sprites/hud.txt").unwrap(), b"mod-hud");
        assert!(vfs.exists("sprites/mod_badge.txt"));

        assert!(vfs.unmount_mod_assets("custom_hud"));
        assert_eq!(vfs.read_bytes("sprites/hud.txt").unwrap(), b"base-hud");
        assert!(!vfs.exists("sprites/mod_badge.txt"));
    }

    #[test]
    fn xdg_discovery_preserves_cs16_gamedir_priority_and_resolves_configs() {
        let env = cs_platform::xdg::PlatformEnv {
            platform: Some(cs_platform::xdg::PlatformKind::Linux),
            home: Some(PathBuf::from("/home/player")),
            xdg_config_home: Some(PathBuf::from("/etc/xdg-custom")),
            xdg_data_home: Some(PathBuf::from("/srv/xdg-data")),
            cs16_gamedir: Some(PathBuf::from("/override/Half-Life")),
            ..Default::default()
        };
        let dirs = candidate_game_dirs_with(&env, &|_| None);
        assert_eq!(dirs.first(), Some(&PathBuf::from("/override/Half-Life")));
        assert!(dirs.contains(&PathBuf::from("/srv/xdg-data/Steam/steamapps/common/Half-Life")));
        assert!(dirs.contains(&PathBuf::from("/srv/xdg-data/cs16-rs/Half-Life")));

        let cfg_paths = candidate_user_config_paths_with(&env, "config.cfg");
        assert_eq!(
            cfg_paths,
            vec![
                PathBuf::from("/etc/xdg-custom/cs16-rs/config.cfg"),
                PathBuf::from("/srv/xdg-data/cs16-rs/config.cfg"),
            ]
        );
        assert!(candidate_user_config_paths_with(&env, "../escape.cfg").is_empty());
    }

    #[test]
    fn gap_169_addons_folder_mounts_the_addon_directories_above_their_game_dirs() {
        let root = std::env::temp_dir().join(format!("cs16_gap169_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (dir, file, body) in [
            ("cstrike", "sound/shared.wav", "stock"),
            ("cstrike_addon", "sound/shared.wav", "addon-shadow"),
            ("cstrike_addon", "sound/extra.wav", "addon-cs"),
            ("valve_addon", "models/vextra.mdl", "addon-valve"),
            ("valve", "models/v.mdl", "valve"),
        ] {
            let path = root.join(dir).join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        let mut vfs = Vfs::open(&root, VfsConfig::default()).unwrap();
        assert!(!vfs.addons_folder());
        assert!(!vfs.exists("sound/extra.wav"));
        vfs.set_addons_folder(true);
        assert_eq!(vfs.read_bytes("sound/extra.wav").unwrap(), b"addon-cs");
        assert_eq!(vfs.read_bytes("models/vextra.mdl").unwrap(), b"addon-valve");
        assert_eq!(vfs.read_bytes("sound/shared.wav").unwrap(), b"addon-shadow");
        vfs.set_addons_folder(false);
        assert!(!vfs.exists("sound/extra.wav"));
        assert_eq!(vfs.read_bytes("sound/shared.wav").unwrap(), b"stock");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gap_128_read_all_layers_returns_lowest_to_highest_on_disk_and_memory() {
        // 1. In-memory layered VFS (wasm32 path): arrival order inverted vs priority.
        let mem = Vfs::from_layered_memory(
            [
                ("cstrike/titles.txt".to_string(), b"cstrike".to_vec()),
                ("valve/titles.txt".to_string(), b"valve".to_vec()),
                ("platform/titles.txt".to_string(), b"platform".to_vec()),
            ],
            VfsConfig::default(),
        );
        assert_eq!(
            mem.read_all_layers("titles.txt"),
            vec![b"platform".to_vec(), b"valve".to_vec(), b"cstrike".to_vec()]
        );
        assert_eq!(mem.read_bytes("titles.txt").unwrap(), b"cstrike");

        // 2. Disk-backed VFS.
        let root = std::env::temp_dir().join(format!("cs16_gap128_{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (dir, body) in [
            ("valve", "valve-layer"),
            ("cstrike", "cstrike-layer"),
            ("cstrike_downloads", "dl-layer"),
        ] {
            let p = root.join(dir).join("sound/materials.txt");
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, body).unwrap();
        }
        let disk = Vfs::open(&root, VfsConfig::default()).unwrap();
        assert_eq!(
            disk.read_all_layers("sound/materials.txt"),
            vec![
                b"valve-layer".to_vec(),
                b"cstrike-layer".to_vec(),
                b"dl-layer".to_vec()
            ]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn gap_129_read_string_lossy_decodes_utf16_le_be_and_utf8_bom() {
        let sample = "Scheme\n\"Title\" \"Counter-Strike\"";
        let mut le = vec![0xFFu8, 0xFEu8];
        let mut be = vec![0xFEu8, 0xFFu8];
        for u in sample.encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
            be.extend_from_slice(&u.to_be_bytes());
        }
        let mut utf8_bom = vec![0xEFu8, 0xBBu8, 0xBFu8];
        utf8_bom.extend_from_slice(sample.as_bytes());
        let vfs = Vfs::from_memory([
            ("resource/le.res".to_string(), le),
            ("resource/be.res".to_string(), be),
            ("resource/u8.res".to_string(), utf8_bom),
        ]);
        assert_eq!(vfs.read_string_lossy("resource/le.res").unwrap(), sample);
        assert_eq!(vfs.read_string_lossy("resource/be.res").unwrap(), sample);
        assert_eq!(vfs.read_string_lossy("resource/u8.res").unwrap(), sample);
    }
}
