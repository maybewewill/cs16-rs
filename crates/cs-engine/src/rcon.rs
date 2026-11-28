//! Server-side GoldSrc RCON (`challenge rcon` / `rcon <ch> "<pw>" <cmd>`) authentication,
//! per-IP brute-force protection (`sv_rcon_*`), and `0xFFFF_FFFF 'l'` chunked responses.
//!
//! Ported from ReHLDS `rehlds/engine/sv_main.cpp` (`SV_Rcon`, `SV_GetChallenge`,
//! `SV_FlushRedirect`, read 2026-11-25).

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasher;

use cs_proto48::bitbuf::MsgWriter;
use cs_proto48::handshake::{encode_a2a_print, encode_s2c_challenge_rcon};
use cs_transport::PeerAddr;

const CHALLENGE_TTL_SECS: f64 = 60.0;
const MAX_CHALLENGE_ENTRIES: usize = 2048;
/// Maximum tracked failed-RCON IP entries (`swds.dll:0x1020421f`, `SV_AddFailedRcon` fixed
/// 32-entry table; oldest entry is evicted when full).
pub const MAX_RCON_FAILURE_ENTRIES: usize = 32;
/// Maximum RCON packet body after the 4-byte `0xFFFF_FFFF` header (`swds.dll:FUN_10204010`).
pub const MAX_RCON_BODY_BYTES: usize = 512;
/// Maximum RCON command length in characters (`swds.dll:FUN_10204010`).
pub const MAX_RCON_COMMAND_CHARS: usize = 1023;
/// Maximum text bytes carried per `0xFFFF_FFFF 'l'` UDP response datagram.
pub const MAX_RCON_REPLY_CHUNK: usize = 1200;

#[derive(Debug, Clone)]
struct ChallengeEntry {
    challenge: u32,
    issued_at: f64,
    touch: u64,
}

#[derive(Debug, Clone, Default)]
struct FailureState {
    timestamps: Vec<f64>,
    total_failures: u32,
    banned_until: Option<f64>,
    last_failure_at: f64,
    touch: u64,
}

/// RCON policy parameters read from server cvars (`sv_rcon_*`).
#[derive(Debug, Clone, Copy)]
pub struct RconPolicy {
    pub max_failures: u32,
    pub min_failures: u32,
    pub min_failure_time: f64,
    pub ban_penalty_mins: f64,
}

impl Default for RconPolicy {
    fn default() -> Self {
        Self {
            max_failures: 10,
            min_failures: 5,
            min_failure_time: 30.0,
            ban_penalty_mins: 0.0,
        }
    }
}

impl RconPolicy {
    /// Clamp RCON brute-force policy to retail `swds.dll:FUN_1020aed0` bounds:
    /// `sv_rcon_minfailures` and `sv_rcon_maxfailures` in `[1, 20]` with `max >= min`,
    /// and `sv_rcon_minfailuretime >= 1`.
    pub fn clamped(self) -> Self {
        let min_failures = self.min_failures.clamp(1, 20);
        let max_failures = self.max_failures.clamp(1, 20).max(min_failures);
        let min_failure_time = if self.min_failure_time.is_finite() {
            self.min_failure_time.max(1.0)
        } else {
            1.0
        };
        let ban_penalty_mins = if self.ban_penalty_mins.is_finite() {
            self.ban_penalty_mins.max(0.0)
        } else {
            0.0
        };
        Self {
            max_failures,
            min_failures,
            min_failure_time,
            ban_penalty_mins,
        }
    }
}

/// Parsed RCON datagram after `0xFFFF_FFFF`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RconDatagram {
    ChallengeRequest,
    Command {
        challenge: u32,
        password: String,
        command: String,
    },
}

/// Parses an OOB `0xFFFF_FFFF` payload if it is an RCON packet (`challenge rcon` or `rcon ...`).
pub fn parse_rcon_datagram(raw: &[u8]) -> Option<RconDatagram> {
    if raw.len() < 5 || !raw.starts_with(&[0xFF, 0xFF, 0xFF, 0xFF]) {
        return None;
    }
    let body = &raw[4..];
    if body.len() > MAX_RCON_BODY_BYTES {
        return None;
    }
    let end = body.iter().position(|&b| b == 0).unwrap_or(body.len());
    let text = std::str::from_utf8(&body[..end]).ok()?.trim();
    if text.eq_ignore_ascii_case("challenge rcon")
        || text.split_whitespace().take(2).eq(["challenge", "rcon"])
            && text.split_whitespace().count() == 2
    {
        return Some(RconDatagram::ChallengeRequest);
    }
    let after_rcon = text
        .strip_prefix("rcon")
        .filter(|s| s.starts_with(char::is_whitespace))?
        .trim_start();
    let idx = after_rcon.find(char::is_whitespace)?;
    let (ch_str, rest) = (&after_rcon[..idx], after_rcon[idx..].trim_start());
    let challenge = ch_str.parse::<u32>().ok()?;
    let (password, command) = if let Some(after_q) = rest.strip_prefix('"') {
        let close = after_q.find('"')?;
        let pw = &after_q[..close];
        let cmd = after_q[close + 1..].trim_start();
        (pw.to_string(), cmd.to_string())
    } else {
        // Retail `swds.dll` `SV_Rcon` (`0x1020b1bf..0x1020b223`): parse only the password token
        // and pass the raw remainder verbatim to `Cmd_ExecuteString`, preserving quotes inside
        // commands such as `hostname "My CS 1.6 Server"`.
        let pw_end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        if pw_end == 0 {
            return None;
        }
        let pw = &rest[..pw_end];
        let cmd = rest[pw_end..].trim_start();
        (pw.to_string(), cmd.to_string())
    };
    Some(RconDatagram::Command {
        challenge,
        password,
        command,
    })
}

/// Outcome of handling an RCON packet before A2S/connect dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RconDecision {
    /// Reply directly with these OOB datagrams (`challenge rcon ...` or `l` error).
    Reply(Vec<Vec<u8>>),
    /// Authenticated RCON command ready to run on `Server`.
    Execute(String),
}

/// Constant-time byte slice equality (`SEC-11`) to avoid timing side-channels on `rcon_password`.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    for i in 0..max_len {
        let ab = *a.get(i).unwrap_or(&0);
        let bb = *b.get(i).unwrap_or(&0);
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

/// Per-server RCON challenge + brute-force state.
#[derive(Debug)]
pub struct RconState {
    challenges: HashMap<PeerAddr, ChallengeEntry>,
    by_touch: BTreeMap<u64, PeerAddr>,
    next_touch: u64,
    /// Per-server OS-entropy-seeded SipHash key for unpredictable RCON challenges (`SEC-07`).
    challenge_key: RandomState,
    challenge_seq: u64,
    failures: HashMap<PeerAddr, FailureState>,
    next_failure_touch: u64,
}

impl Default for RconState {
    fn default() -> Self {
        Self::new()
    }
}

impl RconState {
    pub fn new() -> Self {
        Self {
            challenges: HashMap::new(),
            by_touch: BTreeMap::new(),
            next_touch: 1,
            challenge_key: RandomState::new(),
            challenge_seq: 1,
            failures: HashMap::new(),
            next_failure_touch: 1,
        }
    }

    pub fn reset(&mut self) {
        self.failures.clear();
        self.challenges.clear();
        self.by_touch.clear();
    }

    /// Number of tracked failed-RCON base IP entries (bounded to [`MAX_RCON_FAILURE_ENTRIES`]).
    pub fn failure_entry_count(&self) -> usize {
        self.failures.len()
    }

    /// Number of tracked RCON challenge base IP entries (bounded to `MAX_CHALLENGE_ENTRIES`).
    pub fn challenge_entry_count(&self) -> usize {
        self.challenges.len()
    }

    pub fn is_ip_banned(&mut self, addr: &PeerAddr, now: f64) -> bool {
        // Failures are counted per IP address, not per source port.
        let addr = crate::bans::base_peer(addr);
        let Some(state) = self.failures.get_mut(&addr) else {
            return false;
        };
        match state.banned_until {
            Some(until) if until.is_infinite() || now < until => true,
            Some(_) => {
                state.banned_until = None;
                state.total_failures = 0;
                state.timestamps.clear();
                false
            }
            None => false,
        }
    }

    fn issue_challenge(&mut self, addr: PeerAddr, now: f64) -> u32 {
        let seq = self.challenge_seq;
        self.challenge_seq = self.challenge_seq.wrapping_add(1);
        // Keyed SipHash seeded from OS entropy per server (`SEC-07`): observing one challenge
        // reveals neither the secret key nor any other peer's next challenge.
        let raw = self.challenge_key.hash_one((addr, seq, now.to_bits()));
        let mixed = (raw ^ (raw >> 32)) as u32 & 0x7FFF_FFFF;
        let challenge = if mixed == 0 { 1 } else { mixed };
        let touch = self.next_touch;
        self.next_touch += 1;

        if !self.challenges.contains_key(&addr)
            && self.challenges.len() >= MAX_CHALLENGE_ENTRIES
            && let Some((_, oldest)) = self.by_touch.pop_first()
        {
            self.challenges.remove(&oldest);
        }
        if let Some(prev) = self.challenges.get(&addr) {
            self.by_touch.remove(&prev.touch);
        }
        self.by_touch.insert(touch, addr);
        self.challenges.insert(
            addr,
            ChallengeEntry {
                challenge,
                issued_at: now,
                touch,
            },
        );
        challenge
    }

    fn invalidate_challenge(&mut self, addr: &PeerAddr) {
        if let Some(prev) = self.challenges.remove(addr) {
            self.by_touch.remove(&prev.touch);
        }
    }

    fn validate_challenge(&self, addr: &PeerAddr, challenge: u32, now: f64) -> bool {
        self.challenges.get(addr).is_some_and(|e| {
            e.challenge == challenge
                && now >= e.issued_at
                && now - e.issued_at <= CHALLENGE_TTL_SECS
        })
    }

    fn record_failure(&mut self, addr: PeerAddr, now: f64, policy: RconPolicy) -> bool {
        let policy = policy.clamped();
        // Retail `swds.dll:0x10204200..0x10204260` (`SV_AddFailedRcon`): bound failed-RCON IP
        // tracking to 32 entries, preferring unbanned/expired entries before evicting active
        // bans so spoofed peers cannot flush a banned attacker (`SEC-10`).
        if !self.failures.contains_key(&addr) && self.failures.len() >= MAX_RCON_FAILURE_ENTRIES {
            let is_active_ban = |s: &FailureState| {
                s.banned_until
                    .is_some_and(|until| until.is_infinite() || now < until)
            };
            let evict = self
                .failures
                .iter()
                .min_by(|(_, a), (_, b)| {
                    is_active_ban(a)
                        .cmp(&is_active_ban(b))
                        .then_with(|| a.last_failure_at.total_cmp(&b.last_failure_at))
                        .then_with(|| a.touch.cmp(&b.touch))
                })
                .map(|(k, _)| *k);
            if let Some(evict) = evict {
                self.failures.remove(&evict);
            }
        }
        let touch = self.next_failure_touch;
        self.next_failure_touch = self.next_failure_touch.saturating_add(1);
        let entry = self.failures.entry(addr).or_default();
        entry.last_failure_at = now;
        entry.touch = touch;
        entry.total_failures = entry.total_failures.saturating_add(1);
        let window = policy.min_failure_time;
        entry.timestamps.push(now);
        entry.timestamps.retain(|&t| now - t <= window);

        let min_exceeded = entry.timestamps.len() >= policy.min_failures as usize;
        let max_exceeded = entry.total_failures >= policy.max_failures;
        if min_exceeded || max_exceeded {
            entry.banned_until = if policy.ban_penalty_mins <= 0.0 {
                Some(f64::INFINITY)
            } else {
                Some(now + policy.ban_penalty_mins * 60.0)
            };
            true
        } else {
            false
        }
    }

    /// Validates an incoming parsed RCON packet. Returns either direct reply datagrams or the
    /// command string to execute on the server console (`swds.dll:FUN_10204010`,
    /// `FUN_1020aed0`, `FUN_10208a50`).
    pub fn evaluate(
        &mut self,
        from: PeerAddr,
        now: f64,
        dgram: RconDatagram,
        rcon_password: &str,
        policy: RconPolicy,
    ) -> RconDecision {
        let policy = policy.clamped();
        // Challenges and failure counters belong to the IP address (`NET_CompareBaseAdr`): a
        // client that changes its source port gets neither a fresh failure allowance nor a way
        // around a ban, and its challenge stays valid across the port change.
        let from = crate::bans::base_peer(&from);
        match dgram {
            RconDatagram::ChallengeRequest => {
                if self.is_ip_banned(&from, now) {
                    return RconDecision::Reply(vec![encode_a2a_print(
                        "You have been banned from this server.\n",
                    )]);
                }
                let ch = self.issue_challenge(from, now);
                RconDecision::Reply(vec![encode_s2c_challenge_rcon(ch)])
            }
            RconDatagram::Command {
                challenge,
                password,
                command,
            } => {
                if self.is_ip_banned(&from, now) {
                    return RconDecision::Reply(vec![encode_a2a_print(
                        "You have been banned from this server.\n",
                    )]);
                }
                if !self.validate_challenge(&from, challenge, now) {
                    return RconDecision::Reply(vec![encode_a2a_print("Bad challenge.\n")]);
                }
                if rcon_password.is_empty() {
                    return RconDecision::Reply(vec![encode_a2a_print(
                        "Bad rcon_password.\nNo password set for this server.\n",
                    )]);
                }
                if !constant_time_eq(password.as_bytes(), rcon_password.as_bytes()) {
                    // Consume the challenge on failed auth so it cannot be replayed (`SEC-07`).
                    self.invalidate_challenge(&from);
                    let banned = self.record_failure(from, now, policy);
                    let msg = if banned {
                        "Bad rcon_password.\nYou have been banned from this server.\n"
                    } else {
                        "Bad rcon_password.\n"
                    };
                    return RconDecision::Reply(vec![encode_a2a_print(msg)]);
                }
                let trimmed = command.trim();
                if trimmed.is_empty() {
                    // Retail `swds.dll:0x1020b1da..0x1020b1fb` (`SV_Rcon`): empty command logs
                    // locally ("Empty rcon\n") and sends no OOB reply packet.
                    return RconDecision::Reply(Vec::new());
                }
                let capped: String = command.chars().take(MAX_RCON_COMMAND_CHARS).collect();
                RconDecision::Execute(capped)
            }
        }
    }
}

/// Splits RCON console output into `0xFFFF_FFFF 'l' <chunk>\0` datagrams (`SV_FlushRedirect`).
/// Returns no packets when `text` is empty (matching retail `swds.dll` `SV_FlushRedirect`).
pub fn encode_rcon_reply(text: &str) -> Vec<Vec<u8>> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut packets = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let mut end = (start + MAX_RCON_REPLY_CHUNK).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            break;
        }
        let chunk = &text[start..end];
        let mut w = MsgWriter::with_capacity(chunk.len() + 8);
        w.write_i32(-1);
        w.write_u8(b'l');
        w.write_str(chunk);
        packets.push(w.into_bytes());
        start = end;
    }
    packets
}

#[cfg(test)]
mod tests {
    use super::*;
    use cs_proto48::handshake::{OobPacket, encode_challenge_rcon, encode_rcon, parse_oob_packet};

    fn peer(n: u32) -> PeerAddr {
        PeerAddr::Loopback(n)
    }

    #[test]
    fn rcon_challenge_auth_and_chunking_work() {
        let mut rcon = RconState::new();
        let req = parse_rcon_datagram(&encode_challenge_rcon()).unwrap();
        let RconDecision::Reply(ch_pkt) =
            rcon.evaluate(peer(1), 10.0, req, "secret", RconPolicy::default())
        else {
            panic!("expected challenge reply");
        };
        assert!(ch_pkt[0].len() <= 64);
        let OobPacket::S2cChallengeRcon(ch) = parse_oob_packet(&ch_pkt[0]).unwrap() else {
            panic!("expected S2cChallengeRcon");
        };

        let cmd_pkt = encode_rcon(ch, "secret", "status");
        let parsed = parse_rcon_datagram(&cmd_pkt).unwrap();
        assert_eq!(
            rcon.evaluate(peer(1), 10.1, parsed, "secret", RconPolicy::default()),
            RconDecision::Execute("status".into())
        );

        let long = "x".repeat(3000);
        let chunks = encode_rcon_reply(&long);
        assert_eq!(chunks.len(), 3);
        for c in chunks {
            assert!(c.len() <= MAX_RCON_REPLY_CHUNK + 8);
        }
    }

    #[test]
    fn rcon_brute_force_triggers_ban_and_empty_password_rejects() {
        let mut rcon = RconState::new();
        let req = parse_rcon_datagram(&encode_challenge_rcon()).unwrap();
        let RconDecision::Reply(pkt) = rcon.evaluate(peer(2), 1.0, req, "", RconPolicy::default())
        else {
            panic!();
        };
        let OobPacket::S2cChallengeRcon(ch) = parse_oob_packet(&pkt[0]).unwrap() else {
            panic!();
        };
        let parsed = parse_rcon_datagram(&encode_rcon(ch, "any", "status")).unwrap();
        let RconDecision::Reply(r) = rcon.evaluate(peer(2), 1.1, parsed, "", RconPolicy::default())
        else {
            panic!("empty rcon_password must fail");
        };
        assert!(String::from_utf8_lossy(&r[0]).contains("No password set for this server.\n"));

        // Bad challenge must NOT count toward record_failure (`swds.dll:FUN_10204010`).
        let policy = RconPolicy {
            max_failures: 3,
            min_failures: 3,
            min_failure_time: 10.0,
            ban_penalty_mins: 5.0,
        };
        for attempt in 0..5 {
            let p =
                parse_rcon_datagram(&encode_rcon(ch.wrapping_add(1), "wrong", "status")).unwrap();
            let RconDecision::Reply(rep) = rcon.evaluate(
                peer(2),
                1.5 + f64::from(attempt) * 0.01,
                p,
                "secret",
                policy,
            ) else {
                panic!("bad challenge must reply");
            };
            assert!(String::from_utf8_lossy(&rep[0]).contains("Bad challenge."));
        }
        assert!(!rcon.is_ip_banned(&peer(2), 1.8));

        for attempt in 0..3 {
            let t = 2.0 + f64::from(attempt);
            let req = parse_rcon_datagram(&encode_challenge_rcon()).unwrap();
            let RconDecision::Reply(ch_pkt) = rcon.evaluate(peer(2), t, req, "secret", policy)
            else {
                panic!("expected fresh challenge before attempt {attempt}");
            };
            let OobPacket::S2cChallengeRcon(fresh_ch) = parse_oob_packet(&ch_pkt[0]).unwrap()
            else {
                panic!();
            };
            let p = parse_rcon_datagram(&encode_rcon(fresh_ch, "wrong", "status")).unwrap();
            let _ = rcon.evaluate(peer(2), t + 0.1, p, "secret", policy);
        }
        assert!(rcon.is_ip_banned(&peer(2), 5.0));
        // Even correct password is rejected while banned.
        let good = parse_rcon_datagram(&encode_rcon(ch, "secret", "status")).unwrap();
        assert!(matches!(
            rcon.evaluate(peer(2), 5.5, good, "secret", policy),
            RconDecision::Reply(_)
        ));
        // Expires after 5 minutes.
        assert!(!rcon.is_ip_banned(&peer(2), 400.0));

        // 512-byte body cap and RconPolicy clamping.
        let oversized = vec![0xFF, 0xFF, 0xFF, 0xFF]
            .into_iter()
            .chain(std::iter::repeat_n(b'a', MAX_RCON_BODY_BYTES + 1))
            .collect::<Vec<_>>();
        assert!(parse_rcon_datagram(&oversized).is_none());

        let clamped = RconPolicy {
            max_failures: 1,
            min_failures: 25,
            min_failure_time: 0.0,
            ban_penalty_mins: -1.0,
        }
        .clamped();
        assert_eq!(clamped.min_failures, 20);
        assert_eq!(clamped.max_failures, 20);
        assert_eq!(clamped.min_failure_time, 1.0);
        assert_eq!(clamped.ban_penalty_mins, 0.0);
    }

    #[test]
    fn sec_07_10_11_rcon_challenges_are_unpredictable_consumed_on_failure_and_bans_resist_eviction()
    {
        // SEC-07: two fresh RconState instances must not emit the same deterministic LCG sequence.
        let mut r1 = RconState::new();
        let mut r2 = RconState::new();
        let get_ch = |r: &mut RconState, p: PeerAddr, t: f64| -> u32 {
            let req = parse_rcon_datagram(&encode_challenge_rcon()).unwrap();
            let RconDecision::Reply(pkt) = r.evaluate(p, t, req, "secret", RconPolicy::default())
            else {
                panic!();
            };
            let OobPacket::S2cChallengeRcon(c) = parse_oob_packet(&pkt[0]).unwrap() else {
                panic!();
            };
            c
        };
        let seq1: Vec<u32> = (0..4).map(|i| get_ch(&mut r1, peer(i), 10.0)).collect();
        let seq2: Vec<u32> = (0..4).map(|i| get_ch(&mut r2, peer(i), 10.0)).collect();
        assert_ne!(seq1, seq2, "RCON challenges must be seeded from OS entropy");

        // SEC-07: failed auth invalidates the challenge so it cannot be replayed.
        let ch = get_ch(&mut r1, peer(99), 20.0);
        let bad = parse_rcon_datagram(&encode_rcon(ch, "wrong", "status")).unwrap();
        let RconDecision::Reply(rep1) =
            r1.evaluate(peer(99), 20.1, bad, "secret", RconPolicy::default())
        else {
            panic!();
        };
        assert!(String::from_utf8_lossy(&rep1[0]).contains("Bad rcon_password."));
        let replay = parse_rcon_datagram(&encode_rcon(ch, "wrong", "status")).unwrap();
        let RconDecision::Reply(rep2) =
            r1.evaluate(peer(99), 20.2, replay, "secret", RconPolicy::default())
        else {
            panic!();
        };
        assert!(
            String::from_utf8_lossy(&rep2[0]).contains("Bad challenge."),
            "replaying a challenge after failed auth must fail with Bad challenge"
        );

        // SEC-10: actively banned entry must not be evicted by unbanned single-failure peers.
        let mut r3 = RconState::new();
        let policy = RconPolicy {
            max_failures: 2,
            min_failures: 2,
            min_failure_time: 30.0,
            ban_penalty_mins: 0.0,
        };
        let banned_peer = peer(1000);
        for attempt in 0..2 {
            let c = get_ch(&mut r3, banned_peer, 1.0 + f64::from(attempt));
            let p = parse_rcon_datagram(&encode_rcon(c, "wrong", "status")).unwrap();
            let _ = r3.evaluate(banned_peer, 1.1 + f64::from(attempt), p, "secret", policy);
        }
        assert!(r3.is_ip_banned(&banned_peer, 3.0));
        for i in 1..=(MAX_RCON_FAILURE_ENTRIES as u32 + 20) {
            let p_other = peer(i);
            let t = 5.0 + f64::from(i);
            let c = get_ch(&mut r3, p_other, t);
            let bad = parse_rcon_datagram(&encode_rcon(c, "wrong", "status")).unwrap();
            let _ = r3.evaluate(p_other, t + 0.1, bad, "secret", policy);
        }
        assert!(
            r3.is_ip_banned(&banned_peer, 100.0),
            "unbanned peers must be evicted before an actively banned entry"
        );
    }
}
