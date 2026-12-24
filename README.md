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
  <a href="https://maekon.dev">Website</a> · <a href="https://docs.maekon.dev">Documentation</a> · <a href="https://github.com/pseudotop/maekon-client/releases">Releases</a>
</p>


# Maekon

> **Local work signals, policy-gated action paths.**
> Maekon organizes local work signals into a focus timeline, next-action candidates, and policy-gated automation paths.

Maekon is an Apache-2.0 local-first desktop agent that can be used independently without ONESHIM. It provides local context capture, user-reviewed next-action candidates, policy-gated automation, and a built-in dashboard. Built with Rust and Tauri v2 (WebView shell around a React frontend) for native performance across macOS, Windows, and Linux.

The public channel is an early prerelease for the invite-based Global Alpha. It
is not a stable release or evidence of production readiness.

## Table of Contents

- [Source Build Quick Start](#source-build-quick-start)
- [Why Maekon](#why-maekon)
- [Who It's For](#who-its-for)
- [2-Minute Quickstart](#2-minute-quickstart)
- [Safety and Privacy at a Glance](#safety-and-privacy-at-a-glance)
- [Features](#features)
- [Requirements](#requirements)
- [Developer Quick Start](#developer-quick-start-build-from-source)
- [Installation](#installation)
- [Configuration](#configuration)
- [Architecture](#architecture)
- [Development](#development)
- [License](#license)
- [Contributing](#contributing)

## Source Build Quick Start

The public repository is live, and this source snapshot is prepared for the
`v0.0.1-rc.14` release candidate. Treat it as published only when the matching
GitHub Release and artifacts exist. Because GitHub's `latest` release endpoint
excludes prereleases, use the version-pinned installer commands in the install
guide for release-binary testing. For monorepo development and debug builds,
run Maekon from a local source checkout:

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

Release installer commands are documented below. For prerelease version pinning,
signature enforcement, and uninstall:
- English: [`docs/install.md`](./docs/install.md)
- Korean: [`docs/install.ko.md`](./docs/install.ko.md)

## Why Maekon

- **Turn activity into governed work insight**: Track context, timeline, focus trends, interruptions, and approved automation paths in one place.
- **Stay lightweight on-device**: Edge processing (delta encoding, thumbnailing, and local OCR on macOS and Windows) reduces transfer volume and keeps response fast.
- **Evaluate the desktop stack in Global Alpha**: The prerelease includes cross-platform source, update plumbing, system-tray integration (macOS and Windows), and a local web dashboard; verify the exact build and platform before relying on it.

### Market positioning (2026)

Google DeepMind (AI Pointer, 2026-05) and OpenAI (Codex Chronicle, 2026-04) both entered the same problem space — **AI that understands screen context and acts on natural pointing/typing intent**. Maekon differentiates on four axes:

1. **Local-first by default** — pixels, OCR, and signals stay on-device; cloud round-trips are opt-in
2. **Source-first audit** — declared signal paths document origin, retention, and PII-filter steps
3. **Policy-gated automation** — natural intent ("summarize this", "organize that") resolves to **next-action candidates** with explicit review/approval boundaries, not direct execution
4. **App- and OS-crossing** — works across Chrome, native apps, terminals, and OS-level workflows (3 OS: macOS, Windows, Linux), not bound to a single vendor's ecosystem

See [`docs/market-positioning-references.md`](./docs/market-positioning-references.md) for the full positioning matrix and references.

## Who It's For

- Individual contributors who want visibility into focus patterns and work context
- Teams building AI-assisted workflow tooling on top of rich desktop signals
- Developers who want a modular, high-performance client with clear architecture boundaries

## 2-Minute Quickstart

```bash
# 1) Run in standalone mode (recommended for security-sensitive environments)
./scripts/cargo-cache.sh run -p maekon-app -- --offline

# 2) Open local dashboard
# http://localhost:10090
```

Standalone mode is available now.

Connected mode is available only as an opt-in preview path.
Standalone mode is the current default evaluation path for Global Alpha.

## Safety and Privacy at a Glance

- PII filtering levels (Off/Basic/Standard/Strict) are applied in the vision pipeline
- Local data is stored in SQLite and managed with retention controls
- Automation is off by default. When enabled, actions pass Maekon's policy gates and are written to a local audit log; OS sandbox isolation is opt-in and varies by OS (see [Platform limitations](#platform-limitations))
- Security reporting and response policy: [SECURITY.md](./SECURITY.md)
- Alpha feedback, privacy requests, or withdrawal (current intake state): [maekon.dev/alpha-feedback](https://maekon.dev/alpha-feedback)
- Standalone integrity baseline: [docs/security/standalone-integrity-baseline.md](./docs/security/standalone-integrity-baseline.md)
- Integrity operation runbook: [docs/security/integrity-runbook.md](./docs/security/integrity-runbook.md)
- Documentation index: [docs/README.md](./docs/README.md)
- Automation playbook templates: [docs/guides/automation-playbook-templates.md](./docs/guides/automation-playbook-templates.md)
- Standalone adoption runbook: [docs/guides/standalone-adoption-runbook.md](./docs/guides/standalone-adoption-runbook.md)
- First 5 minutes guide: [docs/guides/first-5-minutes.md](./docs/guides/first-5-minutes.md)
- Automation event contract: [docs/contracts/automation-event-contract.md](./docs/contracts/automation-event-contract.md)
- AI provider contract: [docs/contracts/ai-provider-contract.md](./docs/contracts/ai-provider-contract.md)

### Verify these claims in source

The privacy claims above are not marketing copy — each maps to code in this repository that you can read, build, and test. The README and the source are exported together from the same verified tree, so this table always describes the code sitting next to it.

| Claim | Where to verify |
|---|---|
| Excluded and sensitive apps are excluded **at capture time**, not only at upload | [`crates/maekon-vision/src/privacy/detection.rs`](./crates/maekon-vision/src/privacy/detection.rs) (`should_exclude_by_policy`), wired into the capture gate in [`src-tauri/src/scheduler/loops/monitor_phases.rs`](./src-tauri/src/scheduler/loops/monitor_phases.rs) |
| Declared runtime egress paths covered by the egress policy write to a local ledger, browsable in-app (Privacy → Egress ledger) | [`src-tauri/src/scheduler/egress_policy.rs`](./src-tauri/src/scheduler/egress_policy.rs) + the reader routes in [`crates/maekon-web/src/routes.rs`](./crates/maekon-web/src/routes.rs) |
| The memory graph's beliefs (claims) about you are browsable and one-click retractable (Privacy → Claims) | claims routes in [`crates/maekon-web/src/routes.rs`](./crates/maekon-web/src/routes.rs) |
| Consent is fail-closed: no valid grant means no capture | [`crates/maekon-core/src/consent.rs`](./crates/maekon-core/src/consent.rs) |
| Covered vision-pipeline paths apply configured PII filtering before their documented storage or egress steps | [`crates/maekon-vision/src/privacy/`](./crates/maekon-vision/src/privacy/) |
| Automation actions pass a command gate and the local audit log; OS sandbox isolation applies only when it is enabled | [`crates/maekon-automation/src/`](./crates/maekon-automation/src/) |

### Source sync policy

This repository is a **vetted snapshot export** of Maekon's internal source of truth. Snapshots are exported per release after verification — release tags mark verified states, and the repository tracks releases rather than every internal commit. README and code always come from the same tree, so the claim-to-code links above refer to the exact checkout you are reading.

## Features

### Core Features
- **Real-time Context Monitoring**: Tracks active windows, system resources, and user activity
- **Edge Image Processing**: Screenshot capture, delta encoding, thumbnails, and OCR (local OCR on macOS and Windows)
- **Policy-Gated Automation**: Off by default. Runs approved actions through policy checks and local audit logging; OS sandbox isolation is opt-in and varies by OS
- **Connected Server Features (Preview / Opt-in)**: Real-time suggestions and feedback sync are available for staged validation and are not the default standalone path
- **System Tray** (macOS, Windows): Runs in the background with quick access. Linux has no tray yet.
- **Auto-Update**: Automatic updates based on GitHub Releases — while Maekon is pre-1.0, updates ship on the pre-release channel and default installs follow it; a dedicated stable channel opens with the first stable release
- **Cross-Platform**: Runs on macOS, Windows, and Linux; Linux has fewer features (see [Platform limitations](#platform-limitations))

### Local Web Dashboard (http://localhost:10090)
- **Dashboard**: Real-time system metrics, CPU/memory charts, app usage time
- **Timeline**: Screenshot timeline, tag filtering, lightbox viewer
- **Reports**: Weekly/monthly activity reports, productivity analysis
- **Session Replay**: Session replay with app segment visualization
- **Focus Analytics**: Focus analysis, interruption tracking, local suggestions
- **Settings**: Configuration management, data export/backup

### Desktop Notifications
- **Idle Notification**: Triggered after 30+ minutes of inactivity
- **Long Session Notification**: Triggered after 60+ minutes of continuous work
- **High Usage Notification**: Triggered when CPU/memory exceeds 90%
- **Focus Suggestions**: Break reminders, focus time scheduling, context restoration

## Requirements

- Rust 1.95.0 or later
- macOS 10.15+ / Windows 10+ / Linux x64 (X11 recommended; on Wayland screen capture, the tracking panel, overlay, and "Find my next step" are unavailable)

### Platform limitations

Not every feature is available on every OS. The table reflects the current source; "not verified" means nobody has checked it on a release build yet.

| Capability | macOS | Windows | Linux (X11) | Linux (Wayland) |
| --- | --- | --- | --- | --- |
| System tray | Yes | Yes | No | No |
| Screen capture | Yes | Yes | Yes (not verified) | No |
| Tracking panel and "Find my next step" | Yes | Yes | Yes (not verified) | No |
| Overlay | Yes | Yes | Yes (not verified) | No |
| Local OCR | Yes (Vision) | Yes (Windows OCR) | No | No |
| Global shortcuts | Yes | Yes | Yes | No (not verified) |
| Credential storage | Keychain | Credential Manager | Kernel keyring; not verified to survive a reboot | Same as X11 |

Automation and its OS sandbox are both off by default. When the sandbox is on, how much it isolates depends on the OS.

## Developer Quick Start (Build from Source)

This is the normal local debug and development path for Maekon Client from a
source checkout. Internal maintainers use the same commands before exporting
public snapshots; public contributors can use them directly in this repository.

### Build

```bash
# Build embedded web dashboard assets (required before packaging/release builds)
./scripts/build-frontend.sh

# Development build
./scripts/cargo-cache.sh build -p maekon-app

# Release build
./scripts/cargo-cache.sh build --release -p maekon-app

# Build desktop app (Tauri v2, v0.1.5+)
cd src-tauri && cargo tauri build

# Start dev server with frontend HMR (v0.1.5+)
cd src-tauri && cargo tauri dev
```

### Build Cache (Recommended for Local Development)

```bash
# Optional: install sccache
brew install sccache

# Use cached Rust builds via helper wrapper
./scripts/cargo-cache.sh check --workspace
./scripts/cargo-cache.sh test -p maekon-web
./scripts/cargo-cache.sh build -p maekon-app

# Optional: keep compiled debug artifacts on a stable shared target path
export CARGO_TARGET_DIR="$HOME/.cache/maekon-client/cargo-target-debug"
./scripts/cargo-cache.sh test -p maekon-app suggestion_replay_event
```

If `sccache` is not installed, the wrapper falls back to normal `cargo`.
`CARGO_TARGET_DIR` is the preferred way to share compiled artifacts across
debug and private-test runs; `MAEKON_TARGET_DIR` remains as a wrapper alias and
must match `CARGO_TARGET_DIR` if both are set.

`cargo-cache.sh` also enforces target-size guardrails to prevent local disk bloat:
- Soft limit (`MAEKON_TARGET_SOFT_LIMIT_MB`, default `8192`): prunes `target/debug/incremental`, then `target/debug/deps` if still large
- Hard limit (`MAEKON_TARGET_HARD_LIMIT_MB`, default `12288`): additionally prunes `target/debug/build`
- Auto prune toggle: `MAEKON_TARGET_AUTO_PRUNE=1` (default) / `0` (disable)
- Current cache status: `./scripts/cargo-cache.sh --status`

Temporary workspace cleanup is marker-based and report-first for local build
artifacts.

Example custom limits:
```bash
MAEKON_TARGET_SOFT_LIMIT_MB=4096 \
MAEKON_TARGET_HARD_LIMIT_MB=6144 \
./scripts/cargo-cache.sh test --workspace
```

### Run

```bash
# Standalone mode (recommended)
./scripts/cargo-cache.sh run -p maekon-app -- --offline
```

In this mode the app does not check for updates. Install new versions yourself.

Connected mode is preview-only and intentionally gated behind explicit server/auth configuration.
Use standalone mode as the default Global Alpha path unless your environment has validated connected mode.

`server` is deliberately **not** a default feature: the OSS build is a
self-contained local-first product and every feature works without an account.
To run a build that can sign in to a ONESHIM server, ask for the feature
explicitly:

```bash
# Connected mode. Add `grpc` instead of `server` for the gRPC transport
# (`grpc` implies `server`).
./scripts/cargo-cache.sh run -p maekon-app --features server
```

Rebuild the dashboard bundle (`./scripts/build-frontend.sh`) whenever the
frontend changed since your last run: `crates/maekon-web/frontend/dist` is
git-ignored and is embedded into the binary at compile time, so a stale `dist/`
silently ships a stale dashboard. See the from-source prerequisites above.

Then open **Sign in** from the command palette (or navigate to `/login`) and
enter identifier / password / organization ID. In a build without `--features
server` the same screen states that connected mode is not included rather than
offering a form that could never submit — no feature is withheld from you for
declining to sign in.

Both feature combinations are gated in CI: `.github/workflows/ci.yml` runs
clippy and `cargo test --locked --workspace` for `--features server` and
`--features grpc` on top of the default-feature matrix.

#### Building a login-capable macOS `.app`

The commands above run the binary from a source checkout. If you need an
installable bundle that can sign in — a demo machine, connected-mode QC —
`--features` has to reach the bundler too. Pass it through
`MAEKON_DEV_BUNDLE_FEATURES`:

```bash
# Login-capable debug bundle
MAEKON_DEV_BUNDLE_FEATURES=server ./scripts/build-macos-dev-bundle.sh

# Login-capable demo/QC bundle with a fresh profile and Keychain service
MAEKON_DEV_BUNDLE_FEATURES=server \
  MAEKON_DEV_QC_FLAVOR=qc-demo-20260827-a1 \
  ./scripts/build-macos-dev-bundle.sh

# Default bundle — no sign-in compiled in (unchanged behaviour)
./scripts/build-macos-dev-bundle.sh
```

Use a fresh `qc-*` or `tc-*` value for every rebuilt demo/QC artifact. The
build script first runs `preflight-macos-dev-keychain.sh` in read-only mode,
then embeds that flavor into the debug binary. The embedded value wins over
the process environment, including a normal LaunchServices `open -n` start,
so the app resolves a profile and Keychain service such as
`maekon-qc-demo-20260827-a1` instead of the shared `maekon-dev` namespace.
The preflight fails if the target profile already exists; it never queries,
approves, deletes, or changes a Keychain item. Choose another fresh flavor
instead of removing old state.

After building, launch the reported `.app` with `open -n`. Screen Recording
and Accessibility remain separate human TCC grants. For a sanitized
same-build machine-readable receipt, run the exact `Runtime receipt:` command
printed by the build script and confirm its `appFlavor` matches the embedded
QC flavor.

The script reports what it actually produced, and fails if the artifact does
not match the features you asked for:

```
Capability: server=on
Login: AVAILABLE — Sign in (/login) and Settings > General > Account render the form.
OK: artifact capabilities match the requested feature set.
```

You can re-check any bundle later without rebuilding it. This reads a marker
compiled into the binary by `src-tauri/src/build_capabilities.rs`, so it
reports what the artifact *is*, not what the build was asked for:

```bash
./scripts/verify-bundle-capabilities.sh "target/debug/bundle/macos/Maekon Dev.app"
```

> Before #9659 the bundle script did not forward `--features` at all, so this
> was the only documented `.app` route and it silently produced a build in
> which sign-in was not compiled — indistinguishable from a login-capable one
> until someone tried to log in. If you are preparing a demo, run the check
> above on the artifact you are about to install.

For headless CI/remote debug sessions where macOS tray bootstrap can fail due missing WindowServer:
```bash
MAEKON_DISABLE_TRAY=1 ./scripts/cargo-cache.sh run -p maekon-app -- --offline --gui
```
Use this only for non-interactive smoke/debug paths.

### Test

```bash
# Rust tests
./scripts/cargo-cache.sh test --workspace
# Build-cache wrapper regression
./scripts/test-cargo-cache.sh

# E2E tests — web dashboard
cd crates/maekon-web/frontend && pnpm test:e2e

# Lint (policy: zero warnings in CI)
./scripts/cargo-cache.sh clippy --workspace

# Format check
./scripts/cargo-cache.sh fmt --check

# Language / i18n quality checks
./scripts/check-language.sh
# i18n-only check
./scripts/check-language.sh i18n
# scope-limited scan (example)
./scripts/check-language.sh non-english --path crates/maekon-web/frontend/src
# Optional: strict mode (fails on hardcoded UI copy warnings too)
./scripts/check-language.sh --strict-i18n
```

### macOS WindowServer Smoke (Self-hosted)

For real macOS GUI bootstrap verification with a live WindowServer session, run:
- Workflow: `.github/workflows/macos-windowserver-gui-smoke.yml`
- Runner labels: `self-hosted`, `macOS`, `windowserver`

## Installation

Full install guide:
- English: [`docs/install.md`](./docs/install.md)
- Korean: [`docs/install.ko.md`](./docs/install.ko.md)

### Quick Install (Terminal)

> This source snapshot targets prerelease `v0.0.1-rc.14`. Run the commands below
> only after the matching GitHub Release publishes its assets. GitHub's `latest`
> stable URL is not available until the first stable release.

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

### Release Assets

Download from [Releases](https://github.com/pseudotop/maekon-client/releases):

The release-candidate source version is `v0.0.1-rc.14`. This table documents
the expected asset names used by the installer, updater, checksum, and signature
flows; the matching GitHub Release is the publication authority.

Maekon is the app display name. Current release filenames intentionally retain
`maekon-*` for installer, updater, and checksum compatibility.

| Platform | File |
|--------|------|
| macOS Universal (DMG installer) | `maekon-macos-universal.dmg` |
| macOS Universal (PKG installer) | `maekon-macos-universal.pkg` |
| macOS Universal | `maekon-macos-universal.tar.gz` |
| macOS Apple Silicon | `maekon-macos-arm64.tar.gz` |
| macOS Intel | `maekon-macos-x64.tar.gz` |
| Windows x64 (zip) | `maekon-windows-x64.zip` |
| Windows x64 (MSI) | `maekon-app-*.msi` |
| Linux x64 (DEB package) | `maekon-*.deb` |
| Linux x64 | `maekon-linux-x64.tar.gz` |

## Configuration

### Environment Variables

Compatibility note: `MAEKON_*` environment variables, the `maekon` CLI command,
`com.maekon.app`, and existing config/data paths remain stable technical
identifiers for this release line.

| Variable | Description | Default |
|------|------|--------|
| `MAEKON_TESSDATA` | Tesseract data path | (optional) |
| `MAEKON_DISABLE_TRAY` | Skip system tray initialization (headless CI/remote GUI smoke only) | `0` |
| `RUST_LOG` | Log level | `info` |

Sign-in credentials are not read from the environment. Sign in from the
**Sign in** screen (`/login`, reachable from the command palette) or from
**Settings → General → Account** — both render the same form, and both require a
build with `--features server`. The server URL is configured under
**Settings → Advanced → Network & Server**.

### Config File

| Platform | Path |
|---|---|
| Linux | `~/.config/maekon/config.json` |
| macOS | `~/Library/Application Support/maekon/config.json` |
| Windows | `%APPDATA%\maekon\config.json` |

The `maekon` segment is the app directory name. It gains a suffix when
`MAEKON_APP_FLAVOR` is set — and **debug builds set `MAEKON_APP_FLAVOR=dev`
themselves** (`src-tauri/src/runtime_flavor.rs`) so a locally
built client never opens the released app's profile. A debug build on macOS
therefore reads `~/Library/Application Support/maekon-dev/config.json`.

> Earlier revisions of this README named
> `~/Library/Application Support/com.maekon.app/`. That was never a real path:
> `com.maekon.app` is the macOS bundle identifier, while the data directory
> comes from `APP_DIR_NAME = "maekon"`
> (`crates/maekon-core/src/config_manager/path_resolution.rs`). The Windows
> entry likewise carried a spurious `\agent` segment.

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

## Architecture

A Cargo workspace with adapter crates following Hexagonal Architecture (Ports & Adapters). Since v0.1.5 the main binary entry point is `src-tauri/` (Tauri v2), which hosts the existing React dashboard in a WebView shell.

```
maekon-client/
├── src-tauri/              # Tauri v2 binary entry point (main binary, v0.1.5+)
│   ├── src/
│   │   ├── main.rs         # Thin binary shim; calls maekon_app::run()
│   │   ├── tray.rs         # System tray menu
│   │   ├── commands/       # Tauri IPC commands (directory module)
│   │   └── scheduler/      # 16-loop background scheduler (monitor, metrics, process, sync, heartbeat, aggregation, notification, focus, event_snapshot, oauth_refresh, analysis, cross_device_sync, coaching + conditional: health_check, suggestion_sse, suggestion_maintenance)
│   └── tauri.conf.json     # Tauri configuration
├── crates/
│   ├── maekon-core/       # Domain models + port traits + errors + config
│   ├── maekon-http-core/  # shared outbound HTTP mechanics
│   ├── maekon-integration/ # external integration adapters
│   ├── maekon-network/    # HTTP/SSE/WebSocket/gRPC, compression, auth
│   ├── maekon-suggestion/ # Suggestion reception and processing
│   ├── maekon-storage/    # SQLite local storage + schema migration
│   ├── maekon-monitor/    # System metrics, active window, activity tracking
│   ├── maekon-vision/     # Screen capture, delta encoding, OCR, PII filter
│   ├── maekon-web/        # Local web dashboard (Axum REST + React frontend)
│   ├── maekon-automation/ # Automation control, policy, audit logging
│   ├── maekon-analysis/   # LLM analysis pipeline, regime classification
│   ├── maekon-embedding/  # Vector embedding + INT8 quantization
│   ├── maekon-audio/      # Audio capture (cpal) + STT (Whisper + cloud)
│   ├── maekon-sandbox-worker/ # Out-of-process sandboxed automation action executor
│   ├── maekon-api-contracts/ # Shared API type contracts
│   └── maekon-lint/       # Workspace lint tool (language-check binary)
└── docs/
    ├── crates/             # Per-crate detailed documentation
    ├── architecture/       # ADR documents (ADR-001~ADR-019; see docs/architecture/ADR-*.md)
    └── migration/          # Migration documents
```

### Crate Documentation

| Crate | Role | Docs |
|----------|------|------|
| maekon-core | Domain models, port interfaces, config | [Details](./docs/crates/maekon-core.md) |
| maekon-http-core | shared outbound HTTP mechanics | [source](./crates/maekon-http-core/) |
| maekon-integration | external integration adapters | [source](./crates/maekon-integration/) |
| maekon-network | HTTP/SSE/WebSocket/gRPC, compression, auth | [Details](./docs/crates/maekon-network.md) |
| maekon-vision | Screen capture, delta encoding, OCR, PII filter | [Details](./docs/crates/maekon-vision.md) |
| maekon-monitor | System metrics, active windows, activity tracking | [Details](./docs/crates/maekon-monitor.md) |
| maekon-storage | SQLite storage, schema migration | [Details](./docs/crates/maekon-storage.md) |
| maekon-suggestion | Suggestion queue, SSE reception, feedback | [Details](./docs/crates/maekon-suggestion.md) |
| maekon-web | Local web dashboard (Axum REST + React) | [Details](./docs/crates/maekon-web.md) |
| maekon-automation | Automation control, policy, audit logging | [Details](./docs/crates/maekon-automation.md) |
| maekon-analysis | LLM analysis pipeline, regime classification | — |
| maekon-embedding | Vector embedding, INT8 quantization | — |
| maekon-audio | Audio capture, STT pipeline | — |
| maekon-sandbox-worker | Sandboxed automation action executor | — |
| maekon-api-contracts | Shared API type contracts | — |
| maekon-lint | Workspace lint tool (language-check) | — |

Full documentation index: [docs/crates/README.md](./docs/crates/README.md)

For contribution workflow, see [CONTRIBUTING.md](./CONTRIBUTING.md).

Documentation language and consistency rules are defined in [docs/DOCUMENTATION_POLICY.md](./docs/DOCUMENTATION_POLICY.md).
Translations: [한국어](./README.ko.md) | [日本語](./README.ja.md) | [简体中文](./README.zh-CN.md) | [Español](./README.es.md).
Korean companion policy doc: [docs/DOCUMENTATION_POLICY.ko.md](./docs/DOCUMENTATION_POLICY.ko.md).

## Development

### Code Style

- **Language**: English-first documentation with Korean companion docs for key public guides
- **Format**: `cargo fmt` default settings
- **Lint**: `cargo clippy` with 0 warnings

### Adding New Features

1. Define port traits in `maekon-core`
2. Implement adapters in the relevant crate
3. Wire DI in `src-tauri/src/lib.rs` and `src-tauri/src/setup/`; `main.rs` delegates to the library
4. Add tests

### Building Installers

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

## License

Apache License 2.0 — see [LICENSE](./LICENSE)

- [Contributing Guide](./CONTRIBUTING.md)
- [Code of Conduct](./CODE_OF_CONDUCT.md)
- [Security Policy](./SECURITY.md)

## Contributing

1. Fork
2. Create a feature branch (`git checkout -b feature/amazing`)
3. Commit your changes (`git commit -m 'Add amazing feature'`)
4. Push the branch (`git push origin feature/amazing`)
5. Open a Pull Request
