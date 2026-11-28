import {
  cacheAssetsInDb,
  clearAssetDb,
  hydrateAssetsFromDb,
  mountFromDirectoryPicker,
  mountFromDropEvent,
  mountFromFileList,
  mountFromZipFile
} from './vfs_loader.js';
import { WebGameTransport, WebRtcGuestTransport, WebRtcHostHub, isRelayUrl } from './transport.js';
import { WebInputController } from './input.js';
import { WebAudioMixer } from './audio.js';

const doc = typeof document !== 'undefined' ? document : null;
let canvas = doc?.getElementById('cs16-canvas') || null;
const topbarEl = doc?.getElementById('topbar') || null;
const statusEl = doc?.getElementById('status-pill') || null;
const assetStatusEl = doc?.getElementById('asset-status') || null;
const mapSelect = doc?.getElementById('map-select') || null;
const botsInput = doc?.getElementById('bots-count') || null;
const wsUrlInput = doc?.getElementById('ws-url') || null;
const wsMixedHintEl = doc?.getElementById('ws-mixed-hint') || null;
const masterUrlInput = doc?.getElementById('master-url') || null;
const serverListSelect = doc?.getElementById('server-list') || null;
const p2pMaxPlayersSelect = doc?.getElementById('p2p-max-players') || null;
const panelEl = doc?.getElementById('control-panel') || null;
const hostingModeBadgeEl = doc?.getElementById('hosting-mode-badge') || null;
const onboardingCardEl = doc?.getElementById('onboarding-card') || null;
const adminLinkEl = doc?.getElementById('link-admin') || null;

/**
 * Determines whether the fixed top-left `#topbar` chrome must auto-hide so it never occludes
 * the CS 1.6 radar during fullscreen or active in-game play (`GAP-197`).
 */
export function shouldHideTopbar({
  isFullscreen = false,
  isSessionActive = false,
  pointerLocked = false,
  anyModalOpen = false
} = {}) {
  if (isFullscreen || pointerLocked) return true;
  if (isSessionActive && !anyModalOpen) return true;
  return false;
}

/**
 * Watches `window.devicePixelRatio` changes (e.g. moving window across HiDPI monitors or browser
 * zoom changes) via `matchMedia('(resolution: <dpr>dppx)')` and invokes `onChange` cleanly.
 */
export function watchDevicePixelRatio(onChange, win = typeof window !== 'undefined' ? window : null) {
  if (!win || typeof win.matchMedia !== 'function') return () => {};
  let activeMql = null;
  let activeHandler = null;
  let stopped = false;

  const detach = () => {
    if (!activeMql || !activeHandler) return;
    if (typeof activeMql.removeEventListener === 'function') {
      activeMql.removeEventListener('change', activeHandler);
    } else if (typeof activeMql.removeListener === 'function') {
      activeMql.removeListener(activeHandler);
    }
    activeMql = null;
    activeHandler = null;
  };

  const observe = () => {
    if (stopped) return;
    detach();
    const dpr = win.devicePixelRatio || 1;
    const mql = win.matchMedia(`(resolution: ${dpr}dppx)`);
    if (!mql) return;
    const handler = () => {
      if (stopped) return;
      onChange();
      observe();
    };
    activeMql = mql;
    activeHandler = handler;
    if (typeof mql.addEventListener === 'function') {
      mql.addEventListener('change', handler, { once: true });
    } else if (typeof mql.addListener === 'function') {
      mql.addListener(handler);
    }
  };

  observe();
  return () => {
    stopped = true;
    detach();
  };
}

let cs16Web = null;
let net = null;
let p2pHost = null;
let audio = null;
let input = null;
let pendingP2pInvite = null;
let hostingMode = { kind: 'static-https', isStaticPages: false, isHttps: false };

function setStatus(text) {
  if (statusEl) statusEl.textContent = text;
}

function setAssetStatus(text) {
  if (assetStatusEl) assetStatusEl.textContent = text;
}

function detectHostingMode(loc) {
  const host = String(loc?.hostname || '').toLowerCase();
  const protocol = String(loc?.protocol || '').toLowerCase();
  const isHttps = protocol === 'https:';
  const isStaticPages =
    host.endsWith('.github.io') ||
    host.endsWith('.pages.dev') ||
    host.endsWith('.netlify.app') ||
    host.endsWith('.vercel.app') ||
    protocol === 'file:';
  if (isStaticPages) {
    return { kind: isHttps ? 'static-https' : 'static-local', isStaticPages: true, isHttps };
  }
  return { kind: 'self-hosted', isStaticPages: false, isHttps };
}

function updateMixedContentHint(rawUrl) {
  if (!wsMixedHintEl) return;
  const val = String(rawUrl || '').trim();
  const isHttps = window.location.protocol === 'https:';
  if (isHttps && /^ws:\/\//i.test(val)) {
    wsMixedHintEl.innerHTML =
      'Browser Mixed Content blocks insecure <code>ws://</code> from an <code>https://</code> page. ' +
      'Use a TLS <code>wss://</code> server/relay URL, or open your local server directly at ' +
      '<code>http://127.0.0.1:27016/</code>.';
    wsMixedHintEl.classList.remove('hidden');
  } else {
    wsMixedHintEl.textContent = '';
    wsMixedHintEl.classList.add('hidden');
  }
}

function applyDualModeDefaults(invite) {
  hostingMode = detectHostingMode(window.location);
  const wsScheme = window.location.protocol === 'https:' ? 'wss' : 'ws';

  if (hostingMode.isStaticPages) {
    if (hostingModeBadgeEl) {
      hostingModeBadgeEl.textContent = hostingMode.isHttps ? 'GitHub Pages / HTTPS' : 'Static Launcher';
    }
    if (onboardingCardEl) onboardingCardEl.classList.remove('hidden');
    if (wsUrlInput && !invite.wsUrl) {
      wsUrlInput.value = '';
      wsUrlInput.placeholder = 'wss://your-server.example/ws or P2P invite link';
    }
    if (masterUrlInput) {
      masterUrlInput.value = '';
      masterUrlInput.placeholder = 'https://master.example/servers (optional signaling/master)';
    }
  } else {
    if (hostingModeBadgeEl) hostingModeBadgeEl.textContent = 'Self-Hosted Server';
    if (adminLinkEl) adminLinkEl.style.display = 'inline-block';
    if (wsUrlInput && !invite.wsUrl && window.location.host) {
      wsUrlInput.value = `${wsScheme}://${window.location.host}/ws`;
    }
    if (masterUrlInput && window.location.origin && window.location.origin !== 'null') {
      masterUrlInput.value = `${window.location.origin}/servers`;
    }
  }
  updateMixedContentHint(wsUrlInput?.value || '');
}

export function parseInviteParams(search, pageProtocol, pageOrigin = '', hash = '') {
  const params = new URLSearchParams(search || '');
  const hashStr = String(hash || '').replace(/^#/, '');
  const hashParams = new URLSearchParams(hashStr);
  const rawJoin = (params.get('join') || '').trim();
  const rawRoom = (params.get('room') || '').trim();
  const rawP2p = (params.get('p2p') || '').trim();
  const rawSignal = (params.get('signal') || '').trim();
  const rawSignalToken = (hashParams.get('signal_token') || params.get('signal_token') || '').trim();
  const rawWt = (params.get('wt') || '').trim();
  const rawWtHash = (params.get('wtHash') || '').trim();
  const room = /^[A-Za-z0-9_-]{1,32}$/.test(rawRoom) ? rawRoom : '';
  const p2pRoom = /^[A-Za-z0-9_-]{1,32}$/.test(rawP2p) ? rawP2p : '';
  const signalToken = /^[A-Za-z0-9._~-]{1,128}$/.test(rawSignalToken) ? rawSignalToken : '';
  const fallbackSignal = /^https?:\/\//i.test(pageOrigin) ? pageOrigin : '';
  const signalOrigin = /^https?:\/\/[A-Za-z0-9._:-]+(\/[A-Za-z0-9._~:/?#[\]@!$&'()*+,;=%-]*)?$/i.test(rawSignal)
    ? rawSignal.replace(/\/+$/, '')
    : fallbackSignal;
  const webTransportUrl = /^https:\/\/[A-Za-z0-9._:\[\]-]+(\/[A-Za-z0-9._~:/?#[\]@!$&'()*+,;=%-]*)?$/i.test(rawWt)
    ? rawWt
    : '';
  const wtCertHash = /^[A-Za-z0-9+/_=:-]{43,96}$/.test(rawWtHash) ? rawWtHash : '';
  if (!rawJoin) {
    return { wsUrl: '', joinLabel: '', room, p2pRoom, signalOrigin, signalToken, webTransportUrl, wtCertHash };
  }
  const scheme = pageProtocol === 'https:' ? 'wss://' : 'ws://';
  if (/^(wss?|https):\/\/[A-Za-z0-9._:\[\]-]+(\/[A-Za-z0-9._~:/?#[\]@!$&'()*+,;=%-]*)?$/i.test(rawJoin)) {
    return { wsUrl: rawJoin, joinLabel: rawJoin, room, p2pRoom, signalOrigin, signalToken, webTransportUrl, wtCertHash };
  }
  if (/^[A-Za-z0-9._-]+(:\d{1,5})?$/.test(rawJoin)) {
    return {
      wsUrl: `${scheme}${rawJoin}/ws`,
      joinLabel: rawJoin,
      room,
      p2pRoom,
      signalOrigin,
      signalToken,
      webTransportUrl,
      wtCertHash
    };
  }
  return { wsUrl: '', joinLabel: '', room, p2pRoom, signalOrigin, signalToken, webTransportUrl, wtCertHash };
}

export function buildP2pInviteUrl(pageOrigin, pagePathname, room, signalOrigin, signalToken = '') {
  const base = `${pageOrigin}${pagePathname}?p2p=${encodeURIComponent(room)}&signal=${encodeURIComponent(signalOrigin)}`;
  return signalToken ? `${base}#signal_token=${encodeURIComponent(signalToken)}` : base;
}

function closeActiveTransports() {
  net?.close();
  net = null;
  p2pHost?.close();
  p2pHost = null;
}

function resolveSignalOrigin() {
  const master = masterUrlInput?.value?.trim() || '';
  if (/^https?:\/\//i.test(master)) {
    return master.replace(/\/(servers|lobbies)\/?$/i, '').replace(/\/+$/, '');
  }
  if (!hostingMode.isStaticPages && (window.location.protocol === 'http:' || window.location.protocol === 'https:')) {
    return window.location.origin;
  }
  return '';
}

async function connectToWsUrl(url, transportOpts = {}) {
  const trimmed = String(url || '').trim();
  if (!trimmed) return;
  updateMixedContentHint(trimmed);
  if (window.location.protocol === 'https:' && /^ws:\/\//i.test(trimmed)) {
    setStatus('Blocked by HTTPS Mixed Content — use wss:// or local http://');
    return;
  }
  audio?.unlock();
  cs16Web?.unlockAudio?.();
  closeActiveTransports();
  cs16Web?.connectRemote?.();
  let sameOriginInfo = null;
  if (
    !hostingMode.isStaticPages &&
    !isRelayUrl(trimmed) &&
    (window.location.protocol === 'http:' || window.location.protocol === 'https:')
  ) {
    try {
      const targetUrl = new URL(trimmed);
      if (targetUrl.host === window.location.host) {
        sameOriginInfo = `${window.location.origin}/api/server-info`;
      }
    } catch {}
  }
  net = new WebGameTransport(trimmed, {
    onPacket: (pkt) => cs16Web?.pushNetPacket?.(pkt),
    onStateChange: (st) => setStatus(`Net: ${st}`),
    webTransportUrl: transportOpts.webTransportUrl || null,
    serverCertificateHashes: transportOpts.wtCertHash || transportOpts.serverCertificateHashes || null,
    serverInfoUrl: transportOpts.serverInfoUrl || sameOriginInfo
  });
  await net.connect();
  panelEl?.classList.add('collapsed');
  syncChromeVisibility();
  input?.lockPointer();
}

async function connectToP2pRoom(room, signalOrigin, signalToken = '') {
  if (!room || !signalOrigin) {
    throw new Error('Missing P2P room or signaling URL');
  }
  audio?.unlock();
  cs16Web?.unlockAudio?.();
  closeActiveTransports();
  cs16Web?.connectRemote?.();
  net = new WebRtcGuestTransport(signalOrigin, room, {
    signalToken: signalToken || undefined,
    onPacket: (pkt) => cs16Web?.pushNetPacket?.(pkt),
    onStateChange: (st) => setStatus(`P2P (${room}): ${st}`)
  });
  await net.connect();
  panelEl?.classList.add('collapsed');
  syncChromeVisibility();
  input?.lockPointer();
}

function refreshMaps(preferredMap = '') {
  if (!cs16Web || !mapSelect) return;
  const maps = cs16Web.listMaps?.() || [];
  mapSelect.innerHTML = '';
  const defaultPick =
    (preferredMap && maps.includes(preferredMap) && preferredMap) ||
    (maps.includes('de_dust2') && 'de_dust2') ||
    (maps.includes('dm_rusthouse') && 'dm_rusthouse') ||
    maps[0] ||
    '';
  for (const m of maps) {
    const opt = document.createElement('option');
    opt.value = m;
    opt.textContent = m;
    if (m === defaultPick) opt.selected = true;
    mapSelect.appendChild(opt);
  }
}

async function mountBatch(loaderPromise) {
  if (!cs16Web) return;
  setAssetStatus('Mounting Half-Life folder...');
  const mounted = await loaderPromise;
  cs16Web.finishMount?.();
  audio?.onVfsMounted?.();
  await cacheAssetsInDb(mounted);
  refreshMaps();
  setAssetStatus(`Mounted ${mounted.length} files (${cs16Web.listMaps?.().length || 0} maps)`);
  if (pendingP2pInvite) {
    const { p2pRoom, signalOrigin, signalToken } = pendingP2pInvite;
    pendingP2pInvite = null;
    connectToP2pRoom(p2pRoom, signalOrigin, signalToken).catch((err) => {
      setStatus(`P2P invite failed: ${err.message}`);
    });
  }
}

function syncChromeVisibility() {
  if (!doc) return;
  const isFullscreen = Boolean(doc.fullscreenElement || doc.webkitFullscreenElement);
  const pointerLocked = Boolean(canvas && doc.pointerLockElement === canvas);
  const isSessionActive = Boolean(cs16Web?.isSessionActive?.());
  const anyModalOpen = Boolean(cs16Web?.anyModalOpen?.());
  doc.body?.classList?.toggle('fullscreen', isFullscreen);
  const hide = shouldHideTopbar({
    isFullscreen,
    isSessionActive,
    pointerLocked,
    anyModalOpen
  });
  topbarEl?.classList?.toggle('hidden', hide);
  if (hide) {
    panelEl?.classList?.add('collapsed');
  }
}

let lastResizedW = 0;
let lastResizedH = 0;

function ensureSize(forceSync = false) {
  if (!canvas || !cs16Web) return;
  const innerW = window.innerWidth || 0;
  const innerH = window.innerHeight || 0;
  if (innerW <= 0 || innerH <= 0) return;
  const dpr = Math.min(window.devicePixelRatio || 1, 2);
  const w = Math.max(1, Math.floor(innerW * dpr));
  const h = Math.max(1, Math.floor(innerH * dpr));
  const canvasChanged = canvas.width !== w || canvas.height !== h;
  if (canvasChanged) {
    canvas.width = w;
    canvas.height = h;
  }
  if (forceSync || canvasChanged || w !== lastResizedW || h !== lastResizedH) {
    lastResizedW = w;
    lastResizedH = h;
    cs16Web.resize?.(w, h);
  }
}

function replaceCanvasElement(oldCanvas) {
  if (!oldCanvas || !oldCanvas.parentNode || !doc) return oldCanvas;
  const fresh = doc.createElement('canvas');
  fresh.id = oldCanvas.id;
  fresh.className = oldCanvas.className;
  fresh.width = oldCanvas.width;
  fresh.height = oldCanvas.height;
  const inlineStyle = oldCanvas.getAttribute('style');
  if (inlineStyle) {
    fresh.setAttribute('style', inlineStyle);
  }
  oldCanvas.parentNode.replaceChild(fresh, oldCanvas);
  return fresh;
}

async function main() {
  const invite = parseInviteParams(
    window.location.search,
    window.location.protocol,
    window.location.origin,
    window.location.hash
  );
  applyDualModeDefaults(invite);
  if (invite.wsUrl && wsUrlInput) {
    wsUrlInput.value = invite.wsUrl;
    updateMixedContentHint(invite.wsUrl);
  }
  wsUrlInput?.addEventListener('input', () => updateMixedContentHint(wsUrlInput.value));

  if ('serviceWorker' in navigator) {
    navigator.serviceWorker.register('./sw.js').catch(() => {});
  }

  try {
    const wasmMod = await import('./pkg/cs_web.js');
    await wasmMod.default();
  } catch (err) {
    setStatus('WASM bundle missing — run: cargo xtask web-build');
    console.warn('Could not load ./pkg/cs_web.js:', err);
    return;
  }

  cs16Web = window.cs16Web;
  if (!cs16Web) {
    setStatus('cs16Web runtime failed to register');
    return;
  }

  ensureSize();
  window.addEventListener('resize', () => ensureSize());
  watchDevicePixelRatio(() => ensureSize(), window);

  try {
    await cs16Web.init(canvas);
    ensureSize(true);
    setStatus(`Ready (${cs16Web.rendererInfo?.() || 'WebGPU/WebGL2'})`);
  } catch (primaryErr) {
    console.warn('Primary GPU init failed, retrying WebGL2 on fresh canvas:', primaryErr);
    try {
      canvas = replaceCanvasElement(canvas);
      lastResizedW = 0;
      lastResizedH = 0;
      ensureSize();
      await cs16Web.init(canvas, true);
      ensureSize(true);
      setStatus(`Ready (${cs16Web.rendererInfo?.() || 'WebGL2'})`);
    } catch (fallbackErr) {
      setStatus(`GPU init failed: ${fallbackErr}`);
    }
  }

  audio = new WebAudioMixer((path) => cs16Web.readFile?.(path), {
    onMicPcm: (samples, sampleRate) => cs16Web?.pushVoiceMicPcm?.(samples, sampleRate)
  });
  input = new WebInputController(canvas, cs16Web, {
    onGesture: () => {
      audio.unlock();
      cs16Web.unlockAudio?.();
    },
    onPointerLockChange: () => {
      syncChromeVisibility();
    },
    onFullscreenChange: () => {
      ensureSize();
      syncChromeVisibility();
    }
  });

  const cached = await hydrateAssetsFromDb(
    (p, b) => cs16Web.mountFile?.(p, b),
    (n) => setAssetStatus(`Loading cached assets (${n})...`)
  );
  if (cached > 0) {
    cs16Web.finishMount?.();
    audio?.onVfsMounted?.();
    refreshMaps();
    setAssetStatus(`Restored ${cached} cached assets (${cs16Web.listMaps?.().length || 0} maps)`);
  }
  if (invite.p2pRoom && invite.signalOrigin) {
    if (cached > 0) {
      setStatus(`Joining P2P room ${invite.p2pRoom}...`);
      connectToP2pRoom(invite.p2pRoom, invite.signalOrigin, invite.signalToken).catch((err) => {
        setStatus(`P2P invite failed: ${err.message}`);
      });
    } else {
      pendingP2pInvite = {
        p2pRoom: invite.p2pRoom,
        signalOrigin: invite.signalOrigin,
        signalToken: invite.signalToken
      };
      setStatus(`P2P invite ready (${invite.p2pRoom}) — mount Half-Life folder to join`);
    }
  } else if (invite.wsUrl) {
    const roomNote = invite.room ? ` (room ${invite.room})` : '';
    if (cached > 0) {
      setStatus(`Joining ${invite.joinLabel}${roomNote}...`);
      connectToWsUrl(invite.wsUrl, {
        webTransportUrl: invite.webTransportUrl,
        wtCertHash: invite.wtCertHash
      }).catch((err) => {
        setStatus(`Invite connect failed: ${err.message}`);
      });
    } else {
      setStatus(`Invite ready: ${invite.joinLabel}${roomNote} — mount Half-Life folder`);
    }
  }

  document.getElementById('btn-instant-demo')?.addEventListener('click', () => {
    audio.unlock();
    cs16Web.unlockAudio?.();
    closeActiveTransports();
    const bots = Math.max(0, Math.min(15, Number(botsInput?.value || 9)));
    const t0 = performance.now();
    const res = cs16Web.startInstantDemo?.(bots);
    const ms = Math.max(1, Math.round(performance.now() - t0));
    if (!res || !res.ok) {
      setStatus(`Instant Demo failed: ${res?.error || 'unavailable'}`);
      return;
    }
    const demoMap = res.map || 'dm_rusthouse';
    audio?.onVfsMounted?.();
    refreshMaps(demoMap);
    const kb = Math.round((res.bytes || 0) / 1024);
    setAssetStatus(`Instant Demo active (${res.files || 0} procedural files, ${kb} KiB in ${ms} ms — zero Steam files needed)`);
    panelEl?.classList.add('collapsed');
    syncChromeVisibility();
    input.lockPointer();
    setStatus(`Instant Demo: ${demoMap} (${bots} bots)`);
  });

  document.getElementById('btn-pick-dir')?.addEventListener('click', () => {
    mountBatch(
      mountFromDirectoryPicker(
        (p, b) => cs16Web.mountFile?.(p, b),
        (n, cur) => setAssetStatus(`Reading ${n}: ${cur}`),
        (zipBytes) => cs16Web.mountZip?.(zipBytes) ?? 0
      )
    ).catch((err) => setAssetStatus(`Picker failed: ${err.message}`));
  });

  const dirInput = document.getElementById('webkit-dir-input');
  document.getElementById('btn-pick-fallback')?.addEventListener('click', () => dirInput?.click());
  dirInput?.addEventListener('change', (e) => {
    const files = e.target.files;
    if (files && files.length > 0) {
      mountBatch(
        mountFromFileList(
          files,
          (p, b) => cs16Web.mountFile?.(p, b),
          (n, cur) => setAssetStatus(`Reading ${n}: ${cur}`),
          (zipBytes) => cs16Web.mountZip?.(zipBytes) ?? 0
        )
      ).catch((err) => setAssetStatus(`Import failed: ${err.message}`));
    }
  });

  const zipInput = document.getElementById('zip-file-input');
  document.getElementById('btn-pick-zip')?.addEventListener('click', () => zipInput?.click());
  zipInput?.addEventListener('change', (e) => {
    const file = e.target.files?.[0];
    if (file) {
      mountBatch(
        mountFromZipFile(
          file,
          (p, b) => cs16Web.mountFile?.(p, b),
          (n, cur) => setAssetStatus(`Extracting ${n}: ${cur}`),
          (zipBytes) => cs16Web.mountZip?.(zipBytes) ?? 0
        )
      ).catch((err) => setAssetStatus(`ZIP import failed: ${err.message}`));
    }
  });

  document.getElementById('btn-clear-cache')?.addEventListener('click', async () => {
    await clearAssetDb();
    setAssetStatus('Asset cache cleared (OPFS/IndexedDB)');
  });

  window.addEventListener('dragover', (e) => e.preventDefault());
  window.addEventListener('drop', (e) => {
    e.preventDefault();
    mountBatch(
      mountFromDropEvent(
        e,
        (p, b) => cs16Web.mountFile?.(p, b),
        (n, cur) => setAssetStatus(`Dropped ${n}: ${cur}`),
        (zipBytes) => cs16Web.mountZip?.(zipBytes) ?? 0
      )
    ).catch((err) => setAssetStatus(`Drop failed: ${err.message}`));
  });

  document.getElementById('btn-start-local')?.addEventListener('click', () => {
    audio.unlock();
    cs16Web.unlockAudio?.();
    closeActiveTransports();
    const map = mapSelect?.value || 'de_dust2';
    const bots = Math.max(0, Math.min(15, Number(botsInput?.value || 9)));
    cs16Web.startLocal?.(map, bots);
    panelEl?.classList.add('collapsed');
    input.lockPointer();
    setStatus(`Offline: ${map} (${bots} bots)`);
  });

  document.getElementById('btn-host-p2p')?.addEventListener('click', async () => {
    audio.unlock();
    cs16Web.unlockAudio?.();
    closeActiveTransports();
    const map = mapSelect?.value || 'de_dust2';
    const maxPlayers = Math.max(2, Math.min(16, Number(p2pMaxPlayersSelect?.value || 10)));
    const bots = Math.max(0, Math.min(maxPlayers - 1, Number(botsInput?.value || 0)));
    const signalOrigin = resolveSignalOrigin();
    if (!signalOrigin) {
      setStatus('Enter a signaling/master HTTPS URL above (or host via cs-server --web-port)');
      return;
    }
    const ok = cs16Web.startP2pHost?.(map, bots, maxPlayers);
    if (!ok) {
      setStatus('Mount Half-Life folder before hosting P2P room');
      return;
    }
    const room = `p2p-${Math.random().toString(36).slice(2, 8)}`;
    p2pHost = new WebRtcHostHub({
      signalBaseUrl: signalOrigin,
      room,
      map,
      maxPlayers,
      onPacket: (peerId, pkt) => cs16Web?.pushP2pPacket?.(peerId, pkt),
      onPeerOpen: (peerId) => setStatus(`P2P Room ${room}: peer #${peerId} joined`),
      onPeerClose: (peerId) => setStatus(`P2P Room ${room}: peer #${peerId} left`),
      onStateChange: (st) => setStatus(`P2P: ${st}`)
    });
    try {
      await p2pHost.start();
      const shareUrl = buildP2pInviteUrl(
        window.location.origin,
        window.location.pathname,
        room,
        signalOrigin,
        p2pHost.signalToken
      );
      if (wsUrlInput) wsUrlInput.value = shareUrl;
      let copied = false;
      try {
        await navigator.clipboard?.writeText(shareUrl);
        copied = true;
      } catch {}
      setStatus(
        copied
          ? `P2P Room ${room} live — share link copied!`
          : `P2P Room ${room} live: ${shareUrl}`
      );
      panelEl?.classList.add('collapsed');
      input.lockPointer();
    } catch (err) {
      closeActiveTransports();
      cs16Web.disconnect?.();
      setStatus(`P2P host failed: ${err.message}`);
    }
  });

  document.getElementById('btn-connect')?.addEventListener('click', async () => {
    const url = wsUrlInput?.value?.trim();
    if (!url) return;
    if (/^https?:\/\/.*[?&]p2p=/i.test(url)) {
      const parsed = new URL(url);
      const inviteUrl = parseInviteParams(parsed.search, parsed.protocol, parsed.origin, parsed.hash);
      if (inviteUrl.p2pRoom && inviteUrl.signalOrigin) {
        await connectToP2pRoom(inviteUrl.p2pRoom, inviteUrl.signalOrigin, inviteUrl.signalToken);
        return;
      }
    }
    try {
      await connectToWsUrl(url);
    } catch (err) {
      setStatus(`Connect failed: ${err.message}`);
    }
  });

  document.getElementById('btn-disconnect')?.addEventListener('click', () => {
    closeActiveTransports();
    audio?.stopVoiceCapture?.();
    cs16Web.disconnect?.();
    panelEl?.classList.remove('collapsed');
    syncChromeVisibility();
    setStatus('Disconnected');
  });

  document.getElementById('btn-refresh-servers')?.addEventListener('click', async () => {
    const endpoint = masterUrlInput?.value?.trim();
    if (!endpoint || !serverListSelect) {
      setStatus('Enter a master/server directory URL first');
      return;
    }
    setStatus('Querying master server...');
    try {
      const resp = await fetch(endpoint);
      if (!resp.ok) throw new Error(`HTTP ${resp.status}`);
      const list = await resp.json();

      let lobbies = [];
      try {
        const lobbiesUrl = endpoint.replace(/\/servers\/?$/, '/lobbies');
        if (lobbiesUrl !== endpoint) {
          const lresp = await fetch(lobbiesUrl);
          if (lresp.ok) {
            const parsedLobbies = await lresp.json();
            if (Array.isArray(parsedLobbies)) lobbies = parsedLobbies;
          }
        }
      } catch {
        // Master server may not expose /lobbies (e.g., standalone cs-server /servers)
      }

      serverListSelect.innerHTML = '';
      const scheme = window.location.protocol === 'https:' ? 'wss://' : 'ws://';
      const hasServers = Array.isArray(list) && list.length > 0;
      if (!hasServers && lobbies.length === 0) {
        const opt = document.createElement('option');
        opt.value = '';
        opt.textContent = '(no servers or lobbies registered)';
        serverListSelect.appendChild(opt);
      } else {
        if (hasServers) {
          for (const s of list) {
            const opt = document.createElement('option');
            const host = String(s.addr || '').split(':')[0] || '127.0.0.1';
            const webPort = Number(s.web_port) || 27016;
            opt.value = `${scheme}${host}:${webPort}/ws`;
            opt.textContent = `${s.addr} — ${s.map || '?'} (${s.players ?? 0}/${s.max ?? 0})`;
            serverListSelect.appendChild(opt);
          }
        }
        for (const l of lobbies) {
          const opt = document.createElement('option');
          opt.value = `${scheme}${l.host}:${l.port}/ws`;
          opt.textContent = `[Room ${l.room}] ${l.host}:${l.port} — ${l.map || '?'} (${l.players ?? 0}/${l.max_players ?? 16})`;
          serverListSelect.appendChild(opt);
        }
        if (wsUrlInput && serverListSelect.options[0]?.value) {
          wsUrlInput.value = serverListSelect.options[0].value;
          updateMixedContentHint(wsUrlInput.value);
        }
      }
      setStatus(`Master: ${hasServers ? list.length : 0} server(s), ${lobbies.length} lobby(s)`);
    } catch (err) {
      setStatus(`Master error: ${err.message}`);
    }
  });

  serverListSelect?.addEventListener('change', () => {
    if (wsUrlInput && serverListSelect.value) {
      wsUrlInput.value = serverListSelect.value;
      updateMixedContentHint(wsUrlInput.value);
    }
  });

  document.getElementById('btn-fullscreen')?.addEventListener('click', () => input.toggleFullscreen());
  document.getElementById('btn-toggle-panel')?.addEventListener('click', () => {
    panelEl?.classList.toggle('collapsed');
  });

  for (const el of document.querySelectorAll('[data-touch-bit]')) {
    const bit = Number(el.getAttribute('data-touch-bit'));
    el.addEventListener('touchstart', (e) => {
      e.preventDefault();
      audio.unlock();
      cs16Web.unlockAudio?.();
      input.touchButtons |= bit;
    });
    el.addEventListener('touchend', (e) => {
      e.preventDefault();
      input.touchButtons &= ~bit;
    });
  }

  let wasSessionActive = false;
  let wasModalOpen = true;
  let lastFrameErrMs = -Infinity;
  let lastPerfAttrMs = -Infinity;
  function frame(nowMs) {
    try {
      input.pollGamepadAndTouch();
      cs16Web.stepAndRender?.(nowMs);
      input.syncPointerLock(false);

      if (nowMs - lastPerfAttrMs >= 500) {
        lastPerfAttrMs = nowMs;
        if (typeof cs16Web.perfStats === 'function' && canvas) {
          canvas.dataset.perf = JSON.stringify(cs16Web.perfStats());
        }
      }

      const isSessionActive = Boolean(cs16Web.isSessionActive?.());
      const anyModalOpen = Boolean(cs16Web.anyModalOpen?.());
      if (isSessionActive !== wasSessionActive || anyModalOpen !== wasModalOpen) {
        if (isSessionActive && !wasSessionActive) {
          panelEl?.classList.add('collapsed');
        }
        wasSessionActive = isSessionActive;
        wasModalOpen = anyModalOpen;
        syncChromeVisibility();
      }

      const pendingConnect = cs16Web.takePendingConnect?.();
      if (pendingConnect) {
        connectToWsUrl(pendingConnect).catch((err) => {
          setStatus(`Connect failed: ${err.message}`);
        });
      }

      if (p2pHost) {
        const p2pOut = cs16Web.drainP2pPackets?.();
        if (Array.isArray(p2pOut)) {
          for (const item of p2pOut) {
            p2pHost.send(item.peerId, item.data);
          }
        }
      }
      if (net) {
        const outPackets = cs16Web.takeNetPackets?.();
        if (Array.isArray(outPackets)) {
          for (const pkt of outPackets) {
            net.send(pkt);
          }
        }
      }
      const audioEvents = cs16Web.takeAudioEvents?.();
      if (audio && audioEvents && audioEvents.length > 0) {
        audio.processEvents(audioEvents);
      }
    } catch (err) {
      if (nowMs - lastFrameErrMs >= 2000) {
        lastFrameErrMs = nowMs;
        console.error('cs16Web frame loop error:', err);
      }
    } finally {
      requestAnimationFrame(frame);
    }
  }
  syncChromeVisibility();
  requestAnimationFrame(frame);
}

if (typeof document !== 'undefined' && document.getElementById?.('cs16-canvas')) {
  main();
}
