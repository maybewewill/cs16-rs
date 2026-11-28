# Deploying & Operating `cs16-rs`

This guide covers running `cs-server` as a standalone binary or Docker container, managing matches via the Web Admin Panel, locating Half-Life / Counter-Strike 1.6 assets on Linux, macOS, and Steam Deck, downloading per-round `.dem` replays, and sharing lobby invite links.

> **Assets notice:** No Valve game assets are bundled with `cs16-rs` or its container image. Mount your own Half-Life / CS 1.6 directory read-only at runtime.

---

## 1. Single-Binary `cs-server`

Build and run the dedicated 100 Hz Protocol 48 server:

```bash
cargo build --release -p cs-server --bin cs-server
./target/release/cs-server \
  --proto48 \
  --gamedir /path/to/Half-Life \
  --port 27015 \
  --web-port 27016 \
  --web-dir ./web \
  --map de_dust2 \
  --maxplayers 16 \
  --bots 4 \
  --hostname "CS 1.6 Rust Dedicated"
```

Key flags (`cs-server`, see full table below):
- `--gamedir <path>` / `-g <path>` (or `CS16_GAMEDIR` env var): Half-Life root containing `cstrike/` and `valve/`.
- `--port <udp>` / `-p` / `-port` / `+port`: GoldSrc UDP game & RCON port (default `27015`).
- `--web-port <tcp>`: Enables the browser WebSocket game host, static asset server (`--web-dir` or `--embed-web`), and optional Web Admin Panel (`--admin`).
- `--webtransport-port <udp>` with optional `--wt-cert <pem>` & `--wt-key <pem>`: Enables the HTTP/3 WebTransport unreliable datagram endpoint (auto-generates an ephemeral 13-day ECDSA P-256 certificate when `--wt-cert`/`--wt-key` are omitted).
- `--plugins-toml <file>` / `--mods-dir <dir>` / `--amxx-dir <dir>`: Load curated plugin manifests, WASM/Python mods, or compiled AMX Mod X `.amxx` plugins.
- `--master <ip:port>`: Register heartbeats with one or more master servers (repeatable).

### Complete `cs-server` CLI Flag Reference

| Flag / Alias | Value | Description |
|---|---|---|
| `--proto48` / `-console` | _(switch)_ | Run Protocol 48 dedicated server mode (HLDS-compatible no-op switch). |
| `--gamedir` / `-g` | `<path>` | Half-Life root directory containing `cstrike/` and `valve/` (or `CS16_GAMEDIR` env var). |
| `-game` | `<mod>` | Mod directory name under `--gamedir` (default `cstrike`, alphanumeric/`_`/`-`). |
| `--map` / `-m` / `+map` | `<name>` | Starting map name (default `de_dust2`, or synthetic demo map under `--demo`). |
| `--ip` / `-ip` / `+ip` | `<addr>` | Local IPv4/IPv6 bind address (default `0.0.0.0`). |
| `--port` / `-p` / `-port` / `+port` | `<u16>` | UDP Protocol 48 game, A2S query, and RCON port (default `27015`). |
| `--maxplayers` / `-maxplayers` / `+maxplayers` | `1..32` | Maximum player slots. |
| `--hostname` / `+hostname` | `<name>` | Server hostname (also sets the `hostname` CVar). |
| `--bots` / `-b` | `0..32` | Initial ZBot count (`bot_quota`). |
| `--sys-ticrate` / `-sys_ticrate` / `+sys_ticrate` | `<hz>` | Server tick rate in Hz (`sys_ticrate`, positive finite float). |
| `-pingboost` | `0..3` | HLDS-compatible frame-pacing boost level (`0..=3`). |
| `--web-port` | `<u16>` | TCP port for browser WebSocket `/ws`, static files, `/admin`, `/api/*`, `/docs/`, `/mods/`, `/playground/`. |
| `--web-dir` | `<dir>` | Directory served over HTTP on `--web-port` (e.g. `dist/web`). |
| `--embed-web` | _(switch)_ | Serve static web assets compiled into the `cs-server` binary without an external `--web-dir`. |
| `--webtransport-port` | `<u16>` | UDP port for HTTP/3 WebTransport datagrams alongside `--web-port`. |
| `--wt-cert` / `--wt-key` | `<pem>` | PEM TLS certificate and private key pair for `--webtransport-port` (must be provided together; requires `--webtransport-port`). |
| `--admin` | _(switch)_ | Enable the Web Admin Panel (`/admin`) and authenticated `/api/*` management endpoints. |
| `--replay-rounds` | `<usize>` | Number of completed rounds retained in the `.dem` replay ring buffer (default `32`; `0` disables recording). |
| `--mods-dir` | `<dir>` | Load native WASM (`.wasm`/`.csmod`) and Python (`.py`) mods from a directory. |
| `--amxx-dir` | `<dir>` | Load compiled AMX Mod X `.amxx` plugins from a directory (cannot be combined with `--walk-game`). |
| `--plugins-toml` | `<file>` | Load plugins, directories, and lang/config paths from a `plugins.toml` manifest (e.g. `configs/plugins.toml`). |
| `--import-amxx` | `<dir>` | One-shot legacy AMX Mod X migrator: imports `addons/amxmodx` into `cs16-rs` configs and exits. |
| `--out-dir` | `<dir>` | Output directory for `--import-amxx`. |
| `--master` | `<ip:port>` | Register server heartbeats with a master server (repeatable). |
| `-nomaster` | _(switch)_ | Disable master server registration/heartbeats. |
| `-insecure` | _(switch)_ | Run without VAC/secure flag advertised in A2S_INFO. |
| `--relay-allow` | `<ip:port>` | Allowlisted UDP target for the built-in `/relay` WebSocket-to-UDP bridge (repeatable; requires `--web-port`). |
| `--relay-no-rcon` | _(switch)_ | Disable RCON OOB pass-through on the `/relay` bridge. |
| `--demo` | _(switch)_ | Boot into the built-in synthetic demo map when no retail Half-Life assets are mounted. |
| `--walk-game` | _(switch)_ | Run minimal walk-only engine test mode instead of full Counter-Strike 1.6 game rules. |
| `+<cvar> <value>` | `<val>` | Set any initial engine/game CVar at startup (e.g. `+rcon_password secret +mp_freezetime 0`). |

Set `rcon_password` in your server console, startup config, or `+rcon_password` before exposing the Web Admin Panel:

```text
rcon_password your-strong-secret
```

---

## 2. Docker & Docker Compose

The root `Dockerfile` performs a reproducible multi-stage `--locked` Rust build, compiles the `cs-web` WebAssembly bundle (`wasm32-unknown-unknown` + `wasm-bindgen` via `cargo xtask web-build --release`), and copies the stripped `cs-server` binary, built `web/` assets, `mods/`, and `configs/` into `debian:bookworm-slim` running as an unprivileged `cs16` user.

### Build & Run with `docker compose`

```bash
export CS16_GAMEDIR=/srv/steam/Half-Life
export CS16_MAP=de_dust2
export CS16_MAXPLAYERS=16
export CS16_HOSTNAME="My CS 1.6 Server"

docker compose up -d --build
```

### Direct `docker run`

```bash
docker build -t cs16-rs/cs-server:latest .
docker run -d \
  --name cs16-server \
  -p 27015:27015/udp \
  -p 27016:27016/tcp \
  -v /srv/steam/Half-Life:/gamedir:ro \
  cs16-rs/cs-server:latest \
  --proto48 --gamedir /gamedir --port 27015 --web-port 27016 --web-dir /app/web --map de_dust2
```

Ports:
- **`27015/udp`**: Native GoldSrc Protocol 48 game traffic, A2S queries, and UDP RCON.
- **`27016/tcp`**: Web client (`/`), WebSocket transport (`/ws`), Web Admin UI (`/admin`), and Admin API (`/api/*`).

---

## 3. Web Admin Panel & HTTP API

Open `http://<server-host>:27016/admin` in any browser and authenticate using the server's configured `rcon_password`.

Capabilities:
- **Server Status & Live Players**: View hostname, map, round score, uptime, ping, team, frags/deaths, and Kick/Ban players via RCON (`kick #userid`, `banid <mins> #userid kick`).
- **Map Switcher & Bot Controls**: Change maps (`changelevel <map>`), adjust `bot_quota` and `bot_difficulty` (`0..=3`), or add/kick bots.
- **Interactive RCON Terminal**: Run arbitrary server console commands with Up/Down history.
- **Match Stats Leaderboard**: Live kills, deaths, K/D, HS%, assists, damage, ADR, plants, defuses, hostage rescues, and MVPs.

API & HTTP endpoints (admin `/api/*` routes are authenticated via `Authorization: Bearer <rcon_password>` or `X-Admin-Token`, verified in constant time; `/api/server-info` is public for browser WebTransport discovery):
- `GET /admin` — Admin HTML shell (requires `--admin`)
- `GET /api/server-info` — Public WebSocket/WebTransport port & `serverCertificateHashes` metadata JSON
- `GET /api/status` — Server status & available maps JSON
- `GET /api/players` — Connected players & bots JSON
- `GET /api/stats` — Match leaderboard & round history JSON
- `GET /api/replays` — Recorded round `.dem` index JSON
- `GET /api/replays/<id>.dem` — Download HLDEMO v5 round replay file
- `GET /api/replays/<id>/timeline` — 2D round replay timeline events JSON
- `GET /api/map-overview/<map>` & `GET /api/map-overview/<map>.png` — Tactical overview metadata & raster PNG
- `POST /api/rcon` — Execute `{"command":"..."}` (max 1024-byte command)
- `GET /api/invite` — Generate `?join=<host:port>&room=<code>` invite payload
- `GET /api/mods` — Loaded WASM/Python/AMXX plugins & ResMon CPU metrics JSON
- `POST /api/mods/<id>/toggle` — Pause or resume a loaded plugin live
- `GET /api/mods/faults` & `GET /api/mods/faults/<file>` — Black-box `ModFaultDump` index & JSON download
- `GET /api/mods/source/<path>` & `PUT /api/mods/source/<path>` — Read or syntax-check + hot-reload sandboxed `.py` plugin source
- `GET /docs/`, `GET /mods/`, `GET /playground/` — Static developer docs portal, plugin hub, and live browser Python playground

---

## 4. Round `.dem` Replays & Match Stats

`cs-server` records per-round **HLDEMO Protocol 5** (`.dem`) files into a bounded in-memory ring buffer (`RoundReplayStore`, default 32 rounds / 128 MiB cap) using `DemoRecorder`.

- Download any completed round's `.dem` file directly from the **Round `.dem` Replays** table in `/admin` or via `GET /api/replays/<id>.dem`.
- Downloaded `.dem` files are standard GoldSrc Protocol 5 demos playable in `cs-client` or retail CS 1.6 (`viewdemo <file>` / `playdemo <file>`).
- `MatchStatsTracker` tracks per-round and match-wide ADR (`damage / rounds_played`), HS%, automatic damage-threshold assists (`>= 40` damage), bomb plants/defuses, hostage rescues, and round MVPs.

---

## 5. Lobby Invite Links & `cs-master` Signaling

Use the **One-Click Lobby Invite Builder** in `/admin` (or `GET /api/invite?host=<host>&port=27016&room=<code>`) to generate shareable web join links:

```text
https://play.example.com/?join=play.example.com%3A27016&room=dust-01
```

Native GoldSrc and `cs-client` players can join directly from console with:

```text
connect play.example.com:27015
```

### Standalone Master & WebRTC Signaling Server (`cs-master`)

Run `cs-master` when hosting an external server directory (`--udp`) or HTTP JSON lobby/WebRTC signaling service (`--http`):

```bash
cargo build --release -p cs-master --bin cs-master
./target/release/cs-master \
  --udp 0.0.0.0:27010 \
  --http 0.0.0.0:27080 \
  --allow-origin https://play.example.com
```

- `--allow-origin <origin>` (repeatable, default: none): Explicitly allowlists CORS `Origin` values for the `cs-master` HTTP API (`/servers`, `/lobbies`, `/lobbies/<room>/signal`). Wildcard `Access-Control-Allow-Origin: *` is disabled by default, so you must pass `--allow-origin <origin>` for each browser UI origin (e.g. GitHub Pages or a separately hosted web frontend) that queries `cs-master` cross-origin.
- Browser WebRTC P2P rooms receive a per-room `signal_token` on `POST /lobbies`, append it to the share link fragment (`#signal_token=<token>`), and authenticate signaling requests with the `X-Lobby-Token` header (`Access-Control-Allow-Headers: Content-Type, Authorization, X-Lobby-Token`).

---

## 6. Linux, macOS & Steam Deck Paths

`cs_platform::xdg` locates configuration, user data, and Half-Life installations without `unsafe` code:

- **Linux (XDG)**:
  - Config: `$XDG_CONFIG_HOME/cs16-rs` (fallback `~/.config/cs16-rs`)
  - Data: `$XDG_DATA_HOME/cs16-rs` (fallback `~/.local/share/cs16-rs`)
  - Steam libraries: `~/.local/share/Steam`, `~/.steam/steam`, `~/.steam/debian-installation`, and Flatpak Steam (`~/.var/app/com.valvesoftware.Steam/.local/share/Steam`), parsing `steamapps/libraryfolders.vdf`.
- **Steam Deck / SteamOS**:
  - Detected via `SteamDeck=1`, `XDG_CURRENT_DESKTOP=gamescope`, `/etc/steamos-release`, or `/etc/os-release` (`ID=steamos` / `VARIANT_ID=steamdeck`).
  - Checks `libraryfolders.vdf` plus microSD mounts (`/run/media/mmcblk0p1/SteamLibrary/steamapps/common/Half-Life`).
- **macOS**:
  - Config & Data: `~/Library/Application Support/cs16-rs`
  - Steam library: `~/Library/Application Support/Steam/steamapps/libraryfolders.vdf`
- **Override anywhere**: Set `CS16_GAMEDIR=/path/to/Half-Life` or pass `--gamedir /path/to/Half-Life`.
