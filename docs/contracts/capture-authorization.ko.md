# 런타임 캡처 권한

[English](capture-authorization.md) · [이벤트 OCR](ocr-context.ko.md) · #12018

앱 시작 시 `capture_wiring.rs`가 실제 설정 관리자와 일시정지 상태를 캡처 서비스에 전달한다. 처리기와 암호화 저장소는 삭제 처리와 같은 동의 관리자를 사용하는 `LiveCaptureAuthority`를 공유한다. 새 동의로 예전 픽셀을 다시 허용할 수 없다. 최초 동의 ID, 설정 세대, 일시정지 세대, 시간표, 절전 상태와 OS 권한을 다시 검사한다. 허가 객체에는 제목 비교를 위한 임시 해시만 남긴다. 창 제목 수집을 끄면 모니터와 수동 캡처의 제목 기록을 비운다.

## 경로별 검사

| 진입점 | 획득 또는 읽기 | 보관 또는 게시 |
| --- | --- | --- |
| 미리보기 | `capture_ring_thumbnail_if_due`가 활성 앱과 처음 관찰한 창을 확인하고 `preview_authorized`를 호출 | 획득 뒤 다시 검사한 결과만 `push_authorized`로 보관한다. 일시정지 직후 바로 재개해도 이전 허가는 만료된다. |
| 중요도별 본 캡처 | `monitor.rs`에서 받은 허가를 `helpers/capture.rs`의 `capture_authorized`로 전달 | 파일 쓰기, 메타데이터 저장 작업, 이벤트와 OCR 결과 전달 직전에 검사한다. 기존 델타·축소 이미지 캐시는 쓰지 않는다. |
| 이벤트 전후 | `flush_pre_event`는 허가가 붙은 항목만 꺼낸다. `capture_post_event`는 같은 화면에 대해 `thumbnail_authorized`를 호출 | 앞선 각 프레임은 원래 허가로 저장한다. 허용 앱 사이의 전환 자체로 과거 기록을 폐기하지 않는다. 후속 획득은 현재 장면까지 일치해야 한다. |
| 탐지 오버레이 | `maybe_reanalyze_detection`에서 장면과 OCR 동의를 확인한다. 최신 이미지는 `AuthorizedFrameStorage`로 읽는다. | 읽기 전후에 소비자와 원본 허가를 확인하고, 표시 전 요청 장면을 재검사한다. 재시작 후 새 캡처가 없으면 이전 파일로 OCR을 수행하지 않는다. |
| 수동 캡처·장면 분석 | `commands/capture.rs`에서 기존 명령별 허용 조건과 포커스 창을 함께 확인 | 이미지, 메타데이터, OCR 응답과 접근성 전체 텍스트의 개별 동의를 검사한다. 포커스를 모를 때 기본 모니터로 대체하지 않는다. |
| 이벤트 OCR | `processor/context_ocr.rs`가 미리보기와 한 번의 화면 획득을 공유 | 로컬 OCR에 필요한 임시 입력으로만 쓴다. 분석 이후의 검사는 [이벤트 OCR 계약](ocr-context.ko.md)에 설명한다. |
| 단가 셀 안내의 선택 창 (#14442) | `purchase_quote_review/live/search.rs`가 `main`에서 요청할 때만 `choosable_windows`로 제외 규칙을 통과한 창을 나열하고(`window_title_collection`·PII 필터 적용), 고른 창 하나를 `authorize_window`(`WindowGuard`)로 묶는다. 픽셀은 찍지 않으며 `full_text_extraction`은 요구하지 않는다. | 표를 읽기 전후마다 `CurrentScene`(실시간 정책, 권한 세대, 동일 PID, 현재 제목의 제외 규칙)을 다시 검사하고, 아무것도 읽지 않는 창 전환 구간에서는 `Retain`을 확인한다. 철회·PID 변경·제목 제외·창 닫힘 시 세션을 끝내고 테두리를 지운다. |

`maekon-vision/src/capture.rs`의 `capture_pixels_authorized`가 실제 픽셀 획득 직전과 직후에 지정한 디스플레이를 확인한다. 한 관찰 주기 안의 여러 소비자가 최초 허가를 공유해도 각 획득과 현재 장면 검사는 창 목록을 새로 읽는다. 과거 프레임의 보관 검사에는 창 목록 조회가 없다. 권한을 확인할 수 없는 경우에는 기존 무허가 경로로 재시도하지 않는다.

기록 열람, 별도로 실행한 CLI 권한 점검과 진단은 기존 계약을 따른다. 화면 제외나 텍스트 마스킹만으로 모든 이미지의 개인정보가 가려진다고 볼 수 없다. 이미 끝난 저장의 삭제는 기존 삭제·보존 절차가 담당한다.

## 플랫폼별 한계

| 플랫폼 | 확인 정보 | 제한 |
| --- | --- | --- |
| Windows | 전경 HWND와 표시 중인 비최소화 최상위 창, 소유 프로세스, 제목, 경계 | 숨긴 창과 최소화한 창은 제외한다. 다른 가상 데스크톱의 창처럼 DWM이 화면에서 감춘 창도 제외한다. 다른 창에 완전히 덮인 창은 포함되므로 보수적으로 차단될 수 있다. |
| macOS | 권한 요청 없는 화면 기록 사전 확인, CoreGraphics의 전경 일반 창, 화면상 창 번호·소유자·포인트 좌표 | 제목 없는 창이 있을 수 있다. 전경 접근성 제목이나 경계가 맞지 않으면 차단한다. 레티나 픽셀과 포인트를 구분한다. |
| X11 | EWMH 창 목록과 창 관리자를 거치지 않는 표시 창, PID, 프로세스, 제목, 루트 좌표 | 소유자를 확인할 수 없거나 목록이 불안정하면 차단한다. |
| Wayland 등 | 전체 창 목록을 검증할 수 없음 | XWayland에 나타나지 않는 창이 있어 캡처를 차단한다. |

창 목록 조회는 실행 1개와 대기 1개까지 허용하고 750ms 이내에 응답이 없으면 거부한다. 늦은 응답을 다음 요청에 돌려주지 않는다. 창 목록과 픽셀을 원자적으로 읽는 OS 기능이 없어 두 검사 사이에 나타났다가 사라진 창까지 검출한다고 보장할 수 없다.

## 검증

`capture_native_policy_blocks_incomplete_or_shared_display_before_pixels_and_disk`는 제외 창이 경계를 1픽셀 넘는 경우, 열거 오류, 동일 앱의 PID 변경, 철회·재동의와 정상 다중 모니터를 합성 표식과 임시 디스크로 검사한다. `late_denied_ring_marker_never_reaches_subsequent_flush`, `ring_pause`, `capture_authority`, `origin_storage_tests`가 획득 횟수와 저장 결과를 추가로 확인한다. Windows의 제목·프로세스 이름·감춘 창 판독은 `maekon-monitor`의 `windows::tests`가 실제 Win32 창으로 검사하며 Windows에서만 실행된다. 설치본에서의 실기기 수락은 별도 검증이다.
