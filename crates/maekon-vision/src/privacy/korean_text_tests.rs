//! Korean particles follow a value without a space, so every kind of value has to be masked with
//! Hangul on either side as well. Add new kinds to the table below.

use super::sanitize_title_with_level;
use maekon_core::config::PiiFilterLevel;

/// Text placed before and after a value: spaced, Hangul before, Hangul after, Hangul on both sides.
const AROUND: [(&str, &str); 4] = [
    ("값 ", " 끝"),
    ("번호는", " 끝"),
    ("값 ", "을 끝"),
    ("번호는", "을 끝"),
];

#[test]
fn every_kind_is_masked_next_to_korean_text() {
    for (value, tag) in [
        ("user@example.com", "[EMAIL]"),
        ("010-1234-5678", "[PHONE]"),
        ("900101-1234567", "[KR_ID]"),
        ("11-23-456789-01", "[KR_DL]"),
        ("123-45-6789", "[SSN]"),
        ("4111 1111 1111 1111", "[CARD]"),
        ("DE89 3704 0044 0532 0130 00", "[IBAN]"),
        ("NL91ABNA0417164300", "[IBAN]"),
        ("sk-abc123def456ghi789jkl0", "[API_KEY]"),
        ("192.168.0.10", "[IP]"),
        ("M1234567", "[PASSPORT]"),
        ("M12345678", "[PASSPORT]"),
        ("M123A4567", "[PASSPORT]"),
    ] {
        for (before, after) in AROUND {
            let text = format!("{before}{value}{after}");
            let masked = sanitize_title_with_level(&text, PiiFilterLevel::Strict);
            assert!(masked.contains(tag), "{text}");
            // The tail is what a half-recognised number leaves behind.
            let tail = &value[value.len() - 4..];
            assert!(!masked.contains(tail), "{text}");
        }
    }
}

#[test]
fn korean_text_around_passport_and_iban_numbers_is_kept() {
    for (value, masked_value) in [
        ("M1234567", "[PASSPORT]"),
        ("M12345678", "[PASSPORT]"),
        ("M123A4567", "[PASSPORT]"),
        ("DE89 3704 0044 0532 0130 00", "DE89[IBAN]"),
        ("NL91ABNA0417164300", "NL91[IBAN]"),
    ] {
        for (before, after) in AROUND {
            assert_eq!(
                sanitize_title_with_level(
                    &format!("{before}{value}{after}"),
                    PiiFilterLevel::Strict
                ),
                format!("{before}{masked_value}{after}")
            );
        }
    }
}

#[test]
fn iban_is_masked_next_to_korean_text_at_the_default_level() {
    assert_eq!(
        sanitize_title_with_level(
            "계좌는DE89 3704 0044 0532 0130 00입니다",
            PiiFilterLevel::Standard
        ),
        "계좌는DE89[IBAN]입니다"
    );
}
