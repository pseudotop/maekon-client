[English](./enterprise-data-collection-inventory.md) | [한국어](./enterprise-data-collection-inventory.ko.md)

# 기업 배포용 수집 항목표 (초안)

이 문서는 전산 담당자와 직원이 Maekon 데스크톱 클라이언트가 **무엇을 모으고 무엇을 모으지 않는지, 어디에 얼마나 보관하는지, 누가 볼 수 있는지**를 확인하기 위한 코드 대조 기준표다. 특히 `managed.json` 으로 화면 캡처를 잠가 끈 **사건 전용(Event-Only) 관리 프로필**(`"vision": { "capture_enabled": false }`, [ADR-037](../architecture/ADR-037-event-only-managed-capture-gate.ko.md))의 실제 동작을 기준으로 적는다.

## 1. 핵심 보호 원칙

1. **사용자 동의 최상위 원칙 (`CONS-PC02`)**: 프로그램을 설치하거나 `managed.json` 을 배포하는 것만으로는 어떠한 수집도 시작되지 않는다. `managed.json` 은 기능을 끄거나(`"disabled"` / `false`) 사용자 동의 대기 상태로 둘 뿐(`"allowed_with_user_consent"`), 결코 `ConsentManager` 동의를 대신하거나 강제로 켜지 못한다. 동의가 `NotGranted`, `Expired`, `UpdateRequired`, `Revoked` 상태이면 픽셀 0건·사건 0건이다.
2. **일시정지·근무 시간·제외 앱·프라이버시 모드 즉시 차단**: 프라이버시 모드(`vision.privacy_mode`), 트레이/단축키 일시정지(`capture_paused`), 설정된 근무/추적 허용 시간(`schedule`, `tracking_schedule`) 외 시간대, 배터리 절약 일시정지 조건에서는 수집이 즉시 멈춘다.
3. **사업장 노사 협의 유의 사항**: 상시 근로자 30명 이상 사업장 등에서 직원 PC 활동 기록 소프트웨어를 도입할 때는 관할 법령상 노사협의회 협의 사항에 해당할 수 있다(도입 기관은 배포 전 인사·법무 검토로 해당 조문을 별도 확인해야 하며, 기술적으로도 `CONS-PC02` 에 따라 개별 직원의 명시적 동의 없이는 수집되지 않는다).

---

## 2. 수집 항목 요약표 (전산 담당·직원 안내용)

| 구분 | 직원 동의 시 수집하는 항목 | 절대 수집하지 않는 항목 | 사건 전용 프로필 (`vision.capture_enabled=false`) | 필요 동의 항목 (`ConsentPermissions`) | `managed.json` 잠금 칸 |
|---|---|---|---|---|---|
| **화면 픽셀 및 링 버퍼 썸네일** | 제외 앱이 아닌 화면의 이벤트 기반 WebP 프레임 및 메모리 링 썸네일. `privacy.pii_filter_level`이 `Off`가 아니면 글자를 읽어 개인정보를 가린 프레임만 원래 크기로 두고, 나머지는 읽을 수 없는 크기(최대 80×45)로 줄인다 | 제외·민감 앱 화면, 일시정지·미동의 중 화면 | **수집 안 함 (프레임 0건, RAM 버퍼 즉시 zeroize)** | `screen_capture` | `vision.capture_enabled` |
| **화면 OCR 텍스트** | 승인된 캡처 프레임에서 추출 후 PII 마스킹된 텍스트 영역 | 마스킹 전 원문 PII 저장, 제외 앱 텍스트 | **수집 안 함 (OCR 실행 0건)** | `screen_capture` + `ocr_processing` | `vision.capture_enabled`, `features.external_ocr_llm` |
| **접근성 트리 (포커스 UI 요소)** | 포커스된 UI 컨트롤의 역할·라벨(`full_text_extraction` 동의 시에만 본문 텍스트) | 제외 앱, 비밀번호 칸, 인자 내 시크릿(스크러빙 제거) | **수집 안 함 (접근성 읽기 0건)** | `screen_capture` (+ 본문은 `full_text_extraction`) | `vision.capture_enabled` |
| **앞 창 앱 전환 사건** | 활성 앱 이름, 전환 시각, 직전 앱 이름, 창 좌표·크기, 활동 수준 단계 | 화면 이미지 픽셀이나 창 내부 본문 텍스트 | **수집함** (직원이 동의한 경우에만) | `app_usage_analytics` (또는 `window_title_collection` / `screen_capture`) | `features.activity_events` |
| **앞 창 제목** | PII 필터 수준에 따라 마스킹된 창 제목(`sanitize_title_with_level`) | 마스킹되지 않은 원문 PII; `window_title_collection=false` 이면 빈 문자열(`""`)로 대체 | `window_title_collection=true` 동의 시 **마스킹된 제목 수집**, 미동의 시 **`""`** | `window_title_collection` | `features.activity_events`, `privacy.pii_filter_level` / `min_pii_filter_level` |
| **프로세스 스냅샷** | 상위 프로세스 이름, PID, CPU %, 메모리 사용량, 전면 여부, 실행 시간 | 명령줄 시크릿, 환경 변수, 프로세스 메모리 내용 | `process_monitoring=true` 동의 시 **수집함** | `process_monitoring` | `features.activity_events` |
| **입력 활동 횟수** | 구간별 클릭 수, 스크롤 수, 마우스 이동 거리, 분당 타건 수·단축키/수정 키 횟수 집계 | **입력한 글자·단어·대화 내용·비밀번호 원문은 구조상 수집하지 않음** | `input_activity=true` 동의 시 **횟수만 수집함** | `input_activity` (+ 키 범주 리듬은 `activity_pattern_learning`) | `features.activity_events` |
| **클립보드 메타데이터** | 클립보드 콘텐츠 종류, 글자 수, PII 마스킹된 짧은 미리보기 | 마스킹 전 원문 전체; 별도 동의 전 수집 안 함(기본 `false`) | `clipboard_monitoring=true` 동의 시에만 **수집함** | `clipboard_monitoring` | `features.activity_events`, `privacy.*` |
| **지정 폴더 파일 변경 사건** | 사용자가 지정한 `file_access.monitored_folders` 내 상대 경로(PII 마스킹), 확장자, 변경 종류 | 파일 본문 내용, 지정 폴더 밖 파일, 임시/로그 제외 확장자 | `file_access.enabled=true` 이고 `file_access_monitoring=true` 동의 시에만 **수집함** | `file_access_monitoring` | `features.activity_events`, `privacy.*` |
| **마이크 / 음성 전사** | `audio.enabled=true` 이고 `microphone` 동의 시 누르고 말하기/VAD 음성 전사 | 기본 상태(`audio.enabled=false`) 또는 `microphone=false` 일 때의 모든 음성 | 화면 캡처와 독립(`audio.enabled` 및 `microphone` 동의로 제어) | `microphone` | `audio.cloud_stt_policy` |
| **인프라 상태 텔레메트리** | 클라이언트 CPU/메모리/디스크 상태 지표 및 선택적 크래시 리포트 | 화면, 창 제목, 클립보드, 파일 등 사용자 업무 콘텐츠 | `telemetry.*` 및 `telemetry` 동의로 독립 제어 | `telemetry` | `telemetry.enabled`, `telemetry.crash_reports`, `features.telemetry` |

---

## 3. 보관 위치, 보관 기간 및 즉시 파기

| 저장소 | 저장 대상 | 기본 및 관리 잠금 보관 기간 | 동의 철회 시 파기 |
|---|---|---|---|
| **로컬 SQLite DB** (`maekon.db`) | `events`(`Window`, `Context`, `Process`, `Input`, `Clipboard`, `FileAccess`), `process_snapshots`, 로컬 요약, 외부 전송 감사 원장 | `storage.retention_days`(기본 `30`일); `managed.json` 의 `storage.retention_days` 또는 `min_retention_days` / `max_retention_days` 로 잠금 가능 | `withdraw_consent()` 호출 시 삭제 장벽과 함께 로컬 개인 데이터 테이블 즉시 삭제 |
| **로컬 프레임 폴더** (`frames/`) | 캡처된 WebP 프레임(`vision.capture_enabled=true` 및 `consent.screen_capture=true` 일 때만) | 주기적 만료 정리(`enforce_frame_retention`) + `storage.max_storage_mb` 용량 상한(`100..=10000` MiB) | `vision.capture_enabled=false` 잠금 시 **파일 생성 0건**; 동의 철회 시 즉시 삭제 |
| **메모리 내 캡처 캐시** | `CaptureRingBuffer`, `last_frame_rgba`, `last_ocr_regions`, `last_focused_element` | 실행 중 일시 RAM 버퍼(디스크 미저장) | 화면 캡처 관문이 닫히면 1틱(`<= 1초`) 안에 비우고 `zeroize` 처리(`discard_closed_capture_cache`) |

---

## 4. 열람 주체와 외부 전송 경계 ("누가 보는가")

1. **로컬 전용 기본값 (`monitor.upload_enabled = false`, `sync.enabled = false`)**: 기본 설정에서는 기록이 직원 PC 로컬에만 남으며, 로컬 세션 토큰으로 인증된 본인 데스크톱 앱/루프백 대시보드에서만 조회된다.
2. **기업 서버 업로드 선택 시**: 아래 조건을 모두 만족할 때만 서버로 전송된다.
   - `monitor.upload_enabled = true` 이고 서버 엔드포인트가 설정됨
   - 사용자 동의가 `Valid` 상태임
   - 기기 내 PII 마스킹(`privacy.pii_filter_level`, 예: `managed.json` 으로 `"Strict"` 강제)과 `PlatformEgressPolicy` 검사를 통과함
   - 업로드·차단 여부가 로컬 외부 전송 감사 원장(`record_event_egress`)에 기록됨
3. **기기 간 동기화 및 외부 AI 전송 차단**: `managed.json` 에서 `"features": { "sync": "disabled", "external_ocr_llm": "disabled" }`, `"provider_surfaces": { "enforce": true, "allowlist": [] }` 로 전사 차단이 가능하다.
4. **서버 측 열람 권한·가명 처리 경계**: 서버로 업로드된 뒤의 관리자·팀별 열람 권한(RBAC)과 가명 처리는 클라이언트 `managed.json` 이 아니라 서버 거버넌스 계층에서 통제하므로, 서버 연동을 켜는 조직은 서버 측 열람 정책을 이 표와 함께 고지해야 한다.

---

## 5. 실제 코드 대조 기록

위 2~4절의 모든 항목은 현재 클라이언트 코드와 직접 대조하여 확인했다.

| 항목 / 불변식 | 소스 경로 | 대조한 심볼 및 동작 |
|---|---|---|
| 화면 콘텐츠 복합 관문 | `crates/maekon-core/src/capture_gate.rs` | `capture_permitted_now[_with_power]` 가 `cfg.vision.capture_enabled && consent.screen_capture` 를 요구 |
| 활동 사건 분리 관문 | `crates/maekon-core/src/capture_gate/activity_events.rs` | `foreground_activity_permitted_now[_with_power]`, `activity_events_permitted_now[_with_power]`, `has_foreground_activity_consent`, `has_any_activity_event_consent` |
| 관리 정책 잠금 및 `CONS-PC02` | `crates/maekon-core/src/config/managed.rs` | `ManagedVision::capture_enabled`, `ManagedFeaturePins::activity_events`, `ManagedStorage`, `ManagedConfig::apply` |
| 동의 유효성 및 fail-closed 스냅샷 | `crates/maekon-core/src/consent.rs`, `crates/maekon-core/src/ports/consent_manager.rs` | `ConsentPermissions`, `ConsentManager::effective_permissions`, `ConsentGate::permissions_snapshot` |
| 모니터 루프 사건 전용 vs 픽셀/접근성 분리 | `src-tauri/src/scheduler/loops/monitor.rs`, `src-tauri/src/scheduler/loops/monitor_phases.rs` | `MonitorTickPermission`, `discard_closed_capture_cache`(`zeroize`), `redact_window_title`, `sanitize_title_with_level`, `Event::Window`, `Event::Context` |
| 프로세스·입력·클립보드·파일 사건 루프 | `src-tauri/src/scheduler/loops/events.rs` | `event_snapshot_tick_permitted`, 항목별 개별 동의(`process_monitoring`, `input_activity`, `clipboard_monitoring`, `file_access_monitoring`), `VisionPiiSanitizer` |
| 타건 원문 미수집 구조 | `crates/maekon-core/src/models/event.rs` | `InputActivityEvent`(`MouseActivity`, `KeyboardActivity` 카운터 필드만 존재하며 문자열 버퍼 없음) |
| 배경 프로세스/일일 집계 루프 | `src-tauri/src/scheduler/loops/system.rs` | `collection_permitted`(`activity_events_permitted_now`), `metrics_collection_permitted`(`may_upload_telemetry`) |
