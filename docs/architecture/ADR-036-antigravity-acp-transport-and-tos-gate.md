[English](./ADR-036-antigravity-acp-transport-and-tos-gate.md) | [한국어](./ADR-036-antigravity-acp-transport-and-tos-gate.ko.md)

# ADR-036: Antigravity ACP Transport and Subscription ToS Gate

**Status**: Proposed (Experimental Surface — Step 1–4b implemented & P10 clean-VM probe observed)
**Date**: 2026-12-03 (Updated: 2026-12-05)
**Scope**: `crates/maekon-core/src/provider_surface_catalog/`, `crates/maekon-core/src/ports/acp_discovery.rs`, `crates/maekon-network/src/acp/`, `crates/maekon-web/src/handlers/acp_discovery.rs`, `crates/maekon-web/frontend/src/`, `src-tauri/src/subprocess_provider/`, `src-tauri/src/session_manager/`, `specs/providers/provider-surface-catalog.json`
**Related**: ADR-009 (client architecture baseline), ADR-019 (error codes), ADR-024 (conversation content guard port), ADR-025 (Codex subscription ToS gate)
**Implementation**: `#14112` (Step 1 contract), `#14116` (Step 2 transport + Windows Job Object + catalog), `#14124` (Step 3 `AcpSession` + approval gate + factory/trust wiring), `#14130` (Step 4a `/api/ai/providers/acp-discovery` + `session/new` auth probe), `#14135` (Step 4b Settings ACP picker + `AgentApprovalModal` + 5-locale i18n), `#14137` (clean-VM P10 unauthenticated observation & live smoke evidence)

> **This is an engineering architecture and Terms-of-Service *risk* analysis, not legal advice.** Items touching consumer subscription governance mirror ADR-025's conservative-safe defaults and require explicit human/legal review before promoting beyond experimental status.

---

## Context

`specs/providers/provider-surface-catalog.json` currently tracks `provider_surface.google.antigravity_cli` as a legacy `manual_chat_gui` surface (`executable_candidates: ["antigravity"]`, `supports.llm: false`, `json_output_supported: false`) because earlier IDE-bundled builds had no headless protocol.

The standalone Antigravity CLI (`agy`, observed on `1.5.20` and auto-updated to `1.5.23` on Windows 11 x64 during design verification) now ships an official **Agent Client Protocol (ACP)** stdio server (`agy acp --stdio`) in addition to non-interactive print mode (`agy -p --output-format json|stream-json`).

Integrating `agy` into Maekon solves a real desktop resource constraint — on 16 GiB RAM laptops, running 7B–8B local models alongside desktop workloads causes memory pressure — while letting users bring their existing CLI subscription without exposing API keys or duplicating billing. However, empirical falsification probes against live `agy 1.5.20`/`1.5.23` exposed four load-bearing constraints that must be locked before any transport code lands:

1. **ACP wire format differs from Codex `app-server`**: `agy acp --stdio` requires `"jsonrpc": "2.0"` on the wire, and inbound `session/request_permission` requests use **string JSON-RPC IDs** (e.g. `"1"`), whereas `maekon-network::codex_app_server` omits `"jsonrpc"` and deserializes `id: Option<u64>`.
2. **ACP does not guarantee `tools_enabled = false`**: in falsification tests (`agy acp --stdio --include-default-customizations=false --sandbox` in an empty temporary `cwd`), `run_command` triggered an inbound `session/request_permission` request, but `view_file` (including paths outside `cwd`) and `write_to_file` (inside `cwd`) executed without asking host permission, and a project-scoped `cwd/.gemini/settings.json` deny rule did not block them.
3. **CLI auto-updates frequently**: `agentInfo.version` moved from `1.5.20` to `1.5.23` (adding `sessionCapabilities.fork`) during a single verification session, so hard version equality gates would break working installs.
4. **Print mode `-p -` does not read stdin**: `agy -p -` treats `"-"` as a literal prompt string, and passing screen context in `argv` would violate Maekon's process-table PII rule (`src-tauri/src/subprocess_provider/llm_provider.rs`) and hit the Windows 32 KiB `CreateProcess` command-line limit.

---

## Decision

### 1. Adopt universal ACP stdio (`acp_stdio`) as the primary conversation transport

Add `SubprocessInvocationMode::AcpStdio` (`"acp_stdio"`) and `SubprocessAuthProbeMode::AcpInitialize` (`"acp_initialize"`) to `maekon-core::provider_surface_catalog`.

- The transport adapter lives in `maekon-network::acp` (sibling to `codex_app_server`, with no dependency on `maekon-automation`, `maekon-storage`, or `tauri`).
- The JSON-RPC 2.0 codec always writes `"jsonrpc": "2.0"` and accepts both integer and string request IDs (`enum RpcId { Int(u64), Str(String) }`).
- Prompts travel exclusively over `stdin` (`session/prompt`), keeping prompt content and PII out of the OS process table and avoiding Windows `argv` length limits.
- Native ACP capabilities (`availableModels`, `availableModes`, `configOptions`, `promptCapabilities.image`, `session/load`/`resume`/`close`) are consumed from `initialize` and `session/new` responses rather than hard-coded per version.
- Version checks (`agentInfo.version` vs `agy --version`) follow ADR-025's **inform-only** policy: log drift and known-bad substrings as warnings; never hard-block a working session on semver prose.

**Rationale**: Building a clean ACP 2.0 transport mirrors the Paseo/Zed/JetBrains integration model and generalizes to any future ACP-compliant CLI (e.g., Copilot CLI, OpenCode) without duplicating session plumbing.

### 2. Preserve `antigravity_cli` and add sibling surface `provider_surface.google.antigravity_acp`

Keep `provider_surface.google.antigravity_cli` (`manual_chat_gui`) intact for backward compatibility with existing catalog and capability tests. Introduce the live `provider_surface.google.antigravity_acp` entry (`stability: "experimental"`, `preferred_for_product_auth: false`, `executable_candidates: ["agy"]`, `app_server_args: ["acp", "--stdio", "--sandbox", "--include-default-customizations=false"]`) in the follow-up PR that ships `maekon-network::acp` and its fake-ACP CI contract tests (mirroring `#4864` / `#4865` so `ci_fake_cli_contracts` never references nonexistent tests).

**Rationale**: Avoids fabricating placeholder CI test names and keeps legacy manual-GUI detection tests green while allowing independent experimental rollout.

### 3. Enforce fail-closed tool, approval, and PII boundaries

- **`tools_enabled = false` is rejected fail-closed (`#12094`)**: `InvocationPolicy::resolve` MUST deny `AcpStdio` sessions when `SessionConfig.tools_enabled == false`, because ACP cannot prove that built-in file tools or user-level CLI settings are sealed.
- **Conversation-only, human-attended sessions**: `AcpStdio` resolves to `None` in `subprocess_provider::runtime` (no headless one-shot OCR/LLM or unattended background automation runtime). Every `AcpSession` is wrapped in `Auditing -> GuardedConversationSession` (ADR-024 PII guard).
- **Fail-closed permission gating**: inbound `session/request_permission` requests route through Maekon's core `ApprovalDecider` (policy lookup -> audit log -> UI confirmation modal). Only `allow_once` or `reject_once` / `cancelled` outcomes are returned; `allow_always` is never auto-selected by default.
- **Process-tree lifecycle on all OSes**: Unix uses a dedicated process group (`setsid`/`setpgid`) reaped on drop; Windows uses a Win32 Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) so `agy acp` and its child language server never survive Maekon shutdown or session drop.

**Rationale**: Empirical falsification proved that relying on ACP client capabilities or `cwd/.gemini/settings.json` alone leaks out-of-`cwd` reads and in-`cwd` writes. Locking the boundary in `InvocationPolicy`, `ApprovalDecider`, and OS process-tree reaping prevents silent privilege escalation or orphan processes.

### 4. Subscription ToS & Credential Governance (ADR-025 parity)

- **`host_injects_token: false` (invariant)**: `agy` owns Google OAuth end-to-end (`agy acp --login`). Maekon NEVER reads, persists, relays, or injects Google OAuth tokens.
- **Per-human local binding**: single local user's installed `agy` CLI only; no multi-user proxy or token sharing.
- **Usage attribution**: `initialize.params.clientInfo.name = "maekon"` is wired and contract-tested.
- **429 / quota policy**: classify rate-limit / quota exhaustion distinctly; back off and surface to the user without silently re-routing to another surface to circumvent limits.
- **Captured screen content**: local models (Ollama) or API-key surfaces remain the data-governance default for captured screen context; using a consumer CLI subscription surfaces an explicit `tos_notes` disclosure.

**Rationale**: Matches the governance bar already accepted in ADR-025 for `provider_surface.openai.codex_app_server`.

---

## Consequences

### Positive

- Unlocks Antigravity (`agy`) models on Windows, macOS, and Linux with zero local LLM RAM footprint and zero `argv` PII exposure.
- Establishes a reusable ACP client layer in `maekon-network` and unblocks Windows Job Object process-tree reaping (also needed by Codex `app-server` `#4865`).
- Prevents premature coupling: Step 1 lands clean enum/OpenAPI contracts while keeping all existing providers untouched.

### Negative

- `AcpStdio` cannot serve unattended background tasks or `tools_enabled = false` callers; those callers must stay on local Ollama, API-key providers, or a future stdin-verified print adapter.
- Unauthenticated `agy acp` `session/new` error shapes could not be triggered on an already-logged-in Windows host (OS credential persistence); Step 3/4 must record the exact unauthenticated error code on a clean VM before marking `AcpInitialize` auth probes GA.

### Neutral

- `provider_surface.google.antigravity_cli` stays unchanged in `provider-surface-catalog.json` as `manual_chat_gui`.
- `POST /api/ai/providers/acp-discovery` is mounted strictly on the loopback `/api` router (`require_local_auth`) and never exposed on `/integration/v1`, running bounded `initialize` → `session/new` (ephemeral empty `cwd`) → `session/close` + drop reap to surface live `agy` `availableModels`, `availableModes`, and `configOptions` (`model`, `thought_level`, `mode`).
- `AgentApprovalModal` generalizes the overlay approval UI across Codex and ACP while preserving `CodexApprovalModal`, `codex:approval-request`, and `respond_codex_approval` compatibility.

---

## Alternatives Considered

**A. Use `agy -p --output-format json --settings <deny-all>` as the primary integration.**
Rejected as primary: while `--settings` deny rules did block both out-of-`cwd` reads and in-`cwd` writes in falsification tests, `-p -` does not read stdin (exposing prompts in `argv` and hitting Windows 32 KiB limits), and `--input-format stream-json` requires a separate unverified input event contract. Print mode remains an optional follow-up (Step 5) for stateless structured-JSON calls only after stdin delivery is verified.

**B. Reuse `maekon-network::codex_app_server` wire codec directly for ACP.**
Rejected: Codex `app-server` omits `"jsonrpc": "2.0"` and assumes numeric `u64` IDs, whereas `agy acp` requires `"jsonrpc": "2.0"` and emits string request IDs (`"1"`). Sharing a process-tree helper (`process_tree`) while keeping protocol codecs distinct avoids regressions in Codex integration tests.

**C. Replace `provider_surface.google.antigravity_cli` in place.**
Rejected: existing unit tests and 5-locale i18n copy bind `provider_surface.google.antigravity_cli` to `manual_chat_gui` detection for the legacy `antigravity` binary. Adding a sibling `provider_surface.google.antigravity_acp` surface mirrors `codex_app_server` beside `codex_exec` with zero churn.

---

## Implementation Status & Remaining Follow-ups

1. **Completed — Step 1 (`#14112`), Step 2 (`#14116`), Step 3 (`#14124`), Step 4a (`#14130`), Step 4b (`#14135`)**:
   - `SubprocessInvocationMode::AcpStdio`, `SubprocessAuthProbeMode::AcpInitialize`, and `provider_surface.google.antigravity_acp` catalog contract.
   - `maekon-network::acp` JSON-RPC 2.0 transport (`RpcId::Int|Str`), `process_tree` (Unix PGID + Windows Job Object), `AcpSession`, `AcpApprovalDecider` fail-closed gate, `trust.rs` allowlist (`%LOCALAPPDATA%\agy\bin`, `MAEKON_AGY_ALLOWED_DIRS`), and `initialize` → `session/new` → `session/close` auth probe & metadata discovery (`POST /api/ai/providers/acp-discovery`, verified against live `agy 1.5.23`).
   - Settings UI dynamic ACP model/mode/thought_level discovery (`ProviderWizard.tsx` + `LlmEndpointConfig.tsx`), generalized fail-closed `AgentApprovalModal`, and 5-locale i18n (`en`, `ko`, `es`, `ja`, `zh-CN`).
2. **Observed — Clean-VM unauthenticated probe (P10, `#14137`) & host live smoke (`main` `6257c73e9d`, `agy 1.5.23`)**:
   - **Clean Windows 11 26100 Hyper-V Sandbox VM** (zero credentials, no `.gemini` or `%LOCALAPPDATA%\agy` profile, exercised with production `maekon_network::acp` transport after host positive control):
     - `initialize` succeeds without spawning a browser process (`protocolVersion: 1`, `agentInfo: Antigravity ACP Server 1.5.23`, `authMethods` 4 entries) — confirming why `acp_auth_probe` must probe through `session/new`.
     - `session/new` fails immediately with JSON-RPC 2.0 `AcpRpcError { code: -32000, message: "Authentication required", data: None }`.
     - Production error mapping verified with zero code gaps: `map_acp_transport_error` -> `CoreError::Auth(Failed)` -> HTTP `401` on `POST /api/ai/providers/acp-discovery` -> Settings UI `settings.ai.acpAuthRequired`; `acp_auth_probe::classify_acp_rpc_error_status` -> `SubprocessCliAuthStatus::Unauthenticated` (`cli_acp_auth_required`).
   - **Signed-in Windows 11 x64 host live smoke**: loopback `POST /api/ai/providers/acp-discovery` returned `200 OK` (20 live models, 4 modes, `thought_level` `low|medium|high|xhigh`, non-ACP negative control `400 Bad Request`); live `AcpSession::connect_with_approval` escalated a command execution `session/request_permission` (string ID `"1"`) to `UiApprovalHook`, declined fail-closed, logged `codex.approval.command.denied`, and reaped all child PIDs via Windows Job Object (`0` orphan children).
3. **Remaining before GA promotion**:
   - Explicit human/legal ToS sign-off before promoting `provider_surface.google.antigravity_acp` beyond `experimental` (per ADR-025 precedent).
   - **Optional — Step 5 Stateless Print JSON adapter**: verify `agy --input-format stream-json` stdin event schema so one-shot structured-JSON calls keep zero PII in `argv` alongside `--settings` deny-all rules.

---

## Related Docs

- `docs/architecture/ADR-024-conversation-content-guard-port.md` — outbound conversation PII guard
- `docs/architecture/ADR-025-codex-chatgpt-subscription-tos-gate.md` — subscription CLI ToS & governance precedent
- `docs/qa/provider-cli-compatibility-matrix.md` — CLI compatibility matrix & drift policy
- `docs/qa/provider-cli-output-contracts.md` — CLI output contract baseline
