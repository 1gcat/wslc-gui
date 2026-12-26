<a id="top"></a>

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="assets/logo.svg" />
  <img src="assets/logo.svg" width="96" height="96" alt="wslc-gui logo" />
</picture>

<h1>wslc-gui</h1>

<p><strong>A lightweight, version-agnostic native Windows desktop GUI for Microsoft <code>wslc</code> — crafted in Rust with <a href="https://cpui.io">cpui</a>.</strong></p>

<p>
  <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
</p>

<p>
  <a href="https://github.com/1gcat/wslc-gui/actions/workflows/ci.yml"><img src="https://github.com/1gcat/wslc-gui/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="https://github.com/1gcat/wslc-gui/releases/latest"><img src="https://img.shields.io/github/v/release/1gcat/wslc-gui?style=flat&logo=github&label=Release&color=0284C7" alt="Latest Release" /></a>
  <a href="https://github.com/1gcat/wslc-gui/releases"><img src="https://img.shields.io/github/downloads/1gcat/wslc-gui/total?style=flat&logo=github&label=Downloads&color=10B981" alt="Total Downloads" /></a>
  <a href="https://github.com/1gcat/wslc-gui/stargazers"><img src="https://img.shields.io/github/stars/1gcat/wslc-gui?style=flat&logo=github&label=Stars&color=F59E0B" alt="GitHub Stars" /></a>
  <a href="https://github.com/1gcat/wslc-gui/issues"><img src="https://img.shields.io/github/issues/1gcat/wslc-gui?style=flat&logo=github&label=Issues&color=6366F1" alt="GitHub Issues" /></a>
  <a href="https://github.com/1gcat/wslc-gui/commits/main"><img src="https://img.shields.io/github/last-commit/1gcat/wslc-gui?style=flat&logo=git&label=Last%20Commit&color=64748B" alt="Last Commit" /></a>
</p>

<p>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/Rust-1.101%2B-000000?style=flat&logo=rust&logoColor=white" alt="Rust 1.101+" /></a>
  <a href="https://cpui.io"><img src="https://img.shields.io/badge/UI-cpui%200.4-0EA5E9?style=flat" alt="UI cpui 0.4" /></a>
  <a href="#installation"><img src="https://img.shields.io/badge/Platform-Windows%2010%20%7C%2011-0078D4?style=flat" alt="Platform Windows 10 and 11" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MITNC--1.1-EF4444?style=flat" alt="License MITNC-1.1" /></a>
</p>

<p>
  <a href="#features">Features</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#installation">Installation</a> ·
  <a href="#quick-start">Quick Start</a> ·
  <a href="#wslc-remote-safety">wslc-remote Safety</a> ·
  <a href="#building-from-source">Building</a> ·
  <a href="#star-history">Star History</a> ·
  <a href="#acknowledgments">Acknowledgments</a> ·
  <a href="#license">License</a>
</p>

</div>

---

<div align="center">
  <img src="assets/demo-showcase.png" width="100%" alt="wslc-gui Dual-Theme Showcase — Light Containers & Compose, Dark Dashboard with live CPU sparklines, and floating Tray Mini Panel" />
  <br />
  <sub><em>Arctic Slate &amp; Precision Cyan — Light Containers &amp; Compose grouping, Dark Dashboard with live rolling telemetry, and the floating Tray Mini Panel.</em></sub>
</div>

<br />

`wslc-gui` delivers complete native desktop management for Microsoft's WSL container runtime (`wslc.exe`) without WebView, Electron, or .NET runtime overhead. It discovers CLI capabilities dynamically at runtime so `wsl --update` upgrades work smoothly without hardcoded version gates, and defends `wslc-remote` NFS-backed volumes from accidental host data loss.

## Features

- **Dashboard & Live Sparklines** — Engine health summary cards and live container CPU/memory rolling sparkline telemetry across active sessions, automatically paused when the window and mini panel are hidden or minimized.
- **Containers & Full Detail Tabs** — Combined multi-session list grouped by **Compose Project** vs **Standalone**, search/filter/sort, bulk select actions, capability-gated Run Container slide-over sheet with inline `(i)` flag help, `docker run` command importer, **Saved Run Profiles**, and full detail tabs:
  - `Logs`, `Summary`, `Stats`, `Inspect`, and `Files` (`wslc container cp` upload/download on all containers plus directory listing & text preview on running shell-enabled containers).
  - `Changes` tab strictly capability-gated on native `wslc container diff` — hidden when absent and automatically unlocked when a future `wslc` release adds it.
  - Interactive terminal launch (`exec -it`, `attach`) and container filesystem export.
- **Images & Live Pull Queue** — List (with digests when supported), live ConPTY-streamed Pull (with `--all-tags` when supported, real-time per-layer download/extract progress, cancellable queue, retry, and streaming logs in the slide-over **Background Tasks** drawer), Build (Dockerfile + context directory + build args/target/labels/no-cache/pull), Tag, Push, Save (`.tar`), Load (`.tar`), Import tarball, Inspect, Run, Remove, Prune, and bulk select.
- **Volumes** — Named & anonymous volumes with `guest`/`vhd` driver info, container usage cross-reference, `wslcr_*` NFS-share protection badge, Create, Inspect, Remove, and Prune.
- **Networks** — Built-in network protection (`bridge`/`host`/`none`), attached containers, Create (subnet, gateway, IP range, `--internal`, driver options, labels, and capability-gated `--ipv6`), Connect/Disconnect, Inspect, Remove, and Prune.
- **Endpoints** — Unified view of published ports across running containers, one-click Open HTTP / Open HTTPS / Copy `host:port`, and an opt-in non-blocking web Favicon cache.
- **Compose Orchestration** — Desktop-side Docker Compose support built on `yaml-rust2` (anchors, aliases, merge keys, `.env` and variable interpolation), topological dependency ordering, **Compatibility Review** before apply (`Supported` / `Approximated` / `Ignored` / `Blocked`), selective reconciliation on Up, lifecycle actions, and project re-adoption.
- **Activity (Events)** — Live `wslc events --format json` stream with exponential-backoff reconnect (`--since`), structured deduplication, `exec` payload scrubbing, and a persisted rolling 500-event log.
- **Registries** — Docker Hub built in plus custom registries, secure `wslc login --password-stdin` (passwords never enter argv or logs) and `logout`.
- **Multi-Session & WSL Engine** — `wslc info`, active session management (`list`, `start`, `shell`, session-scoped `terminate`, with live starting/terminating states and per-session container counts) strictly separated from danger-confirmed `wsl.exe --shutdown`, comment- and unknown-key-preserving editor for `%LOCALAPPDATA%\wslc\settings.yaml`, client-side **Registry Mirror** image-reference rewriting, and host RAM / `.wslconfig` summary.
- **Disk Usage & Cleanup Center** — Storage breakdown across images, container writable layers, and volumes; dangling images, confirmed-unused volumes, and per-category prune or Reclaim All (respecting `wslcr_*` guards).
- **Layered Error Diagnostics** — Operation failures surface concise localized toasts with one-click **View Details** opening a slide-over **Error Inspector** sheet (semantic diagnosis, actionable suggestions with Mirror/Registry quick links, executed command, scrollable raw CLI output, recent error history, and copyable reports).
- **Tray & Mini Panel** — Close-to-tray lifecycle, optional left-click floating **Tray Mini Panel** for rapid container/port actions, native right-click tray menu, and visibility-gated polling.
- **Verified Self-Updater** — Static `latest.json` CDN manifest (zero GitHub API rate limits), HTTPS-only validation, exact byte-length + SHA-256 verification, cancellable download, Inno Setup handoff for Installer builds (verified release page link for Portable builds), and a toggleable startup check (default ON, silently degrades offline).
- **i18n & Theming** — Built-in **English** (`en-US`) and **Simplified Chinese** (`zh-CN`) via `cpui` Fluent `i18n` with OS locale detection and live switching; **Light / Dark / System** themes (`Arctic Slate & Precision Cyan`) and optional compact density mode.
- **Version-Agnostic `CapabilityProbe`** — Concurrent `--help` discovery parses only canonical ASCII flags/subcommands (locale-independent), cached by `(exe_path, file_size, mtime, version_line)`, paired with tolerant forward/backward JSON decoding.

## Architecture

The workspace follows a strict acyclic downward dependency graph, keeping domain and CLI logic completely independent of UI and Win32 APIs:

```mermaid
flowchart LR
    driver["wslc-driver\nCLI & ConPTY streaming · CapabilityProbe\nTolerantCodec · RemoteBridge"]
    core["wslc-core\nStatusMonitor · ComposeEngine\nSettingsYaml · Updater · Stores"]
    platform["wslc-platform\nWin32 JobObject · SingleInstance\nTray/Menu · Toast · Installer"]
    app["app (wslc-gui)\ncpui 0.4 views · Task & Error Drawers\nMini Panel · Themes · Fluent i18n"]
    xtask["xtask (standalone)\nSVG→ICO/PNG · latest.json manifest"]

    driver --> core
    driver --> platform
    core --> platform
    driver --> app
    core --> app
    platform --> app
    xtask -. "build/release assets" .-> app
```

| Crate | Responsibility |
| :--- | :--- |
| `crates/wslc-driver` | `WslcDriver` trait, `CliWslcDriver`, `MockDriver`, `CapabilityProbe`, tolerant JSON codec, `RemoteBridge`, and `CREATE_NO_WINDOW` / ConPTY streaming process execution |
| `crates/wslc-core` | `StatusMonitor`, `ComposeEngine`, `ContainerFilesService`, `SessionSettingsStore`, `RegistryMirror`, `DiskUsageAnalyzer`, `ActivityStore`, `ProfileStore`, `RegistryStore`, `ConfigStore`, `DiagnosticsExporter`, and `UpdateManager` |
| `crates/wslc-platform` | Win32 Job Object (`KILL_ON_JOB_CLOSE`), single-instance Named Mutex, `tray-icon` + `muda` tray controller, optional WinRT toast notifications, host memory info, and Inno Setup `ShellExecuteW` handoff |
| `app` | `wslc-gui` binary: `cpui 0.4` main shell, all 12 views + container detail tabs, Background Tasks & Error Inspector drawers, floating Tray Mini Panel, themes, and embedded `en-US`/`zh-CN` Fluent locales |
| `xtask` | Excluded standalone tool for SVG-to-ICO/PNG rasterization (`icons`, `preview-svg`) and SHA-256 `latest.json` release manifest generation (`manifest`) |

## Installation

Download the latest Windows `x64` package from [GitHub Releases](https://github.com/1gcat/wslc-gui/releases/latest):

| Mode | Artifact | User Data Directory | Updates |
| :--- | :--- | :--- | :--- |
| **Installer** (recommended) | `wslc-gui-<version>-windows-x64-setup.exe` | `%LOCALAPPDATA%\wslc-gui\` | In-app download, exact size + SHA-256 check via `latest.json`, Inno Setup handoff |
| **Portable** (`--features portable`) | `wslc-gui-<version>-windows-x64-portable.zip` | `<exe_dir>\data\` | Checks `latest.json` and opens the verified HTTPS release page for manual replacement |

> [!NOTE]
> The installer defaults to per-user installation (`PrivilegesRequired=lowest`) and offers an elevation dialog if you prefer an all-users install.

## Quick Start

### Runtime Requirements

- **Windows 10 (1809+) or Windows 11** (`x64`).
- Microsoft **`wslc.exe`** installed via WSL (auto-detected on `PATH`, or configured manually under **Settings**).

### Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| <kbd>Ctrl</kbd> + <kbd>R</kbd> | Refresh snapshot across active sessions |
| <kbd>Ctrl</kbd> + <kbd>1</kbd> – <kbd>Ctrl</kbd> + <kbd>8</kbd> | Jump to Dashboard, Containers, Images, Volumes, Networks, Endpoints, Compose, or Activity |
| <kbd>Esc</kbd> | Return from Container Detail view to the Containers list |

## `wslc-remote` Safety

`wslc-gui` collaborates defensively with [`wslc-remote`](https://github.com/craigloewen-msft/WSLc-remote) when it is installed in your default or configured WSL distro:

- **Direct native routing for reads & creation**: `list`, `images`, `logs`, `stats`, `inspect`, `events`, `network`, `info`, `container run`/`create`, and `Compose Up` always invoke native `wslc.exe` directly.
- **Safe lifecycle routing**: Default-session `container start`, `container restart`, and pre-`exec` NFS share revival route through `wslc-remote` when detected, preserving containers created externally via `wslc-remote`.
- **`wslcr_*` volume protection**: Volumes prefixed with `wslcr_` display an `NFS Share (wslc-remote)` badge. Removing a `wslcr_*` volume in the default session routes through `wslc-remote` so NFS shares unmount cleanly; if `wslc-remote` is unavailable or targeting a non-default `--session`, raw deletion is blocked by default to prevent deleting host directory files. `volume prune --all` applies the same guard.
- **Configuration**: Choose `Auto` (default), `Disabled`, or a custom distro in **Settings**, or override via `WSLC_GUI_REMOTE=0` and `WSLC_GUI_REMOTE_DISTRO=<name>`.

## Building from Source

### Prerequisites

- **Rust `1.101+`** (stable MSVC toolchain on Windows; uses Rust 1.101 release `trim-paths`, `CommandExt::inherit_handles`, and stdlib APIs).
- Optional: [Inno Setup 6](https://jrsoftware.org/isinfo.php) (`iscc.exe`) for building the Windows installer.

### Commands

```powershell
# Run in development mode
cargo run -p wslc-gui

# Build release Installer binary
cargo build --release -p wslc-gui

# Build release Portable binary (stores data in <exe_dir>\data\)
cargo build --release -p wslc-gui --features portable

# Regenerate app.ico and tray icon assets from assets/*.svg
cargo run --manifest-path xtask/Cargo.toml -- icons

# Full verification suite
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --manifest-path xtask/Cargo.toml --all-targets -- -D warnings
cargo test --workspace
cargo test --manifest-path xtask/Cargo.toml
cargo check -p wslc-gui --features portable
```

## Star History

<div align="center">

<a href="https://www.star-history.com/#1gcat/wslc-gui&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=1gcat/wslc-gui&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=1gcat/wslc-gui&type=Date" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=1gcat/wslc-gui&type=Date" />
  </picture>
</a>

</div>

## Acknowledgments

### Reference Projects

- [`wslcc`](https://github.com/iwvw/wslcc) (MIT) — Tray mini panel, favicon concept, and idle-VM safeguard.
- [`lazywslc`](https://github.com/craigloewen-msft/lazywslc) (MIT) — CPU/memory sparklines and tolerant JSON decoding patterns.
- [`wslcontainerdesktop`](https://github.com/mhackermsft/wslcontainerdesktop) (GPLv3) — High-level UI/UX and architecture inspiration only (strictly clean-room; no code, strings, icons, or assets copied).
- [`WSLc-remote`](https://github.com/craigloewen-msft/WSLc-remote) (MIT) — Interoperability semantics and `wslcr_*` NFS volume protection.
- [`Hare`](https://github.com/1gcat/Hare) (`MITNC-1.0`) — Static `latest.json` self-updater architecture and workspace discipline.

### Key Open-Source Rust Crates

`cpui`, `cpui-test`, `async-trait`, `tokio`, `tokio-util`, `futures-util`, `parking_lot`, `tracing`, `tracing-subscriber`, `tracing-appender`, `thiserror`, `anyhow`, `serde`, `serde_json`, `toml`, `yaml-rust2`, `chrono`, `semver`, `shlex`, `regex`, `reqwest`, `sha2`, `url`, `tray-icon`, `muda`, `directories`, `open`, `windows-sys`, `winrt-toast-reborn`, `tempfile`, and (in standalone `xtask`) `resvg`, `tiny-skia`, `ico`.

See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for the complete attribution list.

## License

`wslc-gui` is licensed under the **MIT + No Capture License (`MITNC-1.1`)** (`SPDX-License-Identifier: LicenseRef-MITNC-1.1`, a source-available license derived from [the-shop/mitnc](https://github.com/the-shop/mitnc) — not OSI Open Source).

Grants under `MITNC-1.1` exclude Controlled Groups meeting the license's asymmetric research restriction or asymmetric VIP gating criteria (Section 2(a)); all other users receive broad MIT-style permissions subject to notice retention and flow-down. Read [LICENSE](LICENSE) for the authoritative full text and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for third-party notices.

<div align="right">

[↑ Back to top](#top)

</div>
