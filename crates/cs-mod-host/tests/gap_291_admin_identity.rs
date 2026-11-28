//! GAP-291: admin rights follow the uniqueid and IP the SERVER derived at connect. A client
//! that puts an admin's SteamID in its connect userinfo (`*sid` / `steamid` / `ip`) gets
//! nothing, and a `setinfo` after connect cannot change the outcome either.

use cs_clientcore::{Connection, ConnectionConfig};
use cs_cvar::CVarRegistry;
use cs_engine::{Server, ServerConfig, ServerMap};
use cs_mod_host::{ModdedGame, ServerModHost};
use cs_proto48::crypto::md5_hex;
use cs_proto48::delta::DeltaRegistry;
use cs_sim::pmove::MoveParams;
use cs_sim::walk_game::WalkGame;
use cs_transport::{LoopbackHub, PeerAddr};

const ADMIN_SID: &str = "STEAM_0:0:1337";

fn connect_and_flags(userinfo: &[(&str, &str)], late_setinfo: &[&str]) -> (bool, bool) {
    let host = ServerModHost::new();
    {
        let svc = host.services();
        let mut guard = svc.lock();
        // The real admin (by SteamID, flags `abcdef`) and the in-process listen host (flag `b`).
        guard
            .admins
            .load_users_ini_str(&format!(
                "\"{ADMIN_SID}\" \"\" \"abcdef\" \"ce\"\n\"VALVE_ID_LOOPBACK\" \"\" \"b\" \"ce\"\n\"203.0.113.9\" \"\" \"abcdef\" \"de\"\n"
            ));
    }
    let mut server = Server::new(
        ServerConfig {
            max_clients: 4,
            ..ServerConfig::default()
        },
        ServerMap::stub("de_dust2"),
        ModdedGame::new(WalkGame::new(MoveParams::default()), host),
        DeltaRegistry::cs16_default(),
        CVarRegistry::new_with_defaults(),
    );
    let mut hub = LoopbackHub::new();
    let ep = hub.connect();
    let mut conn = Connection::new(
        ep,
        PeerAddr::Loopback(0),
        ConnectionConfig::new("Pretender", 76_561_197_960_265_728 + 1337, &md5_hex(b"x")),
    );
    for (k, v) in userinfo {
        conn.set_userinfo(k, v);
    }
    conn.connect();
    let mut now = 0.0;
    for step in 0..400 {
        now += 0.01;
        conn.pump(now);
        server.frame(&mut hub, now);
        if step == 200 {
            for cmd in late_setinfo {
                conn.send_stringcmd(cmd);
            }
        }
    }
    let svc = server.game().host.services();
    let guard = svc.lock();
    // Slot 0 is the only client.
    (
        guard.admins.player_has_flag(0, 'a'),
        guard.admins.player_has_flag(0, 'b'),
    )
}

#[test]
fn gap_291_spoofed_sid_steamid_and_ip_userinfo_grant_no_admin_rights() {
    let (immunity, listen_host_flag) = connect_and_flags(
        &[
            ("*sid", ADMIN_SID),
            ("steamid", ADMIN_SID),
            ("ip", "203.0.113.9:27005"),
        ],
        &[],
    );
    assert!(
        !immunity,
        "the spoofed SteamID / IP of an admin must not give the admin's flags"
    );
    // What the client IS: the in-process peer, which the listen-host entry names.
    assert!(
        listen_host_flag,
        "the server-derived id (VALVE_ID_LOOPBACK) is what matches"
    );
}

#[test]
fn gap_291_setinfo_after_connect_does_not_change_the_admin_outcome() {
    let (immunity, listen_host_flag) = connect_and_flags(
        &[],
        &[
            "setinfo steamid STEAM_0:0:1337",
            "setinfo ip 203.0.113.9",
            "setinfo *sid STEAM_0:0:1337",
        ],
    );
    assert!(!immunity);
    assert!(listen_host_flag);
}
