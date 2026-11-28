//! GoldSrc BSP v30 parser, WAD texture resolver, PVS decompressor, and lightmap atlas builder.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use cs_vfs::Vfs;
use glam::Vec3;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, warn};

use crate::gamma::{GammaTables, build_lightmap_pixel, lightstyle_f32_to_scale};
use crate::wad::{DecodedTexture, WadArchive, decode_miptex, fallback_checkerboard, read_cstr};

pub const BSP_VERSION_GOLDSRC: i32 = 30;
pub const LUMP_COUNT: usize = 15;

pub const LUMP_ENTITIES: usize = 0;
pub const LUMP_PLANES: usize = 1;
pub const LUMP_TEXTURES: usize = 2;
pub const LUMP_VERTEXES: usize = 3;
pub const LUMP_VISIBILITY: usize = 4;
pub const LUMP_NODES: usize = 5;
pub const LUMP_TEXINFO: usize = 6;
pub const LUMP_FACES: usize = 7;
pub const LUMP_LIGHTING: usize = 8;
pub const LUMP_CLIPNODES: usize = 9;
pub const LUMP_LEAFS: usize = 10;
pub const LUMP_MARKSURFACES: usize = 11;
pub const LUMP_EDGES: usize = 12;
pub const LUMP_SURFEDGES: usize = 13;
pub const LUMP_MODELS: usize = 14;

pub const LIGHTMAP_ATLAS_SIZE: u32 = 2048;

#[derive(Debug, Error)]
pub enum BspError {
    #[error("unsupported BSP version {0} (expected GoldSrc version 30)")]
    UnsupportedVersion(i32),
    #[error("truncated BSP data: {0}")]
    Truncated(&'static str),
    #[error("invalid lump {lump} bounds (offset={offset}, len={len}, file_len={file_len})")]
    InvalidLump {
        lump: usize,
        offset: usize,
        len: usize,
        file_len: usize,
    },
    #[error("VFS error: {0}")]
    Vfs(#[from] cs_vfs::VfsError),
}

#[derive(Debug, Clone, Copy)]
pub struct Plane {
    pub normal: Vec3,
    pub dist: f32,
    pub plane_type: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct Node {
    pub plane: u32,
    pub children: [i16; 2],
    pub mins: [i16; 3],
    pub maxs: [i16; 3],
    pub first_face: u16,
    pub num_faces: u16,
}

#[derive(Debug, Clone, Copy)]
pub struct ClipNode {
    pub plane: i32,
    pub children: [i16; 2],
}

#[derive(Debug, Clone, Copy)]
pub struct Leaf {
    pub contents: i32,
    pub vis_offset: i32,
    pub mins: [i16; 3],
    pub maxs: [i16; 3],
    pub first_mark_surface: u16,
    pub num_mark_surfaces: u16,
    pub ambient_levels: [u8; 4],
}

#[derive(Debug, Clone, Copy)]
pub struct TexInfo {
    pub s_vec: Vec3,
    pub s_shift: f32,
    pub t_vec: Vec3,
    pub t_shift: f32,
    pub miptex: i32,
    pub flags: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct Face {
    pub plane: u16,
    pub plane_side: u16,
    pub first_edge: i32,
    pub num_edges: u16,
    pub texinfo: u16,
    pub styles: [u8; 4],
    pub lightmap_offset: i32,
}

#[derive(Debug, Clone, Copy)]
pub struct BspModel {
    pub mins: Vec3,
    pub maxs: Vec3,
    pub origin: Vec3,
    pub head_nodes: [i32; 4],
    pub vis_leafs: i32,
    pub first_face: i32,
    pub num_faces: i32,
}

/// One entry of the entity lump: its `"key" "value"` pairs in file order, duplicates included
/// (`game_player_equip` repeats `weapon_*` keys; the engine hands every pair to the game, in
/// order, and a later pair for a variable overrides an earlier one).
#[derive(Debug, Clone, Default)]
pub struct Entity {
    pub properties: Vec<(String, String)>,
}

impl Entity {
    /// An entry made of `pairs`, in the order given.
    pub fn from_pairs<K: Into<String>, V: Into<String>>(
        pairs: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self {
            properties: pairs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect(),
        }
    }

    pub fn classname(&self) -> &str {
        self.get("classname").unwrap_or("")
    }

    /// The value of `key`; the last pair wins when it appears more than once.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.properties
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Every value of `key`, in file order.
    pub fn get_all<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.properties
            .iter()
            .filter(move |(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Sets `key` to `value`: the last existing pair is replaced, or a pair is appended.
    pub fn set(&mut self, key: &str, value: impl Into<String>) {
        let value = value.into();
        match self.properties.iter_mut().rev().find(|(k, _)| k == key) {
            Some(pair) => pair.1 = value,
            None => self.properties.push((key.to_string(), value)),
        }
    }

    pub fn get_vec3(&self, key: &str) -> Option<Vec3> {
        let s = self.get(key)?;
        let mut parts = s.split_whitespace();
        let x: f32 = parts.next()?.parse().ok()?;
        let y: f32 = parts.next()?.parse().ok()?;
        let z: f32 = parts.next()?.parse().ok()?;
        Some(Vec3::new(x, y, z))
    }

    pub fn get_f32(&self, key: &str) -> Option<f32> {
        self.get(key)?.trim().parse().ok()
    }

    pub fn get_i32(&self, key: &str) -> Option<i32> {
        self.get(key)?.trim().parse().ok()
    }
}

#[derive(Debug, Clone)]
pub struct SpawnPoint {
    pub position: Vec3,
    pub yaw_deg: f32,
    pub team: SpawnTeam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpawnTeam {
    CounterTerrorist,
    Terrorist,
}

/// GoldSrc entity render mode (`rendermode` keyvalue).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderMode {
    Normal,
    AlphaTest,
    Transparent,
    Additive,
}

/// Surface flags bitmask shared with `bsp.wgsl`.
pub const SURF_FLAG_ALPHATEST: u32 = 1 << 0;
pub const SURF_FLAG_WATER: u32 = 1 << 1;
pub const SURF_FLAG_NO_LIGHTMAP: u32 = 1 << 2;
pub const SURF_FLAG_SCROLL: u32 = 1 << 3;

#[derive(Debug, Clone, Copy)]
pub struct BspVertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub uv: [f32; 2],
    pub lm_uv: [f32; 2],
    pub alpha: f32,
    pub flags: u32,
}

/// Contiguous indexed triangle batch sharing one texture, render mode, and optional dynamic brush model (`0` = static world).
#[derive(Debug, Clone)]
pub struct RenderBatch {
    pub texture_index: usize,
    pub render_mode: RenderMode,
    pub model_index: usize,
    pub first_index: u32,
    pub index_count: u32,
}

#[derive(Debug, Clone)]
pub struct LightmapAtlas {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub packed_faces: usize,
}

/// Packed atlas placement and lightstyle metadata for a single BSP face.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaceLightmapInfo {
    pub face_index: usize,
    pub atlas_x: u32,
    pub atlas_y: u32,
    pub width: u32,
    pub height: u32,
    pub styles: [u8; 4],
    pub num_styles: u8,
    pub lightmap_offset: usize,
}

/// Dynamic point light passed to CPU `R_AddDynamicLights` (`ref/gl/gl_rsurf.c:569-663`,
/// read 2026-11-24).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BspDlight {
    pub origin: Vec3,
    pub radius: f32,
    pub minlight: f32,
    pub color: [u8; 3],
}

/// Face lightmap metadata plus surface plane, 3D AABB, and lightmap-basis projection needed for
/// CPU `R_AddDynamicLights` (`ref/gl/gl_rsurf.c:569-663`, read 2026-11-24).
#[derive(Debug, Clone, Copy)]
pub struct FaceDlightInfo {
    pub rect: FaceLightmapInfo,
    pub model_origin: Vec3,
    pub plane_normal: Vec3,
    pub plane_dist: f32,
    pub s_vec: Vec3,
    pub s_shift: f32,
    pub t_vec: Vec3,
    pub t_shift: f32,
    pub lm_min_s: f32,
    pub lm_min_t: f32,
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
}

impl LightmapAtlas {
    /// Recomputes atlas pixels for every face whose active lightstyle multipliers changed between
    /// `prev_values` and `style_values`, using GoldSrc `R_BuildLightMap` (`ref/gl/gl_rsurf.c:725-822`,
    /// read 2026-11-24). Returns dirty `(x, y, width, height)` rectangles (including the 1-pixel
    /// clamp border) for partial GPU `write_texture` uploads.
    pub fn rebuild_for_styles(
        &mut self,
        lighting: &[u8],
        rects: &[FaceLightmapInfo],
        style_values: &[f32; 64],
        prev_values: &[f32; 64],
    ) -> Vec<(u32, u32, u32, u32)> {
        let tables = GammaTables::default();
        self.rebuild_for_styles_goldsrc(
            lighting,
            rects,
            style_values,
            prev_values,
            &tables,
            false,
            false,
        )
    }

    /// Recomputes dirty lightmap atlas faces using GoldSrc `R_BuildLightMap` and caller-supplied
    /// [`GammaTables`] / `gl_overbright`.
    #[allow(clippy::too_many_arguments)]
    pub fn rebuild_for_styles_goldsrc(
        &mut self,
        lighting: &[u8],
        rects: &[FaceLightmapInfo],
        style_values: &[f32; 64],
        prev_values: &[f32; 64],
        tables: &GammaTables,
        gl_overbright: bool,
        force_all: bool,
    ) -> Vec<(u32, u32, u32, u32)> {
        let lightscale = tables.lightscale(gl_overbright);
        let mut dirty = Vec::new();
        for r in rects {
            let ns = usize::from(r.num_styles.min(4));
            let changed = force_all
                || r.styles[..ns].iter().any(|&s| {
                    let idx = usize::from(s);
                    idx < 64 && (style_values[idx] - prev_values[idx]).abs() > 1e-4
                });
            if !changed || r.width == 0 || r.height == 0 {
                continue;
            }
            let page_bytes = (r.width as usize) * (r.height as usize) * 3;
            let smax = r.width as usize;
            let tmax = r.height as usize;
            let size = smax * tmax;
            let mut blocklights = vec![0u32; size * 3];
            for page in 0..ns {
                let style_id = usize::from(r.styles[page]);
                let scale =
                    lightstyle_f32_to_scale(style_values.get(style_id).copied().unwrap_or(1.0));
                let base = r.lightmap_offset + page * page_bytes;
                for i in 0..size {
                    let src = base + i * 3;
                    if src + 2 >= lighting.len() {
                        break;
                    }
                    blocklights[i * 3] += u32::from(lighting[src]) * scale;
                    blocklights[i * 3 + 1] += u32::from(lighting[src + 1]) * scale;
                    blocklights[i * 3 + 2] += u32::from(lighting[src + 2]) * scale;
                }
            }
            if let Some(rect) = self.write_face_blocklights(r, &blocklights, lightscale, tables) {
                dirty.push(rect);
            }
        }
        dirty
    }

    /// Recomputes lightmap atlas regions affected by style changes, gamma/overbright changes,
    /// or CPU dynamic lights (`R_BuildLightMap` + `R_AddDynamicLights`, `ref/gl/gl_rsurf.c:569-822`,
    /// read 2026-11-24).
    #[allow(clippy::too_many_arguments)]
    pub fn rebuild_with_dlights(
        &mut self,
        lighting: &[u8],
        faces: &[FaceDlightInfo],
        style_values: &[f32; 64],
        prev_values: &[f32; 64],
        dlights: &[BspDlight],
        prev_dlight_faces: &mut Vec<bool>,
        tables: &GammaTables,
        gl_overbright: bool,
        force_all: bool,
    ) -> Vec<(u32, u32, u32, u32)> {
        if prev_dlight_faces.len() != faces.len() {
            prev_dlight_faces.resize(faces.len(), false);
        }
        let lightscale = tables.lightscale(gl_overbright);
        let mut dirty = Vec::new();
        let mut blocklights = Vec::new();

        for (i, face) in faces.iter().enumerate() {
            let r = &face.rect;
            if r.width == 0 || r.height == 0 {
                continue;
            }
            let ns = usize::from(r.num_styles.min(4));
            let style_changed = force_all
                || r.styles[..ns].iter().any(|&s| {
                    let idx = usize::from(s);
                    idx < 64 && (style_values[idx] - prev_values[idx]).abs() > 1e-4
                });

            let smax = r.width as usize;
            let tmax = r.height as usize;
            let max_s = (smax.saturating_sub(1) as f32) * 16.0;
            let max_t = (tmax.saturating_sub(1) as f32) * 16.0;

            let mut dlight_hits = false;
            if !dlights.is_empty() {
                for dl in dlights {
                    let r_dl = dl.radius;
                    if dl.origin.x < face.bounds_min.x - r_dl
                        || dl.origin.x > face.bounds_max.x + r_dl
                        || dl.origin.y < face.bounds_min.y - r_dl
                        || dl.origin.y > face.bounds_max.y + r_dl
                        || dl.origin.z < face.bounds_min.z - r_dl
                        || dl.origin.z > face.bounds_max.z + r_dl
                    {
                        continue;
                    }
                    let origin_l = dl.origin - face.model_origin;
                    let dist = origin_l.dot(face.plane_normal) - face.plane_dist;
                    if dist < 0.0 {
                        continue;
                    }
                    let rad = dl.radius - dist;
                    let minlight = rad - dl.minlight;
                    if minlight <= 0.0 {
                        continue;
                    }
                    let impact = origin_l - face.plane_normal * dist;
                    let sl = impact.dot(face.s_vec) + face.s_shift - face.lm_min_s;
                    let tl = impact.dot(face.t_vec) + face.t_shift - face.lm_min_t;
                    let sd = if sl < 0.0 {
                        -sl
                    } else if sl > max_s {
                        sl - max_s
                    } else {
                        0.0
                    };
                    let td = if tl < 0.0 {
                        -tl
                    } else if tl > max_t {
                        tl - max_t
                    } else {
                        0.0
                    };
                    let oct_dist = sd.max(td) + 0.5 * sd.min(td);
                    if oct_dist < minlight {
                        dlight_hits = true;
                        break;
                    }
                }
            }

            let was_lit = prev_dlight_faces[i];
            if !style_changed && !dlight_hits && !was_lit {
                continue;
            }
            prev_dlight_faces[i] = dlight_hits;

            let size = smax * tmax;
            blocklights.clear();
            blocklights.resize(size * 3, 0);

            let page_bytes = size * 3;
            for page in 0..ns {
                let style_id = usize::from(r.styles[page]);
                let scale =
                    lightstyle_f32_to_scale(style_values.get(style_id).copied().unwrap_or(1.0));
                let base = r.lightmap_offset + page * page_bytes;
                for lx in 0..size {
                    let src = base + lx * 3;
                    if src + 2 >= lighting.len() {
                        break;
                    }
                    blocklights[lx * 3] += u32::from(lighting[src]) * scale;
                    blocklights[lx * 3 + 1] += u32::from(lighting[src + 1]) * scale;
                    blocklights[lx * 3 + 2] += u32::from(lighting[src + 2]) * scale;
                }
            }

            if dlight_hits {
                add_dynamic_lights_to_blocklights(face, dlights, smax, tmax, &mut blocklights);
            }

            if let Some(rect) = self.write_face_blocklights(r, &blocklights, lightscale, tables) {
                dirty.push(rect);
            }
        }
        dirty
    }

    fn write_face_blocklights(
        &mut self,
        r: &FaceLightmapInfo,
        blocklights: &[u32],
        lightscale: u32,
        tables: &GammaTables,
    ) -> Option<(u32, u32, u32, u32)> {
        if r.width == 0 || r.height == 0 {
            return None;
        }
        let pw = r.width + 2;
        let ph = r.height + 2;
        let ox = r.atlas_x.saturating_sub(1);
        let oy = r.atlas_y.saturating_sub(1);
        for py in 0..ph {
            let sy = py.saturating_sub(1).min(r.height - 1);
            for px in 0..pw {
                let sx = px.saturating_sub(1).min(r.width - 1);
                let li = ((sy * r.width + sx) * 3) as usize;
                let bl = [blocklights[li], blocklights[li + 1], blocklights[li + 2]];
                let rgba = build_lightmap_pixel(bl, lightscale, tables);
                let dst = (((oy + py) * self.width + (ox + px)) * 4) as usize;
                if dst + 3 < self.rgba.len() {
                    self.rgba[dst..dst + 4].copy_from_slice(&rgba);
                }
            }
        }
        Some((ox, oy, pw, ph))
    }
}

fn add_dynamic_lights_to_blocklights(
    face: &FaceDlightInfo,
    dlights: &[BspDlight],
    smax: usize,
    tmax: usize,
    blocklights: &mut [u32],
) {
    const SAMPLE_SIZE: f32 = 16.0;
    for dl in dlights {
        let origin_l = dl.origin - face.model_origin;
        let dist = origin_l.dot(face.plane_normal) - face.plane_dist;
        if dist < 0.0 {
            continue;
        }
        let rad = dl.radius - dist;
        if rad < dl.minlight {
            continue;
        }
        let minlight = rad - dl.minlight;
        let impact = origin_l - face.plane_normal * dist;
        let sl = impact.dot(face.s_vec) + face.s_shift - face.lm_min_s;
        let tl = impact.dot(face.t_vec) + face.t_shift - face.lm_min_t;

        let half = (minlight + 1.0) / SAMPLE_SIZE;
        let s0 = ((sl / SAMPLE_SIZE - half) as i32).max(0) as usize;
        let s1 = ((sl / SAMPLE_SIZE + half) as i32).min(smax as i32 - 1);
        let t0 = ((tl / SAMPLE_SIZE - half) as i32).max(0) as usize;
        let t1 = ((tl / SAMPLE_SIZE + half) as i32).min(tmax as i32 - 1);
        if s1 < s0 as i32 || t1 < t0 as i32 {
            continue;
        }

        for t in t0..=(t1 as usize) {
            let td = ((tl - SAMPLE_SIZE * t as f32) as i32).abs();
            for s in s0..=(s1 as usize) {
                let sd = ((sl - SAMPLE_SIZE * s as f32) as i32).abs();
                let oct_dist = if sd > td {
                    (sd + (td >> 1)) as f32
                } else {
                    (td + (sd >> 1)) as f32
                };
                if oct_dist < minlight {
                    let contrib = ((rad - oct_dist) * 256.0) as i32;
                    if contrib > 0 {
                        let base = (s + t * smax) * 3;
                        blocklights[base] += ((contrib as u32) * u32::from(dl.color[0])) / 256;
                        blocklights[base + 1] += ((contrib as u32) * u32::from(dl.color[1])) / 256;
                        blocklights[base + 2] += ((contrib as u32) * u32::from(dl.color[2])) / 256;
                    }
                }
            }
        }
    }
}

/// Animated (`+0..+9`) and alternate/toggleable (`+A..+J`) BSP texture resolution table.
#[derive(Debug, Clone, Default)]
pub struct TextureAnimTable {
    entries: Vec<TextureAnimEntry>,
}

#[derive(Debug, Clone, Default)]
struct TextureAnimEntry {
    primary: Vec<usize>,
    alt: Vec<usize>,
}

impl TextureAnimTable {
    pub fn from_textures(textures: &[DecodedTexture]) -> Self {
        type AnimGroup = (Vec<(u8, usize)>, Vec<(u8, usize)>);
        let mut entries = vec![TextureAnimEntry::default(); textures.len()];
        let mut groups: HashMap<String, AnimGroup> = HashMap::new();
        for (idx, tex) in textures.iter().enumerate() {
            let lower = tex.name.to_ascii_lowercase();
            let bytes = lower.as_bytes();
            // BSP-2: guard `bytes[1]` as ASCII before slicing `&lower[2..]` so non-ASCII /
            // U+FFFD bytes in untrusted LUMP_TEXTURES names can never split a UTF-8 codepoint.
            if bytes.len() >= 3 && bytes[0] == b'+' {
                let tag = bytes[1];
                if tag.is_ascii_digit() || (b'a'..=b'j').contains(&tag) {
                    let base = lower[2..].to_string();
                    let g = groups.entry(base).or_default();
                    if tag.is_ascii_digit() {
                        g.0.push((tag, idx));
                    } else {
                        g.1.push((tag, idx));
                    }
                }
            }
        }
        for (_, (mut primary_pairs, mut alt_pairs)) in groups {
            primary_pairs.sort_by_key(|&(tag, _)| tag);
            alt_pairs.sort_by_key(|&(tag, _)| tag);
            let primary: Vec<usize> = primary_pairs.into_iter().map(|(_, i)| i).collect();
            let alt: Vec<usize> = alt_pairs.into_iter().map(|(_, i)| i).collect();
            for &i in primary.iter().chain(alt.iter()) {
                entries[i] = TextureAnimEntry {
                    primary: primary.clone(),
                    alt: alt.clone(),
                };
            }
        }
        Self { entries }
    }

    /// Resolve active animated/toggleable texture index at `time_sec` (10 Hz) and `entity_frame`.
    pub fn resolve(&self, tex_idx: usize, time_sec: f32, entity_frame: f32) -> usize {
        let Some(entry) = self.entries.get(tex_idx) else {
            return tex_idx;
        };
        let chain = if entity_frame != 0.0 && !entry.alt.is_empty() {
            &entry.alt
        } else if !entry.primary.is_empty() {
            &entry.primary
        } else if !entry.alt.is_empty() {
            &entry.alt
        } else {
            return tex_idx;
        };
        let step = (time_sec.max(0.0) * 10.0).floor() as usize;
        chain[step % chain.len()]
    }
}

const MOD_FRAMES: usize = 20;

/// GoldSrc `-0..-9` static random-tiling texture lookup (`ref/common/ref_context.c:46-57`
/// `GL_InitRandomTable` and `ref/gl/gl_rsurf.c:532-538` `R_TextureAnimation`, read 2026-11-24).
struct RandomTileTable {
    rtable: [[u16; MOD_FRAMES]; MOD_FRAMES],
    variants: Vec<Vec<usize>>,
}

impl RandomTileTable {
    fn from_textures(textures: &[DecodedTexture]) -> Self {
        // assumption: deterministic LCG matching GoldSrc `GL_InitRandomTable` uniform `[0, 0x7FFF]`
        // distribution (`ref/common/ref_context.c:46-57`, read 2026-11-24).
        let mut state = 0x1234_5678u32;
        let mut rtable = [[0u16; MOD_FRAMES]; MOD_FRAMES];
        for row in &mut rtable {
            for slot in row {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *slot = ((state >> 16) & 0x7FFF) as u16;
            }
        }

        let mut variants = vec![Vec::new(); textures.len()];
        let mut groups: HashMap<String, Vec<(u8, usize)>> = HashMap::new();
        for (idx, tex) in textures.iter().enumerate() {
            let lower = tex.name.to_ascii_lowercase();
            let bytes = lower.as_bytes();
            if bytes.len() >= 3 && bytes[0] == b'-' && bytes[1].is_ascii_digit() {
                groups
                    .entry(lower[2..].to_string())
                    .or_default()
                    .push((bytes[1], idx));
            }
        }
        for (_, mut list) in groups {
            list.sort_by_key(|&(digit, _)| digit);
            let ordered: Vec<usize> = list.into_iter().map(|(_, idx)| idx).collect();
            for &idx in &ordered {
                variants[idx] = ordered.clone();
            }
        }
        Self { rtable, variants }
    }

    fn resolve(
        &self,
        tex_idx: usize,
        textures: &[DecodedTexture],
        ext_min_s: f32,
        ext_min_t: f32,
    ) -> usize {
        let Some(chain) = self.variants.get(tex_idx) else {
            return tex_idx;
        };
        if chain.len() <= 1 {
            return tex_idx;
        }
        let tex = &textures[tex_idx];
        let w = i64::from(tex.width.max(1));
        let h = i64::from(tex.height.max(1));
        let mins0 = (ext_min_s * 16.0) as i64;
        let mins1 = (ext_min_t * 16.0) as i64;
        // BSP-5: wrapping arithmetic prevents debug-build overflow when `ext_min_*` saturates i64.
        let tx =
            (mins0.wrapping_add(w.wrapping_shl(16)) / w).rem_euclid(MOD_FRAMES as i64) as usize;
        let ty =
            (mins1.wrapping_add(h.wrapping_shl(16)) / h).rem_euclid(MOD_FRAMES as i64) as usize;
        chain[usize::from(self.rtable[tx][ty]) % chain.len()]
    }
}

/// Per-face render span in the dedicated PVS-cullable world geometry buffer.
#[derive(Debug, Clone, Copy)]
pub struct WorldFaceSpan {
    pub face_index: usize,
    pub texture_index: usize,
    pub render_mode: RenderMode,
    pub first_index: u32,
    pub index_count: u32,
}

/// Triangulated / polygonal BSP face geometry returned by [`BspMap::query_faces_in_sphere`].
#[derive(Debug, Clone)]
pub struct DecalFacePoly {
    pub face_index: usize,
    pub model_index: usize,
    pub normal: Vec3,
    pub plane_dist: f32,
    pub verts: Vec<Vec3>,
}

/// Precomputed decal-eligible BSP face polygon with cached 3D AABB and plane/texinfo metadata.
#[derive(Debug, Clone)]
pub struct CachedDecalFace {
    pub face_index: usize,
    pub model_index: usize,
    pub normal: Vec3,
    pub plane_dist: f32,
    pub fmin: Vec3,
    pub fmax: Vec3,
    pub tex_info: u16,
    pub verts: Vec<Vec3>,
}

const DECAL_GRID_CELL_SIZE: f32 = 256.0;
const DECAL_GRID_INV_CELL: f32 = 1.0 / DECAL_GRID_CELL_SIZE;
const DECAL_GRID_MAX_CELLS_PER_AXIS: i32 = 32;
const DECAL_CACHE_MAX_MAPS: usize = 8;

/// Uniform 3D spatial hash grid over precomputed [`CachedDecalFace`] polygons for `< 0.02 ms`
/// zero-entity-parse sphere queries.
#[derive(Debug, Clone)]
pub struct DecalSpatialIndex {
    pub world_decal_faces: Vec<CachedDecalFace>,
    cells: HashMap<(i32, i32, i32), (u32, u32)>,
    cell_indices: Vec<u32>,
    overflow_faces: Vec<u32>,
}

impl DecalSpatialIndex {
    pub fn build(map: &BspMap) -> Self {
        let draw_models = collect_brush_draw_models(&map.entities, &map.models);
        let mut world_decal_faces = Vec::with_capacity(map.faces.len());
        let mut buckets: HashMap<(i32, i32, i32), Vec<u32>> = HashMap::new();
        let mut overflow_faces = Vec::new();

        for brush in &draw_models {
            // A renderamt-0 brush entity (kept as geometry so env_render can reveal it) must not
            // collect decals while it is invisible.
            if matches!(
                brush.render_mode,
                RenderMode::Transparent | RenderMode::Additive
            ) && brush.alpha <= 0.002
            {
                continue;
            }
            let model = &map.models[brush.model_index];
            let offset = brush.origin + model.origin;
            let first = (model.first_face.max(0) as usize).min(map.faces.len());
            let count = model.num_faces.max(0) as usize;
            let end = first.saturating_add(count).min(map.faces.len());
            for face_index in first..end {
                let face = &map.faces[face_index];
                let Some(texinfo) = map.texinfos.get(face.texinfo as usize) else {
                    continue;
                };
                if let Some(tex) = usize::try_from(texinfo.miptex)
                    .ok()
                    .and_then(|i| map.textures.get(i))
                    && (is_sky_texture(&tex.name)
                        || is_tool_texture(&tex.name)
                        || is_water_texture(&tex.name))
                {
                    continue;
                }
                let Some(plane) = map.planes.get(face.plane as usize) else {
                    continue;
                };
                let normal = if face.plane_side != 0 {
                    -plane.normal
                } else {
                    plane.normal
                };
                let dist_signed = if face.plane_side != 0 {
                    -plane.dist
                } else {
                    plane.dist
                } + normal.dot(offset);
                let num_edges = face.num_edges as usize;
                if num_edges < 3 || face.first_edge < 0 {
                    continue;
                }
                let fe = face.first_edge as usize;
                if fe.saturating_add(num_edges) > map.surf_edges.len() {
                    continue;
                }
                let mut verts = Vec::with_capacity(num_edges);
                let mut valid = true;
                for &se in &map.surf_edges[fe..fe + num_edges] {
                    let v_idx = if se >= 0 {
                        map.edges.get(se as usize).map(|e| e[0] as usize)
                    } else {
                        // BSP-5: `unsigned_abs` handles `i32::MIN` without signed negation overflow.
                        map.edges
                            .get(se.unsigned_abs() as usize)
                            .map(|e| e[1] as usize)
                    };
                    if let Some(pos) = v_idx.and_then(|idx| map.vertices_raw.get(idx).copied()) {
                        let p = pos + offset;
                        if !p.is_finite() {
                            valid = false;
                            break;
                        }
                        verts.push(p);
                    } else {
                        valid = false;
                        break;
                    }
                }
                if !valid || verts.len() < 3 {
                    continue;
                }
                let mut fmin = Vec3::splat(f32::INFINITY);
                let mut fmax = Vec3::splat(f32::NEG_INFINITY);
                for &v in &verts {
                    fmin = fmin.min(v);
                    fmax = fmax.max(v);
                }
                let idx = world_decal_faces.len() as u32;
                world_decal_faces.push(CachedDecalFace {
                    face_index,
                    model_index: brush.model_index,
                    normal,
                    plane_dist: dist_signed,
                    fmin,
                    fmax,
                    tex_info: face.texinfo,
                    verts,
                });

                // BSP-3: compute grid span in i64 after finite/range checks so huge coordinates
                // cannot saturate to i32::MIN/MAX and wrap `cmax - cmin` to -1 in release builds.
                let to_cell = |v: f32| (f64::from(v) * f64::from(DECAL_GRID_INV_CELL)).floor();
                let (x0, y0, z0) = (to_cell(fmin.x), to_cell(fmin.y), to_cell(fmin.z));
                let (x1, y1, z1) = (to_cell(fmax.x), to_cell(fmax.y), to_cell(fmax.z));
                let in_i32 = [x0, y0, z0, x1, y1, z1]
                    .into_iter()
                    .all(|v| v.is_finite() && v >= f64::from(i32::MIN) && v <= f64::from(i32::MAX));
                let max_span = i64::from(DECAL_GRID_MAX_CELLS_PER_AXIS);
                if !in_i32
                    || (x1 as i64 - x0 as i64) > max_span
                    || (y1 as i64 - y0 as i64) > max_span
                    || (z1 as i64 - z0 as i64) > max_span
                {
                    overflow_faces.push(idx);
                } else {
                    let cmin = (x0 as i32, y0 as i32, z0 as i32);
                    let cmax = (x1 as i32, y1 as i32, z1 as i32);
                    for cx in cmin.0..=cmax.0 {
                        for cy in cmin.1..=cmax.1 {
                            for cz in cmin.2..=cmax.2 {
                                buckets.entry((cx, cy, cz)).or_default().push(idx);
                            }
                        }
                    }
                }
            }
        }

        let total_entries: usize = buckets.values().map(Vec::len).sum();
        let mut cell_indices = Vec::with_capacity(total_entries);
        let mut cells = HashMap::with_capacity(buckets.len());
        for (key, list) in buckets {
            let start = cell_indices.len() as u32;
            let len = list.len() as u32;
            cell_indices.extend_from_slice(&list);
            cells.insert(key, (start, len));
        }

        Self {
            world_decal_faces,
            cells,
            cell_indices,
            overflow_faces,
        }
    }

    /// Visit every cached decal face intersecting the sphere `(center, radius)` with zero
    /// entity-lump parsing and zero per-face polygon heap allocation.
    pub fn visit_faces_in_sphere(
        &self,
        center: Vec3,
        radius: f32,
        world_only: bool,
        mut visit: impl FnMut(&CachedDecalFace),
    ) {
        let r = radius.max(0.0);
        let cmin = (
            ((center.x - r) * DECAL_GRID_INV_CELL).floor() as i32,
            ((center.y - r) * DECAL_GRID_INV_CELL).floor() as i32,
            ((center.z - r) * DECAL_GRID_INV_CELL).floor() as i32,
        );
        let cmax = (
            ((center.x + r) * DECAL_GRID_INV_CELL).floor() as i32,
            ((center.y + r) * DECAL_GRID_INV_CELL).floor() as i32,
            ((center.z + r) * DECAL_GRID_INV_CELL).floor() as i32,
        );
        let single_cell = cmin == cmax;

        let mut seen_inline = [0u32; 64];
        let mut seen_inline_len = 0usize;
        let mut seen_overflow: Option<HashSet<u32>> = None;

        let mut test_face = |face_idx: u32, dedup: bool| {
            let f = &self.world_decal_faces[face_idx as usize];
            if world_only && f.model_index != 0 {
                return;
            }
            if (f.normal.dot(center) - f.plane_dist).abs() > r {
                return;
            }
            if center.x < f.fmin.x - r
                || center.x > f.fmax.x + r
                || center.y < f.fmin.y - r
                || center.y > f.fmax.y + r
                || center.z < f.fmin.z - r
                || center.z > f.fmax.z + r
            {
                return;
            }
            if dedup {
                if let Some(ref mut set) = seen_overflow {
                    if !set.insert(face_idx) {
                        return;
                    }
                } else if seen_inline[..seen_inline_len].contains(&face_idx) {
                    return;
                } else if seen_inline_len < seen_inline.len() {
                    seen_inline[seen_inline_len] = face_idx;
                    seen_inline_len += 1;
                } else {
                    let mut set: HashSet<u32> = seen_inline.iter().copied().collect();
                    set.insert(face_idx);
                    seen_overflow = Some(set);
                }
            }
            visit(f);
        };

        for cx in cmin.0..=cmax.0 {
            for cy in cmin.1..=cmax.1 {
                for cz in cmin.2..=cmax.2 {
                    if let Some(&(start, len)) = self.cells.get(&(cx, cy, cz)) {
                        let s = start as usize;
                        let e = s + len as usize;
                        for &fi in &self.cell_indices[s..e] {
                            test_face(fi, !single_cell);
                        }
                    }
                }
            }
        }
        for &fi in &self.overflow_faces {
            test_face(fi, false);
        }
    }

    pub fn query_sphere(&self, center: Vec3, radius: f32) -> Vec<DecalFacePoly> {
        let mut out = Vec::new();
        self.visit_faces_in_sphere(center, radius, false, |f| {
            out.push(DecalFacePoly {
                face_index: f.face_index,
                model_index: f.model_index,
                normal: f.normal,
                plane_dist: f.plane_dist,
                verts: f.verts.clone(),
            });
        });
        out
    }
}

type DecalIndexCacheEntry = (u64, Arc<DecalSpatialIndex>);
static DECAL_INDEX_CACHE: OnceLock<Mutex<Vec<DecalIndexCacheEntry>>> = OnceLock::new();

fn bsp_decal_fingerprint(map: &BspMap) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for &b in map.name.as_bytes() {
        mix(&mut h, u64::from(b));
    }
    mix(&mut h, map.faces.len() as u64);
    mix(&mut h, map.vertices_raw.len() as u64);
    mix(&mut h, map.edges.len() as u64);
    mix(&mut h, map.surf_edges.len() as u64);
    mix(&mut h, map.models.len() as u64);
    mix(&mut h, map.entities.len() as u64);
    mix(&mut h, map.planes.len() as u64);
    mix(&mut h, map.textures.len() as u64);

    let vlen = map.vertices_raw.len();
    if vlen > 0 {
        let step = (vlen / 32).max(1);
        let mut i = 0;
        while i < vlen {
            let v = map.vertices_raw[i];
            mix(&mut h, u64::from(v.x.to_bits()));
            mix(&mut h, u64::from(v.y.to_bits()));
            mix(&mut h, u64::from(v.z.to_bits()));
            i += step;
        }
        let last = map.vertices_raw[vlen - 1];
        mix(&mut h, u64::from(last.x.to_bits()));
        mix(&mut h, u64::from(last.y.to_bits()));
        mix(&mut h, u64::from(last.z.to_bits()));
    }
    let flen = map.faces.len();
    if flen > 0 {
        let step = (flen / 16).max(1);
        let mut i = 0;
        while i < flen {
            let f = map.faces[i];
            mix(&mut h, u64::from(f.plane) | (u64::from(f.texinfo) << 16));
            mix(&mut h, f.first_edge as u64);
            i += step;
        }
    }
    for m in map.models.iter().take(8) {
        mix(&mut h, u64::from(m.mins.x.to_bits()));
        mix(&mut h, u64::from(m.maxs.z.to_bits()));
        mix(&mut h, m.first_face as u64);
    }
    h
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BrushVolumeKind {
    Solid,
    Ladder,
    BuyZone {
        team: Option<SpawnTeam>,
    },
    BombTarget,
    HostageRescue,
    Breakable {
        health: f32,
        material: i32,
    },
    Door {
        speed: f32,
        lip: f32,
        move_dir: Vec3,
        wait: f32,
        rotating: bool,
    },
}

/// Parsed brush entity (`*1..*N`) spatial metadata used by `cs-sim` for collision & game zones.
#[derive(Debug, Clone)]
pub struct BrushEntity {
    pub classname: String,
    pub model_index: usize,
    pub origin: Vec3,
    pub mins: Vec3,
    pub maxs: Vec3,
    pub kind: BrushVolumeKind,
}

/// Complete parsed BSP v30 map plus ready-to-upload render geometry, textures, and lightmap atlas.
#[derive(Debug, Clone)]
pub struct BspMap {
    pub name: String,
    pub skyname: String,
    pub entities: Vec<Entity>,
    pub spawns: Vec<SpawnPoint>,
    pub hostage_spawns: Vec<(Vec3, f32)>,
    pub brush_entities: Vec<BrushEntity>,
    pub planes: Vec<Plane>,
    pub vertices_raw: Vec<Vec3>,
    pub visibility: Vec<u8>,
    pub nodes: Vec<Node>,
    pub texinfos: Vec<TexInfo>,
    pub faces: Vec<Face>,
    pub lighting: Vec<u8>,
    pub clipnodes: Vec<ClipNode>,
    pub leafs: Vec<Leaf>,
    pub mark_surfaces: Vec<u16>,
    pub edges: Vec<[u16; 2]>,
    pub surf_edges: Vec<i32>,
    pub models: Vec<BspModel>,
    pub textures: Vec<DecodedTexture>,
    pub lightmap_atlas: LightmapAtlas,
    pub render_vertices: Vec<BspVertex>,
    pub render_indices: Vec<u32>,
    pub batches: Vec<RenderBatch>,
}

impl BspMap {
    /// Load and parse a map by name (e.g. `"de_dust2"`) from the VFS, resolving external WADs.
    pub fn load(vfs: &Vfs, map_name: &str) -> Result<Self, BspError> {
        let clean = map_name.strip_suffix(".bsp").unwrap_or(map_name);
        let rel_path = format!("maps/{clean}.bsp");
        let bytes = vfs.read_bytes(&rel_path)?;
        Self::parse(clean, &bytes, vfs)
    }

    pub fn parse(name: &str, data: &[u8], vfs: &Vfs) -> Result<Self, BspError> {
        if data.len() < 4 + LUMP_COUNT * 8 {
            return Err(BspError::Truncated("BSP header"));
        }
        let version = read_i32(data, 0)?;
        if version != BSP_VERSION_GOLDSRC {
            return Err(BspError::UnsupportedVersion(version));
        }

        let mut lumps = [(0usize, 0usize); LUMP_COUNT];
        for (i, slot) in lumps.iter_mut().enumerate() {
            let off = read_i32(data, 4 + i * 8)?;
            let len = read_i32(data, 4 + i * 8 + 4)?;
            if off < 0 || len < 0 || (off as usize).saturating_add(len as usize) > data.len() {
                return Err(BspError::InvalidLump {
                    lump: i,
                    offset: off.max(0) as usize,
                    len: len.max(0) as usize,
                    file_len: data.len(),
                });
            }
            *slot = (off as usize, len as usize);
        }

        let lump_slice = |idx: usize| -> &[u8] {
            let (off, len) = lumps[idx];
            &data[off..off + len]
        };

        let entities_text = String::from_utf8_lossy(lump_slice(LUMP_ENTITIES));
        let entities = parse_entities(&entities_text);

        let worldspawn = entities.iter().find(|e| e.classname() == "worldspawn");
        let skyname = worldspawn
            .and_then(|w| w.get("skyname"))
            .filter(|s| !s.is_empty())
            .unwrap_or("desert")
            .to_string();
        let wad_list = worldspawn
            .and_then(|w| w.get("wad"))
            .map(parse_wad_list)
            .unwrap_or_default();

        let planes = parse_planes(lump_slice(LUMP_PLANES))?;
        let vertices_raw = parse_vertices(lump_slice(LUMP_VERTEXES))?;
        let visibility = lump_slice(LUMP_VISIBILITY).to_vec();
        let nodes = parse_nodes(lump_slice(LUMP_NODES))?;
        let texinfos = parse_texinfos(lump_slice(LUMP_TEXINFO))?;
        let faces = parse_faces(lump_slice(LUMP_FACES))?;
        let lighting = lump_slice(LUMP_LIGHTING).to_vec();
        let clipnodes = parse_clipnodes(lump_slice(LUMP_CLIPNODES))?;
        let leafs = parse_leafs(lump_slice(LUMP_LEAFS))?;
        let mark_surfaces = parse_u16_vec(lump_slice(LUMP_MARKSURFACES))?;
        let edges = parse_edges(lump_slice(LUMP_EDGES))?;
        let surf_edges = parse_i32_vec(lump_slice(LUMP_SURFEDGES))?;
        let models = parse_models(lump_slice(LUMP_MODELS))?;

        let textures = parse_and_resolve_textures(lump_slice(LUMP_TEXTURES), &wad_list, vfs);
        let spawns = extract_spawns(&entities);
        let hostage_spawns = extract_hostage_spawns(&entities);
        let brush_entities = extract_brush_entities(&entities, &models);

        let (lightmap_atlas, render_vertices, render_indices, batches) = build_render_geometry(
            &entities,
            &planes,
            &vertices_raw,
            &texinfos,
            &faces,
            &lighting,
            &edges,
            &surf_edges,
            &models,
            &textures,
        );

        debug!(
            map = name,
            sky = %skyname,
            faces = faces.len(),
            textures = textures.len(),
            batches = batches.len(),
            render_tris = render_indices.len() / 3,
            spawns = spawns.len(),
            lm_faces = lightmap_atlas.packed_faces,
            "Parsed GoldSrc BSP v30"
        );

        let map = Self {
            name: name.to_string(),
            skyname,
            entities,
            spawns,
            hostage_spawns,
            brush_entities,
            planes,
            vertices_raw,
            visibility,
            nodes,
            texinfos,
            faces,
            lighting,
            clipnodes,
            leafs,
            mark_surfaces,
            edges,
            surf_edges,
            models,
            textures,
            lightmap_atlas,
            render_vertices,
            render_indices,
            batches,
        };
        // Precompute the decal spatial hash index once during BSP load/parse so combat bullet
        // decals never parse the entity lump or scan world faces linearly.
        let _ = map.decal_spatial_index();
        Ok(map)
    }

    /// Find the BSP leaf index containing `point` in world model 0.
    pub fn find_leaf(&self, point: Vec3) -> usize {
        if self.nodes.is_empty() || self.leafs.is_empty() {
            return 0;
        }
        let mut node_idx: i32 = self.models.first().map(|m| m.head_nodes[0]).unwrap_or(0);
        // A valid tree is walked in fewer steps than it has nodes; a hostile map whose nodes
        // lead back to themselves ends in the solid leaf.
        let mut steps_left = self.nodes.len() + self.leafs.len();
        while node_idx >= 0 {
            if steps_left == 0 {
                return 0;
            }
            steps_left -= 1;
            let Some(node) = self.nodes.get(node_idx as usize) else {
                return 0;
            };
            let Some(plane) = self.planes.get(node.plane as usize) else {
                return 0;
            };
            let d = plane.normal.dot(point) - plane.dist;
            node_idx = if d >= 0.0 {
                node.children[0] as i32
            } else {
                node.children[1] as i32
            };
        }
        // BSP-5: checked negation avoids debug overflow when `head_nodes[0] == i32::MIN`.
        let leaf_idx = node_idx
            .checked_neg()
            .and_then(|v| v.checked_sub(1))
            .map_or(0, |v| v as usize);
        leaf_idx.min(self.leafs.len().saturating_sub(1))
    }

    /// Decompress RLE-encoded Potentially Visible Set (PVS) bitmask for a leaf.
    pub fn decompress_pvs(&self, leaf_idx: usize) -> Vec<bool> {
        // The count comes from the file: it never sizes the row beyond the leaves there are.
        let num_vis_leafs = self
            .models
            .first()
            .map(|m| m.vis_leafs.max(0) as usize)
            .unwrap_or(self.leafs.len().saturating_sub(1))
            .min(self.leafs.len());
        let mut visible = vec![false; num_vis_leafs];
        let Some(leaf) = self.leafs.get(leaf_idx) else {
            visible.fill(true);
            return visible;
        };
        if leaf.vis_offset < 0 || self.visibility.is_empty() {
            visible.fill(true);
            return visible;
        }

        let mut in_idx = leaf.vis_offset as usize;
        let mut out_leaf = 0usize;
        while out_leaf < num_vis_leafs && in_idx < self.visibility.len() {
            let byte = self.visibility[in_idx];
            in_idx += 1;
            if byte == 0 {
                let Some(&run) = self.visibility.get(in_idx) else {
                    break;
                };
                in_idx += 1;
                out_leaf += (run as usize) * 8;
            } else {
                for bit in 0..8 {
                    if out_leaf + bit < num_vis_leafs && (byte & (1 << bit)) != 0 {
                        visible[out_leaf + bit] = true;
                    }
                }
                out_leaf += 8;
            }
        }
        visible
    }

    /// GoldSrc `R_LightPoint(point)` via vertical raycast into BSP faces (`ref/common/ref_light.c:222-440`,
    /// read 2026-11-24). Returns RGB in `[0.0, 1.0]`.
    pub fn sample_light_point(&self, point: Vec3) -> Vec3 {
        let styles = [1.0f32; 64];
        if let Some(world) = self.models.first()
            && let Some(rgb) = self.recursive_light_point(
                world.head_nodes[0],
                point,
                point - Vec3::new(0.0, 0.0, 2048.0),
                &styles,
                0,
            )
        {
            return rgb;
        }
        let leaf_idx = self.find_leaf(point - Vec3::new(0.0, 0.0, 32.0));
        let Some(leaf) = self.leafs.get(leaf_idx) else {
            return Vec3::ONE;
        };
        // BSP-1: clamp `first` before slicing so `first > len` never panics with start > end.
        let first = (leaf.first_mark_surface as usize).min(self.mark_surfaces.len());
        let count = leaf.num_mark_surfaces as usize;
        let end = first.saturating_add(count).min(self.mark_surfaces.len());

        let mut best_rgb: Option<Vec3> = None;
        let mut best_up = -2.0f32;

        for &surf_idx in &self.mark_surfaces[first..end] {
            let Some(face) = self.faces.get(surf_idx as usize) else {
                continue;
            };
            if face.lightmap_offset < 0 || face.styles[0] == 255 {
                continue;
            }
            let Some(plane) = self.planes.get(face.plane as usize) else {
                continue;
            };
            let normal = if face.plane_side != 0 {
                -plane.normal
            } else {
                plane.normal
            };
            if normal.z <= best_up {
                continue;
            }
            let off = face.lightmap_offset as usize;
            if off + 2 < self.lighting.len() {
                let scale = lightstyle_f32_to_scale(1.0);
                let r = ((u32::from(self.lighting[off]) * scale) >> 8).min(255) as f32 / 255.0;
                let g = ((u32::from(self.lighting[off + 1]) * scale) >> 8).min(255) as f32 / 255.0;
                let b = ((u32::from(self.lighting[off + 2]) * scale) >> 8).min(255) as f32 / 255.0;
                best_rgb = Some(Vec3::new(r, g, b));
                best_up = normal.z;
            }
        }

        best_rgb.unwrap_or(Vec3::ONE)
    }

    /// Return the texture name of the floor surface in the leaf below `point` (for footstep materials).
    pub fn floor_texture_name(&self, point: Vec3) -> Option<&str> {
        let leaf_idx = self.find_leaf(point);
        let leaf = self.leafs.get(leaf_idx)?;
        let first = (leaf.first_mark_surface as usize).min(self.mark_surfaces.len());
        let count = leaf.num_mark_surfaces as usize;
        let end = first.saturating_add(count).min(self.mark_surfaces.len());

        let mut best_tex: Option<&str> = None;
        let mut best_up = 0.5f32;
        for &surf_idx in &self.mark_surfaces[first..end] {
            let Some(face) = self.faces.get(surf_idx as usize) else {
                continue;
            };
            let Some(plane) = self.planes.get(face.plane as usize) else {
                continue;
            };
            let normal = if face.plane_side != 0 {
                -plane.normal
            } else {
                plane.normal
            };
            if normal.z > best_up
                && let Some(ti) = self.texinfos.get(face.texinfo as usize)
                && ti.miptex >= 0
                && let Some(tex) = self.textures.get(ti.miptex as usize)
            {
                best_up = normal.z;
                best_tex = Some(tex.name.as_str());
            }
        }
        best_tex
    }

    /// Reconstruct exact per-face lightmap atlas rectangles matching [`LightmapAtlas`] packing.
    pub fn build_face_lightmap_rects(&self) -> Vec<FaceLightmapInfo> {
        let draw_models = collect_brush_draw_models(&self.entities, &self.models);
        let mut packer = ShelfPacker::new(LIGHTMAP_ATLAS_SIZE, LIGHTMAP_ATLAS_SIZE);
        let _ = packer.alloc_rect(2, 2);
        let mut out = Vec::new();
        for brush in &draw_models {
            let model = &self.models[brush.model_index];
            let first = model.first_face.max(0) as usize;
            let count = model.num_faces.max(0) as usize;
            let end = first.saturating_add(count).min(self.faces.len());
            for face_index in first..end {
                let face = &self.faces[face_index];
                let Some(texinfo) = self.texinfos.get(face.texinfo as usize) else {
                    continue;
                };
                if texinfo.miptex < 0 || (texinfo.miptex as usize) >= self.textures.len() {
                    continue;
                }
                let tex = &self.textures[texinfo.miptex as usize];
                if is_sky_texture(&tex.name) || is_tool_texture(&tex.name) {
                    continue;
                }
                let Some((_poly, _st, _ems, _emt, lm_w, lm_h)) = face_extents_and_st(
                    face,
                    texinfo,
                    &self.vertices_raw,
                    &self.edges,
                    &self.surf_edges,
                ) else {
                    continue;
                };
                if self.planes.get(face.plane as usize).is_none() {
                    continue;
                }
                let is_water = is_water_texture(&tex.name);
                let has_lightmap = !is_water
                    && face.lightmap_offset >= 0
                    && face.styles[0] != 255
                    && (texinfo.flags & 1) == 0;
                if !has_lightmap {
                    continue;
                }
                let lm_off = face.lightmap_offset as usize;
                let page_bytes = (lm_w as usize) * (lm_h as usize) * 3;
                if lm_off.saturating_add(page_bytes) > self.lighting.len() {
                    continue;
                }
                let Some((ox, oy)) = packer.alloc_rect(lm_w, lm_h) else {
                    continue;
                };
                let mut num_styles = 0u8;
                for (page, &s) in face.styles.iter().enumerate() {
                    if s == 255 || lm_off + (page + 1) * page_bytes > self.lighting.len() {
                        break;
                    }
                    num_styles += 1;
                }
                out.push(FaceLightmapInfo {
                    face_index,
                    atlas_x: ox + 1,
                    atlas_y: oy + 1,
                    width: lm_w,
                    height: lm_h,
                    styles: face.styles,
                    num_styles: num_styles.max(1),
                    lightmap_offset: lm_off,
                });
            }
        }
        out
    }

    /// Reconstruct per-face lightmap rectangles alongside plane and LM-basis projection needed for
    /// CPU `R_AddDynamicLights` (`ref/gl/gl_rsurf.c:569-663`, read 2026-11-24).
    pub fn build_face_dlight_infos(&self) -> Vec<FaceDlightInfo> {
        let draw_models = collect_brush_draw_models(&self.entities, &self.models);
        let mut packer = ShelfPacker::new(LIGHTMAP_ATLAS_SIZE, LIGHTMAP_ATLAS_SIZE);
        let _ = packer.alloc_rect(2, 2);
        let mut out = Vec::new();
        for brush in &draw_models {
            let model = &self.models[brush.model_index];
            let model_origin = brush.origin + model.origin;
            let first = model.first_face.max(0) as usize;
            let count = model.num_faces.max(0) as usize;
            let end = first.saturating_add(count).min(self.faces.len());
            for face_index in first..end {
                let face = &self.faces[face_index];
                let Some(texinfo) = self.texinfos.get(face.texinfo as usize) else {
                    continue;
                };
                if texinfo.miptex < 0 || (texinfo.miptex as usize) >= self.textures.len() {
                    continue;
                }
                let tex = &self.textures[texinfo.miptex as usize];
                if is_sky_texture(&tex.name) || is_tool_texture(&tex.name) {
                    continue;
                }
                let Some((poly, _st, ext_min_s, ext_min_t, lm_w, lm_h)) = face_extents_and_st(
                    face,
                    texinfo,
                    &self.vertices_raw,
                    &self.edges,
                    &self.surf_edges,
                ) else {
                    continue;
                };
                let Some(plane) = self.planes.get(face.plane as usize) else {
                    continue;
                };
                let is_water = is_water_texture(&tex.name);
                let has_lightmap = !is_water
                    && face.lightmap_offset >= 0
                    && face.styles[0] != 255
                    && (texinfo.flags & 1) == 0;
                if !has_lightmap {
                    continue;
                }
                let lm_off = face.lightmap_offset as usize;
                let page_bytes = (lm_w as usize) * (lm_h as usize) * 3;
                if lm_off.saturating_add(page_bytes) > self.lighting.len() {
                    continue;
                }
                let Some((ox, oy)) = packer.alloc_rect(lm_w, lm_h) else {
                    continue;
                };
                let mut bounds_min = Vec3::splat(f32::INFINITY);
                let mut bounds_max = Vec3::splat(f32::NEG_INFINITY);
                for &p in &poly {
                    let wp = p + model_origin;
                    bounds_min = bounds_min.min(wp);
                    bounds_max = bounds_max.max(wp);
                }
                let mut num_styles = 0u8;
                for (page, &s) in face.styles.iter().enumerate() {
                    if s == 255 || lm_off + (page + 1) * page_bytes > self.lighting.len() {
                        break;
                    }
                    num_styles += 1;
                }
                out.push(FaceDlightInfo {
                    rect: FaceLightmapInfo {
                        face_index,
                        atlas_x: ox + 1,
                        atlas_y: oy + 1,
                        width: lm_w,
                        height: lm_h,
                        styles: face.styles,
                        num_styles: num_styles.max(1),
                        lightmap_offset: lm_off,
                    },
                    model_origin,
                    plane_normal: plane.normal,
                    plane_dist: plane.dist,
                    s_vec: texinfo.s_vec,
                    s_shift: texinfo.s_shift,
                    t_vec: texinfo.t_vec,
                    t_shift: texinfo.t_shift,
                    lm_min_s: ext_min_s * 16.0,
                    lm_min_t: ext_min_t * 16.0,
                    bounds_min,
                    bounds_max,
                });
            }
        }
        out
    }

    pub fn build_texture_anim_table(&self) -> TextureAnimTable {
        TextureAnimTable::from_textures(&self.textures)
    }

    /// Return a mask indexed by `face_index` (`0..self.faces.len()`) of world faces in any leaf
    /// potentially visible from `camera_pos`. Returns `None` if `visibility` is empty or the
    /// camera is outside valid PVS leafs.
    pub fn visible_world_face_mask(&self, camera_pos: Vec3) -> Option<Vec<bool>> {
        if self.visibility.is_empty() || self.leafs.is_empty() || self.faces.is_empty() {
            return None;
        }
        let cam_leaf = self.find_leaf(camera_pos);
        let pvs = self.decompress_pvs(cam_leaf);
        let world = self.models.first()?;
        let num_vis_leafs = world
            .vis_leafs
            .max(0)
            .min(self.leafs.len().saturating_sub(1) as i32) as usize;
        if cam_leaf == 0 {
            return None;
        }
        let mut mask = vec![false; self.faces.len()];
        // PVS bit `v` corresponds to BSP leaf `v + 1` (leaf 0 is solid).
        for (v, &vis) in pvs.iter().take(num_vis_leafs).enumerate() {
            if !vis {
                continue;
            }
            let Some(leaf) = self.leafs.get(v + 1) else {
                continue;
            };
            let first = (leaf.first_mark_surface as usize).min(self.mark_surfaces.len());
            let count = leaf.num_mark_surfaces as usize;
            let end = first.saturating_add(count).min(self.mark_surfaces.len());
            for &face_idx in &self.mark_surfaces[first..end] {
                if let Some(slot) = mask.get_mut(face_idx as usize) {
                    *slot = true;
                }
            }
        }
        Some(mask)
    }

    /// Build per-face triangulated geometry for world model `0` so the renderer can cull world
    /// faces dynamically against PVS visibility while using the same [`LightmapAtlas`] UVs.
    pub fn build_world_face_meshes(
        &self,
    ) -> (Vec<BspVertex>, Vec<u32>, Vec<Option<WorldFaceSpan>>) {
        let mut spans = vec![None; self.faces.len()];
        let Some(world) = self.models.first() else {
            return (Vec::new(), Vec::new(), spans);
        };
        let rects = self.build_face_lightmap_rects();
        let mut rect_map: HashMap<usize, FaceLightmapInfo> = HashMap::with_capacity(rects.len());
        for r in rects {
            rect_map.insert(r.face_index, r);
        }
        let atlas_f = LIGHTMAP_ATLAS_SIZE as f32;
        let neutral_uv = [2.0 / atlas_f, 2.0 / atlas_f];
        let random_tiles = RandomTileTable::from_textures(&self.textures);
        let mut verts = Vec::new();
        let mut indices = Vec::new();

        let first = world.first_face.max(0) as usize;
        let count = world.num_faces.max(0) as usize;
        let end = first.saturating_add(count).min(self.faces.len());
        for face_index in first..end {
            let face = &self.faces[face_index];
            let Some(texinfo) = self.texinfos.get(face.texinfo as usize) else {
                continue;
            };
            if texinfo.miptex < 0 || (texinfo.miptex as usize) >= self.textures.len() {
                continue;
            }
            let base_tex_idx = texinfo.miptex as usize;
            if is_sky_texture(&self.textures[base_tex_idx].name)
                || is_tool_texture(&self.textures[base_tex_idx].name)
            {
                continue;
            }
            let Some((poly_verts, st_coords, ext_min_s, ext_min_t, _lm_w, _lm_h)) =
                face_extents_and_st(
                    face,
                    texinfo,
                    &self.vertices_raw,
                    &self.edges,
                    &self.surf_edges,
                )
            else {
                continue;
            };
            let tex_idx = random_tiles.resolve(base_tex_idx, &self.textures, ext_min_s, ext_min_t);
            let tex = &self.textures[tex_idx];
            let Some(plane) = self.planes.get(face.plane as usize) else {
                continue;
            };
            let normal = if face.plane_side != 0 {
                -plane.normal
            } else {
                plane.normal
            };
            let is_water = is_water_texture(&tex.name);
            let is_scroll = tex.name.to_ascii_lowercase().starts_with("scroll");
            let rect = rect_map.get(&face_index).copied();

            let mut surf_flags = 0u32;
            if tex.alpha_test {
                surf_flags |= SURF_FLAG_ALPHATEST;
            }
            if is_water {
                surf_flags |= SURF_FLAG_WATER;
            }
            if is_scroll {
                surf_flags |= SURF_FLAG_SCROLL;
            }
            if rect.is_none() {
                surf_flags |= SURF_FLAG_NO_LIGHTMAP;
            }
            let render_mode = if tex.alpha_test {
                RenderMode::AlphaTest
            } else if is_water {
                RenderMode::Transparent
            } else {
                RenderMode::Normal
            };
            let alpha = if is_water { 0.78 } else { 1.0 };
            let tex_w = tex.width.max(1) as f32;
            let tex_h = tex.height.max(1) as f32;
            let base_v = verts.len() as u32;
            let first_index = indices.len() as u32;

            for (&p, &(s, t)) in poly_verts.iter().zip(st_coords.iter()) {
                let world_pos = p + world.origin;
                let lm_uv = if let Some(r) = rect {
                    [
                        (r.atlas_x as f32 + (s / 16.0 - ext_min_s) + 0.5) / atlas_f,
                        (r.atlas_y as f32 + (t / 16.0 - ext_min_t) + 0.5) / atlas_f,
                    ]
                } else {
                    neutral_uv
                };
                verts.push(BspVertex {
                    position: world_pos.to_array(),
                    normal: normal.to_array(),
                    uv: [s / tex_w, t / tex_h],
                    lm_uv,
                    alpha,
                    flags: surf_flags,
                });
            }

            let mut area_vec = Vec3::ZERO;
            for i in 1..(poly_verts.len() - 1) {
                area_vec +=
                    (poly_verts[i] - poly_verts[0]).cross(poly_verts[i + 1] - poly_verts[0]);
            }
            let flip = area_vec.dot(normal) < 0.0;
            for i in 1..(poly_verts.len() as u32 - 1) {
                if flip {
                    indices.extend_from_slice(&[base_v, base_v + i + 1, base_v + i]);
                } else {
                    indices.extend_from_slice(&[base_v, base_v + i, base_v + i + 1]);
                }
            }
            spans[face_index] = Some(WorldFaceSpan {
                face_index,
                texture_index: tex_idx,
                render_mode,
                first_index,
                index_count: (indices.len() as u32) - first_index,
            });
        }
        (verts, indices, spans)
    }

    /// Triangulated `sky`-textured faces (CONTENTS_SKY brush faces) of world model `0`: the faces
    /// [`Self::build_world_face_meshes`] leaves out. The renderer draws them depth-only before
    /// the world so PVS geometry that lies behind a sky roof is occluded and never bleeds
    /// through the skybox (GAP-136). Vertices only carry position and face normal.
    pub fn build_sky_face_mesh(&self) -> (Vec<BspVertex>, Vec<u32>) {
        let mut verts = Vec::new();
        let mut indices = Vec::new();
        let Some(world) = self.models.first() else {
            return (verts, indices);
        };
        let first = world.first_face.max(0) as usize;
        let end = first
            .saturating_add(world.num_faces.max(0) as usize)
            .min(self.faces.len());
        for face in &self.faces[first.min(end)..end] {
            let Some(texinfo) = self.texinfos.get(face.texinfo as usize) else {
                continue;
            };
            let Some(tex) = usize::try_from(texinfo.miptex)
                .ok()
                .and_then(|i| self.textures.get(i))
            else {
                continue;
            };
            if !is_sky_texture(&tex.name) {
                continue;
            }
            let Some((poly_verts, ..)) = face_extents_and_st(
                face,
                texinfo,
                &self.vertices_raw,
                &self.edges,
                &self.surf_edges,
            ) else {
                continue;
            };
            let normal = self.planes.get(face.plane as usize).map_or(Vec3::Z, |p| {
                if face.plane_side != 0 {
                    -p.normal
                } else {
                    p.normal
                }
            });
            let base = verts.len() as u32;
            for p in &poly_verts {
                verts.push(BspVertex {
                    position: (*p + world.origin).to_array(),
                    normal: normal.to_array(),
                    uv: [0.0, 0.0],
                    lm_uv: [0.0, 0.0],
                    alpha: 1.0,
                    flags: SURF_FLAG_NO_LIGHTMAP,
                });
            }
            for i in 1..(poly_verts.len() as u32 - 1) {
                indices.extend_from_slice(&[base, base + i, base + i + 1]);
            }
        }
        (verts, indices)
    }

    /// GoldSrc `R_LightPoint(point)` with vertical node raycast and 4-style lightstyle summation.
    pub fn sample_light_point_styled(&self, point: Vec3, style_values: &[f32; 64]) -> Vec3 {
        let Some(world) = self.models.first() else {
            return Vec3::splat(0.85);
        };
        if let Some(rgb) = self.recursive_light_point(
            world.head_nodes[0],
            point,
            point - Vec3::new(0.0, 0.0, 2048.0),
            style_values,
            0,
        ) {
            return rgb;
        }
        self.sample_light_point(point)
    }

    fn recursive_light_point(
        &self,
        node_idx: i32,
        start: Vec3,
        end: Vec3,
        style_values: &[f32; 64],
        depth: usize,
    ) -> Option<Vec3> {
        if node_idx < 0 || depth > 256 {
            return None;
        }
        let node = self.nodes.get(node_idx as usize)?;
        let plane = self.planes.get(node.plane as usize)?;
        let front = plane.normal.dot(start) - plane.dist;
        let back = plane.normal.dot(end) - plane.dist;
        let side = usize::from(front < 0.0);
        if (back < 0.0) == (front < 0.0) {
            return self.recursive_light_point(
                i32::from(node.children[side]),
                start,
                end,
                style_values,
                depth + 1,
            );
        }
        let frac = (front / (front - back)).clamp(0.0, 1.0);
        let mid = start + (end - start) * frac;
        if let Some(hit) = self.recursive_light_point(
            i32::from(node.children[side]),
            start,
            mid,
            style_values,
            depth + 1,
        ) {
            return Some(hit);
        }

        // Check faces belonging to this split node at intersection `mid`.
        let first = usize::from(node.first_face).min(self.faces.len());
        let count = usize::from(node.num_faces);
        let end_face = first.saturating_add(count).min(self.faces.len());
        for face in &self.faces[first..end_face] {
            if face.lightmap_offset < 0 || face.styles[0] == 255 {
                continue;
            }
            let Some(texinfo) = self.texinfos.get(face.texinfo as usize) else {
                continue;
            };
            if texinfo.flags & 1 != 0 {
                continue;
            }
            let Some((poly, _st, ext_min_s, ext_min_t, lm_w, lm_h)) = face_extents_and_st(
                face,
                texinfo,
                &self.vertices_raw,
                &self.edges,
                &self.surf_edges,
            ) else {
                continue;
            };
            let s = mid.dot(texinfo.s_vec) + texinfo.s_shift;
            let t = mid.dot(texinfo.t_vec) + texinfo.t_shift;
            let ds = s / 16.0 - ext_min_s;
            let dt = t / 16.0 - ext_min_t;
            if ds < -0.5 || dt < -0.5 || ds > lm_w as f32 + 0.5 || dt > lm_h as f32 + 0.5 {
                continue;
            }
            let Some(fplane) = self.planes.get(face.plane as usize) else {
                continue;
            };
            let fnormal = if face.plane_side != 0 {
                -fplane.normal
            } else {
                fplane.normal
            };
            if !point_in_bsp_face(mid, &poly, fnormal) {
                continue;
            }
            let tx = (ds.round() as i32).clamp(0, lm_w as i32 - 1) as usize;
            let ty = (dt.round() as i32).clamp(0, lm_h as i32 - 1) as usize;
            let lm_off = face.lightmap_offset as usize;
            let page_bytes = (lm_w as usize) * (lm_h as usize) * 3;
            let texel = (ty * lm_w as usize + tx) * 3;
            let mut accum = [0u32; 3];
            let mut has_sample = false;
            for (page, &style) in face.styles.iter().enumerate() {
                if style == 255 {
                    break;
                }
                let src = lm_off + page * page_bytes + texel;
                if src + 2 >= self.lighting.len() {
                    break;
                }
                let mul = style_values.get(usize::from(style)).copied().unwrap_or(1.0);
                let scale = lightstyle_f32_to_scale(mul);
                accum[0] += u32::from(self.lighting[src]) * scale;
                accum[1] += u32::from(self.lighting[src + 1]) * scale;
                accum[2] += u32::from(self.lighting[src + 2]) * scale;
                has_sample = true;
            }
            if !has_sample {
                continue;
            }
            return Some(Vec3::new(
                (accum[0] >> 8).min(255) as f32 / 255.0,
                (accum[1] >> 8).min(255) as f32 / 255.0,
                (accum[2] >> 8).min(255) as f32 / 255.0,
            ));
        }

        self.recursive_light_point(
            i32::from(node.children[side ^ 1]),
            mid,
            end,
            style_values,
            depth + 1,
        )
    }

    /// Return (or lazily build and cache) the precomputed spatial hash index of decal-eligible
    /// BSP faces for O(1) cell lookup during combat.
    pub fn decal_spatial_index(&self) -> Arc<DecalSpatialIndex> {
        let key = bsp_decal_fingerprint(self);
        let cache = DECAL_INDEX_CACHE.get_or_init(|| Mutex::new(Vec::new()));
        if let Ok(mut guard) = cache.lock()
            && let Some(pos) = guard.iter().position(|(k, _)| *k == key)
        {
            let entry = guard.remove(pos);
            let arc = Arc::clone(&entry.1);
            guard.push(entry);
            return arc;
        }
        let built = Arc::new(DecalSpatialIndex::build(self));
        if let Ok(mut guard) = cache.lock() {
            if let Some(pos) = guard.iter().position(|(k, _)| *k == key) {
                guard.remove(pos);
            } else if guard.len() >= DECAL_CACHE_MAX_MAPS {
                guard.remove(0);
            }
            guard.push((key, Arc::clone(&built)));
        }
        built
    }

    /// Return BSP face polygons intersecting a sphere around `center` (for decal projection/clipping)
    /// using the precomputed [`DecalSpatialIndex`].
    pub fn query_faces_in_sphere(&self, center: Vec3, radius: f32) -> Vec<DecalFacePoly> {
        self.decal_spatial_index().query_sphere(center, radius)
    }

    /// Sample the lightmap RGB color (`[0.0, 1.0]`) at `point` on a specific BSP `face_index`,
    /// falling back to `None` when the face has no lightmap.
    pub fn sample_face_lightmap_styled(
        &self,
        face_index: usize,
        point: Vec3,
        style_values: &[f32; 64],
    ) -> Option<Vec3> {
        let face = self.faces.get(face_index)?;
        if face.lightmap_offset < 0 || face.styles[0] == 255 {
            return None;
        }
        let texinfo = self.texinfos.get(face.texinfo as usize)?;
        if (texinfo.flags & 1) != 0 {
            return None;
        }
        let (_poly, _st, ext_min_s, ext_min_t, lm_w, lm_h) = face_extents_and_st(
            face,
            texinfo,
            &self.vertices_raw,
            &self.edges,
            &self.surf_edges,
        )?;
        let s = point.dot(texinfo.s_vec) + texinfo.s_shift;
        let t = point.dot(texinfo.t_vec) + texinfo.t_shift;
        let ds = s / 16.0 - ext_min_s;
        let dt = t / 16.0 - ext_min_t;
        let tx = (ds.round() as i32).clamp(0, lm_w as i32 - 1) as usize;
        let ty = (dt.round() as i32).clamp(0, lm_h as i32 - 1) as usize;
        let lm_off = face.lightmap_offset as usize;
        let page_bytes = (lm_w as usize) * (lm_h as usize) * 3;
        let texel = (ty * lm_w as usize + tx) * 3;
        let mut accum = [0u32; 3];
        let mut has_sample = false;
        for (page, &style) in face.styles.iter().enumerate() {
            if style == 255 {
                break;
            }
            let src = lm_off + page * page_bytes + texel;
            if src + 2 >= self.lighting.len() {
                break;
            }
            let mul = style_values.get(usize::from(style)).copied().unwrap_or(1.0);
            let scale = lightstyle_f32_to_scale(mul);
            accum[0] += u32::from(self.lighting[src]) * scale;
            accum[1] += u32::from(self.lighting[src + 1]) * scale;
            accum[2] += u32::from(self.lighting[src + 2]) * scale;
            has_sample = true;
        }
        has_sample.then(|| {
            Vec3::new(
                (accum[0] >> 8).min(255) as f32 / 255.0,
                (accum[1] >> 8).min(255) as f32 / 255.0,
                (accum[2] >> 8).min(255) as f32 / 255.0,
            )
        })
    }
}

fn point_in_bsp_face(p: Vec3, poly: &[Vec3], normal: Vec3) -> bool {
    let mut area_vec = Vec3::ZERO;
    for i in 1..poly.len().saturating_sub(1) {
        area_vec += (poly[i] - poly[0]).cross(poly[i + 1] - poly[0]);
    }
    let sign = if area_vec.dot(normal) < 0.0 {
        -1.0
    } else {
        1.0
    };
    for i in 0..poly.len() {
        let a = poly[i];
        let b = poly[(i + 1) % poly.len()];
        let edge_n = normal.cross(b - a) * sign;
        if (p - a).dot(edge_n) < -1.0 {
            return false;
        }
    }
    true
}

fn parse_wad_list(raw: &str) -> Vec<String> {
    raw.split(';')
        .filter_map(|entry| {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                return None;
            }
            let file = trimmed.rsplit(['\\', '/']).next().unwrap_or(trimmed).trim();
            if file.is_empty() {
                None
            } else {
                Some(file.to_ascii_lowercase())
            }
        })
        .collect()
}

/// Compact 2x2 checkerboard stub (`16` bytes vs `16 KiB` for `64x64`) used for invalid/missing
/// `LUMP_TEXTURES` entries so untrusted BSP lumps cannot amplify small inputs into gigabytes of
/// fallback allocations.
fn compact_fallback_checkerboard(name: &str) -> DecodedTexture {
    const DARK: [u8; 4] = [32, 32, 36, 255];
    const LIGHT: [u8; 4] = [196, 181, 80, 255];
    let mut rgba = Vec::with_capacity(16);
    rgba.extend_from_slice(&DARK);
    rgba.extend_from_slice(&LIGHT);
    rgba.extend_from_slice(&LIGHT);
    rgba.extend_from_slice(&DARK);
    DecodedTexture {
        name: name.to_string(),
        width: 2,
        height: 2,
        rgba,
        alpha_test: false,
    }
}

fn parse_and_resolve_textures(
    tex_lump: &[u8],
    wad_names: &[String],
    vfs: &Vfs,
) -> Vec<DecodedTexture> {
    if tex_lump.len() < 4 {
        return Vec::new();
    }
    let Ok(raw_count) = read_i32(tex_lump, 0) else {
        return Vec::new();
    };
    if raw_count <= 0 {
        return Vec::new();
    }
    // Bound `nummiptex` by the actual offset table size (`(len - 4) / 4`) and a hard cap so
    // untrusted BSP lumps cannot trigger `Vec::with_capacity` OOM or multi-GiB aliased decode
    // bombs (`BSP-4`).
    const MAX_BSP_TEXTURES: usize = 4096;
    const MAX_BSP_DECODED_PIXELS: usize = 32 * 1024 * 1024;
    let max_entries = (tex_lump.len() - 4) / 4;
    let count = (raw_count as usize).min(max_entries).min(MAX_BSP_TEXTURES);

    // Load referenced WADs first, plus common CS/HL fallback WADs.
    let mut loaded_wads: Vec<WadArchive> = Vec::new();
    let mut seen_wads: HashMap<String, ()> = HashMap::new();
    let mut load_wad = |wad_name: &str| {
        let lower = wad_name.to_ascii_lowercase();
        if seen_wads.contains_key(&lower) {
            return;
        }
        seen_wads.insert(lower.clone(), ());
        if let Ok(bytes) = vfs.read_bytes(&lower) {
            match WadArchive::parse(bytes) {
                Ok(archive) => loaded_wads.push(archive),
                Err(err) => warn!(wad = %lower, %err, "Failed to parse WAD3 archive"),
            }
        }
    };

    for w in wad_names {
        load_wad(w);
    }
    for fallback in ["cstrike.wad", "halflife.wad", "liquids.wad", "cs_dust.wad"] {
        load_wad(fallback);
    }

    const MAX_FULL_FALLBACKS: usize = 64;
    let mut full_fallbacks = 0usize;
    let mut decoded_pixels = 0usize;
    let mut textures = Vec::with_capacity(count);
    for i in 0..count {
        let off_pos = 4 + i * 4;
        let Ok(offset) = read_i32(tex_lump, off_pos) else {
            textures.push(compact_fallback_checkerboard("missing"));
            continue;
        };
        let Some(start) = usize::try_from(offset).ok() else {
            textures.push(compact_fallback_checkerboard("missing"));
            continue;
        };
        if start.checked_add(40).is_none_or(|end| end > tex_lump.len()) {
            textures.push(compact_fallback_checkerboard("missing"));
            continue;
        }
        let slice = &tex_lump[start..];
        let name = read_cstr(&slice[0..16]);
        let mip0_off = read_u32(slice, 24).unwrap_or(0);

        if decoded_pixels >= MAX_BSP_DECODED_PIXELS {
            textures.push(compact_fallback_checkerboard(&name));
            continue;
        }

        if mip0_off != 0 {
            // Check declared miptex dimensions against the cumulative pixel budget BEFORE
            // allocating RGBA output (`BSP-4`).
            let w = read_u32(slice, 16).unwrap_or(0) as usize;
            let h = read_u32(slice, 20).unwrap_or(0) as usize;
            let needed = w.saturating_mul(h);
            if needed > 0 && decoded_pixels.saturating_add(needed) > MAX_BSP_DECODED_PIXELS {
                warn!(texture = %name, w, h, "BSP decoded texture pixel budget exceeded");
                textures.push(compact_fallback_checkerboard(&name));
                continue;
            }
            // Embedded texture inside BSP
            match decode_miptex(slice) {
                Ok(tex) => {
                    decoded_pixels = decoded_pixels
                        .saturating_add((tex.width as usize).saturating_mul(tex.height as usize));
                    textures.push(tex);
                    continue;
                }
                Err(err) => {
                    warn!(texture = %name, %err, "Failed to decode embedded BSP texture");
                }
            }
        }

        // External texture: look up in loaded WAD archives
        let mut resolved = None;
        for wad in &loaded_wads {
            if let Ok(Some(tex)) = wad.decode_texture(&name) {
                resolved = Some(tex);
                break;
            }
        }

        // Last resort: scan any other WADs in VFS root if not found yet
        if resolved.is_none() && !is_tool_texture(&name) {
            for wad_file in vfs.list_dir("", Some("wad")) {
                if seen_wads.contains_key(&wad_file) {
                    continue;
                }
                seen_wads.insert(wad_file.clone(), ());
                if let Ok(bytes) = vfs.read_bytes(&wad_file)
                    && let Ok(archive) = WadArchive::parse(bytes)
                {
                    if let Ok(Some(tex)) = archive.decode_texture(&name) {
                        resolved = Some(tex);
                    }
                    loaded_wads.push(archive);
                    if resolved.is_some() {
                        break;
                    }
                }
            }
        }

        if let Some(tex) = resolved {
            let px = (tex.width as usize).saturating_mul(tex.height as usize);
            if decoded_pixels.saturating_add(px) <= MAX_BSP_DECODED_PIXELS {
                decoded_pixels = decoded_pixels.saturating_add(px);
                textures.push(tex);
            } else {
                textures.push(compact_fallback_checkerboard(&name));
            }
        } else {
            textures.push(if full_fallbacks < MAX_FULL_FALLBACKS {
                full_fallbacks += 1;
                fallback_checkerboard(&name)
            } else {
                compact_fallback_checkerboard(&name)
            });
        }
    }

    textures
}

fn is_tool_texture(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "sky" | "aaatrigger" | "clip" | "origin" | "hint" | "skip" | "null" | "bevel"
    )
}

fn is_sky_texture(name: &str) -> bool {
    name.eq_ignore_ascii_case("sky")
}

fn is_water_texture(name: &str) -> bool {
    name.starts_with('!') || name.starts_with('*')
}

struct ShelfPacker {
    width: u32,
    height: u32,
    cursor_x: u32,
    cursor_y: u32,
    shelf_h: u32,
    rgba: Vec<u8>,
}

impl ShelfPacker {
    fn new(width: u32, height: u32) -> Self {
        let mut rgba = vec![255u8; (width * height * 4) as usize];
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Self {
            width,
            height,
            cursor_x: 0,
            cursor_y: 0,
            shelf_h: 0,
            rgba,
        }
    }

    fn alloc_rect(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        let pw = w + 2;
        let ph = h + 2;
        if pw > self.width || ph > self.height {
            return None;
        }
        if self.cursor_x + pw > self.width {
            self.cursor_x = 0;
            self.cursor_y += self.shelf_h;
            self.shelf_h = 0;
        }
        if self.cursor_y + ph > self.height {
            return None;
        }
        let ox = self.cursor_x;
        let oy = self.cursor_y;
        self.cursor_x += pw;
        self.shelf_h = self.shelf_h.max(ph);
        Some((ox, oy))
    }

    /// Allocate a `(w + 2) x (h + 2)` padded slot and copy RGB luxels with 1px clamped border.
    /// Returns top-left `(inner_x, inner_y)` of the `w x h` content inside the atlas.
    fn pack_rgb(&mut self, w: u32, h: u32, rgb: &[u8]) -> Option<(u32, u32)> {
        let (ox, oy) = self.alloc_rect(w, h)?;
        let pw = w + 2;
        let ph = h + 2;

        // Fill padded rectangle by clamping coordinates into [0..w-1, 0..h-1]
        for py in 0..ph {
            let sy = py.saturating_sub(1).min(h - 1);
            for px in 0..pw {
                let sx = px.saturating_sub(1).min(w - 1);
                let src = ((sy * w + sx) * 3) as usize;
                let dst = (((oy + py) * self.width + (ox + px)) * 4) as usize;
                if src + 2 < rgb.len() && dst + 3 < self.rgba.len() {
                    self.rgba[dst] = rgb[src];
                    self.rgba[dst + 1] = rgb[src + 1];
                    self.rgba[dst + 2] = rgb[src + 2];
                    self.rgba[dst + 3] = 255;
                }
            }
        }

        Some((ox + 1, oy + 1))
    }
}

struct BrushDrawInfo {
    model_index: usize,
    dynamic_tag: usize,
    origin: Vec3,
    render_mode: RenderMode,
    alpha: f32,
}

fn collect_brush_draw_models(entities: &[Entity], models: &[BspModel]) -> Vec<BrushDrawInfo> {
    let mut draw_models = Vec::new();
    if !models.is_empty() {
        draw_models.push(BrushDrawInfo {
            model_index: 0,
            dynamic_tag: 0,
            origin: Vec3::ZERO,
            render_mode: RenderMode::Normal,
            alpha: 1.0,
        });
    }

    // BSP-4: deduplicate `*N` submodels and bound draw_models so malicious LUMP_ENTITIES
    // aliasing one large submodel thousands of times cannot OOM geometry/decal builders.
    const MAX_BRUSH_DRAW_MODELS: usize = 2048;
    let mut seen_submodels = std::collections::HashSet::new();
    for ent in entities {
        if draw_models.len() >= MAX_BRUSH_DRAW_MODELS {
            break;
        }
        let Some(model_str) = ent.get("model") else {
            continue;
        };
        let Some(idx_str) = model_str.strip_prefix('*') else {
            continue;
        };
        let Ok(model_index) = idx_str.parse::<usize>() else {
            continue;
        };
        if model_index == 0 || model_index >= models.len() {
            continue;
        }

        // Skip invisible trigger/zone/clip brush entities
        let cls = ent.classname();
        if cls.starts_with("trigger_")
            || cls == "func_buyzone"
            || cls == "func_bomb_target"
            || cls == "func_hostage_rescue"
            || cls == "func_escapezone"
            || cls == "func_vip_safetyzone"
            || cls == "func_ladder"
            || cls == "func_friction"
            || cls == "env_sound"
        {
            continue;
        }
        if !seen_submodels.insert(model_index) {
            continue;
        }

        let raw_mode = ent.get_i32("rendermode").unwrap_or(0);
        let raw_amt = ent.get_f32("renderamt").unwrap_or(255.0).clamp(0.0, 255.0);
        // GAP-135: `renderamt == 0` submodels are kept. The networked renderamt (env_render,
        // fades) decides per frame whether they are visible; the geometry must exist to reveal.
        let (render_mode, alpha) = match raw_mode {
            2 | 1 => (RenderMode::Transparent, raw_amt / 255.0),
            4 => (RenderMode::AlphaTest, 1.0),
            5 => (RenderMode::Additive, raw_amt / 255.0),
            _ => (RenderMode::Normal, 1.0),
        };

        // GAP-135: every `*N` brush entity owns its submodel batches (`dynamic_tag = N`) and is
        // drawn through the networked entity transform; none is merged into model 0, whose
        // mesh `r_vis` replaces with the PVS-culled world faces.
        let origin = ent.get_vec3("origin").unwrap_or(Vec3::ZERO);
        draw_models.push(BrushDrawInfo {
            model_index,
            dynamic_tag: model_index,
            origin,
            render_mode,
            alpha,
        });
    }
    draw_models
}

type FaceExtents = (Vec<Vec3>, Vec<(f32, f32)>, f32, f32, u32, u32);

fn face_extents_and_st(
    face: &Face,
    texinfo: &TexInfo,
    vertices_raw: &[Vec3],
    edges: &[[u16; 2]],
    surf_edges: &[i32],
) -> Option<FaceExtents> {
    let num_edges = face.num_edges as usize;
    if num_edges < 3 || face.first_edge < 0 {
        return None;
    }
    let fe = face.first_edge as usize;
    if fe.saturating_add(num_edges) > surf_edges.len() {
        return None;
    }

    let mut poly_verts = Vec::with_capacity(num_edges);
    for &se in &surf_edges[fe..fe + num_edges] {
        let v_idx = if se >= 0 {
            edges.get(se as usize).map(|e| e[0] as usize)
        } else {
            // BSP-5: `unsigned_abs` avoids debug overflow on `i32::MIN`.
            edges.get(se.unsigned_abs() as usize).map(|e| e[1] as usize)
        };
        let pos = v_idx.and_then(|idx| vertices_raw.get(idx).copied())?;
        if !pos.is_finite() {
            return None;
        }
        poly_verts.push(pos);
    }
    if poly_verts.len() < 3 {
        return None;
    }

    let mut st_coords = Vec::with_capacity(poly_verts.len());
    let mut min_s = f32::INFINITY;
    let mut max_s = f32::NEG_INFINITY;
    let mut min_t = f32::INFINITY;
    let mut max_t = f32::NEG_INFINITY;
    for &p in &poly_verts {
        let s = p.dot(texinfo.s_vec) + texinfo.s_shift;
        let t = p.dot(texinfo.t_vec) + texinfo.t_shift;
        if !s.is_finite() || !t.is_finite() {
            return None;
        }
        min_s = min_s.min(s);
        max_s = max_s.max(s);
        min_t = min_t.min(t);
        max_t = max_t.max(t);
        st_coords.push((s, t));
    }

    let ext_min_s = (min_s / 16.0).floor();
    let ext_max_s = (max_s / 16.0).ceil();
    let ext_min_t = (min_t / 16.0).floor();
    let ext_max_t = (max_t / 16.0).ceil();
    // BSP-5: `saturating_add` avoids debug overflow when `ext_max - ext_min >= i32::MAX as f32`.
    let lm_w = ((ext_max_s - ext_min_s) as i32)
        .saturating_add(1)
        .clamp(1, 256) as u32;
    let lm_h = ((ext_max_t - ext_min_t) as i32)
        .saturating_add(1)
        .clamp(1, 256) as u32;
    Some((poly_verts, st_coords, ext_min_s, ext_min_t, lm_w, lm_h))
}

#[allow(clippy::too_many_arguments)]
fn build_render_geometry(
    entities: &[Entity],
    planes: &[Plane],
    vertices_raw: &[Vec3],
    texinfos: &[TexInfo],
    faces: &[Face],
    lighting: &[u8],
    edges: &[[u16; 2]],
    surf_edges: &[i32],
    models: &[BspModel],
    textures: &[DecodedTexture],
) -> (LightmapAtlas, Vec<BspVertex>, Vec<u32>, Vec<RenderBatch>) {
    let draw_models = collect_brush_draw_models(entities, models);
    let random_tiles = RandomTileTable::from_textures(textures);
    let default_tables = GammaTables::default();
    let default_lightscale = default_tables.lightscale(false);
    let default_style_scale = lightstyle_f32_to_scale(1.0);

    let mut packer = ShelfPacker::new(LIGHTMAP_ATLAS_SIZE, LIGHTMAP_ATLAS_SIZE);
    let mut packed_faces = 0usize;

    let neutral_rgb = [255u8; 2 * 2 * 3];
    let neutral_slot = packer.pack_rgb(2, 2, &neutral_rgb).unwrap_or((1, 1));
    let neutral_uv = [
        (neutral_slot.0 as f32 + 1.0) / LIGHTMAP_ATLAS_SIZE as f32,
        (neutral_slot.1 as f32 + 1.0) / LIGHTMAP_ATLAS_SIZE as f32,
    ];

    // Group triangles by (render_mode_rank, dynamic_tag, texture_index) for minimal draw calls
    // while keeping breakables & doors independently togglable/movable!
    type BucketKey = (u8, usize, usize);
    let mut buckets: HashMap<BucketKey, (RenderMode, Vec<BspVertex>, Vec<u32>)> = HashMap::new();

    for brush in &draw_models {
        let model = &models[brush.model_index];
        // BSP-1: clamp `first` so `first > faces.len()` never panics with start > end.
        let first = (model.first_face.max(0) as usize).min(faces.len());
        let count = model.num_faces.max(0) as usize;
        let end = first.saturating_add(count).min(faces.len());

        for face in &faces[first..end] {
            let Some(texinfo) = texinfos.get(face.texinfo as usize) else {
                continue;
            };
            if texinfo.miptex < 0 || (texinfo.miptex as usize) >= textures.len() {
                continue;
            }
            let base_tex_idx = texinfo.miptex as usize;
            if is_sky_texture(&textures[base_tex_idx].name)
                || is_tool_texture(&textures[base_tex_idx].name)
            {
                continue;
            }

            let Some((poly_verts, st_coords, ext_min_s, ext_min_t, lm_w, lm_h)) =
                face_extents_and_st(face, texinfo, vertices_raw, edges, surf_edges)
            else {
                continue;
            };
            let tex_idx = random_tiles.resolve(base_tex_idx, textures, ext_min_s, ext_min_t);
            let tex = &textures[tex_idx];

            let Some(plane) = planes.get(face.plane as usize) else {
                continue;
            };
            let normal = if face.plane_side != 0 {
                -plane.normal
            } else {
                plane.normal
            };

            let is_water = is_water_texture(&tex.name);
            let is_scroll = tex.name.to_ascii_lowercase().starts_with("scroll");
            let alpha_test = tex.alpha_test || brush.render_mode == RenderMode::AlphaTest;

            let has_lightmap = !is_water
                && face.lightmap_offset >= 0
                && face.styles[0] != 255
                && (texinfo.flags & 1) == 0;

            let packed_slot = if has_lightmap {
                let lm_off = face.lightmap_offset as usize;
                let luxel_count = (lm_w as usize) * (lm_h as usize);
                let byte_len = luxel_count * 3;
                if lm_off.saturating_add(byte_len) <= lighting.len() {
                    let mut blocklights = vec![0u32; luxel_count * 3];
                    for (page, &style) in face.styles.iter().enumerate() {
                        if style == 255 {
                            break;
                        }
                        let page_off = lm_off + page * byte_len;
                        if page_off + byte_len > lighting.len() {
                            break;
                        }
                        for i in 0..luxel_count {
                            let src = page_off + i * 3;
                            blocklights[i * 3] += u32::from(lighting[src]) * default_style_scale;
                            blocklights[i * 3 + 1] +=
                                u32::from(lighting[src + 1]) * default_style_scale;
                            blocklights[i * 3 + 2] +=
                                u32::from(lighting[src + 2]) * default_style_scale;
                        }
                    }
                    let mut lm_rgb = Vec::with_capacity(byte_len);
                    for i in 0..luxel_count {
                        let px = build_lightmap_pixel(
                            [
                                blocklights[i * 3],
                                blocklights[i * 3 + 1],
                                blocklights[i * 3 + 2],
                            ],
                            default_lightscale,
                            &default_tables,
                        );
                        lm_rgb.extend_from_slice(&px[..3]);
                    }
                    let slot = packer.pack_rgb(lm_w, lm_h, &lm_rgb);
                    if slot.is_some() {
                        packed_faces += 1;
                    }
                    slot
                } else {
                    None
                }
            } else {
                None
            };

            let mut surf_flags = 0u32;
            if alpha_test {
                surf_flags |= SURF_FLAG_ALPHATEST;
            }
            if is_water {
                surf_flags |= SURF_FLAG_WATER;
            }
            if packed_slot.is_none() {
                surf_flags |= SURF_FLAG_NO_LIGHTMAP;
            }
            if is_scroll {
                surf_flags |= SURF_FLAG_SCROLL;
            }

            let effective_mode = match brush.render_mode {
                RenderMode::Additive => RenderMode::Additive,
                RenderMode::Transparent => RenderMode::Transparent,
                RenderMode::AlphaTest => RenderMode::AlphaTest,
                RenderMode::Normal => {
                    if alpha_test {
                        RenderMode::AlphaTest
                    } else if is_water {
                        RenderMode::Transparent
                    } else {
                        RenderMode::Normal
                    }
                }
            };
            let mode_rank = match effective_mode {
                RenderMode::Normal => 0,
                RenderMode::AlphaTest => 1,
                RenderMode::Transparent => 2,
                RenderMode::Additive => 3,
            };

            let alpha = if is_water && brush.render_mode == RenderMode::Normal {
                0.78
            } else {
                brush.alpha
            };

            let entry = buckets
                .entry((mode_rank, brush.dynamic_tag, tex_idx))
                .or_insert_with(|| (effective_mode, Vec::new(), Vec::new()));

            let base_v = entry.1.len() as u32;
            let tex_w = tex.width.max(1) as f32;
            let tex_h = tex.height.max(1) as f32;
            let atlas_f = LIGHTMAP_ATLAS_SIZE as f32;

            for (&p, &(s, t)) in poly_verts.iter().zip(st_coords.iter()) {
                // Brush submodels are drawn through the entity transform, which already carries
                // the networked `origin`; adding the `origin` key here as well would apply it
                // twice. (`dmodel_t.origin` is zero in compiled GoldSrc maps and origin-brush
                // geometry is pre-centered.)
                let world_pos = p + model.origin;
                let lm_uv = if let Some((ax, ay)) = packed_slot {
                    let lu = (ax as f32 + (s / 16.0 - ext_min_s) + 0.5) / atlas_f;
                    let lv = (ay as f32 + (t / 16.0 - ext_min_t) + 0.5) / atlas_f;
                    [lu, lv]
                } else {
                    neutral_uv
                };
                entry.1.push(BspVertex {
                    position: world_pos.to_array(),
                    normal: normal.to_array(),
                    uv: [s / tex_w, t / tex_h],
                    lm_uv,
                    alpha,
                    flags: surf_flags,
                });
            }

            // Ensure CCW winding relative to the BSP face normal!
            // Sum cross products across the entire fan so collinear T-junction vertices
            // inserted by hlbsp/zhlt along an edge never produce a zero cross product.
            let mut area_vec = Vec3::ZERO;
            for i in 1..(poly_verts.len() - 1) {
                let e1 = poly_verts[i] - poly_verts[0];
                let e2 = poly_verts[i + 1] - poly_verts[0];
                area_vec += e1.cross(e2);
            }
            let flip = area_vec.dot(normal) < 0.0;

            for i in 1..(poly_verts.len() as u32 - 1) {
                if flip {
                    entry.2.push(base_v);
                    entry.2.push(base_v + i + 1);
                    entry.2.push(base_v + i);
                } else {
                    entry.2.push(base_v);
                    entry.2.push(base_v + i);
                    entry.2.push(base_v + i + 1);
                }
            }
        }
    }

    // Flatten buckets sorted by (render_mode_rank, texture_index) so opaque draws before transparent
    let mut keys: Vec<BucketKey> = buckets.keys().copied().collect();
    keys.sort_unstable();

    let mut all_vertices = Vec::new();
    let mut all_indices = Vec::new();
    let mut batches = Vec::with_capacity(keys.len());

    for key in keys {
        let Some((render_mode, verts, inds)) = buckets.remove(&key) else {
            continue;
        };
        if inds.is_empty() {
            continue;
        }
        let vertex_offset = all_vertices.len() as u32;
        let first_index = all_indices.len() as u32;
        all_vertices.extend(verts);
        all_indices.extend(inds.into_iter().map(|idx| idx + vertex_offset));
        batches.push(RenderBatch {
            texture_index: key.2,
            render_mode,
            model_index: key.1,
            first_index,
            index_count: (all_indices.len() as u32) - first_index,
        });
    }

    let atlas = LightmapAtlas {
        width: LIGHTMAP_ATLAS_SIZE,
        height: LIGHTMAP_ATLAS_SIZE,
        rgba: packer.rgba,
        packed_faces,
    };

    (atlas, all_vertices, all_indices, batches)
}

fn extract_spawns(entities: &[Entity]) -> Vec<SpawnPoint> {
    let mut spawns = Vec::new();
    for ent in entities {
        let team = match ent.classname() {
            "info_player_start" => SpawnTeam::CounterTerrorist,
            "info_player_deathmatch" => SpawnTeam::Terrorist,
            _ => continue,
        };
        let Some(position) = ent.get_vec3("origin") else {
            continue;
        };
        let yaw_deg = ent
            .get_vec3("angles")
            .map(|a| a.y)
            .or_else(|| ent.get_f32("angle"))
            .unwrap_or(0.0);
        spawns.push(SpawnPoint {
            position,
            yaw_deg,
            team,
        });
    }
    spawns
}

fn extract_hostage_spawns(entities: &[Entity]) -> Vec<(Vec3, f32)> {
    let mut out = Vec::new();
    for ent in entities {
        if ent.classname() != "hostage_entity" {
            continue;
        }
        let Some(pos) = ent.get_vec3("origin") else {
            continue;
        };
        let yaw = ent
            .get_vec3("angles")
            .map(|a| a.y)
            .or_else(|| ent.get_f32("angle"))
            .unwrap_or(0.0);
        out.push((pos, yaw));
    }
    out
}

fn extract_brush_entities(entities: &[Entity], models: &[BspModel]) -> Vec<BrushEntity> {
    let mut out = Vec::new();
    const MAX_BRUSH_ENTITIES: usize = 2048;
    let mut seen_submodels = std::collections::HashSet::new();
    for ent in entities {
        if out.len() >= MAX_BRUSH_ENTITIES {
            break;
        }
        let Some(model_str) = ent.get("model") else {
            continue;
        };
        let Some(idx_str) = model_str.strip_prefix('*') else {
            continue;
        };
        let Ok(model_index) = idx_str.parse::<usize>() else {
            continue;
        };
        if model_index == 0 || model_index >= models.len() || !seen_submodels.insert(model_index) {
            continue;
        }
        let m = &models[model_index];
        let origin = ent.get_vec3("origin").unwrap_or(Vec3::ZERO) + m.origin;
        let mins = m.mins + origin;
        let maxs = m.maxs + origin;
        let cls = ent.classname();

        let kind = match cls {
            "func_ladder" => BrushVolumeKind::Ladder,
            "func_buyzone" => {
                let team = match ent.get_i32("team") {
                    Some(1) => Some(SpawnTeam::Terrorist),
                    Some(2) => Some(SpawnTeam::CounterTerrorist),
                    _ => None,
                };
                BrushVolumeKind::BuyZone { team }
            }
            "func_bomb_target" => BrushVolumeKind::BombTarget,
            "func_hostage_rescue" => BrushVolumeKind::HostageRescue,
            "func_breakable" => {
                let health = ent.get_f32("health").unwrap_or(50.0).max(1.0);
                let material = ent.get_i32("material").unwrap_or(0);
                BrushVolumeKind::Breakable { health, material }
            }
            "func_door" | "func_door_rotating" => {
                let speed = ent.get_f32("speed").unwrap_or(100.0).max(20.0);
                let lip = ent.get_f32("lip").unwrap_or(8.0);
                let wait = ent.get_f32("wait").unwrap_or(4.0);
                let yaw = ent
                    .get_vec3("angles")
                    .map(|a| a.y)
                    .or_else(|| ent.get_f32("angle"))
                    .unwrap_or(0.0);
                let move_dir = if (yaw - (-1.0)).abs() < 0.1 {
                    Vec3::Z
                } else if (yaw - (-2.0)).abs() < 0.1 {
                    -Vec3::Z
                } else {
                    let r = yaw.to_radians();
                    Vec3::new(r.cos(), r.sin(), 0.0)
                };
                BrushVolumeKind::Door {
                    speed,
                    lip,
                    move_dir,
                    wait,
                    rotating: cls == "func_door_rotating",
                }
            }
            "func_wall" | "func_pushable" | "func_button" | "func_plat" | "func_train" => {
                BrushVolumeKind::Solid
            }
            _ => continue,
        };

        out.push(BrushEntity {
            classname: cls.to_string(),
            model_index,
            origin,
            mins,
            maxs,
            kind,
        });
    }
    out
}

/// Parse BSP `LUMP_ENTITIES` blocks (`{ "key" "value" ... }`).
pub fn parse_entities(input: &str) -> Vec<Entity> {
    let mut entities = Vec::new();
    let mut current: Option<Vec<(String, String)>> = None;
    let mut chars = input.chars().peekable();

    while let Some(&ch) = chars.peek() {
        match ch {
            '{' => {
                chars.next();
                current = Some(Vec::new());
            }
            '}' => {
                chars.next();
                if let Some(pairs) = current.take() {
                    entities.push(Entity { properties: pairs });
                }
            }
            '"' => {
                let key = read_quoted(&mut chars);
                skip_ws(&mut chars);
                if chars.peek() == Some(&'"') {
                    let val = read_quoted(&mut chars);
                    if let Some(ref mut pairs) = current {
                        pairs.push((key.to_ascii_lowercase(), val));
                    }
                }
            }
            _ => {
                chars.next();
            }
        }
    }

    entities
}

fn skip_ws(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else {
            break;
        }
    }
}

fn read_quoted(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> String {
    let mut out = String::new();
    if chars.peek() == Some(&'"') {
        chars.next();
    }
    for ch in chars.by_ref() {
        if ch == '"' {
            break;
        }
        out.push(ch);
    }
    out
}

fn parse_planes(data: &[u8]) -> Result<Vec<Plane>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 20);
    for chunk in data.as_chunks::<20>().0 {
        out.push(Plane {
            normal: Vec3::new(
                read_f32(chunk, 0)?,
                read_f32(chunk, 4)?,
                read_f32(chunk, 8)?,
            ),
            dist: read_f32(chunk, 12)?,
            plane_type: read_i32(chunk, 16)?,
        });
    }
    Ok(out)
}

fn parse_vertices(data: &[u8]) -> Result<Vec<Vec3>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 12);
    for chunk in data.as_chunks::<12>().0 {
        out.push(Vec3::new(
            read_f32(chunk, 0)?,
            read_f32(chunk, 4)?,
            read_f32(chunk, 8)?,
        ));
    }
    Ok(out)
}

fn parse_nodes(data: &[u8]) -> Result<Vec<Node>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 24);
    for chunk in data.as_chunks::<24>().0 {
        out.push(Node {
            plane: read_u32(chunk, 0)?,
            children: [read_i16(chunk, 4)?, read_i16(chunk, 6)?],
            mins: [
                read_i16(chunk, 8)?,
                read_i16(chunk, 10)?,
                read_i16(chunk, 12)?,
            ],
            maxs: [
                read_i16(chunk, 14)?,
                read_i16(chunk, 16)?,
                read_i16(chunk, 18)?,
            ],
            first_face: read_u16(chunk, 20)?,
            num_faces: read_u16(chunk, 22)?,
        });
    }
    Ok(out)
}

fn parse_texinfos(data: &[u8]) -> Result<Vec<TexInfo>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 40);
    for chunk in data.as_chunks::<40>().0 {
        out.push(TexInfo {
            s_vec: Vec3::new(
                read_f32(chunk, 0)?,
                read_f32(chunk, 4)?,
                read_f32(chunk, 8)?,
            ),
            s_shift: read_f32(chunk, 12)?,
            t_vec: Vec3::new(
                read_f32(chunk, 16)?,
                read_f32(chunk, 20)?,
                read_f32(chunk, 24)?,
            ),
            t_shift: read_f32(chunk, 28)?,
            miptex: read_i32(chunk, 32)?,
            flags: read_i32(chunk, 36)?,
        });
    }
    Ok(out)
}

fn parse_faces(data: &[u8]) -> Result<Vec<Face>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 20);
    for chunk in data.as_chunks::<20>().0 {
        out.push(Face {
            plane: read_u16(chunk, 0)?,
            plane_side: read_u16(chunk, 2)?,
            first_edge: read_i32(chunk, 4)?,
            num_edges: read_u16(chunk, 8)?,
            texinfo: read_u16(chunk, 10)?,
            styles: [chunk[12], chunk[13], chunk[14], chunk[15]],
            lightmap_offset: read_i32(chunk, 16)?,
        });
    }
    Ok(out)
}

fn parse_clipnodes(data: &[u8]) -> Result<Vec<ClipNode>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 8);
    for chunk in data.as_chunks::<8>().0 {
        out.push(ClipNode {
            plane: read_i32(chunk, 0)?,
            children: [read_i16(chunk, 4)?, read_i16(chunk, 6)?],
        });
    }
    Ok(out)
}

fn parse_leafs(data: &[u8]) -> Result<Vec<Leaf>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 28);
    for chunk in data.as_chunks::<28>().0 {
        out.push(Leaf {
            contents: read_i32(chunk, 0)?,
            vis_offset: read_i32(chunk, 4)?,
            mins: [
                read_i16(chunk, 8)?,
                read_i16(chunk, 10)?,
                read_i16(chunk, 12)?,
            ],
            maxs: [
                read_i16(chunk, 14)?,
                read_i16(chunk, 16)?,
                read_i16(chunk, 18)?,
            ],
            first_mark_surface: read_u16(chunk, 20)?,
            num_mark_surfaces: read_u16(chunk, 22)?,
            ambient_levels: [chunk[24], chunk[25], chunk[26], chunk[27]],
        });
    }
    Ok(out)
}

fn parse_u16_vec(data: &[u8]) -> Result<Vec<u16>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 2);
    for chunk in data.as_chunks::<2>().0 {
        out.push(read_u16(chunk, 0)?);
    }
    Ok(out)
}

fn parse_edges(data: &[u8]) -> Result<Vec<[u16; 2]>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 4);
    for chunk in data.as_chunks::<4>().0 {
        out.push([read_u16(chunk, 0)?, read_u16(chunk, 2)?]);
    }
    Ok(out)
}

fn parse_i32_vec(data: &[u8]) -> Result<Vec<i32>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 4);
    for chunk in data.as_chunks::<4>().0 {
        out.push(read_i32(chunk, 0)?);
    }
    Ok(out)
}

fn parse_models(data: &[u8]) -> Result<Vec<BspModel>, BspError> {
    let mut out = Vec::with_capacity(data.len() / 64);
    for chunk in data.as_chunks::<64>().0 {
        out.push(BspModel {
            mins: Vec3::new(
                read_f32(chunk, 0)?,
                read_f32(chunk, 4)?,
                read_f32(chunk, 8)?,
            ),
            maxs: Vec3::new(
                read_f32(chunk, 12)?,
                read_f32(chunk, 16)?,
                read_f32(chunk, 20)?,
            ),
            origin: Vec3::new(
                read_f32(chunk, 24)?,
                read_f32(chunk, 28)?,
                read_f32(chunk, 32)?,
            ),
            head_nodes: [
                read_i32(chunk, 36)?,
                read_i32(chunk, 40)?,
                read_i32(chunk, 44)?,
                read_i32(chunk, 48)?,
            ],
            vis_leafs: read_i32(chunk, 52)?,
            first_face: read_i32(chunk, 56)?,
            num_faces: read_i32(chunk, 60)?,
        });
    }
    Ok(out)
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, BspError> {
    let arr: [u8; 2] = bytes
        .get(offset..offset + 2)
        .ok_or(BspError::Truncated("u16"))?
        .try_into()
        .map_err(|_| BspError::Truncated("u16"))?;
    Ok(u16::from_le_bytes(arr))
}

fn read_i16(bytes: &[u8], offset: usize) -> Result<i16, BspError> {
    let arr: [u8; 2] = bytes
        .get(offset..offset + 2)
        .ok_or(BspError::Truncated("i16"))?
        .try_into()
        .map_err(|_| BspError::Truncated("i16"))?;
    Ok(i16::from_le_bytes(arr))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, BspError> {
    let arr: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(BspError::Truncated("u32"))?
        .try_into()
        .map_err(|_| BspError::Truncated("u32"))?;
    Ok(u32::from_le_bytes(arr))
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, BspError> {
    let arr: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(BspError::Truncated("i32"))?
        .try_into()
        .map_err(|_| BspError::Truncated("i32"))?;
    Ok(i32::from_le_bytes(arr))
}

fn read_f32(bytes: &[u8], offset: usize) -> Result<f32, BspError> {
    let arr: [u8; 4] = bytes
        .get(offset..offset + 4)
        .ok_or(BspError::Truncated("f32"))?
        .try_into()
        .map_err(|_| BspError::Truncated("f32"))?;
    Ok(f32::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    #[test]
    fn gap_087_entity_lump_keeps_repeated_keys_in_file_order() {
        let ents = super::parse_entities(
            "{ \"classname\" \"game_player_equip\" \"weapon_ak47\" \"1\" \"Weapon_AK47\" \"2\" \"origin\" \"1 2 3\" }
{ \"classname\" \"worldspawn\" }",
        );
        assert_eq!(ents.len(), 2);
        let keys: Vec<&str> = ents[0].properties.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["classname", "weapon_ak47", "weapon_ak47", "origin"]);
        assert_eq!(
            ents[0].get_all("weapon_ak47").collect::<Vec<_>>(),
            ["1", "2"]
        );
        assert_eq!(
            ents[0].get("weapon_ak47"),
            Some("2"),
            "the last pair wins for `get`"
        );
        assert_eq!(ents[0].classname(), "game_player_equip");
        let mut e = ents[0].clone();
        e.set("weapon_ak47", "9");
        assert_eq!(e.get_all("weapon_ak47").collect::<Vec<_>>(), ["1", "9"]);
        e.set("new_key", "x");
        assert_eq!(e.get("new_key"), Some("x"));
    }

    use super::*;

    #[test]
    fn gap_141_texture_anim_steps_at_10hz() {
        let tex = |name: &str| DecodedTexture {
            name: name.to_string(),
            width: 16,
            height: 16,
            rgba: vec![0; 16 * 16 * 4],
            alpha_test: false,
        };
        let table = TextureAnimTable::from_textures(&[
            tex("+0button"),
            tex("+1button"),
            tex("+abutton"),
            tex("+bbutton"),
            tex("wall"),
        ]);
        // GoldSrc steps `(int)(time * 10)`: 0.0s -> +0button, 0.15s -> +1button
        assert_eq!(table.resolve(0, 0.0, 0.0), 0);
        assert_eq!(table.resolve(0, 0.15, 0.0), 1);
        assert_eq!(table.resolve(0, 0.25, 0.0), 0);
        // Non-zero entity frame switches to +A/+B chain
        assert_eq!(table.resolve(0, 0.0, 1.0), 2);
        assert_eq!(table.resolve(0, 0.15, 1.0), 3);
        // Plain texture unchanged
        assert_eq!(table.resolve(4, 0.5, 1.0), 4);
    }

    fn gap_127_fixture(classes: &[(&str, &str)]) -> (Vec<BspVertex>, Vec<RenderBatch>, usize) {
        let mut entities = vec![Entity {
            properties: vec![("classname".to_string(), "worldspawn".to_string())],
        }];
        let mut models = Vec::new();
        let mut faces = Vec::new();
        // Model 0 (world) plus one single-face submodel per entity.
        for i in 0..=classes.len() {
            models.push(BspModel {
                mins: Vec3::ZERO,
                maxs: Vec3::ZERO,
                origin: Vec3::ZERO,
                head_nodes: [0; 4],
                vis_leafs: 0,
                first_face: i as i32,
                num_faces: 1,
            });
            faces.push(Face {
                plane: 0,
                plane_side: 0,
                first_edge: 0,
                num_edges: 3,
                texinfo: 0,
                styles: [255; 4],
                lightmap_offset: -1,
            });
        }
        for (i, (cls, origin)) in classes.iter().enumerate() {
            entities.push(Entity {
                properties: vec![
                    ("classname".to_string(), cls.to_string()),
                    ("model".to_string(), format!("*{}", i + 1)),
                    ("origin".to_string(), origin.to_string()),
                ],
            });
        }
        let planes = vec![Plane {
            normal: Vec3::Z,
            dist: 0.0,
            plane_type: 2,
        }];
        let verts = vec![
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 16.0, 0.0),
            Vec3::new(16.0, 0.0, 0.0),
        ];
        let texinfos = vec![TexInfo {
            s_vec: Vec3::X,
            s_shift: 0.0,
            t_vec: Vec3::Y,
            t_shift: 0.0,
            miptex: 0,
            flags: 0,
        }];
        let edges = vec![[0u16, 0], [0, 1], [1, 2], [2, 0]];
        let surf_edges = vec![1, 2, 3];
        let textures = vec![DecodedTexture {
            name: "wall".to_string(),
            width: 16,
            height: 16,
            rgba: vec![255; 16 * 16 * 4],
            alpha_test: false,
        }];
        let n_models = models.len();
        let (_, v, _, b) = build_render_geometry(
            &entities,
            &planes,
            &verts,
            &texinfos,
            &faces,
            &[],
            &edges,
            &surf_edges,
            &models,
            &textures,
        );
        (v, b, n_models)
    }

    #[test]
    fn gap_127_dynamic_brush_classes_are_not_baked_at_spawn_origin() {
        let (verts, batches, _) = gap_127_fixture(&[
            ("func_door_rotating", "700 0 0"),
            ("func_pushable", "900 0 0"),
            ("func_train", "1100 0 0"),
            ("func_wall", "500 0 0"),
            ("func_friction", "300 0 0"),
        ]);
        // GAP-135: every brush entity (func_wall included) gets its own batches, un-offset (the
        // entity transform adds the origin); func_friction is a volume and is never drawn.
        for model in 1..=4usize {
            assert!(
                batches.iter().any(|b| b.model_index == model),
                "model {model} must be a separate dynamic batch"
            );
        }
        assert!(
            !batches.iter().any(|b| b.model_index == 5),
            "func_friction is never drawn"
        );
        let xs: Vec<f32> = verts.iter().map(|v| v.position[0]).collect();
        // World face + four brush entity faces, all at raw coordinates (max x 16).
        assert!(xs.iter().all(|x| *x <= 16.0), "origin key baked in: {xs:?}");
        assert_eq!(
            xs.len(),
            3 * 5,
            "world + 4 brush entities, no func_friction"
        );
    }

    #[test]
    fn rebuild_for_styles_updates_only_dirty_rects_and_weights_pages() {
        let mut packer = ShelfPacker::new(64, 64);
        let (ox, oy) = packer.alloc_rect(2, 2).unwrap();
        let mut atlas = LightmapAtlas {
            width: 64,
            height: 64,
            rgba: packer.rgba,
            packed_faces: 1,
        };
        let lighting = vec![
            100, 50, 25, 100, 50, 25, 100, 50, 25, 100, 50, 25, // style 0
            20, 40, 60, 20, 40, 60, 20, 40, 60, 20, 40, 60, // style 1
        ];
        let rects = vec![FaceLightmapInfo {
            face_index: 0,
            atlas_x: ox + 1,
            atlas_y: oy + 1,
            width: 2,
            height: 2,
            styles: [0, 1, 255, 255],
            num_styles: 2,
            lightmap_offset: 0,
        }];
        let mut prev = [1.0f32; 64];
        let curr_same = [1.0f32; 64];
        assert!(
            atlas
                .rebuild_for_styles(&lighting, &rects, &curr_same, &prev)
                .is_empty()
        );

        let mut curr = [1.0f32; 64];
        curr[1] = 2.0;
        let dirty = atlas.rebuild_for_styles(&lighting, &rects, &curr, &prev);
        assert_eq!(dirty, vec![(ox, oy, 4, 4)]);
        let tables = GammaTables::default();
        let expected = build_lightmap_pixel(
            [
                100 * lightstyle_f32_to_scale(1.0) + 20 * lightstyle_f32_to_scale(2.0),
                50 * lightstyle_f32_to_scale(1.0) + 40 * lightstyle_f32_to_scale(2.0),
                25 * lightstyle_f32_to_scale(1.0) + 60 * lightstyle_f32_to_scale(2.0),
            ],
            tables.lightscale(false),
            &tables,
        );
        let px = (((oy + 1) * 64 + (ox + 1)) * 4) as usize;
        assert_eq!(&atlas.rgba[px..px + 4], &expected);
        prev[1] = 2.0;
        assert!(
            atlas
                .rebuild_for_styles(&lighting, &rects, &curr, &prev)
                .is_empty()
        );
    }

    #[test]
    fn de_dust2_rock_faces_and_no_checkerboard() {
        let Some(gamedir) = std::env::var_os("CS16_GAMEDIR") else {
            return;
        };
        let Ok(vfs) = cs_vfs::Vfs::open(&gamedir, cs_vfs::VfsConfig::default()) else {
            return;
        };
        let Ok(map) = BspMap::load(&vfs, "de_dust2") else {
            return;
        };
        for tex in &map.textures {
            assert!(
                !(tex.width == 16 && tex.height == 16 && tex.rgba.starts_with(&[255, 0, 255, 255])),
                "fallback checkerboard detected on texture {}",
                tex.name
            );
        }
        let rects = map.build_face_lightmap_rects();
        for fidx in [1314usize, 1315usize] {
            assert!(
                rects.iter().any(|r| r.face_index == fidx),
                "expected valid lightmap rect for de_dust2 face {fidx}"
            );
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn steam_bsp_vfs() -> Option<cs_vfs::Vfs> {
        if let Some(gamedir) = std::env::var_os("CS16_GAMEDIR")
            && let Ok(vfs) = cs_vfs::Vfs::open(&gamedir, cs_vfs::VfsConfig::default())
        {
            return Some(vfs);
        }
        let root = std::path::Path::new(r"D:\SteamLibrary\steamapps\common\Half-Life");
        if root.join("cstrike").is_dir() {
            cs_vfs::Vfs::discover(Some(root), cs_vfs::VfsConfig::default()).ok()
        } else {
            None
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn steam_de_dust2_dlight_dirty_faces_under_15_and_decal_bvh_under_50us() {
        let Some(vfs) = steam_bsp_vfs() else {
            return;
        };
        let Ok(mut map) = BspMap::load(&vfs, "de_dust2") else {
            return;
        };
        let dlight_infos = map.build_face_dlight_infos();
        assert!(
            dlight_infos.len() > 1000,
            "expected >1000 lightmapped faces on de_dust2, got {}",
            dlight_infos.len()
        );
        for info in &dlight_infos {
            assert!(info.bounds_min.is_finite() && info.bounds_max.is_finite());
            assert!(
                info.bounds_min.x <= info.bounds_max.x + 1e-3
                    && info.bounds_min.y <= info.bounds_max.y + 1e-3
                    && info.bounds_min.z <= info.bounds_max.z + 1e-3
            );
        }

        // Pick a real spawn point on de_dust2 and fire a 180u gunshot muzzleflash dlight.
        let spawn = map
            .entities
            .iter()
            .find(|e| {
                e.get("classname")
                    .is_some_and(|c| c == "info_player_start" || c == "info_player_deathmatch")
            })
            .and_then(|e| e.get_vec3("origin"))
            .unwrap_or(Vec3::new(0.0, 0.0, 32.0));
        let dlight = BspDlight {
            origin: spawn + Vec3::new(0.0, 0.0, 32.0),
            radius: 180.0,
            minlight: 0.0,
            color: [255, 200, 110],
        };
        let styles = [1.0f32; 64];
        let mut prev_faces = Vec::new();
        let tables = GammaTables::default();
        let dirty = map.lightmap_atlas.rebuild_with_dlights(
            &map.lighting,
            &dlight_infos,
            &styles,
            &styles,
            std::slice::from_ref(&dlight),
            &mut prev_faces,
            &tables,
            false,
            false,
        );
        let packed_bytes: usize = dirty.iter().map(|&(_, _, w, h)| (w * h * 4) as usize).sum();
        assert!(
            !dirty.is_empty() && dirty.len() < 15,
            "180u gunshot dlight on de_dust2 should mark 1..14 local faces dirty, got {}",
            dirty.len()
        );
        assert!(
            packed_bytes < 8192,
            "180u gunshot dlight tight upload must be < 8 KiB, got {packed_bytes} bytes ({} faces)",
            dirty.len()
        );

        // Benchmark precomputed decal spatial grid query_faces_in_sphere (must be < 0.05 ms).
        let probe = spawn - Vec3::new(0.0, 0.0, 28.0);
        let warm = map.query_faces_in_sphere(probe, 32.0);
        assert!(
            !warm.is_empty(),
            "expected floor/wall decal faces near spawn"
        );

        let iters = 200u32;
        let t0 = std::time::Instant::now();
        let mut total_hits = 0usize;
        for i in 0..iters {
            let offset = Vec3::new(((i % 7) as f32 - 3.0) * 8.0, 0.0, 0.0);
            total_hits += map.query_faces_in_sphere(probe + offset, 24.0).len();
        }
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let avg_ms = elapsed_ms / f64::from(iters);
        assert!(total_hits > 0);
        assert!(
            avg_ms < 0.05,
            "de_dust2 query_faces_in_sphere average {avg_ms:.4} ms exceeded 0.05 ms budget"
        );
    }

    // ---- GAP-135 / GAP-136 synthetic fixture -------------------------------------------------

    fn flat_texture(name: &str) -> DecodedTexture {
        DecodedTexture {
            name: name.to_string(),
            width: 16,
            height: 16,
            rgba: vec![255; 16 * 16 * 4],
            alpha_test: false,
        }
    }

    /// World model 0 = a wall quad and a `sky` roof quad; models 1..3 are one quad each. Quad `k`
    /// is the 64-unit square at x in `[k*200, k*200+64]` so every quad is identifiable by x.
    fn brush_fixture(entities: &str) -> BspMap {
        let mut vertices_raw = Vec::new();
        let mut edges = Vec::new();
        let mut surf_edges = Vec::new();
        let mut faces = Vec::new();
        for k in 0..5u16 {
            let x = f32::from(k) * 200.0;
            let base = vertices_raw.len();
            vertices_raw.extend([
                Vec3::new(x, 0.0, 0.0),
                Vec3::new(x + 64.0, 0.0, 0.0),
                Vec3::new(x + 64.0, 64.0, 0.0),
                Vec3::new(x, 64.0, 0.0),
            ]);
            let first_edge = surf_edges.len() as i32;
            for i in 0..4usize {
                surf_edges.push(edges.len() as i32);
                edges.push([(base + i) as u16, (base + (i + 1) % 4) as u16]);
            }
            faces.push(Face {
                plane: 0,
                plane_side: 0,
                first_edge,
                num_edges: 4,
                // quad 1 is the sky roof, every other quad is a plain wall
                texinfo: u16::from(k == 1),
                styles: [255; 4],
                lightmap_offset: -1,
            });
        }
        let model = |first_face: i32, num_faces: i32| BspModel {
            mins: Vec3::ZERO,
            maxs: Vec3::splat(64.0),
            origin: Vec3::ZERO,
            head_nodes: [0; 4],
            vis_leafs: 0,
            first_face,
            num_faces,
        };
        let texinfo = |miptex| TexInfo {
            s_vec: Vec3::X,
            s_shift: 0.0,
            t_vec: Vec3::Y,
            t_shift: 0.0,
            miptex,
            flags: 0,
        };
        BspMap {
            name: "fixture".into(),
            skyname: "desert".into(),
            entities: parse_entities(entities),
            spawns: Vec::new(),
            hostage_spawns: Vec::new(),
            brush_entities: Vec::new(),
            planes: vec![Plane {
                normal: Vec3::Z,
                dist: 0.0,
                plane_type: 2,
            }],
            vertices_raw,
            visibility: Vec::new(),
            nodes: Vec::new(),
            texinfos: vec![texinfo(0), texinfo(1)],
            faces,
            lighting: Vec::new(),
            clipnodes: Vec::new(),
            leafs: Vec::new(),
            mark_surfaces: Vec::new(),
            edges,
            surf_edges,
            models: vec![model(0, 2), model(2, 1), model(3, 1), model(4, 1)],
            textures: vec![flat_texture("wall"), flat_texture("sky")],
            lightmap_atlas: LightmapAtlas {
                width: 1,
                height: 1,
                rgba: vec![255; 4],
                packed_faces: 0,
            },
            render_vertices: Vec::new(),
            render_indices: Vec::new(),
            batches: Vec::new(),
        }
    }

    const BRUSH_ENTS: &str = r#"
{ "classname" "worldspawn" }
{ "classname" "func_wall" "model" "*1" "origin" "100 0 0" }
{ "classname" "func_wall" "model" "*2" "rendermode" "2" "renderamt" "0" }
{ "classname" "func_illusionary" "model" "*3" "rendermode" "5" "renderamt" "128" }
"#;

    fn batch_x_range(batch: &RenderBatch, verts: &[BspVertex], indices: &[u32]) -> (f32, f32) {
        let ix =
            &indices[batch.first_index as usize..(batch.first_index + batch.index_count) as usize];
        let xs: Vec<f32> = ix.iter().map(|&i| verts[i as usize].position[0]).collect();
        (
            xs.iter().copied().fold(f32::INFINITY, f32::min),
            xs.iter().copied().fold(f32::NEG_INFINITY, f32::max),
        )
    }

    #[test]
    fn gap_135_every_brush_entity_owns_its_batches_and_origin_is_not_baked() {
        let map = brush_fixture(BRUSH_ENTS);
        let (_, verts, indices, batches) = build_render_geometry(
            &map.entities,
            &map.planes,
            &map.vertices_raw,
            &map.texinfos,
            &map.faces,
            &map.lighting,
            &map.edges,
            &map.surf_edges,
            &map.models,
            &map.textures,
        );
        let mut by_model: std::collections::BTreeMap<usize, Vec<&RenderBatch>> = Default::default();
        for b in &batches {
            by_model.entry(b.model_index).or_default().push(b);
        }
        assert_eq!(
            by_model.keys().copied().collect::<Vec<_>>(),
            vec![0, 1, 2, 3],
            "func_wall, the renderamt-0 func_wall and func_illusionary each need their own \
             model batches (model 0 must stay world only)"
        );
        // Model 0 holds only the wall quad at x in [0, 64]: nothing of the brush entities was
        // baked into it (the sky face is not a world batch either).
        for b in &by_model[&0] {
            let (lo, hi) = batch_x_range(b, &verts, &indices);
            assert!(
                lo >= 0.0 && hi <= 64.0,
                "world batch leaked brush geometry: {lo}..{hi}"
            );
        }
        // Model 1's key `origin 100 0 0` is applied by the entity matrix only: the vertices stay
        // at the compiled position (quad 2 spans x 400..464) instead of being shifted by 100.
        let (lo, hi) = batch_x_range(by_model[&1][0], &verts, &indices);
        assert_eq!((lo, hi), (400.0, 464.0), "origin key must not be baked in");
        // renderamt 0 submodels stay so env_render can reveal them later (quad 3 at x 600).
        let (lo, _) = batch_x_range(by_model[&2][0], &verts, &indices);
        assert_eq!(lo, 600.0);
        assert_eq!(by_model[&2][0].render_mode, RenderMode::Transparent);
        // Additive func_illusionary keeps its mode.
        assert_eq!(by_model[&3][0].render_mode, RenderMode::Additive);
    }

    #[test]
    fn gap_135_invisible_brush_entities_collect_no_decals_but_visible_ones_do() {
        let map = brush_fixture(BRUSH_ENTS);
        let index = DecalSpatialIndex::build(&map);
        // Quad k spans x in [k*200, k*200+64] at z = 0; probe 2 units above its centre.
        let probe = |k: f32| {
            index
                .query_sphere(Vec3::new(k * 200.0 + 32.0, 32.0, 2.0), 8.0)
                .len()
        };
        assert!(probe(0.0) > 0, "world wall takes decals");
        // func_wall's `origin "100 0 0"` is part of where the decal faces stand.
        assert!(
            !index
                .query_sphere(Vec3::new(532.0, 32.0, 2.0), 8.0)
                .is_empty(),
            "func_wall (model 1, quad 2 + origin) takes decals"
        );
        assert_eq!(
            probe(3.0),
            0,
            "renderamt 0 func_wall (model 2, quad 3) is invisible"
        );
        assert!(
            probe(4.0) > 0,
            "additive func_illusionary (model 3, quad 4) is visible"
        );
    }

    #[test]
    fn gap_135_world_face_meshes_cover_model_zero_only() {
        let map = brush_fixture(BRUSH_ENTS);
        let (verts, _idx, spans) = map.build_world_face_meshes();
        assert!(spans[0].is_some(), "world wall face is in the PVS mesh");
        assert!(
            spans[2..].iter().all(Option::is_none),
            "brush entity faces must never be part of the PVS world mesh"
        );
        assert!(verts.iter().all(|v| v.position[0] <= 64.0));
    }

    #[test]
    fn gap_136_sky_faces_form_their_own_depth_mesh_and_leave_the_world_mesh() {
        let map = brush_fixture(BRUSH_ENTS);
        let (sky_verts, sky_idx) = map.build_sky_face_mesh();
        assert_eq!(sky_verts.len(), 4, "one quad of sky");
        assert_eq!(sky_idx.len(), 6);
        assert!(
            sky_verts
                .iter()
                .all(|v| (200.0..=264.0).contains(&v.position[0])),
            "sky roof quad is quad 1 (x 200..264)"
        );
        assert!(sky_idx.iter().all(|&i| (i as usize) < sky_verts.len()));
        // The sky face is absent from the colour meshes, present only in the mask.
        let (_, _, spans) = map.build_world_face_meshes();
        assert!(spans[1].is_none());
        // A map without sky has an empty mask.
        let mut no_sky = brush_fixture(BRUSH_ENTS);
        no_sky.faces[1].texinfo = 0;
        assert!(no_sky.build_sky_face_mesh().0.is_empty());
    }

    #[test]
    fn gap_300_untrusted_lump_textures_caps_nummiptex_and_avoids_oom_amplification() {
        let vfs = Vfs::from_memory([]);

        // 1. Truncated offset table claiming 1,000,000 textures in only 8 bytes (would allocate
        //    ~16 GiB of 64x64 checkerboards without bounding count to `(len - 4) / 4`).
        let mut truncated = Vec::new();
        truncated.extend_from_slice(&1_000_000u32.to_le_bytes());
        truncated.extend_from_slice(&(-1i32).to_le_bytes());
        let textures = parse_and_resolve_textures(&truncated, &[], &vfs);
        assert_eq!(textures.len(), 1);
        assert_eq!((textures[0].width, textures[0].height), (2, 2));
        assert_eq!(textures[0].rgba.len(), 16);

        // 2. Negative `nummiptex` (e.g. `0xFFFF_FFFF` as `i32::MIN` / `-1`) returns empty.
        let neg = (-5i32).to_le_bytes();
        assert!(parse_and_resolve_textures(&neg, &[], &vfs).is_empty());

        // 3. Large lump with 1,024 out-of-bounds / `i32::MAX` offsets stays bounded in memory
        //    and does not overflow 32-bit `offset + 40`.
        let mut bad_offsets = Vec::with_capacity(4 + 1024 * 4);
        bad_offsets.extend_from_slice(&1024i32.to_le_bytes());
        for i in 0..1024 {
            let off: i32 = if i % 2 == 0 { i32::MAX } else { -1 };
            bad_offsets.extend_from_slice(&off.to_le_bytes());
        }
        let res = parse_and_resolve_textures(&bad_offsets, &[], &vfs);
        assert_eq!(res.len(), 1024);
        let total_rgba_bytes: usize = res.iter().map(|t| t.rgba.len()).sum();
        assert_eq!(
            total_rgba_bytes,
            1024 * 16,
            "invalid offset entries must use compact 2x2 stubs, not 16 KiB checkerboards"
        );
    }

    #[test]
    fn sec_bsp_1_to_5_malformed_slices_utf8_decal_grid_oom_and_signed_overflows() {
        // BSP-2: non-ASCII / U+FFFD at byte 1 after '+' must not panic on UTF-8 slicing.
        let bad_tex = vec![
            DecodedTexture {
                name: "+\u{FFFD}wall".to_string(),
                width: 2,
                height: 2,
                rgba: vec![0; 16],
                alpha_test: false,
            },
            DecodedTexture {
                name: "+éwall".to_string(),
                width: 2,
                height: 2,
                rgba: vec![0; 16],
                alpha_test: false,
            },
            DecodedTexture {
                name: "-0tile".to_string(),
                width: 16,
                height: 16,
                rgba: vec![0; 16 * 16 * 4],
                alpha_test: false,
            },
            DecodedTexture {
                name: "-1tile".to_string(),
                width: 16,
                height: 16,
                rgba: vec![0; 16 * 16 * 4],
                alpha_test: false,
            },
        ];
        let anim = TextureAnimTable::from_textures(&bad_tex);
        assert_eq!(anim.resolve(0, 1.0, 0.0), 0);

        // BSP-5: RandomTileTable::resolve must not overflow in debug builds on saturated ext_min.
        let rtiles = RandomTileTable::from_textures(&bad_tex);
        let _ = rtiles.resolve(2, &bad_tex, f32::MAX, f32::MIN);

        // BSP-1 & BSP-5: out-of-range first_face / first_mark_surface / head_nodes = i32::MIN /
        // surf_edge = i32::MIN / gigantic vertex coordinates (BSP-3) must never panic or hang.
        let mut map = brush_fixture(BRUSH_ENTS);
        map.models[0].first_face = 9999;
        map.models[0].num_faces = 10;
        let _ = build_render_geometry(
            &map.entities,
            &map.planes,
            &map.vertices_raw,
            &map.texinfos,
            &map.faces,
            &map.lighting,
            &map.edges,
            &map.surf_edges,
            &map.models,
            &map.textures,
        );
        map.leafs.push(Leaf {
            contents: -1,
            vis_offset: 0,
            mins: [0; 3],
            maxs: [0; 3],
            first_mark_surface: 60_000,
            num_mark_surfaces: 10,
            ambient_levels: [0; 4],
        });
        map.nodes.push(Node {
            plane: 0,
            children: [-1, -2],
            mins: [0; 3],
            maxs: [0; 3],
            first_face: 60_000,
            num_faces: 10,
        });
        let _ = map.sample_light_point(Vec3::ZERO);
        let _ = map.floor_texture_name(Vec3::ZERO);
        let _ = map.visible_world_face_mask(Vec3::ZERO);
        map.models[0].head_nodes[0] = i32::MIN;
        let _ = map.find_leaf(Vec3::ZERO);

        // BSP-3 & BSP-5: extreme finite coordinates (+/-1e20) & i32::MIN surf_edge in DecalSpatialIndex
        // and face_extents_and_st must neither panic nor hang.
        let mut big = brush_fixture(BRUSH_ENTS);
        big.vertices_raw[0] = Vec3::new(-1e20, -1e20, -1e20);
        big.vertices_raw[2] = Vec3::new(1e20, 1e20, 1e20);
        let _ = face_extents_and_st(
            &big.faces[0],
            &big.texinfos[0],
            &big.vertices_raw,
            &big.edges,
            &big.surf_edges,
        );
        let idx = DecalSpatialIndex::build(&big);
        assert!(
            !idx.overflow_faces.is_empty(),
            "extreme-span face must fall back to overflow_faces instead of hanging"
        );
        big.surf_edges[0] = i32::MIN;
        assert!(
            face_extents_and_st(
                &big.faces[0],
                &big.texinfos[0],
                &big.vertices_raw,
                &big.edges,
                &big.surf_edges,
            )
            .is_none()
        );
        let _ = DecalSpatialIndex::build(&big);

        // BSP-4: aliased brush entities referencing `*1` are deduplicated, and aliased embedded
        // 512x512 miptex entries stay within the cumulative decoded pixel budget.
        let mut dup_ents = Vec::new();
        for _ in 0..500 {
            dup_ents.push(Entity {
                properties: vec![
                    ("classname".into(), "func_wall".into()),
                    ("model".into(), "*1".into()),
                ],
            });
        }
        let draw_models = collect_brush_draw_models(&dup_ents, &map.models);
        assert_eq!(
            draw_models.iter().filter(|d| d.model_index == 1).count(),
            1,
            "aliased *1 submodel must be deduplicated"
        );

        let vfs = Vfs::from_memory([]);
        let n_alias = 400usize;
        let miptex_off = 4 + n_alias * 4;
        let w = 512u32;
        let h = 512u32;
        let mip0_len = (w * h) as usize;
        let mip1_len = ((w / 2) * (h / 2)) as usize;
        let mip2_len = ((w / 4) * (h / 4)) as usize;
        let mip3_len = ((w / 8) * (h / 8)) as usize;
        let mut lump =
            vec![0u8; miptex_off + 40 + mip0_len + mip1_len + mip2_len + mip3_len + 2 + 768];
        lump[0..4].copy_from_slice(&(n_alias as i32).to_le_bytes());
        for i in 0..n_alias {
            lump[4 + i * 4..8 + i * 4].copy_from_slice(&(miptex_off as i32).to_le_bytes());
        }
        lump[miptex_off..miptex_off + 5].copy_from_slice(b"alias");
        lump[miptex_off + 16..miptex_off + 20].copy_from_slice(&w.to_le_bytes());
        lump[miptex_off + 20..miptex_off + 24].copy_from_slice(&h.to_le_bytes());
        let o0 = 40u32;
        let o1 = o0 + mip0_len as u32;
        let o2 = o1 + mip1_len as u32;
        let o3 = o2 + mip2_len as u32;
        lump[miptex_off + 24..miptex_off + 28].copy_from_slice(&o0.to_le_bytes());
        lump[miptex_off + 28..miptex_off + 32].copy_from_slice(&o1.to_le_bytes());
        lump[miptex_off + 32..miptex_off + 36].copy_from_slice(&o2.to_le_bytes());
        lump[miptex_off + 36..miptex_off + 40].copy_from_slice(&o3.to_le_bytes());
        let pal_off = miptex_off + o3 as usize + mip3_len;
        lump[pal_off..pal_off + 2].copy_from_slice(&256u16.to_le_bytes());
        let decoded = parse_and_resolve_textures(&lump, &[], &vfs);
        assert_eq!(decoded.len(), n_alias);
        let total_pixels: usize = decoded
            .iter()
            .map(|t| (t.width as usize) * (t.height as usize))
            .sum();
        assert!(
            total_pixels <= 33 * 1024 * 1024,
            "aliased 512x512 miptex bomb must stay within pixel budget, got {total_pixels}"
        );
    }
}
