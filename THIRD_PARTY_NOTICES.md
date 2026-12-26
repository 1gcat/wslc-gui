# Third-Party Notices

`wslc-gui` is licensed under the **MIT + No Capture License (MITNC-1.1)** (`SPDX-License-Identifier: LicenseRef-MITNC-1.1`). See [LICENSE](LICENSE) for full terms.

## Brand & Artwork

All brand marks (`assets/logo.svg`, `assets/logo-dark.svg`, `assets/tray-glyph.svg`) and generated icon artifacts (`assets/generated/*`) are original clean-room artwork created for `wslc-gui`.

## Reference Projects

The design of `wslc-gui` draws high-level UX, workflow, and architectural inspiration from the following projects. No GPLv3 code, strings, icons, or assets are copied.

- [`wslcc`](https://github.com/iwvw/wslcc) — MIT License (tray mini panel, favicon concept, idle-VM safeguard)
- [`lazywslc`](https://github.com/craigloewen-msft/lazywslc) — MIT License (CPU/memory sparklines, tolerant JSON decoding patterns)
- [`wslcontainerdesktop`](https://github.com/mhackermsft/wslcontainerdesktop) — GPLv3 (high-level UX and architecture inspiration only; clean-room implementation)
- [`WSLc-remote`](https://github.com/craigloewen-msft/WSLc-remote) — MIT License (`wslc-remote` interoperability and `wslcr_*` NFS volume protection)
- [`Hare`](https://github.com/1gcat/Hare) — MITNC-1.0 (static `latest.json` updater architecture and workspace discipline)

## Third-Party Rust Crates

`wslc-gui` relies on the following open-source Rust crates (each distributed under its respective license on [crates.io](https://crates.io)):

- **UI & Testing**: `cpui`, `cpui-test`
- **Async & Concurrency**: `async-trait`, `tokio`, `tokio-util`, `futures-util`, `parking_lot`
- **Logging & Diagnostics**: `tracing`, `tracing-subscriber`, `tracing-appender`
- **Error Handling**: `thiserror`, `anyhow`
- **Serialization & Config**: `serde`, `serde_json`, `toml`, `yaml-rust2`
- **Time & Parsing**: `chrono`, `semver`, `shlex`, `regex`
- **HTTP & Integrity**: `reqwest`, `sha2`, `url`
- **Windows Integration**: `tray-icon`, `muda`, `directories`, `open`, `windows-sys`, `winrt-toast-reborn`
- **Testing**: `tempfile`
- **Asset Pipeline (standalone `xtask`)**: `resvg`, `tiny-skia`, `ico`

Full transitive dependency license inventories can be generated from `Cargo.lock` using `cargo-about` or `cargo-license`.
