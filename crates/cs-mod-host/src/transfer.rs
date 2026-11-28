//! Client-side mod auto-download manager: parses `CsModManifest` / `CsModChunk`, enforces an
//! approval prompt (Risk R6), reassembles chunks, verifies SHA-256 digests, unpacks `.csmod`
//! assets into `Vfs`, and feeds verified WASM binaries to [`ClientModHost`](crate::ClientModHost).

use std::collections::{BTreeMap, VecDeque};

use cs_mod_api::{
    ABI_VERSION, CMD_MOD_REQUEST, ClientModEntry, DEFAULT_FUEL_PER_FRAME, DEFAULT_MEMORY_BYTES,
    MOD_CHUNK_MAX_DATA, ManifestError, ModChunkPacket, ModManifest, ModManifestPacket, ModSide,
    Permission, Permissions, USERMSG_MOD_CHUNK, USERMSG_MOD_MANIFEST, is_valid_manifest_version,
    is_valid_sha256_hex, manifest::{is_valid_http_host, is_valid_id}, sha256_hex,
};
use cs_vfs::Vfs;
use thiserror::Error;

use crate::client_host::ClientModHost;
use crate::package::{LoadedPackage, load_package_csmod};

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

/// Validated `http:<host>` allowlist summary for a downloaded `.csmod` package that requested
/// `Permission::Http` and requires explicit user consent before activation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingHttpHostApproval {
    pub mod_index: u8,
    pub mod_id: String,
    pub version: String,
    pub sha256_hex: String,
    pub http_hosts: Vec<String>,
}

struct ActiveDownload {
    mod_index: u8,
    entry: ClientModEntry,
    approved: bool,
    buffer: Vec<u8>,
    received_offset: u32,
    completed: bool,
    approved_http_hosts: Option<Vec<String>>,
    pending_http_pkg: Option<LoadedPackage>,
}

impl ActiveDownload {
    fn release_buffer(&mut self) {
        self.buffer.clear();
        self.buffer.shrink_to_fit();
    }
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

    /// Returns verified `.csmod` packages requesting `Permission::Http` that are waiting for
    /// explicit user approval of their validated `http_hosts` allowlist prior to activation.
    pub fn pending_http_host_approvals(&self) -> Vec<PendingHttpHostApproval> {
        self.entries
            .values()
            .filter_map(|d| {
                let pkg = d.pending_http_pkg.as_ref()?;
                Some(PendingHttpHostApproval {
                    mod_index: d.mod_index,
                    mod_id: d.entry.id.clone(),
                    version: d.entry.version.clone(),
                    sha256_hex: d.entry.sha256_hex.clone(),
                    http_hosts: pkg.manifest.http_hosts.clone(),
                })
            })
            .collect()
    }

    /// Returns the validated `http_hosts` list associated with `mod_id` (either awaiting consent
    /// or already approved), if any.
    pub fn http_hosts_for(&self, mod_id: &str) -> Option<&[String]> {
        let dl = self.entries.values().find(|d| d.entry.id == mod_id)?;
        if let Some(ref pkg) = dl.pending_http_pkg {
            return Some(&pkg.manifest.http_hosts);
        }
        dl.approved_http_hosts.as_deref()
    }

    /// Registers a manifest packet along with a pre-validated `http_hosts` summary surfaced to the
    /// user before download approval.
    pub fn on_manifest_with_http_hosts(
        &mut self,
        pkt: ModManifestPacket,
        http_hosts: Vec<String>,
    ) {
        let mut normalized = Vec::with_capacity(http_hosts.len());
        for raw in http_hosts {
            let host = raw.trim().to_ascii_lowercase();
            if !is_valid_http_host(&host) {
                self.errors.push(TransferError::Unpack(
                    pkt.entry.id,
                    format!("invalid http_host `{raw}` in manifest metadata"),
                ));
                return;
            }
            if !normalized.contains(&host) {
                normalized.push(host);
            }
        }
        let perms = Permissions::from_bits_truncate(pkt.entry.permissions_mask);
        if !normalized.is_empty() && !perms.contains(Permission::Http) {
            self.errors.push(TransferError::Unpack(
                pkt.entry.id,
                "manifest declares http_hosts without Http permission".to_string(),
            ));
            return;
        }
        self.on_manifest_inner(pkt, Some(normalized));
    }

    pub fn approve(&mut self, mod_id: &str) -> bool {
        let Some(dl) = self
            .entries
            .values_mut()
            .find(|d| d.entry.id == mod_id && !d.approved && !d.completed)
        else {
            return false;
        };
        dl.approved = true;
        self.outgoing_cmds
            .push_back(format!("{CMD_MOD_REQUEST} {} 0", dl.mod_index));
        true
    }

    /// Approves a specific pending `(mod_index, mod_id)` entry.
    pub fn approve_index(&mut self, mod_index: u8, mod_id: &str) -> bool {
        let Some(dl) = self
            .entries
            .get_mut(&mod_index)
            .filter(|d| d.entry.id == mod_id && !d.approved && !d.completed)
        else {
            return false;
        };
        dl.approved = true;
        self.outgoing_cmds
            .push_back(format!("{CMD_MOD_REQUEST} {} 0", dl.mod_index));
        true
    }

    pub fn deny(&mut self, mod_id: &str) -> bool {
        let keys: Vec<u8> = self
            .entries
            .iter()
            .filter(|(_, d)| d.entry.id == mod_id && !d.approved && !d.completed)
            .map(|(k, _)| *k)
            .collect();
        let removed = !keys.is_empty();
        for k in keys {
            if let Some(mut dl) = self.entries.remove(&k) {
                dl.release_buffer();
                dl.pending_http_pkg = None;
            }
        }
        removed
    }

    /// Explicitly approves the validated `http_hosts` allowlist for a downloaded `.csmod` package
    /// and completes its asset mount + client WASM activation.
    pub fn approve_http_hosts(
        &mut self,
        mod_id: &str,
        client_host: &mut ClientModHost,
        vfs: Option<&mut Vfs>,
    ) -> Result<bool, TransferError> {
        let Some(dl) = self
            .entries
            .values_mut()
            .find(|d| d.entry.id == mod_id && d.pending_http_pkg.is_some())
        else {
            return Ok(false);
        };
        let Some(pkg) = dl.pending_http_pkg.take() else {
            return Ok(false);
        };
        let hosts = pkg.manifest.http_hosts.clone();
        if let Err(err) = activate_verified_package(&dl.entry.id, pkg, client_host, vfs) {
            self.errors.push(err.clone());
            return Err(err);
        }
        dl.approved_http_hosts = Some(hosts);
        Ok(true)
    }

    /// Denies `Permission::Http` activation for a downloaded `.csmod` package, discarding its
    /// unpacked payload and assets.
    pub fn deny_http_hosts(&mut self, mod_id: &str) -> bool {
        let Some(dl) = self
            .entries
            .values_mut()
            .find(|d| d.entry.id == mod_id && d.pending_http_pkg.is_some())
        else {
            return false;
        };
        dl.pending_http_pkg = None;
        true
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
        self.on_manifest_inner(pkt, None);
    }

    fn on_manifest_inner(
        &mut self,
        pkt: ModManifestPacket,
        approved_http_hosts: Option<Vec<String>>,
    ) {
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
        let idx = pkt.mod_index;
        // Reject duplicate mod IDs across distinct indices so a malicious server cannot shadow an
        // existing approved/pending entry under a second `mod_index`.
        if self
            .entries
            .values()
            .any(|existing| existing.entry.id == pkt.entry.id && existing.mod_index != idx)
        {
            self.errors.push(TransferError::Unpack(
                pkt.entry.id,
                "duplicate mod id in CsModManifest packet".to_string(),
            ));
            return;
        }
        // Refuse to overwrite an already-approved or completed slot at the same `mod_index`.
        if let Some(existing) = self.entries.get(&idx)
            && (existing.approved || existing.completed)
        {
            self.errors.push(TransferError::Unpack(
                pkt.entry.id,
                format!("mod_index {idx} is already approved or completed"),
            ));
            return;
        }
        let approved = self.policy == ApprovalPolicy::AutoApproveTrusted;
        self.entries.insert(
            idx,
            ActiveDownload {
                mod_index: idx,
                entry: pkt.entry,
                approved,
                buffer: Vec::new(),
                received_offset: 0,
                completed: false,
                approved_http_hosts,
                pending_http_pkg: None,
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
        if dl
            .buffer
            .len()
            .checked_add(pkt.data.len())
            .is_none_or(|len| len > dl.entry.byte_len as usize)
        {
            let id = dl.entry.id.clone();
            dl.completed = true;
            dl.release_buffer();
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
        // Release the download buffer immediately on completion/error so completed or invalid
        // transfer payloads do not remain pinned in heap memory.
        let payload = std::mem::take(&mut dl.buffer);
        dl.release_buffer();

        let actual = sha256_hex(&payload);
        if !actual.eq_ignore_ascii_case(&dl.entry.sha256_hex) {
            self.errors.push(TransferError::ShaMismatch {
                id: dl.entry.id.clone(),
                expected: dl.entry.sha256_hex.clone(),
                actual,
            });
            return;
        }

        if let Err(err) = install_verified_download(self.policy, dl, &payload, client_host, vfs) {
            self.errors.push(err);
        }
    }
}

fn activate_verified_package(
    entry_id: &str,
    pkg: LoadedPackage,
    client_host: &mut ClientModHost,
    vfs: Option<&mut Vfs>,
) -> Result<(), TransferError> {
    if let (Some(vfs_mut), false) = (vfs, pkg.assets.is_empty()) {
        let _ = vfs_mut.mount_mod_assets(
            &pkg.manifest.id,
            pkg.assets.iter().map(|(k, v)| (k.clone(), v.clone())),
        );
    }
    if let Some(ref wasm) = pkg.client_wasm {
        client_host
            .load_client_mod(pkg.manifest, wasm)
            .map_err(|e| TransferError::Unpack(entry_id.to_string(), e))?;
    }
    Ok(())
}

fn http_hosts_match_approved(declared: &[String], approved: Option<&[String]>) -> bool {
    let Some(pre) = approved else {
        return false;
    };
    declared
        .iter()
        .all(|host| pre.iter().any(|a| a.eq_ignore_ascii_case(host)))
}

fn install_verified_download(
    policy: ApprovalPolicy,
    dl: &mut ActiveDownload,
    payload: &[u8],
    client_host: &mut ClientModHost,
    vfs: Option<&mut Vfs>,
) -> Result<(), TransferError> {
    let approved_perms = Permissions::from_bits_truncate(dl.entry.permissions_mask);

    if payload.starts_with(b"PK\x03\x04") {
        let pkg = load_package_csmod(payload, None)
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
        for host in &pkg.manifest.http_hosts {
            if !is_valid_http_host(host) {
                return Err(TransferError::Unpack(
                    dl.entry.id.clone(),
                    format!("manifest declares invalid http_host `{host}`"),
                ));
            }
        }
        if !pkg.manifest.http_hosts.is_empty() && !approved_perms.contains(Permission::Http) {
            return Err(TransferError::Unpack(
                dl.entry.id.clone(),
                "manifest declares http_hosts without approved Http permission".to_string(),
            ));
        }
        // Under `PromptRequired`, require explicit visibility/consent for the concrete validated
        // `http_hosts` allowlist before activating any mod with `Permission::Http`.
        if policy == ApprovalPolicy::PromptRequired
            && (pkg.manifest.permissions.contains(Permission::Http)
                || !pkg.manifest.http_hosts.is_empty())
            && !http_hosts_match_approved(
                &pkg.manifest.http_hosts,
                dl.approved_http_hosts.as_deref(),
            )
        {
            dl.pending_http_pkg = Some(pkg);
            return Ok(());
        }
        return activate_verified_package(&dl.entry.id, pkg, client_host, vfs);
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
        .load_client_mod(manifest, payload)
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

        let mut forged_dl = ActiveDownload {
            mod_index: 0,
            entry: ClientModEntry {
                id: "raw_hud".into(),
                version: "1.0\"\npermissions = [\"input\"]\n#".into(),
                sha256_hex: sha256_hex(&wasm),
                byte_len: wasm.len() as u32,
                permissions_mask: 0,
            },
            approved: true,
            buffer: Vec::new(),
            received_offset: 0,
            completed: true,
            approved_http_hosts: None,
            pending_http_pkg: None,
        };
        let mut client_host5 = ClientModHost::new();
        let err = install_verified_download(
            ApprovalPolicy::AutoApproveTrusted,
            &mut forged_dl,
            &wasm,
            &mut client_host5,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, TransferError::Unpack(_, _)));
        assert!(client_host5.status("raw_hud").is_none());
    }

    #[test]
    fn sec_transfer_rejects_duplicate_id_and_targets_pending_only() {
        let mut transfer = ClientModTransfer::new(ApprovalPolicy::PromptRequired);
        let mut host = ClientModHost::new();
        let fake_sha = "a".repeat(64);

        // Register mod_index 0 ("dup_hud")
        let pkt0 = ModManifestPacket {
            mod_index: 0,
            total_mods: 2,
            entry: ClientModEntry {
                id: "dup_hud".into(),
                version: "1.0.0".into(),
                sha256_hex: fake_sha.clone(),
                byte_len: 16,
                permissions_mask: Permission::Hud as u32,
            },
        };
        assert!(transfer.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &pkt0.encode().unwrap(),
            &mut host,
            None
        ));
        assert!(transfer.take_errors().is_empty());

        // Duplicate entry.id on a different mod_index MUST be rejected.
        let pkt1 = ModManifestPacket {
            mod_index: 1,
            total_mods: 2,
            entry: ClientModEntry {
                id: "dup_hud".into(),
                version: "2.0.0".into(),
                sha256_hex: "b".repeat(64),
                byte_len: 16,
                permissions_mask: Permission::Input as u32,
            },
        };
        assert!(transfer.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &pkt1.encode().unwrap(),
            &mut host,
            None
        ));
        let errs = transfer.take_errors();
        assert_eq!(errs.len(), 1);
        assert!(matches!(&errs[0], TransferError::Unpack(id, msg) if id == "dup_hud" && msg.contains("duplicate")));

        // Approve pending entry 0 -> second approve or deny MUST return false (only pending targeted).
        assert!(transfer.approve("dup_hud"));
        assert!(!transfer.approve("dup_hud"));
        assert!(!transfer.deny("dup_hud"));
        assert!(transfer.entries.contains_key(&0));

        // Overwriting an already-approved mod_index MUST be rejected.
        let pkt_overwrite = ModManifestPacket {
            mod_index: 0,
            total_mods: 1,
            entry: ClientModEntry {
                id: "other_hud".into(),
                version: "1.0.0".into(),
                sha256_hex: "c".repeat(64),
                byte_len: 16,
                permissions_mask: 0,
            },
        };
        assert!(transfer.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &pkt_overwrite.encode().unwrap(),
            &mut host,
            None
        ));
        assert_eq!(transfer.take_errors().len(), 1);
        assert_eq!(transfer.entries[&0].entry.id, "dup_hud");
    }

    #[test]
    fn sec_transfer_frees_buffer_on_complete_sha_mismatch_and_error() {
        let wasm = crate::compile_wat_to_wasm(
            r#"(module (func (export "cs_mod_init") (result i32) (i32.const 0)))"#,
        )
        .unwrap();

        // 1. Successful completion frees dl.buffer immediately.
        let mut transfer = ClientModTransfer::new(ApprovalPolicy::AutoApproveTrusted);
        let mut host = ClientModHost::new();
        let pkt = ModManifestPacket {
            mod_index: 0,
            total_mods: 1,
            entry: ClientModEntry {
                id: "mem_ok".into(),
                version: "1.0.0".into(),
                sha256_hex: sha256_hex(&wasm),
                byte_len: wasm.len() as u32,
                permissions_mask: Permission::Hud as u32,
            },
        };
        transfer.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &pkt.encode().unwrap(),
            &mut host,
            None,
        );
        let chunk = ModChunkPacket {
            mod_index: 0,
            offset: 0,
            data: wasm.clone(),
        };
        transfer.ingest_usermsg(
            USERMSG_MOD_CHUNK,
            &chunk.encode().unwrap(),
            &mut host,
            None,
        );
        assert!(transfer.take_errors().is_empty());
        assert_eq!(transfer.entries[&0].buffer.len(), 0);
        assert_eq!(transfer.entries[&0].buffer.capacity(), 0);

        // 2. SHA-256 mismatch frees dl.buffer immediately.
        let mut transfer_bad = ClientModTransfer::new(ApprovalPolicy::AutoApproveTrusted);
        let mut host_bad = ClientModHost::new();
        let pkt_bad = ModManifestPacket {
            mod_index: 0,
            total_mods: 1,
            entry: ClientModEntry {
                id: "mem_sha".into(),
                version: "1.0.0".into(),
                sha256_hex: "0".repeat(64),
                byte_len: wasm.len() as u32,
                permissions_mask: Permission::Hud as u32,
            },
        };
        transfer_bad.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &pkt_bad.encode().unwrap(),
            &mut host_bad,
            None,
        );
        transfer_bad.ingest_usermsg(
            USERMSG_MOD_CHUNK,
            &chunk.encode().unwrap(),
            &mut host_bad,
            None,
        );
        assert!(matches!(
            transfer_bad.take_errors().as_slice(),
            [TransferError::ShaMismatch { .. }]
        ));
        assert_eq!(transfer_bad.entries[&0].buffer.len(), 0);
        assert_eq!(transfer_bad.entries[&0].buffer.capacity(), 0);

        // 3. Size-limit overflow frees dl.buffer immediately.
        let mut transfer_ovr = ClientModTransfer::new(ApprovalPolicy::AutoApproveTrusted);
        let mut host_ovr = ClientModHost::new();
        let pkt_ovr = ModManifestPacket {
            mod_index: 0,
            total_mods: 1,
            entry: ClientModEntry {
                id: "mem_ovr".into(),
                version: "1.0.0".into(),
                sha256_hex: "0".repeat(64),
                byte_len: 4,
                permissions_mask: Permission::Hud as u32,
            },
        };
        transfer_ovr.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &pkt_ovr.encode().unwrap(),
            &mut host_ovr,
            None,
        );
        transfer_ovr.ingest_usermsg(
            USERMSG_MOD_CHUNK,
            &chunk.encode().unwrap(),
            &mut host_ovr,
            None,
        );
        assert!(matches!(
            transfer_ovr.take_errors().as_slice(),
            [TransferError::SizeLimit(_)]
        ));
        assert_eq!(transfer_ovr.entries[&0].buffer.len(), 0);
        assert_eq!(transfer_ovr.entries[&0].buffer.capacity(), 0);
    }

    #[test]
    fn sec_transfer_requires_validated_http_hosts_approval_before_activation() {
        let wasm = crate::compile_wat_to_wasm(
            r#"(module (func (export "cs_mod_init") (result i32) (i32.const 0)))"#,
        )
        .unwrap();
        let zip = CsModArchive::write_zip([
            (
                "mod.toml",
                b"id = \"web_hud\"\nversion = \"1.0.0\"\napi_version = 2\nside = \"client\"\nentry_client = \"client.wasm\"\npermissions = [\"hud\", \"http:api.example.com\"]\nassets = [\"sprites/web.txt\"]\n"
                    .as_slice(),
            ),
            ("client.wasm", wasm.as_slice()),
            ("assets/sprites/web.txt", b"ok".as_slice()),
        ])
        .unwrap();

        let mut transfer = ClientModTransfer::new(ApprovalPolicy::PromptRequired);
        let mut host = ClientModHost::new();
        let mut vfs = Vfs::from_layered_memory(Vec::new(), VfsConfig::default());
        let mask = (Permission::Hud as u32) | (Permission::Http as u32);

        let pkt = ModManifestPacket {
            mod_index: 0,
            total_mods: 1,
            entry: ClientModEntry {
                id: "web_hud".into(),
                version: "1.0.0".into(),
                sha256_hex: sha256_hex(&zip),
                byte_len: zip.len() as u32,
                permissions_mask: mask,
            },
        };
        transfer.ingest_usermsg(
            USERMSG_MOD_MANIFEST,
            &pkt.encode().unwrap(),
            &mut host,
            Some(&mut vfs),
        );
        assert!(transfer.approve("web_hud"));
        let _ = transfer.take_outgoing_commands();

        let mut off = 0usize;
        while off < zip.len() {
            let end = (off + MOD_CHUNK_MAX_DATA).min(zip.len());
            let chunk = ModChunkPacket {
                mod_index: 0,
                offset: off as u32,
                data: zip[off..end].to_vec(),
            };
            transfer.ingest_usermsg(
                USERMSG_MOD_CHUNK,
                &chunk.encode().unwrap(),
                &mut host,
                Some(&mut vfs),
            );
            off = end;
        }
        assert!(transfer.take_errors().is_empty());
        // Download buffer is released AND mod is NOT activated yet because user has not seen/approved
        // the concrete `http_hosts` list!
        assert_eq!(transfer.entries[&0].buffer.capacity(), 0);
        assert!(host.status("web_hud").is_none());
        assert!(vfs.read_bytes("sprites/web.txt").is_err());

        let pending_http = transfer.pending_http_host_approvals();
        assert_eq!(pending_http.len(), 1);
        assert_eq!(pending_http[0].mod_id, "web_hud");
        assert_eq!(pending_http[0].http_hosts, vec!["api.example.com".to_string()]);
        assert_eq!(
            transfer.http_hosts_for("web_hud"),
            Some(["api.example.com".to_string()].as_slice())
        );

        // Explicit approval activates the client mod and mounts its VFS assets.
        assert!(
            transfer
                .approve_http_hosts("web_hud", &mut host, Some(&mut vfs))
                .unwrap()
        );
        assert!(transfer.pending_http_host_approvals().is_empty());
        assert_eq!(host.status("web_hud"), Some(&ClientModStatus::Active));
        assert_eq!(vfs.read_bytes("sprites/web.txt").unwrap(), b"ok");
    }
}
