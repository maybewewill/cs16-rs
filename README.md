<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/logo-dark.png">
  <img src=".github/assets/logo.png" alt="cs16-rs" width="128">
</picture>

# cs16-rs

Counter-Strike 1.6 & GoldSrc Protocol 48 engine, client, and dedicated server in safe Rust (`#![forbid(unsafe_code)]`) — native desktop (`wgpu`) and browser (`WebGPU` / `WebGL2`).

[![CI](https://github.com/maybewewill/cs16-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/maybewewill/cs16-rs/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/maybewewill/cs16-rs?include_prereleases&color=c4b550)](https://github.com/maybewewill/cs16-rs/releases)
[![Play in Browser](https://img.shields.io/badge/Play%20in%20Browser-WebGPU%2FWebGL2-4c5844?logo=webassembly&logoColor=c4b550)](https://maybewewill.github.io/cs16-rs/)
[![Docs](https://img.shields.io/badge/Docs-%2Fdocs%2F-4c5844?logo=readthedocs&logoColor=c4b550)](https://maybewewill.github.io/cs16-rs/docs/)
[![License: GPL-3.0-or-later](https://img.shields.io/badge/License-GPL--3.0--or--later-3e4637.svg)](LICENSE)
[![Rust 1.100](https://img.shields.io/badge/Rust-1.100-dea584?logo=rust)](rust-toolchain.toml)
[![unsafe: forbidden](https://img.shields.io/badge/unsafe-forbidden-2e7d32.svg)](Cargo.toml)

[Play in Browser](https://maybewewill.github.io/cs16-rs/) · [Docs](https://maybewewill.github.io/cs16-rs/docs/) · [Playground](https://maybewewill.github.io/cs16-rs/playground/) · [Mods](https://maybewewill.github.io/cs16-rs/mods/) · [Releases](https://github.com/maybewewill/cs16-rs/releases) · [Quick Start](#quick-start) · [Deployment](docs/DEPLOYMENT.md)

</div>

---

## Screenshots & Footage

<div align="center">
  <picture>
    <source srcset=".github/assets/gameplay-preview.webp" type="image/webp">
    <img src=".github/assets/gameplay-preview.gif" alt="cs16-rs Vulkan gameplay on de_dust2" width="100%">
  </picture>
  <br>
  <sub>1280×720 30 FPS Vulkan capture on <code>de_dust2</code> — ZBots, AK-47 viewmodel, HUD, and <code>net_graph 1</code>.</sub>
</div>

| | |
|---|---|
| <img src=".github/assets/shot-dust2-hud.jpg" alt="de_dust2" width="100%"><br><sub><b>de_dust2</b> (1920×1080)</sub> | <img src=".github/assets/shot-instant-demo.jpg" alt="dm_rusthouse Instant Demo" width="100%"><br><sub><b>dm_rusthouse</b> Instant Demo</sub> |
| <img src=".github/assets/shot-main-menu.jpg" alt="Main Menu" width="100%"><br><sub><b>Main Menu</b></sub> | <img src=".github/assets/shot-buy-menu.jpg" alt="VGUI2 Buy Menu" width="100%"><br><sub><b>VGUI2 Buy Menu</b></sub> |
| <img src=".github/assets/shot-inferno-hud.jpg" alt="de_inferno" width="100%"><br><sub><b>de_inferno</b></sub> | <img src=".github/assets/shot-nuke-hud.jpg" alt="de_nuke" width="100%"><br><sub><b>de_nuke</b></sub> |
| <img src=".github/assets/shot-scoreboard.jpg" alt="Scoreboard" width="100%"><br><sub><b>Scoreboard (5v5 ZBots)</b></sub> | <img src=".github/assets/shot-console.jpg" alt="Developer Console" width="100%"><br><sub><b>Developer Console</b></sub> |

---

## Features

- **Protocol 48 Interop:** Two-way compatible with retail Steam `hl.exe` and `hlds.exe` (Build 10210); supports `de_*`/`cs_*`/`as_*`/`es_*`, 28 weapons + shield, `cs-hltv`, `cs-master`, `.dem` demos, HTTP/3 WebTransport, and Steam Voice.
- **Native & Browser:** `wgpu` desktop client (Vulkan/DX12/Metal) and `wasm32` WebGPU/WebGL2 browser PWA with local read-only Steam folder mount (IndexedDB cached, never uploaded).
- **Instant Demo & ZBots:** 5v5 `CCSBot` AI and clean-room procedural `dm_rusthouse` arena (`--demo`) — zero Steam files required.
- **5-Language Sandboxed Mods:** Run Python 3 (`< 5 ms` hot-reload), Rust, C++20, Go/WASI, and legacy `.amxx` plugins side-by-side, plus 15 built-in mods (`retakes`, `multi_1v1`, `csdm`, `gungame`, `zombie_plague`, `semiclip`, etc.).
- **Built-In Server Ops:** Single-binary `cs-server`, Docker image (`ghcr.io/maybewewill/cs16-rs`), Web Admin Panel (`/admin`), RCON, ResMon profiler, and 2D round replays.
- **Opt-In Extras (all `0` by default):** Practice/scrim/KZ CVars (`sv_showimpacts`, `sv_grenade_trajectory`, `rethrow`, `lo3`, `sv_kz_mode`, `cl_ljstats`, `spec_xray`) and optional graphics (`r_fsr`, `r_rtx`).

---

## Quick Start

No Valve assets are stored in this repository. Use `--demo` (or **Play Instant Demo** in the browser) with zero external files, or mount your retail Steam `Half-Life` folder read-only (auto-discovered via Steam `libraryfolders.vdf`, or set via `--gamedir` / `CS16_GAMEDIR`).

### Browser

Open **[https://maybewewill.github.io/cs16-rs/](https://maybewewill.github.io/cs16-rs/)** and click **Play Instant Demo** (or open [/playground/](https://maybewewill.github.io/cs16-rs/playground/) to edit Python mods live).

Self-host the browser client, HTTP/3 WebTransport, and Web Admin (`/admin`):

```bash
cargo xtask web-build --release
cargo run --release -p cs-server -- \
  --map de_dust2 --port 27015 --web-port 27016 --webtransport-port 27017 \
  --web-dir dist/web --admin --bots 9
```

### Native Desktop

Download from [Releases](https://github.com/maybewewill/cs16-rs/releases) or build with Rust `1.100.0`:

```bash
# 5v5 Instant Demo on dm_rusthouse (no Steam files needed)
cargo run --release -p cs-client -- --demo

# Launch with auto-discovered retail Steam Half-Life assets
cargo run --release -p cs-client -- --map de_dust2

# Connect to any cs-server or retail HLDS server
cargo run --release -p cs-client -- --exec "connect 127.0.0.1:27015"
```

### Dedicated Server & Docker

```bash
# Dedicated server with plugins + Web Admin
cargo xtask mod build
cargo run --release -p cs-server -- \
  --map de_dust2 --port 27015 --maxplayers 16 --plugins-toml configs/plugins.toml --admin

# Docker Compose
CS16_GAMEDIR=/srv/steam/Half-Life docker compose up -d

# Import an existing AMX Mod X server
cargo xtask import-amxx /path/to/cstrike/addons/amxmodx --out-dir .
```

### Minimal Python Plugin

Save to `mods/community/hello.py` (hot-reloads on save with `sv_mod_autoreload 1`):

```python
from cs16 import mod, vfx, Color, HookAction

@mod.info(id="hello", version="1.0.0", permissions=["entities", "messages", "vfx", "commands"])
def _meta(): pass

@mod.chat_command("/rs")
def cmd_rs(player, args):
    player.reset_score()
    player.chat(f"{Color.GREEN}[RS]{Color.DEFAULT} Score reset for {player.name}!")
    vfx.aura_light(player.origin, radius=18, rgb=(255, 180, 30), life=6, decay=15)
    return HookAction.SUPERCEDE
```

Rust, C++20, Go/WASI, and `.amxx` examples: [`docs/MODDING.md`](docs/MODDING.md).

---

## Benchmarks

Measured on identical hardware (Windows 11 `x86_64`, RTX 5070 Laptop / Vulkan, `de_dust2`) against retail Steam `hlds.exe` Build 10210. Full report: [`docs/REWRITE_ADVANTAGES.md`](docs/REWRITE_ADVANTAGES.md).

| Metric | Retail `hlds.exe` | `cs16-rs` (`--release`) | Delta |
|---|---:|---:|---|
| Startup → `A2S_INFO` (32p) | `324.3 ms` | **`152.4 ms`** (`156.9 ms` w/ 31 bots) | **2.13x faster** |
| Server RAM (WS, idle / active) | `89.9` / `110.4 MiB` (1p) | **`77.3`** / **`77.5 MiB`** (31 bots) | **-14% / -30%** |
| Tick Rate Ceiling | `646 Hz` (0 bots) | **`2,506 Hz`** (32p + 31 bots, `0.40 ms`) | **3.88x higher** |
| Headless GPU (`1280×800`) | OpenGL 1.1 | **`0.41 ms`** (`2,440 FPS`, `67` DCs) | GPU skinning + 1-DC smoke |
| Server Binary Size | `29.83 MiB` (12 files) | **`15.87 MiB`** (1 binary) | **-46.8%** |
| Browser WASM (`cs_web_bg.wasm`) | — | **`4.67 MiB`** gzip (`14.64 MiB` raw) | `< 150 ms` demo boot |

---

## Controls

| Key | Action |
|---|---|
| `WASD` / `Space` / `Ctrl` / `Shift` | Move / Jump / Crouch / Walk |
| `Mouse1` / `Mouse2` / `R` | Fire / Alt-fire (zoom, silencer, burst) / Reload |
| `1`–`5` / `Q` / `G` / `MWheel` | Weapon slots / Last weapon / Drop / Scroll cycle |
| `B` / `O` / `,` / `.` | Buy menu / Equipment / Primary & Secondary ammo |
| `E` / `N` / `T` / `Z` `X` `C` | Use (C4, doors, hostages) / NightVision / Spray / Radio |
| `TAB` / `M` / `Y` / `U` | Scoreboard / Team select / Say / Team say |
| `` ` `` (or `Ё`) / `Esc` / `F5` | Console / Main Menu / Screenshot |

---

## Documentation & License

- **Web Portals:** [Docs & API (`/docs/`)](https://maybewewill.github.io/cs16-rs/docs/) · [Python Playground (`/playground/`)](https://maybewewill.github.io/cs16-rs/playground/) · [Plugin Hub (`/mods/`)](https://maybewewill.github.io/cs16-rs/mods/)
- **Guides:** [`docs/DEPLOYMENT.md`](docs/DEPLOYMENT.md) · [`docs/MODDING.md`](docs/MODDING.md) · [`docs/REWRITE_ADVANTAGES.md`](docs/REWRITE_ADVANTAGES.md) · [`CHANGELOG.md`](CHANGELOG.md)
- **License:** **GPL-3.0-or-later** ([`LICENSE`](LICENSE), [`docs/LICENSING.md`](docs/LICENSING.md), [`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md))
