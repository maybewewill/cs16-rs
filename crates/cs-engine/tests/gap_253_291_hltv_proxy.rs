//! GAP-253 / GAP-291 attack tests: `*hltv` in the connect userinfo is a claim to be an HLTV
//! proxy, not a way to get another uniqueid. Bans apply to it, `sv_proxies` limits it, and a
//! proxy never plays (no usercmds run, no game commands such as `jointeam` reach the game).

mod common;

use common::Harness;
use cs_engine::ConsoleOutcome;
use cs_probe::{ProbeClient, ProbeConfig, ProbeState};
use cs_proto48::crypto::md5_hex;
use cs_transport::{LoopbackEndpoint, PeerAddr};

fn proxy_probe(h: &mut Harness, name: &str) -> ProbeClient<LoopbackEndpoint> {
    let endpoint = h.hub.connect();
    let cfg = ProbeConfig {
        name: name.to_string(),
        steam_id: 76_561_197_960_265_728 + u64::from(endpoint.id()),
        cdkey_md5_hex: md5_hex(format!("proxy {}", endpoint.id()).as_bytes()),
    };
    let mut probe = ProbeClient::new(endpoint, PeerAddr::Loopback(0), cfg);
    probe.set_userinfo("*hltv", "1");
    probe.connect();
    probe
}

fn run(h: &mut Harness, probes: &mut [&mut ProbeClient<LoopbackEndpoint>], frames: usize) {
    h.step(probes, frames);
}

#[test]
fn gap_253_banned_player_reconnecting_with_hltv_flag_is_rejected() {
    let mut h = Harness::new(4);
    h.server.console_command("sv_proxies 4");
    // The loopback peer's id is VALVE_ID_LOOPBACK; an id ban must hit it whatever flag it sends.
    let ConsoleOutcome::Output(_) = h.server.console_command("banid 0 VALVE_ID_LOOPBACK") else {
        panic!();
    };
    let mut p = proxy_probe(&mut h, "Evader");
    run(&mut h, &mut [&mut p], 60);
    assert!(
        matches!(p.state(), ProbeState::Rejected(_)),
        "a banned id cannot come back as a proxy: {:?}",
        p.state()
    );
    assert_eq!(h.server.client_count(), 0);
}

#[test]
fn gap_253_ip_ban_applies_to_a_proxy_connect() {
    let mut h = Harness::new(4);
    h.server.console_command("sv_proxies 4");
    let mut p = proxy_probe(&mut h, "IpBanned");
    h.server
        .console_command(&format!("addip 0 loopback:{}", p.transport().id()));
    run(&mut h, &mut [&mut p], 60);
    assert!(
        matches!(p.state(), ProbeState::Rejected(_)),
        "{:?}",
        p.state()
    );
}

#[test]
fn gap_291_sv_proxies_limit_is_enforced() {
    let mut h = Harness::new(8);
    h.server.console_command("sv_proxies 1");
    let mut first = proxy_probe(&mut h, "Proxy1");
    run(&mut h, &mut [&mut first], 120);
    assert_eq!(first.state(), &ProbeState::InGame);
    let mut second = proxy_probe(&mut h, "Proxy2");
    run(&mut h, &mut [&mut first, &mut second], 60);
    assert!(
        matches!(second.state(), ProbeState::Rejected(_)),
        "{:?}",
        second.state()
    );
    // With no proxy slots at all, a `*hltv` connect is refused outright.
    let mut h2 = Harness::new(4);
    h2.server.console_command("sv_proxies 0");
    let mut p = proxy_probe(&mut h2, "NoSlots");
    run(&mut h2, &mut [&mut p], 60);
    assert!(
        matches!(p.state(), ProbeState::Rejected(_)),
        "{:?}",
        p.state()
    );
    // A normal player is not affected by sv_proxies.
    let mut normal = h2.add_probe("Normal");
    run(&mut h2, &mut [&mut normal], 200);
    assert_eq!(normal.state(), &ProbeState::InGame);
}

#[test]
fn gap_291_proxy_cannot_join_a_team_or_send_usercmds() {
    let mut h = Harness::new(4);
    h.server.console_command("sv_proxies 2");
    let mut proxy = proxy_probe(&mut h, "Proxy");
    run(&mut h, &mut [&mut proxy], 200);
    assert_eq!(proxy.state(), &ProbeState::InGame);
    let slot = proxy.player_slot().expect("slot");
    // The edict is marked FL_PROXY when the game puts it in the server.
    let flags = h
        .server
        .edicts()
        .by_index(u16::from(slot) + 1)
        .expect("edict")
        .1
        .vars
        .flags;
    assert_ne!(flags & cs_engine::consts::FL_PROXY, 0, "FL_PROXY set");

    for cmd in [
        "jointeam 2",
        "joinclass 1",
        "menuselect 1",
        "buy ak47",
        "say hello",
    ] {
        proxy.send_stringcmd(cmd);
    }
    run(&mut h, &mut [&mut proxy], 60);
    assert!(
        h.server.game().commands.is_empty(),
        "a proxy's game commands never reach the game: {:?}",
        h.server.game().commands
    );
    assert_eq!(
        h.server.game().run_usercmd_calls,
        0,
        "a proxy's usercmds are never run"
    );

    // Control: an ordinary player's commands and usercmds do reach the game.
    let mut player = h.add_probe("Player");
    run(&mut h, &mut [&mut proxy, &mut player], 200);
    player.send_stringcmd("jointeam 2");
    run(&mut h, &mut [&mut proxy, &mut player], 60);
    assert_eq!(
        h.server.game().commands.len(),
        1,
        "{:?}",
        h.server.game().commands
    );
    assert!(h.server.game().run_usercmd_calls > 0);
}

#[test]
fn gap_253_banid_by_userid_of_a_proxy_bans_the_address_id() {
    let mut h = Harness::new(4);
    h.server.console_command("sv_proxies 2");
    let mut proxy = proxy_probe(&mut h, "Proxy");
    run(&mut h, &mut [&mut proxy], 200);
    // `banid 0 #<userid>` bans the address-derived id, so the proxy slot cannot be used to
    // hide a banned address behind a shared string.
    let ConsoleOutcome::Output(out) = h.server.console_command("banid 0 #1") else {
        panic!();
    };
    assert!(out.contains("VALVE_ID_LOOPBACK"), "{out}");
}
