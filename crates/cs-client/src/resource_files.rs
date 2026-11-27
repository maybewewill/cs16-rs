//! The client's view of its game files for the resource list (`ResourceFiles`), over the shared
//! [`Vfs`], used by the native shell (`session.rs`) and `cs-web` alike.
//!
//! What the server sends (`dlfile`, HTTP FastDL) is stored through [`Vfs::store_download`]:
//! a layer every clone of the `Vfs` shares, so the renderer and the audio loader see a
//! download as soon as the network code has stored it.

use cs_clientcore::ResourceFiles;
use cs_vfs::Vfs;

/// [`ResourceFiles`] backed by a [`Vfs`] (clones of one `Vfs` share its download layer).
pub struct VfsResourceFiles(Vfs);

impl VfsResourceFiles {
    pub fn new(vfs: Vfs) -> Self {
        Self(vfs)
    }
}

impl ResourceFiles for VfsResourceFiles {
    fn exists(&self, path: &str) -> bool {
        self.0.exists(path)
    }

    fn md5(&self, path: &str) -> Option<[u8; 16]> {
        self.0
            .read_bytes(path)
            .ok()
            .map(|b| cs_proto48::crypto::md5_digest(&b))
    }

    fn studio_bounds(&self, path: &str) -> Option<([f32; 3], [f32; 3])> {
        self.0
            .read_bytes(path)
            .ok()
            .and_then(|b| cs_assets::mdl::studio_bounds(&b))
    }

    /// Into the `cstrike_downloads` directory of a disk-backed `Vfs`, or memory for the browser;
    /// never over a file that exists in any layer ([`Vfs::store_download`]).
    fn store(&mut self, path: &str, data: &[u8]) -> bool {
        self.0.store_download(path, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!(
            "cs16-gap243-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("cstrike/models")).unwrap();
        std::fs::create_dir_all(root.join("valve")).unwrap();
        std::fs::write(root.join("cstrike/models/own.mdl"), b"GAME-FILE").unwrap();
        root
    }

    #[test]
    fn gap_243_a_stored_download_is_seen_by_every_clone_and_kept_on_disk() {
        let root = temp_root("shared");
        let vfs = Vfs::open(&root, cs_vfs::VfsConfig::default()).unwrap();
        let renderer_copy = vfs.clone();
        let mut files = VfsResourceFiles::new(vfs);

        assert!(!files.exists("sound/fastdl/boom.wav"));
        assert!(files.store("sound/fastdl/boom.wav", b"RIFFdata"));

        // The clone made BEFORE the store reads it (the renderer / audio loader case).
        assert!(renderer_copy.exists("sound/fastdl/boom.wav"));
        assert_eq!(
            renderer_copy.read_bytes(r"Sound\FastDL\BOOM.wav").unwrap(),
            b"RIFFdata"
        );
        assert!(
            renderer_copy
                .list_dir("sound/fastdl", Some("wav"))
                .contains(&"boom.wav".to_string())
        );
        assert_eq!(
            files.md5("sound/fastdl/boom.wav"),
            Some(cs_proto48::crypto::md5_digest(b"RIFFdata"))
        );
        // It is in the downloads directory, not in the game directory proper.
        assert_eq!(
            std::fs::read(root.join("cstrike_downloads/sound/fastdl/boom.wav")).unwrap(),
            b"RIFFdata"
        );
        assert!(!root.join("cstrike/sound").exists());
        // A fresh Vfs of the same root finds it through the on-disk layer.
        let reopened = Vfs::open(&root, cs_vfs::VfsConfig::default()).unwrap();
        assert!(reopened.exists("sound/fastdl/boom.wav"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gap_243_a_download_never_replaces_or_shadows_a_game_file() {
        let root = temp_root("nooverwrite");
        let vfs = Vfs::open(&root, cs_vfs::VfsConfig::default()).unwrap();
        let mut files = VfsResourceFiles::new(vfs.clone());
        // Same file, other case and separators: refused, original intact.
        assert!(!files.store(r"Models\OWN.MDL", b"EVIL"));
        assert!(!files.store("models/own.mdl", b"EVIL"));
        assert_eq!(vfs.read_bytes("models/own.mdl").unwrap(), b"GAME-FILE");
        assert!(!root.join("cstrike_downloads/models/own.mdl").exists());
        // Stored once; the second copy of the same name is refused (no overwrite).
        assert!(files.store("models/new.mdl", b"ONE"));
        assert!(!files.store("models/new.mdl", b"TWO"));
        assert_eq!(vfs.read_bytes("models/new.mdl").unwrap(), b"ONE");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gap_243_unsafe_names_empty_and_oversized_files_are_not_stored() {
        let root = temp_root("unsafe");
        let vfs = Vfs::open(&root, cs_vfs::VfsConfig::default()).unwrap();
        let mut files = VfsResourceFiles::new(vfs.clone());
        for bad in [
            "../escape.txt",
            "models/../../escape.txt",
            "C:/Windows/x.dll",
            "models/a:stream",
            "PROGRA~1/x.mdl",
            "cstrike/~1.mdl",
            "models/con.mdl",
            "models/trailing.",
            "models/space /x.mdl",
            "models//x.mdl",
            "",
            "/",
        ] {
            assert!(!files.store(bad, b"data"), "{bad:?} must be refused");
        }
        assert!(!files.store("models/empty.mdl", b""));
        assert!(!files.store(
            "models/huge.bin",
            &vec![0u8; cs_vfs::MAX_DOWNLOAD_FILE_BYTES + 1]
        ));
        assert!(!root.parent().unwrap().join("escape.txt").exists());
        let written = std::fs::read_dir(root.join("cstrike_downloads"))
            .map(|d| d.flatten().count())
            .unwrap_or(0);
        assert_eq!(written, 0, "nothing was written");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn gap_243_an_in_memory_vfs_keeps_downloads_in_memory_shared_by_clones() {
        let vfs = Vfs::from_memory([("models/base.mdl".to_string(), b"BASE".to_vec())]);
        let other = vfs.clone();
        let mut files = VfsResourceFiles::new(vfs);
        assert!(files.store("sound/web.wav", b"WAV"));
        assert!(!files.store("models/base.mdl", b"EVIL"));
        assert_eq!(other.read_bytes("sound/web.wav").unwrap(), b"WAV");
        assert_eq!(other.read_bytes("models/base.mdl").unwrap(), b"BASE");
        // Nothing touched the disk: a memory Vfs has no root to write under.
        assert!(!std::path::Path::new("sound/web.wav").exists());
    }
}
