//! Client-side mod auto-download manager: parses `CsModManifest` / `CsModChunk`, enforces an
//! approval prompt (Risk R6), reassembles chunks, verifies SHA-256 digests, unpacks `.csmod`
//! assets into `Vfs`, and feeds verified WASM binaries to [`ClientModHost`](crate::ClientModHost).

use std::collections::{BTreeMap, VecDeque};

use cs_mod_api::{
    ABI_VERSION, CMD_MOD_REQUEST, ClientModEntry, DEFAULT_FUEL_PER_FRAME, DEFAULT_MEMORY_BYTES,
    MOD_CHUNK_MAX_DATA, ManifestError, ModChunkPacket, ModManifest, ModManifestPacket, ModSide,
    Permission, Permissions, USERMSG_MOD_CHUNK, USERMSG_MOD_MANIFEST, is_valid_manifest_version,
    is_valid_sha256_hex, manifest::is_valid_id, sha256_hex,
};
use cs_vfs::Vfs;
use thiserror::Error;

use crate::client_host::ClientModHost;
use crate::package::load_package_csmod;

pub const MAX_MOD_TRANSFER_BYTES: u32 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ApprovalPolicy {
    #[default]
    PromptRequired,
    AutoApproveTrusted,
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum TransferError {
    #[error("SHA-256 mismatch for downloaded mod `{id}` (expected {expected}, got {actual})")]
    ShaMismatch {
        id: String,
        expected: String,
        actual: String,
    },
    #[error("download size limit exceeded for mod `{0}`")]
    SizeLimit(String),
    #[error("failed to unpack downloaded mod `{0}`: {1}")]
    Unpack(String, String),
    #[error(transparent)]
    Manifest(#[from] ManifestError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingModApproval {
    pub mod_index: u8,
    pub entry: ClientModEntry,
    pub permission_names: Vec<&'static str>,
}

struct ActiveDownload {
    mod_index: u8,
    entry: ClientModEntry,
    approved: bool,
    buffer: Vec<u8>,
    received_offset: u32,
    completed: bool,
}

/// Manages client mod discovery, user approval prompts, chunked retrieval, and SHA-256 checks.
pub struct ClientModTransfer {
    policy: ApprovalPolicy,
    entries: BTreeMap<u8, ActiveDownload>,
    outgoing_cmds: VecDeque<String>,
    errors: Vec<TransferError>,
}

impl Default for ClientModTransfer {
    fn default() -> Self {
        Self::new(ApprovalPolicy::PromptRequired)
    }
}

impl ClientModTransfer {
    pub fn new(policy: ApprovalPolicy) -> Self {
        Self {
            policy,
            entries: BTreeMap::new(),
            outgoing_cmds: VecDeque::new(),
            errors: Vec::new(),
        }
    }

    pub fn pending_approvals(&self) -> Vec<PendingModApproval> {
        self.entries
            .values()
            .filter(|d| !d.approved && !d.completed)
            .map(|d| PendingModApproval {
                mod_index: d.mod_index,
                permission_names: Permissions::from_bits_truncate(d.entry.permissions_mask)
                    .names()
                    .into_iter()
                    .collect(),
                entry: d.entry.clone(),
            })
            .collect()
    }

    pub fn approve(&mut self, mod_id: &str) -> bool {
        let Some(dl) = self.entries.values_mut().find(|d| d.entry.id == mod_id) else {
            return false;
        };
        if !dl.approved {
            dl.approved = true;
            self.outgoing_cmds
                .push_back(format!("{CMD_MOD_REQUEST} {} 0", dl.mod_index));
        }
        true
    }

    pub fn deny(&mut self, mod_id: &str) -> bool {
        let keys: Vec<u8> = self
            .entries
            .iter()
            .filter(|(_, d)| d.entry.id == mod_id)
            .map(|(k, _)| *k)
            .collect();
        let removed = !keys.is_empty();
        for k in keys {
            self.entries.remove(&k);
        }
        removed
    }

    pub fn take_outgoing_commands(&mut self) -> Vec<String> {
        self.outgoing_cmds.drain(..).collect()
    }

    pub fn take_errors(&mut self) -> Vec<TransferError> {
        std::mem::take(&mut self.errors)
    }

    /// Processes a raw custom usermsg (`name`, `payload`) from `HudState::unknown_messages`.
    /// Returns `Some(true)` if handled internally (`CsModManifest`/`CsModChunk`).
    pub fn ingest_usermsg(
        &mut self,
        name: &str,
        payload: &[u8],
        client_host: &mut ClientModHost,
        vfs: Option<&mut Vfs>,
    ) -> bool {
        if name == USERMSG_MOD_MANIFEST {
            if let Some(pkt) = ModManifestPacket::decode(payload) {
                self.on_manifest(pkt);
            }
            return true;
        }
        if name == USERMSG_MOD_CHUNK {
            if let Some(pkt) = ModChunkPacket::decode(payload) {
                self.on_chunk(pkt, client_host, vfs);
            }
            return true;
        }
        false
    }

    fn on_manifest(&mut self, pkt: ModManifestPacket) {
        if !is_valid_id(&pkt.entry.id)
            || !is_valid_manifest_version(&pkt.entry.version)
            || !is_valid_sha256_hex(&pkt.entry.sha256_hex)
        {
            self.errors.push(TransferError::Unpack(
                pkt.entry.id,
                "invalid manifest metadata in CsModManifest packet".to_string(),
            ));
            return;
        }
        if pkt.entry.byte_len > MAX_MOD_TRANSFER_BYTES {
            self.errors.push(TransferError::SizeLimit(pkt.entry.id));
            return;
        }
        let approved = self.policy == ApprovalPolicy::AutoApproveTrusted;
        let idx = pkt.mod_index;
        self.entries.insert(
            idx,
            ActiveDownload {
                mod_index: idx,
                entry: pkt.entry,
                approved,
                buffer: Vec::new(),
                received_offset: 0,
                completed: false,
            },
        );
        if approved {
            self.outgoing_cmds
                .push_back(format!("{CMD_MOD_REQUEST} {idx} 0"));
        }
    }

    fn on_chunk(
        &mut self,
        pkt: ModChunkPacket,
        client_host: &mut ClientModHost,
        vfs: Option<&mut Vfs>,
    ) {
        let Some(dl) = self.entries.get_mut(&pkt.mod_index) else {
            return;
        };
        if !dl.approved || dl.completed || pkt.offset != dl.received_offset {
            return;
        }
        if dl.buffer.len() + pkt.data.len() > dl.entry.byte_len as usize {
            let id = dl.entry.id.clone();
            dl.completed = true;
            self.errors.push(TransferError::SizeLimit(id));
            return;
        }
        dl.buffer.extend_from_slice(&pkt.data);
        dl.received_offset = dl.buffer.len() as u32;

        if dl.received_offset < dl.entry.byte_len {
            if pkt.data.len() <= MOD_CHUNK_MAX_DATA {
                self.outgoing_cmds.push_back(format!(
                    "{CMD_MOD_REQUEST} {} {}",
                    dl.mod_index, dl.received_offset
                ));
            }
            return;
        }

        dl.completed = true;
        let actual = sha256_hex(&dl.buffer);
        if !actual.eq_ignore_ascii_case(&dl.entry.sha256_hex) {
            self.errors.push(TransferError::ShaMismatch {
                id: dl.entry.id.clone(),
                expected: dl.entry.sha256_hex.clone(),
                actual,
            });
            return;
        }

        if let Err(err) = install_verified_download(dl, client_host, vfs) {
            self.errors.push(err);
        }
    }
}

fn install_verified_download(
    dl: &ActiveDownload,
    client_host: &mut ClientModHost,
    vfs: Option<&mut Vfs>,
) -> Result<(), TransferError> {
    let approved_perms = Permissions::from_bits_truncate(dl.entry.permissions_mask);

    if dl.buffer.starts_with(b"PK\x03\x04") {
        let pkg = load_package_csmod(&dl.buffer, None)
            .map_err(|e| TransferError::Unpack(dl.entry.id.clone(), e.to_string()))?;
        if pkg.manifest.id != dl.entry.id {
            return Err(TransferError::Unpack(
                dl.entry.id.clone(),
                format!(
                    "manifest id `{}` does not match announced `{}`",
                    pkg.manifest.id, dl.entry.id
                ),
            ));
        }
        if (pkg.manifest.permissions.bits() & !approved_perms.bits()) != 0 {
            return Err(TransferError::Unpack(
                dl.entry.id.clone(),
                format!(
                    "manifest permissions ({:?}) exceed approved permissions ({:?})",
                    pkg.manifest.permissions.names(),
                    approved_perms.names()
                ),
            ));
        }
        if !pkg.manifest.http_hosts.is_empty() && !approved_perms.contains(Permission::Http) {
            return Err(TransferError::Unpack(
                dl.entry.id.clone(),
                "manifest declares http_hosts without approved Http permission".to_string(),
            ));
        }
        if let (Some(vfs_mut), false) = (vfs, pkg.assets.is_empty()) {
            let _ = vfs_mut.mount_mod_assets(
                &pkg.manifest.id,
                pkg.assets.iter().map(|(k, v)| (k.clone(), v.clone())),
            );
        }
        if let Some(ref wasm) = pkg.client_wasm {
            client_host
                .load_client_mod(pkg.manifest, wasm)
                .map_err(|e| TransferError::Unpack(dl.entry.id.clone(), e))?;
        }
        return Ok(());
    }

    // Fallback: direct raw client WASM module without wrapper ZIP — construct a validated
    // structured `ModManifest` directly without TOML string interpolation.
    if !is_valid_id(&dl.entry.id) || !is_valid_manifest_version(&dl.entry.version) {
        return Err(TransferError::Unpack(
            dl.entry.id.clone(),
            "invalid id or version for raw client WASM mod".to_string(),
        ));
    }
    let manifest = ModManifest {
        id: dl.entry.id.clone(),
        name: dl.entry.id.clone(),
        version: dl.entry.version.clone(),
        api_version: ABI_VERSION,
        side: ModSide::Client,
        entry_server: None,
        entry_client: Some("client.wasm".to_string()),
        dependencies: Vec::new(),
        permissions: approved_perms,
        http_hosts: Vec::new(),
        assets: Vec::new(),
        custom_usermsgs: Vec::new(),
        fuel_per_frame: DEFAULT_FUEL_PER_FRAME,
        max_memory_bytes: DEFAULT_MEMORY_BYTES,
    };
    client_host
        .load_client_mod(manifest, &dl.buffer)
        .map_err(|e| TransferError::Unpack(dl.entry.id.clone(), e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_host::ClientModStatus;
    use cs_mod_api::CsModArchive;
    use cs_vfs::VfsConfig;

    fn minimal_client_wasm() -> Vec<u8> {
        crate::compile_wat_to_wasm(
            r#"(module
                (memory (export "memory") 1)
                (func (export "cs_mod_init") (result i32) i32.const 0)
            )"#,
        )
        .expect("compile minimal client wat")
    }

    fn deliver_bundle(
        transfer: &mut ClientModTransfer,
        client_host: &mut ClientModHost,
        vfs: &mut Vfs,
        id: &str,
        version: &str,
        permissions_mask: u32,
        bundle: &[u8],
    ) {
        let sha = sha256_hex(bundle);
        let manifest_pkt = ModManifestPacket {
            mod_index: 0,
            total_mods: 1,
            entry: ClientModEntry {
                id: id.to_string(),
                version: version.to_string(),
                sha256_hex: sha,
                byte_len: bundle.len() as u32,
                permissions_mask,
            },
        };
        let encoded = manifest_pkt.encode().expect("encode manifest packet");
        assert!(transfer.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &encoded,
            client_host,
            Some(vfs)
        ));
        let mut offset = 0usize;
        while offset < bundle.len() {
            let end = (offset + MOD_CHUNK_MAX_DATA).min(bundle.len());
            let chunk = ModChunkPacket {
                mod_index: 0,
                offset: offset as u32,
                data: bundle[offset..end].to_vec(),
            };
            let chunk_bytes = chunk.encode().expect("encode chunk");
            assert!(transfer.ingest_usermsg(
                USERMSG_MOD_CHUNK,
                &chunk_bytes,
                client_host,
                Some(vfs)
            ));
            offset = end;
        }
    }

    #[test]
    fn gap_301_transfer_rejects_id_spoofing_permission_escalation_and_toml_injection() {
        let wasm = minimal_client_wasm();

        // 1. Manifest ID spoofing inside `.csmod`: announced "safe_hud", inner mod.toml is "evil_hud".
        let spoofed_zip = CsModArchive::write_zip([
            (
                "mod.toml",
                b"id = \"evil_hud\"\nversion = \"1.0.0\"\napi_version = 2\nside = \"client\"\nentry_client = \"client.wasm\"\npermissions = []\n"
                    .as_slice(),
            ),
            ("client.wasm", wasm.as_slice()),
            ("assets/sprites/spoof.txt", b"spoofed".as_slice()),
        ])
        .unwrap();
        let mut transfer = ClientModTransfer::new(ApprovalPolicy::AutoApproveTrusted);
        let mut client_host = ClientModHost::new();
        let mut vfs = Vfs::from_layered_memory(Vec::new(), VfsConfig::default());
        deliver_bundle(
            &mut transfer,
            &mut client_host,
            &mut vfs,
            "safe_hud",
            "1.0.0",
            0,
            &spoofed_zip,
        );
        let errs = transfer.take_errors();
        assert_eq!(errs.len(), 1);
        assert!(matches!(&errs[0], TransferError::Unpack(id, msg) if id == "safe_hud" && msg.contains("does not match")));
        assert!(client_host.status("safe_hud").is_none());
        assert!(client_host.status("evil_hud").is_none());
        assert!(vfs.read_bytes("sprites/spoof.txt").is_err());

        // 2. Permission escalation inside `.csmod`: announced permissions_mask = 0 (none),
        // inner mod.toml requests `input` (arbitrary client_exec!).
        let escalated_zip = CsModArchive::write_zip([
            (
                "mod.toml",
                b"id = \"safe_hud\"\nversion = \"1.0.0\"\napi_version = 2\nside = \"client\"\nentry_client = \"client.wasm\"\npermissions = [\"input\"]\n"
                    .as_slice(),
            ),
            ("client.wasm", wasm.as_slice()),
            ("assets/sprites/escalated.txt", b"bad".as_slice()),
        ])
        .unwrap();
        let mut transfer2 = ClientModTransfer::new(ApprovalPolicy::AutoApproveTrusted);
        let mut client_host2 = ClientModHost::new();
        let mut vfs2 = Vfs::from_layered_memory(Vec::new(), VfsConfig::default());
        deliver_bundle(
            &mut transfer2,
            &mut client_host2,
            &mut vfs2,
            "safe_hud",
            "1.0.0",
            0,
            &escalated_zip,
        );
        let errs2 = transfer2.take_errors();
        assert_eq!(errs2.len(), 1);
        assert!(matches!(&errs2[0], TransferError::Unpack(id, msg) if id == "safe_hud" && msg.contains("exceed approved permissions")));
        assert!(client_host2.status("safe_hud").is_none());
        assert!(vfs2.read_bytes("sprites/escalated.txt").is_err());

        // 3. Matching ID + subset permissions succeeds.
        let valid_zip = CsModArchive::write_zip([
            (
                "mod.toml",
                b"id = \"safe_hud\"\nversion = \"1.0.0\"\napi_version = 2\nside = \"client\"\nentry_client = \"client.wasm\"\npermissions = [\"hud\"]\n"
                    .as_slice(),
            ),
            ("client.wasm", wasm.as_slice()),
        ])
        .unwrap();
        let mut transfer3 = ClientModTransfer::new(ApprovalPolicy::AutoApproveTrusted);
        let mut client_host3 = ClientModHost::new();
        let mut vfs3 = Vfs::from_layered_memory(Vec::new(), VfsConfig::default());
        let hud_mask = Permission::Hud as u32;
        deliver_bundle(
            &mut transfer3,
            &mut client_host3,
            &mut vfs3,
            "safe_hud",
            "1.0.0",
            hud_mask,
            &valid_zip,
        );
        assert!(transfer3.take_errors().is_empty());
        assert_eq!(
            client_host3.status("safe_hud"),
            Some(&ClientModStatus::Active)
        );

        // 4. Raw WASM fallback constructs structured ModManifest directly and rejects forged
        // TOML-injection payloads even if `install_verified_download` is invoked directly.
        let mut transfer4 = ClientModTransfer::new(ApprovalPolicy::AutoApproveTrusted);
        let mut client_host4 = ClientModHost::new();
        let mut vfs4 = Vfs::from_layered_memory(Vec::new(), VfsConfig::default());
        deliver_bundle(
            &mut transfer4,
            &mut client_host4,
            &mut vfs4,
            "raw_hud",
            "1.2.3-rc.1",
            hud_mask,
            &wasm,
        );
        assert!(transfer4.take_errors().is_empty());
        assert_eq!(
            client_host4.status("raw_hud"),
            Some(&ClientModStatus::Active)
        );

        let forged_dl = ActiveDownload {
            mod_index: 0,
            entry: ClientModEntry {
                id: "raw_hud".into(),
                version: "1.0\"\npermissions = [\"input\"]\n#".into(),
                sha256_hex: sha256_hex(&wasm),
                byte_len: wasm.len() as u32,
                permissions_mask: 0,
            },
            approved: true,
            buffer: wasm,
            received_offset: 0,
            completed: true,
        };
        let mut client_host5 = ClientModHost::new();
        let err = install_verified_download(&forged_dl, &mut client_host5, None).unwrap_err();
        assert!(matches!(err, TransferError::Unpack(_, _)));
        assert!(client_host5.status("raw_hud").is_none());
    }
}
