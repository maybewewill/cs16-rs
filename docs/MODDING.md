# Modding Guide (ABI v2)

Online portals: [Docs & API (`/docs/`)](https://maybewewill.github.io/cs16-rs/docs/) · [Python Playground (`/playground/`)](https://maybewewill.github.io/cs16-rs/playground/) · [Plugin Hub (`/mods/`)](https://maybewewill.github.io/cs16-rs/mods/)

`cs16-rs` runs **Python 3**, **Rust**, **C++20**, **Go/WASI**, and legacy **AMX Mod X (`.amxx`)** plugins side-by-side on `cs-server`, `cs-local`, and `cs-web`. Each plugin is sandboxed with fuel and memory caps; a fault isolates only that plugin and writes a replayable dump to `logs/mod_faults/`.

---

## Built-In Plugins (`configs/plugins.toml`)

Build and validate all 15 plugins with `cargo xtask mod build`:

| Category | Plugin | Language | Summary |
|---|---|---|---|
| Standard | `mods/std/admin` | Rust WASM | RBAC admin commands (`amx_kick`, `amx_ban`, `amx_slay`, `amx_slap`, `amx_map`, `amx_csay`) |
| Standard | `mods/std/mapmanager` | Go / WASI | `rtv`, `nominate`, `timeleft`, `nextmap`, end-of-map vote |
| Standard | `mods/std/statsx` | Rust WASM | Persistent `/rank`, `/top15`, `/me`, `/hp` leaderboard |
| Standard | `mods/std/restmenu` | C++20 WASM | Weapon restriction menu (`CanBuyItem`) |
| Community | `mods/community/resetscore.py` | Python 3 | `/rs`, `/resetscore` with VFX aura and EN/RU i18n |
| Community | `mods/community/vip_system.py` | Python 3 | VIP flags, bonus armor/money, round menus, custom weapons |
| Community | `mods/community/afk_control.py` | Python 3 | Idle detection, bomb transfer, spec/kick |
| Community | `mods/community/damager_and_parachute.py` | Python 3 | HUD hit-damage indicator and `+use` parachute |
| Community | `mods/community/antiflood_admanager.py` | Python 3 | Chat flood protection and timed announcements |
| Gamemode | `mods/gamemodes/semiclip` | Rust WASM | Teammate pass-through + fade |
| Gamemode | `mods/gamemodes/csdm` | Rust WASM | Deathmatch instant respawn, weapon menu, spawn protection |
| Gamemode | `mods/gamemodes/gungame` | Rust WASM | 24-level weapon ladder, knife steal, turbo |
| Gamemode | `mods/gamemodes/zombie_plague` | Rust WASM | Infection rounds, Nemesis/Survivor, laser mines, shop |
| Gamemode | `mods/gamemodes/retakes` | Rust WASM | 3T vs 4CT A/B post-plant scenarios, `/guns`, AWP cap, scramble |
| Gamemode | `mods/gamemodes/multi_1v1.py` | Python 3 | Multi-arena 1v1 ladder, `/guns`, Elo `/top1v1` & `!rank` |

---

## 1. Python 3 (`mods/*.py`)

Zero-compile pure-Rust interpreter (`cs-mod-py`). Drop `.py` files in `mods/community/` — edits hot-reload in `< 5 ms` with `sv_mod_autoreload 1` while keeping `mod.storage`. Type stubs: [`sdk/python/cs16.pyi`](../sdk/python/cs16.pyi).

```python
from cs16 import mod, vfx, Color, HookAction

@mod.info(id="hello_vip", version="1.0.0", permissions=["entities", "messages", "vfx", "admins", "commands"])
def _meta(): pass

@mod.chat_command("/rs", "/resetscore")
def cmd_rs(player, args):
    player.reset_score()
    player.chat(f"{Color.GREEN}[RS]{Color.DEFAULT} {player.tr('RS_DONE', name=player.name)}")
    return HookAction.SUPERCEDE

@mod.hook("player_take_damage", phase="pre")
def on_damage(ev):
    if ev.attacker and ev.attacker.has_flag("t"):
        ev.damage = ev.damage * 1.15
        return HookAction.OVERRIDE
    return HookAction.CONTINUE
```

---

## 2. Rust WASM (`cs-mod-sdk`)

```bash
cargo xtask mod new my_gamemode --lang rust
cargo xtask mod build
```

```rust
use cs_mod_sdk::{
    CustomWeaponBuilder, HookAction, HookId, HookPhase, HostBridge, Player, cs_mod_hook,
    cs_mod_init, vfx, weapon_id,
};

cs_mod_sdk::cs16_wasm_host_bridge!();

#[cs_mod_init]
pub fn init_mod(host: &mut impl HostBridge) -> i32 {
    CustomWeaponBuilder::new("golden_ak47", weapon_id::AK47)
        .display_name("Golden AK-47")
        .damage_mult(1.5)
        .clip_size(35)
        .register(host);
    host.hook_register(HookId::PlayerSpawn, HookPhase::Post, 0);
    0
}

#[cs_mod_hook(PlayerSpawn, post)]
pub fn on_player_spawn(host: &mut impl HostBridge) -> HookAction {
    let p = Player::new(host.hook_arg_i32(0).clamp(0, 31) as u8);
    p.give_custom_weapon(host, "golden_ak47");
    if let Some(pos) = p.origin(host) {
        vfx::shockwave_ring(host, pos, 180.0, [255, 200, 0, 220], 8, 12, None);
    }
    HookAction::Continue
}

cs_mod_sdk::cs16_wasm_exports! {
    init: init_mod,
    hooks: [(HookId::PlayerSpawn, HookPhase::Post) => on_player_spawn],
}
```

Unit-test natively without running the server via `cs_mod_sdk::MockHostBridge`.

---

## 3. C++20 (`sdk/cpp/cs16_mod.hpp`) & Go/WASI (`sdk/go/cs16mod`)

```bash
# C++20 (header-only, no stdlib/RTTI/exceptions)
cargo xtask mod new my_cpp_mod --lang cpp
clang++ --target=wasm32-unknown-unknown -O2 -std=c++20 -nostdlib \
  -Wl,--no-entry -Wl,--allow-undefined -Wl,--export-dynamic \
  -I sdk/cpp mods/my_cpp_mod/main.cpp -o mods/my_cpp_mod/server.wasm

# Go >= 1.24 (wasip1)
cargo xtask mod new my_go_mod --lang go
(cd mods/my_go_mod && GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -o server.wasm .)
```

---

## 4. Shared Platform APIs

| Primitive | Summary |
|---|---|
| `vfx_*` | Protocol 48 `SVC_TEMPENTITY` helpers (`laser_beam`, `shockwave_ring`, `explosion`, `aura_light`, `screen_fade`, etc.) |
| `CustomWeaponSpec` | Declarative custom `v_`/`p_`/`w_` models, sound, damage, clip, recoil, knockback, and cost |
| `i18n` | `configs/lang/*.toml` + AMXX `data/lang/*.txt`; players switch via `/lang en` or `/lang ru` |
| RBAC Admins | `configs/admins.toml` + `users.ini` (`a..z` flags by SteamID, IP, or Name + `_pw`) |
| Paginated Menus | `MenuManager` (`1..7`, `8. Back`, `9. More`, `0. Exit`, `\y`/`\w`/`\r`/`\d`/`\R` styling) |
| Cross-Lang RPC | Synchronous `rpc_export`/`rpc_call` and events across Python, Rust, C++, Go, and AMXX |
| Webhooks | Non-blocking HTTP POST gated by `permissions = ["http:<host>"]` |

---

## 5. Legacy AMX Mod X Migration

Convert `users.ini`, `plugins*.ini`, `maps.ini`, `amxx.cfg`, and `data/lang/*.txt` in one command:

```bash
cargo xtask import-amxx /path/to/cstrike/addons/amxmodx --out-dir .
cargo run -p cs-server -- --map de_dust2 --plugins-toml configs/plugins.toml --admin
```

Stock plugins (`admin.amxx`, `mapchooser.amxx`, `statsx.amxx`, `restmenu.amxx`, `antiflood.amxx`, etc.) map to native equivalents; custom `.amxx` binaries run on `cs-amxx` (Pawn 3.2 VM).

---

## 6. Crash Replay & Resource Monitor

Plugin traps or `OutOfFuel` faults write a `<= 256 KiB` JSON dump to `logs/mod_faults/` (32-slot ring buffer). Replay offline in `< 10 ms`:

```bash
cargo xtask mod replay logs/mod_faults/<dump>.json
cargo xtask mod replay logs/mod_faults/<dump>.json --mod-path mods/community/my_mod.py
```

Console / RCON commands:
- `mod_list` / `amx_plugins` — loaded plugins, language, status, CPU `us/tick`, memory KB
- `mod_stats` — live `resmon` sorted by CPU (`AVG`, `P99`, `MAX`, fuel, calls, faults)
- `mod_pause <id>` / `mod_unpause <id>` / `mod_reload <id|all>`

Web Admin (`/admin` → **Mods & ResMon Studio**) provides live CPU bars, Pause/Resume/Reload, fault dump downloads, and a sandboxed editor for `mods/*.py` and `configs/*.{toml,cfg,txt}` with `< 5 ms` hot-reload.
