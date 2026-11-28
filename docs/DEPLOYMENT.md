# Deploying `cs16-rs`

> No Valve assets are bundled with `cs16-rs` or its Docker image. Mount your Half-Life / CS 1.6 directory read-only, or pass `--demo` to run clean-room `dm_rusthouse`.

## 1. Single-Binary `cs-server`

```bash
cargo build --release -p cs-server --bin cs-server
./target/release/cs-server \
  --proto48 \
  --gamedir /path/to/Half-Life \
  --port 27015 \
  --web-port 27016 \
  --web-dir ./dist/web \
  --map de_dust2 \
  --maxplayers 16 \
  --bots 4 \
  --admin \
  +rcon_password your-strong-secret
```

### `cs-server` CLI Flags

| Flag / Alias | Value | Description |
|---|---|---|
| `--proto48` / `-console` | _(switch)_ | Protocol 48 dedicated server mode (HLDS-compatible no-op). |
| `--gamedir` / `-g` | `<path>` | Half-Life root containing `cstrike/` and `valve/` (or `CS16_GAMEDIR`). |
| `-game` | `<mod>` | Mod subdir under `--gamedir` (default `cstrike`). |
| `--map` / `-m` / `+map` | `<name>` | Starting map (default `de_dust2`, or `dm_rusthouse` with `--demo`). |
| `--ip` / `-ip` / `+ip` | `<addr>` | Bind address (default `0.0.0.0`). |
| `--port` / `-p` / `-port` / `+port` | `<u16>` | UDP Protocol 48 game, A2S, and RCON port (default `27015`). |
| `--maxplayers` / `-maxplayers` / `+maxplayers` | `1..32` | Max player slots. |
| `--hostname` / `+hostname` | `<name>` | Server hostname. |
| `--bots` / `-b` | `0..32` | Initial ZBot count (`bot_quota`). |
| `--sys-ticrate` / `-sys_ticrate` / `+sys_ticrate` | `<hz>` | Server tick rate (`sys_ticrate`). |
| `-pingboost` | `0..3` | HLDS-compatible frame pacing (`0..=3`). |
| `--web-port` | `<u16>` | TCP port for `/ws`, static files, `/admin`, `/api/*`, `/docs/`, `/mods/`, `/playground/`. |
| `--web-dir` | `<dir>` | Static directory served on `--web-port` (e.g. `dist/web`). |
| `--embed-web` | _(switch)_ | Serve compiled-in web UI without `--web-dir`. |
| `--webtransport-port` | `<u16>` | UDP port for HTTP/3 WebTransport datagrams alongside `--web-port`. |
| `--wt-cert` / `--wt-key` | `<pem>` | TLS cert/key PEM pair for `--webtransport-port` (omitted → ephemeral 13-day ECDSA P-256 cert). |
| `--admin` | _(switch)_ | Enable `/admin` UI and authenticated `/api/*` endpoints. |
| `--replay-rounds` | `<usize>` | Round `.dem` replay ring buffer capacity (default `32`; `0` disables). |
| `--mods-dir` | `<dir>` | Load WASM (`.wasm`/`.csmod`) and Python (`.py`) mods from directory. |
| `--amxx-dir` | `<dir>` | Load `.amxx` plugins from directory (incompatible with `--walk-game`). |
| `--plugins-toml` | `<file>` | Load plugins and paths from a manifest (e.g. `configs/plugins.toml`). |
| `--import-amxx` | `<dir>` | Import `addons/amxmodx` into `cs16-rs` configs and exit. |
| `--out-dir` | `<dir>` | Output directory for `--import-amxx`. |
| `--master` | `<ip:port>` | Master server heartbeat target (repeatable). |
| `-nomaster` | _(switch)_ | Disable master server registration. |
| `-insecure` | _(switch)_ | Advertise non-VAC/insecure in `A2S_INFO`. |
| `--relay-allow` | `<ip:port>` | Allowlisted UDP target for `/relay` WS-to-UDP bridge (repeatable; needs `--web-port`). |
| `--relay-no-rcon` | _(switch)_ | Block RCON OOB packets on `/relay`. |
| `--demo` | _(switch)_ | Boot clean-room `dm_rusthouse` with no retail assets. |
| `--walk-game` | _(switch)_ | Minimal walk-only engine test mode. |
| `+<cvar> <value>` | `<val>` | Set initial CVar at startup (e.g. `+rcon_password secret +mp_freezetime 0`). |

---

## 2. Docker & Docker Compose

`Dockerfile` builds `cs-server` and the `cs-web` WASM bundle in a multi-stage `--locked` Rust build and runs as unprivileged user `cs16` on `debian:bookworm-slim`.

```bash
# Docker Compose
export CS16_GAMEDIR=/srv/steam/Half-Life
export CS16_MAP=de_dust2
export CS16_MAXPLAYERS=16
export CS16_HOSTNAME="My CS 1.6 Server"
docker compose up -d --build
```

```bash
# Direct docker run
docker build -t cs16-rs/cs-server:latest .
docker run -d --name cs16-server \
  -p 27015:27015/udp -p 27016:27016/tcp \
  -v /srv/steam/Half-Life:/gamedir:ro \
  cs16-rs/cs-server:latest \
  --proto48 --gamedir /gamedir --port 27015 --web-port 27016 --web-dir /app/web --map de_dust2
```

Ports: `27015/udp` (Protocol 48, A2S, RCON), `27016/tcp` (Web client, `/ws`, `/admin`, `/api/*`), optional `27017/udp` (HTTP/3 WebTransport).

---

## 3. Web Admin (`/admin`) & HTTP API

Enable with `--admin` and set `rcon_password`. Protected `/api/*` routes require `Authorization: Bearer <rcon_password>` or `X-Admin-Token` (constant-time check). `/api/server-info` is public.

| Endpoint | Method | Purpose |
|---|---|---|
| `/admin` | GET | Web Admin UI (players, bots, map switcher, RCON, leaderboard, 2D replays, ResMon) |
| `/api/server-info` | GET | Public WebSocket / WebTransport port and `serverCertificateHashes` |
| `/api/status` | GET | Server status and map list |
| `/api/players` | GET | Connected human players and ZBots |
| `/api/stats` | GET | Match leaderboard (K/D, HS%, ADR, assists, plants/defuses, MVPs) |
| `/api/replays` | GET | Recorded HLDEMO v5 round index (ring buffer: 32 rounds / 128 MiB cap) |
| `/api/replays/<id>.dem` | GET | Download standard `.dem` playable via `viewdemo` / `playdemo` |
| `/api/replays/<id>/timeline` | GET | 2D round replay timeline JSON |
| `/api/map-overview/<map>[.png]` | GET | Tactical map overview metadata and PNG |
| `/api/rcon` | POST | Execute `{"command":"..."}` (max 1024 bytes) |
| `/api/invite` | GET | Generate `?join=<host:port>&room=<code>` invite link |
| `/api/mods` | GET | Loaded WASM/Python/AMXX plugins and ResMon CPU metrics |
| `/api/mods/<id>/toggle` | POST | Pause or resume a plugin live |
| `/api/mods/faults[/<file>]` | GET | Black-box `ModFaultDump` index and JSON download |
| `/api/mods/source/<path>` | GET / PUT | Read or syntax-check + hot-reload sandboxed `.py` plugin source |
| `/docs/`, `/mods/`, `/playground/` | GET | Static docs portal, plugin hub, and browser Python playground |

---

## 4. `cs-master` & WebRTC Signaling

```bash
cargo build --release -p cs-master --bin cs-master
./target/release/cs-master \
  --udp 0.0.0.0:27010 \
  --http 0.0.0.0:27080 \
  --allow-origin https://play.example.com
```

- `--allow-origin <origin>` (repeatable, default: none): CORS allowlist for `/servers`, `/lobbies`, `/lobbies/<room>/signal`. Wildcard `*` is disabled.
- `POST /lobbies` issues a per-room `signal_token` passed in `#signal_token=<token>` and authenticated via `X-Lobby-Token`.
- Native join: `connect play.example.com:27015`. Browser invite: `https://play.example.com/?join=play.example.com%3A27016&room=dust-01`.

---

## 5. Asset & Config Paths

| Platform | Config / Data | Steam Auto-Discovery |
|---|---|---|
| Linux (XDG) | `$XDG_CONFIG_HOME/cs16-rs` · `$XDG_DATA_HOME/cs16-rs` | `~/.local/share/Steam`, `~/.steam/*`, Flatpak Steam (`libraryfolders.vdf`) |
| Steam Deck | Same as Linux (auto-detected via `SteamDeck=1` / `gamescope` / SteamOS) | Above + `/run/media/mmcblk0p1/SteamLibrary/steamapps/common/Half-Life` |
| macOS | `~/Library/Application Support/cs16-rs` | `~/Library/Application Support/Steam/steamapps/libraryfolders.vdf` |
| Windows | `%APPDATA%\cs16-rs` | Registry / `libraryfolders.vdf` |

Override on any OS with `CS16_GAMEDIR=/path/to/Half-Life` or `--gamedir /path/to/Half-Life`.
