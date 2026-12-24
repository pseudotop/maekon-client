//! #8042 regression: the PRIMARY capture path must destructively mask the pixel
//! regions of OCR-detected PII in the STORED frame — not only the OCR text.
//!
//! These are end-to-end tests through the public `EdgeFrameProcessor` pipeline
//! (default features → `native-vision`, no leptess), driving a deterministic
//! `FakeOcrProvider` so the OCR regions are fixed. They decode the stored WebP
//! (`ImagePayload::Full.data`) and inspect its pixels, proving the fix at the
//! storage boundary rather than a unit helper in isolation.

#![cfg(all(feature = "native-vision", not(feature = "ocr")))]

use base64::Engine;
use image::{DynamicImage, Rgba, RgbaImage};
use maekon_core::config::PiiFilterLevel;
use maekon_core::models::frame::ImagePayload;
use maekon_core::ports::ocr_provider::{FakeOcrProvider, OcrResult};
use maekon_core::ports::vision::CaptureRequest;
use maekon_vision::privacy::{detect_pii_markers_with_level, sanitize_title_with_level, PiiMarker};
use maekon_vision::processor::EdgeFrameProcessor;
use std::error::Error;
use std::sync::Arc;

/// A solid white frame (OCR is faked, so pixel content is irrelevant — only the
/// dimensions and the fixed OCR boxes matter).
fn white_frame(w: u32, h: u32) -> DynamicImage {
    DynamicImage::ImageRgba8(RgbaImage::from_pixel(w, h, Rgba([255, 255, 255, 255])))
}

fn high_importance_request(scale_factor: Option<f64>) -> CaptureRequest {
    CaptureRequest {
        trigger_type: "ErrorDetected".to_string(),
        importance: 0.9, // high → full-frame + OCR + redaction branch
        app_name: "Terminal".to_string(),
        window_title: "session".to_string(),
        monitor_id: None,
        app_bundle_id: None,
        window_bounds: None,
        screen_scale_factor: scale_factor,
        ocr_processing_permitted: true,
    }
}

/// Decode the stored full-frame WebP payload into an RGBA image.
fn decode_stored_frame(payload: &ImagePayload) -> Result<RgbaImage, Box<dyn Error>> {
    match payload {
        ImagePayload::Full { data, .. } => {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|error| format!("stored frame payload must be valid base64: {error}"))?;
            let decoded = image::load_from_memory(&bytes)
                .map_err(|error| format!("stored frame must be a decodable image: {error}"))?;
            Ok(decoded.to_rgba8())
        }
        other => Err(format!("expected ImagePayload::Full, got {other:?}").into()),
    }
}

fn is_near_black(p: &Rgba<u8>) -> bool {
    p.0[0] < 40 && p.0[1] < 40 && p.0[2] < 40
}

/// PII region pixels must be masked in the stored frame; a non-PII region on the
/// same frame must be preserved.
#[tokio::test]
async fn stored_frame_masks_pii_region_and_preserves_non_pii() -> Result<(), Box<dyn Error>> {
    // Two OCR elements: one PII (email), one benign — far apart so their
    // margin-expanded boxes cannot overlap.
    let provider = Arc::new(FakeOcrProvider::new(vec![
        OcrResult {
            text: "admin@company.com".to_string(),
            x: 20,
            y: 20,
            width: 200,
            height: 30,
            confidence: 0.95,
        },
        OcrResult {
            text: "just plain words".to_string(),
            x: 20,
            y: 300,
            width: 200,
            height: 30,
            confidence: 0.95,
        },
    ]));
    let processor = EdgeFrameProcessor::with_pii_level(480, 270, None, PiiFilterLevel::Standard)
        .with_ocr_provider(Some(provider));

    let frame = processor
        .process_captured_frame(white_frame(640, 480), &high_importance_request(None), None)
        .await
        .expect("processing a high-importance frame must succeed");

    let stored = decode_stored_frame(
        frame
            .image_payload
            .as_ref()
            .expect("importance >= 0.8 must yield a full-frame payload"),
    )?;

    // The email element's center pixel must be masked (near-black; WebP is lossy).
    let email_center = stored.get_pixel(120, 35);
    assert!(
        is_near_black(email_center),
        "PII (email) pixels must be destructively masked in the stored frame, got {email_center:?}"
    );

    // The benign element's center pixel must be preserved (near-white).
    let benign_center = stored.get_pixel(120, 315);
    assert!(
        benign_center.0[0] > 200 && benign_center.0[1] > 200 && benign_center.0[2] > 200,
        "non-PII pixels must be preserved, got {benign_center:?}"
    );

    // Corner far from any box is untouched.
    let corner = stored.get_pixel(600, 450);
    assert!(
        corner.0[0] > 200,
        "unrelated pixels must be preserved, got {corner:?}"
    );
    Ok(())
}

/// PiiFilterLevel::Off is an explicit operator opt-out: no pixel is masked even
/// when OCR clearly detects PII.
#[tokio::test]
async fn stored_frame_is_not_masked_when_level_off() -> Result<(), Box<dyn Error>> {
    let provider = Arc::new(FakeOcrProvider::new(vec![OcrResult {
        text: "admin@company.com".to_string(),
        x: 20,
        y: 20,
        width: 200,
        height: 30,
        confidence: 0.95,
    }]));
    let processor = EdgeFrameProcessor::with_pii_level(480, 270, None, PiiFilterLevel::Off)
        .with_ocr_provider(Some(provider));

    let frame = processor
        .process_captured_frame(white_frame(640, 480), &high_importance_request(None), None)
        .await
        .expect("processing must succeed");

    let stored = decode_stored_frame(frame.image_payload.as_ref().expect("full-frame payload"))?;
    let email_center = stored.get_pixel(120, 35);
    assert!(
        email_center.0[0] > 200,
        "PiiFilterLevel::Off must leave the frame unmasked, got {email_center:?}"
    );
    Ok(())
}

/// HiDPI coordinate alignment: OCR elements arrive in PHYSICAL source pixels and
/// masking is applied BEFORE the logical downscale, so with `scale_factor = 2.0`
/// the mask must land on the PHYSICAL region (x≈40..280), NOT the logical region
/// (x≈20..140) that the exposed `ocr_regions` are scaled to.
#[tokio::test]
async fn stored_frame_masks_physical_region_under_hidpi_scale() -> Result<(), Box<dyn Error>> {
    let provider = Arc::new(FakeOcrProvider::new(vec![OcrResult {
        text: "admin@company.com".to_string(),
        x: 40,
        y: 40,
        width: 240,
        height: 40,
        confidence: 0.95,
    }]));
    let processor = EdgeFrameProcessor::with_pii_level(480, 270, None, PiiFilterLevel::Standard)
        .with_ocr_provider(Some(provider));

    let frame = processor
        .process_captured_frame(
            white_frame(640, 480),
            &high_importance_request(Some(2.0)),
            None,
        )
        .await
        .expect("processing must succeed");

    let stored = decode_stored_frame(frame.image_payload.as_ref().expect("full-frame payload"))?;

    // Physical region center (inside x=40..280, y=40..80) must be masked.
    let physical_center = stored.get_pixel(160, 60);
    assert!(
        is_near_black(physical_center),
        "mask must land on the PHYSICAL OCR region under HiDPI, got {physical_center:?}"
    );

    // The exposed ocr_regions are logical-scaled (÷2), but the frame is physical:
    // a pixel at the LOGICAL x (~80) but well above the physical band would be a
    // mis-scaled mask. Assert a point outside the physical band stays unmasked.
    let below_physical = stored.get_pixel(160, 200);
    assert!(
        below_physical.0[0] > 200,
        "only the physical PII band may be masked, got {below_physical:?}"
    );

    // Sanity: the exposed regions themselves are logical (÷2) — confirms the
    // frame is physical while regions are logical (the mismatch this fix bridges).
    assert_eq!(frame.ocr_regions.len(), 1);
    assert_eq!(
        frame.ocr_regions[0].bbox.x, 20,
        "exposed region is logical (40/2)"
    );
    Ok(())
}

/// #14310 regression: Korean driver's license numbers (`11-23-456789-01`) and
/// Korean road-name / lot-number addresses must be masked in both stored frame
/// pixels and sanitized OCR text, while ordinary Korean/version text stays
/// unmasked.
#[tokio::test]
async fn stored_frame_masks_korean_driver_license_and_addresses_and_preserves_benign(
) -> Result<(), Box<dyn Error>> {
    let provider = Arc::new(FakeOcrProvider::new(vec![
        OcrResult {
            text: "서울 11-23-456789-01".to_string(),
            x: 20,
            y: 20,
            width: 240,
            height: 30,
            confidence: 0.96,
        },
        OcrResult {
            text: "홍길동 서울특별시 강남구 테헤란로 123 101동 202호".to_string(),
            x: 20,
            y: 140,
            width: 420,
            height: 30,
            confidence: 0.96,
        },
        OcrResult {
            text: "경기도 성남시 분당구 정자동 178-1".to_string(),
            x: 20,
            y: 260,
            width: 320,
            height: 30,
            confidence: 0.95,
        },
        OcrResult {
            text: "앱 버전 v1.2.3 일정 2026-12-11 14:30".to_string(),
            x: 20,
            y: 380,
            width: 340,
            height: 30,
            confidence: 0.95,
        },
    ]));
    let processor = EdgeFrameProcessor::with_pii_level(480, 270, None, PiiFilterLevel::Standard)
        .with_ocr_provider(Some(provider));

    let frame = processor
        .process_captured_frame(white_frame(640, 480), &high_importance_request(None), None)
        .await
        .expect("processing Korean PII frame must succeed");

    let stored = decode_stored_frame(
        frame
            .image_payload
            .as_ref()
            .expect("importance >= 0.8 must yield a full-frame payload"),
    )?;

    // Driver's license, road address, and jibun address pixels must all be masked.
    for (label, cx, cy) in [
        ("Korean driver license", 140, 35),
        ("Korean road address", 200, 155),
        ("Korean jibun address", 160, 275),
    ] {
        let pixel = stored.get_pixel(cx, cy);
        assert!(
            is_near_black(pixel),
            "{label} pixels must be masked in stored frame, got {pixel:?}"
        );
    }

    // Benign Korean/version/date OCR region must remain unmasked.
    let benign_pixel = stored.get_pixel(160, 395);
    assert!(
        benign_pixel.0[0] > 200 && benign_pixel.0[1] > 200 && benign_pixel.0[2] > 200,
        "benign Korean/version text pixels must be preserved, got {benign_pixel:?}"
    );

    // Sanitized OCR text must contain the dedicated markers without raw leaks
    // or `[PHONE]-01` partial-redaction residue.
    let ocr_text = match frame.image_payload.as_ref() {
        Some(ImagePayload::Full {
            ocr_text: Some(text),
            ..
        }) => text.as_str(),
        other => panic!("processed full frame must expose sanitized ocr_text, got {other:?}"),
    };
    assert!(
        ocr_text.contains("[KR_DL]"),
        "sanitized OCR text must contain [KR_DL]: {ocr_text}"
    );
    assert!(
        !ocr_text.contains("[PHONE]-01")
            && !ocr_text.contains("-01")
            && !ocr_text.contains("456789"),
        "driver license tail must not leak into OCR text: {ocr_text}"
    );
    assert_eq!(
        ocr_text.matches("[ADDRESS]").count(),
        2,
        "both road and jibun addresses must be masked to [ADDRESS]: {ocr_text}"
    );
    assert!(
        !ocr_text.contains("테헤란로") && !ocr_text.contains("정자동"),
        "raw Korean addresses must not leak into OCR text: {ocr_text}"
    );
    assert!(
        ocr_text.contains("앱 버전 v1.2.3 일정 2026-12-11 14:30"),
        "benign Korean/version/date text must survive unchanged: {ocr_text}"
    );
    Ok(())
}

#[test]
fn korean_driver_license_masked_completely_without_phone_tail_leak() {
    let samples = [
        "11-23-456789-01",
        "11.23.456789.01",
        "11 23 456789 01",
        "서울 11-23-456789-01",
        "경기남부 13-23-456789-01",
        "서울-12-345678-90",
        "동서울 11-23-456789-01",
        "면허번호: 11-23-456789-01 확인",
        "(11-23-456789-01)",
        "운전면허 11-23-456789-01. 만료일 2029-12-31",
    ];

    for level in [
        PiiFilterLevel::Basic,
        PiiFilterLevel::Standard,
        PiiFilterLevel::Strict,
    ] {
        for sample in samples {
            let out = sanitize_title_with_level(sample, level);
            assert!(
                out.contains("[KR_DL]"),
                "driver license not masked at {level:?}: {sample:?} -> {out:?}"
            );
            assert!(
                !out.contains("[PHONE]-01")
                    && !out.contains("[PHONE].01")
                    && !out.contains("[PHONE] 01")
                    && !out.contains("-01")
                    && !out.contains("456789")
                    && !out.contains("345678"),
                "driver license tail or body leaked at {level:?}: {sample:?} -> {out:?}"
            );
            let markers = detect_pii_markers_with_level(sample, level);
            assert!(
                markers.contains(&PiiMarker::KoreanDriverLicense),
                "KoreanDriverLicense marker missing at {level:?} for {sample:?}: {markers:?}"
            );
        }
    }

    assert_eq!(
        sanitize_title_with_level("동서울 11-23-456789-01", PiiFilterLevel::Standard),
        "동서울 [KR_DL]"
    );
    assert_eq!(
        sanitize_title_with_level("면허: (11-23-456789-01), 확인", PiiFilterLevel::Standard),
        "면허: ([KR_DL]), 확인"
    );
    let raw = "운전면허 서울 11-23-456789-01";
    assert_eq!(sanitize_title_with_level(raw, PiiFilterLevel::Off), raw);
}

#[test]
fn korean_driver_license_boundary_guards_and_phone_coexistence() {
    let input = "면허 11-23-456789-01 연락처 010-1234-5678";
    let out = sanitize_title_with_level(input, PiiFilterLevel::Standard);
    assert_eq!(out, "면허 [KR_DL] 연락처 [PHONE]");
    let markers = detect_pii_markers_with_level(input, PiiFilterLevel::Standard);
    assert!(markers.contains(&PiiMarker::KoreanDriverLicense));
    assert!(markers.contains(&PiiMarker::Phone));

    for non_dl in [
        "911-23-456789-01",
        "11-23-456789-012",
        "99-11-23-456789-01",
        "11-23-456789-01-99",
        "11-23.456789-01",
        "010-1234-5678",
        "901010-1234567",
        "서울 2026-12-11 회의",
    ] {
        let masked = sanitize_title_with_level(non_dl, PiiFilterLevel::Standard);
        assert!(
            !masked.contains("[KR_DL]"),
            "non-driver-license wrongly tagged [KR_DL]: {non_dl:?} -> {masked:?}"
        );
    }
}

#[test]
fn korean_road_name_addresses_masked_at_standard_and_strict() {
    let cases = [
        (
            "홍길동 서울특별시 강남구 테헤란로 123 101동 202호",
            "홍길동 [ADDRESS]",
            "테헤란로",
        ),
        ("서울시 서초구 반포대로 45", "[ADDRESS]", "반포대로"),
        (
            "부산광역시 해운대구 센텀중앙로 97 A동 1502호",
            "[ADDRESS]",
            "센텀중앙로",
        ),
        (
            "경기도 성남시 분당구 판교역로 235 에이치스퀘어 N동 5층",
            "[ADDRESS]",
            "판교역로",
        ),
        ("강원특별자치도 춘천시 중앙로 1", "[ADDRESS]", "중앙로"),
        ("세종특별자치시 한누리대로 2130", "[ADDRESS]", "한누리대로"),
        (
            "서울특별시 종로구 사직로8길 34 (내자동)",
            "[ADDRESS]",
            "사직로8길",
        ),
        (
            "대구광역시 중구 동성로2길 12-3, B102호",
            "[ADDRESS]",
            "동성로2길",
        ),
        (
            "강남구 테헤란로 123에서 출발",
            "[ADDRESS]에서 출발",
            "테헤란로",
        ),
        (
            "배송지: 인천광역시 연수구 송도과학로 32 102동 504호입니다.",
            "배송지: [ADDRESS]입니다.",
            "송도과학로",
        ),
        ("서울특별시 중구 세종대로 지하 110", "[ADDRESS]", "세종대로"),
        (
            "충북 청주시 흥덕구 오송읍 오송생명2로 187",
            "[ADDRESS]",
            "오송생명2로",
        ),
        (
            "서울특별시 강남구 테헤란로123 101동202호",
            "[ADDRESS]",
            "테헤란로",
        ),
        (
            "서울특별시 강남구 테헤란로 123, 다음 일정",
            "[ADDRESS], 다음 일정",
            "테헤란로",
        ),
    ];

    for level in [PiiFilterLevel::Standard, PiiFilterLevel::Strict] {
        for (input, expected, leaked_fragment) in cases {
            let out = sanitize_title_with_level(input, level);
            assert_eq!(
                out, expected,
                "road address mismatch at {level:?} for {input:?}"
            );
            assert!(
                !out.contains(leaked_fragment),
                "road name fragment leaked at {level:?}: {out:?}"
            );
            let markers = detect_pii_markers_with_level(input, level);
            assert!(
                markers.contains(&PiiMarker::Address),
                "Address marker missing at {level:?} for {input:?}: {markers:?}"
            );
        }
    }
}

#[test]
fn korean_jibun_addresses_masked_at_standard_and_strict() {
    let cases = [
        ("서울특별시 강남구 역삼동 123-45", "[ADDRESS]", "역삼동"),
        (
            "경기도 성남시 분당구 정자동 178-1 101동 202호",
            "[ADDRESS]",
            "정자동",
        ),
        ("부산광역시 해운대구 우동 1408-5", "[ADDRESS]", "1408-5"),
        (
            "강원도 평창군 대관령면 횡계리 산12-3",
            "[ADDRESS]",
            "횡계리",
        ),
        ("경기도 화성시 봉담읍 상리 123-4", "[ADDRESS]", "봉담읍"),
        ("서울특별시 종로구 종로1가 24 3층", "[ADDRESS]", "종로1가"),
        ("강남구 역삼동 823-1번지", "[ADDRESS]", "823-1"),
        (
            "대전광역시 유성구 봉명동 536-9 B102호",
            "[ADDRESS]",
            "봉명동",
        ),
        ("세종시 조치원읍 교리 12-1", "[ADDRESS]", "조치원읍"),
        (
            "(경기도 성남시 분당구 정자동 178-1)",
            "([ADDRESS])",
            "정자동",
        ),
    ];

    for level in [PiiFilterLevel::Standard, PiiFilterLevel::Strict] {
        for (input, expected, leaked_fragment) in cases {
            let out = sanitize_title_with_level(input, level);
            assert_eq!(
                out, expected,
                "jibun address mismatch at {level:?} for {input:?}"
            );
            assert!(
                !out.contains(leaked_fragment),
                "jibun fragment leaked at {level:?}: {out:?}"
            );
            let markers = detect_pii_markers_with_level(input, level);
            assert!(
                markers.contains(&PiiMarker::Address),
                "Address marker missing at {level:?} for {input:?}: {markers:?}"
            );
        }
    }
}

#[test]
fn korean_addresses_not_masked_at_basic_or_off() {
    let addr = "서울특별시 강남구 테헤란로 123 101동 202호";
    for level in [PiiFilterLevel::Off, PiiFilterLevel::Basic] {
        assert_eq!(
            sanitize_title_with_level(addr, level),
            addr,
            "Korean address must remain unmasked at {level:?}"
        );
    }
}

#[test]
fn non_address_numbers_versions_dates_and_korean_prose_preserved() {
    let benign_cases = [
        "앱 버전 v1.2.3 배포 완료",
        "회의 일정 2026-12-11 14:30 회의실 A",
        "릴리스 날짜 2026.12.11 기준 정상 동작",
        "PR #14310 diff +120 -45 확인 요청",
        "서울 출장 일정 2026-12-11 14:30",
        "서울특별시 강남구 테헤란로 인근 카페",
        "강남구 테헤란로 8길",
        "임시 이동 123건 처리 완료",
        "연구 활동 5단계 점검 및 복구 경로 12번 확인",
        "서울 방향으로 300m 직진 후 동시 가동 24시간 테스트",
        "강남구 맛집 추천 10곳 및 성남시 인구 920000명",
        "경기도 날씨 12도 맑음, 부산 여행 경비 150000원",
        "Visual Studio Code - main.rs (line 120)",
        "포트 8080 응답시간 35ms 정상",
    ];

    for level in [PiiFilterLevel::Standard, PiiFilterLevel::Strict] {
        for sample in benign_cases {
            let out = sanitize_title_with_level(sample, level);
            assert_eq!(
                out, sample,
                "benign text wrongly altered at {level:?}: {sample:?} -> {out:?}"
            );
            assert!(
                !detect_pii_markers_with_level(sample, level).contains(&PiiMarker::Address),
                "benign text falsely flagged as Address at {level:?}: {sample:?}"
            );
        }
    }
}

#[test]
fn calendar_date_and_driver_license_boundary_guards() {
    // Valid calendar date boundaries preserved alongside timestamps.
    for valid in ["1900-01-01 14:30", "2100-12-31 14:30", "2026.01.31 09:05"] {
        assert_eq!(
            sanitize_title_with_level(valid, PiiFilterLevel::Standard),
            valid,
            "valid calendar date+time must survive: {valid:?}"
        );
    }
    // Invalid calendar dates or extended runs must NOT be exempted from phone masking.
    for non_date in [
        "1899-12-11 14:30",
        "2101-01-01 14:30",
        "2026-00-11 14:30",
        "2026-13-11 14:30",
        "2026-12-00 14:30",
        "2026-12-32 14:30",
        "2026-12.11 14:30",
        "2026-12-119",
        "2026-12-11-99",
    ] {
        let out = sanitize_title_with_level(non_date, PiiFilterLevel::Standard);
        assert!(
            out.contains("[PHONE]"),
            "invalid/extended date-like run must fall through to phone masking: {non_date:?} -> {out:?}"
        );
    }

    // Mid-string regional driver's license (non-zero offset + trailing text)
    // and multi-char prefix before a chained numeric run.
    assert_eq!(
        sanitize_title_with_level("면허 서울 11-23-456789-01 확인", PiiFilterLevel::Standard),
        "면허 [KR_DL] 확인"
    );
    assert_eq!(
        sanitize_title_with_level("면허 서울-12-345678-90 확인", PiiFilterLevel::Standard),
        "면허 [KR_DL] 확인"
    );
    let chained =
        sanitize_title_with_level("prefix 99-11-23-456789-01 suffix", PiiFilterLevel::Standard);
    assert!(
        !chained.contains("[KR_DL]"),
        "tail of a longer separated numeric chain must not match [KR_DL]: {chained:?}"
    );
}

#[test]
fn korean_address_boundary_and_detail_unit_guards() {
    // Positive edge cases covering multi-level prefixes, particles, eup/myeon/ri,
    // parenthesized divisions, bridges, and every detail unit form.
    for (input, expected) in [
        ("강남구 테헤란로 123에 위치", "[ADDRESS]에 위치"),
        ("경기도 안산시 상록구 이동 123-4", "[ADDRESS]"),
        ("안산시 상록구 이동 123-4", "[ADDRESS]"),
        ("서울 강남구 이동 123-4", "[ADDRESS]"),
        ("서울특별시 종로구 종로12가 24", "[ADDRESS]"),
        ("화성시 봉담읍 123-4", "[ADDRESS]"),
        ("평창군 대관령면 123-4", "[ADDRESS]"),
        ("서울특별시 강남구 테헤란로 123 ", "[ADDRESS] "),
        ("화성시 봉담읍 상리 123 (상리)", "[ADDRESS]"),
        ("화성시 봉담읍 상리 123 (봉담읍)", "[ADDRESS]"),
        ("서울특별시 강남구 테헤란로 123 제1동 지하 1층", "[ADDRESS]"),
        ("서울특별시 강남구 테헤란로 123 B1층 101-2호실", "[ADDRESS]"),
        (
            "서울특별시 강남구 테헤란로 123 A201호 가동 나호",
            "[ADDRESS]",
        ),
        (
            "서울특별시 강남구 테헤란로 123 IT-센터 M동 1001호",
            "[ADDRESS]",
        ),
        ("서울특별시 강남구 테헤란로 123 101동 B102호", "[ADDRESS]"),
        ("서울특별시 강남구 테헤란로 123 3층301호", "[ADDRESS]"),
    ] {
        assert_eq!(
            sanitize_title_with_level(input, PiiFilterLevel::Standard),
            expected,
            "address boundary mismatch for {input:?}"
        );
    }

    // Negative / partial-boundary cases: prefixes, invalid tokens, suffixes,
    // over-long parens/bridges, and malformed detail units must NOT over-mask.
    for (input, expected) in [
        (
            "테스트서울특별시 강남구 테헤란로 123",
            "테스트서울특별시 [ADDRESS]",
        ),
        ("A서울특별시 강남구 테헤란로 123", "A서울특별시 [ADDRESS]"),
        ("서울역 강남구 테헤란로 123", "서울역 [ADDRESS]"),
        ("서울1 강남구 테헤란로 123", "서울1 [ADDRESS]"),
        (
            "서울특별시 강남구x 테헤란로 123",
            "서울특별시 강남구x 테헤란로 123",
        ),
        (
            "서울특별시 강남구1 테헤란로 123",
            "서울특별시 강남구1 테헤란로 123",
        ),
        (
            "서울특별시 강남구 테헤란로x 123",
            "서울특별시 강남구 테헤란로x 123",
        ),
        ("강남구 테헤란로 123로봇", "강남구 테헤란로 123로봇"),
        ("강남구 이동 123-4", "강남구 이동 123-4"),
        (
            "서울특별시 종로구 종로123가 24",
            "서울특별시 종로구 종로123가 24",
        ),
        ("서울특별시 종로구 1가 24", "서울특별시 종로구 1가 24"),
        (
            "서울특별시 종로구 종1로2가 24",
            "서울특별시 종로구 종1로2가 24",
        ),
        ("강남구 테헤란로 123m", "강남구 테헤란로 123m"),
        ("강남구 테헤란로 123%", "강남구 테헤란로 123%"),
        ("강남구 테헤란로 123.5", "강남구 테헤란로 123.5"),
        ("강남구, 테헤란로 123", "강남구, 테헤란로 123"),
        ("화성시 봉담읍 리 123", "화성시 봉담읍 리 123"),
        ("화성시 봉담읍 관리 123", "화성시 봉담읍 관리 123"),
        ("화성시 봉담읍 상동 123", "화성시 봉담읍 상동 123"),
        ("강남구 대관령면 123-4", "강남구 대관령면 123-4"),
        (
            "서울특별시 강남구 테헤란로 123 (역삼동, 아주긴설명문자열이32바이트를초과하는경우)",
            "[ADDRESS] (역삼동, 아주긴설명문자열이32바이트를초과하는경우)",
        ),
        (
            "서울특별시 강남구 테헤란로 123 래미안 101동 현대타워 202호",
            "[ADDRESS] 현대타워 202호",
        ),
        (
            "서울특별시 강남구 테헤란로 123 abc 3층",
            "[ADDRESS] abc 3층",
        ),
        (
            "서울특별시 강남구 테헤란로 123 일정은 3층",
            "[ADDRESS] 일정은 3층",
        ),
        ("서울특별시 강남구 테헤란로 123 3층a", "[ADDRESS] 3층a"),
        (
            "서울특별시 강남구 테헤란로 123 101동네",
            "[ADDRESS] 101동네",
        ),
        ("서울특별시 강남구 테헤란로 123 A101동", "[ADDRESS] A101동"),
        ("서울특별시 강남구 테헤란로 123 1234층", "[ADDRESS] 1234층"),
        ("서울특별시 강남구 테헤란로 123 A3층", "[ADDRESS] A3층"),
        (
            "서울특별시 강남구 테헤란로 123 동 202호",
            "[ADDRESS] 동 202호",
        ),
        ("서울특별시 강남구 테헤란로 123 A동네", "[ADDRESS] A동네"),
        ("서울특별시 강남구 테헤란로 123 AB", "[ADDRESS] AB"),
        (
            "서울특별시 강남구 테헤란로 123 (역삼동)101동",
            "[ADDRESS]101동",
        ),
        (
            "서울특별시 강남구 테헤란로 123 101동(역삼동)",
            "[ADDRESS](역삼동)",
        ),
    ] {
        assert_eq!(
            sanitize_title_with_level(input, PiiFilterLevel::Standard),
            expected,
            "negative/partial address guard mismatch for {input:?}"
        );
    }
}
