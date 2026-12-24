# 조건부 단가 한 칸 입력 계약 (`MK-LIVE-02.2`, `#14444`)

## 목적

일회용 단가 입력 승인([`PriceWriteConsumedApproval`](./price-write-approval.ko.md), `#14443` `MK-LIVE-02.1`)만 받아, 허용된 로컬 모의 ERP 시험 인스턴스(`monthly-prices@3`)의 **엄격히 비어 있는 단가 한 칸**에만 정수 원화 값을 한 번 조건부로 반영하는 실행 경계를 정의합니다.

기존 일반 `GuiActionType::TypeText`는 좌표 클릭과 키 입력을 순차 전송(`InputDriver`)하므로 그사이 초점이 이동하거나 사용자가 먼저 값을 입력했을 때 빈칸에만 쓴다는 보장이 깨집니다. 첫 단계는 대상 표면이 조건 확인과 값 변경을 하나의 원자적 단계로 수행하는 로컬 시험 어댑터로만 제한합니다.

## 신뢰하는 시험 표면과 미지원 표면 구분

1. **인스턴스별 암호학적 결속 (`MockErpInstanceGrant`)**:
   - 신뢰하는 네이티브 런타임이 시작·연결한 모의 ERP 시험 인스턴스만 고유 `instance_id`와 32바이트 HMAC-SHA256 비밀키를 부여받습니다.
   - 일반 웹 페이지가 창 제목(`Mock ERP - monthly purchase prices`), URL(`price-table.v1.html`), DOM 속성(`B-208@7/2026-12.confirmed`)을 똑같이 흉내 내도 비밀키가 없으므로 `UntrustedSurfaceInstance`로 거부되고 읽기 전용 안내로 돌아갑니다(**쓰기 시도 0회**).
2. **명시적 미지원 사유 (`UnsupportedSurfaceReason`)**:
   - `TrialFeatureDisabled`: `MK-LIVE-02.3` 독립 재조회와 연결되기 전 기본 비활성 상태.
   - `UntrustedSurfaceInstance` / `InstanceIdMismatch`: 위장 페이지 또는 같은 표면 이름의 다른 인스턴스.
   - `UnsupportedGenericBrowser`: 승인된 시험 인스턴스가 아닌 일반 브라우저 창.
   - `AutoSaveEnabledOnSurface` / `SubmitCapableFormForbidden` / `ExternalNetworkSurfaceForbidden`: 자동 저장, 제출, 외부 통신이 활성화된 폼은 거부.
   - `ReadOnlyOrDisabledField` / `SurfaceDisconnected`: 예산 열·읽기 전용 칸이나 닫힌 창은 **쓰기 0회**.
3. **모의 ERP 독립 계측 (`MockErpSurfaceTelemetry`)**:
   - 모의 ERP 표면 자체에서 변경(`write_committed_count`), 자동 저장(`auto_save_count`), 제출(`submit_count`), 외부 전송(`external_egress_count`), 클립보드(`clipboard_touch_count`), 합성 키/클릭(`synthetic_input_count`) 횟수를 독립 집계하며 변경 외 모든 카운터는 `0`입니다.

## 원자적 빈칸 조건과 정수 표현 분리

- **실행 직전 런타임 재확인 (`RuntimeWriteGateSnapshot`)**: 시험 모드, 사용자 동의, 활성 세션·세대·정책 버전, 정정 차례, 대상 창 초점, 검산된 XLSX SHA-256 해시, 최단 유효 시간을 다시 검증합니다.
- **엄격한 빈칸 규칙 (`CellContentState`)**: 숨은 기본값이 없는 빈 문자열(`""`)만 `StrictlyEmpty`로 인정합니다. 정수 `"0"`, 공백 문자열(`" "`, `"\t"`), 기존 값, 숨은 기본값(`has_hidden_default = true`)은 모두 `TargetNotStrictlyEmpty`로 거부하고 사용자의 값을 그대로 보존합니다.
- **표시 형식과 입력 정수 분리 (`WholeKrwInputValue`)**: 화면 표시 문자열(`14,800원/EA`)과 분리해 입력용 표현은 천 단위 구분자나 통화·단위 기호가 없는 순수 정수 숫자열(`14800`)만 허용합니다.
- **합성 입력 대체 금지**: 일반 키보드·좌표 클릭·클립보드·`Tab`/`Enter`로 절대 대체하지 않습니다.

## 중지·실행 직렬화, 응답 손실 및 재시작 안전성

- **변경 확정 전 중지**: 표면 반영 직전 `Esc` / `request_stop`이 도착하면 `CancelledBeforeWrite`로 중단하며 **쓰기는 0회**입니다.
- **변경 확정 후 중지 및 중복 요청 경합**: 세션별 실행을 직렬화하여 확정 직후 `Esc`와 겹치는 요청이 들어와도 총 변경은 **1회 이하**로 제한되며, 확정된 요청은 `requires_reread_confirmation = true`로 표시해 `MK-LIVE-02.3` 재조회로 최종 확인합니다.
- **응답 손실 및 재시작 보존**: 호출 뒤 응답이 끊기면(`ResponseLost`) `IndeterminateNeedsVerification`과 `UnverifiedWriteRecord`를 저널에 남기고 **자동 재시도·자동 삭제(복원)를 0회**로 유지합니다. 앱 재시작 뒤에도 미확인 상태를 그대로 복원해 사용자 확인 전 중복 덮어쓰기(`PendingUnverifiedOutcomeExists`)를 막습니다.

## 측정 한계

협력 가능한 로컬 모의 ERP 폼에서의 원자적 조건부 변경 성공은 임의의 타사 상용 ERP가 동일한 원자적 빈칸 검증이나 필드 버전 보장을 제공한다는 증거가 될 수 없습니다. `MK-LIVE-02.3` 독립 재조회 및 `MK-LIVE-03.3` 설치본 비교 검증 전까지 운영 경로에서는 비활성(`trial_mode_enabled = false`)으로 유지합니다.
