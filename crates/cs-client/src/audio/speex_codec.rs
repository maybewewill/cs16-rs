//! Classic GoldSrc `voice_speex` narrowband codec (8 kHz, 160-sample / 20 ms frames).
//!
//! Wire format of the retail `voice_speex` codec DLL (`IVoiceCodec` implemented on top of a
//! frame codec): **no packet header at all**. `svc_voicedata` carries the codec output as a
//! plain concatenation of fixed-size, byte-padded Speex narrowband frames. The frame size is
//! fixed by the `svc_voiceinit` quality byte:
//!
//! | voice quality | Speex quality | bytes / frame |
//! |---------------|---------------|---------------|
//! | 2             | 2             | 15            |
//! | 3 (default)   | 4             | 20            |
//! | 4             | 6             | 28            |
//! | 5             | 8             | 38            |
//! | anything else | 0             | 6             |
//!
//! Each frame is exactly what `speex_bits_write(bits, out, frame_bytes)` produces after one
//! `speex_encode()` call on 160 samples (VBR/DTX off, perceptual-enhancer postfilter enabled
//! on the decoder). The engine adds no framing around it (`hw.dll` forwards the codec output
//! unchanged), and the receiver decodes `len / frame_bytes` whole frames, ignoring a trailing
//! partial frame. The sender buffers samples until 160 are available and, when the user stops
//! talking (`bFinal`), flushes the remainder zero-padded to one last frame. Those frame-codec
//! rules and the quality map come from the ReVoice re-implementation of Valve's codec DLL
//! (`VoiceEncoder_Speex.cpp`, `voice_codec_frame.cpp`); `voice_speex.dll` itself is not shipped
//! with Build 10210, so they could not be re-checked against Valve's binary.
//!
//! The codec core is the pure-safe-Rust `oxideav-speex` crate (MIT), validated here against
//! libspeex 1.2.1 (float build) reference streams — see `tests/gap_132_voice_codecs.rs`.

use oxideav_speex::{SpeexStreamDecoder, SpeexStreamEncoder};

/// Narrowband Speex sample rate.
pub const SPEEX_NB_SAMPLE_RATE: u32 = 8_000;
/// Samples per Speex narrowband frame (20 ms).
pub const SPEEX_NB_FRAME_SAMPLES: usize = 160;

/// Maps the `svc_voiceinit` quality byte onto the libspeex `SPEEX_SET_QUALITY` value used by
/// retail `voice_speex` (unknown qualities fall back to Speex quality 0).
pub fn speex_quality_for_voice_quality(voice_quality: u8) -> u8 {
    match voice_quality {
        2 => 2,
        3 => 4,
        4 => 6,
        5 => 8,
        _ => 0,
    }
}

/// Encoded bytes per 160-sample frame for a `svc_voiceinit` quality byte (retail
/// `ENCODED_FRAME_SIZE[speex_quality]`).
pub fn speex_nb_frame_bytes(voice_quality: u8) -> usize {
    match speex_quality_for_voice_quality(voice_quality) {
        2 => 15,
        4 => 20,
        6 => 28,
        8 => 38,
        _ => 6,
    }
}

/// Number of whole Speex frames in a raw `voice_speex` payload (`0` if the payload is shorter
/// than one frame).
pub fn speex_nb_frame_count(voice_quality: u8, payload: &[u8]) -> usize {
    payload.len() / speex_nb_frame_bytes(voice_quality)
}

/// Stateful Speex narrowband decoder (one per remote speaker).
pub struct SpeexNbDecoder {
    inner: SpeexStreamDecoder,
}

impl std::fmt::Debug for SpeexNbDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeexNbDecoder").finish_non_exhaustive()
    }
}

impl SpeexNbDecoder {
    pub fn new() -> Option<Self> {
        let mut inner = SpeexStreamDecoder::for_sample_rate(SPEEX_NB_SAMPLE_RATE).ok()?;
        // Retail enables the perceptual-enhancer postfilter (`SPEEX_SET_ENH = 1`).
        inner.set_enhancer(true);
        Some(Self { inner })
    }

    /// Decodes every whole frame in `payload` (raw `voice_speex` concatenated frames).
    ///
    /// Returns `None` when `payload` holds no complete frame. A frame whose bitstream is
    /// corrupt decodes to 160 samples of silence so the speaker's timeline is preserved.
    pub fn decode(&mut self, voice_quality: u8, payload: &[u8]) -> Option<Vec<i16>> {
        let frame_bytes = speex_nb_frame_bytes(voice_quality);
        let frames = payload.len() / frame_bytes;
        if frames == 0 {
            return None;
        }
        let mut out = Vec::with_capacity(frames * SPEEX_NB_FRAME_SAMPLES);
        for frame in payload.chunks_exact(frame_bytes) {
            let start = out.len();
            if let Ok(pcm) = self.inner.decode_packet_pcm_i16(frame) {
                out.extend_from_slice(&pcm);
            }
            out.resize(start + SPEEX_NB_FRAME_SAMPLES, 0);
        }
        Some(out)
    }
}

/// Stateful Speex narrowband encoder producing retail-sized `voice_speex` frames.
pub struct SpeexNbEncoder {
    inner: SpeexStreamEncoder,
    voice_quality: u8,
}

impl std::fmt::Debug for SpeexNbEncoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpeexNbEncoder")
            .field("voice_quality", &self.voice_quality)
            .finish_non_exhaustive()
    }
}

impl SpeexNbEncoder {
    pub fn new(voice_quality: u8) -> Option<Self> {
        let inner = SpeexStreamEncoder::new(
            SPEEX_NB_SAMPLE_RATE,
            speex_quality_for_voice_quality(voice_quality),
        )
        .ok()?;
        Some(Self {
            inner,
            voice_quality,
        })
    }

    pub fn voice_quality(&self) -> u8 {
        self.voice_quality
    }

    /// Encodes exactly one 160-sample frame into `speex_nb_frame_bytes()` bytes.
    ///
    /// The underlying encoder appends the Speex mode-15 terminator code; the retail
    /// `speex_bits_write(.., frame_bytes)` keeps only the first `frame_bytes` bytes, whose
    /// padding bits are the same `0` followed by `1`s, so truncation gives the retail frame.
    pub fn encode_frame(&mut self, pcm: &[i16]) -> Option<Vec<u8>> {
        if pcm.len() != SPEEX_NB_FRAME_SAMPLES {
            return None;
        }
        let frame_bytes = speex_nb_frame_bytes(self.voice_quality);
        let mut packet = self.inner.encode_frame(pcm).ok()?;
        if packet.len() < frame_bytes {
            return None;
        }
        packet.truncate(frame_bytes);
        Some(packet)
    }
}
