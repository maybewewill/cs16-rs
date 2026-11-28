//! Server-side config files: the console's `exec`, the startup config (`servercfgfile` on a
//! dedicated server, `lservercfgfile` on a listen server) and the per-map configs
//! (`mapchangecfgfile`, `maps/<map>_load.cfg`, `maps/<map>_unload.cfg`).
//!
//! Retail `swds.dll` (Build 10210) behaviour, read from the binary:
//! - engine init runs `exec <servercfgfile>` once (dedicated);
//! - `SV_SpawnServer` runs `exec <mapchangecfgfile>` when that cvar is longer than two
//!   characters ("Executing map change config file"), then `exec maps/<map>_load.cfg`;
//! - leaving a map runs `exec maps/<map>_unload.cfg`;
//! - `banned.cfg` / `listip.cfg` are *not* loaded by the engine: the stock `server.cfg` ends with
//!   `exec listip.cfg` / `exec banned.cfg`, so they load because `exec` works.
//!
//! Files come from the installed [`ServerFileProvider`](crate::ServerFileProvider) (the game
//! directory); with none installed every `exec` fails like a missing file.

use crate::console::ConsoleOutcome;
use crate::game::GameDll;
use crate::server::Server;

/// A config line longer than this is cut like a console line.
const MAX_CFG_FILE_BYTES: usize = 1 << 20;
/// Deepest `exec` inside `exec` followed.
const MAX_EXEC_DEPTH: u8 = 8;

/// Splits config text the way the command buffer does: lines, `//` comments (outside quotes)
/// and `;` separators (outside quotes).
pub fn split_cfg_commands(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw_line in text.lines() {
        let mut current = String::new();
        let mut in_quotes = false;
        let mut chars = raw_line.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    in_quotes = !in_quotes;
                    current.push(c);
                }
                '/' if !in_quotes && chars.peek() == Some(&'/') => break,
                ';' if !in_quotes => {
                    out.push(std::mem::take(&mut current));
                }
                _ => current.push(c),
            }
        }
        out.push(current);
    }
    out.into_iter()
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty())
        .collect()
}

impl<G: GameDll> Server<G> {
    /// Marks this server as a listen server (`lservercfgfile` instead of `servercfgfile`).
    pub fn set_listen_server(&mut self, listen: bool) {
        self.listen_server = listen;
    }

    /// The `exec` console command.
    pub(crate) fn console_exec(&mut self, args: &[String]) -> ConsoleOutcome {
        let [file] = args else {
            return ConsoleOutcome::Output("exec <filename> : execute a script file\n".to_string());
        };
        ConsoleOutcome::Output(self.exec_config_file(file))
    }

    /// `exec <file>`: runs every command of a `.cfg`/`.rc` file of the game directory.
    /// Returns what the commands (and a refused `exec`) printed. A `changelevel` inside the file
    /// is queued like the game's own request ([`Server::take_pending_change_level`]).
    pub fn exec_config_file(&mut self, name: &str) -> String {
        // Retail's validation order and texts (`exec %s: invalid path.` ...).
        if name.is_empty()
            || name.starts_with('/')
            || name.starts_with('\\')
            || name.contains("..")
            || name.contains(':')
        {
            return format!("exec {name}: invalid path.\n");
        }
        let lower = name.to_ascii_lowercase();
        if !(lower.ends_with(".cfg") || lower.ends_with(".rc")) {
            return format!("exec {name}: not a .cfg or .rc file\n");
        }
        let bytes = self
            .file_provider()
            .and_then(|p| p.read_file(&name.replace('\\', "/")))
            .filter(|b| b.len() <= MAX_CFG_FILE_BYTES);
        let Some(bytes) = bytes else {
            return format!("couldn't exec {name}\n");
        };
        if self.exec_depth >= MAX_EXEC_DEPTH {
            return format!("exec {name}: too many nested exec calls\n");
        }
        self.exec_depth += 1;
        let text = String::from_utf8_lossy(&bytes);
        let mut printed = String::new();
        for command in split_cfg_commands(&text) {
            match self.console_command(&command) {
                ConsoleOutcome::Output(text) => printed.push_str(&text),
                ConsoleOutcome::ChangeLevel(map) => {
                    self.outbox.change_level = Some(map);
                    break;
                }
                // A config cannot take the server down.
                ConsoleOutcome::Quit => {}
            }
        }
        self.exec_depth -= 1;
        printed
    }

    /// The startup config: `servercfgfile` (`server.cfg`) on a dedicated server, `lservercfgfile`
    /// (`listenserver.cfg`) on a listen server. Returns the console output.
    pub fn exec_startup_config(&mut self, listen: bool) -> String {
        let cvar = if listen {
            "lservercfgfile"
        } else {
            "servercfgfile"
        };
        let file = self.cvars.get_str(cvar).trim().to_string();
        if file.is_empty() {
            return String::new();
        }
        self.exec_config_file(&file)
    }

    /// The configs of a map that was just spawned: `mapchangecfgfile` (when longer than two
    /// characters, as retail) and `maps/<map>_load.cfg`. A listen server also re-runs its
    /// `lservercfgfile` (the stock `listenserver.cfg` says it "is executed everytime the server
    /// changes levels").
    pub fn exec_map_load_configs(&mut self) -> String {
        let listen = self.listen_server;
        let mut printed = String::new();
        let map_cfg = self.cvars.get_str("mapchangecfgfile").trim().to_string();
        if map_cfg.len() > 2 {
            printed.push_str("Executing map change config file\n");
            printed.push_str(&self.exec_config_file(&map_cfg));
        }
        let map = self.map_name().to_string();
        if map.len() > 2 {
            let load = format!("maps/{map}_load.cfg");
            // A map without a load config is the normal case: stay quiet.
            if self
                .file_provider()
                .is_some_and(|p| p.read_file(&load).is_some())
            {
                printed.push_str(&self.exec_config_file(&load));
            }
        }
        if listen {
            printed.push_str(&self.exec_startup_config(true));
        }
        printed
    }

    /// `maps/<map>_unload.cfg` of the map being left.
    pub fn exec_map_unload_config(&mut self) -> String {
        let map = self.map_name().to_string();
        if map.len() <= 2 {
            return String::new();
        }
        let unload = format!("maps/{map}_unload.cfg");
        if self
            .file_provider()
            .is_some_and(|p| p.read_file(&unload).is_some())
        {
            self.exec_config_file(&unload)
        } else {
            String::new()
        }
    }
}
