// Run with `node --test web/transport.split.test.mjs web/ew1.test.mjs`.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  ROOM_PRESETS,
  WebAudioMixer,
  downsampleMono,
  synthesizeRoomDspIr
} from './audio.js';
import {
  WebGameTransport,
  WebRtcGuestTransport,
  WebRtcHostHub,
  deriveServerInfoUrl,
  isRelayUrl
} from './transport.js';
import { shouldHideTopbar, watchDevicePixelRatio } from './app.js';
import { WebInputController } from './input.js';
import {
  MAX_VFS_ZIP_BYTES,
  MAX_VFS_ZIP_ENTRIES,
  mountFromDirectoryPicker,
  mountFromZipBytes
} from './vfs_loader.js';

const __dirname = path.dirname(fileURLToPath(import.meta.url));

function makeMockAudioContext({ sampleRate = 48000, decodeImpl, withWorklet = false } = {}) {
  const createdSources = [];
  const createdGains = [];
  const createdPanners = [];
  const createdFilters = [];
  const createdConvolvers = [];
  let scriptProc = null;

  const ctx = {
    sampleRate,
    state: 'running',
    currentTime: 0,
    destination: { kind: 'destination' },
    resume: async () => {},
    createGain() {
      const g = {
        gain: { value: 1.0, setTargetAtTime(v) { this.value = v; } },
        connect() {},
        disconnect() {}
      };
      createdGains.push(g);
      return g;
    },
    createConvolver() {
      const c = { normalize: false, buffer: null, connect() {} };
      createdConvolvers.push(c);
      return c;
    },
    createBiquadFilter() {
      const f = {
        type: 'lowpass',
        frequency: { value: 22000, setTargetAtTime(v) { this.value = v; } },
        Q: { value: 0.7 },
        connect() {}
      };
      createdFilters.push(f);
      return f;
    },
    createStereoPanner() {
      const p = { pan: { value: 0 }, connect() {} };
      createdPanners.push(p);
      return p;
    },
    createBuffer(channels, length, rate) {
      const data = Array.from({ length: channels }, () => new Float32Array(length));
      return {
        numberOfChannels: channels,
        length,
        sampleRate: rate,
        duration: length / rate,
        getChannelData: (ch) => data[ch]
      };
    },
    createBufferSource() {
      const s = {
        buffer: null,
        loop: false,
        loopStart: 0,
        loopEnd: 0,
        playbackRate: { value: 1 },
        started: false,
        stopped: false,
        onended: null,
        connect() {},
        start() { this.started = true; },
        stop() { this.stopped = true; }
      };
      createdSources.push(s);
      return s;
    },
    createMediaStreamSource(stream) {
      return { stream, connect() {}, disconnect() {} };
    },
    createScriptProcessor() {
      scriptProc = { onaudioprocess: null, connect() {}, disconnect() {} };
      return scriptProc;
    },
    decodeAudioData: decodeImpl || (async () => ({
      duration: 2.0,
      sampleRate: 22050,
      numberOfChannels: 1,
      length: 44100
    }))
  };

  if (withWorklet) {
    ctx.audioWorklet = {
      modules: [],
      async addModule(url) {
        this.modules.push(url);
      }
    };
  }

  return {
    ctx,
    createdSources,
    createdGains,
    createdPanners,
    createdFilters,
    createdConvolvers,
    getScriptProc: () => scriptProc
  };
}

function buildMinimalZip(entries, { overrideEntryCount = null, overrideUncompSize = null } = {}) {
  const localChunks = [];
  const cdChunks = [];
  let offset = 0;

  for (const e of entries) {
    const nameBytes = new TextEncoder().encode(e.name);
    const data = e.data instanceof Uint8Array ? e.data : new Uint8Array(e.data);
    const method = e.method ?? 0;
    const uncompSize = overrideUncompSize ?? e.uncompSize ?? data.byteLength;

    const lh = new Uint8Array(30 + nameBytes.byteLength);
    const lhv = new DataView(lh.buffer);
    lhv.setUint32(0, 0x04034b50, true);
    lhv.setUint16(4, 20, true);
    lhv.setUint16(8, method, true);
    lhv.setUint32(18, data.byteLength, true);
    lhv.setUint32(22, uncompSize, true);
    lhv.setUint16(26, nameBytes.byteLength, true);
    lh.set(nameBytes, 30);
    localChunks.push(lh, data);

    const cd = new Uint8Array(46 + nameBytes.byteLength);
    const cdv = new DataView(cd.buffer);
    cdv.setUint32(0, 0x02014b50, true);
    cdv.setUint16(4, 20, true);
    cdv.setUint16(6, 20, true);
    cdv.setUint16(10, method, true);
    cdv.setUint32(20, data.byteLength, true);
    cdv.setUint32(24, uncompSize, true);
    cdv.setUint16(28, nameBytes.byteLength, true);
    cdv.setUint32(42, offset, true);
    cd.set(nameBytes, 46);
    cdChunks.push(cd);

    offset += lh.byteLength + data.byteLength;
  }

  const cdOffset = offset;
  const cdSize = cdChunks.reduce((acc, c) => acc + c.byteLength, 0);
  const eocd = new Uint8Array(22);
  const eocdv = new DataView(eocd.buffer);
  eocdv.setUint32(0, 0x06054b50, true);
  const count = overrideEntryCount ?? entries.length;
  eocdv.setUint16(8, count, true);
  eocdv.setUint16(10, count, true);
  eocdv.setUint32(12, cdSize, true);
  eocdv.setUint32(16, cdOffset, true);

  const total = cdOffset + cdSize + eocd.byteLength;
  const out = new Uint8Array(total);
  let pos = 0;
  for (const chunk of [...localChunks, ...cdChunks, eocd]) {
    out.set(chunk, pos);
    pos += chunk.byteLength;
  }
  return out;
}

test('gap_197 shouldHideTopbar, watchDevicePixelRatio, and fullscreenchange wiring', () => {
  assert.equal(shouldHideTopbar({ isFullscreen: false, isSessionActive: false, pointerLocked: false, anyModalOpen: false }), false);
  assert.equal(shouldHideTopbar({ isFullscreen: true, isSessionActive: false, pointerLocked: false, anyModalOpen: true }), true);
  assert.equal(shouldHideTopbar({ isFullscreen: false, isSessionActive: true, pointerLocked: false, anyModalOpen: false }), true);
  assert.equal(shouldHideTopbar({ isFullscreen: false, isSessionActive: true, pointerLocked: false, anyModalOpen: true }), false);
  assert.equal(shouldHideTopbar({ isFullscreen: false, isSessionActive: true, pointerLocked: true, anyModalOpen: false }), true);

  // watchDevicePixelRatio re-registers matchMedia('(resolution: <dpr>dppx)') on each DPR change.
  const queries = [];
  let listener = null;
  let dpr = 1;
  let calls = 0;
  const fakeWin = {
    get devicePixelRatio() { return dpr; },
    matchMedia(q) {
      queries.push(q);
      return {
        addEventListener(ev, fn) { if (ev === 'change') listener = fn; },
        removeEventListener(ev, fn) { if (ev === 'change' && listener === fn) listener = null; }
      };
    }
  };
  const stop = watchDevicePixelRatio(() => { calls += 1; }, fakeWin);
  assert.deepEqual(queries, ['(resolution: 1dppx)']);
  dpr = 2;
  listener();
  assert.equal(calls, 1);
  assert.deepEqual(queries, ['(resolution: 1dppx)', '(resolution: 2dppx)']);
  stop();
  assert.equal(listener, null);

  // index.html CSS rules exist for auto-hiding #topbar and fullscreen chrome.
  const html = fs.readFileSync(path.join(__dirname, 'index.html'), 'utf8');
  assert.match(html, /#topbar\.hidden\s*\{\s*display:\s*none;/);
  assert.match(html, /body\.fullscreen\s+#topbar/);
});

test('gap_198 deterministic RoomDsp IR, mic capture lifecycle, and distant ambient async update', async () => {
  // 1. Zero white-noise Math.random() in RoomDsp IR synthesis.
  const audioSrc = fs.readFileSync(path.join(__dirname, 'audio.js'), 'utf8');
  assert.equal(audioSrc.includes('Math.random'), false, 'audio.js must have zero Math.random white-noise reverb');
  assert.equal(ROOM_PRESETS.length, 29);
  assert.equal(synthesizeRoomDspIr(0, 22050), null);
  const irA = synthesizeRoomDspIr(19, 22050);
  const irB = synthesizeRoomDspIr(19, 22050);
  assert.ok(irA && irA.left.length >= 256);
  assert.deepEqual([...irA.left], [...irB.left], 'RoomDsp IR must be deterministic');
  assert.deepEqual([...irA.right], [...irB.right]);

  // 2. downsampleMono anti-aliased decimation (48 kHz -> 24 kHz and 8 kHz).
  const src48 = Float32Array.from({ length: 480 }, (_, i) => Math.sin(i * 0.05));
  const ds24 = downsampleMono(src48, 48000, 24000);
  const ds8 = downsampleMono(src48, 48000, 8000);
  assert.equal(ds24.length, 240);
  assert.equal(ds8.length, 80);

  // 3. Distant ambient_generic kept alive at gain=0 and updated even if update_channel arrives during async decode!
  let resolveDecode;
  const mock = makeMockAudioContext({
    decodeImpl: () => new Promise((res) => { resolveDecode = res; })
  });
  const mixer = new WebAudioMixer(() => new Uint8Array([1, 2, 3, 4]));
  mixer.ctx = mock.ctx;
  mixer.unlocked = true;
  mixer._initGraph();

  // Room type 19 uses deterministic RoomDsp IR with normalize=false, wetGain=1.0.
  await mixer.processEvents([{ kind: 'set_room_type', room_type: 19 }]);
  assert.equal(mock.createdConvolvers[0].normalize, false);
  assert.equal(mock.createdGains[1].gain.value, 1.0);
  assert.ok(mock.createdConvolvers[0].buffer.length >= 256);

  // Spawn distant ambient at 3000u (initial gain = 0) while decode is still pending.
  await mixer.processEvents([{
    kind: 'play_3d',
    path: 'sound/ambience/opera.wav',
    volume: 1.0,
    pitch: 100,
    attenuation: 1.0,
    pos: [3000, 0, 0],
    listener: [0, 0, 0],
    right: [0, 1, 0],
    occluded: false,
    entity: 42,
    channel: 6,
    is_static: true,
    loop_start_sec: 0.1,
    loop_end_sec: 1.5
  }]);
  // Listener moves closer BEFORE decode finishes -> pendingChannelUpdates stores volume=0.85, pan=0.4!
  await mixer.processEvents([{
    kind: 'update_channel',
    entity: 42,
    channel: 6,
    volume: 0.85,
    pan: 0.4,
    occluded: false
  }]);
  resolveDecode({ duration: 2.0, sampleRate: 11025, numberOfChannels: 1, length: 22050 });
  await new Promise((r) => setTimeout(r, 10));

  const entry = mixer.activeChannels.get('42:6');
  assert.ok(entry, 'distant static ambient must not be dropped at initial gain <= 0.005');
  assert.equal(entry.src.loop, true);
  assert.ok(Math.abs(entry.gain.gain.value - 0.85) < 1e-6, 'pending update_channel applied after async decode');
  assert.ok(Math.abs(entry.panner.pan.value - 0.4) < 1e-6);

  // Subsequent listener move updates live channel gain & pan.
  await mixer.processEvents([{
    kind: 'update_channel',
    entity: 42,
    channel: 6,
    volume: 0.35,
    pan: -0.6,
    occluded: true
  }]);
  assert.ok(Math.abs(entry.gain.gain.value - 0.35) < 1e-6);
  assert.ok(Math.abs(entry.panner.pan.value - (-0.6)) < 1e-6);

  // 4. Mic capture via getUserMedia + ScriptProcessorNode fallback & clean track stop on release.
  const prevNav = globalThis.navigator;
  let trackStopped = false;
  const capturedChunks = [];
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: {
      mediaDevices: {
        async getUserMedia() {
          return { getTracks: () => [{ stop() { trackStopped = true; } }] };
        }
      }
    }
  });
  try {
    const micMock = makeMockAudioContext({ sampleRate: 48000, withWorklet: false });
    const micMixer = new WebAudioMixer(() => null, {
      micSampleRate: 8000,
      onMicPcm: (pcm, rate) => capturedChunks.push({ pcm, rate })
    });
    micMixer.ctx = micMock.ctx;
    micMixer.unlocked = true;

    const started = await micMixer.setVoiceCapture(true);
    assert.equal(started, true);
    const sp = micMock.getScriptProc();
    assert.ok(sp && typeof sp.onaudioprocess === 'function');
    sp.onaudioprocess({
      inputBuffer: { getChannelData: () => new Float32Array(480).fill(0.25) }
    });
    assert.equal(capturedChunks.length, 1);
    assert.equal(capturedChunks[0].rate, 8000);
    assert.equal(capturedChunks[0].pcm.length, 80);

    await micMixer.setVoiceCapture(false);
    assert.equal(trackStopped, true, 'releasing +voicerecord must stop MediaStream tracks');
    assert.equal(micMixer.micCapturing, false);
  } finally {
    Object.defineProperty(globalThis, 'navigator', { configurable: true, value: prevNav });
  }
});

test('gap_250 _loadBuffer never caches VFS !bytes miss, only genuine decode failures', async () => {
  let mounted = false;
  let decodeCalls = 0;
  const mock = makeMockAudioContext({
    decodeImpl: async (buf) => {
      decodeCalls += 1;
      const u8 = new Uint8Array(buf);
      if (u8[0] === 0xff) throw new Error('corrupt wav');
      return { duration: 1.0, sampleRate: 22050, ok: true };
    }
  });
  const mixer = new WebAudioMixer((p) => {
    if (!mounted) return null;
    if (p === 'sound/weapons/ak47-1.wav') return new Uint8Array([1, 2, 3, 4]);
    if (p === 'sound/corrupt.wav') return new Uint8Array([0xff, 0x00]);
    return null;
  });
  mixer.ctx = mock.ctx;
  mixer.unlocked = true;

  // Before VFS mount -> returns null WITHOUT caching null!
  const before = await mixer._loadBuffer('weapons/ak47-1.wav');
  assert.equal(before, null);
  assert.equal(mixer.bufferCache.has('sound/weapons/ak47-1.wav'), false);

  // After VFS mount -> loads and decodes cleanly!
  mounted = true;
  const after = await mixer._loadBuffer('weapons/ak47-1.wav');
  assert.ok(after && after.ok === true);
  assert.equal(decodeCalls, 1);

  // Genuine decode failure IS cached until onVfsMounted() clears failed entries.
  const bad1 = await mixer._loadBuffer('corrupt.wav');
  const bad2 = await mixer._loadBuffer('corrupt.wav');
  assert.equal(bad1, null);
  assert.equal(bad2, null);
  assert.equal(decodeCalls, 2, 'genuine decode error cached so bad2 does not re-decode');
  assert.equal(mixer.bufferCache.get('sound/corrupt.wav'), null);

  mixer.onVfsMounted();
  assert.equal(mixer.bufferCache.has('sound/corrupt.wav'), false);
  assert.equal(mixer.bufferCache.has('sound/weapons/ak47-1.wav'), true);
});

test('gap_200 deriveServerInfoUrl skips standalone cs-relay /relay URLs and sw.js caches admin assets', async () => {
  assert.equal(isRelayUrl('ws://127.0.0.1:27017/relay?target=1.2.3.4:27015'), true);
  assert.equal(isRelayUrl('wss://relay.example.com/prefix/relay?target=1.2.3.4:27015'), true);
  assert.equal(isRelayUrl('wss://play.example.com/ws'), false);

  assert.equal(deriveServerInfoUrl('ws://127.0.0.1:27016/ws'), 'http://127.0.0.1:27016/api/server-info');
  assert.equal(deriveServerInfoUrl('wss://play.example.com/ws'), 'https://play.example.com/api/server-info');
  assert.equal(deriveServerInfoUrl('ws://127.0.0.1:27017/relay?target=1.2.3.4:27015'), null);
  assert.equal(deriveServerInfoUrl('wss://relay.example.com/relay?target=1.2.3.4:27015'), null);

  // WebGameTransport never calls fetch() for /api/server-info on a /relay URL.
  let fetchCalled = 0;
  const prevFetch = globalThis.fetch;
  const prevWT = globalThis.WebTransport;
  const prevWS = globalThis.WebSocket;
  globalThis.fetch = async () => { fetchCalled += 1; return { ok: false, status: 426 }; };
  globalThis.WebTransport = class FakeWT {};
  globalThis.WebSocket = class FakeWS {
    static OPEN = 1;
    constructor(url) {
      this.url = url;
      this.readyState = 1;
      queueMicrotask(() => this.onopen?.());
    }
    close() {}
  };
  try {
    const t = new WebGameTransport('ws://127.0.0.1:27017/relay?target=1.2.3.4:27015', {
      serverInfoUrl: 'http://127.0.0.1:27016/api/server-info'
    });
    await t.connect();
    assert.equal(fetchCalled, 0, 'relay URL must never hit /api/server-info (426)');
    assert.equal(t.kind, 'websocket');
    t.close();
  } finally {
    globalThis.fetch = prevFetch;
    globalThis.WebTransport = prevWT;
    globalThis.WebSocket = prevWS;
  }

  // sw.js SHELL_ASSETS includes admin.html, admin.js, and playground assets.
  const swSrc = fs.readFileSync(path.join(__dirname, 'sw.js'), 'utf8');
  assert.match(swSrc, /'\.\/admin\.html'/);
  assert.match(swSrc, /'\.\/admin\.js'/);
  assert.match(swSrc, /'\.\/playground\/index\.html'/);
  assert.match(swSrc, /'\.\/playground\/playground\.js'/);
});

test('gap_283 transport close during connect, malformed signal isolation, and guest join error cleanup', async () => {
  const prevFetch = globalThis.fetch;
  const prevWT = globalThis.WebTransport;
  const prevWS = globalThis.WebSocket;
  const prevRTC = globalThis.RTCPeerConnection;

  try {
    // 1. close() while WebSocket is connecting rejects connect() immediately instead of hanging.
    let wsCreated = 0;
    globalThis.WebTransport = undefined;
    globalThis.WebSocket = class HangingWS {
      static OPEN = 1;
      constructor() {
        wsCreated += 1;
        this.readyState = 0;
        this.closed = false;
      }
      close() { this.closed = true; }
    };
    const t1 = new WebGameTransport('ws://127.0.0.1:27016/ws', { preferWebTransport: false });
    const p1 = t1.connect();
    await new Promise((r) => setTimeout(r, 5));
    assert.equal(wsCreated, 1);
    t1.close();
    await assert.rejects(p1, /Transport closed/);

    // 2. close() while _discoverWebTransport fetch is in-flight aborts discovery and never opens WS/WT.
    wsCreated = 0;
    let fetchAborted = false;
    globalThis.WebTransport = class DummyWT {};
    globalThis.fetch = (_url, opts) => new Promise((_res, rej) => {
      opts?.signal?.addEventListener('abort', () => {
        fetchAborted = true;
        rej(new Error('aborted'));
      });
    });
    const t2 = new WebGameTransport('ws://127.0.0.1:27016/ws');
    const p2 = t2.connect();
    await new Promise((r) => setTimeout(r, 5));
    t2.close();
    await assert.rejects(p2, /Transport closed/);
    assert.equal(fetchAborted, true, 'close() must abort in-flight discovery fetch');
    assert.equal(wsCreated, 0, 'close() during discovery must never fall through to WebSocket');

    // 3. WebRtcHostHub._pollSignals skips malformed JSON payload and processes next valid signal.
    const addedIce = [];
    const hub = new WebRtcHostHub({ signalBaseUrl: 'https://sig.example', room: 'r1' });
    hub.peersByLabel.set('guest-1', {
      peerId: 1,
      label: 'guest-1',
      remoteDescSet: true,
      pendingIce: [],
      pc: {
        async setRemoteDescription() {},
        async addIceCandidate(c) { addedIce.push(c); }
      }
    });
    globalThis.fetch = async () => ({
      ok: true,
      async json() {
        return [
          { id: 1, from: 'guest-1', kind: 'answer', payload: '{not-valid-json' },
          { id: 2, from: 'guest-1', kind: 'ice', payload: '{"candidate":"cand-ok"}' }
        ];
      }
    });
    await hub._pollSignals();
    assert.equal(hub.lastSignalId, 2);
    assert.deepEqual(addedIce, [{ candidate: 'cand-ok' }]);
    hub.close();

    // 4. WebRtcGuestTransport.connect() cleans up RTCPeerConnection, 20s timer, and pollTimer on join error.
    let pcClosed = false;
    globalThis.RTCPeerConnection = class FakePC {
      constructor() { this.connectionState = 'new'; }
      close() { pcClosed = true; }
      async setRemoteDescription() {}
      async createAnswer() { return { type: 'answer', sdp: 'v=0' }; }
      async setLocalDescription() {}
      async addIceCandidate() {}
    };
    globalThis.fetch = async () => ({ ok: false, status: 500 });
    const guest = new WebRtcGuestTransport('https://sig.example', 'room-fail');
    await assert.rejects(guest.connect(), /HTTP 500/);
    assert.equal(pcClosed, true, 'failed join must close RTCPeerConnection');
    assert.equal(guest.connectTimer, null, 'failed join must clear 20s connectTimer');
    assert.equal(guest.pollTimer, null, 'failed join must clear pollTimer');
    assert.equal(guest.closed, true);

    // 5. WebRtcGuestTransport._pollSignals skips bad JSON payload and continues processing batch.
    const guest2 = new WebRtcGuestTransport('https://sig.example', 'room-sig');
    const guestIce = [];
    guest2.remoteDescSet = true;
    guest2.pc = {
      async addIceCandidate(c) { guestIce.push(c); }
    };
    globalThis.fetch = async () => ({
      ok: true,
      async json() {
        return [
          { id: 10, from: 'host', kind: 'offer', payload: '{broken' },
          { id: 11, from: 'host', kind: 'ice', payload: '{"candidate":"guest-cand"}' }
        ];
      }
    });
    await guest2._pollSignals();
    assert.equal(guest2.lastSignalId, 11);
    assert.deepEqual(guestIce, [{ candidate: 'guest-cand' }]);
    guest2.close();
  } finally {
    globalThis.fetch = prevFetch;
    globalThis.WebTransport = prevWT;
    globalThis.WebSocket = prevWS;
    globalThis.RTCPeerConnection = prevRTC;
  }
});

test('e1 carry-over: vfs_loader enforces ZIP entry/byte caps and forwards fallbackWasmZip; input.js re-checks pointerLockElement', async () => {
  // 1. ZIP entry count cap (> 32768) rejected before DecompressionStream.
  const tooManyZip = buildMinimalZip(
    [{ name: 'cstrike/maps/a.bsp', data: new Uint8Array([1]) }],
    { overrideEntryCount: MAX_VFS_ZIP_ENTRIES + 1 }
  );
  await assert.rejects(
    mountFromZipBytes(tooManyZip, 'bomb.zip', () => {}),
    /max entry count/i
  );

  // 2. ZIP declared uncompressed byte cap (> 512 MiB) rejected before DecompressionStream.
  const tooBigZip = buildMinimalZip(
    [{ name: 'cstrike/maps/a.bsp', data: new Uint8Array([1, 2, 3]), method: 8 }],
    { overrideUncompSize: MAX_VFS_ZIP_BYTES + 1 }
  );
  await assert.rejects(
    mountFromZipBytes(tooBigZip, 'big.zip', () => {}),
    /max uncompressed byte cap/i
  );

  // 3. mountFromDirectoryPicker forwards fallbackWasmZip when DecompressionStream fails on method 8.
  const prevWin = globalThis.window;
  const prevDS = globalThis.DecompressionStream;
  let fallbackCalls = 0;
  const deflatedZip = buildMinimalZip([
    { name: 'cstrike/maps/de_dust2.bsp', data: new Uint8Array([1, 2, 3]), method: 8 }
  ]);
  globalThis.DecompressionStream = undefined;
  globalThis.window = {
    async showDirectoryPicker() {
      return {
        name: 'cstrike',
        async *values() {
          yield {
            kind: 'file',
            name: 'pack.zip',
            async getFile() {
              return { arrayBuffer: async () => deflatedZip.buffer };
            }
          };
        }
      };
    }
  };
  try {
    await mountFromDirectoryPicker(
      () => {},
      () => {},
      () => { fallbackCalls += 1; return 1; }
    );
    assert.equal(fallbackCalls, 1, 'mountFromDirectoryPicker must pass fallbackWasmZip to mountFromZipBytes');
  } finally {
    globalThis.window = prevWin;
    globalThis.DecompressionStream = prevDS;
  }

  // 4. WebInputController._lockEscapeKey re-checks document.pointerLockElement inside .then().
  const prevDoc = globalThis.document;
  const prevNav = globalThis.navigator;
  const prevWin2 = globalThis.window;
  let resolveLock;
  let unlockCalls = 0;
  const canvas = { addEventListener() {}, getBoundingClientRect: () => ({ left: 0, top: 0, width: 100, height: 100 }), width: 100, height: 100 };
  const listeners = new Map();
  globalThis.window = { addEventListener() {} };
  globalThis.document = {
    pointerLockElement: canvas,
    addEventListener(ev, fn) { listeners.set(ev, fn); }
  };
  Object.defineProperty(globalThis, 'navigator', {
    configurable: true,
    value: {
      keyboard: {
        lock: () => new Promise((res) => { resolveLock = res; }),
        unlock: () => { unlockCalls += 1; }
      }
    }
  });
  try {
    const ctrl = new WebInputController(canvas, {});
    ctrl._lockEscapeKey();
    // Pointer lock exits BEFORE keyboard.lock(['Escape']) resolves!
    globalThis.document.pointerLockElement = null;
    resolveLock();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(ctrl._keyboardLocked, false, '_keyboardLocked must stay false if pointer lock exited before resolve');
    assert.equal(unlockCalls, 1, 'stale keyboard lock must be unlocked when pointer lock already exited');
  } finally {
    globalThis.document = prevDoc;
    globalThis.window = prevWin2;
    Object.defineProperty(globalThis, 'navigator', { configurable: true, value: prevNav });
  }
});
