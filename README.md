# rtermx

一个基于 **Rust + CPUI** 构建的轻量级、跨平台多协议桌面连接客户端，目标统一支持 **本地 Terminal、SSH、SFTP、SMB、S3** 连接与文件管理。

## 为什么首发选择 CPUI（而非 GPUI）

用户需求为 `rust + gpui/cpui`，本项目在 v0.1 阶段选择了 **`cpui` 0.3.0** 作为 UI 渲染层，原因如下：

1. **零 GPU / 零 Xcode Metal 编译器依赖**：`gpui` 在 macOS 上依赖完整 Xcode 与 Metal Toolchain 编译 shader，而 `cpui` 纯 CPU 软件渲染，只需 Rust 工具链即可在 macOS / Linux / Windows 上直接编译运行。
2. **极低资源占用与内置桌面组件**：空闲窗口约 27–28 MB 内存，原生内置 `Resizable`、`Dialog`、`Segmented`、`Scroll`、`TextInput`、`Badge`、`Alert` 及 CJK 文本排版。
3. **无头 UI 自动化测试**：配套 `cpui-test` 可在无窗口环境下直接驱动点击、输入和端到端交互测试，天然适配 CI。
4. **核心与 UI 解耦**：连接模型、协议抽象、PTY 终端与文件系统均位于独立 crate 中；未来若需要新增 `gpui` 前端，可直接复用全部核心 crate。

## 功能与进度

| 协议 / 模块 | 当前状态 | 说明 |
| --- | --- | --- |
| **Local Terminal** | ✅ 已可用 | 基于 `portable-pty` + `vt100` 的真实本地 PTY 会话，支持命令执行、Ctrl+C、清屏、重启、尺寸调整与异步输出唤醒 |
| **Local Files** | ✅ 已可用 | 基于 `RemoteFs` 统一抽象的本地文件浏览器，支持目录导航与 UTF-8 文本预览（后续复用为双栏传输本地侧） |
| **Connection Manager & Quick URI** | ✅ 已可用 | 支持 5 种协议的配置建模、严格校验、TOML 原子持久化（Unix 权限 `0600`）、侧边栏过滤/搜索，以及 `local://` `ssh://` `sftp://` `smb://` `s3://` 快捷连接解析 |
| **Endpoint Probe** | ✅ 已可用 | 支持对 SSH / SFTP / SMB / S3 目标执行真实 TCP 连通性与延迟探测 |
| **SSH** | 🚧 规划中 | 已完成配置模型、URI 解析与 TCP 探测；下一步接入 `russh` 实现 SSH2 终端、Agent/私钥认证与跳板机 |
| **SFTP** | 🚧 规划中 | 已完成配置模型、URI 解析与 TCP 探测；下一步接入 `russh-sftp` 实现 `RemoteFs` 与双栏传输 |
| **SMB** | 🚧 规划中 | 已完成配置模型、URI 解析与 TCP 探测；下一步接入纯 Rust `smb` 实现 SMB2/SMB3 共享浏览 |
| **S3** | 🚧 规划中 | 已完成配置模型（支持 AWS S3 及 MinIO / R2 / OSS 自定义 Endpoint）、URI 解析与 TCP 探测；下一步接入 `opendal` (`services-s3`) |

## Workspace 架构

```text
rtermx/
├── Cargo.toml
├── crates/
│   ├── rtermx-core/        # 协议类型、连接配置与校验、URI 解析、RemoteFs/ShellSession trait、TOML 持久化
│   ├── rtermx-terminal/    # 本地 PTY 终端实现（portable-pty + vt100）
│   ├── rtermx-protocols/   # LocalFs 实现、TCP 探测、5 协议状态描述与连接分发
│   └── rtermx-app/         # CPUI 桌面客户端（二进制 `rtermx`）+ cpui-test 无头 UI 集成测试
└── .github/workflows/ci.yml
```

## 快速开始

### 环境要求

- Rust 1.89+（Edition 2024）

### 运行客户端

```bash
cargo run --bin rtermx
```

### 运行测试与检查

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all -- --check
```

## 安全设计原则

- 连接配置文件（`connections.toml`）**不存储明文密码或私钥口令**，SSH/SFTP 认证仅保存 `Agent`、私钥路径或 keyring 账户引用。
- 配置文件写入采用临时文件原子替换，并在 Unix 平台上设置 `0600` 权限。
- 全 workspace 启用 `unsafe_code = "forbid"`。

## License

[MIT](./LICENSE)
