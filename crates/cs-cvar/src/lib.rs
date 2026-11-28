//! Counter-Strike 1.6 CVar registry, command dispatcher, key bindings, and `config.cfg` persistence.

pub mod defaults;
pub mod parser;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::{BitAnd, BitOr};

pub const MAX_LOG_LINES: usize = 2000;
pub const MAX_HISTORY: usize = 200;
pub const MAX_WAIT_QUEUE: usize = 1024;

/// A command waiting in the command buffer: `(tokens, alias depth, raw argument text)`. The raw
/// text is `Cmd_Args`: what followed the command name exactly as typed, quotes included.
type PendingCmd = (Vec<String>, usize, Option<String>);

/// Held input commands the client registers (`+attack` ... `-attack`, client.dll `IN_*` /
/// `KB_*` command table plus the `+voicerecord` / `+commandmenu` pair). Only these produce an
/// [`EngineAction::ActionInput`]; any other `+x` / `-x` is an ordinary (usually unknown) command.
const HOLD_ACTIONS: &[&str] = &[
    "attack",
    "attack2",
    "use",
    "jump",
    "duck",
    "forward",
    "back",
    "left",
    "right",
    "lookup",
    "lookdown",
    "strafe",
    "moveleft",
    "moveright",
    "moveup",
    "movedown",
    "speed",
    "klook",
    "mlook",
    "jlook",
    "reload",
    "alt1",
    "score",
    "showscores",
    "graph",
    "break",
    "commandmenu",
    "voicerecord",
    "campitchup",
    "campitchdown",
    "camyawleft",
    "camyawright",
    "camin",
    "camout",
    "cammousemove",
    "camdistance",
];

/// Whether `name` (without the `+` / `-` prefix) is a registered held-input command.
fn is_hold_action(name: &str) -> bool {
    HOLD_ACTIONS.contains(&name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CVarFlags(u32);

impl CVarFlags {
    pub const NONE: Self = Self(0);
    pub const ARCHIVE: Self = Self(1 << 0);
    pub const USERINFO: Self = Self(1 << 1);
    pub const SERVER: Self = Self(1 << 2);
    pub const EXTDLL: Self = Self(1 << 3);
    pub const CLIENTDLL: Self = Self(1 << 4);
    /// Password/secret server cvar: A2S_RULES reports "1" when non-empty/non-zero, else "0" (`FCVAR_PROTECTED`).
    pub const PROTECTED: Self = Self(1 << 5);
    /// Multiplayer-locked cvar (`FCVAR_SPONLY`).
    pub const SPONLY: Self = Self(1 << 6);
    /// Printable ASCII only (`FCVAR_PRINTABLEONLY`).
    pub const PRINTABLEONLY: Self = Self(1 << 7);
    /// Changes not written to server log (`FCVAR_UNLOGGED`).
    pub const UNLOGGED: Self = Self(1 << 8);
    /// Strip leading and trailing whitespace (`FCVAR_NOEXTRAWHITESPACE`).
    pub const NOEXTRAWHITESPACE: Self = Self(1 << 9);
    /// Require `sv_cheats 1` unless changed locally (`FCVAR_CHEAT` parity).
    pub const CHEAT: Self = Self(1 << 10);
    /// Replicated to clients.
    pub const REPLICATED: Self = Self(1 << 11);
    /// Privileged engine/client cvar (`FCVAR_PRIVILEGED`, `hw.dll:0x400`): servers may not mutate via `svc_stufftext`.
    pub const PRIVILEGED: Self = Self(1 << 12);
    /// Filterable client cvar (`FCVAR_FILTERABLE`, `hw.dll:0x800`): blocked from `svc_stufftext` when `cl_filterstuffcmd > 0`.
    pub const FILTERABLE: Self = Self(1 << 13);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }
}

impl BitOr for CVarFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitAnd for CVarFlags {
    type Output = Self;
    fn bitand(self, rhs: Self) -> Self {
        Self(self.0 & rhs.0)
    }
}

#[derive(Debug, Clone)]
pub struct CVar {
    pub name: String,
    pub value: String,
    pub default_value: String,
    pub flags: CVarFlags,
    pub description: String,
}

impl CVar {
    pub fn as_f32(&self) -> f32 {
        self.value
            .trim()
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0)
    }

    pub fn as_i32(&self) -> i32 {
        self.value
            .trim()
            .parse::<i32>()
            .or_else(|_| {
                self.value
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(|f| f as i32)
                    .ok_or(())
            })
            .unwrap_or(0)
    }

    pub fn as_bool(&self) -> bool {
        let v = self.value.trim();
        v == "1" || v.eq_ignore_ascii_case("true") || self.as_f32() != 0.0
    }

    /// Value reported in public `A2S_RULES` replies (`FCVAR_PROTECTED` returns `"1"` if set
    /// and non-zero, `"0"` otherwise, `rehlds/common/cvardef.h:27`).
    pub fn public_rules_value(&self) -> String {
        if self.flags.contains(CVarFlags::PROTECTED) {
            let v = self.value.trim();
            if v.is_empty() || v == "0" {
                "0".to_string()
            } else {
                "1".to_string()
            }
        } else {
            self.value.clone()
        }
    }
}

/// Context for enforcing GoldSrc `FCVAR_SPONLY`, `FCVAR_CHEAT`, `FCVAR_PRINTABLEONLY`, and
/// `FCVAR_NOEXTRAWHITESPACE` rules when changing a CVar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CvarSetContext {
    pub multiplayer: bool,
    pub cheats_enabled: bool,
    pub trusted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Command,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct ConsoleLine {
    pub level: LogLevel,
    pub text: String,
}

/// High-level actions emitted by console commands for the client/server runtime to execute.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineAction {
    LoadMap(String),
    Disconnect,
    Quit,
    /// `quit prompt`: ask for confirmation (GameUI `QuitConfirmation`) before quitting.
    QuitPrompt,
    ExecFile(String),
    WriteConfig,
    ToggleConsole,
    ToggleMenu,
    ToggleNoclip,
    SetPos([f32; 3]),
    GetPos,
    Status,
    Connect(String),
    Screenshot(Option<String>),
    OpenBuyMenu,
    OpenBuyEquipMenu,
    BuyItem(String),
    ChooseTeam,
    GiveWeapon(String),
    ToggleGod,
    Suicide,
    RestartRound,
    BotAdd(Option<String>),
    BotKick,
    Say {
        team_only: bool,
        text: String,
    },
    OpenChat {
        team_only: bool,
    },
    DropWeapon,
    LastInv,
    InvNext,
    InvPrev,
    SelectSlot(u8),
    ToggleNightVision,
    OpenRadio(u8),
    /// `impulse <n>`: sent with the next usercmd (100 flashlight, 201 spray).
    Impulse(u8),
    /// `mp3 <play|loop|playfile|loopfile|stop|pause|resume> [file]`.
    Mp3Command(Vec<String>),
    /// `cd <play|loop|stop|off|pause|resume> [track]`.
    CdCommand(Vec<String>),
    /// `httpstop`: abandons running HTTP FastDL transfers.
    HttpStop,
    /// `play <file>` / `playvol <file> <vol>`.
    PlaySound {
        sample: String,
        volume: f32,
    },
    /// `spk <sentence>` / `speak <sentence>`.
    SpeakSentence(String),
    /// `stopsound`.
    StopSound,
    /// `adjust_crosshair` [color_index].
    AdjustCrosshair(Option<u8>),
    /// `togglescores`.
    ToggleScores,
    /// `playerlist`: opens VGUI2 PlayerListDialog (mute players).
    OpenPlayerList,
    /// `viewdemo` / `playdemo` [path]: opens VGUI2 DemoPlayerDialog.
    OpenDemoPlayer(Option<String>),
    /// `spec_mode <Main Mode> [<Inset Mode>]`: raw arguments, parsed like `client.dll` (`0x10058380`).
    SpecMode(Vec<String>),
    /// `spec_toggleinset`: step the spectator picture-in-picture inset (`0x100586c0`).
    SpecToggleInset,
    /// `spec_menu <0|1>`: open or close spectator bottom controls.
    SpecMenu(i32),
    /// `record <name>`: start recording a GoldSrc `.dem` demo file.
    RecordDemo(String),
    /// `stop` / `stopdemo`: finish recording/playing the current demo.
    StopDemo,
    /// `playdemo <name>`: start headless/client playback of a `.dem` demo.
    PlayDemo(String),
    /// `timedemo <name>`: benchmark playback of a `.dem` file.
    TimeDemo(String),
    /// `dem_jump <seconds>` (DemoPlayer module): seek to the time, then pause.
    DemoJump(f64),
    /// `dem_forcehltv <0|1>` (DemoPlayer module): force HLTV-style playback of the demo.
    DemoForceHltv(bool),
    /// `dem_start` (DemoPlayer module): back to the start of the demo.
    DemoStart,
    /// `dem_save <filename>` (DemoPlayer module): write the viewed demo to a file.
    DemoSave(String),
    /// `rcon <cmd>`: execute an RCON command against `rcon_address` / active server.
    RconCommand(String),
    /// `setmaster <add|remove|enable|disable|list> [ip:port]`.
    SetMaster(Vec<String>),
    /// `force_centerview` / `centerview`: reset view pitch to 0.
    ForceCenterView,
    /// `condump [filename]`: dump console log to file.
    ConDump(Option<String>),
    /// `retry`: reconnect to the last server address.
    Retry,
    /// `reconnect`: reconnect to the current or last server.
    Reconnect,
    /// `restart` / `_restart`: reload current local map cleanly.
    RestartMap,
    /// `shutdownserver`: stop local server and return to menu.
    ShutdownServer,
    /// `fullupdate`: reset client delta sequence and request uncompressed snapshot.
    FullUpdate,
    /// `dlfile <resource>`: request a file from the active server.
    DlFile(String),
    /// `showbriefing`: open map briefing / MOTD.
    ShowBriefing,
    /// `demos` / `startdemos` / `lastdemo`: demo playlist control.
    Demos {
        kind: String,
        args: Vec<String>,
    },
    /// `displaysoundlist`: print active mixer sound channels.
    DisplaySoundList,
    /// `mcache`: print cached studio/BSP models.
    MCache,
    /// `delta_stats`: print delta encoder statistics.
    DeltaStats,
    /// `delta_clear`: clear delta frame history.
    DeltaClear,
    /// `demo_timescale <0.1..4.0>`: set demo playback speed.
    DemoTimescale(f32),
    /// `demo_pause`: pause active demo playback.
    DemoPause,
    /// `demo_resume`: resume active demo playback.
    DemoResume,
    /// `demo_togglepause`: toggle demo playback pause.
    DemoTogglePause,
    /// `demo_goto <seconds>`: seek active demo playback to timestamp.
    DemoGoto(f64),
    /// `voice_scale_player <slot> <0.0..2.0>`: set per-player voice gain multiplier.
    VoiceScalePlayer {
        slot: u8,
        scale: f32,
    },
    /// Server/admin console command (`maps`, `version`, `ping`, `stats`, `user`, etc.).
    ServerCmd(Vec<String>),
    ActionInput {
        name: String,
        pressed: bool,
    },
    /// A command the console does not know, handed on while the client is connected
    /// ([`CVarRegistry::set_forward_unknown`]): the shell sends the line to the server
    /// (`jointeam`, `menuselect`, `radio1` and the rest of the game's own commands).
    Forward(Vec<String>),
}

const KNOWN_COMMANDS: &[(&str, &str)] = &[
    ("echo", "Print text to the console"),
    ("exec", "Execute a .cfg script file"),
    ("bind", "Bind a key to a command"),
    ("bindtoggle", "Bind a key to toggle a CVar between 0 and 1"),
    ("unbind", "Remove a key binding"),
    ("unbindall", "Remove all key bindings"),
    ("alias", "Define a command alias"),
    ("wait", "Defer remaining commands in buffer to next frame"),
    ("toggle", "Toggle a CVar between 0 and 1 (or cycle values)"),
    ("incrementvar", "Add a delta to a CVar within [min, max]"),
    ("multvar", "Multiply a CVar by a factor within [min, max]"),
    ("condump", "Save console text buffer to condump000.txt"),
    ("cvarlist", "List registered CVars (optional prefix filter)"),
    ("cmdlist", "List available console commands"),
    ("find", "Search commands and CVars by substring"),
    ("clear", "Clear console output"),
    ("help", "Show brief console usage help"),
    ("map", "Load a BSP map (e.g. map de_dust2)"),
    ("changelevel", "Change current map (alias for map)"),
    ("changelevel2", "Change current map in multiplayer"),
    (
        "disconnect",
        "Disconnect from current map/server to main menu",
    ),
    ("retry", "Reconnect to the last server address"),
    ("reconnect", "Reconnect to the current/last server"),
    ("restart", "Restart current local map"),
    ("_restart", "Restart current local map"),
    ("shutdownserver", "Stop local server and disconnect to menu"),
    ("fullupdate", "Force full uncompressed entity snapshot"),
    (
        "dlfile",
        "Download a resource file from the connected server",
    ),
    ("showbriefing", "Display map briefing / MOTD window"),
    ("demos", "Cycle/play queued demo playlist"),
    ("startdemos", "Start playing a list of demos"),
    ("lastdemo", "Replay the most recently played demo"),
    ("displaysoundlist", "Print active audio mixer channels"),
    ("mcache", "Print precached/loaded models"),
    ("delta_stats", "Print delta compression statistics"),
    ("delta_clear", "Reset delta compression baseline cache"),
    ("quit", "Exit the game"),
    ("exit", "Exit the game"),
    ("status", "Show current engine / map status"),
    ("version", "Show engine build and Protocol 48 version"),
    (
        "maps",
        "List available BSP maps (optional substring filter)",
    ),
    ("ping", "Show connected clients and ping"),
    ("stats", "Show server/engine CPU and tick stats"),
    ("stat", "Show server/engine CPU and tick stats"),
    ("users", "List connected users"),
    ("user", "Show sanitized userinfo for a player"),
    ("serverinfo", "Show server info string"),
    ("localinfo", "Show or set server localinfo key-value store"),
    ("showinfo", "Show serverinfo / localinfo entry"),
    ("fullinfo", "Send complete userinfo string to server"),
    ("setinfo", "Show or update a userinfo key"),
    ("dropclient", "Disconnect a client slot from server"),
    ("kick", "Kick a client from server"),
    ("banid", "Ban a Steam/Auth ID"),
    ("removeid", "Remove a Steam/Auth ID ban"),
    ("listid", "List banned Steam/Auth IDs"),
    ("writeid", "Write banned IDs to bannedcfgfile"),
    ("addip", "Ban an IP address"),
    ("removeip", "Remove an IP ban"),
    ("listip", "List banned IP addresses"),
    ("writeip", "Write banned IPs to listipcfgfile"),
    ("log", "Toggle server logging (on/off)"),
    ("logaddress", "Set remote UDP log target"),
    ("logaddress_add", "Add remote UDP log target"),
    ("logaddress_del", "Remove remote UDP log target"),
    ("pause", "Toggle server pause"),
    ("setpause", "Pause the server"),
    ("unpause", "Unpause the server"),
    ("resetrcon", "Reset RCON failure counters and IP bans"),
    ("motd", "Print message of the day"),
    ("motd_write", "Write message of the day to motdfile"),
    ("tell", "Send a private message to a player"),
    ("noclip", "Toggle free-camera flight mode"),
    (
        "notarget",
        "Toggle FL_NOTARGET (bots ignore player, requires sv_cheats 1)",
    ),
    (
        "fly",
        "Toggle MOVETYPE_FLY flight mode (requires sv_cheats 1)",
    ),
    ("setpos", "Teleport camera/player to X Y Z"),
    ("getpos", "Print current position and view angles"),
    ("writecfg", "Save archived CVars and binds to config.cfg"),
    ("connect", "Connect to a server ip:port"),
    ("screenshot", "Save a PNG screenshot of the current frame"),
    (
        "snapshot",
        "Save a screenshot to <map>NNNN.bmp in the game directory",
    ),
    ("buy", "Open the weapon buy menu (or buy <item>)"),
    ("buyequip", "Open the equipment buy menu"),
    ("buyammo1", "Buy one primary ammo clip"),
    ("buyammo2", "Buy one secondary ammo clip"),
    ("autobuy", "Execute autobuy equipment purchase"),
    ("rebuy", "Rebuy previous round equipment"),
    ("cl_autobuy", "Execute autobuy equipment purchase"),
    ("cl_rebuy", "Rebuy previous round equipment"),
    ("cl_setautobuy", "Configure autobuy priority item list"),
    ("cl_setrebuy", "Configure rebuy priority category list"),
    (
        "stuffcmds",
        "Execute queued startup command-line statements",
    ),
    ("chooseteam", "Open team selection menu"),
    ("give", "Give a weapon directly (e.g. give ak47)"),
    ("god", "Toggle invulnerability"),
    ("kill", "Commit suicide"),
    ("sv_restart", "Restart the match and reset scores"),
    ("bot_add", "Add a bot to the smaller team"),
    ("bot_add_t", "Add a Terrorist bot"),
    ("bot_add_ct", "Add a Counter-Terrorist bot"),
    ("bot_kick", "Kick all bots from the server"),
    ("say", "Send a chat message"),
    ("say_team", "Send a team chat message"),
    ("messagemode", "Open global chat input"),
    ("messagemode2", "Open team chat input"),
    ("drop", "Drop currently held weapon"),
    ("lastinv", "Switch to previously held weapon"),
    ("invnext", "Select next weapon in inventory"),
    ("invprev", "Select previous weapon in inventory"),
    ("drawradar", "Show the radar"),
    ("hideradar", "Hide the radar"),
    (
        "+nvgadjust",
        "Brighten the night vision overlay by 10 (max 220)",
    ),
    ("-nvgadjust", "Dim the night vision overlay by 10 (min 30)"),
    ("sizeup", "Increase the view size by 10"),
    ("sizedown", "Decrease the view size by 10"),
    ("slot1", "Select weapon slot 1"),
    ("slot2", "Select weapon slot 2"),
    ("slot3", "Select weapon slot 3"),
    ("slot4", "Select weapon slot 4"),
    ("slot5", "Select weapon slot 5"),
    ("slot6", "Select menu item 6"),
    ("slot7", "Select menu item 7"),
    ("slot8", "Select menu item 8"),
    ("slot9", "Select menu item 9"),
    ("slot10", "Select menu item 10 / close menu"),
    ("nightvision", "Toggle night vision goggles"),
    ("radio1", "Open standard radio menu"),
    ("radio2", "Open group radio menu"),
    ("radio3", "Open report radio menu"),
    (
        "impulse",
        "Send impulse command (100=flashlight, 201=spray)",
    ),
    (
        "mp3",
        "Control MP3 background music playback (play/loop/playfile/loopfile/stop/pause/resume)",
    ),
    (
        "cd",
        "Control CD/soundtrack track playback (play/loop/stop/off/pause/resume)",
    ),
    ("httpstop", "Stop HTTP FastDL downloads"),
    ("play", "Play a sound effect locally"),
    ("playvol", "Play a sound effect locally at specified volume"),
    ("spk", "Speak a sentences.txt / VOX phrase locally"),
    ("speak", "Speak a sentences.txt / VOX phrase locally"),
    ("stopsound", "Stop all active sounds"),
    ("soundfade", "Fade audio volume over time"),
    ("+attack", "Primary attack while held"),
    ("-attack", "Release primary attack"),
    ("+attack2", "Secondary attack while held"),
    ("-attack2", "Release secondary attack"),
    ("+forward", "Move forward while held"),
    ("-forward", "Stop moving forward"),
    ("+back", "Move backward while held"),
    ("-back", "Stop moving backward"),
    ("+moveleft", "Strafe left while held"),
    ("-moveleft", "Stop strafing left"),
    ("+moveright", "Strafe right while held"),
    ("-moveright", "Stop strafing right"),
    ("+moveup", "Swim/move upward while held"),
    ("-moveup", "Stop moving upward"),
    ("+movedown", "Swim/move downward while held"),
    ("-movedown", "Stop moving downward"),
    ("+left", "Turn view left while held"),
    ("-left", "Stop turning left"),
    ("+right", "Turn view right while held"),
    ("-right", "Stop turning right"),
    ("+lookup", "Pitch view up while held"),
    ("-lookup", "Stop pitching up"),
    ("+lookdown", "Pitch view down while held"),
    ("-lookdown", "Stop pitching down"),
    ("+strafe", "Mouse X strafes instead of turning while held"),
    ("-strafe", "Stop mouse strafe mode"),
    ("+klook", "Forward/back keys look up/down while held"),
    ("-klook", "Stop keyboard look mode"),
    ("+mlook", "Enable mouse look while held"),
    ("-mlook", "Disable mouse look"),
    ("+jlook", "Enable joystick look while held"),
    ("-jlook", "Disable joystick look"),
    ("+jump", "Jump while held"),
    ("-jump", "Release jump"),
    ("+duck", "Crouch while held"),
    ("-duck", "Release crouch"),
    ("+speed", "Walk slowly while held"),
    ("-speed", "Release walk"),
    ("+reload", "Reload weapon while held"),
    ("-reload", "Release reload"),
    ("+use", "Use entity/bomb/hostage while held"),
    ("-use", "Release use"),
    ("+showscores", "Show scoreboard while held"),
    ("-showscores", "Hide scoreboard"),
    ("+graph", "Show net_graph while held"),
    ("-graph", "Hide net_graph"),
    ("+voicerecord", "Transmit microphone voice while held"),
    ("-voicerecord", "Stop transmitting microphone voice"),
    ("+commandmenu", "Show CS 1.6 VGUI2 command menu while held"),
    ("-commandmenu", "Hide CS 1.6 VGUI2 command menu"),
    ("force_centerview", "Center view pitch to horizon"),
    ("centerview", "Center view pitch to horizon"),
    ("adjust_crosshair", "Cycle or set CS 1.6 crosshair color"),
    ("togglescores", "Toggle the multiplayer scoreboard"),
    ("playerlist", "Open the mute player list dialog"),
    ("viewdemo", "Open the VGUI2 demo playback transport dialog"),
    ("playdemo", "Play a recorded demo file"),
    ("record", "Start recording a GoldSrc .dem demo file"),
    ("stop", "Stop recording the active demo file"),
    ("stopdemo", "Stop recording or playing the active demo file"),
    ("timedemo", "Benchmark playback of a .dem demo file"),
    ("dem_jump", "Jump to a time (seconds) in the viewed demo"),
    (
        "dem_forcehltv",
        "Force HLTV-style playback of the viewed demo",
    ),
    ("dem_pause", "Pause or resume the viewed demo"),
    ("dem_speed", "Set the replay speed of the viewed demo"),
    ("dem_start", "Jump back to the start of the viewed demo"),
    ("dem_save", "Save the viewed demo to a file"),
    ("rcon", "Send an RCON command to a remote server"),
    ("setmaster", "Configure master server endpoints"),
    ("spec_mode", "Switch spectator camera mode"),
    (
        "spec_toggleinset",
        "Step the spectator picture-in-picture inset",
    ),
    ("spec_menu", "Show or hide spectator menu bar"),
    (
        "thirdperson",
        "Switch to the third-person camera (single-player only)",
    ),
    ("firstperson", "Switch back to the first-person view"),
    ("toggleconsole", "Open or close the developer console"),
    ("cancelselect", "Toggle pause menu"),
    ("new", "Protocol 48 signon stage 1 command"),
    ("sendres", "Protocol 48 signon resource request command"),
    ("spawn", "Protocol 48 signon spawn command"),
    ("sendents", "Protocol 48 signon entity request command"),
    ("heartbeat", "Send master server heartbeat"),
    ("reload", "Reload current map / save"),
    ("hostage_stop", "Toggle hostage movement freeze"),
    ("key_rotate", "[compat] Legacy key rotation toggle"),
    ("viewframe", "[compat] Debug viewmodel frame"),
    ("viewmodel", "[compat] Debug viewmodel"),
    ("viewnext", "[compat] Cycle debug viewmodel"),
    ("viewprev", "[compat] Cycle debug viewmodel"),
    ("_set_vid_level", "[compat] Video level helper"),
    ("_setaddons_folder", "[compat] Addons folder helper"),
    ("_setgamedir", "[compat] Game directory helper"),
    ("_sethdmodels", "[compat] HD models helper"),
    ("_setrenderer", "[compat] Renderer helper"),
    ("_setvideomode", "[compat] Video mode helper"),
    (
        "rethrow",
        "Re-throw last thrown grenade (requires sv_cheats 1)",
    ),
    (
        "sv_rethrow_last_grenade",
        "Re-throw last thrown grenade (requires sv_cheats 1)",
    ),
    (
        "give_all",
        "Give full armor, defuser, grenades, and full ammo (requires sv_cheats 1)",
    ),
    (
        "ammo_full",
        "Refill primary and secondary reserve ammo (requires sv_cheats 1)",
    ),
    (
        "demo_timescale",
        "Set demo playback speed multiplier (0.1..4.0)",
    ),
    ("demo_pause", "Pause active demo playback"),
    ("demo_resume", "Resume active demo playback"),
    ("demo_togglepause", "Toggle active demo playback pause"),
    (
        "demo_goto",
        "Seek active demo playback to timestamp in seconds",
    ),
    (
        "voice_scale_player",
        "Set per-player incoming voice gain multiplier (<slot> <0.0..2.0>)",
    ),
    (
        "cfg_diff",
        "Print only CVars whose value differs from the vanilla CS 1.6 default",
    ),
    (
        "differences",
        "Print only CVars whose value differs from the vanilla CS 1.6 default",
    ),
    (
        "lo3",
        "Run competitive Live on Three (3-restart) scrim sequence",
    ),
    (
        "mp_live_on_three",
        "Run competitive Live on Three (3-restart) scrim sequence",
    ),
    (
        "cp",
        "Save a KZ checkpoint on solid ground (requires sv_kz_mode 1)",
    ),
    (
        "tp",
        "Teleport to latest KZ checkpoint (requires sv_kz_mode 1)",
    ),
    (
        "gocheck",
        "Teleport to latest KZ checkpoint (requires sv_kz_mode 1)",
    ),
    (
        "prevcp",
        "Step back to previous KZ checkpoint (requires sv_kz_mode 1)",
    ),
    (
        "stuck",
        "Step back to previous KZ checkpoint (requires sv_kz_mode 1)",
    ),
    (
        "start",
        "Teleport to KZ run start and reset timer (requires sv_kz_mode 1)",
    ),
    (
        "reset",
        "Reset KZ timer and checkpoints (requires sv_kz_mode 1)",
    ),
    (
        "mod_list",
        "List loaded polyglot server plugins (WASM, Python, AMXX)",
    ),
    (
        "amx_plugins",
        "List loaded polyglot server plugins (AMX Mod X alias)",
    ),
    ("mod_pause", "Pause a loaded server plugin by ID"),
    ("mod_unpause", "Resume a paused server plugin by ID"),
    (
        "mod_reload",
        "Hot-reload one server plugin or 'all' from disk",
    ),
    ("mod_unload", "Unload a server plugin by ID"),
    (
        "mod_stats",
        "Show live per-plugin CPU/memory resource monitor (resmon)",
    ),
];

/// Commands that never go to a server, even when the console does not know them: the rcon and
/// server passwords (sent in clear text they would leak), the client's own configuration and
/// connection commands.
pub const NEVER_FORWARDED: &[&str] = &[
    "rcon",
    "rcon_password",
    "rcon_address",
    "password",
    "sv_password",
    "bind",
    "unbind",
    "unbindall",
    "alias",
    "exec",
    "writecfg",
    "config",
    "connect",
    "quit",
    "exit",
    "disconnect",
    "map",
    "changelevel",
];

/// A single live autocomplete suggestion entry for `CGameConsoleDialog`'s `m_pCompletionList`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionEntry {
    /// Text inserted into the console input entry when selected.
    pub fill: String,
    /// Formatted popup row (`<cvar> = "<val>" (def. "<def>")` or `<cmd>` / `map <bsp>`).
    pub display: String,
    /// `true` when this entry is a registered CVar.
    pub is_cvar: bool,
}

/// Whether a command (lowercase) must stay local.
pub fn is_never_forwarded(cmd: &str) -> bool {
    NEVER_FORWARDED.contains(&cmd)
}

pub struct CVarRegistry {
    vars: BTreeMap<String, CVar>,
    binds: BTreeMap<String, String>,
    aliases: HashMap<String, String>,
    /// Local `setinfo` entries (`_vgui_menus`, `_ah`, `_pw`, ...) persisted in `config.cfg`
    /// (`hw.dll` `Setinfo_f` `0x101cf480` & `Info_WriteVars` `0x101d3ef0`).
    setinfo: BTreeMap<String, String>,
    log: VecDeque<ConsoleLine>,
    history: VecDeque<String>,
    dirty: bool,
    forward_unknown: bool,
    userinfo_dirty: BTreeSet<String>,
    server_dirty: BTreeSet<String>,
    wait_frames: u32,
    wait_queue: VecDeque<PendingCmd>,
    /// `Cmd_Args` of the command being executed (see [`PendingCmd`]); `None` outside one.
    cur_raw_args: Option<String>,
    /// Context the host sets for console assignments (`multiplayer`, `cheats_enabled`).
    exec_context: CvarSetContext,
    /// `CHudNightVision` brightness global (client.dll 0x1011bba8), moved by `+nvgadjust` /
    /// `-nvgadjust`; zero until the first adjustment, like the retail `.bss` value.
    nvg_adjust: i32,
    /// `CHudRadar` enable byte (client.dll `this+128`, set by `drawradar` / `hideradar`); the radar
    /// is only drawn while it is `1`, and `1` after `Init`.
    radar_visible: bool,
}

/// `CHudNightVision` overlay alpha after `Init` / `Reset` (client.dll `this+24 = 110`).
pub const NVG_ALPHA_DEFAULT: i32 = 110;

impl Default for CVarRegistry {
    fn default() -> Self {
        Self::new_with_defaults()
    }
}

impl CVarRegistry {
    pub fn new_empty() -> Self {
        Self {
            vars: BTreeMap::new(),
            binds: BTreeMap::new(),
            aliases: HashMap::new(),
            setinfo: BTreeMap::new(),
            log: VecDeque::with_capacity(256),
            history: VecDeque::with_capacity(MAX_HISTORY),
            dirty: false,
            forward_unknown: false,
            userinfo_dirty: BTreeSet::new(),
            server_dirty: BTreeSet::new(),
            wait_frames: 0,
            wait_queue: VecDeque::new(),
            cur_raw_args: None,
            exec_context: CvarSetContext::default(),
            nvg_adjust: NVG_ALPHA_DEFAULT,
            radar_visible: true,
        }
    }

    /// Alpha (`30..=220`, default 110) of the green night-vision overlay (`FillRGBA 50,225,50`).
    pub fn nvg_adjust(&self) -> i32 {
        self.nvg_adjust
    }

    /// `CHudNightVision::Reset` (every `ResetHUD`): the overlay alpha goes back to 110.
    pub fn reset_nvg_adjust(&mut self) {
        self.nvg_adjust = NVG_ALPHA_DEFAULT;
    }

    /// Whether the radar is enabled (`drawradar` / `hideradar`).
    pub fn radar_visible(&self) -> bool {
        self.radar_visible
    }

    /// While set, a command nobody knows becomes [`EngineAction::Forward`] instead of an
    /// "Unknown command" warning: a connected client sends it to the server.
    pub fn set_forward_unknown(&mut self, forward: bool) {
        self.forward_unknown = forward;
    }

    pub fn new_with_defaults() -> Self {
        let mut reg = Self::new_empty();
        defaults::register_default_cvars(&mut reg);
        defaults::register_default_binds(&mut reg);
        // Retail `cstrike/config.cfg` ships with `setinfo "_ah" "1"` (and `setinfo "_vgui_menus" "1"`,
        // backed by the registered `_vgui_menus` USERINFO|ARCHIVE CVar so `self.setinfo` never
        // duplicates or drifts from registered CVars, matching `hw.dll:0x101d3f7c` `Info_WriteVars`).
        reg.setinfo.insert("_ah".to_string(), "1".to_string());
        reg.dirty = false;
        reg
    }

    pub fn register(
        &mut self,
        name: &str,
        default_value: &str,
        flags: CVarFlags,
        description: &str,
    ) {
        let key = name.to_ascii_lowercase();
        self.vars.insert(
            key.clone(),
            CVar {
                name: key,
                value: default_value.to_string(),
                default_value: default_value.to_string(),
                flags,
                description: description.to_string(),
            },
        );
    }

    pub fn get(&self, name: &str) -> Option<&CVar> {
        self.vars.get(&name.to_ascii_lowercase())
    }

    pub fn get_str(&self, name: &str) -> &str {
        self.get(name).map(|c| c.value.as_str()).unwrap_or("")
    }

    pub fn get_f32(&self, name: &str) -> f32 {
        self.get(name).map(CVar::as_f32).unwrap_or(0.0)
    }

    pub fn get_i32(&self, name: &str) -> i32 {
        self.get(name).map(CVar::as_i32).unwrap_or(0)
    }

    pub fn get_bool(&self, name: &str) -> bool {
        self.get(name).map(CVar::as_bool).unwrap_or(false)
    }

    pub fn set(&mut self, name: &str, value: impl Into<String>) -> bool {
        let key = name.to_ascii_lowercase();
        let value = value.into();
        let changed = if let Some(cvar) = self.vars.get_mut(&key) {
            if cvar.value != value {
                cvar.value = value.clone();
                if cvar.flags.contains(CVarFlags::ARCHIVE) {
                    self.dirty = true;
                }
                if cvar.flags.contains(CVarFlags::USERINFO) {
                    self.userinfo_dirty.insert(key.clone());
                }
                if cvar.flags.contains(CVarFlags::SERVER) {
                    self.server_dirty.insert(key.clone());
                }
            }
            true
        } else {
            false
        };
        if changed {
            const MIRRORS: &[(&str, &str)] = &[
                ("cl_autowepswitch", "_cl_autowepswitch"),
                ("_cl_autowepswitch", "cl_autowepswitch"),
                ("cl_allow_download", "cl_allowdownload"),
                ("cl_allowdownload", "cl_allow_download"),
                ("cl_allow_upload", "cl_allowupload"),
                ("cl_allowupload", "cl_allow_upload"),
            ];
            for &(src, dst) in MIRRORS {
                if key == src
                    && let Some(peer) = self.vars.get_mut(dst)
                    && peer.value != value
                {
                    peer.value = value.clone();
                    if peer.flags.contains(CVarFlags::ARCHIVE) {
                        self.dirty = true;
                    }
                    if peer.flags.contains(CVarFlags::USERINFO) {
                        self.userinfo_dirty.insert(dst.to_string());
                    }
                    if peer.flags.contains(CVarFlags::SERVER) {
                        self.server_dirty.insert(dst.to_string());
                    }
                }
            }
        }
        changed
    }

    /// Local non-CVar `setinfo` entries persisted in `config.cfg` (`_ah`, `_pw`, ...).
    /// Registered `FCVAR_USERINFO` CVars live exclusively in `self.vars` so `set()` and
    /// `set_setinfo()` can never drift (`hw.dll:0x101d3f7c` `Info_WriteVars`).
    pub fn setinfo(&self) -> &BTreeMap<String, String> {
        &self.setinfo
    }

    /// Reads a local `setinfo` entry (checking any registered `FCVAR_USERINFO` CVar first so
    /// direct CVar assignments like `name Alice` are never shadowed by stale `setinfo` entries).
    pub fn get_setinfo(&self, key: &str) -> Option<&str> {
        let lower = key.to_ascii_lowercase();
        if let Some(cvar) = self.vars.get(&lower)
            && cvar.flags.contains(CVarFlags::USERINFO)
        {
            return (!cvar.value.is_empty()).then_some(cvar.value.as_str());
        }
        self.setinfo.get(&lower).map(String::as_str)
    }

    /// Updates or removes a local `setinfo` key (`hw.dll` `Setinfo_f` `0x101cf480`).
    /// Registered `FCVAR_USERINFO` CVars (e.g. `name`, `rate`, `model`, `_vgui_menus`) are
    /// routed exclusively through `self.set()` and kept out of `self.setinfo` so CVar updates
    /// and `serialize_config()` stay 1-to-1 with retail `Info_WriteVars`.
    pub fn set_setinfo(&mut self, key: &str, value: &str) -> bool {
        let lower = key.trim().to_ascii_lowercase();
        if lower.is_empty()
            || lower.starts_with('*')
            || lower.contains(['\\', '"'])
            || value.contains(['\\', '"'])
        {
            return false;
        }
        if self
            .vars
            .get(&lower)
            .is_some_and(|c| c.flags.contains(CVarFlags::USERINFO))
        {
            self.setinfo.remove(&lower);
            self.set(&lower, value);
            return true;
        }
        if value.is_empty() {
            if self.setinfo.remove(&lower).is_some() {
                self.dirty = true;
                self.userinfo_dirty.insert(lower);
            }
            return true;
        }
        let changed = self.setinfo.get(&lower).map(String::as_str) != Some(value);
        self.setinfo.insert(lower.clone(), value.to_string());
        if changed {
            self.dirty = true;
            self.userinfo_dirty.insert(lower);
        }
        true
    }

    /// Drains `FCVAR_USERINFO` CVars and local `setinfo` keys modified since the last call as
    /// `(name, value)` pairs.
    pub fn take_dirty_userinfo(&mut self) -> Vec<(String, String)> {
        let keys: Vec<String> = std::mem::take(&mut self.userinfo_dirty)
            .into_iter()
            .collect();
        keys.into_iter()
            .map(|k| {
                let val = self
                    .vars
                    .get(&k)
                    .filter(|c| c.flags.contains(CVarFlags::USERINFO))
                    .map(|c| c.value.clone())
                    .or_else(|| self.setinfo.get(&k).cloned())
                    .unwrap_or_default();
                (k, val)
            })
            .collect()
    }

    /// Drains `FCVAR_SERVER` CVars modified since the last call as `(name, value)` pairs.
    pub fn take_dirty_server(&mut self) -> Vec<(String, String)> {
        let keys: Vec<String> = std::mem::take(&mut self.server_dirty).into_iter().collect();
        keys.into_iter()
            .filter_map(|k| self.vars.get(&k).map(|c| (k, c.value.clone())))
            .collect()
    }

    /// Returns `(name, current_value, default_value)` for every CVar whose value differs from its
    /// registered vanilla default (`cfg_diff`).
    pub fn diff_default_cvars(&self) -> Vec<(&str, &str, &str)> {
        self.vars
            .values()
            .filter(|c| c.value != c.default_value)
            .map(|c| (c.name.as_str(), c.value.as_str(), c.default_value.as_str()))
            .collect()
    }

    /// Returns all registered `FCVAR_USERINFO` CVars and local `setinfo` entries as `(name, value)` pairs.
    pub fn userinfo_vars(&self) -> impl Iterator<Item = (&str, &str)> {
        let cvar_iter = self
            .vars
            .values()
            .filter(|c| c.flags.contains(CVarFlags::USERINFO))
            .map(|c| (c.name.as_str(), c.value.as_str()));
        let setinfo_iter = self.setinfo.iter().filter_map(|(k, v)| {
            if self
                .vars
                .get(k)
                .is_some_and(|c| c.flags.contains(CVarFlags::USERINFO))
            {
                None
            } else {
                Some((k.as_str(), v.as_str()))
            }
        });
        cvar_iter.chain(setinfo_iter)
    }

    /// Whether `name` is blocked from mutation via `svc_stufftext` (`hw.dll` `Cvar_Command`
    /// `0x101bda50..0x101bdb0a`), using an explicit `filter_enabled` (`cl_filterstuffcmd > 0`) flag.
    pub fn is_privileged_for_stufftext_with_filter(
        &self,
        name: &str,
        filter_enabled: bool,
    ) -> bool {
        let key = name.to_ascii_lowercase();
        let Some(cvar) = self.vars.get(&key) else {
            return false;
        };
        if cvar.flags.contains(CVarFlags::PRIVILEGED) {
            return true;
        }
        if filter_enabled {
            if cvar.flags.contains(CVarFlags::FILTERABLE) {
                return true;
            }
            const PREFIXES: &[&str] = &["cl_", "gl_", "m_", "r_", "hud_"];
            if PREFIXES.iter().any(|p| key.starts_with(p)) {
                return true;
            }
        }
        false
    }

    /// Whether `name` is blocked from mutation via `svc_stufftext` (`hw.dll` `Cvar_Command`
    /// `0x101bda50..0x101bdb0a`): `FCVAR_PRIVILEGED` is always blocked; when `cl_filterstuffcmd > 0`,
    /// `FCVAR_FILTERABLE` and any `cl_`/`gl_`/`m_`/`r_`/`hud_` prefix are blocked as well.
    pub fn is_privileged_for_stufftext(&self, name: &str) -> bool {
        self.is_privileged_for_stufftext_with_filter(name, self.get_f32("cl_filterstuffcmd") > 0.0)
    }

    /// Attempts to change a CVar on behalf of an unprivileged `svc_stufftext` command, enforcing
    /// `FCVAR_PRIVILEGED` and `cl_filterstuffcmd` / `FCVAR_FILTERABLE` (`hw.dll:0x101bda50`) before
    /// applying the active console context.
    pub fn set_from_stufftext(&mut self, name: &str, value: &str) -> Result<bool, String> {
        let key = name.to_ascii_lowercase();
        if self.is_privileged_for_stufftext(&key) {
            return Err(format!("{key} is a privileged variable"));
        }
        let ctx = self.console_set_context();
        self.set_with_context(&key, value, ctx)
    }

    /// Sets a CVar while enforcing GoldSrc `SPONLY`, `CHEAT`, `PRINTABLEONLY`, and
    /// `NOEXTRAWHITESPACE` flags (`Cvar_Set2` / ReHLDS `cvar.cpp`).
    pub fn set_with_context(
        &mut self,
        name: &str,
        value: &str,
        ctx: CvarSetContext,
    ) -> Result<bool, String> {
        let key = name.to_ascii_lowercase();
        let Some(flags) = self.vars.get(&key).map(|c| c.flags) else {
            return Ok(false);
        };
        if !ctx.trusted {
            if flags.contains(CVarFlags::SPONLY) && ctx.multiplayer {
                return Err(format!("Can't set {key} in multiplayer"));
            }
            if flags.contains(CVarFlags::CHEAT) && !ctx.cheats_enabled {
                return Err(format!("Can't set {key} unless sv_cheats is 1"));
            }
        }
        let mut sanitized = if flags.contains(CVarFlags::PRINTABLEONLY) {
            value
                .chars()
                .filter(|&c| c >= ' ' && c != '\u{7F}')
                .collect::<String>()
        } else {
            value.to_string()
        };
        if flags.contains(CVarFlags::NOEXTRAWHITESPACE) {
            sanitized = sanitized.trim().to_string();
        }
        Ok(self.set(&key, sanitized))
    }

    /// Replaces the console set context (`multiplayer`, `cheats_enabled`). `trusted` is ignored:
    /// retail applies the multiplayer lock to every source of a console assignment, including
    /// config files (hw.dll `Cvar_Command`, 0x101bd970).
    pub fn set_exec_context(&mut self, ctx: CvarSetContext) {
        self.exec_context.multiplayer = ctx.multiplayer;
        self.exec_context.cheats_enabled = ctx.cheats_enabled;
    }

    /// The host-provided console set context.
    pub fn exec_context(&self) -> CvarSetContext {
        self.exec_context
    }

    /// Tells the registry whether the running game is multiplayer (`maxclients > 1`), which
    /// locks `FCVAR_SPONLY` cvars (`Can't set %s in multiplayer`).
    pub fn set_multiplayer(&mut self, multiplayer: bool) {
        self.exec_context.multiplayer = multiplayer;
    }

    /// The context applied to a console assignment right now. Cheats are allowed when the host
    /// says the running server has them on, or when the game is not multiplayer (an
    /// `FCVAR_CHEAT` cvar is only locked while connected to a server without cheats). The local
    /// `sv_cheats` value is deliberately NOT consulted: on a remote server it is just a cvar the
    /// player can type, not the server's setting.
    fn console_set_context(&self) -> CvarSetContext {
        CvarSetContext {
            multiplayer: self.exec_context.multiplayer,
            cheats_enabled: self.exec_context.cheats_enabled || !self.exec_context.multiplayer,
            trusted: false,
        }
    }

    /// A console assignment (`<cvar> <value>`, `toggle`, `incrementvar`, `multvar`): goes through
    /// [`Self::set_with_context`] and prints the refusal. Returns whether the cvar was set.
    fn console_set(&mut self, name: &str, value: String) -> bool {
        let ctx = self.console_set_context();
        match self.set_with_context(name, &value, ctx) {
            Ok(set) => set,
            Err(msg) => {
                self.warn(msg);
                false
            }
        }
    }

    pub fn vars(&self) -> &BTreeMap<String, CVar> {
        &self.vars
    }

    pub fn known_command_names() -> impl Iterator<Item = &'static str> {
        KNOWN_COMMANDS.iter().map(|(name, _)| *name)
    }

    pub fn binds(&self) -> &BTreeMap<String, String> {
        &self.binds
    }

    pub fn bind(&mut self, key: &str, command: &str) {
        self.binds
            .insert(normalize_key_name(key), command.to_string());
        self.dirty = true;
    }

    pub fn unbind(&mut self, key: &str) {
        if self.binds.remove(&normalize_key_name(key)).is_some() {
            self.dirty = true;
        }
    }

    pub fn unbind_all(&mut self) {
        self.binds.clear();
        self.dirty = true;
    }

    pub fn bind_for_key(&self, key: &str) -> Option<&str> {
        self.binds.get(&normalize_key_name(key)).map(String::as_str)
    }

    pub fn key_for_command(&self, command: &str) -> Option<&str> {
        self.binds
            .iter()
            .find(|(_, cmd)| cmd.eq_ignore_ascii_case(command))
            .map(|(k, _)| k.as_str())
    }

    /// Return all keys bound to `command` (primary + alternate), ordered deterministically.
    pub fn keys_for_command(&self, command: &str) -> Vec<&str> {
        self.binds
            .iter()
            .filter(|(_, cmd)| cmd.eq_ignore_ascii_case(command))
            .map(|(k, _)| k.as_str())
            .collect()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn clear_dirty(&mut self) {
        self.dirty = false;
    }

    /// The `alias` table as `(name, body)` pairs.
    pub fn alias_pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.aliases.iter().map(|(n, b)| (n.as_str(), b.as_str()))
    }

    pub fn log_lines(&self) -> &VecDeque<ConsoleLine> {
        &self.log
    }

    pub fn history(&self) -> &VecDeque<String> {
        &self.history
    }

    pub fn push_log(&mut self, level: LogLevel, text: impl Into<String>) {
        if self.log.len() >= MAX_LOG_LINES {
            self.log.pop_front();
        }
        self.log.push_back(ConsoleLine {
            level,
            text: text.into(),
        });
    }

    pub fn info(&mut self, text: impl Into<String>) {
        self.push_log(LogLevel::Info, text);
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        self.push_log(LogLevel::Warning, text);
    }

    pub fn error(&mut self, text: impl Into<String>) {
        self.push_log(LogLevel::Error, text);
    }

    /// Execute a line typed interactively in the console (records history and echoes `] cmd`).
    pub fn execute_console_line(&mut self, line: &str) -> Vec<EngineAction> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        self.push_log(LogLevel::Command, format!("] {trimmed}"));
        if self.history.back().map(String::as_str) != Some(trimmed) {
            if self.history.len() >= MAX_HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(trimmed.to_string());
        }
        self.execute_script(trimmed)
    }

    /// Execute a script (multi-line or semicolon-separated), returning actions for the engine.
    ///
    /// `wait` (`Cmd_Wait_f` / `Cbuf_ExecuteCommandsFromBuffer` in Xash3D FWGS
    /// `engine/common/cmd.c`, read 2026-11-25) defers remaining commands in the buffer to
    /// subsequent frames via [`Self::tick_wait_queue`].
    pub fn execute_script(&mut self, script: &str) -> Vec<EngineAction> {
        let parsed: VecDeque<PendingCmd> = parser::parse_commands_raw(script)
            .into_iter()
            .map(|(t, raw)| (t, 0, Some(raw)))
            .collect();
        self.queue_or_run(parsed)
    }

    /// Runs `parsed` now, or appends it to the `wait` queue when a `wait` is still pending.
    fn queue_or_run(&mut self, parsed: VecDeque<PendingCmd>) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if self.wait_frames > 0 || !self.wait_queue.is_empty() {
            for item in parsed {
                if self.wait_queue.len() >= MAX_WAIT_QUEUE {
                    self.warn("Command wait queue overflow; dropping trailing commands");
                    break;
                }
                self.wait_queue.push_back(item);
            }
            return actions;
        }
        self.drain_command_deque(parsed, &mut actions);
        actions
    }

    /// Runs one frame of commands deferred by `wait`.
    pub fn tick_wait_queue(&mut self) -> Vec<EngineAction> {
        let mut actions = Vec::new();
        if self.wait_frames > 0 {
            self.wait_frames -= 1;
            return actions;
        }
        if self.wait_queue.is_empty() {
            return actions;
        }
        let queued = std::mem::take(&mut self.wait_queue);
        self.drain_command_deque(queued, &mut actions);
        actions
    }

    /// Number of commands currently deferred in the `wait` queue.
    pub fn pending_wait_count(&self) -> usize {
        self.wait_queue.len()
    }

    fn drain_command_deque(
        &mut self,
        mut pending: VecDeque<PendingCmd>,
        actions: &mut Vec<EngineAction>,
    ) {
        while let Some((tokens, depth, raw)) = pending.pop_front() {
            let mut deferred = VecDeque::new();
            self.cur_raw_args = raw;
            let wait_count = self.execute_tokens_deferrable(&tokens, depth, actions, &mut deferred);
            self.cur_raw_args = None;
            if let Some(frames) = wait_count {
                // Prepend any remaining alias commands followed by the rest of `pending`.
                let space = MAX_WAIT_QUEUE.saturating_sub(self.wait_queue.len());
                let mut combined = VecDeque::new();
                for item in deferred.into_iter().chain(pending).take(space) {
                    combined.push_back(item);
                }
                while let Some(item) = combined.pop_back() {
                    self.wait_queue.push_front(item);
                }
                self.wait_frames = frames.saturating_sub(1);
                break;
            }
            // Prepend any un-deferred alias sub-commands (should already be executed unless wait happened).
            while let Some(item) = deferred.pop_back() {
                pending.push_front(item);
            }
        }
    }

    /// Format console log lines for `condump`.
    pub fn format_console_dump(&self) -> String {
        let mut out = String::new();
        for line in &self.log {
            out.push_str(&line.text);
            out.push('\n');
        }
        out
    }

    /// Trigger a key press or release via the bind table.
    pub fn handle_key_bind(&mut self, key: &str, pressed: bool) -> Vec<EngineAction> {
        let Some(cmd) = self.bind_for_key(key).map(str::to_string) else {
            return Vec::new();
        };
        if pressed {
            self.execute_script(&cmd)
        } else {
            // Same command buffer as a press: a `wait` inside a `-alias` keeps the tail of the
            // alias (and the other released commands) for the following frames.
            let items: VecDeque<PendingCmd> = parser::key_up_commands(&cmd)
                .into_iter()
                .map(|t| (t, 0, None))
                .collect();
            self.queue_or_run(items)
        }
    }

    fn execute_tokens_deferrable(
        &mut self,
        tokens: &[String],
        depth: usize,
        actions: &mut Vec<EngineAction>,
        deferred: &mut VecDeque<PendingCmd>,
    ) -> Option<u32> {
        if tokens.is_empty() {
            return None;
        }
        if depth > 16 {
            self.warn("Alias recursion limit reached");
            return None;
        }

        let cmd = tokens[0].to_ascii_lowercase();
        let args = &tokens[1..];

        // Check aliases first
        if let Some(body) = self.aliases.get(&cmd).cloned() {
            let subs = parser::parse_commands_raw(&body);
            for (idx, (sub, raw)) in subs.iter().enumerate() {
                let mut sub_deferred = VecDeque::new();
                self.cur_raw_args = Some(raw.clone());
                let waited =
                    self.execute_tokens_deferrable(sub, depth + 1, actions, &mut sub_deferred);
                self.cur_raw_args = None;
                if let Some(wait_n) = waited {
                    for item in sub_deferred {
                        deferred.push_back(item);
                    }
                    for (rem, rem_raw) in &subs[idx + 1..] {
                        deferred.push_back((rem.clone(), depth + 1, Some(rem_raw.clone())));
                    }
                    return Some(wait_n);
                }
            }
            return None;
        }

        // `+nvgadjust` / `-nvgadjust` (client.dll 0x1005cf60 / 0x1005cf40): the overlay alpha
        // (`CHudNightVision` `this+24`) +10 up to 220 / -10 down to 30 per invocation; plain
        // commands, not held inputs.
        if cmd == "+nvgadjust" {
            self.nvg_adjust = (self.nvg_adjust + 10).min(220);
            return None;
        }
        if cmd == "-nvgadjust" {
            self.nvg_adjust = (self.nvg_adjust - 10).max(30);
            return None;
        }

        // `+action` / `-action` input commands
        // Only the registered hold commands are inputs; an undefined `+x` / `-x` (for example the
        // `-name` release of a `+name` alias that has no `-name` partner) is an unknown command.
        if let Some(rest) = cmd.strip_prefix('+')
            && is_hold_action(rest)
        {
            actions.push(EngineAction::ActionInput {
                name: rest.to_string(),
                pressed: true,
            });
            return None;
        }
        if let Some(rest) = cmd.strip_prefix('-')
            && is_hold_action(rest)
        {
            actions.push(EngineAction::ActionInput {
                name: rest.to_string(),
                pressed: false,
            });
            return None;
        }

        if cmd == "wait" {
            let frames = args
                .first()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(1)
                .clamp(1, 600) as u32;
            return Some(frames);
        }

        self.execute_tokens(tokens, depth, actions);
        None
    }

    fn execute_tokens(
        &mut self,
        tokens: &[String],
        _depth: usize,
        actions: &mut Vec<EngineAction>,
    ) {
        if tokens.is_empty() {
            return;
        }
        let cmd = tokens[0].to_ascii_lowercase();
        let args = &tokens[1..];

        match cmd.as_str() {
            "echo" => {
                self.info(args.join(" "));
            }
            "clear" => {
                self.log.clear();
            }
            "help" => {
                self.info("Useful commands: map <name>, cvarlist, cmdlist, find <text>, bind <key> <cmd>, noclip, net_graph 1, quit");
            }
            "exec" => {
                if let Some(file) = args.first() {
                    actions.push(EngineAction::ExecFile(file.clone()));
                } else {
                    self.info("Usage: exec <filename.cfg>");
                }
            }
            "bind" => match args.len() {
                0 => self.info("Usage: bind <key> [command]"),
                1 => {
                    let k = normalize_key_name(&args[0]);
                    if let Some(bound) = self.binds.get(&k).cloned() {
                        self.info(format!("\"{k}\" = \"{bound}\""));
                    } else {
                        self.info(format!("\"{k}\" is not bound"));
                    }
                }
                _ => {
                    let key = &args[0];
                    let body = args[1..].join(" ");
                    self.bind(key, &body);
                }
            },
            "bindtoggle" => {
                if args.len() >= 2 {
                    let key = &args[0];
                    let var = args[1].to_ascii_lowercase();
                    self.bind(key, &format!("toggle {var}"));
                } else {
                    self.info("Usage: bindtoggle <key> <cvar>");
                }
            }
            "incrementvar" => {
                if args.len() < 4 {
                    self.info("Usage: incrementvar <cvar> <minValue> <maxValue> <delta>");
                    return;
                }
                let key = args[0].to_ascii_lowercase();
                let (Ok(min_v), Ok(max_v), Ok(delta)) = (
                    args[1].parse::<f64>(),
                    args[2].parse::<f64>(),
                    args[3].parse::<f64>(),
                ) else {
                    self.warn("incrementvar: invalid numeric arguments");
                    return;
                };
                if !self.vars.contains_key(&key) {
                    self.warn(format!("Unknown cvar \"{key}\""));
                    return;
                }
                let cur = f64::from(self.get_f32(&key));
                let mut next = cur + delta;
                if next > max_v {
                    next = min_v;
                } else if next < min_v {
                    next = max_v;
                }
                let formatted = format_cvar_number(next);
                self.console_set(&key, formatted);
            }
            "multvar" => {
                if args.len() < 4 {
                    self.info("Usage: multvar <cvar> <minValue> <maxValue> <factor>");
                    return;
                }
                let key = args[0].to_ascii_lowercase();
                let (Ok(min_v), Ok(max_v), Ok(factor)) = (
                    args[1].parse::<f64>(),
                    args[2].parse::<f64>(),
                    args[3].parse::<f64>(),
                ) else {
                    self.warn("multvar: invalid numeric arguments");
                    return;
                };
                if !self.vars.contains_key(&key) {
                    self.warn(format!("Unknown cvar \"{key}\""));
                    return;
                }
                let cur = f64::from(self.get_f32(&key));
                let next = (cur * factor).clamp(min_v.min(max_v), min_v.max(max_v));
                let formatted = format_cvar_number(next);
                self.console_set(&key, formatted);
            }
            "condump" => {
                actions.push(EngineAction::ConDump(args.first().cloned()));
            }
            "unbind" => {
                if let Some(key) = args.first() {
                    self.unbind(key);
                } else {
                    self.info("Usage: unbind <key>");
                }
            }
            "unbindall" => {
                self.unbind_all();
            }
            // hw.dll `Cmd_Alias_f` (0x101b52b0): no argument lists "Current alias commands:" with
            // one `name : body` line each; a name of 32+ characters is refused; `alias name`
            // with no body does NOT delete or print, it (re)defines the alias with an empty
            // body, so running it afterwards does nothing.
            "alias" => {
                if args.is_empty() {
                    self.info("Current alias commands:");
                    let mut list: Vec<_> = self
                        .aliases
                        .iter()
                        .map(|(k, v)| format!("{k} : {v}"))
                        .collect();
                    list.sort();
                    for line in list {
                        self.info(line);
                    }
                } else if args[0].len() >= 32 {
                    self.info("Alias name is too long");
                } else if self.vars.contains_key(&args[0].to_ascii_lowercase())
                    || args[0].eq_ignore_ascii_case("special")
                    || args[0].eq_ignore_ascii_case("_special")
                {
                    self.info("Alias name is invalid");
                } else {
                    let name = args[0].to_ascii_lowercase();
                    let body = args[1..].join(" ");
                    self.aliases.insert(name, body);
                }
            }
            "rcon" => {
                // hw.dll `CL_Rcon_f` sends `Cmd_Args` verbatim (quotes intact):
                // `rcon hostname "My Server"` reaches the server as `hostname "My Server"`.
                // The password is read from `rcon_password` by the host when it builds the
                // packet; it is never part of the command line that reaches a server as a
                // plain stringcmd (`rcon` stays in NEVER_FORWARDED).
                let raw = self.cur_raw_args.take().unwrap_or_else(|| args.join(" "));
                actions.push(EngineAction::RconCommand(raw));
            }
            "toggle" => {
                let Some(var_name) = args.first() else {
                    self.info("Usage: toggle <cvar> [val1 val2 ...]");
                    return;
                };
                let key = var_name.to_ascii_lowercase();
                let Some(current) = self.vars.get(&key).map(|c| c.value.clone()) else {
                    self.warn(format!("Unknown cvar \"{var_name}\""));
                    return;
                };
                let next = if args.len() >= 3 {
                    let choices = &args[1..];
                    let pos = choices
                        .iter()
                        .position(|c| c == &current)
                        .unwrap_or(choices.len() - 1);
                    choices[(pos + 1) % choices.len()].clone()
                } else if current == "0" || current.eq_ignore_ascii_case("false") {
                    "1".to_string()
                } else {
                    "0".to_string()
                };
                if self.console_set(&key, next.clone()) {
                    self.info(format!("\"{key}\" is \"{next}\""));
                }
            }
            "cvarlist" => {
                let prefix = args
                    .first()
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let lines: Vec<String> = self
                    .vars
                    .values()
                    .filter(|c| c.name.starts_with(&prefix))
                    .map(|c| format!("  {:<26} = {:<24} // {}", c.name, c.value, c.description))
                    .collect();
                let count = lines.len();
                for l in lines {
                    self.info(l);
                }
                self.info(format!("{count} CVars total"));
            }
            "cmdlist" => {
                let prefix = args
                    .first()
                    .map(|s| s.to_ascii_lowercase())
                    .unwrap_or_default();
                let mut count = 0;
                for (name, desc) in KNOWN_COMMANDS {
                    if name.starts_with(&prefix) {
                        self.info(format!("  {name:<18} // {desc}"));
                        count += 1;
                    }
                }
                self.info(format!("{count} commands total"));
            }
            "find" => {
                let Some(needle) = args.first() else {
                    self.info("Usage: find <substring>");
                    return;
                };
                let needle_l = needle.to_ascii_lowercase();
                let mut found = 0;
                for (name, desc) in KNOWN_COMMANDS {
                    if name.contains(&needle_l) || desc.to_ascii_lowercase().contains(&needle_l) {
                        self.info(format!("  [cmd]  {name:<22} - {desc}"));
                        found += 1;
                    }
                }
                let matched_vars: Vec<String> = self
                    .vars
                    .values()
                    .filter(|c| {
                        c.name.contains(&needle_l)
                            || c.description.to_ascii_lowercase().contains(&needle_l)
                    })
                    .map(|c| {
                        format!(
                            "  [cvar] {:<22} = \"{}\" - {}",
                            c.name, c.value, c.description
                        )
                    })
                    .collect();
                found += matched_vars.len();
                for line in matched_vars {
                    self.info(line);
                }
                if found == 0 {
                    self.info(format!("No matches for \"{needle}\""));
                }
            }
            "map" | "changelevel" => {
                if let Some(map_name) = args.first() {
                    let clean = map_name
                        .trim()
                        .strip_suffix(".bsp")
                        .unwrap_or(map_name.trim())
                        .to_string();
                    actions.push(EngineAction::LoadMap(clean));
                } else {
                    self.info("Usage: map <mapname> (e.g. map de_dust2)");
                }
            }
            "disconnect" => actions.push(EngineAction::Disconnect),
            "retry" => actions.push(EngineAction::Retry),
            "reconnect" => actions.push(EngineAction::Reconnect),
            "restart" | "_restart" => actions.push(EngineAction::RestartMap),
            "shutdownserver" => actions.push(EngineAction::ShutdownServer),
            "fullupdate" => actions.push(EngineAction::FullUpdate),
            "dlfile" => {
                if let Some(res) = args.first() {
                    actions.push(EngineAction::DlFile(res.clone()));
                } else {
                    self.info("Usage: dlfile <resource>");
                }
            }
            "showbriefing" => actions.push(EngineAction::ShowBriefing),
            "demos" | "startdemos" | "lastdemo" => {
                actions.push(EngineAction::Demos {
                    kind: cmd,
                    args: args.to_vec(),
                });
            }
            "displaysoundlist" => actions.push(EngineAction::DisplaySoundList),
            "mcache" => actions.push(EngineAction::MCache),
            "delta_stats" => actions.push(EngineAction::DeltaStats),
            "delta_clear" => actions.push(EngineAction::DeltaClear),
            // `quit prompt` (F10 in retail config.cfg) asks first; plain `quit` exits at once.
            "quit"
                if args
                    .first()
                    .is_some_and(|a| a.eq_ignore_ascii_case("prompt")) =>
            {
                actions.push(EngineAction::QuitPrompt)
            }
            "quit" | "exit" => actions.push(EngineAction::Quit),
            // client.dll 0x1004fdd0 / 0x1004fde0 write the `CHudRadar` enable byte that
            // `CHudRadar::Redraw` (0x1004d9e0) tests before drawing.
            "drawradar" => self.radar_visible = true,
            "hideradar" => self.radar_visible = false,
            "sizeup" | "sizedown" => {
                // `SCR_SizeUp_f` / `SCR_SizeDown_f`: viewsize +/- 10, clamped to 30..=120.
                let step = if cmd == "sizeup" { 10.0 } else { -10.0 };
                let v = (self.get_f32("viewsize") + step).clamp(30.0, 120.0);
                self.set("viewsize", format!("{v}"));
            }
            "status" => actions.push(EngineAction::Status),
            "force_centerview" | "centerview" => actions.push(EngineAction::ForceCenterView),
            "noclip" => actions.push(EngineAction::ToggleNoclip),
            "setinfo" => match args.len() {
                0 => {
                    let entries: Vec<(String, String)> = self
                        .userinfo_vars()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect();
                    for (k, v) in entries {
                        self.info(format!("{k:<20} {v}"));
                    }
                }
                2 => {
                    if self.set_setinfo(&args[0], &args[1]) && self.forward_unknown {
                        actions.push(EngineAction::Forward(tokens.to_vec()));
                    }
                }
                _ => {
                    self.info("usage: setinfo [ <key> <value> ]");
                }
            },
            "reset" => {
                if let Some(target) = args.first() {
                    if let Some(cvar) = self.get(target) {
                        let cvar_name = cvar.name.clone();
                        let def = cvar.default_value.clone();
                        let ctx = self.console_set_context();
                        match self.set_with_context(&cvar_name, &def, ctx) {
                            Ok(_) => self.info(format!("\"{cvar_name}\" reset to \"{def}\"")),
                            Err(msg) => self.warn(msg),
                        }
                    } else {
                        self.warn(format!("Unknown cvar \"{target}\" for reset"));
                    }
                } else if self.forward_unknown {
                    actions.push(EngineAction::Forward(tokens.to_vec()));
                } else {
                    self.warn("\"reset\" requires an active game session (or reset <cvar>)");
                }
            }
            "notarget"
            | "fly"
            | "rethrow"
            | "sv_rethrow_last_grenade"
            | "give_all"
            | "ammo_full"
            | "cp"
            | "tp"
            | "gocheck"
            | "prevcp"
            | "stuck"
            | "start"
            | "autobuy"
            | "rebuy"
            | "fullinfo"
            | "new"
            | "sendres"
            | "spawn"
            | "sendents" => {
                if self.forward_unknown {
                    actions.push(EngineAction::Forward(tokens.to_vec()));
                } else if matches!(
                    cmd.as_str(),
                    "notarget"
                        | "fly"
                        | "rethrow"
                        | "sv_rethrow_last_grenade"
                        | "give_all"
                        | "ammo_full"
                        | "cp"
                        | "tp"
                        | "gocheck"
                        | "prevcp"
                        | "stuck"
                        | "start"
                ) {
                    self.warn(format!("\"{cmd}\" requires an active game session"));
                }
            }
            "maps" | "version" | "ping" | "stats" | "stat" | "users" | "user" | "serverinfo"
            | "localinfo" | "showinfo" | "dropclient" | "kick" | "banid" | "removeid"
            | "listid" | "writeid" | "addip" | "removeip" | "listip" | "writeip" | "log"
            | "logaddress" | "logaddress_add" | "logaddress_del" | "pause" | "setpause"
            | "unpause" | "resetrcon" | "changelevel2" | "motd" | "motd_write" | "tell"
            | "hostage_stop" | "lo3" | "mp_live_on_three" => {
                actions.push(EngineAction::ServerCmd(tokens.to_vec()));
            }
            "demo_timescale" => {
                if let Some(raw) = args.first()
                    && let Ok(val) = raw.parse::<f32>()
                    && val.is_finite()
                {
                    actions.push(EngineAction::DemoTimescale(val.clamp(0.1, 4.0)));
                } else {
                    self.info("Usage: demo_timescale <0.1..4.0>");
                }
            }
            "demo_pause" => actions.push(EngineAction::DemoPause),
            "demo_resume" => actions.push(EngineAction::DemoResume),
            "demo_togglepause" => actions.push(EngineAction::DemoTogglePause),
            "demo_goto" => {
                if let Some(raw) = args.first()
                    && let Ok(secs) = raw.parse::<f64>()
                    && secs.is_finite()
                {
                    actions.push(EngineAction::DemoGoto(secs.max(0.0)));
                } else {
                    self.info("Usage: demo_goto <seconds>");
                }
            }
            "voice_scale_player" => {
                if args.len() >= 2
                    && let (Ok(slot), Ok(scale)) = (args[0].parse::<u8>(), args[1].parse::<f32>())
                    && slot < 32
                    && scale.is_finite()
                {
                    actions.push(EngineAction::VoiceScalePlayer {
                        slot,
                        scale: scale.clamp(0.0, 2.0),
                    });
                } else {
                    self.info("Usage: voice_scale_player <slot 0..31> <0.0..2.0>");
                }
            }
            "cfg_diff" | "differences" => {
                let diffs: Vec<(String, String, String)> = self
                    .diff_default_cvars()
                    .into_iter()
                    .map(|(n, v, d)| (n.to_string(), v.to_string(), d.to_string()))
                    .collect();
                if diffs.is_empty() {
                    self.info("All CVars match vanilla CS 1.6 defaults.");
                } else {
                    let count = diffs.len();
                    for (name, value, def) in diffs {
                        self.info(format!("  {name} = \"{value}\" (default: \"{def}\")"));
                    }
                    self.info(format!("{count} modified CVars"));
                }
            }
            "getpos" => actions.push(EngineAction::GetPos),
            "setpos" => {
                if args.len() >= 3
                    && let (Ok(x), Ok(y), Ok(z)) = (
                        args[0].parse::<f32>(),
                        args[1].parse::<f32>(),
                        args[2].parse::<f32>(),
                    )
                {
                    actions.push(EngineAction::SetPos([x, y, z]));
                } else {
                    self.info("Usage: setpos <x> <y> <z>");
                }
            }
            "writecfg" => actions.push(EngineAction::WriteConfig),
            "connect" => {
                if let Some(addr) = args.first() {
                    actions.push(EngineAction::Connect(addr.clone()));
                } else {
                    self.info("Usage: connect <ip:port>");
                }
            }
            "screenshot" | "snapshot" => {
                actions.push(EngineAction::Screenshot(args.first().cloned()));
            }
            "buy" => {
                if let Some(item) = args.first() {
                    actions.push(EngineAction::BuyItem(item.clone()));
                } else {
                    actions.push(EngineAction::OpenBuyMenu);
                }
            }
            "buyequip" => {
                if let Some(item) = args.first() {
                    actions.push(EngineAction::BuyItem(item.clone()));
                } else {
                    actions.push(EngineAction::OpenBuyEquipMenu);
                }
            }
            "buyammo1" | "buyammo2" | "primammo" | "secammo" => {
                actions.push(EngineAction::BuyItem(cmd));
            }
            "ak47" | "m4a1" | "awp" | "deagle" | "usp" | "glock" | "p228" | "fiveseven"
            | "elites" | "elite" | "m3" | "xm1014" | "mp5" | "mac10" | "tmp" | "ump45" | "p90"
            | "famas" | "galil" | "aug" | "sg552" | "scout" | "g3sg1" | "sg550" | "m249"
            | "vest" | "vesthelm" | "defuser" | "hegren" | "flash" | "sgren" | "nvgs" => {
                actions.push(EngineAction::BuyItem(cmd))
            }
            "nightvision" => actions.push(EngineAction::ToggleNightVision),
            "radio1" => actions.push(EngineAction::OpenRadio(1)),
            "radio2" => actions.push(EngineAction::OpenRadio(2)),
            "radio3" => actions.push(EngineAction::OpenRadio(3)),
            "impulse" => match args.first().and_then(|a| a.parse::<u8>().ok()) {
                Some(n) => actions.push(EngineAction::Impulse(n)),
                None => self.info("Usage: impulse <0-255>"),
            },
            "chooseteam" => actions.push(EngineAction::ChooseTeam),
            "give" => {
                if let Some(w) = args.first() {
                    actions.push(EngineAction::GiveWeapon(w.clone()));
                } else {
                    self.info("Usage: give <weapon> (e.g. give ak47, give awp, give deagle)");
                }
            }
            "god" => actions.push(EngineAction::ToggleGod),
            "kill" => actions.push(EngineAction::Suicide),
            "sv_restart" | "sv_restartround" => actions.push(EngineAction::RestartRound),
            "bot_add" => actions.push(EngineAction::BotAdd(args.first().cloned())),
            "bot_add_t" => actions.push(EngineAction::BotAdd(Some("t".into()))),
            "bot_add_ct" => actions.push(EngineAction::BotAdd(Some("ct".into()))),
            "bot_kick" => actions.push(EngineAction::BotKick),
            "say" => {
                if !args.is_empty() {
                    actions.push(EngineAction::Say {
                        team_only: false,
                        text: args.join(" "),
                    });
                }
            }
            "say_team" => {
                if !args.is_empty() {
                    actions.push(EngineAction::Say {
                        team_only: true,
                        text: args.join(" "),
                    });
                }
            }
            "messagemode" => actions.push(EngineAction::OpenChat { team_only: false }),
            "messagemode2" => actions.push(EngineAction::OpenChat { team_only: true }),
            "drop" => actions.push(EngineAction::DropWeapon),
            "lastinv" => actions.push(EngineAction::LastInv),
            "invnext" => actions.push(EngineAction::InvNext),
            "invprev" => actions.push(EngineAction::InvPrev),
            "slot1" => actions.push(EngineAction::SelectSlot(1)),
            "slot2" => actions.push(EngineAction::SelectSlot(2)),
            "slot3" => actions.push(EngineAction::SelectSlot(3)),
            "slot4" => actions.push(EngineAction::SelectSlot(4)),
            "slot5" => actions.push(EngineAction::SelectSlot(5)),
            "slot6" => actions.push(EngineAction::SelectSlot(6)),
            "slot7" => actions.push(EngineAction::SelectSlot(7)),
            "slot8" => actions.push(EngineAction::SelectSlot(8)),
            "slot9" => actions.push(EngineAction::SelectSlot(9)),
            "slot10" => actions.push(EngineAction::SelectSlot(10)),
            "mp3" => actions.push(EngineAction::Mp3Command(args.to_vec())),
            "cd" => actions.push(EngineAction::CdCommand(args.to_vec())),
            "httpstop" => actions.push(EngineAction::HttpStop),
            "play" => {
                if let Some(sample) = args.first() {
                    actions.push(EngineAction::PlaySound {
                        sample: sample.clone(),
                        volume: 1.0,
                    });
                } else {
                    self.info("Usage: play <filename.wav>");
                }
            }
            "playvol" => {
                if let Some(sample) = args.first() {
                    let volume = args
                        .get(1)
                        .and_then(|v| v.parse::<f32>().ok())
                        .filter(|v| v.is_finite())
                        .unwrap_or(1.0)
                        .clamp(0.0, 2.0);
                    actions.push(EngineAction::PlaySound {
                        sample: sample.clone(),
                        volume,
                    });
                } else {
                    self.info("Usage: playvol <filename.wav> <volume>");
                }
            }
            "spk" | "speak" => {
                if !args.is_empty() {
                    actions.push(EngineAction::SpeakSentence(args.join(" ")));
                } else {
                    self.info("Usage: spk <sentence or !name>");
                }
            }
            "stopsound" => actions.push(EngineAction::StopSound),
            "adjust_crosshair" => {
                let idx = args.first().and_then(|s| s.parse::<u8>().ok());
                actions.push(EngineAction::AdjustCrosshair(idx));
            }
            "togglescores" => actions.push(EngineAction::ToggleScores),
            "playerlist" => actions.push(EngineAction::OpenPlayerList),
            "viewdemo" | "playdemo" => {
                actions.push(EngineAction::OpenDemoPlayer(args.first().cloned()));
                if cmd == "playdemo"
                    && let Some(path) = args.first()
                {
                    actions.push(EngineAction::PlayDemo(path.clone()));
                }
            }
            "record" => {
                if let Some(name) = args.first() {
                    actions.push(EngineAction::RecordDemo(name.clone()));
                } else {
                    self.info("Usage: record <demoname>");
                }
            }
            "stop" | "stopdemo" => actions.push(EngineAction::StopDemo),
            "timedemo" => {
                if let Some(name) = args.first() {
                    actions.push(EngineAction::TimeDemo(name.clone()));
                } else {
                    self.info("Usage: timedemo <demoname>");
                }
            }
            // The DemoPlayer module's commands (retail `DemoPlayer.dll`, registered by `viewdemo`).
            "dem_jump" => match args.first().and_then(|a| a.parse::<f64>().ok()) {
                Some(secs) if secs.is_finite() => actions.push(EngineAction::DemoJump(secs)),
                _ => self.info("dem_jump <seconds>"),
            },
            "dem_forcehltv" => match args.first() {
                Some(a) => actions.push(EngineAction::DemoForceHltv(
                    a.parse::<i32>().is_ok_and(|v| v == 1),
                )),
                None => self.info("dem_forcehltv <0|1>"),
            },
            // `dem_pause 1` pauses (only the value 1 does, as in the module); any other value resumes.
            "dem_pause" => match args.first() {
                Some(a) if a.parse::<i32>().is_ok_and(|v| v == 1) => {
                    actions.push(EngineAction::DemoPause);
                }
                Some(_) => actions.push(EngineAction::DemoResume),
                None => self.info("dem_pause <0|1>"),
            },
            "dem_speed" => match args.first().and_then(|a| a.parse::<f32>().ok()) {
                Some(speed) if speed.is_finite() => {
                    actions.push(EngineAction::DemoTimescale(speed));
                }
                _ => self.info("dem_speed <replayspeed>"),
            },
            "dem_start" => actions.push(EngineAction::DemoStart),
            "dem_save" => match args.first() {
                Some(name) => actions.push(EngineAction::DemoSave(name.clone())),
                None => self.info("dem_save <filename>"),
            },
            "setmaster" => {
                actions.push(EngineAction::SetMaster(args.to_vec()));
            }
            "spec_mode" => {
                actions.push(EngineAction::SpecMode(args.to_vec()));
            }
            "spec_toggleinset" => actions.push(EngineAction::SpecToggleInset),
            "spec_menu" => {
                let vis = args
                    .first()
                    .and_then(|s| s.parse::<i32>().ok())
                    .unwrap_or(1);
                actions.push(EngineAction::SpecMenu(vis));
            }
            "_setaddons_folder" => {
                let on = args
                    .first()
                    .and_then(|s| s.parse::<i32>().ok())
                    .is_some_and(|v| v != 0);
                self.set("_cl_addons_folder", if on { "1" } else { "0" });
            }
            // client.dll `0x10059790`: both only set `cam_command`; `CAM_Think` acts on it.
            "thirdperson" => {
                self.set("cam_command", "1");
            }
            "firstperson" => {
                self.set("cam_command", "2");
            }
            "toggleconsole" => actions.push(EngineAction::ToggleConsole),
            "cancelselect" => actions.push(EngineAction::ToggleMenu),
            "heartbeat" | "reload" | "soundfade" | "key_rotate" | "viewframe" | "viewmodel"
            | "viewnext" | "viewprev" | "stuffcmds" | "_set_vid_level" | "_setgamedir"
            | "_sethdmodels" | "_setrenderer" | "_setvideomode" => {
                // Handled/accepted legacy and compatibility commands (no unknown-command warning).
            }
            _ => {
                // Check if it is a registered CVar
                if let Some(existing) = self.vars.get(&cmd).cloned() {
                    if args.is_empty() {
                        self.info(format!(
                            "\"{}\" is \"{}\" (default: \"{}\") - {}",
                            existing.name,
                            existing.value,
                            existing.default_value,
                            existing.description
                        ));
                    } else {
                        let new_val = args.join(" ");
                        self.console_set(&cmd, new_val);
                    }
                } else if is_never_forwarded(&cmd) {
                    // The user's own: passwords, config and key commands stay on this machine.
                    self.warn(format!(
                        "\"{cmd}\" is a local command and is not sent to the server"
                    ));
                } else if self.forward_unknown {
                    actions.push(EngineAction::Forward(tokens.to_vec()));
                } else {
                    // Print classic GoldSrc message so interactive console feedback is clear.
                    self.warn(format!("Unknown command: {}", tokens[0]));
                }
            }
        }
    }

    /// Tab-complete the current console input string.
    /// Returns `(completed_text, matching_candidates)`.
    pub fn complete(
        &self,
        input: &str,
        available_maps: &[String],
    ) -> (Option<String>, Vec<String>) {
        let trimmed_start = input.trim_start();
        if trimmed_start.is_empty() {
            return (None, Vec::new());
        }

        // Complete map name after `map ` or `changelevel `
        for prefix_cmd in ["map ", "changelevel "] {
            if let Some(rest) = trimmed_start
                .to_ascii_lowercase()
                .strip_prefix(prefix_cmd)
                .map(|r| r.trim_start().to_string())
            {
                let matches: Vec<String> = available_maps
                    .iter()
                    .filter(|m| m.to_ascii_lowercase().starts_with(&rest))
                    .cloned()
                    .collect();
                let completed = common_prefix(&matches).map(|p| format!("{prefix_cmd}{p}"));
                return (completed, matches);
            }
        }

        // Only complete the first word when no whitespace yet
        if trimmed_start.contains(char::is_whitespace) {
            return (None, Vec::new());
        }

        let needle = trimmed_start.to_ascii_lowercase();
        let mut matches = Vec::new();
        for (cmd, _) in KNOWN_COMMANDS {
            if cmd.starts_with(&needle) {
                matches.push((*cmd).to_string());
            }
        }
        for name in self.vars.keys() {
            if name.starts_with(&needle) {
                matches.push(name.clone());
            }
        }
        for name in self.aliases.keys() {
            if name.starts_with(&needle) {
                matches.push(name.clone());
            }
        }
        matches.sort();
        matches.dedup();
        let completed = common_prefix(&matches);
        (completed, matches)
    }

    /// Live `CGameConsoleDialog` autocomplete dropdown entries matching `input`:
    /// - For `map <partial>` / `changelevel <partial>`, returns `map <bsp_name>`.
    /// - For single-word input, returns CVars formatted as `<name> = "<value>" (def. "<default>")`
    ///   and commands formatted as `<cmd_name>`, sorted alphabetically.
    pub fn completion_entries(
        &self,
        input: &str,
        available_maps: &[String],
    ) -> Vec<CompletionEntry> {
        let trimmed_start = input.trim_start();
        if trimmed_start.is_empty() {
            return Vec::new();
        }

        let lower = trimmed_start.to_ascii_lowercase();
        for prefix_cmd in ["map ", "changelevel "] {
            if let Some(rest) = lower.strip_prefix(prefix_cmd) {
                let needle = rest.trim_start();
                let mut out: Vec<CompletionEntry> = available_maps
                    .iter()
                    .filter(|m| m.to_ascii_lowercase().starts_with(needle))
                    .map(|m| {
                        let full = format!("{prefix_cmd}{m}");
                        CompletionEntry {
                            display: full.clone(),
                            fill: full,
                            is_cvar: false,
                        }
                    })
                    .collect();
                out.sort_by(|a, b| a.fill.cmp(&b.fill));
                out.dedup_by(|a, b| a.fill == b.fill);
                return out;
            }
        }

        if trimmed_start.contains(char::is_whitespace) {
            return Vec::new();
        }

        let mut map: BTreeMap<String, CompletionEntry> = BTreeMap::new();
        for (cmd, _) in KNOWN_COMMANDS {
            if cmd.starts_with(&lower) {
                let name = (*cmd).to_string();
                map.entry(name.clone()).or_insert(CompletionEntry {
                    fill: name.clone(),
                    display: name,
                    is_cvar: false,
                });
            }
        }
        for (name, cvar) in &self.vars {
            if name.starts_with(&lower) {
                map.insert(
                    name.clone(),
                    CompletionEntry {
                        fill: name.clone(),
                        display: format!(
                            "{name} = \"{}\" (def. \"{}\")",
                            cvar.value, cvar.default_value
                        ),
                        is_cvar: true,
                    },
                );
            }
        }
        for (name, body) in &self.aliases {
            if name.starts_with(&lower) && !self.vars.contains_key(name) {
                map.entry(name.clone()).or_insert(CompletionEntry {
                    fill: name.clone(),
                    display: format!("{name} : {body}"),
                    is_cvar: false,
                });
            }
        }
        map.into_values().collect()
    }

    /// Serialize archived CVars, key bindings, and local `setinfo` entries to authentic CS 1.6
    /// `config.cfg` format (`hw.dll` `Host_WriteConfiguration` / `Info_WriteVars` `0x101d3ef0`).
    pub fn serialize_config(&self) -> String {
        let mut out = String::from("// Generated by cs16-rs\nunbindall\n");
        for (key, cmd) in &self.binds {
            out.push_str(&format!("bind \"{key}\" \"{cmd}\"\n"));
        }
        out.push('\n');
        for cvar in self.vars.values() {
            if cvar.flags.contains(CVarFlags::ARCHIVE) && cvar.name != "_vgui_menus" {
                out.push_str(&format!("{} \"{}\"\n", cvar.name, cvar.value));
            }
        }
        if let Some(vgui) = self.vars.get("_vgui_menus")
            && !vgui.value.is_empty()
        {
            out.push_str(&format!("setinfo \"_vgui_menus\" \"{}\"\n", vgui.value));
        }
        for (key, val) in &self.setinfo {
            if !key.starts_with('*') && !val.is_empty() && !self.vars.contains_key(key) {
                out.push_str(&format!("setinfo \"{key}\" \"{val}\"\n"));
            }
        }
        out
    }
}

pub fn normalize_key_name(key: &str) -> String {
    let k = key.trim().to_ascii_lowercase();
    match k.as_str() {
        "~" | "tilde" | "grave" | "backquote" => "`".to_string(),
        "esc" => "escape".to_string(),
        "control" | "lctrl" | "rctrl" => "ctrl".to_string(),
        "lshift" | "rshift" => "shift".to_string(),
        "lalt" | "ralt" => "alt".to_string(),
        "return" => "enter".to_string(),
        other => other.to_string(),
    }
}

fn format_cvar_number(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.6}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn common_prefix(items: &[String]) -> Option<String> {
    let first = items.first()?;
    let mut prefix = first.clone();
    for item in &items[1..] {
        let len = prefix
            .bytes()
            .zip(item.bytes())
            .take_while(|(a, b)| a.eq_ignore_ascii_case(b))
            .count();
        prefix.truncate(len);
        if prefix.is_empty() {
            return None;
        }
    }
    Some(prefix)
}

#[cfg(test)]
mod tests {
    #[test]
    fn retail_defaults_binds_and_completion_entries_match_cs16() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert_eq!(reg.get_str("developer"), "0");
        assert_eq!(reg.get_str("sv_maxupdaterate"), "30.0");
        assert_eq!(reg.get_str("cl_viewmodel_lag"), "0");
        assert_eq!(reg.get_str("m_customaccel_exponent"), "1");
        assert_eq!(reg.get_str("gl_widescreen_yfov"), "1");
        assert_eq!(reg.get_str("cl_corpsestay"), "600");

        for (key, expected) in [
            ("f1", "autobuy"),
            ("f2", "rebuy"),
            ("o", "buyequip"),
            ("i", "showbriefing"),
            ("6", "slot6"),
            ("7", "slot7"),
            ("8", "slot8"),
            ("9", "slot9"),
            ("0", "slot10"),
            ("mwheelup", "invprev"),
            ("mwheeldown", "invnext"),
            ("pause", "pause"),
        ] {
            assert_eq!(
                reg.bind_for_key(key),
                Some(expected),
                "default bind for {key}"
            );
        }

        reg.set("sv_gravity", "700");
        let cvar_hits = reg.completion_entries("sv_grav", &[]);
        assert_eq!(cvar_hits.len(), 1);
        assert!(cvar_hits[0].is_cvar);
        assert_eq!(cvar_hits[0].fill, "sv_gravity");
        assert_eq!(cvar_hits[0].display, "sv_gravity = \"700\" (def. \"800\")");

        let maps = vec![
            "de_dust2".to_string(),
            "de_inferno".to_string(),
            "cs_office".to_string(),
        ];
        let map_hits = reg.completion_entries("map de_", &maps);
        assert_eq!(map_hits.len(), 2);
        assert_eq!(map_hits[0].fill, "map de_dust2");
        assert_eq!(map_hits[1].fill, "map de_inferno");
    }

    #[test]
    fn unknown_commands_are_forwarded_only_while_connected() {
        let mut reg = CVarRegistry::new_with_defaults();
        let none = reg.execute_script("jointeam 2");
        assert!(none.is_empty(), "not connected: nothing is sent");
        reg.set_forward_unknown(true);
        let sent = reg.execute_script("jointeam 2; menuselect \"1 2\"");
        assert_eq!(
            sent,
            vec![
                EngineAction::Forward(vec!["jointeam".into(), "2".into()]),
                EngineAction::Forward(vec!["menuselect".into(), "1 2".into()]),
            ]
        );
    }

    #[test]
    fn known_commands_and_cvars_are_not_forwarded() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.set_forward_unknown(true);
        for line in [
            "sensitivity 4",
            "echo hi",
            "bind x +use",
            "map de_dust2",
            "say hello",
        ] {
            let actions = reg.execute_script(line);
            assert!(
                !actions
                    .iter()
                    .any(|a| matches!(a, EngineAction::Forward(_))),
                "{line}: {actions:?}"
            );
        }
    }

    #[test]
    fn passwords_and_config_never_leave_the_machine() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.set_forward_unknown(true);
        for line in [
            "rcon_password hunter2",
            "password secret",
            "sv_password x",
            "RCON_PASSWORD hunter2",
        ] {
            let actions = reg.execute_script(line);
            assert!(actions.is_empty(), "{line}: {actions:?}");
        }
        // `rcon <cmd>` is a local command that asks the host to send an rcon packet (the host
        // reads `rcon_password` itself); it must never become a Forward stringcmd.
        assert_eq!(
            reg.execute_script("rcon status"),
            vec![EngineAction::RconCommand("status".into())]
        );
        assert!(is_never_forwarded("rcon"));
        assert!(is_never_forwarded("rcon_password"));
        assert!(!is_never_forwarded("jointeam"));
    }

    #[test]
    fn gap_029_rcon_command_carries_the_command_and_never_the_password() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.set_forward_unknown(true);
        reg.execute_script("rcon_password hunter2");
        let acts = reg.execute_script("rcon hostname \"My Server\"");
        assert_eq!(
            acts,
            vec![EngineAction::RconCommand("hostname \"My Server\"".into())],
            "Cmd_Args keeps the quotes exactly as typed"
        );
        assert_eq!(
            reg.execute_script("rcon say  \"hi\"  there"),
            vec![EngineAction::RconCommand("say  \"hi\"  there".into())]
        );
        // Through an alias body the raw text of the sub-command is used.
        reg.execute_script("alias rn \"rcon status now\"");
        assert_eq!(
            reg.execute_script("rn"),
            vec![EngineAction::RconCommand("status now".into())]
        );
        assert!(
            !format!("{acts:?}").contains("hunter2"),
            "the password must not appear in the action"
        );
        // Bare `rcon` still reaches the host, which prints the usage line.
        assert_eq!(
            reg.execute_script("rcon"),
            vec![EngineAction::RconCommand(String::new())]
        );
        // Case-insensitive like every console command, and never a Forward.
        let acts = reg.execute_script("RCON status");
        assert!(matches!(acts.as_slice(), [EngineAction::RconCommand(c)] if c == "status"));
        assert!(!acts.iter().any(|a| matches!(a, EngineAction::Forward(_))));
    }

    #[test]
    fn gap_030_wait_in_a_released_alias_defers_the_tail_to_later_frames() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.execute_script(
            r#"alias +cjump "+jump; +duck"; alias -cjump "-duck; wait; -jump"; bind k +cjump"#,
        );
        let down = reg.handle_key_bind("k", true);
        assert_eq!(down.len(), 2);
        let up = reg.handle_key_bind("k", false);
        assert_eq!(
            up,
            vec![EngineAction::ActionInput {
                name: "duck".into(),
                pressed: false
            }],
            "only the part before `wait` runs on the release frame"
        );
        assert_eq!(
            reg.pending_wait_count(),
            1,
            "`-jump` is kept, not discarded"
        );
        let next = reg.tick_wait_queue();
        assert_eq!(
            next,
            vec![EngineAction::ActionInput {
                name: "jump".into(),
                pressed: false
            }]
        );
        assert_eq!(reg.pending_wait_count(), 0);
    }

    #[test]
    fn gap_030_release_of_an_undefined_minus_alias_is_an_unknown_command_not_an_input() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.execute_script(r#"alias +orphan "echo down"; bind k +orphan"#);
        let up = reg.handle_key_bind("k", false);
        assert!(
            up.iter()
                .all(|a| !matches!(a, EngineAction::ActionInput { .. })),
            "{up:?}"
        );
        assert!(
            reg.log_lines()
                .iter()
                .any(|l| l.text.contains("Unknown command") && l.text.contains("-orphan"))
        );
        // In game the unknown release is handed to the server like any unknown command, still
        // never a held input.
        reg.set_forward_unknown(true);
        let up = reg.handle_key_bind("k", false);
        assert_eq!(up, vec![EngineAction::Forward(vec!["-orphan".into()])]);
        // Typed directly, an unregistered hold command is rejected too; registered ones work.
        assert_eq!(
            reg.execute_script("+frobnicate"),
            vec![EngineAction::Forward(vec!["+frobnicate".into()])]
        );
        assert_eq!(
            reg.execute_script("-attack"),
            vec![EngineAction::ActionInput {
                name: "attack".into(),
                pressed: false
            }]
        );
    }

    #[test]
    fn gap_030_alias_with_one_argument_blanks_it_like_retail_and_lists_print_header() {
        // hw.dll Cmd_Alias_f: `alias name` defines an empty alias (no deletion, no print).
        let mut reg = CVarRegistry::new_with_defaults();
        reg.execute_script(r#"alias greet "echo hello""#);
        assert!(reg.execute_script("greet").is_empty());
        assert!(reg.log_lines().iter().any(|l| l.text == "hello"));
        reg.execute_script("alias greet");
        let before = reg.log_lines().len();
        assert!(reg.execute_script("greet").is_empty());
        assert_eq!(
            reg.log_lines().len(),
            before,
            "an emptied alias prints nothing"
        );
        assert!(
            !reg.log_lines()
                .iter()
                .skip(before)
                .any(|l| l.text.contains("Unknown")),
            "still a defined alias, not an unknown command"
        );
        reg.execute_script("alias");
        let lines: Vec<&str> = reg.log_lines().iter().map(|l| l.text.as_str()).collect();
        assert!(lines.contains(&"Current alias commands:"));
        assert!(lines.contains(&"greet : "));
        // Over-long names are refused.
        reg.execute_script(&format!("alias {} echo x", "n".repeat(32)));
        assert!(
            reg.log_lines()
                .iter()
                .any(|l| l.text == "Alias name is too long")
        );
        // A cvar name cannot be shadowed by an alias.
        reg.execute_script("alias sensitivity echo x");
        assert!(
            reg.log_lines()
                .iter()
                .any(|l| l.text == "Alias name is invalid")
        );
        assert_eq!(reg.get_str("sensitivity"), "3.0");
        assert!(reg.execute_script("sensitivity 2").is_empty());
        assert_eq!(reg.get_str("sensitivity"), "2");
    }

    #[test]
    fn gap_030_aliases_are_tab_completed() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.execute_script(r#"alias my_buy_kit "ak47; vesthelm""#);
        let (done, list) = reg.complete("my_buy", &[]);
        assert_eq!(list, vec!["my_buy_kit".to_string()]);
        assert_eq!(done.as_deref(), Some("my_buy_kit"));
        let entries = reg.completion_entries("my_buy", &[]);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].fill, "my_buy_kit");
        assert!(!entries[0].is_cvar);
    }

    fn registry_with_locked_cvars() -> CVarRegistry {
        let mut reg = CVarRegistry::new_empty();
        reg.register("sp_only", "0", CVarFlags::SPONLY, "");
        reg.register("cheaty", "5", CVarFlags::CHEAT, "");
        reg.register("print_only", "a", CVarFlags::PRINTABLEONLY, "");
        reg.register("sv_cheats", "0", CVarFlags::NONE, "");
        reg
    }

    #[test]
    fn gap_031_every_console_assignment_path_honours_sponly_in_multiplayer() {
        let mut reg = registry_with_locked_cvars();
        reg.set_multiplayer(true);
        for line in [
            "sp_only 1",
            "toggle sp_only",
            "incrementvar sp_only 0 10 1",
            "multvar sp_only 0 10 2",
        ] {
            reg.execute_script(line);
            assert_eq!(reg.get_str("sp_only"), "0", "{line}");
        }
        assert!(
            reg.log_lines()
                .iter()
                .any(|l| l.text == "Can't set sp_only in multiplayer")
        );
        // Single player: the same lines work.
        reg.set_multiplayer(false);
        reg.execute_script("sp_only 1");
        assert_eq!(reg.get_str("sp_only"), "1");
        reg.execute_script("toggle sp_only");
        assert_eq!(reg.get_str("sp_only"), "0");
        reg.execute_script("incrementvar sp_only 0 10 3");
        assert_eq!(reg.get_str("sp_only"), "3");
        reg.execute_script("multvar sp_only 0 10 2");
        assert_eq!(reg.get_str("sp_only"), "6");
    }

    #[test]
    fn gap_031_cheat_cvars_need_sv_cheats_in_multiplayer_on_every_path() {
        let mut reg = registry_with_locked_cvars();
        reg.set_multiplayer(true);
        for line in [
            "cheaty 9",
            "toggle cheaty",
            "incrementvar cheaty 0 10 1",
            "multvar cheaty 0 10 2",
        ] {
            reg.execute_script(line);
            assert_eq!(reg.get_str("cheaty"), "5", "{line}");
        }
        assert!(
            reg.log_lines()
                .iter()
                .any(|l| l.text == "Can't set cheaty unless sv_cheats is 1")
        );
        // Typing `sv_cheats 1` locally does not unlock anything (on a remote server it is only
        // the player's own copy of the cvar).
        reg.set("sv_cheats", "1");
        reg.execute_script("cheaty 1");
        assert_eq!(reg.get_str("cheaty"), "5");
        // The host reports the server's real setting.
        reg.set_exec_context(CvarSetContext {
            multiplayer: true,
            cheats_enabled: true,
            trusted: false,
        });
        reg.execute_script("cheaty 2");
        assert_eq!(reg.get_str("cheaty"), "2");
        reg.execute_script("toggle cheaty");
        assert_eq!(reg.get_str("cheaty"), "0");
    }

    #[test]
    fn gap_031_config_scripts_get_no_exemption_from_the_multiplayer_lock() {
        // hw.dll Cvar_Command has no cfg exemption: `exec file.cfg` is refused too, including
        // the lines that run after a `wait`.
        let mut reg = registry_with_locked_cvars();
        reg.set_multiplayer(true);
        reg.execute_script("sp_only 1\ncheaty 8\nwait\nsp_only 4");
        let _ = reg.tick_wait_queue();
        let _ = reg.tick_wait_queue();
        assert_eq!(reg.get_str("sp_only"), "0");
        assert_eq!(reg.get_str("cheaty"), "5");
        reg.set_multiplayer(false);
        reg.execute_script("sp_only 1");
        assert_eq!(reg.get_str("sp_only"), "1");
    }

    #[test]
    fn gap_031_printable_only_values_are_sanitised_on_console_assignment() {
        let mut reg = registry_with_locked_cvars();
        reg.execute_script("print_only \"hi\x07!\"");
        assert_eq!(reg.get_str("print_only"), "hi!");
    }

    use super::*;

    #[test]
    fn gap_032_default_binds_cover_every_retail_config_cfg_bind() {
        // Retail Build 10210 `cstrike/config.cfg` (`bind "KEY" "cmd"`), key names lowercased.
        let retail: &[(&str, &str)] = &[
            ("tab", "+showscores"),
            ("enter", "+attack"),
            ("escape", "cancelselect"),
            ("space", "+jump"),
            ("'", "+moveup"),
            ("+", "sizeup"),
            (",", "buyammo1"),
            ("-", "sizedown"),
            (".", "buyammo2"),
            ("/", "+movedown"),
            ("0", "slot10"),
            ("1", "slot1"),
            ("2", "slot2"),
            ("3", "slot3"),
            ("4", "slot4"),
            ("5", "slot5"),
            ("6", "slot6"),
            ("7", "slot7"),
            ("8", "slot8"),
            ("9", "slot9"),
            (";", "+mlook"),
            ("=", "sizeup"),
            ("[", "invprev"),
            ("]", "invnext"),
            ("`", "toggleconsole"),
            ("a", "+moveleft"),
            ("b", "buy"),
            ("c", "radio3"),
            ("d", "+moveright"),
            ("e", "+use"),
            ("f", "impulse 100"),
            ("g", "drop"),
            ("h", "+commandmenu"),
            ("i", "showbriefing"),
            ("k", "+voicerecord"),
            ("m", "chooseteam"),
            ("n", "nightvision"),
            ("o", "buyequip"),
            ("q", "lastinv"),
            ("r", "+reload"),
            ("s", "+back"),
            ("t", "impulse 201"),
            ("u", "messagemode2"),
            ("w", "+forward"),
            ("x", "radio2"),
            ("y", "messagemode"),
            ("z", "radio1"),
            ("uparrow", "+forward"),
            ("downarrow", "+back"),
            ("leftarrow", "+left"),
            ("rightarrow", "+right"),
            ("alt", "+strafe"),
            ("ctrl", "+duck"),
            ("shift", "+speed"),
            ("f1", "autobuy"),
            ("f2", "rebuy"),
            ("f5", "snapshot"),
            ("f10", "quit prompt"),
            ("ins", "+klook"),
            ("pgdn", "+lookdown"),
            ("pgup", "+lookup"),
            ("end", "force_centerview"),
            ("mwheeldown", "invnext"),
            ("mwheelup", "invprev"),
            ("mouse1", "+attack"),
            ("mouse2", "+attack2"),
            ("pause", "pause"),
        ];
        let reg = CVarRegistry::new_with_defaults();
        for (key, cmd) in retail {
            assert_eq!(reg.bind_for_key(key), Some(*cmd), "bind {key}");
        }
        // `~` is the same physical key as backquote and normalizes onto it.
        assert_eq!(reg.bind_for_key("~"), Some("toggleconsole"));
    }

    #[test]
    fn gap_177_spec_mode_and_toggleinset_forward_their_raw_arguments() {
        let mut reg = CVarRegistry::new_with_defaults();
        // The client parses the arguments (retail `0x10058380`), the registry forwards them as typed.
        let a = reg.execute_console_line("spec_mode 5 2");
        assert!(matches!(
            a.as_slice(),
            [EngineAction::SpecMode(args)] if args == &["5".to_string(), "2".to_string()]
        ));
        let a = reg.execute_console_line("spec_mode");
        assert!(matches!(a.as_slice(), [EngineAction::SpecMode(args)] if args.is_empty()));
        let a = reg.execute_console_line("spec_toggleinset");
        assert!(matches!(a.as_slice(), [EngineAction::SpecToggleInset]));
        // The retail console exposes both commands for completion.
        assert!(
            reg.completion_entries("spec_toggle", &[])
                .iter()
                .any(|e| e.fill == "spec_toggleinset" && !e.is_cvar)
        );
    }

    #[test]
    fn gap_219_nvgadjust_commands_step_the_overlay_alpha_like_client_dll() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.set_forward_unknown(true);
        assert_eq!(reg.nvg_adjust(), 110, "CHudNightVision init alpha");
        // Not held inputs: no ActionInput, not forwarded.
        assert!(reg.execute_script("+nvgadjust").is_empty());
        assert_eq!(reg.nvg_adjust(), 120);
        for _ in 0..30 {
            reg.execute_script("+nvgadjust");
        }
        assert_eq!(reg.nvg_adjust(), 220, "capped");
        assert!(reg.execute_script("-nvgadjust").is_empty());
        assert_eq!(reg.nvg_adjust(), 210);
        for _ in 0..30 {
            reg.execute_script("-nvgadjust");
        }
        assert_eq!(reg.nvg_adjust(), 30, "floored");
        // ResetHUD puts the alpha back to 110.
        reg.reset_nvg_adjust();
        assert_eq!(reg.nvg_adjust(), 110);
        // A key bound to +nvgadjust: press steps up, release (-nvgadjust) steps back down.
        reg.bind("j", "+nvgadjust");
        reg.handle_key_bind("j", true);
        assert_eq!(reg.nvg_adjust(), 120);
        reg.handle_key_bind("j", false);
        assert_eq!(reg.nvg_adjust(), 110);
    }

    #[test]
    fn gap_179_drawradar_and_hideradar_toggle_the_radar_enable_byte() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.set_forward_unknown(true);
        assert!(reg.radar_visible(), "CHudRadar::Init sets the byte to 1");
        assert!(reg.execute_script("hideradar").is_empty(), "not forwarded");
        assert!(!reg.radar_visible());
        assert!(reg.execute_script("drawradar").is_empty());
        assert!(reg.radar_visible());
        for cmd in ["drawradar", "hideradar"] {
            assert!(
                CVarRegistry::known_command_names().any(|n| n == cmd),
                "{cmd} must be completable"
            );
        }
    }

    #[test]
    fn gap_032_sizeup_sizedown_step_viewsize_by_ten_within_30_to_120() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.set("viewsize", "100");
        reg.execute_script("sizeup");
        assert_eq!(reg.get_f32("viewsize"), 110.0);
        reg.execute_script("sizeup");
        reg.execute_script("sizeup");
        assert_eq!(reg.get_f32("viewsize"), 120.0, "clamped at full screen");
        reg.execute_script("sizedown");
        assert_eq!(reg.get_f32("viewsize"), 110.0);
        for _ in 0..20 {
            reg.execute_script("sizedown");
        }
        assert_eq!(reg.get_f32("viewsize"), 30.0, "clamped at the minimum");
        // F10 in retail config.cfg is `quit prompt`: asks, plain `quit` does not.
        assert_eq!(
            reg.execute_script("quit prompt"),
            vec![EngineAction::QuitPrompt]
        );
        assert_eq!(reg.execute_script("quit"), vec![EngineAction::Quit]);
    }

    #[test]
    fn executes_cvars_binds_aliases_and_roundtrips_config() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert_eq!(reg.get_f32("sensitivity"), 3.0);

        let actions = reg.execute_console_line("sensitivity 1.85; map de_dust2");
        assert!((reg.get_f32("sensitivity") - 1.85).abs() < 1e-6);
        assert_eq!(actions, vec![EngineAction::LoadMap("de_dust2".into())]);

        reg.execute_console_line(r#"alias +cjump "+jump; +duck""#);
        let jump_actions = reg.execute_script("+cjump");
        assert_eq!(
            jump_actions,
            vec![
                EngineAction::ActionInput {
                    name: "jump".into(),
                    pressed: true
                },
                EngineAction::ActionInput {
                    name: "duck".into(),
                    pressed: true
                }
            ]
        );

        let saved = reg.serialize_config();
        let mut restored = CVarRegistry::new_with_defaults();
        restored.execute_script(&saved);
        assert!((restored.get_f32("sensitivity") - 1.85).abs() < 1e-6);
        assert_eq!(restored.bind_for_key("w"), Some("+forward"));
    }

    #[test]
    fn autocompletes_commands_cvars_and_maps() {
        let reg = CVarRegistry::new_with_defaults();
        let maps = vec![
            "de_aztec".to_string(),
            "de_dust".to_string(),
            "de_dust2".to_string(),
            "de_inferno".to_string(),
        ];

        let (done, list) = reg.complete("map de_d", &maps);
        assert_eq!(done.as_deref(), Some("map de_dust"));
        assert_eq!(list, vec!["de_dust", "de_dust2"]);

        let (done_cvar, _) = reg.complete("cl_crosshair_co", &maps);
        assert_eq!(done_cvar.as_deref(), Some("cl_crosshair_color"));
    }

    #[test]
    fn parses_real_steam_config_if_present() {
        let cfg_path = r"D:\SteamLibrary\steamapps\common\Half-Life\cstrike\config.cfg";
        let Ok(text) = std::fs::read_to_string(cfg_path) else {
            return;
        };
        let mut reg = CVarRegistry::new_with_defaults();
        reg.execute_script(&text);
        assert!(reg.get_f32("sensitivity") > 0.0);
        assert!(reg.binds().len() >= 5);
    }

    #[test]
    fn rejects_non_finite_cvars_and_preserves_buy_commands() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.set("sensitivity", "nan");
        assert_eq!(reg.get_f32("sensitivity"), 0.0);
        reg.set("sensitivity", "inf");
        assert_eq!(reg.get_f32("sensitivity"), 0.0);
        reg.set("fps_max", "-inf");
        assert_eq!(reg.get_i32("fps_max"), 0);

        assert_eq!(reg.execute_script("buy"), vec![EngineAction::OpenBuyMenu]);
        assert_eq!(
            reg.execute_script("buyequip"),
            vec![EngineAction::OpenBuyEquipMenu]
        );
        assert_eq!(
            reg.execute_script("buyammo1"),
            vec![EngineAction::BuyItem("buyammo1".into())]
        );
        assert_eq!(
            reg.execute_script("buyammo2"),
            vec![EngineAction::BuyItem("buyammo2".into())]
        );
        assert_eq!(
            reg.execute_script("primammo"),
            vec![EngineAction::BuyItem("primammo".into())]
        );
        assert_eq!(
            reg.execute_script("secammo"),
            vec![EngineAction::BuyItem("secammo".into())]
        );
    }

    #[test]
    fn phase11_cvar_flags_protection_and_actions() {
        let mut reg = CVarRegistry::new_with_defaults();
        reg.register("sv_test_sp", "0", CVarFlags::SPONLY, "");
        reg.register("sv_test_cheat", "0", CVarFlags::CHEAT, "");
        reg.register("sv_test_print", "a", CVarFlags::PRINTABLEONLY, "");
        reg.register("sv_test_trim", "a", CVarFlags::NOEXTRAWHITESPACE, "");
        reg.register("sv_test_secret", "hunter2", CVarFlags::PROTECTED, "");

        let mp_no_cheats = CvarSetContext {
            trusted: false,
            multiplayer: true,
            cheats_enabled: false,
        };
        assert!(
            reg.set_with_context("sv_test_sp", "1", mp_no_cheats)
                .is_err()
        );
        assert!(
            reg.set_with_context("sv_test_cheat", "1", mp_no_cheats)
                .is_err()
        );
        assert!(
            reg.set_with_context(
                "sv_test_cheat",
                "1",
                CvarSetContext {
                    trusted: false,
                    multiplayer: true,
                    cheats_enabled: true,
                },
            )
            .unwrap()
        );
        assert_eq!(reg.get_str("sv_test_cheat"), "1");

        reg.set_with_context("sv_test_print", "hi\x07\x7F!", mp_no_cheats)
            .unwrap();
        assert_eq!(reg.get_str("sv_test_print"), "hi!");
        reg.set_with_context("sv_test_trim", "  padded  ", mp_no_cheats)
            .unwrap();
        assert_eq!(reg.get_str("sv_test_trim"), "padded");

        assert_eq!(
            reg.vars()
                .get("sv_test_secret")
                .unwrap()
                .public_rules_value(),
            "1"
        );
        reg.set("sv_test_secret", "");
        assert_eq!(
            reg.vars()
                .get("sv_test_secret")
                .unwrap()
                .public_rules_value(),
            "0"
        );

        assert_eq!(
            reg.execute_script("record mydemo"),
            vec![EngineAction::RecordDemo("mydemo".into())]
        );
        assert_eq!(reg.execute_script("stop"), vec![EngineAction::StopDemo]);
        assert_eq!(reg.execute_script("stopdemo"), vec![EngineAction::StopDemo]);
        assert_eq!(
            reg.execute_script("timedemo bench"),
            vec![EngineAction::TimeDemo("bench".into())]
        );
        assert_eq!(
            reg.execute_script("setmaster add 127.0.0.1:27010"),
            vec![EngineAction::SetMaster(vec![
                "add".into(),
                "127.0.0.1:27010".into(),
            ])]
        );
    }

    #[test]
    fn default_wheel_binds_and_inventory_commands_are_registered() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert_eq!(reg.bind_for_key("mwheelup"), Some("invprev"));
        assert_eq!(reg.bind_for_key("mwheeldown"), Some("invnext"));
        assert_eq!(reg.bind_for_key("mouse1"), Some("+attack"));
        assert_eq!(reg.bind_for_key("mouse2"), Some("+attack2"));

        reg.set_forward_unknown(true);
        assert_eq!(
            reg.handle_key_bind("mwheelup", true),
            vec![EngineAction::InvPrev]
        );
        assert!(reg.handle_key_bind("mwheelup", false).is_empty());
        assert_eq!(
            reg.handle_key_bind("mwheeldown", true),
            vec![EngineAction::InvNext]
        );
        assert!(reg.handle_key_bind("mwheeldown", false).is_empty());
    }

    #[test]
    fn wait_defers_remaining_script_commands_and_guards_overflow() {
        let mut reg = CVarRegistry::new_with_defaults();
        let out = reg.execute_script("echo a; wait; echo b; wait 2; echo c");
        assert!(out.is_empty());
        assert_eq!(reg.pending_wait_count(), 3);
        assert!(reg.log_lines().iter().any(|l| l.text == "a"));
        assert!(!reg.log_lines().iter().any(|l| l.text == "b"));

        // Frame 1: `echo b` runs and stops at `wait 2`.
        assert!(reg.tick_wait_queue().is_empty());
        assert!(reg.log_lines().iter().any(|l| l.text == "b"));
        assert!(!reg.log_lines().iter().any(|l| l.text == "c"));

        // Frame 2: second wait decrements (still 1 frame left).
        assert!(reg.tick_wait_queue().is_empty());
        assert!(!reg.log_lines().iter().any(|l| l.text == "c"));

        // Frame 3: `echo c` executes.
        assert!(reg.tick_wait_queue().is_empty());
        assert!(reg.log_lines().iter().any(|l| l.text == "c"));
        assert_eq!(reg.pending_wait_count(), 0);

        // Alias containing `wait` defers remaining alias commands as well.
        reg.execute_script("alias step_test \"echo s1; wait; echo s2\"; step_test");
        assert!(reg.log_lines().iter().any(|l| l.text == "s1"));
        assert!(!reg.log_lines().iter().any(|l| l.text == "s2"));
        let _ = reg.tick_wait_queue();
        assert!(reg.log_lines().iter().any(|l| l.text == "s2"));

        // Bounded queue guard prevents runaway scripts from hanging or OOM.
        let flood = "wait; ".repeat(MAX_WAIT_QUEUE + 50);
        let _ = reg.execute_script(&flood);
        assert!(reg.pending_wait_count() <= MAX_WAIT_QUEUE);
    }

    #[test]
    fn bindtoggle_incrementvar_multvar_condump_userinfo_and_classic_defaults() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert_eq!(reg.get_str("s_occfactor"), "0");
        assert_eq!(reg.get_str("snd_occlusion"), "0");
        assert_eq!(reg.get_str("cl_hd_models"), "0");
        assert_eq!(reg.get_str("room_type"), "0");
        assert_eq!(reg.get_str("room_off"), "0");
        assert_eq!(reg.get_str("s_lerping"), "1");
        assert_eq!(reg.get_str("hisound"), "1");
        assert_eq!(reg.get_str("cl_yawspeed"), "210");
        assert_eq!(reg.get_str("cl_pitchspeed"), "225");
        assert_eq!(reg.get_str("cl_anglespeedkey"), "0.67");

        reg.set("crosshair", "1");
        let _ = reg.execute_script("bindtoggle x crosshair");
        assert_eq!(reg.bind_for_key("x"), Some("toggle crosshair"));
        let _ = reg.execute_script("incrementvar crosshair 0 1 1");
        assert_eq!(reg.get_str("crosshair"), "0");
        let _ = reg.execute_script("incrementvar crosshair 0 1 1");
        assert_eq!(reg.get_str("crosshair"), "1");

        reg.set("sensitivity", "2");
        let _ = reg.execute_script("multvar sensitivity 1 5 1.5");
        assert_eq!(reg.get_str("sensitivity"), "3");
        let _ = reg.execute_script("multvar sensitivity 1 5 3");
        assert_eq!(reg.get_str("sensitivity"), "5");

        assert_eq!(
            reg.execute_script("condump mylog.txt"),
            vec![EngineAction::ConDump(Some("mylog.txt".into()))]
        );
        let _ = reg.execute_console_line("echo dump_probe");
        assert!(reg.format_console_dump().contains("dump_probe"));

        let _ = reg.take_dirty_userinfo();
        reg.set("cl_autowepswitch", "0");
        let dirty = reg.take_dirty_userinfo();
        assert!(
            dirty
                .iter()
                .any(|(k, v)| k == "_cl_autowepswitch" && v == "0")
        );
        assert_eq!(reg.get_str("_cl_autowepswitch"), "0");
    }

    #[test]
    fn task9_cfg_diff_and_demo_voice_commands() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert!(reg.diff_default_cvars().is_empty());

        for name in [
            "sv_showimpacts",
            "sv_grenade_trajectory",
            "sv_showhitboxes",
            "mp_buy_anywhere",
            "mp_warmup_mode",
            "cl_showspeed",
            "cl_showkeys",
            "cl_crosshair_dot",
            "cl_crosshair_outline",
            "cl_crosshair_t",
            "cl_crosshair_gap",
            "cl_mute_enemy_team",
            "sv_damage_print",
            "mp_knife_round",
        ] {
            assert_eq!(reg.get_str(name), "0", "{name} must default to 0");
        }
        assert_eq!(reg.get_str("sv_grenade_trajectory_time"), "8");

        reg.set("cl_showspeed", "1");
        reg.set("sensitivity", "2.5");
        let diffs = reg.diff_default_cvars();
        assert_eq!(diffs.len(), 2);
        assert!(
            diffs
                .iter()
                .any(|(n, v, d)| *n == "cl_showspeed" && *v == "1" && *d == "0")
        );
        assert!(
            diffs
                .iter()
                .any(|(n, v, d)| *n == "sensitivity" && *v == "2.5" && *d == "3.0")
        );
        let _ = reg.execute_script("cfg_diff");
        assert!(
            reg.log_lines()
                .iter()
                .any(|l| l.text.contains("2 modified CVars"))
        );

        assert_eq!(
            reg.execute_script(
                "demo_timescale 0.5; demo_pause; demo_resume; demo_togglepause; demo_goto 12.5"
            ),
            vec![
                EngineAction::DemoTimescale(0.5),
                EngineAction::DemoPause,
                EngineAction::DemoResume,
                EngineAction::DemoTogglePause,
                EngineAction::DemoGoto(12.5),
            ]
        );
        assert_eq!(
            reg.execute_script("voice_scale_player 3 0.75"),
            vec![EngineAction::VoiceScalePlayer {
                slot: 3,
                scale: 0.75
            }]
        );
    }

    #[test]
    fn gap_169_setaddons_folder_sets_the_addons_cvar() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert_eq!(reg.get_str("_cl_addons_folder"), "0");
        reg.execute_script("_setaddons_folder 1");
        assert_eq!(reg.get_str("_cl_addons_folder"), "1");
        reg.execute_script("_setaddons_folder 0");
        assert_eq!(reg.get_str("_cl_addons_folder"), "0");
    }

    #[test]
    fn gap_121_demoplayer_module_commands_map_to_actions() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert_eq!(
            reg.execute_script("dem_jump 12.5"),
            vec![EngineAction::DemoJump(12.5)]
        );
        assert_eq!(
            reg.execute_script("dem_pause 1"),
            vec![EngineAction::DemoPause]
        );
        assert_eq!(
            reg.execute_script("dem_pause 0"),
            vec![EngineAction::DemoResume]
        );
        assert_eq!(
            reg.execute_script("dem_speed 0.5"),
            vec![EngineAction::DemoTimescale(0.5)]
        );
        assert_eq!(
            reg.execute_script("dem_forcehltv 1"),
            vec![EngineAction::DemoForceHltv(true)]
        );
        assert_eq!(
            reg.execute_script("dem_start"),
            vec![EngineAction::DemoStart]
        );
        assert_eq!(
            reg.execute_script("dem_save mydemo"),
            vec![EngineAction::DemoSave("mydemo".into())]
        );
        // A missing argument prints the usage and queues nothing.
        assert!(reg.execute_script("dem_jump").is_empty());
        assert!(reg.execute_script("dem_speed fast").is_empty());
    }

    #[test]
    fn gap_248_cancelselect_command_and_escape_bind_dispatch_toggle_menu() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert!(
            KNOWN_COMMANDS
                .iter()
                .any(|(name, _)| *name == "cancelselect"),
            "cancelselect must be in KNOWN_COMMANDS"
        );
        assert_eq!(
            reg.execute_script("cancelselect"),
            vec![EngineAction::ToggleMenu]
        );
        assert_eq!(
            reg.handle_key_bind("escape", true),
            vec![EngineAction::ToggleMenu]
        );
    }

    #[test]
    fn gap_284_plus_minus_graph_emit_client_hold_actions() {
        let mut reg = CVarRegistry::new_with_defaults();
        assert!(KNOWN_COMMANDS.iter().any(|(n, _)| *n == "+graph"));
        assert!(KNOWN_COMMANDS.iter().any(|(n, _)| *n == "-graph"));
        assert_eq!(
            reg.execute_script("+graph"),
            vec![EngineAction::ActionInput {
                name: "graph".into(),
                pressed: true,
            }]
        );
        assert_eq!(
            reg.execute_script("-graph"),
            vec![EngineAction::ActionInput {
                name: "graph".into(),
                pressed: false,
            }]
        );
        reg.bind("n", "+graph");
        assert_eq!(
            reg.handle_key_bind("n", true),
            vec![EngineAction::ActionInput {
                name: "graph".into(),
                pressed: true,
            }]
        );
        assert_eq!(
            reg.handle_key_bind("n", false),
            vec![EngineAction::ActionInput {
                name: "graph".into(),
                pressed: false,
            }]
        );
    }

    #[test]
    fn gap_150_151_r_shadows_and_r_traceglow_are_registered_with_the_hw_dll_defaults() {
        // hw.dll cvar structs at `0x10322c18` (`r_shadows`) and `0x10322c90` (`r_traceglow`):
        // default "0", no flags.
        let reg = CVarRegistry::new_with_defaults();
        for name in ["r_shadows", "r_traceglow"] {
            assert_eq!(reg.get_str(name), "0", "{name}");
            assert!(!reg.get_bool(name));
        }
        // `cl_shadows` is client.dll's own (`0x10050d55`, default "1", archived).
        assert_eq!(reg.get_str("cl_shadows"), "1");
    }

    #[test]
    fn gap_156_camera_cvars_have_client_dll_defaults_and_commands_set_cam_command() {
        let mut reg = CVarRegistry::new_with_defaults();
        for (name, value) in [
            ("cam_command", "0"),
            ("cam_snapto", "0"),
            ("cam_idealyaw", "90"),
            ("cam_idealpitch", "0"),
            ("cam_idealdist", "64"),
            ("c_maxpitch", "90.0"),
            ("c_minpitch", "0.0"),
            ("c_maxyaw", "135.0"),
            ("c_minyaw", "-135.0"),
            ("c_maxdistance", "200.0"),
            ("c_mindistance", "30.0"),
        ] {
            assert_eq!(reg.get_str(name), value, "{name}");
        }
        assert!(reg.execute_script("thirdperson").is_empty());
        assert_eq!(reg.get_str("cam_command"), "1");
        reg.execute_script("firstperson");
        assert_eq!(reg.get_str("cam_command"), "2");
        // The hold keys are input actions.
        let actions = reg.execute_script("+camin; +campitchup");
        assert_eq!(actions.len(), 2);
    }

    #[test]
    fn gap_016_missing_retail_build_10210_cvars_have_exact_defaults_and_flags() {
        let reg = CVarRegistry::new_with_defaults();
        for (name, expected_val, expect_server_flag) in [
            ("sv_stats", "1", false),
            ("sv_logblocks", "0", true),
            ("fakelag", "0.0", false),
            ("fakeloss", "0.0", false),
            ("coop", "0", true),
            ("deathmatch", "0", true),
            ("skill", "1", false),
            ("clockwindow", "0.5", false),
            ("cl_solid_players", "1", false),
            ("cl_resend", "6.0", false),
            ("developer", "0", false),
            ("cl_gaitestimation", "1", false),
            ("gl_zmax", "4096", false),
        ] {
            let cv = reg
                .get(name)
                .unwrap_or_else(|| panic!("missing Build 10210 CVar `{name}`"));
            assert_eq!(cv.value, expected_val, "{name} default mismatch");
            assert_eq!(
                cv.flags.contains(CVarFlags::SERVER),
                expect_server_flag,
                "{name} SERVER flag mismatch"
            );
        }
    }
}
