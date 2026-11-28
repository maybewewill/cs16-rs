//! IP/CIDR (`addip`/`removeip`/`listip`/`writeip`) and SteamID/AuthID (`banid`/`removeid`/
//! `listid`/`writeid`) ban lists enforced at connect time.
//!
//! Ported from ReHLDS `rehlds/engine/sv_user.cpp` / `host_cmd.cpp` (read 2026-11-25).

use std::net::{IpAddr, Ipv4Addr};

use cs_transport::PeerAddr;

#[derive(Debug, Clone, PartialEq)]
pub struct IpBan {
    pub pattern: String,
    pub ipv4_net: Option<(u32, u32)>,
    pub expires_at: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IdBan {
    pub auth_id: String,
    pub expires_at: Option<f64>,
}

#[derive(Debug, Default, Clone)]
pub struct BanList {
    pub ip_bans: Vec<IpBan>,
    pub id_bans: Vec<IdBan>,
}

fn parse_ip_pattern(pattern: &str) -> Option<(u32, u32)> {
    let trimmed = pattern.trim();
    if let Some((ip_part, prefix_str)) = trimmed.split_once('/') {
        let ip: Ipv4Addr = ip_part.parse().ok()?;
        let bits: u32 = prefix_str.parse().ok()?;
        if bits > 32 {
            return None;
        }
        let mask = if bits == 0 {
            0
        } else {
            u32::MAX << (32 - bits)
        };
        return Some((u32::from(ip) & mask, mask));
    }
    let ip: Ipv4Addr = trimmed.parse().ok()?;
    let octets = ip.octets();
    // GoldSrc `addip` treats trailing `.0` octets as subnet wildcards (`192.168.1.0` -> `/24`).
    let mask = if octets == [0, 0, 0, 0] {
        0
    } else if octets[1..] == [0, 0, 0] {
        0xFF00_0000
    } else if octets[2..] == [0, 0] {
        0xFFFF_0000
    } else if octets[3] == 0 {
        0xFFFF_FF00
    } else {
        u32::MAX
    };
    Some((u32::from(ip) & mask, mask))
}

impl BanList {
    pub fn prune(&mut self, now: f64) {
        self.ip_bans
            .retain(|b| b.expires_at.is_none_or(|until| now < until));
        self.id_bans
            .retain(|b| b.expires_at.is_none_or(|until| now < until));
    }

    pub fn add_ip(&mut self, minutes: f64, pattern: &str, now: f64) -> Result<(), String> {
        let pat = pattern.trim();
        if pat.is_empty() {
            return Err("Usage: addip <minutes> <ipaddress>".into());
        }
        let ipv4_net = parse_ip_pattern(pat);
        // Only an IPv4 address / CIDR, or an in-process / browser peer label (`loopback:3`),
        // is a pattern: the text is written to `listip.cfg` and printed back, so it must not
        // carry whitespace, quotes or `;`.
        let peer_label = ["loopback:", "web:", "wt:"].iter().any(|p| {
            pat.strip_prefix(p)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        if ipv4_net.is_none() && !peer_label {
            return Err(format!("Invalid IP address: {}", pat.escape_default()));
        }
        let expires_at = if minutes > 0.0 && minutes.is_finite() {
            Some(now + minutes * 60.0)
        } else {
            None
        };
        if let Some(existing) = self.ip_bans.iter_mut().find(|b| b.pattern == pat) {
            existing.expires_at = expires_at;
        } else {
            self.ip_bans.push(IpBan {
                pattern: pat.to_string(),
                ipv4_net,
                expires_at,
            });
        }
        Ok(())
    }

    pub fn remove_ip(&mut self, pattern: &str) -> bool {
        let pat = pattern.trim();
        let before = self.ip_bans.len();
        self.ip_bans.retain(|b| b.pattern != pat);
        self.ip_bans.len() != before
    }

    pub fn is_ip_banned(&mut self, addr: &PeerAddr, now: f64) -> bool {
        self.prune(now);
        let peer_str = addr.to_string();
        for ban in &self.ip_bans {
            if let (Some((net, mask)), PeerAddr::Udp(sa)) = (ban.ipv4_net, addr)
                && let IpAddr::V4(v4) = sa.ip()
                && (u32::from(v4) & mask) == net
            {
                return true;
            }
            if ban.pattern == peer_str {
                return true;
            }
        }
        false
    }

    pub fn list_ip(&mut self, now: f64) -> String {
        self.prune(now);
        if self.ip_bans.is_empty() {
            return "IP filter list: empty\n".to_string();
        }
        let mut out = format!("IP filter list ({}):\n", self.ip_bans.len());
        for (i, b) in self.ip_bans.iter().enumerate() {
            let mins = match b.expires_at {
                Some(until) => format!("{:.2} min", ((until - now) / 60.0).max(0.0)),
                None => "permanent".to_string(),
            };
            out.push_str(&format!("{}: {} : {}\n", i + 1, b.pattern, mins));
        }
        out
    }

    pub fn write_ip_cfg(&mut self, now: f64) -> String {
        self.prune(now);
        let mut out = String::new();
        for b in &self.ip_bans {
            // Retail `swds.dll` `SV_WriteIP_f` (`0x1020e5c0`): persist permanent bans only.
            if b.expires_at.is_some() {
                continue;
            }
            out.push_str(&format!("addip 0.00 {}\n", b.pattern));
        }
        out
    }

    pub fn add_id(&mut self, minutes: f64, auth_id: &str, now: f64) -> Result<(), String> {
        let id = auth_id.trim();
        if id.is_empty() {
            return Err("Usage: banid <minutes> <#userid | uniqueid> [kick]".into());
        }
        if !is_valid_auth_id(id) {
            return Err("Invalid uniqueid".into());
        }
        let expires_at = if minutes > 0.0 && minutes.is_finite() {
            Some(now + minutes * 60.0)
        } else {
            None
        };
        if let Some(existing) = self
            .id_bans
            .iter_mut()
            .find(|b| b.auth_id.eq_ignore_ascii_case(id))
        {
            existing.expires_at = expires_at;
        } else {
            self.id_bans.push(IdBan {
                auth_id: id.to_string(),
                expires_at,
            });
        }
        Ok(())
    }

    pub fn remove_id(&mut self, auth_id: &str) -> bool {
        let id = auth_id.trim();
        let before = self.id_bans.len();
        self.id_bans.retain(|b| !b.auth_id.eq_ignore_ascii_case(id));
        self.id_bans.len() != before
    }

    pub fn is_id_banned(&mut self, auth_id: &str, now: f64) -> bool {
        self.prune(now);
        if auth_id.is_empty() {
            return false;
        }
        self.id_bans
            .iter()
            .any(|b| b.auth_id.eq_ignore_ascii_case(auth_id))
    }

    pub fn list_id(&mut self, now: f64) -> String {
        self.prune(now);
        if self.id_bans.is_empty() {
            return "ID filter list: empty\n".to_string();
        }
        let mut out = format!("ID filter list ({}):\n", self.id_bans.len());
        for (i, b) in self.id_bans.iter().enumerate() {
            let mins = match b.expires_at {
                Some(until) => format!("{:.2} min", ((until - now) / 60.0).max(0.0)),
                None => "permanent".to_string(),
            };
            out.push_str(&format!("{}: {} : {}\n", i + 1, b.auth_id, mins));
        }
        out
    }

    pub fn write_id_cfg(&mut self, now: f64) -> String {
        self.prune(now);
        let mut out = String::new();
        for b in &self.id_bans {
            // Retail `swds.dll` `SV_WriteID_f` (`0x1020e780`): persist permanent bans only.
            if b.expires_at.is_some() {
                continue;
            }
            out.push_str(&format!("banid 0.00 {}\n", b.auth_id));
        }
        out
    }
}

/// The uniqueid `HLDS` prints for the in-process (listen server host) peer
/// (hw.dll `SV_GetIDString`, 0x1020aef0).
pub const LOOPBACK_AUTH_ID: &str = "VALVE_ID_LOOPBACK";
/// The uniqueid of a bot made by `create_fake_client`.
pub const BOT_AUTH_ID: &str = "BOT";

/// The uniqueid of a peer on the LAN server (`sv_lan 1`): retail hands every client the same
/// string, so only the IP ban list can tell them apart (hw.dll `SV_GetIDString`, 0x1020afe0).
pub const LAN_AUTH_ID: &str = "VALVE_ID_LAN";

/// Derives the uniqueid of a connecting peer in the formats retail prints
/// (`SV_GetIDString`, hw.dll 0x1020afe0 / 0x1020aef0), from what the SERVER observes of it.
///
/// * in-process (loopback) peer: `VALVE_ID_LOOPBACK`. Only the in-process transport counts: a
///   UDP client on `127.0.0.1` is an ordinary IP client in retail too.
/// * `sv_lan 1`: `VALVE_ID_LAN` for every client.
/// * an HLTV proxy gets the id of its address like everyone else (retail prints `HLTV` for it
///   in `status`, see the console), so a banned address or id can never reconnect as a proxy.
/// * otherwise `VALVE_%u:%u:%u` (universe 0, low bit, id >> 1) with the 32-bit account number
///   taken from the MD5 of the peer's base IP address (no port). The id is stable across
///   reconnects, so `banid` holds, and no client-sent byte takes part: not the `*sid` /
///   `steamid` userinfo, not the `STEAM_` text of the protinfo and not the SteamID inside
///   the auth ticket (there is no Steam backend to validate any of them, so each is as
///   forgeable as the next and would let a player claim an admin's identity). Clients behind
///   one NAT address share one id, as WON-era retail servers did.
/// * browser / WebTransport peers (no observable IP): the same format, from the connection's
///   unique `userid`, never from the reusable peer number.
pub fn derive_auth_id(from: &PeerAddr, userid: i32, sv_lan: bool) -> String {
    let account = |text: String| {
        let digest = cs_proto48::crypto::md5_hex(text.as_bytes());
        // 8 hex digits = 32 bits; zero would read as "pending" in retail, so never 0.
        let n = u32::from_str_radix(&digest[..8], 16).unwrap_or(1).max(1);
        format!("VALVE_0:{}:{}", n & 1, n >> 1)
    };
    if matches!(from, PeerAddr::Loopback(_)) {
        return LOOPBACK_AUTH_ID.to_string();
    }
    if sv_lan {
        return LAN_AUTH_ID.to_string();
    }
    match from {
        PeerAddr::Udp(sa) => account(sa.ip().to_string()),
        PeerAddr::Web(_) => account(format!("web-session:{userid}")),
        PeerAddr::WebTransport(_) => account(format!("wt-session:{userid}")),
        PeerAddr::Loopback(_) => unreachable!("handled above"),
    }
}

/// The address without its port (`NET_CompareBaseAdr`): what challenges, failure counters and
/// ban lists are keyed by, so changing the source port does not give a fresh allowance.
pub fn base_peer(addr: &PeerAddr) -> PeerAddr {
    match addr {
        PeerAddr::Udp(sa) => {
            let mut base = *sa;
            base.set_port(0);
            PeerAddr::Udp(base)
        }
        other => *other,
    }
}

/// Whether `id` is a plausible uniqueid: a short token of `A-Z a-z 0-9 _ : - .`. Anything else
/// (spaces, quotes, `;`, newlines) could split a console line or a `banned.cfg` line.
pub fn is_valid_auth_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b'-' | b'.'))
}

/// Whether a peer must be turned away by `SV_FilterPacket` (hw.dll 0x1020a310): with
/// `sv_filterban` non-zero a peer on the ip list is blocked; with `sv_filterban 0` the list is
/// an allow list and a peer NOT on it is blocked. In-process and browser peers have no IP and
/// are never filtered.
impl BanList {
    pub fn filter_packet(&mut self, addr: &PeerAddr, filterban: bool, now: f64) -> bool {
        if !matches!(addr, PeerAddr::Udp(_)) {
            return false;
        }
        let listed = self.is_ip_banned(addr, now);
        if filterban { listed } else { !listed }
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::*;

    #[test]
    fn ip_and_cidr_and_expiry_work() {
        let mut bans = BanList::default();
        bans.add_ip(5.0, "10.20.30.0", 100.0).unwrap();
        bans.add_ip(0.0, "192.168.5.0/24", 100.0).unwrap();

        let match1 = PeerAddr::Udp(SocketAddr::from(([10, 20, 30, 44], 27005)));
        let match2 = PeerAddr::Udp(SocketAddr::from(([192, 168, 5, 99], 27005)));
        let other = PeerAddr::Udp(SocketAddr::from(([10, 20, 31, 44], 27005)));

        assert!(bans.is_ip_banned(&match1, 110.0));
        assert!(bans.is_ip_banned(&match2, 110.0));
        assert!(!bans.is_ip_banned(&other, 110.0));

        // 5-minute ban expires at t=400; permanent stays.
        assert!(!bans.is_ip_banned(&match1, 405.0));
        assert!(bans.is_ip_banned(&match2, 405.0));

        assert!(bans.remove_ip("192.168.5.0/24"));
        assert!(!bans.is_ip_banned(&match2, 405.0));
    }

    #[test]
    fn id_bans_and_cfg_format_roundtrip() {
        let mut bans = BanList::default();
        bans.add_id(0.0, "STEAM_0:1:4242", 0.0).unwrap();
        assert!(bans.is_id_banned("steam_0:1:4242", 10.0));
        let cfg = bans.write_id_cfg(10.0);
        assert!(cfg.contains("banid 0.00 STEAM_0:1:4242"));
        assert!(bans.remove_id("STEAM_0:1:4242"));
        assert!(!bans.is_id_banned("STEAM_0:1:4242", 10.0));
    }
}
