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

/// Source frames between two amplitude samples (`SND_MoveMouth*` step).
pub const MOUTH_SAMPLE_STRIDE: f64 = 80.0;
/// Amplitudes averaged into one `mouthopen` update (`CAVGSAMPLES`).
pub const CAVGSAMPLES: usize = 10;
/// Entity slots tracked (`MAX_EDICTS`).
pub const MOUTH_TABLE_LEN: usize = 1024;

/// Running `mouthopen` estimate for one speaking entity.
#[derive(Debug, Clone, Default)]
pub struct MouthTracker {
    amps: [u8; CAVGSAMPLES],
    count: usize,
    /// Output frames elapsed since the last amplitude sample.
    acc: f64,
    open: u8,
}

impl MouthTracker {
    /// Feeds one mixed frame (`mono` in `-1.0..=1.0`). `stride_frames` is
    /// [`MOUTH_SAMPLE_STRIDE`] converted to mixer output frames for the source's sample rate.
    pub fn feed(&mut self, mono: f32, stride_frames: f64) {
        self.acc += 1.0;
        if self.acc < stride_frames.max(1.0) {
            return;
        }
        self.acc -= stride_frames.max(1.0);
        // 8-bit style amplitude `|sample|` (0..=127).
        let amp = (mono.abs().min(1.0) * 127.0).round() as u8;
        self.amps[self.count] = amp;
        self.count += 1;
        if self.count >= CAVGSAMPLES {
            let sum: u32 = self.amps.iter().map(|&a| u32::from(a)).sum();
            self.open = (sum / CAVGSAMPLES as u32).min(255) as u8;
            self.count = 0;
        }
    }

    pub fn mouthopen(&self) -> u8 {
        self.open
    }

    /// The sound ended: the mouth closes.
    pub fn reset(&mut self) {
        *self = Self::default();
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
    fn gap_148_tracker_publishes_mean_amplitude_per_ten_samples() {
        let mut t = MouthTracker::default();
        // Constant half-scale square wave, stride 4 frames: 10 samples need 40 frames.
        for i in 0..39 {
            t.feed(if i % 2 == 0 { 0.5 } else { -0.5 }, 4.0);
        }
        assert_eq!(t.mouthopen(), 0, "window not full yet");
        t.feed(0.5, 4.0);
        assert_eq!(t.mouthopen(), 64, "0.5 * 127 rounded");
        t.reset();
        assert_eq!(t.mouthopen(), 0);
    }
}
