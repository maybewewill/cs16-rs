//! Pure-Rust Opus voice codec backend (`opus-pure`, BSD-3-Clause) used on `wasm32`
//! (`cs-web`), where the C `libopus` binding is unavailable.
//!
//! It mirrors the native `libopus` wrapper in `voice.rs` (24 kHz mono VoIP encoder at
//! 24 kbit/s, one decoder per speaker slot, built-in Opus PLC for missing frames) and is also
//! compiled on native targets so the host test-suite can validate it against `libopus`.

use std::collections::HashMap;

use opus_pure::{Application, MAX_PACKET_BYTES, OpusDecoder, OpusEncoder};

use super::voice::{VOICE_FRAME_SAMPLES, VOICE_SAMPLE_RATE};

/// Maximum Opus frame (120 ms) per channel at `rate`.
fn max_frame_samples(rate: u32) -> usize {
    (rate as usize / 1000) * 120
}

fn sanitize_opus_rate(rate: u32) -> u32 {
    match rate {
        8_000 | 12_000 | 16_000 | 24_000 | 48_000 => rate,
        _ => VOICE_SAMPLE_RATE,
    }
}

pub struct PureOpusCodec {
    encoder: OpusEncoder,
    decoders: HashMap<u8, (u32, OpusDecoder)>,
}

impl std::fmt::Debug for PureOpusCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PureOpusCodec")
            .field("decoder_slots", &self.decoders.len())
            .finish_non_exhaustive()
    }
}

impl PureOpusCodec {
    fn new_encoder() -> Option<OpusEncoder> {
        let mut encoder = OpusEncoder::new(VOICE_SAMPLE_RATE as i32, 1, Application::Voip).ok()?;
        encoder.bitrate_bps = 24_000;
        Some(encoder)
    }

    pub fn new() -> Option<Self> {
        Some(Self {
            encoder: Self::new_encoder()?,
            decoders: HashMap::new(),
        })
    }

    pub fn reset_encoder(&mut self) {
        if let Some(enc) = Self::new_encoder() {
            self.encoder = enc;
        }
    }

    pub fn reset_decoder(&mut self, slot: u8) {
        self.decoders.remove(&slot);
    }

    /// Encodes one 20 ms / 480-sample 24 kHz mono frame.
    pub fn encode_frame(&mut self, pcm_i16: &[i16]) -> Option<Vec<u8>> {
        if pcm_i16.len() != VOICE_FRAME_SAMPLES {
            return None;
        }
        let mut out = vec![0u8; MAX_PACKET_BYTES];
        let len = self
            .encoder
            .encode_s16(pcm_i16, VOICE_FRAME_SAMPLES, &mut out)
            .ok()?;
        out.truncate(len);
        Some(out)
    }

    /// Decodes one packet, or runs Opus packet-loss concealment (one 20 ms frame) when
    /// `payload` is `None`.
    pub fn decode_frame(
        &mut self,
        slot: u8,
        sample_rate: u32,
        payload: Option<&[u8]>,
    ) -> Option<Vec<i16>> {
        let rate = sanitize_opus_rate(sample_rate);
        let needs_new = self
            .decoders
            .get(&slot)
            .is_none_or(|(existing_rate, _)| *existing_rate != rate);
        if needs_new {
            let dec = OpusDecoder::new(rate as i32, 1).ok()?;
            self.decoders.insert(slot, (rate, dec));
        }
        let (_, dec) = self.decoders.get_mut(&slot)?;
        let (input, frame_size): (&[u8], usize) = match payload {
            Some(bytes) => (bytes, max_frame_samples(rate)),
            None => (&[], rate as usize / 50),
        };
        let mut out = vec![0i16; frame_size];
        let samples = dec.decode_s16(input, frame_size, &mut out).ok()?;
        out.truncate(samples);
        Some(out)
    }
}
