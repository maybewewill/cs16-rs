//! State of one client slot: where it is in the sign-on, its address and its netchan.

use std::collections::{BTreeMap, VecDeque};

use cs_proto48::delta::GoldSrcUserCmd;
use cs_proto48::messages::MoveVarsMsg;
use cs_proto48::netchan::{FRAGMENT_S2C_MAX_SIZE, NetChan};
use cs_transport::PeerAddr;

use crate::frame::{EncodedEntity, FrameRing, MAX_DATAGRAM};
use crate::lifecycle::{PingTracker, SETINFO_BURST, SETINFO_RATE_PER_SEC};
use crate::usercmd::{MsecBudget, TokenBucket};

/// Limit on the fragment bytes a client may have buffered for reassembly per incoming stream.
/// Clients only send small reliable messages, so this is far below the netchan default.
pub const MAX_CLIENT_INCOMING_STREAM: usize = 64 * 1024;

/// Consecutive incoming streams (fragmented or compressed) from one client that its netchan
/// refuses (over the size limit, failing to decompress, or decompressing past the limit)
/// before the client is dropped. A stream the netchan accepts resets the count.
pub const MAX_REFUSED_STREAMS: u32 = 8;

/// Sign-on stage: the string command the server waits for next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignonStage {
    AwaitNew,
    AwaitSendRes,
    AwaitSpawn,
    AwaitSendEnts,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClientState {
    #[default]
    Free,
    Signon(SignonStage),
    Active,
}

impl ClientState {
    /// `client->active` of ReHLDS: set by `SV_WriteSpawn`, so from the `spawn` answer on. What
    /// `sv.reliable_datagram` (`MsgDest::All`, the userinfo updates) and the reliable broadcasts
    /// of sounds reach.
    pub(crate) fn is_in_game(self) -> bool {
        matches!(
            self,
            ClientState::Signon(SignonStage::AwaitSendEnts) | ClientState::Active
        )
    }
}

/// One client slot.
pub(crate) struct Client {
    pub(crate) state: ClientState,
    /// `None` exactly when the slot is free.
    pub(crate) addr: Option<PeerAddr>,
    pub(crate) chan: NetChan,
    pub(crate) userid: i32,
    /// Server time of the `connect` that took the slot.
    pub(crate) connected_at: f64,
    /// Server time the current sign-on started: the connect, or the last map change.
    pub(crate) signon_since: f64,
    /// `GameDll::client_put_in_server` was called for this connection.
    pub(crate) put_in_server: bool,
    /// Unreliable bytes for the next datagram.
    pub(crate) unreliable: Vec<u8>,
    /// Real time the client may still spend on user commands.
    pub(crate) budget: MsecBudget,
    /// `client_t::timebase` (`swds.dll` `+0x3528`): server `real_time` at start of `clockwindow` tracking.
    pub(crate) timebase: f64,
    /// `client_t::cmdtime` (`swds.dll` `+0x3530`): cumulative usercmd seconds since `timebase`.
    pub(crate) cmdtime: f64,
    /// `client_t::ignorecmdtime` (`swds.dll` `+0x3538`): deadline until which usercmds are ignored.
    pub(crate) ignorecmdtime: f64,
    /// Last user command selected to run; repeated for losses the backups do not cover.
    pub(crate) last_cmd: GoldSrcUserCmd,
    /// Unparsable payloads received in a row while `Active`.
    pub(crate) bad_moves: u32,
    /// Incoming streams the netchan refused in a row; see [`MAX_REFUSED_STREAMS`].
    pub(crate) refused_streams: u32,
    /// Rate limit for string commands other than the sign-on ones.
    pub(crate) stringcmds: TokenBucket,
    /// Rate limit for `setinfo`, on top of `stringcmds`.
    pub(crate) setinfos: TokenBucket,
    /// Rate limit for incoming `clc_voicedata` packets (50 Hz typical + burst).
    pub(crate) voice_packets: TokenBucket,
    /// Bitmask of player slots muted by this client (`vban <mask>`).
    pub(crate) voice_ban_mask: u32,
    /// Server time of the last accepted name change.
    pub(crate) last_name_change: Option<f64>,
    /// Server `sv_time` of the last accepted `fullupdate` (`swds.dll:0x10536948`, 0.45 s cooldown).
    pub(crate) last_fullupdate: f64,
    /// Server time of the last datagram the netchan accepted (of the connect, before any).
    pub(crate) last_heard: f64,
    /// Send times of recent datagrams and the round trips measured from them.
    pub(crate) pings: PingTracker,
    /// Updates sent, kept as delta bases.
    pub(crate) frames: FrameRing,
    /// The entities of the last update as encoded, by entity number (see `frame.rs`).
    pub(crate) last_encoded: BTreeMap<u16, EncodedEntity>,
    /// Server time the next update is due.
    pub(crate) next_update_at: f64,
    /// Sequence of the update the client last asked deltas from (`clc_delta`).
    pub(crate) delta_seq: Option<u8>,
    /// Server time from which the client's `rate` lets it be sent its next update.
    pub(crate) clear_time: f64,
    /// Due updates held back by the rate since the last update sent.
    pub(crate) choke_count: u32,
    /// Average round trip of the client in seconds (`client_t::latency`), refreshed with every
    /// datagram accepted from it; what lag compensation rewinds by.
    pub(crate) latency: f64,
    /// The movevars this client was last sent (ReHLDS `client_t::movevars`, set when the `new`
    /// stage writes them and when a change is sent); `None` before that.
    pub(crate) movevars: Option<MoveVarsMsg>,
    /// `client_t::fakeclient`: a bot the game created with `EngineApi::create_fake_client`. It
    /// has no address and no netchan peer: nothing is built or sent for it, it is never timed
    /// out and its reliable queue never fills. Its `state` is `Active` from creation.
    pub(crate) fake: bool,
    /// Sorted 10-bit resource indices (`SV_SendConsistencyList`) awaiting `clc_fileconsistency`.
    pub(crate) expected_consistency: Vec<u16>,
    pub(crate) consistency_verified: bool,
    /// Expected MD5 of a pending `!MD5<hex>` spray upload requested via `"upload\n"`.
    pub(crate) expected_spray_md5: Option<[u8; 16]>,
    /// GoldSrc auth ID / SteamID derived at connect time (`banid` / HL logs).
    pub(crate) auth_id: String,
    /// Packets accepted and packets the sequence numbers show were lost, halved together
    /// whenever they reach [`LOSS_WINDOW`] so the percentage follows recent traffic.
    pub(crate) loss_received: u32,
    pub(crate) loss_dropped: u32,
    /// FIFO queue of pending `svc_sendcvarvalue` / `svc_sendcvarvalue2` queries.
    pub(crate) pending_cvar_queries: VecDeque<(Option<i32>, String)>,
    /// Received `(request_id, cvar_name, value)` replies from `clc_cvarvalue` / `2`.
    pub(crate) cvar_responses: Vec<(Option<i32>, String, String)>,
}

/// Packets after which the loss counters are halved.
const LOSS_WINDOW: u32 = 200;

impl Client {
    /// Counts one accepted packet and the `dropped` packets skipped before it.
    pub(crate) fn note_packet_loss(&mut self, dropped: u32) {
        self.loss_received = self.loss_received.saturating_add(1);
        self.loss_dropped = self.loss_dropped.saturating_add(dropped.min(LOSS_WINDOW));
        if self.loss_received + self.loss_dropped >= LOSS_WINDOW {
            self.loss_received /= 2;
            self.loss_dropped /= 2;
        }
    }

    /// Percentage (0..=100) of recent packets that were lost.
    pub(crate) fn loss_percent(&self) -> u8 {
        let total = self.loss_received + self.loss_dropped;
        if total == 0 {
            return 0;
        }
        ((self.loss_dropped * 100 + total / 2) / total).min(100) as u8
    }

    pub(crate) fn free() -> Self {
        Self {
            state: ClientState::Free,
            addr: None,
            chan: NetChan::new(FRAGMENT_S2C_MAX_SIZE),
            userid: 0,
            connected_at: 0.0,
            signon_since: 0.0,
            put_in_server: false,
            unreliable: Vec::new(),
            budget: MsecBudget::new(),
            timebase: 0.0,
            cmdtime: 0.0,
            ignorecmdtime: 0.0,
            last_cmd: GoldSrcUserCmd::default(),
            bad_moves: 0,
            refused_streams: 0,
            stringcmds: TokenBucket::stringcmds(),
            setinfos: TokenBucket::new(SETINFO_RATE_PER_SEC, SETINFO_BURST),
            voice_packets: TokenBucket::new(60.0, 20.0),
            voice_ban_mask: 0,
            last_name_change: None,
            last_fullupdate: 0.0,
            last_heard: 0.0,
            pings: PingTracker::default(),
            frames: FrameRing::new(),
            last_encoded: BTreeMap::new(),
            next_update_at: 0.0,
            delta_seq: None,
            clear_time: 0.0,
            choke_count: 0,
            latency: 0.0,
            movevars: None,
            fake: false,
            expected_consistency: Vec::new(),
            consistency_verified: false,
            expected_spray_md5: None,
            auth_id: String::new(),
            loss_received: 0,
            loss_dropped: 0,
            pending_cvar_queries: VecDeque::new(),
            cvar_responses: Vec::new(),
        }
    }

    /// A fake client taking its slot at `now` (`CreateFakeClient_internal`: `active`,
    /// `spawned`, `fully_connected`, `connected` and `fakeclient` all set, no address). The game
    /// puts it in the server itself, so `put_in_server` is already set: releasing it reports
    /// `client_disconnect` as `SV_DropClient` does for a `spawned` client.
    pub(crate) fn fake_client(userid: i32, now: f64) -> Self {
        Self {
            state: ClientState::Active,
            userid,
            connected_at: now,
            signon_since: now,
            last_heard: now,
            put_in_server: true,
            fake: true,
            ..Self::free()
        }
    }

    /// Queues unreliable bytes for the next update, keeping the queue within [`MAX_DATAGRAM`]:
    /// when they would take it past that, the queue is cleared first, and bytes longer than
    /// that on their own are not queued. Returns whether anything was dropped.
    pub(crate) fn queue_unreliable(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let dropped = self.unreliable.len() + bytes.len() > MAX_DATAGRAM;
        if dropped {
            self.unreliable.clear();
        }
        if bytes.len() <= MAX_DATAGRAM {
            self.unreliable.extend_from_slice(bytes);
        }
        dropped
    }

    /// Forgets the updates sent so far: the next one is sent in full.
    pub(crate) fn reset_frames(&mut self) {
        self.frames = FrameRing::new();
        self.last_encoded.clear();
        self.delta_seq = None;
    }

    /// Forgets what belonged to the previous map and waits for `new` again, the sign-on
    /// starting at `now`. Reliable data still queued or in flight is discarded; the netchan
    /// session, the rate state, the limits, the pings and the last-heard time stay.
    pub(crate) fn restart_signon(&mut self, now: f64) {
        self.state = ClientState::Signon(SignonStage::AwaitNew);
        self.signon_since = now;
        self.put_in_server = false;
        self.unreliable.clear();
        self.budget = MsecBudget::new();
        self.timebase = 0.0;
        self.cmdtime = 0.0;
        self.ignorecmdtime = 0.0;
        self.last_cmd = GoldSrcUserCmd::default();
        self.bad_moves = 0;
        self.choke_count = 0;
        self.expected_consistency.clear();
        self.consistency_verified = false;
        self.expected_spray_md5 = None;
        self.pending_cvar_queries.clear();
        self.cvar_responses.clear();
        self.last_fullupdate = 0.0;
        self.reset_frames();
        self.chan.clear();
    }

    /// A fresh connection from `addr` waiting for `new`.
    pub(crate) fn connected(addr: PeerAddr, userid: i32, now: f64) -> Self {
        let mut chan = NetChan::new(FRAGMENT_S2C_MAX_SIZE);
        chan.set_max_incoming_stream(MAX_CLIENT_INCOMING_STREAM);
        Self {
            state: ClientState::Signon(SignonStage::AwaitNew),
            addr: Some(addr),
            chan,
            userid,
            connected_at: now,
            signon_since: now,
            last_heard: now,
            ..Self::free()
        }
    }

    pub(crate) fn is_free(&self) -> bool {
        self.state == ClientState::Free
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn past_new_covers_later_stages_and_active() {
        assert!(!ClientState::Free.is_in_game());
        assert!(!ClientState::Signon(SignonStage::AwaitNew).is_in_game());
        assert!(!ClientState::Signon(SignonStage::AwaitSendRes).is_in_game());
        assert!(!ClientState::Signon(SignonStage::AwaitSpawn).is_in_game());
        assert!(ClientState::Signon(SignonStage::AwaitSendEnts).is_in_game());
        assert!(ClientState::Active.is_in_game());
    }

    #[test]
    fn unreliable_queue_is_bounded() {
        let mut c = Client::free();
        assert!(!c.queue_unreliable(&[]));
        assert!(!c.queue_unreliable(&[1; 3000]));
        assert!(!c.queue_unreliable(&[2; MAX_DATAGRAM - 3000]));
        assert_eq!(c.unreliable.len(), MAX_DATAGRAM);
        // Overflow: the old queue goes, the new bytes stay.
        assert!(c.queue_unreliable(&[3; 10]));
        assert_eq!(c.unreliable, vec![3; 10]);
        // Bytes too long on their own are dropped too.
        assert!(c.queue_unreliable(&[4; MAX_DATAGRAM + 1]));
        assert!(c.unreliable.is_empty());
    }

    #[test]
    fn gap_291_loss_percent_follows_dropped_packets_over_a_window() {
        let mut c = Client::free();
        assert_eq!(c.loss_percent(), 0);
        for _ in 0..50 {
            c.note_packet_loss(0);
        }
        assert_eq!(c.loss_percent(), 0, "no drops, no loss");
        // Every other packet missing: 1 dropped per accepted packet is 50 %.
        let mut c = Client::free();
        for _ in 0..60 {
            c.note_packet_loss(1);
        }
        assert!(
            (45..=55).contains(&c.loss_percent()),
            "{}",
            c.loss_percent()
        );
        // Old loss ages out of the window.
        for _ in 0..1000 {
            c.note_packet_loss(0);
        }
        assert!(c.loss_percent() <= 2, "{}", c.loss_percent());
    }

    #[test]
    fn connected_client_awaits_new() {
        let addr = PeerAddr::Loopback(3);
        let c = Client::connected(addr, 7, 2.5);
        assert_eq!(c.state, ClientState::Signon(SignonStage::AwaitNew));
        assert_eq!((c.addr, c.userid, c.connected_at), (Some(addr), 7, 2.5));
        assert!(!c.put_in_server);
        assert!(Client::free().is_free());
        assert!(Client::free().addr.is_none());
    }

    #[test]
    fn restart_signon_keeps_the_connection() {
        let addr = PeerAddr::Loopback(3);
        let mut c = Client::connected(addr, 7, 2.5);
        c.state = ClientState::Active;
        c.put_in_server = true;
        c.unreliable.push(1);
        c.choke_count = 4;
        c.bad_moves = 2;
        c.delta_seq = Some(9);
        c.clear_time = 11.0;
        c.last_heard = 9.5;
        // One reliable message in flight, one queued.
        c.chan.write_reliable(&[1, 2, 3]);
        c.chan.build_packet(&[]);
        c.chan.write_reliable(&[4]);
        assert!(c.chan.pending_reliable_bytes() > 0);
        let outgoing = c.chan.outgoing_sequence;

        c.restart_signon(10.0);
        assert_eq!(c.state, ClientState::Signon(SignonStage::AwaitNew));
        assert_eq!((c.signon_since, c.connected_at), (10.0, 2.5));
        assert!(!c.put_in_server);
        assert!(c.unreliable.is_empty());
        assert_eq!((c.choke_count, c.bad_moves, c.delta_seq), (0, 0, None));
        assert_eq!(c.chan.pending_reliable_bytes(), 0);
        assert_eq!(c.chan.outgoing_sequence, outgoing);
        assert_eq!((c.addr, c.userid), (Some(addr), 7));
        assert_eq!((c.clear_time, c.last_heard), (11.0, 9.5));
    }
}
