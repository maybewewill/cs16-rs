//! IP/CIDR (`addip`/`removeip`/`listip`/`writeip`) and SteamID/AuthID (`banid`/`removeid`/
//! `listid`/`writeid`) ban lists enforced at connect time.
//!
//! Ported from ReHLDS `rehlds/engine/sv_user.cpp` / `host_cmd.cpp` (read 2026-11-25).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use cs_transport::PeerAddr;

/// Normalizes IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) to `IpAddr::V4` so dual-stack
/// listeners cannot bypass IPv4 bans, rate limiters, or auth-ID derivation (`SEC-03`).
pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct IpBan {
    pub pattern: String,
    pub ipv4_net: Option<(u32, u32)>,
    pub ipv6_net: Option<(u128, u128)>,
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

type ParsedIpPattern = (Option<(u32, u32)>, Option<(u128, u128)>);

fn parse_ip_pattern(pattern: &str) -> ParsedIpPattern {
    let trimmed = pattern.trim();
    if let Some((ip_part, prefix_str)) = trimmed.split_once('/') {
        if let Ok(ip) = ip_part.parse::<Ipv4Addr>() {
            let Ok(bits) = prefix_str.parse::<u32>() else {
                return (None, None);
            };
            if bits > 32 {
                return (None, None);
            }
            let mask = if bits == 0 {
                0
            } else {
                u32::MAX << (32 - bits)
            };
            return (Some((u32::from(ip) & mask, mask)), None);
        }
        if let Ok(ip6) = ip_part.parse::<Ipv6Addr>() {
            let Ok(bits) = prefix_str.parse::<u32>() else {
                return (None, None);
            };
            if bits > 128 {
                return (None, None);
            }
            if let Some(v4) = ip6.to_ipv4_mapped()
                && bits >= 96
            {
                let v4_bits = bits - 96;
                let mask = if v4_bits == 0 {
                    0
                } else {
                    u32::MAX << (32 - v4_bits)
                };
                return (Some((u32::from(v4) & mask, mask)), None);
            }
            let mask = if bits == 0 {
                0
            } else {
                u128::MAX << (128 - bits)
            };
            return (None, Some((u128::from(ip6) & mask, mask)));
        }
        return (None, None);
    }
    if let Ok(ip) = trimmed.parse::<Ipv4Addr>() {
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
        return (Some((u32::from(ip) & mask, mask)), None);
    }
    if let Ok(ip6) = trimmed.parse::<Ipv6Addr>() {
        if let Some(v4) = ip6.to_ipv4_mapped() {
            return (Some((u32::from(v4), u32::MAX)), None);
        }
        return (None, Some((u128::from(ip6), u128::MAX)));
    }
    (None, None)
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
        if !minutes.is_finite() || minutes < 0.0 {
            return Err("Invalid ban duration: minutes must be >= 0".into());
        }
        let (ipv4_net, ipv6_net) = parse_ip_pattern(pat);
        // Only an IPv4/IPv6 address or CIDR, or an in-process / browser peer label
        // (`loopback:3`), is a pattern: the text is written to `listip.cfg` and printed back, so
        // it must not carry whitespace, quotes or `;`.
        let peer_label = ["loopback:", "web:", "wt:"].iter().any(|p| {
            pat.strip_prefix(p)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        if ipv4_net.is_none() && ipv6_net.is_none() && !peer_label {
            return Err(format!("Invalid IP address: {}", pat.escape_default()));
        }
        let expires_at = if minutes > 0.0 {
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
                ipv6_net,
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

    fn matches_ip(&self, ip: IpAddr) -> bool {
        match normalize_ip(ip) {
            IpAddr::V4(v4) => {
                let raw = u32::from(v4);
                self.ip_bans
                    .iter()
                    .any(|b| b.ipv4_net.is_some_and(|(net, mask)| (raw & mask) == net))
            }
            IpAddr::V6(v6) => {
                let raw = u128::from(v6);
                self.ip_bans
                    .iter()
                    .any(|b| b.ipv6_net.is_some_and(|(net, mask)| (raw & mask) == net))
            }
        }
    }

    pub fn is_ip_banned(&mut self, addr: &PeerAddr, now: f64) -> bool {
        self.is_ip_banned_with_remote(addr, None, now)
    }

    /// Checks whether `addr` (or its associated `remote_ip`, e.g. for `PeerAddr::Web` /
    /// `PeerAddr::WebTransport` sessions) matches any active IP/CIDR/label ban (`SEC-03`/`SEC-04`).
    pub fn is_ip_banned_with_remote(
        &mut self,
        addr: &PeerAddr,
        remote_ip: Option<IpAddr>,
        now: f64,
    ) -> bool {
        self.prune(now);
        if let PeerAddr::Udp(sa) = addr
            && self.matches_ip(sa.ip())
        {
            return true;
        }
        if let Some(ip) = remote_ip
            && self.matches_ip(ip)
        {
            return true;
        }
        let peer_str = addr.to_string();
        self.ip_bans.iter().any(|ban| ban.pattern == peer_str)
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
        if !minutes.is_finite() || minutes < 0.0 {
            return Err("Invalid ban duration: minutes must be >= 0".into());
        }
        if !is_valid_auth_id(id) {
            return Err("Invalid uniqueid".into());
        }
        let expires_at = if minutes > 0.0 {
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
///   taken from the MD5 of the peer's normalized base IP address (no port; IPv4-mapped IPv6 is
///   normalized to IPv4). Note on NAT / `cs-relay` (`SEC-02`): IP-derived `VALVE_0:*` IDs are
///   shared by clients behind the same NAT gateway or relay egress IP, so server admins should
///   avoid relying on IP-derived IDs alone for privileged admin roles on NAT/relayed setups.
/// * browser / WebTransport peers: when a real remote `IpAddr` is known (see
///   [`derive_auth_id_with_ip`]), the ID is derived from that normalized remote IP so `banid`
///   holds across reconnects (`SEC-01`); otherwise it falls back to the connection's `userid`.
pub fn derive_auth_id(from: &PeerAddr, userid: i32, sv_lan: bool) -> String {
    derive_auth_id_with_ip(from, None, userid, sv_lan)
}

/// Like [`derive_auth_id`], using `remote_ip` for `PeerAddr::Web` / `PeerAddr::WebTransport`
/// peers when the transport layer recorded the client's socket IP (`SEC-01`).
pub fn derive_auth_id_with_ip(
    from: &PeerAddr,
    remote_ip: Option<IpAddr>,
    userid: i32,
    sv_lan: bool,
) -> String {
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
        PeerAddr::Udp(sa) => account(normalize_ip(sa.ip()).to_string()),
        PeerAddr::Web(_) => match remote_ip {
            Some(ip) => account(normalize_ip(ip).to_string()),
            None => account(format!("web-session:{userid}")),
        },
        PeerAddr::WebTransport(_) => match remote_ip {
            Some(ip) => account(normalize_ip(ip).to_string()),
            None => account(format!("wt-session:{userid}")),
        },
        PeerAddr::Loopback(_) => unreachable!("handled above"),
    }
}

/// The address without its port (`NET_CompareBaseAdr`), with IPv4-mapped IPv6 normalized to IPv4:
/// what challenges, failure counters, rate limiters, and ban lists are keyed by, so changing the
/// source port or using dual-stack `::ffff:` mapping does not give a fresh allowance.
pub fn base_peer(addr: &PeerAddr) -> PeerAddr {
    match addr {
        PeerAddr::Udp(sa) => PeerAddr::Udp(std::net::SocketAddr::new(normalize_ip(sa.ip()), 0)),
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
/// an allow list and a peer NOT on it is blocked. Only in-process `PeerAddr::Loopback` peers are
/// exempt; UDP, WebSocket, and WebTransport peers are filtered uniformly (`SEC-04`).
impl BanList {
    pub fn filter_packet(&mut self, addr: &PeerAddr, filterban: bool, now: f64) -> bool {
        self.filter_packet_with_remote(addr, None, filterban, now)
    }

    pub fn filter_packet_with_remote(
        &mut self,
        addr: &PeerAddr,
        remote_ip: Option<IpAddr>,
        filterban: bool,
        now: f64,
    ) -> bool {
        if matches!(addr, PeerAddr::Loopback(_)) {
            return false;
        }
        let listed = self.is_ip_banned_with_remote(addr, remote_ip, now);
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

    #[test]
    fn sec_01_03_04_06_ipv6_v4mapped_browser_remote_ip_and_negative_minutes() {
        let mut bans = BanList::default();
        // SEC-06: negative / NaN / inf minutes must be rejected, not silently made permanent.
        assert!(bans.add_ip(-1.0, "10.0.0.1", 0.0).is_err());
        assert!(bans.add_ip(f64::NAN, "10.0.0.1", 0.0).is_err());
        assert!(bans.add_ip(f64::INFINITY, "10.0.0.1", 0.0).is_err());
        assert!(bans.add_id(-5.0, "STEAM_0:0:1", 0.0).is_err());
        assert!(bans.add_id(f64::NAN, "STEAM_0:0:1", 0.0).is_err());

        // SEC-03: IPv4-mapped IPv6 matches IPv4 ban, and IPv6 + IPv6 CIDR bans work.
        bans.add_ip(0.0, "198.51.100.7", 0.0).unwrap();
        bans.add_ip(0.0, "2001:db8:abcd::/48", 0.0).unwrap();
        let v4_mapped = PeerAddr::Udp(SocketAddr::new(
            IpAddr::V6("::ffff:198.51.100.7".parse().unwrap()),
            27005,
        ));
        assert!(bans.is_ip_banned(&v4_mapped, 1.0));
        assert!(bans.filter_packet(&v4_mapped, true, 1.0));
        let v6_in = PeerAddr::Udp(SocketAddr::new(
            IpAddr::V6("2001:db8:abcd::42".parse().unwrap()),
            27005,
        ));
        let v6_out = PeerAddr::Udp(SocketAddr::new(
            IpAddr::V6("2001:db8:9999::1".parse().unwrap()),
            27005,
        ));
        assert!(bans.is_ip_banned(&v6_in, 1.0));
        assert!(!bans.is_ip_banned(&v6_out, 1.0));

        // SEC-04: Web / WebTransport peers obey sv_filterban 0 allowlist and remote IP bans.
        let web_peer = PeerAddr::Web(7);
        let wt_peer = PeerAddr::WebTransport(9);
        let banned_ip: IpAddr = "198.51.100.7".parse().unwrap();
        let clean_ip: IpAddr = "203.0.113.9".parse().unwrap();
        assert!(bans.filter_packet_with_remote(&web_peer, Some(banned_ip), true, 1.0));
        assert!(!bans.filter_packet_with_remote(&web_peer, Some(clean_ip), true, 1.0));
        assert!(bans.filter_packet_with_remote(&wt_peer, Some(clean_ip), false, 1.0));
        assert!(!bans.filter_packet_with_remote(&wt_peer, Some(banned_ip), false, 1.0));
        assert!(bans.filter_packet(&web_peer, false, 1.0));
        assert!(!bans.filter_packet(&PeerAddr::Loopback(1), false, 1.0));

        // SEC-01: Web/WT peer with recorded remote IP keeps a stable auth_id across reconnects.
        let id1 = derive_auth_id_with_ip(&PeerAddr::Web(1), Some(clean_ip), 10, false);
        let id2 = derive_auth_id_with_ip(&PeerAddr::Web(99), Some(clean_ip), 42, false);
        assert_eq!(id1, id2);
        let id_udp = derive_auth_id(&PeerAddr::Udp(SocketAddr::new(clean_ip, 27005)), 1, false);
        assert_eq!(id1, id_udp);
    }
}
