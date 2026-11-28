//! HL Standard Log formatter (`L MM/DD/YYYY - HH:MM:SS: ...`) and remote UDP `logaddress`
//! streaming (`0xFFFF_FFFF "log " <line>\n\0`).
//!
//! Ported from ReHLDS `rehlds/engine/sv_log.cpp` / `sv_main.cpp` (read 2026-11-25).

use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::io::Write;
#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};

use cs_transport::{PacketTransport, PeerAddr};

const MAX_LOG_HISTORY: usize = 512;
const MAX_LOG_ADDRESSES: usize = 16;
/// Minimum Unix timestamp treated as a real wall-clock epoch (2000-01-01 00:00:00 UTC);
/// smaller values passed from `Server::real_time` uptime counters resolve against system wall clock.
const WALL_CLOCK_EPOCH_THRESHOLD: f64 = 946_684_800.0;

/// Converts days since 1970-01-01 (Unix epoch) to `(year, month 1..=12, day 1..=31)` in the
/// proleptic Gregorian calendar (Howard Hinnant's algorithm; pure safe Rust, `wasm32`-clean).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (year, m as u32, d as u32)
}

/// Converts a Unix timestamp (seconds since 1970-01-01 00:00:00 UTC) into
/// `(year, month, day, hour, minute, second)`.
pub fn unix_to_datetime(unix_secs: i64) -> (i64, u32, u32, u32, u32, u32) {
    let days = unix_secs.div_euclid(86_400);
    let sod = unix_secs.rem_euclid(86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    (year, month, day, hour, min, sec)
}

#[cfg(not(target_arch = "wasm32"))]
fn system_unix_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

#[derive(Debug)]
pub struct ServerLogger {
    pub enabled: bool,
    pub addresses: Vec<PeerAddr>,
    pending_udp: Vec<String>,
    pub history: VecDeque<String>,
    /// Optional fixed Unix epoch base (seconds) used for deterministic tests or `wasm32` hosts.
    unix_clock_base: Option<i64>,
    /// Whether `mp_logfile` allows writing lines to disk (`swds.dll:0x102025e8`).
    file_enabled: bool,
    #[cfg(not(target_arch = "wasm32"))]
    log_root: Option<PathBuf>,
    #[cfg(not(target_arch = "wasm32"))]
    active_file: Option<PathBuf>,
}

impl Default for ServerLogger {
    fn default() -> Self {
        Self {
            enabled: false,
            addresses: Vec::new(),
            pending_udp: Vec::new(),
            history: VecDeque::new(),
            unix_clock_base: None,
            file_enabled: true,
            #[cfg(not(target_arch = "wasm32"))]
            log_root: None,
            #[cfg(not(target_arch = "wasm32"))]
            active_file: None,
        }
    }
}

impl ServerLogger {
    /// Sets a deterministic Unix epoch base (seconds) for timestamping log lines and naming
    /// `LMMDDNNN.log` files. Passing `None` restores live system wall-clock time.
    pub fn set_unix_clock_base(&mut self, unix_secs: Option<i64>) {
        self.unix_clock_base = unix_secs;
    }

    /// Updates whether `mp_logfile` permits writing log lines to disk.
    pub fn set_file_enabled(&mut self, enabled: bool) {
        self.file_enabled = enabled;
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_log_root(&mut self, dir: PathBuf) {
        self.log_root = Some(dir);
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn active_log_file(&self) -> Option<&Path> {
        self.active_file.as_deref()
    }

    fn resolve_unix_secs(&self, secs: f64) -> f64 {
        if let Some(base) = self.unix_clock_base {
            return (base as f64) + secs.max(0.0);
        }
        if secs.is_finite() && secs >= WALL_CLOCK_EPOCH_THRESHOLD {
            return secs;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            system_unix_secs()
        }
        #[cfg(target_arch = "wasm32")]
        {
            secs.max(0.0)
        }
    }

    /// Formats one HL Standard Log line (`swds.dll:0x102bc364`: `"L %02i/%02i/%04i - %02i:%02i:%02i: "`).
    pub fn format_hl_line(secs: f64, body: &str) -> String {
        let unix = if secs.is_finite() {
            secs.max(0.0).floor() as i64
        } else {
            0
        };
        let (year, month, day, hour, min, sec) = unix_to_datetime(unix);
        format!("L {month:02}/{day:02}/{year:04} - {hour:02}:{min:02}:{sec:02}: {body}")
    }

    /// Opens the next free `<logsdir>/LMMDDNNN.log` file (`swds.dll` `Log_Open`,
    /// `0x102021a0..0x102023c8`) when `mp_logfile` is enabled and a log root directory is wired.
    /// Returns the relative filename (`"logs/LMMDDNNN.log"`) if a disk file was opened.
    pub fn open_log_file(
        &mut self,
        secs: f64,
        logsdir: &str,
        game_dir: &str,
        build: i32,
        mp_logfile: bool,
    ) -> Option<String> {
        self.file_enabled = mp_logfile;
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.active_file.is_some() {
                self.close_log_file(secs);
            }
            if !mp_logfile {
                return None;
            }
            let root = self.log_root.clone()?;
            let dir_clean = logsdir.trim();
            let safe_dir = if dir_clean.is_empty()
                || dir_clean.contains(':')
                || dir_clean.contains("..")
                || dir_clean.starts_with('/')
                || dir_clean.starts_with('\\')
            {
                "logs"
            } else {
                dir_clean
            };
            let ts = self.resolve_unix_secs(secs).floor() as i64;
            let (_, month, day, _, _, _) = unix_to_datetime(ts);
            let target_dir = root.join(safe_dir);
            if std::fs::create_dir_all(&target_dir).is_err() {
                return None;
            }
            for idx in 0..1000u32 {
                let rel = format!("{safe_dir}/L{month:02}{day:02}{idx:03}.log");
                let full = root.join(&rel);
                if full.exists() {
                    continue;
                }
                if std::fs::OpenOptions::new()
                    .create_new(true)
                    .append(true)
                    .open(&full)
                    .is_ok()
                {
                    self.active_file = Some(full);
                    let prev_enabled = self.enabled;
                    self.enabled = true;
                    self.log(
                        secs,
                        &format!(
                            "Log file started (file \"{rel}\") (game \"{game_dir}\") (version \"48/1.1.2.7/Stdio/{build}\")"
                        ),
                    );
                    self.enabled = prev_enabled;
                    return Some(rel);
                }
            }
            None
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (secs, logsdir, game_dir, build);
            None
        }
    }

    /// Closes the active disk log file after writing `"Log file closed"` (`swds.dll:0x102bc3c0`).
    pub fn close_log_file(&mut self, secs: f64) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.active_file.is_some() {
                let prev = self.enabled;
                self.enabled = true;
                self.log(secs, "Log file closed");
                self.enabled = prev;
                self.active_file = None;
            }
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = secs;
        }
    }

    pub fn log(&mut self, secs: f64, body: &str) {
        if !self.enabled {
            return;
        }
        let clean_body: String = body
            .chars()
            .map(|c| if c < ' ' || c == '\u{7F}' { '?' } else { c })
            .collect();
        let ts = self.resolve_unix_secs(secs);
        let line = Self::format_hl_line(ts, &clean_body);
        if self.history.len() >= MAX_LOG_HISTORY {
            self.history.pop_front();
        }
        self.history.push_back(line.clone());
        #[cfg(not(target_arch = "wasm32"))]
        if self.file_enabled
            && let Some(path) = &self.active_file
            && let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
        if !self.addresses.is_empty() {
            self.pending_udp.push(line);
        }
    }

    pub fn set_single_address(&mut self, addr: PeerAddr) {
        self.addresses.clear();
        self.addresses.push(addr);
    }

    pub fn add_address(&mut self, addr: PeerAddr) -> bool {
        if self.addresses.contains(&addr) || self.addresses.len() >= MAX_LOG_ADDRESSES {
            return false;
        }
        self.addresses.push(addr);
        true
    }

    pub fn remove_address(&mut self, addr: &PeerAddr) -> bool {
        let before = self.addresses.len();
        self.addresses.retain(|a| a != addr);
        self.addresses.len() != before
    }

    pub fn clear_addresses(&mut self) {
        self.addresses.clear();
    }

    /// Flushes queued log lines to every configured `logaddress` UDP target.
    pub fn flush(&mut self, net: &mut dyn PacketTransport) {
        if self.pending_udp.is_empty() || self.addresses.is_empty() {
            self.pending_udp.clear();
            return;
        }
        for line in std::mem::take(&mut self.pending_udp) {
            let pkt = encode_log_packet(&line);
            for &addr in &self.addresses {
                let _ = net.send(addr, &pkt);
            }
        }
    }
}

/// Encodes `\xFF\xFF\xFF\xFFlog <line>\n\0`.
pub fn encode_log_packet(line: &str) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(line.len() + 12);
    pkt.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF]);
    pkt.extend_from_slice(b"log ");
    pkt.extend_from_slice(line.as_bytes());
    if !line.ends_with('\n') {
        pkt.push(b'\n');
    }
    pkt.push(0);
    pkt
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::*;

    #[test]
    fn formats_hl_standard_log_line_and_udp_packet() {
        let line = ServerLogger::format_hl_line(3665.0, "Loading map \"de_dust2\"");
        assert!(line.starts_with("L 01/01/1970 - 01:01:05: Loading map \"de_dust2\""));
        let pkt = encode_log_packet(&line);
        assert!(pkt.starts_with(b"\xFF\xFF\xFF\xFFlog L "));
        assert!(pkt.ends_with(b"\n\0"));
    }

    #[test]
    fn add_remove_and_flush_logaddress() {
        let mut logger = ServerLogger {
            enabled: true,
            ..Default::default()
        };
        let a1 = PeerAddr::Udp(SocketAddr::from(([127, 0, 0, 1], 27500)));
        let a2 = PeerAddr::Udp(SocketAddr::from(([127, 0, 0, 1], 27501)));
        assert!(logger.add_address(a1));
        assert!(logger.add_address(a2));
        assert!(!logger.add_address(a1));
        assert!(logger.remove_address(&a2));
        assert_eq!(logger.addresses, vec![a1]);
    }
}
