[English](./ADR-036-antigravity-acp-transport-and-tos-gate.md) | [한국어](./ADR-036-antigravity-acp-transport-and-tos-gate.ko.md)

# ADR-036: Antigravity ACP 전송 및 구독 ToS 게이트

**Status**: Proposed (실험적 표면 — 1~4b단계 구현 및 P10 클린 VM 미인증 실측 완료)
**Date**: 2026-12-03 (갱신: 2026-12-05)
**Scope**: `crates/maekon-core/src/provider_surface_catalog/`, `crates/maekon-core/src/ports/acp_discovery.rs`, `crates/maekon-network/src/acp/`, `crates/maekon-web/src/handlers/acp_discovery.rs`, `crates/maekon-web/frontend/src/`, `src-tauri/src/subprocess_provider/`, `src-tauri/src/session_manager/`, `specs/providers/provider-surface-catalog.json`
**Related**: ADR-009 (클라이언트 아키텍처 기준), ADR-019 (오류 코드), ADR-024 (대화 콘텐츠 가드 포트), ADR-025 (Codex 구독 ToS 게이트)
**Implementation**: `#14112` (1단계 계약), `#14116` (2단계 전송·Windows Job Object·카탈로그), `#14124` (3단계 `AcpSession`·승인 게이트·팩토리/신뢰 경로), `#14130` (4a단계 `/api/ai/providers/acp-discovery`·`session/new` 인증 프로브), `#14135` (4b단계 설정 ACP 선택기·`AgentApprovalModal`·5개 로케일 i18n), `#14137` (클린 VM P10 미인증 실측 및 호스트 라이브 스모크 증빙)

> **이 문서는 엔지니어링 아키텍처 및 이용약관(ToS) *위험* 분석이며 법률 자문이 아니다.** 개인 구독 거버넌스 항목은 ADR-025의 보수적 기본값을 따르며, `experimental` 이상으로 승격하기 전에 사람·법무 검토가 필요하다.

---

## Context

`specs/providers/provider-surface-catalog.json`은 현재 `provider_surface.google.antigravity_cli`를 구 IDE 번들 CLI 기준의 `manual_chat_gui` 표면(`executable_candidates: ["antigravity"]`, `supports.llm: false`, `json_output_supported: false`)으로 기록하고 있다.

독립 실행형 Antigravity CLI(`agy`, Windows 11 x64 설계 검증 중 `1.5.20` 및 자동 업데이트된 `1.5.23` 실측)는 이제 비대화형 print 모드(`agy -p --output-format json|stream-json`)와 함께 공식 **Agent Client Protocol (ACP)** stdio 서버(`agy acp --stdio`)를 제공한다.

`agy` 연동은 16 GiB RAM 노트북에서 7B–8B 로컬 모델을 상시 띄우기 어려운 메모리 제약을 해소하면서, 사용자가 이미 보유한 CLI 구독을 추가 API 키 과금 없이 Maekon의 프라이버시·승인 경계 뒤에서 활용할 수 있게 한다. 다만 실제 `agy 1.5.20`/`1.5.23` 대상 반증 실험에서 전송 구현 전에 반드시 고정해야 할 4가지 제약이 확인되었다.

1. **Codex `app-server`와의 와이어 비호환**: `agy acp --stdio`는 `"jsonrpc": "2.0"` 필드가 필수이며 인바운드 `session/request_permission` 요청의 `id`로 **문자열(`"1"`)**을 사용한다. 기존 `maekon-network::codex_app_server`는 `"jsonrpc"`를 생략하고 `id: Option<u64>`만 역직렬화한다.
2. **ACP는 `tools_enabled = false`를 보장하지 못함**: 빈 임시 `cwd`에서 `agy acp --stdio --include-default-customizations=false --sandbox`로 반증 시험을 실행한 결과, `run_command`는 `session/request_permission`을 보냈지만 `view_file`(`cwd` 외부 경로 포함)과 `write_to_file`(`cwd` 내부)은 호스트 승인 요청 없이 실행되었고 `cwd/.gemini/settings.json`의 deny 규칙도 이를 막지 못했다.
3. **CLI 자동 업데이트 빈도**: 단일 검증 세션 중에도 `agentInfo.version`이 `1.5.20`에서 `1.5.23`으로 갱신(`sessionCapabilities.fork` 추가)되었다. 엄격한 버전 일치 게이트는 정상 설치를 깨뜨린다.
4. **Print 모드 `-p -`의 stdin 미지원**: `agy -p -`는 `"-"`를 리터럴 프롬프트로 처리한다. 화면 컨텍스트를 `argv`로 넘기면 Maekon의 프로세스 테이블 PII 보호 규칙(`src-tauri/src/subprocess_provider/llm_provider.rs`)을 위반하고 Windows `CreateProcess` 32 KiB 한도에 걸린다.

---

## Decision

### 1. 범용 ACP stdio(`acp_stdio`)를 주 대화 전송으로 채택한다

`maekon-core::provider_surface_catalog`에 `SubprocessInvocationMode::AcpStdio`(`"acp_stdio"`)와 `SubprocessAuthProbeMode::AcpInitialize`(`"acp_initialize"`)를 추가한다.

- 전송 어댑터는 `maekon-network::acp`에 배치한다(`codex_app_server`의 형제 모듈; `maekon-automation`, `maekon-storage`, `tauri`에 의존하지 않음).
- JSON-RPC 2.0 코덱은 항상 `"jsonrpc": "2.0"`을 쓰고, 정수·문자열 ID를 모두 수용한다(`enum RpcId { Int(u64), Str(String) }`).
- 프롬프트는 전적으로 `stdin`(`session/prompt`)으로만 전달해 OS 프로세스 테이블 PII 노출과 Windows `argv` 한도를 원천 차단한다.
- 모델 목록(`availableModels`), 모드(`availableModes`), 설정 옵션(`configOptions`), 이미지 지원(`promptCapabilities.image`), 세션 수명(`session/load`/`resume`/`close`)은 버전별 하드코딩 대신 `initialize`·`session/new` 응답에서 동적으로 소비한다.
- 버전 대조(`agentInfo.version` vs `agy --version`)는 ADR-025의 **inform-only** 정책을 따라 경고 로깅만 수행하고 정상 세션을 차단하지 않는다.

**근거**: Paseo·Zed·JetBrains가 채택한 표준 ACP 2.0 클라이언트를 구현해 두면 향후 Copilot CLI·OpenCode 등 다른 ACP 호환 CLI도 같은 어댑터로 확장할 수 있다.

### 2. 기존 `antigravity_cli`를 보존하고 형제 표면 `provider_surface.google.antigravity_acp`를 추가한다

기존 카탈로그·기능 감지 테스트와의 호환성을 위해 `provider_surface.google.antigravity_cli`(`manual_chat_gui`)는 그대로 유지한다. 실제 `provider_surface.google.antigravity_acp` 항목(`stability: "experimental"`, `preferred_for_product_auth: false`, `executable_candidates: ["agy"]`, `app_server_args: ["acp", "--stdio", "--sandbox", "--include-default-customizations=false"]`)은 `maekon-network::acp`와 가짜 ACP CI 계약 테스트가 함께 들어가는 2단계 PR에서 추가한다(`#4864`/`#4865` 선례와 동일하게 존재하지 않는 테스트명을 `ci_fake_cli_contracts`에 선기재하지 않기 위함).

**근거**: 허위 CI 계약 테스트 기재를 막고 기존 수동 GUI 감지 테스트를 깨지 않으면서 실험적 점진 출시를 가능하게 한다.

### 3. Fail-closed 툴·승인·PII 경계를 강제한다

- **`tools_enabled = false`는 fail-closed 거부(`#12094`)**: ACP는 내장 파일 도구나 사용자 설정의 차단을 증명할 수 없으므로 `InvocationPolicy::resolve`는 `SessionConfig.tools_enabled == false`인 `AcpStdio` 요청을 반드시 `PolicyDenied`로 거부한다.
- **인간 감독 대화 세션 전용**: `AcpStdio`는 `subprocess_provider::runtime`에서 `None`을 반환한다(무인 단발 OCR/LLM 또는 백그라운드 자동화 런타임 미제공). 모든 `AcpSession`은 `Auditing -> GuardedConversationSession`(ADR-024 PII 가드)으로 감싼다.
- **Fail-closed 권한 게이트**: 인바운드 `session/request_permission` 요청은 Maekon 코어의 `ApprovalDecider`(정책 조회 -> 감사 로그 -> UI 승인 모달)를 거친다. 응답은 `allow_once` 또는 `reject_once`/`cancelled`만 사용하며 `allow_always`는 기본 자동 선택하지 않는다.
- **전 OS 프로세스 트리 수명 관리**: Unix는 전용 프로세스 그룹(`setsid`/`setpgid`) 회수, Windows는 Win32 Job Object(`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`)를 적용해 Maekon 종료·세션 드롭 시 `agy acp`와 하위 언어 서버 고아 프로세스를 남기지 않는다.

**근거**: 반증 시험에서 ACP 클라이언트 기능 플래그나 `cwd/.gemini/settings.json`만으로는 `cwd` 외부 읽기와 내부 쓰기가 차단되지 않음이 확인되었다. `InvocationPolicy`, `ApprovalDecider`, OS 프로세스 트리 회수로 경계를 고정한다.

### 4. 구독 ToS 및 자격 증명 거버넌스 (ADR-025 정합)

- **`host_injects_token: false` (불변식)**: Google OAuth 로그인·토큰 갱신은 `agy`가 전적으로 소유한다(`agy acp --login`). Maekon은 Google OAuth 토큰을 읽거나 저장·중계·주입하지 않는다.
- **단일 로컬 사용자 귀속**: 사용자 본인 PC의 `agy` 설치본만 구동하며 다중 사용자 프록시·계정 공유를 금지한다.
- **사용 출처 표시**: `initialize.params.clientInfo.name = "maekon"`을 배선하고 계약 테스트로 잠근다.
- **429 / 할당량 정책**: 속도 제한·할당량 소진을 전송 오류와 분리해 백오프·사용자 안내만 수행하며, 제한 우회를 위한 다른 표면 자동 재라우팅을 금지한다.
- **화면 캡처 데이터 거버넌스**: 화면 캡처 컨텍스트의 기본 경로는 로컬 모델(Ollama) 또는 API 키로 유지하며, 개인 CLI 구독 사용 시 명시적인 `tos_notes` 고지를 제공한다.

**근거**: `provider_surface.openai.codex_app_server`에 대해 ADR-025에서 수립한 거버넌스 기준과 동일한 수준을 유지한다.

---

## Consequences

### Positive

- Windows·macOS·Linux에서 로컬 LLM 메모리 부담과 `argv` PII 노출 없이 Antigravity(`agy`) 모델을 사용할 수 있다.
- `maekon-network`에 재사용 가능한 ACP 클라이언트 기반과 Windows Job Object 프로세스 트리 회수를 확립한다(Codex `app-server` Windows 보류 항목 `#4865` 해소에도 재사용 가능).
- 1단계에서 enum·OpenAPI 계약만 깔끔하게 분리해 기존 프로바이더 회귀 위험을 최소화한다.

### Negative

- `AcpStdio`는 무인 백그라운드 작업이나 `tools_enabled = false` 호출을 처리할 수 없다. 해당 경로는 로컬 Ollama, API 키, 또는 향후 stdin 검증된 Print 어댑터를 사용해야 한다.
- 로그인된 Windows 호스트에서는 OS 자격 증명 저장소 유지로 미인증 `session/new` 오류 형식을 관측하지 못했다. `AcpInitialize` 프로브를 GA로 올리기 전에 클린 VM에서 정확한 미인증 오류 코드를 실측해야 한다.

### Neutral

- `provider-surface-catalog.json`의 기존 `provider_surface.google.antigravity_cli`는 `manual_chat_gui` 상태로 그대로 유지된다.
- `POST /api/ai/providers/acp-discovery`는 로컬 루프백 `/api` 라우터(`require_local_auth`)에만 마운트되며 `/integration/v1`에는 절대 노출되지 않는다. 경계 있는 `initialize` → `session/new`(빈 임시 `cwd`) → `session/close` + 드롭 시 프로세스 트리 회수로 실제 `agy`의 `availableModels`, `availableModes`, `configOptions`(`model`, `thought_level`, `mode`)를 조회한다.
- `AgentApprovalModal`은 Codex와 ACP의 오버레이 승인 UI를 통합하면서도 `CodexApprovalModal`, `codex:approval-request`, `respond_codex_approval` 호환성을 유지한다.

---

## Alternatives Considered

**A. `agy -p --output-format json --settings <deny-all>`을 주 연동 경로로 채택.**
주 경로로 기각: 반증 시험에서 `--settings` deny 규칙이 외부 읽기·내부 쓰기를 차단하긴 했으나, `-p -`가 stdin을 읽지 않아 프롬프트가 `argv`에 노출되고 Windows 32 KiB 한도에 걸린다. `--input-format stream-json` 입력 스키마도 별도 검증이 필요하다. 단발 구조화 JSON 용도의 선택 후속(5단계)으로만 남긴다.

**B. `maekon-network::codex_app_server` 와이어 코덱을 ACP에 직접 재사용.**
기각: Codex `app-server`는 `"jsonrpc": "2.0"`을 생략하고 `u64` ID만 가정하는 반면, `agy acp`는 `"jsonrpc": "2.0"`이 필수이고 문자열 ID(`"1"`)를 보낸다. 프로세스 트리 회수 유틸(`process_tree`)만 공유하고 프로토콜 코덱은 분리해 Codex 통합 테스트 회귀를 방지한다.

**C. `provider_surface.google.antigravity_cli`를 직접 교체.**
기각: 기존 단위 테스트와 5개 언어 i18n 문구가 구 `antigravity` 바이너리의 `manual_chat_gui` 감지에 결합돼 있다. Codex의 `codex_app_server` 선례처럼 형제 표면 `provider_surface.google.antigravity_acp`를 두는 편이 무충돌이다.

---

## Implementation Status & Remaining Follow-ups

1. **완료 — 1단계(`#14112`), 2단계(`#14116`), 3단계(`#14124`), 4a단계(`#14130`), 4b단계(`#14135`)**:
   - `SubprocessInvocationMode::AcpStdio`, `SubprocessAuthProbeMode::AcpInitialize`, `provider_surface.google.antigravity_acp` 카탈로그 계약.
   - `maekon-network::acp` JSON-RPC 2.0 전송(`RpcId::Int|Str`), `process_tree`(Unix PGID + Windows Job Object), `AcpSession`, fail-closed `AcpApprovalDecider` 게이트, `trust.rs` 허용 경로(`%LOCALAPPDATA%\agy\bin`, `MAEKON_AGY_ALLOWED_DIRS`), `initialize` → `session/new` → `session/close` 인증 프로브 및 동적 메타데이터 발견(`POST /api/ai/providers/acp-discovery`, 실측 `agy 1.5.23` 기준).
   - 설정 UI 동적 ACP 모델·모드·사고수준 선택기(`ProviderWizard.tsx` + `LlmEndpointConfig.tsx`), 일반화된 fail-closed `AgentApprovalModal`, 5개 로케일(`en`, `ko`, `es`, `ja`, `zh-CN`) i18n 동기화.
2. **실측 완료 — 클린 VM 미인증 오류 코드 프로브 (P10, `#14137`) 및 호스트 라이브 스모크 (`main` `6257c73e9d`, `agy 1.5.23`)**:
   - **클린 Windows 11 26100 Hyper-V 샌드박스 VM**(자격 증명 없음, `.gemini`/`%LOCALAPPDATA%\agy` 미존재; 로그인된 호스트 양성 대조를 통과한 프로덕션 `maekon_network::acp` 전송 바이너리로 실행):
     - `initialize`는 브라우저 프로세스를 띄우지 않고 성공(`protocolVersion: 1`, `agentInfo: Antigravity ACP Server 1.5.23`, `authMethods` 4종) — `acp_auth_probe`가 `session/new`까지 검사해야 함을 실증.
     - `session/new`는 JSON-RPC 2.0 `AcpRpcError { code: -32000, message: "Authentication required", data: None }`으로 즉시 실패.
     - 프로덕션 오류 매핑 무결성 확인: `map_acp_transport_error` -> `CoreError::Auth(Failed)` -> `POST /api/ai/providers/acp-discovery` HTTP `401` -> 설정 UI `settings.ai.acpAuthRequired`; `acp_auth_probe::classify_acp_rpc_error_status` -> `SubprocessCliAuthStatus::Unauthenticated` (`cli_acp_auth_required`).
   - **로그인된 Windows 11 x64 호스트 라이브 스모크**: 루프백 `POST /api/ai/providers/acp-discovery` `200 OK`(20개 실모델, 4개 모드, `thought_level` `low|medium|high|xhigh`, 비-ACP 음성 대조 `400 Bad Request`); 라이브 `AcpSession::connect_with_approval`에서 명령 실행 `session/request_permission`(문자열 ID `"1"`)이 `UiApprovalHook`으로 에스컬레이션되어 fail-closed 거절, `codex.approval.command.denied` 감사 로그 기록, Windows Job Object 자식 프로세스 정리(`0`건 누수) 확인.
3. **GA 승격 전 잔여**:
   - `provider_surface.google.antigravity_acp`를 `experimental` 이상으로 승격하기 전 사람·법무 ToS 최종 검토(ADR-025 선례).
   - **선택 — 5단계 단발 Print JSON 어댑터**: `agy --input-format stream-json` stdin 이벤트 스키마를 검증한 뒤 `--settings` deny-all과 결합한 무상태 구조화 JSON 경로를 추가한다.

---

## Related Docs

- `docs/architecture/ADR-024-conversation-content-guard-port.ko.md` — 아웃바운드 대화 PII 가드
- `docs/architecture/ADR-025-codex-chatgpt-subscription-tos-gate.ko.md` — 구독 CLI ToS 및 거버넌스 선례
- `docs/qa/provider-cli-compatibility-matrix.md` — CLI 호환성 매트릭스 및 드리프트 정책
- `docs/qa/provider-cli-output-contracts.md` — CLI 출력 계약 기준
