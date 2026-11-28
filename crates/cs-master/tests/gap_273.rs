//! GAP-273: `query_master_servers` must verify `from == master` and ignore spoofed UDP packets.

use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::thread;
use std::time::Duration;

use cs_master::client::query_master_servers;
use cs_master::protocol::{MASTER_REPLY_HEADER, encode_query_reply, parse_query_request};

#[test]
fn gap_273_query_master_ignores_spoofed_udp_source() {
    let real_master = UdpSocket::bind("127.0.0.1:0").expect("bind real master");
    let spoof_sender = UdpSocket::bind("127.0.0.1:0").expect("bind spoof sender");
    let master_addr = real_master.local_addr().unwrap();
    let spoof_addr = spoof_sender.local_addr().unwrap();
    assert_ne!(master_addr, spoof_addr);

    real_master
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let legit_server = SocketAddrV4::new(Ipv4Addr::new(198, 51, 100, 42), 27015);
    let spoof_server = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 99), 27099);

    let handle = thread::spawn(move || {
        let mut buf = [0u8; 512];
        let (len, client_addr) = real_master.recv_from(&mut buf).expect("recv query");
        let _req = parse_query_request(&buf[..len]).expect("valid 0x31 query");

        // Send a spoofed reply FIRST from a different source port.
        let spoof_reply = encode_query_reply(&[spoof_server], false);
        spoof_sender
            .send_to(&spoof_reply, client_addr)
            .expect("send spoof");

        // Give the client time to receive & discard the spoofed packet, then send the real reply.
        thread::sleep(Duration::from_millis(25));
        let legit_reply = encode_query_reply(&[legit_server], false);
        real_master
            .send_to(&legit_reply, client_addr)
            .expect("send legit");
    });

    let servers = query_master_servers(master_addr, 0xFF, "", Duration::from_secs(2))
        .expect("query succeeds from legitimate master");
    handle.join().unwrap();

    assert_eq!(servers, vec![legit_server]);
}

#[test]
fn gap_273_query_master_times_out_when_only_spoofed_source_replies() {
    let silent_master = UdpSocket::bind("127.0.0.1:0").expect("bind silent master");
    let spoof_sender = UdpSocket::bind("127.0.0.1:0").expect("bind spoof sender");
    let master_addr = silent_master.local_addr().unwrap();
    silent_master
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    let handle = thread::spawn(move || {
        let mut buf = [0u8; 512];
        if let Ok((_, client_addr)) = silent_master.recv_from(&mut buf) {
            let mut pkt = MASTER_REPLY_HEADER.to_vec();
            pkt.extend_from_slice(&[203, 0, 113, 7, 0x69, 0x87]);
            pkt.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
            let _ = spoof_sender.send_to(&pkt, client_addr);
        }
    });

    let err = query_master_servers(master_addr, 0xFF, "", Duration::from_millis(150))
        .expect_err("spoofed-only reply must be rejected via timeout");
    handle.join().unwrap();
    assert!(
        matches!(err, cs_master::protocol::MasterError::Io(_)),
        "expected timeout IO error, got {err:?}"
    );
}
