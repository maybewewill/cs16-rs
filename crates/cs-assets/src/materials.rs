//! Parser for GoldSrc `sound/materials.txt` mapping texture prefixes to footstep & wallbang materials.

use std::collections::HashMap;

use cs_vfs::Vfs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SurfaceMaterial {
    #[default]
    Concrete,
    Metal,
    Dirt,
    Vent,
    Grate,
    Tile,
    Slosh,
    Wood,
    Computer,
    Glass,
    Snow,
    Grass,
    Flesh,
}

impl SurfaceMaterial {
    pub fn from_code(code: char) -> Self {
        match code.to_ascii_uppercase() {
            'M' => Self::Metal,
            'D' => Self::Dirt,
            'V' => Self::Vent,
            'G' => Self::Grate,
            'T' => Self::Tile,
            'S' => Self::Slosh,
            'W' => Self::Wood,
            'P' => Self::Computer,
            'Y' => Self::Glass,
            'N' => Self::Snow,
            'X' => Self::Grass,
            'F' => Self::Flesh,
            _ => Self::Concrete,
        }
    }

    /// Wall-penetration resistance (lower = easier wallbangs, matching ReGameDLL_CS concepts).
    pub fn penetration_modifier(self) -> f32 {
        match self {
            Self::Wood | Self::Glass | Self::Vent => 0.85,
            Self::Flesh => 0.75,
            Self::Grate | Self::Dirt | Self::Grass | Self::Snow => 0.72,
            Self::Concrete | Self::Tile | Self::Computer => 0.55,
            Self::Metal => 0.42,
            Self::Slosh => 0.90,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct MaterialTable {
    entries: HashMap<String, SurfaceMaterial>,
}

impl MaterialTable {
    pub fn load(vfs: &Vfs) -> Self {
        let mut table = Self::default();
        // Layer lowest-priority defaults (`valve/`) first, then `cstrike/` and higher overlays.
        for bytes in vfs.read_all_layers("sound/materials.txt") {
            let text = String::from_utf8_lossy(&bytes);
            table.parse_into(&text);
        }
        table
    }

    pub fn parse_into(&mut self, text: &str) {
        for raw in text.lines() {
            let line = raw.split("//").next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let mut parts = line.split_whitespace();
            let Some(code_str) = parts.next() else {
                continue;
            };
            let Some(tex_name) = parts.next() else {
                continue;
            };
            if let Some(ch) = code_str.chars().next() {
                let key = normalize_mat_key(tex_name);
                self.entries.insert(key, SurfaceMaterial::from_code(ch));
            }
        }
    }

    pub fn lookup(&self, texture_name: &str) -> SurfaceMaterial {
        let key = normalize_mat_key(texture_name);
        if let Some(&mat) = self.entries.get(&key) {
            return mat;
        }
        // GoldSrc heuristic fallback for untagged textures
        let lower = texture_name.to_ascii_lowercase();
        if lower.contains("sand")
            || lower.contains("dirt")
            || lower.contains("ground")
            || lower.contains("gravel")
        {
            SurfaceMaterial::Dirt
        } else if lower.contains("crate")
            || lower.contains("wood")
            || lower.contains("door")
            || lower.contains("plank")
        {
            SurfaceMaterial::Wood
        } else if lower.contains("metal")
            || lower.contains("steel")
            || lower.contains("iron")
            || lower.contains("duct")
        {
            SurfaceMaterial::Metal
        } else if lower.contains("grate") || lower.starts_with('{') {
            SurfaceMaterial::Grate
        } else if lower.contains("tile") || lower.contains("marble") {
            SurfaceMaterial::Tile
        } else if lower.starts_with('!') || lower.starts_with('*') || lower.contains("water") {
            SurfaceMaterial::Slosh
        } else {
            SurfaceMaterial::Concrete
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// GoldSrc `CBTEXTURENAMEMAX` (`17` bytes including NUL terminator => up to 16 texture name chars).
pub const CBTEXTURENAMEMAX: usize = 17;
pub const MAX_MATERIAL_TEXTURE_CHARS: usize = CBTEXTURENAMEMAX - 1;

fn normalize_mat_key(name: &str) -> String {
    // Strip GoldSrc special prefixes like `+0`, `-0`, `{`, `!` and truncate to 16 chars
    // (`CBTEXTURENAMEMAX = 17` -> 16 chars, matching GoldSrc `PM_FindTextureType`).
    let mut s = name.trim();
    if let Some(rest) = s.strip_prefix(['{', '!', '~', ' ']) {
        s = rest;
    }
    if (s.starts_with('+') || s.starts_with('-')) && s.len() >= 2 {
        s = &s[2..];
    }
    s.chars()
        .take(MAX_MATERIAL_TEXTURE_CHARS)
        .collect::<String>()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn material_keys_preserve_16_chars_cbtexturenamemax() {
        let mut table = MaterialTable::default();
        table.parse_into(
            "
            M pl_out_shell_dr1
            W pl_out_shell_dr2
            T CRETE2_FLR03A
            G FIFT_BLOODFLRA
            ",
        );
        // Must distinguish names sharing the first 12 characters (`pl_out_shell`).
        assert_eq!(table.lookup("pl_out_shell_dr1"), SurfaceMaterial::Metal);
        assert_eq!(table.lookup("pl_out_shell_dr2"), SurfaceMaterial::Wood);
        // 17th character is truncated to match `CBTEXTURENAMEMAX = 17` (16 chars + NUL).
        assert_eq!(
            table.lookup("pl_out_shell_dr1EXTRA"),
            SurfaceMaterial::Metal
        );
        assert_eq!(table.lookup("CRETE2_FLR03A"), SurfaceMaterial::Tile);
        assert_eq!(table.lookup("FIFT_BLOODFLRA"), SurfaceMaterial::Grate);
        assert_eq!(table.lookup("+0pl_out_shell_dr2"), SurfaceMaterial::Wood);
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn steam_materials_txt_matches_16_char_entries() {
        let root = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
        if !root.join("cstrike").is_dir() {
            return;
        }
        let Ok(vfs) = Vfs::discover(Some(root), cs_vfs::VfsConfig::default()) else {
            return;
        };
        let table = MaterialTable::load(&vfs);
        assert!(table.len() > 200, "expected retail materials.txt entries");
        // Verify entries > 12 characters long are stored with full 16-char keys.
        assert!(
            table.entries.keys().any(|k| k.len() > 12 && k.len() <= 16),
            "expected >12-char keys up to 16 chars in retail materials.txt"
        );
        assert!(
            table
                .entries
                .keys()
                .all(|k| k.len() <= MAX_MATERIAL_TEXTURE_CHARS),
            "all material keys must be <= 16 chars"
        );
    }

    #[test]
    fn gap_128_material_table_layers_valve_and_cstrike_and_supports_flesh_code() {
        assert_eq!(SurfaceMaterial::from_code('F'), SurfaceMaterial::Flesh);
        assert_eq!(SurfaceMaterial::from_code('f'), SurfaceMaterial::Flesh);
        // Layered in-memory VFS (works on wasm32 too): valve defaults preserved, cstrike overrides.
        let vfs = Vfs::from_layered_memory(
            [
                (
                    "cstrike/sound/materials.txt".to_string(),
                    b"W SHARED_TEX\nF FLESH_WALL\n".to_vec(),
                ),
                (
                    "valve/sound/materials.txt".to_string(),
                    b"M SHARED_TEX\nG VALVE_ONLY_GRATE\n".to_vec(),
                ),
            ],
            cs_vfs::VfsConfig::default(),
        );
        let table = MaterialTable::load(&vfs);
        assert_eq!(table.lookup("VALVE_ONLY_GRATE"), SurfaceMaterial::Grate);
        assert_eq!(table.lookup("SHARED_TEX"), SurfaceMaterial::Wood);
        assert_eq!(table.lookup("FLESH_WALL"), SurfaceMaterial::Flesh);
    }
}
