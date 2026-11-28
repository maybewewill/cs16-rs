# Licensing

Decision recorded: 2026-11-21 (project owner's decision).

## Project licence

`cs16-rs` is licensed under the **GNU General Public License, version 3 or later**
(`license = "GPL-3.0-or-later"` in the root `Cargo.toml`). The full licence text is in
`LICENSE` at the repository root.

Until 2026-11-21 the project was licensed under MIT.

## Reference projects

The repository-level licences of ReHLDS and ReGameDLL_CS were checked on 2026-11-20 by reading
their `LICENSE` files on the GitHub `master` branch; Xash3D FWGS and cs16-client were checked by
reading their source file headers on 2026-11-23:

| Project | Repository / File Licence | Copyright line |
|---|---|---|
| ReHLDS | MIT (`LICENSE`) / GPL-2.0-or-later + linking exception (`.cpp`) | Copyright (c) 2014–2025 ReHLDS Contributors |
| ReGameDLL_CS | MIT (`LICENSE`) | Copyright (c) 2015–2025 ReGameDLL_CS Contributors |
| Xash3D FWGS | GPL-3.0-or-later (per ported module headers) | Copyright (C) 2007–2018 Uncle Mike; Xash3D FWGS contributors |
| cs16-client | GPL-2.0-or-later (per event/header files used) | cs16-client contributors |
| AMX Mod X | GPL-3.0-or-later | Copyright (C) AMX Mod X Development Team |
| ReAPI | GPL-3.0-or-later | Copyright (C) ReAPI Contributors |

`LICENSE` at the repository root holds the GPL v3 text; `THIRD-PARTY-NOTICES.md` holds the
upstream copyright and permission notices of all six reference projects (ReHLDS, ReGameDLL_CS,
Xash3D FWGS, cs16-client, AMX Mod X, and ReAPI). The protocol crate `crates/cs-proto48` is ported
from ReHLDS, ReGameDLL_CS, and Xash3D FWGS.

## Resolved — file headers in the reference projects

Recorded: 2026-11-21.

What was found:

- The repository-level `LICENSE` files of ReHLDS and ReGameDLL_CS read as MIT, as recorded in
  the table above.
- The ReHLDS engine sources read (`sv_user.cpp`, `sv_main.cpp`, `sv_phys.cpp`, `world.cpp`,
  `delta.cpp`, `common.cpp`, `crc.cpp`, `net_ws.cpp`, `net_chan.cpp`, `info.cpp` and the others
  listed in `THIRD-PARTY-NOTICES.md`, all master, read 2026-11-21), the engine headers `net.h`
  and `server.h` and `rehlds/common/mathlib.h`, and ReGameDLL_CS `regamedll/dlls/player.cpp`
  (master, read 2026-11-21), carry a header stating that the file is licensed under the GNU
  General Public License, version 2 or later, with an exception permitting linking with Valve's
  Half-Life engine and game libraries. ReGameDLL_CS `regamedll/dlls/client.cpp` has no licence
  header. Files not listed in `THIRD-PARTY-NOTICES.md` were not examined.
- Phase 2C (read 2026-11-22): ReGameDLL_CS `regamedll/dlls/player.cpp` and the headers
  `player.h`, `client.h`, `gamerules.h`, `game.h`, `util.h`, `cdll_dll.h`, `weapontype.h`,
  `unisignals.h`, `observer.h`, `pm_shared/pm_shared.h` and `engine/shake.h` carry the same
  GPL v2-or-later header with the linking exception. The other `.cpp` files read (`client.cpp`,
  `multiplay_gamerules.cpp`, `gamerules.cpp`, `game.cpp`, `util.cpp`, `triggers.cpp`, `world.cpp`,
  `bmodels.cpp`, `items.cpp`, `cbase.cpp`, `basemonster.cpp`, `subs.cpp`, `weapontype.cpp`,
  `weapons.cpp`, `observer.cpp`, `pm_shared/pm_shared.cpp`) begin with
  `#include "precompiled.h"` and have no licence header, so the repository `LICENSE` (MIT) is
  the notice that applies to them. `THIRD-PARTY-NOTICES.md` says what was taken from each.
- ReHLDS `rehlds/engine/unicode_strtools.cpp` (master, read 2026-11-22; ported for the chat text
  clean-up of `cs-game`) carries the same GPL v2-or-later header with the linking exception as
  the other engine sources. Earlier notes placed it in ReGameDLL_CS (`game_shared`); that was a
  mistake.
- pm_shared port (read 2026-11-22; ReGameDLL_CS and ReHLDS master, the headers of the fetched
  copies checked): ReGameDLL_CS `regamedll/pm_shared/pm_shared.h`, `pm_defs.h`, `pm_movevars.h`,
  `pm_materials.h`, `pm_info.h`, `regamedll/game_shared/bot/nav.h` and `regamedll/dlls/player.cpp`
  carry the GPL v2-or-later header with the linking exception. `regamedll/pm_shared/pm_shared.cpp`
  (the ported movement code), `pm_math.cpp` and, among the `dlls` files, `client.cpp`,
  `multiplay_gamerules.cpp` and `doors.cpp` begin with `#include "precompiled.h"` and have no
  licence header, so the repository `LICENSE` (MIT) is the notice that applies to them. The ReHLDS
  engine files `pmove.cpp`, `pmovetst.cpp`, `sv_user.cpp`, `sv_pmove.cpp`, `sv_main.cpp`,
  `pr_cmds.cpp`, `model.cpp` and `tmessage.cpp` carry the GPL v2-or-later header with the linking
  exception. `THIRD-PARTY-NOTICES.md` says what was taken from each. The `FL_*`,
  `MOVETYPE_*`, `IN_*` and `CONTENTS_*` values in `crates/cs-pm/src/pm/consts.rs` are numeric
  values only, of the kind already listed under the Valve Half-Life SDK caveat; the ones marked
  there as `(HL SDK)` come from the standard SDK and are an assumption until checked.
- Phase 2D weapons port (read 2026-11-22; ReGameDLL_CS and ReHLDS master, the first 40 lines of each fetched copy checked): ReGameDLL_CS `regamedll/dlls/player.cpp`, `player.h`, `cbase.h`, `client.h`, `gamerules.h`, `util.h`, `weapons.h`, `weapontype.h`, `cdll_dll.h`, `decals.h`, `regamedll/common/const.h`, `entity_state.h`, `usercmd.h`, `weaponinfo.h`, `event_flags.h`, `regamedll/engine/studio.h`, `regamedll/pm_shared/pm_defs.h` and `pm_materials.h` carry the GPL v2-or-later header with the linking exception. These `dlls` files begin with `#include "precompiled.h"` (or with declarations) and have no licence header, so the repository `LICENSE` (MIT) is the notice that applies to them: `weapons.cpp`, `weapontype.cpp`, `cbase.cpp`, `combat.cpp`, `ggrenade.cpp`, `util.cpp`, `client.cpp`, `gamerules.cpp`, `multiplay_gamerules.cpp` and every `wpn_*.cpp` (`wpn_ak47.cpp` to `wpn_xm1014.cpp`, `wpn_c4.cpp` read for the survey only and not ported). `regamedll/dlls/eiface.h` has no licence header either. The ReHLDS engine files `sv_main.cpp`, `sv_user.cpp`, `sv_phys.cpp`, `pr_cmds.cpp`, `world.cpp` and `r_studio.cpp` carry the GPL v2-or-later header with the linking exception; of ReHLDS `decals.cpp`, `decals.h`, `wad.cpp`, and the `common/` headers `event_flags.h`, `event_args.h`, `weaponinfo.h`, `resource.h`, and `engine/delta.h` read for numeric values and layouts, the licence headers were NOT checked in this task: treat them like `common/const.h` (Valve's notice, numbers and names only) until they are. `THIRD-PARTY-NOTICES.md` says what was taken from each. `r_studio.cpp` was before listed as read for documentation only; since phase 2D `SV_HullForStudioModel`, `SV_StudioSetupBones` and `R_StudioHull` are ported (`crates/cs-engine/src/studio.rs`), so that row is changed.
- Phase 2D final review additions (read 2026-11-22; the first 40 lines of each fetched copy checked, one URL per fetch): ReGameDLL_CS `regamedll/dlls/hintmessage.h` and `activity.h` carry the GPL v2-or-later header with the linking exception. `regamedll/dlls/hintmessage.cpp`, `animation.cpp` and `animating.cpp` begin with `#include "precompiled.h"` and have no licence header, so the repository `LICENSE` (MIT) is the notice that applies to them. ReHLDS `rehlds/public/rehlds/customentity.h` carries Valve LLC's notice (use restricted to non-commercial enhancements to products from Valve LLC), so only the `BEAM_POINTS`, `BEAM_ENTPOINT`, `BEAM_ENTS` and `BEAM_HOSE` values (0 to 3) were taken from it, as numbers and names, like `common/const.h`. `THIRD-PARTY-NOTICES.md` says what was taken from each.
- Phase 2E objectives & bots port (read 2026-11-23; ReGameDLL_CS and ReHLDS master, file headers checked): ReGameDLL_CS `regamedll/dlls/player.cpp`, `player.h`, `client.h`, `weapons.h`, `weapontype.h`, `items.h`, `mapinfo.h`, `triggers.h`, `unisignals.h`, `hostage/hostage.cpp`, `hostage/hostage.h`, `hostage/hostage_localnav.cpp`, `hostage/hostage_localnav.h`, `bot/cs_bot_manager.cpp` (and `bot_manager.cpp` / `bot/cs_bot*.cpp` read for scope/command reference), and ReHLDS `pr_cmds.cpp`, `sv_user.cpp`, `sv_main.cpp` carry the GPL v2-or-later header with the linking exception. These ReGameDLL_CS `.cpp` files begin with `#include "precompiled.h"` and have no per-file licence header, so the repository `LICENSE` (MIT) applies to them: `triggers.cpp`, `mapinfo.cpp`, `wpn_c4.cpp`, `ggrenade.cpp`, `multiplay_gamerules.cpp`, `items.cpp`, `client.cpp`, `weapons.cpp`, `weapontype.cpp`, `combat.cpp`, `cbase.cpp`, `subs.cpp`, `basemonster.cpp`, `util.cpp` and `gs/bot.cpp`. `THIRD-PARTY-NOTICES.md` says what was taken from each.
- ReHLDS `rehlds/common/const.h`, `usercmd.h` and `entity_state.h` carry Valve LLC's notice,
  which restricts use, distribution and modification to non-commercial enhancements to products
  from Valve LLC; `rehlds/common/qlimits.h` and `rehlds/public/rehlds/edict.h` carry a plain
  Valve copyright line without terms of use.

- Phase 3 & visual parity renderer port (read 2026-11-23 and 2026-11-24; `cl_main.c` `CL_ComputeClientInterpolationAmount` also consulted 2026-11-24): Xash3D FWGS `engine/client/cl_main.c`, `gamma.c`, `engine/client/parse/cl_parse.c`, `engine/client/parse/cl_parse_gs.c`, `cl_frame.c`, `cl_events.c`, `cl_tent.c`, `cl_custom.c`, `engine/client/sound/s_main.c`, `dll_int/cl_pmove.c`, `engine/common/cmd.c`, `cvar.c`, `net_chan.c`, `engine/common/imagelib/{img_utils.c, img_wad.c}`, `engine/client/client.h`, `engine/common/netchan.h`, `protocol.h`, `public/matrixlib.c`, `xash3d_mathlib.c`, `xash3d_mathlib.h`, `ref/common/{ref_light.c, ref_context.c}`, and `ref/gl/gl_rmain.c`, `gl_rsurf.c`, `gl_image.c`, `gl_sprite.c`, `gl_studio.c`, `gl_local.h` are GPL-3.0-or-later and compatible with this project's licence; the behaviour of `cs-clientcore`, the Phase 3 protocol/asset additions, and the `cs-client` renderer was ported from them function by function (`THIRD-PARTY-NOTICES.md` lists each file and what was taken; `common/const.h` lines 698–720 `kRenderFx*` numeric values carry Valve LLC's notice and fall under the caveat below). cs16-client `cl_dll/events/event_*.cpp` and `dlls/wpn_shared.h` are GPL-2.0-or-later ("or later" makes them usable under GPL-3.0-or-later); the per-weapon constants, `*_SHOOT*` view-model enums, vehicle/reset/explosion events, and smoke grenade clouds come from them. The Valve-licensed helper files those events call (`EV_GetDefaultShellInfo`, `EV_GetGunPosition`, `HUD_TempEntUpdate`, the `cl_dll/hud*.cpp` code) were NOT ported: Xash3D leaves the temp entity update to the client library, so the shell kinematics, the gun position and the temp entity update are our own clean-room design, written by an author who did not read the Valve files (an earlier transliteration of them was removed in phase 3 review).

Decision: the project owner chose GPL-3.0-or-later because it is compatible with the licensing
of all five upstream reference projects (ReHLDS, ReGameDLL_CS, Xash3D FWGS, cs16-client, and AMX Mod X).

- Phase 11 engine completeness & AMX Mod X host (read 2026-11-25):
  - AMX Mod X (`https://github.com/alliedmodders/amxmodx`, GPL-3.0-or-later): `crates/cs-amxx` ports `amxxfile.h`, `amxx_loader.cpp`, `amx.h`, `amx.cpp`, `CPlugin.cpp`, `amxmodx.cpp`, `string.cpp`, `float.cpp`, and the `cstrike`, `fun`, `engine`, `fakemeta`, and `hamsandwich` module interfaces.
  - ReHLDS (GPL-2.0-or-later + linking exception): `sv_log.cpp` and `sv_main.cpp` (HL standard logs, `logaddress`, RCON `SV_Rcon`/`SV_GetChallenge`/`SV_FlushRedirect`, signon/netchan framing in `cs-hltv`), `sv_user.cpp` and `sv_upld.cpp` (`dlfile`, `mp_consistency`, custom sprays/`svc_customization`, bans), `host_cmd.cpp` (`status full`, `users`), `common/hltv.h` (`DRC_CMD_*`, `HLTV_*` proxy architecture), `common/cvardef.h` (`FCVAR_PROTECTED`/`FCVAR_SPONLY` rules).
  - Xash3D FWGS (GPL-3.0-or-later): `engine/client/cl_demo.c` (`demoheader_t`/frame specs in `cs-proto48` and `cs-clientcore`), `engine/common/hpak.c` (`crates/cs-assets/src/hpak.rs`), `engine/client/cl_custom.c` & `engine/common/net_chan.c` (custom resource list and dual-stream file fragmentation), and `engine/common/{cvar.c, cmd.c}` / `engine/client/cl_main.c` (`cl_filterstuffcmd` slowhack filtering).
- Phase 12 ZBot AI & navigation mesh (read 2026-11-25):
  - ReGameDLL_CS (`game_shared/bot/nav*`, `game_shared/bot/bot_profile*`, `dlls/bot/cs_bot*.cpp`, `dlls/bot/states/*.cpp`): `crates/cs-assets/src/nav.rs`, `crates/cs-bot/`, `crates/cs-cvar/src/defaults.rs`, and `crates/cs-game/src/bots.rs` port `.nav` v1–v5 binary load/save, automatic BSP navmesh generation, `BotProfile.db` parsing, weighted A* pathfinding, economy buy/weapon restrictions, combat/aim/recoil, audio/visual perception, radio chatter, and bomb/hostage/VIP tactical states cleanly under GPL-3.0-or-later (`#![forbid(unsafe_code)]`).
- Phase 14 classic feel & vanilla CVar/command parity (read 2026-11-25):
  - Xash3D FWGS (GPL-3.0-or-later): `engine/common/cmd.c` (`Cmd_Wait_f`, `Cbuf_ExecuteCommandsFromBuffer` in `crates/cs-cvar/src/lib.rs`), `engine/client/input/{input.c, in_keys.c}` (`kbutton_t` impulse latching & wheel/mouse binds in `crates/cs-client/src/input.rs`), `engine/client/sound/s_mix.c` (`s_lerping` / `hisound` sample resampling in `crates/cs-client/src/audio/mixer.rs`), `engine/client/cl_netgraph.c` and `engine/client/cl_scrn.c` (`net_graph 1/2/3`, `cl_showpos`, `r_speeds` in `crates/cs-clientcore/src/net_graph.rs` and `crates/cs-client/src/ui/mod.rs`), `engine/client/dll_int/cl_pmove.c` (`PM_TraceLine` / `visents` & `PM_CL_TraceTexture` in `crates/cs-pm/src/physent.rs` and `crates/cs-clientcore/src/predict.rs`), `engine/common/mod_studio.c` (`Mod_StudioComputeBounds` in `crates/cs-assets/src/mdl.rs`), `engine/warpsin.h` & `ref/gl/gl_rsurf.c` (`TURBSCALE` / `EmitWaterPolys` water warp in `crates/cs-client/src/render/bsp_renderer.rs`), `ref/gl/gl_sprite.c` (`R_SpriteGlowBlend` occlusion in `crates/cs-client/src/render/scene.rs`), and `ref/gl/gl_studio.c` (`GL_StudioDrawShadow` / `R_StudioRenderShadow` in `crates/cs-client/src/render/{scene.rs, mdl_renderer.rs}`).
  - ReHLDS (GPL-2.0-or-later + linking exception): `sv_main.cpp` (`SV_ShouldUpdatePing` / `IN_SCORE`, live `sv_*rate` / `sv_*updaterate` pacing, `sendinfo_time`, `SV_FullClientUpdate` in `crates/cs-engine/src/{frame.rs,lifecycle.rs,server.rs}`) and `net_chan.cpp` (`Netchan_IsFileTransferActive` in `crates/cs-proto48/src/netchan.rs`).
  - ReGameDLL_CS (`wpn_shared/wpn_*.cpp`, `regamedll/dlls/player.cpp`, `regamedll/dlls/cbase.h` `USE_TYPE`): `DefaultDeploy` quick-switch timings in `crates/cs-clientcore/src/weapons_predict.rs` and `UseType` enum constants (`0..=3`) in `crates/cs-game/src/entity.rs`.
- Phase 15 mod platform ABI v2 & unified AMXX runtime (read 2026-11-26):
  - AMX Mod X (`https://github.com/alliedmodders/amxmodx`, GPL-3.0-or-later): `newmenus.cpp`/`newmenus.inc` (paginated `ShowMenu` builder), `CLang.cpp`/`lang.inc` (`%L`, `register_dictionary`, `LookupLangKey`, `.txt` catalogs), `plugins/admin.sma`/`users.ini` (RBAC flags `a..z`), `modules/nvault/amxxapi.cpp`, `modules/csx/` (stats & combat/bomb/grenade forwards), `plugins/include/ham_const.inc` (`SetHamParamFloat`/`Integer`, `ExecuteHam`/`ExecuteHamB`, expanded `Ham_*` hooks), `amxmodx.inc` (`register_native`, `get_param`, `get_string`, `set_string`, `CreateMultiForward`/`ExecuteForward`/`DestroyForward`), and `dhudmessage.inc` (`SVC_DIRECTOR` `DRC_CMD_MESSAGE`) implemented clean-room across `crates/cs-mod-api`, `crates/cs-mod-host`, `crates/cs-amxx`, and `crates/cs-game`.
  - ReAPI (`https://github.com/rehlds/ReAPI`, GPL-3.0-or-later): `reapi_gamedll.inc` and `reapi_gamedll_const.inc` hook-chain semantics (`Pre`/`Post`, `Continue`/`Handled`/`Override`/`Supercede`), `rg_give_item`, `rg_remove_all_items`, `rg_set_user_armor`, `rg_add_account`, `rg_round_respawn`, and `get_member`/`set_member`.
  - ReGameDLL_CS (`regamedll/dlls/{player.cpp, client.cpp, weapons.cpp, multiplay_gamerules.cpp}`): clean-room hook dispatch points for `PlayerSpawn`, `PlayerTakeDamage`, `PlayerKilled`, `PlayerPreThink`, `PlayerPostThink`, `PlayerJump`, `PlayersShouldCollide`, `CanBuyItem`, `CanHavePlayerItem`, `WeaponDeploy`, `WeaponPrimaryAttack`, `WeaponReload`, `PlayerSay`, `FreezeTimeEnd`, `RoundStart`, `RoundEnd`, bomb and hostage events, and custom weapon stat overrides in `crates/cs-game`.
  - Clean-room original GPL-3.0-or-later Phase 15 additions (zero third-party source copied): pure-Rust fuel-metered Python 3 runtime (`crates/cs-mod-py/`, `sdk/python/cs16.pyi`), polyglot Rust/C++20/Go SDKs (`crates/cs-mod-sdk/`, `crates/cs-mod-macros/`, `sdk/cpp/`, `sdk/go/cs16mod/`), minimal safe `wasi_snapshot_preview1` ABI shims in `crates/cs-mod-host/src/runtime.rs`, localized 13-plugin showcase suite (`mods/`, `configs/`), legacy AMXX server migrator (`crates/cs-mod-host/src/amxx_import.rs`), black-box `ModFaultDump` crash recorder & offline `cargo xtask mod replay` (`crates/cs-mod-host/src/crash_dump.rs`), and per-plugin ResMon profiler & Web Admin Plugin Studio (`crates/cs-server/src/admin_http.rs`, `web/admin.{html,js}`).
- Phase 18 Stage 1 authentic 1-to-1 Build 10210 overhaul (read 2026-11-26):
  - Xash3D FWGS (GPL-3.0-or-later): `engine/client/sound/{s_main.c, s_dsp.c}` (`SND_Spatialize`, `S_SpatializeChannel`, `SND_PickStaticChannel`, unmuffled dry `snd_occlusion 0` / `room_type 0` default in `crates/cs-client/src/audio/`) and `ref/gl/gl_studio.c` (StudioModel backface culling, right-hand mirrored winding/normals, viewmodel depth range `[0.0, 0.3]`, and live BSP ambient floor in `crates/cs-client/src/render/`).
  - ReGameDLL_CS (`dlls/bot/{cs_bot_chatter.cpp, cs_bot_nav.cpp}`, `pm_shared/pm_shared.cpp`, `dlls/{triggers.cpp, weapontype.cpp, wpn_*.cpp}`): `BotChatter.db` parsing & throttling, 30 Hz continuous analog steering + whisker feelers, tick-0 `SIGNAL_BUY`, and `PM_PlayStepSound` `MSG_PAS` self-step exclusion across `crates/cs-bot/`, `crates/cs-game/`, and `crates/cs-clientcore/`.
- v1.0 Wave 1 true 1-to-1 parity overhaul (read 2026-11-26):
  - Xash3D FWGS (GPL-3.0-or-later) & ReGameDLL_CS (`doors.cpp`/`doors.h`, `buttons.cpp`, `func_break.h`, `effects.cpp`, `lights.cpp`, `sound.cpp`, `dlls/bot/states/*.cpp`): 2D `(s, t)` lightmap dlight culling & tight dirty-rect uploads, precomputed decal spatial grid, StudioModel `Bip01 Pelvis` gait split & upper-body-only `prev_sequence` crossfade, skybox `up`/`dn` orientation, `100 Hz` ZBot movement/ladders/doors/breakables/blind/smoke LoS, stock map setpieces (`cs_italy`, `cs_assault`, `cs_office`, `de_nuke`, `de_aztec`, `de_train`, `as_oilrig`), and pure-safe-Rust `skrifa` (Apache-2.0/MIT) TrueType bytecode hinting for pixel-sharp VGUI2 UI text.
- GAP-203 AMX Mod X live runtime & classic module parity (read 2026-11-28):
  - AMX Mod X (`https://github.com/alliedmodders/amxmodx`, GPL-3.0-or-later): `plugins/include/{ham_const.inc, hamsandwich.inc, fakemeta_const.inc, fakemeta.inc, message_const.inc, messages.inc, amxconst.inc, amxmodx.inc, amxmisc.inc, cstrike.inc, fun.inc, engine.inc, cellarray.inc, celltrie.inc}` referenced for canonical `Ham_*` IDs, `EngFunc_*`/`DLLFunc_*`/`FM_*`/`TR_*` constants, `MSG_*`/`ARG_*`/`BLOCK_*` usermsg interception semantics, `cmd_access` real `cid`, `cellarray`/`celltrie` handle APIs, and `cstrike`/`fun`/`engine` natives (`THIRD-PARTY-NOTICES.md`).

Porting code from ReHLDS, ReGameDLL_CS, Xash3D FWGS, AMX Mod X, ReAPI, and the `cs16-client` event files listed in
`THIRD-PARTY-NOTICES.md` is allowed, with each ported file's source named in `THIRD-PARTY-NOTICES.md`.
Code copied from the Valve Half-Life SDK headers stays excluded; see
[Valve Half-Life SDK caveat](#valve-half-life-sdk-caveat) for what was taken.

## Copyright notice

```
Copyright (C) 2026 cs16-rs contributors

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU General Public License for more details.

You should have received a copy of the GNU General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
```

## Valve Half-Life SDK caveat

Parts of ReHLDS, ReGameDLL_CS, and Xash3D FWGS originate from Valve's Half-Life SDK. Code that
originates from the Half-Life SDK carries Valve's SDK licence regardless of the licence of the
reference project it was read from, and no such code was copied.

What was taken from the headers that carry Valve's notice (ReHLDS `const.h`, `usercmd.h`,
`entity_state.h`, `qlimits.h`, `edict.h`, `customentity.h`; Xash3D FWGS `common/const.h` lines
698–720 `kRenderFx*`) is the numeric constants and names the original client, the game libraries
and the wire protocol require to match: the `SOLID_*`, `MOVETYPE_*`, `FL_*`, `CONTENTS_*`,
`EF_*` and `kRenderFx*` constants, `MAX_PACKET_ENTITIES`, `MAX_ENT_LEAFS`, `MAX_LIGHTSTYLE_SIZE`,
and the field names and types of `usercmd_t`, `clientdata_t` and `entity_state_t`.
`THIRD-PARTY-NOTICES.md` lists them file by file. Whether taking these numbers and names is
acceptable under GPL-3.0-or-later is an open question for the owner.

## Valve assets

No Valve assets are stored in this repository. Game assets are mounted read-only from an
existing Steam installation at run time.

## Voice codec dependencies (GAP-132)

Recorded: 2026-11-28.

| Crate | Licence | Used for |
|---|---|---|
| `oxideav-speex` 0.0.12 (+ `oxideav-core` 0.1.43) | MIT (with Xiph.Org / `libspeex` BSD-3-Clause codebook tables) | `voice_speex` narrowband decode/encode (`cs-client`, all targets incl. `wasm32`) |
| `opus-pure` 0.2.5 | BSD-3-Clause (Xiph.Org / Skype / CSIRO / Mozilla notices) | Opus encode/decode on `wasm32` (`cs-web`) |

Both are GPL-3.0-or-later compatible, contain no C code and build for
`wasm32-unknown-unknown`. `oxideav-speex` embeds Speex narrowband codebook tables derived from
Xiph.Org `libspeex` (BSD-3-Clause); the Xiph.Org / `libspeex` copyright and permission notice is
reproduced alongside `oxideav-speex`'s MIT notice in `THIRD-PARTY-NOTICES.md`. `opus-pure` contains arch-specific `unsafe` SIMD (NEON/AVX2/SSE2)
that is not compiled for `wasm32` (verified with `#![forbid(unsafe_code)]`); first-party code stays `#![forbid(unsafe_code)]`. The
libspeex 1.2.1 (BSD-3-Clause) reference implementation was built outside the repository solely
to generate fixture streams. ReVoice (GPL-3.0) was read for the retail `voice_speex` frame-size
and quality map; no code was copied. Notices are in `THIRD-PARTY-NOTICES.md`.
