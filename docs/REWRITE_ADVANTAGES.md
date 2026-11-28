# GoldSrc (C/C++) vs `cs16-rs` (Safe Rust)

Measured back-to-back on Windows 11 `x86_64`, NVIDIA RTX 5070 Laptop GPU (Vulkan), Rust `1.100.0` (`[profile.release]`: `opt-level = 3`, `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`) against retail Steam `hlds.exe` Build 10210 (`1.1.2.7`) on real `de_dust2` assets.

---

## 1. Server Head-to-Head (`32p de_dust2`)

| Metric | Retail `hlds.exe` (Build 10210) | `cs-server` (Vanilla) | `cs-server` (+31 ZBots & 9 Mods) | vs Retail |
|---|---:|---:|---:|---|
| Cold Startup → `A2S_INFO` (median of 3) | `324.28 ms` | **`152.41 ms`** (0 bots)<br>**`156.92 ms`** (31 bots) | **`192.84 ms`** | **2.13x faster** (`1.68x` w/ bots+mods) |
| Idle RAM (WS / Private) | `89.93 / 80.64 MiB` | **`77.34 / 72.12 MiB`** | **`90.73 / 88.55 MiB`** | **-14.0% WS / -10.6% Private** |
| Active RAM (WS / Private) | `110.44 / 101.09 MiB` (1p) | **`77.52 / 72.25 MiB`** (31 bots) | **`97.20 / 93.82 MiB`** (32p+mods) | **-29.8% WS** (31 bots) / **-12.0%** (32p+mods) |
| Tick Rate Ceiling | `97.81 Hz` default<br>`646.12 Hz` uncapped (0 bots) | **`2,506 Hz`** (`0.3991 ms` avg, 32p+31 bots) | **`2,506 Hz`** (25.1x headroom @ 100 Hz) | **3.88x higher** |
| Disk Binary Footprint | `29.83 MiB` (12 DLLs/EXE) | **`15.87 MiB`** (1 binary) | **`15.87 MiB`** | **-46.8%**, zero external DLLs |
| `cs-probe` Parse Errors | `0` (`58` deltas) | **`0`** (`55` deltas) | **`0`** (`55` deltas) | Two-way wire parity |

---

## 2. `cargo xtask bench --suite all --gpu` (`dev` vs `--release` LTO)

| Suite / Metric | `dev` (`opt-level = 0`) | `--release` LTO (`opt-level = 3`) | Speedup |
|---|---:|---:|---:|
| **Server (32p + 31 ZBots, 100 ticks)** — init | `223.864 ms` | **`62.809 ms`** | **3.56x** |
| Server tick avg / p99 / max | `1.1811` / `2.3925` / `2.5335 ms` | **`0.3991`** / **`0.7627`** / **`0.7636 ms`** | **2.96x avg / 3.14x p99** |
| Server delta wire output | `20 pkts`, `52.6 B` avg (`8.42 kbps`) | **`20 pkts`, `52.6 B` avg (`8.42 kbps`)** | `0 B` diff |
| **Delta Codec (100k ops)** — encode / decode | `2,286.75` / `1,409.25 ns/op` | **`615.92`** / **`155.07 ns/op`** | **3.71x / 9.09x** |
| Delta total / throughput / bytes | `3,696.00 ns` · `270.6k/s` · `1,795,811 B` | **`770.99 ns`** · **`1.30M/s`** · **`1,795,811 B`** | **4.79x**, bit-exact |
| **Client CPU (1k frames, 32p, 64 TE)** — avg / p99 | `408.82` / `445.60 us` (`2,446 FPS`) | **`36.78`** / **`44.00 us`** (`27,189 FPS`) | **11.12x** |
| **Vulkan GPU (`1280×800`, 16 MDL + 45 smokes)** — avg / p99 | `2.2163` / `2.8256 ms` (`451 FPS`) | **`0.4098`** / **`0.8060 ms`** (`2,440 FPS`) | **5.41x** |
| GPU draw calls / upload per frame | `67.0` (`1` smoke DC) / `74.85 KiB` | **`67.0` (`1` smoke DC) / `74.85 KiB`** | 45x fewer smoke DCs |

Visual parity (`cargo run --release -p xtask -- visual-diff` on `de_dust2` `1280×720`): retail `right_wall` reference `(113, 96, 65) ± 4` vs `cs16-rs` `(112.6, 95.2, 65.0)` — delta `(-0.4, -0.8, +0.0)` (**PASS**).

---

## 3. Binary & Browser Footprint

| Artifact | Size | Contents |
|---|---:|---|
| `cs-server.exe` (`x86_64`) | **`15.87 MiB`** | Protocol 48 engine, ZBots, Web Admin, embedded PWA, WebTransport, 5-lang mod host |
| `cs-client.exe` (`x86_64`) | **`26.61 MiB`** | `wgpu 30` Vulkan/DX12 client, VGUI2, audio, Steam Voice, listen server, `dm_rusthouse` |
| `cs-hltv` / `cs-probe` / `cs-master` / `cs-relay` | **`1.76` / `1.56` / `1.14` / `1.13 MiB`** | Standalone infrastructure binaries |
| `cs_web_bg.wasm` (Browser PWA) | **`14.64 MiB` raw / `4.67 MiB` `gzip -9`** | Full engine, renderer, ZBots, Python 3 runtime, clean-room `dm_rusthouse` (`< 150 ms` boot) |

---

## 4. Engineering Differences

- **Memory Safety (`#![forbid(unsafe_code)]`):** Enforced workspace-wide across all 27 crates — asset parsers (`BSP30`, `WAD3`, `MDL v10`, `SPR v2`, `.nav`, `HLDEMO v5`), Protocol 48 codec, HTTP/3 WebTransport, WebSocket, Pawn 3.2 VM, `wasmi` host, and Python 3 runtime.
- **Hardened Boundaries:** `cl_filterstuffcmd` blocks slowhacking; `cs-relay` and WebTransport enforce allowlists and token-bucket limits; Web Admin checks `rcon_password` in constant time and sandboxes file edits.
- **Modern `wgpu` Renderer:** GPU `.mdl` vertex skinning (static rest-pose buffers + `6 KiB` bone UBO), 1-draw-call batched smoke sprites, cached `GammaTables`, optional `r_fsr` (FSR 1.0) and `r_rtx` (WGSL SAH BVH) off by default.
- **Engine & Audio:** Parallel deterministic snapshot compression (`std::thread::scope` for `>= 4` clients), bit-packed `Vec<u64>` PVS/PAS, lock-free `GoldSrcMixer` audio thread, `gl_lowlatency 1` single-frame scanout, and HTTP/3 WebTransport unreliable datagrams alongside UDP and WebSocket.

---

## 5. Modding Comparison

| Capability | Legacy AMX Mod X / Metamod | `cs16-rs` (ABI v2) |
|---|---|---|
| Languages | Pawn 3.2 or native C++ `.dll`/`.so` | Python 3, Rust, C++20, Go/WASI, and `.amxx` |
| Iteration | External compile + map change | `< 5 ms` Python hot-reload preserving storage |
| Isolation & Debugging | Plugin crash kills server | Fuel/memory caps + `< 10 ms` offline `ModFaultDump` replay |
| Profiling | External plugins | Built-in `mod_stats` + `/admin` ResMon CPU bars |
| Migration | Manual | `cargo xtask import-amxx` imports configs, lang, and plugins |
