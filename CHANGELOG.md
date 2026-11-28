# Changelog

All notable changes to `cs16-rs` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [1.0.0] - 2026-11-29

First stable `1.0.0` release of **`cs16-rs`**, closing all **304 / 304** items from the exhaustive zero-gap Steam Build 10210 parity audit (`291 VERIFIED` implementations + `13 INVALID-CONFIRMED` claims independently proven against retail Build 10210 DLLs and `cstrike/delta.lst`), completing two rounds of red-team binary disassembly and security hardening (`RT1` + `RT2`), finishing Lane E AMXX/Mod/Browser VGUI2 parity, and adding opt-in FSR 1.0 & Hybrid RTX rendering (`r_fsr 0` / `r_rtx 0`).

### Added & Changed

- **304 / 304 Exhaustive Zero-Gap Parity Closure (Steam Build 10210):**
  - Closed every tracked item across all 7 audit tracks (`T1` Engine/Proto/Server/HLTV/Master: 77, `T2` Cross-Cutting Weapons/Anim/Sound: 16, `T3` Client Render/Audio/Prediction/Demo: 59, `T4` Client UI/HUD/VGUI2/CVars/Binds: 54, `T5` Game Rules/Entities/ZBots: 61, `T6` Browser/Web/Mod Ecosystem: 33, `T8` Docs/Portal/Packaging/Python Safety: 4) — **`291 VERIFIED`** implementations and **`13 INVALID-CONFIRMED`** audit claims independently proven against retail `mp.dll`, `swds.dll`, `hw.dll`, `client.dll`, `DemoPlayer.dll`, and `cstrike/delta.lst`.
  - Delivered retail Build 10210 server & client fidelity across server hitbox bone posing (`SV_StudioSetupBones`), `CVoiceGameMgr` team/dead/observer voice routing with pure-Rust `oxideav-speex` + `opus-pure` codecs, mid-game `HLDEMO` v5 recording & `DemoPlayer.dll` `dem_forcehltv` roaming spectator playback, persistent `custom.hpk` (`hpk_maxsize`, `hpklist`/`hpkextract`/`hpkremove`/`hpkval`), `r_shadows` pelvis-bone `shadow_circle.spr` + `r_traceglow` studio occlusion, `GL_EXP2` fog, `kRenderFxGlowShell` chrome orbit, bonemerged `p_*.mdl` body inheritance, retail `CleanUpMap` / voting / mover / ZBot parity, `svc_stufftext` filtering & `Cmd_ExecuteString` precedence, and exact `SV_Impact` velocity restoration.
- **Red-Team Binary Parity & Security Hardening (`RT1` + `RT2`):**
  - Resolved all 10 red-team binary disassembly discrepancies (`GAP-004`, `GAP-043`, `GAP-090`, `GAP-106`, `GAP-116`, `GAP-137`, `GAP-143`, `GAP-147`, `GAP-149`, `GAP-240`) with regression tests pinned to retail `swds.dll`/`mp.dll`/`hw.dll`/`client.dll` VAs.
  - **`SEC-01..19` Network, Auth, RCON, Relay & Master Server Hardening:**
    - Replaced deterministic RCON challenge generation with per-server OS-entropy keyed SipHash challenges, constant-time `rcon_password` comparison, single-use challenge invalidation on failed authentication, and active-ban-preserving failure-table eviction (`SEC-07`, `SEC-10`, `SEC-11`).
    - Added IPv4-mapped IPv6 (`::ffff:a.b.c.d`) normalization and IPv6/CIDR ban matching across `addip`/`SV_FilterPacket`/RCON auto-bans, plumbed remote client IPs from WebSocket & WebTransport transports (`PacketTransport::peer_ip` -> `Server::set_peer_ip`) with active-slot-protected LRU eviction (`MAX_PEER_IPS = 4096`) and disconnect cleanup, silenced banned non-OOB packet replies behind rate/budget guards, rejected negative/`NaN` ban durations, and keyed `OobLimiter`/`ChallengeIssuer` by normalized base IP (`SEC-01..06`, `SEC-09`).
    - Registered `sv_allow_legacy_queries` defaulting to `"0"` to block unchallenged legacy OOB query amplification (`SEC-08`).
    - Hardened `cs-relay` with bounded pre-upgrade worker permits (`WorkerPermit`), bounded `mpsc::sync_channel(64)` + `2 s` TCP write timeout + rate-limited WebSocket `Ping` frames, `allow_rcon` defaulting to `false` (explicit `--allow-rcon` / `--relay-allow-rcon` opt-in), strict `challenge rcon` gating, and exact `5|9`-byte A2S `U`/`V`/`W` validation (`SEC-12..15`).
    - Hardened `cs-master` with per-IP & global UDP `0x31` rate limits and a uniform unverified `12`-entry page cap regardless of cursor, a non-blocking off-loop bounded HTTP worker pool (`HttpBridge`: 16 workers, 64 queue) with a `250 ms` absolute connection deadline, per-IP caps on registered servers (`16`), challenges (`32`), and lobbies (`8`, IPv4-mapped normalized), configurable `--allow-origin` CORS (default strict same-origin), and mandatory 128-bit OS-entropy capability `signal_token` authorization synced into Web P2P invites (`#signal_token` / `X-Lobby-Token`) (`SEC-16..19`).
  - **Parser, Archive & Webhook Security (`BSP-1..5`, `MDL-1`, `ARCHIVE-1`, `MANIFEST-1..2`, `TRANSFER-1..3`):**
    - Eliminated slice-index, UTF-8 animated-texture, `i64` decal-grid wrap, multi-GiB aliased texture/submodel OOM (`4096`-texture / `32M`-pixel caps), and debug signed-overflow panics in `cs-assets/src/bsp.rs` (`BSP-1..5`), plus `Vec::with_capacity(present_events)` budget enforcement in `mdl.rs` (`MDL-1`).
    - Enforced `wasm32`-safe `checked_add` ZIP offsets (`ARCHIVE-1`), full TOML escaping & unclosed multiline array / port-`0` rejection (`MANIFEST-1..2`), duplicate `entry.id` approval guards, explicit `http_hosts` consent prior to mount/load, and immediate download buffer release (`TRANSFER-1..3`).
    - Wired pure-Rust `rustls` + `webpki-roots` HTTPS webhooks with post-DNS SSRF filtering (including IPv6 6to4 & SIIT ranges) and strict HTTP request-line validation (`GAP-207`).
- **Lane E Mod Ecosystem, AMXX & Browser VGUI2 Completion:**
  - **`GAP-203` AMXX Pawn 3.2 VM & Module Parity:** Complete `ham_const.inc` (`0..=481`) table with live synthetic weapon handles, canonical `EV_ENT_*` (`0..=5`), `cellarray`/`celltrie` container natives, live `register_event`/`register_message` wire interception & `set_msg_block(..., BLOCK_ONCE)`, disjoint `CMD_CID_BASE` command enumeration, `OP_FLOAT_ROUND` rounding modes, and leak-free `PawnVm` heap reclamation across repeating `set_task` & `ExecuteForward` calls.
  - **Polyglot Mod Host, Python 3 & C++20 SDK:** Added Python 3 `HookId` callbacks (`UpdateClientData`, `GetWeaponData`, `AddToFullPack`, event overrides), per-call SplitMix64 RNG seeds with deterministic `.py`/`.csmod` `FaultDump` replay, `NVaultStore`/`LeaderboardStore` RFC 8259 JSON persistence, live `EngineSnapshot` propagation (`public_cvars()` redacting `PROTECTED` secrets + live ping/loss), per-mod timer IDs, Python VM arithmetic-overflow/OOM/nesting-depth (`64`) guards (`GAP-303`/`GAP-304`), C++20 `CS16_EXPORT_PLUGIN()` covering all 11 ABI v2 exports, `#[cs_mod_cmd]` exact-verb matching, `ClientModHost` storage/exec propagation, and `ServerExec` quote-aware multi-line `.cfg`/`.rc` execution (`<= 256 KiB`), command dispatch, `banid`/`addip` connect enforcement, `csmod_plant_c4`, and `mod_unload` watcher cleanup.
  - **Showcase Mod Fixes:** Updated `retakes` (live armed ticking C4 plant), `multi_1v1.py` (trace-validated spawn clearance & disconnect cleanup), `zombie_plague` (stock retail models/sounds, tripwire `LaserMine`, `Frost Grenade`), `csdm` (identity-keyed preferences & weaponbox cleanup), `mapmanager` (UTC `thetime` & initial map cache), `admin` (flag/immunity/auth-ID hardened `banid`/`kick`), plus `gungame`, `statsx`, `semiclip`, `restmenu`, and community `.py` plugin fixes.
  - **Browser (`cs-web` + `web/`) VGUI2, Audio & VFS Completion:** Full DOM-to-`egui` VGUI2 dialogs & `ClientScheme`/`TrackerScheme` fonts, `spec_pip` 3D & overview inset, `m_filter`/`m_customaccel`/zoom mouse parity, `getUserMedia`/`AudioWorklet` mic capture + 29 deterministic `RoomDsp` IR presets + race-free audio mixer, `OPFS` + chunked IndexedDB + `.zip` VFS import, `svc_stufftext` shell parity, `Hor+`/`viewmodel_fov` projection, disconnect mod-asset unmounting on both desktop and browser, Web P2P `#signal_token`/`X-Lobby-Token` sync, and portal light/dark/print theming + single-pass syntax highlighter (`xtask`).
- **Track 7 Opt-In FSR 1.0 + Hybrid RTX, Stability & Verification:**
  - Added opt-in **FSR 1.0** (`r_fsr 0`) and **Hybrid RTX** (`r_rtx 0`) rendering pipelines with bit-identical vanilla restore verified on `de_dust2` and `de_aztec`.
  - Fixed Windows default 2 MiB test-thread stack overflow in `phase14_zbot_arena` via boxed per-phase helper (`cs-game` passes `825/825` without `RUST_MIN_STACK`), fixed `v1_true_1to1_release_gate` (`5/5` green under parallel execution with serialized headless GPU lock), fixed `ClientScheme.res` Windows GDI font-height scaling for retail buy-menu ammo captions, added the Xiph/Speex BSD-3-Clause notice to `THIRD-PARTY-NOTICES.md` and `docs/LICENSING.md`, refreshed all 8 showcase screenshots at `1920x1080` Full HD and the supersampled `1280x720` `30 FPS` `de_dust2` gameplay preview (`.github/assets/`), and completed full Wave 3 verification (**`3,315`** passing workspace tests across **`265`** targets under `CS16_REQUIRE_RETAIL=1`, `0` failed, `4` ignored).

---

## [0.4.0] - 2026-11-26

Major release delivering the **1-to-1 Steam Build 10210 Visual, Audio, UI & Bot Fidelity Overhaul** alongside the **Interactive Developer Portal (`/docs/`)**, **15-Plugin Hub (`/mods/`)**, **Live Browser Python Mod Playground (`/playground/`)**, and two new competitive gamemodes (**Retakes** in Rust WASM and **Multi-1v1 Arena Ladder** in Python 3).

### Added

- **1-to-1 Steam Build 10210 UI, HUD, Menus & Options Overhaul (Stage 1):**
  - **HiDPI Physical-Pixel Grid & Input Routing:** Locked VGUI2 and HUD rendering to exact 1:1 physical pixels (`pixels_per_point = 1.0`), authentic `CCSBuyMenu` (`BuyRifles_CT.res` `B-4-2` hotkey navigation with matching `.tga` weapon previews and `ItemInfo` prices/caliber/RPM stats), authentic `DrawWList` weapon-bucket switcher (removing the non-vanilla `[1..5]` bottom bar), dynamic CS 1.6 crosshair scaling, `sniper_scope.spr` scopes, `BarTime` defuse/plant bars, 80° GoldSrc DeathCam roll tilt, `New Game` Bots tab, and all 7 live Options tabs with zero dead controls.
  - **StudioModel Viewmodels, 3rd-Person Animation & Crimson Blood:** Exact GoldSrc backface culling, right-hand viewmodel mirror normal preservation, depth-range isolation, live BSP world lighting on first-person `v_*.mdl` hands/weapons, silencer visual persistence across reloads/holsters, 3rd-person player/bot gait & pitch/yaw aim blending, and vivid crimson blood sprites & wall decals.
  - **Authentic GoldSrc Audio & Footsteps:** Crisp dry `SND_Spatialize` default (removing fake occlusion muffling and pitch jitter), firing all `.mdl` `5004` weapon animation keyframe events, echo-free 300 ms predicted material footsteps, and exact `HUD_PRINTRADIO` wire formatting (`Player @ Location (RADIO): Message`).
  - **1-to-1 `CCSBot` AI & Server Gameplay Parity:** Continuous ZBot movement steering, freeze-time economy buying, knife rollout on round start, tick-0 buyzone `SIGNAL_BUY` & complete classic weapon aliases (`ak47`, `m4a1`, `awp`, `vesthelm`, etc.), weapon special states, C4/observer parity, and server-side footstep PAS filtering.
  - **Native + Browser HUD `TE_TEXTMESSAGE` & `DRC_CMD_MESSAGE` Glue:** Wired `RenderEffect::TextMessage` (`player.hud(...)`) through `ViewBuilder` and `SvcMessage::Director` `DRC_CMD_MESSAGE` (`player.dhud(...)`) through `HudState::handle` with channel replacement, 8-banner DHUD stacking, multi-line layout, and automatic expiration on both Native (`cs-client`) and Browser (`cs-web`) HUDs.
- **Competitive Gamemodes (15 Built-In Plugins Total):**
  - **`mods/gamemodes/retakes/` (Rust -> WASM, `#![forbid(unsafe_code)]`):** 3T vs 4CT Bombsite A/B retake scenarios with tuned spawn/site presets for `de_dust2`, `de_inferno`, `de_nuke`, `de_mirage`, `de_train` + custom map fallback, Pistol/Force-Buy/Full-Buy round cycle, CT defuser allocation, GoldSrc `/guns` preference menu + max-1-per-team AWP lottery, win-streak team rotation/scramble (`retakes_scramble_streak`), admin overrides, and bilingual EN/RU DHUD+HUD banners.
  - **`mods/gamemodes/multi_1v1.py` (Zero-Compile Python 3):** Competitive Arena `1..N` ladder (`Arena 1 [Server Champion]` .. `Arena N`) with winner-up/loser-down promotion, odd-player wait queue, spatial arena isolation + cross-arena damage guard, `/guns` Rifle/Pistol/AWP preference resolution, persistent Elo ratings + Arena-1 crown defenses, and bilingual EN/RU `/top1v1` & `!rank` commands.
- **Static Developer Portal (`/docs/`) & Plugin Hub (`/mods/`):**
  - Added `xtask/src/docs_gen.rs` and `xtask/src/mods_hub_gen.rs` (`cargo xtask docs-build` and integrated into `cargo xtask web-build --release` + GitHub Pages deployment).
  - `/docs/` generates 6 interactive Steam-2003 VGUI2 pages indexing all `52` `HookId` variants (with 5-language code tabs), `92` SDK API methods, `736` CVars & console commands, `138` AMXX natives + `25` stock plugin upgrades + live `.sma` converter, interactive GoldSrc Menu/HUD/VFX studio, and `Ctrl+K` instant search.
  - `/mods/` dynamically discovers all 15 built-in plugins across `mods/{std,community,gamemodes}` with searchable cards, source browser, 1-click `.py`/`.csmod` downloads, `plugins.json` contract, and *"Open in Playground"* handoff.
- **Live Browser Python Mod Playground (`/playground/`):**
  - Wired `ServerModHost` + pure-Rust `cs-mod-py` (`#![forbid(unsafe_code)]`, `wasm32`-clean) into `cs-local` and `cs-web` with JS-callable `reloadPythonPlugin` (`< 5 ms` hot-reload latency), `unloadPythonPlugin`, `modResmonJson`, `drainModLogsJson`, `execCommand`, and pre-session plugin queueing.
  - Shipped `web/playground/` split-pane VGUI2 code editor with synchronized line gutter & Python syntax highlight overlay, 4 starter templates (`vampire_shockwave.py`, `golden_ak_damager.py`, `moon_gravity_parachute.py`, `vip_menu.py`), live `< 5 ms` reload latency badge, ResMon fuel/calls panel, 1-click test actions, `?mod=<id>` import from `/mods/`, shared 5-link portal navbar across `/`, `/admin`, `/docs/`, `/playground/`, `/mods/`, and updated `web/sw.js` (`cs16-rs-shell-v5`).
- **Refreshed 1-to-1 Release Showcase Media:**
  - Re-captured all 8 `1280x720` screenshots (`.github/assets/shot-*.jpg`) and dual-format `800x450` animated `de_dust2` gameplay preview (`.github/assets/gameplay-preview.webp` + `.github/assets/gameplay-preview.gif` fallback) on the perfected 1-to-1 `--release` build.

---

## [0.3.0] - 2026-11-26

Milestone release reaching **`100.0%` Parity Ledger completion** (`1,783 / 1,783` tracked items across all 15 categories), introducing a **1-Click Clean-Room Instant Demo (`dm_rusthouse`)** playable in the browser or natively with zero external Valve files, zero-`unsafe` Rust guest mod export macros, animated gameplay showcase footage, and verified production **`--release` LTO** benchmarks head-to-head against retail Steam `hlds.exe` (Build 10210).

### Added

- **1-Click Browser & Native Instant Demo (`dm_rusthouse` Clean-Room Pack):**
  - Procedural 100% clean-room `cs_assets::demo_pack` builder (`0` Valve bytes, GPL-3.0-or-later) synthesizing a symmetric `BSP v30` arena (`maps/dm_rusthouse.bsp`) with baked GoldSrc RGB lightmaps, valid PVS, and exact Hull 0/1/2/3 clipnodes, prebaked ZBot `maps/dm_rusthouse.nav`, retro `WAD3` textures, articulated `MDL v10` player and weapon viewmodels, `SPR v2` HUD/muzzle/smoke sprites, and synthesized PCM `.wav` audio cues in memory in `< 150 ms`.
  - Wired into `cs-web` + `web/index.html` / `web/app.js` (**`▶ Play Instant Demo (No Steam Files Needed — 5v5 Bots on dm_rusthouse)`**) and native `cs-client --demo` / `cs-server --demo`. Mounts strictly as a lowest-priority VFS fallback layer only when explicitly launched so retail Steam files are never shadowed.
- **100.0% Parity Ledger Completion — Server-Side HTTP/3 `WebTransport` Datagrams (`web_transport_webtransport_datagrams`):**
  - Pure-Rust, `#![forbid(unsafe_code)]` native HTTP/3 WebTransport datagram endpoint (`crates/cs-transport/src/wt_native.rs`) powered by `wtransport` / `quinn` + `rustls` (`ring` crypto provider, zero `aws-lc-rs` native build dependencies), keeping `wasm32-unknown-unknown` zero-bloat.
  - Supports automatic ephemeral ECDSA P-256 self-signed certificates advertised via `GET /api/server-info` (`cert_sha256_base64` / `cert_sha256_hex`) for browser `serverCertificateHashes`, plus optional `--wt-cert` / `--wt-key` production PEM TLS and `--webtransport-port <port>`.
  - Updated `web/transport.js` (`WebGameTransport`) to negotiate WebTransport datagrams automatically with seamless WebSocket fallback, closing `docs/parity/web.toml` to **`100.0%` implemented** (`96.6%` automated test coverage).
- **Zero-`unsafe` Rust Guest Mod Export Macros & Repo Hygiene:**
  - Added `cs16_wasm_host_bridge!` and `cs16_wasm_exports!` macros in `cs-mod-sdk` and migrated all shipped Rust showcase mods (`std_admin`, `std_statsx`, `csdm`, `gungame`, `zombie_plague`) plus `README.md` / `docs/MODDING.md` snippets and compile-tested them under `#![forbid(unsafe_code)]`.
  - Pruned stale worktrees and removed 29 merged leftover `worktree-agent-*` local branches.
- **Headless Gameplay Recording & Showcase Upgrade:**
  - Added `--record-dir <dir> --record-frames <N> --record-fps <fps>` deterministic fixed-step headless capture to `cs-client`, recorded the animated `de_dust2` gameplay preview (`.github/assets/gameplay-preview.webp`, `800x450` @ `22 FPS`, `3.37 MiB`) and clean-room `dm_rusthouse` Instant Demo showcase (`.github/assets/shot-instant-demo.jpg`), and upgraded `xtask visual-diff` to automatically target `target/release/` when compiled in release mode.

### Benchmarks (`--release` LTO vs `dev` vs Retail Steam `hlds.exe` Build 10210)

- **Server Cold Startup (`32p de_dust2` -> first `A2S_INFO`):** `152.41 ms` (`cs-server --release`, 0 bots) / `156.92 ms` (31 ZBots) / `192.84 ms` (31 ZBots + 9 polyglot mods) vs `324.28 ms` retail `hlds.exe` (**2.13x** faster vanilla, **1.68x** faster loaded).
- **Server Memory Footprint (`32p de_dust2`):** `77.34 MiB` WS idle / `77.52 MiB` WS with 31 active ZBots (`97.20 MiB` WS with 32p + 9 mods) vs `89.93 MiB` idle / `110.44 MiB` with 1 player on retail `hlds.exe` (**-29.8%** / **-12.0%** WS).
- **32p + 31 ZBots Tick Performance (`--release` LTO):** `0.3991 ms` avg (`2,506 Hz` theoretical ceiling — **3.88x** uncapped 0-bot idle `hlds.exe` at `646.12 Hz`), `0.7627 ms` p99, `62.81 ms` in-process boot (**2.96x** faster tick vs `dev`).
- **Protocol 48 Delta Codec (`--release` LTO):** `770.99 ns/op` (`155.07 ns` decode), **`1,297,035 entities/sec`** (**4.79x** vs `dev`, **20.2x** vs pre-Phase 16, `0 B` wire diff).
- **Client CPU & Vulkan GPU (`--release` LTO, RTX 5070 Laptop GPU):** `36.78 us` client CPU avg (`27,189 FPS` ceiling, **11.12x** vs `dev`); `0.4098 ms` GPU frame avg (**`2,440.2 FPS`**, **5.41x** vs `dev`, `(-0.4, -0.8, +0.0)` RGB visual parity).
- **Production Footprints:** `cs-server.exe` `15.87 MiB` single binary (`-46.8%` vs `29.83 MiB` across 12 retail HLDS/Steam runtime DLLs), `cs-client.exe` `26.61 MiB`, `cs_web_bg.wasm` `14.64 MiB` raw / **`4.67 MiB`** (`4,785.6 KiB`) `gzip -9`.

---

## [0.2.0] - 2026-11-26

First flagship release delivering 1:1 Steam Build 10210 feel (`99.7%` parity across 15 ledgers), a 5-language sandboxed modding platform, Phase 16 performance optimizations, official branding, live GitHub Pages Web PWA, and multi-OS release automation — all under `#![forbid(unsafe_code)]` and `GPL-3.0-or-later`.

### Added

- **Phase 14 — Classic CS 1.6 Feel & Opt-In "Beyond 1.6":**
  - **100% Vanilla Console & CVar Parity (`735/735`):** Frame-deferred `wait` scripting, `bindtoggle`, `incrementvar`, `multvar`, `condump`, `cfg_diff`, live `FCVAR_USERINFO` `setinfo` sync, `mouse1..5`, `mwheelup`/`mwheeldown` scroll-bhop/duck with GoldSrc `kbutton_t` impulse latching.
  - **Visual & Gameplay Authenticity:** Authentic `sprites/sniper_scope.spr` quadrant arcs, eye-to-origin `RenderMode::Glow` wall occlusion traces, `cl_shadows 1` octagonal ground shadows, `cl_minmodels 1`, brush-entity local decals (`func_door`/`func_breakable`), classic 32-bit smoke clouds, `PM_TraceTexture` predicted material footsteps, GoldSrc `net_graph 1/2/3`, `cl_showpos`, `r_speeds`, `100 Hz` high-refresh command grid (`cl_cmd_100hz 1`), `visents` boost/runboost prediction, AWP quick-switch polish, live `sv_*rate`/`sv_*updaterate` pacing, `IN_SCORE`-gated `svc_pings`, and classic `s_occfactor 0` + `s_lerping`/`hisound` resampling.
  - **3-Way Steam Voice Bridge:** CRC32-signed SteamPipe `OPUS_PLC <-> CSVO ADPCM` transcoding (`sv_voice_transcode 1`) bridging retail `hl.exe`, native `cs-client`, and browser `cs-web`.
  - **1-Click Browser WebRTC P2P Rooms:** `MultiPeerChannel` listen-server hosting inside `wasm32` + public CORS `/lobbies` signaling and `?p2p=<room>&signal=<origin>` shareable invite links.
  - **Opt-In "Beyond 1.6" Suite (all default `0`):** Wallbang & Nade Lab (`sv_showimpacts`, `sv_grenade_trajectory`, `rethrow`, `sv_showhitboxes`, `mp_buy_anywhere`, `mp_warmup_mode`), Scrim commands (`lo3`, `mp_knife_round`, `sv_damage_print`), built-in KZ/Bhop checkpoints & `+32 u` LongJump stats (`sv_kz_mode`, `cl_ljstats`, `cl_showspeed`, `cl_showkeys`), and spectator/demo `spec_xray` + `spec_hud_bars` (`HealthInfo`/`Account`).
  - **Web Admin 2D Round Replay Player:** 10 Hz `Round2dTimeline` capture alongside `.dem` replays, `/api/map-overview/<map>.png` chromakey exporter, and interactive `<canvas>` HLTV-style replay modal in `/admin`.

- **Phase 15 — Polyglot Modding Platform & AMXX+ Ecosystem:**
  - **ABI v2 & Unified AMXX Coexistence:** ReAPI `Pre`/`Post` hook chains, CS/fun/engine/cstrike natives, declarative `CustomWeaponSpec`, 12 Protocol 48 `vfx_*` primitives, paginated `MenuManager`, simultaneous `en`/`ru` `LangCatalog` (`/lang`), `admins.toml` + `users.ini` RBAC, `nvault` + $O(\log N)$ leaderboards, synchronous polyglot `RpcBus`, minimal safe `wasi_snapshot_preview1` shims, and allowlisted non-blocking webhooks.
  - **Zero-Compile Python 3 Runtime (`cs-mod-py`):** Pure-Rust, `wasm32`-clean, fuel-metered Python 3 interpreter with `sv_mod_autoreload` live hot-reload and IDE stubs (`sdk/python/cs16.pyi`).
  - **Polyglot SDKs & CLI:** Rust (`cs-mod-sdk`, `cs-mod-macros`), C++20 (`sdk/cpp/cs16_mod.hpp`), Go/WASI (`sdk/go/cs16mod`), and `cargo xtask mod {new,build,replay}`.
  - **13-Plugin Localized Showcase Suite (`0` `.wat` files):** `std_admin`, `std_mapmanager` (Go), `std_statsx`, `std_restmenu` (C++20); Python community plugins (`resetscore.py`, `vip_system.py`, `afk_control.py`, `damager_and_parachute.py`, `antiflood_admanager.py`); overhaul gamemodes (`csdm`, `gungame`, `zombie_plague`, `semiclip`).
  - **Operations & DevEx:** 5-second legacy AMXX server migrator (`--import-amxx` / `cargo xtask import-amxx`), `ModFaultDump` black-box crash recorder & `< 10 ms` offline replay (`cargo xtask mod replay`), live `mod_stats` ResMon profiler, and `/admin` **Mods & ResMon Studio** with `< 5 ms` browser hot-reload editor.

- **Phase 16 — Blazing Performance, Zero-Alloc Hot Paths & Sub-ms Latency:**
  - Precompiled zero-alloc Protocol 48 `CompiledPlan` delta codec (**4.56x** faster, `292,197 ent/s` in `dev`, **0 B** wire drift).
  - GPU `.mdl` bone skinning (`<= 6 KiB` UBO, WebGPU + WebGL2) + cached `GammaTables` + 1-draw-call smoke/sprite batching (`45 -> 1` draw calls, **-95.9%** upload traffic, **7.35x** faster headless GPU frames on `de_dust2`, `(-0.4, -0.8, +0.0)` RGB visual parity).
  - Bit-packed `u64` PVS/PAS, persistent 32-entry `StudioCache`, $O(1)$-reset ZBot `PathScratch`, deterministic multi-core snapshot compression (`std::thread::scope`), lock-free audio callback thread + signon WAV warmup, `gl_vsync 0` / `gl_lowlatency 1` swapchain controls, and zero-alloc `ViewBuilder` (**1.36x** faster client CPU).
  - Tuned `[profile.release]` (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`), `[profile.bench]`, and 4-pillar `cargo xtask bench --suite all --gpu`.

- **Release Polish, Branding, Web PWA & CI/CD:**
  - Official `cs16-rs` logo, OpenGraph social preview, multi-res desktop window/taskbar icon (`icon-64.png` / `icon.ico`), installable PWA icons (`192x192`, `512x512`, `apple-touch-icon`, `favicon.ico`), and `--embed-web` binary serving with exact MIME types.
  - Authentic Counter-Strike 1.6 VGUI2 (`TrackerScheme.res`) & HUD (`ClientScheme.res`) styling audit: enforced `0px` crisp corners, 1px bevels/borders, and authentic palette across `cl_showspeed`, `cl_showkeys`, `cl_ljstats`, `spec_hud_bars`, `draw_voice_speakers`, `mod_hud`, mod approval dialog, and pre-VFS folder setup screen.
  - Dual-mode Web Launcher (`web/index.html`, `web/app.js`) auto-detecting GitHub Pages static HTTPS (with 3-step onboarding card + Mixed Content `ws://` guidance) vs self-hosted `cs-server --web-port`.
  - Automated GitHub Actions workflows: multi-OS CI (`windows-latest` + `ubuntu-latest`), GitHub Pages deployment (`.github/workflows/pages.yml`), cross-platform tagged releases (`windows-x86_64`, `linux-x86_64`, `macos-arm64`, `web-pwa`, `SHA256SUMS.txt`), and GHCR Docker publishing.
  - Flagship `README.md`, `docs/REWRITE_ADVANTAGES.md`, and `.github/repo-meta.yml`.

---

## [0.1.0] - 2026-11-25

Initial foundation through Phases 0–13:

- Core GoldSrc VFS, BSP/WAD/MDL/SPR asset loaders, Protocol 48 wire engine (`cs-proto48`, `cs-engine`, `cs-clientcore`), shared `pm_shared` movement (`cs-pm`), all 28 weapons + Tactical Shield + `160/160` entities (`cs-game`), `de_*`/`cs_*`/`as_*`/`es_*` modes, `wgpu` renderer + VGUI2 `.res` UI (`cs-client`), `wasm32` browser client (`cs-web`), ZBot `.nav` AI (`cs-bot`), HLTV (`cs-hltv`), Master Server (`cs-master`), Pawn 3.2 `.amxx` VM (`cs-amxx`), Web Admin (`/admin`), and single-binary / Docker deployment.
