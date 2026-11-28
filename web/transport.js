// Browser transport adapter: prefers HTTP/3 WebTransport datagrams (using explicit
// `serverCertificateHashes` or auto-discovery from `cs-server`'s `/api/server-info`)
// and falls back transparently to RFC 6455 WebSocket if unavailable or rejected.
export const MAX_WEBTRANSPORT_PACKET_BYTES = 4010;

// GoldSrc `-2` split packets (`0xFFFFFFFE`, i32 id, `index << 4 | total`, payload). Browsers carry
// WebTransport datagrams of only ~1150 bytes (`datagrams.maxDatagramSize`) while the netchan emits
// packets of up to ~1400, so anything larger leaves as split pieces; the server reassembles.
export const SPLIT_HEADER_BYTES = 9;
export const MAX_SPLIT_PIECES = 15;

export function splitDatagram(bytes, splitSeq, maxDatagram) {
  const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  if (!Number.isFinite(maxDatagram) || maxDatagram <= 0 || u8.byteLength <= maxDatagram) {
    return [u8];
  }
  const chunk = maxDatagram - SPLIT_HEADER_BYTES;
  if (chunk <= 0) return null;
  const total = Math.ceil(u8.byteLength / chunk);
  if (total > MAX_SPLIT_PIECES) return null;
  const pieces = [];
  for (let index = 0; index < total; index++) {
    const body = u8.subarray(index * chunk, Math.min(u8.byteLength, (index + 1) * chunk));
    const piece = new Uint8Array(SPLIT_HEADER_BYTES + body.byteLength);
    piece[0] = 0xfe;
    piece[1] = 0xff;
    piece[2] = 0xff;
    piece[3] = 0xff;
    new DataView(piece.buffer).setInt32(4, splitSeq | 0, true);
    piece[8] = (index << 4) | total;
    piece.set(body, SPLIT_HEADER_BYTES);
    pieces.push(piece);
  }
  return pieces;
}

export function decodeCertSha256(value) {
  if (!value) return null;
  if (value instanceof Uint8Array) {
    return value.byteLength === 32 ? value : null;
  }
  if (value instanceof ArrayBuffer) {
    return value.byteLength === 32 ? new Uint8Array(value) : null;
  }
  if (ArrayBuffer.isView(value)) {
    return value.byteLength === 32
      ? new Uint8Array(value.buffer, value.byteOffset, value.byteLength)
      : null;
  }
  if (typeof value !== 'string') return null;
  const trimmed = value.trim();
  if (!trimmed) return null;

  // Colon-separated or plain 64-char hex digest.
  const compactHex = trimmed.replace(/[:\-\s]/g, '');
  if (/^[0-9a-fA-F]{64}$/.test(compactHex)) {
    const out = new Uint8Array(32);
    for (let i = 0; i < 32; i++) {
      out[i] = parseInt(compactHex.slice(i * 2, i * 2 + 2), 16);
    }
    return out;
  }

  // Standard or URL-safe Base64 encoding of 32 bytes.
  const normB64 = trimmed.replace(/-/g, '+').replace(/_/g, '/');
  const padded = normB64.length % 4 === 0
    ? normB64
    : normB64 + '='.repeat(4 - (normB64.length % 4));
  try {
    if (typeof atob === 'function') {
      const bin = atob(padded);
      if (bin.length !== 32) return null;
      const out = new Uint8Array(32);
      for (let i = 0; i < 32; i++) {
        out[i] = bin.charCodeAt(i);
      }
      return out;
    }
    if (typeof Buffer !== 'undefined') {
      const buf = Buffer.from(padded, 'base64');
      return buf.length === 32 ? new Uint8Array(buf) : null;
    }
  } catch {
    return null;
  }
  return null;
}

export function normalizeServerCertificateHashes(input) {
  if (!input) return [];
  const list = Array.isArray(input) ? input : [input];
  const out = [];
  for (const item of list) {
    const raw = item && typeof item === 'object' && !(item instanceof Uint8Array) && !(item instanceof ArrayBuffer) && !ArrayBuffer.isView(item)
      ? item.value
      : item;
    const bytes = decodeCertSha256(raw);
    if (bytes) {
      out.push({ algorithm: 'sha-256', value: bytes });
    }
  }
  return out;
}

export function isRelayUrl(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    const path = parsed.pathname.replace(/\/+$/, '').toLowerCase();
    return path === '/relay' || path.endsWith('/relay');
  } catch {
    return false;
  }
}

export function deriveServerInfoUrl(rawUrl) {
  try {
    const parsed = new URL(rawUrl);
    // Standalone `cs-relay` `/relay?target=ip:port` endpoints require WebSocket upgrade and
    // return HTTP 426 for non-WS requests; they never serve `/api/server-info` or WebTransport.
    if (isRelayUrl(rawUrl)) {
      return null;
    }
    if (parsed.protocol === 'ws:') {
      return `http://${parsed.host}/api/server-info`;
    }
    if (parsed.protocol === 'wss:') {
      return `https://${parsed.host}/api/server-info`;
    }
    if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
      return `${parsed.origin}/api/server-info`;
    }
  } catch {
    return null;
  }
  return null;
}

export class WebGameTransport {
  constructor(
    url,
    {
      onPacket,
      onStateChange,
      webTransportUrl = null,
      serverCertificateHashes = null,
      serverInfoUrl = null,
      preferWebTransport = true,
      discoveryTimeoutMs = 1500
    } = {}
  ) {
    this.url = url;
    this._splitSeq = 0;
    this.onPacket = onPacket || (() => {});
    this.onStateChange = onStateChange || (() => {});
    this.webTransportUrl = webTransportUrl;
    this.serverCertificateHashes = serverCertificateHashes;
    this.serverInfoUrl = serverInfoUrl;
    this.preferWebTransport = preferWebTransport !== false;
    this.discoveryTimeoutMs = Math.max(200, Number(discoveryTimeoutMs) || 1500);
    this.kind = null;
    this.ws = null;
    this.wt = null;
    this.wtWriter = null;
    this._abortController = null;
    this._rejectPendingWs = null;
    this.closed = false;
  }

  async _discoverWebTransport() {
    if (this.closed) return null;
    const explicitHashes = normalizeServerCertificateHashes(this.serverCertificateHashes);
    if (this.webTransportUrl && /^https:\/\//i.test(this.webTransportUrl)) {
      return { url: this.webTransportUrl, hashes: explicitHashes };
    }
    if (/^https:\/\//i.test(this.url)) {
      return { url: this.url, hashes: explicitHashes };
    }
    if (isRelayUrl(this.url)) {
      return null;
    }
    const infoUrl = this.serverInfoUrl || deriveServerInfoUrl(this.url);
    if (!infoUrl || typeof fetch === 'undefined') {
      return null;
    }
    const controller = typeof AbortController !== 'undefined' ? new AbortController() : null;
    const parentSignal = this._abortController?.signal || null;
    const onParentAbort = () => controller?.abort();
    if (parentSignal) {
      if (parentSignal.aborted) return null;
      parentSignal.addEventListener?.('abort', onParentAbort, { once: true });
    }
    const timer = controller
      ? setTimeout(() => controller.abort(), this.discoveryTimeoutMs)
      : null;
    try {
      const resp = await fetch(infoUrl, {
        cache: 'no-store',
        signal: controller ? controller.signal : undefined
      });
      if (this.closed || !resp.ok) return null;
      const info = await resp.json();
      if (this.closed) return null;
      const wt = info && info.webtransport;
      if (!wt || typeof wt.url !== 'string' || !/^https:\/\//i.test(wt.url)) {
        return null;
      }
      let hashes = explicitHashes;
      if (hashes.length === 0 && wt.self_signed !== false) {
        const discovered = wt.cert_sha256_base64 || wt.cert_sha256_hex;
        hashes = normalizeServerCertificateHashes(discovered);
      }
      return { url: wt.url, hashes };
    } catch {
      return null;
    } finally {
      if (timer) clearTimeout(timer);
      if (parentSignal) {
        parentSignal.removeEventListener?.('abort', onParentAbort);
      }
    }
  }

  async connect() {
    if (this.closed) {
      throw new Error('Transport closed');
    }
    this._abortController = typeof AbortController !== 'undefined' ? new AbortController() : null;
    if (this.preferWebTransport && typeof WebTransport !== 'undefined') {
      const candidate = await this._discoverWebTransport();
      if (this.closed) {
        throw new Error('Transport closed');
      }
      if (candidate && candidate.url) {
        try {
          await this._connectWebTransport(candidate.url, candidate.hashes);
          return;
        } catch (err) {
          if (this.closed) {
            throw err;
          }
          console.warn('WebTransport failed, falling back to WebSocket:', err);
        }
      }
    }
    if (this.closed) {
      throw new Error('Transport closed');
    }
    const wsUrl = this.url
      .replace(/^https:\/\//i, 'wss://')
      .replace(/^http:\/\//i, 'ws://');
    await this._connectWebSocket(wsUrl);
  }

  async _connectWebTransport(url, certHashes = []) {
    if (this.closed) {
      throw new Error('Transport closed');
    }
    const hashes = normalizeServerCertificateHashes(certHashes);
    const options = hashes.length > 0 ? { serverCertificateHashes: hashes } : undefined;
    const wt = options ? new WebTransport(url, options) : new WebTransport(url);
    this.wt = wt;
    try {
      await wt.ready;
    } catch (err) {
      if (this.wt === wt) this.wt = null;
      try {
        wt.close();
      } catch {}
      throw err;
    }
    if (this.closed) {
      if (this.wt === wt) this.wt = null;
      try {
        wt.close();
      } catch {}
      throw new Error('Transport closed');
    }
    this.kind = 'webtransport';
    this.wtWriter = wt.datagrams.writable.getWriter();
    this.onStateChange('connected:webtransport');

    wt.closed.catch(() => {}).finally(() => {
      if (!this.closed) {
        this.close();
      }
    });

    const reader = wt.datagrams.readable.getReader();
    (async () => {
      try {
        while (!this.closed) {
          const { value, done } = await reader.read();
          if (done) break;
          if (value && value.byteLength > 0 && value.byteLength <= MAX_WEBTRANSPORT_PACKET_BYTES) {
            this.onPacket(value instanceof Uint8Array ? value : new Uint8Array(value));
          }
        }
      } catch {
        // Ignore read closure when disconnecting cleanly.
      } finally {
        try {
          reader.releaseLock();
        } catch {}
        this.close();
      }
    })();
  }

  _connectWebSocket(url) {
    if (this.closed) {
      return Promise.reject(new Error('Transport closed'));
    }
    return new Promise((resolve, reject) => {
      let settled = false;
      const resolveOnce = () => {
        if (settled) return;
        settled = true;
        this._rejectPendingWs = null;
        resolve();
      };
      const rejectOnce = (err) => {
        if (settled) return;
        settled = true;
        this._rejectPendingWs = null;
        reject(err);
      };
      this._rejectPendingWs = rejectOnce;

      const ws = new WebSocket(url);
      ws.binaryType = 'arraybuffer';
      this.ws = ws;
      this.kind = 'websocket';

      ws.onopen = () => {
        if (this.closed) {
          try {
            ws.close();
          } catch {}
          rejectOnce(new Error('Transport closed'));
          return;
        }
        this.onStateChange('connected:websocket');
        resolveOnce();
      };
      ws.onmessage = (ev) => {
        if (this.closed) return;
        if (ev.data instanceof ArrayBuffer) {
          this.onPacket(new Uint8Array(ev.data));
        }
      };
      ws.onerror = () => {
        if (this.kind === 'websocket' && ws.readyState !== WebSocket.OPEN) {
          rejectOnce(new Error(`WebSocket connection failed: ${url}`));
        }
      };
      ws.onclose = () => {
        rejectOnce(new Error(`WebSocket closed before open: ${url}`));
        if (!this.closed) {
          this.closed = true;
          this.onStateChange('disconnected');
        }
      };
    });
  }

  send(bytes) {
    if (this.closed) return;
    const u8 = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    if (u8.byteLength === 0 || u8.byteLength > MAX_WEBTRANSPORT_PACKET_BYTES) return;
    if (this.kind === 'webtransport' && this.wtWriter) {
      const pieces = splitDatagram(u8, this._splitSeq, this.wt?.datagrams?.maxDatagramSize);
      if (!pieces) return;
      if (pieces.length > 1) this._splitSeq = (this._splitSeq + 1) | 0;
      for (const piece of pieces) {
        this.wtWriter.write(piece).catch(() => {});
      }
    } else if (this.kind === 'websocket' && this.ws && this.ws.readyState === WebSocket.OPEN) {
      this.ws.send(u8);
    }
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    try {
      this._abortController?.abort();
    } catch {}
    this._abortController = null;
    const rejectPending = this._rejectPendingWs;
    this._rejectPendingWs = null;
    if (rejectPending) {
      rejectPending(new Error('Transport closed'));
    }
    try {
      this.wtWriter?.releaseLock?.();
    } catch {}
    this.wtWriter = null;
    try {
      this.ws?.close();
    } catch {}
    try {
      this.wt?.close();
    } catch {}
    this.onStateChange('disconnected');
  }
}

export const DEFAULT_ICE_SERVERS = [{ urls: 'stun:stun.l.google.com:19302' }];
export const MAX_WEBRTC_PACKET_BYTES = 4096;
export const MAX_WEBRTC_PEER_SLOTS = 16;

function normalizeSignalBase(url) {
  return String(url || '').trim().replace(/\/+$/, '');
}

async function postJson(url, body, extraHeaders = null) {
  const headers = { 'Content-Type': 'application/json' };
  if (extraHeaders && typeof extraHeaders === 'object') {
    for (const [key, value] of Object.entries(extraHeaders)) {
      if (value !== undefined && value !== null && key.toLowerCase() !== 'content-type') {
        headers[key] = value;
      }
    }
  }
  const resp = await fetch(url, {
    method: 'POST',
    headers,
    body: JSON.stringify(body)
  });
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status} from ${url}`);
  }
  try {
    return await resp.json();
  } catch {
    return null;
  }
}

function toBoundedPacket(data) {
  let u8 = null;
  if (data instanceof ArrayBuffer) {
    u8 = new Uint8Array(data);
  } else if (ArrayBuffer.isView(data)) {
    u8 = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }
  if (!u8 || u8.byteLength === 0 || u8.byteLength > MAX_WEBRTC_PACKET_BYTES) {
    return null;
  }
  return u8;
}

// Browser-hosted listen server hub accepting up to 16 guest peers over unreliable WebRTC DataChannels.
export class WebRtcHostHub {
  constructor({
    signalBaseUrl,
    room,
    map = 'de_dust2',
    maxPlayers = 10,
    iceServers = DEFAULT_ICE_SERVERS,
    onPacket,
    onPeerOpen,
    onPeerClose,
    onStateChange
  }) {
    this.signalBaseUrl = normalizeSignalBase(signalBaseUrl);
    this.room = String(room || '').trim();
    this.map = map;
    this.maxPlayers = Math.max(2, Math.min(MAX_WEBRTC_PEER_SLOTS, Number(maxPlayers) || 10));
    this.iceServers = Array.isArray(iceServers) && iceServers.length > 0 ? iceServers : DEFAULT_ICE_SERVERS;
    this.onPacket = onPacket || (() => {});
    this.onPeerOpen = onPeerOpen || (() => {});
    this.onPeerClose = onPeerClose || (() => {});
    this.onStateChange = onStateChange || (() => {});
    this.peersByLabel = new Map();
    this.peersById = new Map();
    this.lastSignalId = 0;
    this.pollTimer = null;
    this.heartbeatTimer = null;
    this.polling = false;
    this.closed = false;
    // The room's owner secret: the master only lets whoever registered a room refresh or
    // delete it (GAP-045). 32 random bytes as hex (URL-safe).
    const secret = new Uint8Array(32);
    crypto.getRandomValues(secret);
    this.ownerToken = Array.from(secret, (b) => b.toString(16).padStart(2, '0')).join('');
    this.signalToken = null;
  }

  _signalHeaders() {
    return this.signalToken ? { 'X-Lobby-Token': this.signalToken } : null;
  }

  async start() {
    if (this.closed) return;
    if (!this.signalBaseUrl || !this.room) {
      throw new Error('signalBaseUrl and room are required for WebRTC P2P host');
    }
    await this._registerLobby();
    if (this.closed) return;
    this.onStateChange(`hosting:webrtc (${this.room})`);
    this.pollTimer = setInterval(() => {
      this._pollSignals().catch(() => {});
    }, 450);
    this.heartbeatTimer = setInterval(() => {
      this._registerLobby().catch(() => {});
    }, 45000);
  }

  async _registerLobby() {
    if (this.closed) return;
    const loc = typeof window !== 'undefined' ? window.location : null;
    const host = (loc && loc.hostname) ? loc.hostname : 'browser-p2p';
    const port = (loc && Number(loc.port)) ? Number(loc.port) : 443;
    const res = await postJson(`${this.signalBaseUrl}/lobbies`, {
      room: this.room,
      host,
      port,
      map: this.map,
      players: 1 + this.peersById.size,
      max_players: this.maxPlayers,
      mode: 'webrtc',
      owner_token: this.ownerToken
    });
    if (res && typeof res.signal_token === 'string' && res.signal_token) {
      this.signalToken = res.signal_token;
    }
  }

  _allocPeerId() {
    const cap = Math.min(MAX_WEBRTC_PEER_SLOTS, this.maxPlayers - 1);
    for (let id = 1; id <= cap; id++) {
      if (!this.peersById.has(id)) return id;
    }
    return null;
  }

  async _pollSignals() {
    if (this.closed || this.polling) return;
    this.polling = true;
    try {
      const url = `${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}/signal?since=${this.lastSignalId}&to=host`;
      const headers = this._signalHeaders();
      const resp = await (headers ? fetch(url, { headers }) : fetch(url));
      if (this.closed || !resp.ok) return;
      const list = await resp.json();
      if (this.closed || !Array.isArray(list)) return;
      for (const sig of list) {
        if (this.closed) break;
        if (typeof sig?.id === 'number' && sig.id > this.lastSignalId) {
          this.lastSignalId = sig.id;
        }
        try {
          await this._handleSignal(sig);
        } catch (err) {
          console.warn('Skipping malformed/failed host WebRTC signal:', err);
        }
      }
    } finally {
      this.polling = false;
    }
  }

  async _handleSignal(sig) {
    if (!sig || !sig.from || sig.from === 'host') return;
    if (sig.kind === 'join') {
      await this._acceptGuest(sig.from);
      return;
    }
    const entry = this.peersByLabel.get(sig.from);
    if (!entry) return;
    if (sig.kind === 'answer') {
      let desc;
      try {
        desc = JSON.parse(sig.payload);
      } catch {
        return;
      }
      if (!desc || typeof desc !== 'object') return;
      await entry.pc.setRemoteDescription(desc);
      entry.remoteDescSet = true;
      for (const cand of entry.pendingIce) {
        await entry.pc.addIceCandidate(cand).catch(() => {});
      }
      entry.pendingIce.length = 0;
    } else if (sig.kind === 'ice' && sig.payload) {
      let cand;
      try {
        cand = JSON.parse(sig.payload);
      } catch {
        return;
      }
      if (!cand || typeof cand !== 'object') return;
      if (entry.remoteDescSet) {
        await entry.pc.addIceCandidate(cand).catch(() => {});
      } else {
        entry.pendingIce.push(cand);
      }
    }
  }

  async _acceptGuest(guestLabel) {
    if (this.peersByLabel.has(guestLabel)) {
      this._dropPeer(guestLabel);
    }
    const peerId = this._allocPeerId();
    if (peerId === null) return;

    const pc = new RTCPeerConnection({ iceServers: this.iceServers });
    const dc = pc.createDataChannel('proto48', {
      ordered: false,
      maxRetransmits: 0
    });
    dc.binaryType = 'arraybuffer';

    const entry = {
      peerId,
      label: guestLabel,
      pc,
      dc,
      remoteDescSet: false,
      pendingIce: []
    };
    this.peersByLabel.set(guestLabel, entry);
    this.peersById.set(peerId, entry);

    dc.onopen = () => {
      this.onPeerOpen(peerId, guestLabel);
      this._registerLobby().catch(() => {});
    };
    dc.onmessage = (ev) => {
      const pkt = toBoundedPacket(ev.data);
      if (pkt) this.onPacket(peerId, pkt);
    };
    dc.onclose = () => this._dropPeer(guestLabel);
    pc.onconnectionstatechange = () => {
      if (pc.connectionState === 'failed' || pc.connectionState === 'closed') {
        this._dropPeer(guestLabel);
      }
    };
    pc.onicecandidate = (ev) => {
      if (!ev.candidate || this.closed) return;
      postJson(
        `${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}/signal`,
        {
          from: 'host',
          to: guestLabel,
          kind: 'ice',
          payload: JSON.stringify(ev.candidate)
        },
        this._signalHeaders()
      ).catch(() => {});
    };

    try {
      const offer = await pc.createOffer();
      if (this.closed) {
        this._dropPeer(guestLabel);
        return;
      }
      await pc.setLocalDescription(offer);
      if (this.closed) {
        this._dropPeer(guestLabel);
        return;
      }
      await postJson(
        `${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}/signal`,
        {
          from: 'host',
          to: guestLabel,
          kind: 'offer',
          payload: JSON.stringify(pc.localDescription)
        },
        this._signalHeaders()
      );
    } catch (err) {
      this._dropPeer(guestLabel);
      throw err;
    }
  }

  _dropPeer(guestLabel) {
    const entry = this.peersByLabel.get(guestLabel);
    if (!entry) return;
    this.peersByLabel.delete(guestLabel);
    this.peersById.delete(entry.peerId);
    try { entry.dc?.close(); } catch {}
    try { entry.pc?.close(); } catch {}
    this.onPeerClose(entry.peerId, guestLabel);
  }

  send(peerId, bytes) {
    if (this.closed) return;
    const entry = this.peersById.get(peerId);
    if (!entry || !entry.dc || entry.dc.readyState !== 'open') return;
    const u8 = toBoundedPacket(bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes));
    if (u8) {
      entry.dc.send(u8);
    }
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    clearInterval(this.pollTimer);
    clearInterval(this.heartbeatTimer);
    for (const label of Array.from(this.peersByLabel.keys())) {
      this._dropPeer(label);
    }
    if (this.signalBaseUrl && this.room) {
      fetch(`${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}`, {
        method: 'DELETE',
        headers: { 'X-Lobby-Token': this.ownerToken },
        keepalive: true
      }).catch(() => {});
    }
    this.onStateChange('disconnected');
  }
}

// Guest transport connecting to a browser-hosted listen server over an unreliable WebRTC DataChannel.
export class WebRtcGuestTransport {
  constructor(signalBaseUrl, room, {
    iceServers = DEFAULT_ICE_SERVERS,
    peerLabel,
    signalToken = null,
    onPacket,
    onStateChange
  } = {}) {
    this.signalBaseUrl = normalizeSignalBase(signalBaseUrl);
    this.room = String(room || '').trim();
    this.iceServers = Array.isArray(iceServers) && iceServers.length > 0 ? iceServers : DEFAULT_ICE_SERVERS;
    this.peerLabel = peerLabel || `guest-${Math.random().toString(36).slice(2, 10)}`;
    this.signalToken = typeof signalToken === 'string' && signalToken.trim() ? signalToken.trim() : null;
    this.onPacket = onPacket || (() => {});
    this.onStateChange = onStateChange || (() => {});
    this.pc = null;
    this.dc = null;
    this.lastSignalId = 0;
    this.pollTimer = null;
    this.connectTimer = null;
    this._rejectConnect = null;
    this.polling = false;
    this.remoteDescSet = false;
    this.pendingIce = [];
    this.closed = false;
  }

  _signalHeaders() {
    return this.signalToken ? { 'X-Lobby-Token': this.signalToken } : null;
  }

  async connect() {
    if (this.closed) {
      throw new Error('Transport closed');
    }
    if (!this.signalBaseUrl || !this.room) {
      throw new Error('signalBaseUrl and room are required');
    }
    this.onStateChange('connecting:webrtc');

    try {
      const pc = new RTCPeerConnection({ iceServers: this.iceServers });
      this.pc = pc;

      pc.onicecandidate = (ev) => {
        if (!ev.candidate || this.closed) return;
        postJson(
          `${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}/signal`,
          {
            from: this.peerLabel,
            to: 'host',
            kind: 'ice',
            payload: JSON.stringify(ev.candidate)
          },
          this._signalHeaders()
        ).catch(() => {});
      };

      const channelReady = new Promise((resolve, reject) => {
        let settled = false;
        const resolveOnce = () => {
          if (settled) return;
          settled = true;
          clearTimeout(this.connectTimer);
          this.connectTimer = null;
          this._rejectConnect = null;
          resolve();
        };
        const rejectOnce = (err) => {
          if (settled) return;
          settled = true;
          clearTimeout(this.connectTimer);
          this.connectTimer = null;
          this._rejectConnect = null;
          reject(err);
        };
        this._rejectConnect = rejectOnce;

        this.connectTimer = setTimeout(() => {
          rejectOnce(new Error(`WebRTC DataChannel timeout for room ${this.room}`));
        }, 20000);

        pc.ondatachannel = (ev) => {
          const dc = ev.channel;
          dc.binaryType = 'arraybuffer';
          this.dc = dc;
          dc.onopen = () => {
            if (this.closed) {
              try { dc.close(); } catch {}
              rejectOnce(new Error('Transport closed'));
              return;
            }
            clearInterval(this.pollTimer);
            this.pollTimer = null;
            this.onStateChange('connected:webrtc');
            resolveOnce();
          };
          dc.onmessage = (msgEv) => {
            if (this.closed) return;
            const pkt = toBoundedPacket(msgEv.data);
            if (pkt) this.onPacket(pkt);
          };
          dc.onclose = () => this.close();
        };

        pc.onconnectionstatechange = () => {
          if (pc.connectionState === 'failed' || pc.connectionState === 'closed') {
            rejectOnce(new Error(`WebRTC peer connection ${pc.connectionState}`));
          }
        };
      });
      // Prevent unhandled rejection if `postJson(join)` throws before `await channelReady`.
      channelReady.catch(() => {});

      await postJson(
        `${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}/signal`,
        {
          from: this.peerLabel,
          to: 'host',
          kind: 'join',
          payload: ''
        },
        this._signalHeaders()
      );
      if (this.closed) {
        throw new Error('Transport closed');
      }

      this.pollTimer = setInterval(() => {
        this._pollSignals().catch(() => {});
      }, 350);
      await this._pollSignals().catch(() => {});
      if (this.closed) {
        throw new Error('Transport closed');
      }
      await channelReady;
    } catch (err) {
      clearTimeout(this.connectTimer);
      this.connectTimer = null;
      clearInterval(this.pollTimer);
      this.pollTimer = null;
      this.close();
      throw err;
    } finally {
      clearTimeout(this.connectTimer);
      this.connectTimer = null;
      this._rejectConnect = null;
    }
  }

  async _pollSignals() {
    if (this.closed || this.polling) return;
    this.polling = true;
    try {
      const url = `${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}/signal?since=${this.lastSignalId}&to=${encodeURIComponent(this.peerLabel)}`;
      const headers = this._signalHeaders();
      const resp = await (headers ? fetch(url, { headers }) : fetch(url));
      if (this.closed || !resp.ok) return;
      const list = await resp.json();
      if (this.closed || !Array.isArray(list)) return;
      for (const sig of list) {
        if (this.closed) break;
        if (typeof sig?.id === 'number' && sig.id > this.lastSignalId) {
          this.lastSignalId = sig.id;
        }
        if (!sig || sig.from !== 'host') continue;
        try {
          if (sig.kind === 'offer') {
            let desc;
            try {
              desc = JSON.parse(sig.payload);
            } catch {
              continue;
            }
            if (!desc || typeof desc !== 'object') continue;
            await this.pc.setRemoteDescription(desc);
            if (this.closed) break;
            this.remoteDescSet = true;
            const answer = await this.pc.createAnswer();
            if (this.closed) break;
            await this.pc.setLocalDescription(answer);
            if (this.closed) break;
            await postJson(
              `${this.signalBaseUrl}/lobbies/${encodeURIComponent(this.room)}/signal`,
              {
                from: this.peerLabel,
                to: 'host',
                kind: 'answer',
                payload: JSON.stringify(this.pc.localDescription)
              },
              this._signalHeaders()
            );
            for (const cand of this.pendingIce) {
              if (this.closed) break;
              await this.pc.addIceCandidate(cand).catch(() => {});
            }
            this.pendingIce.length = 0;
          } else if (sig.kind === 'ice' && sig.payload) {
            let cand;
            try {
              cand = JSON.parse(sig.payload);
            } catch {
              continue;
            }
            if (!cand || typeof cand !== 'object') continue;
            if (this.remoteDescSet) {
              await this.pc.addIceCandidate(cand).catch(() => {});
            } else {
              this.pendingIce.push(cand);
            }
          }
        } catch (err) {
          console.warn('Skipping malformed/failed guest WebRTC signal:', err);
        }
      }
    } finally {
      this.polling = false;
    }
  }

  send(bytes) {
    if (this.closed || !this.dc || this.dc.readyState !== 'open') return;
    const u8 = toBoundedPacket(bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes));
    if (u8) {
      this.dc.send(u8);
    }
  }

  close() {
    if (this.closed) return;
    this.closed = true;
    clearTimeout(this.connectTimer);
    this.connectTimer = null;
    clearInterval(this.pollTimer);
    this.pollTimer = null;
    const rejectPending = this._rejectConnect;
    this._rejectConnect = null;
    if (rejectPending) {
      rejectPending(new Error('Transport closed'));
    }
    try { this.dc?.close(); } catch {}
    try { this.pc?.close(); } catch {}
    this.onStateChange('disconnected');
  }
}
