mod mod_cli;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use xtask::parity;

const USAGE: &str = "usage: cargo xtask parity [--dir <path>] [--min <pct>]\n       \
                     cargo xtask parity import-names <category> <file> [--dir <path>]\n       \
                     cargo xtask golden <ip:port> <name>\n       \
                     cargo xtask visual-diff [--map de_dust2] [--brightness <f32>] [--out target/visual-diff] [--reference-dir <dir>] [--resolution 1280x720] [--port 27099] [--ui none] [--build]\n       \
                     cargo xtask bench [--suite all|server|delta|client|gpu] [--gpu] [--ticks <n>] [--players <1..=32>] [--map <name>] [--gamedir <path>] [--stub] [--json]\n       \
                     cargo xtask web-build|build-web [--out <dir>] [--release]\n       \
                     cargo xtask docs-build|build-docs [--out <dir>]\n       \
                     cargo xtask mod new <id> --lang rust|cpp|go|py [--dir <parent>] [--name <title>] [--side server|client|both]\n       \
                     cargo xtask mod build [dir] [--out <dir>]\n       \
                     cargo xtask mod replay <dump.json> [--mod-path <override>] [--json]\n       \
                     cargo xtask mod-build [--out <dir>]\n       \
                     cargo xtask import-amxx <cstrike_or_amxmodx_dir> [--out-dir <dir>]";

const DEFAULT_DIR: &str = "docs/parity";
const DEFAULT_WEB_OUT: &str = "dist/web";

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("parity") => {
            let mut args = args.peekable();
            let result = if args.peek().map(String::as_str) == Some("import-names") {
                args.next();
                run_import_names(args)
            } else {
                run_parity(args)
            };
            match result {
                Ok(code) => code,
                Err(msg) => {
                    eprintln!("error: {msg}");
                    ExitCode::from(2)
                }
            }
        }
        Some("golden") => match run_golden(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        Some("web-build" | "build-web") => match run_web_build(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        Some("docs-build" | "build-docs") => match run_docs_build(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        Some("mod") => match mod_cli::run_mod_cli(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        Some("mod-build") => match mod_cli::run_mod_build_alias(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        Some("import-amxx") => match run_import_amxx(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        Some("visual-diff") => match xtask::visual_diff::run_visual_diff(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        Some("bench") => match xtask::bench::run_bench(args) {
            Ok(code) => code,
            Err(msg) => {
                eprintln!("error: {msg}");
                ExitCode::from(2)
            }
        },
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Stages `web/`, builds `cs-web` for `wasm32-unknown-unknown`, and emits JS bindings with `wasm-bindgen`.
fn run_web_build(mut args: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let mut out_dir = PathBuf::from(DEFAULT_WEB_OUT);
    let mut release = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out_dir = args.next().ok_or("--out needs a value")?.into(),
            "--release" => release = true,
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }

    let pkg_dir = out_dir.join("pkg");
    let icons_dir = out_dir.join("icons");
    std::fs::create_dir_all(&pkg_dir).map_err(|e| io_error(&pkg_dir, &e))?;
    std::fs::create_dir_all(&icons_dir).map_err(|e| io_error(&icons_dir, &e))?;

    let static_files = [
        "index.html",
        "admin.html",
        "app.js",
        "admin.js",
        "vfs_loader.js",
        "transport.js",
        "input.js",
        "audio.js",
        "sw.js",
        "manifest.webmanifest",
        "favicon.ico",
    ];
    let icon_files = [
        "icon-512.png",
        "icon-192.png",
        "apple-touch-icon.png",
        "favicon-32.png",
    ];
    let web_src = Path::new("web");
    for file in static_files {
        let src = web_src.join(file);
        let dst = out_dir.join(file);
        std::fs::copy(&src, &dst).map_err(|e| io_error(&src, &e))?;
    }
    for file in icon_files {
        let src = web_src.join("icons").join(file);
        let dst = icons_dir.join(file);
        std::fs::copy(&src, &dst).map_err(|e| io_error(&src, &e))?;
    }
    let subdir_files = xtask::mods_hub_gen::copy_web_subdirs(web_src, &out_dir)?;
    if subdir_files > 0 {
        println!(
            "Copied {subdir_files} extra web subdirectory files (e.g. playground/) into {}",
            out_dir.display()
        );
    }

    let docs_stats = xtask::docs_gen::generate_docs_portal(&out_dir)?;
    let mods_stats = xtask::mods_hub_gen::generate_mods_hub(&out_dir)?;
    println!(
        "Generated /docs/ ({} pages, {} hooks, {} API methods, {} CVars, {} AMXX natives, {} search entries) & /mods/ ({} plugins) in {}",
        docs_stats.pages,
        docs_stats.hooks,
        docs_stats.api_methods,
        docs_stats.cvars,
        docs_stats.amxx_natives,
        docs_stats.search_entries,
        mods_stats.total_plugins,
        out_dir.display(),
    );

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut build_cmd = std::process::Command::new(cargo);
    build_cmd.args([
        "build",
        "--target",
        "wasm32-unknown-unknown",
        "-p",
        "cs-web",
    ]);
    if release {
        build_cmd.arg("--release");
    }
    let status = build_cmd
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if !status.success() {
        return Ok(ExitCode::FAILURE);
    }

    let profile_dir = if release { "release" } else { "debug" };
    let wasm_path = PathBuf::from("target/wasm32-unknown-unknown")
        .join(profile_dir)
        .join("cs-web.wasm");
    if !wasm_path.exists() {
        return Err(format!(
            "expected built wasm binary missing: {}",
            wasm_path.display()
        ));
    }

    let bindgen = std::process::Command::new("wasm-bindgen")
        .arg("--target")
        .arg("web")
        .arg("--out-dir")
        .arg(&pkg_dir)
        .arg("--out-name")
        .arg("cs_web")
        .arg(&wasm_path)
        .status();

    match bindgen {
        Ok(st) if st.success() => {
            println!("Web bundle written to {}", out_dir.display());
            Ok(ExitCode::SUCCESS)
        }
        Ok(st) => Err(format!("wasm-bindgen exited with {st}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let raw_dst = pkg_dir.join("cs_web_raw.wasm");
            std::fs::copy(&wasm_path, &raw_dst).map_err(|err| io_error(&raw_dst, &err))?;
            println!(
                "Staged {} and raw {}; install wasm-bindgen-cli (`cargo install wasm-bindgen-cli`) and re-run `cargo xtask web-build` to emit pkg/cs_web.js",
                out_dir.display(),
                raw_dst.display()
            );
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => Err(format!("failed to invoke wasm-bindgen: {e}")),
    }
}

/// Generates only the static `/docs/` Developer Portal and `/mods/` Plugin Hub into `--out`.
fn run_docs_build(mut args: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let mut out_dir = PathBuf::from(DEFAULT_WEB_OUT);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out" => out_dir = args.next().ok_or("--out needs a value")?.into(),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }
    std::fs::create_dir_all(&out_dir).map_err(|e| io_error(&out_dir, &e))?;
    let docs_stats = xtask::docs_gen::generate_docs_portal(&out_dir)?;
    let mods_stats = xtask::mods_hub_gen::generate_mods_hub(&out_dir)?;
    println!(
        "Generated /docs/ ({} pages, {} hooks, {} API methods, {} CVars, {} AMXX natives, {} search entries) & /mods/ ({} plugins) in {}",
        docs_stats.pages,
        docs_stats.hooks,
        docs_stats.api_methods,
        docs_stats.cvars,
        docs_stats.amxx_natives,
        docs_stats.search_entries,
        mods_stats.total_plugins,
        out_dir.display(),
    );
    Ok(ExitCode::SUCCESS)
}

/// Records a golden capture: runs `cs-probe` against `<ip:port>` for 30 s, walking, and writes
/// `$CS16_GOLDEN_DIR/<name>.cs48cap`.
fn run_golden(args: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let positional: Vec<String> = args.collect();
    let [server, name] = positional.as_slice() else {
        return Err(format!("golden needs <ip:port> <name>\n{USAGE}"));
    };
    if name.is_empty() || name.contains(['/', '\\']) {
        return Err(format!("invalid capture name `{name}`"));
    }
    let dir = std::env::var_os("CS16_GOLDEN_DIR").ok_or(
        "CS16_GOLDEN_DIR is not set; point it at the directory that holds golden captures",
    )?;
    let capture = PathBuf::from(dir).join(format!("{name}.cs48cap"));

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = std::process::Command::new(cargo)
        .args([
            "run",
            "--release",
            "-p",
            "cs-probe",
            "--",
            "--connect",
            server,
        ])
        .arg("--capture")
        .arg(&capture)
        .args(["--seconds", "30", "--walk"])
        .status()
        .map_err(|e| format!("cannot run cargo: {e}"))?;
    if status.success() {
        println!("capture written to {}", capture.display());
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

fn run_parity(mut args: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let mut dir = PathBuf::from(DEFAULT_DIR);
    let mut min: Option<f64> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = args.next().ok_or("--dir needs a value")?.into(),
            "--min" => min = Some(parse_min(&args.next().ok_or("--min needs a value")?)?),
            other => return Err(format!("unknown argument `{other}`\n{USAGE}")),
        }
    }

    let (categories, weights) = parity::load_dir(&dir).map_err(|e| e.to_string())?;
    let report = parity::score(&categories, &weights);

    for c in &report.categories {
        println!(
            "{:<20} weight {:>3}  total {:>4}  implemented {:>4}  tested {:>4}  verified {:>4}",
            c.name, c.weight, c.total, c.implemented, c.tested, c.verified
        );
    }
    println!(
        "TOTAL verified: {:.1}%  tested: {:.1}%  implemented: {:.1}%",
        report.verified_pct, report.tested_pct, report.implemented_pct
    );

    match min {
        Some(min) if report.verified_pct < min => {
            eprintln!(
                "verified {:.1}% is below the minimum {min:.1}%",
                report.verified_pct
            );
            Ok(ExitCode::FAILURE)
        }
        _ => Ok(ExitCode::SUCCESS),
    }
}

/// Parses the `--min` percentage; non-finite values (`nan`, `inf`) would make
/// the gate meaningless and are rejected.
fn parse_min(value: &str) -> Result<f64, String> {
    match value.parse::<f64>() {
        Ok(min) if min.is_finite() => Ok(min),
        _ => Err(format!("--min: not a finite number: {value}\n{USAGE}")),
    }
}

fn run_import_names(mut args: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let mut dir = PathBuf::from(DEFAULT_DIR);
    let mut positional = Vec::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = args.next().ok_or("--dir needs a value")?.into(),
            _ => positional.push(arg),
        }
    }
    let [category, dump_file] = positional.as_slice() else {
        return Err(format!("import-names needs <category> <file>\n{USAGE}"));
    };
    if category.is_empty() || category.contains(['/', '\\', '.']) {
        return Err(format!("invalid category name `{category}`"));
    }

    let registry_path = dir.join(format!("{category}.toml"));
    let registry_text = match std::fs::read_to_string(&registry_path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(io_error(&registry_path, &e)),
    };
    let existing = parity::parse_category(category, &registry_text).map_err(|e| e.to_string())?;
    let before = existing.items.len();

    let dump_text =
        std::fs::read_to_string(dump_file).map_err(|e| io_error(Path::new(dump_file), &e))?;
    let updated = parity::import_names(existing, &dump_text);
    std::fs::write(&registry_path, parity::category_to_toml(&updated))
        .map_err(|e| io_error(&registry_path, &e))?;

    println!(
        "{}: {} items ({} added)",
        registry_path.display(),
        updated.items.len(),
        updated.items.len() - before
    );
    Ok(ExitCode::SUCCESS)
}

fn run_import_amxx(mut args: impl Iterator<Item = String>) -> Result<ExitCode, String> {
    let mut src: Option<PathBuf> = None;
    let mut out_dir = PathBuf::from(".");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--out-dir" | "--out" => {
                out_dir = PathBuf::from(args.next().ok_or("--out-dir needs a value")?);
            }
            other if other.starts_with('-') => {
                return Err(format!("unknown argument `{other}`\n{USAGE}"));
            }
            pos => {
                if src.is_some() {
                    return Err(format!("unexpected positional argument `{pos}`\n{USAGE}"));
                }
                src = Some(PathBuf::from(pos));
            }
        }
    }
    let src =
        src.ok_or_else(|| format!("import-amxx requires <cstrike_or_amxmodx_dir>\n{USAGE}"))?;
    let report = cs_mod_host::amxx_import::import_amxx_dir(&src, &out_dir)
        .map_err(|e| format!("AMXX migration failed: {e}"))?;
    print!("{}", report.summary());
    Ok(ExitCode::SUCCESS)
}

fn io_error(path: &Path, e: &std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

#[cfg(test)]
mod tests {
    use super::parse_min;

    #[test]
    fn min_rejects_non_finite_values() {
        for value in ["nan", "NaN", "inf", "-inf", "infinity"] {
            assert!(parse_min(value).is_err(), "{value} accepted");
        }
        assert!(parse_min("abc").is_err());
        assert_eq!(parse_min("12.5"), Ok(12.5));
    }
}
