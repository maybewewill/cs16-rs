//! Integration verification for the `/docs/` Developer Portal and `/mods/` Plugin Hub generators.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use cs_mod_api::HookId;
use xtask::docs_gen;
use xtask::mods_hub_gen;
use xtask::parity;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask sits directly inside workspace root")
        .to_path_buf()
}

fn fresh_temp_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "cs16_docs_portal_{label}_{}_{}",
        std::process::id(),
        nanos
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

/// Exhaustively enumerates every numeric `HookId` discriminant defined in `cs-mod-api`.
fn all_cs_mod_api_hooks() -> Vec<HookId> {
    (0u32..=256).filter_map(HookId::from_u32).collect()
}

fn collect_expected_mod_ids(root: &Path) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for sub in ["std", "community", "gamemodes"] {
        let dir = root.join("mods").join(sub);
        if !dir.is_dir() {
            continue;
        }
        for entry in fs::read_dir(&dir).expect("read mods subdir").flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("py") {
                let src = fs::read_to_string(&path).expect("read py plugin");
                let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("p.py");
                let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("p");
                let id = cs_mod_py::PySourceSyntaxCheck::check(fname, &src)
                    .ok()
                    .and_then(|r| r.meta.id)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| stem.to_string());
                ids.insert(id);
            } else if path.is_dir() && path.join("mod.toml").is_file() {
                let raw = fs::read_to_string(path.join("mod.toml")).expect("read mod.toml");
                let m = cs_mod_api::ModManifest::parse_toml(&raw).expect("valid mod.toml");
                ids.insert(m.id);
            }
        }
    }
    ids
}

fn extract_attr_values(html: &str, attr: &str) -> Vec<String> {
    let needle = format!("{attr}=\"");
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find(&needle) {
        let after = &rest[pos + needle.len()..];
        if let Some(end) = after.find('"') {
            out.push(after[..end].to_string());
            rest = &after[end + 1..];
        } else {
            break;
        }
    }
    out
}

/// Extracts all `<pre...><code ...>...</code></pre>` blocks as `(code_open_tag, inner_html)`.
fn extract_pre_code_blocks(html: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pre_pos) = rest.find("<pre") {
        let after_pre = &rest[pre_pos..];
        let Some(pre_tag_end) = after_pre.find('>') else {
            break;
        };
        let after_open = &after_pre[pre_tag_end + 1..];
        if let Some(code_rest) = after_open.strip_prefix("<code") {
            let Some(code_tag_end) = code_rest.find('>') else {
                break;
            };
            let code_attrs = code_rest[..code_tag_end].to_string();
            let body_start = &code_rest[code_tag_end + 1..];
            let Some(close_pos) = body_start.find("</code></pre>") else {
                panic!("unterminated <pre><code> block");
            };
            let inner = body_start[..close_pos].to_string();
            out.push((code_attrs, inner));
            rest = &body_start[close_pos + "</code></pre>".len()..];
        } else {
            rest = after_open;
        }
    }
    out
}

/// Verifies that `inner` inside `<code>...</code>` contains ONLY valid `<span class="tok-...">`
/// and `</span>` tags (zero raw unescaped `<` or `>` HTML corruption) and balanced spans.
fn assert_clean_highlighted_code(page_name: &str, idx: usize, inner: &str) {
    assert!(
        inner.contains("<span class=\"tok-"),
        "{page_name} code block #{idx} has no semantic <span class=\"tok-...\"> tokens:\n{inner}"
    );
    let mut depth = 0i32;
    let bytes = inner.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let tail = &inner[i..];
            if let Some(after) = tail.strip_prefix("<span class=\"tok-") {
                let Some(end) = after.find("\">") else {
                    panic!("{page_name} code block #{idx} malformed opening tok span: {tail}");
                };
                let cls = &after[..end];
                assert!(
                    matches!(
                        cls,
                        "kw" | "ty" | "fn" | "str" | "num" | "cmt" | "mac" | "op" | "var"
                    ),
                    "{page_name} code block #{idx} unexpected token class `tok-{cls}`"
                );
                depth += 1;
                i += "<span class=\"tok-".len() + end + 2;
                continue;
            } else if tail.starts_with("</span>") {
                depth -= 1;
                assert!(
                    depth >= 0,
                    "{page_name} code block #{idx} extra closing </span>"
                );
                i += "</span>".len();
                continue;
            } else {
                panic!(
                    "{page_name} code block #{idx} contains unescaped raw `<` HTML tag: {}",
                    &tail[..tail.len().min(80)]
                );
            }
        }
        assert_ne!(
            bytes[i],
            b'>',
            "{page_name} code block #{idx} contains unescaped raw `>` character near: {}",
            &inner[i.saturating_sub(20)..(i + 40).min(inner.len())]
        );
        i += 1;
    }
    assert_eq!(
        depth, 0,
        "{page_name} code block #{idx} unbalanced <span> tags (depth={depth})"
    );
}

#[test]
fn docs_portal_and_mods_hub_are_complete_valid_and_link_checked() {
    let root = workspace_root();
    let out = fresh_temp_dir("full_portal");

    let docs_stats = docs_gen::generate_docs_portal_with_root(&root, &out)
        .expect("generate_docs_portal_with_root succeeds");
    let mods_stats = mods_hub_gen::generate_mods_hub_with_root(&root, &out)
        .expect("generate_mods_hub_with_root succeeds");

    assert_eq!(docs_stats.pages, 10, "expected all 10 /docs/*.html pages");
    assert!(
        docs_stats.api_methods >= 92,
        "expected >= 92 documented SDK/Engine/Game API methods, got {}",
        docs_stats.api_methods
    );

    // 1. Every HookId variant in cs-mod-api is a structured Mintlify/Rustdoc card in hooks.html & search-index.json.
    let hooks_in_api = all_cs_mod_api_hooks();
    assert_eq!(hooks_in_api.len(), 52, "expected 52 HookId variants");
    assert_eq!(docs_stats.hooks, hooks_in_api.len());

    let hooks_html =
        fs::read_to_string(out.join("docs/hooks.html")).expect("read generated docs/hooks.html");
    let api_html =
        fs::read_to_string(out.join("docs/api.html")).expect("read generated docs/api.html");
    let search_json = fs::read_to_string(out.join("docs/search-index.json"))
        .expect("read generated docs/search-index.json");

    for hook in &hooks_in_api {
        let snake = hook.as_name();
        let anchor = format!("id=\"hook-{snake}\"");
        assert!(
            hooks_html.contains(&anchor),
            "docs/hooks.html missing hook anchor {anchor}"
        );
        let copy_anchor = format!("data-copy-anchor=\"hook-{snake}\"");
        assert!(
            hooks_html.contains(&copy_anchor),
            "docs/hooks.html missing copy-permalink {copy_anchor}"
        );
        let search_url = format!("./hooks.html#hook-{snake}");
        assert!(
            search_json.contains(&search_url),
            "docs/search-index.json missing hook entry {search_url}"
        );
    }
    assert_eq!(
        hooks_html.matches("class=\"api-card hook-card\"").count(),
        hooks_in_api.len(),
        "every HookId must render as a structured Mintlify/Rustdoc card"
    );
    assert!(
        hooks_html.contains("pill-phase-pre") && hooks_html.contains("pill-phase-post"),
        "hooks.html must render Pre and Post phase pills"
    );

    // 2. api.html renders >= 92 SDK/Engine/Game method cards + all 13 CustomWeaponSpec fields.
    let api_card_count = api_html.matches("class=\"api-card\"").count();
    assert!(
        api_card_count >= 92 + 13,
        "expected >= 105 structured API + CustomWeapon cards on api.html, got {api_card_count}"
    );
    for cw_field in [
        "cw-field-id-name",
        "cw-field-base-weapon",
        "cw-field-display-name",
        "cw-field-v-model",
        "cw-field-p-model",
        "cw-field-w-model",
        "cw-field-fire-sound",
        "cw-field-damage-mult",
        "cw-field-clip-size",
        "cw-field-deploy-speed-mult",
        "cw-field-recoil-mult",
        "cw-field-knockback",
        "cw-field-cost",
    ] {
        assert!(
            api_html.contains(&format!("id=\"{cw_field}\"")),
            "api.html missing CustomWeaponSpec field card #{cw_field}"
        );
    }

    // 3. All entries from docs/parity/cvars.toml PLUS v1.0.0 CVars (740+) are structured cards in cvars-deployment.html, cvars-data.json, and search-index.json.
    let cvars_toml =
        fs::read_to_string(root.join("docs/parity/cvars.toml")).expect("read cvars.toml");
    let cvars_cat = parity::parse_category("cvars", &cvars_toml).expect("parse cvars.toml");
    assert!(
        cvars_cat.items.len() >= 735,
        "expected >= 735 CVar entries in cvars.toml, got {}",
        cvars_cat.items.len()
    );
    assert!(
        docs_stats.cvars >= cvars_cat.items.len() && docs_stats.cvars >= 740,
        "expected >= 740 CVars including v1.0.0 modern graphics CVars, got {}",
        docs_stats.cvars
    );

    let cvars_html = fs::read_to_string(out.join("docs/cvars-deployment.html"))
        .expect("read docs/cvars-deployment.html");
    let cvars_json =
        fs::read_to_string(out.join("docs/cvars-data.json")).expect("read docs/cvars-data.json");

    for item in &cvars_cat.items {
        let json_id = format!("\"id\":\"{}\"", item.id);
        assert!(
            cvars_json.contains(&json_id),
            "docs/cvars-data.json missing CVar/command {}",
            item.id
        );
        let html_code = format!("<code>{}</code>", item.id);
        assert!(
            cvars_html.contains(&html_code),
            "docs/cvars-deployment.html missing CVar/command {}",
            item.id
        );
        let search_title = format!("\"t\":\"{}\"", item.id);
        assert!(
            search_json.contains(&search_title),
            "docs/search-index.json missing CVar/command {}",
            item.id
        );
    }

    for v1_cvar in [
        "developer",
        "gl_widescreen_yfov",
        "cl_corpsestay",
        "r_fsr",
        "r_fsr_quality",
        "r_fsr_sharpness",
        "r_fsr_scale",
        "r_rtx",
        "r_rtx_shadows",
        "r_rtx_reflections",
        "r_rtx_gi",
        "r_rtx_ao",
        "r_rtx_bounces",
        "r_rtx_spp",
        "r_rtx_denoise",
    ] {
        assert!(
            cvars_html.contains(&format!("<code>{v1_cvar}</code>")),
            "cvars-deployment.html missing v1.0.0 CVar {v1_cvar}"
        );
        assert!(
            cvars_json.contains(&format!("\"id\":\"{v1_cvar}\"")),
            "cvars-data.json missing v1.0.0 CVar {v1_cvar}"
        );
        assert!(
            search_json.contains(&format!("\"t\":\"{v1_cvar}\"")),
            "search-index.json missing v1.0.0 CVar {v1_cvar}"
        );
    }
    assert_eq!(
        cvars_html.matches("class=\"api-card cvar-card\"").count(),
        docs_stats.cvars,
        "every CVar must render as a structured Mintlify/Rustdoc card"
    );
    assert!(
        cvars_html.matches("class=\"api-card cli-card\"").count() >= 40,
        "cvars-deployment.html must render all cs-server & cs-client CLI flag cards"
    );

    // 4. All 10 /docs/*.html pages exist, every <pre><code> block has real syntax tokens across
    //    all 9 languages (py, rust, cpp, go, pawn, toml, bash, json, cfg) with ZERO raw HTML corruption!
    let doc_page_names = [
        "index.html",
        "hooks.html",
        "api.html",
        "vfx-menus.html",
        "amxx-migration.html",
        "cvars-deployment.html",
        "parity-architecture.html",
        "console-binds.html",
        "modern-graphics.html",
        "web-pwa.html",
    ];
    let mut seen_langs = BTreeSet::new();
    let mut total_code_blocks = 0usize;
    let mut page_ids: BTreeMap<PathBuf, BTreeSet<String>> = BTreeMap::new();

    for name in doc_page_names {
        let path = out.join("docs").join(name);
        let html = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("missing generated page {}: {e}", path.display()));
        let ids: BTreeSet<String> = extract_attr_values(&html, "id").into_iter().collect();
        page_ids.insert(path.clone(), ids);

        let blocks = extract_pre_code_blocks(&html);
        assert!(
            !blocks.is_empty(),
            "expected syntax-highlighted <pre><code> blocks on docs/{name}"
        );
        for (idx, (attrs, inner)) in blocks.iter().enumerate() {
            assert_clean_highlighted_code(name, idx, inner);
            for lang_val in extract_attr_values(attrs, "data-lang") {
                seen_langs.insert(lang_val);
            }
            total_code_blocks += 1;
        }
    }
    assert!(
        total_code_blocks >= 4000,
        "expected 4000+ syntax-highlighted code blocks across hooks/api/cvars/v1 pages, got {total_code_blocks}"
    );
    for required_lang in [
        "py", "rust", "cpp", "go", "pawn", "toml", "bash", "json", "cfg",
    ] {
        assert!(
            seen_langs.contains(required_lang),
            "missing syntax-highlighted blocks for language `{required_lang}`; seen: {seen_langs:?}"
        );
    }

    // Verify all 4 new v1.0.0 pages are indexed in search-index.json.
    for v1_page_url in [
        "./parity-architecture.html#",
        "./console-binds.html#",
        "./modern-graphics.html#",
        "./web-pwa.html#",
    ] {
        assert!(
            search_json.contains(v1_page_url),
            "search-index.json missing entries for {v1_page_url}"
        );
    }

    // 5. All plugins in mods/ are emitted into mods/index.html & mods/plugins.json with required contract fields.
    let expected_mods = collect_expected_mod_ids(&root);
    assert!(
        expected_mods.len() >= 13,
        "expected at least 13 workspace plugins, found {}",
        expected_mods.len()
    );
    assert_eq!(mods_stats.total_plugins, expected_mods.len());

    let mods_path = out.join("mods/index.html");
    let mods_html = fs::read_to_string(&mods_path).expect("read generated mods/index.html");
    page_ids.insert(
        mods_path.clone(),
        extract_attr_values(&mods_html, "id").into_iter().collect(),
    );
    let plugins_json = fs::read_to_string(out.join("mods/plugins.json"))
        .expect("read generated mods/plugins.json");

    for field in [
        "\"id\":",
        "\"name\":",
        "\"category\":",
        "\"lang\":",
        "\"summary\":",
        "\"source_files\":",
        "\"download_url\":",
        "\"playground_compatible\":",
    ] {
        assert!(
            plugins_json.contains(field),
            "mods/plugins.json missing contract field {field}"
        );
    }
    for mod_id in &expected_mods {
        let json_marker = format!("\"id\":\"{mod_id}\"");
        assert!(
            plugins_json.contains(&json_marker),
            "mods/plugins.json missing plugin {mod_id}"
        );
        let pg_link = format!("../playground/?mod={mod_id}");
        assert!(
            mods_html.contains(&pg_link),
            "mods/index.html missing Playground deep link {pg_link}"
        );
    }

    // 6. Every generated JS file passes `node --check`, live JS `Cs16Highlight` works for all 9
    //    languages with safe XSS escaping, and valid JSON parses cleanly via Node.
    let js_files = [
        out.join("docs/docs.js"),
        out.join("docs/vfx-designer.js"),
        out.join("docs/amxx-converter.js"),
        out.join("mods/mods.js"),
    ];
    for js in &js_files {
        let status = Command::new("node")
            .arg("--check")
            .arg(js)
            .status()
            .expect("invoke `node --check`");
        assert!(
            status.success(),
            "`node --check` failed for {}",
            js.display()
        );
    }

    let hl_smoke = Command::new("node")
        .args([
            "-e",
            r#"
const fs = require('fs');
const vm = require('vm');
const src = fs.readFileSync(process.argv[1], 'utf8');
const ctx = { window: {}, document: { addEventListener() {} } };
ctx.globalThis = ctx;
vm.runInNewContext(src, ctx);
const hl = ctx.window.Cs16Highlight;
if (!hl || typeof hl.highlightCode !== 'function') throw new Error('missing Cs16Highlight');
const samples = {
  py: '@mod.hook("player_spawn")\ndef f(ev): return 1 # hi',
  rust: '#[cs_mod_init]\npub fn init() -> i32 { 0 }',
  cpp: '#include <amxmodx>\nint32_t x = 1;',
  go: '//go:build wasm\npackage main\nfunc main() {}',
  pawn: '#include <amxmodx>\npublic plugin_init() { return PLUGIN_HANDLED; }',
  toml: '[mod]\nid = "vip" # ok\nenabled = true',
  bash: 'export X=1\ncargo xtask build-docs --out dist/web',
  json: '{"k": "v", "n": 42, "ok": true}',
  cfg: 'bind "w" "+forward"; r_fsr 0 // vanilla'
};
for (const [lang, code] of Object.entries(samples)) {
  const out = hl.highlightCode(code, lang);
  if (!out.includes('class="tok-')) throw new Error('no tokens for ' + lang);
}
const xss = hl.highlightCode('#include <script>alert(1)</script>', 'cpp');
if (xss.includes('<script>')) throw new Error('XSS leak in JS highlighter');
"#,
        ])
        .arg(out.join("docs/docs.js"))
        .status()
        .expect("invoke node Cs16Highlight smoke test");
    assert!(
        hl_smoke.success(),
        "live JS Cs16Highlight smoke test failed"
    );

    let json_files = [
        out.join("docs/search-index.json"),
        out.join("docs/cvars-data.json"),
        out.join("mods/plugins.json"),
    ];
    for jf in &json_files {
        let status = Command::new("node")
            .args([
                "-e",
                "JSON.parse(require('fs').readFileSync(process.argv[1],'utf8'))",
            ])
            .arg(jf)
            .status()
            .expect("invoke node JSON.parse");
        assert!(
            status.success(),
            "invalid JSON generated in {}",
            jf.display()
        );
    }

    // 7. All internal relative href/src links AND `#anchor` fragments across all 10 /docs/*.html + /mods/index.html resolve cleanly.
    let mut html_pages: Vec<PathBuf> = doc_page_names
        .iter()
        .map(|n| out.join("docs").join(n))
        .collect();
    html_pages.push(mods_path);

    for page in &html_pages {
        let content = fs::read_to_string(page).expect("read generated HTML page");
        let page_dir = page.parent().expect("page parent dir");
        for attr in ["href", "src"] {
            for raw_link in extract_attr_values(&content, attr) {
                if raw_link.is_empty()
                    || raw_link.starts_with("http://")
                    || raw_link.starts_with("https://")
                {
                    continue;
                }
                if let Some(frag) = raw_link.strip_prefix('#') {
                    if frag.is_empty() || frag == "search" {
                        continue;
                    }
                    let ids = page_ids.get(page).expect("page id set");
                    assert!(
                        ids.contains(frag),
                        "broken in-page anchor href=\"#{frag}\" in {}",
                        page.display()
                    );
                    continue;
                }
                let mut split_hash = raw_link.splitn(2, '#');
                let path_and_query = split_hash.next().unwrap_or("");
                let fragment = split_hash.next();
                let path_only = path_and_query.split('?').next().unwrap_or("");
                if path_only.is_empty() {
                    continue;
                }
                if path_only == "../playground/" {
                    continue;
                }
                let resolved = if let Some(rel_root) = path_only.strip_prefix("../") {
                    if rel_root.is_empty() {
                        root.join("web/index.html")
                    } else if rel_root.starts_with("docs/") || rel_root.starts_with("mods/") {
                        let candidate = out.join(rel_root);
                        if candidate.is_dir() {
                            candidate.join("index.html")
                        } else {
                            candidate
                        }
                    } else {
                        root.join("web").join(rel_root)
                    }
                } else {
                    let candidate = page_dir.join(path_only);
                    if candidate.is_dir() {
                        candidate.join("index.html")
                    } else {
                        candidate
                    }
                };
                assert!(
                    resolved.exists(),
                    "broken relative {attr}=\"{raw_link}\" in {} (resolved to {})",
                    page.display(),
                    resolved.display()
                );
                if let Some(frag) = fragment
                    && !frag.is_empty()
                    && frag != "search"
                    && let Some(target_ids) = page_ids.get(&resolved)
                {
                    assert!(
                        target_ids.contains(frag),
                        "broken cross-page anchor {attr}=\"{raw_link}\" in {} (missing id=\"{frag}\" in {})",
                        page.display(),
                        resolved.display()
                    );
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&out);
}

#[test]
fn cli_supports_both_build_docs_and_docs_build_subcommands() {
    let root = workspace_root();
    let xtask_bin = env!("CARGO_BIN_EXE_xtask");

    for subcmd in ["build-docs", "docs-build"] {
        let out = fresh_temp_dir(subcmd);
        let output = Command::new(xtask_bin)
            .current_dir(&root)
            .args([subcmd, "--out"])
            .arg(&out)
            .output()
            .unwrap_or_else(|e| panic!("failed to invoke xtask {subcmd}: {e}"));
        assert!(
            output.status.success(),
            "xtask {subcmd} failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for page in [
            "docs/index.html",
            "docs/hooks.html",
            "docs/api.html",
            "docs/vfx-menus.html",
            "docs/amxx-migration.html",
            "docs/cvars-deployment.html",
            "docs/parity-architecture.html",
            "docs/console-binds.html",
            "docs/modern-graphics.html",
            "docs/web-pwa.html",
            "docs/search-index.json",
            "mods/index.html",
        ] {
            assert!(
                out.join(page).is_file(),
                "xtask {subcmd} did not emit {page}"
            );
        }
        let _ = fs::remove_dir_all(&out);
    }
}

#[test]
fn copy_web_subdirs_stages_playground_and_mods_hub_discovers_future_gamemodes() {
    let temp = fresh_temp_dir("staging_and_dynamic");
    let fake_web = temp.join("web");
    let fake_out = temp.join("dist_web");
    fs::create_dir_all(fake_web.join("playground/assets")).unwrap();
    fs::create_dir_all(fake_web.join("icons")).unwrap();
    fs::write(
        fake_web.join("playground/index.html"),
        "<h1>Playground</h1>",
    )
    .unwrap();
    fs::write(
        fake_web.join("playground/playground.js"),
        "console.log('ok');",
    )
    .unwrap();
    fs::write(fake_web.join("playground/assets/sample.txt"), "demo").unwrap();
    fs::write(fake_web.join("icons/icon-192.png"), "png").unwrap();

    let copied =
        mods_hub_gen::copy_web_subdirs(&fake_web, &fake_out).expect("copy_web_subdirs succeeds");
    assert_eq!(copied, 3);
    assert!(fake_out.join("playground/index.html").is_file());
    assert!(fake_out.join("playground/playground.js").is_file());
    assert!(fake_out.join("playground/assets/sample.txt").is_file());
    assert!(!fake_out.join("icons/icon-192.png").exists());

    // Synthetic workspace proving Retakes + Multi-1v1 Arena auto-discovery works seamlessly.
    let fake_ws = temp.join("ws");
    fs::create_dir_all(fake_ws.join("mods/gamemodes/retakes/src")).unwrap();
    fs::write(
        fake_ws.join("mods/gamemodes/retakes/mod.toml"),
        "[mod]\nid = \"retakes\"\nname = \"Competitive Retakes\"\nversion = \"1.0.0\"\napi_version = 2\nside = \"server\"\nentry_server = \"server.wasm\"\npermissions = [\"entities\", \"messages\", \"weapons\"]\n",
    )
    .unwrap();
    fs::write(
        fake_ws.join("mods/gamemodes/retakes/src/lib.rs"),
        "//! Post-plant bombsite retakes.\npub fn dummy() {}\n",
    )
    .unwrap();
    fs::write(
        fake_ws.join("mods/gamemodes/multi_1v1.py"),
        "from cs16 import mod\n@mod.info(id=\"multi_1v1\", name=\"Multi-1v1 Arena\", version=\"1.0.0\", description=\"1v1 ladder duels\")\ndef _meta(): pass\n",
    )
    .unwrap();

    let stats = mods_hub_gen::generate_mods_hub_with_root(&fake_ws, &fake_out)
        .expect("dynamic mods discovery succeeds");
    assert_eq!(stats.total_plugins, 2);
    assert_eq!(stats.gamemodes, 2);
    assert_eq!(stats.python_plugins, 1);

    let json = fs::read_to_string(fake_out.join("mods/plugins.json")).unwrap();
    assert!(json.contains("\"id\":\"retakes\""));
    assert!(json.contains("\"id\":\"multi_1v1\""));
    assert!(fake_out.join("mods/downloads/multi_1v1.py").is_file());

    let _ = fs::remove_dir_all(&temp);
}

#[test]
fn gap_211_docs_and_mods_portals_emit_light_dark_print_themes_and_toggle() {
    let root = workspace_root();
    let out = fresh_temp_dir("gap211_themes");

    docs_gen::generate_docs_portal_with_root(&root, &out).expect("generate docs portal");
    mods_hub_gen::generate_mods_hub_with_root(&root, &out).expect("generate mods hub");

    let docs_css = fs::read_to_string(out.join("docs/docs.css")).expect("read docs.css");
    let mods_css = fs::read_to_string(out.join("mods/mods.css")).expect("read mods.css");
    let docs_js = fs::read_to_string(out.join("docs/docs.js")).expect("read docs.js");
    let docs_html = fs::read_to_string(out.join("docs/index.html")).expect("read docs/index.html");
    let mods_html = fs::read_to_string(out.join("mods/index.html")).expect("read mods/index.html");

    for (label, css) in [("docs.css", &docs_css), ("mods.css", &mods_css)] {
        assert!(
            css.contains("@media (prefers-color-scheme: light)"),
            "{label} missing @media (prefers-color-scheme: light)"
        );
        assert!(
            css.contains(r#":root[data-theme="light"]"#)
                && css.contains(r#":root[data-theme="dark"]"#),
            "{label} missing explicit [data-theme] light/dark CSS blocks"
        );
        assert!(
            css.contains("@media print"),
            "{label} missing @media print stylesheet block"
        );
        for tok_var in [
            "--tok-kw",
            "--tok-ty",
            "--tok-fn",
            "--tok-str",
            "--tok-num",
            "--tok-cmt",
            "--tok-mac",
            "--tok-op",
            "--tok-var",
        ] {
            assert!(
                css.contains(&format!("var({tok_var})")),
                "{label} must style syntax tokens via {tok_var}"
            );
            assert!(
                css.matches(&format!("{tok_var}:")).count() >= 4,
                "{label} must define {tok_var} across dark, prefers-color-scheme light, [data-theme=light], and print"
            );
        }
        // Regression guard against hardcoded dark-only hex colors in light/print rules.
        for (selector, forbidden_dark_literal, expected_var) in [
            (".sig-mono {", "color: #f0df78", "var(--code-inline)"),
            (
                ".code-tab-bar, .code-box-head, .code-panel-meta {",
                "background: #1b2118",
                "var(--code-head-bg)",
            ),
            (
                ".arch-diagram pre {",
                "color: #cfe0c2",
                "var(--terminal-text)",
            ),
            (".portal-toc {", "background: #232820", "var(--surface-alt)"),
            (".sticky-lang-bar {", "rgba(31, 36, 28", "var(--sticky-bg)"),
            (
                ".code-gutter {",
                "background: #10140e",
                "var(--code-gutter-bg)",
            ),
            (
                ".vgui-table tbody tr:hover {",
                "#343d2e",
                "var(--table-row-hover)",
            ),
            (
                ".vgui-nav-link.active, .vgui-btn.accent {",
                "background: #4e5938",
                "var(--nav-active-bg)",
            ),
            (
                ".pill-phase-pre {",
                "background: #3d3319",
                "var(--pill-pre-bg)",
            ),
            (
                ".pill-phase-post {",
                "background: #1d3528",
                "var(--pill-post-bg)",
            ),
        ] {
            let start = css
                .find(selector)
                .unwrap_or_else(|| panic!("{label} missing selector `{selector}`"));
            let end = css[start..]
                .find('}')
                .map(|o| start + o + 1)
                .expect("closing brace");
            let rule = &css[start..end];
            assert!(
                !rule.contains(forbidden_dark_literal),
                "{label} rule `{selector}` still hardcodes dark literal `{forbidden_dark_literal}`:\n{rule}"
            );
            assert!(
                rule.contains(expected_var),
                "{label} rule `{selector}` must use theme variable `{expected_var}`:\n{rule}"
            );
        }
    }
    // Also verify /mods/ source modal code viewer uses var(--terminal-text), never dark-only #e4ecd9.
    {
        let start = mods_css
            .find(".source-modal-code {")
            .expect("mods.css missing .source-modal-code");
        let end = mods_css[start..]
            .find('}')
            .map(|o| start + o + 1)
            .expect("closing brace");
        let rule = &mods_css[start..end];
        assert!(
            !rule.contains("#e4ecd9") && rule.contains("var(--terminal-text)"),
            "mods.css .source-modal-code must use var(--terminal-text):\n{rule}"
        );
    }

    assert!(
        docs_html.contains(r#"id="btn-toggle-theme""#)
            && mods_html.contains(r#"id="btn-toggle-theme""#),
        "both /docs/ and /mods/ navbars must render #btn-toggle-theme"
    );

    // Execute generated docs.js in Node.js with a minimal DOM mock to prove the theme toggle works.
    let js_test = format!(
        r#"
const attrs = {{}};
const store = {{}};
const listeners = {{ doc: {{}}, btn: {{}} }};
const themeBtn = {{
  textContent: "",
  attrs: {{}},
  setAttribute(k, v) {{ this.attrs[k] = v; }},
  addEventListener(ev, fn) {{ (listeners.btn[ev] ||= []).push(fn); }},
  click() {{ (listeners.btn.click || []).forEach((fn) => fn({{}})); }},
}};
globalThis.localStorage = {{
  getItem(k) {{ return Object.prototype.hasOwnProperty.call(store, k) ? store[k] : null; }},
  setItem(k, v) {{ store[k] = String(v); }},
}};
globalThis.window = globalThis;
globalThis.location = {{ origin: "http://localhost", pathname: "/docs/", hash: "" }};
globalThis.matchMedia = () => ({{ matches: true }}); // simulate OS light preference
globalThis.addEventListener = () => {{}};
globalThis.document = {{
  documentElement: {{
    setAttribute(k, v) {{ attrs[k] = v; }},
    getAttribute(k) {{ return attrs[k] || null; }},
  }},
  getElementById(id) {{ return id === "btn-toggle-theme" ? themeBtn : null; }},
  querySelectorAll() {{ return []; }},
  addEventListener(ev, fn) {{ (listeners.doc[ev] ||= []).push(fn); }},
}};
{docs_js}
(listeners.doc.DOMContentLoaded || []).forEach((fn) => fn());
if (attrs["data-theme"] !== "light") throw new Error("expected OS light initial theme, got " + attrs["data-theme"]);
if (themeBtn.textContent !== "Theme: Light") throw new Error("unexpected button label: " + themeBtn.textContent);
themeBtn.click();
if (attrs["data-theme"] !== "dark") throw new Error("expected dark after click, got " + attrs["data-theme"]);
if (store["cs16_portal_theme"] !== "dark") throw new Error("expected persisted dark theme");
themeBtn.click();
if (attrs["data-theme"] !== "light") throw new Error("expected light after second click, got " + attrs["data-theme"]);
if (store["cs16_portal_theme"] !== "light") throw new Error("expected persisted light theme");
console.log("GAP-211 NODE OK");
"#
    );
    let script_path = out.join("gap_211_theme_test.mjs");
    fs::write(&script_path, &js_test).expect("write gap_211 node test script");
    let output = Command::new("node")
        .arg(&script_path)
        .output()
        .expect("run node for GAP-211 theme toggle verification");
    assert!(
        output.status.success(),
        "Node theme toggle verification failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("GAP-211 NODE OK"));

    let _ = fs::remove_dir_all(&out);
}

#[test]
fn gap_215_hook_arg_str_docs_drawer_esc_and_deployment_flags_are_accurate() {
    let root = workspace_root();
    let out = fresh_temp_dir("gap215_docs");

    docs_gen::generate_docs_portal_with_root(&root, &out).expect("generate docs portal");
    let hooks_html = fs::read_to_string(out.join("docs/hooks.html")).expect("read hooks.html");
    let docs_js = fs::read_to_string(out.join("docs/docs.js")).expect("read docs.js");

    // 1. Hook cards must match cs-mod-host str_args = [cmd, argv[1], argv.join(" ")].
    assert!(
        hooks_html.contains("arg_str(1) / ev.arg1") && hooks_html.contains("arg_str(2) / ev.args"),
        "hooks.html must document arg_str(1)/ev.arg1 (first arg) and arg_str(2)/ev.args (full line)"
    );
    assert!(
        !hooks_html.contains("Trailing command arguments")
            && !hooks_html.contains("Client name or IP address"),
        "hooks.html still contains stale arg_str descriptions"
    );
    assert!(
        hooks_html.contains("arg_str(0) / ev.name"),
        "ClientConnect hook card must document arg_str(0) / ev.name"
    );

    // 2. Drawer Esc and outside-click handlers must close #portal-sidebar when executed in Node.js.
    let js_test = format!(
        r#"
const docListeners = {{}};
const makeClasses = () => {{
  const set = new Set();
  return {{
    add(c) {{ set.add(c); }},
    remove(c) {{ set.delete(c); }},
    contains(c) {{ return set.has(c); }},
    toggle(c, force) {{
      if (force === undefined) {{ if (set.has(c)) {{ set.delete(c); return false; }} set.add(c); return true; }}
      if (force) set.add(c); else set.delete(c);
      return !!force;
    }},
  }};
}};
const btnListeners = {{}};
const sidebarListeners = {{}};
const outsideEl = {{ closest() {{ return null; }} }};
const drawerBtn = {{
  attrs: {{}},
  focused: false,
  setAttribute(k, v) {{ this.attrs[k] = v; }},
  focus() {{ this.focused = true; }},
  contains(t) {{ return t === drawerBtn; }},
  addEventListener(ev, fn) {{ (btnListeners[ev] ||= []).push(fn); }},
  click() {{ (btnListeners.click || []).forEach((fn) => fn({{ stopPropagation() {{}}, target: drawerBtn }})); }},
}};
const sidebar = {{
  classList: makeClasses(),
  contains(t) {{ return t === sidebar; }},
  addEventListener(ev, fn) {{ (sidebarListeners[ev] ||= []).push(fn); }},
}};
globalThis.localStorage = {{ getItem() {{ return null; }}, setItem() {{}} }};
globalThis.window = globalThis;
globalThis.location = {{ origin: "http://localhost", pathname: "/docs/", hash: "" }};
globalThis.addEventListener = () => {{}};
globalThis.document = {{
  documentElement: {{ setAttribute() {{}}, getAttribute() {{ return "dark"; }} }},
  getElementById(id) {{
    if (id === "btn-toggle-drawer") return drawerBtn;
    if (id === "portal-sidebar") return sidebar;
    return null;
  }},
  querySelectorAll() {{ return []; }},
  addEventListener(ev, fn) {{ (docListeners[ev] ||= []).push(fn); }},
}};
{docs_js}
(docListeners.DOMContentLoaded || []).forEach((fn) => fn());
if (sidebar.classList.contains("open")) throw new Error("drawer should start closed");

// Open drawer via button, then close via Escape key.
drawerBtn.click();
if (!sidebar.classList.contains("open") || drawerBtn.attrs["aria-expanded"] !== "true") {{
  throw new Error("drawer failed to open");
}}
(docListeners.keydown || []).forEach((fn) => fn({{ key: "Escape", target: {{}} }}));
if (sidebar.classList.contains("open") || drawerBtn.attrs["aria-expanded"] !== "false") {{
  throw new Error("Escape did not close drawer");
}}

// Re-open drawer, then close via outside click.
drawerBtn.click();
if (!sidebar.classList.contains("open")) throw new Error("drawer failed to reopen");
(docListeners.click || []).forEach((fn) => fn({{ target: outsideEl }}));
if (sidebar.classList.contains("open")) throw new Error("outside click did not close drawer");
console.log("GAP-215 DRAWER OK");
"#
    );
    let script_path = out.join("gap_215_drawer_test.mjs");
    fs::write(&script_path, &js_test).expect("write gap_215 node test script");
    let output = Command::new("node")
        .arg(&script_path)
        .output()
        .expect("run node for GAP-215 drawer verification");
    assert!(
        output.status.success(),
        "Node drawer Esc/outside-click verification failed:\nstdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("GAP-215 DRAWER OK"));

    // 3. docs/DEPLOYMENT.md must document all cs-server CLI & HTTP flags.
    let deployment_md =
        fs::read_to_string(root.join("docs/DEPLOYMENT.md")).expect("read docs/DEPLOYMENT.md");
    for flag in [
        "--admin",
        "--plugins-toml",
        "--webtransport-port",
        "--wt-cert",
        "--wt-key",
        "--import-amxx",
        "--out-dir",
        "--embed-web",
        "--sys-ticrate",
        "--demo",
        "--replay-rounds",
        "--walk-game",
        "--relay-no-rcon",
        "-pingboost",
        "-game",
        "-nomaster",
        "-insecure",
        "/api/server-info",
        "/api/mods",
    ] {
        assert!(
            deployment_md.contains(flag),
            "docs/DEPLOYMENT.md missing documented flag/endpoint `{flag}`"
        );
    }

    let _ = fs::remove_dir_all(&out);
}
