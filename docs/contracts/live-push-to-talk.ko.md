# 실시간 안내의 누르고 말하기와 로컬 전사

[English](live-push-to-talk.md) · #14446 (MK-LIVE-03.1)

활성 로컬 안내 세션에서 사용자가 칸을 가리키면서 버튼이나 스페이스·엔터 키를 누르는 동안만 로컬 마이크를 열어 짧은 한국어·영어 발화를 전사한다. 이 슬라이스는 도메인 차례 상태 기계(`maekon-core::models::audio::live_ptt`), 즉시 폐기 캡처 포트 확장(`AudioCapturePort::cancel_capture`), 로컬 전용 발화 제어기(`maekon-audio::live_ptt::LivePttController`), 다국어 누르고 말하기 화면 부품(`LivePushToTalk.tsx`)을 구현한다. 발화 의미 해석·정정·승인 실행은 이 작업의 범위 밖이다(MK-LIVE-03.2 / MK-LIVE-02).

## 생명주기와 불변식

| 단계 또는 조건 | 장치 및 버퍼 동작 | 인식 및 인계 동작 |
| --- | --- | --- |
| 안내 세션 비활성 또는 음성 동의 전 | `open_calls = 0`, `read_calls = 0`, 마이크 닫힘 유지 | `session_inactive` 또는 `consent_required`로 거절하고 텍스트 입력과 포인터를 유지한다. |
| 로컬 모델 미설치 또는 클라우드·폴백 STT 설정 | `open_calls = 0`, 자동 모델 다운로드 0건, 외부 네트워크 요청 0건 | `model_not_installed`(별도 분모 집계) 또는 `cloud_fallback_forbidden`으로 거절하고 대체 텍스트 입력창을 유지한다. |
| 누름 시작(포인터 주 버튼 또는 Space/Enter `repeat = false`) | 기본 마이크 입력만 열고(`AudioCapturePort::start`) 시작 시각과 `active_streams = 1`을 기록한다 | 단조 증가 `(session_generation, turn_number)`를 발급한다. 키 반복(`repeat = true`)은 중복 스트림 없이 무시하고 두 번째 입력원은 `busy`로 거절한다. |
| 정상 해제(`<= 15초`) | 인식 전에 마이크를 **먼저** 닫고(`AudioCapturePort::stop`) `release_to_device_close` 지연을 기록하며 `active_streams = 0`으로 내린다 | 동의·포커스·장치·일시정지·15초 상한을 다시 확인해 닫혔으면 PCM을 즉시 `zeroize`하고 STT를 호출하지 않는다. 통과한 완료 구간만 로컬 `SttProvider`에 한 번 전달해 `LivePttHandoff`(`transcript`, `silence`, `recognition_error`) 한 건만 인계한다. |
| Esc, 포인터 취소, 키 해제 누락, 포커스 상실, 장치 분리, 절전, 동의 철회, 15초 상한, 화면 종료 | 즉시 `AudioCapturePort::cancel_capture`로 스트림을 닫고 누적 PCM 할당을 `zeroize`한다(`active_streams = 0`) | 자동 재개 없이 해당 차례를 취소하고, 실행 중이거나 늦게 도착한 인식 결과는 게시하지 않고 폐기한다(`None`). |

## 개인정보·저장·인계 경계

- 시스템 소리 루프백과 마이크 외 입력원은 사용하지 않는다.
- `LivePttController`는 `is_strictly_local_stt_provider`를 통과한 로컬 인식기만 허용하며, `"cloud"`·`"fallback"` 공급자는 누름 시점과 `transcribe` 직전 모두에서 차단한다.
- 부분 전사(`LivePttPartialPreview`)는 화면 표시 전용이며 인계 타입으로 변환되지 않는다.
- 녹음 파일, `TranscriptStoragePort` 전사 행, 분석 이벤트 원문을 저장하거나 외부로 보내지 않는다(`external_egress_attempts = 0`, `persisted_recordings = 0`).
- `LivePttTelemetrySnapshot`은 오디오 포트의 열기·읽기·닫기·취소·활성 스트림·활성 전사·모델 미설치 건수와, 해제→장치 종료 및 발화 종료→최종 전사 도착의 nearest-rank `p50_us`·`p95_us`·실패 분모를 함께 보고한다.

## 네이티브 IPC 및 안내 화면 통합

- `review_purchase_quote`(`action: "voice"`, `src-tauri/src/commands/purchase_quote_review/voice.rs`)는 기본 검토 창(`REVIEW_WINDOW`)에서 온 요청만 허용하고 보조·추적 패널 요청은 거절한다.
- 발화 시작(`open`)과 해제(`release`)마다 활성 안내 세션 ID, 두 원본 XLSX 해시 불변, 창·개인정보 정책, `AudioRuntimeState` 일시정지·전역 동의·로컬 STT 설정을 다시 검증한다.
- 안내 세션 중지·유휴/수명 만료·원본 파일 변경·창 이탈 시 `Runtime::clear()`가 `VoiceSessions::on_session_ended()`를 즉시 호출해 마이크 스트림을 닫고, 녹음 중 일시정지·권한 철회·장치 분리·15초 상한은 네이티브 감시 루프(40ms 주기)에서도 독립적으로 중단한다.
- `QuoteGuidance`(`GuidedQuoteReviewPage.tsx`)는 활성 안내 세션이 열린 동안만 `createLiveVoiceTransport`(`src/api/liveVoice.ts`)로 `LivePushToTalk`를 연결하며, 사용자가 동의하고 누르기 전까지는 음성 IPC 호출을 0회로 유지한다.
