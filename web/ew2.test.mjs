// Run with `node --test web/transport.split.test.mjs web/ew1.test.mjs web/ew2.test.mjs`.
import test from 'node:test';
import assert from 'node:assert/strict';

import { WebAudioMixer } from './audio.js';
import { WebInputController } from './input.js';

function makeDeferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function makeMockAudioContext({ sampleRate = 48000, decodeImpl } = {}) {
  const createdSources = [];
  const ctx = {
    sampleRate,
    state: 'running',
    currentTime: 0,
    destination: { kind: 'destination' },
    resume: async () => {},
    createGain() {
      return {
        gain: { value: 1.0, setTargetAtTime(v) { this.value = v; } },
        connect() {},
        disconnect() {},
      };
    },
    createConvolver() {
      return { normalize: false, buffer: null, connect() {} };
    },
    createBiquadFilter() {
      return {
        type: 'lowpass',
        frequency: { value: 22000, setTargetAtTime(v) { this.value = v; } },
        Q: { value: 0.7 },
        connect() {},
      };
    },
    createStereoPanner() {
      return { pan: { value: 0 }, connect() {} };
    },
    createBuffer(channels, length, rate) {
      const data = Array.from({ length: channels }, () => new Float32Array(length));
      return {
        numberOfChannels: channels,
        length,
        sampleRate: rate,
        duration: length / rate,
        getChannelData: (ch) => data[ch],
      };
    },
    createBufferSource() {
      const src = {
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
        stop() { this.stopped = true; },
      };
      createdSources.push(src);
      return src;
    },
    decodeAudioData: decodeImpl || (async () => ({
      duration: 2.0,
      sampleRate: 22050,
      numberOfChannels: 1,
      length: 44100,
    })),
  };
  return { ctx, createdSources };
}

function makeFakeBuffer(tag, duration = 2.0) {
  return { tag, duration, sampleRate: 22050, numberOfChannels: 1, length: 44100 };
}

async function flushMicrotasks() {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

test('gap_266 untracked looping SFX stops on stop_all and async decodeAudioData races prevent zombies', async () => {
  const pendingDecodes = [];
  const { ctx, createdSources } = makeMockAudioContext({
    decodeImpl: () => {
      const d = makeDeferred();
      pendingDecodes.push(d);
      return d.promise;
    },
  });

  const mixer = new WebAudioMixer(() => new Uint8Array([1, 2, 3, 4]));
  mixer.ctx = ctx;
  mixer.unlocked = true;
  mixer._initGraph();

  // 1. Untracked `(0, 0)` looping SFX starts -> registered in `untrackedSources` -> `stop_all` stops it.
  await mixer.processEvents([
    {
      kind: 'play_2d',
      path: 'sound/ambience/untracked_loop.wav',
      volume: 0.8,
      pitch: 100,
      entity: 0,
      channel: 0,
      loop_start_sec: 0.0,
      loop_end_sec: 1.5,
    },
  ]);
  assert.equal(pendingDecodes.length, 1);
  pendingDecodes.shift().resolve(makeFakeBuffer('untracked_loop'));
  await flushMicrotasks();

  assert.equal(createdSources.length, 1, 'untracked loop must start once decoded');
  const untrackedSrc = createdSources[0];
  assert.equal(untrackedSrc.started, true);
  assert.equal(untrackedSrc.loop, true);
  assert.equal(mixer.untrackedSources.size, 1, 'untracked loop must be tracked in untrackedSources');

  await mixer.processEvents([{ kind: 'stop_all' }]);
  assert.equal(untrackedSrc.stopped, true, 'stop_all must stop untracked looping SFX');
  assert.equal(mixer.untrackedSources.size, 0, 'stop_all must clear untrackedSources');

  // 2. Tracked looping SFX `(5, 6)`: `stop_channel(5, 6)` arrives mid-await -> NO zombie source starts!
  await mixer.processEvents([
    {
      kind: 'play_3d',
      path: 'sound/ambience/zombie_chan.wav',
      volume: 1.0,
      pitch: 100,
      entity: 5,
      channel: 6,
      is_static: true,
      loop_start_sec: 0.0,
      loop_end_sec: 1.8,
      pos: [0, 0, 0],
      listener: [0, 0, 0],
      right: [1, 0, 0],
    },
  ]);
  assert.equal(pendingDecodes.length, 1);
  // Stop arrives BEFORE decodeAudioData resolves.
  await mixer.processEvents([{ kind: 'stop_channel', entity: 5, channel: 6 }]);
  pendingDecodes.shift().resolve(makeFakeBuffer('zombie_chan'));
  await flushMicrotasks();
  assert.equal(createdSources.length, 1, 'stop_channel mid-await must prevent zombie looping SFX');
  assert.equal(mixer.activeChannels.has('5:6'), false);

  // 3. Wildcard `stop_channel(7, 0)` arriving mid-await cancels pending `(7, 3)` decode!
  await mixer.processEvents([
    {
      kind: 'play_2d',
      path: 'sound/ambience/zombie_wildcard.wav',
      volume: 1.0,
      pitch: 100,
      entity: 7,
      channel: 3,
      loop_start_sec: 0.0,
      loop_end_sec: 1.0,
    },
  ]);
  assert.equal(pendingDecodes.length, 1);
  await mixer.processEvents([{ kind: 'stop_channel', entity: 7, channel: 0 }]);
  pendingDecodes.shift().resolve(makeFakeBuffer('zombie_wildcard'));
  await flushMicrotasks();
  assert.equal(createdSources.length, 1, 'wildcard stop_channel(ent, 0) mid-await must cancel decode');

  // 4. Untracked `(0, 0)` looping SFX: `stop_all` arriving mid-await prevents zombie start!
  await mixer.processEvents([
    {
      kind: 'play_2d',
      path: 'sound/ambience/zombie_untracked.wav',
      volume: 1.0,
      pitch: 100,
      entity: 0,
      channel: 0,
      loop_start_sec: 0.0,
      loop_end_sec: 1.0,
    },
  ]);
  assert.equal(pendingDecodes.length, 1);
  await mixer.processEvents([{ kind: 'stop_all' }]);
  pendingDecodes.shift().resolve(makeFakeBuffer('zombie_untracked'));
  await flushMicrotasks();
  assert.equal(createdSources.length, 1, 'stop_all mid-await must cancel pending untracked loop');

  // 5. Overlapping plays on the same `(9, 2)`: old decode resolves AFTER new decode -> only new plays!
  await mixer.processEvents([
    { kind: 'play_2d', path: 'sound/weapons/old.wav', volume: 1.0, pitch: 100, entity: 9, channel: 2 },
  ]);
  await mixer.processEvents([
    { kind: 'play_2d', path: 'sound/weapons/new.wav', volume: 1.0, pitch: 100, entity: 9, channel: 2 },
  ]);
  assert.equal(pendingDecodes.length, 2);
  const oldDecode = pendingDecodes.shift();
  const newDecode = pendingDecodes.shift();
  // Resolve NEW first, then OLD second.
  newDecode.resolve(makeFakeBuffer('new_sfx'));
  await flushMicrotasks();
  oldDecode.resolve(makeFakeBuffer('old_sfx'));
  await flushMicrotasks();
  assert.equal(createdSources.length, 2, 'only the newer channel play may start');
  assert.equal(createdSources[1].buffer.tag, 'new_sfx');
  assert.equal(mixer.activeChannels.get('9:2')?.src, createdSources[1]);

  // 6. `play_music` + `stop_music` arriving mid-await -> NO zombie MP3 stream!
  await mixer.processEvents([
    { kind: 'play_music', path: 'media/gamestartup.mp3', looping: true, volume: 0.6 },
  ]);
  assert.equal(pendingDecodes.length, 1);
  await mixer.processEvents([{ kind: 'stop_music' }]);
  pendingDecodes.shift().resolve(makeFakeBuffer('startup_mp3'));
  await flushMicrotasks();
  assert.equal(createdSources.length, 2, 'stop_music mid-await must prevent zombie music playback');
  assert.equal(mixer.musicEntry, null);

  // 7. Overlapping `play_music` A then B where A resolves AFTER B -> zero overlapping MP3 streams!
  await mixer.processEvents([
    { kind: 'play_music', path: 'media/track_a.mp3', looping: true, volume: 0.5 },
  ]);
  await mixer.processEvents([
    { kind: 'play_music', path: 'media/track_b.mp3', looping: true, volume: 0.7 },
  ]);
  assert.equal(pendingDecodes.length, 2);
  const musicA = pendingDecodes.shift();
  const musicB = pendingDecodes.shift();
  musicB.resolve(makeFakeBuffer('track_b'));
  await flushMicrotasks();
  musicA.resolve(makeFakeBuffer('track_a'));
  await flushMicrotasks();
  assert.equal(createdSources.length, 3, 'superseded music decode must not spawn overlapping stream');
  assert.equal(mixer.musicEntry?.buffer.tag, 'track_b');
});

test('gap_191 WebInputController routes DOM pointer/wheel/key/paste to egui when menus are open without stealing pointer lock', () => {
  const winListeners = new Map();
  const docListeners = new Map();
  const canvasListeners = new Map();
  const add = (map) => (type, fn) => {
    const arr = map.get(type) || [];
    arr.push(fn);
    map.set(type, arr);
  };
  const fire = (map, type, ev) => {
    for (const fn of map.get(type) || []) fn(ev);
  };

  const prevWindow = globalThis.window;
  const prevDocument = globalThis.document;
  const prevNavigator = globalThis.navigator;

  let lockRequests = 0;
  let wantCapture = false;
  const calls = [];

  const canvas = {
    width: 1280,
    height: 720,
    getBoundingClientRect: () => ({ left: 10, top: 20, width: 640, height: 360 }),
    addEventListener: add(canvasListeners),
    requestPointerLock: () => {
      lockRequests += 1;
      return Promise.resolve();
    },
  };

  const cs16Web = {
    wantsMouseCapture: () => wantCapture,
    onUiPointerMove: (x, y) => calls.push(['uiMove', x, y]),
    onUiPointerButton: (x, y, btn, pressed, ctrl, shift, alt, meta) =>
      calls.push(['uiButton', x, y, btn, pressed, ctrl, shift, alt, meta]),
    onUiPointerGone: () => calls.push(['uiGone']),
    onUiWheel: (dx, dy, mode, ctrl, shift, alt, meta) =>
      calls.push(['uiWheel', dx, dy, mode, ctrl, shift, alt, meta]),
    onUiPaste: (text) => calls.push(['uiPaste', text]),
    onKey: (code, pressed, repeat, key, ctrl, shift, alt, meta) =>
      calls.push(['key', code, pressed, repeat, key, ctrl, shift, alt, meta]),
    onMouseButton: (btn, pressed) => calls.push(['gameBtn', btn, pressed]),
    onMouseMove: (dx, dy) => calls.push(['gameMove', dx, dy]),
    onMouseWheel: (dy, mode) => calls.push(['gameWheel', dy, mode]),
  };

  try {
    globalThis.window = { addEventListener: add(winListeners) };
    globalThis.document = {
      pointerLockElement: null,
      fullscreenElement: null,
      hidden: false,
      activeElement: null,
      addEventListener: add(docListeners),
      exitPointerLock: () => {},
    };
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: {},
    });

    const controller = new WebInputController(canvas, cs16Web);
    assert.ok(controller);

    // Menus open (`wantsMouseCapture() === false`, unlocked):
    // 1. pointerdown MUST NOT call requestPointerLock; must forward scaled physical-pixel coords to onUiPointerButton.
    let prevented = false;
    fire(canvasListeners, 'pointerdown', {
      clientX: 170, // (170 - 10) * (1280/640) = 320
      clientY: 110, // (110 - 20) * (720/360) = 180
      button: 0,
      ctrlKey: false,
      shiftKey: true,
      altKey: false,
      metaKey: false,
      preventDefault() { prevented = true; },
    });
    assert.equal(lockRequests, 0, 'pointer lock must NEVER steal clicks while menus are open');
    assert.equal(prevented, true);
    assert.deepEqual(calls.shift(), ['uiButton', 320, 180, 0, true, false, true, false, false]);

    // 2. pointermove forwards scaled canvas coords to onUiPointerMove.
    fire(winListeners, 'pointermove', { clientX: 210, clientY: 120, movementX: 5, movementY: 5 });
    assert.deepEqual(calls.shift(), ['uiMove', 400, 200]);

    // 3. pointerup forwards to onUiPointerButton(pressed=false).
    fire(winListeners, 'pointerup', {
      clientX: 210,
      clientY: 120,
      button: 0,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      metaKey: false,
      preventDefault() {},
    });
    assert.deepEqual(calls.shift(), ['uiButton', 400, 200, 0, false, false, false, false, false]);

    // 4. wheel forwards to onUiWheel (NOT onMouseWheel) and prevents page scroll.
    let wheelPrevented = false;
    fire(canvasListeners, 'wheel', {
      deltaX: 0,
      deltaY: 120,
      deltaMode: 0,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      metaKey: false,
      preventDefault() { wheelPrevented = true; },
    });
    assert.equal(wheelPrevented, true);
    assert.deepEqual(calls.shift(), ['uiWheel', 0, 120, 0, false, false, false, false]);

    // 5. keydown/keyup forward full key+modifiers to cs16Web.onKey.
    fire(winListeners, 'keydown', {
      code: 'KeyS',
      key: 's',
      repeat: false,
      ctrlKey: false,
      shiftKey: false,
      altKey: false,
      metaKey: false,
      preventDefault() {},
    });
    assert.deepEqual(calls.shift(), ['key', 'KeyS', true, false, 's', false, false, false, false]);

    // 6. paste forwards clipboard text to onUiPaste when unlocked (and skips when HTML INPUT focused).
    fire(winListeners, 'paste', {
      clipboardData: { getData: (t) => (t === 'text' ? 'connect 127.0.0.1:27015' : '') },
    });
    assert.deepEqual(calls.shift(), ['uiPaste', 'connect 127.0.0.1:27015']);

    globalThis.document.activeElement = { tagName: 'INPUT' };
    fire(winListeners, 'paste', {
      clipboardData: { getData: () => 'ignored_input' },
    });
    assert.equal(calls.length, 0, 'paste inside HTML INPUT must not duplicate into egui');
    globalThis.document.activeElement = null;

    // 7. pointerleave forwards to onUiPointerGone.
    fire(canvasListeners, 'pointerleave', {});
    assert.deepEqual(calls.shift(), ['uiGone']);

    // 8. Contrast: when live gameplay wants mouse capture (`wantsMouseCapture() === true`),
    // clicking canvas DOES request pointer lock and does NOT route to onUiPointerButton.
    wantCapture = true;
    fire(canvasListeners, 'pointerdown', {
      clientX: 100,
      clientY: 100,
      button: 0,
      preventDefault() {},
    });
    assert.equal(lockRequests, 1, 'live gameplay click must acquire pointer lock');
    assert.equal(calls.length, 0, 'live gameplay click must not emit UI pointer button');
  } finally {
    globalThis.window = prevWindow;
    globalThis.document = prevDocument;
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: prevNavigator,
    });
  }
});
