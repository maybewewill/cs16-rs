//! GAP-294: a UDP `rcon quit` / `rcon exit` shuts the server down and the host can see it
//! (`Server::is_shutting_down`), so its serve loop returns instead of spinning forever.

mod common;

use std::collections::VecDeque;
use std::net::SocketAddr;

use common::Harness;
use cs_proto48::handshake::{OobPacket, encode_challenge_rcon, encode_rcon, parse_oob_packet};
use cs_transport::{PacketTransport, PeerAddr, TransportError};

#[derive(Default)]
struct Scripted {
    inbound: VecDeque<(PeerAddr, Vec<u8>)>,
    sent: Vec<(PeerAddr, Vec<u8>)>,
}

impl PacketTransport for Scripted {
    fn recv(&mut self) -> Option<(PeerAddr, Vec<u8>)> {
        self.inbound.pop_front()
    }
    fn send(&mut self, to: PeerAddr, data: &[u8]) -> Result<(), TransportError> {
        self.sent.push((to, data.to_vec()));
        Ok(())
    }
}

impl Scripted {
    fn run(&mut self, h: &mut Harness, from: PeerAddr, data: &[u8]) -> Vec<(PeerAddr, Vec<u8>)> {
        self.sent.clear();
        self.inbound.push_back((from, data.to_vec()));
        h.now += 0.01;
        h.server.frame(self, h.now);
        std::mem::take(&mut self.sent)
    }
}

fn rcon_quit(word: &str) {
    let mut h = Harness::new(4);
    let mut net = Scripted::default();
    h.server.console_command("rcon_password topsecret");
    let admin = PeerAddr::Udp(SocketAddr::from(([198, 51, 100, 5], 1111)));
    assert!(!h.server.is_shutting_down());
    let replies = net.run(&mut h, admin, &encode_challenge_rcon());
    let Ok(OobPacket::S2cChallengeRcon(ch)) = parse_oob_packet(&replies[0].1) else {
        panic!("{replies:?}");
    };
    // A wrong password never shuts anything down (and invalidates the challenge per SEC-07).
    net.run(&mut h, admin, &encode_rcon(ch, "wrong", word));
    assert!(!h.server.is_shutting_down(), "bad password must not quit");
    let replies = net.run(&mut h, admin, &encode_challenge_rcon());
    let Ok(OobPacket::S2cChallengeRcon(ch2)) = parse_oob_packet(&replies[0].1) else {
        panic!("{replies:?}");
    };
    net.run(&mut h, admin, &encode_rcon(ch2, "topsecret", word));
    assert!(
        h.server.is_shutting_down(),
        "rcon {word} must flag shutdown"
    );
}

#[test]
fn gap_294_udp_rcon_quit_flags_shutdown_for_the_serve_loop() {
    rcon_quit("quit");
}

#[test]
fn gap_294_udp_rcon_exit_flags_shutdown_for_the_serve_loop() {
    rcon_quit("exit");
}
