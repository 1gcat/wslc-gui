mod icons;
mod manifest;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::icons::{generate_all_icons, render_svg_png};
use crate::manifest::{ReleaseAssetInput, ReleaseManifestInput, build_release_manifest, sha256_file};

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(cmd) = args.first().map(String::as_str) else {
        print_usage();
        bail!("missing subcommand");
    };

    match cmd {
        "icons" => run_icons(&args[1..]),
        "preview-svg" => run_preview_svg(&args[1..]),
        "manifest" => run_manifest(&args[1..]),
        "-h" | "--help" | "help" => {
            print_usage();
            Ok(())
        }
        other => {
            print_usage();
            bail!("unknown subcommand '{other}'");
        }
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives directly under workspace root")
        .to_path_buf()
}

fn run_icons(args: &[String]) -> Result<()> {
    let root = repo_root();
    let mut assets_dir = root.join("assets");
    let mut out_dir = assets_dir.join("generated");

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--assets" => {
                assets_dir = PathBuf::from(next_value(args, &mut i, "--assets")?);
            }
            "--out" => {
                out_dir = PathBuf::from(next_value(args, &mut i, "--out")?);
            }
            other => bail!("unknown flag for `icons`: {other}"),
        }
        i += 1;
    }

    let generated = generate_all_icons(&assets_dir, &out_dir)?;
    println!("Generated icons:");
    println!("  {}", generated.app_ico.display());
    for p in [
        generated.tray_healthy,
        generated.tray_attention,
        generated.tray_error,
        generated.tray_idle,
        generated.tray_healthy_rgba,
        generated.tray_attention_rgba,
        generated.tray_error_rgba,
        generated.tray_idle_rgba,
    ] {
        println!("  {}", p.display());
    }
    Ok(())
}

fn run_preview_svg(args: &[String]) -> Result<()> {
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut size: u32 = 256;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--in" => input = Some(PathBuf::from(next_value(args, &mut i, "--in")?)),
            "--out" => output = Some(PathBuf::from(next_value(args, &mut i, "--out")?)),
            "--size" => {
                let raw = next_value(args, &mut i, "--size")?;
                size = raw.parse().with_context(|| format!("invalid --size '{raw}'"))?;
            }
            other => bail!("unknown flag for `preview-svg`: {other}"),
        }
        i += 1;
    }

    let input = input.context("missing --in <svg>")?;
    let output = output.context("missing --out <png>")?;
    render_svg_png(&input, size, &output)
}

fn run_manifest(args: &[String]) -> Result<()> {
    let mut version: Option<String> = None;
    let mut tag_name: Option<String> = None;
    let mut prerelease = false;
    let mut published_at: Option<String> = None;
    let mut release_url: Option<String> = None;
    let mut notes = String::new();
    let mut out_path: Option<PathBuf> = None;
    let mut assets = Vec::new();

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--version" => version = Some(next_value(args, &mut i, "--version")?.to_string()),
            "--tag" => tag_name = Some(next_value(args, &mut i, "--tag")?.to_string()),
            "--prerelease" => prerelease = true,
            "--published-at" => {
                published_at = Some(next_value(args, &mut i, "--published-at")?.to_string());
            }
            "--release-url" => {
                release_url = Some(next_value(args, &mut i, "--release-url")?.to_string());
            }
            "--notes" => notes = next_value(args, &mut i, "--notes")?.to_string(),
            "--notes-file" => {
                let p = next_value(args, &mut i, "--notes-file")?;
                notes = fs::read_to_string(p)
                    .with_context(|| format!("failed to read notes file {p}"))?;
            }
            "--asset" => {
                let spec = next_value(args, &mut i, "--asset")?;
                assets.push(parse_asset_spec(spec)?);
            }
            "--out" => out_path = Some(PathBuf::from(next_value(args, &mut i, "--out")?)),
            other => bail!("unknown flag for `manifest`: {other}"),
        }
        i += 1;
    }

    let version = version.context("missing --version")?;
    let tag_name = tag_name.unwrap_or_else(|| format!("v{version}"));
    let published_at = published_at.context("missing --published-at")?;
    let release_url = release_url.context("missing --release-url")?;

    let json = build_release_manifest(ReleaseManifestInput {
        version,
        tag_name,
        prerelease,
        published_at,
        release_url,
        notes,
        assets,
    })?;

    if let Some(out) = out_path {
        if let Some(parent) = out.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        fs::write(&out, &json).with_context(|| format!("failed to write {}", out.display()))?;
        println!("Wrote manifest: {}", out.display());
    } else {
        print!("{json}");
    }
    Ok(())
}

fn parse_asset_spec(spec: &str) -> Result<ReleaseAssetInput> {
    // Format: <key>=<local_path>@<https_url>
    let (key, rest) = spec
        .split_once('=')
        .with_context(|| format!("invalid --asset '{spec}': expected <key>=<path>@<url>"))?;
    let (path_str, url) = rest
        .split_once('@')
        .with_context(|| format!("invalid --asset '{spec}': expected <key>=<path>@<url>"))?;
    let path = Path::new(path_str);
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .with_context(|| format!("invalid asset filename in '{path_str}'"))?
        .to_string();
    let (size, sha256) = sha256_file(path)?;
    Ok(ReleaseAssetInput {
        key: key.to_string(),
        name,
        url: url.to_string(),
        size,
        sha256,
    })
}

fn next_value<'a>(args: &'a [String], index: &mut usize, flag: &str) -> Result<&'a str> {
    *index += 1;
    args.get(*index)
        .map(String::as_str)
        .with_context(|| format!("missing value for {flag}"))
}

fn print_usage() {
    eprintln!("Usage:");
    eprintln!("  cargo run --manifest-path xtask/Cargo.toml -- icons [--assets <dir>] [--out <dir>]");
    eprintln!(
        "  cargo run --manifest-path xtask/Cargo.toml -- preview-svg --in <svg> --out <png> [--size <px>]"
    );
    eprintln!(
        "  cargo run --manifest-path xtask/Cargo.toml -- manifest --version <ver> [--tag <tag>] --published-at <rfc3339> --release-url <url> [--notes <text> | --notes-file <path>] [--prerelease] --asset <key>=<path>@<url> [--out <file>]"
    );
}
