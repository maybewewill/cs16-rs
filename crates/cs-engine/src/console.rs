//! The server console: the commands an operator types at the dedicated server (or an RCON-like
//! transport later) and what they do. [`Server::console_command`] is the single entry point; it
//! never panics, whatever the line holds.
//!
//! Dispatch order for the first token (matched case-insensitively, an assumption about HLDS):
//! 1. the engine commands `status`, `kick`, `say`, `changelevel`, `map`, `quit`, `exit`;
//! 2. a registered cvar of that name (shows or sets it);
//! 3. [`GameDll::server_command`];
//! 4. otherwise `Unknown command "<name>"`.
//!
//! Text that clients control (their names) or that the operator typed is echoed with every
//! control character (U+0000 to U+001F and U+007F) replaced by `?`, so a client name cannot
//! inject terminal escape sequences into the operator's console.

use cs_proto48::handshake::tokenize_goldsrc_line;

use crate::client::ClientState;
use crate::game::GameDll;
use crate::server::Server;

/// Longest console line processed, in bytes; the rest of a longer line is ignored.
pub const MAX_CONSOLE_LINE: usize = 1024;
/// Longest map name `changelevel` and `map` accept, in characters.
const MAX_MAP_NAME: usize = 64;
/// Reason a client is told when `kick` is given none (`swds.dll` `Host_Kick_f` `0x1020333f`).
const DEFAULT_KICK_REASON: &str = "Kicked";
/// Built-in server console commands listed by `cmdlist`.
const SERVER_CONSOLE_COMMANDS: &[&str] = &[
    "addip",
    "banid",
    "changelevel",
    "changelevel2",
    "cmdlist",
    "cvarlist",
    "dropclient",
    "echo",
    "exec",
    "exit",
    "fullinfo",
    "hpkextract",
    "hpklist",
    "hpkremove",
    "hpkval",
    "kick",
    "listid",
    "listip",
    "localinfo",
    "log",
    "logaddress",
    "logaddress_add",
    "logaddress_del",
    "logaddress_delall",
    "map",
    "maps",
    "pause",
    "ping",
    "quit",
    "removeid",
    "removeip",
    "resetrcon",
    "restart",
    "say",
    "serverinfo",
    "setmaster",
    "setpause",
    "showinfo",
    "stat",
    "stats",
    "status",
    "tell",
    "unpause",
    "user",
    "users",
    "version",
    "writeid",
    "writeip",
];

/// What a console command asks of its caller.
#[derive(Debug, PartialEq)]
pub enum ConsoleOutcome {
    /// Text to print on the console, possibly empty; errors are reported this way too.
    Output(String),
    /// Switch to the named map. The name is validated (`[A-Za-z0-9_-]`, 1 to 64 characters)
    /// but the engine does not check that the map exists; the caller loads it and then calls
    /// [`Server::change_map`].
    ChangeLevel(String),
    /// Shut the server down.
    Quit,
}

/// Replaces control characters (U+0000 to U+001F, U+007F) with `?`.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c < ' ' || c == '\u{7F}' { '?' } else { c })
        .collect()
}

/// Like [`clean`] but keeps newlines, for text that is meant to span lines.
fn clean_multiline(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c != '\n' && (c < ' ' || c == '\u{7F}') {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// `line` up to its first NUL and at most [`MAX_CONSOLE_LINE`] bytes, cut on a character
/// boundary.
fn clip_line(line: &str) -> &str {
    let line = line.split('\0').next().unwrap_or("");
    let mut end = line.len().min(MAX_CONSOLE_LINE);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

fn output(text: impl Into<String>) -> ConsoleOutcome {
    ConsoleOutcome::Output(text.into())
}

/// Whether `name` is a map name `changelevel`, `map` and [`EngineApi::change_level`] accept:
/// 1 to 64 characters, each a letter, digit, `_` or `-`.
///
/// [`EngineApi::change_level`]: crate::EngineApi::change_level
pub fn valid_map_name(name: &str) -> bool {
    (1..=MAX_MAP_NAME).contains(&name.chars().count())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Splits a GoldSrc console buffer into individual commands (`Cbuf_Execute`):
/// - `;`, `\n`, and `\r` outside `"..."` quotes separate commands;
/// - `//` outside `"..."` quotes comments out the remainder of the current line;
/// - `;` and `//` inside `"..."` quotes are kept verbatim as part of the argument.
pub(crate) fn split_console_commands(line: &str) -> Vec<String> {
    let bytes = line.as_bytes();
    let mut cmds = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut in_quotes = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' {
            in_quotes = !in_quotes;
            i += 1;
            continue;
        }
        if !in_quotes {
            if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    cmds.push(seg.to_string());
                }
                // Skip to the next newline (or end of input).
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
                while i < bytes.len() && (bytes[i] == b'\n' || bytes[i] == b'\r') {
                    i += 1;
                }
                start = i;
                continue;
            }
            if matches!(b, b';' | b'\n' | b'\r') {
                let seg = line[start..i].trim();
                if !seg.is_empty() {
                    cmds.push(seg.to_string());
                }
                i += 1;
                start = i;
                continue;
            }
        }
        i += 1;
    }
    if start < line.len() {
        let seg = line[start..].trim();
        if !seg.is_empty() {
            cmds.push(seg.to_string());
        }
    }
    cmds
}

/// Validates and normalizes `bannedcfgfile` / `listipcfgfile` (`swds.dll` `SV_WriteID_f`
/// `0x1020e643..0x1020e71c`): forbids path traversal, defaults extension to `.cfg`, and
/// refuses non-`.cfg` extensions.
fn resolve_ban_cfg_filename(raw: &str, fallback: &str) -> Result<String, String> {
    let mut name = raw.trim().to_string();
    if name.is_empty() {
        name = fallback.to_string();
    }
    if name.starts_with('/') || name.contains(':') || name.contains("..") || name.contains('\\') {
        return Err(format!("Couldn't open {name}\n"));
    }
    if !name.contains('.') {
        name.push_str(".cfg");
    }
    let has_cfg_ext = name
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("cfg"));
    if !has_cfg_ext {
        return Err(format!(
            "Couldn't open {name} (wrong file extension, must be .cfg).\n"
        ));
    }
    Ok(name)
}

fn console_changelevel(args: &[String]) -> ConsoleOutcome {
    match args {
        [map] if valid_map_name(map) => ConsoleOutcome::ChangeLevel(map.clone()),
        [_] => output("Invalid map name: use 1 to 64 letters, digits, '_' or '-'\n"),
        _ => output("Usage: changelevel <map>\n"),
    }
}

impl<G: GameDll> Server<G> {
    /// Runs one console line and says what to do next.
    ///
    /// The line is cut at its first NUL byte and to [`MAX_CONSOLE_LINE`] bytes, then tokenized
    /// like a GoldSrc command line (quotes group). An empty or blank line gives `Output("")`.
    /// Invalid input (missing or extra arguments, unknown targets, bad map names) never changes
    /// anything and gives an `Output` that says why. See the module documentation for the
    /// dispatch order and the character cleaning of echoed text.
    ///
    /// Commands:
    /// - `status`: lines `hostname: <the hostname cvar>` (the one source of the name, as in the
    ///   original: [`Server::hostname`], which `--hostname` and a console `hostname X` both
    ///   set; the same text is in `svc_serverinfo`, the A2S info reply and the game's MOTD
    ///   title) and `map: <name>`, then one line per connected client, columns separated by
    ///   one space: `<slot> <userid> "<name>" <state> <ping>ms <address>`. The slot is 1-based as in
    ///   HLDS, the state `connecting` (signing on) or `active`.
    /// - `kick <#userid | slot | name> [reason]`: `#N` is a userid, a bare number a `status`
    ///   slot, anything else a name that must match exactly one client, ignoring case. The
    ///   reason (the other arguments joined by spaces, default `Kicked by server`) reaches the
    ///   client.
    /// - `say <text>`: prints `Console: <text>` to every client.
    /// - `changelevel <map>` and `map <map>`: [`ConsoleOutcome::ChangeLevel`].
    /// - `quit`, `exit`: [`ConsoleOutcome::Quit`].
    /// - `<cvar>` shows a cvar, `<cvar> <value>` sets it (further arguments are ignored).
    ///   The registry has no read-only flag, so every registered cvar can be set. Setting an
    ///   movement cvar changes what clients that sign on later are sent in `svc_newmovevars`;
    ///   clients already in the game are sent it again with their next command
    ///   (`SV_RunCmd` checks per command, as ReHLDS does).
    pub fn console_command(&mut self, line: &str) -> ConsoleOutcome {
        let clipped = clip_line(line);
        let parts = split_console_commands(clipped);
        if parts.is_empty() {
            return output("");
        }
        let mut combined = String::new();
        for part in parts {
            match self.console_command_single(&part) {
                ConsoleOutcome::Output(text) => combined.push_str(&text),
                outcome @ (ConsoleOutcome::ChangeLevel(_) | ConsoleOutcome::Quit) => {
                    return outcome;
                }
            }
        }
        output(combined)
    }

    fn console_command_single(&mut self, line: &str) -> ConsoleOutcome {
        let argv = tokenize_goldsrc_line(line);
        let Some(name) = argv.first() else {
            return output("");
        };
        if name.is_empty() {
            return output("");
        }
        match name.to_ascii_lowercase().as_str() {
            "status" => {
                if argv.get(1).is_some_and(|a| a.eq_ignore_ascii_case("full")) {
                    return self.console_status_full();
                }
                return self.console_status();
            }
            "users" => return self.console_users(),
            "kick" => return self.console_kick(&argv[1..]),
            "banid" => return self.console_banid(&argv[1..]),
            "removeid" => return self.console_removeid(&argv[1..]),
            "listid" => return output(self.bans.list_id(self.real_time)),
            "writeid" => return self.console_writeid(),
            "addip" => return self.console_addip(&argv[1..]),
            "removeip" => return self.console_removeip(&argv[1..]),
            "listip" => return output(self.bans.list_ip(self.real_time)),
            "writeip" => return self.console_writeip(),
            "log" => return self.console_log(&argv[1..]),
            "logaddress" => return self.console_logaddress(&argv[1..], false),
            "logaddress_add" => return self.console_logaddress(&argv[1..], true),
            "logaddress_del" => return self.console_logaddress_del(&argv[1..]),
            "logaddress_delall" => {
                self.logger.clear_addresses();
                return output("Cleared all log addresses\n");
            }
            "pause" => return self.console_pause(),
            "setpause" => return self.console_set_pause(true),
            "unpause" => return self.console_set_pause(false),
            "resetrcon" => {
                self.rcon.reset();
                return output("RCON failure counters and IP bans reset.\n");
            }
            "version" => return self.console_version(),
            "maps" => return self.console_maps(&argv[1..]),
            "ping" => return self.console_ping(),
            "stats" | "stat" => return self.console_stats(),
            "user" => return self.console_user(&argv[1..]),
            "serverinfo" => return self.console_serverinfo(&argv[1..]),
            "localinfo" => return self.console_localinfo(&argv[1..]),
            "showinfo" => return self.console_showinfo(&argv[1..]),
            "fullinfo" => return output("fullinfo requires an active client connection\n"),
            "dropclient" => return self.console_dropclient(&argv[1..]),
            "tell" => return self.console_tell(&argv[1..]),
            "setmaster" => return self.console_setmaster(&argv[1..]),
            "say" => return self.console_say(&argv[1..]),
            "echo" => return self.console_echo(&argv[1..]),
            "cvarlist" => return self.console_cvarlist(&argv[1..]),
            "cmdlist" => return self.console_cmdlist(&argv[1..]),
            "restart" => return self.console_restart(),
            "hpklist" => return self.console_hpklist(&argv[1..]),
            "hpkextract" => return self.console_hpkextract(&argv[1..]),
            "hpkremove" => return self.console_hpkremove(&argv[1..]),
            "hpkval" => return self.console_hpkval(&argv[1..]),
            "changelevel" | "changelevel2" | "map" => return console_changelevel(&argv[1..]),
            "exec" => return self.console_exec(&argv[1..]),
            "quit" | "exit" => return ConsoleOutcome::Quit,
            _ => {}
        }
        if let Some(cvar) = self.cvars.get(name) {
            let cvar_name = cvar.name.clone();
            return match argv.get(1) {
                None => output(format!(
                    "\"{}\" is \"{}\"\n",
                    clean(&cvar_name),
                    clean(&cvar.value)
                )),
                Some(value) => {
                    self.cvars.set(&cvar_name, value.clone());
                    if cvar_name.eq_ignore_ascii_case("mp_logfile") {
                        self.logger
                            .set_file_enabled(self.cvars.get_f32("mp_logfile") != 0.0);
                    }
                    output("")
                }
            };
        }
        if let Some(text) = self.with_game(|game, eng| game.server_command(eng, &argv)) {
            return output(clean_multiline(&text));
        }
        output(format!("Unknown command \"{}\"\n", clean(name)))
    }

    fn console_status(&self) -> ConsoleOutcome {
        let mut text = format!(
            "hostname: {}\nmap: {}\n",
            clean(&self.hostname()),
            clean(&self.map.name)
        );
        for (index, client) in self.clients.iter().enumerate() {
            if client.is_free() {
                continue;
            }
            let state = match client.state {
                ClientState::Active => "active",
                _ => "connecting",
            };
            let name = self.views[index].userinfo.get("name").unwrap_or("");
            if client.fake {
                // `Host_Status_f` (ReHLDS `host_cmd.cpp` 625-635, read 2026-11-23) prints `BOT`
                // where a client's unique id is and still prints the ping (0, `SV_CalcPing`);
                // here the address column, which a bot has none of, reads `BOT`.
                text.push_str(&format!(
                    "{} {} \"{}\" {} 0ms BOT\n",
                    index + 1,
                    client.userid,
                    clean(name),
                    state,
                ));
                continue;
            }
            let addr = client.addr.map_or_else(String::new, |a| a.to_string());
            text.push_str(&format!(
                "{} {} \"{}\" {} {}ms {}\n",
                index + 1,
                client.userid,
                clean(name),
                state,
                client.pings.ping_ms(),
                clean(&addr),
            ));
        }
        output(text)
    }

    /// Slot of the connected client a `kick` target names, or the error text.
    fn find_kick_target(&self, target: &str) -> Result<u8, String> {
        let connected = |index: usize| self.clients.get(index).is_some_and(|c| !c.is_free());
        let not_found = || {
            Err(format!(
                "Can't find a client matching \"{}\"\n",
                clean(target)
            ))
        };
        if let Some(id) = target.strip_prefix('#') {
            let Ok(userid) = id.parse::<i32>() else {
                return not_found();
            };
            return match self
                .clients
                .iter()
                .position(|c| !c.is_free() && c.userid == userid)
            {
                Some(index) => Ok(index as u8),
                None => not_found(),
            };
        }
        if !target.is_empty() && target.bytes().all(|b| b.is_ascii_digit()) {
            return match target.parse::<usize>() {
                Ok(n) if n >= 1 && connected(n - 1) => Ok((n - 1) as u8),
                _ => not_found(),
            };
        }
        let mut found = None;
        for index in (0..self.clients.len()).filter(|&i| connected(i)) {
            let name = self.views[index].userinfo.get("name").unwrap_or("");
            if name.eq_ignore_ascii_case(target) {
                if found.is_some() {
                    return Err(format!(
                        "More than one client matches \"{}\"; use #userid or the slot number\n",
                        clean(target)
                    ));
                }
                found = Some(index as u8);
            }
        }
        match found {
            Some(slot) => Ok(slot),
            None => not_found(),
        }
    }

    fn console_kick(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(target) = args.first() else {
            return output("Usage: kick <#userid | slot | name> [reason]\n");
        };
        let slot = match self.find_kick_target(target) {
            Ok(slot) => slot,
            Err(text) => return output(text),
        };
        let index = usize::from(slot);
        let name = clean(self.views[index].userinfo.get("name").unwrap_or(""));
        let userid = self.clients[index].userid;
        let auth_id = self.clients[index].auth_id.clone();
        // Retail `swds.dll` `Host_Kick_f` (`0x10203219..0x10203344`):
        // - prints `"Kicked by Console: <reason>\n"` or `"Kicked by Console\n"` to the target's
        //   reliable stream (`SV_ClientPrintf` `0x101d1d80`) BEFORE `SV_DropClient`;
        // - logs `Kick: "<name><userid><auth_id><>" was kicked by "Console" ...`;
        // - disconnects with `"Kicked :<reason>"` (`0x102be42c`) or `"Kicked"` (`0x102be474`).
        let (print_line, wire_reason) = if args.len() > 1 {
            let msg = clean(&args[1..].join(" "));
            self.logger.log(
                self.real_time,
                &format!(
                    "Kick: \"{name}<{userid}><{auth_id}><>\" was kicked by \"Console\" (message \"{msg}\")"
                ),
            );
            (
                format!("Kicked by Console: {msg}\n"),
                format!("Kicked :{msg}"),
            )
        } else {
            self.logger.log(
                self.real_time,
                &format!("Kick: \"{name}<{userid}><{auth_id}><>\" was kicked by \"Console\""),
            );
            (
                "Kicked by Console\n".to_string(),
                DEFAULT_KICK_REASON.to_string(),
            )
        };
        if !self.clients[index].fake {
            let mut w = cs_proto48::bitbuf::MsgWriter::new();
            cs_proto48::messages::write_svc_print(&mut w, &print_line);
            self.clients[index].chan.write_reliable(w.as_slice());
        }
        self.kick(slot, &wire_reason);
        output(format!(
            "Kicked \"{name}\" (userid {userid}): {wire_reason}\n"
        ))
    }

    fn console_say(&mut self, args: &[String]) -> ConsoleOutcome {
        if args.is_empty() {
            return output("Usage: say <text>\n");
        }
        let clean_msg = clean(&args.join(" "));
        self.logger.log(
            self.real_time,
            &format!("\"Console<0><Console><Console>\" say \"{clean_msg}\""),
        );
        let text = format!("Console: {clean_msg}\n");
        self.with_game(|_, eng| eng.print_all(&text));
        output("")
    }

    fn console_status_full(&self) -> ConsoleOutcome {
        let active_count = self.clients.iter().filter(|c| !c.is_free()).count();
        let bots = self.fake_client_count();
        let mut text = format!(
            "hostname:  {}\nversion :  48/1.1.2.7/Stdio {} secure\ntcp/ip  :  0.0.0.0:27015\nmap     :  {}\nplayers :  {} active ({} max, {} bots)\n\n#      name userid uniqueid frag time ping loss adr\n",
            clean(&self.hostname()),
            self.cfg.build,
            clean(&self.map.name),
            active_count,
            self.cfg.max_clients,
            bots,
        );
        for (index, client) in self.clients.iter().enumerate() {
            if client.is_free() {
                continue;
            }
            let name = clean(self.views[index].userinfo.get("name").unwrap_or(""));
            let uid = if client.fake {
                "BOT".to_string()
            } else if self.views[index].userinfo.get("*hltv").is_some() {
                // `SV_GetIDString` type 3.
                "HLTV".to_string()
            } else {
                clean(&client.auth_id)
            };
            let adr = if client.fake {
                "BOT".to_string()
            } else {
                client.addr.map_or_else(String::new, |a| a.to_string())
            };
            let elapsed = (self.real_time - client.connected_at).max(0.0) as u64;
            let hh = elapsed / 3600;
            let mm = (elapsed / 60) % 60;
            let ss = elapsed % 60;
            text.push_str(&format!(
                "# {:>2} \"{}\" {} {} 0 {hh:02}:{mm:02}:{ss:02} {} 0 {}\n",
                index + 1,
                name,
                client.userid,
                uid,
                client.pings.ping_ms(),
                clean(&adr),
            ));
        }
        text.push_str(&format!("{active_count} users\n"));
        output(text)
    }

    fn console_users(&self) -> ConsoleOutcome {
        let mut text = String::from("<slot:userid:\"name\">\n");
        let mut count = 0usize;
        for (index, client) in self.clients.iter().enumerate() {
            if client.is_free() {
                continue;
            }
            count += 1;
            let name = clean(self.views[index].userinfo.get("name").unwrap_or(""));
            text.push_str(&format!("{}:{}: \"{}\"\n", index + 1, client.userid, name));
        }
        text.push_str(&format!("{count} users\n"));
        output(text)
    }

    fn console_banid(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(mins_str) = args.first() else {
            return output("Usage: banid <minutes> <#userid | uniqueid> [kick]\n");
        };
        let Ok(mins) = mins_str.parse::<f64>() else {
            return output("Usage: banid <minutes> <#userid | uniqueid> [kick]\n");
        };
        let Some(target) = args.get(1) else {
            return output("Usage: banid <minutes> <#userid | uniqueid> [kick]\n");
        };
        let kick = args.get(2).is_some_and(|a| a.eq_ignore_ascii_case("kick"));
        let mut kick_slot = None;
        let auth_id = if target.starts_with('#') || target.bytes().all(|b| b.is_ascii_digit()) {
            match self.find_kick_target(target) {
                Ok(slot) => {
                    kick_slot = Some(slot);
                    self.clients[usize::from(slot)].auth_id.clone()
                }
                Err(msg) => return output(msg),
            }
        } else {
            target.clone()
        };
        if auth_id.is_empty() {
            return output("Cannot ban empty uniqueid\n");
        }
        if let Err(e) = self.bans.add_id(mins, &auth_id, self.real_time) {
            return output(format!("{e}\n"));
        }
        self.logger.log(
            self.real_time,
            &format!("Banid: \"<{auth_id}>\" banned ({mins} min)"),
        );
        if kick && let Some(slot) = kick_slot {
            self.kick(slot, "Kicked and banned");
        }
        output(format!(
            "banid: \"{}\" banned ({mins} min)\n",
            clean(&auth_id)
        ))
    }

    fn console_removeid(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(id) = args.first() else {
            return output("Usage: removeid <uniqueid>\n");
        };
        if self.bans.remove_id(id) {
            output(format!("removeid: removed \"{}\"\n", clean(id)))
        } else {
            output(format!("removeid: couldn't find \"{}\"\n", clean(id)))
        }
    }

    fn console_addip(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(mins_str) = args.first() else {
            return output("Usage: addip <minutes> <ipaddress>\n");
        };
        let Ok(mins) = mins_str.parse::<f64>() else {
            return output("Usage: addip <minutes> <ipaddress>\n");
        };
        let Some(ip) = args.get(1) else {
            return output("Usage: addip <minutes> <ipaddress>\n");
        };
        match self.bans.add_ip(mins, ip, self.real_time) {
            Ok(()) => output(format!("addip: \"{}\" banned ({mins} min)\n", clean(ip))),
            Err(e) => output(format!("{e}\n")),
        }
    }

    fn console_removeip(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(ip) = args.first() else {
            return output("Usage: removeip <ipaddress>\n");
        };
        if self.bans.remove_ip(ip) {
            output(format!("removeip: removed \"{}\"\n", clean(ip)))
        } else {
            output(format!("removeip: couldn't find \"{}\"\n", clean(ip)))
        }
    }

    fn console_writeid(&mut self) -> ConsoleOutcome {
        let filename =
            match resolve_ban_cfg_filename(self.cvars.get_str("bannedcfgfile"), "banned.cfg") {
                Ok(name) => name,
                Err(err) => return output(err),
            };
        let body = self.bans.write_id_cfg(self.real_time);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = self.customizations.hpk_dir() {
            let full = dir.join(&filename);
            return match std::fs::write(&full, &body) {
                Ok(()) => output(format!("Writing {filename}.\n")),
                Err(_) => output(format!("Couldn't open {filename}\n")),
            };
        }
        output(format!("Writing {filename}.\n{body}"))
    }

    fn console_writeip(&mut self) -> ConsoleOutcome {
        let filename =
            match resolve_ban_cfg_filename(self.cvars.get_str("listipcfgfile"), "listip.cfg") {
                Ok(name) => name,
                Err(err) => return output(err),
            };
        let body = self.bans.write_ip_cfg(self.real_time);
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(dir) = self.customizations.hpk_dir() {
            let full = dir.join(&filename);
            return match std::fs::write(&full, &body) {
                Ok(()) => output(format!("Writing {filename}.\n")),
                Err(_) => output(format!("Couldn't open {filename}\n")),
            };
        }
        output(format!("Writing {filename}.\n{body}"))
    }

    fn console_log(&mut self, args: &[String]) -> ConsoleOutcome {
        match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("on") => {
                let mp_logfile = self.cvars.get_f32("mp_logfile") != 0.0;
                let logsdir = self.cvars.get_str("logsdir").to_string();
                let game_dir = self.cfg.game_dir.clone();
                let build = self.cfg.build;
                self.logger.enabled = true;
                if let Some(rel) = self.logger.open_log_file(
                    self.real_time,
                    &logsdir,
                    &game_dir,
                    build,
                    mp_logfile,
                ) {
                    output(format!("Server logging data to file {rel}\n"))
                } else if !mp_logfile {
                    output("Server logging data to console.\n")
                } else {
                    self.logger.log(self.real_time, "Log file started");
                    output("Server logging enabled.\n")
                }
            }
            Some("off") => {
                if self.logger.enabled {
                    #[cfg(not(target_arch = "wasm32"))]
                    let had_file = self.logger.active_log_file().is_some();
                    #[cfg(target_arch = "wasm32")]
                    let had_file = false;
                    if had_file {
                        self.logger.close_log_file(self.real_time);
                    } else {
                        self.logger.log(self.real_time, "Log file closed");
                    }
                }
                self.logger.enabled = false;
                output("Server logging disabled.\n")
            }
            _ => output(format!(
                "Server logging is currently {}\n",
                if self.logger.enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            )),
        }
    }

    fn parse_log_peer(args: &[String]) -> Option<cs_transport::PeerAddr> {
        let addr_str = match args {
            [ip, port] => format!("{ip}:{port}"),
            [ip_port] => ip_port.clone(),
            _ => return None,
        };
        addr_str
            .parse::<std::net::SocketAddr>()
            .ok()
            .map(cs_transport::PeerAddr::Udp)
    }

    fn console_logaddress(&mut self, args: &[String], append: bool) -> ConsoleOutcome {
        let Some(peer) = Self::parse_log_peer(args) else {
            return output("Usage: logaddress <ip> <port>\n");
        };
        if append {
            let _ = self.logger.add_address(peer);
        } else {
            self.logger.set_single_address(peer);
        }
        output(format!("logaddress: {peer}\n"))
    }

    fn console_logaddress_del(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(peer) = Self::parse_log_peer(args) else {
            return output("Usage: logaddress_del <ip> <port>\n");
        };
        if self.logger.remove_address(&peer) {
            output(format!("Removed logaddress {peer}\n"))
        } else {
            output(format!("logaddress {peer} not found\n"))
        }
    }

    fn console_pause(&mut self) -> ConsoleOutcome {
        self.console_set_pause(!self.paused)
    }

    fn console_set_pause(&mut self, paused: bool) -> ConsoleOutcome {
        if self.cvars.get_f32("pausable") <= 0.0 {
            return output("Cannot pause\n");
        }
        if self.paused == paused {
            return output(if paused {
                "Server is already paused\n"
            } else {
                "Server is not paused\n"
            });
        }
        self.paused = paused;
        let mut w = cs_proto48::bitbuf::MsgWriter::new();
        cs_proto48::messages::write_svc_setpause(&mut w, self.paused);
        let bytes = w.into_bytes();
        for client in &mut self.clients {
            if client.state == ClientState::Active && !client.fake {
                client.chan.write_reliable(&bytes);
            }
        }
        if self.paused {
            output("Server paused\n")
        } else {
            output("Server unpaused\n")
        }
    }

    fn console_version(&self) -> ConsoleOutcome {
        output(format!(
            "Protocol version 48\nExe version 1.1.2.7/Stdio (cstrike)\nExe build: 19:53:27 Aug 30 2023 ({}) [cs16-rs]\n",
            self.cfg.build
        ))
    }

    fn console_maps(&self, args: &[String]) -> ConsoleOutcome {
        let needle = args
            .first()
            .map(|s| s.trim_matches('*').to_ascii_lowercase())
            .unwrap_or_default();
        let mut list: Vec<String> = if self.available_maps.is_empty() {
            vec![self.map.name.clone()]
        } else {
            self.available_maps.clone()
        };
        list.sort();
        list.dedup();
        let mut out = String::from("-------------\n");
        let mut shown = 0usize;
        for m in &list {
            if needle.is_empty() || m.to_ascii_lowercase().contains(&needle) {
                out.push_str(&format!("{m}.bsp\n"));
                shown += 1;
            }
        }
        if shown == 0 {
            out.push_str(&format!("No maps matching \"{}\"\n", clean(&needle)));
        }
        output(out)
    }

    fn console_ping(&self) -> ConsoleOutcome {
        let mut out = String::from("Client ping times:\n");
        let mut count = 0usize;
        for (index, client) in self.clients.iter().enumerate() {
            if client.is_free() {
                continue;
            }
            count += 1;
            let name = clean(self.views[index].userinfo.get("name").unwrap_or(""));
            let ping = if client.fake {
                0
            } else {
                client.pings.ping_ms()
            };
            out.push_str(&format!("{ping:>4} {name}\n"));
        }
        if count == 0 {
            out.push_str("  (no connected clients)\n");
        }
        output(out)
    }

    fn console_stats(&self) -> ConsoleOutcome {
        // `Host_Stats_f` (`swds.dll:0x101cd601`) skips fakeclients/bots (`fakeclient != 0`).
        let active = self
            .clients
            .iter()
            .filter(|c| !c.is_free() && !c.fake)
            .count();
        let users = self.next_userid.saturating_sub(1).max(0);
        let uptime_mins = ((self.real_time / 60.0).max(0.0)) as u64;
        let cpu = self.perf_stats.cpu_percent;
        let in_kb = self.perf_stats.in_kbps;
        let out_kb = self.perf_stats.out_kbps;
        let fps = self.perf_stats.fps;
        output(format!(
            "CPU   In    Out   Uptime  Users   FPS    Players\n{cpu:>5.2} {in_kb:>5.2} {out_kb:>5.2} {uptime_mins:>7} {users:>5} {fps:>7.2} {active:>7}\n"
        ))
    }

    fn console_echo(&self, args: &[String]) -> ConsoleOutcome {
        output(format!("{}\n", clean(&args.join(" "))))
    }

    fn console_restart(&self) -> ConsoleOutcome {
        ConsoleOutcome::ChangeLevel(self.map.name.clone())
    }

    /// `Cvar_List_f` (`swds.dll:0x101bd940..0x101bdbe8`, strings `0x102b3760..0x102b3904`).
    fn console_cvarlist(&self, args: &[String]) -> ConsoleOutcome {
        if args.first().is_some_and(|a| a == "?") {
            return output(
                "CvarList log [Partial] : Logs cvars to file \"cvarlist.txt\" in the gamedir.\n",
            );
        }
        let mut archive_only = false;
        let mut server_only = false;
        let mut log_to_file = false;
        let mut partial: Option<String> = None;
        for arg in args {
            match arg.as_str() {
                "-a" => archive_only = true,
                "-s" => server_only = true,
                a if a.eq_ignore_ascii_case("log") => log_to_file = true,
                a => {
                    if partial.is_none() {
                        partial = Some(a.to_ascii_lowercase());
                    }
                }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        let log_target: Option<(String, std::path::PathBuf)> = if log_to_file {
            let Some(dir) = self.customizations.hpk_dir() else {
                return output("Couldn't open [cvarlist00.txt] for writing!\n");
            };
            let mut chosen = None;
            for i in 0..100u32 {
                let fname = format!("cvarlist{i:02}.txt");
                let path = dir.join(&fname);
                if !path.exists() {
                    chosen = Some((fname, path));
                    break;
                }
            }
            let Some(pair) = chosen else {
                return output(
                    "Can't cvarlist! Too many existing cvarlist output files in the gamedir!\n",
                );
            };
            Some(pair)
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        if log_to_file {
            return output("Couldn't open [cvarlist00.txt] for writing!\n");
        }
        let mut names: Vec<&str> = self.cvars.vars().keys().map(String::as_str).collect();
        names.sort_unstable();
        let mut out = String::from("CVar List\n--------------\n");
        let mut file_lines = String::new();
        let mut count = 0usize;
        for name in names {
            let Some(c) = self.cvars.get(name) else {
                continue;
            };
            if archive_only && !c.flags.contains(cs_cvar::CVarFlags::ARCHIVE) {
                continue;
            }
            if server_only && !c.flags.contains(cs_cvar::CVarFlags::SERVER) {
                continue;
            }
            if let Some(ref p) = partial
                && !c.name.to_ascii_lowercase().starts_with(p)
            {
                continue;
            }
            let mut flags = String::new();
            if c.flags.contains(cs_cvar::CVarFlags::ARCHIVE) {
                flags.push_str(", a");
            }
            if c.flags.contains(cs_cvar::CVarFlags::SERVER) {
                flags.push_str(", sv");
            }
            if c.flags.contains(cs_cvar::CVarFlags::PROTECTED) {
                flags.push_str(", p");
            }
            let line = format!(
                "{:<24} : {:<12}{flags}\n",
                clean(&c.name),
                clean(&c.public_rules_value())
            );
            out.push_str(&line);
            if log_to_file {
                file_lines.push_str(&line);
            }
            count += 1;
        }
        match partial {
            Some(p) => out.push_str(&format!(
                "--------------\n{count:>3} CVars for [{}]\nCvarList ? for syntax\n",
                clean(&p)
            )),
            None => out.push_str(&format!(
                "--------------\n{count:>3} Total CVars\nCvarList ? for syntax\n"
            )),
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some((fname, path)) = log_target {
            if std::fs::write(&path, &file_lines).is_err() {
                return output(format!("Couldn't open [{fname}] for writing!\n"));
            }
            out.push_str(&format!("cvarlist logged to {fname}\n"));
        }
        output(out)
    }

    /// `Cmd_List_f` (`swds.dll:0x101b5940..0x101b5b6f`, strings `0x102b2778..0x102b28c8`).
    fn console_cmdlist(&self, args: &[String]) -> ConsoleOutcome {
        if args.first().is_some_and(|a| a == "?") {
            return output(
                "CmdList log [Partial] : Logs commands to file \"cmdlist.txt\" in the gamedir.\n",
            );
        }
        let log_to_file = args.first().is_some_and(|a| a.eq_ignore_ascii_case("log"));
        let partial = if log_to_file {
            args.get(1).map(|a| a.to_ascii_lowercase())
        } else {
            args.first().map(|a| a.to_ascii_lowercase())
        };
        #[cfg(not(target_arch = "wasm32"))]
        let log_path: Option<std::path::PathBuf> = if log_to_file {
            let Some(dir) = self.customizations.hpk_dir() else {
                return output("Couldn't open [cmdlist.txt] for writing!\n");
            };
            Some(dir.join("cmdlist.txt"))
        } else {
            None
        };
        #[cfg(target_arch = "wasm32")]
        if log_to_file {
            return output("Couldn't open [cmdlist.txt] for writing!\n");
        }
        let mut cmds: Vec<&str> = SERVER_CONSOLE_COMMANDS.to_vec();
        cmds.sort_unstable();
        let mut out = String::from("Command List\n--------------\n");
        let mut file_lines = String::new();
        let mut count = 0usize;
        for cmd in cmds {
            if let Some(ref p) = partial
                && !cmd.starts_with(p)
            {
                continue;
            }
            let line = format!("{cmd:<16}\n");
            out.push_str(&line);
            if log_to_file {
                file_lines.push_str(&line);
            }
            count += 1;
        }
        match partial {
            Some(p) => out.push_str(&format!(
                "--------------\n{count:>3} Commands for [{}]\nCmdList ? for syntax\n",
                clean(&p)
            )),
            None => out.push_str(&format!(
                "--------------\n{count:>3} Total Commands\nCmdList ? for syntax\n"
            )),
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(path) = log_path
            && std::fs::write(&path, &file_lines).is_err()
        {
            return output("Couldn't open [cmdlist.txt] for writing!\n");
        }
        output(out)
    }

    fn console_user(&self, args: &[String]) -> ConsoleOutcome {
        let Some(target) = args.first() else {
            return output("Usage: user <#userid | slot | name>\n");
        };
        let slot = match self.find_kick_target(target) {
            Ok(s) => s,
            Err(e) => return output(e),
        };
        let mut out = format!("Userinfo for slot {}:\n", slot + 1);
        for (k, v) in self.views[usize::from(slot)].userinfo.iter() {
            let val = if k.eq_ignore_ascii_case("password") || k.starts_with('*') {
                "<hidden>"
            } else {
                v
            };
            out.push_str(&format!("  {:<20} {}\n", clean(k), clean(val)));
        }
        output(out)
    }

    /// `SV_Serverinfo_f` (`swds.dll:0x1020c6e0..0x1020c7ad`).
    fn console_serverinfo(&mut self, args: &[String]) -> ConsoleOutcome {
        if args.is_empty() {
            let mut entries: std::collections::BTreeMap<String, String> = self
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
                    entries
                        .entry(c.name.to_ascii_lowercase())
                        .or_insert_with(|| c.public_rules_value());
                } else {
                    entries.entry(lower).or_insert_with(|| v.clone());
                }
            }
            let mut out = String::from("Server info settings:\n");
            for (k, v) in entries {
                out.push_str(&format!("  {:<26} {}\n", clean(&k), clean(&v)));
            }
            return output(out);
        }
        if args.len() != 2 {
            return output("usage: serverinfo [ <key> <value> ]\n");
        }
        let raw_key = &args[0];
        let val = &args[1];
        if raw_key.starts_with('*') {
            return output("Star variables cannot be changed.\n");
        }
        if raw_key.is_empty()
            || raw_key.contains('\\')
            || raw_key.contains('"')
            || val.contains('\\')
            || val.contains('"')
        {
            return output("Can't set serverinfo key with invalid characters.\n");
        }
        let key = raw_key.to_ascii_lowercase();
        if let Some(c) = self.cvars.get(&key)
            && c.flags.contains(cs_cvar::CVarFlags::PROTECTED)
        {
            return output("Protected variables cannot be changed via serverinfo.\n");
        }
        if val.is_empty() {
            self.serverinfo.remove(&key);
        } else {
            self.serverinfo.insert(key.clone(), val.clone());
        }
        if self.cvars.get(&key).is_some() {
            self.cvars.set(&key, val.clone());
        }
        output("")
    }

    fn console_localinfo(&mut self, args: &[String]) -> ConsoleOutcome {
        match args {
            [] => {
                if self.localinfo.is_empty() {
                    return output("Local info settings: (empty)\n");
                }
                let mut out = String::from("Local info settings:\n");
                for (k, v) in &self.localinfo {
                    out.push_str(&format!("  {:<24} {}\n", clean(k), clean(v)));
                }
                output(out)
            }
            [key] => {
                let k = key.to_ascii_lowercase();
                match self.localinfo.get(&k) {
                    Some(v) => output(format!("\"{}\" is \"{}\"\n", clean(&k), clean(v))),
                    None => output(format!("\"{}\" is \"\"\n", clean(&k))),
                }
            }
            [key, val, ..] => {
                let k = key.to_ascii_lowercase();
                if val.is_empty() {
                    self.localinfo.remove(&k);
                } else {
                    self.localinfo.insert(k, val.clone());
                }
                output("")
            }
        }
    }

    fn console_showinfo(&self, args: &[String]) -> ConsoleOutcome {
        let Some(key) = args.first() else {
            return output("Usage: showinfo <key>\n");
        };
        if let Some(c) = self.cvars.get(key) {
            return output(format!(
                "\"{}\" is \"{}\"\n",
                clean(&c.name),
                clean(&c.public_rules_value())
            ));
        }
        let lower = key.to_ascii_lowercase();
        if let Some(v) = self.serverinfo.get(&lower) {
            return output(format!("\"{}\" is \"{}\"\n", clean(&lower), clean(v)));
        }
        if let Some(v) = self.localinfo.get(&lower) {
            return output(format!("\"{}\" is \"{}\"\n", clean(&lower), clean(v)));
        }
        output(format!("\"{}\" is not set\n", clean(key)))
    }

    fn console_dropclient(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(target) = args.first() else {
            return output("Usage: dropclient <#userid | slot | name>\n");
        };
        let slot = match self.find_kick_target(target) {
            Ok(s) => s,
            Err(e) => return output(e),
        };
        self.kick(slot, "Dropped by server");
        output(format!("Dropped client in slot {}\n", slot + 1))
    }

    fn console_tell(&mut self, args: &[String]) -> ConsoleOutcome {
        let Some(target) = args.first() else {
            return output("Usage: tell <#userid | slot | name> <message>\n");
        };
        if args.len() < 2 {
            return output("Usage: tell <#userid | slot | name> <message>\n");
        }
        let slot = match self.find_kick_target(target) {
            Ok(s) => s,
            Err(e) => return output(e),
        };
        let msg = format!("(Console -> you): {}\n", clean(&args[1..].join(" ")));
        let is_fake = self.clients[usize::from(slot)].fake;
        if !is_fake {
            let mut w = cs_proto48::bitbuf::MsgWriter::new();
            cs_proto48::messages::write_svc_print(&mut w, &msg);
            self.clients[usize::from(slot)]
                .chan
                .write_reliable(w.as_slice());
        }
        output("")
    }

    fn console_setmaster(&mut self, args: &[String]) -> ConsoleOutcome {
        let usage = "Usage: setmaster <add|remove|clear|enable|disable|list> [ip:port]\n";
        match args.first().map(|s| s.to_ascii_lowercase()).as_deref() {
            None | Some("list") => output(self.masters.list()),
            Some("enable") => {
                self.masters.enabled = true;
                output("Master server registration enabled.\n")
            }
            Some("disable") => {
                self.masters.enabled = false;
                output("Master server registration disabled.\n")
            }
            Some("clear") => {
                self.masters.clear();
                output("Master server list cleared.\n")
            }
            Some("add") => {
                let Some(peer) = Self::parse_log_peer(&args[1..]) else {
                    return output(usage);
                };
                if self.masters.add(peer, self.real_time) {
                    output(format!("Adding master server {peer}\n"))
                } else {
                    output(format!(
                        "Master server {peer} already registered or list full\n"
                    ))
                }
            }
            Some("remove") => {
                let Some(peer) = Self::parse_log_peer(&args[1..]) else {
                    return output(usage);
                };
                if self.masters.remove(&peer) {
                    output(format!("Removed master server {peer}\n"))
                } else {
                    output(format!("Master server {peer} not found\n"))
                }
            }
            Some(_) => output(usage),
        }
    }
}
