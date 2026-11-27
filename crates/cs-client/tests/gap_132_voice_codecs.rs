#![allow(clippy::chunks_exact_to_as_chunks, clippy::type_complexity)]
//! GAP-132: real `voice_speex` (Speex narrowband) decode/encode on the retail headerless wire
//! format, and a pure-Rust Opus backend for `wasm32`.
//!
//! Speex fixtures (`tests/fixtures/voice_speex/`) were generated once with the Xiph reference
//! implementation (libspeex 1.2.1, floating-point build, `speex_nb_mode`, VBR/DTX off, complexity
//! 3) on the 8 kHz mono 16-bit `input.raw` signal (25 frames of 160 samples):
//! * `q{0,2,4,6,8}.spx`      - `speex_encode_int` + `speex_bits_write` frames at that
//!   `SPEEX_SET_QUALITY`, concatenated with no header;
//! * `q{..}.ref.raw`         - libspeex `speex_decode_int` output (enhancer on) of those frames;
//! * `enc_q{4,8}.spx`        - frames produced by this crate's encoder, truncated to the retail
//!   frame size;
//! * `enc_q{4,8}.ref.raw`    - libspeex decode of those encoder frames.
//!
//! The Opus tests compare against the real `libopus` (the native backend) at run time.

use cs_client::audio::{
    SPEEX_NB_FRAME_SAMPLES, SpeexNbDecoder, SpeexNbEncoder, VoiceCodecKind, VoiceManager,
    sniff_voice_packet, speex_nb_frame_bytes, speex_nb_frame_count,
    speex_quality_for_voice_quality,
};
use cs_clientcore::VoiceEvent;

const INPUT: &[u8] = include_bytes!("fixtures/voice_speex/input.raw");

/// `(voice quality byte, libspeex quality, frame bytes, encoded fixture, reference PCM)`.
const SPEEX_CASES: [(u8, u8, usize, &[u8], &[u8]); 5] = [
    (
        1,
        0,
        6,
        include_bytes!("fixtures/voice_speex/q0.spx"),
        include_bytes!("fixtures/voice_speex/q0.ref.raw"),
    ),
    (
        2,
        2,
        15,
        include_bytes!("fixtures/voice_speex/q2.spx"),
        include_bytes!("fixtures/voice_speex/q2.ref.raw"),
    ),
    (
        3,
        4,
        20,
        include_bytes!("fixtures/voice_speex/q4.spx"),
        include_bytes!("fixtures/voice_speex/q4.ref.raw"),
    ),
    (
        4,
        6,
        28,
        include_bytes!("fixtures/voice_speex/q6.spx"),
        include_bytes!("fixtures/voice_speex/q6.ref.raw"),
    ),
    (
        5,
        8,
        38,
        include_bytes!("fixtures/voice_speex/q8.spx"),
        include_bytes!("fixtures/voice_speex/q8.ref.raw"),
    ),
];

fn pcm_le(bytes: &[u8]) -> Vec<i16> {
    bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

/// `(snr_db, max_abs_diff)` of `got` against `reference`.
fn compare(reference: &[i16], got: &[i16]) -> (f64, i32) {
    assert_eq!(reference.len(), got.len(), "PCM length mismatch");
    let (mut sig, mut err, mut max) = (0f64, 0f64, 0i32);
    for (&r, &g) in reference.iter().zip(got) {
        let d = i32::from(g) - i32::from(r);
        max = max.max(d.abs());
        err += f64::from(d * d);
        sig += f64::from(r) * f64::from(r);
    }
    (10.0 * (sig / err.max(1e-9)).log10(), max)
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

#[test]
fn gap_132_speex_frame_sizes_follow_retail_quality_map() {
    for (voice_q, speex_q, bytes, _, _) in SPEEX_CASES {
        assert_eq!(speex_quality_for_voice_quality(voice_q), speex_q);
        assert_eq!(speex_nb_frame_bytes(voice_q), bytes);
    }
    // Retail falls back to Speex quality 0 (6-byte frames) for every other quality byte.
    for voice_q in [0u8, 6, 9, 255] {
        assert_eq!(speex_nb_frame_bytes(voice_q), 6, "quality {voice_q}");
    }
    assert_eq!(speex_nb_frame_count(3, &[0u8; 59]), 2);
    assert_eq!(speex_nb_frame_count(3, &[0u8; 19]), 0);
}

#[test]
fn gap_132_speex_decode_matches_libspeex_reference_all_qualities() {
    for (voice_q, speex_q, bytes, encoded, reference) in SPEEX_CASES {
        assert_eq!(encoded.len(), bytes * 25, "fixture q{speex_q} framing");
        let reference = pcm_le(reference);
        let mut dec = SpeexNbDecoder::new().expect("decoder");
        let got = dec.decode(voice_q, encoded).expect("whole frames");
        assert_eq!(got.len(), 25 * SPEEX_NB_FRAME_SAMPLES);
        let (snr, max) = compare(&reference, &got);
        assert!(
            snr > 50.0 && max <= 10,
            "libspeex q{speex_q}: snr {snr:.1} dB, max diff {max} LSB"
        );
        // Frame-by-frame decoding keeps the same decoder state evolution as one big call.
        let mut dec2 = SpeexNbDecoder::new().expect("decoder");
        let mut stepped = Vec::new();
        for frame in encoded.chunks_exact(bytes) {
            stepped.extend(dec2.decode(voice_q, frame).expect("frame"));
        }
        assert_eq!(stepped, got);
    }
}

#[test]
fn gap_132_speex_encoder_frames_are_libspeex_decodable() {
    let input = pcm_le(INPUT);
    for (voice_q, mode, encoded, reference) in [
        (
            3u8,
            3u8,
            include_bytes!("fixtures/voice_speex/enc_q4.spx").as_slice(),
            include_bytes!("fixtures/voice_speex/enc_q4.ref.raw").as_slice(),
        ),
        (
            5u8,
            5u8,
            include_bytes!("fixtures/voice_speex/enc_q8.spx").as_slice(),
            include_bytes!("fixtures/voice_speex/enc_q8.ref.raw").as_slice(),
        ),
    ] {
        let bytes = speex_nb_frame_bytes(voice_q);
        // The stored bytes are frames of this encoder (truncated to retail size) that the real
        // libspeex decoded to `reference`; our decoder must agree with libspeex on them.
        let reference = pcm_le(reference);
        let got = SpeexNbDecoder::new()
            .unwrap()
            .decode(voice_q, encoded)
            .unwrap();
        let (snr, max) = compare(&reference, &got);
        assert!(
            snr > 50.0 && max <= 10,
            "voice q{voice_q}: snr {snr:.1} dB, max {max}"
        );

        // Fresh encoder output has the retail frame size and a narrowband mode header
        // (wideband bit 0 + 4-bit mode), and decodes to speech correlated with the input.
        let mut enc = SpeexNbEncoder::new(voice_q).expect("encoder");
        let mut wire = Vec::new();
        for frame in input.chunks_exact(SPEEX_NB_FRAME_SAMPLES) {
            let f = enc.encode_frame(frame).expect("frame");
            assert_eq!(f.len(), bytes, "retail frame size for quality {voice_q}");
            assert_eq!(f[0] >> 3, mode, "narrowband submode header");
            wire.extend(f);
        }
        let decoded = SpeexNbDecoder::new()
            .unwrap()
            .decode(voice_q, &wire)
            .unwrap();
        let corr = (0..60usize)
            .map(|lag| {
                let (mut xy, mut xx, mut yy) = (0f64, 0f64, 0f64);
                for i in 0..decoded.len() - lag {
                    let (x, y) = (f64::from(input[i]), f64::from(decoded[i + lag]));
                    xy += x * y;
                    xx += x * x;
                    yy += y * y;
                }
                xy / (xx * yy).sqrt()
            })
            .fold(0f64, f64::max);
        assert!(
            corr > 0.6,
            "voice q{voice_q}: encode->decode correlation {corr:.2}"
        );
    }
    assert!(
        SpeexNbEncoder::new(3)
            .unwrap()
            .encode_frame(&input[..159])
            .is_none(),
        "encoder only accepts whole 160-sample frames"
    );
}

fn speex_manager(quality: u8) -> VoiceManager {
    let mut mgr = VoiceManager::new();
    mgr.handle_event(
        VoiceEvent::Init {
            codec: "voice_speex".to_string(),
            quality,
        },
        0.0,
    );
    assert_eq!(mgr.codec(), VoiceCodecKind::SpeexNb { quality });
    mgr
}

#[test]
fn gap_132_voice_manager_decodes_retail_speex_not_adpcm_static() {
    let (voice_q, _, bytes, encoded, reference) = SPEEX_CASES[2];
    let reference = pcm_le(reference);
    let mut mgr = speex_manager(voice_q);
    // Three packets of 5, 10 and 10 frames: whole frames per packet, no header or sequence.
    let mut offset = 0;
    for (i, frames) in [5usize, 10, 10].into_iter().enumerate() {
        let pkt = encoded[offset..offset + frames * bytes].to_vec();
        offset += frames * bytes;
        assert_eq!(
            sniff_voice_packet(&pkt, mgr.codec()),
            cs_client::audio::SniffedVoicePacket::SpeexNb { quality: voice_q }
        );
        mgr.handle_event(
            VoiceEvent::Data {
                player_slot: 7,
                data: pkt,
            },
            1.0 + 0.02 * i as f64,
        );
    }
    let out = mgr.drain_decoded(true);
    assert_eq!(out.len(), 3);
    let mut pcm = Vec::new();
    for (slot, rate, samples) in &out {
        assert_eq!((*slot, *rate), (7, 8_000));
        pcm.extend(samples.iter().map(|&s| (s * 32_768.0).round() as i16));
    }
    let (snr, max) = compare(&reference, &pcm);
    assert!(
        snr > 50.0 && max <= 10,
        "manager decode snr {snr:.1} dB, max {max}"
    );
}

#[test]
fn gap_132_unframed_bytes_are_never_decoded_as_adpcm() {
    let (voice_q, _, bytes, encoded, _) = SPEEX_CASES[2];
    // 1. A Speex server: payloads shorter than one frame are dropped; a trailing partial
    //    frame is ignored (ReVoice `VoiceCodec_Frame::Decompress`; Valve's DLL is not
    //    shipped so this could not be re-checked against the binary).
    let mut mgr = speex_manager(voice_q);
    mgr.handle_event(
        VoiceEvent::Data {
            player_slot: 1,
            data: encoded[..bytes - 1].to_vec(),
        },
        1.0,
    );
    assert!(mgr.drain_decoded(true).is_empty());
    // (the jitter buffer primes on two packets)
    for t in [1.1, 1.12] {
        mgr.handle_event(
            VoiceEvent::Data {
                player_slot: 1,
                data: encoded[..2 * bytes + 7].to_vec(),
            },
            t,
        );
    }
    let out = mgr.drain_decoded(true);
    assert_eq!(out.len(), 2);
    assert!(
        out.iter()
            .all(|(_, _, s)| s.len() == 2 * SPEEX_NB_FRAME_SAMPLES)
    );

    // 2. An Opus server receiving unframed bytes must drop them rather than guess ADPCM.
    let mut opus = VoiceManager::new();
    opus.handle_event(
        VoiceEvent::Init {
            codec: "voice_opus".to_string(),
            quality: 4,
        },
        0.0,
    );
    for i in 0..4 {
        opus.handle_event(
            VoiceEvent::Data {
                player_slot: 2,
                data: encoded[..60].to_vec(),
            },
            2.0 + 0.02 * f64::from(i),
        );
    }
    assert!(
        opus.drain_decoded(true).is_empty(),
        "unframed bytes decoded as audio"
    );
    assert!(opus.active_speakers(2.1).is_empty());
}

#[test]
fn gap_132_speex_malformed_packets_never_panic() {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for voice_q in [0u8, 1, 2, 3, 4, 5, 9] {
        let mut dec = SpeexNbDecoder::new().unwrap();
        for _ in 0..2_000 {
            let len = (xorshift(&mut seed) % 130) as usize;
            let buf: Vec<u8> = (0..len).map(|_| xorshift(&mut seed) as u8).collect();
            if let Some(pcm) = dec.decode(voice_q, &buf) {
                assert_eq!(pcm.len() % SPEEX_NB_FRAME_SAMPLES, 0);
                assert_eq!(
                    pcm.len() / SPEEX_NB_FRAME_SAMPLES,
                    buf.len() / speex_nb_frame_bytes(voice_q)
                );
            } else {
                assert!(buf.len() < speex_nb_frame_bytes(voice_q));
            }
        }
    }
    // Truncations and bit flips of a valid stream also decode to whole silent/garbled frames.
    let (voice_q, _, _, encoded, _) = SPEEX_CASES[3];
    let mut dec = SpeexNbDecoder::new().unwrap();
    for cut in 0..encoded.len().min(200) {
        let _ = dec.decode(voice_q, &encoded[..cut]);
    }
    let mut corrupt = encoded.to_vec();
    for i in (0..corrupt.len()).step_by(3) {
        corrupt[i] ^= 0xA5;
    }
    let pcm = dec.decode(voice_q, &corrupt).unwrap();
    assert_eq!(pcm.len(), 25 * SPEEX_NB_FRAME_SAMPLES);
    // Through the manager: junk never panics either.
    let mut mgr = speex_manager(2);
    for i in 0..300u32 {
        let len = (xorshift(&mut seed) % 90) as usize;
        let data: Vec<u8> = (0..len).map(|_| xorshift(&mut seed) as u8).collect();
        mgr.handle_event(
            VoiceEvent::Data {
                player_slot: (i % 4) as u8,
                data,
            },
            1.0 + 0.02 * f64::from(i),
        );
        let _ = mgr.drain_decoded(true);
    }
}

#[test]
fn gap_132_speex_outbound_is_headerless_retail_frames_and_loops_back() {
    let mut mgr = speex_manager(3);
    mgr.set_steam_compat(false);
    // 100 ms of a 300 Hz tone at 8 kHz (exactly 5 frames) plus a 70-sample tail.
    let tone: Vec<f32> = (0..870)
        .map(|i| 0.4 * (2.0 * std::f32::consts::PI * 300.0 * i as f32 / 8_000.0).sin())
        .collect();
    mgr.set_recording(true);
    mgr.push_mic_samples(&tone, 8_000, 1.0, true, true, 0.5, 5.0);
    let mut out = mgr.take_outgoing();
    assert_eq!(out.len(), 5, "one packet per whole 160-sample frame");
    assert!(
        out.iter().all(|p| p.len() == 20),
        "retail quality-3 frame is 20 bytes"
    );
    // Releasing the key flushes the zero-padded partial frame (`bFinal`).
    mgr.set_recording(false);
    out.extend(mgr.take_outgoing());
    assert_eq!(out.len(), 6);
    assert!(out.iter().all(|p| p.len() == 20));
    // Loopback decoded the five whole frames through the same wire path (slot 255).
    let looped = mgr.drain_decoded(true);
    let samples: usize = looped
        .iter()
        .filter(|(slot, rate, _)| *slot == 255 && *rate == 8_000)
        .map(|(_, _, s)| s.len())
        .sum();
    assert_eq!(samples, 5 * SPEEX_NB_FRAME_SAMPLES);

    // A second client decodes what we emitted and hears the tone.
    let mut rx = speex_manager(3);
    for (i, pkt) in out.iter().enumerate() {
        rx.handle_event(
            VoiceEvent::Data {
                player_slot: 9,
                data: pkt.clone(),
            },
            2.0 + 0.02 * i as f64,
        );
    }
    let decoded: Vec<f32> = rx
        .drain_decoded(true)
        .into_iter()
        .flat_map(|(_, _, s)| s)
        .collect();
    assert_eq!(decoded.len(), 6 * SPEEX_NB_FRAME_SAMPLES);
    let rms = |s: &[f32]| (s.iter().map(|v| v * v).sum::<f32>() / s.len() as f32).sqrt();
    let heard = rms(&decoded[2 * SPEEX_NB_FRAME_SAMPLES..5 * SPEEX_NB_FRAME_SAMPLES]);
    let sent = rms(&tone[2 * SPEEX_NB_FRAME_SAMPLES..5 * SPEEX_NB_FRAME_SAMPLES]);
    assert!(
        heard > 0.5 * sent && heard < 2.0 * sent,
        "decoded RMS {heard} vs sent {sent}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
mod opus {
    use super::{compare, xorshift};
    use cs_client::audio::PureOpusCodec;

    fn speech_like(rate: u32, seconds: f32) -> Vec<i16> {
        let n = (rate as f32 * seconds) as usize;
        let mut phase = 0f32;
        let mut seed = 0x1234_5678_9abc_def1u64;
        (0..n)
            .map(|i| {
                let t = i as f32 / rate as f32;
                let f0 = 110.0 + 60.0 * (2.0 * std::f32::consts::PI * 0.7 * t).sin();
                phase += 2.0 * std::f32::consts::PI * f0 / rate as f32;
                let voiced: f32 = [(1.0, 1.0), (2.0, 0.7), (3.0, 0.5), (4.0, 0.35), (5.0, 0.25)]
                    .iter()
                    .map(|(h, a)| a * (h * phase).sin())
                    .sum();
                let env = 0.5 + 0.5 * (2.0 * std::f32::consts::PI * 3.0 * t).sin();
                let noise = (xorshift(&mut seed) % 300) as f32 - 150.0;
                (voiced * env * 5_000.0 + noise).clamp(-32_768.0, 32_767.0) as i16
            })
            .collect()
    }

    fn libopus_encode(rate: u32, pcm: &[i16]) -> Vec<Vec<u8>> {
        let mut enc =
            opus::Encoder::new(rate, opus::Channels::Mono, opus::Application::Voip).unwrap();
        enc.set_bitrate(opus::Bitrate::Bits(24_000)).unwrap();
        pcm.chunks_exact(rate as usize / 50)
            .map(|f| {
                let mut out = vec![0u8; 512];
                let n = enc.encode(f, &mut out).unwrap();
                out.truncate(n);
                out
            })
            .collect()
    }

    #[test]
    fn gap_132_pure_opus_decodes_libopus_packets() {
        for (rate, min_snr) in [(24_000u32, 60.0), (8_000, 60.0), (16_000, 35.0)] {
            let pcm = speech_like(rate, 1.5);
            let packets = libopus_encode(rate, &pcm);
            let mut reference = opus::Decoder::new(rate, opus::Channels::Mono).unwrap();
            let mut pure = PureOpusCodec::new().unwrap();
            let (mut want, mut got) = (Vec::new(), Vec::new());
            for p in &packets {
                let mut out = vec![0i16; rate as usize / 50 * 6];
                let n = reference.decode(p, &mut out, false).unwrap();
                want.extend_from_slice(&out[..n]);
                got.extend(pure.decode_frame(3, rate, Some(p)).expect("pure decode"));
            }
            let (snr, max) = compare(&want, &got);
            assert!(
                snr >= min_snr,
                "{rate} Hz: pure-Rust decode vs libopus snr {snr:.1} dB (max diff {max})"
            );
        }
    }

    #[test]
    fn gap_132_pure_opus_encoder_output_decodes_in_libopus() {
        let rate = 24_000u32;
        let pcm: Vec<i16> = (0..rate as usize)
            .map(|i| {
                (9_000.0 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin())
                    as i16
            })
            .collect();
        let mut pure = PureOpusCodec::new().unwrap();
        let mut reference = opus::Decoder::new(rate, opus::Channels::Mono).unwrap();
        let mut decoded = Vec::new();
        let mut bytes = 0usize;
        for frame in pcm.chunks_exact(480) {
            let pkt = pure.encode_frame(frame).expect("pure encode");
            bytes += pkt.len();
            let mut out = vec![0i16; 480 * 6];
            let n = reference
                .decode(&pkt, &mut out, false)
                .expect("libopus decodes pure packet");
            assert_eq!(n, 480);
            decoded.extend_from_slice(&out[..n]);
        }
        assert!(
            bytes / 50 < 120,
            "24 kbit/s VoIP frames should be small, got {}",
            bytes / 50
        );
        // Ignore the codec start-up transient; the steady tone keeps its level and pitch.
        let tail = &decoded[4_800..];
        let rms =
            (tail.iter().map(|&s| f64::from(s).powi(2)).sum::<f64>() / tail.len() as f64).sqrt();
        let crossings = tail.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
        let hz = crossings as f64 / 2.0 / (tail.len() as f64 / f64::from(rate));
        assert!((rms - 6_364.0).abs() < 1_800.0, "rms {rms}");
        assert!((hz - 440.0).abs() < 20.0, "pitch {hz} Hz");
        // And it decodes in the pure decoder too (round trip within the pure codec).
        let mut again = PureOpusCodec::new().unwrap();
        let pkt = again.encode_frame(&pcm[..480]).unwrap();
        assert_eq!(again.decode_frame(1, rate, Some(&pkt)).unwrap().len(), 480);
    }

    #[test]
    fn gap_132_pure_opus_plc_and_malformed_packets_never_panic() {
        let mut codec = PureOpusCodec::new().unwrap();
        let pcm = speech_like(24_000, 0.5);
        let packets = libopus_encode(24_000, &pcm);
        for p in &packets {
            codec.decode_frame(1, 24_000, Some(p)).unwrap();
        }
        // Lost frame -> exactly one 20 ms concealment frame.
        assert_eq!(codec.decode_frame(1, 24_000, None).unwrap().len(), 480);
        let mut seed = 0x0f0f_1234_dead_beefu64;
        for i in 0..4_000usize {
            let junk: Vec<u8> = match i % 3 {
                0 => (0..(xorshift(&mut seed) % 160) as usize)
                    .map(|_| xorshift(&mut seed) as u8)
                    .collect(),
                1 => {
                    let p = &packets[(xorshift(&mut seed) as usize) % packets.len()];
                    p[..(xorshift(&mut seed) as usize) % (p.len() + 1)].to_vec()
                }
                _ => {
                    let mut p = packets[(xorshift(&mut seed) as usize) % packets.len()].clone();
                    let at = (xorshift(&mut seed) as usize) % p.len();
                    p[at] = xorshift(&mut seed) as u8;
                    p
                }
            };
            // Result may be Some or None, but must never panic or exceed 120 ms.
            if let Some(out) = codec.decode_frame(2, 24_000, Some(&junk)) {
                assert!(out.len() <= 2_880);
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn gap_132_native_opus_plc_conceals_exactly_one_20ms_frame() {
    let mut tx = VoiceManager::new();
    tx.handle_event(
        VoiceEvent::Init {
            codec: "voice_opus".to_string(),
            quality: 4,
        },
        0.0,
    );
    tx.set_steam_compat(false);
    let mic: Vec<f32> = (0..1_440)
        .map(|i| 0.3 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 24_000.0).sin())
        .collect();
    tx.push_mic_samples(&mic, 24_000, 1.0, true, false, 0.5, 5.0);
    let pkts = tx.take_outgoing();
    assert_eq!(pkts.len(), 3);
    let mut rx = VoiceManager::new();
    for (i, idx) in [0usize, 2].into_iter().enumerate() {
        rx.handle_event(
            VoiceEvent::Data {
                player_slot: 2,
                data: pkts[idx].clone(),
            },
            1.0 + 0.02 * i as f64,
        );
    }
    let decoded = rx.drain_decoded(true);
    assert_eq!(decoded.len(), 3, "frame 0 + concealed frame 1 + frame 2");
    assert!(
        decoded
            .iter()
            .all(|(_, rate, pcm)| *rate == 24_000 && pcm.len() == 480),
        "every frame, including the PLC one, is exactly 20 ms"
    );
}
