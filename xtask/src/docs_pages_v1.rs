//! `v1.0.0` technical documentation pages, `CustomWeaponSpec` field reference cards,
//! `cs-client` / `cs-server` CLI flag reference cards, and optional modern graphics CVar specs.

use std::fmt::Write as _;

use crate::docs_gen::{
    SearchEntry, html_escape, render_code_tabs, render_docs_shell, render_single_code, slugify,
};
use crate::syntax_hl::Lang;

/// Canonical `v1.0.0` optional modern graphics CVars (`r_fsr*` and `r_rtx*`).
///
/// Merged into `introspect_cvars` only when not already emitted by `docs/parity/cvars.toml` /
/// `CVarRegistry`, so merging Wave 2 graphics tracks seamlessly overrides with live values.
pub(crate) struct ModernGraphicsCvarSpec {
    pub id: &'static str,
    pub default_value: &'static str,
    pub range: &'static str,
    pub flags: &'static [&'static str],
    pub group: &'static str,
    pub description: &'static str,
    pub side_effect: &'static str,
}

pub(crate) const V1_MODERN_GRAPHICS_CVARS: &[ModernGraphicsCvarSpec] = &[
    ModernGraphicsCvarSpec {
        id: "r_fsr",
        default_value: "0",
        range: "0 | 1",
        flags: &["ARCHIVE"],
        group: "FSR 1.0",
        description: "Master toggle for optional AMD FidelityFX Super Resolution 1.0 (EASU 12-tap + RCAS). Off (0) by default for pixel-pure vanilla GoldSrc rendering.",
        side_effect: "Reallocates the off-screen 3D scene color target to scaled render resolution while keeping VGUI2, skrifa fonts, and HUD at 1.0x native resolution.",
    },
    ModernGraphicsCvarSpec {
        id: "r_fsr_quality",
        default_value: "1",
        range: "0..=3 (Ultra=0, Quality=1, Balanced=2, Perf=3)",
        flags: &["ARCHIVE"],
        group: "FSR 1.0",
        description: "Selects the FSR 1.0 internal resolution scale preset (0=Ultra Quality 0.77x, 1=Quality 0.67x, 2=Balanced 0.59x, 3=Performance 0.50x).",
        side_effect: "Recomputes internal 3D scene dimensions on next swapchain frame when r_fsr 1 is active.",
    },
    ModernGraphicsCvarSpec {
        id: "r_fsr_sharpness",
        default_value: "0.2",
        range: "0.0..=2.0 (stops, lower = sharper)",
        flags: &["ARCHIVE"],
        group: "FSR 1.0",
        description: "RCAS (Robust Contrast-Adaptive Sharpening) attenuation in stops (0.0 = maximum crispness, 0.2 = recommended GoldSrc default, 2.0 = soft).",
        side_effect: "Updates the RCAS WGSL uniform buffer immediately with zero pipeline stall.",
    },
    ModernGraphicsCvarSpec {
        id: "r_fsr_scale",
        default_value: "0.67",
        range: "0.50..=1.00",
        flags: &["ARCHIVE"],
        group: "FSR 1.0",
        description: "Explicit custom internal 3D render scale multiplier overriding r_fsr_quality when custom scaling is selected.",
        side_effect: "Clamped safely to [0.50, 1.00]; 1.00 runs RCAS sharpening at native resolution without EASU downscale.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx",
        default_value: "0",
        range: "0 | 1",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Master toggle for optional GPU SAH BVH ray-traced lighting, shadows, reflections, and 1-bounce GI. Off (0) by default to guarantee 100% vanilla Build 10210 visuals.",
        side_effect: "Builds and uploads the static BSP + dynamic entity SAH BVH storage buffers on map load or toggle; runs pure WGSL traversal on Vulkan, DX12, Metal, and WebGPU.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx_shadows",
        default_value: "1",
        range: "0 | 1",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Enables ray-traced directional sky/sun and point-light soft shadows against BSP world geometry and StudioModel player hitboxes.",
        side_effect: "Evaluated only when r_rtx 1; falls back cleanly to authentic GoldSrc BSP lightmaps when 0.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx_reflections",
        default_value: "1",
        range: "0 | 1",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Enables ray-traced specular reflections on R_TURBSIN animated water surfaces, glass, and metallic/glossy WAD materials.",
        side_effect: "Perturbs reflection rays using the exact 256-entry R_TURBSIN water normal derivative when r_rtx 1.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx_gi",
        default_value: "1",
        range: "0 | 1",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Enables 1-bounce cosine-weighted diffuse Global Illumination (color bleeding from sunlit sandstone, crates, and dynamic muzzleflash/explosion lights).",
        side_effect: "Accumulates temporal irradiance history in ping-pong RGBA16F buffers with disocclusion rejection.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx_ao",
        default_value: "1",
        range: "0 | 1",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Enables short-range ray-traced Ambient Occlusion (RTAO) in corners, stairwells, crates, and around player feet.",
        side_effect: "Modulates indirect ambient lighting in the lighting composite pass when r_rtx 1.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx_bounces",
        default_value: "1",
        range: "1..=2",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Maximum indirect ray bounce depth for diffuse GI and secondary reflections.",
        side_effect: "Higher values increase GPU fragment/compute ray traversal budget proportionally.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx_spp",
        default_value: "1",
        range: "1..=4",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Stochastic rays per pixel per frame before temporal accumulation and spatial À-Trous denoising.",
        side_effect: "1 spp with temporal reprojection targets 60–144 FPS; 2–4 spp reduces motion lag on high-end GPUs.",
    },
    ModernGraphicsCvarSpec {
        id: "r_rtx_denoise",
        default_value: "1",
        range: "0 | 1",
        flags: &["ARCHIVE"],
        group: "RTX BVH",
        description: "Toggles the edge-stopping temporal + spatial À-Trous denoiser over raw ray-traced shadow/GI/AO buffers.",
        side_effect: "Preserves crisp pixel-art WAD texture edges using normal/depth/albedo stopping weights.",
    },
];

// ===========================================================================
// 1. CustomWeaponSpec / CustomWeaponBuilder Structured Mintlify/Rustdoc Cards
// ===========================================================================

struct CustomWeaponFieldDoc {
    name: &'static str,
    ty: &'static str,
    default_range: &'static str,
    description: &'static str,
    side_effect: &'static str,
    py_snippet: &'static str,
    rust_snippet: &'static str,
    cpp_snippet: &'static str,
    go_snippet: &'static str,
    amxx_snippet: &'static str,
}

const CUSTOM_WEAPON_FIELDS: &[CustomWeaponFieldDoc] = &[
    CustomWeaponFieldDoc {
        name: "id_name",
        ty: "String / str",
        default_range: "Required, unique slug",
        description: "Unique registry identifier passed to give_custom_weapon(slot, id_name) and tracked across inventory slots.",
        side_effect: "Re-registering an existing id_name replaces its definition atomically on hot-reload.",
        py_snippet: "CustomWeapon(id_name=\"golden_ak47\", base_weapon=WeaponId.AK47)",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47)",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\nbase_weapon=28\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\nbase_weapon=28\\n\"",
        amxx_snippet: "// Replaces custom weapon global bitmask flags in AMXX\nnew const WEAPON_ID[] = \"golden_ak47\";",
    },
    CustomWeaponFieldDoc {
        name: "base_weapon",
        ty: "u8 (WeaponId)",
        default_range: "1..=30 (default 28 = AK47)",
        description: "Underlying CS 1.6 WeaponId supplying animations, firing cadence, penetration, reload timing, and killfeed icon.",
        side_effect: "Determines inventory bucket (primary/secondary/knife), ammo type, and Protocol 48 WeaponList slot.",
        py_snippet: "CustomWeapon(id_name=\"frost_m4\", base_weapon=WeaponId.M4A1)",
        rust_snippet: "CustomWeaponBuilder::new(\"frost_m4\", weapon_id::M4A1)",
        cpp_snippet: "const char *spec = \"id=frost_m4\\nbase_weapon=22\\n\"; // CSW_M4A1",
        go_snippet: "spec := \"id=frost_m4\\nbase_weapon=22\\n\"",
        amxx_snippet: "// Equivalent to CSW_M4A1 (22) weapon entity subclass\nnew const BASE_CSW = CSW_M4A1;",
    },
    CustomWeaponFieldDoc {
        name: "display_name",
        ty: "String / str",
        default_range: "Defaults to id_name",
        description: "Human-readable name rendered in HUD weapon switcher, buy/VIP menus, and server chat announcements.",
        side_effect: "Replicated in custom weapon catalog metadata for client HUD badges.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, display_name=\"Golden AK-47\")",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).display_name(\"Golden AK-47\")",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\ndisplay_name=Golden AK-47\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\ndisplay_name=Golden AK-47\\n\"",
        amxx_snippet: "client_print(id, print_chat, \"Equipped Golden AK-47\");",
    },
    CustomWeaponFieldDoc {
        name: "v_model",
        ty: "Option<String>",
        default_range: "None (uses base v_*.mdl)",
        description: "First-person viewmodel StudioModel path relative to cstrike/ (e.g. models/v_golden_ak47.mdl).",
        side_effect: "Automatically precached by cs-engine during ServerActivate and applied via pev->viewmodel on deploy.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, v_model=\"models/v_golden_ak47.mdl\")",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).v_model(\"models/v_golden_ak47.mdl\")",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\nv_model=models/v_golden_ak47.mdl\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\nv_model=models/v_golden_ak47.mdl\\n\"",
        amxx_snippet: "set_pev(id, pev_viewmodel2, \"models/v_golden_ak47.mdl\");",
    },
    CustomWeaponFieldDoc {
        name: "p_model",
        ty: "Option<String>",
        default_range: "None (uses base p_*.mdl)",
        description: "Third-person held weapon model path seen by other players and spectators.",
        side_effect: "Automatically precached and attached to the player's Bip01 R Hand bone via pev->weaponmodel.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, p_model=\"models/p_golden_ak47.mdl\")",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).p_model(\"models/p_golden_ak47.mdl\")",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\np_model=models/p_golden_ak47.mdl\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\np_model=models/p_golden_ak47.mdl\\n\"",
        amxx_snippet: "set_pev(id, pev_weaponmodel2, \"models/p_golden_ak47.mdl\");",
    },
    CustomWeaponFieldDoc {
        name: "w_model",
        ty: "Option<String>",
        default_range: "None (uses base w_*.mdl)",
        description: "World dropped weaponbox model path used when the player presses G (drop) or dies.",
        side_effect: "Automatically precached and assigned to the spawned weaponbox entity on drop.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, w_model=\"models/w_golden_ak47.mdl\")",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).w_model(\"models/w_golden_ak47.mdl\")",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\nw_model=models/w_golden_ak47.mdl\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\nw_model=models/w_golden_ak47.mdl\\n\"",
        amxx_snippet: "engfunc(EngFunc_SetModel, weaponbox, \"models/w_golden_ak47.mdl\");",
    },
    CustomWeaponFieldDoc {
        name: "fire_sound",
        ty: "Option<String>",
        default_range: "None (uses base weapon .wav)",
        description: "Custom primary-fire .wav sample relative to sound/ emitted on every shot.",
        side_effect: "Automatically precached and broadcast via SND_Spatialize over CHAN_WEAPON.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, fire_sound=\"weapons/golden_ak_fire.wav\")",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).fire_sound(\"weapons/golden_ak_fire.wav\")",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\nfire_sound=weapons/golden_ak_fire.wav\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\nfire_sound=weapons/golden_ak_fire.wav\\n\"",
        amxx_snippet: "emit_sound(id, CHAN_WEAPON, \"weapons/golden_ak_fire.wav\", VOL_NORM, ATTN_NORM, 0, PITCH_NORM);",
    },
    CustomWeaponFieldDoc {
        name: "damage_mult",
        ty: "f32",
        default_range: "1.0 (0.0..=10.0)",
        description: "Multiplier applied to base hitscan bullet damage before armor mitigation and PlayerTakeDamage hooks.",
        side_effect: "Stacks multiplicatively with hitbox multipliers (4.0x head, 1.25x stomach) and Pre damage overrides.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, damage_mult=1.35)",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).damage_mult(1.35)",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\ndamage_mult=1.35\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\ndamage_mult=1.35\\n\"",
        amxx_snippet: "SetHamParamFloat(4, damage * 1.35); // Inside Ham_TakeDamage Pre",
    },
    CustomWeaponFieldDoc {
        name: "clip_size",
        ty: "Option<i32>",
        default_range: "None (uses base weapon clip)",
        description: "Custom magazine capacity overriding the base weapon's default clip (clamped >= 0).",
        side_effect: "Applied automatically on grant and every subsequent reload completion; replicated in CurWeapon.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, clip_size=35)",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).clip_size(35)",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\nclip_size=35\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\nclip_size=35\\n\"",
        amxx_snippet: "cs_set_weapon_ammo(weapon_ent, 35);",
    },
    CustomWeaponFieldDoc {
        name: "deploy_speed_mult",
        ty: "f32",
        default_range: "1.0 (0.25..=4.0)",
        description: "Scales weapon draw/deploy ready delay (> 1.0 draws faster, < 1.0 draws heavier/slower).",
        side_effect: "Adjusts next_attack timer in cs-game weapon deploy logic without corrupting cl_lw animations.",
        py_snippet: "CustomWeapon(\"quick_awp\", WeaponId.AWP, deploy_speed_mult=1.25)",
        rust_snippet: "CustomWeaponBuilder::new(\"quick_awp\", weapon_id::AWP).deploy_speed_mult(1.25)",
        cpp_snippet: "const char *spec = \"id=quick_awp\\ndeploy_speed_mult=1.25\\n\";",
        go_snippet: "spec := \"id=quick_awp\\ndeploy_speed_mult=1.25\\n\"",
        amxx_snippet: "set_pdata_float(id, m_flNextAttack, 0.75, 5);",
    },
    CustomWeaponFieldDoc {
        name: "recoil_mult",
        ty: "f32",
        default_range: "1.0 (0.0..=3.0)",
        description: "Scales view punchangle kickback and spray spread growth per fired shot.",
        side_effect: "Values below 1.0 tighten spray patterns while keeping deterministic server-client prediction.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, recoil_mult=0.85)",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).recoil_mult(0.85)",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\nrecoil_mult=0.85\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\nrecoil_mult=0.85\\n\"",
        amxx_snippet: "set_pev(id, pev_punchangle, Float:{0.0, 0.0, 0.0});",
    },
    CustomWeaponFieldDoc {
        name: "knockback",
        ty: "f32",
        default_range: "1.0 (0.0..=8.0)",
        description: "Impulse velocity multiplier pushed onto damaged targets (ideal for Zombie Plague shotguns & rifles).",
        side_effect: "Applies directional horizontal impulse along bullet trace vector inside cs-game hit resolution.",
        py_snippet: "CustomWeapon(\"zp_m3\", WeaponId.M3, knockback=2.4)",
        rust_snippet: "CustomWeaponBuilder::new(\"zp_m3\", weapon_id::M3).knockback(2.4)",
        cpp_snippet: "const char *spec = \"id=zp_m3\\nknockback=2.4\\n\";",
        go_snippet: "spec := \"id=zp_m3\\nknockback=2.4\\n\"",
        amxx_snippet: "xs_vec_mul_scalar(vel, 2.4, vel); set_pev(victim, pev_velocity, vel);",
    },
    CustomWeaponFieldDoc {
        name: "cost",
        ty: "i32",
        default_range: "0 ($0..$16000)",
        description: "Metadata buy cost used by custom shop menus, VIP stores, and economy plugins.",
        side_effect: "Stored in the shared CustomWeaponSpec catalog (clamped >= 0); deduct money explicitly or via shop menu.",
        py_snippet: "CustomWeapon(\"golden_ak47\", WeaponId.AK47, cost=4500)",
        rust_snippet: "CustomWeaponBuilder::new(\"golden_ak47\", weapon_id::AK47).cost(4500)",
        cpp_snippet: "const char *spec = \"id=golden_ak47\\ncost=4500\\n\";",
        go_snippet: "spec := \"id=golden_ak47\\ncost=4500\\n\"",
        amxx_snippet: "cs_set_user_money(id, cs_get_user_money(id) - 4500);",
    },
];

/// Renders all 13 `CustomWeaponSpec` / `CustomWeaponBuilder` fields as structured Mintlify/Rustdoc cards.
pub(crate) fn render_custom_weapon_cards_section() -> String {
    let mut cards = String::with_capacity(CUSTOM_WEAPON_FIELDS.len() * 1600);
    for f in CUSTOM_WEAPON_FIELDS {
        let anchor = format!("cw-field-{}", slugify(f.name));
        let tabs = render_code_tabs(&[
            ("py", "Python 3", f.py_snippet),
            ("rust", "Rust", f.rust_snippet),
            ("cpp", "C++20", f.cpp_snippet),
            ("go", "Go", f.go_snippet),
            ("amxx", "AMXX .sma", f.amxx_snippet),
        ]);
        let ft = format!(
            "customweapon customweapondef customweaponbuilder {} {} {}",
            f.name, f.ty, f.description
        )
        .to_ascii_lowercase();
        let _ = write!(
            cards,
            r##"<article class="api-card" id="{anchor}" data-api-row data-api-cap="weapons" data-filter-text="{ft}">
  <div class="card-sig-head">
    <div class="card-sig-main">
      <code class="sig-mono">CustomWeaponSpec.{name}: {ty}</code>
      <div class="card-badges">
        <span class="pill pill-cap">cap: weapons</span>
        <span class="pill pill-layer">CustomWeaponBuilder</span>
      </div>
    </div>
    <a class="anchor-link" href="#{anchor}" data-copy-anchor="{anchor}" title="Copy permalink">#</a>
  </div>
  <p class="card-summary">{desc}</p>
  <div class="table-wrap">
    <table class="vgui-table compact param-table">
      <thead><tr><th>Field</th><th>Type</th><th>Default / Range</th><th>Description</th></tr></thead>
      <tbody>
        <tr><td><code>{name}</code></td><td><code>{ty}</code></td><td><code>{def_range}</code></td><td>{desc}</td></tr>
      </tbody>
    </table>
  </div>
  <div class="card-callout"><strong>Engine Side-Effects &amp; Replication:</strong> {side}</div>
  {tabs}
</article>"##,
            anchor = anchor,
            ft = html_escape(&ft),
            name = html_escape(f.name),
            ty = html_escape(f.ty),
            def_range = html_escape(f.default_range),
            desc = html_escape(f.description),
            side = html_escape(f.side_effect),
            tabs = tabs,
        );
    }

    format!(
        r#"<section class="doc-section" id="custom-weapon-fields">
  <h2>CustomWeaponDef / CustomWeaponSpec &amp; CustomWeaponBuilder Fields ({cnt} Fields)</h2>
  <p>Declarative weapon archetype schema defined in <code>cs_mod_api::CustomWeaponSpec</code>, built fluently via <code>cs_mod_sdk::CustomWeaponBuilder</code> (Rust) or <code>cs16.CustomWeapon</code> (Python 3), and registered with <code>register_custom_weapon</code>:</p>
  {cards}
</section>"#,
        cnt = CUSTOM_WEAPON_FIELDS.len(),
    )
}

// ===========================================================================
// 2. cs-server & cs-client CLI Flag Structured Mintlify/Rustdoc Cards
// ===========================================================================

struct CliFlagDoc {
    binary: &'static str,
    flag: &'static str,
    value_type: &'static str,
    default_range: &'static str,
    description: &'static str,
    side_effect: &'static str,
    example: &'static str,
}

const CS_SERVER_CLI_FLAGS: &[CliFlagDoc] = &[
    CliFlagDoc {
        binary: "cs-server",
        flag: "--gamedir <path> | -g <path>",
        value_type: "PathBuf",
        default_range: "Auto-discovered Steam Half-Life",
        description: "Root Half-Life directory containing valve/ and cstrike/ asset layers.",
        side_effect: "Overrides CS16_GAMEDIR and Steam libraryfolders.vdf auto-detection.",
        example: "cs-server --gamedir /srv/steam/Half-Life --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--map <name> | -m <name>",
        value_type: "String",
        default_range: "de_dust2 (or dm_rusthouse with --demo)",
        description: "Initial BSP map loaded on startup (without .bsp extension).",
        side_effect: "Loads maps/<name>.bsp, spawns entities, and activates ServerActivate hooks.",
        example: "cs-server --map de_inferno --maxplayers 16",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--port <u16> | -p <u16>",
        value_type: "u16",
        default_range: "27015",
        description: "UDP listening port for native GoldSrc / cs-client Protocol 48 & A2S queries.",
        side_effect: "Binds 0.0.0.0:<port> UDP socket for classic Half-Life clients and server browsers.",
        example: "cs-server --port 27015 --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--maxplayers <1..=32>",
        value_type: "u8",
        default_range: "16 (1..=32)",
        description: "Maximum simultaneous player + ZBot slots exposed on the server.",
        side_effect: "Rejects values outside 1..=32; sets max_clients for ServerActivate and A2S_INFO.",
        example: "cs-server --maxplayers 32 --map de_nuke",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--hostname <title>",
        value_type: "String",
        default_range: "cs16-rs server",
        description: "Public server name displayed in A2S_INFO server browsers, scoreboard, and /api/status.",
        side_effect: "Synchronized into the hostname CVar at boot.",
        example: "cs-server --hostname \"[EU] 100Hz Dust2 Only\"",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--bots <0..=32> | -b <0..=32>",
        value_type: "u8",
        default_range: "0 (optional)",
        description: "Initial CCSBot (ZBot) quota spawned automatically across T and CT teams.",
        side_effect: "Sets bot_quota and generates/loads .nav mesh waypoints for 100 Hz AI navigation.",
        example: "cs-server --map de_dust2 --bots 10",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--demo",
        value_type: "bool (flag)",
        default_range: "false",
        description: "Boots with the clean-room synthetic dm_rusthouse asset pack requiring zero Valve/Steam files.",
        side_effect: "Builds dm_rusthouse in memory in < 15 ms; ideal for CI, Docker smoke tests, and instant demos.",
        example: "cs-server --demo --web-port 27016 --bots 6",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--web-port <u16>",
        value_type: "u16",
        default_range: "Disabled (None)",
        description: "TCP port for HTTP static web client hosting, RFC 6455 WebSocket (/ws), and optional Web Admin REST API.",
        side_effect: "Required when using --relay-allow, --web-dir, or --admin.",
        example: "cs-server --web-port 27016 --web-dir ./dist/web --admin",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--web-dir <path>",
        value_type: "PathBuf",
        default_range: "None",
        description: "Static directory served over --web-port (/, /docs/, /playground/, /mods/, /admin.html).",
        side_effect: "Pairs with cargo xtask build-web --release output in dist/web.",
        example: "cs-server --web-port 27016 --web-dir ./dist/web",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--embed-web",
        value_type: "bool (flag)",
        default_range: "false",
        description: "Serves built-in embedded web shell assets directly from the single cs-server binary.",
        side_effect: "Allows zero-dependency single-binary browser hosting without an external --web-dir.",
        example: "cs-server --demo --web-port 27016 --embed-web",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--webtransport-port <u16>",
        value_type: "u16",
        default_range: "Disabled (None)",
        description: "UDP port for HTTP/3 WebTransport unreliable datagrams (zero TCP head-of-line blocking).",
        side_effect: "Generates an ephemeral 14-day ECDSA P-256 cert (exposed via /api/server-info) unless --wt-cert/--wt-key are provided.",
        example: "cs-server --web-port 27016 --webtransport-port 27017",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--wt-cert <pem>",
        value_type: "PathBuf",
        default_range: "None (auto ECDSA P-256)",
        description: "PEM TLS certificate chain for HTTP/3 WebTransport (requires --wt-key and --webtransport-port).",
        side_effect: "Startup errors if supplied without matching --wt-key or --webtransport-port.",
        example: "cs-server --webtransport-port 27017 --wt-cert /etc/ssl/fullchain.pem --wt-key /etc/ssl/privkey.pem",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--wt-key <pem>",
        value_type: "PathBuf",
        default_range: "None (auto ECDSA P-256)",
        description: "PEM TLS private key paired with --wt-cert for HTTP/3 WebTransport.",
        side_effect: "Must be accompanied by --wt-cert and --webtransport-port.",
        example: "cs-server --webtransport-port 27017 --wt-cert cert.pem --wt-key key.pem",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--admin",
        value_type: "bool (flag)",
        default_range: "false",
        description: "Enables the /admin.html Web Admin Panel, REST endpoints (/api/*), ResMon, and sandboxed live mod editor.",
        side_effect: "Requires constant-time Bearer rcon_password authentication on mutating endpoints.",
        example: "cs-server --web-port 27016 --web-dir ./dist/web --admin",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--replay-rounds <usize>",
        value_type: "usize",
        default_range: "20 (0 disables)",
        description: "Number of recent completed rounds retained as downloadable HLDEMO v5 .dem files.",
        side_effect: "Served via /api/replays and /api/replays/<id>.dem with ring-buffer eviction.",
        example: "cs-server --admin --replay-rounds 30",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--mods-dir <path>",
        value_type: "PathBuf",
        default_range: "None",
        description: "Directory scanned for polyglot ABI v2 plugins (.py scripts, .csmod archives, and mod.toml directories).",
        side_effect: "Mounts all discovered plugins on the unified SharedPlatformServices bus.",
        example: "cs-server --mods-dir ./mods --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--plugins-toml <path>",
        value_type: "PathBuf",
        default_range: "None",
        description: "Declarative plugin load-order manifest (configs/plugins.toml) controlling enabled Rust/C++/Go/Python/AMXX mods.",
        side_effect: "Loads plugins in explicit priority order alongside configs/admins.toml and configs/lang/*.toml.",
        example: "cs-server --plugins-toml configs/plugins.toml --admin",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--amxx-dir <path>",
        value_type: "PathBuf",
        default_range: "None",
        description: "Directory containing legacy compiled AMX Mod X (.amxx) binaries mounted directly on the safe Rust Pawn VM.",
        side_effect: "Incompatible with --walk-game; shares RBAC, menus, and RpcBus with native plugins.",
        example: "cs-server --amxx-dir ./addons/amxmodx/plugins --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--import-amxx <path>",
        value_type: "PathBuf",
        default_range: "None",
        description: "One-shot legacy AMX Mod X migrator converting users.ini, plugins.ini, maps.ini, and lang files into configs/*.toml.",
        side_effect: "Writes migrated configuration into --out-dir (default .) and exits cleanly.",
        example: "cs-server --import-amxx /srv/cstrike/addons/amxmodx --out-dir ./migrated",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--out-dir <path>",
        value_type: "PathBuf",
        default_range: ".",
        description: "Destination output directory used by --import-amxx migration.",
        side_effect: "Creates configs/ and configs/lang/ subdirectories automatically.",
        example: "cs-server --import-amxx ./legacy/amxmodx --out-dir ./configs_out",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--master <ip:port>",
        value_type: "SocketAddr (repeatable)",
        default_range: "None",
        description: "Master server endpoint receiving periodic Protocol 48 challenge/heartbeat registrations (may be repeated).",
        side_effect: "Publishes server presence to cs-master or custom community master lists.",
        example: "cs-server --master 127.0.0.1:27010 --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--relay-allow <ip:port>",
        value_type: "SocketAddr (repeatable)",
        default_range: "None (requires --web-port)",
        description: "Explicit allowlisted UDP GoldSrc target reachable through the embedded hardened cs-relay WebSocket bridge.",
        side_effect: "Errors if --web-port is unset; enforces per-IP session caps and Protocol 48 packet validation.",
        example: "cs-server --web-port 27016 --relay-allow 127.0.0.1:27015",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--sys-ticrate <f64> | -sys_ticrate <f64>",
        value_type: "f64",
        default_range: "100.0 Hz",
        description: "Overrides the fixed server simulation tickrate (standard CS 1.6 competitive is 100 Hz).",
        side_effect: "Updates sys_ticrate CVar and main loop frame pacing interval.",
        example: "cs-server --sys-ticrate 100 --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--walk-game",
        value_type: "bool (flag)",
        default_range: "false",
        description: "Runs the minimal cs-sim WalkGame instead of full cs-game Counter-Strike 1.6 rules.",
        side_effect: "Disables weapons, economy, rounds, and --amxx-dir; useful for pure pm_shared movement testing.",
        example: "cs-server --walk-game --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-server",
        flag: "--proto48",
        value_type: "bool (compat flag)",
        default_range: "Always enabled",
        description: "Legacy compatibility no-op flag retained for older launch scripts (Protocol 48 is always active).",
        side_effect: "Accepted silently with zero behavioral change.",
        example: "cs-server --proto48 --map de_dust2",
    },
];

const CS_CLIENT_CLI_FLAGS: &[CliFlagDoc] = &[
    CliFlagDoc {
        binary: "cs-client",
        flag: "--gamedir <path> | -g <path>",
        value_type: "PathBuf",
        default_range: "Auto-discovered Steam Half-Life",
        description: "Explicit Half-Life root directory containing valve/, cstrike/, and cstrike_hd/.",
        side_effect: "Overrides CS16_GAMEDIR and cross-platform Steam / Flatpak / Steam Deck discovery.",
        example: "cs-client --gamedir \"C:/Program Files (x86)/Steam/steamapps/common/Half-Life\"",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--map <name> | -m <name>",
        value_type: "String",
        default_range: "None (Main Menu)",
        description: "Immediately boots a local listen server and spawns into the specified BSP map.",
        side_effect: "Starts in-process cs-local 100 Hz loopback session and loads maps/<name>.bsp.",
        example: "cs-client --map de_dust2",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--console | -console",
        value_type: "bool (flag)",
        default_range: "false",
        description: "Opens the VGUI2 Developer Console (CGameConsoleDialog) automatically on startup.",
        side_effect: "Matches classic Steam Half-Life -console launch option.",
        example: "cs-client -console +developer 1",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--demo",
        value_type: "bool (flag)",
        default_range: "false",
        description: "Launches directly into the clean-room synthetic dm_rusthouse showcase with zero Steam files required.",
        side_effect: "Generates dm_rusthouse BSP/WAD/sprites/sounds in memory in < 15 ms.",
        example: "cs-client --demo --resolution 1280x720",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--headless",
        value_type: "bool (flag)",
        default_range: "false",
        description: "Runs off-screen wgpu rendering without creating a desktop window (for CI, visual-diff, and frame capture).",
        side_effect: "Pairs with --screenshot or --record-dir and exits automatically after capture completes.",
        example: "cs-client --demo --headless --resolution 1280x720 --screenshot out.png",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--exec <cmd...> | -e <cmd...>",
        value_type: "String (repeatable)",
        default_range: "None",
        description: "Queues a console command to run after startup config chain (valve.rc -> config.cfg -> autoexec.cfg).",
        side_effect: "Consumes unquoted tokens until the next -flag or +cmd argument.",
        example: "cs-client --exec connect 127.0.0.1:27015 --exec \"r_fsr 1\"",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "+<command> [args...]",
        value_type: "GoldSrc launch cmd (repeatable)",
        default_range: "None",
        description: "Authentic GoldSrc/Steam +command launch syntax (e.g. +connect ip:port, +map de_dust2, +brightness 1.0).",
        side_effect: "Appended in order to startup_exec after config.cfg and autoexec.cfg.",
        example: "cs-client +connect 127.0.0.1:27015 +developer 1 +cl_showfps 1",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--resolution <WxH> | -res <WxH>",
        value_type: "u32x u32",
        default_range: "1280x720",
        description: "Sets initial window or headless render target dimensions (e.g. 1920x1080, 1280x720, 800x600).",
        side_effect: "Triggers TrackerScheme.res / ClientScheme.res yres tier font selection and gl_widescreen_yfov.",
        example: "cs-client --resolution 1920x1080 --map de_inferno",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "-w <u32> | --width <u32>",
        value_type: "u32",
        default_range: "1280 (> 0)",
        description: "Sets initial viewport width independently (classic Half-Life -w launch option).",
        side_effect: "Pairs with -h / --height for exact legacy Steam launch options.",
        example: "cs-client -w 1024 -h 768",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "-h <u32> | --height <u32>",
        value_type: "u32",
        default_range: "720 (> 0)",
        description: "Sets initial viewport height independently (classic Half-Life -h launch option).",
        side_effect: "Controls VGUI2 font yres resolution tier and console scaling factor max(1.0, H/720).",
        example: "cs-client -w 1024 -h 768",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--screenshot <path>",
        value_type: "PathBuf",
        default_range: "None",
        description: "Captures a PNG screenshot automatically once startup waits complete (great with --headless).",
        side_effect: "Reads back the final composited wgpu swapchain/off-screen frame including VGUI2 and HUD.",
        example: "cs-client --headless --map de_dust2 --wait-seconds 1.5 --screenshot dust2.png",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--ui <mode>",
        value_type: "String",
        default_range: "None (default VGUI2)",
        description: "Overrides initial UI overlay visibility (e.g. --ui none for clean HUD-less visual-diff captures).",
        side_effect: "Used by cargo xtask visual-diff to compare raw 3D scenes against Retail Steam Build 10210.",
        example: "cs-client --headless --map de_dust2 --ui none --screenshot scene.png",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--wait-camera <u32>",
        value_type: "u32",
        default_range: "0",
        description: "Selects a deterministic map camera / spawn viewpoint index before automated capture.",
        side_effect: "Advances spectator/trigger_camera viewpoints in headless capture runs.",
        example: "cs-client --headless --map de_dust2 --wait-camera 2 --screenshot cam2.png",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--wait-seconds <f32>",
        value_type: "f32",
        default_range: "None (>= 0.0)",
        description: "Simulation warm-up time in seconds before capturing --screenshot or starting --record-dir.",
        side_effect: "Allows lighting, entity interpolation, and ZBots to settle before capture.",
        example: "cs-client --headless --demo --wait-seconds 2.0 --screenshot settled.png",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--record-dir <path>",
        value_type: "PathBuf",
        default_range: "None",
        description: "Directory where sequential PNG frames are written during deterministic headless video recording.",
        side_effect: "Creates the directory and writes frame_000001.png..frame_NNNNNN.png.",
        example: "cs-client --demo --headless --record-dir ./frames --record-frames 120 --record-fps 30",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--record-frames <u32>",
        value_type: "u32",
        default_range: "0",
        description: "Total number of frames captured into --record-dir before exiting cleanly.",
        side_effect: "Steps the deterministic clock by 1 / --record-fps per frame.",
        example: "cs-client --demo --headless --record-dir ./frames --record-frames 72 --record-fps 24",
    },
    CliFlagDoc {
        binary: "cs-client",
        flag: "--record-fps <f32>",
        value_type: "f32",
        default_range: "24.0 (clamped 1.0..=120.0)",
        description: "Fixed frame cadence used during --record-dir offline PNG sequence capture.",
        side_effect: "Decouples headless capture rate from wall-clock GPU speed for jitter-free showcase reels.",
        example: "cs-client --demo --headless --record-dir ./frames --record-frames 180 --record-fps 60",
    },
];

/// Renders structured Mintlify/Rustdoc CLI reference cards for both `cs-server` and `cs-client`.
pub(crate) fn render_cli_flags_sections() -> String {
    let render_group = |flags: &[CliFlagDoc], prefix: &str| {
        let mut out = String::with_capacity(flags.len() * 1100);
        for f in flags {
            let primary = f
                .flag
                .split([' ', '|'])
                .next()
                .unwrap_or(f.flag)
                .trim_start_matches(['-', '+']);
            let anchor = format!("cli-{prefix}-{}", slugify(primary));
            let ft = format!(
                "{} {} {} {} {}",
                f.binary, f.flag, f.value_type, f.description, f.side_effect
            )
            .to_ascii_lowercase();
            let code_block = render_single_code(Lang::Bash, "CLI Invocation", f.example);
            let _ = write!(
                out,
                r##"<article class="api-card cli-card" id="{anchor}" data-cli-card data-filter-text="{ft}">
  <div class="card-sig-head">
    <div class="card-sig-main">
      <code class="sig-mono">{bin} {flag}</code>
      <div class="card-badges">
        <span class="pill pill-id">{bin}</span>
        <span class="pill pill-cap">CLI Flag</span>
      </div>
    </div>
    <a class="anchor-link" href="#{anchor}" data-copy-anchor="{anchor}" title="Copy permalink">#</a>
  </div>
  <p class="card-summary">{desc}</p>
  <div class="table-wrap">
    <table class="vgui-table compact param-table">
      <thead><tr><th>Flag</th><th>Type</th><th>Default / Range</th><th>Description</th></tr></thead>
      <tbody>
        <tr><td><code>{flag}</code></td><td><code>{ty}</code></td><td><code>{def}</code></td><td>{desc}</td></tr>
      </tbody>
    </table>
  </div>
  <div class="card-callout"><strong>Runtime Behavior &amp; Side-Effects:</strong> {side}</div>
  {code_block}
</article>"##,
                anchor = anchor,
                ft = html_escape(&ft),
                bin = html_escape(f.binary),
                flag = html_escape(f.flag),
                ty = html_escape(f.value_type),
                def = html_escape(f.default_range),
                desc = html_escape(f.description),
                side = html_escape(f.side_effect),
                code_block = code_block,
            );
        }
        out
    };

    let server_cards = render_group(CS_SERVER_CLI_FLAGS, "server");
    let client_cards = render_group(CS_CLIENT_CLI_FLAGS, "client");

    format!(
        r#"<section class="doc-section" id="cli-server-flags">
  <h2>2a. Dedicated Server CLI Flags (<code>cs-server</code> — {scnt} Flags)</h2>
  <p>Exhaustively verified from <code>crates/cs-server/src/proto48.rs</code>. Click any <code>#</code> permalink to copy a deep link:</p>
  {server_cards}
</section>

<section class="doc-section" id="cli-client-flags">
  <h2>2b. Desktop &amp; Headless Client CLI Flags (<code>cs-client</code> — {ccnt} Flags)</h2>
  <p>Exhaustively verified from <code>crates/cs-client/src/main.rs</code> (supports both modern <code>--flag</code> and classic GoldSrc <code>-w</code>/<code>-h</code>/<code>+cmd</code> launch options):</p>
  {client_cards}
</section>"#,
        scnt = CS_SERVER_CLI_FLAGS.len(),
        ccnt = CS_CLIENT_CLI_FLAGS.len(),
    )
}

// ===========================================================================
// 3. Search Index Entries for v1.0.0 Pages, CustomWeaponSpec & CLI Flags
// ===========================================================================

pub(crate) fn collect_v1_search_entries(out: &mut Vec<SearchEntry>) {
    let guides = [
        (
            "1-to-1 Retail Steam Build 10210 Parity Architecture",
            "./parity-architecture.html#crate-topology",
            "27-crate #![forbid(unsafe_code)] workspace topology, Protocol 48 wire/delta, pm_shared, StudioModel Bip01, skrifa, SND_Spatialize, CCSBot.",
            "parity architecture 27 crates forbid unsafe protocol 48 delta pm_shared bip01 skrifa snd_spatialize ccsbot zbot",
        ),
        (
            "Protocol 48 Wire (72 Opcodes) & Delta Codec",
            "./parity-architecture.html#proto48-wire",
            "72 svc_*/clc_* opcodes, 78 CS 1.6 UserMsgs, and delta.lst bit-packed snapshots.",
            "protocol 48 wire svc clc usermsg delta.lst entity_state_t clientdata_t usercmd_t",
        ),
        (
            "pm_shared 100 Hz Prediction, BobState & Unlag",
            "./parity-architecture.html#pm-shared",
            "Deterministic air-accel, surf, bunnyhop, StairSmooth, cl_lw viewmodel retrigger, ClCorpse, lag compensation.",
            "pm_shared prediction unlag bobstate stairsmooth cl_lw cl_corpsestay clcorpse",
        ),
        (
            "StudioModel Bip01 Gait/Pelvis Split & EV_WeaponAnimation",
            "./parity-architecture.html#studiomodel-bip01",
            "Lower/upper torso animation split at Bip01 Spine, 9-way blending, bone controllers, EV_WeaponAnimation muzzleflash.",
            "studiomodel mdl bip01 spine pelvis gait ev_weaponanimation muzzleflash bone controller",
        ),
        (
            "skrifa TrueType Bytecode Hinting & SND_Spatialize Audio",
            "./parity-architecture.html#skrifa-audio",
            "Pixel-sharp TrueType bytecode hinting with Marlett glyphs, TrackerScheme yres tiers, and 1000-unit linear stereo SND_Spatialize.",
            "skrifa truetype hinting marlett trackerscheme clientscheme snd_spatialize audio dsp vox",
        ),
        (
            "CCSBot 100 Hz AI (Ladders, Doors, Smoke/Flash LoS, Hostages)",
            "./parity-architecture.html#ccsbot-ai",
            "100 Hz ZBot navigation mesh, 3D ladders, breakables/doors, flashbang blind & smoke LoS occlusion, hostage escort & radio orders.",
            "ccsbot zbot ai nav mesh ladder door breakable smoke flash hostage radio",
        ),
        (
            "Developer Console (CGameConsoleDialog), Keybinds (QWERTY/ЙЦУКЕН) & Config Chain",
            "./console-binds.html#console-dialog",
            "m_pCompletionList autocomplete, Tab cycling, valve.rc -> config.cfg -> autoexec.cfg -> userconfig.cfg, autobuy/rebuy, wait aliases, physical scancodes.",
            "console cgameconsoledialog autocomplete m_pcompletionlist tab qwerty йцукен binds valve.rc config.cfg autoexec.cfg userconfig.cfg autobuy rebuy wait alias",
        ),
        (
            "Startup Config Chain (valve.rc -> config.cfg -> autoexec.cfg -> userconfig.cfg)",
            "./console-binds.html#config-chain",
            "Recursive exec order with depth-16 cycle guard, ARCHIVE writecfg persistence, autobuy.txt & rebuy.txt weapon scripts.",
            "valve.rc config.cfg autoexec.cfg userconfig.cfg exec writecfg autobuy.txt rebuy.txt cl_setautobuy cl_setrebuy",
        ),
        (
            "Physical Scancode Keybinds (English QWERTY & Russian ЙЦУКЕН)",
            "./console-binds.html#keybinds-table",
            "Layout-independent PhysicalKey::Code mapping so WASD, tilde/Ё, buy/И, drop/П work seamlessly on QWERTY and ЙЦУКЕН.",
            "keybinds scancode physicalkey qwerty йцукен russian cyrillic wasd bind unbind",
        ),
        (
            "Optional Modern Graphics: FSR 1.0 (EASU + RCAS) & r_rtx GPU BVH Ray Tracing",
            "./modern-graphics.html#vanilla-guarantee",
            "Off-by-default vanilla guarantee (r_fsr 0, r_rtx 0), EASU+RCAS keeping 1.0x native HUD/VGUI2, GPU SAH BVH ray-traced shadows, R_TURBSIN reflections & 1-bounce GI/AO.",
            "modern graphics fsr 1.0 easu rcas r_fsr r_rtx ray tracing bvh sah shadows reflections gi ao r_turbsin wgsl",
        ),
        (
            "FSR 1.0 EASU 12-Tap + RCAS Pipeline (1.0x Native HUD/VGUI2)",
            "./modern-graphics.html#fsr-pipeline",
            "Spatial upsampling of 3D scene color with native-resolution VGUI2 and skrifa text compositing.",
            "fsr easu rcas r_fsr r_fsr_quality r_fsr_sharpness r_fsr_scale upscaling",
        ),
        (
            "r_rtx GPU SAH BVH Ray Tracing (Shadows, R_TURBSIN Water, 1-Bounce GI/AO)",
            "./modern-graphics.html#rtx-bvh",
            "Vendor-neutral WGSL SAH BVH storage buffers for Vulkan/DX12/Metal/WebGPU ray-traced shadows, glossy water reflections, and 1-bounce GI.",
            "r_rtx r_rtx_shadows r_rtx_reflections r_rtx_gi r_rtx_ao r_rtx_bounces r_rtx_spp r_rtx_denoise bvh sah water",
        ),
        (
            "Browser PWA (cs-web), Instant Demo (dm_rusthouse), WebRTC P2P & HTTP/3 WebTransport",
            "./web-pwa.html#zero-upload-vfs",
            "IndexedDB zero-upload Steam folder mounting, < 15 ms dm_rusthouse pack, ECDSA P-256 WebTransport serverCertificateHashes, cs-relay & GitHub Pages hosting.",
            "web pwa cs-web indexeddb showdirectorypicker dm_rusthouse webrtc p2p webtransport http3 servercertificatehashes cs-relay github pages docker",
        ),
        (
            "HTTP/3 WebTransport (--webtransport-port) & ECDSA P-256 serverCertificateHashes",
            "./web-pwa.html#webtransport-http3",
            "4010-byte unreliable QUIC datagrams with automatic /api/server-info hash discovery and transparent wss:// fallback.",
            "webtransport http3 quic ecdsa p-256 servercertificatehashes wt-cert wt-key server-info",
        ),
        (
            "WebRTC P2P Browser Hosting & cs-relay Signaling",
            "./web-pwa.html#webrtc-p2p",
            "Host browser matches with ?p2p=<room> invite links or bridge to native UDP servers via allowlisted cs-relay.",
            "webrtc p2p webrtchosthub cs-relay relay-allow signaling room invite",
        ),
    ];

    for (title, url, summary, keywords) in guides {
        out.push(SearchEntry {
            title: title.to_string(),
            category: "guide",
            url: url.to_string(),
            summary: summary.to_string(),
            keywords: keywords.to_string(),
        });
    }

    for f in CUSTOM_WEAPON_FIELDS {
        out.push(SearchEntry {
            title: format!("CustomWeaponSpec.{}", f.name),
            category: "api",
            url: format!("./api.html#cw-field-{}", slugify(f.name)),
            summary: format!(
                "[{} · default: {}] {}",
                f.ty, f.default_range, f.description
            ),
            keywords: format!(
                "CustomWeapon CustomWeaponDef CustomWeaponSpec CustomWeaponBuilder {} {}",
                f.name, f.ty
            ),
        });
    }

    for f in CS_SERVER_CLI_FLAGS.iter().chain(CS_CLIENT_CLI_FLAGS.iter()) {
        let prefix = if f.binary == "cs-server" {
            "server"
        } else {
            "client"
        };
        let primary = f
            .flag
            .split([' ', '|'])
            .next()
            .unwrap_or(f.flag)
            .trim_start_matches(['-', '+']);
        out.push(SearchEntry {
            title: format!("{} {}", f.binary, f.flag),
            category: "cli",
            url: format!("./cvars-deployment.html#cli-{prefix}-{}", slugify(primary)),
            summary: format!("[default: {}] {}", f.default_range, f.description),
            keywords: format!("{} {} cli flag {}", f.binary, f.flag, f.value_type),
        });
    }
}

// ===========================================================================
// 4. Page 7: `parity-architecture.html`
// ===========================================================================

pub(crate) fn render_parity_architecture_page() -> String {
    let toc = [
        ("crate-topology", "27-Crate Zero-Unsafe Topology"),
        ("proto48-wire", "Protocol 48 Wire & Delta Codec"),
        ("pm-shared", "pm_shared 100 Hz Prediction"),
        ("studiomodel-bip01", "StudioModel Bip01 & Events"),
        ("skrifa-audio", "skrifa Fonts & SND_Spatialize"),
        ("ccsbot-ai", "CCSBot 100 Hz AI"),
    ];

    let crates_table = [
        (
            "cs-vfs",
            "Assets & IO",
            "Layered GoldSrc VFS (cstrike_hd -> cstrike -> valve -> platform -> mods) + in-memory web mounts.",
        ),
        (
            "cs-cvar",
            "Config & Console",
            "740+ CVars, command parser, alias/wait queue, tab-completion engine, ARCHIVE writecfg.",
        ),
        (
            "cs-assets",
            "Binary Codecs",
            "BSP30, WAD3, MDL v10 StudioModel, SPR v2, NAV v5, skrifa TrueType bytecode hinting, VGUI2 .res, dm_rusthouse.",
        ),
        (
            "cs-proto48",
            "Wire Protocol",
            "72 svc_*/clc_* opcodes, 78 CS 1.6 UserMsgs, delta.lst bit-packed codecs, HLDEMO v5, A2S queries.",
        ),
        (
            "cs-platform",
            "Portability",
            "Clock & storage traits decoupling native OS threads from wasm32 browser runtimes.",
        ),
        (
            "cs-transport",
            "Networking",
            "UDP, RFC 6455 WebSocket, HTTP/3 WebTransport datagrams, MultiTransport multiplexer.",
        ),
        (
            "cs-relay",
            "P2P & Bridge",
            "Hardened WebSocket-to-UDP Protocol 48 relay with explicit TargetAllowlist & token-bucket limits.",
        ),
        (
            "cs-pm",
            "Movement",
            "Exact pm_shared 100 Hz player movement: ground/air accel, surf, ladders, water, ducking, stamina.",
        ),
        (
            "cs-engine",
            "Server Engine",
            "100 Hz tick loop, BSP/entity collision, unlag history, GameDll/EngineApi traits, precache & signon.",
        ),
        (
            "cs-game",
            "CS 1.6 Rules",
            "Full Counter-Strike 1.6 rules: 30 weapons, recoil/spread, buyzones, C4, hostages, economy, grenades, breakables.",
        ),
        (
            "cs-bot",
            "ZBot AI",
            "100 Hz CCSBot AI: .nav mesh pathing, 3D ladders, doors, smoke/flash LoS, hostage escort, radio orders.",
        ),
        (
            "cs-sim",
            "Minimal Sim",
            "Lightweight WalkGame movement test harness for isolated pm_shared verification.",
        ),
        (
            "cs-clientcore",
            "Client Core",
            "Snapshot interpolation, 100 Hz client prediction, weapon event prediction, HUD/net_graph state, demos.",
        ),
        (
            "cs-local",
            "Loopback",
            "Zero-socket in-process listen server bridging cs-client / cs-web directly to cs-engine + cs-game.",
        ),
        (
            "cs-client",
            "Desktop Client",
            "wgpu 30 renderer (BSP/MDL/SPR/decals/FX + optional FSR/RTX), Steam-2003 VGUI2, SND_Spatialize audio.",
        ),
        (
            "cs-server",
            "Dedicated Server",
            "Single-binary 100 Hz server + HTTP/WS/WebTransport host + /admin.html REST API + round .dem recorder.",
        ),
        (
            "cs-web",
            "Browser PWA",
            "wasm32-unknown-unknown WebGPU/WebGL2 browser client with IndexedDB VFS, WebTransport & WebRTC P2P.",
        ),
        (
            "cs-master",
            "Master & Lobby",
            "Protocol 48 master server registry and WebRTC P2P room signaling coordinator.",
        ),
        (
            "cs-hltv",
            "Spectator Proxy",
            "HLTV Protocol 48 broadcast proxy for high-fanout match spectating and recording.",
        ),
        (
            "cs-probe",
            "Wire Capture",
            "Automated Protocol 48 probe & golden .cs48cap traffic recorder against retail servers.",
        ),
        (
            "cs-mod-api",
            "Modding ABI v2",
            "Shared HookId (52), Permission (17), AdminFlags (a..z), CustomWeaponSpec, VfxOp, .csmod zip archive.",
        ),
        (
            "cs-mod-host",
            "Unified Mod Host",
            "wasmi deterministic WASM host, SharedPlatformServices, AMXX importer, ModFaultDump black-box recorder.",
        ),
        (
            "cs-mod-py",
            "Python 3 Runtime",
            "Pure-Rust fuel-metered Python 3 interpreter (< 5 ms hot-reload, runs natively and inside cs-web WASM!).",
        ),
        (
            "cs-mod-macros",
            "SDK Proc Macros",
            "Zero-dependency #[cs_mod_init], #[cs_mod_hook], #[cs_mod_chat], #[cs_mod_cmd], #[cs_mod_hud] macros.",
        ),
        (
            "cs-mod-sdk",
            "Rust Mod SDK",
            "Safe HostBridge trait, Player/PaginatedMenu/CustomWeaponBuilder/HudCanvas, and MockHostBridge tests.",
        ),
        (
            "cs-amxx",
            "AMXX Pawn VM",
            "Pure-Rust Pawn 3.2 bytecode VM executing legacy .amxx binaries safely across Ham/ReAPI/FM/CSX natives.",
        ),
        (
            "xtask",
            "Build & QA CLI",
            "Parity scoring, visual-diff, benchmarks, build-web/build-docs portal generator, mod CLI, crash replay.",
        ),
    ];

    let mut crate_rows = String::with_capacity(crates_table.len() * 180);
    for (name, layer, desc) in crates_table {
        let _ = write!(
            crate_rows,
            "<tr><td><code>{name}</code></td><td><span class=\"pill\">{layer}</span></td><td>{desc}</td></tr>",
            desc = html_escape(desc),
        );
    }

    let workspace_lint_toml = render_single_code(
        Lang::Toml,
        "Cargo.toml — Workspace Zero-Unsafe Enforcement",
        r#"[workspace]
members = [ # 27 crates (26 runtime crates + xtask)
    "crates/cs-vfs", "crates/cs-cvar", "crates/cs-assets", "crates/cs-proto48",
    "crates/cs-pm", "crates/cs-engine", "crates/cs-game", "crates/cs-bot",
    "crates/cs-client", "crates/cs-server", "crates/cs-web", "crates/cs-amxx",
    "xtask",
]
edition = "2024"

[workspace.lints.rust]
unsafe_code = "forbid" # Compile-time guarantee across all 27 crates!"#,
    );

    let proto48_rust = render_single_code(
        Lang::Rust,
        "crates/cs-proto48 — Bit-Packed Delta & Wire Codec",
        r#"// Exact Protocol 48 snapshot encoding (72 svc_*/clc_* opcodes + 78 CS 1.6 UserMsgs)
let mut writer = MsgWriter::new();
writer.write_u8(svc::PACKETENTITIES);
delta_registry.encode_delta(
    "entity_state_t",
    &baseline_state,
    &current_state,
    &mut writer,
);
// Verified bit-for-bit against Retail Steam Build 10210 golden .cs48cap captures!"#,
    );

    let pm_shared_rust = render_single_code(
        Lang::Rust,
        "crates/cs-pm & cs-clientcore — 100 Hz Prediction & View Smoothing",
        r#"// Identical pm_shared step runs on server (cs-engine) and client (cs-clientcore::predict)
let out = cs_pm::pm_move(&mut player_move, &world_hull_trace);
// Authentic GoldSrc camera & weapon feel:
// - BobState (cl_bob, cl_bobcycle, cl_bobup) + StairSmooth vertical step interpolation
// - cl_lw 1 local weapon event retrigger + muzzleflash + ClCorpse (cl_corpsestay 600)
// - Server-side unlag (sv_unlag 1) rewinds player hitboxes up to sv_maxunlag (0.5s)"#,
    );

    let bip01_rust = render_single_code(
        Lang::Rust,
        "crates/cs-client/src/render/mdl_renderer.rs — Bip01 Gait/Pelvis Split",
        r#"// StudioModel v10 skeletal pose evaluation split at "Bip01 Spine":
// 1. Lower body (pelvis & legs) samples gaitsequence (run/walk/crouch/jump) with cl_time
// 2. Upper body (spine, torso, arms, head) samples primary weapon sequence (aim/fire/reload)
// 3. 1D/2D/9-way blend controllers + bone controllers compose final 3x4 bone matrices
let spine_idx = model.bones.iter().position(|b| b.name.eq_ignore_ascii_case("Bip01 Spine"));
// EV_WeaponAnimation events advance viewmodel sequence & trigger muzzleflash attachment 0"#,
    );

    let skrifa_audio_rust = render_single_code(
        Lang::Rust,
        "skrifa TrueType Hinting & GoldSrc SND_Spatialize",
        r#"// 1. Crisp retail VGUI2 typography via skrifa bytecode hinting (zero blurry bilinear scaling):
//    Resolves TrackerScheme.res / ClientScheme.res yres tiers + resource/marlett.ttf symbols.
let hinting = HintingInstance::new(&outlines, Size::new(tall_px), LocationRef::default(), HintingOptions::default());

// 2. Exact Xash3D / GoldSrc SND_Spatialize (1000-unit nominal clip distance):
//    dist_mult = attenuation / SOUND_NOMINAL_CLIP_DIST (1000.0)
//    scale = (1.0 - dist * dist_mult) with stereo right-vector dot product pan
let (left_gain, right_gain) = snd_spatialize(&listener, ent_index, origin, volume, attenuation);"#,
    );

    let bot_cfg = render_single_code(
        Lang::Cfg,
        "CCSBot 100 Hz AI Console Tuning",
        r#"// Spawn 5v5 competitive ZBots on any BSP (auto-loads .nav or generates live nav mesh)
bot_quota 10
bot_difficulty 2         // 0=Easy, 1=Normal, 2=Hard, 3=Expert
bot_chatter normal       // Tactical radio callouts & bomb/hostage status
bot_allow_grenades 1     // Respects smoke LoS occlusion & flashbang blind timers
bot_defer_to_human 0     // Escorts hostages, opens doors, climbs 3D ladders, plants/defuses C4"#,
    );

    let parity_cli = render_single_code(
        Lang::Bash,
        "Verify 1-to-1 Parity Score & Visual Diffs",
        r#"# Score wire, usermsg, delta, cvars, entities, weapons, physics, and UI registries:
cargo xtask parity
# Compare headless wgpu render frames directly against Retail Steam Build 10210:
cargo xtask visual-diff --map de_dust2 --resolution 1280x720 --ui none"#,
    );

    let body = format!(
        r#"<section class="page-head">
  <div class="hero-kicker">RETAIL STEAM BUILD 10210 &middot; 27 CRATES &middot; 100% <code>#![forbid(unsafe_code)]</code></div>
  <h1>1-to-1 Retail Steam Build 10210 Parity Architecture</h1>
  <p class="hero-lead">How <code>cs16-rs</code> achieves wire-level, physics-level, visual, and behavioral parity with Counter-Strike 1.6 (Protocol 48, Steam Build 10210) across desktop, dedicated servers, and browser WebAssembly — with zero <code>unsafe</code> code anywhere in the workspace.</p>
  <div class="stat-strip">
    <div class="stat-tile"><span class="stat-num">27</span><span class="stat-label">Workspace Crates</span></div>
    <div class="stat-tile"><span class="stat-num">0</span><span class="stat-label">Unsafe Blocks</span></div>
    <div class="stat-tile"><span class="stat-num">72 / 78</span><span class="stat-label">Wire / UserMsg Codecs</span></div>
    <div class="stat-tile"><span class="stat-num">100 Hz</span><span class="stat-label">Tick, PM &amp; ZBot AI</span></div>
  </div>
</section>

<section class="doc-section" id="crate-topology">
  <h2>1. 27-Crate Zero-Unsafe Workspace Topology</h2>
  <p>Every crate in <code>Cargo.toml</code> inherits <code>unsafe_code = "forbid"</code>. Engine, simulation, codecs, and client core compile identically for native x86_64/ARM64 and <code>wasm32-unknown-unknown</code>:</p>
  {workspace_lint_toml}
  <div class="table-wrap">
    <table class="vgui-table compact">
      <thead><tr><th>Crate</th><th>Subsystem</th><th>Responsibility</th></tr></thead>
      <tbody>{crate_rows}</tbody>
    </table>
  </div>
</section>

<section class="doc-section" id="proto48-wire">
  <h2>2. Protocol 48 Wire &amp; <code>delta.lst</code> Bit-Packed Codec</h2>
  <p><code>cs-proto48</code> implements all <strong>72</strong> GoldSrc opcodes (<code>svc_*</code> / <code>clc_*</code>), all <strong>78</strong> Counter-Strike 1.6 <code>UserMsg</code> schemas, and full <code>delta.lst</code> field-level bit-packing (<code>entity_state_t</code>, <code>clientdata_t</code>, <code>usercmd_t</code>, <code>weapon_data_t</code>, <code>event_t</code>). Authentic retail Windows/Linux CS 1.6 clients can connect directly to <code>cs-server</code>, and <code>cs-client</code> connects directly to retail HLDS/ReHLDS servers.</p>
  {proto48_rust}
</section>

<section class="doc-section" id="pm-shared">
  <h2>3. <code>pm_shared</code> 100 Hz Prediction, View Bob &amp; Lag Compensation</h2>
  <p>Movement physics live in one shared pure-Rust crate (<code>cs-pm</code>) linked into both <code>cs-engine</code> and <code>cs-clientcore::predict</code>. Air acceleration (<code>sv_airaccelerate</code>), slope surfing, duck-tapping, ladder climbing, water buoyancy, stamina jump slowdown, <code>BobState</code> / <code>StairSmooth</code>, <code>cl_lw</code> client-side weapon event prediction, and <code>ClCorpse</code> persistence (<code>cl_corpsestay</code>) match retail timing tick-for-tick.</p>
  {pm_shared_rust}
</section>

<section class="doc-section" id="studiomodel-bip01">
  <h2>4. StudioModel v10 <code>Bip01</code> Gait/Pelvis Split &amp; <code>EV_WeaponAnimation</code></h2>
  <p><code>cs-assets::mdl</code> and <code>cs-client::render::mdl_renderer</code> evaluate full MDL v10 skeletons with the authentic CS 1.6 <code>"Bip01 Spine"</code> split: legs and pelvis interpolate <code>gaitsequence</code> smoothly via <code>cl_time</code> while the upper torso blends aim pitch, weapon hold, reload, and recoil animations. First-person viewmodels honor <code>EV_WeaponAnimation</code> events and render attachment-anchored muzzleflash sprites.</p>
  {bip01_rust}
</section>

<section class="doc-section" id="skrifa-audio">
  <h2>5. <code>skrifa</code> TrueType Bytecode Hinting &amp; <code>SND_Spatialize</code> Audio</h2>
  <p>Classic VGUI2 dialogs (<code>TrackerScheme.res</code>, <code>ClientScheme.res</code>) look muddy when rasterized with unhinted SDF fonts. <code>cs-assets::vgui_font</code> uses <code>skrifa</code> TrueType bytecode hinting + <code>marlett.ttf</code> window glyphs per <code>yres</code> resolution tier for razor-sharp 2003 Steam pixels. Audio mixing in <code>cs-client::audio::mixer</code> replicates GoldSrc's <code>SND_Spatialize</code> 1000-unit linear attenuation, stereo ear panning, VOX sentences, and room DSP presets.</p>
  {skrifa_audio_rust}
</section>

<section class="doc-section" id="ccsbot-ai">
  <h2>6. <code>CCSBot</code> 100 Hz Tactical AI</h2>
  <p><code>cs-bot</code> executes full 100 Hz decision loops on retail <code>.nav</code> meshes (or auto-generated nav meshes when a map lacks one): 3D ladder traversal, door &amp; breakable interaction, smoke-cloud and flashbang-blind LoS occlusion, bomb planting/defusing rotations, hostage escorting, buy-menu economy profiles, and team radio command obedience.</p>
  {bot_cfg}
  {parity_cli}
</section>"#
    );

    render_docs_shell(
        "parity-architecture",
        "1-to-1 Retail Steam Build 10210 Parity Architecture",
        "Deep technical architecture of cs16-rs: 27 zero-unsafe crates, Protocol 48 wire & delta codec, pm_shared 100 Hz prediction, StudioModel Bip01 split, skrifa hinting, SND_Spatialize, and CCSBot AI.",
        &toc,
        &body,
        &[],
    )
}

// ===========================================================================
// 5. Page 8: `console-binds.html`
// ===========================================================================

pub(crate) fn render_console_binds_page() -> String {
    let toc = [
        ("console-dialog", "CGameConsoleDialog & Autocomplete"),
        ("config-chain", "Startup Config Chain"),
        ("autobuy-rebuy", "autobuy.txt & rebuy.txt"),
        ("wait-aliases", "wait & alias Scripting"),
        ("keybinds-table", "QWERTY / ЙЦУКЕН Keybind Table"),
    ];

    let console_cfg = render_single_code(
        Lang::Cfg,
        "Developer Console & Notify Overlay Settings",
        r#"// Enable top-left developer notify feed (0=off, 1=notify lines, 2=verbose trace)
developer 1
con_color "255 180 30"   // Classic CS 1.6 amber console text
toggleconsole            // Bound to physical Backquote (` on QWERTY, Ё on ЙЦУКЕН)
// Type any prefix (e.g. `cl_bob` or `r_fsr`) and press Tab / Shift+Tab to cycle m_pCompletionList"#,
    );

    let config_chain_cfg = render_single_code(
        Lang::Cfg,
        "Startup Execution Order: valve.rc -> config.cfg -> autoexec.cfg -> userconfig.cfg",
        r#"// 1. valve.rc       (VFS base defaults & stock startup hooks)
// 2. config.cfg     (User archived CVars & binds written by `writecfg`)
// 3. autoexec.cfg   (Custom competitive binds, netcode & aliases)
// 4. userconfig.cfg (Per-player overrides executed last)

// Example competitive autoexec.cfg:
rate 100000
cl_cmdrate 101
cl_updaterate 101
ex_interp 0.01
cl_corpsestay 600
gl_widescreen_yfov 1
m_rawinput 1
exec training.cfg // Recursive exec protected against cycles up to depth 16"#,
    );

    let autobuy_cfg = render_single_code(
        Lang::Cfg,
        "cstrike/autobuy.txt & cstrike/rebuy.txt Priority Scripts",
        r#"// cstrike/autobuy.txt — parsed into `cl_setautobuy` on join (F1 default bind)
// First affordable primary weapon in order is purchased, followed by armor & gear:
m4a1
ak47
famas
galil
mp5
vesthelm
vest
defuser
hegren
flash
sgren

// cstrike/rebuy.txt — parsed into `cl_setrebuy` on join (F2 default bind)
PrimaryWeapon
PrimaryAmmo
SecondaryWeapon
SecondaryAmmo
Defuser
Armor
HEGrenade
Flashbang
SmokeGrenade"#,
    );

    let aliases_cfg = render_single_code(
        Lang::Cfg,
        "GoldSrc alias, +/- Hold Pairs & Multi-Frame wait Queue",
        r#"// Quick AWP shot -> knife -> AWP switch using multi-frame `wait`:
alias +qshot "+attack; wait; slot3"
alias -qshot "-attack; wait; lastinv"
bind "mouse4" "+qshot"

// One-key jump-throw grenade script:
alias +jumpthrow "+jump; -attack"
alias -jumpthrow "-jump"
bind "v" "+jumpthrow"

// Toggle net_graph telemetry overlay cleanly:
alias ng_toggle ng_on
alias ng_on  "net_graph 3; alias ng_toggle ng_off"
alias ng_off "net_graph 0; alias ng_toggle ng_on"
bind "f8" "ng_toggle""#,
    );

    let keybinds = [
        (
            "KeyCode::Backquote",
            "`",
            "` / ~",
            "Ё",
            "toggleconsole",
            "Open / close CGameConsoleDialog (always layout-independent)",
        ),
        ("KeyCode::KeyW", "w", "W", "Ц", "+forward", "Move forward"),
        ("KeyCode::KeyS", "s", "S", "Ы", "+back", "Move backward"),
        ("KeyCode::KeyA", "a", "A", "Ф", "+moveleft", "Strafe left"),
        ("KeyCode::KeyD", "d", "D", "В", "+moveright", "Strafe right"),
        (
            "KeyCode::Space",
            "space",
            "Space",
            "Пробел",
            "+jump",
            "Jump",
        ),
        (
            "KeyCode::ControlLeft",
            "ctrl",
            "Left Ctrl",
            "Left Ctrl",
            "+duck",
            "Crouch / duck",
        ),
        (
            "KeyCode::ShiftLeft",
            "shift",
            "Left Shift",
            "Left Shift",
            "+speed",
            "Silent walk",
        ),
        (
            "KeyCode::KeyR",
            "r",
            "R",
            "К",
            "+reload",
            "Reload active weapon",
        ),
        (
            "KeyCode::KeyE",
            "e",
            "E",
            "У",
            "+use",
            "Defuse C4 / escort hostage / open door",
        ),
        (
            "KeyCode::KeyG",
            "g",
            "G",
            "П",
            "drop",
            "Drop active primary/secondary weapon or C4",
        ),
        (
            "KeyCode::KeyB",
            "b",
            "B",
            "И",
            "buy",
            "Open VGUI2 / Old-Style CS 1.6 Buy Menu",
        ),
        (
            "KeyCode::KeyO",
            "o",
            "O",
            "Щ",
            "buyequip",
            "Open Equipment Buy Menu",
        ),
        (
            "KeyCode::KeyQ",
            "q",
            "Q",
            "Й",
            "lastinv",
            "Switch to previously held weapon",
        ),
        (
            "KeyCode::KeyF",
            "f",
            "F",
            "А",
            "impulse 100",
            "Toggle flashlight",
        ),
        (
            "KeyCode::KeyT",
            "t",
            "T",
            "Е",
            "impulse 201",
            "Spray logo decal",
        ),
        (
            "KeyCode::KeyY",
            "y",
            "Y",
            "Н",
            "messagemode",
            "Open All Chat input",
        ),
        (
            "KeyCode::KeyU",
            "u",
            "U",
            "Г",
            "messagemode2",
            "Open Team Chat input",
        ),
        (
            "KeyCode::KeyK",
            "k",
            "K",
            "Л",
            "+voicerecord",
            "Push-to-talk microphone voice",
        ),
        (
            "KeyCode::KeyM",
            "m",
            "M",
            "Ь",
            "chooseteam",
            "Open Team Selection dialog",
        ),
        (
            "KeyCode::KeyZ / X / C",
            "z / x / c",
            "Z / X / C",
            "Я / Ч / С",
            "radio1 / radio2 / radio3",
            "Tactical CS 1.6 radio command menus",
        ),
        (
            "KeyCode::Tab",
            "tab",
            "Tab",
            "Tab",
            "+showscores",
            "Hold to display multiplayer scoreboard",
        ),
        (
            "KeyCode::Digit0..9",
            "0..9",
            "0..9",
            "0..9",
            "slot10 / slot1..9",
            "Weapon bucket selection & GoldSrc menuselect",
        ),
        (
            "KeyCode::Comma / Period",
            ", / .",
            ", / .",
            "Б / Ю",
            "buyammo1 / buyammo2",
            "Buy primary / secondary magazine ammo",
        ),
        (
            "KeyCode::F1 / F2",
            "f1 / f2",
            "F1 / F2",
            "F1 / F2",
            "autobuy / rebuy",
            "Execute autobuy.txt / rebuy.txt loadout scripts",
        ),
        (
            "KeyCode::Escape",
            "escape",
            "Esc",
            "Esc",
            "cancelselect",
            "Dismiss console popup -> close modal -> pause menu",
        ),
    ];

    let mut bind_rows = String::with_capacity(keybinds.len() * 200);
    for (scancode, gs_key, qwerty, cyrillic, def_cmd, desc) in keybinds {
        let _ = write!(
            bind_rows,
            "<tr><td><code>{scancode}</code></td><td><code>{gs_key}</code></td><td>{qwerty}</td><td>{cyrillic}</td><td><code>{def_cmd}</code></td><td>{desc}</td></tr>",
            scancode = html_escape(scancode),
            gs_key = html_escape(gs_key),
            qwerty = html_escape(qwerty),
            cyrillic = html_escape(cyrillic),
            def_cmd = html_escape(def_cmd),
            desc = html_escape(desc),
        );
    }

    let body = format!(
        r#"<section class="page-head">
  <div class="hero-kicker">AUTHENTIC VGUI2 CONSOLE &middot; PHYSICAL SCANCODES &middot; CONFIG CHAIN</div>
  <h1>Developer Console (<code>CGameConsoleDialog</code>), Keybinds &amp; Config Chain</h1>
  <p class="hero-lead">Complete reference for the Steam-2003 <code>CGameConsoleDialog</code> autocomplete dropdown, startup <code>.cfg</code> execution order, <code>autobuy.txt</code> / <code>rebuy.txt</code> scripts, <code>wait</code> aliases, and layout-independent <strong>QWERTY / ЙЦУКЕН</strong> physical keybinds.</p>
</section>

<section class="doc-section" id="console-dialog">
  <h2>1. <code>CGameConsoleDialog</code>, <code>m_pCompletionList</code> &amp; <code>Tab</code> Cycling</h2>
  <p><code>crates/cs-client/src/ui/console.rs</code> reproduces Retail Steam Build 10210 console geometry <code>(40, 40, 560, 400) * max(1.0, H / 720.0)</code>, draggable titlebar with Marlett <code>[X]</code> close glyph, and live prefix autocomplete:</p>
  <ul class="vgui-list">
    <li><strong><code>m_pCompletionList</code> Popup:</strong> Displays up to <strong>10</strong> matching CVars, commands, aliases, or map names live as you type (including current values for CVars).</li>
    <li><strong><code>Tab</code> / <code>Shift+Tab</code> Cycling:</strong> Preserves your original query prefix (<code>tab_prefix</code>) while stepping cleanly forward/backward through suggestions and keeping the caret at end-of-line.</li>
    <li><strong>Two-Stage <code>Esc</code> Behavior:</strong> First <code>Esc</code> press dismisses the open completion dropdown without losing your typed command; second <code>Esc</code> closes the console.</li>
    <li><strong><code>developer 1..2</code> Notify Feed:</strong> Echoes console diagnostics cleanly in the top-left HUD overlay during gameplay.</li>
  </ul>
  {console_cfg}
</section>

<section class="doc-section" id="config-chain">
  <h2>2. Startup Config Chain (<code>valve.rc</code> &rarr; <code>userconfig.cfg</code>)</h2>
  <p>On startup, <code>exec_startup_config_chain</code> executes scripts in authentic GoldSrc precedence across both the layered VFS and your user config directory (with cycle detection and recursion depth limit <code>16</code>):</p>
  <div class="callout-grid">
    <div class="callout"><strong>1. <code>valve.rc</code></strong> — Engine baseline binds, default HUD/audio settings, and stock <code>exec</code> hooks.</div>
    <div class="callout"><strong>2. <code>config.cfg</code></strong> — Persisted <code>ARCHIVE</code> CVars &amp; keybinds updated via <code>writecfg</code>.</div>
    <div class="callout"><strong>3. <code>autoexec.cfg</code></strong> — Competitive rates, crosshairs, graphics presets, and custom scripts.</div>
    <div class="callout"><strong>4. <code>userconfig.cfg</code></strong> — Final per-user overrides applied last so server downloads never clobber them.</div>
  </div>
  {config_chain_cfg}
</section>

<section class="doc-section" id="autobuy-rebuy">
  <h2>3. <code>autobuy.txt</code> &amp; <code>rebuy.txt</code> Weapon Scripts</h2>
  <p>When joining a server, <code>cs-client</code> parses <code>cstrike/autobuy.txt</code> and <code>cstrike/rebuy.txt</code> (stripping <code>//</code> comments and blank lines) and transmits ordered token lists via <code>cl_setautobuy</code> and <code>cl_setrebuy</code>:</p>
  {autobuy_cfg}
</section>

<section class="doc-section" id="wait-aliases">
  <h2>4. <code>alias</code>, <code>+/-</code> Hold Pairs &amp; <code>wait</code> Queue</h2>
  <p>The command buffer executes semicolon-delimited statements immediately until hitting <code>wait</code>, which yields execution to the next client frame — enabling classic quick-switch, jump-throw, and toggle macros:</p>
  {aliases_cfg}
</section>

<section class="doc-section" id="keybinds-table">
  <h2>5. Physical Scancode Keybinds (English <code>QWERTY</code> &amp; Russian <code>ЙЦУКЕН</code>)</h2>
  <p><code>cs-client</code> maps hardware scancodes (<code>winit::keyboard::PhysicalKey::Code</code>) via <code>physical_key_to_goldsrc</code> instead of translated OS characters. Movement, console toggle (<code>`</code> / <code>Ё</code>), buying (<code>B</code> / <code>И</code>), and dropping weapons (<code>G</code> / <code>П</code>) work identically regardless of active OS keyboard layout, while chat/console text inputs still accept full Unicode Cyrillic/Latin typing!</p>
  <div class="table-wrap">
    <table class="vgui-table compact">
      <thead><tr><th>Physical Scancode</th><th>GoldSrc Key</th><th>QWERTY</th><th>ЙЦУКЕН</th><th>Default Bind</th><th>Action</th></tr></thead>
      <tbody>{bind_rows}</tbody>
    </table>
  </div>
</section>"#
    );

    render_docs_shell(
        "console-binds",
        "Developer Console, Keybinds (QWERTY / ЙЦУКЕН) & Config Chain",
        "Reference for CGameConsoleDialog autocomplete, valve.rc -> config.cfg -> autoexec.cfg -> userconfig.cfg chain, autobuy/rebuy scripts, wait aliases, and QWERTY/ЙЦУКЕН scancode keybinds.",
        &toc,
        &body,
        &[],
    )
}

// ===========================================================================
// 6. Page 9: `modern-graphics.html`
// ===========================================================================

pub(crate) fn render_modern_graphics_page() -> String {
    let toc = [
        ("vanilla-guarantee", "Off-by-Default Vanilla Guarantee"),
        ("fsr-pipeline", "FSR 1.0 (EASU 12-Tap + RCAS)"),
        ("rtx-bvh", "r_rtx GPU SAH BVH Ray Tracing"),
        ("graphics-cvars", "FSR & RTX CVar Reference"),
        ("presets-cfg", "Ready-to-Use .cfg Presets"),
    ];

    let vanilla_cfg = render_single_code(
        Lang::Cfg,
        "Default v1.0.0 Launch State — 100% Pixel-Pure Vanilla Build 10210",
        r#"r_fsr 0                  // Off by default: native 1:1 BSP/MDL OpenGL-style rendering
r_rtx 0                  // Off by default: authentic GoldSrc BSP lightmaps & flat specular
gl_widescreen_yfov 1     // Hor+ vertical FOV scaling on 16:9 / 21:9 displays
cl_corpsestay 600        // Full 10-minute corpse persistence matching retail CS 1.6"#,
    );

    let fsr_cfg = render_single_code(
        Lang::Cfg,
        "FSR 1.0 Spatial Upsampling + Native 1.0x HUD/VGUI2",
        r#"// Render 3D world at 67% internal resolution -> EASU 12-tap edge-adaptive upscale -> RCAS sharpen
// VGUI2 windows, skrifa TrueType text, radar, and crosshairs render AFTER upscale at 1.0x native!
r_fsr 1
r_fsr_quality 1          // 0=Ultra (0.77x), 1=Quality (0.67x), 2=Balanced (0.59x), 3=Perf (0.50x)
r_fsr_sharpness 0.2      // RCAS sharpening stops (0.0 = sharpest, 0.2 = crisp GoldSrc balance)"#,
    );

    let rtx_wgsl_like = render_single_code(
        Lang::Rust,
        "Vendor-Neutral WGSL GPU SAH BVH Architecture (Vulkan / DX12 / Metal / WebGPU)",
        r#"// Zero vendor lock-in: pure WGSL storage-buffer BVH traversal inside wgpu 30!
// 1. Map load builds a Surface-Area-Heuristic (SAH) static BSP BVH + per-frame dynamic TLAS
// 2. Shadow pass: ray-traced directional sun + dynamic point lights (muzzleflash, C4, TE_DLIGHT)
// 3. Reflections pass: R_TURBSIN animated water ripples perturb specular/refraction reflection rays
// 4. Indirect pass: 1-bounce cosine-weighted diffuse GI + short-range RTAO + temporal À-Trous denoiser
// 5. Composite pass blends GI/reflections over WAD albedo before optional FSR 1.0 EASU+RCAS"#,
    );

    let presets_cfg = render_single_code(
        Lang::Cfg,
        "Recommended Competitive, 4K FSR & Full RTX Showcase Presets",
        r#"// Preset A — Tournament Vanilla (zero post-processing, max clarity):
alias gfx_vanilla "r_fsr 0; r_rtx 0; echo Vanilla Build 10210 renderer active"

// Preset B — Crisp 4K / Laptop High-FPS FSR 1.0:
alias gfx_fsr "r_rtx 0; r_fsr 1; r_fsr_quality 1; r_fsr_sharpness 0.15; echo FSR 1.0 Quality active"

// Preset C — Modern RTX + FSR Balanced (real-time shadows, water reflections, 1-bounce GI):
alias gfx_rtx "r_rtx 1; r_rtx_shadows 1; r_rtx_reflections 1; r_rtx_gi 1; r_rtx_ao 1; r_rtx_bounces 1; r_rtx_spp 1; r_rtx_denoise 1; r_fsr 1; r_fsr_quality 1; echo RTX BVH + FSR Quality active""#,
    );

    let mut cvar_cards = String::with_capacity(V1_MODERN_GRAPHICS_CVARS.len() * 1400);
    for c in V1_MODERN_GRAPHICS_CVARS {
        let slug = slugify(c.id);
        let flags_html: String = c
            .flags
            .iter()
            .map(|f| format!(r#"<span class="pill pill-flag">{f}</span>"#))
            .collect::<Vec<_>>()
            .join(" ");
        let usage = render_single_code(
            Lang::Cfg,
            "Console / autoexec.cfg",
            &format!("{} {}  // {}", c.id, c.default_value, c.group),
        );
        let _ = write!(
            cvar_cards,
            r##"<article class="api-card" id="gfx-cvar-{slug}">
  <div class="card-sig-head">
    <div class="card-sig-main">
      <code class="sig-mono">{id} "{def}"</code>
      <div class="card-badges">
        <span class="pill pill-id">{group}</span>
        <span class="pill pill-cap">cap: cvars</span>
        {flags_html}
      </div>
    </div>
    <a class="anchor-link" href="#gfx-cvar-{slug}" data-copy-anchor="gfx-cvar-{slug}" title="Copy permalink">#</a>
  </div>
  <p class="card-summary">{desc}</p>
  <div class="table-wrap">
    <table class="vgui-table compact param-table">
      <thead><tr><th>CVar</th><th>Default</th><th>Valid Range</th><th>Description</th></tr></thead>
      <tbody>
        <tr><td><code>{id}</code></td><td><code>{def}</code></td><td><code>{range}</code></td><td>{desc}</td></tr>
      </tbody>
    </table>
  </div>
  <div class="card-callout"><strong>GPU Pipeline Side-Effects:</strong> {side}</div>
  {usage}
</article>"##,
            slug = slug,
            id = html_escape(c.id),
            def = html_escape(c.default_value),
            group = html_escape(c.group),
            desc = html_escape(c.description),
            range = html_escape(c.range),
            side = html_escape(c.side_effect),
            usage = usage,
        );
    }

    let body = format!(
        r#"<section class="page-head">
  <div class="hero-kicker">OPTIONAL MODERN GRAPHICS &middot; OFF BY DEFAULT &middot; PURE WGSL / WGPU 30</div>
  <h1>Optional Modern Graphics (<code>FSR 1.0</code> EASU+RCAS &amp; <code>r_rtx</code> GPU BVH)</h1>
  <p class="hero-lead">Modern optional GPU enhancements engineered strictly as opt-in CVars (<code>r_fsr 0</code>, <code>r_rtx 0</code> by default): crisp AMD FidelityFX Super Resolution 1.0 upscaling with <code>1.0x</code> native VGUI2/HUD compositing, plus vendor-neutral WGSL SAH BVH ray-traced shadows, <code>R_TURBSIN</code> water reflections, and 1-bounce diffuse GI/AO.</p>
</section>

<section class="doc-section" id="vanilla-guarantee">
  <h2>1. Off-by-Default Vanilla Guarantee</h2>
  <p>Purist Counter-Strike 1.6 players never have to disable modern post-processing: both <code>r_fsr</code> and <code>r_rtx</code> default to <code>0</code>, preserving the exact 2003 GoldSrc OpenGL look, BSP lightmap contrast, and sub-millisecond frame pacing out of the box.</p>
  {vanilla_cfg}
</section>

<section class="doc-section" id="fsr-pipeline">
  <h2>2. AMD FidelityFX Super Resolution 1.0 (<code>EASU</code> 12-Tap + <code>RCAS</code>)</h2>
  <p>When enabled via <code>r_fsr 1</code>, the 3D world renders into a scaled off-screen color buffer and passes through two zero-dependency WGSL passes before UI composition:</p>
  <div class="callout-grid">
    <div class="callout"><strong>Pass 1 — EASU (12-Tap Lanczos):</strong> Edge-Adaptive Spatial Upsampling reconstructs crisp geometric silhouettes and BSP edges from <code>0.50x..0.77x</code> internal buffers.</div>
    <div class="callout"><strong>Pass 2 — RCAS Sharpening:</strong> Robust Contrast-Adaptive Sharpening restores fine WAD texture grain without haloing or ringing artifacts (tuned by <code>r_fsr_sharpness</code>).</div>
    <div class="callout"><strong>Pass 3 — <code>1.0x</code> Native UI Composite:</strong> VGUI2 panels, <code>skrifa</code> hinted fonts, killfeed, crosshair, and radar draw at full native swapchain resolution — zero UI blur!</div>
  </div>
  {fsr_cfg}
</section>

<section class="doc-section" id="rtx-bvh">
  <h2>3. <code>r_rtx</code> GPU SAH BVH Ray Tracing</h2>
  <p>Unlike hardware-locked DXR/VK_KHR_ray_tracing extensions, <code>cs-client</code> packs a Surface-Area-Heuristic (SAH) static BSP BVH + dynamic entity TLAS directly into standard <code>wgpu</code> storage buffers. That means real-time ray tracing runs portably on <strong>Vulkan, DirectX 12, Metal, and WebGPU</strong> with zero <code>unsafe</code> code:</p>
  <ul class="vgui-list">
    <li><strong>Ray-Traced Sun &amp; Point Shadows (<code>r_rtx_shadows</code>):</strong> Crisp penumbra shadows cast by BSP architecture, crates, and StudioModel players from sky sunlight, muzzleflashes, and explosions.</li>
    <li><strong><code>R_TURBSIN</code> Water &amp; Glossy Reflections (<code>r_rtx_reflections</code>):</strong> Perturbs mirror/refraction rays with the exact 256-entry GoldSrc <code>R_TURBSIN</code> wave table for authentic rippling reflections on <code>de_aztec</code> and <code>de_piranesi</code> water.</li>
    <li><strong>1-Bounce Diffuse GI &amp; RTAO (<code>r_rtx_gi</code> / <code>r_rtx_ao</code>):</strong> Warm sandstone bounce light across <code>de_dust2</code> tunnels and subtle contact ambient occlusion, stabilized by temporal reprojection and an edge-stopping À-Trous denoiser (<code>r_rtx_denoise</code>).</li>
  </ul>
  {rtx_wgsl_like}
</section>

<section class="doc-section" id="graphics-cvars">
  <h2>4. Complete <code>r_fsr*</code> &amp; <code>r_rtx*</code> CVar Tuning Reference ({cnt} CVars)</h2>
  <p>Every graphics CVar is also indexed in <a href="./cvars-deployment.html#cvar-explorer">CVars &amp; Deployment</a> and <code>Ctrl+K</code> global search:</p>
  {cvar_cards}
</section>

<section class="doc-section" id="presets-cfg">
  <h2>5. Ready-to-Use <code>autoexec.cfg</code> Presets</h2>
  {presets_cfg}
</section>"#,
        cnt = V1_MODERN_GRAPHICS_CVARS.len(),
    );

    render_docs_shell(
        "modern-graphics",
        "Optional Modern Graphics (FSR 1.0 & r_rtx GPU BVH)",
        "Technical guide and CVar reference for optional AMD FSR 1.0 EASU+RCAS upscaling (1.0x native HUD) and portable WGSL GPU SAH BVH ray tracing (r_rtx) in cs16-rs.",
        &toc,
        &body,
        &[],
    )
}

// ===========================================================================
// 7. Page 10: `web-pwa.html`
// ===========================================================================

pub(crate) fn render_web_pwa_page() -> String {
    let toc = [
        ("zero-upload-vfs", "Zero-Upload Steam Folder & IndexedDB"),
        ("instant-demo", "< 15 ms Instant Demo (dm_rusthouse)"),
        ("webtransport-http3", "HTTP/3 WebTransport & Cert Hashes"),
        ("webrtc-p2p", "WebRTC P2P & cs-relay Signaling"),
        ("hosting-blueprints", "GitHub Pages, Docker & Reverse Proxy"),
    ];

    let vfs_json = render_single_code(
        Lang::Json,
        "IndexedDB Local Asset Cache Schema (cs16-rs-assets-v1)",
        r#"{
  "database": "cs16-rs-assets-v1",
  "store": "files",
  "layers": ["cstrike_hd", "cstrike", "cstrike_downloads", "valve", "platform", "mods"],
  "allowed_extensions": ["bsp", "wad", "mdl", "spr", "wav", "mp3", "tga", "bmp", "res", "txt", "cfg"],
  "network_uploads": 0
}"#,
    );

    let wt_bash = render_single_code(
        Lang::Bash,
        "Launch cs-server with HTTP/3 WebTransport (Auto ECDSA P-256 or Custom PEM)",
        r#"# Option 1 — Auto-generated 14-day ECDSA P-256 cert (browser auto-discovers SHA-256 via /api/server-info):
cs-server \
  --gamedir /srv/steam/Half-Life \
  --port 27015 \
  --web-port 27016 \
  --web-dir ./dist/web \
  --webtransport-port 27017 \
  --map de_dust2 --admin

# Option 2 — Production CA-signed TLS cert (Let's Encrypt / ZeroSSL):
cs-server \
  --gamedir /srv/steam/Half-Life \
  --port 27015 \
  --web-port 27016 \
  --web-dir ./dist/web \
  --webtransport-port 27017 \
  --wt-cert /etc/letsencrypt/live/play.example.com/fullchain.pem \
  --wt-key /etc/letsencrypt/live/play.example.com/privkey.pem"#,
    );

    let wt_server_info = render_single_code(
        Lang::Json,
        "GET /api/server-info — Automatic WebTransport Discovery Payload",
        r#"{
  "webtransport_url": "https://play.example.com:27017/wt",
  "server_certificate_hashes": [
    {
      "algorithm": "sha-256",
      "value": "4f8c9a12e4b019c7d8f2018a6c5e3b109d2e4f6a8c0b1d3e5f7a9c1b3d5e7f90"
    }
  ],
  "max_datagram_bytes": 4010,
  "fallback_ws": "wss://play.example.com/ws"
}"#,
    );

    let p2p_bash = render_single_code(
        Lang::Bash,
        "Hardened cs-relay Bridge & WebRTC P2P Hosting",
        r#"# Bridge browser players from GitHub Pages HTTPS onto a native UDP 27015 HLDS/cs-server:
cs-server \
  --web-port 27016 \
  --web-dir ./dist/web \
  --relay-allow 127.0.0.1:27015 \
  --map de_dust2

# Shareable browser invite URL formats parsed by web/app.js:
#   Dedicated WSS + WebTransport: https://play.example.com/?join=play.example.com:27016&wt=https://play.example.com:27017/wt&wtHash=<sha256>
#   Browser WebRTC P2P lobby:     https://play.example.com/?p2p=dust2-squad&signal=https://signal.example.com"#,
    );

    let build_deploy_bash = render_single_code(
        Lang::Bash,
        "Build Static PWA + /docs/ + /playground/ + /mods/ Bundle for GitHub Pages / Docker",
        r#"# Full release web bundle (WASM cs-web + /docs/ + /playground/ + /mods/):
cargo xtask build-web --release --out dist/web

# Docs & Plugin Hub only (fast static rebuild, zero WASM compile):
cargo xtask build-docs --out dist/web

# Deploy with Docker Compose (mounts local Steam Half-Life read-only):
export CS16_GAMEDIR=/srv/steam/Half-Life
export CS16_MAP=de_dust2
docker compose up -d --build"#,
    );

    let proxy_cfg = render_single_code(
        Lang::Bash,
        "Caddy / Nginx Reverse Proxy for HTTPS PWA + wss:// WebSocket Upgrade",
        r#"# Caddyfile (automatic Let's Encrypt TLS + WebSocket upgrade + static /docs/ & /mods/):
play.example.com {
    reverse_proxy 127.0.0.1:27016
}
# Open UDP 27015 (native Protocol 48) and UDP 27017 (HTTP/3 WebTransport datagrams) in your firewall!"#,
    );

    let body = format!(
        r#"<section class="page-head">
  <div class="hero-kicker">BROWSER PWA (<code>cs-web</code>) &middot; ZERO-UPLOAD VFS &middot; WEBRTC P2P &middot; HTTP/3 WEBTRANSPORT</div>
  <h1>Browser PWA, Instant Demo (<code>dm_rusthouse</code>), WebRTC P2P &amp; HTTP/3 WebTransport</h1>
  <p class="hero-lead">Run the full 100 Hz <code>cs16-rs</code> client, local listen server, ZBots, and Python 3 modding engine directly inside modern browsers — with zero-upload local Steam folder mounting, a <code>&lt; 15 ms</code> clean-room <code>dm_rusthouse</code> demo, WebRTC P2P lobbies, and unreliable HTTP/3 WebTransport datagrams.</p>
  <div class="stat-strip">
    <div class="stat-tile"><span class="stat-num">&lt; 15 ms</span><span class="stat-label">dm_rusthouse Boot</span></div>
    <div class="stat-tile"><span class="stat-num">0 B</span><span class="stat-label">Valve Asset Uploads</span></div>
    <div class="stat-tile"><span class="stat-num">4010 B</span><span class="stat-label">WebTransport MTU</span></div>
    <div class="stat-tile"><span class="stat-num">WASM</span><span class="stat-label">Client + Server + Py3</span></div>
  </div>
</section>

<section class="doc-section" id="zero-upload-vfs">
  <h2>1. Zero-Upload Steam Folder Mounting &amp; IndexedDB Cache</h2>
  <p><code>web/vfs_loader.js</code> mounts your local Steam <code>Half-Life/</code> folder strictly inside your browser tab via the File System Access API (<code>window.showDirectoryPicker</code>), drag-and-drop directory recursion, or <code>&lt;input webkitdirectory&gt;</code> fallback. Only GoldSrc layers (<code>cstrike</code>, <code>cstrike_hd</code>, <code>valve</code>, <code>platform</code>, <code>mods</code>) are read into memory and cached locally in IndexedDB (<code>cs16-rs-assets-v1</code>) for instant repeat launches — <strong>zero copyrighted Valve files are ever uploaded or hosted</strong>.</p>
  {vfs_json}
</section>

<section class="doc-section" id="instant-demo">
  <h2>2. <code>&lt; 15 ms</code> Clean-Room Instant Demo (<code>dm_rusthouse</code>)</h2>
  <p>Visitors without a local Steam installation can click <strong>Play Instant Demo</strong> (or pass <code>--demo</code> to native <code>cs-client</code> / <code>cs-server</code>). <code>cs_assets::demo_pack::build_instant_demo_pack</code> synthesizes a complete clean-room BSP map (<code>dm_rusthouse</code>), WAD3 textures, HUD sprites, and procedural sound effects in memory in <strong>under 15 milliseconds</strong>, booting a full 5v5 ZBot match plus live Python 3 Playground hooks immediately.</p>
</section>

<section class="doc-section" id="webtransport-http3">
  <h2>3. HTTP/3 WebTransport (<code>--webtransport-port</code>) &amp; <code>serverCertificateHashes</code></h2>
  <p>Standard WebSockets run over TCP, where a single dropped packet stalls subsequent 100 Hz snapshots (head-of-line blocking). Enabling <code>--webtransport-port</code> exposes unreliable QUIC datagrams (up to <code>4010</code> bytes per Protocol 48 packet). <code>WebGameTransport</code> in <code>web/transport.js</code> automatically queries <code>/api/server-info</code> for ephemeral ECDSA P-256 <code>serverCertificateHashes</code> (or uses URL <code>?wt=&amp;wtHash=</code>) and falls back seamlessly to RFC 6455 <code>wss://</code> if UDP/QUIC is firewalled:</p>
  {wt_bash}
  {wt_server_info}
</section>

<section class="doc-section" id="webrtc-p2p">
  <h2>4. WebRTC P2P Browser Hosting &amp; Hardened <code>cs-relay</code></h2>
  <p><code>web/transport.js</code> ships both <code>WebRtcHostHub</code> (running the full 100 Hz <code>cs-local</code> + <code>cs-game</code> engine right inside the host's browser tab and accepting peers over unordered RTCDataChannels) and <code>WebRtcGuestTransport</code> for 1-click <code>?p2p=&lt;room&gt;</code> invites. For bridging browser players onto native UDP 27015 dedicated servers, <code>cs-relay</code> validates every Protocol 48 datagram against an explicit <code>--relay-allow</code> allowlist and per-IP token-bucket rate limiter:</p>
  {p2p_bash}
</section>

<section class="doc-section" id="hosting-blueprints">
  <h2>5. GitHub Pages, Docker &amp; Reverse-Proxy Deployment</h2>
  <p>When served from an HTTPS static host (GitHub Pages, Cloudflare Pages, Netlify, Vercel), <code>web/app.js</code> automatically enters <code>static-https</code> dual-mode, enforces encrypted <code>wss://</code> / HTTP/3 WebTransport (blocking insecure <code>ws://</code> mixed content), and exposes offline PWA caching via <code>sw.js</code> and <code>manifest.webmanifest</code>:</p>
  {build_deploy_bash}
  {proxy_cfg}
</section>"#
    );

    render_docs_shell(
        "web-pwa",
        "Browser PWA (cs-web), Instant Demo, WebRTC P2P & HTTP/3 WebTransport",
        "Deployment and architecture guide for the cs16-rs browser PWA: IndexedDB zero-upload Steam mounting, < 15 ms dm_rusthouse demo, HTTP/3 WebTransport serverCertificateHashes, WebRTC P2P, and cs-relay.",
        &toc,
        &body,
        &[],
    )
}
