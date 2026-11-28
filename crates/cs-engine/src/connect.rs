//! Connectionless packets and connect handling: accepting a connect, choosing its slot,
//! making its name unique, and the reject and connection replies.

use std::collections::BTreeMap;

use cs_proto48::handshake::{encode_s2c_connection, encode_s2c_reject};
use cs_proto48::query::{
    A2S_INFO, A2S_PLAYER, A2S_RULES, PlayerQueryEntry, ServerQueryInfo, cs16_server_query_info,
};
use cs_transport::{PacketTransport, PeerAddr};

use crate::client::Client;
use crate::game::{ClientView, GameDll};
use crate::oob::{ConnectRequest, MAX_NAME_BYTES, OobContext, OobOutcome, handle_oob};
use crate::server::Server;

/// Parses C `Q_atoi` prefix integer for the `*hltv` userinfo key (`swds.dll:0x10205c62..0x10205c82`).
/// Returns `None` when `*hltv` is absent or empty.
pub(crate) fn parse_hltv_client_type(userinfo: &cs_proto48::info::InfoString) -> Option<i32> {
    let val = userinfo.get("*hltv")?;
    if val.is_empty() {
        return None;
    }
    Some(c_atoi(val))
}

/// Whether `userinfo` identifies an HLTV proxy (`*hltv` non-empty and `atoi == 1`, per
/// `swds.dll:0x102085a2..0x102085dc`).
pub(crate) fn is_hltv_proxy_userinfo(userinfo: &cs_proto48::info::InfoString) -> bool {
    parse_hltv_client_type(userinfo) == Some(1)
}

fn c_atoi(s: &str) -> i32 {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let mut sign: i64 = 1;
    if i < bytes.len() {
        if bytes[i] == b'-' {
            sign = -1;
            i += 1;
        } else if bytes[i] == b'+' {
            i += 1;
        }
    }
    let mut acc: i64 = 0;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        acc = acc
            .saturating_mul(10)
            .saturating_add(i64::from(bytes[i] - b'0'));
        i += 1;
    }
    (acc.saturating_mul(sign)).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

impl<G: GameDll> Server<G> {
    /// Fragment bytes the client in `slot` has buffered for reassembly; 0 for a free slot.
    pub fn client_incoming_buffered_bytes(&self, slot: u8) -> usize {
        self.clients
            .get(usize::from(slot))
            .map_or(0, |c| c.chan.incoming_buffered_bytes())
    }

    pub(crate) fn free_slot_index(&self) -> Option<u8> {
        self.clients
            .iter()
            .position(Client::is_free)
            .map(|i| i as u8)
    }

    pub(crate) fn handle_connectionless(
        &mut self,
        net: &mut dyn PacketTransport,
        from: PeerAddr,
        data: &[u8],
    ) {
        // Every datagram is charged to its address.
        if !self.limiter.allow(&from, self.real_time) {
            self.net_stats.oob_denied += 1;
            return;
        }
        if let Some(challenge) = crate::master::MasterRegistration::parse_challenge_reply(data)
            && self.masters.is_registered(&from)
        {
            if self.cvars.get_f32("sv_lan") > 0.0 {
                return;
            }
            let sv_pw = self.cvars.get_str("sv_password").trim();
            let password = !sv_pw.is_empty() && !sv_pw.eq_ignore_ascii_case("none");
            let visible_max = self.cvars.get_i32("sv_visiblemaxplayers");
            let max_players = if visible_max >= 0 {
                visible_max.min(255) as u8
            } else {
                self.cfg.max_clients
            };
            let region = self
                .cvars
                .get("sv_region")
                .and_then(|c| c.value.trim().parse::<i32>().ok())
                .map_or(255u8, |r| {
                    if (0..=255).contains(&r) {
                        r as u8
                    } else {
                        255u8
                    }
                });
            let snap = crate::master::HeartbeatSnapshot {
                players: self.client_count().min(255) as u8,
                max_players,
                bots: self.fake_client_count().min(255) as u8,
                gamedir: self.cfg.game_dir.clone(),
                map: self.map.name.clone(),
                password,
                lan: false,
                region,
                build: self.cfg.build.max(0) as u32,
            };
            let pkt = crate::master::MasterRegistration::encode_heartbeat_update(challenge, &snap);
            self.net_stats.send(net, from, &pkt);
            return;
        }
        if let Some(dgram) = crate::rcon::parse_rcon_datagram(data) {
            let policy = crate::rcon::RconPolicy {
                max_failures: self.cvars.get_i32("sv_rcon_maxfailures").max(1) as u32,
                min_failures: self.cvars.get_i32("sv_rcon_minfailures").max(1) as u32,
                min_failure_time: f64::from(self.cvars.get_f32("sv_rcon_minfailuretime")),
                ban_penalty_mins: f64::from(self.cvars.get_f32("sv_rcon_banpenalty")),
            }
            .clamped();
            let pw = self.cvars.get_str("rcon_password").to_string();
            let was_rcon_banned = self.rcon.is_ip_banned(&from, self.real_time);
            match self.rcon.evaluate(from, self.real_time, dgram, &pw, policy) {
                crate::rcon::RconDecision::Reply(pkts) => {
                    for pkt in pkts {
                        // SEC-11: charge unauthenticated RCON replies to the global OOB budget.
                        if !self.oob_budget.try_take() {
                            self.net_stats.oob_denied += 1;
                            break;
                        }
                        self.net_stats.send(net, from, &pkt);
                    }
                    // Retail `swds.dll:0x10204270..0x10204384` (`SV_AddFailedRcon`): once an IP
                    // exceeds the RCON failure limit, add it to the IP filter table so
                    // `SV_FilterPacket` drops all subsequent packets from that base IP.
                    if !was_rcon_banned && self.rcon.is_ip_banned(&from, self.real_time) {
                        let ip_key = if let Some(ip) = self.peer_ip(&from) {
                            ip.to_string()
                        } else {
                            match crate::bans::base_peer(&from) {
                                PeerAddr::Udp(sa) => sa.ip().to_string(),
                                other => other.to_string(),
                            }
                        };
                        let _ = self
                            .bans
                            .add_ip(policy.ban_penalty_mins, &ip_key, self.real_time);
                    }
                }
                crate::rcon::RconDecision::Execute(cmd) => {
                    self.logger
                        .log(self.real_time, &format!("Rcon: \"{cmd}\" from \"{from}\""));
                    let reply_text = match self.console_command(&cmd) {
                        crate::console::ConsoleOutcome::Output(text) => text,
                        crate::console::ConsoleOutcome::ChangeLevel(map) => {
                            self.outbox.change_level = Some(map.clone());
                            format!("changing level to {map}\n")
                        }
                        crate::console::ConsoleOutcome::Quit => {
                            self.shutdown(net, "Server shutting down");
                            "Server shutting down\n".to_string()
                        }
                    };
                    for pkt in crate::rcon::encode_rcon_reply(&reply_text) {
                        self.net_stats.send(net, from, &pkt);
                    }
                }
            }
            return;
        }
        // The player list and query info are only built for the queries that send them.
        let tail = data.get(4..).unwrap_or(&[]);
        let is_legacy_rules = tail.starts_with(b"rules")
            && matches!(tail.get(5), None | Some(0 | b'\n' | b'\r' | b' '));
        let is_legacy_query = is_legacy_rules
            || (tail.starts_with(b"info")
                && matches!(tail.get(4), None | Some(0 | b'\n' | b'\r' | b' ')))
            || (tail.starts_with(b"infostring")
                && matches!(tail.get(10), None | Some(0 | b'\n' | b'\r' | b' ')))
            || (tail.starts_with(b"details")
                && matches!(tail.get(7), None | Some(0 | b'\n' | b'\r' | b' ')))
            || (tail.starts_with(b"players")
                && matches!(tail.get(7), None | Some(0 | b'\n' | b'\r' | b' ')));
        let is_query =
            matches!(data.get(4), Some(&(A2S_INFO | A2S_PLAYER | A2S_RULES))) || is_legacy_query;
        if is_query {
            let max_q_sec = self
                .cvars
                .get("max_queries_sec")
                .map_or(3.0, |c| f64::from(c.as_f32()));
            let max_q_global = self
                .cvars
                .get("max_queries_sec_global")
                .map_or(30.0, |c| f64::from(c.as_f32()));
            let max_q_win = self
                .cvars
                .get("max_queries_window")
                .map_or(60.0, |c| f64::from(c.as_f32()));
            if !self
                .query_limiter
                .allow(&from, self.real_time, max_q_sec, max_q_global, max_q_win)
            {
                self.net_stats.oob_denied += 1;
                return;
            }
        }
        let (players, query) = if is_query {
            self.query_answers()
        } else {
            (Vec::new(), cs16_server_query_info("", "", 0, 0, 0))
        };
        let rules_owned: Vec<(String, String)> =
            if data.get(4) == Some(&A2S_RULES) || is_legacy_rules {
                let mut rules: BTreeMap<String, String> = self
                    .cvars
                    .vars()
                    .values()
                    .filter(|c| c.flags.contains(cs_cvar::CVarFlags::SERVER))
                    .map(|c| (c.name.to_ascii_lowercase(), c.public_rules_value()))
                    .collect();
                for (k, v) in &self.serverinfo {
                    let lower = k.to_ascii_lowercase();
                    if let Some(c) = self.cvars.get(&lower) {
                        if c.flags.contains(cs_cvar::CVarFlags::PROTECTED) {
                            continue;
                        }
                        rules
                            .entry(c.name.to_ascii_lowercase())
                            .or_insert_with(|| c.public_rules_value());
                    } else {
                        rules.entry(lower).or_insert_with(|| v.clone());
                    }
                }
                rules.into_iter().collect()
            } else {
                Vec::new()
            };
        let rule_refs: Vec<(&str, &str)> = rules_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let ctx = OobContext {
            challenges: &self.challenges,
            query: &query,
            players: &players,
            rules: &rule_refs,
            is_full: self.free_slot_index().is_none() && self.slot_of(&from).is_none(),
            sv_contact: self.cvars.get_str("sv_contact"),
            allow_legacy_queries: self.cvars.get_bool("sv_allow_legacy_queries"),
        };
        let (outcome, challenged) = handle_oob(data, &from, self.real_time, &ctx);
        let reply = match outcome {
            // A reply to a datagram without a challenge issued to its sender is also charged to
            // the global budget; datagrams that get no reply cost nothing from it.
            OobOutcome::Reply(reply) => {
                if !challenged && !self.oob_budget.try_take() {
                    self.net_stats.oob_denied += 1;
                    return;
                }
                reply
            }
            OobOutcome::Connect(request) => self.connect(from, request),
            OobOutcome::Ignore => return,
        };
        self.net_stats.send(net, from, &reply);
    }

    /// The player list and server info that A2S queries are answered with.
    fn query_answers(&self) -> (Vec<PlayerQueryEntry>, ServerQueryInfo) {
        let players: Vec<PlayerQueryEntry> = self
            .clients
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.is_free())
            .map(|(slot, c)| PlayerQueryEntry {
                index: slot as u8,
                name: self.views[slot]
                    .userinfo
                    .get("name")
                    .unwrap_or_default()
                    .to_string(),
                score: 0,
                duration_secs: (self.real_time - c.connected_at) as f32,
            })
            .collect();
        let visible_max = self.cvars.get_i32("sv_visiblemaxplayers");
        let max_players = if visible_max > 0 {
            visible_max.min(255) as usize
        } else {
            usize::from(self.cfg.max_clients)
        };
        let mut query = cs16_server_query_info(
            &self.hostname(),
            &self.map.name,
            players.len(),
            max_players,
            self.fake_client_count(),
        );
        let sv_pw = self.cvars.get_str("sv_password").trim();
        query.password_protected = !sv_pw.is_empty() && !sv_pw.eq_ignore_ascii_case("none");
        (players, query)
    }

    /// Accepts a checked connect request and returns the reply for it.
    fn connect(&mut self, from: PeerAddr, request: ConnectRequest) -> Vec<u8> {
        let remote_ip = self.peer_ip(&from);
        if self
            .bans
            .is_ip_banned_with_remote(&from, remote_ip, self.real_time)
            || self.rcon.is_ip_banned(&from, self.real_time)
        {
            return encode_s2c_reject("You have been banned from this server.\n");
        }
        let sv_pw = self.cvars.get_str("sv_password").trim().to_string();
        // Retail `SV_CheckPassword` exempts loopback and answers `8BADPASSWORD`.
        if !sv_pw.is_empty()
            && !sv_pw.eq_ignore_ascii_case("none")
            && !from.is_loopback()
            && request.userinfo.get("password").unwrap_or("") != sv_pw
        {
            return cs_proto48::handshake::encode_s2c_badpassword();
        }
        // The id comes from the address the server observed, never from anything the client
        // sent (see `derive_auth_id_with_ip`). It is derived and ban-checked for EVERY connect,
        // an HLTV proxy (`*hltv`) included: no userinfo key can pick a different id or skip a ban
        // (the IP and `sv_filterban` checks above and in `handle_datagram` apply as well).
        let auth_id = crate::bans::derive_auth_id_with_ip(
            &from,
            remote_ip,
            self.next_userid,
            self.cvars.get_bool("sv_lan"),
        );
        if self.bans.is_id_banned(&auth_id, self.real_time) {
            return encode_s2c_reject("STEAM UserID is banned.\n");
        }
        if let Some(hltv_type) = parse_hltv_client_type(&request.userinfo) {
            match hltv_type {
                // `swds.dll:0x10205c85`: `*hltv\0` (TYPE_CLIENT / normal player) is allowed.
                0 => {}
                // `swds.dll:0x10205c8a`: `*hltv\1` (TYPE_PROXY) is gated by `sv_proxies`.
                1 => {
                    let max_proxies = self.cvars.get_f32("sv_proxies");
                    let active_proxies = self
                        .clients
                        .iter()
                        .enumerate()
                        .filter(|(idx, c)| {
                            !c.is_free()
                                && c.addr != Some(from)
                                && is_hltv_proxy_userinfo(&self.views[*idx].userinfo)
                        })
                        .count();
                    if (active_proxies as f32) >= max_proxies {
                        return encode_s2c_reject("Proxy slots are full.\n");
                    }
                }
                // `swds.dll:0x10205c8f..0x10205c9c`: `*hltv\3` (HLTV spectator client) is redirected.
                3 => {
                    return encode_s2c_reject("Please connect to HLTV master proxy.\n");
                }
                // `swds.dll:0x10205d0b..0x10205d14`: any other `*hltv` value is rejected.
                _ => {
                    return encode_s2c_reject("Unknown HLTV client type.\n");
                }
            }
        }
        let slot = match self.slot_of(&from) {
            Some(slot) => {
                self.free_slot(slot);
                slot
            }
            // `handle_oob` already rejected a full server.
            None => {
                // Retail `swds.dll:FUN_10205640`, `FUN_10206040`: reject `> 5` simultaneous
                // pending connections from the same IP.
                let pending_same_ip = self
                    .clients
                    .iter()
                    .filter(|c| {
                        !c.is_free()
                            && c.state != crate::client::ClientState::Active
                            && c.addr.as_ref().is_some_and(|a| same_ip(a, &from))
                    })
                    .count();
                if pending_same_ip >= 5 {
                    return encode_s2c_reject("Invalid connection.\n");
                }
                match self.free_slot_index() {
                    Some(slot) => slot,
                    None => return encode_s2c_reject("Server is full.\n"),
                }
            }
        };
        let index = usize::from(slot);
        let mut userinfo = request.userinfo;
        // Identity keys are written by the server alone: whatever the client put in the connect
        // string is dropped and `*sid` is set from the derived id.
        for key in ["*sid", "steamid", "ip"] {
            userinfo.remove(key);
        }
        userinfo.set("*sid", auth_id.clone());
        userinfo.set("name", self.unique_name(&request.name, None));
        // Nobody is told yet: `sendinfo` is set by `SV_WriteSpawn` (`stage_spawn`), not at connect.
        self.views[index] = ClientView {
            userinfo,
            in_use: true,
            auth_id: auth_id.clone(),
            addr: Some(from),
            userid: self.next_userid,
            ..ClientView::default()
        };
        self.clients[index] = Client::connected(from, self.next_userid, self.real_time);
        self.clients[index].auth_id = auth_id;
        if let Some(entry) = self.last_userinfo_hash.get_mut(index) {
            entry.0.clear();
            entry.1 = -100.0;
        }
        self.logger.log(
            self.real_time,
            &format!(
                "\"{}<{}>\" connected, address \"{}\"",
                self.views[index].userinfo.get("name").unwrap_or(""),
                self.next_userid,
                from
            ),
        );

        let result = self.call_game(|game, eng| game.client_connect(eng, slot));
        // A kick of the connecting client is answered with the reject, not `svc_disconnect`.
        let kick_at = self
            .outbox
            .kicks
            .iter()
            .position(|(kicked, _)| *kicked == slot);
        let kick_reason = kick_at.map(|at| self.outbox.kicks.remove(at).1);
        self.drain_outbox();
        // Refused, kicked, or dropped by the reliable backlog cap during `client_connect`: no
        // userid is used up.
        if let Err(reason) = result {
            self.free_slot(slot);
            return encode_s2c_reject(&reason);
        }
        if let Some(reason) = kick_reason {
            self.free_slot(slot);
            return encode_s2c_reject(&reason);
        }
        if self.clients[index].is_free() {
            return encode_s2c_reject("Reliable channel overflowed\n");
        }
        let userid = self.next_userid;
        self.next_userid += 1;
        // Farewells built from the address's previous netchan would reach the new one.
        self.farewells.retain(|(addr, _)| *addr != from);
        encode_s2c_connection(userid, &from.to_string(), false, self.cfg.build)
    }

    #[cfg(test)]
    pub(crate) fn handle_oob_connect_for_test(&mut self, from: PeerAddr, data: &[u8]) -> Vec<u8> {
        let ctx = OobContext {
            challenges: &self.challenges,
            query: &cs16_server_query_info("", "", 0, 0, 0),
            players: &[],
            rules: &[],
            is_full: self.free_slot_index().is_none() && self.slot_of(&from).is_none(),
            sv_contact: self.cvars.get_str("sv_contact"),
            allow_legacy_queries: self.cvars.get_bool("sv_allow_legacy_queries"),
        };
        match handle_oob(data, &from, self.real_time, &ctx).0 {
            OobOutcome::Connect(req) => self.connect(from, req),
            OobOutcome::Reply(rep) => rep,
            OobOutcome::Ignore => Vec::new(),
        }
    }

    /// `name`, or `(1)name`, `(2)name`… when a connected client other than `except` already
    /// uses it; a prefixed name is cut on a character boundary to stay within
    /// [`MAX_NAME_BYTES`].
    pub(crate) fn unique_name(&self, name: &str, except: Option<u8>) -> String {
        unique_name_among(&self.views, name, except)
    }
}

fn same_ip(a: &PeerAddr, b: &PeerAddr) -> bool {
    match (a, b) {
        (PeerAddr::Udp(sa), PeerAddr::Udp(sb)) => {
            crate::bans::normalize_ip(sa.ip()) == crate::bans::normalize_ip(sb.ip())
        }
        _ => a == b,
    }
}

/// Strips any leading duplicate numeric prefixes `(<digits>)` (`swds.dll` `0x10205bc5..0x10205bde`
/// and `0x10208405..0x1020841e`) so duplicate renaming yields `(2)Player` instead of `(1)(1)Player`.
fn strip_duplicate_prefix(mut name: &str) -> &str {
    loop {
        let Some(rest) = name.strip_prefix('(') else {
            return name;
        };
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 && rest.as_bytes().get(digits) == Some(&b')') {
            name = &rest[digits + 1..];
        } else {
            return name;
        }
    }
}

/// [`Server::unique_name`] over the slots the game sees; `create_fake_client` names a bot with it.
pub(crate) fn unique_name_among(views: &[ClientView], name: &str, except: Option<u8>) -> String {
    let taken = |candidate: &str| {
        views.iter().enumerate().any(|(slot, v)| {
            Some(slot as u8) != except
                && v.in_use
                && v.userinfo
                    .get("name")
                    .is_some_and(|n| n.eq_ignore_ascii_case(candidate))
        })
    };
    let mut candidate = name.to_string();
    if !taken(&candidate) {
        return candidate;
    }
    let base = strip_duplicate_prefix(name);
    let mut n = 1usize;
    while taken(&candidate) {
        let prefix = format!("({n})");
        // Retail `swds.dll` (`0x10205be5`, `0x10208425`): `snprintf(buf, 32, "(%d)%-0.*s", n, 28, base)`.
        let max_base = MAX_NAME_BYTES.saturating_sub(prefix.len()).min(28);
        let mut end = base.len().min(max_base);
        while !base.is_char_boundary(end) {
            end -= 1;
        }
        candidate = format!("{prefix}{}", &base[..end]);
        n += 1;
    }
    candidate
}
