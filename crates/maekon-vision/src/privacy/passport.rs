/// Mask passport numbers. Only applied at Strict level due to high false positive risk.
pub fn mask_passport(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut covered_until = 0;

    for (i, &ch) in chars.iter().enumerate() {
        if i < covered_until {
            continue;
        }
        if let Some(end) = try_parse_passport(&chars, i) {
            result.push_str("[PASSPORT]");
            covered_until = end;
            continue;
        }
        result.push(ch);
    }

    result
}

/// Try to parse a passport number starting at `start`. Returns the end index if found.
/// Patterns: a letter + 7-8 digits (common format across many countries), or a letter +
/// 3 digits + a letter + 4 digits (Korean passports issued since 2021-12-21, `M123A4567`).
///
/// Only ASCII letters and digits continue a word, because Korean particles follow a
/// number without a space.
fn try_parse_passport(chars: &[char], start: usize) -> Option<usize> {
    if !chars[start].is_ascii_alphabetic()
        || (start > 0 && chars[start - 1].is_ascii_alphanumeric())
    {
        return None;
    }
    let digits_at = |from: usize| {
        let rest = chars.get(from..).unwrap_or_default();
        rest.iter().take_while(|c| c.is_ascii_digit()).count()
    };
    let end = match digits_at(start + 1) {
        digits @ 7..=8 => start + 1 + digits,
        3 if chars.get(start + 4).is_some_and(char::is_ascii_alphabetic)
            && digits_at(start + 5) == 4 =>
        {
            start + 9
        }
        _ => return None,
    };
    let continues = chars.get(end).is_some_and(char::is_ascii_alphanumeric);
    (!continues).then_some(end)
}

#[cfg(test)]
mod tests {
    use maekon_core::config::PiiFilterLevel;

    use super::mask_passport;
    use crate::privacy::{detect_pii_markers_with_level, sanitize_title_with_level, PiiMarker};

    #[test]
    fn mask_passport_strict_level() {
        let result =
            sanitize_title_with_level("passport: A12345678 issued 2024", PiiFilterLevel::Strict);
        assert!(result.contains("[PASSPORT]"), "passport not masked");
        assert!(!result.contains("A12345678"), "raw passport still present");
    }

    #[test]
    fn mask_passport_seven_digits() {
        let result = sanitize_title_with_level("doc M1234567 verified", PiiFilterLevel::Strict);
        assert!(result.contains("[PASSPORT]"), "7-digit passport not masked");
    }

    #[test]
    fn mask_passport_not_at_standard_level() {
        let result =
            sanitize_title_with_level("passport: A12345678 issued 2024", PiiFilterLevel::Standard);
        assert!(
            !result.contains("[PASSPORT]"),
            "passport should not be masked at Standard level"
        );
    }

    #[test]
    fn mask_passport_mid_word_not_matched() {
        // "ABC12345678" — preceded by letters, should not match
        let result = sanitize_title_with_level("codeABC12345678 end", PiiFilterLevel::Strict);
        assert!(
            !result.contains("[PASSPORT]"),
            "mid-word should not match passport"
        );
    }

    #[test]
    fn detect_pii_markers_passport() {
        let markers =
            detect_pii_markers_with_level("passport number: B87654321", PiiFilterLevel::Strict);
        assert!(markers.contains(&PiiMarker::Passport));
    }

    #[test]
    fn masks_both_number_formats_and_keeps_the_text_around_them() {
        for (text, expected) in [
            ("M1234567", "[PASSPORT]"),
            ("M12345678", "[PASSPORT]"),
            ("M123A4567", "[PASSPORT]"),
            ("m123a4567", "[PASSPORT]"),
            ("no. M123A4567, valid", "no. [PASSPORT], valid"),
            ("_M123A4567_M1234567", "_[PASSPORT]_[PASSPORT]"),
        ] {
            assert_eq!(mask_passport(text), expected, "input: {text}");
        }
    }

    #[test]
    fn keeps_codes_that_only_resemble_a_passport_number() {
        for text in [
            "M",
            "M123",
            "M123A",
            "M123456",
            "M123456789",
            "M12A4567",
            "M1234A567",
            "M123A456",
            "M123A45678",
            "M123AB4567",
            "M123-4567",
            "MM123A4567",
            "1M123A4567",
            "M123A4567B",
            "M1234567B",
            "12345678",
            "#1234567",
            "번호1234567",
            "번호123A4567",
        ] {
            assert_eq!(mask_passport(text), text);
        }
    }
}
