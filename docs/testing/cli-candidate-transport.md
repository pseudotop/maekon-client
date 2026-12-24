# CLI candidate transport and restriction contracts (#12457, #14261)

This document covers the shared bounded one-shot subprocess transport (#12838,
#14233) and the subscription-CLI candidate assessment runtime (#14261). It does
not activate user-facing GUI candidate recommendations or certify real user
accounts, model accuracy (#12423), or installed product GO gates (#12424/#12425).

## Enforced byte contracts

| Channel | Maximum accepted bytes | Overflow |
|---|---:|---|
| stdin prompt | 1,048,576 (candidate prompt envelope capped at 24,576) | Reject before copying; stop/reap the spawned direct child |
| stdout | 4,194,304 | Read at most limit + 1, reject and stop/reap |
| stderr | 262,144 | Independent concurrent drain with the same overflow rule |
| Codex last-message file | 4,194,304 | Check opened-file metadata and actual bytes; reject |
| Candidate JSON answer payload | 32,768 | Reject as `ResponseTooLarge` before JSON AST allocation |

The limits measure UTF-8/input bytes, not tokens or inference cost. The caller
already owns the input string; this helper cannot undo its earlier allocation.
Output buffers can reserve capacity above their length. This is not a total
process-memory quota or a limit on how much a CLI writes to disk.

A child can fill both output pipes before consuming stdin. Both readers, stdin
write/EOF and child wait run concurrently under one execution timer (#6262).
There are no separately detached writer/reader tasks. A supervisor owns the
direct child and observes caller cancellation even after the caller's future
has been dropped. Errors, timeout and cancellation drop the I/O futures, request
termination (`ContainedChild::terminate_tree`) and observe child wait with at
most one additional second of cleanup. If that wait cannot finish, cleanup
failure is reported; kill-on-drop remains a fallback. This does not promise
that a kernel-stuck process can always be reaped within the grace period.

Codex keeps the original invocation start time across schema preparation,
process collection and output-file reading. An already expired budget cannot
start a new process or return a late file or queued process result. A caller
that resumes after the deadline discards even an earlier completed result.
For legacy `SubprocessLlmProvider`, missing/empty output retains the existing
stdout fallback; for `SubprocessCliCandidateTransport` (#14261), Codex
`--output-last-message` must exist and be non-empty, and invalid, missing,
empty, oversize, non-UTF-8, or non-regular files fail closed without stdout
fallback.

The file is opened without following a final symlink/reparse point. Linux
x86_64/aarch64 and macOS use the documented fcntl `O_NOFOLLOW`/`O_NONBLOCK` ABI
values for each architecture, including nonblocking FIFO rejection; Linux
`O_NOFOLLOW` differs between x86_64 and aarch64. Windows uses
`FILE_FLAG_OPEN_REPARSE_POINT` plus `FILE_ATTRIBUTE_REPARSE_POINT` rejection.
Other platform combinations fail closed for output-file reads. The containing
temporary directory is owned by the invocation; this is not a general untrusted
filesystem path API.

## Subscription-CLI candidate restrictions and billing gates (#14261)

1. **Unmodified official CLI only, zero credential extraction**:
   `SubprocessCliCandidateTransport` hashes the regular executable on disk
   (`sha256:<64 lowercase hex>`) both during `observe_authority` and immediately
   before spawning. It never reads OAuth tokens, keychain entries, or CLI
   credential files, and never passes `--bare` to Claude Code (so official user
   login mechanisms continue to work without token relay).
2. **Version-and-digest restriction evidence (`VerifiedCliReleasePolicy`)**:
   `--sandbox read-only`, `--help` flag presence, or post-hoc output checks do
   not prove effective no-tools/MCP/plugin/hook restrictions. The default
   production `VerifiedCliReleasePolicy` is empty: uncertified local CLI
   installs report `CandidateReadiness::Unavailable` / `DecisionUnavailable::Rejected`
   with 0 inference spawns. Certified entries must attest all seven controls
   (`built_in_tools_disabled`, `mcp_disabled`, `plugins_disabled`,
   `hooks_disabled`, `managed_policy_compatible`, `internal_retry_disabled`,
   `model_fallback_disabled`). Claude candidate invocations pass `-p -`,
   `--tools ""`, `--strict-mcp-config`, an owned empty `--mcp-config`,
   `--disable-slash-commands`, `--no-session-persistence`, `--max-turns 1`,
   `--output-format json`, `--json-schema`, and `--model <pinned_model>`. Codex
   candidate invocations pass `exec`, `--sandbox read-only`, `--ephemeral`,
   `--skip-git-repo-check`, `--color never`, `-C <owned_temp_dir>`,
   `--output-schema`, `--output-last-message`, `--model <pinned_model>`, and
   `-` without `--ignore-user-config`.
3. **Availability, authentication, and billing mode separation (`CliAccountMode`)**:
   - Codex probes read-only `app-server` `account/read` (`refreshToken: false`):
     `account.type == "chatgpt"` maps to `VerifiedSubscription`
     (`IncludedSubscription`), `apiKey` maps to `AuthenticatedMeteredApiKey`
     (`MeteredApi`, rejected by subscription CLI policy), `amazonBedrock` maps
     to `Unavailable`, and `requiresOpenaiAuth: false` maps to
     `AuthenticatedUnknownBilling` (`UnknownCost`).
   - Claude probes `claude auth status` JSON: plain `{"loggedIn": true}` without
     verified first-party OAuth + subscription tier (`pro`/`max`/`team`/`enterprise`)
     and `apiKeySource` absent/`"none"` stays `AuthenticatedUnknownBilling`
     (`UnknownCost`). API-key sources (`ANTHROPIC_API_KEY`, `api_key`) map to
     `AuthenticatedMeteredApiKey`, and `bedrock`/`vertex`/`foundry` map to
     `Unavailable`.
4. **Strict untrusted prompt boundary and strict candidate JSON decoding**:
   - Goal and sanitized candidate labels are placed exclusively in the
     `SegmentedPrompt` nonce-fenced untrusted region with role markers defused.
   - `decode_codex_candidate_output` and `decode_claude_candidate_output` use a
     recursive unique-key JSON deserializer (`StrictJson`) with
     `Deserializer::end()`. Duplicate keys (including Unicode-escaped keys),
     extra fields, trailing JSON, markdown code fences, non-single-turn
     envelopes (`num_turns != 1`), non-empty `tools`/`mcp_servers`/`tool_uses`/`permission_denials`,
     and `modelUsage` drift away from `pinned_model` all fail closed as
     `InvalidResponse` with zero fragment recovery while preserving observed
     token `DecisionUsage`.
5. **Single original approval deadline, no retries, no cross-call output cache**:
   - `CliCandidateAssessment` binds every call to
     `min(binding.deadline, approval.expires_at, authority.valid_until)`,
     requires `CandidateTrigger::UserRequest` and
     `AiAccessMode::ProviderSubscriptionCli`, acquires bounded concurrency
     (`SubprocessAdmissionGate`) within that remaining deadline before spawning,
     re-observes CLI authority before reservation and after completion to detect
     mid-flight auth/billing/binary drift, never retries on 429/quota/login/timeout,
     never falls back across providers or paid APIs, never caches CLI outputs
     across calls, and commits durable `BeforeAttempt`/`AfterAttempt` SQLite
     audit records preserving `CliCostUncertainty` (`NotSpawned`,
     `SubscriptionQuotaUnobserved`, `UnknownUsageAndQuota`).

## Verification and remaining boundaries

Owned `std`-only fake executables compiled with `rustc` exercise real pipes,
EOF, exact caps, runaway output floods, non-consuming stdin with 429/quota and
login failures (verifying 1 invocation and 0 retries), duplicate/extra/trailing/fenced
JSON rejection, forbidden tool and model-drift envelopes with preserved token
usage, concurrency semaphore saturation, deadline expiry, binary digest
tampering, and pre/mid-flight auth-mode drift. Zero real user CLI binaries,
credentials, accounts, models, or network endpoints are called in tests.

Remaining boundaries outside #14261:

- Frozen corpus model accuracy and comparative provider arm evaluation remain in
  #12423 (`build_candidate_assessment_runtime_with_cli_transport` provides the
  offline-injectable composition hook).
- Real-account release certification, user-facing recommendation UI freshness,
  and installed-package acceptance remain in #12424 and #12425.

## Local verification

- **2026-12-08 (Linux x86_64, transport slices #12838 / #14233)**:
  `cargo test --locked -p maekon-app -- --test-threads=2` (1,981 passed),
  `cargo clippy --locked -p maekon-app --all-targets -- -D warnings`,
  `cargo test --locked -p maekon-lint` (203 passed), and 6 separately compiled
  fault controls verified and restored byte-for-byte.
- **2026-12-17 (Windows 11 x86_64, #14261 restriction & billing runtime)**:
  Native Windows execution of `maekon-core` (`candidate_cli` unit + boundary
  tests and `cargo-mutants --in-diff`), `maekon-app` (`subprocess_provider::candidate_cli`
  compiled fake-executable tests + `provider_adapters::cli_candidate_assessment`
  durable SQLite audit and drift tests + `bounded_output` Windows reparse-point
  and pipe tests), strict Clippy (`-D warnings`), and house-style gates.
