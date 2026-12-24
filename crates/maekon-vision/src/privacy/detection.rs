use maekon_core::config::{PiiFilterLevel, PrivacyConfig};

use super::passport::mask_passport;
use super::redaction::{
    mask_api_keys, mask_credit_cards, mask_emails, mask_high_entropy_secrets, mask_iban,
    mask_ip_addresses, mask_korean_id, mask_phone_numbers, mask_ssn, mask_user_paths,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PiiMarker {
    Email,
    Phone,
    Card,
    KoreanId,
    KoreanDriverLicense,
    Ssn,
    Iban,
    ApiKey,
    Ip,
    UserPath,
    Passport,
    Address,
}

pub fn sanitize_title_with_level(title: &str, level: PiiFilterLevel) -> String {
    match level {
        PiiFilterLevel::Off => title.to_string(),
        PiiFilterLevel::Basic => {
            let mut result = title.to_string();
            result = mask_emails(&result);
            // Mask Korean driver's licenses before phone numbers so the phone
            // scanner never consumes the leading 10 digits and leaks the
            // trailing 2 check digits as `[PHONE]-01` (#14310).
            result = mask_korean_driver_license(&result);
            result = mask_phone_numbers(&result);
            result
        }
        PiiFilterLevel::Standard => {
            // Structural maskers, then the entropy fallback as the FINAL step.
            let result = mask_structural_chain(title);
            // Entropy fallback (#8041): mask prefix-less high-entropy secrets the
            // prefix-anchored `mask_api_keys` misses. Runs LAST so it never clobbers
            // an earlier masker's marker (`[USER]`/`[CARD]`/…); the shared heuristic
            // also skips path / URL / IP-shaped tokens. Standard is the shipped
            // default AND the export/LLM egress level, so it must run here — over-
            // masking a high-entropy non-secret never leaks (#6826).
            mask_high_entropy_secrets(&result)
        }
        PiiFilterLevel::Strict => {
            // Standard's structural chain + IP + passport, THEN the entropy fallback
            // last of all — so an IPv6/IPv4 address is already `[IP]` before the
            // entropy pass runs and is therefore skipped rather than mis-masked as
            // `[API_KEY]`.
            let mut result = mask_structural_chain(title);
            result = mask_ip_addresses(&result);
            result = mask_passport(&result);
            mask_high_entropy_secrets(&result)
        }
    }
}

/// Structural (pattern-anchored) masker chain shared by Standard and Strict.
///
/// Structured numeric PII (IBAN, Korean RRN, Korean driver's license, SSN,
/// card) and Korean addresses run BEFORE phone numbers so the broadened phone
/// scanner cannot partially consume them (e.g. `11-23-456789-01` -> `[PHONE]-01`,
/// #14310). Basic masks email, Korean driver's licenses, and phone; this chain
/// is a strict superset of Basic.
fn mask_structural_chain(title: &str) -> String {
    let mut result = mask_emails(title);
    result = mask_iban(&result);
    result = mask_korean_id(&result);
    result = mask_korean_driver_license(&result);
    result = mask_ssn(&result);
    result = mask_credit_cards(&result);
    result = mask_korean_addresses(&result);
    result = mask_phone_numbers(&result);
    result = mask_user_paths(&result);
    mask_api_keys(&result)
}

pub fn sanitize_title(title: &str) -> String {
    sanitize_title_with_level(title, PiiFilterLevel::Standard)
}

pub fn detect_pii_markers_with_level(text: &str, level: PiiFilterLevel) -> Vec<PiiMarker> {
    let masked = sanitize_title_with_level(text, level);
    const TAGS: &[(&str, PiiMarker)] = &[
        ("[EMAIL]", PiiMarker::Email),
        ("[PHONE]", PiiMarker::Phone),
        ("[CARD]", PiiMarker::Card),
        ("[KR_ID]", PiiMarker::KoreanId),
        ("[KR_DL]", PiiMarker::KoreanDriverLicense),
        ("[SSN]", PiiMarker::Ssn),
        ("[IBAN]", PiiMarker::Iban),
        ("[API_KEY]", PiiMarker::ApiKey),
        ("[IP]", PiiMarker::Ip),
        ("[USER]", PiiMarker::UserPath),
        ("[PASSPORT]", PiiMarker::Passport),
        ("[ADDRESS]", PiiMarker::Address),
    ];
    TAGS.iter()
        .filter_map(|&(tag, marker)| marker_inserted(text, &masked, tag).then_some(marker))
        .collect()
}

pub fn is_sensitive_segment_with_level(text: &str, level: PiiFilterLevel) -> bool {
    !detect_pii_markers_with_level(text, level).is_empty()
}

fn marker_inserted(original: &str, masked: &str, marker: &str) -> bool {
    masked.contains(marker) && (!original.contains(marker) || masked != original)
}

pub const SENSITIVE_APP_KEYWORDS: &[&str] = &[
    // Password managers
    "1password",
    "lastpass",
    "bitwarden",
    "dashlane",
    "keepass",
    "enpass",
    "nordpass",
    // Financial
    "bank",
    "banking",
    "wallet",
    "trading",
    "crypto",
    "coinbase",
    "binance",
    // 2FA / OTP apps
    "authenticator",
    "2fa",
    "otp",
    "authy",
    // Secrets storage
    "vault",
    "keychain",
    // Encrypted-messaging apps
    "signal",
    "telegram",
    "whatsapp",
    "threema",
    "session",
    "wire",
    // Encrypted email clients (desktop apps / standalone windows)
    "protonmail",
    "proton mail",
    "tutanota",
];

/// Password managers, encrypted notes, financial/brokerage/payment, and
/// health/legal/document-signing product names (pipe-delimited SSOT).
const SENSITIVE_APP_PRODUCT_NAMES: &str = concat!(
    "keeper|keeper security|roboform|sticky password|password safe|strongbox|standard notes|",
    "standardnotes|robinhood|fidelity|vanguard|charles schwab|schwab|etrade|e trade|",
    "interactive brokers|ibkr|webull|wealthfront|betterment|sofi|paypal|venmo|cash app|",
    "epic hyperspace|epic haiku|epic canto|cerner|oracle health|athenahealth|mychart|",
    "doxy me|doximity|simplepractice|clio|mycase|rocket matter|netdocuments|docusign"
);

const SENSITIVE_APP_CATEGORY_PHRASES: &str = concat!(
    "password manager|secure notes|credit union|investment account|brokerage account|",
    "wealth management|retirement account|medical record|health record|patient chart|",
    "electronic health record|medical chart|tax prep|tax filing|payroll portal|",
    "law practice|legal case"
);

const SENSITIVE_APP_CATEGORY_TOKENS: &str = concat!(
    "emr|ehr|hipaa|patient|clinic|hospital|medical|health|brokerage|broker|",
    "investment|wealth|retirement|payroll|tax|legal|attorney|notary"
);

/// Window-title substrings that indicate a browser tab is showing a sensitive
/// webmail or security service.  Checked by [`should_exclude`] when
/// `auto_exclude_sensitive` is `true` and the *app* itself is not already
/// flagged (e.g. the app is "Chrome" or "Firefox").
///
/// All entries are lowercase; comparison is done after `to_lowercase()`.
pub const SENSITIVE_TITLE_SUBSTRINGS: &[&str] = &[
    "proton mail",
    "protonmail",
    "tutanota",
    "signal",
    "telegram web",
    "whatsapp web",
    "wire web",
    "keepass",
    "bitwarden",
    "1password",
    "lastpass",
    "authy",
];

pub fn is_sensitive_app(app_name: &str) -> bool {
    let lower = app_name.to_lowercase();
    if SENSITIVE_APP_KEYWORDS.iter().any(|kw| lower.contains(kw)) {
        return true;
    }

    let normalized = normalize_app_name(app_name);
    if normalized.is_empty() {
        return false;
    }
    let compact = compact_app_name(&normalized);

    if SENSITIVE_APP_PRODUCT_NAMES.split('|').any(|name| {
        normalized_phrase_matches(&normalized, name) || compact_product_matches(&compact, name)
    }) {
        return true;
    }

    if SENSITIVE_APP_CATEGORY_PHRASES
        .split('|')
        .any(|phrase| normalized_phrase_matches(&normalized, phrase))
    {
        return true;
    }

    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    SENSITIVE_APP_CATEGORY_TOKENS
        .split('|')
        .any(|category| tokens.contains(&category))
}

fn normalize_app_name(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn compact_app_name(value: &str) -> String {
    normalize_app_name(value).replace(' ', "")
}

fn compact_product_matches(compact_name: &str, product_name: &str) -> bool {
    let normalized_product = normalize_app_name(product_name);
    if normalized_product.split_whitespace().count() < 2 {
        return false;
    }

    compact_name.contains(&compact_app_name(&normalized_product))
}

fn normalized_phrase_matches(normalized_app_name: &str, phrase: &str) -> bool {
    let normalized_phrase = normalize_app_name(phrase);
    if normalized_phrase.is_empty() {
        return false;
    }
    if normalized_app_name == normalized_phrase {
        return true;
    }

    normalized_app_name
        .split_whitespace()
        .collect::<Vec<_>>()
        .windows(normalized_phrase.split_whitespace().count())
        .any(|window| window.join(" ") == normalized_phrase)
}

pub fn matches_exclusion_pattern(app_name: &str, patterns: &[String]) -> bool {
    let lower = app_name.to_lowercase();
    patterns.iter().any(|pattern| {
        let pat = pattern.to_lowercase();
        if let Some(rest) = pat.strip_prefix('*') {
            if let Some(keyword) = rest.strip_suffix('*') {
                lower.contains(keyword)
            } else {
                lower.ends_with(rest)
            }
        } else if let Some(prefix) = pat.strip_suffix('*') {
            lower.starts_with(prefix)
        } else {
            lower == pat
        }
    })
}

/// Returns `true` when a browser/window *title* reveals a sensitive service
/// even though the host *app* (e.g. "Google Chrome") is not itself flagged.
///
/// Uses high-precision detection only, because titles are free-form prose:
/// - distinctive coined service names (`SENSITIVE_TITLE_SUBSTRINGS`,
///   `coinbase`/`binance`) matched as substrings;
/// - product names ([`SENSITIVE_APP_PRODUCT_NAMES`]) and category *phrases*
///   ([`SENSITIVE_APP_CATEGORY_PHRASES`]) matched **whole-word** only.
///
/// It deliberately omits, versus [`is_sensitive_app`]:
/// - [`SENSITIVE_APP_CATEGORY_TOKENS`] and generic [`SENSITIVE_APP_KEYWORDS`]
///   (bare "tax"/"legal"/"bank"/"session" collide with ordinary titles), and
/// - `compact_product_matches` (its space-removed substring match collides with
///   ordinary titles, e.g. "e trade" → "etrade" would hit "live trade room").
///
/// Common-word product names (e.g. "fidelity") still match whole-word and may
/// over-exclude a title that merely uses the word — acceptable for a privacy
/// feature where over-exclusion never leaks (#6826).
pub fn title_reveals_sensitive_service(window_title: &str) -> bool {
    let title_lower = window_title.to_lowercase();

    // Webmail / security / messaging services (original set).
    if SENSITIVE_TITLE_SUBSTRINGS
        .iter()
        .any(|kw| title_lower.contains(kw))
    {
        return true;
    }

    // Distinctive finance service names that are safe as raw substrings.
    if ["coinbase", "binance"]
        .iter()
        .any(|kw| title_lower.contains(kw))
    {
        return true;
    }

    // Brokerage / health / legal / payment product names and category phrases,
    // matched WHOLE-WORD (no compact-substring path) to keep titles precise.
    let normalized = normalize_app_name(window_title);
    if normalized.is_empty() {
        return false;
    }

    if SENSITIVE_APP_PRODUCT_NAMES
        .split('|')
        .any(|name| normalized_phrase_matches(&normalized, name))
    {
        return true;
    }

    SENSITIVE_APP_CATEGORY_PHRASES
        .split('|')
        .any(|phrase| normalized_phrase_matches(&normalized, phrase))
}

/// Window-title markers that reveal a browser is running in a private /
/// incognito session (#8045 C4).
///
/// LIMITATION (documented deliberately): no cross-platform OS API exposes a
/// third-party browser's private-browsing state — only the browser itself knows
/// it. Title-string heuristics are therefore the industry-standard approach
/// (the same technique Windows Recall and comparable capture tools use to
/// exclude private windows). Each major browser writes a distinctive marker into
/// the window title of a private window; we match those markers
/// case-insensitively as substrings. The set is DATA, not logic — add a browser
/// or locale by adding its marker string here, no code change required.
///
/// All entries are lowercase; comparison is done after `to_lowercase()` (which
/// is a no-op for the CJK markers). Localized markers cover the product's
/// locales (en/ko/ja/zh-CN/es) for the browsers that localize the marker.
pub const PRIVATE_WINDOW_TITLE_MARKERS: &[&str] = &[
    // Chrome / Chromium / Brave "Incognito" marker, per locale (the literal on
    // each line IS the marker; the trailing tag is only the locale it belongs to).
    "incognito",    // en
    "시크릿 모드",  // ko
    "シークレット", // ja
    "无痕",         // zh-CN
    "incógnito",    // es
    // Microsoft Edge "InPrivate" (Edge keeps this marker across locales).
    "inprivate",
    // Mozilla Firefox "Private Browsing" / "(Private)", per locale.
    "private browsing",         // en (also Apple Safari)
    "(private)",                // en Firefox short suffix form
    "사생활 보호",              // ko
    "プライベートブラウジング", // ja
    "隐私浏览",                 // zh-CN
    "navegación privada",       // es
                                // Apple Safari "Private Browsing" is covered by the en marker above.
];

/// Returns `true` when a browser window *title* indicates a private / incognito
/// session (see [`PRIVATE_WINDOW_TITLE_MARKERS`] for the rationale, marker set,
/// and the platform limitation). Matched case-insensitively as a substring.
///
/// Consumers gate this behind `auto_exclude_sensitive` (see [`should_exclude`]),
/// so a private window is excluded from capture the same way a sensitive-service
/// title is — over-exclusion of a non-private title that merely contains a
/// marker word never leaks (#6826).
pub fn title_indicates_private_window(window_title: &str) -> bool {
    let title_lower = window_title.to_lowercase();
    PRIVATE_WINDOW_TITLE_MARKERS
        .iter()
        .any(|marker| title_lower.contains(marker))
}

/// Canonicalize an application identity for exact-list comparisons.
///
/// Windows activity monitors report executable identities such as
/// `Notepad.exe`, while settings surfaces and imported policies commonly store
/// the human-facing name `Notepad`. Treat the platform suffix as transport
/// metadata without weakening the exclusion into a substring match.
fn canonical_exact_app_identity(app_name: &str) -> String {
    let normalized = app_name.trim().to_lowercase();
    normalized
        .strip_suffix(".exe")
        .unwrap_or(&normalized)
        .to_string()
}

pub fn should_exclude(
    app_name: &str,
    window_title: &str,
    excluded_apps: &[String],
    excluded_app_patterns: &[String],
    excluded_title_patterns: &[String],
    auto_exclude_sensitive: bool,
) -> bool {
    let exact_identity = canonical_exact_app_identity(app_name);
    if excluded_apps
        .iter()
        .any(|candidate| canonical_exact_app_identity(candidate) == exact_identity)
    {
        return true;
    }

    if matches_exclusion_pattern(app_name, excluded_app_patterns) {
        return true;
    }

    if matches_exclusion_pattern(window_title, excluded_title_patterns) {
        return true;
    }

    if auto_exclude_sensitive && is_sensitive_app(app_name) {
        return true;
    }

    // Also exclude when a browser title reveals a sensitive webmail, security,
    // finance, health, or legal service even though the host app (e.g. Chrome)
    // is not itself flagged (#6826).
    if auto_exclude_sensitive && title_reveals_sensitive_service(window_title) {
        return true;
    }

    // #8045 C4: exclude private / incognito browser windows. The user opened a
    // private window precisely so its contents are not retained; treat it like a
    // sensitive-service title and drop it from capture under the same
    // `auto_exclude_sensitive` policy (title heuristics are the only signal
    // available — see `title_indicates_private_window`).
    if auto_exclude_sensitive && title_indicates_private_window(window_title) {
        return true;
    }

    false
}

/// Convenience wrapper over [`should_exclude`] taking the whole
/// [`PrivacyConfig`].
///
/// Every boundary that enforces the exclusion policy (capture-time gate,
/// egress upload, external OCR, external LLM) must resolve the same five
/// config fields in the same order; routing them all through this single
/// seam keeps the wiring from drifting between call sites (#7909).
pub fn should_exclude_by_policy(
    privacy: &PrivacyConfig,
    app_name: &str,
    window_title: &str,
) -> bool {
    should_exclude(
        app_name,
        window_title,
        &privacy.excluded_apps,
        &privacy.excluded_app_patterns,
        &privacy.excluded_title_patterns,
        privacy.auto_exclude_sensitive,
    )
}

/// Match `YYYY-MM-DD`/`YYYY.MM.DD` dates so phone masking preserves timestamps (#14310).
pub(super) fn try_parse_calendar_date(c: &[char], s: usize) -> Option<usize> {
    let [y0, y1, y2, y3, sep @ ('-' | '.'), m0, m1, sep2, d0, d1, rest @ ..] = c.get(s..)? else {
        return None;
    };
    let bad_tail = matches!(rest, [n, ..] if n.is_ascii_digit())
        || matches!(rest, [ns, n, ..] if ns == sep && n.is_ascii_digit());
    if sep != sep2 || bad_tail {
        return None;
    }
    let p = |ds: &[char]| ds.iter().collect::<String>().parse::<u16>().ok();
    let ok = (1900..=2100).contains(&p(&[*y0, *y1, *y2, *y3])?)
        && (1..=12).contains(&p(&[*m0, *m1])?)
        && (1..=31).contains(&p(&[*d0, *d1])?);
    ok.then_some(s + 10)
}

const KR_DL_REGIONS: &str = "경기북부 경기남부 서울 부산 대구 인천 광주 대전 울산 세종 경기 강원 충북 충남 전북 전남 경북 경남 제주";
const KR_SIDO: &str = "강원특별자치도 전북특별자치도 제주특별자치도 세종특별자치시 서울특별시 부산광역시 대구광역시 인천광역시 광주광역시 대전광역시 울산광역시 충청북도 충청남도 전라북도 전라남도 경상북도 경상남도 경기도 강원도 제주도 서울시 부산시 대구시 인천시 광주시 대전시 울산시 세종시 서울 부산 대구 인천 광주 대전 울산 세종 경기 강원 충북 충남 전북 전남 경북 경남 제주";
const KR_NON_ADMIN: &str = "비상시 유사시 필요시 완료시 오류시 실패시 성공시 접속시 실행시 종료시 시작시 변경시 삭제시 저장시 요청시 응답시 출입구 비상구 배출구 흡입구 통풍구 신도시 대도시 소도시 수도권";
const KR_NON_ROAD: &str = "경로 회로 수로 항로 진로 판로 통로 활주로 근로 피로 포로 화로 난로 가로 세로 바로 서로 따로 새로 실제로 그대로 원래대로 반대로 임의로 별도로 추가로 참고로 최초로 내부로 외부로 위로 아래로 뒤로 앞으로 출근길 퇴근길 등굣길 하굣길 산책길 지름길 갈림길 꽃길 눈길 손길 발길 숨길 물길 뱃길 하늘길";
const KR_NON_DONG: &str = "활동 행동 변동 자동 수동 연동 공동 가동 작동 구동 기동 출동 운동 노동 아동 감동 충동 진동 파동 유동 부동 합동 협동 선동 소동 폭동 혼동 제동 반동 발동 전동 냉동 해동 격동 요동 차동 능동 피동";
const KR_NON_MYEON: &str = "화면 도면 측면 전면 후면 단면 표면 정면 방면 평면 곡면 양면 내면 외면 이면 지면 수면 라면 가면 사면 오면 보면 하면 되면 아니면 있으면 없으면";
const KR_NON_RI: &str = "관리 처리 정리 분리 논리 원리 물리 수리 대리 요리 자리 거리 마무리";
const KR_POSTPOS: &str = "입니다 에서는 에서도 에서만 으로는 으로도 으로만 까지는 부터는 에서 으로 까지 부터 이며 이고 이나 이라";

fn is_hangul(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

fn is_kr_word(c: char) -> bool {
    is_hangul(c) || c.is_ascii_alphanumeric()
}

fn dlen(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_digit).count()
}

fn mask_spans_str(text: &str, tag: &str, f: impl Fn(&str, usize) -> Option<usize>) -> String {
    let (mut out, mut cur) = (String::with_capacity(text.len()), 0);
    for (i, ch) in text.char_indices() {
        if i < cur {
            continue;
        }
        if let Some(n) = f(text, i) {
            out.push_str(tag);
            cur = i + n;
        } else {
            out.push(ch);
        }
    }
    out
}

/// Mask Korean driver's licenses (`DD-DD-DDDDDD-DD`, optional regional prefix,
/// or legacy `Region-DD-DDDDDD-DD`) -> `[KR_DL]` before phone masking (#14310).
fn mask_korean_driver_license(text: &str) -> String {
    let dl = |fb: &[u8], at: usize, n: usize, seps: &[usize], lead: bool| -> Option<usize> {
        let (head, rest) = fb.get(at..)?.split_at_checked(n)?;
        let sep = head[seps[0]];
        let l_ext = lead
            && matches!(sep, b'-' | b'.')
            && matches!(&fb[..at], [.., d, s] if d.is_ascii_digit() && *s == sep);
        let t_ext = matches!(rest, [d, ..] if d.is_ascii_digit())
            || matches!(rest, [b'-' | b'.', d, ..] if d.is_ascii_digit());
        let ok = matches!(sep, b'-' | b'.' | b' ')
            && !l_ext
            && !t_ext
            && seps.iter().all(|&o| head[o] == sep)
            && (0..n).all(|o| seps.contains(&o) || head[o].is_ascii_digit());
        ok.then_some(n)
    };
    mask_spans_str(text, "[KR_DL]", |full, i| {
        let (r, prev, fb) = (&full[i..], full[..i].chars().next_back(), full.as_bytes());
        if !prev.is_some_and(is_kr_word) {
            if let Some(a) = KR_DL_REGIONS.split(' ').find_map(|p| r.strip_prefix(p)) {
                let tail = a.strip_prefix([' ', '-', '.']).unwrap_or(a);
                let at = full.len() - tail.len();
                if let Some(n) =
                    dl(fb, at, 15, &[2, 5, 12], false).or_else(|| dl(fb, at, 12, &[2, 9], false))
                {
                    return Some((r.len() - tail.len()) + n);
                }
            }
        }
        if prev.is_some_and(|c| c.is_ascii_digit()) {
            return None;
        }
        dl(fb, i, 15, &[2, 5, 12], true)
    })
}

/// Mask Korean road-name and lot-number addresses -> `[ADDRESS]` at Standard+ (#14310).
fn mask_korean_addresses(text: &str) -> String {
    mask_spans_str(text, "[ADDRESS]", |full, i| {
        (!full[..i].chars().next_back().is_some_and(is_kr_word))
            .then(|| try_parse_kr_address(&full[i..]))
            .flatten()
    })
}

fn split_kr_tok(s: &str, digits: bool) -> Option<(&str, &str)> {
    s.chars().next().filter(|&c| is_hangul(c))?;
    let e = s
        .find(|c: char| !(is_hangul(c) || (digits && c.is_ascii_digit())))
        .unwrap_or(s.len());
    let (tok, r) = s.split_at(e);
    (!r.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())).then_some((tok, r))
}

fn ok_hangul_end(r: &str) -> bool {
    r.chars().next().is_none_or(|c| {
        !is_hangul(c)
            || KR_POSTPOS.split(' ').any(|p| r.starts_with(p))
            || ("에의은는이가을를로와과".contains(c)
                && !r[c.len_utf8()..].chars().next().is_some_and(is_hangul))
    })
}

fn valid_dong_ga(tok: &str, prefix: bool) -> bool {
    if !(2..=12).contains(&tok.chars().count()) {
        return false;
    }
    if tok.ends_with('동') {
        return !KR_NON_DONG.split(' ').any(|w| w == tok) && (prefix || tok != "이동");
    }
    tok.strip_suffix('가').is_some_and(|st| {
        let d = st.bytes().rev().take_while(u8::is_ascii_digit).count();
        let base = &st[..st.len() - d];
        (1..=2).contains(&d) && !base.is_empty() && base.chars().all(is_hangul)
    })
}

fn parse_addr_num<'a>(s: &'a str, pre: &str, beonji: bool) -> Option<&'a str> {
    let nz = |x: &str| matches!(x.as_bytes().first(), Some(b'1'..=b'9'));
    let s = s
        .strip_prefix(pre)
        .map(|r| r.trim_start_matches([' ', '\t']))
        .filter(|r| nz(r))
        .unwrap_or(s);
    let mut r = &s[nz(s).then(|| dlen(s)).filter(|&n| n <= 5)?..];
    if let Some(a) = r.strip_prefix('-').filter(|a| nz(a)) {
        let sub = dlen(a);
        r = &a[(sub <= 5).then_some(sub)?..];
    }
    let Some(nx) = r.chars().next() else {
        return Some(r);
    };
    let bad = nx.is_ascii_alphanumeric()
        || matches!(nx, '%' | '℃' | '°')
        || matches!(r.as_bytes(), [b'-' | b'.' | b':', d, ..] if d.is_ascii_digit());
    if bad {
        return None;
    }
    if beonji {
        if let Some(a) = r.strip_prefix("번지") {
            return ok_hangul_end(a).then_some(a);
        }
    }
    (!is_hangul(nx) || ok_hangul_end(r)).then_some(r)
}

fn try_parse_kr_address(start: &str) -> Option<usize> {
    let has = |l: &str, t: &str| l.split(' ').any(|w| w == t);
    fn req_ws(r: &str) -> Option<&str> {
        r.strip_prefix([' ', '\t'])
            .map(|t| t.trim_start_matches([' ', '\t']))
    }
    let sg = |t: &str| -> Option<char> {
        let (last, n) = (t.chars().next_back()?, t.chars().count());
        let ok = matches!(last, '시' | '군' | '구')
            && (2..=6).contains(&n)
            && if n == 2 {
                has("중구 동구 서구 남구 북구", t)
            } else {
                !has(KR_NON_ADMIN, t)
            };
        ok.then_some(last)
    };
    let (mut rest, has_sido, sejong) = match KR_SIDO.split(' ').find_map(|sd| {
        let a = start.strip_prefix(sd)?;
        (!a.chars().next().is_some_and(is_kr_word)).then(|| {
            (
                matches!(sd, "세종특별자치시" | "세종시" | "세종"),
                req_ws(a),
            )
        })
    }) {
        Some((sj, Some(a))) => (a, true, sj),
        Some((_, None)) => return None,
        None => (start, false, false),
    };
    let (mut sg_n, mut last_sg) = (0, None);
    if let Some((s1, a1)) = split_kr_tok(rest, false).and_then(|(t, a)| Some((sg(t)?, a))) {
        (sg_n, last_sg, rest) = (1, Some(s1), req_ws(a1)?);
        if s1 == '시' {
            if let Some((_, a2)) = split_kr_tok(rest, false).filter(|&(t, _)| sg(t) == Some('구'))
            {
                (sg_n, last_sg, rest) = (2, Some('구'), req_ws(a2)?);
            }
        }
    }
    if sg_n == 0 && !sejong {
        return None;
    }
    let multi = has_sido || sg_n >= 2;
    let is_road = |t: &str| {
        (2..=16).contains(&t.chars().count())
            && t.ends_with(['로', '길'])
            && !t.ends_with("으로")
            && t[..t.len() - 3].chars().any(is_hangul)
            && !has(KR_NON_ROAD, t)
    };
    let is_ri =
        |t: &str| (2..=6).contains(&t.chars().count()) && t.ends_with('리') && !has(KR_NON_RI, t);
    fn named<'a>(s: &'a str, ok: &dyn Fn(&str) -> bool, pre: &str, bj: bool) -> Option<&'a str> {
        let (tok, after) = split_kr_tok(s, true)?;
        if ok(tok) {
            return parse_addr_num(req_ws(after)?, pre, bj);
        }
        let st = tok.trim_end_matches(|c: char| c.is_ascii_digit());
        ok(st)
            .then(|| parse_addr_num(&s[st.len()..], "", bj))
            .flatten()
    }
    let is_em = |t: &str| {
        (2..=6).contains(&t.chars().count())
            && (t.ends_with('읍')
                || (t.ends_with('면') && !t.ends_with("으면") && !has(KR_NON_MYEON, t)))
    };
    let body = if let Some((tok, after)) = split_kr_tok(rest, false).filter(|&(t, _)| is_em(t)) {
        let nx = req_ws(after)?;
        let direct = tok.ends_with('읍') || last_sg != Some('구');
        named(nx, &is_road, "지하", false)
            .or_else(|| named(nx, &is_ri, "산", true))
            .or_else(|| direct.then(|| parse_addr_num(nx, "산", true)).flatten())?
    } else {
        named(rest, &is_road, "지하", false)
            .or_else(|| named(rest, &|t| valid_dong_ga(t, multi), "산", true))?
    };
    let (mut tail, mut bridged, mut had_unit) = (body, false, false);
    for _ in 0..6 {
        let cur = tail
            .strip_prefix(',')
            .unwrap_or(tail)
            .trim_start_matches([' ', '\t']);
        if cur.is_empty() {
            break;
        }
        let sep = cur.len() != tail.len();
        if !(sep || (had_unit && cur.as_bytes()[0].is_ascii_digit())) {
            break;
        }
        if let Some((t, r)) = cur
            .strip_prefix('(')
            .and_then(|s| split_kr_tok(s.trim_start_matches([' ', '\t']), true))
        {
            let div = valid_dong_ga(t, true) || is_ri(t) || is_em(t);
            if let Some(k) = div
                .then(|| r.find([')', '\n', '\r', '[', '(']))
                .flatten()
                .filter(|&k| r.as_bytes()[k] == b')' && k <= 32)
            {
                tail = &r[k + 1..];
                continue;
            }
        }
        if let Some(a) = parse_kr_detail_unit(cur) {
            (tail, had_unit) = (a, true);
            continue;
        }
        if !bridged && sep {
            let bl = cur
                .find(|c: char| !(is_kr_word(c) || c == '-'))
                .unwrap_or(cur.len());
            let (bt, btail) = cur.split_at(bl);
            let ok_b = (2..=14).contains(&bt.chars().count())
                && bt.chars().any(is_hangul)
                && !bt.ends_with(|c| "은는을를에의과와도다요".contains(c));
            if let Some(a) = ok_b
                .then(|| req_ws(btail).and_then(parse_kr_detail_unit))
                .flatten()
            {
                (tail, bridged, had_unit) = (a, true, true);
                continue;
            }
        }
        break;
    }
    Some(start.len() - tail.len())
}

fn parse_kr_detail_unit(s: &str) -> Option<&str> {
    let ok =
        |r: &str| !r.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) && ok_hangul_end(r);
    let (ns, pre) = if let Some(a) = s.strip_prefix("지하") {
        (a.trim_start_matches([' ', '\t']), Some('지'))
    } else if let Some(a) = s.strip_prefix('제') {
        (a, Some('제'))
    } else if let Some(&b) = s.as_bytes().first().filter(|b| b.is_ascii_alphabetic()) {
        (&s[1..], Some(b as char))
    } else {
        (s, None)
    };
    let dl = dlen(ns);
    if (1..=5).contains(&dl) {
        let t = &ns[dl..];
        let h = t
            .strip_prefix('-')
            .map(|u| (1..=3).contains(&dlen(u)).then(|| &u[dlen(u)..]))
            .unwrap_or(Some(t));
        let unit = (pre.is_none() || pre == Some('제'))
            .then(|| t.strip_prefix('동'))
            .flatten()
            .or_else(|| {
                ((pre.is_none() || matches!(pre, Some('지' | 'B' | 'b'))) && dl <= 3)
                    .then(|| t.strip_prefix('층'))
                    .flatten()
            })
            .or_else(|| {
                (pre != Some('제'))
                    .then(|| h?.strip_prefix("호실").or_else(|| h?.strip_prefix('호')))
                    .flatten()
            });
        if let Some(a) = unit.filter(|a| ok(a)) {
            return Some(a);
        }
    }
    let al = s
        .bytes()
        .take(2)
        .take_while(u8::is_ascii_alphabetic)
        .count();
    if al > 0 {
        if let Some(a) = s[al..].strip_prefix('동').filter(|a| ok(a)) {
            return Some(a);
        }
    }
    let ch = s
        .chars()
        .next()
        .filter(|&c| "가나다라마바사아자차카타파하".contains(c))?;
    s[ch.len_utf8()..]
        .strip_prefix(['동', '호'])
        .filter(|a| ok(a))
}

#[cfg(test)]
mod private_window_tests {
    use super::*;

    /// #8045 C4: representative private-window titles across the major browsers
    /// and the product's locales are all detected.
    #[test]
    fn private_window_titles_detected_per_browser_and_locale() {
        let private = [
            // Chrome / Chromium / Brave (Incognito), en + localized.
            "GitHub - Google Chrome - Incognito",
            "네이버 - Chrome - 시크릿 모드",
            "ニュース - Google Chrome - シークレット",
            "百度 - Google Chrome - 无痕式",
            "Noticias - Google Chrome - Incógnito",
            // Microsoft Edge — InPrivate.
            "Bing - Microsoft Edge - InPrivate",
            // Firefox — Private Browsing / (Private) + localized.
            "Mozilla Firefox (Private Browsing)",
            "Wikipedia — Mozilla Firefox — (Private)",
            "위키백과 — Mozilla Firefox 사생활 보호 모드",
            "ウィキペディア — Mozilla Firefox プライベートブラウジング",
            "维基百科 — Mozilla Firefox 隐私浏览",
            "Wikipedia — Mozilla Firefox (Navegación privada)",
            // Safari — Private Browsing.
            "Start Page — Private Browsing",
        ];
        for title in private {
            assert!(
                title_indicates_private_window(title),
                "expected private-window detection for: {title:?}"
            );
        }
    }

    /// Ordinary titles that do not indicate a private window are NOT detected,
    /// so normal capture is unaffected.
    #[test]
    fn ordinary_titles_not_detected_as_private() {
        let ordinary = [
            "Inbox (12) - Gmail - Google Chrome",
            "report-final.docx - Word",
            "src/main.rs - oneshim - Visual Studio Code",
            "Zoom Meeting",
            "Slack | general | oneshim",
            "Terminal — bash",
        ];
        for title in ordinary {
            assert!(
                !title_indicates_private_window(title),
                "ordinary title must not be flagged private: {title:?}"
            );
        }
    }

    /// A private-window title is excluded from capture when
    /// `auto_exclude_sensitive` is on, and captured when it is off (the setting
    /// gates the behavior, mirroring the sensitive-service title path).
    #[test]
    fn should_exclude_gates_private_window_on_auto_exclude_sensitive() {
        let title = "GitHub - Google Chrome - Incognito";
        assert!(
            should_exclude("Google Chrome", title, &[], &[], &[], true),
            "private window must be excluded when auto_exclude_sensitive is on"
        );
        assert!(
            !should_exclude("Google Chrome", title, &[], &[], &[], false),
            "private window must NOT be force-excluded when auto_exclude_sensitive is off"
        );
    }
}
