//! Entity mouth (`cl_entity_t.mouth.mouthopen`) driven by `CHAN_VOICE` sounds and network voice.
//!
//! The engine's `SND_MoveMouth` samples the wave being mixed for an entity's `CHAN_VOICE`
//! channel every `80` source frames, keeps `CAVGSAMPLES` (`10`) absolute amplitudes, and every
//! time the window fills publishes their mean as `mouthopen` (`0..=255`). The studio renderer
//! feeds that into the mouth bone controller (controller index 4, `mouthopen / 64`, see
//! `StudioModel::compute_controller_adj`). Network voice goes through the same path
//! (`VoiceSE_MoveMouth`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// Amplitudes averaged into one `mouthopen` update (`CAVGSAMPLES`).
pub const CAVGSAMPLES: u8 = 10;
/// Entity slots tracked (`MAX_EDICTS`).
pub const MOUTH_TABLE_LEN: usize = 1024;

/// An 8-bit signed sample as the engine keeps it (`-128..=127`).
pub fn quantize_i8(sample: f32) -> i8 {
    (sample * 128.0).round().clamp(-128.0, 127.0) as i8
}

/// `SND_MoveMouth` state of one entity (`sndcount`, `sndavg`, `mouthopen`).
#[derive(Debug, Clone, Copy, Default)]
pub struct MouthTracker {
    count: u8,
    sum: i32,
    open: u8,
}

impl MouthTracker {
    /// The 8-bit path of `SND_MoveMouth` (`hw.dll` `0x102017ad`) over the samples a channel
    /// plays in one mix call: starting at index 0, take `|data[i]|` and step
    /// `i += 80 + (data[i] & 0x1f)` until the chunk or `CAVGSAMPLES` is used up; when ten have
    /// been summed, `mouthopen = sum / 10` and the window restarts.
    pub fn feed_chunk(&mut self, data: &[i8]) {
        if data.is_empty() {
            return;
        }
        let mut i = 0usize;
        let mut sum = 0i32;
        loop {
            if self.count >= CAVGSAMPLES {
                break;
            }
            self.count += 1;
            sum += i32::from(data[i]).abs();
            i += 80 + usize::from((data[i] as u8) & 0x1f);
            if i >= data.len() {
                break;
            }
        }
        self.sum += sum;
        if self.count >= CAVGSAMPLES {
            self.open = (self.sum / i32::from(CAVGSAMPLES)).clamp(0, 255) as u8;
            self.sum = 0;
            self.count = 0;
        }
    }

    pub fn mouthopen(&self) -> u8 {
        self.open
    }
}

/// Lock-free `entity -> mouthopen` table written by the audio thread and read by the renderer.
#[derive(Debug)]
pub struct MouthTable {
    open: Box<[AtomicU8]>,
}

impl Default for MouthTable {
    fn default() -> Self {
        Self {
            open: (0..MOUTH_TABLE_LEN).map(|_| AtomicU8::new(0)).collect(),
        }
    }
}

impl MouthTable {
    pub fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn set(&self, entity: u16, value: u8) {
        if let Some(slot) = self.open.get(usize::from(entity)) {
            slot.store(value, Ordering::Relaxed);
        }
    }

    pub fn get(&self, entity: u16) -> u8 {
        self.open
            .get(usize::from(entity))
            .map_or(0, |s| s.load(Ordering::Relaxed))
    }

    /// Snapshot of every entity's `mouthopen`.
    pub fn snapshot(&self) -> Vec<u8> {
        self.open
            .iter()
            .map(|s| s.load(Ordering::Relaxed))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gap_148_tracker_uses_the_retail_jittered_stride_and_ten_sample_mean() {
        // Constant 0x40 (low five bits 0): stride 80; 10 samples need 721 samples.
        let mut t = MouthTracker::default();
        t.feed_chunk(&[0x40; 720]);
        assert_eq!(t.mouthopen(), 0, "only 9 samples fit in 720");
        t.feed_chunk(&[0x40; 80]);
        assert_eq!(
            t.mouthopen(),
            64,
            "10th sample from the next chunk, mean 64"
        );
        // The jitter: data[i] & 0x1f widens the stride (0x5f & 0x1f = 31 -> step 111).
        let mut t = MouthTracker::default();
        let chunk = [0x5fi8; 1000];
        t.feed_chunk(&chunk);
        // 1000 / 111 -> samples at 0, 111, ..., 999 is 10 samples (i = 0..=999 step 111): 9.01 -> 10.
        assert_eq!(t.mouthopen(), 0x5f);
        let mut t = MouthTracker::default();
        t.feed_chunk(&[0x5fi8; 999]);
        assert_eq!(
            t.mouthopen(),
            0,
            "stride 111 fits only 9 samples in 999 (not 12 as with 80)"
        );
        // Negative samples count by magnitude.
        let mut t = MouthTracker::default();
        t.feed_chunk(&[-50i8; 2000]);
        assert_eq!(t.mouthopen(), 50);
    }
}
