[English](./ADR-037-event-only-managed-capture-gate.md) | [한국어](./ADR-037-event-only-managed-capture-gate.ko.md)

# ADR-037: 화면 캡처 관문과 활동 사건 수집 관문의 분리

**Status**: Accepted
**Date**: 2026-12-19
**Scope**: `maekon-core::capture_gate`, `maekon-core::config::managed`, `src-tauri/src/scheduler`, `docs/contracts/managed.schema.json`
**Supersedes**: none
**Related**: ADR-015, ADR-021, ADR-026, ADR-032
**Implementation**: `crates/maekon-core/src/capture_gate/activity_events.rs`, `crates/maekon-core/src/config/managed.rs`, `src-tauri/src/scheduler/loops/monitor.rs`, `src-tauri/src/scheduler/loops/monitor_phases.rs`, `src-tauri/src/scheduler/loops/events.rs`

---

## Context

기업 배포 환경에서는 `managed.json` 으로 화면 픽셀 캡처·OCR·링 버퍼 썸네일·접근성 트리 텍스트 추출을 잠가 끄고(`"vision": { "capture_enabled": false }`), 직원이 동의한 경량 활동 사건(앞 창 앱·창 전환, 프로세스 스냅샷, 입력 횟수 집계, 클립보드 메타데이터, 지정 폴더 파일 변경 메타데이터)만 남기는 '사건 전용(event-only)' 설치 구성이 필요하다.

이 결정 전에는 `capture_permitted_now` 가 모든 활동 루프(`monitor.rs`, `events.rs`, `system.rs`)를 `cfg.vision.capture_enabled && consent.screen_capture` 에 함께 묶고 있었다.

1. `managed.json` 에서 `vision.capture_enabled = false` 를 잠그면 `capture_permitted_now` 가 닫혀 `monitor.rs` 와 `events.rs` 가 틱 전체를 건너뛰었고, 앱·창 전환 및 배경 사건이 한 건도 기록되지 않았다.
2. 직원이 `consent.screen_capture` 를 끄고 `app_usage_analytics`, `window_title_collection`, `process_monitoring`, `input_activity` 에만 동의해도 수집이 동작하지 않았다.
3. 사용자 동의 최상위 원칙(`CONS-PC02`, ADR-021/ADR-026)에 따라 `managed.json` 은 사용자 동의 없이 수집을 켤 수 없으며, 다른 동의 항목을 빌려 우회해서도 안 된다(ADR-032).

## Decision

### 1. 화면 콘텐츠 평면과 활동 사건 평면으로 관문을 분리한다

두 평면은 공통 프라이버시·근무 시간·일시정지·배터리 절약 거부 조건(`!cfg.vision.privacy_mode && should_run_now_with_time && tracking_schedule_allows_capture && !capture_paused && !(pause_on_battery_saver && battery_saver_active)`)을 공유하되, 설정 토글과 동의 항목은 독립적으로 판정한다.

```rust
// 평면 1 — 화면 픽셀, 링 썸네일, OCR, 접근성 트리, 시각 GUI 파이프라인:
// capture_permitted_now:
//     cfg.vision.capture_enabled && consent.screen_capture && common_envelope

// 평면 2a — 앞 창 앱·창 전환 메타데이터 (Event::Window, Event::Context):
// foreground_activity_permitted_now:
//     cfg.monitor.activity_events_enabled
//     && (consent.screen_capture || consent.app_usage_analytics || consent.window_title_collection)
//     && common_envelope

// 평면 2b — 배경 사건 스냅샷·집계 루프 외피 (events.rs, system.rs):
// activity_events_permitted_now:
//     cfg.monitor.activity_events_enabled
//     && has_any_activity_event_consent(consent)
//     && common_envelope
```

**Rationale**: `cfg.monitor.activity_events_enabled`(기본값 `true`)를 `cfg.vision.capture_enabled` 와 분리해, 관리자가 `vision.capture_enabled = false` 를 잠가도 직원이 동의한 활동 사건은 정상 기록되게 한다. `has_foreground_activity_consent` 에 기존 `consent.screen_capture` 를 함께 포함해 기존 Tier-1 동의 프로필의 하위 호환을 유지하면서도 픽셀 비동의(`screen_capture = false`, `app_usage_analytics = true`) 구성을 지원한다. 창 제목(`window_title_collection`)과 각 배경 사건(`process_monitoring`, `input_activity`, `clipboard_monitoring`, `file_access_monitoring`)의 개별 동의(own-field gate)는 수집 지점마다 그대로 강제한다.

### 2. 화면 캡처 관문이 닫힌 동안 모니터 루프의 픽셀·접근성 0건 불변식을 강제한다

`src-tauri/src/scheduler/loops/monitor.rs`(`MonitorTickPermission`)에서 `screen_content_permitted == false` 이면:

- OS 화면 녹화 권한 점검(`observe_os_capture_permission`)을 호출하지 않아 불필요한 권한 배너를 띄우지 않는다.
- 메모리에 남아 있던 링 썸네일, RGBA 프레임, OCR 영역, 포커스 접근성 요소 문자열, GUI 파이프라인 누적 상태를 즉시 비우고 zeroize 한다(`discard_closed_capture_cache`).
- 접근성 트리 추출(`extract_focused_element`), 링/트리거/사후 프레임 캡처와 OCR, `gui_pipeline::run_gui_tick` 을 모두 건너뛴다.
- `foreground_events_permitted == true` 이면 사건 전용 모드로만 진행하여 `Event::Window` 와 `Event::Context`(동의 여부에 따른 제목 비움 및 PII 마스킹 적용)만 저장한다.

**Rationale**: 접근성 트리 텍스트 추출과 GUI 요소 요약을 화면 콘텐츠 평면에 포함해 "화면 캡처 끔" 상태에서 어떠한 화면 픽셀이나 UI 내부 텍스트도 읽거나 메모리에 남기지 않음을 보장한다.

### 3. `CONS-PC02` 동의 최상위 원칙을 유지하고 `managed.json` 에 `features.activity_events` 핀을 추가한다

`ManagedFeaturePins` 에 `features.activity_events`(`"disabled" | "allowed_with_user_consent"`)를 추가한다.

- `"disabled"` 는 `cfg.monitor.activity_events_enabled = false` 로 강제 고정해 활동 사건 수집까지 전사적으로 차단한다.
- `"allowed_with_user_consent"`(또는 생략)는 로컬 사용자 토글과 `ConsentManager` 동의를 그대로 존중하며, 결코 수집을 강제로 켜거나 동의를 대신하지 않는다(`CONS-PC02`). 동의 미부여·만료·철회 상태에서는 `managed.json` 값과 무관하게 픽셀 0건·사건 0건이다.

## Consequences

### Positive

- 기업 관리자가 `{"vision": {"capture_enabled": false}}` 를 배포하면 화면 픽셀·OCR·접근성 트리 수집이 0건임을 코드와 테스트로 보장하면서, 직원이 동의한 앱·창 전환 사건은 계속 기록할 수 있다.
- `CONS-PC02` 사용자 동의 최상위 불변식과 항목별 개별 동의 격리가 모든 수집 경로에서 유지된다.
- 사건 전용 설치본에서 OS 화면 녹화 권한 알림 소음이 발생하지 않는다.

### Negative

- 두 관문 계열(`capture_permitted_now` 와 `foreground_activity_permitted_now` / `activity_events_permitted_now`)이 공통 스케줄·일시정지·프라이버시 모드 조건을 함께 유지해야 하며, 이는 `capture_permitted_now_inner` 공유로 완화한다.

### Neutral

- 기본 설정(`vision.capture_enabled = true`, `monitor.activity_events_enabled = true`)을 쓰는 일반 사용자 환경의 기존 동작은 바뀌지 않는다.

## Alternatives Considered

**A. 단일 `capture_permitted_now` 결합을 유지하고 배포 안내에만 "캡처를 끄면 사건도 멈춘다"고 적는다.** 화면을 찍지 않으면서 앱·창 전환 맥락만 남기려는 사건 전용 기업 설치 요구를 충족할 수 없어 기각했다.

**B. `managed.json` 이 직원 동의 없이 사건 수집을 강제로 켜도록 허용한다.** 모든 클라이언트 수집 경로의 최상위 권한을 유효한 사용자 동의로 못박은 `CONS-PC02`(ADR-021/ADR-026)를 위반하므로 기각했다.

## Related Docs

- `docs/guides/enterprise-deployment.md` — `managed.json` 잠금 표 및 사건 전용 배포 설정 안내
- `docs/contracts/enterprise-data-collection-inventory.ko.md` — 코드 대조 기반 전산 담당·직원용 수집 항목표
- `docs/contracts/managed.schema.json` — `managed.json` 공개 JSON 스키마
- `docs/architecture/ADR-021-config-consent-core-placement.ko.md` — 설정 및 동의 관문의 코어 배치
