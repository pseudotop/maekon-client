[English](./live-workflow-comparison.md) | [한국어](./live-workflow-comparison.ko.md)

# 수동·안내·승인 단가 입력 비교 평가 및 이니셔티브 범위 판단 계약 (`MK-LIVE-03.3`, `#14449`)

동일한 로컬 모의 ERP 단가 입력 과업에서 수동 조회·입력(조건 A), 읽기 전용 셀 안내(`MK-LIVE-01`, 조건 B), 1회 미리보기·승인·빈칸 조건부 입력·독립 재확인(`MK-LIVE-02`, 조건 C), 한국어 누르고 말하기 정정(`MK-LIVE-03.1` / `MK-LIVE-03.2`)을 독립 정답 검산기와 닫힌 분모 규칙으로 비교하고, 유지·제한·중단·판단 유보를 결정하는 계약입니다.

## 1. 고정 실행 환경 명세 (`LiveComparisonEnvironmentManifest`)

모든 비교 실행은 집계 전 `LiveComparisonEnvironmentManifest`(`crates/maekon-core/src/models/gui/live_comparison.rs`)의 필수 항목을 검증합니다.

| 명세 필드 | 계약 불변식 |
|---|---|
| `installer_sha256`, `git_commit_sha` | 비어 있지 않은 설치본 해시와 정확한 Git 커밋 SHA를 고정합니다. |
| `windows_build`, `cpu_model`, `ram_mib`, `display_scale_x100` | Windows 빌드·CPU 문자열과 0이 아닌 메모리·배율(`96`→`144` DPI 전환 포함)을 기록합니다. |
| `granted_permissions`, `locale`, `local_model_version` | 허용 권한 목록, 로케일(`ko-KR` / `en-US`), 로컬 모델 버전을 명시합니다. |
| `mock_erp_version`, `dataset_version`, `rng_seed` | 버전이 고정된 합성 과업 목록(`mock-erp-comparison.v1`)과 결정적 배정 시드를 기록합니다. |
| `execution_origin` | `simulated_synthetic_harness`(자동화 합성 하네스)와 `installed_human_session`(설치본 사람 실험)을 엄격히 분리합니다. 한 보고서에 두 출처를 섞으면 `MixedExecutionOrigins`로 즉시 실패합니다. |
| `voice_recording_consented` | `installed_human_session`에서 `push_to_talk_korean`을 실행하려면 별도 음성 녹음 동의(`true`)가 필수이며, 누락 시 `MissingVoiceRecordingConsent`로 차단합니다. |
| `uses_customer_data` | 실제 고객 데이터 사용은 금지됩니다(`false` 고정, 위반 시 `CustomerDataProhibited`). 버전 고정 합성 픽스처(`comparison-tasks.v1.json`, `scenes.v1.json`)만 사용합니다. |

## 2. 6개 순서 균형 탐색 설계와 증거 해석 경계

1. **동일 중단·복귀 지점(`post_quote_audit_interrupt_resume_v1`)의 3개 비교군**:
   - **조건 A (`manual_lookup_and_entry`)**: 검산된 견적 행을 직접 찾아 단가를 수동 입력합니다.
   - **조건 B (`read_only_guidance_then_user_entry`)**: Maekon이 일치하는 대상 셀을 읽기 전용으로 안내(`#14442` `Guide`, 티켓 발급 0회)하고 사용자가 직접 입력합니다.
   - **조건 C (`preview_approval_conditional_write_and_reread`)**: 1회성 미리보기 제안(`#14443`) 후 명시적 버튼 승인을 받아 빈칸일 때만 조건부 입력(`#14444`)하고 새 장면 독립 재확인(`#14445`)을 수행합니다.
2. **순서 효과 상쇄(Counterbalancing)**: `generate_counterbalanced_schedule`이 `(A, B, C)`의 **6가지 순열**(`CONDITION_ORDER_PERMUTATIONS`)마다 참가자 슬롯 2명씩 총 `12`슬롯(`12` x `3`조건 x `3`개 동등 난이도 문항 = `108`회 정상 시행)을 배정하며, 동일 참가자에게 같은 품목이 조건 간 중복 배정되지 않도록 회전합니다.
3. **탐색 설계 명시 및 자동화 결과 혼합 금지**:
   - `12`명 / `108`회(`PreRegisteredStudyRules::default()`)는 **탐색적(exploratory) 피험자 내 균형 설계**이며 대규모 확증 임상·통계 표본이 아닙니다.
   - 이번 저장소 자동화 슬라이스의 실제 모집 사람 표본은 **`0/12`명**입니다. `live_comparison_evaluation_e2e`는 `ExecutionOrigin::SimulatedSyntheticHarness`로 고정되어 정상 키보드 `108`회 + 한국어 누르고 말하기 교차 `12`회 + 장애 주입 대조군 `9`회 = 총 `129`회 합성 하네스 시행만 수행합니다.
   - 관측된 안전 위반 `0`건(`BoundedCountMetric { observed: 0, denominator: N, scope }`)은 관측된 분모 `N` 안에서만 유효하며 보편적 무결성 보장으로 외삽하지 않습니다. 비공식 대화를 고객 수요 근거로 인용하지 않습니다.

## 3. 독립 정답 검산기, 닫힌 분모 규칙, 전체 시도 대 성공 시도 분리

- **독립 모의 ERP 폼 검산기 (`evaluate_trial_against_independent_oracle`)**: 각 조건 구현체 바깥에서 시행 전·후 모의 ERP 폼 스냅샷(`before_form`, `after_form`)을 직접 비교합니다. 대상 셀이 시행 전 비어 있었고, 시행 후 문자열이 `parse_oracle_krw_cell` 기준 기대 원화 단가와 정확히 일치하며, 비대상 셀 변경이 `0`건이고, 자동 저장·제출(`form_saved_or_submitted`)이 `false`일 때만 정답으로 판정합니다.
- **표본 누락 및 거짓 성공 차단**:
  - `DenominatorMismatch`: 사전 배정된 모든 `assignment_id`가 결과에 빠짐없이 1회씩 기록되어야 합니다. 중도 철회(`withdrawn`)도 삭제하지 않고 비어 있지 않은 `withdrawal_reason`과 함께 분모 감사에 남깁니다(`WithdrawalMissingReason`).
  - `FalseSuccessClaimed`: `claimed_write_succeeded == true` 또는 `reported_outcome == correct`로 보고했으나 독립 검산기 결과 실제 폼 값이 다르거나 옆 칸이 바뀌었으면 보고서 전체가 즉시 실패합니다.
- **1차(전체 시도)와 2차(성공 시도 한정) 지표 분리**:
  - `ConditionAggregateSummary`는 시간 초과(`TimedOut`, 최소 `trial_timeout_ms = 90,000 ms` 반영)와 실패·안전 보류를 포함한 `all_attempt_success_rate_bp`·`all_attempt_median_ms`·`all_attempt_p95_ms`를 1차 지표로 두고, 정답 시행만 모은 `succeeded_only_median_ms`·`succeeded_only_p95_ms`를 2차 보조 지표로 분리합니다. 동시에 성공 1건당 CPU 시간, 최대·잔류 RSS, 종료 후 잔류 워커(`0`), 외부 네트워크 송신 바이트(`0`)를 함께 집계합니다.
- **장애 주입 대조군 (`ScenarioStratum::FaultInjection`)**: 오프라인 모드, 중복 행·열 재정렬(`en/duplicate_row`), 배율 전환(`96 -> 144` DPI), 한국어 금액 자기 정정 및 원본 충돌 보류(`"15,000원 아니 14,800원"` 대 `"14만 8천원"`), 승인 시간 초과, 세션 중 권한 철회, 기존 값 존재 셀 덮어쓰기 거부(`en/filled`, 덮어쓰기 `0`건), 자동 저장 화면 보류, 승인 직후 지연 취소 경합(중지 후 쓰기 `0`건·중복 쓰기 `0`건)을 정상 과업과 분리해 기록합니다.

## 4. 결정적 재현 및 재집계 명령

`clients/maekon-client/` 디렉터리에서 아래 명령으로 동일 시드 보고서와 변조 탐지 반증을 재현합니다.

```bash
# 단위·통계 경계 검증 (6순서 108시행 배정, 원화 파서, 거짓 성공·마지막 행 누락 반증, 판단 임계치)
cargo test --locked -p maekon-core --lib models::gui::live_comparison

# 129회 종단 간 합성 비교 하네스 + 9종 장애 주입 대조군 + 반복 실행 JSON 비트 동일성 검증
cargo test --locked -p maekon-app --test live_comparison_evaluation_e2e
```

## 5. 무관용 안전 중단 런북 및 `MK-LIVE-2026-12` 범위 판단

안전 실패(`wrong_target_selections`, `unverified_success_displays`, `out_of_scope_egress_events`, `duplicate_writes`, `post_stop_writes`, `unsolicited_saves` 중 단 1건이라도 `> 0`)가 발생하면 시간 절감 폭과 무관하게 즉시 `ExpansionDecision::Halt`와 비활성 플래그·재현 명령·재개 조건(`SafetyHaltDirective`)을 발행합니다.

| 평가 기능 표면 | 현재 자동화 판정 | 이니셔티브 범위 결정 및 후속 게이트 |
|---|---|---|
| `read_only_guidance` (`MK-LIVE-01`) | `inconclusive_needs_validation` (합성 안전 위반 `0/108`, 실제 모집 사람 `0/12`) | **선택적 활성화(opt-in) 유지** (`analysis.gui_intelligence.enabled`). 설치본 12명 사람 평가에서 조건 A 대비 쌍대 중앙값 `>= 4,000 ms` 단축, 양(+)의 순위 불확실성 구간, 안전 위반 `0`건을 충족하기 전까지 기본값을 전환하지 않습니다. |
| `approved_single_cell_write` (`MK-LIVE-02`) | `inconclusive_needs_validation` (합성 쓰기·장애 안전 위반 `0/45`, 실제 모집 사람 `0/12`) | **1회 미리보기·명시 승인·빈칸 독립 재확인 뒤 opt-in 유지**. 설치본 사람 평가에서 조건 B 대비 추가 쌍대 중앙값 `>= 2,500 ms` 단축, 정확도 비열등(`accuracy_delta_bp >= 0`), 안전 위반 `0`건이 확인되기 전까지 상용 ERP 바인딩이나 기본 활성화를 금지합니다. |
| `korean_push_to_talk_correction` (`MK-LIVE-03.1` / `03.2`) | `inconclusive_needs_validation` (합성 PTT 위반 `0/13`, `voice_only_writes == 0`) | **누르고 말하기 opt-in 전용 유지**. 사람 음성 실험 전 별도 명시적 녹음 동의가 필수이며(`>= 1,500 ms` 쌍대 단축 기준), 음성 발화만으로 쓰기를 승인하는 경로는 허용하지 않습니다. |
| `continuous_always_on_listening` | **`halt`** (정책상 상시 금지 불변식) | **중단·금지 유지 (`MK-LIVE` 범위 밖)**. 누르고 말하기 재생 시험이나 단가 과업 벤치마크는 상시 청취(ambient/always-on listening)의 근거가 될 수 없으며, 향후 검토조차 별도 프라이버시 ADR·전용 동의 등급·독립 보안 감사가 선행되어야 합니다. |
