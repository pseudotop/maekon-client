<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="./assets/brand/logo-full-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="./assets/brand/logo-full-light.svg">
    <img alt="Maekon" src="./assets/brand/logo-full-light.svg" width="400">
  </picture>
</p>

<p align="center">
  <a href="./README.md">English</a> | <a href="./README.ko.md">한국어</a> | <a href="./README.ja.md">日本語</a> | <a href="./README.zh-CN.md">简体中文</a> | <a href="./README.es.md">Español</a>
</p>
<p align="center">
  <a href="https://maekon.dev">网站</a> · <a href="https://docs.maekon.dev">文档</a> · <a href="https://github.com/pseudotop/maekon-client/releases">发布</a>
</p>


# Maekon

> **将零散的桌面活动，转化为每日聚焦成果。**
> Maekon 将本地工作信号整理为专注时间线、下一步行动候选和策略门控自动化路径。

Maekon 是一款 Apache-2.0 local-first 桌面代理，可在不依赖 ONESHIM 的情况下独立使用。它提供本地上下文采集、由用户审核的下一步行动候选、策略门控自动化和内置仪表盘。基于 Rust 和 Tauri v2（WebView 外壳 + React 前端）构建，在 macOS、Windows 和 Linux 上提供原生性能。

公开渠道是面向邀请制 Global Alpha 的早期 prerelease，不代表 stable release 或运营就绪。

## Source Build 快速开始

公开仓库已经可用，此 source snapshot 面向 `v0.0.1-rc.14` release candidate。只有对应的 GitHub Release 和资产实际存在时，才应视为已经发布。GitHub 的 `latest` endpoint 不包含 prerelease，因此验证 release binary 时请使用安装文档中的版本固定命令。开发和 debug build 请从本地 source checkout 运行。

```bash
git clone https://github.com/pseudotop/maekon-client.git
cd maekon-client

# Build the two bundled prerequisites the Tauri config requires before the app
# can run from source (a fresh checkout has neither yet):
#   1) the web dashboard frontend  -> crates/maekon-web/frontend/dist
#   2) the sandbox-worker sidecar   -> src-tauri/maekon-sandbox-worker-<target-triple>
(cd crates/maekon-web/frontend && pnpm install && pnpm build)
cargo build -p maekon-sandbox-worker
cp target/debug/maekon-sandbox-worker \
  "src-tauri/maekon-sandbox-worker-$(rustc -vV | sed -n 's/host: //p')"

# Run Maekon from source
./scripts/cargo-cache.sh run -p maekon-app -- --offline
```

Release 安装命令记录在下面的安装文档中。如需 prerelease 版本锁定、签名验证和卸载说明：
- 英文: [`docs/install.md`](./docs/install.md)
- 韩文: [`docs/install.ko.md`](./docs/install.ko.md)

## 为什么选择 Maekon

- **将活动整理为受治理的工作洞察**: 在同一个地方追踪上下文、时间线、专注趋势、中断情况和已批准的自动化路径。
- **设备端轻量运行**: 边缘处理（增量编码、缩略图，以及 macOS 和 Windows 上的本地 OCR）减少传输量，保持快速响应。
- **在 Global Alpha 中评估桌面技术栈**: Prerelease 包含跨平台源码、更新基础、系统托盘集成（macOS、Windows）和本地 Web 仪表盘；使用前请验证具体 build 与平台。

## 适用人群

- 希望了解自身专注模式和工作上下文的个人贡献者
- 基于丰富桌面信号构建 AI 辅助工作流工具的团队
- 需要模块化、高性能且架构边界清晰的客户端的开发者

## 2 分钟快速开始

```bash
# 1) 以独立模式运行（推荐用于安全敏感环境）
./scripts/cargo-cache.sh run -p maekon-app -- --offline

# 2) 打开本地仪表盘
# http://localhost:10090
```

独立模式现已可用。

联网模式仅作为可选的预览路径提供。
独立模式是 Global Alpha 当前的默认评估路径。

## 安全与隐私概览

- PII 过滤级别（关闭/基本/标准/严格）在视觉管线中应用
- 本地数据存储在 SQLite 中，并通过保留策略进行管理
- 自动化默认关闭。开启后，动作会经过 Maekon 的策略门控并记录到本地审计日志；OS 沙箱隔离为可选项，且因操作系统而异（参见[平台限制](#平台限制)）
- 安全报告与响应策略: [SECURITY.md](./SECURITY.md)
- Alpha 反馈、隐私请求或退出参与（当前接收状态）: [maekon.dev/alpha-feedback](https://maekon.dev/alpha-feedback)
- 独立模式完整性基线: [docs/security/standalone-integrity-baseline.md](./docs/security/standalone-integrity-baseline.md)
- 完整性操作手册: [docs/security/integrity-runbook.md](./docs/security/integrity-runbook.md)
- 文档索引: [docs/README.md](./docs/README.md)
- 发布检查清单: [docs/release-checklist.md](./docs/release-checklist.md)
- 自动化指南模板: [docs/guides/automation-playbook-templates.md](./docs/guides/automation-playbook-templates.md)
- 独立模式采用手册: [docs/guides/standalone-adoption-runbook.md](./docs/guides/standalone-adoption-runbook.md)
- 5 分钟入门指南: [docs/guides/first-5-minutes.md](./docs/guides/first-5-minutes.md)
- 自动化事件契约: [docs/contracts/automation-event-contract.md](./docs/contracts/automation-event-contract.md)
- AI 提供商契约: [docs/contracts/ai-provider-contract.md](./docs/contracts/ai-provider-contract.md)

### 在源码中验证这些声明

上述隐私声明不是营销文案 — 每一条都对应本仓库中可以直接阅读、构建和测试的代码。README 与源码从同一个已验证的代码树一起导出，因此本表描述的始终是它旁边的代码。

| 声明 | 验证位置 |
|---|---|
| 排除/敏感应用在**捕获时点**被排除，而不仅是上传时 | [`crates/maekon-vision/src/privacy/detection.rs`](./crates/maekon-vision/src/privacy/detection.rs) (`should_exclude_by_policy`)，接入捕获门控: [`src-tauri/src/scheduler/loops/monitor_phases.rs`](./src-tauri/src/scheduler/loops/monitor_phases.rs) |
| 声明为 egress policy 覆盖范围的 runtime 路径会记录到本地账本，并可在应用内浏览 (Privacy → Egress ledger) | [`src-tauri/src/scheduler/egress_policy.rs`](./src-tauri/src/scheduler/egress_policy.rs) + 读取路由: [`crates/maekon-web/src/routes.rs`](./crates/maekon-web/src/routes.rs) |
| 记忆图谱积累的关于你的信念 (claims) 可浏览并可一键撤回 (Privacy → Claims) | claims 路由: [`crates/maekon-web/src/routes.rs`](./crates/maekon-web/src/routes.rs) |
| 同意是 fail-closed 的: 没有有效授权就不捕获 | [`crates/maekon-core/src/consent.rs`](./crates/maekon-core/src/consent.rs) |
| 视觉管线中的适用路径会在其文档化存储或 egress 步骤前应用已配置的 PII 过滤 | [`crates/maekon-vision/src/privacy/`](./crates/maekon-vision/src/privacy/) |
| 自动化动作经过命令门控和本地审计日志；OS 沙箱隔离仅在开启时生效 | [`crates/maekon-automation/src/`](./crates/maekon-automation/src/) |

### 源码同步策略

本仓库是 Maekon 内部源码的**已验证快照导出**。快照按发布版本在验证后导出 — 发布标签标记已验证状态，仓库跟踪的是发布版本而非每个内部提交。README 与代码始终来自同一代码树，因此上述声明与代码的链接精确指向你正在阅读的检出内容。

## 功能特性

### 核心功能
- **实时上下文监控**: 追踪活动窗口、系统资源和用户活动
- **边缘图像处理**: 截图捕获、增量编码、缩略图和 OCR（本地 OCR 仅限 macOS 和 Windows）
- **策略门控自动化**: 默认关闭。已批准的动作经过策略检查后执行，并记录到本地审计日志；OS 沙箱隔离为可选项，且因操作系统而异
- **联网服务器功能（预览/可选）**: 可审核的下一步行动候选和反馈同步可用于分阶段验证，并非默认独立路径
- **系统托盘**（macOS、Windows）: 在后台运行，支持快速访问。Linux 暂无托盘。
- **自动更新**: 基于 GitHub Releases 的自动更新 — 在 pre-1.0 阶段，更新通过预发布通道分发，默认安装会跟随该通道；首个稳定版发布后将开放稳定通道
- **跨平台**: 可在 macOS、Windows 和 Linux 上运行；Linux 上的功能较少（参见[平台限制](#平台限制)）

### 本地 Web 仪表盘 (http://localhost:10090)
- **仪表盘**: 实时系统指标、CPU/内存图表、应用使用时长
- **时间线**: 截图时间线、标签过滤、灯箱查看器
- **报告**: 每周/每月活动报告、生产力分析
- **会话回放**: 带有应用分段可视化的会话回放
- **专注分析**: 专注度分析、中断追踪、本地建议
- **设置**: 配置管理、数据导出/备份

### 桌面通知
- **空闲通知**: 30 分钟以上无操作时触发
- **长时间工作通知**: 连续工作 60 分钟以上时触发
- **高负载通知**: CPU/内存超过 90% 时触发
- **专注建议**: 休息提醒、专注时间安排、上下文恢复

## 系统要求

- Rust 1.95.0 或更高版本
- macOS 10.15+ / Windows 10+ / Linux x64（推荐 X11；在 Wayland 上无法使用屏幕捕获、跟踪面板、叠加层和“找到下一步”）

### 平台限制

并非所有功能在所有操作系统上都可用。下表基于当前源码；“未验证”表示尚未在 release build 上确认。

| 功能 | macOS | Windows | Linux (X11) | Linux (Wayland) |
| --- | --- | --- | --- | --- |
| 系统托盘 | 支持 | 支持 | 无 | 无 |
| 屏幕捕获 | 支持 | 支持 | 支持（未验证） | 无 |
| 跟踪面板与“找到下一步” | 支持 | 支持 | 支持（未验证） | 无 |
| 叠加层 | 支持 | 支持 | 支持（未验证） | 无 |
| 本地 OCR | 支持（Vision） | 支持（Windows OCR） | 无 | 无 |
| 全局快捷键 | 支持 | 支持 | 支持 | 无（未验证） |
| 凭据存储 | 钥匙串 | 凭据管理器 | 内核密钥环；重启后是否保留未验证 | 与 X11 相同 |

自动化及其 OS 沙箱默认都处于关闭状态。开启沙箱后，隔离强度因操作系统而异。

## 开发者快速开始（从源码构建）

### 构建

```bash
# 构建嵌入式 Web 仪表盘资源（打包/发布构建前必需）
./scripts/build-frontend.sh

# 开发构建
./scripts/cargo-cache.sh build -p maekon-app

# 发布构建
./scripts/cargo-cache.sh build --release -p maekon-app

# 构建桌面应用（Tauri v2，v0.1.5+）
cd src-tauri && cargo tauri build

# 启动开发服务器（前端 HMR，v0.1.5+）
cd src-tauri && cargo tauri dev
```

### 构建缓存（本地开发推荐）

```bash
# 可选：安装 sccache
brew install sccache

# 通过辅助脚本使用 Rust 构建缓存
./scripts/cargo-cache.sh check --workspace
./scripts/cargo-cache.sh test -p maekon-web
./scripts/cargo-cache.sh build -p maekon-app
```

如果未安装 `sccache`，该脚本将回退到普通的 `cargo`。

`cargo-cache.sh` 还会强制执行 target 目录大小限制，防止本地磁盘膨胀：
- 软限制（`MAEKON_TARGET_SOFT_LIMIT_MB`，默认 `8192`）：清理 `target/debug/incremental`，若仍超出则清理 `target/debug/deps`
- 硬限制（`MAEKON_TARGET_HARD_LIMIT_MB`，默认 `12288`）：额外清理 `target/debug/build`
- 自动清理开关：`MAEKON_TARGET_AUTO_PRUNE=1`（默认）/ `0`（禁用）
- 查看当前缓存状态：`./scripts/cargo-cache.sh --status`

自定义限制示例：
```bash
MAEKON_TARGET_SOFT_LIMIT_MB=4096 \
MAEKON_TARGET_HARD_LIMIT_MB=6144 \
./scripts/cargo-cache.sh test --workspace
```

### 运行

```bash
# 独立模式（推荐）
./scripts/cargo-cache.sh run -p maekon-app -- --offline
```

在此模式下，应用不会检查更新，请自行安装新版本。

联网模式仅为预览版本，需要显式配置服务器/认证信息才能启用。
除非您的环境已验证联网模式，否则请使用独立模式作为 Global Alpha 默认路径。

在无头 CI/远程调试会话中，macOS 托盘初始化可能因缺少 WindowServer 而失败，此时可使用：
```bash
MAEKON_DISABLE_TRAY=1 ./scripts/cargo-cache.sh run -p maekon-app -- --offline --gui
```
仅用于非交互式冒烟/调试路径。

### 测试

```bash
# Rust 测试
./scripts/cargo-cache.sh test --workspace

# E2E 测试 —— Web 仪表盘
cd crates/maekon-web/frontend && pnpm test:e2e

# Lint（策略：CI 中零警告）
./scripts/cargo-cache.sh clippy --workspace

# 格式检查
./scripts/cargo-cache.sh fmt --check

# 语言/国际化质量检查
./scripts/check-language.sh
# 仅检查国际化
./scripts/check-language.sh i18n
# 限定范围扫描（示例）
./scripts/check-language.sh non-english --path crates/maekon-web/frontend/src
# 可选：严格模式（硬编码 UI 文案警告也会导致失败）
./scripts/check-language.sh --strict-i18n
```

### macOS WindowServer 冒烟测试（自托管）

如需在真实 macOS GUI 环境中验证 WindowServer 会话引导，请运行：
- 工作流: `.github/workflows/macos-windowserver-gui-smoke.yml`
- Runner 标签: `self-hosted`, `macOS`, `windowserver`

## 安装

完整安装指南：
- 英文: [`docs/install.md`](./docs/install.md)
- 韩文: [`docs/install.ko.md`](./docs/install.ko.md)

### 快速安装（终端）

请在对应 GitHub Release 发布资产后，再运行以下固定到 `v0.0.1-rc.14` 的命令。

macOS / Linux:
```bash
curl -fsSL -o /tmp/maekon-install.sh \
  https://raw.githubusercontent.com/pseudotop/maekon-client/v0.0.1-rc.14/scripts/install.sh
MAEKON_VERSION=v0.0.1-rc.14 bash /tmp/maekon-install.sh --require-signature
```

Windows (PowerShell):
```powershell
$tmp = Join-Path $env:TEMP "maekon-install.ps1"
Invoke-WebRequest -UseBasicParsing `
  -Uri "https://raw.githubusercontent.com/pseudotop/maekon-client/v0.0.1-rc.14/scripts/install.ps1" `
  -OutFile $tmp
powershell -ExecutionPolicy Bypass -File $tmp -Version v0.0.1-rc.14 -RequireSignature
```

### 发布产物

从 [Releases](https://github.com/pseudotop/maekon-client/releases) 下载：

Maekon 是应用显示名称。当前发布文件名会有意保留 `maekon-*`
格式，以保持安装器、更新器和校验和兼容性。

| 平台 | 文件 |
|--------|------|
| macOS Universal (DMG 安装包) | `maekon-macos-universal.dmg` |
| macOS Universal (PKG 安装包) | `maekon-macos-universal.pkg` |
| macOS Universal | `maekon-macos-universal.tar.gz` |
| macOS Apple Silicon | `maekon-macos-arm64.tar.gz` |
| macOS Intel | `maekon-macos-x64.tar.gz` |
| Windows x64 (zip) | `maekon-windows-x64.zip` |
| Windows x64 (MSI) | `maekon-app-*.msi` |
| Linux x64 (DEB 安装包) | `maekon-*.deb` |
| Linux x64 | `maekon-linux-x64.tar.gz` |

## 配置

### 环境变量

兼容性说明：`MAEKON_*` 环境变量、`maekon` CLI 命令、
`com.maekon.app` 以及现有 config/data 路径在此发布线中仍作为稳定的
技术标识符保留。

| 变量 | 说明 | 默认值 |
|------|------|--------|
| `MAEKON_TESSDATA` | Tesseract 数据路径 | （可选） |
| `MAEKON_DISABLE_TRAY` | 跳过系统托盘初始化（仅用于无头 CI/远程 GUI 冒烟测试） | `0` |
| `RUST_LOG` | 日志级别 | `info` |

登录凭据不从环境变量读取。请在 **设置 → 常规 → Account** 中登录（需要使用
`--features server` 构建）。服务器 URL 在
**设置 → Advanced → Network & Server** 中配置。

### 配置文件

`~/.config/maekon/config.json` (Linux) / `~/Library/Application Support/com.maekon.app/config.json` (macOS) / `%APPDATA%\maekon\agent\config.json` (Windows):

```json
{
  "server": {
    "base_url": "https://api.example.com",
    "request_timeout_ms": 30000,
    "sse_max_retry_secs": 30
  },
  "monitor": {
    "poll_interval_ms": 1000,
    "sync_interval_ms": 10000,
    "heartbeat_interval_ms": 30000
  },
  "storage": {
    "retention_days": 30,
    "max_storage_mb": 500
  },
  "vision": {
    "capture_throttle_ms": 5000,
    "thumbnail_width": 480,
    "thumbnail_height": 270,
    "ocr_enabled": false
  },
  "update": {
    "enabled": true,
    "repo_owner": "pseudotop",
    "repo_name": "maekon-client",
    "check_interval_hours": 24,
    "include_prerelease": false
  },
  "web": {
    "enabled": true,
    "port": 10090,
    "allow_external": false
  },
  "notification": {
    "enabled": true,
    "idle_threshold_mins": 30,
    "long_session_threshold_mins": 60,
    "high_usage_threshold_percent": 90
  }
}
```

## 架构

Cargo workspace 的成员以 [`Cargo.toml`](./Cargo.toml) 的 members 为准。crate 位于 `crates/`，`maekon-app` composition root 位于 `src-tauri/`。

```
maekon-client/
├── src-tauri/              # Tauri v2 二进制入口 + composition root
│   ├── src/
│   │   ├── main.rs         # 薄入口；调用 maekon_app::run()
│   │   ├── tray.rs         # 系统托盘菜单
│   │   ├── commands/       # Tauri IPC 命令
│   │   └── scheduler/      # 后台调度器
│   └── tauri.conf.json     # Tauri 配置
├── crates/
│   ├── maekon-core/       # 领域模型 + Port trait + 错误定义 + 配置
│   ├── maekon-http-core/  # 共享 outbound HTTP 基础层
│   ├── maekon-integration/ # 外部 integration adapter
│   ├── maekon-network/    # HTTP/SSE/WebSocket/gRPC、压缩、认证
│   ├── maekon-suggestion/ # 建议接收与处理
│   ├── maekon-storage/    # SQLite 本地存储 + schema migration
│   ├── maekon-monitor/    # 系统指标、活动窗口、活动追踪
│   ├── maekon-vision/     # 屏幕捕获、增量编码、OCR、PII 过滤
│   ├── maekon-web/        # 本地 Web 仪表盘（Axum REST + React）
│   ├── maekon-automation/ # 自动化控制、策略、审计日志
│   ├── maekon-analysis/   # LLM 分析流水线、regime 分类
│   ├── maekon-embedding/  # 向量 embedding + INT8 量化
│   ├── maekon-audio/      # 音频捕获 + STT 流水线
│   ├── maekon-sandbox-worker/ # out-of-process 沙箱执行器
│   ├── maekon-api-contracts/ # 共享 API 类型契约
│   └── maekon-lint/       # workspace lint 工具
└── docs/
    ├── crates/             # 各 crate 详细文档
    ├── architecture/       # ADR 文档（ADR-001~ADR-019；参见 docs/architecture/ADR-*.md）
    └── migration/          # 迁移文档
```

### Crate 文档

| Crate | 职责 | 文档 |
|----------|------|------|
| maekon-core | 领域模型、Port 接口 | [详情](./docs/crates/maekon-core.md) |
| maekon-http-core | 共享 outbound HTTP 基础层 | [source](./crates/maekon-http-core/) |
| maekon-integration | 外部 integration adapter | [source](./crates/maekon-integration/) |
| maekon-network | HTTP/SSE/WebSocket/gRPC、压缩、认证 | [详情](./docs/crates/maekon-network.md) |
| maekon-vision | 捕获、增量编码、OCR | [详情](./docs/crates/maekon-vision.md) |
| maekon-monitor | 系统指标、活动窗口 | [详情](./docs/crates/maekon-monitor.md) |
| maekon-storage | SQLite、离线存储 | [详情](./docs/crates/maekon-storage.md) |
| maekon-suggestion | 建议队列、反馈 | [详情](./docs/crates/maekon-suggestion.md) |
| maekon-web | 本地 Web 仪表盘、REST API | [详情](./docs/crates/maekon-web.md) |
| maekon-automation | 自动化控制、审计日志 | [详情](./docs/crates/maekon-automation.md) |
| maekon-analysis | LLM 分析流水线、regime 分类 | — |
| maekon-embedding | 向量 embedding、INT8 量化 | — |
| maekon-audio | 音频捕获、STT 流水线 | — |
| maekon-sandbox-worker | 沙箱自动化动作执行器 | — |
| maekon-api-contracts | 共享 API 类型契约 | — |
| maekon-lint | workspace lint 工具（language-check） | — |

完整文档索引: [docs/crates/README.md](./docs/crates/README.md)

贡献流程请参阅 [CONTRIBUTING.md](./CONTRIBUTING.md)。

文档语言与一致性规则定义在 [docs/DOCUMENTATION_POLICY.md](./docs/DOCUMENTATION_POLICY.md)。
韩文翻译: [README.ko.md](./README.ko.md)。
韩文配套策略文档: [docs/DOCUMENTATION_POLICY.ko.md](./docs/DOCUMENTATION_POLICY.ko.md)。

## 开发

### 代码风格

- **语言**: 文档以英文为主，关键公开指南提供韩文配套文档
- **格式化**: 使用 `cargo fmt` 默认设置
- **Lint**: 使用 `cargo clippy`，要求零警告

### 添加新功能

1. 在 `maekon-core` 中定义 Port trait
2. 在对应的 crate 中实现 adapter
3. 在 `src-tauri/src/lib.rs` 和 `src-tauri/src/setup/` 中完成 DI 布线；`main.rs` 仅委托库调用
4. 添加测试

### 构建安装包

macOS .app bundle:
```bash
./scripts/cargo-cache.sh install cargo-bundle
./scripts/cargo-cache.sh bundle --release -p maekon-app
```

Windows .msi:
```bash
./scripts/cargo-cache.sh install cargo-wix
./scripts/cargo-cache.sh wix -p maekon-app
```

## 许可证

Apache License 2.0 -- 详见 [LICENSE](./LICENSE)

- [贡献指南](./CONTRIBUTING.md)
- [行为准则](./CODE_OF_CONDUCT.md)
- [安全策略](./SECURITY.md)

## 参与贡献

1. Fork 本仓库
2. 创建功能分支 (`git checkout -b feature/amazing`)
3. 提交更改 (`git commit -m 'Add amazing feature'`)
4. 推送分支 (`git push origin feature/amazing`)
5. 创建 Pull Request
