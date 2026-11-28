// Retail GoldSrc `sx_presets` 29x9 room reverb/echo table matching
// `crates/cs-client/src/audio/dsp.rs` (`hw.dll:0x1031c6c0..0x1031cad4`, `room_type 0..=28`).
// Columns: [room_lp, room_mod_depth, room_size, room_refl, room_rvblp, room_dly, room_feedback, room_dlylp, room_left]
export const ROOM_PRESETS = [
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, 0.0], // 0: Off (100% dry)
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.065, 0.1, 0.0, 0.01], // 1
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.02, 0.75, 0.0, 0.01], // 2
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.03, 0.78, 0.0, 0.02], // 3
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.06, 0.77, 0.0, 0.03], // 4
  [0.0, 0.0, 0.05, 0.85, 1.0, 0.008, 0.96, 2.0, 0.01], // 5
  [0.0, 0.0, 0.05, 0.88, 1.0, 0.01, 0.98, 2.0, 0.02], // 6
  [0.0, 0.0, 0.05, 0.92, 1.0, 0.015, 0.995, 2.0, 0.04], // 7
  [0.0, 0.0, 0.05, 0.84, 1.0, 0.0, 0.0, 2.0, 0.012], // 8
  [0.0, 0.0, 0.05, 0.9, 1.0, 0.0, 0.0, 2.0, 0.008], // 9
  [0.0, 0.0, 0.05, 0.95, 1.0, 0.0, 0.0, 2.0, 0.004], // 10
  [0.0, 0.0, 0.05, 0.7, 0.0, 0.0, 0.0, 2.0, 0.012], // 11
  [0.0, 0.0, 0.055, 0.78, 0.0, 0.0, 0.0, 2.0, 0.008], // 12
  [0.0, 0.0, 0.05, 0.86, 0.0, 0.0, 0.0, 2.0, 0.002], // 13
  [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 2.0, 0.01], // 14 (waterroom_type)
  [1.0, 0.0, 0.0, 0.0, 1.0, 0.06, 0.85, 2.0, 0.02], // 15
  [1.0, 0.0, 0.0, 0.0, 1.0, 0.2, 0.6, 2.0, 0.05], // 16
  [0.0, 0.0, 0.05, 0.8, 1.0, 0.0, 0.48, 2.0, 0.016], // 17
  [0.0, 0.0, 0.06, 0.9, 1.0, 0.0, 0.52, 2.0, 0.01], // 18
  [0.0, 0.0, 0.07, 0.94, 1.0, 0.3, 0.6, 2.0, 0.008], // 19
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.3, 0.42, 2.0, 0.0], // 20
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.35, 0.48, 2.0, 0.0], // 21
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.38, 0.6, 2.0, 0.0], // 22
  [0.0, 0.0, 0.05, 0.9, 1.0, 0.2, 0.28, 0.0, 0.0], // 23
  [0.0, 0.0, 0.07, 0.9, 1.0, 0.3, 0.4, 0.0, 0.0], // 24
  [0.0, 0.0, 0.09, 0.9, 1.0, 0.35, 0.5, 0.0, 0.0], // 25
  [0.0, 1.0, 0.01, 0.9, 0.0, 0.0, 0.0, 2.0, 0.05], // 26
  [0.0, 0.0, 0.0, 0.0, 1.0, 0.009, 0.999, 2.0, 0.04], // 27
  [0.0, 0.0, 0.001, 0.999, 0.0, 0.2, 0.8, 2.0, 0.05], // 28
];

class DelayLine {
  constructor(len) {
    this.buf = new Float32Array(Math.max(8, len | 0));
    this.idx = 0;
    this.lpState = 0.0;
  }

  readAt(delaySamples) {
    const len = this.buf.length;
    const d = Math.max(1, Math.min(len - 1, delaySamples | 0));
    const pos = (this.idx + len - d) % len;
    return this.buf[pos];
  }

  writeAdvance(val) {
    this.buf[this.idx] = val;
    this.idx = (this.idx + 1) % this.buf.length;
  }
}

/**
 * Deterministic wet-only stereo impulse response synthesized directly from retail GoldSrc
 * `RoomDsp` (`sx_presets[roomType]`) — zero white-noise fallback.
 */
export function synthesizeRoomDspIr(roomType, sampleRate = 22050) {
  const idx = roomType | 0;
  if (idx <= 0 || idx >= ROOM_PRESETS.length) {
    return null;
  }
  const sr = Math.max(11025, Math.min(48000, Math.round(sampleRate || 22050)));
  const row = ROOM_PRESETS[idx];
  const roomLp = row[0] !== 0.0;
  const roomModDepth = row[1];
  const roomSize = row[2];
  const roomRefl = row[3];
  const roomRvblp = row[4] !== 0.0;
  const roomDly = row[5];
  const roomFeedback = row[6];
  const roomDlylp = row[7];
  const roomLeft = row[8];

  const scale = Math.max(0.25, sr / 44100.0);
  const s = (n) => Math.max(16, Math.round(n * scale));
  const early = [new DelayLine(s(22050)), new DelayLine(s(22050))];
  const combs = [
    [new DelayLine(s(1557)), new DelayLine(s(1617)), new DelayLine(s(1491)), new DelayLine(s(1422))],
    [new DelayLine(s(1603)), new DelayLine(s(1663)), new DelayLine(s(1537)), new DelayLine(s(1468))],
  ];
  const echo = [new DelayLine(s(44100)), new DelayLine(s(44100))];
  const inputLp = [0.0, 0.0];
  let wetRamp = 0.0;
  let lfoPhase = 0.0;
  const tau = Math.PI * 2.0;

  const processFrame = (inL, inR) => {
    wetRamp += (1.0 - wetRamp) * 0.01;
    let l = inL;
    let r = inR;
    if (wetRamp > 1e-4) {
      lfoPhase = (lfoPhase + 2.5 / sr) % 1.0;
      const modOff = roomModDepth > 0.0 ? Math.sin(lfoPhase * tau) * roomModDepth * 18.0 : 0.0;

      let p0 = l;
      let p1 = r;
      if (roomLp) {
        inputLp[0] += (p0 - inputLp[0]) * 0.25;
        inputLp[1] += (p1 - inputLp[1]) * 0.25;
        p0 = inputLp[0];
        p1 = inputLp[1];
        l += (p0 - l) * wetRamp;
        r += (p1 - r) * wetRamp;
      }

      const leftD = Math.max(1, Math.round(roomLeft * sr + modOff));
      const sizeD = Math.max(4, Math.round(roomSize * sr + modOff));
      const reflLGain = roomRefl > 0.0 ? roomRefl : roomLeft > 0.0 ? 0.35 : 0.0;
      const reflL = early[0].readAt(leftD) * reflLGain;
      const reflR = early[1].readAt(sizeD) * roomRefl;
      early[0].writeAdvance(p0 + reflR * 0.25);
      early[1].writeAdvance(p1 + reflL * 0.25);

      let rvb0 = 0.0;
      let rvb1 = 0.0;
      if (roomSize > 0.0 && roomRefl > 0.0) {
        const combDelays = [
          [Math.max(8, (sizeD / 2) | 0), 0.72],
          [Math.max(12, ((sizeD * 3) / 4) | 0), 0.68],
          [Math.max(16, sizeD), 0.64],
          [Math.max(20, ((sizeD * 5) / 4) | 0), 0.60],
        ];
        for (let ch = 0; ch < 2; ch += 1) {
          const src = (ch === 0 ? p0 : p1) + (ch === 0 ? reflL : reflR) * 0.35;
          let sum = 0.0;
          for (let ci = 0; ci < 4; ci += 1) {
            const line = combs[ch][ci];
            const tap = line.readAt(combDelays[ci][0] + ch * 13);
            let filtered = tap;
            if (roomRvblp) {
              line.lpState += (tap - line.lpState) * 0.42;
              filtered = line.lpState;
            }
            const fb = Math.max(0.0, Math.min(0.88, combDelays[ci][1] * roomRefl));
            line.writeAdvance(src * 0.25 + filtered * fb);
            sum += filtered;
          }
          if (ch === 0) rvb0 = sum * roomRefl * 0.35;
          else rvb1 = sum * roomRefl * 0.35;
        }
      }

      let dly0 = 0.0;
      let dly1 = 0.0;
      if (roomDly > 0.0 && roomFeedback > 0.0) {
        const dlySamples = Math.max(8, Math.round(roomDly * sr));
        const dlylpNorm = Math.max(0.0, Math.min(1.0, roomDlylp * 0.5));
        const fb = Math.max(0.0, Math.min(0.85, roomFeedback));
        for (let ch = 0; ch < 2; ch += 1) {
          const line = echo[ch];
          const tap = line.readAt(dlySamples + ch * 37);
          let filt = tap;
          if (roomDlylp > 0.0) {
            line.lpState += (tap - line.lpState) * (1.0 - 0.55 * dlylpNorm);
            filt = line.lpState;
          }
          const src = ch === 0 ? p0 + rvb0 : p1 + rvb1;
          line.writeAdvance(src * 0.35 + filt * fb);
          if (ch === 0) dly0 = filt;
          else dly1 = filt;
        }
      }

      const wetL = (reflL + rvb0 + dly0) * 0.55;
      const wetR = (reflR + rvb1 + dly1) * 0.55;
      l += wetL * wetRamp;
      r += wetR * wetRamp;
    }
    return [Math.max(-1.0, Math.min(1.0, l)), Math.max(-1.0, Math.min(1.0, r))];
  };

  for (let i = 0; i < 600; i += 1) {
    processFrame(0.0, 0.0);
  }

  const maxLen = Math.floor((sr * 3) / 2);
  const left = new Float32Array(maxLen);
  const right = new Float32Array(maxLen);

  const [l0, r0] = processFrame(0.5, 0.5);
  left[0] = Math.max(-1.0, Math.min(1.0, (l0 - 0.5) * 2.0));
  right[0] = Math.max(-1.0, Math.min(1.0, (r0 - 0.5) * 2.0));

  let lastNonzero = 0;
  for (let i = 1; i < maxLen; i += 1) {
    const [l, r] = processFrame(0.0, 0.0);
    const wl = Math.max(-1.0, Math.min(1.0, l * 2.0));
    const wr = Math.max(-1.0, Math.min(1.0, r * 2.0));
    if (Math.abs(wl) > 1e-4 || Math.abs(wr) > 1e-4) {
      lastNonzero = i;
    }
    left[i] = wl;
    right[i] = wr;
  }

  const trimmedLen = Math.max(256, Math.min(maxLen, lastNonzero + 64));
  return {
    sampleRate: sr,
    left: left.subarray(0, trimmedLen),
    right: right.subarray(0, trimmedLen),
  };
}

/**
 * Downsamples mono `Float32Array` microphone PCM from browser `srcRate` (e.g. 48 kHz) to
 * `dstRate` (e.g. 24 kHz Opus or 8 kHz GoldSrc Speex) with box-averaged anti-aliasing.
 */
export function downsampleMono(input, srcRate, dstRate) {
  if (!input || input.length === 0) return new Float32Array(0);
  const sRate = Number(srcRate) || 0;
  const dRate = Number(dstRate) || 0;
  if (sRate <= 0 || dRate <= 0 || sRate <= dRate) {
    return Float32Array.from(input);
  }
  const ratio = sRate / dRate;
  const outLen = Math.max(1, Math.floor(input.length / ratio));
  const out = new Float32Array(outLen);
  for (let i = 0; i < outLen; i += 1) {
    const start = Math.floor(i * ratio);
    const end = Math.min(input.length, Math.max(start + 1, Math.floor((i + 1) * ratio)));
    let sum = 0.0;
    for (let j = start; j < end; j += 1) {
      sum += input[j];
    }
    out[i] = sum / (end - start);
  }
  return out;
}

const MIC_WORKLET_SOURCE = `
class Cs16MicProcessor extends AudioWorkletProcessor {
  constructor() {
    super();
    this._buf = new Float32Array(480);
    this._pos = 0;
  }
  process(inputs) {
    const ch = inputs && inputs[0] && inputs[0][0];
    if (!ch || ch.length === 0) return true;
    for (let i = 0; i < ch.length; i += 1) {
      this._buf[this._pos++] = ch[i];
      if (this._pos >= this._buf.length) {
        const chunk = this._buf.slice();
        this.port.postMessage(chunk, [chunk.buffer]);
        this._pos = 0;
      }
    }
    return true;
  }
}
registerProcessor('cs16-mic-processor', Cs16MicProcessor);
`;

export class WebAudioMixer {
  constructor(readFileFn, { onMicPcm = null, micSampleRate = 24000 } = {}) {
    this.readFileFn = readFileFn;
    this.onMicPcm = typeof onMicPcm === 'function' ? onMicPcm : null;
    this.micSampleRate = Math.max(8000, Math.min(48000, Number(micSampleRate) || 24000));
    this.ctx = null;
    this.bufferCache = new Map();
    this.roomIrCache = new Map();
    this.activeChannels = new Map();
    this.pendingChannelUpdates = new Map();
    this.untrackedSources = new Set();
    this.channelGen = new Map();
    this.stopAllGen = 0;
    this.voiceNextAt = new Map();
    this.unlocked = false;

    this.dryGain = null;
    this.wetGain = null;
    this.convolver = null;
    this.underwaterFilter = null;
    this.masterGain = null;

    this.musicEntry = null;
    this.musicGen = 0;
    this.roomType = 0;

    this.micCapturing = false;
    this._micGen = 0;
    this._micStream = null;
    this._micSource = null;
    this._micNode = null;
    this._micSink = null;
    this._micWorkletLoaded = false;
    this._micWorkletUrl = null;
  }

  unlock() {
    const win = typeof window !== 'undefined' ? window : globalThis;
    if (!this.ctx && (win.AudioContext || win.webkitAudioContext)) {
      const Ctor = win.AudioContext || win.webkitAudioContext;
      this.ctx = new Ctor();
      this._initGraph();
    }
    if (this.ctx && this.ctx.state === 'suspended') {
      this.ctx.resume().catch(() => {});
    }
    this.unlocked = true;
  }

  /**
   * Clears any previously cached decode failures when new VFS layers finish mounting
   * so replacement or newly arrived FastDL audio files can be decoded cleanly.
   */
  onVfsMounted() {
    for (const [k, v] of [...this.bufferCache.entries()]) {
      if (v === null) {
        this.bufferCache.delete(k);
      }
    }
  }

  _initGraph() {
    if (!this.ctx || this.masterGain) return;
    this.dryGain = this.ctx.createGain();
    this.dryGain.gain.value = 1.0;

    this.wetGain = this.ctx.createGain();
    this.wetGain.gain.value = 0.0;

    this.convolver = this.ctx.createConvolver();
    this.convolver.normalize = false;
    this.underwaterFilter = this.ctx.createBiquadFilter();
    this.underwaterFilter.type = 'lowpass';
    this.underwaterFilter.frequency.value = 22000;
    this.underwaterFilter.Q.value = 0.7;

    this.masterGain = this.ctx.createGain();
    this.masterGain.gain.value = 1.0;

    this.dryGain.connect(this.underwaterFilter);
    this.convolver.connect(this.wetGain);
    this.wetGain.connect(this.underwaterFilter);
    this.underwaterFilter.connect(this.masterGain);
    this.masterGain.connect(this.ctx.destination);
  }

  async processEvents(events) {
    if (!Array.isArray(events)) return;
    for (let i = 0; i < events.length; i += 1) {
      const ev = events[i];
      if (!ev) continue;
      if (ev.kind === 'set_voice_capture') {
        this.setVoiceCapture(Boolean(ev.active));
        continue;
      }
      if (!this.unlocked || !this.ctx) continue;
      this._initGraph();
      switch (ev.kind) {
        case 'stop_all':
          this._stopAllSfx();
          break;
        case 'stop_channel':
          this._stopChannel(ev.entity, ev.channel);
          break;
        case 'update_channel':
          this._updateChannel(ev);
          break;
        case 'set_room_type': {
          const rt = ev.room_type | 0;
          const next = events[i + 1];
          if (rt > 0 && next && next.kind === 'set_room_ir' && (next.room_type | 0) === rt) {
            // Rust-synthesized RoomDsp IR for the same room follows immediately in this batch.
            this.roomType = rt;
            break;
          }
          this._setRoomType(rt);
          break;
        }
        case 'set_room_ir':
          this._setRoomIr(ev);
          break;
        case 'set_underwater':
          if (this.underwaterFilter) {
            this.underwaterFilter.frequency.setTargetAtTime(
              ev.underwater ? 550 : 22000,
              this.ctx.currentTime,
              0.04,
            );
          }
          break;
        case 'set_fade':
          if (this.masterGain) {
            this.masterGain.gain.setTargetAtTime(
              Math.min(Math.max(ev.gain ?? 1.0, 0), 1),
              this.ctx.currentTime,
              0.03,
            );
          }
          break;
        case 'play_music':
          this._playMusic(ev).catch(() => {});
          break;
        case 'set_music_volume':
          if (this.musicEntry?.gain) {
            this.musicEntry.gain.gain.value = Math.min(Math.max(ev.volume ?? 0, 0), 1);
          }
          break;
        case 'pause_music':
          this._pauseMusic();
          break;
        case 'resume_music':
          this._resumeMusic();
          break;
        case 'stop_music':
          this._stopMusic();
          break;
        case 'voice_pcm':
          this._playVoicePcm(ev);
          break;
        case 'play_2d':
        case 'play_3d':
          this._play(ev).catch(() => {});
          break;
        default:
          break;
      }
    }
  }

  setVoiceCapture(active) {
    if (active) {
      return this.startVoiceCapture();
    }
    this.stopVoiceCapture();
    return Promise.resolve(false);
  }

  async startVoiceCapture() {
    if (this.micCapturing) return true;
    if (
      typeof navigator === 'undefined' ||
      !navigator.mediaDevices ||
      typeof navigator.mediaDevices.getUserMedia !== 'function'
    ) {
      return false;
    }
    this.unlock();
    if (!this.ctx) return false;
    const myGen = ++this._micGen;
    this.micCapturing = true;

    let stream = null;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        audio: {
          channelCount: 1,
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
        video: false,
      });
    } catch {
      if (myGen === this._micGen) {
        this.micCapturing = false;
      }
      return false;
    }

    if (myGen !== this._micGen || !this.micCapturing || !this.ctx) {
      try {
        for (const track of stream.getTracks?.() || []) track.stop();
      } catch {}
      return false;
    }

    const srcRate = this.ctx.sampleRate || 48000;
    const emitMono = (raw) => {
      if (myGen !== this._micGen || !this.micCapturing || !this.onMicPcm) return;
      if (!raw || raw.length === 0) return;
      const targetRate = Math.min(srcRate, this.micSampleRate);
      const pcm = downsampleMono(raw, srcRate, targetRate);
      if (pcm.length > 0) {
        this.onMicPcm(pcm, targetRate);
      }
    };

    const source = this.ctx.createMediaStreamSource(stream);
    const sink = this.ctx.createGain();
    sink.gain.value = 0.0;
    let node = null;

    const canUseWorklet =
      this.ctx.audioWorklet &&
      typeof this.ctx.audioWorklet.addModule === 'function' &&
      typeof AudioWorkletNode === 'function' &&
      typeof Blob === 'function' &&
      typeof URL !== 'undefined' &&
      typeof URL.createObjectURL === 'function';

    if (canUseWorklet) {
      try {
        if (!this._micWorkletLoaded) {
          const blob = new Blob([MIC_WORKLET_SOURCE], { type: 'application/javascript' });
          this._micWorkletUrl = URL.createObjectURL(blob);
          await this.ctx.audioWorklet.addModule(this._micWorkletUrl);
          this._micWorkletLoaded = true;
        }
        if (myGen !== this._micGen || !this.micCapturing) {
          try {
            for (const track of stream.getTracks?.() || []) track.stop();
          } catch {}
          return false;
        }
        const worklet = new AudioWorkletNode(this.ctx, 'cs16-mic-processor', {
          numberOfInputs: 1,
          numberOfOutputs: 1,
          channelCount: 1,
        });
        worklet.port.onmessage = (msg) => {
          const data = msg?.data;
          if (data instanceof Float32Array) {
            emitMono(data);
          } else if (ArrayBuffer.isView(data)) {
            emitMono(new Float32Array(data.buffer, data.byteOffset, data.byteLength / 4));
          }
        };
        node = worklet;
      } catch {
        node = null;
      }
    }

    if (!node && typeof this.ctx.createScriptProcessor === 'function') {
      const proc = this.ctx.createScriptProcessor(1024, 1, 1);
      proc.onaudioprocess = (ev) => {
        const ch = ev?.inputBuffer?.getChannelData?.(0);
        if (ch) emitMono(ch);
      };
      node = proc;
    }

    if (!node) {
      try {
        for (const track of stream.getTracks?.() || []) track.stop();
      } catch {}
      this.micCapturing = false;
      return false;
    }

    source.connect(node);
    node.connect(sink);
    sink.connect(this.ctx.destination);

    this._micStream = stream;
    this._micSource = source;
    this._micNode = node;
    this._micSink = sink;
    return true;
  }

  stopVoiceCapture() {
    this._micGen += 1;
    this.micCapturing = false;
    try {
      if (this._micNode?.port) this._micNode.port.onmessage = null;
      if (this._micNode && 'onaudioprocess' in this._micNode) this._micNode.onaudioprocess = null;
      this._micSource?.disconnect?.();
      this._micNode?.disconnect?.();
      this._micSink?.disconnect?.();
    } catch {}
    if (this._micStream) {
      try {
        for (const track of this._micStream.getTracks?.() || []) {
          track.stop();
        }
      } catch {}
    }
    this._micStream = null;
    this._micSource = null;
    this._micNode = null;
    this._micSink = null;
  }

  _bumpChannelGen(key) {
    const next = (this.channelGen.get(key) || 0) + 1;
    this.channelGen.set(key, next);
    return next;
  }

  _stopChannel(entity, channel) {
    if (channel === 0 && entity !== 0) {
      const prefix = `${entity}:`;
      for (const [k, entry] of [...this.activeChannels.entries()]) {
        if (k.startsWith(prefix)) {
          this._bumpChannelGen(k);
          try { entry.src.stop(); } catch {}
          this.activeChannels.delete(k);
        }
      }
      for (const k of [...this.pendingChannelUpdates.keys()]) {
        if (k.startsWith(prefix)) {
          this.pendingChannelUpdates.delete(k);
        }
      }
      for (const k of [...this.channelGen.keys()]) {
        if (k.startsWith(prefix)) {
          this._bumpChannelGen(k);
        }
      }
      return;
    }
    const key = `${entity}:${channel}`;
    this._bumpChannelGen(key);
    this.pendingChannelUpdates.delete(key);
    const entry = this.activeChannels.get(key);
    if (entry) {
      try { entry.src.stop(); } catch {}
      this.activeChannels.delete(key);
    }
  }

  _stopAllSfx() {
    this.stopAllGen += 1;
    for (const [k, entry] of this.activeChannels.entries()) {
      this._bumpChannelGen(k);
      try { entry.src.stop(); } catch {}
    }
    this.activeChannels.clear();
    this.pendingChannelUpdates.clear();
    for (const src of this.untrackedSources) {
      try { src.stop(); } catch {}
    }
    this.untrackedSources.clear();
  }

  _updateChannel(ev) {
    const key = `${ev.entity}:${ev.channel}`;
    const entry = this.activeChannels.get(key);
    if (!entry) {
      // Sound may still be decoding asynchronously in `_play`; preserve latest spatial update.
      const prev = this.pendingChannelUpdates.get(key) || {};
      this.pendingChannelUpdates.set(key, {
        volume: ev.volume != null ? ev.volume : prev.volume,
        pitch: ev.pitch != null ? ev.pitch : prev.pitch,
        pan: ev.pan != null ? ev.pan : prev.pan,
        occluded: ev.occluded != null ? ev.occluded : prev.occluded,
      });
      return;
    }
    if (ev.volume != null && entry.gain) {
      entry.gain.gain.value = Math.min(Math.max(ev.volume, 0), 1.5);
    }
    if (ev.pitch != null && entry.src) {
      entry.src.playbackRate.value = Math.min(Math.max(ev.pitch, 50), 255) / 100.0;
    }
    if (ev.pan != null && entry.panner) {
      entry.panner.pan.value = Math.min(Math.max(ev.pan, -1), 1);
    }
    if (ev.occluded != null && entry.lpf && this.ctx) {
      entry.lpf.frequency.setTargetAtTime(ev.occluded ? 850 : 22000, this.ctx.currentTime, 0.02);
    }
  }

  _setRoomType(roomType) {
    const idx = Math.max(0, Math.min(ROOM_PRESETS.length - 1, roomType | 0));
    if (!this.ctx || !this.convolver || !this.wetGain) return;
    this.roomType = idx;
    if (idx === 0) {
      // Room type 0 is strictly 100% dry passthrough (matching GoldSrc `RoomDsp`).
      this.wetGain.gain.value = 0.0;
      return;
    }
    const sr = Math.max(11025, Math.min(48000, Math.round(this.ctx.sampleRate || 22050)));
    const cacheKey = `${idx}:${sr}`;
    let ir = this.roomIrCache.get(cacheKey);
    if (!ir) {
      const synth = synthesizeRoomDspIr(idx, sr);
      if (!synth || synth.left.length === 0) {
        this.wetGain.gain.value = 0.0;
        return;
      }
      ir = this.ctx.createBuffer(2, synth.left.length, synth.sampleRate);
      ir.getChannelData(0).set(synth.left);
      ir.getChannelData(1).set(synth.right);
      this.roomIrCache.set(cacheKey, ir);
    }
    this.convolver.normalize = false;
    this.convolver.buffer = ir;
    this.wetGain.gain.value = 1.0;
  }

  _setRoomIr(ev) {
    if (!this.ctx || !this.convolver || !this.wetGain) return;
    const rt = ev.room_type | 0;
    this.roomType = rt;
    if (rt <= 0 || !ev.left || !ev.right || ev.left.length === 0) {
      this.wetGain.gain.value = 0.0;
      return;
    }
    const sr = Math.max(8000, Math.min(96000, ev.sample_rate || 22050));
    const len = Math.min(ev.left.length, ev.right.length);
    const ir = this.ctx.createBuffer(2, len, sr);
    ir.getChannelData(0).set(ev.left.subarray ? ev.left.subarray(0, len) : ev.left.slice(0, len));
    ir.getChannelData(1).set(ev.right.subarray ? ev.right.subarray(0, len) : ev.right.slice(0, len));
    this.convolver.normalize = false;
    this.convolver.buffer = ir;
    this.wetGain.gain.value = 1.0;
  }

  _normalizeAudioPath(rawPath, defaultPrefix) {
    const lower = String(rawPath || '').replace(/\\/g, '/').toLowerCase();
    if (lower.startsWith('sound/') || lower.startsWith('media/')) {
      return lower;
    }
    return `${defaultPrefix}/${lower}`;
  }

  async _loadBuffer(rawPath, defaultPrefix = 'sound') {
    const norm = this._normalizeAudioPath(rawPath, defaultPrefix);
    if (this.bufferCache.has(norm)) return this.bufferCache.get(norm);
    const bytes = this.readFileFn?.(norm);
    // Never cache `!bytes` misses: VFS may still be mounting or FastDL may still be pending.
    if (!bytes || bytes.byteLength === 0) {
      return null;
    }
    try {
      const copy = bytes.slice().buffer;
      const decoded = await this.ctx.decodeAudioData(copy);
      this.bufferCache.set(norm, decoded);
      return decoded;
    } catch {
      this.bufferCache.set(norm, null);
      return null;
    }
  }

  async _playMusic(ev) {
    this._stopMusic();
    const gen = ++this.musicGen;
    const buffer = await this._loadBuffer(ev.path, 'media');
    if (!buffer || !this.ctx || gen !== this.musicGen) return;
    const src = this.ctx.createBufferSource();
    src.buffer = buffer;
    src.loop = Boolean(ev.looping);
    const gain = this.ctx.createGain();
    gain.gain.value = Math.min(Math.max(ev.volume ?? 0.5, 0), 1);
    src.connect(gain);
    gain.connect(this.ctx.destination);
    src.start();
    this.musicEntry = { src, gain, buffer, loop: src.loop, startedAt: this.ctx.currentTime, offset: 0, paused: false };
  }

  // `mp3 pause` / `cd pause`: a BufferSource cannot pause, so remember the position and restart there.
  _pauseMusic() {
    const m = this.musicEntry;
    if (!m || m.paused || !this.ctx) return;
    const dur = m.buffer.duration || 1;
    const played = m.offset + (this.ctx.currentTime - m.startedAt);
    m.offset = m.loop ? played % dur : Math.min(played, dur);
    m.paused = true;
    try { m.src.stop(); } catch {}
  }

  _resumeMusic() {
    const m = this.musicEntry;
    if (!m || !m.paused || !this.ctx) return;
    const src = this.ctx.createBufferSource();
    src.buffer = m.buffer;
    src.loop = m.loop;
    src.connect(m.gain);
    src.start(0, m.offset);
    m.src = src;
    m.startedAt = this.ctx.currentTime;
    m.paused = false;
  }

  _stopMusic() {
    this.musicGen += 1;
    if (this.musicEntry) {
      try { this.musicEntry.src.stop(); } catch {}
      this.musicEntry = null;
    }
  }

  _playVoicePcm(ev) {
    if (!this.ctx || !ev.samples || ev.samples.length === 0) return;
    const rate = Math.max(8000, Math.min(48000, ev.sample_rate || 24000));
    const buf = this.ctx.createBuffer(1, ev.samples.length, rate);
    buf.getChannelData(0).set(ev.samples);
    const src = this.ctx.createBufferSource();
    src.buffer = buf;
    const gain = this.ctx.createGain();
    gain.gain.value = Math.min(Math.max(ev.volume ?? 1.0, 0), 4.0);
    src.connect(gain);
    gain.connect(this.ctx.destination);

    const now = this.ctx.currentTime;
    const prevEnd = this.voiceNextAt.get(ev.speaker) ?? now;
    const startAt = Math.max(now, prevEnd);
    src.start(startAt);
    this.voiceNextAt.set(ev.speaker, startAt + buf.duration);
  }

  async _play(ev) {
    const isTracked =
      ev.entity != null && ev.channel != null && (ev.entity !== 0 || ev.channel !== 0);
    const trackKey = isTracked ? `${ev.entity}:${ev.channel}` : null;
    const myStopAllGen = this.stopAllGen;
    const myChanGen = trackKey ? this._bumpChannelGen(trackKey) : 0;
    if (trackKey) {
      this.pendingChannelUpdates.delete(trackKey);
    }

    const buffer = await this._loadBuffer(ev.path, 'sound');
    if (!buffer || !this.ctx || !this.dryGain) return;
    if (myStopAllGen !== this.stopAllGen) return;
    if (trackKey && this.channelGen.get(trackKey) !== myChanGen) return;

    const hasLoopSec =
      ev.loop_start_sec != null && ev.loop_end_sec != null && ev.loop_end_sec > ev.loop_start_sec;
    const hasLegacyLoop =
      !hasLoopSec && ev.loop_start != null && ev.loop_end != null && ev.loop_end > ev.loop_start;
    const isLooping = hasLoopSec || hasLegacyLoop;
    const keepAlive = Boolean(ev.is_static || isLooping);

    let vol = ev.volume ?? 1.0;
    let pan = 0.0;
    let pitch = ev.pitch ?? 100;
    let occluded = Boolean(ev.occluded);
    if (ev.kind === 'play_3d' && ev.pos && ev.listener) {
      const dx = ev.pos[0] - ev.listener[0];
      const dy = ev.pos[1] - ev.listener[1];
      const dz = ev.pos[2] - ev.listener[2];
      const dist = Math.hypot(dx, dy, dz);
      const atten = ev.attenuation ?? 0.8;
      if (atten > 0) {
        const gain = Math.max(0, 1.0 - (dist * atten) / 1000.0);
        if (!keepAlive && gain <= 0.005) return;
        vol *= gain;
      }
      if (ev.right && dist > 1e-3) {
        const dot = (dx * ev.right[0] + dy * ev.right[1] + dz * ev.right[2]) / dist;
        pan = Math.min(Math.max(dot * 0.85, -1), 1);
      }
      if (occluded) {
        vol *= 0.65;
      }
    }

    // Apply any `update_channel` spatial updates that arrived while `_loadBuffer` was decoding.
    if (trackKey && this.pendingChannelUpdates.has(trackKey)) {
      const pending = this.pendingChannelUpdates.get(trackKey);
      this.pendingChannelUpdates.delete(trackKey);
      if (pending.volume != null) vol = pending.volume;
      if (pending.pan != null) pan = Math.min(Math.max(pending.pan, -1), 1);
      if (pending.pitch != null) pitch = pending.pitch;
      if (pending.occluded != null) occluded = Boolean(pending.occluded);
    }

    if (!keepAlive && vol <= 0.002) return;

    const src = this.ctx.createBufferSource();
    src.buffer = buffer;
    src.playbackRate.value = Math.min(Math.max(pitch, 50), 255) / 100.0;

    if (hasLoopSec) {
      src.loop = true;
      src.loopStart = Math.max(0, Math.min(ev.loop_start_sec, buffer.duration));
      src.loopEnd = Math.max(src.loopStart, Math.min(ev.loop_end_sec, buffer.duration));
    } else if (hasLegacyLoop) {
      src.loop = true;
      src.loopStart = ev.loop_start / buffer.sampleRate;
      src.loopEnd = ev.loop_end / buffer.sampleRate;
    }

    const gain = this.ctx.createGain();
    gain.gain.value = Math.min(Math.max(vol, 0), 1.5);

    let tail = src;
    let lpf = null;
    if (ev.kind === 'play_3d' || occluded) {
      lpf = this.ctx.createBiquadFilter();
      lpf.type = 'lowpass';
      lpf.frequency.value = occluded ? 850 : 22000;
      tail.connect(lpf);
      tail = lpf;
    }
    let panner = null;
    if (
      (ev.kind === 'play_3d' || Math.abs(pan) > 0.01) &&
      typeof this.ctx.createStereoPanner === 'function'
    ) {
      panner = this.ctx.createStereoPanner();
      panner.pan.value = pan;
      tail.connect(panner);
      tail = panner;
    }
    tail.connect(gain);
    gain.connect(this.dryGain);
    if (this.convolver) {
      gain.connect(this.convolver);
    }

    if (trackKey) {
      const prev = this.activeChannels.get(trackKey);
      if (prev) {
        try { prev.src.stop(); } catch {}
      }
      const entry = { src, gain, panner, lpf };
      this.activeChannels.set(trackKey, entry);
      src.onended = () => {
        if (this.activeChannels.get(trackKey) === entry) {
          this.activeChannels.delete(trackKey);
        }
      };
    } else {
      this.untrackedSources.add(src);
      src.onended = () => {
        this.untrackedSources.delete(src);
      };
    }

    const delay = Math.max(0, ev.delay_sec ?? 0);
    src.start(this.ctx.currentTime + delay);
  }
}
