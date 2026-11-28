//! WASM-compatible lobby directory and signaling queue for `?join=<host:port>&room=<code>`
//! invites and browser WebRTC/WebSocket matchmaking (`/lobbies`).

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::Write as _;
use std::hash::{BuildHasher, Hash, Hasher};
use std::net::IpAddr;

use crate::registry::push_json_str;

/// Normalizes IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) to `IpAddr::V4` so dual-stack
/// HTTP listeners enforce a single per-IP lobby quota (`SEC-19`).
fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

/// Default lobby expiration TTL in seconds.
pub const DEFAULT_LOBBY_TTL_SECS: f64 = 180.0;
/// Default maximum active lobby rooms retained in memory.
pub const DEFAULT_MAX_LOBBIES: usize = 512;
/// Maximum active lobby rooms owned by a single client IP (`SEC-19`).
pub const DEFAULT_MAX_LOBBIES_PER_IP: usize = 8;
/// Maximum signaling messages retained per lobby room.
pub const MAX_SIGNALS_PER_LOBBY: usize = 64;
/// Maximum payload size for a single signaling message (SDP/ICE).
pub const MAX_SIGNAL_PAYLOAD_BYTES: usize = 4096;

/// Errors returned by [`LobbyRegistry`] operations.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LobbyError {
    #[error("invalid room code")]
    InvalidRoom,
    #[error("invalid lobby host")]
    InvalidHost,
    #[error("invalid lobby port")]
    InvalidPort,
    #[error("invalid lobby request payload: {0}")]
    InvalidPayload(&'static str),
    #[error("lobby room not found")]
    NotFound,
    #[error("lobby owner token missing or wrong")]
    Forbidden,
    #[error("lobby capacity reached")]
    CapacityReached,
    #[error("too many lobby rooms from this IP")]
    TooManyForIp,
}

/// Validates a lobby owner token (the secret of the room's creator): 16..=128 URL-safe bytes
/// (`[A-Za-z0-9._~-]`), so it can ride in a `?token=` query unencoded.
pub fn valid_owner_token(token: &str) -> bool {
    (16..=128).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'-'))
}

/// The `token=` value of a query string (`""` when absent).
pub fn token_from_query(query: &str) -> &str {
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix("token="))
        .unwrap_or("")
}

/// Equality that does not stop at the first differing byte.
fn token_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().max(b.len()) {
        diff |= usize::from(a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0));
    }
    diff == 0
}

/// Validates a lobby room code (`[A-Za-z0-9_-]`, 1..=32 bytes).
pub fn valid_room_code(room: &str) -> bool {
    !room.is_empty()
        && room.len() <= 32
        && room
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Validates a lobby host/hostname (`[A-Za-z0-9._:-]`, 1..=253 bytes).
pub fn valid_lobby_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
}

fn valid_peer_label(peer: &str) -> bool {
    !peer.is_empty()
        && peer.len() <= 64
        && peer
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// One WebRTC/WebSocket signaling message queued in a lobby room.
#[derive(Debug, Clone, PartialEq)]
pub struct LobbySignal {
    pub id: u64,
    pub from: String,
    pub to: Option<String>,
    pub kind: String,
    pub payload: String,
    pub timestamp: f64,
}

impl LobbySignal {
    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(128 + self.payload.len());
        let _ = write!(out, "{{\"id\":{},\"from\":", self.id);
        push_json_str(&mut out, &self.from);
        out.push_str(",\"to\":");
        match self.to.as_deref() {
            Some(to) => push_json_str(&mut out, to),
            None => out.push_str("null"),
        }
        out.push_str(",\"kind\":");
        push_json_str(&mut out, &self.kind);
        out.push_str(",\"payload\":");
        push_json_str(&mut out, &self.payload);
        let _ = write!(out, ",\"timestamp\":{:.2}}}", self.timestamp.max(0.0));
        out
    }
}

/// Registered game lobby room entry.
#[derive(Debug, Clone, PartialEq)]
pub struct LobbyInfo {
    pub room: String,
    pub host: String,
    pub port: u16,
    pub map: String,
    pub players: u8,
    pub max_players: u8,
    pub mode: String,
    pub created_at: f64,
    pub last_seen: f64,
}

impl LobbyInfo {
    /// Returns the `?join=<host:port>&room=<code>` invite suffix for this lobby.
    pub fn invite_query(&self) -> String {
        format!("?join={}:{}&room={}", self.host, self.port, self.room)
    }

    pub fn to_json(&self) -> String {
        let mut out = String::with_capacity(192);
        out.push_str("{\"room\":");
        push_json_str(&mut out, &self.room);
        out.push_str(",\"host\":");
        push_json_str(&mut out, &self.host);
        let _ = write!(out, ",\"port\":{}", self.port);
        out.push_str(",\"map\":");
        push_json_str(&mut out, &self.map);
        let _ = write!(
            out,
            ",\"players\":{},\"max_players\":{},\"mode\":",
            self.players, self.max_players
        );
        push_json_str(&mut out, &self.mode);
        out.push_str(",\"invite_query\":");
        push_json_str(&mut out, &self.invite_query());
        let _ = write!(out, ",\"last_seen\":{:.2}}}", self.last_seen.max(0.0));
        out
    }

    /// Serializes the lobby creation response including the room's private `signal_token`
    /// capability secret (`SEC-19`). Never returned by public `GET /lobbies` listings.
    pub fn to_json_with_signal_token(&self, signal_token: &str) -> String {
        let mut out = self.to_json();
        if out.ends_with('}') {
            out.pop();
            out.push_str(",\"signal_token\":");
            push_json_str(&mut out, signal_token);
            out.push('}');
        }
        out
    }
}

#[derive(Debug, Clone)]
struct LobbyRecord {
    info: LobbyInfo,
    /// The creator's secret: refreshing or deleting the room needs it.
    owner_token: String,
    /// Room capability token ALWAYS protecting `POST/GET /lobbies/<room>/signal` (`SEC-19`).
    signal_token: String,
    /// Client IP that created this lobby (normalized, enforces per-IP cap when known, `SEC-19`).
    creator_ip: Option<IpAddr>,
    next_signal_id: u64,
    signals: VecDeque<LobbySignal>,
}

/// Bounded in-memory lobby room & signaling registry.
#[derive(Debug, Clone)]
pub struct LobbyRegistry {
    rooms: BTreeMap<String, LobbyRecord>,
    ttl_secs: f64,
    max_lobbies: usize,
    max_lobbies_per_ip: usize,
    token_hasher_a: RandomState,
    token_hasher_b: RandomState,
    token_seq: u64,
}

impl Default for LobbyRegistry {
    fn default() -> Self {
        Self::new(DEFAULT_LOBBY_TTL_SECS, DEFAULT_MAX_LOBBIES)
    }
}

impl LobbyRegistry {
    pub fn new(ttl_secs: f64, max_lobbies: usize) -> Self {
        Self {
            rooms: BTreeMap::new(),
            ttl_secs: ttl_secs.max(1.0),
            max_lobbies: max_lobbies.max(1),
            max_lobbies_per_ip: DEFAULT_MAX_LOBBIES_PER_IP,
            token_hasher_a: RandomState::new(),
            token_hasher_b: RandomState::new(),
            token_seq: 1,
        }
    }

    fn generate_signal_token(&mut self, room: &str, now_secs: f64) -> String {
        let seq = self.token_seq;
        self.token_seq = self.token_seq.wrapping_add(1);
        let mut h1 = self.token_hasher_a.build_hasher();
        room.hash(&mut h1);
        seq.hash(&mut h1);
        now_secs.to_bits().hash(&mut h1);
        let mut h2 = self.token_hasher_b.build_hasher();
        seq.wrapping_mul(0x9E37_79B9_7F4A_7C15).hash(&mut h2);
        room.hash(&mut h2);
        now_secs.to_bits().rotate_left(17).hash(&mut h2);
        format!("{:016x}{:016x}", h1.finish(), h2.finish())
    }

    /// Returns the capability `signal_token` protecting `room`'s signaling queue (`SEC-19`).
    pub fn signal_token_of(&self, room: &str) -> Option<&str> {
        self.rooms.get(room).map(|r| r.signal_token.as_str())
    }

    /// Removes expired lobby rooms and returns the number purged.
    pub fn expire_stale(&mut self, now_secs: f64) -> usize {
        let ttl = self.ttl_secs;
        let before = self.rooms.len();
        self.rooms.retain(|_, rec| {
            let age = now_secs - rec.info.last_seen;
            age >= 0.0 && age <= ttl
        });
        before - self.rooms.len()
    }

    /// Creates or refreshes a lobby entry. The first registration of a room fixes its
    /// `owner_token`; later upserts (and [`remove`](Self::remove)) must present the same one,
    /// or fail with [`LobbyError::Forbidden`], so nobody can overwrite or delete a room
    /// they did not create.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert(
        &mut self,
        room: &str,
        host: &str,
        port: u16,
        map: &str,
        players: u8,
        max_players: u8,
        mode: &str,
        owner_token: &str,
        now_secs: f64,
    ) -> Result<LobbyInfo, LobbyError> {
        self.upsert_with_options(
            room,
            host,
            port,
            map,
            players,
            max_players,
            mode,
            owner_token,
            None,
            None,
            now_secs,
        )
    }

    /// Like [`upsert`](Self::upsert), enforcing a per-IP lobby cap and optional room
    /// `signal_token` capability secret (`SEC-19`). Refuses new rooms when full instead of
    /// evicting active rooms.
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_with_options(
        &mut self,
        room: &str,
        host: &str,
        port: u16,
        map: &str,
        players: u8,
        max_players: u8,
        mode: &str,
        owner_token: &str,
        signal_token: Option<&str>,
        creator_ip: Option<IpAddr>,
        now_secs: f64,
    ) -> Result<LobbyInfo, LobbyError> {
        let room = room.trim();
        let host = host.trim();
        if !valid_room_code(room) {
            return Err(LobbyError::InvalidRoom);
        }
        if !valid_lobby_host(host) {
            return Err(LobbyError::InvalidHost);
        }
        if port == 0 {
            return Err(LobbyError::InvalidPort);
        }
        if !valid_owner_token(owner_token) {
            return Err(LobbyError::InvalidPayload("missing or invalid owner_token"));
        }
        let clean_signal_token = match signal_token {
            Some(tok) if !tok.is_empty() => {
                if !valid_owner_token(tok) {
                    return Err(LobbyError::InvalidPayload("invalid signal_token"));
                }
                Some(tok.to_string())
            }
            _ => None,
        };
        let clean_mode = match mode.trim() {
            "webrtc" => "webrtc",
            _ => "ws",
        };
        let clean_map = if map.trim().is_empty() {
            "de_dust2".to_string()
        } else {
            map.trim().chars().take(64).collect()
        };

        let creator_ip = creator_ip.map(normalize_ip);
        self.expire_stale(now_secs);
        if let Some(existing) = self.rooms.get(room)
            && !token_eq(&existing.owner_token, owner_token)
        {
            return Err(LobbyError::Forbidden);
        }
        if !self.rooms.contains_key(room) {
            // SEC-19: refuse new room creation instead of evicting active rooms, so flooding
            // POST /lobbies can never evict a victim room and bypass its owner_token.
            if let Some(ip) = creator_ip {
                let ip_count = self
                    .rooms
                    .values()
                    .filter(|r| r.creator_ip == Some(ip))
                    .count();
                if ip_count >= self.max_lobbies_per_ip {
                    return Err(LobbyError::TooManyForIp);
                }
            }
            if self.rooms.len() >= self.max_lobbies {
                return Err(LobbyError::CapacityReached);
            }
        }

        let created_at = self.rooms.get(room).map_or(now_secs, |r| r.info.created_at);
        let info = LobbyInfo {
            room: room.to_string(),
            host: host.to_string(),
            port,
            map: clean_map,
            players,
            max_players: max_players.max(1),
            mode: clean_mode.to_string(),
            created_at,
            last_seen: now_secs,
        };
        if let Some(rec) = self.rooms.get_mut(room) {
            rec.info = info.clone();
            if let Some(tok) = clean_signal_token {
                rec.signal_token = tok;
            }
        } else {
            let effective_signal_token =
                clean_signal_token.unwrap_or_else(|| self.generate_signal_token(room, now_secs));
            self.rooms.insert(
                room.to_string(),
                LobbyRecord {
                    info: info.clone(),
                    owner_token: owner_token.to_string(),
                    signal_token: effective_signal_token,
                    creator_ip,
                    next_signal_id: 1,
                    signals: VecDeque::new(),
                },
            );
        }
        Ok(info)
    }

    pub fn get(&self, room: &str, now_secs: f64) -> Option<&LobbyInfo> {
        if !valid_room_code(room) {
            return None;
        }
        self.rooms.get(room).and_then(|r| {
            let age = now_secs - r.info.last_seen;
            (age >= 0.0 && age <= self.ttl_secs).then_some(&r.info)
        })
    }

    /// Deletes `room` when `owner_token` is the creator's: `NotFound` for an unknown room,
    /// `Forbidden` for a wrong token.
    pub fn remove(&mut self, room: &str, owner_token: &str) -> Result<(), LobbyError> {
        if !valid_room_code(room) {
            return Err(LobbyError::InvalidRoom);
        }
        let rec = self.rooms.get(room).ok_or(LobbyError::NotFound)?;
        if !token_eq(&rec.owner_token, owner_token) {
            return Err(LobbyError::Forbidden);
        }
        self.rooms.remove(room);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.rooms.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rooms.is_empty()
    }

    pub fn list_json(&self, now_secs: f64) -> String {
        let mut out = String::from("[");
        let mut first = true;
        for rec in self.rooms.values() {
            let age = now_secs - rec.info.last_seen;
            if age < 0.0 || age > self.ttl_secs {
                continue;
            }
            if !first {
                out.push(',');
            }
            first = false;
            out.push_str(&rec.info.to_json());
        }
        out.push(']');
        out
    }

    /// Appends a WebRTC/room signaling message to `room`.
    pub fn push_signal(
        &mut self,
        room: &str,
        from: &str,
        to: Option<&str>,
        kind: &str,
        payload: &str,
        now_secs: f64,
    ) -> Result<LobbySignal, LobbyError> {
        self.push_signal_with_token(room, from, to, kind, payload, None, now_secs)
    }

    /// Appends a signaling message to `room`, enforcing the room's optional `signal_token`
    /// capability secret (`SEC-19`) and NOT refreshing `last_seen` (only authenticated owner
    /// refreshes keep a room alive).
    #[allow(clippy::too_many_arguments)]
    pub fn push_signal_with_token(
        &mut self,
        room: &str,
        from: &str,
        to: Option<&str>,
        kind: &str,
        payload: &str,
        auth_token: Option<&str>,
        now_secs: f64,
    ) -> Result<LobbySignal, LobbyError> {
        if !valid_room_code(room) {
            return Err(LobbyError::InvalidRoom);
        }
        if !valid_peer_label(from.trim()) {
            return Err(LobbyError::InvalidPayload("invalid 'from' peer"));
        }
        let clean_to = match to.map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) if valid_peer_label(t) => Some(t.to_string()),
            Some(_) => return Err(LobbyError::InvalidPayload("invalid 'to' peer")),
            None => None,
        };
        let clean_kind = match kind.trim() {
            k @ ("offer" | "answer" | "ice" | "join") => k.to_string(),
            _ => return Err(LobbyError::InvalidPayload("invalid signal kind")),
        };
        if payload.len() > MAX_SIGNAL_PAYLOAD_BYTES {
            return Err(LobbyError::InvalidPayload("signal payload too large"));
        }

        self.expire_stale(now_secs);
        let rec = self.rooms.get_mut(room).ok_or(LobbyError::NotFound)?;
        let provided = auth_token.unwrap_or("");
        if !(token_eq(&rec.signal_token, provided) || token_eq(&rec.owner_token, provided)) {
            return Err(LobbyError::Forbidden);
        }
        let id = rec.next_signal_id;
        rec.next_signal_id = rec.next_signal_id.saturating_add(1);
        let sig = LobbySignal {
            id,
            from: from.trim().to_string(),
            to: clean_to,
            kind: clean_kind,
            payload: payload.to_string(),
            timestamp: now_secs,
        };
        if rec.signals.len() >= MAX_SIGNALS_PER_LOBBY {
            rec.signals.pop_front();
        }
        rec.signals.push_back(sig.clone());
        Ok(sig)
    }

    /// Returns signaling messages in `room` with `id > since_id`, optionally filtered by `target`.
    pub fn poll_signals(
        &self,
        room: &str,
        since_id: u64,
        target: Option<&str>,
        now_secs: f64,
    ) -> Result<Vec<LobbySignal>, LobbyError> {
        self.poll_signals_with_token(room, since_id, target, None, now_secs)
    }

    /// Like [`poll_signals`](Self::poll_signals), validating the room's optional `signal_token`
    /// capability secret (`SEC-19`).
    pub fn poll_signals_with_token(
        &self,
        room: &str,
        since_id: u64,
        target: Option<&str>,
        auth_token: Option<&str>,
        now_secs: f64,
    ) -> Result<Vec<LobbySignal>, LobbyError> {
        if !valid_room_code(room) {
            return Err(LobbyError::InvalidRoom);
        }
        let rec = self.rooms.get(room).ok_or(LobbyError::NotFound)?;
        let age = now_secs - rec.info.last_seen;
        if age < 0.0 || age > self.ttl_secs {
            return Err(LobbyError::NotFound);
        }
        let provided = auth_token.unwrap_or("");
        if !(token_eq(&rec.signal_token, provided) || token_eq(&rec.owner_token, provided)) {
            return Err(LobbyError::Forbidden);
        }
        let list = rec
            .signals
            .iter()
            .filter(|s| {
                s.id > since_id
                    && match target {
                        Some(t) => s.to.as_deref().is_none_or(|dst| dst == t),
                        None => true,
                    }
            })
            .cloned()
            .collect();
        Ok(list)
    }

    /// Serializes signaling messages returned by [`Self::poll_signals`] into a JSON array.
    pub fn signals_to_json(signals: &[LobbySignal]) -> String {
        let mut out = String::from("[");
        for (idx, s) in signals.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str(&s.to_json());
        }
        out.push(']');
        out
    }

    /// Parses a flat JSON object for `POST /lobbies` and registers the lobby.
    pub fn upsert_from_json(
        &mut self,
        body: &[u8],
        now_secs: f64,
    ) -> Result<LobbyInfo, LobbyError> {
        self.upsert_from_json_with_ip(body, None, None, now_secs)
    }

    /// Parses `POST /lobbies` with optional header owner token and client IP for per-IP quotas.
    pub fn upsert_from_json_with_ip(
        &mut self,
        body: &[u8],
        header_token: Option<&str>,
        creator_ip: Option<IpAddr>,
        now_secs: f64,
    ) -> Result<LobbyInfo, LobbyError> {
        let fields = parse_flat_json_fields(body).map_err(LobbyError::InvalidPayload)?;
        let room = fields
            .get("room")
            .ok_or(LobbyError::InvalidPayload("missing room"))?;
        let host = fields
            .get("host")
            .ok_or(LobbyError::InvalidPayload("missing host"))?;
        let port = fields
            .get("port")
            .and_then(|v| v.parse::<u16>().ok())
            .ok_or(LobbyError::InvalidPort)?;
        let map = fields.get("map").map(String::as_str).unwrap_or("de_dust2");
        let players = fields
            .get("players")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(0);
        let max_players = fields
            .get("max_players")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(16);
        let mode = fields.get("mode").map(String::as_str).unwrap_or("ws");
        let token = fields
            .get("owner_token")
            .map(String::as_str)
            .or(header_token)
            .unwrap_or("");
        let signal_token = fields.get("signal_token").map(String::as_str);
        self.upsert_with_options(
            room,
            host,
            port,
            map,
            players,
            max_players,
            mode,
            token,
            signal_token,
            creator_ip,
            now_secs,
        )
    }

    /// Parses `POST /lobbies` and returns `(LobbyInfo, signal_token)` so HTTP handlers can return
    /// the generated or provided capability secret exclusively to the room creator (`SEC-19`).
    pub fn upsert_from_json_with_ip_and_signal_token(
        &mut self,
        body: &[u8],
        header_token: Option<&str>,
        creator_ip: Option<IpAddr>,
        now_secs: f64,
    ) -> Result<(LobbyInfo, String), LobbyError> {
        let info = self.upsert_from_json_with_ip(body, header_token, creator_ip, now_secs)?;
        let sig_tok = self
            .signal_token_of(&info.room)
            .unwrap_or_default()
            .to_string();
        Ok((info, sig_tok))
    }

    /// Parses a flat JSON object for `POST /lobbies/<room>/signal` and pushes the signal.
    pub fn push_signal_from_json(
        &mut self,
        room: &str,
        body: &[u8],
        now_secs: f64,
    ) -> Result<LobbySignal, LobbyError> {
        self.push_signal_from_json_with_token(room, body, None, now_secs)
    }

    /// Like [`push_signal_from_json`](Self::push_signal_from_json), checking optional auth token
    /// from header or JSON `"token"` field (`SEC-19`).
    pub fn push_signal_from_json_with_token(
        &mut self,
        room: &str,
        body: &[u8],
        header_token: Option<&str>,
        now_secs: f64,
    ) -> Result<LobbySignal, LobbyError> {
        let fields = parse_flat_json_fields(body).map_err(LobbyError::InvalidPayload)?;
        let from = fields
            .get("from")
            .ok_or(LobbyError::InvalidPayload("missing from"))?;
        let to = fields.get("to").map(String::as_str);
        let kind = fields
            .get("kind")
            .ok_or(LobbyError::InvalidPayload("missing kind"))?;
        let payload = fields.get("payload").map(String::as_str).unwrap_or("");
        let auth_token = header_token.or_else(|| fields.get("token").map(String::as_str));
        self.push_signal_with_token(room, from, to, kind, payload, auth_token, now_secs)
    }
}

fn parse_flat_json_fields(body: &[u8]) -> Result<BTreeMap<String, String>, &'static str> {
    let text = std::str::from_utf8(body).map_err(|_| "body must be UTF-8 JSON")?;
    let mut rest = text
        .trim()
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .ok_or("expected JSON object")?
        .trim();
    let mut map = BTreeMap::new();
    while !rest.is_empty() {
        let (key, after_key) = parse_json_string(rest)?;
        let after_colon = after_key
            .trim_start()
            .strip_prefix(':')
            .ok_or("expected ':'")?
            .trim_start();
        if after_colon.starts_with('"') {
            let (val, after_val) = parse_json_string(after_colon)?;
            map.insert(key, val);
            rest = after_val.trim_start();
        } else {
            let end = after_colon.find(',').unwrap_or(after_colon.len());
            let token = after_colon[..end].trim();
            if token.is_empty() || token.starts_with('{') || token.starts_with('[') {
                return Err("unsupported JSON value");
            }
            if token != "null" {
                map.insert(key, token.to_string());
            }
            rest = after_colon[end..].trim_start();
        }
        if let Some(next) = rest.strip_prefix(',') {
            rest = next.trim_start();
            if rest.is_empty() {
                return Err("trailing comma");
            }
        } else if !rest.is_empty() {
            return Err("malformed JSON object");
        }
    }
    Ok(map)
}

fn parse_json_string(input: &str) -> Result<(String, &str), &'static str> {
    let after_open = input.strip_prefix('"').ok_or("expected JSON string")?;
    let mut chars = after_open.char_indices();
    let mut out = String::new();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' => return Ok((out, &after_open[idx + 1..])),
            '\\' => {
                let (_, esc) = chars.next().ok_or("unterminated JSON escape")?;
                match esc {
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    '/' => out.push('/'),
                    'b' => out.push('\u{08}'),
                    'f' => out.push('\u{0C}'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    _ => return Err("unsupported JSON escape"),
                }
            }
            c if (c as u32) < 0x20 => return Err("control character in JSON string"),
            c => out.push(c),
        }
    }
    Err("unterminated JSON string")
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef-secret";

    #[test]
    fn gap_045_lobby_overwrite_and_delete_need_the_owner_token() {
        let mut reg = LobbyRegistry::new(60.0, 4);
        reg.upsert(
            "r1",
            "a.example",
            27016,
            "de_dust2",
            1,
            16,
            "ws",
            TOKEN,
            1.0,
        )
        .unwrap();
        // No token / invalid token: refused as a bad payload, nothing registered.
        assert!(matches!(
            reg.upsert("r2", "a.example", 27016, "m", 1, 16, "ws", "", 1.0),
            Err(LobbyError::InvalidPayload(_))
        ));
        assert!(reg.get("r2", 1.0).is_none());
        // Another party cannot overwrite the host/port of r1 ...
        let other = "ffffffffffffffff-other";
        assert_eq!(
            reg.upsert("r1", "evil.example", 1, "m", 1, 16, "ws", other, 2.0),
            Err(LobbyError::Forbidden)
        );
        assert_eq!(reg.get("r1", 2.0).unwrap().host, "a.example");
        // ... nor delete it.
        assert_eq!(reg.remove("r1", other), Err(LobbyError::Forbidden));
        assert_eq!(reg.remove("r1", ""), Err(LobbyError::Forbidden));
        assert!(reg.get("r1", 2.0).is_some());
        // The owner refreshes and deletes it.
        reg.upsert("r1", "a.example", 27017, "m", 2, 16, "ws", TOKEN, 3.0)
            .unwrap();
        assert_eq!(reg.get("r1", 3.0).unwrap().port, 27017);
        assert_eq!(reg.remove("nope", TOKEN), Err(LobbyError::NotFound));
        assert_eq!(reg.remove("r1", TOKEN), Ok(()));
        assert!(reg.is_empty());
        // An expired room can be taken over by a new owner.
        reg.upsert("r3", "a.example", 1, "m", 0, 16, "ws", TOKEN, 1.0)
            .unwrap();
        reg.upsert("r3", "b.example", 2, "m", 0, 16, "ws", other, 500.0)
            .unwrap();
        assert_eq!(reg.get("r3", 500.0).unwrap().host, "b.example");
    }

    #[test]
    fn lobby_registration_signaling_ttl_and_validation() {
        let mut reg = LobbyRegistry::new(60.0, 4);
        assert!(
            reg.upsert(
                "../bad",
                "127.0.0.1",
                27016,
                "de_dust2",
                1,
                16,
                "ws",
                TOKEN,
                10.0
            )
            .is_err()
        );
        assert!(
            reg.upsert(
                "dust-01",
                "play.example.com",
                0,
                "de_dust2",
                1,
                16,
                "ws",
                TOKEN,
                10.0
            )
            .is_err()
        );

        let info = reg
            .upsert_from_json(
                br#"{"room":"dust-01","host":"play.example.com","port":27016,"map":"de_dust2","players":3,"max_players":16,"mode":"webrtc","owner_token":"0123456789abcdef-secret"}"#,
                10.0,
            )
            .unwrap();
        assert_eq!(
            info.invite_query(),
            "?join=play.example.com:27016&room=dust-01"
        );
        assert!(reg.list_json(15.0).contains("\"room\":\"dust-01\""));
        let sig_token = reg
            .signal_token_of("dust-01")
            .expect("auto-generated signal_token")
            .to_string();
        assert!(valid_owner_token(&sig_token));
        assert!(
            !reg.list_json(15.0).contains(&sig_token),
            "public lobby listing must never leak signal_token"
        );
        // Unauthenticated signaling is forbidden by default (SEC-19).
        assert_eq!(
            reg.push_signal_from_json(
                "dust-01",
                br#"{"from":"host","to":"guest1","kind":"offer","payload":"v=0"}"#,
                12.0,
            ),
            Err(LobbyError::Forbidden)
        );
        assert_eq!(
            reg.poll_signals("dust-01", 0, Some("guest1"), 12.0),
            Err(LobbyError::Forbidden)
        );

        let s1 = reg
            .push_signal_from_json_with_token(
                "dust-01",
                br#"{"from":"host","to":"guest1","kind":"offer","payload":"v=0"}"#,
                Some(&sig_token),
                12.0,
            )
            .unwrap();
        assert_eq!(s1.id, 1);

        let polled = reg
            .poll_signals_with_token("dust-01", 0, Some("guest1"), Some(&sig_token), 12.0)
            .unwrap();
        assert_eq!(polled.len(), 1);
        assert_eq!(polled[0].payload, "v=0");
        assert!(
            reg.poll_signals_with_token("dust-01", 1, Some("guest1"), Some(&sig_token), 12.0)
                .unwrap()
                .is_empty()
        );

        assert_eq!(reg.expire_stale(80.0), 1);
        assert!(reg.is_empty());
    }

    #[test]
    fn sec_19_lobby_capacity_refuses_eviction_per_ip_cap_and_signal_token() {
        let mut reg = LobbyRegistry::new(60.0, 2);
        let ip1: IpAddr = "203.0.113.1".parse().unwrap();
        let ip2: IpAddr = "203.0.113.2".parse().unwrap();
        let sig_tok = "signal-capability-secret-01";
        reg.upsert_with_options(
            "victim",
            "1.2.3.4",
            27016,
            "de_dust2",
            1,
            16,
            "webrtc",
            TOKEN,
            Some(sig_tok),
            Some(ip1),
            10.0,
        )
        .unwrap();
        reg.upsert_with_options(
            "second",
            "1.2.3.5",
            27016,
            "de_dust2",
            1,
            16,
            "webrtc",
            TOKEN,
            None,
            Some(ip2),
            11.0,
        )
        .unwrap();
        // Capacity reached: refuses new rooms instead of evicting "victim".
        assert_eq!(
            reg.upsert_with_options(
                "flood",
                "9.9.9.9",
                27016,
                "de_dust2",
                1,
                16,
                "ws",
                TOKEN,
                None,
                Some(ip2),
                12.0,
            ),
            Err(LobbyError::CapacityReached)
        );
        assert!(reg.get("victim", 12.0).is_some());

        // Signaling with `signal_token` rejects unauthenticated push/poll and does NOT extend TTL.
        assert_eq!(
            reg.push_signal_with_token("victim", "host", Some("g"), "offer", "x", None, 50.0),
            Err(LobbyError::Forbidden)
        );
        assert_eq!(
            reg.poll_signals_with_token("victim", 0, None, Some("wrong-token-000000"), 50.0),
            Err(LobbyError::Forbidden)
        );
        reg.push_signal_with_token(
            "victim",
            "host",
            Some("g"),
            "offer",
            "ok",
            Some(sig_tok),
            50.0,
        )
        .unwrap();
        assert_eq!(
            reg.poll_signals_with_token("victim", 0, Some("g"), Some(sig_tok), 50.0)
                .unwrap()
                .len(),
            1
        );
        // Pushing a signal at t=50 did not extend last_seen=10, so room expires at t=71.
        assert!(reg.get("victim", 71.0).is_none());

        // Per-IP cap refuses > DEFAULT_MAX_LOBBIES_PER_IP rooms from one IP, and IPv4-mapped IPv6
        // (`::ffff:203.0.113.1`) shares the exact same quota as IPv4 `203.0.113.1`.
        let ip1_mapped: IpAddr = "::ffff:203.0.113.1".parse().unwrap();
        let mut reg2 = LobbyRegistry::new(60.0, 64);
        for i in 0..DEFAULT_MAX_LOBBIES_PER_IP {
            let creator = if i % 2 == 0 { ip1 } else { ip1_mapped };
            reg2.upsert_with_options(
                &format!("r{i}"),
                "1.2.3.4",
                27016,
                "de_dust2",
                0,
                16,
                "ws",
                TOKEN,
                None,
                Some(creator),
                1.0,
            )
            .unwrap();
        }
        assert_eq!(
            reg2.upsert_with_options(
                "overflow",
                "1.2.3.4",
                27016,
                "de_dust2",
                0,
                16,
                "ws",
                TOKEN,
                None,
                Some(ip1_mapped),
                1.0,
            ),
            Err(LobbyError::TooManyForIp)
        );
    }
}
