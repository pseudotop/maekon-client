[English](./README.md) | [한국어](./README.ko.md)

# Architecture Decision Records (ADR) 레지스트리

Architecture Decision Records 는 `client-rust` 워크스페이스의 단일 아키텍처 결정을 기록합니다. *무엇* 을 결정했고 *왜* 했는지의 authoritative 레코드입니다. 구현 상세는 companion implementation record 에 두며 ADR 자체에는 두지 않습니다.

## 레지스트리 범위

이 공개 ADR 레지스트리는 Maekon 데스크톱 클라이언트만 다룹니다: Tauri,
IPC, Rust 런타임 crate, privacy/policy gate, local-first integration surface.
ADR 번호는 이 레지스트리 안에서만 의미가 있으며 전역 ONESHIM 아키텍처
번호로 해석하지 않습니다.

신규 ADR 은 공개 Maekon 클라이언트 워크스페이스의 결정을 바꿀 때만 이
레지스트리에 추가합니다.

## 새 ADR 작성

1. [`ADR-TEMPLATE.md`](./ADR-TEMPLATE.md) (또는 한국어 companion `ADR-TEMPLATE.ko.md`) 읽기.
2. 아래 레지스트리의 다음 미사용 ID 로 `ADR-XXX-<kebab-case-title>.md` 복사.
3. 모든 필수 헤더 + Context / Decision / Consequences / Alternatives 섹션 채우기.
4. PR open; `Status` 는 `Draft` 또는 `Proposed` 로 시작.
5. 승인 후 `Accepted` 로 변경. 동시 구현 시 `Implementation` 필드에 코드 포인터 기재.
6. 아래 레지스트리 테이블에 등록.

## 레지스트리

| ID | 제목 | Status | Scope |
|----|------|--------|-------|
| [001](./ADR-001-rust-client-architecture-patterns.md) | Rust Client Architecture Patterns | Accepted | 전체 워크스페이스 |
| [002](./ADR-002-os-gui-interaction-boundary.md) | OS GUI Interaction Boundary and Runtime Split (2026-09-20 guarded candidate decision update) | Accepted | core / automation / vision / web / src-tauri; network decision adapter |
| [003](./ADR-003-directory-module-pattern.md) | Directory Module Pattern for Large Source Files | Accepted | 모든 crate |
| [004](./ADR-004-tauri-v2-migration.md) | Tauri v2 Migration (iced → Tauri v2 + WebView) | Accepted | Desktop shell |
| [005](./ADR-005-tauri-governance.md) | Tauri v2 Governance | Accepted | `src-tauri/tauri.conf.json`, permissions |
| [006](./ADR-006-ipc-command-contract.md) | Tauri IPC Command Contract | Accepted | `src-tauri/src/commands/` |
| [007](./ADR-007-async-runtime-safety-patterns.md) | Async Runtime Safety Patterns | Accepted | tokio 사용 전체 crate |
| [008](./ADR-008-network-resilience-patterns.md) | Network Resilience Patterns | Accepted | `maekon-network` |
| [009](./ADR-009-client-architecture-baseline.md) | Client Architecture Baseline | Accepted | `maekon-app` 패키지, web, integration runtime |
| [010](./ADR-010-local-integration-harness-boundary.md) | Local Integration Harness Boundary | Accepted | Integration harness |
| [011](./ADR-011-standalone-analysis-pipeline.md) | Standalone Analysis Pipeline | Accepted | `maekon-analysis`, AnalysisProvider 포트 |
| [012](./ADR-012-adaptive-tiered-memory.md) | Adaptive Tiered Memory | Accepted | Adaptive trigger, regime manager |
| [013](./ADR-013-llm-summary-vector-rag.md) | LLM Segment Summary + Vector RAG | Accepted | Embedding pipeline, vector store |
| [014](./ADR-014-tauri-managed-state-boundary.md) | Tauri Managed State Boundary | Accepted | `src-tauri` managed state |
| [015](./ADR-015-frame-storage-port.md) | Frame Storage Port Abstraction | Accepted | core 포트, storage 어댑터 |
| [016](./ADR-016-config-change-bus.md) | Config Change Bus | Accepted | `ConfigManager`, runtime 구독자 |
| [017](./ADR-017-feedback-signal-sink.md) | FeedbackSignalSink | Accepted | core 포트, suggestion, analysis |
| [018](./ADR-018-regime-manager-persistence.md) | RegimeManager Persistence | Accepted | core 포트, storage, analysis |
| [019](./ADR-019-error-code-infrastructure.md) | Error Code Infrastructure + AWS Bedrock Intentional Non-Support | Accepted | 전체 crate — wire-format error code |
| [020](./ADR-020-macos-private-api-policy.md) | macOS Private API 정책 (`macOSPrivateApi: true`) | Accepted | `src-tauri/tauri.conf.json`, `src-tauri/src/magic_overlay.rs` |
| [021](./ADR-021-config-consent-core-placement.md) | Config 및 Consent Core 배치 | Accepted | `ConfigManager`, `ConsentManager`, runtime wiring |
| [022](./ADR-022-client-id-generation-ulid.md) | 클라이언트 ID 생성 — prefix+ULID 규칙 | Accepted | 전체 crate — 엔티티 ID 생성 |
| [023](./ADR-023-local-symbolic-memory-graph.md) | Standalone 클라이언트용 로컬 심볼릭 메모리-그래프 레이어 | Accepted | `maekon-storage` (v34), `maekon-core` ports/models (substrate landed) |
| [024](./ADR-024-conversation-content-guard-port.md) | 대화 콘텐츠 가드 포트 | Accepted | `provider_adapters/guarded_conversation.rs`, `session_manager/factory.rs`, `ConversationSession` 포트 |
| [025](./ADR-025-codex-chatgpt-subscription-tos-gate.md) | OpenAI Codex / ChatGPT 구독 ToS 게이트 (App-Server 경로) | Accepted | `provider-surface-catalog.json`, `session_manager/factory.rs`, `provider_adapters/llm_resolver.rs` |
| [026](./ADR-026-async-storage-convergence-consent-port.md) | 비동기 스토리지 수렴 + 객체 안전 ConsentManagerPort | Accepted | `maekon-core` 스토리지 포트 + `consent.rs`, `maekon-storage/src/sqlite`, `maekon-web`, `focus_analyzer` |
| [027](./ADR-027-suggestion-action-binding.ko.md) | 제안 액션 바인딩 (파생 방식, 게이트 보존) | Accepted | `maekon-core` `intent/workflow.rs` 파생 헬퍼, `src-tauri/commands/suggestions/`, overlay Run 어포던스 |
| [028](./ADR-028-durable-task-lifecycle-boundary.ko.md) | 영속 Task Lifecycle 경계 | Accepted | `maekon-core` task 모델/포트, `maekon-storage`, `src-tauri`, `maekon-web` |
| [029](./ADR-029-extension-package-runtime-boundary.ko.md) | Extension Package와 Runtime 경계 | Accepted | `maekon-core` extension 계약, trust 재사용, `src-tauri`, extension-facing UI/API |
| [030](./ADR-030-work-context-envelope-convergence.ko.md) | Work Context Envelope와 수렴 | Accepted | `maekon-core` work-context 모델/포트, 향후 암호화 ledger, timeline/task/memory evidence projection |
| [031](./ADR-031-extension-authorization-account-boundary.ko.md) | Extension Authorization과 Account 경계 | Accepted | `maekon-core` authorization broker, account-scoped OAuth/Keychain, readiness UI/API |
| [032](./ADR-032-memory-graph-generation-input-contract.ko.md) | Memory-Graph Generation-Input 계약 | Accepted | `maekon-analysis`, `maekon-suggestion`, `maekon-core` ports/consent/prompt-assembly, `maekon-network` analysis client |
| [033](./ADR-033-memory-vault-mirror.ko.md) | Memory Vault Mirror — 사용자 소유 로컬 마크다운 표면 | Accepted | `maekon-core` consent/config/port, `maekon-analysis` writer, `maekon-storage` vault_mirror_state, erase 오케스트레이터(`src-tauri`, `maekon-web`) |

| [034](./ADR-034-http-core-extraction.ko.md) | `maekon-http-core` — 어댑터 아래의 공용 아웃바운드 HTTP 기반 | Proposed | 신규 crate `maekon-http-core`, 소비자가 되는 `maekon-network`, 향후 `maekon-integration` |
| [035](./ADR-035-release-pipeline-determinism.ko.md) | 릴리스 파이프라인 결정성 — 비싼 단계 이전에 판정한다 | Accepted | 릴리스 체크리스트와 게이트, release-decision 증거, 툴체인 결정성, 공개 export, 태그에서 자산까지의 경로 |
| [036](./ADR-036-antigravity-acp-transport-and-tos-gate.ko.md) | Antigravity ACP 전송 및 구독 ToS 게이트 | Proposed | `provider_surface_catalog`, 향후 `maekon-network::acp`, `subprocess_provider`, `session_manager`, `provider-surface-catalog.json` |
| [037](./ADR-037-event-only-managed-capture-gate.ko.md) | 화면 캡처 관문과 활동 사건 수집 관문의 분리 | Accepted | `maekon-core::capture_gate`, `maekon-core::config::managed`, `src-tauri/src/scheduler`, `docs/contracts/managed.schema.json` |

**다음 가용 ID**: `ADR-038`.

## 컨벤션 요약

전체 authoritative 템플릿은 [`ADR-TEMPLATE.md`](./ADR-TEMPLATE.md) 참조. 핵심 규칙:

1. **파일명**: `ADR-XXX-<kebab-case-title>.md`; 한국어 companion 은 `.ko.md` 추가.
2. **헤더 필드** (순서): `Status`, `Date`, `Scope`, 선택 `Supersedes` / `Superseded by` / `Related` / `Implementation`.
3. **Status 키워드**: `Draft` → `Proposed` → `Accepted`. 종료 상태: `Superseded` (새 ADR 링크), `Deprecated` (대체 없음; rationale 필요).
4. **`Accepted` ADR 조용히 수정하지 말 것.** 실질적 변경은 새 ADR (`Supersedes`) 또는 `## Update YYYY-MM-DD` sub-section.
5. **최소 섹션**: Context, Decision, Consequences, Alternatives Considered.
6. **코드 예시**: canonical form 만 보이기, 전체 사용 예 나열 금지. 수백 줄 인라인 대신 `crates/.../path.rs:line` 링크.
7. **한국어 companion**: 공개 기여자가 읽을 가능성이 있는 ADR 은 필수. 운영 내부 ADR 은 팀이 영문 기본이면 생략 가능.

## Status 키워드 레퍼런스

| 키워드 | 의미 |
|-------|------|
| `Draft` | 저자가 여전히 iterate 중; 리뷰 대상 아님. |
| `Proposed` | 리뷰 준비; 변경 가능. |
| `Accepted` | 승인되어 효력 중. 이 영역의 새 결정은 준수하거나 supersede 해야 함. |
| `Superseded` | 이후 ADR 로 대체됨 (`Superseded by` 링크). 역사적 기록 유지. |
| `Deprecated` | 더 이상 효력 없지만 직접 대체 없음. rationale 를 본문에 설명. |

`Approved` 는 피할 것 — 과거 일부 ADR 에서 사용되었지만 `Accepted` 와 구분되는 일관된 의미 없음. ADR-019 drift audit (iter-186) 이 모두 `Accepted` 로 통일.

## 구현 기록과의 관계

- **`docs/architecture/`** (이 디렉토리) — 아키텍처 결정의 *무엇과 왜*.
- Companion implementation record — 특정 변경의 *어떻게*. 계획 artifact 성격의 기록은 public-minimal export 밖에 둘 수 있습니다.

새 ADR 이 구현이 필요할 때 일반적 흐름:

```
Draft ADR → Proposed ADR → companion implementation record
                       → 구현 PR 들
Accept ADR  (공개 implementation record + 코드 경로 가리키는 `Implementation:` 포인터 포함)
```
