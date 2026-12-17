# rtermx

一个基于 **Rust + GPUI** 构建的高性能、轻量级跨平台桌面连接客户端：

- **GPU 加速高刷桌面 UI**：基于 Zed 的 **GPUI (`gpui 0.3.0`)** 构建（在 `gpui_platform` 中启用 `font-kit`、`wayland`、`x11` 与 `runtime_shaders`，保证 macOS/Linux/Windows 均使用原生平台字体光栅化后端且 macOS 无需安装完整 Xcode Metal 编译器即可直接构建）。
- **支持自定义终端（如 Ghostty 等）**：既支持内置 GPUI 嵌入式终端，也支持一键拉起或设为默认使用 **Ghostty、WezTerm、Alacritty、Kitty、iTerm2、macOS Terminal、Windows Terminal** 以及任意用户自定义的本地终端命令模板（同时支持 Local Terminal 与 SSH 会话交接）。
- **轻量核心 + 按需加载插件架构（SFTP / SMB / S3）**：本体不编译任何重型协议 SDK；**SFTP / SMB / S3** 等存储协议以独立的、经过 **SHA-256 校验**的进程外 NDJSON JSON-RPC 插件按需下载、安装、启用与卸载，零 `unsafe`、无 Rust ABI 耦合且崩溃隔离。
- **核心层与 UI / 桌面平台完全解耦**：初期聚焦桌面端（macOS / Linux / Windows），同时 `rtermx-core`、`rtermx-terminal`、`rtermx-plugins`、`rtermx-protocols` 保持零 UI / 零 `portable-pty` 依赖，方便未来平滑扩展移动端（iOS / Android）。

## 功能与架构状态

| 模块 / 协议 | 交付模式 | 当前状态 | 说明 |
| --- | --- | --- | --- |
| **GPUI 桌面工作台** | 核心内置 | ✅ 已可用 | 深浅主题切换、侧边栏过滤与搜索、多标签页工作区、Quick URI、新建连接弹窗与无头 `#[gpui::test]` 自动化测试 |
| **Local Terminal（内置）** | 核心内置 | ✅ 已可用 | `portable-pty` + 纯 Rust `vt100` 引擎（通过 `TerminalEmulator` trait 预留 `libghostty-vt` 接入点），支持终端视口直接键盘输入、光标渲染、窗口自适应 PTY 缩放、命令条、Ctrl+C、清屏与重启 |
| **自定义终端（Ghostty 等）** | 核心内置 | ✅ 已可用 | 内置跨平台预设（Ghostty / WezTerm / Alacritty / Kitty / iTerm2 / macOS Terminal / Windows Terminal / Foot / Konsole / GNOME Terminal）、本地自动探测、全局默认与单配置覆盖、自定义终端配置持久化（`settings.toml`） |
| **Local Files** | 核心内置 | ✅ 已可用 | 基于统一 `RemoteFs` trait 的本地文件浏览器，支持目录导航与 UTF-8 预览 |
| **SSH** | 核心协议 | ✅ 外部终端已可用 / 🚧 内置规划中 | 已支持配置校验、Quick URI（支持 `?terminal=ghostty`）、TCP 探测与一键交接至 Ghostty/自定义终端；内置 `russh` 会话下一步接入 |
| **SFTP (`rtermx-plugin-sftp`)** | 按需插件 | ✅ 插件框架已就绪 | 通过 `PluginManager` + `ProcessRemoteFs` 支持远程/本地 `catalog.toml`/`catalog.json` 按需下载、校验 SHA-256 并动态加载，加载后直接原地切换统一文件浏览器 |
| **SMB (`rtermx-plugin-smb`)** | 按需插件 | ✅ 插件框架已就绪 | 通过统一插件协议按需安装与加载，本体保持轻量 |
| **S3 (`rtermx-plugin-s3`)** | 按需插件 | ✅ 插件框架已就绪 | 支持 AWS S3 / MinIO / R2 / OSS 配置模型与按需插件加载（含真实独立插件二进制端到端集成测试） |

## Workspace 架构

```text
rtermx/
├── Cargo.toml
├── crates/
│   ├── rtermx-core/        # 纯领域层（零 UI / 零 PTY）：连接模型、URI 解析、RemoteFs/ShellSession trait、
│   │                       #   自定义终端预设与 LaunchSpec 生成器、ProfileStore & SettingsStore
│   ├── rtermx-terminal/    # 平台无关终端模拟层（零 portable-pty）：TerminalEmulator trait + Vt100Emulator
│   ├── rtermx-plugins/     # 插件 SDK 与管理器：plugin.toml 清单校验、路径穿越防护、SHA-256 校验、
│   │                       #   官方插件目录（SFTP/SMB/S3）、NDJSON JSON-RPC 协议与 serve_remote_fs_loop
│   ├── rtermx-protocols/   # 协议编排层（零 portable-pty）：LocalFs、TCP 探测、动态 ProtocolRegistry
│   ├── rtermx-desktop/     # 桌面端运行时（macOS/Linux/Windows）：LocalPtySession、外部终端自动探测与拉起、
│   │                       #   ProcessRemoteFs 进程外插件宿主、轻量下载器与示例插件 `rtermx-plugin-sample`
│   └── rtermx-app/         # GPUI 桌面客户端（二进制 `rtermx`）+ `#[gpui::test]` 集成测试
└── .github/workflows/ci.yml
```

## 快速开始

### 环境要求

- Rust 1.89+（Edition 2024）
- macOS：仅需 Command Line Tools（得益于 `gpui_platform` 的 `runtime_shaders`，无需完整 Xcode）
- Linux：需安装 GPUI 依赖（`fonts-dejavu-core libfontconfig-dev libfreetype-dev libwayland-dev libxkbcommon-dev libxcb1-dev libxkbcommon-x11-dev libvulkan-dev pkg-config`）

### 运行桌面客户端

```bash
cargo run --bin rtermx
```

### Quick URI 示例

```text
local:///Users/dev/project
local:///Users/dev/project?terminal=ghostty
ssh://ops@10.0.1.10:2222?terminal=ghostty
sftp://deploy@files.internal/var/www
smb://nas.local/shared
s3://backups/2026?region=ap-east-1&endpoint=https://minio.local:9000&path_style=true
```

### 运行测试与检查

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## 安全设计原则

- 配置文件（`connections.toml`、`settings.toml`、`plugins.toml`）**不存储明文密码或私钥口令**，写入采用临时文件原子替换，Unix 权限强制设为 `0600`。
- 插件加载强制校验：`plugin.toml` ID/相对路径防穿越、规范化路径防软链接逃逸、API 版本匹配、安装前与启动前双重 **SHA-256 摘要校验**，且仅允许 `https://` 或本地 `file://` 来源。
- 全 workspace 启用 `unsafe_code = "forbid"`。

## License

[MIT](./LICENSE)
