//! Client-side GoldSrc OOB RCON state machine (`challenge rcon` -> `rcon <ch> "<pw>" <cmd>`
//! -> `0xFFFF_FFFF 'l'` reply collector).

use cs_proto48::handshake::{OobPacket, encode_challenge_rcon, encode_rcon, parse_oob_packet};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RconClientState {
    Idle,
    AwaitChallenge,
    Done,
}

/// Pure-state GoldSrc RCON client usable on both UDP sockets and loopback/tests.
#[derive(Debug, Clone)]
pub struct RconClient {
    state: RconClientState,
    password: String,
    command: String,
    replies: Vec<String>,
    line_buf: String,
}

impl Default for RconClient {
    fn default() -> Self {
        Self::new()
    }
}

impl RconClient {
    pub fn new() -> Self {
        Self {
            state: RconClientState::Idle,
            password: String::new(),
            command: String::new(),
            replies: Vec::new(),
            line_buf: String::new(),
        }
    }

    pub fn state(&self) -> &RconClientState {
        &self.state
    }

    /// Starts an RCON transaction and returns the `challenge rcon\n` datagram to send.
    pub fn start_command(&mut self, password: &str, command: &str) -> Vec<u8> {
        self.password = password.to_string();
        self.command = command.to_string();
        self.replies.clear();
        self.line_buf.clear();
        self.state = RconClientState::AwaitChallenge;
        encode_challenge_rcon()
    }

    /// Processes an incoming `0xFFFF_FFFF` OOB packet from the server.
    /// Returns the authenticated `rcon <challenge> "<pw>" <cmd>\n` datagram once the
    /// challenge arrives, or `None` after collecting an `'l'` print output packet.
    pub fn on_datagram(&mut self, raw: &[u8]) -> Option<Vec<u8>> {
        let Ok(pkt) = parse_oob_packet(raw) else {
            return None;
        };
        match pkt {
            OobPacket::S2cChallengeRcon(challenge)
                if self.state == RconClientState::AwaitChallenge =>
            {
                self.state = RconClientState::Done;
                Some(encode_rcon(challenge, &self.password, &self.command))
            }
            OobPacket::A2aPrint(text) => {
                self.replies.push(text);
                None
            }
            _ => None,
        }
    }

    /// Drains any accumulated RCON print text chunks.
    pub fn take_replies(&mut self) -> Vec<String> {
        std::mem::take(&mut self.replies)
    }

    /// Drains accumulated RCON print chunks, reassembling complete `\n`-terminated lines across
    /// 1200-byte UDP datagram boundaries (`GAP-254`). Any trailing partial line stays buffered
    /// until the next newline arrives or [`flush_partial_line`](Self::flush_partial_line) is called.
    pub fn take_lines(&mut self) -> Vec<String> {
        for chunk in self.replies.drain(..) {
            self.line_buf.push_str(&chunk);
        }
        let mut out = Vec::new();
        while let Some(nl) = self.line_buf.find('\n') {
            let mut line = self.line_buf[..nl].to_string();
            if line.ends_with('\r') {
                line.pop();
            }
            out.push(line);
            self.line_buf.drain(..=nl);
        }
        out
    }

    /// Flushes any remaining unterminated trailing line fragment (for example when the client
    /// RCON collection window expires).
    pub fn flush_partial_line(&mut self) -> Option<String> {
        for chunk in self.replies.drain(..) {
            self.line_buf.push_str(&chunk);
        }
        if self.line_buf.is_empty() {
            return None;
        }
        let mut tail = std::mem::take(&mut self.line_buf);
        if tail.ends_with('\r') {
            tail.pop();
        }
        Some(tail)
    }
}

#[cfg(test)]
mod tests {
    use cs_proto48::handshake::{encode_a2a_print, encode_s2c_challenge_rcon};

    use super::*;

    #[test]
    fn rcon_client_roundtrips_challenge_command_and_replies() {
        let mut c = RconClient::new();
        let req = c.start_command("hunter2", "status");
        assert_eq!(parse_oob_packet(&req).unwrap(), OobPacket::ChallengeRcon);

        let send_cmd = c
            .on_datagram(&encode_s2c_challenge_rcon(424242))
            .expect("must emit rcon command after challenge");
        assert!(matches!(
            parse_oob_packet(&send_cmd).unwrap(),
            OobPacket::Rcon {
                challenge: 424242,
                ref password,
                ref command,
                ..
            } if password == "hunter2" && command == "status"
        ));

        assert!(
            c.on_datagram(&encode_a2a_print("hostname: Test\n"))
                .is_none()
        );
        assert_eq!(c.take_replies(), vec!["hostname: Test\n".to_string()]);
        assert!(c.take_replies().is_empty());
    }

    #[test]
    fn gap_254_rcon_client_reassembles_lines_across_1200_byte_chunks() {
        let mut c = RconClient::new();
        let _ = c.start_command("hunter2", "cvarlist");
        let _ = c.on_datagram(&encode_s2c_challenge_rcon(7));

        // Simulate a 1200-byte UDP datagram split mid-line (`hostname: My` | ` CS 1.6 Server\n`).
        assert!(c.on_datagram(&encode_a2a_print("hostname: My")).is_none());
        assert!(
            c.take_lines().is_empty(),
            "incomplete line must stay buffered until newline arrives"
        );
        assert!(
            c.on_datagram(&encode_a2a_print(" CS 1.6 Server\r\nplayers: 2\ntrailing"))
                .is_none()
        );
        assert_eq!(
            c.take_lines(),
            vec![
                "hostname: My CS 1.6 Server".to_string(),
                "players: 2".to_string(),
            ]
        );
        assert_eq!(c.flush_partial_line(), Some("trailing".to_string()));
        assert_eq!(c.flush_partial_line(), None);
    }
}
