<a id="top"></a>

<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/logo-dark.svg" />
  <source media="(prefers-color-scheme: light)" srcset="assets/logo.svg" />
  <img src="assets/logo.svg" width="96" height="96" alt="wslc-gui logo" />
</picture>

<h1>wslc-gui</h1>

<p><strong>轻量、版本无关的微软 <code>wslc</code> 原生 Windows 桌面管理器 —— 基于 Rust 与 <a href="https://cpui.io">cpui</a> 构建。</strong></p>

<p>
  <a href="README.md">English</a> · <strong>简体中文</strong>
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
  <a href="#features">功能特性</a> ·
  <a href="#architecture">架构设计</a> ·
  <a href="#installation">安装方式</a> ·
  <a href="#quick-start">快速上手</a> ·
  <a href="#wslc-remote-safety">wslc-remote 安全</a> ·
  <a href="#building-from-source">从源码构建</a> ·
  <a href="#star-history">Star History</a> ·
  <a href="#acknowledgments">致谢</a> ·
  <a href="#license">许可证</a>
</p>

</div>

---

<div align="center">
  <img src="assets/demo-showcase.png" width="100%" alt="wslc-gui 双主题界面展示 —— 浅色容器与 Compose 分组视图、深色实时遥测仪表盘与悬浮托盘迷你面板" />
  <br />
  <sub><em>Arctic Slate &amp; Precision Cyan 视觉体系 —— 浅色容器与 Compose 编排视图、深色实时 Sparkline 仪表盘与悬浮托盘迷你面板。</em></sub>
</div>

<br />

`wslc-gui` 为微软 WSL 原生容器运行时（`wslc.exe`）提供完整的桌面管理体验，零 WebView、零 Electron、零 .NET 运行时依赖。软件在运行时动态探测 CLI 能力，不硬编码 `wslc` 版本号，平滑适配 `wsl --update` 升级；同时对 `wslc-remote` NFS 共享卷提供防御式保护，避免误删宿主机文件。

<a id="features"></a>

## 功能特性

- **仪表盘与实时迷你趋势图** — 展示活跃会话引擎健康状态汇总卡片与容器 CPU/内存滚动 Sparkline；当主窗口与托盘迷你面板均隐藏或最小化时自动暂停高频采集。
- **容器与完整详情标签页** — 多会话合并列表，按 **Compose 项目** 与 **独立容器** 分组，支持搜索/筛选/排序、批量勾选操作、按能力动态启用的 Run 侧边抽屉（含 `(i)` 参数说明）、`docker run` 命令导入、**运行配置模板（Saved Run Profiles）** 以及完整详情页：
  - `Logs`、`Summary`、`Stats`、`Inspect` 与 `Files`（所有容器均支持 `wslc container cp` 上传下载，运行中且带 Shell 的容器支持目录浏览与文本预览）。
  - `Changes` 标签页严格基于原生 `wslc container diff` 能力探测门控，当前版本无此子命令时隐藏，未来 `wslc` 新增后自动解锁。
  - 交互式终端（`exec -it`、`attach`）及文件系统导出。
- **镜像管理与实时拉取队列** — 列表（支持时显示摘要）、基于 ConPTY 实时流式输出的拉取（支持时带 `--all-tags`，通过侧边 **后台任务** 抽屉实时展示分层下载/解压进度、流式日志、取消队列与失败重试）、构建（Dockerfile + 上下文目录 + 构建参数/目标/标签/no-cache/pull）、打标签、推送、保存（`.tar`）、加载（`.tar`）、导入 tarball、Inspect、运行、删除、清理及批量操作。
- **卷管理** — 命名与匿名卷管理、`guest`/`vhd` 驱动展示、容器引用交叉分析、`wslcr_*` NFS 共享保护徽标、创建、Inspect、删除与清理。
- **网络管理** — 内置网络保护（`bridge`/`host`/`none`）、已连接容器视图、创建（子网/网关/IP 范围/`--internal`/驱动选项/标签及按能力门控的 `--ipv6`）、连接/断开、Inspect、删除与清理。
- **端点（Endpoints）** — 汇总运行中容器的全部发布端口，支持一键打开 HTTP / HTTPS、复制 `host:port`，以及可选的非阻塞网站 Favicon 缓存。
- **Compose 编排** — 基于 `yaml-rust2` 的桌面端 Docker Compose 支持（锚点、别名、合并键、`.env` 与变量插值）、拓扑依赖排序、应用前 **兼容性审查**（`Supported` / `Approximated` / `Ignored` / `Blocked`）、Up 选择性变更对账、生命周期操作及启动时项目重接管。
- **活动日志（Activity）** — 实时订阅 `wslc events --format json` 事件流，支持指数退避重连（`--since`）、结构化去重、`exec` 命令参数脱敏与 500 条滚动持久化历史。
- **镜像仓库（Registries）** — 内置 Docker Hub 并支持自定义仓库，安全使用 `wslc login --password-stdin`（密码绝不进入命令行参数或日志）与 `logout`。
- **多会话与 WSL 引擎** — 提供 `wslc info`、会话列表/启动/Shell/会话级终止（展示启动中/终止中实时状态与各会话容器计数，与高风险需二次确认的 `wsl.exe --shutdown` 严格隔离）、保留注释与未知字段的 `%LOCALAPPDATA%\wslc\settings.yaml` 编辑器、客户端侧 **Registry Mirror** 镜像地址重写助手，以及宿主机内存 / `.wslconfig` 摘要。
- **磁盘占用与清理中心** — 汇总镜像、容器可写层及卷占用空间，识别悬空镜像与确认未使用的卷，支持分类清理或一键回收（遵循 `wslcr_*` 安全规则）。
- **分层错误诊断** — 操作失败时展示精简本地化 Toast，一键点击 **查看详情** 打开侧边 **错误诊断抽屉**（语义化归因、带镜像加速/仓库快捷跳转的排查建议、已执行命令、可滚动原始 CLI 输出、近期错误历史与一键复制报告）。
- **系统托盘与迷你面板** — 支持关闭最小化到托盘、左键可选弹出 **Tray Mini Panel** 快速启停容器/打开端口、原生右键托盘菜单及基于可见性的轮询门控。
- **已验证的自更新器** — 使用静态 `latest.json` CDN 清单（不消耗 GitHub API 速率限制），强制 HTTPS 校验、精确字节数与 SHA-256 校验、支持取消下载；Installer 版自动交接 Inno Setup 安装，Portable 版跳转已校验的 HTTPS 发布页；启动自动检查默认开启，可随时关闭且离线静默降级。
- **多语言与主题** — 基于 `cpui` Fluent `i18n` 内置 **English**（`en-US`）与 **简体中文**（`zh-CN`），自动跟随系统语言并支持运行时热切换；支持 **浅色 / 深色 / 跟随系统**（`Arctic Slate & Precision Cyan` 配色）及可选紧凑密度模式。
- **版本无关 `CapabilityProbe`** — 并发执行 `--help` 仅提取规范 ASCII 参数/子命令（语言无关），按 `(exe_path, file_size, mtime, version_line)` 缓存，并配合前后向容错 JSON 解码。

<a id="architecture"></a>

## 架构设计

工作区采用严格无环的单向依赖图，核心领域逻辑与 CLI 驱动完全独立于界面层与 Win32 API：

```mermaid
flowchart LR
    driver["wslc-driver\nCLI 与 ConPTY 流式执行 · CapabilityProbe\nTolerantCodec · RemoteBridge"]
    core["wslc-core\nStatusMonitor · ComposeEngine\nSettingsYaml · 更新器 · 存储"]
    platform["wslc-platform\nWin32 JobObject · 单实例\n托盘/菜单 · Toast · 安装器"]
    app["app (wslc-gui)\ncpui 0.4 视图 · 任务与诊断抽屉\n迷你面板 · 主题 · Fluent 多语言"]
    xtask["xtask (独立工具)\nSVG→ICO/PNG · latest.json 清单"]

    driver --> core
    driver --> platform
    core --> platform
    driver --> app
    core --> app
    platform --> app
    xtask -. "构建/发布资产" .-> app
```

| Crate | 职责 |
| :--- | :--- |
| `crates/wslc-driver` | `WslcDriver` trait、`CliWslcDriver`、`MockDriver`、`CapabilityProbe`、容错 JSON 解码、`RemoteBridge` 与 `CREATE_NO_WINDOW` / ConPTY 流式进程执行 |
| `crates/wslc-core` | `StatusMonitor`、`ComposeEngine`、`ContainerFilesService`、`SessionSettingsStore`、`RegistryMirror`、`DiskUsageAnalyzer`、`ActivityStore`、`ProfileStore`、`RegistryStore`、`ConfigStore`、`DiagnosticsExporter` 与 `UpdateManager` |
| `crates/wslc-platform` | Win32 Job Object（`KILL_ON_JOB_CLOSE`）、单实例命名互斥量、`tray-icon` + `muda` 托盘控制器、可选 WinRT Toast 通知、宿主机内存信息与 Inno Setup `ShellExecuteW` 拉起 |
| `app` | `wslc-gui` 可执行程序：`cpui 0.4` 主框架、全部 12 个视图与容器详情标签页、后台任务与错误诊断抽屉、托盘迷你面板、主题及内嵌 `en-US`/`zh-CN` Fluent 语言包 |
| `xtask` | 独立于主工作区的工具 crate，负责 SVG 转 ICO/PNG（`icons`、`preview-svg`）以及带 SHA-256 的 `latest.json` 发布清单生成（`manifest`） |

<a id="installation"></a>

## 安装方式

请从 [GitHub Releases](https://github.com/1gcat/wslc-gui/releases/latest) 下载最新的 Windows `x64` 发布包：

| 版本类型 | 安装产物 | 用户数据目录 | 更新方式 |
| :--- | :--- | :--- | :--- |
| **安装版（推荐）** | `wslc-gui-<version>-windows-x64-setup.exe` | `%LOCALAPPDATA%\wslc-gui\` | 应用内下载，通过 `latest.json` 校验字节数与 SHA-256 后交接 Inno Setup |
| **便携版**（`--features portable`） | `wslc-gui-<version>-windows-x64-portable.zip` | `<exe_dir>\data\` | 检测 `latest.json` 后打开已校验的 HTTPS 发布页供手动替换 |

> [!NOTE]
> 安装程序默认按当前用户安装（`PrivilegesRequired=lowest`），如需为所有用户安装也可在弹窗中选择提权安装。

<a id="quick-start"></a>

## 快速上手

### 运行环境要求

- **Windows 10（1809+）或 Windows 11**（`x64`）。
- 已通过 WSL 安装微软 **`wslc.exe`**（自动从 `PATH` 检测，也可在 **设置** 中手动指定路径）。

### 快捷键

| 快捷键 | 功能 |
| :--- | :--- |
| <kbd>Ctrl</kbd> + <kbd>R</kbd> | 刷新所有活跃会话快照 |
| <kbd>Ctrl</kbd> + <kbd>1</kbd> – <kbd>Ctrl</kbd> + <kbd>8</kbd> | 切换至 仪表盘 / 容器 / 镜像 / 卷 / 网络 / 端点 / Compose / 活动 |
| <kbd>Esc</kbd> | 从容器详情页返回容器列表 |

<a id="wslc-remote-safety"></a>

## `wslc-remote` 安全保护

当默认或指定 WSL 发行版中检测到 [`wslc-remote`](https://github.com/craigloewen-msft/WSLc-remote) 时，`wslc-gui` 会启用防御式协作策略：

- **只读与创建操作直连原生 CLI**：`list`、`images`、`logs`、`stats`、`inspect`、`events`、`network`、`info`、`container run`/`create` 以及 `Compose Up` 始终直接调用原生 `wslc.exe`。
- **生命周期安全路由**：默认会话中的 `container start`、`container restart` 以及 `exec` 前的 NFS 共享恢复会路由至 `wslc-remote`，确保安全恢复外部通过 `wslc-remote` 创建的容器。
- **`wslcr_*` 卷保护**：以 `wslcr_` 开头的卷会显示 `NFS Share (wslc-remote)` 徽标。默认会话删除该类卷时通过 `wslc-remote` 卸载 NFS 共享后再删除；若 `wslc-remote` 不可用或目标为非默认 `--session`，默认阻止原生删除，防止误删宿主机目录数据。`volume prune --all` 同样适用此保护。
- **配置方式**：可在 **设置** 中选择 `Auto`（默认）、`Disabled` 或指定发行版，也支持环境变量 `WSLC_GUI_REMOTE=0` 与 `WSLC_GUI_REMOTE_DISTRO=<name>`。

<a id="building-from-source"></a>

## 从源码构建

### 前置条件

- **Rust `1.101+`**（Windows MSVC 工具链；使用 Rust 1.101 的发布 `trim-paths`、`CommandExt::inherit_handles` 等标准库与 Cargo 特性）。
- 可选：[Inno Setup 6](https://jrsoftware.org/isinfo.php)（`iscc.exe`），用于编译 Windows 安装包。

### 常用命令

```powershell
# 开发模式运行
cargo run -p wslc-gui

# 构建发布版安装版可执行文件
cargo build --release -p wslc-gui

# 构建发布版便携版可执行文件（数据保存在 <exe_dir>\data\）
cargo build --release -p wslc-gui --features portable

# 从 assets/*.svg 重新生成 app.ico 与托盘图标资产
cargo run --manifest-path xtask/Cargo.toml -- icons

# 完整验证套件
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --manifest-path xtask/Cargo.toml --all-targets -- -D warnings
cargo test --workspace
cargo test --manifest-path xtask/Cargo.toml
cargo check -p wslc-gui --features portable
```

<a id="star-history"></a>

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

<a id="acknowledgments"></a>

## 致谢

### 参考项目

- [`wslcc`](https://github.com/iwvw/wslcc)（MIT）—— 托盘迷你面板、Favicon 思路与空闲 VM 保护机制。
- [`lazywslc`](https://github.com/craigloewen-msft/lazywslc)（MIT）—— CPU/内存 Sparkline 趋势图与容错 JSON 解码模式。
- [`wslcontainerdesktop`](https://github.com/mhackermsft/wslcontainerdesktop)（GPLv3）—— 仅借鉴高层 UI/UX 与架构理念（严格净室实现，未复制任何代码、文案、图标或资产）。
- [`WSLc-remote`](https://github.com/craigloewen-msft/WSLc-remote)（MIT）—— 互操作语义与 `wslcr_*` NFS 卷安全保护。
- [`Hare`](https://github.com/1gcat/Hare)（`MITNC-1.0`）—— 静态 `latest.json` 自更新架构与工作区工程规范。

### 主要开源 Rust Crate

`cpui`、`cpui-test`、`async-trait`、`tokio`、`tokio-util`、`futures-util`、`parking_lot`、`tracing`、`tracing-subscriber`、`tracing-appender`、`thiserror`、`anyhow`、`serde`、`serde_json`、`toml`、`yaml-rust2`、`chrono`、`semver`、`shlex`、`regex`、`reqwest`、`sha2`、`url`、`tray-icon`、`muda`、`directories`、`open`、`windows-sys`、`winrt-toast-reborn`、`tempfile`，以及独立 `xtask` 中的 `resvg`、`tiny-skia`、`ico`。

完整第三方声明见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

<a id="license"></a>

## 许可证

`wslc-gui` 采用 **MIT + No Capture License（`MITNC-1.1`）**（`SPDX-License-Identifier: LicenseRef-MITNC-1.1`，衍生自 [the-shop/mitnc](https://github.com/the-shop/mitnc) 的源代码可用许可证，非 OSI 开源许可证）。

依据 `MITNC-1.1` 第 2(a) 条，该授权排除满足“非对称研究限制”或“非对称 VIP 准入限制”条件的受控集团（Controlled Group）；其他所有用户均可获得宽松的 MIT 风格使用授权，前提是保留版权与许可声明并遵守向下传递条款。完整权威条款请见 [LICENSE](LICENSE)，第三方声明请见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

<div align="right">

[↑ 返回顶部](#top)

</div>
