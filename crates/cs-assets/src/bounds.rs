//! Bounds arithmetic for headers read from untrusted `.mdl` / `.spr` files (GAP-293).
//!
//! Server-supplied models and sprites are downloaded (FastDL / `dlfile`), so every count and
//! offset in them is attacker controlled. Two classes of bug follow from trusting them:
//!
//! - allocation bombs: `Vec::with_capacity(count)` or `vec![..; count]` straight from a header
//!   asks the allocator for gigabytes before a single byte of the table has been checked;
//! - integer overflow: `index + count * stride` wraps on `wasm32` (32-bit `usize`), turning a
//!   bounds check into a no-op.
//!
//! Everything here is checked arithmetic, so the results are the same on a 64-bit host and on
//! `wasm32` (the unit tests exercise values near `usize::MAX` on the host).

/// Largest texture / sprite frame edge accepted, in pixels. Retail models stay at 512 or
/// below; the engine's GL upload path refuses anything above its own texture limit.
pub const MAX_IMAGE_DIM: usize = 4096;

/// Total decoded texture pixels one model may carry (64 MiB of RGBA).
const MAX_TOTAL_PIXELS: usize = 16 * 1024 * 1024;
/// Total decoded frame pixels one sprite may carry.
pub const MAX_SPRITE_PIXELS: usize = MAX_TOTAL_PIXELS;
/// Total decoded animation entries (`[f32; 6]` each) one model may expand to.
const MAX_ANIM_ENTRIES: usize = 4 * 1024 * 1024;
/// Total triangle-list vertices one model may decode.
const MAX_VERTICES: usize = 2 * 1024 * 1024;
/// Total mesh headers one model may walk (several headers may point at one payload).
const MAX_MESHES: usize = 1 << 20;
/// Total sequence events one model may keep (headers of many sequences may share one table).
const MAX_EVENTS: usize = 1 << 18;
/// Total submodel records one model may walk (bodyparts may share one submodel table).
const MAX_SUBMODELS: usize = 1 << 14;
/// Total model vertices and normals (the per-submodel tables) one model may read.
const MAX_GEOMETRY: usize = 4 * 1024 * 1024;

/// Whether `count` records of `stride` bytes starting at `index` lie inside `len` bytes, where
/// only the last record needs just `last_need` of its `stride` bytes. Never overflows.
pub fn elems_fit(len: usize, index: usize, count: usize, stride: usize, last_need: usize) -> bool {
    if count == 0 {
        return true;
    }
    (count - 1)
        .checked_mul(stride)
        .and_then(|span| index.checked_add(span))
        .and_then(|last| last.checked_add(last_need))
        .is_some_and(|end| end <= len)
}

/// A capacity for `count` records of `stride` bytes that a file of `len` bytes could really
/// hold: header counts are never trusted as an allocation size.
pub fn capacity(len: usize, count: usize, stride: usize) -> usize {
    count.min(len / stride.max(1))
}

/// `width * height` of an image when both edges are in `1..=`[`MAX_IMAGE_DIM`].
pub fn image_pixels(width: usize, height: usize) -> Option<usize> {
    if width == 0 || height == 0 || width > MAX_IMAGE_DIM || height > MAX_IMAGE_DIM {
        return None;
    }
    width.checked_mul(height)
}

/// What one model may expand to while it is decoded. Counts that each fit the file can still
/// multiply (many headers pointing at one payload), so decoded totals are capped too.
#[derive(Debug, Clone)]
pub struct DecodeBudget {
    pixels: usize,
    anim_entries: usize,
    vertices: usize,
    meshes: usize,
    events: usize,
    submodels: usize,
    geometry: usize,
}

impl Default for DecodeBudget {
    fn default() -> Self {
        Self {
            pixels: MAX_TOTAL_PIXELS,
            anim_entries: MAX_ANIM_ENTRIES,
            vertices: MAX_VERTICES,
            meshes: MAX_MESHES,
            events: MAX_EVENTS,
            submodels: MAX_SUBMODELS,
            geometry: MAX_GEOMETRY,
        }
    }
}

fn take(slot: &mut usize, n: usize) -> bool {
    match slot.checked_sub(n) {
        Some(left) => {
            *slot = left;
            true
        }
        None => false,
    }
}

impl DecodeBudget {
    pub fn take_pixels(&mut self, n: usize) -> bool {
        take(&mut self.pixels, n)
    }

    /// Charges `bones * blends * frames` animation entries; `false` on overflow or when the
    /// model's allowance is spent.
    pub fn take_anim(&mut self, bones: usize, blends: usize, frames: usize) -> bool {
        bones
            .checked_mul(blends)
            .and_then(|n| n.checked_mul(frames))
            .is_some_and(|n| take(&mut self.anim_entries, n))
    }

    pub fn take_vertices(&mut self, n: usize) -> bool {
        take(&mut self.vertices, n)
    }

    pub fn take_mesh(&mut self) -> bool {
        take(&mut self.meshes, 1)
    }

    pub fn take_events(&mut self, n: usize) -> bool {
        take(&mut self.events, n)
    }

    pub fn take_submodel(&mut self) -> bool {
        take(&mut self.submodels, 1)
    }

    /// Charges the vertices and normals of one submodel.
    pub fn take_geometry(&mut self, n: usize) -> bool {
        take(&mut self.geometry, n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_293_elems_fit_never_overflows_near_usize_max() {
        assert!(elems_fit(100, 0, 0, usize::MAX, usize::MAX));
        assert!(elems_fit(112, 0, 1, 112, 112));
        assert!(!elems_fit(111, 0, 1, 112, 112));
        assert!(elems_fit(104, 4, 2, 48, 52));
        assert!(!elems_fit(103, 4, 2, 48, 52));
        // the wasm32 wrap: 0x4000_0000 * 4 == 0 in 32-bit arithmetic
        assert!(!elems_fit(1024, 0, 0x4000_0001, 4, 4));
        assert!(!elems_fit(1024, usize::MAX - 8, 1, 12, 12));
        assert!(!elems_fit(1024, 0, usize::MAX, usize::MAX, 1));
        assert!(!elems_fit(1024, 10, usize::MAX / 2, 3, 1));
    }

    #[test]
    fn gap_293_capacity_is_bounded_by_the_file_not_the_header() {
        assert_eq!(capacity(1000, i32::MAX as usize, 12), 83);
        assert_eq!(capacity(1000, 5, 12), 5);
        assert_eq!(capacity(1000, usize::MAX, 0), 1000);
    }

    #[test]
    fn gap_293_image_pixels_rejects_huge_or_empty_edges() {
        assert_eq!(image_pixels(512, 256), Some(131_072));
        assert_eq!(image_pixels(4096, 4096), Some(16 * 1024 * 1024));
        assert_eq!(image_pixels(4097, 1), None);
        assert_eq!(image_pixels(1, 4097), None);
        assert_eq!(image_pixels(0, 8), None);
        assert_eq!(image_pixels(usize::MAX, usize::MAX), None);
    }

    #[test]
    fn gap_293_budget_caps_aliased_expansion() {
        let mut b = DecodeBudget::default();
        assert!(b.take_pixels(MAX_TOTAL_PIXELS));
        assert!(!b.take_pixels(1));
        assert!(b.take_anim(100, 4, 500));
        assert!(!b.take_anim(usize::MAX, 2, 1));
        assert!(!b.take_anim(1000, 1000, 1000));
        let mut b = DecodeBudget::default();
        assert!(b.take_vertices(MAX_VERTICES));
        assert!(!b.take_vertices(1));
        let mut b = DecodeBudget::default();
        assert!(b.take_events(MAX_EVENTS));
        assert!(!b.take_events(1));
        assert!(b.take_geometry(MAX_GEOMETRY) && !b.take_geometry(1));
        for _ in 0..MAX_SUBMODELS {
            assert!(b.take_submodel());
        }
        assert!(!b.take_submodel());
    }
}
